//! Display-only localization overlays.
//!
//! The base `Localization_en` table remains the source used by gameplay rules. An overlay may
//! replace text shown to players or written to logs, but it must never change the English text
//! used by logic such as periodic-skill description parsing.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use tracing::{info, warn};

#[derive(Debug, Clone, Default)]
pub struct LocalizationSettings {
    pub locale: Option<String>,
    pub dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct CategoryReport {
    pub total: usize,
    pub translated: usize,
    pub missing: usize,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct LocalizationReport {
    pub locale: String,
    pub base_texts: usize,
    pub translated: usize,
    pub missing: usize,
    pub categories: BTreeMap<String, CategoryReport>,
    pub unknown: Vec<i64>,
    pub placeholder_mismatch: Vec<i64>,
    pub empty: Vec<i64>,
}

#[derive(Debug, Clone, Default)]
pub struct TextOverlay {
    locale: String,
    texts: HashMap<i64, String>,
    pub report: LocalizationReport,
}

impl TextOverlay {
    pub fn locale(&self) -> &str {
        &self.locale
    }

    pub fn load(dir: Option<&Path>, locale: Option<&str>, base: &HashMap<i64, String>) -> Self {
        let Some(locale) = locale.filter(|locale| !locale.is_empty()) else {
            return Self {
                report: LocalizationReport {
                    missing: base.len(),
                    categories: BTreeMap::new(),
                    ..Default::default()
                },
                ..Default::default()
            };
        };
        if !valid_locale(locale) {
            warn!(locale, "invalid localization locale; using base text");
            return Self {
                locale: locale.to_string(),
                report: LocalizationReport {
                    locale: locale.to_string(),
                    missing: base.len(),
                    categories: BTreeMap::new(),
                    ..Default::default()
                },
                ..Default::default()
            };
        }
        let Some(dir) = dir else {
            return Self {
                locale: locale.to_string(),
                report: LocalizationReport {
                    locale: locale.to_string(),
                    missing: base.len(),
                    categories: BTreeMap::new(),
                    ..Default::default()
                },
                ..Default::default()
            };
        };
        let path = match localized_text_path(dir, locale) {
            Ok(path) => path,
            Err(error) => {
                warn!(locale, %error, "unsafe localization path; using base text");
                return Self {
                    locale: locale.to_string(),
                    report: LocalizationReport {
                        locale: locale.to_string(),
                        missing: base.len(),
                        categories: BTreeMap::new(),
                        ..Default::default()
                    },
                    ..Default::default()
                };
            }
        };
        let bytes = match crate::read_regular_file(&path, crate::MAX_DATA_FILE_BYTES) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                info!(path = %path.display(), locale, "localization pack not found; using base text");
                return Self {
                    locale: locale.to_string(),
                    report: LocalizationReport {
                        locale: locale.to_string(),
                        missing: base.len(),
                        categories: BTreeMap::new(),
                        ..Default::default()
                    },
                    ..Default::default()
                };
            }
            Err(error) => {
                warn!(path = %path.display(), %error, "cannot read localization pack; using base text");
                return Self {
                    locale: locale.to_string(),
                    report: LocalizationReport {
                        locale: locale.to_string(),
                        missing: base.len(),
                        categories: BTreeMap::new(),
                        ..Default::default()
                    },
                    ..Default::default()
                };
            }
        };
        let pack = match serde_json::from_slice::<TextPack>(&bytes) {
            Ok(pack) => pack.0,
            Err(error) => {
                warn!(path = %path.display(), %error, "invalid localization pack; using base text");
                return Self {
                    locale: locale.to_string(),
                    report: LocalizationReport {
                        locale: locale.to_string(),
                        missing: base.len(),
                        categories: BTreeMap::new(),
                        ..Default::default()
                    },
                    ..Default::default()
                };
            }
        };

        let mut texts = HashMap::new();
        let mut unknown = Vec::new();
        let mut placeholder_mismatch = Vec::new();
        let mut empty = Vec::new();
        for (id, translated) in pack {
            if translated.trim().is_empty() {
                empty.push(id);
                continue;
            }
            let Some(original) = base.get(&id) else {
                unknown.push(id);
                continue;
            };
            let original_placeholders = placeholders(original);
            let translated_placeholders = placeholders(&translated);
            if original_placeholders != translated_placeholders
                || original_placeholders.contains(&0)
                || translated_placeholders.contains(&0)
            {
                placeholder_mismatch.push(id);
                continue;
            }
            texts.insert(id, translated);
        }
        unknown.sort_unstable();
        placeholder_mismatch.sort_unstable();
        empty.sort_unstable();
        let translated = texts.len();
        let report = LocalizationReport {
            locale: locale.to_string(),
            base_texts: base.len(),
            translated,
            missing: base.len().saturating_sub(translated),
            categories: BTreeMap::new(),
            unknown,
            placeholder_mismatch,
            empty,
        };
        info!(
            locale,
            base_texts = report.base_texts,
            translated = report.translated,
            missing = report.missing,
            unknown = report.unknown.len(),
            placeholder_mismatch = report.placeholder_mismatch.len(),
            "localization overlay loaded"
        );
        Self {
            locale: locale.to_string(),
            texts,
            report,
        }
    }

    pub fn has_translation(&self, id: i64) -> bool {
        self.texts.contains_key(&id)
    }

    pub fn text<'a>(&'a self, id: i64, base: &'a HashMap<i64, String>) -> &'a str {
        self.texts
            .get(&id)
            .map(String::as_str)
            .or_else(|| base.get(&id).map(String::as_str))
            .unwrap_or("")
    }
}

pub fn category_report(
    tables: &HashMap<String, HashMap<String, Value>>,
    base: &HashMap<i64, String>,
    overlay: &TextOverlay,
) -> BTreeMap<String, CategoryReport> {
    let specs: &[(&str, &[(&str, &str)])] = &[
        ("npc", &[("NPCConfig", "_kName")]),
        (
            "map",
            &[
                ("MapConfig", "_kName"),
                ("MapConfig", "_iName"),
                ("DungeonConfig", "_kName"),
            ],
        ),
        (
            "item",
            &[("ItemConfig", "_iName"), ("ItemConfig", "_iDescription")],
        ),
        (
            "skill",
            &[("SkillConfig", "_iName"), ("SkillConfig", "_iDescription")],
        ),
        ("task", &[("TaskConfig", "_iName")]),
        ("buff", &[("BuffConfig", "_iDescription")]),
    ];
    let mut categorized = HashSet::new();
    let mut report = BTreeMap::new();
    for (category, fields) in specs {
        let mut ids = HashSet::new();
        for (table, field) in *fields {
            let Some(rows) = tables.get(*table) else {
                continue;
            };
            for row in rows.values() {
                if let Some(id) = text_id(row.get(*field)) {
                    if base.contains_key(&id) {
                        ids.insert(id);
                    }
                }
            }
        }
        categorized.extend(ids.iter().copied());
        let translated = ids
            .iter()
            .filter(|id| overlay.has_translation(**id))
            .count();
        let total = ids.len();
        report.insert(
            (*category).to_string(),
            CategoryReport {
                total,
                translated,
                missing: total.saturating_sub(translated),
            },
        );
    }
    let other: HashSet<i64> = base
        .keys()
        .copied()
        .filter(|id| !categorized.contains(id))
        .collect();
    let translated = other
        .iter()
        .filter(|id| overlay.has_translation(**id))
        .count();
    let total = other.len();
    report.insert(
        "ui/other".to_string(),
        CategoryReport {
            total,
            translated,
            missing: total.saturating_sub(translated),
        },
    );
    report
}

fn text_id(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => text.parse().ok(),
        Value::Array(values) => values.first().and_then(Value::as_i64),
        _ => None,
    }
}

fn valid_locale(locale: &str) -> bool {
    !locale.is_empty()
        && locale.len() <= 32
        && locale
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// The confined `text.json` path for a locale pack. Shared with the localization exporter so
/// reads and writes cannot escape the configured pack root through locale traversal or links.
pub fn localized_text_path(dir: &Path, locale: &str) -> std::io::Result<PathBuf> {
    if !valid_locale(locale) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid localization locale",
        ));
    }
    crate::confined_file(dir, &Path::new(locale).join("text.json"))
}

pub fn valid_translation(original: &str, translated: &str) -> bool {
    !translated.trim().is_empty()
        && placeholders(original) == placeholders(translated)
        && !placeholders(original).contains(&0)
        && !placeholders(translated).contains(&0)
}

fn placeholders(text: &str) -> BTreeSet<u32> {
    let mut found = BTreeSet::new();
    let mut rest = text;
    while let Some(start) = rest.find("@{") {
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            break;
        };
        if let Ok(index) = after[..end].parse::<u32>() {
            found.insert(index);
        }
        rest = &after[end + 1..];
    }
    found
}

/// A single glossary mapping. `category` and `notes` are audit metadata only.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct GlossaryEntry {
    pub source: String,
    pub target: String,
    pub category: String,
    pub notes: String,
}

/// One source term mapped to more than one target in a glossary or translation memory.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct GlossaryConflict {
    pub source: String,
    pub targets: Vec<String>,
}

/// In-memory glossary loaded from `source,target,category,notes` CSV.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Glossary {
    entries: Vec<GlossaryEntry>,
}

impl Glossary {
    pub fn from_entries(mut entries: Vec<GlossaryEntry>) -> Self {
        entries.sort();
        entries.dedup();
        Self { entries }
    }

    /// Parses `source` and `target` (required) plus optional `category` and `notes` columns.
    ///
    /// Rows are validated eagerly so malformed input never yields a partial glossary.
    pub fn parse_csv(input: &str) -> Result<Self, String> {
        let mut reader = csv::ReaderBuilder::new()
            .flexible(false)
            .from_reader(input.as_bytes());
        let headers = reader
            .headers()
            .map_err(|error| format!("read glossary CSV header: {error}"))?
            .clone();
        let mut source_col = None;
        let mut target_col = None;
        let mut category_col = None;
        let mut notes_col = None;
        for (index, header) in headers.iter().enumerate() {
            let header = header.trim().trim_start_matches('\u{feff}');
            match header {
                "source" => set_column(&mut source_col, index, "source")?,
                "target" => set_column(&mut target_col, index, "target")?,
                "category" => set_column(&mut category_col, index, "category")?,
                "notes" => set_column(&mut notes_col, index, "notes")?,
                other => return Err(format!("unknown glossary CSV header: {other}")),
            }
        }
        let source_col = source_col.ok_or("glossary CSV header missing source")?;
        let target_col = target_col.ok_or("glossary CSV header missing target")?;
        let mut entries = Vec::new();
        for (index, record) in reader.records().enumerate() {
            let record =
                record.map_err(|error| format!("glossary CSV row {}: {error}", index + 2))?;
            let source = record[source_col].trim();
            let target = record[target_col].trim();
            if source.is_empty() || target.is_empty() {
                return Err(format!(
                    "glossary CSV row {} has an empty source or target",
                    index + 2
                ));
            }
            entries.push(GlossaryEntry {
                source: source.to_string(),
                target: target.to_string(),
                category: category_col
                    .map(|column| record[column].trim().to_string())
                    .unwrap_or_default(),
                notes: notes_col
                    .map(|column| record[column].trim().to_string())
                    .unwrap_or_default(),
            });
        }
        Ok(Self::from_entries(entries))
    }

    pub fn entries(&self) -> &[GlossaryEntry] {
        &self.entries
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn targets(&self, source: &str) -> Vec<&str> {
        let mut targets: Vec<&str> = self
            .entries
            .iter()
            .filter(|entry| entry.source == source)
            .map(|entry| entry.target.as_str())
            .collect();
        targets.sort_unstable();
        targets.dedup();
        targets
    }

    /// Sources that have more than one distinct target, sorted by source and target.
    pub fn conflicts(&self) -> Vec<GlossaryConflict> {
        let mut by_source: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for entry in &self.entries {
            by_source
                .entry(entry.source.as_str())
                .or_default()
                .insert(entry.target.as_str());
        }
        by_source
            .into_iter()
            .filter(|(_, targets)| targets.len() > 1)
            .map(|(source, targets)| GlossaryConflict {
                source: source.to_string(),
                targets: targets.into_iter().map(str::to_string).collect(),
            })
            .collect()
    }
}

fn set_column(slot: &mut Option<usize>, index: usize, name: &str) -> Result<(), String> {
    if slot.replace(index).is_some() {
        return Err(format!("duplicate CSV header: {name}"));
    }
    Ok(())
}

/// How to treat a source text that contains none of the glossary's known terms.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum UnknownTermPolicy {
    Ignore,
    #[default]
    Warn,
    Error,
}

impl std::str::FromStr for UnknownTermPolicy {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "ignore" => Ok(Self::Ignore),
            "warn" => Ok(Self::Warn),
            "error" => Ok(Self::Error),
            other => Err(format!(
                "--unknown-terms must be ignore, warn or error: {other}"
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum TerminologyIssueKind {
    Placeholder,
    MissingTerm,
    UnknownTerm,
    GlossaryConflict,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum IssueSeverity {
    Warning,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct TerminologyIssue {
    pub id: Option<i64>,
    pub kind: TerminologyIssueKind,
    pub severity: IssueSeverity,
    pub term: Option<String>,
    pub source: String,
    pub translation: String,
    pub detail: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TerminologyReport {
    pub checked: usize,
    pub errors: usize,
    pub warnings: usize,
    pub issues: Vec<TerminologyIssue>,
}

impl TerminologyReport {
    pub fn is_ok(&self) -> bool {
        self.errors == 0
    }
}

/// A source/translation pair to check against a glossary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslationCandidate {
    pub id: Option<i64>,
    pub source: String,
    pub translation: String,
}

/// Validates placeholders and glossary term usage without modifying any state.
///
/// Glossary conflicts are reported as errors. Known terms must appear in the translation using
/// the glossary target (ASCII matching is case-insensitive with word boundaries). Sources with no
/// known glossary term follow `unknown_policy`.
pub fn validate_terminology(
    candidates: &[TranslationCandidate],
    glossary: &Glossary,
    unknown_policy: UnknownTermPolicy,
) -> TerminologyReport {
    let mut issues = Vec::new();
    let conflicts = glossary.conflicts();
    let conflicting_terms: BTreeSet<String> = conflicts
        .iter()
        .map(|conflict| conflict.source.clone())
        .collect();
    for conflict in &conflicts {
        issues.push(TerminologyIssue {
            id: None,
            kind: TerminologyIssueKind::GlossaryConflict,
            severity: IssueSeverity::Error,
            term: Some(conflict.source.clone()),
            source: conflict.source.clone(),
            translation: String::new(),
            detail: format!(
                "glossary maps '{}' to multiple targets: {}",
                conflict.source,
                conflict.targets.join(", ")
            ),
        });
    }

    let mut terms: BTreeMap<&str, &str> = BTreeMap::new();
    for entry in glossary.entries() {
        if conflicting_terms.contains(&entry.source) {
            continue;
        }
        terms
            .entry(entry.source.as_str())
            .or_insert(entry.target.as_str());
    }

    for candidate in candidates {
        if !valid_translation(&candidate.source, &candidate.translation) {
            issues.push(TerminologyIssue {
                id: candidate.id,
                kind: TerminologyIssueKind::Placeholder,
                severity: IssueSeverity::Error,
                term: None,
                source: candidate.source.clone(),
                translation: candidate.translation.clone(),
                detail: "translation is empty or @{n} placeholders do not match source".into(),
            });
        }
        let mut matched = false;
        for (source_term, target_term) in &terms {
            if !term_occurs(&candidate.source, source_term) {
                continue;
            }
            matched = true;
            if !term_occurs(&candidate.translation, target_term) {
                issues.push(TerminologyIssue {
                    id: candidate.id,
                    kind: TerminologyIssueKind::MissingTerm,
                    severity: IssueSeverity::Error,
                    term: Some((*source_term).to_string()),
                    source: candidate.source.clone(),
                    translation: candidate.translation.clone(),
                    detail: format!(
                        "source term '{source_term}' must be translated as '{target_term}'"
                    ),
                });
            }
        }
        if !matched
            && !conflicting_terms
                .iter()
                .any(|term| term_occurs(&candidate.source, term))
        {
            let severity = match unknown_policy {
                UnknownTermPolicy::Ignore => continue,
                UnknownTermPolicy::Warn => IssueSeverity::Warning,
                UnknownTermPolicy::Error => IssueSeverity::Error,
            };
            issues.push(TerminologyIssue {
                id: candidate.id,
                kind: TerminologyIssueKind::UnknownTerm,
                severity,
                term: None,
                source: candidate.source.clone(),
                translation: candidate.translation.clone(),
                detail: "source contains no known glossary term".into(),
            });
        }
    }
    issues.sort();
    let errors = issues
        .iter()
        .filter(|issue| issue.severity == IssueSeverity::Error)
        .count();
    let warnings = issues
        .iter()
        .filter(|issue| issue.severity == IssueSeverity::Warning)
        .count();
    TerminologyReport {
        checked: candidates.len(),
        errors,
        warnings,
        issues,
    }
}

fn term_occurs(text: &str, term: &str) -> bool {
    let term = term.trim();
    if term.is_empty() {
        return false;
    }
    if !term.is_ascii() {
        return text.contains(term);
    }
    let haystack = text.to_ascii_lowercase();
    let needle = term.to_ascii_lowercase();
    let check_before = needle
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric);
    let check_after = needle
        .as_bytes()
        .last()
        .is_some_and(u8::is_ascii_alphanumeric);
    let mut start = 0;
    while let Some(offset) = haystack[start..].find(&needle) {
        let index = start + offset;
        let after = index + needle.len();
        let before_ok =
            !check_before || index == 0 || !haystack.as_bytes()[index - 1].is_ascii_alphanumeric();
        let after_ok = !check_after
            || after >= haystack.len()
            || !haystack.as_bytes()[after].is_ascii_alphanumeric();
        if before_ok && after_ok {
            return true;
        }
        start = index
            + haystack[index..]
                .chars()
                .next()
                .map(char::len_utf8)
                .unwrap_or(1);
        if start >= haystack.len() {
            break;
        }
    }
    false
}

/// A single translation memory record.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct TranslationMemoryEntry {
    pub source: String,
    pub target: String,
    pub category: String,
    pub notes: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct TranslationMemoryConflict {
    pub source: String,
    pub targets: Vec<String>,
}

/// Deduplicated, deterministically sorted translation memory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TranslationMemory {
    entries: Vec<TranslationMemoryEntry>,
}

impl TranslationMemory {
    pub fn from_entries(mut entries: Vec<TranslationMemoryEntry>) -> Self {
        entries.sort();
        entries.dedup();
        Self { entries }
    }

    /// Parses `source` and `translation` (or `target`) plus optional `category` and `notes`.
    ///
    /// Empty rows and placeholder mismatches reject the whole file; exact duplicates are removed.
    pub fn parse_csv(input: &str) -> Result<Self, String> {
        let mut reader = csv::ReaderBuilder::new()
            .flexible(false)
            .from_reader(input.as_bytes());
        let headers = reader
            .headers()
            .map_err(|error| format!("read translation memory CSV header: {error}"))?
            .clone();
        let mut source_col = None;
        let mut target_col = None;
        let mut category_col = None;
        let mut notes_col = None;
        for (index, header) in headers.iter().enumerate() {
            let header = header.trim().trim_start_matches('\u{feff}');
            match header {
                "source" => set_column(&mut source_col, index, "source")?,
                "translation" | "target" => {
                    if target_col.replace(index).is_some() {
                        return Err("duplicate translation memory CSV target column".into());
                    }
                }
                "category" => set_column(&mut category_col, index, "category")?,
                "notes" => set_column(&mut notes_col, index, "notes")?,
                other => return Err(format!("unknown translation memory CSV header: {other}")),
            }
        }
        let source_col = source_col.ok_or("translation memory CSV header missing source")?;
        let target_col = target_col.ok_or("translation memory CSV header missing translation")?;
        let mut entries = Vec::new();
        for (index, record) in reader.records().enumerate() {
            let record = record
                .map_err(|error| format!("translation memory CSV row {}: {error}", index + 2))?;
            let source = &record[source_col];
            let target = &record[target_col];
            if source.trim().is_empty() || target.trim().is_empty() {
                return Err(format!(
                    "translation memory CSV row {} has an empty source or translation",
                    index + 2
                ));
            }
            if !valid_translation(source, target) {
                return Err(format!(
                    "translation memory CSV row {} has invalid @{{n}} placeholders",
                    index + 2
                ));
            }
            entries.push(TranslationMemoryEntry {
                source: source.to_string(),
                target: target.to_string(),
                category: category_col
                    .map(|column| record[column].to_string())
                    .unwrap_or_default(),
                notes: notes_col
                    .map(|column| record[column].to_string())
                    .unwrap_or_default(),
            });
        }
        Ok(Self::from_entries(entries))
    }

    pub fn entries(&self) -> &[TranslationMemoryEntry] {
        &self.entries
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns all entries whose source matches exactly, in deterministic sorted order.
    pub fn query(&self, source: &str) -> Vec<&TranslationMemoryEntry> {
        self.entries
            .iter()
            .filter(|entry| entry.source == source)
            .collect()
    }

    pub fn conflicts(&self) -> Vec<TranslationMemoryConflict> {
        let mut by_source: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for entry in &self.entries {
            by_source
                .entry(entry.source.as_str())
                .or_default()
                .insert(entry.target.as_str());
        }
        by_source
            .into_iter()
            .filter(|(_, targets)| targets.len() > 1)
            .map(|(source, targets)| TranslationMemoryConflict {
                source: source.to_string(),
                targets: targets.into_iter().map(str::to_string).collect(),
            })
            .collect()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TranslationMemoryReport {
    pub total: usize,
    pub conflicts: Vec<TranslationMemoryConflict>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query: Option<Vec<TranslationMemoryEntry>>,
}

/// JSON review artifact combining terminology validation and optional translation memory data.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct LocalizationReviewReport {
    pub terminology: TerminologyReport,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub translation_memory: Option<TranslationMemoryReport>,
}

#[derive(Deserialize)]
#[serde(transparent)]
struct TextPack(#[serde(deserialize_with = "deserialize_text_map")] HashMap<i64, String>);

fn deserialize_text_map<'de, D>(deserializer: D) -> Result<HashMap<i64, String>, D::Error>
where
    D: Deserializer<'de>,
{
    struct TextMapVisitor;

    impl<'de> serde::de::Visitor<'de> for TextMapVisitor {
        type Value = HashMap<i64, String>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a JSON object mapping numeric text ids to strings")
        }

        fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
        where
            A: serde::de::MapAccess<'de>,
        {
            let mut texts = HashMap::new();
            while let Some(key) = map.next_key::<String>()? {
                let id = key.parse::<i64>().map_err(|_| {
                    serde::de::Error::custom(format!("text id is not an integer: {key}"))
                })?;
                if texts.contains_key(&id) {
                    return Err(serde::de::Error::custom(format!("duplicate text id: {id}")));
                }
                let value = map.next_value::<String>()?;
                texts.insert(id, value);
            }
            Ok(texts)
        }
    }

    deserializer.deserialize_map(TextMapVisitor)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn base() -> HashMap<i64, String> {
        HashMap::from([
            (1, "Lv. @{1} Ore Vein".to_string()),
            (2, "Prontera South Gate".to_string()),
            (3, "Green Potion".to_string()),
        ])
    }

    fn write_pack(root: &Path, locale: &str, text: &str) {
        let dir = root.join(locale);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("text.json"), text).unwrap();
    }

    #[test]
    fn overlay_preserves_logic_text_and_falls_back_per_id() {
        let root = std::env::temp_dir().join(format!("ro3-l10n-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        write_pack(&root, "zh-CN", r#"{"1":"@{1} 级矿脉","2":""}"#);
        let base = base();
        let overlay = TextOverlay::load(Some(&root), Some("zh-CN"), &base);
        assert_eq!(overlay.text(1, &base), "@{1} 级矿脉");
        assert_eq!(overlay.text(2, &base), "Prontera South Gate");
        assert_eq!(overlay.text(3, &base), "Green Potion");
        assert_eq!(overlay.report.translated, 1);
        assert_eq!(overlay.report.missing, 2);
        assert_eq!(overlay.report.empty, vec![2]);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn overlay_rejects_unknown_and_placeholder_mismatches() {
        let root = std::env::temp_dir().join(format!("ro3-l10n-bad-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        write_pack(
            &root,
            "zh-CN",
            r#"{"1":"矿脉","2":"普隆德拉南门 @{1}","99":"未知"}"#,
        );
        let base = base();
        let overlay = TextOverlay::load(Some(&root), Some("zh-CN"), &base);
        assert_eq!(overlay.text(1, &base), "Lv. @{1} Ore Vein");
        assert_eq!(overlay.text(2, &base), "Prontera South Gate");
        assert_eq!(overlay.report.placeholder_mismatch, vec![1, 2]);
        assert_eq!(overlay.report.unknown, vec![99]);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn category_report_groups_known_fields_and_tracks_unclassified_text() {
        let root = std::env::temp_dir().join(format!("ro3-l10n-categories-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        write_pack(&root, "zh-CN", r#"{"1":"NPC","3":"道具","7":"界面"}"#);
        let base: HashMap<i64, String> = (1..=7).map(|id| (id, format!("base-{id}"))).collect();
        let overlay = TextOverlay::load(Some(&root), Some("zh-CN"), &base);
        let tables = HashMap::from([
            (
                "NPCConfig".to_string(),
                HashMap::from([("1".to_string(), json!({"_kName":[1]}))]),
            ),
            (
                "MapConfig".to_string(),
                HashMap::from([("1".to_string(), json!({"_kName":[2]}))]),
            ),
            (
                "ItemConfig".to_string(),
                HashMap::from([("1".to_string(), json!({"_iName":[3]}))]),
            ),
            (
                "SkillConfig".to_string(),
                HashMap::from([("1".to_string(), json!({"_iName":[4]}))]),
            ),
            (
                "TaskConfig".to_string(),
                HashMap::from([("1".to_string(), json!({"_iName":[5]}))]),
            ),
            (
                "BuffConfig".to_string(),
                HashMap::from([("1".to_string(), json!({"_iDescription":[6]}))]),
            ),
        ]);
        let report = category_report(&tables, &base, &overlay);
        assert_eq!(report["npc"].translated, 1);
        assert_eq!(report["map"].missing, 1);
        assert_eq!(report["item"].translated, 1);
        assert_eq!(report["skill"].missing, 1);
        assert_eq!(report["task"].missing, 1);
        assert_eq!(report["buff"].missing, 1);
        assert_eq!(report["ui/other"].translated, 1);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn overlay_rejects_duplicate_ids_and_path_traversal() {
        let root = std::env::temp_dir().join(format!("ro3-l10n-dupe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        write_pack(&root, "zh-CN", r#"{"1":"甲","1":"乙"}"#);
        let base = base();
        let overlay = TextOverlay::load(Some(&root), Some("zh-CN"), &base);
        assert_eq!(overlay.report.translated, 0);
        assert_eq!(overlay.report.missing, base.len());
        let traversal = TextOverlay::load(Some(&root), Some("../zh-CN"), &base);
        assert_eq!(traversal.report.translated, 0);
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn overlay_rejects_symlinked_packs_and_oversize_files() {
        let root = std::env::temp_dir().join(format!("ro3-l10n-links-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let outside = root.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        write_pack(&outside, "zh-CN", r#"{"1":"translated"}"#);
        std::os::unix::fs::symlink(&outside, root.join("linked")).unwrap();
        let base = base();
        let overlay = TextOverlay::load(Some(&root), Some("linked"), &base);
        assert_eq!(overlay.report.translated, 0);

        write_pack(&root, "huge", "{}");
        let huge = root.join("huge/text.json");
        std::fs::OpenOptions::new()
            .write(true)
            .open(&huge)
            .unwrap()
            .set_len(crate::MAX_DATA_FILE_BYTES + 1)
            .unwrap();
        let overlay = TextOverlay::load(Some(&root), Some("huge"), &base);
        assert_eq!(overlay.report.translated, 0);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn glossary_csv_validates_terms_and_reports_conflicts() {
        let glossary = Glossary::parse_csv(
            "source,target,category,notes\nPotion,药水,item,示例术语\nRed Potion,红色药水,item,示例术语\n",
        )
        .unwrap();
        assert_eq!(glossary.entries().len(), 2);
        assert!(glossary.conflicts().is_empty());

        let broken = Glossary::parse_csv(
            "source,target,category,notes\nPotion,药水,item,\nPotion,药剂,item,\n",
        )
        .unwrap();
        let conflicts = broken.conflicts();
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].source, "Potion");
        assert_eq!(conflicts[0].targets, vec!["药剂", "药水"]);

        let report = validate_terminology(
            &[TranslationCandidate {
                id: Some(1),
                source: "Potion".into(),
                translation: "药水".into(),
            }],
            &broken,
            UnknownTermPolicy::Warn,
        );
        assert_eq!(report.errors, 1);
        assert!(report.issues.iter().any(|issue| {
            issue.kind == TerminologyIssueKind::GlossaryConflict
                && issue.term.as_deref() == Some("Potion")
        }));
        assert!(Glossary::parse_csv("source,translation\nPotion,药水\n").is_err());
        assert!(Glossary::parse_csv("source,target\n,药水\n").is_err());
    }

    #[test]
    fn terminology_validation_checks_known_terms_and_placeholders() {
        let glossary = Glossary::parse_csv(
            "source,target,category,notes\nPotion,药水,item,\nSword,剑,item,\n",
        )
        .unwrap();
        let candidates = vec![
            TranslationCandidate {
                id: Some(1),
                source: "Red Potion".into(),
                translation: "红色药水".into(),
            },
            TranslationCandidate {
                id: Some(2),
                source: "Sword+@{1}".into(),
                translation: "刀 @{2}".into(),
            },
            TranslationCandidate {
                id: Some(3),
                source: "Lv. @{1} Sword".into(),
                translation: "@{1} 级剑".into(),
            },
        ];
        let report = validate_terminology(&candidates, &glossary, UnknownTermPolicy::Ignore);
        assert_eq!(report.checked, 3);
        assert_eq!(report.errors, 2);
        assert!(report.issues.iter().any(|issue| {
            issue.id == Some(2)
                && issue.kind == TerminologyIssueKind::MissingTerm
                && issue.term.as_deref() == Some("Sword")
        }));
        assert!(report.issues.iter().any(|issue| {
            issue.id == Some(2) && issue.kind == TerminologyIssueKind::Placeholder
        }));
        assert!(!report.issues.iter().any(|issue| issue.id == Some(1)));
        assert!(!report.issues.iter().any(|issue| issue.id == Some(3)));
    }

    #[test]
    fn unknown_term_policy_controls_unknown_source_handling() {
        let glossary =
            Glossary::parse_csv("source,target,category,notes\nPotion,药水,item,\n").unwrap();
        let candidates = vec![TranslationCandidate {
            id: Some(7),
            source: "Mystery Box".into(),
            translation: "神秘箱子".into(),
        }];

        let ignored = validate_terminology(&candidates, &glossary, UnknownTermPolicy::Ignore);
        assert_eq!((ignored.errors, ignored.warnings), (0, 0));
        assert!(ignored.is_ok());

        let warned = validate_terminology(&candidates, &glossary, UnknownTermPolicy::Warn);
        assert_eq!((warned.errors, warned.warnings), (0, 1));
        assert!(warned.is_ok());
        assert_eq!(warned.issues[0].kind, TerminologyIssueKind::UnknownTerm);
        assert_eq!(warned.issues[0].severity, IssueSeverity::Warning);

        let failed = validate_terminology(&candidates, &glossary, UnknownTermPolicy::Error);
        assert_eq!((failed.errors, failed.warnings), (1, 0));
        assert!(!failed.is_ok());
        assert_eq!(failed.issues[0].kind, TerminologyIssueKind::UnknownTerm);
        assert_eq!(failed.issues[0].severity, IssueSeverity::Error);
    }

    #[test]
    fn terminology_matches_ascii_terms_at_word_boundaries() {
        let glossary = Glossary::parse_csv("source,target\nBow,弓\n").unwrap();
        let candidates = vec![
            TranslationCandidate {
                id: Some(1),
                source: "Rainbow".into(),
                translation: "彩虹".into(),
            },
            TranslationCandidate {
                id: Some(2),
                source: "bow".into(),
                translation: "弓".into(),
            },
        ];
        let report = validate_terminology(&candidates, &glossary, UnknownTermPolicy::Ignore);
        assert!(report.is_ok());
        assert!(report.issues.is_empty());
    }

    #[test]
    fn translation_memory_import_query_dedupes_and_sorts() {
        let csv = "source,translation,category,notes\n\
                   Sword,剑,item,first\n\
                   Potion,药水,item,first\n\
                   Sword,剑,item,first\n\
                   Sword,剑,item,second\n\
                   Potion,药剂,ui,\n";
        let memory = TranslationMemory::parse_csv(csv).unwrap();
        // exact duplicate removed, distinct notes/targets preserved
        assert_eq!(memory.len(), 4);
        let sources: Vec<&str> = memory
            .entries()
            .iter()
            .map(|entry| entry.source.as_str())
            .collect();
        assert_eq!(sources, vec!["Potion", "Potion", "Sword", "Sword"]);
        assert_eq!(memory.entries()[0].target, "药剂");
        assert_eq!(memory.entries()[1].target, "药水");
        assert_eq!(memory.entries()[2].notes, "first");
        assert_eq!(memory.entries()[3].notes, "second");

        let matches = memory.query("Sword");
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].notes, "first");
        let conflicts = memory.conflicts();
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].source, "Potion");
        assert_eq!(conflicts[0].targets, vec!["药剂", "药水"]);
        assert!(memory.query("Missing").is_empty());
    }

    #[test]
    fn translation_memory_accepts_target_header_and_fails_closed() {
        let memory = TranslationMemory::parse_csv("source,target\nPotion,药水\n").unwrap();
        assert_eq!(memory.query("Potion").len(), 1);

        assert!(TranslationMemory::parse_csv("source,translation\nPotion\n").is_err());
        assert!(
            TranslationMemory::parse_csv("source,translation\nHello @{1},你好 @{2}\n").is_err()
        );
        assert!(TranslationMemory::parse_csv("source,translation\n,药水\n").is_err());
        assert!(TranslationMemory::parse_csv("source\nPotion\n").is_err());
        assert!(TranslationMemory::parse_csv("source,translation,extra\nPotion,药水,x\n").is_err());
    }
}

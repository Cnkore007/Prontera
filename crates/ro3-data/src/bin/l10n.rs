//! Generate a client `Localization_en.json` from a display overlay without touching the base export.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use ro3_data::localization::{
    validate_terminology, Glossary, LocalizationReport, LocalizationReviewReport,
    TranslationCandidate, TranslationMemory, TranslationMemoryReport, UnknownTermPolicy,
};
use ro3_data::GameData;
use serde_json::{json, Value};

const USAGE: &str = "usage: ro3-l10n --base DATA_DIR --pack localization/zh-CN --locale zh-CN --out OUT_DIR [--import translations.csv ...] [--strict] [--glossary glossary.csv] [--unknown-terms ignore|warn|error] [--review-report report.json] [--tm memory.csv] [--tm-query SOURCE]";

struct Args {
    base: PathBuf,
    pack: PathBuf,
    locale: String,
    out: PathBuf,
    imports: Vec<PathBuf>,
    strict: bool,
    glossary: Option<PathBuf>,
    unknown_terms: UnknownTermPolicy,
    review_report: Option<PathBuf>,
    tm: Option<PathBuf>,
    tm_query: Option<String>,
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(Some(args)) => args,
        Ok(None) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            eprintln!("{error}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match export(&args) {
        Ok(report) => {
            match serde_json::to_string_pretty(&report) {
                Ok(json) => println!("{json}"),
                Err(error) => {
                    eprintln!("cannot serialize localization report: {error}");
                    return ExitCode::from(2);
                }
            }
            if args.strict && !report_complete(&report) {
                ExitCode::from(1)
            } else {
                ExitCode::SUCCESS
            }
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::from(2)
        }
    }
}

fn parse_args() -> Result<Option<Args>, String> {
    let mut args = std::env::args_os().skip(1);
    let mut base = None;
    let mut pack = None;
    let mut locale = None;
    let mut out = None;
    let mut imports = Vec::new();
    let mut strict = false;
    let mut glossary = None;
    let mut unknown_terms = UnknownTermPolicy::default();
    let mut review_report = None;
    let mut tm = None;
    let mut tm_query = None;
    while let Some(flag) = args.next() {
        match flag.to_str() {
            Some("--help" | "-h") => return Ok(None),
            Some("--strict") => strict = true,
            Some("--base") => base = Some(PathBuf::from(value(&mut args, "--base")?)),
            Some("--pack") => pack = Some(PathBuf::from(value(&mut args, "--pack")?)),
            Some("--locale") => locale = Some(text_value(&mut args, "--locale")?),
            Some("--out") => out = Some(PathBuf::from(value(&mut args, "--out")?)),
            Some("--import") => imports.push(PathBuf::from(value(&mut args, "--import")?)),
            Some("--glossary") => glossary = Some(PathBuf::from(value(&mut args, "--glossary")?)),
            Some("--unknown-terms") => {
                unknown_terms = text_value(&mut args, "--unknown-terms")?.parse()?;
            }
            Some("--review-report") => {
                review_report = Some(PathBuf::from(value(&mut args, "--review-report")?))
            }
            Some("--tm") => tm = Some(PathBuf::from(value(&mut args, "--tm")?)),
            Some("--tm-query") => tm_query = Some(text_value(&mut args, "--tm-query")?),
            _ => return Err(format!("unknown argument: {}", flag.to_string_lossy())),
        }
    }
    Ok(Some(Args {
        base: base.ok_or("missing --base")?,
        pack: pack.ok_or("missing --pack")?,
        locale: locale.ok_or("missing --locale")?,
        out: out.ok_or("missing --out")?,
        imports,
        strict,
        glossary,
        unknown_terms,
        review_report,
        tm,
        tm_query,
    }))
}

fn value(
    args: &mut impl Iterator<Item = std::ffi::OsString>,
    flag: &str,
) -> Result<std::ffi::OsString, String> {
    args.next()
        .ok_or_else(|| format!("missing value for {flag}"))
}

fn text_value(
    args: &mut impl Iterator<Item = std::ffi::OsString>,
    flag: &str,
) -> Result<String, String> {
    value(args, flag)?
        .into_string()
        .map_err(|_| format!("{flag} must be UTF-8"))
}

fn report_complete(report: &LocalizationReport) -> bool {
    report.missing == 0
        && report.unknown.is_empty()
        && report.placeholder_mismatch.is_empty()
        && report.empty.is_empty()
}

fn export(args: &Args) -> Result<LocalizationReport, String> {
    let base = absolute(&args.base);
    let pack = absolute(&args.pack);
    let out = absolute(&args.out);
    if out.starts_with(&base) {
        return Err("--out must be outside the base client export".into());
    }
    if out == pack {
        return Err("--out must not overwrite the localization pack".into());
    }
    let review_report = args.review_report.as_deref().map(absolute);
    if let Some(report) = &review_report {
        if report.starts_with(&base) {
            return Err("--review-report must be outside the base client export".into());
        }
    }
    if args.tm_query.is_some() && args.tm.is_none() {
        return Err("--tm-query requires --tm".into());
    }
    let glossary = match &args.glossary {
        Some(path) => {
            let path = absolute(path);
            let input = String::from_utf8(
                ro3_data::read_regular_file(&path, ro3_data::MAX_DATA_FILE_BYTES)
                    .map_err(|error| format!("read {}: {error}", path.display()))?,
            )
            .map_err(|error| format!("read {}: {error}", path.display()))?;
            Some(
                Glossary::parse_csv(&input)
                    .map_err(|error| format!("invalid {}: {error}", path.display()))?,
            )
        }
        None => None,
    };
    let tm = match &args.tm {
        Some(path) => {
            let path = absolute(path);
            let input = String::from_utf8(
                ro3_data::read_regular_file(&path, ro3_data::MAX_DATA_FILE_BYTES)
                    .map_err(|error| format!("read {}: {error}", path.display()))?,
            )
            .map_err(|error| format!("read {}: {error}", path.display()))?;
            Some(
                TranslationMemory::parse_csv(&input)
                    .map_err(|error| format!("invalid {}: {error}", path.display()))?,
            )
        }
        None => None,
    };

    let need_review = glossary.is_some() || tm.is_some() || review_report.is_some();
    let source_data = if !args.imports.is_empty() || need_review {
        Some(GameData::load(&base))
    } else {
        None
    };
    let plan = if args.imports.is_empty() {
        None
    } else {
        Some(plan_imports(
            &pack,
            &args.locale,
            &args.imports,
            source_data.as_ref().expect("data loaded for imports"),
        )?)
    };
    if need_review {
        let data = source_data.as_ref().expect("data loaded for review");
        let existing;
        let texts = match &plan {
            Some(plan) => &plan.texts,
            None => {
                existing = read_pack_texts(
                    &ro3_data::localization::localized_text_path(&pack, &args.locale)
                        .map_err(|error| error.to_string())?,
                )?;
                &existing
            }
        };
        let mut candidates = Vec::with_capacity(texts.len());
        for (id, translation) in texts {
            let source = data.text(*id);
            if source.is_empty() {
                return Err(format!("unknown text id {id}"));
            }
            candidates.push(TranslationCandidate {
                id: Some(*id),
                source: source.to_string(),
                translation: translation.clone(),
            });
        }
        let empty_glossary = Glossary::default();
        let glossary_ref = glossary.as_ref().unwrap_or(&empty_glossary);
        let terminology = validate_terminology(&candidates, glossary_ref, args.unknown_terms);
        let translation_memory = tm.as_ref().map(|tm| TranslationMemoryReport {
            total: tm.len(),
            conflicts: tm.conflicts(),
            query: args
                .tm_query
                .as_ref()
                .map(|source| tm.query(source).into_iter().cloned().collect()),
        });
        let review = LocalizationReviewReport {
            terminology,
            translation_memory,
        };
        if let Some(path) = &review_report {
            let bytes = serde_json::to_vec_pretty(&review).map_err(|error| error.to_string())?;
            write_report_atomic(path, &bytes)?;
        }
        if !review.terminology.is_ok() {
            return Err(format!(
                "localization review failed with {} error(s)",
                review.terminology.errors
            ));
        }
    }
    if let Some(plan) = plan {
        commit_imports(&plan)?;
    }

    let data = GameData::load_with_localization(
        &base,
        ro3_data::localization::LocalizationSettings {
            locale: Some(args.locale.clone()),
            dir: Some(pack),
        },
    );
    let report = data.localization_report().clone();
    let mut rows = serde_json::Map::new();
    for id in data.text_ids() {
        rows.insert(
            id.to_string(),
            json!({"_iID": id, "_kDes": data.display_text(id)}),
        );
    }
    let table = Value::Object(rows);
    std::fs::create_dir_all(&out).map_err(|error| format!("create {}: {error}", out.display()))?;
    write_atomic(
        &out.join("Localization_en.json"),
        &serde_json::to_vec_pretty(&table).map_err(|error| error.to_string())?,
    )?;
    write_atomic(
        &out.join("report.json"),
        &serde_json::to_vec_pretty(&report).map_err(|error| error.to_string())?,
    )?;
    Ok(report)
}

struct ImportPlan {
    path: PathBuf,
    texts: std::collections::BTreeMap<i64, String>,
}

fn read_pack_texts(path: &Path) -> Result<std::collections::BTreeMap<i64, String>, String> {
    match ro3_data::read_regular_file(path, ro3_data::MAX_DATA_FILE_BYTES) {
        Ok(bytes) => serde_json::from_slice::<std::collections::BTreeMap<i64, String>>(&bytes)
            .map_err(|error| format!("invalid {}: {error}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Default::default()),
        Err(error) => Err(format!("read {}: {error}", path.display())),
    }
}

fn plan_imports(
    pack: &Path,
    locale: &str,
    imports: &[PathBuf],
    data: &GameData,
) -> Result<ImportPlan, String> {
    let path = ro3_data::localization::localized_text_path(pack, locale)
        .map_err(|error| error.to_string())?;
    let mut texts = read_pack_texts(&path)?;
    for import in imports {
        let bytes = ro3_data::read_regular_file(import, ro3_data::MAX_DATA_FILE_BYTES)
            .map_err(|error| format!("read {}: {error}", import.display()))?;
        let input = String::from_utf8(bytes)
            .map_err(|error| format!("read {}: {error}", import.display()))?;
        let mut reader = csv::ReaderBuilder::new()
            .flexible(false)
            .from_reader(input.as_bytes());
        let headers = reader
            .headers()
            .map_err(|error| format!("read {}: {error}", import.display()))?
            .clone();
        let id_column = headers
            .iter()
            .position(|header| header == "id")
            .ok_or("CSV header missing id")?;
        let text_column = headers
            .iter()
            .position(|header| header == "translation")
            .ok_or("CSV header missing translation")?;
        let mut seen = std::collections::HashSet::new();
        for record in reader.records() {
            let record = record.map_err(|error| format!("read {}: {error}", import.display()))?;
            let id = record[id_column]
                .parse::<i64>()
                .map_err(|_| "CSV id must be an integer")?;
            let translated = &record[text_column];
            if id <= 0 || !seen.insert(id) {
                return Err(format!("invalid or duplicate CSV id {id}"));
            }
            let original = data.text(id);
            if original.is_empty() {
                return Err(format!("unknown text id {id}"));
            }
            if !ro3_data::localization::valid_translation(original, translated) {
                return Err(format!("invalid translation for text id {id}"));
            }
            texts.insert(id, translated.to_string());
        }
    }
    Ok(ImportPlan { path, texts })
}

fn commit_imports(plan: &ImportPlan) -> Result<(), String> {
    if let Some(parent) = plan.path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("create localization pack: {error}"))?;
    }
    write_atomic(
        &plan.path,
        &serde_json::to_vec_pretty(&plan.texts).map_err(|error| error.to_string())?,
    )
}

#[cfg(test)]
fn import_translations(
    base: &Path,
    pack: &Path,
    locale: &str,
    imports: &[PathBuf],
) -> Result<(), String> {
    if imports.is_empty() {
        return Ok(());
    }
    let base = absolute(base);
    let data = GameData::load(&base);
    let plan = plan_imports(pack, locale, imports, &data)?;
    commit_imports(&plan)
}

fn absolute(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    }
}

fn temp_nonce() -> u128 {
    use std::hash::{BuildHasher, Hasher, RandomState};
    let mut first = RandomState::new().build_hasher();
    first.write_u128(std::process::id().into());
    let mut second = RandomState::new().build_hasher();
    second.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
    );
    (u128::from(first.finish()) << 64) | u128::from(second.finish())
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)
        .map_err(|error| format!("create {}: {error}", parent.display()))?;
    if let Ok(metadata) = std::fs::symlink_metadata(path) {
        if !metadata.file_type().is_file() {
            return Err(format!(
                "refusing to replace non-regular file {}",
                path.display()
            ));
        }
    }
    let name = path
        .file_name()
        .ok_or_else(|| format!("invalid output path {}", path.display()))?
        .to_os_string();
    for _ in 0..8 {
        let mut temporary_name = name.clone();
        temporary_name.push(format!(".tmp.{}.{:032x}", std::process::id(), temp_nonce()));
        let temporary = parent.join(temporary_name);
        let mut file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(format!("write {}: {error}", temporary.display()));
            }
        };
        let result = (|| {
            file.write_all(bytes).map_err(|error| error.to_string())?;
            file.sync_all().map_err(|error| error.to_string())?;
            drop(file);
            std::fs::rename(&temporary, path)
                .map_err(|error| format!("replace {}: {error}", path.display()))
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        return result;
    }
    Err(format!(
        "cannot allocate a temporary file for {}",
        path.display()
    ))
}

fn write_report_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|error| {
                format!("create report directory {}: {error}", parent.display())
            })?;
        }
    }
    write_atomic(path, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(1);

    struct Temp(PathBuf);

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn temp() -> Temp {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "ro3-l10n-cli-{}-{nonce}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(path.join("base/config")).unwrap();
        std::fs::create_dir_all(path.join("pack/zh-CN")).unwrap();
        std::fs::write(
            path.join("base/config/Localization_en.json"),
            r#"{"1":{"_iID":1,"_kDes":"Potion"},"2":{"_iID":2,"_kDes":"Sword"}}"#,
        )
        .unwrap();
        std::fs::write(path.join("pack/zh-CN/text.json"), r#"{"1":"药水"}"#).unwrap();
        Temp(path)
    }

    #[test]
    fn exports_translations_with_base_fallback_and_report() {
        let temp = temp();
        let out = temp.0.join("out");
        let report = export(&Args {
            base: temp.0.join("base"),
            pack: temp.0.join("pack"),
            locale: "zh-CN".into(),
            out: out.clone(),
            imports: vec![],
            strict: false,
            glossary: None,
            unknown_terms: UnknownTermPolicy::default(),
            review_report: None,
            tm: None,
            tm_query: None,
        })
        .unwrap();
        assert_eq!(report.translated, 1);
        assert_eq!(report.missing, 1);
        assert_eq!(report.categories["ui/other"].total, 2);
        assert_eq!(report.categories["ui/other"].translated, 1);
        let table: Value =
            serde_json::from_slice(&std::fs::read(out.join("Localization_en.json")).unwrap())
                .unwrap();
        assert_eq!(table["1"]["_kDes"], "药水");
        assert_eq!(table["2"]["_kDes"], "Sword");
        assert!(out.join("report.json").is_file());
    }

    #[test]
    fn imports_categorized_csv_with_validation_and_no_partial_write() {
        let temp = temp();
        std::fs::write(
            temp.0.join("base/config/Localization_en.json"),
            r#"{"1":{"_iID":1,"_kDes":"Potion"},"2":{"_iID":2,"_kDes":"Sword"},"3":{"_iID":3,"_kDes":"Hello @{1}"}}"#,
        )
        .unwrap();
        let csv = temp.0.join("import.csv");
        std::fs::write(
            &csv,
            "id,category,source,translation\n2,item,reviewer,剑，铁\n",
        )
        .unwrap();
        import_translations(
            &temp.0.join("base"),
            &temp.0.join("pack"),
            "zh-CN",
            std::slice::from_ref(&csv),
        )
        .unwrap();
        let pack: std::collections::BTreeMap<i64, String> =
            serde_json::from_slice(&std::fs::read(temp.0.join("pack/zh-CN/text.json")).unwrap())
                .unwrap();
        assert_eq!(pack.get(&2).map(String::as_str), Some("剑，铁"));
        assert_eq!(pack.get(&1).map(String::as_str), Some("药水"));

        std::fs::write(&csv, "id,translation\n3,你好 @{2}\n").unwrap();
        assert!(import_translations(
            &temp.0.join("base"),
            &temp.0.join("pack"),
            "zh-CN",
            std::slice::from_ref(&csv),
        )
        .is_err());
        let unchanged: std::collections::BTreeMap<i64, String> =
            serde_json::from_slice(&std::fs::read(temp.0.join("pack/zh-CN/text.json")).unwrap())
                .unwrap();
        assert_eq!(unchanged, pack);
        std::fs::write(&csv, "id,translation\n99,未知\n").unwrap();
        assert!(
            import_translations(&temp.0.join("base"), &temp.0.join("pack"), "zh-CN", &[csv],)
                .is_err()
        );
    }

    #[test]
    fn refuses_to_write_into_the_base_export() {
        let temp = temp();
        let error = export(&Args {
            base: temp.0.join("base"),
            pack: temp.0.join("pack"),
            locale: "zh-CN".into(),
            out: temp.0.join("base/config"),
            imports: vec![],
            strict: false,
            glossary: None,
            unknown_terms: UnknownTermPolicy::default(),
            review_report: None,
            tm: None,
            tm_query: None,
        })
        .unwrap_err();
        assert!(error.contains("outside the base"));
    }

    #[test]
    fn glossary_review_rejects_wrong_term_without_partial_write() {
        let temp = temp();
        std::fs::write(
            temp.0.join("base/config/Localization_en.json"),
            r#"{"1":{"_iID":1,"_kDes":"Potion"},"2":{"_iID":2,"_kDes":"Sword"}}"#,
        )
        .unwrap();
        let glossary = temp.0.join("glossary.csv");
        std::fs::write(
            &glossary,
            "source,target,category,notes\nPotion,药水,item,示例术语\nSword,剑,item,示例术语\n",
        )
        .unwrap();
        let csv = temp.0.join("import.csv");
        std::fs::write(&csv, "id,category,source,translation\n2,item,reviewer,刀\n").unwrap();
        let report_path = temp.0.join("review/report.json");
        let args = |csv: PathBuf| Args {
            base: temp.0.join("base"),
            pack: temp.0.join("pack"),
            locale: "zh-CN".into(),
            out: temp.0.join("out"),
            imports: vec![csv],
            strict: false,
            glossary: Some(glossary.clone()),
            unknown_terms: UnknownTermPolicy::Warn,
            review_report: Some(report_path.clone()),
            tm: None,
            tm_query: None,
        };
        assert!(export(&args(csv.clone())).is_err());
        let untouched: std::collections::BTreeMap<i64, String> =
            serde_json::from_slice(&std::fs::read(temp.0.join("pack/zh-CN/text.json")).unwrap())
                .unwrap();
        assert_eq!(untouched.len(), 1);
        assert_eq!(untouched.get(&1).map(String::as_str), Some("药水"));
        let review: Value = serde_json::from_slice(&std::fs::read(&report_path).unwrap()).unwrap();
        assert_eq!(review["terminology"]["errors"], 1);
        assert_eq!(review["terminology"]["issues"][0]["id"], 2);
        assert_eq!(review["terminology"]["issues"][0]["kind"], "missing_term");
        assert_eq!(review["terminology"]["issues"][0]["term"], "Sword");

        std::fs::write(&csv, "id,category,source,translation\n2,item,reviewer,剑\n").unwrap();
        export(&args(csv)).unwrap();
        let updated: std::collections::BTreeMap<i64, String> =
            serde_json::from_slice(&std::fs::read(temp.0.join("pack/zh-CN/text.json")).unwrap())
                .unwrap();
        assert_eq!(updated.get(&2).map(String::as_str), Some("剑"));
        let review: Value = serde_json::from_slice(&std::fs::read(&report_path).unwrap()).unwrap();
        assert_eq!(review["terminology"]["errors"], 0);
    }

    #[test]
    fn unknown_terms_policy_and_tm_query_are_reported() {
        let temp = temp();
        std::fs::write(
            temp.0.join("base/config/Localization_en.json"),
            r#"{"1":{"_iID":1,"_kDes":"Potion"},"2":{"_iID":2,"_kDes":"Mystery Box"}}"#,
        )
        .unwrap();
        let glossary = temp.0.join("glossary.csv");
        std::fs::write(
            &glossary,
            "source,target,category,notes\nPotion,药水,item,示例术语\n",
        )
        .unwrap();
        let tm = temp.0.join("tm.csv");
        std::fs::write(
            &tm,
            "source,translation,category,notes\n\
             Sword,剑,item,first\n\
             Sword,剑,item,first\n\
             Potion,药水,item,\n",
        )
        .unwrap();
        let csv = temp.0.join("import.csv");
        std::fs::write(&csv, "id,translation\n2,神秘箱子\n").unwrap();
        let report_path = temp.0.join("review.json");
        let mut args = Args {
            base: temp.0.join("base"),
            pack: temp.0.join("pack"),
            locale: "zh-CN".into(),
            out: temp.0.join("out"),
            imports: vec![csv],
            strict: false,
            glossary: Some(glossary),
            unknown_terms: UnknownTermPolicy::Error,
            review_report: Some(report_path.clone()),
            tm: Some(tm),
            tm_query: Some("Sword".into()),
        };
        assert!(export(&args).is_err());
        let untouched: std::collections::BTreeMap<i64, String> =
            serde_json::from_slice(&std::fs::read(temp.0.join("pack/zh-CN/text.json")).unwrap())
                .unwrap();
        assert_eq!(untouched.len(), 1);
        let review: Value = serde_json::from_slice(&std::fs::read(&report_path).unwrap()).unwrap();
        assert_eq!(review["terminology"]["issues"][0]["kind"], "unknown_term");
        assert_eq!(review["translation_memory"]["total"], 2);
        assert_eq!(
            review["translation_memory"]["query"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(review["translation_memory"]["query"][0]["target"], "剑");

        args.unknown_terms = UnknownTermPolicy::Warn;
        export(&args).unwrap();
        let review: Value = serde_json::from_slice(&std::fs::read(&report_path).unwrap()).unwrap();
        assert_eq!(review["terminology"]["errors"], 0);
        assert_eq!(review["terminology"]["warnings"], 1);
        let updated: std::collections::BTreeMap<i64, String> =
            serde_json::from_slice(&std::fs::read(temp.0.join("pack/zh-CN/text.json")).unwrap())
                .unwrap();
        assert_eq!(updated.get(&2).map(String::as_str), Some("神秘箱子"));
    }

    #[test]
    fn tm_query_requires_tm_file() {
        let temp = temp();
        let error = export(&Args {
            base: temp.0.join("base"),
            pack: temp.0.join("pack"),
            locale: "zh-CN".into(),
            out: temp.0.join("out"),
            imports: vec![],
            strict: false,
            glossary: None,
            unknown_terms: UnknownTermPolicy::default(),
            review_report: None,
            tm: None,
            tm_query: Some("Sword".into()),
        })
        .unwrap_err();
        assert!(error.contains("--tm-query requires --tm"));
    }

    #[test]
    fn atomic_write_does_not_touch_a_fixed_temporary_symlink() {
        let temp = temp();
        let sentinel = temp.0.join("sentinel");
        std::fs::write(&sentinel, b"untouched").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&sentinel, temp.0.join("out.json.tmp")).unwrap();
        let out = temp.0.join("out.json");
        write_atomic(&out, b"first").unwrap();
        write_atomic(&out, b"second").unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), b"second");
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"untouched");
        assert_eq!(
            std::fs::read_dir(&temp.0)
                .unwrap()
                .filter(|entry| entry
                    .as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains(".tmp"))
                .count(),
            if cfg!(unix) { 1 } else { 0 }
        );
    }

    #[cfg(unix)]
    #[test]
    fn locale_paths_cannot_traverse_or_follow_an_intermediate_symlink() {
        let temp = temp();
        assert!(
            ro3_data::localization::localized_text_path(&temp.0.join("pack"), "../outside")
                .is_err()
        );
        let outside = temp.0.join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, temp.0.join("pack/linked")).unwrap();
        assert!(
            ro3_data::localization::localized_text_path(&temp.0.join("pack"), "linked").is_err()
        );
    }

    use std::time::{SystemTime, UNIX_EPOCH};
}

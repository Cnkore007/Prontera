//! Pure Boss skill-table resolution and scheduling.
//!
//! Candidates come only from `NPCConfig._kSkills`. The original AI scripts are
//! not exported, so numbered variants and the scheduler's timing rules are
//! explicitly inferred from the reference server rather than client protocol.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::{int, number, numbers, GameData};

const REAL_COOLDOWN_MS: i64 = 3_000;
const ONCE_COOLDOWN_MS: i64 = 1_000_000;
const WIPE_DAMAGE: f64 = 9_999_999.0;
const MIN_RECAST_MS: i64 = 1_000;
const DISTANCE_TOLERANCE_M: f32 = 0.5;

/// Inferred scheduling and range options. Defaults match the reference server.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BossSkillOptions {
    pub first_cast_delay_ms: i64,
    pub global_cooldown_ms: i64,
    pub placeholder_cooldown_ms: i64,
    pub phase_hp_percents: [i64; 2],
    pub default_radius: f32,
    pub max_reach: f32,
}

impl Default for BossSkillOptions {
    fn default() -> Self {
        Self {
            first_cast_delay_ms: 3_000,
            global_cooldown_ms: 2_000,
            placeholder_cooldown_ms: 15_000,
            phase_hp_percents: [50, 25],
            default_radius: 5.0,
            max_reach: 15.0,
        }
    }
}

/// The area selected by `_iRelease` and `_iRangeType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BossSkillArea {
    Target,
    AroundSelf,
    AroundTarget,
    Fan,
    Rect,
}

/// One resolved special skill. Timing values are milliseconds.
#[derive(Debug, Clone, PartialEq)]
pub struct BossSkill {
    pub id: i64,
    pub logic: String,
    pub cd_ms: i64,
    pub chant_ms: i64,
    pub action_ms: i64,
    pub public_cd_ms: i64,
    pub from_phase: usize,
    pub to_phase: usize,
    pub once: bool,
    pub area: BossSkillArea,
    pub radius_m: f32,
    pub reach_m: f32,
}

impl BossSkill {
    pub fn busy_ms(&self) -> i64 {
        self.chant_ms + self.action_ms
    }
}

/// Immutable resolved skills and HP thresholds, shared by all units of an NPC.
#[derive(Debug, Clone, PartialEq)]
pub struct BossSkillBook {
    pub family: String,
    pub skills: Vec<BossSkill>,
    pub phases: usize,
    /// Basis points of max HP at or below which the next phase begins.
    pub phase_hp_bp: Vec<i64>,
}

impl BossSkillBook {
    /// Phase thresholds are inclusive: exactly 50% HP enters phase 1.
    pub fn phase_at(&self, hp: i64, max_hp: i64) -> usize {
        if self.phase_hp_bp.is_empty() || max_hp <= 0 {
            return 0;
        }
        let bp = i128::from(hp) * 10_000 / i128::from(max_hp);
        let mut phase = 0;
        for (index, threshold) in self.phase_hp_bp.iter().enumerate() {
            if bp <= i128::from(*threshold) {
                phase = index + 1;
            }
        }
        phase
    }
}

/// A cast selected by [`BossSkillRuntime::tick`]. No protocol or world state is changed here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BossSkillCast {
    pub skill_id: i64,
    pub cast_serial: i64,
    pub busy_ms: i64,
    pub end_ms: i64,
}

/// Per-engagement scheduler state. All time and distance inputs are supplied by the caller.
#[derive(Debug, Clone)]
pub struct BossSkillRuntime {
    pub book: Arc<BossSkillBook>,
    pub options: BossSkillOptions,
    pub ready_ms: Vec<i64>,
    pub last_cast_ms: Vec<i64>,
    pub opener: Vec<bool>,
    pub openers: usize,
    pub engaged: bool,
    pub phase: usize,
    pub cast_serial: i64,
    pub busy_until_ms: i64,
    pub next_special_ms: i64,
}

impl BossSkillRuntime {
    pub fn new(book: impl Into<Arc<BossSkillBook>>, options: BossSkillOptions) -> Self {
        let book = book.into();
        let count = book.skills.len();
        Self {
            book,
            options,
            ready_ms: vec![0; count],
            last_cast_ms: vec![0; count],
            opener: vec![false; count],
            openers: 0,
            engaged: false,
            phase: 0,
            cast_serial: 0,
            busy_until_ms: 0,
            next_special_ms: 0,
        }
    }

    /// Advance the pure scheduler using only the supplied snapshot.
    pub fn tick(
        &mut self,
        now_ms: i64,
        hp: i64,
        max_hp: i64,
        distance_m: f32,
    ) -> Option<BossSkillCast> {
        if self.busy_until_ms > now_ms {
            return None;
        }

        let options = self.options;
        if !self.engaged {
            self.engaged = true;
            let first = now_ms.saturating_add(options.first_cast_delay_ms);
            for (index, skill) in self.book.skills.iter().enumerate() {
                self.ready_ms[index] = if skill.once && skill.from_phase > 0 {
                    i64::MAX
                } else {
                    first
                };
            }
        }

        let target_phase = self.book.phase_at(hp, max_hp);
        while self.phase < target_phase {
            self.phase += 1;
            for (index, skill) in self.book.skills.iter().enumerate() {
                if skill.from_phase == self.phase && !self.opener[index] {
                    self.ready_ms[index] = now_ms;
                    self.opener[index] = true;
                    self.openers += 1;
                } else if self.opener[index] && skill.to_phase < self.phase {
                    self.opener[index] = false;
                    self.openers = self.openers.saturating_sub(1);
                }
            }
        }

        let gap_open = now_ms >= self.next_special_ms;
        if self.openers == 0 && !gap_open {
            return None;
        }

        let mut best: Option<(usize, bool, i64)> = None;
        for (index, skill) in self.book.skills.iter().enumerate() {
            if self.phase < skill.from_phase
                || self.phase > skill.to_phase
                || self.ready_ms[index] > now_ms
            {
                continue;
            }
            let opener = self.opener[index];
            // A pending phase opener owns the rotation: do not fall back to a normal skill
            // merely because that opener is out of reach. It bypasses only the public gap.
            if self.openers > 0 && !opener {
                continue;
            }
            if (!opener && !gap_open) || distance_m > skill.reach_m + DISTANCE_TOLERANCE_M {
                continue;
            }
            let last = self.last_cast_ms[index];
            let replace = match best {
                None => true,
                Some((_, best_opener, best_last)) => {
                    (opener && !best_opener) || (opener == best_opener && last < best_last)
                }
            };
            if replace {
                best = Some((index, opener, last));
            }
        }

        let (index, opener, _) = best?;
        let skill = &self.book.skills[index];
        self.ready_ms[index] = if skill.once {
            i64::MAX
        } else {
            now_ms.saturating_add(skill.cd_ms.max(MIN_RECAST_MS))
        };
        self.last_cast_ms[index] = now_ms;
        if opener {
            self.opener[index] = false;
            self.openers = self.openers.saturating_sub(1);
        }
        let busy_ms = skill.busy_ms().max(0);
        self.busy_until_ms = now_ms.saturating_add(busy_ms);
        self.next_special_ms = now_ms.saturating_add(
            busy_ms
                .saturating_add(options.global_cooldown_ms)
                .max(skill.public_cd_ms),
        );
        self.cast_serial = self.cast_serial.saturating_add(1);
        Some(BossSkillCast {
            skill_id: skill.id,
            cast_serial: self.cast_serial,
            busy_ms,
            end_ms: self.busy_until_ms,
        })
    }

    /// End the encounter: invalidate the cast serial and restart all timing state.
    pub fn reset(&mut self) {
        self.cast_serial = self.cast_serial.saturating_add(1);
        self.ready_ms.fill(0);
        self.last_cast_ms.fill(0);
        self.opener.fill(false);
        self.openers = 0;
        self.engaged = false;
        self.phase = 0;
        self.busy_until_ms = 0;
        self.next_special_ms = 0;
    }
}

#[derive(Debug, Clone)]
struct Candidate {
    id: i64,
    row: Value,
    logic: String,
    cd_ms: i64,
    wipe: bool,
}

/// Resolves and caches the pure Boss skill subset for NPC ids.
pub struct BossSkillSets<'a> {
    data: &'a GameData,
    options: BossSkillOptions,
    cache: Mutex<HashMap<i64, Option<Arc<BossSkillBook>>>>,
}

impl<'a> BossSkillSets<'a> {
    pub fn new(data: &'a GameData, options: BossSkillOptions) -> Self {
        Self {
            data,
            options,
            cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn for_npc(&self, npc_id: i64, normal_skill: i64) -> Option<Arc<BossSkillBook>> {
        if let Some(cached) = self
            .cache
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .get(&npc_id)
        {
            return cached.clone();
        }
        let resolved = self.resolve(npc_id, normal_skill).map(Arc::new);
        self.cache
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .insert(npc_id, resolved.clone());
        resolved
    }

    fn resolve(&self, npc_id: i64, normal_skill: i64) -> Option<BossSkillBook> {
        let npc = self.data.row("NPCConfig", npc_id)?;
        if int(npc, "_iNPCType") != 1 || !matches!(int(npc, "_iNPCSubType"), 3 | 4 | 6) {
            return None;
        }
        let Value::Array(listed) = npc.get("_kSkills")? else {
            return None;
        };
        let mut ids = Vec::new();
        let mut seen = HashSet::new();
        for value in listed {
            let id = number(value).map(|value| value as i64)?;
            if seen.insert(id) {
                ids.push(id);
            }
        }
        if ids.is_empty() {
            return None;
        }

        let mut candidates = Vec::new();
        for id in ids {
            if id == normal_skill {
                continue;
            }
            let Some(row) = self.data.row("SkillConfig", id) else {
                continue;
            };
            if int(row, "_iIsNormalAtk") == 1
                || crate::is_named_swing(row)
                || int(row, "_iDmgType") == 3
                || int(row, "_iActionTime") + int(row, "_iChantFix") + int(row, "_iChantVar") <= 0
                || int(row, "_iScriptShow") <= 0
                || !self.castable(row)
            {
                continue;
            }
            let logic = row
                .get("_kScriptLogic")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            candidates.push(Candidate {
                id,
                row: row.clone(),
                logic,
                cd_ms: int(row, "_iCD"),
                wipe: is_wipe(row),
            });
        }
        if candidates.is_empty() {
            return None;
        }

        // Placeholder detection deliberately happens before wipe rows are removed.
        let placeholder = candidates
            .iter()
            .all(|candidate| candidate.cd_ms < REAL_COOLDOWN_MS);
        candidates.retain(|candidate| {
            candidate.cd_ms > 0 && (placeholder || candidate.cd_ms >= REAL_COOLDOWN_MS)
        });
        if candidates.is_empty() {
            return None;
        }

        let tiers = phase_tiers(&candidates);
        let mut kept: Vec<(Candidate, Option<(usize, bool)>)> = candidates
            .into_iter()
            .zip(tiers)
            .filter(|(candidate, _)| !candidate.wipe)
            .collect();
        if kept.is_empty() {
            return None;
        }
        let once = kept
            .iter()
            .any(|(candidate, _)| candidate.cd_ms >= ONCE_COOLDOWN_MS);
        let max_tier = kept
            .iter()
            .filter_map(|(_, tier)| tier.map(|(tier, _)| tier + 1))
            .max()
            .unwrap_or(1);
        let max_phases = self.options.phase_hp_percents.len() + 1;
        let phases = max_phases.min(max_tier.max(if once { 2 } else { 1 }));
        kept.sort_by_key(|(candidate, _)| candidate.id);

        let skills = kept
            .into_iter()
            .map(|(candidate, tier)| {
                let (mut from_phase, mut to_phase) = (0, usize::MAX);
                if phases > 1 {
                    if let Some((tier, last)) = tier {
                        from_phase = tier.min(phases - 1);
                        to_phase = if last || tier >= phases - 1 {
                            usize::MAX
                        } else {
                            tier
                        };
                    }
                }
                let is_once = candidate.cd_ms >= ONCE_COOLDOWN_MS;
                if is_once {
                    from_phase = 1.min(phases - 1);
                    to_phase = usize::MAX;
                }
                self.build_skill(candidate, placeholder, from_phase, to_phase, is_once)
            })
            .collect::<Vec<_>>();

        let mut thresholds = self
            .options
            .phase_hp_percents
            .iter()
            .map(|percent| (*percent).clamp(1, 99) * 100)
            .collect::<Vec<_>>();
        thresholds.sort_unstable_by(|left, right| right.cmp(left));
        thresholds.truncate(phases.saturating_sub(1));
        Some(BossSkillBook {
            family: "listed".to_string(),
            skills,
            phases,
            phase_hp_bp: thresholds,
        })
    }

    fn castable(&self, row: &Value) -> bool {
        let damage = numbers(row, "_kDamageParam1")
            .iter()
            .chain(numbers(row, "_kDamageParam2").iter())
            .any(|value| *value > 0.0);
        let buff = ["_kBuff1", "_kBuff2"].iter().any(|field| {
            row.get(*field)
                .and_then(Value::as_array)
                .is_some_and(|values| !values.is_empty())
        });
        let summoned = row
            .get("_kLogicData")
            .and_then(Value::as_array)
            .and_then(|values| values.first())
            .and_then(crate::int_value)
            .filter(|id| *id > 0);
        let summon_or_ground = summoned.is_some_and(|id| {
            self.data
                .row("NPCConfig", id)
                .is_some_and(|npc| matches!(int(npc, "_iNPCType"), 1 | 4))
        });
        damage || buff || summon_or_ground
    }

    fn build_skill(
        &self,
        candidate: Candidate,
        placeholder: bool,
        from_phase: usize,
        to_phase: usize,
        once: bool,
    ) -> BossSkill {
        let row = &candidate.row;
        let cd_ms = if placeholder {
            candidate.cd_ms.max(self.options.placeholder_cooldown_ms)
        } else {
            candidate.cd_ms
        };
        let chant_ms = (int(row, "_iChantFix") + int(row, "_iChantVar")).max(0);
        let action_ms = int(row, "_iActionTime").max(0);
        let public_cd_ms = numbers(row, "_iPubCD")
            .first()
            .map(|value| *value as i64)
            .unwrap_or(0);
        let range = numbers(row, "_kRange");
        let area = shape(row);
        let is_area = int(row, "_iRangeType") == 2;
        let row_radius = range
            .first()
            .filter(|value| **value >= 100.0)
            .map(|value| *value as f32 / 100.0)
            .unwrap_or(0.0);
        let show_radius = self
            .data
            .skill_template(int(row, "_iScriptShow"))
            .and_then(|template| template.get("m_fAtkRange"))
            .and_then(number)
            .filter(|value| *value > 0.5)
            .map(|value| value as f32)
            .unwrap_or(0.0);
        let max_reach = self.options.max_reach.max(0.0);
        let radius_m = (if row_radius > 0.0 {
            row_radius
        } else if show_radius > 0.0 {
            show_radius
        } else {
            self.options.default_radius
        })
        .min(max_reach * 2.0)
        .max(0.0);
        let distance_m = int(row, "_iDistanceMax") as f32 / 100.0;
        let reach_m = match area {
            BossSkillArea::Target | BossSkillArea::AroundTarget if !is_area => {
                if distance_m > 0.0 && distance_m <= max_reach {
                    distance_m.max(2.0)
                } else {
                    max_reach
                }
            }
            _ => radius_m.min(max_reach),
        };
        BossSkill {
            id: candidate.id,
            logic: candidate.logic,
            cd_ms,
            chant_ms,
            action_ms,
            public_cd_ms,
            from_phase,
            to_phase,
            once,
            area,
            radius_m,
            reach_m,
        }
    }
}

fn shape(row: &Value) -> BossSkillArea {
    let area = int(row, "_iRangeType") == 2;
    match int(row, "_iRelease") {
        4 => BossSkillArea::Fan,
        3 | 5 | 6 | 7 => BossSkillArea::Rect,
        8 => BossSkillArea::AroundTarget,
        1 if area => BossSkillArea::AroundSelf,
        1 => BossSkillArea::Target,
        release if area || matches!(release, 0 | 2) && int(row, "_iTargetMax") > 1 => {
            BossSkillArea::AroundSelf
        }
        _ => BossSkillArea::Target,
    }
}

fn is_wipe(row: &Value) -> bool {
    ["_kDamageParam1", "_kDamageParam2"].iter().any(|field| {
        numbers(row, field)
            .iter()
            .any(|value| *value >= WIPE_DAMAGE)
    })
}

/// `base` plus a final digit 1..9; the bare base is tier zero.
fn numbered(logic: &str) -> (String, u32) {
    let mut chars = logic.chars().rev();
    if let Some(last) = chars.next().filter(|last| matches!(last, '1'..='9')) {
        let prefix: String = chars.rev().collect();
        let base = prefix.strip_suffix('_').unwrap_or(&prefix);
        if base
            .chars()
            .last()
            .is_some_and(|value| value.is_ascii_alphabetic())
        {
            return (base.to_string(), last.to_digit(10).unwrap_or(0));
        }
    }
    (logic.to_string(), 0)
}

fn phase_tiers(candidates: &[Candidate]) -> Vec<Option<(usize, bool)>> {
    let mut tiers = vec![None; candidates.len()];
    let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (index, candidate) in candidates.iter().enumerate() {
        let (base, _) = numbered(&candidate.logic);
        groups
            .entry(base.to_ascii_lowercase())
            .or_default()
            .push(index);
    }
    for (base, members) in groups {
        if base.is_empty() || base.ends_with("skill") {
            continue;
        }
        let mut by_number = BTreeMap::new();
        for index in members {
            let (_, number) = numbered(&candidates[index].logic);
            by_number.entry(number).or_insert(index);
        }
        if !(2..=4).contains(&by_number.len()) {
            continue;
        }
        let members = by_number.into_values().collect::<Vec<_>>();
        let Some(last_kept) = members.iter().rposition(|index| !candidates[*index].wipe) else {
            continue;
        };
        for (position, index) in members.into_iter().take(last_kept + 1).enumerate() {
            tiers[index] = Some((position, position == last_kept));
        }
    }
    tiers
}

#[cfg(test)]
mod tests;

//! Pure Boss skill-table resolution and scheduling.
//!
//! Most candidates come from `NPCConfig._kSkills`. Ilmata's server-only AI
//! scripts instead select exported `SkillConfig` id blocks by `_iAISpecial`;
//! those families are reconstructed from the reference server. Numbered
//! variants and the scheduler's timing rules are explicitly inferred from the
//! reference server rather than client protocol.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::boss_skill_effects::{
    displacement, ground_warnings, hit_points_ms, hit_rings, BossHitRing, BossSkillWarning,
};
use crate::{int, number, numbers, GameData};

const REAL_COOLDOWN_MS: i64 = 3_000;
const ONCE_COOLDOWN_MS: i64 = 1_000_000;
const WIPE_DAMAGE: f64 = 9_999_999.0;
const MIN_RECAST_MS: i64 = 1_000;
const DISTANCE_TOLERANCE_M: f32 = 0.5;

struct IlmataFamily {
    ai: &'static str,
    from: i64,
    to: i64,
    logic_prefix: &'static str,
}

// Easy precedes Hard because `kunBenSecStatEasy` starts with `kunBenSecStat`.
const ILMATA_FAMILIES: [IlmataFamily; 4] = [
    IlmataFamily {
        ai: "kunBenSecStatEasy",
        from: 6104600,
        to: 6106199,
        logic_prefix: "S01_gve01_Stat2_",
    },
    IlmataFamily {
        ai: "kunBenSecStat",
        from: 6100000,
        to: 6104399,
        logic_prefix: "S01_gve01_Stat2_",
    },
    IlmataFamily {
        ai: "KunBenBoss_GVE",
        from: 6001000,
        to: 6009999,
        logic_prefix: "",
    },
    IlmataFamily {
        ai: "Kun_GVE",
        from: 6021000,
        to: 6025999,
        logic_prefix: "",
    },
];

// These rows are cast by the encounter scripts, not the generic rotation.
// Castable rows stay in the book at an unreachable phase for script adapters;
// rows the generic combat pipeline cannot play (for example the zero-show
// elite/summon skills) remain omitted and are invoked directly by the encounter.
const ILMATA_SCRIPT_STEMS: [&str; 4] = [
    "S01_gve01_skill08_",
    "S01_gve01_skill09_",
    "S01_gve01kun_skill03_",
    "S01_gve01kun_skill04_",
];
const WHALE_BACK_SCRIPT_STEMS: [&str; 11] = [
    "S01_gve01_Stat2_skill08_",
    "S01_gve01_Stat2_skill31_",
    "S01_gve01_Stat2_skill45_",
    "S01_gve01_Stat2_skill32_",
    "S01_gve01_Stat2_skill55_",
    "S01_gve01_Stat2_skill09_",
    "S01_gve01_Stat2_skill10_",
    "S01_gve01_Stat2_skill60_",
    "S01_gve01_Stat2_skill61_",
    "S01_gve01_Stat2_skill25_",
    "S01_gve01_Stat2_skill12_",
];

// Field-MVP rows whose original server script supplied the NPC id.
const RECONSTRUCTED_SUMMONS: [(i64, i64); 10] = [
    (5_209_701, 5_001_035),
    (5_209_901, 5_001_036),
    (5_213_101, 5_001_037),
    (5_207_101, 5_001_031),
    (5_208_601, 5_001_032),
    (5_212_401, 5_001_039),
    (5_210_601, 5_001_042),
    (5_210_801, 5_001_042),
    (5_209_401, 5_001_033),
    (5_213_701, 5_001_040),
];

/// Inferred scheduling and range options. Defaults match the reference server.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BossSkillOptions {
    pub first_cast_delay_ms: i64,
    pub global_cooldown_ms: i64,
    pub placeholder_cooldown_ms: i64,
    pub phase_hp_percents: [i64; 2],
    pub default_radius: f32,
    pub max_reach: f32,
    pub max_hits_per_cast: usize,
    pub summon_count: i32,
    pub summon_life_ms: i64,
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
            max_hits_per_cast: 6,
            summon_count: 3,
            summon_life_ms: 30_000,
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

/// One `_kBuff1`/`_kBuff2` tuple: config id, chance per 10000 and duration ms.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BossSkillBuff {
    pub id: i32,
    pub chance: f64,
    pub duration_ms: i64,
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
    pub damages: bool,
    pub hits_players: bool,
    pub self_buffs: Vec<BossSkillBuff>,
    pub hostile_buffs: Vec<BossSkillBuff>,
    pub summon_npc: i32,
    pub summon_count: i32,
    pub summon_life_ms: i64,
    pub summon_blast: i32,
    pub ground_npc: i32,
    pub ground_life_ms: i64,
    pub ground_blast: i32,
    pub hit_ms: Vec<i64>,
    pub ground_warnings: Vec<BossSkillWarning>,
    pub hit_rings: Vec<BossHitRing>,
    pub charge_effect: i32,
    pub charge_ms: i32,
    pub push_effect: i32,
    pub push_ms: i32,
    pub push_distance: f32,
}

impl BossSkill {
    pub fn busy_ms(&self) -> i64 {
        self.chant_ms + self.action_ms + i64::from(self.charge_ms)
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
    pub consumed: Vec<bool>,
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
            consumed: vec![false; count],
            opener: vec![false; count],
            openers: 0,
            engaged: false,
            phase: 0,
            cast_serial: 0,
            busy_until_ms: 0,
            next_special_ms: 0,
        }
    }

    /// Start the first-cast delay once per engagement.
    pub fn engage(&mut self, now_ms: i64) {
        if self.engaged {
            return;
        }
        self.engaged = true;
        let first = now_ms.saturating_add(self.options.first_cast_delay_ms);
        for (index, skill) in self.book.skills.iter().enumerate() {
            self.ready_ms[index] = if skill.once && skill.from_phase > 0 {
                i64::MAX
            } else {
                first
            };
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

        self.engage(now_ms);

        let options = self.options;
        let target_phase = self.book.phase_at(hp, max_hp);
        while self.phase < target_phase {
            self.phase += 1;
            for (index, skill) in self.book.skills.iter().enumerate() {
                if skill.from_phase == self.phase && !self.opener[index] && !self.consumed[index] {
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
        self.consumed[index] = true;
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
        self.consumed.fill(false);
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
    script_owned: bool,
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

    /// Resolve one script-owned row without requiring it to survive the generic
    /// rotation filters. Used by encounter directors such as Melody's Harp.
    pub fn script_skill(&self, id: i64) -> Option<BossSkill> {
        let row = self.data.row("SkillConfig", id)?;
        if int(row, "_iIsNormalAtk") == 1
            || int(row, "_iActionTime") + int(row, "_iChantFix") + int(row, "_iChantVar") <= 0
            || int(row, "_iScriptShow") <= 0
        {
            return None;
        }
        Some(
            self.build_skill(
                Candidate {
                    id,
                    row: row.clone(),
                    logic: row
                        .get("_kScriptLogic")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    cd_ms: int(row, "_iCD"),
                    wipe: is_wipe(row),
                    script_owned: true,
                },
                false,
                0,
                usize::MAX,
                false,
            ),
        )
    }

    fn resolve(&self, npc_id: i64, normal_skill: i64) -> Option<BossSkillBook> {
        let npc = self.data.row("NPCConfig", npc_id)?;
        if int(npc, "_iNPCType") != 1 || !matches!(int(npc, "_iNPCSubType"), 3 | 4 | 6) {
            return None;
        }
        let (ids, family) = if let Some((ids, family)) = self.ilmata_rows(npc) {
            (ids, family)
        } else {
            let Value::Array(listed) = npc.get("_kSkills")? else {
                return None;
            };
            let mut ids = Vec::new();
            let mut seen = HashSet::new();
            for value in listed {
                let id = number(value).map(|value| value as i64)?;
                if seen.insert(id) {
                    ids.push((id, false));
                }
            }
            (ids, "listed".to_string())
        };
        if ids.is_empty() {
            return None;
        }

        let mut candidates = Vec::new();
        for (id, script_owned) in ids {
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
                script_owned,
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
                let script_owned = candidate.script_owned;
                let mut skill =
                    self.build_skill(candidate, placeholder, from_phase, to_phase, is_once);
                if script_owned {
                    skill.from_phase = usize::MAX;
                    skill.to_phase = usize::MAX;
                }
                skill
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
            family,
            skills,
            phases,
            phase_hp_bp: thresholds,
        })
    }

    fn ilmata_rows(&self, npc: &Value) -> Option<(Vec<(i64, bool)>, String)> {
        let ai = npc.get("_iAISpecial").and_then(Value::as_str)?;
        for family in &ILMATA_FAMILIES {
            let Some(prefix) = ai.get(..family.ai.len()) else {
                continue;
            };
            if !prefix.eq_ignore_ascii_case(family.ai) {
                continue;
            }
            let variant = ai[family.ai.len()..]
                .trim_start_matches('_')
                .to_ascii_lowercase();
            if !matches!(variant.as_str(), "" | "easy" | "normal") {
                continue;
            }
            let mut logic = BTreeMap::new();
            for row in self.data.table("SkillConfig").values() {
                let id = int(row, "_iID");
                if (family.from..=family.to).contains(&id) {
                    let script = row
                        .get("_kScriptLogic")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if script.starts_with(family.logic_prefix) {
                        logic.insert(id, script.to_string());
                    }
                }
            }
            if logic.is_empty() {
                return Some((Vec::new(), format!("Ilmata {ai}")));
            }

            // A row explicitly listed by an NPC belongs to that NPC, even when
            // its id also falls inside an Ilmata script's reconstructed block.
            let mut shadow = HashSet::new();
            for row in self.data.table("NPCConfig").values() {
                let Some(Value::Array(listed)) = row.get("_kSkills") else {
                    continue;
                };
                for value in listed {
                    if let Some(id) = number(value) {
                        shadow.insert(id as i64);
                    }
                }
            }
            logic.retain(|id, _| !shadow.contains(id));

            let bases = logic.values().cloned().collect::<HashSet<_>>();
            let own = match variant.as_str() {
                "easy" => "_2",
                "normal" => "_3",
                _ => "",
            };
            let replaced = logic
                .values()
                .filter(|logic| {
                    own.len() > 1
                        && logic.ends_with(own)
                        && bases.contains(&logic[..logic.len() - 2])
                })
                .map(|logic| logic[..logic.len() - 2].to_string())
                .collect::<HashSet<_>>();
            let rows = logic
                .into_iter()
                .filter_map(|(id, logic)| {
                    let variant = ilmata_variant(&logic, &bases);
                    let selected = if variant.is_empty() {
                        !replaced.contains(&logic)
                    } else {
                        variant == own
                    };
                    selected.then(|| (id, ilmata_script_owned(&logic)))
                })
                .collect();
            return Some((rows, format!("Ilmata {ai}")));
        }
        None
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
        let summoned = self.summoned_npc(row);
        let summon_or_ground = summoned > 0
            && self
                .data
                .row("NPCConfig", summoned)
                .is_some_and(|npc| matches!(int(npc, "_iNPCType"), 1 | 4));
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
            BossSkillArea::Target | BossSkillArea::AroundTarget => {
                if distance_m > 0.0 && distance_m <= max_reach {
                    distance_m.max(2.0)
                } else {
                    max_reach
                }
            }
            _ => radius_m.min(max_reach),
        };
        let damage = numbers(row, "_kDamageParam1")
            .iter()
            .chain(numbers(row, "_kDamageParam2").iter())
            .any(|value| *value > 0.0);
        let buff1 = buff_tuples(row, "_kBuff1");
        let buff2 = buff_tuples(row, "_kBuff2");
        let beneficial = buff2
            .iter()
            .copied()
            .filter(|buff| {
                self.data
                    .row("BuffConfig", i64::from(buff.id))
                    .is_some_and(|row| int(row, "_iType") == 1)
            })
            .collect::<Vec<_>>();
        let hostile_buffs = buff2
            .into_iter()
            .filter(|buff| !beneficial.contains(buff))
            .collect::<Vec<_>>();
        let mut self_buffs = buff1;
        self_buffs.extend(beneficial.iter().copied());
        let damages = (!hostile_buffs.is_empty() || beneficial.is_empty()) && damage;
        let hits_players = damages || !hostile_buffs.is_empty();
        let summon_npc = self.summon_npc(row);
        let summon_blast = self.npc_blast(summon_npc);
        let summon_count = self.summon_count(row, summon_npc);
        let summon_life_ms = self.summon_life_ms(summon_npc, summon_blast);
        let ground_npc = self.ground_npc(row);
        let ground_blast = self.npc_blast(ground_npc);
        let ground_life_ms = if ground_npc > 0 {
            action_ms.max(3_000)
        } else {
            0
        };
        let hit_ms = hit_points_ms(
            row,
            self.data,
            chant_ms,
            action_ms,
            self.options.max_hits_per_cast,
        );
        let ground_warnings = ground_warnings(row, self.data, chant_ms, action_ms, &hit_ms);
        let hit_rings = if area == BossSkillArea::AroundSelf {
            hit_rings(row, self.data, chant_ms, action_ms, &hit_ms)
        } else {
            Vec::new()
        };
        let move_effect = displacement(row, self.data);
        let (charge_effect, charge_ms, push_effect, push_ms, push_distance) = match move_effect {
            Some(crate::boss_skill_effects::BossDisplacement {
                kind: crate::boss_skill_effects::BossDisplacementKind::Charge,
                effect,
                ms,
                ..
            }) => (effect, ms, 0, 0, 0.0),
            Some(crate::boss_skill_effects::BossDisplacement {
                kind: crate::boss_skill_effects::BossDisplacementKind::Push,
                effect,
                ms,
                distance,
            }) => (0, 0, effect, ms, distance),
            None => (0, 0, 0, 0, 0.0),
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
            damages,
            hits_players,
            self_buffs,
            hostile_buffs,
            summon_npc,
            summon_count,
            summon_life_ms,
            summon_blast,
            ground_npc,
            ground_life_ms,
            ground_blast,
            hit_ms,
            ground_warnings,
            hit_rings,
            charge_effect,
            charge_ms,
            push_effect,
            push_ms,
            push_distance,
        }
    }

    fn summoned_npc(&self, row: &Value) -> i64 {
        let listed = row
            .get("_kLogicData")
            .and_then(Value::as_array)
            .and_then(|values| values.first())
            .and_then(number)
            .filter(|npc| *npc > 0.0)
            .map(|npc| npc as i64);
        listed.unwrap_or_else(|| {
            let id = int(row, "_iID");
            RECONSTRUCTED_SUMMONS
                .iter()
                .find_map(|(skill, npc)| (*skill == id).then_some(*npc))
                .unwrap_or(0)
        })
    }

    fn summon_npc(&self, row: &Value) -> i32 {
        let npc = self.summoned_npc(row);
        self.data
            .row("NPCConfig", npc)
            .filter(|npc| int(npc, "_iNPCType") == 1)
            .map_or(0, |_| npc as i32)
    }

    fn ground_npc(&self, row: &Value) -> i32 {
        let npc = self.summoned_npc(row);
        self.data
            .row("NPCConfig", npc)
            .filter(|npc| int(npc, "_iNPCType") == 4)
            .map_or(0, |_| npc as i32)
    }

    fn npc_blast(&self, npc: i32) -> i32 {
        if npc <= 0 {
            return 0;
        }
        self.data
            .row("NPCConfig", i64::from(npc))
            .map(|row| int(row, "_kRespawnSkill"))
            .filter(|skill| *skill > 0 && self.data.row("SkillConfig", *skill).is_some())
            .unwrap_or(0) as i32
    }

    fn summon_count(&self, row: &Value, npc: i32) -> i32 {
        if npc <= 0 {
            return 0;
        }
        row.get("_kDescData")
            .and_then(Value::as_array)
            .and_then(|values| values.get(1))
            .and_then(number)
            .filter(|count| *count >= 1.0 && *count <= 10.0 && count.fract() == 0.0)
            .map_or(self.options.summon_count, |count| count as i32)
    }

    fn summon_life_ms(&self, npc: i32, blast: i32) -> i64 {
        if npc > 0 {
            if let Some(npc) = self.data.row("NPCConfig", i64::from(npc)) {
                for born in npc
                    .get("_kBornEventBuff")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let Some(tuple) = born.as_array() else {
                        continue;
                    };
                    if tuple.first().and_then(number) == Some(5002801.0)
                        && tuple.get(1).and_then(number).is_some_and(|ms| ms > 0.0)
                    {
                        return tuple[1].as_f64().unwrap_or(0.0) as i64;
                    }
                }
            }
        }
        if blast > 0 {
            if let Some(row) = self.data.row("SkillConfig", i64::from(blast)) {
                if let Some(seconds) = row
                    .get("_kDescData")
                    .and_then(Value::as_array)
                    .and_then(|values| values.get(1))
                    .and_then(number)
                    .filter(|seconds| *seconds > 0.0)
                {
                    return (seconds * 1_000.0) as i64;
                }
                let action = int(row, "_iActionTime");
                if action > 0 {
                    return action;
                }
            }
        }
        self.options.summon_life_ms
    }
}

fn buff_tuples(row: &Value, field: &str) -> Vec<BossSkillBuff> {
    let Some(Value::Array(items)) = row.get(field) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let tuple = item.as_array()?;
            if tuple.len() < 3 {
                return None;
            }
            let id = number(tuple.first()?)? as i32;
            (id > 0).then_some(BossSkillBuff {
                id,
                chance: tuple.get(1).and_then(number).unwrap_or(0.0),
                duration_ms: tuple.get(2).and_then(number).unwrap_or(0.0) as i64,
            })
        })
        .collect()
}

fn ilmata_variant(logic: &str, bases: &HashSet<String>) -> String {
    if logic.len() > 2
        && logic.as_bytes()[logic.len() - 2] == b'_'
        && matches!(logic.as_bytes()[logic.len() - 1], b'2' | b'3')
        && bases.contains(&logic[..logic.len() - 2])
    {
        logic[logic.len() - 2..].to_string()
    } else {
        String::new()
    }
}

fn ilmata_script_owned(logic: &str) -> bool {
    ILMATA_SCRIPT_STEMS
        .iter()
        .chain(WHALE_BACK_SCRIPT_STEMS.iter())
        .any(|stem| logic.starts_with(stem))
}

fn shape(row: &Value) -> BossSkillArea {
    let area = int(row, "_iRangeType") == 2;
    match int(row, "_iRelease") {
        4 => BossSkillArea::Fan,
        3 | 5 | 6 | 7 => BossSkillArea::Rect,
        8 => BossSkillArea::AroundTarget,
        1 if area => BossSkillArea::AroundTarget,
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

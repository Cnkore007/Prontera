//! Player attributes: the client's stat pipeline and a character's own contributions.
//!
//! Ported from `server/Game/Character/StatCalculator.cs` and
//! `CharacterStatsService.AddOwnAttributes`/`BuildStats` (equipment, cards, buffs and
//! talents are not ported yet, so they contribute nothing; the ASPD/cast-speed overflow
//! rules are).
//!
//! The client's `LC_DAL_PlayerInfo._refreshFinalLocalVal` groups every attribute under the
//! root named by its `AttributeConfig._iPreAttri` and reads `_iCalculateType` (1 Base,
//! 2 BasePerAdd, 3 BuffValueAdd, 4 BuffPerAdd, 6 OtherPerAdd; anything else counts as 1)
//! and `_iDataType` (1: /10000, 2: /100). Values are summed per type without intermediate
//! rounding, then `final = B1 * (1 + B2 + B6) * (1 + B4) + B3`; integer attributes round
//! like the client's display (`Math.Ceiling` for integer data).

use std::collections::HashMap;

use serde_json::Value;

use crate::{int, pairs, GameData};

/// AttributeConfig ids the stat paths name.
pub mod attr {
    pub const STR: i32 = 1;
    pub const AGI: i32 = 2;
    pub const VIT: i32 = 3;
    pub const INT: i32 = 4;
    pub const DEX: i32 = 5;
    pub const LUK: i32 = 6;
    pub const MAX_HP: i32 = 101;
    pub const MAX_SP: i32 = 102;
    /// Physical attack (`AttributeId.Atk`).
    pub const ATK: i32 = 103;
    /// Magic attack (`AttributeId.Matk`).
    pub const MATK: i32 = 104;
    /// Physical defense (`AttributeId.Def`).
    pub const DEF: i32 = 105;
    /// Magic defense (`AttributeId.Mdef`).
    pub const MDEF: i32 = 106;
    /// Hit (`AttributeId.Hit`).
    pub const HIT: i32 = 109;
    /// Dodge (`AttributeId.Flee`).
    pub const FLEE: i32 = 110;
    /// Crit (`AttributeId.Cri`).
    pub const CRI: i32 = 111;
    /// Crit resistance (`AttributeId.ResCri`).
    pub const RES_CRI: i32 = 112;
    pub const SPEED: i32 = 113;
    pub const BASE_ASPD: i32 = 115;
    /// Cast speed (`AttributeId.CastSpeed`).
    pub const CAST_SPEED: i32 = 116;
    /// Variable chant time, flat ms (`AttributeId.VarChant`).
    pub const VAR_CHANT: i32 = 201;
    /// Variable chant time per 10000 (`AttributeId.PerVarChant`).
    pub const PER_VAR_CHANT: i32 = 202;
    /// Buff variable chant time per 10000 (`AttributeId.BuffPerVarChant`, Card: Phen).
    pub const BUFF_PER_VAR_CHANT: i32 = 1335;
    /// Fixed chant time, flat ms (`AttributeId.FixChant`).
    pub const FIX_CHANT: i32 = 203;
    /// Fixed chant time per 10000 (`AttributeId.PerFixChant`).
    pub const PER_FIX_CHANT: i32 = 204;
    /// Skill cooldown reduction per 10000 (`AttributeId.PerCd`).
    pub const PER_CD: i32 = 205;
    /// Public/global cooldown reduction per 10000 (`AttributeId.PerPubCd`).
    pub const PER_PUB_CD: i32 = 206;
    /// SP cost deduction, flat (`AttributeConfig` 1231 sp_dedution).
    pub const SP_DEDUCTION: i32 = 1231;
    /// SP cost deduction per 10000 (`AttributeConfig` 1232 per_sp_dedution).
    pub const PER_SP_DEDUCTION: i32 = 1232;
    pub const HP: i32 = 2000;
    pub const SP: i32 = 2001;
    pub const LEVEL: i32 = 2002;
    /// The unspent shield a role's live shield buffs hold (`BuffService` property 2003).
    pub const SHIELD: i32 = 2003;
    /// Shield efficiency per 10000 (`per_shieldbonus`, `SkillShieldRules.ShieldBonus`).
    pub const PER_SHIELD_BONUS: i32 = 1205;
}

/// The ids always present in a player entity's property list, even when no table
/// contributes to them (`CharacterStatsService.SelfProperties`).
pub const SELF_PROPERTIES: [i32; 25] = [
    1, 2, 3, 4, 5, 6, 101, 102, 103, 104, 105, 106, 107, 108, 109, 110, 111, 112, 113, 114, 115,
    116, 2000, 2001, 2002,
];

/// Walk speed when nothing gives attribute 113 (`RoleSessionService.DefaultSpeed`).
pub const DEFAULT_SPEED: f64 = 700.0;

/// Base attack speed when nothing gives attribute 115 (`CharacterStatsService.BuildStats`).
pub const DEFAULT_BASE_ASPD: f64 = 100.0;

/// Grouped attributes read through their members (`AttributeConfig` 23 "PATK/MATK",
/// 24 "PDEF/MDEF", 30 "Other Elemental Damage Reduction%", 31 "Crowd Control Resistance").
const GROUPED_ATTRIBUTES: [i32; 4] = [23, 24, 30, 31];

/// Final attribute values (property data) and the pre-percentage part the client previews
/// from (`baseData`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StatSheet {
    pub data: HashMap<i32, i64>,
    pub base: HashMap<i32, i64>,
}

impl StatSheet {
    pub fn value(&self, id: i32) -> i64 {
        self.data.get(&id).copied().unwrap_or(0)
    }

    /// `baseData`: the pre-percentage value, or the final value when the sheet has none.
    pub fn base_value(&self, id: i32) -> i64 {
        self.base
            .get(&id)
            .copied()
            .unwrap_or_else(|| self.value(id))
    }
}

/// One `AttributeConfig` row as the pipeline reads it.
#[derive(Debug, Clone, Copy)]
struct Meta {
    root: i32,
    /// 1 Base, 2 BasePerAdd, 3 BuffValueAdd, 4 BuffPerAdd, 6 OtherPerAdd.
    calc: usize,
    data_type: i64,
}

impl GameData {
    /// Speed past its cap turns into damage (`CharacterStatsService.ApplySpeedOverflow`):
    /// ASPD (115) above `FinalAtkSpdThdAndCastSpdThd[0]` adds the target of
    /// `OverflowAtkSpd2PhysDmgR` and cast speed (116) above `[1]` adds the one of
    /// `OverflowCastSpd2MagicDmgR`; every whole step of excess gives its per-step value, up
    /// to the rule's cap. The tables are optional: without them nothing changes.
    pub fn apply_speed_overflow(&self, raw: &mut HashMap<i32, f64>, sheet: StatSheet) -> StatSheet {
        let params = self.table("PublicParamConfig");
        let Some(limits) = params
            .get("FinalAtkSpdThdAndCastSpdThd")
            .and_then(number_array)
            .filter(|limits| limits.len() >= 2)
        else {
            return sheet;
        };
        let mut changed = false;
        for (key, threshold) in [
            ("OverflowAtkSpd2PhysDmgR", limits[0]),
            ("OverflowCastSpd2MagicDmgR", limits[1]),
        ] {
            let Some(rule) = params.get(key).and_then(number_array) else {
                continue;
            };
            if rule.len() < 5 {
                continue;
            }
            let (source, step, target, per_step, cap) =
                (rule[0] as i32, rule[1], rule[2] as i32, rule[3], rule[4]);
            let excess = sheet.value(source) as f64 - threshold;
            if excess <= 0.0 || step <= 0.0 {
                continue;
            }
            let bonus = (excess / step).floor() * per_step;
            *raw.entry(target).or_insert(0.0) += bonus.min(cap);
            changed = true;
        }
        if changed {
            self.compute_stats(raw)
        } else {
            sheet
        }
    }

    /// The client's attribute pipeline over raw contributions (`StatCalculator.Compute`).
    pub fn compute_stats(&self, raw: &HashMap<i32, f64>) -> StatSheet {
        let metas = self.stat_metas();
        let mut sheet = StatSheet::default();
        let mut groups: HashMap<i32, [f64; 7]> = HashMap::new();
        for (&id, &value) in raw {
            let meta = metas.get(&id).copied();
            let root = meta.map(|meta| meta.root).unwrap_or(0);
            if root == 0 {
                // Not part of a group (client-derived values such as 117-119): sent as is.
                // A root row names itself in `_iPreAttri` (101 -> 101), so it reaches the
                // group path below and its own value becomes B1.
                sheet.data.insert(id, round_half_even(value) as i64);
                sheet.base.insert(id, value.floor() as i64);
                continue;
            }
            let meta = meta.expect("a root implies a meta row");
            let bucket = groups.entry(root).or_insert([0.0; 7]);
            bucket[meta.calc] += scale(meta.data_type, value);
            if id != root {
                // Members travel as their own properties so the client's preview can redo
                // the group.
                let floored = value.floor() as i64;
                sheet.data.insert(id, floored);
                sheet.base.insert(id, floored);
            }
        }
        for (root, bucket) in groups {
            let final_value =
                bucket[1] * (1.0 + bucket[2] + bucket[6]) * (1.0 + bucket[4]) + bucket[3];
            let data_type = metas.get(&root).map(|meta| meta.data_type).unwrap_or(0);
            let data = if data_type == 0 {
                (final_value - 1e-6).ceil() as i64
            } else {
                round_half_even(unscale(data_type, final_value)) as i64
            };
            sheet.data.insert(root, data);
            sheet
                .base
                .insert(root, raw.get(&root).copied().unwrap_or(0.0).floor() as i64);
        }
        sheet
    }

    fn stat_metas(&self) -> HashMap<i32, Meta> {
        let mut metas = HashMap::new();
        for key in self.table("AttributeConfig").keys() {
            let Ok(id) = key.parse::<i32>() else {
                continue;
            };
            let Some(row) = self.row("AttributeConfig", id as i64) else {
                continue;
            };
            let calc = match int(row, "_iCalculateType") {
                1 => 1,
                2 => 2,
                3 => 3,
                4 => 4,
                6 => 6,
                _ => 1,
            };
            metas.insert(
                id,
                Meta {
                    root: int(row, "_iPreAttri") as i32,
                    calc,
                    data_type: int(row, "_iDataType"),
                },
            );
        }
        metas
    }
}

/// The character's own raw contributions (`CharacterStatsService.AddOwnAttributes` without
/// equipment, cards, emblems, talents and buffs): allocated STR..LUK, the career's
/// `AttriBaseLvConfig` row at its level, `JobConfig._kAttri`, and the per-point
/// `AttributeConversionConfig` rows, ranged jobs reading `_kAttribute2`.
pub fn own_attributes(
    data: &GameData,
    career: i32,
    level: i32,
    stats: [i32; 6],
) -> HashMap<i32, f64> {
    own_attributes_with(data, career, level, stats, &[])
}

/// `own_attributes` plus contributions from worn equipment (`EquipConfig._kBasicAttribute`
/// as `CharacterStatsService.AddOwnAttributes` adds them): attributes 1..6 add to the base
/// stats the conversions read, every other id enters the raw pool directly.
pub fn own_attributes_with(
    data: &GameData,
    career: i32,
    level: i32,
    stats: [i32; 6],
    extra: &[(i64, f64)],
) -> HashMap<i32, f64> {
    let (base, raw): (Vec<_>, Vec<_>) = extra
        .iter()
        .copied()
        .partition(|(id, _)| (1..=6).contains(id));
    own_attributes_with_split(data, career, level, stats, &base, &raw)
}

/// `own_attributes_with` with explicit base-stat and raw pools. Equipment progression adds
/// its `_kAttr`/`_kEffect` rows directly to raw attributes, even if a row names 1..6.
pub fn own_attributes_with_split(
    data: &GameData,
    career: i32,
    level: i32,
    stats: [i32; 6],
    base_extra: &[(i64, f64)],
    raw_extra: &[(i64, f64)],
) -> HashMap<i32, f64> {
    let mut base_stats = stats.map(f64::from);
    let mut raw: HashMap<i32, f64> = HashMap::new();
    for &(id, value) in base_extra {
        if (1..=6).contains(&id) {
            if let Some(base) = base_stats.get_mut((id - 1) as usize) {
                *base += value;
            }
        } else {
            add(&mut raw, id, value);
        }
    }
    for (index, &value) in base_stats.iter().enumerate() {
        add(&mut raw, index as i64 + 1, value);
    }
    if let Some(row) = base_row(data, career, level) {
        for (id, value) in pairs(row, "_kAttri") {
            add(&mut raw, id, value);
        }
    }
    for (id, value) in data.job_attributes(career) {
        add(&mut raw, id, value as f64);
    }
    for (id, value) in raw_extra {
        add(&mut raw, *id, *value);
    }
    let ranged = data
        .row("JobConfig", career as i64)
        .map(|job| int(job, "_iDistanceType") == 2)
        .unwrap_or(false);
    for stat in 1..=6i32 {
        let Some(conversion) = data.row("AttributeConversionConfig", stat as i64) else {
            continue;
        };
        let per_point = pairs(
            conversion,
            if ranged {
                "_kAttribute2"
            } else {
                "_kAttribute1"
            },
        );
        let points = base_stats[(stat - 1) as usize].max(0.0);
        for (id, value) in per_point {
            add(&mut raw, id, value * points);
        }
    }
    // A grouped attribute is read through its members only, 1:1 in both columns
    // (`AddGroupedConversion`); a negative source value counts as it is.
    for grouped in GROUPED_ATTRIBUTES {
        let Some(value) = raw.get(&grouped).copied() else {
            continue;
        };
        let Some(conversion) = data.row("AttributeConversionConfig", grouped as i64) else {
            continue;
        };
        for (id, per_point) in pairs(conversion, "_kAttribute1") {
            add(&mut raw, id, per_point * value);
        }
    }
    raw.entry(attr::SPEED).or_insert(DEFAULT_SPEED);
    raw.entry(attr::BASE_ASPD).or_insert(DEFAULT_BASE_ASPD);
    raw
}

/// The raw attributes and the computed sheet of a character
/// (`BuildStats`/`AddOwnAttributes` for the ported subset).
pub fn player_sheet(data: &GameData, career: i32, level: i32, stats: [i32; 6]) -> StatSheet {
    player_sheet_with(data, career, level, stats, &[])
}

/// `player_sheet` with worn equipment's raw contributions added before the conversions.
pub fn player_sheet_with(
    data: &GameData,
    career: i32,
    level: i32,
    stats: [i32; 6],
    extra: &[(i64, f64)],
) -> StatSheet {
    let mut raw = own_attributes_with(data, career, level, stats, extra);
    let sheet = data.compute_stats(&raw);
    data.apply_speed_overflow(&mut raw, sheet)
}

/// `player_sheet_with` for owners whose attributes enter the raw pool directly rather than
/// increasing base STR..LUK (`CharacterStatsService.Add` for grid progression).
pub fn player_sheet_with_split(
    data: &GameData,
    career: i32,
    level: i32,
    stats: [i32; 6],
    base_extra: &[(i64, f64)],
    raw_extra: &[(i64, f64)],
) -> StatSheet {
    let mut raw = own_attributes_with_split(data, career, level, stats, base_extra, raw_extra);
    let sheet = data.compute_stats(&raw);
    data.apply_speed_overflow(&mut raw, sheet)
}

/// A `PublicParamConfig` value as a list of numbers (a scalar reads as one element).
fn number_array(value: &Value) -> Option<Vec<f64>> {
    match value {
        Value::Number(number) => number.as_f64().map(|number| vec![number]),
        Value::Array(items) => items
            .iter()
            .map(|item| item.as_f64())
            .collect::<Option<Vec<f64>>>(),
        _ => None,
    }
}

/// `AttriBaseLvConfig` at `career * 1000 + level`, else the Novice table
/// (`CharacterStatsService.BaseRow`).
fn base_row(data: &GameData, career: i32, level: i32) -> Option<&serde_json::Value> {
    let key = i64::from(career) * 1000 + i64::from(level);
    data.row("AttriBaseLvConfig", key)
        .or_else(|| data.row("AttriBaseLvConfig", 1000 * 1000 + i64::from(level)))
}

fn add(raw: &mut HashMap<i32, f64>, id: i64, value: f64) {
    let Ok(id) = i32::try_from(id) else {
        return;
    };
    *raw.entry(id).or_insert(0.0) += value;
}

fn scale(data_type: i64, value: f64) -> f64 {
    match data_type {
        1 => value / 10000.0,
        2 => value / 100.0,
        _ => value,
    }
}

fn unscale(data_type: i64, value: f64) -> f64 {
    match data_type {
        1 => value * 10000.0,
        2 => value * 100.0,
        _ => value,
    }
}

/// `Math.Round` in C#: nearest integer, halves to even (the client's display).
fn round_half_even(value: f64) -> f64 {
    let floor = value.floor();
    let fraction = value - floor;
    const EPSILON: f64 = 1e-9;
    if fraction < 0.5 - EPSILON {
        floor
    } else if fraction > 0.5 + EPSILON {
        floor + 1.0
    } else if (floor / 2.0).fract() == 0.0 {
        floor
    } else {
        floor + 1.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use std::path::Path;

    fn write(path: &Path, value: &Value) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
    }

    /// AttributeConfig with one grouped attribute (root 101, naming itself), its base/add
    /// members, a value outside every group, and rows whose calculate type falls back to Base.
    fn stat_data() -> GameData {
        let root = std::env::temp_dir().join(format!(
            "ro3-stats-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        write(
            &root.join("config/AttributeConfig.json"),
            &json!({
                "101": {"_iID": 101, "_iPreAttri": 101, "_iCalculateType": 1, "_iDataType": 0},
                "1031": {"_iID": 1031, "_iPreAttri": 101, "_iCalculateType": 2, "_iDataType": 1},
                "1032": {"_iID": 1032, "_iPreAttri": 101, "_iCalculateType": 4, "_iDataType": 1},
                "1033": {"_iID": 1033, "_iPreAttri": 101, "_iCalculateType": 3, "_iDataType": 0},
                "1034": {"_iID": 1034, "_iPreAttri": 101, "_iCalculateType": 5, "_iDataType": 0},
                "1500": {"_iID": 1500, "_iPreAttri": 0, "_iCalculateType": 0, "_iDataType": 0}
            }),
        );
        GameData::load(&root)
    }

    #[test]
    fn extra_attributes_join_the_raw_pool() {
        let data = stat_data();
        let base = own_attributes(&data, 1000, 1, [1, 1, 1, 1, 1, 1]);
        let with = own_attributes_with(
            &data,
            1000,
            1,
            [1, 1, 1, 1, 1, 1],
            &[(1, 5.0), (1031, 40.0)],
        );
        // 1..6 feed the base stats the conversions read; any other id joins the raw pool.
        assert_eq!(
            with.get(&1),
            Some(&(base.get(&1).copied().unwrap_or(0.0) + 5.0))
        );
        assert_eq!(
            with.get(&1031),
            Some(&(base.get(&1031).copied().unwrap_or(0.0) + 40.0))
        );
    }

    #[test]
    fn groups_follow_the_client_pipeline() {
        let data = stat_data();
        let raw = HashMap::from([
            (101, 1000.0),
            (1031, 500.0),  // +5% (BasePerAdd)
            (1032, 1000.0), // +10% (BuffPerAdd)
            (1033, 20.0),   // +20 after the percentages (BuffValueAdd)
            (1034, 7.0),    // calculate type 5 reads as Base
            (1500, 1500.5), // outside every group: Math.Round is half-to-even
        ]);
        let sheet = data.compute_stats(&raw);
        // 1034 counts as Base (calculate type 5): (1000 + 7) * (1 + 0.05) * (1 + 0.1) + 20.
        assert_eq!(sheet.value(101), 1184);
        assert_eq!(sheet.base_value(101), 1000);
        assert_eq!(sheet.value(1031), 500);
        assert_eq!(sheet.base_value(1031), 500);
        assert_eq!(sheet.value(1033), 20);
        assert_eq!(sheet.value(1500), 1500);
        assert_eq!(sheet.base_value(1500), 1500);
    }

    #[test]
    fn rounding_matches_math_round_and_ceiling() {
        assert_eq!(round_half_even(2.5), 2.0);
        assert_eq!(round_half_even(3.5), 4.0);
        assert_eq!(round_half_even(-2.5), -2.0);
        assert_eq!(round_half_even(-3.5), -4.0);
        let data = stat_data();
        let raw = HashMap::from([(101, 1000.0), (1031, 333.0)]);
        let sheet = data.compute_stats(&raw);
        // 1000 * 1.0333 = 1033.3 -> Ceiling 1034
        assert_eq!(sheet.value(101), 1034);
    }

    #[test]
    fn own_attributes_apply_level_job_and_conversion_rows() {
        let root = std::env::temp_dir().join(format!(
            "ro3-stats-own-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        write(
            &root.join("config/JobConfig.json"),
            &json!({
                "1000": {"_iID": 1000, "_iDistanceType": 1, "_kAttri": [[113, 700], [101, 120]]},
                "1001": {"_iID": 1001, "_iDistanceType": 2, "_kAttri": [[113, 350]]}
            }),
        );
        write(
            &root.join("config/AttriBaseLvConfig.json"),
            &json!({
                "1001005": {"_iID": 1001005, "_kAttri": [[101, 300], [102, 80]]},
                "1000005": {"_iID": 1000005, "_kAttri": [[101, 999]]}
            }),
        );
        write(
            &root.join("config/AttributeConversionConfig.json"),
            &json!({
                "1": {"_iID": 1, "_kAttribute1": [[103, 2]], "_kAttribute2": [[104, 3]]},
                "2": {"_iID": 2, "_kAttribute1": [[105, 1]], "_kAttribute2": [[106, 4]]}
            }),
        );
        let data = GameData::load(&root);

        let melee = own_attributes(&data, 1001, 5, [5, 2, 1, 1, 1, 1]);
        assert_eq!(melee[&1], 5.0);
        assert_eq!(melee[&2], 2.0);
        assert_eq!(melee[&101], 300.0);
        assert_eq!(melee[&102], 80.0);
        assert_eq!(melee[&113], 350.0);
        // Ranged jobs read _kAttribute2: stat 1 gives 3 per point, stat 2 gives 4 per point.
        assert_eq!(melee[&104], 15.0);
        assert_eq!(melee[&106], 8.0);
        assert!(!melee.contains_key(&103));

        // An unknown career falls back to the Novice table at the same level.
        let novice = own_attributes(&data, 2000, 5, [1, 1, 1, 1, 1, 1]);
        assert_eq!(novice[&101], 999.0);
        assert_eq!(novice[&115], DEFAULT_BASE_ASPD);
    }

    #[test]
    fn a_character_without_tables_still_gets_defaults() {
        let root = std::env::temp_dir().join(format!(
            "ro3-stats-empty-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("config")).unwrap();
        let data = GameData::load(&root);
        let sheet = player_sheet(&data, 1000, 1, [1, 1, 1, 1, 1, 1]);
        assert_eq!(sheet.value(attr::STR), 1);
        assert_eq!(sheet.value(attr::SPEED), DEFAULT_SPEED as i64);
        assert_eq!(sheet.value(attr::BASE_ASPD), DEFAULT_BASE_ASPD as i64);
        assert_eq!(sheet.value(attr::MAX_HP), 0);
    }

    #[test]
    fn speed_past_the_cap_turns_into_damage() {
        let root = std::env::temp_dir().join(format!(
            "ro3-stats-overflow-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        write(
            &root.join("config/AttributeConfig.json"),
            &json!({
                "115": {"_iID": 115, "_iPreAttri": 115, "_iCalculateType": 1, "_iDataType": 0},
                "116": {"_iID": 116, "_iPreAttri": 116, "_iCalculateType": 1, "_iDataType": 0},
                "1500": {"_iID": 1500, "_iPreAttri": 0, "_iCalculateType": 0, "_iDataType": 0},
                "1501": {"_iID": 1501, "_iPreAttri": 0, "_iCalculateType": 0, "_iDataType": 0}
            }),
        );
        write(
            &root.join("config/PublicParamConfig.json"),
            &json!({
                "FinalAtkSpdThdAndCastSpdThd": [500, 400],
                "OverflowAtkSpd2PhysDmgR": [115, 1, 1500, 10, 2000],
                "OverflowCastSpd2MagicDmgR": [116, 1, 1501, 5, 300]
            }),
        );
        let data = GameData::load(&root);
        let mut raw = HashMap::from([(115, 520.0), (116, 470.0)]);
        let sheet = data.compute_stats(&raw);
        let sheet = data.apply_speed_overflow(&mut raw, sheet);
        // 20 ASPD of excess give 20 * 10 physical damage.
        assert_eq!(sheet.value(1500), 200);
        // 70 cast-speed of excess would give 350, capped at the rule's 300.
        assert_eq!(sheet.value(1501), 300);
    }
}

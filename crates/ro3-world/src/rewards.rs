//! Kill rewards: the Base/Job EXP a monster pays, rolled from the client's drop chain
//! (`RewardService.KillPool`/`PersonalExp`).
//!
//! NPCConfig `_iDrop` names a `MultiverseGroupConfig` value, whose `NPCDropConfig` row
//! carries one environment object per drop table (environment "0" is the ordinary one).
//! Each `_iNormalDrop` names an additive `NpcNormalDropConfig` row. Either row's
//! `_iDropPoolN` fields name `DropPoolConfig` pools, whose slots
//! `_iDropGroup_1..16` are `[group, chance per million, rolls, picks]`; a successful slot
//! picks up to `picks` different `DropGroupConfig` rows by `_iWeights`, each with a count
//! in `_iMinNumber..=_iMaxNumber`, filtered by level and job and scaled by
//! `DropAttenuationConfig`. Entry 100 of a picked row is Base EXP; every other entry is an
//! item granted to the killer's bag (currency rows are not ported yet).
//!
//! The pool is then corrected by the killer's level gap (`LvExpCorrectionConfig`, at
//! least 1 EXP when the kill pays any), given the `BaseExpAddConfig` catch-up bonus below
//! the server level, and turned into Job EXP by `PublicParamConfig`'s
//! `BaseToJobConversionPercent`.

use rand::Rng;
use ro3_data::{int, number, GameData};
use serde_json::Value;

/// The item entry whose count is a kill's Base EXP (`RewardService.BaseExpItem`).
pub const BASE_EXP_ITEM: i64 = 100;

/// The item entry whose count is Job EXP (`RewardService.JobExpItem`).
pub const JOB_EXP_ITEM: i64 = 101;

/// The kill's rolled rewards: the Base EXP pool and the bag items (`entry, count`).
#[derive(Debug, Default, Clone, PartialEq)]
pub struct DropRoll {
    pub exp: i64,
    pub items: Vec<(i64, i64)>,
}

/// The killer and the slain monster, as the drop filters read them.
#[derive(Debug, Clone, Copy)]
pub struct KillContext {
    pub level: i32,
    pub monster_level: i32,
    pub career: i32,
    pub scene_entry: i64,
}

/// `MultiverseGroupConfig`'s playbook-0 value of an id (`RewardService.Resolve`).
fn resolve(data: &GameData, multiverse: i64) -> i64 {
    if multiverse <= 0 {
        return 0;
    }
    data.row("MultiverseGroupConfig", multiverse)
        .map(|row| int(row, "_iValue_default"))
        .unwrap_or(0)
}

/// The EXP pool of a kill: every Base EXP entry the drop chain rolls.
pub fn exp_pool(data: &GameData, npc_id: i64, context: KillContext, rng: &mut impl Rng) -> i64 {
    roll(data, npc_id, context, rng).exp
}

/// Rolls an award module's explicit DropPools, without monster EXP correction or
/// party sharing (`RewardService.RollPoolBound`).
pub fn roll_pools(
    data: &GameData,
    pools: &[i64],
    context: KillContext,
    rng: &mut impl Rng,
) -> Vec<(i64, i64)> {
    let mut items = Vec::new();
    for pool in pools {
        roll_pool(data, *pool, context, 10_000, rng, &mut items);
    }
    items
}

/// Everything a kill rolls: the Base EXP pool and the item drops.
pub fn roll(data: &GameData, npc_id: i64, context: KillContext, rng: &mut impl Rng) -> DropRoll {
    roll_with_rates(data, npc_id, context, 10_000, 10_000, rng)
}

/// `TeamService` EXP shares and the drop-rate multiplier are applied inside the kill pool:
/// every slot sees the drop rate, while the summed EXP pool sees the party EXP share.
pub fn roll_with_rates(
    data: &GameData,
    npc_id: i64,
    context: KillContext,
    drop_rate: i64,
    exp_rate: i64,
    rng: &mut impl Rng,
) -> DropRoll {
    roll_with_rates_and_bonus(data, npc_id, context, drop_rate, exp_rate, false, rng)
}

/// `RewardService.KillDropRows`: qualified Bonus Time kills read environment 1;
/// all other kills retain the ordinary environment 0 table.
pub fn roll_with_rates_and_bonus(
    data: &GameData,
    npc_id: i64,
    context: KillContext,
    drop_rate: i64,
    exp_rate: i64,
    bonus_time: bool,
    rng: &mut impl Rng,
) -> DropRoll {
    let Some(npc) = data.row("NPCConfig", npc_id) else {
        return DropRoll::default();
    };
    let mut roll = DropRoll::default();
    let drop = resolve(data, int(npc, "_iDrop"));
    if drop > 0 {
        let environment = if bonus_time { "1" } else { "0" };
        if let Some(environment) = data
            .row("NPCDropConfig", drop)
            .and_then(|row| row.get(environment))
            .filter(|row| row.is_object())
        {
            roll.exp += roll_row(data, environment, context, drop_rate, rng, &mut roll.items);
        }
    }
    if let Some(normals) = npc.get("_iNormalDrop").and_then(Value::as_array) {
        for normal in normals {
            let id = normal.as_i64().map(|id| resolve(data, id)).unwrap_or(0);
            if id <= 0 {
                continue;
            }
            let Some(row) = data.row("NpcNormalDropConfig", id) else {
                continue;
            };
            if !maps(row).is_empty() && !maps(row).contains(&context.scene_entry) {
                continue;
            }
            roll.exp += roll_row(data, row, context, drop_rate, rng, &mut roll.items);
        }
    }
    if roll.exp > 0 {
        roll.exp = (roll.exp.saturating_mul(exp_rate.max(0)) / 10_000).max(1);
    }
    roll
}

/// `TeamService.ExpShare`: one through five valid members.
pub fn team_exp_rate(valid_members: usize) -> i64 {
    let index = valid_members.clamp(1, 5) - 1;
    [10_000, 12_500, 15_000, 17_500, 20_000][index]
}

/// `TeamService.DropRate`: the configured weight per extra member, capped to 100%..1000%.
pub fn team_drop_rate(data: &GameData, valid_members: usize) -> i64 {
    let weight = data
        .table("PublicParamConfig")
        .get("TeamDropBuffWeights")
        .and_then(ro3_data::int_value)
        .unwrap_or(0)
        .max(0);
    (10_000 + weight * valid_members.saturating_sub(1) as i64).clamp(10_000, 100_000)
}

/// The maps a normal drop row is limited to; empty means every map.
fn maps(row: &Value) -> Vec<i64> {
    row.get("_iMapId")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(ro3_data::int_value).collect())
        .unwrap_or_default()
}

/// Every `_iDropPoolN` of a drop row.
fn roll_row(
    data: &GameData,
    row: &Value,
    context: KillContext,
    drop_rate: i64,
    rng: &mut impl Rng,
    items: &mut Vec<(i64, i64)>,
) -> i64 {
    let Some(fields) = row.as_object() else {
        return 0;
    };
    let mut total = 0;
    for (name, value) in fields {
        if !name.starts_with("_iDropPool") {
            continue;
        }
        if let Some(pool_id) = ro3_data::int_value(value) {
            total += roll_pool(data, pool_id, context, drop_rate, rng, items);
        }
    }
    total
}

/// One `DropPoolConfig` pool's slots `[group, chance per million, rolls, picks]`.
fn roll_pool(
    data: &GameData,
    pool_id: i64,
    context: KillContext,
    drop_rate: i64,
    rng: &mut impl Rng,
    items: &mut Vec<(i64, i64)>,
) -> i64 {
    let Some(pool) = data.row("DropPoolConfig", pool_id) else {
        return 0;
    };
    let mut total = 0;
    for slot in 1..=16 {
        let Some(spec) = pool
            .get(format!("_iDropGroup_{slot}"))
            .and_then(Value::as_array)
            .filter(|spec| spec.len() >= 2)
        else {
            continue;
        };
        let group = spec[0].as_i64().unwrap_or(0);
        let chance =
            (number(&spec[1]).unwrap_or(0.0) * drop_rate.max(0) as f64 / 10_000.0).min(1_000_000.0);
        let rolls = spec
            .get(2)
            .and_then(number)
            .map(|rolls| rolls as i64)
            .unwrap_or(1)
            .clamp(1, 1000);
        let picks = spec
            .get(3)
            .and_then(number)
            .map(|picks| picks as i64)
            .unwrap_or(1)
            .max(1);
        for _ in 0..rolls {
            if f64::from(rng.gen_range(0..1_000_000u32)) >= chance {
                continue;
            }
            total += pick_group(data, group, picks, context, rng, items);
        }
    }
    total
}

/// Up to `picks` different `DropGroupConfig` rows by `_iWeights` (`DropPicks.Distinct`).
fn pick_group(
    data: &GameData,
    group: i64,
    picks: i64,
    context: KillContext,
    rng: &mut impl Rng,
    items: &mut Vec<(i64, i64)>,
) -> i64 {
    let Some(rows) = data.row("DropGroupConfig", group).and_then(Value::as_array) else {
        return 0;
    };
    let mut candidates: Vec<&Value> = rows.iter().filter(|row| eligible(row, context)).collect();
    let mut total: i64 = candidates.iter().map(|row| int(row, "_iWeights")).sum();
    let mut total_exp = 0;
    let mut chosen = 0;
    while chosen < picks && !candidates.is_empty() && total > 0 {
        let mut roll = rng.gen_range(0..u32::try_from(total).unwrap_or(u32::MAX)) as i64;
        let mut index = 0;
        for (position, row) in candidates.iter().enumerate() {
            roll -= int(row, "_iWeights");
            if roll < 0 {
                index = position;
                break;
            }
        }
        let row = candidates.remove(index);
        total -= int(row, "_iWeights");
        chosen += 1;
        let entry = int(row, "_kDropItem");
        let amount = count(data, row, context, rng);
        if entry == BASE_EXP_ITEM {
            total_exp += amount;
        } else if entry > 0 && entry != JOB_EXP_ITEM {
            items.push((entry, amount));
        }
    }
    total_exp
}

/// A group row's level, job and activity filters (`RewardService.PickFromGroup`). Quest
/// drops are left out because quests are not ported.
fn eligible(row: &Value, context: KillContext) -> bool {
    if int(row, "_iWeights") <= 0 || int(row, "_iActivityid") != 0 || int(row, "_iQuestLimit") != 0
    {
        return false;
    }
    let min = int(row, "_iMinLevelLimit");
    let max = int(row, "_iMaxLevelLimit");
    if i64::from(context.level) < min || (max > 0 && i64::from(context.level) > max) {
        return false;
    }
    match row.get("_iJobLimit").and_then(Value::as_array) {
        Some(jobs) if !jobs.is_empty() => jobs
            .iter()
            .any(|job| ro3_data::int_value(job) == Some(i64::from(context.career))),
        _ => true,
    }
}

/// One picked row's count in `_iMinNumber..=_iMaxNumber`, scaled by its attenuation plan.
fn count(data: &GameData, row: &Value, context: KillContext, rng: &mut impl Rng) -> i64 {
    let min = int(row, "_iMinNumber");
    let max = int(row, "_iMaxNumber").max(min);
    let amount = if max > min {
        rng.gen_range(min..=max)
    } else {
        min.max(1)
    };
    let ratio = attenuation(
        data,
        int(row, "_iAttenuationPlanID"),
        i64::from(context.level) - i64::from(context.monster_level),
    );
    if ratio >= 10_000 {
        return amount;
    }
    if ratio <= 0 {
        return 0;
    }
    let scaled = amount * ratio;
    scaled / 10_000 + i64::from(rng.gen_range(0..10_000u32) < (scaled % 10_000) as u32)
}

/// `DropAttenuationConfig`'s ratio per 10000 for a level gap (`DropAttenuation.Ratio`).
fn attenuation(data: &GameData, plan: i64, gap: i64) -> i64 {
    if plan <= 0 {
        return 10_000;
    }
    for row in data.table("DropAttenuationConfig").values() {
        if int(row, "_iPlanID") != plan {
            continue;
        }
        let end = |field: &str| -> i64 {
            match row.get(field) {
                Some(Value::Array(items)) => items.first().and_then(number).unwrap_or(0.0) as i64,
                Some(value) => number(value).unwrap_or(0.0) as i64,
                None => 0,
            }
        };
        let a = end("_kLvDiffLowerlimit");
        let b = end("_kLvDiffUpLimit");
        if gap >= a.min(b) && gap <= a.max(b) {
            return int(row, "_iAttenuationRatio");
        }
    }
    10_000
}

/// The killer's share of a pool: `LvExpCorrectionConfig` by the level gap, at least 1 EXP
/// for a kill that pays EXP (`RewardService.PersonalExp`).
pub fn corrected_exp(data: &GameData, level: i32, monster_level: i32, pool: i64) -> i64 {
    if pool <= 0 {
        return 0;
    }
    let gap = i64::from(level) - i64::from(monster_level);
    let ratio = data
        .table("LvExpCorrectionConfig")
        .values()
        .find(|row| int(row, "_iBaseLvGap") == gap)
        .map(|row| int(row, "_iLvDifferenceCorrection"))
        .unwrap_or(10_000);
    (pool * ratio.max(0) / 10_000).max(1)
}

/// The server's level for a day (1-based) since the server opened
/// (`CharacterService.ServerLevelOn`): `BaseLvLimitConfig[10000 + day]._iServerLv`.
pub fn server_level(data: &GameData, open_time_secs: u64, now_secs: u64) -> i32 {
    let day = GameData::server_day(open_time_secs, now_secs);
    data.row("BaseLvLimitConfig", 10_000 + day)
        .map(|row| int(row, "_iServerLv") as i32)
        .unwrap_or(0)
}

/// The `BaseExpAddConfig` catch-up bonus for a level below the server level
/// (`CharacterService.PursueExpPercent`: the first sorted gap at or above the role's).
pub fn pursue_percent(data: &GameData, level: i32, server_level: i32) -> i64 {
    let gap = i64::from(level - server_level);
    let mut rows: Vec<(i64, i64)> = data
        .table("BaseExpAddConfig")
        .values()
        .map(|row| {
            (
                int(row, "_iBaseLvGap"),
                int(row, "_iPursueExpAdditionPercent"),
            )
        })
        .collect();
    rows.sort_by_key(|row| row.0);
    rows.iter()
        .find(|row| row.0 >= gap)
        .map(|row| row.1)
        .unwrap_or(0)
}

/// Base EXP with the catch-up bonus (`CharacterService.WithPursueBonus`).
pub fn with_pursue_bonus(data: &GameData, level: i32, server_level: i32, exp: i64) -> i64 {
    if exp <= 0 {
        return exp;
    }
    let percent = pursue_percent(data, level, server_level);
    if percent <= 0 {
        exp
    } else {
        exp + exp * percent / 10_000
    }
}

/// Job EXP that comes with Base EXP: `PublicParamConfig.BaseToJobConversionPercent` per
/// 10000, rounded down (`CharacterService.JobExpFromBase`).
pub fn job_exp(data: &GameData, base_exp: i64) -> i64 {
    if base_exp <= 0 {
        return 0;
    }
    let percent = data
        .table("PublicParamConfig")
        .get("BaseToJobConversionPercent")
        .and_then(ro3_data::int_value)
        .unwrap_or(0);
    base_exp * percent.max(0) / 10_000
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::rngs::mock::StepRng;
    use serde_json::json;
    use std::path::Path;

    fn write(path: &Path, value: &Value) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
    }

    fn data(drop: Value, group: Value) -> GameData {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let serial = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("ro3-rewards-{}-{}", std::process::id(), serial));
        let _ = std::fs::remove_dir_all(&root);
        write(
            &root.join("config/NPCConfig.json"),
            &json!({"150001": {"_iID": 150001, "_iDrop": 900, "_iNormalDrop": [901]}}),
        );
        write(
            &root.join("config/MultiverseGroupConfig.json"),
            &json!({"900": {"_iValue_default": 700}, "901": {"_iValue_default": 701}}),
        );
        write(
            &root.join("config/NPCDropConfig.json"),
            &json!({"700": {"0": {"_iDropPool1": 500}}}),
        );
        write(
            &root.join("config/NpcNormalDropConfig.json"),
            &json!({"701": {"_iDropPool1": 501, "_iMapId": [10111]}}),
        );
        write(
            &root.join("config/DropPoolConfig.json"),
            &json!({"500": drop, "501": {"_iDropGroup_1": [10, 500000, 1, 1]}}),
        );
        write(
            &root.join("config/DropGroupConfig.json"),
            &json!({"10": group}),
        );
        write(
            &root.join("config/LvExpCorrectionConfig.json"),
            &json!({
                "1": {"_iID": 1, "_iBaseLvGap": 0, "_iLvDifferenceCorrection": 10000},
                "2": {"_iID": 2, "_iBaseLvGap": 5, "_iLvDifferenceCorrection": 5000},
                "3": {"_iID": 3, "_iBaseLvGap": 9, "_iLvDifferenceCorrection": 0}
            }),
        );
        write(
            &root.join("config/BaseLvLimitConfig.json"),
            &json!({"10001": {"_iID": 10001, "_iDay": 1, "_iBaseLimit": 99, "_iServerLv": 10}}),
        );
        write(
            &root.join("config/BaseExpAddConfig.json"),
            &json!({"1": {"_iID": 1, "_iBaseLvGap": -5, "_iPursueExpAdditionPercent": 2000}}),
        );
        write(
            &root.join("config/PublicParamConfig.json"),
            &json!({"BaseToJobConversionPercent": 1900, "TeamDropBuffWeights": 2000}),
        );
        GameData::load(&root)
    }

    fn context() -> KillContext {
        KillContext {
            level: 5,
            monster_level: 5,
            career: 1000,
            scene_entry: 10111,
        }
    }

    #[test]
    fn a_certain_slot_pays_its_exp_row() {
        let data = data(
            json!({"_iDropGroup_1": [10, 1000000, 1, 1]}),
            json!([{"_iWeights": 1, "_kDropItem": 100, "_iMinNumber": 7, "_iMaxNumber": 7}]),
        );
        // Both the ordinary row and the NpcNormalDrop row roll; the latter needs a 50%
        // roll, which StepRng's zero always passes.
        let pool = exp_pool(&data, 150001, context(), &mut StepRng::new(0, 0));
        assert_eq!(pool, 14);
    }

    #[test]
    fn item_rows_come_with_the_pool() {
        let data = data(
            json!({"_iDropGroup_1": [10, 1000000, 1, 2]}),
            json!([
                {"_iWeights": 1, "_kDropItem": 100, "_iMinNumber": 7, "_iMaxNumber": 7},
                {"_iWeights": 1, "_kDropItem": 501, "_iMinNumber": 3, "_iMaxNumber": 3}
            ]),
        );
        let rolled = roll(&data, 150001, context(), &mut StepRng::new(0, 0));
        // The ordinary pool picks both rows; the normal row's slot picks one of them.
        assert_eq!(rolled.exp, 14);
        assert_eq!(rolled.items, vec![(501, 3)]);
    }

    #[test]
    fn party_rates_apply_inside_the_pool_and_cap_drop_chance() {
        let data = data(
            json!({"_iDropGroup_1": [10, 1000000, 1, 1]}),
            json!([{"_iWeights": 1, "_kDropItem": 100, "_iMinNumber": 7, "_iMaxNumber": 7}]),
        );
        let rolled = roll_with_rates(
            &data,
            150001,
            context(),
            20_000,
            12_500,
            &mut StepRng::new(0, 0),
        );
        assert_eq!(rolled.exp, 17);
        assert_eq!(team_exp_rate(1), 10_000);
        assert_eq!(team_exp_rate(5), 20_000);
        assert_eq!(team_drop_rate(&data, 1), 10_000);
        assert_eq!(team_drop_rate(&data, 2), 12_000);
        assert_eq!(team_drop_rate(&data, 5), 18_000);
    }

    #[test]
    fn an_empty_chance_pays_nothing() {
        let data = data(
            json!({"_iDropGroup_1": [10, 0, 1, 1]}),
            json!([{"_iWeights": 1, "_kDropItem": 100, "_iMinNumber": 7, "_iMaxNumber": 7}]),
        );
        // StepRng yields 0 for every draw, so only the 50% normal row succeeds.
        let pool = exp_pool(&data, 150001, context(), &mut StepRng::new(0, 0));
        assert_eq!(pool, 7);
    }

    #[test]
    fn picks_choose_different_rows() {
        let data = data(
            json!({"_iDropGroup_1": [10, 1000000, 1, 2]}),
            json!([
                {"_iWeights": 1, "_kDropItem": 100, "_iMinNumber": 3, "_iMaxNumber": 3},
                {"_iWeights": 1, "_kDropItem": 100, "_iMinNumber": 4, "_iMaxNumber": 4},
                {"_iWeights": 1, "_kDropItem": 200, "_iMinNumber": 99, "_iMaxNumber": 99}
            ]),
        );
        // Every roll is 0, so the two exp rows are picked before the item row; the normal
        // drop row picks one row of the same group (3).
        let pool = exp_pool(&data, 150001, context(), &mut StepRng::new(0, 0));
        assert_eq!(pool, 3 + 4 + 3);
    }

    #[test]
    fn level_limits_and_quest_rows_are_skipped() {
        let data = data(
            json!({"_iDropGroup_1": [10, 1000000, 1, 2]}),
            json!([
                {"_iWeights": 1, "_kDropItem": 100, "_iMinNumber": 5, "_iMaxNumber": 5,
                 "_iMinLevelLimit": 10},
                {"_iWeights": 1, "_kDropItem": 100, "_iMinNumber": 6, "_iMaxNumber": 6,
                 "_iQuestLimit": 10102100}
            ]),
        );
        // Both rows are ineligible (`_iMinLevelLimit` above the killer, a quest drop), and
        // the normal drop row draws the same group, so the kill pays nothing.
        let pool = exp_pool(&data, 150001, context(), &mut StepRng::new(0, 0));
        assert_eq!(pool, 0);
    }

    #[test]
    fn the_level_gap_corrects_exp_but_never_to_zero() {
        let data = data(
            json!({"_iDropGroup_1": [10, 0, 1, 1]}),
            json!([{"_iWeights": 1, "_kDropItem": 100, "_iMinNumber": 1, "_iMaxNumber": 1}]),
        );
        assert_eq!(corrected_exp(&data, 5, 5, 100), 100);
        assert_eq!(corrected_exp(&data, 10, 5, 100), 50);
        assert_eq!(corrected_exp(&data, 14, 5, 100), 1);
        assert_eq!(corrected_exp(&data, 5, 5, 0), 0);
        assert_eq!(corrected_exp(&data, 5, 5, 1), 1);
    }

    #[test]
    fn catch_up_and_job_conversion_read_their_tables() {
        let data = data(
            json!({"_iDropGroup_1": [10, 0, 1, 1]}),
            json!([{"_iWeights": 1, "_kDropItem": 100, "_iMinNumber": 1, "_iMaxNumber": 1}]),
        );
        assert_eq!(server_level(&data, 0, 100), 10);
        assert_eq!(server_level(&data, 0, 86_400), 0);
        assert_eq!(pursue_percent(&data, 5, 10), 2000);
        assert_eq!(pursue_percent(&data, 1, 10), 2000);
        assert_eq!(with_pursue_bonus(&data, 5, 10, 100), 120);
        assert_eq!(with_pursue_bonus(&data, 20, 10, 100), 100);
        assert_eq!(job_exp(&data, 100), 19);
    }
}

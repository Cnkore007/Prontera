//! AwardConfig boxes (`ItemBoxService` / `AwardService`): fixed grants, open-day rows,
//! level conditions, base EXP and the usual weighted DropPool terminals. Binding resolves
//! here but the bag exchange refuses policies it cannot persist.

use rand::Rng;
use ro3_data::{int, number, GameData};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    pub entry: i32,
    pub count: i64,
    pub bind: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub grants: Vec<Grant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Condition,
    Resolution,
}

type Result<T> = std::result::Result<T, Error>;

pub fn is_award_box(data: &GameData, row: &Value) -> bool {
    int(row, "_iIsUse") == 1
        && int(row, "_iAward") > 0
        && int(row, "_iSubType") != 912
        && use_actions(row).into_iter().all(|action| {
            action == 0
                || data
                    .row("ActionConfig", i64::from(action))
                    .is_some_and(|config| int(config, "_iEXECHost") == 0)
        })
}

pub fn is_choice_box(data: &GameData, row: &Value) -> bool {
    is_award_box(data, row) && int(row, "_iSubType") == 303
}

fn use_actions(row: &Value) -> Vec<i32> {
    row.get("_iUseEffect")
        .and_then(Value::as_array)
        .map(|effects| {
            effects
                .iter()
                .filter_map(|effect| effect.get(0).and_then(ro3_data::int_value))
                .map(|action| action as i32)
                .collect()
        })
        .unwrap_or_default()
}

pub fn resolve(
    data: &GameData,
    multiverse: i64,
    level: i32,
    career: i32,
    open_day: i32,
    rng: &mut impl Rng,
) -> Result<Plan> {
    let group = data
        .row("MultiverseGroupConfig", multiverse)
        .ok_or(Error::Resolution)?;
    if int(group, "_iType") != 0 {
        return Err(Error::Resolution);
    }
    let award = int(group, "_iValue_default");
    if award <= 0 {
        return Err(Error::Resolution);
    }
    resolve_award(data, award, level, career, open_day, rng)
}

/// Resolves an already selected `AwardConfig` id. Callers that map a season or
/// playbook-specific `MultiverseGroupConfig` value can share the same validation.
pub fn resolve_award(
    data: &GameData,
    award: i64,
    level: i32,
    career: i32,
    open_day: i32,
    rng: &mut impl Rng,
) -> Result<Plan> {
    if award <= 0 {
        return Err(Error::Resolution);
    }
    let rows = data
        .row("AwardConfig", award)
        .and_then(Value::as_array)
        .filter(|rows| !rows.is_empty())
        .ok_or(Error::Resolution)?;
    if rows.len() != 1 && open_day <= 0 {
        return Err(Error::Resolution);
    }
    let row = if rows.len() == 1 {
        &rows[0]
    } else {
        open_day_row(rows, open_day)?
    };
    check_condition(row, level)?;
    for restriction in data.table("AwardRestricConfig").values() {
        if int(restriction, "_iRewardID") == award {
            return Err(Error::Resolution);
        }
    }
    let mut grants = Vec::new();
    if let Some(exp) = row.get("_kEXP") {
        match exp {
            Value::Object(empty) if empty.is_empty() => {}
            Value::Array(exp) => {
                if exp.len() != 2
                    || exp[0].as_i64() != Some(1)
                    || exp[1]
                        .as_i64()
                        .is_none_or(|amount| amount <= 0 || amount > i64::from(i32::MAX))
                {
                    return Err(Error::Resolution);
                }
                grants.push(Grant {
                    entry: 100,
                    count: exp[1].as_i64().unwrap_or(0),
                    bind: 0,
                });
            }
            _ => return Err(Error::Resolution),
        }
    }
    if let Some(fixed) = row.get("_kAward") {
        match fixed {
            Value::Object(empty) if empty.is_empty() => {}
            Value::Array(tuples) => {
                for tuple in tuples {
                    let tuple = tuple.as_array().ok_or(Error::Resolution)?;
                    if !(3..=4).contains(&tuple.len()) {
                        return Err(Error::Resolution);
                    }
                    let grant = Grant {
                        entry: exact_i32(&tuple[0])?,
                        count: exact_i64(&tuple[1])?,
                        bind: exact_i32(&tuple[2])?,
                    };
                    if tuple.len() == 4 && exact_i64(&tuple[3])? != 0 {
                        return Err(Error::Resolution);
                    }
                    validate_ordinary(data, &grant)?;
                    grants.push(grant);
                }
            }
            _ => return Err(Error::Resolution),
        }
    }
    let pool = int(row, "_iDropPool");
    if pool < 0 {
        return Err(Error::Resolution);
    }
    if pool > 0 {
        roll_pool(data, pool, level, career, rng, &mut grants)?;
    }
    Ok(Plan { grants })
}

fn open_day_row<'a>(rows: &'a [Value], day: i32) -> Result<&'a Value> {
    let range = |row: &'a Value| -> Result<(i64, i64)> {
        let days = row
            .get("_kServerOpenDay")
            .and_then(Value::as_array)
            .filter(|days| days.len() >= 2)
            .ok_or(Error::Resolution)?;
        Ok((
            ro3_data::int_value(&days[0]).unwrap_or(1),
            ro3_data::int_value(&days[1]).unwrap_or(i64::MAX),
        ))
    };
    for row in rows {
        let (from, to) = range(row)?;
        if i64::from(day) >= from && i64::from(day) <= to {
            return Ok(row);
        }
    }
    rows.iter()
        .filter_map(|row| range(row).ok().map(|range| (row, range)))
        .filter(|(_, (from, _))| *from <= i64::from(day))
        .max_by_key(|(_, (from, _))| *from)
        .map(|(row, _)| row)
        .ok_or(Error::Resolution)
}

fn check_condition(row: &Value, level: i32) -> Result<()> {
    let Some(conditions) = row.get("_kCondition").and_then(Value::as_array) else {
        return Ok(());
    };
    for condition in conditions {
        let condition = condition.as_array().ok_or(Error::Resolution)?;
        if condition.len() != 3 || ro3_data::int_value(&condition[0]) != Some(2) {
            return Err(Error::Resolution);
        }
        let min = ro3_data::int_value(&condition[1]).unwrap_or(0);
        let max = ro3_data::int_value(&condition[2]).unwrap_or(i64::MAX);
        if i64::from(level) < min || i64::from(level) > max {
            return Err(Error::Condition);
        }
    }
    Ok(())
}

fn roll_pool(
    data: &GameData,
    pool: i64,
    level: i32,
    career: i32,
    rng: &mut impl Rng,
    grants: &mut Vec<Grant>,
) -> Result<()> {
    let pool = data.row("DropPoolConfig", pool).ok_or(Error::Resolution)?;
    for slot in 1..=16 {
        let Some(spec) = pool
            .get(format!("_iDropGroup_{slot}"))
            .and_then(Value::as_array)
        else {
            continue;
        };
        if spec.is_empty() {
            continue;
        }
        if spec.len() != 4 {
            return Err(Error::Resolution);
        }
        let group = spec[0].as_i64().ok_or(Error::Resolution)?;
        let chance = exact_i32(&spec[1])?;
        let rolls = exact_i32(&spec[2])?;
        let picks = exact_i32(&spec[3])?;
        if group <= 0
            || !(0..=1_000_000).contains(&chance)
            || !(1..=1000).contains(&rolls)
            || !(1..=1000).contains(&picks)
        {
            return Err(Error::Resolution);
        }
        for _ in 0..rolls {
            if rng.gen_range(0..1_000_000u32) >= chance as u32 {
                continue;
            }
            roll_group(data, group, picks, level, career, rng, grants)?;
        }
    }
    Ok(())
}

fn roll_group(
    data: &GameData,
    group: i64,
    picks: i32,
    level: i32,
    career: i32,
    rng: &mut impl Rng,
    grants: &mut Vec<Grant>,
) -> Result<()> {
    let Some(rows) = data.row("DropGroupConfig", group).and_then(Value::as_array) else {
        return Err(Error::Resolution);
    };
    let mut candidates = Vec::new();
    for row in rows {
        let weight = int(row, "_iWeights");
        if weight <= 0 {
            continue;
        }
        let min = int(row, "_iMinLevelLimit");
        let max = int(row, "_iMaxLevelLimit");
        if i64::from(level) < min || (max > 0 && i64::from(level) > max) {
            continue;
        }
        if let Some(Value::Object(jobs)) = row.get("_iJobLimit") {
            if !jobs.is_empty() {
                return Err(Error::Resolution);
            }
        }
        match row.get("_iJobLimit").and_then(Value::as_array) {
            Some(jobs)
                if !jobs.is_empty()
                    && !jobs
                        .iter()
                        .any(|job| ro3_data::int_value(job) == Some(i64::from(career))) =>
            {
                continue
            }
            _ => {}
        }
        if int(row, "_iQuestLimit") != 0
            || int(row, "_iActivityid") != 0
            || int(row, "_iCoefficient") != 0
            || int(row, "_iBind") != 0
            || int(row, "_iAttenuationPlanID") != 0
            || has_values(row.get("_kServerLevel"))
        {
            return Err(Error::Resolution);
        }
        let bind = pool_bind(row)?;
        let min_count = int(row, "_iMinNumber");
        let max_count = int(row, "_iMaxNumber");
        if min_count <= 0 || max_count < min_count {
            return Err(Error::Resolution);
        }
        validate_ordinary(
            data,
            &Grant {
                entry: int(row, "_kDropItem") as i32,
                count: min_count,
                bind,
            },
        )?;
        candidates.push((row, weight));
    }
    let mut total: i64 = candidates.iter().map(|(_, weight)| *weight).sum();
    let mut chosen = 0;
    while chosen < picks && !candidates.is_empty() && total > 0 {
        let mut roll = rng.gen_range(0..u32::try_from(total).unwrap_or(u32::MAX)) as i64;
        let mut index = 0;
        for (position, (_, weight)) in candidates.iter().enumerate() {
            roll -= weight;
            if roll < 0 {
                index = position;
                break;
            }
        }
        let (row, weight) = candidates.remove(index);
        total -= weight;
        chosen += 1;
        let min = int(row, "_iMinNumber");
        let max = int(row, "_iMaxNumber");
        let grant = Grant {
            entry: int(row, "_kDropItem") as i32,
            count: rng.gen_range(min..=max),
            bind: pool_bind(row)?,
        };
        validate_ordinary(data, &grant)?;
        grants.push(grant);
    }
    Ok(())
}

fn pool_bind(row: &Value) -> Result<i32> {
    let Some(value) = row.get("_kIsBindGive") else {
        return Ok(0);
    };
    match value {
        Value::Object(empty) if empty.is_empty() => Ok(0),
        Value::Array(items) if items.is_empty() => Ok(0),
        Value::Array(items) if items.len() == 1 && items[0].as_i64() == Some(1) => Ok(1),
        _ => Err(Error::Resolution),
    }
}

fn validate(data: &GameData, grant: &Grant) -> Result<()> {
    if grant.entry <= 0 || grant.count <= 0 || !(0..=2).contains(&grant.bind) {
        return Err(Error::Resolution);
    }
    let item = data
        .row("ItemConfig", i64::from(grant.entry))
        .ok_or(Error::Resolution)?;
    if grant.bind == 2 || (int(item, "_iType") == 1 && grant.bind != 0) {
        return Err(Error::Resolution);
    }
    if grant.bind == 1 && (grant.entry == 100 || grant.entry == 101 || int(item, "_iTrade") != 0) {
        return Err(Error::Resolution);
    }
    Ok(())
}

fn validate_ordinary(data: &GameData, grant: &Grant) -> Result<()> {
    if grant.entry == 100 || grant.entry == 101 {
        return Err(Error::Resolution);
    }
    validate(data, grant)
}

fn exact_i64(value: &Value) -> Result<i64> {
    number(value)
        .filter(|value| value.is_finite() && *value >= 0.0 && value.fract() == 0.0)
        .map(|value| value as i64)
        .ok_or(Error::Resolution)
}

fn exact_i32(value: &Value) -> Result<i32> {
    i32::try_from(exact_i64(value)?).map_err(|_| Error::Resolution)
}

fn has_values(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(items)) => !items.is_empty(),
        Some(value) => number(value).unwrap_or(1.0) != 0.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::rngs::StdRng;
    use rand::SeedableRng;
    use serde_json::json;

    #[test]
    fn base_exp_is_virtual_entry_one_hundred_and_invalid_forms_refuse() {
        let root = std::env::temp_dir().join(format!(
            "ro3-awards-exp-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config/MultiverseGroupConfig.json"),
            r#"{"900":{"_iType":0,"_iValue_default":901}}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("config/ItemConfig.json"),
            r#"{"7":{"_iType":1},"100":{"_iType":9},"101":{"_iType":9}}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("config/AwardConfig.json"),
            r#"{"901":[{"_kEXP":[1,120]}]}"#,
        )
        .unwrap();
        let data = GameData::load(&root);
        let plan = resolve(&data, 900, 1, 10, 1, &mut StdRng::seed_from_u64(1)).unwrap();
        assert_eq!(
            plan.grants,
            vec![Grant {
                entry: 100,
                count: 120,
                bind: 0
            }]
        );
        for invalid in [
            json!(null),
            json!([]),
            json!([1]),
            json!([1, 120, 0]),
            json!([2, 120]),
            json!([1, 0]),
            json!([1, -1]),
            json!([1, 1.5]),
            json!([1, "120"]),
            json!([1, 2_147_483_648i64]),
            json!([1, {}]),
        ] {
            std::fs::write(
                root.join("config/AwardConfig.json"),
                serde_json::to_vec(&json!({"901":[{"_kEXP":invalid}]})).unwrap(),
            )
            .unwrap();
            let data = GameData::load(&root);
            assert_eq!(
                resolve(&data, 900, 1, 10, 1, &mut StdRng::seed_from_u64(1)),
                Err(Error::Resolution)
            );
        }
        for entry in [100, 101] {
            std::fs::write(
                root.join("config/AwardConfig.json"),
                serde_json::to_vec(&json!({"901":[{"_kAward":[[entry, 1, 0]]}]})).unwrap(),
            )
            .unwrap();
            let data = GameData::load(&root);
            assert_eq!(
                resolve(&data, 900, 1, 10, 1, &mut StdRng::seed_from_u64(1)),
                Err(Error::Resolution)
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn resolves_fixed_choice_options_and_conditions() {
        let root = std::env::temp_dir().join(format!("ro3-awards-fixed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config/MultiverseGroupConfig.json"),
            r#"{"900":{"_iType":0,"_iValue_default":901}}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("config/AwardConfig.json"),
            r#"{"901":[{"_kAward":[[7,2,0],[501,3,0]],"_kCondition":[[2,1,5]],"_kEXP":{}}]}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("config/ItemConfig.json"),
            r#"{"7":{"_iType":1},"501":{"_iType":9}}"#,
        )
        .unwrap();
        let data = GameData::load(&root);
        let plan = resolve(&data, 900, 1, 10, 1, &mut StdRng::seed_from_u64(1)).unwrap();
        assert_eq!(
            plan.grants,
            vec![
                Grant {
                    entry: 7,
                    count: 2,
                    bind: 0
                },
                Grant {
                    entry: 501,
                    count: 3,
                    bind: 0
                }
            ]
        );
        assert_eq!(
            resolve(&data, 900, 6, 10, 1, &mut StdRng::seed_from_u64(1)),
            Err(Error::Condition)
        );
        std::fs::write(
            root.join("config/AwardConfig.json"),
            r#"{"901":[{"_kServerOpenDay":[1,2],"_kAward":[[7,1,0]]},{"_kServerOpenDay":[3,9],"_iDropPool":902}]}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("config/DropPoolConfig.json"),
            r#"{"902":{"_iDropGroup_1":[903,1000000,1,1]}}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("config/DropGroupConfig.json"),
            r#"{"903":[{"_iWeights":1,"_kDropItem":501,"_iMinNumber":4,"_iMaxNumber":4}]}"#,
        )
        .unwrap();
        let data = GameData::load(&root);
        assert_eq!(
            resolve(&data, 900, 1, 10, 2, &mut StdRng::seed_from_u64(1))
                .unwrap()
                .grants,
            vec![Grant {
                entry: 7,
                count: 1,
                bind: 0
            }]
        );
        assert_eq!(
            resolve(&data, 900, 1, 10, 3, &mut StdRng::seed_from_u64(1))
                .unwrap()
                .grants,
            vec![Grant {
                entry: 501,
                count: 4,
                bind: 0
            }]
        );
        let _ = std::fs::remove_dir_all(root);
    }
}

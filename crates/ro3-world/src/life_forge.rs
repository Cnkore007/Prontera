//! Life professions, recipe learning, forging, gathering study and vigor items.
//!
//! Upstream `LifeJobService` owns `DBLifeJobInfo`, the 33501/33504/33506/33510
//! production flow and vigor payment. Selected title-skill modifiers, season
//! reconciliation and vigor-item recovery share the same authoritative state.

use std::collections::{BTreeMap, HashMap};

use prost::Message;
use rand::Rng;
use ro3_data::{int, int_value, GameData};
use ro3_db::ItemRow;
use ro3_proto::romsg::{
    db_life_job_info_increment, CheckCanCollectNtf, DbLifeJobInfo, DbLifeJobInfoDetail,
    DbLifeJobInfoIncrement, GetForgeCostTimeReq, GetForgeCostTimeResp, GetHealthCostAllReq,
    GetHealthCostNtf, GetHealthCostReq, ItemBaseInfo, LifeJobTitleInfo, StartForgeReq,
    StartForgeResp, StudyCollectionDropReq, StudyCollectionDropResp, StudyCollectionReq,
    StudyCollectionResp, StudyRecipeReq, StudyRecipeResp, SwitchLifeJobReq, SwitchLifeJobResp,
};
use tracing::warn;

use crate::life_jobs::{
    ERROR_LIFE_CONFIG, ERROR_LIFE_REQUIREMENTS, ERROR_LIFE_VIGOR, ERROR_LIFE_VIGOR_OVERFLOW,
    LIFE_PLAY_BOOK, VIGOR_ID,
};
use crate::{
    awards, function_condition, grant_items, item_base_info, pay_exchange_costs, FunctionContext,
};

pub const SYNC: u32 = 5010;
pub const SWITCH: u32 = 33501;
pub const START_FORGE: u32 = 33504;
pub const STUDY_RECIPE: u32 = 33506;
pub const STUDY_COLLECTION: u32 = 33507;
pub const STUDY_DROP: u32 = 33508;
pub const CHECK_COLLECT: u32 = 33509;
pub const FORGE_TIME: u32 = 33510;
pub const HEALTH_ALL: u32 = 33513;
pub const HEALTH_ONE: u32 = 33514;
pub const HEALTH_NOTIFY: u32 = 33515;

pub const ERROR_LIFE_RECIPE: i32 = 6610;
pub const ERROR_LIFE_WRONG_JOB: i32 = 6613;
pub const ERROR_LIFE_ALREADY_LEARNED: i32 = 6619;
pub const ERROR_LIFE_COLLECTION_LOCKED: i32 = 6614;
pub const ERROR_LIFE_COLLECTION_LEARNED: i32 = 6623;
pub const ERROR_LIFE_INVALID_JOB: i32 = 6624;
pub const ERROR_LIFE_FOOD_ATTEMPTS: i32 = 2065;

#[derive(Debug, Clone)]
pub struct ForgeAttempt {
    pub recipe: i64,
    pub started_ms: i64,
    pub duration_ms: i32,
    pub scene: i64,
    pub instance_id: i64,
    pub job: i64,
}

#[derive(Debug, Clone)]
pub struct Runtime {
    pub job: DbLifeJobInfo,
    pub persisted: Option<Vec<u8>>,
    pub forge: Option<ForgeAttempt>,
}

impl Runtime {
    pub fn load(raw: Option<Vec<u8>>, data: &GameData, reset_season: bool) -> Result<Self, i32> {
        let mut job = match raw.as_deref() {
            Some(bytes) => DbLifeJobInfo::decode(bytes).map_err(|_| ERROR_LIFE_CONFIG)?,
            None => DbLifeJobInfo::default(),
        };
        if reset_season {
            job.magic_food_times.clear();
            for info in job
                .life_job_info_map
                .values_mut()
                .filter(|info| info.job_level > 0)
            {
                info.title_info = Some(LifeJobTitleInfo {
                    job_level: 1,
                    ..Default::default()
                });
            }
        }
        normalize(&mut job, data);
        crate::life_titles::normalize_titles(data, &mut job);
        Ok(Self {
            job,
            persisted: raw,
            forge: None,
        })
    }

    pub fn bytes(&self) -> Vec<u8> {
        self.job.encode_to_vec()
    }
}

fn normalize(job: &mut DbLifeJobInfo, data: &GameData) {
    job.ro3_define_sync_version = 9998;
    for (id, row) in data.table("LifeJobConfig") {
        let Ok(id) = id.parse::<i64>() else { continue };
        if int(row, "_iID") != id {
            continue;
        }
        job.life_job_info_map
            .entry(id)
            .or_insert_with(|| DbLifeJobInfoDetail {
                job_id: id,
                title_info: Some(LifeJobTitleInfo::default()),
                tools_info: Some(Default::default()),
                gather_info: Some(Default::default()),
                build_info: Some(Default::default()),
                ..Default::default()
            });
    }
    for id in job.active_lifejob.values().copied() {
        job.life_job_info_map
            .entry(id)
            .or_insert_with(|| DbLifeJobInfoDetail {
                job_id: id,
                job_level: 1,
                title_info: Some(LifeJobTitleInfo {
                    job_level: 1,
                    ..Default::default()
                }),
                tools_info: Some(Default::default()),
                gather_info: Some(Default::default()),
                build_info: Some(Default::default()),
                ..Default::default()
            });
    }
}

pub(crate) fn current(_data: &GameData, row: &serde_json::Value) -> bool {
    let books = ro3_data::numbers(row, "_kMultiverseArray");
    books.is_empty()
        || books
            .iter()
            .any(|book| *book == 0.0 || *book == LIFE_PLAY_BOOK as f64)
}

pub(crate) fn active_level(job: &DbLifeJobInfo, id: i64) -> i64 {
    if !job.active_lifejob.values().any(|active| *active == id) {
        return -1;
    }
    job.life_job_info_map
        .get(&id)
        .map_or(0, |info| info.job_level)
}

pub(crate) fn costs(
    row: &serde_json::Value,
    field: &str,
    multiplier: i64,
) -> Result<Vec<(i32, i64)>, i32> {
    let Some(rows) = row.get(field).and_then(serde_json::Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut result = Vec::new();
    for pair in rows {
        let pair = pair.as_array().ok_or(ERROR_LIFE_CONFIG)?;
        if pair.len() != 2 {
            return Err(ERROR_LIFE_CONFIG);
        }
        let entry = pair[0].as_i64().ok_or(ERROR_LIFE_CONFIG)?;
        let count = pair[1].as_i64().ok_or(ERROR_LIFE_CONFIG)?;
        let entry = i32::try_from(entry).map_err(|_| ERROR_LIFE_CONFIG)?;
        let count = count.checked_mul(multiplier).ok_or(ERROR_LIFE_CONFIG)?;
        if entry <= 0 || count < 0 {
            return Err(ERROR_LIFE_CONFIG);
        }
        result.push((entry, count));
    }
    Ok(result)
}

pub(crate) fn life_condition(
    data: &GameData,
    role: &crate::RoleInWorld,
    job: &DbLifeJobInfo,
    condition_id: i64,
    server_start_secs: u64,
) -> bool {
    if condition_id == 0 {
        return true;
    }
    let Some(condition) = data.row("LC_ConditionList", condition_id) else {
        return false;
    };
    let Some(subs) = condition
        .get("m_kSubConditionList")
        .and_then(serde_json::Value::as_array)
    else {
        return true;
    };
    if subs.iter().all(|sub| {
        sub.get("m_kData")
            .and_then(serde_json::Value::as_array)
            .and_then(|values| values.first())
            .and_then(int_value)
            == Some(11001)
    }) {
        for sub in subs {
            let values = sub
                .get("m_kData")
                .and_then(serde_json::Value::as_array)
                .expect("checked above");
            if values.len() < 3 {
                return false;
            }
            let needed_job = values[1].as_i64().unwrap_or(0);
            let needed_level = values[2].as_i64().unwrap_or(0);
            let open = active_level(job, needed_job) >= needed_level;
            let inverse = sub
                .get("m_bInverse")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            if open == inverse {
                return false;
            }
        }
        return true;
    }
    function_condition(
        &FunctionContext {
            data,
            role: &role.row,
            items: &role.items,
            currency: &role.currency,
            task_book: role.task_book.as_ref().map(|(book, _)| book),
            server_start_secs,
            now_secs: crate::now_secs(),
        },
        condition_id,
        0,
    )
}

fn definition_error(
    data: &GameData,
    role: &crate::RoleInWorld,
    job: &DbLifeJobInfo,
    row: Option<&serde_json::Value>,
    condition: &str,
    server_start_secs: u64,
) -> i32 {
    let Some(row) = row else {
        return ERROR_LIFE_CONFIG;
    };
    if !current(data, row) {
        return ERROR_LIFE_CONFIG;
    }
    if active_level(job, int(row, "_iJobId")) < 0 {
        return ERROR_LIFE_WRONG_JOB;
    }
    if !life_condition(data, role, job, int(row, condition), server_start_secs) {
        return ERROR_LIFE_REQUIREMENTS;
    }
    0
}

fn recipe_error(
    data: &GameData,
    role: &crate::RoleInWorld,
    job: &DbLifeJobInfo,
    recipe: i64,
    server_start_secs: u64,
) -> i32 {
    let Some(row) = data.row("LifeFormulaConfig", recipe) else {
        return ERROR_LIFE_CONFIG;
    };
    let error = definition_error(
        data,
        role,
        job,
        Some(row),
        "_iUnlockCondition",
        server_start_secs,
    );
    if error != 0 {
        return error;
    }
    let job_id = int(row, "_iJobId");
    if !job
        .life_job_info_map
        .get(&job_id)
        .and_then(|info| info.build_info.as_ref())
        .is_some_and(|build| build.recipe_list.contains_key(&recipe))
    {
        return ERROR_LIFE_RECIPE;
    }
    0
}

fn unlock_collection(
    data: &GameData,
    role: &crate::RoleInWorld,
    job: &mut DbLifeJobInfo,
    row: &serde_json::Value,
    server_start_secs: u64,
) -> Result<(), i32> {
    let job_id = int(row, "_iJobId");
    let collection_id = int(row, "_iCollectionId");
    job.life_job_info_map
        .get_mut(&job_id)
        .ok_or(ERROR_LIFE_CONFIG)?
        .gather_info
        .get_or_insert_with(Default::default)
        .item_details
        .entry(collection_id)
        .or_insert(1);
    for drop in integer_numbers(row, "_iDropId") {
        let Some(drop_row) = data.row("LifeDropConfig", drop) else {
            continue;
        };
        if job.life_job_un_lock_drop.contains_key(&drop)
            || !costs(drop_row, "_kUnlockcost", 1)?.is_empty()
            || !life_condition(
                data,
                role,
                job,
                int(drop_row, "_iCondition"),
                server_start_secs,
            )
        {
            continue;
        }
        job.life_job_un_lock_drop.insert(drop, 1);
    }
    Ok(())
}

fn unlock_earned(
    data: &GameData,
    role: &crate::RoleInWorld,
    job: &mut DbLifeJobInfo,
    server_start_secs: u64,
) -> Result<(), i32> {
    for row in data.table("LifeCollectionConfig").values() {
        if !current(data, row) {
            continue;
        }
        let job_id = int(row, "_iJobId");
        if active_level(job, job_id) <= 0 {
            continue;
        }
        let collection_id = int(row, "_iCollectionId");
        let learned = job
            .life_job_info_map
            .get(&job_id)
            .and_then(|info| info.gather_info.as_ref())
            .is_some_and(|gather| gather.item_details.contains_key(&collection_id));
        if !learned && !life_condition(data, role, job, int(row, "_iCondition"), server_start_secs)
        {
            continue;
        }
        unlock_collection(data, role, job, row, server_start_secs)?;
    }
    Ok(())
}

fn add_job_exp(
    data: &GameData,
    role: &crate::RoleInWorld,
    job: &mut DbLifeJobInfo,
    job_id: i64,
    amount: i64,
    server_start_secs: u64,
) -> Result<(), i32> {
    {
        let info = job
            .life_job_info_map
            .get_mut(&job_id)
            .ok_or(ERROR_LIFE_CONFIG)?;
        info.job_exp = info.job_exp.checked_add(amount).ok_or(ERROR_LIFE_CONFIG)?;
    }
    for _ in 0..64 {
        let next_level = job
            .life_job_info_map
            .get(&job_id)
            .and_then(|info| info.job_level.checked_add(1))
            .ok_or(ERROR_LIFE_CONFIG)?;
        let Some(row) = data.table("LifeJobLevelConfig").values().find(|row| {
            current(data, row) && int(row, "_iJobId") == job_id && int(row, "_iLevel") == next_level
        }) else {
            break;
        };
        let needed = int(row, "_iNextNeedExp");
        if needed <= 0
            || job
                .life_job_info_map
                .get(&job_id)
                .is_none_or(|info| info.job_exp < needed)
        {
            break;
        }
        if !life_condition(data, role, job, int(row, "_iCondition"), server_start_secs) {
            break;
        }
        let info = job
            .life_job_info_map
            .get_mut(&job_id)
            .ok_or(ERROR_LIFE_CONFIG)?;
        info.job_exp -= needed;
        info.job_level = next_level;
        unlock_earned(data, role, job, server_start_secs)?;
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub(crate) struct GatherPlan {
    pub next_job: DbLifeJobInfo,
    pub next_life: crate::life_jobs::LifeState,
    pub next_items: Vec<ItemRow>,
    pub next_currency: Vec<(i32, i64)>,
}

/// Validate the learned/active collection and its usable (currency-aware) vigor.
#[allow(clippy::too_many_arguments)]
pub(crate) fn gather_error(
    data: &GameData,
    role: &crate::RoleInWorld,
    job: &DbLifeJobInfo,
    life: &crate::life_jobs::LifeState,
    currency: &[(i32, i64)],
    collection_id: i64,
    now_secs: i64,
    offset: i64,
    server_start_secs: u64,
) -> i32 {
    let Some(row) = data.row("LifeCollectionConfig", collection_id) else {
        return ERROR_LIFE_CONFIG;
    };
    let error = definition_error(data, role, job, Some(row), "_iCondition", server_start_secs);
    if error != 0 {
        return error;
    }
    let job_id = int(row, "_iJobId");
    if !job
        .life_job_info_map
        .get(&job_id)
        .and_then(|info| info.gather_info.as_ref())
        .is_some_and(|gather| gather.item_details.contains_key(&collection_id))
    {
        return crate::life_forge::ERROR_LIFE_COLLECTION_LOCKED;
    }
    let mut projected = life.clone();
    projected.reconcile_day(data, now_secs, offset);
    let currency_vigor = currency
        .iter()
        .find(|(id, _)| *id == crate::life_jobs::VIGOR_CURRENCY_ID)
        .map_or(0, |(_, amount)| *amount);
    let usable = projected.projection(data, currency_vigor).restrict_count[&VIGOR_ID].count;
    if usable < crate::life_titles::vigor_cost(data, job, row, false) {
        ERROR_LIFE_VIGOR
    } else {
        0
    }
}

/// Freeze one collection's drops, selected-skill effects and profession state.
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_gather(
    data: &GameData,
    role: &crate::RoleInWorld,
    job: &DbLifeJobInfo,
    life: &crate::life_jobs::LifeState,
    items: &[ItemRow],
    currency: &[(i32, i64)],
    collection_id: i64,
    scene: i64,
    point_id: i32,
    extra_main: i32,
    now_secs: i64,
    offset: i64,
    server_open_secs: u64,
) -> Result<GatherPlan, i32> {
    if !(0..=100).contains(&extra_main) {
        return Err(crate::ERROR_PARAMETER);
    }
    let error = gather_error(
        data,
        role,
        job,
        life,
        currency,
        collection_id,
        now_secs,
        offset,
        server_open_secs,
    );
    if error != 0 {
        return Err(error);
    }
    let row = data
        .row("LifeCollectionConfig", collection_id)
        .expect("validated collection");
    let open_day = GameData::server_day(server_open_secs, now_secs.max(0) as u64) as i32;
    let mut grants = Vec::new();
    let mut main = Vec::new();
    for drop_id in integer_numbers(row, "_iDropId") {
        if !job.life_job_un_lock_drop.contains_key(&drop_id) {
            continue;
        }
        let Some(drop) = data.row("LifeDropConfig", drop_id) else {
            continue;
        };
        if !life_condition(data, role, job, int(drop, "_iCondition"), server_open_secs)
            || rand::thread_rng().gen_range(0..10_000)
                >= crate::life_titles::drop_chance(data, job, drop)
        {
            continue;
        }
        let group = int(drop, "_iMultiGroupIDId");
        let resolved = awards::resolve(
            data,
            group,
            role.row.level,
            role.row.career,
            open_day,
            &mut rand::thread_rng(),
        )
        .map_err(|_| ERROR_LIFE_CONFIG)?;
        for grant in resolved.grants {
            // The life-job transaction has no virtual-EXP/binding leg. Reject these
            // authored groups instead of silently dropping an economic component.
            if grant.bind != 0
                || matches!(grant.entry, 100 | 101)
                || data.row("ItemConfig", i64::from(grant.entry)).is_none()
            {
                return Err(ERROR_LIFE_CONFIG);
            }
            if int(drop, "_iIsMain") == 1 {
                main.push(grant.clone());
            }
            grants.push(grant);
        }
    }
    let mut next_job = job.clone();
    let mut next_life = life.clone();
    next_life.reconcile_day(data, now_secs, offset);
    let mut next_items = items.to_vec();
    let mut next_currency = currency.to_vec();
    let mut currency_vigor = next_currency
        .iter()
        .find(|(id, _)| *id == crate::life_jobs::VIGOR_CURRENCY_ID)
        .map_or(0, |(_, amount)| *amount);
    let usable = next_life.projection(data, currency_vigor).restrict_count[&VIGOR_ID].count;
    crate::life_titles::apply_skill_rewards(
        data,
        role,
        job,
        &mut next_job,
        row,
        false,
        &mut grants,
        &mut Vec::new(),
        &main,
        extra_main,
        open_day,
        usable,
    )?;
    let cost = if crate::life_titles::roll_free_vigor(data, job, false) {
        0
    } else {
        crate::life_titles::vigor_cost(data, job, row, false)
    };
    next_life.spend(cost, &mut currency_vigor)?;
    if let Some((_, amount)) = next_currency
        .iter_mut()
        .find(|(id, _)| *id == crate::life_jobs::VIGOR_CURRENCY_ID)
    {
        *amount = currency_vigor;
    } else if currency_vigor > 0 {
        next_currency.push((crate::life_jobs::VIGOR_CURRENCY_ID, currency_vigor));
    }
    crate::life_titles::recover_zero_vigor(data, job, &mut next_life, currency_vigor)?;
    grant_items(
        data,
        &mut next_items,
        &mut next_currency,
        &merged_grants_items(&grants)?,
    );
    if !crate::progression::capacity_ok(data, &next_items) {
        return Err(crate::ERROR_BAG_FULL);
    }
    if scene > 0 && point_id > 0 {
        next_job
            .general_collection_times_by_map
            .entry(scene)
            .or_default()
            .times
            .entry(i64::from(point_id))
            .and_modify(|count| *count = count.saturating_add(1))
            .or_insert(1);
    }
    let job_id = int(row, "_iJobId");
    add_job_exp(
        data,
        role,
        &mut next_job,
        job_id,
        crate::life_titles::operation_exp(data, job, row, false),
        server_open_secs,
    )?;
    crate::life_titles::normalize_titles(data, &mut next_job);
    if let Some(vigor) = next_life.restrict.restrict_count.get_mut(&VIGOR_ID) {
        vigor.limit_count = crate::life_titles::vigor_limit(data, &next_job);
    }
    Ok(GatherPlan {
        next_job,
        next_life,
        next_items,
        next_currency,
    })
}

fn integer_numbers(row: &serde_json::Value, field: &str) -> Vec<i64> {
    ro3_data::numbers(row, field)
        .into_iter()
        .filter(|value| value.is_finite())
        .map(|value| value.round().clamp(i64::MIN as f64, i64::MAX as f64) as i64)
        .collect()
}

fn merged_grants_items(grants: &[awards::Grant]) -> Result<Vec<(i64, i64)>, i32> {
    let mut merged = BTreeMap::<i64, i64>::new();
    for grant in grants {
        let count = merged.entry(i64::from(grant.entry)).or_default();
        *count = count.checked_add(grant.count).ok_or(ERROR_LIFE_CONFIG)?;
        if *count > i64::from(i32::MAX) {
            return Err(ERROR_LIFE_CONFIG);
        }
    }
    Ok(merged.into_iter().collect())
}

fn full_increment(job: &DbLifeJobInfo, version: i64) -> DbLifeJobInfoIncrement {
    use db_life_job_info_increment::active_lifejob_field_increment::Value as ActiveValue;
    use db_life_job_info_increment::general_collection_times_by_map_field_increment::Value as MapValue;
    use db_life_job_info_increment::general_collection_times_field_increment::Value as TimesValue;
    use db_life_job_info_increment::life_job_info_map_field_increment::Value as InfoValue;
    use db_life_job_info_increment::life_job_un_lock_drop_field_increment::Value as DropValue;
    use db_life_job_info_increment::magic_food_times_field_increment::Value as FoodValue;

    let mut active_lifejob = job
        .active_lifejob
        .iter()
        .map(|(&id, &value)| {
            (
                id,
                db_life_job_info_increment::ActiveLifejobFieldIncrement {
                    value: Some(ActiveValue::All(value)),
                },
            )
        })
        .collect::<HashMap<_, _>>();
    if active_lifejob.is_empty() {
        active_lifejob.insert(
            0,
            db_life_job_info_increment::ActiveLifejobFieldIncrement {
                value: Some(ActiveValue::Del(true)),
            },
        );
    }
    let mut life_job_info_map = job
        .life_job_info_map
        .iter()
        .map(|(&id, info)| {
            (
                id,
                db_life_job_info_increment::LifeJobInfoMapFieldIncrement {
                    value: Some(InfoValue::All(info.clone())),
                },
            )
        })
        .collect::<HashMap<_, _>>();
    if life_job_info_map.is_empty() {
        life_job_info_map.insert(
            0,
            db_life_job_info_increment::LifeJobInfoMapFieldIncrement {
                value: Some(InfoValue::Del(true)),
            },
        );
    }
    let mut life_job_un_lock_drop = job
        .life_job_un_lock_drop
        .iter()
        .map(|(&id, &value)| {
            (
                id,
                db_life_job_info_increment::LifeJobUnLockDropFieldIncrement {
                    value: Some(DropValue::All(value)),
                },
            )
        })
        .collect::<HashMap<_, _>>();
    if life_job_un_lock_drop.is_empty() {
        life_job_un_lock_drop.insert(
            0,
            db_life_job_info_increment::LifeJobUnLockDropFieldIncrement {
                value: Some(DropValue::Del(true)),
            },
        );
    }
    let mut general_collection_times = job
        .general_collection_times
        .iter()
        .map(|(&id, &value)| {
            (
                id,
                db_life_job_info_increment::GeneralCollectionTimesFieldIncrement {
                    value: Some(TimesValue::All(value)),
                },
            )
        })
        .collect::<HashMap<_, _>>();
    if general_collection_times.is_empty() {
        general_collection_times.insert(
            0,
            db_life_job_info_increment::GeneralCollectionTimesFieldIncrement {
                value: Some(TimesValue::Del(true)),
            },
        );
    }
    let mut magic_food_times = job
        .magic_food_times
        .iter()
        .map(|(&id, &value)| {
            (
                id,
                db_life_job_info_increment::MagicFoodTimesFieldIncrement {
                    value: Some(FoodValue::All(value)),
                },
            )
        })
        .collect::<HashMap<_, _>>();
    if magic_food_times.is_empty() {
        magic_food_times.insert(
            0,
            db_life_job_info_increment::MagicFoodTimesFieldIncrement {
                value: Some(FoodValue::Del(true)),
            },
        );
    }
    DbLifeJobInfoIncrement {
        version,
        sync_all_mark: true,
        active_lifejob,
        life_job_info_map,
        life_job_un_lock_drop,
        general_collection_times,
        already_ntf: job
            .already_ntf
            .iter()
            .map(|(&id, &value)| {
                (
                    id,
                    db_life_job_info_increment::AlreadyNtfFieldIncrement {
                        value: Some(
                            db_life_job_info_increment::already_ntf_field_increment::Value::All(
                                value,
                            ),
                        ),
                    },
                )
            })
            .collect(),
        game_info: Some(db_life_job_info_increment::GameInfoFieldIncrement {
            value: Some(
                db_life_job_info_increment::game_info_field_increment::Value::All(
                    job.game_info.clone().unwrap_or_default(),
                ),
            ),
        }),
        magic_food_times,
        general_collection_times_by_map: job
            .general_collection_times_by_map
            .iter()
            .map(|(&id, value)| {
                (
                    id,
                    db_life_job_info_increment::GeneralCollectionTimesByMapFieldIncrement {
                        value: Some(MapValue::All(value.clone())),
                    },
                )
            })
            .collect(),
    }
}

fn weighted_output(
    data: &GameData,
    role: &crate::RoleInWorld,
    row: &serde_json::Value,
    open_day: i32,
) -> Result<(i64, Vec<awards::Grant>), i32> {
    let Some(outputs) = row
        .get("_iSuccessOutput")
        .and_then(serde_json::Value::as_array)
    else {
        return Err(ERROR_LIFE_CONFIG);
    };
    let mut total = 0_i64;
    for output in outputs {
        let output = output.as_array().ok_or(ERROR_LIFE_CONFIG)?;
        if output.len() != 3 {
            return Err(ERROR_LIFE_CONFIG);
        }
        let weight = output[1].as_i64().ok_or(ERROR_LIFE_CONFIG)?;
        if weight < 0 || output[0].as_i64().is_none() || output[2].as_i64().is_none() {
            return Err(ERROR_LIFE_CONFIG);
        }
        total = total.checked_add(weight).ok_or(ERROR_LIFE_CONFIG)?;
    }
    if total <= 0 {
        return Err(ERROR_LIFE_CONFIG);
    }
    let mut roll = rand::thread_rng().gen_range(0..total);
    for output in outputs {
        let output = output.as_array().expect("validated");
        roll -= output[1].as_i64().expect("validated");
        if roll < 0 {
            let kind = output[0].as_i64().expect("validated");
            let group = output[2].as_i64().expect("validated");
            let plan = awards::resolve(
                data,
                group,
                role.row.level,
                role.row.career,
                open_day,
                &mut rand::thread_rng(),
            )
            .map_err(|_| ERROR_LIFE_CONFIG)?;
            let mut grants = plan.grants;
            for grant in &grants {
                if grant.bind != 0
                    || matches!(grant.entry, 100 | 101)
                    || data.row("ItemConfig", i64::from(grant.entry)).is_none()
                {
                    return Err(ERROR_LIFE_CONFIG);
                }
            }
            if grants.is_empty() {
                return Err(ERROR_LIFE_CONFIG);
            }
            return Ok((kind, std::mem::take(&mut grants)));
        }
    }
    Err(ERROR_LIFE_CONFIG)
}

fn merged_grants(groups: &BTreeMap<i64, Vec<awards::Grant>>) -> Result<Vec<(i64, i64)>, i32> {
    let mut merged = BTreeMap::<i64, i64>::new();
    for grants in groups.values() {
        for grant in grants {
            let entry = merged.entry(i64::from(grant.entry)).or_default();
            *entry = entry.checked_add(grant.count).ok_or(ERROR_LIFE_CONFIG)?;
            if *entry > i64::from(i32::MAX) {
                return Err(ERROR_LIFE_CONFIG);
            }
        }
    }
    Ok(merged.into_iter().collect())
}

fn output_map(
    data: &GameData,
    items: &[ItemRow],
    groups: &BTreeMap<i64, Vec<awards::Grant>>,
) -> HashMap<i64, ro3_proto::romsg::RepeatedItemBaseInfo> {
    let mut result = HashMap::new();
    for (&kind, grants) in groups {
        let mut totals = BTreeMap::<i32, i64>::new();
        for grant in grants {
            *totals.entry(grant.entry).or_default() += grant.count;
        }
        let mut infos = Vec::new();
        for (entry, count) in totals {
            let mut info = items
                .iter()
                .find(|item| item.grid == 0 && item.entry == entry)
                .map(|item| item_base_info(data, item))
                .unwrap_or(ItemBaseInfo {
                    item_entry: entry,
                    ..Default::default()
                });
            info.stack = count as i32;
            infos.push(info);
        }
        result.insert(
            kind,
            ro3_proto::romsg::RepeatedItemBaseInfo { items: infos },
        );
    }
    result
}

impl crate::LoopState {
    pub(crate) fn cancel_life_forge(&mut self, session_id: u64) {
        if let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        {
            if let Some(runtime) = self.life_forge.get_mut(&role.row.id) {
                runtime.forge = None;
            }
        }
    }

    pub(crate) fn leave_life_job(&mut self, session_id: u64) {
        if let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        {
            self.life_forge.remove(&role.row.id);
        }
    }

    pub(crate) async fn load_life_job_for_role(&mut self, role_id: i64) -> Result<(), String> {
        let raw = self
            .roles
            .load_life_job(role_id)
            .await
            .map_err(|error| format!("life job load failed: {error}"))?;
        let reset_season = self.life_jobs.get(&role_id).is_some_and(|runtime| {
            let book = runtime.state.runtime.food_book;
            book != 0 && book != LIFE_PLAY_BOOK
        });
        let mut runtime = Runtime::load(raw, self.world_data.data(), reset_season)
            .map_err(|error| format!("invalid life job: {error}"))?;
        let job_changed = runtime.persisted.as_ref() != Some(&runtime.bytes());
        let limit = crate::life_titles::vigor_limit(self.world_data.data(), &runtime.job);
        let job_update = ro3_db::LifeJobUpdate {
            expected: runtime.persisted.clone(),
            next: runtime.bytes(),
        };
        let mut next_life = self
            .life_jobs
            .get(&role_id)
            .map(|runtime| runtime.state.clone());
        if let Some(life) = next_life.as_mut() {
            life.runtime.food_book = LIFE_PLAY_BOOK;
            if let Some(vigor) = life.restrict.restrict_count.get_mut(&VIGOR_ID) {
                vigor.limit_count = limit;
            }
        }
        let life_bytes = next_life.as_ref().map(next_life_bytes);
        let life_changed = life_bytes.as_ref().is_some_and(|bytes| {
            self.life_jobs
                .get(&role_id)
                .is_some_and(|runtime| runtime.persisted.as_ref() != Some(bytes))
        });
        if job_changed || life_changed {
            if let (Some(bytes), Some(life)) = (life_bytes, next_life) {
                let expected = self.life_jobs[&role_id].persisted.clone();
                self.roles
                    .save_life_job_state(
                        role_id,
                        ro3_db::LifeStateUpdate {
                            expected,
                            restrict: bytes.0.clone(),
                            runtime: bytes.1.clone(),
                        },
                        job_update,
                    )
                    .await
                    .map_err(|error| format!("life reconcile save failed: {error}"))?;
                runtime.persisted = Some(runtime.bytes());
                self.life_forge.insert(role_id, runtime);
                if let Some(runtime) = self.life_jobs.get_mut(&role_id) {
                    runtime.state = life;
                    runtime.persisted = Some(bytes);
                }
            } else {
                self.roles
                    .save_life_job(role_id, job_update)
                    .await
                    .map_err(|error| format!("life job save failed: {error}"))?;
                runtime.persisted = Some(runtime.bytes());
                self.life_forge.insert(role_id, runtime);
            }
        } else {
            self.life_forge.insert(role_id, runtime);
        }
        Ok(())
    }

    pub(crate) async fn reconcile_life_vigor_limit(&mut self, role_id: i64) -> Result<(), String> {
        let Some(limit) = self
            .life_forge
            .get(&role_id)
            .map(|runtime| crate::life_titles::vigor_limit(self.world_data.data(), &runtime.job))
        else {
            return Ok(());
        };
        let changed = if let Some(life) = self.life_jobs.get_mut(&role_id) {
            if let Some(vigor) = life.state.restrict.restrict_count.get_mut(&VIGOR_ID) {
                if vigor.limit_count == limit {
                    false
                } else {
                    vigor.limit_count = limit;
                    true
                }
            } else {
                false
            }
        } else {
            false
        };
        if changed {
            self.persist_life_state(role_id, None).await?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) async fn persist_life_job(&mut self, role_id: i64) -> Result<(), String> {
        let Some(runtime) = self.life_forge.get_mut(&role_id) else {
            return Ok(());
        };
        let next = runtime.bytes();
        self.roles
            .save_life_job(
                role_id,
                ro3_db::LifeJobUpdate {
                    expected: runtime.persisted.clone(),
                    next: next.clone(),
                },
            )
            .await
            .map_err(|error| format!("life job save failed: {error}"))?;
        if let Some(runtime) = self.life_forge.get_mut(&role_id) {
            runtime.persisted = Some(next);
        }
        Ok(())
    }

    pub(crate) fn life_food_attributes(&self, role_id: i64) -> Vec<(i64, f64)> {
        let Some(job) = self.life_forge.get(&role_id) else {
            return Vec::new();
        };
        let food_book = self
            .life_jobs
            .get(&role_id)
            .map_or(0, |runtime| runtime.state.runtime.food_book);
        food_attributes(self.world_data.data(), &job.job, food_book)
    }

    pub(crate) fn send_life_job_sync(&mut self, session_id: u64) {
        let Some(job) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .and_then(|role| self.life_forge.get(&role.row.id))
            .map(|runtime| runtime.job.clone())
        else {
            return;
        };
        let version = self.next_sync_version(session_id, SYNC);
        self.send_game(session_id, SYNC, &full_increment(&job, version));
    }

    pub(crate) fn send_life_health(
        &mut self,
        session_id: u64,
        requested: Option<GetHealthCostReq>,
        result: i32,
    ) {
        let data = self.world_data.data();
        let job = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .and_then(|role| self.life_forge.get(&role.row.id))
            .map(|runtime| runtime.job.clone());
        let mut collect = HashMap::new();
        let mut forge = HashMap::new();
        for row in data.table("LifeCollectionConfig").values() {
            if current(data, row) {
                let cost = job.as_ref().map_or_else(
                    || int(row, "_iVitalitycost"),
                    |job| crate::life_titles::vigor_cost(data, job, row, false),
                );
                collect.insert(int(row, "_iCollectionId") as i32, cost as i32);
            }
        }
        for row in data.table("LifeFormulaConfig").values() {
            if current(data, row) {
                let cost = job.as_ref().map_or_else(
                    || int(row, "_iVitalitycost"),
                    |job| crate::life_titles::vigor_cost(data, job, row, true),
                );
                forge.insert(int(row, "_iFormulaId") as i32, cost as i32);
            }
        }
        let mut result = result;
        if let Some(req) = requested {
            let costs = if req.r#type == 0 { &forge } else { &collect };
            if !matches!(req.r#type, 0 | 1) || !costs.contains_key(&req.id) {
                result = ERROR_LIFE_CONFIG;
            }
        }
        self.send_game(
            session_id,
            HEALTH_NOTIFY,
            &GetHealthCostNtf {
                result,
                collect_health_cost: collect,
                forge_health_cost: forge,
            },
        );
    }

    pub(crate) async fn handle_life_forge_message(
        &mut self,
        session_id: u64,
        msg_id: u32,
        body: &[u8],
    ) -> Result<(), String> {
        match msg_id {
            SWITCH => {
                let req = SwitchLifeJobReq::decode(body).map_err(|_| "bad SwitchLifeJobReq")?;
                self.switch_life_job(session_id, req).await
            }
            STUDY_RECIPE => {
                let req = StudyRecipeReq::decode(body).map_err(|_| "bad StudyRecipeReq")?;
                self.study_recipe(session_id, req).await
            }
            STUDY_COLLECTION => {
                let req = StudyCollectionReq::decode(body).map_err(|_| "bad StudyCollectionReq")?;
                self.study_collection(session_id, req).await
            }
            STUDY_DROP => {
                let req = StudyCollectionDropReq::decode(body)
                    .map_err(|_| "bad StudyCollectionDropReq")?;
                self.study_collection_drop(session_id, req).await
            }
            CHECK_COLLECT => {
                self.send_game(
                    session_id,
                    CHECK_COLLECT,
                    &CheckCanCollectNtf {
                        result: crate::ERROR_PARAMETER,
                    },
                );
                Ok(())
            }
            FORGE_TIME => {
                let req =
                    GetForgeCostTimeReq::decode(body).map_err(|_| "bad GetForgeCostTimeReq")?;
                self.forge_time(session_id, req).await
            }
            START_FORGE => {
                let req = StartForgeReq::decode(body).map_err(|_| "bad StartForgeReq")?;
                self.start_forge(session_id, req).await
            }
            HEALTH_ALL => {
                GetHealthCostAllReq::decode(body).map_err(|_| "bad GetHealthCostAllReq")?;
                self.send_life_health(session_id, None, 0);
                Ok(())
            }
            HEALTH_ONE => {
                let req = GetHealthCostReq::decode(body).map_err(|_| "bad GetHealthCostReq")?;
                self.send_life_health(session_id, Some(req), 0);
                Ok(())
            }
            _ => Err("unknown life-job message".into()),
        }
    }

    async fn switch_life_job(
        &mut self,
        session_id: u64,
        req: SwitchLifeJobReq,
    ) -> Result<(), String> {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.clone())
        else {
            return Ok(());
        };
        let data = self.world_data.data();
        let row = data.row("LifeJobConfig", i64::from(req.new_lifejob_id));
        let mut result = if row.is_none() {
            ERROR_LIFE_INVALID_JOB
        } else if !matches!(req.op_job_type, 1 | 2) {
            crate::ERROR_PARAMETER
        } else if row.is_some_and(|row| int(row, "_iID") != i64::from(req.new_lifejob_id)) {
            ERROR_LIFE_INVALID_JOB
        } else {
            0
        };
        let mut next_job = self
            .life_forge
            .get(&role.row.id)
            .map(|runtime| runtime.job.clone());
        let mut next_items = role.items.clone();
        let mut next_currency = role.currency.clone();
        if result == 0 {
            let runtime = self.life_forge.get(&role.row.id).expect("loaded life job");
            if runtime
                .job
                .active_lifejob
                .values()
                .any(|id| *id == i64::from(req.new_lifejob_id))
            {
                result = ERROR_LIFE_ALREADY_LEARNED;
            } else if !life_condition(
                data,
                &role,
                &runtime.job,
                row.map(|row| int(row, "_iCondition")).unwrap_or(0),
                self.config.server_open_time_secs,
            ) {
                result = ERROR_LIFE_REQUIREMENTS;
            } else {
                next_job = Some(runtime.job.clone());
                let job = next_job.as_mut().expect("cloned");
                let job_id = i64::from(req.new_lifejob_id);
                job.active_lifejob.insert(req.op_job_type, job_id);
                let info =
                    job.life_job_info_map
                        .entry(job_id)
                        .or_insert_with(|| DbLifeJobInfoDetail {
                            job_id,
                            title_info: Some(LifeJobTitleInfo::default()),
                            tools_info: Some(Default::default()),
                            gather_info: Some(Default::default()),
                            build_info: Some(Default::default()),
                            ..Default::default()
                        });
                if info.job_level <= 0 {
                    info.job_level = 1;
                    info.title_info
                        .get_or_insert_with(Default::default)
                        .job_level = 1;
                }
                match costs(row.expect("validated"), "_iChangeConsume", 1)
                    .and_then(|cost| pay_exchange_costs(data, &next_items, &next_currency, &cost))
                {
                    Ok((items, currency)) => {
                        next_items = items;
                        next_currency = currency;
                        if let Err(error) =
                            unlock_earned(data, &role, job, self.config.server_open_time_secs)
                        {
                            result = error;
                        }
                    }
                    Err(error) => result = error,
                }
            }
        }
        if result == 0 {
            let mut next_job = next_job.expect("staged job");
            crate::life_titles::normalize_titles(data, &mut next_job);
            let mut next_life = self
                .life_jobs
                .get(&role.row.id)
                .expect("loaded life state")
                .state
                .clone();
            next_life.reconcile_day(
                data,
                crate::now_secs() as i64,
                self.config.utc_offset_seconds,
            );
            if let Some(vigor) = next_life.restrict.restrict_count.get_mut(&VIGOR_ID) {
                vigor.limit_count = crate::life_titles::vigor_limit(data, &next_job);
            }
            let bytes = next_job.encode_to_vec();
            let expected = self.life_forge[&role.row.id].persisted.clone();
            let life_bytes = next_life_bytes(&next_life);
            let life_update =
                self.life_jobs
                    .get(&role.row.id)
                    .map(|runtime| ro3_db::LifeStateUpdate {
                        expected: runtime.persisted.clone(),
                        restrict: life_bytes.0.clone(),
                        runtime: life_bytes.1.clone(),
                    });
            if let Err(error) = self
                .roles
                .save_life_job_action(
                    role.row.id,
                    next_items.clone(),
                    next_currency.clone(),
                    None,
                    life_update,
                    ro3_db::LifeJobUpdate {
                        expected,
                        next: bytes.clone(),
                    },
                )
                .await
            {
                warn!(role = role.row.id, %error, "life switch save failed");
                result = crate::ERROR_UNKNOWN;
            } else {
                let runtime = self.life_forge.get_mut(&role.row.id).expect("loaded");
                runtime.job = next_job;
                runtime.persisted = Some(bytes);
                runtime.forge = None;
                let life_runtime = self.life_jobs.get_mut(&role.row.id).expect("loaded");
                life_runtime.state = next_life;
                life_runtime.persisted = Some(life_bytes);
                if let Some(live) = self
                    .sessions
                    .get_mut(&session_id)
                    .and_then(|session| session.role.as_mut())
                {
                    live.items = next_items;
                    live.currency = next_currency;
                }
                self.send_life_job_sync(session_id);
                self.send_life_sync(session_id);
                self.send_items_sync(session_id).await;
                self.send_life_health(session_id, None, 0);
            }
        }
        self.send_game(
            session_id,
            SWITCH,
            &SwitchLifeJobResp {
                result,
                new_lifejob_id: req.new_lifejob_id,
            },
        );
        Ok(())
    }

    async fn study_recipe(&mut self, session_id: u64, req: StudyRecipeReq) -> Result<(), String> {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.clone())
        else {
            return Ok(());
        };
        let data = self.world_data.data();
        let row = data.row("LifeFormulaConfig", req.formula_id);
        let mut result = 0;
        let mut next_job = self
            .life_forge
            .get(&role.row.id)
            .expect("loaded")
            .job
            .clone();
        let mut next_items = role.items.clone();
        let mut next_currency = role.currency.clone();
        if let Some(runtime) = self.life_forge.get(&role.row.id) {
            result = definition_error(
                data,
                &role,
                &runtime.job,
                row,
                "_iUnlockCondition",
                self.config.server_open_time_secs,
            );
        }
        if result == 0 {
            let row = row.expect("validated");
            let job_id = int(row, "_iJobId");
            if next_job
                .life_job_info_map
                .get(&job_id)
                .and_then(|info| info.build_info.as_ref())
                .is_some_and(|build| build.recipe_list.contains_key(&req.formula_id))
            {
                result = ERROR_LIFE_ALREADY_LEARNED;
            } else {
                next_job
                    .life_job_info_map
                    .get_mut(&job_id)
                    .and_then(|info| info.build_info.as_mut())
                    .expect("validated job")
                    .recipe_list
                    .insert(req.formula_id, true);
                match costs(row, "_kUnlockCost", 1)
                    .and_then(|cost| pay_exchange_costs(data, &next_items, &next_currency, &cost))
                {
                    Ok((items, currency)) => {
                        next_items = items;
                        next_currency = currency;
                    }
                    Err(error) => result = error,
                }
            }
        }
        if result == 0 {
            let bytes = next_job.encode_to_vec();
            let expected = self.life_forge[&role.row.id].persisted.clone();
            if let Err(error) = self
                .roles
                .save_life_job_action(
                    role.row.id,
                    next_items.clone(),
                    next_currency.clone(),
                    None,
                    None,
                    ro3_db::LifeJobUpdate {
                        expected,
                        next: bytes.clone(),
                    },
                )
                .await
            {
                warn!(role = role.row.id, %error, "recipe study save failed");
                result = crate::ERROR_UNKNOWN;
            } else {
                let runtime = self.life_forge.get_mut(&role.row.id).expect("loaded");
                runtime.job = next_job;
                runtime.persisted = Some(bytes);
                if let Some(live) = self
                    .sessions
                    .get_mut(&session_id)
                    .and_then(|session| session.role.as_mut())
                {
                    live.items = next_items;
                    live.currency = next_currency;
                }
                self.send_life_job_sync(session_id);
                self.send_items_sync(session_id).await;
            }
        }
        self.send_game(
            session_id,
            STUDY_RECIPE,
            &StudyRecipeResp {
                result,
                formula_id: req.formula_id,
            },
        );
        Ok(())
    }

    async fn study_collection(
        &mut self,
        session_id: u64,
        req: StudyCollectionReq,
    ) -> Result<(), String> {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.clone())
        else {
            return Ok(());
        };
        let data = self.world_data.data();
        let row = data.row("LifeCollectionConfig", req.collection_id);
        let mut next = self.life_forge[&role.row.id].job.clone();
        let mut result = definition_error(
            data,
            &role,
            &next,
            row,
            "_iCondition",
            self.config.server_open_time_secs,
        );
        if result == 0 {
            let row = row.expect("validated");
            let job_id = int(row, "_iJobId");
            if next
                .life_job_info_map
                .get(&job_id)
                .and_then(|info| info.gather_info.as_ref())
                .is_some_and(|gather| gather.item_details.contains_key(&req.collection_id))
            {
                result = ERROR_LIFE_COLLECTION_LEARNED;
            } else if let Err(error) = unlock_collection(
                data,
                &role,
                &mut next,
                row,
                self.config.server_open_time_secs,
            ) {
                result = error;
            }
        }
        if result == 0 {
            let bytes = next.encode_to_vec();
            if let Err(error) = self
                .roles
                .save_life_job_action(
                    role.row.id,
                    role.items.clone(),
                    role.currency.clone(),
                    None,
                    None,
                    ro3_db::LifeJobUpdate {
                        expected: self.life_forge[&role.row.id].persisted.clone(),
                        next: bytes.clone(),
                    },
                )
                .await
            {
                warn!(role = role.row.id, %error, "collection study save failed");
                result = crate::ERROR_UNKNOWN;
            } else {
                let runtime = self.life_forge.get_mut(&role.row.id).expect("loaded");
                runtime.job = next;
                runtime.persisted = Some(bytes);
                self.send_life_job_sync(session_id);
            }
        }
        self.send_game(
            session_id,
            STUDY_COLLECTION,
            &StudyCollectionResp { result },
        );
        Ok(())
    }

    async fn study_collection_drop(
        &mut self,
        session_id: u64,
        req: StudyCollectionDropReq,
    ) -> Result<(), String> {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.clone())
        else {
            return Ok(());
        };
        let data = self.world_data.data();
        let collection = data.row("LifeCollectionConfig", req.collection_id);
        let drop = data.row("LifeDropConfig", i64::from(req.drop_id));
        let mut next = self.life_forge[&role.row.id].job.clone();
        let mut result = definition_error(
            data,
            &role,
            &next,
            collection,
            "_iCondition",
            self.config.server_open_time_secs,
        );
        if result == 0 {
            let collection = collection.expect("validated");
            let job_id = int(collection, "_iJobId");
            result = match drop {
                Some(drop)
                    if integer_numbers(collection, "_iDropId")
                        .contains(&i64::from(req.drop_id)) =>
                {
                    if !next
                        .life_job_info_map
                        .get(&job_id)
                        .and_then(|info| info.gather_info.as_ref())
                        .is_some_and(|gather| gather.item_details.contains_key(&req.collection_id))
                    {
                        ERROR_LIFE_COLLECTION_LOCKED
                    } else if next
                        .life_job_un_lock_drop
                        .contains_key(&i64::from(req.drop_id))
                    {
                        ERROR_LIFE_COLLECTION_LEARNED
                    } else if !life_condition(
                        data,
                        &role,
                        &next,
                        int(drop, "_iCondition"),
                        self.config.server_open_time_secs,
                    ) {
                        ERROR_LIFE_REQUIREMENTS
                    } else {
                        0
                    }
                }
                _ => ERROR_LIFE_CONFIG,
            };
        }
        let mut items = role.items.clone();
        let mut currency = role.currency.clone();
        if result == 0 {
            let Some(drop) = drop else {
                return Err("validated drop disappeared".into());
            };
            next.life_job_un_lock_drop.insert(i64::from(req.drop_id), 1);
            match costs(drop, "_kUnlockcost", 1)
                .and_then(|cost| pay_exchange_costs(data, &items, &currency, &cost))
            {
                Ok((next_items, next_currency)) => {
                    items = next_items;
                    currency = next_currency;
                }
                Err(error) => result = error,
            }
        }
        if result == 0 {
            let bytes = next.encode_to_vec();
            if let Err(error) = self
                .roles
                .save_life_job_action(
                    role.row.id,
                    items.clone(),
                    currency.clone(),
                    None,
                    None,
                    ro3_db::LifeJobUpdate {
                        expected: self.life_forge[&role.row.id].persisted.clone(),
                        next: bytes.clone(),
                    },
                )
                .await
            {
                warn!(role = role.row.id, %error, "collection drop study save failed");
                result = crate::ERROR_UNKNOWN;
            } else {
                let runtime = self.life_forge.get_mut(&role.row.id).expect("loaded");
                runtime.job = next;
                runtime.persisted = Some(bytes);
                if let Some(live) = self
                    .sessions
                    .get_mut(&session_id)
                    .and_then(|session| session.role.as_mut())
                {
                    live.items = items;
                    live.currency = currency;
                }
                self.send_life_job_sync(session_id);
                self.send_items_sync(session_id).await;
            }
        }
        self.send_game(
            session_id,
            STUDY_DROP,
            &StudyCollectionDropResp {
                result,
                drop_id: req.drop_id,
            },
        );
        Ok(())
    }

    async fn forge_time(
        &mut self,
        session_id: u64,
        req: GetForgeCostTimeReq,
    ) -> Result<(), String> {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.clone())
        else {
            return Ok(());
        };
        let role_id = role.row.id;
        if let Some(runtime) = self.life_forge.get_mut(&role_id) {
            runtime.forge = None;
        }
        let data = self.world_data.data();
        let runtime = self.life_forge.get(&role_id).expect("loaded");
        let mut result = recipe_error(
            data,
            &role,
            &runtime.job,
            i64::from(req.forge_id),
            self.config.server_open_time_secs,
        );
        let mut duration = 0;
        if result == 0 {
            let row = data
                .row("LifeFormulaConfig", i64::from(req.forge_id))
                .expect("validated");
            let job_id = int(row, "_iJobId");
            let vigor = crate::life_titles::vigor_cost(data, &runtime.job, row, true);
            let usable = self
                .life_jobs
                .get(&role_id)
                .map(|runtime| {
                    let currency = role
                        .currency
                        .iter()
                        .find(|(id, _)| *id == crate::life_jobs::VIGOR_CURRENCY_ID)
                        .map_or(0, |(_, amount)| *amount);
                    runtime.state.projection(data, currency).restrict_count[&VIGOR_ID].count
                })
                .unwrap_or(0);
            if usable < vigor {
                result = ERROR_LIFE_VIGOR;
            } else if let Err(error) = costs(row, "_kcost", 1).and_then(|cost| {
                pay_exchange_costs(data, &role.items, &role.currency, &cost).map(|_| ())
            }) {
                result = error;
            } else {
                duration = crate::life_titles::operation_duration(data, &runtime.job, row, true);
                self.life_forge.get_mut(&role_id).expect("loaded").forge = Some(ForgeAttempt {
                    recipe: i64::from(req.forge_id),
                    started_ms: crate::now_ms() as i64,
                    duration_ms: duration,
                    scene: role.scene,
                    instance_id: role.instance_id,
                    job: job_id,
                });
            }
        }
        self.send_game(
            session_id,
            FORGE_TIME,
            &GetForgeCostTimeResp {
                result,
                cost_time: duration,
            },
        );
        Ok(())
    }

    async fn start_forge(&mut self, session_id: u64, req: StartForgeReq) -> Result<(), String> {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.clone())
        else {
            return Ok(());
        };
        let role_id = role.row.id;
        let data = self.world_data.data();
        let action_now_secs = crate::now_secs() as i64;
        let mut result = if !(1..=1000).contains(&req.item_num) {
            crate::ERROR_PARAMETER
        } else {
            0
        };
        let mut next_job = self.life_forge.get(&role_id).expect("loaded").job.clone();
        let mut next_items = role.items.clone();
        let mut next_currency = role.currency.clone();
        let mut next_life = self
            .life_jobs
            .get(&role_id)
            .expect("loaded life state")
            .state
            .clone();
        let mut task_state = self.task_entry(session_id);
        let mut task_infos = Vec::new();
        let mut groups = BTreeMap::new();
        let mut reply = StartForgeResp::default();
        if result == 0 {
            let pending = self.life_forge.get(&role_id).expect("loaded").forge.clone();
            let now = crate::now_ms() as i64;
            result = match pending {
                Some(pending)
                    if pending.recipe == req.item_unique_id
                        && pending.scene == role.scene
                        && pending.instance_id == role.instance_id
                        && active_level(&next_job, pending.job) >= 0
                        && !role.dead
                        && !role.scene_loading
                        && now <= pending.started_ms.saturating_add(30 * 60 * 1000) =>
                {
                    0
                }
                _ => crate::ERROR_PARAMETER,
            };
            if result == 0 {
                result = recipe_error(
                    data,
                    &role,
                    &next_job,
                    req.item_unique_id,
                    self.config.server_open_time_secs,
                );
            }
        }
        if result == 0 {
            let row = data
                .row("LifeFormulaConfig", req.item_unique_id)
                .expect("validated");
            let job_id = int(row, "_iJobId");
            let batch = i64::from(req.item_num);
            let selected_life = next_job.clone();
            let unit_vigor = crate::life_titles::vigor_cost(data, &selected_life, row, true);
            let vigor = match unit_vigor.checked_mul(batch) {
                Some(value) => value,
                None => {
                    result = ERROR_LIFE_CONFIG;
                    0
                }
            };
            if result == 0 {
                next_life.reconcile_day(data, action_now_secs, self.config.utc_offset_seconds);
                let usable = next_life
                    .projection(
                        data,
                        next_currency
                            .iter()
                            .find(|(id, _)| *id == crate::life_jobs::VIGOR_CURRENCY_ID)
                            .map_or(0, |(_, amount)| *amount),
                    )
                    .restrict_count[&VIGOR_ID]
                    .count;
                if usable < vigor {
                    result = ERROR_LIFE_VIGOR;
                }
                if result == 0 {
                    match costs(row, "_kcost", batch).and_then(|cost| {
                        pay_exchange_costs(data, &role.items, &role.currency, &cost).map(|_| ())
                    }) {
                        Ok(()) => {}
                        Err(error) => result = error,
                    }
                }
                let mut currency_vigor = next_currency
                    .iter()
                    .find(|(id, _)| *id == crate::life_jobs::VIGOR_CURRENCY_ID)
                    .map_or(0, |(_, amount)| *amount);
                let open_day = GameData::server_day(
                    self.config.server_open_time_secs,
                    action_now_secs.max(0) as u64,
                ) as i32;
                let mut actual_costs = Vec::new();
                for _ in 0..req.item_num {
                    let (kind, mut grants) = match weighted_output(data, &role, row, open_day) {
                        Ok(output) => output,
                        Err(error) => {
                            result = error;
                            break;
                        }
                    };
                    let mut operation_costs = match costs(row, "_kcost", 1) {
                        Ok(cost) => cost,
                        Err(error) => {
                            result = error;
                            break;
                        }
                    };
                    if let Err(error) = crate::life_titles::apply_skill_rewards(
                        data,
                        &role,
                        &selected_life,
                        &mut next_job,
                        row,
                        true,
                        &mut grants,
                        &mut operation_costs,
                        &[],
                        0,
                        open_day,
                        usable,
                    ) {
                        result = error;
                        break;
                    }
                    actual_costs.extend(operation_costs);
                    let cost = if crate::life_titles::roll_free_vigor(data, &selected_life, true) {
                        0
                    } else {
                        unit_vigor
                    };
                    if let Err(error) = next_life.spend(cost, &mut currency_vigor) {
                        result = error;
                        break;
                    }
                    if let Some((_, amount)) = next_currency
                        .iter_mut()
                        .find(|(id, _)| *id == crate::life_jobs::VIGOR_CURRENCY_ID)
                    {
                        *amount = currency_vigor;
                    } else if currency_vigor > 0 {
                        next_currency.push((crate::life_jobs::VIGOR_CURRENCY_ID, currency_vigor));
                    }
                    if let Err(error) = crate::life_titles::recover_zero_vigor(
                        data,
                        &selected_life,
                        &mut next_life,
                        currency_vigor,
                    ) {
                        result = error;
                        break;
                    }
                    groups.entry(kind).or_insert_with(Vec::new).extend(grants);
                }
                if result == 0 {
                    match pay_exchange_costs(data, &next_items, &next_currency, &actual_costs) {
                        Ok((items, currency)) => {
                            next_items = items;
                            next_currency = currency;
                        }
                        Err(error) => result = error,
                    }
                }
            }
            if result == 0 {
                let goods = match merged_grants(&groups) {
                    Ok(goods) => goods,
                    Err(error) => {
                        result = error;
                        Vec::new()
                    }
                };
                grant_items(data, &mut next_items, &mut next_currency, &goods);
                if !crate::progression::capacity_ok(data, &next_items) {
                    result = crate::ERROR_BAG_FULL;
                }
                if result == 0 {
                    let exp = crate::life_titles::operation_exp(data, &selected_life, row, true)
                        .saturating_mul(batch);
                    if let Err(error) = add_job_exp(
                        data,
                        &role,
                        &mut next_job,
                        job_id,
                        exp,
                        self.config.server_open_time_secs,
                    ) {
                        result = error;
                    } else {
                        crate::life_titles::normalize_titles(data, &mut next_job);
                        if let Some(vigor) = next_life.restrict.restrict_count.get_mut(&VIGOR_ID) {
                            vigor.limit_count = crate::life_titles::vigor_limit(data, &next_job);
                        }
                        if let Some((book, _)) = task_state.as_mut() {
                            let changed = crate::tasks::evaluate_day_counter_tasks(
                                &self.task_index.defs,
                                book,
                                self.wild_afk
                                    .get(&role_id)
                                    .map(|state| state.consumed_today_seconds),
                                self.wild_afk
                                    .get(&role_id)
                                    .map(|state| state.info.sum_high_multiplier_time),
                                Some(next_life.daily_energy_used(
                                    action_now_secs,
                                    self.config.utc_offset_seconds,
                                )),
                            );
                            if changed.is_empty() {
                                task_state = None;
                            } else {
                                task_infos = changed;
                            }
                        }
                    }
                }
            }
        }
        if result == 0 {
            let bytes = next_job.encode_to_vec();
            let expected = self.life_forge[&role_id].persisted.clone();
            let life_bytes = next_life_bytes(&next_life);
            let life_update = self
                .life_jobs
                .get(&role_id)
                .map(|runtime| ro3_db::LifeStateUpdate {
                    expected: runtime.persisted.clone(),
                    restrict: life_bytes.0.clone(),
                    runtime: life_bytes.1.clone(),
                });
            let task_update = task_state
                .as_ref()
                .map(|(book, raw)| (raw.clone(), book.encode_to_vec()));
            if let Err(error) = self
                .roles
                .save_life_job_action(
                    role_id,
                    next_items.clone(),
                    next_currency.clone(),
                    task_update,
                    life_update,
                    ro3_db::LifeJobUpdate {
                        expected,
                        next: bytes.clone(),
                    },
                )
                .await
            {
                warn!(role = role_id, %error, "forge save failed");
                result = crate::ERROR_UNKNOWN;
            } else {
                let runtime = self.life_forge.get_mut(&role_id).expect("loaded");
                runtime.job = next_job;
                runtime.persisted = Some(bytes);
                runtime.forge = None;
                let life_runtime = self.life_jobs.get_mut(&role_id).expect("loaded");
                life_runtime.state = next_life;
                life_runtime.persisted = Some(life_bytes);
                if let Some(live) = self
                    .sessions
                    .get_mut(&session_id)
                    .and_then(|session| session.role.as_mut())
                {
                    live.items = next_items;
                    live.currency = next_currency;
                    if let Some((book, _)) = task_state {
                        let raw = book.encode_to_vec();
                        live.task_book = Some((book, Some(raw)));
                    }
                }
                reply.forge_num = req.item_num;
                if let Some(role) = self
                    .sessions
                    .get(&session_id)
                    .and_then(|session| session.role.as_ref())
                {
                    reply.output_item_map = output_map(data, &role.items, &groups);
                }
                self.send_items_sync(session_id).await;
                self.send_life_sync(session_id);
                self.send_life_job_sync(session_id);
                self.send_life_health(session_id, None, 0);
                if !task_infos.is_empty() {
                    self.send_task_increment(session_id, task_infos, Vec::new());
                }
                self.request_task_settle(session_id);
            }
        }
        reply.result = result;
        self.send_game(session_id, START_FORGE, &reply);
        Ok(())
    }
}

pub(crate) fn next_life_bytes(state: &crate::life_jobs::LifeState) -> (Vec<u8>, Vec<u8>) {
    (
        state.restrict.encode_to_vec(),
        serde_json::to_vec(&state.runtime).expect("life runtime serializes"),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LifeItemEffect {
    Vigor(i64),
    Food(i64),
}

/// The two upstream life-item shapes: `[315, 1004, baseAmount]` and
/// `[607, itemEntry]`. Exactly one effect array is required.
pub(crate) fn life_item_effect(row: &serde_json::Value) -> Option<LifeItemEffect> {
    let effects = row.get("_iUseEffect")?.as_array()?;
    if effects.len() != 1 {
        return None;
    }
    let effect = effects[0].as_array()?;
    match int_value(effect.first()?)? {
        315 if effect.get(1).and_then(int_value) == Some(i64::from(VIGOR_ID)) => Some(
            LifeItemEffect::Vigor(effect.get(2).and_then(int_value).unwrap_or(0)),
        ),
        607 => Some(LifeItemEffect::Food(
            effect.get(1).and_then(int_value).unwrap_or(0),
        )),
        _ => None,
    }
}

pub(crate) fn is_life_item(row: &serde_json::Value) -> bool {
    life_item_effect(row).is_some()
}

/// Stages one vigor-item use without mutating live state. The caller commits the
/// returned restriction/runtime blob with item consumption and use counters.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_vigor_potion(
    data: &GameData,
    role: &crate::RoleInWorld,
    job: &DbLifeJobInfo,
    life: &crate::life_jobs::LifeState,
    row: &serde_json::Value,
    base: i64,
    count: i64,
    now_secs: i64,
    utc_offset: i64,
    server_start_secs: u64,
) -> Result<crate::life_jobs::LifeState, i32> {
    if !current(data, row) || i64::from(role.row.level) < int(row, "_iLevelNeed") {
        return Err(ERROR_LIFE_REQUIREMENTS);
    }
    if !function_condition(
        &FunctionContext {
            data,
            role: &role.row,
            items: &role.items,
            currency: &role.currency,
            task_book: role.task_book.as_ref().map(|(book, _)| book),
            server_start_secs,
            now_secs: now_secs.try_into().unwrap_or(0),
        },
        int(row, "_iUseLimit"),
        0,
    ) {
        return Err(ERROR_LIFE_REQUIREMENTS);
    }
    let mut next = life.clone();
    next.reconcile_day(data, now_secs, utc_offset);
    let amount = crate::life_titles::potion_amount(data, job, base)?
        .checked_mul(count)
        .ok_or(ERROR_LIFE_VIGOR_OVERFLOW)?;
    if amount <= 0 {
        return Err(ERROR_LIFE_CONFIG);
    }
    let currency = role
        .currency
        .iter()
        .find(|(entry, _)| *entry == crate::life_jobs::VIGOR_CURRENCY_ID)
        .map_or(0, |(_, amount)| *amount);
    let visible = next.projection(data, currency);
    let vigor = visible
        .restrict_count
        .get(&VIGOR_ID)
        .ok_or(ERROR_LIFE_CONFIG)?;
    if amount > vigor.limit_count.saturating_sub(vigor.count) {
        return Err(ERROR_LIFE_VIGOR_OVERFLOW);
    }
    let held = next
        .restrict
        .restrict_count
        .get_mut(&VIGOR_ID)
        .ok_or(ERROR_LIFE_CONFIG)?;
    held.count = held
        .count
        .checked_add(amount)
        .ok_or(ERROR_LIFE_VIGOR_OVERFLOW)?;
    Ok(next)
}

/// Stages one life magic-food use and its reconciled daily state.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_life_food(
    data: &GameData,
    role: &crate::RoleInWorld,
    job: &DbLifeJobInfo,
    life: &crate::life_jobs::LifeState,
    row: &serde_json::Value,
    item_entry: i64,
    effect_entry: i64,
    count: i64,
    now_secs: i64,
    utc_offset: i64,
    server_start_secs: u64,
) -> Result<(DbLifeJobInfo, crate::life_jobs::LifeState), i32> {
    if !current(data, row) || i64::from(role.row.level) < int(row, "_iLevelNeed") {
        return Err(ERROR_LIFE_REQUIREMENTS);
    }
    if !function_condition(
        &FunctionContext {
            data,
            role: &role.row,
            items: &role.items,
            currency: &role.currency,
            task_book: role.task_book.as_ref().map(|(book, _)| book),
            server_start_secs,
            now_secs: now_secs.try_into().unwrap_or(0),
        },
        int(row, "_iUseLimit"),
        0,
    ) {
        return Err(ERROR_LIFE_REQUIREMENTS);
    }
    let mut next_life = life.clone();
    next_life.reconcile_day(data, now_secs, utc_offset);
    let config = data
        .row("LifeMagicFoodAttrConfig", item_entry)
        .filter(|config| current(data, config))
        .ok_or(ERROR_LIFE_CONFIG)?;
    if effect_entry != item_entry {
        return Err(ERROR_LIFE_CONFIG);
    }
    let limit = int(config, "_kLimit");
    let used = job.magic_food_times.get(&item_entry).copied().unwrap_or(0);
    if used < 0 || limit < 0 {
        return Err(ERROR_LIFE_CONFIG);
    }
    if count > limit.saturating_sub(used) {
        return Err(ERROR_LIFE_FOOD_ATTEMPTS);
    }
    let mut next_job = job.clone();
    let counter = next_job.magic_food_times.entry(item_entry).or_default();
    *counter = counter.checked_add(count).ok_or(ERROR_LIFE_CONFIG)?;
    Ok((next_job, next_life))
}

/// Permanent season attributes earned by life magic food. Counts clamp to the
/// authored per-item limit, and a stale playbook contributes nothing.
pub(crate) fn food_attributes(
    data: &GameData,
    job: &DbLifeJobInfo,
    food_book: i64,
) -> Vec<(i64, f64)> {
    if food_book != LIFE_PLAY_BOOK {
        return Vec::new();
    }
    let mut result = Vec::new();
    for (entry, count) in &job.magic_food_times {
        let Some(row) = data.row("LifeMagicFoodAttrConfig", *entry) else {
            continue;
        };
        if !current(data, row) {
            continue;
        }
        let limit = int(row, "_kLimit");
        if limit < 0 {
            continue;
        }
        let count = (*count).clamp(0, limit) as f64;
        for (id, value) in ro3_data::pairs(row, "_kAttrs") {
            result.push((id, value * count));
        }
    }
    result
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::Arc;
    use tokio::sync::mpsc;

    pub(crate) async fn fixture() -> (
        crate::LoopState,
        mpsc::Receiver<ro3_net::Outbound>,
        crate::tests::TestRoot,
    ) {
        let (mut state, rx, cleanup) = crate::tests::dungeon_progress_state().await;
        let root = cleanup.0.clone();
        for (name, value) in [
            (
                "PublicParamConfig.json",
                serde_json::json!({"VitalityInitCount":500,"VitalityExtraLimit":5000}),
            ),
            (
                "RestrictConfig.json",
                serde_json::json!({"1004":{"_iID":1004,"_iMaxRestrictNum":7000},"1005":{"_iID":1005,"_iMaxRestrictNum":5}}),
            ),
            (
                "LifeJobConfig.json",
                serde_json::json!({"2":{"_iID":2,"_iType":2,"_iCondition":0,"_iChangeConsume":[]}}),
            ),
            (
                "LifeFormulaConfig.json",
                serde_json::json!({"20001":{"_iFormulaId":20001,"_iJobId":2,"_iUnlockCondition":0,"_iVitalitycost":20,"_iTime":1000,"_iEXPgained":10,"_kcost":[[501,1]],"_kUnlockCost":[],"_iSuccessOutput":[[1,10000,112001]],"_kMultiverseArray":[0]}}),
            ),
            (
                "LifeCollectionConfig.json",
                serde_json::json!({"100100":{"_iCollectionId":100100,"_iJobId":2,"_iCondition":0,"_iVitalitycost":7,"_iDropId":[],"_kMultiverseArray":[0]}}),
            ),
            (
                "LifeJobLevelConfig.json",
                serde_json::json!({"2":{"_iJobId":2,"_iLevel":2,"_iNextNeedExp":15,"_iCondition":0,"_kMultiverseArray":[0]}}),
            ),
            (
                "ItemConfig.json",
                serde_json::json!({"501":{"_iID":501,"_iType":2,"_iTrade":0,"_iStackLimit":99},"502":{"_iID":502,"_iType":2,"_iTrade":0,"_iStackLimit":99}}),
            ),
            (
                "BackpackConfig.json",
                serde_json::json!({"1":{"_iID":1,"_iTabCapacity":10}}),
            ),
            (
                "MultiverseGroupConfig.json",
                serde_json::json!({"112001":{"_iID":112001,"_iType":0,"_iValue_default":100112001}}),
            ),
            (
                "AwardConfig.json",
                serde_json::json!({"100112001":[{"_kAward":[[502,1,0]],"_kEXP":{},"_kCondition":{}}]}),
            ),
            (
                "TaskConfig.json",
                serde_json::json!({"500070":{"_iTaskID":500070,"_iTaskType":5,"_kProgressTarget":[[106906,1004,100]]}}),
            ),
            ("LC_ConditionList.json", serde_json::json!({})),
        ] {
            std::fs::write(
                root.join("data/config").join(name),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        let data = ro3_data::GameData::load(root.join("data"));
        state.task_index = ro3_data::tasks::TaskIndex::new(&data);
        state.world_data = Arc::new(crate::WorldData::new(Arc::new(data)));
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        state.load_life_job_for_role(role_id).await.unwrap();
        state.load_life_state_for_role(role_id).await.unwrap();
        {
            let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
            role.scene_loading = false;
            role.items = vec![ro3_db::ItemRow {
                guid: 1,
                entry: 501,
                stack: 2,
                pack: 1,
                sort: 1,
                expire_tm: 0,
                is_locked: false,
                bind_type: 0,
                bind_expire: 0,
                grid: 0,
                attrs: Default::default(),
                enchantments: Default::default(),
            }];
            role.currency = vec![(407, 5)];
            role.task_book = Some((
                ro3_proto::romsg::DbTaskInfo {
                    infos: [(
                        500070,
                        ro3_proto::romsg::TaskInfo {
                            task_id: 500070,
                            status: 2,
                            complete_num: vec![0],
                            ..Default::default()
                        },
                    )]
                    .into(),
                    ..Default::default()
                },
                None,
            ));
        }
        (state, rx, cleanup)
    }

    fn outputs(rx: &mut mpsc::Receiver<ro3_net::Outbound>) -> Vec<(u32, Vec<u8>)> {
        crate::tests::chat_outputs(rx)
    }

    #[tokio::test]
    async fn forge_quote_is_non_mutating_and_batch_spends_currency_first_atomically() {
        let (mut state, mut rx, _cleanup) = fixture().await;
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        state
            .handle_life_forge_message(
                1,
                FORGE_TIME,
                &GetForgeCostTimeReq { forge_id: 20001 }.encode_to_vec(),
            )
            .await
            .unwrap();
        assert!(outputs(&mut rx).iter().any(|(id, body)| {
            *id == FORGE_TIME
                && GetForgeCostTimeResp::decode(body.as_slice())
                    .is_ok_and(|reply| reply.result == ERROR_LIFE_WRONG_JOB)
        }));
        state
            .handle_life_forge_message(
                1,
                SWITCH,
                &SwitchLifeJobReq {
                    new_lifejob_id: 2,
                    op_job_type: 1,
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        assert!(outputs(&mut rx).iter().any(|(id, body)| {
            *id == SWITCH
                && SwitchLifeJobResp::decode(body.as_slice()).is_ok_and(|reply| reply.result == 0)
        }));
        state
            .handle_life_forge_message(
                1,
                STUDY_RECIPE,
                &StudyRecipeReq { formula_id: 20001 }.encode_to_vec(),
            )
            .await
            .unwrap();
        assert!(outputs(&mut rx).iter().any(|(id, body)| {
            *id == STUDY_RECIPE
                && StudyRecipeResp::decode(body.as_slice()).is_ok_and(|reply| reply.result == 0)
        }));
        let before = (
            state.life_forge[&role_id].bytes(),
            state.life_jobs[&role_id].bytes(),
            state.sessions[&1].role.as_ref().unwrap().items.clone(),
            state.sessions[&1].role.as_ref().unwrap().currency.clone(),
        );
        state
            .handle_life_forge_message(
                1,
                FORGE_TIME,
                &GetForgeCostTimeReq { forge_id: 20001 }.encode_to_vec(),
            )
            .await
            .unwrap();
        assert!(outputs(&mut rx).iter().any(|(id, body)| {
            *id == FORGE_TIME
                && GetForgeCostTimeResp::decode(body.as_slice())
                    .is_ok_and(|reply| reply.result == 0 && reply.cost_time == 1000)
        }));
        assert_eq!(state.life_forge[&role_id].bytes(), before.0);
        assert_eq!(state.life_jobs[&role_id].bytes(), before.1);
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().items, before.2);
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().currency, before.3);

        state
            .handle_life_forge_message(
                1,
                START_FORGE,
                &StartForgeReq {
                    item_unique_id: 20001,
                    item_num: 2,
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        let frames = outputs(&mut rx);
        assert!(frames.iter().any(|(id, body)| {
            *id == START_FORGE
                && StartForgeResp::decode(body.as_slice()).is_ok_and(|reply| {
                    reply.result == 0
                        && reply.forge_num == 2
                        && reply.output_item_map.get(&1).is_some_and(|output| {
                            output.items.len() == 1
                                && output.items[0].item_entry == 502
                                && output.items[0].stack == 2
                        })
                })
        }));
        let role = state.sessions[&1].role.as_ref().unwrap();
        assert_eq!(role.currency, vec![(407, 0)]);
        assert!(role.items.iter().all(|item| item.entry != 501));
        assert_eq!(
            role.items
                .iter()
                .find(|item| item.entry == 502)
                .unwrap()
                .stack,
            2
        );
        assert_eq!(
            state.life_jobs[&role_id].state.restrict.restrict_count[&VIGOR_ID].count,
            465
        );
        assert_eq!(state.life_jobs[&role_id].state.runtime.energy_spent, 40);
        let job = &state.life_forge[&role_id].job.life_job_info_map[&2];
        assert_eq!(job.job_level, 2);
        assert_eq!(job.job_exp, 5);
        assert_eq!(job.title_info.as_ref().unwrap().job_level, 1);
        assert_eq!(
            role.task_book.as_ref().unwrap().0.infos[&500070].complete_num,
            vec![40]
        );
        assert!(state.life_forge[&role_id].forge.is_none());
        assert_eq!(
            state.roles.load_life_job(role_id).await.unwrap(),
            Some(state.life_forge[&role_id].bytes())
        );

        state
            .handle_life_forge_message(
                1,
                START_FORGE,
                &StartForgeReq {
                    item_unique_id: 20001,
                    item_num: 1,
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        assert!(outputs(&mut rx).iter().any(|(id, body)| {
            *id == START_FORGE
                && StartForgeResp::decode(body.as_slice())
                    .is_ok_and(|reply| reply.result == crate::ERROR_PARAMETER)
        }));
        assert_eq!(state.life_jobs[&role_id].state.runtime.energy_spent, 40);
    }

    #[tokio::test]
    async fn health_queries_return_both_maps_and_asset_replay_emits_5010() {
        let (mut state, mut rx, _cleanup) = fixture().await;
        state
            .handle_life_forge_message(
                1,
                HEALTH_ONE,
                &GetHealthCostReq {
                    id: 20001,
                    r#type: 0,
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        assert!(outputs(&mut rx).iter().any(|(id, body)| {
            *id == HEALTH_NOTIFY
                && GetHealthCostNtf::decode(body.as_slice()).is_ok_and(|reply| {
                    reply.result == 0
                        && reply.forge_health_cost.get(&20001) == Some(&20)
                        && reply.collect_health_cost.get(&100100) == Some(&7)
                })
        }));
        state
            .player_assets(
                1,
                &ro3_proto::romsg::PlayerAssetReq {
                    asset_type: vec![59],
                    asset_versions: Default::default(),
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        let frames = outputs(&mut rx);
        assert!(frames.iter().any(|(id, body)| {
            *id == crate::msg_id::PLAYER_ASSET
                && ro3_proto::romsg::PlayerAssetResp::decode(body.as_slice())
                    .is_ok_and(|reply| reply.asset_type == vec![59])
        }));
        assert!(frames.iter().any(|(id, body)| {
            *id == SYNC
                && DbLifeJobInfoIncrement::decode(body.as_slice()).is_ok_and(|reply| {
                    reply.sync_all_mark && reply.life_job_info_map.contains_key(&2)
                })
        }));
    }

    #[tokio::test]
    async fn batch_forge_refuses_cost_above_the_usable_vigor_cap() {
        let (mut state, mut rx, _cleanup) = fixture().await;
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        {
            let job = state.life_forge.get_mut(&role_id).unwrap();
            job.job.active_lifejob.insert(1, 2);
            let info = job.job.life_job_info_map.get_mut(&2).unwrap();
            info.job_level = 1;
            info.build_info
                .as_mut()
                .unwrap()
                .recipe_list
                .insert(20001, true);
        }
        state.persist_life_job(role_id).await.unwrap();
        state
            .life_jobs
            .get_mut(&role_id)
            .unwrap()
            .state
            .restrict
            .restrict_count
            .get_mut(&VIGOR_ID)
            .unwrap()
            .count = 0;
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .currency = vec![(407, 10_000)];
        state
            .handle_life_forge_message(
                1,
                FORGE_TIME,
                &GetForgeCostTimeReq { forge_id: 20001 }.encode_to_vec(),
            )
            .await
            .unwrap();
        assert!(outputs(&mut rx).iter().any(|(id, body)| {
            *id == FORGE_TIME
                && GetForgeCostTimeResp::decode(body.as_slice())
                    .is_ok_and(|reply| reply.result == 0)
        }));
        let before = (
            state.life_jobs[&role_id].bytes(),
            state.sessions[&1].role.as_ref().unwrap().currency.clone(),
            state.sessions[&1].role.as_ref().unwrap().items.clone(),
        );
        state
            .handle_life_forge_message(
                1,
                START_FORGE,
                &StartForgeReq {
                    item_unique_id: 20001,
                    item_num: 1000,
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        assert!(outputs(&mut rx).iter().any(|(id, body)| {
            *id == START_FORGE
                && StartForgeResp::decode(body.as_slice())
                    .is_ok_and(|reply| reply.result == ERROR_LIFE_VIGOR)
        }));
        assert_eq!(state.life_jobs[&role_id].bytes(), before.0);
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().currency, before.1);
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().items, before.2);
        assert!(state.life_forge[&role_id].forge.is_some());
    }

    #[tokio::test]
    async fn failed_forge_commit_leaves_live_and_durable_state_unchanged() {
        let (mut state, mut rx, _cleanup) = fixture().await;
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        state
            .life_forge
            .get_mut(&role_id)
            .unwrap()
            .job
            .active_lifejob
            .insert(1, 2);
        state
            .life_forge
            .get_mut(&role_id)
            .unwrap()
            .job
            .life_job_info_map
            .get_mut(&2)
            .unwrap()
            .job_level = 1;
        state
            .life_forge
            .get_mut(&role_id)
            .unwrap()
            .job
            .life_job_info_map
            .get_mut(&2)
            .unwrap()
            .build_info
            .as_mut()
            .unwrap()
            .recipe_list
            .insert(20001, true);
        state.persist_life_job(role_id).await.unwrap();
        state
            .handle_life_forge_message(
                1,
                FORGE_TIME,
                &GetForgeCostTimeReq { forge_id: 20001 }.encode_to_vec(),
            )
            .await
            .unwrap();
        let _ = outputs(&mut rx);
        let persisted = state.life_forge[&role_id].persisted.clone();
        let job = state.life_forge[&role_id].bytes();
        let life = state.life_jobs[&role_id].bytes();
        let items = state.sessions[&1].role.as_ref().unwrap().items.clone();
        let currency = state.sessions[&1].role.as_ref().unwrap().currency.clone();
        state.life_forge.get_mut(&role_id).unwrap().persisted = Some(b"stale".to_vec());
        state
            .handle_life_forge_message(
                1,
                START_FORGE,
                &StartForgeReq {
                    item_unique_id: 20001,
                    item_num: 1,
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        let frames = outputs(&mut rx);
        assert!(frames.iter().any(|(id, body)| {
            *id == START_FORGE
                && StartForgeResp::decode(body.as_slice())
                    .is_ok_and(|reply| reply.result == crate::ERROR_UNKNOWN)
        }));
        assert_eq!(state.life_forge[&role_id].bytes(), job);
        assert_eq!(state.life_jobs[&role_id].bytes(), life);
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().items, items);
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().currency, currency);
        assert_eq!(state.roles.load_life_job(role_id).await.unwrap(), persisted);
        assert!(state.life_forge[&role_id].forge.is_some());
    }
    #[tokio::test]
    async fn collection_and_drop_learning_validate_cost_duplicates_and_cas() {
        let (mut state, mut rx, cleanup) = fixture().await;
        let root = cleanup.0.clone();
        std::fs::write(
            root.join("data/config/LifeCollectionConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "100100":{"_iCollectionId":100100,"_iJobId":2,"_iCondition":0,"_iVitalitycost":7,"_iDropId":[300],"_kMultiverseArray":[0]}
            })).unwrap(),
        ).unwrap();
        std::fs::write(
            root.join("data/config/LifeDropConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "300":{"_iID":300,"_iCondition":0,"_iMultiGroupIDId":112001,"_iDropRate":10000,"_iIsMain":1,"_iItemId":[502],"_kUnlockcost":[[501,1]]}
            })).unwrap(),
        ).unwrap();
        let data = ro3_data::GameData::load(root.join("data"));
        state.task_index = ro3_data::tasks::TaskIndex::new(&data);
        state.world_data = Arc::new(crate::WorldData::new(Arc::new(data)));
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        {
            let job = &mut state.life_forge.get_mut(&role_id).unwrap().job;
            job.active_lifejob.insert(1, 2);
            let info = job.life_job_info_map.entry(2).or_default();
            info.job_level = 1;
            info.gather_info
                .get_or_insert_with(Default::default)
                .item_details
                .remove(&100100);
        }
        state.persist_life_job(role_id).await.unwrap();

        state
            .handle_life_forge_message(
                1,
                CHECK_COLLECT,
                &GetHealthCostAllReq::default().encode_to_vec(),
            )
            .await
            .unwrap();
        assert!(outputs(&mut rx)
            .iter()
            .any(|(id, body)| *id == CHECK_COLLECT
                && CheckCanCollectNtf::decode(body.as_slice())
                    .is_ok_and(|reply| reply.result == crate::ERROR_PARAMETER)));

        state
            .handle_life_forge_message(
                1,
                STUDY_COLLECTION,
                &StudyCollectionReq {
                    collection_id: 100100,
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        assert!(outputs(&mut rx)
            .iter()
            .any(|(id, body)| *id == STUDY_COLLECTION
                && StudyCollectionResp::decode(body.as_slice())
                    .is_ok_and(|reply| reply.result == 0)));
        assert!(state.life_forge[&role_id].job.life_job_info_map[&2]
            .gather_info
            .as_ref()
            .unwrap()
            .item_details
            .contains_key(&100100));
        assert!(!state.life_forge[&role_id]
            .job
            .life_job_un_lock_drop
            .contains_key(&300));

        state
            .handle_life_forge_message(
                1,
                STUDY_COLLECTION,
                &StudyCollectionReq {
                    collection_id: 100100,
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        assert!(outputs(&mut rx)
            .iter()
            .any(|(id, body)| *id == STUDY_COLLECTION
                && StudyCollectionResp::decode(body.as_slice())
                    .is_ok_and(|reply| reply.result == ERROR_LIFE_COLLECTION_LEARNED)));

        let persisted = state.life_forge[&role_id].persisted.clone();
        let before_items = state.sessions[&1].role.as_ref().unwrap().items.clone();
        state.life_forge.get_mut(&role_id).unwrap().persisted = Some(b"stale".into());
        state
            .handle_life_forge_message(
                1,
                STUDY_DROP,
                &StudyCollectionDropReq {
                    collection_id: 100100,
                    drop_id: 300,
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        assert!(outputs(&mut rx).iter().any(|(id, body)| *id == STUDY_DROP
            && StudyCollectionDropResp::decode(body.as_slice())
                .is_ok_and(|reply| reply.result == crate::ERROR_UNKNOWN)));
        assert_eq!(
            state.sessions[&1].role.as_ref().unwrap().items,
            before_items
        );
        assert!(!state.life_forge[&role_id]
            .job
            .life_job_un_lock_drop
            .contains_key(&300));
        state.life_forge.get_mut(&role_id).unwrap().persisted = persisted;

        state
            .handle_life_forge_message(
                1,
                STUDY_DROP,
                &StudyCollectionDropReq {
                    collection_id: 100100,
                    drop_id: 300,
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        assert!(outputs(&mut rx).iter().any(|(id, body)| *id == STUDY_DROP
            && StudyCollectionDropResp::decode(body.as_slice())
                .is_ok_and(|reply| reply.result == 0 && reply.drop_id == 300)));
        assert!(state.life_forge[&role_id]
            .job
            .life_job_un_lock_drop
            .contains_key(&300));
        assert_eq!(
            state.sessions[&1]
                .role
                .as_ref()
                .unwrap()
                .items
                .iter()
                .find(|item| item.entry == 501)
                .unwrap()
                .stack,
            1
        );

        state
            .handle_life_forge_message(
                1,
                STUDY_DROP,
                &StudyCollectionDropReq {
                    collection_id: 100100,
                    drop_id: 300,
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        assert!(outputs(&mut rx).iter().any(|(id, body)| *id == STUDY_DROP
            && StudyCollectionDropResp::decode(body.as_slice())
                .is_ok_and(|reply| reply.result == ERROR_LIFE_COLLECTION_LEARNED)));
        state
            .handle_life_forge_message(
                1,
                STUDY_DROP,
                &StudyCollectionDropReq {
                    collection_id: 100100,
                    drop_id: 301,
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        assert!(outputs(&mut rx).iter().any(|(id, body)| *id == STUDY_DROP
            && StudyCollectionDropResp::decode(body.as_slice())
                .is_ok_and(|reply| reply.result == ERROR_LIFE_CONFIG)));
    }

    #[tokio::test]
    async fn vigor_potion_applies_type45_and_life_cas_rolls_back_item_use() {
        let (mut state, mut rx, cleanup) = fixture().await;
        let root = cleanup.0.clone();
        for (name, value) in [
            (
                "ItemConfig.json",
                serde_json::json!({
                    "501":{"_iID":501,"_iType":2,"_iTrade":0,"_iStackLimit":99},
                    "502":{"_iID":502,"_iType":2,"_iTrade":0,"_iStackLimit":99},
                    "1291002":{"_iID":1291002,"_iType":2,"_iTrade":0,"_iStackLimit":99,"_iIsUse":1,"_iUseEffect":[["315","1004","1000"]]}
                }),
            ),
            (
                "LifeSkillConfig.json",
                serde_json::json!({
                    "3090":{"_iID":3090,"_iFuctionType":45,"_iGroup":3090,"_iLevel":1,"_iProbability":10000,"_kFuctionDatas":[5000],"_kFuctionExtraData":{},"_kSkillTags":{}}
                }),
            ),
            (
                "LifeSkillSlots.json",
                serde_json::json!([
                    {"_iID":1,"_iJobId":2,"_iSort":1,"_kSkillpool":[[3090,1000]],"_kRefreshcost":[]}
                ]),
            ),
        ] {
            std::fs::write(
                root.join("data/config").join(name),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        let data = ro3_data::GameData::load(root.join("data"));
        state.world_data = Arc::new(crate::WorldData::new(Arc::new(data)));
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        {
            let job = &mut state.life_forge.get_mut(&role_id).unwrap().job;
            job.active_lifejob.insert(1, 2);
            let info = job.life_job_info_map.entry(2).or_default();
            info.title_info = Some(LifeJobTitleInfo {
                job_level: 1,
                job_title_detail: [(
                    1,
                    ro3_proto::romsg::LifeJobTitleSkillInfo {
                        original_skill: 3090,
                        selected_skill: 3090,
                        optional_skills: HashMap::from([(3090, 3090)]),
                        ..Default::default()
                    },
                )]
                .into(),
                ..Default::default()
            });
        }
        {
            let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
            role.items.push(ItemRow {
                guid: 99,
                entry: 1291002,
                stack: 3,
                pack: 1,
                sort: 2,
                expire_tm: 0,
                is_locked: false,
                bind_type: 0,
                bind_expire: 0,
                grid: 0,
                attrs: Default::default(),
                enchantments: Default::default(),
            });
            role.currency = vec![(crate::life_jobs::VIGOR_CURRENCY_ID, 5)];
            state
                .life_jobs
                .get_mut(&role_id)
                .unwrap()
                .state
                .restrict
                .restrict_count
                .get_mut(&VIGOR_ID)
                .unwrap()
                .count = 100;
        }
        let request = crate::ItemUseReq {
            item_guid: 99,
            item_count: 2,
            ..Default::default()
        };
        state.use_item(1, &request.encode_to_vec()).await.unwrap();
        assert!(outputs(&mut rx)
            .iter()
            .any(|(id, body)| *id == crate::msg_id::USE_ITEM
                && crate::ItemUseResp::decode(body.as_slice())
                    .is_ok_and(|reply| reply.result == 0)));
        let role = state.sessions[&1].role.as_ref().unwrap();
        assert_eq!(
            role.items
                .iter()
                .find(|item| item.guid == 99)
                .unwrap()
                .stack,
            1
        );
        assert_eq!(
            role.currency,
            vec![(crate::life_jobs::VIGOR_CURRENCY_ID, 5)]
        );
        assert_eq!(
            state.life_jobs[&role_id].state.restrict.restrict_count[&VIGOR_ID].count,
            2_200
        );
        assert_eq!(
            state.roles.load_life_state(role_id).await.unwrap(),
            Some(state.life_jobs[&role_id].bytes())
        );

        state
            .life_jobs
            .get_mut(&role_id)
            .unwrap()
            .state
            .restrict
            .restrict_count
            .get_mut(&VIGOR_ID)
            .unwrap()
            .count = 6_900;
        let request = crate::ItemUseReq {
            item_guid: 99,
            item_count: 1,
            ..Default::default()
        };
        state.use_item(1, &request.encode_to_vec()).await.unwrap();
        assert!(outputs(&mut rx)
            .iter()
            .any(|(id, body)| *id == crate::msg_id::USE_ITEM
                && crate::ItemUseResp::decode(body.as_slice())
                    .is_ok_and(|reply| reply.result == ERROR_LIFE_VIGOR_OVERFLOW)));
        assert_eq!(
            state.sessions[&1]
                .role
                .as_ref()
                .unwrap()
                .items
                .iter()
                .find(|item| item.guid == 99)
                .unwrap()
                .stack,
            1
        );
        state
            .life_jobs
            .get_mut(&role_id)
            .unwrap()
            .state
            .restrict
            .restrict_count
            .get_mut(&VIGOR_ID)
            .unwrap()
            .count = 2_200;

        state.life_jobs.get_mut(&role_id).unwrap().persisted = Some((vec![1], vec![2]));
        let request = crate::ItemUseReq {
            item_guid: 99,
            item_count: 1,
            ..Default::default()
        };
        state.use_item(1, &request.encode_to_vec()).await.unwrap();
        assert!(outputs(&mut rx)
            .iter()
            .any(|(id, body)| *id == crate::msg_id::USE_ITEM
                && crate::ItemUseResp::decode(body.as_slice())
                    .is_ok_and(|reply| reply.result == crate::ERROR_PARAMETER)));
        let role = state.sessions[&1].role.as_ref().unwrap();
        assert_eq!(
            role.items
                .iter()
                .find(|item| item.guid == 99)
                .unwrap()
                .stack,
            1
        );
        assert_eq!(
            state.life_jobs[&role_id].state.restrict.restrict_count[&VIGOR_ID].count,
            2_200
        );
    }

    #[tokio::test]
    async fn life_food_attributes_clamp_counts_and_follow_the_playbook() {
        let (mut state, _rx, cleanup) = fixture().await;
        let root = cleanup.0.clone();
        std::fs::write(
            root.join("data/config/LifeMagicFoodAttrConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "1001801":{"_iId":1001801,"_kAttrs":[[103,4]],"_kLimit":2,"_kMultiverseArray":[101]},
                "1001802":{"_iId":1001802,"_kAttrs":[[105,9]],"_kLimit":2,"_kMultiverseArray":[102]}
            }))
            .unwrap(),
        )
        .unwrap();
        let data = ro3_data::GameData::load(root.join("data"));
        state.world_data = Arc::new(crate::WorldData::new(Arc::new(data)));
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        let before_attack = state
            .role_sheet(1)
            .unwrap()
            .value(ro3_data::stats::attr::ATK);
        {
            let job = &mut state.life_forge.get_mut(&role_id).unwrap().job;
            job.magic_food_times.insert(1001801, 5);
            job.magic_food_times.insert(1001802, 1);
        }
        let job = &state.life_forge[&role_id].job;
        assert_eq!(
            state
                .role_sheet(1)
                .unwrap()
                .value(ro3_data::stats::attr::ATK),
            before_attack + 8
        );
        assert_eq!(
            food_attributes(state.world_data.data(), job, LIFE_PLAY_BOOK),
            vec![(103, 8.0)]
        );
        assert_eq!(state.life_food_attributes(role_id), vec![(103, 8.0)]);
        assert!(food_attributes(state.world_data.data(), job, 100).is_empty());
        assert!(food_attributes(state.world_data.data(), job, 0).is_empty());
    }

    #[tokio::test]
    async fn life_food_batch_use_commits_counters_and_enforces_the_authored_limit() {
        let (mut state, mut rx, cleanup) = fixture().await;
        let root = cleanup.0.clone();
        for (name, value) in [
            (
                "ItemConfig.json",
                serde_json::json!({
                    "501":{"_iID":501,"_iType":2,"_iTrade":0,"_iStackLimit":99},
                    "502":{"_iID":502,"_iType":2,"_iTrade":0,"_iStackLimit":99},
                    "1001801":{"_iID":1001801,"_iType":2,"_iTrade":0,"_iStackLimit":999,"_iLevelNeed":30,"_iIsUse":1,"_iUseEffect":[["607","1001801"]],"_iCD":3000,"_kMultiverseArray":[101]}
                }),
            ),
            (
                "LifeMagicFoodAttrConfig.json",
                serde_json::json!({
                    "1001801":{"_iId":1001801,"_kAttrs":[[103,4]],"_kLimit":2,"_kMultiverseArray":[101]}
                }),
            ),
        ] {
            std::fs::write(
                root.join("data/config").join(name),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        let data = ro3_data::GameData::load(root.join("data"));
        state.world_data = Arc::new(crate::WorldData::new(Arc::new(data)));
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        {
            let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
            role.row.level = 30;
            role.items.push(ItemRow {
                guid: 99,
                entry: 1001801,
                stack: 3,
                pack: 1,
                sort: 2,
                expire_tm: 0,
                is_locked: false,
                bind_type: 0,
                bind_expire: 0,
                grid: 0,
                attrs: Default::default(),
                enchantments: Default::default(),
            });
        }
        let request = crate::ItemUseReq {
            item_guid: 99,
            item_count: 2,
            ..Default::default()
        };
        state.use_item(1, &request.encode_to_vec()).await.unwrap();
        assert!(outputs(&mut rx)
            .iter()
            .any(|(id, body)| *id == crate::msg_id::USE_ITEM
                && crate::ItemUseResp::decode(body.as_slice())
                    .is_ok_and(|reply| reply.result == 0)));
        assert_eq!(
            state.sessions[&1]
                .role
                .as_ref()
                .unwrap()
                .items
                .iter()
                .find(|item| item.guid == 99)
                .unwrap()
                .stack,
            1
        );
        assert_eq!(state.life_forge[&role_id].job.magic_food_times[&1001801], 2);
        assert_eq!(
            state.roles.load_life_job(role_id).await.unwrap(),
            Some(state.life_forge[&role_id].bytes())
        );
        assert_eq!(
            state.roles.load_life_state(role_id).await.unwrap(),
            Some(state.life_jobs[&role_id].bytes())
        );

        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .item_cds
            .remove(&1001801);
        let request = crate::ItemUseReq {
            item_guid: 99,
            item_count: 1,
            ..Default::default()
        };
        state.use_item(1, &request.encode_to_vec()).await.unwrap();
        assert!(outputs(&mut rx)
            .iter()
            .any(|(id, body)| *id == crate::msg_id::USE_ITEM
                && crate::ItemUseResp::decode(body.as_slice())
                    .is_ok_and(|reply| reply.result == ERROR_LIFE_FOOD_ATTEMPTS)));
        assert_eq!(
            state.sessions[&1]
                .role
                .as_ref()
                .unwrap()
                .items
                .iter()
                .find(|item| item.guid == 99)
                .unwrap()
                .stack,
            1
        );
        assert_eq!(state.life_forge[&role_id].job.magic_food_times[&1001801], 2);
    }

    #[tokio::test]
    async fn season_change_resets_titles_and_food_counters_atomically() {
        let (mut state, _rx, _cleanup) = fixture().await;
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        {
            let job = &mut state.life_forge.get_mut(&role_id).unwrap().job;
            job.active_lifejob.insert(1, 2);
            let info = job.life_job_info_map.entry(2).or_default();
            info.job_level = 3;
            info.title_info = Some(LifeJobTitleInfo {
                job_level: 3,
                job_title_detail: [(
                    1,
                    ro3_proto::romsg::LifeJobTitleSkillInfo {
                        original_skill: 1000,
                        selected_skill: 1000,
                        ..Default::default()
                    },
                )]
                .into(),
                ..Default::default()
            });
            job.magic_food_times.insert(1001801, 4);
        }
        state
            .life_jobs
            .get_mut(&role_id)
            .unwrap()
            .state
            .runtime
            .food_book = 100;
        state.persist_life_job(role_id).await.unwrap();
        state.persist_life_state(role_id, None).await.unwrap();
        state.life_forge.remove(&role_id);
        state.life_jobs.remove(&role_id);

        state.load_life_state_for_role(role_id).await.unwrap();
        state.load_life_job_for_role(role_id).await.unwrap();
        let job = &state.life_forge[&role_id].job;
        let info = &job.life_job_info_map[&2];
        assert_eq!(info.title_info.as_ref().unwrap().job_level, 1);
        assert!(info
            .title_info
            .as_ref()
            .unwrap()
            .job_title_detail
            .is_empty());
        assert!(job.magic_food_times.is_empty());
        assert_eq!(
            state.life_jobs[&role_id].state.runtime.food_book,
            LIFE_PLAY_BOOK
        );
        let saved_job = state.roles.load_life_job(role_id).await.unwrap().unwrap();
        let saved = DbLifeJobInfo::decode(saved_job.as_slice()).unwrap();
        assert_eq!(
            saved.life_job_info_map[&2]
                .title_info
                .as_ref()
                .unwrap()
                .job_level,
            1
        );
        assert!(saved.magic_food_times.is_empty());
        let saved_life = state.roles.load_life_state(role_id).await.unwrap().unwrap();
        let runtime: crate::life_jobs::LifeRuntime = serde_json::from_slice(&saved_life.1).unwrap();
        assert_eq!(runtime.food_book, LIFE_PLAY_BOOK);
    }

    #[tokio::test]
    async fn season_reconcile_cas_failure_does_not_publish_a_partial_reset() {
        let (mut state, _rx, _cleanup) = fixture().await;
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        {
            let info = state
                .life_forge
                .get_mut(&role_id)
                .unwrap()
                .job
                .life_job_info_map
                .entry(2)
                .or_default();
            info.job_level = 3;
            info.title_info = Some(LifeJobTitleInfo {
                job_level: 3,
                ..Default::default()
            });
        }
        state
            .life_jobs
            .get_mut(&role_id)
            .unwrap()
            .state
            .runtime
            .food_book = 100;
        state.persist_life_job(role_id).await.unwrap();
        state.persist_life_state(role_id, None).await.unwrap();
        state.life_forge.remove(&role_id);
        state.life_jobs.remove(&role_id);
        state.load_life_state_for_role(role_id).await.unwrap();
        let before_job = state.roles.load_life_job(role_id).await.unwrap();
        let before_life = state.roles.load_life_state(role_id).await.unwrap();
        state.life_jobs.get_mut(&role_id).unwrap().persisted = Some((vec![9], vec![9]));

        assert!(state.load_life_job_for_role(role_id).await.is_err());
        assert!(!state.life_forge.contains_key(&role_id));
        assert_eq!(state.life_jobs[&role_id].state.runtime.food_book, 100);
        assert_eq!(
            state.roles.load_life_job(role_id).await.unwrap(),
            before_job
        );
        assert_eq!(
            state.roles.load_life_state(role_id).await.unwrap(),
            before_life
        );
    }
}

//! Life professions, recipe learning and base forging.
//!
//! Upstream `LifeJobService` owns `DBLifeJobInfo`, the 33501/33504/33506/33510
//! production flow and vigor payment. Title-skill modifiers are deliberately not
//! applied yet; this module ports the authoritative base recipe, material,
//! currency-407, restriction-1004, profession EXP and task-counter transaction.

use std::collections::{BTreeMap, HashMap};

use prost::Message;
use rand::Rng;
use ro3_data::{int, int_value, GameData};
use ro3_db::ItemRow;
use ro3_proto::romsg::{
    db_life_job_info_increment, DbLifeJobInfo, DbLifeJobInfoDetail, DbLifeJobInfoIncrement,
    GetForgeCostTimeReq, GetForgeCostTimeResp, GetHealthCostAllReq, GetHealthCostNtf,
    GetHealthCostReq, ItemBaseInfo, LifeJobTitleInfo, StartForgeReq, StartForgeResp,
    StudyRecipeReq, StudyRecipeResp, SwitchLifeJobReq, SwitchLifeJobResp,
};
use tracing::warn;

use crate::life_jobs::{ERROR_LIFE_CONFIG, ERROR_LIFE_REQUIREMENTS, ERROR_LIFE_VIGOR, VIGOR_ID};
use crate::{
    awards, function_condition, grant_items, item_base_info, pay_exchange_costs, FunctionContext,
};

pub const SYNC: u32 = 5010;
pub const SWITCH: u32 = 33501;
pub const START_FORGE: u32 = 33504;
pub const STUDY_RECIPE: u32 = 33506;
pub const FORGE_TIME: u32 = 33510;
pub const HEALTH_ALL: u32 = 33513;
pub const HEALTH_ONE: u32 = 33514;
pub const HEALTH_NOTIFY: u32 = 33515;

pub const ERROR_LIFE_RECIPE: i32 = 6610;
pub const ERROR_LIFE_WRONG_JOB: i32 = 6613;
pub const ERROR_LIFE_ALREADY_LEARNED: i32 = 6619;
pub const ERROR_LIFE_INVALID_JOB: i32 = 6624;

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
    pub fn load(raw: Option<Vec<u8>>, data: &GameData) -> Result<Self, i32> {
        let mut job = match raw.as_deref() {
            Some(bytes) => DbLifeJobInfo::decode(bytes).map_err(|_| ERROR_LIFE_CONFIG)?,
            None => DbLifeJobInfo::default(),
        };
        normalize(&mut job, data);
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

fn current(_data: &GameData, row: &serde_json::Value) -> bool {
    let books = ro3_data::numbers(row, "_kMultiverseArray");
    books.is_empty() || books.contains(&0.0)
}

fn active_level(job: &DbLifeJobInfo, id: i64) -> i64 {
    if !job.active_lifejob.values().any(|active| *active == id) {
        return -1;
    }
    job.life_job_info_map
        .get(&id)
        .map_or(0, |info| info.job_level)
}

fn costs(row: &serde_json::Value, field: &str, multiplier: i64) -> Result<Vec<(i32, i64)>, i32> {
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

fn life_condition(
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
        if let Some(info) = job.life_job_info_map.get_mut(&job_id) {
            info.gather_info
                .get_or_insert_with(Default::default)
                .item_details
                .entry(collection_id)
                .or_insert(1);
        }
        let Some(drops) = row.get("_iDropId").and_then(serde_json::Value::as_array) else {
            continue;
        };
        for drop in drops.iter().filter_map(int_value) {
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
        let runtime = Runtime::load(raw, self.world_data.data())
            .map_err(|error| format!("invalid life job: {error}"))?;
        let bytes = runtime.bytes();
        let changed = runtime.persisted.as_ref() != Some(&bytes);
        self.life_forge.insert(role_id, runtime);
        if changed {
            self.persist_life_job(role_id).await?;
        }
        Ok(())
    }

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
        let mut collect = HashMap::new();
        let mut forge = HashMap::new();
        for row in data.table("LifeCollectionConfig").values() {
            if current(data, row) {
                collect.insert(
                    int(row, "_iCollectionId") as i32,
                    int(row, "_iVitalitycost") as i32,
                );
            }
        }
        for row in data.table("LifeFormulaConfig").values() {
            if current(data, row) {
                forge.insert(
                    int(row, "_iFormulaId") as i32,
                    int(row, "_iVitalitycost") as i32,
                );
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
            let next_job = next_job.expect("staged job");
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
                warn!(role = role.row.id, %error, "life switch save failed");
                result = crate::ERROR_UNKNOWN;
            } else {
                let runtime = self.life_forge.get_mut(&role.row.id).expect("loaded");
                runtime.job = next_job;
                runtime.persisted = Some(bytes);
                runtime.forge = None;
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
            let vigor = int(row, "_iVitalitycost");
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
                duration = int(row, "_iTime").clamp(1, i32::MAX as i64) as i32;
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
            let vigor = match int(row, "_iVitalitycost").checked_mul(batch) {
                Some(value) => value,
                None => {
                    result = ERROR_LIFE_CONFIG;
                    0
                }
            };
            let material_costs = match costs(row, "_kcost", batch) {
                Ok(cost) => cost,
                Err(error) => {
                    result = error;
                    Vec::new()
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
                let mut currency_vigor = next_currency
                    .iter()
                    .find(|(id, _)| *id == crate::life_jobs::VIGOR_CURRENCY_ID)
                    .map_or(0, |(_, amount)| *amount);
                if result == 0 {
                    if let Err(error) = next_life.spend(vigor, &mut currency_vigor) {
                        result = error;
                    }
                }
                if result == 0 {
                    if let Some((_, amount)) = next_currency
                        .iter_mut()
                        .find(|(id, _)| *id == crate::life_jobs::VIGOR_CURRENCY_ID)
                    {
                        *amount = currency_vigor;
                    } else if currency_vigor > 0 {
                        next_currency.push((crate::life_jobs::VIGOR_CURRENCY_ID, currency_vigor));
                    }
                    match pay_exchange_costs(data, &next_items, &next_currency, &material_costs) {
                        Ok((items, currency)) => {
                            next_items = items;
                            next_currency = currency;
                        }
                        Err(error) => result = error,
                    }
                }
            }
            if result == 0 {
                let open_day = GameData::server_day(
                    self.config.server_open_time_secs,
                    action_now_secs.max(0) as u64,
                ) as i32;
                for _ in 0..req.item_num {
                    match weighted_output(data, &role, row, open_day) {
                        Ok((kind, grants)) => {
                            groups.entry(kind).or_insert_with(Vec::new).extend(grants);
                        }
                        Err(error) => {
                            result = error;
                            break;
                        }
                    }
                    if result != 0 {
                        break;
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
                    if let Err(error) = add_job_exp(
                        data,
                        &role,
                        &mut next_job,
                        job_id,
                        int(row, "_iEXPgained").saturating_mul(batch),
                        self.config.server_open_time_secs,
                    ) {
                        result = error;
                    } else if let Some((book, _)) = task_state.as_mut() {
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
                reply.output_item_map = output_map(
                    data,
                    &self.sessions[&session_id].role.as_ref().unwrap().items,
                    &groups,
                );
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

fn next_life_bytes(state: &crate::life_jobs::LifeState) -> (Vec<u8>, Vec<u8>) {
    (
        state.restrict.encode_to_vec(),
        serde_json::to_vec(&state.runtime).expect("life runtime serializes"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tokio::sync::mpsc;

    async fn fixture() -> (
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
}

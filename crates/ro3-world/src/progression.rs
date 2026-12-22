//! Minimal daily liveness/stage rewards and growth-class rank rewards.

use std::collections::HashSet;

use prost::Message;
use ro3_data::tasks::TaskIndex;
use ro3_data::{int, int_value, GameData};
use ro3_proto::romsg::{
    db_daily_activity_info_increment, db_growth_class_info_increment,
    db_stage_reward_info_increment, DbDailyActivityData, DbDailyActivityInfo, DbGrowthClassInfo,
    DbGrowthClassInfoIncrement, DbStageRewardInfo, DbStageRewardInfoIncrement, DbTaskInfo,
};

use crate::{ItemRow, RoleInWorld};

pub const ERROR_PARAMETER: i32 = 82;
pub const ERROR_STAGE: i32 = 1512;
pub const ERROR_CLAIMED: i32 = 2062;
pub const ERROR_REWARD: i32 = 2061;
pub const ERROR_BAG_FULL: i32 = 159;

#[derive(Debug, Clone, PartialEq)]
pub struct Reward {
    pub level: i32,
    pub exp: i64,
    pub job_level: i32,
    pub job_exp: i64,
    pub items: Vec<ItemRow>,
    pub currency: Vec<(i32, i64)>,
    /// Raw EXP/Job-EXP granted before level correction, for replay onto newer state.
    pub granted_exp: i64,
    pub granted_job_exp: i64,
}

fn game_day(now: i64, offset: i64) -> i64 {
    (now.saturating_add(offset).saturating_sub(5 * 3600)).div_euclid(86_400)
}

/// `TaskObjectives.CountsTheDay`: quests whose progress is a counter of the game
/// day (Bonus Time, vigor or the day's caravan departure), not a weekly total.
fn counts_the_day(target: &[i64]) -> bool {
    matches!(target.first().copied(), Some(106901 | 106906 | 104011))
}

/// Reissues only the day-counter quests of weekly activity rows. The weekly row
/// and its completion count survive; the quest is auto-accepted again next day.
fn reset_day_counter_tasks(data: &GameData, book: &mut DbTaskInfo) {
    let index = TaskIndex::new(data);
    let day_tasks: HashSet<i64> = index
        .defs
        .values()
        .filter(|def| def.targets.iter().any(|target| counts_the_day(target)))
        .map(|def| def.id)
        .collect();
    if day_tasks.is_empty() {
        return;
    }
    for row in data.table("DailyActivityConfig").values() {
        if int(row, "_iResetTimeType") != 105 {
            continue;
        }
        let Some(tasks) = row
            .get("_kTaskProgress")
            .and_then(serde_json::Value::as_array)
        else {
            continue;
        };
        for task in tasks.iter().filter_map(int_value) {
            if day_tasks.contains(&task) {
                book.infos.remove(&task);
                book.complete_task_num.remove(&task);
            }
        }
    }
}

/// Infers epochs for a pre-v50 role that has activity rows but no epoch row. Older rows
/// stored Unix seconds in `last_refresh_time`; v50 rows store the game-day number.
pub fn infer_activity_epoch(daily: &DbDailyActivityInfo, offset: i64) -> (i64, i64) {
    let mut epoch = 0_i64;
    for row in daily.activity_data.values() {
        let value = if row.last_refresh_time > 1_000_000 {
            game_day(row.last_refresh_time, offset)
        } else {
            row.last_refresh_time
        };
        epoch = epoch.max(value);
    }
    if epoch == 0 {
        return (0, 0);
    }
    let monday = epoch - (epoch + 3).rem_euclid(7);
    (epoch, monday)
}

pub fn reset_daily(
    data: &GameData,
    daily: &mut DbDailyActivityInfo,
    now: i64,
    offset: i64,
    daily_epoch: &mut i64,
    weekly_epoch: &mut i64,
) -> bool {
    reset_daily_with_tasks(data, daily, now, offset, daily_epoch, weekly_epoch, None)
}

/// Daily and weekly activity rows roll over on independent epochs. First initialization
/// (epoch zero) only fills missing rows; it never erases existing progress.
pub fn reset_daily_with_tasks(
    data: &GameData,
    daily: &mut DbDailyActivityInfo,
    now: i64,
    offset: i64,
    daily_epoch: &mut i64,
    weekly_epoch: &mut i64,
    mut task_book: Option<&mut DbTaskInfo>,
) -> bool {
    let before = daily.encode_to_vec();
    let task_before = task_book.as_deref().map(DbTaskInfo::encode_to_vec);
    daily.ro3_define_sync_version = 9998;
    let today = game_day(now, offset);
    let monday = today - (today + 3).rem_euclid(7);
    let reset_daily = *daily_epoch != 0 && *daily_epoch < today;
    let reset_weekly = *weekly_epoch != 0 && *weekly_epoch < monday;
    if reset_daily || reset_weekly {
        let mut reset_tasks = Vec::new();
        daily.activity_data.retain(|id, row| {
            let config = data.row("DailyActivityConfig", i64::from(*id));
            let reset_type = config.map_or(0, |config| int(config, "_iResetTimeType"));
            let reset = (reset_type == 5 && reset_daily) || (reset_type == 105 && reset_weekly);
            if reset {
                reset_tasks.extend(row.tasks.keys().copied());
            }
            !reset
        });
        if let Some(book) = task_book.as_deref_mut() {
            for task in reset_tasks {
                book.infos.remove(&task);
                book.complete_task_num.remove(&task);
            }
            if reset_daily && !reset_weekly {
                reset_day_counter_tasks(data, book);
            }
        }
    }
    *daily_epoch = today;
    *weekly_epoch = monday;
    for row in data.table("DailyActivityConfig").values() {
        let id = int(row, "_iID") as i32;
        if id <= 0 {
            continue;
        }
        daily
            .activity_data
            .entry(id)
            .or_insert_with(|| DbDailyActivityData {
                activity_id: id,
                activity_state: 1,
                start_time: today,
                end_time: today + 1,
                last_refresh_time: today,
                ..Default::default()
            });
    }
    daily.week_activity = daily
        .activity_data
        .values()
        .map(|row| row.task_complete_times)
        .sum();
    daily.encode_to_vec() != before
        || task_book.as_ref().is_some_and(|book| {
            task_before
                .as_ref()
                .is_none_or(|before| book.encode_to_vec() != *before)
        })
}

#[allow(clippy::too_many_arguments, clippy::needless_option_as_deref)]
pub fn record_task(
    data: &GameData,
    daily: &mut DbDailyActivityInfo,
    task_id: i64,
    now: i64,
    offset: i64,
    daily_epoch: &mut i64,
    weekly_epoch: &mut i64,
    mut task_book: Option<&mut DbTaskInfo>,
) -> bool {
    let delivering = task_book
        .as_deref()
        .and_then(|book| book.infos.get(&task_id).cloned());
    let delivering_count = task_book
        .as_deref()
        .and_then(|book| book.complete_task_num.get(&task_id).copied());
    reset_daily_with_tasks(
        data,
        daily,
        now,
        offset,
        daily_epoch,
        weekly_epoch,
        task_book.as_deref_mut(),
    );
    if let Some(book) = task_book.as_deref_mut() {
        if let Some(info) = delivering {
            book.infos.entry(task_id).or_insert(info);
        }
        if let Some(count) = delivering_count {
            book.complete_task_num.entry(task_id).or_insert(count);
        }
    }
    let before = daily.encode_to_vec();
    for row in data.table("DailyActivityConfig").values() {
        let tasks = row
            .get("_kTaskProgress")
            .and_then(serde_json::Value::as_array);
        if !tasks.is_some_and(|tasks| tasks.iter().any(|task| task.as_i64() == Some(task_id))) {
            continue;
        }
        let id = int(row, "_iID") as i32;
        let entry = daily.activity_data.entry(id).or_default();
        *entry.tasks.entry(task_id).or_default() += 1;
        entry.task_complete_times = entry.tasks.values().sum();
    }
    daily.week_activity = daily
        .activity_data
        .values()
        .map(|row| row.task_complete_times)
        .sum();
    daily.encode_to_vec() != before
}

pub fn record_growth_task(
    growth: &mut DbGrowthClassInfo,
    task_type: i32,
    stronger_rank: i32,
) -> bool {
    if task_type != 20 {
        return false;
    }
    growth.ro3_define_sync_version = 9998;
    growth.rank_progress = growth.rank_progress.saturating_add(1);
    if stronger_rank > 0 {
        *growth.module_progress.entry(stronger_rank).or_default() += 1;
    }
    true
}

pub(crate) fn capacity_ok(data: &GameData, items: &[ItemRow]) -> bool {
    let mut counts = std::collections::BTreeMap::<i32, usize>::new();
    for item in items.iter().filter(|item| item.grid == 0) {
        *counts.entry(item.pack).or_default() += 1;
    }
    counts.into_iter().all(|(pack, count)| {
        data.row("BackpackConfig", i64::from(pack))
            .map(|row| int(row, "_iTabCapacity"))
            .unwrap_or(0)
            >= count as i64
    })
}

pub(crate) fn reward(
    data: &GameData,
    role: &RoleInWorld,
    award: i64,
    open_day: i64,
) -> Result<Reward, i32> {
    let plan = crate::awards::resolve(
        data,
        award,
        role.row.level,
        role.row.career,
        open_day.min(i32::MAX as i64) as i32,
        &mut rand::thread_rng(),
    )
    .map_err(|_| ERROR_REWARD)?;
    if plan
        .grants
        .iter()
        .any(|grant| grant.bind != 0 || grant.entry == 101)
    {
        return Err(ERROR_REWARD);
    }
    let mut items = role.items.clone();
    let mut currency = role.currency.clone();
    let mut base_exp = 0_i64;
    let mut ordinary = Vec::new();
    for grant in plan.grants {
        if grant.entry == 100 {
            base_exp = base_exp.checked_add(grant.count).ok_or(ERROR_PARAMETER)?;
        } else {
            ordinary.push((i64::from(grant.entry), grant.count));
        }
    }
    crate::grant_items(data, &mut items, &mut currency, &ordinary);
    if !capacity_ok(data, &items) {
        return Err(ERROR_BAG_FULL);
    }
    let progress = data.apply_exp_on_day(
        role.row.career,
        ro3_data::progress::Progress {
            level: role.row.level,
            exp: role.row.exp,
            job_level: role.row.job_level,
            job_exp: role.row.job_exp,
        },
        base_exp,
        0,
        open_day,
    );
    Ok(Reward {
        level: progress.level,
        exp: progress.exp,
        job_level: progress.job_level,
        job_exp: progress.job_exp,
        items,
        currency,
        granted_exp: base_exp,
        granted_job_exp: 0,
    })
}

pub(crate) fn claim_stage(
    data: &GameData,
    role: &RoleInWorld,
    daily: &DbDailyActivityInfo,
    stages: &mut DbStageRewardInfo,
    stage_id: i32,
    open_day: i64,
) -> Result<Reward, i32> {
    let row = data
        .table("GenericStageRewardsConfig")
        .values()
        .find(|row| int(row, "_iID") == i64::from(stage_id) && int(row, "_iType") == 7)
        .ok_or(ERROR_STAGE)?;
    if stages.all_stage_rewards_finished.contains(&stage_id) {
        return Err(ERROR_CLAIMED);
    }
    if daily.week_activity < int(row, "_iScore") as i32 {
        return Err(ERROR_STAGE);
    }
    let reward = reward(data, role, int(row, "_iAward"), open_day)?;
    stages.ro3_define_sync_version = 9998;
    stages.all_stage_rewards_finished.push(stage_id);
    Ok(reward)
}

pub(crate) fn claim_growth(
    data: &GameData,
    role: &RoleInWorld,
    growth: &mut DbGrowthClassInfo,
    rank_id: i32,
    open_day: i64,
) -> Result<Reward, i32> {
    let row = data
        .row("BecomeStrongerRankConfig", i64::from(rank_id))
        .ok_or(ERROR_STAGE)?;
    if growth.rank_reward.get(&rank_id).copied().unwrap_or(0) > 0 {
        return Err(ERROR_CLAIMED);
    }
    let mut rows = data
        .table("BecomeStrongerRankConfig")
        .values()
        .collect::<Vec<_>>();
    rows.sort_by_key(|row| int(row, "_iID"));
    let mut cumulative = 0_i64;
    let mut standard = None;
    for row in rows {
        cumulative = cumulative.saturating_add(int(row, "_iStandard"));
        if int(row, "_iID") == i64::from(rank_id) {
            standard = Some(cumulative);
            break;
        }
    }
    if growth.rank_progress < standard.ok_or(ERROR_STAGE)? as i32 {
        return Err(ERROR_STAGE);
    }
    let reward = reward(data, role, int(row, "_iReward"), open_day)?;
    growth.ro3_define_sync_version = 9998;
    growth.rank_reward.insert(rank_id, 1);
    Ok(reward)
}

pub fn daily_increment(
    daily: &DbDailyActivityInfo,
    version: i64,
) -> ro3_proto::romsg::DbDailyActivityInfoIncrement {
    use db_daily_activity_info_increment::*;
    ro3_proto::romsg::DbDailyActivityInfoIncrement {
        version,
        sync_all_mark: true,
        activity_data: daily
            .activity_data
            .iter()
            .map(|(id, row)| {
                (
                    *id,
                    ActivityDataFieldIncrement {
                        value: Some(activity_data_field_increment::Value::All(row.clone())),
                    },
                )
            })
            .collect(),
        last_week_activity: Some(daily.last_week_activity),
        week_activity: Some(daily.week_activity),
    }
}

pub fn stage_increment(stages: &DbStageRewardInfo, version: i64) -> DbStageRewardInfoIncrement {
    use db_stage_reward_info_increment::*;
    DbStageRewardInfoIncrement {
        version,
        sync_all_mark: true,
        all_stage_rewards_finished: Some(AllStageRewardsFinishedFieldIncrement {
            value: Some(all_stage_rewards_finished_field_increment::Value::All(
                AllStageRewardsFinishedRepeatedOrigin {
                    value: stages.all_stage_rewards_finished.clone(),
                },
            )),
        }),
    }
}

pub fn growth_increment(growth: &DbGrowthClassInfo, version: i64) -> DbGrowthClassInfoIncrement {
    use db_growth_class_info_increment::*;
    DbGrowthClassInfoIncrement {
        version,
        sync_all_mark: true,
        rank_reward: growth
            .rank_reward
            .iter()
            .map(|(id, value)| {
                (
                    *id,
                    RankRewardFieldIncrement {
                        value: Some(rank_reward_field_increment::Value::All(*value)),
                    },
                )
            })
            .collect(),
        rank_progress: Some(growth.rank_progress),
        module_progress: growth
            .module_progress
            .iter()
            .map(|(id, value)| {
                (
                    *id,
                    ModuleProgressFieldIncrement {
                        value: Some(module_progress_field_increment::Value::All(*value)),
                    },
                )
            })
            .collect(),
        module_task_complete_num: growth
            .module_task_complete_num
            .iter()
            .map(|(id, value)| {
                (
                    *id,
                    ModuleTaskCompleteNumFieldIncrement {
                        value: Some(module_task_complete_num_field_increment::Value::All(*value)),
                    },
                )
            })
            .collect(),
        module_unlocked_stage: growth
            .module_unlocked_stage
            .iter()
            .map(|(id, value)| {
                (
                    *id,
                    ModuleUnlockedStageFieldIncrement {
                        value: Some(module_unlocked_stage_field_increment::Value::All(*value)),
                    },
                )
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daily_and_weekly_resets_are_independent() {
        let root = std::env::temp_dir().join(format!("ro3-progression-{}", std::process::id()));
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config/DailyActivityConfig.json"),
            br#"{"1":{"_iID":1,"_iResetTimeType":5,"_kTaskProgress":[7]},"2":{"_iID":2,"_iResetTimeType":105,"_kTaskProgress":[8]},"3":{"_iID":3}}"#,
        )
        .unwrap();
        let data = GameData::load(&root);
        let now = 1_800_000_000;
        let mut daily = DbDailyActivityInfo::default();
        let mut daily_epoch = 0;
        let mut weekly_epoch = 0;
        let mut book = DbTaskInfo::default();
        book.infos.insert(7, Default::default());
        book.infos.insert(8, Default::default());
        book.complete_task_num.insert(7, 1);
        book.complete_task_num.insert(8, 1);
        assert!(reset_daily_with_tasks(
            &data,
            &mut daily,
            now,
            8 * 3600,
            &mut daily_epoch,
            &mut weekly_epoch,
            Some(&mut book),
        ));
        assert!(record_task(
            &data,
            &mut daily,
            7,
            now,
            8 * 3600,
            &mut daily_epoch,
            &mut weekly_epoch,
            None,
        ));
        assert!(record_task(
            &data,
            &mut daily,
            8,
            now,
            8 * 3600,
            &mut daily_epoch,
            &mut weekly_epoch,
            None,
        ));
        assert_eq!(daily.week_activity, 2);
        assert!(reset_daily_with_tasks(
            &data,
            &mut daily,
            now + 86_400,
            8 * 3600,
            &mut daily_epoch,
            &mut weekly_epoch,
            Some(&mut book),
        ));
        assert_eq!(daily.activity_data[&1].task_complete_times, 0);
        assert_eq!(daily.activity_data[&2].task_complete_times, 1);
        assert_eq!(daily.week_activity, 1);
        assert!(!book.infos.contains_key(&7));
        assert!(book.infos.contains_key(&8));

        assert!(record_task(
            &data,
            &mut daily,
            7,
            now + 86_400,
            8 * 3600,
            &mut daily_epoch,
            &mut weekly_epoch,
            None,
        ));
        weekly_epoch -= 1;
        assert!(reset_daily_with_tasks(
            &data,
            &mut daily,
            now + 86_400,
            8 * 3600,
            &mut daily_epoch,
            &mut weekly_epoch,
            Some(&mut book),
        ));
        assert_eq!(daily.activity_data[&1].task_complete_times, 1);
        assert_eq!(daily.activity_data[&2].task_complete_times, 0);
        assert!(!book.infos.contains_key(&8));
        assert!(!book.infos.contains_key(&7));

        let mut growth = DbGrowthClassInfo::default();
        assert!(!record_growth_task(&mut growth, 1, 0));
        assert!(record_growth_task(&mut growth, 20, 1));
        assert_eq!(growth.rank_progress, 1);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn weekly_day_counter_quests_reissue_daily_without_resetting_the_week() {
        let root = std::env::temp_dir().join(format!(
            "ro3-progression-weekly-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config/DailyActivityConfig.json"),
            br#"{
                "106":{"_iID":106,"_iResetTimeType":105,"_kTaskProgress":[500130]},
                "107":{"_iID":107,"_iResetTimeType":105,"_kTaskProgress":[500070]},
                "108":{"_iID":108,"_iResetTimeType":105,"_kTaskProgress":[500080]},
                "109":{"_iID":109,"_iResetTimeType":105,"_kTaskProgress":[500099]}
            }"#,
        )
        .unwrap();
        std::fs::write(
            root.join("config/TaskConfig.json"),
            br#"{
                "500130":{"_iTaskID":500130,"_kProgressTarget":[[106901,3600]]},
                "500070":{"_iTaskID":500070,"_kProgressTarget":[[106906,407,1]]},
                "500080":{"_iTaskID":500080,"_kProgressTarget":[[104011,1]]},
                "500099":{"_iTaskID":500099,"_kProgressTarget":[[104002,1]]}
            }"#,
        )
        .unwrap();
        let data = GameData::load(&root);
        let now = 1_800_000_000_i64;
        let mut daily = DbDailyActivityInfo::default();
        let mut daily_epoch = 0;
        let mut weekly_epoch = 0;
        let mut book = DbTaskInfo::default();
        for task in [500130, 500070, 500080, 500099] {
            book.infos.insert(task, Default::default());
            book.complete_task_num.insert(task, 1);
        }
        reset_daily_with_tasks(
            &data,
            &mut daily,
            now,
            0,
            &mut daily_epoch,
            &mut weekly_epoch,
            Some(&mut book),
        );
        for task in [500130, 500070, 500080, 500099] {
            assert!(record_task(
                &data,
                &mut daily,
                task,
                now,
                0,
                &mut daily_epoch,
                &mut weekly_epoch,
                None,
            ));
        }
        let week = weekly_epoch;
        assert!(reset_daily_with_tasks(
            &data,
            &mut daily,
            now + 86_400,
            0,
            &mut daily_epoch,
            &mut weekly_epoch,
            Some(&mut book),
        ));
        assert_eq!(weekly_epoch, week);
        for activity in [106, 107, 108, 109] {
            assert_eq!(daily.activity_data[&activity].task_complete_times, 1);
        }
        for task in [500130, 500070, 500080] {
            assert!(!book.infos.contains_key(&task));
            assert!(!book.complete_task_num.contains_key(&task));
        }
        assert!(book.infos.contains_key(&500099));
        assert!(book.complete_task_num.contains_key(&500099));

        weekly_epoch -= 1;
        assert!(reset_daily_with_tasks(
            &data,
            &mut daily,
            now + 86_400,
            0,
            &mut daily_epoch,
            &mut weekly_epoch,
            Some(&mut book),
        ));
        for activity in [106, 107, 108, 109] {
            assert_eq!(daily.activity_data[&activity].task_complete_times, 0);
        }
        for task in [500130, 500070, 500080, 500099] {
            assert!(!book.infos.contains_key(&task));
            assert!(!book.complete_task_num.contains_key(&task));
        }
        let _ = std::fs::remove_dir_all(root);
    }
}

//! Seven-day signup activity: civil-date login tracking, list/sync and one-time
//! item/currency/Base-EXP claims. Daily liveness and growth tasks remain separate.

use std::collections::BTreeMap;

use prost::Message;
use ro3_data::{int, GameData};
use ro3_proto::romsg::{
    db_new_activity_info_increment, CommonActivityReq, CommonActivityRes, DbNewActivityInfo,
    DbNewActivityInfoIncrement, GetActivityListResp, NewActivityBaseInfo,
    NewActivityGetRewardCommonResp, PlayerActivityParam, PlayerActivitySelfData,
    PlayerActivitySevenDay,
};

use crate::{FunctionContext, ItemRow, RoleInWorld};

pub const ERROR_PARAMETER: i32 = 82;
pub const ERROR_LOCKED: i32 = 2057;
pub const ERROR_WINDOW: i32 = 5801;
pub const ERROR_UNAVAILABLE: i32 = 3902;
pub const ERROR_INDEX: i32 = 1511;
pub const ERROR_CLAIMED: i32 = 2062;
pub const ERROR_DAYS: i32 = 105;
pub const ERROR_REWARD: i32 = 2061;
pub const ERROR_BAG_FULL: i32 = 159;
pub const ERROR_CURRENCY_SHORT: i32 = 192;

#[derive(Debug, Clone, PartialEq)]
pub struct Claim {
    pub activity: DbNewActivityInfo,
    pub level: i32,
    pub exp: i64,
    pub job_level: i32,
    pub job_exp: i64,
    pub items: Vec<ItemRow>,
    pub currency: Vec<(i32, i64)>,
}

fn configs(data: &GameData) -> Vec<&serde_json::Value> {
    let mut rows = data
        .table("NewActivityConfig")
        .values()
        .filter(|row| int(row, "_iActivityType") == 8)
        .collect::<Vec<_>>();
    rows.sort_by_key(|row| int(row, "_iID"));
    rows
}

fn civil_day(now: i64, offset: i64) -> i64 {
    (now.saturating_add(offset)).div_euclid(86_400)
}

fn tuple_time(row: &serde_json::Value, field: &str, fallback: i64, server_start: i64) -> i64 {
    let Some(values) = row.get(field).and_then(serde_json::Value::as_array) else {
        return fallback;
    };
    if values.len() < 2 {
        return fallback;
    }
    let value = ro3_data::number(&values[1]).unwrap_or(0.0) as i64;
    if ro3_data::number(&values[0]).unwrap_or(0.0) == 2.0 {
        server_start.saturating_add(value)
    } else {
        value
    }
}

/// `[start, end)` activity window, with TimeLimitConfig taking precedence over the legacy
/// start/end tuples. Missing bounds use the realm opening and the client's Forever value.
pub fn window_contains(
    data: &GameData,
    row: &serde_json::Value,
    now: i64,
    server_start: i64,
) -> bool {
    let (start, end) = if int(row, "_iTimeLimitId") > 0 {
        let Some(limit) = data.row("TimeLimitConfig", int(row, "_iTimeLimitId")) else {
            return false;
        };
        let start = if int(limit, "_iGreenWichStart") > 0 {
            int(limit, "_iGreenWichStart")
        } else {
            server_start.saturating_add(int(limit, "_iServerOpenStart"))
        };
        let end = if int(limit, "_iGreenWichEnd") > 0 {
            int(limit, "_iGreenWichEnd")
        } else {
            server_start.saturating_add(int(limit, "_iServerOpenEnd"))
        };
        (start, end)
    } else {
        (
            tuple_time(row, "_kStartTime", server_start, server_start),
            tuple_time(row, "_kEndTime", 4_072_678_912, server_start),
        )
    };
    start <= now && now < end
}

pub(crate) fn active(
    data: &GameData,
    role: &RoleInWorld,
    row: &serde_json::Value,
    now: i64,
    server_start: u64,
) -> bool {
    window_contains(data, row, now, server_start as i64)
        && crate::function_condition(
            &context(role, data, server_start),
            int(row, "_kOpenCondition"),
            0,
        )
}

fn context<'a>(role: &'a RoleInWorld, data: &'a GameData, start: u64) -> FunctionContext<'a> {
    FunctionContext {
        data,
        role: &role.row,
        items: &role.items,
        currency: &role.currency,
        task_book: role.task_book.as_ref().map(|(book, _)| book),
        server_start_secs: start,
        now_secs: crate::now_secs(),
    }
}

fn put_seven(activity: &mut DbNewActivityInfo, id: i64, seven: PlayerActivitySevenDay) {
    let param = PlayerActivityParam {
        val: Some(ro3_proto::romsg::player_activity_param::Val::SevenDay(
            seven.clone(),
        )),
        ..Default::default()
    };
    activity.activity_info.entry(id).or_default().activity_param = Some(param);
    activity
        .activity_type_state
        .entry(8)
        .or_default()
        .activity_state
        .entry(id)
        .or_default()
        .self_data = Some(PlayerActivitySelfData {
        seven_day: Some(seven),
        ..Default::default()
    });
}

fn seven(activity: &DbNewActivityInfo, id: i64) -> Option<PlayerActivitySevenDay> {
    activity
        .activity_info
        .get(&id)
        .and_then(|info| info.activity_param.as_ref())
        .and_then(|param| match &param.val {
            Some(ro3_proto::romsg::player_activity_param::Val::SevenDay(seven)) => {
                Some(seven.clone())
            }
            _ => None,
        })
}

/// Creates type-8 state and advances at most one civil date per login.
pub fn refresh(
    data: &GameData,
    activity: &mut DbNewActivityInfo,
    now: i64,
    offset: i64,
    mut active: impl FnMut(&serde_json::Value) -> bool,
) -> bool {
    let before = activity.encode_to_vec();
    for row in configs(data) {
        if !active(row) {
            continue;
        }
        activity.ro3_define_sync_version = 9998;
        let id = int(row, "_iID");
        let mut seven = seven(activity, id).unwrap_or_default();
        let today = civil_day(now, offset);
        let last = civil_day(seven.last_login_time, offset);
        if seven.last_login_time == 0 || last < today {
            seven.login_days = (seven.login_days + 1).min(7);
            seven.last_login_time = now;
        }
        put_seven(activity, id, seven);
    }
    activity.encode_to_vec() != before
}

pub fn list(data: &GameData, now: i64, server_start: u64) -> Vec<NewActivityBaseInfo> {
    configs(data)
        .into_iter()
        .filter(|row| window_contains(data, row, now, server_start as i64))
        .map(|row| NewActivityBaseInfo {
            id: int(row, "_iID"),
            begin_time: 0,
            end_time: i64::MAX,
        })
        .collect()
}

fn capacity_ok(data: &GameData, items: &[ItemRow]) -> bool {
    let mut counts = BTreeMap::<i32, usize>::new();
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

pub(crate) fn claim(
    data: &GameData,
    role: &RoleInWorld,
    activity: &mut DbNewActivityInfo,
    activity_id: i64,
    index: i32,
    open_day: i64,
    start: u64,
) -> Result<Claim, i32> {
    let row = configs(data)
        .into_iter()
        .find(|row| int(row, "_iID") == activity_id)
        .ok_or(ERROR_UNAVAILABLE)?;
    if !crate::function_condition(&context(role, data, start), int(row, "_kOpenCondition"), 0) {
        return Err(ERROR_LOCKED);
    }
    if !window_contains(data, row, crate::now_secs() as i64, start as i64) {
        return Err(ERROR_WINDOW);
    }
    let reward = data
        .row("SevenDaySignUpConfig", i64::from(index))
        .ok_or(ERROR_INDEX)?;
    let mut seven = seven(activity, activity_id).ok_or(ERROR_UNAVAILABLE)?;
    if seven.reward_status.get(&index).copied().unwrap_or(false) {
        return Err(ERROR_CLAIMED);
    }
    if seven.login_days < int(reward, "_iRewardDate") as i32 {
        return Err(ERROR_DAYS);
    }
    let plan = crate::awards::resolve(
        data,
        int(reward, "_iRewardID"),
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
    seven.reward_status.insert(index, true);
    put_seven(activity, activity_id, seven);
    Ok(Claim {
        activity: activity.clone(),
        level: progress.level,
        exp: progress.exp,
        job_level: progress.job_level,
        job_exp: progress.job_exp,
        items,
        currency,
    })
}

pub fn common_response(request: &CommonActivityReq, result: i32) -> CommonActivityRes {
    CommonActivityRes {
        result,
        activity_id: request.activity_id,
        request_id: request.request_id,
        activity: match &request.activity {
            Some(ro3_proto::romsg::common_activity_req::Activity::GetRewardCommon(_)) => Some(
                ro3_proto::romsg::common_activity_res::Activity::GetRewardCommon(
                    NewActivityGetRewardCommonResp { result },
                ),
            ),
            _ => None,
        },
    }
}

pub fn list_response(infos: Vec<NewActivityBaseInfo>) -> GetActivityListResp {
    GetActivityListResp {
        result: 0,
        activity_list: infos,
    }
}

pub fn full_increment(activity: &DbNewActivityInfo, version: i64) -> DbNewActivityInfoIncrement {
    use db_new_activity_info_increment::*;
    DbNewActivityInfoIncrement {
        version,
        sync_all_mark: true,
        activity_type_state: activity
            .activity_type_state
            .iter()
            .map(|(id, state)| {
                (
                    *id,
                    ActivityTypeStateFieldIncrement {
                        value: Some(activity_type_state_field_increment::Value::All(
                            state.clone(),
                        )),
                    },
                )
            })
            .collect(),
        activity_info: activity
            .activity_info
            .iter()
            .map(|(id, info)| {
                (
                    *id,
                    ActivityInfoFieldIncrement {
                        value: Some(activity_info_field_increment::Value::All(info.clone())),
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
    fn signup_refresh_requires_window_and_gate_without_resetting_progress() {
        let root = std::env::temp_dir().join(format!("ro3-signup-gate-{}", std::process::id()));
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config/NewActivityConfig.json"),
            br#"{"1":{"_iID":1,"_iActivityType":8,"_kStartTime":[1,100],"_kEndTime":[1,200]}}"#,
        )
        .unwrap();
        let data = GameData::load(&root);
        let row = data.row("NewActivityConfig", 1).unwrap();
        assert!(!window_contains(&data, row, 99, 0));
        assert!(window_contains(&data, row, 100, 0));
        assert!(!window_contains(&data, row, 200, 0));
        let mut activity = DbNewActivityInfo::default();
        assert!(!refresh(&data, &mut activity, 99, 0, |row| {
            window_contains(&data, row, 99, 0)
        }));
        assert!(refresh(&data, &mut activity, 100, 0, |row| {
            window_contains(&data, row, 100, 0)
        }));
        assert!(!refresh(&data, &mut activity, 101, 0, |_| false));
        assert!(!refresh(&data, &mut activity, 200, 0, |row| {
            window_contains(&data, row, 200, 0)
        }));
        assert_eq!(seven(&activity, 1).unwrap().login_days, 1);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn signup_counts_civil_dates_not_elapsed_days() {
        let root = std::env::temp_dir().join(format!("ro3-signup-{}", std::process::id()));
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config/NewActivityConfig.json"),
            br#"{"1":{"_iID":1,"_iActivityType":8}}"#,
        )
        .unwrap();
        let data = GameData::load(&root);
        let mut activity = DbNewActivityInfo::default();
        let now = 1_800_000_000;
        assert!(refresh(&data, &mut activity, now, 8 * 3600, |_| true));
        assert_eq!(seven(&activity, 1).unwrap().login_days, 1);
        assert!(!refresh(&data, &mut activity, now + 60, 8 * 3600, |_| true));
        assert!(refresh(
            &data,
            &mut activity,
            now + 3 * 86_400,
            8 * 3600,
            |_| true
        ));
        assert_eq!(seven(&activity, 1).unwrap().login_days, 2);
        let _ = std::fs::remove_dir_all(root);
    }
}

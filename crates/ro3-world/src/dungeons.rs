//! Multi-dungeon menu progress (5062), reward allowances and role preferences.
//!
//! This module mirrors upstream `DungeonService.State` without pretending that
//! private-map entry, matchmaking or encounter scripts are already ported.

use std::collections::{BTreeMap, BTreeSet};

use ro3_data::{int, GameData};
use ro3_proto::romsg::{
    db_multi_dungeon_info_increment, DbMultiDungeon, DbMultiDungeonAwardInfo, DbMultiDungeonInfo,
    DbMultiDungeonInfoIncrement, MultiDungeonFirstPassState,
};
use serde::{de::Error as _, Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct DungeonState {
    pub play_book: i32,
    pub season_start: i64,
    pub job_position: i64,
    pub first_setted: bool,
    #[serde(default)]
    pub records: BTreeMap<String, DungeonRecord>,
    #[serde(default)]
    pub allowances: BTreeMap<String, DungeonAllowance>,
    #[serde(default)]
    pub first_pass_paid: BTreeSet<String>,
    #[serde(default)]
    pub return_position: Option<DungeonReturnPosition>,
    #[serde(default)]
    pub tower: crate::dungeon_specials::TowerState,
    #[serde(default)]
    pub valhalla: crate::dungeon_specials::ValhallaState,
    #[serde(default)]
    pub training: crate::dungeon_specials::TrainingState,
    #[serde(default)]
    pub realm: crate::dungeon_specials::RealmState,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct DungeonReturnPosition {
    pub scene: i64,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub face: f32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct DungeonRecord {
    pub passed: bool,
    pub fastest_ms: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct DungeonAllowance {
    pub epoch: i64,
    pub remaining: i32,
}

impl DungeonState {
    pub fn decode(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        let state: Self = serde_json::from_slice(bytes)?;
        if state.play_book < 0
            || state.season_start < 0
            || state.job_position < 0
            || state.tower.pet_ids.len() > 4
            || state.tower.cleared_floor < 0
            || state.tower.layer_config_id < 0
            || state.tower.last_layer_config_id < 0
            || state.tower.challenge_time_ms < 0
            || !(0..=i32::MAX as i64).contains(&i64::from(state.tower.remain_duration))
            || state.tower.first_pass_claimed_floor < 0
            || state.valhalla.latest_challenge_id < 0
            || state.valhalla.statue_level < 0
            || state.valhalla.statue_exp < 0
            || state.valhalla.finished_challenges.iter().any(|id| *id < 0)
            || state.training.max_dps < 0
            || state.training.claimed_award_ids.iter().any(|id| *id < 0)
            || state.realm.blessings_seen.keys().any(|id| *id < 0)
            || state
                .realm
                .honors
                .iter()
                .any(|(_, honors)| honors.keys().any(|id| *id < 0))
            || state.records.values().any(|record| record.fastest_ms < 0)
            || state
                .allowances
                .values()
                .any(|allowance| allowance.epoch < 0 || allowance.remaining < 0)
            || state.return_position.as_ref().is_some_and(|position| {
                position.scene <= 0
                    || !position.x.is_finite()
                    || !position.y.is_finite()
                    || !position.z.is_finite()
                    || !position.face.is_finite()
            })
        {
            return Err(serde_json::Error::custom("invalid dungeon state"));
        }
        Ok(state)
    }

    pub fn encode(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec(self)
    }
}

/// The career's configured dungeon positions, preserving authored order.
pub fn valid_positions(data: &GameData, career: i32) -> Vec<i64> {
    let Some(values) = data
        .row("JobConfig", i64::from(career))
        .and_then(|row| row.get("_iDungeonJobPositionID"))
        .and_then(serde_json::Value::as_array)
    else {
        return Vec::new();
    };
    let mut positions = Vec::new();
    for value in values {
        let Some(id) = value.as_i64().filter(|id| *id > 0) else {
            continue;
        };
        if data.row("DungeonJobPositionConfig", id).is_some() && !positions.contains(&id) {
            positions.push(id);
        }
    }
    positions
}

/// Local-day/hour reset epoch. Unix day zero is Thursday, matching .NET's
/// Sunday-zero `DayOfWeek` after adding four.
pub fn reward_period(refresh: &serde_json::Value, now: i64, offset: i64) -> (i64, i64) {
    let kind = int(refresh, "_iRewardNumRefreshType");
    let args = refresh
        .get("_iRewardNumRefreshParam")
        .and_then(serde_json::Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(serde_json::Value::as_i64)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let hour = if kind == 2 && args.len() > 1 {
        args[1]
    } else {
        args.first().copied().unwrap_or(5)
    }
    .clamp(0, 23);
    let mut day = now
        .saturating_add(offset)
        .saturating_sub(hour.saturating_mul(3600))
        .div_euclid(86_400);
    if kind == 2 {
        let weekday = args.first().copied().unwrap_or(1).rem_euclid(7);
        let current_weekday = (day + 4).rem_euclid(7);
        day = day.saturating_sub((7 + current_weekday - weekday).rem_euclid(7));
    }
    let days = match kind {
        1 => 1,
        2 => 7,
        _ => 0,
    };
    (day, days)
}

pub(crate) fn refresh_row(data: &GameData, group: i64) -> Option<&serde_json::Value> {
    let mut rows = data
        .table("TenGameplayRefreshTimeConfig")
        .values()
        .filter(|row| int(row, "_iGroupID") == group)
        .collect::<Vec<_>>();
    rows.sort_by_key(|row| int(row, "_iID"));
    rows.first().copied()
}

fn allowance_key(multi: &serde_json::Value, boss_mark: &serde_json::Value) -> String {
    let family = boss_mark
        .get(2)
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(0);
    format!(
        "{}:{family}:{}",
        int(multi, "_iGroup"),
        int(multi, "_iDifficulty")
    )
}

fn allowance(
    state: &mut DungeonState,
    multi: &serde_json::Value,
    boss_mark: &serde_json::Value,
    refresh: Option<&serde_json::Value>,
    now: i64,
    offset: i64,
) -> (i32, i32) {
    let Some(refresh) = refresh else {
        return (0, 0);
    };
    let maximum = int(refresh, "_iRewardMaxNum").clamp(0, i32::MAX as i64) as i32;
    let random = int(multi, "_iIsRandomDungeon") != 0;
    let add = int(
        refresh,
        if random {
            "_iAddRandomRewardNum"
        } else {
            "_iAddRewardNum"
        },
    )
    .clamp(0, i64::from(maximum)) as i32;
    let key = allowance_key(multi, boss_mark);
    let (epoch, days) = reward_period(refresh, now, offset);
    let entry = state.allowances.entry(key).or_insert(DungeonAllowance {
        epoch,
        remaining: add,
    });
    if days > 0 && epoch > entry.epoch {
        let periods = ((epoch - entry.epoch) / days).clamp(0, 10_000);
        entry.remaining = i64::from(entry.remaining)
            .saturating_add(periods.saturating_mul(i64::from(add)))
            .min(i64::from(maximum)) as i32;
        entry.epoch = epoch;
    }
    entry.remaining = entry.remaining.clamp(0, maximum);
    (maximum, entry.remaining)
}

/// Applies the upstream first-clear/recurring reward rule to one settled run.
/// The first clear is free; every later clear consumes one refreshed allowance.
pub(crate) fn spend_personal_reward(
    state: &mut DungeonState,
    multi: &serde_json::Value,
    boss_mark: &serde_json::Value,
    refresh: Option<&serde_json::Value>,
    record_key: &str,
    now: i64,
    offset: i64,
) -> bool {
    if !state
        .records
        .get(record_key)
        .is_some_and(|record| record.passed)
    {
        return true;
    }
    let Some(refresh) = refresh else {
        return false;
    };
    let (_, remaining) = allowance(state, multi, boss_mark, Some(refresh), now, offset);
    if remaining <= 0 {
        return false;
    }
    let key = allowance_key(multi, boss_mark);
    if let Some(entry) = state.allowances.get_mut(&key) {
        entry.remaining = entry.remaining.saturating_sub(1);
    }
    true
}

/// Builds the client-facing 5062 dataset and refreshes durable allowance windows.
/// `unlock` evaluates one `LC_ConditionList` id with the caller's role context.
pub fn build(
    data: &GameData,
    state: &mut DungeonState,
    career: i32,
    now: i64,
    offset: i64,
    unlock: impl Fn(i64) -> bool,
) -> DbMultiDungeonInfo {
    let positions = valid_positions(data, career);
    if state.job_position != 0 && !positions.contains(&state.job_position) {
        state.job_position = positions.first().copied().unwrap_or(0);
    }
    let mut info = DbMultiDungeonInfo {
        job_position: state.job_position,
        first_setted: state.first_setted,
        ..Default::default()
    };
    let mut rows = data
        .table("TenGameplayConfig")
        .values()
        .filter(|row| int(row, "_iID") > 0 && int(row, "_iID") <= i64::from(i32::MAX))
        .collect::<Vec<_>>();
    rows.sort_by_key(|row| int(row, "_iID"));
    for multi in rows {
        if !unlock(int(multi, "_kUnlock")) || !unlock(int(multi, "_kPersonalUnlock")) {
            continue;
        }
        let Some(bosses) = multi.get("_kBoss").and_then(serde_json::Value::as_array) else {
            continue;
        };
        let refresh = refresh_row(data, int(multi, "_iGroup"));
        let mut dungeon = DbMultiDungeon {
            multi_dungeon_id: int(multi, "_iID") as i32,
            ..Default::default()
        };
        for (index, boss_mark) in bosses.iter().enumerate() {
            let Some(boss_id) = boss_mark.get(1).and_then(serde_json::Value::as_i64) else {
                break;
            };
            let Some(boss) = data.row("TenGameplayBossConfig", boss_id) else {
                break;
            };
            if !unlock(int(boss, "_kUnlock")) || !unlock(int(boss, "_kPersonalUnlock")) {
                break;
            }
            let mark = index + 1;
            let (maximum, remaining) = allowance(state, multi, boss_mark, refresh, now, offset);
            let record_key = format!("{}:{mark}", dungeon.multi_dungeon_id);
            let record = state.records.get(&record_key);
            let passed = record.is_some_and(|record| record.passed);
            let first_pass_state = if state.first_pass_paid.contains(&record_key) {
                MultiDungeonFirstPassState::PassLongTime as i32
            } else if passed && int(boss, "_iPartAward") > 0 {
                1
            } else if passed {
                MultiDungeonFirstPassState::PassLongTime as i32
            } else {
                MultiDungeonFirstPassState::NotPass as i32
            };
            dungeon.award_info.push(DbMultiDungeonAwardInfo {
                is_first: first_pass_state,
                first_pass_state: if passed {
                    MultiDungeonFirstPassState::PassLongTime as i32
                } else {
                    MultiDungeonFirstPassState::NotPass as i32
                },
                fast_record: record.map(|record| record.fastest_ms).unwrap_or(0),
                total_number: maximum,
                use_number: maximum.saturating_sub(remaining),
                ..Default::default()
            });
        }
        if !dungeon.award_info.is_empty() {
            info.multi_dungeon_unlock_index.insert(
                i64::from(dungeon.multi_dungeon_id),
                dungeon.award_info.len() as i32,
            );
            info.dungeon_info.insert(dungeon.multi_dungeon_id, dungeon);
        }
    }
    info
}

pub fn full_increment(info: DbMultiDungeonInfo, version: i64) -> DbMultiDungeonInfoIncrement {
    use db_multi_dungeon_info_increment::{
        dungeon_info_field_increment, multi_dungeon_unlock_index_field_increment,
    };
    DbMultiDungeonInfoIncrement {
        version,
        sync_all_mark: true,
        dungeon_info: info
            .dungeon_info
            .into_iter()
            .map(|(id, dungeon)| {
                (
                    id,
                    db_multi_dungeon_info_increment::DungeonInfoFieldIncrement {
                        value: Some(dungeon_info_field_increment::Value::All(dungeon)),
                    },
                )
            })
            .collect(),
        score: Some(info.score),
        first_setted: Some(info.first_setted),
        job_position: Some(info.job_position),
        multi_dungeon_unlock_index: info
            .multi_dungeon_unlock_index
            .into_iter()
            .map(|(id, count)| {
                (
                    id,
                    db_multi_dungeon_info_increment::MultiDungeonUnlockIndexFieldIncrement {
                        value: Some(multi_dungeon_unlock_index_field_increment::Value::All(
                            count,
                        )),
                    },
                )
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(1);

    fn data() -> GameData {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "ro3-dungeons-{}-{nanos}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(dir.join("config")).unwrap();
        for (name, value) in [
            (
                "JobConfig.json",
                serde_json::json!({"1000": {"_iID": 1000, "_iDungeonJobPositionID": [11, 12, 99]}}),
            ),
            (
                "DungeonJobPositionConfig.json",
                serde_json::json!({"11": {"_iID": 11}, "12": {"_iID": 12}}),
            ),
            (
                "TenGameplayConfig.json",
                serde_json::json!({"100": {"_iID": 100, "_iGroup": 1, "_iDifficulty": 1, "_kBoss": [[1, 200, 7]]}}),
            ),
            (
                "TenGameplayBossConfig.json",
                serde_json::json!({"200": {"_iID": 200, "_iDungeon": 300, "_iPartAward": 400}}),
            ),
            (
                "TenGameplayRefreshTimeConfig.json",
                serde_json::json!({"1": {"_iID": 1, "_iGroupID": 1, "_iRewardNumRefreshType": 1, "_iRewardNumRefreshParam": [5], "_iRewardMaxNum": 3, "_iAddRewardNum": 2}}),
            ),
        ] {
            std::fs::write(
                dir.join("config").join(name),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        GameData::load(dir)
    }

    #[test]
    fn reward_period_uses_realm_local_five_o_clock_days_and_weeks() {
        let daily =
            serde_json::json!({"_iRewardNumRefreshType": 1, "_iRewardNumRefreshParam": [5]});
        let midnight = 1_767_225_600;
        assert_eq!(reward_period(&daily, midnight + 5 * 3600 - 1, 0).0, 20453);
        assert_eq!(reward_period(&daily, midnight + 5 * 3600, 0), (20454, 1));
        assert_eq!(
            reward_period(&daily, midnight + 5 * 3600, 8 * 3600).0,
            20454
        );

        let weekly =
            serde_json::json!({"_iRewardNumRefreshType": 2, "_iRewardNumRefreshParam": [1, 5]});
        assert_eq!(reward_period(&weekly, midnight + 12 * 3600, 0), (20451, 7));
    }

    #[test]
    fn build_refreshes_allowances_positions_and_first_pass_view() {
        let data = data();
        let mut state = DungeonState::default();
        let now = 1_767_225_600 + 6 * 3600;
        let info = build(&data, &mut state, 1000, now, 0, |_| true);
        assert_eq!(info.job_position, 0);
        assert_eq!(info.multi_dungeon_unlock_index.get(&100), Some(&1));
        let dungeon = &info.dungeon_info[&100];
        let award = &dungeon.award_info[0];
        assert_eq!(
            (award.total_number, award.use_number, award.is_first),
            (3, 1, 0)
        );
        assert_eq!(state.allowances.values().next().unwrap().remaining, 2);
        let encoded = state.encode().unwrap();
        assert_eq!(build(&data, &mut state, 1000, now, 0, |_| true), info);
        assert_eq!(state.encode().unwrap(), encoded);

        state.job_position = 99;
        assert_eq!(
            build(&data, &mut state, 1000, now, 0, |_| true).job_position,
            11
        );
        state.job_position = 12;
        assert_eq!(
            build(&data, &mut state, 1000, now, 0, |_| true).job_position,
            12
        );
        state.records.insert(
            "100:1".into(),
            DungeonRecord {
                passed: true,
                fastest_ms: 1234,
            },
        );
        let info = build(&data, &mut state, 1000, now, 0, |_| true);
        let award = &info.dungeon_info[&100].award_info[0];
        assert_eq!((award.is_first, award.fast_record), (1, 1234));
        assert_eq!(
            award.first_pass_state,
            MultiDungeonFirstPassState::PassLongTime as i32
        );
        state.first_pass_paid.insert("100:1".into());
        let info = build(&data, &mut state, 1000, now, 0, |_| true);
        assert_eq!(info.dungeon_info[&100].award_info[0].is_first, 2);

        let next_day = build(&data, &mut state, 1000, now + 86_400, 0, |_| true);
        let award = &next_day.dungeon_info[&100].award_info[0];
        assert_eq!((award.total_number, award.use_number), (3, 0));
        assert!(build(&data, &mut state, 1000, now, 0, |_| false)
            .dungeon_info
            .is_empty());
    }

    #[test]
    fn personal_rewards_are_free_on_first_clear_and_consume_recurring_allowances() {
        let data = data();
        let multi = data.row("TenGameplayConfig", 100).unwrap();
        let mark = multi.get("_kBoss").unwrap().as_array().unwrap()[0].clone();
        let refresh = refresh_row(&data, 1);
        let mut state = DungeonState::default();
        let now = 1_767_225_600 + 6 * 3600;
        assert!(spend_personal_reward(
            &mut state, multi, &mark, refresh, "100:1", now, 0
        ));
        state.records.insert(
            "100:1".into(),
            DungeonRecord {
                passed: true,
                fastest_ms: 1,
            },
        );
        assert!(spend_personal_reward(
            &mut state, multi, &mark, refresh, "100:1", now, 0
        ));
        assert!(spend_personal_reward(
            &mut state, multi, &mark, refresh, "100:1", now, 0
        ));
        assert!(!spend_personal_reward(
            &mut state, multi, &mark, refresh, "100:1", now, 0
        ));
    }

    #[test]
    fn valid_positions_drop_unknown_ids_and_decode_rejects_corruption() {
        let data = data();
        assert_eq!(valid_positions(&data, 1000), vec![11, 12]);
        assert!(valid_positions(&data, 999).is_empty());
        assert!(DungeonState::decode(b"not-json").is_err());
        assert!(DungeonState::decode(br#"{"JobPosition":-1}"#).is_err());
    }
}

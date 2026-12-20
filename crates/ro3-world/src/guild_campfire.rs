//! Guild campfire (DailyActivity 116) automatic timeline, stage push and fuel validation.
//!
//! Upstream rules followed (see `server/Game/Guild/GuildCampfireService.cs`):
//! - `CampFireAffixNewConfig` drives the event: StageStart rows (`_iActionType == 0`) start
//!   their phase at `_iDelayTime` ms after the activity start, and the End row
//!   (`_iActionType == 19`) sets the total event length to `max(phase starts) + end delay`.
//!   `CurrentStage` is the latest StageStart at or before elapsed time, or `Over`
//!   (`i32::MAX`) before the start / at or after the end.
//! - Event content is open only for a current `GuildStore` member, at
//!   `DailyActivityConfig[116]._iiLv`, with Function 1321 open, while
//!   `DailyActivityConfig[116]`'s weekly HHMM window (`_kDay` / `_kTime`) contains now.
//! - The event lives in the guild's home room (`GuildSettingConfig.GuildMap`, 4000101;
//!   one private instance per guild). Tick pushes 83241 `GuildCampFireStageInfo` on stage
//!   changes and 83248 `GuildCampFireFinishNotify` when the event ends, once per room/day,
//!   and only to eligible members loaded in that room. A room that never saw a stage that
//!   day gets no Finish.
//! - 83242 `GetGuildCampFireReq` returns the current `GuildCampFireStageInfo` and
//!   `CampFireShow` list only when the caller is in its guild home room and `Open`.
//! - 83243 `GuildCampFireAddAccelerantReq` validates, in upstream order: room, `Open`,
//!   stage 1..4, dynamic fire UID `(room << 12) | 413` with prefix `1<<48`, horizontal
//!   10 m reach to authored fire point 413 of group 414, `CampFireFuel` row, its
//!   `_iItemId` / `_iQuality` and `ItemConfig`, daily EXP ceiling (max `CampFireLevel._iExp`),
//!   `CampFireSeed[quality]._iExp`, then debits one `_iItemId` and commits the guild EXP /
//!   fuel count. Seed/fuel state resets on a new local calendar day.
//!
//! Dynamic fire/bowl/host/seed actors follow `GuildCampfireService.cs`; 32700 seed
//! pickup and Live Coal delivery follow `GuildCampfireService.Coals.cs`. Action 34's
//! buff draw is a single inferred random draw (the upstream probability export is empty),
//! and fuel 32702 follows `GuildCampfireService.Bonus.cs`. Persisted state follows `GuildCampfirePlans.cs`
//! (`guild_campfire(guild_id, state BLOB)`): the `StateData` subset is stored as upstream
//! PascalCase JSON (protobuf round-trip helpers are also available). Corrupt blobs fail
//! closed instead of resetting. `TimeLimitConfig`
//! intersections and `_iTimeCtrlId` segmented schedules are not read; rows with those
//! fields are treated as unscheduled (closed) rather than falling back to invented windows.
//! The upstream `DailyActivityCustomConfig` early-week rotation is honored for weekly
//! `_kDay`/`_kTime` rows when `_iIsCustome` is set.
//!
//! Existing `lib.rs` wiring is sufficient without edits: its 32700 branch calls
//! `campfire_manual_interaction_applies` then `guild_campfire_manual_interact_at`; despite
//! the legacy names these now dispatch seeds/fire/host as well as manuals. Stage AOI,
//! action 34 and performance expiry run inside the existing campfire tick. Login/Loaded
//! full dynamic-actor resync is provided by `guild_campfire_resync_session_at`; its
//! login/Loaded/reconnect call sites remain open because that hook is outside this file.
//! Action 34 and Live Coal relogs restore only explicitly persisted buff credentials;
//! legacy stage/seed counters alone are not sufficient evidence and fail closed.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use prost::Message;
use rand::seq::SliceRandom;
use rand::Rng;
use ro3_data::{int, int_value, GameData, SpawnPoint, WorldData, WorldNpc, WorldNpcKind};
use ro3_db::{GuildCampfireStore, ItemRow};
use ro3_proto::romsg::{
    AoIViewChangeData, CampFirePlayerInfo, CreateMonsterFruitInfo, EntityBase, GetGuildCampFireReq,
    GetGuildCampFireRsp, GuildCampFireAddAccelerantReq, GuildCampFireAddAccelerantRsp,
    GuildCampFireBossDeadNotify, GuildCampFireCreateMonsterFruitNotify, GuildCampFireFinishNotify,
    GuildCampFireHurrayNotify, GuildCampFireHurrayType, GuildCampFireLuckyPlayerInfo,
    GuildCampFireLuckyPlayerNotify, GuildCampFireShowInfo, GuildCampFireShowType,
    GuildCampFireStageInfo, InteractChangeNtf, InteractInfo, NpcInteractionReq, NpcInteractionRsp,
    NullArg, Vec3,
};
use serde_json::Value;
use tracing::warn;

use crate::{
    LoopState, RoleInWorld, ERROR_FEATURE_UNAVAILABLE, ERROR_NOT_IN_GUILD, ERROR_PARAMETER,
    ERROR_UNKNOWN,
};

/// `MG_Define.proto`: TT_GUILD_CAMPFIRE_LUCKYPLAYER_NOTIFY (83240).
pub(crate) const MSG_GUILD_CAMPFIRE_LUCKY: u32 = 83240;
/// `MG_Define.proto`: TT_GUILD_CAMPFIRE_STAGECHANGE_NOTIFY (83241).
pub(crate) const MSG_GUILD_CAMPFIRE_STAGE: u32 = 83241;
/// `MG_Define.proto`: TT_GUILD_CAMPFIRE_INFO (83242).
pub(crate) const MSG_GUILD_CAMPFIRE_INFO: u32 = 83242;
/// `MG_Define.proto`: TT_GUILD_CAMPFIRE_ADD_ACCELERANT (83243).
pub(crate) const MSG_GUILD_CAMPFIRE_ACCELERANT: u32 = 83243;
/// `MG_Define.proto`: TT_GUILD_CAMPFIRE_PLAYERINFO (83244).
pub(crate) const MSG_GUILD_CAMPFIRE_PLAYER_INFO: u32 = 83244;
/// `MG_Define.proto`: TT_GUILD_CAMPFIRE_CREATE_MONSTERFRUIT (83245).
pub(crate) const MSG_GUILD_CAMPFIRE_FRUIT: u32 = 83245;
/// `MG_Define.proto`: TT_GUILD_CAMPFIRE_HURRAY (83246).
pub(crate) const MSG_GUILD_CAMPFIRE_HURRAY: u32 = 83246;
/// `MG_Define.proto`: TT_GUILD_CAMPFIRE_BOSSDEADNOTIFY (83247).
pub(crate) const MSG_GUILD_CAMPFIRE_BOSS_DEAD: u32 = 83247;
/// `MG_Define.proto`: TT_GUILD_CAMPFIRE_FINISH (83248).
pub(crate) const MSG_GUILD_CAMPFIRE_FINISH: u32 = 83248;

pub(crate) const CAMPFIRE_ACTIVITY_ID: i64 = 116;
pub(crate) const CAMPFIRE_FUNCTION_ID: i64 = 1321;
pub(crate) const CAMPFIRE_DEFAULT_SCENE: i64 = 4000101;
pub(crate) const CAMPFIRE_FIRE_POINT_ID: i64 = 413;
pub(crate) const CAMPFIRE_BOWL_POINT_ID: i64 = 414;
pub(crate) const CAMPFIRE_HOST_POINT_ID: i64 = 415;
pub(crate) const CAMPFIRE_FIRE_GROUP_ID: i64 = 414;
pub(crate) const CAMPFIRE_FIRE_NPC: i64 = 7_020_004;
pub(crate) const CAMPFIRE_BOWL_NPC: i64 = 7_020_007;
pub(crate) const CAMPFIRE_HOST_NPC: i64 = 7_020_006;
pub(crate) const CAMPFIRE_FIRE_INTERACTION: i64 = 41_002_101;
pub(crate) const CAMPFIRE_HOST_INTERACTION: i64 = 70_200_061;
pub(crate) const CAMPFIRE_SEED_NPC_BASE: i64 = 7_020_001;
pub(crate) const CAMPFIRE_SEED_POINT_BASE: i32 = 1001;
pub(crate) const CAMPFIRE_SEED_INTERACTION_BASE: i64 = 41_002_104;
pub(crate) const CAMPFIRE_CARRY_GROUP: i64 = 70_200;
pub(crate) const CAMPFIRE_SEED_REACH: f32 = 3.2;
pub(crate) const CAMPFIRE_HOST_REACH_ALLOWANCE: f32 = 0.5;
pub(crate) const CAMPFIRE_BUFF_DRAW_ACTION: i64 = 34;
pub(crate) const CAMPFIRE_DEFAULT_MAX_SEEDS: i64 = 20;
pub(crate) const CAMPFIRE_MAX_SEEDS_LIMIT: i64 = 20;
pub(crate) const MSG_INTERACT_CHANGE_NTF: u32 = 32702;
pub(crate) const CAMPFIRE_FIRE_UID_PREFIX: i64 = 1_i64 << 48;
pub(crate) const CAMPFIRE_FIRE_REACH: f32 = 10.0;
pub(crate) const OVER_STAGE: i64 = i32::MAX as i64;
pub(crate) const STAGE_START_ACTION: i64 = 0;
pub(crate) const STAGE_END_ACTION: i64 = 19;
#[allow(dead_code)]
pub(crate) const SPAWN_NPC_ACTION: i64 = 1;
pub(crate) const PRIZE_DRAW_ACTION: i64 = 5;
pub(crate) const KILL_AWARD_ACTION: i64 = 6;
pub(crate) const BLESSING_ACTION: i64 = 7;
pub(crate) const BOSS_REPLACE_ACTION: i64 = 15;
pub(crate) const FRUIT_ACTION: i64 = 25;
pub(crate) const MONSTER_DEATH_TRIGGER: i64 = 1;
pub(crate) const CAMPFIRE_SHOW_STAGE_MIN: i64 = 2;
pub(crate) const CAMPFIRE_SHOW_STAGE_MAX: i64 = 4;
pub(crate) const CAMPFIRE_FRUIT_GROUP_ID: i64 = 22;
pub(crate) const CAMPFIRE_BOSS_NPC: i64 = 7_020_012;
pub(crate) const CAMPFIRE_MANUAL_NPC: i64 = 7_020_027;
pub(crate) const CAMPFIRE_MANUAL_INTERACTION: i64 = 41_002_109;
pub(crate) const CAMPFIRE_MANUAL_POINT_BASE: i32 = 2001;
pub(crate) const CAMPFIRE_MANUAL_POINT_COUNT: i32 = 1000;
pub(crate) const CAMPFIRE_MANUAL_LIFE_SECONDS: i64 = 30;
pub(crate) const CAMPFIRE_MANUAL_REACH: f32 = 4.5;
pub(crate) const CAMPFIRE_DEFAULT_HENSHIN_TIMEOUT_SECS: i64 = 1200;

pub(crate) const ERROR_NPC_MISSING: i32 = 801;
pub(crate) const ERROR_NPC_TOO_FAR: i32 = 804;
pub(crate) const ERROR_NPC_PARAMETER: i32 = 806;
pub(crate) const ERROR_REWARD_MISSING: i32 = 2061;
pub(crate) const ERROR_REWARD_CLAIMED: i32 = 2062;

/// `DateOnly.DayNumber` at Unix epoch (1970-01-01), matching `ActivityClock.Day`.
const UNIX_EPOCH_DAY_NUMBER: i64 = 719_162;

/// Upstream `CampFireAffixNewConfig` stage table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CampfireTimeline {
    phase_starts_ms: BTreeMap<i64, i64>,
    pub event_length_ms: i64,
}

impl CampfireTimeline {
    pub(crate) fn from_data(data: &GameData) -> Self {
        let mut rows = data
            .table("CampFireAffixNewConfig")
            .values()
            .collect::<Vec<_>>();
        rows.sort_by_key(|row| int(row, "_iId"));
        let mut phase_starts_ms = BTreeMap::new();
        let mut end_delay_ms = 0_i64;
        for row in rows {
            match int(row, "_iActionType") {
                STAGE_START_ACTION => {
                    phase_starts_ms.insert(int(row, "_iPhase"), int(row, "_iDelayTime"));
                }
                STAGE_END_ACTION => {
                    // Upstream takes the End row's delay (LastOrDefault in table order).
                    end_delay_ms = int(row, "_iDelayTime");
                }
                _ => {}
            }
        }
        let max_start = phase_starts_ms.values().copied().max().unwrap_or(0);
        Self {
            event_length_ms: max_start.saturating_add(end_delay_ms),
            phase_starts_ms,
        }
    }

    pub(crate) fn phase_start_ms(&self, phase: i64) -> i64 {
        self.phase_starts_ms.get(&phase).copied().unwrap_or(0)
    }

    /// Upstream `CurrentStage`: latest StageStart whose delay is at or before elapsed ms,
    /// `Over` before the start (`elapsed < 0`) or at/after the event length.
    pub(crate) fn current_stage(&self, start_time_secs: i64, now_secs: i64) -> i64 {
        let elapsed_ms = now_secs
            .saturating_sub(start_time_secs)
            .saturating_mul(1_000);
        if elapsed_ms < 0 || elapsed_ms >= self.event_length_ms {
            return OVER_STAGE;
        }
        let mut best: Option<(i64, i64)> = None;
        for (&phase, &delay) in &self.phase_starts_ms {
            if delay <= elapsed_ms
                && best.is_none_or(|(best_delay, best_phase)| {
                    (delay, phase) >= (best_delay, best_phase)
                })
            {
                best = Some((delay, phase));
            }
        }
        best.map(|(_, phase)| phase).unwrap_or(0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ActivityWindow {
    pub start: i64,
    pub end: i64,
}

impl ActivityWindow {
    pub(crate) fn contains(&self, seconds: i64) -> bool {
        self.start <= seconds && seconds < self.end
    }
}

fn local_day(seconds: i64, offset_seconds: i64) -> i64 {
    seconds.saturating_add(offset_seconds).div_euclid(86_400)
}

/// Upstream `ActivityClock.Day`: local civil day number (`DateOnly.DayNumber`).
pub(crate) fn activity_day(seconds: i64, offset_seconds: i64) -> i64 {
    local_day(seconds, offset_seconds) + UNIX_EPOCH_DAY_NUMBER
}

fn weekday(day: i64) -> i64 {
    // 1970-01-01 was Thursday (4), Monday = 1.
    (day + 3).rem_euclid(7) + 1
}

fn monday(day: i64) -> i64 {
    day - (weekday(day) - 1)
}

fn hhmm_minutes(value: i64) -> i64 {
    (value / 100) * 60 + value % 100
}

fn at_local_day(day: i64, start: i64, end: i64, offset_seconds: i64) -> ActivityWindow {
    let begin_minutes = hhmm_minutes(start);
    let mut finish_minutes = hhmm_minutes(end);
    if finish_minutes <= begin_minutes {
        finish_minutes += 24 * 60;
    }
    let day_start = day * 86_400 - offset_seconds;
    ActivityWindow {
        start: day_start + begin_minutes * 60,
        end: day_start + finish_minutes * 60,
    }
}

fn custom_week_selected<'a>(
    data: &'a GameData,
    row: &Value,
    day: i64,
    offset_seconds: i64,
    server_open_secs: i64,
) -> Option<&'a Value> {
    if int(row, "_iIsCustome") == 0 {
        return None;
    }
    let opening_day = local_day(server_open_secs, offset_seconds);
    let first_monday = monday(opening_day);
    let diff = monday(day) - first_monday;
    let week = if diff <= 0 { 1 } else { diff / 7 + 1 }.max(1);
    let flag = match weekday(opening_day) {
        1 => "_iIsMonday",
        2 => "_iIsTuesday",
        3 => "_iIsWednesday",
        4 => "_iIsThursday",
        5 => "_iIsFriday",
        6 => "_iIsSaturday",
        _ => "_iIsSunday",
    };
    data.table("DailyActivityCustomConfig")
        .values()
        .find(|custom| int(custom, "_iOpenedWeek") == week && int(custom, flag) == 1)
}

fn windows_for_day(
    data: &GameData,
    row: &Value,
    activity_id: i64,
    day: i64,
    offset_seconds: i64,
    server_open_secs: i64,
) -> Vec<ActivityWindow> {
    if let Some(selected) = custom_week_selected(data, row, day, offset_seconds, server_open_secs) {
        let mut windows = Vec::new();
        if let Some(items) = selected
            .get("_kWeeklyOpenActivity")
            .and_then(Value::as_array)
        {
            for item in items {
                let Some(entry) = item.as_array() else {
                    continue;
                };
                if entry.len() < 4
                    || int_value(&entry[0]) != Some(weekday(day))
                    || int_value(&entry[1]) != Some(activity_id)
                {
                    continue;
                }
                let start = int_value(&entry[2]).unwrap_or(0);
                let end = int_value(&entry[3]).unwrap_or(0);
                windows.push(at_local_day(day, start, end, offset_seconds));
            }
        }
        return windows;
    }
    if int(row, "_iTimeCtrlId") > 0 || int(row, "_iTimeLimitId") > 0 {
        // Fail-closed: segmented TimeLimitConfig chains are not ported here.
        return Vec::new();
    }
    let Some(days) = row.get("_kDay").and_then(Value::as_array) else {
        return Vec::new();
    };
    let Some(times) = row.get("_kTime").and_then(Value::as_array) else {
        return Vec::new();
    };
    if times.len() < 2 {
        return Vec::new();
    }
    let start = int_value(&times[0]).unwrap_or(0);
    let end = int_value(&times[1]).unwrap_or(0);
    let today = weekday(day);
    let mut windows = Vec::new();
    for entry in days {
        let Some(value) = int_value(entry) else {
            continue;
        };
        // LC_DailyActivityHelper.GetActivityWeeklyTimeList modulo-7 normalization.
        if ((value - 1).rem_euclid(7)) + 1 == today {
            windows.push(at_local_day(day, start, end, offset_seconds));
        }
    }
    windows
}

/// Upstream `TimedTodoSchedule.CurrentOrNext` for the weekly/custom path: earliest
/// unfinished occurrence at or after `now_secs`. Missing rows return `None` (fail-closed).
pub(crate) fn current_or_next_window(
    data: &GameData,
    activity_id: i64,
    offset_seconds: i64,
    server_open_secs: i64,
    now_secs: i64,
) -> Option<ActivityWindow> {
    let row = data.row("DailyActivityConfig", activity_id)?;
    let today = local_day(now_secs, offset_seconds);
    let mut nearest: Option<ActivityWindow> = None;
    for day in (today - 1)..=(today + 2) {
        for window in windows_for_day(
            data,
            row,
            activity_id,
            day,
            offset_seconds,
            server_open_secs,
        ) {
            if window.start < window.end
                && window.end > now_secs
                && nearest.is_none_or(|current| window.start < current.start)
            {
                nearest = Some(window);
            }
        }
    }
    nearest
}

pub(crate) fn schedule_is_open(
    data: &GameData,
    offset_seconds: i64,
    server_open_secs: i64,
    now_secs: i64,
) -> bool {
    current_or_next_window(
        data,
        CAMPFIRE_ACTIVITY_ID,
        offset_seconds,
        server_open_secs,
        now_secs,
    )
    .is_some_and(|window| window.contains(now_secs))
}

/// Upstream `StartTime`: the open occurrence's start, otherwise the local day's 20:00.
pub(crate) fn activity_start_time(
    data: &GameData,
    offset_seconds: i64,
    server_open_secs: i64,
    now_secs: i64,
) -> i64 {
    if let Some(window) = current_or_next_window(
        data,
        CAMPFIRE_ACTIVITY_ID,
        offset_seconds,
        server_open_secs,
        now_secs,
    ) {
        if window.contains(now_secs) {
            return window.start;
        }
    }
    let today = local_day(now_secs, offset_seconds);
    today * 86_400 - offset_seconds + 20 * 3_600
}

/// `DailyActivityConfig[116]._iiLv`; a missing row means eligibility is closed.
pub(crate) fn campfire_level_requirement(data: &GameData) -> Option<i64> {
    data.row("DailyActivityConfig", CAMPFIRE_ACTIVITY_ID)
        .map(|row| int(row, "_iiLv"))
}

fn param_i64(data: &GameData, key: &str, fallback: i64) -> i64 {
    data.table("PublicParamConfig")
        .get(key)
        .map(|value| value.get("_kValue").unwrap_or(value))
        .and_then(int_value)
        .unwrap_or(fallback)
}

/// `CampFireAffixNewConfig` rows in stable `_iId` order (the emulator table is a HashMap).
fn campfire_action_rows(data: &GameData) -> Vec<&Value> {
    let mut rows = data
        .table("CampFireAffixNewConfig")
        .values()
        .collect::<Vec<_>>();
    rows.sort_by_key(|row| int(row, "_iId"));
    rows
}

fn campfire_action_params(row: &Value) -> Option<&Vec<Value>> {
    row.get("_iActionParams").and_then(Value::as_array)
}

fn nested_first(params: &[Value], index: usize) -> Option<i64> {
    params.get(index)?.as_array()?.first().and_then(int_value)
}

/// `CampFireBonus` row of one transformation buff (`GuildCampfireService.Bonus.cs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CampfireBonusRow {
    pub config_id: i64,
    pub buff_id: i64,
    pub type_id: i64,
    first_group: i64,
    first_show: i64,
    second_group: i64,
    second_show: i64,
    third_group: i64,
    third_show: i64,
}

impl CampfireBonusRow {
    fn from_row(config_id: i64, row: &Value) -> Self {
        let buff_id = {
            let value = int(row, "_iBuffid");
            if value > 0 {
                value
            } else {
                config_id
            }
        };
        Self {
            config_id,
            buff_id,
            type_id: int(row, "_iTypeid"),
            first_group: int(row, "_iBonusLevelFirst"),
            first_show: int(row, "_iBonusFirstShow"),
            second_group: int(row, "_iBonusLevelSecond"),
            second_show: int(row, "_iBonusSecondShow"),
            third_group: int(row, "_iBonusLevelThird"),
            third_show: int(row, "_iBonusThirdShow"),
        }
    }

    /// Upstream `CampFireBonus.Prize(level)`: award group and shown value.
    pub(crate) fn prize(&self, level: i64) -> (i64, i64) {
        match level {
            1 => (self.first_group, self.first_show),
            2 => (self.second_group, self.second_show),
            3 => (self.third_group, self.third_show),
            _ => (0, 0),
        }
    }
}

pub(crate) fn campfire_bonus_row(data: &GameData, config_id: i64) -> Option<CampfireBonusRow> {
    data.row("CampFireBonus", config_id)
        .map(|row| CampfireBonusRow::from_row(config_id, row))
}

/// `TransformOf`: the first buff a role carries whose config is a `CampFireBonus` row.
pub(crate) fn campfire_transform_of(
    data: &GameData,
    role: &RoleInWorld,
) -> Option<CampfireBonusRow> {
    role.buffs
        .iter()
        .find_map(|buff| campfire_bonus_row(data, i64::from(buff.config_id)))
}

/// Upstream `HenshinType` mapped through the transform buff's `CampFireBonus._iTypeid`.
pub(crate) fn campfire_henshin_type_id(
    data: &GameData,
    guild_id: i64,
    stage: i64,
    day: i64,
) -> i64 {
    let index = campfire_henshin_type(data, guild_id, stage, day);
    if index <= 0 {
        return 0;
    }
    let buffs = campfire_transform_buffs(data);
    let Some(buff_id) = buffs.get((index - 1) as usize).copied() else {
        return 0;
    };
    campfire_bonus_row(data, buff_id)
        .map(|row| row.type_id)
        .unwrap_or(0)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CampfirePrizeDraw {
    pub level: i64,
    pub group: i64,
    pub bands: Vec<(i64, i64, i64)>,
    pub delay_ms: i64,
}

/// Action 5 of a draw stage: `[[2], [level], [group], [min, max, winners]...]`.
pub(crate) fn campfire_prize_draw(data: &GameData, stage: i64) -> Option<CampfirePrizeDraw> {
    let row = campfire_action_rows(data).into_iter().find(|row| {
        int(row, "_iPhase") == stage && int(row, "_iActionType") == PRIZE_DRAW_ACTION
    })?;
    let params = campfire_action_params(row)?;
    if params.len() < 3 {
        return None;
    }
    let level = nested_first(params, 1)?;
    let group = nested_first(params, 2)?;
    let bands = params[3..]
        .iter()
        .filter_map(|band| {
            let band = band.as_array()?;
            if band.len() != 3 {
                return None;
            }
            Some((
                int_value(&band[0])?,
                int_value(&band[1])?,
                int_value(&band[2])?,
            ))
        })
        .collect();
    Some(CampfirePrizeDraw {
        level,
        group,
        bands,
        delay_ms: int(row, "_iDelayTime"),
    })
}

/// Upstream `PrizeDue`: the draw's `_iDelayTime` after its phase starts.
pub(crate) fn campfire_prize_due(
    timeline: &CampfireTimeline,
    draw: &CampfirePrizeDraw,
    stage: i64,
    start_secs: i64,
    now_secs: i64,
) -> bool {
    let due = start_secs
        .saturating_add(timeline.phase_start_ms(stage).saturating_add(draw.delay_ms) / 1_000);
    now_secs >= due
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CampfireBlessing {
    pub group: i64,
    pub delay_ms: i64,
    pub interval_ms: i64,
    pub trigger_time: i64,
}

/// Action 7 (phase 0, whole event): `[[2], [award group]]`, delay/interval/trigger.
pub(crate) fn campfire_blessing(data: &GameData) -> Option<CampfireBlessing> {
    let row = campfire_action_rows(data)
        .into_iter()
        .find(|row| int(row, "_iActionType") == BLESSING_ACTION)?;
    let params = campfire_action_params(row)?;
    if params.len() < 2 {
        return None;
    }
    let group = nested_first(params, 1)?;
    Some(CampfireBlessing {
        group,
        delay_ms: int(row, "_iDelayTime"),
        interval_ms: int(row, "_iInterval"),
        trigger_time: int(row, "_iTriggerTime"),
    })
}

pub(crate) fn campfire_blessing_limit(data: &GameData) -> i32 {
    param_i64(data, "CampfireBubbleRewardLimit", 0).clamp(0, i64::from(i32::MAX)) as i32
}

/// Upstream `BlessingTick`: 1 at `_iDelayTime`, one more each `_iInterval`, capped to
/// `max(1, _iTriggerTime)`; 0 before the delay.
pub(crate) fn campfire_blessing_tick(
    row: &CampfireBlessing,
    start_secs: i64,
    now_secs: i64,
) -> i64 {
    let elapsed = now_secs
        .saturating_sub(start_secs)
        .saturating_mul(1_000)
        .saturating_sub(row.delay_ms);
    if elapsed < 0 {
        return 0;
    }
    let tick = if row.interval_ms > 0 {
        elapsed / row.interval_ms + 1
    } else {
        1
    };
    tick.min(row.trigger_time.max(1))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CampfireFruitPlan {
    pub template_id: i64,
    pub count: i64,
}

/// Action 25: `[[22], [template], [count]]` gated by `NPCConfig` and group 22.
pub(crate) fn campfire_fruit_plan(data: &GameData, stage: i64) -> Option<CampfireFruitPlan> {
    let row = campfire_action_rows(data)
        .into_iter()
        .find(|row| int(row, "_iPhase") == stage && int(row, "_iActionType") == FRUIT_ACTION)?;
    let params = campfire_action_params(row)?;
    if params.len() < 3 || nested_first(params, 0) != Some(CAMPFIRE_FRUIT_GROUP_ID) {
        return None;
    }
    let template_id = nested_first(params, 1)?;
    let count = nested_first(params, 2)?;
    if template_id <= 0 || count <= 0 || data.row("NPCConfig", template_id).is_none() {
        return None;
    }
    Some(CampfireFruitPlan { template_id, count })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CampfireFruitSchedule {
    pub interval_ms: i64,
    pub waves: i64,
}

pub(crate) fn campfire_fruit_schedule(
    data: &GameData,
    stage: i64,
) -> Option<CampfireFruitSchedule> {
    let row = campfire_action_rows(data)
        .into_iter()
        .find(|row| int(row, "_iPhase") == stage && int(row, "_iActionType") == FRUIT_ACTION)?;
    let interval_ms = int(row, "_iInterval");
    if interval_ms <= 0 {
        return None;
    }
    Some(CampfireFruitSchedule {
        interval_ms,
        waves: int(row, "_iTriggerTime").clamp(1, i64::from(i32::MAX)),
    })
}

/// Upstream `FruitWaveDue`: 0 at the phase start, one per interval, -1 when outside.
pub(crate) fn campfire_fruit_wave_due(
    data: &GameData,
    stage: i64,
    start_secs: i64,
    now_secs: i64,
) -> i64 {
    let Some(schedule) = campfire_fruit_schedule(data, stage) else {
        return -1;
    };
    let phase = CampfireTimeline::from_data(data).phase_start_ms(stage);
    let elapsed = now_secs
        .saturating_sub(start_secs)
        .saturating_mul(1_000)
        .saturating_sub(phase);
    if elapsed < 0 {
        return -1;
    }
    let wave = elapsed / schedule.interval_ms;
    if wave < schedule.waves {
        wave
    } else {
        -1
    }
}

/// Action 6 monster-death award: `_iParams` `[chance, npc]` and `[[group], ...]`.
pub(crate) fn campfire_kill_award(data: &GameData, stage: i64, npc_id: i64, roll: i64) -> i64 {
    let Some(row) = campfire_action_rows(data).into_iter().find(|row| {
        if int(row, "_iPhase") != stage
            || int(row, "_iActionType") != KILL_AWARD_ACTION
            || int(row, "_iTriggerType") != MONSTER_DEATH_TRIGGER
        {
            return false;
        }
        row.get("_iParams")
            .and_then(Value::as_array)
            .is_some_and(|params| params.len() >= 2 && int_value(&params[1]) == Some(npc_id))
    }) else {
        return 0;
    };
    let Some(params) = row.get("_iParams").and_then(Value::as_array) else {
        return 0;
    };
    let Some(chance) = params.first().and_then(int_value) else {
        return 0;
    };
    if roll >= chance {
        return 0;
    }
    let Some(action_params) = campfire_action_params(row) else {
        return 0;
    };
    nested_first(action_params, 0)
        .filter(|group| *group > 0)
        .unwrap_or(0)
}

pub(crate) fn campfire_boss_stage(data: &GameData) -> i64 {
    param_i64(data, "CampfireFireBossStage", 4)
}

/// Action 15 replaces the fire-side actor with the configured boss (upstream 7020012).
pub(crate) fn campfire_boss_npc(data: &GameData) -> Option<i64> {
    let exists = campfire_action_rows(data).into_iter().any(|row| {
        if int(row, "_iActionType") != BOSS_REPLACE_ACTION {
            return false;
        }
        campfire_action_params(row).is_some_and(|params| {
            params
                .get(1)
                .and_then(Value::as_array)
                .and_then(|values| values.first())
                .and_then(int_value)
                == Some(CAMPFIRE_BOSS_NPC)
        })
    });
    exists.then_some(CAMPFIRE_BOSS_NPC)
}

pub(crate) fn campfire_manual_lifetime_secs(data: &GameData) -> i64 {
    param_i64(
        data,
        "CampfireHenshinTimeout",
        CAMPFIRE_DEFAULT_HENSHIN_TIMEOUT_SECS,
    )
}

pub(crate) fn campfire_max_seeds(data: &GameData) -> i64 {
    param_i64(data, "CampfireMaxSeedNum", CAMPFIRE_DEFAULT_MAX_SEEDS)
        .clamp(1, CAMPFIRE_MAX_SEEDS_LIMIT)
}

/// Upstream `PhaseOneSpawnFace`: phase 1 action 1 `[[slot],[npc],[count],[chance],[face]]`.
fn campfire_spawn_face(data: &GameData, npc_id: i64) -> Option<f32> {
    let row = campfire_action_rows(data).into_iter().find(|row| {
        int(row, "_iPhase") == 1
            && int(row, "_iActionType") == SPAWN_NPC_ACTION
            && campfire_action_params(row).is_some_and(|params| {
                params
                    .get(1)
                    .and_then(Value::as_array)
                    .and_then(|values| values.first())
                    .and_then(int_value)
                    == Some(npc_id)
            })
    })?;
    campfire_action_params(row)?
        .get(4)
        .and_then(Value::as_array)
        .and_then(|values| values.first())
        .and_then(Value::as_f64)
        .map(|value| value as f32)
        .filter(|value| value.is_finite())
}

/// Upstream `SeedAt`: templates 7020001..3 and authored group-22 points with a 1 m offset.
fn campfire_seed_at(maps: &WorldData, scene: i64, point_id: i32) -> Option<(i64, [f32; 3])> {
    let data = maps.data();
    let index = i64::from(point_id - CAMPFIRE_SEED_POINT_BASE);
    if index < 0 || index >= campfire_max_seeds(data) {
        return None;
    }
    let map = maps.map(scene);
    let group = map
        .spawn_groups
        .iter()
        .find(|group| i64::from(group.id) == CAMPFIRE_FRUIT_GROUP_ID)?;
    let mut points = group.points.clone();
    points.sort_by_key(|point| point.id);
    let source = *points.get((index as usize) % points.len())?;
    let angle = index as f32 * 2.399_963_2_f32;
    let radius = if (index as usize) < points.len() {
        0.0
    } else {
        1.0
    };
    Some((
        CAMPFIRE_SEED_NPC_BASE + index % 3,
        [
            source.x + radius * angle.cos(),
            source.y,
            source.z + radius * angle.sin(),
        ],
    ))
}

fn campfire_seed_interaction(point_id: i32) -> i64 {
    CAMPFIRE_SEED_INTERACTION_BASE + i64::from((point_id - CAMPFIRE_SEED_POINT_BASE).rem_euclid(3))
}

/// The upstream host offset is explicitly inferred because CampFirePosition is empty;
/// navigation height is sampled when the authored map provides it.
fn campfire_host_point(maps: &WorldData, scene: i64, fire: [f32; 3]) -> [f32; 3] {
    let x = fire[0] + 4.0;
    let z = fire[2] + 3.0;
    let mut y = fire[1];
    if let Some(nav) = &maps.map(scene).nav {
        let mut best = f32::INFINITY;
        for (_, height) in nav.layers(x, z) {
            let distance = (height - fire[1]).abs();
            if distance < best {
                best = distance;
                y = height;
            }
        }
    }
    [x, y, z]
}

fn campfire_host_reach(data: &GameData) -> f32 {
    data.row("NPCConfig", CAMPFIRE_HOST_NPC)
        .map(|row| int(row, "_iInteractDistance"))
        .filter(|distance| *distance > 0)
        .unwrap_or(3) as f32
        + CAMPFIRE_HOST_REACH_ALLOWANCE
}

fn campfire_carry_buff(
    data: &GameData,
    role: &RoleInWorld,
    now_ms: u64,
) -> Option<crate::ActiveBuff> {
    role.buffs
        .iter()
        .find(|buff| {
            buff.expire_ms > now_ms
                && data
                    .row("BuffConfig", i64::from(buff.config_id))
                    .is_some_and(|row| int(row, "_iBuffID") == CAMPFIRE_CARRY_GROUP)
        })
        .cloned()
}

/// Action 34's inferred single draw: the first nested selector is skipped, remaining
/// BuffConfig ids form an equal-weight pool. Empty/malformed pools fail closed.
pub(crate) fn campfire_buff_draw(data: &GameData, stage: i64) -> Option<Vec<i64>> {
    let row = campfire_action_rows(data).into_iter().find(|row| {
        int(row, "_iPhase") == stage && int(row, "_iActionType") == CAMPFIRE_BUFF_DRAW_ACTION
    })?;
    let params = campfire_action_params(row)?;
    nested_first(params, 0)?;
    let buffs = params[1..]
        .iter()
        .filter_map(|entry| {
            entry
                .as_array()
                .and_then(|values| values.first())
                .and_then(int_value)
        })
        .filter(|id| {
            *id > 0
                && i32::try_from(*id).is_ok()
                && data
                    .row("BuffConfig", *id)
                    .is_some_and(|row| int(row, "_iBuffID") > 0)
        })
        .collect::<Vec<_>>();
    (!buffs.is_empty()).then_some(buffs)
}

fn campfire_room_uid(instance_id: i64, point: i32) -> i64 {
    CAMPFIRE_FIRE_UID_PREFIX | ((instance_id & 0x00FF_FFFF) << 12) | i64::from(point & 0xFFF)
}

#[allow(dead_code)]
fn campfire_uid_point(instance_id: i64, uid: i64) -> Option<i32> {
    if (uid & !0xFFF) != campfire_room_uid(instance_id, 0) {
        return None;
    }
    let point = (uid & 0xFFF) as i32;
    (point != 0).then_some(point)
}

fn campfire_manual_point(uid: i64) -> bool {
    let point = (uid & 0xFFF) as i32;
    (CAMPFIRE_MANUAL_POINT_BASE..CAMPFIRE_MANUAL_POINT_BASE + CAMPFIRE_MANUAL_POINT_COUNT)
        .contains(&point)
}

/// Upstream `TransformBuffs`: SkillConfig `CampfireHenshinSkill._kBuff1` first column
/// filtered by a `CampFireBonus` row and sorted ascending.
pub(crate) fn campfire_transform_buffs(data: &GameData) -> Vec<i64> {
    let skill_id = param_i64(data, "CampfireHenshinSkill", 5_701_501);
    let Some(row) = data.row("SkillConfig", skill_id) else {
        return Vec::new();
    };
    let Some(buffs) = row.get("_kBuff1").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut ids = buffs
        .iter()
        .filter_map(|entry| {
            entry
                .as_array()
                .and_then(|values| values.first())
                .and_then(int_value)
        })
        .filter(|id| *id > 0 && data.row("CampFireBonus", *id).is_some())
        .collect::<Vec<_>>();
    ids.sort_unstable();
    ids
}

pub(crate) fn campfire_henshin_type(data: &GameData, guild_id: i64, stage: i64, day: i64) -> i64 {
    let types = campfire_transform_buffs(data).len() as i64;
    if types == 0 || !(CAMPFIRE_SHOW_STAGE_MIN..=CAMPFIRE_SHOW_STAGE_MAX).contains(&stage) {
        return 0;
    }
    (guild_id.saturating_add(day).saturating_add(stage * 7)).rem_euclid(types) + 1
}

pub(crate) fn campfire_show_list(data: &GameData) -> Vec<i64> {
    let mut shows = data
        .table("CampFireShow")
        .values()
        .map(|row| int(row, "_iShowId"))
        .filter(|id| *id > 0)
        .collect::<Vec<_>>();
    shows.sort_unstable();
    shows.dedup();
    shows
}

/// Upstream `Show`: stable equal-weight pick per guild/day/stage.
pub(crate) fn campfire_show(data: &GameData, guild_id: i64, stage: i64, day: i64) -> i64 {
    let shows = campfire_show_list(data);
    if shows.is_empty() {
        return 0;
    }
    let index = (guild_id.saturating_add(day).saturating_add(stage)).rem_euclid(shows.len() as i64);
    shows[index as usize]
}

/// Upstream `MaxExp`: highest `CampFireLevel._iExp`, default 300.
pub(crate) fn campfire_max_exp(data: &GameData) -> i64 {
    data.table("CampFireLevel")
        .values()
        .map(|row| int(row, "_iExp"))
        .max()
        .unwrap_or(300)
}

/// Upstream `Uid(room, 413)`.
pub(crate) fn campfire_fire_uid(instance_id: i64) -> i64 {
    CAMPFIRE_FIRE_UID_PREFIX
        | ((instance_id & 0x00FF_FFFF) << 12)
        | (CAMPFIRE_FIRE_POINT_ID & 0xFFF)
}

fn find_scene_editor_script(data: &GameData, scene: i64) -> Option<String> {
    data.row("MapConfig", scene)
        .and_then(|row| row.get("_kResSceneEditorName"))
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
}

fn read_scene_editor(data: &GameData, name: &str) -> Option<Value> {
    let dir = data.root().join("sceneeditor");
    let exact = dir.join(format!("{name}.json"));
    let path = if exact.is_file() {
        exact
    } else {
        std::fs::read_dir(&dir)
            .ok()?
            .flatten()
            .map(|entry| entry.path())
            .find(|path| {
                path.file_name()
                    .and_then(|file| file.to_str())
                    .is_some_and(|file| file.eq_ignore_ascii_case(&format!("{name}.json")))
            })?
    };
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Upstream `FirePoint`: `DungeonGroups[414]` point `Id == 413` from the scene editor's
/// `m_kGroups` + `m_kMonsterSpawnPoints`.
pub(crate) fn campfire_fire_point(data: &GameData, scene: i64) -> Option<[f32; 3]> {
    let name = find_scene_editor_script(data, scene)?;
    let document = read_scene_editor(data, &name)?;
    let groups = document.get("m_kGroups")?.as_object()?;
    let points = document.get("m_kMonsterSpawnPoints")?.as_object()?;
    let group = groups.values().find(|group| {
        int(group, "Id") == CAMPFIRE_FIRE_GROUP_ID && group.get("itemIdList").is_some()
    })?;
    let ids = group.get("itemIdList")?.as_array()?;
    let point_id = ids
        .iter()
        .filter_map(int_value)
        .find(|id| *id == CAMPFIRE_FIRE_POINT_ID)?;
    let point_key = point_id.to_string();
    let point = points.get(&point_key)?;
    if int(point, "Id") != CAMPFIRE_FIRE_POINT_ID {
        return None;
    }
    let position = point.get("position")?;
    let x = position.get("x").and_then(Value::as_f64)? as f32;
    let y = position.get("y").and_then(Value::as_f64)? as f32;
    let z = position.get("z").and_then(Value::as_f64)? as f32;
    Some([x, y, z])
}

/// Upstream `FirePoint.Face` from the same authored scene-editor point.
fn campfire_fire_face(data: &GameData, scene: i64) -> f32 {
    let Some(name) = find_scene_editor_script(data, scene) else {
        return 0.0;
    };
    let Some(document) = read_scene_editor(data, &name) else {
        return 0.0;
    };
    document
        .get("m_kMonsterSpawnPoints")
        .and_then(Value::as_object)
        .and_then(|points| points.get(&CAMPFIRE_FIRE_POINT_ID.to_string()))
        .and_then(|point| point.get("direction"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0) as f32
}

fn within_horizontal_reach(pos: [f32; 3], target: [f32; 3], distance: f32) -> bool {
    let dx = pos[0] - target[0];
    let dz = pos[2] - target[2];
    dx * dx + dz * dz <= distance * distance
}

/// Durable action-34 result. `drawn_stages` alone cannot prove who won or which buff
/// was granted, so only these explicit records are eligible for relog restoration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct CampfireBuffAward {
    pub role_id: i64,
    pub buff_id: i64,
}

/// Upstream `GuildCampfireService.StateData` (the fields this server covers): per-day EXP,
/// collected seed points, fuel/delivered counts, drawn/prize stages, fruit kills, boss flag
/// and Party Blessing counts.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct GuildCampfireState {
    pub day: i64,
    pub exp: i64,
    #[serde(default)]
    pub seeds: HashMap<i64, HashSet<i32>>,
    pub fuel_count: HashMap<i64, i64>,
    #[serde(default)]
    pub drawn_stages: HashSet<i32>,
    pub boss_dead: bool,
    #[serde(default)]
    pub fruit_kills: HashMap<i32, i32>,
    #[serde(default)]
    pub prize_stages: HashSet<i32>,
    #[serde(default)]
    pub blessings: HashMap<i64, i32>,
    #[serde(default)]
    pub delivered: HashMap<i64, i32>,
    /// Explicit action-34 credentials, not inferred from `drawn_stages`.
    #[serde(default)]
    pub buff_awards: HashMap<i32, CampfireBuffAward>,
    /// Role -> exact Live Coal buff id. Seed history alone does not prove it is still held.
    #[serde(default)]
    pub carried_seed_buffs: HashMap<i64, i32>,
}

#[derive(Clone, PartialEq, prost::Message)]
struct CampfireSeedPointsProto {
    #[prost(int32, repeated, tag = "1")]
    points: Vec<i32>,
}

#[derive(Clone, PartialEq, prost::Message)]
struct CampfireBuffAwardProto {
    #[prost(int64, tag = "1")]
    role_id: i64,
    #[prost(int64, tag = "2")]
    buff_id: i64,
}

#[derive(Clone, PartialEq, prost::Message)]
struct GuildCampfireStateProto {
    #[prost(int64, tag = "1")]
    day: i64,
    #[prost(int64, tag = "2")]
    exp: i64,
    #[prost(btree_map = "int64, int64", tag = "3")]
    fuel_count: BTreeMap<i64, i64>,
    #[prost(bool, tag = "4")]
    boss_dead: bool,
    #[prost(btree_map = "int64, message", tag = "5")]
    seeds: BTreeMap<i64, CampfireSeedPointsProto>,
    #[prost(int32, repeated, tag = "6")]
    drawn_stages: Vec<i32>,
    #[prost(btree_map = "int32, int32", tag = "7")]
    fruit_kills: BTreeMap<i32, i32>,
    #[prost(int32, repeated, tag = "8")]
    prize_stages: Vec<i32>,
    #[prost(btree_map = "int64, int32", tag = "9")]
    blessings: BTreeMap<i64, i32>,
    #[prost(btree_map = "int64, int32", tag = "10")]
    delivered: BTreeMap<i64, i32>,
    #[prost(btree_map = "int32, message", tag = "11")]
    buff_awards: BTreeMap<i32, CampfireBuffAwardProto>,
    #[prost(btree_map = "int64, int32", tag = "12")]
    carried_seed_buffs: BTreeMap<i64, i32>,
}

impl GuildCampfireState {
    fn validate(&self) -> Result<(), &'static str> {
        if self.day < 0 {
            return Err("negative campfire day");
        }
        if self.exp < 0 {
            return Err("negative campfire exp");
        }
        if self
            .fuel_count
            .iter()
            .any(|(role_id, count)| *role_id <= 0 || *count < 0)
        {
            return Err("invalid campfire fuel count");
        }
        if self
            .seeds
            .iter()
            .any(|(role_id, points)| *role_id <= 0 || points.iter().any(|point| *point <= 0))
        {
            return Err("invalid campfire seeds");
        }
        if self.drawn_stages.iter().any(|stage| *stage <= 0)
            || self.prize_stages.iter().any(|stage| *stage <= 0)
            || self
                .fruit_kills
                .iter()
                .any(|(stage, count)| *stage <= 0 || *count < 0)
        {
            return Err("invalid campfire stage counters");
        }
        if self
            .blessings
            .iter()
            .chain(self.delivered.iter())
            .chain(self.carried_seed_buffs.iter())
            .any(|(role_id, count)| *role_id <= 0 || *count <= 0)
        {
            return Err("invalid campfire role counters");
        }
        if self.buff_awards.iter().any(|(stage, award)| {
            *stage <= 0
                || !self.drawn_stages.contains(stage)
                || award.role_id <= 0
                || award.buff_id <= 0
                || i32::try_from(award.buff_id).is_err()
        }) {
            return Err("invalid campfire buff awards");
        }
        Ok(())
    }

    /// Upstream `GuildCampfireService.StateData` JSON uses PascalCase field names. The
    /// original four fields stay required so a truncated/partial blob fails closed instead
    /// of becoming an empty state; the later StateData fields default when absent. Unknown
    /// upstream fields are ignored.
    pub(crate) fn decode_json(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        use serde::de::Error as _;
        let state: Self = serde_json::from_slice(bytes)?;
        state.validate().map_err(serde_json::Error::custom)?;
        Ok(state)
    }

    pub(crate) fn encode_json(&self) -> Result<Vec<u8>, serde_json::Error> {
        use serde::de::Error as _;
        self.validate().map_err(serde_json::Error::custom)?;
        serde_json::to_vec(self)
    }

    /// Canonical persisted codec (upstream JSON).
    #[allow(dead_code)]
    pub(crate) fn decode(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        Self::decode_json(bytes)
    }

    #[allow(dead_code)]
    pub(crate) fn encode(&self) -> Result<Vec<u8>, serde_json::Error> {
        self.encode_json()
    }

    #[allow(dead_code)]
    pub(crate) fn decode_proto(bytes: &[u8]) -> Result<Self, String> {
        let proto = GuildCampfireStateProto::decode(bytes).map_err(|error| error.to_string())?;
        let state = Self {
            day: proto.day,
            exp: proto.exp,
            seeds: proto
                .seeds
                .into_iter()
                .map(|(role, points)| (role, points.points.into_iter().collect()))
                .collect(),
            fuel_count: proto.fuel_count.into_iter().collect(),
            drawn_stages: proto.drawn_stages.into_iter().collect(),
            boss_dead: proto.boss_dead,
            fruit_kills: proto.fruit_kills.into_iter().collect(),
            prize_stages: proto.prize_stages.into_iter().collect(),
            blessings: proto.blessings.into_iter().collect(),
            delivered: proto.delivered.into_iter().collect(),
            buff_awards: proto
                .buff_awards
                .into_iter()
                .map(|(stage, award)| {
                    (
                        stage,
                        CampfireBuffAward {
                            role_id: award.role_id,
                            buff_id: award.buff_id,
                        },
                    )
                })
                .collect(),
            carried_seed_buffs: proto.carried_seed_buffs.into_iter().collect(),
        };
        state.validate().map_err(str::to_string)?;
        Ok(state)
    }

    #[allow(dead_code)]
    pub(crate) fn encode_proto(&self) -> Result<Vec<u8>, &'static str> {
        self.validate()?;
        let proto = GuildCampfireStateProto {
            day: self.day,
            exp: self.exp,
            fuel_count: self.fuel_count.iter().map(|(&k, &v)| (k, v)).collect(),
            boss_dead: self.boss_dead,
            seeds: self
                .seeds
                .iter()
                .map(|(&role, points)| {
                    let mut points = points.iter().copied().collect::<Vec<_>>();
                    points.sort_unstable();
                    (role, CampfireSeedPointsProto { points })
                })
                .collect(),
            drawn_stages: {
                let mut stages = self.drawn_stages.iter().copied().collect::<Vec<_>>();
                stages.sort_unstable();
                stages
            },
            fruit_kills: self.fruit_kills.iter().map(|(&k, &v)| (k, v)).collect(),
            prize_stages: {
                let mut stages = self.prize_stages.iter().copied().collect::<Vec<_>>();
                stages.sort_unstable();
                stages
            },
            blessings: self.blessings.iter().map(|(&k, &v)| (k, v)).collect(),
            delivered: self.delivered.iter().map(|(&k, &v)| (k, v)).collect(),
            buff_awards: self
                .buff_awards
                .iter()
                .map(|(&stage, award)| {
                    (
                        stage,
                        CampfireBuffAwardProto {
                            role_id: award.role_id,
                            buff_id: award.buff_id,
                        },
                    )
                })
                .collect(),
            carried_seed_buffs: self
                .carried_seed_buffs
                .iter()
                .map(|(&k, &v)| (k, v))
                .collect(),
        };
        Ok(proto.encode_to_vec())
    }
}

/// Upstream `_sentStage` per room (guild-home instance): event day and last pushed stage.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct RoomCampfireProgress {
    pub guild_id: i64,
    pub day: i64,
    pub stage: i64,
}

/// One live fruit monster spawned by action 25 (upstream `_fruitActors`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CampfireFruitActor {
    pub guild_id: i64,
    pub instance_id: i64,
    pub stage: i64,
    pub npc_id: i64,
}

/// One dropped Transformation Manual (upstream `_manuals`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct CampfireManual {
    pub guild_id: i64,
    pub instance_id: i64,
    pub position: [f32; 3],
    pub expire_second: i64,
}

/// Process-local identity for a persisted campfire buff. Relogs reuse this identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum CampfireBuffKind {
    Action34,
    LiveCoal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CampfireBuffLease {
    guid: i64,
    config_id: i32,
    kind: CampfireBuffKind,
}

/// Process-local campfire runtime. Field to add to `LoopState`:
/// `guild_campfires: guild_campfire::CampfireRuntime`, initialized with
/// `CampfireRuntime::default()`.
#[derive(Debug, Default)]
pub(crate) struct CampfireRuntime {
    guilds: HashMap<i64, GuildCampfireState>,
    rooms: HashMap<i64, RoomCampfireProgress>,
    last_tick_second: Option<i64>,
    /// Upstream `_prizePosted`: `(room, day, stage)`.
    prize_posted: HashSet<(i64, i64, i64)>,
    /// Upstream `_blessed`: room -> `(day, last paid tick)`.
    blessed: HashMap<i64, (i64, i64)>,
    /// Upstream `_eventDay`: room -> event day whose transient state is live.
    event_day: HashMap<i64, i64>,
    fruit_actors: HashMap<i64, CampfireFruitActor>,
    fruit_created: HashMap<(i64, i64), i64>,
    fruit_initial_kills: HashMap<(i64, i64), i64>,
    fruit_wave: HashMap<(i64, i64), i64>,
    /// Upstream `_bosses`: room -> boss monster uid.
    bosses: HashMap<i64, i64>,
    manuals: HashMap<i64, CampfireManual>,
    next_manual_point: i32,
    /// Upstream `_performing`: role -> (room, performance end in milliseconds).
    performances: HashMap<i64, (i64, u64)>,
    /// (role id, granting stage) -> live identity of an explicitly persisted buff.
    buff_leases: HashMap<(i64, i64), CampfireBuffLease>,
}

impl CampfireRuntime {
    pub(crate) fn state(&self, guild_id: i64) -> Option<&GuildCampfireState> {
        self.guilds.get(&guild_id)
    }

    #[allow(dead_code)]
    pub(crate) fn state_mut(&mut self, guild_id: i64) -> &mut GuildCampfireState {
        self.guilds.entry(guild_id).or_default()
    }

    pub(crate) fn set_state(&mut self, guild_id: i64, state: GuildCampfireState) {
        self.guilds.insert(guild_id, state);
    }

    #[cfg(test)]
    pub(crate) fn room_progress(&self, instance_id: i64) -> Option<&RoomCampfireProgress> {
        self.rooms.get(&instance_id)
    }

    fn forget_room(&mut self, instance_id: i64) {
        self.prize_posted
            .retain(|(room, _, _)| *room != instance_id);
        self.blessed.remove(&instance_id);
        self.event_day.remove(&instance_id);
        self.fruit_created
            .retain(|(room, _), _| *room != instance_id);
        self.fruit_initial_kills
            .retain(|(room, _), _| *room != instance_id);
        self.fruit_wave.retain(|(room, _), _| *room != instance_id);
        self.fruit_actors
            .retain(|_, actor| actor.instance_id != instance_id);
        self.bosses.remove(&instance_id);
        self.manuals
            .retain(|_, manual| manual.instance_id != instance_id);
    }

    /// Optional cleanup when a guild disbands.
    pub(crate) fn remove_guild(&mut self, guild_id: i64) {
        self.guilds.remove(&guild_id);
        let rooms = self
            .rooms
            .iter()
            .filter_map(|(&instance_id, progress)| {
                (progress.guild_id == guild_id).then_some(instance_id)
            })
            .collect::<Vec<_>>();
        for instance_id in rooms {
            self.forget_room(instance_id);
        }
        self.rooms
            .retain(|_, progress| progress.guild_id != guild_id);
    }
}

#[derive(Debug, Clone)]
struct CampfireStagedReward {
    level: i32,
    exp: i64,
    job_level: i32,
    job_exp: i64,
    items: Vec<ItemRow>,
    currency: Vec<(i32, i64)>,
}

fn campfire_capacity_ok(data: &GameData, items: &[ItemRow]) -> bool {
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

/// Resolves award groups through the existing `awards::resolve` + `grant_items` +
/// `apply_exp_on_day` safe subset: unbound ordinary items/currency and base EXP only.
/// Bound grants, job EXP (entry 101) and guild-resource entries 104-107 fail closed.
fn campfire_stage_reward(
    data: &GameData,
    role: &RoleInWorld,
    groups: &[i64],
    open_day: i64,
) -> Result<CampfireStagedReward, i32> {
    let mut grants = Vec::new();
    for &group in groups {
        if group <= 0 {
            continue;
        }
        let plan = crate::awards::resolve(
            data,
            group,
            role.row.level,
            role.row.career,
            open_day.min(i64::from(i32::MAX)) as i32,
            &mut rand::thread_rng(),
        )
        .map_err(|_| crate::progression::ERROR_REWARD)?;
        if plan.grants.iter().any(|grant| {
            grant.bind != 0 || grant.entry == 101 || (104..=107).contains(&grant.entry)
        }) {
            return Err(crate::progression::ERROR_REWARD);
        }
        grants.extend(plan.grants);
    }
    let mut items = role.items.clone();
    let mut currency = role.currency.clone();
    let mut base_exp = 0_i64;
    let mut ordinary = Vec::new();
    for grant in &grants {
        if grant.entry == 100 {
            base_exp = base_exp.checked_add(grant.count).ok_or(ERROR_PARAMETER)?;
        } else {
            ordinary.push((i64::from(grant.entry), grant.count));
        }
    }
    crate::grant_items(data, &mut items, &mut currency, &ordinary);
    if !campfire_capacity_ok(data, &items) {
        return Err(crate::progression::ERROR_BAG_FULL);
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
    Ok(CampfireStagedReward {
        level: progress.level,
        exp: progress.exp,
        job_level: progress.job_level,
        job_exp: progress.job_exp,
        items,
        currency,
    })
}

fn encode_campfire_state(guild_id: i64, state: &GuildCampfireState) -> Result<Vec<u8>, ()> {
    state.encode_json().map_err(|error| {
        warn!(guild = guild_id, %error, "campfire state encode failed");
    })
}

impl LoopState {
    pub(crate) fn campfire_scene(&self) -> i64 {
        let scene = self.guild_home_scene();
        if scene > 0 {
            scene
        } else {
            CAMPFIRE_DEFAULT_SCENE
        }
    }

    async fn campfire_member_ids(&self, guild_id: i64) -> Option<HashSet<i64>> {
        let members = self.guild_store.members(guild_id).await.ok()?;
        Some(members.into_iter().map(|member| member.role_id).collect())
    }

    fn campfire_eligible(&self, role: &RoleInWorld, member_ids: &HashSet<i64>) -> bool {
        let data = self.world_data.data();
        if !member_ids.contains(&role.row.id) {
            return false;
        }
        let Some(min_level) = campfire_level_requirement(data) else {
            return false;
        };
        if i64::from(role.row.level) < min_level {
            return false;
        }
        self.role_function_open(role, CAMPFIRE_FUNCTION_ID)
    }

    async fn campfire_room_for(&self, role: &RoleInWorld) -> Option<(i64, i64, i64)> {
        if role.scene_loading {
            return None;
        }
        let Ok(Some((guild, _member))) = self.guild_store.for_role(role.row.id).await else {
            return None;
        };
        let scene = self.campfire_scene();
        if role.scene != scene || role.instance_id <= 0 {
            return None;
        }
        if self.guild_home_instances.get(&guild.id).copied() != Some(role.instance_id) {
            return None;
        }
        let home = self.guild_home_data.get(&role.instance_id)?;
        if home.guild_id != guild.id || home.scene != scene {
            return None;
        }
        Some((guild.id, role.instance_id, scene))
    }

    fn campfire_open_day(&self, now_secs: i64) -> i64 {
        ro3_data::GameData::server_day(self.config.server_open_time_secs, now_secs.max(0) as u64)
    }

    fn campfire_session_role_valid(&self, session_id: u64, role_id: i64) -> bool {
        self.sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .is_some_and(|role| role.row.id == role_id && !role.scene_loading)
    }

    fn campfire_player_info_of(
        state: Option<&GuildCampfireState>,
        role_id: i64,
    ) -> CampFirePlayerInfo {
        let count = |map: Option<&HashMap<i64, i32>>| {
            map.and_then(|map| map.get(&role_id).copied())
                .unwrap_or(0)
                .max(0)
        };
        CampFirePlayerInfo {
            add_seed_count: count(state.map(|state| &state.delivered)),
            fire_blessing_end_time: 0,
            bubbles_reward_count: count(state.map(|state| &state.blessings)),
        }
    }

    async fn campfire_player_info_for_session(
        &mut self,
        session_id: u64,
        now_secs: i64,
    ) -> CampFirePlayerInfo {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return Self::campfire_player_info_of(None, 0);
        };
        let Ok(Some((guild, _member))) = self.guild_store.for_role(role.row.id).await else {
            return Self::campfire_player_info_of(None, role.row.id);
        };
        let day = activity_day(now_secs, self.config.utc_offset_seconds);
        let state = if let Some(cached) = self
            .guild_campfires
            .state(guild.id)
            .filter(|state| state.day == day)
        {
            Some(cached.clone())
        } else {
            match self.guild_campfire_store().load(guild.id).await {
                Ok(Some(bytes)) => match GuildCampfireState::decode_json(&bytes) {
                    Ok(state) if state.day == day => Some(state),
                    Ok(_) => None,
                    Err(error) => {
                        warn!(guild = guild.id, %error, "campfire state is corrupt");
                        None
                    }
                },
                Ok(None) => None,
                Err(error) => {
                    warn!(guild = guild.id, %error, "campfire state load failed");
                    None
                }
            }
        };
        Self::campfire_player_info_of(state.as_ref(), role.row.id)
    }

    /// 83244 `CampFirePlayerInfo` (client request with `NullArg`; also pushed after blessings).
    #[allow(dead_code)]
    pub(crate) async fn guild_campfire_player_info(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        self.guild_campfire_player_info_at(session_id, body, crate::now_secs() as i64)
            .await
    }

    /// Clock-injected form of [`Self::guild_campfire_player_info`] for tests.
    pub(crate) async fn guild_campfire_player_info_at(
        &mut self,
        session_id: u64,
        body: &[u8],
        now_secs: i64,
    ) -> Result<(), String> {
        let _ = NullArg::decode(body).map_err(|_| "bad NullArg")?;
        let info = self
            .campfire_player_info_for_session(session_id, now_secs)
            .await;
        self.send_game(session_id, MSG_GUILD_CAMPFIRE_PLAYER_INFO, &info);
        Ok(())
    }

    fn campfire_room_targets(
        &self,
        instance_id: i64,
        scene: i64,
        member_ids: &HashSet<i64>,
    ) -> Vec<u64> {
        let mut ids = self
            .sessions
            .values()
            .filter_map(|session| {
                let role = session.role.as_ref()?;
                if role.scene != scene || role.instance_id != instance_id || role.scene_loading {
                    return None;
                }
                self.campfire_eligible(role, member_ids)
                    .then_some(session.id)
            })
            .collect::<Vec<_>>();
        ids.sort_unstable();
        ids
    }

    fn campfire_sync_room_aoi(&mut self, instance_id: i64, scene: i64, member_ids: &HashSet<i64>) {
        for session_id in self.campfire_room_targets(instance_id, scene, member_ids) {
            self.sync_aoi(session_id, false);
        }
    }

    fn campfire_send_manual_aoi(
        &mut self,
        instance_id: i64,
        scene: i64,
        member_ids: &HashSet<i64>,
        bases: Vec<EntityBase>,
        leave: &[i64],
    ) {
        if bases.is_empty() && leave.is_empty() {
            return;
        }
        let view = AoIViewChangeData {
            leave_aoi: leave.iter().map(|uid| *uid as u64).collect(),
            bases,
            ..Default::default()
        };
        for session_id in self.campfire_room_targets(instance_id, scene, member_ids) {
            self.send_game(session_id, crate::msg_id::SYNC_AOI_VIEW, &view);
        }
    }

    fn campfire_actor_base(
        &self,
        npc_id: i64,
        uid: i64,
        position: [f32; 3],
        face: f32,
    ) -> Option<EntityBase> {
        let data = self.world_data.data();
        let row = data.row("NPCConfig", npc_id)?;
        let npc = WorldNpc {
            uid,
            scene: self.campfire_scene(),
            kind: WorldNpcKind::Npc,
            npc_id: npc_id as i32,
            name: data.text_of(row, "_kName"),
            camp: int(row, "_iCamp") as i32,
            x: position[0],
            y: position[1],
            z: position[2],
            face,
            is_kapula_arrival: false,
            entry: Value::Null,
        };
        Some(crate::npc_entity(&npc))
    }

    /// Upstream `BuildStageView`, including per-role seed exclusions. Dynamic actors use
    /// the same room/point UID namespace as 32700 and are removed at the upstream boundaries.
    fn campfire_stage_view(
        &self,
        instance_id: i64,
        stage: i64,
        previous_stage: i64,
        collected: Option<&HashSet<i32>>,
    ) -> AoIViewChangeData {
        let data = self.world_data.data();
        let scene = self.campfire_scene();
        let mut view = AoIViewChangeData::default();
        if let Some(fire) = campfire_fire_point(data, scene) {
            if previous_stage == 0 && stage != OVER_STAGE {
                if let Some(base) = self.campfire_actor_base(
                    CAMPFIRE_FIRE_NPC,
                    campfire_fire_uid(instance_id),
                    fire,
                    campfire_fire_face(data, scene),
                ) {
                    view.bases.push(base);
                }
                if stage < campfire_boss_stage(data) {
                    if let Some(face) = campfire_spawn_face(data, CAMPFIRE_BOWL_NPC) {
                        if let Some(base) = self.campfire_actor_base(
                            CAMPFIRE_BOWL_NPC,
                            campfire_room_uid(instance_id, CAMPFIRE_BOWL_POINT_ID as i32),
                            fire,
                            face,
                        ) {
                            view.bases.push(base);
                        }
                    }
                }
                if let Some(face) = campfire_spawn_face(data, CAMPFIRE_HOST_NPC) {
                    if let Some(base) = self.campfire_actor_base(
                        CAMPFIRE_HOST_NPC,
                        campfire_room_uid(instance_id, CAMPFIRE_HOST_POINT_ID as i32),
                        campfire_host_point(&self.world_data, scene, fire),
                        face,
                    ) {
                        view.bases.push(base);
                    }
                }
            }
        }
        if stage == 1 {
            for index in 0..campfire_max_seeds(data) {
                let point_id = CAMPFIRE_SEED_POINT_BASE + index as i32;
                if collected.is_some_and(|points| points.contains(&point_id)) {
                    continue;
                }
                let Some((npc_id, position)) = campfire_seed_at(&self.world_data, scene, point_id)
                else {
                    continue;
                };
                if let Some(base) = self.campfire_actor_base(
                    npc_id,
                    campfire_room_uid(instance_id, point_id),
                    position,
                    0.0,
                ) {
                    view.bases.push(base);
                }
            }
        } else if (previous_stage == 1 && stage != 1) || stage == OVER_STAGE {
            view.leave_aoi
                .extend((0..campfire_max_seeds(data)).map(|index| {
                    campfire_room_uid(instance_id, CAMPFIRE_SEED_POINT_BASE + index as i32) as u64
                }));
        }
        if previous_stage > 0
            && previous_stage < campfire_boss_stage(data)
            && stage >= campfire_boss_stage(data)
            && stage != OVER_STAGE
        {
            view.leave_aoi
                .push(campfire_room_uid(instance_id, CAMPFIRE_BOWL_POINT_ID as i32) as u64);
        }
        if stage == OVER_STAGE {
            view.leave_aoi.extend([
                campfire_fire_uid(instance_id) as u64,
                campfire_room_uid(instance_id, CAMPFIRE_BOWL_POINT_ID as i32) as u64,
                campfire_room_uid(instance_id, CAMPFIRE_HOST_POINT_ID as i32) as u64,
            ]);
        }
        view
    }

    fn campfire_install_buff(
        &mut self,
        session_id: u64,
        stage: i64,
        kind: CampfireBuffKind,
        buff_id: i64,
        now_ms: u64,
    ) -> bool {
        let Ok(config_id) = i32::try_from(buff_id) else {
            return false;
        };
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return false;
        };
        if role.scene_loading {
            return false;
        }
        let role_id = role.row.id;
        let key = (role.row.id, stage);
        let lease = self
            .guild_campfires
            .buff_leases
            .get(&key)
            .copied()
            .filter(|lease| lease.kind == kind && lease.config_id == config_id);
        if lease.is_some_and(|lease| role.buffs.iter().any(|buff| buff.guid == lease.guid)) {
            return false;
        }
        let (buff, removed) = if kind == CampfireBuffKind::LiveCoal {
            // Live Coal is an explicit indefinite carry buff, not a timed BuffConfig cast.
            let guid = if let Some(lease) = lease {
                lease.guid
            } else {
                self.buff_serial = self.buff_serial.saturating_add(1);
                self.buff_serial
            };
            let buff = crate::ActiveBuff {
                guid,
                config_id,
                expire_ms: u64::MAX,
                duration_ms: 0,
                pile: 1,
                source_id: role_id,
                shield: 0,
                state: 0,
                periodic_source: None,
                cooked_food_attribute: None,
                next_periodic_ms: 0,
            };
            self.sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())
                .expect("role checked above")
                .buffs
                .push(buff.clone());
            (Some(buff), Vec::new())
        } else {
            let data = self.world_data.data().clone();
            let mut change = crate::add_buff(
                &mut self
                    .sessions
                    .get_mut(&session_id)
                    .and_then(|session| session.role.as_mut())
                    .expect("role checked above")
                    .buffs,
                &data,
                crate::BuffPlacement {
                    config_id,
                    duration_ms: 0,
                    source_id: role_id,
                    shield_per_pile: 0,
                    periodic_source: None,
                },
                &mut self.buff_serial,
                now_ms,
            );
            if let (Some(added), Some(lease)) = (change.added.as_mut(), lease) {
                let replacement = added.guid;
                added.guid = lease.guid;
                if let Some(role) = self
                    .sessions
                    .get_mut(&session_id)
                    .and_then(|session| session.role.as_mut())
                {
                    for held in &mut role.buffs {
                        if held.guid == replacement {
                            held.guid = lease.guid;
                        }
                    }
                }
            }
            (change.added, change.removed)
        };
        if !removed.is_empty() {
            self.publish_buff_removed(session_id, &removed);
        }
        let Some(buff) = buff else {
            return false;
        };
        self.guild_campfires.buff_leases.insert(
            key,
            CampfireBuffLease {
                guid: buff.guid,
                config_id,
                kind,
            },
        );
        self.publish_buff_added(session_id, &buff);
        self.rebuild_player_properties(session_id);
        self.publish_player_stats(session_id, false);
        true
    }

    /// Applies only explicit persisted credentials, then revokes leases whose evidence
    /// disappeared (stage end, day rollover, guild removal or corrupt/missing state).
    fn campfire_apply_persisted_buffs(
        &mut self,
        session_id: u64,
        state: Option<&GuildCampfireState>,
        stage: i64,
        open: bool,
        now_ms: u64,
    ) {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return;
        };
        let active = open && (1..OVER_STAGE).contains(&stage);
        let mut expected = HashMap::new();
        if active {
            for (draw_stage, award) in state
                .into_iter()
                .flat_map(|state| &state.buff_awards)
                .filter(|(draw_stage, award)| {
                    i64::from(**draw_stage) >= stage && award.role_id == role.row.id
                })
            {
                let data = self.world_data.data();
                if !data
                    .row("BuffConfig", award.buff_id)
                    .is_some_and(|row| int(row, "_iBuffID") > 0)
                {
                    continue;
                }
                let key = (i64::from(*draw_stage), CampfireBuffKind::Action34);
                let installed =
                    self.campfire_install_buff(session_id, key.0, key.1, award.buff_id, now_ms);
                if installed
                    || self
                        .guild_campfires
                        .buff_leases
                        .get(&(role.row.id, key.0))
                        .is_some_and(|lease| {
                            lease.kind == key.1 && lease.config_id as i64 == award.buff_id
                        })
                {
                    expected.insert(key, award.buff_id);
                }
            }
            if stage == 1 {
                if let Some(buff_id) =
                    state.and_then(|state| state.carried_seed_buffs.get(&role.row.id))
                {
                    let data = self.world_data.data();
                    if data
                        .row("BuffConfig", i64::from(*buff_id))
                        .is_some_and(|row| int(row, "_iBuffID") == CAMPFIRE_CARRY_GROUP)
                    {
                        let key = (1, CampfireBuffKind::LiveCoal);
                        let installed = self.campfire_install_buff(
                            session_id,
                            key.0,
                            key.1,
                            i64::from(*buff_id),
                            now_ms,
                        );
                        if installed
                            || self
                                .guild_campfires
                                .buff_leases
                                .get(&(role.row.id, 1))
                                .is_some_and(|lease| {
                                    lease.kind == key.1 && lease.config_id == *buff_id
                                })
                        {
                            expected.insert(key, i64::from(*buff_id));
                        }
                    }
                }
            }
        }
        let stale = self
            .guild_campfires
            .buff_leases
            .iter()
            .filter_map(|(&(lease_role, lease_stage), lease)| {
                (lease_role == role.row.id && !expected.contains_key(&(lease_stage, lease.kind)))
                    .then_some(*lease)
            })
            .collect::<Vec<_>>();
        let guids = stale.iter().map(|lease| lease.guid).collect::<Vec<_>>();
        if guids.is_empty() {
            return;
        }
        if let Some(current) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            current.buffs.retain(|buff| !guids.contains(&buff.guid));
        }
        self.guild_campfires
            .buff_leases
            .retain(|(lease_role, _), _| *lease_role != role.row.id);
        self.publish_buff_removed(session_id, &guids);
        self.rebuild_player_properties(session_id);
        self.publish_player_stats(session_id, false);
    }

    /// Login/SCENE_LOADED/reconnect entry point. `Ok(false)` means the caller is not an
    /// eligible loaded member of the guild home; no packets or state writes are produced.
    /// Repeated calls replay the same actor set and reuse buff identities.
    pub(crate) async fn guild_campfire_resync_session_at(
        &mut self,
        session_id: u64,
        now_secs: i64,
    ) -> Result<bool, String> {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return Ok(false);
        };
        let Some((guild_id, instance_id, _scene)) = self.campfire_room_for(&role).await else {
            return Ok(false);
        };
        let Some(member_ids) = self.campfire_member_ids(guild_id).await else {
            return Ok(false);
        };
        if !self.campfire_eligible(&role, &member_ids) {
            self.campfire_apply_persisted_buffs(
                session_id,
                None,
                OVER_STAGE,
                false,
                now_secs.max(0) as u64 * 1_000,
            );
            return Ok(false);
        }
        let data = self.world_data.data().clone();
        let open = schedule_is_open(
            &data,
            self.config.utc_offset_seconds,
            self.config.server_open_time_secs as i64,
            now_secs,
        );
        if !open {
            return Ok(false);
        }
        let stage = self.campfire_current_stage_at(now_secs);
        if !(1..OVER_STAGE).contains(&stage) {
            return Ok(false);
        }
        let day = activity_day(now_secs, self.config.utc_offset_seconds);
        self.guild_campfires.rooms.insert(
            instance_id,
            RoomCampfireProgress {
                guild_id,
                day,
                stage,
            },
        );
        let persisted = match self.read_campfire_state_for_day(guild_id, day).await {
            Ok(persisted) => persisted,
            Err(_) => {
                self.campfire_apply_persisted_buffs(
                    session_id,
                    None,
                    OVER_STAGE,
                    false,
                    now_secs.max(0) as u64 * 1_000,
                );
                return Err("campfire state load failed".into());
            }
        };
        let Some(persisted) = persisted else {
            // Without a persisted day record, no dynamic actor or buff is reconstructed.
            self.campfire_apply_persisted_buffs(
                session_id,
                None,
                OVER_STAGE,
                false,
                now_secs.max(0) as u64 * 1_000,
            );
            return Ok(true);
        };
        let collected = if stage == 1 {
            persisted.seeds.get(&role.row.id)
        } else {
            None
        };
        let view = self.campfire_stage_view(instance_id, stage, 0, collected);
        if !view.bases.is_empty() || !view.leave_aoi.is_empty() {
            self.send_game(session_id, crate::msg_id::SYNC_AOI_VIEW, &view);
        }
        self.send_game(
            session_id,
            MSG_GUILD_CAMPFIRE_STAGE,
            &self.campfire_stage_info_with_state(guild_id, stage, now_secs, Some(&persisted)),
        );
        self.send_game(
            session_id,
            MSG_GUILD_CAMPFIRE_PLAYER_INFO,
            &Self::campfire_player_info_of(Some(&persisted), role.row.id),
        );
        self.campfire_apply_persisted_buffs(
            session_id,
            Some(&persisted),
            stage,
            open,
            now_secs.max(0) as u64 * 1_000,
        );
        Ok(true)
    }

    /// Buff-only form for callers that already own the login/Loaded AOI sequence.
    pub(crate) async fn guild_campfire_restore_session_buffs_at(
        &mut self,
        session_id: u64,
        now_secs: i64,
    ) -> Result<bool, String> {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return Ok(false);
        };
        let Some((guild_id, _instance_id, _scene)) = self.campfire_room_for(&role).await else {
            return Ok(false);
        };
        let Some(member_ids) = self.campfire_member_ids(guild_id).await else {
            return Ok(false);
        };
        if !self.campfire_eligible(&role, &member_ids) {
            self.campfire_apply_persisted_buffs(
                session_id,
                None,
                OVER_STAGE,
                false,
                now_secs.max(0) as u64 * 1_000,
            );
            return Ok(false);
        }
        let data = self.world_data.data().clone();
        let open = schedule_is_open(
            &data,
            self.config.utc_offset_seconds,
            self.config.server_open_time_secs as i64,
            now_secs,
        );
        let stage = if open {
            self.campfire_current_stage_at(now_secs)
        } else {
            OVER_STAGE
        };
        let day = activity_day(now_secs, self.config.utc_offset_seconds);
        let persisted = match self.read_campfire_state_for_day(guild_id, day).await {
            Ok(persisted) => persisted,
            Err(_) => {
                self.campfire_apply_persisted_buffs(
                    session_id,
                    None,
                    OVER_STAGE,
                    false,
                    now_secs.max(0) as u64 * 1_000,
                );
                return Err("campfire state load failed".into());
            }
        };
        self.campfire_apply_persisted_buffs(
            session_id,
            persisted.as_ref(),
            stage,
            open,
            now_secs.max(0) as u64 * 1_000,
        );
        Ok(true)
    }

    fn prune_campfire_state_buffs(state: &mut GuildCampfireState, stage: i64, open: bool) -> bool {
        let before = (state.buff_awards.len(), state.carried_seed_buffs.len());
        if !open || !(1..OVER_STAGE).contains(&stage) {
            state.buff_awards.clear();
        }
        if !open || stage != 1 {
            state.carried_seed_buffs.clear();
        }
        before != (state.buff_awards.len(), state.carried_seed_buffs.len())
    }

    async fn campfire_reconcile_room_buffs_at(
        &mut self,
        guild_id: i64,
        instance_id: i64,
        scene: i64,
        stage: i64,
        open: bool,
        now_secs: i64,
    ) {
        let day = activity_day(now_secs, self.config.utc_offset_seconds);
        let Some(mut persisted) = self
            .guild_campfires
            .state(guild_id)
            .filter(|state| state.day == day)
            .cloned()
        else {
            return;
        };
        let changed = Self::prune_campfire_state_buffs(&mut persisted, stage, open);
        if changed && self.save_campfire_state(guild_id, &persisted).await.is_ok() {
            self.guild_campfires.set_state(guild_id, persisted.clone());
        }
        let Some(member_ids) = self.campfire_member_ids(guild_id).await else {
            return;
        };
        let targets = self
            .sessions
            .values()
            .filter_map(|session| {
                let role = session.role.as_ref()?;
                (role.scene == scene && role.instance_id == instance_id && !role.scene_loading)
                    .then_some(session.id)
            })
            .collect::<Vec<_>>();
        for session_id in targets {
            let eligible = self.sessions[&session_id]
                .role
                .as_ref()
                .is_some_and(|role| self.campfire_eligible(role, &member_ids));
            let evidence = eligible.then_some(&persisted);
            self.campfire_apply_persisted_buffs(
                session_id,
                evidence,
                stage,
                open,
                now_secs.max(0) as u64 * 1_000,
            );
        }
    }

    async fn save_campfire_role_reward(
        &self,
        role_id: i64,
        reward: &CampfireStagedReward,
    ) -> Result<(), ()> {
        if let Err(error) = self
            .roles
            .save_kill(
                role_id,
                reward.level,
                reward.exp,
                reward.job_level,
                reward.job_exp,
                reward.items.clone(),
                reward.currency.clone(),
            )
            .await
        {
            warn!(role = role_id, %error, "campfire reward role save failed");
            return Err(());
        }
        Ok(())
    }

    fn apply_campfire_reward_memory(
        &mut self,
        session_id: u64,
        role_id: i64,
        reward: &CampfireStagedReward,
    ) -> bool {
        let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
            .filter(|role| role.row.id == role_id)
        else {
            return false;
        };
        let levelled = reward.level > role.row.level;
        role.row.level = reward.level;
        role.row.exp = reward.exp;
        role.row.job_level = reward.job_level;
        role.row.job_exp = reward.job_exp;
        role.items = reward.items.clone();
        role.currency = reward.currency.clone();
        levelled
    }

    async fn publish_campfire_reward(&mut self, session_id: u64, levelled: bool) {
        if !self.sessions.contains_key(&session_id) {
            return;
        }
        self.publish_progression_reward(session_id).await;
        if levelled && self.sessions.contains_key(&session_id) {
            self.publish_level_up(session_id);
        }
    }

    async fn apply_campfire_reward_only(
        &mut self,
        session_id: u64,
        role_id: i64,
        reward: &CampfireStagedReward,
    ) -> bool {
        if !self.campfire_session_role_valid(session_id, role_id) {
            return false;
        }
        if self
            .save_campfire_role_reward(role_id, reward)
            .await
            .is_err()
        {
            return false;
        }
        let levelled = self.apply_campfire_reward_memory(session_id, role_id, reward);
        self.publish_campfire_reward(session_id, levelled).await;
        true
    }

    async fn commit_campfire_state_only(
        &mut self,
        guild_id: i64,
        next: &GuildCampfireState,
    ) -> Result<(), ()> {
        self.save_campfire_state(guild_id, next).await?;
        self.guild_campfires.set_state(guild_id, next.clone());
        Ok(())
    }

    /// Commits campfire state and the role reward in one DB transaction. Memory is
    /// updated only after both the state blob and progression/bag commit successfully.
    #[allow(clippy::too_many_arguments)]
    async fn commit_campfire_state_with_reward(
        &mut self,
        guild_id: i64,
        session_id: u64,
        role_id: i64,
        next: &GuildCampfireState,
        reward: &CampfireStagedReward,
    ) -> Result<bool, ()> {
        if !self.campfire_session_role_valid(session_id, role_id) {
            return Err(());
        }
        self.save_campfire_state_with_reward(guild_id, next, role_id, reward)
            .await?;
        self.guild_campfires.set_state(guild_id, next.clone());
        let levelled = self.apply_campfire_reward_memory(session_id, role_id, reward);
        self.publish_campfire_reward(session_id, levelled).await;
        Ok(levelled)
    }

    fn campfire_seed_points(&self, scene: i64) -> Vec<SpawnPoint> {
        let map = self.world_data.map(scene);
        let Some(group) = map
            .spawn_groups
            .iter()
            .find(|group| i64::from(group.id) == CAMPFIRE_FRUIT_GROUP_ID)
        else {
            return Vec::new();
        };
        let mut points = group.points.clone();
        points.sort_by_key(|point| point.id);
        points
    }

    fn campfire_spawn_one_fruit(
        &mut self,
        guild_id: i64,
        instance_id: i64,
        scene: i64,
        stage: i64,
        plan: CampfireFruitPlan,
        points: &[SpawnPoint],
    ) -> Option<i64> {
        let created = self
            .guild_campfires
            .fruit_created
            .get(&(instance_id, stage))
            .copied()
            .unwrap_or(0);
        let initial = self
            .guild_campfires
            .fruit_initial_kills
            .get(&(instance_id, stage))
            .copied()
            .unwrap_or(0);
        if created >= plan.count.saturating_sub(initial) || points.is_empty() {
            return None;
        }
        let source = points[(created.max(0) as usize) % points.len()];
        let angle = created as f32 * 2.399_963_2_f32;
        let radius = if (created.max(0) as usize) < points.len() {
            0.0
        } else {
            1.0
        };
        let template_id = i32::try_from(plan.template_id).ok()?;
        let template = self.monster_template(template_id)?;
        let point = SpawnPoint {
            id: source.id,
            x: source.x + radius * angle.cos(),
            y: source.y,
            z: source.z + radius * angle.sin(),
            face: source.face,
            config_id: template_id,
        };
        let unit = self.spawn_monster(scene, instance_id, template, point, -1, 0);
        *self
            .guild_campfires
            .fruit_created
            .entry((instance_id, stage))
            .or_default() += 1;
        self.guild_campfires.fruit_actors.insert(
            unit.uid,
            CampfireFruitActor {
                guild_id,
                instance_id,
                stage,
                npc_id: plan.template_id,
            },
        );
        Some(unit.uid)
    }

    async fn campfire_spawn_fruit_cohort(
        &mut self,
        guild_id: i64,
        instance_id: i64,
        scene: i64,
        stage: i64,
        now_secs: i64,
    ) {
        if self
            .guild_campfires
            .fruit_created
            .contains_key(&(instance_id, stage))
        {
            return;
        }
        let data = self.world_data.data().clone();
        let Some(plan) = campfire_fruit_plan(&data, stage) else {
            return;
        };
        let points = self.campfire_seed_points(scene);
        if points.is_empty() {
            return;
        }
        let day = activity_day(now_secs, self.config.utc_offset_seconds);
        let state = match self.load_campfire_state_for_day(guild_id, day).await {
            Ok(state) => state,
            Err(()) => return,
        };
        let killed = i64::from(
            state
                .fruit_kills
                .get(&(stage as i32))
                .copied()
                .unwrap_or(0)
                .max(0),
        );
        let cap = param_i64(&data, "CampfireMonsterLimit", 10).clamp(1, plan.count);
        self.guild_campfires
            .fruit_created
            .insert((instance_id, stage), 0);
        self.guild_campfires
            .fruit_initial_kills
            .insert((instance_id, stage), killed);
        let offset = self.config.utc_offset_seconds;
        let start = activity_start_time(
            &data,
            offset,
            self.config.server_open_time_secs as i64,
            now_secs,
        );
        self.guild_campfires.fruit_wave.insert(
            (instance_id, stage),
            campfire_fruit_wave_due(&data, stage, start, now_secs).max(0),
        );
        let mut spawned = false;
        for _ in 0..cap.min(plan.count.saturating_sub(killed).max(0)) {
            if self
                .campfire_spawn_one_fruit(guild_id, instance_id, scene, stage, plan, &points)
                .is_none()
            {
                break;
            }
            spawned = true;
        }
        if spawned {
            if let Some(member_ids) = self.campfire_member_ids(guild_id).await {
                self.campfire_sync_room_aoi(instance_id, scene, &member_ids);
            }
        }
    }

    async fn campfire_top_up_fruit(
        &mut self,
        guild_id: i64,
        instance_id: i64,
        scene: i64,
        stage: i64,
        now_secs: i64,
    ) {
        if self.campfire_current_stage_at(now_secs) != stage {
            return;
        }
        let data = self.world_data.data().clone();
        let Some(plan) = campfire_fruit_plan(&data, stage) else {
            return;
        };
        let points = self.campfire_seed_points(scene);
        if points.is_empty() {
            return;
        }
        let cap = param_i64(&data, "CampfireMonsterLimit", 10).clamp(1, plan.count);
        let alive = self
            .guild_campfires
            .fruit_actors
            .values()
            .filter(|actor| actor.instance_id == instance_id && actor.stage == stage)
            .count() as i64;
        let mut spawned = false;
        for _ in alive..cap {
            if self
                .campfire_spawn_one_fruit(guild_id, instance_id, scene, stage, plan, &points)
                .is_none()
            {
                break;
            }
            spawned = true;
        }
        if spawned {
            if let Some(member_ids) = self.campfire_member_ids(guild_id).await {
                self.campfire_sync_room_aoi(instance_id, scene, &member_ids);
            }
        }
    }

    async fn campfire_spawn_boss(&mut self, guild_id: i64, instance_id: i64, scene: i64, day: i64) {
        if self.guild_campfires.bosses.contains_key(&instance_id) {
            return;
        }
        let data = self.world_data.data().clone();
        if campfire_boss_npc(&data).is_none() {
            return;
        }
        let state = match self.load_campfire_state_for_day(guild_id, day).await {
            Ok(state) => state,
            Err(()) => return,
        };
        if state.boss_dead {
            return;
        }
        let Some(fire) = campfire_fire_point(&data, scene) else {
            return;
        };
        let Ok(npc_id) = i32::try_from(CAMPFIRE_BOSS_NPC) else {
            return;
        };
        let Some(template) = self.monster_template(npc_id) else {
            return;
        };
        let point = SpawnPoint {
            id: CAMPFIRE_FIRE_POINT_ID as i32,
            x: fire[0],
            y: fire[1],
            z: fire[2],
            face: 0.0,
            config_id: npc_id,
        };
        let unit = self.spawn_monster(scene, instance_id, template, point, -1, 0);
        self.guild_campfires.bosses.insert(instance_id, unit.uid);
        if let Some(member_ids) = self.campfire_member_ids(guild_id).await {
            self.campfire_sync_room_aoi(instance_id, scene, &member_ids);
        }
    }

    async fn campfire_stage_enter(
        &mut self,
        guild_id: i64,
        instance_id: i64,
        scene: i64,
        stage: i64,
        day: i64,
        now_secs: i64,
    ) {
        if (CAMPFIRE_SHOW_STAGE_MIN..=CAMPFIRE_SHOW_STAGE_MAX).contains(&stage) {
            self.campfire_spawn_fruit_cohort(guild_id, instance_id, scene, stage, now_secs)
                .await;
        }
        if stage == campfire_boss_stage(self.world_data.data()) {
            self.campfire_spawn_boss(guild_id, instance_id, scene, day)
                .await;
        }
    }

    fn campfire_reset_room_transient(
        &mut self,
        instance_id: i64,
        scene: i64,
        member_ids: &HashSet<i64>,
    ) {
        let mut remove_monsters = self
            .guild_campfires
            .fruit_actors
            .iter()
            .filter_map(|(&uid, actor)| (actor.instance_id == instance_id).then_some(uid))
            .collect::<Vec<_>>();
        self.guild_campfires
            .fruit_actors
            .retain(|_, actor| actor.instance_id != instance_id);
        if let Some(uid) = self.guild_campfires.bosses.remove(&instance_id) {
            if !remove_monsters.contains(&uid) {
                remove_monsters.push(uid);
            }
        }
        self.guild_campfires
            .fruit_created
            .retain(|(room, _), _| *room != instance_id);
        self.guild_campfires
            .fruit_initial_kills
            .retain(|(room, _), _| *room != instance_id);
        self.guild_campfires
            .fruit_wave
            .retain(|(room, _), _| *room != instance_id);
        self.guild_campfires.event_day.remove(&instance_id);
        let manual_uids = self
            .guild_campfires
            .manuals
            .iter()
            .filter_map(|(&uid, manual)| (manual.instance_id == instance_id).then_some(uid))
            .collect::<Vec<_>>();
        self.guild_campfires
            .manuals
            .retain(|_, manual| manual.instance_id != instance_id);
        for uid in remove_monsters {
            if let Some(unit) = self.monsters.remove(&uid) {
                if unit.instance_id == 0 {
                    if let Some(set) = self.scene_monsters.get_mut(&unit.scene) {
                        set.remove(&uid);
                    }
                } else if let Some(set) = self.instance_monsters.get_mut(&unit.instance_id) {
                    set.remove(&uid);
                }
            }
        }
        if !manual_uids.is_empty() {
            self.campfire_send_manual_aoi(instance_id, scene, member_ids, Vec::new(), &manual_uids);
        }
        for session_id in self.campfire_room_targets(instance_id, scene, member_ids) {
            self.sync_aoi(session_id, false);
        }
    }

    async fn campfire_run_prize_draw(
        &mut self,
        guild_id: i64,
        instance_id: i64,
        scene: i64,
        stage: i64,
        day: i64,
        now_secs: i64,
    ) {
        let data = self.world_data.data().clone();
        let Some(draw) = campfire_prize_draw(&data, stage) else {
            return;
        };
        let offset = self.config.utc_offset_seconds;
        let start = activity_start_time(
            &data,
            offset,
            self.config.server_open_time_secs as i64,
            now_secs,
        );
        let timeline = CampfireTimeline::from_data(&data);
        if !campfire_prize_due(&timeline, &draw, stage, start, now_secs) {
            return;
        }
        if !self
            .guild_campfires
            .prize_posted
            .insert((instance_id, day, stage))
        {
            return;
        }
        let state = match self.load_campfire_state_for_day(guild_id, day).await {
            Ok(state) => state,
            Err(()) => return,
        };
        if state.prize_stages.contains(&(stage as i32)) {
            return;
        }
        let Some(member_ids) = self.campfire_member_ids(guild_id).await else {
            return;
        };
        let mut present = self
            .sessions
            .values()
            .filter_map(|session| {
                let role = session.role.as_ref()?;
                if role.scene != scene
                    || role.instance_id != instance_id
                    || role.scene_loading
                    || !self.campfire_eligible(role, &member_ids)
                {
                    return None;
                }
                Some((session.id, role.clone()))
            })
            .collect::<Vec<_>>();
        present.sort_by_key(|(session_id, _)| *session_id);
        let present_count = present.len() as i64;
        let count = draw
            .bands
            .iter()
            .find(|(min, max, _)| present_count >= *min && present_count <= *max)
            .map(|(_, _, winners)| *winners)
            .unwrap_or(0)
            .max(0) as usize;
        let target_type = campfire_henshin_type_id(&data, guild_id, stage, day);
        let mut holders = present
            .into_iter()
            .filter_map(|(session_id, role)| {
                let bonus = campfire_transform_of(&data, &role)?;
                (bonus.type_id == target_type).then_some(session_id)
            })
            .collect::<Vec<_>>();
        holders.shuffle(&mut rand::thread_rng());
        holders.truncate(count);
        if present_count > 0 {
            let mut next = state;
            next.prize_stages.insert(stage as i32);
            if self
                .commit_campfire_state_only(guild_id, &next)
                .await
                .is_err()
            {
                return;
            }
        }
        let open_day = self.campfire_open_day(now_secs);
        let mut notice = GuildCampFireLuckyPlayerNotify {
            award_level: draw.level,
            player_list: Vec::new(),
        };
        for session_id in holders {
            let Some(role) = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .filter(|role| role.scene == scene && role.instance_id == instance_id)
                .cloned()
            else {
                continue;
            };
            let Some(current_bonus) = campfire_transform_of(&data, &role) else {
                continue;
            };
            let (own_group, show) = current_bonus.prize(draw.level);
            let groups = [draw.group, own_group]
                .into_iter()
                .filter(|group| *group > 0)
                .collect::<Vec<_>>();
            let reward = match campfire_stage_reward(&data, &role, &groups, open_day) {
                Ok(reward) => reward,
                Err(error) => {
                    warn!(role = role.row.id, error, "campfire prize reward rejected");
                    continue;
                }
            };
            if !self
                .apply_campfire_reward_only(session_id, role.row.id, &reward)
                .await
            {
                continue;
            }
            notice.player_list.push(GuildCampFireLuckyPlayerInfo {
                player_id: role.row.id,
                buff_id: current_bonus.buff_id,
                award_list: groups,
                bonus_show: show,
            });
        }
        self.send_campfire_to_room(
            instance_id,
            scene,
            &member_ids,
            MSG_GUILD_CAMPFIRE_LUCKY,
            &notice,
        );
    }

    /// Upstream `DrawAsync` action 34: one eligible seed/fuel participant and one buff
    /// from the configured pool, once per guild/day/stage. No 83240 notice is invented.
    async fn campfire_run_buff_draw(
        &mut self,
        guild_id: i64,
        instance_id: i64,
        scene: i64,
        stage: i64,
        day: i64,
        now_secs: i64,
    ) {
        let data = self.world_data.data().clone();
        let Some(buffs) = campfire_buff_draw(&data, stage) else {
            return;
        };
        let mut state = match self.load_campfire_state_for_day(guild_id, day).await {
            Ok(state) => state,
            Err(()) => return,
        };
        if state.drawn_stages.contains(&(stage as i32)) {
            return;
        }
        let Some(member_ids) = self.campfire_member_ids(guild_id).await else {
            return;
        };
        let mut participants = self
            .sessions
            .values()
            .filter_map(|session| {
                let role = session.role.as_ref()?;
                if role.scene != scene
                    || role.instance_id != instance_id
                    || role.scene_loading
                    || !self.campfire_eligible(role, &member_ids)
                    || !(state.seeds.contains_key(&role.row.id)
                        || state.fuel_count.contains_key(&role.row.id))
                {
                    return None;
                }
                Some((session.id, role.clone()))
            })
            .collect::<Vec<_>>();
        participants.sort_by_key(|(session_id, _)| *session_id);
        let Some((session_id, role)) = participants.choose(&mut rand::thread_rng()) else {
            return;
        };
        let buff_id = *buffs
            .choose(&mut rand::thread_rng())
            .expect("nonempty buff pool");
        state.drawn_stages.insert(stage as i32);
        state.buff_awards.insert(
            stage as i32,
            CampfireBuffAward {
                role_id: role.row.id,
                buff_id,
            },
        );
        if self.save_campfire_state(guild_id, &state).await.is_err() {
            return;
        }
        self.guild_campfires.set_state(guild_id, state);
        let now_ms = now_secs.max(0) as u64 * 1_000;
        self.campfire_install_buff(
            *session_id,
            stage,
            CampfireBuffKind::Action34,
            buff_id,
            now_ms,
        );
    }

    async fn campfire_run_blessing(
        &mut self,
        guild_id: i64,
        instance_id: i64,
        scene: i64,
        now_secs: i64,
    ) {
        let data = self.world_data.data().clone();
        let Some(row) = campfire_blessing(&data) else {
            return;
        };
        let offset = self.config.utc_offset_seconds;
        let start = activity_start_time(
            &data,
            offset,
            self.config.server_open_time_secs as i64,
            now_secs,
        );
        let tick = campfire_blessing_tick(&row, start, now_secs);
        if tick <= 0 {
            return;
        }
        let day = activity_day(now_secs, offset);
        if self
            .guild_campfires
            .blessed
            .get(&instance_id)
            .is_some_and(|(paid_day, paid_tick)| *paid_day == day && *paid_tick >= tick)
        {
            return;
        }
        self.guild_campfires
            .blessed
            .insert(instance_id, (day, tick));
        let limit = campfire_blessing_limit(&data);
        if row.group <= 0 || limit <= 0 {
            return;
        }
        let state = match self.load_campfire_state_for_day(guild_id, day).await {
            Ok(state) => state,
            Err(()) => return,
        };
        let Some(member_ids) = self.campfire_member_ids(guild_id).await else {
            return;
        };
        let mut participants = self
            .sessions
            .values()
            .filter_map(|session| {
                let role = session.role.as_ref()?;
                if role.scene != scene
                    || role.instance_id != instance_id
                    || role.scene_loading
                    || !self.campfire_eligible(role, &member_ids)
                {
                    return None;
                }
                Some(session.id)
            })
            .collect::<Vec<_>>();
        participants.sort_unstable();
        let open_day = self.campfire_open_day(now_secs);
        let mut current = state;
        for session_id in participants {
            let Some(role) = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .cloned()
            else {
                continue;
            };
            if role.scene != scene
                || role.instance_id != instance_id
                || role.scene_loading
                || !self.campfire_eligible(&role, &member_ids)
            {
                continue;
            }
            let count = current.blessings.get(&role.row.id).copied().unwrap_or(0);
            if count >= limit {
                continue;
            }
            let reward = match campfire_stage_reward(&data, &role, &[row.group], open_day) {
                Ok(reward) => reward,
                Err(error) => {
                    warn!(
                        role = role.row.id,
                        error, "campfire blessing reward rejected"
                    );
                    continue;
                }
            };
            let mut next = current.clone();
            next.blessings.insert(role.row.id, count + 1);
            if self
                .commit_campfire_state_with_reward(
                    guild_id,
                    session_id,
                    role.row.id,
                    &next,
                    &reward,
                )
                .await
                .is_ok()
            {
                current = next;
                let info = Self::campfire_player_info_of(Some(&current), role.row.id);
                self.send_game(session_id, MSG_GUILD_CAMPFIRE_PLAYER_INFO, &info);
            }
        }
    }

    async fn campfire_drop_manuals(
        &mut self,
        guild_id: i64,
        instance_id: i64,
        scene: i64,
        dead: [f32; 3],
        member_ids: &HashSet<i64>,
        now_secs: i64,
    ) -> GuildCampFireCreateMonsterFruitNotify {
        let mut notice = GuildCampFireCreateMonsterFruitNotify {
            dead_posiiton: Some(Vec3 {
                x: dead[0],
                y: dead[1],
                z: dead[2],
            }),
            infos: Vec::new(),
        };
        let data = self.world_data.data().clone();
        let Some(npc_row) = data.row("NPCConfig", CAMPFIRE_MANUAL_NPC) else {
            return notice;
        };
        let count = rand::thread_rng().gen_range(1..3);
        let mut bases = Vec::new();
        for _ in 0..count {
            let point_offset = self
                .guild_campfires
                .next_manual_point
                .rem_euclid(CAMPFIRE_MANUAL_POINT_COUNT);
            self.guild_campfires.next_manual_point =
                self.guild_campfires.next_manual_point.wrapping_add(1);
            let point = CAMPFIRE_MANUAL_POINT_BASE + point_offset;
            let angle = rand::thread_rng().gen::<f32>() * std::f32::consts::TAU;
            let position = [
                dead[0] + 1.5 * angle.cos(),
                dead[1],
                dead[2] + 1.5 * angle.sin(),
            ];
            let uid = campfire_room_uid(instance_id, point);
            self.guild_campfires.manuals.insert(
                uid,
                CampfireManual {
                    guild_id,
                    instance_id,
                    position,
                    expire_second: now_secs.saturating_add(CAMPFIRE_MANUAL_LIFE_SECONDS),
                },
            );
            let npc = WorldNpc {
                uid,
                scene,
                kind: WorldNpcKind::Npc,
                npc_id: CAMPFIRE_MANUAL_NPC as i32,
                name: data.text_of(npc_row, "_kName"),
                camp: int(npc_row, "_iCamp") as i32,
                x: position[0],
                y: position[1],
                z: position[2],
                face: 0.0,
                is_kapula_arrival: false,
                entry: Value::Null,
            };
            bases.push(crate::npc_entity(&npc));
            notice.infos.push(CreateMonsterFruitInfo {
                npc_guid: uid,
                create_position: Some(Vec3 {
                    x: position[0],
                    y: position[1],
                    z: position[2],
                }),
            });
        }
        self.campfire_send_manual_aoi(instance_id, scene, member_ids, bases, &[]);
        notice
    }

    async fn campfire_fruit_killed(
        &mut self,
        killer_session_id: u64,
        monster_uid: i64,
        actor: CampfireFruitActor,
        now_secs: i64,
    ) {
        let Some(killer) = self
            .sessions
            .get(&killer_session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return;
        };
        let Some((guild_id, instance_id, scene)) = self.campfire_room_for(&killer).await else {
            return;
        };
        if guild_id != actor.guild_id || instance_id != actor.instance_id {
            return;
        }
        let Some(dead) = self
            .monsters
            .get(&monster_uid)
            .filter(|unit| unit.instance_id == actor.instance_id)
            .map(|unit| unit.pos)
        else {
            return;
        };
        let offset = self.config.utc_offset_seconds;
        let day = activity_day(now_secs, offset);
        let mut state = match self.load_campfire_state_for_day(guild_id, day).await {
            Ok(state) => state,
            Err(()) => return,
        };
        let stage_key = actor.stage as i32;
        let next_count = state
            .fruit_kills
            .get(&stage_key)
            .copied()
            .unwrap_or(0)
            .saturating_add(1);
        state.fruit_kills.insert(stage_key, next_count);
        if self.save_campfire_state(guild_id, &state).await.is_err() {
            return;
        }
        self.guild_campfires.set_state(guild_id, state);
        self.guild_campfires.fruit_actors.remove(&monster_uid);
        let data = self.world_data.data().clone();
        let server_open = self.config.server_open_time_secs as i64;
        let Some(member_ids) = self.campfire_member_ids(guild_id).await else {
            return;
        };
        let open = self.campfire_eligible(&killer, &member_ids)
            && schedule_is_open(&data, offset, server_open, now_secs);
        if open {
            let roll = rand::thread_rng().gen_range(0..10_000);
            let group = campfire_kill_award(&data, actor.stage, actor.npc_id, roll);
            if group > 0 {
                let open_day = self.campfire_open_day(now_secs);
                if let Ok(reward) = campfire_stage_reward(&data, &killer, &[group], open_day) {
                    let _ = self
                        .apply_campfire_reward_only(killer_session_id, killer.row.id, &reward)
                        .await;
                }
            }
        }
        if open && self.campfire_current_stage_at(now_secs) == actor.stage {
            let notice = self
                .campfire_drop_manuals(guild_id, instance_id, scene, dead, &member_ids, now_secs)
                .await;
            if !notice.infos.is_empty() {
                self.send_campfire_to_room(
                    instance_id,
                    scene,
                    &member_ids,
                    MSG_GUILD_CAMPFIRE_FRUIT,
                    &notice,
                );
            }
        }
    }

    async fn campfire_boss_killed(
        &mut self,
        killer_session_id: u64,
        monster_uid: i64,
        room_id: i64,
        now_secs: i64,
    ) {
        let Some(killer) = self
            .sessions
            .get(&killer_session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return;
        };
        let Some((guild_id, instance_id, scene)) = self.campfire_room_for(&killer).await else {
            return;
        };
        if instance_id != room_id {
            return;
        }
        if let Some(unit) = self.monsters.get(&monster_uid) {
            if unit.instance_id != instance_id {
                return;
            }
        }
        let data = self.world_data.data().clone();
        let offset = self.config.utc_offset_seconds;
        let server_open = self.config.server_open_time_secs as i64;
        let Some(member_ids) = self.campfire_member_ids(guild_id).await else {
            return;
        };
        let open = self.campfire_eligible(&killer, &member_ids)
            && schedule_is_open(&data, offset, server_open, now_secs);
        if !open {
            return;
        }
        let day = activity_day(now_secs, offset);
        let mut state = match self.load_campfire_state_for_day(guild_id, day).await {
            Ok(state) => state,
            Err(()) => return,
        };
        if state.boss_dead {
            return;
        }
        state.boss_dead = true;
        if self
            .commit_campfire_state_only(guild_id, &state)
            .await
            .is_err()
        {
            return;
        }
        self.guild_campfires.bosses.remove(&room_id);
        self.send_campfire_to_room(
            instance_id,
            scene,
            &member_ids,
            MSG_GUILD_CAMPFIRE_BOSS_DEAD,
            &GuildCampFireBossDeadNotify {},
        );
        self.send_campfire_to_room(
            instance_id,
            scene,
            &member_ids,
            MSG_GUILD_CAMPFIRE_HURRAY,
            &GuildCampFireHurrayNotify {
                hurray_type: GuildCampFireHurrayType::Fireworks as i32,
            },
        );
    }

    /// Bridge for the world kill path (reported `lib.rs` wiring): an NPC template fruit
    /// monster or the campfire boss just died.
    #[allow(dead_code)]
    pub(crate) async fn guild_campfire_monster_killed(
        &mut self,
        killer_session_id: u64,
        monster_uid: i64,
    ) -> bool {
        self.guild_campfire_monster_killed_at(
            killer_session_id,
            monster_uid,
            crate::now_secs() as i64,
        )
        .await
    }

    #[allow(dead_code)]
    pub(crate) async fn guild_campfire_on_monster_killed_at(
        &mut self,
        killer_session_id: u64,
        monster_uid: i64,
        now_secs: i64,
    ) -> bool {
        self.guild_campfire_monster_killed_at(killer_session_id, monster_uid, now_secs)
            .await
    }

    /// Clock-injected kill bridge for tests.
    pub(crate) async fn guild_campfire_monster_killed_at(
        &mut self,
        killer_session_id: u64,
        monster_uid: i64,
        now_secs: i64,
    ) -> bool {
        if let Some(actor) = self.guild_campfires.fruit_actors.get(&monster_uid).copied() {
            self.campfire_fruit_killed(killer_session_id, monster_uid, actor, now_secs)
                .await;
            return true;
        }
        let boss_room = self
            .guild_campfires
            .bosses
            .iter()
            .find_map(|(&room, &uid)| (uid == monster_uid).then_some(room));
        if let Some(room_id) = boss_room {
            self.campfire_boss_killed(killer_session_id, monster_uid, room_id, now_secs)
                .await;
            return true;
        }
        false
    }

    async fn campfire_expire_manuals(&mut self, live_ids: &HashSet<i64>, now_secs: i64) {
        let expired = self
            .guild_campfires
            .manuals
            .iter()
            .filter(|(_, manual)| {
                manual.expire_second <= now_secs || !live_ids.contains(&manual.instance_id)
            })
            .map(|(&uid, manual)| (uid, *manual))
            .collect::<Vec<_>>();
        for (uid, manual) in expired {
            self.guild_campfires.manuals.remove(&uid);
            if !live_ids.contains(&manual.instance_id) {
                continue;
            }
            let Some(member_ids) = self.campfire_member_ids(manual.guild_id).await else {
                continue;
            };
            let scene = self.campfire_scene();
            self.campfire_send_manual_aoi(
                manual.instance_id,
                scene,
                &member_ids,
                Vec::new(),
                &[uid],
            );
        }
    }

    async fn campfire_manual_interact(
        &mut self,
        session_id: u64,
        req: &NpcInteractionReq,
        now_secs: i64,
    ) -> i32 {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return ERROR_NPC_MISSING;
        };
        if i64::from(req.interaction_id) != CAMPFIRE_MANUAL_INTERACTION {
            return ERROR_NPC_PARAMETER;
        }
        let Some(manual) = self.guild_campfires.manuals.get(&req.npc_uid).copied() else {
            return ERROR_NPC_MISSING;
        };
        let Some((guild_id, instance_id, scene)) = self.campfire_room_for(&role).await else {
            return ERROR_NPC_MISSING;
        };
        if manual.guild_id != guild_id || manual.instance_id != instance_id {
            return ERROR_NPC_MISSING;
        }
        let data = self.world_data.data().clone();
        let open = schedule_is_open(
            &data,
            self.config.utc_offset_seconds,
            self.config.server_open_time_secs as i64,
            now_secs,
        );
        let stage = self.campfire_current_stage_at(now_secs);
        if !open || !(CAMPFIRE_SHOW_STAGE_MIN..=CAMPFIRE_SHOW_STAGE_MAX).contains(&stage) {
            return ERROR_FEATURE_UNAVAILABLE;
        }
        if !within_horizontal_reach(role.pos, manual.position, CAMPFIRE_MANUAL_REACH) {
            return ERROR_NPC_TOO_FAR;
        }
        if campfire_transform_of(&data, &role).is_some() {
            return ERROR_REWARD_CLAIMED;
        }
        let buffs = campfire_transform_buffs(&data);
        if buffs.is_empty() {
            return ERROR_REWARD_MISSING;
        }
        let buff_id = buffs[rand::thread_rng().gen_range(0..buffs.len())];
        let Some(member_ids) = self.campfire_member_ids(guild_id).await else {
            return ERROR_NOT_IN_GUILD;
        };
        self.guild_campfires.manuals.remove(&req.npc_uid);
        self.campfire_send_manual_aoi(instance_id, scene, &member_ids, Vec::new(), &[req.npc_uid]);
        let timeout_secs =
            campfire_manual_lifetime_secs(&data).clamp(1, i64::from(i32::MAX) / 1_000);
        let duration_ms = timeout_secs
            .saturating_mul(1_000)
            .clamp(1_000, i64::from(i32::MAX));
        let now_ms = now_secs.max(0) as u64 * 1_000;
        let source_id = role.row.id;
        let config_id = buff_id as i32;
        let change = if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            Some(crate::add_buff(
                &mut role.buffs,
                &data,
                crate::BuffPlacement {
                    config_id,
                    duration_ms,
                    source_id,
                    shield_per_pile: 0,
                    periodic_source: None,
                },
                &mut self.buff_serial,
                now_ms,
            ))
        } else {
            None
        };
        if let Some(change) = change {
            if !change.removed.is_empty() {
                self.publish_buff_removed(session_id, &change.removed);
            }
            if let Some(buff) = change.added {
                self.publish_buff_added(session_id, &buff);
            }
            self.rebuild_player_properties(session_id);
            self.publish_player_stats(session_id, false);
        }
        0
    }

    /// Upstream `DeliverCoalAsync`: state commits before the in-memory coal is spent.
    async fn campfire_deliver_coal(
        &mut self,
        session_id: u64,
        guild_id: i64,
        role: &RoleInWorld,
        now_secs: i64,
    ) -> i32 {
        let data = self.world_data.data().clone();
        let now_ms = now_secs.max(0) as u64 * 1_000;
        let Some(coal) = campfire_carry_buff(&data, role, now_ms) else {
            return ERROR_NPC_PARAMETER;
        };
        let exp = data
            .table("CampFireSeed")
            .values()
            .find(|row| int(row, "_iBuffid") == i64::from(coal.config_id))
            .map(|row| int(row, "_iExp"))
            .unwrap_or(0);
        if exp <= 0 {
            return ERROR_REWARD_MISSING;
        }
        let day = activity_day(now_secs, self.config.utc_offset_seconds);
        let mut next = match self.load_campfire_state_for_day(guild_id, day).await {
            Ok(state) => state,
            Err(()) => return ERROR_UNKNOWN,
        };
        next.exp = next.exp.saturating_add(exp).min(campfire_max_exp(&data));
        let count = next.delivered.entry(role.row.id).or_default();
        *count = count.saturating_add(1);
        next.carried_seed_buffs.remove(&role.row.id);
        if self.save_campfire_state(guild_id, &next).await.is_err() {
            return ERROR_UNKNOWN;
        }
        self.guild_campfires.set_state(guild_id, next.clone());
        let removed = if let Some(current) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            let before = current.buffs.len();
            current.buffs.retain(|buff| buff.guid != coal.guid);
            before != current.buffs.len()
        } else {
            false
        };
        self.guild_campfires.buff_leases.remove(&(role.row.id, 1));
        if removed {
            self.publish_buff_removed(session_id, &[coal.guid]);
            self.rebuild_player_properties(session_id);
            self.publish_player_stats(session_id, false);
        }
        self.send_game(
            session_id,
            MSG_GUILD_CAMPFIRE_PLAYER_INFO,
            &Self::campfire_player_info_of(Some(&next), role.row.id),
        );
        0
    }

    /// Upstream `AddSeedAsync`: a seed becomes the configured indefinite carry buff, not EXP.
    async fn campfire_add_seed(
        &mut self,
        session_id: u64,
        guild_id: i64,
        instance_id: i64,
        role: &RoleInWorld,
        point_id: i32,
        now_secs: i64,
    ) -> i32 {
        let data = self.world_data.data().clone();
        let seed_id = 1 + (point_id - CAMPFIRE_SEED_POINT_BASE) % 3;
        let carry = data
            .row("CampFireSeed", i64::from(seed_id))
            .map(|row| int(row, "_iBuffid"))
            .unwrap_or(0);
        if carry <= 0
            || !data
                .row("BuffConfig", carry)
                .is_some_and(|row| int(row, "_iBuffID") == CAMPFIRE_CARRY_GROUP)
        {
            return ERROR_REWARD_MISSING;
        }
        let config_id = match i32::try_from(carry) {
            Ok(config_id) => config_id,
            Err(_) => return ERROR_REWARD_MISSING,
        };
        let day = activity_day(now_secs, self.config.utc_offset_seconds);
        let mut next = match self.load_campfire_state_for_day(guild_id, day).await {
            Ok(state) => state,
            Err(()) => return ERROR_UNKNOWN,
        };
        let collected = next.seeds.entry(role.row.id).or_default();
        if collected.contains(&point_id) {
            return ERROR_REWARD_CLAIMED;
        }
        if collected.len() >= campfire_max_seeds(&data) as usize
            || next.exp >= campfire_max_exp(&data)
        {
            return ERROR_REWARD_CLAIMED;
        }
        let now_ms = now_secs.max(0) as u64 * 1_000;
        if campfire_carry_buff(&data, role, now_ms).is_some() {
            return ERROR_REWARD_CLAIMED;
        }
        collected.insert(point_id);
        next.carried_seed_buffs.insert(role.row.id, config_id);
        if self.save_campfire_state(guild_id, &next).await.is_err() {
            return ERROR_UNKNOWN;
        }
        self.guild_campfires.set_state(guild_id, next.clone());
        self.campfire_install_buff(
            session_id,
            1,
            CampfireBuffKind::LiveCoal,
            i64::from(config_id),
            now_ms,
        );
        let uid = campfire_room_uid(instance_id, point_id);
        self.send_game(
            session_id,
            crate::msg_id::SYNC_AOI_VIEW,
            &AoIViewChangeData {
                leave_aoi: vec![uid as u64],
                ..Default::default()
            },
        );
        self.send_game(
            session_id,
            MSG_GUILD_CAMPFIRE_PLAYER_INFO,
            &Self::campfire_player_info_of(Some(&next), role.row.id),
        );
        0
    }

    async fn campfire_dynamic_interact(
        &mut self,
        session_id: u64,
        req: &NpcInteractionReq,
        now_secs: i64,
    ) -> i32 {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return ERROR_NPC_MISSING;
        };
        let Some((guild_id, instance_id, scene)) = self.campfire_room_for(&role).await else {
            return ERROR_NPC_MISSING;
        };
        let Some(point_id) = campfire_uid_point(instance_id, req.npc_uid) else {
            return ERROR_NPC_MISSING;
        };
        let data = self.world_data.data().clone();
        let Some(member_ids) = self.campfire_member_ids(guild_id).await else {
            return ERROR_NOT_IN_GUILD;
        };
        let stage = self.campfire_current_stage_at(now_secs);
        if !self.campfire_eligible(&role, &member_ids)
            || !schedule_is_open(
                &data,
                self.config.utc_offset_seconds,
                self.config.server_open_time_secs as i64,
                now_secs,
            )
            || !(1..OVER_STAGE).contains(&stage)
        {
            return ERROR_FEATURE_UNAVAILABLE;
        }
        if point_id == CAMPFIRE_FIRE_POINT_ID as i32 {
            if req.interaction_id as i64 != CAMPFIRE_FIRE_INTERACTION {
                return ERROR_NPC_PARAMETER;
            }
            let Some(fire) = campfire_fire_point(&data, scene) else {
                return ERROR_NPC_PARAMETER;
            };
            if !within_horizontal_reach(role.pos, fire, CAMPFIRE_FIRE_REACH) {
                return ERROR_NPC_TOO_FAR;
            }
            return self
                .campfire_deliver_coal(session_id, guild_id, &role, now_secs)
                .await;
        }
        if point_id == CAMPFIRE_HOST_POINT_ID as i32 {
            if req.interaction_id as i64 != CAMPFIRE_HOST_INTERACTION {
                return ERROR_NPC_PARAMETER;
            }
            let Some(fire) = campfire_fire_point(&data, scene) else {
                return ERROR_NPC_MISSING;
            };
            if campfire_spawn_face(&data, CAMPFIRE_HOST_NPC).is_none() {
                return ERROR_NPC_MISSING;
            }
            return if within_horizontal_reach(
                role.pos,
                campfire_host_point(&self.world_data, scene, fire),
                campfire_host_reach(&data),
            ) {
                0
            } else {
                ERROR_NPC_TOO_FAR
            };
        }
        if (CAMPFIRE_SEED_POINT_BASE..CAMPFIRE_SEED_POINT_BASE + campfire_max_seeds(&data) as i32)
            .contains(&point_id)
        {
            let Some((_, position)) = campfire_seed_at(&self.world_data, scene, point_id) else {
                return ERROR_NPC_MISSING;
            };
            if stage != 1 {
                return ERROR_FEATURE_UNAVAILABLE;
            }
            if req.interaction_id as i64 != campfire_seed_interaction(point_id) {
                return ERROR_NPC_PARAMETER;
            }
            if !within_horizontal_reach(role.pos, position, CAMPFIRE_SEED_REACH) {
                return ERROR_NPC_TOO_FAR;
            }
            return self
                .campfire_add_seed(session_id, guild_id, instance_id, &role, point_id, now_secs)
                .await;
        }
        ERROR_NPC_MISSING
    }

    fn campfire_interaction_point(instance_id: i64, uid: i64) -> Option<i32> {
        let point = campfire_uid_point(instance_id, uid)?;
        let dynamic = point == CAMPFIRE_FIRE_POINT_ID as i32
            || point == CAMPFIRE_BOWL_POINT_ID as i32
            || point == CAMPFIRE_HOST_POINT_ID as i32
            || (CAMPFIRE_SEED_POINT_BASE
                ..CAMPFIRE_SEED_POINT_BASE + CAMPFIRE_MAX_SEEDS_LIMIT as i32)
                .contains(&point)
            || (CAMPFIRE_MANUAL_POINT_BASE
                ..CAMPFIRE_MANUAL_POINT_BASE + CAMPFIRE_MANUAL_POINT_COUNT)
                .contains(&point);
        dynamic.then_some(point)
    }

    /// True when 32700 targets a campfire manual, seed, fire, bowl or host in this room.
    /// The existing lib.rs bridge keeps its name; it now dispatches the whole dynamic set.
    pub(crate) fn campfire_manual_interaction_applies(&self, session_id: u64, body: &[u8]) -> bool {
        let Ok(req) = NpcInteractionReq::decode(body) else {
            return false;
        };
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return false;
        };
        role.instance_id > 0
            && Self::campfire_interaction_point(role.instance_id, req.npc_uid).is_some()
    }

    /// 32700 dynamic campfire interaction bridge (reported `lib.rs` wiring).
    pub(crate) async fn guild_campfire_manual_interact_at(
        &mut self,
        session_id: u64,
        body: &[u8],
        now_secs: i64,
    ) -> Result<(), String> {
        let req = NpcInteractionReq::decode(body).map_err(|_| "bad NpcInteractionReq")?;
        let result = if campfire_manual_point(req.npc_uid) {
            self.campfire_manual_interact(session_id, &req, now_secs)
                .await
        } else {
            self.campfire_dynamic_interact(session_id, &req, now_secs)
                .await
        };
        self.send_game(
            session_id,
            crate::msg_id::NPC_INTERACTION,
            &NpcInteractionRsp {
                result,
                req: Some(req),
            },
        );
        Ok(())
    }

    fn guild_campfire_store(&self) -> GuildCampfireStore {
        GuildCampfireStore::new(Arc::clone(self.roles.db()))
    }

    async fn save_campfire_state(
        &self,
        guild_id: i64,
        state: &GuildCampfireState,
    ) -> Result<(), ()> {
        let encoded = encode_campfire_state(guild_id, state)?;
        match self.guild_campfire_store().save(guild_id, encoded).await {
            Ok(()) => Ok(()),
            Err(error) => {
                warn!(guild = guild_id, %error, "campfire state save failed");
                Err(())
            }
        }
    }

    async fn save_campfire_state_with_bag(
        &self,
        guild_id: i64,
        state: &GuildCampfireState,
        role_id: i64,
        items: Vec<ItemRow>,
        currency: Vec<(i32, i64)>,
    ) -> Result<(), ()> {
        let encoded = encode_campfire_state(guild_id, state)?;
        match self
            .guild_campfire_store()
            .save_with_bag(guild_id, encoded, role_id, items, currency)
            .await
        {
            Ok(()) => Ok(()),
            Err(error) => {
                warn!(guild = guild_id, role = role_id, %error, "campfire fuel commit failed");
                Err(())
            }
        }
    }

    async fn save_campfire_state_with_reward(
        &self,
        guild_id: i64,
        state: &GuildCampfireState,
        role_id: i64,
        reward: &CampfireStagedReward,
    ) -> Result<(), ()> {
        let encoded = encode_campfire_state(guild_id, state)?;
        match self
            .guild_campfire_store()
            .save_with_reward(
                guild_id,
                encoded,
                role_id,
                reward.level,
                reward.exp,
                reward.job_level,
                reward.job_exp,
                reward.items.clone(),
                reward.currency.clone(),
            )
            .await
        {
            Ok(()) => Ok(()),
            Err(error) => {
                warn!(guild = guild_id, role = role_id, %error, "campfire reward commit failed");
                Err(())
            }
        }
    }

    /// Read-only exact-day load used by relog helpers: no rollover, reset or implicit write.
    async fn read_campfire_state_for_day(
        &self,
        guild_id: i64,
        day: i64,
    ) -> Result<Option<GuildCampfireState>, ()> {
        let blob = self
            .guild_campfire_store()
            .load(guild_id)
            .await
            .map_err(|error| {
                warn!(guild = guild_id, %error, "campfire resync state load failed");
            })?;
        match blob {
            Some(bytes) => {
                let state = GuildCampfireState::decode_json(&bytes).map_err(|error| {
                    warn!(guild = guild_id, %error, "campfire resync state is corrupt");
                })?;
                Ok((state.day == day).then_some(state))
            }
            None => Ok(None),
        }
    }

    async fn load_campfire_state_for_day(
        &mut self,
        guild_id: i64,
        day: i64,
    ) -> Result<GuildCampfireState, ()> {
        let blob = match self.guild_campfire_store().load(guild_id).await {
            Ok(blob) => blob,
            Err(error) => {
                warn!(guild = guild_id, %error, "campfire state load failed");
                return Err(());
            }
        };
        let stored = match blob {
            Some(bytes) => match GuildCampfireState::decode_json(&bytes) {
                Ok(state) => state,
                Err(error) => {
                    warn!(guild = guild_id, %error, "campfire state is corrupt");
                    return Err(());
                }
            },
            None => GuildCampfireState {
                day,
                ..GuildCampfireState::default()
            },
        };
        let state = if stored.day == day {
            stored
        } else {
            let next = GuildCampfireState {
                day,
                ..GuildCampfireState::default()
            };
            self.save_campfire_state(guild_id, &next).await?;
            next
        };
        self.guild_campfires.set_state(guild_id, state.clone());
        Ok(state)
    }

    async fn prepare_campfire_day(&mut self, guild_id: i64, day: i64) -> Result<(), ()> {
        self.load_campfire_state_for_day(guild_id, day)
            .await
            .map(|_| ())
    }

    /// Drops the in-memory state and its persisted row (guild disband cleanup).
    pub(crate) async fn delete_guild_campfire(
        &mut self,
        guild_id: i64,
    ) -> Result<bool, ro3_db::DbError> {
        self.guild_campfires.remove_guild(guild_id);
        let result = self.guild_campfire_store().delete(guild_id).await;
        if let Err(ref error) = result {
            warn!(guild = guild_id, %error, "campfire state delete failed");
        }
        result
    }

    fn campfire_current_stage_at(&self, now_secs: i64) -> i64 {
        let data = self.world_data.data();
        let offset = self.config.utc_offset_seconds;
        let server_open = self.config.server_open_time_secs as i64;
        let start = activity_start_time(data, offset, server_open, now_secs);
        CampfireTimeline::from_data(data).current_stage(start, now_secs)
    }

    fn campfire_stage_info_for(
        &self,
        guild_id: i64,
        stage: i64,
        now_secs: i64,
    ) -> GuildCampFireStageInfo {
        let state = self.guild_campfires.state(guild_id);
        self.campfire_stage_info_with_state(guild_id, stage, now_secs, state)
    }

    fn campfire_stage_info_with_state(
        &self,
        guild_id: i64,
        stage: i64,
        now_secs: i64,
        state: Option<&GuildCampfireState>,
    ) -> GuildCampFireStageInfo {
        let data = self.world_data.data();
        let offset = self.config.utc_offset_seconds;
        let server_open = self.config.server_open_time_secs as i64;
        let start_time = activity_start_time(data, offset, server_open, now_secs);
        let day = activity_day(now_secs, offset);
        let boss_dead = state.map(|state| state.boss_dead).unwrap_or(false);
        let mut info = GuildCampFireStageInfo {
            now_stage: stage,
            start_time,
            now_henshin_type: campfire_henshin_type(data, guild_id, stage, day),
            boss_dead,
            now_show_info: None,
        };
        if (CAMPFIRE_SHOW_STAGE_MIN..=CAMPFIRE_SHOW_STAGE_MAX).contains(&stage) {
            let show = campfire_show(data, guild_id, stage, day);
            if show > 0 {
                let timeline = CampfireTimeline::from_data(data);
                info.now_show_info = Some(GuildCampFireShowInfo {
                    r#type: GuildCampFireShowType::Show as i32,
                    param: show,
                    start_time_stamp: start_time
                        .saturating_add(timeline.phase_start_ms(stage) / 1_000),
                });
            }
        }
        info
    }

    /// 83242 `GetGuildCampFireReq`.
    pub(crate) async fn guild_campfire_info(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        self.guild_campfire_info_at(session_id, body, crate::now_secs() as i64)
            .await
    }

    /// Clock-injected form of [`Self::guild_campfire_info`] for tests.
    pub(crate) async fn guild_campfire_info_at(
        &mut self,
        session_id: u64,
        body: &[u8],
        now_secs: i64,
    ) -> Result<(), String> {
        let _ = GetGuildCampFireReq::decode(body).map_err(|_| "bad GetGuildCampFireReq")?;
        let rsp = self.campfire_info_rsp(session_id, now_secs).await;
        self.send_game(session_id, MSG_GUILD_CAMPFIRE_INFO, &rsp);
        Ok(())
    }

    async fn campfire_info_rsp(&mut self, session_id: u64, now_secs: i64) -> GetGuildCampFireRsp {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return GetGuildCampFireRsp::default();
        };
        let Some((guild_id, _instance_id, _scene)) = self.campfire_room_for(&role).await else {
            return GetGuildCampFireRsp::default();
        };
        let data = self.world_data.data().clone();
        let Some(member_ids) = self.campfire_member_ids(guild_id).await else {
            return GetGuildCampFireRsp::default();
        };
        let eligible = self.campfire_eligible(&role, &member_ids);
        let open = eligible
            && schedule_is_open(
                &data,
                self.config.utc_offset_seconds,
                self.config.server_open_time_secs as i64,
                now_secs,
            );
        if !open {
            return GetGuildCampFireRsp::default();
        }
        let day = activity_day(now_secs, self.config.utc_offset_seconds);
        if self.prepare_campfire_day(guild_id, day).await.is_err() {
            return GetGuildCampFireRsp::default();
        }
        let stage = self.campfire_current_stage_at(now_secs);
        // CampFireProbability/CampFirePosition/CampFireAffixPool are empty exports; no
        // modifiers are invented.
        GetGuildCampFireRsp {
            now_stage_info: Some(self.campfire_stage_info_for(guild_id, stage, now_secs)),
            show_list: campfire_show_list(&data),
            ..Default::default()
        }
    }

    fn campfire_send_performance_to_room(
        &self,
        instance_id: i64,
        scene: i64,
        message: &InteractChangeNtf,
    ) {
        for session in self.sessions.values() {
            if session.role.as_ref().is_some_and(|role| {
                role.scene == scene && role.instance_id == instance_id && !role.scene_loading
            }) {
                self.send_game(session.id, MSG_INTERACT_CHANGE_NTF, message);
            }
        }
    }

    /// Upstream `PerformFuelAsync`: only fully authored performance/status rows are sent.
    async fn campfire_perform_fuel(
        &mut self,
        instance_id: i64,
        scene: i64,
        role_id: i64,
        fuel_id: i64,
        now_secs: i64,
    ) {
        let data = self.world_data.data().clone();
        let Some(fuel) = data.row("CampFireFuel", fuel_id) else {
            return;
        };
        let Some(show) = data.row("InteractPerformance", int(fuel, "_iInteractPerformId")) else {
            return;
        };
        let status_id = int(show, "_iGameStatusId");
        let Some(status) = data.row("GameplayStatusConfig", status_id) else {
            return;
        };
        let state_type = int(status, "_iStatusType");
        if state_type <= 0 || state_type > i64::from(i32::MAX) {
            return;
        }
        let now_ms = now_secs.max(0) as u64 * 1_000;
        let end_ms = now_ms.saturating_add(int(show, "_iAnimTime").max(0) as u64);
        self.guild_campfires
            .performances
            .insert(role_id, (instance_id, end_ms));
        self.campfire_send_performance_to_room(
            instance_id,
            scene,
            &InteractChangeNtf {
                uid: role_id,
                data_info: Some(InteractInfo {
                    e_type: state_type as i32,
                    state_id: status_id,
                    active_obj_id: campfire_fire_uid(instance_id),
                    ..Default::default()
                }),
                interrupt: false,
            },
        );
    }

    fn campfire_finish_performances(&mut self, now_secs: i64) {
        let now_ms = now_secs.max(0) as u64 * 1_000;
        let due = self
            .guild_campfires
            .performances
            .iter()
            .filter_map(|(&role_id, &(instance_id, end_ms))| {
                (end_ms <= now_ms).then_some((role_id, instance_id))
            })
            .collect::<Vec<_>>();
        for (role_id, instance_id) in due {
            self.guild_campfires.performances.remove(&role_id);
            self.campfire_send_performance_to_room(
                instance_id,
                self.campfire_scene(),
                &InteractChangeNtf {
                    uid: role_id,
                    data_info: Some(InteractInfo {
                        e_type: 0,
                        ..Default::default()
                    }),
                    interrupt: false,
                },
            );
        }
    }

    /// 83243 `GuildCampFireAddAccelerantReq`.
    pub(crate) async fn guild_campfire_add_accelerant(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        self.guild_campfire_add_accelerant_at(session_id, body, crate::now_secs() as i64)
            .await
    }

    /// Clock-injected form of [`Self::guild_campfire_add_accelerant`] for tests.
    pub(crate) async fn guild_campfire_add_accelerant_at(
        &mut self,
        session_id: u64,
        body: &[u8],
        now_secs: i64,
    ) -> Result<(), String> {
        let req = GuildCampFireAddAccelerantReq::decode(body)
            .map_err(|_| "bad GuildCampFireAddAccelerantReq")?;
        let actor = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned();
        let result = self
            .campfire_add_accelerant(session_id, &req, now_secs)
            .await;
        self.send_game(
            session_id,
            MSG_GUILD_CAMPFIRE_ACCELERANT,
            &GuildCampFireAddAccelerantRsp { result },
        );
        if result == 0 {
            if let Some(actor) = actor {
                if let Some((_, instance_id, scene)) = self.campfire_room_for(&actor).await {
                    self.campfire_perform_fuel(
                        instance_id,
                        scene,
                        actor.row.id,
                        req.acceleant_cfg_id,
                        now_secs,
                    )
                    .await;
                }
            }
        }
        Ok(())
    }

    async fn campfire_add_accelerant(
        &mut self,
        session_id: u64,
        req: &GuildCampFireAddAccelerantReq,
        now_secs: i64,
    ) -> i32 {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return ERROR_FEATURE_UNAVAILABLE;
        };
        let Some((guild_id, instance_id, _scene)) = self.campfire_room_for(&role).await else {
            return ERROR_FEATURE_UNAVAILABLE;
        };
        let data = self.world_data.data().clone();
        let Some(member_ids) = self.campfire_member_ids(guild_id).await else {
            return ERROR_FEATURE_UNAVAILABLE;
        };
        if !self.campfire_eligible(&role, &member_ids) {
            return ERROR_FEATURE_UNAVAILABLE;
        }
        let offset = self.config.utc_offset_seconds;
        let server_open = self.config.server_open_time_secs as i64;
        let open = schedule_is_open(&data, offset, server_open, now_secs);
        let stage = self.campfire_current_stage_at(now_secs);
        if !open || !(1..=4).contains(&stage) {
            return ERROR_FEATURE_UNAVAILABLE;
        }
        if req.camp_fire_id != campfire_fire_uid(instance_id) {
            return ERROR_NPC_MISSING;
        }
        let Some(fire) = campfire_fire_point(&data, self.campfire_scene()) else {
            return ERROR_NPC_TOO_FAR;
        };
        if !within_horizontal_reach(role.pos, fire, CAMPFIRE_FIRE_REACH) {
            return ERROR_NPC_TOO_FAR;
        }
        let Some(fuel) = data.row("CampFireFuel", req.acceleant_cfg_id) else {
            return ERROR_PARAMETER;
        };
        let item = int(fuel, "_iItemId");
        let quality = int(fuel, "_iQuality");
        if item <= 0 || quality <= 0 || data.row("ItemConfig", item).is_none() {
            return ERROR_REWARD_MISSING;
        }
        let day = activity_day(now_secs, offset);
        let state = match self.load_campfire_state_for_day(guild_id, day).await {
            Ok(state) => state,
            Err(()) => return ERROR_UNKNOWN,
        };
        let current_exp = state.exp;
        if current_exp >= campfire_max_exp(&data) {
            return ERROR_REWARD_CLAIMED;
        }
        // (inferred upstream) fuel quality advances the same 1/4/10 EXP scale as CampFireSeed.
        let seed_exp = data
            .row("CampFireSeed", quality)
            .map(|row| int(row, "_iExp"))
            .unwrap_or(0);
        if seed_exp <= 0 {
            return ERROR_REWARD_MISSING;
        }
        let item_entry = item as i32;
        let (next_items, next_currency) =
            match crate::pay_exchange_costs(&data, &role.items, &role.currency, &[(item_entry, 1)])
            {
                Ok(paid) => paid,
                Err(code) => return code,
            };
        let still_valid = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .is_some_and(|current| {
                current.row.id == role.row.id
                    && current.scene == role.scene
                    && current.instance_id == role.instance_id
                    && !current.scene_loading
            });
        if !still_valid {
            return crate::ERROR_NOT_IN_GUILD;
        }
        let mut next = state;
        next.exp = current_exp
            .saturating_add(seed_exp)
            .min(campfire_max_exp(&data));
        *next.fuel_count.entry(role.row.id).or_default() += 1;
        if self
            .save_campfire_state_with_bag(
                guild_id,
                &next,
                role.row.id,
                next_items.clone(),
                next_currency.clone(),
            )
            .await
            .is_err()
        {
            return ERROR_UNKNOWN;
        }
        if let Some(current) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            current.items = next_items;
            current.currency = next_currency;
        }
        self.guild_campfires.set_state(guild_id, next);
        0
    }

    /// Wire into `LoopState::tick`: advances the automatic stage timeline and pushes
    /// 83241/83248 once per room and day.
    pub(crate) async fn tick_guild_campfires(&mut self) {
        self.tick_guild_campfires_at(crate::now_secs() as i64).await;
    }

    /// Clock-injected form of [`Self::tick_guild_campfires`] for tests.
    pub(crate) async fn tick_guild_campfires_at(&mut self, now_secs: i64) {
        // Upstream Tick runs its room scan at most once per wall-clock second.
        if self.guild_campfires.last_tick_second == Some(now_secs) {
            return;
        }
        self.guild_campfires.last_tick_second = Some(now_secs);
        self.campfire_finish_performances(now_secs);

        let scene = self.campfire_scene();
        let data = self.world_data.data().clone();
        let offset = self.config.utc_offset_seconds;
        let server_open = self.config.server_open_time_secs as i64;
        let day = activity_day(now_secs, offset);

        let mut live_rooms = self
            .guild_home_data
            .iter()
            .filter(|(instance_id, home)| {
                home.scene == scene
                    && self.guild_home_instances.get(&home.guild_id) == Some(*instance_id)
                    && self.sessions.values().any(|session| {
                        session.role.as_ref().is_some_and(|role| {
                            role.scene == scene
                                && role.instance_id == **instance_id
                                && !role.scene_loading
                        })
                    })
            })
            .map(|(instance_id, home)| (home.guild_id, *instance_id))
            .collect::<Vec<_>>();
        live_rooms.sort_unstable();

        let live_ids = live_rooms
            .iter()
            .map(|(_, instance_id)| *instance_id)
            .collect::<HashSet<_>>();
        let stale_rooms = self
            .guild_campfires
            .rooms
            .keys()
            .copied()
            .chain(
                self.guild_campfires
                    .prize_posted
                    .iter()
                    .map(|(room, _, _)| *room),
            )
            .chain(self.guild_campfires.blessed.keys().copied())
            .chain(self.guild_campfires.event_day.keys().copied())
            .chain(self.guild_campfires.bosses.keys().copied())
            .chain(
                self.guild_campfires
                    .fruit_actors
                    .values()
                    .map(|actor| actor.instance_id),
            )
            .chain(
                self.guild_campfires
                    .manuals
                    .values()
                    .map(|manual| manual.instance_id),
            )
            .filter(|instance_id| !live_ids.contains(instance_id))
            .collect::<HashSet<_>>();
        for instance_id in stale_rooms {
            self.guild_campfires.forget_room(instance_id);
        }
        self.guild_campfires
            .rooms
            .retain(|instance_id, _| live_ids.contains(instance_id));

        if live_rooms.is_empty() {
            return;
        }
        self.campfire_expire_manuals(&live_ids, now_secs).await;

        let open = schedule_is_open(&data, offset, server_open, now_secs);
        let stage = if open {
            self.campfire_current_stage_at(now_secs)
        } else {
            OVER_STAGE
        };
        // Upstream: `if (stage < 1) return;` (before the first StageStart).
        if stage < 1 {
            for &(guild_id, instance_id) in &live_rooms {
                self.campfire_reconcile_room_buffs_at(
                    guild_id,
                    instance_id,
                    scene,
                    OVER_STAGE,
                    false,
                    now_secs,
                )
                .await;
            }
            return;
        }

        for &(guild_id, instance_id) in &live_rooms {
            self.campfire_reconcile_room_buffs_at(
                guild_id,
                instance_id,
                scene,
                stage,
                open,
                now_secs,
            )
            .await;
            let previous = self
                .guild_campfires
                .rooms
                .get(&instance_id)
                .filter(|progress| progress.guild_id == guild_id && progress.day == day)
                .map(|progress| progress.stage);
            let seen = previous.unwrap_or(0);
            let fresh = previous.is_none();
            if stage == OVER_STAGE && seen == 0 {
                self.guild_campfires.rooms.insert(
                    instance_id,
                    RoomCampfireProgress {
                        guild_id,
                        day,
                        stage: 0,
                    },
                );
                continue;
            }
            if stage == seen {
                continue;
            }
            let Some(member_ids) = self.campfire_member_ids(guild_id).await else {
                continue;
            };
            if stage != OVER_STAGE {
                if self.prepare_campfire_day(guild_id, day).await.is_err() {
                    continue;
                }
                if fresh {
                    self.campfire_reset_room_transient(instance_id, scene, &member_ids);
                    self.guild_campfires.event_day.insert(instance_id, day);
                }
                let info = self.campfire_stage_info_for(guild_id, stage, now_secs);
                let state = self.guild_campfires.state(guild_id).cloned();
                for session_id in self.campfire_room_targets(instance_id, scene, &member_ids) {
                    let role = self.sessions[&session_id]
                        .role
                        .as_ref()
                        .expect("target role");
                    let collected = if stage == 1 {
                        state
                            .as_ref()
                            .and_then(|state| state.seeds.get(&role.row.id))
                    } else {
                        None
                    };
                    let view = self.campfire_stage_view(instance_id, stage, seen, collected);
                    if !view.bases.is_empty() || !view.leave_aoi.is_empty() {
                        self.send_game(session_id, crate::msg_id::SYNC_AOI_VIEW, &view);
                    }
                    self.send_game(session_id, MSG_GUILD_CAMPFIRE_STAGE, &info);
                }
                self.campfire_stage_enter(guild_id, instance_id, scene, stage, day, now_secs)
                    .await;
            } else {
                self.campfire_reset_room_transient(instance_id, scene, &member_ids);
                for session_id in self.campfire_room_targets(instance_id, scene, &member_ids) {
                    let view = self.campfire_stage_view(instance_id, stage, seen, None);
                    if !view.bases.is_empty() || !view.leave_aoi.is_empty() {
                        self.send_game(session_id, crate::msg_id::SYNC_AOI_VIEW, &view);
                    }
                    self.send_game(
                        session_id,
                        MSG_GUILD_CAMPFIRE_FINISH,
                        &GuildCampFireFinishNotify {},
                    );
                }
                self.guild_campfires.event_day.remove(&instance_id);
            }
            self.guild_campfires.rooms.insert(
                instance_id,
                RoomCampfireProgress {
                    guild_id,
                    day,
                    stage,
                },
            );
        }

        for &(guild_id, instance_id) in &live_rooms {
            if (CAMPFIRE_SHOW_STAGE_MIN..=CAMPFIRE_SHOW_STAGE_MAX).contains(&stage) {
                self.campfire_run_buff_draw(guild_id, instance_id, scene, stage, day, now_secs)
                    .await;
                self.campfire_run_prize_draw(guild_id, instance_id, scene, stage, day, now_secs)
                    .await;
                let start = activity_start_time(&data, offset, server_open, now_secs);
                let wave = campfire_fruit_wave_due(&data, stage, start, now_secs);
                if wave > 0 {
                    let event_day =
                        self.guild_campfires.event_day.get(&instance_id).copied() == Some(day);
                    let created = self
                        .guild_campfires
                        .fruit_created
                        .contains_key(&(instance_id, stage));
                    let previous_wave = self
                        .guild_campfires
                        .fruit_wave
                        .get(&(instance_id, stage))
                        .copied()
                        .unwrap_or(-1);
                    if event_day && created && previous_wave < wave {
                        self.guild_campfires
                            .fruit_wave
                            .insert((instance_id, stage), wave);
                        self.campfire_top_up_fruit(guild_id, instance_id, scene, stage, now_secs)
                            .await;
                    }
                }
            }
            if (1..OVER_STAGE).contains(&stage) {
                self.campfire_run_blessing(guild_id, instance_id, scene, now_secs)
                    .await;
            }
        }
    }

    fn send_campfire_to_room<M: Message>(
        &self,
        instance_id: i64,
        scene: i64,
        member_ids: &HashSet<i64>,
        msg_id: u32,
        message: &M,
    ) {
        for session in self.sessions.values() {
            let Some(role) = session.role.as_ref() else {
                continue;
            };
            if role.scene != scene || role.instance_id != instance_id || role.scene_loading {
                continue;
            }
            if !self.campfire_eligible(role, member_ids) {
                continue;
            }
            self.send_game(session.id, msg_id, message);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    use ro3_data::WorldData;
    use ro3_db::{Db, DbConfig, ItemRow, NewRole, RoleRow, RoleStore, Spawn};
    use ro3_micro::GateAuthRegistry;
    use ro3_proto::phonest::EntityMessage;
    use ro3_proto::romsg::{
        AutoDecomposeSetting, BaseAttrInfo, DbDailyActivityInfo, DbGrowthClassInfo,
        DbNewActivityInfo, DbSeasonTalent, DbSkillData, DbStageRewardInfo, DbStorageHoleInfo,
    };
    use tokio::sync::mpsc;

    use crate::guild_home::GuildHomeInstance;
    use crate::{
        power_unit, reconnect, Checkpoint, DeferredGame, PowerSnapshot, Session, Stage,
        WorldConfig, WorldMetrics,
    };

    const SCENE: i64 = 4_000_101;
    const INSTANCE: i64 = 9001;
    const FIRE: [f32; 3] = [24.0, 0.0, 26.0];
    /// 2026-10-08 20:00:00 UTC (Thursday, DayNumber 739896).
    const EVENT_START: i64 = 1_791_489_600;
    const DAY_NUMBER: i64 = 739_896;

    struct TestRoot(std::path::PathBuf);

    impl Drop for TestRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn temp_root(prefix: &str) -> std::path::PathBuf {
        static NEXT_ROOT: AtomicU64 = AtomicU64::new(0);
        loop {
            let path = std::env::temp_dir().join(format!(
                "{prefix}-{}-{}",
                std::process::id(),
                NEXT_ROOT.fetch_add(1, Ordering::Relaxed)
            ));
            match std::fs::create_dir(&path) {
                Ok(()) => return path,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("failed to create temp root: {error}"),
            }
        }
    }

    fn campfire_configs() -> serde_json::Value {
        serde_json::json!({
            "DailyActivityConfig": {
                "116": {
                    "_iID": 116,
                    "_iiLv": 30,
                    "_kDay": [1, 2, 3, 4, 5, 6, 7],
                    "_kTime": [2000, 2025]
                }
            },
            "GuildSettingConfig": {
                "GuildMap": {"_kValue": SCENE}
            },
            "CampFireAffixNewConfig": [
                {"_iId": 1, "_iPhase": 1, "_iActionType": 0, "_iDelayTime": 0},
                {"_iId": 2, "_iPhase": 2, "_iActionType": 0, "_iDelayTime": 300000},
                {"_iId": 3, "_iPhase": 3, "_iActionType": 0, "_iDelayTime": 600000},
                {"_iId": 4, "_iPhase": 4, "_iActionType": 0, "_iDelayTime": 900000},
                {"_iId": 5, "_iPhase": 5, "_iActionType": 0, "_iDelayTime": 1200000},
                {"_iId": 6, "_iPhase": 5, "_iActionType": 19, "_iDelayTime": 301000}
            ],
            "CampFireFuel": {
                "1": {"_iId": 1, "_iInteractPerformId": 3, "_iItemId": 501, "_iQuality": 1}
            },
            "CampFireSeed": {
                "1": {"_iId": 1, "_iBuffid": 7020001, "_iExp": 10},
                "2": {"_iId": 2, "_iBuffid": 7020002, "_iExp": 4},
                "3": {"_iId": 3, "_iBuffid": 7020003, "_iExp": 10}
            },
            "CampFireLevel": {
                "1": {"_iId": 1, "_iExp": 25},
                "2": {"_iId": 2, "_iExp": 43},
                "3": {"_iId": 3, "_iExp": 73},
                "4": {"_iId": 4, "_iExp": 159},
                "5": {"_iId": 5, "_iExp": 300}
            },
            "CampFireShow": {
                "1": {"_iID": 1, "_iShowId": 3},
                "2": {"_iID": 2, "_iShowId": 4},
                "3": {"_iID": 3, "_iShowId": 5}
            },
            "PublicParamConfig": {
                "CampfireHenshinSkill": 5701501,
                "CampfireFireBossStage": 4
            },
            "SkillConfig": {
                "5701501": {
                    "_iID": 5701501,
                    "_kBuff1": [[7020101, 1000], [7020102, 1000], [7020103, 1000], [7020104, 1000], [7020105, 1000]]
                }
            },
            "CampFireBonus": {
                "7020101": {"_iID": 7020101},
                "7020102": {"_iID": 7020102},
                "7020103": {"_iID": 7020103},
                "7020104": {"_iID": 7020104},
                "7020105": {"_iID": 7020105}
            }
        })
    }

    fn reward_configs() -> serde_json::Value {
        let mut base = campfire_configs();
        let object = base.as_object_mut().unwrap();
        object.insert(
            "ItemConfig".into(),
            serde_json::json!({
                "102": {"_iID": 102, "_iType": 1},
                "501": {"_iID": 501, "_iType": 9, "_iStackLimit": 100},
                "900": {"_iID": 900, "_iType": 9, "_iStackLimit": 100}
            }),
        );
        object.insert(
            "BackpackConfig".into(),
            serde_json::json!({"1": {"_iID": 1, "_iTabCapacity": 100}}),
        );
        object.insert(
            "MapConfig".into(),
            serde_json::json!({
                "4000101": {
                    "_iID": 4000101,
                    "_kName": [2],
                    "_kResSceneEditorName": "map_b",
                    "_iMapResourceID": 501
                }
            }),
        );
        object.insert(
            "AwardConfig".into(),
            serde_json::json!({
                "9401": [{"_iID": 9401, "_kAward": [[102, 10, 0]]}],
                "9402": [{"_iID": 9402, "_kAward": [[102, 20, 0]]}],
                "9407": [{"_iID": 9407, "_kAward": [[102, 321, 0]]}]
            }),
        );
        object.insert(
            "MultiverseGroupConfig".into(),
            serde_json::json!({
                "9301": {"_iID": 9301, "_iType": 0, "_iValue_default": 9401},
                "9302": {"_iID": 9302, "_iType": 0, "_iValue_default": 9402},
                "9307": {"_iID": 9307, "_iType": 0, "_iValue_default": 9407}
            }),
        );
        object.insert(
            "BuffConfig".into(),
            serde_json::json!({
                "7020001": {"_iID": 7020001, "_iBuffID": 70200, "_iTime": -1, "_iMaxStack": 0},
                "7020002": {"_iID": 7020002, "_iBuffID": 70200, "_iTime": -1, "_iMaxStack": 0},
                "7020003": {"_iID": 7020003, "_iBuffID": 70200, "_iTime": -1, "_iMaxStack": 0},
                "7020101": {"_iID": 7020101, "_iBuffID": 7020101, "_iTime": 1200000, "_iMaxStack": 1},
                "7020102": {"_iID": 7020102, "_iBuffID": 7020102, "_iTime": 1200000, "_iMaxStack": 1},
                "7020103": {"_iID": 7020103, "_iBuffID": 7020103, "_iTime": 1200000, "_iMaxStack": 1},
                "7020104": {"_iID": 7020104, "_iBuffID": 7020104, "_iTime": 1200000, "_iMaxStack": 1},
                "7020105": {"_iID": 7020105, "_iBuffID": 7020105, "_iTime": 1200000, "_iMaxStack": 1}
            }),
        );
        object.insert(
            "NPCConfig".into(),
            serde_json::json!({
                "7020001": {"_iID": 7020001, "_iCamp": 1, "_kName": ["Seed"]},
                "7020002": {"_iID": 7020002, "_iCamp": 1, "_kName": ["Seed"]},
                "7020003": {"_iID": 7020003, "_iCamp": 1, "_kName": ["Seed"]},
                "7020004": {"_iID": 7020004, "_iCamp": 1, "_kName": ["Fire"]},
                "7020006": {"_iID": 7020006, "_iCamp": 1, "_iInteractDistance": 3, "_kName": ["Host"]},
                "7020007": {"_iID": 7020007, "_iCamp": 1, "_kName": ["Bowl"]}
            }),
        );
        object.insert(
            "InteractPerformance".into(),
            serde_json::json!({"3": {"_iID": 3, "_iGameStatusId": 8, "_iAnimTime": 2500}}),
        );
        object.insert(
            "GameplayStatusConfig".into(),
            serde_json::json!({"8": {"_iID": 8, "_iStatusType": 8}}),
        );
        object.insert(
            "CampFireBonus".into(),
            serde_json::json!({
                "7020101": {"_iID": 7020101, "_iBuffid": 7020101, "_iTypeid": 5001,
                    "_iBonusLevelFirst": 9301, "_iBonusFirstShow": 3001,
                    "_iBonusLevelSecond": 9302, "_iBonusSecondShow": 2001,
                    "_iBonusLevelThird": 9301, "_iBonusThirdShow": 1001},
                "7020102": {"_iID": 7020102, "_iBuffid": 7020102, "_iTypeid": 5002,
                    "_iBonusLevelFirst": 9302, "_iBonusFirstShow": 3002,
                    "_iBonusLevelSecond": 9301, "_iBonusSecondShow": 2002,
                    "_iBonusLevelThird": 9302, "_iBonusThirdShow": 1002},
                "7020103": {"_iID": 7020103, "_iBuffid": 7020103, "_iTypeid": 5003,
                    "_iBonusLevelFirst": 9301, "_iBonusFirstShow": 3003,
                    "_iBonusLevelSecond": 9302, "_iBonusSecondShow": 2003,
                    "_iBonusLevelThird": 9301, "_iBonusThirdShow": 1003},
                "7020104": {"_iID": 7020104, "_iBuffid": 7020104, "_iTypeid": 5004,
                    "_iBonusLevelFirst": 9302, "_iBonusFirstShow": 3004,
                    "_iBonusLevelSecond": 9301, "_iBonusSecondShow": 2004,
                    "_iBonusLevelThird": 9302, "_iBonusThirdShow": 1004},
                "7020105": {"_iID": 7020105, "_iBuffid": 7020105, "_iTypeid": 5005,
                    "_iBonusLevelFirst": 9301, "_iBonusFirstShow": 3005,
                    "_iBonusLevelSecond": 9302, "_iBonusSecondShow": 2005,
                    "_iBonusLevelThird": 9301, "_iBonusThirdShow": 1005}
            }),
        );
        object.insert(
            "PublicParamConfig".into(),
            serde_json::json!({
                "CampfireHenshinSkill": 5701501,
                "CampfireFireBossStage": 4,
                "CampfireBubbleRewardLimit": 2
            }),
        );
        for (id, npc, face) in [
            (10, 7_020_004, 0),
            (11, 7_020_007, 90),
            (12, 7_020_006, -180),
        ] {
            push_affix_row(
                &mut base,
                serde_json::json!({
                    "_iId": id, "_iPhase": 1, "_iActionType": 1,
                    "_iActionParams": [[id - 9], [npc], [1], [10000], [face]]
                }),
            );
        }
        base
    }

    fn push_affix_row(configs: &mut serde_json::Value, row: serde_json::Value) {
        configs
            .as_object_mut()
            .unwrap()
            .get_mut("CampFireAffixNewConfig")
            .unwrap()
            .as_array_mut()
            .unwrap()
            .push(row);
    }

    fn prize_action_row() -> serde_json::Value {
        serde_json::json!({
            "_iId": 20,
            "_iPhase": 2,
            "_iActionType": 5,
            "_iActionParams": [[2], [3], [9301], [1, 10, 1], [11, 99, 0]],
            "_iDelayTime": 10000
        })
    }

    fn blessing_action_row() -> serde_json::Value {
        serde_json::json!({
            "_iId": 30,
            "_iPhase": 0,
            "_iActionType": 7,
            "_iActionParams": [[2], [9307]],
            "_iDelayTime": 10000,
            "_iInterval": 20000,
            "_iTriggerTime": 50,
            "_iTriggerType": 4,
            "_iParams": [10000, 1]
        })
    }

    fn give_transform_buff(state: &mut LoopState, session_id: u64, config_id: i32) {
        state
            .sessions
            .get_mut(&session_id)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .buffs
            .push(crate::ActiveBuff {
                guid: i64::from(config_id),
                config_id,
                expire_ms: u64::MAX,
                duration_ms: 1_200_000,
                pile: 1,
                source_id: 1,
                shield: 0,
                state: 0,
                periodic_source: None,
                cooked_food_attribute: None,
                next_periodic_ms: 0,
            });
    }

    fn drain_frames_of(rx: &mut mpsc::Receiver<ro3_net::Outbound>, wanted: u32) -> Vec<Vec<u8>> {
        drain_frames(rx)
            .into_iter()
            .filter_map(|(id, body)| (id == wanted).then_some(body))
            .collect()
    }

    fn read_player_info(rx: &mut mpsc::Receiver<ro3_net::Outbound>) -> CampFirePlayerInfo {
        let body = drain_frames_of(rx, MSG_GUILD_CAMPFIRE_PLAYER_INFO)
            .pop()
            .expect("missing CampFirePlayerInfo");
        CampFirePlayerInfo::decode(body.as_slice()).unwrap()
    }

    fn read_lucky(rx: &mut mpsc::Receiver<ro3_net::Outbound>) -> GuildCampFireLuckyPlayerNotify {
        let body = drain_frames_of(rx, MSG_GUILD_CAMPFIRE_LUCKY)
            .pop()
            .expect("missing GuildCampFireLuckyPlayerNotify");
        GuildCampFireLuckyPlayerNotify::decode(body.as_slice()).unwrap()
    }

    fn read_fruit_notice(
        rx: &mut mpsc::Receiver<ro3_net::Outbound>,
    ) -> GuildCampFireCreateMonsterFruitNotify {
        let body = drain_frames_of(rx, MSG_GUILD_CAMPFIRE_FRUIT)
            .pop()
            .expect("missing GuildCampFireCreateMonsterFruitNotify");
        GuildCampFireCreateMonsterFruitNotify::decode(body.as_slice()).unwrap()
    }

    fn aoi_bases(rx: &mut mpsc::Receiver<ro3_net::Outbound>) -> Vec<EntityBase> {
        drain_frames_of(rx, crate::msg_id::SYNC_AOI_VIEW)
            .into_iter()
            .flat_map(|body| AoIViewChangeData::decode(body.as_slice()).unwrap().bases)
            .collect()
    }

    fn aoi_leaves(rx: &mut mpsc::Receiver<ro3_net::Outbound>) -> Vec<u64> {
        drain_frames_of(rx, crate::msg_id::SYNC_AOI_VIEW)
            .into_iter()
            .flat_map(|body| {
                AoIViewChangeData::decode(body.as_slice())
                    .unwrap()
                    .leave_aoi
            })
            .collect()
    }

    fn role_currency(state: &LoopState, session_id: u64) -> i64 {
        state.sessions[&session_id]
            .role
            .as_ref()
            .unwrap()
            .currency
            .iter()
            .filter(|(entry, _)| *entry == 102)
            .map(|(_, amount)| *amount)
            .sum()
    }

    fn write_fixture(root: &std::path::Path, overrides: Option<serde_json::Value>) {
        write_fixture_scene(root, overrides, None);
    }

    fn write_fixture_scene(
        root: &std::path::Path,
        overrides: Option<serde_json::Value>,
        scene_override: Option<serde_json::Value>,
    ) {
        std::fs::create_dir_all(root.join("data/config")).unwrap();
        std::fs::create_dir_all(root.join("data/sceneeditor")).unwrap();
        let configs = overrides.unwrap_or_else(|| {
            let mut base = campfire_configs();
            if let Some(object) = base.as_object_mut() {
                object.insert(
                    "ItemConfig".into(),
                    serde_json::json!({
                        "501": {"_iID": 501, "_iType": 9, "_iStackLimit": 100}
                    }),
                );
                object.insert(
                    "MapConfig".into(),
                    serde_json::json!({
                        "4000101": {
                            "_iID": 4000101,
                            "_kName": [2],
                            "_kResSceneEditorName": "map_b",
                            "_iMapResourceID": 501
                        }
                    }),
                );
            }
            base
        });
        for (name, value) in configs.as_object().unwrap() {
            std::fs::write(
                root.join("data/config").join(format!("{name}.json")),
                serde_json::to_vec(value).unwrap(),
            )
            .unwrap();
        }
        let scene = scene_override.unwrap_or_else(|| {
            serde_json::json!({
                "m_kBornPoints": [{"isDefault": true, "position": {"x": 20.0, "y": 0.0, "z": 20.0}, "direction": 0.0}],
                "m_kGroups": {"414": {"Id": 414, "itemIdList": [413]}},
                "m_kMonsterSpawnPoints": {
                    "413": {"Id": 413, "npcId": 0, "position": {"x": FIRE[0], "y": FIRE[1], "z": FIRE[2]}, "direction": 180.0}
                }
            })
        });
        std::fs::write(
            root.join("data/sceneeditor/map_b.json"),
            serde_json::to_vec(&scene).unwrap(),
        )
        .unwrap();
    }

    fn expected_timeline() -> CampfireTimeline {
        CampfireTimeline {
            phase_starts_ms: BTreeMap::from([
                (1, 0),
                (2, 300_000),
                (3, 600_000),
                (4, 900_000),
                (5, 1_200_000),
            ]),
            event_length_ms: 1_501_000,
        }
    }

    #[test]
    fn timeline_follows_stage_start_and_end_rows_at_exact_boundaries() {
        let root = temp_root("ro3-campfire-timeline");
        write_fixture(&root, None);
        let data = GameData::load(root.join("data"));
        let timeline = CampfireTimeline::from_data(&data);
        assert_eq!(timeline, expected_timeline());
        assert_eq!(timeline.event_length_ms, 1_501_000);

        let start = EVENT_START;
        // StageStart frames: 20:00, 20:05, 20:10, 20:15, 20:20.
        assert_eq!(timeline.current_stage(start, start - 1), OVER_STAGE);
        assert_eq!(timeline.current_stage(start, start), 1);
        assert_eq!(timeline.current_stage(start, start + 299), 1);
        assert_eq!(timeline.current_stage(start, start + 300), 2);
        assert_eq!(timeline.current_stage(start, start + 599), 2);
        assert_eq!(timeline.current_stage(start, start + 600), 3);
        assert_eq!(timeline.current_stage(start, start + 899), 3);
        assert_eq!(timeline.current_stage(start, start + 900), 4);
        assert_eq!(timeline.current_stage(start, start + 1_199), 4);
        assert_eq!(timeline.current_stage(start, start + 1_200), 5);
        // End = last phase start (1200 s) + 301 s = 1501 s; elapsed is in ms.
        assert_eq!(timeline.current_stage(start, start + 1_500), 5);
        assert_eq!(timeline.current_stage(start, start + 1_501), OVER_STAGE);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn schedule_is_weekly_hhmm_inclusive_start_exclusive_end_and_fails_closed() {
        let root = temp_root("ro3-campfire-schedule");
        write_fixture(&root, None);
        let data = GameData::load(root.join("data"));
        let offset = 0;
        let server_open = EVENT_START - 7 * 86_400;
        assert!(!schedule_is_open(
            &data,
            offset,
            server_open,
            EVENT_START - 1
        ));
        assert!(schedule_is_open(&data, offset, server_open, EVENT_START));
        assert!(schedule_is_open(
            &data,
            offset,
            server_open,
            EVENT_START + 1_499
        ));
        assert!(!schedule_is_open(
            &data,
            offset,
            server_open,
            EVENT_START + 1_500
        ));
        assert_eq!(
            current_or_next_window(&data, 116, offset, server_open, EVENT_START + 10),
            Some(ActivityWindow {
                start: EVENT_START,
                end: EVENT_START + 1_500
            })
        );
        assert_eq!(
            activity_start_time(&data, offset, server_open, EVENT_START + 10),
            EVENT_START
        );
        // Outside the window upstream falls back to the local day's 20:00.
        assert_eq!(
            activity_start_time(&data, offset, server_open, EVENT_START + 2_000),
            EVENT_START
        );

        // Missing DailyActivityConfig row is fail-closed.
        std::fs::write(root.join("data/config/DailyActivityConfig.json"), b"{}").unwrap();
        let closed = GameData::load(root.join("data"));
        assert!(!schedule_is_open(&closed, offset, server_open, EVENT_START));
        assert!(current_or_next_window(&closed, 116, offset, server_open, EVENT_START).is_none());
        assert_eq!(campfire_level_requirement(&closed), None);

        // Day 13 preserves GetActivityWeeklyTimeList's modulo-7 normalization (Saturday).
        std::fs::write(
            root.join("data/config/DailyActivityConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "116": {"_iID": 116, "_iiLv": 30, "_kDay": [13], "_kTime": [2000, 2025]}
            }))
            .unwrap(),
        )
        .unwrap();
        let saturday = GameData::load(root.join("data"));
        // 2026-10-10 is Saturday.
        let sat_start = EVENT_START + 2 * 86_400;
        assert!(schedule_is_open(
            &saturday,
            offset,
            server_open,
            sat_start + 10
        ));
        assert!(!schedule_is_open(
            &saturday,
            offset,
            server_open,
            sat_start + 1_500
        ));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn show_and_henshin_picks_match_upstream_formula() {
        let root = temp_root("ro3-campfire-show");
        write_fixture(&root, None);
        let data = GameData::load(root.join("data"));
        assert_eq!(campfire_transform_buffs(&data).len(), 5);
        assert_eq!(campfire_show_list(&data), vec![3, 4, 5]);
        // guild 1, day 739896, stage 2: (1+739896+2) % 3 -> 0 => 3.
        assert_eq!(campfire_show(&data, 1, 2, DAY_NUMBER), 3);
        assert_eq!(campfire_show(&data, 1, 3, DAY_NUMBER), 4);
        // stage 2: (1+739896+14) % 5 + 1 = 2; stage 3: +21 => 4.
        assert_eq!(campfire_henshin_type(&data, 1, 2, DAY_NUMBER), 2);
        assert_eq!(campfire_henshin_type(&data, 1, 3, DAY_NUMBER), 4);
        assert_eq!(campfire_henshin_type(&data, 1, 1, DAY_NUMBER), 0);
        assert_eq!(campfire_henshin_type(&data, 1, 5, DAY_NUMBER), 0);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn fire_uid_and_point_follow_upstream_authored_group_and_rule() {
        let root = temp_root("ro3-campfire-fire");
        write_fixture(&root, None);
        let data = GameData::load(root.join("data"));
        assert_eq!(
            campfire_fire_uid(INSTANCE),
            (1_i64 << 48) | ((INSTANCE & 0xFFFFFF) << 12) | 413
        );
        assert_eq!(campfire_fire_point(&data, SCENE), Some(FIRE));
        // Missing scene editor data fails closed.
        std::fs::write(root.join("data/sceneeditor/map_b.json"), b"{}").unwrap();
        let missing = GameData::load(root.join("data"));
        assert_eq!(campfire_fire_point(&missing, SCENE), None);
        let _ = std::fs::remove_dir_all(root);
    }

    async fn campfire_state() -> (
        LoopState,
        TestRoot,
        i64,
        [RoleRow; 3],
        [mpsc::Receiver<ro3_net::Outbound>; 3],
    ) {
        campfire_state_with(None, None).await
    }

    async fn campfire_state_with(
        configs: Option<serde_json::Value>,
        scene: Option<serde_json::Value>,
    ) -> (
        LoopState,
        TestRoot,
        i64,
        [RoleRow; 3],
        [mpsc::Receiver<ro3_net::Outbound>; 3],
    ) {
        let root = TestRoot(temp_root("ro3-campfire-state"));
        write_fixture_scene(&root.0, configs, scene);
        let db = Arc::new(Db::open(DbConfig::new(root.0.join("prontera.db"))).unwrap());
        let roles = Arc::new(RoleStore::new(db, 6));
        let spawn = Spawn {
            scene_entry: SCENE,
            x: FIRE[0],
            y: FIRE[1],
            z: FIRE[2],
            face: 0.0,
        };
        let leader = roles
            .create(NewRole {
                account: "campfire-leader",
                area: 1,
                name: "Leader",
                sex: 1,
                career: 1000,
                hair: 0,
                spawn,
            })
            .await
            .unwrap();
        let member = roles
            .create(NewRole {
                account: "campfire-member",
                area: 1,
                name: "Member",
                sex: 1,
                career: 1000,
                hair: 0,
                spawn,
            })
            .await
            .unwrap();
        let outsider = roles
            .create(NewRole {
                account: "campfire-outsider",
                area: 1,
                name: "Outsider",
                sex: 1,
                career: 1000,
                hair: 0,
                spawn,
            })
            .await
            .unwrap();
        let data = Arc::new(WorldData::new(Arc::new(GameData::load(
            root.0.join("data"),
        ))));
        let config = WorldConfig {
            utc_offset_seconds: 0,
            server_open_time_secs: (EVENT_START - 7 * 86_400) as u64,
            ..WorldConfig::default()
        };
        let mut state = LoopState::new(
            config,
            roles.clone(),
            data,
            Arc::new(WorldMetrics::default()),
            GateAuthRegistry::new(),
            Arc::new(parking_lot::Mutex::new(reconnect::RefusalLimiter::default())),
        );
        let guild_id = state
            .guild_store
            .create(
                leader.id,
                "Campers".into(),
                1000,
                40,
                0,
                String::new(),
                Vec::new(),
                1_000,
            )
            .await
            .unwrap();
        state
            .guild_store
            .add_member(guild_id, member.id, "Member".into(), 1000, 40, 0, 1_000)
            .await
            .unwrap();
        state.guild_home_instances.insert(guild_id, INSTANCE);
        state.guild_home_data.insert(
            INSTANCE,
            GuildHomeInstance {
                guild_id,
                scene: SCENE,
            },
        );
        let mut leader = leader;
        leader.level = 40;
        let mut member = member;
        member.level = 40;
        let mut outsider = outsider;
        outsider.level = 40;
        let leader_rx = insert_session(&mut state, 1, "campfire-leader", leader.clone(), 40);
        let member_rx = insert_session(&mut state, 2, "campfire-member", member.clone(), 40);
        let outsider_rx = insert_session(&mut state, 3, "campfire-outsider", outsider.clone(), 40);
        (
            state,
            root,
            guild_id,
            [leader, member, outsider],
            [leader_rx, member_rx, outsider_rx],
        )
    }

    fn insert_session(
        state: &mut LoopState,
        session_id: u64,
        account: &str,
        stored: RoleRow,
        level: i32,
    ) -> mpsc::Receiver<ro3_net::Outbound> {
        let (tx, rx) = mpsc::channel(256);
        let channel = ro3_net::ChannelHandle::test_channel(tx);
        let channel_id = channel.id();
        let mut row = stored.clone();
        row.level = level;
        row.scene_entry = SCENE;
        let role = RoleInWorld {
            row,
            scene: SCENE,
            scene_generation: 1,
            instance_id: INSTANCE,
            pos: FIRE,
            face: 0.0,
            scene_loading: false,
            scene_loading_deadline_ms: 0,
            scene_recovery_required: false,
            checkpoint: Checkpoint {
                id: stored.id,
                revision: 0,
                scene: SCENE,
                pos: FIRE,
                face: 0.0,
            },
            dirty: false,
            last_save: std::time::Instant::now(),
            retry_after: None,
            properties: Vec::new(),
            speed_cm: 0,
            allowance: Default::default(),
            walk_hold_until_ms: 0,
            walk_hold_cast_id: 0,
            hp: 0,
            sp: 0,
            dead: false,
            revive_deadline_ms: 0,
            next_swing_ms: 0,
            skill_cds: HashMap::new(),
            skill_cd_starts: HashMap::new(),
            skill_mode_cds: HashMap::new(),
            skill_mode_cd_starts: HashMap::new(),
            skills: DbSkillData::default(),
            skills_raw: None,
            stat_plans: BaseAttrInfo::default(),
            auto_decompose: AutoDecomposeSetting::default(),
            mvp_info: Default::default(),
            power: PowerSnapshot {
                current: power_unit(0),
                history: power_unit(0),
                package: Default::default(),
            },
            equip_levels: Default::default(),
            card_plans: DbStorageHoleInfo::default(),
            talents: DbSeasonTalent::default(),
            talent_attributes: Vec::new(),
            new_activity: DbNewActivityInfo::default(),
            new_activity_raw: None,
            daily_activity: DbDailyActivityInfo::default(),
            daily_epoch: 0,
            weekly_epoch: 0,
            stage_rewards: DbStageRewardInfo::default(),
            growth_class: DbGrowthClassInfo::default(),
            items: Vec::new(),
            currency: Vec::new(),
            item_use_times: Default::default(),
            shop: Default::default(),
            task_book: None,
            item_cds: HashMap::new(),
            item_group_cds: HashMap::new(),
            buffs: Vec::new(),
            control: Default::default(),
        };
        state.sessions.insert(
            session_id,
            Session {
                id: session_id,
                account: account.into(),
                channel,
                self_pending: false,
                reload_generation: None,
                deferred: RefCell::new(DeferredGame::default()),
                stage: Stage::InWorld,
                role: Some(role),
                settings: None,
                sync_versions: HashMap::new(),
                view_limit: crate::aoi::MAX_VIEW,
                name_board_limit: 1000,
                name_board_snapshot: RefCell::new(Vec::new()),
                initial_ready: false,
                interrupted_casts: Vec::new(),
                unit_team_id: 0,
            },
        );
        state.role_owner.insert(stored.id, session_id);
        state.live_channels.insert(channel_id);
        state.live_transports.insert(session_id);
        rx
    }

    fn drain_frames(rx: &mut mpsc::Receiver<ro3_net::Outbound>) -> Vec<(u32, Vec<u8>)> {
        let mut outputs = Vec::new();
        while let Ok(frame) = rx.try_recv() {
            let ro3_net::Outbound::Frame { body, .. } = frame else {
                continue;
            };
            let envelope = EntityMessage::decode(body.as_ref()).unwrap();
            let msg_id = u32::from_le_bytes(envelope.parameters[..4].try_into().unwrap());
            outputs.push((msg_id, envelope.parameters[4..].to_vec()));
        }
        outputs
    }

    fn stage_of(outputs: &[(u32, Vec<u8>)]) -> Option<GuildCampFireStageInfo> {
        outputs
            .iter()
            .rev()
            .find(|(id, _)| *id == MSG_GUILD_CAMPFIRE_STAGE)
            .map(|(_, body)| GuildCampFireStageInfo::decode(body.as_slice()).unwrap())
    }

    fn give_items(state: &mut LoopState, session_id: u64, stack: i32) {
        let items = vec![ItemRow {
            guid: 1,
            entry: 501,
            stack,
            pack: 1,
            sort: 1,
            expire_tm: 0,
            is_locked: false,
            grid: 0,
            attrs: Default::default(),
            enchantments: Default::default(),
        }];
        state
            .sessions
            .get_mut(&session_id)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .items = items.clone();
    }

    async fn persist_items(state: &LoopState, role_id: i64, stack: i32) {
        let items = vec![ItemRow {
            guid: 1,
            entry: 501,
            stack,
            pack: 1,
            sort: 1,
            expire_tm: 0,
            is_locked: false,
            grid: 0,
            attrs: Default::default(),
            enchantments: Default::default(),
        }];
        state
            .roles
            .save_bag(role_id, items, Vec::new())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn info_and_tick_follow_stage_timeline_and_finish_rules() {
        let (mut state, _root, guild_id, role_rows, receivers) = campfire_state().await;
        let [mut leader_rx, mut member_rx, mut outsider_rx] = receivers;
        let _ = drain_frames(&mut leader_rx);
        let _ = drain_frames(&mut member_rx);
        let _ = drain_frames(&mut outsider_rx);

        // Before 20:00 the info reply is empty.
        state
            .guild_campfire_info_at(1, &GetGuildCampFireReq {}.encode_to_vec(), EVENT_START - 10)
            .await
            .unwrap();
        let rsp = read_info(&mut leader_rx);
        assert!(rsp.now_stage_info.is_none());
        assert!(rsp.show_list.is_empty());

        // At 20:00: stage 1 broadcast, StartTime = 20:00, no show/henshin yet.
        state.tick_guild_campfires_at(EVENT_START).await;
        let leader_frames = drain_frames(&mut leader_rx);
        let stage = stage_of(&leader_frames).unwrap();
        assert_eq!(
            (stage.now_stage, stage.start_time, stage.now_henshin_type),
            (1, EVENT_START, 0)
        );
        assert!(stage.now_show_info.is_none());
        assert!(stage_of(&drain_frames(&mut member_rx)).is_some());
        assert!(drain_frames(&mut outsider_rx).is_empty());

        // Same second and unchanged stage do not push again.
        state.tick_guild_campfires_at(EVENT_START).await;
        assert!(drain_frames(&mut leader_rx).is_empty());
        state.tick_guild_campfires_at(EVENT_START + 1).await;
        assert!(drain_frames(&mut leader_rx).is_empty());

        // 20:04:59 is still stage 1; 20:05:00 switches to stage 2 with the stable show/henshin.
        state.tick_guild_campfires_at(EVENT_START + 299).await;
        assert!(drain_frames(&mut leader_rx).is_empty());
        state.tick_guild_campfires_at(EVENT_START + 300).await;
        let stage2 = stage_of(&drain_frames(&mut leader_rx)).unwrap();
        assert_eq!(stage2.now_stage, 2);
        assert_eq!(stage2.start_time, EVENT_START);
        assert_eq!(stage2.now_henshin_type, 2);
        let show = stage2.now_show_info.unwrap();
        assert_eq!(show.r#type, GuildCampFireShowType::Show as i32);
        assert_eq!(show.param, 3);
        // Stage 2 starts 300 s after the event start.
        assert_eq!(show.start_time_stamp, EVENT_START + 300);

        // 20:10 stage 3, 20:15 stage 4, 20:20 stage 5.
        state.tick_guild_campfires_at(EVENT_START + 600).await;
        assert_eq!(
            stage_of(&drain_frames(&mut leader_rx)).unwrap().now_stage,
            3
        );
        state.tick_guild_campfires_at(EVENT_START + 900).await;
        assert_eq!(
            stage_of(&drain_frames(&mut leader_rx)).unwrap().now_stage,
            4
        );
        state.tick_guild_campfires_at(EVENT_START + 1_200).await;
        assert_eq!(
            stage_of(&drain_frames(&mut leader_rx)).unwrap().now_stage,
            5
        );

        // 20:25:00 closes the 20:00-20:25 schedule: Finish (83248) once.
        state.tick_guild_campfires_at(EVENT_START + 1_500).await;
        let finish = drain_frames(&mut leader_rx);
        assert!(finish
            .iter()
            .any(|(id, _)| *id == MSG_GUILD_CAMPFIRE_FINISH));
        assert!(drain_frames(&mut member_rx)
            .iter()
            .any(|(id, _)| *id == MSG_GUILD_CAMPFIRE_FINISH));
        assert!(drain_frames(&mut outsider_rx).is_empty());
        state.tick_guild_campfires_at(EVENT_START + 1_501).await;
        assert!(drain_frames(&mut leader_rx).is_empty());

        // Once the event is over the room progress remembers today's Over stage.
        assert_eq!(
            state.guild_campfires.room_progress(INSTANCE).unwrap().stage,
            OVER_STAGE
        );
        assert_eq!(
            state.guild_campfires.state(guild_id).unwrap().day,
            DAY_NUMBER
        );
        let _ = [role_rows[0].id, role_rows[1].id, role_rows[2].id];
    }

    #[tokio::test]
    async fn tick_retries_stage_after_transient_campfire_save_failure() {
        let (mut state, _root, guild_id, _role_rows, receivers) = campfire_state().await;
        let [mut leader_rx, mut member_rx, mut outsider_rx] = receivers;
        let _ = drain_frames(&mut leader_rx);
        let _ = drain_frames(&mut member_rx);
        let _ = drain_frames(&mut outsider_rx);
        let old = GuildCampfireState {
            day: activity_day(EVENT_START, 0) - 1,
            exp: 7,
            ..GuildCampfireState::default()
        };
        ro3_db::GuildCampfireStore::new(Arc::clone(state.roles.db()))
            .save(guild_id, old.encode_json().unwrap())
            .await
            .unwrap();
        state
            .roles
            .db()
            .write(move |conn| {
                conn.execute_batch(
                    "CREATE TRIGGER fail_campfire_update BEFORE UPDATE ON guild_campfire
                     BEGIN SELECT RAISE(FAIL, 'blocked campfire update'); END;",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        state.tick_guild_campfires_at(EVENT_START).await;
        assert!(stage_of(&drain_frames(&mut leader_rx)).is_none());
        assert!(state.guild_campfires.room_progress(INSTANCE).is_none());

        state
            .roles
            .db()
            .write(move |conn| {
                conn.execute_batch("DROP TRIGGER fail_campfire_update;")?;
                Ok(())
            })
            .await
            .unwrap();
        state.tick_guild_campfires_at(EVENT_START + 1).await;
        assert_eq!(
            stage_of(&drain_frames(&mut leader_rx)).unwrap().now_stage,
            1
        );
        assert_eq!(
            state.guild_campfires.room_progress(INSTANCE).unwrap().stage,
            1
        );
    }

    #[tokio::test]
    async fn room_without_event_stages_gets_no_finish() {
        let (mut state, _root, _guild_id, role_rows, _receivers) = campfire_state().await;
        // No player in the room while the event opens: the room is not live and records no stage.
        state.sessions.clear();
        state.live_transports.clear();
        state.live_channels.clear();
        state.role_owner.clear();
        state.tick_guild_campfires_at(EVENT_START).await;
        assert!(state.guild_campfires.room_progress(INSTANCE).is_none());

        // A member enters after the schedule closed; no Finish is pushed for an event this
        // room never saw that day (upstream `stage == Over && seen == 0` guard).
        let mut rx = insert_session(&mut state, 1, "campfire-late", role_rows[0].clone(), 40);
        state.tick_guild_campfires_at(EVENT_START + 1_500).await;
        assert!(drain_frames(&mut rx).is_empty());
        assert_eq!(
            state.guild_campfires.room_progress(INSTANCE).unwrap().stage,
            0
        );
    }

    fn read_info(rx: &mut mpsc::Receiver<ro3_net::Outbound>) -> GetGuildCampFireRsp {
        let frame = drain_frames(rx)
            .into_iter()
            .find(|(id, _)| *id == MSG_GUILD_CAMPFIRE_INFO)
            .unwrap();
        GetGuildCampFireRsp::decode(frame.1.as_slice()).unwrap()
    }

    #[tokio::test]
    async fn info_requires_room_eligibility_and_reports_stage_fields() {
        let (mut state, _root, guild_id, _role_rows, receivers) = campfire_state().await;
        let [mut leader_rx, mut member_rx, mut outsider_rx] = receivers;
        let _ = drain_frames(&mut leader_rx);
        let _ = drain_frames(&mut member_rx);
        let _ = drain_frames(&mut outsider_rx);

        // Stage 2 info at 20:05:10.
        state
            .guild_campfire_info_at(
                1,
                &GetGuildCampFireReq {}.encode_to_vec(),
                EVENT_START + 310,
            )
            .await
            .unwrap();
        let rsp = read_info(&mut leader_rx);
        let info = rsp.now_stage_info.unwrap();
        assert_eq!(
            (info.now_stage, info.start_time, info.now_henshin_type),
            (2, EVENT_START, 2)
        );
        assert_eq!(rsp.show_list, vec![3, 4, 5]);
        assert_eq!(info.now_show_info.unwrap().param, 3);

        // Regular members may query too (no invented rank gate).
        state
            .guild_campfire_info_at(
                2,
                &GetGuildCampFireReq {}.encode_to_vec(),
                EVENT_START + 310,
            )
            .await
            .unwrap();
        assert!(read_info(&mut member_rx).now_stage_info.is_some());

        // A non-member in the same room and a member in another instance/scene get empty responses.
        state
            .guild_campfire_info_at(
                3,
                &GetGuildCampFireReq {}.encode_to_vec(),
                EVENT_START + 310,
            )
            .await
            .unwrap();
        let outsider = read_info(&mut outsider_rx);
        assert!(outsider.now_stage_info.is_none());
        assert!(outsider.show_list.is_empty());

        state
            .sessions
            .get_mut(&2)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .scene_loading = true;
        state
            .guild_campfire_info_at(
                2,
                &GetGuildCampFireReq {}.encode_to_vec(),
                EVENT_START + 310,
            )
            .await
            .unwrap();
        assert!(read_info(&mut member_rx).now_stage_info.is_none());
        state
            .sessions
            .get_mut(&2)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .scene_loading = false;

        // Low-level member fails DailyActivityConfig[116]._iiLv = 30.
        state
            .sessions
            .get_mut(&2)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .row
            .level = 10;
        state
            .guild_campfire_info_at(
                2,
                &GetGuildCampFireReq {}.encode_to_vec(),
                EVENT_START + 310,
            )
            .await
            .unwrap();
        assert!(read_info(&mut member_rx).now_stage_info.is_none());
        state
            .sessions
            .get_mut(&2)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .row
            .level = 40;
        let _ = guild_id;
    }

    #[tokio::test]
    async fn accelerant_validates_upstream_order_and_costs_owned_fuel() {
        let (mut state, _root, guild_id, role_rows, receivers) = campfire_state().await;
        let [mut leader_rx, mut member_rx, mut outsider_rx] = receivers;
        let _ = drain_frames(&mut leader_rx);
        let _ = drain_frames(&mut member_rx);
        let _ = drain_frames(&mut outsider_rx);
        let member_id = role_rows[1].id;
        give_items(&mut state, 2, 2);
        persist_items(&state, member_id, 2).await;

        let fire_uid = campfire_fire_uid(INSTANCE);
        let request = GuildCampFireAddAccelerantReq {
            camp_fire_id: fire_uid,
            acceleant_cfg_id: 1,
            need_interact: false,
        };
        // Outside the schedule -> FeatureUnavailable.
        let body = request.encode_to_vec();
        state
            .guild_campfire_add_accelerant_at(2, &body, EVENT_START - 1)
            .await
            .unwrap();
        assert_eq!(read_accel(&mut member_rx), ERROR_FEATURE_UNAVAILABLE);

        // Stage 5 (20:20-20:25) is > 4 -> FeatureUnavailable.
        state
            .guild_campfire_add_accelerant_at(2, &body, EVENT_START + 1_200)
            .await
            .unwrap();
        assert_eq!(read_accel(&mut member_rx), ERROR_FEATURE_UNAVAILABLE);

        // Non-member in the room -> room check fails FeatureUnavailable.
        state
            .guild_campfire_add_accelerant_at(3, &body, EVENT_START + 10)
            .await
            .unwrap();
        assert_eq!(read_accel(&mut outsider_rx), ERROR_FEATURE_UNAVAILABLE);

        // Wrong dynamic fire UID -> NpcMissing.
        let wrong_uid = GuildCampFireAddAccelerantReq {
            camp_fire_id: fire_uid + 1,
            ..request
        };
        state
            .guild_campfire_add_accelerant_at(2, &wrong_uid.encode_to_vec(), EVENT_START + 10)
            .await
            .unwrap();
        assert_eq!(read_accel(&mut member_rx), ERROR_NPC_MISSING);

        // More than 10 m from authored point 413 -> NpcTooFar (even with the right UID).
        state
            .sessions
            .get_mut(&2)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [FIRE[0] + 10.5, 0.0, FIRE[2]];
        state
            .guild_campfire_add_accelerant_at(2, &body, EVENT_START + 10)
            .await
            .unwrap();
        assert_eq!(read_accel(&mut member_rx), ERROR_NPC_TOO_FAR);
        state
            .sessions
            .get_mut(&2)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = FIRE;

        // Unknown fuel config -> Parameter.
        let bad_cfg = GuildCampFireAddAccelerantReq {
            acceleant_cfg_id: 99,
            ..request
        };
        state
            .guild_campfire_add_accelerant_at(2, &bad_cfg.encode_to_vec(), EVENT_START + 10)
            .await
            .unwrap();
        assert_eq!(read_accel(&mut member_rx), ERROR_PARAMETER);

        // Low-level member fails eligibility -> FeatureUnavailable.
        state
            .sessions
            .get_mut(&2)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .row
            .level = 10;
        state
            .guild_campfire_add_accelerant_at(2, &body, EVENT_START + 10)
            .await
            .unwrap();
        assert_eq!(read_accel(&mut member_rx), ERROR_FEATURE_UNAVAILABLE);
        state
            .sessions
            .get_mut(&2)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .row
            .level = 40;

        // A regular guild member (no leader/official rank gate) succeeds and debits one owned item.
        state
            .guild_campfire_add_accelerant_at(2, &body, EVENT_START + 10)
            .await
            .unwrap();
        assert_eq!(read_accel(&mut member_rx), 0);
        assert_eq!(state.guild_campfires.state(guild_id).unwrap().exp, 10);
        assert_eq!(
            state
                .guild_campfires
                .state(guild_id)
                .unwrap()
                .fuel_count
                .get(&member_id),
            Some(&1)
        );
        assert_eq!(state.sessions[&2].role.as_ref().unwrap().items[0].stack, 1);
        assert_eq!(state.roles.load_items(member_id).await.unwrap()[0].stack, 1);

        // Next use reaches CampFireLevel max 300? Not yet: 10+10=20. Keep spending until shortage.
        state
            .guild_campfire_add_accelerant_at(2, &body, EVENT_START + 20)
            .await
            .unwrap();
        assert_eq!(read_accel(&mut member_rx), 0);
        assert_eq!(state.guild_campfires.state(guild_id).unwrap().exp, 20);
        assert!(state.sessions[&2].role.as_ref().unwrap().items.is_empty());

        // No owned item -> ItemsShort, state unchanged.
        state
            .guild_campfire_add_accelerant_at(2, &body, EVENT_START + 30)
            .await
            .unwrap();
        assert_eq!(read_accel(&mut member_rx), 154);
        assert_eq!(state.guild_campfires.state(guild_id).unwrap().exp, 20);
    }

    fn read_accel(rx: &mut mpsc::Receiver<ro3_net::Outbound>) -> i32 {
        let frame = drain_frames(rx)
            .into_iter()
            .find(|(id, _)| *id == MSG_GUILD_CAMPFIRE_ACCELERANT)
            .unwrap();
        GuildCampFireAddAccelerantRsp::decode(frame.1.as_slice())
            .unwrap()
            .result
    }

    #[tokio::test]
    async fn accelerant_reaches_cap_and_fails_closed_on_missing_fire_or_config() {
        let root = TestRoot(temp_root("ro3-campfire-cap"));
        let mut configs = campfire_configs();
        let object = configs.as_object_mut().unwrap();
        object.insert(
            "ItemConfig".into(),
            serde_json::json!({"501": {"_iID": 501, "_iType": 9, "_iStackLimit": 100}}),
        );
        object.insert(
            "CampFireLevel".into(),
            serde_json::json!({"1": {"_iID": 1, "_iExp": 10}}),
        );
        object.insert(
            "CampFireFuel".into(),
            serde_json::json!({
                "1": {"_iId": 1, "_iInteractPerformId": 3, "_iItemId": 501, "_iQuality": 1},
                "2": {"_iId": 2, "_iInteractPerformId": 3, "_iItemId": 999, "_iQuality": 1}
            }),
        );
        object.insert(
            "MapConfig".into(),
            serde_json::json!({"4000101": {"_iID": 4000101, "_kName": [2], "_kResSceneEditorName": "map_b", "_iMapResourceID": 501}}),
        );
        write_fixture(&root.0, Some(configs));
        let db = Arc::new(Db::open(DbConfig::new(root.0.join("prontera.db"))).unwrap());
        let roles = Arc::new(RoleStore::new(db, 6));
        let spawn = Spawn {
            scene_entry: SCENE,
            x: FIRE[0],
            y: FIRE[1],
            z: FIRE[2],
            face: 0.0,
        };
        let member = roles
            .create(NewRole {
                account: "cap-member",
                area: 1,
                name: "CapMember",
                sex: 1,
                career: 1000,
                hair: 0,
                spawn,
            })
            .await
            .unwrap();
        let data = Arc::new(WorldData::new(Arc::new(GameData::load(
            root.0.join("data"),
        ))));
        let config = WorldConfig {
            utc_offset_seconds: 0,
            server_open_time_secs: (EVENT_START - 7 * 86_400) as u64,
            ..WorldConfig::default()
        };
        let mut state = LoopState::new(
            config,
            roles.clone(),
            data,
            Arc::new(WorldMetrics::default()),
            GateAuthRegistry::new(),
            Arc::new(parking_lot::Mutex::new(reconnect::RefusalLimiter::default())),
        );
        let guild_id = state
            .guild_store
            .create(
                member.id,
                "Cap".into(),
                1000,
                40,
                0,
                String::new(),
                Vec::new(),
                1_000,
            )
            .await
            .unwrap();
        state.guild_home_instances.insert(guild_id, INSTANCE);
        state.guild_home_data.insert(
            INSTANCE,
            GuildHomeInstance {
                guild_id,
                scene: SCENE,
            },
        );
        let mut rx = insert_session(&mut state, 4, "cap-member", member, 40);
        let _ = drain_frames(&mut rx);
        give_items(&mut state, 4, 1);
        persist_items(&state, role_rows_id(&state, 4), 1).await;

        let request = GuildCampFireAddAccelerantReq {
            camp_fire_id: campfire_fire_uid(INSTANCE),
            acceleant_cfg_id: 1,
            need_interact: false,
        };
        state
            .guild_campfire_add_accelerant_at(4, &request.encode_to_vec(), EVENT_START + 10)
            .await
            .unwrap();
        assert_eq!(read_accel(&mut rx), 0);
        assert_eq!(state.guild_campfires.state(guild_id).unwrap().exp, 10);

        // Give another item; at max EXP upstream returns RewardClaimed without debiting.
        give_items(&mut state, 4, 1);
        persist_items(&state, role_rows_id(&state, 4), 1).await;
        state
            .guild_campfire_add_accelerant_at(4, &request.encode_to_vec(), EVENT_START + 20)
            .await
            .unwrap();
        assert_eq!(read_accel(&mut rx), ERROR_REWARD_CLAIMED);
        assert_eq!(state.sessions[&4].role.as_ref().unwrap().items[0].stack, 1);

        // Fuel referencing a missing ItemConfig row -> RewardMissing.
        let missing_item = GuildCampFireAddAccelerantReq {
            acceleant_cfg_id: 2,
            ..request
        };
        state
            .guild_campfire_add_accelerant_at(4, &missing_item.encode_to_vec(), EVENT_START + 30)
            .await
            .unwrap();
        assert_eq!(read_accel(&mut rx), ERROR_REWARD_MISSING);

        // Missing authored fire point fails closed with NpcTooFar.
        std::fs::write(root.0.join("data/sceneeditor/map_b.json"), b"{}").unwrap();
        let missing_fire = GuildCampFireAddAccelerantReq {
            acceleant_cfg_id: 1,
            ..request
        };
        // Reset the per-day cap by moving to the next day's open event at the same local time.
        let next_day = EVENT_START + 86_400;
        state
            .guild_campfire_add_accelerant_at(4, &missing_fire.encode_to_vec(), next_day + 10)
            .await
            .unwrap();
        assert_eq!(read_accel(&mut rx), ERROR_NPC_TOO_FAR);
    }

    #[test]
    fn state_codec_round_trips_json_and_protobuf_and_rejects_corrupt() {
        let state = GuildCampfireState {
            day: DAY_NUMBER,
            exp: 20,
            fuel_count: HashMap::from([(11, 2), (22, 1)]),
            boss_dead: true,
            seeds: HashMap::from([(11, HashSet::from([1001, 1002]))]),
            drawn_stages: HashSet::from([2]),
            fruit_kills: HashMap::from([(2, 3)]),
            prize_stages: HashSet::from([3]),
            blessings: HashMap::from([(11, 2)]),
            delivered: HashMap::from([(22, 1)]),
            buff_awards: HashMap::from([(
                2,
                CampfireBuffAward {
                    role_id: 11,
                    buff_id: 7_020_101,
                },
            )]),
            carried_seed_buffs: HashMap::from([(22, 7_020_001)]),
        };

        let json = state.encode_json().unwrap();
        let value: serde_json::Value = serde_json::from_slice(&json).unwrap();
        assert_eq!(value["Day"], DAY_NUMBER);
        assert_eq!(value["Exp"], 20);
        assert_eq!(value["FuelCount"]["11"], 2);
        assert_eq!(value["BossDead"], true);
        assert_eq!(GuildCampfireState::decode_json(&json).unwrap(), state);
        assert_eq!(GuildCampfireState::decode(&json).unwrap(), state);
        assert_eq!(state.encode().unwrap(), json);

        let proto = state.encode_proto().unwrap();
        assert!(!proto.is_empty());
        assert_eq!(GuildCampfireState::decode_proto(&proto).unwrap(), state);

        for bad in [
            &b"not-json"[..],
            b"{}",
            br#"{"Day":1,"Exp":0,"FuelCount":{}}"#,
            br#"{"Day":-1,"Exp":0,"FuelCount":{},"BossDead":false}"#,
            br#"{"Day":1,"Exp":-1,"FuelCount":{},"BossDead":false}"#,
            br#"{"Day":1,"Exp":0,"FuelCount":{"0":1},"BossDead":false}"#,
            br#"{"Day":1,"Exp":0,"FuelCount":{"5":-1},"BossDead":false}"#,
        ] {
            assert!(GuildCampfireState::decode_json(bad).is_err());
        }
        assert!(GuildCampfireState::decode_proto(&[0xff]).is_err());
    }

    #[tokio::test]
    async fn fuel_change_is_saved_and_reloaded_after_memory_loss() {
        let (mut state, _root, guild_id, role_rows, receivers) = campfire_state().await;
        let [mut leader_rx, _member_rx, _outsider_rx] = receivers;
        let _ = drain_frames(&mut leader_rx);
        let leader_id = role_rows[0].id;
        give_items(&mut state, 1, 2);
        persist_items(&state, leader_id, 2).await;

        let request = GuildCampFireAddAccelerantReq {
            camp_fire_id: campfire_fire_uid(INSTANCE),
            acceleant_cfg_id: 1,
            need_interact: false,
        };
        state
            .guild_campfire_add_accelerant_at(1, &request.encode_to_vec(), EVENT_START + 10)
            .await
            .unwrap();
        assert_eq!(read_accel(&mut leader_rx), 0);

        let store = GuildCampfireStore::new(Arc::clone(state.roles.db()));
        let encoded = store.load(guild_id).await.unwrap().unwrap();
        let persisted = GuildCampfireState::decode_json(&encoded).unwrap();
        assert_eq!(
            persisted,
            GuildCampfireState {
                day: DAY_NUMBER,
                exp: 10,
                fuel_count: HashMap::from([(leader_id, 1)]),
                boss_dead: false,
                ..GuildCampfireState::default()
            }
        );
        assert_eq!(state.guild_campfires.state(guild_id), Some(&persisted));

        // Drop the process-local cache: the second fuel must load EXP/fuel from SQLite.
        state.guild_campfires = CampfireRuntime::default();
        state
            .guild_campfire_add_accelerant_at(1, &request.encode_to_vec(), EVENT_START + 20)
            .await
            .unwrap();
        assert_eq!(read_accel(&mut leader_rx), 0);
        let encoded = store.load(guild_id).await.unwrap().unwrap();
        let persisted = GuildCampfireState::decode_json(&encoded).unwrap();
        assert_eq!(persisted.exp, 20);
        assert_eq!(persisted.fuel_count.get(&leader_id), Some(&2));
        assert_eq!(state.guild_campfires.state(guild_id), Some(&persisted));
    }

    #[tokio::test]
    async fn campfire_save_failure_rolls_back_the_debited_bag() {
        let (mut state, _root, guild_id, role_rows, receivers) = campfire_state().await;
        let [mut leader_rx, _member_rx, _outsider_rx] = receivers;
        let _ = drain_frames(&mut leader_rx);
        let leader_id = role_rows[0].id;
        let store = GuildCampfireStore::new(Arc::clone(state.roles.db()));
        let previous = GuildCampfireState {
            day: DAY_NUMBER,
            exp: 5,
            fuel_count: HashMap::new(),
            boss_dead: false,
            ..GuildCampfireState::default()
        };
        store
            .save(guild_id, previous.encode_json().unwrap())
            .await
            .unwrap();
        let previous_blob = store.load(guild_id).await.unwrap();
        give_items(&mut state, 1, 1);
        persist_items(&state, leader_id, 1).await;

        // Make the atomic campfire+bag commit fail via a SQLite trigger.
        state
            .roles
            .db()
            .write(|conn| {
                conn.execute_batch(
                    "CREATE TRIGGER campfire_write_fail BEFORE INSERT ON guild_campfire
                     BEGIN SELECT RAISE(ABORT, 'campfire write blocked'); END;",
                )?;
                Ok(())
            })
            .await
            .unwrap();

        let request = GuildCampFireAddAccelerantReq {
            camp_fire_id: campfire_fire_uid(INSTANCE),
            acceleant_cfg_id: 1,
            need_interact: false,
        };
        state
            .guild_campfire_add_accelerant_at(1, &request.encode_to_vec(), EVENT_START + 10)
            .await
            .unwrap();
        assert_eq!(read_accel(&mut leader_rx), ERROR_UNKNOWN);
        // The failed transaction leaves both the bag and campfire row unchanged.
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().items[0].stack, 1);
        assert_eq!(state.roles.load_items(leader_id).await.unwrap()[0].stack, 1);
        assert_eq!(store.load(guild_id).await.unwrap(), previous_blob);
        assert_eq!(state.guild_campfires.state(guild_id), Some(&previous));

        // Once the write succeeds again, the rolled-back bag can still pay for one fuel.
        state
            .roles
            .db()
            .write(|conn| {
                conn.execute_batch("DROP TRIGGER campfire_write_fail;")?;
                Ok(())
            })
            .await
            .unwrap();
        state
            .guild_campfire_add_accelerant_at(1, &request.encode_to_vec(), EVENT_START + 20)
            .await
            .unwrap();
        assert_eq!(read_accel(&mut leader_rx), 0);
        assert!(state.sessions[&1].role.as_ref().unwrap().items.is_empty());
        assert!(state.roles.load_items(leader_id).await.unwrap().is_empty());
        let persisted =
            GuildCampfireState::decode_json(&store.load(guild_id).await.unwrap().unwrap()).unwrap();
        assert_eq!(persisted.exp, 15);
        assert_eq!(persisted.fuel_count.get(&leader_id), Some(&1));
    }

    #[tokio::test]
    async fn day_rollover_loads_and_persists_a_fresh_day_state() {
        let (mut state, _root, guild_id, role_rows, receivers) = campfire_state().await;
        let [mut leader_rx, _member_rx, _outsider_rx] = receivers;
        let _ = drain_frames(&mut leader_rx);
        let store = GuildCampfireStore::new(Arc::clone(state.roles.db()));
        let populated = GuildCampfireState {
            day: DAY_NUMBER,
            exp: 25,
            fuel_count: HashMap::from([(role_rows[0].id, 3)]),
            boss_dead: true,
            ..GuildCampfireState::default()
        };
        store
            .save(guild_id, populated.encode_json().unwrap())
            .await
            .unwrap();
        state.guild_campfires = CampfireRuntime::default();

        // Same local day: query loads the persisted state and reports BossDead.
        state
            .guild_campfire_info_at(1, &GetGuildCampFireReq {}.encode_to_vec(), EVENT_START + 10)
            .await
            .unwrap();
        let rsp = read_info(&mut leader_rx);
        assert!(rsp.now_stage_info.unwrap().boss_dead);
        let encoded = store.load(guild_id).await.unwrap().unwrap();
        assert_eq!(
            GuildCampfireState::decode_json(&encoded).unwrap(),
            populated
        );

        // Next local day: reset and persist the fresh day instead of reusing old EXP/fuel.
        let next_day = EVENT_START + 86_400;
        state
            .guild_campfire_info_at(1, &GetGuildCampFireReq {}.encode_to_vec(), next_day + 10)
            .await
            .unwrap();
        let rsp = read_info(&mut leader_rx);
        assert!(!rsp.now_stage_info.unwrap().boss_dead);
        let encoded = store.load(guild_id).await.unwrap().unwrap();
        let rolled = GuildCampfireState::decode_json(&encoded).unwrap();
        assert_eq!(
            rolled,
            GuildCampfireState {
                day: DAY_NUMBER + 1,
                exp: 0,
                fuel_count: HashMap::new(),
                boss_dead: false,
                ..GuildCampfireState::default()
            }
        );
        assert_eq!(state.guild_campfires.state(guild_id), Some(&rolled));
    }

    #[tokio::test]
    async fn corrupt_persisted_state_fails_closed_without_reset_or_charge() {
        let (mut state, _root, guild_id, role_rows, receivers) = campfire_state().await;
        let [mut leader_rx, _member_rx, _outsider_rx] = receivers;
        let _ = drain_frames(&mut leader_rx);
        let store = GuildCampfireStore::new(Arc::clone(state.roles.db()));
        let corrupt = b"{broken".to_vec();
        store.save(guild_id, corrupt.clone()).await.unwrap();

        // Query returns the fail-closed empty response and leaves the corrupt blob intact.
        state
            .guild_campfire_info_at(1, &GetGuildCampFireReq {}.encode_to_vec(), EVENT_START + 10)
            .await
            .unwrap();
        let rsp = read_info(&mut leader_rx);
        assert!(rsp.now_stage_info.is_none());
        assert!(rsp.show_list.is_empty());
        assert_eq!(store.load(guild_id).await.unwrap(), Some(corrupt.clone()));
        assert!(state.guild_campfires.state(guild_id).is_none());

        // Fuel add refuses before charging or overwriting the corrupt row.
        give_items(&mut state, 1, 1);
        persist_items(&state, role_rows[0].id, 1).await;
        let request = GuildCampFireAddAccelerantReq {
            camp_fire_id: campfire_fire_uid(INSTANCE),
            acceleant_cfg_id: 1,
            need_interact: false,
        };
        state
            .guild_campfire_add_accelerant_at(1, &request.encode_to_vec(), EVENT_START + 10)
            .await
            .unwrap();
        assert_eq!(read_accel(&mut leader_rx), ERROR_UNKNOWN);
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().items[0].stack, 1);
        assert_eq!(
            state.roles.load_items(role_rows[0].id).await.unwrap()[0].stack,
            1
        );
        assert_eq!(store.load(guild_id).await.unwrap(), Some(corrupt.clone()));

        // Tick does not push stage info or invent a reset state for a corrupt guild.
        state.tick_guild_campfires_at(EVENT_START).await;
        assert!(stage_of(&drain_frames(&mut leader_rx)).is_none());
        assert!(state.guild_campfires.state(guild_id).is_none());
        assert_eq!(store.load(guild_id).await.unwrap(), Some(corrupt));
    }

    #[tokio::test]
    async fn deleting_guild_campfire_removes_memory_and_persisted_row() {
        let (mut state, _root, guild_id, _role_rows, _receivers) = campfire_state().await;
        let store = GuildCampfireStore::new(Arc::clone(state.roles.db()));
        let state_data = GuildCampfireState {
            day: DAY_NUMBER,
            exp: 10,
            fuel_count: HashMap::from([(1, 1)]),
            boss_dead: false,
            ..GuildCampfireState::default()
        };
        store
            .save(guild_id, state_data.encode_json().unwrap())
            .await
            .unwrap();
        state.guild_campfires.set_state(guild_id, state_data);
        assert!(state.delete_guild_campfire(guild_id).await.unwrap());
        assert!(store.load(guild_id).await.unwrap().is_none());
        assert!(state.guild_campfires.state(guild_id).is_none());
        assert!(!state.delete_guild_campfire(guild_id).await.unwrap());
    }

    #[test]
    fn bonus_reward_and_timing_helpers_match_upstream_rules() {
        let root = temp_root("ro3-campfire-rules");
        let mut configs = reward_configs();
        push_affix_row(&mut configs, prize_action_row());
        push_affix_row(&mut configs, blessing_action_row());
        push_affix_row(
            &mut configs,
            serde_json::json!({
                "_iId": 40,
                "_iPhase": 2,
                "_iActionType": 25,
                "_iActionParams": [[22], [9001], [2]],
                "_iInterval": 30000,
                "_iTriggerTime": 3
            }),
        );
        push_affix_row(
            &mut configs,
            serde_json::json!({
                "_iId": 41,
                "_iPhase": 2,
                "_iActionType": 6,
                "_iTriggerType": 1,
                "_iParams": [10000, 9001],
                "_iActionParams": [[9301], [-1], [0]]
            }),
        );
        configs.as_object_mut().unwrap().insert(
            "NPCConfig".into(),
            serde_json::json!({
                "9001": {"_iID": 9001, "_iNPCType": 1, "_iLevel": 1, "_kName": ["Fruit"]}
            }),
        );
        write_fixture(&root, Some(configs));
        let data = GameData::load(root.join("data"));

        let bonus = campfire_bonus_row(&data, 7020102).unwrap();
        assert_eq!(bonus.prize(1), (9302, 3002));
        assert_eq!(bonus.prize(2), (9301, 2002));
        assert_eq!(bonus.prize(3), (9302, 1002));
        assert_eq!(bonus.prize(4), (0, 0));
        assert_eq!(campfire_henshin_type_id(&data, 1, 2, DAY_NUMBER), 5002);

        let draw = campfire_prize_draw(&data, 2).unwrap();
        assert_eq!((draw.level, draw.group, draw.delay_ms), (3, 9301, 10_000));
        assert_eq!(draw.bands, vec![(1, 10, 1), (11, 99, 0)]);
        let timeline = CampfireTimeline::from_data(&data);
        assert!(!campfire_prize_due(
            &timeline,
            &draw,
            2,
            EVENT_START,
            EVENT_START + 309
        ));
        assert!(campfire_prize_due(
            &timeline,
            &draw,
            2,
            EVENT_START,
            EVENT_START + 310
        ));

        let blessing = campfire_blessing(&data).unwrap();
        assert_eq!(blessing.group, 9307);
        assert_eq!(campfire_blessing_limit(&data), 2);
        assert_eq!(
            campfire_blessing_tick(&blessing, EVENT_START, EVENT_START + 9),
            0
        );
        assert_eq!(
            campfire_blessing_tick(&blessing, EVENT_START, EVENT_START + 10),
            1
        );
        assert_eq!(
            campfire_blessing_tick(&blessing, EVENT_START, EVENT_START + 29),
            1
        );
        assert_eq!(
            campfire_blessing_tick(&blessing, EVENT_START, EVENT_START + 30),
            2
        );
        assert_eq!(
            campfire_blessing_tick(&blessing, EVENT_START, EVENT_START + 90),
            5
        );

        let plan = campfire_fruit_plan(&data, 2).unwrap();
        assert_eq!((plan.template_id, plan.count), (9001, 2));
        let schedule = campfire_fruit_schedule(&data, 2).unwrap();
        assert_eq!((schedule.interval_ms, schedule.waves), (30_000, 3));
        assert_eq!(
            campfire_fruit_wave_due(&data, 2, EVENT_START, EVENT_START + 299),
            -1
        );
        assert_eq!(
            campfire_fruit_wave_due(&data, 2, EVENT_START, EVENT_START + 300),
            0
        );
        assert_eq!(
            campfire_fruit_wave_due(&data, 2, EVENT_START, EVENT_START + 329),
            0
        );
        assert_eq!(
            campfire_fruit_wave_due(&data, 2, EVENT_START, EVENT_START + 330),
            1
        );
        assert_eq!(
            campfire_fruit_wave_due(&data, 2, EVENT_START, EVENT_START + 389),
            2
        );
        assert_eq!(
            campfire_fruit_wave_due(&data, 2, EVENT_START, EVENT_START + 390),
            -1
        );
        assert_eq!(campfire_kill_award(&data, 2, 9001, 0), 9301);
        assert_eq!(campfire_kill_award(&data, 2, 9001, 9_999), 9301);
        assert_eq!(campfire_kill_award(&data, 2, 9001, 10_000), 0);
        assert_eq!(campfire_kill_award(&data, 2, 9002, 0), 0);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn prize_draw_runs_at_due_time_once_pays_matching_transform_and_persists() {
        let mut configs = reward_configs();
        push_affix_row(&mut configs, prize_action_row());
        let (mut state, _root, guild_id, role_rows, receivers) =
            campfire_state_with(Some(configs), None).await;
        let [mut leader_rx, mut member_rx, mut outsider_rx] = receivers;
        let _ = drain_frames(&mut leader_rx);
        let _ = drain_frames(&mut member_rx);
        let _ = drain_frames(&mut outsider_rx);
        let member_id = role_rows[1].id;
        give_transform_buff(&mut state, 1, 7020101);
        give_transform_buff(&mut state, 2, 7020102);
        give_transform_buff(&mut state, 3, 7020102);

        state.tick_guild_campfires_at(EVENT_START).await;
        assert!(drain_frames_of(&mut leader_rx, MSG_GUILD_CAMPFIRE_LUCKY).is_empty());
        state.tick_guild_campfires_at(EVENT_START + 300).await;
        assert!(drain_frames_of(&mut leader_rx, MSG_GUILD_CAMPFIRE_LUCKY).is_empty());
        state.tick_guild_campfires_at(EVENT_START + 309).await;
        assert!(drain_frames_of(&mut leader_rx, MSG_GUILD_CAMPFIRE_LUCKY).is_empty());
        assert!(state
            .guild_campfires
            .state(guild_id)
            .unwrap()
            .prize_stages
            .is_empty());

        state.tick_guild_campfires_at(EVENT_START + 310).await;
        let leader_lucky = read_lucky(&mut leader_rx);
        let member_lucky = read_lucky(&mut member_rx);
        assert_eq!(leader_lucky.award_level, 3);
        assert_eq!(leader_lucky, member_lucky);
        assert_eq!(leader_lucky.player_list.len(), 1);
        let winner = &leader_lucky.player_list[0];
        assert_eq!(winner.player_id, member_id);
        assert_eq!(winner.buff_id, 7020102);
        assert_eq!(winner.award_list, vec![9301, 9302]);
        assert_eq!(winner.bonus_show, 1002);
        assert!(drain_frames_of(&mut outsider_rx, MSG_GUILD_CAMPFIRE_LUCKY).is_empty());
        assert_eq!(role_currency(&state, 1), 0);
        assert_eq!(role_currency(&state, 2), 30);
        assert_eq!(role_currency(&state, 3), 0);
        let stored = state.roles.load_currency(member_id).await.unwrap();
        assert_eq!(
            stored
                .iter()
                .filter(|(entry, _)| *entry == 102)
                .map(|(_, amount)| *amount)
                .sum::<i64>(),
            30
        );
        let store = GuildCampfireStore::new(Arc::clone(state.roles.db()));
        let persisted =
            GuildCampfireState::decode_json(&store.load(guild_id).await.unwrap().unwrap()).unwrap();
        assert_eq!(persisted.day, DAY_NUMBER);
        assert!(persisted.prize_stages.contains(&2));

        // Duplicate attempts in the same process and after memory loss do not pay again.
        state.tick_guild_campfires_at(EVENT_START + 311).await;
        assert!(drain_frames_of(&mut leader_rx, MSG_GUILD_CAMPFIRE_LUCKY).is_empty());
        assert_eq!(role_currency(&state, 2), 30);
        state.guild_campfires = CampfireRuntime::default();
        state.tick_guild_campfires_at(EVENT_START + 312).await;
        assert!(drain_frames_of(&mut leader_rx, MSG_GUILD_CAMPFIRE_LUCKY).is_empty());
        assert_eq!(role_currency(&state, 2), 30);
        let persisted =
            GuildCampfireState::decode_json(&store.load(guild_id).await.unwrap().unwrap()).unwrap();
        assert!(persisted.prize_stages.contains(&2));
    }

    #[tokio::test]
    async fn prize_draw_below_player_band_marks_stage_and_sends_empty_notice() {
        let mut configs = reward_configs();
        push_affix_row(
            &mut configs,
            serde_json::json!({
                "_iId": 20,
                "_iPhase": 2,
                "_iActionType": 5,
                "_iActionParams": [[2], [3], [9301], [10, 99, 1]],
                "_iDelayTime": 10000
            }),
        );
        let (mut state, _root, guild_id, _role_rows, receivers) =
            campfire_state_with(Some(configs), None).await;
        let [mut leader_rx, _member_rx, mut outsider_rx] = receivers;
        let _ = drain_frames(&mut leader_rx);
        give_transform_buff(&mut state, 1, 7020102);
        state.tick_guild_campfires_at(EVENT_START).await;
        state.tick_guild_campfires_at(EVENT_START + 310).await;
        let lucky = read_lucky(&mut leader_rx);
        assert_eq!(lucky.award_level, 3);
        assert!(lucky.player_list.is_empty());
        assert!(drain_frames_of(&mut outsider_rx, MSG_GUILD_CAMPFIRE_LUCKY).is_empty());
        assert_eq!(role_currency(&state, 1), 0);
        let store = GuildCampfireStore::new(Arc::clone(state.roles.db()));
        let persisted =
            GuildCampfireState::decode_json(&store.load(guild_id).await.unwrap().unwrap()).unwrap();
        assert!(persisted.prize_stages.contains(&2));
    }

    #[tokio::test]
    async fn prize_state_write_failure_pays_nothing_and_keeps_stage_unclaimed() {
        let mut configs = reward_configs();
        push_affix_row(&mut configs, prize_action_row());
        let (mut state, _root, guild_id, _role_rows, receivers) =
            campfire_state_with(Some(configs), None).await;
        let [mut leader_rx, mut member_rx, _outsider_rx] = receivers;
        let _ = drain_frames(&mut leader_rx);
        let _ = drain_frames(&mut member_rx);
        give_transform_buff(&mut state, 2, 7020102);
        state.tick_guild_campfires_at(EVENT_START).await;
        let _ = drain_frames(&mut leader_rx);
        let _ = drain_frames(&mut member_rx);
        state
            .roles
            .db()
            .write(|conn| {
                conn.execute_batch(
                    "CREATE TRIGGER prize_state_fail BEFORE INSERT ON guild_campfire
                     BEGIN SELECT RAISE(ABORT, 'blocked prize state'); END;",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        state.tick_guild_campfires_at(EVENT_START + 310).await;
        assert!(drain_frames_of(&mut leader_rx, MSG_GUILD_CAMPFIRE_LUCKY).is_empty());
        assert!(drain_frames_of(&mut member_rx, MSG_GUILD_CAMPFIRE_LUCKY).is_empty());
        assert_eq!(role_currency(&state, 2), 0);
        let store = GuildCampfireStore::new(Arc::clone(state.roles.db()));
        if let Some(bytes) = store.load(guild_id).await.unwrap() {
            let persisted = GuildCampfireState::decode_json(&bytes).unwrap();
            assert!(persisted.prize_stages.is_empty());
        }
        assert!(!state
            .guild_campfires
            .state(guild_id)
            .is_some_and(|state| state.prize_stages.contains(&2)));
    }

    #[tokio::test]
    async fn party_blessing_pays_each_interval_up_to_limit_pushes_info_and_persists() {
        let mut configs = reward_configs();
        push_affix_row(&mut configs, blessing_action_row());
        let (mut state, _root, guild_id, role_rows, receivers) =
            campfire_state_with(Some(configs), None).await;
        let [mut leader_rx, mut member_rx, mut outsider_rx] = receivers;
        let _ = drain_frames(&mut leader_rx);
        let _ = drain_frames(&mut member_rx);
        let _ = drain_frames(&mut outsider_rx);
        let leader_id = role_rows[0].id;
        let member_id = role_rows[1].id;

        state.tick_guild_campfires_at(EVENT_START).await;
        assert!(drain_frames_of(&mut leader_rx, MSG_GUILD_CAMPFIRE_PLAYER_INFO).is_empty());
        state.tick_guild_campfires_at(EVENT_START + 9).await;
        assert!(drain_frames_of(&mut leader_rx, MSG_GUILD_CAMPFIRE_PLAYER_INFO).is_empty());
        assert_eq!(role_currency(&state, 1), 0);

        state.tick_guild_campfires_at(EVENT_START + 10).await;
        let leader_info = read_player_info(&mut leader_rx);
        let member_info = read_player_info(&mut member_rx);
        assert_eq!(leader_info.bubbles_reward_count, 1);
        assert_eq!(leader_info.add_seed_count, 0);
        assert_eq!(leader_info.fire_blessing_end_time, 0);
        assert_eq!(member_info.bubbles_reward_count, 1);
        assert!(drain_frames_of(&mut outsider_rx, MSG_GUILD_CAMPFIRE_PLAYER_INFO).is_empty());
        assert_eq!(role_currency(&state, 1), 321);
        assert_eq!(role_currency(&state, 2), 321);
        assert_eq!(role_currency(&state, 3), 0);
        let store = GuildCampfireStore::new(Arc::clone(state.roles.db()));
        let persisted =
            GuildCampfireState::decode_json(&store.load(guild_id).await.unwrap().unwrap()).unwrap();
        assert_eq!(persisted.blessings.get(&leader_id), Some(&1));
        assert_eq!(persisted.blessings.get(&member_id), Some(&1));

        // Still the same blessing tick (20 s is not 30 s): no repeat.
        state.tick_guild_campfires_at(EVENT_START + 20).await;
        assert!(drain_frames_of(&mut leader_rx, MSG_GUILD_CAMPFIRE_PLAYER_INFO).is_empty());
        assert_eq!(role_currency(&state, 1), 321);

        state.tick_guild_campfires_at(EVENT_START + 30).await;
        assert_eq!(read_player_info(&mut leader_rx).bubbles_reward_count, 2);
        assert_eq!(read_player_info(&mut member_rx).bubbles_reward_count, 2);
        assert_eq!(role_currency(&state, 1), 642);
        assert_eq!(role_currency(&state, 2), 642);

        // Third tick reaches CampfireBubbleRewardLimit = 2: no push, no reward.
        state.tick_guild_campfires_at(EVENT_START + 50).await;
        assert!(drain_frames_of(&mut leader_rx, MSG_GUILD_CAMPFIRE_PLAYER_INFO).is_empty());
        assert_eq!(role_currency(&state, 1), 642);
        assert!(drain_frames_of(&mut outsider_rx, MSG_GUILD_CAMPFIRE_PLAYER_INFO).is_empty());

        // Explicit 83244 request and reload after memory loss both report the persisted count.
        state
            .guild_campfire_player_info_at(2, &NullArg {}.encode_to_vec(), EVENT_START + 60)
            .await
            .unwrap();
        assert_eq!(read_player_info(&mut member_rx).bubbles_reward_count, 2);
        state.guild_campfires = CampfireRuntime::default();
        state
            .guild_campfire_player_info_at(2, &NullArg {}.encode_to_vec(), EVENT_START + 60)
            .await
            .unwrap();
        assert_eq!(read_player_info(&mut member_rx).bubbles_reward_count, 2);
        // A different event day reports zeros instead of yesterday's counts.
        state
            .guild_campfire_player_info_at(2, &NullArg {}.encode_to_vec(), EVENT_START + 86_400)
            .await
            .unwrap();
        assert_eq!(read_player_info(&mut member_rx).bubbles_reward_count, 0);
        let persisted =
            GuildCampfireState::decode_json(&store.load(guild_id).await.unwrap().unwrap()).unwrap();
        assert_eq!(persisted.blessings.get(&leader_id), Some(&2));
        assert_eq!(persisted.blessings.get(&member_id), Some(&2));
    }

    #[tokio::test]
    async fn blessing_role_save_failure_rolls_back_state_and_retries_next_tick() {
        let mut configs = reward_configs();
        push_affix_row(&mut configs, blessing_action_row());
        let (mut state, _root, guild_id, role_rows, receivers) =
            campfire_state_with(Some(configs), None).await;
        let [mut leader_rx, mut member_rx, _outsider_rx] = receivers;
        let _ = drain_frames(&mut leader_rx);
        let _ = drain_frames(&mut member_rx);
        let leader_id = role_rows[0].id;
        let member_id = role_rows[1].id;
        state.tick_guild_campfires_at(EVENT_START).await;
        let _ = drain_frames(&mut leader_rx);
        let _ = drain_frames(&mut member_rx);
        state
            .roles
            .db()
            .write(move |conn| {
                conn.execute_batch(&format!(
                    "CREATE TRIGGER block_leader_currency BEFORE INSERT ON currency
                     WHEN NEW.role_id = {leader_id}
                     BEGIN SELECT RAISE(ABORT, 'blocked leader currency'); END;"
                ))?;
                Ok(())
            })
            .await
            .unwrap();
        state.tick_guild_campfires_at(EVENT_START + 10).await;
        assert!(drain_frames_of(&mut leader_rx, MSG_GUILD_CAMPFIRE_PLAYER_INFO).is_empty());
        assert_eq!(role_currency(&state, 1), 0);
        assert!(state
            .roles
            .load_currency(leader_id)
            .await
            .unwrap()
            .is_empty());
        assert_eq!(read_player_info(&mut member_rx).bubbles_reward_count, 1);
        assert_eq!(role_currency(&state, 2), 321);
        let store = GuildCampfireStore::new(Arc::clone(state.roles.db()));
        let persisted =
            GuildCampfireState::decode_json(&store.load(guild_id).await.unwrap().unwrap()).unwrap();
        assert_eq!(persisted.blessings.get(&leader_id), None);
        assert_eq!(persisted.blessings.get(&member_id), Some(&1));

        state
            .roles
            .db()
            .write(|conn| {
                conn.execute_batch("DROP TRIGGER block_leader_currency;")?;
                Ok(())
            })
            .await
            .unwrap();
        state.tick_guild_campfires_at(EVENT_START + 30).await;
        assert_eq!(read_player_info(&mut leader_rx).bubbles_reward_count, 1);
        assert_eq!(read_player_info(&mut member_rx).bubbles_reward_count, 2);
        assert_eq!(role_currency(&state, 1), 321);
        assert_eq!(role_currency(&state, 2), 642);
        let persisted =
            GuildCampfireState::decode_json(&store.load(guild_id).await.unwrap().unwrap()).unwrap();
        assert_eq!(persisted.blessings.get(&leader_id), Some(&1));
        assert_eq!(persisted.blessings.get(&member_id), Some(&2));
    }

    fn fruit_configs() -> serde_json::Value {
        let mut configs = reward_configs();
        push_affix_row(
            &mut configs,
            serde_json::json!({
                "_iId": 40,
                "_iPhase": 2,
                "_iActionType": 25,
                "_iActionParams": [[22], [9001], [2]],
                "_iInterval": 30000,
                "_iTriggerTime": 2
            }),
        );
        push_affix_row(
            &mut configs,
            serde_json::json!({
                "_iId": 41,
                "_iPhase": 2,
                "_iActionType": 6,
                "_iTriggerType": 1,
                "_iParams": [10000, 9001],
                "_iActionParams": [[9301], [-1], [0]]
            }),
        );
        let object = configs.as_object_mut().unwrap();
        object.insert(
            "NPCConfig".into(),
            serde_json::json!({
                "9001": {"_iID": 9001, "_iNPCType": 1, "_iLevel": 1, "_iCamp": 1, "_kName": ["Fruit"]},
                "7020027": {"_iID": 7020027, "_iNPCType": 0, "_iCamp": 1, "_kName": ["Manual"]},
                "7020012": {"_iID": 7020012, "_iNPCType": 1, "_iLevel": 10, "_iCamp": 1, "_kName": ["Boss"]}
            }),
        );
        object
            .get_mut("PublicParamConfig")
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert("CampfireMonsterLimit".into(), serde_json::json!(1));
        configs
    }

    fn fruit_scene() -> serde_json::Value {
        serde_json::json!({
            "m_kBornPoints": [{"isDefault": true, "position": {"x": 20.0, "y": 0.0, "z": 20.0}, "direction": 0.0}],
            "m_kGroups": {"414": {"Id": 414, "itemIdList": [413]}},
            "m_kMonsterSpawnPoints": {
                "413": {"Id": 413, "npcId": 0, "position": {"x": FIRE[0], "y": FIRE[1], "z": FIRE[2]}, "direction": 180.0}
            },
            "m_kWorldMonsterSpawnPoints": {
                "2201": {
                    "Id": 2201,
                    "monsterGroupId": 22,
                    "m_kConfigIds": [9001],
                    "position": {"x": 30.0, "y": 0.0, "z": 30.0},
                    "direction": 0.0
                }
            },
            "m_kWorldMonsterSpawnGroups": {
                "22": {
                    "Id": 22,
                    "m_kUseMaxMinRefreshId": true,
                    "genNumberRandomRange": {"x": 1.0, "y": 1.0},
                    "reSpawnTime": {"x": 5.0, "y": 5.0},
                    "m_kMonsterRefreshLimitDatas": [
                        {"m_kConfigId": 9001, "m_iLimitCount_min": 1, "m_iLimitCount_max": 1}
                    ]
                }
            }
        })
    }

    #[tokio::test]
    async fn fruit_waves_kill_award_manual_notice_and_interaction_close_the_loop() {
        let (mut state, _root, guild_id, role_rows, receivers) =
            campfire_state_with(Some(fruit_configs()), Some(fruit_scene())).await;
        let [mut leader_rx, mut member_rx, mut outsider_rx] = receivers;
        let _ = drain_frames(&mut leader_rx);
        let _ = drain_frames(&mut member_rx);
        let _ = drain_frames(&mut outsider_rx);
        let leader_id = role_rows[0].id;
        state.tick_guild_campfires_at(EVENT_START).await;
        let _ = drain_frames(&mut leader_rx);
        state.tick_guild_campfires_at(EVENT_START + 299).await;
        let _ = drain_frames(&mut leader_rx);
        assert!(state.guild_campfires.fruit_actors.is_empty());

        state.tick_guild_campfires_at(EVENT_START + 300).await;
        assert_eq!(state.guild_campfires.fruit_actors.len(), 1);
        let fruit_uid = *state.guild_campfires.fruit_actors.keys().next().unwrap();
        assert_eq!(state.monsters[&fruit_uid].template.npc_id, 9001);
        let bases = aoi_bases(&mut member_rx);
        assert!(bases.iter().any(|base| base.entity_template_id == 9001));
        let _ = drain_frames(&mut leader_rx);
        let _ = drain_frames(&mut outsider_rx);

        let dead_pos = state.monsters[&fruit_uid].pos;
        state.kill_monster(fruit_uid, crate::now_ms());
        state
            .guild_campfire_monster_killed_at(1, fruit_uid, EVENT_START + 305)
            .await;
        assert!(state.guild_campfires.fruit_actors.is_empty());
        let store = GuildCampfireStore::new(Arc::clone(state.roles.db()));
        let persisted =
            GuildCampfireState::decode_json(&store.load(guild_id).await.unwrap().unwrap()).unwrap();
        assert_eq!(persisted.fruit_kills.get(&2), Some(&1));
        assert_eq!(role_currency(&state, 1), 10);
        assert_eq!(role_currency(&state, 2), 0);

        let leader_frames = drain_frames(&mut leader_rx);
        let notice = leader_frames
            .iter()
            .find(|(id, _)| *id == MSG_GUILD_CAMPFIRE_FRUIT)
            .map(|(_, body)| {
                GuildCampFireCreateMonsterFruitNotify::decode(body.as_slice()).unwrap()
            })
            .expect("missing 83245 fruit notice");
        assert_eq!(notice.dead_posiiton.unwrap().x, dead_pos[0]);
        assert!(!notice.infos.is_empty() && notice.infos.len() <= 2);
        let manual_bases = leader_frames
            .iter()
            .filter(|(id, _)| *id == crate::msg_id::SYNC_AOI_VIEW)
            .flat_map(|(_, body)| AoIViewChangeData::decode(body.as_slice()).unwrap().bases)
            .filter(|base| base.entity_template_id == CAMPFIRE_MANUAL_NPC as u64)
            .count();
        assert_eq!(manual_bases, notice.infos.len());
        for info in &notice.infos {
            let position = info.create_position.unwrap();
            let dx = position.x - dead_pos[0];
            let dz = position.z - dead_pos[2];
            assert!((dx * dx + dz * dz - 2.25).abs() < 0.01);
            assert!(state.guild_campfires.manuals.contains_key(&info.npc_guid));
            assert!(info.npc_guid > CAMPFIRE_FIRE_UID_PREFIX);
            assert!((2001..=3000).contains(&(info.npc_guid & 0xFFF)));
        }
        assert_eq!(
            read_fruit_notice(&mut member_rx).infos.len(),
            notice.infos.len()
        );
        assert!(drain_frames_of(&mut outsider_rx, MSG_GUILD_CAMPFIRE_FRUIT).is_empty());

        let first_uid = notice.infos[0].npc_guid;
        let first_pos = state.guild_campfires.manuals[&first_uid].position;
        let wrong = NpcInteractionReq {
            npc_uid: first_uid,
            interaction_id: 0,
            ..Default::default()
        };
        state
            .guild_campfire_manual_interact_at(1, &wrong.encode_to_vec(), EVENT_START + 306)
            .await
            .unwrap();
        let body = drain_frames_of(&mut leader_rx, crate::msg_id::NPC_INTERACTION)
            .pop()
            .unwrap();
        assert_eq!(
            NpcInteractionRsp::decode(body.as_slice()).unwrap().result,
            ERROR_NPC_PARAMETER
        );
        assert!(state.guild_campfires.manuals.contains_key(&first_uid));
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = first_pos;
        let req = NpcInteractionReq {
            npc_uid: first_uid,
            interaction_id: CAMPFIRE_MANUAL_INTERACTION as i32,
            ..Default::default()
        };
        state
            .guild_campfire_manual_interact_at(1, &req.encode_to_vec(), EVENT_START + 306)
            .await
            .unwrap();
        let interaction_frames = drain_frames(&mut leader_rx);
        let body = interaction_frames
            .iter()
            .find(|(id, _)| *id == crate::msg_id::NPC_INTERACTION)
            .map(|(_, body)| body.clone())
            .unwrap();
        assert_eq!(
            NpcInteractionRsp::decode(body.as_slice()).unwrap().result,
            0
        );
        assert!(!state.guild_campfires.manuals.contains_key(&first_uid));
        let transforms = campfire_transform_buffs(state.world_data.data());
        assert!(state.sessions[&1]
            .role
            .as_ref()
            .unwrap()
            .buffs
            .iter()
            .any(|buff| transforms.contains(&i64::from(buff.config_id))));
        assert!(interaction_frames
            .iter()
            .any(|(id, body)| *id == crate::msg_id::SYNC_AOI_VIEW
                && AoIViewChangeData::decode(body.as_slice())
                    .unwrap()
                    .leave_aoi
                    .contains(&(first_uid as u64))));
        state
            .guild_campfire_manual_interact_at(1, &req.encode_to_vec(), EVENT_START + 306)
            .await
            .unwrap();
        let body = drain_frames_of(&mut leader_rx, crate::msg_id::NPC_INTERACTION)
            .pop()
            .unwrap();
        assert_eq!(
            NpcInteractionRsp::decode(body.as_slice()).unwrap().result,
            ERROR_NPC_MISSING
        );

        // The next 30 s wave tops the cohort back up after the kill (within the plan total).
        state.tick_guild_campfires_at(EVENT_START + 330).await;
        assert_eq!(state.guild_campfires.fruit_actors.len(), 1);
        let next_uid = *state.guild_campfires.fruit_actors.keys().next().unwrap();
        assert_ne!(next_uid, fruit_uid);
        let _ = drain_frames(&mut leader_rx);
        let _ = drain_frames(&mut member_rx);
        // Manuals expire after 30 s and leave AOI.
        state.tick_guild_campfires_at(EVENT_START + 400).await;
        assert!(state.guild_campfires.manuals.is_empty());
        let _ = drain_frames(&mut leader_rx);
        let _ = drain_frames(&mut member_rx);
        // Persisted fruit kills survive memory loss.
        state.guild_campfires = CampfireRuntime::default();
        let persisted =
            GuildCampfireState::decode_json(&store.load(guild_id).await.unwrap().unwrap()).unwrap();
        assert_eq!(persisted.fruit_kills.get(&2), Some(&1));
        let _ = leader_id;
        let _ = aoi_leaves(&mut outsider_rx);
    }

    #[tokio::test]
    async fn boss_spawns_at_boss_stage_notifies_room_once_and_persists_dead_flag() {
        let mut configs = fruit_configs();
        push_affix_row(
            &mut configs,
            serde_json::json!({
                "_iId": 50,
                "_iPhase": 2,
                "_iActionType": 15,
                "_iActionParams": [[0], [7020012], [1], [10000], [0]],
                "_iDelayTime": 0
            }),
        );
        let (mut state, _root, guild_id, _role_rows, receivers) =
            campfire_state_with(Some(configs), Some(fruit_scene())).await;
        let [mut leader_rx, mut member_rx, mut outsider_rx] = receivers;
        let _ = drain_frames(&mut leader_rx);
        let _ = drain_frames(&mut member_rx);
        let _ = drain_frames(&mut outsider_rx);
        state.tick_guild_campfires_at(EVENT_START).await;
        let _ = drain_frames(&mut leader_rx);
        state.tick_guild_campfires_at(EVENT_START + 899).await;
        let _ = drain_frames(&mut leader_rx);
        let _ = drain_frames(&mut member_rx);
        let _ = drain_frames(&mut outsider_rx);
        assert!(state.guild_campfires.bosses.is_empty());

        state.tick_guild_campfires_at(EVENT_START + 900).await;
        let boss_uid = *state.guild_campfires.bosses.get(&INSTANCE).unwrap();
        assert_eq!(state.monsters[&boss_uid].template.npc_id, 7020012);
        assert!(aoi_bases(&mut member_rx)
            .iter()
            .any(|base| base.entity_template_id == 7020012));
        let _ = drain_frames(&mut leader_rx);
        assert!(drain_frames(&mut outsider_rx).is_empty());

        state.kill_monster(boss_uid, crate::now_ms());
        state
            .guild_campfire_monster_killed_at(1, boss_uid, EVENT_START + 905)
            .await;
        assert!(state.guild_campfires.bosses.is_empty());
        let leader_frames = drain_frames(&mut leader_rx);
        assert!(leader_frames
            .iter()
            .any(|(id, _)| *id == MSG_GUILD_CAMPFIRE_BOSS_DEAD));
        let hurray = leader_frames
            .iter()
            .find(|(id, _)| *id == MSG_GUILD_CAMPFIRE_HURRAY)
            .map(|(_, body)| GuildCampFireHurrayNotify::decode(body.as_slice()).unwrap())
            .expect("missing hurray");
        assert_eq!(
            hurray.hurray_type,
            GuildCampFireHurrayType::Fireworks as i32
        );
        let member_frames = drain_frames(&mut member_rx);
        assert!(member_frames
            .iter()
            .any(|(id, _)| *id == MSG_GUILD_CAMPFIRE_BOSS_DEAD));
        assert!(member_frames
            .iter()
            .any(|(id, _)| *id == MSG_GUILD_CAMPFIRE_HURRAY));
        assert!(drain_frames(&mut outsider_rx).is_empty());
        let store = GuildCampfireStore::new(Arc::clone(state.roles.db()));
        let persisted =
            GuildCampfireState::decode_json(&store.load(guild_id).await.unwrap().unwrap()).unwrap();
        assert!(persisted.boss_dead);

        // A duplicate kill report sends nothing and leaves the flag alone.
        state
            .guild_campfire_monster_killed_at(1, boss_uid, EVENT_START + 906)
            .await;
        assert!(drain_frames(&mut leader_rx).is_empty());

        state.guild_campfires = CampfireRuntime::default();
        state
            .guild_campfire_info_at(
                1,
                &GetGuildCampFireReq {}.encode_to_vec(),
                EVENT_START + 907,
            )
            .await
            .unwrap();
        let info = read_info(&mut leader_rx);
        assert!(info.now_stage_info.unwrap().boss_dead);
        // Re-entering stage 4 after memory loss does not respawn a dead boss.
        state.tick_guild_campfires_at(EVENT_START + 908).await;
        assert!(state.guild_campfires.bosses.is_empty());
    }

    #[tokio::test]
    async fn corrupt_state_fails_closed_for_blessings_and_dynamic_aoi() {
        let mut configs = reward_configs();
        push_affix_row(&mut configs, blessing_action_row());
        configs.as_object_mut().unwrap().insert(
            "NPCConfig".into(),
            serde_json::json!({
                "7020004": {"_iID": 7020004, "_iNPCType": 0, "_iCamp": 1, "_kName": ["Fire"]},
                "7020007": {"_iID": 7020007, "_iNPCType": 0, "_iCamp": 1, "_kName": ["Bowl"]},
                "7020006": {"_iID": 7020006, "_iNPCType": 0, "_iCamp": 1, "_kName": ["Host"]}
            }),
        );
        push_affix_row(
            &mut configs,
            serde_json::json!({
                "_iId": 60,
                "_iPhase": 1,
                "_iActionType": 1,
                "_iActionParams": [[1], [7020004], [1], [10000], [0]]
            }),
        );
        let (mut state, _root, guild_id, _role_rows, receivers) =
            campfire_state_with(Some(configs), None).await;
        let [mut leader_rx, mut member_rx, _outsider_rx] = receivers;
        let _ = drain_frames(&mut leader_rx);
        let _ = drain_frames(&mut member_rx);
        // Notice the state before corrupting it.
        state.tick_guild_campfires_at(EVENT_START).await;
        let _ = drain_frames(&mut leader_rx);
        let frames = drain_frames(&mut member_rx);
        let dynamic = frames
            .iter()
            .filter(|(id, _)| *id == crate::msg_id::SYNC_AOI_VIEW)
            .flat_map(|(_, body)| AoIViewChangeData::decode(body.as_slice()).unwrap().bases)
            .collect::<Vec<_>>();
        // The configured fire, bowl and host are visible; missing seed NPCs/points stay closed.
        for npc in [7_020_004, 7_020_007, 7_020_006] {
            assert!(dynamic.iter().any(|base| base.entity_template_id == npc));
        }
        assert!(dynamic
            .iter()
            .all(|base| !matches!(base.entity_template_id, 7_020_001)));

        let store = GuildCampfireStore::new(Arc::clone(state.roles.db()));
        let corrupt = b"{broken".to_vec();
        store.save(guild_id, corrupt.clone()).await.unwrap();
        state.guild_campfires = CampfireRuntime::default();
        state.tick_guild_campfires_at(EVENT_START + 10).await;
        assert!(drain_frames_of(&mut leader_rx, MSG_GUILD_CAMPFIRE_PLAYER_INFO).is_empty());
        assert!(drain_frames_of(&mut member_rx, MSG_GUILD_CAMPFIRE_PLAYER_INFO).is_empty());
        assert_eq!(role_currency(&state, 1), 0);
        assert_eq!(role_currency(&state, 2), 0);
        assert_eq!(store.load(guild_id).await.unwrap(), Some(corrupt));
        assert!(state.guild_campfires.state(guild_id).is_none());
    }

    fn dynamic_campfire_configs() -> serde_json::Value {
        let mut configs = reward_configs();
        configs
            .as_object_mut()
            .unwrap()
            .get_mut("PublicParamConfig")
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert("CampfireMaxSeedNum".into(), serde_json::json!(3));
        configs
    }

    fn dynamic_campfire_scene() -> serde_json::Value {
        let mut scene = fruit_scene();
        scene["m_kWorldMonsterSpawnPoints"]["2201"]["m_kConfigIds"] =
            serde_json::json!([7_020_001]);
        scene["m_kWorldMonsterSpawnGroups"]["22"]["m_kMonsterRefreshLimitDatas"][0]
            ["m_kConfigId"] = serde_json::json!(7_020_001);
        scene["m_kWorldMonsterSpawnPoints"]["2201"]["position"] =
            serde_json::json!({"x": 30.0, "y": 0.0, "z": 30.0});
        scene
    }

    async fn campfire_interact(
        state: &mut LoopState,
        rx: &mut mpsc::Receiver<ro3_net::Outbound>,
        session_id: u64,
        uid: i64,
        interaction_id: i64,
        now_secs: i64,
    ) -> i32 {
        campfire_interact_frames(state, rx, session_id, uid, interaction_id, now_secs)
            .await
            .0
    }

    async fn campfire_interact_frames(
        state: &mut LoopState,
        rx: &mut mpsc::Receiver<ro3_net::Outbound>,
        session_id: u64,
        uid: i64,
        interaction_id: i64,
        now_secs: i64,
    ) -> (i32, Vec<(u32, Vec<u8>)>) {
        let body = NpcInteractionReq {
            npc_uid: uid,
            interaction_id: interaction_id as i32,
            ..Default::default()
        }
        .encode_to_vec();
        assert!(state.campfire_manual_interaction_applies(session_id, &body));
        state
            .guild_campfire_manual_interact_at(session_id, &body, now_secs)
            .await
            .unwrap();
        let frames = drain_frames(rx);
        let result = frames
            .iter()
            .find(|(id, _)| *id == crate::msg_id::NPC_INTERACTION)
            .map(|(_, body)| NpcInteractionRsp::decode(body.as_slice()).unwrap().result)
            .expect("32700 response");
        (result, frames)
    }

    #[tokio::test]
    async fn seed_coal_delivery_distance_duplicates_persistence_and_dynamic_aoi() {
        let (mut state, _root, guild_id, role_rows, receivers) = campfire_state_with(
            Some(dynamic_campfire_configs()),
            Some(dynamic_campfire_scene()),
        )
        .await;
        let [mut leader_rx, mut member_rx, mut outsider_rx] = receivers;
        let _ = drain_frames(&mut leader_rx);
        let _ = drain_frames(&mut member_rx);
        let _ = drain_frames(&mut outsider_rx);
        let role_id = role_rows[0].id;
        state.tick_guild_campfires_at(EVENT_START).await;
        let leader_frames = drain_frames(&mut leader_rx);
        let dynamic_bases = leader_frames
            .iter()
            .filter(|(id, _)| *id == crate::msg_id::SYNC_AOI_VIEW)
            .flat_map(|(_, body)| AoIViewChangeData::decode(body.as_slice()).unwrap().bases)
            .collect::<Vec<_>>();
        for npc in [
            7_020_004, 7_020_007, 7_020_006, 7_020_001, 7_020_002, 7_020_003,
        ] {
            assert!(dynamic_bases
                .iter()
                .any(|base| base.entity_template_id == npc));
        }
        assert!(drain_frames(&mut outsider_rx).is_empty());

        let seed_uid = campfire_room_uid(INSTANCE, CAMPFIRE_SEED_POINT_BASE);
        // Authored seed is 6 m horizontally from the fire; wrong id is checked before reach.
        assert_eq!(
            campfire_interact(
                &mut state,
                &mut leader_rx,
                1,
                seed_uid,
                41_002_105,
                EVENT_START
            )
            .await,
            ERROR_NPC_PARAMETER
        );
        assert_eq!(
            campfire_interact(
                &mut state,
                &mut leader_rx,
                1,
                seed_uid,
                CAMPFIRE_SEED_INTERACTION_BASE,
                EVENT_START
            )
            .await,
            ERROR_NPC_TOO_FAR
        );
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [30.0, 0.0, 30.0];
        let (picked, pickup_frames) = campfire_interact_frames(
            &mut state,
            &mut leader_rx,
            1,
            seed_uid,
            CAMPFIRE_SEED_INTERACTION_BASE,
            EVENT_START,
        )
        .await;
        assert_eq!(picked, 0);
        let coal = state.sessions[&1].role.as_ref().unwrap().buffs.clone();
        assert_eq!(coal.len(), 1);
        assert_eq!(coal[0].config_id, 7_020_001);
        assert_eq!(coal[0].expire_ms, u64::MAX);
        assert!(pickup_frames.iter().any(|(id, body)| {
            *id == crate::msg_id::SYNC_AOI_VIEW
                && AoIViewChangeData::decode(body.as_slice())
                    .unwrap()
                    .leave_aoi
                    .contains(&(seed_uid as u64))
        }));
        let cached = state.guild_campfires.state(guild_id).unwrap();
        assert_eq!(cached.exp, 0);
        assert!(cached.seeds[&role_id].contains(&CAMPFIRE_SEED_POINT_BASE));

        // Same point is duplicate; another point is blocked while carrying one coal.
        assert_eq!(
            campfire_interact(
                &mut state,
                &mut leader_rx,
                1,
                seed_uid,
                CAMPFIRE_SEED_INTERACTION_BASE,
                EVENT_START
            )
            .await,
            ERROR_REWARD_CLAIMED
        );
        assert_eq!(
            campfire_interact(
                &mut state,
                &mut leader_rx,
                1,
                campfire_room_uid(INSTANCE, CAMPFIRE_SEED_POINT_BASE + 1),
                41_002_105,
                EVENT_START,
            )
            .await,
            ERROR_REWARD_CLAIMED
        );
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [35.0, 0.0, 26.0];
        assert_eq!(
            campfire_interact(
                &mut state,
                &mut leader_rx,
                1,
                campfire_fire_uid(INSTANCE),
                CAMPFIRE_FIRE_INTERACTION,
                EVENT_START
            )
            .await,
            ERROR_NPC_TOO_FAR
        );
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = FIRE;
        assert_eq!(
            campfire_interact(
                &mut state,
                &mut leader_rx,
                1,
                campfire_fire_uid(INSTANCE),
                CAMPFIRE_FIRE_INTERACTION,
                EVENT_START
            )
            .await,
            0
        );
        assert!(state.sessions[&1].role.as_ref().unwrap().buffs.is_empty());
        assert_eq!(
            campfire_interact(
                &mut state,
                &mut leader_rx,
                1,
                campfire_fire_uid(INSTANCE),
                CAMPFIRE_FIRE_INTERACTION,
                EVENT_START
            )
            .await,
            ERROR_NPC_PARAMETER
        );
        let stored = GuildCampfireStore::new(Arc::clone(state.roles.db()))
            .load(guild_id)
            .await
            .unwrap()
            .unwrap();
        let persisted = GuildCampfireState::decode_json(&stored).unwrap();
        assert_eq!(persisted.exp, 10);
        assert_eq!(persisted.delivered[&role_id], 1);
        assert!(persisted.seeds[&role_id].contains(&CAMPFIRE_SEED_POINT_BASE));

        // Host has its own configured reach and does not invent dialogue state.
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [28.0, 0.0, 29.0];
        assert_eq!(
            campfire_interact(
                &mut state,
                &mut leader_rx,
                1,
                campfire_room_uid(INSTANCE, 415),
                CAMPFIRE_HOST_INTERACTION,
                EVENT_START
            )
            .await,
            0
        );
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = FIRE;
        assert_eq!(
            campfire_interact(
                &mut state,
                &mut leader_rx,
                1,
                campfire_room_uid(INSTANCE, 415),
                CAMPFIRE_HOST_INTERACTION,
                EVENT_START
            )
            .await,
            ERROR_NPC_TOO_FAR
        );

        // Stage leave removes all seeds; boss stage removes the bowl; Finish removes fire/host.
        state.tick_guild_campfires_at(EVENT_START + 300).await;
        let leaves = aoi_leaves(&mut leader_rx);
        for point in 1001..=1003 {
            assert!(leaves.contains(&(campfire_room_uid(INSTANCE, point) as u64)));
        }
        state.tick_guild_campfires_at(EVENT_START + 900).await;
        assert!(aoi_leaves(&mut leader_rx).contains(&(campfire_room_uid(INSTANCE, 414) as u64)));
        state.tick_guild_campfires_at(EVENT_START + 1_500).await;
        let finish_leaves = aoi_leaves(&mut leader_rx);
        assert!(finish_leaves.contains(&(campfire_fire_uid(INSTANCE) as u64)));
        assert!(finish_leaves.contains(&(campfire_room_uid(INSTANCE, 415) as u64)));
    }

    #[tokio::test]
    async fn seed_save_failure_rolls_back_buff_aoi_and_collected_state() {
        let (mut state, _root, guild_id, _role_rows, receivers) = campfire_state_with(
            Some(dynamic_campfire_configs()),
            Some(dynamic_campfire_scene()),
        )
        .await;
        let [mut leader_rx, _member_rx, _outsider_rx] = receivers;
        let _ = drain_frames(&mut leader_rx);
        state.tick_guild_campfires_at(EVENT_START).await;
        let _ = drain_frames(&mut leader_rx);
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [30.0, 0.0, 30.0];
        state
            .roles
            .db()
            .write(|conn| {
                conn.execute_batch(
                    "CREATE TRIGGER campfire_seed_fail BEFORE INSERT ON guild_campfire
                     BEGIN SELECT RAISE(ABORT, 'campfire write blocked'); END;
                     CREATE TRIGGER campfire_seed_update_fail BEFORE UPDATE ON guild_campfire
                     BEGIN SELECT RAISE(ABORT, 'campfire write blocked'); END;",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(
            campfire_interact(
                &mut state,
                &mut leader_rx,
                1,
                campfire_room_uid(INSTANCE, CAMPFIRE_SEED_POINT_BASE),
                CAMPFIRE_SEED_INTERACTION_BASE,
                EVENT_START,
            )
            .await,
            ERROR_UNKNOWN
        );
        assert!(state.sessions[&1].role.as_ref().unwrap().buffs.is_empty());
        assert!(state
            .guild_campfires
            .state(guild_id)
            .unwrap()
            .seeds
            .get(&role_rows_id(&state, 1))
            .is_none_or(|points| points.is_empty()));
        assert!(drain_frames_of(&mut leader_rx, crate::msg_id::SYNC_AOI_VIEW).is_empty());
    }

    #[tokio::test]
    async fn coal_delivery_save_failure_keeps_coal_and_counters() {
        let (mut state, _root, guild_id, _role_rows, receivers) = campfire_state_with(
            Some(dynamic_campfire_configs()),
            Some(dynamic_campfire_scene()),
        )
        .await;
        let [mut leader_rx, _member_rx, _outsider_rx] = receivers;
        let _ = drain_frames(&mut leader_rx);
        state.tick_guild_campfires_at(EVENT_START).await;
        let _ = drain_frames(&mut leader_rx);
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [30.0, 0.0, 30.0];
        assert_eq!(
            campfire_interact(
                &mut state,
                &mut leader_rx,
                1,
                campfire_room_uid(INSTANCE, CAMPFIRE_SEED_POINT_BASE),
                CAMPFIRE_SEED_INTERACTION_BASE,
                EVENT_START,
            )
            .await,
            0
        );
        state
            .roles
            .db()
            .write(|conn| {
                conn.execute_batch(
                    "CREATE TRIGGER campfire_coal_fail BEFORE UPDATE ON guild_campfire
                     BEGIN SELECT RAISE(ABORT, 'campfire write blocked'); END;",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = FIRE;
        assert_eq!(
            campfire_interact(
                &mut state,
                &mut leader_rx,
                1,
                campfire_fire_uid(INSTANCE),
                CAMPFIRE_FIRE_INTERACTION,
                EVENT_START,
            )
            .await,
            ERROR_UNKNOWN
        );
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().buffs.len(), 1);
        let cached = state.guild_campfires.state(guild_id).unwrap();
        assert_eq!(cached.exp, 0);
        assert!(!cached.delivered.contains_key(&role_rows_id(&state, 1)));
        let stored = GuildCampfireStore::new(Arc::clone(state.roles.db()))
            .load(guild_id)
            .await
            .unwrap()
            .unwrap();
        let persisted = GuildCampfireState::decode_json(&stored).unwrap();
        assert_eq!(persisted.exp, 0);
        assert!(!persisted.delivered.contains_key(&role_rows_id(&state, 1)));
    }

    #[tokio::test]
    async fn action34_buff_draw_is_once_per_day_and_fails_closed_on_save_error() {
        let mut configs = dynamic_campfire_configs();
        push_affix_row(
            &mut configs,
            serde_json::json!({
                "_iId": 70, "_iPhase": 2, "_iActionType": 34,
                "_iActionParams": [[2], [7020101], [7020102]]
            }),
        );
        let (mut state, _root, guild_id, role_rows, receivers) =
            campfire_state_with(Some(configs), Some(dynamic_campfire_scene())).await;
        let [mut leader_rx, mut member_rx, _outsider_rx] = receivers;
        let _ = drain_frames(&mut leader_rx);
        let _ = drain_frames(&mut member_rx);
        give_items(&mut state, 1, 1);
        persist_items(&state, role_rows[0].id, 1).await;
        state.tick_guild_campfires_at(EVENT_START).await;
        let _ = drain_frames(&mut leader_rx);
        state
            .guild_campfire_add_accelerant_at(
                1,
                &GuildCampFireAddAccelerantReq {
                    camp_fire_id: campfire_fire_uid(INSTANCE),
                    acceleant_cfg_id: 1,
                    need_interact: false,
                }
                .encode_to_vec(),
                EVENT_START,
            )
            .await
            .unwrap();
        let _ = drain_frames(&mut leader_rx);
        state.tick_guild_campfires_at(EVENT_START + 300).await;
        let buffs = state.sessions[&1].role.as_ref().unwrap().buffs.clone();
        assert!(buffs
            .iter()
            .any(|buff| matches!(buff.config_id, 7_020_101 | 7_020_102)));
        assert!(state.sessions[&2].role.as_ref().unwrap().buffs.is_empty());
        assert!(state
            .guild_campfires
            .state(guild_id)
            .unwrap()
            .drawn_stages
            .contains(&2));
        assert!(drain_frames(&mut leader_rx)
            .iter()
            .all(|(id, _)| *id != MSG_GUILD_CAMPFIRE_LUCKY));
        let stored = GuildCampfireStore::new(Arc::clone(state.roles.db()))
            .load(guild_id)
            .await
            .unwrap()
            .unwrap();
        assert!(GuildCampfireState::decode_json(&stored)
            .unwrap()
            .drawn_stages
            .contains(&2));
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .buffs
            .clear();
        state.guild_campfires.rooms.clear();
        state.tick_guild_campfires_at(EVENT_START + 301).await;
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().buffs.len(), 1);
        assert!(state
            .guild_campfires
            .state(guild_id)
            .unwrap()
            .drawn_stages
            .contains(&2));

        // A fresh guild/day stage whose state write fails grants no buff and marks no draw.
        let mut failing = dynamic_campfire_configs();
        push_affix_row(
            &mut failing,
            serde_json::json!({
                "_iId": 70, "_iPhase": 2, "_iActionType": 34,
                "_iActionParams": [[2], [7020101], [7020102]]
            }),
        );
        let (mut failed, _failed_root, failed_guild, failed_roles, failed_receivers) =
            campfire_state_with(Some(failing), Some(dynamic_campfire_scene())).await;
        let [mut failed_leader, _failed_member, _failed_outsider] = failed_receivers;
        let _ = drain_frames(&mut failed_leader);
        give_items(&mut failed, 1, 1);
        persist_items(&failed, failed_roles[0].id, 1).await;
        failed.tick_guild_campfires_at(EVENT_START).await;
        let _ = drain_frames(&mut failed_leader);
        failed
            .guild_campfire_add_accelerant_at(
                1,
                &GuildCampFireAddAccelerantReq {
                    camp_fire_id: campfire_fire_uid(INSTANCE),
                    acceleant_cfg_id: 1,
                    need_interact: false,
                }
                .encode_to_vec(),
                EVENT_START,
            )
            .await
            .unwrap();
        let _ = drain_frames(&mut failed_leader);
        failed
            .roles
            .db()
            .write(|conn| {
                conn.execute_batch(
                    "CREATE TRIGGER campfire_draw_fail BEFORE INSERT ON guild_campfire
                     BEGIN SELECT RAISE(ABORT, 'campfire write blocked'); END;
                     CREATE TRIGGER campfire_draw_update_fail BEFORE UPDATE ON guild_campfire
                     BEGIN SELECT RAISE(ABORT, 'campfire write blocked'); END;",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        failed.tick_guild_campfires_at(EVENT_START + 300).await;
        assert!(failed.sessions[&1].role.as_ref().unwrap().buffs.is_empty());
        assert!(!failed
            .guild_campfires
            .state(failed_guild)
            .unwrap()
            .drawn_stages
            .contains(&2));
    }

    #[tokio::test]
    async fn missing_dynamic_seed_and_draw_configs_fail_closed() {
        let mut configs = dynamic_campfire_configs();
        configs["BuffConfig"]
            .as_object_mut()
            .unwrap()
            .remove("7020001");
        configs["NPCConfig"]
            .as_object_mut()
            .unwrap()
            .remove("7020001");
        let (mut state, _root, guild_id, _role_rows, receivers) =
            campfire_state_with(Some(configs), Some(dynamic_campfire_scene())).await;
        let [mut leader_rx, _member_rx, _outsider_rx] = receivers;
        let _ = drain_frames(&mut leader_rx);
        state.tick_guild_campfires_at(EVENT_START).await;
        let frames = drain_frames(&mut leader_rx);
        assert!(frames.iter().all(|(id, body)| {
            *id != crate::msg_id::SYNC_AOI_VIEW
                || AoIViewChangeData::decode(body.as_slice())
                    .unwrap()
                    .bases
                    .iter()
                    .all(|base| base.entity_template_id != 7_020_001)
        }));
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [30.0, 0.0, 30.0];
        assert_eq!(
            campfire_interact(
                &mut state,
                &mut leader_rx,
                1,
                campfire_room_uid(INSTANCE, CAMPFIRE_SEED_POINT_BASE),
                CAMPFIRE_SEED_INTERACTION_BASE,
                EVENT_START,
            )
            .await,
            ERROR_REWARD_MISSING
        );
        assert!(state.sessions[&1].role.as_ref().unwrap().buffs.is_empty());
        assert!(state
            .guild_campfires
            .state(guild_id)
            .unwrap()
            .seeds
            .get(&role_rows_id(&state, 1))
            .is_none());
        assert!(campfire_buff_draw(state.world_data.data(), 2).is_none());
    }

    #[tokio::test]
    async fn fuel_performance_32702_reaches_room_and_expires_idle() {
        let (mut state, _root, _guild_id, role_rows, receivers) = campfire_state_with(
            Some(dynamic_campfire_configs()),
            Some(dynamic_campfire_scene()),
        )
        .await;
        let [mut leader_rx, mut member_rx, mut outsider_rx] = receivers;
        let _ = drain_frames(&mut leader_rx);
        let _ = drain_frames(&mut member_rx);
        let _ = drain_frames(&mut outsider_rx);
        give_items(&mut state, 1, 1);
        persist_items(&state, role_rows[0].id, 1).await;
        state
            .guild_campfire_add_accelerant_at(
                1,
                &GuildCampFireAddAccelerantReq {
                    camp_fire_id: campfire_fire_uid(INSTANCE),
                    acceleant_cfg_id: 1,
                    need_interact: false,
                }
                .encode_to_vec(),
                EVENT_START,
            )
            .await
            .unwrap();
        for rx in [&mut leader_rx, &mut member_rx, &mut outsider_rx] {
            let frames = drain_frames(rx);
            let body = frames
                .iter()
                .find(|(id, _)| *id == MSG_INTERACT_CHANGE_NTF)
                .map(|(_, body)| body)
                .expect("fuel 32702");
            let notice = InteractChangeNtf::decode(body.as_slice()).unwrap();
            assert_eq!(notice.uid, role_rows[0].id);
            let info = notice.data_info.unwrap();
            assert_eq!(
                (info.e_type, info.state_id, info.active_obj_id),
                (8, 8, campfire_fire_uid(INSTANCE))
            );
        }
        assert_eq!(
            state.guild_campfires.performances.get(&role_rows[0].id),
            Some(&(INSTANCE, EVENT_START as u64 * 1_000 + 2_500))
        );
        let performance_end = state.guild_campfires.performances[&role_rows[0].id].1;
        let due_now = (EVENT_START + 3).max(0) as u64 * 1_000;
        assert!(
            performance_end <= due_now,
            "end={performance_end} now={due_now} event={EVENT_START}"
        );
        state.tick_guild_campfires_at(EVENT_START + 3).await;
        assert!(state.guild_campfires.performances.is_empty());
        for rx in [&mut leader_rx, &mut member_rx, &mut outsider_rx] {
            let frames = drain_frames(rx);
            let notices = frames
                .iter()
                .filter(|(id, _)| *id == MSG_INTERACT_CHANGE_NTF)
                .map(|(_, body)| InteractChangeNtf::decode(body.as_slice()).unwrap())
                .collect::<Vec<_>>();
            assert_eq!(
                notices.len(),
                1,
                "message ids: {:?}",
                frames.iter().map(|(id, _)| id).collect::<Vec<_>>()
            );
            assert_eq!(notices[0].data_info.as_ref().unwrap().e_type, 0);
        }
    }

    #[tokio::test]
    async fn resync_replays_dynamic_actors_once_and_filters_offline_nonmembers() {
        let (mut state, _root, guild_id, role_rows, receivers) = campfire_state_with(
            Some(dynamic_campfire_configs()),
            Some(dynamic_campfire_scene()),
        )
        .await;
        let [mut leader_rx, mut member_rx, mut outsider_rx] = receivers;
        state.scenes.entry(SCENE).or_default().insert(1);
        for rx in [&mut leader_rx, &mut member_rx, &mut outsider_rx] {
            let _ = drain_frames(rx);
        }
        state.tick_guild_campfires_at(EVENT_START).await;
        for rx in [&mut leader_rx, &mut member_rx, &mut outsider_rx] {
            let _ = drain_frames(rx);
        }
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [30.0, 0.0, 30.0];
        assert_eq!(
            campfire_interact(
                &mut state,
                &mut leader_rx,
                1,
                campfire_room_uid(INSTANCE, CAMPFIRE_SEED_POINT_BASE),
                CAMPFIRE_SEED_INTERACTION_BASE,
                EVENT_START,
            )
            .await,
            0
        );
        let carry = state.sessions[&1].role.as_ref().unwrap().buffs[0].clone();
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .buffs
            .clear();
        state.guild_campfires.rooms.clear();

        assert!(state
            .guild_campfire_resync_session_at(1, EVENT_START + 1)
            .await
            .unwrap());
        let first = drain_frames(&mut leader_rx);
        let first_bases = first
            .iter()
            .filter(|(id, _)| *id == crate::msg_id::SYNC_AOI_VIEW)
            .flat_map(|(_, body)| AoIViewChangeData::decode(body.as_slice()).unwrap().bases)
            .collect::<Vec<_>>();
        assert!(first.iter().any(|(id, _)| *id == MSG_GUILD_CAMPFIRE_STAGE));
        let first_uids = first_bases.iter().map(|base| base.uuid).collect::<Vec<_>>();
        assert!(first_uids.contains(&(campfire_fire_uid(INSTANCE) as u64)));
        assert!(
            !first_uids.contains(&(campfire_room_uid(INSTANCE, CAMPFIRE_SEED_POINT_BASE) as u64))
        );
        assert_eq!(
            state.sessions[&1].role.as_ref().unwrap().buffs[0].guid,
            carry.guid
        );
        assert_eq!(
            state.sessions[&1].role.as_ref().unwrap().buffs[0].expire_ms,
            u64::MAX
        );
        let lease_count = state.guild_campfires.buff_leases.len();

        assert!(state
            .guild_campfire_resync_session_at(1, EVENT_START + 1)
            .await
            .unwrap());
        let second = drain_frames(&mut leader_rx);
        let second_uids = second
            .iter()
            .filter(|(id, _)| *id == crate::msg_id::SYNC_AOI_VIEW)
            .flat_map(|(_, body)| AoIViewChangeData::decode(body.as_slice()).unwrap().bases)
            .map(|base| base.uuid)
            .collect::<Vec<_>>();
        assert_eq!(second_uids, first_uids);
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().buffs.len(), 1);
        assert_eq!(state.guild_campfires.buff_leases.len(), lease_count);
        assert!(second.iter().any(|(id, _)| *id == MSG_GUILD_CAMPFIRE_STAGE));

        // An offline member and a loaded outsider never receive actor/buff resync packets.
        state.sessions.remove(&2);
        assert!(!state
            .guild_campfire_resync_session_at(2, EVENT_START + 1)
            .await
            .unwrap());
        assert!(!state
            .guild_campfire_resync_session_at(3, EVENT_START + 1)
            .await
            .unwrap());
        assert!(!state
            .guild_campfire_resync_session_at(99, EVENT_START + 1)
            .await
            .unwrap());
        assert!(drain_frames(&mut member_rx).is_empty());
        assert!(drain_frames(&mut outsider_rx).is_empty());

        // Persisted credentials for an outsider are not evidence of eligibility.
        let mut persisted = state.guild_campfires.state(guild_id).cloned().unwrap();
        persisted
            .carried_seed_buffs
            .insert(role_rows[2].id, carry.config_id);
        state
            .save_campfire_state(guild_id, &persisted)
            .await
            .unwrap();
        assert!(!state
            .guild_campfire_resync_session_at(3, EVENT_START + 1)
            .await
            .unwrap());
        assert!(state.sessions[&3].role.as_ref().unwrap().buffs.is_empty());

        // Stage 1 -> 2 removes the persisted/live coal and the collected seed actor.
        state.tick_guild_campfires_at(EVENT_START + 300).await;
        let frames = drain_frames(&mut leader_rx);
        assert!(frames
            .iter()
            .any(|(id, _)| *id == crate::msg_id::BUFF_REMOVE));
        assert!(state.sessions[&1].role.as_ref().unwrap().buffs.is_empty());
        let persisted = state
            .read_campfire_state_for_day(guild_id, activity_day(EVENT_START + 300, 0))
            .await
            .unwrap()
            .unwrap();
        assert!(persisted.carried_seed_buffs.is_empty());
        assert!(frames
            .iter()
            .filter(|(id, _)| *id == crate::msg_id::SYNC_AOI_VIEW)
            .any(|(_, body)| {
                AoIViewChangeData::decode(body.as_slice())
                    .unwrap()
                    .leave_aoi
                    .contains(&(campfire_room_uid(INSTANCE, CAMPFIRE_SEED_POINT_BASE) as u64))
            }));
    }

    #[tokio::test]
    async fn action34_relog_restores_exact_buff_and_stage_end_revokes_it() {
        let mut configs = dynamic_campfire_configs();
        push_affix_row(
            &mut configs,
            serde_json::json!({
                "_iId": 70, "_iPhase": 2, "_iActionType": 34,
                "_iActionParams": [[2], [7020101], [7020102]]
            }),
        );
        let (mut state, _root, guild_id, role_rows, receivers) =
            campfire_state_with(Some(configs), Some(dynamic_campfire_scene())).await;
        let [mut leader_rx, _member_rx, _outsider_rx] = receivers;
        state.scenes.entry(SCENE).or_default().insert(1);
        let _ = drain_frames(&mut leader_rx);
        give_items(&mut state, 1, 1);
        persist_items(&state, role_rows[0].id, 1).await;
        state.tick_guild_campfires_at(EVENT_START).await;
        let _ = drain_frames(&mut leader_rx);
        state
            .guild_campfire_add_accelerant_at(
                1,
                &GuildCampFireAddAccelerantReq {
                    camp_fire_id: campfire_fire_uid(INSTANCE),
                    acceleant_cfg_id: 1,
                    need_interact: false,
                }
                .encode_to_vec(),
                EVENT_START,
            )
            .await
            .unwrap();
        state.tick_guild_campfires_at(EVENT_START + 300).await;
        let original = state.sessions[&1].role.as_ref().unwrap().buffs[0].clone();
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .buffs
            .clear();

        assert!(state
            .guild_campfire_restore_session_buffs_at(1, EVENT_START + 301)
            .await
            .unwrap());
        assert_eq!(
            state.sessions[&1].role.as_ref().unwrap().buffs[0].guid,
            original.guid
        );
        let _ = drain_frames(&mut leader_rx);
        assert!(state
            .guild_campfire_restore_session_buffs_at(1, EVENT_START + 301)
            .await
            .unwrap());
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().buffs.len(), 1);
        assert!(drain_frames(&mut leader_rx)
            .iter()
            .all(|(id, _)| *id != crate::msg_id::BUFF_UPDATE));

        state.tick_guild_campfires_at(EVENT_START + 1_501).await;
        let frames = drain_frames(&mut leader_rx);
        assert!(frames
            .iter()
            .any(|(id, _)| *id == crate::msg_id::BUFF_REMOVE));
        assert!(state.sessions[&1].role.as_ref().unwrap().buffs.is_empty());
        let persisted = state
            .read_campfire_state_for_day(guild_id, activity_day(EVENT_START + 1_501, 0))
            .await
            .unwrap()
            .unwrap();
        assert!(persisted.buff_awards.is_empty());
        assert!(!state
            .guild_campfire_resync_session_at(1, EVENT_START + 1_501)
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn relog_without_explicit_buff_credentials_or_with_corrupt_state_fails_closed() {
        let (mut state, _root, guild_id, role_rows, receivers) = campfire_state_with(
            Some(dynamic_campfire_configs()),
            Some(dynamic_campfire_scene()),
        )
        .await;
        let [mut leader_rx, _member_rx, _outsider_rx] = receivers;
        let _ = drain_frames(&mut leader_rx);
        state.tick_guild_campfires_at(EVENT_START).await;
        let _ = drain_frames(&mut leader_rx);
        let mut legacy = state.guild_campfires.state(guild_id).cloned().unwrap();
        legacy.drawn_stages.insert(2);
        legacy
            .seeds
            .insert(role_rows[0].id, HashSet::from([CAMPFIRE_SEED_POINT_BASE]));
        state.save_campfire_state(guild_id, &legacy).await.unwrap();
        assert!(state
            .guild_campfire_resync_session_at(1, EVENT_START + 1)
            .await
            .unwrap());
        assert!(state.sessions[&1].role.as_ref().unwrap().buffs.is_empty());

        let mut proven = legacy.clone();
        proven.buff_awards.insert(
            2,
            CampfireBuffAward {
                role_id: role_rows[0].id,
                buff_id: 7_020_101,
            },
        );
        state.save_campfire_state(guild_id, &proven).await.unwrap();
        assert!(state
            .guild_campfire_restore_session_buffs_at(1, EVENT_START + 1)
            .await
            .unwrap());
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().buffs.len(), 1);

        // A credential with no corresponding draw marker is corrupt, not a relog grant.
        let mut invalid = legacy.clone();
        invalid.buff_awards.insert(
            3,
            CampfireBuffAward {
                role_id: role_rows[0].id,
                buff_id: 7_020_101,
            },
        );
        state
            .save_campfire_state(guild_id, &invalid)
            .await
            .unwrap_err();
        let store = GuildCampfireStore::new(Arc::clone(state.roles.db()));
        store.save(guild_id, b"{}".to_vec()).await.unwrap();
        assert!(state
            .guild_campfire_resync_session_at(1, EVENT_START + 1)
            .await
            .is_err());
        assert!(state.sessions[&1].role.as_ref().unwrap().buffs.is_empty());
        assert_eq!(store.load(guild_id).await.unwrap(), Some(b"{}".to_vec()));
    }

    fn role_rows_id(state: &LoopState, session_id: u64) -> i64 {
        state.sessions[&session_id].role.as_ref().unwrap().row.id
    }
}

//! Guild caravan (Guild Cat Shop) configuration, validation and pure state machine.
//!
//! Upstream evidence (`server/Game/Guild/GuildCaravanService.cs`):
//! - Access order: `Guild(s)` must be a normal guild containing the role (`NotInGuild`),
//!   then `Eligible(s)` requires a `DailyActivityConfig[101]` row, `role.Level >= _iiLv`
//!   and `FunctionConfig` 1320 open (`FeatureUnavailable`). Upstream has no scene/room
//!   check for the caravan; every request is scoped to the caller's guild and (for help)
//!   the target member's guild/order, so no room rule is invented here.
//! - Game day uses `GameCalendar.CurrentDayNumber`: local civil day turning at 05:00.
//!   `GuildTransportRoundSAB[round]` fixes the slot count per `_iType`; each pool row is
//!   filtered by `_iType`, `_iDayMin <= openDay`, realm level 1 inside `_kServerLv[0..2]`,
//!   `_kMultiverseArray` containing 0 or the play book, `_iBasicWeight > 0` and an
//!   `ItemConfig` row for `_iItem`. `Generate` fills slots with replacement.
//! - `guild_caravan_version` stores one `(day, revision)` per guild; `dayVersion` is
//!   `checked(day * 1_000_000 + revision)` (a bump resets revision to 1 on a new day).
//! - Every member state is keyed by role id with a monotonically increasing `Revision`.
//!   A new game day rolls over to a fresh order (round 0 counts reset, pending awards kept);
//!   an unclaimed departure meeting `GuildTransportRequestItemTypeNum` produces the
//!   rollover mail obligation (`GuildTransportTaskConfig` threshold at the old `CurRound`).
//!   A guild switch keeps paid/done slots and limits but expires old-guild help requests.
//! - Requests follow upstream result precedence exactly: `Show`, `WantHelp`, `HelpList`,
//!   `HelpOther`, `Submit`, `Depart` and `Refresh`. `Check` checks day version, then
//!   round cap, then slot existence. `Submit` and `HelpOther` are two-phase here: the
//!   caller supplies the atomic payment/reward callback, and state changes only when it
//!   returns true (upstream `ExchangeAwardAsync`).
//!
//! `LoopState` wiring (outside this module): route 32247/32249/32250/32251/32252/32255/32288
//! to the handlers below and call `tick_guild_caravans()` from the world tick. 32289 is an
//! outbound help notification sent to the recipient by the 32251 handler.
//!
//! Reward/task evidence (`GuildCaravanService.ExchangeAwardAsync`, `TaskService`):
//! - 100 is base EXP; 101 is job EXP plus `BaseToJobConversionPercent` of base EXP.
//!   104 directly credits guild funds and never enters personal currency. 105-107 remain
//!   personal currency for the existing guild-currency deposit path. HelpOther books the
//!   recipient's 104 portion immediately; pending delivery does not credit it again
//!   (`GuildBooked`).
//! - Depart stages target 104011 `[104011, n]` before settlement and commits the task book
//!   with the order/version/reward. Daily 101 caps its own target at one. Rollover is not a
//!   departure event. Pre-departure task refresh re-reads passive targets; automatic quest
//!   delivery remains owned by the normal task path, not duplicated here.
//!
//! Still external / fail-closed:
//! - Bound goods cannot be represented faithfully: local `ItemRow`/the item table have no
//!   `BindType`/`BindExpire`. `is_locked` is a bag lock, not binding, so bound grants are
//!   rejected rather than persisted with invented metadata.
//! - Entry 102 remains personal currency; local guild-member storage lacks upstream's
//!   CurContribute/HistoryContribute/ContributeMoney metadata. Rollover mail 1023 excludes
//!   104 and its separate guild credit remains an open boundary.
//! - Peer-show broadcasts and the season/PlayBook owner are not wired.
//! - Pending requester awards are delivered on online Show and after HelpOther's recipient
//!   notification; an offline login hook is not part of this slice.
//! - `CompatRandom` is a best-effort port of the .NET seeded `System.Random` stream used by
//!   `Generate`; pool rows are ordered by `_iID` because the emulator's `GameData` table is
//!   a `HashMap`. Upstream tests assert the authored category mix, not exact `CfgId`s.
//! - `GuildTransportConfig` rows without `_iID` or an unknown `CfgId` fail closed
//!   (`Unknown`); upstream's missing-row guard leaves `Result = 0` without mutating, which
//!   this slice rejects explicitly instead of reporting a silent success.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use prost::Message;
use ro3_data::{int, int_value, number, GameData};
use ro3_db::{Db, DbError, GuildCaravanMemberRow, GuildCaravanStore, ItemRow};
use ro3_micro::MailAttachment;
use ro3_proto::romsg::{
    DbGuildCatShopSku, DbTaskInfo, GetRewardNotify, GuildBaseInfoChangeNtf, GuildCatShopDepartReq,
    GuildCatShopDepartResp, GuildCatShopHelpNotify, GuildCatShopItemHelpListReq,
    GuildCatShopItemHelpListResp, GuildCatShopItemHelpOtherReq, GuildCatShopItemHelpOtherResp,
    GuildCatShopItemHelpSku, GuildCatShopItemSubmitReq, GuildCatShopItemSubmitResp,
    GuildCatShopItemWantHelpReq, GuildCatShopItemWantHelpResp, GuildCatShopRefreshReq,
    GuildCatShopRefreshResp, GuildCatShopShowReq, GuildCatShopShowResp, GuildResource,
    ItemBaseInfo, TaskInfo,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::warn;

use crate::{LoopState, RoleInWorld};

/// `MG_Define.proto`: `TT_GUILD_CATSHOP_SHOW` (32247).
pub(crate) const MSG_GUILD_CARAVAN_SHOW: u32 = 32247;
/// `TT_GUILD_CATSHOP_SUBMIT` (32249).
pub(crate) const MSG_GUILD_CARAVAN_SUBMIT: u32 = 32249;
/// `TT_GUILD_CATSHOP_WANT_HELP` (32250).
pub(crate) const MSG_GUILD_CARAVAN_WANT_HELP: u32 = 32250;
/// `TT_GUILD_CATSHOP_HELP_OTHER` (32251).
pub(crate) const MSG_GUILD_CARAVAN_HELP_OTHER: u32 = 32251;
/// `TT_GUILD_CATSHOP_HELPLIST_SHOW` (32252).
pub(crate) const MSG_GUILD_CARAVAN_HELP_LIST: u32 = 32252;
/// `TT_GUILD_CATSHOP_DEPART` (32255).
pub(crate) const MSG_GUILD_CARAVAN_DEPART: u32 = 32255;
/// `TT_GUILD_CATSHOP_REFRESH` (32288).
pub(crate) const MSG_GUILD_CARAVAN_REFRESH: u32 = 32288;
/// `TT_GUILD_CATSHOP_HELP_NOTIFY` (32289).
pub(crate) const MSG_GUILD_CARAVAN_HELP_NOTIFY: u32 = 32289;

/// `FunctionConfig` Guild Caravan (upstream `GuildCaravanService.Function`).
pub(crate) const CARAVAN_FUNCTION_ID: i64 = 1320;
/// `DailyActivityConfig` row whose `_iiLv` gates the caravan.
pub(crate) const CARAVAN_ACTIVITY_ID: i64 = 101;
/// `GuildStatus::Normal`.
pub(crate) const GUILD_STATUS_NORMAL: i32 = 2;

pub(crate) const CARAVAN_STATUS_NONE: i32 = 0;
pub(crate) const CARAVAN_STATUS_DONE: i32 = 1;
pub(crate) const CARAVAN_STATUS_HELP: i32 = 2;

const TASK_RUNNING: i32 = 2;
const TASK_FINISH: i32 = 3;
/// `TaskObjectives.TCaravan`: `[104011, requiredDepartures]`.
const TASK_TARGET_CARAVAN: i64 = 104011;

pub(crate) const ERROR_UNKNOWN: i32 = 24;
pub(crate) const ERROR_FEATURE_UNAVAILABLE: i32 = 28;
pub(crate) const ERROR_PARAMETER: i32 = 82;
pub(crate) const ERROR_ITEMS_SHORT: i32 = 154;
pub(crate) const ERROR_COOLDOWN: i32 = 161;
pub(crate) const ERROR_GUILD_MEMBER_MISSING: i32 = 454;
pub(crate) const ERROR_NOT_IN_GUILD: i32 = 462;
pub(crate) const ERROR_CARAVAN_LOADED: i32 = 489;
pub(crate) const ERROR_CARAVAN_ORDER_EXPIRED: i32 = 491;
pub(crate) const ERROR_CARAVAN_NOT_ASKING: i32 = 492;
pub(crate) const ERROR_CARAVAN_CANNOT_ASK: i32 = 493;
pub(crate) const ERROR_CARAVAN_REQUEST_MISSING: i32 = 494;
pub(crate) const ERROR_CARAVAN_HELP_LIMIT: i32 = 496;
pub(crate) const ERROR_CARAVAN_LOAD_SHORT: i32 = 498;
pub(crate) const ERROR_CARAVAN_DEPARTED: i32 = 499;
pub(crate) const ERROR_CARAVAN_SELF_HELP: i32 = 501;
pub(crate) const ERROR_CARAVAN_REFRESH_LIMIT: i32 = 502;
pub(crate) const ERROR_CARAVAN_REFRESH_UNAVAILABLE: i32 = 503;
pub(crate) const ERROR_CARAVAN_REFRESH_EXPIRED: i32 = 504;

/// `GameCalendar.ResetHour`; the game day turns at 05:00 local time.
pub(crate) const GAME_DAY_RESET_SECS: i64 = 5 * 3_600;
/// `DateOnly.DayNumber` at Unix epoch (1970-01-01), matching `GameCalendar`.
const UNIX_EPOCH_DAY_NUMBER: i64 = 719_162;
/// Upstream `Generate` comment: realm level starts at one.
const REALM_SERVER_LEVEL: f64 = 1.0;

/// Local game day as `DateOnly.DayNumber`, turning at 05:00 local time.
pub(crate) fn game_day_number(now_secs: i64, utc_offset_seconds: i64) -> i64 {
    now_secs
        .saturating_add(utc_offset_seconds)
        .saturating_sub(GAME_DAY_RESET_SECS)
        .div_euclid(86_400)
        .saturating_add(UNIX_EPOCH_DAY_NUMBER)
}

/// Upstream `Version(guildId, day)`: `checked(day * 1_000_000 + revision)`.
pub(crate) fn day_version(day: i64, revision: i64) -> i64 {
    day.saturating_mul(1_000_000).saturating_add(revision)
}

fn setting_value<'a>(data: &'a GameData, key: &str) -> Option<&'a Value> {
    let row = data.table("GuildSettingConfig").get(key)?;
    if !row.is_object() {
        return None;
    }
    let value = row.get("_kValue")?;
    (!value.is_null()).then_some(value)
}

fn setting_i64(data: &GameData, key: &str, fallback: i64) -> i64 {
    // Upstream `IntegralConstant` accepts only JSON numbers.
    setting_value(data, key)
        .and_then(|value| match value {
            Value::Number(number) => number
                .as_i64()
                .or_else(|| number.as_f64().map(|value| value as i64)),
            _ => None,
        })
        .unwrap_or(fallback)
}

fn int_array_value(value: &Value) -> Vec<i64> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|item| int_value(item).unwrap_or(0))
                .collect()
        })
        .unwrap_or_default()
}

fn number_array(value: &Value) -> Vec<Option<f64>> {
    value
        .as_array()
        .map(|items| items.iter().map(number).collect())
        .unwrap_or_default()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CaravanSettings {
    pub help_day_num: i64,
    pub refresh_num: i64,
    pub request_cd_secs: i64,
    pub request_day_num: i64,
    pub request_item_type_num: i64,
    pub round_num: i64,
    pub round_sab: Vec<Vec<i64>>,
}

impl CaravanSettings {
    fn from_data(data: &GameData) -> Self {
        let round_sab = setting_value(data, "GuildTransportRoundSAB")
            .map(|value| {
                value
                    .as_array()
                    .map(|rows| rows.iter().map(int_array_value).collect())
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        Self {
            help_day_num: setting_i64(data, "GuildTransportHelpDayNum", 3),
            refresh_num: setting_i64(data, "GuildTransportRefreshNum", 5),
            request_cd_secs: setting_i64(data, "GuildTransportRequestCD", 0),
            request_day_num: setting_i64(data, "GuildTransportRequestDayNum", 3),
            request_item_type_num: setting_i64(data, "GuildTransportRequestItemTypeNum", 5),
            round_num: setting_i64(data, "GuildTransportRoundNum", 5),
            round_sab,
        }
    }

    /// Upstream `Mix(round)`: the configured row or no slots.
    fn mix(&self, round: i64) -> &[i64] {
        if round < 0 {
            return &[];
        }
        self.round_sab
            .get(round as usize)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TransportConfigRow {
    pub id: i64,
    pub item: i64,
    pub num: i64,
    pub kind: i64,
    pub award_i: i64,
    pub award_k: Vec<i64>,
    pub day_min: i64,
    pub basic_weight: i64,
    pub multiverse_array: Option<Vec<Option<f64>>>,
    pub server_lv: Option<Vec<Option<f64>>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TransportTaskRow {
    pub id: i64,
    pub num: i64,
    pub award: Vec<i64>,
}

/// Parsed caravan config tables. Missing tables/rows stay empty or use the upstream
/// defaults, so unknown data fails closed instead of inventing rows.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CaravanConfig {
    pub settings: CaravanSettings,
    pub transport: BTreeMap<i64, TransportConfigRow>,
    pub tasks: BTreeMap<i64, TransportTaskRow>,
    pub items: BTreeSet<i64>,
    /// `DailyActivityConfig[101]._iiLv`; `None` when the row is missing (closed).
    pub level_requirement: Option<i64>,
}

impl CaravanConfig {
    pub(crate) fn from_data(data: &GameData) -> Self {
        let mut transport = BTreeMap::new();
        for (key, row) in data.table("GuildTransportConfig") {
            let id = row
                .get("_iID")
                .and_then(int_value)
                .filter(|id| *id > 0)
                .or_else(|| key.parse::<i64>().ok())
                .unwrap_or(0);
            if id <= 0 {
                continue;
            }
            transport.insert(
                id,
                TransportConfigRow {
                    id,
                    item: int(row, "_iItem"),
                    num: int(row, "_iNum"),
                    kind: int(row, "_iType"),
                    award_i: int(row, "_iAward"),
                    award_k: row
                        .get("_kAward")
                        .map(|value| {
                            value
                                .as_array()
                                .map(|items| {
                                    items
                                        .iter()
                                        .map(|item| number(item).unwrap_or(0.0) as i64)
                                        .collect()
                                })
                                .unwrap_or_default()
                        })
                        .unwrap_or_default(),
                    day_min: int(row, "_iDayMin"),
                    basic_weight: int(row, "_iBasicWeight"),
                    multiverse_array: row
                        .get("_kMultiverseArray")
                        .and_then(|value| value.is_array().then(|| number_array(value))),
                    server_lv: row
                        .get("_kServerLv")
                        .and_then(|value| value.is_array().then(|| number_array(value))),
                },
            );
        }
        let mut tasks = BTreeMap::new();
        for (key, row) in data.table("GuildTransportTaskConfig") {
            let id = row
                .get("_iID")
                .and_then(int_value)
                .filter(|id| *id > 0)
                .or_else(|| key.parse::<i64>().ok())
                .unwrap_or(0);
            if id <= 0 {
                continue;
            }
            tasks.insert(
                id,
                TransportTaskRow {
                    id,
                    num: int(row, "_iNum"),
                    award: row.get("_kAward").map(int_array_value).unwrap_or_default(),
                },
            );
        }
        let mut items = BTreeSet::new();
        for (key, row) in data.table("ItemConfig") {
            if let Ok(id) = key.parse::<i64>() {
                items.insert(id);
            }
            let id = row.get("_iID").and_then(int_value).unwrap_or(0);
            if id > 0 {
                items.insert(id);
            }
        }
        let level_requirement = data
            .row("DailyActivityConfig", CARAVAN_ACTIVITY_ID)
            .map(|row| int(row, "_iiLv"));
        Self {
            settings: CaravanSettings::from_data(data),
            transport,
            tasks,
            items,
            level_requirement,
        }
    }

    /// `GuildTransportConfig` slot award group for `_kAward[round]`.
    pub(crate) fn slot_award(&self, sku: &CaravanSku, round: i64) -> i64 {
        if round < 0 {
            return 0;
        }
        self.transport
            .get(&sku.cfg_id)
            .and_then(|row| row.award_k.get(round as usize))
            .copied()
            .unwrap_or(0)
    }

    /// `DepartureAward`: highest `GuildTransportTaskConfig._iNum <= done`, using its
    /// `_kAward[cur_round]`. Ties prefer the lower id for deterministic table order.
    pub(crate) fn departure_award(&self, state: &CaravanMemberState) -> i64 {
        let done = state.done_count();
        let mut best: Option<&TransportTaskRow> = None;
        for task in self.tasks.values() {
            if task.num > done {
                continue;
            }
            if best.is_none_or(|current| {
                task.num > current.num || (task.num == current.num && task.id < current.id)
            }) {
                best = Some(task);
            }
        }
        let Some(task) = best else {
            return 0;
        };
        if state.cur_round < 0 {
            return 0;
        }
        task.award
            .get(state.cur_round as usize)
            .copied()
            .unwrap_or(0)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default, rename_all = "PascalCase")]
pub(crate) struct CaravanMemberState {
    pub revision: i64,
    pub guild_id: i64,
    pub day: i64,
    pub cur_round: i64,
    pub refresh_times: i64,
    pub help_other_count: i64,
    pub req_help_other_count: i64,
    pub is_award_got: bool,
    pub last_refresh_time: i64,
    pub skus: Vec<CaravanSku>,
    pub pending_awards: Vec<PendingAward>,
    pub rollover_awards: Vec<RolloverAward>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default, rename_all = "PascalCase")]
pub(crate) struct CaravanSku {
    pub index: i64,
    pub cfg_id: i64,
    pub status: i32,
    pub helper_name: String,
    pub helper_id: i64,
    pub req_help_time: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default, rename_all = "PascalCase")]
pub(crate) struct PendingAward {
    pub source_key: String,
    pub guild_id: i64,
    pub guild_booked: bool,
    pub grants: Vec<PendingGrant>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default, rename_all = "PascalCase")]
pub(crate) struct PendingGrant {
    pub entry: i32,
    pub count: i32,
    pub bind_type: i32,
    pub expire_time_stamp: i64,
}

impl CaravanMemberState {
    pub(crate) fn slot(&self, index: i64) -> Option<&CaravanSku> {
        self.skus.iter().find(|sku| sku.index == index)
    }

    fn slot_mut(&mut self, index: i64) -> Option<&mut CaravanSku> {
        self.skus.iter_mut().find(|sku| sku.index == index)
    }

    pub(crate) fn done_count(&self) -> i64 {
        self.skus
            .iter()
            .filter(|sku| sku.status == CARAVAN_STATUS_DONE)
            .count() as i64
    }

    /// Upstream `PublishAsync`: the guild red dot means every slot is loaded and unclaimed.
    #[cfg(test)]
    pub(crate) fn all_submitted(&self) -> bool {
        !self.is_award_got
            && !self.skus.is_empty()
            && self
                .skus
                .iter()
                .all(|sku| sku.status == CARAVAN_STATUS_DONE)
    }

    /// Rejects persisted rows that cannot be trusted (corrupt state fails closed).
    fn valid_persisted(&self) -> bool {
        self.revision > 0
            && self.guild_id > 0
            && self.day > 0
            && self.cur_round >= 0
            && self.refresh_times >= 0
            && self.help_other_count >= 0
            && self.req_help_other_count >= 0
            && self.last_refresh_time >= 0
            && self.skus.iter().all(|sku| {
                sku.index > 0
                    && sku.cfg_id > 0
                    && (CARAVAN_STATUS_NONE..=CARAVAN_STATUS_HELP).contains(&sku.status)
                    && sku.helper_id >= 0
                    && sku.req_help_time >= 0
            })
            && self.pending_awards.iter().all(|award| {
                award.grants.iter().all(|grant| {
                    grant.entry >= 0 && grant.count >= 0 && grant.expire_time_stamp >= 0
                })
            })
    }
}

/// Read-only DB/show projection (`DBGuildCatShopInfo` and `GuildCatShopShowResp` fields).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CaravanInfo {
    pub player_id: i64,
    pub is_award_got: bool,
    pub last_refresh_time: i64,
    pub day_version: i64,
    pub help_other_count: i64,
    pub cur_round: i64,
    pub refresh_times: i64,
    pub req_helper_other_count: i64,
    pub skus: Vec<CaravanSku>,
}

/// The guild snapshot needed by `Guild(s)`: session guild id, store guild id/status and
/// the member names in that guild.
#[derive(Debug, Clone)]
pub(crate) struct CaravanGuildView<'a> {
    pub session_guild_id: i64,
    pub store_guild_id: i64,
    pub status: i32,
    pub members: &'a BTreeMap<i64, String>,
}

impl CaravanGuildView<'_> {
    fn valid_guild_id(&self, role_id: i64) -> Option<i64> {
        (self.store_guild_id > 0
            && self.session_guild_id == self.store_guild_id
            && self.status == GUILD_STATUS_NORMAL
            && self.members.contains_key(&role_id))
        .then_some(self.store_guild_id)
    }
}

/// Caller facts for eligibility and time (`s.Progress`, level, function 1320, clock).
#[derive(Debug, Clone)]
pub(crate) struct CaravanActor<'a> {
    pub role_id: i64,
    pub role_name: &'a str,
    pub has_progress: bool,
    pub level: i64,
    pub function_open: bool,
    pub guild: Option<CaravanGuildView<'a>>,
    pub now_ms: i64,
    pub utc_offset_seconds: i64,
    pub season_start_secs: i64,
    pub play_book: i64,
}

impl CaravanActor<'_> {
    pub(crate) fn valid_guild_id(&self) -> Option<i64> {
        self.guild.as_ref()?.valid_guild_id(self.role_id)
    }

    pub(crate) fn eligible(&self, config: &CaravanConfig) -> bool {
        self.has_progress
            && config
                .level_requirement
                .is_some_and(|minimum| self.level >= minimum)
            && self.function_open
    }

    /// Upstream request prelude: guild check first (`NotInGuild`), then eligibility
    /// (`FeatureUnavailable`).
    pub(crate) fn access(&self, config: &CaravanConfig) -> Result<i64, i32> {
        let guild_id = self.valid_guild_id().ok_or(ERROR_NOT_IN_GUILD)?;
        if !self.eligible(config) {
            return Err(ERROR_FEATURE_UNAVAILABLE);
        }
        Ok(guild_id)
    }

    pub(crate) fn now_secs(&self) -> i64 {
        self.now_ms.div_euclid(1_000)
    }

    pub(crate) fn today(&self) -> i64 {
        game_day_number(self.now_secs(), self.utc_offset_seconds)
    }

    /// Upstream `openDay = (int)Math.Max(0, (now - seasonStart).TotalDays)`.
    pub(crate) fn open_day(&self) -> i64 {
        self.now_secs()
            .saturating_sub(self.season_start_secs)
            .div_euclid(86_400)
            .max(0)
    }
}

/// One recorded rollover mail obligation (`MailConfig` 1023).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct RolloverAward {
    pub role_id: i64,
    pub guild_id: i64,
    pub old_day: i64,
    pub old_round: i64,
    pub award_group: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct GuildVersion {
    pub day: i64,
    pub revision: i64,
}

/// Process-local pure state store. Intended `LoopState` field:
/// `guild_caravan: guild_caravan::CaravanRuntime` (default).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct CaravanRuntime {
    members: BTreeMap<i64, CaravanMemberState>,
    versions: BTreeMap<i64, GuildVersion>,
    rollover_awards: Vec<RolloverAward>,
    last_sweep_ms: Option<i64>,
}

impl CaravanRuntime {
    pub(crate) fn member(&self, role_id: i64) -> Option<&CaravanMemberState> {
        self.members.get(&role_id)
    }

    /// Loads a persisted order without touching its revision (tests / DB adapter).
    pub(crate) fn insert_member_state(&mut self, role_id: i64, state: CaravanMemberState) {
        for award in &state.rollover_awards {
            if !self.rollover_awards.contains(award) {
                self.rollover_awards.push(*award);
            }
        }
        self.members.insert(role_id, state);
    }

    pub(crate) fn remove_member(&mut self, role_id: i64) {
        self.members.remove(&role_id);
    }

    pub(crate) fn rollover_awards(&self) -> &[RolloverAward] {
        &self.rollover_awards
    }

    #[cfg(test)]
    pub(crate) fn drain_rollover_awards(&mut self) -> Vec<RolloverAward> {
        std::mem::take(&mut self.rollover_awards)
    }

    pub(crate) fn rollover_award_roles(&self) -> Vec<i64> {
        self.rollover_awards
            .iter()
            .map(|award| award.role_id)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    pub(crate) fn complete_rollover_award(
        &mut self,
        role_id: i64,
        award: RolloverAward,
    ) -> Option<(i64, CaravanMemberState)> {
        self.rollover_awards.retain(|known| *known != award);
        let old = self.members.get(&role_id)?.clone();
        let mut next = old.clone();
        next.rollover_awards.retain(|known| *known != award);
        self.save_member(role_id, &mut next);
        Some((old.revision, next))
    }

    /// Upstream minute sweep throttle (`Tick`).
    fn sweep_due(&mut self, now_ms: i64) -> bool {
        let due = self
            .last_sweep_ms
            .is_some_and(|last| now_ms.saturating_sub(last) >= 60_000);
        if due {
            self.last_sweep_ms = Some(now_ms);
        }
        due
    }

    pub(crate) fn guild_revision(&self, guild_id: i64, day: i64) -> i64 {
        self.versions
            .get(&guild_id)
            .filter(|version| version.day == day)
            .map(|version| version.revision)
            .unwrap_or(0)
    }

    pub(crate) fn guild_version(&self, guild_id: i64) -> Option<GuildVersion> {
        self.versions.get(&guild_id).copied()
    }

    pub(crate) fn set_guild_version(&mut self, guild_id: i64, day: i64, revision: i64) {
        self.versions
            .insert(guild_id, GuildVersion { day, revision });
    }

    pub(crate) fn remove_guild_version(&mut self, guild_id: i64) {
        self.versions.remove(&guild_id);
    }

    pub(crate) fn version(&self, guild_id: i64, day: i64) -> i64 {
        day_version(day, self.guild_revision(guild_id, day))
    }

    /// `CaravanVersionPlan`: insert revision 1, or increment on the same day, reset on a
    /// new day.
    fn bump_version(&mut self, guild_id: i64, day: i64) {
        self.versions
            .entry(guild_id)
            .and_modify(|version| {
                if version.day == day {
                    version.revision = version.revision.saturating_add(1);
                } else {
                    version.day = day;
                    version.revision = 1;
                }
            })
            .or_insert(GuildVersion { day, revision: 1 });
    }

    /// `EnlistMemberSave`: persist a copy with `Revision = expected + 1`.
    fn save_member(&mut self, role_id: i64, state: &mut CaravanMemberState) {
        state.revision = state.revision.saturating_add(1);
        self.members.insert(role_id, state.clone());
    }

    pub(crate) fn info(&self, role_id: i64, state: &CaravanMemberState) -> CaravanInfo {
        CaravanInfo {
            player_id: role_id,
            is_award_got: state.is_award_got,
            last_refresh_time: state.last_refresh_time,
            day_version: self.version(state.guild_id, state.day),
            help_other_count: state.help_other_count,
            cur_round: state.cur_round,
            refresh_times: state.refresh_times,
            req_helper_other_count: state.req_help_other_count,
            skus: state.skus.clone(),
        }
    }

    fn check_state(
        &self,
        config: &CaravanConfig,
        state: &CaravanMemberState,
        requested_version: i64,
        sku: Option<&CaravanSku>,
    ) -> i32 {
        if requested_version != self.version(state.guild_id, state.day) {
            ERROR_CARAVAN_ORDER_EXPIRED
        } else if state.cur_round >= config.settings.round_num {
            ERROR_CARAVAN_DEPARTED
        } else if sku.is_none() {
            ERROR_PARAMETER
        } else {
            0
        }
    }

    fn ensure(
        &mut self,
        config: &CaravanConfig,
        actor: &CaravanActor<'_>,
    ) -> Result<CaravanMemberState, i32> {
        let guild_id = actor.valid_guild_id().ok_or(ERROR_NOT_IN_GUILD)?;
        if !actor.eligible(config) {
            return Err(ERROR_NOT_IN_GUILD);
        }
        let role_id = actor.role_id;
        let today = actor.today();
        let mut state = self
            .members
            .get(&role_id)
            .cloned()
            .unwrap_or_else(|| CaravanMemberState {
                day: today,
                guild_id,
                ..Default::default()
            });
        let mut rolled_over = false;
        if state.day != today {
            let old = state.clone();
            state = self.rollover_state(config, role_id, &old, today);
            rolled_over = true;
        }
        if actor.valid_guild_id() != Some(guild_id) || !actor.eligible(config) || state.day != today
        {
            return Err(ERROR_NOT_IN_GUILD);
        }
        if rolled_over {
            self.save_member(role_id, &mut state);
        }
        if state.guild_id != guild_id {
            // Guild switch keeps paid/done slots and daily limits; old-guild help requests expire.
            state.guild_id = guild_id;
            for sku in state
                .skus
                .iter_mut()
                .filter(|sku| sku.status == CARAVAN_STATUS_HELP)
            {
                sku.status = CARAVAN_STATUS_NONE;
                sku.req_help_time = 0;
            }
            self.save_member(role_id, &mut state);
        }
        if state.cur_round < config.settings.round_num && state.skus.is_empty() {
            state.skus = generate_skus(
                config,
                role_id,
                state.day,
                state.cur_round,
                0,
                actor.open_day(),
                actor.play_book,
            );
            self.save_member(role_id, &mut state);
        }
        Ok(state)
    }

    fn rollover_state(
        &mut self,
        config: &CaravanConfig,
        role_id: i64,
        old: &CaravanMemberState,
        today: i64,
    ) -> CaravanMemberState {
        let owed = if !old.is_award_got && old.done_count() >= config.settings.request_item_type_num
        {
            config.departure_award(old)
        } else {
            0
        };
        let award = (owed > 0).then_some(RolloverAward {
            role_id,
            guild_id: old.guild_id,
            old_day: old.day,
            old_round: old.cur_round,
            award_group: owed,
        });
        if let Some(award) = award {
            self.rollover_awards.push(award);
        }
        let mut next = CaravanMemberState {
            day: today,
            guild_id: old.guild_id,
            revision: old.revision,
            pending_awards: old.pending_awards.clone(),
            rollover_awards: old.rollover_awards.clone(),
            ..Default::default()
        };
        if let Some(award) = award {
            next.rollover_awards.push(award);
        }
        next
    }

    /// Offline 05:00 sweep rollover: records the mail obligation and saves a fresh day
    /// without requiring the role to be online or eligible (upstream `RolloverAsync`).
    pub(crate) fn rollover_member_for_tick(
        &mut self,
        config: &CaravanConfig,
        role_id: i64,
        today: i64,
    ) -> Option<CaravanMemberState> {
        let old = self.members.get(&role_id)?.clone();
        if old.day == today {
            return None;
        }
        let mut state = self.rollover_state(config, role_id, &old, today);
        self.save_member(role_id, &mut state);
        Some(state)
    }

    /// Removes the first pending award and persists the order with the next revision.
    pub(crate) fn complete_pending_award(&mut self, role_id: i64) -> Option<CaravanMemberState> {
        let mut state = self.members.get(&role_id)?.clone();
        if state.pending_awards.is_empty() {
            return None;
        }
        state.pending_awards.remove(0);
        self.save_member(role_id, &mut state);
        Some(state)
    }

    /// Read-only `Show` (materializes the order, rollover and guild switch as upstream does).
    pub(crate) fn show(&mut self, config: &CaravanConfig, actor: &CaravanActor<'_>) -> ShowResult {
        if let Err(result) = actor.access(config) {
            return ShowResult::error(result);
        }
        match self.ensure(config, actor) {
            Ok(state) => {
                let info = self.info(actor.role_id, &state);
                ShowResult {
                    result: 0,
                    info: Some(info),
                    state: Some(state),
                }
            }
            Err(result) => ShowResult::error(result),
        }
    }

    pub(crate) fn want_help(
        &mut self,
        config: &CaravanConfig,
        actor: &CaravanActor<'_>,
        sku_index: i64,
        is_cancel: bool,
        requested_version: i64,
    ) -> WantHelpResult {
        if let Err(result) = actor.access(config) {
            return WantHelpResult::error(result);
        }
        let mut state = match self.ensure(config, actor) {
            Ok(state) => state,
            Err(result) => return WantHelpResult::error(result),
        };
        let sku = state.slot(sku_index).cloned();
        let mut result = self.check_state(config, &state, requested_version, sku.as_ref());
        if result == 0 {
            let sku = sku.as_ref().expect("check ensured slot");
            if is_cancel && sku.status != CARAVAN_STATUS_HELP {
                result = ERROR_CARAVAN_NOT_ASKING;
            }
            if result == 0 && !is_cancel && sku.status != CARAVAN_STATUS_NONE {
                result = ERROR_CARAVAN_CANNOT_ASK;
            }
            if result == 0
                && !is_cancel
                && state.done_count() < config.settings.request_item_type_num
            {
                result = ERROR_CARAVAN_LOAD_SHORT;
            }
            if result == 0
                && !is_cancel
                && state.req_help_other_count >= config.settings.request_day_num
            {
                result = ERROR_CARAVAN_HELP_LIMIT;
            }
            if result == 0
                && !is_cancel
                && sku.req_help_time > 0
                && sku
                    .req_help_time
                    .saturating_add(config.settings.request_cd_secs.saturating_mul(1_000))
                    > actor.now_ms
            {
                result = ERROR_COOLDOWN;
            }
        }
        if result == 0 {
            let updated = {
                let slot = state.slot_mut(sku_index).expect("check ensured slot");
                slot.status = if is_cancel {
                    CARAVAN_STATUS_NONE
                } else {
                    CARAVAN_STATUS_HELP
                };
                slot.req_help_time = if is_cancel { 0 } else { actor.now_ms };
                slot.clone()
            };
            if !is_cancel {
                state.req_help_other_count = state.req_help_other_count.saturating_add(1);
            }
            self.save_member(actor.role_id, &mut state);
            return WantHelpResult {
                result: 0,
                sku: Some(updated),
                req_helper_other_count: state.req_help_other_count,
                state: Some(state),
            };
        }
        WantHelpResult {
            result,
            sku: None,
            req_helper_other_count: 0,
            state: Some(state),
        }
    }

    pub(crate) fn help_list(
        &mut self,
        config: &CaravanConfig,
        actor: &CaravanActor<'_>,
    ) -> HelpListResult {
        if let Err(result) = actor.access(config) {
            return HelpListResult::error(result);
        }
        let guild_id = actor.valid_guild_id().expect("access validated guild");
        let own = match self.ensure(config, actor) {
            Ok(state) => state,
            Err(result) => return HelpListResult::error(result),
        };
        let mut result = HelpListResult {
            result: 0,
            day_version: self.version(guild_id, own.day),
            help_other_count: own.help_other_count,
            skus: Vec::new(),
        };
        let Some(guild) = actor.guild.as_ref() else {
            return HelpListResult::error(ERROR_NOT_IN_GUILD);
        };
        for (member_id, member_name) in guild.members {
            let Some(other) = self.members.get(member_id) else {
                continue;
            };
            if other.guild_id != guild_id || other.day != own.day {
                continue;
            }
            for sku in other
                .skus
                .iter()
                .filter(|sku| sku.status == CARAVAN_STATUS_HELP)
            {
                result.skus.push(HelpListEntry {
                    player_id: *member_id,
                    player_name: member_name.clone(),
                    data: sku.clone(),
                });
            }
        }
        result
    }

    pub(crate) fn submit(
        &mut self,
        config: &CaravanConfig,
        actor: &CaravanActor<'_>,
        sku_index: i64,
        requested_version: i64,
        pay: &mut dyn FnMut(&SubmitTerms) -> bool,
    ) -> SubmitResult {
        if let Err(result) = actor.access(config) {
            return SubmitResult::error(sku_index, result);
        }
        let mut state = match self.ensure(config, actor) {
            Ok(state) => state,
            Err(result) => return SubmitResult::error(sku_index, result),
        };
        let sku = state.slot(sku_index).cloned();
        let mut result = self.check_state(config, &state, requested_version, sku.as_ref());
        if result == 0 && sku.as_ref().expect("check ensured slot").status != CARAVAN_STATUS_NONE {
            result = ERROR_CARAVAN_LOADED;
        }
        let mut terms = None;
        if result == 0 {
            let sku = sku.as_ref().expect("check ensured slot");
            let Some(row) = config.transport.get(&sku.cfg_id) else {
                // Upstream leaves Result = 0 without acting on a missing row; fail closed.
                return SubmitResult::error(sku_index, ERROR_UNKNOWN);
            };
            let award = config.slot_award(sku, state.cur_round);
            if row.item <= 0 || row.num <= 0 || award <= 0 {
                result = ERROR_UNKNOWN;
            } else {
                terms = Some(SubmitTerms {
                    sku_index,
                    cost_entry: row.item,
                    cost_count: row.num,
                    award_group: award,
                    cur_round: state.cur_round,
                });
            }
        }
        let Some(terms) = terms else {
            return SubmitResult {
                result,
                sku_index,
                data: None,
                terms: None,
                submitted_count: 0,
                req_helper_other_count: 0,
                cur_round: 0,
            };
        };
        if !pay(&terms) {
            return SubmitResult {
                result: ERROR_ITEMS_SHORT,
                sku_index,
                data: None,
                terms: Some(terms),
                submitted_count: 0,
                req_helper_other_count: 0,
                cur_round: 0,
            };
        }
        let data = {
            let slot = state.slot_mut(sku_index).expect("check ensured slot");
            slot.status = CARAVAN_STATUS_DONE;
            slot.clone()
        };
        self.save_member(actor.role_id, &mut state);
        SubmitResult {
            result: 0,
            sku_index,
            data: Some(data),
            terms: Some(terms),
            submitted_count: state.done_count(),
            req_helper_other_count: state.req_help_other_count,
            cur_round: state.cur_round,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn help_other(
        &mut self,
        config: &CaravanConfig,
        actor: &CaravanActor<'_>,
        target_role_id: i64,
        sku_index: i64,
        requested_version: i64,
        resolve_grants: &mut dyn FnMut(i64) -> Vec<PendingGrant>,
        pay: &mut dyn FnMut(&HelpOtherTerms) -> bool,
    ) -> HelpOtherResult {
        if let Err(result) = actor.access(config) {
            return HelpOtherResult::error(target_role_id, sku_index, result);
        }
        let guild_id = actor.valid_guild_id().expect("access validated guild");
        let mut own = match self.ensure(config, actor) {
            Ok(state) => state,
            Err(result) => return HelpOtherResult::error(target_role_id, sku_index, result),
        };
        let helper_id = actor.role_id;
        let Some(guild) = actor.guild.as_ref() else {
            return HelpOtherResult::error(target_role_id, sku_index, ERROR_NOT_IN_GUILD);
        };
        let target = if guild.members.contains_key(&target_role_id) {
            self.members.get(&target_role_id).cloned()
        } else {
            None
        };
        let result = if target_role_id == helper_id {
            ERROR_CARAVAN_SELF_HELP
        } else if target
            .as_ref()
            .is_none_or(|state| state.guild_id != guild_id)
        {
            ERROR_GUILD_MEMBER_MISSING
        } else if requested_version != self.version(guild_id, own.day) {
            ERROR_CARAVAN_ORDER_EXPIRED
        } else if target
            .as_ref()
            .and_then(|state| state.slot(sku_index))
            .is_none()
        {
            ERROR_PARAMETER
        } else {
            0
        };
        let mut result = result;
        let target = target.filter(|_| result == 0);
        if result == 0 && target.as_ref().expect("target checked").day != own.day {
            result = ERROR_CARAVAN_ORDER_EXPIRED;
        }
        if result == 0
            && target
                .as_ref()
                .and_then(|state| state.slot(sku_index))
                .is_some_and(|sku| sku.status != CARAVAN_STATUS_HELP)
        {
            result = ERROR_CARAVAN_REQUEST_MISSING;
        }
        if result == 0 && own.help_other_count >= config.settings.help_day_num {
            result = ERROR_CARAVAN_HELP_LIMIT;
        }
        if result != 0 {
            return HelpOtherResult::error(target_role_id, sku_index, result);
        }
        let target = target.expect("target checked");
        let sku = target.slot(sku_index).expect("slot checked").clone();
        let Some(row) = config.transport.get(&sku.cfg_id) else {
            // Upstream returns without a result on a missing row; fail closed instead.
            return HelpOtherResult::error(target_role_id, sku_index, ERROR_UNKNOWN);
        };
        let target_award = config.slot_award(&sku, target.cur_round);
        let helper_award = row.award_i;
        if row.item <= 0 || row.num <= 0 || target_award <= 0 || helper_award <= 0 {
            return HelpOtherResult::error(target_role_id, sku_index, ERROR_UNKNOWN);
        }
        let terms = HelpOtherTerms {
            target_role_id,
            sku_index,
            item_id: row.item,
            item_num: row.num,
            helper_award_group: helper_award,
            target_award_group: target_award,
        };
        let grants = resolve_grants(target_award);
        if !pay(&terms) {
            return HelpOtherResult {
                player_id: target_role_id,
                sku_index,
                result: ERROR_ITEMS_SHORT,
                item_id: 0,
                item_num: 0,
            };
        }
        let source_key = format!(
            "guild-caravan:help:{}:{}:{}:{}:{}",
            guild_id, target_role_id, target.day, target.cur_round, sku_index
        );
        let mut target_next = target;
        {
            let slot = target_next
                .slot_mut(sku_index)
                .expect("target slot checked");
            slot.status = CARAVAN_STATUS_DONE;
            slot.helper_name = actor.role_name.to_string();
            slot.helper_id = helper_id;
            slot.req_help_time = 0;
        }
        target_next.pending_awards.push(PendingAward {
            source_key,
            guild_id,
            guild_booked: true,
            grants,
        });
        own.help_other_count = own.help_other_count.saturating_add(1);
        self.save_member(helper_id, &mut own);
        self.save_member(target_role_id, &mut target_next);
        HelpOtherResult {
            player_id: target_role_id,
            sku_index,
            result: 0,
            item_id: terms.item_id as i32,
            item_num: terms.item_num as i32,
        }
    }

    pub(crate) fn depart(
        &mut self,
        config: &CaravanConfig,
        actor: &CaravanActor<'_>,
        pay: &mut dyn FnMut(&DepartTerms) -> bool,
    ) -> DepartResult {
        if let Err(result) = actor.access(config) {
            return DepartResult::error(result);
        }
        let guild_id = actor.valid_guild_id().expect("access validated guild");
        let mut state = match self.ensure(config, actor) {
            Ok(state) => state,
            Err(result) => return DepartResult::error(result),
        };
        let mut result = if state.cur_round >= config.settings.round_num {
            ERROR_CARAVAN_DEPARTED
        } else if state.done_count() < config.settings.request_item_type_num {
            ERROR_CARAVAN_LOAD_SHORT
        } else {
            0
        };
        if result == 0 {
            let group = config.departure_award(&state);
            if group == 0 {
                result = ERROR_UNKNOWN;
            } else {
                let terms = DepartTerms {
                    award_group: group,
                    cur_round: state.cur_round,
                };
                if !pay(&terms) {
                    result = ERROR_UNKNOWN;
                } else {
                    let day = state.day;
                    state.cur_round = state.cur_round.saturating_add(1);
                    state.is_award_got = state.cur_round >= config.settings.round_num;
                    state.skus.clear();
                    // ExchangeAward persists the mutated order and bumps the guild version together.
                    self.bump_version(guild_id, day);
                    self.save_member(actor.role_id, &mut state);
                    if !state.is_award_got {
                        state.skus = generate_skus(
                            config,
                            actor.role_id,
                            state.day,
                            state.cur_round,
                            0,
                            actor.open_day(),
                            actor.play_book,
                        );
                        self.save_member(actor.role_id, &mut state);
                    }
                    let info = self.info(actor.role_id, &state);
                    return DepartResult {
                        result: 0,
                        award_id: group,
                        info: Some(info),
                        state: Some(state),
                    };
                }
            }
        }
        DepartResult {
            result,
            award_id: 0,
            info: None,
            state: Some(state),
        }
    }

    pub(crate) fn refresh(
        &mut self,
        config: &CaravanConfig,
        actor: &CaravanActor<'_>,
        requested_version: i64,
    ) -> RefreshResult {
        if let Err(result) = actor.access(config) {
            return RefreshResult::error(result);
        }
        let guild_id = actor.valid_guild_id().expect("access validated guild");
        let mut state = match self.ensure(config, actor) {
            Ok(state) => state,
            Err(result) => return RefreshResult::error(result),
        };
        let result = if requested_version != self.version(guild_id, state.day) {
            ERROR_CARAVAN_REFRESH_EXPIRED
        } else if state.is_award_got {
            ERROR_CARAVAN_DEPARTED
        } else if state.refresh_times >= config.settings.refresh_num {
            ERROR_CARAVAN_REFRESH_LIMIT
        } else if state
            .skus
            .iter()
            .all(|sku| sku.status != CARAVAN_STATUS_NONE)
        {
            ERROR_CARAVAN_REFRESH_UNAVAILABLE
        } else {
            0
        };
        if result == 0 {
            let mut replacement = generate_skus(
                config,
                actor.role_id,
                state.day,
                state.cur_round,
                state.refresh_times.saturating_add(1),
                actor.open_day(),
                actor.play_book,
            );
            for sku in state
                .skus
                .iter_mut()
                .filter(|sku| sku.status == CARAVAN_STATUS_NONE)
            {
                let kind = config
                    .transport
                    .get(&sku.cfg_id)
                    .map(|row| row.kind)
                    .unwrap_or(0);
                let pick = replacement
                    .iter()
                    .position(|candidate| {
                        config
                            .transport
                            .get(&candidate.cfg_id)
                            .is_some_and(|row| row.kind == kind && candidate.cfg_id != sku.cfg_id)
                    })
                    .or_else(|| {
                        replacement.iter().position(|candidate| {
                            config
                                .transport
                                .get(&candidate.cfg_id)
                                .is_some_and(|row| row.kind == kind)
                        })
                    });
                if let Some(index) = pick {
                    let fresh = replacement.remove(index);
                    sku.cfg_id = fresh.cfg_id;
                }
            }
            state.refresh_times = state.refresh_times.saturating_add(1);
            state.last_refresh_time = actor.now_ms;
            self.save_member(actor.role_id, &mut state);
            self.bump_version(guild_id, state.day);
            let info = self.info(actor.role_id, &state);
            return RefreshResult {
                result: 0,
                info: Some(info),
                state: Some(state),
                version_bumped: true,
            };
        }
        RefreshResult {
            result,
            info: None,
            state: Some(state),
            version_bumped: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ShowResult {
    pub result: i32,
    pub info: Option<CaravanInfo>,
    pub state: Option<CaravanMemberState>,
}

impl ShowResult {
    fn error(result: i32) -> Self {
        Self {
            result,
            info: None,
            state: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WantHelpResult {
    pub result: i32,
    pub sku: Option<CaravanSku>,
    pub req_helper_other_count: i64,
    pub state: Option<CaravanMemberState>,
}

impl WantHelpResult {
    fn error(result: i32) -> Self {
        Self {
            result,
            sku: None,
            req_helper_other_count: 0,
            state: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HelpListEntry {
    pub player_id: i64,
    pub player_name: String,
    pub data: CaravanSku,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HelpListResult {
    pub result: i32,
    pub day_version: i64,
    pub help_other_count: i64,
    pub skus: Vec<HelpListEntry>,
}

impl HelpListResult {
    fn error(result: i32) -> Self {
        Self {
            result,
            day_version: 0,
            help_other_count: 0,
            skus: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SubmitTerms {
    pub sku_index: i64,
    pub cost_entry: i64,
    pub cost_count: i64,
    pub award_group: i64,
    pub cur_round: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SubmitResult {
    pub result: i32,
    pub sku_index: i64,
    pub data: Option<CaravanSku>,
    pub terms: Option<SubmitTerms>,
    pub submitted_count: i64,
    pub req_helper_other_count: i64,
    pub cur_round: i64,
}

impl SubmitResult {
    fn error(sku_index: i64, result: i32) -> Self {
        Self {
            result,
            sku_index,
            data: None,
            terms: None,
            submitted_count: 0,
            req_helper_other_count: 0,
            cur_round: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HelpOtherTerms {
    pub target_role_id: i64,
    pub sku_index: i64,
    pub item_id: i64,
    pub item_num: i64,
    pub helper_award_group: i64,
    pub target_award_group: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HelpOtherResult {
    pub player_id: i64,
    pub sku_index: i64,
    pub result: i32,
    pub item_id: i32,
    pub item_num: i32,
}

impl HelpOtherResult {
    fn error(player_id: i64, sku_index: i64, result: i32) -> Self {
        Self {
            player_id,
            sku_index,
            result,
            item_id: 0,
            item_num: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DepartTerms {
    pub award_group: i64,
    pub cur_round: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DepartResult {
    pub result: i32,
    pub award_id: i64,
    pub info: Option<CaravanInfo>,
    pub state: Option<CaravanMemberState>,
}

impl DepartResult {
    fn error(result: i32) -> Self {
        Self {
            result,
            award_id: 0,
            info: None,
            state: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RefreshResult {
    pub result: i32,
    pub info: Option<CaravanInfo>,
    pub state: Option<CaravanMemberState>,
    pub version_bumped: bool,
}

impl RefreshResult {
    fn error(result: i32) -> Self {
        Self {
            result,
            info: None,
            state: None,
            version_bumped: false,
        }
    }
}

/// Upstream `Generate`: fill each configured category with a stable weighted draw with
/// replacement using the seeded `CompatRandom` stream.
pub(crate) fn generate_skus(
    config: &CaravanConfig,
    role_id: i64,
    day: i64,
    round: i64,
    salt: i64,
    open_day: i64,
    play_book: i64,
) -> Vec<CaravanSku> {
    let mut result = Vec::new();
    let mix = config.settings.mix(round);
    let mut rng = CompatRandom::new(generation_seed(role_id, day, round, salt));
    for (index, count) in mix.iter().enumerate() {
        let kind = (index + 1) as i64;
        let pool = config
            .transport
            .values()
            .filter(|row| {
                row.kind == kind
                    && row.day_min <= open_day
                    && server_level_accepts(row)
                    && multiverse_accepts(row, play_book)
                    && row.basic_weight > 0
                    && config.items.contains(&row.item)
            })
            .collect::<Vec<_>>();
        if pool.is_empty() {
            continue;
        }
        for _ in 0..*count {
            let total = pool
                .iter()
                .map(|row| row.basic_weight)
                .fold(0_i64, |sum, weight| sum.saturating_add(weight));
            if total <= 0 {
                break;
            }
            let mut pick = rng.next_below(total);
            let mut selected = 0;
            for (position, row) in pool.iter().enumerate() {
                pick -= row.basic_weight;
                if pick < 0 {
                    selected = position;
                    break;
                }
                if position == pool.len() - 1 {
                    selected = position;
                }
            }
            result.push(CaravanSku {
                index: result.len() as i64 + 1,
                cfg_id: pool[selected].id,
                status: CARAVAN_STATUS_NONE,
                helper_name: String::new(),
                helper_id: 0,
                req_help_time: 0,
            });
        }
    }
    result
}

fn server_level_accepts(row: &TransportConfigRow) -> bool {
    let Some(levels) = row.server_lv.as_ref() else {
        return false;
    };
    if levels.len() < 2 {
        return false;
    }
    let low = levels[0].unwrap_or(1.0);
    let high = levels[1].unwrap_or(99.0);
    REALM_SERVER_LEVEL >= low && REALM_SERVER_LEVEL <= high
}

fn multiverse_accepts(row: &TransportConfigRow, play_book: i64) -> bool {
    let Some(books) = row.multiverse_array.as_ref() else {
        return false;
    };
    books
        .iter()
        .any(|book| book.is_some_and(|value| value == 0.0 || value == play_book as f64))
}

/// Upstream seed expression cast to `int` (unchecked low 32 bits).
pub(crate) fn generation_seed(role_id: i64, day: i64, round: i64, salt: i64) -> i32 {
    role_id
        .wrapping_mul(7_919)
        .wrapping_add(day.wrapping_mul(104_729))
        .wrapping_add(round.wrapping_mul(15_485_863))
        .wrapping_add(salt.wrapping_mul(32_452_843)) as i32
}

/// Best-effort .NET legacy/source-compatible seeded `System.Random` stream.
/// Exact `NextInt64` distribution details of .NET 10 are not runtime-verifiable here;
/// slot selection uses `next_u64() % max`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CompatRandom {
    seed_array: [i32; 56],
    inext: usize,
    inextp: usize,
}

impl CompatRandom {
    pub(crate) fn new(seed: i32) -> Self {
        let mut seed_array = [0_i32; 56];
        let subtraction = if seed == i32::MIN {
            i32::MAX
        } else {
            seed.abs()
        };
        let mut mj = 161_803_398_i32.wrapping_sub(subtraction);
        seed_array[55] = mj;
        let mut mk = 1_i32;
        let mut ii = 0_usize;
        for i in 1..55 {
            ii += 21;
            if ii >= 55 {
                ii -= 55;
            }
            seed_array[ii] = mk;
            mk = mj.wrapping_sub(mk);
            if mk < 0 {
                mk = mk.wrapping_add(i32::MAX);
            }
            mj = seed_array[ii];
            let _ = i;
        }
        for _ in 1..5 {
            for i in 1..56 {
                let mut n = i + 30;
                if n >= 55 {
                    n -= 55;
                }
                seed_array[i] = seed_array[i].wrapping_sub(seed_array[1 + n]);
                if seed_array[i] < 0 {
                    seed_array[i] = seed_array[i].wrapping_add(i32::MAX);
                }
            }
        }
        Self {
            seed_array,
            inext: 0,
            inextp: 21,
        }
    }

    fn next_sample(&mut self) -> i32 {
        let mut loc_inext = self.inext + 1;
        if loc_inext >= 56 {
            loc_inext = 1;
        }
        let mut loc_inextp = self.inextp + 1;
        if loc_inextp >= 56 {
            loc_inextp = 1;
        }
        let mut ret = self.seed_array[loc_inext].wrapping_sub(self.seed_array[loc_inextp]);
        if ret == i32::MAX {
            ret -= 1;
        }
        if ret < 0 {
            ret = ret.wrapping_add(i32::MAX);
        }
        self.seed_array[loc_inext] = ret;
        self.inext = loc_inext;
        self.inextp = loc_inextp;
        ret
    }

    fn next_u64(&mut self) -> u64 {
        let high = self.next_sample() as u32;
        let low = self.next_sample() as u32;
        ((high as u64) << 32) | low as u64
    }

    pub(crate) fn next_below(&mut self, total: i64) -> i64 {
        if total <= 1 {
            return 0;
        }
        (self.next_u64() % total as u64) as i64
    }
}

/// No season owner exists yet; upstream's fallback playbook is inferred as one,
/// matching the existing shop conversion.
const CARAVAN_FALLBACK_PLAY_BOOK: i64 = 1;
/// `ManifestTypeCommon`, the fallback manifest used by award notifications.
const CARAVAN_REWARD_MANIFEST: i32 = 2;

fn sku_proto(sku: &CaravanSku) -> DbGuildCatShopSku {
    DbGuildCatShopSku {
        status: sku.status,
        index: sku.index,
        cfg_id: sku.cfg_id,
        helper_name: sku.helper_name.clone(),
        req_help_time: sku.req_help_time,
        helper_id: sku.helper_id,
    }
}

struct CaravanOwnedGuild {
    session_guild_id: i64,
    store_guild_id: i64,
    status: i32,
    members: BTreeMap<i64, String>,
}

struct CaravanContext {
    role: RoleInWorld,
    config: CaravanConfig,
    guild: Option<CaravanOwnedGuild>,
    function_open: bool,
    now_ms: i64,
    utc_offset_seconds: i64,
    season_start_secs: i64,
    play_book: i64,
}

impl CaravanContext {
    fn actor(&self) -> CaravanActor<'_> {
        CaravanActor {
            role_id: self.role.row.id,
            role_name: &self.role.row.name,
            // A role loaded into the world always has upstream's `s.Progress`.
            has_progress: true,
            level: i64::from(self.role.row.level),
            function_open: self.function_open,
            guild: self.guild.as_ref().map(|guild| CaravanGuildView {
                session_guild_id: guild.session_guild_id,
                store_guild_id: guild.store_guild_id,
                status: guild.status,
                members: &guild.members,
            }),
            now_ms: self.now_ms,
            utc_offset_seconds: self.utc_offset_seconds,
            season_start_secs: self.season_start_secs,
            play_book: self.play_book,
        }
    }

    fn valid_guild_id(&self) -> Option<i64> {
        self.actor().valid_guild_id()
    }
}

fn decode_caravan_member(row: &GuildCaravanMemberRow) -> Result<CaravanMemberState, ()> {
    if row.revision <= 0 {
        return Err(());
    }
    let state: CaravanMemberState = serde_json::from_slice(&row.state).map_err(|_| ())?;
    if state.revision != row.revision || !state.valid_persisted() {
        return Err(());
    }
    Ok(state)
}

async fn hydrate_caravan_member(
    store: &GuildCaravanStore,
    runtime: &mut CaravanRuntime,
    role_id: i64,
) -> Result<(), ()> {
    match store.load_member(role_id).await {
        Ok(Some(row)) => {
            let state = match decode_caravan_member(&row) {
                Ok(state) => state,
                Err(()) => {
                    warn!(role = role_id, "guild caravan member state is corrupt");
                    return Err(());
                }
            };
            runtime.insert_member_state(role_id, state);
            Ok(())
        }
        Ok(None) => {
            runtime.remove_member(role_id);
            Ok(())
        }
        Err(error) => {
            warn!(role = role_id, %error, "guild caravan member state load failed");
            Err(())
        }
    }
}

async fn hydrate_caravan_version(
    store: &GuildCaravanStore,
    runtime: &mut CaravanRuntime,
    guild_id: i64,
) -> Result<(), ()> {
    match store.load_version(guild_id).await {
        Ok(Some(row)) => {
            if row.day <= 0 || row.revision <= 0 {
                warn!(guild = guild_id, "guild caravan version row is corrupt");
                return Err(());
            }
            runtime.set_guild_version(guild_id, row.day, row.revision);
            Ok(())
        }
        Ok(None) => {
            runtime.remove_guild_version(guild_id);
            Ok(())
        }
        Err(error) => {
            warn!(guild = guild_id, %error, "guild caravan version load failed");
            Err(())
        }
    }
}

async fn persist_caravan_member(
    store: &GuildCaravanStore,
    role_id: i64,
    before: Option<&CaravanMemberState>,
    after: Option<&CaravanMemberState>,
) -> Result<(), ()> {
    let Some(after) = after else {
        return Ok(());
    };
    if before == Some(after) {
        return Ok(());
    }
    if !after.valid_persisted() {
        warn!(
            role = role_id,
            "refusing to persist invalid guild caravan member state"
        );
        return Err(());
    }
    let bytes = match serde_json::to_vec(after) {
        Ok(bytes) => bytes,
        Err(error) => {
            warn!(role = role_id, %error, "guild caravan member encode failed");
            return Err(());
        }
    };
    let expected = before.map(|state| state.revision);
    if let Err(error) = store
        .save_member(role_id, expected, bytes, after.revision)
        .await
    {
        warn!(role = role_id, %error, "guild caravan member save failed");
        return Err(());
    }
    Ok(())
}

fn bag_capacity_ok(data: &GameData, items: &[ItemRow]) -> bool {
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

struct StagedSubmit {
    items: Vec<ItemRow>,
    currency: Vec<(i32, i64)>,
    level: i32,
    exp: i64,
    job_level: i32,
    job_exp: i64,
    guild_credits: GuildCredits,
    notice: GetRewardNotify,
}

/// Direct guild-resource grants. Upstream `AwardEffects` special-cases only 104;
/// 105-107 remain personal currency for the existing guild-currency deposit path.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct GuildCredits {
    funds: i64,
}

impl GuildCredits {
    fn add(&mut self, grant: &crate::awards::Grant) -> Result<(), i32> {
        if grant.count <= 0 || grant.count > i64::from(i32::MAX) {
            return Err(crate::progression::ERROR_REWARD);
        }
        if grant.entry == 104 {
            self.funds = self
                .funds
                .checked_add(grant.count)
                .ok_or(crate::progression::ERROR_REWARD)?;
        }
        Ok(())
    }

    fn from_pending(grants: &[PendingGrant]) -> Result<Self, i32> {
        let mut credits = Self::default();
        for grant in grants {
            credits.add(&crate::awards::Grant {
                entry: grant.entry,
                count: i64::from(grant.count),
                bind: grant.bind_type,
            })?;
        }
        Ok(credits)
    }

    fn is_empty(self) -> bool {
        self == Self::default()
    }

    fn checked_add(self, other: Self) -> Option<Self> {
        Some(Self {
            funds: self.funds.checked_add(other.funds)?,
        })
    }
}

/// Safe local subset: unbound personal grants/currency, base/job EXP and direct guild
/// resources. Binding fails closed because the persisted item model has no bind fields.
fn safe_caravan_grants(grants: &[crate::awards::Grant]) -> Result<(), i32> {
    if grants
        .iter()
        .any(|grant| grant.bind != 0 || grant.count <= 0 || grant.count > i64::from(i32::MAX))
    {
        return Err(crate::progression::ERROR_REWARD);
    }
    Ok(())
}

fn exact_caravan_i64(value: &Value) -> Option<i64> {
    number(value).and_then(|value| {
        (value.is_finite()
            && value.fract() == 0.0
            && value >= i64::MIN as f64
            && value < i64::MAX as f64)
            .then_some(value as i64)
    })
}

fn resolve_caravan_plan(
    data: &GameData,
    level: i32,
    career: i32,
    open_day: i64,
    award_group: i64,
) -> Result<Vec<crate::awards::Grant>, i32> {
    // The shared resolver intentionally rejects virtual 101 in `_kAward`. Caravan has
    // upstream evidence for it, so parse only the fixed-plan form here; random pools that
    // also contain 101 remain fail-closed rather than silently dropping the job EXP.
    if !caravan_fixed_plan_has_job_exp(data, award_group) {
        let plan = crate::awards::resolve(
            data,
            award_group,
            level,
            career,
            open_day.min(i32::MAX as i64) as i32,
            &mut rand::thread_rng(),
        )
        .map_err(|_| crate::progression::ERROR_REWARD)?;
        safe_caravan_grants(&plan.grants)?;
        return Ok(plan.grants);
    }
    let group = data
        .row("MultiverseGroupConfig", award_group)
        .ok_or(crate::progression::ERROR_REWARD)?;
    if int(group, "_iType") != 0 {
        return Err(crate::progression::ERROR_REWARD);
    }
    let award = int(group, "_iValue_default");
    let rows = data
        .row("AwardConfig", award)
        .and_then(Value::as_array)
        .filter(|rows| !rows.is_empty())
        .ok_or(crate::progression::ERROR_REWARD)?;
    if rows.len() != 1 && open_day <= 0 {
        return Err(crate::progression::ERROR_REWARD);
    }
    let row = if rows.len() == 1 {
        &rows[0]
    } else {
        let ranges = rows
            .iter()
            .map(|row| {
                let days = row
                    .get("_kServerOpenDay")
                    .and_then(Value::as_array)
                    .filter(|days| days.len() >= 2)
                    .ok_or(crate::progression::ERROR_REWARD)?;
                Ok((
                    int_value(&days[0]).unwrap_or(1),
                    int_value(&days[1]).unwrap_or(i64::MAX),
                ))
            })
            .collect::<Result<Vec<_>, i32>>()?;
        rows.iter()
            .zip(ranges.iter())
            .find(|(_, (from, to))| open_day >= *from && open_day <= *to)
            .map(|(row, _)| row)
            .or_else(|| {
                rows.iter()
                    .zip(ranges.iter())
                    .filter(|(_, (from, _))| *from <= open_day)
                    .max_by_key(|(_, (from, _))| *from)
                    .map(|(row, _)| row)
            })
            .ok_or(crate::progression::ERROR_REWARD)?
    };
    if let Some(conditions) = row.get("_kCondition").and_then(Value::as_array) {
        for condition in conditions {
            let condition = condition
                .as_array()
                .filter(|condition| condition.len() == 3)
                .ok_or(crate::progression::ERROR_REWARD)?;
            if int_value(&condition[0]) != Some(2)
                || i64::from(level) < int_value(&condition[1]).unwrap_or(0)
                || i64::from(level) > int_value(&condition[2]).unwrap_or(i64::MAX)
            {
                return Err(crate::progression::ERROR_REWARD);
            }
        }
    }
    if data
        .table("AwardRestricConfig")
        .values()
        .any(|restriction| int(restriction, "_iRewardID") == award)
        || int(row, "_iDropPool") != 0
    {
        return Err(crate::progression::ERROR_REWARD);
    }
    let mut grants = Vec::new();
    if let Some(exp) = row.get("_kEXP") {
        let exp = exp.as_array().ok_or(crate::progression::ERROR_REWARD)?;
        if exp.len() != 2
            || exp[0].as_i64() != Some(1)
            || exp[1]
                .as_i64()
                .is_none_or(|count| count <= 0 || count > i64::from(i32::MAX))
        {
            return Err(crate::progression::ERROR_REWARD);
        }
        grants.push(crate::awards::Grant {
            entry: 100,
            count: exp[1].as_i64().unwrap_or(0),
            bind: 0,
        });
    }
    if let Some(fixed) = row.get("_kAward") {
        let tuples = fixed.as_array().ok_or(crate::progression::ERROR_REWARD)?;
        for tuple in tuples {
            let tuple = tuple.as_array().ok_or(crate::progression::ERROR_REWARD)?;
            if !(3..=4).contains(&tuple.len()) {
                return Err(crate::progression::ERROR_REWARD);
            }
            let entry = i32::try_from(
                exact_caravan_i64(&tuple[0]).ok_or(crate::progression::ERROR_REWARD)?,
            )
            .map_err(|_| crate::progression::ERROR_REWARD)?;
            let count = exact_caravan_i64(&tuple[1])
                .filter(|count| *count > 0)
                .ok_or(crate::progression::ERROR_REWARD)?;
            let bind = i32::try_from(
                exact_caravan_i64(&tuple[2]).ok_or(crate::progression::ERROR_REWARD)?,
            )
            .map_err(|_| crate::progression::ERROR_REWARD)?;
            if tuple.len() == 4 && int_value(&tuple[3]).unwrap_or(-1) != 0 {
                return Err(crate::progression::ERROR_REWARD);
            }
            if data.row("ItemConfig", i64::from(entry)).is_none() {
                return Err(crate::progression::ERROR_REWARD);
            }
            grants.push(crate::awards::Grant { entry, count, bind });
        }
    }
    safe_caravan_grants(&grants)?;
    Ok(grants)
}

fn caravan_fixed_plan_has_job_exp(data: &GameData, award_group: i64) -> bool {
    let Some(group) = data.row("MultiverseGroupConfig", award_group) else {
        return false;
    };
    let Some(rows) = data
        .row("AwardConfig", int(group, "_iValue_default"))
        .and_then(Value::as_array)
    else {
        return false;
    };
    // Selection is repeated by the strict parser above. Looking across rows here is
    // conservative: it may select the strict path, never skip a configured 101.
    rows.iter().any(|row| {
        row.get("_kAward")
            .and_then(Value::as_array)
            .is_some_and(|tuples| {
                tuples.iter().any(|tuple| {
                    tuple
                        .as_array()
                        .and_then(|tuple| tuple.first())
                        .and_then(int_value)
                        == Some(101)
                })
            })
    })
}

fn resolve_safe_caravan_plan(
    data: &GameData,
    level: i32,
    career: i32,
    open_day: i64,
    award_group: i64,
) -> Result<Vec<crate::awards::Grant>, i32> {
    resolve_caravan_plan(data, level, career, open_day, award_group)
}

fn stage_caravan_grants(
    data: &GameData,
    role: &RoleInWorld,
    mut items: Vec<ItemRow>,
    mut currency: Vec<(i32, i64)>,
    grants: Vec<crate::awards::Grant>,
    open_day: i64,
) -> Result<StagedSubmit, i32> {
    safe_caravan_grants(&grants)?;
    let mut base_exp = 0_i64;
    let mut job_exp = 0_i64;
    let mut guild_credits = GuildCredits::default();
    let mut ordinary = Vec::new();
    for grant in &grants {
        match grant.entry {
            100 => {
                base_exp = base_exp
                    .checked_add(grant.count)
                    .ok_or(crate::progression::ERROR_REWARD)?
            }
            101 => {
                job_exp = job_exp
                    .checked_add(grant.count)
                    .ok_or(crate::progression::ERROR_REWARD)?
            }
            104 => guild_credits.add(grant)?,
            _ => ordinary.push((i64::from(grant.entry), grant.count)),
        }
    }
    job_exp = job_exp
        .checked_add(crate::rewards::job_exp(data, base_exp))
        .ok_or(crate::progression::ERROR_REWARD)?;
    crate::grant_items(data, &mut items, &mut currency, &ordinary);
    if !bag_capacity_ok(data, &items) {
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
        job_exp,
        open_day,
    );
    let mut notice = GetRewardNotify {
        target_uid: role.row.id,
        ..Default::default()
    };
    notice.reward_type.push(CARAVAN_REWARD_MANIFEST);
    for grant in &grants {
        // Upstream GetRewardNotify excludes EXP entries 100/101.
        if grant.entry == 100 || grant.entry == 101 {
            continue;
        }
        let stack = grant.count.min(i64::from(i32::MAX)) as i32;
        let reward = if data
            .row("ItemConfig", i64::from(grant.entry))
            .is_some_and(|row| int(row, "_iType") == 1)
        {
            ItemBaseInfo {
                item_entry: grant.entry,
                stack,
                ..Default::default()
            }
        } else if let Some(item) = items.iter().find(|item| item.entry == grant.entry) {
            let mut info = crate::item_base_info(data, item);
            info.stack = stack;
            info
        } else {
            ItemBaseInfo {
                item_entry: grant.entry,
                stack,
                ..Default::default()
            }
        };
        notice.rewards.push(reward);
    }
    Ok(StagedSubmit {
        items,
        currency,
        level: progress.level,
        exp: progress.exp,
        job_level: progress.job_level,
        job_exp: progress.job_exp,
        guild_credits,
        notice,
    })
}

fn stage_caravan_submit_reward(
    data: &GameData,
    role: &RoleInWorld,
    items: Vec<ItemRow>,
    currency: Vec<(i32, i64)>,
    award_group: i64,
    open_day: i64,
) -> Result<StagedSubmit, i32> {
    let grants =
        resolve_safe_caravan_plan(data, role.row.level, role.row.career, open_day, award_group)?;
    stage_caravan_grants(data, role, items, currency, grants, open_day)
}

fn resolve_pending_grants(
    data: &GameData,
    level: i32,
    career: i32,
    open_day: i64,
    award_group: i64,
) -> Result<Vec<PendingGrant>, i32> {
    let grants = resolve_safe_caravan_plan(data, level, career, open_day, award_group)?;
    grants
        .into_iter()
        .map(|grant| {
            Ok(PendingGrant {
                entry: grant.entry,
                count: i32::try_from(grant.count).map_err(|_| crate::progression::ERROR_REWARD)?,
                bind_type: grant.bind,
                expire_time_stamp: 0,
            })
        })
        .collect()
}

/// Upstream rollover mail 1023 attachments: resolved grants except guild funds (104), with
/// empty LanguageData content params. Binding/job-EXP fail closed because local mail storage
/// has no bind fields and its claim path treats 101 as currency rather than job EXP.
fn rollover_mail_attachments(
    data: &GameData,
    level: i32,
    career: i32,
    open_day: i64,
    award_group: i64,
) -> Result<Vec<MailAttachment>, i32> {
    let grants = resolve_caravan_plan(data, level, career, open_day, award_group)?;
    if grants
        .iter()
        .any(|grant| grant.bind != 0 || grant.entry == 101)
    {
        return Err(crate::progression::ERROR_REWARD);
    }
    let mut attachments = Vec::new();
    for grant in grants.iter().filter(|grant| grant.entry != 104) {
        if grant.count <= 0 || grant.count > i64::from(i32::MAX) {
            return Err(crate::progression::ERROR_REWARD);
        }
        attachments.push(MailAttachment {
            entry: grant.entry,
            count: grant.count,
        });
    }
    Ok(attachments)
}

fn write_caravan_member_in(
    conn: &Connection,
    role_id: i64,
    expected: Option<i64>,
    bytes: &[u8],
    revision: i64,
) -> Result<(), DbError> {
    let changed = match expected {
        Some(expected) => conn.execute(
            "UPDATE guild_caravan_member SET state=?1, revision=?2
             WHERE role_id=?3 AND revision=?4",
            params![bytes, revision, role_id, expected],
        )?,
        None => conn.execute(
            "INSERT INTO guild_caravan_member(role_id,state,revision) VALUES(?1,?2,?3)",
            params![role_id, bytes, revision],
        )?,
    };
    if changed != 1 {
        return Err(DbError::Commit(format!(
            "guild caravan member {role_id} revision conflict"
        )));
    }
    Ok(())
}

fn replace_caravan_bag_in(
    conn: &Connection,
    role_id: i64,
    items: &[ItemRow],
    currency: &[(i32, i64)],
) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM item WHERE role_id=?1", [role_id])?;
    for item in items {
        conn.execute(
            "INSERT INTO item
             (role_id,guid,entry,stack,pack,sort,expire_tm,is_locked,grid,attrs,enchantments,
              bind_type,bind_expire)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
            params![
                role_id,
                item.guid,
                item.entry,
                item.stack,
                item.pack,
                item.sort,
                item.expire_tm,
                item.is_locked,
                item.grid,
                serde_json::to_string(&item.attrs).expect("item attrs serialize"),
                serde_json::to_string(&item.enchantments).expect("item enchantments serialize"),
                item.bind_type,
                item.bind_expire,
            ],
        )?;
    }
    conn.execute("DELETE FROM currency WHERE role_id=?1", [role_id])?;
    for (entry, amount) in currency {
        conn.execute(
            "INSERT INTO currency(role_id,entry,amount) VALUES(?1,?2,?3)",
            params![role_id, entry, amount],
        )?;
    }
    Ok(())
}

fn require_caravan_guild_member_in(
    conn: &Connection,
    role_id: i64,
    guild_id: i64,
) -> Result<(), DbError> {
    let guild: Option<i64> = conn
        .query_row(
            "SELECT guild_id FROM guild_member WHERE role_id=?1",
            [role_id],
            |row| row.get(0),
        )
        .optional()?;
    if guild != Some(guild_id) {
        return Err(DbError::Rejected);
    }
    Ok(())
}

/// `GuildCaravanRewardPlan` funds portion. No personal currency is debited: 104 is a
/// direct guild grant, not a `deposit_guild_currencies` exchange.
fn credit_caravan_guild_in(
    conn: &Connection,
    guild_id: i64,
    credits: GuildCredits,
) -> Result<(), DbError> {
    if credits.is_empty() {
        return Ok(());
    }
    let status: Option<i64> = conn
        .query_row("SELECT status FROM guild WHERE id=?1", [guild_id], |row| {
            row.get(0)
        })
        .optional()?;
    if status != Some(i64::from(GUILD_STATUS_NORMAL)) {
        return Err(DbError::Rejected);
    }
    let funds: i64 = conn.query_row("SELECT funds FROM guild WHERE id=?1", [guild_id], |row| {
        row.get(0)
    })?;
    let funds = funds.checked_add(credits.funds).ok_or(DbError::Rejected)?;
    conn.execute(
        "UPDATE guild SET funds=?2 WHERE id=?1",
        params![guild_id, funds],
    )?;
    Ok(())
}

/// One cross-stack commit for rewards. The caller stages all pure changes first; any SQL
/// failure leaves caravan CAS/version, role progress/bag, task book and guild funds unchanged.
#[allow(clippy::too_many_arguments)]
async fn commit_caravan_reward(
    db: &Arc<Db>,
    role_id: i64,
    expected_revision: Option<i64>,
    state: &[u8],
    revision: i64,
    staged: &StagedSubmit,
    task_update: Option<(Option<Vec<u8>>, Vec<u8>)>,
    version: Option<(i64, i64, i64)>,
    target: Option<(i64, Option<i64>, Vec<u8>, i64)>,
    guild_credit: Option<(i64, GuildCredits)>,
) -> Result<(), DbError> {
    let state = state.to_vec();
    let items = staged.items.clone();
    let currency = staged.currency.clone();
    let (level, exp, job_level, job_exp) =
        (staged.level, staged.exp, staged.job_level, staged.job_exp);
    db.write(move |conn| {
        if let Some((guild_id, _)) = guild_credit {
            require_caravan_guild_member_in(conn, role_id, guild_id)?;
        }
        if let Some((target_id, _, _, _)) = target.as_ref() {
            if let Some((guild_id, _)) = guild_credit {
                require_caravan_guild_member_in(conn, *target_id, guild_id)?;
            }
        }
        write_caravan_member_in(conn, role_id, expected_revision, &state, revision)?;
        if let Some((target_id, expected, bytes, revision)) = target {
            write_caravan_member_in(conn, target_id, expected, &bytes, revision)?;
        }
        if let Some((guild_id, day, revision)) = version {
            conn.execute(
                "INSERT INTO guild_caravan_version(guild_id,day,revision) VALUES(?1,?2,?3)
                 ON CONFLICT(guild_id) DO UPDATE SET day=excluded.day,revision=excluded.revision",
                params![guild_id, day, revision],
            )?;
        }
        let changed = conn.execute(
            "UPDATE role SET level=?1,exp=?2,job_level=?3,job_exp=?4 WHERE id=?5",
            params![level, exp, job_level, job_exp, role_id],
        )?;
        if changed != 1 {
            return Err(DbError::Rejected);
        }
        replace_caravan_bag_in(conn, role_id, &items, &currency)?;
        if let Some((expected, bytes)) = task_update {
            let changed = conn.execute(
                "UPDATE role SET task_book=?2 WHERE id=?1 AND task_book IS ?3",
                params![role_id, bytes, expected],
            )?;
            if changed != 1 {
                return Err(DbError::Commit("task-book revision conflict".into()));
            }
        }
        if let Some((guild_id, credits)) = guild_credit {
            credit_caravan_guild_in(conn, guild_id, credits)?;
        }
        Ok(())
    })
    .await
}

/// `TaskService.StageCaravanDeparture`: one event for every running quest with the exact
/// supported target `[104011, n]`. Only fully supported completed books become Finished.
fn stage_caravan_departure_tasks(
    book: &mut DbTaskInfo,
    defs: &HashMap<i64, ro3_data::tasks::TaskDef>,
) -> Vec<TaskInfo> {
    let mut changed = Vec::new();
    for info in book
        .infos
        .values_mut()
        .filter(|info| info.status == TASK_RUNNING)
    {
        let Some(def) = defs.get(&info.task_id) else {
            continue;
        };
        let mut advanced = false;
        for (index, target) in def.targets.iter().enumerate() {
            if index >= info.complete_num.len() {
                continue;
            }
            let Some(required) = caravan_required(target) else {
                continue;
            };
            let next = info.complete_num[index].saturating_add(1).min(required);
            if next != info.complete_num[index] {
                info.complete_num[index] = next;
                advanced = true;
            }
        }
        if advanced {
            if !def.targets.is_empty()
                && def
                    .targets
                    .iter()
                    .all(|target| caravan_supported_target(target))
                && def.targets.iter().enumerate().all(|(index, target)| {
                    info.complete_num.get(index).copied().unwrap_or(0)
                        >= caravan_required(target).unwrap_or(1)
                })
            {
                info.status = TASK_FINISH;
            }
            changed.push(info.clone());
        }
    }
    changed
}

fn caravan_required(target: &[i64]) -> Option<i64> {
    match target {
        [kind, count] if *kind == TASK_TARGET_CARAVAN => Some(*count),
        [kind, 1] if matches!(*kind, 104001 | 104003 | 104005 | 104004 | 101019 | 106701) => {
            Some(1)
        }
        [kind, _, count]
            if matches!(
                *kind,
                104003 | 104002 | 104014 | 310001 | 103043 | 103042 | 103050 | 103051 | 103046
            ) =>
        {
            Some(*count)
        }
        [kind, count] if matches!(*kind, 101002 | 104012 | 104013 | 101018 | 106903) => {
            Some(*count)
        }
        _ => None,
    }
}

/// Conservative mirror of the target forms supported by the local task runtime. Unknown
/// targets remain unsupported: progress can advance, but the book is not falsely finished.
fn caravan_supported_target(target: &[i64]) -> bool {
    caravan_required(target).is_some_and(|count| count > 0)
}

impl LoopState {
    fn guild_caravan_store(&self) -> GuildCaravanStore {
        GuildCaravanStore::new(Arc::clone(self.roles.db()))
    }

    async fn publish_caravan_guild_resources(&self, guild_id: i64) {
        let Ok((funds, prestige, contribution)) = self.guild_store.guild_resources(guild_id).await
        else {
            return;
        };
        let notify = GuildBaseInfoChangeNtf {
            tp: ro3_proto::romsg::guild_base_info_change_ntf::ChangeType::ChangeResource as i32,
            resource: Some(GuildResource {
                money: funds,
                contribute: contribution,
                reputation: prestige,
                ..Default::default()
            }),
            ..Default::default()
        };
        let members = self.guild_store.members(guild_id).await.unwrap_or_default();
        for member in members {
            if let Some(session_id) = self.role_owner.get(&member.role_id) {
                self.send_game(*session_id, crate::msg_id::GUILD_BASE_CHANGE, &notify);
            }
        }
    }

    async fn load_caravan_context(
        &self,
        session_id: u64,
        now_ms: i64,
    ) -> Result<Option<CaravanContext>, ()> {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return Ok(None);
        };
        let config = CaravanConfig::from_data(self.world_data.data());
        let guild = match self.guild_store.for_role(role.row.id).await {
            Ok(Some((guild, member))) => {
                let members = match self.guild_store.members(guild.id).await {
                    Ok(members) => members
                        .into_iter()
                        .map(|member| (member.role_id, member.name))
                        .collect(),
                    Err(error) => {
                        warn!(guild = guild.id, %error, "guild caravan roster load failed");
                        return Err(());
                    }
                };
                Some(CaravanOwnedGuild {
                    session_guild_id: member.guild_id,
                    store_guild_id: guild.id,
                    status: guild.status,
                    members,
                })
            }
            Ok(None) => None,
            Err(error) => {
                warn!(role = role.row.id, %error, "guild caravan membership load failed");
                return Err(());
            }
        };
        let function_open = self.role_function_open(&role, CARAVAN_FUNCTION_ID);
        Ok(Some(CaravanContext {
            role,
            config,
            guild,
            function_open,
            now_ms,
            utc_offset_seconds: self.config.utc_offset_seconds,
            // No season owner exists yet; server open time is the current open-day anchor.
            season_start_secs: self.config.server_open_time_secs as i64,
            play_book: CARAVAN_FALLBACK_PLAY_BOOK,
        }))
    }

    /// Drains recorded 05:00 rollover mail obligations that could not be delivered.
    #[cfg(test)]
    pub(crate) fn drain_guild_caravan_rollover_awards(&mut self) -> Vec<RolloverAward> {
        self.guild_caravan.drain_rollover_awards()
    }

    async fn caravan_role_progress(&self, role_id: i64) -> Option<(i32, i32)> {
        if let Some(session_id) = self.role_owner.get(&role_id).copied() {
            if let Some(role) = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .filter(|role| role.row.id == role_id)
            {
                return Some((role.row.level, role.row.career));
            }
        }
        let row = self.roles.get(role_id).await.ok().flatten()?;
        Some((row.level, row.career))
    }

    /// Delivers template mail 1023 for outstanding rollover obligations of one role.
    /// Failed or unsupported deliveries keep the obligation for a later tick retry.
    async fn deliver_guild_caravan_rollover_mail(&mut self, role_id: i64, now_ms: i64) {
        let Some(mail) = self.config.mail.clone() else {
            return;
        };
        let awards = self
            .guild_caravan
            .rollover_awards()
            .iter()
            .filter(|award| award.role_id == role_id)
            .copied()
            .collect::<Vec<_>>();
        if awards.is_empty() {
            return;
        }
        let Some((level, career)) = self.caravan_role_progress(role_id).await else {
            warn!(
                role = role_id,
                "guild caravan rollover recipient is missing"
            );
            return;
        };
        let data = self.world_data.data().clone();
        let store = self.guild_caravan_store();
        let now_secs = now_ms.div_euclid(1_000).max(0) as u64;
        let open_day = ro3_data::GameData::server_day(self.config.server_open_time_secs, now_secs);
        for award in awards {
            let attachments = match rollover_mail_attachments(
                &data,
                level,
                career,
                open_day,
                award.award_group,
            ) {
                Ok(attachments) => attachments,
                Err(code) => {
                    warn!(
                        role = role_id,
                        award_group = award.award_group,
                        code,
                        "guild caravan rollover mail reward is unsupported"
                    );
                    continue;
                }
            };
            let source_key = format!(
                "guild-caravan:rollover:{}:{}:{}:{}",
                role_id, award.old_day, award.old_round, award.award_group
            );
            match mail
                .deliver_template_mail_with_source_key(
                    role_id,
                    1023,
                    Vec::new(),
                    attachments,
                    source_key,
                )
                .await
            {
                Ok(_) => {
                    let snapshot = self.guild_caravan.clone();
                    let Some((expected_revision, next)) =
                        self.guild_caravan.complete_rollover_award(role_id, award)
                    else {
                        continue;
                    };
                    let bytes = match serde_json::to_vec(&next) {
                        Ok(bytes) => bytes,
                        Err(error) => {
                            self.guild_caravan = snapshot;
                            warn!(role = role_id, %error, "guild caravan rollover completion encode failed");
                            continue;
                        }
                    };
                    if let Err(error) = store
                        .save_member(role_id, Some(expected_revision), bytes, next.revision)
                        .await
                    {
                        self.guild_caravan = snapshot;
                        warn!(role = role_id, %error, "guild caravan rollover completion save failed");
                    }
                }
                Err(error) => {
                    warn!(role = role_id, %error, "guild caravan rollover mail delivery failed");
                }
            }
        }
    }

    /// Delivers pending requester awards to an online role (upstream `DeliverPendingAsync`).
    async fn deliver_guild_caravan_pending(
        &mut self,
        role_id: i64,
        session_id: u64,
        now_ms: i64,
    ) -> Result<(), i32> {
        let store = self.guild_caravan_store();
        if self.guild_caravan.member(role_id).is_none() {
            hydrate_caravan_member(&store, &mut self.guild_caravan, role_id)
                .await
                .map_err(|_| ERROR_UNKNOWN)?;
        }
        let data = self.world_data.data().clone();
        let now_secs = now_ms.div_euclid(1_000).max(0) as u64;
        let open_day = ro3_data::GameData::server_day(self.config.server_open_time_secs, now_secs);
        loop {
            let Some(state) = self.guild_caravan.member(role_id).cloned() else {
                return Ok(());
            };
            let Some(pending) = state.pending_awards.first().cloned() else {
                return Ok(());
            };
            let Some(base_role) = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .filter(|role| role.row.id == role_id)
                .cloned()
            else {
                return Ok(());
            };
            let grants = pending
                .grants
                .iter()
                .map(|grant| crate::awards::Grant {
                    entry: grant.entry,
                    count: i64::from(grant.count),
                    bind: grant.bind_type,
                })
                .collect::<Vec<_>>();
            let staged = stage_caravan_grants(
                &data,
                &base_role,
                base_role.items.clone(),
                base_role.currency.clone(),
                grants,
                open_day,
            )?;
            let snapshot = self.guild_caravan.clone();
            let before = state;
            let Some(after) = self.guild_caravan.complete_pending_award(role_id) else {
                self.guild_caravan = snapshot;
                return Ok(());
            };
            if !after.valid_persisted() {
                self.guild_caravan = snapshot;
                return Err(ERROR_UNKNOWN);
            }
            let bytes = match serde_json::to_vec(&after) {
                Ok(bytes) => bytes,
                Err(error) => {
                    warn!(role = role_id, %error, "guild caravan pending member encode failed");
                    self.guild_caravan = snapshot;
                    return Err(ERROR_UNKNOWN);
                }
            };
            let live_valid = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .is_some_and(|role| role.row.id == role_id);
            if !live_valid {
                self.guild_caravan = snapshot;
                return Ok(());
            }
            let guild_credits = if pending.guild_booked {
                GuildCredits::default()
            } else {
                GuildCredits::from_pending(&pending.grants).map_err(|_| ERROR_UNKNOWN)?
            };
            let guild_credit =
                (!guild_credits.is_empty()).then_some((pending.guild_id, guild_credits));
            if let Err(error) = commit_caravan_reward(
                self.roles.db(),
                role_id,
                Some(before.revision),
                &bytes,
                after.revision,
                &staged,
                None,
                None,
                None,
                guild_credit,
            )
            .await
            {
                warn!(role = role_id, %error, "guild caravan pending award commit failed");
                self.guild_caravan = snapshot;
                return Err(ERROR_UNKNOWN);
            }
            if !pending.guild_booked && !guild_credits.is_empty() {
                self.publish_caravan_guild_resources(pending.guild_id).await;
            }
            let levelled = if let Some(role) = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())
            {
                let levelled = staged.level > role.row.level;
                role.row.level = staged.level;
                role.row.exp = staged.exp;
                role.row.job_level = staged.job_level;
                role.row.job_exp = staged.job_exp;
                role.items = staged.items;
                role.currency = staged.currency;
                levelled
            } else {
                false
            };
            self.send_items_sync(session_id).await;
            self.send_base_info_sync(session_id);
            self.publish_power(session_id, false).await;
            if levelled {
                self.publish_level_up(session_id);
            }
        }
    }

    /// 32247 `GuildCatShopShowReq`.
    pub(crate) async fn guild_caravan_show(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        self.guild_caravan_show_at(session_id, body, crate::now_ms() as i64)
            .await
    }

    /// Clock-injected form of [`Self::guild_caravan_show`] for tests.
    pub(crate) async fn guild_caravan_show_at(
        &mut self,
        session_id: u64,
        body: &[u8],
        now_ms: i64,
    ) -> Result<(), String> {
        let _ = GuildCatShopShowReq::decode(body).map_err(|_| "bad GuildCatShopShowReq")?;
        let ctx = match self.load_caravan_context(session_id, now_ms).await {
            Ok(Some(ctx)) => ctx,
            Ok(None) => return Ok(()),
            Err(()) => {
                self.send_game(
                    session_id,
                    MSG_GUILD_CARAVAN_SHOW,
                    &GuildCatShopShowResp {
                        result: ERROR_UNKNOWN,
                        ..Default::default()
                    },
                );
                return Ok(());
            }
        };
        if let Err(result) = ctx.actor().access(&ctx.config) {
            self.send_game(
                session_id,
                MSG_GUILD_CARAVAN_SHOW,
                &GuildCatShopShowResp {
                    result,
                    ..Default::default()
                },
            );
            return Ok(());
        }
        let guild_id = ctx.valid_guild_id().expect("access validated guild");
        let role_id = ctx.role.row.id;
        let snapshot = self.guild_caravan.clone();
        let store = self.guild_caravan_store();
        if hydrate_caravan_version(&store, &mut self.guild_caravan, guild_id)
            .await
            .is_err()
            || hydrate_caravan_member(&store, &mut self.guild_caravan, role_id)
                .await
                .is_err()
        {
            self.guild_caravan = snapshot;
            self.send_game(
                session_id,
                MSG_GUILD_CARAVAN_SHOW,
                &GuildCatShopShowResp {
                    result: ERROR_UNKNOWN,
                    ..Default::default()
                },
            );
            return Ok(());
        }
        let before = self.guild_caravan.member(role_id).cloned();
        let result = self.guild_caravan.show(&ctx.config, &ctx.actor());
        if result.result != 0 {
            self.guild_caravan = snapshot;
            self.send_game(
                session_id,
                MSG_GUILD_CARAVAN_SHOW,
                &GuildCatShopShowResp {
                    result: result.result,
                    ..Default::default()
                },
            );
            return Ok(());
        }
        let after = self.guild_caravan.member(role_id).cloned();
        if persist_caravan_member(&store, role_id, before.as_ref(), after.as_ref())
            .await
            .is_err()
        {
            self.guild_caravan = snapshot;
            self.send_game(
                session_id,
                MSG_GUILD_CARAVAN_SHOW,
                &GuildCatShopShowResp {
                    result: ERROR_UNKNOWN,
                    ..Default::default()
                },
            );
            return Ok(());
        }
        self.deliver_guild_caravan_rollover_mail(role_id, now_ms)
            .await;
        if let Err(code) = self
            .deliver_guild_caravan_pending(role_id, session_id, now_ms)
            .await
        {
            warn!(
                role = role_id,
                code, "guild caravan pending award delivery failed"
            );
        }
        let info = self
            .guild_caravan
            .member(role_id)
            .cloned()
            .map(|state| self.guild_caravan.info(role_id, &state))
            .or(result.info)
            .expect("successful show has info");
        self.send_game(
            session_id,
            MSG_GUILD_CARAVAN_SHOW,
            &GuildCatShopShowResp {
                result: 0,
                sku_data: info.skus.iter().map(sku_proto).collect(),
                is_award_got: info.is_award_got,
                day_version: info.day_version,
                help_other_count: info.help_other_count,
                cur_round: info.cur_round,
                refresh_times: info.refresh_times,
                req_help_other_count: info.req_helper_other_count,
            },
        );
        Ok(())
    }

    /// Login/reconnect boundary for persisted requester awards. The pending queue and
    /// reward source keys make a repeated login or later Show request idempotent.
    pub(crate) async fn guild_caravan_login_pending(&mut self, session_id: u64) {
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return;
        };
        if let Err(code) = self
            .deliver_guild_caravan_pending(role_id, session_id, crate::now_ms() as i64)
            .await
        {
            warn!(
                role = role_id,
                code, "guild caravan login pending award delivery failed"
            );
        }
    }

    /// 32249 `GuildCatShopItemSubmitReq`.
    pub(crate) async fn guild_caravan_submit(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        self.guild_caravan_submit_at(session_id, body, crate::now_ms() as i64)
            .await
    }

    /// Clock-injected form of [`Self::guild_caravan_submit`] for tests.
    pub(crate) async fn guild_caravan_submit_at(
        &mut self,
        session_id: u64,
        body: &[u8],
        now_ms: i64,
    ) -> Result<(), String> {
        let req =
            GuildCatShopItemSubmitReq::decode(body).map_err(|_| "bad GuildCatShopItemSubmitReq")?;
        let send_error = |state: &LoopState, sku_index: i64, result: i32| {
            state.send_game(
                session_id,
                MSG_GUILD_CARAVAN_SUBMIT,
                &GuildCatShopItemSubmitResp {
                    result,
                    sku_index,
                    ..Default::default()
                },
            );
        };
        let ctx = match self.load_caravan_context(session_id, now_ms).await {
            Ok(Some(ctx)) => ctx,
            Ok(None) => return Ok(()),
            Err(()) => {
                send_error(self, req.sku_index, ERROR_UNKNOWN);
                return Ok(());
            }
        };
        if let Err(result) = ctx.actor().access(&ctx.config) {
            send_error(self, req.sku_index, result);
            return Ok(());
        }
        let guild_id = ctx.valid_guild_id().expect("access validated guild");
        let role_id = ctx.role.row.id;
        let snapshot = self.guild_caravan.clone();
        let store = self.guild_caravan_store();
        if hydrate_caravan_version(&store, &mut self.guild_caravan, guild_id)
            .await
            .is_err()
            || hydrate_caravan_member(&store, &mut self.guild_caravan, role_id)
                .await
                .is_err()
        {
            self.guild_caravan = snapshot;
            send_error(self, req.sku_index, ERROR_UNKNOWN);
            return Ok(());
        }
        let before = self.guild_caravan.member(role_id).cloned();
        let base_role = ctx.role.clone();
        let data = self.world_data.data().clone();
        let now_secs = ctx.now_ms.div_euclid(1_000).max(0) as u64;
        let open_day = ro3_data::GameData::server_day(self.config.server_open_time_secs, now_secs);
        let mut staged: Option<StagedSubmit> = None;
        let mut failure: Option<i32> = None;
        let mut pay = |terms: &SubmitTerms| -> bool {
            let Ok(cost_entry) = i32::try_from(terms.cost_entry) else {
                failure = Some(ERROR_UNKNOWN);
                return false;
            };
            if terms.cost_entry <= 0 || terms.cost_count <= 0 {
                failure = Some(ERROR_UNKNOWN);
                return false;
            }
            let (items, currency) = match crate::pay_exchange_costs(
                &data,
                &base_role.items,
                &base_role.currency,
                &[(cost_entry, terms.cost_count)],
            ) {
                Ok(paid) => paid,
                Err(code) => {
                    failure = Some(code);
                    return false;
                }
            };
            match stage_caravan_submit_reward(
                &data,
                &base_role,
                items,
                currency,
                terms.award_group,
                open_day,
            ) {
                Ok(next) => {
                    staged = Some(next);
                    true
                }
                Err(code) => {
                    failure = Some(code);
                    false
                }
            }
        };
        let result = self.guild_caravan.submit(
            &ctx.config,
            &ctx.actor(),
            req.sku_index,
            req.day_version,
            &mut pay,
        );
        if result.result != 0 {
            self.guild_caravan = snapshot;
            let code = failure.unwrap_or(result.result);
            send_error(self, req.sku_index, code);
            return Ok(());
        }
        let Some(staged) = staged else {
            self.guild_caravan = snapshot;
            send_error(self, req.sku_index, ERROR_UNKNOWN);
            return Ok(());
        };
        let Some(after) = self.guild_caravan.member(role_id).cloned() else {
            self.guild_caravan = snapshot;
            send_error(self, req.sku_index, ERROR_UNKNOWN);
            return Ok(());
        };
        if !after.valid_persisted() {
            self.guild_caravan = snapshot;
            send_error(self, req.sku_index, ERROR_UNKNOWN);
            return Ok(());
        }
        let bytes = match serde_json::to_vec(&after) {
            Ok(bytes) => bytes,
            Err(error) => {
                warn!(role = role_id, %error, "guild caravan member encode failed");
                self.guild_caravan = snapshot;
                send_error(self, req.sku_index, ERROR_UNKNOWN);
                return Ok(());
            }
        };
        let live_valid = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .is_some_and(|role| role.row.id == role_id);
        if !live_valid {
            self.guild_caravan = snapshot;
            send_error(self, req.sku_index, ERROR_UNKNOWN);
            return Ok(());
        }
        let expected = before.as_ref().map(|state| state.revision);
        let guild_credit =
            (!staged.guild_credits.is_empty()).then_some((guild_id, staged.guild_credits));
        if let Err(error) = commit_caravan_reward(
            self.roles.db(),
            role_id,
            expected,
            &bytes,
            after.revision,
            &staged,
            None,
            None,
            None,
            guild_credit,
        )
        .await
        {
            warn!(role = role_id, %error, "guild caravan submit commit failed");
            self.guild_caravan = snapshot;
            send_error(self, req.sku_index, ERROR_UNKNOWN);
            return Ok(());
        }
        if !staged.guild_credits.is_empty() {
            self.publish_caravan_guild_resources(guild_id).await;
        }
        let levelled = if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            let levelled = staged.level > role.row.level;
            role.row.level = staged.level;
            role.row.exp = staged.exp;
            role.row.job_level = staged.job_level;
            role.row.job_exp = staged.job_exp;
            role.items = staged.items;
            role.currency = staged.currency;
            levelled
        } else {
            false
        };
        self.send_items_sync(session_id).await;
        self.send_base_info_sync(session_id);
        self.publish_power(session_id, false).await;
        if levelled {
            self.publish_level_up(session_id);
        }
        self.send_game(
            session_id,
            MSG_GUILD_CARAVAN_SUBMIT,
            &GuildCatShopItemSubmitResp {
                result: 0,
                sku_index: result.sku_index,
                data: result.data.as_ref().map(sku_proto),
                award: Some(staged.notice),
                req_helper_other_count: result.req_helper_other_count,
                submitted_count: result.submitted_count,
                cur_round: result.cur_round,
            },
        );
        Ok(())
    }

    /// 32250 `GuildCatShopItemWantHelpReq`.
    pub(crate) async fn guild_caravan_want_help(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        self.guild_caravan_want_help_at(session_id, body, crate::now_ms() as i64)
            .await
    }

    /// Clock-injected form of [`Self::guild_caravan_want_help`] for tests.
    pub(crate) async fn guild_caravan_want_help_at(
        &mut self,
        session_id: u64,
        body: &[u8],
        now_ms: i64,
    ) -> Result<(), String> {
        let req = GuildCatShopItemWantHelpReq::decode(body)
            .map_err(|_| "bad GuildCatShopItemWantHelpReq")?;
        let send_error = |state: &LoopState, sku_index: i64, result: i32| {
            state.send_game(
                session_id,
                MSG_GUILD_CARAVAN_WANT_HELP,
                &GuildCatShopItemWantHelpResp {
                    result,
                    sku_index,
                    ..Default::default()
                },
            );
        };
        let ctx = match self.load_caravan_context(session_id, now_ms).await {
            Ok(Some(ctx)) => ctx,
            Ok(None) => return Ok(()),
            Err(()) => {
                send_error(self, req.sku_index, ERROR_UNKNOWN);
                return Ok(());
            }
        };
        if let Err(result) = ctx.actor().access(&ctx.config) {
            send_error(self, req.sku_index, result);
            return Ok(());
        }
        let guild_id = ctx.valid_guild_id().expect("access validated guild");
        let role_id = ctx.role.row.id;
        let snapshot = self.guild_caravan.clone();
        let store = self.guild_caravan_store();
        if hydrate_caravan_version(&store, &mut self.guild_caravan, guild_id)
            .await
            .is_err()
            || hydrate_caravan_member(&store, &mut self.guild_caravan, role_id)
                .await
                .is_err()
        {
            self.guild_caravan = snapshot;
            send_error(self, req.sku_index, ERROR_UNKNOWN);
            return Ok(());
        }
        let before = self.guild_caravan.member(role_id).cloned();
        let result = self.guild_caravan.want_help(
            &ctx.config,
            &ctx.actor(),
            req.sku_index,
            req.is_cancle,
            req.day_version,
        );
        if result.result != 0 {
            self.guild_caravan = snapshot;
            send_error(self, req.sku_index, result.result);
            return Ok(());
        }
        let after = self.guild_caravan.member(role_id).cloned();
        if persist_caravan_member(&store, role_id, before.as_ref(), after.as_ref())
            .await
            .is_err()
        {
            self.guild_caravan = snapshot;
            send_error(self, req.sku_index, ERROR_UNKNOWN);
            return Ok(());
        }
        self.send_game(
            session_id,
            MSG_GUILD_CARAVAN_WANT_HELP,
            &GuildCatShopItemWantHelpResp {
                result: 0,
                sku_index: req.sku_index,
                data: result.sku.as_ref().map(sku_proto),
                req_helper_other_count: result.req_helper_other_count,
            },
        );
        Ok(())
    }

    /// 32252 `GuildCatShopItemHelpListReq`.
    pub(crate) async fn guild_caravan_help_list(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        self.guild_caravan_help_list_at(session_id, body, crate::now_ms() as i64)
            .await
    }

    /// Clock-injected form of [`Self::guild_caravan_help_list`] for tests.
    pub(crate) async fn guild_caravan_help_list_at(
        &mut self,
        session_id: u64,
        body: &[u8],
        now_ms: i64,
    ) -> Result<(), String> {
        let _ = GuildCatShopItemHelpListReq::decode(body)
            .map_err(|_| "bad GuildCatShopItemHelpListReq")?;
        let send_error = |state: &LoopState, result: i32| {
            state.send_game(
                session_id,
                MSG_GUILD_CARAVAN_HELP_LIST,
                &GuildCatShopItemHelpListResp {
                    result,
                    ..Default::default()
                },
            );
        };
        let ctx = match self.load_caravan_context(session_id, now_ms).await {
            Ok(Some(ctx)) => ctx,
            Ok(None) => return Ok(()),
            Err(()) => {
                send_error(self, ERROR_UNKNOWN);
                return Ok(());
            }
        };
        if let Err(result) = ctx.actor().access(&ctx.config) {
            send_error(self, result);
            return Ok(());
        }
        let guild_id = ctx.valid_guild_id().expect("access validated guild");
        let role_id = ctx.role.row.id;
        let snapshot = self.guild_caravan.clone();
        let store = self.guild_caravan_store();
        if hydrate_caravan_version(&store, &mut self.guild_caravan, guild_id)
            .await
            .is_err()
        {
            self.guild_caravan = snapshot;
            send_error(self, ERROR_UNKNOWN);
            return Ok(());
        }
        let mut members = ctx
            .guild
            .as_ref()
            .map(|guild| guild.members.keys().copied().collect::<Vec<_>>())
            .unwrap_or_default();
        if !members.contains(&role_id) {
            members.push(role_id);
        }
        members.sort_unstable();
        members.dedup();
        let mut hydrate_failed = false;
        for member_id in members {
            if hydrate_caravan_member(&store, &mut self.guild_caravan, member_id)
                .await
                .is_err()
            {
                hydrate_failed = true;
                break;
            }
        }
        if hydrate_failed {
            self.guild_caravan = snapshot;
            send_error(self, ERROR_UNKNOWN);
            return Ok(());
        }
        let before = self.guild_caravan.member(role_id).cloned();
        let result = self.guild_caravan.help_list(&ctx.config, &ctx.actor());
        if result.result != 0 {
            self.guild_caravan = snapshot;
            send_error(self, result.result);
            return Ok(());
        }
        let after = self.guild_caravan.member(role_id).cloned();
        if persist_caravan_member(&store, role_id, before.as_ref(), after.as_ref())
            .await
            .is_err()
        {
            self.guild_caravan = snapshot;
            send_error(self, ERROR_UNKNOWN);
            return Ok(());
        }
        self.send_game(
            session_id,
            MSG_GUILD_CARAVAN_HELP_LIST,
            &GuildCatShopItemHelpListResp {
                result: 0,
                day_version: result.day_version,
                help_other_count: result.help_other_count,
                skus: result
                    .skus
                    .iter()
                    .map(|entry| GuildCatShopItemHelpSku {
                        player_id: entry.player_id,
                        data: Some(sku_proto(&entry.data)),
                        player_name: entry.player_name.clone(),
                    })
                    .collect(),
            },
        );
        Ok(())
    }

    /// 32288 `GuildCatShopRefreshReq`.
    pub(crate) async fn guild_caravan_refresh(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        self.guild_caravan_refresh_at(session_id, body, crate::now_ms() as i64)
            .await
    }

    /// Clock-injected form of [`Self::guild_caravan_refresh`] for tests.
    pub(crate) async fn guild_caravan_refresh_at(
        &mut self,
        session_id: u64,
        body: &[u8],
        now_ms: i64,
    ) -> Result<(), String> {
        let req = GuildCatShopRefreshReq::decode(body).map_err(|_| "bad GuildCatShopRefreshReq")?;
        let send_error = |state: &LoopState, result: i32| {
            state.send_game(
                session_id,
                MSG_GUILD_CARAVAN_REFRESH,
                &GuildCatShopRefreshResp { result },
            );
        };
        let ctx = match self.load_caravan_context(session_id, now_ms).await {
            Ok(Some(ctx)) => ctx,
            Ok(None) => return Ok(()),
            Err(()) => {
                send_error(self, ERROR_UNKNOWN);
                return Ok(());
            }
        };
        if let Err(result) = ctx.actor().access(&ctx.config) {
            send_error(self, result);
            return Ok(());
        }
        let guild_id = ctx.valid_guild_id().expect("access validated guild");
        let role_id = ctx.role.row.id;
        let snapshot = self.guild_caravan.clone();
        let store = self.guild_caravan_store();
        if hydrate_caravan_version(&store, &mut self.guild_caravan, guild_id)
            .await
            .is_err()
            || hydrate_caravan_member(&store, &mut self.guild_caravan, role_id)
                .await
                .is_err()
        {
            self.guild_caravan = snapshot;
            send_error(self, ERROR_UNKNOWN);
            return Ok(());
        }
        let before = self.guild_caravan.member(role_id).cloned();
        let before_version = self.guild_caravan.guild_version(guild_id);
        let result = self
            .guild_caravan
            .refresh(&ctx.config, &ctx.actor(), req.day_version);
        if result.result != 0 {
            self.guild_caravan = snapshot;
            send_error(self, result.result);
            return Ok(());
        }
        let Some(after) = self.guild_caravan.member(role_id).cloned() else {
            self.guild_caravan = snapshot;
            send_error(self, ERROR_UNKNOWN);
            return Ok(());
        };
        let Some(after_version) = self.guild_caravan.guild_version(guild_id) else {
            self.guild_caravan = snapshot;
            send_error(self, ERROR_UNKNOWN);
            return Ok(());
        };
        let state_changed = before.as_ref() != Some(&after);
        let version_changed = before_version != Some(after_version);
        if state_changed || version_changed {
            if !after.valid_persisted() {
                self.guild_caravan = snapshot;
                send_error(self, ERROR_UNKNOWN);
                return Ok(());
            }
            let bytes = match serde_json::to_vec(&after) {
                Ok(bytes) => bytes,
                Err(error) => {
                    warn!(role = role_id, %error, "guild caravan member encode failed");
                    self.guild_caravan = snapshot;
                    send_error(self, ERROR_UNKNOWN);
                    return Ok(());
                }
            };
            let expected = before.as_ref().map(|state| state.revision);
            if let Err(error) = store
                .save_member_and_version(
                    role_id,
                    expected,
                    bytes,
                    after.revision,
                    guild_id,
                    after_version.day,
                    after_version.revision,
                )
                .await
            {
                warn!(role = role_id, %error, "guild caravan refresh commit failed");
                self.guild_caravan = snapshot;
                send_error(self, ERROR_UNKNOWN);
                return Ok(());
            }
        }
        self.send_game(
            session_id,
            MSG_GUILD_CARAVAN_REFRESH,
            &GuildCatShopRefreshResp { result: 0 },
        );
        Ok(())
    }

    /// 32251 `GuildCatShopItemHelpOtherReq`.
    pub(crate) async fn guild_caravan_help_other(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        self.guild_caravan_help_other_at(session_id, body, crate::now_ms() as i64)
            .await
    }

    /// Clock-injected form of [`Self::guild_caravan_help_other`] for tests.
    pub(crate) async fn guild_caravan_help_other_at(
        &mut self,
        session_id: u64,
        body: &[u8],
        now_ms: i64,
    ) -> Result<(), String> {
        let req = GuildCatShopItemHelpOtherReq::decode(body)
            .map_err(|_| "bad GuildCatShopItemHelpOtherReq")?;
        let sku_index = req.sku_index;
        let target_role_id = req.player_id;
        let send_error = |state: &LoopState, result: i32| {
            state.send_game(
                session_id,
                MSG_GUILD_CARAVAN_HELP_OTHER,
                &GuildCatShopItemHelpOtherResp {
                    sku_index,
                    player_id: target_role_id,
                    result,
                    ..Default::default()
                },
            );
        };
        let ctx = match self.load_caravan_context(session_id, now_ms).await {
            Ok(Some(ctx)) => ctx,
            Ok(None) => return Ok(()),
            Err(()) => {
                send_error(self, ERROR_UNKNOWN);
                return Ok(());
            }
        };
        if let Err(result) = ctx.actor().access(&ctx.config) {
            send_error(self, result);
            return Ok(());
        }
        let guild_id = ctx.valid_guild_id().expect("access validated guild");
        let helper_id = ctx.role.row.id;
        let helper_name = ctx.role.row.name.clone();
        let snapshot = self.guild_caravan.clone();
        let store = self.guild_caravan_store();
        if hydrate_caravan_version(&store, &mut self.guild_caravan, guild_id)
            .await
            .is_err()
            || hydrate_caravan_member(&store, &mut self.guild_caravan, helper_id)
                .await
                .is_err()
            || hydrate_caravan_member(&store, &mut self.guild_caravan, target_role_id)
                .await
                .is_err()
        {
            self.guild_caravan = snapshot;
            send_error(self, ERROR_UNKNOWN);
            return Ok(());
        }
        let before_own = self.guild_caravan.member(helper_id).cloned();
        let before_target = self.guild_caravan.member(target_role_id).cloned();
        let target_progress = if target_role_id == helper_id {
            Some((ctx.role.row.level, ctx.role.row.career))
        } else {
            self.caravan_role_progress(target_role_id).await
        };
        let data = self.world_data.data().clone();
        let base_role = ctx.role.clone();
        let now_secs = now_ms.div_euclid(1_000).max(0) as u64;
        let open_day = ro3_data::GameData::server_day(self.config.server_open_time_secs, now_secs);
        let resolve_failure = std::cell::Cell::new(None::<i32>);
        let mut resolve_grants = |award_group: i64| -> Vec<PendingGrant> {
            let Some((level, career)) = target_progress else {
                resolve_failure.set(Some(ERROR_GUILD_MEMBER_MISSING));
                return Vec::new();
            };
            match resolve_pending_grants(&data, level, career, open_day, award_group) {
                Ok(grants) => grants,
                Err(code) => {
                    resolve_failure.set(Some(code));
                    Vec::new()
                }
            }
        };
        let mut staged: Option<StagedSubmit> = None;
        let mut failure: Option<i32> = None;
        let mut pay = |terms: &HelpOtherTerms| -> bool {
            if let Some(code) = resolve_failure.get() {
                failure = Some(code);
                return false;
            }
            let Ok(cost_entry) = i32::try_from(terms.item_id) else {
                failure = Some(ERROR_UNKNOWN);
                return false;
            };
            if terms.item_id <= 0 || terms.item_num <= 0 {
                failure = Some(ERROR_UNKNOWN);
                return false;
            }
            let (items, currency) = match crate::pay_exchange_costs(
                &data,
                &base_role.items,
                &base_role.currency,
                &[(cost_entry, terms.item_num)],
            ) {
                Ok(paid) => paid,
                Err(code) => {
                    failure = Some(code);
                    return false;
                }
            };
            let grants = match resolve_safe_caravan_plan(
                &data,
                base_role.row.level,
                base_role.row.career,
                open_day,
                terms.helper_award_group,
            ) {
                Ok(grants) => grants,
                Err(code) => {
                    failure = Some(code);
                    return false;
                }
            };
            match stage_caravan_grants(&data, &base_role, items, currency, grants, open_day) {
                Ok(next) => {
                    staged = Some(next);
                    true
                }
                Err(code) => {
                    failure = Some(code);
                    false
                }
            }
        };
        let result = self.guild_caravan.help_other(
            &ctx.config,
            &ctx.actor(),
            target_role_id,
            sku_index,
            req.day_version,
            &mut resolve_grants,
            &mut pay,
        );
        if result.result != 0 {
            self.guild_caravan = snapshot;
            send_error(self, failure.unwrap_or(result.result));
            return Ok(());
        }
        let Some(staged) = staged else {
            self.guild_caravan = snapshot;
            send_error(self, ERROR_UNKNOWN);
            return Ok(());
        };
        let Some(after_own) = self.guild_caravan.member(helper_id).cloned() else {
            self.guild_caravan = snapshot;
            send_error(self, ERROR_UNKNOWN);
            return Ok(());
        };
        let Some(after_target) = self.guild_caravan.member(target_role_id).cloned() else {
            self.guild_caravan = snapshot;
            send_error(self, ERROR_UNKNOWN);
            return Ok(());
        };
        if !after_own.valid_persisted() || !after_target.valid_persisted() {
            self.guild_caravan = snapshot;
            send_error(self, ERROR_UNKNOWN);
            return Ok(());
        }
        let helper_bytes = match serde_json::to_vec(&after_own) {
            Ok(bytes) => bytes,
            Err(error) => {
                warn!(role = helper_id, %error, "guild caravan member encode failed");
                self.guild_caravan = snapshot;
                send_error(self, ERROR_UNKNOWN);
                return Ok(());
            }
        };
        let target_bytes = match serde_json::to_vec(&after_target) {
            Ok(bytes) => bytes,
            Err(error) => {
                warn!(role = target_role_id, %error, "guild caravan target encode failed");
                self.guild_caravan = snapshot;
                send_error(self, ERROR_UNKNOWN);
                return Ok(());
            }
        };
        let live_valid = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .is_some_and(|role| role.row.id == helper_id);
        if !live_valid {
            self.guild_caravan = snapshot;
            send_error(self, ERROR_UNKNOWN);
            return Ok(());
        }
        let target_credits = match after_target
            .pending_awards
            .last()
            .map(|pending| GuildCredits::from_pending(&pending.grants))
            .transpose()
        {
            Ok(credits) => credits.unwrap_or_default(),
            Err(_) => {
                self.guild_caravan = snapshot;
                send_error(self, ERROR_UNKNOWN);
                return Ok(());
            }
        };
        let Some(guild_credits) = staged.guild_credits.checked_add(target_credits) else {
            self.guild_caravan = snapshot;
            send_error(self, ERROR_UNKNOWN);
            return Ok(());
        };
        let guild_credit = (!guild_credits.is_empty()).then_some((guild_id, guild_credits));
        if let Err(error) = commit_caravan_reward(
            self.roles.db(),
            helper_id,
            before_own.as_ref().map(|state| state.revision),
            &helper_bytes,
            after_own.revision,
            &staged,
            None,
            None,
            Some((
                target_role_id,
                before_target.as_ref().map(|state| state.revision),
                target_bytes,
                after_target.revision,
            )),
            guild_credit,
        )
        .await
        {
            warn!(role = helper_id, %error, "guild caravan help commit failed");
            self.guild_caravan = snapshot;
            send_error(self, ERROR_UNKNOWN);
            return Ok(());
        }
        if !guild_credits.is_empty() {
            self.publish_caravan_guild_resources(guild_id).await;
        }
        let levelled = if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            let levelled = staged.level > role.row.level;
            role.row.level = staged.level;
            role.row.exp = staged.exp;
            role.row.job_level = staged.job_level;
            role.row.job_exp = staged.job_exp;
            role.items = staged.items;
            role.currency = staged.currency;
            levelled
        } else {
            false
        };
        self.send_items_sync(session_id).await;
        self.send_base_info_sync(session_id);
        self.publish_power(session_id, false).await;
        if levelled {
            self.publish_level_up(session_id);
        }
        if let Some(target_session) = self.role_owner.get(&target_role_id).copied() {
            let target_online = self
                .sessions
                .get(&target_session)
                .and_then(|session| session.role.as_ref())
                .is_some_and(|role| role.row.id == target_role_id);
            if target_online {
                if let Err(code) = self
                    .deliver_guild_caravan_pending(target_role_id, target_session, now_ms)
                    .await
                {
                    warn!(
                        role = target_role_id,
                        code, "guild caravan pending award delivery failed"
                    );
                }
                if let Some(target_state) = self.guild_caravan.member(target_role_id).cloned() {
                    let info = self.guild_caravan.info(target_role_id, &target_state);
                    self.send_game(
                        target_session,
                        MSG_GUILD_CARAVAN_SHOW,
                        &GuildCatShopShowResp {
                            result: 0,
                            sku_data: info.skus.iter().map(sku_proto).collect(),
                            is_award_got: info.is_award_got,
                            day_version: info.day_version,
                            help_other_count: info.help_other_count,
                            cur_round: info.cur_round,
                            refresh_times: info.refresh_times,
                            req_help_other_count: info.req_helper_other_count,
                        },
                    );
                    self.send_game(
                        target_session,
                        MSG_GUILD_CARAVAN_HELP_NOTIFY,
                        &GuildCatShopHelpNotify {
                            helper_name: helper_name.clone(),
                        },
                    );
                }
            }
        }
        self.send_game(
            session_id,
            MSG_GUILD_CARAVAN_HELP_OTHER,
            &GuildCatShopItemHelpOtherResp {
                sku_index: result.sku_index,
                player_id: result.player_id,
                result: 0,
                item_id: result.item_id,
                item_num: result.item_num,
            },
        );
        Ok(())
    }

    /// Upstream pre-departure `RefreshDepartureTasksAsync`: re-read passive targets and
    /// settle supported Finished states. Auto-delivery is left to the normal task path.
    async fn refresh_guild_caravan_tasks(
        &mut self,
        session_id: u64,
        role_id: i64,
    ) -> Result<Vec<TaskInfo>, i32> {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .filter(|role| role.row.id == role_id)
            .cloned()
        else {
            return Ok(Vec::new());
        };
        let Some((mut book, expected)) = role.task_book.clone() else {
            return Ok(Vec::new());
        };
        let mut changed = crate::tasks::evaluate_passive_tasks(
            self.world_data.data(),
            &self.task_index.defs,
            &mut book,
            &role.row,
            &role.skills,
            &role.items,
        );
        for info in book
            .infos
            .values_mut()
            .filter(|info| info.status == TASK_RUNNING)
        {
            let Some(def) = self.task_index.defs.get(&info.task_id) else {
                continue;
            };
            if !def.targets.is_empty()
                && def
                    .targets
                    .iter()
                    .all(|target| caravan_supported_target(target))
                && def.targets.iter().enumerate().all(|(index, target)| {
                    info.complete_num.get(index).copied().unwrap_or(0)
                        >= caravan_required(target).unwrap_or(1)
                })
            {
                info.status = TASK_FINISH;
                changed.push(info.clone());
            }
        }
        if changed.is_empty() {
            return Ok(changed);
        }
        let bytes = book.encode_to_vec();
        let write_bytes = bytes.clone();
        if let Err(error) = self
            .roles
            .db()
            .write(move |conn| {
                let changed = conn.execute(
                    "UPDATE role SET task_book=?2 WHERE id=?1 AND task_book IS ?3",
                    params![role_id, write_bytes, expected],
                )?;
                if changed != 1 {
                    return Err(DbError::Commit("task-book revision conflict".into()));
                }
                Ok(())
            })
            .await
        {
            warn!(role = role_id, %error, "guild caravan task refresh commit failed");
            return Err(ERROR_UNKNOWN);
        }
        if let Some(live) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            live.task_book = Some((book, Some(bytes)));
        }
        self.send_task_increment(session_id, changed.clone(), Vec::new());
        Ok(changed)
    }

    /// 32255 `GuildCatShopDepartReq`.
    pub(crate) async fn guild_caravan_depart(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        self.guild_caravan_depart_at(session_id, body, crate::now_ms() as i64)
            .await
    }

    /// Clock-injected form of [`Self::guild_caravan_depart`] for tests.
    pub(crate) async fn guild_caravan_depart_at(
        &mut self,
        session_id: u64,
        body: &[u8],
        now_ms: i64,
    ) -> Result<(), String> {
        let _ = GuildCatShopDepartReq::decode(body).map_err(|_| "bad GuildCatShopDepartReq")?;
        let send_error = |state: &LoopState, result: i32| {
            state.send_game(
                session_id,
                MSG_GUILD_CARAVAN_DEPART,
                &GuildCatShopDepartResp {
                    result,
                    ..Default::default()
                },
            );
        };
        let ctx = match self.load_caravan_context(session_id, now_ms).await {
            Ok(Some(ctx)) => ctx,
            Ok(None) => return Ok(()),
            Err(()) => {
                send_error(self, ERROR_UNKNOWN);
                return Ok(());
            }
        };
        if let Err(result) = ctx.actor().access(&ctx.config) {
            send_error(self, result);
            return Ok(());
        }
        let guild_id = ctx.valid_guild_id().expect("access validated guild");
        let role_id = ctx.role.row.id;
        let snapshot = self.guild_caravan.clone();
        let store = self.guild_caravan_store();
        if hydrate_caravan_version(&store, &mut self.guild_caravan, guild_id)
            .await
            .is_err()
            || hydrate_caravan_member(&store, &mut self.guild_caravan, role_id)
                .await
                .is_err()
        {
            self.guild_caravan = snapshot;
            send_error(self, ERROR_UNKNOWN);
            return Ok(());
        }
        if let Err(result) = self.refresh_guild_caravan_tasks(session_id, role_id).await {
            self.guild_caravan = snapshot;
            send_error(self, result);
            return Ok(());
        }
        let before = self.guild_caravan.member(role_id).cloned();
        let base_role = ctx.role.clone();
        let data = self.world_data.data().clone();
        let now_secs = now_ms.div_euclid(1_000).max(0) as u64;
        let open_day = ro3_data::GameData::server_day(self.config.server_open_time_secs, now_secs);
        let mut staged: Option<StagedSubmit> = None;
        let mut task_update: Option<(Option<Vec<u8>>, Vec<u8>)> = None;
        let mut task_book_next: Option<DbTaskInfo> = None;
        let mut changed_tasks = Vec::new();
        let mut failure: Option<i32> = None;
        let mut pay = |terms: &DepartTerms| -> bool {
            let grants = match resolve_safe_caravan_plan(
                &data,
                base_role.row.level,
                base_role.row.career,
                open_day,
                terms.award_group,
            ) {
                Ok(grants) => grants,
                Err(code) => {
                    failure = Some(code);
                    return false;
                }
            };
            match stage_caravan_grants(
                &data,
                &base_role,
                base_role.items.clone(),
                base_role.currency.clone(),
                grants,
                open_day,
            ) {
                Ok(next) => {
                    staged = Some(next);
                    if let Some((mut book, expected)) = base_role.task_book.clone() {
                        changed_tasks =
                            stage_caravan_departure_tasks(&mut book, &self.task_index.defs);
                        if !changed_tasks.is_empty() {
                            task_update = Some((expected, book.encode_to_vec()));
                            task_book_next = Some(book);
                        }
                    }
                    true
                }
                Err(code) => {
                    failure = Some(code);
                    false
                }
            }
        };
        let result = self
            .guild_caravan
            .depart(&ctx.config, &ctx.actor(), &mut pay);
        if result.result != 0 {
            self.guild_caravan = snapshot;
            send_error(self, failure.unwrap_or(result.result));
            return Ok(());
        }
        let Some(staged) = staged else {
            self.guild_caravan = snapshot;
            send_error(self, ERROR_UNKNOWN);
            return Ok(());
        };
        let Some(after) = self.guild_caravan.member(role_id).cloned() else {
            self.guild_caravan = snapshot;
            send_error(self, ERROR_UNKNOWN);
            return Ok(());
        };
        let Some(after_version) = self.guild_caravan.guild_version(guild_id) else {
            self.guild_caravan = snapshot;
            send_error(self, ERROR_UNKNOWN);
            return Ok(());
        };
        if !after.valid_persisted() {
            self.guild_caravan = snapshot;
            send_error(self, ERROR_UNKNOWN);
            return Ok(());
        }
        let bytes = match serde_json::to_vec(&after) {
            Ok(bytes) => bytes,
            Err(error) => {
                warn!(role = role_id, %error, "guild caravan member encode failed");
                self.guild_caravan = snapshot;
                send_error(self, ERROR_UNKNOWN);
                return Ok(());
            }
        };
        let live_valid = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .is_some_and(|role| role.row.id == role_id);
        if !live_valid {
            self.guild_caravan = snapshot;
            send_error(self, ERROR_UNKNOWN);
            return Ok(());
        }
        let expected = before.as_ref().map(|state| state.revision);
        let guild_credit =
            (!staged.guild_credits.is_empty()).then_some((guild_id, staged.guild_credits));
        let task_raw = task_update.as_ref().map(|(_, bytes)| bytes.clone());
        if let Err(error) = commit_caravan_reward(
            self.roles.db(),
            role_id,
            expected,
            &bytes,
            after.revision,
            &staged,
            task_update,
            Some((guild_id, after_version.day, after_version.revision)),
            None,
            guild_credit,
        )
        .await
        {
            warn!(role = role_id, %error, "guild caravan depart commit failed");
            self.guild_caravan = snapshot;
            send_error(self, ERROR_UNKNOWN);
            return Ok(());
        }
        if !staged.guild_credits.is_empty() {
            self.publish_caravan_guild_resources(guild_id).await;
        }
        if let Some(book) = task_book_next {
            if let Some(role) = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())
            {
                role.task_book = Some((book, task_raw));
            }
        }
        if !changed_tasks.is_empty() {
            self.send_task_increment(session_id, changed_tasks, Vec::new());
        }
        let levelled = if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            let levelled = staged.level > role.row.level;
            role.row.level = staged.level;
            role.row.exp = staged.exp;
            role.row.job_level = staged.job_level;
            role.row.job_exp = staged.job_exp;
            role.items = staged.items;
            role.currency = staged.currency;
            levelled
        } else {
            false
        };
        self.send_items_sync(session_id).await;
        self.send_base_info_sync(session_id);
        self.publish_power(session_id, false).await;
        if levelled {
            self.publish_level_up(session_id);
        }
        if let Some(info) = result.info {
            self.send_game(
                session_id,
                MSG_GUILD_CARAVAN_SHOW,
                &GuildCatShopShowResp {
                    result: 0,
                    sku_data: info.skus.iter().map(sku_proto).collect(),
                    is_award_got: info.is_award_got,
                    day_version: info.day_version,
                    help_other_count: info.help_other_count,
                    cur_round: info.cur_round,
                    refresh_times: info.refresh_times,
                    req_help_other_count: info.req_helper_other_count,
                },
            );
        }
        self.send_game(
            session_id,
            MSG_GUILD_CARAVAN_DEPART,
            &GuildCatShopDepartResp {
                result: 0,
                award: Some(staged.notice),
                award_id: result.award_id,
            },
        );
        Ok(())
    }

    /// Minute-throttled 05:00 settlement sweep for main-loop tick wiring.
    pub(crate) async fn tick_guild_caravans(&mut self) {
        let now_ms = crate::now_ms() as i64;
        if !self.guild_caravan.sweep_due(now_ms) {
            return;
        }
        self.tick_guild_caravans_at(now_ms).await;
    }

    /// Clock-injected form of [`Self::tick_guild_caravans`] for tests.
    pub(crate) async fn tick_guild_caravans_at(&mut self, now_ms: i64) {
        for role_id in self.guild_caravan.rollover_award_roles() {
            self.deliver_guild_caravan_rollover_mail(role_id, now_ms)
                .await;
        }
        let data = self.world_data.data().clone();
        let config = CaravanConfig::from_data(&data);
        let now_secs = now_ms.div_euclid(1_000).max(0) as u64;
        let today = game_day_number(now_secs as i64, self.config.utc_offset_seconds);
        let store = self.guild_caravan_store();
        let rows = match store.all_members().await {
            Ok(rows) => rows,
            Err(error) => {
                warn!(%error, "guild caravan sweep load failed");
                return;
            }
        };
        for (role_id, row) in rows {
            let old = match decode_caravan_member(&row) {
                Ok(state) => state,
                Err(()) => {
                    warn!(role = role_id, "guild caravan member state is corrupt");
                    continue;
                }
            };
            let snapshot = self.guild_caravan.clone();
            self.guild_caravan.insert_member_state(role_id, old.clone());
            if old.day == today {
                self.deliver_guild_caravan_rollover_mail(role_id, now_ms)
                    .await;
                continue;
            }
            let Some(after) = self
                .guild_caravan
                .rollover_member_for_tick(&config, role_id, today)
            else {
                self.guild_caravan = snapshot;
                continue;
            };
            if !after.valid_persisted() {
                self.guild_caravan = snapshot;
                continue;
            }
            let bytes = match serde_json::to_vec(&after) {
                Ok(bytes) => bytes,
                Err(error) => {
                    warn!(role = role_id, %error, "guild caravan swept member encode failed");
                    self.guild_caravan = snapshot;
                    continue;
                }
            };
            if let Err(error) = store
                .save_member(role_id, Some(old.revision), bytes, after.revision)
                .await
            {
                warn!(role = role_id, %error, "guild caravan swept member save failed");
                self.guild_caravan = snapshot;
                continue;
            }
            self.deliver_guild_caravan_rollover_mail(role_id, now_ms)
                .await;
            if let Some(session_id) = self.role_owner.get(&role_id).copied() {
                if let Ok(Some(ctx)) = self.load_caravan_context(session_id, now_ms).await {
                    if ctx.actor().access(&ctx.config).is_ok() {
                        let _ = self
                            .guild_caravan_show_at(
                                session_id,
                                &GuildCatShopShowReq {}.encode_to_vec(),
                                now_ms,
                            )
                            .await;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::path::PathBuf;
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

    use crate::{
        power_unit, reconnect, Checkpoint, DeferredGame, PowerSnapshot, Session, Stage,
        WorldConfig, WorldMetrics,
    };

    /// 2026-10-09 05:00:00 UTC; game day 739897 (turns at 05:00 local).
    const RESET_UTC: i64 = 1_791_522_000;
    /// 2026-10-08 DayNumber.
    const DAY_BEFORE: i64 = 739_896;
    const DAY_AT_RESET: i64 = 739_897;

    struct TestRoot(PathBuf);

    impl Drop for TestRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn temp_root(prefix: &str) -> PathBuf {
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

    fn tables() -> Value {
        json!({
            "DailyActivityConfig": {
                "101": {"_iID": 101, "_iiLv": 30}
            },
            "GuildSettingConfig": {
                "GuildTransportHelpDayNum": {"_kValue": 3},
                "GuildTransportRefreshNum": {"_kValue": 5},
                "GuildTransportRequestCD": {"_kValue": 0},
                "GuildTransportRequestDayNum": {"_kValue": 3},
                "GuildTransportRequestItemTypeNum": {"_kValue": 5},
                "GuildTransportRoundNum": {"_kValue": 5},
                "GuildTransportRoundSAB": {"_kValue": [[0, 2, 6], [0, 5, 3], [1, 5, 2], [2, 6, 0], [2, 6, 0]]}
            },
            "GuildTransportConfig": {
                "101": {"_iID": 101, "_iItem": 501, "_iNum": 2, "_iType": 1, "_iAward": 111,
                        "_kAward": [111, 112, 113, 114, 115], "_iDayMin": 0, "_iBasicWeight": 1,
                        "_kServerLv": [1, 100], "_kMultiverseArray": [0, 101]},
                "201": {"_iID": 201, "_iItem": 502, "_iNum": 2, "_iType": 2, "_iAward": 121,
                        "_kAward": [121, 122, 123, 124, 125], "_iDayMin": 0, "_iBasicWeight": 1,
                        "_kServerLv": [1, 100], "_kMultiverseArray": [0, 101]},
                "202": {"_iID": 202, "_iItem": 502, "_iNum": 2, "_iType": 2, "_iAward": 126,
                        "_kAward": [126, 127, 128, 129, 130], "_iDayMin": 0, "_iBasicWeight": 2,
                        "_kServerLv": [1, 100], "_kMultiverseArray": [0, 101]},
                "301": {"_iID": 301, "_iItem": 503, "_iNum": 2, "_iType": 3, "_iAward": 131,
                        "_kAward": [131, 132, 133, 134, 135], "_iDayMin": 0, "_iBasicWeight": 1,
                        "_kServerLv": [1, 100], "_kMultiverseArray": [0, 101]},
                "302": {"_iID": 302, "_iItem": 503, "_iNum": 2, "_iType": 3, "_iAward": 136,
                        "_kAward": [136, 137, 138, 139, 140], "_iDayMin": 0, "_iBasicWeight": 1,
                        "_kServerLv": [1, 100], "_kMultiverseArray": [0, 101]},
                "303": {"_iID": 303, "_iItem": 503, "_iNum": 2, "_iType": 3, "_iAward": 141,
                        "_kAward": [141, 142, 143, 144, 145], "_iDayMin": 0, "_iBasicWeight": 1,
                        "_kServerLv": [1, 100], "_kMultiverseArray": [0, 101]}
            },
            "GuildTransportTaskConfig": {
                "2651": {"_iID": 2651, "_iNum": 5, "_kAward": [2651, 2652, 2653, 2654, 2655]},
                "2681": {"_iID": 2681, "_iNum": 8, "_kAward": [2681, 2682, 2683, 2684, 2685]}
            },
            "ItemConfig": {
                "501": {"_iID": 501, "_iType": 2},
                "502": {"_iID": 502, "_iType": 2},
                "503": {"_iID": 503, "_iType": 2}
            }
        })
    }

    fn load_tables(tables: Value) -> (TestRoot, GameData) {
        let root = temp_root("ro3-caravan");
        let config_dir = root.join("data/config");
        std::fs::create_dir_all(&config_dir).unwrap();
        for (name, value) in tables.as_object().expect("tables object") {
            std::fs::write(
                config_dir.join(format!("{name}.json")),
                serde_json::to_vec(value).unwrap(),
            )
            .unwrap();
        }
        let data = GameData::load(root.join("data"));
        (TestRoot(root), data)
    }

    fn config_from(tables: Value) -> (TestRoot, CaravanConfig) {
        let (root, data) = load_tables(tables);
        let config = CaravanConfig::from_data(&data);
        (root, config)
    }

    fn guild_members() -> BTreeMap<i64, String> {
        BTreeMap::from([
            (1, "Alice".to_string()),
            (2, "Bob".to_string()),
            (3, "Carol".to_string()),
            (4, "Dave".to_string()),
        ])
    }

    fn actor<'a>(
        members: &'a BTreeMap<i64, String>,
        role_id: i64,
        now_ms: i64,
    ) -> CaravanActor<'a> {
        CaravanActor {
            role_id,
            role_name: match role_id {
                1 => "Alice",
                2 => "Bob",
                _ => "Carol",
            },
            has_progress: true,
            level: 30,
            function_open: true,
            guild: Some(CaravanGuildView {
                session_guild_id: 10,
                store_guild_id: 10,
                status: GUILD_STATUS_NORMAL,
                members,
            }),
            now_ms,
            utc_offset_seconds: 0,
            season_start_secs: RESET_UTC - 4 * 86_400,
            play_book: 101,
        }
    }

    fn seeded_state(
        config: &CaravanConfig,
        role_id: i64,
        guild_id: i64,
        day: i64,
        round: i64,
    ) -> CaravanMemberState {
        let skus = generate_skus(config, role_id, day, round, 0, 0, 101);
        CaravanMemberState {
            day,
            guild_id,
            cur_round: round,
            skus,
            ..Default::default()
        }
    }

    #[test]
    fn unknown_or_missing_config_fails_closed() {
        let mut base = tables();
        // Missing DailyActivityConfig row closes eligibility (FeatureUnavailable).
        base.as_object_mut().unwrap().remove("DailyActivityConfig");
        let (root, config) = config_from(base);
        let members = guild_members();
        let actor = actor(&members, 1, RESET_UTC * 1_000);
        let mut runtime = CaravanRuntime::default();
        assert_eq!(config.level_requirement, None);
        assert_eq!(
            runtime.show(&config, &actor).result,
            ERROR_FEATURE_UNAVAILABLE
        );
        drop(root);

        // Missing RoundSAB yields no invented slots, but the empty order still saves.
        let mut no_mix = tables();
        no_mix
            .as_object_mut()
            .unwrap()
            .get_mut("GuildSettingConfig")
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove("GuildTransportRoundSAB");
        let (_root, no_mix_config) = config_from(no_mix);
        let mut runtime = CaravanRuntime::default();
        let show = runtime.show(&no_mix_config, &actor);
        assert_eq!(show.result, 0);
        assert!(show.info.unwrap().skus.is_empty());
        assert_eq!(runtime.member(1).unwrap().revision, 1);

        // Unknown CfgId on Submit fails closed and never invokes payment.
        let mut unknown_row_tables = tables();
        let (_unknown_root, config) = config_from(unknown_row_tables.clone());
        let mut runtime = CaravanRuntime::default();
        let day = actor.today();
        runtime.insert_member_state(
            1,
            CaravanMemberState {
                day,
                guild_id: 10,
                skus: vec![CaravanSku {
                    index: 1,
                    cfg_id: 999,
                    ..Default::default()
                }],
                ..Default::default()
            },
        );
        let mut paid = false;
        let result = runtime.submit(&config, &actor, 1, runtime.version(10, day), &mut |_| {
            paid = true;
            true
        });
        assert_eq!(result.result, ERROR_UNKNOWN);
        assert!(!paid);
        assert_eq!(runtime.member(1).unwrap().skus[0].status, 0);

        // Missing task config on Depart fails closed (Unknown).
        unknown_row_tables
            .as_object_mut()
            .unwrap()
            .remove("GuildTransportTaskConfig");
        let (_no_tasks_root, no_tasks) = config_from(unknown_row_tables);
        let mut runtime = CaravanRuntime::default();
        let mut state = seeded_state(&no_tasks, 1, 10, day, 0);
        for sku in state.skus.iter_mut().take(5) {
            sku.status = CARAVAN_STATUS_DONE;
        }
        runtime.insert_member_state(1, state);
        let mut departed_paid = false;
        let result = runtime.depart(&no_tasks, &actor, &mut |_| {
            departed_paid = true;
            true
        });
        assert_eq!(result.result, ERROR_UNKNOWN);
        assert!(!departed_paid);
        assert_eq!(runtime.member(1).unwrap().cur_round, 0);

        // A transport row without an ItemConfig row is excluded from the slot pool.
        let mut missing_item = tables();
        missing_item
            .as_object_mut()
            .unwrap()
            .get_mut("GuildTransportConfig")
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert(
                "204".into(),
                json!({"_iID": 204, "_iItem": 999, "_iNum": 2, "_iType": 2, "_iAward": 200,
                       "_kAward": [200], "_iDayMin": 0, "_iBasicWeight": 1000000,
                       "_kServerLv": [1, 100], "_kMultiverseArray": [0]}),
            );
        let (_missing_item_root, config) = config_from(missing_item);
        let skus = generate_skus(&config, 1, DAY_AT_RESET, 0, 0, 0, 101);
        assert_eq!(skus.len(), 8);
        assert!(skus.iter().all(|sku| sku.cfg_id != 204));
        assert!(
            skus.iter()
                .filter(|sku| config.transport[&sku.cfg_id].kind == 2)
                .count()
                == 2
        );
        assert!(
            skus.iter()
                .filter(|sku| config.transport[&sku.cfg_id].kind == 3)
                .count()
                == 6
        );
    }

    #[test]
    fn game_day_and_version_boundaries_follow_local_five_am() {
        assert_eq!(game_day_number(RESET_UTC - 1, 0), DAY_BEFORE);
        assert_eq!(game_day_number(RESET_UTC, 0), DAY_AT_RESET);
        assert_eq!(day_version(DAY_BEFORE, 0), 739_896_000_000);
        assert_eq!(day_version(DAY_AT_RESET, 7), 739_897_000_007);

        // UTC+8: local 05:00 is the previous UTC day's 21:00.
        let offset = 8 * 3_600;
        let local_five_utc = RESET_UTC - offset;
        assert_eq!(game_day_number(local_five_utc - 1, offset), DAY_BEFORE);
        assert_eq!(game_day_number(local_five_utc, offset), DAY_AT_RESET);

        let (root, config) = config_from(tables());
        let members = guild_members();
        let mut runtime = CaravanRuntime::default();
        let mut old = seeded_state(&config, 1, 10, DAY_BEFORE, 2);
        old.revision = 3;
        old.refresh_times = 4;
        old.help_other_count = 2;
        old.req_help_other_count = 2;
        old.last_refresh_time = 123;
        old.pending_awards.push(PendingAward {
            source_key: "pending".into(),
            guild_id: 10,
            guild_booked: false,
            grants: vec![PendingGrant {
                entry: 102,
                count: 5,
                bind_type: 0,
                expire_time_stamp: 77,
            }],
        });
        for sku in old.skus.iter_mut().take(5) {
            sku.status = CARAVAN_STATUS_DONE;
        }
        runtime.insert_member_state(1, old);
        runtime.bump_version(10, DAY_BEFORE);

        // One millisecond before 05:00 still belongs to the old day: no rollover.
        let before = actor(&members, 1, (RESET_UTC - 1) * 1_000);
        let show = runtime.show(&config, &before);
        assert_eq!(show.result, 0);
        assert_eq!(runtime.rollover_awards().len(), 0);
        assert_eq!(runtime.member(1).unwrap().day, DAY_BEFORE);
        assert_eq!(runtime.member(1).unwrap().cur_round, 2);

        // At 05:00 the order rolls over, records the unclaimed threshold 5 at old round 2
        // (group 2653), and generates a fresh round 0 order.
        let at = actor(&members, 1, RESET_UTC * 1_000);
        let show = runtime.show(&config, &at);
        assert_eq!(show.result, 0);
        let events = runtime.drain_rollover_awards();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].role_id, 1);
        assert_eq!(events[0].guild_id, 10);
        assert_eq!(events[0].old_day, DAY_BEFORE);
        assert_eq!(events[0].old_round, 2);
        assert_eq!(events[0].award_group, 2653);
        let state = runtime.member(1).unwrap();
        assert_eq!(state.day, DAY_AT_RESET);
        assert_eq!(state.cur_round, 0);
        assert_eq!(state.refresh_times, 0);
        assert_eq!(state.help_other_count, 0);
        assert_eq!(state.req_help_other_count, 0);
        assert_eq!(state.last_refresh_time, 0);
        assert!(!state.is_award_got);
        assert_eq!(state.pending_awards.len(), 1);
        assert_eq!(state.skus.len(), 8);
        // Rollover save + generated-order save.
        assert_eq!(state.revision, 5);
        assert_eq!(
            runtime.version(10, DAY_AT_RESET),
            day_version(DAY_AT_RESET, 0)
        );

        // A claimed/exhausted order or one below the loaded threshold has no rollover mail.
        let night = (RESET_UTC + 20 * 3_600) * 1_000;
        let mut claimed = seeded_state(&config, 1, 10, DAY_AT_RESET, 0);
        claimed.is_award_got = true;
        for sku in claimed.skus.iter_mut().take(5) {
            sku.status = CARAVAN_STATUS_DONE;
        }
        runtime.insert_member_state(1, claimed);
        let next_day_actor = actor(&members, 1, night + 86_400_000);
        assert_eq!(runtime.show(&config, &next_day_actor).result, 0);
        assert!(runtime.drain_rollover_awards().is_empty());

        let mut short = seeded_state(&config, 2, 10, DAY_AT_RESET, 0);
        for sku in short.skus.iter_mut().take(4) {
            sku.status = CARAVAN_STATUS_DONE;
        }
        runtime.insert_member_state(2, short);
        let bob_next = actor(&members, 2, night + 86_400_000);
        assert_eq!(runtime.show(&config, &bob_next).result, 0);
        assert!(runtime.drain_rollover_awards().is_empty());
        drop(root);
    }

    #[test]
    fn guild_switch_keeps_done_slots_and_expires_help_requests() {
        let (_root, config) = config_from(tables());
        let members = guild_members();
        let now = (RESET_UTC + 10 * 3_600) * 1_000;
        let day = game_day_number(now / 1_000, 0);
        let mut runtime = CaravanRuntime::default();
        let mut state = seeded_state(&config, 1, 10, day, 0);
        state.skus[0].status = CARAVAN_STATUS_DONE;
        state.skus[1].status = CARAVAN_STATUS_HELP;
        state.skus[1].helper_name = "Bob".into();
        state.skus[1].helper_id = 2;
        state.skus[1].req_help_time = now - 1_000;
        state.refresh_times = 2;
        state.req_help_other_count = 1;
        let original_done_cfg = state.skus[0].cfg_id;
        runtime.insert_member_state(1, state);

        let new_guild_members = BTreeMap::from([(1, "Alice".to_string())]);
        let mut actor = actor(&members, 1, now);
        actor.guild = Some(CaravanGuildView {
            session_guild_id: 20,
            store_guild_id: 20,
            status: GUILD_STATUS_NORMAL,
            members: &new_guild_members,
        });
        let show = runtime.show(&config, &actor);
        assert_eq!(show.result, 0);
        let state = runtime.member(1).unwrap();
        assert_eq!(state.guild_id, 20);
        assert_eq!(state.skus[0].status, CARAVAN_STATUS_DONE);
        assert_eq!(state.skus[0].cfg_id, original_done_cfg);
        assert_eq!(state.skus[1].status, CARAVAN_STATUS_NONE);
        assert_eq!(state.skus[1].req_help_time, 0);
        assert_eq!(state.refresh_times, 2);
        assert_eq!(state.req_help_other_count, 1);
        // Guild switch save increments the member revision only.
        assert_eq!(state.revision, 1);
        assert_eq!(runtime.version(20, day), day_version(day, 0));
    }

    #[test]
    fn access_and_help_permissions_match_upstream_order() {
        let (_root, config) = config_from(tables());
        let members = guild_members();
        let now = (RESET_UTC + 10 * 3_600) * 1_000;
        let day = game_day_number(now / 1_000, 0);
        let mut runtime = CaravanRuntime::default();

        // No guild / mismatched session / non-normal guild / non-member: NotInGuild first.
        let mut no_guild = actor(&members, 1, now);
        no_guild.guild = None;
        assert_eq!(runtime.show(&config, &no_guild).result, ERROR_NOT_IN_GUILD);

        let mismatched = CaravanGuildView {
            session_guild_id: 11,
            store_guild_id: 10,
            status: GUILD_STATUS_NORMAL,
            members: &members,
        };
        let mut actor_mismatch = actor(&members, 1, now);
        actor_mismatch.guild = Some(mismatched);
        assert_eq!(
            runtime.show(&config, &actor_mismatch).result,
            ERROR_NOT_IN_GUILD
        );

        let pre_create = CaravanGuildView {
            session_guild_id: 10,
            store_guild_id: 10,
            status: 1,
            members: &members,
        };
        let mut actor_pre = actor(&members, 1, now);
        actor_pre.guild = Some(pre_create);
        assert_eq!(runtime.show(&config, &actor_pre).result, ERROR_NOT_IN_GUILD);

        let mut outsider = actor(&members, 1, now);
        outsider.role_id = 99;
        assert_eq!(runtime.show(&config, &outsider).result, ERROR_NOT_IN_GUILD);

        // Valid guild but ineligible: underlevel, closed function, no progress.
        let mut low = actor(&members, 1, now);
        low.level = 29;
        assert_eq!(
            runtime.show(&config, &low).result,
            ERROR_FEATURE_UNAVAILABLE
        );
        let mut closed = actor(&members, 1, now);
        closed.function_open = false;
        assert_eq!(
            runtime.show(&config, &closed).result,
            ERROR_FEATURE_UNAVAILABLE
        );
        let mut no_progress = actor(&members, 1, now);
        no_progress.has_progress = false;
        assert_eq!(
            runtime.show(&config, &no_progress).result,
            ERROR_FEATURE_UNAVAILABLE
        );

        // Valid actor materializes eight slots and reports version.
        let alice = actor(&members, 1, now);
        let first = runtime.show(&config, &alice);
        assert_eq!(first.result, 0);
        let info = first.info.unwrap();
        assert_eq!(info.player_id, 1);
        assert_eq!(info.day_version, day_version(day, 0));
        assert_eq!(info.cur_round, 0);
        assert_eq!(info.skus.len(), 8);
        assert_eq!(
            info.skus
                .iter()
                .filter(|sku| config.transport[&sku.cfg_id].kind == 2)
                .count(),
            2
        );
        assert_eq!(
            info.skus
                .iter()
                .filter(|sku| config.transport[&sku.cfg_id].kind == 3)
                .count(),
            6
        );
        // Repeated Show is idempotent (no re-generation, no revision bump).
        let revision = runtime.member(1).unwrap().revision;
        let second = runtime.show(&config, &alice);
        assert_eq!(second.result, 0);
        assert_eq!(second.info.unwrap().day_version, day_version(day, 0));
        assert_eq!(runtime.member(1).unwrap().revision, revision);
        assert_eq!(runtime.member(1).unwrap().skus, first.state.unwrap().skus);

        // Help permissions: self help wins before target checks.
        let mut bob = seeded_state(&config, 2, 10, day, 0);
        bob.skus[1].status = CARAVAN_STATUS_HELP;
        let target_index = bob.skus[1].index;
        runtime.insert_member_state(2, bob.clone());
        let alice_actor = actor(&members, 1, now);
        let version = runtime.version(10, day);
        let mut resolver = |_group: i64| {
            vec![PendingGrant {
                entry: 102,
                count: 9,
                bind_type: 0,
                expire_time_stamp: 0,
            }]
        };
        let mut pay = |_terms: &HelpOtherTerms| true;

        assert_eq!(
            runtime
                .help_other(
                    &config,
                    &alice_actor,
                    1,
                    target_index,
                    version,
                    &mut resolver,
                    &mut pay
                )
                .result,
            ERROR_CARAVAN_SELF_HELP
        );
        assert_eq!(
            runtime
                .help_other(
                    &config,
                    &alice_actor,
                    99,
                    target_index,
                    version,
                    &mut resolver,
                    &mut pay
                )
                .result,
            ERROR_GUILD_MEMBER_MISSING
        );
        // Member in guild but no persisted order.
        runtime.remove_member(3);
        assert_eq!(
            runtime
                .help_other(
                    &config,
                    &alice_actor,
                    3,
                    target_index,
                    version,
                    &mut resolver,
                    &mut pay
                )
                .result,
            ERROR_GUILD_MEMBER_MISSING
        );
        // Target order in another guild.
        let mut other_guild = bob.clone();
        other_guild.guild_id = 11;
        runtime.insert_member_state(2, other_guild);
        assert_eq!(
            runtime
                .help_other(
                    &config,
                    &alice_actor,
                    2,
                    target_index,
                    version,
                    &mut resolver,
                    &mut pay
                )
                .result,
            ERROR_GUILD_MEMBER_MISSING
        );
        runtime.insert_member_state(2, bob.clone());
        // Stale day version, old target day, missing slot, non-help slot.
        assert_eq!(
            runtime
                .help_other(
                    &config,
                    &alice_actor,
                    2,
                    target_index,
                    version + 1,
                    &mut resolver,
                    &mut pay
                )
                .result,
            ERROR_CARAVAN_ORDER_EXPIRED
        );
        let mut old_target = bob.clone();
        old_target.day = day - 1;
        runtime.insert_member_state(2, old_target);
        assert_eq!(
            runtime
                .help_other(
                    &config,
                    &alice_actor,
                    2,
                    target_index,
                    version,
                    &mut resolver,
                    &mut pay
                )
                .result,
            ERROR_CARAVAN_ORDER_EXPIRED
        );
        runtime.insert_member_state(2, bob.clone());
        assert_eq!(
            runtime
                .help_other(
                    &config,
                    &alice_actor,
                    2,
                    999,
                    version,
                    &mut resolver,
                    &mut pay
                )
                .result,
            ERROR_PARAMETER
        );
        let not_helping = runtime
            .member(1)
            .unwrap()
            .skus
            .iter()
            .find(|sku| sku.status == CARAVAN_STATUS_NONE)
            .unwrap()
            .index;
        assert_eq!(
            runtime
                .help_other(
                    &config,
                    &alice_actor,
                    2,
                    not_helping,
                    version,
                    &mut resolver,
                    &mut pay
                )
                .result,
            ERROR_CARAVAN_REQUEST_MISSING
        );

        // Helper daily limit.
        let mut limited = runtime.member(1).unwrap().clone();
        limited.help_other_count = config.settings.help_day_num;
        runtime.insert_member_state(1, limited);
        assert_eq!(
            runtime
                .help_other(
                    &config,
                    &alice_actor,
                    2,
                    target_index,
                    version,
                    &mut resolver,
                    &mut pay
                )
                .result,
            ERROR_CARAVAN_HELP_LIMIT
        );
        let mut reset_own = runtime.member(1).unwrap().clone();
        reset_own.help_other_count = 0;
        runtime.insert_member_state(1, reset_own);
        // Helper ineligible still returns FeatureUnavailable before target checks.
        let mut low_alice = actor(&members, 1, now);
        low_alice.level = 1;
        assert_eq!(
            runtime
                .help_other(
                    &config,
                    &low_alice,
                    2,
                    target_index,
                    version,
                    &mut resolver,
                    &mut pay
                )
                .result,
            ERROR_FEATURE_UNAVAILABLE
        );

        // Successful HelpOther mutates helper count, target slot and pending award bookkeeping.
        let mut paid_calls = 0;
        let mut observed_terms = None;
        let mut success_pay = |terms: &HelpOtherTerms| {
            paid_calls += 1;
            observed_terms = Some(*terms);
            true
        };
        let result = runtime.help_other(
            &config,
            &alice_actor,
            2,
            target_index,
            version,
            &mut resolver,
            &mut success_pay,
        );
        assert_eq!(result.result, 0);
        assert_eq!(result.item_id, 502);
        assert_eq!(result.item_num, 2);
        assert_eq!(paid_calls, 1);
        let terms = observed_terms.unwrap();
        let target_cfg = bob.slot(target_index).unwrap().cfg_id;
        let expected_award = config.transport[&target_cfg].award_i;
        assert_eq!(terms.helper_award_group, expected_award);
        assert_eq!(
            terms.target_award_group,
            config.slot_award(bob.slot(target_index).unwrap(), 0)
        );
        let target = runtime.member(2).unwrap();
        let helped = target.slot(target_index).unwrap();
        assert_eq!(helped.status, CARAVAN_STATUS_DONE);
        assert_eq!(helped.helper_name, "Alice");
        assert_eq!(helped.helper_id, 1);
        assert_eq!(helped.req_help_time, 0);
        let pending = target.pending_awards.last().unwrap();
        assert_eq!(
            pending.source_key,
            format!("guild-caravan:help:10:2:{day}:0:{target_index}")
        );
        assert!(pending.guild_booked);
        assert_eq!(pending.grants[0].count, 9);
        assert_eq!(runtime.member(1).unwrap().help_other_count, 1);
        assert_eq!(runtime.version(10, day), version);

        // Repeat help on the completed request fails before payment.
        let mut repeat_paid = false;
        let repeat = runtime.help_other(
            &config,
            &alice_actor,
            2,
            target_index,
            version,
            &mut resolver,
            &mut |_| {
                repeat_paid = true;
                true
            },
        );
        assert_eq!(repeat.result, ERROR_CARAVAN_REQUEST_MISSING);
        assert!(!repeat_paid);

        // Failed helper payment leaves counts and target untouched.
        let mut target2 = seeded_state(&config, 2, 10, day, 0);
        target2.skus[2].status = CARAVAN_STATUS_HELP;
        let idx2 = target2.skus[2].index;
        runtime.insert_member_state(2, target2.clone());
        let own_before = runtime.member(1).unwrap().clone();
        let failed = runtime.help_other(
            &config,
            &alice_actor,
            2,
            idx2,
            version,
            &mut resolver,
            &mut |_| false,
        );
        assert_eq!(failed.result, ERROR_ITEMS_SHORT);
        assert_eq!(
            runtime.member(1).unwrap().help_other_count,
            own_before.help_other_count
        );
        assert_eq!(
            runtime.member(2).unwrap().slot(idx2).unwrap().status,
            CARAVAN_STATUS_HELP
        );
        assert!(runtime.member(2).unwrap().pending_awards.is_empty());
    }

    #[test]
    fn help_list_filters_guild_day_and_status() {
        let (_root, config) = config_from(tables());
        let members = guild_members();
        let now = (RESET_UTC + 10 * 3_600) * 1_000;
        let day = game_day_number(now / 1_000, 0);
        let mut runtime = CaravanRuntime::default();
        let alice = actor(&members, 1, now);
        runtime.show(&config, &alice);
        let mut bob = seeded_state(&config, 2, 10, day, 0);
        bob.skus[1].status = CARAVAN_STATUS_HELP;
        bob.skus[2].status = CARAVAN_STATUS_HELP;
        runtime.insert_member_state(2, bob);
        let mut carol_old = seeded_state(&config, 3, 10, day - 1, 0);
        carol_old.skus[0].status = CARAVAN_STATUS_HELP;
        runtime.insert_member_state(3, carol_old);
        let mut dave_other = seeded_state(&config, 4, 11, day, 0);
        dave_other.skus[0].status = CARAVAN_STATUS_HELP;
        runtime.insert_member_state(4, dave_other);

        let result = runtime.help_list(&config, &alice);
        assert_eq!(result.result, 0);
        assert_eq!(result.day_version, runtime.version(10, day));
        assert_eq!(result.help_other_count, 0);
        assert_eq!(result.skus.len(), 2);
        assert!(result.skus.iter().all(|entry| entry.player_id == 2));
        assert!(result.skus.iter().all(|entry| entry.player_name == "Bob"));
        assert!(result
            .skus
            .iter()
            .all(|entry| entry.data.status == CARAVAN_STATUS_HELP));
    }

    #[test]
    fn want_help_submit_duplicate_and_limit_rules() {
        let (_root, config) = config_from(tables());
        let members = guild_members();
        let now = (RESET_UTC + 10 * 3_600) * 1_000;
        let day = game_day_number(now / 1_000, 0);
        let alice = actor(&members, 1, now);
        let mut runtime = CaravanRuntime::default();
        let show = runtime.show(&config, &alice);
        let version = show.info.unwrap().day_version;
        let skus = runtime.member(1).unwrap().skus.clone();

        // WantHelp before five loaded cargos is rejected.
        let result = runtime.want_help(&config, &alice, skus[5].index, false, version);
        assert_eq!(result.result, ERROR_CARAVAN_LOAD_SHORT);

        // Submit five slots, duplicate submit fails, stale version fails.
        let mut paid = 0;
        for (index, sku) in skus.iter().take(5).enumerate() {
            let mut pay = |terms: &SubmitTerms| {
                assert_eq!(terms.cost_count, 2);
                assert!(terms.cost_entry > 0);
                assert!(terms.award_group > 0);
                paid += 1;
                true
            };
            let submit = runtime.submit(&config, &alice, sku.index, version, &mut pay);
            assert_eq!(submit.result, 0, "slot {index}");
            assert_eq!(submit.submitted_count, index as i64 + 1);
            assert_eq!(submit.data.unwrap().status, CARAVAN_STATUS_DONE);
        }
        assert_eq!(paid, 5);
        let mut duplicate_paid = false;
        let duplicate = runtime.submit(&config, &alice, skus[0].index, version, &mut |_| {
            duplicate_paid = true;
            true
        });
        assert_eq!(duplicate.result, ERROR_CARAVAN_LOADED);
        assert!(!duplicate_paid);
        let stale = runtime.submit(&config, &alice, skus[5].index, version - 1, &mut |_| true);
        assert_eq!(stale.result, ERROR_CARAVAN_ORDER_EXPIRED);
        let bad_index = runtime.submit(&config, &alice, 999, version, &mut |_| true);
        assert_eq!(bad_index.result, ERROR_PARAMETER);

        // WantHelp request, repeat, cancel (does not refund count), double cancel.
        let ask = runtime.want_help(&config, &alice, skus[5].index, false, version);
        assert_eq!(ask.result, 0);
        assert_eq!(ask.sku.unwrap().status, CARAVAN_STATUS_HELP);
        assert_eq!(ask.req_helper_other_count, 1);
        let again = runtime.want_help(&config, &alice, skus[5].index, false, version);
        assert_eq!(again.result, ERROR_CARAVAN_CANNOT_ASK);
        let cancel = runtime.want_help(&config, &alice, skus[5].index, true, version);
        assert_eq!(cancel.result, 0);
        assert_eq!(cancel.sku.unwrap().status, CARAVAN_STATUS_NONE);
        assert_eq!(cancel.req_helper_other_count, 1);
        let double_cancel = runtime.want_help(&config, &alice, skus[5].index, true, version);
        assert_eq!(double_cancel.result, ERROR_CARAVAN_NOT_ASKING);

        // Second and third requests fill the daily limit; cancellation never refunds.
        assert_eq!(
            runtime
                .want_help(&config, &alice, skus[5].index, false, version)
                .result,
            0
        );
        assert_eq!(
            runtime
                .want_help(&config, &alice, skus[6].index, false, version)
                .result,
            0
        );
        let limit = runtime.want_help(&config, &alice, skus[7].index, false, version);
        assert_eq!(limit.result, ERROR_CARAVAN_HELP_LIMIT);
        // Limit also blocks after cancelling an existing request.
        assert_eq!(
            runtime
                .want_help(&config, &alice, skus[6].index, true, version)
                .result,
            0
        );
        assert_eq!(
            runtime
                .want_help(&config, &alice, skus[7].index, false, version)
                .result,
            ERROR_CARAVAN_HELP_LIMIT
        );

        // Cooldown boundary: timestamp + CD*1000 strictly greater than now rejects.
        let mut cd_config = config.clone();
        cd_config.settings.request_cd_secs = 10;
        let mut cd_state = seeded_state(&cd_config, 1, 10, day, 0);
        for sku in cd_state.skus.iter_mut().take(5) {
            sku.status = CARAVAN_STATUS_DONE;
        }
        cd_state.skus[5].req_help_time = now - 5_000;
        cd_state.req_help_other_count = 0;
        runtime.insert_member_state(1, cd_state);
        let mut cd_actor = actor(&members, 1, now);
        cd_actor.role_name = "Alice";
        // now = req + 5000, CD 10s -> still cooling down.
        assert_eq!(
            runtime
                .want_help(&cd_config, &cd_actor, cd_state_idx(5), false, version)
                .result,
            ERROR_COOLDOWN
        );
        cd_actor.now_ms = now + 5_000;
        assert_eq!(
            runtime
                .want_help(&cd_config, &cd_actor, cd_state_idx(5), false, version)
                .result,
            0
        );
        let _ = day;
    }

    fn cd_state_idx(index: usize) -> i64 {
        index as i64 + 1
    }

    #[test]
    fn refresh_and_depart_round_transitions_and_duplicates() {
        let (_root, config) = config_from(tables());
        let members = guild_members();
        let now = (RESET_UTC + 10 * 3_600) * 1_000;
        let day = game_day_number(now / 1_000, 0);
        let alice = actor(&members, 1, now);
        let mut runtime = CaravanRuntime::default();
        let initial = runtime.show(&config, &alice).info.unwrap();
        let version0 = initial.day_version;
        assert_eq!(version0, day_version(day, 0));

        // Load five slots.
        for index in 0..5 {
            let slot_index = runtime.member(1).unwrap().skus[index].index;
            let result = runtime.submit(&config, &alice, slot_index, version0, &mut |_| true);
            assert_eq!(result.result, 0);
        }
        let loaded_before = runtime.member(1).unwrap().skus.clone();

        // Refresh replaces only status-0 slots, preserves loaded slots, bumps version/time.
        let refreshed = runtime.refresh(&config, &alice, version0);
        assert_eq!(refreshed.result, 0);
        let info = refreshed.info.unwrap();
        assert_eq!(info.refresh_times, 1);
        assert_eq!(info.last_refresh_time, now);
        assert_eq!(info.day_version, day_version(day, 1));
        for (before, after) in loaded_before.iter().take(5).zip(info.skus.iter().take(5)) {
            assert_eq!(before, after);
        }
        for (before, after) in loaded_before.iter().skip(5).zip(info.skus.iter().skip(5)) {
            assert_eq!(before.status, CARAVAN_STATUS_NONE);
            assert_eq!(after.status, CARAVAN_STATUS_NONE);
            assert_eq!(
                config.transport[&before.cfg_id].kind,
                config.transport[&after.cfg_id].kind
            );
            assert_ne!(after.cfg_id, 0);
        }
        // Old version is now expired.
        assert_eq!(
            runtime.refresh(&config, &alice, version0).result,
            ERROR_CARAVAN_REFRESH_EXPIRED
        );

        // Four more refreshes succeed, the sixth hits the limit.
        let mut current_version = info.day_version;
        for expected_times in 2..=5 {
            let result = runtime.refresh(&config, &alice, current_version);
            assert_eq!(result.result, 0, "refresh {expected_times}");
            let info = result.info.unwrap();
            assert_eq!(info.refresh_times, expected_times);
            current_version = info.day_version;
        }
        assert_eq!(
            runtime.refresh(&config, &alice, current_version).result,
            ERROR_CARAVAN_REFRESH_LIMIT
        );

        // Depart with five loaded slots uses threshold 5 at round 0 and starts round 1.
        let mut depart_terms = None;
        let depart = runtime.depart(&config, &alice, &mut |terms| {
            depart_terms = Some(*terms);
            true
        });
        assert_eq!(depart.result, 0);
        assert_eq!(depart.award_id, 2651);
        assert_eq!(depart_terms.unwrap().award_group, 2651);
        assert_eq!(depart_terms.unwrap().cur_round, 0);
        let after = depart.state.unwrap();
        assert_eq!(after.cur_round, 1);
        assert!(!after.is_award_got);
        assert_eq!(after.skus.len(), 8);
        assert_eq!(
            after
                .skus
                .iter()
                .filter(|s| config.transport[&s.cfg_id].kind == 2)
                .count(),
            5
        );
        assert_eq!(
            after
                .skus
                .iter()
                .filter(|s| config.transport[&s.cfg_id].kind == 3)
                .count(),
            3
        );
        assert_eq!(runtime.version(10, day), day_version(day, 6));
        // Depart again with zero loaded slots is short.
        assert_eq!(
            runtime.depart(&config, &alice, &mut |_| true).result,
            ERROR_CARAVAN_LOAD_SHORT
        );

        // Round 1 refresh count reset and version current.
        let next_version = runtime.version(10, day);
        let loaded = runtime.member(1).unwrap().skus.clone();
        for sku in loaded {
            let result = runtime.submit(&config, &alice, sku.index, next_version, &mut |_| true);
            assert_eq!(result.result, 0);
        }
        assert!(runtime.member(1).unwrap().all_submitted());
        let eight = runtime.depart(&config, &alice, &mut |_| true);
        assert_eq!(eight.result, 0);
        assert_eq!(eight.award_id, 2682);
        assert!(!runtime.member(1).unwrap().all_submitted());

        // Load all 8 at round 2 and depart to cap 5? Use a fresh state at round 4 to check cap.
        let mut capped = seeded_state(&config, 1, 10, day, 4);
        for sku in capped.skus.iter_mut() {
            sku.status = CARAVAN_STATUS_DONE;
        }
        runtime.insert_member_state(1, capped);
        let final_depart = runtime.depart(&config, &alice, &mut |_| true);
        assert_eq!(final_depart.result, 0);
        assert_eq!(final_depart.award_id, 2685);
        let state = runtime.member(1).unwrap();
        assert_eq!(state.cur_round, 5);
        assert!(state.is_award_got);
        assert!(state.skus.is_empty());
        // At the cap: Check returns CaravanDeparted for Submit/WantHelp; Depart/Refresh refuse.
        let cap_version = runtime.version(10, day);
        assert_eq!(
            runtime
                .submit(&config, &alice, 1, cap_version, &mut |_| true)
                .result,
            ERROR_CARAVAN_DEPARTED
        );
        assert_eq!(
            runtime
                .want_help(&config, &alice, 1, false, cap_version)
                .result,
            ERROR_CARAVAN_DEPARTED
        );
        assert_eq!(
            runtime.depart(&config, &alice, &mut |_| true).result,
            ERROR_CARAVAN_DEPARTED
        );
        assert_eq!(
            runtime.refresh(&config, &alice, cap_version).result,
            ERROR_CARAVAN_DEPARTED
        );

        // Refresh unavailable when every slot is non-zero (none are status 0).
        let mut full = seeded_state(&config, 1, 10, day, 0);
        for sku in full.skus.iter_mut() {
            sku.status = CARAVAN_STATUS_DONE;
        }
        runtime.insert_member_state(1, full);
        let full_version = runtime.version(10, day);
        assert_eq!(
            runtime.refresh(&config, &alice, full_version).result,
            ERROR_CARAVAN_REFRESH_UNAVAILABLE
        );
        // Failed depart payment does not advance round or bump version.
        let mut gap = seeded_state(&config, 1, 10, day, 0);
        for sku in gap.skus.iter_mut().take(5) {
            sku.status = CARAVAN_STATUS_DONE;
        }
        runtime.insert_member_state(1, gap);
        let gap_version = runtime.version(10, day);
        let failed = runtime.depart(&config, &alice, &mut |_| false);
        assert_eq!(failed.result, ERROR_UNKNOWN);
        assert_eq!(runtime.member(1).unwrap().cur_round, 0);
        assert_eq!(runtime.version(10, day), gap_version);
    }

    #[test]
    fn persisted_state_uses_upstream_pascal_case_and_defaults() {
        let state = CaravanMemberState {
            revision: 2,
            guild_id: 10,
            day: DAY_AT_RESET,
            cur_round: 1,
            refresh_times: 3,
            help_other_count: 4,
            req_help_other_count: 5,
            is_award_got: false,
            last_refresh_time: 99,
            skus: vec![CaravanSku {
                index: 1,
                cfg_id: 201,
                status: CARAVAN_STATUS_HELP,
                helper_name: "Bob".into(),
                helper_id: 2,
                req_help_time: 88,
            }],
            pending_awards: vec![PendingAward {
                source_key: "src".into(),
                guild_id: 10,
                guild_booked: true,
                grants: vec![PendingGrant {
                    entry: 102,
                    count: 7,
                    bind_type: 1,
                    expire_time_stamp: 66,
                }],
            }],
            rollover_awards: Vec::new(),
        };
        let value = serde_json::to_value(&state).unwrap();
        assert_eq!(value["Revision"], 2);
        assert_eq!(value["GuildId"], 10);
        assert_eq!(value["CurRound"], 1);
        assert_eq!(value["IsAwardGot"], false);
        assert_eq!(value["Skus"][0]["CfgId"], 201);
        assert_eq!(value["Skus"][0]["ReqHelpTime"], 88);
        assert_eq!(value["PendingAwards"][0]["GuildBooked"], true);
        assert_eq!(
            value["PendingAwards"][0]["Grants"][0]["ExpireTimeStamp"],
            66
        );
        let decoded: CaravanMemberState = serde_json::from_value(value).unwrap();
        assert_eq!(decoded, state);
    }

    #[test]
    fn settings_defaults_and_compat_random_are_stable() {
        let mut minimal = tables();
        minimal
            .as_object_mut()
            .unwrap()
            .insert("GuildSettingConfig".into(), json!({}));
        let (_root, config) = config_from(minimal);
        assert_eq!(config.settings.help_day_num, 3);
        assert_eq!(config.settings.refresh_num, 5);
        assert_eq!(config.settings.request_cd_secs, 0);
        assert_eq!(config.settings.request_day_num, 3);
        assert_eq!(config.settings.request_item_type_num, 5);
        assert_eq!(config.settings.round_num, 5);
        assert!(config.settings.round_sab.is_empty());

        let mut a = CompatRandom::new(generation_seed(1, DAY_AT_RESET, 0, 0));
        let mut b = CompatRandom::new(generation_seed(1, DAY_AT_RESET, 0, 0));
        for _ in 0..32 {
            assert_eq!(a.next_below(100), b.next_below(100));
        }
        let mut c = CompatRandom::new(generation_seed(2, DAY_AT_RESET, 0, 0));
        assert_ne!(a.next_below(1_000_000), c.next_below(1_000_000));
    }

    const LOOP_NOW: i64 = (RESET_UTC + 10 * 3_600) * 1_000;
    const LOOP_SCENE: i64 = 10111;

    fn loop_tables(function_closed: bool, bound_reward: bool) -> Value {
        let bind = if bound_reward { 1 } else { 0 };
        let mut value = json!({
            "DailyActivityConfig": {"101": {"_iID": 101, "_iiLv": 30}},
            "GuildSettingConfig": {
                "GuildTransportHelpDayNum": {"_kValue": 3},
                "GuildTransportRefreshNum": {"_kValue": 5},
                "GuildTransportRequestCD": {"_kValue": 0},
                "GuildTransportRequestDayNum": {"_kValue": 3},
                "GuildTransportRequestItemTypeNum": {"_kValue": 5},
                "GuildTransportRoundNum": {"_kValue": 5},
                "GuildTransportRoundSAB": {"_kValue": [[0, 2, 6], [0, 5, 3], [1, 5, 2], [2, 6, 0], [2, 6, 0]]}
            },
            "GuildTransportConfig": {
                "101": {"_iID": 101, "_iItem": 501, "_iNum": 2, "_iType": 1, "_iAward": 900,
                        "_kAward": [900, 900, 900, 900, 900], "_iDayMin": 0, "_iBasicWeight": 1,
                        "_kServerLv": [1, 100], "_kMultiverseArray": [0, 101]},
                "201": {"_iID": 201, "_iItem": 502, "_iNum": 2, "_iType": 2, "_iAward": 900,
                        "_kAward": [900, 900, 900, 900, 900], "_iDayMin": 0, "_iBasicWeight": 1,
                        "_kServerLv": [1, 100], "_kMultiverseArray": [0, 101]},
                "202": {"_iID": 202, "_iItem": 502, "_iNum": 2, "_iType": 2, "_iAward": 900,
                        "_kAward": [900, 900, 900, 900, 900], "_iDayMin": 0, "_iBasicWeight": 2,
                        "_kServerLv": [1, 100], "_kMultiverseArray": [0, 101]},
                "301": {"_iID": 301, "_iItem": 503, "_iNum": 2, "_iType": 3, "_iAward": 900,
                        "_kAward": [900, 900, 900, 900, 900], "_iDayMin": 0, "_iBasicWeight": 1,
                        "_kServerLv": [1, 100], "_kMultiverseArray": [0, 101]},
                "302": {"_iID": 302, "_iItem": 503, "_iNum": 2, "_iType": 3, "_iAward": 900,
                        "_kAward": [900, 900, 900, 900, 900], "_iDayMin": 0, "_iBasicWeight": 1,
                        "_kServerLv": [1, 100], "_kMultiverseArray": [0, 101]},
                "303": {"_iID": 303, "_iItem": 503, "_iNum": 2, "_iType": 3, "_iAward": 900,
                        "_kAward": [900, 900, 900, 900, 900], "_iDayMin": 0, "_iBasicWeight": 1,
                        "_kServerLv": [1, 100], "_kMultiverseArray": [0, 101]}
            },
            "GuildTransportTaskConfig": {
                "2651": {"_iID": 2651, "_iNum": 5, "_kAward": [2651, 2652, 2653, 2654, 2655]},
                "2681": {"_iID": 2681, "_iNum": 8, "_kAward": [2681, 2682, 2683, 2684, 2685]}
            },
            "ItemConfig": {
                "501": {"_iID": 501, "_iType": 2, "_iStackLimit": 100},
                "502": {"_iID": 502, "_iType": 2, "_iStackLimit": 100},
                "503": {"_iID": 503, "_iType": 2, "_iStackLimit": 100},
                "601": {"_iID": 601, "_iType": 2, "_iStackLimit": 100},
                "101": {"_iID": 101, "_iType": 1},
                "104": {"_iID": 104, "_iType": 1},
                "105": {"_iID": 105, "_iType": 1},
                "106": {"_iID": 106, "_iType": 1},
                "107": {"_iID": 107, "_iType": 1},
                "7": {"_iID": 7, "_iType": 1}
            },
            "MultiverseGroupConfig": {
                "900": {"_iType": 0, "_iValue_default": 901},
                "2651": {"_iType": 0, "_iValue_default": 901},
                "2652": {"_iType": 0, "_iValue_default": 901},
                "2653": {"_iType": 0, "_iValue_default": 901},
                "2654": {"_iType": 0, "_iValue_default": 901},
                "2655": {"_iType": 0, "_iValue_default": 901},
                "2681": {"_iType": 0, "_iValue_default": 901},
                "2682": {"_iType": 0, "_iValue_default": 901},
                "2683": {"_iType": 0, "_iValue_default": 901},
                "2684": {"_iType": 0, "_iValue_default": 901},
                "2685": {"_iType": 0, "_iValue_default": 901}
            },
            "AwardConfig": {"901": [{"_kEXP": [1, 10], "_kAward": [[601, 3, bind]]}]},
            "TaskConfig": {
                "710001": {"_iTaskID": 710001, "_iTaskType": 9, "_kProgressTarget": [[104011, 1]]},
                "710002": {"_iTaskID": 710002, "_iTaskType": 9, "_kProgressTarget": [[104011, 2]]},
                "710003": {"_iTaskID": 710003, "_iTaskType": 9, "_kProgressTarget": [[101002, 40]]}
            },
            "MailConfig": {
                "1023": {"_iID": 1023, "_iTimerMethod": 0, "_kTimes": 30}
            },
            "BaseLvConfig": {
                "1": {"_iID": 1, "_iBaseExp": 100, "_iStatusPoint": 0},
                "40": {"_iID": 40, "_iBaseExp": 100000, "_iStatusPoint": 0}
            },
            "BaseLvLimitConfig": {
                "10001": {"_iID": 10001, "_iDay": 1, "_iBaseLimit": 99, "_iServerLv": 1},
                "10002": {"_iID": 10002, "_iDay": 2, "_iBaseLimit": 99, "_iServerLv": 1},
                "10003": {"_iID": 10003, "_iDay": 3, "_iBaseLimit": 99, "_iServerLv": 1},
                "10004": {"_iID": 10004, "_iDay": 4, "_iBaseLimit": 99, "_iServerLv": 1},
                "10005": {"_iID": 10005, "_iDay": 5, "_iBaseLimit": 99, "_iServerLv": 1}
            },
            "JobLvConfig": {
                "101": {"_iID": 101, "_iMaxJobLv": 2, "_iJobeExp": 20},
                "102": {"_iID": 102, "_iMaxJobLv": 2, "_iJobeExp": 20}
            },
            "PublicParamConfig": {"BaseToJobConversionPercent": 1000},
            "BackpackConfig": {"1": {"_iID": 1, "_iTabCapacity": 100}}
        });
        if function_closed {
            value.as_object_mut().unwrap().insert(
                "FunctionConfig".into(),
                json!({"1320": {"_iID": 1320, "_kOpenCondition": 999}}),
            );
        }
        value
    }

    async fn loop_state(
        function_closed: bool,
        bound_reward: bool,
    ) -> (
        LoopState,
        TestRoot,
        i64,
        [RoleRow; 3],
        [mpsc::Receiver<ro3_net::Outbound>; 3],
    ) {
        let root = TestRoot(temp_root("ro3-caravan-loop"));
        let config_dir = root.0.join("data/config");
        std::fs::create_dir_all(&config_dir).unwrap();
        for (name, value) in loop_tables(function_closed, bound_reward)
            .as_object()
            .unwrap()
        {
            std::fs::write(
                config_dir.join(format!("{name}.json")),
                serde_json::to_vec(value).unwrap(),
            )
            .unwrap();
        }
        let db = Arc::new(Db::open(DbConfig::new(root.0.join("prontera.db"))).unwrap());
        let roles = Arc::new(RoleStore::new(db, 6));
        let spawn = Spawn {
            scene_entry: LOOP_SCENE,
            x: 1.0,
            y: 2.0,
            z: 3.0,
            face: 0.0,
        };
        let leader = roles
            .create(NewRole {
                account: "caravan-leader",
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
                account: "caravan-member",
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
                account: "caravan-outsider",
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
            server_open_time_secs: (RESET_UTC - 2 * 86_400) as u64,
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
                "Caravaners".into(),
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
        let mut leader = leader;
        leader.level = 40;
        let mut member = member;
        member.level = 40;
        let mut outsider = outsider;
        outsider.level = 40;
        let leader_rx = insert_caravan_session(&mut state, 1, "caravan-leader", leader.clone(), 40);
        let member_rx = insert_caravan_session(&mut state, 2, "caravan-member", member.clone(), 40);
        let outsider_rx =
            insert_caravan_session(&mut state, 3, "caravan-outsider", outsider.clone(), 40);
        (
            state,
            root,
            guild_id,
            [leader, member, outsider],
            [leader_rx, member_rx, outsider_rx],
        )
    }

    fn insert_caravan_session(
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
        row.scene_entry = LOOP_SCENE;
        let role = RoleInWorld {
            row,
            scene: LOOP_SCENE,
            scene_generation: 1,
            instance_id: 0,
            pos: [1.0, 2.0, 3.0],
            face: 0.0,
            scene_loading: false,
            scene_loading_deadline_ms: 0,
            scene_recovery_required: false,
            checkpoint: Checkpoint {
                id: stored.id,
                revision: 0,
                scene: LOOP_SCENE,
                pos: [1.0, 2.0, 3.0],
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
            appearance: Default::default(),
            growth: Default::default(),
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

    fn drain_caravan_frames(rx: &mut mpsc::Receiver<ro3_net::Outbound>) -> Vec<(u32, Vec<u8>)> {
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

    fn read_caravan_msg<M: Message + Default>(
        rx: &mut mpsc::Receiver<ro3_net::Outbound>,
        msg_id: u32,
    ) -> M {
        let frame = drain_caravan_frames(rx)
            .into_iter()
            .rev()
            .find(|(id, _)| *id == msg_id)
            .unwrap();
        M::decode(frame.1.as_slice()).unwrap()
    }

    fn item(guid: i64, entry: i32, stack: i32) -> ItemRow {
        ItemRow {
            guid,
            entry,
            stack,
            pack: 1,
            sort: guid,
            expire_tm: 0,
            is_locked: false,
            bind_type: 0,
            bind_expire: 0,
            grid: 0,
            attrs: Default::default(),
            enchantments: Default::default(),
        }
    }

    async fn set_caravan_award(state: &mut LoopState, root: &TestRoot, grants: Value) {
        let path = root.0.join("data/config/AwardConfig.json");
        std::fs::write(
            &path,
            serde_json::to_vec(&json!({"901": [{"_kEXP": [1, 10], "_kAward": grants}]})).unwrap(),
        )
        .unwrap();
        state.world_data = Arc::new(WorldData::new(Arc::new(GameData::load(
            root.0.join("data"),
        ))));
        state.task_index = ro3_data::tasks::TaskIndex::new(state.world_data.data());
    }

    async fn set_caravan_bag(
        state: &mut LoopState,
        session_id: u64,
        role_id: i64,
        items: Vec<ItemRow>,
    ) {
        state
            .sessions
            .get_mut(&session_id)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .items = items.clone();
        state
            .roles
            .save_bag(role_id, items, Vec::new())
            .await
            .unwrap();
    }

    fn stocked_items(stack: i32) -> Vec<ItemRow> {
        vec![
            item(1, 501, stack),
            item(2, 502, stack),
            item(3, 503, stack),
        ]
    }

    fn item_total(items: &[ItemRow], entry: i32) -> i64 {
        items
            .iter()
            .filter(|item| item.entry == entry)
            .map(|item| i64::from(item.stack))
            .sum()
    }

    #[tokio::test]
    async fn loop_login_delivers_pending_award_once_and_is_idempotent() {
        let (mut state, _root, guild_id, roles, _receivers) = loop_state(false, false).await;
        let role_id = roles[0].id;
        let config = CaravanConfig::from_data(state.world_data.data());
        let day = game_day_number(LOOP_NOW / 1_000, 0);
        let mut member = seeded_state(&config, role_id, guild_id, day, 0);
        member.revision = 1;
        member.pending_awards.push(PendingAward {
            source_key: "login-pending".into(),
            guild_id,
            guild_booked: false,
            grants: vec![PendingGrant {
                entry: 501,
                count: 7,
                bind_type: 0,
                expire_time_stamp: 0,
            }],
        });
        let store = state.guild_caravan_store();
        store
            .save_member(
                role_id,
                None,
                serde_json::to_vec(&member).unwrap(),
                member.revision,
            )
            .await
            .unwrap();
        set_caravan_bag(&mut state, 1, role_id, Vec::new()).await;

        state.guild_caravan_login_pending(1).await;
        state.guild_caravan_login_pending(1).await;

        let persisted: CaravanMemberState =
            serde_json::from_slice(&store.load_member(role_id).await.unwrap().unwrap().state)
                .unwrap();
        assert!(persisted.pending_awards.is_empty());
        let role = state.sessions[&1].role.as_ref().unwrap();
        let granted = role
            .currency
            .iter()
            .find(|(entry, _)| *entry == 501)
            .map(|(_, count)| *count)
            .or_else(|| {
                let total = item_total(&role.items, 501);
                (total > 0).then_some(total)
            });
        assert_eq!(granted, Some(7));
    }

    #[tokio::test]
    async fn loop_show_persists_member_and_corrupt_state_fails_closed() {
        let (mut state, _root, guild_id, roles, receivers) = loop_state(false, false).await;
        let [mut leader_rx, _, _] = receivers;
        let leader_id = roles[0].id;
        let show_body = GuildCatShopShowReq {}.encode_to_vec();
        state
            .guild_caravan_show_at(1, &show_body, LOOP_NOW)
            .await
            .unwrap();
        let rsp: GuildCatShopShowResp = read_caravan_msg(&mut leader_rx, MSG_GUILD_CARAVAN_SHOW);
        assert_eq!(rsp.result, 0);
        assert_eq!(rsp.sku_data.len(), 8);
        assert_eq!(rsp.day_version, day_version(DAY_AT_RESET, 0));
        assert_eq!(rsp.cur_round, 0);

        let store = state.guild_caravan_store();
        let row = store.load_member(leader_id).await.unwrap().unwrap();
        let persisted: CaravanMemberState = serde_json::from_slice(&row.state).unwrap();
        assert_eq!(row.revision, 1);
        assert_eq!(persisted.revision, 1);
        assert_eq!(persisted.day, DAY_AT_RESET);
        assert_eq!(persisted.guild_id, guild_id);
        assert!(store.load_version(guild_id).await.unwrap().is_none());

        // A process-local runtime reset reloads the persisted order idempotently.
        state.guild_caravan = CaravanRuntime::default();
        state
            .guild_caravan_show_at(1, &show_body, LOOP_NOW)
            .await
            .unwrap();
        let reloaded: GuildCatShopShowResp =
            read_caravan_msg(&mut leader_rx, MSG_GUILD_CARAVAN_SHOW);
        assert_eq!(reloaded.result, 0);
        assert_eq!(reloaded.sku_data, rsp.sku_data);
        assert_eq!(reloaded.day_version, rsp.day_version);
        assert_eq!(state.guild_caravan.member(leader_id).unwrap().revision, 1);

        // Corrupt member bytes fail closed and are preserved untouched.
        store
            .save_member(leader_id, Some(1), b"{broken".to_vec(), 2)
            .await
            .unwrap();
        state.guild_caravan = CaravanRuntime::default();
        state
            .guild_caravan_show_at(1, &show_body, LOOP_NOW)
            .await
            .unwrap();
        let bad: GuildCatShopShowResp = read_caravan_msg(&mut leader_rx, MSG_GUILD_CARAVAN_SHOW);
        assert_eq!(bad.result, ERROR_UNKNOWN);
        assert!(bad.sku_data.is_empty());
        assert_eq!(
            store.load_member(leader_id).await.unwrap().unwrap().state,
            b"{broken".to_vec()
        );

        // Restore valid member bytes and corrupt the version row: still fail closed.
        let good_bytes = serde_json::to_vec(&persisted).unwrap();
        store
            .save_member(leader_id, Some(2), good_bytes, persisted.revision)
            .await
            .unwrap();
        store.save_version(guild_id, 0, 0).await.unwrap();
        state
            .guild_caravan_show_at(1, &show_body, LOOP_NOW)
            .await
            .unwrap();
        let bad_version: GuildCatShopShowResp =
            read_caravan_msg(&mut leader_rx, MSG_GUILD_CARAVAN_SHOW);
        assert_eq!(bad_version.result, ERROR_UNKNOWN);
        assert!(bad_version.sku_data.is_empty());
    }

    #[tokio::test]
    async fn loop_eligibility_rejects_outsider_low_level_non_normal_and_closed_function() {
        let (mut state, _root, guild_id, roles, receivers) = loop_state(false, false).await;
        let [mut leader_rx, mut member_rx, mut outsider_rx] = receivers;
        let show_body = GuildCatShopShowReq {}.encode_to_vec();
        let store = state.guild_caravan_store();

        state
            .guild_caravan_show_at(3, &show_body, LOOP_NOW)
            .await
            .unwrap();
        assert_eq!(
            read_caravan_msg::<GuildCatShopShowResp>(&mut outsider_rx, MSG_GUILD_CARAVAN_SHOW)
                .result,
            ERROR_NOT_IN_GUILD
        );

        state
            .sessions
            .get_mut(&2)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .row
            .level = 29;
        state
            .guild_caravan_show_at(2, &show_body, LOOP_NOW)
            .await
            .unwrap();
        assert_eq!(
            read_caravan_msg::<GuildCatShopShowResp>(&mut member_rx, MSG_GUILD_CARAVAN_SHOW).result,
            ERROR_FEATURE_UNAVAILABLE
        );
        state
            .sessions
            .get_mut(&2)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .row
            .level = 40;

        state
            .roles
            .db()
            .write(move |conn| {
                conn.execute("UPDATE guild SET status = 1 WHERE id = ?1", [guild_id])?;
                Ok(())
            })
            .await
            .unwrap();
        state
            .guild_caravan_show_at(1, &show_body, LOOP_NOW)
            .await
            .unwrap();
        assert_eq!(
            read_caravan_msg::<GuildCatShopShowResp>(&mut leader_rx, MSG_GUILD_CARAVAN_SHOW).result,
            ERROR_NOT_IN_GUILD
        );
        assert!(store.load_member(roles[0].id).await.unwrap().is_none());

        let (_closed_state, _closed_root, _closed_guild, _closed_roles, closed_receivers) =
            loop_state(true, false).await;
        let mut closed_state = _closed_state;
        let [mut closed_leader_rx, _, _] = closed_receivers;
        closed_state
            .guild_caravan_show_at(1, &show_body, LOOP_NOW)
            .await
            .unwrap();
        assert_eq!(
            read_caravan_msg::<GuildCatShopShowResp>(&mut closed_leader_rx, MSG_GUILD_CARAVAN_SHOW)
                .result,
            ERROR_FEATURE_UNAVAILABLE
        );
    }

    #[tokio::test]
    async fn loop_submit_pays_rewards_duplicate_and_failures_leave_no_state() {
        let (mut state, _root, _guild_id, roles, receivers) = loop_state(false, false).await;
        let [mut leader_rx, _, _] = receivers;
        let leader_id = roles[0].id;
        set_caravan_bag(&mut state, 1, leader_id, stocked_items(20)).await;
        let show_body = GuildCatShopShowReq {}.encode_to_vec();
        state
            .guild_caravan_show_at(1, &show_body, LOOP_NOW)
            .await
            .unwrap();
        let show: GuildCatShopShowResp = read_caravan_msg(&mut leader_rx, MSG_GUILD_CARAVAN_SHOW);
        assert_eq!(show.result, 0);
        let version = show.day_version;
        let first = show.sku_data[0].index;
        let second = show.sku_data[1].index;
        let submit_body = GuildCatShopItemSubmitReq {
            sku_index: first,
            day_version: version,
        }
        .encode_to_vec();
        state
            .guild_caravan_submit_at(1, &submit_body, LOOP_NOW)
            .await
            .unwrap();
        let submitted: GuildCatShopItemSubmitResp =
            read_caravan_msg(&mut leader_rx, MSG_GUILD_CARAVAN_SUBMIT);
        assert_eq!(submitted.result, 0);
        assert_eq!(submitted.data.unwrap().status, CARAVAN_STATUS_DONE);
        assert_eq!(submitted.submitted_count, 1);
        let notice = submitted.award.unwrap();
        assert_eq!(notice.reward_type, vec![CARAVAN_REWARD_MANIFEST]);
        let reward_item = notice
            .rewards
            .iter()
            .find(|reward| reward.item_entry == 601)
            .expect("reward item grant");
        assert_eq!(reward_item.stack, 3);
        assert!(notice.rewards.iter().all(|reward| reward.item_entry != 100));

        let live_items = state.sessions[&1].role.as_ref().unwrap().items.clone();
        assert_eq!(item_total(&live_items, 601), 3);
        assert_eq!(
            item_total(&stocked_items(20), 501)
                + item_total(&stocked_items(20), 502)
                + item_total(&stocked_items(20), 503)
                - 2,
            item_total(&live_items, 501)
                + item_total(&live_items, 502)
                + item_total(&live_items, 503)
        );
        let stored_items = state.roles.load_items(leader_id).await.unwrap();
        assert_eq!(item_total(&stored_items, 601), 3);
        let role = state.roles.get(leader_id).await.unwrap().unwrap();
        assert_eq!((role.level, role.exp), (40, 10));
        let store = state.guild_caravan_store();
        let row = store.load_member(leader_id).await.unwrap().unwrap();
        assert_eq!(row.revision, 2);
        let persisted: CaravanMemberState = serde_json::from_slice(&row.state).unwrap();
        assert_eq!(persisted.slot(first).unwrap().status, CARAVAN_STATUS_DONE);
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().row.exp, 10);
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().row.job_exp, 1);

        // Duplicate submit fails before payment and changes nothing.
        let items_before = live_items.clone();
        state
            .guild_caravan_submit_at(1, &submit_body, LOOP_NOW)
            .await
            .unwrap();
        let duplicate: GuildCatShopItemSubmitResp =
            read_caravan_msg(&mut leader_rx, MSG_GUILD_CARAVAN_SUBMIT);
        assert_eq!(duplicate.result, ERROR_CARAVAN_LOADED);
        assert_eq!(
            state.sessions[&1].role.as_ref().unwrap().items,
            items_before
        );
        assert_eq!(
            store
                .load_member(leader_id)
                .await
                .unwrap()
                .unwrap()
                .revision,
            2
        );

        // Insufficient cost: no deduction, no reward, slot and revision untouched.
        set_caravan_bag(&mut state, 1, leader_id, Vec::new()).await;
        let row_before = store.load_member(leader_id).await.unwrap().unwrap();
        let runtime_before = state.guild_caravan.clone();
        let second_body = GuildCatShopItemSubmitReq {
            sku_index: second,
            day_version: version,
        }
        .encode_to_vec();
        state
            .guild_caravan_submit_at(1, &second_body, LOOP_NOW)
            .await
            .unwrap();
        let short: GuildCatShopItemSubmitResp =
            read_caravan_msg(&mut leader_rx, MSG_GUILD_CARAVAN_SUBMIT);
        assert_eq!(short.result, ERROR_ITEMS_SHORT);
        assert!(state.roles.load_items(leader_id).await.unwrap().is_empty());
        assert_eq!(
            store.load_member(leader_id).await.unwrap().unwrap(),
            row_before
        );
        assert_eq!(state.guild_caravan, runtime_before);
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().row.exp, 10);

        // A failed state commit rolls back boss state, live bag and role progress.
        set_caravan_bag(&mut state, 1, leader_id, stocked_items(20)).await;
        let row_before = store.load_member(leader_id).await.unwrap().unwrap();
        let items_before = state.sessions[&1].role.as_ref().unwrap().items.clone();
        state
            .roles
            .db()
            .write(move |conn| {
                conn.execute_batch(
                    "CREATE TRIGGER fail_caravan_member BEFORE UPDATE ON guild_caravan_member
                     BEGIN SELECT RAISE(FAIL, 'blocked caravan member'); END;",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        state
            .guild_caravan_submit_at(1, &second_body, LOOP_NOW)
            .await
            .unwrap();
        let failed: GuildCatShopItemSubmitResp =
            read_caravan_msg(&mut leader_rx, MSG_GUILD_CARAVAN_SUBMIT);
        assert_eq!(failed.result, ERROR_UNKNOWN);
        assert_eq!(
            state.sessions[&1].role.as_ref().unwrap().items,
            items_before
        );
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().row.exp, 10);
        assert_eq!(
            state.roles.load_items(leader_id).await.unwrap(),
            items_before
        );
        assert_eq!(
            store.load_member(leader_id).await.unwrap().unwrap(),
            row_before
        );
        state
            .roles
            .db()
            .write(move |conn| {
                conn.execute_batch("DROP TRIGGER fail_caravan_member;")?;
                Ok(())
            })
            .await
            .unwrap();

        // A reward path outside the safe unbound subset fails closed before payment.
        let (mut bound_state, _bound_root, _bound_guild, bound_roles, bound_receivers) =
            loop_state(false, true).await;
        let [mut bound_rx, _, _] = bound_receivers;
        let bound_id = bound_roles[0].id;
        set_caravan_bag(&mut bound_state, 1, bound_id, stocked_items(20)).await;
        bound_state
            .guild_caravan_show_at(1, &show_body, LOOP_NOW)
            .await
            .unwrap();
        let bound_show: GuildCatShopShowResp =
            read_caravan_msg(&mut bound_rx, MSG_GUILD_CARAVAN_SHOW);
        let bound_body = GuildCatShopItemSubmitReq {
            sku_index: bound_show.sku_data[0].index,
            day_version: bound_show.day_version,
        }
        .encode_to_vec();
        bound_state
            .guild_caravan_submit_at(1, &bound_body, LOOP_NOW)
            .await
            .unwrap();
        let refused: GuildCatShopItemSubmitResp =
            read_caravan_msg(&mut bound_rx, MSG_GUILD_CARAVAN_SUBMIT);
        assert_eq!(refused.result, crate::progression::ERROR_REWARD);
        assert_eq!(
            bound_state.sessions[&1].role.as_ref().unwrap().items,
            stocked_items(20)
        );
        assert_eq!(
            bound_state.roles.load_items(bound_id).await.unwrap(),
            stocked_items(20)
        );
        let bound_store = bound_state.guild_caravan_store();
        let bound_row = bound_store.load_member(bound_id).await.unwrap().unwrap();
        assert_eq!(bound_row.revision, 1);
        let bound_state_data: CaravanMemberState =
            serde_json::from_slice(&bound_row.state).unwrap();
        assert_eq!(
            bound_state_data
                .slot(bound_show.sku_data[0].index)
                .unwrap()
                .status,
            CARAVAN_STATUS_NONE
        );
    }

    #[tokio::test]
    async fn loop_want_help_help_list_and_refresh_persist_and_bump_version() {
        let (mut state, _root, _guild_id, roles, receivers) = loop_state(false, false).await;
        let [mut leader_rx, mut member_rx, _] = receivers;
        let leader_id = roles[0].id;
        set_caravan_bag(&mut state, 1, leader_id, stocked_items(30)).await;
        let show_body = GuildCatShopShowReq {}.encode_to_vec();
        state
            .guild_caravan_show_at(1, &show_body, LOOP_NOW)
            .await
            .unwrap();
        let show: GuildCatShopShowResp = read_caravan_msg(&mut leader_rx, MSG_GUILD_CARAVAN_SHOW);
        let version = show.day_version;
        for sku in show.sku_data.iter().take(5) {
            let body = GuildCatShopItemSubmitReq {
                sku_index: sku.index,
                day_version: version,
            }
            .encode_to_vec();
            state
                .guild_caravan_submit_at(1, &body, LOOP_NOW)
                .await
                .unwrap();
            let submitted: GuildCatShopItemSubmitResp =
                read_caravan_msg(&mut leader_rx, MSG_GUILD_CARAVAN_SUBMIT);
            assert_eq!(submitted.result, 0);
        }
        let help_index = show.sku_data[5].index;
        let want_body = GuildCatShopItemWantHelpReq {
            sku_index: help_index,
            is_cancle: false,
            day_version: version,
        }
        .encode_to_vec();
        state
            .guild_caravan_want_help_at(1, &want_body, LOOP_NOW)
            .await
            .unwrap();
        let asked: GuildCatShopItemWantHelpResp =
            read_caravan_msg(&mut leader_rx, MSG_GUILD_CARAVAN_WANT_HELP);
        assert_eq!(asked.result, 0);
        assert_eq!(asked.sku_index, help_index);
        assert_eq!(asked.data.unwrap().status, CARAVAN_STATUS_HELP);
        assert_eq!(asked.req_helper_other_count, 1);
        let store = state.guild_caravan_store();
        let row = store.load_member(leader_id).await.unwrap().unwrap();
        let persisted: CaravanMemberState = serde_json::from_slice(&row.state).unwrap();
        assert_eq!(
            persisted.slot(help_index).unwrap().status,
            CARAVAN_STATUS_HELP
        );
        assert_eq!(persisted.req_help_other_count, 1);

        // Member sees the persisted help request after an in-memory reset.
        state.guild_caravan = CaravanRuntime::default();
        state
            .guild_caravan_help_list_at(
                2,
                &GuildCatShopItemHelpListReq {}.encode_to_vec(),
                LOOP_NOW,
            )
            .await
            .unwrap();
        let listed: GuildCatShopItemHelpListResp =
            read_caravan_msg(&mut member_rx, MSG_GUILD_CARAVAN_HELP_LIST);
        assert_eq!(listed.result, 0);
        assert_eq!(listed.skus.len(), 1);
        assert_eq!(listed.skus[0].player_id, leader_id);
        assert_eq!(listed.skus[0].player_name, "Leader");
        assert_eq!(
            listed.skus[0].data.as_ref().unwrap().status,
            CARAVAN_STATUS_HELP
        );

        // Refresh persists the order and bumps the guild version atomically.
        let before_refresh_revision = store
            .load_member(leader_id)
            .await
            .unwrap()
            .unwrap()
            .revision;
        let refresh_body = GuildCatShopRefreshReq {
            day_version: version,
        }
        .encode_to_vec();
        state
            .guild_caravan_refresh_at(1, &refresh_body, LOOP_NOW)
            .await
            .unwrap();
        let refreshed: GuildCatShopRefreshResp =
            read_caravan_msg(&mut leader_rx, MSG_GUILD_CARAVAN_REFRESH);
        assert_eq!(refreshed.result, 0);
        let version_row = store.load_version(_guild_id).await.unwrap().unwrap();
        assert_eq!((version_row.day, version_row.revision), (DAY_AT_RESET, 1));
        let row = store.load_member(leader_id).await.unwrap().unwrap();
        let persisted: CaravanMemberState = serde_json::from_slice(&row.state).unwrap();
        assert_eq!(persisted.refresh_times, 1);
        assert_eq!(persisted.last_refresh_time, LOOP_NOW);
        assert_eq!(
            persisted.slot(help_index).unwrap().status,
            CARAVAN_STATUS_HELP
        );
        assert_eq!(row.revision, before_refresh_revision + 1);

        // Stale refresh version is refused without touching state.
        let row_before = store.load_member(leader_id).await.unwrap().unwrap();
        state
            .guild_caravan_refresh_at(1, &refresh_body, LOOP_NOW)
            .await
            .unwrap();
        let stale: GuildCatShopRefreshResp =
            read_caravan_msg(&mut leader_rx, MSG_GUILD_CARAVAN_REFRESH);
        assert_eq!(stale.result, ERROR_CARAVAN_REFRESH_EXPIRED);
        assert_eq!(
            store.load_member(leader_id).await.unwrap().unwrap(),
            row_before
        );
        let version_row = store.load_version(_guild_id).await.unwrap().unwrap();
        assert_eq!((version_row.day, version_row.revision), (DAY_AT_RESET, 1));

        state.guild_caravan = CaravanRuntime::default();
        state
            .guild_caravan_show_at(1, &show_body, LOOP_NOW)
            .await
            .unwrap();
        let shown: GuildCatShopShowResp = read_caravan_msg(&mut leader_rx, MSG_GUILD_CARAVAN_SHOW);
        assert_eq!(shown.result, 0);
        assert_eq!(shown.day_version, day_version(DAY_AT_RESET, 1));
        assert_eq!(shown.refresh_times, 1);
        assert_eq!(shown.req_help_other_count, 1);
    }

    #[tokio::test]
    async fn loop_rollover_records_mail_obligation_and_persists_new_day() {
        let (mut state, _root, guild_id, roles, receivers) = loop_state(false, false).await;
        let [mut leader_rx, _, _] = receivers;
        let leader_id = roles[0].id;
        let config = CaravanConfig::from_data(state.world_data.data());
        let mut old = seeded_state(&config, leader_id, guild_id, DAY_BEFORE, 2);
        old.revision = 3;
        for sku in old.skus.iter_mut().take(5) {
            sku.status = CARAVAN_STATUS_DONE;
        }
        let store = state.guild_caravan_store();
        store
            .save_member(leader_id, None, serde_json::to_vec(&old).unwrap(), 3)
            .await
            .unwrap();
        store.save_version(guild_id, DAY_BEFORE, 2).await.unwrap();

        state
            .guild_caravan_show_at(
                1,
                &GuildCatShopShowReq {}.encode_to_vec(),
                RESET_UTC * 1_000,
            )
            .await
            .unwrap();
        let rsp: GuildCatShopShowResp = read_caravan_msg(&mut leader_rx, MSG_GUILD_CARAVAN_SHOW);
        assert_eq!(rsp.result, 0);
        assert_eq!(rsp.day_version, day_version(DAY_AT_RESET, 0));
        assert_eq!(rsp.cur_round, 0);
        assert_eq!(rsp.sku_data.len(), 8);

        let events = state.drain_guild_caravan_rollover_awards();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].role_id, leader_id);
        assert_eq!(events[0].guild_id, guild_id);
        assert_eq!(events[0].old_day, DAY_BEFORE);
        assert_eq!(events[0].old_round, 2);
        assert_eq!(events[0].award_group, 2653);
        assert!(state.drain_guild_caravan_rollover_awards().is_empty());

        let row = store.load_member(leader_id).await.unwrap().unwrap();
        let persisted: CaravanMemberState = serde_json::from_slice(&row.state).unwrap();
        assert_eq!(persisted.day, DAY_AT_RESET);
        assert_eq!(persisted.cur_round, 0);
        assert_eq!(persisted.refresh_times, 0);
        assert_eq!(persisted.skus.len(), 8);
        assert_eq!(persisted.revision, 5);
        assert_eq!(row.revision, 5);
        let version_row = store.load_version(guild_id).await.unwrap().unwrap();
        assert_eq!((version_row.day, version_row.revision), (DAY_BEFORE, 2));
        // Mail template 1023 is explicitly not wired: no MailService is configured and
        // the rollover obligation only lives in the drained record above.
        assert!(state.config.mail.is_none());
    }
    async fn prepare_caravan_help_request(
        state: &mut LoopState,
        target_session: u64,
        target_role_id: i64,
        rx: &mut mpsc::Receiver<ro3_net::Outbound>,
    ) -> (GuildCatShopShowResp, i64) {
        set_caravan_bag(state, target_session, target_role_id, stocked_items(30)).await;
        state
            .guild_caravan_show_at(
                target_session,
                &GuildCatShopShowReq {}.encode_to_vec(),
                LOOP_NOW,
            )
            .await
            .unwrap();
        let show: GuildCatShopShowResp = read_caravan_msg(rx, MSG_GUILD_CARAVAN_SHOW);
        assert_eq!(show.result, 0);
        let version = show.day_version;
        for sku in show.sku_data.iter().take(5) {
            let body = GuildCatShopItemSubmitReq {
                sku_index: sku.index,
                day_version: version,
            }
            .encode_to_vec();
            state
                .guild_caravan_submit_at(target_session, &body, LOOP_NOW)
                .await
                .unwrap();
            let submitted: GuildCatShopItemSubmitResp =
                read_caravan_msg(rx, MSG_GUILD_CARAVAN_SUBMIT);
            assert_eq!(submitted.result, 0);
        }
        let request_index = show.sku_data[5].index;
        let want = GuildCatShopItemWantHelpReq {
            sku_index: request_index,
            is_cancle: false,
            day_version: version,
        }
        .encode_to_vec();
        state
            .guild_caravan_want_help_at(target_session, &want, LOOP_NOW)
            .await
            .unwrap();
        let asked: GuildCatShopItemWantHelpResp = read_caravan_msg(rx, MSG_GUILD_CARAVAN_WANT_HELP);
        assert_eq!(asked.result, 0);
        let _ = drain_caravan_frames(rx);
        (show, request_index)
    }

    fn item_count_all(items: &[ItemRow], entries: &[i32]) -> i64 {
        entries.iter().map(|entry| item_total(items, *entry)).sum()
    }

    #[tokio::test]
    async fn loop_help_other_rewards_notify_duplicate_failures_and_bounds() {
        let (mut state, _root, _guild_id, roles, receivers) = loop_state(false, false).await;
        let [mut leader_rx, mut member_rx, _] = receivers;
        let leader_id = roles[0].id;
        let member_id = roles[1].id;
        let (target_show, request_index) =
            prepare_caravan_help_request(&mut state, 2, member_id, &mut member_rx).await;
        let version = target_show.day_version;
        set_caravan_bag(&mut state, 1, leader_id, stocked_items(20)).await;
        state
            .guild_caravan_show_at(1, &GuildCatShopShowReq {}.encode_to_vec(), LOOP_NOW)
            .await
            .unwrap();
        let _: GuildCatShopShowResp = read_caravan_msg(&mut leader_rx, MSG_GUILD_CARAVAN_SHOW);
        let _ = drain_caravan_frames(&mut member_rx);
        let helper_items_before = state.sessions[&1].role.as_ref().unwrap().items.clone();
        let helper_exp_before = state.sessions[&1].role.as_ref().unwrap().row.exp;
        let helper_row_before = state
            .guild_caravan_store()
            .load_member(leader_id)
            .await
            .unwrap()
            .unwrap();
        let help_body = GuildCatShopItemHelpOtherReq {
            sku_index: request_index,
            player_id: member_id,
            day_version: version,
        }
        .encode_to_vec();
        state
            .guild_caravan_help_other_at(1, &help_body, LOOP_NOW)
            .await
            .unwrap();
        let help: GuildCatShopItemHelpOtherResp =
            read_caravan_msg(&mut leader_rx, MSG_GUILD_CARAVAN_HELP_OTHER);
        assert_eq!(help.result, 0);
        assert_eq!(help.player_id, member_id);
        assert_eq!(help.sku_index, request_index);
        assert!(help.item_id > 0);
        assert_eq!(help.item_num, 2);
        let helper_live = state.sessions[&1].role.as_ref().unwrap();
        assert_eq!(item_total(&helper_live.items, 601), 3);
        assert_eq!(helper_live.row.exp, helper_exp_before + 10);
        assert_eq!(
            item_count_all(&helper_items_before, &[501, 502, 503]) - 2,
            item_count_all(&helper_live.items, &[501, 502, 503])
        );
        let helper_row = state
            .guild_caravan_store()
            .load_member(leader_id)
            .await
            .unwrap()
            .unwrap();
        assert!(helper_row.revision > helper_row_before.revision);
        let helper_state: CaravanMemberState = serde_json::from_slice(&helper_row.state).unwrap();
        assert_eq!(helper_state.help_other_count, 1);

        let frames = drain_caravan_frames(&mut member_rx);
        let notify = frames
            .iter()
            .find(|(id, _)| *id == MSG_GUILD_CARAVAN_HELP_NOTIFY)
            .expect("help notify frame");
        let notify: GuildCatShopHelpNotify =
            GuildCatShopHelpNotify::decode(notify.1.as_slice()).unwrap();
        assert_eq!(notify.helper_name, "Leader");
        assert!(frames.iter().any(|(id, _)| *id == MSG_GUILD_CARAVAN_SHOW));

        let target_row = state
            .guild_caravan_store()
            .load_member(member_id)
            .await
            .unwrap()
            .unwrap();
        let target_state: CaravanMemberState = serde_json::from_slice(&target_row.state).unwrap();
        let slot = target_state.slot(request_index).unwrap();
        assert_eq!(slot.status, CARAVAN_STATUS_DONE);
        assert_eq!(slot.helper_id, leader_id);
        assert_eq!(slot.helper_name, "Leader");
        assert_eq!(slot.req_help_time, 0);
        assert!(target_state.pending_awards.is_empty());
        let target_live = state.sessions[&2].role.as_ref().unwrap();
        assert_eq!(target_live.row.exp, 60);
        assert_eq!(item_total(&target_live.items, 601), 18);
        let target_role = state.roles.get(member_id).await.unwrap().unwrap();
        assert_eq!(target_role.exp, 60);

        let helper_row_before = state
            .guild_caravan_store()
            .load_member(leader_id)
            .await
            .unwrap()
            .unwrap();
        let target_row_before = state
            .guild_caravan_store()
            .load_member(member_id)
            .await
            .unwrap()
            .unwrap();
        let live_before = state.sessions[&1].role.as_ref().unwrap().items.clone();
        state
            .guild_caravan_help_other_at(1, &help_body, LOOP_NOW)
            .await
            .unwrap();
        let repeat: GuildCatShopItemHelpOtherResp =
            read_caravan_msg(&mut leader_rx, MSG_GUILD_CARAVAN_HELP_OTHER);
        assert_eq!(repeat.result, ERROR_CARAVAN_REQUEST_MISSING);
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().items, live_before);
        assert_eq!(
            state
                .guild_caravan_store()
                .load_member(leader_id)
                .await
                .unwrap()
                .unwrap(),
            helper_row_before
        );
        assert_eq!(
            state
                .guild_caravan_store()
                .load_member(member_id)
                .await
                .unwrap()
                .unwrap(),
            target_row_before
        );

        // Second request; a failed commit must leave both orders, counters and the live bag untouched.
        let second_index = target_show.sku_data[6].index;
        let want_second = GuildCatShopItemWantHelpReq {
            sku_index: second_index,
            is_cancle: false,
            day_version: version,
        }
        .encode_to_vec();
        state
            .guild_caravan_want_help_at(2, &want_second, LOOP_NOW)
            .await
            .unwrap();
        let asked: GuildCatShopItemWantHelpResp =
            read_caravan_msg(&mut member_rx, MSG_GUILD_CARAVAN_WANT_HELP);
        assert_eq!(asked.result, 0);
        let helper_row_before = state
            .guild_caravan_store()
            .load_member(leader_id)
            .await
            .unwrap()
            .unwrap();
        let target_row_before = state
            .guild_caravan_store()
            .load_member(member_id)
            .await
            .unwrap()
            .unwrap();
        let live_before = state.sessions[&1].role.as_ref().unwrap().items.clone();
        let exp_before = state.sessions[&1].role.as_ref().unwrap().row.exp;
        state
            .roles
            .db()
            .write(move |conn| {
                conn.execute_batch(
                    "CREATE TRIGGER fail_caravan_help BEFORE UPDATE ON guild_caravan_member
                     BEGIN SELECT RAISE(FAIL, 'blocked help'); END;",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let help2_body = GuildCatShopItemHelpOtherReq {
            sku_index: second_index,
            player_id: member_id,
            day_version: version,
        }
        .encode_to_vec();
        state
            .guild_caravan_help_other_at(1, &help2_body, LOOP_NOW)
            .await
            .unwrap();
        let failed: GuildCatShopItemHelpOtherResp =
            read_caravan_msg(&mut leader_rx, MSG_GUILD_CARAVAN_HELP_OTHER);
        assert_eq!(failed.result, ERROR_UNKNOWN);
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().items, live_before);
        assert_eq!(
            state.sessions[&1].role.as_ref().unwrap().row.exp,
            exp_before
        );
        assert_eq!(
            state
                .guild_caravan_store()
                .load_member(leader_id)
                .await
                .unwrap()
                .unwrap(),
            helper_row_before
        );
        assert_eq!(
            state
                .guild_caravan_store()
                .load_member(member_id)
                .await
                .unwrap()
                .unwrap(),
            target_row_before
        );
        state
            .roles
            .db()
            .write(move |conn| {
                conn.execute_batch("DROP TRIGGER fail_caravan_help;")?;
                Ok(())
            })
            .await
            .unwrap();

        // Insufficient helper items fails before payment.
        set_caravan_bag(&mut state, 1, leader_id, Vec::new()).await;
        let helper_row_before = state
            .guild_caravan_store()
            .load_member(leader_id)
            .await
            .unwrap()
            .unwrap();
        let target_row_before = state
            .guild_caravan_store()
            .load_member(member_id)
            .await
            .unwrap()
            .unwrap();
        state
            .guild_caravan_help_other_at(1, &help2_body, LOOP_NOW)
            .await
            .unwrap();
        let short: GuildCatShopItemHelpOtherResp =
            read_caravan_msg(&mut leader_rx, MSG_GUILD_CARAVAN_HELP_OTHER);
        assert_eq!(short.result, ERROR_ITEMS_SHORT);
        assert!(state.sessions[&1].role.as_ref().unwrap().items.is_empty());
        assert_eq!(
            state
                .guild_caravan_store()
                .load_member(leader_id)
                .await
                .unwrap()
                .unwrap(),
            helper_row_before
        );
        assert_eq!(
            state
                .guild_caravan_store()
                .load_member(member_id)
                .await
                .unwrap()
                .unwrap(),
            target_row_before
        );

        // Bound rewards fail closed before payment and change nothing.
        let (mut bound_state, _bound_root, bound_guild, bound_roles, bound_receivers) =
            loop_state(false, true).await;
        let [mut bound_leader_rx, _, _] = bound_receivers;
        let bound_helper = bound_roles[0].id;
        let bound_target = bound_roles[1].id;
        let bound_config = CaravanConfig::from_data(bound_state.world_data.data());
        let bound_day = game_day_number(LOOP_NOW / 1_000, 0);
        let mut target_state = seeded_state(&bound_config, bound_target, bound_guild, bound_day, 0);
        target_state.revision = 1;
        for sku in target_state.skus.iter_mut().take(5) {
            sku.status = CARAVAN_STATUS_DONE;
        }
        let request_index = target_state.skus[5].index;
        target_state.skus[5].status = CARAVAN_STATUS_HELP;
        let bound_store = bound_state.guild_caravan_store();
        bound_store
            .save_member(
                bound_target,
                None,
                serde_json::to_vec(&target_state).unwrap(),
                1,
            )
            .await
            .unwrap();
        set_caravan_bag(&mut bound_state, 1, bound_helper, stocked_items(20)).await;
        let bound_help_body = GuildCatShopItemHelpOtherReq {
            sku_index: request_index,
            player_id: bound_target,
            day_version: bound_day * 1_000_000,
        }
        .encode_to_vec();
        bound_state
            .guild_caravan_help_other_at(1, &bound_help_body, LOOP_NOW)
            .await
            .unwrap();
        let refused: GuildCatShopItemHelpOtherResp =
            read_caravan_msg(&mut bound_leader_rx, MSG_GUILD_CARAVAN_HELP_OTHER);
        assert_eq!(refused.result, crate::progression::ERROR_REWARD);
        assert_eq!(
            bound_state.sessions[&1].role.as_ref().unwrap().items,
            stocked_items(20)
        );
        assert!(bound_store
            .load_member(bound_helper)
            .await
            .unwrap()
            .is_none());
        let unchanged = bound_store
            .load_member(bound_target)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(unchanged.revision, 1);
        let unchanged_state: CaravanMemberState = serde_json::from_slice(&unchanged.state).unwrap();
        assert_eq!(
            unchanged_state.slot(request_index).unwrap().status,
            CARAVAN_STATUS_HELP
        );
    }

    #[tokio::test]
    async fn loop_depart_rewards_round_duplicates_commit_failure_and_bounds() {
        let (mut state, _root, guild_id, roles, receivers) = loop_state(false, false).await;
        let [mut leader_rx, _, _] = receivers;
        let leader_id = roles[0].id;
        set_caravan_bag(&mut state, 1, leader_id, stocked_items(30)).await;
        state
            .guild_caravan_show_at(1, &GuildCatShopShowReq {}.encode_to_vec(), LOOP_NOW)
            .await
            .unwrap();
        let show: GuildCatShopShowResp = read_caravan_msg(&mut leader_rx, MSG_GUILD_CARAVAN_SHOW);
        assert_eq!(show.result, 0);
        let version = show.day_version;
        for sku in show.sku_data.iter().take(5) {
            let body = GuildCatShopItemSubmitReq {
                sku_index: sku.index,
                day_version: version,
            }
            .encode_to_vec();
            state
                .guild_caravan_submit_at(1, &body, LOOP_NOW)
                .await
                .unwrap();
            let submitted: GuildCatShopItemSubmitResp =
                read_caravan_msg(&mut leader_rx, MSG_GUILD_CARAVAN_SUBMIT);
            assert_eq!(submitted.result, 0);
        }
        let store = state.guild_caravan_store();
        let row_before = store.load_member(leader_id).await.unwrap().unwrap();
        let live_items = state.sessions[&1].role.as_ref().unwrap().items.clone();
        let exp_before = state.sessions[&1].role.as_ref().unwrap().row.exp;
        state
            .roles
            .db()
            .write(move |conn| {
                conn.execute_batch(
                    "CREATE TRIGGER fail_caravan_depart BEFORE UPDATE ON guild_caravan_member
                     BEGIN SELECT RAISE(FAIL, 'blocked depart'); END;",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        state
            .guild_caravan_depart_at(1, &GuildCatShopDepartReq {}.encode_to_vec(), LOOP_NOW)
            .await
            .unwrap();
        let failed: GuildCatShopDepartResp =
            read_caravan_msg(&mut leader_rx, MSG_GUILD_CARAVAN_DEPART);
        assert_eq!(failed.result, ERROR_UNKNOWN);
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().items, live_items);
        assert_eq!(
            state.sessions[&1].role.as_ref().unwrap().row.exp,
            exp_before
        );
        assert_eq!(
            store.load_member(leader_id).await.unwrap().unwrap(),
            row_before
        );
        assert!(store.load_version(guild_id).await.unwrap().is_none());
        state
            .roles
            .db()
            .write(move |conn| {
                conn.execute_batch("DROP TRIGGER fail_caravan_depart;")?;
                Ok(())
            })
            .await
            .unwrap();

        state
            .guild_caravan_depart_at(1, &GuildCatShopDepartReq {}.encode_to_vec(), LOOP_NOW)
            .await
            .unwrap();
        let departed: GuildCatShopDepartResp =
            read_caravan_msg(&mut leader_rx, MSG_GUILD_CARAVAN_DEPART);
        assert_eq!(departed.result, 0);
        assert_eq!(departed.award_id, 2651);
        let notice = departed.award.unwrap();
        let reward_item = notice
            .rewards
            .iter()
            .find(|reward| reward.item_entry == 601)
            .expect("departure reward item");
        assert_eq!(reward_item.stack, 3);
        assert!(notice.rewards.iter().all(|reward| reward.item_entry != 100));
        let live = state.sessions[&1].role.as_ref().unwrap();
        assert_eq!(live.row.exp, exp_before + 10);
        assert_eq!(item_total(&live.items, 601), 18);
        assert_eq!(
            state.roles.get(leader_id).await.unwrap().unwrap().exp,
            exp_before + 10
        );
        let version_row = store.load_version(guild_id).await.unwrap().unwrap();
        assert_eq!((version_row.day, version_row.revision), (DAY_AT_RESET, 1));
        let row_after = store.load_member(leader_id).await.unwrap().unwrap();
        let state_after: CaravanMemberState = serde_json::from_slice(&row_after.state).unwrap();
        assert_eq!(state_after.cur_round, 1);
        assert!(!state_after.is_award_got);
        assert_eq!(state_after.skus.len(), 8);
        let before_state: CaravanMemberState = serde_json::from_slice(&row_before.state).unwrap();
        assert_eq!(state_after.revision, before_state.revision + 2);

        // Duplicate departure is short and changes nothing.
        let live_items_after = state.sessions[&1].role.as_ref().unwrap().items.clone();
        state
            .guild_caravan_depart_at(1, &GuildCatShopDepartReq {}.encode_to_vec(), LOOP_NOW)
            .await
            .unwrap();
        let duplicate: GuildCatShopDepartResp =
            read_caravan_msg(&mut leader_rx, MSG_GUILD_CARAVAN_DEPART);
        assert_eq!(duplicate.result, ERROR_CARAVAN_LOAD_SHORT);
        assert_eq!(
            state.sessions[&1].role.as_ref().unwrap().items,
            live_items_after
        );
        assert_eq!(
            store.load_member(leader_id).await.unwrap().unwrap(),
            row_after
        );
        let version_row = store.load_version(guild_id).await.unwrap().unwrap();
        assert_eq!((version_row.day, version_row.revision), (DAY_AT_RESET, 1));

        // Bound departure reward fails closed before state/version changes.
        let (mut bound_state, _bound_root, bound_guild, bound_roles, bound_receivers) =
            loop_state(false, true).await;
        let [mut bound_leader_rx, _, _] = bound_receivers;
        let bound_id = bound_roles[0].id;
        let bound_config = CaravanConfig::from_data(bound_state.world_data.data());
        let bound_day = game_day_number(LOOP_NOW / 1_000, 0);
        let mut bound_member = seeded_state(&bound_config, bound_id, bound_guild, bound_day, 0);
        bound_member.revision = 1;
        for sku in bound_member.skus.iter_mut().take(5) {
            sku.status = CARAVAN_STATUS_DONE;
        }
        let bound_store = bound_state.guild_caravan_store();
        bound_store
            .save_member(
                bound_id,
                None,
                serde_json::to_vec(&bound_member).unwrap(),
                1,
            )
            .await
            .unwrap();
        bound_state
            .guild_caravan_depart_at(1, &GuildCatShopDepartReq {}.encode_to_vec(), LOOP_NOW)
            .await
            .unwrap();
        let refused: GuildCatShopDepartResp =
            read_caravan_msg(&mut bound_leader_rx, MSG_GUILD_CARAVAN_DEPART);
        assert_eq!(refused.result, crate::progression::ERROR_REWARD);
        assert!(bound_store
            .load_version(bound_guild)
            .await
            .unwrap()
            .is_none());
        let unchanged = bound_store.load_member(bound_id).await.unwrap().unwrap();
        assert_eq!(unchanged.revision, 1);
        let unchanged_state: CaravanMemberState = serde_json::from_slice(&unchanged.state).unwrap();
        assert_eq!(unchanged_state.cur_round, 0);
        assert_eq!(unchanged_state.done_count(), 5);
    }

    #[tokio::test]
    async fn loop_rollover_mail_tick_delivers_template_once_and_rolls_state() {
        let (mut state, _root, guild_id, roles, _receivers) = loop_state(false, false).await;
        let leader_id = roles[0].id;
        let config = CaravanConfig::from_data(state.world_data.data());
        let mut old = seeded_state(&config, leader_id, guild_id, DAY_BEFORE, 2);
        old.revision = 3;
        for sku in old.skus.iter_mut().take(5) {
            sku.status = CARAVAN_STATUS_DONE;
        }
        let store = state.guild_caravan_store();
        store
            .save_member(leader_id, None, serde_json::to_vec(&old).unwrap(), 3)
            .await
            .unwrap();
        store.save_version(guild_id, DAY_BEFORE, 2).await.unwrap();
        // Offline sweep with mail disabled persists the obligation for a later process.
        state.sessions.remove(&1);
        state.role_owner.remove(&leader_id);
        state.guild_caravan = CaravanRuntime::default();
        state.tick_guild_caravans_at(RESET_UTC * 1_000).await;
        let row = store.load_member(leader_id).await.unwrap().unwrap();
        assert_eq!(row.revision, 4);
        let rolled: CaravanMemberState = serde_json::from_slice(&row.state).unwrap();
        assert_eq!(rolled.day, DAY_AT_RESET);
        assert_eq!(rolled.cur_round, 0);
        assert!(rolled.skus.is_empty());
        assert_eq!(rolled.rollover_awards.len(), 1);
        let award_group = rolled.rollover_awards[0].award_group;
        assert_eq!(rolled.rollover_awards[0].old_day, DAY_BEFORE);
        let version_row = store.load_version(guild_id).await.unwrap().unwrap();
        assert_eq!((version_row.day, version_row.revision), (DAY_BEFORE, 2));
        assert!(ro3_db::social::MailboxStore::new(state.roles.db().clone())
            .load(leader_id)
            .await
            .unwrap()
            .is_none());

        // A fresh process hydrates the persisted obligation and delivers it once.
        state.config.mail = Some(
            ro3_micro::MailService::new(
                state.roles.db().clone(),
                state.roles.clone(),
                ro3_micro::ActiveRoles::default(),
                ro3_micro::PushHub::default(),
            )
            .with_game_data(state.world_data.data().clone()),
        );
        state.guild_caravan = CaravanRuntime::default();
        state.tick_guild_caravans_at((RESET_UTC + 60) * 1_000).await;
        let row = store.load_member(leader_id).await.unwrap().unwrap();
        assert_eq!(row.revision, 5);
        let rolled: CaravanMemberState = serde_json::from_slice(&row.state).unwrap();
        assert!(rolled.rollover_awards.is_empty());

        let mailbox = ro3_db::social::MailboxStore::new(state.roles.db().clone())
            .load(leader_id)
            .await
            .unwrap()
            .expect("rollover mailbox");
        let mailbox: serde_json::Value = serde_json::from_slice(&mailbox).unwrap();
        let letters = mailbox["Letters"].as_array().unwrap();
        assert_eq!(letters.len(), 1);
        let letter = &letters[0];
        assert_eq!(letter["TemplateId"], 1023);
        assert_eq!(letter["ContentParams"], serde_json::json!([]));
        assert_eq!(
            letter["SourceKey"],
            format!("guild-caravan:rollover:{leader_id}:{DAY_BEFORE}:2:{award_group}")
        );
        let attachments = letter["Attachments"].as_array().unwrap();
        assert!(attachments
            .iter()
            .any(|a| a["Entry"] == 601 && a["Count"] == 3));
        assert!(attachments
            .iter()
            .any(|a| a["Entry"] == 100 && a["Count"] == 10));
        assert!(!attachments.iter().any(|a| a["Entry"] == 104));

        // A second sweep is idempotent: no second letter, no revision/version drift.
        state
            .tick_guild_caravans_at((RESET_UTC + 120) * 1_000)
            .await;
        let row_again = store.load_member(leader_id).await.unwrap().unwrap();
        assert_eq!(row_again, row);
        let mailbox = ro3_db::social::MailboxStore::new(state.roles.db().clone())
            .load(leader_id)
            .await
            .unwrap()
            .unwrap();
        let mailbox: serde_json::Value = serde_json::from_slice(&mailbox).unwrap();
        assert_eq!(mailbox["Letters"].as_array().unwrap().len(), 1);
    }

    async fn install_caravan_tasks(
        state: &mut LoopState,
        session_id: u64,
        role_id: i64,
    ) -> DbTaskInfo {
        let mut book = DbTaskInfo::default();
        for (id, count) in [(710001, 0), (710002, 0), (710003, 0)] {
            book.infos.insert(
                id,
                TaskInfo {
                    task_id: id,
                    status: TASK_RUNNING,
                    complete_num: vec![count],
                    ..Default::default()
                },
            );
        }
        let bytes = book.encode_to_vec();
        state
            .roles
            .db()
            .write(move |conn| {
                conn.execute(
                    "UPDATE role SET task_book=?2 WHERE id=?1",
                    params![role_id, bytes],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        state
            .sessions
            .get_mut(&session_id)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .task_book = Some((book.clone(), Some(book.encode_to_vec())));
        book
    }

    #[tokio::test]
    async fn loop_special_rewards_tasks_duplicate_and_rollback_are_atomic() {
        let (mut state, root, guild_id, roles, receivers) = loop_state(false, false).await;
        let [mut leader_rx, _, _] = receivers;
        let role_id = roles[0].id;
        set_caravan_award(
            &mut state,
            &root,
            json!([
                [101, 7, 0],
                [104, 2, 0],
                [105, 3, 0],
                [106, 4, 0],
                [107, 5, 0],
                [601, 3, 0]
            ]),
        )
        .await;
        set_caravan_bag(&mut state, 1, role_id, stocked_items(30)).await;
        install_caravan_tasks(&mut state, 1, role_id).await;
        state
            .guild_caravan_show_at(1, &GuildCatShopShowReq {}.encode_to_vec(), LOOP_NOW)
            .await
            .unwrap();
        let show: GuildCatShopShowResp = read_caravan_msg(&mut leader_rx, MSG_GUILD_CARAVAN_SHOW);
        assert_eq!(show.result, 0);
        let version = show.day_version;

        // Pre-departure refresh settles the passive level target and persists it.
        assert_eq!(
            state
                .refresh_guild_caravan_tasks(1, role_id)
                .await
                .unwrap()
                .len(),
            1
        );
        let tasks = state.sessions[&1]
            .role
            .as_ref()
            .unwrap()
            .task_book
            .clone()
            .unwrap()
            .0;
        assert_eq!(tasks.infos[&710003].status, TASK_FINISH);
        let stored_bytes: Vec<u8> = state
            .roles
            .db()
            .read(move |conn| {
                Ok(
                    conn.query_row("SELECT task_book FROM role WHERE id=?1", [role_id], |row| {
                        row.get(0)
                    })?,
                )
            })
            .await
            .unwrap();
        let stored: DbTaskInfo =
            ro3_proto::romsg::DbTaskInfo::decode(stored_bytes.as_slice()).unwrap();
        assert_eq!(stored.infos[&710003].status, TASK_FINISH);

        let resources_before = state.guild_store.guild_resources(guild_id).await.unwrap();
        let items_before = state.sessions[&1].role.as_ref().unwrap().items.clone();
        let member_before = state
            .guild_caravan_store()
            .load_member(role_id)
            .await
            .unwrap()
            .unwrap();
        state.roles.db().write(move |conn| {
            conn.execute_batch("CREATE TRIGGER fail_special_guild BEFORE UPDATE ON guild BEGIN SELECT RAISE(FAIL, 'blocked guild'); END;")?;
            Ok(())
        }).await.unwrap();
        let body = GuildCatShopItemSubmitReq {
            sku_index: show.sku_data[0].index,
            day_version: version,
        }
        .encode_to_vec();
        state
            .guild_caravan_submit_at(1, &body, LOOP_NOW)
            .await
            .unwrap();
        assert_eq!(
            read_caravan_msg::<GuildCatShopItemSubmitResp>(
                &mut leader_rx,
                MSG_GUILD_CARAVAN_SUBMIT
            )
            .result,
            ERROR_UNKNOWN
        );
        assert_eq!(
            state.guild_store.guild_resources(guild_id).await.unwrap(),
            resources_before
        );
        assert_eq!(
            state.sessions[&1].role.as_ref().unwrap().items,
            items_before
        );
        assert_eq!(
            state
                .guild_caravan_store()
                .load_member(role_id)
                .await
                .unwrap()
                .unwrap(),
            member_before
        );
        state
            .roles
            .db()
            .write(move |conn| {
                conn.execute_batch("DROP TRIGGER fail_special_guild;")?;
                Ok(())
            })
            .await
            .unwrap();

        for sku in show.sku_data.iter().take(5) {
            let body = GuildCatShopItemSubmitReq {
                sku_index: sku.index,
                day_version: version,
            }
            .encode_to_vec();
            state
                .guild_caravan_submit_at(1, &body, LOOP_NOW)
                .await
                .unwrap();
            assert_eq!(
                read_caravan_msg::<GuildCatShopItemSubmitResp>(
                    &mut leader_rx,
                    MSG_GUILD_CARAVAN_SUBMIT
                )
                .result,
                0
            );
        }
        let live = state.sessions[&1].role.as_ref().unwrap();
        assert_eq!((live.row.exp, live.row.job_exp), (50, 20));
        assert!(live
            .currency
            .iter()
            .all(|(entry, _)| *entry != 101 && *entry != 104));
        assert!(live.currency.iter().all(|(_, amount)| *amount == 0));
        assert_eq!(
            state.guild_store.guild_resources(guild_id).await.unwrap(),
            (
                resources_before.0 + 10,
                resources_before.1 + 15,
                resources_before.2 + 25
            )
        );

        state
            .guild_caravan_depart_at(1, &GuildCatShopDepartReq {}.encode_to_vec(), LOOP_NOW)
            .await
            .unwrap();
        let departed: GuildCatShopDepartResp =
            read_caravan_msg(&mut leader_rx, MSG_GUILD_CARAVAN_DEPART);
        assert_eq!(departed.result, 0);
        let live = state.sessions[&1].role.as_ref().unwrap();
        assert_eq!((live.row.exp, live.row.job_exp), (60, 20));
        assert!(departed
            .award
            .unwrap()
            .rewards
            .iter()
            .all(|reward| ![100, 101].contains(&reward.item_entry)));
        let tasks = state.sessions[&1]
            .role
            .as_ref()
            .unwrap()
            .task_book
            .clone()
            .unwrap()
            .0;
        assert_eq!(tasks.infos[&710001].status, TASK_FINISH);
        assert_eq!(tasks.infos[&710002].complete_num, vec![1]);
        assert_eq!(tasks.infos[&710002].status, TASK_RUNNING);
        assert_eq!(
            state.guild_store.guild_resources(guild_id).await.unwrap(),
            (
                resources_before.0 + 12,
                resources_before.1 + 18,
                resources_before.2 + 30
            )
        );
        let row = state
            .guild_caravan_store()
            .load_member(role_id)
            .await
            .unwrap()
            .unwrap();
        let items = live.items.clone();
        state
            .guild_caravan_depart_at(1, &GuildCatShopDepartReq {}.encode_to_vec(), LOOP_NOW)
            .await
            .unwrap();
        assert_eq!(
            read_caravan_msg::<GuildCatShopDepartResp>(&mut leader_rx, MSG_GUILD_CARAVAN_DEPART)
                .result,
            ERROR_CARAVAN_LOAD_SHORT
        );
        assert_eq!(
            state
                .guild_caravan_store()
                .load_member(role_id)
                .await
                .unwrap()
                .unwrap(),
            row
        );
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().items, items);
        assert_eq!(
            state.sessions[&1]
                .role
                .as_ref()
                .unwrap()
                .task_book
                .clone()
                .unwrap()
                .0,
            tasks
        );
    }

    #[tokio::test]
    async fn loop_bound_pending_and_invalid_special_grants_fail_closed() {
        assert!(safe_caravan_grants(&[crate::awards::Grant {
            entry: 601,
            count: 1,
            bind: 1
        }])
        .is_err());
        assert!(safe_caravan_grants(&[crate::awards::Grant {
            entry: 104,
            count: 0,
            bind: 0
        }])
        .is_err());
        assert!(safe_caravan_grants(&[crate::awards::Grant {
            entry: 101,
            count: i64::from(i32::MAX) + 1,
            bind: 0
        }])
        .is_err());

        let (mut state, _root, guild_id, roles, _receivers) = loop_state(false, false).await;
        let role_id = roles[0].id;
        let config = CaravanConfig::from_data(state.world_data.data());
        let mut member = seeded_state(
            &config,
            role_id,
            guild_id,
            game_day_number(LOOP_NOW / 1_000, 0),
            0,
        );
        member.revision = 1;
        member.pending_awards.push(PendingAward {
            source_key: "bound-pending".into(),
            guild_id,
            guild_booked: true,
            grants: vec![PendingGrant {
                entry: 601,
                count: 1,
                bind_type: 1,
                expire_time_stamp: 0,
            }],
        });
        let store = state.guild_caravan_store();
        store
            .save_member(role_id, None, serde_json::to_vec(&member).unwrap(), 1)
            .await
            .unwrap();
        set_caravan_bag(&mut state, 1, role_id, Vec::new()).await;
        state.guild_caravan_login_pending(1).await;
        state.guild_caravan_login_pending(1).await;
        let row = store.load_member(role_id).await.unwrap().unwrap();
        assert_eq!(row.revision, 1);
        let persisted: CaravanMemberState = serde_json::from_slice(&row.state).unwrap();
        assert_eq!(persisted.pending_awards.len(), 1);
        assert!(state.sessions[&1].role.as_ref().unwrap().items.is_empty());
    }
}

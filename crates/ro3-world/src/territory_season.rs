//! Territory season clock, Battle Merit (glory) accumulation and season settlement/reward obligations.
//!
//! Upstream evidence followed (`reference-impl`, `main`, audited 2026-12-14):
//! - `Game/Territory/TerritoryWarsClock.cs`: `TerritoryWarStageConfig` +
//!   `TimeLimitConfig` resolution order (absolute Greenwich > server-open offset >
//!   season-stage reference > default), `PlayBook == 101` gating, `OpenContent`
//!   repeat cycle (`TerritoryWarPeriod`), stage round `(id - 1) / 8 + 1`, epoch
//!   key `seasonStart:playBook` with `:cycle` for repeat cycles, and
//!   "start inclusive, end exclusive" stage lookup.
//! - `Game/Activities/SeasonClock.cs` + `SeasonService.cs`: `MultiverseStage`
//!   stage times (3 = season start + offset, 5 = break + offset, 9 = referenced
//!   stage end + offset; 7 and 8 are upstream's inferred weekday/duration forms),
//!   `MultiverseMainStage` break length, and the playbook-101 stage clock.
//! - `Game/Territory/FactionWorldService.BattleGlory.cs`:
//!   `BattleGloryDan` summed rank thresholds, `BattleGloryKillDif` /
//!   `BattleGloryDeathDif` repeat decay, `BattleGloryPowerDif` scaling,
//!   `BattleGloryBase` per-map kill/assist/death base points,
//!   `PublicParamConfig.BattleGloryDailyLimit`, game-day counter reset,
//!   `GloryState` epoch archive/resume (`GlorySeasons`), rank rewards (83400
//!   validation/refusals) and the `AwardPlan` + role-state commit boundary.
//! - `Game/Territory/FactionWorldService.BattleGlorySeason.cs`:
//!   `WorldState.GlorySettle` pending seasons, standings ordered by points
//!   descending then role id ascending (positive points only), `MailConfig` 1090
//!   mail with `${1}` place, `SiegeSettlementHonorAward` rank range and
//!   `_kMultiverseArray` playbook filter, once-per-role/season delivery key
//!   `battle-merit-season:{epoch}:{role}`, and retry through the pending list.
//! - `Game/Territory/TerritoryWarsService.Seasons.cs`,
//!   `TerritoryWarsService.WorldTypes.cs`, `TerritoryWarsService.Results.cs`,
//!   `Accounts/Persistence/TerritoryPlans.cs`:
//!   epoch rollover archives the old ledger, restores a target season archive,
//!   and keeps old seasons queued for Battle Merit mail.
//! - Proto: `MG_SeasonPage.proto` (`BattleGloryRankRewardReq`/`Resp`),
//!   `MG_DB.proto` (`DBBattleGloryInfo`, `EBattleGloryRecordSource`),
//!   `MG_TerritoryWars.proto` (`TerritoryWarStageConfig` stage types, territory
//!   season/stage fields).
//! - Upstream tests: `BattleGloryRulesTests.cs`,
//!   `TerritoryWorldTests.BattleGlory.cs`, `TerritoryWarsTests.cs`
//!   (`CalendarUsesExportedAbsoluteWindowsAndSeasonOffsets`,
//!   `AutoBidRechecksOfficerRightsAndSeasonRefundsEscrowOnce`) and
//!   `OpenContentTests.cs` (`TerritoryWarsRepeatTheExportedBlockEveryCycle...`).
//!
//! The pure rules use copy-on-write callback boundaries: a failed callback keeps
//! the previous state byte-for-byte (including epoch/day rollover and counters).
//! The adapter below persists those PascalCase JSON blobs through
//! [`TerritorySeasonStore`], projects 5001/83400, and delivers season mail 1090
//! through MailService SourceKey idempotency. Corrupt/truncated state fails closed.
//! Point grants and 83400 rank rewards use one asynchronous SQLite writer job for
//! bag/currency, progression, territory state and the economy receipt, so a failed
//! reward cannot leave a claimed marker or points without its goods. Stable economy
//! source keys make retries idempotent.
//!
//! Leaderboard 2102 has a pure standings/page/query projection, a persisted
//! adapter helper and an explicitly invalidated process-local cache. The upstream
//! 60-second settlement retry delay is transient thread-local service state, not
//! part of the persisted season model.
//!
//! Combat adapters map already-qualified kill/death/assist meetings and derive
//! stable economy source keys from a caller-supplied globally unique combat event
//! id. Not modeled here: combat hit tracking, enforcement of the 10-second assist
//! window, the Micro RankService router wiring, and `TerritoryWarsService`
//! auction/ownership rollover. Season-mail attachment resolution accepts fixed,
//! unconditional, single-row AwardConfig grants only; unsupported reward rows remain queued.
//! Rank rewards support the existing AwardConfig resolver for default group rows;
//! playbook-overridden rows intentionally accept only the same fixed safe subset.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use ro3_data::{int, int_value, GameData};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::warn;

use crate::LoopState;

/// `TerritoryWarsService.WorldTypes.cs`: `GloryFunction`, `GloryCurrency`, `GlorySeasonMail`.
pub const GLORY_FUNCTION: i64 = 7205;
pub const GLORY_CURRENCY: i64 = 15;
pub const GLORY_SEASON_MAIL: i64 = 1090;
/// `TerritoryWarsService.WorldTypes.cs`: `GlorySync`, `GloryRankReward`.
pub const GLORY_SYNC_MESSAGE: u32 = 5001;
pub const GLORY_RANK_REWARD_MESSAGE: u32 = 83400;
/// `RankService.BattleGlory` / `enum_LeaderBoardType.BattleGlory`.
pub const GLORY_LEADERBOARD_ID: i64 = 2102;
/// `TerritoryWarsService.WorldTypes.cs`: `GloryAssistWindowMs` (adapter's hit map).
pub const GLORY_ASSIST_WINDOW_MS: i64 = 10_000;
/// `TerritoryWarsClock`: only playbook 101 qualifies for the territory stage clock.
pub const TERRITORY_PLAYBOOK: i32 = 101;
/// `TerritoryWarStageType.Off_Season_Type`.
pub const OFF_SEASON_STAGE_TYPE: i32 = 99;
/// `TerritoryWarsService.WorldTypes.cs` / `FactionWorldService.BattleGlorySeason.cs`.
pub const GLORY_SEASON_MAIL_TEMPLATE: i64 = 1090;
/// Default assistant/leaderboard values from `BattleGloryRules` (`BattleGloryPowerDif` / Repeat fallback).
pub const GLORY_COE_SCALE: i64 = 10_000;
/// Upstream `ErrorCodes` values used by the glory flow.
pub const ERROR_UNKNOWN: i32 = 24;
pub const ERROR_PARAMETER: i32 = 82;
pub const ERROR_FUNCTION_LOCKED: i32 = 2057;
pub const ERROR_REWARD_MISSING: i32 = 2061;
pub const ERROR_REWARD_CLAIMED: i32 = 2062;
pub const ERROR_NO_RANK_REWARD: i32 = 3900;

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerritoryClockError {
    InvalidStageTime { stage_id: i64, time_limit_id: i64 },
    MissingSeasonStage { stage_id: i64 },
    CrossPlaybookSeasonStage { stage_id: i64 },
    CyclicSeasonStage { stage_id: i64, end: bool },
    InvalidSeasonTimeSpec { stage_id: i64 },
    UnsupportedSeasonTimeKind { stage_id: i64, kind: i64 },
    InvalidSeasonStageInterval { stage_id: i64 },
    InvalidSeasonWeekday { stage_id: i64, weekday: i64 },
}

impl std::fmt::Display for TerritoryClockError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidStageTime {
                stage_id,
                time_limit_id,
            } => write!(
                f,
                "invalid territory stage {stage_id} time limit {time_limit_id}"
            ),
            Self::MissingSeasonStage { stage_id } => write!(f, "missing season stage {stage_id}"),
            Self::CrossPlaybookSeasonStage { stage_id } => {
                write!(f, "cross-playbook season stage reference {stage_id}")
            }
            Self::CyclicSeasonStage { stage_id, end } => write!(
                f,
                "cyclic season stage time {stage_id}/{}",
                if *end { "end" } else { "start" }
            ),
            Self::InvalidSeasonTimeSpec { stage_id } => {
                write!(f, "invalid season stage {stage_id} time spec")
            }
            Self::UnsupportedSeasonTimeKind { stage_id, kind } => {
                write!(f, "unsupported season time type {kind} on stage {stage_id}")
            }
            Self::InvalidSeasonStageInterval { stage_id } => {
                write!(f, "invalid season stage interval {stage_id}")
            }
            Self::InvalidSeasonWeekday { stage_id, weekday } => {
                write!(f, "invalid season weekday {weekday} on stage {stage_id}")
            }
        }
    }
}

impl std::error::Error for TerritoryClockError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeasonStateError {
    Json(String),
    Invalid(String),
    EpochMismatch { expected: String, actual: String },
}

impl std::fmt::Display for SeasonStateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Json(error) => write!(f, "invalid territory season state JSON: {error}"),
            Self::Invalid(reason) => write!(f, "invalid territory season state: {reason}"),
            Self::EpochMismatch { expected, actual } => {
                write!(
                    f,
                    "territory archive epoch mismatch: expected {expected}, got {actual}"
                )
            }
        }
    }
}

impl std::error::Error for SeasonStateError {}

impl From<serde_json::Error> for SeasonStateError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error.to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeasonSettlementError {
    State(SeasonStateError),
    MailFailed {
        epoch: String,
        obligation: SeasonMailObligation,
    },
}

impl std::fmt::Display for SeasonSettlementError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::State(error) => write!(f, "{error}"),
            Self::MailFailed { epoch, obligation } => write!(
                f,
                "Battle Merit season {epoch} mail to role {} failed",
                obligation.role_id
            ),
        }
    }
}

impl std::error::Error for SeasonSettlementError {}

impl From<SeasonStateError> for SeasonSettlementError {
    fn from(error: SeasonStateError) -> Self {
        Self::State(error)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GloryRewardBoundaryError {
    State(SeasonStateError),
    Storage(String),
    CasConflict,
    ReplayConflict(String),
}

impl std::fmt::Display for GloryRewardBoundaryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::State(error) => write!(f, "{error}"),
            Self::Storage(error) => write!(f, "Battle Merit reward storage failed: {error}"),
            Self::CasConflict => write!(f, "Battle Merit reward compare-and-swap conflict"),
            Self::ReplayConflict(error) => {
                write!(f, "Battle Merit reward replay conflict: {error}")
            }
        }
    }
}

impl std::error::Error for GloryRewardBoundaryError {}

impl From<SeasonStateError> for GloryRewardBoundaryError {
    fn from(error: SeasonStateError) -> Self {
        Self::State(error)
    }
}

impl From<ro3_db::DbError> for GloryRewardBoundaryError {
    fn from(error: ro3_db::DbError) -> Self {
        if let ro3_db::DbError::Commit(message) = &error {
            if message == "battle-merit-boundary:cas-conflict" {
                return Self::CasConflict;
            }
            if let Some(message) = message.strip_prefix("battle-merit-boundary:replay:") {
                return Self::ReplayConflict(message.to_string());
            }
        }
        Self::Storage(error.to_string())
    }
}

fn glory_boundary_to_db(error: GloryRewardBoundaryError) -> ro3_db::DbError {
    match error {
        GloryRewardBoundaryError::CasConflict => {
            ro3_db::DbError::Commit("battle-merit-boundary:cas-conflict".into())
        }
        GloryRewardBoundaryError::ReplayConflict(message) => {
            ro3_db::DbError::Commit(format!("battle-merit-boundary:replay:{message}"))
        }
        other => ro3_db::DbError::Commit(other.to_string()),
    }
}

impl From<rusqlite::Error> for GloryRewardBoundaryError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Storage(error.to_string())
    }
}

/// Callback result: `Missing` mirrors an upstream award-resolution rejection
/// (`RewardMissing`), `Failed` mirrors an unsuccessful `ApplyAwardAsync`
/// (`Unknown`). Both leave the state machine unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RewardApplyError {
    Missing,
    Failed,
}

fn invalid_state(reason: impl Into<String>) -> SeasonStateError {
    SeasonStateError::Invalid(reason.into())
}

// ---------------------------------------------------------------------------
// Season clock configuration and stage clock
// ---------------------------------------------------------------------------

/// `ServerOptions.OpenContentOptions` fields that affect the territory clock.
/// Defaults match upstream (`Enabled = false`, `TerritoryWarCycleDays = 14`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenContentOptions {
    pub enabled: bool,
    pub territory_war_cycle_days: i64,
}

impl Default for OpenContentOptions {
    fn default() -> Self {
        Self {
            enabled: false,
            territory_war_cycle_days: 14,
        }
    }
}

impl OpenContentOptions {
    /// `OpenContentOptions.TerritoryWarPeriod`: 0 keeps the exported absolute block.
    pub fn territory_war_period(&self) -> i64 {
        if self.enabled && self.territory_war_cycle_days > 0 {
            self.territory_war_cycle_days.saturating_mul(86_400)
        } else {
            0
        }
    }
}

/// One resolved `MultiverseStage` interval (`SeasonTimeInfoNotify.StageTimeInfo`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeasonStageTime {
    pub stage_id: i64,
    pub start_time: i64,
    pub end_time: i64,
}

/// `TerritoryWarsClock.Stage`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerritoryStage {
    pub id: i64,
    pub stage_type: i32,
    pub round: i64,
    pub result_rule: i64,
    pub start_time: i64,
    pub end_time: i64,
}

impl TerritoryStage {
    fn off_season() -> Self {
        Self {
            id: 0,
            stage_type: OFF_SEASON_STAGE_TYPE,
            round: 0,
            result_rule: 0,
            start_time: 0,
            end_time: 0,
        }
    }
}

fn sorted_table_rows<'a>(data: &'a GameData, table: &str) -> Vec<(&'a str, &'a Value)> {
    let mut rows = data
        .table(table)
        .iter()
        .map(|(key, value)| (key.as_str(), value))
        .collect::<Vec<_>>();
    rows.sort_by(|a, b| match (a.0.parse::<i64>(), b.0.parse::<i64>()) {
        (Ok(left), Ok(right)) => left.cmp(&right),
        _ => a.0.cmp(b.0),
    });
    rows
}

fn number_i64(value: &Value) -> Option<i64> {
    ro3_data::number(value).map(|number| number as i64)
}

/// `SeasonClock.BreakTime`: `StartTime + 86400 * MultiverseMainStage[season=1,start=1]._iMainStageLength`
/// (`FirstOrDefault`, 0 when absent).
pub fn season_break_time(data: &GameData, season_start: i64) -> i64 {
    let length = sorted_table_rows(data, "MultiverseMainStage")
        .into_iter()
        .find(|(_, row)| int(row, "_iSeasonNum") == 1 && int(row, "_iStartTime") == 1)
        .map(|(_, row)| int(row, "_iMainStageLength"))
        .unwrap_or(0);
    season_start.saturating_add(length.saturating_mul(86_400))
}

fn weekday_at_or_after(timestamp: i64, weekday: i64, utc_offset_seconds: i64) -> Option<i64> {
    if !(1..=7).contains(&weekday) {
        return None;
    }
    let local = timestamp.checked_add(utc_offset_seconds)?;
    let local_day = local.div_euclid(86_400);
    // 1970-01-01 was Thursday (4), Monday = 1.
    let current = (local_day + 3).rem_euclid(7) + 1;
    let days = (weekday - current).rem_euclid(7);
    Some(timestamp.saturating_add(days.saturating_mul(86_400)))
}

struct SeasonTimeResolver<'a> {
    rows: BTreeMap<i64, &'a Value>,
    season_start: i64,
    break_time: i64,
    playbook: i32,
    utc_offset_seconds: i64,
    resolved: BTreeMap<(i64, bool), i64>,
    visiting: BTreeSet<(i64, bool)>,
}

impl<'a> SeasonTimeResolver<'a> {
    fn resolve(&mut self, stage: i64, end: bool) -> Result<i64, TerritoryClockError> {
        if self.visiting.contains(&(stage, end)) {
            return Err(TerritoryClockError::CyclicSeasonStage {
                stage_id: stage,
                end,
            });
        }
        if let Some(value) = self.resolved.get(&(stage, end)) {
            return Ok(*value);
        }
        let row = *self
            .rows
            .get(&stage)
            .ok_or(TerritoryClockError::MissingSeasonStage { stage_id: stage })?;
        if int(row, "_iMultiverseID") != i64::from(self.playbook) {
            return Err(TerritoryClockError::CrossPlaybookSeasonStage { stage_id: stage });
        }
        let field = if end { "_iEndTime" } else { "_iOpenTime" };
        let spec = row
            .get(field)
            .and_then(Value::as_array)
            .ok_or(TerritoryClockError::InvalidSeasonTimeSpec { stage_id: stage })?;
        let spec = spec
            .iter()
            .map(|value| int_value(value).unwrap_or(0))
            .collect::<Vec<_>>();
        self.visiting.insert((stage, end));
        let value = match spec.as_slice() {
            [3, offset] => self.season_start.saturating_add(*offset),
            [5, offset] => self.break_time.saturating_add(*offset),
            [7, referenced, duration, weekday] => {
                let base = self.resolve(*referenced, false)?.saturating_add(*duration);
                weekday_at_or_after(base, *weekday, self.utc_offset_seconds).ok_or(
                    TerritoryClockError::InvalidSeasonWeekday {
                        stage_id: stage,
                        weekday: *weekday,
                    },
                )?
            }
            [8, referenced, duration] => {
                self.resolve(*referenced, false)?.saturating_add(*duration)
            }
            [9, referenced, duration] => self.resolve(*referenced, true)?.saturating_add(*duration),
            [kind, ..] => {
                return Err(TerritoryClockError::UnsupportedSeasonTimeKind {
                    stage_id: stage,
                    kind: *kind,
                });
            }
            [] => return Err(TerritoryClockError::InvalidSeasonTimeSpec { stage_id: stage }),
        };
        self.visiting.remove(&(stage, end));
        self.resolved.insert((stage, end), value);
        Ok(value)
    }
}

/// Parses `MultiverseStage` times for playbook 101 exactly as `SeasonClock` resolves them.
/// `utc_offset_seconds` stands in for the realm zone on upstream's inferred type-7 weekday form.
pub fn parse_season_stage_times(
    data: &GameData,
    season_start: i64,
    playbook: i32,
    break_time: i64,
    utc_offset_seconds: i64,
) -> Result<Vec<SeasonStageTime>, TerritoryClockError> {
    if playbook != TERRITORY_PLAYBOOK {
        return Ok(Vec::new());
    }
    let mut row_entries = sorted_table_rows(data, "MultiverseStage")
        .into_iter()
        .filter_map(|(key, row)| key.parse::<i64>().ok().map(|id| (id, row)))
        .collect::<Vec<_>>();
    row_entries.sort_by(|a, b| {
        int(a.1, "_iPlace")
            .cmp(&int(b.1, "_iPlace"))
            .then(a.0.cmp(&b.0))
    });
    let rows = row_entries
        .iter()
        .map(|(id, row)| (*id, *row))
        .collect::<BTreeMap<_, _>>();
    let mut resolver = SeasonTimeResolver {
        rows,
        season_start,
        break_time,
        playbook,
        utc_offset_seconds,
        resolved: BTreeMap::new(),
        visiting: BTreeSet::new(),
    };
    let mut stages = Vec::new();
    for (id, row) in row_entries {
        if int(row, "_iMultiverseID") != i64::from(playbook) {
            continue;
        }
        let start = resolver.resolve(id, false)?;
        let end = resolver.resolve(id, true)?;
        if end <= start {
            return Err(TerritoryClockError::InvalidSeasonStageInterval { stage_id: id });
        }
        stages.push(SeasonStageTime {
            stage_id: id,
            start_time: start,
            end_time: end,
        });
    }
    Ok(stages)
}

/// `TerritoryWarsClock.Resolve(TimeLimitConfig row, end)` precedence:
/// Greenwich absolute > server-open offset > `_iSeason{Start|End}StageInfo`
/// (`"edge|stage"` with edge 1 = start, 2 = end; stage 0 = earliest, -1 = last)
/// > `end ? i64::MAX : season_start`.
pub fn resolve_territory_time_limit_row(
    row: &Value,
    end: bool,
    season_start: i64,
    season_stage_times: &[SeasonStageTime],
) -> i64 {
    let side = if end { "End" } else { "Start" };
    let absolute = int(row, &format!("_iGreenWich{side}"));
    if absolute > 0 {
        return absolute;
    }
    let server_open = int(row, &format!("_iServerOpen{side}"));
    if server_open > 0 {
        return season_start.saturating_add(server_open);
    }
    let info_field = format!("_iSeason{side}StageInfo");
    if let Some(spec) = row.get(&info_field).and_then(Value::as_str) {
        let parts = spec.split('|').collect::<Vec<_>>();
        if parts.len() == 2 {
            if let (Ok(edge), Ok(stage)) = (
                parts[0].trim().parse::<i32>(),
                parts[1].trim().parse::<i64>(),
            ) {
                if matches!(edge, 1 | 2) {
                    let mut times = season_stage_times.to_vec();
                    times.sort_by(|a, b| {
                        a.start_time
                            .cmp(&b.start_time)
                            .then(a.stage_id.cmp(&b.stage_id))
                    });
                    let chosen = if stage == 0 {
                        times.first().copied()
                    } else if stage == -1 {
                        times.last().copied()
                    } else {
                        times.iter().copied().find(|item| item.stage_id == stage)
                    };
                    if let Some(chosen) = chosen {
                        let base = if edge == 1 {
                            chosen.start_time
                        } else {
                            chosen.end_time
                        };
                        let extra = int(row, &format!("_iSeason{side}StateInfoTime"));
                        return base.saturating_add(extra);
                    }
                }
            }
        }
    }
    if end {
        i64::MAX
    } else {
        season_start
    }
}

/// Pure `TerritoryWarsClock`: exported stage block, repeat cycle, epoch key and
/// stage lookup. All methods take `now`/`cycle` explicitly instead of reading a
/// clock or mutable `_builtCycle` cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerritorySeasonClock {
    season_start: i64,
    playbook: i32,
    season_stage_times: Vec<SeasonStageTime>,
    base_stages: Vec<TerritoryStage>,
    period: i64,
}

impl TerritorySeasonClock {
    /// Builds the clock from client tables. `SeasonService` only exposes stage
    /// times for playbook 101; other playbooks still build the exported block
    /// (upstream `Cycle` accesses it), while stage lookup returns off-season.
    pub fn from_data(
        data: &GameData,
        season_start: i64,
        playbook: i32,
        utc_offset_seconds: i64,
        open_content: OpenContentOptions,
    ) -> Result<Self, TerritoryClockError> {
        let break_time = season_break_time(data, season_start);
        let season_stage_times =
            parse_season_stage_times(data, season_start, playbook, break_time, utc_offset_seconds)?;
        Self::from_data_with_stage_times(
            data,
            season_start,
            playbook,
            season_stage_times,
            open_content,
        )
    }

    /// Same as [`Self::from_data`] but with an explicit resolved season-stage clock
    /// (useful when the adapter already owns `SeasonService.Times()`).
    pub fn from_data_with_stage_times(
        data: &GameData,
        season_start: i64,
        playbook: i32,
        season_stage_times: Vec<SeasonStageTime>,
        open_content: OpenContentOptions,
    ) -> Result<Self, TerritoryClockError> {
        let mut stage_rows = sorted_table_rows(data, "TerritoryWarStageConfig")
            .into_iter()
            .map(|(key, row)| (int(row, "_iStageID"), key, row))
            .collect::<Vec<_>>();
        stage_rows.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(b.1)));
        let time_limits = sorted_table_rows(data, "TimeLimitConfig");
        let mut base_stages = Vec::new();
        for (id, _, row) in stage_rows {
            let limit_id = int(row, "_iTimeLimitID");
            let stage_type = int(row, "_iStageType") as i32;
            let result_rule = int(row, "_iResultRule");
            let round = (id - 1) / 8 + 1;
            for (_, window) in &time_limits {
                if int(window, "_iTimeLimitId") != limit_id {
                    continue;
                }
                let start = resolve_territory_time_limit_row(
                    window,
                    false,
                    season_start,
                    &season_stage_times,
                );
                let end = resolve_territory_time_limit_row(
                    window,
                    true,
                    season_start,
                    &season_stage_times,
                );
                if start <= 0 || end <= start {
                    return Err(TerritoryClockError::InvalidStageTime {
                        stage_id: id,
                        time_limit_id: limit_id,
                    });
                }
                base_stages.push(TerritoryStage {
                    id,
                    stage_type,
                    round,
                    result_rule,
                    start_time: start,
                    end_time: end,
                });
            }
        }
        base_stages.sort_by(|a, b| a.start_time.cmp(&b.start_time).then(a.id.cmp(&b.id)));
        Ok(Self {
            season_start,
            playbook,
            season_stage_times,
            base_stages,
            period: open_content.territory_war_period(),
        })
    }

    pub fn season_start(&self) -> i64 {
        self.season_start
    }

    pub fn playbook(&self) -> i32 {
        self.playbook
    }

    pub fn season_stage_times(&self) -> &[SeasonStageTime] {
        &self.season_stage_times
    }

    /// Exported (unshifted) stage block, sorted by start then id.
    pub fn base_stages(&self) -> &[TerritoryStage] {
        &self.base_stages
    }

    /// `TerritoryWarsClock.Cycle`: 0 for the exported block; under OpenContent the
    /// repeat running now or the next one once a block ended.
    pub fn cycle_at(&self, now: i64) -> i64 {
        if self.period <= 0 || self.base_stages.is_empty() {
            return 0;
        }
        let first = self.base_stages[0].start_time;
        let last_end = self
            .base_stages
            .iter()
            .map(|stage| stage.end_time)
            .max()
            .unwrap_or(first);
        let span = last_end.saturating_sub(first);
        if now < first.saturating_add(span) {
            return 0;
        }
        let cycle = (now - first) / self.period;
        if now
            < first
                .saturating_add(cycle.saturating_mul(self.period))
                .saturating_add(span)
        {
            cycle
        } else {
            cycle.saturating_add(1)
        }
    }

    /// The exported block shifted by `cycle * TerritoryWarPeriod`.
    pub fn stages_for_cycle(&self, cycle: i64) -> Vec<TerritoryStage> {
        let shift = cycle.saturating_mul(self.period);
        self.base_stages
            .iter()
            .map(|stage| TerritoryStage {
                start_time: stage.start_time.saturating_add(shift),
                end_time: stage.end_time.saturating_add(shift),
                ..*stage
            })
            .collect()
    }

    pub fn stages_at(&self, now: i64) -> Vec<TerritoryStage> {
        self.stages_for_cycle(self.cycle_at(now))
    }

    /// `TerritoryWarsClock.EpochOf`: `"season:playbook"` or `"season:playbook:cycle"`.
    pub fn epoch_of(season_start: i64, playbook: i32, cycle: i64) -> String {
        if cycle > 0 {
            format!("{season_start}:{playbook}:{cycle}")
        } else {
            format!("{season_start}:{playbook}")
        }
    }

    pub fn epoch_for_cycle(&self, cycle: i64) -> String {
        Self::epoch_of(self.season_start, self.playbook, cycle)
    }

    pub fn epoch_at(&self, now: i64) -> String {
        self.epoch_for_cycle(self.cycle_at(now))
    }

    /// `TerritoryWarsClock.At` at a caller-supplied cycle (upstream caches the
    /// cycle from its clock's `Now` in `Stages`).
    pub fn stage_at(&self, seconds: i64, cycle: i64) -> TerritoryStage {
        if self.playbook != TERRITORY_PLAYBOOK || self.base_stages.is_empty() {
            return TerritoryStage::off_season();
        }
        let stages = self.stages_for_cycle(cycle);
        if let Some(current) = stages
            .iter()
            .rev()
            .find(|stage| seconds >= stage.start_time && seconds < stage.end_time)
        {
            return *current;
        }
        let prior = stages
            .iter()
            .rev()
            .find(|stage| seconds >= stage.start_time);
        let next = stages.iter().find(|stage| seconds < stage.start_time);
        let stage_type = if next.is_none() {
            OFF_SEASON_STAGE_TYPE
        } else {
            0
        };
        TerritoryStage {
            id: 0,
            stage_type,
            round: prior
                .map(|stage| stage.round)
                .or_else(|| next.map(|stage| stage.round))
                .unwrap_or(0),
            result_rule: 0,
            start_time: prior
                .map(|stage| stage.end_time)
                .unwrap_or(self.season_start),
            end_time: next.map(|stage| stage.start_time).unwrap_or_else(|| {
                stages
                    .last()
                    .map(|stage| stage.end_time)
                    .unwrap_or(self.season_start)
            }),
        }
    }

    /// `TerritoryWarsClock.Current` / `At(Now)` with the caller's `now`.
    pub fn current(&self, now: i64) -> TerritoryStage {
        self.stage_at(now, self.cycle_at(now))
    }

    /// `TerritoryWarsClock.RoundStage(round, types)` for an explicit cycle.
    pub fn round_stage_for_cycle(
        &self,
        cycle: i64,
        round: i64,
        types: &[i32],
    ) -> Option<TerritoryStage> {
        self.stages_for_cycle(cycle)
            .into_iter()
            .find(|stage| stage.round == round && types.contains(&stage.stage_type))
    }

    pub fn round_stage(&self, now: i64, round: i64, types: &[i32]) -> Option<TerritoryStage> {
        self.round_stage_for_cycle(self.cycle_at(now), round, types)
    }
}

// ---------------------------------------------------------------------------
// Battle Merit (glory) configuration
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum GloryKind {
    Kill = 1,
    Assist = 2,
    Death = 3,
}

impl GloryKind {
    pub fn from_i32(value: i32) -> Option<Self> {
        match value {
            1 => Some(Self::Kill),
            2 => Some(Self::Assist),
            3 => Some(Self::Death),
            _ => None,
        }
    }

    pub fn as_i32(self) -> i32 {
        self as i32
    }

    /// `GloryState.Counts` key `"{(int)kind}:{other}"`.
    pub fn count_key(self, other_role: i64) -> String {
        format!("{}:{other_role}", self.as_i32())
    }
}

/// `BattleGloryDan` row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BattleGloryRank {
    pub id: i64,
    pub glory_condition: i64,
    pub normal_reward_group: i64,
    pub rank_condition: i64,
}

/// `BattleGloryKillDif` / `BattleGloryDeathDif` row (`_iCount`, `_iCoe`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BattleGloryRepeat {
    pub count: i64,
    pub coe: i64,
}

/// `BattleGloryPowerDif` row (`_iBattle`, `_iCoe`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BattleGloryPowerDiff {
    pub battle: i64,
    pub coe: i64,
}

/// `BattleGloryBase` row (`_iKillBase`, `_iAssistBase`, `_iDeathBase`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BattleGloryMapBase {
    pub kill_base: i64,
    pub assist_base: i64,
    pub death_base: i64,
}

impl BattleGloryMapBase {
    pub fn base_points(&self, kind: GloryKind) -> i64 {
        match kind {
            GloryKind::Kill => self.kill_base,
            GloryKind::Assist => self.assist_base,
            GloryKind::Death => self.death_base,
        }
    }

    pub fn event(
        &self,
        kind: GloryKind,
        other_role: i64,
        power_difference: Option<i64>,
    ) -> GloryEvent {
        GloryEvent {
            kind,
            other_role,
            base_points: self.base_points(kind),
            power_difference,
        }
    }
}

/// The one meeting input `AwardGloryAsync` receives from the combat path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GloryEvent {
    pub kind: GloryKind,
    pub other_role: i64,
    pub base_points: i64,
    pub power_difference: Option<i64>,
}

/// Parsed Battle Merit rules (`BattleGloryRules`) plus map bases and daily limit.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BattleGloryConfig {
    pub ranks: Vec<BattleGloryRank>,
    pub kill_dif: Vec<BattleGloryRepeat>,
    pub death_dif: Vec<BattleGloryRepeat>,
    pub power_dif: Vec<BattleGloryPowerDiff>,
    pub maps: BTreeMap<i64, BattleGloryMapBase>,
    pub daily_limit: i64,
}

impl BattleGloryConfig {
    pub fn from_data(data: &GameData) -> Self {
        let mut ranks = sorted_table_rows(data, "BattleGloryDan")
            .into_iter()
            .map(|(_, row)| BattleGloryRank {
                id: int(row, "_iID"),
                glory_condition: int(row, "_iGloryCondition"),
                normal_reward_group: int(row, "_iNormalRewardGroup"),
                rank_condition: int(row, "_iRankCondition"),
            })
            .collect::<Vec<_>>();
        ranks.sort_by_key(|rank| rank.id);

        let mut kill_dif = sorted_table_rows(data, "BattleGloryKillDif")
            .into_iter()
            .map(|(_, row)| BattleGloryRepeat {
                count: int(row, "_iCount"),
                coe: int(row, "_iCoe"),
            })
            .collect::<Vec<_>>();
        kill_dif.sort_by_key(|row| row.count);

        let mut death_dif = sorted_table_rows(data, "BattleGloryDeathDif")
            .into_iter()
            .map(|(_, row)| BattleGloryRepeat {
                count: int(row, "_iCount"),
                coe: int(row, "_iCoe"),
            })
            .collect::<Vec<_>>();
        death_dif.sort_by_key(|row| row.count);

        let power_dif = sorted_table_rows(data, "BattleGloryPowerDif")
            .into_iter()
            .map(|(_, row)| BattleGloryPowerDiff {
                battle: int(row, "_iBattle"),
                coe: int(row, "_iCoe"),
            })
            .collect::<Vec<_>>();

        let mut maps = BTreeMap::new();
        for (key, row) in sorted_table_rows(data, "BattleGloryBase") {
            let Ok(map_id) = key.parse::<i64>() else {
                continue;
            };
            maps.insert(
                map_id,
                BattleGloryMapBase {
                    kill_base: int(row, "_iKillBase"),
                    assist_base: int(row, "_iAssistBase"),
                    death_base: int(row, "_iDeathBase"),
                },
            );
        }

        let daily_limit = data
            .table("PublicParamConfig")
            .get("BattleGloryDailyLimit")
            .and_then(int_value)
            .unwrap_or(0);

        Self {
            ranks,
            kill_dif,
            death_dif,
            power_dif,
            maps,
            daily_limit,
        }
    }

    pub fn map_base(&self, scene_entry: i64) -> Option<BattleGloryMapBase> {
        self.maps.get(&scene_entry).copied()
    }

    pub fn rank_row(&self, level: i64) -> Option<&BattleGloryRank> {
        self.ranks.iter().find(|row| row.id == level)
    }

    /// `BattleGloryRules.RankFor`: highest points rank whose summed conditions of
    /// the ranks below it are reached (`_iRankCondition` rows are not points ranks).
    pub fn rank_for(&self, points: i64) -> i64 {
        let mut rank = 1;
        let mut needed = 0_i64;
        for dan in self.ranks.iter().filter(|row| row.rank_condition == 0) {
            if dan.id > 1 {
                if needed > points {
                    break;
                }
                rank = dan.id;
            }
            needed = needed.saturating_add(dan.glory_condition);
        }
        rank
    }

    /// `BattleGloryRules.PowerCoe`: the row with the largest threshold reached on
    /// the difference's side; no row => unscaled (10000).
    pub fn power_coe(&self, difference: i64) -> i64 {
        let mut best: Option<(i64, i64)> = None;
        for row in &self.power_dif {
            let matched = if difference >= 0 {
                row.battle > 0 && row.battle <= difference
            } else {
                row.battle < 0 && row.battle >= difference
            };
            if !matched {
                continue;
            }
            let threshold = row.battle.abs();
            if best.is_none_or(|(best_threshold, _)| threshold > best_threshold) {
                best = Some((threshold, row.coe));
            }
        }
        best.map(|(_, coe)| coe).unwrap_or(GLORY_COE_SCALE)
    }

    /// `BattleGloryRules.Points`: base, repeat table, then power-gap scale; each
    /// scale division truncates by 10000. Death ignores the power difference.
    pub fn points(
        &self,
        kind: GloryKind,
        base_points: i64,
        count: i64,
        power_difference: Option<i64>,
    ) -> i64 {
        let rows = match kind {
            GloryKind::Death => &self.death_dif,
            GloryKind::Kill | GloryKind::Assist => &self.kill_dif,
        };
        let repeat = rows
            .iter()
            .rev()
            .find(|row| row.count <= count)
            .map_or(GLORY_COE_SCALE, |row| row.coe);
        let points = base_points.saturating_mul(repeat) / GLORY_COE_SCALE;
        match power_difference {
            Some(difference) => points.saturating_mul(self.power_coe(difference)) / GLORY_COE_SCALE,
            None => points,
        }
    }

    /// `BattleGloryRules.Cap`: a limit of 0 (missing PublicParam row) caps nothing.
    pub fn cap(&self, points: i64, day_gain: i64) -> i64 {
        Self::cap_with_limit(points, day_gain, self.daily_limit)
    }

    pub fn cap_with_limit(points: i64, day_gain: i64, limit: i64) -> i64 {
        if limit > 0 {
            points.clamp(0, limit.saturating_sub(day_gain).max(0))
        } else {
            points.max(0)
        }
    }

    /// `BattleGloryRules.ClaimError`.
    pub fn claim_error(&self, level: i64, glory: &BattleGloryState, function_open: bool) -> i32 {
        if !function_open {
            return ERROR_FUNCTION_LOCKED;
        }
        let Some(row) = self.rank_row(level) else {
            return ERROR_REWARD_MISSING;
        };
        if row.normal_reward_group <= 0 || row.rank_condition != 0 {
            return ERROR_REWARD_MISSING;
        }
        if glory.claimed.contains(&level) {
            return ERROR_REWARD_CLAIMED;
        }
        if glory.rank < level {
            return ERROR_NO_RANK_REWARD;
        }
        0
    }

    fn champion(&self) -> Option<&BattleGloryRank> {
        self.ranks.iter().find(|row| row.rank_condition > 0)
    }

    fn top_points_rank(&self) -> i64 {
        self.ranks
            .iter()
            .filter(|row| row.rank_condition == 0)
            .map(|row| row.id)
            .max()
            .unwrap_or(1)
    }

    /// Upstream inferred rule: the champion row stands above the highest points rank.
    pub fn champion_possible(&self, points_rank: i64) -> bool {
        self.champion().is_some() && points_rank >= self.top_points_rank()
    }

    /// `BattleGloryRules.IsChampion` (5001 `isSpecialRank`).
    pub fn is_champion(&self, points_rank: i64, board_place: i32) -> bool {
        let Some(champion) = self.champion() else {
            return false;
        };
        self.champion_possible(points_rank)
            && board_place > 0
            && i64::from(board_place) <= champion.rank_condition
    }
}

// ---------------------------------------------------------------------------
// Combat meeting adapters
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GloryCombatError {
    InvalidEventId,
    InvalidScene(i64),
    InvalidRole(i64),
    SameRole,
    MissingMapBase(i64),
    DuplicateAssist(i64),
    AssistIsParticipant(i64),
}

impl std::fmt::Display for GloryCombatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidEventId => write!(f, "invalid Battle Merit combat event id"),
            Self::InvalidScene(scene) => write!(f, "invalid Battle Merit scene {scene}"),
            Self::InvalidRole(role) => write!(f, "invalid Battle Merit combat role {role}"),
            Self::SameRole => write!(f, "Battle Merit combat roles must be distinct"),
            Self::MissingMapBase(scene) => {
                write!(f, "missing BattleGloryBase row for scene {scene}")
            }
            Self::DuplicateAssist(role) => write!(f, "duplicate Battle Merit assist role {role}"),
            Self::AssistIsParticipant(role) => {
                write!(
                    f,
                    "Battle Merit assist role {role} is already a kill participant"
                )
            }
        }
    }
}

impl std::error::Error for GloryCombatError {}

/// One already-qualified assist. The combat runtime owns hit tracking and the
/// `GLORY_ASSIST_WINDOW_MS` eligibility decision; this adapter does not invent it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GloryAssistMeeting {
    pub role_id: i64,
    pub power_difference: Option<i64>,
}

/// A territory kill and its qualified assists. `event_id` must be globally unique
/// for the persisted database and stable across retries of the same combat event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerritoryGloryCombatEvent {
    pub event_id: i64,
    pub scene_entry: i64,
    pub killer_role_id: i64,
    pub victim_role_id: i64,
    /// Exact killer-minus-victim power difference supplied by combat. Death ignores it.
    pub killer_power_difference: Option<i64>,
    pub assists: Vec<GloryAssistMeeting>,
}

/// One role's mapped meeting and the stable source key used by the atomic writer.
/// Fields are private so callers cannot bypass `BattleGloryBase` and inject a
/// point value; use [`map_glory_combat_award`] or
/// [`TerritoryGloryCombatEvent::awards`] to construct one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GloryCombatAward {
    event_id: i64,
    role_id: i64,
    event: GloryEvent,
}

impl GloryCombatAward {
    pub fn event_id(&self) -> i64 {
        self.event_id
    }

    pub fn role_id(&self) -> i64 {
        self.role_id
    }

    pub fn event(&self) -> GloryEvent {
        self.event
    }

    pub fn request_key(&self) -> String {
        glory_combat_request_key(self.event_id, self.event.kind, self.role_id)
    }
}

/// `battle-merit-combat:{event}:{kind}:{role}`. Numeric fields cannot collide
/// through delimiter escaping; reusing an event id with different semantics is
/// rejected by the economy receipt fingerprint instead of being awarded again.
pub fn glory_combat_request_key(event_id: i64, kind: GloryKind, role_id: i64) -> String {
    format!(
        "battle-merit-combat:{}:{}:{role_id}",
        event_id,
        kind.as_i32()
    )
}

/// Maps one kill/death/assist meeting through `BattleGloryBase`. No point value
/// or assist window is inferred here.
pub fn map_glory_combat_award(
    config: &BattleGloryConfig,
    event_id: i64,
    scene_entry: i64,
    role_id: i64,
    other_role: i64,
    kind: GloryKind,
    power_difference: Option<i64>,
) -> Result<GloryCombatAward, GloryCombatError> {
    if event_id <= 0 {
        return Err(GloryCombatError::InvalidEventId);
    }
    if scene_entry <= 0 {
        return Err(GloryCombatError::InvalidScene(scene_entry));
    }
    if role_id <= 0 {
        return Err(GloryCombatError::InvalidRole(role_id));
    }
    if other_role <= 0 {
        return Err(GloryCombatError::InvalidRole(other_role));
    }
    if role_id == other_role {
        return Err(GloryCombatError::SameRole);
    }
    let base = config
        .map_base(scene_entry)
        .ok_or(GloryCombatError::MissingMapBase(scene_entry))?;
    Ok(GloryCombatAward {
        event_id,
        role_id,
        event: base.event(
            kind,
            other_role,
            if kind == GloryKind::Death {
                None
            } else {
                power_difference
            },
        ),
    })
}

impl TerritoryGloryCombatEvent {
    /// Maps the killer's kill, the victim's death, then each qualified assist in
    /// caller order. Duplicate/invalid assistants fail the whole mapping before
    /// any asynchronous award is attempted.
    pub fn awards(
        &self,
        config: &BattleGloryConfig,
    ) -> Result<Vec<GloryCombatAward>, GloryCombatError> {
        if self.assists.iter().any(|assist| assist.role_id <= 0) {
            let invalid = self
                .assists
                .iter()
                .find(|assist| assist.role_id <= 0)
                .map(|assist| assist.role_id)
                .expect("checked above");
            return Err(GloryCombatError::InvalidRole(invalid));
        }
        let mut seen = BTreeSet::new();
        for assist in &self.assists {
            if assist.role_id == self.killer_role_id || assist.role_id == self.victim_role_id {
                return Err(GloryCombatError::AssistIsParticipant(assist.role_id));
            }
            if !seen.insert(assist.role_id) {
                return Err(GloryCombatError::DuplicateAssist(assist.role_id));
            }
        }
        let mut awards = Vec::with_capacity(self.assists.len() + 2);
        awards.push(map_glory_combat_award(
            config,
            self.event_id,
            self.scene_entry,
            self.killer_role_id,
            self.victim_role_id,
            GloryKind::Kill,
            self.killer_power_difference,
        )?);
        awards.push(map_glory_combat_award(
            config,
            self.event_id,
            self.scene_entry,
            self.victim_role_id,
            self.killer_role_id,
            GloryKind::Death,
            None,
        )?);
        for assist in &self.assists {
            awards.push(map_glory_combat_award(
                config,
                self.event_id,
                self.scene_entry,
                assist.role_id,
                self.victim_role_id,
                GloryKind::Assist,
                assist.power_difference,
            )?);
        }
        Ok(awards)
    }
}

// ---------------------------------------------------------------------------
// Battle Merit state (upstream GloryState / RoleState.Glory subset)
// ---------------------------------------------------------------------------

/// `TerritoryWarsService.GloryState` (PascalCase JSON).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct BattleGloryState {
    pub epoch: String,
    pub points: i64,
    pub rank: i64,
    pub claimed: BTreeSet<i64>,
    pub day: i64,
    pub day_gain: i64,
    /// Today's meetings per `"kind:other role"` (`KillDif` / `DeathDif` count).
    pub counts: BTreeMap<String, i64>,
}

impl Default for BattleGloryState {
    fn default() -> Self {
        Self {
            epoch: String::new(),
            points: 0,
            rank: 1,
            claimed: BTreeSet::new(),
            day: 0,
            day_gain: 0,
            counts: BTreeMap::new(),
        }
    }
}

impl BattleGloryState {
    pub fn new(epoch: impl Into<String>) -> Self {
        Self {
            epoch: epoch.into(),
            ..Self::default()
        }
    }

    fn validate(&self) -> Result<(), SeasonStateError> {
        if self.points < 0 {
            return Err(invalid_state("negative Battle Merit points"));
        }
        if self.rank < 1 {
            return Err(invalid_state("Battle Merit rank below 1"));
        }
        if self.day_gain < 0 {
            return Err(invalid_state("negative Battle Merit day gain"));
        }
        if self.claimed.iter().any(|level| *level <= 0) {
            return Err(invalid_state("invalid Battle Merit claimed rank"));
        }
        for (key, count) in &self.counts {
            if *count < 0 {
                return Err(invalid_state("negative Battle Merit meeting count"));
            }
            let Some((kind, other)) = key.split_once(':') else {
                return Err(invalid_state("malformed Battle Merit meeting key"));
            };
            let Ok(kind) = kind.parse::<i32>() else {
                return Err(invalid_state("malformed Battle Merit meeting kind"));
            };
            if !matches!(kind, 1..=3) {
                return Err(invalid_state("unknown Battle Merit meeting kind"));
            }
            let Ok(other) = other.parse::<i64>() else {
                return Err(invalid_state("malformed Battle Merit meeting target"));
            };
            if other < 0 {
                return Err(invalid_state("negative Battle Merit meeting target"));
            }
        }
        Ok(())
    }
}

/// Glory slice of upstream `TerritoryWarsService.RoleState`: `Epoch`, `Glory`,
/// `GlorySeasons`. Unknown fields of a full RoleState blob are ignored by serde.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct GloryRoleState {
    pub epoch: String,
    pub glory: BattleGloryState,
    pub glory_seasons: BTreeMap<String, BattleGloryState>,
}

/// Callback payload for a Battle Merit point grant (`AwardGrant(GloryCurrency, points, 0)`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GloryGrant {
    pub currency: i64,
    pub amount: i64,
    pub epoch: String,
    pub kind: GloryKind,
    pub other_role: i64,
    pub rank: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum GloryAwardOutcome {
    Awarded {
        points: i64,
        rank: i64,
        day_gain: i64,
    },
    /// The meeting produced 0 capped/scaled points: only the counters/day/epoch
    /// state is committed, as upstream does, with no award transaction.
    ZeroPoints,
    /// The external award callback failed: no part of the state changed.
    CallbackFailed {
        points: i64,
        rank: i64,
        day_gain: i64,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BattleGloryRankRewardResponse {
    pub result: i32,
    pub receive_result: BTreeMap<i64, i32>,
}

/// External 83400 award obligation. The callback resolves the `AwardConfig`
/// goods (and applies/persists them); returning `Missing` maps to upstream
/// `RewardMissing`, `Failed` to `Unknown`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RankRewardObligation {
    pub epoch: String,
    pub level: i64,
    pub raw_award_group: i64,
    pub resolved_award_id: i64,
    pub playbook: i32,
}

/// 5001 `DBBattleGloryInfo` fields the client reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BattleGloryInfo {
    pub cur_rank_id: i64,
    pub day_gain_score: i64,
    pub rank_reward_receive: BTreeMap<i64, i64>,
    pub is_special_rank: bool,
}

impl GloryRoleState {
    pub fn new(epoch: impl Into<String>) -> Self {
        Self {
            epoch: epoch.into(),
            ..Self::default()
        }
    }

    pub fn validate(&self) -> Result<(), SeasonStateError> {
        self.glory.validate()?;
        for (epoch, archived) in &self.glory_seasons {
            if epoch.is_empty() {
                return Err(invalid_state("empty archived Battle Merit epoch"));
            }
            archived.validate()?;
            if archived.epoch != *epoch {
                return Err(invalid_state(
                    "archived Battle Merit epoch does not match its key",
                ));
            }
        }
        Ok(())
    }

    /// Upstream `RoleState` JSON is PascalCase; all three slice fields are
    /// required so a truncated blob fails closed instead of becoming default.
    pub fn decode_json(bytes: &[u8]) -> Result<Self, SeasonStateError> {
        let state: Self = serde_json::from_slice(bytes)?;
        state.validate()?;
        Ok(state)
    }

    pub fn encode_json(&self) -> Result<Vec<u8>, SeasonStateError> {
        self.validate()?;
        Ok(serde_json::to_vec(self)?)
    }

    /// Upstream `SeasonGlory`: current state when its epoch matches, else its archive.
    pub fn season_glory(&self, epoch: &str) -> Option<&BattleGloryState> {
        if self.glory.epoch == epoch {
            Some(&self.glory)
        } else {
            self.glory_seasons.get(epoch)
        }
    }

    /// Upstream `GloryPointsOf` / `GloryPoints`: 0 when the epoch is empty/absent.
    pub fn points_for_epoch(&self, epoch: &str) -> i64 {
        if epoch.is_empty() {
            return 0;
        }
        self.season_glory(epoch).map_or(0, |glory| glory.points)
    }

    /// Upstream `FactionWorldService.Glory(role)` mutation on a copy:
    /// archive the previous epoch into `GlorySeasons`, resume the target epoch
    /// if archived, else create a fresh rank-1 state; reset day counters when
    /// the game day changed.
    fn prepare_glory(&mut self, epoch: &str, day: i64) -> &mut BattleGloryState {
        if self.glory.epoch != epoch {
            if !self.glory.epoch.is_empty() {
                let old_epoch = self.glory.epoch.clone();
                let old = std::mem::replace(&mut self.glory, BattleGloryState::new(""));
                self.glory_seasons.insert(old_epoch, old);
            }
            self.glory = self
                .glory_seasons
                .remove(epoch)
                .unwrap_or_else(|| BattleGloryState::new(epoch));
        }
        if self.glory.day != day {
            self.glory.day = day;
            self.glory.day_gain = 0;
            self.glory.counts.clear();
        }
        &mut self.glory
    }

    /// Upstream `AwardGloryAsync`: scale/cap one meeting, then run the external
    /// award callback. The callback failure keeps the original state untouched.
    pub fn award_glory<F>(
        &mut self,
        config: &BattleGloryConfig,
        epoch: &str,
        day: i64,
        event: GloryEvent,
        mut grant: F,
    ) -> Result<GloryAwardOutcome, SeasonStateError>
    where
        F: FnMut(&GloryGrant) -> Result<(), RewardApplyError>,
    {
        self.validate()?;
        let mut next = self.clone();
        let glory = next.prepare_glory(epoch, day);
        let key = event.kind.count_key(event.other_role);
        let count = {
            let entry = glory.counts.entry(key).or_insert(0);
            *entry = entry.saturating_add(1);
            *entry
        };
        let raw = config.points(event.kind, event.base_points, count, event.power_difference);
        let points = config.cap(raw, glory.day_gain);
        if points <= 0 {
            *self = next;
            return Ok(GloryAwardOutcome::ZeroPoints);
        }
        let new_points = glory.points.saturating_add(points);
        let new_day_gain = glory.day_gain.saturating_add(points);
        let new_rank = glory.rank.max(config.rank_for(new_points));
        glory.points = new_points;
        glory.day_gain = new_day_gain;
        glory.rank = new_rank;
        let payload = GloryGrant {
            currency: GLORY_CURRENCY,
            amount: points,
            epoch: epoch.to_string(),
            kind: event.kind,
            other_role: event.other_role,
            rank: new_rank,
        };
        match grant(&payload) {
            Ok(()) => {
                *self = next;
                Ok(GloryAwardOutcome::Awarded {
                    points,
                    rank: new_rank,
                    day_gain: new_day_gain,
                })
            }
            Err(_) => Ok(GloryAwardOutcome::CallbackFailed {
                points,
                rank: new_rank,
                day_gain: new_day_gain,
            }),
        }
    }

    /// Upstream `GloryRewardAsync` / `ClaimGloryRankAsync` (83400). `levels` is
    /// the request map's key set; each successful claim commits independently,
    /// and any refusal or callback failure leaves that level's state untouched.
    #[allow(clippy::too_many_arguments)]
    pub fn claim_rank_rewards<F>(
        &mut self,
        config: &BattleGloryConfig,
        rewards: &SeasonRewardConfig,
        epoch: &str,
        day: i64,
        playbook: i32,
        function_open: bool,
        levels: &[i64],
        mut deliver: F,
    ) -> Result<BattleGloryRankRewardResponse, SeasonStateError>
    where
        F: FnMut(&RankRewardObligation) -> Result<(), RewardApplyError>,
    {
        self.validate()?;
        let mut response = BattleGloryRankRewardResponse::default();
        if levels.is_empty() || levels.len() > config.ranks.len() {
            response.result = ERROR_PARAMETER;
            return Ok(response);
        }
        let sorted_levels = levels.iter().copied().collect::<BTreeSet<_>>();
        for level in sorted_levels {
            let result = self.claim_rank_reward(
                config,
                rewards,
                epoch,
                day,
                playbook,
                function_open,
                level,
                &mut deliver,
            );
            response.receive_result.insert(level, result);
            if result != 0 && response.result == 0 {
                response.result = result;
            }
        }
        Ok(response)
    }

    #[allow(clippy::too_many_arguments)]
    fn claim_rank_reward<F>(
        &mut self,
        config: &BattleGloryConfig,
        rewards: &SeasonRewardConfig,
        epoch: &str,
        day: i64,
        playbook: i32,
        function_open: bool,
        level: i64,
        deliver: &mut F,
    ) -> i32
    where
        F: FnMut(&RankRewardObligation) -> Result<(), RewardApplyError>,
    {
        let mut next = self.clone();
        let glory = next.prepare_glory(epoch, day);
        let refusal = config.claim_error(level, glory, function_open);
        if refusal != 0 {
            return refusal;
        }
        let Some(row) = config.rank_row(level) else {
            return ERROR_REWARD_MISSING;
        };
        let raw_award_group = row.normal_reward_group;
        glory.claimed.insert(level);
        let Some(resolved_award_id) = rewards.resolve_rank_award_group(raw_award_group, playbook)
        else {
            return ERROR_REWARD_MISSING;
        };
        let obligation = RankRewardObligation {
            epoch: epoch.to_string(),
            level,
            raw_award_group,
            resolved_award_id,
            playbook,
        };
        match deliver(&obligation) {
            Ok(()) => {
                *self = next;
                0
            }
            Err(RewardApplyError::Missing) => ERROR_REWARD_MISSING,
            Err(RewardApplyError::Failed) => ERROR_UNKNOWN,
        }
    }

    /// 5001 view (function gate 7205 is the adapter's check).
    pub fn glory_info(
        &self,
        epoch: &str,
        day: i64,
        config: &BattleGloryConfig,
        board_place: i32,
    ) -> Result<BattleGloryInfo, SeasonStateError> {
        self.validate()?;
        let glory = self.season_glory(epoch);
        let cur_rank_id = glory.map_or(1, |state| state.rank);
        let day_gain_score = glory
            .filter(|state| state.day == day)
            .map_or(0, |state| state.day_gain);
        let mut rank_reward_receive = BTreeMap::new();
        if let Some(glory) = glory {
            for rank in &glory.claimed {
                rank_reward_receive.insert(*rank, 1);
            }
        }
        let is_special_rank =
            glory.is_some_and(|state| config.is_champion(state.rank, board_place));
        Ok(BattleGloryInfo {
            cur_rank_id,
            day_gain_score,
            rank_reward_receive,
            is_special_rank,
        })
    }
}

// ---------------------------------------------------------------------------
// Reward configuration (SiegeSettlementHonorAward / MultiverseGroupConfig / AwardConfig)
// ---------------------------------------------------------------------------

/// `MultiverseGroupConfig` fields used by the reward routes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MultiverseGroupRow {
    pub group_type: i64,
    pub value_default: i64,
    pub values: BTreeMap<i64, i64>,
}

/// Matching `SiegeSettlementHonorAward` row (`_kRank`, `_kMultiverseArray`, `_iAwardGroupID`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HonorAwardRow {
    pub rank_min: Option<i64>,
    pub rank_max: Option<i64>,
    pub multiverse: Vec<i64>,
    pub award_group: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HonorAwardMatch {
    pub raw_group: i64,
    pub resolved_award_id: i64,
}

/// Reward tables needed to turn a place/rank into an external award obligation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SeasonRewardConfig {
    pub honor_awards: Vec<HonorAwardRow>,
    pub multiverse_groups: BTreeMap<i64, MultiverseGroupRow>,
    /// Every `AwardConfig` key (upstream `data.Row("AwardConfig", id) != null`).
    pub award_keys: BTreeSet<i64>,
    /// `AwardConfig` keys holding a non-empty array (upstream `AwardService.ResolveAward`).
    pub award_group_rows: BTreeSet<i64>,
}

impl SeasonRewardConfig {
    pub fn from_data(data: &GameData) -> Self {
        let honor_awards = sorted_table_rows(data, "SiegeSettlementHonorAward")
            .into_iter()
            .map(|(_, row)| {
                let rank_range = row
                    .get("_kRank")
                    .and_then(Value::as_array)
                    .filter(|items| items.len() >= 2)
                    .map(|items| {
                        (
                            number_i64(&items[0]).unwrap_or(0),
                            number_i64(&items[1]).unwrap_or(0),
                        )
                    });
                let multiverse = row
                    .get("_kMultiverseArray")
                    .and_then(Value::as_array)
                    .map(|items| items.iter().filter_map(number_i64).collect::<Vec<_>>())
                    .unwrap_or_default();
                HonorAwardRow {
                    rank_min: rank_range.map(|(min, _)| min),
                    rank_max: rank_range.map(|(_, max)| max),
                    multiverse,
                    award_group: int(row, "_iAwardGroupID"),
                }
            })
            .collect();

        let mut multiverse_groups = BTreeMap::new();
        for (key, row) in sorted_table_rows(data, "MultiverseGroupConfig") {
            let Ok(group_id) = key.parse::<i64>() else {
                continue;
            };
            let mut values = BTreeMap::new();
            if let Some(object) = row.as_object() {
                for (field, value) in object {
                    let Some(suffix) = field.strip_prefix("_iValue_") else {
                        continue;
                    };
                    if suffix == "default" {
                        continue;
                    }
                    if let Ok(playbook) = suffix.parse::<i64>() {
                        values.insert(playbook, int_value(value).unwrap_or(0));
                    }
                }
            }
            multiverse_groups.insert(
                group_id,
                MultiverseGroupRow {
                    group_type: int(row, "_itype"),
                    value_default: int(row, "_iValue_default"),
                    values,
                },
            );
        }

        let mut award_keys = BTreeSet::new();
        let mut award_group_rows = BTreeSet::new();
        for (key, row) in sorted_table_rows(data, "AwardConfig") {
            let Ok(award_id) = key.parse::<i64>() else {
                continue;
            };
            award_keys.insert(award_id);
            if row.as_array().is_some_and(|rows| !rows.is_empty()) {
                award_group_rows.insert(award_id);
            }
        }

        Self {
            honor_awards,
            multiverse_groups,
            award_keys,
            award_group_rows,
        }
    }

    /// `AwardService.ResolveGroup`: requires a `_itype == 0` MultiverseGroupConfig
    /// row, nonzero playbook value or default, and an `AwardConfig` array row.
    pub fn resolve_rank_award_group(&self, group: i64, playbook: i32) -> Option<i64> {
        if group <= 0 {
            return None;
        }
        let row = self.multiverse_groups.get(&group)?;
        if row.group_type != 0 {
            return None;
        }
        let selected = if playbook > 0 {
            row.values
                .get(&i64::from(playbook))
                .copied()
                .filter(|value| *value > 0)
                .unwrap_or(row.value_default)
        } else {
            row.value_default
        };
        (selected > 0 && self.award_group_rows.contains(&selected)).then_some(selected)
    }

    /// `TerritoryWarsService.AddAward`: direct AwardConfig id when no group row
    /// exists; a group row's playbook value 0 falls back to `_iValue_default`.
    pub fn resolve_add_award_id(&self, raw_group: i64, playbook: i32) -> Option<i64> {
        if raw_group <= 0 {
            return None;
        }
        let award_id = match self.multiverse_groups.get(&raw_group) {
            Some(row) => {
                let selected = if playbook > 0 {
                    row.values.get(&i64::from(playbook)).copied().unwrap_or(0)
                } else {
                    0
                };
                if selected == 0 {
                    row.value_default
                } else {
                    selected
                }
            }
            None => raw_group,
        };
        (award_id > 0 && self.award_keys.contains(&award_id)).then_some(award_id)
    }

    /// `AddRankAward(goods, "SiegeSettlementHonorAward", place, recipient)` for
    /// the given playbook; returns `None` when the selected row's goods resolve
    /// empty (upstream skips that role's letter).
    pub fn honor_award(&self, playbook: i32, place: i64) -> Option<HonorAwardMatch> {
        for row in &self.honor_awards {
            if let (Some(min), Some(max)) = (row.rank_min, row.rank_max) {
                if place < min || place > max {
                    continue;
                }
            }
            if !row.multiverse.is_empty() && !row.multiverse.contains(&i64::from(playbook)) {
                continue;
            }
            let resolved_award_id = self.resolve_add_award_id(row.award_group, playbook)?;
            return Some(HonorAwardMatch {
                raw_group: row.award_group,
                resolved_award_id,
            });
        }
        None
    }
}

// ---------------------------------------------------------------------------
// Season world ledger and settlement obligations
// ---------------------------------------------------------------------------

/// External MailConfig 1090 obligation for one role/place of a past season.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeasonMailObligation {
    pub epoch: String,
    pub role_id: i64,
    pub place: i64,
    pub template_id: i64,
    pub raw_award_group: i64,
    pub resolved_award_id: i64,
    pub delivery_key: String,
    pub content_params: Vec<i64>,
}

/// Season slice of upstream `TerritoryWarsService.WorldState`: `Epoch` and
/// `GlorySettle`. Unknown fields of a full WorldState blob are ignored.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct SeasonWorldState {
    pub epoch: String,
    pub glory_settle: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeasonTransitionOutcome {
    pub previous_epoch: Option<String>,
    pub restored_from_archive: bool,
    pub changed: bool,
}

impl SeasonWorldState {
    pub fn new(epoch: impl Into<String>) -> Self {
        Self {
            epoch: epoch.into(),
            glory_settle: Vec::new(),
        }
    }

    pub fn validate(&self) -> Result<(), SeasonStateError> {
        let mut seen = BTreeSet::new();
        for epoch in &self.glory_settle {
            if epoch.is_empty() {
                return Err(invalid_state("empty pending Battle Merit settle season"));
            }
            if !seen.insert(epoch.as_str()) {
                return Err(invalid_state(
                    "duplicate pending Battle Merit settle season",
                ));
            }
        }
        Ok(())
    }

    pub fn decode_json(bytes: &[u8]) -> Result<Self, SeasonStateError> {
        let state: Self = serde_json::from_slice(bytes)?;
        state.validate()?;
        Ok(state)
    }

    /// Upstream archive check: deserialize and reject a null/mismatched epoch.
    pub fn decode_archive(bytes: &[u8], expected_epoch: &str) -> Result<Self, SeasonStateError> {
        let state: Self = serde_json::from_slice(bytes)?;
        if state.epoch != expected_epoch {
            return Err(SeasonStateError::EpochMismatch {
                expected: expected_epoch.to_string(),
                actual: state.epoch,
            });
        }
        state.validate()?;
        Ok(state)
    }

    pub fn encode_json(&self) -> Result<Vec<u8>, SeasonStateError> {
        self.validate()?;
        Ok(serde_json::to_vec(self)?)
    }

    /// `QueueGlorySeasonAsync`: empty/already queued seasons are ignored.
    pub fn queue_glory_season(&mut self, epoch: &str) -> Result<bool, SeasonStateError> {
        self.validate()?;
        if epoch.is_empty() || self.glory_settle.iter().any(|item| item == epoch) {
            return Ok(false);
        }
        self.glory_settle.push(epoch.to_string());
        Ok(true)
    }

    /// Upstream `ReconcileSeasonAsync` season-ledger transition:
    /// - same epoch: no change;
    /// - empty epoch: initialize it without touching pending settlements;
    /// - otherwise archive `old.Epoch` (caller snapshots the old state), restore
    ///   `archived` for `new_epoch` or create `{Epoch: new, GlorySettle: [old]}`
    ///   when absent, then ensure the old season is queued for mail.
    ///
    /// Malformed/mismatched archives return an error before mutating `self`.
    pub fn transition_to(
        &mut self,
        new_epoch: &str,
        archived: Option<&[u8]>,
    ) -> Result<SeasonTransitionOutcome, SeasonStateError> {
        self.validate()?;
        if new_epoch.is_empty() {
            return Err(invalid_state("empty territory epoch"));
        }
        if self.epoch == new_epoch {
            return Ok(SeasonTransitionOutcome {
                previous_epoch: None,
                restored_from_archive: false,
                changed: false,
            });
        }
        if self.epoch.is_empty() {
            self.epoch = new_epoch.to_string();
            return Ok(SeasonTransitionOutcome {
                previous_epoch: None,
                restored_from_archive: false,
                changed: true,
            });
        }
        let old_epoch = self.epoch.clone();
        let archive_bytes = archived.filter(|bytes| !bytes.is_empty());
        let mut restored = match archive_bytes {
            Some(bytes) => Self::decode_archive(bytes, new_epoch)?,
            None => Self {
                epoch: new_epoch.to_string(),
                glory_settle: vec![old_epoch.clone()],
            },
        };
        if !restored.glory_settle.iter().any(|item| item == &old_epoch) {
            restored.glory_settle.push(old_epoch.clone());
        }
        restored.validate()?;
        *self = restored;
        Ok(SeasonTransitionOutcome {
            previous_epoch: Some(old_epoch),
            restored_from_archive: archive_bytes.is_some(),
            changed: true,
        })
    }

    /// Upstream `SettleGlorySeasonsAsync` / `MailGlorySeasonAsync`.
    ///
    /// `role_points(epoch)` returns `(role_id, earned_points)` from saved role
    /// blobs. Standings keep points > 0, order by points descending then role id
    /// ascending, and number places from 1. Each place resolves
    /// `SiegeSettlementHonorAward`; places with no resolved award are skipped.
    /// `send_mail` is the once-only MailConfig 1090 boundary keyed by
    /// `battle-merit-season:{epoch}:{role}`. If a send fails, that epoch remains
    /// queued (upstream does not remove it), while previously completed epochs
    /// stay removed; state for the failed epoch is unchanged.
    #[allow(clippy::result_large_err)]
    pub fn settle_glory_seasons<G, F>(
        &mut self,
        rewards: &SeasonRewardConfig,
        playbook: i32,
        mut role_points: G,
        mut send_mail: F,
    ) -> Result<Vec<SeasonMailObligation>, SeasonSettlementError>
    where
        G: FnMut(&str) -> Vec<(i64, i64)>,
        F: FnMut(&SeasonMailObligation) -> Result<(), RewardApplyError>,
    {
        self.validate()?;
        let epochs = self.glory_settle.clone();
        let mut delivered = Vec::new();
        for epoch in epochs {
            let mut standings = role_points(&epoch)
                .into_iter()
                .filter(|(_, points)| *points > 0)
                .collect::<Vec<_>>();
            standings
                .sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));
            for (index, (role_id, _points)) in standings.into_iter().enumerate() {
                let place = index as i64 + 1;
                let Some(matched) = rewards.honor_award(playbook, place) else {
                    continue;
                };
                let obligation = SeasonMailObligation {
                    epoch: epoch.clone(),
                    role_id,
                    place,
                    template_id: GLORY_SEASON_MAIL_TEMPLATE,
                    raw_award_group: matched.raw_group,
                    resolved_award_id: matched.resolved_award_id,
                    delivery_key: format!("battle-merit-season:{epoch}:{role_id}"),
                    content_params: vec![place],
                };
                match send_mail(&obligation) {
                    Ok(()) => delivered.push(obligation),
                    Err(_) => return Err(SeasonSettlementError::MailFailed { epoch, obligation }),
                }
            }
            if let Some(index) = self
                .glory_settle
                .iter()
                .position(|pending| pending == &epoch)
            {
                self.glory_settle.remove(index);
            }
        }
        Ok(delivered)
    }
}

// ---------------------------------------------------------------------------
// Battle Merit leaderboard 2102
// ---------------------------------------------------------------------------

/// One 1-based row of `RankService.BattleGlory` (2102).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GloryStanding {
    pub rank: i64,
    pub role_id: i64,
    pub points: i64,
}

/// Pure 2102 snapshot. Only positive points are listed; ties use ascending role id,
/// matching `GloryStandingsAsync` and the upstream RankService candidate ordering.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GloryLeaderboard {
    pub epoch: String,
    pub rows: Vec<GloryStanding>,
    ranks: BTreeMap<i64, i64>,
}

impl GloryLeaderboard {
    /// `limit == 0` means no local cap. A positive limit is applied after sorting.
    /// The adapter passes `LeaderBoardsConfig[2102]._iFullRankMax` when present and
    /// does not invent the upstream inferred 3000-row fallback.
    pub fn from_role_points<I>(epoch: impl Into<String>, role_points: I, limit: i64) -> Self
    where
        I: IntoIterator<Item = (i64, i64)>,
    {
        let mut rows = role_points
            .into_iter()
            .filter(|(role_id, points)| *role_id > 0 && *points > 0)
            .collect::<Vec<_>>();
        rows.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));
        if limit > 0 {
            rows.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        }
        let rows = rows
            .into_iter()
            .enumerate()
            .map(|(index, (role_id, points))| GloryStanding {
                rank: index as i64 + 1,
                role_id,
                points,
            })
            .collect::<Vec<_>>();
        let ranks = rows
            .iter()
            .map(|row| (row.role_id, row.rank))
            .collect::<BTreeMap<_, _>>();
        Self {
            epoch: epoch.into(),
            rows,
            ranks,
        }
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn rank_of(&self, role_id: i64) -> i64 {
        self.ranks.get(&role_id).copied().unwrap_or(0)
    }

    /// `rangeUserRank`: 1-based inclusive range; invalid/reversed ranges are empty.
    pub fn range(&self, start: i64, end: i64) -> Vec<GloryStanding> {
        let start = start.max(1);
        if end < start || self.rows.is_empty() {
            return Vec::new();
        }
        let first = (start - 1).min(self.rows.len() as i64) as usize;
        let available = self.rows.len() - first;
        let take = end
            .saturating_sub(start)
            .saturating_add(1)
            .min(available as i64) as usize;
        self.rows[first..first + take].to_vec()
    }

    /// `queryUserRank`: preserve the caller's id order and omit unlisted ids.
    pub fn query_roles<I>(&self, role_ids: I) -> Vec<GloryStanding>
    where
        I: IntoIterator<Item = i64>,
    {
        role_ids
            .into_iter()
            .filter_map(|role_id| {
                let rank = *self.ranks.get(&role_id)?;
                self.rows.get(rank.saturating_sub(1) as usize).copied()
            })
            .collect()
    }

    /// `getUserRankSurrounding`: upstream bounds each side to 100 rows.
    pub fn surrounding(&self, role_id: i64, before: i64, after: i64) -> Vec<GloryStanding> {
        let rank = self.rank_of(role_id);
        if rank == 0 || self.rows.is_empty() {
            return Vec::new();
        }
        let before = before.clamp(0, 100);
        let after = after.clamp(0, 100);
        let first = rank.saturating_sub(before).max(1);
        let last = rank.saturating_add(after).min(self.rows.len() as i64);
        self.range(first, last)
    }
}

/// `LeaderBoardsConfig._iFullRankMax`; zero means no configured local cap.
pub fn glory_leaderboard_limit(data: &GameData) -> i64 {
    data.row("LeaderBoardsConfig", GLORY_LEADERBOARD_ID)
        .map(|row| int(row, "_iFullRankMax"))
        .unwrap_or(0)
        .max(0)
}

/// The RankService row projection. Battle Merit has no extra `GameData` payload.
pub fn glory_leaderboard_row_value(row: &GloryStanding) -> rmpv::Value {
    use ro3_micro::msgpack::key;
    rmpv::Value::Map(vec![
        (
            key("UserId"),
            rmpv::Value::String(row.role_id.to_string().into()),
        ),
        (key("Rank"), rmpv::Value::Integer(row.rank.into())),
        (
            key("Score"),
            rmpv::Value::Map(vec![(
                key("Values"),
                rmpv::Value::Array(vec![
                    rmpv::Value::Integer(row.points.into()),
                    rmpv::Value::Integer(0.into()),
                ]),
            )]),
        ),
        (key("GameData"), rmpv::Value::Binary(Vec::new())),
    ])
}

/// `RankService.Reply` for an already selected page/query result.
pub fn glory_leaderboard_reply_value(rows: Vec<GloryStanding>, count: usize) -> rmpv::Value {
    use ro3_micro::msgpack::{key, with_ret};
    with_ret(
        vec![
            (
                key("RankList"),
                rmpv::Value::Array(rows.iter().map(glory_leaderboard_row_value).collect()),
            ),
            (
                key("Count"),
                rmpv::Value::Integer(i64::try_from(count).unwrap_or(i64::MAX).into()),
            ),
        ],
        true,
        "",
    )
}

/// Loads every persisted role slice, failing closed on any corrupt row, then
/// projects the requested epoch. No partial leaderboard is returned.
pub async fn load_glory_leaderboard(
    store: &TerritorySeasonStore,
    epoch: &str,
    limit: i64,
) -> Result<GloryLeaderboard, GloryRewardBoundaryError> {
    let roles = store
        .all_roles()
        .await
        .map_err(|error| GloryRewardBoundaryError::Storage(error.to_string()))?;
    let mut points = Vec::with_capacity(roles.len());
    for row in roles {
        let state = GloryRoleState::decode_json(&row.state).map_err(|error| {
            GloryRewardBoundaryError::Storage(format!("role {}: {error}", row.role_id))
        })?;
        points.push((row.role_id, state.points_for_epoch(epoch)));
    }
    Ok(GloryLeaderboard::from_role_points(epoch, points, limit))
}

#[derive(Debug, Clone)]
struct CachedGloryLeaderboard {
    epoch: String,
    board: GloryLeaderboard,
}

#[derive(Debug)]
struct GloryLeaderboardCacheState {
    generation: u64,
    cached: Option<CachedGloryLeaderboard>,
}

struct GloryLeaderboardCacheInner {
    store: TerritorySeasonStore,
    limit: i64,
    state: parking_lot::Mutex<GloryLeaderboardCacheState>,
    build_lock: tokio::sync::Mutex<()>,
}

/// Process-local 2102 cache. It deliberately has no invented TTL: the owner calls
/// [`Self::invalidate`] after a committed glory mutation (and on season rollover).
/// Clones share the same snapshot and generation. A failed rebuild publishes no
/// partial board and leaves no new cache entry.
#[derive(Clone)]
pub struct GloryLeaderboardCache {
    inner: Arc<GloryLeaderboardCacheInner>,
}

impl GloryLeaderboardCache {
    pub fn new(store: TerritorySeasonStore, limit: i64) -> Self {
        Self {
            inner: Arc::new(GloryLeaderboardCacheInner {
                store,
                limit: limit.max(0),
                state: parking_lot::Mutex::new(GloryLeaderboardCacheState {
                    generation: 0,
                    cached: None,
                }),
                build_lock: tokio::sync::Mutex::new(()),
            }),
        }
    }

    /// Drop the cached epoch and prevent an in-flight rebuild from publishing its
    /// pre-invalidation snapshot.
    pub fn invalidate(&self) {
        let mut state = self.inner.state.lock();
        state.generation = state.generation.saturating_add(1);
        state.cached = None;
    }

    pub fn cached_snapshot(&self, epoch: &str) -> Option<GloryLeaderboard> {
        let state = self.inner.state.lock();
        state
            .cached
            .as_ref()
            .filter(|cached| cached.epoch == epoch)
            .map(|cached| cached.board.clone())
    }

    /// Returns a complete cached snapshot for `epoch`, rebuilding it from the
    /// durable role slices on a miss. An empty epoch fails closed; an unknown
    /// non-empty epoch produces a complete empty board.
    pub async fn snapshot(
        &self,
        epoch: &str,
    ) -> Result<GloryLeaderboard, GloryRewardBoundaryError> {
        if epoch.is_empty() {
            return Err(GloryRewardBoundaryError::Storage(
                "empty Battle Merit leaderboard epoch".into(),
            ));
        }
        loop {
            {
                let state = self.inner.state.lock();
                if let Some(cached) = &state.cached {
                    if cached.epoch == epoch {
                        return Ok(cached.board.clone());
                    }
                }
            }
            let _build = self.inner.build_lock.lock().await;
            {
                let state = self.inner.state.lock();
                if let Some(cached) = &state.cached {
                    if cached.epoch == epoch {
                        return Ok(cached.board.clone());
                    }
                }
            }
            let generation = self.inner.state.lock().generation;
            let board = load_glory_leaderboard(&self.inner.store, epoch, self.inner.limit).await?;
            let mut state = self.inner.state.lock();
            if state.generation != generation {
                // Invalidation won the race with this load; retry from durable state.
                continue;
            }
            state.cached = Some(CachedGloryLeaderboard {
                epoch: epoch.to_string(),
                board: board.clone(),
            });
            return Ok(board);
        }
    }

    /// `RankService.rangeUserRank` projection for leaderboard 2102.
    pub async fn range_user_rank(
        &self,
        epoch: &str,
        start: i64,
        end: i64,
    ) -> Result<rmpv::Value, GloryRewardBoundaryError> {
        let board = self.snapshot(epoch).await?;
        let rows = board.range(start, end);
        Ok(glory_leaderboard_reply_value(rows, board.len()))
    }

    /// `RankService.queryUserRank` projection for leaderboard 2102.
    pub async fn query_user_rank<I>(
        &self,
        epoch: &str,
        role_ids: I,
    ) -> Result<rmpv::Value, GloryRewardBoundaryError>
    where
        I: IntoIterator<Item = i64>,
    {
        let board = self.snapshot(epoch).await?;
        let rows = board.query_roles(role_ids);
        Ok(glory_leaderboard_reply_value(rows, board.len()))
    }

    /// `RankService.getUserRankSurrounding` projection for leaderboard 2102.
    pub async fn user_rank_surrounding(
        &self,
        epoch: &str,
        role_id: i64,
        before: i64,
        after: i64,
    ) -> Result<rmpv::Value, GloryRewardBoundaryError> {
        let board = self.snapshot(epoch).await?;
        let rows = board.surrounding(role_id, before, after);
        Ok(glory_leaderboard_reply_value(rows, board.len()))
    }
}

// ---------------------------------------------------------------------------
// SQLite + LoopState adapter
// ---------------------------------------------------------------------------

/// Parent-owned exports/migration are added separately. Keeping the store path
/// here also lets the focused world tests exercise the actual SQLite module
/// without modifying `ro3-db/src/lib.rs` from this task.
pub use ro3_db::territory_season::{TerritorySeasonRoleRow, TerritorySeasonStore};

/// One stable rank-reward idempotency key. Rank rewards are applied by the
/// caller's award callback, not by MailService (upstream applies goods directly).
pub fn rank_reward_key(role_id: i64, epoch: &str, level: i64) -> String {
    format!("battle-merit-rank:{epoch}:{role_id}:{level}")
}

/// 5001 is the `DBBattleGloryInfo` asset dataset, not a request/response pair.
pub fn glory_sync(info: &BattleGloryInfo, version: i64) -> ro3_proto::romsg::DbBattleGloryInfo {
    ro3_proto::romsg::DbBattleGloryInfo {
        ro3_define_sync_version: version,
        rank_reward_receive_info: info
            .rank_reward_receive
            .iter()
            .map(|(level, received)| (*level, *received))
            .collect(),
        day_gain_score: info.day_gain_score,
        cur_rank_id: info.cur_rank_id,
        is_special_rank: info.is_special_rank,
        scene_info: std::collections::HashMap::new(),
    }
}

pub fn glory_reward_response(
    response: &BattleGloryRankRewardResponse,
) -> ro3_proto::romsg::BattleGloryRankRewardResp {
    ro3_proto::romsg::BattleGloryRankRewardResp {
        result: response.result,
        receive_result: response
            .receive_result
            .iter()
            .filter_map(|(level, result)| i32::try_from(*level).ok().map(|level| (level, *result)))
            .collect(),
    }
}

/// Fixed-grant AwardConfig rows used by MailService attachments. This adapter
/// intentionally refuses conditions, random pools and multi-row open-day tables
/// rather than guessing; such a settlement stays queued for retry.
fn season_mail_attachments(
    data: &ro3_data::GameData,
    award_id: i64,
) -> Result<Vec<ro3_micro::mail::MailAttachment>, ()> {
    use ro3_data::int;
    let rows = data
        .row("AwardConfig", award_id)
        .and_then(serde_json::Value::as_array)
        .filter(|rows| rows.len() == 1)
        .ok_or(())?;
    let row = &rows[0];
    if row.get("_kCondition").is_some_and(|value| !value.is_null())
        || row.get("AwardRestricConfig").is_some()
        || int(row, "_iDropPool") != 0
        || data
            .table("AwardRestricConfig")
            .values()
            .any(|restriction| int(restriction, "_iRewardID") == award_id)
    {
        return Err(());
    }
    let mut attachments = Vec::new();
    if let Some(exp) = row.get("_kEXP") {
        let exp = exp.as_array().ok_or(())?;
        if exp.len() != 2
            || ro3_data::int_value(&exp[0]) != Some(1)
            || ro3_data::int_value(&exp[1]).is_none_or(|amount| amount <= 0)
        {
            return Err(());
        }
        attachments.push(ro3_micro::mail::MailAttachment {
            entry: 100,
            count: ro3_data::int_value(&exp[1]).ok_or(())?,
        });
    }
    if let Some(fixed) = row.get("_kAward") {
        let tuples = fixed.as_array().ok_or(())?;
        for tuple in tuples {
            let tuple = tuple.as_array().ok_or(())?;
            if !(3..=4).contains(&tuple.len())
                || tuple
                    .get(3)
                    .and_then(ro3_data::int_value)
                    .is_some_and(|value| value != 0)
            {
                return Err(());
            }
            let entry = i32::try_from(ro3_data::int_value(&tuple[0]).ok_or(())?).map_err(|_| ())?;
            let count = ro3_data::int_value(&tuple[1]).ok_or(())?;
            let bind = ro3_data::int_value(&tuple[2]).ok_or(())?;
            if entry <= 0 || count <= 0 || bind != 0 {
                return Err(());
            }
            attachments.push(ro3_micro::mail::MailAttachment { entry, count });
        }
    }
    if attachments.is_empty() {
        return Err(());
    }
    Ok(attachments)
}

#[allow(clippy::result_large_err)]
async fn deliver_season_mails(
    data: &ro3_data::GameData,
    mail: &ro3_micro::MailService,
    obligations: &[SeasonMailObligation],
) -> Result<(), SeasonSettlementError> {
    for obligation in obligations {
        let attachments =
            season_mail_attachments(data, obligation.resolved_award_id).map_err(|_| {
                SeasonSettlementError::MailFailed {
                    epoch: obligation.epoch.clone(),
                    obligation: obligation.clone(),
                }
            })?;
        let params = obligation
            .content_params
            .iter()
            .copied()
            .map(ro3_micro::mail::MailContentParam::Number)
            .collect();
        mail.deliver_template_mail_with_source_key(
            obligation.role_id,
            obligation.template_id as i32,
            params,
            attachments,
            obligation.delivery_key.clone(),
        )
        .await
        .map_err(|_| SeasonSettlementError::MailFailed {
            epoch: obligation.epoch.clone(),
            obligation: obligation.clone(),
        })?;
    }
    Ok(())
}

/// Plans every pending season without side effects, then sends through the
/// durable SourceKey boundary, then commits the cleared pending list with CAS.
/// A failure at any point leaves SQLite season state exactly as it was.
#[allow(clippy::result_large_err)]
async fn settle_persisted_seasons(
    store: &TerritorySeasonStore,
    world_bytes: Vec<u8>,
    rewards: &SeasonRewardConfig,
    playbook: i32,
    data: &ro3_data::GameData,
    mail: &ro3_micro::MailService,
) -> Result<Vec<SeasonMailObligation>, SeasonSettlementError> {
    let world = SeasonWorldState::decode_json(&world_bytes)?;
    if world.glory_settle.is_empty() {
        return Ok(Vec::new());
    }
    let mut next = world.clone();
    let roles = store.all_roles().await.map_err(|error| {
        SeasonStateError::Invalid(format!("territory glory standings read failed: {error}"))
    })?;
    let mut decoded = Vec::with_capacity(roles.len());
    for row in roles {
        let state = GloryRoleState::decode_json(&row.state)
            .map_err(|error| SeasonStateError::Invalid(format!("role {}: {error}", row.role_id)))?;
        decoded.push((row.role_id, state));
    }
    let obligations = next
        .settle_glory_seasons(
            rewards,
            playbook,
            |epoch| {
                decoded
                    .iter()
                    .map(|(role_id, state)| (*role_id, state.points_for_epoch(epoch)))
                    .collect()
            },
            |_| Ok(()),
        )
        .map_err(|error| SeasonStateError::Invalid(error.to_string()))?;
    deliver_season_mails(data, mail, &obligations).await?;
    let encoded = next.encode_json()?;
    store
        .save_world(Some(world_bytes), encoded)
        .await
        .map_err(|error| {
            SeasonStateError::Invalid(format!("season settlement save failed: {error}"))
        })?;
    Ok(obligations)
}

#[cfg(test)]
async fn award_persisted_glory<F>(
    store: &TerritorySeasonStore,
    config: &BattleGloryConfig,
    epoch: &str,
    day: i64,
    role_id: i64,
    event: GloryEvent,
    mut grant: F,
) -> Result<GloryAwardOutcome, String>
where
    F: FnMut(&GloryGrant) -> Result<(), RewardApplyError>,
{
    let raw = store
        .load_role(role_id)
        .await
        .map_err(|error| error.to_string())?;
    let mut state = match &raw {
        Some(bytes) => GloryRoleState::decode_json(bytes).map_err(|error| error.to_string())?,
        None => GloryRoleState::default(),
    };
    let before = state.clone();
    let outcome = state
        .award_glory(config, epoch, day, event, &mut grant)
        .map_err(|error| error.to_string())?;
    let encoded = state.encode_json().map_err(|error| error.to_string())?;
    if state != before {
        store
            .save_role(role_id, raw, encoded)
            .await
            .map_err(|error| error.to_string())?;
    }
    Ok(outcome)
}

// ---------------------------------------------------------------------------
// Atomic reward boundaries
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct GloryRewardRole {
    account: String,
    level: i32,
    career: i32,
    exp: i64,
    job_level: i32,
    job_exp: i64,
}

fn load_glory_reward_role(
    conn: &rusqlite::Connection,
    role_id: i64,
) -> Result<GloryRewardRole, ro3_db::DbError> {
    Ok(conn.query_row(
        "SELECT account, level, career, exp, job_level, job_exp FROM role WHERE id = ?1",
        [role_id],
        |row| {
            Ok(GloryRewardRole {
                account: row.get(0)?,
                level: row.get(1)?,
                career: row.get(2)?,
                exp: row.get(3)?,
                job_level: row.get(4)?,
                job_exp: row.get(5)?,
            })
        },
    )?)
}

fn load_territory_role_bytes(
    conn: &rusqlite::Connection,
    role_id: i64,
) -> Result<Option<Vec<u8>>, ro3_db::DbError> {
    use rusqlite::OptionalExtension;
    conn.query_row(
        "SELECT state FROM territory_season_role WHERE role_id = ?1",
        [role_id],
        |row| row.get(0),
    )
    .optional()
    .map_err(Into::into)
}

fn save_territory_role_bytes(
    conn: &rusqlite::Connection,
    role_id: i64,
    expected: Option<Vec<u8>>,
    state: &[u8],
) -> Result<(), GloryRewardBoundaryError> {
    let changed = match expected {
        None => conn.execute(
            "INSERT INTO territory_season_role(role_id, state) VALUES(?1, ?2)",
            rusqlite::params![role_id, state],
        )?,
        Some(expected) => conn.execute(
            "UPDATE territory_season_role SET state = ?1 WHERE role_id = ?2 AND state = ?3",
            rusqlite::params![state, role_id, expected],
        )?,
    };
    if changed != 1 {
        return Err(GloryRewardBoundaryError::CasConflict);
    }
    Ok(())
}

type GloryBag = (Vec<ro3_db::ItemRow>, Vec<(i32, i64)>);

fn load_glory_bag(conn: &rusqlite::Connection, role_id: i64) -> Result<GloryBag, ro3_db::DbError> {
    let mut statement = conn.prepare(
        "SELECT guid, entry, stack, pack, sort, expire_tm, is_locked, grid, attrs, enchantments,
                bind_type, bind_expire
         FROM item WHERE role_id = ?1 ORDER BY pack, sort, guid",
    )?;
    let items = statement
        .query_map([role_id], |row| {
            Ok(ro3_db::ItemRow {
                guid: row.get(0)?,
                entry: row.get(1)?,
                stack: row.get(2)?,
                pack: row.get(3)?,
                sort: row.get(4)?,
                expire_tm: row.get(5)?,
                is_locked: row.get(6)?,
                bind_type: row.get(10)?,
                bind_expire: row.get(11)?,
                grid: row.get(7)?,
                attrs: row
                    .get::<_, Option<String>>(8)?
                    .and_then(|text| serde_json::from_str(&text).ok())
                    .unwrap_or_default(),
                enchantments: row
                    .get::<_, Option<String>>(9)?
                    .and_then(|text| serde_json::from_str(&text).ok())
                    .unwrap_or_default(),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(statement);
    let mut statement =
        conn.prepare("SELECT entry, amount FROM currency WHERE role_id = ?1 ORDER BY entry")?;
    let currency = statement
        .query_map([role_id], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok((items, currency))
}

fn replace_glory_bag(
    conn: &rusqlite::Connection,
    role_id: i64,
    items: &[ro3_db::ItemRow],
    currency: &[(i32, i64)],
) -> Result<(), ro3_db::DbError> {
    conn.execute("DELETE FROM item WHERE role_id = ?1", [role_id])?;
    for item in items {
        conn.execute(
            "INSERT INTO item
             (role_id, guid, entry, stack, pack, sort, expire_tm, is_locked, grid, attrs, enchantments,
              bind_type, bind_expire)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            rusqlite::params![
                role_id,
                item.guid,
                item.entry,
                item.stack,
                item.pack,
                item.sort,
                item.expire_tm,
                item.is_locked,
                item.grid,
                serde_json::to_string(&item.attrs).unwrap(),
                serde_json::to_string(&item.enchantments).unwrap(),
                item.bind_type,
                item.bind_expire,
            ],
        )?;
    }
    conn.execute("DELETE FROM currency WHERE role_id = ?1", [role_id])?;
    for (entry, amount) in currency {
        conn.execute(
            "INSERT INTO currency (role_id, entry, amount) VALUES (?1, ?2, ?3)",
            rusqlite::params![role_id, entry, amount],
        )?;
    }
    Ok(())
}

fn glory_bag_revision(items: &[ro3_db::ItemRow], currency: &[(i32, i64)]) -> String {
    serde_json::to_string(&(items, currency)).unwrap_or_default()
}

fn glory_state_revision(bytes: Option<&[u8]>) -> String {
    use sha2::{Digest, Sha256};
    bytes
        .map(|bytes| hex::encode(Sha256::digest(bytes)))
        .unwrap_or_default()
}

#[allow(clippy::too_many_arguments)]
fn glory_economy_commit(
    source_key: &str,
    role: &GloryRewardRole,
    role_id: i64,
    command_kind: &str,
    intent: Value,
    outcome: Vec<u8>,
    before_state: Option<&[u8]>,
    after_state: &[u8],
    before_bag: &str,
    after_bag: &str,
    leg_count: i64,
    now_ms: i64,
) -> Result<ro3_db::EconomyCommit, GloryRewardBoundaryError> {
    use sha2::{Digest, Sha256};
    let intent_payload = serde_json::to_vec(&intent)
        .map_err(|error| GloryRewardBoundaryError::Storage(error.to_string()))?;
    let request_fingerprint = hex::encode(Sha256::digest(&intent_payload));
    let actor_account = if role.account.is_empty() {
        format!("role:{role_id}")
    } else {
        role.account.clone()
    };
    Ok(ro3_db::EconomyCommit {
        operation_id: source_key.to_string(),
        actor_account,
        actor_role: role_id,
        command_kind: command_kind.to_string(),
        request_fingerprint: request_fingerprint.clone(),
        source_key: source_key.to_string(),
        intent_hash: request_fingerprint,
        intent_payload,
        outcome,
        child_receipts: Vec::new(),
        before_revisions: serde_json::json!({
            "Territory": glory_state_revision(before_state),
            "Bag": before_bag,
        })
        .to_string(),
        after_revisions: serde_json::json!({
            "Territory": glory_state_revision(Some(after_state)),
            "Bag": after_bag,
        })
        .to_string(),
        leg_count,
        effective_utc_ms: now_ms,
    })
}

fn replayed_glory_outcome(
    conn: &rusqlite::Connection,
    source_key: &str,
    role_id: i64,
    request_fingerprint: &str,
) -> Result<Option<Vec<u8>>, GloryRewardBoundaryError> {
    use rusqlite::OptionalExtension;
    let existing: Option<(String, String, i64, String, String, Vec<u8>)> = conn
        .query_row(
            "SELECT operation_id, source_key, actor_role, request_fingerprint, intent_hash, outcome
             FROM operation_receipt WHERE operation_id = ?1",
            [source_key],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .optional()?;
    if let Some((
        operation_id,
        stored_source,
        actor_role,
        stored_fingerprint,
        intent_hash,
        outcome,
    )) = existing
    {
        if operation_id != source_key
            || stored_source != source_key
            || actor_role != role_id
            || stored_fingerprint != request_fingerprint
            || intent_hash != request_fingerprint
        {
            return Err(GloryRewardBoundaryError::ReplayConflict(
                "source key is bound to different request semantics".into(),
            ));
        }
        return Ok(Some(outcome));
    }
    let claimed: Option<String> = conn
        .query_row(
            "SELECT operation_id FROM operation_source WHERE source_key = ?1",
            [source_key],
            |row| row.get(0),
        )
        .optional()?;
    if claimed.is_some() {
        return Err(GloryRewardBoundaryError::ReplayConflict(
            "source key is claimed without a matching receipt".into(),
        ));
    }
    Ok(None)
}

fn glory_request_fingerprint(intent: &Value) -> Result<String, GloryRewardBoundaryError> {
    use sha2::{Digest, Sha256};
    let bytes = serde_json::to_vec(intent)
        .map_err(|error| GloryRewardBoundaryError::Storage(error.to_string()))?;
    Ok(hex::encode(Sha256::digest(bytes)))
}

fn resolve_glory_reward_plan(
    data: &GameData,
    obligation: &RankRewardObligation,
    role: &GloryRewardRole,
    open_day: i64,
) -> Option<crate::awards::Plan> {
    let open_day = i32::try_from(open_day).ok()?;
    let default_award = data
        .row("MultiverseGroupConfig", obligation.raw_award_group)
        .map(|row| int(row, "_iValue_default"))
        .unwrap_or(0);
    if default_award == obligation.resolved_award_id {
        return crate::awards::resolve(
            data,
            obligation.raw_award_group,
            role.level,
            role.career,
            open_day,
            &mut rand::thread_rng(),
        )
        .ok();
    }
    // `awards::resolve` selects the default row only. For a playbook override,
    // accept the existing fixed-mail subset rather than silently paying default goods.
    let attachments = season_mail_attachments(data, obligation.resolved_award_id).ok()?;
    Some(crate::awards::Plan {
        grants: attachments
            .into_iter()
            .map(|attachment| crate::awards::Grant {
                entry: attachment.entry,
                count: attachment.count,
                bind: 0,
            })
            .collect(),
    })
}

fn glory_bag_capacity_ok(
    data: &GameData,
    before: &[ro3_db::ItemRow],
    after: &[ro3_db::ItemRow],
) -> bool {
    for pack in 1..=5 {
        let capacity = data
            .row("BackpackConfig", pack)
            .map(|row| int(row, "_iTabCapacity"))
            .unwrap_or(0);
        let occupied = |bag: &[ro3_db::ItemRow]| {
            bag.iter()
                .filter(|item| item.grid == 0 && item.pack == pack as i32)
                .count() as i64
        };
        let before = occupied(before);
        let after = occupied(after);
        if (capacity <= 0 || after > capacity) && after > before {
            return false;
        }
    }
    true
}

fn apply_glory_reward_plan(
    data: &GameData,
    role: &GloryRewardRole,
    open_day: i64,
    plan: &crate::awards::Plan,
    items: &mut Vec<ro3_db::ItemRow>,
    currency: &mut Vec<(i32, i64)>,
) -> Result<ro3_data::progress::Progress, i32> {
    if plan.grants.is_empty() {
        return Err(ERROR_REWARD_MISSING);
    }
    let before = items.clone();
    let mut base_exp = 0_i64;
    let mut ordinary = Vec::new();
    for grant in &plan.grants {
        if grant.bind != 0
            || grant.entry == 101
            || (104..=107).contains(&grant.entry)
            || (grant.entry != 100 && data.row("ItemConfig", i64::from(grant.entry)).is_none())
        {
            return Err(ERROR_REWARD_MISSING);
        }
        if grant.entry == 100 {
            base_exp = base_exp.checked_add(grant.count).ok_or(ERROR_PARAMETER)?;
        } else {
            ordinary.push((i64::from(grant.entry), grant.count));
        }
    }
    crate::grant_items(data, items, currency, &ordinary);
    if !glory_bag_capacity_ok(data, &before, items) {
        return Err(crate::progression::ERROR_BAG_FULL);
    }
    Ok(data.apply_exp_on_day(
        role.career,
        ro3_data::progress::Progress {
            level: role.level,
            exp: role.exp,
            job_level: role.job_level,
            job_exp: role.job_exp,
        },
        base_exp,
        0,
        open_day,
    ))
}

/// One combat meeting's currency-15 grant and territory state commit in the same
/// asynchronous writer transaction. `expected` is the previously observed role
/// blob; a stale value fails closed instead of overwriting a newer season state.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn award_glory_with_economy(
    db: &ro3_db::Db,
    data: Arc<GameData>,
    config: &BattleGloryConfig,
    role_id: i64,
    epoch: &str,
    day: i64,
    event: GloryEvent,
    source_key: &str,
    expected: Option<Vec<u8>>,
    now_ms: i64,
) -> Result<GloryAwardOutcome, GloryRewardBoundaryError> {
    if role_id <= 0 || epoch.is_empty() || source_key.is_empty() {
        return Err(GloryRewardBoundaryError::Storage(
            "invalid Battle Merit award request".into(),
        ));
    }
    if data
        .as_ref()
        .row("ItemConfig", GLORY_CURRENCY)
        .is_none_or(|row| ro3_data::int(row, "_iType") != 1)
    {
        return Err(GloryRewardBoundaryError::Storage(
            "Battle Merit currency 15 is not configured as currency".into(),
        ));
    }
    let intent = serde_json::json!({
        "Epoch": epoch,
        "Role": role_id,
        "Kind": event.kind.as_i32(),
        "Other": event.other_role,
        "Base": event.base_points,
        "PowerDifference": event.power_difference,
    });
    let request_fingerprint = glory_request_fingerprint(&intent)?;
    let config = config.clone();
    let source_key = source_key.to_string();
    let epoch = epoch.to_string();
    db.write(move |conn| {
        (|| -> Result<GloryAwardOutcome, GloryRewardBoundaryError> {
            if let Some(outcome) =
                replayed_glory_outcome(conn, &source_key, role_id, &request_fingerprint)?
            {
                return serde_json::from_slice(&outcome)
                    .map_err(|error| GloryRewardBoundaryError::Storage(error.to_string()));
            }
            let current = load_territory_role_bytes(conn, role_id)?;
            if current != expected {
                return Err(GloryRewardBoundaryError::CasConflict);
            }
            let role = load_glory_reward_role(conn, role_id)?;
            let mut state = match &current {
                Some(bytes) => GloryRoleState::decode_json(bytes)?,
                None => GloryRoleState::default(),
            };
            let outcome = state.award_glory(&config, &epoch, day, event, |_| Ok(()))?;
            let encoded = state.encode_json()?;
            let (mut items, mut currency) = load_glory_bag(conn, role_id)?;
            let before_bag = glory_bag_revision(&items, &currency);
            let bag_changed = matches!(outcome, GloryAwardOutcome::Awarded { .. });
            if let GloryAwardOutcome::Awarded { points, .. } = outcome {
                crate::grant_items(
                    data.as_ref(),
                    &mut items,
                    &mut currency,
                    &[(GLORY_CURRENCY, points)],
                );
            }
            let after_bag = glory_bag_revision(&items, &currency);
            let receipt = glory_economy_commit(
                &source_key,
                &role,
                role_id,
                "cd13e/battle-glory",
                intent,
                serde_json::to_vec(&outcome).unwrap_or_default(),
                expected.as_deref(),
                &encoded,
                &before_bag,
                &after_bag,
                if bag_changed { 2 } else { 1 },
                now_ms,
            )?;
            match ro3_db::append_economy_receipt_in(conn, &receipt)? {
                ro3_db::EconomyAppend::Committed(_) => {}
                ro3_db::EconomyAppend::Replay(receipt) => {
                    return serde_json::from_slice(&receipt.outcome)
                        .map_err(|error| GloryRewardBoundaryError::Storage(error.to_string()));
                }
            }
            save_territory_role_bytes(conn, role_id, expected, &encoded)?;
            if bag_changed {
                replace_glory_bag(conn, role_id, &items, &currency)?;
            }
            Ok(outcome)
        })()
        .map_err(glory_boundary_to_db)
    })
    .await
    .map_err(GloryRewardBoundaryError::from)
}

/// Async combat adapter: maps nothing and invents nothing, but binds one mapped
/// meeting to its stable request key and commits currency/state/receipt atomically.
/// Retrying the same `award` replays the original outcome before the stale-CAS check.
#[allow(clippy::too_many_arguments)]
pub async fn award_glory_combat_award(
    db: &ro3_db::Db,
    data: Arc<GameData>,
    config: &BattleGloryConfig,
    epoch: &str,
    day: i64,
    award: &GloryCombatAward,
    expected: Option<Vec<u8>>,
    now_ms: i64,
) -> Result<GloryAwardOutcome, GloryRewardBoundaryError> {
    if award.event_id <= 0 || award.role_id <= 0 || award.event.other_role <= 0 {
        return Err(GloryRewardBoundaryError::Storage(
            "invalid mapped Battle Merit combat award".into(),
        ));
    }
    award_glory_with_economy(
        db,
        data,
        config,
        award.role_id,
        epoch,
        day,
        award.event,
        &award.request_key(),
        expected,
        now_ms,
    )
    .await
}

/// One 83400 level's AwardConfig goods, claimed marker, progression and economy
/// receipt commit atomically. The stable `battle-merit-rank` source key replays a
/// successful request without applying the goods twice.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn claim_glory_rank_reward_with_economy(
    db: &ro3_db::Db,
    data: Arc<GameData>,
    config: &BattleGloryConfig,
    rewards: &SeasonRewardConfig,
    role_id: i64,
    epoch: &str,
    day: i64,
    playbook: i32,
    function_open: bool,
    level: i64,
    expected: Option<Vec<u8>>,
    open_day: i64,
    now_ms: i64,
) -> Result<i32, GloryRewardBoundaryError> {
    if role_id <= 0 || epoch.is_empty() || level <= 0 {
        return Err(GloryRewardBoundaryError::Storage(
            "invalid Battle Merit rank claim".into(),
        ));
    }
    let source_key = rank_reward_key(role_id, epoch, level);
    let intent = serde_json::json!({
        "Epoch": epoch,
        "Role": role_id,
        "Level": level,
        "PlayBook": playbook,
    });
    let request_fingerprint = glory_request_fingerprint(&intent)?;
    let config = config.clone();
    let rewards = rewards.clone();
    let epoch = epoch.to_string();
    db.write(move |conn| {
        (|| -> Result<i32, GloryRewardBoundaryError> {
            if let Some(outcome) =
                replayed_glory_outcome(conn, &source_key, role_id, &request_fingerprint)?
            {
                return serde_json::from_slice(&outcome)
                    .map_err(|error| GloryRewardBoundaryError::Storage(error.to_string()));
            }
            let current = load_territory_role_bytes(conn, role_id)?;
            if current != expected {
                return Err(GloryRewardBoundaryError::CasConflict);
            }
            let role = load_glory_reward_role(conn, role_id)?;
            let mut state = match &current {
                Some(bytes) => GloryRoleState::decode_json(bytes)?,
                None => GloryRoleState::default(),
            };
            let mut obligation = None;
            let response = state.claim_rank_rewards(
                &config,
                &rewards,
                &epoch,
                day,
                playbook,
                function_open,
                &[level],
                |item| {
                    obligation = Some(item.clone());
                    Ok(())
                },
            )?;
            let result = response
                .receive_result
                .get(&level)
                .copied()
                .unwrap_or(response.result);
            if result != 0 {
                return Ok(result);
            }
            let obligation = obligation.ok_or_else(|| {
                GloryRewardBoundaryError::Storage("rank claim produced no award obligation".into())
            })?;
            let Some(plan) = resolve_glory_reward_plan(data.as_ref(), &obligation, &role, open_day)
            else {
                return Ok(ERROR_REWARD_MISSING);
            };
            let (mut items, mut currency) = load_glory_bag(conn, role_id)?;
            let before_bag = glory_bag_revision(&items, &currency);
            let progress = match apply_glory_reward_plan(
                data.as_ref(),
                &role,
                open_day,
                &plan,
                &mut items,
                &mut currency,
            ) {
                Ok(progress) => progress,
                Err(ERROR_REWARD_MISSING) => return Ok(ERROR_REWARD_MISSING),
                Err(_) => return Ok(ERROR_UNKNOWN),
            };
            let after_bag = glory_bag_revision(&items, &currency);
            let encoded = state.encode_json()?;
            let receipt = glory_economy_commit(
                &source_key,
                &role,
                role_id,
                "cd13e/battle-glory-rank",
                intent,
                serde_json::to_vec(&0_i32).unwrap_or_default(),
                expected.as_deref(),
                &encoded,
                &before_bag,
                &after_bag,
                plan.grants.len() as i64 + 1,
                now_ms,
            )?;
            match ro3_db::append_economy_receipt_in(conn, &receipt)? {
                ro3_db::EconomyAppend::Committed(_) => {}
                ro3_db::EconomyAppend::Replay(receipt) => {
                    return serde_json::from_slice(&receipt.outcome)
                        .map_err(|error| GloryRewardBoundaryError::Storage(error.to_string()));
                }
            }
            save_territory_role_bytes(conn, role_id, expected, &encoded)?;
            replace_glory_bag(conn, role_id, &items, &currency)?;
            let changed = conn.execute(
                "UPDATE role SET level = ?1, exp = ?2, job_level = ?3, job_exp = ?4 WHERE id = ?5",
                rusqlite::params![
                    progress.level,
                    progress.exp,
                    progress.job_level,
                    progress.job_exp,
                    role_id
                ],
            )?;
            if changed != 1 {
                return Err(GloryRewardBoundaryError::Storage(
                    "role disappeared during rank reward".into(),
                ));
            }
            Ok(0)
        })()
        .map_err(glory_boundary_to_db)
    })
    .await
    .map_err(GloryRewardBoundaryError::from)
}

fn game_day(config: &crate::WorldConfig, now_secs: u64) -> i64 {
    ro3_data::GameData::server_day(config.server_open_time_secs, now_secs)
}

impl LoopState {
    fn territory_season_store(&self) -> TerritorySeasonStore {
        TerritorySeasonStore::new(Arc::clone(self.roles.db()))
    }

    /// The existing pure clock, anchored to durable server-open time. Playbook
    /// 101 is the only clock supported by the audited SeasonService rules.
    fn territory_season_clock(&self) -> Result<TerritorySeasonClock, TerritoryClockError> {
        TerritorySeasonClock::from_data(
            self.world_data.data(),
            self.config.server_open_time_secs as i64,
            TERRITORY_PLAYBOOK,
            self.config.utc_offset_seconds,
            OpenContentOptions::default(),
        )
    }

    /// Reconciles the persisted world epoch and retries all pending season mail.
    /// Call from the world tick. The upstream 60-second retry delay is transient
    /// service state, kept thread-local because the gameplay loop is single-threaded.
    pub(crate) async fn tick_territory_season(&self) {
        thread_local! {
            static NEXT_SCAN_MS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
        }
        let now = crate::now_ms();
        let due = NEXT_SCAN_MS.with(|next| {
            if now < next.get() {
                false
            } else {
                next.set(now.saturating_add(60_000));
                true
            }
        });
        if !due {
            return;
        }
        let result = self.tick_territory_season_inner().await;
        if let Err(error) = result {
            warn!(%error, "territory season tick failed closed; pending work retained");
        }
    }

    async fn tick_territory_season_inner(&self) -> Result<(), String> {
        if !self.world_data.data().has_table("BattleGloryDan") {
            return Ok(());
        }
        let now = crate::now_secs() as i64;
        let clock = self
            .territory_season_clock()
            .map_err(|error| error.to_string())?;
        let epoch = clock.epoch_at(now);
        let store = self.territory_season_store();
        let observed = store
            .load_world()
            .await
            .map_err(|error| error.to_string())?;
        let world_bytes = match observed {
            Some(bytes) => bytes,
            None => {
                let mut world = SeasonWorldState::default();
                world
                    .transition_to(&epoch, None)
                    .map_err(|error| error.to_string())?;
                let bytes = world.encode_json().map_err(|error| error.to_string())?;
                store
                    .save_world(None, bytes.clone())
                    .await
                    .map_err(|error| error.to_string())?;
                bytes
            }
        };
        let mut world =
            SeasonWorldState::decode_json(&world_bytes).map_err(|error| error.to_string())?;
        if world.epoch != epoch {
            let archive = store
                .load_archive(&epoch)
                .await
                .map_err(|error| error.to_string())?;
            let previous_epoch = world.epoch.clone();
            world
                .transition_to(&epoch, archive.as_deref())
                .map_err(|error| error.to_string())?;
            let next = world.encode_json().map_err(|error| error.to_string())?;
            store
                .save_world_with_archive(
                    Some(world_bytes.clone()),
                    Some((previous_epoch, world_bytes.clone())),
                    next,
                )
                .await
                .map_err(|error| error.to_string())?;
            self.glory_leaderboard.invalidate();
        }
        let Some(mail) = self.config.mail.clone() else {
            return Ok(());
        };
        let rewards = SeasonRewardConfig::from_data(self.world_data.data());
        let observed = store
            .load_world()
            .await
            .map_err(|error| error.to_string())?;
        if let Some(bytes) = observed {
            settle_persisted_seasons(
                &store,
                bytes,
                &rewards,
                clock.playbook(),
                self.world_data.data(),
                &mail,
            )
            .await
            .map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    /// 5001 asset sync. Corrupt state emits no dataset (never an empty success).
    pub(crate) async fn sync_glory(&mut self, session_id: u64) -> bool {
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return false;
        };
        let result = self.sync_glory_inner(session_id, role_id).await;
        match result {
            Ok(true) => true,
            Ok(false) => false,
            Err(error) => {
                warn!(role = role_id, %error, "Battle Merit sync failed closed");
                false
            }
        }
    }

    async fn sync_glory_inner(&mut self, session_id: u64, role_id: i64) -> Result<bool, String> {
        let config = BattleGloryConfig::from_data(self.world_data.data());
        let store = self.territory_season_store();
        let raw = store
            .load_role(role_id)
            .await
            .map_err(|error| error.to_string())?;
        let state = match &raw {
            Some(bytes) => GloryRoleState::decode_json(bytes).map_err(|error| error.to_string())?,
            None => GloryRoleState::default(),
        };
        let clock = self
            .territory_season_clock()
            .map_err(|error| error.to_string())?;
        let now = crate::now_secs() as i64;
        let epoch = clock.epoch_at(now);
        let board = self
            .glory_leaderboard
            .snapshot(&epoch)
            .await
            .map_err(|error| error.to_string())?;
        let board_place = i32::try_from(board.rank_of(role_id)).unwrap_or(0);
        let info = state
            .glory_info(
                &epoch,
                game_day(&self.config, crate::now_secs()),
                &config,
                board_place,
            )
            .map_err(|error| error.to_string())?;
        let version = self.next_sync_version(session_id, GLORY_SYNC_MESSAGE);
        let message = glory_sync(&info, version);
        self.send_game(session_id, GLORY_SYNC_MESSAGE, &message);
        Ok(true)
    }

    /// Existing lib.rs route entry. The callback parameter is retained for source
    /// compatibility with the old stub, but delivery always uses the atomic
    /// AwardConfig/role/economy boundary below; no synchronous callback is run.
    pub(crate) async fn claim_glory_rank_rewards<F>(
        &mut self,
        session_id: u64,
        body: &[u8],
        _deliver: F,
    ) -> Result<(), String>
    where
        F: FnMut(&RankRewardObligation) -> Result<(), RewardApplyError>,
    {
        self.claim_glory_rank_rewards_with_awards(session_id, body)
            .await
    }

    /// 83400 adapter: each level resolves through the existing awards/rules path,
    /// then bag/currency/progression, claimed state and economy receipt commit in
    /// one asynchronous writer transaction. Successful source keys replay safely.
    pub(crate) async fn claim_glory_rank_rewards_with_awards(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        use prost::Message;
        let request = ro3_proto::romsg::BattleGloryRankRewardReq::decode(body)
            .map_err(|_| "bad BattleGloryRankRewardReq")?;
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return Ok(());
        };
        let clock = self
            .territory_season_clock()
            .map_err(|error| error.to_string())?;
        let now = crate::now_secs() as i64;
        let epoch = clock.epoch_at(now);
        let day = game_day(&self.config, crate::now_secs());
        let config = BattleGloryConfig::from_data(self.world_data.data());
        let rewards = SeasonRewardConfig::from_data(self.world_data.data());
        let function_open = self.role_function_open(&role, GLORY_FUNCTION);
        let levels = request
            .rank_reward
            .keys()
            .copied()
            .map(i64::from)
            .collect::<Vec<_>>();
        let mut response = BattleGloryRankRewardResponse::default();
        if levels.is_empty() || levels.len() > config.ranks.len() {
            response.result = ERROR_PARAMETER;
        } else {
            let store = self.territory_season_store();
            for level in levels {
                let raw = store
                    .load_role(role.row.id)
                    .await
                    .map_err(|error| error.to_string())?;
                let result = match claim_glory_rank_reward_with_economy(
                    self.roles.db(),
                    self.world_data.data().clone(),
                    &config,
                    &rewards,
                    role.row.id,
                    &epoch,
                    day,
                    clock.playbook(),
                    function_open,
                    level,
                    raw,
                    day,
                    crate::now_ms() as i64,
                )
                .await
                {
                    Ok(result) => result,
                    Err(error) => {
                        warn!(role = role.row.id, level, %error, "Battle Merit rank reward failed closed");
                        ERROR_UNKNOWN
                    }
                };
                response.receive_result.insert(level, result);
                if result != 0 && response.result == 0 {
                    response.result = result;
                }
            }
        }
        if let Err(error) = self.refresh_glory_role_assets(role.row.id).await {
            warn!(role = role.row.id, %error, "Battle Merit committed but memory refresh failed");
        }
        let response = glory_reward_response(&response);
        self.send_game(session_id, GLORY_RANK_REWARD_MESSAGE, &response);
        self.sync_glory(session_id).await;
        Ok(())
    }

    /// Maps one already-qualified kill/death/assist meeting through the configured
    /// map base, derives its stable combat request key, then uses the same atomic
    /// award path as [`Self::award_role_glory_with_key`].
    pub(crate) async fn award_role_glory_event(
        &mut self,
        event_id: i64,
        scene_entry: i64,
        role_id: i64,
        other_role: i64,
        kind: GloryKind,
        power_difference: Option<i64>,
    ) -> Result<GloryAwardOutcome, String> {
        let config = BattleGloryConfig::from_data(self.world_data.data());
        let award = map_glory_combat_award(
            &config,
            event_id,
            scene_entry,
            role_id,
            other_role,
            kind,
            power_difference,
        )
        .map_err(|error| error.to_string())?;
        self.award_role_glory_with_key(role_id, &award.request_key(), award.event)
            .await
    }

    /// One combat meeting -> currency 15 + glory state + economy receipt in one
    /// asynchronous writer transaction. `request_key` must uniquely identify the
    /// meeting; retries with the same key replay without awarding twice.
    pub(crate) async fn award_role_glory_with_key(
        &mut self,
        role_id: i64,
        request_key: &str,
        event: GloryEvent,
    ) -> Result<GloryAwardOutcome, String> {
        let role = self
            .sessions
            .values()
            .find_map(|session| session.role.as_ref())
            .filter(|role| role.row.id == role_id)
            .cloned()
            .ok_or_else(|| "Battle Merit earner is not loaded".to_string())?;
        if !self.role_function_open(&role, GLORY_FUNCTION) {
            return Err("Battle Merit function is locked".into());
        }
        let clock = self
            .territory_season_clock()
            .map_err(|error| error.to_string())?;
        let config = BattleGloryConfig::from_data(self.world_data.data());
        let store = self.territory_season_store();
        let raw = store
            .load_role(role_id)
            .await
            .map_err(|error| error.to_string())?;
        let now = crate::now_secs() as i64;
        let outcome = award_glory_with_economy(
            self.roles.db(),
            self.world_data.data().clone(),
            &config,
            role_id,
            &clock.epoch_at(now),
            game_day(&self.config, crate::now_secs()),
            event,
            request_key,
            raw,
            crate::now_ms() as i64,
        )
        .await
        .map_err(|error| error.to_string())?;
        if let Err(error) = self.refresh_glory_role_assets(role_id).await {
            warn!(role = role_id, %error, "Battle Merit committed but memory refresh failed");
        }
        self.glory_leaderboard.invalidate();
        Ok(outcome)
    }

    async fn refresh_glory_role_assets(&mut self, role_id: i64) -> Result<(), String> {
        let Some(row) = self
            .roles
            .get(role_id)
            .await
            .map_err(|error| error.to_string())?
        else {
            return Ok(());
        };
        let items = self
            .roles
            .load_items(role_id)
            .await
            .map_err(|error| error.to_string())?;
        let currency = self
            .roles
            .load_currency(role_id)
            .await
            .map_err(|error| error.to_string())?;
        for session in self.sessions.values_mut() {
            if session
                .role
                .as_ref()
                .is_some_and(|role| role.row.id == role_id)
            {
                let role = session.role.as_mut().expect("checked above");
                role.row = row.clone();
                role.items = items.clone();
                role.currency = currency.clone();
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_ROOT: AtomicU64 = AtomicU64::new(0);

    fn data_with(tables: Value) -> GameData {
        let path = std::env::temp_dir().join(format!(
            "ro3-territory-season-{}-{}",
            std::process::id(),
            NEXT_ROOT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(path.join("config")).unwrap();
        for (name, value) in tables.as_object().unwrap() {
            std::fs::write(
                path.join("config").join(format!("{name}.json")),
                serde_json::to_vec(value).unwrap(),
            )
            .unwrap();
        }
        let data = GameData::load(&path);
        let _ = std::fs::remove_dir_all(path);
        data
    }

    fn glory_tables(daily_limit: Option<i64>) -> Value {
        let public_params = match daily_limit {
            Some(limit) => serde_json::json!({ "BattleGloryDailyLimit": limit }),
            None => serde_json::json!({}),
        };
        serde_json::json!({
            "BattleGloryDan": [
                {"_iID": 1, "_iGloryCondition": 10, "_iNormalRewardGroup": 0, "_iRankCondition": 0},
                {"_iID": 2, "_iGloryCondition": 20, "_iNormalRewardGroup": 7, "_iRankCondition": 0},
                {"_iID": 3, "_iGloryCondition": 0, "_iNormalRewardGroup": 7, "_iRankCondition": 0},
                {"_iID": 4, "_iGloryCondition": 0, "_iNormalRewardGroup": 7, "_iRankCondition": 5}
            ],
            "BattleGloryKillDif": [
                {"_iID": 1, "_iCount": 1, "_iCoe": 10000},
                {"_iID": 2, "_iCount": 2, "_iCoe": 5000},
                {"_iID": 3, "_iCount": 3, "_iCoe": 0}
            ],
            "BattleGloryDeathDif": [
                {"_iID": 1, "_iCount": 1, "_iCoe": 10000},
                {"_iID": 2, "_iCount": 2, "_iCoe": 2500}
            ],
            "BattleGloryPowerDif": [
                {"_iID": 1, "_iBattle": 100, "_iCoe": 15000},
                {"_iID": 2, "_iBattle": -100, "_iCoe": 5000},
                {"_iID": 3, "_iBattle": -300, "_iCoe": 0}
            ],
            "BattleGloryBase": {
                "30301": {"_iID": 30301, "_iKillBase": 150, "_iAssistBase": 100, "_iDeathBase": 100}
            },
            "PublicParamConfig": public_params,
            "MultiverseGroupConfig": {
                "7": {"_iID": 7, "_itype": 0, "_iValue_101": 77, "_iValue_default": 66},
                "500": {"_iID": 500, "_itype": 0, "_iValue_101": 600, "_iValue_default": 599},
                "501": {"_iID": 501, "_itype": 0, "_iValue_102": 601}
            },
            "AwardConfig": {
                "77": [{"_kAward": [[1001, 1, 0]]}],
                "66": [{"_kAward": [[1001, 1, 0]]}],
                "600": [{"_kAward": [[1002, 1, 0]]}],
                "599": [{"_kAward": [[1002, 1, 0]]}],
                "601": [{"_kAward": [[1003, 1, 0]]}]
            },
            "SiegeSettlementHonorAward": {
                "1": {"_kRank": [1, 2], "_kMultiverseArray": [101], "_iAwardGroupID": 500},
                "2": {"_kRank": [3, 3], "_kMultiverseArray": [102], "_iAwardGroupID": 501}
            }
        })
    }

    fn clock_tables(invalid: bool) -> Value {
        const START: i64 = 1_000_000;
        let end = if invalid { 10 } else { 20 };
        serde_json::json!({
            "MultiverseMainStage": {
                "1": {"_iID": 1, "_iSeasonNum": 1, "_iStartTime": 1, "_iMainStageLength": 10}
            },
            "MultiverseStage": {
                "101001": {"_iID": 101001, "_iMultiverseID": 101, "_iPlace": 1, "_iOpenTime": [3, 0], "_iEndTime": [3, 100000]},
                "101002": {"_iID": 101002, "_iMultiverseID": 101, "_iPlace": 2, "_iOpenTime": [9, 101001, 5], "_iEndTime": [9, 101001, 105]}
            },
            "TerritoryWarStageConfig": [
                {"_iStageID": 1, "_iStageType": 4, "_iTimeLimitID": 1, "_iResultRule": 11},
                {"_iStageID": 9, "_iStageType": 6, "_iTimeLimitID": 2, "_iResultRule": 12},
                {"_iStageID": 10, "_iStageType": 10, "_iTimeLimitID": 3, "_iResultRule": 13}
            ],
            "TimeLimitConfig": {
                "1": {"_iTimeLimitId": 1, "_iGreenWichStart": START + 110000, "_iGreenWichEnd": START + 111000, "_iServerOpenStart": 5, "_iServerOpenEnd": 6},
                "2": {"_iTimeLimitId": 2, "_iServerOpenStart": 10, "_iServerOpenEnd": end},
                "3": {"_iTimeLimitId": 3, "_iSeasonStartStageInfo": "1|0", "_iSeasonStartStateInfoTime": 42, "_iSeasonEndStageInfo": "2|0", "_iSeasonEndStateInfoTime": 84}
            }
        })
    }

    #[test]
    fn season_clock_resolves_boundaries_cycles_and_epoch() {
        const START: i64 = 1_000_000;
        let data = data_with(clock_tables(false));
        assert_eq!(season_break_time(&data, START), START + 10 * 86_400);
        let stage_times =
            parse_season_stage_times(&data, START, 101, season_break_time(&data, START), 0)
                .unwrap();
        assert_eq!(
            stage_times,
            vec![
                SeasonStageTime {
                    stage_id: 101001,
                    start_time: START,
                    end_time: START + 100_000,
                },
                SeasonStageTime {
                    stage_id: 101002,
                    start_time: START + 100_005,
                    end_time: START + 100_105,
                },
            ]
        );

        let open_content = OpenContentOptions::default();
        let clock = TerritorySeasonClock::from_data(&data, START, 101, 0, open_content).unwrap();
        assert_eq!(clock.base_stages().len(), 3);
        // Absolute Greenwich beats server-open; server-open uses SeasonStart; season-stage uses resolved times.
        assert_eq!(
            clock.base_stages()[0],
            TerritoryStage {
                id: 9,
                stage_type: 6,
                round: 2,
                result_rule: 12,
                start_time: START + 10,
                end_time: START + 20,
            }
        );
        assert_eq!(
            clock.base_stages()[1],
            TerritoryStage {
                id: 10,
                stage_type: 10,
                round: 2,
                result_rule: 13,
                start_time: START + 42,
                end_time: START + 100_084,
            }
        );
        assert_eq!(
            clock.base_stages()[2],
            TerritoryStage {
                id: 1,
                stage_type: 4,
                round: 1,
                result_rule: 11,
                start_time: START + 110_000,
                end_time: START + 111_000,
            }
        );

        // Start inclusive, end exclusive, and off-season fill uses prior end / next start.
        assert_eq!(
            clock.current(START + 9),
            TerritoryStage {
                id: 0,
                stage_type: 0,
                round: 2,
                result_rule: 0,
                start_time: START,
                end_time: START + 10,
            }
        );
        assert_eq!(clock.current(START + 10).id, 9);
        assert_eq!(clock.current(START + 19).id, 9);
        assert_eq!(
            clock.current(START + 20),
            TerritoryStage {
                id: 0,
                stage_type: 0,
                round: 2,
                result_rule: 0,
                start_time: START + 20,
                end_time: START + 42,
            }
        );
        assert_eq!(clock.current(START + 42).id, 10);
        assert_eq!(clock.current(START + 100_083).id, 10);
        assert_eq!(
            clock.current(START + 100_084),
            TerritoryStage {
                id: 0,
                stage_type: 0,
                round: 2,
                result_rule: 0,
                start_time: START + 100_084,
                end_time: START + 110_000,
            }
        );
        assert_eq!(
            clock.current(START + 111_000),
            TerritoryStage {
                id: 0,
                stage_type: OFF_SEASON_STAGE_TYPE,
                round: 1,
                result_rule: 0,
                start_time: START + 111_000,
                end_time: START + 111_000,
            }
        );
        assert_eq!(clock.round_stage_for_cycle(0, 2, &[10]).unwrap().id, 10);

        // Without OpenContent there is no repeat cycle.
        assert_eq!(clock.cycle_at(START + 110_999), 0);
        assert_eq!(clock.cycle_at(START + 111_000), 0);
        assert_eq!(clock.epoch_at(START + 110_999), format!("{START}:101"));
        assert_eq!(clock.epoch_at(START + 111_000), format!("{START}:101"));
        // OpenContent repeat: exported block ends at max end; the next gap belongs to cycle 1.
        let repeated = TerritorySeasonClock::from_data(
            &data,
            START,
            101,
            0,
            OpenContentOptions {
                enabled: true,
                territory_war_cycle_days: 14,
            },
        )
        .unwrap();
        let period = 14 * 86_400;
        assert_eq!(repeated.cycle_at(START + 110_999), 0);
        assert_eq!(repeated.cycle_at(START + 111_000), 1);
        assert_eq!(repeated.epoch_at(START + 111_000), format!("{START}:101:1"));
        assert_eq!(repeated.cycle_at(START + 10 + period), 1);
        let repeated_stage = repeated.current(START + 10 + period);
        assert_eq!(repeated_stage.id, 9);
        assert_eq!(repeated_stage.start_time, START + 10 + period);
        assert_eq!(
            repeated.epoch_at(START + 10 + period),
            format!("{START}:101:1")
        );

        // Other playbooks are off-season; invalid stage windows fail closed.
        let other = TerritorySeasonClock::from_data(&data, START, 102, 0, open_content).unwrap();
        assert_eq!(other.current(START + 10), TerritoryStage::off_season());
        assert_eq!(
            TerritorySeasonClock::from_data(
                &data_with(clock_tables(true)),
                START,
                101,
                0,
                open_content
            ),
            Err(TerritoryClockError::InvalidStageTime {
                stage_id: 9,
                time_limit_id: 2,
            })
        );
    }

    #[test]
    fn battle_glory_rules_match_upstream_tables_and_daily_cap() {
        let data = data_with(glory_tables(Some(100)));
        let config = BattleGloryConfig::from_data(&data);
        assert_eq!(config.ranks.len(), 4);
        assert_eq!(config.rank_for(0), 1);
        assert_eq!(config.rank_for(9), 1);
        assert_eq!(config.rank_for(10), 2);
        assert_eq!(config.rank_for(29), 2);
        assert_eq!(config.rank_for(30), 3);
        assert_eq!(config.rank_for(1_000_000), 3);
        assert_eq!(config.points(GloryKind::Kill, 100, 1, Some(0)), 100);
        assert_eq!(config.points(GloryKind::Kill, 100, 2, Some(0)), 50);
        assert_eq!(config.points(GloryKind::Kill, 100, 3, Some(0)), 0);
        assert_eq!(config.points(GloryKind::Assist, 100, 7, Some(0)), 0);
        assert_eq!(config.points(GloryKind::Death, 100, 2, None), 25);
        assert_eq!(config.points(GloryKind::Kill, 100, 1, Some(150)), 150);
        assert_eq!(config.points(GloryKind::Kill, 100, 1, Some(-150)), 50);
        assert_eq!(config.points(GloryKind::Kill, 100, 1, Some(-300)), 0);
        assert_eq!(config.points(GloryKind::Kill, 100, 1, Some(99)), 100);

        assert_eq!(BattleGloryConfig::cap_with_limit(40, 0, 100), 40);
        assert_eq!(BattleGloryConfig::cap_with_limit(40, 90, 100), 10);
        assert_eq!(BattleGloryConfig::cap_with_limit(40, 100, 100), 0);
        assert_eq!(BattleGloryConfig::cap_with_limit(40, 1_000, 0), 40);
        assert_eq!(BattleGloryConfig::cap_with_limit(-5, 0, 100), 0);
        assert_eq!(config.cap(40, 0), 40);
        assert_eq!(config.cap(40, 90), 10);
        assert_eq!(config.cap(40, 100), 0);

        let map = config.map_base(30301).unwrap();
        assert_eq!(map.kill_base, 150);
        assert_eq!(map.assist_base, 100);
        assert_eq!(map.death_base, 100);
        assert!(config.map_base(30302).is_none());

        let glory = BattleGloryState {
            rank: 2,
            ..BattleGloryState::new("s1")
        };
        assert_eq!(config.claim_error(2, &glory, false), ERROR_FUNCTION_LOCKED);
        assert_eq!(config.claim_error(1, &glory, true), ERROR_REWARD_MISSING);
        assert_eq!(config.claim_error(4, &glory, true), ERROR_REWARD_MISSING);
        assert_eq!(config.claim_error(3, &glory, true), ERROR_NO_RANK_REWARD);
        assert_eq!(config.claim_error(2, &glory, true), 0);
        let mut claimed = glory.clone();
        claimed.claimed.insert(2);
        assert_eq!(config.claim_error(2, &claimed, true), ERROR_REWARD_CLAIMED);

        assert!(!config.champion_possible(2));
        assert!(config.champion_possible(3));
        assert!(config.is_champion(3, 1));
        assert!(config.is_champion(3, 5));
        assert!(!config.is_champion(3, 6));
        assert!(!config.is_champion(3, 0));
        assert!(!config.is_champion(2, 1));
    }

    #[test]
    fn battle_glory_caps_rolls_cross_season_and_callback_failure() {
        let data = data_with(glory_tables(Some(200)));
        let config = BattleGloryConfig::from_data(&data);
        let mut state = GloryRoleState::default();
        let grants = std::cell::RefCell::new(Vec::new());
        let failing = std::cell::Cell::new(false);
        let mut grant = |payload: &GloryGrant| {
            if failing.get() {
                Err(RewardApplyError::Failed)
            } else {
                grants.borrow_mut().push(payload.clone());
                Ok(())
            }
        };
        let kill = |other, power| GloryEvent {
            kind: GloryKind::Kill,
            other_role: other,
            base_points: 150,
            power_difference: Some(power),
        };
        let death = |other| GloryEvent {
            kind: GloryKind::Death,
            other_role: other,
            base_points: 100,
            power_difference: None,
        };

        // First meeting: 150, day limit 200.
        assert_eq!(
            state
                .award_glory(&config, "s1", 100, kill(42, 0), &mut grant)
                .unwrap(),
            GloryAwardOutcome::Awarded {
                points: 150,
                rank: 3,
                day_gain: 150,
            }
        );
        assert_eq!(state.glory.points, 150);
        assert_eq!(state.glory.day_gain, 150);
        assert_eq!(state.glory.rank, 3);
        assert_eq!(state.glory.counts["1:42"], 1);

        // Second meeting of the same pair: 150 * 5000 / 10000 = 75, capped to 50.
        assert_eq!(
            state
                .award_glory(&config, "s1", 100, kill(42, 0), &mut grant)
                .unwrap(),
            GloryAwardOutcome::Awarded {
                points: 50,
                rank: 3,
                day_gain: 200,
            }
        );
        assert_eq!(state.glory.points, 200);
        assert_eq!(state.glory.day_gain, 200);
        assert_eq!(state.glory.counts["1:42"], 2);
        assert_eq!(grants.borrow().len(), 2);
        assert_eq!(grants.borrow()[1].amount, 50);
        assert_eq!(grants.borrow()[1].currency, GLORY_CURRENCY);

        // Third meeting scales to 0: count is still recorded, no award callback.
        assert_eq!(
            state
                .award_glory(&config, "s1", 100, kill(42, 0), &mut grant)
                .unwrap(),
            GloryAwardOutcome::ZeroPoints
        );
        assert_eq!(state.glory.counts["1:42"], 3);
        assert_eq!(grants.borrow().len(), 2);

        // Kill remains capped on the same day; its count is still recorded.
        assert_eq!(
            state
                .award_glory(&config, "s1", 100, death(7), &mut grant)
                .unwrap(),
            GloryAwardOutcome::ZeroPoints
        );
        assert_eq!(state.glory.counts["3:7"], 1);
        assert_eq!(state.glory.points, 200);

        // Callback failure (including epoch/day rollover) must not mutate state.
        let before_failure = state.clone();
        failing.set(true);
        assert_eq!(
            state
                .award_glory(&config, "s2", 101, kill(9, 0), &mut grant)
                .unwrap(),
            GloryAwardOutcome::CallbackFailed {
                points: 150,
                rank: 3,
                day_gain: 150,
            }
        );
        assert_eq!(state, before_failure);
        assert_eq!(grants.borrow().len(), 2);
        failing.set(false);

        // New day resets day gain/counts but keeps season points.
        assert_eq!(
            state
                .award_glory(&config, "s1", 101, kill(5, 0), &mut grant)
                .unwrap(),
            GloryAwardOutcome::Awarded {
                points: 150,
                rank: 3,
                day_gain: 150,
            }
        );
        assert_eq!(state.glory.day, 101);
        assert_eq!(state.glory.day_gain, 150);
        assert_eq!(state.glory.points, 350);
        assert_eq!(state.glory.counts.len(), 1);
        assert_eq!(state.glory.counts["1:5"], 1);

        // Switching to a new epoch archives s1; returning resumes it with counts/points.
        assert_eq!(
            state
                .award_glory(&config, "s2", 101, kill(6, 0), &mut grant)
                .unwrap(),
            GloryAwardOutcome::Awarded {
                points: 150,
                rank: 3,
                day_gain: 150,
            }
        );
        assert_eq!(state.glory.epoch, "s2");
        assert_eq!(state.points_for_epoch("s1"), 350);
        assert_eq!(state.points_for_epoch("s2"), 150);
        assert_eq!(state.glory_seasons["s1"].rank, 3);
        assert_eq!(state.points_for_epoch("missing"), 0);
        assert_eq!(state.points_for_epoch(""), 0);

        // Resumed s1 has day_gain 150 (limit leaves 50); same-pair count resumes at 1 -> 2 (75 -> capped 50).
        assert_eq!(
            state
                .award_glory(&config, "s1", 101, kill(5, 0), &mut grant)
                .unwrap(),
            GloryAwardOutcome::Awarded {
                points: 50,
                rank: 3,
                day_gain: 200,
            }
        );
        assert_eq!(state.glory.epoch, "s1");
        assert_eq!(state.glory.points, 400);
        assert_eq!(state.glory.counts["1:5"], 2);
        assert!(!state.glory_seasons.contains_key("s1"));
        assert_eq!(state.glory_seasons["s2"].points, 150);

        let info = state.glory_info("s1", 101, &config, 1).unwrap();
        assert_eq!(info.cur_rank_id, 3);
        assert_eq!(info.day_gain_score, 200);
        assert!(info.is_special_rank);
        assert!(info.rank_reward_receive.is_empty());
        let other_day = state.glory_info("s1", 102, &config, 0).unwrap();
        assert_eq!(other_day.day_gain_score, 0);
        assert!(!other_day.is_special_rank);
    }

    #[test]
    fn rank_reward_claims_are_once_and_callback_failure_keeps_state() {
        let data = data_with(glory_tables(None));
        let config = BattleGloryConfig::from_data(&data);
        let rewards = SeasonRewardConfig::from_data(&data);
        let base_state = GloryRoleState {
            epoch: "s1".to_string(),
            glory: BattleGloryState {
                points: 10,
                rank: 2,
                ..BattleGloryState::new("s1")
            },
            glory_seasons: BTreeMap::new(),
        };
        let mut state = base_state.clone();
        let obligations = std::cell::RefCell::new(Vec::new());
        let mut deliver = |obligation: &RankRewardObligation| {
            obligations.borrow_mut().push(obligation.clone());
            Ok(())
        };
        let response = state
            .claim_rank_rewards(&config, &rewards, "s1", 100, 101, true, &[2], &mut deliver)
            .unwrap();
        assert_eq!(response.result, 0);
        assert_eq!(response.receive_result[&2], 0);
        assert!(state.glory.claimed.contains(&2));
        assert_eq!(obligations.borrow().len(), 1);
        assert_eq!(obligations.borrow()[0].raw_award_group, 7);
        assert_eq!(obligations.borrow()[0].resolved_award_id, 77);
        assert_eq!(obligations.borrow()[0].playbook, 101);

        // Duplicate claim.
        let mut calls = 0;
        let response = state
            .claim_rank_rewards(
                &config,
                &rewards,
                "s1",
                100,
                101,
                true,
                &[2],
                &mut |_: &RankRewardObligation| {
                    calls += 1;
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(response.result, ERROR_REWARD_CLAIMED);
        assert_eq!(response.receive_result[&2], ERROR_REWARD_CLAIMED);
        assert_eq!(calls, 0);

        // Mixed refusals map each level and keep the first non-zero result.
        let mut state = base_state.clone();
        let response = state
            .claim_rank_rewards(
                &config,
                &rewards,
                "s1",
                100,
                101,
                true,
                &[1, 3, 4, 10],
                &mut |_: &RankRewardObligation| {
                    calls += 1;
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(response.result, ERROR_REWARD_MISSING);
        assert_eq!(response.receive_result[&1], ERROR_REWARD_MISSING);
        assert_eq!(response.receive_result[&3], ERROR_NO_RANK_REWARD);
        assert_eq!(response.receive_result[&4], ERROR_REWARD_MISSING);
        assert_eq!(response.receive_result[&10], ERROR_REWARD_MISSING);
        assert_eq!(calls, 0);
        assert_eq!(state, base_state);

        // Function gate and parameter validation.
        let response = state
            .claim_rank_rewards(
                &config,
                &rewards,
                "s1",
                100,
                101,
                false,
                &[2],
                &mut |_: &RankRewardObligation| {
                    calls += 1;
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(response.receive_result[&2], ERROR_FUNCTION_LOCKED);
        let response = state
            .claim_rank_rewards(
                &config,
                &rewards,
                "s1",
                100,
                101,
                true,
                &[],
                &mut |_: &RankRewardObligation| {
                    calls += 1;
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(response.result, ERROR_PARAMETER);
        let response = state
            .claim_rank_rewards(
                &config,
                &rewards,
                "s1",
                100,
                101,
                true,
                &[1, 2, 3, 4, 10],
                &mut |_: &RankRewardObligation| {
                    calls += 1;
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(response.result, ERROR_PARAMETER);
        assert_eq!(calls, 0);

        // Callback failures map Missing/Failed and leave state untouched.
        for (error, code) in [
            (RewardApplyError::Missing, ERROR_REWARD_MISSING),
            (RewardApplyError::Failed, ERROR_UNKNOWN),
        ] {
            let mut state = base_state.clone();
            let response = state
                .claim_rank_rewards(
                    &config,
                    &rewards,
                    "s1",
                    100,
                    101,
                    true,
                    &[2],
                    &mut |_: &RankRewardObligation| Err(error),
                )
                .unwrap();
            assert_eq!(response.result, code);
            assert_eq!(response.receive_result[&2], code);
            assert_eq!(state, base_state);
        }

        // A batch commits earlier successes but not the failed level.
        let mut state = GloryRoleState {
            glory: BattleGloryState {
                points: 30,
                rank: 3,
                ..BattleGloryState::new("s1")
            },
            ..base_state.clone()
        };
        let response = state
            .claim_rank_rewards(
                &config,
                &rewards,
                "s1",
                100,
                101,
                true,
                &[2, 3],
                &mut |obligation: &RankRewardObligation| {
                    if obligation.level == 2 {
                        Ok(())
                    } else {
                        Err(RewardApplyError::Failed)
                    }
                },
            )
            .unwrap();
        assert_eq!(response.result, ERROR_UNKNOWN);
        assert_eq!(response.receive_result[&2], 0);
        assert_eq!(response.receive_result[&3], ERROR_UNKNOWN);
        assert!(state.glory.claimed.contains(&2));
        assert!(!state.glory.claimed.contains(&3));

        // Missing reward config resolves to RewardMissing without a callback.
        let missing_data = data_with(serde_json::json!({}));
        let missing_rewards = SeasonRewardConfig::from_data(&missing_data);
        let mut state = base_state.clone();
        let response = state
            .claim_rank_rewards(
                &config,
                &missing_rewards,
                "s1",
                100,
                101,
                true,
                &[2],
                &mut |_: &RankRewardObligation| {
                    calls += 1;
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(response.result, ERROR_REWARD_MISSING);
        assert_eq!(response.receive_result[&2], ERROR_REWARD_MISSING);
        assert_eq!(calls, 0);
        assert_eq!(state, base_state);

        // Failed claim in another epoch does not switch/archive the current season.
        let mut state = base_state.clone();
        let response = state
            .claim_rank_rewards(
                &config,
                &rewards,
                "s2",
                100,
                101,
                true,
                &[2],
                &mut |_: &RankRewardObligation| {
                    calls += 1;
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(response.receive_result[&2], ERROR_NO_RANK_REWARD);
        assert_eq!(calls, 0);
        assert_eq!(state, base_state);
    }

    #[test]
    fn season_settlement_mails_once_retries_and_rolls_epochs() {
        let data = data_with(glory_tables(None));
        let rewards = SeasonRewardConfig::from_data(&data);
        let mut state = SeasonWorldState::new("s2");
        assert!(state.queue_glory_season("s1").unwrap());
        assert!(!state.queue_glory_season("s1").unwrap());
        assert!(!state.queue_glory_season("").unwrap());
        assert_eq!(state.glory_settle, vec!["s1".to_string()]);

        fn points_for(epoch: &str) -> Vec<(i64, i64)> {
            if epoch == "s1" {
                vec![(20, 300), (40, 500), (10, 500), (30, 0)]
            } else {
                Vec::new()
            }
        }
        let delivered_keys = std::cell::RefCell::new(BTreeSet::new());
        let mailed = std::cell::RefCell::new(Vec::new());
        let mut send = |obligation: &SeasonMailObligation| {
            if delivered_keys
                .borrow_mut()
                .insert(obligation.delivery_key.clone())
            {
                mailed.borrow_mut().push(obligation.clone());
            }
            Ok(())
        };
        let obligations = state
            .settle_glory_seasons(&rewards, 101, points_for, &mut send)
            .unwrap();
        assert_eq!(obligations.len(), 2);
        assert!(state.glory_settle.is_empty());
        assert_eq!(mailed.borrow().len(), 2);
        assert_eq!(mailed.borrow()[0].role_id, 10);
        assert_eq!(mailed.borrow()[0].place, 1);
        assert_eq!(mailed.borrow()[0].template_id, GLORY_SEASON_MAIL_TEMPLATE);
        assert_eq!(mailed.borrow()[0].raw_award_group, 500);
        assert_eq!(mailed.borrow()[0].resolved_award_id, 600);
        assert_eq!(mailed.borrow()[0].delivery_key, "battle-merit-season:s1:10");
        assert_eq!(mailed.borrow()[0].content_params, vec![1]);
        assert_eq!(mailed.borrow()[1].role_id, 40);
        assert_eq!(mailed.borrow()[1].place, 2);
        assert_eq!(mailed.borrow()[1].content_params, vec![2]);

        // Settling again without pending work does nothing.
        let again = state
            .settle_glory_seasons(&rewards, 101, points_for, &mut send)
            .unwrap();
        assert!(again.is_empty());

        // Re-queueing the same season reuses the same delivery keys (send-once boundary).
        assert!(state.queue_glory_season("s1").unwrap());
        let requeued = state
            .settle_glory_seasons(&rewards, 101, points_for, &mut send)
            .unwrap();
        assert_eq!(requeued.len(), 2);
        assert_eq!(mailed.borrow().len(), 2);
        assert!(state.glory_settle.is_empty());

        // Callback failure keeps the epoch pending; retry skips already-delivered keys.
        let mut state = SeasonWorldState::new("s2");
        state.queue_glory_season("s1").unwrap();
        let mut delivered_keys = BTreeSet::new();
        let mut mailed = Vec::new();
        let error = state
            .settle_glory_seasons(
                &rewards,
                101,
                points_for,
                &mut |obligation: &SeasonMailObligation| {
                    if obligation.role_id == 40 {
                        return Err(RewardApplyError::Failed);
                    }
                    if delivered_keys.insert(obligation.delivery_key.clone()) {
                        mailed.push(obligation.clone());
                    }
                    Ok(())
                },
            )
            .unwrap_err();
        match error {
            SeasonSettlementError::MailFailed { epoch, obligation } => {
                assert_eq!(epoch, "s1");
                assert_eq!(obligation.role_id, 40);
            }
            other => panic!("unexpected settlement error: {other:?}"),
        }
        assert_eq!(state.glory_settle, vec!["s1".to_string()]);
        assert_eq!(mailed.len(), 1);

        let obligations = state
            .settle_glory_seasons(
                &rewards,
                101,
                points_for,
                &mut |obligation: &SeasonMailObligation| {
                    if delivered_keys.insert(obligation.delivery_key.clone()) {
                        mailed.push(obligation.clone());
                    }
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(obligations.len(), 2);
        assert_eq!(mailed.len(), 2);
        assert!(state.glory_settle.is_empty());

        // Season transition: archive fallback, restore archive, mismatch/corruption fails closed.
        let mut initial = SeasonWorldState::default();
        let outcome = initial.transition_to("s1", None).unwrap();
        assert!(outcome.changed);
        assert_eq!(initial.epoch, "s1");

        let mut old = SeasonWorldState {
            epoch: "s1".to_string(),
            glory_settle: vec!["s0".to_string()],
        };
        let old_archive = old.encode_json().unwrap();
        let outcome = old.transition_to("s2", None).unwrap();
        assert_eq!(outcome.previous_epoch.as_deref(), Some("s1"));
        assert!(!outcome.restored_from_archive);
        assert_eq!(old.epoch, "s2");
        assert_eq!(old.glory_settle, vec!["s1".to_string()]);

        let outcome = old.transition_to("s1", Some(&old_archive)).unwrap();
        assert_eq!(outcome.previous_epoch.as_deref(), Some("s2"));
        assert!(outcome.restored_from_archive);
        assert_eq!(old.epoch, "s1");
        assert_eq!(old.glory_settle, vec!["s0".to_string(), "s2".to_string()]);
        assert!(!old.transition_to("s1", None).unwrap().changed);

        let before = old.clone();
        assert!(matches!(
            old.transition_to("bad", Some(b"{broken")),
            Err(SeasonStateError::Json(_))
        ));
        assert_eq!(old, before);
        let mismatched = SeasonWorldState::new("other").encode_json().unwrap();
        assert_eq!(
            old.transition_to("bad", Some(&mismatched)),
            Err(SeasonStateError::EpochMismatch {
                expected: "bad".to_string(),
                actual: "other".to_string(),
            })
        );
        assert_eq!(old, before);
    }

    #[test]
    fn corrupt_state_and_config_fail_closed() {
        let data = data_with(glory_tables(None));
        let config = BattleGloryConfig::from_data(&data);
        let rewards = SeasonRewardConfig::from_data(&data);

        let valid = GloryRoleState {
            epoch: "s1".to_string(),
            glory: BattleGloryState {
                points: 40,
                rank: 2,
                claimed: BTreeSet::from([2]),
                day: 100,
                day_gain: 10,
                counts: BTreeMap::from([("1:42".to_string(), 1)]),
                epoch: "s1".to_string(),
            },
            glory_seasons: BTreeMap::from([(
                "s0".to_string(),
                BattleGloryState {
                    points: 70,
                    rank: 3,
                    claimed: BTreeSet::from([2]),
                    day: 90,
                    day_gain: 0,
                    counts: BTreeMap::new(),
                    epoch: "s0".to_string(),
                },
            )]),
        };
        let encoded = valid.encode_json().unwrap();
        let json: Value = serde_json::from_slice(&encoded).unwrap();
        assert!(json.get("Epoch").is_some());
        assert!(json.get("Glory").is_some());
        assert!(json.get("GlorySeasons").is_some());
        assert_eq!(GloryRoleState::decode_json(&encoded).unwrap(), valid);

        // Extra RoleState fields are ignored, while missing slice fields fail.
        let mut full = json.clone();
        full["Camp"] = serde_json::json!(1);
        full["Paid"] = serde_json::json!([]);
        assert_eq!(
            GloryRoleState::decode_json(&serde_json::to_vec(&full).unwrap()).unwrap(),
            valid
        );
        assert!(GloryRoleState::decode_json(b"{\"Epoch\":\"s1\"}").is_err());
        assert!(GloryRoleState::decode_json(b"{broken").is_err());

        for mutate in [
            Box::new(|value: &mut Value| value["Glory"]["Points"] = serde_json::json!(-1))
                as Box<dyn Fn(&mut Value)>,
            Box::new(|value: &mut Value| value["Glory"]["Rank"] = serde_json::json!(0)),
            Box::new(|value: &mut Value| value["Glory"]["DayGain"] = serde_json::json!(-1)),
            Box::new(|value: &mut Value| value["Glory"]["Claimed"] = serde_json::json!([0])),
            Box::new(|value: &mut Value| {
                value["Glory"]["Counts"] = serde_json::json!({"1:42": -1})
            }),
            Box::new(|value: &mut Value| {
                value["Glory"]["Counts"] = serde_json::json!({"1:not-a-role": 1})
            }),
            Box::new(|value: &mut Value| value["Glory"]["Counts"] = serde_json::json!({"9:42": 1})),
            Box::new(|value: &mut Value| {
                value["GlorySeasons"]["s0"]["Epoch"] = serde_json::json!("other")
            }),
        ] {
            let mut broken = json.clone();
            mutate(&mut broken);
            assert!(
                GloryRoleState::decode_json(&serde_json::to_vec(&broken).unwrap()).is_err(),
                "corrupt role state should fail closed: {broken}"
            );
        }

        // World state codec and archive validation.
        let world = SeasonWorldState {
            epoch: "s1".to_string(),
            glory_settle: vec!["s0".to_string()],
        };
        let world_bytes = world.encode_json().unwrap();
        assert_eq!(SeasonWorldState::decode_json(&world_bytes).unwrap(), world);
        assert_eq!(
            SeasonWorldState::decode_archive(&world_bytes, "s1").unwrap(),
            world
        );
        assert!(matches!(
            SeasonWorldState::decode_archive(&world_bytes, "s2"),
            Err(SeasonStateError::EpochMismatch { .. })
        ));
        assert!(SeasonWorldState::decode_json(b"{}").is_err());
        assert!(SeasonWorldState::decode_json(b"{broken").is_err());
        assert!(SeasonWorldState::decode_json(br#"{"Epoch":"s1","GlorySettle":[""]}"#).is_err());
        assert!(
            SeasonWorldState::decode_json(br#"{"Epoch":"s1","GlorySettle":["s0","s0"]}"#).is_err()
        );

        // Operations on an in-memory corrupt state fail closed without mutation.
        let mut corrupt = valid.clone();
        corrupt.glory.points = -1;
        let before = corrupt.clone();
        assert!(corrupt.encode_json().is_err());
        assert!(matches!(
            corrupt.award_glory(
                &config,
                "s1",
                100,
                GloryEvent {
                    kind: GloryKind::Kill,
                    other_role: 42,
                    base_points: 150,
                    power_difference: Some(0),
                },
                &mut |_: &GloryGrant| Ok(()),
            ),
            Err(SeasonStateError::Invalid(_))
        ));
        assert_eq!(corrupt, before);
        assert!(matches!(
            corrupt.claim_rank_rewards(
                &config,
                &rewards,
                "s1",
                100,
                101,
                true,
                &[2],
                &mut |_: &RankRewardObligation| Ok(()),
            ),
            Err(SeasonStateError::Invalid(_))
        ));
        assert_eq!(corrupt, before);
        let mut corrupt_world = world.clone();
        corrupt_world.glory_settle.push("".to_string());
        assert!(matches!(
            corrupt_world.queue_glory_season("s3"),
            Err(SeasonStateError::Invalid(_))
        ));

        // Additional config evidence: reward map fallback and playbook/rank filters.
        assert_eq!(rewards.resolve_rank_award_group(7, 102), Some(66));
        assert_eq!(rewards.resolve_rank_award_group(7, 101), Some(77));
        assert_eq!(rewards.resolve_rank_award_group(999, 101), None);
        assert_eq!(rewards.honor_award(101, 1).unwrap().resolved_award_id, 600);
        assert_eq!(rewards.honor_award(101, 3), None);
        assert_eq!(rewards.honor_award(102, 3).unwrap().resolved_award_id, 601);
        let _ = valid.encode_json().unwrap();
    }

    struct SeasonFixture {
        _root: std::path::PathBuf,
        cleanup: bool,
        db: Arc<ro3_db::Db>,
        roles: Arc<ro3_db::RoleStore>,
        data: Arc<ro3_data::GameData>,
    }

    impl Drop for SeasonFixture {
        fn drop(&mut self) {
            if self.cleanup {
                let _ = std::fs::remove_dir_all(&self._root);
            }
        }
    }

    async fn season_fixture() -> SeasonFixture {
        let path = std::env::temp_dir().join(format!(
            "ro3-world-season-{}-{}",
            std::process::id(),
            NEXT_ROOT.fetch_add(1, Ordering::Relaxed)
        ));
        let db =
            Arc::new(ro3_db::Db::open(ro3_db::DbConfig::new(path.join("prontera.db"))).unwrap());
        db.write(|conn| {
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS territory_season_world(id INTEGER PRIMARY KEY CHECK(id=1), state BLOB NOT NULL);
                 CREATE TABLE IF NOT EXISTS territory_season_role(role_id INTEGER PRIMARY KEY, state BLOB NOT NULL);
                 CREATE TABLE IF NOT EXISTS territory_season_archive(epoch TEXT PRIMARY KEY, state BLOB NOT NULL);",
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let roles = Arc::new(ro3_db::RoleStore::new(db.clone(), 6));
        let mut tables = glory_tables(None);
        tables["MailConfig"] = serde_json::json!({
            "1090": {"_iID": 1090, "_iTimerMethod": 0, "_kTimes": 30}
        });
        tables["ItemConfig"] = serde_json::json!({
            "15": {"_iID": 15, "_iType": 1},
            "1001": {"_iID": 1001, "_iType": 2, "_iStackLimit": 99},
            "1002": {"_iID": 1002, "_iType": 2, "_iStackLimit": 99},
            "1003": {"_iID": 1003, "_iType": 2, "_iStackLimit": 99}
        });
        tables["BackpackConfig"] = serde_json::json!({
            "1": {"_iID": 1, "_iTabCapacity": 100},
            "2": {"_iID": 2, "_iTabCapacity": 100},
            "3": {"_iID": 3, "_iTabCapacity": 100},
            "4": {"_iID": 4, "_iTabCapacity": 100},
            "5": {"_iID": 5, "_iTabCapacity": 100}
        });
        SeasonFixture {
            _root: path,
            cleanup: true,
            db,
            roles,
            data: Arc::new(data_with(tables)),
        }
    }

    impl SeasonFixture {
        fn store(&self) -> TerritorySeasonStore {
            TerritorySeasonStore::new(self.db.clone())
        }

        fn db(&self) -> &ro3_db::Db {
            self.db.as_ref()
        }

        fn mail(&self) -> ro3_micro::MailService {
            let active = ro3_micro::social::ActiveRoles::default();
            ro3_micro::MailService::new(
                self.db.clone(),
                self.roles.clone(),
                active,
                ro3_micro::social::PushHub::default(),
            )
            .with_game_data(self.data.clone())
        }

        async fn role(&self, name: &str) -> i64 {
            self.roles
                .create(ro3_db::NewRole {
                    account: "season",
                    area: 1,
                    name,
                    sex: 1,
                    career: 1000,
                    hair: 0,
                    spawn: ro3_db::Spawn::default(),
                })
                .await
                .unwrap()
                .id
        }

        async fn letters(&self, role_id: i64) -> Vec<serde_json::Value> {
            let bytes = ro3_db::social::MailboxStore::new(self.db.clone())
                .load(role_id)
                .await
                .unwrap()
                .unwrap();
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["Letters"]
                .as_array()
                .unwrap()
                .clone()
        }

        async fn seed_glory(&self, role_id: i64, epoch: &str, points: i64, rank: i64) -> Vec<u8> {
            let state = GloryRoleState {
                glory: BattleGloryState {
                    points,
                    rank,
                    ..BattleGloryState::new(epoch)
                },
                ..GloryRoleState::new(epoch)
            };
            let bytes = state.encode_json().unwrap();
            self.store()
                .save_role(role_id, None, bytes.clone())
                .await
                .unwrap();
            bytes
        }

        async fn receipt_count(&self, source_key: &str) -> i64 {
            let source_key = source_key.to_string();
            self.db
                .read(move |conn| {
                    conn.query_row(
                        "SELECT COUNT(*) FROM operation_receipt WHERE source_key = ?1",
                        [source_key],
                        |row| row.get(0),
                    )
                    .map_err(Into::into)
                })
                .await
                .unwrap()
        }
    }

    #[tokio::test]
    async fn persisted_glory_awards_and_cross_season_claims_survive_reopen() {
        let mut fixture = season_fixture().await;
        let store = fixture.store();
        let config = BattleGloryConfig::from_data(fixture.data.as_ref());
        let rewards = SeasonRewardConfig::from_data(fixture.data.as_ref());
        let event = GloryEvent {
            kind: GloryKind::Kill,
            other_role: 42,
            base_points: 150,
            power_difference: Some(0),
        };
        let before = store.load_role(7).await.unwrap();
        let outcome = award_persisted_glory(&store, &config, "s1", 100, 7, event, |_| {
            Err(RewardApplyError::Failed)
        })
        .await
        .unwrap();
        assert!(matches!(outcome, GloryAwardOutcome::CallbackFailed { .. }));
        assert_eq!(store.load_role(7).await.unwrap(), before);

        award_persisted_glory(&store, &config, "s1", 100, 7, event, |_| Ok(()))
            .await
            .unwrap();
        let raw = store.load_role(7).await.unwrap().unwrap();
        let mut state = GloryRoleState::decode_json(&raw).unwrap();
        assert_eq!(state.glory.points, 150);
        let response = state
            .claim_rank_rewards(&config, &rewards, "s1", 100, 101, true, &[2], |_| {
                Err(RewardApplyError::Failed)
            })
            .unwrap();
        assert_eq!(response.result, ERROR_UNKNOWN);
        assert!(!state.glory.claimed.contains(&2));
        let response = state
            .claim_rank_rewards(&config, &rewards, "s1", 100, 101, true, &[2], |_| Ok(()))
            .unwrap();
        assert_eq!(response.result, 0);
        let encoded = state.encode_json().unwrap();
        store
            .save_role(7, Some(raw.clone()), encoded.clone())
            .await
            .unwrap();
        assert!(store
            .save_role(7, Some(raw), state.encode_json().unwrap())
            .await
            .is_err());

        // Cross-season award archives s1; failed s2 callback does not archive/reset it.
        let before = store.load_role(7).await.unwrap();
        assert!(matches!(
            award_persisted_glory(&store, &config, "s2", 101, 7, event, |_| {
                Err(RewardApplyError::Failed)
            })
            .await
            .unwrap(),
            GloryAwardOutcome::CallbackFailed { .. }
        ));
        assert_eq!(store.load_role(7).await.unwrap(), before);
        award_persisted_glory(&store, &config, "s2", 101, 7, event, |_| Ok(()))
            .await
            .unwrap();
        let path = fixture._root.clone();
        fixture.cleanup = false;
        drop(store);
        drop(fixture);
        let db =
            Arc::new(ro3_db::Db::open(ro3_db::DbConfig::new(path.join("prontera.db"))).unwrap());
        let store = TerritorySeasonStore::new(db.clone());
        let mut reopened =
            GloryRoleState::decode_json(&store.load_role(7).await.unwrap().unwrap()).unwrap();
        assert_eq!(reopened.glory.epoch, "s2");
        assert_eq!(reopened.points_for_epoch("s1"), 150);
        assert_eq!(reopened.points_for_epoch("s2"), 150);
        let duplicate = reopened
            .claim_rank_rewards(&config, &rewards, "s1", 100, 101, true, &[2], |_| Ok(()))
            .unwrap();
        assert_eq!(duplicate.result, ERROR_REWARD_CLAIMED);
        let new_season = reopened
            .claim_rank_rewards(&config, &rewards, "s2", 101, 101, true, &[2], |_| Ok(()))
            .unwrap();
        assert_eq!(new_season.result, 0);
        drop(store);
        drop(db);
        let _ = std::fs::remove_dir_all(path);
    }

    #[tokio::test]
    async fn season_settlement_mail_is_source_key_idempotent_and_failure_retains_pending() {
        let fixture = season_fixture().await;
        let store = fixture.store();
        let mail = fixture.mail();
        let first = fixture.role("SeasonFirst").await;
        let second = fixture.role("SeasonSecond").await;
        let rewards = SeasonRewardConfig::from_data(fixture.data.as_ref());
        for (role, points) in [(first, 100), (second, 50)] {
            let state = GloryRoleState {
                glory: BattleGloryState {
                    points,
                    rank: 2,
                    ..BattleGloryState::new("s1")
                },
                ..GloryRoleState::new("s1")
            };
            store
                .save_role(role, None, state.encode_json().unwrap())
                .await
                .unwrap();
        }
        let world = SeasonWorldState {
            epoch: "s2".into(),
            glory_settle: vec!["s1".into()],
        };
        let bytes = world.encode_json().unwrap();
        store.save_world(None, bytes.clone()).await.unwrap();
        let sent =
            settle_persisted_seasons(&store, bytes, &rewards, 101, fixture.data.as_ref(), &mail)
                .await
                .unwrap();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0].template_id, 1090);
        assert_eq!(
            sent[0].delivery_key,
            format!("battle-merit-season:s1:{first}")
        );
        assert_eq!(fixture.letters(first).await.len(), 1);
        assert_eq!(
            fixture.letters(first).await[0]["SourceKey"],
            sent[0].delivery_key
        );
        assert_eq!(fixture.letters(first).await[0]["TemplateId"], 1090);
        assert!(
            SeasonWorldState::decode_json(&store.load_world().await.unwrap().unwrap())
                .unwrap()
                .glory_settle
                .is_empty()
        );

        // Requeue the same epoch: SourceKey suppresses duplicate letters.
        let mut world = SeasonWorldState::new("s2");
        world.queue_glory_season("s1").unwrap();
        let bytes = world.encode_json().unwrap();
        store
            .save_world(
                Some(store.load_world().await.unwrap().unwrap()),
                bytes.clone(),
            )
            .await
            .unwrap();
        settle_persisted_seasons(&store, bytes, &rewards, 101, fixture.data.as_ref(), &mail)
            .await
            .unwrap();
        assert_eq!(fixture.letters(first).await.len(), 1);
        assert_eq!(fixture.letters(second).await.len(), 1);

        // A missing recipient fails the callback boundary; pending state stays queued.
        let missing_state = GloryRoleState {
            glory: BattleGloryState {
                points: 200,
                rank: 2,
                ..BattleGloryState::new("s1")
            },
            ..GloryRoleState::new("s1")
        };
        store
            .save_role(999, None, missing_state.encode_json().unwrap())
            .await
            .unwrap();
        let mut world = SeasonWorldState::new("s2");
        world.queue_glory_season("s1").unwrap();
        let bytes = world.encode_json().unwrap();
        store
            .save_world(
                Some(store.load_world().await.unwrap().unwrap()),
                bytes.clone(),
            )
            .await
            .unwrap();
        assert!(matches!(
            settle_persisted_seasons(
                &store,
                bytes.clone(),
                &rewards,
                101,
                fixture.data.as_ref(),
                &mail
            )
            .await,
            Err(SeasonSettlementError::MailFailed { .. })
        ));
        assert_eq!(store.load_world().await.unwrap(), Some(bytes));
        assert_eq!(fixture.letters(first).await.len(), 1);

        // One corrupt standings row fails the whole scan before any new mail/state write.
        store
            .save_role(
                999,
                Some(store.load_role(999).await.unwrap().unwrap()),
                b"{broken".to_vec(),
            )
            .await
            .unwrap();
        assert!(settle_persisted_seasons(
            &store,
            store.load_world().await.unwrap().unwrap(),
            &rewards,
            101,
            fixture.data.as_ref(),
            &mail,
        )
        .await
        .is_err());
        assert_eq!(fixture.letters(first).await.len(), 1);
    }

    #[test]
    fn glory_leaderboard_sorts_pages_queries_and_projects_empty_states() {
        let board = GloryLeaderboard::from_role_points(
            "s1",
            [(30, 50), (10, 100), (20, 100), (40, 0), (0, 500), (50, -1)],
            0,
        );
        assert_eq!(board.epoch, "s1");
        assert_eq!(board.len(), 3);
        assert_eq!(board.rank_of(10), 1);
        assert_eq!(board.rank_of(20), 2);
        assert_eq!(board.rank_of(30), 3);
        assert_eq!(board.rank_of(40), 0);
        assert_eq!(
            board.range(2, 3),
            vec![
                GloryStanding {
                    rank: 2,
                    role_id: 20,
                    points: 100,
                },
                GloryStanding {
                    rank: 3,
                    role_id: 30,
                    points: 50,
                },
            ]
        );
        assert!(board.range(4, 8).is_empty());
        assert!(board.range(3, 2).is_empty());
        assert_eq!(
            board
                .query_roles([30, 99, 10])
                .into_iter()
                .map(|row| row.role_id)
                .collect::<Vec<_>>(),
            vec![30, 10]
        );
        assert_eq!(board.surrounding(20, 1, 1).len(), 3);
        assert_eq!(board.surrounding(20, 1000, 1000).len(), 3);
        assert!(board.surrounding(99, 1, 1).is_empty());

        let limited = GloryLeaderboard::from_role_points("s1", [(10, 100), (20, 50)], 1);
        assert_eq!(limited.len(), 1);
        assert_eq!(limited.rows[0].role_id, 10);
        let empty = GloryLeaderboard::from_role_points("s2", Vec::<(i64, i64)>::new(), 0);
        assert!(empty.is_empty());
        assert!(empty.range(1, 10).is_empty());
        assert!(empty.query_roles([1, 2]).is_empty());
        assert_eq!(empty.rank_of(1), 0);

        use ro3_micro::msgpack::{as_str, map_get};
        let row = glory_leaderboard_row_value(&board.rows[0]);
        assert_eq!(map_get(&row, "UserId").and_then(as_str), Some("10"));
        assert_eq!(map_get(&row, "Rank").and_then(rmpv::Value::as_i64), Some(1));
        assert!(
            matches!(map_get(&row, "GameData"), Some(rmpv::Value::Binary(bytes)) if bytes.is_empty())
        );
        let reply = glory_leaderboard_reply_value(board.range(1, 2), board.len());
        assert_eq!(
            map_get(&reply, "Count").and_then(rmpv::Value::as_i64),
            Some(3)
        );
        assert_eq!(
            map_get(&reply, "RankList")
                .and_then(rmpv::Value::as_array)
                .map(|rows| rows.len()),
            Some(2)
        );
        let empty_reply = glory_leaderboard_reply_value(Vec::new(), 0);
        assert_eq!(
            map_get(&empty_reply, "Count").and_then(rmpv::Value::as_i64),
            Some(0)
        );
    }

    #[tokio::test]
    async fn persisted_glory_leaderboard_projects_epoch_and_fails_closed() {
        let fixture = season_fixture().await;
        let first = fixture.role("BoardFirst").await;
        let second = fixture.role("BoardSecond").await;
        let zero = fixture.role("BoardZero").await;
        fixture.seed_glory(first, "s1", 100, 2).await;
        fixture.seed_glory(second, "s1", 100, 2).await;
        fixture.seed_glory(zero, "s1", 0, 1).await;
        let store = fixture.store();
        let board = load_glory_leaderboard(&store, "s1", 0).await.unwrap();
        assert_eq!(board.len(), 2);
        assert_eq!(board.rows[0].role_id, first);
        assert_eq!(board.rows[1].role_id, second);
        assert_eq!(board.rank_of(zero), 0);
        assert!(load_glory_leaderboard(&store, "missing", 0)
            .await
            .unwrap()
            .is_empty());

        let corrupt = store.load_role(second).await.unwrap().unwrap();
        store
            .save_role(second, Some(corrupt), b"{broken".to_vec())
            .await
            .unwrap();
        assert!(load_glory_leaderboard(&store, "s1", 0).await.is_err());
    }

    #[test]
    fn combat_event_mapping_covers_kill_death_assist_and_stable_keys() {
        let data = data_with(glory_tables(None));
        let config = BattleGloryConfig::from_data(&data);
        let combat = TerritoryGloryCombatEvent {
            event_id: 9001,
            scene_entry: 30301,
            killer_role_id: 10,
            victim_role_id: 20,
            killer_power_difference: Some(150),
            assists: vec![GloryAssistMeeting {
                role_id: 30,
                power_difference: Some(-150),
            }],
        };
        let awards = combat.awards(&config).unwrap();
        assert_eq!(awards.len(), 3);
        assert_eq!(awards[0].role_id, 10);
        assert_eq!(awards[0].event.kind, GloryKind::Kill);
        assert_eq!(awards[0].event.other_role, 20);
        assert_eq!(awards[0].event.base_points, 150);
        assert_eq!(awards[0].event.power_difference, Some(150));
        assert_eq!(awards[0].request_key(), "battle-merit-combat:9001:1:10");

        assert_eq!(awards[1].role_id, 20);
        assert_eq!(awards[1].event.kind, GloryKind::Death);
        assert_eq!(awards[1].event.other_role, 10);
        assert_eq!(awards[1].event.base_points, 100);
        assert_eq!(awards[1].event.power_difference, None);
        assert_eq!(awards[1].request_key(), "battle-merit-combat:9001:3:20");

        assert_eq!(awards[2].role_id, 30);
        assert_eq!(awards[2].event.kind, GloryKind::Assist);
        assert_eq!(awards[2].event.other_role, 20);
        assert_eq!(awards[2].event.base_points, 100);
        assert_eq!(awards[2].event.power_difference, Some(-150));
        assert_eq!(awards[2].request_key(), "battle-merit-combat:9001:2:30");

        assert_eq!(
            map_glory_combat_award(&config, 0, 30301, 10, 20, GloryKind::Kill, None).unwrap_err(),
            GloryCombatError::InvalidEventId
        );
        assert_eq!(
            map_glory_combat_award(&config, 1, 999, 10, 20, GloryKind::Kill, None).unwrap_err(),
            GloryCombatError::MissingMapBase(999)
        );
        assert_eq!(
            map_glory_combat_award(&config, 1, 30301, 10, 10, GloryKind::Kill, None).unwrap_err(),
            GloryCombatError::SameRole
        );

        let mut duplicate = combat.clone();
        duplicate.assists.push(GloryAssistMeeting {
            role_id: 30,
            power_difference: Some(0),
        });
        assert_eq!(
            duplicate.awards(&config).unwrap_err(),
            GloryCombatError::DuplicateAssist(30)
        );
        let mut participant = combat;
        participant.assists.push(GloryAssistMeeting {
            role_id: 10,
            power_difference: Some(0),
        });
        assert_eq!(
            participant.awards(&config).unwrap_err(),
            GloryCombatError::AssistIsParticipant(10)
        );
    }

    #[tokio::test]
    async fn combat_kill_death_assist_awards_are_atomic_and_idempotent() {
        let fixture = season_fixture().await;
        let store = fixture.store();
        let config = BattleGloryConfig::from_data(fixture.data.as_ref());
        let killer = fixture.role("CombatKiller").await;
        let victim = fixture.role("CombatVictim").await;
        let assistant = fixture.role("CombatAssistant").await;
        let combat = TerritoryGloryCombatEvent {
            event_id: 9101,
            scene_entry: 30301,
            killer_role_id: killer,
            victim_role_id: victim,
            killer_power_difference: Some(0),
            assists: vec![GloryAssistMeeting {
                role_id: assistant,
                power_difference: Some(0),
            }],
        };
        let awards = combat.awards(&config).unwrap();
        let mut outcomes = Vec::new();
        for award in &awards {
            let expected = store.load_role(award.role_id).await.unwrap();
            let outcome = award_glory_combat_award(
                fixture.db(),
                fixture.data.clone(),
                &config,
                "s1",
                100,
                award,
                expected,
                1_700_000_001_000,
            )
            .await
            .unwrap();
            let expected_points = match award.event.kind {
                GloryKind::Kill => 150,
                GloryKind::Assist | GloryKind::Death => 100,
            };
            assert_eq!(
                outcome,
                GloryAwardOutcome::Awarded {
                    points: expected_points,
                    rank: 3,
                    day_gain: expected_points,
                }
            );
            assert_eq!(fixture.receipt_count(&award.request_key()).await, 1);
            outcomes.push(outcome);
        }

        let mut states_before_replay = Vec::new();
        for award in &awards {
            let state = store.load_role(award.role_id).await.unwrap().unwrap();
            let decoded = GloryRoleState::decode_json(&state).unwrap();
            let expected_points = match award.event.kind {
                GloryKind::Kill => 150,
                GloryKind::Assist | GloryKind::Death => 100,
            };
            assert_eq!(decoded.glory.points, expected_points);
            let expected_count_key =
                format!("{}:{}", award.event.kind.as_i32(), award.event.other_role);
            assert_eq!(decoded.glory.counts[&expected_count_key], 1);
            assert_eq!(
                fixture
                    .roles
                    .load_currency(award.role_id)
                    .await
                    .unwrap()
                    .into_iter()
                    .find(|(entry, _)| *entry == GLORY_CURRENCY as i32)
                    .map(|(_, amount)| amount),
                Some(match award.event.kind {
                    GloryKind::Kill => 150,
                    GloryKind::Assist | GloryKind::Death => 100,
                })
            );
            states_before_replay.push(state);
        }

        for (award, expected_outcome) in awards.iter().zip(&outcomes) {
            let replay = award_glory_combat_award(
                fixture.db(),
                fixture.data.clone(),
                &config,
                "s1",
                100,
                award,
                Some(b"stale".to_vec()),
                1_700_000_001_001,
            )
            .await
            .unwrap();
            assert_eq!(&replay, expected_outcome);
            assert_eq!(fixture.receipt_count(&award.request_key()).await, 1);
        }
        for (award, before) in awards.iter().zip(&states_before_replay) {
            assert_eq!(
                &store.load_role(award.role_id).await.unwrap().unwrap(),
                before
            );
        }

        // Reusing an event/kind/role key with different semantics fails closed.
        let mut conflict = awards[0].clone();
        conflict.event.power_difference = Some(150);
        let error = award_glory_combat_award(
            fixture.db(),
            fixture.data.clone(),
            &config,
            "s1",
            100,
            &conflict,
            Some(b"stale".to_vec()),
            1_700_000_001_002,
        )
        .await
        .unwrap_err();
        assert!(matches!(error, GloryRewardBoundaryError::ReplayConflict(_)));
    }

    #[tokio::test]
    async fn glory_leaderboard_cache_pages_queries_and_invalidates_after_award() {
        use ro3_micro::msgpack::{as_str, map_get};

        let fixture = season_fixture().await;
        let store = fixture.store();
        let config = BattleGloryConfig::from_data(fixture.data.as_ref());
        let first = fixture.role("CacheFirst").await;
        let second = fixture.role("CacheSecond").await;
        let third = fixture.role("CacheThird").await;
        fixture.seed_glory(first, "s1", 100, 3).await;
        fixture.seed_glory(second, "s1", 80, 2).await;
        let third_before = fixture.seed_glory(third, "s1", 60, 2).await;
        let cache = GloryLeaderboardCache::new(store.clone(), 0);
        assert!(cache.snapshot("").await.is_err());

        let page = cache.range_user_rank("s1", 2, 3).await.unwrap();
        assert_eq!(
            map_get(&page, "Count").and_then(rmpv::Value::as_i64),
            Some(3)
        );
        let rows = map_get(&page, "RankList")
            .and_then(rmpv::Value::as_array)
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(
            map_get(&rows[0], "UserId").and_then(as_str),
            Some(second.to_string().as_str())
        );
        assert_eq!(
            map_get(&rows[1], "UserId").and_then(as_str),
            Some(third.to_string().as_str())
        );

        let query = cache
            .query_user_rank("s1", [third, 999, first])
            .await
            .unwrap();
        let rows = map_get(&query, "RankList")
            .and_then(rmpv::Value::as_array)
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(
            map_get(&rows[0], "UserId").and_then(as_str),
            Some(third.to_string().as_str())
        );
        assert_eq!(
            map_get(&rows[1], "UserId").and_then(as_str),
            Some(first.to_string().as_str())
        );
        let surrounding = cache
            .user_rank_surrounding("s1", second, 1, 0)
            .await
            .unwrap();
        assert_eq!(
            map_get(&surrounding, "RankList")
                .and_then(rmpv::Value::as_array)
                .map(|rows| rows.len()),
            Some(2)
        );

        let award = map_glory_combat_award(
            &config,
            9201,
            30301,
            third,
            second,
            GloryKind::Assist,
            Some(0),
        )
        .unwrap();
        award_glory_combat_award(
            fixture.db(),
            fixture.data.clone(),
            &config,
            "s1",
            100,
            &award,
            Some(third_before),
            1_700_000_001_100,
        )
        .await
        .unwrap();

        // The explicit cache contract: committed writes are invisible until invalidated.
        assert_eq!(cache.cached_snapshot("s1").unwrap().rows[0].role_id, first);
        cache.invalidate();
        assert!(cache.cached_snapshot("s1").is_none());
        let refreshed = cache.snapshot("s1").await.unwrap();
        assert_eq!(refreshed.rows[0].role_id, third);
        assert_eq!(refreshed.rows[0].points, 160);
        assert_eq!(refreshed.rows[1].role_id, first);

        // Epoch misses never reuse another epoch's snapshot.
        assert!(cache.snapshot("s2").await.unwrap().is_empty());
        assert_eq!(cache.snapshot("s1").await.unwrap().rows[0].role_id, third);

        // A corrupt rebuild fails closed and publishes no partial replacement.
        let corrupt = store.load_role(second).await.unwrap().unwrap();
        store
            .save_role(second, Some(corrupt), b"{broken".to_vec())
            .await
            .unwrap();
        cache.invalidate();
        assert!(cache.snapshot("s1").await.is_err());
        assert!(cache.cached_snapshot("s1").is_none());
    }

    #[tokio::test]
    async fn atomic_glory_point_reward_commits_once_and_rolls_back_failure() {
        let fixture = season_fixture().await;
        let store = fixture.store();
        let config = BattleGloryConfig::from_data(fixture.data.as_ref());
        let role = fixture.role("GloryEarner").await;
        let expected = fixture.seed_glory(role, "s1", 0, 1).await;
        let event = GloryEvent {
            kind: GloryKind::Kill,
            other_role: 42,
            base_points: 150,
            power_difference: Some(0),
        };
        let source = "battle-glory:test:earner:1";
        let outcome = award_glory_with_economy(
            fixture.db(),
            fixture.data.clone(),
            &config,
            role,
            "s1",
            100,
            event,
            source,
            Some(expected),
            1_700_000_000_000,
        )
        .await
        .unwrap();
        assert_eq!(
            outcome,
            GloryAwardOutcome::Awarded {
                points: 150,
                rank: 3,
                day_gain: 150,
            }
        );
        assert_eq!(
            fixture
                .roles
                .load_currency(role)
                .await
                .unwrap()
                .into_iter()
                .find(|(entry, _)| *entry == GLORY_CURRENCY as i32)
                .map(|(_, amount)| amount),
            Some(150)
        );
        let committed = store.load_role(role).await.unwrap().unwrap();
        assert_eq!(
            GloryRoleState::decode_json(&committed)
                .unwrap()
                .glory
                .points,
            150
        );
        assert_eq!(fixture.receipt_count(source).await, 1);

        // Replay wins before the stale CAS check and does not award again.
        let replay = award_glory_with_economy(
            fixture.db(),
            fixture.data.clone(),
            &config,
            role,
            "s1",
            100,
            event,
            source,
            Some(b"stale".to_vec()),
            1_700_000_000_001,
        )
        .await
        .unwrap();
        assert_eq!(replay, outcome);
        assert_eq!(store.load_role(role).await.unwrap(), Some(committed));
        assert_eq!(fixture.receipt_count(source).await, 1);
        assert_eq!(
            fixture
                .roles
                .load_currency(role)
                .await
                .unwrap()
                .into_iter()
                .find(|(entry, _)| *entry == GLORY_CURRENCY as i32)
                .map(|(_, amount)| amount),
            Some(150)
        );

        // A writer failure after receipt staging rolls back receipt, state and currency.
        let failed_role = fixture.role("GloryFailure").await;
        let failed_before = fixture.seed_glory(failed_role, "s1", 0, 1).await;
        fixture
            .db
            .write(|conn| {
                conn.execute_batch(
                    "CREATE TRIGGER fail_glory_state BEFORE UPDATE ON territory_season_role
                     BEGIN SELECT RAISE(ABORT, 'injected glory failure'); END;",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let failed_source = "battle-glory:test:failure:1";
        assert!(award_glory_with_economy(
            fixture.db(),
            fixture.data.clone(),
            &config,
            failed_role,
            "s1",
            100,
            event,
            failed_source,
            Some(failed_before.clone()),
            1_700_000_000_002,
        )
        .await
        .is_err());
        assert_eq!(
            store.load_role(failed_role).await.unwrap(),
            Some(failed_before)
        );
        assert_eq!(fixture.receipt_count(failed_source).await, 0);
        assert!(fixture
            .roles
            .load_currency(failed_role)
            .await
            .unwrap()
            .iter()
            .all(|(entry, _)| *entry != GLORY_CURRENCY as i32));
    }

    #[tokio::test]
    async fn atomic_rank_reward_commits_once_and_rolls_back_failure() {
        let fixture = season_fixture().await;
        let store = fixture.store();
        let config = BattleGloryConfig::from_data(fixture.data.as_ref());
        let rewards = SeasonRewardConfig::from_data(fixture.data.as_ref());
        let role = fixture.role("RankEarner").await;
        let expected = fixture.seed_glory(role, "s1", 10, 2).await;
        let source = rank_reward_key(role, "s1", 2);
        let result = claim_glory_rank_reward_with_economy(
            fixture.db(),
            fixture.data.clone(),
            &config,
            &rewards,
            role,
            "s1",
            100,
            101,
            true,
            2,
            Some(expected),
            100,
            1_700_000_000_003,
        )
        .await
        .unwrap();
        assert_eq!(result, 0);
        let committed = store.load_role(role).await.unwrap().unwrap();
        assert!(GloryRoleState::decode_json(&committed)
            .unwrap()
            .glory
            .claimed
            .contains(&2));
        assert_eq!(
            fixture
                .roles
                .load_items(role)
                .await
                .unwrap()
                .into_iter()
                .find(|item| item.entry == 1001)
                .map(|item| item.stack),
            Some(1)
        );
        assert_eq!(fixture.receipt_count(&source).await, 1);

        let replay = claim_glory_rank_reward_with_economy(
            fixture.db(),
            fixture.data.clone(),
            &config,
            &rewards,
            role,
            "s1",
            100,
            101,
            true,
            2,
            Some(b"stale".to_vec()),
            100,
            1_700_000_000_004,
        )
        .await
        .unwrap();
        assert_eq!(replay, 0);
        assert_eq!(store.load_role(role).await.unwrap(), Some(committed));
        assert_eq!(fixture.receipt_count(&source).await, 1);
        assert_eq!(
            fixture
                .roles
                .load_items(role)
                .await
                .unwrap()
                .into_iter()
                .find(|item| item.entry == 1001)
                .map(|item| item.stack),
            Some(1)
        );

        let failed_role = fixture.role("RankFailure").await;
        let failed_before = fixture.seed_glory(failed_role, "s1", 10, 2).await;
        fixture
            .db
            .write(|conn| {
                conn.execute_batch(
                    "CREATE TRIGGER fail_rank_state BEFORE UPDATE ON territory_season_role
                     BEGIN SELECT RAISE(ABORT, 'injected rank failure'); END;",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let failed_source = rank_reward_key(failed_role, "s1", 2);
        assert!(claim_glory_rank_reward_with_economy(
            fixture.db(),
            fixture.data.clone(),
            &config,
            &rewards,
            failed_role,
            "s1",
            100,
            101,
            true,
            2,
            Some(failed_before.clone()),
            100,
            1_700_000_000_005,
        )
        .await
        .is_err());
        assert_eq!(
            store.load_role(failed_role).await.unwrap(),
            Some(failed_before)
        );
        assert_eq!(fixture.receipt_count(&failed_source).await, 0);
        assert!(fixture
            .roles
            .load_items(failed_role)
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn atomic_glory_reward_cas_conflict_writes_nothing() {
        let fixture = season_fixture().await;
        let store = fixture.store();
        let config = BattleGloryConfig::from_data(fixture.data.as_ref());
        let role = fixture.role("GloryConflict").await;
        let stale = fixture.seed_glory(role, "s1", 0, 1).await;
        let newer = GloryRoleState {
            glory: BattleGloryState {
                points: 25,
                rank: 2,
                ..BattleGloryState::new("s1")
            },
            ..GloryRoleState::new("s1")
        }
        .encode_json()
        .unwrap();
        store
            .save_role(role, Some(stale.clone()), newer.clone())
            .await
            .unwrap();
        let source = "battle-glory:test:conflict:1";
        let error = award_glory_with_economy(
            fixture.db(),
            fixture.data.clone(),
            &config,
            role,
            "s1",
            100,
            GloryEvent {
                kind: GloryKind::Kill,
                other_role: 42,
                base_points: 150,
                power_difference: Some(0),
            },
            source,
            Some(stale),
            1_700_000_000_006,
        )
        .await
        .unwrap_err();
        assert_eq!(error, GloryRewardBoundaryError::CasConflict);
        assert_eq!(store.load_role(role).await.unwrap(), Some(newer));
        assert_eq!(fixture.receipt_count(source).await, 0);
        assert!(fixture
            .roles
            .load_currency(role)
            .await
            .unwrap()
            .iter()
            .all(|(entry, _)| *entry != GLORY_CURRENCY as i32));
    }

    #[test]
    fn glory_proto_projects_5001_and_83400_without_inventing_scene_stats() {
        let info = BattleGloryInfo {
            cur_rank_id: 3,
            day_gain_score: 40,
            rank_reward_receive: BTreeMap::from([(2, 1)]),
            is_special_rank: true,
        };
        let sync = glory_sync(&info, 9);
        assert_eq!(sync.ro3_define_sync_version, 9);
        assert_eq!(sync.cur_rank_id, 3);
        assert_eq!(sync.day_gain_score, 40);
        assert_eq!(sync.rank_reward_receive_info[&2], 1);
        assert!(sync.is_special_rank);
        assert!(sync.scene_info.is_empty());
        let response = glory_reward_response(&BattleGloryRankRewardResponse {
            result: ERROR_REWARD_CLAIMED,
            receive_result: BTreeMap::from([(2, ERROR_REWARD_CLAIMED)]),
        });
        assert_eq!(response.result, ERROR_REWARD_CLAIMED);
        assert_eq!(response.receive_result[&2], ERROR_REWARD_CLAIMED);
        assert_eq!(rank_reward_key(7, "s1", 2), "battle-merit-rank:s1:7:2");
    }
}

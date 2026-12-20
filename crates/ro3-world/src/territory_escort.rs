//! Territory escort (convoy) configuration, validation and pure state machine.
//!
//! Upstream evidence read before writing this slice:
//! - `server/Game/Territory/TerritoryEscortService.cs` and its `Play`, `Actors`,
//!   `Economy` and `GuildTech` partials.
//! - `server/Game/Territory/TerritoryWarsClock.cs` for the
//!   `TerritoryWarStageConfig` + `TimeLimitConfig` calendar.
//! - `server/Data/Config/Tables/EscortCartConfig.cs`,
//!   `EscortPointAreaConfig.cs`, `TerritoryWarStageConfig.cs`, `PublicParams.cs`.
//! - `MG_TerritoryWars.proto` escort messages and enums.
//! - `tests/TerritoryEscortTests.cs`, `OpenContentTests.cs`,
//!   `TerritoryPersistenceCaptureTests.cs` and `docs/systems/territory-escort.md`.
//!
//! Rules taken directly from the upstream service (no invented policy):
//! - Stage clock: `TerritoryWarStageConfig` rows joined to `TimeLimitConfig` by
//!   `_iTimeLimitId`; `_iGreenWichStart/End` first, then `_iServerOpenStart/End`
//!   relative to the season start, then the season stage-info expression. Stages and
//!   rounds are ordered by `(start_time, stage_id)`, stay absolute, and a round is
//!   `(stage_id - 1) / 8 + 1`. `PlayBook=101` enables the activity; any other playbook
//!   is off-season (`TerritoryWarsClock.At`). Interval boundaries are start-inclusive
//!   and end-exclusive. Invalid/unresolvable stage rows fail closed here instead of
//!   throwing or producing a `long.MaxValue` window.
//! - Route triples are the upstream constants in `TerritoryEscortService.Play.cs`:
//!   starts `(30303,3001)`, `(30302,2001)`, `(30307,7001)` and terminals
//!   `(30312,12001)`, `(30312,12002)`. Point positions come from the scene editor,
//!   as upstream `NearPoint` does. No route rule is invented from a guessed
//!   `EscortPointGroupConfig` field layout; the upstream service itself hardcodes these
//!   triples while `docs/systems/territory-escort.md` records them from that table.
//! - `EscortCartConfig` rows 4910001 (normal) and 4910002 (advanced) supply
//!   `_iMaxTransportNum`, `_kDamageLevelArgs[*][1]` and `_kDrops[*][1]`. Missing or
//!   malformed rows fail the dependent operation closed.
//! - Cart start (`CartAsync`): guild required; playing stage, alive, main line; route
//!   cart type/point/scene/proximity (6 m, 3D Euclidean, finite); advanced cart needs
//!   guild right 18; stock > 0; one active cart per owner (`Cooldown`); guild play
//!   window `[Start, Start + 1800)`; reservation `min(cap, stock)` from guild goods.
//! - Submit (`SubmitAsync`): playing stage, alive, not loading, map 30312, main line,
//!   point 12001/12002, within 6 m, cart exists for the same owner, current round and
//!   actor guild, and `now > cart.Started` (strictly after). Success removes the
//!   reservation, adds transport/finished counts and guild score, and adds
//!   `trunc(count * 0.3)` to the role's round score.
//! - Cart damage (`CartDamagedAsync`): only a different guild on the same scene during
//!   play; HP thresholds `_kDamageLevelArgs[*][1]` use `hp * 100 <= max_hp * percent`;
//!   each reached tier releases incremental `_kDrops`, removes
//!   `min(count, ceil(origin * 0.2))` goods and scores `trunc(lost * 0.2)` (upstream's
//!   inferred values). Lethal damage also consumes the remaining reservation, adds
//!   `trunc(remaining * 0.5)` and removes the cart in the same transition.
//! - Reward claim (`ClaimAsync`): score thresholds `[3000, 7000, 10000, 15000, 20000]`
//!   for wire indices 0..=4; a claim requires score >= threshold and no prior claim,
//!   resolves award group 1001, and persists the claim marker only if the external
//!   reward/persistence callback succeeds.
//! - Guild play scheduling (`PlayTimeAsync`): guild/right 17 first, then a trading
//!   stage with the round's playing stage, `start_day_seconds` in `[0, 86400)`, and
//!   the selected 1800-second convoy fully inside that playing stage. A guild that has
//!   already started a cart cannot reschedule.
//! - Reconcile (`ReconcileAsync` subset): while trading, guilds created at/before the
//!   stage start with the configured `TerritoryAuctionMinGuildMemberCount` (upstream
//!   fallback 20) receive one normal-cart load per round, recorded in `StockRounds`;
//!   while not playing, cart reservations return to guild goods; unpublished cargo
//!   expires at `Expires <= now` or when not playing.
//!
//! State transitions are staged on copies, so a refused request or a failed reward
//! callback leaves the runtime untouched. Durable shapes follow upstream's JSON field
//! names (`PascalCase`) and reject corrupt persisted values.
//!
//! This slice also owns the thin `LoopState` adapter: session/guild/map context,
//! the 83079/83082/83085/83088/83091/83092 message paths, combat damage, tick
//! reconciliation, cargo/cart AOI projection and the reserved-UID 32700 pickup path.
//! The commit-aware adapter resolves score/cargo rewards through the existing
//! award/progression pipeline and writes character progression/bag plus the staged
//! escort bytes in one SQLite transaction. Snapshot CAS retries fail closed, so a
//! failed write or duplicate submission cannot pay twice. The legacy callback
//! adapter remains for parent wiring that supplies its own atomic exchange.
//!
//! Still outside this slice: guild listings/market escrow, outpost skills/marks/
//! group transfer, PvP kill/assist scoring, and season/cycle archive tables. The
//! proto dependency is compile-time: this module imports the real generated escort
//! types and never defines replacement wire messages.
//!
//! Parent `lib.rs` wiring (not modified by this change): the existing basic
//! hydrate/message/tick/cargo-AOI hooks can remain. Replace the two denied reward
//! callbacks in `handle_territory_escort_message` with
//! `territory_escort_message_committed`, feed cart combat through
//! `territory_escort_damage_actor`, and keep an `EscortCartActorSync` in the parent
//! runtime. Supply authoritative template/position/max-HP/current-HP specs plus
//! the parent's UID allocator to `territory_escort_sync_cart_actors`; add
//! `territory_escort_cart_aoi` candidates and `territory_escort_cart_entity`
//! lookups to `sync_aoi`. Call `territory_escort_cleanup_cart_viewer_aoi` alongside
//! the existing cargo cleanup on map/instance transitions. UID allocation and
//! process-wide collision ownership stay with that parent allocator. For cart
//! damage, stage with `EscortCartActor::stage_damage`, persist through
//! `commit_escort_cart_damage`, and adopt the staged runtime/actor only after
//! `Ok(true)`; this keeps HP/tier/cargo/score/death in one CAS transaction. The
//! SQLite store is `ro3_db::territory_escort::EscortStore`.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;

use prost::Message;
use ro3_data::{int, int_value, GameData};
use ro3_proto::romsg::{
    entity_base, AoIProperty, AoiAttrChange, EntityBase, EntityState, MovementInfo, MovementType,
    NpcInteractionReq, NpcInteractionRsp, TerritoryWarsEscortCartReq, TerritoryWarsEscortCartRes,
    TerritoryWarsEscortGuildPlayerGetScoreAwardReq, TerritoryWarsEscortGuildPlayerScoreRes,
    TerritoryWarsEscortPlayTimeReq, TerritoryWarsEscortPlayTimeRes, TerritoryWarsEscortStage,
    TerritoryWarsEscortStageRes, TerritoryWarsEscortSubmitReq, TerritoryWarsEscortSuccessNtf, Vec3,
};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{aoi, LoopState, RoleInWorld, Session};

// ---------------------------------------------------------------------------
// Message ids (`MG_Define.proto`, upstream `TerritoryEscortService` constants).
// Kept here for the lib.rs/router wiring that this slice deliberately omits.
// ---------------------------------------------------------------------------

pub const MSG_ESCORT_USE_NPC_SKILL: u32 = 83050;
pub const MSG_ESCORT_NPC_SKILL_NTF: u32 = 83051;
pub const MSG_ESCORT_NPC_SKILL_SUCCESS_NTF: u32 = 83052;
pub const MSG_ESCORT_DETECT_NTF: u32 = 83053;
pub const MSG_ESCORT_ALL_CARTS_NTF: u32 = 83054;
pub const MSG_ESCORT_QUERY_OWNER: u32 = 83055;
pub const MSG_ESCORT_SELLING: u32 = 83070;
pub const MSG_ESCORT_HISTORY: u32 = 83071;
pub const MSG_ESCORT_BUY: u32 = 83072;
pub const MSG_ESCORT_BUY_ORDERS: u32 = 83073;
pub const MSG_ESCORT_SELL: u32 = 83074;
pub const MSG_ESCORT_TAKE_DOWN: u32 = 83075;
pub const MSG_ESCORT_SELL_ORDERS: u32 = 83076;
pub const MSG_ESCORT_OPERATE: u32 = 83077;
pub const MSG_ESCORT_INFO_NTF: u32 = 83078;
pub const MSG_ESCORT_PLAY_TIME: u32 = 83079;
pub const MSG_ESCORT_GUILD_PLAY: u32 = 83080;
pub const MSG_ESCORT_PLAYERS_PLAY: u32 = 83081;
pub const MSG_ESCORT_CART: u32 = 83082;
pub const MSG_ESCORT_SUCCESS_NTF: u32 = 83083;
pub const MSG_ESCORT_GUILDS: u32 = 83084;
pub const MSG_ESCORT_STAGE: u32 = 83085;
pub const MSG_ESCORT_TIMES: u32 = 83086;
pub const MSG_ESCORT_TO_OPERATE_NTF: u32 = 83087;
pub const MSG_ESCORT_SCORE: u32 = 83088;
pub const MSG_ESCORT_CART_NTF: u32 = 83089;
pub const MSG_ESCORT_GUILD_START_NTF: u32 = 83090;
pub const MSG_ESCORT_CLAIM: u32 = 83091;
pub const MSG_ESCORT_SUBMIT: u32 = 83092;
pub const MSG_ESCORT_DROP_SUBMIT: u32 = 83093;
pub const MSG_ESCORT_SCENE_COUNT_NTF: u32 = 83094;
pub const MSG_ESCORT_MARK: u32 = 83095;
pub const MSG_ESCORT_MARK_NTF: u32 = 83096;
pub const MSG_ESCORT_GATHER: u32 = 83097;
pub const MSG_ESCORT_GROUP_TRANSFER_NTF: u32 = 83098;
pub const MSG_ESCORT_GROUP_TRANSFER: u32 = 83099;
pub const MSG_ESCORT_RANK: u32 = 83100;
pub const MSG_ESCORT_CART_VAR_NTF: u32 = 31079;

/// `ErrorCodes.*` integers used by the escort service.
pub const ERROR_UNKNOWN: i32 = 24;
pub const ERROR_FEATURE_UNAVAILABLE: i32 = 28;
pub const ERROR_PARAMETER: i32 = 82;
pub const ERROR_ITEMS_SHORT: i32 = 154;
pub const ERROR_COOLDOWN: i32 = 161;
pub const ERROR_NOT_IN_GUILD: i32 = 462;
pub const ERROR_GUILD_PERMISSION: i32 = 466;
pub const ERROR_NPC_MISSING: i32 = 801;
pub const ERROR_NPC_TOO_FAR: i32 = 804;
pub const ERROR_NPC_PARAMETER: i32 = 806;

/// `TerritoryWarsClock`: only playbook 101 enables the territory war activity.
pub const ESCORT_PLAY_BOOK: i64 = 101;
pub const ESCORT_CART_NORMAL: i32 = 0;
pub const ESCORT_CART_ADVANCED: i32 = 1;
pub const ESCORT_CART_CONFIG_NORMAL: i64 = 4_910_001;
pub const ESCORT_CART_CONFIG_ADVANCED: i64 = 4_910_002;
/// Guild permission indices checked upstream: 17 (play-time scheduling) and 18
/// (advanced cart); 16 is the guild market right used by the market subset.
pub const GUILD_RIGHT_ESCORT_SCHEDULE: i32 = 17;
pub const GUILD_RIGHT_ESCORT_ADVANCED_CART: i32 = 18;
/// `TerritoryEscortService.Play.cs` `StartMaps` / `StartPoints` pairs.
pub const START_ROUTES: [(i64, i64); 3] = [(30_303, 3001), (30_302, 2001), (30_307, 7001)];
/// Configured escort terminal map and points.
pub const TERMINAL_MAP: i64 = 30_312;
pub const TERMINAL_POINTS: [i64; 2] = [12_001, 12_002];
pub const START_RADIUS: f32 = 6.0;
pub const TERMINAL_RADIUS: f32 = 6.0;
pub const PLAY_DURATION_SECS: i64 = 1800;
pub const SCORE_THRESHOLDS: [i64; 5] = [3_000, 7_000, 10_000, 15_000, 20_000];
pub const REWARD_AWARD_GROUP: i64 = 1001;

// Upstream's inferred score rules in `TerritoryEscortService.Actors.cs`.
const TRANSPORT_SCORE_RATE: f64 = 0.3;
const PARTIAL_ROB_RATE: f64 = 0.2;
const LETHAL_ROB_RATE: f64 = 0.5;
const DAMAGE_GOODS_LOSS_RATE: f64 = 0.2;
const CARGO_FREE_DELAY_SECS: i64 = 300;
const CARGO_LIFETIME_SECS: i64 = 1800;
const DEFAULT_GUILD_MIN_MEMBERS: i64 = 20;

// Upstream `TerritoryEscortService.Actors.cs` cargo actor/pickup constants.
pub const CARGO_UID_BASE: i64 = 1_i64 << 44;
pub const CARGO_NPC_TEMPLATE: i64 = 4_910_003;
pub const CARGO_INTERACTION_ID: i32 = 491_000_301;
pub const CARGO_PACK_ITEM: i32 = 1_258_002;
pub const CARGO_PICKUP_RADIUS: f32 = 5.0;

// ---------------------------------------------------------------------------
// Route / map helpers
// ---------------------------------------------------------------------------

/// Provides scene-editor point positions, matching upstream `WorldData.Map(scene).Points`.
pub trait EscortMap {
    fn point(&self, scene: i64, point_id: i64) -> Option<[f32; 3]>;
}

impl EscortMap for ro3_data::WorldData {
    fn point(&self, scene: i64, point_id: i64) -> Option<[f32; 3]> {
        self.map(scene)
            .points
            .get(&point_id)
            .map(|point| [point.x, point.y, point.z])
    }
}

impl EscortMap for BTreeMap<(i64, i64), [f32; 3]> {
    fn point(&self, scene: i64, point_id: i64) -> Option<[f32; 3]> {
        self.get(&(scene, point_id)).copied()
    }
}

impl<F> EscortMap for F
where
    F: Fn(i64, i64) -> Option<[f32; 3]>,
{
    fn point(&self, scene: i64, point_id: i64) -> Option<[f32; 3]> {
        self(scene, point_id)
    }
}

/// Upstream `Near`: finite 3D Euclidean distance `<= radius`.
pub fn near_position(a: [f32; 3], b: [f32; 3], radius: f32) -> bool {
    if !a.iter().chain(b.iter()).all(|value| value.is_finite())
        || !radius.is_finite()
        || radius < 0.0
    {
        return false;
    }
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    dx * dx + dy * dy + dz * dz <= radius * radius
}

fn near_point<M: EscortMap + ?Sized>(
    map: &M,
    position: [f32; 3],
    scene: i64,
    point_id: i64,
    radius: f32,
) -> bool {
    map.point(scene, point_id)
        .is_some_and(|point| near_position(position, point, radius))
}

fn start_scene_for(point_id: i64) -> Option<i64> {
    START_ROUTES
        .iter()
        .find(|(_, start_point)| *start_point == point_id)
        .map(|(scene, _)| *scene)
}

// ---------------------------------------------------------------------------
// Config parsing
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EscortCartConfigRow {
    pub id: i64,
    pub max_transport_num: i64,
    /// `_kDamageLevelArgs[*][1]` (percent thresholds, e.g. 66/33/1).
    pub damage_levels: Vec<i64>,
    /// `_kDrops[*][1]` (cumulative cargo totals per damage tier).
    pub drops: Vec<i64>,
}

impl EscortCartConfigRow {
    /// Rejects malformed damage data instead of guessing defaults.
    pub fn damage_rule(&self) -> Option<(&[i64], &[i64])> {
        if self.damage_levels.is_empty()
            || self.damage_levels.len() != self.drops.len()
            || self
                .damage_levels
                .iter()
                .any(|percent| !(0..=100).contains(percent))
            || self.drops.iter().any(|count| *count < 0)
            || self.drops.windows(2).any(|pair| pair[1] < pair[0])
        {
            return None;
        }
        Some((&self.damage_levels, &self.drops))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EscortStage {
    pub id: i64,
    pub stage_type: i32,
    pub round: i32,
    pub result_rule: i64,
    pub start_time: i64,
    pub end_time: i64,
}

impl EscortStage {
    pub fn is_trading(&self) -> bool {
        self.stage_type == 1
    }

    pub fn is_playing(&self) -> bool {
        self.stage_type == 2
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EscortClock {
    pub stages: Vec<EscortStage>,
}

fn parse_season_stage_spec(row: &Value, side: &str) -> Option<(i32, i64)> {
    let field = format!("_iSeason{side}StageInfo");
    let spec = row.get(&field)?.as_str()?;
    let mut parts = spec.split('|');
    let edge = parts.next()?.parse::<i32>().ok()?;
    let stage = parts.next()?.parse::<i64>().ok()?;
    if parts.next().is_some() || !matches!(edge, 1 | 2) {
        return None;
    }
    Some((edge, stage))
}

fn resolve_time_side(
    row: &Value,
    end: bool,
    season_start: i64,
    season_stages: &[(i64, i64, i64)],
) -> Option<i64> {
    let side = if end { "End" } else { "Start" };
    let absolute = int(row, &format!("_iGreenWich{side}"));
    if absolute > 0 {
        return Some(absolute);
    }
    let server_open = int(row, &format!("_iServerOpen{side}"));
    if server_open > 0 {
        return Some(season_start.saturating_add(server_open));
    }
    if row.get(format!("_iSeason{side}StageInfo")).is_some() {
        let (edge, stage) = parse_season_stage_spec(row, side)?;
        let chosen = match stage {
            0 => season_stages.iter().min_by_key(|(_, start, _)| *start)?,
            -1 => season_stages.iter().max_by_key(|(_, start, _)| *start)?,
            id => season_stages
                .iter()
                .filter(|(stage_id, _, _)| *stage_id == id)
                .min_by_key(|(_, start, _)| *start)?,
        };
        let base = if edge == 1 { chosen.1 } else { chosen.2 };
        let offset = int(row, &format!("_iSeason{side}StateInfoTime"));
        return Some(base.saturating_add(offset));
    }
    None
}

impl EscortClock {
    /// Parses `TerritoryWarStageConfig` + `TimeLimitConfig`. Any missing/invalid row
    /// or unresolvable time returns `None` so all stage-gated actions fail closed.
    pub fn from_data(
        data: &GameData,
        season_start: i64,
        season_stages: &[(i64, i64, i64)],
    ) -> Option<Self> {
        if !data.has_table("TerritoryWarStageConfig") || !data.has_table("TimeLimitConfig") {
            return None;
        }
        let mut rows = data
            .table("TerritoryWarStageConfig")
            .values()
            .collect::<Vec<_>>();
        rows.sort_by_key(|row| int(row, "_iStageID"));
        let mut stages = Vec::new();
        for row in rows {
            let id = int(row, "_iStageID");
            if id <= 0 {
                return None;
            }
            let stage_type = int(row, "_iStageType") as i32;
            let limit = int(row, "_iTimeLimitID");
            let mut windows = data
                .table("TimeLimitConfig")
                .values()
                .filter(|window| int(window, "_iTimeLimitId") == limit)
                .collect::<Vec<_>>();
            if windows.is_empty() {
                return None;
            }
            windows.sort_by_key(|window| (int(window, "_iId"), int(window, "_iTimeLimitId")));
            for window in windows {
                let start = resolve_time_side(window, false, season_start, season_stages)?;
                let end = resolve_time_side(window, true, season_start, season_stages)?;
                if start <= 0 || end <= start {
                    return None;
                }
                stages.push(EscortStage {
                    id,
                    stage_type,
                    round: ((id - 1) / 8 + 1) as i32,
                    result_rule: int(row, "_iResultRule"),
                    start_time: start,
                    end_time: end,
                });
            }
        }
        if stages.is_empty() {
            return None;
        }
        stages.sort_by(|a, b| {
            a.start_time
                .cmp(&b.start_time)
                .then_with(|| a.id.cmp(&b.id))
        });
        Some(Self { stages })
    }

    /// Upstream `At`: last active stage where `start <= seconds < end`; only
    /// `PlayBook=101` is enabled.
    pub fn at(&self, seconds: i64, play_book: i64) -> Option<&EscortStage> {
        if play_book != ESCORT_PLAY_BOOK || self.stages.is_empty() {
            return None;
        }
        self.stages
            .iter()
            .rev()
            .find(|stage| seconds >= stage.start_time && seconds < stage.end_time)
    }

    /// Upstream `RoundStage`: first stage matching the round and one of the types.
    pub fn round_stage(&self, round: i32, types: &[i32]) -> Option<&EscortStage> {
        self.stages
            .iter()
            .find(|stage| stage.round == round && types.contains(&stage.stage_type))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EscortConfig {
    pub carts: BTreeMap<i64, EscortCartConfigRow>,
    pub clock: Option<EscortClock>,
    /// `PublicParamConfig.TerritoryAuctionMinGuildMemberCount` (upstream `?? 20`).
    /// `None` means the present value was malformed and qualification fails closed.
    pub guild_min_members: Option<i64>,
    /// `EscortPointAreaConfig._iMapId` rows (used by upstream for escort maps/PvP).
    pub escort_maps: BTreeSet<i64>,
}

fn public_param_value<'a>(data: &'a GameData, key: &str) -> Option<&'a Value> {
    let row = data.table("PublicParamConfig").get(key)?;
    if row.is_object() {
        row.get("_kValue").or(Some(row))
    } else {
        Some(row)
    }
}

fn parse_int_column_rows(value: Option<&Value>) -> Vec<i64> {
    let Some(Value::Array(rows)) = value else {
        return Vec::new();
    };
    let mut parsed = Vec::with_capacity(rows.len());
    for row in rows {
        let Some(columns) = row.as_array() else {
            return Vec::new();
        };
        let Some(column) = columns.get(1).and_then(int_value) else {
            return Vec::new();
        };
        parsed.push(column);
    }
    parsed
}

impl EscortConfig {
    /// Parses with `season_start = 0` (correct for absolute Greenwich windows).
    pub fn from_data(data: &GameData) -> Self {
        Self::from_data_with_season_start(data, 0)
    }

    pub fn from_data_with_season_start(data: &GameData, season_start: i64) -> Self {
        Self::from_data_with_season_stages(data, season_start, &[])
    }

    pub fn from_data_with_season_stages(
        data: &GameData,
        season_start: i64,
        season_stages: &[(i64, i64, i64)],
    ) -> Self {
        let mut carts = BTreeMap::new();
        for id in [ESCORT_CART_CONFIG_NORMAL, ESCORT_CART_CONFIG_ADVANCED] {
            let Some(row) = data.row("EscortCartConfig", id) else {
                continue;
            };
            let max_transport_num = int(row, "_iMaxTransportNum");
            if max_transport_num <= 0 {
                continue;
            }
            carts.insert(
                id,
                EscortCartConfigRow {
                    id,
                    max_transport_num,
                    damage_levels: parse_int_column_rows(row.get("_kDamageLevelArgs")),
                    drops: parse_int_column_rows(row.get("_kDrops")),
                },
            );
        }
        let clock = EscortClock::from_data(data, season_start, season_stages);
        let guild_min_members =
            match public_param_value(data, "TerritoryAuctionMinGuildMemberCount") {
                None => Some(DEFAULT_GUILD_MIN_MEMBERS),
                Some(value) => int_value(value).filter(|members| *members >= 0),
            };
        let mut escort_maps = BTreeSet::new();
        for row in data.table("EscortPointAreaConfig").values() {
            let map_id = int(row, "_iMapId");
            if map_id > 0 {
                escort_maps.insert(map_id);
            }
        }
        Self {
            carts,
            clock,
            guild_min_members,
            escort_maps,
        }
    }

    pub fn cart_config(&self, cart_type: i32) -> Option<&EscortCartConfigRow> {
        let id = match cart_type {
            ESCORT_CART_NORMAL => ESCORT_CART_CONFIG_NORMAL,
            ESCORT_CART_ADVANCED => ESCORT_CART_CONFIG_ADVANCED,
            _ => return None,
        };
        self.carts.get(&id)
    }

    pub fn stage_at(&self, now: i64, play_book: i64) -> Option<&EscortStage> {
        self.clock.as_ref()?.at(now, play_book)
    }

    pub fn round_stage(&self, round: i32, stage_type: i32) -> Option<&EscortStage> {
        self.clock.as_ref()?.round_stage(round, &[stage_type])
    }

    pub fn on_escort_map(&self, scene: i64) -> bool {
        self.escort_maps.contains(&scene)
    }
}

/// Upstream `StageData`: 83085/83078 carry two fields plus an inferred stage enum.
pub fn stage_response(
    config: &EscortConfig,
    now: i64,
    play_book: i64,
) -> TerritoryWarsEscortStageRes {
    let current = config.stage_at(now, play_book);
    let (stage, start_time, end_time) = match current {
        Some(stage) if stage.is_trading() => (
            TerritoryWarsEscortStage::Trading as i32,
            stage.start_time,
            stage.end_time,
        ),
        Some(stage) if stage.is_playing() => (
            TerritoryWarsEscortStage::Playing as i32,
            stage.start_time,
            stage.end_time,
        ),
        _ => (TerritoryWarsEscortStage::None as i32, 0, 0),
    };
    TerritoryWarsEscortStageRes {
        stage,
        start_time,
        end_time,
    }
}

// ---------------------------------------------------------------------------
// Durable model
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EscortPersistError {
    Json,
    Invalid(&'static str),
}

impl std::fmt::Display for EscortPersistError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Json => formatter.write_str("escort persisted JSON is malformed"),
            Self::Invalid(reason) => {
                write!(formatter, "escort persisted state is invalid: {reason}")
            }
        }
    }
}

impl std::error::Error for EscortPersistError {}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "PascalCase")]
pub struct EscortRoleProgress {
    pub score_by_round: BTreeMap<i32, i64>,
    pub claimed_by_round: BTreeMap<i32, BTreeSet<i32>>,
    pub last_guild_by_round: BTreeMap<i32, i64>,
}

impl EscortRoleProgress {
    fn validate(&self) -> Result<(), EscortPersistError> {
        for (round, score) in &self.score_by_round {
            if *round <= 0 || *score < 0 {
                return Err(EscortPersistError::Invalid("role progress score"));
            }
        }
        for (round, claims) in &self.claimed_by_round {
            if *round <= 0 || claims.iter().any(|index| !(0..=4).contains(index)) {
                return Err(EscortPersistError::Invalid("role progress claims"));
            }
        }
        for (round, guild) in &self.last_guild_by_round {
            if *round <= 0 || *guild < 0 {
                return Err(EscortPersistError::Invalid("role progress guild"));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "PascalCase")]
pub struct EscortRoleState {
    pub season_start: i64,
    pub play_book: i32,
    pub cycle: i64,
    pub score_by_round: BTreeMap<i32, i64>,
    pub claimed_by_round: BTreeMap<i32, BTreeSet<i32>>,
    pub last_guild_by_round: BTreeMap<i32, i64>,
    pub archives: BTreeMap<String, EscortRoleProgress>,
}

/// Upstream `TerritoryWarsClock.EpochOf`.
pub fn epoch_of(season_start: i64, play_book: i32, cycle: i64) -> String {
    if cycle > 0 {
        format!("{season_start}:{play_book}:{cycle}")
    } else {
        format!("{season_start}:{play_book}")
    }
}

impl EscortRoleState {
    pub fn new(season_start: i64, play_book: i32, cycle: i64) -> Self {
        Self {
            season_start,
            play_book,
            cycle,
            ..Default::default()
        }
    }

    pub fn score(&self, round: i32) -> i64 {
        self.score_by_round.get(&round).copied().unwrap_or(0)
    }

    pub fn claimed(&self, round: i32, index: i32) -> bool {
        self.claimed_by_round
            .get(&round)
            .is_some_and(|claims| claims.contains(&index))
    }

    /// Upstream `AlignRole`: archives the prior epoch and restores/clears the new one.
    pub fn align_epoch(&mut self, season_start: i64, play_book: i32, cycle: i64) -> bool {
        if self.season_start == season_start && self.play_book == play_book && self.cycle == cycle {
            return false;
        }
        let previous = epoch_of(self.season_start, self.play_book, self.cycle);
        if self.season_start != 0 || self.play_book != 0 {
            self.archives.insert(
                previous,
                EscortRoleProgress {
                    score_by_round: std::mem::take(&mut self.score_by_round),
                    claimed_by_round: std::mem::take(&mut self.claimed_by_round),
                    last_guild_by_round: std::mem::take(&mut self.last_guild_by_round),
                },
            );
        }
        let target = epoch_of(season_start, play_book, cycle);
        if let Some(restored) = self.archives.remove(&target) {
            self.score_by_round = restored.score_by_round;
            self.claimed_by_round = restored.claimed_by_round;
            self.last_guild_by_round = restored.last_guild_by_round;
        } else {
            self.score_by_round.clear();
            self.claimed_by_round.clear();
            self.last_guild_by_round.clear();
        }
        self.season_start = season_start;
        self.play_book = play_book;
        self.cycle = cycle;
        true
    }

    pub fn validate(&self) -> Result<(), EscortPersistError> {
        if self.season_start < 0 || self.play_book < 0 || self.cycle < 0 {
            return Err(EscortPersistError::Invalid("role epoch"));
        }
        EscortRoleProgress {
            score_by_round: self.score_by_round.clone(),
            claimed_by_round: self.claimed_by_round.clone(),
            last_guild_by_round: self.last_guild_by_round.clone(),
        }
        .validate()?;
        for (epoch, progress) in &self.archives {
            if epoch.is_empty() {
                return Err(EscortPersistError::Invalid("role archive key"));
            }
            progress.validate()?;
        }
        Ok(())
    }

    pub fn to_json(&self) -> Result<Vec<u8>, EscortPersistError> {
        self.validate()?;
        serde_json::to_vec(self).map_err(|_| EscortPersistError::Json)
    }

    pub fn from_json(bytes: &[u8]) -> Result<Self, EscortPersistError> {
        let state: Self = serde_json::from_slice(bytes).map_err(|_| EscortPersistError::Json)?;
        state.validate()?;
        Ok(state)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "PascalCase")]
pub struct EscortPlayState {
    pub round: i32,
    pub zone: i32,
    pub start: i64,
    pub buy_num: i64,
    pub sell_num: i64,
    pub to_transport: i64,
    pub transported: i64,
    pub point: i32,
    pub started_carts: i32,
    pub finished_carts: i32,
    pub score: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "PascalCase")]
pub struct EscortCartState {
    pub id: i64,
    pub guild: i64,
    pub owner: i64,
    pub round: i32,
    pub cart_type: i32,
    pub point: i32,
    pub count: i64,
    pub origin_count: i64,
    pub damage_tier: i32,
    pub current_hp: i64,
    pub started: i64,
    pub scene: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "PascalCase")]
pub struct EscortCargoState {
    pub id: i64,
    pub scene: i64,
    pub looter_guild: i64,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub free_after: i64,
    pub expires: i64,
    pub picked: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "PascalCase")]
pub struct EscortLedger {
    pub season_start: i64,
    pub play_book: i32,
    pub cycle: i64,
    pub next_cart_id: i64,
    pub next_cargo_id: i64,
    pub goods: BTreeMap<i64, i64>,
    pub carts: BTreeMap<i64, EscortCartState>,
    pub cargo: BTreeMap<i64, EscortCargoState>,
    pub play: BTreeMap<i64, EscortPlayState>,
    pub scores_by_round: BTreeMap<i64, BTreeMap<i32, i64>>,
    pub stock_rounds: BTreeMap<i64, BTreeSet<i32>>,
}

impl Default for EscortLedger {
    fn default() -> Self {
        Self {
            season_start: 0,
            play_book: 0,
            cycle: 0,
            next_cart_id: 1,
            next_cargo_id: 1,
            goods: BTreeMap::new(),
            carts: BTreeMap::new(),
            cargo: BTreeMap::new(),
            play: BTreeMap::new(),
            scores_by_round: BTreeMap::new(),
            stock_rounds: BTreeMap::new(),
        }
    }
}

impl EscortLedger {
    pub fn validate(&self) -> Result<(), EscortPersistError> {
        if self.season_start < 0 || self.play_book < 0 || self.cycle < 0 {
            return Err(EscortPersistError::Invalid("ledger epoch"));
        }
        if self.next_cart_id <= 0 || self.next_cargo_id <= 0 {
            return Err(EscortPersistError::Invalid("ledger next id"));
        }
        for (guild, goods) in &self.goods {
            if *guild <= 0 || *goods < 0 {
                return Err(EscortPersistError::Invalid("ledger goods"));
            }
        }
        for (id, cart) in &self.carts {
            if *id <= 0
                || cart.id != *id
                || cart.guild <= 0
                || cart.owner <= 0
                || cart.round <= 0
                || !(ESCORT_CART_NORMAL..=ESCORT_CART_ADVANCED).contains(&cart.cart_type)
                || cart.point <= 0
                || cart.count < 0
                || cart.origin_count < cart.count
                || cart.damage_tier < 0
                || cart.current_hp < 0
                || cart.started < 0
                || cart.scene <= 0
            {
                return Err(EscortPersistError::Invalid("ledger cart"));
            }
        }
        for (id, cargo) in &self.cargo {
            if *id <= 0
                || *id >= CARGO_UID_BASE
                || cargo.id != *id
                || cargo.scene <= 0
                || cargo.looter_guild <= 0
                || !cargo.x.is_finite()
                || !cargo.y.is_finite()
                || !cargo.z.is_finite()
                || cargo.free_after < 0
                || cargo.expires < cargo.free_after
            {
                return Err(EscortPersistError::Invalid("ledger cargo"));
            }
        }
        for (guild, play) in &self.play {
            if *guild <= 0
                || play.round <= 0
                || play.start < 0
                || play.buy_num < 0
                || play.sell_num < 0
                || play.to_transport < 0
                || play.transported < 0
                || play.point < 0
                || play.started_carts < 0
                || play.finished_carts < 0
                || play.score < 0
            {
                return Err(EscortPersistError::Invalid("ledger play state"));
            }
        }
        for (guild, rounds) in &self.scores_by_round {
            if *guild <= 0 {
                return Err(EscortPersistError::Invalid("ledger score guild"));
            }
            for (round, score) in rounds {
                if *round <= 0 || *score < 0 {
                    return Err(EscortPersistError::Invalid("ledger score row"));
                }
            }
        }
        for (guild, rounds) in &self.stock_rounds {
            if *guild <= 0 || rounds.iter().any(|round| *round <= 0) {
                return Err(EscortPersistError::Invalid("ledger stock rounds"));
            }
        }
        Ok(())
    }

    pub fn to_json(&self) -> Result<Vec<u8>, EscortPersistError> {
        self.validate()?;
        serde_json::to_vec(self).map_err(|_| EscortPersistError::Json)
    }

    pub fn from_json(bytes: &[u8]) -> Result<Self, EscortPersistError> {
        let ledger: Self = serde_json::from_slice(bytes).map_err(|_| EscortPersistError::Json)?;
        ledger.validate()?;
        Ok(ledger)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "PascalCase")]
pub struct EscortSnapshot {
    pub ledger: EscortLedger,
    pub roles: BTreeMap<i64, EscortRoleState>,
}

// ---------------------------------------------------------------------------
// Actor/context and result views
// ---------------------------------------------------------------------------

/// Caller-supplied session facts for the pure model.
#[derive(Debug, Clone, PartialEq)]
pub struct EscortActor {
    pub role_id: i64,
    /// `<= 0` means the role has no guild (upstream `Own(s) == null`).
    pub guild_id: i64,
    pub dead: bool,
    pub scene_loading: bool,
    /// Upstream `EscortLine`: `InstanceId == 0 && LineNumber == 1`.
    pub main_line: bool,
    pub scene: i64,
    pub position: [f32; 3],
    pub play_book: i64,
    pub season_start_secs: i64,
    pub can_set_play_time: bool,
    pub can_use_advanced_cart: bool,
    pub team_id: i64,
}

impl Default for EscortActor {
    fn default() -> Self {
        Self {
            role_id: 0,
            guild_id: 0,
            dead: false,
            scene_loading: false,
            main_line: true,
            scene: 0,
            position: [0.0, 0.0, 0.0],
            play_book: ESCORT_PLAY_BOOK,
            season_start_secs: 0,
            can_set_play_time: false,
            can_use_advanced_cart: false,
            team_id: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CartStartResult {
    pub result: i32,
    pub cart_type: i32,
    pub cart_id: i64,
    pub transport_num: i64,
    pub cart: Option<EscortCartState>,
    pub guild_started: bool,
    pub remaining_goods: i64,
}

impl CartStartResult {
    fn error(cart_type: i32, result: i32) -> Self {
        Self {
            result,
            cart_type,
            cart_id: 0,
            transport_num: 0,
            cart: None,
            guild_started: false,
            remaining_goods: 0,
        }
    }

    pub fn to_proto(&self) -> TerritoryWarsEscortCartRes {
        TerritoryWarsEscortCartRes {
            cart_type: self.cart_type,
            cart_id: self.cart_id,
            transport_num: self.transport_num,
            result: self.result,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CartDamageResult {
    pub changed: bool,
    pub result: i32,
    pub tier_changed: bool,
    pub destroyed: bool,
    pub remaining: i64,
    pub remaining_hp: i64,
    pub score_gained: i64,
    pub cargo_ids: Vec<i64>,
    pub cart: Option<EscortCartState>,
}

impl CartDamageResult {
    fn ignored() -> Self {
        Self {
            changed: false,
            result: 0,
            tier_changed: false,
            destroyed: false,
            remaining: 0,
            remaining_hp: 0,
            score_gained: 0,
            cargo_ids: Vec::new(),
            cart: None,
        }
    }

    fn closed() -> Self {
        Self {
            result: ERROR_UNKNOWN,
            ..Self::ignored()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmitRefusal {
    StageNotPlaying,
    Dead,
    WrongScene,
    WrongLine,
    SceneLoading,
    InvalidTerminalPoint,
    PointTooFar,
    CartMissing,
    NotOwner,
    WrongRound,
    GuildMismatch,
    NotAfterStart,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmitSuccess {
    pub cart_type: i32,
    pub cart_id: i64,
    pub guild_id: i64,
    pub team_id: i64,
    pub origin_transport_num: i64,
    pub final_transport_num: i64,
    pub player_id: i64,
}

impl SubmitSuccess {
    pub fn to_proto(&self) -> TerritoryWarsEscortSuccessNtf {
        TerritoryWarsEscortSuccessNtf {
            cart_type: self.cart_type,
            cart_id: self.cart_id,
            guild_id: self.guild_id,
            team_id: self.team_id,
            origin_transport_num: self.origin_transport_num,
            final_transport_num: self.final_transport_num,
            player_id: self.player_id,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmitResult {
    pub accepted: bool,
    pub refusal: Option<SubmitRefusal>,
    pub success: Option<SubmitSuccess>,
    pub guild_transport: i64,
    pub role_score: i64,
}

impl SubmitResult {
    fn refused(refusal: SubmitRefusal) -> Self {
        Self {
            accepted: false,
            refusal: Some(refusal),
            success: None,
            guild_transport: 0,
            role_score: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayTimeResult {
    pub start_day_seconds: i32,
    pub result: i32,
    pub start_time: i64,
}

impl PlayTimeResult {
    pub fn to_proto(&self) -> TerritoryWarsEscortPlayTimeRes {
        TerritoryWarsEscortPlayTimeRes {
            start_day_seconds: self.start_day_seconds,
            result: self.result,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RewardObligation {
    pub role_id: i64,
    pub round: i32,
    pub award_index: i32,
    pub award_group: i64,
    pub score: i64,
    pub threshold: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimResult {
    pub accepted: bool,
    pub result: i32,
    pub obligation: Option<RewardObligation>,
    pub score: i64,
    pub award_states: Vec<i32>,
}

impl ClaimResult {
    pub fn to_proto(&self) -> TerritoryWarsEscortGuildPlayerScoreRes {
        TerritoryWarsEscortGuildPlayerScoreRes {
            score: self.score,
            award_states: self.award_states.clone(),
        }
    }
}

/// Resolve the configured score award through the same safe award/progression
/// pipeline as other server rewards. No reward is granted here.
pub(crate) fn resolve_claim_reward(
    data: &GameData,
    role: &RoleInWorld,
    obligation: &RewardObligation,
    open_day: i64,
) -> Result<crate::progression::Reward, i32> {
    if obligation.role_id != role.row.id || obligation.award_group != REWARD_AWARD_GROUP {
        return Err(crate::progression::ERROR_REWARD);
    }
    crate::progression::reward(data, role, obligation.award_group, open_day)
}

fn escort_capacity_ok(data: &GameData, items: &[crate::ItemRow]) -> bool {
    let mut counts: BTreeMap<i32, usize> = BTreeMap::new();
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

/// Resolve the one configured cargo pack without consuming it. Missing item or
/// bag configuration fails closed, as does an invalid fixed grant.
pub(crate) fn resolve_cargo_reward(
    data: &GameData,
    role: &RoleInWorld,
    grant: CargoPickupGrant,
) -> Result<crate::progression::Reward, i32> {
    if grant.role_id != role.row.id
        || grant.cargo_id <= 0
        || grant.item_entry != CARGO_PACK_ITEM
        || grant.count != 1
        || data
            .row("ItemConfig", i64::from(grant.item_entry))
            .is_none()
    {
        return Err(crate::progression::ERROR_REWARD);
    }
    let mut items = role.items.clone();
    let mut currency = role.currency.clone();
    crate::grant_items(
        data,
        &mut items,
        &mut currency,
        &[(i64::from(grant.item_entry), i64::from(grant.count))],
    );
    if !escort_capacity_ok(data, &items) {
        return Err(crate::progression::ERROR_BAG_FULL);
    }
    Ok(crate::progression::Reward {
        level: role.row.level,
        exp: role.row.exp,
        job_level: role.row.job_level,
        job_exp: role.row.job_exp,
        items,
        currency,
        granted_exp: 0,
        granted_job_exp: 0,
    })
}

type EscortRuntimeParts = (Vec<u8>, Vec<(i64, Vec<u8>)>);

fn encode_runtime_parts(runtime: &EscortRuntime) -> Result<EscortRuntimeParts, EscortPersistError> {
    let ledger = runtime.ledger().to_json()?;
    let mut roles = Vec::with_capacity(runtime.roles.len());
    for (role_id, state) in runtime.roles() {
        roles.push((*role_id, state.to_json()?));
    }
    Ok((ledger, roles))
}

/// One writer transaction for character progression/bag and the staged escort
/// ledger/claim or pickup marker. The expected snapshot CAS makes retries and
/// concurrent escort commits fail closed instead of paying twice.
fn commit_escort_reward_in(
    conn: &rusqlite::Connection,
    role_id: i64,
    reward: &crate::progression::Reward,
    expected: &EscortRuntime,
    next: &EscortRuntime,
) -> Result<bool, ro3_db::DbError> {
    if role_id <= 0 {
        return Err(ro3_db::DbError::Rejected);
    }
    let (expected_ledger, expected_roles) = encode_runtime_parts(expected)
        .map_err(|error| ro3_db::DbError::Commit(error.to_string()))?;
    let (next_ledger, next_roles) =
        encode_runtime_parts(next).map_err(|error| ro3_db::DbError::Commit(error.to_string()))?;
    let persisted_ledger: Option<Vec<u8>> = conn
        .query_row(
            "SELECT state FROM territory_escort WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if persisted_ledger.as_deref() != Some(expected_ledger.as_slice()) {
        return Ok(false);
    }
    for (expected_role_id, expected_bytes) in expected_roles {
        if expected_role_id != role_id {
            continue;
        }
        let persisted: Option<Vec<u8>> = conn
            .query_row(
                "SELECT state FROM territory_escort_role WHERE role_id = ?1",
                [role_id],
                |row| row.get(0),
            )
            .optional()?;
        if persisted.as_deref() != Some(expected_bytes.as_slice()) {
            return Ok(false);
        }
    }
    let changed = conn.execute(
        "UPDATE role SET level = ?1, exp = ?2, job_level = ?3, job_exp = ?4 WHERE id = ?5",
        rusqlite::params![
            reward.level,
            reward.exp,
            reward.job_level,
            reward.job_exp,
            role_id
        ],
    )?;
    if changed != 1 {
        return Err(ro3_db::DbError::Rejected);
    }
    conn.execute("DELETE FROM item WHERE role_id = ?1", [role_id])?;
    for item in &reward.items {
        conn.execute(
            "INSERT INTO item
             (role_id, guid, entry, stack, pack, sort, expire_tm, is_locked, grid, attrs, enchantments)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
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
                serde_json::to_string(&item.attrs).map_err(|error| {
                    ro3_db::DbError::Commit(format!("escort item attrs: {error}"))
                })?,
                serde_json::to_string(&item.enchantments).map_err(|error| {
                    ro3_db::DbError::Commit(format!("escort item enchantments: {error}"))
                })?,
            ],
        )?;
    }
    conn.execute("DELETE FROM currency WHERE role_id = ?1", [role_id])?;
    for (entry, amount) in &reward.currency {
        conn.execute(
            "INSERT INTO currency (role_id, entry, amount) VALUES (?1, ?2, ?3)",
            rusqlite::params![role_id, entry, amount],
        )?;
    }
    conn.execute(
        "INSERT INTO territory_escort(id, state) VALUES(1, ?1)
         ON CONFLICT(id) DO UPDATE SET state = excluded.state",
        [&next_ledger],
    )?;
    for (next_role_id, bytes) in next_roles {
        conn.execute(
            "INSERT INTO territory_escort_role(role_id, state) VALUES (?1, ?2)
             ON CONFLICT(role_id) DO UPDATE SET state = excluded.state",
            rusqlite::params![next_role_id, bytes],
        )?;
    }
    Ok(true)
}

/// Async reward boundary used by the commit-aware message adapter. `false`
/// means the expected snapshot is stale/already committed; `Err` leaves the
/// caller's live runtime untouched and the DB transaction rolled back.
pub(crate) async fn commit_escort_reward(
    roles: &crate::RoleStore,
    role_id: i64,
    reward: &crate::progression::Reward,
    expected: &EscortRuntime,
    next: &EscortRuntime,
) -> Result<bool, String> {
    let expected = expected.clone();
    let next = next.clone();
    let reward = reward.clone();
    roles
        .db()
        .write(move |conn| commit_escort_reward_in(conn, role_id, &reward, &expected, &next))
        .await
        .map_err(|error| format!("escort reward commit failed: {error}"))
}

/// Writer transaction for the staged cart damage transition. Upstream commits
/// HP, damage tier, cargo, guild/role score and lethal cart removal together;
/// the full expected escort snapshot is compared before any row is written so
/// a stale hit or replay cannot apply damage or score twice.
fn commit_escort_cart_damage_in(
    conn: &rusqlite::Connection,
    expected: &EscortRuntime,
    transition: &EscortCartDamageTransition,
) -> Result<bool, ro3_db::DbError> {
    if !transition.result.changed {
        return Err(ro3_db::DbError::Rejected);
    }
    let (expected_ledger, expected_roles) = encode_runtime_parts(expected)
        .map_err(|error| ro3_db::DbError::Commit(error.to_string()))?;
    let (next_ledger, next_roles) = encode_runtime_parts(&transition.runtime)
        .map_err(|error| ro3_db::DbError::Commit(error.to_string()))?;
    let persisted_ledger: Option<Vec<u8>> = conn
        .query_row(
            "SELECT state FROM territory_escort WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if persisted_ledger.as_deref() != Some(expected_ledger.as_slice()) {
        return Ok(false);
    }
    let expected_role_ids = expected.roles().keys().copied().collect::<BTreeSet<_>>();
    let mut statement = conn.prepare("SELECT role_id FROM territory_escort_role")?;
    let persisted_role_ids = statement
        .query_map([], |row| row.get::<_, i64>(0))?
        .collect::<rusqlite::Result<BTreeSet<_>>>()?;
    drop(statement);
    if persisted_role_ids != expected_role_ids {
        return Ok(false);
    }
    for (expected_role_id, expected_bytes) in expected_roles {
        let persisted: Option<Vec<u8>> = conn
            .query_row(
                "SELECT state FROM territory_escort_role WHERE role_id = ?1",
                [expected_role_id],
                |row| row.get(0),
            )
            .optional()?;
        if persisted.as_deref() != Some(expected_bytes.as_slice()) {
            return Ok(false);
        }
    }
    conn.execute(
        "INSERT INTO territory_escort(id, state) VALUES(1, ?1)
         ON CONFLICT(id) DO UPDATE SET state = excluded.state",
        [&next_ledger],
    )?;
    for (next_role_id, bytes) in next_roles {
        conn.execute(
            "INSERT INTO territory_escort_role(role_id, state) VALUES (?1, ?2)
             ON CONFLICT(role_id) DO UPDATE SET state = excluded.state",
            rusqlite::params![next_role_id, bytes],
        )?;
    }
    Ok(true)
}

/// Atomic cart-damage persistence boundary. The caller stages damage without
/// mutating its live runtime/actor, then adopts `transition` only when this
/// returns `Ok(true)`. `Ok(false)` is a stale snapshot/replay; `Err` means the
/// writer transaction rolled back.
pub(crate) async fn commit_escort_cart_damage(
    db: &std::sync::Arc<ro3_db::Db>,
    expected: &EscortRuntime,
    transition: &EscortCartDamageTransition,
) -> Result<bool, String> {
    let expected = expected.clone();
    let transition = transition.clone();
    db.write(move |conn| commit_escort_cart_damage_in(conn, &expected, &transition))
        .await
        .map_err(|error| format!("escort cart damage commit failed: {error}"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EscortGuildQualification {
    pub guild_id: i64,
    pub create_time_ms: i64,
    pub member_count: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReconcileOutcome {
    pub changed: bool,
    pub trading: bool,
    pub playing: bool,
    pub stage_type: i32,
    /// `(guild_id, load)` granted once for this round.
    pub granted_stock: Vec<(i64, i64)>,
    /// Cart reservations returned to guild goods when play is closed.
    pub refunded_carts: Vec<EscortCartState>,
    /// Cargo marked picked because play closed or its expiry was reached.
    pub expired_cargo: Vec<i64>,
}

/// Upstream `SendScoreAsync` award states: 2 claimed, 1 claimable, 0 locked.
pub fn award_states_for(score: i64, claimed: &BTreeSet<i32>) -> Vec<i32> {
    (0..5)
        .map(|index| {
            if claimed.contains(&index) {
                2
            } else if score >= SCORE_THRESHOLDS[index as usize] {
                1
            } else {
                0
            }
        })
        .collect()
}

/// One configured 1258002 pack granted by a successful cargo pickup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CargoPickupGrant {
    pub role_id: i64,
    pub cargo_id: i64,
    pub item_entry: i32,
    pub count: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CargoPickupRefusal {
    InvalidInteraction,
    CargoMissing,
    FeatureUnavailable,
    GuildPermission,
    PointTooFar,
    RewardFailed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CargoPickupResult {
    pub accepted: bool,
    pub result: i32,
    pub refusal: Option<CargoPickupRefusal>,
    pub grant: Option<CargoPickupGrant>,
}

impl CargoPickupResult {
    fn refused(refusal: CargoPickupRefusal, result: i32) -> Self {
        Self {
            accepted: false,
            result,
            refusal: Some(refusal),
            grant: None,
        }
    }
}

/// Upstream cargo UID namespace check. Only this range is intercepted from the
/// generic 32700 NPC path.
pub fn is_cargo_uid(uid: i64) -> bool {
    (CARGO_UID_BASE..CARGO_UID_BASE.saturating_mul(2)).contains(&uid)
}

pub fn cargo_uid(cargo_id: i64) -> Option<i64> {
    (cargo_id > 0 && cargo_id < CARGO_UID_BASE).then_some(CARGO_UID_BASE | cargo_id)
}

pub fn cargo_id_from_uid(uid: i64) -> Option<i64> {
    is_cargo_uid(uid)
        .then_some(uid & !CARGO_UID_BASE)
        .filter(|id| *id > 0)
}

/// Cargo entity presentation from upstream `CargoUnit.Entity`.
pub fn cargo_entity(cargo: &EscortCargoState, now_ms: u64) -> EntityBase {
    EntityBase {
        uuid: cargo_uid(cargo.id).unwrap_or_default() as u64,
        entity_template_id: CARGO_NPC_TEMPLATE as u64,
        entity_type: 2,
        state: EntityState::Alive as i32,
        notify_type: entity_base::NotifyType::All as i32,
        movement_info: Some(MovementInfo {
            pos: Some(Vec3 {
                x: cargo.x,
                y: cargo.y,
                z: cargo.z,
            }),
            server_time: now_ms as i64,
            move_type: MovementType::MoveTypeNone as i32,
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// AOI candidates contain only live, unexpired cargo while escort play is active.
pub fn cargo_aoi_candidates(
    ledger: &EscortLedger,
    scene: i64,
    now: i64,
    playing: bool,
) -> Vec<aoi::Candidate> {
    if !playing {
        return Vec::new();
    }
    ledger
        .cargo
        .values()
        .filter(|cargo| !cargo.picked && cargo.scene == scene && cargo.expires > now)
        .filter_map(|cargo| {
            cargo_uid(cargo.id).map(|uid| aoi::Candidate {
                entity: aoi::Entity::Npc(uid),
                pos: [cargo.x, cargo.y, cargo.z],
            })
        })
        .collect()
}

/// Live cargo UIDs that must be removed after pickup/expiry/stage close.
pub fn cargo_actor_cleanup(
    current: &BTreeSet<i64>,
    ledger: &EscortLedger,
    now: i64,
    playing: bool,
) -> Vec<i64> {
    let wanted: BTreeSet<i64> = ledger
        .cargo
        .values()
        .filter(|cargo| playing && !cargo.picked && cargo.expires > now)
        .filter_map(|cargo| cargo_uid(cargo.id))
        .collect();
    current.difference(&wanted).copied().collect()
}

/// Transient combat/AOI projection of a cart. The UID belongs to the parent's
/// actor allocator; this module does not invent a second wire UID namespace.
/// Position and max HP are supplied by the authoritative scene/combat runtime,
/// while cargo, damage tiers and death remain in [`EscortRuntime`].
#[derive(Debug, Clone, PartialEq)]
pub struct EscortCartActor {
    pub uid: i64,
    pub cart_id: i64,
    pub entity_template_id: i64,
    pub scene: i64,
    pub position: [f32; 3],
    pub max_hp: i64,
    pub hp: i64,
    pub dead: bool,
}

/// A damage transition staged against cloned runtime/actor state. Nothing is
/// visible to callers until the in-memory apply or the atomic DB commit succeeds.
#[derive(Debug, Clone, PartialEq)]
pub struct EscortCartDamageTransition {
    pub runtime: EscortRuntime,
    pub actor: EscortCartActor,
    pub result: CartDamageResult,
}

impl EscortCartActor {
    /// Creates a live projection. UID/template/position/HP come from the parent's
    /// actor and combat runtime; no wire namespace or cart stat is guessed here.
    pub fn spawn(
        cart: &EscortCartState,
        uid: i64,
        entity_template_id: i64,
        position: [f32; 3],
        max_hp: i64,
        current_hp: i64,
    ) -> Result<Self, EscortPersistError> {
        if uid <= 0
            || is_cargo_uid(uid)
            || entity_template_id <= 0
            || cart.id <= 0
            || cart.scene <= 0
            || max_hp <= 0
            || !(0..=max_hp).contains(&current_hp)
            || !position.iter().all(|value| value.is_finite())
        {
            return Err(EscortPersistError::Invalid("cart actor"));
        }
        Ok(Self {
            uid,
            cart_id: cart.id,
            entity_template_id,
            scene: cart.scene,
            position,
            max_hp,
            hp: current_hp,
            dead: current_hp == 0,
        })
    }

    pub fn alive(&self) -> bool {
        !self.dead && self.hp > 0
    }

    /// Rejects non-finite/dead movement without changing the projection.
    pub fn move_to(&mut self, position: [f32; 3]) -> bool {
        if !self.alive() || !position.iter().all(|value| value.is_finite()) {
            return false;
        }
        self.position = position;
        true
    }

    /// Stages authoritative effective damage without mutating either input.
    /// Combat hit/defence validation stays in the caller. A live actor whose HP
    /// or scene disagrees with the durable cart fails closed instead of applying
    /// a stale hit; a fresh cart's persisted zero HP means the actor starts at
    /// its authoritative max HP, matching upstream `MakeCart`.
    #[allow(clippy::too_many_arguments)]
    pub fn stage_damage(
        &self,
        runtime: &EscortRuntime,
        config: &EscortConfig,
        attacker: &EscortActor,
        effective_damage: i64,
        now: i64,
    ) -> EscortCartDamageTransition {
        let mut actor = self.clone();
        let mut next_runtime = runtime.clone();
        let result = if !actor.alive() || effective_damage <= 0 {
            CartDamageResult::ignored()
        } else if let Some(cart) = runtime.cart(actor.cart_id) {
            if actor.scene != cart.scene
                || actor.max_hp <= 0
                || !(0..=actor.max_hp).contains(&actor.hp)
                || (cart.current_hp == 0 && actor.hp != actor.max_hp)
                || (cart.current_hp > 0 && cart.current_hp != actor.hp)
            {
                CartDamageResult::closed()
            } else {
                let hp_after = actor.hp.saturating_sub(effective_damage);
                let result = next_runtime.apply_cart_damage(
                    config,
                    attacker,
                    actor.cart_id,
                    actor.position,
                    actor.max_hp,
                    hp_after,
                    effective_damage,
                    now,
                );
                if result.changed {
                    actor.hp = result.remaining_hp;
                    actor.dead = result.destroyed;
                }
                result
            }
        } else {
            CartDamageResult::ignored()
        };
        EscortCartDamageTransition {
            runtime: next_runtime,
            actor,
            result,
        }
    }

    /// Applies an already-authoritative effective damage through the existing
    /// escort transition. Combat hit/defence validation stays in the caller.
    pub fn apply_damage(
        &mut self,
        runtime: &mut EscortRuntime,
        config: &EscortConfig,
        attacker: &EscortActor,
        effective_damage: i64,
        now: i64,
    ) -> CartDamageResult {
        let transition = self.stage_damage(runtime, config, attacker, effective_damage, now);
        if transition.result.changed {
            *self = transition.actor;
            *runtime = transition.runtime;
        }
        transition.result
    }

    pub fn aoi_candidate(&self) -> Option<aoi::Candidate> {
        self.alive().then_some(aoi::Candidate {
            entity: aoi::Entity::Monster(self.uid),
            pos: self.position,
        })
    }

    pub fn entity(&self, now_ms: u64) -> EntityBase {
        EntityBase {
            uuid: self.uid as u64,
            entity_template_id: self.entity_template_id as u64,
            entity_type: 2,
            state: if self.dead {
                EntityState::Dead as i32
            } else {
                EntityState::Alive as i32
            },
            notify_type: entity_base::NotifyType::All as i32,
            movement_info: Some(MovementInfo {
                pos: Some(Vec3 {
                    x: self.position[0],
                    y: self.position[1],
                    z: self.position[2],
                }),
                server_time: now_ms as i64,
                move_type: MovementType::MoveTypeNone as i32,
                ..Default::default()
            }),
            property: vec![
                AoIProperty {
                    idx: 101,
                    data: self.max_hp,
                    base_data: self.max_hp,
                },
                AoIProperty {
                    idx: 2000,
                    data: self.hp,
                    base_data: self.hp,
                },
            ],
            ..Default::default()
        }
    }

    pub fn hp_change(&self) -> AoiAttrChange {
        AoiAttrChange {
            entity_uuid: self.uid as u64,
            property: vec![AoIProperty {
                idx: 2000,
                data: self.hp,
                base_data: 0,
            }],
            ..Default::default()
        }
    }

    pub fn state_change(&self) -> EntityBase {
        EntityBase {
            uuid: self.uid as u64,
            entity_template_id: self.entity_template_id as u64,
            entity_type: 2,
            state: if self.dead {
                EntityState::Dead as i32
            } else {
                EntityState::Alive as i32
            },
            notify_type: entity_base::NotifyType::Base as i32,
            ..Default::default()
        }
    }
}

/// Main-line cart AOI candidates. Private instances and closed play expose none.
pub fn cart_aoi_candidates(
    actors: &BTreeMap<i64, EscortCartActor>,
    ledger: &EscortLedger,
    scene: i64,
    instance_id: i64,
    _now: i64,
    playing: bool,
) -> Vec<aoi::Candidate> {
    if instance_id != 0 || !playing {
        return Vec::new();
    }
    actors
        .values()
        .filter(|actor| actor.scene == scene && ledger.carts.contains_key(&actor.cart_id))
        .filter_map(EscortCartActor::aoi_candidate)
        .collect()
}

/// UIDs the parent must remove for this viewer. Besides death/submit, this covers
/// map changes and instance cleanup without mutating durable escort state.
pub fn cart_actor_cleanup_for_viewer(
    current: &BTreeSet<i64>,
    actors: &BTreeMap<i64, EscortCartActor>,
    ledger: &EscortLedger,
    viewer_scene: i64,
    viewer_instance_id: i64,
    now: i64,
    playing: bool,
) -> Vec<i64> {
    let wanted: BTreeSet<i64> = cart_aoi_candidates(
        actors,
        ledger,
        viewer_scene,
        viewer_instance_id,
        now,
        playing,
    )
    .into_iter()
    .filter_map(|candidate| match candidate.entity {
        aoi::Entity::Monster(uid) => Some(uid),
        _ => None,
    })
    .collect();
    current.difference(&wanted).copied().collect()
}

/// Cargo counterpart of [`cart_actor_cleanup_for_viewer`]. Escort content is
/// main-line only, so entering any instance removes its cargo projections.
pub fn cargo_actor_cleanup_for_viewer(
    current: &BTreeSet<i64>,
    ledger: &EscortLedger,
    viewer_scene: i64,
    viewer_instance_id: i64,
    now: i64,
    playing: bool,
) -> Vec<i64> {
    let wanted: BTreeSet<i64> = cargo_aoi_candidates(
        ledger,
        viewer_scene,
        now,
        playing && viewer_instance_id == 0,
    )
    .into_iter()
    .filter_map(|candidate| match candidate.entity {
        aoi::Entity::Npc(uid) => Some(uid),
        _ => None,
    })
    .collect();
    current.difference(&wanted).copied().collect()
}

/// Authoritative transient cart state supplied by the caller's actor/combat
/// runtime. The durable ledger intentionally has no template, position or max-HP
/// fields, so a sync cannot invent any of them.
#[derive(Debug, Clone, PartialEq)]
pub struct EscortCartActorSpec {
    pub cart_id: i64,
    pub entity_template_id: i64,
    pub position: [f32; 3],
    pub max_hp: i64,
    pub hp: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EscortCartSyncError {
    MissingSpec(i64),
    DuplicateSpec(i64),
    UidAllocationFailed(i64),
    UidConflict { cart_id: i64, uid: i64 },
    ActorMismatch(i64),
    InvalidActor(&'static str),
}

impl std::fmt::Display for EscortCartSyncError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingSpec(cart_id) => write!(formatter, "missing cart actor spec: {cart_id}"),
            Self::DuplicateSpec(cart_id) => {
                write!(formatter, "duplicate cart actor spec: {cart_id}")
            }
            Self::UidAllocationFailed(cart_id) => {
                write!(formatter, "cart UID allocation failed: {cart_id}")
            }
            Self::UidConflict { cart_id, uid } => {
                write!(
                    formatter,
                    "cart actor UID conflict: cart={cart_id}, uid={uid}"
                )
            }
            Self::ActorMismatch(cart_id) => {
                write!(
                    formatter,
                    "cart actor does not match durable cart: {cart_id}"
                )
            }
            Self::InvalidActor(reason) => write!(formatter, "invalid cart actor: {reason}"),
        }
    }
}

impl std::error::Error for EscortCartSyncError {}

#[derive(Debug, Clone, PartialEq)]
pub struct EscortCartActorUpdate {
    pub actor: EscortCartActor,
    pub position_changed: bool,
    pub hp_changed: bool,
}

/// UID-level changes from one successful reconciliation. Removed actors have
/// already disappeared from the registry; the caller sends their AOI leaves.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EscortCartSyncReport {
    pub spawned: Vec<EscortCartActor>,
    pub updated: Vec<EscortCartActorUpdate>,
    pub removed: Vec<i64>,
}

/// Caller-owned transient registry. Keeping it outside `LoopState` lets the
/// parent choose its lifecycle without adding serialized or wire state here.
/// The map is keyed by UID, matching the existing AOI helpers.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EscortCartActorSync {
    actors: BTreeMap<i64, EscortCartActor>,
}

impl EscortCartActorSync {
    pub fn actors(&self) -> &BTreeMap<i64, EscortCartActor> {
        &self.actors
    }

    pub fn actor(&self, cart_id: i64) -> Option<&EscortCartActor> {
        self.actors.values().find(|actor| actor.cart_id == cart_id)
    }

    pub fn actor_by_uid(&self, uid: i64) -> Option<&EscortCartActor> {
        self.actors.get(&uid)
    }

    /// Reconciles exactly the durable live carts while `playing` is true. Every
    /// live cart needs one caller-authored spec. Existing actors retain their
    /// UID; only newly created carts invoke `allocate_uid`.
    ///
    /// The allocator owns the process-wide wire namespace and must return an
    /// unused, positive, non-cargo UID (or `None`). The whole batch is staged:
    /// missing specs, malformed state, allocator failure and UID collisions leave
    /// the previous registry untouched. Specs for carts no longer in the ledger
    /// are ignored, which makes stale scene/combat input harmless.
    pub fn sync<F>(
        &mut self,
        ledger: &EscortLedger,
        specs: &[EscortCartActorSpec],
        playing: bool,
        mut allocate_uid: F,
    ) -> Result<EscortCartSyncReport, EscortCartSyncError>
    where
        F: FnMut(i64) -> Option<i64>,
    {
        let mut by_cart = BTreeMap::new();
        for spec in specs {
            if by_cart.insert(spec.cart_id, spec).is_some() {
                return Err(EscortCartSyncError::DuplicateSpec(spec.cart_id));
            }
        }

        let mut next = self.actors.clone();
        let mut report = EscortCartSyncReport::default();
        // Submission, lethal damage and stage close all converge on ledger
        // absence. Removing here does not mutate durable escort state.
        next.retain(|_, actor| {
            if playing && ledger.carts.contains_key(&actor.cart_id) {
                true
            } else {
                report.removed.push(actor.uid);
                false
            }
        });

        if playing {
            for cart in ledger.carts.values() {
                let spec = *by_cart
                    .get(&cart.id)
                    .ok_or(EscortCartSyncError::MissingSpec(cart.id))?;
                if let Some(actor) = next.values_mut().find(|actor| actor.cart_id == cart.id) {
                    let position_changed = actor.position != spec.position;
                    let hp_changed = actor.hp != spec.hp;
                    let changed = position_changed
                        || hp_changed
                        || actor.scene != cart.scene
                        || actor.entity_template_id != spec.entity_template_id
                        || actor.max_hp != spec.max_hp
                        || actor.dead;
                    if !changed {
                        continue;
                    }
                    let position = spec.position;
                    // Validate through a clone before touching the staged actor.
                    let mut updated = actor.clone();
                    if !updated.move_to(position) {
                        return Err(EscortCartSyncError::InvalidActor("position"));
                    }
                    if spec.entity_template_id <= 0
                        || spec.max_hp <= 0
                        || !(1..=spec.max_hp).contains(&spec.hp)
                    {
                        return Err(EscortCartSyncError::InvalidActor("update"));
                    }
                    if updated.dead {
                        return Err(EscortCartSyncError::ActorMismatch(cart.id));
                    }
                    updated.scene = cart.scene;
                    updated.entity_template_id = spec.entity_template_id;
                    updated.max_hp = spec.max_hp;
                    updated.hp = spec.hp;
                    report.updated.push(EscortCartActorUpdate {
                        actor: updated.clone(),
                        position_changed,
                        hp_changed,
                    });
                    *actor = updated;
                    continue;
                }

                if spec.entity_template_id <= 0
                    || spec.max_hp <= 0
                    || spec.hp <= 0
                    || !(1..=spec.max_hp).contains(&spec.hp)
                    || !spec.position.iter().all(|value| value.is_finite())
                {
                    return Err(EscortCartSyncError::InvalidActor("spawn"));
                }
                let uid = allocate_uid(cart.id)
                    .ok_or(EscortCartSyncError::UidAllocationFailed(cart.id))?;
                if uid <= 0
                    || is_cargo_uid(uid)
                    || self.actors.contains_key(&uid)
                    || next.keys().any(|existing| *existing == uid)
                {
                    return Err(EscortCartSyncError::UidConflict {
                        cart_id: cart.id,
                        uid,
                    });
                }
                let actor = EscortCartActor::spawn(
                    cart,
                    uid,
                    spec.entity_template_id,
                    spec.position,
                    spec.max_hp,
                    spec.hp,
                )
                .map_err(|_| EscortCartSyncError::InvalidActor("spawn"))?;
                next.insert(uid, actor.clone());
                report.spawned.push(actor);
            }
        }

        report.spawned.sort_by_key(|actor| actor.uid);
        report.updated.sort_by_key(|update| update.actor.uid);
        report.removed.sort_unstable();
        self.actors = next;
        Ok(report)
    }

    /// Applies authoritative position/HP without allocating a UID or changing the
    /// durable ledger. A dead actor is never moved or revived by this helper.
    pub fn update(
        &mut self,
        cart_id: i64,
        position: [f32; 3],
        hp: i64,
    ) -> Result<EscortCartActorUpdate, EscortCartSyncError> {
        let actor = self
            .actors
            .values_mut()
            .find(|actor| actor.cart_id == cart_id)
            .ok_or(EscortCartSyncError::MissingSpec(cart_id))?;
        let position_changed = actor.position != position;
        if !actor.alive()
            || !position.iter().all(|value| value.is_finite())
            || hp <= 0
            || hp > actor.max_hp
        {
            return Err(EscortCartSyncError::InvalidActor("update"));
        }
        actor.position = position;
        let hp_changed = actor.hp != hp;
        actor.hp = hp;
        Ok(EscortCartActorUpdate {
            actor: actor.clone(),
            position_changed,
            hp_changed,
        })
    }

    /// Projects only actors selected by the caller's AOI candidate list.
    pub fn entities(&self, candidates: &[aoi::Candidate], now_ms: u64) -> Vec<EntityBase> {
        candidates
            .iter()
            .filter_map(|candidate| match candidate.entity {
                aoi::Entity::Monster(uid) => self
                    .actors
                    .get(&uid)
                    .filter(|actor| actor.alive())
                    .map(|actor| actor.entity(now_ms)),
                _ => None,
            })
            .collect()
    }

    /// UIDs a departing viewer must leave. This is viewer-local cleanup: actors
    /// remain registered for viewers still on their scene.
    pub fn cleanup_viewer(
        &self,
        current: &BTreeSet<i64>,
        ledger: &EscortLedger,
        viewer_scene: i64,
        viewer_instance_id: i64,
        now: i64,
        playing: bool,
    ) -> Vec<i64> {
        cart_actor_cleanup_for_viewer(
            current,
            &self.actors,
            ledger,
            viewer_scene,
            viewer_instance_id,
            now,
            playing,
        )
    }
}

/// Typed result of the minimal escort request dispatcher. Encoding and transport
/// stay in `LoopState`; this shape keeps message behavior directly testable.
#[derive(Debug, Clone, PartialEq)]
pub enum EscortMessageResult {
    Stage(TerritoryWarsEscortStageRes),
    Score(TerritoryWarsEscortGuildPlayerScoreRes),
    PlayTime(PlayTimeResult),
    Cart(CartStartResult),
    Submit(SubmitResult),
    Claim(ClaimResult),
    Cargo(CargoPickupResult),
}

/// Dispatches the implemented request subset. `None` means another subsystem owns
/// the message. Cargo-range 32700 requests are recognized before normal NPC handling.
#[allow(clippy::too_many_arguments)]
pub fn dispatch_escort_message<M: EscortMap + ?Sized>(
    runtime: &mut EscortRuntime,
    config: &EscortConfig,
    actor: &EscortActor,
    map: &M,
    now: i64,
    round: i32,
    msg_id: u32,
    body: &[u8],
    claim_reward: &mut dyn FnMut(&RewardObligation, &EscortRoleState) -> bool,
    cargo_reward: &mut dyn FnMut(CargoPickupGrant, &EscortLedger) -> bool,
) -> Result<Option<EscortMessageResult>, prost::DecodeError> {
    if msg_id == crate::npc::INTERACTION {
        let req = NpcInteractionReq::decode(body)?;
        if !is_cargo_uid(req.npc_uid) {
            return Ok(None);
        }
        return Ok(Some(EscortMessageResult::Cargo(runtime.collect_cargo(
            config,
            actor,
            &req,
            now,
            cargo_reward,
        ))));
    }
    let result = match msg_id {
        MSG_ESCORT_STAGE => {
            EscortMessageResult::Stage(stage_response(config, now, actor.play_book))
        }
        MSG_ESCORT_SCORE => EscortMessageResult::Score(runtime.score_proto(actor.role_id, round)),
        MSG_ESCORT_PLAY_TIME => EscortMessageResult::PlayTime(runtime.set_play_time(
            config,
            actor,
            &TerritoryWarsEscortPlayTimeReq::decode(body)?,
            now,
        )),
        MSG_ESCORT_CART => EscortMessageResult::Cart(runtime.start_cart(
            config,
            actor,
            map,
            &TerritoryWarsEscortCartReq::decode(body)?,
            now,
        )),
        MSG_ESCORT_SUBMIT => EscortMessageResult::Submit(runtime.submit_cart(
            config,
            actor,
            map,
            &TerritoryWarsEscortSubmitReq::decode(body)?,
            now,
        )),
        MSG_ESCORT_CLAIM => EscortMessageResult::Claim(runtime.claim_award_with_commit(
            actor.role_id,
            round,
            &TerritoryWarsEscortGuildPlayerGetScoreAwardReq::decode(body)?,
            claim_reward,
        )),
        _ => return Ok(None),
    };
    Ok(Some(result))
}

// ---------------------------------------------------------------------------
// Pure runtime
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct EscortRuntime {
    ledger: EscortLedger,
    roles: BTreeMap<i64, EscortRoleState>,
    /// Transient hydration guard for the default `LoopState` field. It is not
    /// serialized and never changes gameplay state.
    loaded: bool,
}

impl PartialEq for EscortRuntime {
    fn eq(&self, other: &Self) -> bool {
        self.ledger == other.ledger && self.roles == other.roles
    }
}

impl EscortRuntime {
    pub fn new(season_start: i64, play_book: i32, cycle: i64) -> Self {
        Self {
            ledger: EscortLedger {
                season_start,
                play_book,
                cycle,
                ..Default::default()
            },
            roles: BTreeMap::new(),
            loaded: true,
        }
    }

    pub fn from_ledger(ledger: EscortLedger) -> Result<Self, EscortPersistError> {
        ledger.validate()?;
        Ok(Self {
            ledger,
            roles: BTreeMap::new(),
            loaded: true,
        })
    }

    pub fn ledger(&self) -> &EscortLedger {
        &self.ledger
    }

    pub fn into_ledger(self) -> EscortLedger {
        self.ledger
    }

    pub fn snapshot(&self) -> EscortSnapshot {
        EscortSnapshot {
            ledger: self.ledger.clone(),
            roles: self.roles.clone(),
        }
    }

    pub fn from_snapshot(snapshot: EscortSnapshot) -> Result<Self, EscortPersistError> {
        snapshot.ledger.validate()?;
        let mut runtime = Self {
            ledger: snapshot.ledger,
            roles: BTreeMap::new(),
            loaded: true,
        };
        for (role_id, state) in snapshot.roles {
            runtime.insert_role_state(role_id, state)?;
        }
        Ok(runtime)
    }

    pub fn to_json(&self) -> Result<Vec<u8>, EscortPersistError> {
        self.ledger.validate()?;
        for (role_id, state) in &self.roles {
            if *role_id <= 0 {
                return Err(EscortPersistError::Invalid("snapshot role key"));
            }
            state.validate()?;
        }
        serde_json::to_vec(&self.snapshot()).map_err(|_| EscortPersistError::Json)
    }

    pub fn from_json(bytes: &[u8]) -> Result<Self, EscortPersistError> {
        let snapshot: EscortSnapshot =
            serde_json::from_slice(bytes).map_err(|_| EscortPersistError::Json)?;
        Self::from_snapshot(snapshot)
    }

    /// `true` only for the transient `Default` value used before startup hydration.
    pub fn needs_hydration(&self) -> bool {
        !self.loaded
    }

    /// Marks a default runtime hydrated after the loader returned no row or after
    /// a validated runtime was installed.
    pub fn mark_hydrated(&mut self) {
        self.loaded = true;
    }

    /// Deterministic role-state projection for the SQLite snapshot writer.
    pub fn roles(&self) -> &BTreeMap<i64, EscortRoleState> {
        &self.roles
    }

    pub fn insert_role_state(
        &mut self,
        role_id: i64,
        mut state: EscortRoleState,
    ) -> Result<(), EscortPersistError> {
        if role_id <= 0 {
            return Err(EscortPersistError::Invalid("role id"));
        }
        state.validate()?;
        state.align_epoch(
            self.ledger.season_start,
            self.ledger.play_book,
            self.ledger.cycle,
        );
        self.roles.insert(role_id, state);
        Ok(())
    }

    pub fn role_state(&self, role_id: i64) -> Option<&EscortRoleState> {
        self.roles.get(&role_id)
    }

    pub fn guild_goods(&self, guild_id: i64) -> i64 {
        self.ledger.goods.get(&guild_id).copied().unwrap_or(0)
    }

    pub fn guild_score(&self, guild_id: i64, round: i32) -> i64 {
        self.ledger
            .scores_by_round
            .get(&guild_id)
            .and_then(|rounds| rounds.get(&round))
            .copied()
            .unwrap_or(0)
    }

    pub fn play(&self, guild_id: i64) -> Option<&EscortPlayState> {
        self.ledger.play.get(&guild_id)
    }

    pub fn cart(&self, cart_id: i64) -> Option<&EscortCartState> {
        self.ledger.carts.get(&cart_id)
    }

    pub fn role_score(&self, role_id: i64, round: i32) -> i64 {
        self.roles
            .get(&role_id)
            .map_or(0, |state| state.score(round))
    }

    pub fn award_states(&self, role_id: i64, round: i32) -> Vec<i32> {
        let score = self.role_score(role_id, round);
        let claimed = self
            .roles
            .get(&role_id)
            .and_then(|state| state.claimed_by_round.get(&round));
        match claimed {
            Some(claimed) => award_states_for(score, claimed),
            None => award_states_for(score, &BTreeSet::new()),
        }
    }

    pub fn score_proto(&self, role_id: i64, round: i32) -> TerritoryWarsEscortGuildPlayerScoreRes {
        TerritoryWarsEscortGuildPlayerScoreRes {
            score: self.role_score(role_id, round),
            award_states: self.award_states(role_id, round),
        }
    }

    /// Trusted producer for guild escort goods (upstream `CreditGuildGoodsAsync`).
    pub fn credit_guild_goods(&mut self, guild_id: i64, amount: i64) -> bool {
        if guild_id <= 0 || amount <= 0 {
            return false;
        }
        let current = self.guild_goods(guild_id);
        let Some(next) = current.checked_add(amount) else {
            return false;
        };
        self.ledger.goods.insert(guild_id, next);
        true
    }

    fn epoch(&self) -> (i64, i32, i64) {
        (
            self.ledger.season_start,
            self.ledger.play_book,
            self.ledger.cycle,
        )
    }

    fn role_mut_or_insert(
        roles: &mut BTreeMap<i64, EscortRoleState>,
        role_id: i64,
        epoch: (i64, i32, i64),
    ) -> &mut EscortRoleState {
        let state = roles.entry(role_id).or_default();
        state.align_epoch(epoch.0, epoch.1, epoch.2);
        state
    }

    /// Stage 83082 cart start. All checks follow upstream `CartAsync` order and the
    /// state changes only when every check passes.
    #[allow(clippy::too_many_arguments)]
    pub fn start_cart<M: EscortMap + ?Sized>(
        &mut self,
        config: &EscortConfig,
        actor: &EscortActor,
        map: &M,
        request: &TerritoryWarsEscortCartReq,
        now: i64,
    ) -> CartStartResult {
        if actor.guild_id <= 0 {
            return CartStartResult::error(request.cart_type, ERROR_NOT_IN_GUILD);
        }
        let current = config.stage_at(now, actor.play_book);
        let playing = current.is_some_and(EscortStage::is_playing);
        if !playing || actor.dead || !actor.main_line {
            return CartStartResult::error(request.cart_type, ERROR_FEATURE_UNAVAILABLE);
        }
        let Some(stage) = current else {
            return CartStartResult::error(request.cart_type, ERROR_FEATURE_UNAVAILABLE);
        };
        let point_id = i64::from(request.point_id);
        let route_scene = start_scene_for(point_id);
        let route_ok = (request.cart_type == ESCORT_CART_NORMAL
            || request.cart_type == ESCORT_CART_ADVANCED)
            && route_scene.is_some()
            && route_scene == Some(actor.scene)
            && !actor.scene_loading
            && near_point(map, actor.position, actor.scene, point_id, START_RADIUS);
        if !route_ok {
            return CartStartResult::error(request.cart_type, ERROR_PARAMETER);
        }
        if request.cart_type == ESCORT_CART_ADVANCED && !actor.can_use_advanced_cart {
            return CartStartResult::error(request.cart_type, ERROR_GUILD_PERMISSION);
        }
        if actor.dead || actor.scene_loading || !actor.main_line {
            return CartStartResult::error(request.cart_type, ERROR_FEATURE_UNAVAILABLE);
        }
        let stock = self.guild_goods(actor.guild_id);
        if stock <= 0 {
            return CartStartResult::error(request.cart_type, ERROR_ITEMS_SHORT);
        }
        if self
            .ledger
            .carts
            .values()
            .any(|cart| cart.owner == actor.role_id)
        {
            return CartStartResult::error(request.cart_type, ERROR_COOLDOWN);
        }
        let round = stage.round;
        let play_stage_start = config
            .round_stage(round, 2)
            .map(|stage| stage.start_time)
            .unwrap_or(0);
        let play_start = self
            .ledger
            .play
            .get(&actor.guild_id)
            .filter(|play| play.round == round)
            .map(|play| play.start)
            .unwrap_or(play_stage_start);
        if now < play_start || now >= play_start.saturating_add(PLAY_DURATION_SECS) {
            return CartStartResult::error(request.cart_type, ERROR_FEATURE_UNAVAILABLE);
        }
        let Some(cart_config) = config.cart_config(request.cart_type) else {
            return CartStartResult::error(request.cart_type, ERROR_UNKNOWN);
        };
        if cart_config.max_transport_num <= 0 {
            return CartStartResult::error(request.cart_type, ERROR_UNKNOWN);
        }
        let count = cart_config.max_transport_num.min(stock);
        if count <= 0 {
            return CartStartResult::error(request.cart_type, ERROR_ITEMS_SHORT);
        }

        let mut next = self.ledger.clone();
        let cart_id = next.next_cart_id;
        let Some(next_cart_id) = next.next_cart_id.checked_add(1) else {
            return CartStartResult::error(request.cart_type, ERROR_UNKNOWN);
        };
        next.next_cart_id = next_cart_id;
        let cart = EscortCartState {
            id: cart_id,
            guild: actor.guild_id,
            owner: actor.role_id,
            round,
            cart_type: request.cart_type,
            point: request.point_id,
            count,
            origin_count: count,
            damage_tier: 0,
            current_hp: 0,
            started: now,
            scene: actor.scene,
        };
        // Upstream `GetPlay` runs before the goods debit, so a fresh play state
        // starts with the pre-debit stock and then subtracts this reservation.
        let guild_started = {
            let play = ensure_play_state(&mut next, actor.guild_id, round, play_stage_start);
            play.started_carts = play.started_carts.saturating_add(1);
            play.to_transport = play.to_transport.saturating_sub(count).max(0);
            play.point = request.point_id;
            play.started_carts == 1
        };
        next.goods.insert(actor.guild_id, stock - count);
        next.carts.insert(cart_id, cart.clone());
        let remaining_goods = next.goods.get(&actor.guild_id).copied().unwrap_or(0);
        self.ledger = next;
        CartStartResult {
            result: 0,
            cart_type: request.cart_type,
            cart_id,
            transport_num: count,
            cart: Some(cart),
            guild_started,
            remaining_goods,
        }
    }

    /// Upstream `PlayTimeAsync` (83079): schedule the guild's 1800-second play window
    /// inside the round's playing stage while the current stage is trading.
    pub fn set_play_time(
        &mut self,
        config: &EscortConfig,
        actor: &EscortActor,
        request: &TerritoryWarsEscortPlayTimeReq,
        now: i64,
    ) -> PlayTimeResult {
        let failed = |result: i32| PlayTimeResult {
            start_day_seconds: request.start_day_seconds,
            result,
            start_time: 0,
        };
        if actor.guild_id <= 0 {
            return failed(ERROR_NOT_IN_GUILD);
        }
        if !actor.can_set_play_time {
            return failed(ERROR_GUILD_PERMISSION);
        }
        let Some(current) = config.stage_at(now, actor.play_book) else {
            return failed(ERROR_PARAMETER);
        };
        let play_stage = config.round_stage(current.round, 2).cloned();
        if !current.is_trading()
            || play_stage.is_none()
            || !(0..86_400).contains(&request.start_day_seconds)
        {
            return failed(ERROR_PARAMETER);
        }
        let play_stage = play_stage.expect("checked above");
        let day = play_stage.start_time - play_stage.start_time % 86_400;
        let selected = day.saturating_add(i64::from(request.start_day_seconds));
        let mut next = self.ledger.clone();
        let play = ensure_play_state(
            &mut next,
            actor.guild_id,
            current.round,
            play_stage.start_time,
        );
        if selected < play_stage.start_time
            || selected.saturating_add(PLAY_DURATION_SECS) > play_stage.end_time
            || play.started_carts > 0
        {
            return failed(ERROR_PARAMETER);
        }
        play.start = selected;
        self.ledger = next;
        PlayTimeResult {
            start_day_seconds: request.start_day_seconds,
            result: 0,
            start_time: selected,
        }
    }

    /// Stage 83092 arrival/submit. A refusal mirrors upstream's no-success-packet
    /// behavior and never mutates state.
    pub fn submit_cart<M: EscortMap + ?Sized>(
        &mut self,
        config: &EscortConfig,
        actor: &EscortActor,
        map: &M,
        request: &TerritoryWarsEscortSubmitReq,
        now: i64,
    ) -> SubmitResult {
        let current = config.stage_at(now, actor.play_book).cloned();
        let Some(stage) = current else {
            return SubmitResult::refused(SubmitRefusal::StageNotPlaying);
        };
        if !stage.is_playing() {
            return SubmitResult::refused(SubmitRefusal::StageNotPlaying);
        }
        if actor.dead {
            return SubmitResult::refused(SubmitRefusal::Dead);
        }
        if actor.scene != TERMINAL_MAP {
            return SubmitResult::refused(SubmitRefusal::WrongScene);
        }
        if !actor.main_line {
            return SubmitResult::refused(SubmitRefusal::WrongLine);
        }
        if actor.scene_loading {
            return SubmitResult::refused(SubmitRefusal::SceneLoading);
        }
        let point_id = i64::from(request.point_id);
        if !TERMINAL_POINTS.contains(&point_id) {
            return SubmitResult::refused(SubmitRefusal::InvalidTerminalPoint);
        }
        if !near_point(map, actor.position, actor.scene, point_id, TERMINAL_RADIUS) {
            return SubmitResult::refused(SubmitRefusal::PointTooFar);
        }
        let Some(cart) = self.ledger.carts.get(&request.cart_id).cloned() else {
            return SubmitResult::refused(SubmitRefusal::CartMissing);
        };
        if cart.owner != actor.role_id {
            return SubmitResult::refused(SubmitRefusal::NotOwner);
        }
        if cart.round != stage.round {
            return SubmitResult::refused(SubmitRefusal::WrongRound);
        }
        if actor.guild_id <= 0 || actor.guild_id != cart.guild {
            return SubmitResult::refused(SubmitRefusal::GuildMismatch);
        }
        if now <= cart.started {
            return SubmitResult::refused(SubmitRefusal::NotAfterStart);
        }

        let mut next = self.ledger.clone();
        let mut next_roles = self.roles.clone();
        next.carts.remove(&cart.id);
        let play_stage_start = config
            .round_stage(stage.round, 2)
            .map(|play_stage| play_stage.start_time)
            .unwrap_or(0);
        let guild_score_add = cart.count;
        let guild_transport;
        {
            let play = ensure_play_state(&mut next, cart.guild, stage.round, play_stage_start);
            let Some(transported) = play.transported.checked_add(cart.count) else {
                return SubmitResult::refused(SubmitRefusal::NotAfterStart);
            };
            play.transported = transported;
            play.finished_carts = play.finished_carts.saturating_add(1);
            guild_transport = transported;
        }
        if add_guild_score(
            &mut next,
            cart.guild,
            stage.round,
            play_stage_start,
            guild_score_add,
        )
        .is_err()
        {
            return SubmitResult::refused(SubmitRefusal::NotAfterStart);
        }
        let role_gain = trunc_rate(cart.count, TRANSPORT_SCORE_RATE);
        let epoch = self.epoch();
        let role_state = Self::role_mut_or_insert(&mut next_roles, actor.role_id, epoch);
        let Some(role_score) = role_state
            .score_by_round
            .get(&stage.round)
            .copied()
            .unwrap_or(0)
            .checked_add(role_gain)
        else {
            return SubmitResult::refused(SubmitRefusal::NotAfterStart);
        };
        role_state.score_by_round.insert(stage.round, role_score);
        let success = SubmitSuccess {
            cart_type: cart.cart_type,
            cart_id: cart.id,
            guild_id: cart.guild,
            team_id: actor.team_id,
            origin_transport_num: if cart.origin_count == 0 {
                cart.count
            } else {
                cart.origin_count
            },
            final_transport_num: cart.count,
            player_id: actor.role_id,
        };
        self.ledger = next;
        self.roles = next_roles;
        SubmitResult {
            accepted: true,
            refusal: None,
            success: Some(success),
            guild_transport,
            role_score,
        }
    }

    /// Upstream `CartDamagedAsync`: damage tiers, incremental cargo drops, partial/lethal
    /// robbery score and cart removal. State is committed only if the entire transition
    /// succeeds; missing/malformed config returns an error without mutation.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_cart_damage(
        &mut self,
        config: &EscortConfig,
        actor: &EscortActor,
        cart_id: i64,
        cart_position: [f32; 3],
        max_hp: i64,
        hp_after: i64,
        effective_damage: i64,
        now: i64,
    ) -> CartDamageResult {
        if effective_damage <= 0
            || max_hp <= 0
            || actor.guild_id <= 0
            || actor.role_id <= 0
            || !cart_position.iter().all(|value| value.is_finite())
        {
            return CartDamageResult::ignored();
        }
        let Some(stage) = config.stage_at(now, actor.play_book) else {
            return CartDamageResult::ignored();
        };
        if !stage.is_playing() || !actor.main_line {
            return CartDamageResult::ignored();
        }
        let Some(original_cart) = self.ledger.carts.get(&cart_id).cloned() else {
            return CartDamageResult::ignored();
        };
        if original_cart.guild == actor.guild_id || original_cart.scene != actor.scene {
            return CartDamageResult::ignored();
        }
        let Some(cart_config) = config.cart_config(original_cart.cart_type) else {
            return CartDamageResult::closed();
        };
        let Some((levels, drops)) = cart_config.damage_rule() else {
            return CartDamageResult::closed();
        };
        let mut next = self.ledger.clone();
        let mut next_roles = self.roles.clone();
        let Some(cart) = next.carts.get_mut(&cart_id) else {
            return CartDamageResult::ignored();
        };
        let hp = hp_after.clamp(0, max_hp);
        let origin_count = if cart.origin_count == 0 {
            cart.count
        } else {
            cart.origin_count
        };
        let mut score_gained = 0i64;
        let mut cargo_ids = Vec::new();
        let mut changed_tier = false;
        let start_index = cart.damage_tier.max(0) as usize;
        for index in start_index..levels.len() {
            let percent = i128::from(levels[index]);
            if i128::from(hp) * 100 > i128::from(max_hp) * percent {
                break;
            }
            let Some(total_drops) = drops.get(index).copied() else {
                return CartDamageResult::closed();
            };
            let prior_drops = if index == 0 { 0 } else { drops[index - 1] };
            if total_drops < prior_drops {
                return CartDamageResult::closed();
            }
            for drop_index in prior_drops..total_drops {
                let cargo_id = next.next_cargo_id;
                if cargo_id >= CARGO_UID_BASE {
                    return CartDamageResult::closed();
                }
                let Some(next_cargo_id) = next.next_cargo_id.checked_add(1) else {
                    return CartDamageResult::closed();
                };
                next.next_cargo_id = next_cargo_id;
                let x = cart_position[0] + (drop_index % 3 - 1) as f32 * 1.5;
                let y = cart_position[1];
                let z = cart_position[2] + (drop_index / 3) as f32 * 1.5;
                next.cargo.insert(
                    cargo_id,
                    EscortCargoState {
                        id: cargo_id,
                        scene: cart.scene,
                        looter_guild: actor.guild_id,
                        x,
                        y,
                        z,
                        free_after: now.saturating_add(CARGO_FREE_DELAY_SECS),
                        expires: now.saturating_add(CARGO_LIFETIME_SECS),
                        picked: false,
                    },
                );
                cargo_ids.push(cargo_id);
            }
            let loss_cap = (origin_count as f64 * DAMAGE_GOODS_LOSS_RATE).ceil() as i64;
            let lost = loss_cap.max(0).min(cart.count);
            cart.count -= lost;
            score_gained = score_gained.saturating_add(trunc_rate(lost, PARTIAL_ROB_RATE));
            cart.damage_tier = (index + 1) as i32;
            changed_tier = true;
        }
        cart.current_hp = hp;
        let remaining = cart.count;
        let destroyed = hp == 0;
        if destroyed {
            score_gained = score_gained.saturating_add(trunc_rate(cart.count, LETHAL_ROB_RATE));
            next.carts.remove(&cart_id);
        }
        let cart_snapshot = next.carts.get(&cart_id).cloned();
        if score_gained > 0 {
            let play_stage_start = config
                .round_stage(stage.round, 2)
                .map(|play| play.start_time)
                .unwrap_or(0);
            if add_guild_score(
                &mut next,
                actor.guild_id,
                stage.round,
                play_stage_start,
                score_gained,
            )
            .is_err()
            {
                return CartDamageResult::closed();
            }
            let epoch = self.epoch();
            let role = Self::role_mut_or_insert(&mut next_roles, actor.role_id, epoch);
            let current = role.score_by_round.get(&stage.round).copied().unwrap_or(0);
            let Some(updated) = current.checked_add(score_gained) else {
                return CartDamageResult::closed();
            };
            role.score_by_round.insert(stage.round, updated);
        }
        self.ledger = next;
        self.roles = next_roles;
        CartDamageResult {
            changed: true,
            result: 0,
            tier_changed: changed_tier,
            destroyed,
            remaining,
            remaining_hp: hp,
            score_gained,
            cargo_ids,
            cart: cart_snapshot,
        }
    }

    /// Stage 83091 reward claim. `pay` is the external award/character-exchange and
    /// persistence callback; when it returns `false` neither the claim marker nor any
    /// other runtime state changes.
    pub fn claim_award(
        &mut self,
        role_id: i64,
        round: i32,
        request: &TerritoryWarsEscortGuildPlayerGetScoreAwardReq,
        pay: &mut dyn FnMut(&RewardObligation) -> bool,
    ) -> ClaimResult {
        self.claim_award_with_commit(role_id, round, request, &mut |obligation, _| {
            pay(obligation)
        })
    }

    /// Commit-aware claim boundary. `pay` receives the already-staged role state
    /// and must persist the reward plus those exact bytes in one external
    /// transaction. A `false` return leaves the runtime untouched.
    pub fn claim_award_with_commit(
        &mut self,
        role_id: i64,
        round: i32,
        request: &TerritoryWarsEscortGuildPlayerGetScoreAwardReq,
        pay: &mut dyn FnMut(&RewardObligation, &EscortRoleState) -> bool,
    ) -> ClaimResult {
        let current_score = self.role_score(role_id, round);
        let current_states = self.award_states(role_id, round);
        let refused = |result: i32, obligation: Option<RewardObligation>| ClaimResult {
            accepted: false,
            result,
            obligation,
            score: current_score,
            award_states: current_states.clone(),
        };
        let index = request.award_index;
        if !(0..5).contains(&index) {
            return refused(ERROR_PARAMETER, None);
        }
        let Some(role) = self.roles.get(&role_id) else {
            return refused(ERROR_PARAMETER, None);
        };
        let threshold = SCORE_THRESHOLDS[index as usize];
        if role.score(round) < threshold || role.claimed(round, index) {
            return refused(ERROR_PARAMETER, None);
        }
        let obligation = RewardObligation {
            role_id,
            round,
            award_index: index,
            award_group: REWARD_AWARD_GROUP,
            score: role.score(round),
            threshold,
        };
        let mut next_role = role.clone();
        next_role
            .claimed_by_round
            .entry(round)
            .or_default()
            .insert(index);
        if !pay(&obligation, &next_role) {
            return refused(ERROR_UNKNOWN, Some(obligation));
        }
        let score = next_role.score(round);
        let states = award_states_for(
            score,
            next_role
                .claimed_by_round
                .get(&round)
                .unwrap_or(&BTreeSet::new()),
        );
        self.roles.insert(role_id, next_role);
        ClaimResult {
            accepted: true,
            result: 0,
            obligation: Some(obligation),
            score,
            award_states: states,
        }
    }

    /// Upstream `CollectCargoLockedAsync`: reserved cargo UID + configured
    /// interaction, live play/session, killer-guild exclusivity, 5 m reach, then
    /// one pack. The external grant callback must commit the item and the staged
    /// ledger atomically; returning `false` leaves this runtime untouched.
    pub fn collect_cargo(
        &mut self,
        config: &EscortConfig,
        actor: &EscortActor,
        request: &NpcInteractionReq,
        now: i64,
        grant: &mut dyn FnMut(CargoPickupGrant, &EscortLedger) -> bool,
    ) -> CargoPickupResult {
        if request.interaction_id != CARGO_INTERACTION_ID {
            return CargoPickupResult::refused(
                CargoPickupRefusal::InvalidInteraction,
                ERROR_NPC_PARAMETER,
            );
        }
        let Some(cargo_id) = cargo_id_from_uid(request.npc_uid) else {
            return CargoPickupResult::refused(CargoPickupRefusal::CargoMissing, ERROR_NPC_MISSING);
        };
        let Some(cargo) = self.ledger.cargo.get(&cargo_id).cloned() else {
            return CargoPickupResult::refused(CargoPickupRefusal::CargoMissing, ERROR_NPC_MISSING);
        };
        if cargo.picked || cargo.expires <= now {
            return CargoPickupResult::refused(CargoPickupRefusal::CargoMissing, ERROR_NPC_MISSING);
        }
        let playing = config
            .stage_at(now, actor.play_book)
            .is_some_and(EscortStage::is_playing);
        if !playing
            || actor.dead
            || actor.scene_loading
            || !actor.main_line
            || cargo.scene != actor.scene
        {
            return CargoPickupResult::refused(
                CargoPickupRefusal::FeatureUnavailable,
                ERROR_FEATURE_UNAVAILABLE,
            );
        }
        if now < cargo.free_after && actor.guild_id != cargo.looter_guild {
            return CargoPickupResult::refused(
                CargoPickupRefusal::GuildPermission,
                ERROR_GUILD_PERMISSION,
            );
        }
        if !near_position(
            actor.position,
            [cargo.x, cargo.y, cargo.z],
            CARGO_PICKUP_RADIUS,
        ) {
            return CargoPickupResult::refused(CargoPickupRefusal::PointTooFar, ERROR_NPC_TOO_FAR);
        }
        let grant_spec = CargoPickupGrant {
            role_id: actor.role_id,
            cargo_id,
            item_entry: CARGO_PACK_ITEM,
            count: 1,
        };
        let mut next = self.ledger.clone();
        if let Some(staged) = next.cargo.get_mut(&cargo_id) {
            staged.picked = true;
        }
        if !grant(grant_spec, &next) {
            return CargoPickupResult::refused(CargoPickupRefusal::RewardFailed, ERROR_UNKNOWN);
        }
        self.ledger = next;
        CargoPickupResult {
            accepted: true,
            result: 0,
            refusal: None,
            grant: Some(grant_spec),
        }
    }

    /// Upstream `ReconcileAsync` subset: finite trading stock grant, closed-play cart
    /// refunds and cargo expiry. Missing/invalid stage config fails closed (no change).
    pub fn reconcile(
        &mut self,
        config: &EscortConfig,
        now: i64,
        play_book: i64,
        guilds: &[EscortGuildQualification],
    ) -> ReconcileOutcome {
        let Some(clock) = config.clock.as_ref() else {
            return ReconcileOutcome::default();
        };
        let current = clock.at(now, play_book);
        let stage_type = current.map_or(0, |stage| stage.stage_type);
        let trading = stage_type == 1;
        let playing = stage_type == 2;
        let mut outcome = ReconcileOutcome {
            trading,
            playing,
            stage_type,
            ..Default::default()
        };
        let mut next = self.ledger.clone();
        if trading {
            let Some(stage) = current else {
                return ReconcileOutcome::default();
            };
            let required = config.guild_min_members;
            let normal_load = config
                .cart_config(ESCORT_CART_NORMAL)
                .map(|row| row.max_transport_num)
                .filter(|load| *load > 0);
            if let (Some(required), Some(load)) = (required, normal_load) {
                let play_stage_start = config
                    .round_stage(stage.round, 2)
                    .map(|play_stage| play_stage.start_time)
                    .unwrap_or(0);
                for guild in guilds {
                    if guild.guild_id <= 0
                        || guild.member_count < required
                        || i128::from(guild.create_time_ms) > i128::from(stage.start_time) * 1000
                    {
                        continue;
                    }
                    let rounds = next.stock_rounds.entry(guild.guild_id).or_default();
                    if !rounds.insert(stage.round) {
                        continue;
                    }
                    let current_goods = next.goods.get(&guild.guild_id).copied().unwrap_or(0);
                    let Some(updated_goods) = current_goods.checked_add(load) else {
                        return ReconcileOutcome::default();
                    };
                    next.goods.insert(guild.guild_id, updated_goods);
                    let play =
                        ensure_play_state(&mut next, guild.guild_id, stage.round, play_stage_start);
                    play.to_transport = updated_goods;
                    outcome.granted_stock.push((guild.guild_id, load));
                    outcome.changed = true;
                }
            }
        }
        if !playing {
            let carts = std::mem::take(&mut next.carts);
            for (_, cart) in carts {
                let current_goods = next.goods.get(&cart.guild).copied().unwrap_or(0);
                let Some(updated_goods) = current_goods.checked_add(cart.count) else {
                    return ReconcileOutcome::default();
                };
                next.goods.insert(cart.guild, updated_goods);
                outcome.refunded_carts.push(cart);
                outcome.changed = true;
            }
        }
        for cargo in next.cargo.values_mut() {
            if !cargo.picked && (!playing || cargo.expires <= now) {
                cargo.picked = true;
                outcome.expired_cargo.push(cargo.id);
                outcome.changed = true;
            }
        }
        if outcome.changed {
            self.ledger = next;
        }
        outcome
    }
}

fn ensure_play_state(
    ledger: &mut EscortLedger,
    guild_id: i64,
    round: i32,
    play_stage_start: i64,
) -> &mut EscortPlayState {
    let needs_new = ledger
        .play
        .get(&guild_id)
        .is_none_or(|play| play.round != round);
    if needs_new {
        let goods = ledger.goods.get(&guild_id).copied().unwrap_or(0);
        ledger.play.insert(
            guild_id,
            EscortPlayState {
                round,
                start: play_stage_start,
                to_transport: goods,
                ..Default::default()
            },
        );
    }
    ledger
        .play
        .get_mut(&guild_id)
        .expect("play state inserted above")
}

fn add_guild_score(
    ledger: &mut EscortLedger,
    guild_id: i64,
    round: i32,
    play_stage_start: i64,
    amount: i64,
) -> Result<(), ()> {
    let score = {
        let play = ensure_play_state(ledger, guild_id, round, play_stage_start);
        play.score = play.score.checked_add(amount).ok_or(())?;
        play.score
    };
    ledger
        .scores_by_round
        .entry(guild_id)
        .or_default()
        .insert(round, score);
    Ok(())
}

/// C# `(long)(value * rate)` truncates toward zero.
fn trunc_rate(value: i64, rate: f64) -> i64 {
    (value as f64 * rate) as i64
}

// ---------------------------------------------------------------------------
// LoopState adapter
// ---------------------------------------------------------------------------

type EscortFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

impl LoopState {
    /// Installs a startup snapshot exactly once. The loader should use
    /// `EscortStore::load_snapshot`, decode with `EscortRuntime::{from_ledger,
    /// from_json}`, and insert every role with `insert_role_state`.
    pub(crate) async fn territory_escort_hydrate<F>(
        &self,
        runtime: &mut EscortRuntime,
        load: F,
    ) -> Result<(), String>
    where
        F: FnOnce() -> EscortFuture<Result<Option<EscortRuntime>, String>>,
    {
        if !runtime.needs_hydration() {
            return Ok(());
        }
        if let Some(loaded) = load().await? {
            *runtime = loaded;
        } else {
            let season_start = i64::try_from(self.config.server_open_time_secs).unwrap_or(i64::MAX);
            *runtime = EscortRuntime::new(season_start, ESCORT_PLAY_BOOK as i32, 0);
        }
        Ok(())
    }

    fn territory_escort_config(&self, runtime: &EscortRuntime) -> EscortConfig {
        let season_start = i64::try_from(self.config.server_open_time_secs).unwrap_or(i64::MAX);
        let mut config =
            EscortConfig::from_data_with_season_start(self.world_data.data(), season_start);
        // This adapter intentionally has no OpenContent option. A persisted
        // repeat cycle cannot be shifted safely without it, so fail closed rather
        // than applying cycle-N state to cycle-0 absolute windows.
        if runtime.ledger().cycle != 0
            || runtime.ledger().season_start != season_start
            || runtime.ledger().play_book != ESCORT_PLAY_BOOK as i32
        {
            config.clock = None;
        }
        config
    }

    fn territory_escort_round(config: &EscortConfig, actor: &EscortActor, now: i64) -> i32 {
        config
            .stage_at(now, actor.play_book)
            .map_or(0, |stage| stage.round)
    }

    async fn territory_escort_actor(&self, session: &Session) -> Result<EscortActor, String> {
        let role = session
            .role
            .as_ref()
            .ok_or_else(|| "escort request has no role".to_string())?;
        let membership = self
            .guild_store
            .for_role(role.row.id)
            .await
            .map_err(|error| format!("escort guild lookup failed: {error}"))?;
        let mut actor = EscortActor {
            role_id: role.row.id,
            scene: role.scene,
            position: role.pos,
            dead: role.dead,
            scene_loading: role.scene_loading,
            main_line: role.instance_id == 0,
            season_start_secs: i64::try_from(self.config.server_open_time_secs).unwrap_or(i64::MAX),
            team_id: session.unit_team_id,
            ..Default::default()
        };
        if let Some((guild, member)) = membership {
            actor.guild_id = guild.id;
            let rights = if member.official == 1 {
                Vec::new()
            } else {
                self.guild_store
                    .rights(guild.id)
                    .await
                    .map_err(|error| format!("escort guild rights failed: {error}"))?
            };
            let has_right = |right: i64| {
                member.official == 1
                    || rights
                        .iter()
                        .any(|(official, ids)| *official == member.official && ids.contains(&right))
            };
            actor.can_set_play_time = has_right(i64::from(GUILD_RIGHT_ESCORT_SCHEDULE));
            actor.can_use_advanced_cart = has_right(i64::from(GUILD_RIGHT_ESCORT_ADVANCED_CART));
        }
        Ok(actor)
    }

    /// Minimal message path. `claim_reward` and `cargo_reward` are commit-aware:
    /// they receive the staged role/ledger and must return `true` only after the
    /// reward plus those bytes commit atomically. Other mutations use `persist`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn territory_escort_message<F, Fut>(
        &mut self,
        session_id: u64,
        runtime: &mut EscortRuntime,
        msg_id: u32,
        body: &[u8],
        mut claim_reward: impl FnMut(&RewardObligation, &EscortRoleState) -> bool,
        mut cargo_reward: impl FnMut(CargoPickupGrant, &EscortLedger) -> bool,
        mut persist: F,
    ) -> Result<bool, String>
    where
        F: FnMut(&EscortRuntime) -> Fut,
        Fut: Future<Output = Result<(), String>>,
    {
        let session = self
            .sessions
            .get(&session_id)
            .cloned()
            .ok_or_else(|| "escort session missing".to_string())?;
        let actor = self.territory_escort_actor(&session).await?;
        let config = self.territory_escort_config(runtime);
        let now = crate::now_secs() as i64;
        let round = Self::territory_escort_round(&config, &actor, now);
        let mut next = runtime.clone();
        let Some(result) = dispatch_escort_message(
            &mut next,
            &config,
            &actor,
            self.world_data.as_ref(),
            now,
            round,
            msg_id,
            body,
            &mut claim_reward,
            &mut cargo_reward,
        )
        .map_err(|error| format!("bad escort message: {error}"))?
        else {
            return Ok(false);
        };
        if next == *runtime {
            self.send_territory_escort_result(session_id, &next, round, result, body);
            return Ok(true);
        }
        let externally_committed = match &result {
            EscortMessageResult::Claim(claim) => claim.accepted,
            EscortMessageResult::Cargo(cargo) => cargo.accepted,
            _ => false,
        };
        if !externally_committed {
            persist(&next).await?;
        }
        *runtime = next;
        self.send_territory_escort_result(session_id, runtime, round, result, body);
        Ok(true)
    }

    /// Commit-aware message path with real award/cargo grants. Unlike the legacy
    /// callback adapter this resolves the reward, writes character + escort state
    /// in one transaction, and only then installs/publishes the staged runtime.
    /// `persist` remains the boundary for non-reward mutations.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn territory_escort_message_committed<F, Fut>(
        &mut self,
        session_id: u64,
        runtime: &mut EscortRuntime,
        msg_id: u32,
        body: &[u8],
        mut persist: F,
    ) -> Result<bool, String>
    where
        F: FnMut(&EscortRuntime) -> Fut,
        Fut: Future<Output = Result<(), String>>,
    {
        enum Pending {
            Claim(RewardObligation),
            Cargo(CargoPickupGrant),
        }

        let session = self
            .sessions
            .get(&session_id)
            .cloned()
            .ok_or_else(|| "escort session missing".to_string())?;
        let role = session
            .role
            .as_ref()
            .ok_or_else(|| "escort request has no role".to_string())?;
        let actor = self.territory_escort_actor(&session).await?;
        let config = self.territory_escort_config(runtime);
        let now = crate::now_secs() as i64;
        let round = Self::territory_escort_round(&config, &actor, now);
        let mut next = runtime.clone();
        let pending = RefCell::new(None);
        let Some(result) = dispatch_escort_message(
            &mut next,
            &config,
            &actor,
            self.world_data.as_ref(),
            now,
            round,
            msg_id,
            body,
            &mut |obligation, _| {
                *pending.borrow_mut() = Some(Pending::Claim(*obligation));
                true
            },
            &mut |grant, _| {
                *pending.borrow_mut() = Some(Pending::Cargo(grant));
                true
            },
        )
        .map_err(|error| format!("bad escort message: {error}"))?
        else {
            return Ok(false);
        };
        let reward = match pending.into_inner() {
            Some(Pending::Claim(obligation)) => {
                let open_day = ro3_data::GameData::server_day(
                    self.config.server_open_time_secs,
                    crate::now_secs(),
                );
                Some(
                    resolve_claim_reward(self.world_data.data(), role, &obligation, open_day)
                        .map_err(|error| format!("escort award resolution failed: {error}"))?,
                )
            }
            Some(Pending::Cargo(grant)) => Some(
                resolve_cargo_reward(self.world_data.data(), role, grant)
                    .map_err(|error| format!("escort cargo reward resolution failed: {error}"))?,
            ),
            None => None,
        };
        if let Some(reward) = reward {
            if !commit_escort_reward(&self.roles, actor.role_id, &reward, runtime, &next).await? {
                return Err("escort reward commit lost snapshot race".to_string());
            }
            self.apply_territory_escort_reward(session_id, actor.role_id, &reward);
            *runtime = next;
            self.publish_progression_reward(session_id).await;
        } else {
            if next != *runtime {
                persist(&next).await?;
                *runtime = next;
            }
        }
        self.send_territory_escort_result(session_id, runtime, round, result, body);
        Ok(true)
    }

    fn apply_territory_escort_reward(
        &mut self,
        session_id: u64,
        role_id: i64,
        reward: &crate::progression::Reward,
    ) {
        let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
            .filter(|role| role.row.id == role_id)
        else {
            return;
        };
        role.row.level = reward.level;
        role.row.exp = reward.exp;
        role.row.job_level = reward.job_level;
        role.row.job_exp = reward.job_exp;
        role.items = reward.items.clone();
        role.currency = reward.currency.clone();
    }

    fn send_territory_escort_result(
        &self,
        session_id: u64,
        runtime: &EscortRuntime,
        round: i32,
        result: EscortMessageResult,
        body: &[u8],
    ) {
        match result {
            EscortMessageResult::Stage(response) => {
                self.send_game(session_id, MSG_ESCORT_STAGE, &response);
            }
            EscortMessageResult::Score(response) => {
                self.send_game(session_id, MSG_ESCORT_SCORE, &response);
            }
            EscortMessageResult::PlayTime(response) => {
                self.send_game(session_id, MSG_ESCORT_PLAY_TIME, &response.to_proto());
            }
            EscortMessageResult::Cart(response) => {
                self.send_game(session_id, MSG_ESCORT_CART, &response.to_proto());
            }
            EscortMessageResult::Submit(response) => {
                if response.accepted {
                    if let Some(success) = &response.success {
                        self.send_game(session_id, MSG_ESCORT_SUCCESS_NTF, &success.to_proto());
                    }
                    self.send_game(
                        session_id,
                        MSG_ESCORT_SCORE,
                        &TerritoryWarsEscortGuildPlayerScoreRes {
                            score: response.role_score,
                            award_states: runtime.award_states(
                                response
                                    .success
                                    .as_ref()
                                    .map_or(0, |success| success.player_id),
                                round,
                            ),
                        },
                    );
                }
            }
            EscortMessageResult::Claim(response) => {
                if response.accepted {
                    self.send_game(session_id, MSG_ESCORT_SCORE, &response.to_proto());
                }
            }
            EscortMessageResult::Cargo(response) => {
                let request = NpcInteractionReq::decode(body).ok();
                self.send_game(
                    session_id,
                    crate::npc::INTERACTION,
                    &NpcInteractionRsp {
                        result: response.result,
                        req: request,
                    },
                );
            }
        }
    }

    /// Combat callback entry point. The caller supplies authoritative cart
    /// position/HP/damage after the normal combat path has validated the hit.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn territory_escort_damage<F, Fut>(
        &mut self,
        session_id: u64,
        runtime: &mut EscortRuntime,
        cart_id: i64,
        cart_position: [f32; 3],
        max_hp: i64,
        hp_after: i64,
        effective_damage: i64,
        mut persist: F,
    ) -> Result<CartDamageResult, String>
    where
        F: FnMut(&EscortRuntime) -> Fut,
        Fut: Future<Output = Result<(), String>>,
    {
        let session = self
            .sessions
            .get(&session_id)
            .cloned()
            .ok_or_else(|| "escort damage session missing".to_string())?;
        let actor = self.territory_escort_actor(&session).await?;
        let config = self.territory_escort_config(runtime);
        let now = crate::now_secs() as i64;
        let mut next = runtime.clone();
        let result = next.apply_cart_damage(
            &config,
            &actor,
            cart_id,
            cart_position,
            max_hp,
            hp_after,
            effective_damage,
            now,
        );
        if next != *runtime {
            persist(&next).await?;
            *runtime = next;
        }
        Ok(result)
    }

    /// Combat callback entry point with a transient cart projection. The
    /// projection must still hold pre-hit HP; `effective_damage` is subtracted
    /// exactly once here. Actor and runtime advance only after the full snapshot
    /// CAS commits, so a stale hit cannot apply damage or cargo twice.
    pub(crate) async fn territory_escort_damage_actor(
        &mut self,
        session_id: u64,
        runtime: &mut EscortRuntime,
        cart_actor: &mut EscortCartActor,
        effective_damage: i64,
    ) -> Result<CartDamageResult, String> {
        let session = self
            .sessions
            .get(&session_id)
            .cloned()
            .ok_or_else(|| "escort damage session missing".to_string())?;
        let actor = self.territory_escort_actor(&session).await?;
        let config = self.territory_escort_config(runtime);
        let transition = cart_actor.stage_damage(
            runtime,
            &config,
            &actor,
            effective_damage,
            crate::now_secs() as i64,
        );
        if !transition.result.changed {
            return Ok(transition.result);
        }
        let result = transition.result.clone();
        if !commit_escort_cart_damage(self.roles.db(), runtime, &transition).await? {
            return Err("escort cart damage lost snapshot race".into());
        }
        *runtime = transition.runtime;
        *cart_actor = transition.actor;
        Ok(result)
    }

    /// Removes cargo projections for one viewer after a map/instance transition.
    /// The caller sends the returned leave notifications; durable cargo is not
    /// deleted by a viewer transition.
    pub(crate) fn territory_escort_cleanup_viewer_aoi(&mut self, session_id: u64) -> Vec<i64> {
        let Some((scene, instance_id)) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| (role.scene, role.instance_id))
        else {
            return Vec::new();
        };
        let Some(current) = self.aoi.get(&session_id) else {
            return Vec::new();
        };
        let cargo_current: BTreeSet<i64> = current
            .iter()
            .filter_map(|entity| match *entity {
                aoi::Entity::Npc(uid) if is_cargo_uid(uid) => Some(uid),
                _ => None,
            })
            .collect();
        let cleanup = cargo_actor_cleanup_for_viewer(
            &cargo_current,
            self.territory_escort.ledger(),
            scene,
            instance_id,
            crate::now_secs() as i64,
            self.territory_escort_config(&self.territory_escort)
                .stage_at(crate::now_secs() as i64, ESCORT_PLAY_BOOK)
                .is_some_and(EscortStage::is_playing),
        );
        if let Some(current) = self.aoi.get_mut(&session_id) {
            current.retain(|entity| {
                !cleanup.contains(&match *entity {
                    aoi::Entity::Npc(uid) => uid,
                    _ => return true,
                })
            });
        }
        cleanup
    }

    /// Instance cleanup hook. Cargo is main-line content, so every cargo actor in
    /// a departing instance viewer's AOI set is retired. Returns `(session, uid)`
    /// pairs for the parent to notify without re-entering this aggregate.
    pub(crate) fn territory_escort_cleanup_instance_aoi(
        &mut self,
        instance_id: i64,
    ) -> Vec<(u64, i64)> {
        let sessions = self
            .sessions
            .iter()
            .filter_map(|(session_id, session)| {
                session
                    .role
                    .as_ref()
                    .filter(|role| role.instance_id == instance_id)
                    .map(|_| *session_id)
            })
            .collect::<Vec<_>>();
        let mut removed = Vec::new();
        for session_id in sessions {
            for uid in self.territory_escort_cleanup_viewer_aoi(session_id) {
                removed.push((session_id, uid));
            }
        }
        removed
    }

    /// One-second reconcile entry point. Guild qualification is read from the
    /// authoritative roster in the same DB read job; no client-provided count is
    /// accepted.
    pub(crate) async fn territory_escort_tick<F, Fut>(
        &mut self,
        runtime: &mut EscortRuntime,
        mut persist: F,
    ) -> Result<ReconcileOutcome, String>
    where
        F: FnMut(&EscortRuntime) -> Fut,
        Fut: Future<Output = Result<(), String>>,
    {
        let guilds = self
            .roles
            .db()
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT g.id, g.created, COUNT(m.role_id)
                     FROM guild g LEFT JOIN guild_member m ON m.guild_id = g.id
                     WHERE g.status = 2
                     GROUP BY g.id ORDER BY g.id",
                )?;
                let rows = statement.query_map([], |row| {
                    Ok(EscortGuildQualification {
                        guild_id: row.get(0)?,
                        create_time_ms: row.get(1)?,
                        member_count: row.get(2)?,
                    })
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(Into::into)
            })
            .await
            .map_err(|error| format!("escort guild qualification failed: {error}"))?;
        let config = self.territory_escort_config(runtime);
        let now = crate::now_secs() as i64;
        let mut next = runtime.clone();
        let outcome = next.reconcile(&config, now, ESCORT_PLAY_BOOK, &guilds);
        if next != *runtime {
            persist(&next).await?;
            *runtime = next;
            self.sync_all_aoi();
        }
        Ok(outcome)
    }

    /// Reconciles the caller-owned cart registry against the durable ledger.
    /// Closed play passes no specs and retires every cart actor. The allocator
    /// must use the parent's existing actor UID namespace; this module never
    /// derives or invents wire UIDs.
    pub(crate) fn territory_escort_sync_cart_actors<F>(
        &self,
        runtime: &EscortRuntime,
        actors: &mut EscortCartActorSync,
        specs: &[EscortCartActorSpec],
        allocate_uid: F,
    ) -> Result<EscortCartSyncReport, EscortCartSyncError>
    where
        F: FnMut(i64) -> Option<i64>,
    {
        let now = crate::now_secs() as i64;
        let playing = self
            .territory_escort_config(runtime)
            .stage_at(now, ESCORT_PLAY_BOOK)
            .is_some_and(EscortStage::is_playing);
        actors.sync(runtime.ledger(), specs, playing, allocate_uid)
    }

    /// Cart projection hook for the parent's `sync_aoi` candidate list.
    pub(crate) fn territory_escort_cart_aoi(
        &self,
        runtime: &EscortRuntime,
        actors: &EscortCartActorSync,
        role: &RoleInWorld,
        now: i64,
    ) -> Vec<aoi::Candidate> {
        let playing = self
            .territory_escort_config(runtime)
            .stage_at(now, ESCORT_PLAY_BOOK)
            .is_some_and(EscortStage::is_playing);
        cart_aoi_candidates(
            actors.actors(),
            runtime.ledger(),
            role.scene,
            role.instance_id,
            now,
            playing,
        )
    }

    /// Entity lookup for cart UIDs selected by `sync_aoi`. Unknown, dead or
    /// durable-removed carts are not exposed as entities.
    pub(crate) fn territory_escort_cart_entity(
        &self,
        runtime: &EscortRuntime,
        actors: &EscortCartActorSync,
        uid: i64,
        now_ms: u64,
    ) -> Option<EntityBase> {
        actors
            .actor_by_uid(uid)
            .filter(|actor| actor.alive() && runtime.ledger().carts.contains_key(&actor.cart_id))
            .map(|actor| actor.entity(now_ms))
    }

    /// Cart counterpart of `territory_escort_cleanup_viewer_aoi`. Map/instance
    /// transitions remove only this viewer's AOI entries, not shared actors or
    /// durable carts. Call the existing cargo cleanup separately as well.
    pub(crate) fn territory_escort_cleanup_cart_viewer_aoi(
        &mut self,
        session_id: u64,
        runtime: &EscortRuntime,
        actors: &EscortCartActorSync,
    ) -> Vec<i64> {
        let Some((scene, instance_id)) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| (role.scene, role.instance_id))
        else {
            return Vec::new();
        };
        let Some(current) = self.aoi.get(&session_id) else {
            return Vec::new();
        };
        let cart_current: BTreeSet<i64> = current
            .iter()
            .filter_map(|entity| match *entity {
                aoi::Entity::Monster(uid) if actors.actor_by_uid(uid).is_some() => Some(uid),
                _ => None,
            })
            .collect();
        let now = crate::now_secs() as i64;
        let playing = self
            .territory_escort_config(runtime)
            .stage_at(now, ESCORT_PLAY_BOOK)
            .is_some_and(EscortStage::is_playing);
        let cleanup = actors.cleanup_viewer(
            &cart_current,
            runtime.ledger(),
            scene,
            instance_id,
            now,
            playing,
        );
        if let Some(current) = self.aoi.get_mut(&session_id) {
            current.retain(|entity| {
                !cleanup.contains(&match *entity {
                    aoi::Entity::Monster(uid) => uid,
                    _ => return true,
                })
            });
        }
        cleanup
    }

    /// Projection hook for the parent's `sync_aoi` candidate list.
    pub(crate) fn territory_escort_cargo_aoi(
        &self,
        runtime: &EscortRuntime,
        role: &RoleInWorld,
        now: i64,
    ) -> Vec<aoi::Candidate> {
        let playing = self
            .territory_escort_config(runtime)
            .stage_at(now, ESCORT_PLAY_BOOK)
            .is_some_and(EscortStage::is_playing);
        cargo_aoi_candidates(runtime.ledger(), role.scene, now, playing)
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    use serde_json::json;

    use super::*;

    const TRADING_START: i64 = 1_000;
    const TRADING_END: i64 = 2_000;
    const PLAY_START: i64 = 2_000;
    const PLAY_END: i64 = 4_000;
    const NORMAL_CAP: i64 = 12_000;
    const ADVANCED_CAP: i64 = 45_000;
    const START_SCENE: i64 = 30_303;
    const START_POINT: i32 = 3001;
    const START_POS: [f32; 3] = [10.0, 20.0, 30.0];
    const TERMINAL_POS: [f32; 3] = [40.0, 50.0, 60.0];

    struct TestRoot(std::path::PathBuf);

    impl Drop for TestRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn temp_root(prefix: &str) -> std::path::PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "{prefix}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    fn base_tables() -> Value {
        json!({
            "TerritoryWarStageConfig": {
                "1": {"_iStageID": 1, "_iStageType": 1, "_iTimeLimitID": 1, "_iResultRule": 0},
                "2": {"_iStageID": 2, "_iStageType": 2, "_iTimeLimitID": 2, "_iResultRule": 0}
            },
            "TimeLimitConfig": {
                "101": {"_iId": 101, "_iTimeLimitId": 1, "_iGreenWichStart": TRADING_START, "_iGreenWichEnd": TRADING_END},
                "102": {"_iId": 102, "_iTimeLimitId": 2, "_iGreenWichStart": PLAY_START, "_iGreenWichEnd": PLAY_END}
            },
            "EscortCartConfig": {
                "4910001": {
                    "_iID": 4910001,
                    "_iMaxTransportNum": NORMAL_CAP,
                    "_kDamageLevelArgs": [[0, 66], [0, 33], [0, 1]],
                    "_kDrops": [[4910003, 1], [4910003, 2], [4910003, 3]]
                },
                "4910002": {
                    "_iID": 4910002,
                    "_iMaxTransportNum": ADVANCED_CAP,
                    "_kDamageLevelArgs": [[0, 66], [0, 33], [0, 1]],
                    "_kDrops": [[4910003, 3], [4910003, 6], [4910003, 9]]
                }
            },
            "PublicParamConfig": {
                "TerritoryAuctionMinGuildMemberCount": {"_kValue": 20}
            },
            "EscortPointAreaConfig": {
                "1": {"_iMapId": START_SCENE, "_iPointId": START_POINT, "_kOutpostlNpcConfig": []}
            }
        })
    }

    fn load(tables: Value) -> (TestRoot, GameData) {
        let root = temp_root("ro3-escort-config");
        let config_dir = root.join("config");
        std::fs::create_dir_all(&config_dir).unwrap();
        for (name, value) in tables.as_object().expect("tables object") {
            std::fs::write(
                config_dir.join(format!("{name}.json")),
                serde_json::to_vec(value).unwrap(),
            )
            .unwrap();
        }
        let data = GameData::load(root.clone());
        (TestRoot(root), data)
    }

    fn config() -> (TestRoot, EscortConfig) {
        let (root, data) = load(base_tables());
        let config = EscortConfig::from_data(&data);
        (root, config)
    }

    fn maps() -> BTreeMap<(i64, i64), [f32; 3]> {
        BTreeMap::from([
            ((START_SCENE, i64::from(START_POINT)), START_POS),
            ((TERMINAL_MAP, TERMINAL_POINTS[0]), TERMINAL_POS),
            ((TERMINAL_MAP, TERMINAL_POINTS[1]), [50.0, 50.0, 50.0]),
        ])
    }

    fn actor(role_id: i64, guild_id: i64, scene: i64, position: [f32; 3]) -> EscortActor {
        EscortActor {
            role_id,
            guild_id,
            scene,
            position,
            can_set_play_time: true,
            can_use_advanced_cart: true,
            team_id: 77,
            ..Default::default()
        }
    }

    fn start_actor(guild_id: i64) -> EscortActor {
        actor(11, guild_id, START_SCENE, START_POS)
    }

    fn terminal_actor(guild_id: i64) -> EscortActor {
        actor(11, guild_id, TERMINAL_MAP, TERMINAL_POS)
    }

    fn runtime_with_goods(goods: i64) -> EscortRuntime {
        let mut runtime = EscortRuntime::new(0, 101, 0);
        assert!(runtime.credit_guild_goods(100, goods));
        runtime
    }

    fn start_normal(
        runtime: &mut EscortRuntime,
        config: &EscortConfig,
        maps: &BTreeMap<(i64, i64), [f32; 3]>,
        now: i64,
    ) -> CartStartResult {
        runtime.start_cart(
            config,
            &start_actor(100),
            maps,
            &TerritoryWarsEscortCartReq {
                cart_type: ESCORT_CART_NORMAL,
                point_id: START_POINT,
            },
            now,
        )
    }

    #[test]
    fn config_parses_escort_tables_and_fails_closed_when_missing() {
        let (_root, config) = config();
        let clock = config.clock.as_ref().expect("clock parsed");
        assert_eq!(clock.stages.len(), 2);
        assert_eq!(clock.at(TRADING_START - 1, 101), None);
        let trading = clock.at(TRADING_START, 101).unwrap();
        assert_eq!((trading.id, trading.stage_type, trading.round), (1, 1, 1));
        assert_eq!(clock.at(TRADING_END, 101).unwrap().stage_type, 2);
        assert_eq!(clock.at(PLAY_END, 101), None);
        assert_eq!(clock.at(PLAY_START, 100), None);

        let normal = config.cart_config(ESCORT_CART_NORMAL).unwrap();
        assert_eq!(normal.max_transport_num, NORMAL_CAP);
        assert_eq!(normal.damage_levels, vec![66, 33, 1]);
        assert_eq!(normal.drops, vec![1, 2, 3]);
        let advanced = config.cart_config(ESCORT_CART_ADVANCED).unwrap();
        assert_eq!(advanced.max_transport_num, ADVANCED_CAP);
        assert_eq!(advanced.drops, vec![3, 6, 9]);
        assert_eq!(config.guild_min_members, Some(20));
        assert!(config.on_escort_map(START_SCENE));

        // Missing cart table: stage still parsed, cart start fails closed.
        let mut tables = base_tables();
        tables.as_object_mut().unwrap().remove("EscortCartConfig");
        let (_root2, data) = load(tables);
        let missing_carts = EscortConfig::from_data(&data);
        assert!(missing_carts.cart_config(ESCORT_CART_NORMAL).is_none());
        let maps = maps();
        let mut runtime = runtime_with_goods(NORMAL_CAP);
        let started = runtime.start_cart(
            &missing_carts,
            &start_actor(100),
            &maps,
            &TerritoryWarsEscortCartReq {
                cart_type: ESCORT_CART_NORMAL,
                point_id: START_POINT,
            },
            PLAY_START,
        );
        assert_eq!(started.result, ERROR_UNKNOWN);
        assert!(runtime.ledger().carts.is_empty());
        assert_eq!(runtime.guild_goods(100), NORMAL_CAP);

        // Missing stage tables fail closed for stage-gated actions.
        let mut tables = base_tables();
        tables
            .as_object_mut()
            .unwrap()
            .remove("TerritoryWarStageConfig");
        let (_root3, data) = load(tables);
        let missing_stages = EscortConfig::from_data(&data);
        assert!(missing_stages.clock.is_none());
        assert_eq!(
            stage_response(&missing_stages, PLAY_START, 101).stage,
            TerritoryWarsEscortStage::None as i32
        );

        // Invalid window end <= start fails closed instead of building a huge stage.
        let mut tables = base_tables();
        tables["TimeLimitConfig"]["102"]["_iGreenWichEnd"] = json!(PLAY_START);
        let (_root4, data) = load(tables);
        assert!(EscortConfig::from_data(&data).clock.is_none());

        // Server-open offsets resolve relative to the season start.
        let mut tables = base_tables();
        tables["TimeLimitConfig"]["101"] = json!({"_iId": 101, "_iTimeLimitId": 1, "_iServerOpenStart": 10, "_iServerOpenEnd": 20});
        tables["TimeLimitConfig"]["102"] = json!({"_iId": 102, "_iTimeLimitId": 2, "_iServerOpenStart": 20, "_iServerOpenEnd": 30});
        let (_root5, data) = load(tables);
        let config = EscortConfig::from_data_with_season_start(&data, 5_000);
        assert_eq!(config.stage_at(5_010, 101).unwrap().id, 1);
        assert_eq!(config.stage_at(5_020, 101).unwrap().id, 2);
        assert_eq!(config.stage_at(5_030, 101), None);

        // Season stage-info resolution matches upstream's edge|stage expression.
        let mut tables = base_tables();
        tables["TimeLimitConfig"]["101"] = json!({
            "_iId": 101,
            "_iTimeLimitId": 1,
            "_iSeasonStartStageInfo": "1|0",
            "_iSeasonStartStateInfoTime": 5,
            "_iSeasonEndStageInfo": "2|-1",
            "_iSeasonEndStateInfoTime": 7
        });
        tables["TimeLimitConfig"]["102"] = json!({
            "_iId": 102,
            "_iTimeLimitId": 2,
            "_iGreenWichStart": 2_000,
            "_iGreenWichEnd": 4_000
        });
        let (_root6, data) = load(tables);
        let config =
            EscortConfig::from_data_with_season_stages(&data, 0, &[(1, 100, 200), (2, 300, 400)]);
        let stage = config.stage_at(105, 101).unwrap();
        assert_eq!((stage.start_time, stage.end_time), (105, 407));
    }

    #[test]
    fn stage_response_uses_proto_phase_values_and_zeroes_outside() {
        let (_root, config) = config();
        let trading = stage_response(&config, TRADING_START, 101);
        assert_eq!(trading.stage, TerritoryWarsEscortStage::Trading as i32);
        assert_eq!(
            (trading.start_time, trading.end_time),
            (TRADING_START, TRADING_END)
        );
        let playing = stage_response(&config, PLAY_START, 101);
        assert_eq!(playing.stage, TerritoryWarsEscortStage::Playing as i32);
        assert_eq!(
            (playing.start_time, playing.end_time),
            (PLAY_START, PLAY_END)
        );
        let idle = stage_response(&config, TRADING_START - 1, 101);
        assert_eq!(idle.stage, TerritoryWarsEscortStage::None as i32);
        assert_eq!((idle.start_time, idle.end_time), (0, 0));
        let off_book = stage_response(&config, PLAY_START, 102);
        assert_eq!(off_book.stage, TerritoryWarsEscortStage::None as i32);
    }

    #[test]
    fn play_time_schedule_checks_right_stage_window_and_boundaries() {
        let (_root, config) = config();
        let mut runtime = EscortRuntime::new(0, 101, 0);
        let player = start_actor(100);
        // Right 17 precedes the stage/time checks.
        let mut no_right = player.clone();
        no_right.can_set_play_time = false;
        let res = runtime.set_play_time(
            &config,
            &no_right,
            &TerritoryWarsEscortPlayTimeReq {
                start_day_seconds: 2_000,
            },
            TRADING_START,
        );
        assert_eq!(res.result, ERROR_GUILD_PERMISSION);
        let no_guild = actor(11, 0, START_SCENE, START_POS);
        assert_eq!(
            runtime
                .set_play_time(
                    &config,
                    &no_guild,
                    &TerritoryWarsEscortPlayTimeReq {
                        start_day_seconds: 2_000
                    },
                    TRADING_START,
                )
                .result,
            ERROR_NOT_IN_GUILD
        );
        // Outside the trading stage or invalid day seconds: Parameter.
        for (now, seconds) in [
            (PLAY_START, 2_000),
            (TRADING_START, -1),
            (TRADING_START, 86_400),
            (TRADING_START, 1_999),
            (TRADING_START, 2_201),
        ] {
            let res = runtime.set_play_time(
                &config,
                &player,
                &TerritoryWarsEscortPlayTimeReq {
                    start_day_seconds: seconds,
                },
                now,
            );
            assert_eq!(res.result, ERROR_PARAMETER, "now={now} seconds={seconds}");
            assert!(runtime.play(100).is_none());
        }
        // Start boundary allowed; end boundary selected + 1800 == stage end allowed.
        let start = runtime.set_play_time(
            &config,
            &player,
            &TerritoryWarsEscortPlayTimeReq {
                start_day_seconds: 2_000,
            },
            TRADING_START,
        );
        assert_eq!(start.result, 0);
        assert_eq!(start.start_time, 2_000);
        let mut runtime2 = EscortRuntime::new(0, 101, 0);
        let end = runtime2.set_play_time(
            &config,
            &player,
            &TerritoryWarsEscortPlayTimeReq {
                start_day_seconds: 2_200,
            },
            TRADING_START,
        );
        assert_eq!(end.result, 0);
        assert_eq!(end.start_time, 2_200);
        assert_eq!(end.to_proto().result, 0);
        assert_eq!(end.to_proto().start_day_seconds, 2_200);

        // A guild that already started a cart cannot reschedule.
        let mut runtime3 = runtime_with_goods(NORMAL_CAP);
        runtime3.set_play_time(
            &config,
            &player,
            &TerritoryWarsEscortPlayTimeReq {
                start_day_seconds: 2_000,
            },
            TRADING_START,
        );
        let maps = maps();
        assert_eq!(
            start_normal(&mut runtime3, &config, &maps, PLAY_START).result,
            0
        );
        let blocked = runtime3.set_play_time(
            &config,
            &player,
            &TerritoryWarsEscortPlayTimeReq {
                start_day_seconds: 2_100,
            },
            TRADING_START,
        );
        assert_eq!(blocked.result, ERROR_PARAMETER);
        assert_eq!(runtime3.play(100).unwrap().start, 2_000);
    }

    #[test]
    fn cart_start_validates_route_distance_stage_and_eligibility() {
        let (_root, config) = config();
        let maps = maps();

        // Exact 6 m boundary passes; 6.001 m fails without mutating state.
        let mut exact = runtime_with_goods(20_000);
        let mut exact_actor = actor(
            11,
            100,
            START_SCENE,
            [START_POS[0] + 6.0, START_POS[1], START_POS[2]],
        );
        let started = exact.start_cart(
            &config,
            &exact_actor,
            &maps,
            &TerritoryWarsEscortCartReq {
                cart_type: ESCORT_CART_NORMAL,
                point_id: START_POINT,
            },
            PLAY_START,
        );
        assert_eq!(started.result, 0);
        assert_eq!(started.transport_num, NORMAL_CAP);
        assert_eq!(started.remaining_goods, 8_000);
        assert_eq!(started.to_proto().cart_id, started.cart_id);
        assert_eq!(exact.play(100).unwrap().to_transport, 8_000);
        assert_eq!(exact.play(100).unwrap().started_carts, 1);
        assert!(started.guild_started);

        let mut far = runtime_with_goods(20_000);
        exact_actor.position[0] = START_POS[0] + 6.001;
        let before = far.clone();
        let refused = far.start_cart(
            &config,
            &exact_actor,
            &maps,
            &TerritoryWarsEscortCartReq {
                cart_type: ESCORT_CART_NORMAL,
                point_id: START_POINT,
            },
            PLAY_START,
        );
        assert_eq!(refused.result, ERROR_PARAMETER);
        assert_eq!(far, before);

        // Non-finite coordinates and missing map points fail closed as Parameter.
        let mut nan = runtime_with_goods(NORMAL_CAP);
        let mut nan_actor = start_actor(100);
        nan_actor.position[0] = f32::NAN;
        assert_eq!(
            nan.start_cart(
                &config,
                &nan_actor,
                &maps,
                &TerritoryWarsEscortCartReq {
                    cart_type: ESCORT_CART_NORMAL,
                    point_id: START_POINT,
                },
                PLAY_START,
            )
            .result,
            ERROR_PARAMETER
        );
        let mut wrong_point = start_actor(100);
        wrong_point.scene = 30_312;
        assert_eq!(
            nan.start_cart(
                &config,
                &wrong_point,
                &maps,
                &TerritoryWarsEscortCartReq {
                    cart_type: ESCORT_CART_NORMAL,
                    point_id: 12_001,
                },
                PLAY_START,
            )
            .result,
            ERROR_PARAMETER
        );
        let empty_map = BTreeMap::new();
        assert_eq!(
            nan.start_cart(
                &config,
                &start_actor(100),
                &empty_map,
                &TerritoryWarsEscortCartReq {
                    cart_type: ESCORT_CART_NORMAL,
                    point_id: START_POINT,
                },
                PLAY_START,
            )
            .result,
            ERROR_PARAMETER
        );

        // Eligibility/error precedence and config-driven advanced cap.
        let mut runtime = runtime_with_goods(50_000);
        let no_guild = actor(11, 0, START_SCENE, START_POS);
        assert_eq!(
            runtime
                .start_cart(
                    &config,
                    &no_guild,
                    &maps,
                    &TerritoryWarsEscortCartReq {
                        cart_type: ESCORT_CART_NORMAL,
                        point_id: START_POINT
                    },
                    PLAY_START
                )
                .result,
            ERROR_NOT_IN_GUILD
        );
        let mut dead = start_actor(100);
        dead.dead = true;
        assert_eq!(
            runtime
                .start_cart(
                    &config,
                    &dead,
                    &maps,
                    &TerritoryWarsEscortCartReq {
                        cart_type: ESCORT_CART_NORMAL,
                        point_id: START_POINT
                    },
                    PLAY_START
                )
                .result,
            ERROR_FEATURE_UNAVAILABLE
        );
        assert_eq!(
            runtime
                .start_cart(
                    &config,
                    &start_actor(100),
                    &maps,
                    &TerritoryWarsEscortCartReq {
                        cart_type: ESCORT_CART_NORMAL,
                        point_id: START_POINT
                    },
                    TRADING_START
                )
                .result,
            ERROR_FEATURE_UNAVAILABLE
        );
        let mut no_advanced = start_actor(100);
        no_advanced.can_use_advanced_cart = false;
        assert_eq!(
            runtime
                .start_cart(
                    &config,
                    &no_advanced,
                    &maps,
                    &TerritoryWarsEscortCartReq {
                        cart_type: ESCORT_CART_ADVANCED,
                        point_id: START_POINT
                    },
                    PLAY_START
                )
                .result,
            ERROR_GUILD_PERMISSION
        );
        let advanced = runtime.start_cart(
            &config,
            &start_actor(100),
            &maps,
            &TerritoryWarsEscortCartReq {
                cart_type: ESCORT_CART_ADVANCED,
                point_id: START_POINT,
            },
            PLAY_START,
        );
        assert_eq!(advanced.result, 0);
        assert_eq!(advanced.transport_num, ADVANCED_CAP);
        assert_eq!(runtime.guild_goods(100), 5_000);

        let mut empty = EscortRuntime::new(0, 101, 0);
        assert_eq!(
            start_normal(&mut empty, &config, &maps, PLAY_START).result,
            ERROR_ITEMS_SHORT
        );
        let mut wrong_type = runtime_with_goods(NORMAL_CAP);
        assert_eq!(
            wrong_type
                .start_cart(
                    &config,
                    &start_actor(100),
                    &maps,
                    &TerritoryWarsEscortCartReq {
                        cart_type: 2,
                        point_id: START_POINT
                    },
                    PLAY_START
                )
                .result,
            ERROR_PARAMETER
        );
    }

    #[test]
    fn cart_start_window_boundaries_and_duplicate_start() {
        let (_root, config) = config();
        let maps = maps();
        let mut runtime = runtime_with_goods(50_000);
        let actor = start_actor(100);
        // Schedule play start at 2100 inside [2000, 4000).
        let scheduled = runtime.set_play_time(
            &config,
            &actor,
            &TerritoryWarsEscortPlayTimeReq {
                start_day_seconds: 2_100,
            },
            TRADING_START,
        );
        assert_eq!(scheduled.result, 0);
        // Before play start: FeatureUnavailable.
        assert_eq!(
            start_normal(&mut runtime, &config, &maps, 2_099).result,
            ERROR_FEATURE_UNAVAILABLE
        );
        // Exact start allowed.
        let first = start_normal(&mut runtime, &config, &maps, 2_100);
        assert_eq!(first.result, 0);
        // Duplicate active owner rejected without consuming stock or next id.
        let after_first = runtime.clone();
        let duplicate = start_normal(&mut runtime, &config, &maps, 2_100);
        assert_eq!(duplicate.result, ERROR_COOLDOWN);
        assert_eq!(runtime, after_first);
        assert_eq!(runtime.ledger().next_cart_id, first.cart_id + 1);
        // End boundary 2100 + 1800 = 3900 is exclusive; 3899 allowed for another owner.
        let mut other = start_actor(100);
        other.role_id = 12;
        assert_eq!(
            runtime
                .start_cart(
                    &config,
                    &other,
                    &maps,
                    &TerritoryWarsEscortCartReq {
                        cart_type: ESCORT_CART_NORMAL,
                        point_id: START_POINT
                    },
                    3_899,
                )
                .result,
            0
        );
        let mut third = start_actor(100);
        third.role_id = 13;
        assert_eq!(
            runtime
                .start_cart(
                    &config,
                    &third,
                    &maps,
                    &TerritoryWarsEscortCartReq {
                        cart_type: ESCORT_CART_NORMAL,
                        point_id: START_POINT
                    },
                    3_900,
                )
                .result,
            ERROR_FEATURE_UNAVAILABLE
        );
    }

    #[test]
    fn cart_damage_progress_tiers_drops_and_score_boundaries() {
        let (_root, config) = config();
        let maps = maps();
        let mut runtime = runtime_with_goods(NORMAL_CAP);
        let cart = start_normal(&mut runtime, &config, &maps, PLAY_START);
        assert_eq!(cart.result, 0);
        let attacker = actor(22, 200, START_SCENE, START_POS);
        let before = runtime.clone();

        // effective damage 0 and same-guild damage are ignored.
        assert!(
            !runtime
                .apply_cart_damage(
                    &config,
                    &attacker,
                    cart.cart_id,
                    START_POS,
                    1_000,
                    660,
                    0,
                    2_001
                )
                .changed
        );
        assert_eq!(runtime, before);
        let same_guild = actor(23, 100, START_SCENE, START_POS);
        assert!(
            !runtime
                .apply_cart_damage(
                    &config,
                    &same_guild,
                    cart.cart_id,
                    START_POS,
                    1_000,
                    0,
                    1_000,
                    2_001
                )
                .changed
        );
        assert_eq!(runtime, before);

        // 66.1% does not cross the first threshold; the HP still persists.
        let above = runtime.apply_cart_damage(
            &config,
            &attacker,
            cart.cart_id,
            START_POS,
            1_000,
            661,
            339,
            2_001,
        );
        assert!(above.changed);
        assert!(!above.tier_changed);
        assert_eq!(above.remaining, NORMAL_CAP);
        assert_eq!(above.score_gained, 0);
        assert_eq!(above.remaining_hp, 661);
        assert!(above.cargo_ids.is_empty());

        // Exactly 66% triggers tier 1: lost ceil(12000*0.2)=2400, score 480, 1 cargo.
        let tier1 = runtime.apply_cart_damage(
            &config,
            &attacker,
            cart.cart_id,
            START_POS,
            1_000,
            660,
            1,
            2_002,
        );
        assert!(tier1.changed && tier1.tier_changed);
        assert_eq!(tier1.remaining, 9_600);
        assert_eq!(tier1.score_gained, 480);
        assert_eq!(tier1.cargo_ids.len(), 1);
        assert_eq!(runtime.guild_score(200, 1), 480);
        assert_eq!(runtime.role_score(22, 1), 480);
        let cargo = runtime.ledger().cargo.get(&tier1.cargo_ids[0]).unwrap();
        assert_eq!(cargo.looter_guild, 200);
        assert_eq!(cargo.scene, START_SCENE);
        assert_eq!(cargo.free_after, 2_002 + 300);
        assert_eq!(cargo.expires, 2_002 + 1800);
        assert_eq!(cargo.x, START_POS[0] - 1.5);
        assert!(!cargo.picked);

        // Lethal hit crossing remaining tiers consumes all goods and adds 0.5 rob.
        let lethal = runtime.apply_cart_damage(
            &config,
            &attacker,
            cart.cart_id,
            START_POS,
            1_000,
            0,
            660,
            2_003,
        );
        assert!(lethal.changed && lethal.tier_changed && lethal.destroyed);
        assert_eq!(lethal.remaining, 4_800);
        assert!(lethal.cart.is_none());
        assert!(runtime.cart(cart.cart_id).is_none());
        // Tier 2 +480, tier 3 +480, lethal +trunc(4800*0.5)=2400 => 3360.
        assert_eq!(lethal.score_gained, 480 + 480 + 2_400);
        assert_eq!(lethal.cargo_ids.len(), 2);
        assert_eq!(runtime.guild_score(200, 1), 480 + 3_360);
        assert_eq!(runtime.role_score(22, 1), 480 + 3_360);
        assert_eq!(runtime.ledger().cargo.len(), 3);

        // Missing damage config fails closed without mutating state.
        let mut broken_tables = base_tables();
        broken_tables["EscortCartConfig"]["4910001"]["_kDamageLevelArgs"] = json!([]);
        let (_root2, data) = load(broken_tables);
        let broken = EscortConfig::from_data(&data);
        let mut runtime2 = runtime_with_goods(NORMAL_CAP);
        let cart2 = start_normal(&mut runtime2, &config, &maps, PLAY_START);
        assert_eq!(cart2.result, 0);
        let before2 = runtime2.clone();
        let refused = runtime2.apply_cart_damage(
            &broken,
            &attacker,
            cart2.cart_id,
            START_POS,
            1_000,
            0,
            1_000,
            2_001,
        );
        assert_eq!(refused.result, ERROR_UNKNOWN);
        assert!(!refused.changed);
        assert_eq!(runtime2, before2);
    }

    #[test]
    fn submit_arrival_validates_terminal_distance_time_and_replay() {
        let (_root, config) = config();
        let maps = maps();
        let mut runtime = runtime_with_goods(20_000);
        let cart = start_normal(&mut runtime, &config, &maps, PLAY_START);
        assert_eq!(cart.result, 0);
        assert_eq!(cart.transport_num, NORMAL_CAP);
        let player = terminal_actor(100);

        // Wrong terminal point, out of range, dead, wrong scene and wrong guild all refuse.
        let mut wrong_point = TerritoryWarsEscortSubmitReq {
            cart_id: cart.cart_id,
            point_id: 12_003,
        };
        assert_eq!(
            runtime
                .submit_cart(&config, &player, &maps, &wrong_point, 2_001)
                .refusal,
            Some(SubmitRefusal::InvalidTerminalPoint)
        );
        wrong_point.point_id = TERMINAL_POINTS[0] as i32;
        let mut far = player.clone();
        far.position[0] = TERMINAL_POS[0] + 6.001;
        assert_eq!(
            runtime
                .submit_cart(&config, &far, &maps, &wrong_point, 2_001)
                .refusal,
            Some(SubmitRefusal::PointTooFar)
        );
        let mut dead = player.clone();
        dead.dead = true;
        assert_eq!(
            runtime
                .submit_cart(&config, &dead, &maps, &wrong_point, 2_001)
                .refusal,
            Some(SubmitRefusal::Dead)
        );
        let wrong_guild = terminal_actor(999);
        assert_eq!(
            runtime
                .submit_cart(&config, &wrong_guild, &maps, &wrong_point, 2_001)
                .refusal,
            Some(SubmitRefusal::GuildMismatch)
        );
        // Strictly after cart start: equal timestamp refuses.
        assert_eq!(
            runtime
                .submit_cart(&config, &player, &maps, &wrong_point, PLAY_START)
                .refusal,
            Some(SubmitRefusal::NotAfterStart)
        );
        // Refusals never mutate state.
        assert!(runtime.cart(cart.cart_id).is_some());
        assert_eq!(runtime.guild_score(100, 1), 0);
        assert_eq!(runtime.ledger().play.get(&100).unwrap().transported, 0);

        // Exact 6 m boundary and now == started + 1 succeeds.
        let mut boundary = player.clone();
        boundary.position[0] = TERMINAL_POS[0] + 6.0;
        let accepted = runtime.submit_cart(&config, &boundary, &maps, &wrong_point, PLAY_START + 1);
        assert!(accepted.accepted);
        assert_eq!(accepted.refusal, None);
        let success = accepted.success.clone().unwrap();
        assert_eq!(success.origin_transport_num, NORMAL_CAP);
        assert_eq!(success.final_transport_num, NORMAL_CAP);
        assert_eq!(success.player_id, 11);
        assert_eq!(success.team_id, 77);
        assert_eq!(success.to_proto().guild_id, 100);
        assert_eq!(accepted.guild_transport, NORMAL_CAP);
        assert_eq!(accepted.role_score, 3_600);
        assert_eq!(runtime.guild_score(100, 1), NORMAL_CAP);
        assert_eq!(runtime.role_score(11, 1), 3_600);
        assert_eq!(runtime.play(100).unwrap().finished_carts, 1);
        assert!(runtime.cart(cart.cart_id).is_none());
        assert_eq!(runtime.guild_goods(100), 8_000);

        // Replay cannot score twice.
        let before_replay = runtime.clone();
        let replay = runtime.submit_cart(&config, &player, &maps, &wrong_point, PLAY_START + 2);
        assert!(!replay.accepted);
        assert_eq!(replay.refusal, Some(SubmitRefusal::CartMissing));
        assert_eq!(runtime, before_replay);
        assert_eq!(runtime.guild_score(100, 1), NORMAL_CAP);
        assert_eq!(runtime.role_score(11, 1), 3_600);

        // Destroyed cart cannot be submitted.
        let mut runtime2 = runtime_with_goods(NORMAL_CAP);
        let cart2 = start_normal(&mut runtime2, &config, &maps, PLAY_START);
        let attacker = actor(22, 200, START_SCENE, START_POS);
        let destroyed = runtime2.apply_cart_damage(
            &config,
            &attacker,
            cart2.cart_id,
            START_POS,
            1_000,
            0,
            1_000,
            2_001,
        );
        assert!(destroyed.destroyed);
        let refused = runtime2.submit_cart(
            &config,
            &terminal_actor(100),
            &maps,
            &TerritoryWarsEscortSubmitReq {
                cart_id: cart2.cart_id,
                point_id: TERMINAL_POINTS[0] as i32,
            },
            2_002,
        );
        assert_eq!(refused.refusal, Some(SubmitRefusal::CartMissing));
    }

    #[test]
    fn stage_close_refunds_cart_once_and_cargo_expires_at_boundary() {
        let (_root, config) = config();
        let maps = maps();
        let mut runtime = runtime_with_goods(20_000);
        let cart = start_normal(&mut runtime, &config, &maps, PLAY_START);
        assert_eq!(cart.result, 0);
        assert_eq!(runtime.guild_goods(100), 8_000);

        // Leaving the playing stage returns the reservation once.
        let outcome = runtime.reconcile(&config, TRADING_START, 101, &[]);
        assert!(outcome.changed && outcome.trading && !outcome.playing);
        assert_eq!(outcome.refunded_carts.len(), 1);
        assert_eq!(outcome.refunded_carts[0].id, cart.cart_id);
        assert_eq!(runtime.guild_goods(100), 20_000);
        assert!(runtime.cart(cart.cart_id).is_none());
        let repeated = runtime.reconcile(&config, TRADING_START, 101, &[]);
        assert!(!repeated.changed);
        assert!(repeated.refunded_carts.is_empty());
        assert_eq!(runtime.guild_goods(100), 20_000);

        // Cargo expiry uses Expires <= now while playing.
        let mut runtime2 = runtime_with_goods(NORMAL_CAP);
        let cart2 = start_normal(&mut runtime2, &config, &maps, PLAY_START);
        let attacker = actor(22, 200, START_SCENE, START_POS);
        let damaged = runtime2.apply_cart_damage(
            &config,
            &attacker,
            cart2.cart_id,
            START_POS,
            1_000,
            660,
            340,
            PLAY_START,
        );
        assert_eq!(damaged.cargo_ids.len(), 1);
        let expires = runtime2.ledger().cargo[&damaged.cargo_ids[0]].expires;
        let before = runtime2.reconcile(&config, expires - 1, 101, &[]);
        assert!(!before.changed);
        assert!(before.expired_cargo.is_empty());
        let at_expiry = runtime2.reconcile(&config, expires, 101, &[]);
        assert!(at_expiry.changed);
        assert_eq!(at_expiry.expired_cargo, vec![damaged.cargo_ids[0]]);
        assert!(runtime2.ledger().cargo[&damaged.cargo_ids[0]].picked);
        assert_eq!(runtime2.cart(cart2.cart_id).unwrap().count, 9_600);
    }

    #[test]
    fn trading_reconcile_grants_finite_stock_once_per_round_to_qualified_guilds() {
        let (_root, config) = config();
        let mut runtime = EscortRuntime::new(0, 101, 0);
        let guilds = [
            EscortGuildQualification {
                guild_id: 1,
                create_time_ms: TRADING_START * 1000,
                member_count: 20,
            },
            EscortGuildQualification {
                guild_id: 2,
                create_time_ms: TRADING_START * 1000 + 1,
                member_count: 20,
            },
            EscortGuildQualification {
                guild_id: 3,
                create_time_ms: 0,
                member_count: 19,
            },
        ];
        let first = runtime.reconcile(&config, TRADING_START, 101, &guilds);
        assert!(first.changed && first.trading && !first.playing);
        assert_eq!(first.granted_stock, vec![(1, NORMAL_CAP)]);
        assert_eq!(runtime.guild_goods(1), NORMAL_CAP);
        assert_eq!(runtime.guild_goods(2), 0);
        assert_eq!(runtime.guild_goods(3), 0);
        assert_eq!(runtime.play(1).unwrap().to_transport, NORMAL_CAP);
        assert!(runtime.ledger().stock_rounds[&1].contains(&1));

        // Second reconcile in the same round/restart grants nothing new.
        assert!(runtime.credit_guild_goods(1, 5));
        let second = runtime.reconcile(&config, TRADING_START + 1, 101, &guilds);
        assert!(!second.changed);
        assert!(second.granted_stock.is_empty());
        assert_eq!(runtime.guild_goods(1), NORMAL_CAP + 5);
    }

    #[test]
    fn claim_reward_obligation_callback_success_failure_and_boundaries() {
        let mut runtime = EscortRuntime::new(0, 101, 0);
        let mut role = EscortRoleState::new(0, 101, 0);
        role.score_by_round.insert(1, 3_000);
        runtime.insert_role_state(11, role).unwrap();

        // Threshold boundary: exact 3000 reaches index 0; 2999 does not.
        let mut seen = Vec::new();
        let mut pay = |obligation: &RewardObligation| {
            seen.push(*obligation);
            true
        };
        let low = runtime.claim_award(
            11,
            1,
            &TerritoryWarsEscortGuildPlayerGetScoreAwardReq { award_index: 1 },
            &mut pay,
        );
        assert!(!low.accepted);
        assert_eq!(low.result, ERROR_PARAMETER);
        assert!(seen.is_empty());

        // Callback failure leaves runtime completely unchanged and does not consume the claim.
        let before = runtime.clone();
        let mut fail = |obligation: &RewardObligation| {
            assert_eq!(
                *obligation,
                RewardObligation {
                    role_id: 11,
                    round: 1,
                    award_index: 0,
                    award_group: REWARD_AWARD_GROUP,
                    score: 3_000,
                    threshold: 3_000,
                }
            );
            false
        };
        let failed = runtime.claim_award(
            11,
            1,
            &TerritoryWarsEscortGuildPlayerGetScoreAwardReq { award_index: 0 },
            &mut fail,
        );
        assert!(!failed.accepted);
        assert_eq!(failed.result, ERROR_UNKNOWN);
        assert_eq!(failed.award_states, vec![1, 0, 0, 0, 0]);
        assert_eq!(runtime, before);
        assert_refused_unchanged(&runtime, 0);

        // Retry succeeds, records the claim and returns updated score wire state.
        let accepted = runtime.claim_award(
            11,
            1,
            &TerritoryWarsEscortGuildPlayerGetScoreAwardReq { award_index: 0 },
            &mut |_| true,
        );
        assert!(accepted.accepted);
        assert_eq!(accepted.result, 0);
        assert_eq!(accepted.award_states, vec![2, 0, 0, 0, 0]);
        assert_eq!(accepted.to_proto().score, 3_000);
        assert!(runtime.role_state(11).unwrap().claimed(1, 0));

        // Duplicate claim refuses without invoking the callback.
        let mut invoked = false;
        let duplicate = runtime.claim_award(
            11,
            1,
            &TerritoryWarsEscortGuildPlayerGetScoreAwardReq { award_index: 0 },
            &mut |_| {
                invoked = true;
                true
            },
        );
        assert!(!duplicate.accepted);
        assert!(!invoked);
        assert_eq!(duplicate.award_states, vec![2, 0, 0, 0, 0]);

        // Out of range wire indices refuse without callback.
        for index in [-1, 5] {
            let mut invoked = false;
            let result = runtime.claim_award(
                11,
                1,
                &TerritoryWarsEscortGuildPlayerGetScoreAwardReq { award_index: index },
                &mut |_| {
                    invoked = true;
                    true
                },
            );
            assert!(!result.accepted);
            assert!(!invoked);
        }
        // Unknown role refuses.
        assert!(
            !runtime
                .claim_award(
                    999,
                    1,
                    &TerritoryWarsEscortGuildPlayerGetScoreAwardReq { award_index: 0 },
                    &mut |_| true,
                )
                .accepted
        );
    }

    fn assert_refused_unchanged(runtime: &EscortRuntime, index: i32) {
        assert!(!runtime.role_state(11).unwrap().claimed(1, index));
        assert_eq!(runtime.award_states(11, 1), vec![1, 0, 0, 0, 0]);
    }

    #[test]
    fn persistence_model_roundtrip_and_corrupt_state_fails_closed() {
        let (_root, config) = config();
        let maps = maps();
        let mut runtime = runtime_with_goods(20_000);
        let cart = start_normal(&mut runtime, &config, &maps, PLAY_START);
        assert_eq!(cart.result, 0);
        let attacker = actor(22, 200, START_SCENE, START_POS);
        let damaged = runtime.apply_cart_damage(
            &config,
            &attacker,
            cart.cart_id,
            START_POS,
            1_000,
            660,
            340,
            2_001,
        );
        assert_eq!(damaged.cargo_ids.len(), 1);
        let _ = runtime.claim_award(
            22,
            1,
            &TerritoryWarsEscortGuildPlayerGetScoreAwardReq { award_index: 0 },
            &mut |_| true,
        );

        let ledger_bytes = runtime.ledger().to_json().unwrap();
        let ledger_json: Value = serde_json::from_slice(&ledger_bytes).unwrap();
        assert!(ledger_json.get("NextCartId").is_some());
        assert!(ledger_json.get("Carts").is_some());
        assert!(ledger_json.get("ScoresByRound").is_some());
        let ledger = EscortLedger::from_json(&ledger_bytes).unwrap();
        assert_eq!(&ledger, runtime.ledger());
        let reloaded = EscortRuntime::from_ledger(ledger).unwrap();
        assert_eq!(reloaded.guild_goods(100), runtime.guild_goods(100));
        assert_eq!(reloaded.cart(cart.cart_id).unwrap().count, 9_600);
        assert_eq!(reloaded.guild_score(200, 1), 480);

        let role = runtime.role_state(22).unwrap().clone();
        let role_bytes = role.to_json().unwrap();
        let role_json: Value = serde_json::from_slice(&role_bytes).unwrap();
        assert!(role_json.get("ScoreByRound").is_some());
        assert!(role_json.get("ClaimedByRound").is_some());
        assert_eq!(EscortRoleState::from_json(&role_bytes).unwrap(), role);

        let snapshot_bytes = runtime.to_json().unwrap();
        let restored = EscortRuntime::from_json(&snapshot_bytes).unwrap();
        assert_eq!(restored, runtime);
        // Restored runtime continues from the persisted cart.
        let submitted = restored_continuation(&snapshot_bytes, &config, &maps);
        assert!(submitted.accepted);

        // Missing NextCartId/NextCargoId falls back to upstream's 1 via Default.
        let minimal: EscortLedger = serde_json::from_slice(b"{}").unwrap();
        assert_eq!(minimal.next_cart_id, 1);
        assert_eq!(minimal.next_cargo_id, 1);

        // Corrupt data fails closed with no silent defaulting.
        assert!(EscortLedger::from_json(b"{broken").is_err());
        let mut bad_goods = runtime.ledger().clone();
        bad_goods.goods.insert(100, -1);
        assert!(matches!(
            bad_goods.validate(),
            Err(EscortPersistError::Invalid(_))
        ));
        assert!(bad_goods.to_json().is_err());
        let mut bad_cart = runtime.ledger().clone();
        bad_cart.carts.get_mut(&cart.cart_id).unwrap().count = NORMAL_CAP + 1;
        assert!(bad_cart.validate().is_err());
        let mut bad_cargo = runtime.ledger().clone();
        bad_cargo.cargo.get_mut(&damaged.cargo_ids[0]).unwrap().id = CARGO_UID_BASE;
        assert!(bad_cargo.validate().is_err());
        let mut bad_role = role.clone();
        bad_role.claimed_by_round.entry(1).or_default().insert(5);
        assert!(bad_role.validate().is_err());
        assert!(EscortRoleState::from_json(br#"{"ScoreByRound":{"1":-1}}"#).is_err());
        let bad_ledger_bytes = serde_json::to_vec(&json!({
            "Goods": {"100": -1},
            "NextCartId": 1,
            "NextCargoId": 1
        }))
        .unwrap();
        assert!(EscortLedger::from_json(&bad_ledger_bytes).is_err());
    }

    fn restored_continuation(
        bytes: &[u8],
        config: &EscortConfig,
        maps: &BTreeMap<(i64, i64), [f32; 3]>,
    ) -> SubmitResult {
        let mut restored = EscortRuntime::from_json(bytes).unwrap();
        let cart_id = restored.ledger().carts.keys().next().copied().unwrap();
        restored.submit_cart(
            config,
            &terminal_actor(100),
            maps,
            &TerritoryWarsEscortSubmitReq {
                cart_id,
                point_id: TERMINAL_POINTS[0] as i32,
            },
            PLAY_START + 10,
        )
    }

    #[test]
    fn role_epoch_roundtrip_archives_scores_and_claims() {
        let mut role = EscortRoleState::new(100, 101, 0);
        role.score_by_round.insert(1, 3_000);
        role.claimed_by_round.entry(1).or_default().insert(0);
        assert!(role.align_epoch(100, 101, 1));
        assert_eq!(role.score(1), 0);
        assert!(!role.claimed(1, 0));
        assert!(role.archives.contains_key("100:101"));
        assert!(role.align_epoch(100, 101, 0));
        assert_eq!(role.score(1), 3_000);
        assert!(role.claimed(1, 0));
        assert!(!role.align_epoch(100, 101, 0));
    }

    #[test]
    fn message_dispatch_covers_stage_score_schedule_start_submit_and_replay() {
        let (_root, config) = config();
        let maps = maps();
        let mut runtime = runtime_with_goods(NORMAL_CAP);
        let player = start_actor(100);
        let mut no_claim = |_: &RewardObligation, _: &EscortRoleState| true;
        let mut no_cargo = |_: CargoPickupGrant, _: &EscortLedger| true;

        let stage = dispatch_escort_message(
            &mut runtime,
            &config,
            &player,
            &maps,
            PLAY_START,
            1,
            MSG_ESCORT_STAGE,
            &[],
            &mut no_claim,
            &mut no_cargo,
        )
        .unwrap()
        .unwrap();
        assert!(matches!(
            stage,
            EscortMessageResult::Stage(response)
                if response.stage == TerritoryWarsEscortStage::Playing as i32
        ));

        let score = dispatch_escort_message(
            &mut runtime,
            &config,
            &player,
            &maps,
            TRADING_START,
            1,
            MSG_ESCORT_SCORE,
            &[],
            &mut no_claim,
            &mut no_cargo,
        )
        .unwrap()
        .unwrap();
        assert!(matches!(
            score,
            EscortMessageResult::Score(response) if response.score == 0
        ));

        let schedule = TerritoryWarsEscortPlayTimeReq {
            start_day_seconds: 2_000,
        }
        .encode_to_vec();
        let scheduled = dispatch_escort_message(
            &mut runtime,
            &config,
            &player,
            &maps,
            TRADING_START,
            1,
            MSG_ESCORT_PLAY_TIME,
            &schedule,
            &mut no_claim,
            &mut no_cargo,
        )
        .unwrap()
        .unwrap();
        assert!(matches!(
            scheduled,
            EscortMessageResult::PlayTime(response) if response.result == 0
        ));

        let cart_request = TerritoryWarsEscortCartReq {
            cart_type: ESCORT_CART_NORMAL,
            point_id: START_POINT,
        }
        .encode_to_vec();
        let started = dispatch_escort_message(
            &mut runtime,
            &config,
            &player,
            &maps,
            PLAY_START,
            1,
            MSG_ESCORT_CART,
            &cart_request,
            &mut no_claim,
            &mut no_cargo,
        )
        .unwrap()
        .unwrap();
        let EscortMessageResult::Cart(started) = started else {
            panic!("cart result");
        };
        assert_eq!(started.result, 0);
        let cart_id = started.cart_id;

        let submit_request = TerritoryWarsEscortSubmitReq {
            cart_id,
            point_id: TERMINAL_POINTS[0] as i32,
        }
        .encode_to_vec();
        let submitted = dispatch_escort_message(
            &mut runtime,
            &config,
            &terminal_actor(100),
            &maps,
            PLAY_START + 1,
            1,
            MSG_ESCORT_SUBMIT,
            &submit_request,
            &mut no_claim,
            &mut no_cargo,
        )
        .unwrap()
        .unwrap();
        assert!(matches!(
            submitted,
            EscortMessageResult::Submit(response) if response.accepted
        ));
        let before = runtime.clone();
        let replay = dispatch_escort_message(
            &mut runtime,
            &config,
            &terminal_actor(100),
            &maps,
            PLAY_START + 2,
            1,
            MSG_ESCORT_SUBMIT,
            &submit_request,
            &mut no_claim,
            &mut no_cargo,
        )
        .unwrap()
        .unwrap();
        assert!(matches!(
            replay,
            EscortMessageResult::Submit(response)
                if response.refusal == Some(SubmitRefusal::CartMissing)
        ));
        assert_eq!(runtime, before);

        assert!(dispatch_escort_message(
            &mut runtime,
            &config,
            &player,
            &maps,
            PLAY_START,
            1,
            MSG_ESCORT_CART,
            &[0xff],
            &mut no_claim,
            &mut no_cargo,
        )
        .is_err());
        assert!(dispatch_escort_message(
            &mut runtime,
            &config,
            &player,
            &maps,
            PLAY_START,
            1,
            999_999,
            &[],
            &mut no_claim,
            &mut no_cargo,
        )
        .unwrap()
        .is_none());
    }

    #[test]
    fn cargo_pickup_checks_uid_interaction_guild_distance_expiry_and_replay() {
        let (_root, config) = config();
        let maps = maps();
        let mut runtime = runtime_with_goods(NORMAL_CAP);
        let cart = start_normal(&mut runtime, &config, &maps, PLAY_START);
        let attacker = actor(22, 200, START_SCENE, START_POS);
        let damaged = runtime.apply_cart_damage(
            &config,
            &attacker,
            cart.cart_id,
            START_POS,
            1_000,
            660,
            340,
            PLAY_START,
        );
        let cargo_id = damaged.cargo_ids[0];
        let cargo = runtime.ledger().cargo[&cargo_id].clone();
        let uid = cargo_uid(cargo_id).unwrap();
        assert!(is_cargo_uid(uid));
        assert_eq!(cargo_id_from_uid(uid), Some(cargo_id));
        assert!(!is_cargo_uid(CARGO_UID_BASE - 1));
        assert_eq!(cargo_id_from_uid(CARGO_UID_BASE), None);
        let request = NpcInteractionReq {
            npc_uid: uid,
            interaction_id: CARGO_INTERACTION_ID,
            ..Default::default()
        };

        let mut wrong_interaction = request;
        wrong_interaction.interaction_id += 1;
        let refused = runtime.collect_cargo(
            &config,
            &attacker,
            &wrong_interaction,
            PLAY_START,
            &mut |_, _| true,
        );
        assert_eq!(
            refused.refusal,
            Some(CargoPickupRefusal::InvalidInteraction)
        );

        let other = actor(33, 300, START_SCENE, [cargo.x, cargo.y, cargo.z]);
        let before = runtime.clone();
        let exclusive = runtime.collect_cargo(
            &config,
            &other,
            &request,
            cargo.free_after - 1,
            &mut |_, _| true,
        );
        assert_eq!(exclusive.refusal, Some(CargoPickupRefusal::GuildPermission));
        assert_eq!(runtime, before);

        let mut far = other.clone();
        far.position[0] += CARGO_PICKUP_RADIUS + 0.001;
        let too_far =
            runtime.collect_cargo(&config, &far, &request, cargo.free_after, &mut |_, _| true);
        assert_eq!(too_far.refusal, Some(CargoPickupRefusal::PointTooFar));
        assert_eq!(runtime, before);

        let mut boundary = other.clone();
        boundary.position[0] += CARGO_PICKUP_RADIUS;
        let failed = runtime.collect_cargo(
            &config,
            &boundary,
            &request,
            cargo.free_after,
            &mut |_, _| false,
        );
        assert_eq!(failed.refusal, Some(CargoPickupRefusal::RewardFailed));
        assert_eq!(runtime, before);

        let mut observed = None;
        let accepted = runtime.collect_cargo(
            &config,
            &boundary,
            &request,
            cargo.free_after,
            &mut |grant, staged| {
                assert!(staged.cargo[&cargo_id].picked);
                observed = Some(grant);
                true
            },
        );
        assert!(accepted.accepted);
        assert_eq!(
            observed,
            Some(CargoPickupGrant {
                role_id: 33,
                cargo_id,
                item_entry: CARGO_PACK_ITEM,
                count: 1,
            })
        );
        assert!(runtime.ledger().cargo[&cargo_id].picked);
        let replay = runtime.collect_cargo(
            &config,
            &boundary,
            &request,
            cargo.free_after,
            &mut |_, _| true,
        );
        assert_eq!(replay.refusal, Some(CargoPickupRefusal::CargoMissing));

        let expired =
            runtime.collect_cargo(&config, &boundary, &request, cargo.expires, &mut |_, _| {
                true
            });
        assert_eq!(expired.refusal, Some(CargoPickupRefusal::CargoMissing));

        let entity = cargo_entity(&cargo, 1234);
        assert_eq!(entity.uuid, uid as u64);
        assert_eq!(entity.entity_template_id, CARGO_NPC_TEMPLATE as u64);
        assert_eq!(entity.state, EntityState::Alive as i32);
        assert_eq!(
            entity.movement_info.unwrap().pos,
            Some(Vec3 {
                x: cargo.x,
                y: cargo.y,
                z: cargo.z,
            })
        );
    }

    #[test]
    fn cargo_aoi_and_cleanup_follow_pickup_expiry_and_stage_close() {
        let mut runtime = EscortRuntime::new(0, 101, 0);
        runtime.ledger.cargo.insert(
            7,
            EscortCargoState {
                id: 7,
                scene: START_SCENE,
                looter_guild: 200,
                x: 1.0,
                y: 2.0,
                z: 3.0,
                free_after: 100,
                expires: 200,
                picked: false,
            },
        );
        runtime.ledger.cargo.insert(
            8,
            EscortCargoState {
                id: 8,
                scene: 30_302,
                looter_guild: 200,
                x: 1.0,
                y: 2.0,
                z: 3.0,
                free_after: 100,
                expires: 200,
                picked: false,
            },
        );
        let visible = cargo_aoi_candidates(runtime.ledger(), START_SCENE, 150, true);
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].entity, aoi::Entity::Npc(cargo_uid(7).unwrap()));
        assert!(cargo_aoi_candidates(runtime.ledger(), START_SCENE, 150, false).is_empty());
        assert!(cargo_aoi_candidates(runtime.ledger(), START_SCENE, 200, true).is_empty());

        let current = BTreeSet::from([
            cargo_uid(7).unwrap(),
            cargo_uid(8).unwrap(),
            cargo_uid(9).unwrap(),
        ]);
        assert_eq!(
            cargo_actor_cleanup(&current, runtime.ledger(), 150, true),
            vec![cargo_uid(9).unwrap()]
        );
        assert!(cargo_actor_cleanup_for_viewer(
            &BTreeSet::from([cargo_uid(7).unwrap()]),
            runtime.ledger(),
            START_SCENE,
            0,
            150,
            true,
        )
        .is_empty());
        assert_eq!(
            cargo_actor_cleanup_for_viewer(
                &BTreeSet::from([cargo_uid(7).unwrap()]),
                runtime.ledger(),
                START_SCENE,
                1,
                150,
                true,
            ),
            vec![cargo_uid(7).unwrap()]
        );
        assert_eq!(
            cargo_actor_cleanup_for_viewer(
                &BTreeSet::from([cargo_uid(7).unwrap()]),
                runtime.ledger(),
                30_302,
                0,
                150,
                true,
            ),
            vec![cargo_uid(7).unwrap()]
        );
        runtime.ledger.cargo.get_mut(&7).unwrap().picked = true;
        assert_eq!(
            cargo_actor_cleanup(&current, runtime.ledger(), 150, true),
            vec![cargo_uid(7).unwrap(), cargo_uid(9).unwrap()]
        );
        assert_eq!(
            cargo_actor_cleanup(&current, runtime.ledger(), 150, false),
            vec![
                cargo_uid(7).unwrap(),
                cargo_uid(8).unwrap(),
                cargo_uid(9).unwrap()
            ]
        );
    }

    #[test]
    fn claim_message_commit_callback_failure_keeps_state_and_success_sees_marker() {
        let (_root, config) = config();
        let maps = maps();
        let mut runtime = EscortRuntime::new(0, 101, 0);
        let mut role = EscortRoleState::new(0, 101, 0);
        role.score_by_round.insert(1, 3_000);
        runtime.insert_role_state(11, role).unwrap();
        let request =
            TerritoryWarsEscortGuildPlayerGetScoreAwardReq { award_index: 0 }.encode_to_vec();
        let player = start_actor(100);
        let mut no_cargo = |_: CargoPickupGrant, _: &EscortLedger| true;

        let before = runtime.clone();
        let failed = dispatch_escort_message(
            &mut runtime,
            &config,
            &player,
            &maps,
            TRADING_START,
            1,
            MSG_ESCORT_CLAIM,
            &request,
            &mut |_, staged| {
                assert!(staged.claimed(1, 0));
                false
            },
            &mut no_cargo,
        )
        .unwrap()
        .unwrap();
        assert!(matches!(
            failed,
            EscortMessageResult::Claim(response) if !response.accepted
        ));
        assert_eq!(runtime, before);

        let accepted = dispatch_escort_message(
            &mut runtime,
            &config,
            &player,
            &maps,
            TRADING_START,
            1,
            MSG_ESCORT_CLAIM,
            &request,
            &mut |_, staged| staged.claimed(1, 0),
            &mut no_cargo,
        )
        .unwrap()
        .unwrap();
        assert!(matches!(
            accepted,
            EscortMessageResult::Claim(response) if response.accepted
        ));
        assert!(runtime.role_state(11).unwrap().claimed(1, 0));
    }

    #[test]
    fn cargo_interaction_dispatch_owns_only_reserved_uid_range() {
        let (_root, config) = config();
        let maps = maps();
        let mut runtime = EscortRuntime::new(0, 101, 0);
        let player = start_actor(100);
        let mut no_claim = |_: &RewardObligation, _: &EscortRoleState| true;
        let mut no_cargo = |_: CargoPickupGrant, _: &EscortLedger| true;
        let ordinary = NpcInteractionReq {
            npc_uid: 123,
            interaction_id: 8,
            ..Default::default()
        }
        .encode_to_vec();
        assert!(dispatch_escort_message(
            &mut runtime,
            &config,
            &player,
            &maps,
            PLAY_START,
            1,
            crate::npc::INTERACTION,
            &ordinary,
            &mut no_claim,
            &mut no_cargo,
        )
        .unwrap()
        .is_none());

        let reserved = NpcInteractionReq {
            npc_uid: cargo_uid(99).unwrap(),
            interaction_id: CARGO_INTERACTION_ID,
            ..Default::default()
        }
        .encode_to_vec();
        let handled = dispatch_escort_message(
            &mut runtime,
            &config,
            &player,
            &maps,
            PLAY_START,
            1,
            crate::npc::INTERACTION,
            &reserved,
            &mut no_claim,
            &mut no_cargo,
        )
        .unwrap()
        .unwrap();
        assert!(matches!(
            handled,
            EscortMessageResult::Cargo(response)
                if response.refusal == Some(CargoPickupRefusal::CargoMissing)
        ));
    }

    #[test]
    fn cart_actor_tracks_position_hp_damage_death_aoi_and_cleanup() {
        let (_root, config) = config();
        let maps = maps();
        let mut runtime = runtime_with_goods(NORMAL_CAP);
        let started = start_normal(&mut runtime, &config, &maps, PLAY_START);
        let cart = started.cart.unwrap();
        let mut cart_actor =
            EscortCartActor::spawn(&cart, 9001, 4_910_101, START_POS, 1_000, 1_000).unwrap();
        assert_eq!(cart_actor.entity(123).entity_template_id, 4_910_101_u64);
        assert_eq!(cart_actor.entity(123).property[1].data, 1_000);
        let before = cart_actor.position;
        assert!(!cart_actor.move_to([f32::NAN, 0.0, 0.0]));
        assert_eq!(cart_actor.position, before);
        assert!(cart_actor.move_to([11.0, 20.0, 30.0]));
        assert_eq!(cart_actor.aoi_candidate().unwrap().pos, [11.0, 20.0, 30.0]);

        let actors = BTreeMap::from([(cart_actor.uid, cart_actor.clone())]);
        assert_eq!(
            cart_aoi_candidates(&actors, runtime.ledger(), START_SCENE, 0, PLAY_START, true).len(),
            1
        );
        assert!(
            cart_aoi_candidates(&actors, runtime.ledger(), START_SCENE, 1, PLAY_START, true)
                .is_empty()
        );
        assert!(
            cart_aoi_candidates(&actors, runtime.ledger(), START_SCENE, 0, PLAY_START, false)
                .is_empty()
        );

        let attacker = actor(22, 200, START_SCENE, START_POS);
        let damaged =
            cart_actor.apply_damage(&mut runtime, &config, &attacker, 340, PLAY_START + 1);
        assert!(damaged.changed && damaged.tier_changed && !damaged.destroyed);
        assert_eq!(cart_actor.hp, 660);
        assert_eq!(cart_actor.hp_change().property[0].data, 660);
        assert_eq!(damaged.cargo_ids.len(), 1);
        assert_eq!(runtime.cart(cart.id).unwrap().current_hp, 660);

        let current = BTreeSet::from([cart_actor.uid]);
        assert!(cart_actor_cleanup_for_viewer(
            &current,
            &BTreeMap::from([(cart_actor.uid, cart_actor.clone())]),
            runtime.ledger(),
            START_SCENE,
            0,
            PLAY_START + 1,
            true,
        )
        .is_empty());
        assert_eq!(
            cart_actor_cleanup_for_viewer(
                &current,
                &BTreeMap::from([(cart_actor.uid, cart_actor.clone())]),
                runtime.ledger(),
                30_302,
                0,
                PLAY_START + 1,
                true,
            ),
            vec![cart_actor.uid]
        );

        let destroyed =
            cart_actor.apply_damage(&mut runtime, &config, &attacker, 660, PLAY_START + 2);
        assert!(destroyed.destroyed && cart_actor.dead);
        assert_eq!(cart_actor.state_change().state, EntityState::Dead as i32);
        assert!(cart_actor.aoi_candidate().is_none());
        assert!(runtime.cart(cart.id).is_none());
        assert_eq!(
            cart_actor_cleanup_for_viewer(
                &current,
                &BTreeMap::from([(cart_actor.uid, cart_actor.clone())]),
                runtime.ledger(),
                START_SCENE,
                0,
                PLAY_START + 2,
                true,
            ),
            vec![cart_actor.uid]
        );
        // A repeated lethal hit cannot score or drop again.
        let before = runtime.clone();
        let replay = cart_actor.apply_damage(&mut runtime, &config, &attacker, 660, PLAY_START + 3);
        assert!(!replay.changed);
        assert_eq!(runtime, before);
    }

    #[test]
    fn cart_damage_source_validation_and_hp_clamp_fail_closed() {
        let (_root, config) = config();
        let maps = maps();
        let mut runtime = runtime_with_goods(NORMAL_CAP);
        let started = start_normal(&mut runtime, &config, &maps, PLAY_START);
        let cart_id = started.cart_id;
        let attacker = actor(22, 200, START_SCENE, START_POS);
        let before = runtime.clone();

        let mut invalid = Vec::new();
        let mut no_role = attacker.clone();
        no_role.role_id = 0;
        invalid.push(no_role);
        let mut no_guild = attacker.clone();
        no_guild.guild_id = 0;
        invalid.push(no_guild);
        invalid.push(actor(23, 100, START_SCENE, START_POS));
        invalid.push(actor(23, 200, 30_302, START_POS));
        let mut wrong_line = attacker.clone();
        wrong_line.main_line = false;
        invalid.push(wrong_line);
        for source in invalid {
            let result = runtime.apply_cart_damage(
                &config,
                &source,
                cart_id,
                START_POS,
                1_000,
                0,
                1_000,
                PLAY_START + 1,
            );
            assert!(!result.changed);
            assert_eq!(runtime, before);
        }
        assert!(
            !runtime
                .apply_cart_damage(
                    &config,
                    &attacker,
                    cart_id,
                    [f32::NAN, 0.0, 0.0],
                    1_000,
                    0,
                    1_000,
                    PLAY_START + 1,
                )
                .changed
        );
        assert_eq!(runtime, before);
        assert!(
            !runtime
                .apply_cart_damage(
                    &config, &attacker, cart_id, START_POS, 1_000, 0, 1_000, PLAY_END,
                )
                .changed
        );
        assert_eq!(runtime, before);

        // The pure transition clamps authoritative post-hit HP to the valid
        // monster range instead of persisting an impossible value.
        let high = runtime.apply_cart_damage(
            &config,
            &attacker,
            cart_id,
            START_POS,
            1_000,
            2_000,
            1,
            PLAY_START + 1,
        );
        assert!(high.changed);
        assert_eq!(high.remaining_hp, 1_000);
        assert_eq!(runtime.cart(cart_id).unwrap().current_hp, 1_000);
        let low = runtime.apply_cart_damage(
            &config,
            &attacker,
            cart_id,
            START_POS,
            1_000,
            -1,
            1_000,
            PLAY_START + 2,
        );
        assert!(low.changed && low.destroyed);
        assert_eq!(low.remaining_hp, 0);
        assert!(runtime.cart(cart_id).is_none());
    }

    #[test]
    fn cart_damage_stage_is_pure_and_rejects_actor_ledger_mismatch() {
        let (_root, config) = config();
        let maps = maps();
        let mut runtime = runtime_with_goods(NORMAL_CAP);
        let started = start_normal(&mut runtime, &config, &maps, PLAY_START);
        let cart = started.cart.unwrap();
        let attacker = actor(22, 200, START_SCENE, START_POS);
        let mut cart_actor =
            EscortCartActor::spawn(&cart, 9003, 4_910_101, START_POS, 1_000, 900).unwrap();
        let before_runtime = runtime.clone();
        let before_actor = cart_actor.clone();
        let mismatch = cart_actor.stage_damage(&runtime, &config, &attacker, 100, PLAY_START + 1);
        assert_eq!(mismatch.result.result, ERROR_UNKNOWN);
        assert!(!mismatch.result.changed);
        assert_eq!(runtime, before_runtime);
        assert_eq!(cart_actor, before_actor);

        cart_actor.hp = 1_000;
        let staged = cart_actor.stage_damage(&runtime, &config, &attacker, 1_000, PLAY_START + 1);
        assert!(staged.result.changed && staged.result.destroyed);
        assert!(staged.actor.dead);
        assert!(staged.runtime.cart(cart.id).is_none());
        assert_eq!(runtime, before_runtime);
        assert_eq!(cart_actor.hp, 1_000);
        assert!(!cart_actor.dead);

        runtime = staged.runtime;
        cart_actor = staged.actor;
        let after_death = runtime.clone();
        let replay = cart_actor.stage_damage(&runtime, &config, &attacker, 1_000, PLAY_START + 2);
        assert!(!replay.result.changed);
        assert_eq!(runtime, after_death);
        assert_eq!(cart_actor.hp, 0);
        assert!(cart_actor.dead);
    }

    #[tokio::test]
    async fn cart_damage_commit_is_atomic_and_replay_safe() {
        let (_root, _data, db, _row) = reward_fixture().await;
        let (_config_root, config) = config();
        let maps = maps();
        let mut runtime = runtime_with_goods(NORMAL_CAP);
        let started = start_normal(&mut runtime, &config, &maps, PLAY_START);
        let cart = started.cart.unwrap();
        let cart_actor =
            EscortCartActor::spawn(&cart, 9004, 4_910_101, START_POS, 1_000, 1_000).unwrap();
        let attacker = actor(22, 200, START_SCENE, START_POS);
        let store = ro3_db::EscortStore::new(db.clone());
        let (ledger, roles) = encode_runtime_parts(&runtime).unwrap();
        store
            .save_snapshot(ledger, roles, Vec::new())
            .await
            .unwrap();
        let expected = runtime.clone();
        let staged = cart_actor.stage_damage(&runtime, &config, &attacker, 1_000, PLAY_START + 1);
        assert!(staged.result.destroyed);
        assert_eq!(runtime, expected);
        assert!(cart_actor.alive());

        db.write(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER fail_escort_damage BEFORE UPDATE ON territory_escort
                 BEGIN SELECT RAISE(FAIL, 'blocked escort damage'); END;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
        assert!(commit_escort_cart_damage(&db, &expected, &staged)
            .await
            .is_err());
        assert_eq!(
            store.load_ledger().await.unwrap().unwrap(),
            expected.ledger().to_json().unwrap()
        );
        assert!(store.load_role(attacker.role_id).await.unwrap().is_none());
        assert_eq!(runtime, expected);
        assert!(cart_actor.alive());

        db.write(|conn| {
            conn.execute_batch("DROP TRIGGER fail_escort_damage;")?;
            Ok(())
        })
        .await
        .unwrap();
        db.write(|conn| {
            conn.execute(
                "INSERT INTO territory_escort_role(role_id, state) VALUES(999, ?1)",
                [b"unexpected".as_slice()],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        assert!(!commit_escort_cart_damage(&db, &expected, &staged)
            .await
            .unwrap());
        db.write(|conn| {
            conn.execute("DELETE FROM territory_escort_role WHERE role_id = 999", [])?;
            Ok(())
        })
        .await
        .unwrap();
        assert!(commit_escort_cart_damage(&db, &expected, &staged)
            .await
            .unwrap());
        let restored = EscortRuntime::from_ledger(
            EscortLedger::from_json(&store.load_ledger().await.unwrap().unwrap()).unwrap(),
        )
        .unwrap();
        assert!(restored.cart(cart.id).is_none());
        assert_eq!(restored.ledger().cargo.len(), 3);
        assert_eq!(restored.guild_score(200, 1), 3_840);
        let scored = store.load_role(attacker.role_id).await.unwrap().unwrap();
        assert_eq!(
            EscortRoleState::from_json(&scored).unwrap().score_by_round[&1],
            3_840
        );

        // The same staged hit is a CAS replay, not a second debit/score.
        assert!(!commit_escort_cart_damage(&db, &expected, &staged)
            .await
            .unwrap());
        assert_eq!(
            store.load_ledger().await.unwrap().unwrap(),
            staged.runtime.ledger().to_json().unwrap()
        );
    }

    #[test]
    fn cart_actor_is_cleaned_up_after_submit_and_instance_close() {
        let (_root, config) = config();
        let maps = maps();
        let mut runtime = runtime_with_goods(NORMAL_CAP);
        let started = start_normal(&mut runtime, &config, &maps, PLAY_START);
        let cart = started.cart.unwrap();
        let cart_actor =
            EscortCartActor::spawn(&cart, 9002, 4_910_101, START_POS, 1_000, 1_000).unwrap();
        let actors = BTreeMap::from([(cart_actor.uid, cart_actor.clone())]);
        let current = BTreeSet::from([cart_actor.uid]);
        let submitted = runtime.submit_cart(
            &config,
            &terminal_actor(100),
            &maps,
            &TerritoryWarsEscortSubmitReq {
                cart_id: cart.id,
                point_id: TERMINAL_POINTS[0] as i32,
            },
            PLAY_START + 1,
        );
        assert!(submitted.accepted);
        assert_eq!(
            cart_actor_cleanup_for_viewer(
                &current,
                &actors,
                runtime.ledger(),
                START_SCENE,
                0,
                PLAY_START + 1,
                true,
            ),
            vec![cart_actor.uid]
        );
        assert_eq!(
            cart_actor_cleanup_for_viewer(
                &current,
                &actors,
                runtime.ledger(),
                START_SCENE,
                9,
                PLAY_START + 1,
                true,
            ),
            vec![cart_actor.uid]
        );
        let replay = runtime.submit_cart(
            &config,
            &terminal_actor(100),
            &maps,
            &TerritoryWarsEscortSubmitReq {
                cart_id: cart.id,
                point_id: TERMINAL_POINTS[0] as i32,
            },
            PLAY_START + 2,
        );
        assert_eq!(replay.refusal, Some(SubmitRefusal::CartMissing));
        assert_eq!(runtime.role_score(11, 1), 3_600);
    }

    fn cart_spec(cart: &EscortCartState) -> EscortCartActorSpec {
        EscortCartActorSpec {
            cart_id: cart.id,
            entity_template_id: 4_910_101,
            position: START_POS,
            max_hp: 1_000,
            hp: 1_000,
        }
    }

    fn second_cart(runtime: &mut EscortRuntime, first: &EscortCartState) -> EscortCartState {
        let mut cart = first.clone();
        cart.id = 2;
        cart.owner += 1;
        runtime.ledger.carts.insert(cart.id, cart.clone());
        cart
    }

    #[test]
    fn cart_actor_sync_is_idempotent_and_projects_position_hp_entities() {
        let (_root, config) = config();
        let maps = maps();
        let mut runtime = runtime_with_goods(NORMAL_CAP);
        let started = start_normal(&mut runtime, &config, &maps, PLAY_START);
        let cart = started.cart.unwrap();
        let spec = cart_spec(&cart);
        let mut actors = EscortCartActorSync::default();
        let mut allocations = 0;
        let spawned = actors
            .sync(
                runtime.ledger(),
                std::slice::from_ref(&spec),
                true,
                |cart_id| {
                    assert_eq!(cart_id, cart.id);
                    allocations += 1;
                    Some(9_001)
                },
            )
            .unwrap();
        assert_eq!(allocations, 1);
        assert_eq!(spawned.spawned.len(), 1);
        assert_eq!(spawned.spawned[0].uid, 9_001);

        let replay = actors
            .sync(runtime.ledger(), std::slice::from_ref(&spec), true, |_| {
                panic!("idempotent sync must not allocate a UID")
            })
            .unwrap();
        assert_eq!(replay, EscortCartSyncReport::default());

        let moved = EscortCartActorSpec {
            position: [11.0, 20.0, 30.0],
            hp: 660,
            ..spec
        };
        let changed = actors
            .sync(runtime.ledger(), &[moved], true, |_| None)
            .unwrap();
        assert!(changed.spawned.is_empty() && changed.removed.is_empty());
        assert_eq!(changed.updated.len(), 1);
        assert!(changed.updated[0].position_changed && changed.updated[0].hp_changed);
        let actor = actors.actor(cart.id).unwrap();
        assert_eq!(actor.uid, 9_001);
        assert_eq!(actor.hp, 660);
        assert_eq!(actor.hp_change().property[0].data, 660);
        let candidates = cart_aoi_candidates(
            actors.actors(),
            runtime.ledger(),
            START_SCENE,
            0,
            PLAY_START + 1,
            true,
        );
        let entities = actors.entities(&candidates, 123);
        assert_eq!(entities.len(), 1);
        assert_eq!(entities[0].uuid, 9_001);
        assert_eq!(
            entities[0]
                .movement_info
                .as_ref()
                .unwrap()
                .pos
                .as_ref()
                .unwrap()
                .x,
            11.0
        );
        assert_eq!(entities[0].property[1].data, 660);

        let before = actors.actors().clone();
        assert!(actors.update(cart.id, [12.0, 20.0, 30.0], 1_001).is_err());
        assert_eq!(actors.actors(), &before);
        let updated = actors.update(cart.id, [12.0, 20.0, 30.0], 500).unwrap();
        assert!(updated.position_changed && updated.hp_changed);
    }

    #[test]
    fn cart_actor_sync_removes_death_and_stage_closed_actors() {
        let (_root, config) = config();
        let maps = maps();
        let mut runtime = runtime_with_goods(NORMAL_CAP);
        let started = start_normal(&mut runtime, &config, &maps, PLAY_START);
        let cart = started.cart.unwrap();
        let spec = cart_spec(&cart);
        let mut actors = EscortCartActorSync::default();
        actors
            .sync(runtime.ledger(), std::slice::from_ref(&spec), true, |_| {
                Some(9_002)
            })
            .unwrap();

        let closed = actors.sync(runtime.ledger(), &[], false, |_| None).unwrap();
        assert_eq!(closed.removed, vec![9_002]);
        assert!(actors.actors().is_empty());
        // Reopening creates a fresh transient actor; durable cart state remains.
        actors
            .sync(runtime.ledger(), std::slice::from_ref(&spec), true, |_| {
                Some(9_003)
            })
            .unwrap();
        let attacker = actor(22, 200, START_SCENE, START_POS);
        let mut cart_actor = actors.actor(cart.id).unwrap().clone();
        let destroyed =
            cart_actor.apply_damage(&mut runtime, &config, &attacker, 1_000, PLAY_START + 1);
        assert!(destroyed.destroyed && runtime.cart(cart.id).is_none());
        let removed = actors
            .sync(runtime.ledger(), &[spec], true, |_| None)
            .unwrap();
        assert_eq!(removed.removed, vec![9_003]);
        assert!(actors.actors().is_empty());
        assert_eq!(
            actors.cleanup_viewer(
                &BTreeSet::from([9_003]),
                runtime.ledger(),
                START_SCENE,
                0,
                PLAY_START + 1,
                true,
            ),
            vec![9_003]
        );
    }

    #[test]
    fn cart_actor_viewer_cleanup_handles_map_and_instance_transitions() {
        let (_root, config) = config();
        let maps = maps();
        let mut runtime = runtime_with_goods(NORMAL_CAP);
        let started = start_normal(&mut runtime, &config, &maps, PLAY_START);
        let cart = started.cart.unwrap();
        let mut actors = EscortCartActorSync::default();
        actors
            .sync(runtime.ledger(), &[cart_spec(&cart)], true, |_| Some(9_004))
            .unwrap();
        let current = BTreeSet::from([9_004]);
        assert!(actors
            .cleanup_viewer(
                &current,
                runtime.ledger(),
                START_SCENE,
                0,
                PLAY_START + 1,
                true
            )
            .is_empty());
        assert_eq!(
            actors.cleanup_viewer(&current, runtime.ledger(), 30_302, 0, PLAY_START + 1, true),
            vec![9_004]
        );
        assert_eq!(
            actors.cleanup_viewer(
                &current,
                runtime.ledger(),
                START_SCENE,
                9,
                PLAY_START + 1,
                true
            ),
            vec![9_004]
        );
        assert_eq!(
            actors.cleanup_viewer(
                &current,
                runtime.ledger(),
                START_SCENE,
                0,
                PLAY_START + 1,
                false
            ),
            vec![9_004]
        );
        // Viewer cleanup must not destroy the shared actor.
        assert_eq!(actors.actors().len(), 1);
    }

    #[test]
    fn cart_actor_sync_uid_failures_are_atomic() {
        let (_root, config) = config();
        let maps = maps();
        let mut runtime = runtime_with_goods(NORMAL_CAP);
        let first = start_normal(&mut runtime, &config, &maps, PLAY_START)
            .cart
            .unwrap();
        let second = second_cart(&mut runtime, &first);
        let specs = [cart_spec(&first), cart_spec(&second)];
        let mut actors = EscortCartActorSync::default();

        let conflict = actors.sync(runtime.ledger(), &specs, true, |_| Some(9_005));
        assert!(matches!(
            conflict,
            Err(EscortCartSyncError::UidConflict {
                cart_id: 2,
                uid: 9_005
            })
        ));
        assert!(actors.actors().is_empty());

        let failed = actors.sync(runtime.ledger(), &specs, true, |cart_id| {
            (cart_id == first.id).then_some(9_006)
        });
        assert_eq!(failed, Err(EscortCartSyncError::UidAllocationFailed(2)));
        assert!(actors.actors().is_empty());

        let reserved = actors.sync(runtime.ledger(), &specs, true, |cart_id| {
            Some(if cart_id == first.id {
                9_007
            } else {
                CARGO_UID_BASE | 1
            })
        });
        assert!(matches!(
            reserved,
            Err(EscortCartSyncError::UidConflict { .. })
        ));
        assert!(actors.actors().is_empty());

        let missing = actors.sync(runtime.ledger(), &specs[..1], true, |_| Some(9_008));
        assert_eq!(missing, Err(EscortCartSyncError::MissingSpec(2)));
        assert!(actors.actors().is_empty());

        actors
            .sync(runtime.ledger(), &specs, true, |cart_id| {
                Some(if cart_id == first.id { 9_009 } else { 9_010 })
            })
            .unwrap();
        let before = actors.actors().clone();
        let mut third = second.clone();
        third.id = 3;
        third.owner += 1;
        runtime.ledger.carts.insert(third.id, third.clone());
        let specs = [cart_spec(&first), cart_spec(&second), cart_spec(&third)];
        let existing_conflict = actors.sync(runtime.ledger(), &specs, true, |_| Some(9_009));
        assert!(matches!(
            existing_conflict,
            Err(EscortCartSyncError::UidConflict {
                cart_id: 3,
                uid: 9_009
            })
        ));
        assert_eq!(actors.actors(), &before);
    }

    fn reward_role(row: crate::RoleRow) -> RoleInWorld {
        RoleInWorld {
            row,
            scene: START_SCENE,
            scene_generation: 1,
            instance_id: 0,
            pos: START_POS,
            face: 0.0,
            scene_loading: false,
            scene_loading_deadline_ms: 0,
            scene_recovery_required: false,
            checkpoint: crate::Checkpoint {
                id: 11,
                revision: 0,
                scene: START_SCENE,
                pos: START_POS,
                face: 0.0,
            },
            dirty: false,
            last_save: std::time::Instant::now(),
            retry_after: None,
            properties: Vec::new(),
            speed_cm: 300,
            allowance: crate::walk::WalkAllowance::default(),
            walk_hold_until_ms: 0,
            walk_hold_cast_id: 0,
            hp: 100,
            sp: 0,
            dead: false,
            revive_deadline_ms: 0,
            next_swing_ms: 0,
            skill_cds: Default::default(),
            skill_cd_starts: Default::default(),
            skill_mode_cds: Default::default(),
            skill_mode_cd_starts: Default::default(),
            skills: Default::default(),
            skills_raw: None,
            stat_plans: Default::default(),
            auto_decompose: Default::default(),
            equip_levels: Default::default(),
            card_plans: Default::default(),
            talents: Default::default(),
            talent_attributes: Vec::new(),
            new_activity: Default::default(),
            new_activity_raw: None,
            daily_activity: Default::default(),
            daily_epoch: 0,
            weekly_epoch: 0,
            stage_rewards: Default::default(),
            growth_class: Default::default(),
            power: crate::PowerSnapshot {
                current: crate::power_unit(0),
                history: crate::power_unit(0),
                package: Default::default(),
            },
            mvp_info: Default::default(),
            items: Vec::new(),
            currency: Vec::new(),
            item_use_times: Default::default(),
            shop: Default::default(),
            task_book: None,
            item_cds: Default::default(),
            item_group_cds: Default::default(),
            buffs: Vec::new(),
            control: Default::default(),
        }
    }

    async fn reward_fixture() -> (TestRoot, GameData, Arc<ro3_db::Db>, crate::RoleRow) {
        let mut tables = base_tables();
        tables["ItemConfig"] = json!({
            "1258002": {"_iType": 2, "_iStackLimit": 99},
            "7": {"_iType": 2, "_iStackLimit": 99}
        });
        tables["BackpackConfig"] = json!({"1": {"_iTabContent": [2], "_iTabCapacity": 10}});
        tables["MultiverseGroupConfig"] = json!({"1001": {"_iType": 0, "_iValue_default": 901}});
        tables["AwardConfig"] = json!({"901": [{"_kAward": [[7, 2, 0]]}]});
        let (root, data) = load(tables);
        let db =
            Arc::new(ro3_db::Db::open(ro3_db::DbConfig::new(root.0.join("escort.db"))).unwrap());
        db.write(|conn| {
            conn.execute_batch(ro3_db::TERRITORY_ESCORT_SCHEMA_SQL)?;
            Ok(())
        })
        .await
        .unwrap();
        let roles = crate::RoleStore::new(db.clone(), 6);
        let row = roles
            .create(crate::NewRole {
                account: "escort-reward",
                area: 1,
                name: "EscortReward",
                sex: 1,
                career: 1_000,
                hair: 1,
                spawn: crate::Spawn::default(),
            })
            .await
            .unwrap();
        (root, data, db, row)
    }

    #[tokio::test]
    async fn cargo_reward_resolution_and_commit_roll_back_then_pay_once() {
        let (_root, data, db, row) = reward_fixture().await;
        let role = reward_role(row);
        let grant = CargoPickupGrant {
            role_id: role.row.id,
            cargo_id: 7,
            item_entry: CARGO_PACK_ITEM,
            count: 1,
        };
        let reward = resolve_cargo_reward(&data, &role, grant).unwrap();
        assert_eq!(reward.items.len(), 1);
        assert_eq!(reward.items[0].entry, CARGO_PACK_ITEM);
        assert_eq!(reward.items[0].stack, 1);

        let mut expected = EscortRuntime::new(0, 101, 0);
        expected.ledger.cargo.insert(
            7,
            EscortCargoState {
                id: 7,
                scene: START_SCENE,
                looter_guild: 100,
                x: 1.0,
                y: 2.0,
                z: 3.0,
                free_after: 0,
                expires: 10_000,
                picked: false,
            },
        );
        let store = ro3_db::EscortStore::new(db.clone());
        let (ledger, roles) = encode_runtime_parts(&expected).unwrap();
        store
            .save_snapshot(ledger, roles, Vec::new())
            .await
            .unwrap();
        let mut next = expected.clone();
        next.ledger.cargo.get_mut(&7).unwrap().picked = true;

        db.write(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER fail_escort_cargo BEFORE UPDATE ON territory_escort
                 BEGIN SELECT RAISE(FAIL, 'blocked escort cargo'); END;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let roles = crate::RoleStore::new(db.clone(), 6);
        assert!(
            commit_escort_reward(&roles, grant.role_id, &reward, &expected, &next)
                .await
                .is_err()
        );
        assert_eq!(
            store.load_ledger().await.unwrap().unwrap(),
            expected.ledger().to_json().unwrap()
        );
        let bag: i64 = db
            .read(move |conn| {
                let count = conn.query_row(
                    "SELECT COUNT(*) FROM item WHERE role_id = ?1",
                    [grant.role_id],
                    |row| row.get(0),
                )?;
                Ok(count)
            })
            .await
            .unwrap();
        assert_eq!(bag, 0);

        db.write(|conn| {
            conn.execute_batch("DROP TRIGGER fail_escort_cargo;")?;
            Ok(())
        })
        .await
        .unwrap();
        assert!(
            commit_escort_reward(&roles, grant.role_id, &reward, &expected, &next)
                .await
                .unwrap()
        );
        let restored = EscortRuntime::from_ledger(
            EscortLedger::from_json(&store.load_ledger().await.unwrap().unwrap()).unwrap(),
        )
        .unwrap();
        assert!(restored.ledger().cargo[&7].picked);
        let bag: i64 = db
            .read(move |conn| {
                let count = conn.query_row(
                    "SELECT COUNT(*) FROM item WHERE role_id = ?1",
                    [grant.role_id],
                    |row| row.get(0),
                )?;
                Ok(count)
            })
            .await
            .unwrap();
        assert_eq!(bag, 1);
        // Same staged submission retried after commit is a CAS replay, not a second grant.
        assert!(
            !commit_escort_reward(&roles, grant.role_id, &reward, &expected, &next)
                .await
                .unwrap()
        );
        let bag: i64 = db
            .read(move |conn| {
                let count = conn.query_row(
                    "SELECT COUNT(*) FROM item WHERE role_id = ?1",
                    [grant.role_id],
                    |row| row.get(0),
                )?;
                Ok(count)
            })
            .await
            .unwrap();
        assert_eq!(bag, 1);
    }

    #[tokio::test]
    async fn claim_reward_commit_rolls_back_marker_and_rejects_replay() {
        let (_root, data, db, row) = reward_fixture().await;
        let role = reward_role(row.clone());
        let mut expected = EscortRuntime::new(0, 101, 0);
        let mut state = EscortRoleState::new(0, 101, 0);
        state.score_by_round.insert(1, 3_000);
        expected.insert_role_state(row.id, state).unwrap();
        let store = ro3_db::EscortStore::new(db.clone());
        let (ledger, roles) = encode_runtime_parts(&expected).unwrap();
        store
            .save_snapshot(ledger, roles, Vec::new())
            .await
            .unwrap();
        let mut next = expected.clone();
        assert!(
            next.claim_award(
                row.id,
                1,
                &TerritoryWarsEscortGuildPlayerGetScoreAwardReq { award_index: 0 },
                &mut |_| true,
            )
            .accepted
        );
        let reward = resolve_claim_reward(
            &data,
            &role,
            &RewardObligation {
                role_id: row.id,
                round: 1,
                award_index: 0,
                award_group: REWARD_AWARD_GROUP,
                score: 3_000,
                threshold: 3_000,
            },
            1,
        )
        .unwrap();
        assert_eq!(reward.items.len(), 1);
        assert_eq!(reward.items[0].entry, 7);
        assert_eq!(reward.items[0].stack, 2);
        db.write(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER fail_escort_claim BEFORE UPDATE ON territory_escort_role
                 BEGIN SELECT RAISE(FAIL, 'blocked escort claim'); END;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let roles = crate::RoleStore::new(db, 6);
        assert!(
            commit_escort_reward(&roles, row.id, &reward, &expected, &next)
                .await
                .is_err()
        );
        let persisted: Vec<u8> = store.load_role(row.id).await.unwrap().unwrap();
        assert_eq!(
            persisted,
            expected.role_state(row.id).unwrap().to_json().unwrap()
        );
        let exp: i64 = roles
            .db()
            .read(move |conn| {
                let exp =
                    conn.query_row("SELECT exp FROM role WHERE id = ?1", [row.id], |row| {
                        row.get(0)
                    })?;
                Ok(exp)
            })
            .await
            .unwrap();
        assert_eq!(exp, row.exp);

        roles
            .db()
            .write(|conn| {
                conn.execute_batch("DROP TRIGGER fail_escort_claim;")?;
                Ok(())
            })
            .await
            .unwrap();
        assert!(
            commit_escort_reward(&roles, row.id, &reward, &expected, &next)
                .await
                .unwrap()
        );
        assert!(
            !commit_escort_reward(&roles, row.id, &reward, &expected, &next)
                .await
                .unwrap()
        );
        let persisted: Vec<u8> = store.load_role(row.id).await.unwrap().unwrap();
        assert!(EscortRoleState::from_json(&persisted)
            .unwrap()
            .claimed(1, 0));
        let exp: i64 = roles
            .db()
            .read(move |conn| {
                let exp =
                    conn.query_row("SELECT exp FROM role WHERE id = ?1", [row.id], |row| {
                        row.get(0)
                    })?;
                Ok(exp)
            })
            .await
            .unwrap();
        assert_eq!(exp, reward.exp);
        let bag: i64 = roles
            .db()
            .read(move |conn| {
                let count = conn.query_row(
                    "SELECT COUNT(*) FROM item WHERE role_id = ?1",
                    [row.id],
                    |row| row.get(0),
                )?;
                Ok(count)
            })
            .await
            .unwrap();
        assert_eq!(bag, 1);
    }

    #[test]
    fn runtime_hydration_guard_is_transient_and_serialization_marks_loaded() {
        let mut runtime = EscortRuntime::default();
        assert!(runtime.needs_hydration());
        runtime.mark_hydrated();
        assert!(!runtime.needs_hydration());
        let restored = EscortRuntime::from_json(&runtime.to_json().unwrap()).unwrap();
        assert!(!restored.needs_hydration());
        assert_eq!(restored, runtime);
    }
}

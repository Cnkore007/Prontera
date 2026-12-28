//! The single-threaded game loop and its role/session state.
#![allow(clippy::needless_update, clippy::unnecessary_get_then_check)]
//!
//! Every mutable piece of world state lives on one thread. Gates enqueue work and
//! await its completion, so a connection's messages stay in order and no gameplay
//! structure needs a lock. Database writes are awaited before the reply is built
//! (commit-before-reply), so a client can never observe state a crash would lose.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
#[cfg(test)]
use std::time::{SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use prost::Message;
use rand::seq::SliceRandom;
use rand::Rng;
use rmpv::Value;
use ro3_data::nav::NavGrid;
use ro3_data::progress::{Progress, MAX_STAT};
use ro3_data::stats::{attr, player_sheet_with_split, StatSheet, DEFAULT_SPEED, SELF_PROPERTIES};
use ro3_data::{MonsterTemplate, SpawnPoint, WorldData};
use ro3_db::{
    DbError, DungeonSettlementPayload, GuildLeagueStore, GuildStore, ItemRow, NewRole, PartyMember,
    PartyRow, PartyStore, PrivateChatStore, RoleRow, RoleStore, Spawn, TerritoryStore,
};
use ro3_micro::{GateAuthRegistry, MailService};
use ro3_net::ChannelHandle;
use ro3_proto::phonest::{ChannelEntityInfo, DisconnectClientInfo, EntityMessage};
use ro3_proto::romsg::item_use_param_info::Var as ItemUseParam;
use ro3_proto::romsg::{
    db_equip_info_increment, db_items_info_increment, entity_base, AccountLoginCreateRoleReq,
    AccountLoginCreateRoleResp, AccountLoginSelectRoleReq, AccountLoginSelectRoleResp, AllProperty,
    AllocateAttrPointReq, AllocateAttrPointRsp, AoIBuffInfo, AoIProperty, AoIViewChangeData,
    AoiAttrChange, AoiObjForbidInfo, AoiObjStaggerInfo, AoiObjStateInfo, ApiErrorMsg,
    ArrangeItemReq, ArrangeItemRes, AutoDecomposeSetting, BaseAttrInfo, BaseAttrInfoIncrement,
    BatchBuyCommodityReq, BroadCastMemberLeave, BroadCastNewMemberEnter, BuffInfo,
    BuffRemoveNotify, BuffUpdateNotify, BuyCommodityReq, CancelMatchNotify, CancelMatchReq,
    CancelMatchResp, CardLevelUpReq, CardLevelUpResp, CardStarUpReq, CardStarUpResp,
    CardSwitchPlanReq, CardSwitchPlanResp, CastSkillReq, CastSkillRsp, ChangeFaceReq,
    ChangeViewCfgReq, ChangeViewCfgResp, ClaimFirstPassAwardReq, ClaimFirstPassAwardResp,
    ClaimMailReq, ClaimMailRsp, ClientEnterRes, ClientRemoveBuffReq, ClientRemoveBuffRsp,
    ClimTowerInfoReq, ClimTowerStartReq, ClimTowerStartRes, ClimbTowerClaimFirstPassRewardReq,
    ClimbTowerClaimFirstPassRewardRes, ClimbTowerFirstPassData, CommonActivityReq, CommonBigMask,
    CustomData, DamageHitResult, DamageInfo, DbDailyActivityInfo, DbEquipInfoIncrement,
    DbEquipPlan, DbGrowthClassInfo, DbItemsInfo, DbItemsInfoIncrement, DbNewActivityInfo,
    DbPackInfo, DbSeasonTalent, DbSettingInfo, DbSettingInfoIncrement, DbSkillData,
    DbStageRewardInfo, DbStorageHoleInfo, DungeonBaseInfoNotify, DungeonEventNotify,
    DungeonResNotify, DungeonVar, ELeaveType, EPlayerLifeStatus, EnchantReq, EnchantResp,
    EnterDungeonReq, EnterDungeonRsp, EntityBase, EntityFaceToAll, EntityNameBoard,
    EntityReliveAck, EntityReliveReq, EntitySelf, EntityState, EquipAppraiseReq, EquipAppraiseResp,
    EquipChangePlanNameReq, EquipChangePlanNameResp, EquipCraftReq, EquipCraftResp,
    EquipItemOprReq, EquipItemOprResp, EquipSwitchPlanReq, EquipSwitchPlanResp,
    EquipmentCardInsertReq, EquipmentCardInsertResp, EquipmentCardRemoveReq,
    EquipmentCardRemoveResp, EquipmentCardTransferReq, EquipmentCardTransferResp, FailMatchNtf,
    FunctionOpenInfoIncrement, GetRewardNotify, GrowthClassGetRankRewardReq,
    GrowthClassGetRankRewardRsp, InviteIntoTeamReq, InviteIntoTeamResp, InviteeResp,
    InviteeRespResp, ItemAttrValue, ItemAutoDecomposeSettingReq, ItemAutoDecomposeSettingResp,
    ItemAutoDecomposeTipsNtf, ItemBaseInfo, ItemCdInfo, ItemCombineReq, ItemCombineResp,
    ItemDecomposeReq, ItemDecomposeResp, ItemLockDecomposeReq, ItemLockDecomposeResp, ItemUseReq,
    ItemUseResp, ItemsCdNotify, LeaveDungeonReq, LeaveDungeonRsp, LeaveTeamReq, LeaveTeamResp,
    LogoutResp, MatchData, MatchReadyNotify, MatchReadyReminderNotify, MatchReadyReminderReq,
    MatchReadyReminderResp, MatchReadyReq, MatchReadyResp, MatchReadyStatus, MatchRoleReadyInfo,
    MovementChangeNtf, MovementInfo, MovementTransitionType, MovementType, MovementWalk,
    MultiDungeonSetJobPositionGuideFlagReq, MultiDungeonSetJobPositionGuideFlagResp,
    MultiDungeonSetJobPositionReq, MultiDungeonSetJobPositionResp, MvpAwardNumReq, MvpAwardNumRsp,
    MvpBriefInfo, MvpBriefInfoReq, MvpBriefInfoRsp, MvpDeadNotify, MvpPlayerAwardItem,
    MvpPlayerInfo, MvpResultNtf, MvpState, NameBoardListNotify, NewActivityGetRewardCommonReq,
    NewActivityGetRewardCommonResp, NotifyInvitee, NpcInteractionReq, NpcInteractionRsp,
    OnePropertyChange, PlanAttrPointChangeReq, PlanAttrPointChangeResq, PlanAttrPointNameChangeReq,
    PlanAttrPointNameChangeResq, PlanBaseProperty, PlayerAssetReq, PlayerAssetResp,
    PlayerChangePowerNtf, PlayerLifeStatusNotify, PlayerPowerPackage, PlayerPowerPackageNtf,
    PlayerTransformJobReq, PlayerTransformJobResp, Pong, PowerUnit, PreSwitchRoleResp, Property,
    QueryClimbTowerFirstPassRangeReq, QueryClimbTowerFirstPassRangeResp, QueryCurrentNpcReq,
    QueryCurrentNpcResp, RefineEquipmentReq, RefineEquipmentRsp, RefineItemHelperStruct,
    ResetAttrPointReq, ResetAttrPointResp, RoleAssets, RoleBaseInfo, RoleBaseInfoIncrement,
    SaveSettingReq, SaveSettingResp, SceneLoadedReq, SceneLoadedResp, SeasonTalentSetCurPlanReq,
    SeasonTalentSetCurPlanResp, SeasonTalentSetPlanNameReq, SeasonTalentSetPlanNameResp,
    SeasonTalentUpgradeReq, SeasonTalentUpgradeResp, SelfInfoEndFrameNotify, ServerBasicInfo,
    SetClimTowerPetsReq, SetClimTowerPetsRes, SkillCdInfo, SkillCdNotify, SkillEffectDisplayNotify,
    SkillEndNotify, SkillHitInfo, SkillInterruptedInfo, SkillStartMoveNotify, StageRewardGainReq,
    StageRewardGainResp, StartMatchNotify, StartMatchReq, StartMatchResp, StorageholeChangeNameReq,
    StorageholeChangeNameResp, StrengthenEquipmentReq, StrengthenEquipmentRsp, SwitchSceneLineResp,
    SwitchSceneReasonType, SwitchSceneSourceType, SyncClientPlayerReviveInfoNtf, TaskInfo,
    TeamCreateReq, TeamCreateResp, TeamMemberBattleInfo, TeamMemberBattleInfoChangeRes,
    TeamMemberDetailInfo, TeamMemberOnlineState, TeamOperateNotify, TeamOperateReq,
    TeamOperateResp, TeamOperationType, TeamSetFlagReq, TeamSetFlagResp, TeamType, UseInSkillInfo,
    UserLoginReconnectRsp, Vec3, WalkReq, WatchState,
};
use ro3_proto::romsg::{item_attr_value::Val as ItemAttrVal, EnchantAttr};
#[cfg(test)]
use ro3_proto::romsg::{
    AoIInfoTotal, Change3CNtf, ChangeVehicleSeatReq, ChangeVehicleSeatRes, InteractChangeNtf,
    SyncVehicleReq, UseInteractActionReq, UseInteractActionRes,
};
use ro3_proto::romsg::{ImsdkUserSigRsp, JoinChatChannelReq, JoinChatChannelRsp};
use scripted::{dispatch_atomic, MechanicsEffect};
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, info, warn};

pub mod activities;
pub mod adventure_group;
mod aoi;
pub mod appearance;
pub mod assets;
pub mod awards;
pub mod boss_skills;
mod buff_runtime;
pub mod cards;
pub mod casual_battle;
pub mod character_growth;
#[cfg(test)]
mod character_tests;
pub mod chat;
pub mod clock;
mod combat_helpers;
mod combat_runtime;
pub mod craft;
mod dungeon_runtime;
mod dungeon_specials;
mod dungeon_specials_runtime;
pub mod dungeons;
pub mod enchant;
pub mod gate;
pub mod gathering;
pub mod guild_campfire;
pub mod guild_caravan;
pub mod guild_challenge;
mod guild_challenge_auction;
mod guild_challenge_chaos_court;
pub mod guild_challenge_combat;
mod guild_challenge_melody;
mod guild_challenge_melody_bullets;
mod guild_challenge_melody_staff;
mod guild_challenge_melody_units;
mod guild_challenge_story;
#[cfg(test)]
mod guild_challenge_tests;
mod guild_challenge_whale;
mod guild_challenge_whale_back;
mod guild_challenge_whale_cannons;
pub mod guild_home;
pub mod guild_league;
pub mod guild_market;
pub mod guilds;
mod inventory_helpers;
pub mod item_use;
pub mod jobs;
pub mod league;
pub mod life_forge;
pub mod life_jobs;
pub mod life_titles;
pub mod market;
pub mod msg_id;
pub mod mvp;
pub mod npc;
pub mod party;
pub(crate) mod persistence;
pub mod progression;
mod raid_trials;
pub mod reconnect;
#[cfg(test)]
mod reconnect_tests;
mod reward_items;
pub mod rewards;
pub mod rift;
mod role_inventory;
mod role_progression;
pub mod router;
mod scene_aoi;
pub mod scripted;
mod scripted_cannons;
mod scripted_companions;
mod scripted_rides;
#[cfg(test)]
mod scripted_seek_tests;
mod session_lifecycle;
pub mod shop;
pub mod skills;
pub mod survivor;
pub mod talents;
pub mod tasks;
pub mod tavern;
pub mod territory;
pub mod territory_escort;
pub mod territory_season;
pub mod timed_battle;
mod tower_pets;
pub mod walk;
pub mod war_machines;
pub mod war_projectiles;
pub mod war_vehicles;
pub mod wild_afk;
mod world_dispatch;
mod world_tick;

pub use gate::{spawn_game_gate, GameConnectionHandler, GameGateState};
pub use walk::{WalkCheck, WalkRefusal};

pub(crate) use combat_helpers::{
    add_buff, add_skill_buff, advance_walk, attacker_stats, buff_attributes, buff_breaks_on_damage,
    buff_tuples, chant_ms, control_decay_duration, damage_branch, defender_stats, distance_xz,
    element_factor, engage, equip_wear_error, equipment_plan_placements, equipment_rating,
    facing_angle, facing_offset, forbidden_mask, halo_rule, heal_amount, healing_bonus,
    hostile_buff_roll, hostile_tuples, impact_offset, incoming_player_buff_duration, inside_area,
    item_base_info, item_part, kings_grace_piles, live_shield, modified_healing_amount,
    modified_sp_cost, monster_combat, monster_combat_hit_damage, monster_entity, monster_hp_change,
    monster_stat_sheet, monster_state_change, monster_stop, movement_at, movement_change,
    msgpack_value, next_bag_sort, npc_entity, out_of_leash, periodic_damage_amount, periodic_due,
    periodic_heal_amount, periodic_rule, player_periodic_source, player_properties,
    player_skill_ms, property_change, property_value, resists_displacement, row_clears_on_scene,
    rpc_message, save_setting_payload, select_friendly_recipients, select_halo_targets,
    self_entity, set_or_add_property, set_property, settings_sync, shield_amount,
    shield_attribute_amount, shield_physical_only, skill_cost, stacks_every_tick, strike_damage,
    tick_monster_with_companion, unit_control, unit_resists_control, wire_buff, BuffChange,
    BuffPlacement, HitRolls, HitSkill, MonsterAction, SwingAction,
};
#[cfg(test)]
pub(crate) use combat_helpers::{
    cooked_food_attribute_with_rng, fight, looks_around, monster_hit_damage, nearest_target, roam,
    shield_buff, stacked_shield, tag_factor, tick_monster, walk_to,
};
pub(crate) use inventory_helpers::{
    appraise_equipment, auto_decompose_award, award_box_progress, base_attr_increment, base_info,
    combine_exchange, compute_power, config_pack, decompose_exchange, dual_wields,
    encode_power_record, equip_grids, equip_increment, equipment_and_card_attributes,
    equipment_progression_attributes, function_condition, function_increment, function_open,
    function_task_book, grant_items, initialize_equip_plans, item_box_grants, item_cd_group,
    item_cooldowns, item_effects, item_use_check, items_increment_with_use_times,
    load_equip_levels, load_stat_plans, lock_decompose_protection, pay_exchange_costs,
    pick_dungeon_groups, plan_values, power_total, prune_equipment_plans, record_worn, refine_plan,
    resonance_row, role_base_info_increment, roll_equipment_attributes, set_plan_values, sort_pack,
    strengthen_plan, validate_auto_decompose_setting,
};
#[cfg(test)]
pub(crate) use inventory_helpers::{
    equipment_attributes, equipment_plan_power, items_increment, power_unit, server_open_day,
    stat_point_power,
};

#[cfg(test)]
use session_lifecycle::resync_fallback_deadline;
use session_lifecycle::run_loop;

/// The hair appearance slot in `RoleBaseInfo.appearances` (client `RoleProto.HairSlot`).
pub const HAIR_SLOT: i32 = 7;

/// Novice career; role creation always starts at it.
pub const NOVICE_CAREER: i32 = 1000;

/// `ErrorCodes.Parameter`.
pub const ERROR_PARAMETER: i32 = 82;
/// `ErrorCodes.SceneMissing`: a 30005 that does not belong to the current pending load.
pub const ERROR_SCENE_MISSING: i32 = 266;
pub const ERROR_NOT_IN_GUILD: i32 = 462;
/// `ErrorCodes.NotInGuild`: also used to refuse unauthorized party channel joins.
pub const NOT_IN_GUILD: i32 = ERROR_NOT_IN_GUILD;
/// `ErrorCodes.Unknown`: persistence failed after staging an economic change.
pub const ERROR_UNKNOWN: i32 = 24;
pub const ERROR_REWARD_CLAIMED: i32 = 2062;
pub const ERROR_ITEM_USE_PARAMETER: i32 = 155;

/// `ErrorCodes.StatPointsShort`: the allocation costs more than the role has earned.
pub const ERROR_STAT_POINTS_SHORT: i32 = 200;

/// `ErrorCodes.FeatureUnavailable`: the request names something this server does not do yet.
pub const ERROR_FEATURE_UNAVAILABLE: i32 = 28;
/// `ErrorCodes.ItemMissing`/`ItemNoConfig`/`ItemsShort`/`Cooldown`.
pub const ERROR_ITEM_MISSING: i32 = 150;
pub const ERROR_ITEM_NO_CONFIG: i32 = 151;
pub const ERROR_ITEMS_SHORT: i32 = 154;
pub const ERROR_COOLDOWN: i32 = 161;
/// `ErrorCodes.LevelNeed`/`JobNeed`/`SexNeed` for an item's use requirements.
pub const ERROR_LEVEL_NEED: i32 = 172;
pub const ERROR_JOB_NEED: i32 = 173;
pub const ERROR_SEX_NEED: i32 = 174;
/// `ErrorCodes.ItemCannotBeUsed`/`ItemUseForbidden`/`UseWhileDead`.
pub const ERROR_ITEM_CANNOT_BE_USED: i32 = 179;
pub const ERROR_ITEM_USE_FORBIDDEN: i32 = 180;
pub const ERROR_USE_WHILE_DEAD: i32 = 181;
pub const ERROR_NOTHING_TO_DECOMPOSE: i32 = 193;
pub const ERROR_DECOMPOSE_TAB_MISSING: i32 = 183;
pub const ERROR_ITEM_LOCKED: i32 = 3357;
pub const ERROR_CANNOT_DECOMPOSE_EQUIPPED: i32 = 663;
pub const ERROR_APPRAISE_PARAMETER: i32 = 651;
pub const ERROR_EQUIP_NOT_APPRAISED: i32 = 653;
pub const ERROR_STRENGTHEN_PARAMETER: i32 = 668;
pub const ERROR_STRENGTHEN_MATERIALS: i32 = 669;
pub const ERROR_REFINE_PARAMETER: i32 = 670;
pub const ERROR_REFINE_MATERIALS: i32 = 671;
/// `ErrorCodes.EquipSlot`/`EquipJob`/`EquipSex`/`EquipLevel`/`NotEquipment`/`EquipNotInBag`.
pub const ERROR_EQUIP_SLOT: i32 = 654;
pub const ERROR_EQUIP_JOB: i32 = 655;
pub const ERROR_EQUIP_SEX: i32 = 656;
pub const ERROR_EQUIP_LEVEL: i32 = 657;
pub const ERROR_NOT_EQUIPMENT: i32 = 659;
pub const ERROR_EQUIP_NOT_IN_BAG: i32 = 660;
/// `ErrorCodes.BagFull`: an unequip or equipment-plan switch would exceed bag capacity.
pub const ERROR_BAG_FULL: i32 = 159;
pub const ERROR_ALREADY_IN_PARTY: i32 = 1201;
pub const ERROR_PARTY_MISSING: i32 = 1202;
pub const ERROR_NO_PERMISSION: i32 = 1204;
pub const ERROR_NOT_IN_PARTY: i32 = 1206;
pub const ERROR_PARTY_FULL: i32 = 1209;
pub const ERROR_MEMBER_LEFT: i32 = 1213;
pub const ERROR_PLAYER_OFFLINE: i32 = 1224;
pub const ERROR_INVITEE_IN_PARTY: i32 = 1225;

/// Saved stat plans per role (`CharacterService.StatPlanCount`, PublicParamConfig.SchemeNum).
const STAT_PLAN_COUNT: i32 = 5;

/// Longest stat-plan name in Unicode scalars (`PublicParamConfig.SchemeNameNumMax`).
const STAT_PLAN_NAME_LIMIT: usize = 8;

/// Initially available zero-based equipment plans and their Unicode-scalar name limit.
const EQUIP_PLAN_COUNT: i32 = 3;
const EQUIP_PLAN_NAME_LIMIT: usize = 8;

/// The attributes 31048 carries to the player and its viewers
/// (`CharacterStatsService.AoiProperties`).
const AOI_STATS: [i32; 7] = [
    attr::MAX_HP,
    attr::HP,
    attr::MAX_SP,
    attr::SP,
    attr::SPEED,
    attr::LEVEL,
    2003,
];

/// Largest saved settings of one role; far above a real client's key bindings.
const MAX_SETTINGS_BYTES: usize = 256 * 1024;
const MAX_PENDING_FINAL_CHECKPOINTS: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum GuildFoundingMode {
    #[default]
    Instant,
    Responders,
}

impl GuildFoundingMode {
    pub fn from_option(value: &str) -> Self {
        if value.trim().eq_ignore_ascii_case("responders") {
            Self::Responders
        } else {
            Self::Instant
        }
    }
}

#[derive(Clone)]
pub struct WorldConfig {
    pub tick_ms: u64,
    pub max_roles_per_account: usize,
    pub position_save_interval: Duration,
    pub server_open_time_secs: u64,
    pub cluster_id: i32,
    /// Realm UTC offset used by civil-date signup tracking.
    pub utc_offset_seconds: i64,
    /// Same-role silent reconnect grace; zero disables it (inferred policy default).
    pub reconnect_grace_seconds: u64,
    /// `ServerOptions.WalkCheck`: "enforce", "log" or "off".
    pub walk_check: WalkCheck,
    /// Instant normal founding or the upstream responder-signature flow.
    pub guild_founding: GuildFoundingMode,
    /// Shared durable system-mail service used by 31602 attachment claims.
    pub mail: Option<MailService>,
    /// Case-insensitive substrings refused in guild-authored text.
    pub guild_blocked_words: Vec<String>,
    /// Shared MicroGate Tavern directory, updated from the world loop.
    pub party_service: Option<Arc<ro3_micro::services::PartyService>>,
}

impl Default for WorldConfig {
    fn default() -> Self {
        Self {
            tick_ms: 50,
            max_roles_per_account: 6,
            position_save_interval: Duration::from_secs(5),
            server_open_time_secs: now_secs(),
            cluster_id: 1,
            utc_offset_seconds: 8 * 3600,
            reconnect_grace_seconds: 60,
            walk_check: WalkCheck::Enforce,
            guild_founding: GuildFoundingMode::Instant,
            mail: None,
            guild_blocked_words: Vec::new(),
            party_service: None,
        }
    }
}

/// Consecutive slow ticks required before emitting a slow-tick alert.
pub const SLOW_TICK_ALERT_STREAK: u64 = 5;
/// Minimum ticks between consecutive slow-tick alerts to suppress flapping.
pub const SLOW_TICK_ALERT_COOLDOWN_TICKS: u64 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TickDurationOutcome {
    pub slow: bool,
    pub alert_triggered: bool,
    pub slow_streak: u64,
}

#[derive(Default)]
pub struct WorldMetrics {
    pub messages: AtomicU64,
    pub refused: AtomicU64,
    pub reconnect_account_lookups: AtomicU64,
    pub role_selects: AtomicU64,
    pub role_creates: AtomicU64,
    /// Walks a refused-walk check snapped back (`CheatMonitor.Walk`).
    pub walk_refused: AtomicU64,
    /// Walks that violated walk checks in `WalkCheck::Log` mode (allowed through).
    pub walk_refused_log_only: AtomicU64,
    /// Per-reason breakdown of walk check refusals (counts both enforced and log-only).
    pub walk_refused_nan: AtomicU64,
    pub walk_refused_unwalkable: AtomicU64,
    pub walk_refused_blocked: AtomicU64,
    pub walk_refused_detour_too_long: AtomicU64,
    pub walk_refused_too_fast: AtomicU64,
    /// Walks dropped while dead or movement-forbidden (`forbid_move`).
    pub walk_dropped_dead_or_frozen: AtomicU64,
    /// Stale/late walks dropped by active `SkillCarry::predates`.
    pub walk_dropped_carry_predated: AtomicU64,
    /// Gate and reconnect anti-cheat / abuse-mitigation rejections.
    pub gate_unencrypted_connect_refused: AtomicU64,
    pub gate_invalid_sign_refused: AtomicU64,
    pub gate_switch_account_mismatch: AtomicU64,
    pub gate_reconnect_rate_limited: AtomicU64,
    pub gate_reconnect_refused: AtomicU64,
    pub gate_ip_conn_limited: AtomicU64,
    /// Combat, scripted ride, and war vehicle anti-cheat / validation rejections.
    pub skill_cast_cooldown_refused: AtomicU64,
    pub ride_invalid_face_refused: AtomicU64,
    pub vehicle_out_of_range_refused: AtomicU64,
    pub ticks_total: AtomicU64,
    pub slow_ticks_total: AtomicU64,
    pub max_tick_ms: AtomicU64,
    pub slow_tick_streak: AtomicU64,
    pub slow_tick_max_streak: AtomicU64,
    pub slow_tick_alerts_total: AtomicU64,
    last_slow_tick_alert_tick: AtomicU64,
    pub tick_duration_ms: ro3_metrics::FixedHistogram,
    pub checkpoint_async_submitted: AtomicU64,
    pub checkpoint_async_coalesced: AtomicU64,
    pub checkpoint_async_completed: AtomicU64,
    pub checkpoint_async_failed: AtomicU64,
    pub checkpoint_in_flight: AtomicU64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct WorldMetricsSnapshot {
    pub messages: u64,
    pub refused: u64,
    pub reconnect_account_lookups: u64,
    pub role_selects: u64,
    pub role_creates: u64,
    pub walk_refused: u64,
    pub walk_refused_log_only: u64,
    pub walk_refused_nan: u64,
    pub walk_refused_unwalkable: u64,
    pub walk_refused_blocked: u64,
    pub walk_refused_detour_too_long: u64,
    pub walk_refused_too_fast: u64,
    pub walk_dropped_dead_or_frozen: u64,
    pub walk_dropped_carry_predated: u64,
    pub gate_unencrypted_connect_refused: u64,
    pub gate_invalid_sign_refused: u64,
    pub gate_switch_account_mismatch: u64,
    pub gate_reconnect_rate_limited: u64,
    pub gate_reconnect_refused: u64,
    pub gate_ip_conn_limited: u64,
    pub skill_cast_cooldown_refused: u64,
    pub ride_invalid_face_refused: u64,
    pub vehicle_out_of_range_refused: u64,
    pub ticks_total: u64,
    pub slow_ticks_total: u64,
    pub max_tick_ms: u64,
    pub slow_tick_streak: u64,
    pub slow_tick_max_streak: u64,
    pub slow_tick_alerts_total: u64,
    pub checkpoint_async_submitted: u64,
    pub checkpoint_async_coalesced: u64,
    pub checkpoint_async_completed: u64,
    pub checkpoint_async_failed: u64,
    pub checkpoint_in_flight: u64,
}

impl WorldMetricsSnapshot {
    pub fn slow_tick_alert_active(&self) -> bool {
        self.slow_tick_streak >= SLOW_TICK_ALERT_STREAK
    }
}

impl WorldMetrics {
    pub fn snapshot(&self) -> WorldMetricsSnapshot {
        WorldMetricsSnapshot {
            messages: self.messages.load(Ordering::Relaxed),
            refused: self.refused.load(Ordering::Relaxed),
            reconnect_account_lookups: self.reconnect_account_lookups.load(Ordering::Relaxed),
            role_selects: self.role_selects.load(Ordering::Relaxed),
            role_creates: self.role_creates.load(Ordering::Relaxed),
            walk_refused: self.walk_refused.load(Ordering::Relaxed),
            walk_refused_log_only: self.walk_refused_log_only.load(Ordering::Relaxed),
            walk_refused_nan: self.walk_refused_nan.load(Ordering::Relaxed),
            walk_refused_unwalkable: self.walk_refused_unwalkable.load(Ordering::Relaxed),
            walk_refused_blocked: self.walk_refused_blocked.load(Ordering::Relaxed),
            walk_refused_detour_too_long: self.walk_refused_detour_too_long.load(Ordering::Relaxed),
            walk_refused_too_fast: self.walk_refused_too_fast.load(Ordering::Relaxed),
            walk_dropped_dead_or_frozen: self.walk_dropped_dead_or_frozen.load(Ordering::Relaxed),
            walk_dropped_carry_predated: self.walk_dropped_carry_predated.load(Ordering::Relaxed),
            gate_unencrypted_connect_refused: self
                .gate_unencrypted_connect_refused
                .load(Ordering::Relaxed),
            gate_invalid_sign_refused: self.gate_invalid_sign_refused.load(Ordering::Relaxed),
            gate_switch_account_mismatch: self.gate_switch_account_mismatch.load(Ordering::Relaxed),
            gate_reconnect_rate_limited: self.gate_reconnect_rate_limited.load(Ordering::Relaxed),
            gate_reconnect_refused: self.gate_reconnect_refused.load(Ordering::Relaxed),
            gate_ip_conn_limited: self.gate_ip_conn_limited.load(Ordering::Relaxed),
            skill_cast_cooldown_refused: self.skill_cast_cooldown_refused.load(Ordering::Relaxed),
            ride_invalid_face_refused: self.ride_invalid_face_refused.load(Ordering::Relaxed),
            vehicle_out_of_range_refused: self.vehicle_out_of_range_refused.load(Ordering::Relaxed),
            ticks_total: self.ticks_total.load(Ordering::Relaxed),
            slow_ticks_total: self.slow_ticks_total.load(Ordering::Relaxed),
            max_tick_ms: self.max_tick_ms.load(Ordering::Relaxed),
            slow_tick_streak: self.slow_tick_streak.load(Ordering::Relaxed),
            slow_tick_max_streak: self.slow_tick_max_streak.load(Ordering::Relaxed),
            slow_tick_alerts_total: self.slow_tick_alerts_total.load(Ordering::Relaxed),
            checkpoint_async_submitted: self.checkpoint_async_submitted.load(Ordering::Relaxed),
            checkpoint_async_coalesced: self.checkpoint_async_coalesced.load(Ordering::Relaxed),
            checkpoint_async_completed: self.checkpoint_async_completed.load(Ordering::Relaxed),
            checkpoint_async_failed: self.checkpoint_async_failed.load(Ordering::Relaxed),
            checkpoint_in_flight: self.checkpoint_in_flight.load(Ordering::Relaxed),
        }
    }

    pub fn tick_duration_snapshot(&self) -> ro3_metrics::HistogramSnapshot {
        self.tick_duration_ms.snapshot()
    }

    pub fn record_walk_refusal(&self, reason: WalkRefusal, enforced: bool) {
        if enforced {
            self.walk_refused.fetch_add(1, Ordering::Relaxed);
        } else {
            self.walk_refused_log_only.fetch_add(1, Ordering::Relaxed);
        }
        match reason {
            WalkRefusal::NotANumber => self.walk_refused_nan.fetch_add(1, Ordering::Relaxed),
            WalkRefusal::UnwalkableCell => {
                self.walk_refused_unwalkable.fetch_add(1, Ordering::Relaxed)
            }
            WalkRefusal::Blocked => self.walk_refused_blocked.fetch_add(1, Ordering::Relaxed),
            WalkRefusal::DetourTooLong => self
                .walk_refused_detour_too_long
                .fetch_add(1, Ordering::Relaxed),
            WalkRefusal::TooFast => self.walk_refused_too_fast.fetch_add(1, Ordering::Relaxed),
        };
    }

    pub fn record_tick_duration(&self, elapsed_ms: u64, budget_ms: u64) -> bool {
        self.record_tick_duration_outcome(elapsed_ms, budget_ms)
            .slow
    }

    pub fn record_tick_duration_outcome(
        &self,
        elapsed_ms: u64,
        budget_ms: u64,
    ) -> TickDurationOutcome {
        let tick = self.ticks_total.fetch_add(1, Ordering::Relaxed) + 1;
        self.max_tick_ms.fetch_max(elapsed_ms, Ordering::Relaxed);
        let _ = self.tick_duration_ms.record(elapsed_ms as f64);
        if elapsed_ms > budget_ms {
            self.slow_ticks_total.fetch_add(1, Ordering::Relaxed);
            let slow_streak = self.slow_tick_streak.fetch_add(1, Ordering::Relaxed) + 1;
            self.slow_tick_max_streak
                .fetch_max(slow_streak, Ordering::Relaxed);
            let alert_triggered =
                slow_streak >= SLOW_TICK_ALERT_STREAK && self.try_claim_slow_tick_alert(tick);
            if alert_triggered {
                self.slow_tick_alerts_total.fetch_add(1, Ordering::Relaxed);
            }
            TickDurationOutcome {
                slow: true,
                alert_triggered,
                slow_streak,
            }
        } else {
            self.slow_tick_streak.store(0, Ordering::Relaxed);
            TickDurationOutcome {
                slow: false,
                alert_triggered: false,
                slow_streak: 0,
            }
        }
    }

    fn try_claim_slow_tick_alert(&self, tick: u64) -> bool {
        let mut last = self.last_slow_tick_alert_tick.load(Ordering::Relaxed);
        loop {
            if last != 0 && tick.saturating_sub(last) < SLOW_TICK_ALERT_COOLDOWN_TICKS {
                return false;
            }
            match self.last_slow_tick_alert_tick.compare_exchange_weak(
                last,
                tick,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(actual) => last = actual,
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Connected,
    RoleScreen,
    InWorld,
}

pub struct SessionInit {
    pub id: u64,
    pub account: String,
    pub channel: ChannelHandle,
}

#[derive(Clone)]
struct Session {
    id: u64,
    account: String,
    channel: ChannelHandle,
    /// Suppress ordinary outbound gameplay until the reconnect baseline begins.
    self_pending: bool,
    /// One reconnect-announced scene may answer 30005 twice; consumed before publication.
    reload_generation: Option<u64>,
    deferred: RefCell<DeferredGame>,
    stage: Stage,
    role: Option<RoleInWorld>,
    settings: Option<DbSettingInfo>,
    /// Last auto-sync version per dataset message id (`SessionState.SyncVersions`).
    sync_versions: HashMap<u32, i64>,
    /// Maximum other players this viewer sees; units do not consume the cap.
    view_limit: usize,
    /// Maximum non-AOI overhead name-board rows (`WorldState.NameBoardLimit`).
    name_board_limit: usize,
    /// Encoded last 31045 snapshot; unchanged snapshots are not resent.
    name_board_snapshot: RefCell<Vec<u8>>,
    initial_ready: bool,
    interrupted_casts: Vec<i64>,
    unit_team_id: i64,
}

const DEFERRED_GAME_LIMIT: usize = 256;
const DEFERRED_GAME_BYTES: usize = 1024 * 1024;

#[derive(Clone, Default)]
struct DeferredGame {
    packets: VecDeque<(u32, Vec<u8>)>,
    bytes: usize,
}

impl DeferredGame {
    fn accepts(msg_id: u32) -> bool {
        matches!(msg_id, msg_id::GET_REWARD | msg_id::REVIVE_INFO)
    }

    fn coalesces(msg_id: u32) -> bool {
        matches!(
            msg_id,
            msg_id::ITEMS
                | msg_id::EQUIP_INFO
                | msg_id::STORAGE_HOLE_SYNC
                | msg_id::SHOP_SYNC
                | msg_id::ROLE_BASE_INFO
                | msg_id::BASE_ATTR
                | msg_id::FUNCTION_OPEN
        )
    }

    fn push(&mut self, msg_id: u32, envelope: Vec<u8>) {
        let existing = Self::coalesces(msg_id)
            .then(|| self.packets.iter_mut().find(|(id, _)| *id == msg_id))
            .flatten();
        if let Some((_, body)) = existing {
            self.bytes = self.bytes - body.len() + envelope.len();
            *body = envelope;
        } else {
            self.bytes += envelope.len();
            self.packets.push_back((msg_id, envelope));
        }
        while self.packets.len() > DEFERRED_GAME_LIMIT || self.bytes > DEFERRED_GAME_BYTES {
            let (_, body) = self.packets.pop_front().expect("bounded deferred queue");
            self.bytes -= body.len();
        }
    }

    fn clear(&mut self) {
        self.packets.clear();
        self.bytes = 0;
    }

    fn retain_only(&mut self, msg_ids: &[u32]) {
        self.packets.retain(|(id, _)| msg_ids.contains(id));
        self.bytes = self.packets.iter().map(|(_, body)| body.len()).sum();
    }

    fn contains(&self, msg_id: u32) -> bool {
        self.packets.iter().any(|(id, _)| *id == msg_id)
    }

    fn flush(&mut self, channel: &ChannelHandle) {
        for (_, envelope) in self.packets.drain(..) {
            channel.send(2, envelope);
        }
        self.bytes = 0;
    }
}

#[derive(Debug, Clone, PartialEq)]
struct PowerSnapshot {
    current: PowerUnit,
    history: PowerUnit,
    package: PlayerPowerPackage,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Checkpoint {
    pub(crate) id: i64,
    pub(crate) revision: u64,
    pub(crate) scene: i64,
    pub(crate) pos: [f32; 3],
    pub(crate) face: f32,
}

#[derive(Debug, Clone, Copy)]
struct PendingFinalCheckpoint {
    checkpoint: Checkpoint,
    next_attempt: std::time::Instant,
}

pub(crate) trait CheckpointStore: Send + Sync {
    fn write_checkpoint(
        &self,
        checkpoint: Checkpoint,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + '_>>;
}

impl CheckpointStore for RoleStore {
    fn write_checkpoint(
        &self,
        checkpoint: Checkpoint,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + '_>> {
        Box::pin(self.save_position(
            checkpoint.id,
            checkpoint.scene,
            checkpoint.pos[0],
            checkpoint.pos[1],
            checkpoint.pos[2],
            checkpoint.face,
        ))
    }
}

#[derive(Clone)]
struct RoleInWorld {
    row: RoleRow,
    scene: i64,
    scene_generation: u64,
    /// Session-only private map identity; zero is the shared world scene.
    instance_id: i64,
    pos: [f32; 3],
    face: f32,
    scene_loading: bool,
    scene_loading_deadline_ms: u64,
    scene_recovery_required: bool,
    /// Last fully loaded return location; a loading destination is not durable yet.
    checkpoint: Checkpoint,
    dirty: bool,
    last_save: std::time::Instant,
    retry_after: Option<std::time::Instant>,
    /// The player entity's property list (`session.EntityProperties`): base/derived stats,
    /// HP/SP and level, built from the character's stat sheet at role select.
    properties: Vec<AoIProperty>,
    /// Attribute 113 in cm/s, which the walk check turns into the metres a second of budget.
    speed_cm: i64,
    /// How far this client may still report the player walking (`WalkAllowance`).
    allowance: walk::WalkAllowance,
    /// Wall-clock end and cast id of the active Lock-skill walk hold.
    walk_hold_until_ms: u64,
    walk_hold_cast_id: i64,
    /// Current HP and SP (`CurrentHp`/`CurrentSp`), published through 31008/31048.
    hp: i64,
    sp: i64,
    /// Dead at 0 HP until the 31013 revive; a relog starts alive at full HP.
    dead: bool,
    /// Authoritative death countdown deadline in wall-clock milliseconds.
    revive_deadline_ms: u64,
    /// The next normal attack is allowed from this time (`_iCD`; the swing lock).
    next_swing_ms: u64,
    /// Running skill cooldowns by `SkillConfig._iSkillID` (`CombatState.SkillCds`).
    skill_cds: HashMap<i32, u64>,
    skill_cd_starts: HashMap<i32, u64>,
    /// Mode-specific cooldowns (`CombatState.SkillModeCds`), keyed by group and mode.
    skill_mode_cds: HashMap<(i32, i32), u64>,
    skill_mode_cd_starts: HashMap<(i32, i32), u64>,
    /// Five skill plans, learned levels, rank points and the six-slot skill bar.
    skills: DbSkillData,
    skills_raw: Option<Vec<u8>>,
    /// The 5067 stat plans; the selected plan's values mirror `row.stats`
    /// (`StatPlanState.Info`).
    stat_plans: BaseAttrInfo,
    /// Saved per-tab auto-decompose filters (`Profile.AutoDecompose`).
    auto_decompose: AutoDecomposeSetting,
    /// Current/history power and its component package (`PowerService.Snapshot`).
    power: PowerSnapshot,
    /// Durable MVP participation and killing-blow counters (`MVPPlayerInfo`).
    mvp_info: MvpPlayerInfo,
    /// Grid-owned strengthen/refine levels and refine luck (`CharacterService.EquipLevels`).
    equip_levels: ro3_db::EquipLevels,
    /// Saved socketed-card layouts (`DBStorageHoleInfo`, `CardService`).
    card_plans: DbStorageHoleInfo,
    /// Season talent plans/unlocks and cached active-plan attributes.
    talents: DbSeasonTalent,
    talent_attributes: Vec<(i64, f64)>,
    /// New-activity state and its persisted bytes for optimistic claim CAS.
    new_activity: DbNewActivityInfo,
    new_activity_raw: Option<Vec<u8>>,
    /// Daily activity, stage rewards and growth-class state.
    daily_activity: DbDailyActivityInfo,
    /// Independent 05:00 daily and Monday rollover epochs.
    daily_epoch: i64,
    weekly_epoch: i64,
    stage_rewards: DbStageRewardInfo,
    growth_class: DbGrowthClassInfo,
    /// The bag (`RoleBagState`), loaded at role select and saved with each kill's drops.
    items: Vec<ItemRow>,
    /// Currency balances (`DBItemsInfo.currency`), entry → amount.
    currency: Vec<(i32, i64)>,
    /// Persisted per-item use counts and their game-day stamp (`DBItemsInfo.useTimes`).
    item_use_times: DbItemsInfo,
    /// Durable commodity purchase counters (`ShopService.ShopState`).
    shop: shop::ShopState,
    /// Versioned wardrobe and mount ownership, riding and worn appearances.
    appearance: ro3_db::AppearanceState,
    growth: ro3_db::CharacterGrowthState,
    /// Cached quest book and its last persisted protobuf blob for optimistic CAS saves.
    task_book: Option<(ro3_proto::romsg::DbTaskInfo, Option<Vec<u8>>)>,
    /// Item cooldowns by entry, as the end time in ms (`_iCD`; `CombatState.ItemCds`).
    item_cds: HashMap<i32, u64>,
    /// Shared cooldowns by `_kCDGroup[0]`, as the end time in ms (`CombatState.ItemGroupCds`).
    item_group_cds: HashMap<i32, u64>,
    /// The buffs this role carries (`BuffService`'s per-session list).
    buffs: Vec<ActiveBuff>,
    /// Live buff-derived status, forbidden-action and stagger masks, as on monsters.
    control: UnitControl,
}

fn live_checkpoint(role: &RoleInWorld) -> Checkpoint {
    Checkpoint {
        id: role.row.id,
        revision: role.checkpoint.revision + 1,
        scene: role.scene,
        pos: role.pos,
        face: role.face,
    }
}

fn mark_checkpoint_dirty(role: &mut RoleInWorld) {
    role.checkpoint = live_checkpoint(role);
    role.dirty = true;
}

/// A monster's threat table has one entry per player it engaged (`MonsterUnit.ThreatRecord`).
#[derive(Debug, Clone, Copy)]
struct Threat {
    /// Damage dealt (plus a heal's share later) since the entry was created.
    value: i64,
    /// When the entry last grew (`LastHitMs`); stale entries leave the table.
    last_hit_ms: u64,
    /// When the last decline step was applied (`DeclinedAtMs`).
    declined_at_ms: u64,
}

/// The `PublicParamConfig` hatred parameters (`MonsterService.HatredRules`).
#[derive(Debug, Clone, Copy)]
struct HatredRules {
    /// `HatredExceedValue` per 10000 of the target's hatred: 3000 means 130%.
    exceed_bp: i64,
    /// `HealthHatredScale` per 10000 of HP actually healed.
    heal_bp: i64,
    /// `HateClearDistance` in metres (3000 cm).
    clear_distance: f32,
    /// `HateClearTime` in ms without growth before a non-target entry leaves.
    clear_time_ms: u64,
}

impl HatredRules {
    fn read(data: &ro3_data::GameData) -> Self {
        let param = |key: &str| -> i64 {
            data.table("PublicParamConfig")
                .get(key)
                .and_then(ro3_data::int_value)
                .unwrap_or(0)
                .max(0)
        };
        Self {
            exceed_bp: param("HatredExceedValue"),
            heal_bp: param("HealthHatredScale"),
            clear_distance: param("HateClearDistance") as f32 / 100.0,
            clear_time_ms: param("HateClearTime") as u64,
        }
    }
}

/// `(hatred, target, exceed_bp)`: does `hatred` beat the target's by `exceed_bp` per 10000
/// (`MonsterService.Exceeds`)?
fn exceeds_hatred(hatred: i64, target: i64, exceed_bp: i64) -> bool {
    i128::from(hatred) * 10_000 > i128::from(target) * (10_000 + i128::from(exceed_bp))
}

/// One decline step group (`MonsterService.Decline`): every `period` ms the entry loses
/// `speed` per 10000 of itself, at least `minimum`, and stops at 0.
fn decline_threat(entry: &mut Threat, period: i64, speed: i64, minimum: i64, now: u64) {
    if period <= 0 || (speed <= 0 && minimum <= 0) {
        return;
    }
    let steps = now.saturating_sub(entry.declined_at_ms) as i64 / period;
    if steps <= 0 {
        return;
    }
    entry.declined_at_ms = entry
        .declined_at_ms
        .saturating_add(steps as u64 * period as u64);
    for _ in 0..steps {
        if entry.value <= 0 {
            break;
        }
        let share = i128::from(entry.value) * i128::from(speed) / 10_000;
        let decline = (share as i64).max(minimum);
        if decline <= 0 {
            break;
        }
        entry.value = (entry.value - decline).max(0);
    }
}

/// `MonsterService.UpdateHatred`: decline every entry, then drop a non-target entry whose
/// player is beyond `HateClearDistance` or that has not grown for `HateClearTime`.
fn update_hatred(unit: &mut MonsterUnit, players: &HashMap<i64, PlayerView>, now: u64) {
    let rules = unit.hatred;
    let period = unit.template.hatred_decline_time_ms;
    let speed = unit.template.hatred_decline_speed;
    let minimum = unit.template.min_hatred_decline;
    let target = unit.target;
    let pos = unit.pos;
    unit.threat.retain(|role, entry| {
        decline_threat(entry, period, speed, minimum, now);
        if Some(*role) == target {
            return true;
        }
        let far = rules.clear_distance > 0.0
            && players
                .get(role)
                .is_none_or(|player| distance_xz(pos, player.pos) > rules.clear_distance);
        let stale =
            rules.clear_time_ms > 0 && now.saturating_sub(entry.last_hit_ms) >= rules.clear_time_ms;
        !(far || stale)
    });
}

/// `MonsterService.NextHated`: drop the lost target and every invalid entry, then choose the
/// highest remaining hatred, nearest among ties. No candidate means the monster may go home.
fn next_hated(
    unit: &mut MonsterUnit,
    players: &HashMap<i64, PlayerView>,
    lost: i64,
) -> Option<i64> {
    unit.threat.remove(&lost);
    let invalid: Vec<i64> = unit
        .threat
        .keys()
        .copied()
        .filter(|role| {
            !players.get(role).is_some_and(|player| {
                !player.loading
                    && !player.dead
                    && player.scene == unit.scene
                    && player.instance_id == unit.instance_id
                    && !out_of_leash(unit, player.pos)
                    && (!unit.control.blind || distance_xz(unit.pos, player.pos) <= 5.0)
            })
        })
        .collect();
    for role in invalid {
        unit.threat.remove(&role);
    }
    unit.threat
        .iter()
        .map(|(role, entry)| {
            let distance = players
                .get(role)
                .map_or(f32::MAX, |player| distance_xz(unit.pos, player.pos));
            (*role, entry.value, distance)
        })
        .max_by(
            |(role_a, hatred_a, distance_a), (role_b, hatred_b, distance_b)| {
                hatred_a
                    .cmp(hatred_b)
                    .then_with(|| distance_b.total_cmp(distance_a))
                    .then_with(|| role_b.cmp(role_a))
            },
        )
        .map(|(role, _, _)| role)
}

/// A monster is between its spawn and its replacement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MonsterLife {
    /// Fighting, roaming or idle.
    Alive,
    /// HP 0; the corpse stays until `remove_at_ms`, then leaves every viewer.
    Dead { remove_at_ms: u64 },
    /// The corpse left; a group member comes back at `respawn_at_ms` (never for a
    /// single spawn: that unit is removed instead).
    Gone { respawn_at_ms: u64 },
}

/// The effective combat numbers of one monster: its template plus live hostile-buff changes.
/// Cached on the unit so entity snapshots and the free AI helpers need no config lookup.
#[derive(Debug, Clone, Copy)]
struct MonsterCombat {
    atk: i64,
    matk: i64,
    def: i64,
    mdef: i64,
    hit: i64,
    flee: i64,
    cri: i64,
    res_cri: i64,
    speed_cm: i32,
    cast_speed: i64,
    base_aspd: i64,
}

impl MonsterCombat {
    fn from_template(template: &MonsterTemplate) -> Self {
        Self {
            atk: template.atk,
            matk: template.matk,
            def: template.def,
            mdef: template.mdef,
            hit: template.hit,
            flee: template.flee,
            cri: template.cri,
            res_cri: template.res_cri,
            speed_cm: template.speed_cm,
            cast_speed: template.cast_speed,
            base_aspd: 100,
        }
    }
}

/// The AI-visible part of a monster's control state (`BuffService.UnitForbidden`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct UnitControl {
    status: u64,
    forbidden: u64,
    stagger: u64,
    forbid_move: bool,
    forbid_attack: bool,
    blind: bool,
}

/// A live monster on a scene (entity type 1). Its AI steps through roam, engage, chase and
/// return; the swing's damage and the death loop are the combat slice.
#[derive(Clone)]
struct MonsterUnit {
    uid: i64,
    scene: i64,
    instance_id: i64,
    pos: [f32; 3],
    face: f32,
    template: MonsterTemplate,
    hp: i64,
    /// Timed hostile buffs on this unit (`BuffService`'s unit list).
    buffs: Vec<ActiveBuff>,
    /// Effective combat values after those buffs.
    combat: MonsterCombat,
    /// Control state recomputed whenever the unit's buffs change.
    control: UnitControl,
    born_time_ms: u64,
    /// The spawn point it roams around and returns to.
    home: [f32; 3],
    /// When the next roam may start (`MonsterUnit.NextRoamMs`).
    next_roam_ms: u64,
    /// The walk segment in progress (`MonsterUnit.Moving`/`From*`/`To*`).
    moving: Option<WalkSegment>,
    /// The role it fights (`MonsterUnit.Target`); none while roaming or returning.
    target: Option<i64>,
    /// The allied companion this monster answers when no player holds it.
    companion_target: Option<u64>,
    /// Each attacker's hatred (`MonsterUnit.ThreatTable`); a fighting monster turns to one
    /// that out-earns its target by `HatredExceedValue`.
    threat: HashMap<i64, Threat>,
    /// The map's `PublicParamConfig` hatred parameters, read when the monster spawns.
    hatred: HatredRules,
    /// Walking home after a lost fight (`MonsterService.Disengage`).
    returning: bool,
    /// Boss skill-table state resolved once at spawn. `None` is a cached non-Boss sentinel.
    boss_skills: Option<boss_skills::BossPhaseOpener>,
    /// Normal self-centred damage rotation; unsupported effect adapters stay excluded.
    boss_rotation: Option<boss_skills::BossRotation>,
    /// Persistent entity custom data, including Melody's boss-bar marks.
    custom_data: Vec<CustomData>,
    /// Basic MVP identity resolved from MVPConfig at spawn.
    mvp: Option<mvp::Marker>,
    /// The next swing is allowed from this time (300 ms after engaging, then once per swing).
    next_swing_ms: u64,
    /// A scripted special cast holds the monster in place and suppresses AI until this time.
    busy_until_ms: u64,
    /// The next chase re-path is allowed from this time (`ChaseRepathMs`).
    next_chase_ms: u64,
    /// The next way-round search is allowed from this time (`PathBackoffMs`).
    next_path_ms: u64,
    /// The route around an obstacle being walked, if any.
    detour: Detour,
    /// Swings whose hit has not landed yet (`MonsterAttackAsync`'s scheduled runtime).
    pending_hits: Vec<PendingHit>,
    /// Normal Boss area hits waiting for their client show's attack point.
    pending_boss_hits: Vec<PendingBossHit>,
    /// Server-started Boss ground warnings waiting on the cast timeline.
    pending_boss_warnings: Vec<PendingBossWarning>,
    /// A scripted sky/prop unit: it takes damage but never runs ordinary AI.
    scripted_idle: bool,
    /// The spawn group it came from (`-1`: none, so no replacement) and the point id it
    /// holds there (`MonsterUnit.Group`/`Home`).
    group_id: i32,
    home_point_id: i32,
    /// The group's respawn wait (`SpawnGroup.RespawnSeconds`, at least 1 s).
    respawn_seconds: u32,
    /// Alive, corpse or waiting for its replacement.
    life: MonsterLife,
    /// Trial-enforced phase protection, separate from normal AI.
    invulnerable: bool,
    /// Power suppression (BuffConfig 215/216) on a Spirit Tower floor monster.
    tower_damage_ratio: i64,
    tower_taken_ratio: i64,
    training_dummy: bool,
}

/// A swing in flight: its hit lands at `at_ms` if the target is still where it was.
#[derive(Debug, Clone, Copy)]
struct PendingHit {
    target: i64,
    skill: i32,
    session_id: i64,
    at_ms: u64,
}

#[derive(Debug, Clone)]
struct TowerPetCast {
    uid: i64,
    owner_role: i64,
    instance_id: i64,
    cast_id: i64,
    at_ms: u64,
    skill: tower_pets::AttackSkill,
    target: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MonsterDebuffMode {
    None,
    Boss,
    Row,
}

/// A normal Boss damage hit waiting for the show's attack point.
#[derive(Debug, Clone, Copy)]
struct PendingBossHit {
    skill: i32,
    session_id: i64,
    cast_serial: i64,
    at_ms: u64,
    first_hit: bool,
    area: ro3_data::boss_skills::BossSkillArea,
    target: i64,
    center: [f32; 3],
    radius: f32,
    reach: f32,
    width: f32,
    angle: f64,
    face: f32,
    ring: Option<ro3_data::boss_skill_effects::BossHitRing>,
}

/// A server-started Boss ground warning waiting on the cast timeline.
#[derive(Debug, Clone, Copy)]
struct PendingBossWarning {
    skill: i32,
    cast_serial: i64,
    at_ms: u64,
    effect: i32,
    target: i64,
    pos: [f32; 3],
    angle: f32,
}

#[allow(clippy::too_many_arguments)]
fn pending_boss_hit_at(
    data: &ro3_data::GameData,
    skill: &ro3_data::boss_skills::BossSkill,
    session_id: i64,
    cast_serial: i64,
    at_ms: u64,
    hit_index: usize,
    first_hit: bool,
    target: i64,
    center: [f32; 3],
    face: f32,
) -> PendingBossHit {
    let row = data.row("SkillConfig", skill.id);
    let range = row
        .map(|row| ro3_data::numbers(row, "_kRange"))
        .unwrap_or_default();
    let ring = skill.hit_rings.get(hit_index).copied();
    PendingBossHit {
        skill: skill.id as i32,
        session_id,
        cast_serial,
        at_ms,
        first_hit,
        area: skill.area,
        target,
        center,
        radius: ring.map_or(skill.radius_m, |ring| ring.outer.max(skill.radius_m)),
        reach: skill.reach_m,
        width: range
            .get(1)
            .copied()
            .filter(|width| *width >= 100.0)
            .map_or(3.0, |width| width as f32 / 100.0),
        angle: range
            .get(1)
            .copied()
            .filter(|angle| *angle > 0.0)
            .unwrap_or(120.0),
        face,
        ring,
    }
}

#[cfg(test)]
fn pending_boss_hit(
    data: &ro3_data::GameData,
    skill: &ro3_data::boss_skills::BossSkill,
    session_id: i64,
    now: u64,
    target: i64,
    center: [f32; 3],
    face: f32,
) -> PendingBossHit {
    let at_ms = now.saturating_add(
        boss_skills::attack_points_ms(
            data,
            skill,
            ro3_data::boss_skills::BossSkillOptions::default().max_hits_per_cast,
        )[0],
    );
    pending_boss_hit_at(
        data, skill, session_id, 0, at_ms, 0, true, target, center, face,
    )
}

/// A player's cast in flight (`SkillCastingService`'s scheduled hit): the monster's HP
/// changes at `at_ms` when it is still in reach.
#[derive(Debug, Clone, Copy)]
struct PendingSwing {
    role: i64,
    target: i64,
    skill: i32,
    session_id: i64,
    at_ms: u64,
    /// A recovery row: `target` is a role and the hit heals instead of damaging.
    heal: bool,
    /// A buff-only row: the hit applies the row's `_kBuff1` to the caster.
    buff: bool,
    /// An `_iRangeType` 2 row: the hit lands on the monsters inside `center`'s area.
    area: bool,
    /// The point an area is measured around (`_iRelease` 1/8 take the aim, others the caster).
    center: [f32; 3],
    /// The facing a fan is measured against.
    face: f32,
    /// Cast phase boundaries for control interruption (`SkillCastingService`).
    started_ms: u64,
    chant_ms: u64,
}

/// A resolved Offertorium cast's independent one-second hymn (`HymnOfDevotionAsync`).
#[derive(Debug, Clone, Copy)]
struct ActiveHymn {
    role: i64,
    skill: i32,
    scene_generation: u64,
    ends_ms: u64,
    next_tick_ms: u64,
    radius: f32,
    ratio: i64,
    flat: i64,
}

/// A buff a role carries (`BuffService.ActiveBuff`): its config row, expiry and pile count.
/// Buffs live in memory only; a relog starts without them, as upstream's active list does.
#[derive(Debug, Clone, PartialEq)]
struct ActiveBuff {
    /// The wire GUID (`LC_Buff_System` keys the icon by it); a refresh keeps it.
    guid: i64,
    config_id: i32,
    /// Wall-clock end in ms (`ExpireMs`).
    expire_ms: u64,
    duration_ms: i64,
    pile: i32,
    /// The role that placed it (`SourceId`).
    source_id: i64,
    /// The unspent shield this buff still absorbs (`ShieldRemaining`); 0 for an ordinary buff.
    shield: i64,
    /// `SpecialStatusConfig` ordinal carried by this buff (0 for an ordinary buff).
    state: i32,
    /// Damage-tick applier snapshot (`BuffService.PeriodicSource`); absent for other buffs.
    periodic_source: Option<PeriodicSource>,
    /// One table-defined cooked-food roll, retained with this visible buff for its lifetime.
    cooked_food_attribute: Option<(i64, i64)>,
    next_periodic_ms: u64,
}

/// The applier's combat numbers captured when a periodic-damage buff lands.
#[derive(Debug, Clone, Copy, PartialEq)]
struct PeriodicSource {
    uid: i64,
    atk: i64,
    matk: i64,
    level: i32,
    element: i32,
}

/// The client-config fields that make a buff tick (`BuffRuleTables.Periodic`).
#[derive(Debug, Clone, Copy)]
enum PeriodicKind {
    Damage,
    Heal,
}

#[derive(Debug, Clone, Copy)]
struct PeriodicRule {
    kind: PeriodicKind,
    interval_ms: i64,
    magic: bool,
    element: i32,
    ratio: i64,
    heal_attr: i32,
    heal_ratio: i64,
    heal_flat: i64,
}

/// One target's history under a `SpecialStatusDecay` row (`BuffRuleTables.DecayTrack`).
#[derive(Debug, Clone, Copy, Default)]
struct DecayTrack {
    count: i32,
    last_ms: u64,
    immune_until_ms: u64,
}

/// One unit a halo can affect (`BuffService.HaloInstance`'s player/unit reference).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum HaloTarget {
    Player(i64),
    Monster(i64),
}

#[derive(Debug, Clone)]
struct HaloRule {
    id: i32,
    radius: f32,
    tick_ms: u64,
    target_max: usize,
    hostile: bool,
    include_self: bool,
    applied: Vec<i32>,
}

#[derive(Debug)]
struct HaloState {
    carrier_session: u64,
    carrier_id: i64,
    guid: i64,
    rule: HaloRule,
    next_ms: u64,
    affected: HashSet<HaloTarget>,
}

/// A kill whose reward has to be rolled, committed and announced (`RewardService`).
#[derive(Debug, Clone)]
struct PendingKill {
    role: i64,
    monster_uid: i64,
    npc_id: i32,
    monster_level: i32,
    scene_entry: i64,
    mvp: Option<mvp::Marker>,
}

/// A role as monster AI sees it: position, scene and whether its client is still loading.
#[derive(Debug, Clone, Copy)]
struct PlayerView {
    scene: i64,
    instance_id: i64,
    pos: [f32; 3],
    loading: bool,
    dead: bool,
}

/// The defender's side of a hit (`CombatService.Fighter` for a player): the defence, dodge
/// and crit-resistance attributes from the authoritative stat sheet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum UnitKind {
    #[default]
    Player,
    Normal,
    Boss,
}

#[derive(Debug, Clone, Default)]
struct DefenderStats {
    def: i64,
    mdef: i64,
    flee: i64,
    res_cri: i64,
    attributes: HashMap<i32, i64>,
    race: i32,
    element: i32,
    size: i32,
    kind: UnitKind,
}

/// The attacker's side of a hit (`CombatService.Fighter`): attack, accuracy, crit and the
/// level the defense factor reads. A player's come from the self property list.
#[derive(Debug, Clone, Default)]
struct AttackerStats {
    atk: i64,
    matk: i64,
    hit: i64,
    cri: i64,
    level: i32,
    attributes: HashMap<i32, i64>,
    race: i32,
    element: i32,
    size: i32,
    kind: UnitKind,
}

/// A route found around an obstacle (`MonsterService.WalkAround`): the legs left to walk and
/// where the target stood when the route was found (a target drifting past [`DETOUR_DRIFT`]
/// makes the chase re-path).
#[derive(Debug, Clone, Default)]
struct Detour {
    legs: VecDeque<[f32; 2]>,
    goal: [f32; 2],
    active: bool,
}

/// One walk in progress: from `from` to `to` over `[start_ms, end_ms]` at `speed` m/s
/// (`WorldUnit.Advance` interpolates linearly).
#[derive(Debug, Clone, Copy)]
struct WalkSegment {
    from: [f32; 3],
    to: [f32; 3],
    start_ms: u64,
    end_ms: u64,
    speed: f32,
}

enum Command {
    Attach {
        session: SessionInit,
        reply: oneshot::Sender<Result<(), String>>,
    },
    SwitchToAccount {
        context: reconnect::ConnectionContext,
        reply: oneshot::Sender<Result<(), String>>,
    },
    ReattachAccount {
        context: reconnect::ConnectionContext,
        account: String,
        channel: ChannelHandle,
        reply: oneshot::Sender<Result<(), String>>,
    },
    Message {
        context: reconnect::ConnectionContext,
        msg_id: u32,
        body: Bytes,
        /// Captured before queueing so handling time includes queue wait.
        measurement: Option<ro3_metrics::RequestMeasurement>,
        reply: oneshot::Sender<Result<(), String>>,
    },
    Disconnect {
        context: reconnect::ConnectionContext,
    },
    Reconnect {
        context: reconnect::ConnectionContext,
        remote_ip: String,
        ban_status: reconnect::ReconnectBanStatus,
        channel: ChannelHandle,
        entity_info: Option<Bytes>,
        auth: Option<Bytes>,
        reply: oneshot::Sender<Result<Option<String>, String>>,
    },
    ReconnectAccount {
        entity: String,
        reply: oneshot::Sender<Result<Option<String>, String>>,
    },
    ReconnectAdmission {
        remote_ip: String,
        entity: Option<String>,
        auth: Option<[u8; 16]>,
        reply: oneshot::Sender<Result<(bool, Option<String>), String>>,
    },
    RefuseReconnect {
        remote_ip: String,
        entity: Option<String>,
        channel: ChannelHandle,
        reply: oneshot::Sender<Result<(), String>>,
    },
    #[cfg(test)]
    RefusalCounts {
        ip: String,
        entity: Option<String>,
        reply: oneshot::Sender<(usize, usize)>,
    },
    #[cfg(test)]
    ResetRefusalLimiter {
        reply: oneshot::Sender<()>,
    },
    #[cfg(test)]
    ConnectionCounts {
        session_id: u64,
        reply: oneshot::Sender<(usize, usize, usize, usize)>,
    },
    Ready {
        context: reconnect::ConnectionContext,
        flags: [bool; 3],
        reply: oneshot::Sender<Result<(), String>>,
    },
    Online {
        reply: oneshot::Sender<u64>,
    },
    Shutdown {
        timeout: Duration,
        reply: oneshot::Sender<Result<(), String>>,
    },
}

#[derive(Default)]
struct DrainState {
    deadline: Option<Instant>,
    replies: Vec<oneshot::Sender<Result<(), String>>>,
}

#[derive(Clone)]
pub struct WorldHandle {
    tx: mpsc::Sender<Command>,
    online: Arc<AtomicU64>,
    next_session: Arc<AtomicU64>,
    pub metrics: Arc<WorldMetrics>,
    #[cfg(test)]
    message_metrics: Option<Arc<ro3_metrics::MessageMetrics>>,
}

impl WorldHandle {
    pub fn start(
        config: WorldConfig,
        roles: Arc<RoleStore>,
        world_data: Arc<WorldData>,
        online: Arc<AtomicU64>,
        gate_auths: Arc<GateAuthRegistry>,
    ) -> Self {
        let (tx, rx) = mpsc::channel(2048);
        let metrics = Arc::new(WorldMetrics::default());
        // Reserve metric labels for real routes before any untrusted message id can
        // consume the bounded discovery budget.
        let message_metrics = ro3_net::message_metrics();
        for id in router::core_routes()
            .expect("game message routes are unique")
            .message_ids()
        {
            message_metrics.register_id(id);
        }
        let loop_metrics = metrics.clone();
        let loop_online = online.clone();
        let limiter = Arc::new(parking_lot::Mutex::new(reconnect::RefusalLimiter::default()));
        let loop_limiter = limiter.clone();
        let state_limiter = limiter.clone();
        std::thread::Builder::new()
            .name("ro3-game-loop".into())
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("game loop runtime");
                runtime.block_on(run_loop(
                    rx,
                    LoopState::new(
                        config,
                        roles,
                        world_data,
                        loop_metrics,
                        gate_auths,
                        state_limiter,
                    ),
                    loop_online,
                    loop_limiter,
                ));
            })
            .expect("spawn game loop");
        Self {
            tx,
            online,
            next_session: Arc::new(AtomicU64::new(1)),
            metrics,
            #[cfg(test)]
            message_metrics: None,
        }
    }

    #[cfg(test)]
    fn with_message_metrics(mut self, metrics: Arc<ro3_metrics::MessageMetrics>) -> Self {
        for id in router::core_routes()
            .expect("game message routes are unique")
            .message_ids()
        {
            metrics.register_id(id);
        }
        self.message_metrics = Some(metrics);
        self
    }

    fn begin_inbound_at(
        &self,
        msg_id: u32,
        received_at: Instant,
    ) -> ro3_metrics::RequestMeasurement {
        #[cfg(test)]
        if let Some(metrics) = self.message_metrics.as_ref() {
            return metrics.begin_inbound_at(msg_id, received_at);
        }
        ro3_net::message_metrics().begin_inbound_at(msg_id, received_at)
    }

    pub async fn reconnect_limited(
        &self,
        remote_ip: String,
        entity: Option<String>,
        auth: Option<[u8; 16]>,
    ) -> Result<(bool, Option<String>), String> {
        let (reply, wait) = oneshot::channel();
        self.tx
            .send(Command::ReconnectAdmission {
                remote_ip,
                entity,
                auth,
                reply,
            })
            .await
            .map_err(|_| "world loop closed".to_string())?;
        wait.await.map_err(|_| "world loop closed".to_string())?
    }

    pub fn next_session_id(&self) -> u64 {
        self.next_session.fetch_add(1, Ordering::Relaxed)
    }

    pub async fn attach(&self, session: SessionInit) -> Result<(), String> {
        let (reply, wait) = oneshot::channel();
        self.tx
            .send(Command::Attach { session, reply })
            .await
            .map_err(|_| "world loop closed".to_string())?;
        wait.await.map_err(|_| "world loop closed".to_string())?
    }

    pub async fn switch_to_account(
        &self,
        context: reconnect::ConnectionContext,
    ) -> Result<(), String> {
        let (reply, wait) = oneshot::channel();
        self.tx
            .send(Command::SwitchToAccount { context, reply })
            .await
            .map_err(|_| "world loop closed".to_string())?;
        wait.await.map_err(|_| "world loop closed".to_string())?
    }

    pub async fn reattach_account(
        &self,
        context: reconnect::ConnectionContext,
        account: String,
        channel: ChannelHandle,
    ) -> Result<(), String> {
        let (reply, wait) = oneshot::channel();
        self.tx
            .send(Command::ReattachAccount {
                context,
                account,
                channel: channel.clone(),
                reply,
            })
            .await
            .map_err(|_| "world loop closed".to_string())?;
        wait.await.map_err(|_| "world loop closed".to_string())?
    }

    pub async fn message(
        &self,
        context: reconnect::ConnectionContext,
        msg_id: u32,
        body: Bytes,
    ) -> Result<(), String> {
        self.message_with_receipt(context, msg_id, body, Instant::now())
            .await
    }

    async fn message_with_receipt(
        &self,
        context: reconnect::ConnectionContext,
        msg_id: u32,
        body: Bytes,
        received_at: Instant,
    ) -> Result<(), String> {
        // Start at receipt, before the command waits in the world queue. The guard
        // records handling time and exactly one completed/failed outcome on drop.
        let measurement = self.begin_inbound_at(msg_id, received_at);
        let (reply, wait) = oneshot::channel();
        self.tx
            .send(Command::Message {
                context,
                msg_id,
                body,
                measurement: Some(measurement),
                reply,
            })
            .await
            .map_err(|_| "world loop closed".to_string())?;
        wait.await.map_err(|_| "world loop closed".to_string())?
    }

    /// Fire-and-forget disconnect, safe to call from a synchronous close callback.
    pub fn disconnect_now(&self, context: reconnect::ConnectionContext) {
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let _ = tx.send(Command::Disconnect { context }).await;
        });
    }

    pub async fn ready(
        &self,
        context: reconnect::ConnectionContext,
        flags: [bool; 3],
    ) -> Result<(), String> {
        let (reply, wait) = oneshot::channel();
        self.tx
            .send(Command::Ready {
                context,
                flags,
                reply,
            })
            .await
            .map_err(|_| "world loop closed".to_string())?;
        wait.await.map_err(|_| "world loop closed".to_string())?
    }

    pub async fn reconnect(
        &self,
        context: reconnect::ConnectionContext,
        remote_ip: String,
        ban_status: reconnect::ReconnectBanStatus,
        channel: ChannelHandle,
        entity_info: Option<Bytes>,
        auth: Option<Bytes>,
    ) -> Result<Option<String>, String> {
        let (reply, wait) = oneshot::channel();
        self.tx
            .send(Command::Reconnect {
                context,
                remote_ip,
                ban_status,
                channel,
                entity_info,
                auth,
                reply,
            })
            .await
            .map_err(|_| "world loop closed".to_string())?;
        wait.await.map_err(|_| "world loop closed".to_string())?
    }

    pub async fn reconnect_account(&self, entity: &str) -> Result<Option<String>, String> {
        let (reply, wait) = oneshot::channel();
        self.tx
            .send(Command::ReconnectAccount {
                entity: entity.to_string(),
                reply,
            })
            .await
            .map_err(|_| "world loop closed".to_string())?;
        wait.await.map_err(|_| "world loop closed".to_string())?
    }

    pub async fn refuse_reconnect(
        &self,
        remote_ip: String,
        entity: Option<&str>,
        channel: ChannelHandle,
    ) -> Result<(), String> {
        let (reply, wait) = oneshot::channel();
        self.tx
            .send(Command::RefuseReconnect {
                remote_ip,
                entity: entity.map(str::to_string),
                channel,
                reply,
            })
            .await
            .map_err(|_| "world loop closed".to_string())?;
        wait.await.map_err(|_| "world loop closed".to_string())?
    }

    pub async fn online(&self) -> u64 {
        let (reply, wait) = oneshot::channel();
        if self.tx.send(Command::Online { reply }).await.is_ok() {
            if let Ok(online) = wait.await {
                return online;
            }
        }
        self.online.load(Ordering::Relaxed)
    }

    /// Stop the loop after saving each role's last fully loaded return location.
    #[cfg(test)]
    pub async fn refusal_counts(&self, ip: &str, entity: Option<&str>) -> (usize, usize) {
        let (reply, wait) = oneshot::channel();
        let _ = self
            .tx
            .send(Command::RefusalCounts {
                ip: ip.into(),
                entity: entity.map(str::to_string),
                reply,
            })
            .await;
        wait.await.unwrap_or_default()
    }

    #[cfg(test)]
    pub async fn reset_refusal_limiter(&self) {
        let (reply, wait) = oneshot::channel();
        let _ = self.tx.send(Command::ResetRefusalLimiter { reply }).await;
        let _ = wait.await;
    }

    #[cfg(test)]
    pub async fn connection_counts(&self, session_id: u64) -> (usize, usize, usize, usize) {
        let (reply, wait) = oneshot::channel();
        let _ = self
            .tx
            .send(Command::ConnectionCounts { session_id, reply })
            .await;
        wait.await.unwrap_or_default()
    }

    pub async fn shutdown(&self) {
        let (reply, wait) = oneshot::channel();
        if self
            .tx
            .send(Command::Shutdown {
                timeout: Duration::ZERO,
                reply,
            })
            .await
            .is_ok()
        {
            let _ = wait.await;
        }
    }

    /// Revoke reconnect admission, then let live sessions disconnect until the deadline.
    pub async fn shutdown_with_drain(&self, timeout: Duration) -> Result<(), String> {
        let (reply, wait) = oneshot::channel();
        if self
            .tx
            .send(Command::Shutdown { timeout, reply })
            .await
            .is_ok()
        {
            return match wait.await {
                Ok(result) => result,
                // A concurrent shutdown can finish and close the loop after the
                // command was accepted but before its reply sender is polled.
                // Shutdown is idempotent, so an already-closed loop is success.
                Err(_) => Ok(()),
            };
        }
        Ok(())
    }
}

type TaskSettleSync = (Vec<TaskInfo>, Vec<(i64, i32)>);

/// Core database stores owned exclusively by the main world loop.
struct WorldCoreStores {
    checkpoints: Arc<dyn CheckpointStore>,
    party_store: PartyStore,
}

/// Session drain, capacity-exhausted cleanup queues, and party refresh lifecycle.
struct LifecycleState {
    drain: DrainState,
    /// Destructive cleanup waits here when final-checkpoint capacity is exhausted.
    pending_role_cleanups: HashSet<u64>,
    pending_session_cleanups: HashSet<u64>,
    parties_disabled: bool,
    last_party_refresh: std::time::Instant,
}

/// Periodic world-loop tick cadence deadlines.
struct WorldTimers {
    last_escort_tick: std::time::Instant,
    next_league_settlement_tick_ms: u64,
    next_decay_sweep_ms: u64,
    next_name_board_tick_ms: u64,
    next_activity_rollover_ms: u64,
}

/// Dungeon matchmaking queues, ejection retries, scripted catalog/mechanics, and escort sync.
struct DungeonRuntimeState {
    instance_waves: HashMap<i64, usize>,
    dungeon_match_queue: HashMap<i32, Vec<DungeonMatchGroup>>,
    next_dungeon_group_id: i64,
    dungeon_reminders: HashMap<(i64, i64, i64), u64>,
    pending_dungeon_failures: Vec<i64>,
    pending_ejections: HashMap<i64, u64>,
    ejection_attempts: HashMap<i64, u8>,
    scripted_catalog: scripted::ScriptedCatalog,
    scripted_mechanics: scripted::MechanicsRuntime,
    valhalla_bosses: HashMap<i64, i64>,
    territory_escort_carts: territory_escort::EscortCartActorSync,
}

/// Scene spawn tracking, monster/ground serials, aura halos, and active hymns.
struct SceneCombatState {
    boss_ground_serial: u64,
    /// Scenes whose authored spawn groups have been deployed (once per process).
    spawned_scenes: HashSet<i64>,
    /// The spawn points a group holds in a scene (`SpawnState.UsedPoints`), so a
    /// replacement takes its own point back, else any free one.
    spawn_used: HashMap<(i64, i64, i32), HashSet<i32>>,
    monster_serial: i64,
    /// Carrier buff GUID -> current aura cadence and affected targets.
    halos: HashMap<i64, HaloState>,
    hymns: Vec<ActiveHymn>,
    next_scene_generation: u64,
}

struct LoopState {
    config: WorldConfig,
    pub(crate) clock: clock::SharedClock,
    stores: WorldCoreStores,
    lifecycle: LifecycleState,
    timers: WorldTimers,
    dungeon_rt: DungeonRuntimeState,
    scene_rt: SceneCombatState,
    roles: Arc<RoleStore>,
    guild_store: GuildStore,
    guild_league_store: GuildLeagueStore,
    market: ro3_db::MarketStore,
    next_market_tick_ms: u64,
    stalls: HashMap<i64, ro3_db::StallRow>,
    viewed_stalls: HashMap<u64, i64>,
    stall_share_at: HashMap<u64, i64>,
    league_instances: HashMap<(i64, i32, i64, i64), i64>,
    appearance_store: ro3_db::AppearanceStore,
    growth_store: ro3_db::CharacterGrowthStore,
    league_instance_data: HashMap<i64, guild_league::LeagueInstance>,
    guild_home_instances: HashMap<i64, i64>,
    guild_home_data: HashMap<i64, guild_home::GuildHomeInstance>,
    guild_campfires: guild_campfire::CampfireRuntime,
    guild_challenge: guild_challenge::Runtime,
    guild_caravan: guild_caravan::CaravanRuntime,
    war_machines: war_machines::WarMachineRuntime,
    war_projectiles: war_projectiles::WarProjectileRuntime,
    guild_market: guild_market::MarketRuntime,
    next_guild_market_tick_ms: u64,
    next_war_machine_tick_ms: u64,
    next_war_vehicle_tick_ms: u64,
    territory_store: TerritoryStore,
    territory_instances: HashMap<i64, territory::TerritoryInstance>,
    territory_escort: territory_escort::EscortRuntime,
    glory_leaderboard: territory_season::GloryLeaderboardCache,
    territory_auction_rounds: HashSet<i64>,
    territory_queue_roles: HashSet<i64>,
    guild_invites: HashMap<(i64, i64), guilds::GuildInvite>,
    helper_invites: HashMap<i64, guilds::GuildHelperInvite>,
    next_helper_token: i64,
    guild_recruit_at: HashMap<(i64, i64), u64>,
    guild_recommend_at: HashMap<i64, u64>,
    guild_rallies: HashMap<i64, guilds::GuildRally>,
    guild_last_rally_ms: HashMap<i64, u64>,
    next_guild_rally_token: i64,
    guild_tech_role_attrs: HashMap<i64, Vec<(i64, f64)>>,
    guild_building_pending: HashSet<i64>,
    next_guild_invite_token: i64,
    parties: party::PartyService,
    world_data: Arc<WorldData>,
    sessions: HashMap<u64, Session>,
    pending_final_checkpoints: HashMap<i64, PendingFinalCheckpoint>,
    pub(crate) persist: persistence::AsyncCheckpointQueue,
    pub(crate) async_persist_enabled: bool,
    connections: HashMap<u64, ConnectionBinding>,
    reconnect: reconnect::ReconnectStore,
    limiter: Arc<parking_lot::Mutex<reconnect::RefusalLimiter>>,
    refused_closes: VecDeque<(Instant, ChannelHandle)>,
    live_channels: HashSet<u64>,
    live_transports: HashSet<u64>,
    resync_fallbacks: HashMap<u64, Instant>,
    grace_expiries: BTreeSet<(Instant, u64)>,
    gate_auths: Arc<GateAuthRegistry>,
    role_owner: HashMap<i64, u64>,
    /// scene entry -> sessions whose client reported 30005 for that scene
    scenes: HashMap<i64, HashSet<u64>>,
    /// session id -> entities currently inside that client's spatial AOI
    aoi: HashMap<u64, HashSet<aoi::Entity>>,
    /// Monster uid -> unit, and scene entry -> its monsters.
    monsters: HashMap<i64, MonsterUnit>,
    scene_monsters: HashMap<i64, HashSet<i64>>,
    instance_monsters: HashMap<i64, HashSet<i64>>,
    /// Boss-owned NPC type-4 ground objects, outside ordinary monster AI.
    boss_grounds: HashMap<u64, boss_skills::BossGround>,
    instance_init: HashMap<i64, ro3_proto::romsg::MultiDungeonInitData>,
    instance_leaders: HashMap<i64, i64>,
    dungeon_matches: HashMap<i64, DungeonMatch>,
    dungeon_match_by_session: HashMap<u64, i64>,
    dungeon_queue_by_session: HashMap<u64, i64>,
    next_dungeon_match_id: i64,
    instance_started_ms: HashMap<i64, u64>,
    instance_deadlines: HashMap<i64, u64>,
    completed_instances: HashSet<i64>,
    pending_dungeon_completions: Vec<i64>,
    league_schedule_pending: bool,
    instance_scripts: HashMap<i64, InstanceScript>,
    guild_challenge_actors: HashMap<i64, scripted::SceneActors>,
    whale_back: HashMap<i64, guild_challenge_whale_back::WhaleBackRuntime>,
    melody_runs: HashMap<i64, guild_challenge_melody::MelodyRun>,
    melody_encounters: HashMap<i64, guild_challenge_melody_units::MelodyEncounterRuntime>,
    melody_props: HashMap<i64, guild_challenge_melody_bullets::MelodyProp>,
    next_guild_challenge_auction_tick_ms: u64,
    next_activity_auction_tick_ms: u64,
    next_world_auction_publication_secs: i64,
    melody_staff_runs: HashMap<i64, guild_challenge_melody_staff::StaffRun>,
    melody_staff_rebuilds: HashMap<i64, (i64, u64, i32)>,
    chaos_court_runs: HashMap<i64, guild_challenge_chaos_court::ChaosRun>,
    melody_lope_air: HashMap<u64, u64>,
    melody_lope_form: HashSet<u64>,
    raid_trials: HashMap<i64, raid_trials::RaidTrialRuntime>,
    tower_attempts: HashMap<i64, dungeon_specials::TowerAttempt>,
    tower_pets: HashMap<i64, tower_pets::TowerPetUnit>,
    tower_pet_casts: Vec<TowerPetCast>,
    training_attempts: HashMap<u64, dungeon_specials::TrainingAttempt>,
    valhalla_attempts: HashMap<i64, dungeon_specials::ValhallaAttempt>,
    realm_attempts: HashMap<i64, dungeon_specials::RealmAttempt>,
    scripted_cannons: HashMap<u64, scripted_cannons::CannonSeat>,
    scripted_flights: HashMap<i64, scripted_cannons::Flight>,
    scripted_companions: scripted_companions::CompanionRuntime,
    scripted_rides: HashMap<i64, scripted_rides::RideRun>,
    scripted_ride_seats: HashMap<u64, scripted_rides::RideSeat>,
    /// Session ids of monster swings and player casts (`CombatService._sessionIds`).
    cast_serial: i64,
    /// Buff GUIDs (`BuffService._guids`, which starts at 900000).
    buff_serial: i64,
    /// (monster uid, decay row) -> application history and immunity window.
    control_decay: HashMap<(i64, i32), DecayTrack>,
    /// Player casts whose hit has not landed yet.
    pending_swings: Vec<PendingSwing>,
    /// Kills whose EXP is not settled yet (the roll and its durable commit run after the
    /// tick that landed the blow).
    pending_kill_rewards: Vec<PendingKill>,
    monster_templates: HashMap<i32, Option<MonsterTemplate>>,
    skill_index: skills::SkillIndex,
    task_index: ro3_data::tasks::TaskIndex,
    /// State changes queued for the next fixed-point task settlement.
    task_settle_pending: HashSet<u64>,
    task_settling: HashSet<u64>,
    task_settle_sync: HashMap<u64, TaskSettleSync>,
    /// Role id -> durable/session Bonus Time state (`WildAfkService`).
    wild_afk: HashMap<i64, wild_afk::State>,
    next_wild_afk_flush_ms: u64,
    life_jobs: HashMap<i64, life_jobs::Runtime>,
    life_forge: HashMap<i64, life_forge::Runtime>,
    timed_battle: HashMap<i64, timed_battle::State>,
    casual_battle: casual_battle::Runtime,
    survivor: survivor::Runtime,
    /// Role id -> last committed hostile hit, used by gathering and other combat gates.
    last_combat_ms: HashMap<i64, u64>,
    gathering: HashMap<i64, gathering::SceneGathering>,
    gathering_pending: HashMap<u64, gathering::PendingGather>,
    gathering_deadlines: HashMap<u64, gathering::Deadline>,
    next_gathering_uid: i64,
    rift: rift::Runtime,
    party_afk_seconds: HashMap<u64, i64>,
    routes: router::MessageRoutes,
    chat: chat::ChatState,
    tavern: tavern::Runtime,
    social_store: ro3_db::social_growth::SocialStore,
    social_role_states: HashMap<i64, ro3_db::social_growth::SocialRoleState>,
    adventure_groups: adventure_group::Runtime,
    next_instance_id: i64,
    scene_generations: HashMap<i64, u64>,
    metrics: Arc<WorldMetrics>,
}

pub(crate) fn allocate_melody_prop_uid() -> i64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    (1i64 << 42) | i64::try_from(NEXT.fetch_add(1, Ordering::Relaxed)).unwrap_or(i64::MAX)
}

#[derive(Clone)]
struct ConnectionBinding {
    context: reconnect::ConnectionContext,
    role_session_id: u64,
    channel: ChannelHandle,
}

/// The role state `FunctionService` reads when deciding which functions are open.
struct FunctionContext<'a> {
    data: &'a ro3_data::GameData,
    role: &'a RoleRow,
    items: &'a [ItemRow],
    currency: &'a [(i32, i64)],
    task_book: Option<&'a ro3_proto::romsg::DbTaskInfo>,
    server_start_secs: u64,
    now_secs: u64,
}

struct DungeonRoleSnapshot {
    id: i64,
    row: RoleRow,
    items: Vec<ItemRow>,
    currency: Vec<(i32, i64)>,
    task_book: Option<ro3_proto::romsg::DbTaskInfo>,
    dead: bool,
    scene_loading: bool,
    instance_id: i64,
}

#[derive(Debug, Clone)]
struct DungeonMatchGroup {
    id: i64,
    entry: i32,
    scene: i64,
    source_scene: i64,
    multi: i64,
    mark: i64,
    data: MatchData,
    members: Vec<(u64, i64)>,
    start_time: i64,
}

struct InstanceScript {
    scene: scripted::ScriptedScene,
    step: usize,
    seen: HashSet<usize>,
    hold_until: Option<u64>,
    /// Invalidates every delayed mechanic callback on advance/settlement.
    step_generation: u64,
    /// Prevents a later scene-loaded frame from restarting the active step.
    step_started: bool,
    actors: scripted::SceneActors,
}

struct DungeonMatch {
    entry: i32,
    scene: i64,
    source_scene: i64,
    multi: i64,
    mark: i64,
    data: MatchData,
    members: Vec<(u64, i64)>,
    ready: HashSet<u64>,
    deadline_ms: u64,
    start_time: i64,
}

fn now_secs() -> u64 {
    clock::Clock::now_secs(&clock::SystemClock)
}

fn now_ms() -> u64 {
    clock::Clock::now_ms(&clock::SystemClock)
}

#[cfg(test)]
mod dungeon_specials_tests;
#[cfg(test)]
mod exp_box_tests;
#[cfg(test)]
mod metrics;
#[cfg(test)]
mod tests;

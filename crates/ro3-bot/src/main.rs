//! A headless client that exercises the whole login path against a running server.
//!
//! It performs the same wire sequence as the patched game client: `/sdk/login`, the
//! MicroGate handshake with `verifySdk` + `getRoleInfo`, the GameGate handshake with
//! `ConnectServer`, then role creation/selection, the scene load report and a walk.
//! Exit code 0 means every step answered as expected.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::time::Duration;

use anyhow::{anyhow, bail, ensure, Context, Result};
use clap::Parser;
use prost::Message;
use rmpv::Value;
use ro3_net::StreamConverter;
use ro3_proto::phonest::{
    connect_server_resp, ChannelEntityInfo, ConnectServerReq, ConnectServerResp, EncryptKey,
    EncryptKeyString, EncryptToken, EntityMessage, MsPush, MsRequest, MsResponse,
};
use ro3_proto::romsg::item_use_param_info::{ButterflyWings, Var as ItemUseParam};
use ro3_proto::romsg::{
    db_items_info_increment, db_shop_info_increment, function_open_info_increment,
    AccountLoginCreateRoleReq, AccountLoginCreateRoleResp, AccountLoginSelectRoleReq,
    AccountLoginSelectRoleResp, AllocateAttrPointReq, AllocateAttrPointRsp, AoIViewChangeData,
    AoiAttrChange, ArrangeItemReq, ArrangeItemRes, BaseAttrInfoIncrement, BatchBuyCommodityReq,
    BatchBuyCommodityResp, BroadCastMemberLeave, BuffUpdateNotify, BuyCommodityReq,
    BuyCommodityResp, CardLevelUpReq, CardLevelUpResp, CardStarUpReq, CardStarUpResp,
    CardSwitchPlanReq, CardSwitchPlanResp, CastSkillReq, CastSkillRsp, ChooseTitlePointReq,
    ChooseTitlePointResp, ClaimMailReq, ClaimMailRsp, DbCasualBattleInfoIncrement,
    DbEquipInfoIncrement, DbItemsInfoIncrement, DbMultiDungeonInfoIncrement,
    DbRoleGuildInfoIncrement, DbShopInfoIncrement, DbStorageHoleInfoIncrement,
    DungeonBaseInfoNotify, EnchantReq, EnchantResp, EnterDungeonReq, EnterDungeonRsp, EntityBase,
    EntitySelf, EntityState, EquipAppraiseReq, EquipAppraiseResp, EquipChangePlanNameReq,
    EquipChangePlanNameResp, EquipCraftReq, EquipCraftResp, EquipItemOprReq, EquipItemOprResp,
    EquipSwitchPlanReq, EquipSwitchPlanResp, EquipmentCardInsertReq, EquipmentCardInsertResp,
    EquipmentCardRemoveReq, EquipmentCardRemoveResp, EquipmentCardTransferReq,
    EquipmentCardTransferResp, FunctionOpenInfoIncrement, GetHealthCostAllReq, GetHealthCostNtf,
    GetRewardNotify, GetTerritoryWarsStageReq, GetTerritoryWarsStageResp, GuildBaseInfoChangeNtf,
    GuildBroadEmailReq, GuildBroadEmailResp, GuildChangeOfficialReq, GuildChangeOfficialResp,
    GuildCreateReq, GuildCreateResp, GuildEditReq, GuildEditResp, GuildEnterApplyChangeNtf,
    GuildEnterApplyOpeReq, GuildEnterApplyOpeResp, GuildEnterApplyReq, GuildEnterApplyResp,
    GuildEnterHomeReq, GuildEnterHomeResp, GuildEventReq, GuildEventResp, GuildFullInfoNtf,
    GuildInviteAckReq, GuildInviteAckResp, GuildInviteNtf, GuildInviteReq, GuildInviteResp,
    GuildMemberKickReq, GuildMemberKickResp, GuildMemberLeaveReq, GuildMemberLeaveResp,
    GuildNewsReq, GuildNewsResp, GuildOfficalRight, GuildRecommendListReq, GuildRecommendListResp,
    HiddenTreasureRoundInfoReq, HiddenTreasureRoundInfoResp, InteractChangeNtf, InviteIntoTeamReq,
    InviteeResp, InviteeRespResp, ItemAutoDecomposeSettingReq, ItemAutoDecomposeSettingResp,
    ItemAutoDecomposeTipsNtf, ItemCombineReq, ItemCombineResp, ItemDecomposeReq, ItemDecomposeResp,
    ItemLockDecomposeReq, ItemLockDecomposeResp, ItemUseReq, ItemUseResp, LeaveDungeonReq,
    LeaveDungeonRsp, LeaveTeamReq, LeaveTeamResp, MatchData, MatchReadyNotify,
    MatchReadyReminderNotify, MatchReadyReminderReq, MatchReadyReminderResp, MatchReadyReq,
    MatchReadyResp, MovementChangeNtf, MovementTransitionType, MovementType,
    MultiDungeonSetJobPositionGuideFlagReq, MultiDungeonSetJobPositionGuideFlagResp,
    MultiDungeonSetJobPositionReq, MultiDungeonSetJobPositionResp, MvpAwardNumReq, MvpAwardNumRsp,
    NotifyInvitee, NpcInteractionReq, NpcInteractionRsp, OfficalRight, OnePropertyChange,
    PlanAttrPointChangeReq, PlanAttrPointChangeResq, PlanAttrPointNameChangeReq,
    PlanAttrPointNameChangeResq, PlanBaseProperty, PlayerAssetReq, PlayerAssetResp,
    PlayerChangePowerNtf, PlayerPowerPackageNtf, PlayerTransformJobReq, PlayerTransformJobResp,
    QueryCurrentNpcReq, QueryCurrentNpcResp, RefineEquipmentReq, RefineEquipmentRsp,
    RefineItemHelperStruct, RoleBaseInfo, RoleBaseInfoIncrement, SceneLoadedReq, SceneLoadedResp,
    SendGuildMailReq, SkillData, SkillGrowthSkillPlanUpdateReq, SkillGrowthSkillPlanUpdateResp,
    SkillHitInfo, SkillLoadOperation, SkillLoadReq, SkillLoadResp, StartMatchReq, StartMatchResp,
    StorageholeChangeNameReq, StorageholeChangeNameResp, StrengthenEquipmentReq,
    StrengthenEquipmentRsp, SwitchLifeJobReq, SwitchLifeJobResp, SwitchSceneLineResp,
    TeamCreateReq, TeamCreateResp, TeamFlagInfo, TeamFlagType, TeamMemberChangeResp,
    TeamOperateReq, TeamOperateResp, TeamSetFlagReq, TeamSetFlagResp, TeamTotalDetailInfo,
    TeamType, TerritoryWarsGetGuildDataReq, TerritoryWarsGetGuildDataResp,
    TerritoryWarsGetMapDataReq, TerritoryWarsGetMapDataResp, UpGradeJobTileReq, UpGradeJobTileResp,
    Vec3, WalkReq, WildAfkInfoReq, WildAfkInfoRsp,
};
use ro3_proto::tencent_im::{
    DeleteHistoryMessageRequest, DeleteHistoryMessageResponse, GetHistoryMessageRequest,
    GetHistoryMessageResponse, NotifyNewTextChatMessage, SendTextChatMessageRequest,
    SendTextChatMessageResponse,
};
use rsa::pkcs1::DecodeRsaPublicKey;
use rsa::PublicKey;
use sha1::Sha1;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tracing::{info, warn};

const MICRO_REQUEST: u16 = 33;
const MICRO_RESPONSE: u16 = 34;
const MICRO_PUSH: u16 = 35;
const GAME_ENTITY_MESSAGE_IN: u16 = 4;
const GUILD_HOME_SCENE: i64 = 4000101;
const ERROR_PARAMETER: i32 = 82;

#[derive(Parser, Debug)]
#[command(name = "prontera-bot", about = "Prontera end-to-end smoke client")]
struct Args {
    #[arg(long, default_value = "http://127.0.0.1:5380")]
    http: String,
    /// Explicitly allow credentials over plaintext HTTP to a non-loopback host.
    #[arg(long)]
    allow_insecure_http: bool,
    #[arg(long, default_value = "127.0.0.1:20000")]
    micro: String,
    #[arg(long, default_value = "127.0.0.1:33100")]
    game: String,
    #[arg(long, default_value = "bot")]
    identity: String,
    #[arg(long, default_value = "bot-password")]
    credential: String,
    /// Read a Micro RankService range without selecting a role.
    #[arg(long)]
    micro_rank_range: Option<String>,
    /// With `--micro-rank-range`: inclusive 1-based start rank.
    #[arg(long)]
    micro_rank_start: Option<i64>,
    /// With `--micro-rank-range`: inclusive 1-based end rank.
    #[arg(long)]
    micro_rank_end: Option<i64>,
    /// Query comma-separated equipment GUIDs without selecting a role.
    #[arg(long)]
    micro_rank_query: Option<String>,
    /// With `--micro-rank-query`: comma-separated GUIDs.
    #[arg(long)]
    micro_rank_uids: Option<String>,
    /// Read a contiguous window around one equipment GUID without selecting a role.
    #[arg(long)]
    micro_rank_surrounding: Option<String>,
    /// With `--micro-rank-surrounding`: target equipment GUID.
    #[arg(long)]
    micro_rank_user: Option<String>,
    /// With `--micro-rank-surrounding`: rows before the target (clamped to 0..=100).
    #[arg(long)]
    micro_rank_before: Option<i64>,
    /// With `--micro-rank-surrounding`: rows after the target (clamped to 0..=100).
    #[arg(long)]
    micro_rank_after: Option<i64>,
    /// Run the focused system text-mail E2E scenario.
    #[arg(long)]
    mail_e2e: bool,
    /// Mail phase: online or resume.
    #[arg(long)]
    mail_phase: Option<String>,
    /// Loopback operator token for system-mail issuance (or PRONTERA_OPERATOR_TOKEN).
    #[arg(long)]
    mail_operator_token: Option<String>,
    /// Create this role when the account has none.
    #[arg(long)]
    create_role: Option<String>,
    /// Send 31176 for this target job and require the matching response.
    #[arg(long)]
    transform_job: Option<i32>,
    #[arg(long, default_value_t = 0)]
    transform_expect_result: i32,
    /// Send 31461 for this bag-card GUID and require the matching response.
    #[arg(long)]
    card_level_up: Option<i64>,
    /// Send 31462 for this bag-card GUID and require the matching response.
    #[arg(long)]
    card_star_up: Option<i64>,
    #[arg(long, default_value_t = 0)]
    card_upgrade_expect_result: i32,
    /// Send 31602 for this mail UID and require the matching claim response.
    #[arg(long)]
    claim_mail: Option<String>,
    #[arg(long, default_value_t = 0)]
    claim_mail_expect_result: i32,
    /// Join this map group and run the bounded text-chat wire scenario.
    #[arg(long)]
    chat_group: Option<String>,
    /// Send the initial map text instead of only receiving it.
    #[arg(long)]
    chat_send: bool,
    #[arg(long, default_value = "map-chat-hello-界😀")]
    chat_text: String,
    /// Text that must arrive as a command-4 push, including replay.
    #[arg(long)]
    expect_chat: Option<String>,
    /// Leave the joined scene with a Butterfly Wing after receiving the text.
    #[arg(long)]
    chat_depart_map: Option<i32>,
    /// Send one private text to this role id and verify acknowledgement plus self push.
    #[arg(long)]
    private_chat_send: Option<i64>,
    /// Request private history from this role id and verify one offline handover.
    #[arg(long)]
    private_chat_history: Option<i64>,
    /// Delete the pending private conversation with this role id.
    #[arg(long)]
    private_chat_delete: Option<i64>,
    #[arg(long, default_value = "offline-private-界😀")]
    private_chat_text: String,
    /// Exercise durable party create/invite/accept/reconnect/transfer/kick/leave.
    #[arg(long)]
    party: bool,
    #[arg(long, default_value = "party-peer")]
    party_peer_identity: String,
    #[arg(long, default_value = "party-peer-password")]
    party_peer_credential: String,
    #[arg(long, default_value = "PartyPeer")]
    party_peer_role: String,
    /// Synthetic party-buff SkillConfig/BuffConfig pair used by --party.
    #[arg(long, default_value_t = 800001)]
    party_buff_skill: i32,
    #[arg(long, default_value_t = 9001)]
    party_buff_config: i32,
    /// Also cast this Offertorium row and verify periodic party heal pushes.
    #[arg(long, default_value_t = 0)]
    party_hymn_skill: i32,
    /// Keep reading pushes for this many seconds after the heartbeat.
    #[arg(long, default_value_t = 0)]
    stay_seconds: u64,
    /// After the normal scenario, drop and reconnect the selected role.
    #[arg(long)]
    reconnect_after_seconds: Option<u64>,
    /// Keep the old socket half-open until the server retires it with reason 10.
    #[arg(long)]
    reconnect_half_open: bool,
    /// Keep the replacement connected after a successful resync.
    #[arg(long, default_value_t = 0)]
    reconnect_hold_seconds: u64,
    /// Omit reconnect ready and exercise the three-second fallback (inferred).
    #[arg(long)]
    reconnect_skip_ready: bool,
    /// Replay the pre-rotation auth and require ReconnectRefused.
    #[arg(long)]
    reconnect_stale_auth: bool,
    /// Answer false-ready and require reason 16.
    #[arg(long)]
    reconnect_false_ready: bool,
    /// Observer mode: reject a leave or second enter of the watched peer.
    #[arg(long)]
    forbid_scene_churn: bool,
    /// Wait until an entity with this role name becomes visible in the scene.
    #[arg(long)]
    expect_peer: Option<String>,
    /// Wait until a server NPC with this name becomes visible in the scene.
    #[arg(long)]
    expect_npc: Option<String>,
    /// Exercise 31047/32700 against this server NPC uid.
    #[arg(long)]
    npc_uid: Option<i64>,
    /// Point ids sent in the 31047 query; repeat for multiple ids.
    #[arg(long = "npc-query-point")]
    npc_query_points: Vec<i32>,
    /// Expected distinct live point ids in request order.
    #[arg(long = "npc-expect-point")]
    npc_expect_points: Vec<i32>,
    #[arg(long, default_value_t = 8)]
    npc_interaction: i32,
    #[arg(long, default_value_t = 0)]
    npc_target_scene: i64,
    #[arg(long, default_value_t = 0)]
    npc_expect_result: i32,
    /// Commodity purchases as id:count; the client price is deliberately a false quote.
    #[arg(long = "shop-buy")]
    shop_buy: Vec<String>,
    /// Send the same purchases in one 82340 batch.
    #[arg(long)]
    shop_batch: bool,
    /// Expected result for each purchase, in request order.
    #[arg(long = "shop-expect-result")]
    shop_expect_results: Vec<i32>,
    /// Expected bag total as entry:count.
    #[arg(long = "shop-expect-bag")]
    shop_expect_bag: Vec<String>,
    /// Expected 5024 counter as commodity:count, including on login.
    #[arg(long = "shop-expect-count")]
    shop_expect_counts: Vec<String>,
    /// Expected 5024 counter on the login sync, before any purchases.
    #[arg(long = "shop-expect-login-count")]
    shop_expect_login_counts: Vec<String>,
    /// Wait until a monster with this NPCConfig template id becomes visible.
    #[arg(long)]
    expect_template: Option<u64>,
    /// Verify the self entity's max HP (AttributeConfig 101) after the scene loads.
    #[arg(long)]
    expect_max_hp: Option<i64>,
    /// Query 43011 and require the shared MVP bank as join,team,first,last.
    #[arg(long, value_name = "JOIN,TEAM,FIRST,LAST")]
    expect_mvp_bank: Option<String>,
    /// Query 43401 and require a valid Bonus Time response.
    #[arg(long)]
    expect_afk: bool,
    /// Query 33513 and require both life-job vigor-cost maps.
    #[arg(long)]
    expect_life_forge: bool,
    /// Gather the synthetic RefreshInfo node and require cast plus settlement notices.
    #[arg(long)]
    expect_gathering: bool,
    /// Upgrade/choose a life title and require the selected vigor discount.
    #[arg(long)]
    expect_life_title: bool,
    /// Query 83351 and require the OnePiece round tracker's authored time units.
    #[arg(long)]
    expect_rift_tracker: bool,
    /// Replay asset category 82 and require the Mock Battle profile's default MMR.
    #[arg(long)]
    expect_casual_profile: bool,
    #[arg(long, default_value_t = 9002)]
    gathering_interaction: i32,
    #[arg(long, default_value_t = 4_398_046_511_104)]
    gathering_uid: i64,
    /// Stay the whole time and require a monster walk (31081) to arrive.
    #[arg(long)]
    expect_monster_move: bool,
    /// Require a walk (31081) from a monster with this NPCConfig template id (an aggro
    /// monster chasing the player; a roamer would walk too, so pick one with `_iRoamDis` 0).
    #[arg(long)]
    expect_monster_chase: Option<u64>,
    /// Send a walk 200 m away and require the server's 31081 forced teleport back.
    #[arg(long)]
    expect_walk_refused: bool,
    /// Override the initial walk destination X (defaults to the spawn X).
    #[arg(long)]
    walk_x: Option<f32>,
    /// Require a monster hit (31101) on this role with damage, and its HP to drop (31008).
    #[arg(long)]
    expect_hit: bool,
    /// Kill a monster with this NPCConfig template using `--attack-skill`, then require its
    /// replacement to appear after the spawn group's respawn time.
    #[arg(long)]
    attack_monster: Option<u64>,
    /// The SkillConfig id cast at `--attack-monster`.
    #[arg(long, default_value_t = 5003301)]
    attack_skill: i32,
    /// Cast this damaging skill once at the `--attack-monster` target before the normal
    /// attack loop, and require an accepted reply plus the SP cost published through 31008.
    #[arg(long)]
    cast_skill: Option<i32>,
    /// Require the `--cast-skill` success to be followed by a 31113 cooldown entry.
    #[arg(long)]
    expect_skill_cooldown: bool,
    /// Learn one skill on plan 0 (`group:level`) before any cast.
    #[arg(long)]
    learn_skill: Option<String>,
    /// Put one learned skill on the manual bar (`group:level:slot`, slot is 1-based).
    #[arg(long)]
    load_skill: Option<String>,
    /// Cast this SkillConfig row and require `SkillNotLearned` (3002).
    #[arg(long)]
    expect_unlearned_skill: Option<i32>,
    /// Request all PlayerAsset categories and require the core datasets to be replayed.
    #[arg(long)]
    player_asset: bool,
    /// Verify 5062 dungeon progress, position/guide updates and asset-category replay.
    #[arg(long)]
    dungeon_e2e: bool,
    /// Enter and leave the synthetic solo dungeon 20222 through 30400/30402.
    #[arg(long)]
    dungeon_enter_e2e: bool,
    /// Two encrypted clients form a party and share multi-boss instance 30333.
    #[arg(long)]
    party_dungeon_e2e: bool,
    /// Create, invite, join, transfer and disband a guild with two clients.
    #[arg(long)]
    guild_e2e: bool,
    /// Enter/leave the guild home through 32256/30402 and verify 30401 init data.
    #[arg(long)]
    guild_home_e2e: bool,
    /// The resumed guild-home phase expects one persisted category-3 letter per member.
    #[arg(long)]
    guild_home_resume: bool,
    /// Query territory map, stage and guild projections after login sync.
    #[arg(long)]
    territory_e2e: bool,
    /// Observe a Boss phase opener with this SkillConfig id instead of requiring a kill.
    #[arg(long)]
    boss_opener_skill: Option<i32>,
    /// Expected opener wire id (31100 or 31106) for `--boss-opener-skill`.
    #[arg(long)]
    boss_opener_message: Option<u32>,
    /// Require the `--cast-skill` cast's 31101 to carry at least this many damaged monsters
    /// (an area skill).
    #[arg(long, default_value_t = 0)]
    expect_skill_targets: u32,
    /// Require the bag (5009) to hold at least one stack of this ItemConfig entry.
    #[arg(long)]
    expect_item: Option<i64>,
    /// Require the currency map (5009) to hold a positive balance of this item entry.
    #[arg(long)]
    expect_currency: Option<i32>,
    /// Arrange this bag pack (31301) once its items arrive, and require the reply and the
    /// numbers the following 5009 carries.
    #[arg(long)]
    sort_bag: Option<i32>,
    /// Use one of this ItemConfig entry (31323) once it is in the bag, and require the reply
    /// and the stack the following 5009 carries.
    #[arg(long)]
    use_item: Option<i64>,
    /// Number of units to consume in one 31323 request (default 1).
    #[arg(long, default_value_t = 1)]
    use_item_count: i32,
    /// With `--use-item`: require one 31322 and the following 5066 progress sync.
    #[arg(long)]
    expect_item_reward: bool,
    /// With `--use-item`: Butterfly Wing destination map (`ItemUseParamInfo.butterflyWings`).
    #[arg(long)]
    use_item_map: Option<i32>,
    /// Require role selection to return this scene.
    #[arg(long)]
    expect_scene: Option<i32>,
    /// Keep the session open after item use to exercise periodic checkpoints.
    #[arg(long, default_value_t = 0)]
    wait_after_item_use: u64,
    /// With `--use-item`: self-choice award option and units; repeat for multiple options.
    #[arg(long, value_name = "INDEX=COUNT")]
    use_item_choice: Vec<String>,
    /// With `--use-item`: require this BuffConfig id in the item's 31104 placement.
    #[arg(long)]
    expect_item_buff: Option<i32>,
    /// With `--use-item`: require a server ForceTeleport/ResetPos movement for this role.
    #[arg(long)]
    expect_teleport: bool,
    /// Combine this ItemConfig entry (31326) once its materials are in the bag.
    #[arg(long)]
    combine_item: Option<i32>,
    /// With `--combine-item`: how many outputs to craft (default 1).
    #[arg(long, default_value_t = 1)]
    combine_count: i32,
    /// With `--combine-item`: client-supplied recipe cost as `entry=count`; repeat for each cost.
    #[arg(long, value_name = "ENTRY=COUNT")]
    combine_cost: Vec<String>,
    /// Dismantle one stack of this ItemConfig entry once it is in the bag.
    #[arg(long)]
    decompose_item: Option<i32>,
    /// Set decompose protection on one instance (31329), then clear it again and verify
    /// both full 5009 snapshots. With `--decompose-item`, require its locked refusal.
    #[arg(long)]
    lock_item: Option<i32>,
    /// With `--decompose-item --lock-item`: require error 3357 and an unchanged stack.
    #[arg(long)]
    expect_locked_decompose: bool,
    /// Replace one auto-decompose tab (31328) with this condition selection.
    #[arg(long)]
    auto_decompose_tab: Option<i32>,
    /// With `--auto-decompose-tab`: `condition=option,option`; repeat for each group.
    #[arg(long, value_name = "CONDITION=OPTIONS")]
    auto_decompose_option: Vec<String>,
    /// With `--auto-decompose-tab --attack-monster`: require a 31330 automatic result.
    #[arg(long)]
    expect_auto_decompose: bool,
    /// Appraise one of this equipment entry (31401) once it is in the bag.
    #[arg(long)]
    appraise_item: Option<i32>,
    /// With `--decompose-item`: require an exact return as `entry=count`; repeat as needed.
    #[arg(long, value_name = "ENTRY=COUNT")]
    decompose_return: Vec<String>,
    /// Wear one of this ItemConfig entry (31400) once it is in the bag, and require the reply,
    /// the grid and the 5007 sync that lists it.
    #[arg(long)]
    equip_item: Option<i64>,
    /// With `--equip-item`: rename plan 0, switch to empty plan 1 and back, verifying both
    /// dataset syncs, the selected index and the restored worn item.
    #[arg(long)]
    equip_plan_cycle: bool,
    /// Insert this card into the equipped item's first socket, then remove it again.
    #[arg(long)]
    card_cycle: Option<i64>,
    /// With `--card-cycle`: insert a second card into grid 7 and swap both through 31408.
    #[arg(long)]
    card_transfer_cycle: Option<i64>,
    /// With an ordinary `--card-cycle`: rename plan 1, switch to empty plan 2 and back,
    /// checking 5009/5026 ordering and the restored socket before removing the card.
    #[arg(long)]
    card_plan_cycle: bool,
    /// With `--equip-item`: require the 31008 after the equip to carry max HP (101) increased
    /// by this much over the value the self entity had at scene load.
    #[arg(long)]
    equip_hp_gain: Option<i64>,
    /// Strengthen this equipment grid (31404) once its materials are available.
    #[arg(long)]
    strengthen_grid: Option<i32>,
    /// With `--strengthen-grid`: levels to raise, clamped by the server to 1..=5.
    #[arg(long, default_value_t = 1)]
    strengthen_num: i32,
    /// Refine this equipment grid once (31405).
    #[arg(long)]
    refine_grid: Option<i32>,
    /// With `--refine-grid`: a blessing extra as `entry=count`; repeat as needed.
    #[arg(long, value_name = "ENTRY=COUNT")]
    refine_extra: Vec<String>,
    /// Craft one unappraised equipment item (31409) at this rank.
    #[arg(long)]
    craft_rank: Option<i32>,
    /// With `--craft-rank`: the equipment subtype recipe to request.
    #[arg(long)]
    craft_subtype: Option<i32>,
    /// With `--craft-rank`: wait for these materials before sending, as `entry=count`.
    #[arg(long, value_name = "ENTRY=COUNT")]
    craft_material: Vec<String>,
    /// Enchant this ItemConfig equipment entry (31415) once it is appraised (in the bag) or
    /// worn, and require the reply, the scroll consumption and the enchant publication.
    #[arg(long)]
    enchant_equip: Option<i64>,
    /// With `--enchant-equip`: the ItemConfig scroll entry (type 9 subtype 931) it consumes.
    #[arg(long)]
    enchant_scroll: Option<i64>,
    /// With `--enchant-equip`: send a scroll guid that is not in the bag and require the
    /// upstream refusal (150), with no scroll or currency consumed.
    #[arg(long)]
    enchant_missing_scroll: bool,
    /// Cast this recovery skill once on the role itself and require an accepted reply and a
    /// 31101 `DamageType.Heal` entry.
    #[arg(long)]
    heal_skill: Option<i32>,
    /// Cast this buff-only skill once on the role itself and require an accepted reply and
    /// the 31104 `BuffUpdateNotify` that places the buff.
    #[arg(long)]
    buff_skill: Option<i32>,
    /// With `--buff-skill`: also require a monster hit whose shield part
    /// (`DamageInfo.sheild_damage`) absorbed damage before the watch ends.
    #[arg(long)]
    expect_shield_hit: bool,
    /// With `--buff-skill`: require a periodic damage tick (31101 with skill id 0).
    #[arg(long)]
    expect_periodic_damage: bool,
    /// With `--buff-skill`: require a periodic heal tick (31101 `DamageType.Heal`).
    #[arg(long)]
    expect_periodic_heal: bool,
    /// With `--buff-skill`: require this target BuffConfig id after a halo applies it.
    #[arg(long)]
    expect_halo_buff: Option<i32>,
    /// Require another visible player's 31104 to place this BuffConfig id.
    #[arg(long)]
    expect_peer_buff: Option<i32>,
    /// With `--buff-skill`: require the player's 31048 state mask to contain this
    /// 1-based `SpecialStatusConfig` ordinal after the buff is placed.
    #[arg(long)]
    expect_control_state: Option<i32>,
    /// With `--expect-control-state`: also require a later 31048 to clear all state bits.
    #[arg(long)]
    expect_control_cleared: bool,
    /// With `--expect-control-state`: cast again while controlled and require result 3004.
    #[arg(long)]
    expect_control_refusal: bool,
    /// With `--buff-skill` and `--attack-monster`: require this BuffConfig id in the
    /// monster's 31104, and its post-debuff speed through 31048.
    #[arg(long)]
    expect_monster_buff: Option<i32>,
    /// With `--expect-monster-buff`: require the monster's speed (113) to become this value.
    #[arg(long)]
    expect_monster_speed: Option<i64>,
    /// With `--buff-skill` and `--attack-monster`: require the monster's state mask to gain
    /// Stun (ordinal 18), as King's Grace does at five Slow piles.
    #[arg(long)]
    expect_monster_stun: bool,
    /// Allocate stat points as `stat:value,...` (1 STR .. 6 LUK), then require the 31500
    /// reply, the 5067 plan sync and the 31008 attribute push.
    #[arg(long)]
    allocate_stats: Option<String>,
    /// With `--allocate-stats`: the plan to allocate on (default 0).
    #[arg(long, default_value_t = 0)]
    stat_plan: i32,
    /// After the allocation, switch the active plan to this index (31504) and require its
    /// reply, the 5067 sync selecting it and the 31008 attribute push.
    #[arg(long)]
    switch_stat_plan: Option<i32>,
    /// After the switch, rename that plan (31505) and require the echoed name in the reply
    /// and the following 5067 sync.
    #[arg(long)]
    rename_stat_plan: Option<String>,
    #[arg(long, default_value_t = 10)]
    timeout_seconds: u64,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
    let mut args = Args::parse();
    let timeout = Duration::from_secs(args.timeout_seconds);
    // Validate and pin the resolved address before any credential-bearing request. Peer logins
    // reuse args.http, so they inherit the same loopback check and cannot be DNS-rebound later.
    args.http = validate_http_base(&args.http, args.allow_insecure_http).await?;
    let base = args.http.trim_end_matches('/');
    let token = sdk_login(base, &args.identity, &args.credential, timeout).await?;
    info!("login ok");
    let pem = http_get(base, "/prontera/gate-key.pem", timeout).await?;
    let public_key = PublicKey::from_pkcs1_pem(&pem).context("gate public key")?;
    let serverlist = http_get(base, "/serverlist/v2/168/serverlist.json", timeout).await?;
    if !serverlist.starts_with("RO3_RECOVERY_JSON:") {
        bail!("server list is missing its recovery prefix");
    }
    info!("server list ok");

    let mut micro = Wire::connect(&args.micro, timeout).await?;
    handshake(&mut micro, &public_key).await?;
    let (engine_token, roles) = micro_login(&mut micro, &token).await?;
    info!(roles = roles.len(), "micro login ok");

    if args.micro_rank_range.is_some()
        || args.micro_rank_query.is_some()
        || args.micro_rank_surrounding.is_some()
    {
        rank_probe(&mut micro, &args).await?;
        return Ok(());
    }

    let mut game = Wire::connect(&args.game, timeout).await?;
    handshake(&mut game, &public_key).await?;
    game_connect(&mut game, engine_token, timeout).await?;
    info!("game gate connected");

    let role = match roles.first() {
        Some(role) => role.clone(),
        None => {
            let name = args
                .create_role
                .as_deref()
                .ok_or_else(|| anyhow!("account has no roles; pass --create-role NAME"))?;
            let created = create_role(&mut game, &args.identity, name, timeout).await?;
            info!(role = created.id, name = %created.name, "role created");
            created
        }
    };
    let (scene, credentials) = select_role(&mut game, &role, &args.identity, timeout).await?;
    if args
        .expect_scene
        .is_some_and(|expected| i64::from(expected) != scene)
    {
        bail!(
            "selected scene {scene}, expected {}",
            args.expect_scene.unwrap_or_default()
        );
    }
    if args.party {
        bind_gate(&mut micro, &credentials).await?;
        send_ready(&mut game, [true, false, false]).await?;
        scene_loaded(&mut game, scene, None, timeout).await?;
        party_e2e(&args, &mut game, &role, &credentials, &public_key, timeout).await?;
        return Ok(());
    }
    info!(role = role.id, scene, "role selected");
    bind_gate(&mut micro, &credentials).await?;
    send_ready(&mut game, [true, false, false]).await?;
    let (self_stats, scene_pending) =
        scene_loaded(&mut game, scene, args.expect_max_hp, timeout).await?;
    info!("scene loaded and self entity received");
    if let Some(mail_uid) = args.claim_mail.clone() {
        game.send_raw(
            31602,
            &ClaimMailReq {
                mail_uid: vec![mail_uid.clone()],
            },
        )
        .await?;
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if tokio::time::Instant::now() > deadline {
                bail!("no mail claim response");
            }
            let (msg_id, body) = game.next_game_message().await?;
            if msg_id != 31602 {
                continue;
            }
            let response = ClaimMailRsp::decode(body.as_slice())?;
            ensure!(
                response.result == args.claim_mail_expect_result
                    && response.mail_uid == vec![mail_uid.clone()],
                "mail claim response {response:?}, expected result={}",
                args.claim_mail_expect_result
            );
            info!(
                mail_uid,
                result = response.result,
                "mail claim response verified"
            );
            return Ok(());
        }
    }
    if let Some(job_id) = args.transform_job {
        game.send_raw(31176, &PlayerTransformJobReq { job_id })
            .await?;
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if tokio::time::Instant::now() > deadline {
                bail!("no job transform response");
            }
            let (msg_id, body) = game.next_game_message().await?;
            if msg_id != 31176 {
                continue;
            }
            let response = PlayerTransformJobResp::decode(body.as_slice())?;
            ensure!(
                response.result == args.transform_expect_result && response.job_id == job_id,
                "job transform response {response:?}, expected result={} job={job_id}",
                args.transform_expect_result
            );
            info!(
                job_id,
                result = response.result,
                "job transform response verified"
            );
            return Ok(());
        }
    }
    if args.card_level_up.is_some() && args.card_star_up.is_some() {
        bail!("--card-level-up and --card-star-up are separate requests");
    }
    if let Some(guid) = args.card_level_up {
        game.send_raw(
            31461,
            &CardLevelUpReq {
                source_type: 1,
                guid,
                ..Default::default()
            },
        )
        .await?;
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if tokio::time::Instant::now() > deadline {
                bail!("no card level-up response");
            }
            let (msg_id, body) = game.next_game_message().await?;
            if msg_id != 31461 {
                continue;
            }
            let response = CardLevelUpResp::decode(body.as_slice())?;
            ensure!(
                response.result == args.card_upgrade_expect_result && response.guid == guid,
                "card level-up response {response:?}, expected result={} guid={guid}",
                args.card_upgrade_expect_result
            );
            info!(
                guid,
                result = response.result,
                "card level-up response verified"
            );
            return Ok(());
        }
    }
    if let Some(guid) = args.card_star_up {
        game.send_raw(
            31462,
            &CardStarUpReq {
                source_type: 1,
                guid,
                ..Default::default()
            },
        )
        .await?;
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if tokio::time::Instant::now() > deadline {
                bail!("no card star-up response");
            }
            let (msg_id, body) = game.next_game_message().await?;
            if msg_id != 31462 {
                continue;
            }
            let response = CardStarUpResp::decode(body.as_slice())?;
            ensure!(
                response.result == args.card_upgrade_expect_result && response.guid == guid,
                "card star-up response {response:?}, expected result={} guid={guid}",
                args.card_upgrade_expect_result
            );
            info!(
                guid,
                result = response.result,
                "card star-up response verified"
            );
            return Ok(());
        }
    }
    if args.mail_e2e {
        mail_e2e(&args, &mut micro, role.id).await?;
        return Ok(());
    }
    let strengthen = if let Some(grid) = args.strengthen_grid {
        game.send_raw(
            31404,
            &StrengthenEquipmentReq {
                equip_pos: grid,
                strengthen_num: args.strengthen_num,
            },
        )
        .await?;
        info!(grid, "equipment strengthen sent");
        Some(StrengthenRun {
            grid,
            response: None,
            synced: false,
            stats_pushed: false,
        })
    } else {
        None
    };
    let refine = if let Some(grid) = args.refine_grid {
        let mut extra_items = Vec::new();
        for spec in &args.refine_extra {
            let (entry, count) = spec
                .split_once('=')
                .ok_or_else(|| anyhow!("bad refine extra {spec}: expected entry=count"))?;
            extra_items.push(RefineItemHelperStruct {
                item_entry: entry.parse()?,
                item_count: count.parse()?,
                ..Default::default()
            });
        }
        game.send_raw(
            31405,
            &RefineEquipmentReq {
                equip_pos: grid,
                extra_items,
            },
        )
        .await?;
        info!(grid, "equipment refine sent");
        Some(RefineRun {
            grid,
            response: None,
            synced: false,
            stats_pushed: false,
        })
    } else {
        None
    };
    let enchant = match (args.enchant_equip, args.enchant_scroll) {
        (Some(equip_entry), Some(scroll_entry)) => Some(EnchantRun {
            equip_entry,
            scroll_entry,
            equip_guid: 0,
            scroll_guid: 0,
            scroll_stack_before: 0,
            currency_before: Default::default(),
            worn: false,
            missing_scroll: args.enchant_missing_scroll,
            sent: false,
            response: None,
            bag_synced: false,
            bag_before_reply: false,
            equip_synced: false,
            equip_before_reply: false,
            power_change: None,
        }),
        (None, None) => None,
        _ => bail!("--enchant-equip and --enchant-scroll go together"),
    };
    if args.enchant_missing_scroll && enchant.is_none() {
        bail!("--enchant-missing-scroll needs --enchant-equip and --enchant-scroll");
    }
    let allocation = match &args.allocate_stats {
        Some(spec) => {
            let points = parse_stat_points(spec)?;
            let request = AllocateAttrPointReq {
                plan_index: args.stat_plan,
                points: points.clone(),
            };
            game.send_raw(31500, &request).await?;
            info!(?points, "stat allocation sent");
            Some(AllocationRun {
                plan_index: args.stat_plan,
                request: points,
                response: None,
                plan: None,
                stats_pushed: false,
                switch_to: args.switch_stat_plan,
                switch_response: None,
                switch_plan: None,
                sent_switch: false,
                rename: args.rename_stat_plan.clone(),
                rename_response: None,
                rename_plan: None,
                sent_rename: false,
            })
        }
        None => None,
    };
    if allocation.is_none() && (args.switch_stat_plan.is_some() || args.rename_stat_plan.is_some())
    {
        bail!("--switch-stat-plan and --rename-stat-plan need --allocate-stats");
    }

    let walk = WalkReq {
        pos: Some(ro3_proto::romsg::Vec3 {
            x: args.walk_x.unwrap_or(156.0),
            y: 0.0,
            z: 192.0,
        }),
        face: 0.0,
        speed_rate: 1.0,
        ..Default::default()
    };
    if args.expect_walk_refused {
        // 200 m is far beyond the walk allowance (speed 700 cm/s allows about 54 m).
        let far = WalkReq {
            pos: Some(ro3_proto::romsg::Vec3 {
                x: 356.0,
                y: 0.0,
                z: 192.0,
            }),
            face: 0.0,
            ..Default::default()
        };
        game.send_raw(31082, &far).await?;
        info!("far walk sent");
    }
    game.send_raw(31082, &walk).await?;
    game.send_raw_bytes(1, &[]).await?;
    // AOI pushes may arrive before the Pong; keep them for the observer instead of
    // dropping them on the floor.
    let deadline = tokio::time::Instant::now() + timeout;
    let mut pong = false;
    let mut pending = scene_pending;
    while tokio::time::Instant::now() < deadline {
        let (msg_id, payload) = game.next_game_message().await?;
        if msg_id == 1 {
            pong = true;
        } else {
            pending.push((msg_id, payload));
        }
        // SceneLoaded queues the login datasets just after the self frame. Wait for all
        // datasets as well as the Pong so a fast heartbeat cannot race ahead of the bag sync.
        if pong
            && [5066, 5067, 5009, 5007, 5024, 5056, 31502, 31503]
                .iter()
                .all(|id| pending.iter().any(|(pending_id, _)| pending_id == id))
        {
            break;
        }
    }
    if !pong {
        bail!("no Pong within the timeout");
    }
    info!("heartbeat ok");
    if !args.shop_expect_login_counts.is_empty() {
        check_shop_counts(&pending, &args.shop_expect_login_counts)?;
    }
    if !args.shop_buy.is_empty() {
        shop_exercise(&mut game, &args, pending, timeout).await?;
        return Ok(());
    }
    if args.chat_group.is_some() {
        run_chat(&mut game, &args, pending, timeout).await?;
        return Ok(());
    }
    if args.private_chat_send.is_some()
        || args.private_chat_history.is_some()
        || args.private_chat_delete.is_some()
    {
        private_chat_exercise(&mut game, &args, role.id, timeout).await?;
        return Ok(());
    }
    if args.dungeon_e2e {
        dungeon_e2e(&mut game, pending, timeout).await?;
        return Ok(());
    }
    if args.dungeon_enter_e2e {
        dungeon_enter_e2e(&mut game, timeout).await?;
        return Ok(());
    }
    if args.party_dungeon_e2e {
        party_dungeon_e2e(&args, &mut game, &role, &credentials, &public_key, timeout).await?;
        return Ok(());
    }
    if args.guild_e2e {
        guild_e2e(&args, &mut game, &public_key, timeout).await?;
        return Ok(());
    }
    if args.guild_home_e2e {
        guild_home_e2e(
            &args,
            &mut micro,
            &mut game,
            scene,
            &pending,
            &public_key,
            timeout,
        )
        .await?;
        return Ok(());
    }
    if args.territory_e2e {
        territory_e2e(&mut game, pending, timeout).await?;
        return Ok(());
    }
    if args.expect_walk_refused {
        let teleported = pending.iter().any(|(msg_id, payload)| {
            *msg_id == 31081
                && MovementChangeNtf::decode(payload.as_slice()).is_ok_and(|movement| {
                    movement.uid == role.id
                        && movement.trans_type
                            == MovementTransitionType::MoveTransForceTeleport as i32
                })
        });
        if !teleported {
            bail!("no walk refusal (31081 ForceTeleport) for the far walk");
        }
        println!("walk refused: teleported back");
    }
    if args.learn_skill.is_some()
        || args.load_skill.is_some()
        || args.expect_unlearned_skill.is_some()
    {
        skill_exercise(&mut game, &args, timeout).await?;
    }
    if args.player_asset {
        player_asset_exercise(&mut game, timeout).await?;
    }
    if args.npc_uid.is_some() {
        npc_exercise(&mut game, &args, timeout).await?;
        return Ok(());
    }
    let target = if let Some(name) = &args.expect_peer {
        Some(Target {
            name: Some(name.clone()),
            template: None,
            label: "peer",
        })
    } else if let Some(name) = &args.expect_npc {
        Some(Target {
            name: Some(name.clone()),
            template: None,
            label: "npc",
        })
    } else {
        args.expect_template.map(|template| Target {
            name: None,
            template: Some(template),
            label: "monster",
        })
    };
    let attack = args.attack_monster.map(|template| Attack {
        template,
        skill: args.attack_skill,
    });
    if args.cast_skill.is_some() && attack.is_none() {
        bail!("--cast-skill needs --attack-monster to name its target");
    }
    if args.expect_skill_cooldown && args.cast_skill.is_none() {
        bail!("--expect-skill-cooldown needs --cast-skill");
    }
    if args.boss_opener_skill.is_some() && attack.is_none() {
        bail!("--boss-opener-skill needs --attack-monster to name its target");
    }
    if args.boss_opener_message.is_some() && args.boss_opener_skill.is_none() {
        bail!("--boss-opener-message needs --boss-opener-skill");
    }
    if args
        .boss_opener_message
        .is_some_and(|message| !matches!(message, 31100 | 31106))
    {
        bail!("--boss-opener-message must be 31100 or 31106");
    }
    if args.cast_skill.is_some() && args.heal_skill.is_some() {
        bail!("--cast-skill and --heal-skill are separate casts");
    }
    if [args.cast_skill, args.heal_skill, args.buff_skill]
        .into_iter()
        .flatten()
        .count()
        > 1
    {
        bail!("--cast-skill, --heal-skill and --buff-skill are separate casts");
    }
    if args.use_item_map.is_some() && args.use_item.is_none() {
        bail!("--use-item-map needs --use-item");
    }
    if args.wait_after_item_use > 0 && args.use_item.is_none() {
        bail!("--wait-after-item-use needs --use-item");
    }
    let mut use_item_choice = std::collections::HashMap::new();
    for spec in &args.use_item_choice {
        let (index, count) = spec
            .split_once('=')
            .ok_or_else(|| anyhow!("bad --use-item-choice {spec}: expected INDEX=COUNT"))?;
        let index: i32 = index.parse()?;
        let count: i32 = count.parse()?;
        if index < 1 || count < 1 {
            bail!("--use-item-choice values must be positive");
        }
        use_item_choice.insert(index, count);
    }
    if !use_item_choice.is_empty() && args.use_item.is_none() {
        bail!("--use-item-choice needs --use-item");
    }
    if args.expect_item_buff.is_some() && args.use_item.is_none() {
        bail!("--expect-item-buff needs --use-item");
    }
    if args.expect_teleport && args.use_item.is_none() {
        bail!("--expect-teleport needs --use-item");
    }
    if args.combine_item.is_none() && (args.combine_count != 1 || !args.combine_cost.is_empty()) {
        bail!("--combine-count and --combine-cost need --combine-item");
    }
    if args.combine_count < 1 {
        bail!("--combine-count must be positive");
    }
    if args.expect_locked_decompose && (args.lock_item.is_none() || args.decompose_item.is_none()) {
        bail!("--expect-locked-decompose needs --lock-item and --decompose-item");
    }
    if args.auto_decompose_tab.is_none() && !args.auto_decompose_option.is_empty() {
        bail!("--auto-decompose-option needs --auto-decompose-tab");
    }
    if args.expect_auto_decompose && (args.auto_decompose_tab.is_none() || attack.is_none()) {
        bail!("--expect-auto-decompose needs --auto-decompose-tab and --attack-monster");
    }
    if args.decompose_item.is_none() && !args.decompose_return.is_empty() {
        bail!("--decompose-return needs --decompose-item");
    }
    let mut combine_cost = std::collections::BTreeMap::new();
    for value in &args.combine_cost {
        let Some((entry, count)) = value.split_once('=') else {
            bail!("--combine-cost must be ENTRY=COUNT");
        };
        let entry = entry
            .parse::<i32>()
            .map_err(|_| anyhow!("bad combine cost entry"))?;
        let count = count
            .parse::<i32>()
            .map_err(|_| anyhow!("bad combine cost count"))?;
        if count < 1 {
            bail!("--combine-cost counts must be positive");
        }
        combine_cost.insert(entry, count);
    }
    let mut craft_material = std::collections::BTreeMap::new();
    for value in &args.craft_material {
        let Some((entry, count)) = value.split_once('=') else {
            bail!("--craft-material must be ENTRY=COUNT");
        };
        let entry = entry
            .parse::<i32>()
            .map_err(|_| anyhow!("bad craft material entry"))?;
        let count = count
            .parse::<i32>()
            .map_err(|_| anyhow!("bad craft material count"))?;
        if count < 1 {
            bail!("--craft-material counts must be positive");
        }
        craft_material.insert(entry, count);
    }
    if args.equip_plan_cycle && args.equip_item.is_none() {
        bail!("--equip-plan-cycle needs --equip-item");
    }
    if args.card_cycle.is_some() && args.equip_item.is_none() {
        bail!("--card-cycle needs --equip-item");
    }
    if args.card_transfer_cycle.is_some() && args.card_cycle.is_none() {
        bail!("--card-transfer-cycle needs --card-cycle");
    }
    if args.card_plan_cycle && (args.card_cycle.is_none() || args.card_transfer_cycle.is_some()) {
        bail!("--card-plan-cycle needs an ordinary --card-cycle without --card-transfer-cycle");
    }
    if !args.craft_material.is_empty() && args.craft_rank.is_none() {
        bail!("--craft-material needs --craft-rank");
    }
    let craft = match (args.craft_rank, args.craft_subtype) {
        (Some(rank), Some(subtype)) => Some(CraftRun {
            rank,
            subtype,
            materials: craft_material,
            sent: false,
            response: None,
            bag_synced: false,
            bag_before_reply: false,
            equip_synced: false,
        }),
        (None, None) => None,
        _ => bail!("--craft-rank and --craft-subtype go together"),
    };
    if args.expect_periodic_damage && args.buff_skill.is_none() {
        bail!("--expect-periodic-damage needs --buff-skill");
    }
    if args.expect_periodic_heal && args.buff_skill.is_none() {
        bail!("--expect-periodic-heal needs --buff-skill");
    }
    if args.expect_halo_buff.is_some() && args.buff_skill.is_none() {
        bail!("--expect-halo-buff needs --buff-skill");
    }
    if args.expect_control_state.is_some() && args.buff_skill.is_none() {
        bail!("--expect-control-state needs --buff-skill");
    }
    if args
        .expect_control_state
        .is_some_and(|state| !(1..32).contains(&state))
    {
        bail!("--expect-control-state must be a 1-based SpecialStatusConfig ordinal below 32");
    }
    if args.expect_control_cleared && args.expect_control_state.is_none() {
        bail!("--expect-control-cleared needs --expect-control-state");
    }
    if args.expect_control_refusal && args.expect_control_state.is_none() {
        bail!("--expect-control-refusal needs --expect-control-state");
    }
    if args.buff_skill.is_some() && args.expect_monster_buff.is_some() && attack.is_none() {
        bail!("--expect-monster-buff needs --attack-monster to name the hostile target");
    }
    if args.expect_monster_speed.is_some() && args.expect_monster_buff.is_none() {
        bail!("--expect-monster-speed needs --expect-monster-buff");
    }
    if args.expect_monster_stun && (args.buff_skill.is_none() || attack.is_none()) {
        bail!("--expect-monster-stun needs --buff-skill and --attack-monster");
    }
    let decompose_returns = args
        .decompose_return
        .iter()
        .map(|spec| {
            let (entry, count) = spec
                .split_once('=')
                .ok_or_else(|| anyhow!("decompose return `{spec}` is not ENTRY=COUNT"))?;
            Ok((
                entry
                    .trim()
                    .parse::<i32>()
                    .context("decompose return entry")?,
                count
                    .trim()
                    .parse::<i64>()
                    .context("decompose return count")?,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    let auto_decompose_setting = args
        .auto_decompose_tab
        .map(|tab_id| {
            let mut option_setting = HashMap::new();
            for spec in &args.auto_decompose_option {
                let (condition, options) = spec.split_once('=').ok_or_else(|| {
                    anyhow!("auto-decompose option `{spec}` is not CONDITION=OPTIONS")
                })?;
                let condition = condition
                    .trim()
                    .parse::<i32>()
                    .context("auto-decompose condition")?;
                let options = options
                    .split(',')
                    .map(|value| value.trim().parse::<i32>().context("auto-decompose option"))
                    .collect::<Result<Vec<_>>>()?;
                option_setting.insert(condition, ro3_proto::romsg::OptionGroup { options });
            }
            Ok::<_, anyhow::Error>(ItemAutoDecomposeSettingReq {
                tab_id,
                option_setting,
                is_open: true,
            })
        })
        .transpose()?;
    if target.is_some()
        || attack.is_some()
        || allocation.is_some()
        || args.heal_skill.is_some()
        || args.buff_skill.is_some()
        || args.decompose_item.is_some()
        || args.lock_item.is_some()
        || args.auto_decompose_tab.is_some()
        || args.appraise_item.is_some()
        || args.enchant_equip.is_some()
        || args.card_cycle.is_some()
        || args.stay_seconds > 0
    {
        let stay = Duration::from_secs(args.stay_seconds);
        let stay = if target.is_some()
            || attack.is_some()
            || allocation.is_some()
            || args.heal_skill.is_some()
            || args.buff_skill.is_some()
            || args.decompose_item.is_some()
            || args.lock_item.is_some()
            || args.auto_decompose_tab.is_some()
            || args.appraise_item.is_some()
            || args.strengthen_grid.is_some()
            || args.refine_grid.is_some()
            || args.enchant_equip.is_some()
            || args.card_cycle.is_some()
        {
            stay.max(timeout)
        } else {
            stay
        };
        observe(
            &mut game,
            Observation {
                target: target.as_ref(),
                attack,
                boss_opener_skill: args.boss_opener_skill,
                boss_opener_message: args.boss_opener_message,
                cast_skill: args.cast_skill,
                expect_skill_targets: args.expect_skill_targets,
                expect_item: args.expect_item,
                expect_currency: args.expect_currency,
                sort_bag: args.sort_bag,
                use_item: args.use_item,
                use_item_count: args.use_item_count,
                expect_item_reward: args.expect_item_reward,
                use_item_map: args.use_item_map,
                use_item_choice,
                wait_after_item_use: args.wait_after_item_use,
                expect_teleport: args.expect_teleport,
                expect_item_buff: args.expect_item_buff,
                appraise_item: args.appraise_item.map(|entry| AppraiseRun {
                    entry,
                    guid: 0,
                    sent: false,
                    response: None,
                    synced: false,
                    synced_item: None,
                }),
                combine_item: args.combine_item.map(|entry| CombineRun {
                    entry,
                    count: args.combine_count,
                    costs: combine_cost,
                    sent: false,
                    response: None,
                    synced: false,
                    stack_before: 0,
                }),
                decompose_item: args.decompose_item.map(|entry| DecomposeRun {
                    entry,
                    expected_returns: decompose_returns,
                    expect_locked: args.expect_locked_decompose,
                    guid: 0,
                    stack_before: 0,
                    sent: false,
                    response: None,
                    synced: false,
                }),
                lock_item: args.lock_item.map(|entry| LockRun {
                    entry,
                    keep_locked: args.expect_locked_decompose,
                    phase: 0,
                    guid: 0,
                    sent: false,
                    response: None,
                    synced: false,
                    synced_locked: None,
                }),
                auto_decompose_setting: auto_decompose_setting.map(|setting| AutoDecomposeRun {
                    setting,
                    sent: false,
                    response: None,
                    synced: false,
                }),
                expect_auto_decompose: args.expect_auto_decompose,
                equip_item: args.equip_item,
                heal_skill: args.heal_skill,
                buff_skill: args.buff_skill,
                allocation,
                strengthen: strengthen.map(|run| StrengthenRun {
                    grid: run.grid,
                    response: None,
                    synced: false,
                    stats_pushed: false,
                }),
                refine: refine.map(|run| RefineRun {
                    grid: run.grid,
                    response: None,
                    synced: false,
                    stats_pushed: false,
                }),
                plan: args.equip_plan_cycle.then(PlanRun::default),
                card: args.card_cycle.map(|entry| CardRun {
                    entry,
                    transfer_entry: args.card_transfer_cycle.unwrap_or(0),
                    ..Default::default()
                }),
                card_plan: args.card_plan_cycle.then(CardPlanRun::default),
                craft,
                enchant,
                pending: &pending,
                stay,
                own_role: role.id,
                hp_before: self_stats.hp,
                self_max_hp: self_stats.max_hp,
                equip_hp_gain: args.equip_hp_gain,
                expect_movement: args.expect_monster_move,
                expect_chase: args.expect_monster_chase,
                expect_hit: args.expect_hit,
                expect_shield_hit: args.expect_shield_hit,
                expect_periodic_damage: args.expect_periodic_damage,
                expect_periodic_heal: args.expect_periodic_heal,
                expect_halo_buff: args.expect_halo_buff,
                expect_peer_buff: args.expect_peer_buff,
                expect_control_state: args.expect_control_state,
                expect_control_cleared: args.expect_control_cleared,
                expect_control_refusal: args.expect_control_refusal,
                expect_skill_cooldown: args.expect_skill_cooldown,
                expect_monster_buff: args.expect_monster_buff,
                expect_monster_speed: args.expect_monster_speed,
                expect_monster_stun: args.expect_monster_stun,
                forbid_scene_churn: args.forbid_scene_churn,
            },
        )
        .await?;
    }
    if let Some(expected) = args.expect_mvp_bank.as_deref() {
        mvp_bank_probe(&mut game, role.id, expected, timeout).await?;
    }
    if args.expect_afk {
        wild_afk_probe(&mut game, timeout).await?;
    }
    if args.expect_life_forge {
        life_forge_probe(&mut game, timeout).await?;
    }
    if args.expect_gathering {
        gathering_probe(
            &mut game,
            args.gathering_uid,
            args.gathering_interaction,
            scene,
            timeout,
        )
        .await?;
    }
    if args.expect_life_title {
        life_title_probe(&mut game, timeout).await?;
    }
    if args.expect_rift_tracker {
        rift_tracker_probe(&mut game, timeout).await?;
    }
    if args.expect_casual_profile {
        casual_profile_probe(&mut game, timeout).await?;
    }
    if let Some(delay) = args.reconnect_after_seconds {
        tokio::time::sleep(Duration::from_secs(delay)).await;
        let mut old_game = if args.reconnect_half_open {
            Some(game)
        } else {
            drop(game);
            None
        };
        let mailbox = credentials.mailbox.clone();
        let auth = credentials.auth;
        let mut replacement = Wire::connect(&args.game, timeout).await?;
        handshake(&mut replacement, &public_key).await?;
        replacement
            .send(
                3,
                &ConnectServerReq {
                    r#type: 1,
                    entity_info: Some(mailbox.clone()),
                    auth: Some(msgpack_binary(auth)),
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await?;
        if args.reconnect_stale_auth {
            let _rotated =
                read_reconnect_handshake(&mut replacement, &credentials, role.id).await?;
            drop(replacement);
            let mut stale = Wire::connect(&args.game, timeout).await?;
            handshake(&mut stale, &public_key).await?;
            stale
                .send(
                    3,
                    &ConnectServerReq {
                        r#type: 1,
                        entity_info: Some(mailbox),
                        auth: Some(msgpack_binary(auth)),
                        ..Default::default()
                    }
                    .encode_to_vec(),
                )
                .await?;
            let (index, body) = stale.recv().await?;
            assert_eq!(index, 1);
            assert_eq!(
                ConnectServerResp::decode(body.as_slice())?.r#type,
                connect_server_resp::RespType::ReconnectRefused as i32
            );
            println!("reconnect refused: stale auth");
            return Ok(());
        }
        let rotated = read_reconnect_handshake(&mut replacement, &credentials, role.id).await?;
        if let Some(old_game) = old_game.as_mut() {
            loop {
                let (index, body) = old_game.recv().await?;
                if index == 5 {
                    assert_eq!(
                        ro3_proto::phonest::DisconnectClientInfo::decode(body.as_slice())?.reason,
                        10
                    );
                    println!("old transport retired: reason=10");
                    break;
                }
            }
        }
        let mut replacement_micro = Wire::connect(&args.micro, timeout).await?;
        handshake(&mut replacement_micro, &public_key).await?;
        bind_gate(&mut replacement_micro, &rotated).await?;
        if args.reconnect_false_ready {
            send_ready(&mut replacement, [false, true, true]).await?;
            loop {
                let (index, body) = replacement.recv().await?;
                if index == 5 {
                    assert_eq!(
                        ro3_proto::phonest::DisconnectClientInfo::decode(body.as_slice())?.reason,
                        16
                    );
                    break;
                }
            }
            println!("false ready: reason=16");
            return Ok(());
        }
        if !args.reconnect_skip_ready {
            send_ready(&mut replacement, [true, true, true]).await?;
        }
        let order = read_reconnect_resync(
            &mut replacement,
            role.id,
            args.expect_peer.as_deref(),
            args.expect_npc.as_deref(),
            args.expect_template,
        )
        .await?;
        println!("reconnect resync: {order}");
        replacement
            .send_raw(
                31082,
                &WalkReq {
                    pos: Some(ro3_proto::romsg::Vec3 {
                        x: 156.0,
                        y: 0.0,
                        z: 192.0,
                    }),
                    face: 0.0,
                    ..Default::default()
                },
            )
            .await?;
        replacement.send_raw_bytes(1, &[]).await?;
        loop {
            let (msg_id, _) = replacement.next_game_message().await?;
            if msg_id == 1 {
                break;
            }
        }
        println!("replacement movement/heartbeat ok");
        if args.reconnect_hold_seconds > 0 {
            tokio::time::sleep(Duration::from_secs(args.reconnect_hold_seconds)).await;
        }
    }
    println!(
        "OK identity={} role={} ({}) scene={}",
        args.identity, role.id, role.name, scene
    );
    Ok(())
}

struct GateCredentials {
    entity_id: String,
    mailbox: Vec<u8>,
    auth: [u8; 16],
    gate_auth: [u8; 16],
}

async fn next_skill_message(game: &mut Wire, expected: u32, timeout: Duration) -> Result<Vec<u8>> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let (msg_id, body) = tokio::time::timeout_at(deadline, game.next_game_message())
            .await
            .context("skill message deadline")??;
        if msg_id == expected {
            return Ok(body);
        }
    }
}

fn skill_level(spec: &str) -> Result<(i32, i32)> {
    let (group, level) = spec
        .split_once(':')
        .ok_or_else(|| anyhow!("bad skill {spec}"))?;
    Ok((group.parse()?, level.parse()?))
}

async fn expect_public_scene_sync(wire: &mut Wire, label: &str, timeout: Duration) -> Result<()> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let (msg_id, body) = tokio::time::timeout_at(deadline, wire.next_game_message())
            .await
            .with_context(|| format!("{label}: public scene sync deadline"))??;
        ensure!(
            msg_id != 30401,
            "{label}: public map sent private dungeon base info: {body:?}"
        );
        if msg_id == 5066 {
            return Ok(());
        }
    }
}

async fn enter_guild_home_checked(
    game: &mut Wire,
    guild_id: i64,
    expected_instance: Option<i64>,
    label: &str,
    timeout: Duration,
) -> Result<i64> {
    game.send_raw(32256, &GuildEnterHomeReq::default()).await?;
    let response =
        GuildEnterHomeResp::decode(next_skill_message(game, 32256, timeout).await?.as_slice())?;
    ensure!(
        response.result == 0,
        "{label}: guild home enter refused: {response:?}"
    );
    ensure!(
        response.guild_scene_id > 0,
        "{label}: guild home returned no private instance id: {response:?}"
    );
    if let Some(instance_id) = expected_instance {
        ensure!(
            response.guild_scene_id == instance_id,
            "{label}: guild home did not reuse instance {instance_id}: {response:?}"
        );
    }
    let switch =
        SwitchSceneLineResp::decode(next_skill_message(game, 70010, timeout).await?.as_slice())?;
    ensure!(
        switch.scene_entry == GUILD_HOME_SCENE,
        "{label}: wrong guild home scene: {switch:?}"
    );
    game.send_raw(
        30005,
        &SceneLoadedReq {
            scene_id: GUILD_HOME_SCENE,
            ..Default::default()
        },
    )
    .await?;
    let loaded =
        SceneLoadedResp::decode(next_skill_message(game, 30005, timeout).await?.as_slice())?;
    ensure!(
        loaded.result == 0,
        "{label}: guild home scene load refused: {loaded:?}"
    );
    let base =
        DungeonBaseInfoNotify::decode(next_skill_message(game, 30401, timeout).await?.as_slice())?;
    ensure!(
        base.dungeon_entry == GUILD_HOME_SCENE,
        "{label}: guild home base entry mismatch: {base:?}"
    );
    ensure!(
        base.dungeon_id == response.guild_scene_id && base.dungeon_id > 0,
        "{label}: guild home base instance mismatch: {base:?} vs {}",
        response.guild_scene_id
    );
    ensure!(
        base.stage == 1,
        "{label}: guild home base stage mismatch: {base:?}"
    );
    let init_data = base
        .init_data
        .as_ref()
        .context(format!("{label}: guild home base omitted init data"))?;
    ensure!(
        init_data.multi_dungeon_init_data.is_none(),
        "{label}: guild home reused public/multi-dungeon init data: {init_data:?}"
    );
    let home = init_data.guild_home_init_data.as_ref().context(format!(
        "{label}: guild home base omitted GuildHomeInitData"
    ))?;
    ensure!(
        home.guild_id == guild_id,
        "{label}: guild home guild_id mismatch: {home:?} expected {guild_id}"
    );
    Ok(response.guild_scene_id)
}

async fn leave_guild_home_checked(
    game: &mut Wire,
    expected_scene: i64,
    label: &str,
    timeout: Duration,
) -> Result<()> {
    game.send_raw(30402, &LeaveDungeonReq::default()).await?;
    let response =
        LeaveDungeonRsp::decode(next_skill_message(game, 30402, timeout).await?.as_slice())?;
    ensure!(
        response.result == 0,
        "{label}: guild home leave refused: {response:?}"
    );
    let switch =
        SwitchSceneLineResp::decode(next_skill_message(game, 70010, timeout).await?.as_slice())?;
    ensure!(
        switch.scene_entry == expected_scene,
        "{label}: guild home returned to wrong scene: {switch:?}"
    );
    game.send_raw(
        30005,
        &SceneLoadedReq {
            scene_id: expected_scene,
            ..Default::default()
        },
    )
    .await?;
    let loaded =
        SceneLoadedResp::decode(next_skill_message(game, 30005, timeout).await?.as_slice())?;
    ensure!(
        loaded.result == 0,
        "{label}: guild home return scene load refused: {loaded:?}"
    );
    expect_public_scene_sync(game, label, timeout).await?;
    Ok(())
}

async fn player_asset_exercise(game: &mut Wire, timeout: Duration) -> Result<()> {
    game.send_raw(1023, &PlayerAssetReq::default()).await?;
    let response =
        PlayerAssetResp::decode(next_skill_message(game, 1023, timeout).await?.as_slice())?;
    for required in [5, 6, 31] {
        ensure!(
            response.asset_type.contains(&required),
            "PlayerAsset response missing category {required}: {response:?}"
        );
    }
    println!("player assets ready: {:?}", response.asset_type);
    Ok(())
}

async fn dungeon_enter_e2e(game: &mut Wire, timeout: Duration) -> Result<()> {
    game.send_raw(
        30400,
        &EnterDungeonReq {
            scene_entry: 20222,
            ..Default::default()
        },
    )
    .await?;
    let response =
        EnterDungeonRsp::decode(next_skill_message(game, 30400, timeout).await?.as_slice())?;
    ensure!(response.result == 0, "dungeon enter refused: {response:?}");
    let switch =
        SwitchSceneLineResp::decode(next_skill_message(game, 70010, timeout).await?.as_slice())?;
    ensure!(
        switch.scene_entry == 20222,
        "wrong dungeon scene: {switch:?}"
    );
    game.send_raw(
        30005,
        &SceneLoadedReq {
            scene_id: 20222,
            ..Default::default()
        },
    )
    .await?;
    let loaded =
        SceneLoadedResp::decode(next_skill_message(game, 30005, timeout).await?.as_slice())?;
    ensure!(loaded.result == 0, "dungeon scene load refused: {loaded:?}");
    let base =
        DungeonBaseInfoNotify::decode(next_skill_message(game, 30401, timeout).await?.as_slice())?;
    ensure!(
        base.dungeon_entry == 20222 && base.dungeon_id > 0 && base.stage == 1,
        "dungeon base info mismatch: {base:?}"
    );
    let view =
        AoIViewChangeData::decode(next_skill_message(game, 31037, timeout).await?.as_slice())?;
    ensure!(
        view.bases
            .iter()
            .any(|entity| entity.entity_template_id == 150003),
        "private dungeon wave did not reach AOI: {view:?}"
    );

    game.send_raw(30402, &LeaveDungeonReq::default()).await?;
    let response =
        LeaveDungeonRsp::decode(next_skill_message(game, 30402, timeout).await?.as_slice())?;
    ensure!(response.result == 0, "dungeon leave refused: {response:?}");
    let switch =
        SwitchSceneLineResp::decode(next_skill_message(game, 70010, timeout).await?.as_slice())?;
    ensure!(
        switch.scene_entry == 10111,
        "wrong return scene: {switch:?}"
    );
    game.send_raw(
        30005,
        &SceneLoadedReq {
            scene_id: 10111,
            ..Default::default()
        },
    )
    .await?;
    let loaded =
        SceneLoadedResp::decode(next_skill_message(game, 30005, timeout).await?.as_slice())?;
    ensure!(loaded.result == 0, "return scene load refused: {loaded:?}");

    game.send_raw(
        30400,
        &EnterDungeonReq {
            scene_entry: 30333,
            init_data: Some(ro3_proto::romsg::DungeonInitData {
                multi_dungeon_init_data: Some(ro3_proto::romsg::MultiDungeonInitData {
                    multi_dungeon_id: 101,
                    mark_id: 1,
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        },
    )
    .await?;
    let response =
        EnterDungeonRsp::decode(next_skill_message(game, 30400, timeout).await?.as_slice())?;
    ensure!(
        response.result == 0,
        "multi-dungeon enter refused: {response:?}"
    );
    let switch =
        SwitchSceneLineResp::decode(next_skill_message(game, 70010, timeout).await?.as_slice())?;
    ensure!(
        switch.scene_entry == 30333,
        "wrong multi-dungeon scene: {switch:?}"
    );
    game.send_raw(
        30005,
        &SceneLoadedReq {
            scene_id: 30333,
            ..Default::default()
        },
    )
    .await?;
    let loaded =
        SceneLoadedResp::decode(next_skill_message(game, 30005, timeout).await?.as_slice())?;
    ensure!(
        loaded.result == 0,
        "multi-dungeon scene load refused: {loaded:?}"
    );
    let base =
        DungeonBaseInfoNotify::decode(next_skill_message(game, 30401, timeout).await?.as_slice())?;
    let init = base
        .init_data
        .and_then(|data| data.multi_dungeon_init_data)
        .context("multi-dungeon base info omitted init data")?;
    ensure!(
        init.multi_dungeon_id == 101 && init.mark_id == 1,
        "multi-dungeon init mismatch: {init:?}"
    );
    let view =
        AoIViewChangeData::decode(next_skill_message(game, 31037, timeout).await?.as_slice())?;
    ensure!(
        view.bases
            .iter()
            .any(|entity| entity.entity_template_id == 150003),
        "multi-dungeon boss did not reach AOI: {view:?}"
    );
    game.send_raw(30402, &LeaveDungeonReq::default()).await?;
    let response =
        LeaveDungeonRsp::decode(next_skill_message(game, 30402, timeout).await?.as_slice())?;
    ensure!(
        response.result == 0,
        "multi-dungeon leave refused: {response:?}"
    );
    let switch =
        SwitchSceneLineResp::decode(next_skill_message(game, 70010, timeout).await?.as_slice())?;
    ensure!(
        switch.scene_entry == 10111,
        "wrong multi-dungeon return: {switch:?}"
    );
    game.send_raw(
        30005,
        &SceneLoadedReq {
            scene_id: 10111,
            ..Default::default()
        },
    )
    .await?;
    let loaded =
        SceneLoadedResp::decode(next_skill_message(game, 30005, timeout).await?.as_slice())?;
    ensure!(
        loaded.result == 0,
        "multi-dungeon return load refused: {loaded:?}"
    );
    println!("dungeon enter/leave: private instance, wave, multi-boss and return verified");
    Ok(())
}

async fn dungeon_e2e(
    game: &mut Wire,
    pending: Vec<(u32, Vec<u8>)>,
    timeout: Duration,
) -> Result<()> {
    let (_, body) = pending
        .iter()
        .find(|(id, _)| *id == 5062)
        .context("login did not send 5062 dungeon progress")?;
    let login = DbMultiDungeonInfoIncrement::decode(body.as_slice())?;
    ensure!(
        login.sync_all_mark && login.dungeon_info.contains_key(&100),
        "login dungeon progress is incomplete: {login:?}"
    );

    game.send_raw(82590, &MultiDungeonSetJobPositionReq { job_position: 11 })
        .await?;
    let deadline = tokio::time::Instant::now() + timeout;
    let mut position_response = false;
    let mut position_sync = false;
    while tokio::time::Instant::now() < deadline && !(position_response && position_sync) {
        let (id, body) = tokio::time::timeout_at(deadline, game.next_game_message())
            .await
            .context("dungeon position deadline")??;
        if id == 82590 {
            let response = MultiDungeonSetJobPositionResp::decode(body.as_slice())?;
            ensure!(
                response.result == 0,
                "dungeon position refused: {response:?}"
            );
            position_response = true;
        } else if id == 5062 {
            let sync = DbMultiDungeonInfoIncrement::decode(body.as_slice())?;
            ensure!(
                sync.job_position == Some(11),
                "position sync mismatch: {sync:?}"
            );
            position_sync = true;
        }
    }
    ensure!(
        position_response && position_sync,
        "dungeon position did not sync"
    );

    game.send_raw(
        82592,
        &MultiDungeonSetJobPositionGuideFlagReq { guide_flag: true },
    )
    .await?;
    let deadline = tokio::time::Instant::now() + timeout;
    let mut guide_response = false;
    let mut guide_sync = false;
    while tokio::time::Instant::now() < deadline && !(guide_response && guide_sync) {
        let (id, body) = tokio::time::timeout_at(deadline, game.next_game_message())
            .await
            .context("dungeon guide deadline")??;
        if id == 82592 {
            let response = MultiDungeonSetJobPositionGuideFlagResp::decode(body.as_slice())?;
            ensure!(
                response.result == 0 && response.guide_flag,
                "dungeon guide refused: {response:?}"
            );
            guide_response = true;
        } else if id == 5062 {
            let sync = DbMultiDungeonInfoIncrement::decode(body.as_slice())?;
            ensure!(
                sync.first_setted == Some(true),
                "guide sync mismatch: {sync:?}"
            );
            guide_sync = true;
        }
    }
    ensure!(guide_response && guide_sync, "dungeon guide did not sync");

    game.send_raw(
        1023,
        &PlayerAssetReq {
            asset_type: vec![39],
            ..Default::default()
        },
    )
    .await?;
    let deadline = tokio::time::Instant::now() + timeout;
    let mut asset_response = false;
    let mut asset_sync = false;
    while tokio::time::Instant::now() < deadline && !(asset_response && asset_sync) {
        let (id, body) = tokio::time::timeout_at(deadline, game.next_game_message())
            .await
            .context("dungeon asset deadline")??;
        if id == 1023 {
            let response = PlayerAssetResp::decode(body.as_slice())?;
            ensure!(
                response.asset_type.contains(&39),
                "dungeon asset missing: {response:?}"
            );
            asset_response = true;
        } else if id == 5062 {
            let sync = DbMultiDungeonInfoIncrement::decode(body.as_slice())?;
            ensure!(
                sync.job_position == Some(11),
                "asset sync lost position: {sync:?}"
            );
            asset_sync = true;
        }
    }
    ensure!(
        asset_response && asset_sync,
        "dungeon asset did not replay 5062"
    );
    println!("dungeon progress: login/position/guide/asset replay verified");
    Ok(())
}

async fn skill_exercise(game: &mut Wire, args: &Args, timeout: Duration) -> Result<()> {
    if let Some(spec) = &args.learn_skill {
        let (group, level) = skill_level(spec)?;
        game.send_raw(
            31151,
            &SkillGrowthSkillPlanUpdateReq {
                plan: 0,
                level_up_list: HashMap::from([(
                    group,
                    SkillData {
                        skill_id: group,
                        skill_level: level,
                    },
                )]),
            },
        )
        .await?;
        let response = SkillGrowthSkillPlanUpdateResp::decode(
            next_skill_message(game, 31151, timeout).await?.as_slice(),
        )?;
        ensure!(response.result == 0, "skill learn refused: {response:?}");
        println!("skill learned: group={group} level={level}");
    }
    if let Some(spec) = &args.load_skill {
        let mut parts = spec.split(':');
        let group = parts.next().unwrap_or("").parse()?;
        let level = parts.next().unwrap_or("").parse()?;
        let socket_num = parts.next().unwrap_or("").parse()?;
        ensure!(parts.next().is_none(), "bad skill bar slot {spec}");
        game.send_raw(
            31153,
            &SkillLoadReq {
                op_type: SkillLoadOperation::SkillLoadOpLoad as i32,
                is_manual: true,
                socket_num,
                info: Some(SkillData {
                    skill_id: group,
                    skill_level: level,
                }),
                replace_info: None,
            },
        )
        .await?;
        let response =
            SkillLoadResp::decode(next_skill_message(game, 31153, timeout).await?.as_slice())?;
        ensure!(response.result == 0, "skill load refused: {response:?}");
        println!("skill loaded: group={group} level={level} slot={socket_num}");
    }
    if let Some(skill_id) = args.expect_unlearned_skill {
        game.send_raw(
            31102,
            &CastSkillReq {
                skill_id,
                ..Default::default()
            },
        )
        .await?;
        let response =
            CastSkillRsp::decode(next_skill_message(game, 31102, timeout).await?.as_slice())?;
        ensure!(
            response.result == 3002,
            "unlearned skill was not refused: {response:?}"
        );
        println!("unlearned skill refused: id={skill_id} result=3002");
    }
    Ok(())
}

async fn npc_exercise(game: &mut Wire, args: &Args, timeout: Duration) -> Result<()> {
    let uid = args.npc_uid.ok_or_else(|| anyhow!("missing NPC uid"))?;
    let query = QueryCurrentNpcReq {
        point_i_ds: args.npc_query_points.clone(),
        npc_config_id: 7010001,
    };
    let request = NpcInteractionReq {
        npc_uid: uid,
        interaction_id: args.npc_interaction,
        pos: Some(ro3_proto::romsg::Vec3 {
            x: 156.0,
            y: 0.0,
            z: 192.0,
        }),
        timestamp: 1234,
        scene_config_id: 0,
        target_scene_entry: args.npc_target_scene,
        ..Default::default()
    };
    game.send_raw(31047, &query).await?;
    game.send_raw(32700, &request).await?;
    let mut query_response = None;
    let mut interaction_response = None;
    let mut switch = None;
    let mut loaded = false;
    let mut settle_deadline = None;
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if settle_deadline.is_some_and(|settle| tokio::time::Instant::now() >= settle) {
            break;
        }
        let wait_deadline = settle_deadline
            .map(|settle| settle.min(deadline))
            .unwrap_or(deadline);
        let (msg_id, payload) = match tokio::time::timeout(
            wait_deadline.saturating_duration_since(tokio::time::Instant::now()),
            game.next_game_message(),
        )
        .await
        {
            Ok(message) => message?,
            Err(_) => break,
        };
        match msg_id {
            31047 => query_response = Some(QueryCurrentNpcResp::decode(payload.as_slice())?),
            32700 => {
                let response = NpcInteractionRsp::decode(payload.as_slice())?;
                interaction_response = Some(response);
            }
            70010 => switch = Some(SwitchSceneLineResp::decode(payload.as_slice())?),
            30005 if switch.is_some() => {
                loaded = SceneLoadedResp::decode(payload.as_slice())?.result == 0;
            }
            _ => {}
        }
        if switch.is_some() {
            if !loaded {
                game.send_raw(
                    30005,
                    &SceneLoadedReq {
                        scene_id: args.npc_target_scene,
                        view_max_count: 100,
                        ..Default::default()
                    },
                )
                .await?;
            } else {
                break;
            }
        } else if interaction_response.is_some()
            && query_response.is_some()
            && (args.npc_expect_result != 0 || args.npc_target_scene == 0)
        {
            settle_deadline = Some(tokio::time::Instant::now() + Duration::from_millis(200));
        }
    }
    let response = interaction_response.ok_or_else(|| anyhow!("no 32700 echo"))?;
    if response.result != args.npc_expect_result || response.req.as_ref() != Some(&request) {
        bail!("unexpected 32700 response: {response:?}");
    }
    let interaction_result = response.result;
    let response = query_response.ok_or_else(|| anyhow!("no 31047 response"))?;
    if response.point_i_ds != args.npc_expect_points {
        bail!("unexpected 31047 points: {:?}", response.point_i_ds);
    }
    let switched = switch
        .as_ref()
        .is_some_and(|switch| switch.result == 0 && switch.scene_entry == args.npc_target_scene);
    if switched != (args.npc_expect_result == 0 && args.npc_target_scene != 0) {
        bail!("unexpected scene switch: {switch:?}");
    }
    if switched && !loaded {
        bail!("destination 30005 was not acknowledged");
    }
    println!(
        "npc interaction: uid={uid} result={interaction_result} switch={switched} loaded={loaded}"
    );
    Ok(())
}

fn shop_entries(values: &[String]) -> Result<Vec<(i32, i32)>> {
    values
        .iter()
        .map(|value| {
            let (id, count) = value
                .split_once(':')
                .ok_or_else(|| anyhow!("bad shop pair {value}"))?;
            Ok((id.parse()?, count.parse()?))
        })
        .collect()
}

fn check_shop_counts(pending: &[(u32, Vec<u8>)], expected: &[String]) -> Result<()> {
    let sync = pending
        .iter()
        .rev()
        .find(|(id, _)| *id == 5024)
        .map(|(_, body)| DbShopInfoIncrement::decode(body.as_slice()))
        .transpose()?
        .ok_or_else(|| anyhow!("no 5024 shop sync"))?;
    let counts: Vec<_> = sync
        .commodity_buy_times
        .iter()
        .map(|(&id, field)| {
            let count = match field.value.as_ref() {
                Some(db_shop_info_increment::commodity_buy_times_field_increment::Value::All(
                    count,
                )) => *count,
                _ => bail!("5024 counter {id} is not a full value"),
            };
            Ok((id, count))
        })
        .collect::<Result<_>>()?;
    for (id, count) in shop_entries(expected)? {
        let actual = counts
            .iter()
            .find(|(known, _)| *known == id)
            .map_or(0, |(_, count)| *count);
        ensure!(
            actual == count,
            "5024 commodity {id}: expected {count}, got {actual}"
        );
    }
    Ok(())
}

async fn shop_exercise(
    game: &mut Wire,
    args: &Args,
    pending: Vec<(u32, Vec<u8>)>,
    timeout: Duration,
) -> Result<()> {
    use ro3_proto::romsg::BatchBuyCommodityItem;
    use std::collections::VecDeque;

    let purchases = shop_entries(&args.shop_buy)?;
    let mut publications = Vec::new();
    if !args.shop_expect_results.is_empty() && args.shop_expect_results.len() != purchases.len() {
        bail!("one --shop-expect-result is required per purchase");
    }
    let mut pending: VecDeque<_> = pending
        .into_iter()
        .filter(|(id, _)| !matches!(*id, 5024 | 5009))
        .collect();
    let deadline = tokio::time::Instant::now() + timeout;
    if args.shop_batch {
        game.send_raw(
            82340,
            &BatchBuyCommodityReq {
                items: purchases
                    .iter()
                    .map(|&(commodity_id, count)| BatchBuyCommodityItem {
                        commodity_id,
                        count,
                        price: 1,
                    })
                    .collect(),
                npc_id: 999,
            },
        )
        .await?;
        let mut results = None;
        let mut order = Vec::new();
        while results.is_none() {
            let (id, body) =
                tokio::time::timeout_at(deadline, shop_next(game, &mut pending)).await??;
            if matches!(id, 5024 | 5009) {
                publications.push((id, body.clone()));
            }
            order.push(id);
            if id == 82340 {
                results = Some(BatchBuyCommodityResp::decode(body.as_slice())?);
            }
        }
        let response = results.unwrap();
        ensure!(
            response.results.len() == purchases.len(),
            "bad batch result count"
        );
        for (index, (result, &(_, count))) in response.results.iter().zip(&purchases).enumerate() {
            let expected = args.shop_expect_results.get(index).copied().unwrap_or(0);
            ensure!(
                result.result == expected && result.count == count,
                "bad batch line {index}: {result:?}"
            );
            println!(
                "shop batch: commodity={} count={count} result={}",
                result.commodity_id, result.result
            );
        }
        let expected = response
            .results
            .iter()
            .find(|result| result.result != 0)
            .map_or(0, |result| result.result);
        ensure!(
            response.result == expected,
            "bad aggregate result: {}",
            response.result
        );
        if response.results.iter().any(|result| result.result == 0) {
            ensure!(order.contains(&5024), "5024 must precede 82340");
            ensure!(order.contains(&5009), "5009 must precede 82340");
        }
    } else {
        for (index, &(commodity_id, count)) in purchases.iter().enumerate() {
            game.send_raw(
                82332,
                &BuyCommodityReq {
                    commodity_id,
                    count,
                    price: 1,
                    npc_id: 999,
                },
            )
            .await?;
            let mut response = None;
            let mut order = Vec::new();
            while response.is_none() {
                let (id, body) =
                    tokio::time::timeout_at(deadline, shop_next(game, &mut pending)).await??;
                if matches!(id, 5024 | 5009) {
                    publications.push((id, body.clone()));
                }
                order.push(id);
                if id == 82332 {
                    let candidate = BuyCommodityResp::decode(body.as_slice())?;
                    if candidate.commodity_id == commodity_id {
                        response = Some(candidate);
                    }
                }
            }
            let response = response.unwrap();
            let expected = args.shop_expect_results.get(index).copied().unwrap_or(0);
            ensure!(
                response.result == expected && response.count == count,
                "bad buy response: {response:?}"
            );
            if response.result == 0 {
                ensure!(order.contains(&5024), "5024 must precede 82332");
                ensure!(order.contains(&5009), "5009 must precede 82332");
            } else {
                ensure!(
                    order.iter().all(|id| !matches!(*id, 5024 | 5009)),
                    "refusal published state"
                );
            }
            println!(
                "shop buy: commodity={commodity_id} count={count} result={}",
                response.result
            );
        }
    }
    let mut bag = None;
    let mut counts = publications.clone();
    loop {
        let Ok(Ok((id, body))) =
            tokio::time::timeout(Duration::from_millis(200), shop_next(game, &mut pending)).await
        else {
            break;
        };
        if id == 5009 {
            if let Ok(increment) = DbItemsInfoIncrement::decode(body.as_slice()) {
                bag = Some(increment);
            }
        } else if id == 5024 {
            counts.push((id, body));
        }
    }
    for (id, body) in publications {
        if id == 5009 {
            if let Ok(increment) = DbItemsInfoIncrement::decode(body.as_slice()) {
                bag = Some(increment);
            }
        }
    }
    for (entry, expected) in shop_entries(&args.shop_expect_bag)? {
        let bag = bag
            .as_ref()
            .ok_or_else(|| anyhow!("no post-purchase 5009"))?;
        let actual: i64 = bag
            .pack_info
            .values()
            .filter_map(|pack| match pack.value.as_ref() {
                Some(db_items_info_increment::pack_info_field_increment::Value::All(pack)) => {
                    Some(pack)
                }
                _ => None,
            })
            .flat_map(|pack| pack.items.values())
            .filter(|item| item.item_entry == entry)
            .map(|item| i64::from(item.stack))
            .sum();
        ensure!(
            actual == i64::from(expected),
            "bag entry {entry}: expected {expected}, got {actual}"
        );
    }
    check_shop_counts(&counts, &args.shop_expect_counts)?;
    println!("shop publication: 5024 and 5009 verified");
    Ok(())
}

async fn shop_next(
    game: &mut Wire,
    pending: &mut std::collections::VecDeque<(u32, Vec<u8>)>,
) -> Result<(u32, Vec<u8>)> {
    match pending.pop_front() {
        Some(message) => Ok(message),
        None => game.next_game_message().await,
    }
}

fn msgpack_binary(bytes: [u8; 16]) -> Vec<u8> {
    let mut out = Vec::new();
    write_msgpack(&mut out, &Value::Binary(bytes.to_vec())).expect("msgpack");
    out
}

fn nested_binary(value: &Value) -> Option<Vec<u8>> {
    let Value::Binary(encoded) = value else {
        return None;
    };
    let value = ro3_micro::msgpack::decode(encoded)?;
    match value {
        Value::Binary(bytes) => Some(bytes),
        Value::String(text) => Some(text.as_str()?.as_bytes().to_vec()),
        Value::Array(_) => Some(encoded.clone()),
        _ => None,
    }
}

async fn bind_gate(wire: &mut Wire, credentials: &GateCredentials) -> Result<()> {
    let params = Value::Map(vec![
        (
            Value::String("Id".into()),
            Value::String(credentials.entity_id.clone().into()),
        ),
        (
            Value::String("Auth".into()),
            Value::Binary(credentials.gate_auth.to_vec()),
        ),
    ]);
    check_ret(&call_micro(wire, 5001, "PhonestGate", "bind", &params).await?)?;
    Ok(())
}

async fn read_reconnect_handshake(
    wire: &mut Wire,
    previous: &GateCredentials,
    role_id: i64,
) -> Result<GateCredentials> {
    let (index, body) = wire.recv().await?;
    assert_eq!(index, 1);
    assert_eq!(ConnectServerResp::decode(body.as_slice())?.r#type, 3);
    let (index, body) = wire.recv().await?;
    assert_eq!(index, 4);
    let info = ChannelEntityInfo::decode(body.as_slice())?;
    assert_eq!(info.r#type.as_deref(), Some(b"ClientAvatar".as_slice()));
    assert_eq!(info.channel_id, Some(2));
    let value = ro3_micro::msgpack::decode(
        info.reconnect_info
            .as_deref()
            .ok_or_else(|| anyhow!("no reconnect info"))?,
    )
    .ok_or_else(|| anyhow!("bad reconnect info"))?;
    let mailbox = ro3_micro::msgpack::map_get(&value, "Mailbox")
        .and_then(nested_binary)
        .ok_or_else(|| anyhow!("no mailbox"))?;
    assert_eq!(mailbox, previous.mailbox);
    let auth = ro3_micro::msgpack::map_get(&value, "Auth")
        .and_then(nested_binary)
        .ok_or_else(|| anyhow!("no auth"))?;
    let auth: [u8; 16] = hex::decode(String::from_utf8(auth)?)?
        .try_into()
        .map_err(|_| anyhow!("bad auth"))?;
    assert_ne!(auth, previous.auth);
    let entity_id = String::from_utf8(info.entity_id.ok_or_else(|| anyhow!("no entity id"))?)?;
    assert_eq!(entity_id, previous.entity_id);
    assert_eq!(entity_id, format!("ava-{role_id}"));
    let (index, body) = wire.recv().await?;
    assert_eq!(index, 2);
    let message = EntityMessage::decode(body.as_slice())?;
    assert_eq!(
        message.method_name.as_deref(),
        Some(b"OnGetAuth".as_slice())
    );
    let mut cursor = message.parameters.as_slice();
    assert_eq!(
        rmpv::decode::read_value(&mut cursor)?.as_str(),
        Some(entity_id.as_str())
    );
    assert_eq!(rmpv::decode::read_value(&mut cursor)?.as_bool(), Some(true));
    assert_eq!(rmpv::decode::read_value(&mut cursor)?.as_bool(), Some(true));
    let Value::Binary(gate_auth) = rmpv::decode::read_value(&mut cursor)? else {
        bail!("gate auth not binary")
    };
    let gate_auth: [u8; 16] = gate_auth.try_into().map_err(|_| anyhow!("bad gate auth"))?;
    assert_ne!(gate_auth, previous.gate_auth);
    assert_ne!(gate_auth, auth);
    println!("reconnect handshake: 1->4->2; role={role_id}; auth rotated; mailbox unchanged; OnGetAuth(true,true,binary)");
    Ok(GateCredentials {
        entity_id,
        mailbox,
        auth,
        gate_auth,
    })
}

async fn read_reconnect_resync(
    wire: &mut Wire,
    role_id: i64,
    expect_peer: Option<&str>,
    expect_npc: Option<&str>,
    expect_template: Option<u64>,
) -> Result<String> {
    let (msg_id, body) = loop {
        let message = wire.next_game_message().await?;
        if message.0 == 1011 {
            break message;
        }
    };
    assert_eq!(msg_id, 1011);
    let login = ro3_proto::romsg::UserLoginReconnectRsp::decode(body.as_slice())?;
    assert_eq!(login.result, 0);
    assert_eq!(login.role_id, role_id);
    assert!(login.new_token.is_empty());
    let (msg_id, body) = wire.next_game_message().await?;
    assert_eq!(msg_id, 31005);
    let myself = EntitySelf::decode(body.as_slice())?
        .base
        .ok_or_else(|| anyhow!("no self entity"))?;
    assert_eq!(myself.uuid, role_id as u64);
    let (msg_id, _) = wire.next_game_message().await?;
    assert_eq!(msg_id, 31053);
    let mut buff_count = 0;
    let mut buff_packets = 0;
    let mut interrupted_casts = 0;
    let mut skill_cooldowns = 0;
    let mut item_cooldowns = 0;
    let (_msg_id, aoi_body) = loop {
        let (msg_id, body) = wire.next_game_message().await?;
        match msg_id {
            31037 => break (msg_id, body),
            31103 => {
                let ended = ro3_proto::romsg::SkillEndNotify::decode(body.as_slice())?;
                assert_eq!(ended.src_id, role_id);
                interrupted_casts += 1;
            }
            31113 => {
                let cooldowns = ro3_proto::romsg::SkillCdNotify::decode(body.as_slice())?;
                assert!(!cooldowns.infos.is_empty());
                skill_cooldowns += cooldowns.infos.len();
            }
            31325 => {
                let cooldowns = ro3_proto::romsg::ItemsCdNotify::decode(body.as_slice())?;
                assert!(!cooldowns.items.is_empty());
                item_cooldowns += cooldowns.items.len();
            }
            31104 => {
                let buffs = BuffUpdateNotify::decode(body.as_slice())?;
                assert!(buffs.is_view_sync);
                assert_eq!(buffs.unit_id, role_id);
                buff_packets += 1;
                buff_count += buffs.buffs.len();
            }
            other => bail!("unexpected reconnect presentation message {other}"),
        }
    };
    let view = AoIViewChangeData::decode(aoi_body.as_slice())?;
    assert_eq!(
        buff_packets, 1,
        "reconnect must send one authoritative view-sync"
    );
    assert!(view.b_reset);
    assert!(view.leave_aoi.is_empty());
    assert!(!view.bases.iter().any(|base| base.uuid == role_id as u64));
    if let Some(peer) = expect_peer {
        assert!(
            view.bases.iter().any(|base| base.name == peer),
            "missing current peer {peer}"
        );
    }
    if let Some(npc) = expect_npc {
        assert!(
            view.bases.iter().any(|base| base.name == npc),
            "missing current NPC {npc}"
        );
    }
    if let Some(template) = expect_template {
        assert!(
            view.bases
                .iter()
                .any(|base| base.entity_type == 1 && base.entity_template_id == template),
            "missing current monster {template}"
        );
    }
    Ok(format!(
        "1011->31005->31053->[31104 x{buff_count}]->31037 bases={}; reconnect presentation: interrupted={interrupted_casts} skill-cd={skill_cooldowns} item-cd={item_cooldowns}",
        view.bases.len()
    ))
}

async fn send_ready(wire: &mut Wire, flags: [bool; 3]) -> Result<()> {
    let mut args = Vec::new();
    for flag in flags {
        write_msgpack(&mut args, &Value::Boolean(flag))?;
    }
    wire.send_rpc("OnClientReadyInternal", &args).await
}

async fn read_party_reconnect_resync(
    wire: &mut Wire,
    role_id: i64,
    peer_role: i64,
    buff_guid: i64,
    timeout: Duration,
) -> Result<TeamTotalDetailInfo> {
    let (msg_id, body) = wire.next_game_message().await?;
    assert_eq!(msg_id, 1011);
    let login = ro3_proto::romsg::UserLoginReconnectRsp::decode(body.as_slice())?;
    assert_eq!(login.result, 0);
    assert_eq!(login.role_id, role_id);
    assert!(login.new_token.is_empty());
    let (msg_id, body) = wire.next_game_message().await?;
    assert_eq!(msg_id, 31005);
    let myself = EntitySelf::decode(body.as_slice())?
        .base
        .ok_or_else(|| anyhow!("no self entity"))?;
    assert_eq!(myself.uuid, role_id as u64);
    assert_ne!(myself.team_id, 0);
    let (msg_id, _) = wire.next_game_message().await?;
    assert_eq!(msg_id, 31053);
    let (msg_id, body) = wire.next_game_message().await?;
    assert_eq!(msg_id, 42048);
    let roster = TeamTotalDetailInfo::decode(body.as_slice())?;
    loop {
        let (msg_id, body) = tokio::time::timeout(timeout, wire.next_game_message()).await??;
        if msg_id == 31037 {
            let view = AoIViewChangeData::decode(body.as_slice())?;
            assert!(view.b_reset);
            assert!(!view.bases.iter().any(|base| base.uuid == role_id as u64));
            assert!(view.bases.iter().any(|base| {
                base.uuid == peer_role as u64
                    && base.buff_data.as_ref().is_some_and(|buffs| {
                        buffs
                            .add_buffs
                            .iter()
                            .any(|buff| buff.buff_guid == buff_guid && buff.config_id == 9001)
                    })
            }));
            return Ok(roster);
        }
    }
}

#[derive(Debug, Clone)]
struct RoleSummary {
    id: i64,
    name: String,
}

/// What `observe` waits to see in a 31037 view.
struct Target {
    name: Option<String>,
    template: Option<u64>,
    label: &'static str,
}

impl Target {
    fn description(&self) -> String {
        self.name
            .clone()
            .or_else(|| self.template.map(|template| template.to_string()))
            .unwrap_or_default()
    }
}

fn chat_frame(command: u32, body: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(8 + body.len());
    frame.extend_from_slice(&command.to_le_bytes());
    frame.extend_from_slice(&0i32.to_le_bytes());
    frame.extend_from_slice(body);
    frame
}

fn chat_push_text(payload: &[u8]) -> Result<Option<String>> {
    if payload.len() < 8 || u32::from_le_bytes(payload[..4].try_into().unwrap()) != 4 {
        return Ok(None);
    }
    Ok(NotifyNewTextChatMessage::decode(&payload[8..])?
        .msg
        .map(|text| text.content))
}

fn chat_tunnel_command(payload: &[u8]) -> Result<Option<(u32, &[u8])>> {
    if payload.len() < 8 {
        return Ok(None);
    }
    let command = u32::from_le_bytes(payload[..4].try_into().unwrap());
    Ok(Some((command, &payload[8..])))
}

async fn private_chat_exercise(
    game: &mut Wire,
    args: &Args,
    role_id: i64,
    timeout: Duration,
) -> Result<()> {
    let actions = usize::from(args.private_chat_send.is_some())
        + usize::from(args.private_chat_history.is_some())
        + usize::from(args.private_chat_delete.is_some());
    ensure!(actions == 1, "choose exactly one private-chat action");
    if let Some(target) = args.private_chat_send {
        let request = SendTextChatMessageRequest {
            receive_id: target.to_string(),
            chat_type: 1,
            content: args.private_chat_text.clone(),
            ..Default::default()
        };
        game.send_raw_bytes(77010, &chat_frame(3, &request.encode_to_vec()))
            .await?;
        let deadline = tokio::time::Instant::now() + timeout;
        let mut acknowledged = false;
        let mut pushed = false;
        while tokio::time::Instant::now() < deadline && !(acknowledged && pushed) {
            let (msg_id, payload) = game.next_game_message().await?;
            if msg_id != 77011 {
                continue;
            }
            let Some((command, body)) = chat_tunnel_command(&payload)? else {
                continue;
            };
            if command == 3 {
                let response = SendTextChatMessageResponse::decode(body)?;
                ensure!(
                    response.chat_result
                        && response.msg.as_ref().is_some_and(|message| {
                            message.content == args.private_chat_text
                                && message.sender_id == role_id.to_string()
                                && message.receive_id == target.to_string()
                        }),
                    "private send acknowledgement mismatch: {response:?}"
                );
                acknowledged = true;
            } else if command == 4 {
                let message = NotifyNewTextChatMessage::decode(body)?
                    .msg
                    .context("private self push has no message")?;
                ensure!(
                    message.content == args.private_chat_text
                        && message.sender_id == role_id.to_string()
                        && message.receive_id == target.to_string(),
                    "private self push mismatch: {message:?}"
                );
                pushed = true;
            }
        }
        ensure!(
            acknowledged && pushed,
            "private send did not acknowledge and push"
        );
        println!("private chat sent: target={target} committed=true");
        return Ok(());
    }
    if let Some(target) = args.private_chat_history {
        let request = GetHistoryMessageRequest {
            target_id: target.to_string(),
            chat_type: 1,
            count: 20,
            ..Default::default()
        };
        game.send_raw_bytes(77010, &chat_frame(11, &request.encode_to_vec()))
            .await?;
        let deadline = tokio::time::Instant::now() + timeout;
        let mut acknowledged = false;
        let mut handed_over = false;
        while tokio::time::Instant::now() < deadline && !(acknowledged && handed_over) {
            let (msg_id, payload) = game.next_game_message().await?;
            if msg_id != 77011 {
                continue;
            }
            let Some((command, body)) = chat_tunnel_command(&payload)? else {
                continue;
            };
            if command == 11 {
                let response = GetHistoryMessageResponse::decode(body)?;
                ensure!(
                    response.chat_result
                        && response.target_id == target.to_string()
                        && response.chat_type == 1
                        && response.remain_cnt == 0
                        && response.msg_list.is_empty(),
                    "private history acknowledgement mismatch: {response:?}"
                );
                acknowledged = true;
            } else if command == 4 {
                let message = NotifyNewTextChatMessage::decode(body)?
                    .msg
                    .context("private history push has no message")?;
                ensure!(
                    message.content == args.private_chat_text
                        && message.sender_id == target.to_string()
                        && message.receive_id == role_id.to_string(),
                    "private history push mismatch: {message:?}"
                );
                handed_over = true;
            }
        }
        ensure!(
            acknowledged && handed_over,
            "private history did not return the offline message"
        );
        game.send_raw_bytes(77010, &chat_frame(11, &request.encode_to_vec()))
            .await?;
        let deadline = tokio::time::Instant::now() + timeout;
        let mut repeated = false;
        while tokio::time::Instant::now() < deadline && !repeated {
            let (msg_id, payload) = game.next_game_message().await?;
            if msg_id != 77011 {
                continue;
            }
            let Some((command, body)) = chat_tunnel_command(&payload)? else {
                continue;
            };
            if command == 11 {
                let response = GetHistoryMessageResponse::decode(body)?;
                ensure!(response.chat_result, "repeated private history was refused");
                repeated = true;
            } else if command == 4 {
                bail!("private history replayed an already delivered message");
            }
        }
        ensure!(repeated, "no repeated private history response");
        if let Ok(Ok((msg_id, payload))) =
            tokio::time::timeout(Duration::from_millis(250), game.next_game_message()).await
        {
            if msg_id == 77011 && matches!(chat_tunnel_command(&payload)?, Some((4, _))) {
                bail!("private history replayed an already delivered message after the response");
            }
        }
        println!("private chat history: offline handover verified once");
        return Ok(());
    }
    let target = args
        .private_chat_delete
        .context("private chat action missing")?;
    let request = DeleteHistoryMessageRequest {
        target_id: target.to_string(),
        chat_type: 1,
        count: 20,
        ..Default::default()
    };
    game.send_raw_bytes(77010, &chat_frame(12, &request.encode_to_vec()))
        .await?;
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        let (msg_id, payload) = game.next_game_message().await?;
        if msg_id != 77011 {
            continue;
        }
        let Some((command, body)) = chat_tunnel_command(&payload)? else {
            continue;
        };
        if command == 12 {
            let response = DeleteHistoryMessageResponse::decode(body)?;
            ensure!(
                response.chat_result && response.chat_type == 1,
                "private history deletion refused: {response:?}"
            );
            println!("private chat delete: target={target} committed=true");
            return Ok(());
        }
    }
    bail!("no private history deletion response")
}

async fn run_chat(
    game: &mut Wire,
    args: &Args,
    pending: Vec<(u32, Vec<u8>)>,
    timeout: Duration,
) -> Result<()> {
    let group = args.chat_group.as_deref().expect("checked by caller");
    let departure_bag = pending
        .iter()
        .filter(|(id, _)| *id == 5009)
        .filter_map(|(_, payload)| DbItemsInfoIncrement::decode(payload.as_slice()).ok())
        .next_back();
    let mut pending: std::collections::VecDeque<_> = pending.into_iter().collect();
    game.send_raw(77001, &ro3_proto::romsg::ImsdkUserSigReq {})
        .await?;
    let deadline = tokio::time::Instant::now() + timeout;
    let mut signature = false;
    while !signature {
        let (id, payload) = match pending.pop_front() {
            Some(message) => message,
            None => tokio::time::timeout_at(deadline, game.next_game_message()).await??,
        };
        if id != 77001 {
            continue;
        }
        let response = ro3_proto::romsg::ImsdkUserSigRsp::decode(payload.as_slice())?;
        ensure!(
            response.result == 0
                && response.user_sig == "prontera"
                && response.sdk_app_id == 20047690
                && response.expire_time > 0,
            "bad IM signature response: {response:?}"
        );
        signature = true;
    }
    println!("chat signature: result=0 sdk_app_id=20047690");
    let join = ro3_proto::romsg::JoinChatChannelReq {
        group_id: group.into(),
    };
    game.send_raw(77002, &join).await?;
    let mut joined = false;
    let mut replay = Vec::new();
    while !joined {
        let (id, payload) = match pending.pop_front() {
            Some(message) => message,
            None => tokio::time::timeout_at(deadline, game.next_game_message()).await??,
        };
        if id == 77002 {
            let response = ro3_proto::romsg::JoinChatChannelRsp::decode(payload.as_slice())?;
            ensure!(
                response.result == 0 && response.req.as_ref() == Some(&join),
                "bad join ACK: {response:?}"
            );
            joined = true;
        } else if id == 77011 {
            if let Some(text) = chat_push_text(&payload)? {
                replay.push(text);
            }
        }
    }
    ensure!(
        !replay.contains(&args.chat_text),
        "unexpected replay before send"
    );
    println!("chat joined: group={group} replay={}", replay.len());
    game.send_raw(77002, &join).await?;
    let mut repeated = false;
    while !repeated {
        let (id, payload) = tokio::time::timeout_at(deadline, game.next_game_message()).await??;
        if id == 77002 {
            let response = ro3_proto::romsg::JoinChatChannelRsp::decode(payload.as_slice())?;
            ensure!(
                response.result == 0 && response.req.as_ref() == Some(&join),
                "repeated join was not ACKed"
            );
            repeated = true;
        }
        ensure!(
            id != 77011 || chat_push_text(&payload)?.is_none(),
            "repeated join replayed history"
        );
    }
    println!("chat repeated join: replay=0");
    if args.chat_send {
        let send = || SendTextChatMessageRequest {
            receive_id: group.into(),
            chat_type: 2,
            content: args.chat_text.clone(),
            extra_param: String::new(),
        };
        game.send_raw_bytes(77010, &chat_frame(3, &send().encode_to_vec()))
            .await?;
    }
    let mut pushes = replay.len();
    let mut acked = false;
    while (args.expect_chat.is_some() && pushes == replay.len()) || (args.chat_send && !acked) {
        let (id, payload) = tokio::time::timeout_at(deadline, game.next_game_message()).await??;
        if id == 77011 {
            if payload.len() >= 8
                && u32::from_le_bytes(payload[..4].try_into().unwrap()) == 3
                && args.chat_send
            {
                let response = SendTextChatMessageResponse::decode(&payload[8..])?;
                ensure!(
                    response.chat_result
                        && response
                            .msg
                            .as_ref()
                            .is_some_and(|msg| msg.content == args.chat_text),
                    "bad send ACK: {response:?}"
                );
                acked = true;
            } else if let Some(text) = chat_push_text(&payload)? {
                ensure!(
                    args.expect_chat
                        .as_ref()
                        .is_none_or(|expected| expected == &text),
                    "unexpected chat push: {text}"
                );
                pushes += 1;
            }
        }
    }
    if args.expect_chat.is_some() {
        ensure!(pushes > replay.len(), "no expected chat push");
        println!("chat push: text={} count={pushes}", args.chat_text);
    }
    if args.chat_send {
        let before = pushes;
        for content in ["界".repeat(501), "too-fast".into()] {
            game.send_raw_bytes(
                77010,
                &chat_frame(
                    3,
                    &SendTextChatMessageRequest {
                        receive_id: group.into(),
                        chat_type: 2,
                        content,
                        extra_param: String::new(),
                    }
                    .encode_to_vec(),
                ),
            )
            .await?;
            let mut refused = false;
            while !refused {
                let (id, payload) =
                    tokio::time::timeout_at(deadline, game.next_game_message()).await??;
                if id != 77011
                    || payload.len() < 8
                    || u32::from_le_bytes(payload[..4].try_into().unwrap()) != 3
                {
                    continue;
                }
                let response = SendTextChatMessageResponse::decode(&payload[8..])?;
                ensure!(
                    !response.chat_result && response.msg.is_none(),
                    "refusal ACK carried a message: {response:?}"
                );
                refused = true;
            }
        }
        tokio::time::timeout(Duration::from_millis(250), async {
            while let Ok(message) = game.next_entity_message().await {
                if message.parameters.len() >= 4
                    && u32::from_le_bytes(message.parameters[..4].try_into().unwrap()) == 77011
                    && chat_push_text(&message.parameters[4..])?.is_some()
                {
                    bail!("refused line was pushed")
                }
            }
            Ok::<_, anyhow::Error>(())
        })
        .await
        .ok();
        ensure!(pushes == before, "refused line changed push count");
        println!("chat refusal: over-length and over-rate accepted=false pushes=0");
    }
    if let Some(destination) = args.chat_depart_map {
        let guid = departure_bag
            .as_ref()
            .map(|bag| bag_item_guid(bag, 604))
            .filter(|guid| *guid > 0)
            .context("no Butterfly Wing for chat departure")?;
        game.send_raw(
            31323,
            &ItemUseReq {
                item_guid: guid,
                item_count: 1,
                item_param: vec![ro3_proto::romsg::ItemUseParamInfo {
                    var: Some(ItemUseParam::ButterflyWings(ButterflyWings {
                        map_id: destination,
                    })),
                }],
            },
        )
        .await?;
        let mut switched = false;
        while !switched {
            let (id, payload) =
                tokio::time::timeout_at(deadline, game.next_game_message()).await??;
            if id == 70010 {
                switched = SwitchSceneLineResp::decode(payload.as_slice())?.result == 0;
            }
        }
        game.send_raw(
            30005,
            &SceneLoadedReq {
                scene_id: i64::from(destination),
                view_max_count: 100,
                ..Default::default()
            },
        )
        .await?;
        let mut loaded = false;
        while !loaded {
            let (id, payload) =
                tokio::time::timeout_at(deadline, game.next_game_message()).await??;
            if id == 30005 {
                loaded = SceneLoadedResp::decode(payload.as_slice())?.result == 0;
            }
        }
        game.send_raw(77002, &join).await?;
        let mut refused = false;
        while !refused {
            let (id, payload) =
                tokio::time::timeout_at(deadline, game.next_game_message()).await??;
            if id == 77002 {
                refused =
                    ro3_proto::romsg::JoinChatChannelRsp::decode(payload.as_slice())?.result != 0;
            }
        }
        game.send_raw(
            77002,
            &ro3_proto::romsg::JoinChatChannelReq {
                group_id: format!("4_{destination}"),
            },
        )
        .await?;
        let mut clean = false;
        while !clean {
            let (id, payload) =
                tokio::time::timeout_at(deadline, game.next_game_message()).await??;
            if id == 77002 {
                clean =
                    ro3_proto::romsg::JoinChatChannelRsp::decode(payload.as_slice())?.result == 0;
            }
            ensure!(
                id != 77011 || chat_push_text(&payload)?.is_none(),
                "other-scene replay leaked old history"
            );
        }
        println!("chat departure: old membership refused scene={destination} old_replay=0");
        loop {
            match tokio::time::timeout(Duration::from_secs(2), game.next_game_message()).await {
                Ok(Ok((id, payload))) => ensure!(
                    id != 77011 || chat_push_text(&payload)?.is_none(),
                    "departed scene received a chat push"
                ),
                Ok(Err(error)) => return Err(error),
                Err(_) => break,
            }
        }
        println!("chat other scene: old_push=0");
    } else if !args.chat_send {
        tokio::time::timeout(Duration::from_millis(250), game.next_game_message())
            .await
            .ok();
    }
    Ok(())
}

const MAX_HTTP_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const MAX_HTTP_HEADER_BYTES: usize = 64 * 1024;
const MAX_QUEUED_MICRO_PUSHES: usize = 256;
const MAX_WIRE_BUFFER_BYTES: usize = 1024 * 1024 + 16 * 1024;

async fn sdk_login(
    base: &str,
    identity: &str,
    credential: &str,
    timeout: Duration,
) -> Result<String> {
    let body = format!(
        "identity={}&credential={}",
        urlencode(identity),
        urlencode(credential)
    );
    let request = format!(
        "POST /sdk/login HTTP/1.1\r\nHost: {}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        host_of(base),
        body.len(),
        body
    );
    let response = http_roundtrip(base, request.as_bytes(), timeout).await?;
    let json: serde_json::Value =
        serde_json::from_str(&response).context("login response is not JSON")?;
    if json.get("code").and_then(|code| code.as_i64()) != Some(0) {
        bail!("login refused: {json}");
    }
    json.pointer("/data/token")
        .and_then(|token| token.as_str())
        .map(str::to_string)
        .ok_or_else(|| anyhow!("login response has no token"))
}

async fn http_get(base: &str, path: &str, timeout: Duration) -> Result<String> {
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
        host_of(base)
    );
    http_roundtrip(base, request.as_bytes(), timeout).await
}

async fn http_post_json(
    base: &str,
    path: &str,
    operator_token: &str,
    body: &serde_json::Value,
    timeout: Duration,
) -> Result<String> {
    ensure!(
        !operator_token.contains(['\r', '\n']),
        "operator token contains an HTTP header delimiter"
    );
    let body = serde_json::to_vec(body)?;
    let mut request = format!(
        "POST {path} HTTP/1.1\r\nHost: {}\r\nx-prontera-operator: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        host_of(base),
        operator_token,
        body.len()
    )
    .into_bytes();
    request.extend_from_slice(&body);
    http_roundtrip(base, &request, timeout).await
}

async fn http_roundtrip(base: &str, request: &[u8], timeout: Duration) -> Result<String> {
    let (address, _, _) = parse_http_base(base)?;
    let operation = async {
        let mut stream = TcpStream::connect(&address)
            .await
            .with_context(|| format!("connecting to {address}"))?;
        stream.write_all(request).await?;
        stream.flush().await?;
        let mut response = Vec::new();
        let mut chunk = [0u8; 16 * 1024];
        loop {
            let read = stream.read(&mut chunk).await?;
            if read == 0 {
                break;
            }
            if response.len().saturating_add(read) > MAX_HTTP_RESPONSE_BYTES {
                bail!("HTTP response exceeds the {MAX_HTTP_RESPONSE_BYTES}-byte limit");
            }
            response.extend_from_slice(&chunk[..read]);
        }
        parse_http_response(&response)
    };
    tokio::time::timeout(timeout, operation)
        .await
        .context("HTTP request timed out")?
}

fn parse_http_response(response: &[u8]) -> Result<String> {
    let header_end =
        find_bytes(response, b"\r\n\r\n").ok_or_else(|| anyhow!("malformed HTTP response"))?;
    if header_end > MAX_HTTP_HEADER_BYTES {
        bail!("HTTP response headers exceed the {MAX_HTTP_HEADER_BYTES}-byte limit");
    }
    let headers =
        std::str::from_utf8(&response[..header_end]).context("non-UTF-8 HTTP response headers")?;
    if !headers.starts_with("HTTP/1.1 200") && !headers.starts_with("HTTP/1.0 200") {
        bail!("HTTP error: {}", headers.lines().next().unwrap_or(""));
    }
    let body = &response[header_end + 4..];
    for line in headers.lines().skip(1) {
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                let length = value
                    .trim()
                    .parse::<usize>()
                    .context("invalid Content-Length")?;
                if length > MAX_HTTP_RESPONSE_BYTES {
                    bail!("HTTP response exceeds the {MAX_HTTP_RESPONSE_BYTES}-byte limit");
                }
            }
        }
    }
    if headers
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        let decoded = decode_chunked(body, MAX_HTTP_RESPONSE_BYTES)?;
        String::from_utf8(decoded).context("non-UTF-8 HTTP response body")
    } else {
        String::from_utf8(body.to_vec()).context("non-UTF-8 HTTP response body")
    }
}

fn decode_chunked(mut body: &[u8], limit: usize) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let line_end = find_bytes(body, b"\r\n").ok_or_else(|| anyhow!("bad chunk header"))?;
        let line = &body[..line_end];
        let size_text = line.split(|byte| *byte == b';').next().unwrap_or_default();
        let size_text = std::str::from_utf8(size_text).context("chunk size")?.trim();
        if size_text.is_empty() || !size_text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            bail!("bad chunk size");
        }
        let size = usize::from_str_radix(size_text, 16).context("chunk size")?;
        body = &body[line_end + 2..];
        if size == 0 {
            return Ok(out);
        }
        if size > limit.saturating_sub(out.len()) {
            bail!("chunked HTTP response exceeds its limit");
        }
        let framed_size = size
            .checked_add(2)
            .ok_or_else(|| anyhow!("chunk overflow"))?;
        if body.len() < framed_size {
            bail!("truncated chunk");
        }
        if &body[size..framed_size] != b"\r\n" {
            bail!("chunk is missing its trailing CRLF");
        }
        out.extend_from_slice(&body[..size]);
        body = &body[framed_size..];
    }
}

fn find_bytes(bytes: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    let offset = bytes
        .windows(needle.len())
        .position(|window| window == needle)?;
    Some(offset)
}

/// Parses and resolves an HTTP base once. The returned canonical address pins the connection to
/// the checked IP, including for subsequent peer-client logins.
async fn validate_http_base(base: &str, allow_insecure: bool) -> Result<String> {
    let (authority, host, port) = parse_http_base(base)?;
    let mut resolved = tokio::net::lookup_host(&authority)
        .await
        .with_context(|| format!("resolving {host}:{port}"))?;
    let first = resolved
        .next()
        .ok_or_else(|| anyhow!("HTTP host resolved to no addresses"))?;
    for address in std::iter::once(first).chain(resolved) {
        if !allow_insecure && !address.ip().is_loopback() {
            bail!(
                "refusing to send credentials over plaintext HTTP to non-loopback host {host}; \
                 use HTTPS termination or pass --allow-insecure-http explicitly"
            );
        }
    }
    Ok(format!("http://{}", format_authority(first)))
}

fn format_authority(address: std::net::SocketAddr) -> String {
    address.to_string()
}

fn parse_http_base(base: &str) -> Result<(String, String, u16)> {
    let authority = base
        .strip_prefix("http://")
        .ok_or_else(|| anyhow!("only http:// URLs are supported by this smoke client"))?
        .trim_end_matches('/');
    if authority.is_empty()
        || authority.contains(['/', '?', '#', '@'])
        || authority.chars().any(char::is_whitespace)
        || authority.chars().any(|character| character.is_control())
    {
        bail!("invalid HTTP base URL {base:?}");
    }
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let (host, rest) = rest
            .split_once(']')
            .ok_or_else(|| anyhow!("invalid bracketed IPv6 HTTP host"))?;
        if !rest.is_empty() {
            let port = parse_http_port(
                rest.strip_prefix(':')
                    .ok_or_else(|| anyhow!("invalid HTTP port"))?,
            )?;
            (host.to_string(), port)
        } else {
            (host.to_string(), 80)
        }
    } else if authority.matches(':').count() == 1 {
        let (host, port) = authority.rsplit_once(':').unwrap();
        (host.to_string(), parse_http_port(port)?)
    } else {
        (authority.to_string(), 80)
    };
    if host.is_empty()
        || (!host.contains(':')
            && !host
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_')))
    {
        bail!("invalid HTTP host {host:?}");
    }
    let lookup_authority = match host.parse::<IpAddr>() {
        Ok(IpAddr::V6(_)) => format!("[{host}]:{port}"),
        _ => format!("{host}:{port}"),
    };
    Ok((lookup_authority, host, port))
}

fn parse_http_port(port: &str) -> Result<u16> {
    if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
        bail!("invalid HTTP port {port:?}");
    }
    port.parse().context("invalid HTTP port")
}

fn host_of(base: &str) -> String {
    base.strip_prefix("http://").unwrap_or(base).to_string()
}

fn urlencode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

#[derive(Clone, Debug)]
struct MicroPush {
    service: String,
    method: String,
    params: Value,
}

struct Wire {
    stream: TcpStream,
    converter: Option<StreamConverter>,
    plain: Vec<u8>,
    timeout: Duration,
    micro_pushes: VecDeque<MicroPush>,
}

impl Wire {
    async fn connect(address: &str, timeout: Duration) -> Result<Self> {
        let stream = tokio::time::timeout(timeout, TcpStream::connect(address))
            .await
            .context("connect timed out")?
            .with_context(|| format!("connecting to {address}"))?;
        stream.set_nodelay(true).ok();
        Ok(Self {
            stream,
            converter: None,
            plain: Vec::new(),
            timeout,
            micro_pushes: VecDeque::new(),
        })
    }

    fn queue_micro_push(&mut self, push: MicroPush) {
        if self.micro_pushes.len() >= MAX_QUEUED_MICRO_PUSHES {
            let dropped = self.micro_pushes.pop_front();
            warn!(
                dropped_method = dropped.as_ref().map(|push| push.method.as_str()),
                "Micro push queue is full; dropped oldest push"
            );
        }
        self.micro_pushes.push_back(push);
    }

    async fn send(&mut self, index: u16, body: &[u8]) -> Result<()> {
        let frame = ro3_net::encode_frame(index, body);
        if let Some(converter) = self.converter.as_mut() {
            let sealed = converter.seal(&frame).context("seal")?;
            self.stream.write_all(&sealed).await?;
        } else {
            self.stream.write_all(&frame).await?;
        }
        self.stream.flush().await?;
        Ok(())
    }

    async fn recv(&mut self) -> Result<(u16, Vec<u8>)> {
        loop {
            if let Some(frame) = self.take_frame()? {
                return Ok(frame);
            }
            let mut chunk = [0u8; 16 * 1024];
            let read = tokio::time::timeout(self.timeout, self.stream.read(&mut chunk))
                .await
                .context("read timed out")??;
            if read == 0 {
                bail!("connection closed");
            }
            if let Some(converter) = self.converter.as_mut() {
                let plain = converter.open(&chunk[..read]).context("open")?;
                if self.plain.len().saturating_add(plain.len()) > MAX_WIRE_BUFFER_BYTES {
                    bail!("wire buffer exceeds its limit");
                }
                self.plain.extend_from_slice(&plain);
            } else {
                if self.plain.len().saturating_add(read) > MAX_WIRE_BUFFER_BYTES {
                    bail!("wire buffer exceeds its limit");
                }
                self.plain.extend_from_slice(&chunk[..read]);
            }
        }
    }

    fn take_frame(&mut self) -> Result<Option<(u16, Vec<u8>)>> {
        if self.plain.len() < 6 {
            return Ok(None);
        }
        let length = i32::from_le_bytes(self.plain[..4].try_into().unwrap());
        if length < 2 || length as usize > 1024 * 1024 {
            bail!("bad frame length {length}");
        }
        let end = 4 + length as usize;
        if self.plain.len() < end {
            return Ok(None);
        }
        let index = u16::from_le_bytes(self.plain[4..6].try_into().unwrap());
        let body = self.plain[6..end].to_vec();
        self.plain.drain(..end);
        Ok(Some((index, body)))
    }

    async fn send_encrypted_handshake(&mut self, public_key: &PublicKey) -> Result<()> {
        let (received, token) = self.recv().await?;
        if received != 10 {
            bail!("expected EncryptToken (10), got {received}");
        }
        let token = EncryptToken::decode(token.as_slice())?.token;
        let session_key = random_bytes(20);
        let envelope = EncryptKey {
            head_padding: vec![0; 8],
            key: session_key.clone(),
            token,
            tail_padding: vec![0; 8],
        };
        let ciphertext = public_key
            .oaep_encrypt::<Sha1>(&envelope.encode_to_vec())
            .map_err(|error| anyhow!("RSA encrypt: {error}"))?;
        self.send(
            2,
            &EncryptKeyString {
                key_string: ciphertext,
            }
            .encode_to_vec(),
        )
        .await?;
        self.converter = Some(StreamConverter::new(&session_key));
        let (ack, _) = self.recv().await?;
        if ack != 11 {
            bail!("expected encryption ack (11), got {ack}");
        }
        Ok(())
    }

    async fn send_raw(&mut self, msg_id: u32, message: &impl Message) -> Result<()> {
        self.send_raw_bytes(msg_id, &message.encode_to_vec()).await
    }

    async fn send_raw_bytes(&mut self, msg_id: u32, body: &[u8]) -> Result<()> {
        let mut parameters = Vec::with_capacity(4 + body.len());
        parameters.extend_from_slice(&msg_id.to_le_bytes());
        parameters.extend_from_slice(body);
        self.send(
            GAME_ENTITY_MESSAGE_IN,
            &EntityMessage {
                parameters,
                ..Default::default()
            }
            .encode_to_vec(),
        )
        .await
    }

    async fn send_rpc(&mut self, method: &str, args: &[u8]) -> Result<()> {
        self.send(
            GAME_ENTITY_MESSAGE_IN,
            &EntityMessage {
                method_name: Some(method.as_bytes().to_vec()),
                parameters: args.to_vec(),
                ..Default::default()
            }
            .encode_to_vec(),
        )
        .await
    }

    async fn send_adaptor(&mut self, msg_id: u32, message: &impl Message) -> Result<()> {
        let mut args = Vec::new();
        write_msgpack(&mut args, &Value::Integer(msg_id.into()))?;
        write_msgpack(&mut args, &Value::Binary(message.encode_to_vec()))?;
        self.send_rpc("EZAdaptorCS", &args).await
    }

    async fn next_entity_message(&mut self) -> Result<EntityMessage> {
        loop {
            let (index, body) = self.recv().await?;
            match index {
                2 => return Ok(EntityMessage::decode(body.as_slice())?),
                4 => continue,
                5 => bail!("server sent DisconnectClient"),
                other => warn!(index = other, "unexpected frame"),
            }
        }
    }

    async fn next_game_message(&mut self) -> Result<(u32, Vec<u8>)> {
        loop {
            let message = self.next_entity_message().await?;
            if message.method_name.is_some() {
                continue;
            }
            if message.parameters.len() < 4 {
                continue;
            }
            let msg_id = u32::from_le_bytes(message.parameters[..4].try_into().unwrap());
            return Ok((msg_id, message.parameters[4..].to_vec()));
        }
    }
}

async fn handshake(wire: &mut Wire, public_key: &PublicKey) -> Result<()> {
    wire.send(1, &[]).await?;
    wire.send_encrypted_handshake(public_key).await
}

async fn micro_login(wire: &mut Wire, sdk_token: &str) -> Result<(Vec<u8>, Vec<RoleSummary>)> {
    let verify = call_micro(
        wire,
        1,
        "LoginService",
        "verifySdk",
        &Value::Map(vec![(
            Value::String("Ticket".into()),
            Value::String(sdk_token.into()),
        )]),
    )
    .await?;
    check_ret(&verify)?;
    let token = match map_get(&verify, "Token") {
        Some(Value::Binary(bytes)) => bytes.clone(),
        _ => bail!("verifySdk returned no Token"),
    };
    let roles_value = call_micro(
        wire,
        2,
        "LoginService",
        "getRoleInfo",
        &Value::Map(Vec::new()),
    )
    .await?;
    check_ret(&roles_value)?;
    let mut roles = Vec::new();
    if let Some(Value::Array(items)) = map_get(&roles_value, "RoleInfos") {
        for item in items {
            if let Some(Value::Binary(bytes)) = map_get(item, "baseInfo") {
                if let Ok(info) = RoleBaseInfo::decode(bytes.as_slice()) {
                    roles.push(RoleSummary {
                        id: info.id,
                        name: info.name,
                    });
                }
            }
        }
    }
    Ok((token, roles))
}

async fn call_micro(
    wire: &mut Wire,
    rid: u64,
    service: &str,
    method: &str,
    params: &Value,
) -> Result<Value> {
    let mut params_bytes = Vec::new();
    write_msgpack(&mut params_bytes, params)?;
    wire.send(
        MICRO_REQUEST,
        &MsRequest {
            rid: Some(rid),
            service: service.to_string(),
            method: method.to_string(),
            params: Some(params_bytes),
            ..Default::default()
        }
        .encode_to_vec(),
    )
    .await?;
    let timeout = wire.timeout;
    tokio::time::timeout(timeout, async {
        loop {
            let (index, body) = wire.recv().await?;
            if index == MICRO_PUSH {
                wire.queue_micro_push(decode_micro_push(&body)?);
                continue;
            }
            if index != MICRO_RESPONSE {
                warn!(index, "micro frame ignored");
                continue;
            }
            let response = MsResponse::decode(body.as_slice())?;
            if response.rid.unwrap_or(0) != rid {
                continue;
            }
            let value = ro3_micro::msgpack::decode(&response.params)
                .ok_or_else(|| anyhow!("micro response is not MessagePack"))?;
            return Ok(value);
        }
    })
    .await
    .context("Micro RPC timed out")?
}

fn decode_micro_push(body: &[u8]) -> Result<MicroPush> {
    let push = MsPush::decode(body)?;
    if push.org_type.as_deref() != Some("WORLD") {
        bail!("micro push has unexpected org_type");
    }
    if push.msg_uuid.as_deref().unwrap_or_default().is_empty() {
        bail!("micro push has no msg_uuid");
    }
    let params = ro3_micro::msgpack::decode(push.params.as_deref().unwrap_or_default())
        .ok_or_else(|| anyhow!("micro push params are not MessagePack"))?;
    Ok(MicroPush {
        service: push.service,
        method: push.method,
        params,
    })
}

async fn next_micro_push(wire: &mut Wire) -> Result<MicroPush> {
    if let Some(push) = wire.micro_pushes.pop_front() {
        return Ok(push);
    }
    let timeout = wire.timeout;
    tokio::time::timeout(timeout, async {
        loop {
            let (index, body) = wire.recv().await?;
            if index == MICRO_PUSH {
                return decode_micro_push(&body);
            }
            warn!(index, "micro frame ignored while awaiting push");
        }
    })
    .await
    .context("Micro push wait timed out")?
}

async fn issue_system_mail(
    base: &str,
    token: &str,
    role_id: i64,
    title: &str,
    content: &str,
    timeout: Duration,
) -> Result<String> {
    let response = http_post_json(
        base,
        "/prontera/mail/system",
        token,
        &serde_json::json!({
            "role_id": role_id,
            "title": title,
            "content": content,
        }),
        timeout,
    )
    .await?;
    let value: serde_json::Value =
        serde_json::from_str(&response).context("system mail response is not JSON")?;
    if value.get("code").and_then(|code| code.as_i64()) != Some(0) {
        bail!("system mail refused: {value}");
    }
    value
        .pointer("/data/mail_id")
        .and_then(|id| id.as_str())
        .map(str::to_string)
        .ok_or_else(|| anyhow!("system mail response has no mail_id"))
}

async fn mail_e2e(args: &Args, wire: &mut Wire, role_id: i64) -> Result<()> {
    let phase = args.mail_phase.as_deref().unwrap_or("online");
    if !matches!(phase, "online" | "resume") {
        bail!("--mail-phase must be online or resume");
    }
    let mut rid = 20_000_u64;
    let list_params = Value::Map(vec![
        (
            Value::String("Uid".into()),
            Value::String(role_id.to_string().into()),
        ),
        (Value::String("MailType".into()), Value::Integer(1.into())),
        (Value::String("Start".into()), Value::Integer(0.into())),
        (Value::String("Limit".into()), Value::Integer(50.into())),
    ]);

    async fn mail_call(
        wire: &mut Wire,
        rid: &mut u64,
        _role_id: i64,
        method: &str,
        params: Value,
    ) -> Result<Value> {
        *rid += 1;
        let value = call_micro(wire, *rid, "MailService", method, &params).await?;
        check_ret(&value)?;
        Ok(value)
    }

    async fn expect_mail_push(wire: &mut Wire) -> Result<()> {
        let push = next_micro_push(wire).await?;
        if push.service != "MailService" || push.method != "newMailNotice" {
            bail!(
                "unexpected mail push: service={} method={}",
                push.service,
                push.method
            );
        }
        if !matches!(push.params, Value::Map(items) if items.is_empty()) {
            bail!("mail notice params are not an empty map");
        }
        println!("mail push: service=MailService method=newMailNotice");
        Ok(())
    }

    if phase == "online" {
        let token = args
            .mail_operator_token
            .clone()
            .or_else(|| std::env::var("PRONTERA_OPERATOR_TOKEN").ok())
            .ok_or_else(|| {
                anyhow!("online mail phase needs --mail-operator-token or PRONTERA_OPERATOR_TOKEN")
            })?;
        let empty = mail_call(
            wire,
            &mut rid,
            role_id,
            "getUserMailList",
            list_params.clone(),
        )
        .await?;
        if !map_get(&empty, "MailList")
            .and_then(Value::as_array)
            .is_some_and(|items| items.is_empty())
        {
            bail!("new role mailbox is not empty");
        }

        let mail_id = issue_system_mail(
            args.http.trim_end_matches('/'),
            &token,
            role_id,
            "系统通知",
            "欢迎来到 RO3 Rust 服务端。",
            Duration::from_secs(args.timeout_seconds),
        )
        .await?;
        expect_mail_push(wire).await?;
        let listed = mail_call(
            wire,
            &mut rid,
            role_id,
            "getUserMailList",
            list_params.clone(),
        )
        .await?;
        let rows = map_get(&listed, "MailList")
            .and_then(Value::as_array)
            .ok_or_else(|| anyhow!("mail list has no MailList array"))?;
        if rows.len() != 1 {
            bail!("expected one mail row, got {}", rows.len());
        }
        let row = &rows[0];
        if map_get(row, "MailId").and_then(Value::as_str) != Some(mail_id.as_str())
            || map_get(row, "Title").and_then(Value::as_str) != Some("系统通知")
            || map_get(row, "SrcName").and_then(Value::as_str) != Some("RO3")
        {
            bail!("mail row does not match the issued system mail: {row:?}");
        }
        let content = mail_call(
            wire,
            &mut rid,
            role_id,
            "getMailContent",
            Value::Array(vec![
                Value::String(role_id.to_string().into()),
                Value::String(mail_id.clone().into()),
            ]),
        )
        .await?;
        if map_get(&content, "Content").and_then(Value::as_str)
            != Some("欢迎来到 RO3 Rust 服务端。")
        {
            bail!("mail content mismatch");
        }
        mail_call(
            wire,
            &mut rid,
            role_id,
            "setMailHaveRead",
            Value::Array(vec![
                Value::String(role_id.to_string().into()),
                Value::String(mail_id.clone().into()),
            ]),
        )
        .await?;
        let listed = mail_call(
            wire,
            &mut rid,
            role_id,
            "getUserMailList",
            list_params.clone(),
        )
        .await?;
        let row = map_get(&listed, "MailList")
            .and_then(Value::as_array)
            .and_then(|items| items.first())
            .ok_or_else(|| anyhow!("mail disappeared after read"))?;
        if map_get(map_get(row, "Params").unwrap_or(&Value::Nil), "haveRead")
            .and_then(Value::as_bool)
            != Some(true)
        {
            bail!("mail read flag was not persisted");
        }
        mail_call(
            wire,
            &mut rid,
            role_id,
            "deleteMail",
            Value::Map(vec![
                (
                    Value::String("Uid".into()),
                    Value::String(role_id.to_string().into()),
                ),
                (
                    Value::String("MailIds".into()),
                    Value::Array(vec![Value::String(mail_id.into())]),
                ),
            ]),
        )
        .await?;
        let empty = mail_call(
            wire,
            &mut rid,
            role_id,
            "getUserMailList",
            list_params.clone(),
        )
        .await?;
        if !map_get(&empty, "MailList")
            .and_then(Value::as_array)
            .is_some_and(|items| items.is_empty())
        {
            bail!("mailbox is not empty after delete");
        }
        println!("mail online closed loop: read/delete verified");

        let offline_id = issue_system_mail(
            args.http.trim_end_matches('/'),
            &token,
            role_id,
            "离线通知",
            "这封邮件将在服务端重启后保留。",
            Duration::from_secs(args.timeout_seconds),
        )
        .await?;
        expect_mail_push(wire).await?;
        println!("mail offline committed: id={offline_id}");
        return Ok(());
    }

    expect_mail_push(wire).await?;
    let listed = mail_call(
        wire,
        &mut rid,
        role_id,
        "getUserMailList",
        list_params.clone(),
    )
    .await?;
    let rows = map_get(&listed, "MailList")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("resume mail list has no MailList array"))?;
    if rows.len() != 1
        || map_get(&rows[0], "Title").and_then(Value::as_str) != Some("离线通知")
        || map_get(&rows[0], "MailId")
            .and_then(Value::as_str)
            .is_none()
    {
        bail!("offline mail did not survive restart: {rows:?}");
    }
    let mail_id = map_get(&rows[0], "MailId")
        .and_then(Value::as_str)
        .unwrap()
        .to_string();
    let content = mail_call(
        wire,
        &mut rid,
        role_id,
        "getMailContent",
        Value::Array(vec![
            Value::String(role_id.to_string().into()),
            Value::String(mail_id.clone().into()),
        ]),
    )
    .await?;
    if map_get(&content, "Content").and_then(Value::as_str)
        != Some("这封邮件将在服务端重启后保留。")
    {
        bail!("offline mail content mismatch after restart");
    }
    mail_call(
        wire,
        &mut rid,
        role_id,
        "syncGroupMail",
        Value::Map(vec![(
            Value::String("Uid".into()),
            Value::String(role_id.to_string().into()),
        )]),
    )
    .await?;
    expect_mail_push(wire).await?;
    mail_call(
        wire,
        &mut rid,
        role_id,
        "deleteMail",
        Value::Map(vec![
            (
                Value::String("Uid".into()),
                Value::String(role_id.to_string().into()),
            ),
            (
                Value::String("MailIds".into()),
                Value::Array(vec![Value::String(mail_id.into())]),
            ),
        ]),
    )
    .await?;
    println!("mail resume: persisted content and login notice verified");
    println!("mail e2e passed");
    Ok(())
}

fn integer(value: &Value) -> Option<i64> {
    match value {
        Value::Integer(number) => number.as_i64(),
        _ => None,
    }
}

/// Exercise the three read-only RankService calls and print a canonical row summary for E2E.
async fn rank_probe(wire: &mut Wire, args: &Args) -> Result<()> {
    use ro3_proto::romsg::{leader_board_user_dada, LeaderBoardUserDada};

    let mut rid = 10_000_u64;

    async fn call_rank(
        wire: &mut Wire,
        rid: &mut u64,
        method: &str,
        params: Value,
    ) -> Result<Value> {
        *rid += 1;
        call_micro(wire, *rid, "RankService", method, &params).await
    }

    // Upstream rejects a missing cluster prefix, while unsupported boards answer OK/empty.
    let bad = call_rank(
        wire,
        &mut rid,
        "rangeUserRank",
        Value::Array(vec![Value::from("1401"), Value::from(1), Value::from(200)]),
    )
    .await?;
    if map_get(&bad, "Ret")
        .and_then(|v| v.as_array())
        .and_then(|v| v.first())
        .and_then(Value::as_bool)
        != Some(false)
    {
        bail!("rangeUserRank accepted malformed rank id 1401");
    }
    info!("rank probe: malformed rank id rejected");
    for unsupported in ["1:1401:3", "1:9999"] {
        let value = call_rank(
            wire,
            &mut rid,
            "rangeUserRank",
            Value::Array(vec![
                Value::from(unsupported),
                Value::from(1),
                Value::from(200),
            ]),
        )
        .await?;
        check_ret(&value)?;
        if map_get(&value, "Count").and_then(integer) != Some(0)
            || !map_get(&value, "RankList")
                .and_then(Value::as_array)
                .is_some_and(|v| v.is_empty())
        {
            bail!("unsupported rank id {unsupported} did not return an empty board");
        }
    }
    info!("rank probe: unsupported rank ids return empty boards");

    let method;
    let params;
    if let Some(rank_id) = &args.micro_rank_range {
        let start = args
            .micro_rank_start
            .ok_or_else(|| anyhow!("--micro-rank-range needs --micro-rank-start"))?;
        let end = args
            .micro_rank_end
            .ok_or_else(|| anyhow!("--micro-rank-range needs --micro-rank-end"))?;
        method = "rangeUserRank";
        params = Value::Array(vec![
            Value::from(rank_id.clone()),
            Value::from(start),
            Value::from(end),
        ]);
    } else if let Some(rank_id) = &args.micro_rank_query {
        let uids = args
            .micro_rank_uids
            .as_deref()
            .ok_or_else(|| anyhow!("--micro-rank-query needs --micro-rank-uids"))?;
        if uids
            .split(',')
            .any(|uid| uid.is_empty() || !uid.bytes().all(|b| b.is_ascii_digit()))
        {
            bail!("--micro-rank-uids must be a comma-separated list of numeric GUIDs");
        }
        method = "queryUserRank";
        params = Value::Array(vec![
            Value::from(rank_id.clone()),
            Value::Array(uids.split(',').map(Value::from).collect()),
        ]);
    } else if let Some(rank_id) = &args.micro_rank_surrounding {
        let user = args
            .micro_rank_user
            .as_deref()
            .ok_or_else(|| anyhow!("--micro-rank-surrounding needs --micro-rank-user"))?;
        let before = args.micro_rank_before.unwrap_or(5).clamp(0, 100);
        let after = args.micro_rank_after.unwrap_or(5).clamp(0, 100);
        method = "getUserRankSurrounding";
        params = Value::Map(vec![
            (Value::from("RankId"), Value::from(rank_id.clone())),
            (Value::from("UserId"), Value::from(user.to_string())),
            (Value::from("Before"), Value::from(before)),
            (Value::from("After"), Value::from(after)),
        ]);
    } else {
        bail!("rank probe needs a range, query or surrounding mode");
    };
    let value = call_rank(wire, &mut rid, method, params).await?;
    check_ret(&value)?;
    let rows = map_get(&value, "RankList")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("RankList is missing"))?;
    let count = map_get(&value, "Count")
        .and_then(integer)
        .ok_or_else(|| anyhow!("Count is missing"))?;
    ensure!(count >= 0, "negative rank Count");
    info!(method, count, rows = rows.len(), "rank probe: response");
    let mut previous_score = None;
    let mut previous_guid = None::<u64>;
    for row in rows {
        let rank = map_get(row, "Rank")
            .and_then(integer)
            .ok_or_else(|| anyhow!("row has no Rank"))?;
        let user = map_get(row, "UserId")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("row has no UserId"))?;
        ensure!(
            !user.is_empty() && user.bytes().all(|b| b.is_ascii_digit()),
            "non-numeric UserId {user}"
        );
        let guid = user.parse::<u64>()?;
        let score = map_get(row, "Score")
            .and_then(|score| map_get(score, "Values"))
            .and_then(Value::as_array)
            .and_then(|v| v.first())
            .and_then(integer)
            .ok_or_else(|| anyhow!("row has no Score.Values[0]"))?;
        ensure!(score > 0, "non-positive equipment score");
        if let Some(previous) = previous_score {
            ensure!(
                score <= previous && (score < previous || previous_guid.is_none_or(|g| guid >= g)),
                "rank rows are not score/GUID ordered"
            );
        }
        previous_score = Some(score);
        previous_guid = Some(guid);
        let bytes = map_get(row, "GameData")
            .and_then(Value::as_slice)
            .ok_or_else(|| anyhow!("row has no GameData"))?;
        let data = LeaderBoardUserDada::decode(bytes)?;
        let Some(leader_board_user_dada::Val::EquipMetaData(equip)) = data.val else {
            bail!("row GameData is not EquipMetaData")
        };
        let item = ro3_proto::romsg::ItemBaseInfo::decode(equip.item_base_info.as_slice())?;
        ensure!(
            item.item_guid.to_string() == user,
            "GameData GUID differs from UserId"
        );
        ensure!(
            item.item_infos.get(&2).and_then(|v| match v.val {
                Some(ro3_proto::romsg::item_attr_value::Val::LongVal(n)) => Some(n),
                _ => None,
            }) == Some(score),
            "GameData rating differs from Score.Values[0]"
        );
        info!(
            method,
            rank,
            user,
            role = equip.user_id,
            guid = item.item_guid,
            score,
            "rank probe: row"
        );
    }
    if method == "rangeUserRank" && rows.len() as i64 == count {
        for (index, row) in rows.iter().enumerate() {
            ensure!(
                map_get(row, "Rank").and_then(integer) == Some(index as i64 + 1),
                "range ranks are not contiguous from 1"
            );
        }
    }
    Ok(())
}

fn check_ret(value: &Value) -> Result<()> {
    let Some(Value::Array(items)) = map_get(value, "Ret") else {
        bail!("micro response has no Ret");
    };
    let ok = items.first().and_then(Value::as_bool).unwrap_or(false);
    if !ok {
        let message = items
            .get(1)
            .and_then(Value::as_str)
            .unwrap_or("unknown error");
        bail!("micro call failed: {message}");
    }
    Ok(())
}

fn map_get<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    ro3_micro::msgpack::map_get(value, key)
}

fn write_msgpack(out: &mut Vec<u8>, value: &Value) -> Result<()> {
    rmpv::encode::write_value(out, value).map_err(|error| anyhow!("msgpack: {error}"))
}

async fn game_connect(wire: &mut Wire, engine_token: Vec<u8>, timeout: Duration) -> Result<()> {
    wire.send(
        3,
        &ConnectServerReq {
            r#type: 0, // NewConnection
            token: Some(engine_token),
            ..Default::default()
        }
        .encode_to_vec(),
    )
    .await?;
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if tokio::time::Instant::now() > deadline {
            bail!("game gate did not finish the connect sequence");
        }
        let (index, body) = wire.recv().await?;
        match index {
            1 => {
                let response = ConnectServerResp::decode(body.as_slice())?;
                // RespType::Connected = 1
                if response.r#type != 1 {
                    bail!("ConnectServerResp type {}", response.r#type);
                }
            }
            4 => {
                let info = ChannelEntityInfo::decode(body.as_slice())?;
                info!(
                    entity = %String::from_utf8_lossy(info.r#type.as_deref().unwrap_or_default()),
                    "entity created"
                );
            }
            2 => {
                let message = EntityMessage::decode(body.as_slice())?;
                if message.method_name.as_deref() == Some(b"OnQueueFinishedNotify") {
                    return Ok(());
                }
            }
            other => warn!(index = other, "connect: unexpected frame"),
        }
    }
}

async fn create_role(
    wire: &mut Wire,
    account: &str,
    name: &str,
    timeout: Duration,
) -> Result<RoleSummary> {
    let mut appearances = std::collections::HashMap::new();
    appearances.insert(7, 1); // hair slot
    let request = AccountLoginCreateRoleReq {
        area_id: 1,
        career: 1000,
        role_name: name.to_string(),
        account: account.to_string(),
        sex: 1,
        appearances,
        ..Default::default()
    };
    wire.send_adaptor(1006, &request).await?;
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if tokio::time::Instant::now() > deadline {
            bail!("no create-role response");
        }
        let (msg_id, body) = wire.next_game_message().await?;
        if msg_id != 1006 {
            continue;
        }
        let response = AccountLoginCreateRoleResp::decode(body.as_slice())?;
        if response.result != 0 {
            bail!("create role failed with result {}", response.result);
        }
        let info = response
            .role_base_info
            .ok_or_else(|| anyhow!("create role response has no role"))?;
        return Ok(RoleSummary {
            id: info.id,
            name: info.name,
        });
    }
}

async fn wild_afk_probe(wire: &mut Wire, timeout: Duration) -> Result<()> {
    wire.send_raw(43401, &WildAfkInfoReq::default()).await?;
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let (msg_id, body) = tokio::time::timeout_at(deadline, wire.next_game_message()).await??;
        if msg_id != 43401 {
            continue;
        }
        let response = WildAfkInfoRsp::decode(body.as_slice())?;
        ensure!(
            response.cur_afk_time >= 0,
            "invalid Bonus Time response: {response:?}"
        );
        println!("Bonus Time verified: seconds={}", response.cur_afk_time);
        return Ok(());
    }
}

async fn gathering_probe(
    wire: &mut Wire,
    node_uid: i64,
    interaction_id: i32,
    scene: i64,
    timeout: Duration,
) -> Result<()> {
    wire.send_raw(
        33501,
        &SwitchLifeJobReq {
            new_lifejob_id: 2,
            op_job_type: 1,
        },
    )
    .await?;
    let deadline = tokio::time::Instant::now() + timeout;
    let mut switched = false;
    while !switched {
        let (msg_id, body) = tokio::time::timeout_at(deadline, wire.next_game_message()).await??;
        if msg_id == 33501 {
            switched = SwitchLifeJobResp::decode(body.as_slice())?.result == 0;
            ensure!(switched, "life profession switch failed");
        }
    }
    wire.send_raw(
        32700,
        &NpcInteractionReq {
            npc_uid: node_uid,
            interaction_id,
            scene_config_id: scene,
            ..Default::default()
        },
    )
    .await?;
    let mut accepted = false;
    let mut collecting = false;
    let mut settled = false;
    while tokio::time::Instant::now() < deadline {
        let (msg_id, body) = tokio::time::timeout_at(deadline, wire.next_game_message()).await??;
        if msg_id == 32700 {
            accepted = NpcInteractionRsp::decode(body.as_slice())?.result == 0;
            ensure!(accepted, "gathering interaction refused");
        } else if msg_id == 32702 {
            let notice = InteractChangeNtf::decode(body.as_slice())?;
            if let Some(info) = notice.data_info {
                collecting |=
                    info.e_type == ro3_proto::romsg::interact_info::EState::Collection as i32;
                settled |= !notice.r#interrupt
                    && info.e_type == ro3_proto::romsg::interact_info::EState::Idle as i32;
            }
        }
        if accepted && collecting && settled {
            println!("Gathering verified: node={node_uid} scene={scene}");
            return Ok(());
        }
    }
    bail!("gathering settlement incomplete (accepted={accepted} collecting={collecting} settled={settled})");
}

async fn life_title_probe(wire: &mut Wire, timeout: Duration) -> Result<()> {
    wire.send_raw(33505, &UpGradeJobTileReq { job_id: 2 })
        .await?;
    let deadline = tokio::time::Instant::now() + timeout;
    let mut upgraded = false;
    while !upgraded {
        let (msg_id, body) = tokio::time::timeout_at(deadline, wire.next_game_message()).await??;
        if msg_id == 33505 {
            upgraded = UpGradeJobTileResp::decode(body.as_slice())?.result == 0;
            ensure!(upgraded, "life title upgrade failed");
        }
    }
    wire.send_raw(
        33502,
        &ChooseTitlePointReq {
            level: 1,
            title_point: 1000,
            lifejob_id: 2,
        },
    )
    .await?;
    let mut chosen = false;
    while !chosen {
        let (msg_id, body) = tokio::time::timeout_at(deadline, wire.next_game_message()).await??;
        if msg_id == 33502 {
            chosen = ChooseTitlePointResp::decode(body.as_slice())?.result == 0;
            ensure!(chosen, "life title choose failed");
        }
    }
    wire.send_raw(33513, &GetHealthCostAllReq::default())
        .await?;
    loop {
        let (msg_id, body) = tokio::time::timeout_at(deadline, wire.next_game_message()).await??;
        if msg_id != 33515 {
            continue;
        }
        let response = GetHealthCostNtf::decode(body.as_slice())?;
        ensure!(
            response.result == 0 && response.collect_health_cost.get(&100100) == Some(&6),
            "selected life title did not discount gathering: {response:?}"
        );
        println!("Life title verified: collect_cost=6");
        return Ok(());
    }
}

async fn rift_tracker_probe(wire: &mut Wire, timeout: Duration) -> Result<()> {
    wire.send_raw(83351, &HiddenTreasureRoundInfoReq::default())
        .await?;
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let (msg_id, body) = tokio::time::timeout_at(deadline, wire.next_game_message()).await??;
        if msg_id != 83351 {
            continue;
        }
        let response = HiddenTreasureRoundInfoResp::decode(body.as_slice())?;
        ensure!(response.result == 0, "Rift tracker refused: {response:?}");
        ensure!(!response.time_map.is_empty(), "Rift tracker has no rounds");
        ensure!(
            response.time_map.values().all(|round| {
                round.start_time % 1000 == 0
                    && round.end_time % 1000 == 0
                    && round.end_time > round.start_time
            }),
            "Rift tracker round bounds are not milliseconds: {response:?}"
        );
        ensure!(
            response.next_open_time == 0 || response.next_open_time < 100_000_000_000,
            "Rift next opening is not seconds: {response:?}"
        );
        ensure!(
            response.is_open || response.cur_index == 0,
            "closed Rift tracker has a current round: {response:?}"
        );
        println!(
            "Rift tracker verified: rounds={} open={}",
            response.time_map.len(),
            response.is_open
        );
        return Ok(());
    }
}

async fn casual_profile_probe(wire: &mut Wire, timeout: Duration) -> Result<()> {
    wire.send_raw(
        1023,
        &PlayerAssetReq {
            asset_type: vec![82],
            ..Default::default()
        },
    )
    .await?;
    let deadline = tokio::time::Instant::now() + timeout;
    let mut profile: Option<DbCasualBattleInfoIncrement> = None;
    loop {
        let (msg_id, body) = tokio::time::timeout_at(deadline, wire.next_game_message()).await??;
        if msg_id == 1023 {
            let response = PlayerAssetResp::decode(body.as_slice())?;
            ensure!(
                response.asset_type.contains(&82),
                "Mock Battle asset category was not materialized: {response:?}"
            );
            if let Some(profile) = profile {
                ensure!(
                    profile.mmr == Some(1000),
                    "Mock Battle default MMR is wrong: {profile:?}"
                );
                ensure!(
                    profile.best_record.is_some() && profile.lifetime_total.is_some(),
                    "Mock Battle profile has no stats: {profile:?}"
                );
                println!(
                    "Mock Battle profile verified: mmr={}",
                    profile.mmr.unwrap_or(0)
                );
                return Ok(());
            }
        }
        if msg_id == 5070 {
            profile = Some(DbCasualBattleInfoIncrement::decode(body.as_slice())?);
        }
    }
}

async fn life_forge_probe(wire: &mut Wire, timeout: Duration) -> Result<()> {
    wire.send_raw(33513, &GetHealthCostAllReq::default())
        .await?;
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let (msg_id, body) = tokio::time::timeout_at(deadline, wire.next_game_message()).await??;
        if msg_id != 33515 {
            continue;
        }
        let response = GetHealthCostNtf::decode(body.as_slice())?;
        ensure!(
            response.result == 0
                && !response.collect_health_cost.is_empty()
                && !response.forge_health_cost.is_empty(),
            "invalid life-job health response: {response:?}"
        );
        println!(
            "Life forge verified: collections={} formulas={}",
            response.collect_health_cost.len(),
            response.forge_health_cost.len()
        );
        return Ok(());
    }
}

async fn mvp_bank_probe(
    wire: &mut Wire,
    role_id: i64,
    expected: &str,
    timeout: Duration,
) -> Result<()> {
    let parts = expected
        .split(',')
        .map(|value| {
            value
                .trim()
                .parse::<i64>()
                .map_err(|_| anyhow!("invalid MVP bank value {value:?}"))
        })
        .collect::<Result<Vec<_>>>()?;
    ensure!(parts.len() == 4, "MVP bank requires four values");
    let [join, team, first, last] = [parts[0], parts[1], parts[2], parts[3]];
    wire.send_raw(
        43011,
        &MvpAwardNumReq {
            player_id: role_id,
            area: 0,
        },
    )
    .await?;
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let (msg_id, body) = tokio::time::timeout_at(deadline, wire.next_game_message()).await??;
        if msg_id != 43011 {
            continue;
        }
        let response = MvpAwardNumRsp::decode(body.as_slice())?;
        ensure!(response.result == 0, "MVP bank query failed: {response:?}");
        let info = response
            .info
            .ok_or_else(|| anyhow!("MVP bank response has no info"))?;
        ensure!(
            info.player_id == role_id
                && info.mvp_bank_initialized
                && (
                    info.join_remain,
                    info.team_remain,
                    info.first_remain,
                    info.last_remain
                ) == (join, team, first, last),
            "MVP bank {info:?}, expected ({join},{team},{first},{last})"
        );
        println!("MVP bank verified: join={join} team={team} first={first} last={last}");
        return Ok(());
    }
}

async fn select_role(
    wire: &mut Wire,
    role: &RoleSummary,
    account: &str,
    timeout: Duration,
) -> Result<(i64, GateCredentials)> {
    let request = AccountLoginSelectRoleReq {
        area_id: 1,
        id: role.id,
        account: account.to_string(),
        ..Default::default()
    };
    wire.send_adaptor(1007, &request).await?;
    let deadline = tokio::time::Instant::now() + timeout;
    let mut selected = false;
    let mut scene = 0i64;
    let mut credentials: Option<GateCredentials> = None;
    while tokio::time::Instant::now() < deadline {
        let (index, body) = wire.recv().await?;
        match index {
            4 => {
                let info = ChannelEntityInfo::decode(body.as_slice())?;
                if info.r#type.as_deref() == Some(b"ClientAvatar") {
                    let encoded = info
                        .reconnect_info
                        .as_deref()
                        .ok_or_else(|| anyhow!("avatar has no reconnect info"))?;
                    let value = ro3_micro::msgpack::decode(encoded)
                        .ok_or_else(|| anyhow!("bad reconnect info"))?;
                    let entity_id = String::from_utf8(info.entity_id.unwrap_or_default())?;
                    let auth = ro3_micro::msgpack::map_get(&value, "Auth")
                        .and_then(nested_binary)
                        .ok_or_else(|| anyhow!("reconnect auth missing"))?;
                    let auth: [u8; 16] = hex::decode(String::from_utf8(auth)?)?
                        .try_into()
                        .map_err(|_| anyhow!("bad reconnect auth"))?;
                    let mailbox = ro3_micro::msgpack::map_get(&value, "Mailbox")
                        .and_then(nested_binary)
                        .ok_or_else(|| anyhow!("mailbox missing"))?;
                    credentials = Some(GateCredentials {
                        entity_id,
                        mailbox,
                        auth,
                        gate_auth: [0; 16],
                    });
                }
            }
            2 => {
                let message = EntityMessage::decode(body.as_slice())?;
                if message.method_name.as_deref() == Some(b"OnGetAuth") {
                    let mut cursor = message.parameters.as_slice();
                    let entity = rmpv::decode::read_value(&mut cursor)?;
                    let _relogin = rmpv::decode::read_value(&mut cursor)?
                        .as_bool()
                        .ok_or_else(|| anyhow!("bad relogin"))?;
                    let _reconnect = rmpv::decode::read_value(&mut cursor)?
                        .as_bool()
                        .ok_or_else(|| anyhow!("bad reconnect flag"))?;
                    let Value::Binary(auth) = rmpv::decode::read_value(&mut cursor)? else {
                        bail!("gate auth is not binary")
                    };
                    let gate_auth: [u8; 16] =
                        auth.try_into().map_err(|_| anyhow!("bad gate auth"))?;
                    let credentials = credentials
                        .as_mut()
                        .ok_or_else(|| anyhow!("auth before avatar"))?;
                    assert_eq!(entity.as_str(), Some(credentials.entity_id.as_str()));
                    credentials.gate_auth = gate_auth;
                    continue;
                }
                if message.method_name.is_some() {
                    continue;
                }
                if message.parameters.len() < 4 {
                    continue;
                }
                let msg_id = u32::from_le_bytes(message.parameters[..4].try_into().unwrap());
                let payload = &message.parameters[4..];
                match msg_id {
                    1007 => {
                        let response = AccountLoginSelectRoleResp::decode(payload)?;
                        if response.result != 0 {
                            bail!("select role failed with result {}", response.result);
                        }
                        selected = true;
                    }
                    5061 => {}
                    70010 => {
                        let switch = SwitchSceneLineResp::decode(payload)?;
                        scene = switch.scene_entry;
                    }
                    _ => {}
                }
                if selected && scene != 0 {
                    return Ok((
                        scene,
                        credentials.ok_or_else(|| anyhow!("no avatar credentials"))?,
                    ));
                }
            }
            5 => bail!("server disconnected during role selection"),
            _ => {}
        }
    }
    bail!("role selection did not complete");
}

/// The self entity's current HP property (2000), captured at scene load.
#[derive(Debug, Clone, Copy, Default)]
struct SelfStats {
    hp: Option<i64>,
    max_hp: Option<i64>,
}

async fn next_party_message(wire: &mut Wire, expected: u32, timeout: Duration) -> Result<Vec<u8>> {
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        let (msg_id, body) = wire.next_game_message().await?;
        if msg_id == expected {
            return Ok(body);
        }
    }
    bail!("party message {expected} did not arrive")
}

async fn party_chat_join(
    wire: &mut Wire,
    group: &str,
    timeout: Duration,
) -> Result<(i32, Vec<String>)> {
    wire.send_raw(
        77002,
        &ro3_proto::romsg::JoinChatChannelReq {
            group_id: group.into(),
        },
    )
    .await?;
    let deadline = tokio::time::Instant::now() + timeout;
    let result = loop {
        let (id, payload) = tokio::time::timeout_at(deadline, wire.next_game_message())
            .await
            .context("party chat join timed out")??;
        if id == 77002 {
            break ro3_proto::romsg::JoinChatChannelRsp::decode(payload.as_slice())?.result;
        }
    };
    let mut replay = Vec::new();
    loop {
        match tokio::time::timeout(Duration::from_millis(100), wire.next_game_message()).await {
            Ok(Ok((77011, payload))) => {
                if let Some(text) = chat_push_text(&payload)? {
                    replay.push(text);
                }
            }
            Ok(Ok(_)) => {}
            Ok(Err(error)) => return Err(error),
            Err(_) => break,
        }
    }
    Ok((result, replay))
}

async fn party_chat_send(
    wire: &mut Wire,
    group: &str,
    text: &str,
    timeout: Duration,
) -> Result<bool> {
    wire.send_raw_bytes(
        77010,
        &chat_frame(
            3,
            &ro3_proto::tencent_im::SendTextChatMessageRequest {
                receive_id: group.into(),
                chat_type: 2,
                content: text.into(),
                ..Default::default()
            }
            .encode_to_vec(),
        ),
    )
    .await?;
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let (id, payload) = tokio::time::timeout_at(deadline, wire.next_game_message())
            .await
            .context("party chat acknowledgement timed out")??;
        if id != 77011 {
            continue;
        }
        let frame = payload;
        if frame.len() < 8 || u32::from_le_bytes(frame[..4].try_into().unwrap()) != 3 {
            continue;
        }
        let response = ro3_proto::tencent_im::SendTextChatMessageResponse::decode(&frame[8..])?;
        ensure!(
            !response.chat_result || response.msg.as_ref().is_some_and(|msg| msg.content == text),
            "chat acknowledgement has wrong message"
        );
        ensure!(
            response.chat_result || response.msg.is_none(),
            "refused chat carried a message"
        );
        return Ok(response.chat_result);
    }
}

async fn party_chat_expect_push(wire: &mut Wire, expected: &str, timeout: Duration) -> Result<()> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let (id, payload) = tokio::time::timeout_at(deadline, wire.next_game_message())
            .await
            .context("party chat push timed out")??;
        if id == 77011 && chat_push_text(&payload)?.as_deref() == Some(expected) {
            return Ok(());
        }
    }
}

async fn party_chat_expect_quiet(wire: &mut Wire, timeout: Duration) -> Result<()> {
    loop {
        match tokio::time::timeout(timeout, wire.next_game_message()).await {
            Ok(Ok((77011, payload))) => {
                ensure!(
                    chat_push_text(&payload)?.is_none(),
                    "departed member received party chat"
                );
            }
            Ok(Ok(_)) => {}
            Ok(Err(error)) => return Err(error),
            Err(_) => return Ok(()),
        }
    }
}

async fn territory_e2e(
    game: &mut Wire,
    pending: Vec<(u32, Vec<u8>)>,
    timeout: Duration,
) -> Result<()> {
    for id in [83013, 83002, 83003] {
        ensure!(
            pending.iter().any(|(message, _)| *message == id),
            "territory login sync missing {id}"
        );
    }
    game.send_raw(
        83001,
        &TerritoryWarsGetMapDataReq {
            point_ids: vec![3],
            ..Default::default()
        },
    )
    .await?;
    let map = TerritoryWarsGetMapDataResp::decode(
        next_skill_message(game, 83001, timeout).await?.as_slice(),
    )?;
    ensure!(map.result == 0, "territory map query refused");
    ensure!(
        map.data
            .as_ref()
            .is_some_and(|data| data.point_datas.contains_key(&3)),
        "territory point missing"
    );
    game.send_raw(83012, &GetTerritoryWarsStageReq::default())
        .await?;
    let stage = GetTerritoryWarsStageResp::decode(
        next_skill_message(game, 83012, timeout).await?.as_slice(),
    )?;
    ensure!(stage.result == 0, "territory stage query refused");
    game.send_raw(83008, &TerritoryWarsGetGuildDataReq::default())
        .await?;
    let guild = TerritoryWarsGetGuildDataResp::decode(
        next_skill_message(game, 83008, timeout).await?.as_slice(),
    )?;
    ensure!(
        guild.result == 0 && guild.guild_data.is_some(),
        "territory guild query refused"
    );
    println!("territory projections: login/map/stage/guild verified");
    Ok(())
}

async fn guild_mail_rows(wire: &mut Wire, rid: &mut u64, role_id: i64) -> Result<Vec<Value>> {
    *rid += 1;
    let params = Value::Map(vec![
        (
            Value::String("Uid".into()),
            Value::String(role_id.to_string().into()),
        ),
        (Value::String("MailType".into()), Value::Integer(3.into())),
        (Value::String("Start".into()), Value::Integer(0.into())),
        (Value::String("Limit".into()), Value::Integer(50.into())),
    ]);
    let value = call_micro(wire, *rid, "MailService", "getUserMailList", &params).await?;
    check_ret(&value)?;
    map_get(&value, "MailList")
        .and_then(Value::as_array)
        .cloned()
        .ok_or_else(|| anyhow!("guild mail list has no MailList array"))
}

async fn guild_home_e2e(
    args: &Args,
    micro: &mut Wire,
    game: &mut Wire,
    scene: i64,
    pending: &[(u32, Vec<u8>)],
    public_key: &PublicKey,
    timeout: Duration,
) -> Result<()> {
    ensure!(
        pending.iter().all(|(id, _)| *id != 30401),
        "public scene sent private dungeon base info before guild-home entry"
    );

    // A role without a guild must be refused instead of entering a private home.
    game.send_raw(32256, &GuildEnterHomeReq::default()).await?;
    let refused =
        GuildEnterHomeResp::decode(next_skill_message(game, 32256, timeout).await?.as_slice())?;
    ensure!(
        refused.result == ERROR_PARAMETER && refused.guild_scene_id == 0,
        "guildless role was not refused from guild home: {refused:?}"
    );

    game.send_raw(
        32210,
        &GuildCreateReq {
            name: "GuildHomeE2E".into(),
            announce: "guild home test".into(),
            ..Default::default()
        },
    )
    .await?;
    let created =
        GuildCreateResp::decode(next_skill_message(game, 32210, timeout).await?.as_slice())?;
    ensure!(
        created.result == 0,
        "guild create refused before guild home: {created:?}"
    );
    let sync = DbRoleGuildInfoIncrement::decode(
        next_skill_message(game, 5047, timeout).await?.as_slice(),
    )?;
    let guild_id = sync.guild_id.context("guild home sync omitted guild id")?;
    ensure!(guild_id > 0, "guild home guild id was not assigned");
    let full =
        GuildFullInfoNtf::decode(next_skill_message(game, 32213, timeout).await?.as_slice())?;
    ensure!(
        full.member_info.len() == 1,
        "guild home founder roster mismatch: {full:?}"
    );

    // A second encrypted client joins the same guild and shares its home instance.
    let peer_token = sdk_login(
        &args.http,
        &args.party_peer_identity,
        &args.party_peer_credential,
        timeout,
    )
    .await?;
    let mut peer_micro = Wire::connect(&args.micro, timeout).await?;
    handshake(&mut peer_micro, public_key).await?;
    let (peer_engine, peer_roles) = micro_login(&mut peer_micro, &peer_token).await?;
    let mut peer_game = Wire::connect(&args.game, timeout).await?;
    handshake(&mut peer_game, public_key).await?;
    game_connect(&mut peer_game, peer_engine, timeout).await?;
    let peer_role = match peer_roles.first() {
        Some(role) => role.clone(),
        None => {
            create_role(
                &mut peer_game,
                &args.party_peer_identity,
                &args.party_peer_role,
                timeout,
            )
            .await?
        }
    };
    let (peer_scene, peer_credentials) = select_role(
        &mut peer_game,
        &peer_role,
        &args.party_peer_identity,
        timeout,
    )
    .await?;
    ensure!(
        peer_scene == scene,
        "guild home peers did not start in the same public scene: {peer_scene} vs {scene}"
    );
    bind_gate(&mut peer_micro, &peer_credentials).await?;
    send_ready(&mut peer_game, [true, false, false]).await?;
    let (_, peer_pending) = scene_loaded(&mut peer_game, peer_scene, None, timeout).await?;
    ensure!(
        peer_pending.iter().all(|(id, _)| *id != 30401),
        "peer public scene received private dungeon base info"
    );
    expect_public_scene_sync(&mut peer_game, "peer initial public scene", timeout).await?;

    game.send_raw(
        32237,
        &GuildInviteReq {
            tar_player_id: vec![peer_role.id],
            ..Default::default()
        },
    )
    .await?;
    let invited =
        GuildInviteResp::decode(next_skill_message(game, 32237, timeout).await?.as_slice())?;
    ensure!(
        invited.result == 0
            && invited
                .invite_result
                .iter()
                .any(|result| result.result == 0 && result.target_player_id == peer_role.id),
        "guild home invite refused: {invited:?}"
    );
    let invite = GuildInviteNtf::decode(
        next_skill_message(&mut peer_game, 32238, timeout)
            .await?
            .as_slice(),
    )?;
    ensure!(
        invite
            .info
            .as_ref()
            .is_some_and(|info| info.guid == guild_id),
        "guild home invite guild mismatch: {invite:?}"
    );
    peer_game
        .send_raw(
            32239,
            &GuildInviteAckReq {
                guild_id,
                accept: true,
                token: invite.token,
                ..Default::default()
            },
        )
        .await?;
    let accepted = GuildInviteAckResp::decode(
        next_skill_message(&mut peer_game, 32239, timeout)
            .await?
            .as_slice(),
    )?;
    ensure!(
        accepted.result == 0 && accepted.accept,
        "guild home peer join refused: {accepted:?}"
    );
    let peer_sync = DbRoleGuildInfoIncrement::decode(
        next_skill_message(&mut peer_game, 5047, timeout)
            .await?
            .as_slice(),
    )?;
    ensure!(
        peer_sync.guild_id == Some(guild_id),
        "guild home peer guild sync mismatch: {peer_sync:?}"
    );
    let peer_full = GuildFullInfoNtf::decode(
        next_skill_message(&mut peer_game, 32213, timeout)
            .await?
            .as_slice(),
    )?;
    ensure!(
        peer_full.member_info.len() == 2,
        "guild home roster did not reach two: {peer_full:?}"
    );

    // Guild group mail must reach both members as category 3 with the guild title
    // and the real sender identity. The resumed phase first proves the previous
    // server's letter is still present, then verifies the new delivery.
    let leader_role_id = full
        .member_info
        .iter()
        .find(|member| member.official == 1)
        .map(|member| member.player_id)
        .context("guild home founder id missing")?;
    let mut mail_rid = 30_000;
    let expected_before = if args.guild_home_resume { 1 } else { 0 };
    for (wire, role_id) in [
        (&mut *micro, leader_role_id),
        (&mut peer_micro, peer_role.id),
    ] {
        let rows = guild_mail_rows(wire, &mut mail_rid, role_id).await?;
        ensure!(
            rows.len() == expected_before,
            "guild mail persistence mismatch for role {role_id}: expected {expected_before}, got {rows:?}"
        );
    }
    game.send_raw(
        32241,
        &GuildBroadEmailReq {
            req: Some(SendGuildMailReq {
                title: "SpoofedTitle".into(),
                content: "Raid at eight".into(),
                expire_time: 0,
            }),
            ..Default::default()
        },
    )
    .await?;
    let sent =
        GuildBroadEmailResp::decode(next_skill_message(game, 32241, timeout).await?.as_slice())?;
    ensure!(
        sent.result == 0 && sent.broad_email_limit > 0,
        "guild group mail refused: {sent:?}"
    );
    for (wire, role_id) in [
        (&mut *micro, leader_role_id),
        (&mut peer_micro, peer_role.id),
    ] {
        let mut rows = guild_mail_rows(wire, &mut mail_rid, role_id).await?;
        for _ in 0..50 {
            if rows.len() == expected_before + 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            rows = guild_mail_rows(wire, &mut mail_rid, role_id).await?;
        }
        ensure!(
            rows.len() == expected_before + 1,
            "guild mail delivery count mismatch for role {role_id}: {rows:?}"
        );
        let row = rows
            .iter()
            .find(|row| {
                map_get(row, "MailType").and_then(Value::as_i64) == Some(3)
                    && map_get(row, "Content").and_then(Value::as_str) == Some("Raid at eight")
            })
            .with_context(|| {
                format!("category-3 guild mail missing for role {role_id}: {rows:?}")
            })?;
        ensure!(
            map_get(row, "Title").and_then(Value::as_str) == Some("GuildHomeE2E")
                && map_get(row, "SrcName").and_then(Value::as_str) == Some("GuildLeader")
                && map_get(row, "SrcId").and_then(Value::as_str)
                    == Some(leader_role_id.to_string().as_str()),
            "guild mail metadata mismatch: {row:?}"
        );
    }
    println!("guild group mail: category-3 delivery/persistence to all members verified");

    let instance_id =
        enter_guild_home_checked(game, guild_id, None, "leader first enter", timeout).await?;
    ensure!(
        instance_id > 0,
        "leader guild home instance id was not private: {instance_id}"
    );

    // The second guild member enters the same guild home: same instance, not a new one.
    let shared = enter_guild_home_checked(
        &mut peer_game,
        guild_id,
        Some(instance_id),
        "peer shared enter",
        timeout,
    )
    .await?;
    ensure!(
        shared == instance_id,
        "peer guild home instance mismatch: {shared} vs {instance_id}"
    );

    // Leaving returns to the original public scene without carrying 30401.
    leave_guild_home_checked(game, scene, "leader leave home", timeout).await?;
    // Re-entering while the peer keeps the home alive reuses the same instance.
    let reentered = enter_guild_home_checked(
        game,
        guild_id,
        Some(instance_id),
        "leader re-enter home",
        timeout,
    )
    .await?;
    ensure!(
        reentered == instance_id,
        "guild home re-entry allocated a new instance: {reentered} vs {instance_id}"
    );
    leave_guild_home_checked(game, scene, "leader second leave home", timeout).await?;
    leave_guild_home_checked(&mut peer_game, peer_scene, "peer leave home", timeout).await?;

    peer_game
        .send_raw(32234, &GuildMemberLeaveReq::default())
        .await?;
    let peer_left = GuildMemberLeaveResp::decode(
        next_skill_message(&mut peer_game, 32234, timeout)
            .await?
            .as_slice(),
    )?;
    ensure!(
        peer_left.result == 0,
        "guild home peer leave refused: {peer_left:?}"
    );
    game.send_raw(32234, &GuildMemberLeaveReq::default())
        .await?;
    let leader_left =
        GuildMemberLeaveResp::decode(next_skill_message(game, 32234, timeout).await?.as_slice())?;
    ensure!(
        leader_left.result == 0,
        "guild home disband leave refused: {leader_left:?}"
    );
    println!("guild home: enter/base/private-instance/return/reuse/no-guild/group-mail verified");
    Ok(())
}

async fn guild_e2e(
    args: &Args,
    game: &mut Wire,
    public_key: &PublicKey,
    timeout: Duration,
) -> Result<()> {
    let peer_token = sdk_login(
        &args.http,
        &args.party_peer_identity,
        &args.party_peer_credential,
        timeout,
    )
    .await?;
    let mut peer_micro = Wire::connect(&args.micro, timeout).await?;
    handshake(&mut peer_micro, public_key).await?;
    let (peer_engine, peer_roles) = micro_login(&mut peer_micro, &peer_token).await?;
    let mut peer_game = Wire::connect(&args.game, timeout).await?;
    handshake(&mut peer_game, public_key).await?;
    game_connect(&mut peer_game, peer_engine, timeout).await?;
    let peer_role = match peer_roles.first() {
        Some(role) => role.clone(),
        None => {
            create_role(
                &mut peer_game,
                &args.party_peer_identity,
                &args.party_peer_role,
                timeout,
            )
            .await?
        }
    };
    let (peer_scene, peer_credentials) = select_role(
        &mut peer_game,
        &peer_role,
        &args.party_peer_identity,
        timeout,
    )
    .await?;
    bind_gate(&mut peer_micro, &peer_credentials).await?;
    send_ready(&mut peer_game, [true, false, false]).await?;
    scene_loaded(&mut peer_game, peer_scene, None, timeout).await?;

    game.send_raw(
        32210,
        &GuildCreateReq {
            name: "E2EGuild".into(),
            announce: "encrypted guild test".into(),
            ..Default::default()
        },
    )
    .await?;
    let created =
        GuildCreateResp::decode(next_skill_message(game, 32210, timeout).await?.as_slice())?;
    ensure!(created.result == 0, "guild create refused: {created:?}");
    let sync = DbRoleGuildInfoIncrement::decode(
        next_skill_message(game, 5047, timeout).await?.as_slice(),
    )?;
    let guild_id = sync.guild_id.context("guild sync omitted id")?;
    ensure!(guild_id > 0, "guild id was not assigned");
    let full =
        GuildFullInfoNtf::decode(next_skill_message(game, 32213, timeout).await?.as_slice())?;
    ensure!(full.member_info.len() == 1, "guild founder roster mismatch");

    game.send_raw(
        32237,
        &GuildInviteReq {
            tar_player_id: vec![peer_role.id],
            ..Default::default()
        },
    )
    .await?;
    next_skill_message(game, 32237, timeout).await?;
    let invite = GuildInviteNtf::decode(
        next_skill_message(&mut peer_game, 32238, timeout)
            .await?
            .as_slice(),
    )?;
    ensure!(
        invite
            .info
            .as_ref()
            .is_some_and(|info| info.guid == guild_id),
        "guild invite mismatch"
    );
    peer_game
        .send_raw(
            32239,
            &GuildInviteAckReq {
                guild_id,
                accept: true,
                token: invite.token,
                ..Default::default()
            },
        )
        .await?;
    let accepted = GuildInviteAckResp::decode(
        next_skill_message(&mut peer_game, 32239, timeout)
            .await?
            .as_slice(),
    )?;
    ensure!(
        accepted.result == 0 && accepted.accept,
        "guild accept refused"
    );
    let sync = DbRoleGuildInfoIncrement::decode(
        next_skill_message(&mut peer_game, 5047, timeout)
            .await?
            .as_slice(),
    )?;
    ensure!(sync.guild_id == Some(guild_id), "peer guild sync mismatch");
    let full = GuildFullInfoNtf::decode(
        next_skill_message(&mut peer_game, 32213, timeout)
            .await?
            .as_slice(),
    )?;
    ensure!(
        full.member_info.len() == 2,
        "guild roster did not reach two"
    );

    game.send_raw(
        32233,
        &GuildMemberKickReq {
            tar_player_i_ds: vec![peer_role.id],
            ..Default::default()
        },
    )
    .await?;
    let kicked =
        GuildMemberKickResp::decode(next_skill_message(game, 32233, timeout).await?.as_slice())?;
    ensure!(kicked.result == 0, "guild kick refused");
    let sync = DbRoleGuildInfoIncrement::decode(
        next_skill_message(&mut peer_game, 5047, timeout)
            .await?
            .as_slice(),
    )?;
    ensure!(sync.guild_id == Some(0), "kicked member kept guild id");

    peer_game
        .send_raw(
            32211,
            &GuildRecommendListReq {
                search_name: "E2E".into(),
                count: 10,
                ..Default::default()
            },
        )
        .await?;
    let recommended = GuildRecommendListResp::decode(
        next_skill_message(&mut peer_game, 32211, timeout)
            .await?
            .as_slice(),
    )?;
    ensure!(
        recommended
            .guilds
            .iter()
            .any(|guild| guild.guid == guild_id),
        "guild recommendation missing created guild"
    );
    peer_game
        .send_raw(
            32223,
            &GuildEnterApplyReq {
                guild_ids: vec![guild_id],
                ..Default::default()
            },
        )
        .await?;
    let applied = GuildEnterApplyResp::decode(
        next_skill_message(&mut peer_game, 32223, timeout)
            .await?
            .as_slice(),
    )?;
    ensure!(applied.result == 0, "guild application refused");
    let change = GuildEnterApplyChangeNtf::decode(
        next_skill_message(game, 32225, timeout).await?.as_slice(),
    )?;
    ensure!(
        !change.change.is_empty(),
        "guild application notice missing"
    );
    game.send_raw(
        32224,
        &GuildEnterApplyOpeReq {
            agree: true,
            player_ids: vec![peer_role.id],
            ..Default::default()
        },
    )
    .await?;
    let approved =
        GuildEnterApplyOpeResp::decode(next_skill_message(game, 32224, timeout).await?.as_slice())?;
    ensure!(approved.result == 0, "guild application approval refused");
    let sync = DbRoleGuildInfoIncrement::decode(
        next_skill_message(&mut peer_game, 5047, timeout)
            .await?
            .as_slice(),
    )?;
    ensure!(
        sync.guild_id == Some(guild_id),
        "approved applicant did not join"
    );

    game.send_raw(
        32232,
        &GuildChangeOfficialReq {
            tar_player_id: peer_role.id,
            tar_official: 2,
            ..Default::default()
        },
    )
    .await?;
    let appointed = GuildChangeOfficialResp::decode(
        next_skill_message(game, 32232, timeout).await?.as_slice(),
    )?;
    ensure!(appointed.result == 0, "guild appointment refused");
    let sync = DbRoleGuildInfoIncrement::decode(
        next_skill_message(&mut peer_game, 5047, timeout)
            .await?
            .as_slice(),
    )?;
    ensure!(sync.official == Some(2), "guild appointment sync mismatch");

    game.send_raw(
        32230,
        &GuildEditReq {
            tp: ro3_proto::romsg::guild_edit_req::EditType::EditOfficalRight as i32,
            right: Some(GuildOfficalRight {
                data: vec![OfficalRight {
                    right_type: 2,
                    abled_official: vec![7, 9],
                }],
            }),
            ..Default::default()
        },
    )
    .await?;
    let rights = GuildEditResp::decode(next_skill_message(game, 32230, timeout).await?.as_slice())?;
    ensure!(rights.result == 0, "guild rights edit refused");
    let changed = GuildBaseInfoChangeNtf::decode(
        next_skill_message(&mut peer_game, 32231, timeout)
            .await?
            .as_slice(),
    )?;
    ensure!(
        changed
            .right
            .as_ref()
            .is_some_and(|right| !right.data.is_empty()),
        "guild rights notice missing"
    );
    next_skill_message(&mut peer_game, 5047, timeout).await?;

    peer_game.send_raw(32226, &GuildNewsReq::default()).await?;
    let news = GuildNewsResp::decode(
        next_skill_message(&mut peer_game, 32226, timeout)
            .await?
            .as_slice(),
    )?;
    ensure!(
        news.result == 0 && !news.datas.is_empty(),
        "guild news log empty"
    );
    peer_game.send_raw(32228, &GuildEventReq::default()).await?;
    let events = GuildEventResp::decode(
        next_skill_message(&mut peer_game, 32228, timeout)
            .await?
            .as_slice(),
    )?;
    ensure!(
        events.result == 0 && !events.datas.is_empty(),
        "guild event log empty"
    );

    game.send_raw(
        32230,
        &GuildEditReq {
            tp: ro3_proto::romsg::guild_edit_req::EditType::EditAnnounce as i32,
            announce: "updated by e2e".into(),
            ..Default::default()
        },
    )
    .await?;
    let edited = GuildEditResp::decode(next_skill_message(game, 32230, timeout).await?.as_slice())?;
    ensure!(
        edited.result == 0 && edited.announce == "updated by e2e",
        "guild edit refused"
    );
    let changed = GuildBaseInfoChangeNtf::decode(
        next_skill_message(&mut peer_game, 32231, timeout)
            .await?
            .as_slice(),
    )?;
    ensure!(
        changed
            .base
            .as_ref()
            .is_some_and(|base| base.announce == "updated by e2e"),
        "guild edit notice missing"
    );
    next_skill_message(&mut peer_game, 5047, timeout).await?;

    game.send_raw(32234, &GuildMemberLeaveReq::default())
        .await?;
    let left =
        GuildMemberLeaveResp::decode(next_skill_message(game, 32234, timeout).await?.as_slice())?;
    ensure!(left.result == 0, "guild leader leave refused");
    let sync = DbRoleGuildInfoIncrement::decode(
        next_skill_message(&mut peer_game, 5047, timeout)
            .await?
            .as_slice(),
    )?;
    ensure!(
        sync.official == Some(1),
        "guild leadership did not transfer"
    );
    peer_game
        .send_raw(32234, &GuildMemberLeaveReq::default())
        .await?;
    let left = GuildMemberLeaveResp::decode(
        next_skill_message(&mut peer_game, 32234, timeout)
            .await?
            .as_slice(),
    )?;
    ensure!(left.result == 0, "last guild member leave refused");
    println!("guild lifecycle: create/invite/join/transfer/disband verified");
    Ok(())
}

async fn party_dungeon_e2e(
    args: &Args,
    game: &mut Wire,
    role: &RoleSummary,
    credentials: &GateCredentials,
    public_key: &PublicKey,
    timeout: Duration,
) -> Result<()> {
    let peer_token = sdk_login(
        &args.http,
        &args.party_peer_identity,
        &args.party_peer_credential,
        timeout,
    )
    .await?;
    let mut peer_micro = Wire::connect(&args.micro, timeout).await?;
    handshake(&mut peer_micro, public_key).await?;
    let (peer_engine, peer_roles) = micro_login(&mut peer_micro, &peer_token).await?;
    let mut peer_game = Wire::connect(&args.game, timeout).await?;
    handshake(&mut peer_game, public_key).await?;
    game_connect(&mut peer_game, peer_engine, timeout).await?;
    let peer_role = match peer_roles.first() {
        Some(role) => role.clone(),
        None => {
            create_role(
                &mut peer_game,
                &args.party_peer_identity,
                &args.party_peer_role,
                timeout,
            )
            .await?
        }
    };
    let (peer_scene, peer_credentials) = select_role(
        &mut peer_game,
        &peer_role,
        &args.party_peer_identity,
        timeout,
    )
    .await?;
    bind_gate(&mut peer_micro, &peer_credentials).await?;
    send_ready(&mut peer_game, [true, false, false]).await?;
    scene_loaded(&mut peer_game, peer_scene, None, timeout).await?;
    let _ = credentials;

    game.send_raw(
        42000,
        &TeamCreateReq {
            team_type: TeamType::Five as i32,
            target_id: 1001,
            ..Default::default()
        },
    )
    .await?;
    let created =
        TeamCreateResp::decode(next_party_message(game, 42000, timeout).await?.as_slice())?;
    ensure!(
        created.result == 0 && created.team_id > 0,
        "party create failed"
    );
    next_party_message(game, 42026, timeout).await?;
    next_party_message(game, 42048, timeout).await?;
    game.send_raw(
        42004,
        &InviteIntoTeamReq {
            guid: peer_role.id,
            oper_guid: role.id,
        },
    )
    .await?;
    next_party_message(game, 42004, timeout).await?;
    let invite = NotifyInvitee::decode(
        next_party_message(&mut peer_game, 42005, timeout)
            .await?
            .as_slice(),
    )?;
    ensure!(
        invite.invite_guid == role.id
            && invite
                .team_total_simple_info
                .as_ref()
                .and_then(|info| info.info.as_ref())
                .is_some_and(|info| info.team_id == created.team_id),
        "bad party invite"
    );
    peer_game
        .send_raw(
            42006,
            &InviteeResp {
                team_id: created.team_id,
                is_agree: true,
                invite_guid: role.id,
                ..Default::default()
            },
        )
        .await?;
    let accepted = InviteeRespResp::decode(
        next_party_message(&mut peer_game, 42006, timeout)
            .await?
            .as_slice(),
    )?;
    ensure!(accepted.result == 0, "party accept failed");
    next_party_message(&mut peer_game, 42026, timeout).await?;
    let peer_roster = TeamTotalDetailInfo::decode(
        next_party_message(&mut peer_game, 42048, timeout)
            .await?
            .as_slice(),
    )?;
    ensure!(
        peer_roster.member_list.len() == 2,
        "party roster did not reach two"
    );
    next_party_message(game, 42026, timeout).await?;

    let match_data = MatchData {
        multi_dungeon: Some(ro3_proto::romsg::MultiDungeonMatchData {
            dungeon_id: 30333,
            multi_dungeon_id: 101,
            mark_id: 1,
        }),
        match_entry_id: 9001,
        ..Default::default()
    };
    game.send_raw(
        82681,
        &StartMatchReq {
            match_entry_id: 9001,
            match_data: Some(match_data.clone()),
            ..Default::default()
        },
    )
    .await?;
    for wire in [&mut *game, &mut peer_game] {
        let response =
            StartMatchResp::decode(next_skill_message(wire, 82681, timeout).await?.as_slice())?;
        ensure!(
            response.result == 0,
            "party match start refused: {response:?}"
        );
        let ready =
            MatchReadyNotify::decode(next_skill_message(wire, 82636, timeout).await?.as_slice())?;
        ensure!(ready.ready_infos.len() == 2, "party match roster mismatch");
    }
    game.send_raw(
        82634,
        &MatchReadyReminderReq {
            match_entry_id: 9001,
            player_id: role.id,
            reminded_player_id: peer_role.id,
        },
    )
    .await?;
    let reminder =
        MatchReadyReminderResp::decode(next_skill_message(game, 82634, timeout).await?.as_slice())?;
    ensure!(reminder.result == 0, "party match reminder refused");
    let notified = MatchReadyReminderNotify::decode(
        next_skill_message(&mut peer_game, 82635, timeout)
            .await?
            .as_slice(),
    )?;
    ensure!(
        notified.reminder_player_id == role.id,
        "party reminder target mismatch"
    );
    game.send_raw(
        82637,
        &MatchReadyReq {
            match_entry_id: 9001,
            player_id: role.id,
            is_ready: true,
        },
    )
    .await?;
    let response =
        MatchReadyResp::decode(next_skill_message(game, 82637, timeout).await?.as_slice())?;
    ensure!(response.result == 0, "leader match ready refused");
    for member in [&mut *game, &mut peer_game] {
        let ready =
            MatchReadyNotify::decode(next_skill_message(member, 82636, timeout).await?.as_slice())?;
        ensure!(ready.ready_infos.len() == 2, "leader ready roster mismatch");
    }
    peer_game
        .send_raw(
            82637,
            &MatchReadyReq {
                match_entry_id: 9001,
                player_id: peer_role.id,
                is_ready: true,
            },
        )
        .await?;
    let response = MatchReadyResp::decode(
        next_skill_message(&mut peer_game, 82637, timeout)
            .await?
            .as_slice(),
    )?;
    ensure!(response.result == 0, "peer match ready refused");
    for member in [&mut *game, &mut peer_game] {
        let ready =
            MatchReadyNotify::decode(next_skill_message(member, 82636, timeout).await?.as_slice())?;
        ensure!(ready.ready_infos.len() == 2, "peer ready roster mismatch");
    }
    for wire in [&mut *game, &mut peer_game] {
        let response =
            EnterDungeonRsp::decode(next_skill_message(wire, 30400, timeout).await?.as_slice())?;
        ensure!(
            response.result == 0,
            "party dungeon enter refused: {response:?}"
        );
        let switch = SwitchSceneLineResp::decode(
            next_skill_message(wire, 70010, timeout).await?.as_slice(),
        )?;
        ensure!(switch.scene_entry == 30333, "party dungeon switch mismatch");
    }
    for wire in [&mut *game, &mut peer_game] {
        wire.send_raw(
            30005,
            &SceneLoadedReq {
                scene_id: 30333,
                ..Default::default()
            },
        )
        .await?;
    }
    for (wire, expected_peer) in [
        (&mut *game, peer_role.id as u64),
        (&mut peer_game, role.id as u64),
    ] {
        let loaded =
            SceneLoadedResp::decode(next_skill_message(wire, 30005, timeout).await?.as_slice())?;
        ensure!(loaded.result == 0, "party dungeon scene load refused");
        let base = DungeonBaseInfoNotify::decode(
            next_skill_message(wire, 30401, timeout).await?.as_slice(),
        )?;
        let init = base
            .init_data
            .and_then(|data| data.multi_dungeon_init_data)
            .context("party dungeon omitted init data")?;
        ensure!(
            init.team_id == created.team_id,
            "party dungeon team id mismatch"
        );
        let mut saw_boss = false;
        let mut saw_peer = false;
        for _ in 0..3 {
            let view = AoIViewChangeData::decode(
                next_skill_message(wire, 31037, timeout).await?.as_slice(),
            )?;
            saw_boss |= view
                .bases
                .iter()
                .any(|entity| entity.entity_template_id == 150003);
            saw_peer |= view.bases.iter().any(|entity| entity.uuid == expected_peer);
            if saw_boss && saw_peer {
                break;
            }
        }
        ensure!(
            saw_boss && saw_peer,
            "party dungeon AOI missing boss or peer"
        );
    }

    for wire in [&mut *game, &mut peer_game] {
        wire.send_raw(30402, &LeaveDungeonReq::default()).await?;
        let response =
            LeaveDungeonRsp::decode(next_skill_message(wire, 30402, timeout).await?.as_slice())?;
        ensure!(response.result == 0, "party dungeon leave refused");
        let switch = SwitchSceneLineResp::decode(
            next_skill_message(wire, 70010, timeout).await?.as_slice(),
        )?;
        ensure!(switch.scene_entry == 10111, "party dungeon return mismatch");
        wire.send_raw(
            30005,
            &SceneLoadedReq {
                scene_id: 10111,
                ..Default::default()
            },
        )
        .await?;
        let loaded =
            SceneLoadedResp::decode(next_skill_message(wire, 30005, timeout).await?.as_slice())?;
        ensure!(loaded.result == 0, "party dungeon return load refused");
    }
    peer_game
        .send_raw(42001, &LeaveTeamReq { guid: peer_role.id })
        .await?;
    let left = LeaveTeamResp::decode(
        next_party_message(&mut peer_game, 42001, timeout)
            .await?
            .as_slice(),
    )?;
    ensure!(left.result == 0, "party peer leave failed");
    game.send_raw(42001, &LeaveTeamReq { guid: role.id })
        .await?;
    let left = LeaveTeamResp::decode(next_party_message(game, 42001, timeout).await?.as_slice())?;
    ensure!(left.result == 0, "party leader leave failed");
    println!("party dungeon: shared instance, boss AOI and return verified");
    Ok(())
}

async fn party_e2e(
    args: &Args,
    game: &mut Wire,
    role: &RoleSummary,
    credentials: &GateCredentials,
    public_key: &PublicKey,
    timeout: Duration,
) -> Result<()> {
    let peer_token = sdk_login(
        &args.http,
        &args.party_peer_identity,
        &args.party_peer_credential,
        timeout,
    )
    .await?;
    let mut peer_micro = Wire::connect(&args.micro, timeout).await?;
    handshake(&mut peer_micro, public_key).await?;
    let (peer_engine, peer_roles) = micro_login(&mut peer_micro, &peer_token).await?;
    let mut peer_game = Wire::connect(&args.game, timeout).await?;
    handshake(&mut peer_game, public_key).await?;
    game_connect(&mut peer_game, peer_engine, timeout).await?;
    let peer_role = match peer_roles.first() {
        Some(role) => role.clone(),
        None => {
            create_role(
                &mut peer_game,
                &args.party_peer_identity,
                &args.party_peer_role,
                timeout,
            )
            .await?
        }
    };
    let (peer_scene, peer_credentials) = select_role(
        &mut peer_game,
        &peer_role,
        &args.party_peer_identity,
        timeout,
    )
    .await?;
    bind_gate(&mut peer_micro, &peer_credentials).await?;
    send_ready(&mut peer_game, [true, false, false]).await?;
    scene_loaded(&mut peer_game, peer_scene, None, timeout).await?;
    info!(role = role.id, peer = peer_role.id, "party peers ready");

    let (refused, replay) = party_chat_join(game, "3_999999999", timeout).await?;
    ensure!(
        refused == 462 && replay.is_empty(),
        "solo party join was not refused"
    );
    ensure!(
        !party_chat_send(game, "3_999999999", "solo-intruder", timeout).await?,
        "solo party send was not refused"
    );
    party_chat_expect_quiet(game, Duration::from_millis(100)).await?;
    info!("party chat solo refusal passed");

    game.send_raw(
        42000,
        &TeamCreateReq {
            team_type: TeamType::Five as i32,
            target_id: 1001,
            ..Default::default()
        },
    )
    .await?;
    let created =
        TeamCreateResp::decode(next_party_message(game, 42000, timeout).await?.as_slice())?;
    if created.result != 0 || created.team_id <= 0 {
        bail!("party create failed: {created:?}");
    }
    next_party_message(game, 42026, timeout).await?;

    info!("party create/invite/accept passed");
    let roster =
        TeamTotalDetailInfo::decode(next_party_message(game, 42048, timeout).await?.as_slice())?;
    if roster.member_list.len() != 1 || roster.member_list[&role.id].team_index != 0 {
        bail!("bad initial roster");
    }

    game.send_raw(
        42004,
        &InviteIntoTeamReq {
            guid: peer_role.id,
            oper_guid: role.id,
        },
    )
    .await?;
    next_party_message(game, 42004, timeout).await?;
    let invite = NotifyInvitee::decode(
        next_party_message(&mut peer_game, 42005, timeout)
            .await?
            .as_slice(),
    )?;
    if invite.invite_guid != role.id
        || invite
            .team_total_simple_info
            .as_ref()
            .unwrap()
            .info
            .as_ref()
            .unwrap()
            .team_id
            != created.team_id
    {
        bail!("bad invite");
    }
    peer_game
        .send_raw(
            42006,
            &InviteeResp {
                team_id: created.team_id,
                is_agree: true,
                invite_guid: role.id,
                ..Default::default()
            },
        )
        .await?;
    let accepted = InviteeRespResp::decode(
        next_party_message(&mut peer_game, 42006, timeout)
            .await?
            .as_slice(),
    )?;
    if accepted.result != 0 {
        bail!("party accept failed");
    }
    next_party_message(&mut peer_game, 42026, timeout).await?;
    let peer_roster = TeamTotalDetailInfo::decode(
        next_party_message(&mut peer_game, 42048, timeout)
            .await?
            .as_slice(),
    )?;
    if peer_roster.member_list.len() != 2 || peer_roster.member_list[&peer_role.id].team_index != 1
    {
        bail!("bad joined roster");
    }
    next_party_message(game, 42026, timeout).await?;

    let flag = TeamFlagInfo {
        r#type: TeamFlagType::Position as i32,
        position: Some(Vec3 {
            x: 1.0,
            y: 2.0,
            z: 3.0,
        }),
        scene_id: peer_scene,
        map_id: peer_scene,
        ..Default::default()
    };
    game.send_raw(
        42015,
        &TeamSetFlagReq {
            slot: 1,
            flag_info: Some(flag),
            oper_guid: role.id,
        },
    )
    .await?;
    let flag_response =
        TeamSetFlagResp::decode(next_party_message(game, 42015, timeout).await?.as_slice())?;
    ensure!(
        flag_response.result == 0
            && flag_response.slot == 1
            && flag_response.flag_info.as_ref() == Some(&flag),
        "party flag response was not authoritative"
    );
    let peer_flag_response = TeamSetFlagResp::decode(
        next_party_message(&mut peer_game, 42015, timeout)
            .await?
            .as_slice(),
    )?;
    ensure!(
        peer_flag_response.result == 0
            && peer_flag_response.slot == 1
            && peer_flag_response.flag_info.as_ref() == Some(&flag),
        "party flag did not reach the peer"
    );
    info!("party flag sync passed");

    let party_group = format!("3_{}", created.team_id);
    for wire in [&mut *game, &mut peer_game] {
        let (result, replay) = party_chat_join(wire, &party_group, timeout).await?;
        ensure!(
            result == 0 && replay.is_empty(),
            "party member could not join party chat"
        );
    }
    ensure!(
        party_chat_send(game, &party_group, "party-cross-member", timeout).await?,
        "party leader chat refused"
    );
    party_chat_expect_push(&mut peer_game, "party-cross-member", timeout).await?;
    peer_game
        .send_raw_bytes(
            77010,
            &chat_frame(
                1,
                &ro3_proto::tencent_im::QuitChannelRequest {
                    channel_id: party_group.clone(),
                }
                .encode_to_vec(),
            ),
        )
        .await?;
    tokio::time::sleep(Duration::from_millis(100)).await;
    party_chat_expect_quiet(&mut peer_game, Duration::from_millis(100)).await?;
    let (result, replay) = party_chat_join(&mut peer_game, &party_group, timeout).await?;
    ensure!(
        result == 0 && replay == ["party-cross-member"],
        "late join did not replay party history: {replay:?}"
    );
    let (result, replay) = party_chat_join(&mut peer_game, &party_group, timeout).await?;
    ensure!(
        result == 0 && replay.is_empty(),
        "repeated party join replayed history"
    );
    info!("party chat cross-member delivery/history replay passed");

    let first_guid = party_buff_cast(game, &mut peer_game, peer_role.id, args, timeout).await?;
    let second_guid = party_buff_cast(game, &mut peer_game, peer_role.id, args, timeout).await?;
    if first_guid == second_guid {
        bail!("party cover buff refreshed its GUID instead of replacing it");
    }
    info!(
        first_guid,
        second_guid, "party buff apply/cover refresh passed"
    );

    if args.party_hymn_skill != 0 {
        party_hymn_cast(
            game,
            &mut peer_game,
            peer_role.id,
            args.party_hymn_skill,
            timeout,
        )
        .await?;
        info!("offertorium periodic party heal passed");
    }

    // Reconnect on the stable session ticket; the durable roster must resync.
    let mut replacement = Wire::connect(&args.game, timeout).await?;
    handshake(&mut replacement, public_key).await?;
    replacement
        .send(
            3,
            &ConnectServerReq {
                r#type: 1,
                entity_info: Some(credentials.mailbox.clone()),
                auth: Some(msgpack_binary(credentials.auth)),
                ..Default::default()
            }
            .encode_to_vec(),
        )
        .await?;
    let old_game = std::mem::replace(game, replacement);
    let rotated = read_reconnect_handshake(game, credentials, role.id).await?;
    drop(old_game);
    let mut replacement_micro = Wire::connect(&args.micro, timeout).await?;
    handshake(&mut replacement_micro, public_key).await?;
    bind_gate(&mut replacement_micro, &rotated).await?;
    send_ready(game, [true, true, true]).await?;
    let restored =
        read_party_reconnect_resync(game, role.id, peer_role.id, second_guid, timeout).await?;
    if restored.member_list.len() != 2
        || restored.member_list[&role.id].team_index != 0
        || restored.member_list[&peer_role.id].team_index != 1
    {
        bail!("reconnect did not resync durable party");
    }
    ensure!(
        restored
            .info
            .as_ref()
            .and_then(|info| info.flag_list.get(&1))
            == Some(&flag),
        "reconnect did not resync the party flag"
    );
    info!("party reconnect resync passed");
    let (result, replay) = party_chat_join(game, &party_group, timeout).await?;
    ensure!(
        result == 0,
        "reconnect party join was refused: result={result} replay={replay:?}"
    );
    if args.party_hymn_skill != 0 {
        party_hymn_tick(&mut peer_game, peer_role.id, args.party_hymn_skill, timeout).await?;
        info!("offertorium reconnect ownership passed");
    }

    game.send_raw(
        42007,
        &TeamOperateReq {
            oper: ro3_proto::romsg::TeamOperationType::TeamOperTypeChangeLeader as i32,
            target_guid: peer_role.id,
            oper_guid: role.id,
        },
    )
    .await?;
    let operated =
        TeamOperateResp::decode(next_party_message(game, 42007, timeout).await?.as_slice())?;
    if operated.result != 0 {
        bail!("leader transfer failed");
    }
    next_party_message(game, 42008, timeout).await?;
    let changed =
        TeamMemberChangeResp::decode(next_party_message(game, 42050, timeout).await?.as_slice())?;
    if changed.member_list[&peer_role.id].title != ro3_proto::romsg::TeamTitleType::Leader as i32 {
        bail!("leader card not updated");
    }
    next_party_message(&mut peer_game, 42008, timeout).await?;
    next_party_message(&mut peer_game, 42050, timeout).await?;
    info!("party leader transfer passed");

    peer_game
        .send_raw(
            42007,
            &TeamOperateReq {
                oper: ro3_proto::romsg::TeamOperationType::TeamOperTypeKick as i32,
                target_guid: role.id,
                oper_guid: peer_role.id,
            },
        )
        .await?;
    next_party_message(&mut peer_game, 42007, timeout).await?;
    info!("party kick accepted");
    info!("party kick leader notice received");
    let kicked = BroadCastMemberLeave::decode(
        next_party_message(&mut peer_game, 42037, timeout)
            .await?
            .as_slice(),
    )?;
    if kicked.guid != role.id {
        bail!("wrong kicked member");
    }
    let kick_notice = ro3_proto::romsg::TeamOperateNotify::decode(
        next_party_message(game, 42008, timeout).await?.as_slice(),
    )?;
    if kick_notice.target_guid != role.id {
        bail!("wrong kick notice target");
    }
    let cleared = loop {
        let (id, body) = game.next_game_message().await?;
        if id == 31049 {
            let base = EntityBase::decode(body.as_slice())?;
            if base.uuid == role.id as u64 && base.notify_type == 4 {
                break base;
            }
        }
    };
    if cleared.team_id != 0 {
        bail!("kicked member retained team identity");
    }
    info!("party kick cleanup passed");
    ensure!(
        !party_chat_send(game, &party_group, "kicked-chat", timeout).await?,
        "kicked member could still send party chat"
    );
    let (result, replay) = party_chat_join(game, &party_group, timeout).await?;
    ensure!(
        result == 462 && replay.is_empty(),
        "kicked member rejoined party chat"
    );
    ensure!(
        party_chat_send(&mut peer_game, &party_group, "after-kick", timeout).await?,
        "remaining party member chat refused"
    );
    party_chat_expect_quiet(game, Duration::from_millis(150)).await?;
    info!("party chat kick cleanup passed");
    peer_game
        .send_raw(42001, &LeaveTeamReq { guid: peer_role.id })
        .await?;
    if LeaveTeamResp::decode(
        next_party_message(&mut peer_game, 42001, timeout)
            .await?
            .as_slice(),
    )?
    .result
        != 0
    {
        bail!("disband failed");
    }
    println!("party E2E passed: create/invite/accept/reconnect/transfer/kick/disband");
    Ok(())
}

async fn party_buff_cast(
    game: &mut Wire,
    peer: &mut Wire,
    peer_role: i64,
    args: &Args,
    timeout: Duration,
) -> Result<i64> {
    game.send_raw(
        31102,
        &CastSkillReq {
            skill_id: args.party_buff_skill,
            target_id: peer_role,
            ..Default::default()
        },
    )
    .await?;
    let reply = CastSkillRsp::decode(next_party_message(game, 31102, timeout).await?.as_slice())?;
    if reply.result != 0 {
        bail!("party buff cast refused: {reply:?}");
    }
    let update =
        BuffUpdateNotify::decode(next_party_message(peer, 31104, timeout).await?.as_slice())?;
    if update.unit_id != peer_role {
        bail!("party buff landed on the wrong unit");
    }
    let buff = update
        .buffs
        .iter()
        .find(|buff| buff.config_id == args.party_buff_config)
        .with_context(|| format!("peer did not receive buff {}", args.party_buff_config))?;
    Ok(buff.buff_guid)
}

async fn party_hymn_cast(
    game: &mut Wire,
    peer: &mut Wire,
    peer_role: i64,
    skill: i32,
    timeout: Duration,
) -> Result<()> {
    game.send_raw(
        31102,
        &CastSkillReq {
            skill_id: skill,
            target_id: peer_role,
            ..Default::default()
        },
    )
    .await?;
    let reply = CastSkillRsp::decode(next_party_message(game, 31102, timeout).await?.as_slice())?;
    if reply.result != 0 {
        bail!("offertorium cast refused: {reply:?}");
    }
    party_hymn_tick(peer, peer_role, skill, timeout).await
}

async fn party_hymn_tick(
    peer: &mut Wire,
    peer_role: i64,
    skill: i32,
    timeout: Duration,
) -> Result<()> {
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        let (id, body) = peer.next_game_message().await?;
        if id != 31101 {
            continue;
        }
        let hit = SkillHitInfo::decode(body.as_slice())?;
        if hit.skill_id != skill {
            continue;
        }
        if hit
            .dsts
            .iter()
            .any(|dst| dst.dst_id == peer_role && dst.damage_type == 1)
        {
            return Ok(());
        }
    }
    bail!("offertorium heal tick did not arrive")
}

async fn scene_loaded(
    wire: &mut Wire,
    scene: i64,
    expect_max_hp: Option<i64>,
    timeout: Duration,
) -> Result<(SelfStats, Vec<(u32, Vec<u8>)>)> {
    wire.send_raw(
        30005,
        &SceneLoadedReq {
            scene_id: scene,
            view_max_count: 100,
            ..Default::default()
        },
    )
    .await?;
    let deadline = tokio::time::Instant::now() + timeout;
    let mut loaded = false;
    let mut self_entity = false;
    let mut end_frame = false;
    let mut max_hp = None;
    let mut hp = None;
    let mut pending = Vec::new();
    while tokio::time::Instant::now() < deadline {
        let (msg_id, payload) = wire.next_game_message().await?;
        match msg_id {
            30005 => loaded = true,
            31005 => {
                self_entity = true;
                let entity = EntitySelf::decode(payload.as_slice())?;
                max_hp = entity.base.as_ref().and_then(|base| {
                    base.property
                        .iter()
                        .find(|property| property.idx == 101)
                        .map(|property| property.data)
                });
                hp = entity.base.as_ref().and_then(|base| {
                    base.property
                        .iter()
                        .find(|property| property.idx == 2000)
                        .map(|property| property.data)
                });
            }
            31053 => end_frame = true,
            _ => pending.push((msg_id, payload)),
        }
        if loaded && self_entity && end_frame {
            if let Some(expected) = expect_max_hp {
                match max_hp {
                    Some(value) if value == expected => println!("self max hp: {value}"),
                    Some(value) => bail!("self max hp {value}, expected {expected}"),
                    None => bail!("self entity carries no max HP property"),
                }
            }
            return Ok((SelfStats { hp, max_hp }, pending));
        }
    }
    bail!("scene load sequence incomplete (loaded={loaded} self={self_entity} end={end_frame})");
}

/// A monster to kill and the skill to do it with.
#[derive(Debug, Clone, Copy)]
struct Attack {
    template: u64,
    skill: i32,
}

/// The attack's progress: the monster seen, the cast cadence and the replies.
struct AttackRun {
    attack: Attack,
    target: Option<i64>,
    killed: Option<i64>,
    respawned: Option<i64>,
    hp: HashMap<i64, i64>,
    casts: u32,
    accepted: u32,
    last_error: Option<i32>,
    next_cast: tokio::time::Instant,
}

struct StrengthenRun {
    grid: i32,
    response: Option<StrengthenEquipmentRsp>,
    synced: bool,
    stats_pushed: bool,
}

struct RefineRun {
    grid: i32,
    response: Option<RefineEquipmentRsp>,
    synced: bool,
    stats_pushed: bool,
}

/// A stat allocation and the evidence it was accepted: the 31500 reply, the 5067 plan sync
/// and the 31008 attribute push; then the optional 31504 switch and 31505 rename with the
/// syncs that follow each.
struct AllocationRun {
    plan_index: i32,
    request: HashMap<i32, i32>,
    response: Option<AllocateAttrPointRsp>,
    plan: Option<BaseAttrInfoIncrement>,
    stats_pushed: bool,
    switch_to: Option<i32>,
    switch_response: Option<PlanAttrPointChangeResq>,
    switch_plan: Option<BaseAttrInfoIncrement>,
    sent_switch: bool,
    rename: Option<String>,
    rename_response: Option<PlanAttrPointNameChangeResq>,
    rename_plan: Option<BaseAttrInfoIncrement>,
    sent_rename: bool,
}

impl AllocationRun {
    fn allocation_done(&self) -> bool {
        self.response.is_some() && self.plan.is_some() && self.stats_pushed
    }

    fn switch_done(&self) -> bool {
        self.switch_to.is_none_or(|_| match &self.switch_response {
            Some(response) if response.result == 0 => self.switch_plan.is_some(),
            Some(_) => true,
            None => false,
        })
    }

    fn rename_done(&self) -> bool {
        self.rename
            .as_ref()
            .is_none_or(|_| match &self.rename_response {
                Some(response) if response.result == 0 => self.rename_plan.is_some(),
                Some(_) => true,
                None => false,
            })
    }

    fn complete(&self) -> bool {
        self.allocation_done() && self.switch_done() && self.rename_done()
    }
}

/// A damaging skill cast once at the attack target: its 31102 reply and the SP the server
/// published for the cost.
struct SkillCastRun {
    skill: i32,
    heal: bool,
    /// A buff-only cast on the role itself: it needs the 31104 that places the buff.
    buff: bool,
    /// A `_kBuff2` cast targets the attack monster instead of the role.
    hostile: bool,
    started: bool,
    response: Option<CastSkillRsp>,
    /// The first 31113 entry received after the accepted reply.
    cooldown: Option<ro3_proto::romsg::SkillCdInfo>,
    expect_cooldown: bool,
    sp_after: Option<i64>,
    /// The 31101 `DamageType.Heal` amount.
    healed: Option<i64>,
    /// The buff's config id and GUID from the 31104 (`--buff-skill`).
    buff_config: Option<i32>,
    buff_guid: Option<i64>,
    /// The shield (property 2003) the 31048 beside the buff carried.
    buff_shield: Option<i64>,
    /// A periodic damage tick's HP loss, including shield absorption separately.
    periodic_damage: Option<i64>,
    periodic_shield: Option<i64>,
    periodic_heal: Option<i64>,
    control_status: Option<u64>,
    control_forbidden: Option<u64>,
    control_stagger: Option<u64>,
    control_cleared: bool,
    refusal_sent: bool,
    refusal: Option<CastSkillRsp>,
    expect_periodic_damage: bool,
    expect_periodic_heal: bool,
    expect_halo_buff: Option<i32>,
    expect_control_state: Option<i32>,
    expect_control_cleared: bool,
    expect_control_refusal: bool,
    /// The BuffConfig placed on the attack monster by a `_kBuff2` cast.
    monster_buff: Option<i32>,
    /// The monster's effective speed (113) after the hostile buff's 31048.
    monster_speed: Option<i64>,
    /// The monster gained Stun (state ordinal 18) through 31048.
    monster_stun: bool,
    expect_buff: Option<i32>,
    expect_speed: Option<i64>,
    expect_stun: bool,
    /// Damaged monsters the cast's own 31101 carried.
    targets: u32,
    expect_targets: u32,
}

impl SkillCastRun {
    /// The reply and, for a buff cast, the buff placement (31104 and the 31048 that follows
    /// it with the live shield) have all arrived.
    fn complete(&self) -> bool {
        self.response.is_some()
            && (!self.expect_cooldown || self.cooldown.is_some())
            && (!self.buff
                || self.hostile
                || (self.buff_config.is_some() && self.buff_shield.is_some()))
            && self
                .expect_buff
                .is_none_or(|expected| self.monster_buff == Some(expected))
            && self
                .expect_speed
                .is_none_or(|expected| self.monster_speed == Some(expected))
            && (!self.expect_stun || self.monster_stun)
            && (!self.expect_periodic_damage || self.periodic_damage.is_some())
            && (!self.expect_periodic_heal || self.periodic_heal.is_some())
            && self
                .expect_halo_buff
                .is_none_or(|expected| self.buff_config == Some(expected))
            && self.expect_control_state.is_none_or(|state| {
                self.control_status
                    .is_some_and(|bits| bits & (1u64 << (state - 1)) != 0)
            })
            && (!self.expect_control_cleared || self.control_cleared)
            && (!self.expect_control_refusal
                || self
                    .refusal
                    .as_ref()
                    .is_some_and(|reply| reply.result == 3004))
    }
}

/// A pack arrange request: its reply and the 5009 sync that follows it.
struct SortRun {
    pack: i32,
    sent: bool,
    response: Option<ArrangeItemRes>,
    synced: bool,
}

/// An item use: the guid picked out of the bag, its stack, the reply and the 5009 after it.
struct UseRun {
    entry: i64,
    count: i32,
    destination: Option<i32>,
    choice: std::collections::HashMap<i32, i32>,
    switched: bool,
    loaded: bool,
    guid: i64,
    stack_before: i32,
    sent: bool,
    response: Option<ItemUseResp>,
    reward: Option<GetRewardNotify>,
    reward_notices: u32,
    bag_after_reply: bool,
    reward_after_bag: bool,
    base_after_reward: bool,
    expect_reward: bool,
    synced: bool,
    buff_config: Option<i32>,
    expect_buff: Option<i32>,
}

impl UseRun {
    fn complete(&self) -> bool {
        self.response.is_some()
            && self.synced
            && self
                .destination
                .is_none_or(|_| self.switched && self.loaded)
            && self
                .expect_buff
                .is_none_or(|expected| self.buff_config == Some(expected))
            && (!self.expect_reward || (self.reward_notices == 1 && self.base_after_reward))
    }
}

/// A 31326 craft: the client recipe, reply and the 5009 committed with its output.
struct CombineRun {
    entry: i32,
    count: i32,
    costs: std::collections::BTreeMap<i32, i32>,
    sent: bool,
    response: Option<ItemCombineResp>,
    synced: bool,
    stack_before: i32,
}

impl CombineRun {
    fn complete(&self) -> bool {
        self.response.is_some() && self.synced
    }
}

/// A 31327 dismantle: consume one selected stack, then verify the committed 5009.
struct DecomposeRun {
    entry: i32,
    expected_returns: Vec<(i32, i64)>,
    expect_locked: bool,
    guid: i64,
    stack_before: i32,
    sent: bool,
    response: Option<ItemDecomposeResp>,
    synced: bool,
}

impl DecomposeRun {
    fn complete(&self) -> bool {
        self.response.is_some() && (self.synced || self.expect_locked)
    }
}

/// A 31329 protection round-trip: lock, verify 5009, unlock and verify 5009 again.
struct LockRun {
    entry: i32,
    keep_locked: bool,
    phase: u8,
    guid: i64,
    sent: bool,
    response: Option<ItemLockDecomposeResp>,
    synced: bool,
    synced_locked: Option<bool>,
}

impl LockRun {
    fn complete(&self) -> bool {
        self.phase == if self.keep_locked { 1 } else { 2 } && self.response.is_some() && self.synced
    }
}

/// One 31401 appraisal batch and the committed 5009 that follows it.
struct AppraiseRun {
    entry: i32,
    guid: i64,
    sent: bool,
    response: Option<EquipAppraiseResp>,
    synced: bool,
    synced_item: Option<ro3_proto::romsg::ItemBaseInfo>,
}

impl AppraiseRun {
    fn complete(&self) -> bool {
        self.response.is_some() && self.synced
    }
}

/// One 31328 tab replacement, its reply and the 5009 field-80 snapshot.
struct AutoDecomposeRun {
    setting: ItemAutoDecomposeSettingReq,
    sent: bool,
    response: Option<ItemAutoDecomposeSettingResp>,
    synced: bool,
}

impl AutoDecomposeRun {
    fn complete(&self) -> bool {
        self.response.is_some() && self.synced
    }
}

/// An equipment operation: the guid picked out of the bag, the reply and the 5007 after it.
struct EquipRun {
    entry: i64,
    guid: i64,
    sent: bool,
    response: Option<EquipItemOprResp>,
    synced: bool,
    /// Max HP (101) from the 31008 published after the equip.
    max_hp_after: Option<i64>,
    /// The expected increase over the self entity's max HP.
    hp_gain: Option<i64>,
}

impl EquipRun {
    /// The reply, the sync and (when asked) the max HP push have all arrived.
    fn complete(&self) -> bool {
        self.response.is_some()
            && self.synced
            && (self.hp_gain.is_none() || self.max_hp_after.is_some())
    }
}

/// Rename plan 0, switch to plan 1 and back; each phase waits for its pre-reply datasets.
#[derive(Default)]
struct PlanRun {
    phase: u8,
    sent: bool,
    rename: Option<EquipChangePlanNameResp>,
    rename_before_reply: bool,
    first_switch: Option<EquipSwitchPlanResp>,
    first_before_reply: bool,
    switch: Option<EquipSwitchPlanResp>,
    bag_before_reply: bool,
    equip_before_reply: bool,
    bag_synced: bool,
    equip_synced: bool,
    name_synced: bool,
}

impl PlanRun {
    fn complete(&self) -> bool {
        self.phase == 4
            && self.rename.as_ref().is_some_and(|reply| reply.result == 0)
            && self.rename_before_reply
            && self
                .first_switch
                .as_ref()
                .is_some_and(|reply| reply.result == 0 && reply.current_plan == 1)
            && self.first_before_reply
            && self
                .switch
                .as_ref()
                .is_some_and(|reply| reply.result == 0 && reply.current_plan == 0)
            && self.bag_before_reply
            && self.equip_before_reply
            && self.bag_synced
            && self.equip_synced
    }
}

/// A 31406 insert followed by 31407 removal, checking the full 5009 storage pack and power.
/// With `--card-transfer-cycle`, two cards are inserted into one worn grid's sockets 1/2
/// and atomically swapped.
#[derive(Default)]
struct CardRun {
    entry: i64,
    transfer_entry: i64,
    grid: i32,
    guid: i64,
    second_guid: i64,
    phase: u8,
    sent: bool,
    insert: Option<EquipmentCardInsertResp>,
    second_insert: Option<EquipmentCardInsertResp>,
    transfer: Option<EquipmentCardTransferResp>,
    remove: Option<EquipmentCardRemoveResp>,
    second_remove: Option<EquipmentCardRemoveResp>,
    bag_synced: bool,
    bag_before_reply: bool,
    insert_bag_before_reply: bool,
    socketed: bool,
    swapped: bool,
    restored: bool,
    second_restored: bool,
    power_after: [Option<i64>; 5],
    atk_before: Option<i64>,
    atk_after: [Option<i64>; 5],
    atk_revision_before: [u64; 5],
    power_revision_before: [u64; 5],
    stats_before_reply: [bool; 5],
    power_before_reply: [bool; 5],
}

impl CardRun {
    fn expected_atk(&self, phase: usize) -> Option<i64> {
        let base = self.atk_before?;
        Some(match (self.transfer_entry != 0, phase) {
            (false, 0) => base + 3,
            (false, 1) => base,
            (true, 0) => base + 3,
            (true, 1 | 2) => base + 8,
            (true, 3) => base + 3,
            (true, 4) => base,
            _ => return None,
        })
    }

    fn expected_power(&self, phase: usize) -> Option<i64> {
        match (self.transfer_entry != 0, phase) {
            (false, 0) => Some(9),
            (false, 1) => Some(0),
            (true, 0) => Some(9),
            (true, 1 | 2) => Some(18),
            (true, 3) => Some(9),
            (true, 4) => Some(0),
            _ => None,
        }
    }

    fn complete(&self) -> bool {
        let done = if self.transfer_entry == 0 {
            self.phase == 2 && self.remove.as_ref().is_some_and(|reply| reply.result == 0)
        } else {
            self.phase == 5
                && self
                    .transfer
                    .as_ref()
                    .is_some_and(|reply| reply.result == 0)
                && self.remove.as_ref().is_some_and(|reply| reply.result == 0)
                && self
                    .second_remove
                    .as_ref()
                    .is_some_and(|reply| reply.result == 0)
                && self
                    .second_insert
                    .as_ref()
                    .is_some_and(|reply| reply.result == 0)
                && self.swapped
                && self.second_restored
        };
        let phases = if self.transfer_entry == 0 { 2 } else { 5 };
        done && self.insert.as_ref().is_some_and(|reply| reply.result == 0)
            && self.bag_before_reply
            && self.insert_bag_before_reply
            && self.socketed
            && self.restored
            && (0..phases).all(|phase| {
                self.atk_after[phase].is_some()
                    && self.atk_after[phase] == self.expected_atk(phase)
                    && self.power_after[phase] == self.expected_power(phase)
                    && self.stats_before_reply[phase]
                    && self.power_before_reply[phase]
            })
    }
}

/// A 31412 rename followed by 31411 switches to an empty plan and back while a card is
/// socketed. Every switch must publish 5009 and 5026 before its reply.
#[derive(Default)]
struct CardPlanRun {
    phase: u8,
    sent: bool,
    rename: Option<StorageholeChangeNameResp>,
    first_switch: Option<CardSwitchPlanResp>,
    restore_switch: Option<CardSwitchPlanResp>,
    sync: Option<DbStorageHoleInfoIncrement>,
    name_seen: bool,
    name_before_reply: bool,
    bag_synced: bool,
    plan_synced: bool,
    first_bag_before_reply: bool,
    first_plan_before_reply: bool,
    restore_bag_before_reply: bool,
    restore_plan_before_reply: bool,
    empty_seen: bool,
    restored_seen: bool,
    atk_empty: Option<i64>,
    atk_restored: Option<i64>,
    atk_revision_before: [u64; 2],
    stats_before_reply: [bool; 2],
}

impl CardPlanRun {
    fn complete(&self) -> bool {
        self.phase == 3
            && self.rename.as_ref().is_some_and(|reply| reply.result == 0)
            && self
                .first_switch
                .as_ref()
                .is_some_and(|reply| reply.result == 0 && reply.current_plan == 2)
            && self
                .restore_switch
                .as_ref()
                .is_some_and(|reply| reply.result == 0 && reply.current_plan == 1)
            && self.name_seen
            && self.name_before_reply
            && self.first_bag_before_reply
            && self.first_plan_before_reply
            && self.restore_bag_before_reply
            && self.restore_plan_before_reply
            && self.empty_seen
            && self.restored_seen
            && self.atk_empty < self.atk_restored
            && self.stats_before_reply[..2].iter().all(|seen| *seen)
    }
}

/// A 31409 craft request, its 5009-before-reply exchange and its reply-before-5007 counters.
#[derive(Default)]
struct CraftRun {
    rank: i32,
    subtype: i32,
    materials: std::collections::BTreeMap<i32, i32>,
    sent: bool,
    response: Option<EquipCraftResp>,
    bag_synced: bool,
    bag_before_reply: bool,
    equip_synced: bool,
}

impl CraftRun {
    fn complete(&self) -> bool {
        self.response.as_ref().is_some_and(|reply| {
            reply.result != 0
                || (reply.item.is_some()
                    && self.bag_synced
                    && self.bag_before_reply
                    && self.equip_synced)
        })
    }
}

/// A 31415 enchant: the gear and scroll picked out of the bag (or the worn gear from 5007),
/// the reply, and the bag snapshot that precedes it. Worn gear also publishes 5007 before
/// the reply and power afterwards.
struct EnchantRun {
    equip_entry: i64,
    scroll_entry: i64,
    equip_guid: i64,
    scroll_guid: i64,
    scroll_stack_before: i32,
    /// The currency balances when the request was sent, for the refusal path.
    currency_before: std::collections::BTreeMap<i32, i64>,
    worn: bool,
    /// Send a scroll guid that is not in the bag and expect result 150 with no consumption.
    missing_scroll: bool,
    sent: bool,
    response: Option<EnchantResp>,
    /// A 5009 arrived while the request was awaiting its reply (scroll consumption and enchant).
    bag_synced: bool,
    /// The 5009 arrived before the 31415 reply.
    bag_before_reply: bool,
    /// A 5007 arrived while the request was awaiting its reply (worn gear's enchant and score).
    equip_synced: bool,
    /// The 5007 arrived before the 31415 reply.
    equip_before_reply: bool,
    /// The 31502 the worn-gear enchant published.
    power_change: Option<PlayerChangePowerNtf>,
}

impl EnchantRun {
    fn complete(&self) -> bool {
        let Some(response) = &self.response else {
            return false;
        };
        // A refusal answers with no state sync.
        if response.result != 0 {
            return true;
        }
        self.bag_synced
            && self.bag_before_reply
            && (!self.worn || (self.equip_synced && self.equip_before_reply))
    }
}

/// What the observer collects: the awaited entity, the monster walks, the uid-to-template
/// map that tells a chase (a walk from the aggressive monster) from a roam, this role's
/// hits and HP, and the attack's kill.
#[derive(Default)]
struct Watch {
    seen: bool,
    watched_entity: Option<u64>,
    movements: u32,
    templates: HashMap<i64, u64>,
    /// Walks that arrived before their entity's template mapping.
    unclassified_walks: Vec<i64>,
    chases: u32,
    expect_chase: Option<u64>,
    expect_shield_hit: bool,
    own_role: i64,
    hp_before: Option<i64>,
    hp_after: Option<i64>,
    hits: u32,
    hit_damage: i64,
    teleported: bool,
    /// The part of an incoming hit a support shield absorbed (`DamageInfo.sheild_damage`).
    hit_shield: Option<i64>,
    attack: Option<AttackRun>,
    boss_opener_skill: Option<i32>,
    boss_opener_message: Option<u32>,
    boss_opener_seen: u32,
    skill_cast: Option<SkillCastRun>,
    allocation: Option<AllocationRun>,
    /// The latest 5066 level/EXP sync.
    base: Option<RoleBaseInfoIncrement>,
    /// The latest 31322 EXP float notice (the kill's reward).
    reward: Option<GetRewardNotify>,
    /// The latest 5009 bag sync.
    bag: Option<DbItemsInfoIncrement>,
    /// The bag pack this run arranges.
    sort: Option<SortRun>,
    /// The item this run uses.
    use_item: Option<UseRun>,
    /// The recipe this run crafts.
    combine: Option<CombineRun>,
    /// The stack this run dismantles.
    decompose: Option<DecomposeRun>,
    /// The bag item this run locks and unlocks.
    lock: Option<LockRun>,
    /// The auto-decompose tab this run replaces.
    auto_decompose: Option<AutoDecomposeRun>,
    /// The 31330 automatic decompose result for this award.
    auto_notice: Option<ItemAutoDecomposeTipsNtf>,
    /// The equipment this run appraises.
    appraise: Option<AppraiseRun>,
    /// The item this run wears.
    equip: Option<EquipRun>,
    /// The grid upgrades this run requests.
    strengthen: Option<StrengthenRun>,
    refine: Option<RefineRun>,
    /// The saved equipment set cycle this run requests.
    plan: Option<PlanRun>,
    /// The socketed card cycle this run requests.
    card: Option<CardRun>,
    /// The saved card-layout cycle between insertion and removal.
    card_plan: Option<CardPlanRun>,
    /// The craft this run requests.
    craft: Option<CraftRun>,
    /// The enchant this run requests.
    enchant: Option<EnchantRun>,
    upgrade_pending: bool,
    /// The latest 5007 equipment sync.
    equip_info: Option<DbEquipInfoIncrement>,
    /// The latest 5056 open-function sync.
    function_open: Option<FunctionOpenInfoIncrement>,
    /// The latest 31502 power change and 31503 package.
    power_change: Option<PlayerChangePowerNtf>,
    power_package: Option<PlayerPowerPackageNtf>,
    /// An acknowledged stat/equip mutation is waiting for its follow-up 31503 package.
    power_pending: bool,
    /// The self entity's max HP (101) at scene load.
    self_max_hp: Option<i64>,
    /// The latest own ATK (103) from 31008.
    atk: Option<i64>,
    /// Monotonic count of own 31008 pushes carrying ATK, including unchanged transfer totals.
    atk_revision: u64,
    /// Monotonic count of 31502 power changes; unchanged transfers publish none.
    power_revision: u64,
    /// A buff another player's 31104 placed on its unit.
    peer_buff: Option<i32>,
    expect_peer_buff: Option<i32>,
}

/// What the observer must see, the role's HP to read its own hits against, and the monster
/// to kill.
struct Observation<'a> {
    forbid_scene_churn: bool,
    target: Option<&'a Target>,
    attack: Option<Attack>,
    boss_opener_skill: Option<i32>,
    boss_opener_message: Option<u32>,
    cast_skill: Option<i32>,
    expect_skill_targets: u32,
    expect_item: Option<i64>,
    expect_currency: Option<i32>,
    sort_bag: Option<i32>,
    use_item: Option<i64>,
    use_item_count: i32,
    expect_item_reward: bool,
    use_item_map: Option<i32>,
    use_item_choice: std::collections::HashMap<i32, i32>,
    wait_after_item_use: u64,
    expect_teleport: bool,
    expect_item_buff: Option<i32>,
    combine_item: Option<CombineRun>,
    decompose_item: Option<DecomposeRun>,
    lock_item: Option<LockRun>,
    auto_decompose_setting: Option<AutoDecomposeRun>,
    expect_auto_decompose: bool,
    appraise_item: Option<AppraiseRun>,
    equip_item: Option<i64>,
    heal_skill: Option<i32>,
    buff_skill: Option<i32>,
    allocation: Option<AllocationRun>,
    strengthen: Option<StrengthenRun>,
    refine: Option<RefineRun>,
    plan: Option<PlanRun>,
    card: Option<CardRun>,
    card_plan: Option<CardPlanRun>,
    craft: Option<CraftRun>,
    enchant: Option<EnchantRun>,
    pending: &'a [(u32, Vec<u8>)],
    stay: Duration,
    own_role: i64,
    hp_before: Option<i64>,
    self_max_hp: Option<i64>,
    equip_hp_gain: Option<i64>,
    expect_movement: bool,
    expect_chase: Option<u64>,
    expect_hit: bool,
    expect_shield_hit: bool,
    expect_periodic_damage: bool,
    expect_periodic_heal: bool,
    expect_halo_buff: Option<i32>,
    expect_control_state: Option<i32>,
    expect_control_cleared: bool,
    expect_control_refusal: bool,
    expect_skill_cooldown: bool,
    expect_monster_buff: Option<i32>,
    expect_monster_speed: Option<i64>,
    expect_monster_stun: bool,
    expect_peer_buff: Option<i32>,
}

async fn observe(wire: &mut Wire, observation: Observation<'_>) -> Result<()> {
    let Observation {
        target,
        attack,
        boss_opener_skill,
        boss_opener_message,
        cast_skill,
        expect_skill_targets,
        expect_item,
        expect_currency,
        sort_bag,
        use_item,
        use_item_count,
        expect_item_reward,
        use_item_map,
        use_item_choice,
        wait_after_item_use,
        expect_teleport,
        expect_item_buff,
        combine_item,
        decompose_item,
        lock_item,
        auto_decompose_setting,
        expect_auto_decompose,
        appraise_item,
        equip_item,
        heal_skill,
        buff_skill,
        allocation,
        strengthen,
        refine,
        plan,
        card,
        card_plan,
        craft,
        enchant,
        pending,
        stay,
        own_role,
        hp_before,
        self_max_hp,
        equip_hp_gain,
        expect_movement,
        expect_chase,
        expect_hit,
        expect_shield_hit,
        expect_periodic_damage,
        expect_periodic_heal,
        expect_halo_buff,
        expect_control_state,
        expect_control_cleared,
        expect_control_refusal,
        expect_skill_cooldown,
        expect_monster_buff,
        expect_monster_speed,
        expect_monster_stun,
        forbid_scene_churn,
        expect_peer_buff,
    } = observation;
    let deadline = tokio::time::Instant::now() + stay;
    let mut watch = Watch {
        expect_chase,
        expect_shield_hit,
        own_role,
        hp_before,
        self_max_hp,
        expect_peer_buff,
        skill_cast: cast_skill
            .or(heal_skill)
            .or(buff_skill)
            .map(|skill| SkillCastRun {
                skill,
                heal: heal_skill.is_some(),
                buff: buff_skill.is_some(),
                hostile: expect_monster_buff.is_some(),
                expect_buff: expect_monster_buff,
                expect_speed: expect_monster_speed,
                expect_stun: expect_monster_stun,
                started: false,
                response: None,
                cooldown: None,
                expect_cooldown: expect_skill_cooldown,
                sp_after: None,
                healed: None,
                buff_config: None,
                buff_guid: None,
                buff_shield: None,
                periodic_damage: None,
                periodic_shield: None,
                periodic_heal: None,
                control_status: None,
                control_forbidden: None,
                control_stagger: None,
                control_cleared: false,
                refusal_sent: false,
                refusal: None,
                expect_periodic_damage,
                expect_periodic_heal,
                expect_halo_buff,
                expect_control_state,
                expect_control_cleared,
                expect_control_refusal,
                monster_buff: None,
                monster_speed: None,
                monster_stun: false,
                targets: 0,
                expect_targets: expect_skill_targets,
            }),
        attack: attack.map(|attack| AttackRun {
            attack,
            target: None,
            killed: None,
            respawned: None,
            hp: HashMap::new(),
            casts: 0,
            accepted: 0,
            last_error: None,
            next_cast: tokio::time::Instant::now(),
        }),
        boss_opener_skill,
        boss_opener_message,
        boss_opener_seen: 0,
        allocation,
        strengthen,
        refine,
        plan,
        card,
        card_plan,
        craft,
        enchant,
        sort: sort_bag.map(|pack| SortRun {
            pack,
            sent: false,
            response: None,
            synced: false,
        }),
        use_item: use_item.map(|entry| UseRun {
            entry,
            count: use_item_count,
            destination: use_item_map,
            choice: use_item_choice,
            switched: false,
            loaded: false,
            guid: 0,
            stack_before: 0,
            sent: false,
            response: None,
            reward: None,
            reward_notices: 0,
            bag_after_reply: false,
            reward_after_bag: false,
            base_after_reward: false,
            expect_reward: expect_item_reward,
            synced: false,
            buff_config: None,
            expect_buff: expect_item_buff,
        }),
        combine: combine_item,
        decompose: decompose_item,
        lock: lock_item,
        auto_decompose: auto_decompose_setting,
        appraise: appraise_item,
        equip: equip_item.map(|entry| EquipRun {
            entry,
            guid: 0,
            sent: false,
            response: None,
            synced: false,
            max_hp_after: None,
            hp_gain: equip_hp_gain,
        }),
        ..Default::default()
    };
    let mut reported = false;
    for (msg_id, payload) in pending {
        observe_push(
            *msg_id,
            payload,
            target,
            expect_peer_buff,
            &mut watch,
            forbid_scene_churn,
        )?;
    }
    if let Some(target) = target {
        if watch.seen {
            println!("{} visible: {}", target.label, target.description());
            reported = true;
        }
    }
    loop {
        stat_step(wire, &mut watch).await?;
        skill_cast_step(wire, &mut watch).await?;
        bag_step(wire, &mut watch).await?;
        use_item_step(wire, &mut watch).await?;
        scene_load_step(wire, &mut watch).await?;
        combine_step(wire, &mut watch).await?;
        lock_step(wire, &mut watch).await?;
        auto_decompose_step(wire, &mut watch).await?;
        decompose_step(wire, &mut watch).await?;
        appraise_step(wire, &mut watch).await?;
        equip_step(wire, &mut watch).await?;
        equip_plan_step(wire, &mut watch).await?;
        card_step(wire, &mut watch).await?;
        card_plan_step(wire, &mut watch).await?;
        craft_step(wire, &mut watch).await?;
        enchant_step(wire, &mut watch).await?;
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        let target_seen = target.is_some() && watch.seen;
        if target_seen && watch.attack.is_none() && expect_peer_buff.is_none() {
            break;
        }
        if watch
            .attack
            .as_ref()
            .is_some_and(|run| run.respawned.is_some())
            && watch
                .sort
                .as_ref()
                .is_none_or(|run| run.response.is_some() && run.synced)
            && watch.use_item.as_ref().is_none_or(UseRun::complete)
            && watch.combine.as_ref().is_none_or(CombineRun::complete)
            && watch.decompose.as_ref().is_none_or(DecomposeRun::complete)
            && watch.lock.as_ref().is_none_or(LockRun::complete)
            && watch
                .auto_decompose
                .as_ref()
                .is_none_or(AutoDecomposeRun::complete)
            && watch.appraise.as_ref().is_none_or(AppraiseRun::complete)
            && (!expect_auto_decompose || watch.auto_notice.is_some())
            && (!expect_teleport || watch.teleported)
            && watch.equip.as_ref().is_none_or(EquipRun::complete)
            && watch.plan.as_ref().is_none_or(PlanRun::complete)
            && watch.card.as_ref().is_none_or(CardRun::complete)
            && watch.card_plan.as_ref().is_none_or(CardPlanRun::complete)
            && watch.craft.as_ref().is_none_or(CraftRun::complete)
            && watch.enchant.as_ref().is_none_or(EnchantRun::complete)
            && !watch.power_pending
        {
            break;
        }
        if watch
            .strengthen
            .as_ref()
            .is_none_or(|run| run.response.is_some() && run.synced && run.stats_pushed)
            && watch
                .refine
                .as_ref()
                .is_none_or(|run| run.response.is_some() && run.synced && run.stats_pushed)
            && (watch.strengthen.is_some() || watch.refine.is_some())
            && !watch.upgrade_pending
            && !watch.power_pending
        {
            break;
        }
        if watch.use_item.as_ref().is_none_or(UseRun::complete)
            && watch.combine.as_ref().is_none()
            && watch.decompose.as_ref().is_none()
            && watch.lock.as_ref().is_none()
            && watch.auto_decompose.is_none()
            && watch.appraise.as_ref().is_none()
            && watch.equip.as_ref().is_some_and(EquipRun::complete)
            && watch.plan.as_ref().is_none_or(PlanRun::complete)
            && watch.card.as_ref().is_none_or(CardRun::complete)
            && watch.card_plan.as_ref().is_none_or(CardPlanRun::complete)
            && watch.craft.as_ref().is_none_or(CraftRun::complete)
            && watch.enchant.as_ref().is_none_or(EnchantRun::complete)
            && watch.attack.is_none()
            && watch.allocation.is_none()
            && watch.skill_cast.is_none()
            && (!expect_teleport || watch.teleported)
        {
            break;
        }
        if watch.combine.as_ref().is_some_and(CombineRun::complete)
            && watch.decompose.is_none()
            && watch.appraise.is_none()
            && watch.attack.is_none()
            && watch.allocation.is_none()
            && watch.skill_cast.is_none()
        {
            break;
        }
        if watch.decompose.as_ref().is_some_and(DecomposeRun::complete)
            && watch.lock.as_ref().is_none_or(LockRun::complete)
            && watch
                .auto_decompose
                .as_ref()
                .is_none_or(AutoDecomposeRun::complete)
            && watch.appraise.is_none()
            && watch.attack.is_none()
            && watch.allocation.is_none()
            && watch.skill_cast.is_none()
        {
            break;
        }
        if watch
            .auto_decompose
            .as_ref()
            .is_some_and(AutoDecomposeRun::complete)
            && watch.lock.is_none()
            && watch.decompose.is_none()
            && watch.attack.is_none()
            && watch.allocation.is_none()
            && watch.skill_cast.is_none()
        {
            break;
        }
        if watch.lock.as_ref().is_some_and(LockRun::complete)
            && watch.decompose.is_none()
            && watch.attack.is_none()
            && watch.allocation.is_none()
            && watch.skill_cast.is_none()
        {
            break;
        }
        if watch.plan.as_ref().is_some_and(PlanRun::complete)
            && watch
                .attack
                .as_ref()
                .is_none_or(|run| run.respawned.is_some())
            && !watch.power_pending
        {
            break;
        }
        if watch.craft.as_ref().is_some_and(CraftRun::complete)
            && watch
                .attack
                .as_ref()
                .is_none_or(|run| run.respawned.is_some())
            && watch.enchant.as_ref().is_none_or(EnchantRun::complete)
            && !watch.power_pending
        {
            break;
        }
        if watch.enchant.as_ref().is_some_and(EnchantRun::complete)
            && watch
                .attack
                .as_ref()
                .is_none_or(|run| run.respawned.is_some())
            && !watch.power_pending
            && watch
                .sort
                .as_ref()
                .is_none_or(|run| run.response.is_some() && run.synced)
            && watch.use_item.as_ref().is_none_or(UseRun::complete)
            && watch.combine.as_ref().is_none_or(CombineRun::complete)
            && watch.decompose.as_ref().is_none_or(DecomposeRun::complete)
            && watch.lock.as_ref().is_none_or(LockRun::complete)
            && watch
                .auto_decompose
                .as_ref()
                .is_none_or(AutoDecomposeRun::complete)
            && watch.appraise.as_ref().is_none_or(AppraiseRun::complete)
            && watch.equip.as_ref().is_none_or(EquipRun::complete)
            && watch
                .allocation
                .as_ref()
                .is_none_or(AllocationRun::complete)
            && watch.skill_cast.as_ref().is_none_or(SkillCastRun::complete)
        {
            break;
        }
        if watch.appraise.as_ref().is_some_and(AppraiseRun::complete)
            && watch.enchant.as_ref().is_none_or(EnchantRun::complete)
            && watch.attack.is_none()
            && watch.allocation.is_none()
            && watch.skill_cast.is_none()
            && watch.equip.as_ref().is_none_or(EquipRun::complete)
            && watch.plan.as_ref().is_none_or(PlanRun::complete)
            && watch.card.as_ref().is_none_or(CardRun::complete)
            && watch.card_plan.as_ref().is_none_or(CardPlanRun::complete)
            && watch.craft.as_ref().is_none_or(CraftRun::complete)
            && !watch.power_pending
        {
            break;
        }
        if watch
            .allocation
            .as_ref()
            .is_some_and(AllocationRun::complete)
            && !watch.power_pending
        {
            break;
        }
        if watch
            .skill_cast
            .as_ref()
            .is_some_and(|run| run.heal && run.response.is_some() && run.healed.is_some())
        {
            break;
        }
        if watch.skill_cast.as_ref().is_some_and(|run| {
            run.buff
                && run.complete()
                && expect_peer_buff.is_none_or(|_| watch.peer_buff.is_some())
                && (!watch.expect_shield_hit || watch.hit_shield.is_some())
                && (!expect_hit || watch.hits > 0)
                && !(run.hostile && watch.attack.is_some())
        }) {
            break;
        }
        if !forbid_scene_churn
            && expect_peer_buff.is_some()
            && watch.peer_buff.is_some()
            && watch.skill_cast.is_none()
        {
            break;
        }
        let message = match tokio::time::timeout(
            Duration::from_millis(250),
            wire.next_entity_message(),
        )
        .await
        {
            Ok(Ok(message)) => message,
            Ok(Err(error)) => return Err(error),
            Err(_) => {
                attack_cast(wire, &mut watch).await?;
                continue;
            }
        };
        if message.method_name.is_some() || message.parameters.len() < 4 {
            continue;
        }
        let msg_id = u32::from_le_bytes(message.parameters[..4].try_into().unwrap());
        observe_push(
            msg_id,
            &message.parameters[4..],
            target,
            expect_peer_buff,
            &mut watch,
            forbid_scene_churn,
        )?;
        if let Some(target) = target {
            if watch.seen && !reported {
                println!("{} visible: {}", target.label, target.description());
                reported = true;
            }
        }
        attack_cast(wire, &mut watch).await?;
    }
    let functions = watch
        .function_open
        .as_ref()
        .ok_or_else(|| anyhow!("no 5056 open-function sync"))?;
    if !functions.sync_all_mark || functions.version == 0 {
        bail!("5056 is not a versioned full function sync");
    }
    if functions.function_open_infos.values().any(|field| {
        !matches!(
            field.value,
            Some(
                function_open_info_increment::function_open_infos_field_increment::Value::All(true)
            )
        )
    }) {
        bail!("5056 contains a non-open function value");
    }
    println!(
        "functions open: count={}",
        functions.function_open_infos.len()
    );
    let power = watch
        .power_change
        .as_ref()
        .ok_or_else(|| anyhow!("no 31502 power publication"))?;
    let current = power
        .cur_power
        .as_ref()
        .ok_or_else(|| anyhow!("31502 has no current power"))?;
    let history = power
        .max_history_power
        .as_ref()
        .ok_or_else(|| anyhow!("31502 has no historical power"))?;
    if current.normal_power < 0
        || current.season_power < 0
        || history.normal_power.saturating_add(history.season_power)
            < current.normal_power.saturating_add(current.season_power)
    {
        bail!("31502 has invalid current/history power: {power:?}");
    }
    if power.change_power.is_none() || power.power_package.is_none() {
        bail!("31502 is missing its delta or package");
    }
    let package = watch
        .power_package
        .as_ref()
        .and_then(|package| package.power_package.as_ref())
        .ok_or_else(|| anyhow!("31503 has no power package"))?;
    if power.power_package.as_ref() != Some(package) {
        bail!("31502 and 31503 power packages differ");
    }
    println!(
        "player power: normal={} season={} history={}",
        current.normal_power,
        current.season_power,
        history.normal_power + history.season_power
    );
    if let Some(target) = target {
        if !watch.seen {
            bail!(
                "{} {} never became visible",
                target.label,
                target.description()
            );
        }
    }
    if expect_movement {
        if watch.movements == 0 {
            bail!("no monster movement within the stay");
        }
        println!("monster movement seen: {}", watch.movements);
    }
    if let Some(template) = expect_chase {
        if watch.chases == 0 {
            bail!("no monster chase from template {template} within the stay");
        }
        println!(
            "monster chase seen: template={template} walks={}",
            watch.chases
        );
    }
    if expect_hit {
        if watch.hits == 0 {
            bail!("no monster hit (31101) on role {own_role} within the stay");
        }
        if let (Some(before), Some(after)) = (watch.hp_before, watch.hp_after) {
            if after >= before {
                bail!("HP did not drop after a hit ({before} -> {after})");
            }
        }
        println!(
            "hit taken: damage={} hp={}",
            watch.hit_damage,
            watch
                .hp_after
                .map(|hp| hp.to_string())
                .unwrap_or_else(|| "?".into())
        );
    }
    if let Some(skill) = watch.boss_opener_skill {
        if watch.boss_opener_seen != 1 {
            bail!(
                "expected exactly one Boss phase opener for skill {skill}, observed {}",
                watch.boss_opener_seen
            );
        }
        println!(
            "boss opener observed: skill={skill} count={}",
            watch.boss_opener_seen
        );
    }
    if watch.boss_opener_skill.is_none() {
        if let Some(run) = &watch.attack {
            let Some(killed) = run.killed else {
                bail!(
                "monster {} was not killed within the stay (casts={}, accepted={}, last error={:?}, hp={:?})",
                run.attack.template,
                run.casts,
                run.accepted,
                run.last_error,
                run.hp
            );
            };
            println!(
                "monster killed: template={} uid={killed}",
                run.attack.template
            );
            let map_switched = watch.use_item.as_ref().is_some_and(|run| run.switched);
            if !map_switched {
                let Some(respawned) = run.respawned else {
                    bail!(
                        "monster {} did not respawn within the stay",
                        run.attack.template
                    );
                };
                println!(
                    "monster respawned: template={} uid={respawned}",
                    run.attack.template
                );
            }
            let reward = watch
                .reward
                .as_ref()
                .ok_or_else(|| anyhow!("no 31322 EXP notice after the kill"))?;
            let exp: i32 = reward
                .rewards
                .iter()
                .filter(|item| item.item_entry == 100)
                .map(|item| item.stack)
                .sum();
            let job: i32 = reward
                .rewards
                .iter()
                .filter(|item| item.item_entry == 101)
                .map(|item| item.stack)
                .sum();
            if exp <= 0 {
                bail!("the kill's 31322 notice carries no Base EXP");
            }
            let base = watch
                .base
                .as_ref()
                .ok_or_else(|| anyhow!("no 5066 sync after the kill"))?;
            println!(
                "kill reward: exp={exp} job={job} level={} exp_now={}",
                base.level
                    .map(|level| level.to_string())
                    .unwrap_or_default(),
                base.exp.map(|exp| exp.to_string()).unwrap_or_default()
            );
        }
    }
    if let Some(entry) = expect_item {
        let bag = watch
            .bag
            .as_ref()
            .ok_or_else(|| anyhow!("no 5009 bag sync"))?;
        let stack: i32 = bag
            .pack_info
            .values()
            .filter_map(|field| match &field.value {
                Some(db_items_info_increment::pack_info_field_increment::Value::All(pack)) => {
                    Some(pack)
                }
                _ => None,
            })
            .flat_map(|pack| pack.items.values())
            .filter(|item| i64::from(item.item_entry) == entry)
            .map(|item| item.stack)
            .sum();
        if stack <= 0 {
            bail!("the bag holds no item {entry}");
        }
        println!("bag item: entry={entry} stack={stack}");
    }
    if let Some(run) = &watch.sort {
        let response = run
            .response
            .as_ref()
            .ok_or_else(|| anyhow!("no 31301 reply to the bag sort"))?;
        if response.result != 0 {
            bail!("the bag sort was refused with result {}", response.result);
        }
        if !run.synced {
            bail!("no 5009 sync after the bag sort");
        }
        let bag = watch
            .bag
            .as_ref()
            .ok_or_else(|| anyhow!("no 5009 bag sync"))?;
        let mut sorts: Vec<i64> = bag
            .pack_info
            .get(&run.pack)
            .and_then(|field| match &field.value {
                Some(db_items_info_increment::pack_info_field_increment::Value::All(info)) => {
                    Some(info)
                }
                _ => None,
            })
            .map(|pack| pack.sorted_index.values().copied().collect())
            .unwrap_or_default();
        sorts.sort_unstable();
        if sorts.iter().copied().ne(1..=sorts.len() as i64) {
            bail!(
                "pack {} is not numbered 1..n after the sort: {sorts:?}",
                run.pack
            );
        }
        println!("bag sorted: pack={} count={}", run.pack, sorts.len());
    }
    wait_for_completed_item_use(watch.use_item.as_ref(), wait_after_item_use).await;
    if let Some(run) = &watch.use_item {
        let response = run
            .response
            .as_ref()
            .ok_or_else(|| anyhow!("no 31323 reply to the item use"))?;
        if response.result != 0 {
            bail!(
                "item {} was refused with result {}",
                run.entry,
                response.result
            );
        }
        if i64::from(response.item_id) != run.entry || response.item_count != run.count {
            bail!(
                "the item use replied item={} count={}",
                response.item_id,
                response.item_count
            );
        }
        if !run.synced {
            bail!("no 5009 sync after the item use");
        }
        let bag = watch
            .bag
            .as_ref()
            .ok_or_else(|| anyhow!("no 5009 bag sync"))?;
        let stack = bag
            .pack_info
            .values()
            .filter_map(|field| match &field.value {
                Some(db_items_info_increment::pack_info_field_increment::Value::All(info)) => {
                    Some(&info.items)
                }
                _ => None,
            })
            .flat_map(|items| items.iter())
            .find_map(|(guid, item)| (*guid == run.guid).then_some(item.stack));
        // Consuming the last unit removes its bag row; a partial stack keeps its guid.
        let expected_stack = (run.stack_before > run.count).then_some(run.stack_before - run.count);
        if stack != expected_stack {
            bail!(
                "item {guid} stack is {stack:?}, expected {expected_stack:?}",
                guid = run.guid
            );
        }
        println!("item used: entry={} result=0", run.entry);
        if let Some(base) = &watch.base {
            println!(
                "item progress: level={} exp={} job_level={} job_exp={}",
                base.level.unwrap_or_default(),
                base.exp.unwrap_or_default(),
                base.job_level.unwrap_or_default(),
                base.job_exp.unwrap_or_default()
            );
        }
        if run.reward_notices > 1 {
            bail!(
                "item {} published {} reward notices",
                run.entry,
                run.reward_notices
            );
        }
        if run.reward_notices == 1 && !run.reward_after_bag {
            bail!("item {} published 31322 before its 5009", run.entry);
        }
        if let Some(reward) = &run.reward {
            let goods = reward
                .rewards
                .iter()
                .map(|item| format!("{}x{}", item.item_entry, item.stack))
                .collect::<Vec<_>>()
                .join(",");
            println!(
                "item reward: entry={} manifest={} goods={goods}",
                run.entry,
                reward.reward_type.first().copied().unwrap_or_default()
            );
        }
        if run.destination.is_some() {
            if !run.switched || !run.loaded {
                bail!("item {} did not switch and load its destination", run.entry);
            }
            println!(
                "item map switched: entry={} scene={}",
                run.entry,
                run.destination.unwrap_or_default()
            );
        }
        if expect_teleport {
            if !watch.teleported {
                bail!("item {} did not teleport the role", run.entry);
            }
            println!("item teleported: entry={}", run.entry);
        }
        if run.expect_buff.is_some() {
            if run.buff_config != run.expect_buff {
                bail!(
                    "item buff is {:?}, expected {:?}",
                    run.buff_config,
                    run.expect_buff
                );
            }
            println!(
                "item buff applied: entry={} config={}",
                run.entry,
                run.buff_config.expect("checked above")
            );
        }
    }
    if let Some(entry) = expect_currency {
        let bag = watch
            .bag
            .as_ref()
            .ok_or_else(|| anyhow!("no 5009 bag sync"))?;
        let amount = match &bag
            .currency
            .get(&entry)
            .and_then(|field| field.value.as_ref())
        {
            Some(db_items_info_increment::currency_field_increment::Value::All(amount)) => *amount,
            _ => 0,
        };
        if amount <= 0 {
            bail!("the currency map holds no {entry}");
        }
        println!("bag currency: entry={entry} amount={amount}");
    }
    if let Some(run) = &watch.combine {
        let response = run
            .response
            .as_ref()
            .ok_or_else(|| anyhow!("no 31326 reply to the item combine"))?;
        if response.result != 0 {
            bail!(
                "combining {} was refused with result {}",
                run.entry,
                response.result
            );
        }
        if !run.synced {
            bail!("no 5009 sync after the item combine");
        }
        let bag = watch
            .bag
            .as_ref()
            .ok_or_else(|| anyhow!("no 5009 bag sync"))?;
        let stack: i32 = bag
            .pack_info
            .values()
            .filter_map(|field| match &field.value {
                Some(db_items_info_increment::pack_info_field_increment::Value::All(info)) => {
                    Some(&info.items)
                }
                _ => None,
            })
            .flat_map(|items| items.values())
            .filter(|item| item.item_entry == run.entry)
            .map(|item| item.stack)
            .sum();
        let expected = run.stack_before.saturating_add(run.count);
        if stack != expected {
            bail!(
                "combined item {} stack is {stack}, expected {expected}",
                run.entry
            );
        }
        println!(
            "item combined: entry={} count={} stack={stack}",
            run.entry, run.count
        );
    }
    if let Some(run) = &watch.decompose {
        let response = run
            .response
            .as_ref()
            .ok_or_else(|| anyhow!("no 31327 reply to the item decompose"))?;
        let expected_result = if run.expect_locked { 3357 } else { 0 };
        if response.result != expected_result {
            bail!(
                "decomposing {} returned {}, expected {expected_result}",
                run.entry,
                response.result
            );
        }
        if run.expect_locked {
            let bag = watch
                .bag
                .as_ref()
                .ok_or_else(|| anyhow!("no 5009 bag sync"))?;
            if bag_item_stack(bag, run.entry) != run.stack_before {
                bail!("locked decompose changed the item stack");
            }
            println!(
                "item decompose locked: entry={} guid={} count={} result={response_result}",
                run.entry,
                run.guid,
                run.stack_before,
                response_result = response.result
            );
        } else {
            if !run.synced {
                bail!("no 5009 sync after the item decompose");
            }
            let bag = watch
                .bag
                .as_ref()
                .ok_or_else(|| anyhow!("no 5009 bag sync"))?;
            let remaining = bag_item_stack(bag, run.entry);
            if remaining != 0 {
                bail!("decomposed entry {} still has {remaining} units", run.entry);
            }
            for &(entry, expected) in &run.expected_returns {
                let actual = i64::from(bag_item_stack(bag, entry)) + bag_currency(bag, entry);
                if actual != expected {
                    bail!("decompose return {entry} is {actual}, expected {expected}");
                }
            }
            println!(
                "item decomposed: entry={} guid={} count={} result=0",
                run.entry, run.guid, run.stack_before
            );
        }
    }
    if expect_auto_decompose {
        let notice = watch
            .auto_notice
            .as_ref()
            .ok_or_else(|| anyhow!("no 31330 automatic decompose notice"))?;
        if notice.decompose_item_info.is_empty() || notice.decompose_gain_item_info.is_empty() {
            bail!("31330 has no automatic decompose result");
        }
        for (&entry, &count) in &notice.decompose_item_info {
            let gains = notice
                .decompose_gain_item_info
                .get(&entry)
                .ok_or_else(|| anyhow!("31330 has no gains for source {entry}"))?;
            if gains.item_info.is_empty() {
                bail!("31330 source {entry} has no return items");
            }
            println!("item auto decomposed: entry={entry} count={count} result=0");
        }
    }
    if let Some(run) = &watch.auto_decompose {
        let response = run
            .response
            .as_ref()
            .ok_or_else(|| anyhow!("no 31328 reply to the auto-decompose setting"))?;
        if response.result != 0 || !run.synced {
            bail!("auto-decompose setting was refused or not synced: {response:?}");
        }
        let bag = watch
            .bag
            .as_ref()
            .ok_or_else(|| anyhow!("no 5009 bag sync"))?;
        let synced =
            bag.auto_decompose_setting
                .as_ref()
                .and_then(|field| match field.value.as_ref() {
                    Some(
                        db_items_info_increment::auto_decompose_setting_field_increment::Value::All(
                            setting,
                        ),
                    ) => Some(setting),
                    _ => None,
                });
        let saved = synced
            .and_then(|setting| setting.tab_option_setting.get(&run.setting.tab_id))
            .ok_or_else(|| anyhow!("5009 does not carry the auto-decompose tab"))?;
        if saved != &run.setting {
            bail!("5009 auto-decompose setting differs from the request");
        }
        println!(
            "auto-decompose setting: tab={} result=0",
            run.setting.tab_id
        );
    }
    if let Some(run) = &watch.lock {
        let response = run
            .response
            .as_ref()
            .ok_or_else(|| anyhow!("no 31329 reply to the item lock"))?;
        if response.result != 0 || response.item_guid != run.guid {
            bail!("item lock for guid {} was refused: {response:?}", run.guid);
        }
        if run.keep_locked {
            if !response.is_locked || run.synced_locked != Some(true) || run.phase != 1 {
                bail!("31329/5009 did not lock guid {}", run.guid);
            }
        } else if run.phase != 2 || response.is_locked || run.synced_locked != Some(false) {
            bail!("31329/5009 did not unlock guid {}", run.guid);
        }
        println!(
            "item decompose protection: entry={} guid={} locked={}",
            run.entry, run.guid, response.is_locked
        );
    }
    if let Some(run) = &watch.appraise {
        let response = run
            .response
            .as_ref()
            .ok_or_else(|| anyhow!("no 31401 reply to the equipment appraisal"))?;
        if response.result != 0 {
            bail!(
                "appraising {} was refused with result {}",
                run.entry,
                response.result
            );
        }
        if !run.synced {
            bail!("no 5009 sync after the equipment appraisal");
        }
        let replied = response
            .appraise_result
            .iter()
            .find(|item| item.item_guid == run.guid)
            .ok_or_else(|| anyhow!("31401 does not return appraised guid {}", run.guid))?;
        let flag = replied
            .item_infos
            .get(&3)
            .and_then(|value| match value.val.as_ref() {
                Some(ro3_proto::romsg::item_attr_value::Val::LongVal(value)) => Some(*value),
                _ => None,
            });
        if flag != Some(1) {
            bail!("appraised item {} has flag {flag:?}", run.guid);
        }
        let synced = run.synced_item.as_ref().and_then(|item| {
            match item.item_infos.get(&3).and_then(|value| value.val.as_ref()) {
                Some(ro3_proto::romsg::item_attr_value::Val::LongVal(value)) => Some(*value),
                _ => None,
            }
        });
        if synced != Some(1) {
            bail!("5009 appraised guid {} has flag {synced:?}", run.guid);
        }
        let replied_score = replied
            .item_infos
            .get(&2)
            .and_then(|value| match value.val.as_ref() {
                Some(ro3_proto::romsg::item_attr_value::Val::LongVal(value)) => Some(*value),
                _ => None,
            })
            .ok_or_else(|| anyhow!("appraised item {} has no score", run.guid))?;
        if replied_score <= 0 {
            bail!(
                "appraised item {} has nonpositive score {replied_score}",
                run.guid
            );
        }
        let synced_item = run
            .synced_item
            .as_ref()
            .ok_or_else(|| anyhow!("no synced appraised item"))?;
        if synced_item.item_infos.get(&2) != replied.item_infos.get(&2) {
            bail!("5009 appraised guid {} has a different score", run.guid);
        }
        println!(
            "equipment appraised: entry={} guid={} result=0 score={}",
            run.entry, run.guid, replied_score
        );
    }
    if let Some(run) = &watch.equip {
        let response = run
            .response
            .as_ref()
            .ok_or_else(|| anyhow!("no 31400 reply to the equip"))?;
        if response.result != 0 {
            bail!(
                "equipping {} was refused with result {}",
                run.entry,
                response.result
            );
        }
        if response.pos <= 0 {
            bail!("the equip reply has grid {}", response.pos);
        }
        if !run.synced {
            bail!("no 5007 sync after the equip");
        }
        let info = watch
            .equip_info
            .as_ref()
            .ok_or_else(|| anyhow!("no 5007 equipment sync"))?;
        if !info.items.contains_key(&run.guid) {
            bail!("5007 does not list the worn item {}", run.guid);
        }
        let worn = info
            .items
            .get(&run.guid)
            .and_then(|field| match &field.value {
                Some(
                    ro3_proto::romsg::db_equip_info_increment::items_field_increment::Value::All(
                        item,
                    ),
                ) => Some(item),
                _ => None,
            })
            .ok_or_else(|| anyhow!("5007 has no full value for worn item {}", run.guid))?;
        let score = worn
            .item_infos
            .get(&2)
            .and_then(|value| match value.val.as_ref() {
                Some(ro3_proto::romsg::item_attr_value::Val::LongVal(value)) => Some(*value),
                _ => None,
            })
            .ok_or_else(|| anyhow!("5007 worn item {} has no score", run.guid))?;
        if score <= 0 {
            bail!("5007 worn item {} has nonpositive score {score}", run.guid);
        }
        if response
            .item
            .as_ref()
            .and_then(|item| item.item_infos.get(&2))
            != worn.item_infos.get(&2)
        {
            bail!("31400/5007 scores differ for item {}", run.guid);
        }
        let grid = info
            .equip_plans
            .get(&0)
            .and_then(|plan| match &plan.value {
                Some(
                    ro3_proto::romsg::db_equip_info_increment::equip_plans_field_increment::Value::All(
                        plan,
                    ),
                ) => Some(plan),
                _ => None,
            })
            .and_then(|plan| plan.items_equip_grid.get(&response.pos).copied());
        if grid != Some(run.guid) {
            bail!(
                "plan grid {} holds {grid:?}, expected {}",
                response.pos,
                run.guid
            );
        }
        if let Some(gain) = run.hp_gain {
            let before = watch
                .self_max_hp
                .ok_or_else(|| anyhow!("the self entity carries no max HP"))?;
            let after = run
                .max_hp_after
                .ok_or_else(|| anyhow!("no 31008 max HP after the equip"))?;
            if after != before + gain {
                bail!(
                    "max HP after the equip is {after}, expected {}",
                    before + gain
                );
            }
        }
        println!(
            "equipped: entry={} pos={} score={}",
            run.entry, response.pos, score
        );
    }
    if let Some(run) = &watch.plan {
        if run.rename.as_ref().is_none_or(|reply| reply.result != 0) {
            bail!("the equipment plan rename did not succeed");
        }
        let reply = run
            .switch
            .as_ref()
            .ok_or_else(|| anyhow!("no final 31413 equipment plan reply"))?;
        if reply.result != 0 || reply.current_plan != 0 {
            bail!("the equipment plan cycle did not return to plan 0");
        }
        let equip = watch
            .equip_info
            .as_ref()
            .ok_or_else(|| anyhow!("no final 5007 equipment plan sync"))?;
        if equip.current_equip_plan != Some(0) {
            bail!("the final 5007 selected the wrong equipment plan");
        }
        let plan = equip
            .equip_plans
            .get(&0)
            .and_then(|field| match &field.value {
                Some(
                    ro3_proto::romsg::db_equip_info_increment::equip_plans_field_increment::Value::All(
                        plan,
                    ),
                ) => Some(plan),
                _ => None,
            })
            .ok_or_else(|| anyhow!("the final 5007 carries no plan 0"))?;
        if plan.plan_name != "First" {
            bail!("the final 5007 lost the renamed equipment plan");
        }
        let equipped = watch
            .equip
            .as_ref()
            .ok_or_else(|| anyhow!("the plan cycle has no initial equip"))?;
        let grid = equipped
            .response
            .as_ref()
            .ok_or_else(|| anyhow!("the plan cycle has no equip reply"))?
            .pos;
        if plan.items_equip_grid.get(&grid) != Some(&equipped.guid) {
            bail!("plan 0 does not reference the initially equipped instance");
        }
        let bag = watch
            .bag
            .as_ref()
            .ok_or_else(|| anyhow!("no final 5009 equipment plan sync"))?;
        if bag.pack_info.values().any(|field| match &field.value {
            Some(db_items_info_increment::pack_info_field_increment::Value::All(info)) => {
                info.items.contains_key(&equipped.guid)
            }
            _ => false,
        }) {
            bail!("the restored worn instance is still in the bag sync");
        }
        println!(
            "equipment plan cycled: entry={} guid={} name={}",
            equipped.entry, equipped.guid, plan.plan_name
        );
    }
    if let Some(run) = &watch.card {
        if !CardRun::complete(run) {
            bail!(
                "card socket cycle did not complete: phase={} bag_before={} insert_bag={} socketed={} swapped={} restored={} second_restored={} atk_before={:?} atk_after={:?} power_after={:?} stats_before={:?} power_before={:?}",
                run.phase,
                run.bag_before_reply,
                run.insert_bag_before_reply,
                run.socketed,
                run.swapped,
                run.restored,
                run.second_restored,
                run.atk_before,
                run.atk_after,
                run.power_after,
                run.stats_before_reply,
                run.power_before_reply
            );
        }
        let phases = if run.transfer_entry == 0 { 2 } else { 5 };
        println!(
            "card socket cycled: entry={} guid={} grid={} power={} atk={}->{}->{}",
            run.entry,
            run.guid,
            run.grid,
            run.power_after[0].unwrap_or(0),
            run.atk_before.unwrap_or(0),
            run.atk_after[0].unwrap_or(0),
            run.atk_after[phases - 1].unwrap_or(0)
        );
        if let Some(run) = &watch.card_plan {
            if !CardPlanRun::complete(run) {
                bail!("card plan cycle did not complete");
            }
            println!(
                "card plan cycled: name=Cards current={} empty={} restored={} atk={}->{}",
                run.restore_switch
                    .as_ref()
                    .map(|reply| reply.current_plan)
                    .unwrap_or(0),
                run.empty_seen,
                run.restored_seen,
                run.atk_empty.unwrap_or(0),
                run.atk_restored.unwrap_or(0)
            );
        }
        if run.transfer_entry != 0 {
            let atk = (0..5)
                .map(|phase| run.atk_after[phase].unwrap_or(0).to_string())
                .collect::<Vec<_>>()
                .join("->");
            let power = (0..5)
                .map(|phase| run.power_after[phase].unwrap_or(0).to_string())
                .collect::<Vec<_>>()
                .join("->");
            println!(
                "card socket transferred: entry={} guid={} second={} guid={} atk={} power={}",
                run.entry, run.guid, run.transfer_entry, run.second_guid, atk, power
            );
        }
    }
    if let Some(run) = &watch.craft {
        let response = run
            .response
            .as_ref()
            .ok_or_else(|| anyhow!("no 31409 craft reply"))?;
        if response.result == 0 {
            let item = response
                .item
                .as_ref()
                .ok_or_else(|| anyhow!("a successful craft returned no item"))?;
            if matches!(
                item.item_infos.get(&3).and_then(|value| value.val.as_ref()),
                Some(ro3_proto::romsg::item_attr_value::Val::LongVal(1))
            ) {
                bail!("crafted gear was already appraised");
            }
            let bag = watch
                .bag
                .as_ref()
                .ok_or_else(|| anyhow!("no 5009 craft exchange sync"))?;
            let bag_item = bag
                .pack_info
                .values()
                .find_map(|field| match &field.value {
                    Some(db_items_info_increment::pack_info_field_increment::Value::All(info)) => {
                        info.items.get(&item.item_guid)
                    }
                    _ => None,
                })
                .ok_or_else(|| anyhow!("the crafted item is absent from the 5009 exchange sync"))?;
            if bag_item.item_entry != item.item_entry || bag_item.stack != 1 {
                bail!("the crafted bag item does not match its reply");
            }
            let equip = watch
                .equip_info
                .as_ref()
                .ok_or_else(|| anyhow!("no 5007 craft counter sync"))?;
            let counter = equip
                .craft_info
                .values()
                .filter_map(|field| match &field.value {
                    Some(
                        ro3_proto::romsg::db_equip_info_increment::craft_info_field_increment::Value::All(
                            counter,
                        ),
                    ) => Some(counter),
                    _ => None,
                })
                .find(|counter| counter.rank == run.rank && counter.equip_type == run.subtype)
                .ok_or_else(|| anyhow!("the 5007 carries no matching craft counter"))?;
            if (counter.rank, counter.equip_type, counter.craft_count) != (run.rank, run.subtype, 1)
            {
                bail!("the crafted counter does not describe the first craft");
            }
            let count = equip
                .craft_rank_count
                .get(&i64::from(run.rank))
                .and_then(|field| match &field.value {
                    Some(
                        ro3_proto::romsg::db_equip_info_increment::craft_rank_count_field_increment::Value::All(
                            count,
                        ),
                    ) => Some(*count),
                    _ => None,
                })
                .ok_or_else(|| anyhow!("the 5007 carries no rank craft count"))?;
            if count != 1 {
                bail!("the rank craft count is {count}, expected 1");
            }
            println!(
                "equipment crafted: rank={} subtype={} entry={} guid={} count={count}",
                run.rank, run.subtype, item.item_entry, item.item_guid
            );
        } else {
            if response.item.is_some() {
                bail!("a refused craft returned an item");
            }
            println!(
                "equipment craft refused: rank={} subtype={} result={}",
                run.rank, run.subtype, response.result
            );
        }
    }
    if let Some(run) = &watch.enchant {
        let response = run
            .response
            .as_ref()
            .ok_or_else(|| anyhow!("no 31415 enchant reply"))?;
        let bag = watch
            .bag
            .as_ref()
            .ok_or_else(|| anyhow!("no 5009 bag sync"))?;
        if run.missing_scroll {
            if response.result != 150 {
                bail!(
                    "a missing scroll was refused with result {}, expected 150",
                    response.result
                );
            }
            if response.enchant_id != 0 || response.r#type != 0 {
                bail!(
                    "the refused enchant echoed enchantId={} type={}",
                    response.enchant_id,
                    response.r#type
                );
            }
            let stack = bag_item_stack(bag, run.scroll_entry as i32);
            if stack != run.scroll_stack_before {
                bail!(
                    "a refused enchant changed scroll {} from {} to {stack}",
                    run.scroll_entry,
                    run.scroll_stack_before
                );
            }
            let currency: std::collections::BTreeMap<i32, i64> = bag
                .currency
                .iter()
                .filter_map(|(entry, field)| match field.value.as_ref() {
                    Some(db_items_info_increment::currency_field_increment::Value::All(amount)) => {
                        Some((*entry, *amount))
                    }
                    _ => None,
                })
                .collect();
            if currency != run.currency_before {
                bail!(
                    "a refused enchant changed currency {:?} -> {currency:?}",
                    run.currency_before
                );
            }
            println!(
                "equipment enchant refused: entry={} guid={} result=150 scroll={} currency=0",
                run.equip_entry, run.equip_guid, run.scroll_stack_before
            );
        } else {
            if response.result != 0 {
                bail!(
                    "enchanting {} was refused with result {}",
                    run.equip_entry,
                    response.result
                );
            }
            if response.enchant_id <= 0 {
                bail!("the enchant reply has enchant id {}", response.enchant_id);
            }
            if response.r#type != 1 {
                bail!("the enchant reply has type {}", response.r#type);
            }
            if !run.bag_synced {
                bail!("no 5009 sync after the enchant");
            }
            let remaining = bag_item_stack(bag, run.scroll_entry as i32);
            let expected = (run.scroll_stack_before - 1).max(0);
            if remaining != expected {
                bail!(
                    "scroll {} has {remaining} after the enchant, expected {expected}",
                    run.scroll_entry
                );
            }
            let enchant_id = response.enchant_id;
            if run.worn {
                if !run.equip_synced {
                    bail!("no 5007 sync after the worn-gear enchant");
                }
                let info = watch
                    .equip_info
                    .as_ref()
                    .ok_or_else(|| anyhow!("no 5007 equipment sync"))?;
                let worn = info
                    .items
                    .get(&run.equip_guid)
                    .and_then(|field| match &field.value {
                        Some(
                            ro3_proto::romsg::db_equip_info_increment::items_field_increment::Value::All(
                                item,
                            ),
                        ) => Some(item),
                        _ => None,
                    })
                    .ok_or_else(|| {
                        anyhow!(
                            "5007 has no full value for enchanted item {}",
                            run.equip_guid
                        )
                    })?;
                if !worn.enchantment.contains_key(&enchant_id) {
                    bail!(
                        "5007 worn item {} lacks enchantment {enchant_id}",
                        run.equip_guid
                    );
                }
                let power = run
                    .power_change
                    .as_ref()
                    .ok_or_else(|| anyhow!("no 31502 power change after the worn-gear enchant"))?;
                let change = power
                    .change_power
                    .as_ref()
                    .ok_or_else(|| anyhow!("31502 has no power delta"))?;
                if change.normal_power == 0 && change.season_power == 0 {
                    bail!("the worn-gear enchant published no power change");
                }
                println!(
                    "equipment enchanted: entry={} guid={} enchant={} worn=true power={} season={} scroll={remaining}",
                    run.equip_entry,
                    run.equip_guid,
                    enchant_id,
                    change.normal_power,
                    change.season_power
                );
            } else {
                let item = bag
                    .pack_info
                    .values()
                    .filter_map(|field| match &field.value {
                        Some(db_items_info_increment::pack_info_field_increment::Value::All(
                            info,
                        )) => Some(&info.items),
                        _ => None,
                    })
                    .flat_map(|items| items.values())
                    .find(|item| item.item_guid == run.equip_guid)
                    .ok_or_else(|| {
                        anyhow!("5009 does not list enchanted item {}", run.equip_guid)
                    })?;
                if !item.enchantment.contains_key(&enchant_id) {
                    bail!(
                        "5009 item {} lacks enchantment {enchant_id}",
                        run.equip_guid
                    );
                }
                println!(
                    "equipment enchanted: entry={} guid={} enchant={} worn=false scroll={remaining}",
                    run.equip_entry, run.equip_guid, enchant_id
                );
            }
        }
    }
    if expect_shield_hit {
        let absorbed = watch
            .hit_shield
            .ok_or_else(|| anyhow!("no monster hit absorbed by a shield within the stay"))?;
        println!("shield absorbed: {absorbed}");
    }
    if let Some(expected) = expect_peer_buff {
        let seen = watch
            .peer_buff
            .ok_or_else(|| anyhow!("no peer 31104 buff update for config {expected}"))?;
        if seen != expected {
            bail!("peer buff is {seen}, expected {expected}");
        }
        println!("peer buff applied: config={seen}");
    }
    if let Some(run) = &watch.skill_cast {
        let response = run
            .response
            .as_ref()
            .ok_or_else(|| anyhow!("no 31102 reply to skill {}", run.skill))?;
        if response.result != 0 {
            bail!(
                "skill {} refused with result {}",
                run.skill,
                response.result
            );
        }
        if run.expect_cooldown {
            let cooldown = run
                .cooldown
                .as_ref()
                .ok_or_else(|| anyhow!("no 31113 cooldown for skill {}", run.skill))?;
            if cooldown.cd_end_timestamp_ms <= cooldown.cd_start_timestamp_ms {
                bail!("skill {} cooldown has no positive duration", run.skill);
            }
            println!(
                "skill cooldown: group={} mode={} duration={}",
                cooldown.skill_id,
                cooldown.skill_mode,
                cooldown.cd_end_timestamp_ms - cooldown.cd_start_timestamp_ms
            );
        }
        if run.heal {
            let healed = run
                .healed
                .ok_or_else(|| anyhow!("no 31101 Heal entry for skill {}", run.skill))?;
            println!("skill healed: skill={} amount={healed}", run.skill);
        } else if run.buff && run.hostile {
            let config = run
                .monster_buff
                .ok_or_else(|| anyhow!("no monster 31104 buff update for skill {}", run.skill))?;
            let speed = run
                .monster_speed
                .ok_or_else(|| anyhow!("no monster speed after skill {}", run.skill))?;
            println!(
                "monster debuff applied: skill={} config={config} speed={speed}",
                run.skill
            );
            if run.expect_stun {
                if !run.monster_stun {
                    bail!("monster never gained Stun (state ordinal 18)");
                }
                println!("monster King's Grace stun seen: state=18");
            }
        } else if run.buff {
            let config = run
                .buff_config
                .ok_or_else(|| anyhow!("no 31104 buff update for skill {}", run.skill))?;
            println!(
                "buff applied: skill={} config={config} guid={}",
                run.skill,
                run.buff_guid.unwrap_or(0)
            );
            if let Some(shield) = run.buff_shield {
                println!("buff shield: 2003={shield}");
            }
            if let Some(state) = run.expect_control_state {
                let bits = run.control_status.unwrap_or(0);
                if bits & (1u64 << (state - 1)) == 0 {
                    bail!("player state mask {bits:#x} lacks ordinal {state}");
                }
                println!(
                    "player control: state={state} mask={bits:#x} forbidden={:#x} stagger={:#x}",
                    run.control_forbidden.unwrap_or(0),
                    run.control_stagger.unwrap_or(0)
                );
                if run.expect_control_cleared {
                    if !run.control_cleared {
                        bail!("player control state {state} was not cleared within the stay");
                    }
                    println!("player control cleared: state={state}");
                }
                if run.expect_control_refusal {
                    let result = run
                        .refusal
                        .as_ref()
                        .map(|reply| reply.result)
                        .ok_or_else(|| anyhow!("no cast refusal while controlled"))?;
                    if result != 3004 {
                        bail!("controlled cast was refused with {result}, expected 3004");
                    }
                    println!("player control cast refused: result={result}");
                }
            }
            if run.expect_periodic_damage {
                let damage = run.periodic_damage.unwrap_or(0);
                let shield = run.periodic_shield.unwrap_or(0);
                if damage + shield <= 0 {
                    bail!("no periodic damage tick for skill {}", run.skill);
                }
                println!(
                    "periodic damage: skill={} hp={damage} shield={shield}",
                    run.skill
                );
            }
            if run.expect_periodic_heal {
                let healed = run
                    .periodic_heal
                    .filter(|amount| *amount > 0)
                    .ok_or_else(|| {
                        anyhow!("no positive periodic heal tick for skill {}", run.skill)
                    })?;
                println!("periodic heal: skill={} amount={healed}", run.skill);
            }
        } else {
            let sp = run
                .sp_after
                .ok_or_else(|| anyhow!("no SP cost published for skill {}", run.skill))?;
            println!("skill cast: skill={} result=0 sp={sp}", run.skill);
        }
        if run.expect_targets > 0 {
            if run.targets < run.expect_targets {
                bail!(
                    "skill {} hit {} monsters, expected at least {}",
                    run.skill,
                    run.targets,
                    run.expect_targets
                );
            }
            println!(
                "skill hit targets: skill={} count={}",
                run.skill, run.targets
            );
        }
    }
    if let Some(run) = &watch.allocation {
        let response = run
            .response
            .as_ref()
            .ok_or_else(|| anyhow!("no 31500 reply to the stat allocation"))?;
        if response.result != 0 {
            bail!("stat allocation refused with result {}", response.result);
        }
        let plan = run
            .plan
            .as_ref()
            .ok_or_else(|| anyhow!("no 5067 plan sync after allocating stats"))?;
        if !run.stats_pushed {
            bail!("no 31008 attribute push after allocating stats");
        }
        let selected = full_plan(plan, run.plan_index)
            .ok_or_else(|| anyhow!("5067 carries no full plan {}", run.plan_index))?;
        println!(
            "stats allocated: plan={} used={} free={} points={:?}",
            run.plan_index, selected.used_attr_points, selected.attr_points, run.request
        );
        if let Some(dest) = run.switch_to {
            let response = run
                .switch_response
                .as_ref()
                .ok_or_else(|| anyhow!("no 31504 reply to the stat plan switch"))?;
            if response.result != 0 {
                bail!("stat plan switch refused with result {}", response.result);
            }
            if response.dest_plan_index != dest {
                bail!(
                    "31504 echoes plan {} instead of {dest}",
                    response.dest_plan_index
                );
            }
            let plan = run
                .switch_plan
                .as_ref()
                .ok_or_else(|| anyhow!("no 5067 plan sync after switching plans"))?;
            if plan.cur_plan_index != Some(dest) {
                bail!(
                    "5067 selects plan {:?} instead of {dest}",
                    plan.cur_plan_index
                );
            }
            let selected =
                full_plan(plan, dest).ok_or_else(|| anyhow!("5067 carries no full plan {dest}"))?;
            println!(
                "stats switched: plan={dest} used={} free={}",
                selected.used_attr_points, selected.attr_points
            );
        }
        if let Some(name) = &run.rename {
            let response = run
                .rename_response
                .as_ref()
                .ok_or_else(|| anyhow!("no 31505 reply to the stat plan rename"))?;
            if response.result != 0 {
                bail!("stat plan rename refused with result {}", response.result);
            }
            if &response.plan_name != name {
                bail!(
                    "31505 echoes name {:?} instead of {name:?}",
                    response.plan_name
                );
            }
            let plan = run
                .rename_plan
                .as_ref()
                .ok_or_else(|| anyhow!("no 5067 plan sync after renaming a plan"))?;
            let index = run.switch_to.unwrap_or(run.plan_index);
            let selected = full_plan(plan, index)
                .ok_or_else(|| anyhow!("5067 carries no full plan {index}"))?;
            if &selected.plan_name != name {
                bail!(
                    "5067 carries name {:?} instead of {name:?}",
                    selected.plan_name
                );
            }
            println!("stat plan renamed: plan={index} name={name}");
        }
    }
    if let Some(run) = &watch.strengthen {
        let response = run
            .response
            .as_ref()
            .ok_or_else(|| anyhow!("no 31404 strengthen reply"))?;
        if response.result != 0 {
            bail!(
                "equipment strengthen refused with result {}",
                response.result
            );
        }
        if !run.synced || !run.stats_pushed {
            bail!("strengthen did not publish 5007 and 31008");
        }
        let sync = watch
            .equip_info
            .as_ref()
            .ok_or_else(|| anyhow!("no 5007 after strengthen"))?;
        let level = match sync.items_strength.get(&run.grid).and_then(|field| field.value.as_ref()) {
            Some(ro3_proto::romsg::db_equip_info_increment::items_strength_field_increment::Value::All(level)) => *level,
            _ => bail!("5007 has no full strengthen level for grid {}", run.grid),
        };
        if level != response.strengthen_lv || level < 1 {
            bail!("31404/5007 strengthen levels differ: {response:?} vs {level}");
        }
        println!(
            "strengthened: grid={} level={} effect={}",
            run.grid, level, response.strengthen_effect_lv
        );
    }
    if let Some(run) = &watch.refine {
        let response = run
            .response
            .as_ref()
            .ok_or_else(|| anyhow!("no 31405 refine reply"))?;
        if response.result != 0 {
            bail!("equipment refine refused with result {}", response.result);
        }
        if !run.synced || !run.stats_pushed {
            bail!("refine did not publish 5007 and 31008");
        }
        let sync = watch
            .equip_info
            .as_ref()
            .ok_or_else(|| anyhow!("no 5007 after refine"))?;
        let level = match sync
            .items_refine
            .get(&run.grid)
            .and_then(|field| field.value.as_ref())
        {
            Some(
                ro3_proto::romsg::db_equip_info_increment::items_refine_field_increment::Value::All(
                    level,
                ),
            ) => *level,
            _ => bail!("5007 has no full refine level for grid {}", run.grid),
        };
        if level != response.refine_lv || level < 1 {
            bail!("31405/5007 refine levels differ: {response:?} vs {level}");
        }
        println!(
            "refined: grid={} level={} effect={} luck={}",
            run.grid, level, response.refine_effect_lv, response.refine_lucky_add
        );
    }
    if let Some(base) = &watch.base {
        println!(
            "role base: level={} exp={} job={}",
            base.level.unwrap_or(0),
            base.exp.unwrap_or(0),
            base.job_level.unwrap_or(0)
        );
    }
    Ok(())
}

/// Total units of one item entry across every full bag pack in a 5009.
fn bag_item_stack(bag: &DbItemsInfoIncrement, entry: i32) -> i32 {
    bag.pack_info
        .values()
        .filter_map(|field| match &field.value {
            Some(db_items_info_increment::pack_info_field_increment::Value::All(info)) => {
                Some(&info.items)
            }
            _ => None,
        })
        .flat_map(|items| items.values())
        .filter(|item| item.item_entry == entry)
        .map(|item| item.stack)
        .sum()
}

fn bag_currency(bag: &DbItemsInfoIncrement, entry: i32) -> i64 {
    match &bag
        .currency
        .get(&entry)
        .and_then(|field| field.value.as_ref())
    {
        Some(db_items_info_increment::currency_field_increment::Value::All(amount)) => *amount,
        _ => 0,
    }
}

/// One plan of a full 5067 increment (a map entry holding the whole value).
fn full_plan(increment: &BaseAttrInfoIncrement, index: i32) -> Option<&PlanBaseProperty> {
    match increment.all_plan_base_property.get(&index)?.value.as_ref()? {
        ro3_proto::romsg::base_attr_info_increment::all_plan_base_property_field_increment::Value::All(plan) => Some(plan),
        _ => None,
    }
}

/// Sends the optional 31504 switch and 31505 rename once the allocation (and the switch)
/// has answered and synced.
async fn stat_step(wire: &mut Wire, watch: &mut Watch) -> Result<()> {
    enum Step {
        None,
        Switch(i32),
        Rename(i32, String),
    }
    let step = {
        let Some(run) = watch.allocation.as_ref() else {
            return Ok(());
        };
        if !run.allocation_done() {
            Step::None
        } else if let Some(dest) = run.switch_to {
            if !run.sent_switch {
                Step::Switch(dest)
            } else if run.switch_done() && run.rename.is_some() && !run.sent_rename {
                Step::Rename(dest, run.rename.clone().unwrap_or_default())
            } else {
                Step::None
            }
        } else if let Some(name) = &run.rename {
            if !run.sent_rename {
                Step::Rename(0, name.clone())
            } else {
                Step::None
            }
        } else {
            Step::None
        }
    };
    match step {
        Step::None => {}
        Step::Switch(dest) => {
            wire.send_raw(
                31504,
                &PlanAttrPointChangeReq {
                    dest_plan_index: dest,
                },
            )
            .await?;
            if let Some(run) = watch.allocation.as_mut() {
                run.sent_switch = true;
            }
            info!(dest, "stat plan switch sent");
        }
        Step::Rename(plan_index, plan_name) => {
            wire.send_raw(
                31505,
                &PlanAttrPointNameChangeReq {
                    plan_index,
                    plan_name: plan_name.clone(),
                },
            )
            .await?;
            if let Some(run) = watch.allocation.as_mut() {
                run.sent_rename = true;
            }
            info!(plan_index, %plan_name, "stat plan rename sent");
        }
    }
    Ok(())
}

/// Casts the optional skill once its target is known: the attack monster for a damaging
/// cast, the role itself for a heal.
async fn skill_cast_step(wire: &mut Wire, watch: &mut Watch) -> Result<()> {
    let target = {
        let Some(run) = watch.skill_cast.as_ref() else {
            return Ok(());
        };
        let controlled = run.expect_control_refusal
            && run.started
            && !run.refusal_sent
            && run.control_status.is_some();
        if run.started && !controlled {
            return Ok(());
        }
        if run.buff && watch.expect_peer_buff.is_some() && !watch.seen {
            return Ok(());
        }
        if run.heal || (run.buff && !run.hostile) {
            Some(watch.own_role)
        } else {
            watch.attack.as_ref().and_then(|attack| attack.target)
        }
    };
    let Some(target) = target else {
        return Ok(());
    };
    if target == 0 {
        return Ok(());
    }
    let skill = watch.skill_cast.as_ref().map(|run| run.skill).unwrap_or(0);
    wire.send_raw(
        31102,
        &CastSkillReq {
            skill_id: skill,
            target_id: target,
            ..Default::default()
        },
    )
    .await?;
    if let Some(run) = watch.skill_cast.as_mut() {
        if run.started {
            run.refusal_sent = true;
        } else {
            run.started = true;
        }
    }
    info!(skill, target, "skill cast sent");
    Ok(())
}

/// Casts at the attack monster when its cadence is due; the server paces swings by `_iCD`.
async fn attack_cast(wire: &mut Wire, watch: &mut Watch) -> Result<()> {
    // A newly accepted cast replaces the previous action. Let a hostile debuff
    // land before starting the attack that is meant to verify its effect.
    if watch.skill_cast.as_ref().is_some_and(|run| {
        if run.buff && run.hostile {
            run.monster_buff.is_none()
        } else {
            !run.heal && run.targets == 0
        }
    }) {
        return Ok(());
    }
    if watch
        .auto_decompose
        .as_ref()
        .is_some_and(|run| !AutoDecomposeRun::complete(run))
    {
        return Ok(());
    }
    let Some(run) = watch.attack.as_mut() else {
        return Ok(());
    };
    if run.killed.is_some()
        || run.respawned.is_some()
        || tokio::time::Instant::now() < run.next_cast
    {
        return Ok(());
    }
    let Some(target) = run.target else {
        return Ok(());
    };
    let request = CastSkillReq {
        skill_id: run.attack.skill,
        target_id: target,
        ..Default::default()
    };
    wire.send_raw(31102, &request).await?;
    run.casts += 1;
    run.next_cast = tokio::time::Instant::now() + Duration::from_millis(1200);
    Ok(())
}

/// Arranges the requested bag pack once its items arrive (`--sort-bag`).
async fn bag_step(wire: &mut Wire, watch: &mut Watch) -> Result<()> {
    let Some(run) = watch.sort.as_mut() else {
        return Ok(());
    };
    if run.sent {
        return Ok(());
    }
    let Some(bag) = watch.bag.as_ref() else {
        return Ok(());
    };
    let filled = bag.pack_info.iter().any(|(pack, field)| {
        *pack == run.pack
            && matches!(
                &field.value,
                Some(db_items_info_increment::pack_info_field_increment::Value::All(info))
                    if !info.items.is_empty()
            )
    });
    if !filled {
        return Ok(());
    }
    wire.send_raw(
        31301,
        &ArrangeItemReq {
            pack_type: run.pack,
        },
    )
    .await?;
    run.sent = true;
    info!(pack = run.pack, "bag sort sent");
    Ok(())
}

/// Crafts the requested item once its materials are visible in the bag (`--combine-item`).
async fn combine_step(wire: &mut Wire, watch: &mut Watch) -> Result<()> {
    if watch
        .sort
        .as_ref()
        .is_some_and(|run| run.response.is_none() || !run.synced)
        || watch
            .use_item
            .as_ref()
            .is_some_and(|run| !UseRun::complete(run))
    {
        return Ok(());
    }
    let Some(run) = watch.combine.as_ref() else {
        return Ok(());
    };
    if run.sent {
        return Ok(());
    }
    let Some(bag) = watch.bag.as_ref() else {
        return Ok(());
    };
    let bag_stack = |entry: i32| -> i32 {
        bag.pack_info
            .values()
            .filter_map(|field| match &field.value {
                Some(db_items_info_increment::pack_info_field_increment::Value::All(info)) => {
                    Some(&info.items)
                }
                _ => None,
            })
            .flat_map(|items| items.values())
            .filter(|item| item.item_entry == entry)
            .map(|item| item.stack)
            .sum()
    };
    if !run.costs.iter().all(|(&entry, &needed)| {
        let currency = match &bag
            .currency
            .get(&entry)
            .and_then(|field| field.value.as_ref())
        {
            Some(db_items_info_increment::currency_field_increment::Value::All(amount)) => *amount,
            _ => 0,
        };
        i64::from(bag_stack(entry)) + currency >= i64::from(needed)
    }) {
        return Ok(());
    }
    let stack = bag_stack(run.entry);
    let run = watch.combine.as_mut().expect("checked above");
    wire.send_raw(
        31326,
        &ItemCombineReq {
            cost_item: run
                .costs
                .iter()
                .map(|(&entry, &count)| (entry, count))
                .collect(),
            item_id: run.entry,
            item_count: run.count,
        },
    )
    .await?;
    run.stack_before = stack;
    run.sent = true;
    info!(entry = run.entry, count = run.count, "item combine sent");
    Ok(())
}

/// Replaces one auto-decompose tab once login's bag sync has arrived.
async fn auto_decompose_step(wire: &mut Wire, watch: &mut Watch) -> Result<()> {
    let Some(run) = watch.auto_decompose.as_mut() else {
        return Ok(());
    };
    if run.sent || watch.bag.is_none() {
        return Ok(());
    }
    let setting = run.setting.clone();
    wire.send_raw(31328, &setting).await?;
    run.sent = true;
    info!(tab = setting.tab_id, "auto-decompose setting sent");
    Ok(())
}

/// Locks a bag instance, verifies its 5009 snapshot, then clears protection and verifies
/// the second snapshot. Repeating the same value is a set, not a toggle.
async fn lock_step(wire: &mut Wire, watch: &mut Watch) -> Result<()> {
    if watch
        .sort
        .as_ref()
        .is_some_and(|run| run.response.is_none() || !run.synced)
        || watch
            .combine
            .as_ref()
            .is_some_and(|run| !CombineRun::complete(run))
    {
        return Ok(());
    }
    let Some(run) = watch.lock.as_mut() else {
        return Ok(());
    };
    if run.phase >= 2 || run.sent || (run.keep_locked && run.phase >= 1) {
        return Ok(());
    }
    let Some(bag) = watch.bag.as_ref() else {
        return Ok(());
    };
    let guid = if run.phase == 0 {
        let Some(guid) = bag
            .pack_info
            .values()
            .filter_map(|field| match &field.value {
                Some(db_items_info_increment::pack_info_field_increment::Value::All(info)) => {
                    Some(&info.items)
                }
                _ => None,
            })
            .flat_map(|items| items.values())
            .find(|item| item.item_entry == run.entry && !item.is_locked)
            .map(|item| item.item_guid)
        else {
            return Ok(());
        };
        guid
    } else {
        run.guid
    };
    let locked = run.phase == 0;
    wire.send_raw(
        31329,
        &ItemLockDecomposeReq {
            item_guid: guid,
            is_locked: locked,
        },
    )
    .await?;
    run.guid = guid;
    run.sent = true;
    info!(entry = run.entry, guid, locked, "item decompose lock sent");
    Ok(())
}

/// Dismantles one selected stack once it is visible and any earlier craft has synced.
async fn decompose_step(wire: &mut Wire, watch: &mut Watch) -> Result<()> {
    if watch
        .sort
        .as_ref()
        .is_some_and(|run| run.response.is_none() || !run.synced)
        || watch
            .combine
            .as_ref()
            .is_some_and(|run| !CombineRun::complete(run))
        || watch
            .lock
            .as_ref()
            .is_some_and(|run| !LockRun::complete(run))
    {
        return Ok(());
    }
    let Some(run) = watch.decompose.as_ref() else {
        return Ok(());
    };
    if run.sent {
        return Ok(());
    }
    let Some(bag) = watch.bag.as_ref() else {
        return Ok(());
    };
    let Some((guid, stack)) = bag
        .pack_info
        .values()
        .filter_map(|field| match &field.value {
            Some(db_items_info_increment::pack_info_field_increment::Value::All(info)) => {
                Some(&info.items)
            }
            _ => None,
        })
        .flat_map(|items| items.iter())
        .find_map(|(guid, item)| {
            (item.item_entry == run.entry && item.stack > 0).then_some((*guid, item.stack))
        })
    else {
        return Ok(());
    };
    let entry = run.entry;
    wire.send_raw(
        31327,
        &ItemDecomposeReq {
            decompose_item: [(guid, stack)].into(),
            is_lapse_decompose: false,
        },
    )
    .await?;
    let run = watch.decompose.as_mut().expect("checked above");
    run.guid = guid;
    run.stack_before = stack;
    run.sent = true;
    info!(entry, guid, stack, "item decompose sent");
    Ok(())
}

async fn wait_for_completed_item_use(run: Option<&UseRun>, seconds: u64) {
    if seconds > 0 && run.is_some_and(UseRun::complete) {
        tokio::time::sleep(Duration::from_secs(seconds)).await;
        info!(seconds, "post-item-use wait complete");
    }
}

/// Uses the requested item once it is in the bag (`--use-item`).
async fn use_item_step(wire: &mut Wire, watch: &mut Watch) -> Result<()> {
    if watch
        .sort
        .as_ref()
        .is_some_and(|run| run.response.is_none() || !run.synced)
    {
        return Ok(());
    }
    let Some(run) = watch.use_item.as_mut() else {
        return Ok(());
    };
    if run.sent {
        return Ok(());
    }
    let Some(bag) = watch.bag.as_ref() else {
        return Ok(());
    };
    let Some((guid, stack)) = bag
        .pack_info
        .values()
        .filter_map(|field| match &field.value {
            Some(db_items_info_increment::pack_info_field_increment::Value::All(info)) => {
                Some(&info.items)
            }
            _ => None,
        })
        .flat_map(|items| items.iter())
        .find_map(|(guid, item)| {
            (i64::from(item.item_entry) == run.entry && item.stack > 0)
                .then_some((*guid, item.stack))
        })
    else {
        return Ok(());
    };
    let item_param = if !run.choice.is_empty() {
        vec![ro3_proto::romsg::ItemUseParamInfo {
            var: Some(ItemUseParam::SelfChooseGift(
                ro3_proto::romsg::item_use_param_info::SelfChooseGift {
                    choose_gift: run.choice.clone(),
                },
            )),
        }]
    } else {
        run.destination
            .map(|map_id| {
                vec![ro3_proto::romsg::ItemUseParamInfo {
                    var: Some(ItemUseParam::ButterflyWings(ButterflyWings { map_id })),
                }]
            })
            .unwrap_or_default()
    };
    wire.send_raw(
        31323,
        &ItemUseReq {
            item_guid: guid,
            item_count: run.count,
            item_param,
        },
    )
    .await?;
    run.guid = guid;
    run.stack_before = stack;
    run.sent = true;
    info!(entry = run.entry, guid, "item use sent");
    Ok(())
}

/// Acknowledges a Butterfly Wing's 70010 once, then waits for the normal 30005 reply.
async fn scene_load_step(wire: &mut Wire, watch: &mut Watch) -> Result<()> {
    let Some(run) = watch.use_item.as_ref() else {
        return Ok(());
    };
    if !run.switched || run.loaded {
        return Ok(());
    }
    let scene = run.destination.map(i64::from).unwrap_or_default();
    wire.send_raw(
        30005,
        &SceneLoadedReq {
            scene_id: scene,
            view_max_count: 100,
            ..Default::default()
        },
    )
    .await?;
    Ok(())
}

/// Appraises one bag instance once it is visible (`--appraise-item`).
async fn appraise_step(wire: &mut Wire, watch: &mut Watch) -> Result<()> {
    if watch
        .sort
        .as_ref()
        .is_some_and(|run| run.response.is_none() || !run.synced)
    {
        return Ok(());
    }
    let Some(run) = watch.appraise.as_ref() else {
        return Ok(());
    };
    if run.sent {
        return Ok(());
    }
    let Some(bag) = watch.bag.as_ref() else {
        return Ok(());
    };
    let Some(guid) = bag
        .pack_info
        .values()
        .filter_map(|field| match &field.value {
            Some(db_items_info_increment::pack_info_field_increment::Value::All(info)) => {
                Some(&info.items)
            }
            _ => None,
        })
        .flat_map(|items| items.iter())
        .find_map(|(guid, item)| {
            (item.item_entry == run.entry && item.stack == 1).then_some(*guid)
        })
    else {
        return Ok(());
    };
    wire.send_raw(
        31401,
        &EquipAppraiseReq {
            item_guids: vec![guid],
        },
    )
    .await?;
    let run = watch.appraise.as_mut().expect("checked above");
    run.guid = guid;
    run.sent = true;
    info!(entry = run.entry, guid, "equipment appraisal sent");
    Ok(())
}

/// Wears the requested item once it is in the bag (`--equip-item`).
async fn equip_step(wire: &mut Wire, watch: &mut Watch) -> Result<()> {
    if watch
        .sort
        .as_ref()
        .is_some_and(|run| run.response.is_none() || !run.synced)
        || watch
            .appraise
            .as_ref()
            .is_some_and(|run| !AppraiseRun::complete(run))
    {
        return Ok(());
    }
    let Some(run) = watch.equip.as_mut() else {
        return Ok(());
    };
    if run.sent {
        return Ok(());
    }
    let Some(bag) = watch.bag.as_ref() else {
        return Ok(());
    };
    let Some(guid) = bag
        .pack_info
        .values()
        .filter_map(|field| match &field.value {
            Some(db_items_info_increment::pack_info_field_increment::Value::All(info)) => {
                Some(&info.items)
            }
            _ => None,
        })
        .flat_map(|items| items.iter())
        .find_map(|(guid, item)| (i64::from(item.item_entry) == run.entry).then_some(*guid))
    else {
        return Ok(());
    };
    wire.send_raw(
        31400,
        &EquipItemOprReq {
            opr: 0,
            pos: 0,
            item_guid: guid,
        },
    )
    .await?;
    run.guid = guid;
    run.sent = true;
    info!(entry = run.entry, guid, "equip sent");
    Ok(())
}

/// Drives the saved-set cycle after the initial equip: rename plan 0, switch to empty
/// plan 1, then return to plan 0 and require the same instance to be worn again.
async fn equip_plan_step(wire: &mut Wire, watch: &mut Watch) -> Result<()> {
    if watch
        .equip
        .as_ref()
        .is_none_or(|run| !EquipRun::complete(run))
        || watch.power_pending
    {
        return Ok(());
    }
    let Some(run) = watch.plan.as_ref() else {
        return Ok(());
    };
    if run.sent || run.phase == 4 {
        return Ok(());
    }
    match run.phase {
        0 => {
            wire.send_raw(
                31414,
                &EquipChangePlanNameReq {
                    target_index: 0,
                    name: "First".into(),
                },
            )
            .await?;
        }
        1 if run.name_synced && run.rename.as_ref().is_some_and(|reply| reply.result == 0) => {
            wire.send_raw(31413, &EquipSwitchPlanReq { target_index: 1 })
                .await?;
        }
        2 => {
            wire.send_raw(31413, &EquipSwitchPlanReq { target_index: 0 })
                .await?;
        }
        _ => return Ok(()),
    }
    let phase = run.phase;
    if let Some(run) = watch.plan.as_mut() {
        run.sent = true;
        run.bag_synced = false;
        run.equip_synced = false;
        run.bag_before_reply = false;
        run.equip_before_reply = false;
        run.switch = None;
        if phase == 0 {
            run.name_synced = false;
        }
    }
    info!(phase, "equipment plan step sent");
    Ok(())
}

/// Rename the current card plan, switch to the empty second plan, then restore the socketed
/// layout. Runs after 31406 and before 31407 so both transitions have a real card to move.
async fn card_plan_step(wire: &mut Wire, watch: &mut Watch) -> Result<()> {
    if watch
        .card
        .as_ref()
        .is_none_or(|run| run.phase != 1 || !run.socketed)
        || watch.power_pending
    {
        return Ok(());
    }
    let Some(run) = watch.card_plan.as_ref() else {
        return Ok(());
    };
    if run.sent || run.phase == 3 {
        return Ok(());
    }
    match run.phase {
        0 => {
            wire.send_raw(
                31412,
                &StorageholeChangeNameReq {
                    target_index: 1,
                    name: "Cards".into(),
                },
            )
            .await?;
        }
        1 if run.name_seen && run.rename.as_ref().is_some_and(|reply| reply.result == 0) => {
            wire.send_raw(31411, &CardSwitchPlanReq { target_index: 2 })
                .await?;
        }
        2 if run
            .first_switch
            .as_ref()
            .is_some_and(|reply| reply.result == 0 && reply.current_plan == 2)
            && run.empty_seen =>
        {
            wire.send_raw(31411, &CardSwitchPlanReq { target_index: 1 })
                .await?;
        }
        _ => return Ok(()),
    }
    let phase = run.phase;
    if let Some(run) = watch.card_plan.as_mut() {
        run.sent = true;
        if phase == 0 {
            run.name_seen = false;
            run.name_before_reply = false;
        } else {
            run.atk_revision_before[phase as usize - 1] = watch.atk_revision;
            run.stats_before_reply[phase as usize - 1] = false;
            run.bag_synced = false;
            run.plan_synced = false;
        }
    }
    info!(phase, "card plan step sent");
    Ok(())
}

/// Insert one card after the gear is worn, then remove it; optionally insert a second card
/// into a second armor socket and exercise 31408's atomic swap before removing both.
async fn card_step(wire: &mut Wire, watch: &mut Watch) -> Result<()> {
    if watch
        .equip
        .as_ref()
        .is_none_or(|run| !EquipRun::complete(run))
        || watch
            .plan
            .as_ref()
            .is_some_and(|run| !PlanRun::complete(run))
        || (watch.card.as_ref().is_some_and(|run| run.phase > 0)
            && watch
                .card_plan
                .as_ref()
                .is_some_and(|run| !CardPlanRun::complete(run)))
        || watch.power_pending
    {
        return Ok(());
    }
    let (sent, phase, transfer, entry, transfer_entry, mut grid) = {
        let Some(run) = watch.card.as_ref() else {
            return Ok(());
        };
        (
            run.sent,
            run.phase,
            run.transfer_entry != 0,
            run.entry,
            run.transfer_entry,
            run.grid,
        )
    };
    if sent || phase == if transfer { 5 } else { 2 } {
        return Ok(());
    }
    let Some(bag) = watch.bag.as_ref() else {
        return Ok(());
    };
    if phase == 0 {
        let pos = watch
            .equip
            .as_ref()
            .and_then(|equip| equip.response.as_ref())
            .map(|reply| reply.pos)
            .expect("equipment completed before the card cycle");
        watch.card.as_mut().expect("checked above").grid = pos;
        grid = pos;
    }
    let (entry, grid, socket) = match phase {
        0 if transfer => (entry, grid, 1),
        1 if transfer => (transfer_entry, grid, 2),
        0 => (entry, grid, 1),
        1 => (entry, grid, 1),
        2 => (entry, grid, 1),
        3 => (transfer_entry, grid, 1),
        4 => (entry, grid, 2),
        _ => unreachable!("checked card phase"),
    };
    if phase == 0 || (phase == 1 && transfer) {
        let Some(guid) = bag
            .pack_info
            .values()
            .filter_map(|field| match &field.value {
                Some(db_items_info_increment::pack_info_field_increment::Value::All(info)) => {
                    Some(&info.items)
                }
                _ => None,
            })
            .flat_map(|items| items.iter())
            .find_map(|(guid, item)| (i64::from(item.item_entry) == entry).then_some(*guid))
        else {
            return Ok(());
        };
        wire.send_raw(
            31406,
            &EquipmentCardInsertReq {
                equip_pos: grid,
                card_guid: guid,
                slot_index: socket,
            },
        )
        .await?;
    } else if phase == 2 && transfer {
        wire.send_raw(
            31408,
            &EquipmentCardTransferReq {
                src_equip_pos: grid,
                src_equip_slot: 1,
                dest_equip_pos: grid,
                dest_equip_slot: 2,
            },
        )
        .await?;
    } else {
        wire.send_raw(
            31407,
            &EquipmentCardRemoveReq {
                equip_pos: grid,
                slot_index: socket,
            },
        )
        .await?;
    }
    let run = watch.card.as_mut().expect("checked above");
    if phase == 1 && transfer {
        run.second_guid = bag_item_guid(bag, run.transfer_entry);
    }
    if phase == 0 {
        run.grid = grid;
        run.guid = bag_item_guid(bag, run.entry);
        run.insert_bag_before_reply = false;
        run.atk_before = watch.atk;
    }
    run.atk_revision_before[phase as usize] = watch.atk_revision;
    run.power_revision_before[phase as usize] = watch.power_revision;
    run.stats_before_reply[phase as usize] = false;
    run.power_before_reply[phase as usize] = false;
    run.sent = true;
    run.bag_synced = false;
    run.bag_before_reply = false;
    info!(entry, grid, phase, "card socket step sent");
    Ok(())
}

fn bag_item_guid(bag: &DbItemsInfoIncrement, entry: i64) -> i64 {
    bag.pack_info
        .values()
        .filter_map(|field| match &field.value {
            Some(db_items_info_increment::pack_info_field_increment::Value::All(info)) => {
                Some(&info.items)
            }
            _ => None,
        })
        .flat_map(|items| items.iter())
        .find_map(|(guid, item)| (i64::from(item.item_entry) == entry).then_some(*guid))
        .unwrap_or(0)
}

/// Sends one 31409 craft after any requested materials are visible in the bag.
async fn craft_step(wire: &mut Wire, watch: &mut Watch) -> Result<()> {
    let Some(run) = watch.craft.as_ref() else {
        return Ok(());
    };
    if run.sent {
        return Ok(());
    }
    let Some(bag) = watch.bag.as_ref() else {
        return Ok(());
    };
    if run.materials.iter().any(|(&entry, &count)| {
        bag_item_stack(bag, entry) < count && bag_currency(bag, entry) < i64::from(count)
    }) {
        return Ok(());
    }
    let (rank, subtype) = (run.rank, run.subtype);
    wire.send_raw(31409, &EquipCraftReq { rank, subtype })
        .await?;
    if let Some(run) = watch.craft.as_mut() {
        run.sent = true;
    }
    info!(rank, subtype, "equipment craft sent");
    Ok(())
}

/// Enchants the requested gear once its appraisal (or equip) and the scroll are ready
/// (`--enchant-equip` / `--enchant-scroll`). Bag gear is enchanted in place; when the same
/// entry was just equipped the worn instance from 5007 is enchanted instead.
async fn enchant_step(wire: &mut Wire, watch: &mut Watch) -> Result<()> {
    if watch
        .sort
        .as_ref()
        .is_some_and(|run| run.response.is_none() || !run.synced)
        || watch
            .appraise
            .as_ref()
            .is_some_and(|run| !AppraiseRun::complete(run))
        || watch
            .equip
            .as_ref()
            .is_some_and(|run| !EquipRun::complete(run))
        || watch.power_pending
    {
        return Ok(());
    }
    let Some((equip_entry, scroll_entry, sent, missing_scroll)) =
        watch.enchant.as_ref().map(|run| {
            (
                run.equip_entry,
                run.scroll_entry,
                run.sent,
                run.missing_scroll,
            )
        })
    else {
        return Ok(());
    };
    if sent {
        return Ok(());
    }
    let Some(bag) = watch.bag.as_ref() else {
        return Ok(());
    };
    let bag_items = || {
        bag.pack_info
            .values()
            .filter_map(|field| match &field.value {
                Some(db_items_info_increment::pack_info_field_increment::Value::All(info)) => {
                    Some(&info.items)
                }
                _ => None,
            })
            .flat_map(|items| items.iter())
    };
    let scroll = bag_items().find_map(|(guid, item)| {
        (i64::from(item.item_entry) == scroll_entry && item.stack > 0)
            .then_some((*guid, item.stack))
    });
    let (scroll_guid, scroll_stack) = match scroll {
        Some(found) => found,
        // The refusal path still sends a guid no bag row can match.
        None if missing_scroll => (0, 0),
        None => return Ok(()),
    };
    let sent_scroll_guid = if missing_scroll {
        i64::MAX
    } else {
        scroll_guid
    };
    // A just-equipped instance is no longer in the bag; enchant the worn copy then. Otherwise
    // prefer a bag instance, which must already be appraised (itemInfos[3] == 1).
    let equipped = watch
        .equip
        .as_ref()
        .is_some_and(|run| run.entry == equip_entry);
    let bag_gear = if equipped {
        None
    } else {
        bag_items().find_map(|(guid, item)| {
            (i64::from(item.item_entry) == equip_entry
                && item.stack == 1
                && matches!(
                    item.item_infos.get(&3).and_then(|value| value.val.as_ref()),
                    Some(ro3_proto::romsg::item_attr_value::Val::LongVal(1))
                ))
            .then_some(*guid)
        })
    };
    let (equip_guid, worn) =
        match bag_gear {
            Some(guid) => (guid, false),
            None => {
                let Some(info) = watch.equip_info.as_ref() else {
                    return Ok(());
                };
                let Some(guid) = info.items.iter().find_map(|(guid, field)| {
                    match &field.value {
                Some(
                    ro3_proto::romsg::db_equip_info_increment::items_field_increment::Value::All(
                        item,
                    ),
                ) if i64::from(item.item_entry) == equip_entry => Some(*guid),
                _ => None,
            }
                }) else {
                    return Ok(());
                };
                (guid, true)
            }
        };
    let currency_before = bag
        .currency
        .iter()
        .filter_map(|(entry, field)| match field.value.as_ref() {
            Some(db_items_info_increment::currency_field_increment::Value::All(amount)) => {
                Some((*entry, *amount))
            }
            _ => None,
        })
        .collect();
    wire.send_raw(
        31415,
        &EnchantReq {
            equip_guid,
            item_guid: sent_scroll_guid,
        },
    )
    .await?;
    if let Some(run) = watch.enchant.as_mut() {
        run.equip_guid = equip_guid;
        run.scroll_guid = scroll_guid;
        run.scroll_stack_before = scroll_stack;
        run.currency_before = currency_before;
        run.worn = worn;
        run.sent = true;
    }
    info!(
        equip = equip_entry,
        scroll = scroll_entry,
        equip_guid,
        scroll_guid = sent_scroll_guid,
        worn,
        "equipment enchant sent"
    );
    Ok(())
}

fn observe_watched_entity(
    target: Option<&Target>,
    base: &EntityBase,
    watch: &mut Watch,
    forbid_scene_churn: bool,
) -> Result<bool> {
    let Some(target) = target else {
        return Ok(false);
    };
    let matches = watch.watched_entity == Some(base.uuid)
        || (watch.watched_entity.is_none()
            && (target.name.as_deref() == Some(base.name.as_str())
                || target.template.is_some_and(|template| {
                    base.entity_type == 1 && base.entity_template_id == template
                })));
    if !matches {
        return Ok(false);
    }
    if watch.seen {
        if forbid_scene_churn {
            bail!("observer saw a second enter for {}", target.description());
        }
        return Ok(true);
    }
    watch.watched_entity = Some(base.uuid);
    watch.seen = true;
    Ok(true)
}

fn observe_push(
    msg_id: u32,
    payload: &[u8],
    target: Option<&Target>,
    expect_peer_buff: Option<i32>,
    watch: &mut Watch,
    forbid_scene_churn: bool,
) -> Result<()> {
    match msg_id {
        31037 => {
            let view = AoIViewChangeData::decode(payload)?;
            for base in &view.bases {
                info!(
                    role = base.uuid,
                    template = base.entity_template_id,
                    kind = base.entity_type,
                    name = %base.name,
                    "entity visible"
                );
                if base.entity_type == 1 {
                    watch
                        .templates
                        .insert(base.uuid as i64, base.entity_template_id);
                    let mut early = 0;
                    watch.unclassified_walks.retain(|uid| {
                        if *uid == base.uuid as i64 {
                            early += 1;
                            false
                        } else {
                            true
                        }
                    });
                    if watch.expect_chase == Some(base.entity_template_id) {
                        watch.chases += early;
                    }
                }
                observe_watched_entity(target, base, watch, forbid_scene_churn)?;
                if let Some(run) = watch.attack.as_mut() {
                    if base.entity_type == 1 && base.entity_template_id == run.attack.template {
                        let hp = base
                            .property
                            .iter()
                            .find(|property| property.idx == 2000)
                            .map(|property| property.data)
                            .unwrap_or(0);
                        if hp > 0 {
                            match run.killed {
                                Some(killed) if killed != base.uuid as i64 => {
                                    run.respawned = Some(base.uuid as i64);
                                }
                                Some(_) => {}
                                None => run.target = Some(base.uuid as i64),
                            }
                        }
                    }
                }
            }
            if !view.leave_aoi.is_empty() {
                let watched_left = target.is_some()
                    && view
                        .leave_aoi
                        .iter()
                        .any(|uid| Some(*uid) == watch.watched_entity);
                if watched_left {
                    watch.watched_entity = None;
                    watch.seen = false;
                }
                if watched_left && forbid_scene_churn {
                    bail!("observer saw a watched scene leave: {:?}", view.leave_aoi);
                }
                info!(left = ?view.leave_aoi, "entities left view");
                if let Some(run) = watch.attack.as_mut() {
                    if view
                        .leave_aoi
                        .iter()
                        .any(|uid| Some(*uid as i64) == run.target)
                    {
                        run.target = None;
                    }
                }
            }
        }
        31081 => {
            let movement = MovementChangeNtf::decode(payload)?;
            if movement.uid == watch.own_role
                && (movement.trans_type == MovementTransitionType::MoveTransForceTeleport as i32
                    || movement.trans_type == MovementTransitionType::MoveTransResetPos as i32)
            {
                watch.teleported = true;
            }
            watch.movements += 1;
            let walking = movement
                .movement_info
                .as_ref()
                .is_some_and(|info| info.move_type == MovementType::MoveTypeWalk as i32);
            if walking
                && watch
                    .expect_chase
                    .is_some_and(|template| watch.templates.get(&movement.uid) == Some(&template))
            {
                watch.chases += 1;
            } else if walking
                && watch.expect_chase.is_some()
                && !watch.templates.contains_key(&movement.uid)
            {
                watch.unclassified_walks.push(movement.uid);
            }
            if walking
                && movement.uid != watch.own_role
                && !watch.templates.contains_key(&movement.uid)
            {
                if let Some(speed) = movement
                    .movement_info
                    .as_ref()
                    .and_then(|info| info.movement_walk.as_ref())
                    .map(|walk| walk.speed)
                {
                    println!("peer movement speed: uid={} speed={speed}", movement.uid);
                }
            }
            if watch.movements <= 3 {
                let pos = movement
                    .movement_info
                    .as_ref()
                    .and_then(|info| info.pos.as_ref())
                    .map(|pos| (pos.x, pos.z));
                info!(
                    uid = movement.uid,
                    ?pos,
                    trans = movement.trans_type,
                    "movement"
                );
            }
        }
        31008 => {
            let change = OnePropertyChange::decode(payload)?;
            if change.attr_mod_types.contains(&0) {
                if let Some(run) = watch.allocation.as_mut() {
                    run.stats_pushed = true;
                }
                if let Some(run) = watch.strengthen.as_mut() {
                    run.stats_pushed |= run.response.is_some();
                }
                if let Some(run) = watch.refine.as_mut() {
                    run.stats_pushed |= run.response.is_some();
                }
            }
            if let Some(property) = &change.property {
                if property.entity_id == watch.own_role {
                    if let Some(hp) = property
                        .propertys
                        .iter()
                        .find(|property| property.property_id == 2000)
                    {
                        watch.hp_after = Some(hp.data);
                    }
                    if let Some(max_hp) = property
                        .propertys
                        .iter()
                        .find(|property| property.property_id == 101)
                    {
                        if let Some(run) = watch.equip.as_mut() {
                            if run.response.is_some() {
                                run.max_hp_after = Some(max_hp.data);
                            }
                        }
                    }
                    if let Some(sp) = property
                        .propertys
                        .iter()
                        .find(|property| property.property_id == 2001)
                    {
                        if let Some(run) = watch.skill_cast.as_mut() {
                            if run.started && run.sp_after.is_none() {
                                run.sp_after = Some(sp.data);
                            }
                        }
                    }
                    if let Some(atk) = property
                        .propertys
                        .iter()
                        .find(|property| property.property_id == 103)
                    {
                        watch.atk = Some(atk.data);
                        watch.atk_revision += 1;
                    }
                }
            }
        }
        5066 => {
            watch.base = Some(RoleBaseInfoIncrement::decode(payload)?);
            if let Some(run) = watch.use_item.as_mut() {
                run.base_after_reward |= run.reward_notices == 1;
            }
        }
        5009 => {
            let bag = DbItemsInfoIncrement::decode(payload)?;
            if let Some(run) = watch.auto_decompose.as_mut() {
                if run.sent
                    && bag.auto_decompose_setting.as_ref().is_some_and(|field| {
                        matches!(
                            field.value,
                            Some(
                                db_items_info_increment::auto_decompose_setting_field_increment::Value::All(_)
                            )
                        )
                    })
                {
                    run.synced = true;
                }
            }
            if let Some(run) = watch.lock.as_mut() {
                if run.sent && run.phase < 2 {
                    let expected = run.phase == 0;
                    let item = bag
                        .pack_info
                        .values()
                        .filter_map(|field| match &field.value {
                            Some(
                                db_items_info_increment::pack_info_field_increment::Value::All(
                                    info,
                                ),
                            ) => Some(&info.items),
                            _ => None,
                        })
                        .flat_map(|items| items.values())
                        .find(|item| item.item_guid == run.guid);
                    if item.is_some_and(|item| item.is_locked == expected) {
                        run.synced_locked = Some(expected);
                        run.synced = true;
                    }
                }
            }
            if let Some(run) = watch.appraise.as_mut() {
                if run.sent && run.synced_item.is_none() {
                    run.synced_item = bag
                        .pack_info
                        .values()
                        .filter_map(|field| match &field.value {
                            Some(
                                db_items_info_increment::pack_info_field_increment::Value::All(
                                    info,
                                ),
                            ) => Some(&info.items),
                            _ => None,
                        })
                        .flat_map(|items| items.values())
                        .find(|item| {
                            item.item_guid == run.guid
                                && matches!(
                                    item.item_infos.get(&3).and_then(|value| value.val.as_ref()),
                                    Some(ro3_proto::romsg::item_attr_value::Val::LongVal(1))
                                )
                        })
                        .cloned();
                    run.synced = run.synced_item.is_some();
                }
            }
            if let Some(run) = watch.card.as_mut() {
                if run.sent {
                    run.bag_synced = true;
                    let reply_pending = match run.phase {
                        0 => run.insert.is_none(),
                        1 if run.transfer_entry != 0 => run.second_insert.is_none(),
                        2 => run.transfer.is_none(),
                        4 => run.second_remove.is_none(),
                        _ => run.remove.is_none(),
                    };
                    run.bag_before_reply |= reply_pending;
                    if run.phase == 0 {
                        run.insert_bag_before_reply |= reply_pending;
                    }
                    let storage = bag
                        .storage_pack
                        .as_ref()
                        .and_then(|field| match &field.value {
                            Some(
                                db_items_info_increment::storage_pack_field_increment::Value::All(
                                    pack,
                                ),
                            ) => Some(pack),
                            _ => None,
                        });
                    let bag_has = |entry| {
                        bag.pack_info.values().any(|field| match &field.value {
                            Some(
                                db_items_info_increment::pack_info_field_increment::Value::All(
                                    info,
                                ),
                            ) => info
                                .items
                                .values()
                                .any(|item| i64::from(item.item_entry) == entry),
                            _ => false,
                        })
                    };
                    let socket_has = |grid: i32, socket: i32, entry| {
                        storage.is_some_and(|pack| {
                            pack.card_info.get(&grid).is_some_and(|slots| {
                                slots
                                    .card_slot_info
                                    .get(&socket)
                                    .is_some_and(|card| i64::from(card.item_entry) == entry)
                            })
                        })
                    };
                    match run.phase {
                        0 => {
                            run.socketed = socket_has(run.grid, 1, run.entry);
                            if run.socketed {
                                run.guid = storage
                                    .and_then(|pack| pack.card_info.get(&run.grid))
                                    .and_then(|slots| slots.card_slot_info.get(&1))
                                    .map(|card| card.item_guid)
                                    .unwrap_or(run.guid);
                            }
                        }
                        1 if run.transfer_entry != 0 => {
                            run.second_guid = storage
                                .and_then(|pack| pack.card_info.get(&run.grid))
                                .and_then(|slots| slots.card_slot_info.get(&2))
                                .map(|card| card.item_guid)
                                .unwrap_or(run.second_guid);
                        }
                        1 => {
                            run.restored =
                                bag_has(run.entry) && !socket_has(run.grid, 1, run.entry);
                        }
                        2 => {
                            run.swapped = socket_has(run.grid, 2, run.entry)
                                && socket_has(run.grid, 1, run.transfer_entry);
                        }
                        3 => {
                            run.restored = bag_has(run.transfer_entry)
                                && !socket_has(run.grid, 1, run.transfer_entry);
                        }
                        4 => {
                            run.second_restored =
                                bag_has(run.entry) && !socket_has(run.grid, 2, run.entry);
                        }
                        _ => {}
                    }
                }
            }
            if let (Some(card), Some(run)) = (&watch.card, watch.card_plan.as_mut()) {
                if run.sent && matches!(run.phase, 1 | 2) {
                    run.bag_synced = true;
                    if run.first_switch.is_none() {
                        run.first_bag_before_reply = true;
                    } else {
                        run.restore_bag_before_reply = true;
                    }
                    let socket = bag
                        .storage_pack
                        .as_ref()
                        .and_then(|field| match &field.value {
                            Some(
                                db_items_info_increment::storage_pack_field_increment::Value::All(
                                    pack,
                                ),
                            ) => pack
                                .card_info
                                .get(&card.grid)
                                .and_then(|slots| slots.card_slot_info.get(&1)),
                            _ => None,
                        });
                    if run.phase == 1 {
                        run.empty_seen = socket.is_none();
                    } else {
                        run.restored_seen =
                            socket.is_some_and(|item| i64::from(item.item_entry) == card.entry);
                    }
                }
            }
            watch.bag = Some(bag);
            if let Some(run) = watch.plan.as_mut() {
                if run.sent && matches!(run.phase, 1 | 2) {
                    run.bag_synced = true;
                    run.bag_before_reply |= run.switch.is_none();
                }
            }
            if let Some(run) = watch.craft.as_mut() {
                if run.sent {
                    run.bag_synced = true;
                    run.bag_before_reply |= run.response.is_none();
                }
            }
            if let Some(run) = watch.enchant.as_mut() {
                // The bag (scroll consumption and a bag item's enchant) is published before
                // the 31415 reply; any 5009 after the request belongs to it.
                if run.sent {
                    run.bag_synced = true;
                    run.bag_before_reply |= run.response.is_none();
                }
            }
            if let Some(run) = watch.sort.as_mut() {
                if run.response.is_some() {
                    run.synced = true;
                }
            }
            if let Some(run) = watch.use_item.as_mut() {
                if run.response.is_some() {
                    run.synced = true;
                    run.bag_after_reply = true;
                }
            }
            if let Some(run) = watch.combine.as_mut() {
                if run.sent {
                    run.synced = true;
                }
            }
            if let Some(run) = watch.decompose.as_mut() {
                if run.sent {
                    run.synced = true;
                }
            }
            if let Some(run) = watch.appraise.as_mut() {
                if run.sent && run.synced_item.is_some() {
                    run.synced = true;
                }
            }
        }
        31301 => {
            let reply = ArrangeItemRes::decode(payload)?;
            if let Some(run) = watch.sort.as_mut() {
                if run.sent {
                    run.response = Some(reply);
                }
            }
        }
        31326 => {
            let reply = ItemCombineResp::decode(payload)?;
            if let Some(run) = watch.combine.as_mut() {
                if run.sent {
                    run.response = Some(reply);
                }
            }
        }
        31327 => {
            let reply = ItemDecomposeResp::decode(payload)?;
            if let Some(run) = watch.decompose.as_mut() {
                if run.sent {
                    run.response = Some(reply);
                }
            }
        }
        31330 => {
            watch.auto_notice = Some(ItemAutoDecomposeTipsNtf::decode(payload)?);
        }
        31328 => {
            let reply = ItemAutoDecomposeSettingResp::decode(payload)?;
            if let Some(run) = watch.auto_decompose.as_mut() {
                if run.sent {
                    run.response = Some(reply);
                }
            }
        }
        31329 => {
            let reply = ItemLockDecomposeResp::decode(payload)?;
            if let Some(run) = watch.lock.as_mut() {
                if run.sent {
                    run.response = Some(reply);
                    if run.synced && run.synced_locked == Some(run.phase == 0) {
                        run.phase += 1;
                        run.sent = false;
                    }
                }
            }
        }
        31323 => {
            let reply = ItemUseResp::decode(payload)?;
            if let Some(run) = watch.use_item.as_mut() {
                if run.sent {
                    run.response = Some(reply);
                }
            }
        }
        70010 => {
            let switch = SwitchSceneLineResp::decode(payload)?;
            if let Some(run) = watch.use_item.as_mut() {
                if run.destination == Some(switch.scene_entry as i32) && switch.result == 0 {
                    run.switched = true;
                }
            }
        }
        30005 => {
            let response = SceneLoadedResp::decode(payload)?;
            if let Some(run) = watch.use_item.as_mut() {
                if run.destination == Some(response.scene_id as i32) && response.result == 0 {
                    run.loaded = true;
                }
            }
        }
        5026 => {
            let sync = DbStorageHoleInfoIncrement::decode(payload)?;
            if let Some(run) = watch.card_plan.as_mut() {
                if run.sent {
                    let plan = |index: i32| {
                        sync.storage_plans.get(&index).and_then(|field| match &field.value {
                            Some(
                                ro3_proto::romsg::db_storage_hole_info_increment::storage_plans_field_increment::Value::All(plan),
                            ) => Some(plan),
                            _ => None,
                        })
                    };
                    if run.phase == 0 {
                        run.name_seen = plan(1).is_some_and(|plan| plan.plan_name == "Cards");
                        run.name_before_reply = run.rename.is_none();
                    } else {
                        run.plan_synced = true;
                        if run.first_switch.is_none() {
                            run.first_plan_before_reply = true;
                        } else {
                            run.restore_plan_before_reply = true;
                        }
                    }
                }
                run.sync = Some(sync);
            }
        }
        5007 => {
            watch.equip_info = Some(DbEquipInfoIncrement::decode(payload)?);
            if let Some(run) = watch.equip.as_mut() {
                if run.sent {
                    run.synced = true;
                }
            }
            if let Some(run) = watch.strengthen.as_mut() {
                if run.response.is_some() {
                    run.synced = true;
                }
            }
            if let Some(run) = watch.refine.as_mut() {
                if run.response.is_some() {
                    run.synced = true;
                }
            }
            if let Some(run) = watch.enchant.as_mut() {
                // The worn 5007 (with the enchant) precedes the 31415 reply.
                if run.sent && run.worn {
                    run.equip_synced = true;
                    run.equip_before_reply |= run.response.is_none();
                }
            }
            if let Some(run) = watch.craft.as_mut() {
                if run.response.as_ref().is_some_and(|reply| reply.result == 0) {
                    run.equip_synced = true;
                }
            }
            if let Some(run) = watch.plan.as_mut() {
                if run.sent && matches!(run.phase, 1 | 2) {
                    run.equip_synced = true;
                    run.equip_before_reply |= run.switch.is_none();
                }
                if run.sent
                    && run.phase == 0
                    && watch.equip_info.as_ref().and_then(|info| {
                        info.equip_plans.get(&0).and_then(|field| match &field.value {
                            Some(
                                ro3_proto::romsg::db_equip_info_increment::equip_plans_field_increment::Value::All(
                                    plan,
                                ),
                            ) => Some(plan),
                            _ => None,
                        })
                    }).is_some_and(|plan| plan.plan_name == "First")
                {
                    run.name_synced = true;
                }
            }
            watch.upgrade_pending = watch
                .strengthen
                .as_ref()
                .is_some_and(|run| run.response.is_some() && !run.synced)
                || watch
                    .refine
                    .as_ref()
                    .is_some_and(|run| run.response.is_some() && !run.synced);
        }
        5056 => {
            watch.function_open = Some(FunctionOpenInfoIncrement::decode(payload)?);
        }
        31502 => {
            let power = PlayerChangePowerNtf::decode(payload)?;
            watch.power_revision += 1;
            if let Some(run) = watch.enchant.as_mut() {
                if run.sent && run.response.is_some() && run.worn {
                    run.power_change = Some(power);
                }
            }
            if let Some(run) = watch.card.as_mut() {
                if run.sent {
                    let score = power.power_package.as_ref().and_then(|package| {
                        package
                            .card_fill_in_equip_score
                            .as_ref()
                            .map(|unit| unit.normal_power)
                    });
                    if run.phase < if run.transfer_entry == 0 { 2 } else { 5 } {
                        let reply_pending = match run.phase {
                            0 => run.insert.is_none(),
                            1 if run.transfer_entry != 0 => run.second_insert.is_none(),
                            2 => run.transfer.is_none(),
                            4 => run.second_remove.is_none(),
                            _ => run.remove.is_none(),
                        };
                        if reply_pending {
                            run.power_after[run.phase as usize] = score;
                        }
                    }
                }
            }
            watch.power_change = Some(power);
        }
        31503 => {
            watch.power_package = Some(PlayerPowerPackageNtf::decode(payload)?);
            watch.power_pending = false;
        }
        31404 => {
            let reply = StrengthenEquipmentRsp::decode(payload)?;
            if let Some(run) = watch.strengthen.as_mut() {
                watch.upgrade_pending = true;
                watch.power_pending = reply.result == 0;
                run.response = Some(reply);
            }
        }
        31405 => {
            let reply = RefineEquipmentRsp::decode(payload)?;
            if let Some(run) = watch.refine.as_mut() {
                watch.upgrade_pending = true;
                watch.power_pending = reply.result == 0;
                run.response = Some(reply);
            }
        }
        31415 => {
            let reply = EnchantResp::decode(payload)?;
            if let Some(run) = watch.enchant.as_mut() {
                if run.sent {
                    run.response = Some(reply);
                }
            }
        }
        31412 => {
            let reply = StorageholeChangeNameResp::decode(payload)?;
            if let Some(run) = watch.card_plan.as_mut() {
                if run.sent && run.phase == 0 {
                    run.rename = Some(reply);
                    run.phase = 1;
                    run.sent = false;
                }
            }
        }
        31411 => {
            let reply = CardSwitchPlanResp::decode(payload)?;
            if let Some(run) = watch.card_plan.as_mut() {
                if run.sent && matches!(run.phase, 1 | 2) {
                    watch.power_pending = reply.result == 0;
                    if run.phase == 1 {
                        run.first_switch = Some(reply);
                        run.atk_empty = watch.atk;
                        run.stats_before_reply[0] = watch.atk_revision > run.atk_revision_before[0]
                            && run.atk_empty.is_some();
                    } else {
                        run.restore_switch = Some(reply);
                        run.atk_restored = watch.atk;
                        run.stats_before_reply[1] = watch.atk_revision > run.atk_revision_before[1]
                            && run.atk_empty < run.atk_restored;
                        run.phase = 3;
                    }
                    if run.phase == 1 {
                        run.phase = 2;
                    }
                    run.sent = false;
                }
            }
        }
        31414 => {
            let reply = EquipChangePlanNameResp::decode(payload)?;
            if let Some(run) = watch.plan.as_mut() {
                if run.sent && run.phase == 0 {
                    run.rename_before_reply = run.name_synced;
                    run.rename = Some(reply);
                    run.phase = 1;
                    run.sent = false;
                }
            }
        }
        31413 => {
            let reply = EquipSwitchPlanResp::decode(payload)?;
            if let Some(run) = watch.plan.as_mut() {
                if run.sent && matches!(run.phase, 1 | 2) {
                    watch.power_pending = reply.result == 0;
                    if run.phase == 1 {
                        run.first_before_reply = run.bag_synced && run.equip_synced;
                        run.first_switch = Some(reply);
                        run.phase = 2;
                    } else {
                        run.switch = Some(reply);
                        run.phase = 4;
                    }
                    run.sent = false;
                }
            }
        }
        31406 => {
            let reply = EquipmentCardInsertResp::decode(payload)?;
            if let Some(run) = watch.card.as_mut() {
                if run.sent && matches!(run.phase, 0 | 1) {
                    if run.phase == 0 {
                        run.insert_bag_before_reply &= run.bag_synced;
                        run.insert = Some(reply);
                    } else {
                        run.second_insert = Some(reply);
                    }
                    run.atk_after[run.phase as usize] = watch.atk;
                    run.power_before_reply[run.phase as usize] = watch.power_revision
                        > run.power_revision_before[run.phase as usize]
                        && run.power_after[run.phase as usize]
                            == run.expected_power(run.phase as usize);
                    run.stats_before_reply[run.phase as usize] = watch.atk_revision
                        > run.atk_revision_before[run.phase as usize]
                        && run.atk_after[run.phase as usize]
                            == run.expected_atk(run.phase as usize);
                    run.phase += 1;
                    run.sent = false;
                }
            }
        }
        31408 => {
            let reply = EquipmentCardTransferResp::decode(payload)?;
            if let Some(run) = watch.card.as_mut() {
                if run.sent && run.phase == 2 {
                    run.transfer = Some(reply);
                    run.atk_after[2] = watch.atk;
                    if watch.power_revision == run.power_revision_before[2] {
                        run.power_after[2] = run.power_after[1];
                    }
                    run.power_before_reply[2] = run.power_after[2] == run.expected_power(2);
                    run.stats_before_reply[2] = watch.atk_revision > run.atk_revision_before[2]
                        && run.atk_after[2] == run.expected_atk(2);
                    run.phase = 3;
                    run.sent = false;
                }
            }
        }
        31407 => {
            let reply = EquipmentCardRemoveResp::decode(payload)?;
            if let Some(run) = watch.card.as_mut() {
                if run.sent && matches!(run.phase, 1 | 3 | 4) {
                    if run.phase == 4 {
                        run.second_remove = Some(reply);
                    } else {
                        run.remove = Some(reply);
                    }
                    run.atk_after[run.phase as usize] = watch.atk;
                    run.power_before_reply[run.phase as usize] = watch.power_revision
                        > run.power_revision_before[run.phase as usize]
                        && run.power_after[run.phase as usize]
                            == run.expected_power(run.phase as usize);
                    run.stats_before_reply[run.phase as usize] = watch.atk_revision
                        > run.atk_revision_before[run.phase as usize]
                        && run.atk_after[run.phase as usize]
                            == run.expected_atk(run.phase as usize);
                    run.phase += 1;
                    run.sent = false;
                }
            }
        }
        31409 => {
            let reply = EquipCraftResp::decode(payload)?;
            if let Some(run) = watch.craft.as_mut() {
                if run.sent {
                    run.response = Some(reply);
                }
            }
        }
        31401 => {
            let reply = EquipAppraiseResp::decode(payload)?;
            if let Some(run) = watch.appraise.as_mut() {
                if run.sent {
                    run.response = Some(reply);
                }
            }
        }
        31400 => {
            let reply = EquipItemOprResp::decode(payload)?;
            if let Some(run) = watch.equip.as_mut() {
                if run.sent {
                    watch.power_pending = reply.result == 0;
                    run.response = Some(reply);
                }
            }
        }
        31322 => {
            let reward = GetRewardNotify::decode(payload)?;
            // A kill may send a Drop notice (8) before its Float EXP notice (1).
            // Keep the EXP reward instead of letting the loot animation overwrite it.
            if reward.reward_type.contains(&1) {
                watch.reward = Some(reward);
            } else if let Some(run) = watch.use_item.as_mut() {
                if run.sent && !reward.reward_type.contains(&8) {
                    run.reward_after_bag = run.bag_after_reply;
                    run.reward = Some(reward);
                    run.reward_notices += 1;
                }
            }
        }
        5067 => {
            let increment = BaseAttrInfoIncrement::decode(payload)?;
            if let Some(run) = watch.allocation.as_mut() {
                // The sync after an accepted request carries its new state; an unanswered
                // request may still be followed by the login sync.
                if run.rename_response.is_some() && run.rename_plan.is_none() {
                    run.rename_plan = Some(increment);
                } else if run.switch_response.is_some() && run.switch_plan.is_none() {
                    run.switch_plan = Some(increment);
                } else if run.response.is_some() {
                    run.plan = Some(increment);
                }
            }
        }
        31500 => {
            let reply = AllocateAttrPointRsp::decode(payload)?;
            if let Some(run) = watch.allocation.as_mut() {
                watch.power_pending = reply.result == 0;
                run.response = Some(reply);
            }
        }
        31504 => {
            let reply = PlanAttrPointChangeResq::decode(payload)?;
            if let Some(run) = watch.allocation.as_mut() {
                watch.power_pending = reply.result == 0;
                run.switch_response = Some(reply);
            }
        }
        31505 => {
            let reply = PlanAttrPointNameChangeResq::decode(payload)?;
            if let Some(run) = watch.allocation.as_mut() {
                run.rename_response = Some(reply);
            }
        }
        31048 => {
            let change = AoiAttrChange::decode(payload)?;
            if change.entity_uuid as i64 == watch.own_role {
                if let Some(run) = watch.skill_cast.as_mut() {
                    if run.buff && run.buff_config.is_some() && run.expect_control_state.is_some() {
                        if let Some(bits) = change
                            .state_info
                            .as_ref()
                            .and_then(|info| info.data.as_ref())
                            .and_then(|mask| mask.values.first())
                            .copied()
                        {
                            if run.control_status.is_none() {
                                run.control_status = Some(bits);
                                run.control_forbidden = change
                                    .forbid_info
                                    .as_ref()
                                    .and_then(|info| info.data.as_ref())
                                    .and_then(|mask| mask.values.first())
                                    .copied();
                                run.control_stagger =
                                    change.stagger_info.as_ref().map(|info| info.stagger_mask);
                            } else if bits == 0 {
                                run.control_cleared = true;
                            }
                        }
                    }
                }
            }
            if let Some(run) = watch.attack.as_mut() {
                if let Some(property) = change.property.iter().find(|property| property.idx == 2000)
                {
                    run.hp.insert(change.entity_uuid as i64, property.data);
                }
            }
            if let Some(run) = watch.skill_cast.as_mut() {
                if run.buff {
                    if run.hostile && run.monster_buff.is_some() {
                        if let Some(bits) = change
                            .state_info
                            .as_ref()
                            .and_then(|info| info.data.as_ref())
                            .and_then(|mask| mask.values.first())
                            .copied()
                        {
                            run.monster_stun |= bits & (1u64 << 17) != 0;
                        }
                        if let Some(property) =
                            change.property.iter().find(|property| property.idx == 113)
                        {
                            run.monster_speed.get_or_insert(property.data);
                        }
                    }
                    // Only the 31048 that follows this run's own 31104 carries its shield;
                    // an earlier push (an equip's stat refresh) is not an answer.
                    if run.buff_config.is_some() {
                        if let Some(property) =
                            change.property.iter().find(|property| property.idx == 2003)
                        {
                            // The placement's own value: a later absorption push must not
                            // overwrite it with the remainder.
                            run.buff_shield.get_or_insert(property.data);
                        }
                    }
                }
            }
        }
        31049 => {
            let base = ro3_proto::romsg::EntityBase::decode(payload)?;
            if let Some(run) = watch.attack.as_mut() {
                if base.entity_template_id == run.attack.template
                    && base.state == EntityState::Dead as i32
                {
                    run.killed = Some(base.uuid as i64);
                    run.target = None;
                }
            }
        }
        31100 | 31106 => {
            if let Ok(info) = ro3_proto::romsg::UseInSkillInfo::decode(payload) {
                if watch.boss_opener_skill == Some(info.skill_id)
                    && watch
                        .boss_opener_message
                        .is_none_or(|expected| expected == msg_id)
                {
                    watch.boss_opener_seen += 1;
                    println!(
                        "boss phase opener: message={} src_id={} skill_id={} target_id={} session_id={}",
                        msg_id, info.src_id, info.skill_id, info.target_id, info.session_id
                    );
                }
            }
        }
        31101 => {
            let hit = SkillHitInfo::decode(payload)?;
            if let Some(run) = watch.skill_cast.as_mut() {
                if hit.skill_id == 0 && run.buff_config.is_some() {
                    if let Some(dst) = hit.dsts.iter().find(|dst| dst.dst_id == watch.own_role) {
                        if dst.damage_type == 1 {
                            run.periodic_heal.get_or_insert(dst.damage);
                        } else {
                            run.periodic_damage.get_or_insert(dst.damage);
                            run.periodic_shield.get_or_insert(dst.sheild_damage);
                        }
                    }
                }
                if run.heal {
                    if let Some(heal) = hit.dsts.iter().find(|dst| dst.damage_type == 1) {
                        run.healed = Some(heal.damage);
                    }
                } else if run
                    .response
                    .as_ref()
                    .is_some_and(|response| response.session_id == hit.session_id)
                {
                    let targets = hit
                        .dsts
                        .iter()
                        .filter(|dst| dst.damage > 0 && dst.damage_type == 0)
                        .count() as u32;
                    if targets > 0 {
                        run.targets = targets;
                    }
                }
            }
            if let Some(dst) = hit.dsts.iter().find(|dst| {
                dst.dst_id == watch.own_role
                    && dst.damage_type == 0
                    && (dst.damage > 0 || dst.sheild_damage > 0)
            }) {
                if dst.damage > 0 {
                    watch.hits += 1;
                    watch.hit_damage = dst.damage;
                }
                if dst.sheild_damage > 0 {
                    watch.hit_shield = Some(dst.sheild_damage);
                }
            }
        }
        31104 => {
            let update = BuffUpdateNotify::decode(payload)?;
            if update.unit_id != watch.own_role {
                if let Some(expected) = expect_peer_buff {
                    if update.buffs.iter().any(|buff| buff.config_id == expected) {
                        watch.peer_buff = Some(expected);
                    }
                }
            }
            if let Some(run) = watch.use_item.as_mut() {
                if update.unit_id == watch.own_role && run.response.is_some() {
                    if let Some(buff) = update.buffs.first() {
                        run.buff_config = Some(buff.config_id);
                    }
                }
            }
            if let Some(run) = watch.skill_cast.as_mut() {
                if run.buff {
                    if run.hostile {
                        if update.unit_id != watch.own_role {
                            if let Some(buff) = update.buffs.first() {
                                run.monster_buff.get_or_insert(buff.config_id);
                            }
                        }
                    } else if let Some(buff) = update.buffs.first() {
                        run.buff_config = Some(buff.config_id);
                        run.buff_guid = Some(buff.buff_guid);
                    }
                }
            }
        }
        31113 => {
            let cooldowns = ro3_proto::romsg::SkillCdNotify::decode(payload)?;
            if let Some(run) = watch.skill_cast.as_mut() {
                if run.response.is_some() && run.cooldown.is_none() {
                    run.cooldown = cooldowns.infos.first().cloned();
                }
            }
        }
        31102 => {
            let reply = CastSkillRsp::decode(payload)?;
            let mut consumed = false;
            if let Some(run) = watch.skill_cast.as_mut() {
                if run.refusal_sent {
                    run.refusal = Some(reply.clone());
                    consumed = true;
                } else if run.started && run.response.is_none() {
                    run.response = Some(reply.clone());
                    consumed = true;
                }
            }
            if !consumed {
                if let Some(run) = watch.attack.as_mut() {
                    if reply.result == 0 {
                        run.accepted += 1;
                    } else {
                        run.last_error = Some(reply.result);
                    }
                }
            }
        }
        _ => {}
    }
    Ok(())
}

/// `stat:value,...` into the 31500 points map (stat 1 STR .. 6 LUK).
fn parse_stat_points(spec: &str) -> Result<HashMap<i32, i32>> {
    let mut points = HashMap::new();
    for part in spec.split(',').filter(|part| !part.trim().is_empty()) {
        let (stat, value) = part
            .split_once(':')
            .ok_or_else(|| anyhow!("stat `{part}` is not STAT:VALUE"))?;
        let stat: i32 = stat.trim().parse().context("stat id")?;
        let value: i32 = value.trim().parse().context("stat value")?;
        points.insert(stat, value);
    }
    if points.is_empty() {
        bail!("--allocate-stats needs at least one STAT:VALUE");
    }
    Ok(points)
}

fn random_bytes(len: usize) -> Vec<u8> {
    use rand::RngCore;
    let mut bytes = vec![0u8; len];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    use ro3_proto::romsg::MovementInfo;

    #[tokio::test]
    async fn plaintext_credentials_require_loopback_or_explicit_opt_in() {
        assert!(validate_http_base("http://203.0.113.7:5380", false)
            .await
            .is_err());
        let canonical = validate_http_base("http://203.0.113.7:5380", true)
            .await
            .unwrap();
        assert_eq!(canonical, "http://203.0.113.7:5380");
        let loopback = validate_http_base("http://localhost:5380", false)
            .await
            .unwrap();
        let (_, host, _) = parse_http_base(&loopback).unwrap();
        assert!(host.parse::<IpAddr>().unwrap().is_loopback());
        assert!(parse_http_base("http://localhost:5380/secret").is_err());
        assert!(parse_http_base("https://localhost:5380").is_err());
    }

    #[test]
    fn chunk_decoding_is_byte_safe_overflow_safe_and_bounded() {
        // Deliberately split inside UTF-8 sequences: decoding must operate on bytes.
        let wire = b"1\r\n\xe7\r\n2\r\n\x95\x8c\r\n4\r\n\xf0\x9f\x98\x80\r\n0\r\n\r\n";
        assert_eq!(
            String::from_utf8(decode_chunked(wire, 64).unwrap()).unwrap(),
            "界😀"
        );
        assert!(decode_chunked(b"ffffffffffffffff\r\n", 64).is_err());
        assert!(decode_chunked(b"5\r\nabcde\r\n0\r\n\r\n", 4).is_err());
        assert!(decode_chunked(b"3\r\nabcXX0\r\n\r\n", 64).is_err());
    }

    #[test]
    fn response_parser_caps_headers_and_total_size() {
        let mut response = format!(
            "HTTP/1.1 200 OK\r\nX-Test: {}\r\n\r\nok",
            "a".repeat(MAX_HTTP_HEADER_BYTES + 1)
        )
        .into_bytes();
        assert!(parse_http_response(&response).is_err());
        response.clear();
        response.extend_from_slice(b"HTTP/1.1 200 OK\r\nContent-Length: 99999999\r\n\r\n");
        assert!(parse_http_response(&response).is_err());
    }

    #[tokio::test]
    async fn queued_micro_pushes_have_a_hard_bound() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let accept = tokio::spawn(async move { listener.accept().await.unwrap() });
        let mut wire = Wire::connect(&address.to_string(), Duration::from_secs(1))
            .await
            .unwrap();
        let (_server, _) = accept.await.unwrap();
        for index in 0..(MAX_QUEUED_MICRO_PUSHES + 10) {
            wire.queue_micro_push(MicroPush {
                service: format!("service-{index}"),
                method: "push".into(),
                params: Value::Nil,
            });
        }
        assert_eq!(wire.micro_pushes.len(), MAX_QUEUED_MICRO_PUSHES);
        assert_eq!(wire.micro_pushes.front().unwrap().service, "service-10");
    }

    #[tokio::test(start_paused = true)]
    async fn wait_after_item_use_honors_flag_without_strengthening() {
        let run = UseRun {
            entry: 604,
            count: 1,
            destination: Some(20222),
            choice: HashMap::new(),
            switched: true,
            loaded: true,
            guid: 1,
            stack_before: 1,
            sent: true,
            response: Some(ItemUseResp::default()),
            reward: None,
            reward_notices: 0,
            bag_after_reply: false,
            reward_after_bag: false,
            base_after_reward: false,
            expect_reward: false,
            synced: true,
            buff_config: None,
            expect_buff: None,
        };
        let start = tokio::time::Instant::now();
        wait_for_completed_item_use(Some(&run), 6).await;
        assert_eq!(start.elapsed(), Duration::from_secs(6));
    }

    #[tokio::test(start_paused = true)]
    async fn wait_after_item_use_requires_a_complete_use() {
        let start = tokio::time::Instant::now();
        wait_for_completed_item_use(None, 6).await;
        assert_eq!(start.elapsed(), Duration::ZERO);
        let run = UseRun {
            entry: 604,
            count: 1,
            destination: None,
            choice: HashMap::new(),
            switched: false,
            loaded: false,
            guid: 1,
            stack_before: 1,
            sent: true,
            response: Some(ItemUseResp::default()),
            reward: None,
            reward_notices: 0,
            bag_after_reply: false,
            reward_after_bag: false,
            base_after_reward: false,
            expect_reward: false,
            synced: false,
            buff_config: None,
            expect_buff: None,
        };
        wait_for_completed_item_use(Some(&run), 6).await;
        assert_eq!(start.elapsed(), Duration::ZERO);
    }

    fn target() -> Target {
        Target {
            name: Some("Peer".into()),
            template: None,
            label: "peer",
        }
    }

    fn entity(uuid: u64, name: &str) -> EntityBase {
        EntityBase {
            uuid,
            name: name.into(),
            entity_type: 2,
            ..Default::default()
        }
    }

    fn leave(watch: &mut Watch, uids: &[u64], forbid: bool) -> Result<()> {
        observe_push(
            31037,
            &AoIViewChangeData {
                leave_aoi: uids.to_vec(),
                ..Default::default()
            }
            .encode_to_vec(),
            Some(&target()),
            None,
            watch,
            forbid,
        )
    }

    #[test]
    fn chase_walk_before_template_mapping_is_counted_when_entity_arrives() {
        let mut watch = Watch {
            expect_chase: Some(150002),
            ..Default::default()
        };
        let movement = MovementChangeNtf {
            uid: 42,
            movement_info: Some(MovementInfo {
                move_type: MovementType::MoveTypeWalk as i32,
                ..Default::default()
            }),
            ..Default::default()
        };
        observe_push(
            31081,
            &movement.encode_to_vec(),
            None,
            None,
            &mut watch,
            false,
        )
        .unwrap();
        assert_eq!(watch.chases, 0);
        assert_eq!(watch.unclassified_walks, [42]);
        let view = AoIViewChangeData {
            bases: vec![EntityBase {
                uuid: 42,
                entity_type: 1,
                entity_template_id: 150002,
                ..Default::default()
            }],
            ..Default::default()
        };
        observe_push(31037, &view.encode_to_vec(), None, None, &mut watch, false).unwrap();
        assert_eq!(watch.chases, 1);
        assert!(watch.unclassified_walks.is_empty());
    }

    #[test]
    fn unrelated_leave_is_ignored() {
        let mut watch = Watch::default();
        observe_watched_entity(Some(&target()), &entity(20, "Peer"), &mut watch, true).unwrap();
        leave(&mut watch, &[21], true).unwrap();
        assert!(watch.seen);
        assert_eq!(watch.watched_entity, Some(20));
    }

    #[test]
    fn watched_leave_is_rejected_and_clears_enter_state() {
        let mut watch = Watch::default();
        observe_watched_entity(Some(&target()), &entity(20, "Peer"), &mut watch, true).unwrap();
        assert!(leave(&mut watch, &[21, 20], true).is_err());
        assert!(!watch.seen);
        assert_eq!(watch.watched_entity, None);
    }

    #[test]
    fn watched_second_enter_is_rejected() {
        let mut watch = Watch::default();
        observe_watched_entity(Some(&target()), &entity(20, "Peer"), &mut watch, true).unwrap();
        assert!(
            observe_watched_entity(Some(&target()), &entity(20, "Peer"), &mut watch, true).is_err()
        );
    }

    #[test]
    fn reentry_after_legitimate_leave_is_tracked_by_stable_identity() {
        let mut watch = Watch::default();
        observe_watched_entity(Some(&target()), &entity(20, "Peer"), &mut watch, false).unwrap();
        leave(&mut watch, &[20], false).unwrap();
        assert!(!watch.seen);
        assert_eq!(watch.watched_entity, None);
        observe_watched_entity(Some(&target()), &entity(22, "Peer"), &mut watch, true).unwrap();
        assert!(watch.seen);
        assert_eq!(watch.watched_entity, Some(22));
        leave(&mut watch, &[20], true).unwrap();
        assert!(watch.seen);
    }

    #[test]
    fn template_matching_uses_entity_type() {
        let target = Target {
            name: None,
            template: Some(150001),
            label: "monster",
        };
        let mut watch = Watch::default();
        let mut wrong_kind = entity(30, "Monster");
        wrong_kind.entity_template_id = 150001;
        assert!(!observe_watched_entity(Some(&target), &wrong_kind, &mut watch, true).unwrap());
        let mut monster = wrong_kind;
        monster.entity_type = 1;
        assert!(observe_watched_entity(Some(&target), &monster, &mut watch, true).unwrap());
        assert_eq!(watch.watched_entity, Some(30));
    }
}

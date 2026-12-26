//! `romsg` message ids used by the login/role flow (`NW_Helper_PBDefine`).

pub const IM_USER_SIG: u32 = 77001;
pub const JOIN_CHAT_CHANNEL: u32 = 77002;
pub const VOICE_CAPABILITY: u32 = 77017;
pub const VOICE_UPLOAD: u32 = 77018;
pub const VOICE_FETCH: u32 = 77019;
pub const CHAT_TUNNEL_UP: u32 = 77010;
pub const CHAT_TUNNEL_DOWN: u32 = 77011;
pub const HEARTBEAT: u32 = 1;
pub const LOGIN_ROLE_CREATE: u32 = 1006;
pub const LOGIN_ROLE_SELECT: u32 = 1007;
pub const UPLOAD_CLIENT_SDK_INFO: u32 = 1019;
pub const LOGOUT: u32 = 1036;
pub const LOGIN_RECONNECT: u32 = 1011;
pub const PLAYER_ASSET: u32 = 1023;
pub const PRE_SWITCH_ROLE: u32 = 1037;
pub const CLIENT_ENTER_MAIN_UI: u32 = 1038;
pub const AUTO_SYNC_SETTINGS: u32 = 5061;
/// The bag sync (`DBItemsInfo`: every bag pack, its items and their sort order).
pub const ITEMS: u32 = 5009;
/// Arrange one bag pack (`ArrangeItemReq`/`ArrangeItemRes`).
pub const SORT_BAG: u32 = 31301;
/// Use one item from a stack (`ItemUseReq`/`ItemUseResp`).
pub const USE_ITEM: u32 = 31323;
/// The item and shared-group cooldown notice (`ItemsCDNotify`).
pub const ITEMS_CD_NOTIFY: u32 = 31325;
pub const SKILL_CD_NOTIFY: u32 = 31113;
/// Combine materials into items (`ItemCombineReq`/`ItemCombineResp`).
pub const COMBINE_ITEM: u32 = 31326;
/// Dismantle bag instances into configured returns (`ItemDecomposeReq`/`Resp`).
pub const DECOMPOSE_ITEM: u32 = 31327;
/// Set decompose protection on an owned item instance (`ItemLockDecomposeReq`/`Resp`).
pub const ITEM_LOCK_DECOMPOSE: u32 = 31329;
/// Replace one auto-decompose tab's saved filters (`ItemAutoDecomposeSettingReq`/`Resp`).
pub const AUTO_DECOMPOSE_SETTING: u32 = 31328;
/// Automatic decompose results (`ItemAutoDecomposeTipsNtf`).
pub const AUTO_DECOMPOSE_NOTICE: u32 = 31330;
/// Appraise equipment instances (`EquipAppraiseReq`/`Resp`).
pub const APPRAISE_EQUIP: u32 = 31401;
/// The equipped items and their grids (`DBEquipInfo`).
pub const EQUIP_INFO: u32 = 5007;
/// Equip or unequip one item (`EquipItemOprReq`/`EquipItemOprResp`).
pub const EQUIP_OPR: u32 = 31400;
/// Strengthen or refine one equipment grid (`EquipmentService`).
pub const STRENGTHEN_EQUIP: u32 = 31404;
pub const REFINE_EQUIP: u32 = 31405;
/// Craft one unappraised equipment instance from a rank/subtype recipe.
pub const CRAFT_EQUIP: u32 = 31409;
/// Switch the saved equipment set (31413) or rename one (31414).
pub const SWITCH_EQUIP_PLAN: u32 = 31413;
pub const CHANGE_EQUIP_PLAN_NAME: u32 = 31414;
/// Saved equipment-card layouts (`CardService`).
pub const STORAGE_HOLE_SYNC: u32 = 5026;
pub const SWITCH_CARD_PLAN: u32 = 31411;
pub const CHANGE_CARD_PLAN_NAME: u32 = 31412;
/// Insert into or remove from an equipment card socket (`CardService`).
pub const INSERT_CARD: u32 = 31406;
pub const REMOVE_CARD: u32 = 31407;
pub const TRANSFER_CARD: u32 = 31408;
/// Install one scroll on a bag or worn equipment instance (`EnchantService`).
pub const ENCHANT_EQUIP: u32 = 31415;
/// Full/incremental `RoleBaseInfo` sync (level, EXP, job level).
pub const ROLE_BASE_INFO: u32 = 5066;
/// Stat-plan sync (`BaseAttrInfo`: every plan and the free/used points).
pub const BASE_ATTR: u32 = 5067;
/// Open client functions (`FunctionOpenInfoIncrement`).
pub const FUNCTION_OPEN: u32 = 5056;
/// Player power change and package publications.
pub const POWER_CHANGE: u32 = 31502;
pub const POWER_PACKAGE: u32 = 31503;
pub const REVIVE_INFO: u32 = 30112;
pub const SCENE_LOADED: u32 = 30005;
pub const CHANGE_VIEW_CFG: u32 = 30007;
pub const ENTITY_SELF: u32 = 31005;
pub const ONE_PROPERTY_CHANGE: u32 = 31008;
pub const REVIVE: u32 = 31013;
pub const ENTITY_FACE_TO_ALL: u32 = 31014;
pub const CHANGE_FACE: u32 = 31020;
pub const LIFE_STATUS: u32 = 31024;
pub const SYNC_AOI_VIEW: u32 = 31037;
pub const AOI_ATTR_CHANGE: u32 = 31048;
pub const ENTITY_BASE_CHANGE: u32 = 31049;
pub const PENDANT_UPDATE: u32 = 31015;
pub const SELF_INFO_END_FRAME_NOTIFY: u32 = 31053;
pub const NAME_BOARDS: u32 = 31045;
pub const MOVEMENT_CHANGE: u32 = 31081;
pub const WALK: u32 = 31082;
pub const USE_IN_SKILL: u32 = 31100;
pub const SKILL_HIT: u32 = 31101;
pub const SKILL_START_MOVE: u32 = 31112;
pub const SKILL_EFFECT_DISPLAY_NOTIFY: u32 = 31119;
/// A player's cast request and the server's `CastSkillRsp` reply.
pub const USE_SKILL: u32 = 31102;
/// Skill plans, learned levels, points and the six-slot bar.
pub const SKILL_DATA_SYNC: u32 = 5025;
pub const SKILL_PLAN_UPDATE: u32 = 31151;
pub const SKILL_SWITCH_PLAN: u32 = 31152;
pub const SKILL_LOAD: u32 = 31153;
pub const SKILL_RESET_PLAN: u32 = 31156;
pub const DUNGEON_RESET: u32 = 30124;
pub const SKILL_RENAME_PLAN: u32 = 31157;
pub const SKILL_QUEUE_UPDATE: u32 = 31159;
pub const SKILL_SWITCH_GENRE: u32 = 31160;
/// Multi-dungeon menu progress and role preferences.
pub const DUNGEON_SYNC: u32 = 5062;
pub const DUNGEON_CLAIM_FIRST_PASS: u32 = 82587;
pub const DUNGEON_ENTER: u32 = 30400;
pub const DUNGEON_BASE_INFO: u32 = 30401;
pub const DUNGEON_LEAVE: u32 = 30402;
pub const DUNGEON_RESULT: u32 = 30403;
pub const DUNGEON_EVENT: u32 = 30404;
pub const DUNGEON_CLIENT_EVENT: u32 = 30106;
pub const DUNGEON_PLOT_ENDED: u32 = 84011;
pub const DUNGEON_PLOT_ENDED_ALT: u32 = 84012;
pub const DUNGEON_MATCH_START: u32 = 82681;
pub const DUNGEON_MATCH_CANCEL: u32 = 82682;
pub const DUNGEON_MATCH_READY: u32 = 82637;
pub const DUNGEON_MATCH_READY_NOTIFY: u32 = 82636;
pub const DUNGEON_MATCH_REMINDER: u32 = 82634;
pub const DUNGEON_MATCH_REMINDER_NOTIFY: u32 = 82635;
pub const DUNGEON_MATCH_START_NOTIFY: u32 = 82638;
pub const DUNGEON_MATCH_CANCEL_NOTIFY: u32 = 82639;
pub const DUNGEON_MATCH_FAIL_NOTIFY: u32 = 82643;
/// Guild membership and roster synchronization.
pub const GUILD_SYNC: u32 = 5047;
pub const GUILD_CREATE: u32 = 32210;
pub const GUILD_RECOMMEND: u32 = 32211;
pub const GUILD_HELPER_LIST: u32 = 32212;
pub const GUILD_FULL: u32 = 32213;
pub const GUILD_MEMBER_CHANGE: u32 = 32214;
pub const GUILD_CANCEL_CREATE: u32 = 32215;
pub const GUILD_HELPER_RESPOND: u32 = 32220;
pub const GUILD_HELPER_LEAVE: u32 = 32221;
pub const GUILD_HELPER_CHANGE: u32 = 32222;
pub const GUILD_APPLY: u32 = 32223;
pub const GUILD_APPLY_OPE: u32 = 32224;
pub const GUILD_APPLY_CHANGE: u32 = 32225;
pub const GUILD_EDIT: u32 = 32230;
pub const GUILD_BASE_CHANGE: u32 = 32231;
pub const GUILD_CHANGE_OFFICIAL: u32 = 32232;
pub const GUILD_NEWS: u32 = 32226;
pub const GUILD_NEWS_NOTIFY: u32 = 32227;
pub const GUILD_EVENT: u32 = 32228;
pub const GUILD_EVENT_NOTIFY: u32 = 32229;
pub const GUILD_HELPER_PULL: u32 = 32292;
pub const GUILD_HELPER_DECIDE: u32 = 32293;
pub const GUILD_HELPER_INVITE: u32 = 32294;
pub const GUILD_HELPER_INVITE_OPE: u32 = 32295;
pub const GUILD_HELPER_INVITE_NOTIFY: u32 = 32310;
pub const GUILD_HELPER_REDOT: u32 = 32320;
pub const GUILD_RECRUIT: u32 = 32257;
pub const GUILD_RECOMMEND_PLAYERS: u32 = 82211;
pub const GUILD_TECH_QUERY: u32 = 32304;
pub const GUILD_TECH_OPERATE: u32 = 32305;
pub const GUILD_BUILD_UPGRADE: u32 = 32242;
pub const GUILD_LEAGUE_MGR: u32 = 30410;
pub const GUILD_LEAGUE_INFO: u32 = 30411;
pub const GUILD_LEAGUE_GROUP: u32 = 30412;
pub const GUILD_LEAGUE_RESULT: u32 = 30414;
pub const GUILD_ENTER_HOME: u32 = 32256;
pub const GUILD_CONVENE: u32 = 32297;
pub const GUILD_CONVENE_NOTIFY: u32 = 32298;
pub const GUILD_CONFIRM_CONVENE: u32 = 32299;
pub const GUILD_BROAD_EMAIL: u32 = 32241;
/// Territory war read-only map, stage and guild projections.
pub const TERRITORY_MAP_QUERY: u32 = 83001;
pub const TERRITORY_MAP_NOTIFY: u32 = 83002;
pub const TERRITORY_GUILD_NOTIFY: u32 = 83003;
pub const TERRITORY_GUILD_QUERY: u32 = 83008;
pub const TERRITORY_AUCTION_BID_LEGACY: u32 = 83010;
pub const TERRITORY_AUCTION_QUERY_LEGACY: u32 = 83011;
pub const TERRITORY_STAGE_QUERY: u32 = 83012;
pub const TERRITORY_STAGE_NOTIFY: u32 = 83013;
pub const TERRITORY_QUEUE_NOTIFY: u32 = 83020;
pub const TERRITORY_QUEUE_ENTER_NOTIFY: u32 = 83021;
pub const TERRITORY_QUEUE_CANCEL: u32 = 83022;
pub const TERRITORY_QUEUE_AREA: u32 = 83023;
pub const TERRITORY_RESULT_NOTIFY: u32 = 83015;
pub const TERRITORY_AUCTION_BID: u32 = 84031;
pub const TERRITORY_AUCTION_QUERY: u32 = 84032;
pub const TERRITORY_AUTO_BID_SET: u32 = 84033;
pub const TERRITORY_AUTO_BID_CANCEL: u32 = 84034;
pub const TERRITORY_AUTO_BID_QUERY: u32 = 84035;
pub const TERRITORY_AUTO_BID_NOTIFY: u32 = 84036;
pub const TERRITORY_AUCTION_RANK_NOTIFY: u32 = 84037;
pub const COMMON_ERROR: u32 = 2;
pub const GUILD_KICK: u32 = 32233;
pub const GUILD_LEAVE: u32 = 32234;
pub const GUILD_INVITE: u32 = 32237;
pub const GUILD_INVITE_NOTIFY: u32 = 32238;
pub const GUILD_INVITE_ACK: u32 = 32239;
pub const DUNGEON_SET_JOB_POSITION: u32 = 82590;
pub const DUNGEON_SET_GUIDE: u32 = 82592;
/// A buff placed, refreshed or piling up (`BuffUpdateNotify`).
pub const BUFF_UPDATE: u32 = 31104;
/// Buffs that ran out or were removed (`BuffRemoveNotify`).
pub const BUFF_REMOVE: u32 = 31105;
pub const USE_IN_SKILL_HIGH: u32 = 31106;
/// A cast ended by a control state (`SkillEndNotify`).
pub const SKILL_END: u32 = 31103;
/// Drop one hand-removable buff (`ClientRemoveBuffReq`/`ClientRemoveBuffRsp`).
pub const REMOVE_BUFF: u32 = 31332;
pub const TEAM_CREATE: u32 = 42000;
pub const TEAM_LEAVE: u32 = 42001;
pub const TEAM_INVITE: u32 = 42004;
pub const TEAM_NOTIFY_INVITEE: u32 = 42005;
pub const TEAM_INVITEE_RESP: u32 = 42006;
pub const TEAM_OPERATE: u32 = 42007;
pub const TEAM_OPERATE_BROADCAST: u32 = 42008;
pub const TEAM_SETFLAG: u32 = 42015;
pub const TEAM_NEW_MEMBER: u32 = 42026;
pub const TEAM_BROADCAST_LEAVE: u32 = 42037;
pub const TEAM_ALL: u32 = 42048;
pub const TEAM_MEMBER_UPDATE: u32 = 42050;
pub const TEAM_MEMBER_BATTLE_UPDATE: u32 = 42051;
/// Stat allocation and reset (`AllocateAttrPointReq`/`ResetAttrPointReq`).
pub const ALLOCATE_ATTR_POINT: u32 = 31500;
pub const RESET_ATTR_POINT: u32 = 31501;
/// Switch the active stat plan and rename a plan (`CharacterService.ChangeStatPlan`/
/// `RenameStatPlan`).
pub const CHANGE_STAT_PLAN: u32 = 31504;
pub const RENAME_STAT_PLAN: u32 = 31505;
/// Direct-parent job advancement (`PlayerTransformJobReq`/`PlayerTransformJobResp`).
pub const TRANSFORM_JOB: u32 = 31176;
/// Card level/star upgrades (`CardLevelUpReq`/`CardStarUpReq`).
pub const CARD_LEVEL_UP: u32 = 31461;
pub const CARD_STAR_UP: u32 = 31462;
/// Claim system-mail attachments (`ClaimMailReq`/`ClaimMailRsp`).
pub const CLAIM_MAIL: u32 = 31602;
/// Basic MVP brief/death/result notifications.
pub const MVP_BRIEF_INFO: u32 = 43009;
pub const MVP_AWARD_NUM: u32 = 43011;
pub const MVP_DEAD_NOTIFY: u32 = 43013;
pub const MVP_RESULT_NOTIFY: u32 = 43014;
/// Season talent sync, upgrade, plan switch and rename.
pub const SEASON_TALENT_SYNC: u32 = 5050;
pub const SEASON_TALENT_UPGRADE: u32 = 83550;
pub const SEASON_TALENT_SET_PLAN: u32 = 83552;
pub const SEASON_TALENT_RENAME_PLAN: u32 = 83553;
/// New-activity sync/list/seven-day claim.
pub const NEW_ACTIVITY_SYNC: u32 = 5013;
pub const GET_ACTIVITY_LIST: u32 = 82951;
pub const GET_ACTIVITY_REWARD: u32 = 82975;
pub const COMMON_ACTIVITY: u32 = 82976;
/// Daily activity, stage rewards and growth-class rank rewards.
pub const DAILY_ACTIVITY_SYNC: u32 = 5004;
pub const STAGE_REWARD_SYNC: u32 = 5059;
pub const GROWTH_CLASS_SYNC: u32 = 5045;
pub const STAGE_REWARD_GAIN: u32 = 31178;
pub const GROWTH_CLASS_REWARD: u32 = 33830;
/// `MsgId.ApiError`: a request refused without its own reply message.
pub const API_ERROR: u32 = 99999;
/// The kill/EXP float notice (`CharacterService.GetRewardNotify`).
pub const GET_REWARD: u32 = 31322;
pub const SWITCH_SCENE_LINE: u32 = 70010;
pub const SAVE_SETTING: u32 = 39000;
pub const NPC_INTERACTION: u32 = crate::npc::INTERACTION;
pub const ERROR_PET_ALREADY_ASSIGNED: i32 = 585;
pub const ERROR_PET_NO_CONFIG: i32 = 586;
pub const ERROR_PET_SETUP_SLOT: i32 = 587;
pub const QUERY_CURRENT_NPC: u32 = crate::npc::QUERY_CURRENT_NPC;
pub const SHOP_SYNC: u32 = crate::shop::SHOP_SYNC;
pub const BUY_COMMODITY: u32 = crate::shop::BUY_COMMODITY;
pub const BATCH_BUY_COMMODITY: u32 = crate::shop::BATCH_BUY_COMMODITY;
/// Currency redemption (`ItemExchangeReq`/`ItemExchangeResp`).
pub const ITEM_EXCHANGE: u32 = crate::shop::ITEM_EXCHANGE;

//! Game message routes: one owner per message id, and the stage a message needs.
//!
//! Mirrors `server/Game/Messaging/MessageRoutes.cs`: routes are declared once at
//! startup, a duplicate id is an error, and every id not declared early requires a role in
//! the world. The admission mode is carried with the route for the ownership model that
//! follows; the world loop does not reserve work yet.

use std::collections::{HashMap, HashSet};

/// How far a game connection has come. `Connected` is the attached account before the role
/// screen (the client may already create and select roles there).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SessionStage {
    Connected,
    RoleScreen,
    World,
}

/// How a message is admitted before its handler runs (upstream `RouteAdmission`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteAdmission {
    /// Takes the realm reservation.
    Default,
    /// Changes only the sender's role.
    Role,
    /// Changes only the sender's account (role creation on the role screen).
    Account,
    /// Reserves exactly what it changes itself.
    Economic,
    /// Continues work another operation already owns (scene load, logout, heartbeat).
    Runtime,
}

/// One routed message id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RouteSpec {
    pub id: u32,
    pub owner: &'static str,
    pub admission: RouteAdmission,
}

/// The route table, built once at loop start.
#[derive(Debug, Default)]
pub struct MessageRoutes {
    exact: HashMap<u32, RouteSpec>,
    early: HashMap<u32, SessionStage>,
    /// Account-screen handshakes are not world messages; accepting them again after
    /// role selection would replay account-stage work against a live role.
    role_screen_only: HashSet<u32>,
}

impl MessageRoutes {
    pub fn new() -> Self {
        Self::default()
    }

    /// Declares a message the client may send from `stage` on.
    pub fn allow_from(&mut self, stage: SessionStage, id: u32) {
        self.early
            .entry(id)
            .and_modify(|current| {
                if stage < *current {
                    *current = stage;
                }
            })
            .or_insert(stage);
    }

    /// Declares an account-screen message that must not be replayed in the world.
    pub fn allow_role_screen_only(&mut self, id: u32) {
        self.allow_from(SessionStage::RoleScreen, id);
        self.role_screen_only.insert(id);
    }

    /// Maps a message id to its owner. A duplicate id is refused.
    pub fn map(
        &mut self,
        id: u32,
        owner: &'static str,
        admission: RouteAdmission,
    ) -> Result<(), String> {
        if let Some(existing) = self.exact.get(&id) {
            return Err(format!(
                "message {id} is routed twice ({} and {owner})",
                existing.owner
            ));
        }
        self.exact.insert(
            id,
            RouteSpec {
                id,
                owner,
                admission,
            },
        );
        Ok(())
    }

    /// The earliest stage that accepts a message: the lowest it is declared for, else the world.
    pub fn required_stage(&self, id: u32) -> SessionStage {
        self.early.get(&id).copied().unwrap_or(SessionStage::World)
    }

    pub fn accepts(&self, stage: SessionStage, id: u32) -> bool {
        stage >= self.required_stage(id)
            && !(stage == SessionStage::World && self.role_screen_only.contains(&id))
    }

    pub fn message_ids(&self) -> impl Iterator<Item = u32> + '_ {
        self.exact.keys().copied()
    }

    pub fn route(&self, id: u32) -> Option<&RouteSpec> {
        self.exact.get(&id)
    }

    pub fn admission(&self, id: u32) -> RouteAdmission {
        self.route(id)
            .map(|route| route.admission)
            .unwrap_or(RouteAdmission::Default)
    }

    pub fn owner(&self, id: u32) -> &'static str {
        self.route(id)
            .map(|route| route.owner)
            .unwrap_or("unrouted")
    }

    pub fn len(&self) -> usize {
        self.exact.len()
    }

    pub fn is_empty(&self) -> bool {
        self.exact.is_empty()
    }
}

/// The messages this port currently handles, with their upstream owners where one exists.
pub fn core_routes() -> Result<MessageRoutes, String> {
    use super::msg_id;
    use RouteAdmission::*;
    let mut routes = MessageRoutes::new();
    // NW_NetworkManager pings as soon as it connects, before the account signs in.
    routes.allow_from(SessionStage::Connected, msg_id::HEARTBEAT);
    // LC_LoginManager on the role screen. These account-stage handshakes must not
    // be accepted again after the role has entered the world.
    for id in [
        msg_id::LOGIN_ROLE_CREATE,
        msg_id::LOGIN_ROLE_SELECT,
        msg_id::UPLOAD_CLIENT_SDK_INFO,
    ] {
        routes.allow_role_screen_only(id);
    }
    // Logout is valid both before and after role selection.
    routes.allow_from(SessionStage::RoleScreen, msg_id::LOGOUT);

    routes.map(msg_id::HEARTBEAT, "core/daily", Runtime)?;
    routes.map(msg_id::LOGIN_ROLE_CREATE, "core/handler", Account)?;
    routes.map(msg_id::LOGIN_ROLE_SELECT, "core/handler", Runtime)?;
    routes.map(msg_id::UPLOAD_CLIENT_SDK_INFO, "core/handler", Runtime)?;
    routes.map(msg_id::LOGOUT, "core/handover", Runtime)?;
    routes.map(msg_id::PRE_SWITCH_ROLE, "core/handler", Runtime)?;
    routes.map(msg_id::CLIENT_ENTER_MAIN_UI, "core/handler", Role)?;
    routes.map(msg_id::PLAYER_ASSET, "core/assets", Role)?;
    routes.map(msg_id::AUTO_SYNC_SETTINGS, "core/handler", Role)?;
    routes.map(msg_id::SAVE_SETTING, "core/handler", Role)?;
    routes.map(msg_id::SCENE_LOADED, "core/scene", Runtime)?;
    routes.map(msg_id::CHANGE_VIEW_CFG, "core/view", Role)?;
    routes.map(msg_id::NPC_INTERACTION, "npc/interaction", Role)?;
    routes.map(msg_id::DUNGEON_ENTER, "dungeon/enter", Role)?;
    routes.map(msg_id::DUNGEON_LEAVE, "dungeon/leave", Role)?;
    routes.map(super::rift::CONFIRM_READY, "rift/ready-confirm", Role)?;
    routes.map(super::rift::REMIND, "rift/ready-remind", Role)?;
    routes.map(super::guild_challenge::SYNC, "guild-challenge/sync", Role)?;
    routes.map(super::guild_challenge::INFO, "guild-challenge/info", Role)?;
    routes.map(super::guild_challenge::OPEN, "guild-challenge/open", Role)?;
    routes.map(super::guild_challenge::CALL, "guild-challenge/call", Role)?;
    for id in [
        super::guild_challenge_auction::QUERY,
        super::guild_challenge_auction::BID,
        super::guild_challenge_auction::SELF,
        super::guild_challenge_auction::QUERY_BONUS,
        super::guild_challenge_auction::GET_BONUS,
        super::guild_challenge_auction::GET,
        super::guild_challenge_auction::COUNT,
        super::guild_challenge_auction::HISTORY,
        super::guild_challenge_auction::CANCEL,
        super::guild_challenge_auction::QUIT,
        super::guild_challenge_auction::BATCH_BID,
        super::guild_challenge_auction::BATCH_CANCEL,
        super::guild_challenge_auction::RESUME,
        super::guild_challenge_auction::PRESTACK,
    ] {
        routes.map(id, "guild-challenge/auction", Economic)?;
    }
    routes.map(super::life_forge::SWITCH, "life/switch", Role)?;
    routes.map(super::life_forge::START_FORGE, "life/forge", Role)?;
    routes.map(super::life_forge::STUDY_RECIPE, "life/recipe", Role)?;
    routes.map(super::life_forge::STUDY_COLLECTION, "life/collection", Role)?;
    routes.map(super::life_forge::STUDY_DROP, "life/collection-drop", Role)?;
    routes.map(super::life_forge::CHECK_COLLECT, "life/check-collect", Role)?;
    routes.map(super::life_forge::FORGE_TIME, "life/forge-time", Role)?;
    routes.map(super::life_forge::HEALTH_ALL, "life/health", Role)?;
    routes.map(super::life_forge::HEALTH_ONE, "life/health", Role)?;
    routes.map(super::life_titles::CHOOSE_TITLE, "life/title-choose", Role)?;
    routes.map(
        super::life_titles::REFRESH_TITLE,
        "life/title-refresh",
        Role,
    )?;
    routes.map(
        super::life_titles::UPGRADE_TITLE,
        "life/title-upgrade",
        Role,
    )?;
    routes.map(
        super::life_titles::CHOOSE_TITLE_EX,
        "life/title-choose-ex",
        Role,
    )?;
    routes.map(
        super::life_titles::REFRESH_TITLE_EX,
        "life/title-refresh-ex",
        Role,
    )?;
    routes.map(super::gathering::MINIGAME, "life/minigame", Role)?;
    routes.map(super::rift::ROUND_INFO, "rift/onepiece-info", Role)?;
    routes.map(msg_id::QUERY_CURRENT_NPC, "npc/query", Role)?;
    routes.map(super::tasks::TASK_ACCEPT, "tasks/accept", Role)?;
    routes.map(super::tasks::TASK_GIVE_UP, "tasks/give-up", Role)?;
    routes.map(super::tasks::TASK_RESET, "tasks/reset", Role)?;
    routes.map(super::tasks::TASK_DELIVERY, "tasks/delivery", Role)?;
    routes.map(super::tasks::TASK_FOLLOW, "tasks/follow", Role)?;
    routes.map(super::tasks::CLIENT_NPC_INTERACT, "tasks/dialog", Role)?;
    routes.map(super::tasks::TASK_NPC_CHAT, "tasks/npc-chat", Role)?;
    routes.map(
        super::tasks::TASK_SELECT_BRANCH,
        "tasks/select-branch",
        Role,
    )?;
    routes.map(super::tasks::CLIENT_ENTER_AREA, "tasks/enter-area", Role)?;
    routes.map(
        super::tasks::TRIGGER_TASK_EVENT,
        "tasks/trigger-event",
        Role,
    )?;
    routes.map(
        super::tasks::TASK_TRACK_TELEPORT,
        "tasks/track-teleport",
        Economic,
    )?;
    routes.map(super::tasks::FINISH_PYD_TASK, "tasks/finish-pyd", Role)?;
    routes.map(
        super::msg_id::DUNGEON_CLAIM_FIRST_PASS,
        "dungeon/first-pass",
        Economic,
    )?;
    for message in [
        super::dungeon_specials::TOWER_INFO,
        super::dungeon_specials::TOWER_SET_PETS,
        super::dungeon_specials::TOWER_START,
        super::dungeon_specials::TOWER_FIRST_PASS,
        super::dungeon_specials::TOWER_CLAIM_FIRST_PASS,
        super::dungeon_specials::VALHALLA_CHALLENGE,
        super::dungeon_specials::VALHALLA_PRAY,
        super::dungeon_specials::TRAINING_MODE,
        super::dungeon_specials::TRAINING_EXIT,
        super::dungeon_specials::TRAINING_UPDATE,
        super::dungeon_specials::TRAINING_RECONNECT,
        super::dungeon_specials::TRAINING_CHALLENGE_RECONNECT,
        super::dungeon_specials::TRAINING_RESET,
        super::dungeon_specials::TRAINING_AIM_AWARD,
        super::dungeon_specials::REALM_HALL_OF_FAME,
        super::dungeon_specials::REALM_MARK_BLESSINGS,
        super::dungeon_specials::REALM_CLAIM_HONOR,
        super::dungeon_specials::REALM_START_BATTLE,
    ] {
        routes.map(message, "dungeon/specials", Role)?;
    }
    routes.map(msg_id::BUY_COMMODITY, "shop/buy", Role)?;
    routes.map(msg_id::BATCH_BUY_COMMODITY, "shop/batch", Role)?;
    routes.map(super::shop::ITEM_EXCHANGE, "shop/exchange", Role)?;
    routes.map(msg_id::CHANGE_FACE, "core/face", Role)?;
    routes.map(msg_id::WALK, "core/handler", Role)?;
    // A revive on an ordinary map changes only this role (HP/SP and a move in its own map),
    // but battle modes reserve the realm for it (`WorldMessages.ReliveAsync`).
    routes.map(msg_id::REVIVE, "territory", Economic)?;
    routes.map(msg_id::USE_SKILL, "combat/cast", Role)?;
    routes.map(msg_id::SKILL_PLAN_UPDATE, "skills/plan-update", Role)?;
    routes.map(msg_id::SKILL_SWITCH_PLAN, "skills/switch-plan", Role)?;
    routes.map(msg_id::SKILL_LOAD, "skills/load", Role)?;
    routes.map(msg_id::SKILL_RESET_PLAN, "skills/reset-plan", Role)?;
    routes.map(msg_id::SKILL_RENAME_PLAN, "skills/rename-plan", Role)?;
    routes.map(msg_id::SKILL_QUEUE_UPDATE, "skills/queue-update", Role)?;
    routes.map(msg_id::SKILL_SWITCH_GENRE, "skills/switch-genre", Role)?;
    routes.map(msg_id::ALLOCATE_ATTR_POINT, "character/stats", Role)?;
    routes.map(msg_id::RESET_ATTR_POINT, "character/stats", Role)?;
    routes.map(msg_id::CHANGE_STAT_PLAN, "character/stats", Role)?;
    routes.map(msg_id::RENAME_STAT_PLAN, "character/stats", Role)?;
    routes.map(msg_id::TRANSFORM_JOB, "character/jobs", Role)?;
    routes.map(msg_id::CARD_LEVEL_UP, "character/cards", Role)?;
    routes.map(msg_id::CARD_STAR_UP, "character/cards", Role)?;
    routes.map(msg_id::CLAIM_MAIL, "social/mail", Economic)?;
    routes.map(msg_id::MVP_BRIEF_INFO, "activities/mvp", Role)?;
    routes.map(msg_id::MVP_AWARD_NUM, "activities/mvp", Role)?;
    for message in [
        super::wild_afk::INFO,
        super::wild_afk::SAVE_CHARGE,
        super::wild_afk::COLLECTION,
        super::wild_afk::OFFLINE_REWARD,
        super::wild_afk::MAGNIFICATION,
        super::wild_afk::DUNGEON_START,
        super::wild_afk::START,
        super::wild_afk::PAUSE,
        super::wild_afk::SNAPSHOT,
        super::wild_afk::SET_AUTO_BATTLE,
    ] {
        routes.map(message, "activities/wild-afk", Role)?;
    }
    routes.map(msg_id::SEASON_TALENT_UPGRADE, "character/talents", Role)?;
    routes.map(msg_id::SEASON_TALENT_SET_PLAN, "character/talents", Role)?;
    routes.map(msg_id::SEASON_TALENT_RENAME_PLAN, "character/talents", Role)?;
    routes.map(msg_id::GET_ACTIVITY_LIST, "activities/new", Role)?;
    routes.map(msg_id::GET_ACTIVITY_REWARD, "activities/new", Economic)?;
    routes.map(msg_id::COMMON_ACTIVITY, "activities/new", Economic)?;
    routes.map(msg_id::STAGE_REWARD_GAIN, "activities/daily", Economic)?;
    routes.map(super::casual_battle::SIGNUP, "activities/casual", Role)?;
    routes.map(msg_id::DUNGEON_MATCH_START, "activities/survivor", Role)?;
    routes.map(msg_id::DUNGEON_MATCH_CANCEL, "activities/survivor", Role)?;
    routes.map(msg_id::DUNGEON_MATCH_READY, "activities/survivor", Role)?;
    for message in [
        super::survivor::SELECT_CAREER,
        super::survivor::SELECT_POSITION,
        super::survivor::PICKUP,
        super::survivor::PICKUP_ALL,
        super::survivor::INSERT,
        super::survivor::USE,
        super::survivor::DISCARD,
        super::survivor::FORCE_DEAD,
        super::survivor::RELIFE,
        super::survivor::START_REVIVE,
        super::survivor::ITEM_UPGRADE,
        super::survivor::ITEM_UPGRADE_ALL,
    ] {
        routes.map(message, "activities/survivor", Role)?;
    }
    for message in [
        super::casual_battle::TEAM_SET_FLAG,
        super::casual_battle::TEAM_RALLY,
        super::casual_battle::TEAM_RALLY_REPLY,
        super::casual_battle::TEAM_FOLLOW,
        super::casual_battle::TEAM_SWAP_POSITION,
        super::casual_battle::TEAM_TRANSFER,
    ] {
        routes.map(message, "activities/casual", Role)?;
    }
    for message in [
        super::market::QUERY_PRODUCT,
        super::market::QUERY_INVENTORY,
        super::market::FIND_PRICE,
        super::market::BUY_HISTORY,
        super::market::SALE_HISTORY,
        super::market::OWN_BOOTH,
        super::market::CREDIT,
        super::market::RECENT_PRICE,
        super::market::SEARCH,
        super::market::BUY_TOP,
        super::market::PUT_ON,
        super::market::UNLOCK_SLOT,
        super::market::PUT_OFF,
        super::market::FOLLOW,
        super::market::REFRESH,
        super::market::QUERY_SKUS,
        super::market::BUY_NORMAL,
        super::market::REPRICE,
        super::market::QUERY_ALL_INVENTORY,
        super::market::PENALTIES,
        super::market::MULTI_QUERY,
        super::market::PREORDER,
        super::market::QUERY_PREORDERS,
        super::market::REFUND_PREORDER,
        super::market::STALL_START,
        super::market::STALL_PUT,
        super::market::STALL_REMOVE,
        super::market::STALL_UPDATE,
        super::market::STALL_BUY,
        super::market::STALL_END,
        super::market::STALL_INFO,
        super::market::STALL_VIEW,
        super::market::STALL_RENAME,
        super::market::STALL_LEAVE,
        super::market::STALL_PRICES,
        super::market::STALL_TOP,
        super::market::STALL_SHARE,
    ] {
        routes.map(message, "market/player", Economic)?;
    }
    routes.map(msg_id::GROWTH_CLASS_REWARD, "activities/growth", Economic)?;
    for message in [
        super::appearance::USE,
        super::appearance::USE_ATTR,
        super::appearance::SAVE_PLAN,
        super::appearance::APPLY_PLAN,
        super::appearance::SET_LIKE,
        super::appearance::REDEEM,
        super::appearance::MOUNT_SET,
        super::appearance::MOUNT_RIDE,
    ] {
        routes.map(message, "character/appearance", Economic)?;
    }
    for message in [
        super::character_growth::PET_LEVEL,
        super::character_growth::PET_PROGRESS,
        super::character_growth::PET_STAR,
        super::character_growth::PET_COMBINE,
        super::character_growth::PET_REBIRTH,
        super::character_growth::PET_LINEUP,
        super::character_growth::PET_SWITCH_PLAN,
        super::character_growth::PET_RENAME_PLAN,
        super::character_growth::PET_ACTIVATE,
        super::character_growth::PET_GENERATE_EGG,
        super::character_growth::PET_COLLECT_EGG,
        super::character_growth::PET_ACCELERATE_EGG,
    ] {
        routes.map(message, "character/pets", Economic)?;
    }
    for message in [
        super::character_growth::TOTEM_SETUP,
        super::character_growth::TOTEM_UPGRADE,
        super::character_growth::TOTEM_SWITCH_PLAN,
        super::character_growth::TOTEM_RENAME_PLAN,
        super::character_growth::TOTEM_SWAP,
        super::character_growth::EMBLEM_SETUP,
        super::character_growth::EMBLEM_SETDOWN,
        super::character_growth::EMBLEM_UPGRADE,
        super::character_growth::EMBLEM_SWITCH_PLAN,
        super::character_growth::EMBLEM_RENAME_PLAN,
    ] {
        routes.map(message, "character/schemes", Economic)?;
    }
    for message in [
        super::character_growth::PARAGON_ALLOCATE,
        super::character_growth::PARAGON_INSTALL,
        super::character_growth::PARAGON_REMOVE,
        super::character_growth::PARAGON_RESET_ALL,
        super::character_growth::PARAGON_RESET_SINGLE,
    ] {
        routes.map(message, "character/paragon", Economic)?;
    }
    routes.map(msg_id::SORT_BAG, "character/bag", Role)?;
    routes.map(msg_id::USE_ITEM, "character/bag", Role)?;
    routes.map(msg_id::COMBINE_ITEM, "character/equipment", Role)?;
    routes.map(msg_id::DECOMPOSE_ITEM, "character/equipment", Role)?;
    routes.map(msg_id::ITEM_LOCK_DECOMPOSE, "character/equipment", Role)?;
    routes.map(msg_id::AUTO_DECOMPOSE_SETTING, "character/equipment", Role)?;
    routes.map(msg_id::APPRAISE_EQUIP, "character/equipment", Role)?;
    routes.map(msg_id::EQUIP_OPR, "character/equipment", Role)?;
    routes.map(msg_id::STRENGTHEN_EQUIP, "character/equipment", Role)?;
    routes.map(msg_id::REFINE_EQUIP, "character/equipment", Role)?;
    routes.map(msg_id::ENCHANT_EQUIP, "character/equipment", Role)?;
    routes.map(msg_id::CRAFT_EQUIP, "character/equipment", Role)?;
    routes.map(msg_id::SWITCH_EQUIP_PLAN, "character", Role)?;
    routes.map(msg_id::CHANGE_EQUIP_PLAN_NAME, "character", Role)?;
    routes.map(msg_id::INSERT_CARD, "character/cards", Role)?;
    routes.map(msg_id::REMOVE_CARD, "character/cards", Role)?;
    routes.map(msg_id::TRANSFER_CARD, "character/cards", Role)?;
    routes.map(msg_id::SWITCH_CARD_PLAN, "character/cards", Role)?;
    routes.map(msg_id::CHANGE_CARD_PLAN_NAME, "character/cards", Role)?;
    routes.map(msg_id::REMOVE_BUFF, "combat/buff", Role)?;
    routes.map(msg_id::IM_USER_SIG, "social/chat", Role)?;
    routes.map(msg_id::JOIN_CHAT_CHANNEL, "social/chat", Role)?;
    routes.map(msg_id::CHAT_TUNNEL_UP, "social/chat", Role)?;
    routes.map(msg_id::VOICE_CAPABILITY, "social/chat", Role)?;
    routes.map(msg_id::VOICE_UPLOAD, "social/chat", Role)?;
    routes.map(msg_id::VOICE_FETCH, "social/chat", Role)?;
    for message in [
        super::tavern::CREATE,
        super::tavern::ENTER,
        super::tavern::EXIT,
        super::tavern::GET,
        super::tavern::INVITE,
        super::tavern::INVITE_RESPONSE,
        super::tavern::APPLY_MIC,
        super::tavern::HANDLE_APPLY,
        super::tavern::DOWN_MIC,
        super::tavern::MIC_ORDER,
        super::tavern::MIC_TYPE,
        super::tavern::SET_INFO,
        super::tavern::GIFT,
        super::tavern::TRANSFER,
        super::tavern::FORBID,
        super::tavern::UNFORBID,
        super::tavern::KICK,
        super::tavern::UNKICK,
        super::tavern::SHUT_UP,
        super::tavern::UNSHUT_UP,
        super::tavern::MUTE,
    ] {
        routes.map(message, "social/tavern", Role)?;
    }
    for message in [
        super::adventure_group::CREATE,
        super::adventure_group::DELETE,
        super::adventure_group::HELPER_LIST,
        super::adventure_group::NORMAL_LIST,
        super::adventure_group::HELPER_APPLICANTS,
        super::adventure_group::HELPER_OPE,
        super::adventure_group::NORMAL_OPE,
        super::adventure_group::EDIT,
        super::adventure_group::MEMBER_DATA,
        super::adventure_group::FULL_DATA,
        super::adventure_group::DETAIL,
        super::adventure_group::CHECK_BROTHERS,
        super::adventure_group::START_BROTHERS,
        super::adventure_group::ENTER_RITUAL,
        super::adventure_group::SELECT_SAPLING,
        super::adventure_group::WATER,
        super::adventure_group::DECLARE,
        super::adventure_group::CONVENE,
        super::adventure_group::CONFIRM_CONVENE,
        super::adventure_group::COMMEMORATE,
        super::adventure_group::SAPLING_DATA,
    ] {
        routes.map(message, "social/adventure-group", Role)?;
    }
    routes.map(msg_id::TEAM_CREATE, "team/create", Role)?;
    routes.map(msg_id::TEAM_LEAVE, "team/leave", Role)?;
    routes.map(msg_id::TEAM_INVITE, "team/invite", Role)?;
    routes.map(msg_id::TEAM_INVITEE_RESP, "team/invite-response", Role)?;
    routes.map(msg_id::TEAM_OPERATE, "team/operate", Role)?;
    routes.map(msg_id::TEAM_SETFLAG, "team/set-flag", Role)?;
    routes.map(msg_id::GUILD_ENTER_HOME, "guilds/home", Role)?;
    routes.map(msg_id::GUILD_CONVENE, "guilds/rally", Economic)?;
    routes.map(msg_id::GUILD_CONFIRM_CONVENE, "guilds/rally", Economic)?;
    routes.map(msg_id::GUILD_BROAD_EMAIL, "guilds/mail", Economic)?;
    routes.map(
        super::guild_campfire::MSG_GUILD_CAMPFIRE_INFO,
        "guilds/campfire",
        Role,
    )?;
    routes.map(
        super::guild_campfire::MSG_GUILD_CAMPFIRE_PLAYER_INFO,
        "guilds/campfire",
        Role,
    )?;
    routes.map(
        super::guild_campfire::MSG_GUILD_CAMPFIRE_ACCELERANT,
        "guilds/campfire",
        Economic,
    )?;
    routes.map(
        super::guild_caravan::MSG_GUILD_CARAVAN_SHOW,
        "guilds/caravan",
        Role,
    )?;
    routes.map(
        super::guild_caravan::MSG_GUILD_CARAVAN_SUBMIT,
        "guilds/caravan",
        Economic,
    )?;
    routes.map(
        super::guild_caravan::MSG_GUILD_CARAVAN_WANT_HELP,
        "guilds/caravan",
        Economic,
    )?;
    routes.map(
        super::guild_caravan::MSG_GUILD_CARAVAN_HELP_LIST,
        "guilds/caravan",
        Role,
    )?;
    routes.map(
        super::guild_caravan::MSG_GUILD_CARAVAN_REFRESH,
        "guilds/caravan",
        Economic,
    )?;
    routes.map(
        super::guild_caravan::MSG_GUILD_CARAVAN_HELP_OTHER,
        "guilds/caravan",
        Economic,
    )?;
    routes.map(
        super::guild_caravan::MSG_GUILD_CARAVAN_DEPART,
        "guilds/caravan",
        Economic,
    )?;
    routes.map(
        super::war_machines::MSG_GUILD_WARTIME_STORE_PREPAY,
        "guilds/war-machines",
        Economic,
    )?;
    routes.map(
        super::war_machines::MSG_GUILD_WARTIME_STORE_CANCEL_USE,
        "guilds/war-machines",
        Economic,
    )?;
    routes.map(
        super::war_machines::MSG_GUILD_ATTACK_CITY_BUILD,
        "guilds/war-machines",
        Economic,
    )?;
    routes.map(
        super::war_machines::MSG_GUILD_WARTIME_STORE_NTF,
        "guilds/war-machines",
        Role,
    )?;
    routes.map(
        super::war_vehicles::MSG_GUILD_VEHICLE_USE,
        "war/vehicles",
        Economic,
    )?;
    routes.map(
        super::war_vehicles::MSG_CHANGE_VEHICLE_SEAT,
        "war/vehicles",
        Role,
    )?;
    routes.map(
        super::war_vehicles::MSG_USE_INTERACT_ACTION,
        "war/machines",
        Role,
    )?;
    routes.map(
        super::war_vehicles::MSG_SYNC_VEHICLE_REQ,
        "war/vehicles",
        Role,
    )?;
    routes.map(super::guild_market::MSG_MARKET_BOOTH, "guilds/market", Role)?;
    routes.map(
        super::guild_market::MSG_MARKET_LIST,
        "guilds/market",
        Economic,
    )?;
    routes.map(
        super::guild_market::MSG_MARKET_UNLIST,
        "guilds/market",
        Economic,
    )?;
    routes.map(super::guild_market::MSG_MARKET_ITEMS, "guilds/market", Role)?;
    routes.map(
        super::guild_market::MSG_MARKET_BUY,
        "guilds/market",
        Economic,
    )?;
    routes.map(
        super::guild_market::MSG_MARKET_SELL_RECORDS,
        "guilds/market",
        Role,
    )?;
    routes.map(
        super::guild_market::MSG_MARKET_BUY_RECORDS,
        "guilds/market",
        Role,
    )?;
    routes.map(
        super::guild_market::MSG_MARKET_UPDATE,
        "guilds/market",
        Economic,
    )?;
    routes.map(
        super::territory_escort::MSG_ESCORT_PLAY_TIME,
        "territory/escort",
        Role,
    )?;
    routes.map(
        super::territory_escort::MSG_ESCORT_STAGE,
        "territory/escort",
        Role,
    )?;
    routes.map(
        super::territory_escort::MSG_ESCORT_SCORE,
        "territory/escort",
        Role,
    )?;
    routes.map(
        super::territory_escort::MSG_ESCORT_CART,
        "territory/escort",
        Economic,
    )?;
    routes.map(
        super::territory_escort::MSG_ESCORT_CLAIM,
        "territory/escort",
        Economic,
    )?;
    routes.map(
        super::territory_escort::MSG_ESCORT_SUBMIT,
        "territory/escort",
        Economic,
    )?;
    routes.map(
        super::territory_season::GLORY_RANK_REWARD_MESSAGE,
        "territory/season",
        Economic,
    )?;
    Ok(routes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn core_routes_are_unique_and_admit_by_stage() {
        let routes = core_routes().expect("no duplicate ids");
        assert!(routes.len() >= 12);
        assert!(routes.accepts(SessionStage::Connected, super::super::msg_id::HEARTBEAT));
        assert!(!routes.accepts(SessionStage::Connected, super::super::msg_id::WALK));
        assert!(routes.accepts(
            SessionStage::RoleScreen,
            super::super::msg_id::LOGIN_ROLE_CREATE
        ));
        assert!(!routes.accepts(SessionStage::RoleScreen, super::super::msg_id::SCENE_LOADED));
        assert!(routes.accepts(SessionStage::World, super::super::msg_id::SCENE_LOADED));
        assert_eq!(
            routes.required_stage(super::super::msg_id::SAVE_SETTING),
            SessionStage::World
        );
        assert_eq!(
            routes.admission(super::super::msg_id::LOGIN_ROLE_CREATE),
            RouteAdmission::Account
        );
        assert_eq!(routes.owner(super::super::msg_id::WALK), "core/handler");
        assert_eq!(
            routes.owner(super::super::msg_id::NPC_INTERACTION),
            "npc/interaction"
        );
        assert_eq!(
            routes.owner(super::super::msg_id::QUERY_CURRENT_NPC),
            "npc/query"
        );
        assert_eq!(
            routes.admission(super::super::msg_id::NPC_INTERACTION),
            RouteAdmission::Role
        );
        assert_eq!(
            routes.admission(super::super::msg_id::QUERY_CURRENT_NPC),
            RouteAdmission::Role
        );
        assert_eq!(
            routes.owner(super::super::msg_id::GUILD_BROAD_EMAIL),
            "guilds/mail"
        );
        assert_eq!(
            routes.admission(super::super::msg_id::GUILD_BROAD_EMAIL),
            RouteAdmission::Economic
        );
        assert_eq!(
            routes.owner(super::super::guild_market::MSG_MARKET_BOOTH),
            "guilds/market"
        );
        assert_eq!(
            routes.admission(super::super::guild_market::MSG_MARKET_BUY),
            RouteAdmission::Economic
        );
        for (id, owner) in [
            (super::super::tasks::TASK_ACCEPT, "tasks/accept"),
            (super::super::tasks::TASK_DELIVERY, "tasks/delivery"),
            (super::super::tasks::CLIENT_NPC_INTERACT, "tasks/dialog"),
        ] {
            assert_eq!(routes.owner(id), owner);
            assert_eq!(routes.admission(id), RouteAdmission::Role);
            assert_eq!(routes.required_stage(id), SessionStage::World);
            assert!(!routes.accepts(SessionStage::Connected, id));
            assert!(!routes.accepts(SessionStage::RoleScreen, id));
            assert!(routes.accepts(SessionStage::World, id));
        }
        assert_eq!(
            routes.owner(super::super::msg_id::BUY_COMMODITY),
            "shop/buy"
        );
        assert_eq!(
            routes.owner(super::super::msg_id::BATCH_BUY_COMMODITY),
            "shop/batch"
        );
        assert_eq!(
            routes.admission(super::super::msg_id::BUY_COMMODITY),
            RouteAdmission::Role
        );
        assert_eq!(
            routes.admission(super::super::msg_id::BATCH_BUY_COMMODITY),
            RouteAdmission::Role
        );
        for id in [
            super::super::msg_id::IM_USER_SIG,
            super::super::msg_id::JOIN_CHAT_CHANNEL,
            super::super::msg_id::CHAT_TUNNEL_UP,
        ] {
            assert_eq!(routes.owner(id), "social/chat");
            assert_eq!(routes.admission(id), RouteAdmission::Role);
            assert_eq!(routes.required_stage(id), SessionStage::World);
        }
    }

    #[test]
    fn login_role_messages_are_refused_from_world_but_logout_remains_admitted() {
        let routes = core_routes().expect("no duplicate ids");
        for id in [
            super::super::msg_id::LOGIN_ROLE_CREATE,
            super::super::msg_id::LOGIN_ROLE_SELECT,
            super::super::msg_id::UPLOAD_CLIENT_SDK_INFO,
        ] {
            assert_eq!(routes.required_stage(id), SessionStage::RoleScreen);
            assert!(routes.accepts(SessionStage::RoleScreen, id));
            assert!(!routes.accepts(SessionStage::World, id));
        }
        assert!(routes.accepts(SessionStage::RoleScreen, super::super::msg_id::LOGOUT));
        assert!(routes.accepts(SessionStage::World, super::super::msg_id::LOGOUT));
        assert!(routes.accepts(SessionStage::World, super::super::msg_id::WALK));
    }

    #[test]
    fn item_exchange_route_is_role_admitted_and_world_only() {
        let mut routes = core_routes().expect("no duplicate ids");
        let id = super::super::shop::ITEM_EXCHANGE;
        assert_eq!(routes.owner(id), "shop/exchange");
        assert_eq!(routes.admission(id), RouteAdmission::Role);
        assert_eq!(routes.required_stage(id), SessionStage::World);
        assert!(!routes.accepts(SessionStage::Connected, id));
        assert!(!routes.accepts(SessionStage::RoleScreen, id));
        assert!(routes.accepts(SessionStage::World, id));
        assert!(routes
            .map(id, "duplicate/exchange", RouteAdmission::Role)
            .is_err());
    }

    #[test]
    fn duplicate_routes_are_refused() {
        let mut routes = MessageRoutes::new();
        routes.map(31082, "a", RouteAdmission::Role).unwrap();
        let error = routes.map(31082, "b", RouteAdmission::Role).unwrap_err();
        assert!(error.contains("routed twice"));
    }

    #[test]
    fn the_earliest_declared_stage_wins() {
        let mut routes = MessageRoutes::new();
        routes.allow_from(SessionStage::World, 42);
        routes.allow_from(SessionStage::Connected, 42);
        assert_eq!(routes.required_stage(42), SessionStage::Connected);
    }
}

//! Guild Challenge / Ilmata availability, management and authoritative stage runtime.
//!
//! Upstream `GuildChallengeService.cs`. This module owns availability,
//! management, shared preparation and durable progress; encounter/reward,
//! story/Kafra/lobby and auction modules share its clear boundary.

use std::collections::{HashMap, HashSet};

use prost::Message;
use ro3_data::{int, int_value, GameData};
use ro3_proto::romsg::{
    ChallengeDifficultyInfo, DbDailyActivityData, DungeonCallMemberNtf, DungeonCallMemberReq,
    DungeonCallMemberRsp, GuildChallenge, GuildChallengeCallData, GuildDungeonChallengeOpenReq,
    GuildDungeonChallengeOpenResp, GuildDungeonChallengeReq, GuildDungeonChallengeResp,
    GuildDungeonChallengeSync, SceneCallData,
};
use tracing::warn;

pub const ACTIVITY_ID: i64 = 125;
pub const FUNCTION_ID: i64 = 1324;
pub const SEASON_ID: i32 = 1;
pub const PLAYBOOK_ID: i64 = 101;
pub const SYNC: u32 = 83300;
pub const INFO: u32 = 83301;
pub const OPEN: u32 = 83302;
pub const CALL: u32 = 32266;
pub const CALL_NOTIFY: u32 = 32267;
pub const ERROR_GUILD_MISSING: i32 = 464;
pub const ERROR_GUILD_PERMISSION: i32 = 466;
pub const ERROR_COOLDOWN: i32 = 161;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct State {
    #[serde(default)]
    pub season: i32,
    #[serde(default)]
    pub cycle: i64,
    #[serde(default)]
    pub activated: bool,
    #[serde(default = "default_unlocked")]
    pub unlocked: i32,
    #[serde(default = "default_unlocked")]
    pub last_unlocked: i32,
    #[serde(default)]
    pub passed_difficulty: i32,
    #[serde(default)]
    pub difficulty: i32,
    #[serde(default)]
    pub stage: i32,
    #[serde(default)]
    pub selected: bool,
    #[serde(default)]
    pub complete: bool,
    #[serde(default)]
    pub progress: HashMap<i32, i32>,
    #[serde(default)]
    pub best_time_ms: HashMap<i32, i64>,
    #[serde(default)]
    pub stage_best_time_ms: HashMap<String, i64>,
    #[serde(default)]
    pub auction_entries: Vec<i32>,
    #[serde(flatten)]
    pub other: serde_json::Map<String, serde_json::Value>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            season: 0,
            cycle: 0,
            activated: false,
            unlocked: 1,
            last_unlocked: 1,
            passed_difficulty: 0,
            difficulty: 0,
            stage: 0,
            selected: false,
            complete: false,
            progress: HashMap::new(),
            best_time_ms: HashMap::new(),
            stage_best_time_ms: HashMap::new(),
            auction_entries: Vec::new(),
            other: serde_json::Map::new(),
        }
    }
}

impl State {
    pub fn encode(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec(self)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(bytes)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct PersonalState {
    #[serde(default)]
    pub granted: HashMap<String, i32>,
    #[serde(flatten)]
    pub other: serde_json::Map<String, serde_json::Value>,
}

impl PersonalState {
    pub fn decode(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(bytes)
    }

    pub fn encode(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec(self)
    }
}

#[derive(Debug, Clone)]
pub struct CachedPersonal {
    pub state: PersonalState,
    pub persisted: Option<Vec<u8>>,
}

#[derive(Debug, Clone)]
pub struct Cached {
    pub state: State,
    pub persisted: Option<Vec<u8>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WhaleEscape {
    pub target: i64,
    pub phase: i32,
    pub ready_ms: u64,
}

/// The multi-scene Ilmata state that survives a Guild Challenge room move.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WhaleRun {
    pub head: i64,
    pub boneyard: i64,
    pub chute: i64,
    /// Dungeon var 142: preparation 0, then phases 1 through 7.
    pub phase: i32,
    /// Zero means full health; otherwise the boss keeps this health across scenes.
    pub boss_hp: i64,
    pub moving: bool,
    /// A phase-II/IV escape waiting for the boss's authored preparation show.
    pub escape: Option<WhaleEscape>,
    pub weak: i32,
    /// Head-scene dungeon-task milestones passed by this run.
    pub passed: i32,
    pub hooked: bool,
    pub boarded: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CannonSeat {
    pub run_id: i64,
    pub actor_uid: i64,
    pub npc: i32,
    pub interaction: i64,
    pub status: i64,
}

#[derive(Debug, Clone)]
pub struct Run {
    pub id: i64,
    pub nonce: u128,
    pub guild_id: i64,
    pub cycle: i64,
    pub difficulty: i32,
    pub stage: i32,
    pub scene: i64,
    pub config_id: i32,
    pub end: i64,
    pub members: Vec<u64>,
    pub loaded: HashSet<u64>,
    pub return_points: HashMap<i64, crate::dungeons::DungeonReturnPosition>,
    pub started_ms: Option<u64>,
    pub settled: bool,
    pub result: Option<Vec<u8>>,
    pub whale: Option<WhaleRun>,
    pub story: i64,
    pub story_watchers: HashSet<u64>,
    pub story_deadline_ms: u64,
    pub opening_sent: HashSet<u64>,
    pub lobby: bool,
    pub ending_done: bool,
}

#[derive(Debug, Default)]
pub struct Runtime {
    pub states: HashMap<i64, Cached>,
    pub personal: HashMap<i64, CachedPersonal>,
    pub next_call: HashMap<i64, i64>,
    pub last_window: Option<(i64, i64, i64, i64)>,
    pub runs: HashMap<i64, Run>,
    pub runs_by_session: HashMap<u64, i64>,
    pub pending_settlements: Vec<(i64, bool)>,
    /// Sessions currently carrying the Whale Chute slide custom-data state.
    pub sliding: HashSet<u64>,
    /// Sessions seated on a Whale cannon scene actor.
    pub cannons: HashMap<u64, CannonSeat>,
    /// Cooldowns survive leaving and reseating the same cannon.
    pub cannon_cooldowns: HashMap<(u64, i32), u64>,
}

pub(super) fn window(
    data: &GameData,
    now: i64,
    offset: i64,
    server_open: i64,
) -> Option<crate::guild_campfire::ActivityWindow> {
    crate::guild_campfire::current_or_next_window_within(
        data,
        ACTIVITY_ID,
        offset,
        server_open,
        now,
        14,
    )
}

fn default_unlocked() -> i32 {
    1
}

pub(super) fn configs(data: &GameData) -> Vec<&serde_json::Value> {
    let mut rows = data
        .table("GuildChallengeConfig")
        .values()
        .filter(|row| {
            int(row, "_iActivityId") == ACTIVITY_ID
                && row
                    .get("_kMultiverseArray")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|books| books.iter().filter_map(int_value).any(|book| book == 101))
        })
        .collect::<Vec<_>>();
    rows.sort_by_key(|row| int(row, "_iLevel"));
    rows
}

fn server_day(now: i64, server_open: u64) -> i64 {
    ro3_data::GameData::server_day(server_open, now.max(0) as u64)
}

fn unlocked(data: &GameData, state: &State, now: i64, server_open: u64) -> i32 {
    let days = server_day(now, server_open);
    let mut result = 0;
    for config in configs(data) {
        let Some(condition) = data.row("LC_ConditionList", int(config, "_kCondition")) else {
            continue;
        };
        let mut ok = true;
        let Some(subs) = condition
            .get("m_kSubConditionList")
            .and_then(serde_json::Value::as_array)
        else {
            continue;
        };
        for sub in subs {
            let Some(values) = sub.get("m_kData").and_then(serde_json::Value::as_array) else {
                ok = false;
                continue;
            };
            let kind = values.first().and_then(int_value).unwrap_or(0);
            let value = values.get(1).and_then(int_value).unwrap_or(0);
            ok &= match kind {
                3031 => days >= value,
                6510 => data
                    .row("GuildChallengeConfig", value)
                    .is_some_and(|previous| {
                        state.passed_difficulty >= int(previous, "_iLevel") as i32
                    }),
                _ => false,
            };
        }
        if ok {
            result = result.max(int(config, "_iLevel") as i32);
        }
    }
    result
}

fn reconcile(data: &GameData, state: &mut State, now: i64, offset: i64, server_open: u64) -> bool {
    let before = state.clone();
    if state.season != SEASON_ID {
        *state = State::default();
        state.season = SEASON_ID;
    }
    let occurrence = window(data, now, offset, server_open as i64);
    let cycle = occurrence.map_or(0, |window| window.start);
    let open = occurrence.is_some_and(|window| window.contains(now));
    if state.cycle == 0 || cycle != state.cycle && (open || state.cycle < 0 && cycle > 0) {
        state.cycle = cycle;
        state.activated = open;
        state.last_unlocked = state.unlocked;
        state.unlocked = unlocked(data, state, now, server_open);
        state.difficulty = 0;
        state.stage = 0;
        state.selected = false;
        state.complete = false;
        state.progress.clear();
        state.stage_best_time_ms.clear();
        state.auction_entries.clear();
    } else if !state.activated && open {
        state.activated = true;
        state.unlocked = unlocked(data, state, now, server_open);
    }
    *state != before
}

pub(super) fn stage_scenes(config: &serde_json::Value) -> Vec<i64> {
    config
        .get("_kDungeonId")
        .and_then(serde_json::Value::as_array)
        .map(|scenes| scenes.iter().filter_map(int_value).collect())
        .unwrap_or_default()
}

pub(super) fn stage_ids(config: &serde_json::Value) -> Vec<i32> {
    let mut stages = config
        .get("_kStageId")
        .and_then(serde_json::Value::as_array)
        .map(|stages| {
            stages
                .iter()
                .filter_map(int_value)
                .map(|stage| stage.clamp(0, i64::from(i32::MAX)) as i32)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    stages.sort_unstable();
    stages
}

fn call_notice(
    data: &GameData,
    state: &State,
    now: i64,
    offset: i64,
    server_open: u64,
    uid: i64,
) -> Option<DungeonCallMemberNtf> {
    if !state.selected || state.complete {
        return None;
    }
    let occurrence = window(data, now, offset, server_open as i64)?;
    if !occurrence.contains(now) {
        return None;
    }
    let config = data
        .table("GuildChallengeConfig")
        .values()
        .find(|config| int(config, "_iLevel") == i64::from(state.difficulty))?;
    let scenes = stage_scenes(config);
    let scene = *scenes.get(state.stage.saturating_sub(1).max(0) as usize)?;
    Some(DungeonCallMemberNtf {
        endtime: occurrence.end,
        difficulty: state.difficulty,
        scene_entry_id: scene,
        call_data: Some(SceneCallData {
            val: Some(ro3_proto::romsg::scene_call_data::Val::GuildChallengeData(
                GuildChallengeCallData {
                    config_id: int(config, "_iGuildChallengeId") as i32,
                },
            )),
        }),
        u_id: uid,
    })
}

pub fn empty_sync() -> GuildDungeonChallengeSync {
    GuildDungeonChallengeSync {
        data_info: Some(GuildChallenge::default()),
        recommend_difficulty: 1,
        ..Default::default()
    }
}

fn snapshot(
    data: &GameData,
    state: &State,
    personal: Option<&PersonalState>,
    now: i64,
    offset: i64,
    server_open: u64,
) -> GuildDungeonChallengeSync {
    let mut info = GuildChallenge {
        cur_time_max_diffiulty: state.unlocked,
        last_time_max_diffiulty: state.last_unlocked,
        auction_rewards: state.auction_entries.clone(),
        ..Default::default()
    };
    for config in configs(data) {
        let difficulty = int(config, "_iLevel") as i32;
        let mut item = ChallengeDifficultyInfo {
            difficulty,
            ..Default::default()
        };
        for stage in stage_ids(config) {
            let claim = format!("{}:{}:{}", SEASON_ID, state.cycle, stage);
            item.stage_reward.insert(
                stage,
                personal.is_some_and(|personal| personal.granted.contains_key(&claim)),
            );
        }
        info.difficulty_info.insert(difficulty, item);
    }
    GuildDungeonChallengeSync {
        data_info: Some(info),
        dungeon_ntf: call_notice(data, state, now, offset, server_open, 0),
        cur_difficulty: state.difficulty,
        cur_stage: state.stage,
        recommend_difficulty: state.unlocked.max(1),
        lock_state: state.complete,
    }
}

pub(crate) fn project_daily(
    daily: &mut ro3_proto::romsg::DbDailyActivityInfo,
    occurrence: Option<crate::guild_campfire::ActivityWindow>,
) {
    let row = daily
        .activity_data
        .entry(ACTIVITY_ID as i32)
        .or_insert_with(|| DbDailyActivityData {
            activity_id: ACTIVITY_ID as i32,
            ..Default::default()
        });
    row.start_time = occurrence.map_or(1, |window| window.start);
    row.end_time = occurrence.map_or(2, |window| window.end);
}

impl crate::LoopState {
    pub(crate) fn is_guild_challenge_scene(&self, scene: i64) -> bool {
        self.world_data
            .data()
            .table("GuildChallengeConfig")
            .values()
            .filter(|config| int(config, "_iActivityId") == ACTIVITY_ID)
            .any(|config| stage_scenes(config).contains(&scene))
    }

    pub(super) async fn ensure_guild_challenge_state(
        &mut self,
        guild_id: i64,
    ) -> Result<State, String> {
        let (mut state, persisted) =
            if let Some(cached) = self.guild_challenge.states.get(&guild_id) {
                (cached.state.clone(), cached.persisted.clone())
            } else {
                let persisted = self
                    .guild_store
                    .load_challenge(guild_id)
                    .await
                    .map_err(|error| error.to_string())?;
                let state = match persisted.as_deref() {
                    Some(bytes) => State::decode(bytes)
                        .map_err(|error| format!("invalid guild challenge state: {error}"))?,
                    None => State::default(),
                };
                (state, persisted)
            };
        let before = state.clone();
        let now = crate::now_secs() as i64;
        reconcile(
            self.world_data.data().as_ref(),
            &mut state,
            now,
            self.config.utc_offset_seconds,
            self.config.server_open_time_secs,
        );
        if state != before {
            let next = state.encode().map_err(|error| error.to_string())?;
            self.guild_store
                .save_challenge(
                    guild_id,
                    ro3_db::GuildChallengeUpdate {
                        expected: persisted,
                        next: next.clone(),
                    },
                )
                .await
                .map_err(|error| error.to_string())?;
            self.guild_challenge.states.insert(
                guild_id,
                Cached {
                    state: state.clone(),
                    persisted: Some(next),
                },
            );
        } else {
            self.guild_challenge
                .states
                .entry(guild_id)
                .or_insert_with(|| Cached {
                    state: state.clone(),
                    persisted,
                });
        }
        Ok(state)
    }

    pub(super) async fn save_guild_challenge_state(
        &mut self,
        guild_id: i64,
        state: State,
    ) -> Result<(), String> {
        let expected = self
            .guild_challenge
            .states
            .get(&guild_id)
            .and_then(|cached| cached.persisted.clone());
        let next = state.encode().map_err(|error| error.to_string())?;
        self.guild_store
            .save_challenge(
                guild_id,
                ro3_db::GuildChallengeUpdate {
                    expected,
                    next: next.clone(),
                },
            )
            .await
            .map_err(|error| error.to_string())?;
        self.guild_challenge.states.insert(
            guild_id,
            Cached {
                state,
                persisted: Some(next),
            },
        );
        Ok(())
    }

    pub(super) async fn guild_challenge_personal_state(
        &mut self,
        role_id: i64,
    ) -> Result<PersonalState, String> {
        if let Some(cached) = self.guild_challenge.personal.get(&role_id) {
            return Ok(cached.state.clone());
        }
        let persisted = self
            .roles
            .load_guild_challenge_personal(role_id)
            .await
            .map_err(|error| error.to_string())?;
        let state = match persisted.as_deref() {
            Some(bytes) => PersonalState::decode(bytes)
                .map_err(|error| format!("invalid Guild Challenge personal state: {error}"))?,
            None => PersonalState::default(),
        };
        self.guild_challenge.personal.insert(
            role_id,
            CachedPersonal {
                state: state.clone(),
                persisted,
            },
        );
        Ok(state)
    }

    pub(super) fn guild_challenge_available(&self, role: &crate::RoleInWorld) -> bool {
        let data = self.world_data.data().as_ref();
        let Some(row) = data.row("DailyActivityConfig", ACTIVITY_ID) else {
            return false;
        };
        role.row.level as i64 >= int(row, "_iiLv")
            && self.role_function_open(role, int(row, "_iFunction"))
            && !configs(data).is_empty()
    }

    fn guild_challenge_call_cooldown(&self) -> i64 {
        self.world_data
            .data()
            .table("PublicParamConfig")
            .get("GVESummonButtonCd")
            .map(|value| value.get("_kValue").unwrap_or(value))
            .and_then(int_value)
            .unwrap_or(10)
            .max(0)
    }

    pub(super) async fn guild_challenge_context(
        &mut self,
        session_id: u64,
    ) -> Result<(i64, State), i32> {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Err(ERROR_GUILD_MISSING);
        };
        if role.row.guild_id == 0 {
            return Err(ERROR_GUILD_MISSING);
        }
        let guild_id = role.row.guild_id;
        let state = self
            .ensure_guild_challenge_state(guild_id)
            .await
            .map_err(|_| crate::ERROR_FEATURE_UNAVAILABLE)?;
        Ok((guild_id, state))
    }

    pub(super) async fn guild_challenge_members(
        &self,
        guild_id: i64,
    ) -> Result<Vec<ro3_db::GuildMemberRow>, i32> {
        if self
            .guild_store
            .get(guild_id)
            .await
            .map_err(|_| crate::ERROR_UNKNOWN)?
            .is_none()
        {
            return Err(ERROR_GUILD_MISSING);
        }
        self.guild_store
            .members(guild_id)
            .await
            .map_err(|_| crate::ERROR_UNKNOWN)
    }

    pub(super) fn guild_challenge_manager(
        &self,
        members: &[ro3_db::GuildMemberRow],
        role_id: i64,
    ) -> bool {
        let Some(member) = members.iter().find(|member| member.role_id == role_id) else {
            return false;
        };
        self.world_data
            .data()
            .table("PublicParamConfig")
            .get("GuildChallengeSet")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|ranks| {
                ranks
                    .iter()
                    .filter_map(int_value)
                    .any(|rank| rank == member.official)
            })
    }

    async fn send_guild_challenge_to_members(
        &mut self,
        members: &[ro3_db::GuildMemberRow],
        state: &State,
    ) -> Result<(), String> {
        let now = crate::now_secs() as i64;
        for member in members {
            let Some(session_id) = self.role_owner.get(&member.role_id).copied() else {
                continue;
            };
            let personal = self.guild_challenge_personal_state(member.role_id).await?;
            let sync = snapshot(
                self.world_data.data().as_ref(),
                state,
                Some(&personal),
                now,
                self.config.utc_offset_seconds,
                self.config.server_open_time_secs,
            );
            self.send_game(session_id, SYNC, &sync);
        }
        Ok(())
    }

    pub(super) async fn broadcast_guild_challenge(&mut self, guild_id: i64) -> Result<(), String> {
        let state = self.ensure_guild_challenge_state(guild_id).await?;
        let members = self
            .guild_store
            .members(guild_id)
            .await
            .map_err(|error| error.to_string())?;
        self.send_guild_challenge_to_members(&members, &state).await
    }

    pub(crate) async fn guild_challenge_login(&mut self, session_id: u64) -> Result<(), String> {
        let Some((guild_id, role_id)) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| (role.row.guild_id, role.row.id))
            .filter(|(guild_id, _)| *guild_id != 0)
        else {
            self.send_game(session_id, SYNC, &empty_sync());
            return Ok(());
        };
        let state = self.ensure_guild_challenge_state(guild_id).await?;
        let personal = self.guild_challenge_personal_state(role_id).await?;
        let now = crate::now_secs() as i64;
        let sync = snapshot(
            self.world_data.data().as_ref(),
            &state,
            Some(&personal),
            now,
            self.config.utc_offset_seconds,
            self.config.server_open_time_secs,
        );
        self.send_game(session_id, SYNC, &sync);
        Ok(())
    }

    pub(crate) async fn guild_challenge_info(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        GuildDungeonChallengeReq::decode(body).map_err(|_| "bad GuildDungeonChallengeReq")?;
        let (guild_id, state) = match self.guild_challenge_context(session_id).await {
            Ok(context) => context,
            Err(code) => {
                self.send_game(
                    session_id,
                    INFO,
                    &GuildDungeonChallengeResp {
                        result: code,
                        data: (code == ERROR_GUILD_MISSING).then(empty_sync),
                    },
                );
                return Ok(());
            }
        };
        let _ = guild_id;
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return Ok(());
        };
        let personal = self.guild_challenge_personal_state(role_id).await?;
        let now = crate::now_secs() as i64;
        let data = snapshot(
            self.world_data.data().as_ref(),
            &state,
            Some(&personal),
            now,
            self.config.utc_offset_seconds,
            self.config.server_open_time_secs,
        );
        self.send_game(
            session_id,
            INFO,
            &GuildDungeonChallengeResp {
                result: 0,
                data: Some(data),
            },
        );
        Ok(())
    }

    pub(crate) async fn guild_challenge_open(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = GuildDungeonChallengeOpenReq::decode(body)
            .map_err(|_| "bad GuildDungeonChallengeOpenReq")?;
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            self.send_game(
                session_id,
                OPEN,
                &GuildDungeonChallengeOpenResp {
                    result: ERROR_GUILD_MISSING,
                    difficulty: req.difficulty,
                    stage: req.stage,
                },
            );
            return Ok(());
        };
        let (guild_id, mut state) = match self.guild_challenge_context(session_id).await {
            Ok(context) => context,
            Err(code) => {
                self.send_game(
                    session_id,
                    OPEN,
                    &GuildDungeonChallengeOpenResp {
                        result: code,
                        difficulty: req.difficulty,
                        stage: req.stage,
                    },
                );
                return Ok(());
            }
        };
        let data = self.world_data.data().clone();
        let config = data
            .table("GuildChallengeConfig")
            .values()
            .find(|config| int(config, "_iLevel") == i64::from(req.difficulty));
        let now = crate::now_secs() as i64;
        let open = window(
            data.as_ref(),
            now,
            self.config.utc_offset_seconds,
            self.config.server_open_time_secs as i64,
        )
        .is_some_and(|window| window.contains(now));
        let members = match self.guild_challenge_members(guild_id).await {
            Ok(members) => members,
            Err(result) => {
                self.send_game(
                    session_id,
                    OPEN,
                    &GuildDungeonChallengeOpenResp {
                        result,
                        difficulty: req.difficulty,
                        stage: req.stage,
                    },
                );
                return Ok(());
            }
        };
        let manager = self.guild_challenge_manager(&members, role.row.id);
        let code = if !self.guild_challenge_available(&role) {
            crate::ERROR_FEATURE_UNAVAILABLE
        } else if !manager {
            ERROR_GUILD_PERMISSION
        } else if !open {
            5801
        } else if config.is_none()
            || !config.is_some_and(|config| stage_ids(config).contains(&req.stage))
        {
            crate::ERROR_PARAMETER
        } else if req.difficulty > state.unlocked {
            crate::ERROR_FEATURE_UNAVAILABLE
        } else if !(req.stage == 1
            || req.stage <= state.progress.get(&req.difficulty).copied().unwrap_or(0) + 1)
        {
            crate::ERROR_PARAMETER
        } else if state.complete || self.active_guild_challenge_run(guild_id).is_some() {
            7107
        } else {
            0
        };
        if code == 0 {
            state.difficulty = req.difficulty;
            state.stage = req.stage;
            state.selected = true;
            self.save_guild_challenge_state(guild_id, state)
                .await
                .map_err(|error| error.to_string())?;
            let published_at = crate::now_secs() as i64;
            if let Some(cached) = self.guild_challenge.states.get(&guild_id) {
                let mut latest = cached.state.clone();
                if reconcile(
                    self.world_data.data().as_ref(),
                    &mut latest,
                    published_at,
                    self.config.utc_offset_seconds,
                    self.config.server_open_time_secs,
                ) {
                    self.save_guild_challenge_state(guild_id, latest)
                        .await
                        .map_err(|error| error.to_string())?;
                }
            }
            if let Some(cached) = self.guild_challenge.states.get(&guild_id) {
                let state = cached.state.clone();
                self.send_guild_challenge_to_members(&members, &state)
                    .await
                    .map_err(|error| error.to_string())?;
            }
        }
        self.send_game(
            session_id,
            OPEN,
            &GuildDungeonChallengeOpenResp {
                result: code,
                difficulty: req.difficulty,
                stage: req.stage,
            },
        );
        Ok(())
    }

    pub(crate) async fn guild_challenge_call(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = DungeonCallMemberReq::decode(body).map_err(|_| "bad DungeonCallMemberReq")?;
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            self.send_game(
                session_id,
                CALL,
                &DungeonCallMemberRsp {
                    result: ERROR_GUILD_MISSING,
                    dungeon_id: req.dungeon_id,
                },
            );
            return Ok(());
        };
        let (guild_id, state) = match self.guild_challenge_context(session_id).await {
            Ok(context) => context,
            Err(code) => {
                self.send_game(
                    session_id,
                    CALL,
                    &DungeonCallMemberRsp {
                        result: code,
                        dungeon_id: req.dungeon_id,
                    },
                );
                return Ok(());
            }
        };
        let now = crate::now_secs() as i64;
        let call = if state.complete {
            None
        } else {
            call_notice(
                self.world_data.data().as_ref(),
                &state,
                now,
                self.config.utc_offset_seconds,
                self.config.server_open_time_secs,
                role.row.id,
            )
        };
        let members = match self.guild_challenge_members(guild_id).await {
            Ok(members) => members,
            Err(result) => {
                self.send_game(
                    session_id,
                    CALL,
                    &DungeonCallMemberRsp {
                        result,
                        dungeon_id: req.dungeon_id,
                    },
                );
                return Ok(());
            }
        };
        let manager = self.guild_challenge_manager(&members, role.row.id);
        let open = window(
            self.world_data.data().as_ref(),
            now,
            self.config.utc_offset_seconds,
            self.config.server_open_time_secs as i64,
        )
        .is_some_and(|window| window.contains(now));
        let code = if !self.guild_challenge_available(&role) {
            crate::ERROR_FEATURE_UNAVAILABLE
        } else if !manager {
            ERROR_GUILD_PERMISSION
        } else if !open {
            5801
        } else if call
            .as_ref()
            .is_none_or(|call| req.dungeon_id != 0 && req.dungeon_id != call.scene_entry_id)
        {
            crate::ERROR_PARAMETER
        } else if now
            < self
                .guild_challenge
                .next_call
                .get(&guild_id)
                .copied()
                .unwrap_or(0)
        {
            ERROR_COOLDOWN
        } else {
            0
        };
        if code == 0 {
            self.guild_challenge.next_call.insert(
                guild_id,
                now.saturating_add(self.guild_challenge_call_cooldown()),
            );
        }
        self.send_game(
            session_id,
            CALL,
            &DungeonCallMemberRsp {
                result: code,
                dungeon_id: req.dungeon_id,
            },
        );
        if code == 0 {
            let Some(call) = call.as_ref() else {
                return Ok(());
            };
            for member in &members {
                if let Some(session_id) = self.role_owner.get(&member.role_id).copied() {
                    self.send_game(session_id, CALL_NOTIFY, call);
                }
            }
        }
        Ok(())
    }

    pub(crate) async fn tick_guild_challenge(&mut self) -> Result<(), String> {
        let now = crate::now_secs() as i64;
        let occurrence = window(
            self.world_data.data().as_ref(),
            now,
            self.config.utc_offset_seconds,
            self.config.server_open_time_secs as i64,
        );
        let key = occurrence.map(|window| (window.start, window.end, window.start, window.end));
        if self.guild_challenge.last_window != key {
            self.guild_challenge.last_window = key;
            let sessions = self.sessions.keys().copied().collect::<Vec<_>>();
            for session_id in sessions {
                let Some(role) = self
                    .sessions
                    .get(&session_id)
                    .and_then(|session| session.role.as_ref())
                else {
                    continue;
                };
                let mut daily = role.daily_activity.clone();
                project_daily(&mut daily, occurrence);
                let version =
                    self.next_sync_version(session_id, crate::msg_id::DAILY_ACTIVITY_SYNC);
                self.send_game(
                    session_id,
                    crate::msg_id::DAILY_ACTIVITY_SYNC,
                    &crate::progression::daily_increment(&daily, version),
                );
            }
        }
        let guilds = self
            .guild_challenge
            .states
            .keys()
            .copied()
            .collect::<Vec<_>>();
        for guild_id in guilds {
            match self.guild_store.get(guild_id).await {
                Ok(None) => {
                    self.guild_challenge.states.remove(&guild_id);
                    self.guild_challenge.next_call.remove(&guild_id);
                    continue;
                }
                Ok(Some(_)) => {}
                Err(error) => {
                    warn!(guild_id, %error, "guild challenge guild lookup failed");
                    continue;
                }
            }
            let Some(before) = self
                .guild_challenge
                .states
                .get(&guild_id)
                .map(|cached| cached.state.clone())
            else {
                continue;
            };
            let state = match self.ensure_guild_challenge_state(guild_id).await {
                Ok(state) => state,
                Err(error) => {
                    warn!(guild_id, %error, "guild challenge reconciliation failed");
                    continue;
                }
            };
            if state != before {
                if let Err(error) = self.broadcast_guild_challenge(guild_id).await {
                    warn!(guild_id, %error, "guild challenge broadcast failed");
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &std::path::Path, name: &str, value: serde_json::Value) {
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config").join(format!("{name}.json")),
            serde_json::to_vec(&value).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn cycle_reconciliation_resets_selection_and_preserves_passed_difficulty() {
        let root = std::env::temp_dir().join(format!(
            "ro3-guild-challenge-state-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("config")).unwrap();
        write(
            &root,
            "DailyActivityConfig",
            serde_json::json!({"125":{"_iID":125,"_iiLv":50,"_iFunction":1324,"_kDay":[1,2,3,4,5,6,7],"_kTime":[0,2400]}}),
        );
        write(
            &root,
            "GuildChallengeConfig",
            serde_json::json!({
                "1001":{"_iGuildChallengeId":1001,"_iActivityId":125,"_iLevel":1,"_kCondition":51000000,"_kStageId":[1],"_kDungeonId":[3011130],"_kMultiverseArray":[101]},
                "1002":{"_iGuildChallengeId":1002,"_iActivityId":125,"_iLevel":2,"_kCondition":51000001,"_kStageId":[1,2],"_kDungeonId":[3011120,3011121],"_kMultiverseArray":[101]}
            }),
        );
        write(
            &root,
            "LC_ConditionList",
            serde_json::json!({
                "51000000":{"m_kSubConditionList":[{"m_kData":[3031,1]}]},
                "51000001":{"m_kSubConditionList":[{"m_kData":[6510,1001]},{"m_kData":[3031,3]}]}
            }),
        );
        let data = GameData::load(&root);
        let now = 20_000_i64 * 86_400 + 12 * 3600;
        let mut state = State {
            season: SEASON_ID,
            cycle: now - 86_400,
            unlocked: 1,
            passed_difficulty: 1,
            difficulty: 1,
            stage: 1,
            selected: true,
            complete: true,
            progress: HashMap::from([(1, 1)]),
            auction_entries: vec![7],
            ..Default::default()
        };
        assert!(reconcile(&data, &mut state, now, 0, 0));
        assert!(state.activated);
        assert_eq!(state.unlocked, 2);
        assert_eq!(state.last_unlocked, 1);
        assert_eq!(state.passed_difficulty, 1);
        assert!(!state.selected && !state.complete);
        assert!(state.progress.is_empty() && state.auction_entries.is_empty());
        assert!(!reconcile(&data, &mut state, now, 0, 0));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn state_round_trip_preserves_unknown_fields_and_unlock_defaults() {
        let state: State =
            serde_json::from_slice(br#"{"Season":1,"FutureField":{"value":7}}"#).unwrap();
        assert_eq!(state.unlocked, 1);
        assert_eq!(state.last_unlocked, 1);
        let encoded = serde_json::to_value(&state).unwrap();
        assert_eq!(encoded["FutureField"]["value"], 7);
    }

    #[test]
    fn custom_weeks_that_omit_the_activity_reach_the_fallback_week() {
        let root = std::env::temp_dir().join(format!(
            "ro3-guild-challenge-schedule-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("config")).unwrap();
        write(
            &root,
            "DailyActivityConfig",
            serde_json::json!({"125":{"_iID":125,"_iIsCustome":1,"_kDay":[7],"_kTime":[2030,2200]}}),
        );
        write(
            &root,
            "DailyActivityCustomConfig",
            serde_json::json!({
                "1":{"_iOpenedWeek":1,"_iIsMonday":1,"_kWeeklyOpenActivity":[]},
                "2":{"_iOpenedWeek":2,"_iIsMonday":1,"_kWeeklyOpenActivity":[]},
                "3":{"_iOpenedWeek":3,"_iIsMonday":1,"_kWeeklyOpenActivity":[]},
                "4":{"_iOpenedWeek":4,"_iIsMonday":1,"_kWeeklyOpenActivity":[]}
            }),
        );
        let data = GameData::load(&root);
        let now = 1_791_529_200; // Friday 2026-10-09 07:00 UTC.
        let default = crate::guild_campfire::current_or_next_window(
            &data,
            ACTIVITY_ID,
            0,
            1_791_158_400,
            now,
        )
        .unwrap();
        assert_eq!(default.start, 1_794_169_800); // Sunday 2026-11-08 20:30 UTC.
        assert_eq!(default.end, 1_794_175_200);
        let occurrence = crate::guild_campfire::current_or_next_window_within(
            &data,
            ACTIVITY_ID,
            0,
            1_791_158_400,
            now,
            14,
        )
        .unwrap();
        assert_eq!(occurrence.start, 1_794_169_800); // Sunday 2026-11-08 20:30 UTC.
        assert_eq!(occurrence.end, 1_794_175_200);
        let _ = std::fs::remove_dir_all(root);
    }
}

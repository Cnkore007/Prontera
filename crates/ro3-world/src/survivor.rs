//! Survivor / Chicken match entry 2, scene 2240101.
#![allow(clippy::items_after_test_module)]
//!
//! Rules follow upstream `ChickenRules`, `ChickenBattleService.*` and
//! `TimedBattleService.Settlement`. Match state is transient like upstream;
//! rank, wallet changes and the frozen result are committed atomically.

use std::collections::{BTreeMap, HashMap, HashSet};

use prost::Message;
use rand::Rng;
use ro3_data::{int, int_value, GameData, MapPoint};
use ro3_proto::romsg::{
    entity_base, CancelMatchNotify, ChickenChestInfo, ChickenDungeonInfo, ChickenInitData,
    ChickenResultNotify, DbChickenCareerRecord, DbChickenInfo, DungeonBaseInfoNotify,
    DungeonEventNotify, DungeonEventType, DungeonStageModuleData, DungeonVar, EntityBase,
    EntityState, ExtraValueData, ItemBaseInfo, ItemBindInfo, MovementInfo, MovementType,
    NpcInteractionRsp, PickChickenItemNotify, RoundDungeonExtendInfo, RoundDungeonInfo,
    RoundRoleStatus, RoundTeamMemberInfo, SelectRoleCareerReq, SelectRoleCareerResp,
    SelectRolePositionNotify, SelectRolePositionReq, SelectRolePositionResp, StartMatchResp,
    StatisticsRoleBaseInfo, TeamStatisticsInfo, Vec3,
};

use crate::{set_property, timed_battle::State, DungeonMatch};
use tracing::warn;

pub const ENTRY: i32 = 2;
pub const SCENE: i64 = 2240101;
pub const ROUND_SYNC: u32 = 5036;
pub const RESULT: u32 = 82633;
pub const SELECT_CAREER: u32 = 82622;
pub const SELECT_POSITION: u32 = 82623;
pub const PICKUP: u32 = 82631;
pub const PICKUP_ALL: u32 = 82632;
pub const INSERT: u32 = 82625;
pub const USE: u32 = 82626;
pub const DISCARD: u32 = 82627;
pub const FORCE_DEAD: u32 = 82641;
pub const RELIFE: u32 = 82661;
pub const RELIFE_NOTIFY: u32 = 82663;
pub const START_REVIVE: u32 = 82650;
pub const REVIVING_NOTIFY: u32 = 82680;
pub const ITEM_UPGRADE: u32 = 82678;
pub const ITEM_UPGRADE_ALL: u32 = 82679;
pub const CHEST_UID_BASE: i64 = 1 << 48;
pub const CURRENCY: i32 = 7;
const ID_CARD: i32 = 50001;
const DEATH_CRATE: i32 = 15000052;
const DISCARD_CRATE: i32 = 15000053;
const ID_TAG: i32 = 15000056;
const CHEST_CHANGE: u32 = 31049;
const PICKUP_NOTIFY: u32 = 82642;
const MAP_MIN: i32 = 20;
const MAP_MAX: i32 = 830;
const ISLAND_X: f32 = 430.0;
const ISLAND_Z: f32 = 402.0;
const ISLAND_RADIUS: f32 = 400.0;
const PICKUP_REACH: f32 = 10.0;
const BAG_LIMIT: i64 = 200;
const FREE_RELIFE_MS: i64 = 180_000;
const RELIFE_CHOOSE_MS: i64 = 10_000;
const RELIFE_CHANT_MS: i64 = 20_000;
const ASSEMBLY_CD_MS: i64 = 5_000;
const POISON_COUNTDOWN: i32 = 100010002;
const POISON_SHRINK: i32 = 100010003;
const ALIVE_PLAYERS: i32 = 701;
const ALIVE_TEAMS: i32 = 702;
const TOTAL_PLAYERS: i32 = 704;
const TOTAL_TEAMS: i32 = 705;
const FREE_RELIVE_TIME: i32 = 707;
const STAGE_MS: [i64; 4] = [30_000, 10_000, 30_000, 1_200_000];
const ZONE_SCHEDULE: [(i64, i64, f32); 9] = [
    (120, 75, 280.0),
    (90, 70, 200.0),
    (90, 60, 140.0),
    (75, 55, 100.0),
    (70, 50, 70.0),
    (60, 45, 45.0),
    (55, 40, 28.0),
    (50, 35, 15.0),
    (45, 30, 0.0),
];
const CAREER_SKILLS: [(i32, i32); 12] = [
    (101, 15991000),
    (102, 15991100),
    (103, 15992000),
    (104, 15992100),
    (105, 15993000),
    (106, 15993100),
    (107, 15994000),
    (108, 15994100),
    (109, 15995000),
    (110, 15995100),
    (111, 15996000),
    (112, 15996100),
];

#[derive(Debug, Clone)]
pub struct Item {
    pub guid: i64,
    pub entry: i32,
    pub stack: i32,
    pub owner_id: i64,
    pub owner_name: String,
}

#[derive(Debug, Clone)]
pub struct Chest {
    pub uid: i64,
    pub npc: i32,
    pub name: String,
    pub pos: [f32; 3],
    pub face: f32,
    pub quality: i32,
    pub opened: bool,
    pub items: BTreeMap<i64, Item>,
}

#[derive(Debug, Clone)]
pub struct Player {
    pub role_id: i64,
    pub session_id: u64,
    pub name: String,
    pub team: i64,
    pub team_index: i32,
    pub career: i32,
    pub land: [i32; 2],
    pub land_chosen: bool,
    pub pick_order: i32,
    pub pack: BTreeMap<i64, Item>,
    pub skills: BTreeMap<i32, i64>,
    pub equips: BTreeMap<i32, i64>,
    pub items: BTreeMap<i32, i32>,
    pub cards: BTreeMap<i64, i64>,
    pub cooldowns: BTreeMap<i32, i64>,
    pub state: i32,
    pub free_relife: i32,
    pub relife_until: i64,
    pub relife_pos: [f32; 2],
    pub kills: i64,
    pub assists: i64,
    pub damage: i64,
    pub injury: i64,
    pub healing: i64,
    pub deaths: i64,
    pub eliminated: i64,
    pub gave_up: bool,
    pub hit_by: BTreeMap<i64, i64>,
    pub used_subtype: BTreeMap<i32, i64>,
    pub opened_crates: HashSet<i64>,
    pub equip_quality: BTreeMap<i32, i64>,
    pub cast_families: BTreeMap<i32, i64>,
    pub heals: Vec<(i64, i64)>,
}

#[derive(Debug, Clone)]
pub struct ReviveChannel {
    pub reviver: i64,
    pub started: i64,
    pub pos: [f32; 2],
    pub targets: Vec<i64>,
}

impl Default for Player {
    fn default() -> Self {
        Self {
            role_id: 0,
            session_id: 0,
            name: String::new(),
            team: 0,
            team_index: 0,
            career: 0,
            land: [392, 56],
            land_chosen: false,
            pick_order: 0,
            pack: BTreeMap::new(),
            skills: BTreeMap::new(),
            equips: BTreeMap::new(),
            items: BTreeMap::new(),
            cards: BTreeMap::new(),
            cooldowns: BTreeMap::new(),
            state: RoundRoleStatus::InWar as i32,
            free_relife: 1,
            relife_until: 0,
            relife_pos: [0.0; 2],
            kills: 0,
            assists: 0,
            damage: 0,
            injury: 0,
            healing: 0,
            deaths: 0,
            eliminated: 0,
            gave_up: false,
            hit_by: BTreeMap::new(),
            used_subtype: BTreeMap::new(),
            opened_crates: HashSet::new(),
            equip_quality: BTreeMap::new(),
            cast_families: BTreeMap::new(),
            heals: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ZoneEvent {
    pub at: i64,
    pub var: i32,
    pub values: Vec<i64>,
}

#[derive(Debug, Clone)]
pub struct ZoneShrink {
    pub start: i64,
    pub end: i64,
    pub from: [f32; 2],
    pub to: [f32; 2],
    pub from_radius: f32,
    pub to_radius: f32,
}

#[derive(Debug, Clone)]
pub struct Match {
    pub instance_id: i64,
    pub opened: i64,
    pub stage: i32,
    pub stage_started: i64,
    pub stage_end: i64,
    pub battle_start: i64,
    pub battle_end: i64,
    pub last_poison: i64,
    pub players: BTreeMap<i64, Player>,
    pub chests: BTreeMap<i64, Chest>,
    pub eliminated_teams: Vec<i64>,
    pub zone: Vec<ZoneEvent>,
    pub shrinks: Vec<ZoneShrink>,
    pub zone_published: i64,
    pub channels: Vec<ReviveChannel>,
    pub next_guid: i64,
    pub next_chest: i64,
    pub frozen: Option<Vec<ro3_db::OnePieceSettlement>>,
    pub settled: bool,
    pub retry_at: i64,
}

#[derive(Debug, Default)]
pub struct Runtime {
    pub queue: HashMap<i32, Vec<(u64, i64)>>,
    pub groups: HashMap<u64, Vec<(u64, i64)>>,
    pub matches: HashMap<i64, Match>,
    pub by_session: HashMap<u64, i64>,
}

pub fn shape(data: &GameData) -> Option<(usize, usize)> {
    let row = data.row("EatChickenMatchConfig", i64::from(ENTRY))?;
    let players = int(row, "_kStartQuantity");
    let team = int(row, "_kTeamQuantity");
    (players > team && players > 0 && team > 0 && players % team == 0)
        .then_some((players as usize, team as usize))
}

pub fn schedule_open(data: &GameData, now: i64, offset: i64, server_open: i64) -> bool {
    let Some(row) = data.row("TimeLimitConfig", 114) else {
        return false;
    };
    let (Some(start), Some(end)) = (
        row.get("_iWeekStart").and_then(int_value),
        row.get("_iWeekEnd").and_then(int_value),
    ) else {
        return false;
    };
    if start < 0 || end <= start {
        return false;
    }
    let local_day = now.saturating_add(offset).div_euclid(86_400);
    let monday = local_day.saturating_sub((local_day + 3).rem_euclid(7));
    let mut monday_unix = monday.saturating_mul(86_400).saturating_sub(offset);
    if monday_unix.saturating_add(start) < server_open
        && monday_unix.saturating_add(end) > server_open
    {
        monday_unix = monday_unix.saturating_sub(604_800);
    }
    (monday_unix.saturating_add(start)..monday_unix.saturating_add(end)).contains(&now)
}

pub fn rank_floor(data: &GameData, rank: i32) -> i64 {
    (1..rank.max(1))
        .filter_map(|previous| data.row("EatChickenLevelConfig", i64::from(previous)))
        .filter(|row| int(row, "_iUpgradesClear") == 1)
        .map(|row| int(row, "_iPointLimit"))
        .sum()
}

pub fn next_score(
    data: &GameData,
    state: &State,
    match_id: i64,
    won: bool,
    actual_victory: bool,
) -> Option<(State, i64, i64, i32, i32, i64)> {
    if state.chicken_settled.contains(&match_id) {
        return None;
    }
    let mut next = state.clone();
    next.chicken_settled.insert(match_id);
    next.chicken_matches = next.chicken_matches.saturating_add(1);
    let level = data.row("EatChickenLevelConfig", i64::from(state.chicken_rank));
    let limit = level.map_or(100, |row| int(row, "_iPointLimit"));
    let compensate = level.map_or(10, |row| int(row, "_iCompensate"));
    let floor = rank_floor(data, state.chicken_rank);
    let old_total = if state.chicken_score < floor {
        floor.saturating_add(state.chicken_score)
    } else {
        state.chicken_score
    };
    let delta = if won {
        limit
    } else if actual_victory {
        -compensate
    } else {
        0
    };
    next.chicken_score = floor.max(old_total.saturating_add(delta));
    if limit > 0
        && next.chicken_score.saturating_sub(floor) >= limit
        && data
            .row(
                "EatChickenLevelConfig",
                i64::from(next.chicken_rank.saturating_add(1)),
            )
            .is_some()
    {
        next.chicken_rank = next.chicken_rank.saturating_add(1);
    }
    let score = next.chicken_score;
    let new_rank = next.chicken_rank;
    let added = score.saturating_sub(old_total);
    Some((next, added, old_total, state.chicken_rank, new_rank, score))
}

impl Match {
    pub fn new(instance_id: i64, opened: i64, players: Vec<Player>, team_size: usize) -> Self {
        let now = crate::now_ms() as i64;
        Self {
            instance_id,
            opened,
            stage: 0,
            stage_started: now,
            stage_end: now + 13_000 + STAGE_MS[0],
            battle_start: 0,
            battle_end: 0,
            last_poison: 0,
            players: players
                .into_iter()
                .enumerate()
                .map(|(index, mut player)| {
                    player.team_index = (index % team_size) as i32;
                    (player.role_id, player)
                })
                .collect(),
            chests: BTreeMap::new(),
            eliminated_teams: Vec::new(),
            zone: Vec::new(),
            shrinks: Vec::new(),
            zone_published: -1,
            channels: Vec::new(),
            next_guid: 1,
            next_chest: 1,
            frozen: None,
            settled: false,
            retry_at: 0,
        }
    }

    pub fn player(&self, role: i64) -> Option<&Player> {
        self.players.get(&role)
    }

    pub fn player_mut(&mut self, role: i64) -> Option<&mut Player> {
        self.players.get_mut(&role)
    }

    pub fn team(&self, team: i64) -> impl Iterator<Item = &Player> {
        self.players
            .values()
            .filter(move |player| player.team == team)
    }

    pub fn standing_teams(&self) -> Vec<i64> {
        let mut teams = self
            .players
            .values()
            .filter(|player| !player.gave_up && player.eliminated == 0)
            .map(|player| player.team)
            .collect::<Vec<_>>();
        teams.sort_unstable();
        teams.dedup();
        teams
    }

    pub fn winner(&self, now: i64) -> (i64, Option<i64>, bool) {
        let standing = self.standing_teams();
        if standing.len() == 1 {
            return (standing[0], self.best_player(standing[0]), true);
        }
        if now < self.battle_end {
            return (0, None, false);
        }
        let mut ranked = standing
            .iter()
            .map(|team| {
                let members = self.team(*team).collect::<Vec<_>>();
                let alive = members
                    .iter()
                    .filter(|player| player.eliminated == 0 && !player.gave_up)
                    .count();
                let kills = members.iter().map(|player| player.kills).sum::<i64>();
                let damage = members.iter().map(|player| player.damage).sum::<i64>();
                (*team, alive, kills, damage)
            })
            .collect::<Vec<_>>();
        ranked.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| b.2.cmp(&a.2))
                .then_with(|| b.3.cmp(&a.3))
                .then_with(|| a.0.cmp(&b.0))
        });
        if ranked.is_empty() {
            return (0, None, true);
        }
        let team = ranked[0].0;
        (team, self.best_player(team), true)
    }

    pub fn best_player(&self, team: i64) -> Option<i64> {
        self.team(team)
            .filter(|player| !player.gave_up)
            .max_by(|a, b| {
                a.kills
                    .cmp(&b.kills)
                    .then_with(|| a.damage.cmp(&b.damage))
                    .then_with(|| b.role_id.cmp(&a.role_id))
            })
            .map(|player| player.role_id)
    }

    pub fn ranks(&self, _now: i64) -> BTreeMap<i64, i32> {
        let mut order = self
            .standing_teams()
            .into_iter()
            .map(|team| {
                let alive = self
                    .team(team)
                    .filter(|player| player.eliminated == 0 && !player.gave_up)
                    .count();
                let kills = self.team(team).map(|player| player.kills).sum::<i64>();
                let damage = self.team(team).map(|player| player.damage).sum::<i64>();
                (team, alive, kills, damage)
            })
            .collect::<Vec<_>>();
        order.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| b.2.cmp(&a.2))
                .then_with(|| b.3.cmp(&a.3))
                .then_with(|| a.0.cmp(&b.0))
        });
        let mut ranked = order.into_iter().map(|row| row.0).collect::<Vec<_>>();
        for team in self.eliminated_teams.iter().rev() {
            if !ranked.contains(team) {
                ranked.push(*team);
            }
        }
        for team in self.players.values().map(|player| player.team) {
            if !ranked.contains(&team) {
                ranked.push(team);
            }
        }
        ranked.sort_unstable();
        ranked.dedup();
        ranked
            .into_iter()
            .enumerate()
            .map(|(index, team)| (team, index as i32 + 1))
            .collect()
    }
}

impl Runtime {
    pub fn match_id(&self, session_id: u64) -> Option<i64> {
        self.by_session.get(&session_id).copied()
    }
}

fn error(code: i64) -> ro3_proto::romsg::ExtraValueData {
    ExtraValueData {
        long_value: code,
        ..Default::default()
    }
}

impl crate::LoopState {
    pub(crate) fn survivor_admission(&self, session_id: u64) -> i32 {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return crate::ERROR_PARAMETER;
        };
        let data = self.world_data.data();
        if shape(data).is_none()
            || !schedule_open(
                data,
                crate::now_secs() as i64,
                self.config.utc_offset_seconds,
                self.config.server_open_time_secs as i64,
            )
            || role.row.level < 49
            || !self.role_function_open(role, 65)
        {
            return 2057;
        }
        if role.dead
            || role.scene_loading
            || role.instance_id != 0
            || self.survivor.match_id(session_id).is_some()
        {
            return crate::rift::ERROR_DUNGEON_BUSY;
        }
        if self.dungeon_match_by_session.contains_key(&session_id)
            || self.dungeon_queue_by_session.contains_key(&session_id)
            || self.casual_match(session_id).is_some()
        {
            return crate::rift::ERROR_DUNGEON_BUSY;
        }
        0
    }

    pub(crate) fn sync_chicken_profile(&mut self, session_id: u64, login: bool) {
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return;
        };
        let Some(state) = self.timed_battle.get(&role_id) else {
            return;
        };
        let info = DbChickenInfo {
            ro3_define_sync_version: 9998,
            rank_id: state.chicken_rank,
            chicken_times: state.chicken_matches,
            exit_match_times: state.chicken_exit_matches,
            skill_library: state
                .chicken_skill_library
                .iter()
                .map(|(id, value)| (*id, *value))
                .collect(),
            career_library: state
                .chicken_career_library
                .iter()
                .map(|(id, value)| (*id, *value))
                .collect(),
            career_records: state
                .chicken_career_records
                .iter()
                .map(|(id, record)| {
                    (
                        *id,
                        DbChickenCareerRecord {
                            use_times: record.use_times,
                            first_place_count: record.first_place_count,
                            max_record_values: record
                                .max_record_values
                                .iter()
                                .map(|(key, value)| (*key, *value))
                                .collect(),
                        },
                    )
                })
                .collect(),
            ..Default::default()
        };
        if login {
            let mut first = info.clone();
            first.skill_library.insert(0, 0);
            first.career_library.insert(0, 0);
            first.statistics_time.insert(0, 0);
            first.update_data.insert(0, Default::default());
            first.career_records.insert(0, Default::default());
            first.season_statistic.insert(0, Default::default());
            first.solo_statistics_time.insert(0, 0);
            self.send_game(session_id, 5003, &first);
        }
        self.send_game(session_id, 5003, &info);
    }

    pub(crate) fn chicken_skill_allowed(&self, session_id: u64, skill: i32) -> Option<bool> {
        let instance = self.survivor.match_id(session_id)?;
        let state = self.survivor.matches.get(&instance)?;
        let role_id = self.sessions.get(&session_id)?.role.as_ref()?.row.id;
        let player = state.player(role_id)?;
        if state.stage < 1 || player.career == 0 {
            return None;
        }
        let data = self.world_data.data();
        let career = data.row("EatChickenGameCareer", i64::from(player.career))?;
        if ["_iNormalSkillId", "_iTalentSkillId", "_iDefaultSkillId"]
            .into_iter()
            .any(|field| int(career, field) as i32 == skill)
            || CAREER_SKILLS
                .iter()
                .any(|(id, extra)| *id == player.career && *extra == skill)
        {
            return Some(true);
        }
        Some(player.skills.values().any(|guid| {
            player
                .pack
                .get(guid)
                .and_then(|item| data.row("EatChickenItemConfig", i64::from(item.entry)))
                .is_some_and(|row| int(row, "_iSkill") as i32 == skill)
        }))
    }

    fn survivor_session(&self, session_id: u64) -> Option<(i64, i64)> {
        let instance = self.survivor.match_id(session_id)?;
        let role_id = self.sessions.get(&session_id)?.role.as_ref()?.row.id;
        self.survivor.matches.get(&instance)?.player(role_id)?;
        Some((instance, role_id))
    }

    fn survivor_can_act(&self, instance: i64, role_id: i64) -> i32 {
        let Some(state) = self.survivor.matches.get(&instance) else {
            return crate::ERROR_UNKNOWN;
        };
        let Some(session) = self.role_owner.get(&role_id).copied() else {
            return crate::ERROR_UNKNOWN;
        };
        let Some(live) = self
            .sessions
            .get(&session)
            .and_then(|session| session.role.as_ref())
        else {
            return crate::ERROR_UNKNOWN;
        };
        if state.settled || state.stage != 3 {
            2057
        } else if live.dead
            || state
                .player(role_id)
                .is_none_or(|player| player.state != RoundRoleStatus::InWar as i32)
        {
            3012
        } else {
            0
        }
    }

    fn survivor_chest_error(&self, instance: i64, role_id: i64, uid: i64) -> i32 {
        let Some(state) = self.survivor.matches.get(&instance) else {
            return crate::ERROR_UNKNOWN;
        };
        let Some(chest) = state.chests.get(&uid) else {
            return crate::npc::ERROR_NPC_MISSING;
        };
        let Some(session) = self.role_owner.get(&role_id).copied() else {
            return crate::ERROR_UNKNOWN;
        };
        let Some(live) = self
            .sessions
            .get(&session)
            .and_then(|session| session.role.as_ref())
        else {
            return crate::ERROR_UNKNOWN;
        };
        if crate::distance_xz(live.pos, chest.pos) > PICKUP_REACH {
            crate::npc::ERROR_NPC_TOO_FAR
        } else {
            0
        }
    }

    pub(crate) fn survivor_chest_interact(&mut self, session_id: u64, body: &[u8]) -> bool {
        let Ok(req) = ro3_proto::romsg::NpcInteractionReq::decode(body) else {
            return false;
        };
        let Some((instance, role_id)) = self.survivor_session(session_id) else {
            return false;
        };
        if !self
            .survivor
            .matches
            .get(&instance)
            .is_some_and(|state| state.chests.contains_key(&req.npc_uid))
        {
            return false;
        }
        let result = self.survivor_chest_error(instance, role_id, req.npc_uid);
        self.send_game(
            session_id,
            crate::npc::INTERACTION,
            &NpcInteractionRsp {
                result,
                req: Some(req),
            },
        );
        true
    }

    pub(crate) fn survivor_entity(
        &self,
        instance: i64,
        entity: crate::aoi::Entity,
        now: u64,
    ) -> Option<EntityBase> {
        let crate::aoi::Entity::Npc(uid) = entity else {
            return None;
        };
        let chest = self.survivor.matches.get(&instance)?.chests.get(&uid)?;
        let mut items = HashMap::new();
        for item in chest.items.values() {
            items.insert(item.guid, wire_item(item));
        }
        Some(EntityBase {
            uuid: uid as u64,
            entity_template_id: chest.npc as u64,
            entity_type: 2,
            name: chest.name.clone(),
            entity_camp: 3,
            face: chest.face,
            state: EntityState::Alive as i32,
            notify_type: entity_base::NotifyType::All as i32,
            chicken_chest_info: Some(ChickenChestInfo {
                items,
                is_opened: chest.opened,
                quality: chest.quality,
            }),
            movement_info: Some(MovementInfo {
                pos: Some(Vec3 {
                    x: chest.pos[0],
                    y: chest.pos[1],
                    z: chest.pos[2],
                }),
                face: chest.face,
                server_time: now as i64,
                move_type: MovementType::MoveTypeNone as i32,
                ..Default::default()
            }),
            ..Default::default()
        })
    }

    pub(crate) fn survivor_candidates(&self, instance: i64) -> Vec<crate::aoi::Candidate> {
        self.survivor
            .matches
            .get(&instance)
            .map(|state| {
                state
                    .chests
                    .values()
                    .map(|chest| crate::aoi::Candidate {
                        entity: crate::aoi::Entity::Npc(chest.uid),
                        pos: chest.pos,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn survivor_round(&self, instance: i64, role_id: i64) -> Option<RoundDungeonInfo> {
        let state = self.survivor.matches.get(&instance)?;
        let me = state.player(role_id)?;
        let data = self.world_data.data();
        let now = crate::now_ms() as i64;
        let mut info = RoundDungeonInfo {
            ro3_define_sync_version: 9998,
            team_id: me.team,
            career_id: me.career,
            pack_weight: pack_weight(data, me),
            free_relife_count_left: me.free_relife,
            ..Default::default()
        };
        for mate in state.team(me.team) {
            let live = self
                .role_owner
                .get(&mate.role_id)
                .and_then(|session| self.sessions.get(session))
                .and_then(|session| session.role.as_ref());
            let battle_attr = live.map_or_else(HashMap::new, |live| {
                [
                    (
                        ro3_data::stats::attr::MAX_HP,
                        property_i64(&live.properties, ro3_data::stats::attr::MAX_HP),
                    ),
                    (
                        ro3_data::stats::attr::HP,
                        if live.dead { 0 } else { live.hp },
                    ),
                ]
                .into_iter()
                .collect()
            });
            info.team_member_info.insert(
                mate.role_id,
                RoundTeamMemberInfo {
                    member_guid: mate.role_id,
                    career: mate.career,
                    battle_attr,
                    pos: live.map(|live| Vec3 {
                        x: live.pos[0],
                        y: live.pos[1],
                        z: live.pos[2],
                    }),
                    state: mate.state,
                    team_index: mate.team_index,
                    in_area_id: 0,
                },
            );
        }
        info.item_cd_expire_time = me
            .cooldowns
            .iter()
            .filter(|(_, until)| **until > now)
            .map(|(entry, until)| (*entry, *until))
            .collect();
        let mut chicken = ChickenDungeonInfo {
            chicken_open_time: if state.battle_start > 0 {
                state.battle_start
            } else {
                0
            },
            ..Default::default()
        };
        chicken.skills.insert(0, 0);
        chicken.items.insert(0, 0);
        chicken.equips.insert(0, 0);
        chicken
            .skills
            .extend(me.skills.iter().map(|(slot, guid)| (*slot, *guid)));
        chicken
            .items
            .extend(me.items.iter().map(|(slot, entry)| (*slot, *entry)));
        chicken
            .equips
            .extend(me.equips.iter().map(|(slot, guid)| (*slot, *guid)));
        chicken.identity_cards = me
            .cards
            .iter()
            .map(|(owner, guid)| (*owner, *guid))
            .collect();
        info.extend_info = Some(RoundDungeonExtendInfo {
            chicken_dungeon_info: Some(chicken),
        });
        info.pack_infos.insert(
            0,
            wire_item(&Item {
                guid: 0,
                entry: 0,
                stack: 0,
                owner_id: 0,
                owner_name: String::new(),
            }),
        );
        for item in me.pack.values() {
            info.pack_infos.insert(item.guid, wire_item(item));
        }
        Some(info)
    }

    pub(crate) fn survivor_sync_round(&self, session_id: u64) {
        let Some((instance, role_id)) = self.survivor_session(session_id) else {
            return;
        };
        let Some(info) = self.survivor_round(instance, role_id) else {
            return;
        };
        self.send_game(session_id, ROUND_SYNC, &info);
    }

    fn survivor_team_sync(&self, instance: i64, team: i64) {
        let Some(state) = self.survivor.matches.get(&instance) else {
            return;
        };
        let sessions = state
            .team(team)
            .filter_map(|player| self.role_owner.get(&player.role_id).copied())
            .collect::<Vec<_>>();
        for session in sessions {
            self.survivor_sync_round(session);
        }
    }

    fn survivor_base_info(&self, instance: i64) -> Option<DungeonBaseInfoNotify> {
        let state = self.survivor.matches.get(&instance)?;
        let team_count = state
            .players
            .values()
            .map(|player| player.team)
            .collect::<HashSet<_>>()
            .len() as i32;
        let mut init = ChickenInitData {
            team_count,
            team_member_count: state
                .players
                .values()
                .filter(|player| player.team == 1)
                .count() as i32,
            match_entry: ENTRY,
            ..Default::default()
        };
        init.player_to_team_id = state
            .players
            .values()
            .map(|player| (player.role_id, player.team))
            .collect();
        let stage = state.stage.max(0);
        Some(DungeonBaseInfoNotify {
            dungeon_entry: SCENE,
            dungeon_id: instance,
            stage,
            init_data: Some(ro3_proto::romsg::DungeonInitData {
                chicken_init_data: Some(init),
                ..Default::default()
            }),
            change_type: ro3_proto::romsg::dungeon_base_info_notify::EChangeType::All as i32,
            stage_module_data: Some(DungeonStageModuleData {
                map_state: stage,
                stage,
                stage_start_time: state.stage_started,
                stage_end_time: state.stage_end,
                map_state_start_time: state.stage_started,
                map_state_end_time: state.stage_end,
                ..Default::default()
            }),
            vars: survivor_vars(state),
            ..Default::default()
        })
    }

    pub(crate) fn survivor_scene_loaded(&mut self, session_id: u64) {
        let Some((instance, role_id)) = self.survivor_session(session_id) else {
            return;
        };
        self.survivor_sync_round(session_id);
        if let Some(base) = self.survivor_base_info(instance) {
            self.send_game(session_id, crate::msg_id::DUNGEON_BASE_INFO, &base);
        }
        if let Some(team) = self
            .survivor
            .matches
            .get(&instance)
            .and_then(|state| state.player(role_id))
            .map(|player| player.team)
        {
            self.survivor_team_sync(instance, team);
        }
    }

    pub(crate) fn survivor_select_career(&mut self, session_id: u64, body: &[u8]) -> bool {
        let Ok(req) = SelectRoleCareerReq::decode(body) else {
            return true;
        };
        let Some((instance, role_id)) = self.survivor_session(session_id) else {
            return true;
        };
        let valid = self
            .survivor
            .matches
            .get(&instance)
            .is_some_and(|state| state.stage == 0)
            && self
                .world_data
                .data()
                .row("EatChickenGameCareer", i64::from(req.career))
                .is_some_and(|row| int(row, "_iIsShow") == 1);
        if valid {
            if let Some(player) = self
                .survivor
                .matches
                .get_mut(&instance)
                .and_then(|state| state.player_mut(role_id))
            {
                player.career = req.career;
            }
        }
        self.send_game(
            session_id,
            SELECT_CAREER,
            &SelectRoleCareerResp {
                result: if valid { 0 } else { crate::ERROR_PARAMETER },
                career: if valid { req.career } else { 0 },
            },
        );
        true
    }

    pub(crate) fn survivor_select_position(&mut self, session_id: u64, body: &[u8]) -> bool {
        let Ok(req) = SelectRolePositionReq::decode(body) else {
            return true;
        };
        let Some((instance, role_id)) = self.survivor_session(session_id) else {
            return true;
        };
        let valid = self
            .survivor
            .matches
            .get(&instance)
            .is_some_and(|state| state.stage == 2)
            && (MAP_MIN..=MAP_MAX).contains(&req.position_x)
            && (MAP_MIN..=MAP_MAX).contains(&req.position_y)
            && (req.position_x != 392 || req.position_y != 56);
        if valid {
            if let Some(state) = self.survivor.matches.get_mut(&instance) {
                let order = state
                    .players
                    .values()
                    .map(|player| player.pick_order)
                    .max()
                    .unwrap_or(0)
                    .saturating_add(1);
                if let Some(player) = state.player_mut(role_id) {
                    player.land = [req.position_x, req.position_y];
                    player.land_chosen = true;
                    player.pick_order = order;
                    let team = player.team;
                    self.survivor_team_sync(instance, team);
                }
            }
        }
        self.send_game(
            session_id,
            SELECT_POSITION,
            &SelectRolePositionResp {
                result: if valid { 0 } else { crate::ERROR_PARAMETER },
                position_x: req.position_x,
                position_y: req.position_y,
            },
        );
        true
    }

    pub(crate) async fn start_survivor_match(
        &mut self,
        session_id: u64,
        req: ro3_proto::romsg::StartMatchReq,
    ) -> Result<(), String> {
        let data = self.world_data.data().clone();
        let Some((_maximum, team_size)) = shape(&data) else {
            self.send_game(
                session_id,
                crate::msg_id::DUNGEON_MATCH_START,
                &StartMatchResp {
                    result: crate::ERROR_PARAMETER,
                    match_entry_id: req.match_entry_id,
                    match_data: req.match_data,
                    ..Default::default()
                },
            );
            return Ok(());
        };
        let mut members = Vec::new();
        let mut result = if req.operate_id != 0
            || req
                .match_data
                .as_ref()
                .is_some_and(|data| data.multi_dungeon.is_some())
        {
            crate::ERROR_PARAMETER
        } else {
            self.survivor_admission(session_id)
        };
        let role_id = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id);
        if let Some(role_id) = role_id {
            if let Some(party) = self.parties.team_of(role_id) {
                if result == 0 {
                    result = if party.leader != role_id {
                        crate::ERROR_PARAMETER
                    } else if party.members.len() > team_size {
                        6754
                    } else {
                        0
                    };
                }
                for member in &party.members {
                    let Some(member_session) = self.role_owner.get(&member.guid).copied() else {
                        continue;
                    };
                    let leader_scene = self
                        .sessions
                        .get(&session_id)
                        .and_then(|session| session.role.as_ref())
                        .map(|role| role.scene);
                    if self
                        .sessions
                        .get(&member_session)
                        .and_then(|session| session.role.as_ref())
                        .is_some_and(|role| Some(role.scene) == leader_scene)
                    {
                        members.push((member_session, member.guid));
                    }
                }
                result = result.max(if members.is_empty() {
                    crate::ERROR_PARAMETER
                } else {
                    0
                });
            } else {
                members.push((session_id, role_id));
            }
        }
        for (member, _) in &members {
            if result == 0 {
                result = self.survivor_admission(*member);
            }
        }
        let now = crate::now_secs() as i64;
        for (member, _) in &members {
            self.send_game(
                *member,
                crate::msg_id::DUNGEON_MATCH_START,
                &StartMatchResp {
                    result,
                    match_entry_id: ENTRY,
                    match_data: req.match_data.clone(),
                    match_start_time: if result == 0 { now } else { 0 },
                },
            );
        }
        if result != 0 {
            return Ok(());
        }
        let waiting = self.survivor.queue.entry(ENTRY).or_default();
        for member in &members {
            if !waiting.contains(member) {
                waiting.push(*member);
            }
        }
        if members.len() > 1 {
            for member in &members {
                self.survivor.groups.insert(member.0, members.clone());
            }
        }
        self.survivor_notify_queue();
        self.survivor_try_form().await;
        Ok(())
    }

    fn survivor_notify_queue(&mut self) {
        let waiting = self.survivor.queue.get(&ENTRY).cloned().unwrap_or_default();
        let Some((maximum, _)) = shape(self.world_data.data()) else {
            return;
        };
        let notice = queue_notify(waiting.len(), maximum);
        for (session, _) in waiting {
            self.send_game(session, 82677, &notice);
        }
    }

    fn survivor_pack(
        waiting: &[(u64, i64)],
        groups: &HashMap<u64, Vec<(u64, i64)>>,
        maximum: usize,
        team_size: usize,
    ) -> Option<Vec<(u64, i64)>> {
        if waiting.len() < maximum {
            return None;
        }
        let mut teams = vec![Vec::new(); maximum / team_size];
        let mut packed = waiting
            .iter()
            .map(|member| {
                groups
                    .get(&member.0)
                    .cloned()
                    .unwrap_or_else(|| vec![*member])
            })
            .collect::<Vec<_>>();
        packed.sort_by_key(|group| (std::cmp::Reverse(group.len()), group.clone()));
        let mut seen = HashSet::new();
        for group in packed {
            if group.iter().any(|member| !waiting.contains(member)) || !seen.insert(group.clone()) {
                continue;
            }
            if let Some(team) = teams
                .iter_mut()
                .find(|team| team.len() + group.len() <= team_size)
            {
                team.extend(group);
            }
            if teams.iter().all(|team| team.len() == team_size) {
                return Some(teams.into_iter().flatten().collect());
            }
        }
        None
    }

    async fn survivor_try_form(&mut self) {
        let Some((maximum, team_size)) = shape(self.world_data.data()) else {
            return;
        };
        let waiting = self.survivor.queue.get(&ENTRY).cloned().unwrap_or_default();
        let Some(packed) = Self::survivor_pack(&waiting, &self.survivor.groups, maximum, team_size)
        else {
            return;
        };
        let chosen = packed.iter().copied().collect::<HashSet<_>>();
        self.survivor.queue.insert(
            ENTRY,
            waiting
                .into_iter()
                .filter(|member| !chosen.contains(member))
                .collect(),
        );
        for member in chosen {
            self.survivor.groups.remove(&member.0);
        }
        let opened = crate::now_secs() as i64;
        let state = DungeonMatch {
            entry: ENTRY,
            scene: SCENE,
            source_scene: 0,
            multi: 0,
            mark: 0,
            data: ro3_proto::romsg::MatchData {
                chicken: Some(ro3_proto::romsg::ChickenMatchData::default()),
                match_entry_id: i64::from(ENTRY),
                multi_dungeon: None,
            },
            members: packed,
            ready: HashSet::new(),
            deadline_ms: crate::now_ms().saturating_add(30_000),
            start_time: opened,
        };
        self.survivor_notify_queue();
        self.insert_dungeon_match(state);
    }

    fn insert_dungeon_match(&mut self, state: crate::DungeonMatch) {
        let id = self.next_dungeon_match_id.saturating_add(1);
        self.next_dungeon_match_id = id;
        for (session, _) in &state.members {
            self.dungeon_match_by_session.insert(*session, id);
        }
        self.dungeon_matches.insert(id, state);
        self.broadcast_dungeon_ready(id);
    }

    pub(crate) async fn survivor_cancel(
        &mut self,
        session_id: u64,
        req: &ro3_proto::romsg::CancelMatchReq,
    ) -> bool {
        if req.match_entry_id != ENTRY {
            return false;
        }
        let queued = self
            .survivor
            .queue
            .get(&ENTRY)
            .is_some_and(|waiting| waiting.iter().any(|member| member.0 == session_id));
        let preparing = self.survivor.match_id(session_id).is_none()
            && self
                .dungeon_match_by_session
                .get(&session_id)
                .is_some_and(|id| {
                    self.dungeon_matches
                        .get(id)
                        .is_some_and(|state| state.entry == ENTRY)
                });
        self.send_game(
            session_id,
            crate::msg_id::DUNGEON_MATCH_CANCEL,
            &ro3_proto::romsg::CancelMatchResp {
                result: if queued || preparing {
                    0
                } else {
                    crate::ERROR_PARAMETER
                },
                match_entry_id: ENTRY,
                ..Default::default()
            },
        );
        if queued {
            let partners = self
                .survivor
                .groups
                .get(&session_id)
                .cloned()
                .unwrap_or_else(|| vec![(session_id, 0)]);
            if let Some(waiting) = self.survivor.queue.get_mut(&ENTRY) {
                waiting.retain(|member| !partners.contains(member));
            }
            for (partner, _) in partners {
                self.survivor.groups.remove(&partner);
                if partner != session_id {
                    self.send_game(
                        partner,
                        crate::msg_id::DUNGEON_MATCH_CANCEL_NOTIFY,
                        &ro3_proto::romsg::CancelMatchNotify {
                            match_entry_id: ENTRY,
                            manual_cancel: true,
                        },
                    );
                }
            }
            self.survivor_notify_queue();
        } else if preparing {
            self.cancel_session_dungeon_match(session_id, true);
        }
        true
    }

    pub(crate) async fn ready_survivor_match(
        &mut self,
        session_id: u64,
        req: ro3_proto::romsg::MatchReadyReq,
    ) {
        let Some(match_id) = self.dungeon_match_by_session.get(&session_id).copied() else {
            self.send_game(
                session_id,
                crate::msg_id::DUNGEON_MATCH_READY,
                &ro3_proto::romsg::MatchReadyResp {
                    result: crate::ERROR_PARAMETER,
                    match_entry_id: req.match_entry_id,
                    player_id: req.player_id,
                    is_ready: req.is_ready,
                },
            );
            return;
        };
        let role_id = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
            .unwrap_or(0);
        let valid = self.dungeon_matches.get(&match_id).is_some_and(|state| {
            state.entry == ENTRY && req.player_id == role_id && crate::now_ms() < state.deadline_ms
        });
        self.send_game(
            session_id,
            crate::msg_id::DUNGEON_MATCH_READY,
            &ro3_proto::romsg::MatchReadyResp {
                result: if valid { 0 } else { crate::ERROR_PARAMETER },
                match_entry_id: ENTRY,
                player_id: role_id,
                is_ready: req.is_ready,
            },
        );
        if !valid {
            return;
        }
        if !req.is_ready {
            self.fail_dungeon_match(match_id, session_id);
            return;
        }
        let Some(matched) = self.dungeon_matches.get_mut(&match_id) else {
            return;
        };
        matched.ready.insert(session_id);
        self.broadcast_dungeon_ready(match_id);
        if self
            .dungeon_matches
            .get(&match_id)
            .is_none_or(|state| state.ready.len() != state.members.len())
        {
            return;
        }
        let Some(state) = self.dungeon_matches.remove(&match_id) else {
            return;
        };
        for (session, _) in &state.members {
            self.dungeon_match_by_session.remove(session);
        }
        self.create_survivor_match(state).await;
    }

    async fn create_survivor_match(&mut self, state: DungeonMatch) {
        let Some((_, team_size)) = shape(self.world_data.data()) else {
            return;
        };
        let members = state.members.clone();
        let leader_scene = members
            .first()
            .and_then(|(session, _)| self.sessions.get(session))
            .and_then(|session| session.role.as_ref())
            .map(|role| role.scene);
        for (session, role) in &members {
            let admitted = self.survivor_admission(*session) == 0
                && self
                    .sessions
                    .get(session)
                    .and_then(|session| session.role.as_ref())
                    .is_some_and(|live| live.row.id == *role && Some(live.scene) == leader_scene);
            if !admitted {
                for (session, _) in &members {
                    self.send_game(
                        *session,
                        crate::msg_id::DUNGEON_MATCH_CANCEL_NOTIFY,
                        &CancelMatchNotify {
                            match_entry_id: ENTRY,
                            manual_cancel: false,
                        },
                    );
                }
                return;
            }
        }
        let Ok(instance) = self.roles.allocate_instance_id().await else {
            for (session, _) in &members {
                self.send_game(
                    *session,
                    crate::msg_id::DUNGEON_MATCH_CANCEL_NOTIFY,
                    &CancelMatchNotify {
                        match_entry_id: ENTRY,
                        manual_cancel: false,
                    },
                );
            }
            return;
        };
        self.next_instance_id = self.next_instance_id.max(instance);
        let opened = crate::now_secs() as i64;
        let players = members
            .iter()
            .enumerate()
            .filter_map(|(index, (session, role))| {
                let live = self
                    .sessions
                    .get(session)
                    .and_then(|session| session.role.as_ref())?;
                Some(Player {
                    role_id: *role,
                    session_id: *session,
                    name: live.row.name.clone(),
                    team: index as i64 / team_size as i64 + 1,
                    team_index: index as i32 % team_size as i32,
                    career: 0,
                    land: [392, 56],
                    land_chosen: false,
                    pick_order: 0,
                    pack: BTreeMap::new(),
                    skills: BTreeMap::new(),
                    equips: BTreeMap::new(),
                    items: BTreeMap::new(),
                    cards: BTreeMap::new(),
                    cooldowns: BTreeMap::new(),
                    state: RoundRoleStatus::InWar as i32,
                    free_relife: 1,
                    relife_until: 0,
                    relife_pos: [0.0; 2],
                    kills: 0,
                    assists: 0,
                    damage: 0,
                    injury: 0,
                    healing: 0,
                    deaths: 0,
                    eliminated: 0,
                    gave_up: false,
                    hit_by: BTreeMap::new(),
                    used_subtype: BTreeMap::new(),
                    opened_crates: HashSet::new(),
                    equip_quality: BTreeMap::new(),
                    cast_families: BTreeMap::new(),
                    heals: Vec::new(),
                })
            })
            .collect();
        let run = Match::new(instance, opened, players, team_size);
        self.survivor.matches.insert(instance, run);
        for (session, _) in &members {
            self.survivor.by_session.insert(*session, instance);
        }
        self.instance_started_ms.insert(instance, crate::now_ms());
        let Some(point) = self.world_data.map(SCENE).arrival() else {
            self.survivor.matches.remove(&instance);
            for (session, _) in &members {
                self.survivor.by_session.remove(session);
                self.send_game(
                    *session,
                    crate::msg_id::DUNGEON_MATCH_CANCEL_NOTIFY,
                    &CancelMatchNotify {
                        match_entry_id: ENTRY,
                        manual_cancel: false,
                    },
                );
            }
            return;
        };
        for (session, role) in &members {
            let raw = match self.roles.load_dungeon_state(*role).await {
                Ok(raw) => raw,
                Err(error) => {
                    warn!(session, role, %error, "Survivor return point load failed");
                    continue;
                }
            };
            let Some(live) = self
                .sessions
                .get(session)
                .and_then(|session| session.role.as_ref())
            else {
                continue;
            };
            let mut saved = match raw.as_deref() {
                Some(bytes) => match crate::dungeons::DungeonState::decode(bytes) {
                    Ok(saved) => saved,
                    Err(_) => continue,
                },
                None => crate::dungeons::DungeonState::default(),
            };
            saved.return_position = Some(crate::dungeons::DungeonReturnPosition {
                scene: live.scene,
                x: live.pos[0],
                y: live.pos[1],
                z: live.pos[2],
                face: live.face,
            });
            let Ok(encoded) = saved.encode() else {
                continue;
            };
            if let Err(error) = self
                .roles
                .save_dungeon_states(vec![(*role, raw, encoded)])
                .await
            {
                warn!(session, role, %error, "Survivor return point save failed");
            }
            self.cross_map_travel(*session, SCENE, point, instance);
        }
        let notify = ro3_proto::romsg::StartMatchNotify {
            match_entry_id: ENTRY,
            match_data: Some(state.data),
            ..Default::default()
        };
        for (session, _) in &members {
            self.send_game(*session, crate::msg_id::DUNGEON_MATCH_START_NOTIFY, &notify);
        }
    }

    fn survivor_current_circle(state: &Match, now: i64) -> ([f32; 2], f32, i32) {
        if state.shrinks.is_empty() {
            return ([ISLAND_X, ISLAND_Z], ISLAND_RADIUS, 0);
        }
        for (index, shrink) in state.shrinks.iter().enumerate() {
            if now < shrink.start {
                return (shrink.from, shrink.from_radius, index as i32);
            }
            if now < shrink.end {
                let ratio = (now.saturating_sub(shrink.start)) as f32
                    / shrink.end.saturating_sub(shrink.start).max(1) as f32;
                return (
                    [
                        shrink.from[0] + (shrink.to[0] - shrink.from[0]) * ratio,
                        shrink.from[1] + (shrink.to[1] - shrink.from[1]) * ratio,
                    ],
                    shrink.from_radius + (shrink.to_radius - shrink.from_radius) * ratio,
                    index as i32 + 1,
                );
            }
        }
        state
            .shrinks
            .last()
            .map(|last| (last.to, last.to_radius, state.shrinks.len() as i32))
            .unwrap_or(([ISLAND_X, ISLAND_Z], ISLAND_RADIUS, 0))
    }

    fn survivor_plan_zone(map: &ro3_data::MapWorld, state: &mut Match) {
        let mut center = [ISLAND_X, ISLAND_Z];
        let mut radius = ISLAND_RADIUS;
        let mut at = state.battle_start;
        state.zone.clear();
        state.shrinks.clear();
        state.zone_published = -1;
        for (index, (wait, shrink, target)) in ZONE_SCHEDULE.iter().copied().enumerate() {
            let room = (radius - target).max(0.0);
            let mut target_center = center;
            for _ in 0..20 {
                let angle = rand::thread_rng().gen_range(0.0..std::f32::consts::TAU);
                let distance = rand::thread_rng().gen_range(0.0_f32..1.0).sqrt() * room;
                target_center = [
                    center[0] + angle.cos() * distance,
                    center[1] + angle.sin() * distance,
                ];
                if map
                    .standable(MapPoint {
                        x: target_center[0],
                        y: 10.0,
                        z: target_center[1],
                        face: 0.0,
                    })
                    .x
                    .is_finite()
                {
                    break;
                }
            }
            let shrink_start = at.saturating_add(wait * 1000);
            let shrink_end = shrink_start.saturating_add(shrink * 1000);
            state.zone.push(ZoneEvent {
                at,
                var: POISON_COUNTDOWN,
                values: vec![
                    0,
                    at,
                    shrink_start,
                    (target_center[0] * 100.0).round() as i64,
                    (target_center[1] * 100.0).round() as i64,
                    target as i64,
                    1,
                ],
            });
            state.zone.push(ZoneEvent {
                at: shrink_start,
                var: POISON_SHRINK,
                values: vec![
                    0,
                    shrink_start,
                    shrink_end,
                    (center[0] * 100.0).round() as i64,
                    (center[1] * 100.0).round() as i64,
                    (target_center[0] * 100.0).round() as i64,
                    (target_center[1] * 100.0).round() as i64,
                    radius as i64,
                    target as i64,
                    index as i64 + 1,
                    ZONE_SCHEDULE.len() as i64,
                ],
            });
            state.shrinks.push(ZoneShrink {
                start: shrink_start,
                end: shrink_end,
                from: center,
                to: target_center,
                from_radius: radius,
                to_radius: target,
            });
            center = target_center;
            radius = target;
            at = shrink_end;
        }
    }

    fn survivor_spawn_crates(&mut self, instance: i64) {
        let Some((_, _)) = shape(self.world_data.data()) else {
            return;
        };
        let Some(count) = self
            .survivor
            .matches
            .get(&instance)
            .map(|state| state.players.len().saturating_mul(3).clamp(12, 150))
        else {
            return;
        };
        let weights = [
            (15000501, 30),
            (15000502, 22),
            (15000503, 16),
            (15000504, 11),
            (15000505, 8),
            (15000506, 6),
            (15000507, 4),
            (15000508, 2),
            (15000509, 1),
        ];
        let pools = [
            (15000501, 3001),
            (15000502, 3002),
            (15000503, 3003),
            (15000504, 3004),
            (15000505, 3005),
            (15000506, 3006),
            (15000507, 3007),
            (15000508, 3008),
            (15000509, 3009),
        ];
        for _ in 0..count {
            let pick =
                rand::thread_rng().gen_range(0..weights.iter().map(|row| row.1).sum::<i32>());
            let mut remaining = pick;
            let npc = weights
                .iter()
                .find(|(_, weight)| {
                    remaining -= weight;
                    remaining < 0
                })
                .map(|row| row.0)
                .unwrap_or(15000501);
            let pool = pools
                .iter()
                .find(|row| row.0 == npc)
                .map(|row| row.1)
                .unwrap_or(3001);
            let angle = rand::thread_rng().gen_range(0.0..std::f32::consts::TAU);
            let distance = rand::thread_rng().gen_range(0.0_f32..1.0).sqrt() * ISLAND_RADIUS * 0.9;
            let point = self.world_data.map(SCENE).standable(MapPoint {
                x: ISLAND_X + angle.cos() * distance,
                y: 10.0,
                z: ISLAND_Z + angle.sin() * distance,
                face: rand::thread_rng().gen_range(0.0..360.0),
            });
            let Some(mut chest) =
                self.survivor_make_chest(instance, npc, [point.x, point.y, point.z], point.face)
            else {
                return;
            };
            let rolled = survivor_roll_pool(self.world_data.data(), pool);
            let Some(state) = self.survivor.matches.get_mut(&instance) else {
                return;
            };
            for (entry, amount) in rolled {
                survivor_add_chest_item(&mut chest, entry, amount, &mut state.next_guid);
            }
            state.chests.insert(chest.uid, chest);
        }
    }

    fn survivor_make_chest(
        &mut self,
        instance: i64,
        npc: i32,
        pos: [f32; 3],
        face: f32,
    ) -> Option<Chest> {
        let state = self.survivor.matches.get_mut(&instance)?;
        state.next_chest = state.next_chest.saturating_add(1);
        let uid = CHEST_UID_BASE | state.next_chest;
        let name = self
            .world_data
            .data()
            .row("NPCConfig", i64::from(npc))
            .and_then(|row| row.get("_kName"))
            .and_then(|value| {
                value
                    .as_str()
                    .or_else(|| value.get("_kText").and_then(|value| value.as_str()))
            })
            .unwrap_or("Supply Crate")
            .to_owned();
        Some(Chest {
            uid,
            npc,
            name,
            pos,
            face,
            quality: if (15000501..=15000509).contains(&npc) {
                npc - 15000500
            } else {
                0
            },
            opened: false,
            items: BTreeMap::new(),
        })
    }

    fn survivor_chest_changed(&self, instance: i64, uid: i64) {
        let Some(chest) = self
            .survivor
            .matches
            .get(&instance)
            .and_then(|state| state.chests.get(&uid))
            .cloned()
        else {
            return;
        };
        if chest.items.is_empty() {
            return;
        }
        let Some(entity) =
            self.survivor_entity(instance, crate::aoi::Entity::Npc(uid), crate::now_ms())
        else {
            return;
        };
        self.broadcast_entity_at_instance(
            SCENE,
            instance,
            crate::aoi::Entity::Npc(uid),
            chest.pos,
            0,
            CHEST_CHANGE,
            &entity,
        );
    }

    fn survivor_send_picks(&self, instance: i64, only: Option<i64>) {
        let Some(state) = self.survivor.matches.get(&instance) else {
            return;
        };
        let mut notice = SelectRolePositionNotify::default();
        for player in state.players.values().filter(|player| player.land_chosen) {
            notice.infos.insert(
                player.role_id,
                ro3_proto::romsg::select_role_position_notify::SelectRolePositionInfo {
                    role_id: player.role_id,
                    position_x: player.land[0],
                    position_y: player.land[1],
                    player_num: 1,
                    op_id: player.pick_order,
                },
            );
        }
        if notice.infos.is_empty() {
            return;
        }
        for player in state
            .players
            .values()
            .filter(|player| only.is_none_or(|role| role == player.role_id))
        {
            if let Some(session) = self.role_owner.get(&player.role_id) {
                let message = if only.is_some()
                    || Some(player.team)
                        == only.and_then(|role| state.player(role).map(|player| player.team))
                {
                    82676
                } else {
                    82630
                };
                self.send_game(*session, message, &notice);
            }
        }
    }

    fn survivor_record_eliminations(&mut self, instance: i64) {
        let Some(state) = self.survivor.matches.get_mut(&instance) else {
            return;
        };
        let standing = state.standing_teams();
        let mut teams = state
            .players
            .values()
            .map(|player| player.team)
            .collect::<Vec<_>>();
        teams.sort_unstable();
        teams.dedup();
        for team in teams {
            if !standing.contains(&team) && !state.eliminated_teams.contains(&team) {
                state.eliminated_teams.push(team);
            }
        }
    }

    fn survivor_broadcast_vars(&self, instance: i64, vars: Vec<DungeonVar>) {
        if vars.is_empty() {
            return;
        }
        let notice = DungeonEventNotify {
            dungeon_entry: SCENE,
            event_type: DungeonEventType::DungeonEventDungeonVarChange as i32,
            vars,
            ..Default::default()
        };
        let sessions = self
            .survivor
            .matches
            .get(&instance)
            .map(|state| {
                state
                    .players
                    .values()
                    .filter_map(|player| self.role_owner.get(&player.role_id).copied())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for session in sessions {
            self.send_game(session, crate::msg_id::DUNGEON_EVENT, &notice);
        }
    }

    fn survivor_broadcast_base(&self, instance: i64) {
        let Some(base) = self.survivor_base_info(instance) else {
            return;
        };
        let sessions = self
            .survivor
            .matches
            .get(&instance)
            .map(|state| {
                state
                    .players
                    .values()
                    .filter_map(|player| self.role_owner.get(&player.role_id).copied())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for session in sessions {
            self.send_game(session, crate::msg_id::DUNGEON_BASE_INFO, &base);
        }
    }

    fn survivor_default_career(state: &Match, role_id: i64, data: &GameData) -> i32 {
        let Some(me) = state.player(role_id) else {
            return 101;
        };
        let mut shown = data
            .table("EatChickenGameCareer")
            .values()
            .filter(|row| int(row, "_iIsShow") == 1)
            .map(|row| int(row, "_iID") as i32)
            .collect::<Vec<_>>();
        shown.sort_unstable();
        let taken = state
            .team(me.team)
            .filter(|player| player.role_id != role_id)
            .map(|player| player.career)
            .collect::<HashSet<_>>();
        shown
            .into_iter()
            .find(|career| !taken.contains(career))
            .unwrap_or(101)
    }

    fn survivor_advance_stage(&mut self, instance: i64, now: u64) {
        let Some(stage) = self
            .survivor
            .matches
            .get(&instance)
            .map(|state| state.stage)
        else {
            return;
        };
        let mut changed = Vec::new();
        if let Some(state) = self.survivor.matches.get_mut(&instance) {
            state.stage += 1;
            state.stage_started = now as i64;
            state.stage_end = now as i64 + STAGE_MS[state.stage as usize];
            if state.stage == 1 {
                let roles = state.players.keys().copied().collect::<Vec<_>>();
                for role in roles {
                    if state.player(role).is_some_and(|player| player.career == 0) {
                        let career =
                            Self::survivor_default_career(state, role, self.world_data.data());
                        if let Some(player) = state.player_mut(role) {
                            player.career = career;
                        }
                    }
                    changed.push(role);
                }
            } else if state.stage == 3 {
                state.battle_start = now as i64;
                state.battle_end = now as i64 + STAGE_MS[3];
                state.last_poison = now as i64;
            }
        }
        for role in changed {
            if let Some(session) = self.role_owner.get(&role).copied() {
                if let Some(live) = self
                    .sessions
                    .get_mut(&session)
                    .and_then(|session| session.role.as_mut())
                {
                    live.hp = property_i64(&live.properties, ro3_data::stats::attr::MAX_HP).max(1);
                    live.sp = property_i64(&live.properties, ro3_data::stats::attr::MAX_SP).max(0);
                    live.dead = false;
                    set_property(&mut live.properties, ro3_data::stats::attr::HP, live.hp);
                    set_property(&mut live.properties, ro3_data::stats::attr::SP, live.sp);
                }
                self.publish_hp_sp(session);
            }
        }
        if stage == 1 {
            self.survivor_send_picks(instance, None);
        }
        if stage == 2 {
            let points = self
                .survivor
                .matches
                .get(&instance)
                .map(|state| {
                    state
                        .players
                        .values()
                        .map(|player| {
                            let point = if player.land_chosen {
                                self.world_data.map(SCENE).standable(MapPoint {
                                    x: player.land[0] as f32,
                                    y: 10.0,
                                    z: player.land[1] as f32,
                                    face: 0.0,
                                })
                            } else {
                                let team = state
                                    .team(player.team)
                                    .filter(|mate| mate.land_chosen)
                                    .min_by_key(|mate| mate.pick_order)
                                    .map(|mate| mate.land)
                                    .unwrap_or([430, 402]);
                                self.world_data.map(SCENE).standable(MapPoint {
                                    x: team[0] as f32 + player.team_index as f32 * 2.0,
                                    y: 10.0,
                                    z: team[1] as f32,
                                    face: 0.0,
                                })
                            };
                            (player.session_id, player.role_id, point)
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            for (session, role, point) in points {
                if let Some(live) = self
                    .sessions
                    .get_mut(&session)
                    .and_then(|session| session.role.as_mut())
                {
                    live.pos = [point.x, point.y, point.z];
                    live.face = point.face;
                    live.dead = false;
                    crate::mark_checkpoint_dirty(live);
                }
                self.send_game(
                    session,
                    crate::msg_id::MOVEMENT_CHANGE,
                    &crate::movement_at(
                        role,
                        [point.x, point.y, point.z],
                        point.face,
                        crate::MovementTransitionType::MoveTransForceTeleport,
                    ),
                );
                self.sync_aoi(session, true);
            }
            if let Some(state) = self.survivor.matches.get_mut(&instance) {
                Self::survivor_plan_zone(&self.world_data.map(SCENE), state);
            }
            self.survivor_spawn_crates(instance);
        }
        self.survivor_broadcast_base(instance);
        if let Some(state) = self.survivor.matches.get(&instance) {
            let vars = survivor_vars(state);
            let teams = state
                .players
                .values()
                .map(|player| player.team)
                .collect::<HashSet<_>>();
            self.survivor_broadcast_vars(instance, vars);
            for team in teams {
                self.survivor_team_sync(instance, team);
            }
        }
    }

    fn survivor_publish_zone(&mut self, instance: i64, now: i64) {
        let Some(due) = self.survivor.matches.get_mut(&instance).map(|state| {
            let mut due = Vec::new();
            while state.zone_published + 1 < state.zone.len() as i64
                && state.zone[state.zone_published.saturating_add(1) as usize].at <= now
            {
                state.zone_published += 1;
                let event = &state.zone[state.zone_published as usize];
                due.push(DungeonVar {
                    var_id: event.var,
                    vi64: event.values.clone(),
                    ..Default::default()
                });
            }
            due
        }) else {
            return;
        };
        self.survivor_broadcast_vars(instance, due);
    }

    pub(crate) async fn survivor_player_died(&mut self, session_id: u64) {
        let Some((instance, role_id)) = self.survivor_session(session_id) else {
            return;
        };
        let now = crate::now_ms() as i64;
        let mut snapshot = None;
        {
            let Some(state) = self.survivor.matches.get_mut(&instance) else {
                return;
            };
            if state.stage != 3 || state.settled {
                return;
            }
            let battle_start = state.battle_start;
            let Some(player) = state.player_mut(role_id) else {
                return;
            };
            player.deaths += 1;
            player.state = RoundRoleStatus::Death as i32;
            player.heals.clear();
            if !player.gave_up && player.free_relife > 0 && now < battle_start + FREE_RELIFE_MS {
                player.free_relife -= 1;
                player.relife_until = now + RELIFE_CHOOSE_MS;
                player.relife_pos = self
                    .sessions
                    .get(&session_id)
                    .and_then(|session| session.role.as_ref())
                    .map(|live| [live.pos[0], live.pos[2]])
                    .unwrap_or([ISLAND_X, ISLAND_Z]);
            } else {
                player.eliminated = now;
            }
            if player.eliminated > 0 {
                let position = self
                    .sessions
                    .get(&session_id)
                    .and_then(|session| session.role.as_ref())
                    .map(|live| live.pos)
                    .unwrap_or([ISLAND_X, 10.0, ISLAND_Z]);
                snapshot = Some((
                    position,
                    player.name.clone(),
                    std::mem::take(&mut player.pack),
                    player.gave_up,
                ));
            }
        }
        if let Some((pos, name, items, gave_up)) = snapshot {
            self.survivor_drop_belongings(instance, role_id, pos, &name, items, gave_up);
        }
        if let Some(state) = self.survivor.matches.get_mut(&instance) {
            state.channels.retain(|channel| {
                channel.reviver != role_id && !channel.targets.contains(&role_id)
            });
        }
        self.survivor_record_eliminations(instance);
        let Some((team, relife, pos, vars)) =
            self.survivor.matches.get(&instance).and_then(|state| {
                let player = state.player(role_id)?;
                Some((
                    player.team,
                    player.relife_until,
                    player.relife_pos,
                    survivor_vars(state),
                ))
            })
        else {
            return;
        };
        if relife > 0 {
            self.send_game(
                session_id,
                RELIFE_NOTIFY,
                &ro3_proto::romsg::ChickenRelifeNotify {
                    relife_end_time: relife,
                    position_x: pos[0] as i32,
                    position_y: pos[1] as i32,
                },
            );
        }
        self.survivor_team_sync(instance, team);
        self.survivor_broadcast_vars(instance, vars);
    }

    fn survivor_drop_belongings(
        &mut self,
        instance: i64,
        role_id: i64,
        pos: [f32; 3],
        name: &str,
        items: BTreeMap<i64, Item>,
        gave_up: bool,
    ) {
        if !items.is_empty() {
            if let Some(mut chest) = self.survivor_make_chest(instance, DEATH_CRATE, pos, 0.0) {
                if let Some(state) = self.survivor.matches.get_mut(&instance) {
                    for item in items.into_values() {
                        survivor_add_chest_item(
                            &mut chest,
                            item.entry,
                            item.stack,
                            &mut state.next_guid,
                        );
                    }
                    state.chests.insert(chest.uid, chest);
                }
            }
        }
        if !gave_up {
            if let Some(mut tag) =
                self.survivor_make_chest(instance, ID_TAG, [pos[0] + 1.0, pos[1], pos[2]], 0.0)
            {
                if let Some(state) = self.survivor.matches.get_mut(&instance) {
                    state.next_guid += 1;
                    let guid = state.next_guid;
                    tag.items.insert(
                        guid,
                        Item {
                            guid,
                            entry: ID_CARD,
                            stack: 1,
                            owner_id: role_id,
                            owner_name: name.to_owned(),
                        },
                    );
                    state.chests.insert(tag.uid, tag);
                }
            }
        }
    }

    pub(crate) fn survivor_kill(&mut self, killer_session: u64, victim_session: u64) {
        let Some((instance, killer)) = self.survivor_session(killer_session) else {
            return;
        };
        let Some((victim_instance, victim)) = self.survivor_session(victim_session) else {
            return;
        };
        if instance != victim_instance {
            return;
        }
        let now = crate::now_ms() as i64;
        let Some(state) = self.survivor.matches.get_mut(&instance) else {
            return;
        };
        let hit_by = state
            .player(victim)
            .map(|player| player.hit_by.clone())
            .unwrap_or_default();
        let victim_team = state.player(victim).map(|player| player.team).unwrap_or(0);
        let killer_team = state.player(killer).map(|player| player.team).unwrap_or(0);
        if victim_team == killer_team {
            return;
        }
        if state.player(killer).is_none() {
            return;
        }
        let assists = hit_by
            .iter()
            .filter(|(role, at)| **role != killer && now.saturating_sub(**at) <= 10_000)
            .filter_map(|(role, _)| state.player(*role).map(|player| (*role, player.team)))
            .filter(|(_, team)| *team != victim_team)
            .map(|(role, _)| role)
            .collect::<Vec<_>>();
        if let Some(victim_player) = state.player_mut(victim) {
            victim_player.hit_by.clear();
        }
        if let Some(killer_player) = state.player_mut(killer) {
            killer_player.kills += 1;
        }
        for assist in assists {
            if let Some(assist_player) = state.player_mut(assist) {
                assist_player.assists += 1;
            }
        }
    }

    pub(crate) fn survivor_hit_by(&mut self, session_id: u64, target_role: i64, amount: i64) {
        let Some((instance, attacker)) = self.survivor_session(session_id) else {
            return;
        };
        let now = crate::now_ms() as i64;
        if let Some(victim) = self
            .survivor
            .matches
            .get_mut(&instance)
            .and_then(|state| state.player_mut(target_role))
        {
            if attacker != target_role {
                victim.hit_by.insert(attacker, now);
                if amount > 0 {
                    victim.injury = victim.injury.saturating_add(amount);
                }
            }
        }
        if amount > 0 {
            if let Some(player) = self
                .survivor
                .matches
                .get_mut(&instance)
                .and_then(|state| state.player_mut(attacker))
            {
                player.damage = player.damage.saturating_add(amount);
            }
        }
    }

    pub(crate) fn survivor_healing(&mut self, session_id: u64, amount: i64) {
        let Some((instance, role)) = self.survivor_session(session_id) else {
            return;
        };
        if amount > 0 {
            if let Some(player) = self
                .survivor
                .matches
                .get_mut(&instance)
                .and_then(|state| state.player_mut(role))
            {
                player.healing = player.healing.saturating_add(amount);
            }
        }
    }

    pub(crate) fn survivor_enemies(&self, session_id: u64, target_session: u64) -> bool {
        let Some((instance, attacker)) = self.survivor_session(session_id) else {
            return false;
        };
        let Some((target_instance, target)) = self.survivor_session(target_session) else {
            return false;
        };
        instance == target_instance
            && self.survivor.matches.get(&instance).is_some_and(|state| {
                state.stage == 3
                    && state.player(attacker).map(|player| player.team)
                        != state.player(target).map(|player| player.team)
            })
    }

    pub(crate) fn survivor_match_attributes(&self, role_id: i64) -> Option<Vec<(i64, f64)>> {
        let instance = self.survivor.by_session.values().find(|instance| {
            self.survivor
                .matches
                .get(instance)
                .is_some_and(|state| state.player(role_id).is_some())
        })?;
        let state = self.survivor.matches.get(instance)?;
        let player = state.player(role_id)?;
        if state.stage < 1 || player.career == 0 {
            return None;
        }
        let data = self.world_data.data();
        let career = data.row("EatChickenGameCareer", i64::from(player.career))?;
        let mut attributes = ro3_data::pairs(career, "_iJobAttr");
        for guid in player.equips.values() {
            if let Some(item) = player
                .pack
                .get(guid)
                .and_then(|item| data.row("EatChickenItemConfig", i64::from(item.entry)))
            {
                attributes.extend(ro3_data::pairs(item, "_kAttribute"));
            }
        }
        Some(attributes)
    }

    pub(crate) async fn survivor_tick(&mut self) {
        let now = crate::now_ms() as i64;
        let instances = self
            .survivor
            .matches
            .iter()
            .filter(|(_, state)| !state.settled)
            .map(|(id, _)| *id)
            .collect::<Vec<_>>();
        for instance in instances {
            let Some((stage, stage_end)) = self
                .survivor
                .matches
                .get(&instance)
                .map(|state| (state.stage, state.stage_end))
            else {
                continue;
            };
            if stage < 3 && now >= stage_end {
                self.survivor_advance_stage(instance, now as u64);
            }
            let Some((stage, retry_at, last_poison)) = self
                .survivor
                .matches
                .get(&instance)
                .map(|state| (state.stage, state.retry_at, state.last_poison))
            else {
                continue;
            };
            if stage != 3 || retry_at > crate::now_secs() as i64 {
                continue;
            }
            self.survivor_publish_zone(instance, now);
            if now.saturating_sub(last_poison) >= 1000 {
                if let Some(state) = self.survivor.matches.get_mut(&instance) {
                    state.last_poison = now;
                }
                self.survivor_poison_tick(instance, now).await;
            }
            self.survivor_revive_tick(instance, now).await;
            let Some((winner, mvp, actual)) = self
                .survivor
                .matches
                .get(&instance)
                .map(|state| state.winner(now))
            else {
                continue;
            };
            if actual {
                self.survivor_finish(instance, winner, mvp, actual).await;
            }
        }
    }

    async fn survivor_poison_tick(&mut self, instance: i64, now: i64) {
        let Some(state) = self.survivor.matches.get(&instance) else {
            return;
        };
        let (center, radius, circle) = Self::survivor_current_circle(state, now);
        let strength = [500_i64, 700, 1000, 1300][(circle.min(3)) as usize];
        let victims = state
            .players
            .values()
            .filter_map(|player| {
                let session = self.role_owner.get(&player.role_id)?;
                let live = self.sessions.get(session)?.role.as_ref()?;
                let distance =
                    ((live.pos[0] - center[0]).powi(2) + (live.pos[2] - center[1]).powi(2)).sqrt();
                (!live.dead && player.eliminated == 0 && distance > radius).then_some((
                    player.session_id,
                    player.role_id,
                    property_i64(&live.properties, ro3_data::stats::attr::MAX_HP)
                        .saturating_mul(strength)
                        / 10_000,
                ))
            })
            .collect::<Vec<_>>();
        for (session, role, damage) in victims {
            self.apply_item_buffs(session, &[15999999], crate::now_ms());
            self.survivor_environment_damage(session, role, damage.max(1))
                .await;
        }
    }

    async fn survivor_revive_tick(&mut self, instance: i64, now: i64) {
        let Some(interrupted) = self.survivor.matches.get(&instance).map(|state| {
            state
                .channels
                .iter()
                .filter(|channel| {
                    self.role_owner
                        .get(&channel.reviver)
                        .and_then(|session| self.sessions.get(session))
                        .and_then(|session| session.role.as_ref())
                        .is_none_or(|live| {
                            live.dead
                                || ((live.pos[0] - channel.pos[0]).powi(2)
                                    + (live.pos[2] - channel.pos[1]).powi(2))
                                .sqrt()
                                    > 2.0
                        })
                })
                .cloned()
                .collect::<Vec<_>>()
        }) else {
            return;
        };
        for channel in interrupted {
            if let Some(state) = self.survivor.matches.get_mut(&instance) {
                state.channels.retain(|live| {
                    live.reviver != channel.reviver || live.started != channel.started
                });
            }
            let Some(sessions) = self.survivor.matches.get(&instance).and_then(|state| {
                let team = state.player(channel.reviver)?.team;
                Some(
                    state
                        .team(team)
                        .filter_map(|player| self.role_owner.get(&player.role_id).copied())
                        .collect::<Vec<_>>(),
                )
            }) else {
                continue;
            };
            let notice = ro3_proto::romsg::ChickenOtherRevivingNotify {
                reviver: channel.reviver,
                revive_start_time: channel.started,
                interrupted: true,
                be_revive_ids: channel.targets,
                revive_duration: RELIFE_CHANT_MS,
            };
            for session in sessions {
                self.send_game(session, REVIVING_NOTIFY, &notice);
            }
        }
        let due = self
            .survivor
            .matches
            .get(&instance)
            .map(|state| {
                state
                    .players
                    .values()
                    .filter(|player| player.relife_until > 0 && player.relife_until <= now)
                    .map(|player| (player.role_id, player.relife_pos))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for (role, pos) in due {
            let Some((center, radius, _)) = self
                .survivor
                .matches
                .get(&instance)
                .map(|state| Self::survivor_current_circle(state, now))
            else {
                break;
            };
            let distance = ((pos[0] - center[0]).powi(2) + (pos[1] - center[1]).powi(2)).sqrt();
            let pos = if distance <= radius { pos } else { center };
            if let Some(session) = self.role_owner.get(&role).copied() {
                self.survivor_revive_at(session, role, pos[0], pos[1]).await;
            }
        }
        let complete = self
            .survivor
            .matches
            .get(&instance)
            .map(|state| {
                state
                    .channels
                    .iter()
                    .filter(|channel| now >= channel.started + RELIFE_CHANT_MS)
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for channel in complete {
            if let Some(state) = self.survivor.matches.get_mut(&instance) {
                state.channels.retain(|live| {
                    live.reviver != channel.reviver || live.started != channel.started
                });
            }
            let Some(reviver) = self.role_owner.get(&channel.reviver).copied() else {
                continue;
            };
            for target in channel.targets {
                if let Some(session) = self.role_owner.get(&target).copied() {
                    self.survivor_revive_at(session, target, channel.pos[0], channel.pos[1])
                        .await;
                }
            }
            self.survivor_sync_round(reviver);
        }
    }

    async fn survivor_revive_at(&mut self, session_id: u64, role_id: i64, x: f32, z: f32) {
        let point = self.world_data.map(SCENE).standable(MapPoint {
            x,
            y: 10.0,
            z,
            face: 0.0,
        });
        if let Some(live) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            live.dead = false;
            live.revive_deadline_ms = 0;
            live.hp = property_i64(&live.properties, ro3_data::stats::attr::MAX_HP).max(1);
            live.sp = property_i64(&live.properties, ro3_data::stats::attr::MAX_SP).max(0);
            live.pos = [point.x, point.y, point.z];
            set_property(&mut live.properties, ro3_data::stats::attr::HP, live.hp);
            set_property(&mut live.properties, ro3_data::stats::attr::SP, live.sp);
            crate::mark_checkpoint_dirty(live);
        }
        if let Some(instance) = self.survivor.match_id(session_id) {
            let team = self
                .survivor
                .matches
                .get_mut(&instance)
                .and_then(|state| state.player_mut(role_id))
                .map(|player| {
                    player.relife_until = 0;
                    player.eliminated = 0;
                    player.state = RoundRoleStatus::InWar as i32;
                    player.team
                });
            if let Some(team) = team {
                self.survivor_team_sync(instance, team);
            }
        }
        self.publish_life_state(session_id, false);
        self.publish_hp_sp(session_id);
        self.send_revive_info(session_id, false);
        self.send_game(
            session_id,
            crate::msg_id::MOVEMENT_CHANGE,
            &crate::movement_at(
                role_id,
                [point.x, point.y, point.z],
                point.face,
                crate::MovementTransitionType::MoveTransForceTeleport,
            ),
        );
        self.send_game(
            session_id,
            RELIFE_NOTIFY,
            &ro3_proto::romsg::ChickenRelifeNotify::default(),
        );
        self.sync_aoi(session_id, true);
    }

    async fn survivor_environment_damage(&mut self, session_id: u64, role_id: i64, damage: i64) {
        let Some(live) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return;
        };
        let hp = live.hp.saturating_sub(damage).max(0);
        let Some(target) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        else {
            return;
        };
        let was_dead = target.dead;
        target.hp = hp;
        target.dead = hp == 0;
        set_property(&mut target.properties, ro3_data::stats::attr::HP, hp);
        if hp == 0 && !was_dead {
            target.revive_deadline_ms = 0;
        }
        let _ = target;
        self.publish_hp_sp(session_id);
        if hp == 0 && !was_dead {
            self.publish_life_state(session_id, true);
            self.survivor_player_died(session_id).await;
        }
        let _ = role_id;
    }

    async fn survivor_finish(
        &mut self,
        instance: i64,
        winner: i64,
        mvp: Option<i64>,
        actual_victory: bool,
    ) {
        let Some((roles, expected_players)) =
            self.survivor.matches.get(&instance).and_then(|state| {
                state.frozen.is_none().then(|| {
                    (
                        state.players.keys().copied().collect::<Vec<_>>(),
                        state.players.len(),
                    )
                })
            })
        else {
            return;
        };
        let end = crate::now_ms();
        let mut settlements = Vec::new();
        for role in roles {
            let won = actual_victory
                && self
                    .survivor
                    .matches
                    .get(&instance)
                    .and_then(|state| state.player(role))
                    .is_some_and(|player| player.team == winner);
            let Some(current) = self.timed_battle.get(&role).cloned() else {
                return;
            };
            let Some((next, delta, previous, old_rank, new_rank, score)) = next_score(
                self.world_data.data(),
                &current,
                instance,
                won,
                actual_victory,
            ) else {
                continue;
            };
            let wallet = self.roles.load_currency(role).await;
            let Ok(wallet) = wallet else {
                return;
            };
            let held = wallet
                .iter()
                .find(|(entry, _)| *entry == CURRENCY)
                .map_or(0, |(_, count)| *count);
            let wallet_delta = score.saturating_sub(held);
            let Some(match_state) = self.survivor.matches.get(&instance) else {
                return;
            };
            let result = result_notice(
                match_state,
                role,
                actual_victory,
                mvp,
                Some((delta, previous, old_rank, new_rank)),
                end,
            )
            .encode_to_vec();
            let Ok(next_bytes) = next.encode() else {
                return;
            };
            let expected = match self.roles.load_timed_battle(role).await {
                Ok(expected) => expected,
                Err(_) => return,
            };
            let grants = if wallet_delta > 0 {
                match serde_json::to_vec(&[(CURRENCY, wallet_delta)]) {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        warn!(instance, role, %error, "failed to encode survivor grants");
                        return;
                    }
                }
            } else {
                Vec::new()
            };
            let costs = if wallet_delta < 0 {
                match serde_json::to_vec(&[(CURRENCY, -wallet_delta)]) {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        warn!(instance, role, %error, "failed to encode survivor costs");
                        return;
                    }
                }
            } else {
                Vec::new()
            };
            settlements.push(ro3_db::OnePieceSettlement {
                source_key: format!("survivor/{instance}/{role}"),
                match_id: instance,
                entry: ENTRY,
                role_id: role,
                expected_timed: expected,
                next_timed: next_bytes,
                expected_task: None,
                next_task: None,
                grants,
                costs,
                result,
            });
        }
        if settlements.len() != expected_players {
            return;
        }
        if let Some(state) = self.survivor.matches.get_mut(&instance) {
            state.frozen = Some(settlements);
        } else {
            return;
        }
        if let Err(error) = self.survivor_commit(instance).await {
            warn!(instance, %error, "Survivor settlement pending");
            if let Some(state) = self.survivor.matches.get_mut(&instance) {
                state.retry_at = crate::now_secs() as i64 + 1;
            }
        }
    }

    async fn survivor_commit(&mut self, instance: i64) -> Result<(), String> {
        let Some(settlements) = self
            .survivor
            .matches
            .get(&instance)
            .and_then(|state| state.frozen.clone())
        else {
            return Ok(());
        };
        self.roles
            .save_casual_settlements(settlements.clone())
            .await
            .map_err(|error| format!("Survivor settlement commit failed: {error}"))?;
        if let Some(state) = self.survivor.matches.get_mut(&instance) {
            state.settled = true;
        }
        for settlement in settlements {
            let next = State::decode(&settlement.next_timed)
                .map_err(|error| format!("invalid Survivor state: {error}"))?;
            self.timed_battle.insert(settlement.role_id, next);
            if let Some(session) = self.role_owner.get(&settlement.role_id).copied() {
                self.sync_chicken_profile(session, false);
                self.deliver_timed_battle_obligations(session).await?;
            }
        }
        Ok(())
    }

    fn survivor_fits(player: &Player, data: &GameData, entry: i32, wanted: i32) -> i32 {
        let Some(row) = data.row("EatChickenItemConfig", i64::from(entry)) else {
            return 0;
        };
        let mut fits = wanted.max(0);
        let weight = int(row, "_iWeight");
        if weight > 0 {
            fits = fits.min(((BAG_LIMIT - pack_weight(data, player)).max(0) / weight) as i32);
        }
        let cap = int(row, "_iMaxQuantity");
        if cap > 0 {
            let held = player
                .pack
                .values()
                .filter(|item| item.entry == entry)
                .map(|item| i64::from(item.stack))
                .sum::<i64>();
            fits = fits.min((cap - held).max(0) as i32);
        }
        fits
    }

    fn survivor_add_pack(
        data: &GameData,
        next_guid: &mut i64,
        player: &mut Player,
        entry: i32,
        amount: i32,
        owner_id: i64,
        owner_name: String,
    ) -> Vec<i64> {
        let limit = data
            .row("EatChickenItemConfig", i64::from(entry))
            .map_or(1, |row| int(row, "_iStackLimit").max(1) as i32);
        let mut left = amount;
        let mut added = Vec::new();
        for item in player
            .pack
            .values_mut()
            .filter(|item| item.entry == entry && item.owner_id == owner_id && item.stack < limit)
        {
            let take = left.min(limit - item.stack);
            item.stack += take;
            left -= take;
            added.push(item.guid);
            if left == 0 {
                break;
            }
        }
        while left > 0 {
            *next_guid = next_guid.saturating_add(1);
            let guid = *next_guid;
            let stack = left.min(limit);
            player.pack.insert(
                guid,
                Item {
                    guid,
                    entry,
                    stack,
                    owner_id,
                    owner_name: owner_name.clone(),
                },
            );
            added.push(guid);
            left -= stack;
        }
        added
    }

    fn survivor_remove_pack(player: &mut Player, guid: i64, count: i32) -> bool {
        let Some(item) = player.pack.get_mut(&guid) else {
            return false;
        };
        if count <= 0 || count > item.stack {
            return false;
        }
        item.stack -= count;
        let entry = item.entry;
        if item.stack == 0 {
            player.pack.remove(&guid);
            player.skills.retain(|_, held| *held != guid);
            player.equips.retain(|_, held| *held != guid);
            if !player.pack.values().any(|held| held.entry == entry) {
                player.items.retain(|_, held| *held != entry);
            }
            player.cards.retain(|_, held| *held != guid);
        }
        true
    }

    pub(crate) fn survivor_item_request(&mut self, session_id: u64, message: u32, body: &[u8]) {
        match message {
            PICKUP => self.survivor_pickup(session_id, body),
            PICKUP_ALL => self.survivor_pickup_all(session_id, body),
            INSERT => self.survivor_insert(session_id, body),
            USE => self.survivor_use(session_id, body),
            DISCARD => self.survivor_discard(session_id, body),
            ITEM_UPGRADE => self.survivor_upgrade(session_id, body, false),
            ITEM_UPGRADE_ALL => self.survivor_upgrade(session_id, body, true),
            _ => {}
        }
    }

    fn survivor_pickup(&mut self, session_id: u64, body: &[u8]) {
        let Ok(req) = ro3_proto::romsg::PickUpChickenItemReq::decode(body) else {
            return;
        };
        let Some((instance, role_id)) = self.survivor_session(session_id) else {
            return;
        };
        let mut result = self.survivor_can_act(instance, role_id);
        if result == 0 {
            result = self.survivor_chest_error(instance, role_id, req.npc_id);
        }
        let data = self.world_data.data().clone();
        let mut taken = Vec::new();
        if result == 0 {
            let Some(state) = self.survivor.matches.get_mut(&instance) else {
                return;
            };
            let Some(item) = state
                .chests
                .get(&req.npc_id)
                .and_then(|chest| chest.items.get(&req.item_guid))
                .cloned()
            else {
                self.send_game(
                    session_id,
                    PICKUP,
                    &ro3_proto::romsg::PickUpChickenItemResp {
                        result: 150,
                        npc_id: req.npc_id,
                        item_guid: req.item_guid,
                        count: 0,
                        item_info: None,
                    },
                );
                return;
            };
            let wanted = if req.count > 0 { req.count } else { item.stack };
            let Some(fits) = state.player(role_id).map(|player| {
                Self::survivor_fits(player, &data, item.entry, wanted.min(item.stack))
            }) else {
                return;
            };
            if fits == 0 {
                result = 154;
            } else {
                let entry = item.entry;
                let owner_id = item.owner_id;
                let owner_name = item.owner_name.clone();
                if let Some(chest) = state.chests.get_mut(&req.npc_id) {
                    let remove = if let Some(held) = chest.items.get_mut(&item.guid) {
                        held.stack -= fits;
                        held.stack == 0
                    } else {
                        false
                    };
                    if remove {
                        chest.items.remove(&item.guid);
                    }
                    chest.opened = true;
                }
                let next_guid = &mut state.next_guid;
                if let Some(player) = state.players.get_mut(&role_id) {
                    let guids = Self::survivor_add_pack(
                        &data, next_guid, player, entry, fits, owner_id, owner_name,
                    );
                    if entry == ID_CARD && owner_id > 0 {
                        if let Some(guid) = guids.last() {
                            player.cards.insert(owner_id, *guid);
                        }
                    }
                    taken.push(wire_item(&Item {
                        guid: req.item_guid,
                        entry,
                        stack: fits,
                        owner_id,
                        owner_name: String::new(),
                    }));
                } else {
                    result = crate::ERROR_PARAMETER;
                }
            }
        }
        self.send_game(
            session_id,
            PICKUP,
            &ro3_proto::romsg::PickUpChickenItemResp {
                result,
                npc_id: req.npc_id,
                item_guid: req.item_guid,
                count: if result == 0 {
                    taken.first().map_or(0, |item| item.stack)
                } else {
                    0
                },
                item_info: taken.first().cloned(),
            },
        );
        if result == 0 {
            self.survivor_sync_round(session_id);
            self.send_game(
                session_id,
                PICKUP_NOTIFY,
                &PickChickenItemNotify { pick_items: taken },
            );
            self.survivor_chest_changed(instance, req.npc_id);
        }
    }

    fn survivor_pickup_all(&mut self, session_id: u64, body: &[u8]) {
        let Ok(req) = ro3_proto::romsg::PickUpAllChickenItemReq::decode(body) else {
            return;
        };
        let Some((instance, role_id)) = self.survivor_session(session_id) else {
            return;
        };
        let mut result = self.survivor_can_act(instance, role_id);
        let data = self.world_data.data().clone();
        let mut picked = Vec::new();
        let mut full = false;
        if result == 0 {
            let Some(state) = self.survivor.matches.get_mut(&instance) else {
                return;
            };
            for uid in req.npc_ids.iter().copied().collect::<HashSet<_>>() {
                let guids = state
                    .chests
                    .get(&uid)
                    .map(|chest| chest.items.keys().copied().collect::<Vec<_>>())
                    .unwrap_or_default();
                for guid in guids {
                    let Some(item) = state
                        .chests
                        .get(&uid)
                        .and_then(|chest| chest.items.get(&guid))
                        .cloned()
                    else {
                        continue;
                    };
                    let Some(fits) = state
                        .player(role_id)
                        .map(|player| Self::survivor_fits(player, &data, item.entry, item.stack))
                    else {
                        return;
                    };
                    if fits == 0 {
                        full = true;
                        continue;
                    }
                    let entry = item.entry;
                    let owner_id = item.owner_id;
                    let owner_name = item.owner_name.clone();
                    if let Some(chest) = state.chests.get_mut(&uid) {
                        let remove = if let Some(held) = chest.items.get_mut(&guid) {
                            held.stack -= fits;
                            held.stack == 0
                        } else {
                            false
                        };
                        if remove {
                            chest.items.remove(&guid);
                        }
                        chest.opened = true;
                    }
                    let next_guid = &mut state.next_guid;
                    let Some(player) = state.players.get_mut(&role_id) else {
                        return;
                    };
                    let guids = Self::survivor_add_pack(
                        &data, next_guid, player, entry, fits, owner_id, owner_name,
                    );
                    if entry == ID_CARD && owner_id > 0 {
                        if let Some(guid) = guids.last() {
                            player.cards.insert(owner_id, *guid);
                        }
                    }
                    picked.push(wire_item(&Item {
                        guid,
                        entry,
                        stack: fits,
                        owner_id,
                        owner_name: String::new(),
                    }));
                }
            }
            result = if !picked.is_empty() {
                0
            } else if full {
                154
            } else {
                crate::npc::ERROR_NPC_MISSING
            };
        }
        self.send_game(
            session_id,
            PICKUP_ALL,
            &ro3_proto::romsg::PickUpAllChickenItemResp {
                result,
                npc_ids: req.npc_ids.clone(),
            },
        );
        if result == 0 {
            self.survivor_sync_round(session_id);
            self.send_game(
                session_id,
                PICKUP_NOTIFY,
                &PickChickenItemNotify { pick_items: picked },
            );
            for uid in req.npc_ids {
                self.survivor_chest_changed(instance, uid);
            }
        }
    }

    fn survivor_insert(&mut self, session_id: u64, body: &[u8]) {
        let Ok(req) = ro3_proto::romsg::InsertChickenItemReq::decode(body) else {
            return;
        };
        let Some((instance, role_id)) = self.survivor_session(session_id) else {
            return;
        };
        let mut result = self.survivor_can_act(instance, role_id);
        let data = self.world_data.data().clone();
        if result == 0 {
            let Some(player) = self
                .survivor
                .matches
                .get_mut(&instance)
                .and_then(|state| state.players.get_mut(&role_id))
            else {
                return;
            };
            if !(1..=10).contains(&req.index) || !(1..=3).contains(&req.r#type) {
                result = crate::ERROR_PARAMETER;
            } else if req.item_guid == 0 {
                match req.r#type {
                    1 => {
                        player.items.remove(&req.index);
                    }
                    2 => {
                        player.skills.remove(&req.index);
                    }
                    3 => {
                        player.equips.remove(&req.index);
                    }
                    _ => {}
                }
            } else {
                let Some(item) = player.pack.get(&req.item_guid).cloned() else {
                    self.send_game(
                        session_id,
                        INSERT,
                        &ro3_proto::romsg::InsertChickenItemResp {
                            result: 150,
                            r#type: req.r#type,
                            index: req.index,
                            item_guid: req.item_guid,
                        },
                    );
                    return;
                };
                let Some(row) = data.row("EatChickenItemConfig", i64::from(item.entry)) else {
                    self.send_game(
                        session_id,
                        INSERT,
                        &ro3_proto::romsg::InsertChickenItemResp {
                            result: 150,
                            r#type: req.r#type,
                            index: req.index,
                            item_guid: req.item_guid,
                        },
                    );
                    return;
                };
                if int(row, "_iType") as i32 != req.r#type {
                    result = crate::ERROR_PARAMETER;
                } else {
                    match req.r#type {
                        1 => {
                            player.items.retain(|_, entry| *entry != item.entry);
                            player.items.insert(req.index, item.entry);
                        }
                        2 => {
                            player.skills.retain(|_, guid| *guid != item.guid);
                            player.skills.insert(req.index, item.guid);
                            player
                                .cooldowns
                                .insert(item.entry, crate::now_ms() as i64 + ASSEMBLY_CD_MS);
                        }
                        3 => {
                            let subtype = int(row, "_iSubType");
                            let replace = player
                                .equips
                                .iter()
                                .filter(|(_, guid)| {
                                    player
                                        .pack
                                        .get(guid)
                                        .and_then(|held| {
                                            data.row("EatChickenItemConfig", i64::from(held.entry))
                                        })
                                        .is_some_and(|held| int(held, "_iSubType") == subtype)
                                })
                                .map(|(slot, _)| *slot)
                                .collect::<Vec<_>>();
                            for slot in replace {
                                player.equips.remove(&slot);
                            }
                            player.equips.insert(req.index, item.guid);
                        }
                        _ => {}
                    }
                }
            }
        }
        self.send_game(
            session_id,
            INSERT,
            &ro3_proto::romsg::InsertChickenItemResp {
                result,
                r#type: req.r#type,
                index: req.index,
                item_guid: req.item_guid,
            },
        );
        if result == 0 {
            self.survivor_sync_round(session_id);
        }
    }

    fn survivor_use(&mut self, session_id: u64, body: &[u8]) {
        let Ok(req) = ro3_proto::romsg::UseChickenItemReq::decode(body) else {
            return;
        };
        let Some((instance, role_id)) = self.survivor_session(session_id) else {
            return;
        };
        let mut result = self.survivor_can_act(instance, role_id);
        let data = self.world_data.data().clone();
        let mut used_buff = None;
        if result == 0 {
            let Some(player) = self
                .survivor
                .matches
                .get_mut(&instance)
                .and_then(|state| state.player_mut(role_id))
            else {
                return;
            };
            let Some(item) = player.pack.get(&req.item_guid).cloned() else {
                self.send_game(
                    session_id,
                    USE,
                    &ro3_proto::romsg::UseChickenItemResp {
                        result: 150,
                        item_guid: req.item_guid,
                        count: req.count,
                    },
                );
                return;
            };
            let Some(row) = data.row("EatChickenItemConfig", i64::from(item.entry)) else {
                self.send_game(
                    session_id,
                    USE,
                    &ro3_proto::romsg::UseChickenItemResp {
                        result: 2057,
                        item_guid: req.item_guid,
                        count: req.count,
                    },
                );
                return;
            };
            if player.cooldowns.get(&item.entry).copied().unwrap_or(0) > crate::now_ms() as i64 {
                result = 154;
            } else {
                let effects = row
                    .get("_iUseEffect")
                    .and_then(|value| value.as_array())
                    .cloned()
                    .unwrap_or_default();
                let buff = effects.iter().find_map(|effect| {
                    let values = effect.as_array()?;
                    (values.len() >= 2 && values.first().and_then(int_value) == Some(203))
                        .then(|| values.get(1).and_then(int_value).unwrap_or(0) as i32)
                });
                if effects.is_empty() {
                    result = 2057;
                } else if item.entry == ID_CARD {
                    result = self.survivor_start_revive_core(instance, role_id);
                } else if let Some(buff) = buff {
                    Self::survivor_remove_pack(player, item.guid, 1);
                    let subtype = int(row, "_iSubType") as i32;
                    *player.used_subtype.entry(subtype).or_default() += 1;
                    let cd = int(row, "_iCd");
                    if cd > 0 {
                        player
                            .cooldowns
                            .insert(item.entry, crate::now_ms() as i64 + cd * 1000);
                    }
                    used_buff = Some(buff);
                } else {
                    result = 2057;
                }
            }
        }
        self.send_game(
            session_id,
            USE,
            &ro3_proto::romsg::UseChickenItemResp {
                result,
                item_guid: req.item_guid,
                count: req.count,
            },
        );
        if result == 0 {
            if let Some(buff) = used_buff {
                self.apply_item_buffs(session_id, &[buff], crate::now_ms());
            }
            self.survivor_sync_round(session_id);
        }
    }

    fn survivor_discard(&mut self, session_id: u64, body: &[u8]) {
        let Ok(req) = ro3_proto::romsg::DiscardChickenItemReq::decode(body) else {
            return;
        };
        let Some((instance, role_id)) = self.survivor_session(session_id) else {
            return;
        };
        let mut result = self.survivor_can_act(instance, role_id);
        if result == 0 {
            let Some(state) = self.survivor.matches.get_mut(&instance) else {
                return;
            };
            let Some(player) = state.player_mut(role_id) else {
                return;
            };
            if req.items.is_empty()
                || req.items.iter().any(|(guid, count)| {
                    player
                        .pack
                        .get(guid)
                        .is_none_or(|item| *count <= 0 || *count > item.stack)
                })
            {
                result = 150;
            } else {
                let dropped = req
                    .items
                    .iter()
                    .filter_map(|(guid, count)| {
                        player.pack.get(guid).map(|item| (item.clone(), *count))
                    })
                    .collect::<Vec<_>>();
                for (guid, count) in &req.items {
                    Self::survivor_remove_pack(player, *guid, *count);
                }
                if let Some(chest) = (req.npc_id != 0)
                    .then(|| state.chests.get_mut(&req.npc_id))
                    .flatten()
                {
                    for (item, count) in dropped {
                        survivor_add_chest_item(chest, item.entry, count, &mut state.next_guid);
                    }
                } else {
                    let position = self
                        .sessions
                        .get(&session_id)
                        .and_then(|session| session.role.as_ref())
                        .map(|live| live.pos)
                        .unwrap_or([ISLAND_X, 10.0, ISLAND_Z]);
                    let mut chest = survivor_make_chest(
                        self.world_data.data(),
                        state,
                        DISCARD_CRATE,
                        position,
                        0.0,
                    );
                    for (item, count) in dropped {
                        survivor_add_chest_item(
                            &mut chest,
                            item.entry,
                            count,
                            &mut state.next_guid,
                        );
                    }
                    state.chests.insert(chest.uid, chest);
                }
            }
        }
        self.send_game(
            session_id,
            DISCARD,
            &ro3_proto::romsg::DiscardChickenItemResp {
                result,
                npc_id: req.npc_id,
                pos: req.pos,
            },
        );
        if result == 0 {
            self.survivor_sync_round(session_id);
        }
    }

    fn survivor_upgrade(&mut self, session_id: u64, body: &[u8], all: bool) {
        let entry = if all {
            0
        } else {
            let Ok(req) = ro3_proto::romsg::ChickenItemUpgradeReq::decode(body) else {
                return;
            };
            req.item_config_id
        };
        let Some((instance, role_id)) = self.survivor_session(session_id) else {
            return;
        };
        let mut result = self.survivor_can_act(instance, role_id);
        let data = self.world_data.data().clone();
        let mut created = Vec::new();
        if result == 0 {
            let Some(state) = self.survivor.matches.get_mut(&instance) else {
                return;
            };
            let Some(player) = state.players.get_mut(&role_id) else {
                return;
            };
            let mut candidates = player
                .pack
                .values()
                .map(|item| item.entry)
                .collect::<HashSet<_>>();
            if !all {
                candidates.retain(|candidate| *candidate == entry);
            }
            let mut candidates = candidates.into_iter().collect::<Vec<_>>();
            candidates.sort_by_key(|candidate| {
                data.row("EatChickenItemConfig", i64::from(*candidate))
                    .map_or(0, |row| int(row, "_iQuality"))
            });
            for candidate in candidates {
                let Some(row) = data.row("EatChickenItemConfig", i64::from(candidate)) else {
                    continue;
                };
                let next = int(row, "_iUpgradeItem") as i32;
                let need = int(row, "_iUpdateCount") as i32;
                if int(row, "_iType") != 2
                    || next <= 0
                    || need <= 0
                    || data.row("EatChickenItemConfig", i64::from(next)).is_none()
                {
                    continue;
                }
                let copies = player
                    .pack
                    .values()
                    .filter(|item| item.entry == candidate)
                    .map(|item| (item.guid, item.stack))
                    .collect::<Vec<_>>();
                if copies.iter().map(|(_, stack)| *stack as i64).sum::<i64>() < i64::from(need) {
                    continue;
                }
                let slot = player
                    .skills
                    .iter()
                    .find(|(_, guid)| copies.iter().any(|(copy, _)| copy == *guid))
                    .map(|(slot, _)| *slot);
                let mut left = need;
                for (guid, stack) in copies {
                    let spend = left.min(stack);
                    Self::survivor_remove_pack(player, guid, spend);
                    left -= spend;
                    if left == 0 {
                        break;
                    }
                }
                let guid = Self::survivor_add_pack(
                    &data,
                    &mut state.next_guid,
                    player,
                    next,
                    1,
                    0,
                    String::new(),
                )
                .pop()
                .unwrap_or(0);
                if let Some(slot) = slot {
                    player.skills.entry(slot).or_insert(guid);
                }
                created.push(guid as u64);
                if !all {
                    break;
                }
            }
            result = if created.is_empty() { 154 } else { 0 };
        }
        if all {
            self.send_game(
                session_id,
                ITEM_UPGRADE_ALL,
                &ro3_proto::romsg::ChickenItemUpgradeAllResp {
                    result,
                    new_item_guids: created,
                },
            );
        } else {
            self.send_game(
                session_id,
                ITEM_UPGRADE,
                &ro3_proto::romsg::ChickenItemUpgradeResp {
                    result,
                    item_config_id: entry,
                    new_item_guid: created.first().copied().unwrap_or(0),
                },
            );
        }
        if result == 0 {
            self.survivor_sync_round(session_id);
        }
    }

    pub(crate) fn survivor_force_dead(&mut self, session_id: u64) {
        let Ok(req) = ro3_proto::romsg::ChickenPlayerForceDeadReq::decode(&[][..]) else {
            return;
        };
        let _ = req;
        let Some((instance, role_id)) = self.survivor_session(session_id) else {
            return;
        };
        let result = if self.survivor.matches.get(&instance).is_some_and(|state| {
            state.stage == 3 && !state.player(role_id).is_some_and(|player| player.gave_up)
        }) && self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .is_some_and(|live| live.dead)
        {
            0
        } else {
            2057
        };
        if result == 0 {
            if let Some(player) = self
                .survivor
                .matches
                .get_mut(&instance)
                .and_then(|state| state.player_mut(role_id))
            {
                player.gave_up = true;
                player.eliminated = crate::now_ms() as i64;
                player.state = RoundRoleStatus::Leave as i32;
            }
        }
        self.send_game(
            session_id,
            FORCE_DEAD,
            &ro3_proto::romsg::ChickenPlayerForceDeadResp { result },
        );
    }

    pub(crate) async fn survivor_relife(&mut self, session_id: u64, body: &[u8]) {
        let Ok(req) = ro3_proto::romsg::ChickenRelifeReq::decode(body) else {
            return;
        };
        let Some((instance, role_id)) = self.survivor_session(session_id) else {
            return;
        };
        let valid = self.survivor.matches.get(&instance).is_some_and(|state| {
            state.stage == 3
                && state
                    .player(role_id)
                    .is_some_and(|player| player.relife_until > 0)
        }) && (MAP_MIN..=MAP_MAX).contains(&req.position_x)
            && (MAP_MIN..=MAP_MAX).contains(&req.position_y);
        self.send_game(
            session_id,
            RELIFE,
            &ro3_proto::romsg::ChickenRelifeResp {
                result: if valid { 0 } else { crate::ERROR_PARAMETER },
            },
        );
        if valid {
            self.survivor_revive_at(
                session_id,
                role_id,
                req.position_x as f32,
                req.position_y as f32,
            )
            .await;
        }
    }

    pub(crate) fn survivor_start_revive(&mut self, session_id: u64) {
        let Some((instance, role_id)) = self.survivor_session(session_id) else {
            return;
        };
        let result = self.survivor_start_revive_core(instance, role_id);
        self.send_game(
            session_id,
            START_REVIVE,
            &ro3_proto::romsg::ChickenStartReviveResp { result },
        );
    }

    fn survivor_start_revive_core(&mut self, instance: i64, role_id: i64) -> i32 {
        let result = self.survivor_can_act(instance, role_id);
        if result != 0 {
            return result;
        }
        let Some(state) = self.survivor.matches.get_mut(&instance) else {
            return crate::ERROR_PARAMETER;
        };
        if state
            .channels
            .iter()
            .any(|channel| channel.reviver == role_id)
        {
            return 7107;
        }
        let Some(me) = state.player(role_id) else {
            return crate::ERROR_PARAMETER;
        };
        let team = me.team;
        let targets = state
            .team(team)
            .filter(|mate| {
                mate.role_id != role_id
                    && mate.eliminated > 0
                    && !mate.gave_up
                    && me.cards.contains_key(&mate.role_id)
            })
            .map(|mate| mate.role_id)
            .collect::<Vec<_>>();
        if targets.is_empty() {
            return 154;
        }
        let position = self
            .role_owner
            .get(&role_id)
            .and_then(|session| self.sessions.get(session))
            .and_then(|session| session.role.as_ref())
            .map(|live| [live.pos[0], live.pos[2]])
            .unwrap_or([ISLAND_X, ISLAND_Z]);
        state.channels.push(ReviveChannel {
            reviver: role_id,
            started: crate::now_ms() as i64,
            pos: position,
            targets,
        });
        let notice = ro3_proto::romsg::ChickenOtherRevivingNotify {
            reviver: role_id,
            revive_start_time: crate::now_ms() as i64,
            interrupted: false,
            be_revive_ids: state
                .channels
                .last()
                .map(|channel| channel.targets.clone())
                .unwrap_or_default(),
            revive_duration: RELIFE_CHANT_MS,
        };
        let sessions = state
            .team(team)
            .filter_map(|player| self.role_owner.get(&player.role_id).copied())
            .collect::<Vec<_>>();
        for session in sessions {
            self.send_game(session, REVIVING_NOTIFY, &notice);
        }
        0
    }
}

fn property_i64(properties: &[crate::AoIProperty], id: i32) -> i64 {
    properties
        .iter()
        .find(|property| property.idx == i64::from(id))
        .map_or(0, |property| property.data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn write(root: &std::path::Path, name: &str, value: serde_json::Value) {
        std::fs::write(
            root.join("config").join(format!("{name}.json")),
            serde_json::to_vec(&value).unwrap(),
        )
        .unwrap();
    }

    async fn fixture() -> (
        crate::LoopState,
        tokio::sync::mpsc::Receiver<ro3_net::Outbound>,
        crate::tests::TestRoot,
        i64,
        i64,
    ) {
        let (mut state, rx, cleanup) = crate::life_forge::tests::fixture().await;
        let root = cleanup.0.join("data");
        let hero = state.sessions[&1].role.as_ref().unwrap().row.id;
        for (name, value) in [
            (
                "EatChickenMatchConfig",
                serde_json::json!({"2":{"_iID":2,"_kStartQuantity":4,"_kTeamQuantity":2}}),
            ),
            (
                "EatChickenGameCareer",
                serde_json::json!({
                    "101":{"_iID":101,"_iIsShow":1,"_iJobAttr":[[101,10000],[2000,10000],[103,100]],"_iNormalSkillId":1001,"_iTalentSkillId":1002,"_iDefaultSkillId":1003},
                    "102":{"_iID":102,"_iIsShow":1,"_iJobAttr":[[101,12000],[2000,12000]],"_iNormalSkillId":1004,"_iTalentSkillId":1005,"_iDefaultSkillId":1006}
                }),
            ),
            (
                "EatChickenItemConfig",
                serde_json::json!({
                    "1":{"_iID":1,"_iType":1,"_iWeight":1,"_iStackLimit":99,"_iMaxQuantity":0,"_iSubType":1,"_iUseEffect":[],"_iCd":0},
                    "2":{"_iID":2,"_iType":2,"_iWeight":1,"_iStackLimit":3,"_iMaxQuantity":0,"_iSubType":0,"_iSkill":2001,"_iUpdateCount":3,"_iUpgradeItem":3},
                    "3":{"_iID":3,"_iType":2,"_iWeight":1,"_iStackLimit":99,"_iMaxQuantity":0,"_iSubType":0,"_iSkill":2002,"_iUpdateCount":0,"_iUpgradeItem":0},
                    "4":{"_iID":4,"_iType":3,"_iWeight":2,"_iStackLimit":1,"_iMaxQuantity":0,"_iSubType":301,"_kAttribute":[[101,1000]]},
                    "5":{"_iID":5,"_iType":1,"_iWeight":1,"_iStackLimit":99,"_iMaxQuantity":0,"_iSubType":2,"_iUseEffect":[[203,9001]],"_iCd":2}
                }),
            ),
            (
                "EatChickenDropPoolConfig",
                serde_json::json!({"3001":{"_iID":3001,"_iDropGroup_1":[1,10000,1,2],"_iDropGroup_2":[1,10000,1,2]}}),
            ),
            (
                "EatChickenDropGroupConfig",
                serde_json::json!({"1":[{"_iWeights":1,"_iDropItem":2,"_iMinNumber":1,"_iMaxNumber":1}]}),
            ),
            (
                "EatChickenLevelConfig",
                serde_json::json!({
                    "1":{"_iID":1,"_iPointLimit":100,"_iCompensate":10,"_iUpgradesClear":1},
                    "2":{"_iID":2,"_iPointLimit":200,"_iCompensate":20,"_iUpgradesClear":0}
                }),
            ),
            (
                "TimeLimitConfig",
                serde_json::json!({"114":{"_iID":114,"_iTimeLimitId":114,"_iWeekStart":0,"_iWeekEnd":604799}}),
            ),
            (
                "BuffConfig",
                serde_json::json!({"9001":{"_iID":9001,"_iBuffID":9001,"_iTime":5000}}),
            ),
            (
                "ItemConfig",
                serde_json::json!({"7":{"_iID":7,"_iType":1,"_iStackLimit":999999}}),
            ),
            (
                "NPCConfig",
                serde_json::json!({
                    "15000501":{"_iID":15000501,"_kName":"Crate"},
                    "15000052":{"_iID":15000052,"_kName":"Death Crate"},
                    "15000053":{"_iID":15000053,"_kName":"Discarded Crate"},
                    "15000056":{"_iID":15000056,"_kName":"ID Tag"}
                }),
            ),
            (
                "MapConfig",
                serde_json::json!({SCENE.to_string():{"_iID":SCENE,"_kResSceneEditorName":"chicken","_iGamePlayType":28}}),
            ),
        ] {
            write(&root, name, value);
        }
        std::fs::create_dir_all(root.join("sceneeditor")).unwrap();
        let scene_editor = serde_json::json!({
            "m_kAllPoints": {
                "1": {"position": {"x": 430.0, "y": 0.0, "z": 402.0}, "direction": 0},
                "2": {"position": {"x": 500.0, "y": 0.0, "z": 402.0}, "direction": 0}
            }
        });
        std::fs::write(
            root.join("sceneeditor/chicken.json"),
            serde_json::to_vec(&scene_editor).unwrap(),
        )
        .unwrap();
        let data = Arc::new(ro3_data::GameData::load(&root));
        state.world_data = Arc::new(crate::WorldData::new(data));
        state.config.server_open_time_secs = 0;
        {
            let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
            role.row.level = 50;
            role.scene_loading = false;
            role.dead = false;
            role.hp = 100_000;
            role.properties.extend([
                crate::AoIProperty {
                    idx: 101,
                    data: 100_000,
                    base_data: 100_000,
                },
                crate::AoIProperty {
                    idx: 2000,
                    data: 100_000,
                    base_data: 100_000,
                },
            ]);
        }
        state.load_timed_battle_for_role(hero).await.unwrap();
        let created = state
            .roles
            .create(ro3_db::NewRole {
                account: &format!("survivor-test-{}", std::process::id()),
                area: 0,
                name: "SurvivorPeer",
                sex: 1,
                career: 1000,
                hair: 0,
                spawn: ro3_db::Spawn::default(),
            })
            .await
            .unwrap();
        let mut peer = state.sessions[&1].clone();
        peer.id = 2;
        peer.role.as_mut().unwrap().row.id = created.id;
        peer.role.as_mut().unwrap().checkpoint.id = created.id;
        peer.role.as_mut().unwrap().row.name = "SurvivorPeer".into();
        peer.role.as_mut().unwrap().instance_id = 0;
        state.sessions.insert(2, peer);
        state.role_owner.insert(created.id, 2);
        state.live_transports.insert(2);
        state.timed_battle.insert(created.id, State::default());
        (state, rx, cleanup, hero, created.id)
    }

    fn attach(state: &mut crate::LoopState, roles: [i64; 2]) -> i64 {
        let players = roles
            .into_iter()
            .enumerate()
            .map(|(index, role)| {
                let session = state.role_owner[&role];
                let live = state
                    .sessions
                    .get_mut(&session)
                    .unwrap()
                    .role
                    .as_mut()
                    .unwrap();
                live.instance_id = 9000 + index as i64;
                live.scene = SCENE;
                (
                    role,
                    Player {
                        role_id: role,
                        session_id: session,
                        name: live.row.name.clone(),
                        team: index as i64 + 1,
                        team_index: 0,
                        career: 101,
                        ..Default::default()
                    },
                )
            })
            .collect::<Vec<_>>();
        let run = Match::new(
            9000,
            1,
            players.into_iter().map(|(_, player)| player).collect(),
            1,
        );
        for player in run.players.values() {
            state.survivor.by_session.insert(player.session_id, 9000);
            state
                .sessions
                .get_mut(&player.session_id)
                .unwrap()
                .role
                .as_mut()
                .unwrap()
                .instance_id = 9000;
        }
        state.survivor.matches.insert(9000, run);
        9000
    }

    #[test]
    fn packing_keeps_parties_in_one_team_and_fills_larger_groups_first() {
        let waiting = (0..8).map(|id| (id as u64, id as i64)).collect::<Vec<_>>();
        let mut groups = HashMap::new();
        let full_team = waiting[..3].to_vec();
        groups.insert(0, full_team.clone());
        groups.insert(1, full_team.clone());
        groups.insert(2, full_team);
        let pair = waiting[3..5].to_vec();
        groups.insert(3, pair.clone());
        groups.insert(4, pair);
        let packed = crate::LoopState::survivor_pack(&waiting, &groups, 6, 3).unwrap();
        assert_eq!(
            packed,
            vec![waiting[0], waiting[1], waiting[2], waiting[3], waiting[4], waiting[5]]
        );
        assert!(crate::LoopState::survivor_pack(&waiting[..5], &groups, 6, 3).is_none());
    }

    #[tokio::test]
    async fn score_promotes_once_and_idempotent_replay_refuses_duplicate() {
        let (_state, _rx, cleanup, _hero, _peer) = fixture().await;
        let data = ro3_data::GameData::load(cleanup.0.join("data"));
        let current = State {
            chicken_score: 100,
            ..Default::default()
        };
        let (next, added, previous, old_rank, new_rank, score) =
            next_score(&data, &current, 42, true, true).unwrap();
        assert_eq!(
            (added, previous, old_rank, new_rank, score),
            (100, 100, 0, 1, 200)
        );
        assert!(next.chicken_settled.contains(&42));
        assert!(next_score(&data, &next, 42, true, true).is_none());
        let (losing, added, _, _, _, score) = next_score(
            &data,
            &State {
                chicken_rank: 1,
                chicken_score: 150,
                ..Default::default()
            },
            43,
            false,
            true,
        )
        .unwrap();
        assert_eq!(added, -10);
        assert_eq!(score, 140);
        assert_eq!(losing.chicken_score, 140);
    }

    #[tokio::test]
    async fn chest_pickup_insert_use_and_upgrade_update_authoritative_round() {
        let (mut state, mut rx, _cleanup, hero, _peer) = fixture().await;
        let instance = attach(&mut state, [hero, _peer]);
        state.survivor.matches.get_mut(&instance).unwrap().stage = 3;
        let mut chest = survivor_make_chest(
            state.world_data.data(),
            state.survivor.matches.get_mut(&instance).unwrap(),
            15000501,
            [430.0, 0.0, 402.0],
            0.0,
        );
        for _ in 0..3 {
            survivor_add_chest_item(
                &mut chest,
                2,
                1,
                &mut state.survivor.matches.get_mut(&instance).unwrap().next_guid,
            );
        }
        let uid = chest.uid;
        state
            .survivor
            .matches
            .get_mut(&instance)
            .unwrap()
            .chests
            .insert(uid, chest);
        state.survivor_pickup_all(
            1,
            &ro3_proto::romsg::PickUpAllChickenItemReq { npc_ids: vec![uid] }.encode_to_vec(),
        );
        assert_eq!(
            state.survivor.matches[&instance]
                .player(hero)
                .unwrap()
                .pack
                .values()
                .map(|item| item.stack)
                .sum::<i32>(),
            3
        );
        let guid = state.survivor.matches[&instance]
            .player(hero)
            .unwrap()
            .pack
            .keys()
            .next()
            .copied()
            .unwrap();
        state.survivor_insert(
            1,
            &ro3_proto::romsg::InsertChickenItemReq {
                r#type: ro3_proto::romsg::ChickenItemType::Skill as i32,
                index: 1,
                item_guid: guid,
            }
            .encode_to_vec(),
        );
        assert_eq!(
            state.survivor.matches[&instance]
                .player(hero)
                .unwrap()
                .skills[&1],
            guid
        );
        state.survivor_upgrade(
            1,
            &ro3_proto::romsg::ChickenItemUpgradeReq { item_config_id: 2 }.encode_to_vec(),
            false,
        );
        let player = state.survivor.matches[&instance].player(hero).unwrap();
        assert_eq!(player.pack.len(), 1);
        assert_eq!(player.pack.values().next().unwrap().entry, 3);
        assert!(player.skills.contains_key(&1));
        let outputs = crate::tests::chat_outputs(&mut rx);
        assert!(outputs.iter().any(|(id, body)| *id == ROUND_SYNC
            && RoundDungeonInfo::decode(body.as_slice())
                .is_ok_and(|info| info.pack_infos.len() == 2)));
    }

    #[tokio::test]
    async fn death_drops_pack_and_free_revive_restores_the_same_match_state() {
        let (mut state, mut rx, _cleanup, hero, _peer) = fixture().await;
        let instance = attach(&mut state, [hero, _peer]);
        let now = crate::now_ms() as i64;
        state.survivor.matches.get_mut(&instance).unwrap().stage = 3;
        state
            .survivor
            .matches
            .get_mut(&instance)
            .unwrap()
            .battle_start = now;
        {
            let run = state.survivor.matches.get_mut(&instance).unwrap();
            let mut next_guid = run.next_guid;
            survivor_add_chest_item(
                &mut survivor_make_chest(
                    state.world_data.data(),
                    run,
                    15000501,
                    [430.0, 0.0, 402.0],
                    0.0,
                ),
                2,
                1,
                &mut next_guid,
            );
            let _ = next_guid;
        }
        let guid = {
            let run = state.survivor.matches.get_mut(&instance).unwrap();
            run.next_guid += 1;
            let guid = run.next_guid;
            run.player_mut(hero).unwrap().pack.insert(
                guid,
                Item {
                    guid,
                    entry: 2,
                    stack: 1,
                    owner_id: 0,
                    owner_name: String::new(),
                },
            );
            guid
        };
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .dead = true;
        state.survivor_player_died(1).await;
        let player = state.survivor.matches[&instance].player(hero).unwrap();
        assert_eq!(player.free_relife, 0);
        assert_eq!(player.pack.len(), 1);
        assert!(!state.survivor.matches[&instance]
            .chests
            .values()
            .any(|chest| chest.npc == DEATH_CRATE));
        let outputs = crate::tests::chat_outputs(&mut rx);
        assert!(outputs.iter().any(|(id, body)| *id == RELIFE_NOTIFY
            && ro3_proto::romsg::ChickenRelifeNotify::decode(body.as_slice())
                .is_ok_and(|notice| notice.relife_end_time > 0)));
        state
            .survivor_relife(
                1,
                &ro3_proto::romsg::ChickenRelifeReq {
                    position_x: 430,
                    position_y: 402,
                }
                .encode_to_vec(),
            )
            .await;
        assert!(!state.sessions[&1].role.as_ref().unwrap().dead);
        assert_eq!(
            state.survivor.matches[&instance]
                .player(hero)
                .unwrap()
                .state,
            RoundRoleStatus::InWar as i32
        );
        assert_eq!(
            state.survivor.matches[&instance]
                .player(hero)
                .unwrap()
                .eliminated,
            0
        );
        assert_eq!(
            state.survivor.matches[&instance]
                .player(hero)
                .unwrap()
                .pack
                .len(),
            1
        );
        state
            .survivor
            .matches
            .get_mut(&instance)
            .unwrap()
            .battle_start = now - FREE_RELIFE_MS - 1;
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .dead = true;
        state.survivor_player_died(1).await;
        let dropped = state.survivor.matches[&instance]
            .chests
            .values()
            .filter(|chest| chest.npc == DEATH_CRATE)
            .flat_map(|chest| chest.items.values())
            .map(|item| (item.entry, item.stack))
            .collect::<Vec<_>>();
        assert!(state.survivor.matches[&instance]
            .player(hero)
            .unwrap()
            .pack
            .is_empty());
        assert_eq!(dropped, vec![(2, 1)]);
        assert!(state.survivor.matches[&instance]
            .chests
            .values()
            .filter(|chest| chest.npc == DEATH_CRATE)
            .flat_map(|chest| chest.items.values())
            .all(|item| item.guid != guid));
    }

    #[tokio::test]
    async fn settlement_freezes_all_recipients_and_replays_after_database_reopen() {
        let (mut state, mut rx, _cleanup, hero, peer) = fixture().await;
        let instance = attach(&mut state, [hero, peer]);
        state.survivor.matches.get_mut(&instance).unwrap().stage = 3;
        state
            .survivor
            .matches
            .get_mut(&instance)
            .unwrap()
            .battle_start = crate::now_ms() as i64 - 10_000;
        state
            .survivor
            .matches
            .get_mut(&instance)
            .unwrap()
            .battle_end = crate::now_ms() as i64;
        state
            .roles
            .db()
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO currency(role_id, entry, amount) VALUES(?1, ?2, ?3)",
                    rusqlite::params![hero, CURRENCY, 0],
                )?;
                conn.execute(
                    "INSERT INTO currency(role_id, entry, amount) VALUES(?1, ?2, ?3)",
                    rusqlite::params![peer, CURRENCY, 0],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        state.survivor_finish(instance, 1, Some(hero), true).await;
        assert!(state.survivor.matches[&instance].settled);
        assert!(state.timed_battle[&hero]
            .chicken_settled
            .contains(&instance));
        assert_eq!(
            state
                .roles
                .load_currency(hero)
                .await
                .unwrap()
                .iter()
                .find(|(entry, _)| *entry == CURRENCY)
                .map_or(0, |(_, count)| *count),
            100
        );
        let outputs = crate::tests::chat_outputs(&mut rx);
        assert!(outputs.iter().any(|(id, body)| *id == RESULT
            && ChickenResultNotify::decode(body.as_slice())
                .is_ok_and(|notice| notice.role_statistics.contains_key(&hero))));
        let reopened = ro3_db::RoleStore::new(state.roles.db().clone(), 6);
        let pending = reopened
            .pending_timed_battle_obligations(hero)
            .await
            .unwrap();
        assert!(pending.is_empty());
        let decoded = crate::timed_battle::State::decode(
            reopened
                .load_timed_battle(hero)
                .await
                .unwrap()
                .as_deref()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(decoded.chicken_rank, 1);
        assert_eq!(decoded.chicken_score, 100);
    }
}

fn wire_item(item: &Item) -> ItemBaseInfo {
    ItemBaseInfo {
        item_guid: item.guid,
        item_entry: item.entry,
        stack: item.stack,
        item_bind_info: Some(ItemBindInfo::default()),
        item_infos: [
            (
                1200,
                ro3_proto::romsg::ItemAttrValue {
                    val: Some(ro3_proto::romsg::item_attr_value::Val::LongVal(
                        item.owner_id,
                    )),
                },
            ),
            (
                1201,
                ro3_proto::romsg::ItemAttrValue {
                    val: Some(ro3_proto::romsg::item_attr_value::Val::StrVal(
                        item.owner_name.clone(),
                    )),
                },
            ),
        ]
        .into_iter()
        .collect(),
        ..Default::default()
    }
}

fn pack_weight(data: &GameData, player: &Player) -> i64 {
    player
        .pack
        .values()
        .map(|item| {
            data.row("EatChickenItemConfig", i64::from(item.entry))
                .map_or(0, |row| int(row, "_iWeight"))
                * i64::from(item.stack)
        })
        .sum()
}

fn survivor_roll_pool(data: &GameData, pool: i64) -> Vec<(i32, i32)> {
    let Some(row) = data.row("EatChickenDropPoolConfig", pool) else {
        return Vec::new();
    };
    let mut drops = Vec::new();
    for index in 1..=9 {
        let Some(spec) = row
            .get(format!("_iDropGroup_{index}"))
            .and_then(|value| value.as_array())
        else {
            continue;
        };
        if spec.len() < 2
            || rand::thread_rng().gen_range(0..10_000)
                >= spec.get(1).and_then(int_value).unwrap_or(0)
        {
            continue;
        }
        let Some(group) = spec
            .first()
            .and_then(int_value)
            .and_then(|id| data.row("EatChickenDropGroupConfig", id))
        else {
            continue;
        };
        let Some(choices) = group.as_array() else {
            continue;
        };
        let total = choices
            .iter()
            .map(|choice| int(choice, "_iWeights").max(0))
            .sum::<i64>();
        if total <= 0 {
            continue;
        }
        let rolls = spec.get(2).and_then(int_value).unwrap_or(1).max(1) as i32;
        let count = spec.get(3).and_then(int_value).unwrap_or(1).max(1) as i32;
        for _ in 0..rolls {
            let mut pick = rand::thread_rng().gen_range(0..total);
            let Some(chosen) = choices.iter().find(|choice| {
                pick -= int(choice, "_iWeights").max(0);
                pick < 0
            }) else {
                continue;
            };
            let entry = int(chosen, "_iDropItem") as i32;
            let minimum = int(chosen, "_iMinNumber").max(1) as i32;
            let maximum = (int(chosen, "_iMaxNumber") as i32).max(minimum);
            let amount = count.saturating_mul(if maximum > minimum {
                rand::thread_rng().gen_range(minimum..=maximum)
            } else {
                minimum
            });
            if data.row("EatChickenItemConfig", i64::from(entry)).is_some() {
                drops.push((entry, amount));
            }
        }
    }
    drops
}

fn survivor_add_chest_item(chest: &mut Chest, entry: i32, amount: i32, next_guid: &mut i64) {
    if amount <= 0 {
        return;
    }
    *next_guid = next_guid.saturating_add(1);
    let guid = *next_guid;
    chest.items.insert(
        guid,
        Item {
            guid,
            entry,
            stack: amount,
            owner_id: 0,
            owner_name: String::new(),
        },
    );
}

fn survivor_make_chest(
    data: &GameData,
    state: &mut Match,
    npc: i32,
    pos: [f32; 3],
    face: f32,
) -> Chest {
    state.next_chest = state.next_chest.saturating_add(1);
    let uid = CHEST_UID_BASE | state.next_chest;
    let name = data
        .row("NPCConfig", i64::from(npc))
        .and_then(|row| row.get("_kName"))
        .and_then(|value| {
            value
                .as_str()
                .or_else(|| value.get("_kText").and_then(|value| value.as_str()))
        })
        .unwrap_or("Supply Crate")
        .to_owned();
    Chest {
        uid,
        npc,
        name,
        pos,
        face,
        quality: if (15000501..=15000509).contains(&npc) {
            npc - 15000500
        } else {
            0
        },
        opened: false,
        items: BTreeMap::new(),
    }
}

fn survivor_vars(state: &Match) -> Vec<DungeonVar> {
    let mut vars = vec![
        DungeonVar {
            var_id: ALIVE_PLAYERS,
            vi64: vec![state
                .players
                .values()
                .filter(|player| player.eliminated == 0 && !player.gave_up)
                .count() as i64],
            ..Default::default()
        },
        DungeonVar {
            var_id: ALIVE_TEAMS,
            vi64: vec![state.standing_teams().len() as i64],
            ..Default::default()
        },
        DungeonVar {
            var_id: TOTAL_PLAYERS,
            vi64: vec![state.players.len() as i64],
            ..Default::default()
        },
        DungeonVar {
            var_id: TOTAL_TEAMS,
            vi64: vec![state
                .players
                .values()
                .map(|player| player.team)
                .collect::<HashSet<_>>()
                .len() as i64],
            ..Default::default()
        },
    ];
    if state.battle_start > 0 {
        vars.push(DungeonVar {
            var_id: FREE_RELIVE_TIME,
            vi64: vec![(state.battle_start + FREE_RELIFE_MS) / 1000],
            ..Default::default()
        });
    }
    for id in [POISON_COUNTDOWN, POISON_SHRINK] {
        if let Some(event) = state
            .zone
            .iter()
            .take(state.zone_published.saturating_add(1) as usize)
            .rev()
            .find(|event| event.var == id)
        {
            vars.push(DungeonVar {
                var_id: id,
                vi64: event.values.clone(),
                ..Default::default()
            });
        }
    }
    vars
}

pub fn queue_notify(
    waiting: usize,
    maximum: usize,
) -> ro3_proto::romsg::ChickenMatchPlayerNumNotify {
    ro3_proto::romsg::ChickenMatchPlayerNumNotify {
        player_num: waiting as i64,
        max_num: maximum as i64,
    }
}

pub fn result_notice(
    state: &Match,
    recipient: i64,
    actual_victory: bool,
    mvp: Option<i64>,
    score: Option<(i64, i64, i32, i32)>,
    end: u64,
) -> ChickenResultNotify {
    let ranks = state.ranks(end as i64);
    let my_team = state.player(recipient).map_or(0, |me| me.team);
    let mut notice = ChickenResultNotify {
        has_aborted: !actual_victory,
        battle_start_time: if state.battle_start > 0 {
            state.battle_start / 1000
        } else {
            state.opened
        },
        team_statistics: Some(TeamStatisticsInfo {
            team_id: my_team,
            member_ids: state.team(my_team).map(|player| player.role_id).collect(),
            extra_data: [
                (
                    1012001,
                    i64::from(ranks.get(&my_team).copied().unwrap_or(0)),
                ),
                (1012002, if actual_victory { mvp.unwrap_or(0) } else { 0 }),
            ]
            .into_iter()
            .map(|(key, value)| (key, error(value)))
            .collect(),
            ..Default::default()
        }),
        scene_statistics: [
            (1015001, state.players.len() as i64),
            (
                1015002,
                state
                    .players
                    .values()
                    .map(|player| player.team)
                    .collect::<HashSet<_>>()
                    .len() as i64,
            ),
        ]
        .into_iter()
        .map(|(key, value)| (key, error(value)))
        .collect(),
        ..Default::default()
    };
    for player in state.players.values() {
        let survived = if state.battle_start == 0 {
            0
        } else {
            let until = if player.eliminated > 0 && player.gave_up || player.eliminated > 0 {
                player.eliminated
            } else {
                end as i64
            };
            until.saturating_sub(state.battle_start).max(0) / 1000
        };
        let mut stats = ro3_proto::romsg::RoleStatisticsInfo {
            base_info: Some(StatisticsRoleBaseInfo {
                id: player.role_id,
                name: player.name.clone(),
                job: player.career,
                camp_id: player.team as i32,
                team_id: player.team,
                ..Default::default()
            }),
            totalscore: player.kills,
            total_damage: player.damage,
            total_be_damage: player.injury,
            total_cure: player.healing,
            extra_data: [
                (1001001, player.damage),
                (1001002, player.injury),
                (1001003, player.healing),
                (1001004, player.kills),
                (1001005, player.assists),
                (1001006, player.deaths),
                (1001009, 0),
                (1001010, 0),
                (1001011, 0),
                (1001012, player.free_relife.max(0) as i64),
                (1011001, survived),
                (
                    1011003,
                    ranks.get(&player.team).copied().unwrap_or(0) as i64,
                ),
                (
                    1011004,
                    i64::from(actual_victory && Some(player.role_id) == mvp),
                ),
                (1011005, i64::from(player.career)),
            ]
            .into_iter()
            .map(|(key, value)| (key, error(value)))
            .collect(),
            ..Default::default()
        };
        if player.role_id == recipient {
            if let Some((added, previous, old_rank, new_rank)) = score {
                stats.extra_data.extend([
                    (1011006, error(added)),
                    (1011007, error(0)),
                    (1011008, error(previous)),
                    (1011009, error(0)),
                    (1011010, error(i64::from(old_rank))),
                    (1011011, error(i64::from(new_rank))),
                ]);
            }
        }
        notice.role_statistics.insert(player.role_id, stats);
    }
    notice
}

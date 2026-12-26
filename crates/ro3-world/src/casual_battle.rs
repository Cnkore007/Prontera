//! Mock Battle / Leisure Forty queue, arena camps, scoring and settlement.
//!
//! Upstream evidence: `CasualBattleService.cs`, `.Arena.cs`, `.Madogear.cs` and
//! `.SupplyEffects.cs`. The 60/540/60-second stage machine and whole-party camp
//! balancing are the upstream inferred rules. Madogear remains a separate slice.

use prost::Message;
use ro3_data::{int, int_value, GameData};
use ro3_proto::romsg::{
    AoIBuffInfo, AoICarry, AoICarryInfo, AoIInfoSingle, AoIInfoTotal, AoIProperty,
    CancelMatchNotify, CancelMatchReq, CancelMatchResp, CasualBattleRes, Change3CNtf,
    ChangeVehicleSeatReq, ChangeVehicleSeatRes, CommonDailyActivityReq, CommonDailyActivityRes,
    DbDailyActivityData, DungeonBaseInfoNotify, DungeonResultInfo, DungeonResultNotify,
    DungeonStageModuleData, DungeonTeamInfoNotify, DungeonTeamMemberInfo, DungeonTeamSquadInfo,
    DungeonVar, ExtraValueData, InteractChangeNtf, InteractInfo, MovementInfo,
    MovementTransitionType, NpcInteractionReq, NpcInteractionRsp, PlayerActivityInfo,
    RoleStatisticsInfo, SceneStatisticsInfo, SkillSlotModifyNotify, StartMatchResp,
    StatisticsRoleBaseInfo, SyncVehicleReq, UseInteractActionReq, UseInteractActionRes,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use tracing::warn;

use crate::timed_battle::{CasualBattleRecord, CasualBattleStats, State};

pub const ACTIVITY_ID: i32 = 3304;
pub const FUNCTION_ID: i64 = 5903;
pub const TIME_LIMIT_ID: i64 = 1084;
pub const PROFILE_SYNC: u32 = 5070;
pub const SIGNUP: u32 = 43504;
pub const ERROR_ACTIVITY_PERIOD: i32 = 5801;
pub const SCENE: i64 = 2220104;
pub const RESULT_NOTIFY: u32 = 30132;
pub const TEAM_INFO: u32 = 30441;
pub const TEAM_SET_FLAG: u32 = 30442;
pub const TEAM_FLAG_NOTIFY: u32 = 30443;
pub const TEAM_RALLY: u32 = 30444;
pub const TEAM_RALLY_NOTIFY: u32 = 30445;
pub const TEAM_RALLY_REPLY: u32 = 30446;
pub const TEAM_RALLY_REPLY_NOTIFY: u32 = 30447;
pub const TEAM_FOLLOW: u32 = 30448;
pub const TEAM_FOLLOW_NOTIFY: u32 = 30449;
pub const TEAM_SWAP_POSITION: u32 = 30450;
pub const TEAM_TRANSFER: u32 = 30451;
pub const CAMP_SCORE_VAR: i32 = 304;
pub const PREPARE_VAR: i32 = 921;
pub const OBJECTIVE_VAR: i32 = 10001;
pub const AIR_WALL_VAR: i32 = 133;
pub const SQUAD_SIZE: usize = 5;
pub const PREPARE_SECONDS: i64 = 60;
pub const MAIN_SECONDS: i64 = 540;
pub const BATTLE_SECONDS: i64 = 660;
pub const EXIT_SECONDS: i64 = 30;
pub const SCORE_LIMIT: i64 = 4500;
pub const KILL_CAMP_ROW: i64 = 41006;
pub const KILL_PERSONAL_ROW: i64 = 41003;
pub const ASSIST_PERSONAL_ROW: i64 = 41019;
pub const REVIVE_SECONDS: i64 = 10;
pub const SUPPLY_UID_BASE: i64 = (1 << 52) | (1 << 51);
pub const SUPPLY_UID_END: i64 = SUPPLY_UID_BASE + (1 << 50);
pub const PHARAOH: i32 = 16300006;
pub const HOLD_BUFF: i32 = 16300001;
pub const BATTLEFIELD_SLOT: i32 = 900;
pub const SUMMON_MADOGEAR: i32 = 16305501;
pub const BATTLEFIELD_CATEGORY: i64 = 16300101;
pub const SUPPLIES: i32 = 16300007;
pub const LARGE_SUPPLIES: i32 = 16300012;
pub const SUPPLY_REACH: f32 = 7.0;
pub const SKILL_SLOT_MODIFY: u32 = 31027;
pub const SUPPLY_RESPAWN: i64 = 60;
pub const MADOGEAR: i32 = 16300008;
pub const MADOGEAR_INTERACT: i64 = 1630000801;
pub const MADOGEAR_UID_BASE: i64 = (1 << 52) | (1 << 50);
pub const MADOGEAR_UID_END: i64 = MADOGEAR_UID_BASE + (1 << 49);
const EDGE_GROUPS: [i32; 4] = [24, 44, 55, 65];
const CENTRAL_GROUP: i32 = 76;
const ELITE_GROUP: i32 = 41;
const CENTRAL_ELITE_GROUP: i32 = 79;
const EDGE_HIGH_GROUP: i32 = 78;
const CENTRAL_HIGH_GROUP: i32 = 80;
const EDGE_BUFF_GROUPS: [i32; 4] = [103, 109, 117, 123];
const CENTRAL_BUFF_GROUP: i32 = 131;
const NORMAL_MONSTERS: [i32; 4] = [16300001, 16300002, 16300003, 16300004];
const ELITE_MONSTERS: [i32; 3] = [16300009, 16300010, 16300011];
const OUTER_AT: i64 = 10;
const CENTRAL_AT: i64 = 130;
const BOSS_AT: i64 = 250;
const OUTER_SOON_CHAT: i32 = 5706;
const OUTER_CHAT: i32 = 5704;
const CENTRAL_SOON_CHAT: i32 = 5707;
const CENTRAL_CHAT: i32 = 5705;
const BOSS_SOON_CHAT: i32 = 5708;
const DEATHMATCH_SOON_CHAT: i32 = 5709;
const STREAK_TYPE: i64 = 114;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CasualPayout {
    pub match_id: i64,
    pub role_id: i64,
    pub battle_time: i64,
    pub result_id: String,
    pub won: bool,
    pub outcome: i32,
    pub start_mmr: i32,
    pub mmr_delta: i32,
    pub stats: CasualBattleStats,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
    pub state: String,
    pub start: i64,
    pub end: i64,
}

impl Window {
    pub fn contains(&self, now: i64) -> bool {
        self.start <= now && now < self.end
    }
}

#[derive(Debug, Clone)]
pub struct Group {
    pub id: i64,
    pub members: Vec<(u64, i64)>,
    pub window_start: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArenaUnitKind {
    Monster { group: i32 },
    Boss,
}

#[derive(Debug, Clone)]
pub struct Player {
    pub session_id: u64,
    pub role_id: i64,
    pub name: String,
    pub career: i32,
    pub camp: i32,
    pub score: i64,
    pub kills: i64,
    pub assists: i64,
    pub damage: i64,
    pub damage_taken: i64,
    pub healing: i64,
    pub deaths: i64,
    pub streak: i32,
    pub left: bool,
    pub dead_until: i64,
    pub reviving: bool,
    pub battlefield: i32,
    pub hit_by: HashMap<i64, i64>,
}

#[derive(Debug, Clone)]
pub struct Arena {
    pub monsters: HashMap<i64, ArenaUnitKind>,
    pub madogears: HashMap<i64, Madogear>,
    pub boss: Option<i64>,
    pub boss_damage: HashMap<i64, i64>,
    pub boss_due: i64,
    pub refills: Vec<(i64, i32, crate::SpawnPoint)>,
    pub supplies: BTreeMap<i64, crate::scripted::SceneActorInstance>,
    pub supply_groups: HashMap<i64, i32>,
    pub objective: i32,
    pub started: bool,
    pub outer: bool,
    pub center: bool,
}

impl Default for Arena {
    fn default() -> Self {
        Self {
            monsters: HashMap::new(),
            madogears: HashMap::new(),
            boss: None,
            boss_damage: HashMap::new(),
            boss_due: 0,
            refills: Vec::new(),
            supplies: BTreeMap::new(),
            supply_groups: HashMap::new(),
            objective: 4,
            started: false,
            outer: false,
            center: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Match {
    pub instance_id: i64,
    pub window_start: i64,
    pub open: i64,
    pub players: BTreeMap<i64, Player>,
    pub camp_score: BTreeMap<i32, i64>,
    pub stage: i32,
    pub ending: bool,
    pub settled: bool,
    pub frozen: Option<Vec<ro3_db::OnePieceSettlement>>,
    pub notices: HashMap<i64, DungeonResultNotify>,
    pub exit_at: i64,
    pub failures: u32,
    pub retry_at: i64,
    pub team_leader: HashMap<i32, i64>,
    pub follow: HashMap<i64, i32>,
    pub position_override: HashMap<i64, i32>,
    pub flags: HashMap<i32, ro3_proto::romsg::DungeonTeamFlagInfo>,
    pub rallies: HashMap<i32, i64>,
    pub arena: Arena,
    pub fired: HashSet<String>,
    pub supply_effects: HashMap<i64, SupplyEffect>,
}

#[derive(Debug, Clone)]
pub struct SupplyEffect {
    pub cast: i32,
    pub buff: i32,
    pub pulse: i32,
    pub every_ms: i64,
    pub radius: f32,
    pub debuff: Option<(i32, i64)>,
    pub heals: bool,
    pub until_ms: u64,
    pub next_ms: u64,
    pub serial: u64,
}

#[derive(Debug, Clone)]
pub struct MadogearBuff {
    pub config_id: i32,
    pub expire_ms: u64,
}

#[derive(Debug, Clone)]
pub struct Madogear {
    pub uid: i64,
    pub instance_id: i64,
    pub owner: i64,
    pub camp: i32,
    pub template: ro3_data::MonsterTemplate,
    pub pos: [f32; 3],
    pub face: f32,
    pub hp: i64,
    pub born_ms: u64,
    pub seat_rows: Vec<i64>,
    pub seat_types: Vec<i64>,
    pub seats: Vec<Option<i64>>,
    pub buffs: Vec<MadogearBuff>,
    pub removed: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct MadogearRider {
    pub uid: i64,
    pub seat: usize,
    pub interaction: i64,
}

impl Match {
    fn once(&mut self, key: &str) -> bool {
        self.fired.insert(key.to_owned())
    }

    pub fn deadline(&self) -> i64 {
        self.open.saturating_add(BATTLE_SECONDS)
    }

    pub fn elapsed(&self, now: i64) -> i64 {
        now.saturating_sub(self.open)
            .saturating_sub(PREPARE_SECONDS)
    }

    pub fn player(&self, role_id: i64) -> Option<&Player> {
        self.players.get(&role_id)
    }

    pub fn player_mut(&mut self, role_id: i64) -> Option<&mut Player> {
        self.players.get_mut(&role_id)
    }

    pub fn present_roles(&self) -> Vec<i64> {
        self.players
            .values()
            .filter(|player| !player.left)
            .map(|player| player.role_id)
            .collect()
    }

    pub fn win_camp(&self) -> i32 {
        let camps = self
            .players
            .values()
            .filter(|player| !player.left)
            .map(|player| player.camp)
            .collect::<HashSet<_>>();
        if camps.len() == 1 {
            return camps.into_iter().next().unwrap_or(0);
        }
        let camp1 = self.camp_score.get(&1).copied().unwrap_or(0);
        let camp2 = self.camp_score.get(&2).copied().unwrap_or(0);
        match camp1.cmp(&camp2) {
            std::cmp::Ordering::Less => 2,
            std::cmp::Ordering::Equal => 0,
            std::cmp::Ordering::Greater => 1,
        }
    }

    pub fn role_statistics(&self) -> HashMap<i64, RoleStatisticsInfo> {
        self.players
            .values()
            .map(|player| {
                (
                    player.role_id,
                    RoleStatisticsInfo {
                        base_info: Some(StatisticsRoleBaseInfo {
                            id: player.role_id,
                            name: player.name.clone(),
                            job: player.career,
                            team_id: i64::from(player.camp),
                            camp_id: player.camp,
                            ..Default::default()
                        }),
                        total_damage: player.damage,
                        total_be_damage: player.damage_taken,
                        total_cure: player.healing,
                        totalscore: player.score,
                        extra_data: [
                            (1021005, player.score),
                            (1001004, player.kills),
                            (1001005, player.assists),
                            (1001001, player.damage),
                            (1001002, player.damage_taken),
                            (1001003, player.healing),
                            (1001006, player.deaths),
                        ]
                        .into_iter()
                        .map(|(key, value)| {
                            (
                                key,
                                ExtraValueData {
                                    long_value: value,
                                    ..Default::default()
                                },
                            )
                        })
                        .collect(),
                        ..Default::default()
                    },
                )
            })
            .collect()
    }

    pub fn scene_statistics(&self) -> SceneStatisticsInfo {
        SceneStatisticsInfo {
            dungeon_id: SCENE as i32,
            role_statistics: self.role_statistics(),
            camp_statistics: self
                .camp_score
                .iter()
                .map(|(camp, score)| {
                    (
                        i64::from(*camp),
                        ro3_proto::romsg::CampStatisticsInfo {
                            camp_id: i64::from(*camp),
                            extra_data: [(
                                1041003,
                                ExtraValueData {
                                    long_value: *score,
                                    ..Default::default()
                                },
                            )]
                            .into_iter()
                            .collect(),
                            ..Default::default()
                        },
                    )
                })
                .collect(),
            ..Default::default()
        }
    }

    pub fn statistics(&self, now: i64) -> ro3_proto::romsg::DungeonStatisticsInfoWithDungeon {
        ro3_proto::romsg::DungeonStatisticsInfoWithDungeon {
            statistics_id: self.instance_id,
            dungeon_id: SCENE as i32,
            statistics_time: now.saturating_mul(1000),
            scene_statistics: [(0, self.scene_statistics())].into_iter().collect(),
            ..Default::default()
        }
    }

    pub fn result_info(&self, role_id: i64, now: i64) -> DungeonResultInfo {
        let win_camp = self.win_camp();
        let won = win_camp != 0
            && self
                .players
                .get(&role_id)
                .is_some_and(|player| player.camp == win_camp);
        let mvp = self
            .players
            .values()
            .filter(|candidate| candidate.camp == win_camp)
            .max_by(|left, right| {
                left.score
                    .cmp(&right.score)
                    .then_with(|| left.kills.cmp(&right.kills))
                    .then_with(|| right.role_id.cmp(&left.role_id))
            });
        let mut info = DungeonResultInfo {
            result: if won { 1 } else { 2 },
            win_camp,
            dungeon_id: SCENE as i32,
            statistics_id: self.instance_id,
            statistics_time: now.saturating_mul(1000),
            dungeon_start_timestamp: self.open.saturating_mul(1000),
            scene_statistics: [(0, self.scene_statistics())].into_iter().collect(),
            ..Default::default()
        };
        if let Some(mvp) = mvp {
            info.meta_data
                .insert("mvpPlayerId".into(), mvp.role_id.to_string());
        }
        info
    }

    pub fn base_info(&self, _now: i64) -> DungeonBaseInfoNotify {
        let prepare_end = self.open.saturating_add(PREPARE_SECONDS);
        let main_end = prepare_end.saturating_add(MAIN_SECONDS);
        let (start, end, next_end) = match self.stage {
            0 => (self.open, prepare_end, main_end),
            1 => (prepare_end, main_end, self.deadline()),
            _ => (main_end, self.deadline(), 0),
        };
        let walls = if self.stage == 0 && !self.ending {
            vec![35, 36, 900]
        } else {
            vec![900]
        };
        DungeonBaseInfoNotify {
            dungeon_entry: SCENE,
            dungeon_id: self.instance_id,
            stage: self.stage,
            change_type: ro3_proto::romsg::dungeon_base_info_notify::EChangeType::All as i32,
            stage_module_data: Some(DungeonStageModuleData {
                map_state: if self.ending { 2 } else { 1 },
                stage: self.stage,
                map_state_start_time: self.open.saturating_mul(1000),
                map_state_end_time: self.deadline().saturating_mul(1000),
                stage_start_time: start.saturating_mul(1000),
                stage_end_time: end.saturating_mul(1000),
                next_stage_start_time: if next_end == 0 {
                    0
                } else {
                    end.saturating_mul(1000)
                },
                next_stage_end_time: next_end.saturating_mul(1000),
                ..Default::default()
            }),
            vars: vec![
                DungeonVar {
                    var_id: CAMP_SCORE_VAR,
                    vi64: vec![
                        1,
                        self.camp_score.get(&1).copied().unwrap_or(0),
                        2,
                        self.camp_score.get(&2).copied().unwrap_or(0),
                    ],
                    ..Default::default()
                },
                DungeonVar {
                    var_id: PREPARE_VAR,
                    vi64: vec![prepare_end.saturating_mul(1000)],
                    ..Default::default()
                },
                DungeonVar {
                    var_id: OBJECTIVE_VAR,
                    vi64: vec![i64::from(self.arena.objective)],
                    ..Default::default()
                },
                DungeonVar {
                    var_id: AIR_WALL_VAR,
                    vi64: walls,
                    group_type: 1,
                    group_id: 9,
                    ..Default::default()
                },
            ],
            ..Default::default()
        }
    }

    fn squad_index(&self, role_id: i64, parties: &crate::party::PartyService) -> Option<i32> {
        self.roster(self.player(role_id)?.camp, parties)
            .squads
            .iter()
            .find_map(|(index, squad)| squad.members.contains_key(&role_id).then_some(*index))
    }

    pub fn roster(&self, camp: i32, parties: &crate::party::PartyService) -> DungeonTeamInfoNotify {
        let members = self
            .players
            .values()
            .filter(|player| !player.left && player.camp == camp)
            .collect::<Vec<_>>();
        let mut units = Vec::new();
        let mut placed = HashSet::new();
        for player in &members {
            if !placed.insert(player.role_id) {
                continue;
            }
            let party = parties
                .team_of(player.role_id)
                .map(|party| {
                    party
                        .members
                        .iter()
                        .map(|member| member.guid)
                        .filter(|role| members.iter().any(|member| member.role_id == *role))
                        .collect::<Vec<_>>()
                })
                .filter(|members| !members.is_empty())
                .unwrap_or_else(|| vec![player.role_id]);
            placed.extend(party.iter().copied());
            units.push(party);
        }
        units.sort_by(|left, right| {
            right
                .len()
                .cmp(&left.len())
                .then_with(|| left.iter().min().cmp(&right.iter().min()))
        });
        let mut squads = Vec::<Vec<i64>>::new();
        for unit in units {
            let Some(index) = squads
                .iter()
                .position(|squad| squad.len().saturating_add(unit.len()) <= SQUAD_SIZE)
            else {
                squads.push(unit);
                continue;
            };
            squads[index].extend(unit);
        }
        let mut wire_squads = HashMap::new();
        for (index, squad) in squads.into_iter().enumerate() {
            let leader = parties
                .team_of(squad[0])
                .map(|party| party.leader)
                .filter(|leader| squad.contains(leader))
                .unwrap_or(squad[0]);
            let default = squad
                .iter()
                .copied()
                .enumerate()
                .map(|(position, role)| (role, position))
                .collect::<HashMap<_, _>>();
            let mut overrides = self.position_override.clone();
            overrides.entry(leader).or_insert(0);
            for role in &squad {
                overrides.entry(*role).or_insert(default[role] as i32);
            }
            let mut ordered = squad.clone();
            ordered.sort_by_key(|role| {
                overrides
                    .get(role)
                    .copied()
                    .filter(|position| {
                        let first = (index * SQUAD_SIZE) as i32;
                        *position >= first && *position < first + SQUAD_SIZE as i32
                    })
                    .unwrap_or((index * SQUAD_SIZE) as i32 + default[role] as i32)
            });
            let mut wire_members = HashMap::new();
            for (offset, role) in ordered.into_iter().enumerate() {
                wire_members.insert(
                    role,
                    DungeonTeamMemberInfo {
                        guid: role,
                        position: (index * SQUAD_SIZE + offset) as i32,
                        follow_type: self.follow.get(&role).copied().unwrap_or_default(),
                    },
                );
            }
            wire_squads.insert(
                (index + 1) as i32,
                DungeonTeamSquadInfo {
                    squad_idx: (index + 1) as i32,
                    squad_leader_guid: leader,
                    members: wire_members,
                },
            );
        }
        let leader = self
            .team_leader
            .get(&camp)
            .copied()
            .filter(|role| members.iter().any(|member| member.role_id == *role))
            .or_else(|| {
                wire_squads
                    .values()
                    .next()
                    .map(|squad| squad.squad_leader_guid)
            })
            .unwrap_or(0);
        let flags = self
            .flags
            .iter()
            .filter(|(index, _)| wire_squads.contains_key(index))
            .map(|(index, flag)| (*index, *flag))
            .collect();
        DungeonTeamInfoNotify {
            team_id: self.instance_id,
            leader_guid: leader,
            squads: wire_squads,
            flags,
            team_type: ro3_proto::romsg::DungeonTeamType::Team as i32,
            ..Default::default()
        }
    }
}

impl Default for Match {
    fn default() -> Self {
        Self {
            instance_id: 0,
            window_start: 0,
            open: 0,
            players: BTreeMap::new(),
            camp_score: BTreeMap::from([(1, 0), (2, 0)]),
            stage: 0,
            ending: false,
            settled: false,
            frozen: None,
            notices: HashMap::new(),
            exit_at: 0,
            failures: 0,
            retry_at: 0,
            team_leader: HashMap::new(),
            follow: HashMap::new(),
            position_override: HashMap::new(),
            flags: HashMap::new(),
            rallies: HashMap::new(),
            arena: Arena::default(),
            fired: HashSet::new(),
            supply_effects: HashMap::new(),
        }
    }
}

impl Default for Player {
    fn default() -> Self {
        Self {
            session_id: 0,
            role_id: 0,
            name: String::new(),
            career: 0,
            camp: 1,
            score: 0,
            kills: 0,
            assists: 0,
            damage: 0,
            damage_taken: 0,
            healing: 0,
            deaths: 0,
            streak: 0,
            left: false,
            dead_until: 0,
            reviving: false,
            battlefield: 0,
            hit_by: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AwardScope {
    Personal,
    Camp,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ScoreRow {
    pub personal: i64,
    pub camp: i64,
}

pub fn score_row(data: &GameData, id: i64) -> ScoreRow {
    let mut result = ScoreRow::default();
    let Some(values) = data
        .row("BattleEventPointConfig", id)
        .and_then(|row| row.get("_kScore"))
        .and_then(serde_json::Value::as_array)
    else {
        return result;
    };
    for pair in values.as_chunks::<2>().0 {
        let (Some(scope), Some(value)) = (pair[0].as_i64(), pair[1].as_i64()) else {
            continue;
        };
        match scope {
            2 => result.personal = result.personal.saturating_add(value),
            4 => result.camp = result.camp.saturating_add(value),
            _ => {}
        }
    }
    result
}

pub fn balance_groups(groups: Vec<Group>) -> (Vec<Group>, Vec<Group>) {
    let mut pending = groups;
    pending.sort_by(|left, right| {
        right
            .members
            .len()
            .cmp(&left.members.len())
            .then_with(|| left.id.cmp(&right.id))
    });
    let mut camps: [Vec<Group>; 2] = [Vec::new(), Vec::new()];
    for group in pending {
        let size = group.members.len();
        let counts = [
            camps[0]
                .iter()
                .map(|group| group.members.len())
                .sum::<usize>(),
            camps[1]
                .iter()
                .map(|group| group.members.len())
                .sum::<usize>(),
        ];
        let index = usize::from(counts[0] > counts[1]);
        if counts[index].saturating_add(size) <= 40 {
            camps[index].push(group);
        }
    }
    (camps[0].clone(), camps[1].clone())
}

pub fn select_casual_round(groups: &[Group]) -> (Vec<Group>, Vec<Group>, HashMap<i64, i32>) {
    let mut ordered = groups.to_vec();
    ordered.sort_by_key(|group| group.id);
    let mut selected = Vec::new();
    let mut queued = Vec::new();
    let mut counts = [0_usize; 2];
    let mut camps = HashMap::new();
    for group in ordered {
        let candidates = [(1, counts[0]), (2, counts[1])];
        let Some((camp, _)) = candidates
            .into_iter()
            .filter(|(_, count)| count + group.members.len() <= 40)
            .min_by_key(|(_, count)| *count)
        else {
            queued.push(group);
            continue;
        };
        counts[(camp - 1) as usize] += group.members.len();
        for (_, role) in &group.members {
            camps.insert(*role, camp);
        }
        selected.push(group);
    }
    (selected, queued, camps)
}

#[derive(Debug, Default)]
pub struct Runtime {
    pub groups: Vec<Group>,
    pub next_id: i64,
    pub last_phase: Option<String>,
    pub formed_window: i64,
    pub matches: HashMap<i64, Match>,
    pub next_supply_id: i64,
    supply_serial: u64,
    madogear_serial: u64,
    effect_serial: u64,
}

/// Evaluates the authored weekly TimeLimitConfig segments in realm-local time.
/// The 1084 rows use Monday-zero `_iWeekStart/_iWeekEnd` second offsets.
pub fn segments(data: &GameData, now: i64, offset: i64, server_open: i64) -> Vec<Window> {
    let local_day = now.saturating_add(offset).div_euclid(86_400);
    let monday = local_day.saturating_sub((local_day + 3).rem_euclid(7));
    let monday_unix = monday.saturating_mul(86_400).saturating_sub(offset);
    // ActivityClock anchors Week at the ceiling of the realm opening. A realm
    // opened after Monday therefore starts with the following week's segments.
    let anchor = if server_open > monday_unix {
        monday_unix.saturating_add(604_800)
    } else {
        monday_unix
    };
    let mut windows = Vec::new();
    for row in data.table("TimeLimitConfig").values() {
        if int(row, "_iTimeLimitId") != TIME_LIMIT_ID {
            continue;
        }
        let Some(start_offset) = row.get("_iWeekStart").and_then(int_value) else {
            continue;
        };
        let Some(end_offset) = row.get("_iWeekEnd").and_then(int_value) else {
            continue;
        };
        if start_offset < 0 || end_offset <= start_offset {
            continue;
        }
        let state = row
            .get("_strStateName")
            .and_then(serde_json::Value::as_str)
            .filter(|state| !state.is_empty())
            .unwrap_or("Start")
            .to_owned();
        let first_week = if anchor > now { 0 } else { -1 };
        for week in first_week..=1 {
            let start = anchor
                .saturating_add(week * 604_800)
                .saturating_add(start_offset);
            let end = anchor
                .saturating_add(week * 604_800)
                .saturating_add(end_offset);
            if start >= server_open && end > start {
                windows.push(Window {
                    state: state.clone(),
                    start,
                    end,
                });
            }
        }
    }
    windows.sort_by_key(|window| (window.start, window.end));
    windows
}

pub fn current_window(data: &GameData, now: i64, offset: i64, server_open: i64) -> Option<Window> {
    segments(data, now, offset, server_open)
        .into_iter()
        .find(|window| window.contains(now))
}

pub fn project_daily(
    daily: &mut ro3_proto::romsg::DbDailyActivityInfo,
    windows: &[Window],
    now: i64,
) {
    let current = windows.iter().find(|window| window.contains(now));
    let next = windows.iter().find(|window| window.start > now);
    let outer = current.or(next);
    let row = daily
        .activity_data
        .entry(ACTIVITY_ID)
        .or_insert_with(|| DbDailyActivityData {
            activity_id: ACTIVITY_ID,
            ..Default::default()
        });
    row.start_time = outer.map_or(1, |window| window.start);
    row.end_time = outer.map_or(2, |window| window.end);
    row.activity_info = Some(PlayerActivityInfo {
        activity_param: Some(Default::default()),
        activity_key: ACTIVITY_ID.to_string(),
        activity_instance: current.map_or(0, |window| window.start),
        state: current.map_or_else(|| "_close".to_owned(), |window| window.state.clone()),
        is_enter_complete: current.is_some(),
        playbook: 101,
        cur_start_time: current.map_or(0, |window| window.start),
        cur_end_time: current.map_or(0, |window| window.end),
        ..Default::default()
    });
}

fn wire_stats(stats: &CasualBattleStats) -> ro3_proto::romsg::CasualBattleStats {
    ro3_proto::romsg::CasualBattleStats {
        personal_score: stats.personal_score,
        damage: stats.damage,
        kills: stats.kills,
        assists: stats.assists,
        damage_taken: stats.damage_taken,
        healing: stats.healing,
    }
}

impl State {
    pub fn casual_profile(
        &self,
        start_mmr: i32,
        version: i64,
    ) -> ro3_proto::romsg::DbCasualBattleInfoIncrement {
        use ro3_proto::romsg::db_casual_battle_info_increment as inc;
        let records = self
            .casual_records
            .iter()
            .map(|record| ro3_proto::romsg::CasualBattleHistoryRecord {
                result_id: record.result_id.clone(),
                battle_time: record.battle_time,
                outcome: record.outcome,
            })
            .collect();
        ro3_proto::romsg::DbCasualBattleInfoIncrement {
            version,
            sync_all_mark: true,
            mmr: Some(if self.casual_mmr == 0 {
                start_mmr
            } else {
                self.casual_mmr
            }),
            recent_records: Some(inc::RecentRecordsFieldIncrement {
                value: Some(inc::recent_records_field_increment::Value::All(
                    inc::RecentRecordsRepeatedOrigin { value: records },
                )),
            }),
            best_record: Some(inc::BestRecordFieldIncrement {
                value: Some(inc::best_record_field_increment::Value::All(wire_stats(
                    &self.casual_best,
                ))),
            }),
            lifetime_total: Some(inc::LifetimeTotalFieldIncrement {
                value: Some(inc::lifetime_total_field_increment::Value::All(wire_stats(
                    &self.casual_total,
                ))),
            }),
        }
    }
}

impl crate::LoopState {
    pub(crate) async fn casual_team_message(
        &mut self,
        session_id: u64,
        message: u32,
        body: &[u8],
    ) -> Result<(), String> {
        let Some((instance_id, camp)) = self.casual_match(session_id) else {
            self.send_game_encoded(
                session_id,
                message,
                &match message {
                    TEAM_TRANSFER => ro3_proto::romsg::DungeonTeamTransferResp {
                        result: crate::ERROR_PARAMETER,
                    }
                    .encode_to_vec(),
                    TEAM_FOLLOW => ro3_proto::romsg::DungeonTeamFollowResp {
                        result: crate::ERROR_PARAMETER,
                    }
                    .encode_to_vec(),
                    TEAM_SWAP_POSITION => ro3_proto::romsg::DungeonTeamSwapPositionResp {
                        result: crate::ERROR_PARAMETER,
                    }
                    .encode_to_vec(),
                    TEAM_SET_FLAG => ro3_proto::romsg::DungeonTeamSetFlagResp {
                        result: crate::ERROR_PARAMETER,
                        ..Default::default()
                    }
                    .encode_to_vec(),
                    TEAM_RALLY => ro3_proto::romsg::DungeonTeamRallyResp {
                        result: crate::ERROR_PARAMETER,
                        ..Default::default()
                    }
                    .encode_to_vec(),
                    TEAM_RALLY_REPLY => ro3_proto::romsg::DungeonTeamRallyReplyResp {
                        result: crate::ERROR_PARAMETER,
                    }
                    .encode_to_vec(),
                    _ => return Ok(()),
                },
            );
            return Ok(());
        };
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return Ok(());
        };
        let code;
        let mut squad_index = 0;
        let response = match message {
            TEAM_TRANSFER => {
                let req = ro3_proto::romsg::DungeonTeamTransferReq::decode(body)
                    .map_err(|_| "bad DungeonTeamTransferReq")?;
                let Some(match_state) = self.casual_battle.matches.get(&instance_id) else {
                    return Ok(());
                };
                let leader = match_state.roster(camp, &self.parties).leader_guid;
                code = if role_id != leader {
                    crate::ERROR_NO_PERMISSION
                } else if !match_state
                    .players
                    .get(&req.target_guid)
                    .is_some_and(|player| !player.left && player.camp == camp)
                {
                    crate::ERROR_PARAMETER
                } else if let Some(match_state) = self.casual_battle.matches.get_mut(&instance_id) {
                    match_state.team_leader.insert(camp, req.target_guid);
                    0
                } else {
                    crate::ERROR_PARAMETER
                };
                ro3_proto::romsg::DungeonTeamTransferResp { result: code }.encode_to_vec()
            }
            TEAM_FOLLOW => {
                let req = ro3_proto::romsg::DungeonTeamFollowReq::decode(body)
                    .map_err(|_| "bad DungeonTeamFollowReq")?;
                let mut follow_type = 0;
                let mut is_follow = false;
                code = if req.is_follow && req.follow_type == 0 {
                    crate::ERROR_PARAMETER
                } else if let Some(match_state) = self.casual_battle.matches.get_mut(&instance_id) {
                    if req.is_follow {
                        match_state.follow.insert(role_id, req.follow_type);
                    } else {
                        match_state.follow.remove(&role_id);
                    }
                    if let Some(&current) = match_state.follow.get(&role_id) {
                        follow_type = current;
                        is_follow = true;
                    }
                    0
                } else {
                    crate::ERROR_PARAMETER
                };
                if code == 0 {
                    self.broadcast_casual_team(
                        instance_id,
                        camp,
                        TEAM_FOLLOW_NOTIFY,
                        &ro3_proto::romsg::DungeonTeamFollowNotify {
                            follower_guid: role_id,
                            follow_type,
                            is_follow,
                        },
                    );
                }
                ro3_proto::romsg::DungeonTeamFollowResp { result: code }.encode_to_vec()
            }
            TEAM_SWAP_POSITION => {
                let req = ro3_proto::romsg::DungeonTeamSwapPositionReq::decode(body)
                    .map_err(|_| "bad DungeonTeamSwapPositionReq")?;
                let Some(match_state) = self.casual_battle.matches.get(&instance_id) else {
                    return Ok(());
                };
                let roster = match_state.roster(camp, &self.parties);
                let squad = roster
                    .squads
                    .values()
                    .find(|squad| squad.members.contains_key(&role_id));
                let first = squad.and_then(|squad| {
                    squad.members.iter().find_map(|(guid, member)| {
                        (member.position == req.position_first).then_some(*guid)
                    })
                });
                let second = squad.and_then(|squad| {
                    squad.members.iter().find_map(|(guid, member)| {
                        (member.position == req.position_second).then_some(*guid)
                    })
                });
                code = if squad.is_none_or(|squad| squad.squad_leader_guid != role_id) {
                    crate::ERROR_NO_PERMISSION
                } else if let (Some(first), Some(second)) = (first, second) {
                    if first == second {
                        crate::ERROR_PARAMETER
                    } else if let Some(match_state) =
                        self.casual_battle.matches.get_mut(&instance_id)
                    {
                        match_state
                            .position_override
                            .insert(first, req.position_second);
                        match_state
                            .position_override
                            .insert(second, req.position_first);
                        0
                    } else {
                        crate::ERROR_PARAMETER
                    }
                } else {
                    crate::ERROR_PARAMETER
                };
                ro3_proto::romsg::DungeonTeamSwapPositionResp { result: code }.encode_to_vec()
            }
            TEAM_SET_FLAG => {
                let req = ro3_proto::romsg::DungeonTeamSetFlagReq::decode(body)
                    .map_err(|_| "bad DungeonTeamSetFlagReq")?;
                let Some(match_state) = self.casual_battle.matches.get(&instance_id) else {
                    return Ok(());
                };
                let roster = match_state.roster(camp, &self.parties);
                let squad = roster
                    .squads
                    .values()
                    .find(|squad| squad.members.contains_key(&role_id));
                code = if let Some(squad) = squad.filter(|squad| squad.squad_leader_guid == role_id)
                {
                    if let Some(flag) = req.flag_info.as_ref() {
                        if flag.r#type == ro3_proto::romsg::DungeonTeamFlagType::Player as i32
                            && !squad.members.contains_key(&flag.target_guid)
                        {
                            crate::ERROR_PARAMETER
                        } else if let Some(match_state) =
                            self.casual_battle.matches.get_mut(&instance_id)
                        {
                            squad_index = squad.squad_idx;
                            if flag.r#type == ro3_proto::romsg::DungeonTeamFlagType::None as i32 {
                                match_state.flags.remove(&squad_index);
                            } else {
                                match_state.flags.insert(squad_index, *flag);
                            }
                            0
                        } else {
                            crate::ERROR_PARAMETER
                        }
                    } else {
                        crate::ERROR_PARAMETER
                    }
                } else {
                    crate::ERROR_NO_PERMISSION
                };
                if code == 0 {
                    let mut flags = HashMap::new();
                    if let Some(flag) = self
                        .casual_battle
                        .matches
                        .get(&instance_id)
                        .and_then(|match_state| match_state.flags.get(&squad_index))
                    {
                        flags.insert(squad_index, *flag);
                    }
                    self.broadcast_casual_team(
                        instance_id,
                        camp,
                        TEAM_FLAG_NOTIFY,
                        &ro3_proto::romsg::DungeonTeamFlagNotify {
                            squad_idx: squad_index,
                            flags,
                        },
                    );
                }
                ro3_proto::romsg::DungeonTeamSetFlagResp {
                    result: code,
                    slot: squad_index,
                }
                .encode_to_vec()
            }
            TEAM_RALLY => {
                let req = ro3_proto::romsg::DungeonTeamRallyReq::decode(body)
                    .map_err(|_| "bad DungeonTeamRallyReq")?;
                let _ = req;
                let Some(match_state) = self.casual_battle.matches.get(&instance_id) else {
                    return Ok(());
                };
                let roster = match_state.roster(camp, &self.parties);
                let squad = roster
                    .squads
                    .values()
                    .find(|squad| squad.members.contains_key(&role_id));
                code = if let Some(squad) = squad.filter(|squad| squad.squad_leader_guid == role_id)
                {
                    if let Some(match_state) = self.casual_battle.matches.get_mut(&instance_id) {
                        squad_index = squad.squad_idx;
                        match_state.rallies.insert(squad_index, role_id);
                        0
                    } else {
                        crate::ERROR_PARAMETER
                    }
                } else {
                    crate::ERROR_NO_PERMISSION
                };
                if code == 0 {
                    self.broadcast_casual_team(
                        instance_id,
                        camp,
                        TEAM_RALLY_NOTIFY,
                        &ro3_proto::romsg::DungeonTeamRallyNotify {
                            oper_guid: role_id,
                            squad_idx: squad_index,
                        },
                    );
                }
                ro3_proto::romsg::DungeonTeamRallyResp {
                    result: code,
                    squad_idx: squad_index,
                }
                .encode_to_vec()
            }
            TEAM_RALLY_REPLY => {
                let req = ro3_proto::romsg::DungeonTeamRallyReplyReq::decode(body)
                    .map_err(|_| "bad DungeonTeamRallyReplyReq")?;
                let squad = self
                    .casual_battle
                    .matches
                    .get(&instance_id)
                    .and_then(|match_state| {
                        let index = match_state.squad_index(role_id, &self.parties)?;
                        match_state.rallies.contains_key(&index).then_some(index)
                    });
                code = if let Some(index) = squad {
                    squad_index = index;
                    0
                } else {
                    crate::ERROR_PARAMETER
                };
                if code == 0 {
                    self.broadcast_casual_team(
                        instance_id,
                        camp,
                        TEAM_RALLY_REPLY_NOTIFY,
                        &ro3_proto::romsg::DungeonTeamRallyReplyNotify {
                            reply_guid: role_id,
                            is_agree: req.is_agree,
                            squad_idx: squad_index,
                        },
                    );
                }
                ro3_proto::romsg::DungeonTeamRallyReplyResp { result: code }.encode_to_vec()
            }
            _ => return Ok(()),
        };
        self.send_game_encoded(session_id, message, &response);
        if code == 0
            && matches!(
                message,
                TEAM_TRANSFER | TEAM_FOLLOW | TEAM_SWAP_POSITION | TEAM_SET_FLAG
            )
        {
            self.broadcast_casual_roster(instance_id, camp);
        }
        Ok(())
    }

    pub(crate) fn casual_match(&self, session_id: u64) -> Option<(i64, i32)> {
        let role = self.sessions.get(&session_id)?.role.as_ref()?;
        let (instance_id, match_state) = self
            .casual_battle
            .matches
            .iter()
            .find(|(_, match_state)| match_state.instance_id == role.instance_id)?;
        let player = match_state.player(role.row.id)?;
        (!match_state.ending && !player.left).then_some((*instance_id, player.camp))
    }

    pub(crate) fn casual_enemies(&self, session_id: u64, target_role: i64) -> bool {
        let Some((instance_id, camp)) = self.casual_match(session_id) else {
            return false;
        };
        self.sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .is_some_and(|role| !role.dead && !role.scene_loading)
            && self
                .casual_battle
                .matches
                .get(&instance_id)
                .is_some_and(|match_state| {
                    match_state
                        .player(target_role)
                        .is_some_and(|target| !target.left && target.camp != camp)
                })
    }

    pub(crate) fn casual_enemy_target(
        &self,
        session_id: u64,
        requested: i64,
        center: [f32; 3],
    ) -> Option<i64> {
        if requested > 0 && self.casual_enemies(session_id, requested) {
            return Some(requested);
        }
        let (instance_id, camp) = self.casual_match(session_id)?;
        let match_state = self.casual_battle.matches.get(&instance_id)?;
        match_state
            .players
            .values()
            .filter(|player| !player.left && player.camp != camp)
            .filter_map(|player| {
                let session = self.role_owner.get(&player.role_id)?;
                let role = self.sessions.get(session)?.role.as_ref()?;
                (!role.dead && !role.scene_loading && role.instance_id == instance_id)
                    .then_some((crate::distance_xz(center, role.pos), role.row.id))
            })
            .min_by(|left, right| left.0.total_cmp(&right.0).then(left.1.cmp(&right.1)))
            .map(|(_, role)| role)
    }

    pub(crate) fn casual_base_info(
        &self,
        scene: i64,
        instance_id: i64,
    ) -> Option<DungeonBaseInfoNotify> {
        (scene == SCENE)
            .then(|| {
                self.casual_battle
                    .matches
                    .get(&instance_id)
                    .map(|match_state| match_state.base_info(crate::now_secs() as i64))
            })
            .flatten()
    }

    fn broadcast_casual_base(&self, instance_id: i64) {
        let Some(match_state) = self.casual_battle.matches.get(&instance_id) else {
            return;
        };
        let info = match_state.base_info(crate::now_secs() as i64);
        for (session, role) in &self.sessions {
            if role.role.as_ref().is_some_and(|role| {
                role.instance_id == instance_id
                    && !role.scene_loading
                    && match_state
                        .player(role.row.id)
                        .is_some_and(|player| !player.left)
            }) {
                self.send_game(*session, crate::msg_id::DUNGEON_BASE_INFO, &info);
            }
        }
    }

    fn broadcast_casual_roster(&self, instance_id: i64, camp: i32) {
        let Some(match_state) = self.casual_battle.matches.get(&instance_id) else {
            return;
        };
        let info = match_state.roster(camp, &self.parties);
        for (session, role) in &self.sessions {
            if role.role.as_ref().is_some_and(|role| {
                role.instance_id == instance_id
                    && !role.scene_loading
                    && match_state
                        .player(role.row.id)
                        .is_some_and(|player| !player.left && player.camp == camp)
            }) {
                self.send_game(*session, TEAM_INFO, &info);
            }
        }
    }

    fn broadcast_casual_team<T: prost::Message>(
        &self,
        instance_id: i64,
        camp: i32,
        message: u32,
        notify: &T,
    ) {
        let Some(match_state) = self.casual_battle.matches.get(&instance_id) else {
            return;
        };
        for (session, role) in &self.sessions {
            if role.role.as_ref().is_some_and(|role| {
                role.instance_id == instance_id
                    && !role.scene_loading
                    && match_state
                        .player(role.row.id)
                        .is_some_and(|player| !player.left && player.camp == camp)
            }) {
                self.send_game(*session, message, notify);
            }
        }
    }

    pub(crate) async fn enter_casual_match(
        &mut self,
        instance_id: i64,
        members: Vec<(u64, i64)>,
        camps: HashMap<i64, i32>,
    ) {
        for (session_id, role_id) in members {
            self.send_game(
                session_id,
                crate::msg_id::DUNGEON_ENTER,
                &ro3_proto::romsg::EnterDungeonRsp { result: 0 },
            );
            let point = camps.get(&role_id).and_then(|camp| {
                self.world_data
                    .map(SCENE)
                    .points
                    .get(&if *camp == 1 { 23 } else { 34 })
                    .copied()
            });
            let fallback = self.world_data.map(SCENE).arrival();
            let Some(point) = point.or(fallback) else {
                continue;
            };
            self.cross_map_travel(
                session_id,
                SCENE,
                ro3_data::MapPoint {
                    x: point.x,
                    y: point.y,
                    z: point.z,
                    face: point.face,
                },
                instance_id,
            );
        }
    }

    pub(crate) fn casual_statistics(
        &self,
        session_id: u64,
    ) -> Option<ro3_proto::romsg::DungeonStatisticsInfoWithDungeon> {
        let (instance_id, _) = self.casual_match(session_id)?;
        self.casual_battle
            .matches
            .get(&instance_id)
            .map(|match_state| match_state.statistics(crate::now_secs() as i64))
    }

    pub(crate) fn on_casual_scene_loaded(&mut self, session_id: u64) {
        if let Some((instance_id, camp)) = self.casual_match(session_id) {
            if let Some(match_state) = self.casual_battle.matches.get(&instance_id) {
                self.send_game(
                    session_id,
                    crate::msg_id::DUNGEON_BASE_INFO,
                    &match_state.base_info(crate::now_secs() as i64),
                );
            }
            self.broadcast_casual_roster(instance_id, camp);
            if let Some(role_id) = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .map(|role| role.row.id)
            {
                let held = self
                    .casual_battle
                    .matches
                    .get(&instance_id)
                    .and_then(|match_state| match_state.player(role_id))
                    .map(|player| player.battlefield)
                    .unwrap_or(0);
                if held > 0 {
                    self.send_game(
                        session_id,
                        SKILL_SLOT_MODIFY,
                        &SkillSlotModifyNotify {
                            r#type: 2,
                            skill_id: held,
                            slot: BATTLEFIELD_SLOT,
                            interaction: true,
                            enable: true,
                            ..Default::default()
                        },
                    );
                    self.casual_sync_wheel(session_id, role_id);
                }
            }
        }
        self.casual_madogear_seen(session_id);
    }

    pub(crate) fn casual_madogear_seen(&self, session_id: u64) {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        let Some(match_state) = self.casual_battle.matches.get(&role.instance_id) else {
            return;
        };
        for unit in match_state.arena.madogears.values() {
            for role_id in unit.seats.iter().flatten() {
                if self.role_owner.get(role_id) == Some(&session_id) {
                    let notify = InteractChangeNtf {
                        uid: *role_id,
                        data_info: Some(InteractInfo {
                            e_type: ro3_proto::romsg::interact_info::EState::Vehicle as i32,
                            state_id: 3,
                            interact_config_id: MADOGEAR_INTERACT as i32,
                            active_obj_id: unit.uid,
                            ..Default::default()
                        }),
                        ..Default::default()
                    };
                    self.send_game(
                        session_id,
                        crate::war_projectiles::MSG_INTERACT_CHANGE_NTF,
                        &notify,
                    );
                    let carry_type = unit.seat_types[unit
                        .seats
                        .iter()
                        .position(|seat| *seat == Some(*role_id))
                        .unwrap_or(0)] as i32;
                    let total = AoIInfoTotal {
                        aoi_data: vec![AoIInfoSingle {
                            entity_uuid: *role_id as u64,
                            carry_info: Some(AoICarryInfo {
                                be_carried: Some(AoICarry {
                                    id: unit.uid as u64,
                                    carry_slot: unit
                                        .seats
                                        .iter()
                                        .position(|seat| *seat == Some(*role_id))
                                        .unwrap_or(0)
                                        as i32,
                                    carry_offset: Some(ro3_proto::romsg::Vec3::default()),
                                    carry_type,
                                }),
                                ..Default::default()
                            }),
                            ..Default::default()
                        }],
                        ao_i_tick_ms: 50,
                        tick_now_ms: crate::now_ms(),
                        ..Default::default()
                    };
                    self.send_game(session_id, 31036, &total);
                    let change_3c = self
                        .world_data
                        .data()
                        .row(
                            "VehicleSeatConfig",
                            unit.seat_rows[unit
                                .seats
                                .iter()
                                .position(|seat| *seat == Some(*role_id))
                                .unwrap_or(0)],
                        )
                        .map(|row| ro3_data::int(row, "_iChange3C") as i32)
                        .unwrap_or(0);
                    self.send_game(
                        session_id,
                        crate::war_vehicles::MSG_CHANGE_3C_NTF,
                        &Change3CNtf { cfg_id: change_3c },
                    );
                    continue;
                }
                let viewer_has_subject = self
                    .sessions
                    .get(&session_id)
                    .and_then(|session| session.role.as_ref())
                    .is_some_and(|viewer| {
                        let Some(subject_session) = self.role_owner.get(role_id) else {
                            return false;
                        };
                        let Some(subject) = self
                            .sessions
                            .get(subject_session)
                            .and_then(|session| session.role.as_ref())
                        else {
                            return false;
                        };
                        subject.instance_id == viewer.instance_id
                            && subject.scene == viewer.scene
                            && !subject.scene_loading
                            && self.aoi.get(&session_id).is_some_and(|visible| {
                                visible.contains(&crate::aoi::Entity::Role(*role_id))
                            })
                    });
                if !viewer_has_subject {
                    continue;
                }
                let seat = unit
                    .seats
                    .iter()
                    .position(|seat| *seat == Some(*role_id))
                    .unwrap_or(0);
                let notify = InteractChangeNtf {
                    uid: *role_id,
                    data_info: Some(InteractInfo {
                        e_type: ro3_proto::romsg::interact_info::EState::Vehicle as i32,
                        state_id: 3,
                        interact_config_id: MADOGEAR_INTERACT as i32,
                        active_obj_id: unit.uid,
                        ..Default::default()
                    }),
                    ..Default::default()
                };
                self.send_game(
                    session_id,
                    crate::war_projectiles::MSG_INTERACT_CHANGE_NTF,
                    &notify,
                );
                let total = AoIInfoTotal {
                    aoi_data: vec![AoIInfoSingle {
                        entity_uuid: *role_id as u64,
                        carry_info: Some(AoICarryInfo {
                            be_carried: Some(AoICarry {
                                id: unit.uid as u64,
                                carry_slot: seat as i32,
                                carry_offset: Some(ro3_proto::romsg::Vec3::default()),
                                carry_type: unit.seat_types[seat] as i32,
                            }),
                            ..Default::default()
                        }),
                        ..Default::default()
                    }],
                    ao_i_tick_ms: 50,
                    tick_now_ms: crate::now_ms(),
                    ..Default::default()
                };
                self.send_game(session_id, 31036, &total);
            }
        }
    }

    pub(crate) fn casual_leave(&mut self, session_id: u64, instance_id: i64) {
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return;
        };
        self.casual_spend_hold(session_id);
        let Some(match_state) = self.casual_battle.matches.get_mut(&instance_id) else {
            return;
        };
        let ending = match_state.ending;
        let stage = match_state.stage;
        let camps = match_state
            .players
            .values()
            .filter(|player| !player.left && player.role_id != role_id)
            .map(|player| player.camp)
            .collect::<HashSet<_>>()
            .len();
        let Some(player) = match_state.player_mut(role_id) else {
            return;
        };
        player.left = true;
        player.battlefield = 0;
        let camp = player.camp;
        if !ending && stage > 0 && camps < 2 {
            self.request_casual_end(instance_id);
        } else {
            self.broadcast_casual_roster(instance_id, camp);
        }
    }

    pub(crate) async fn casual_clear_madogears(&mut self, instance_id: i64) {
        let units = self
            .casual_battle
            .matches
            .get(&instance_id)
            .map(|match_state| {
                match_state
                    .arena
                    .madogears
                    .values()
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for unit in units {
            self.casual_madogear_remove(&unit).await;
        }
    }

    pub(crate) fn casual_hit_by(&mut self, session_id: u64, role_id: i64, amount: i64) {
        if amount <= 0 {
            return;
        }
        let Some((instance_id, _)) = self.casual_match(session_id) else {
            return;
        };
        let Some(match_state) = self.casual_battle.matches.get_mut(&instance_id) else {
            return;
        };
        let now = crate::now_secs() as i64;
        let Some(attacker) = match_state
            .players
            .values()
            .find(|player| player.session_id == session_id)
        else {
            return;
        };
        let attacker_role = attacker.role_id;
        if let Some(victim) = match_state.player_mut(role_id) {
            victim.damage_taken = victim.damage_taken.saturating_add(amount);
            victim.hit_by.insert(attacker_role, now);
        }
    }

    pub(crate) fn casual_healing(&mut self, session_id: u64, role_id: i64, amount: i64) {
        if amount <= 0 {
            return;
        }
        let Some((instance_id, _)) = self.casual_match(session_id) else {
            return;
        };
        if let Some(player) = self
            .casual_battle
            .matches
            .get_mut(&instance_id)
            .and_then(|match_state| match_state.player_mut(role_id))
        {
            player.healing = player.healing.saturating_add(amount);
        }
    }

    pub(crate) fn casual_damage(&mut self, session_id: u64, amount: i64) {
        if amount <= 0 {
            return;
        }
        let Some((instance_id, _)) = self.casual_match(session_id) else {
            return;
        };
        let Some(role_id) = self
            .casual_battle
            .matches
            .get(&instance_id)
            .and_then(|match_state| {
                match_state
                    .players
                    .values()
                    .find(|player| player.session_id == session_id)
                    .map(|player| player.role_id)
            })
        else {
            return;
        };
        if let Some(player) = self
            .casual_battle
            .matches
            .get_mut(&instance_id)
            .and_then(|match_state| match_state.player_mut(role_id))
        {
            player.damage = player.damage.saturating_add(amount);
        }
    }

    pub(crate) fn casual_role_camp(&self, role_id: i64) -> Option<i32> {
        self.casual_battle
            .matches
            .values()
            .find_map(|match_state| match_state.player(role_id).map(|player| player.camp))
    }

    pub(crate) fn casual_prepare_wall_crossed(&self, session_id: u64, target: [f32; 3]) -> bool {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return false;
        };
        let Some((instance_id, camp)) = self.casual_match(session_id) else {
            return false;
        };
        let Some(match_state) = self.casual_battle.matches.get(&instance_id) else {
            return false;
        };
        if match_state.stage != 0 || match_state.ending {
            return false;
        }
        let wall_id = if camp == 1 { 35 } else { 36 };
        let map = self.world_data.map(SCENE);
        let Some(wall) = map.air_walls.get(&wall_id) else {
            return false;
        };
        let from = role.pos;
        if wall.contains(&(from[0].floor() as i32, from[2].floor() as i32)) {
            return false;
        }
        let steps = ((target[0] - from[0]).powi(2) + (target[2] - from[2]).powi(2))
            .sqrt()
            .div_euclid(0.25)
            .ceil()
            .max(1.0) as i32;
        (1..=steps).any(|step| {
            let ratio = step as f32 / steps as f32;
            let x = from[0] + (target[0] - from[0]) * ratio;
            let z = from[2] + (target[2] - from[2]) * ratio;
            wall.contains(&(x.floor() as i32, z.floor() as i32))
        })
    }

    fn casual_keep_in_camp(&mut self, now: i64) -> Vec<u64> {
        let mut returned = Vec::new();
        let instances = self
            .casual_battle
            .matches
            .iter()
            .filter_map(|(instance, match_state)| {
                (match_state.stage == 0 && !match_state.ending).then_some(*instance)
            })
            .collect::<Vec<_>>();
        for instance in instances {
            let Some(players) = self
                .casual_battle
                .matches
                .get(&instance)
                .map(|match_state| {
                    match_state
                        .players
                        .values()
                        .filter(|player| !player.left)
                        .map(|player| (player.role_id, player.camp, player.session_id))
                        .collect::<Vec<_>>()
                })
            else {
                continue;
            };
            for (role_id, camp, session) in players {
                let (Some(live), Some(point)) = (
                    self.sessions
                        .get(&session)
                        .and_then(|session| session.role.as_ref()),
                    self.world_data
                        .map(SCENE)
                        .points
                        .get(&if camp == 1 { 23 } else { 34 })
                        .copied(),
                ) else {
                    continue;
                };
                let map = self.world_data.map(SCENE);
                let Some(wall) = map.air_walls.get(&if camp == 1 { 35 } else { 36 }) else {
                    continue;
                };
                let outside = if camp == 1 {
                    wall.iter()
                        .map(|(x, _)| *x)
                        .max()
                        .is_some_and(|max| live.pos[0] > max as f32 + 1.0)
                } else {
                    wall.iter()
                        .map(|(x, _)| *x)
                        .min()
                        .is_some_and(|min| live.pos[0] < min as f32 - 1.0)
                };
                if !outside {
                    continue;
                }
                if let Some(role) = self
                    .sessions
                    .get_mut(&session)
                    .and_then(|session| session.role.as_mut())
                {
                    role.pos = [point.x, point.y, point.z];
                    role.face = point.face;
                    crate::mark_checkpoint_dirty(role);
                }
                let movement = crate::movement_at(
                    role_id,
                    [point.x, point.y, point.z],
                    point.face,
                    MovementTransitionType::MoveTransForceTeleport,
                );
                self.send_game(session, crate::msg_id::MOVEMENT_CHANGE, &movement);
                self.broadcast_scene_at_instance(
                    SCENE,
                    instance,
                    [point.x, point.y, point.z],
                    session,
                    crate::msg_id::MOVEMENT_CHANGE,
                    &movement,
                );
                returned.push(session);
            }
        }
        let _ = now;
        returned
    }

    pub(crate) fn casual_supply_candidates(&self, instance_id: i64) -> Vec<crate::aoi::Candidate> {
        let Some(match_state) = self.casual_battle.matches.get(&instance_id) else {
            return Vec::new();
        };
        match_state
            .arena
            .supplies
            .keys()
            .filter_map(|uid| {
                let placement = self.casual_supply_placement(instance_id, *uid)?;
                Some(crate::aoi::Candidate {
                    entity: crate::aoi::Entity::Npc(*uid),
                    pos: placement.pos,
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .chain(
                match_state
                    .arena
                    .madogears
                    .values()
                    .filter(|unit| !unit.removed)
                    .map(|unit| crate::aoi::Candidate {
                        entity: crate::aoi::Entity::Npc(unit.uid),
                        pos: unit.pos,
                    }),
            )
            .collect()
    }

    fn casual_supply_placement(
        &self,
        instance_id: i64,
        uid: i64,
    ) -> Option<crate::scripted::ActorPlacement> {
        let actor = self
            .casual_battle
            .matches
            .get(&instance_id)?
            .arena
            .supplies
            .get(&uid)?;
        let mut point = *self.world_data.map(SCENE).points.get(&actor.point())?;
        point = self.world_data.map(SCENE).standable(point);
        Some(crate::scripted::ActorPlacement {
            pos: [point.x, point.y, point.z],
            face: point.face,
        })
    }

    pub(crate) fn casual_supply_entity(
        &self,
        instance_id: i64,
        entity: crate::aoi::Entity,
        now: u64,
    ) -> Option<ro3_proto::romsg::EntityBase> {
        let crate::aoi::Entity::Npc(uid) = entity else {
            return None;
        };
        if let Some(unit) = self
            .casual_battle
            .matches
            .get(&instance_id)
            .and_then(|match_state| match_state.arena.madogears.get(&uid))
        {
            return (!unit.removed).then(|| self.casual_madogear_entity(unit, now));
        }
        let actor = self
            .casual_battle
            .matches
            .get(&instance_id)?
            .arena
            .supplies
            .get(&uid)?;
        let placement = self.casual_supply_placement(instance_id, uid)?;
        let template = ro3_data::MonsterTemplate::resolve(self.world_data.data(), actor.npc())?;
        Some(ro3_proto::romsg::EntityBase {
            uuid: uid as u64,
            entity_template_id: actor.npc() as u64,
            entity_type: 1,
            entity_camp: i64::from(template.camp),
            state: ro3_proto::romsg::EntityState::Alive as i32,
            born_time_ms: now as i64,
            face: placement.face,
            property: vec![
                crate::AoIProperty {
                    idx: 101,
                    data: template.max_hp,
                    base_data: template.max_hp,
                },
                crate::AoIProperty {
                    idx: 2000,
                    data: template.max_hp,
                    base_data: template.max_hp,
                },
                crate::AoIProperty {
                    idx: 2002,
                    data: i64::from(template.level),
                    base_data: i64::from(template.level),
                },
            ],
            notify_type: ro3_proto::romsg::entity_base::NotifyType::All as i32,
            movement_info: Some(ro3_proto::romsg::MovementInfo {
                pos: Some(ro3_proto::romsg::Vec3 {
                    x: placement.pos[0],
                    y: placement.pos[1],
                    z: placement.pos[2],
                }),
                face: placement.face,
                server_time: now as i64,
                ..Default::default()
            }),
            ..Default::default()
        })
    }

    fn sync_aoi_for_casual_supply(&mut self, instance_id: i64, pos: [f32; 3], uid: u64) {
        let Some(base) = self.casual_supply_entity(
            instance_id,
            crate::aoi::Entity::Npc(uid as i64),
            crate::now_ms(),
        ) else {
            return;
        };
        self.send_actor_aoi_enter(
            SCENE,
            instance_id,
            pos,
            base,
            Some(crate::aoi::Entity::Npc(uid as i64)),
        );
    }

    fn casual_remove_supply(&mut self, instance_id: i64, uid: i64) {
        let placement = self.casual_supply_placement(instance_id, uid);
        let actor = self
            .casual_battle
            .matches
            .get_mut(&instance_id)
            .and_then(|match_state| {
                let actor = match_state.arena.supplies.remove(&uid);
                match_state.arena.supply_groups.remove(&uid);
                actor
            });
        let tracked = self
            .aoi
            .iter()
            .filter(|(_, visible)| visible.contains(&crate::aoi::Entity::Npc(uid)))
            .map(|(session, _)| *session)
            .collect::<Vec<_>>();
        for visible in self.aoi.values_mut() {
            visible.remove(&crate::aoi::Entity::Npc(uid));
        }
        for session in tracked {
            self.send_game(
                session,
                crate::msg_id::SYNC_AOI_VIEW,
                &crate::scripted::actor_aoi_leave_data(vec![uid as u64]),
            );
        }
        let _ = (actor, placement);
    }

    pub(crate) fn casual_supply_interact(&mut self, session_id: u64, body: &[u8]) -> bool {
        let Ok(req) = ro3_proto::romsg::NpcInteractionReq::decode(body) else {
            return false;
        };
        if !(SUPPLY_UID_BASE..SUPPLY_UID_END).contains(&req.npc_uid) {
            return false;
        }
        let Some((instance_id, _)) = self.casual_match(session_id) else {
            self.send_game(
                session_id,
                crate::msg_id::NPC_INTERACTION,
                &ro3_proto::romsg::NpcInteractionRsp {
                    result: crate::npc::ERROR_NPC_MISSING,
                    req: Some(req),
                },
            );
            return true;
        };
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return true;
        };
        let Some(actor) = self
            .casual_battle
            .matches
            .get(&instance_id)
            .and_then(|match_state| match_state.arena.supplies.get(&req.npc_uid))
            .cloned()
        else {
            self.send_game(
                session_id,
                crate::msg_id::NPC_INTERACTION,
                &ro3_proto::romsg::NpcInteractionRsp {
                    result: crate::npc::ERROR_NPC_MISSING,
                    req: Some(req),
                },
            );
            return true;
        };
        let Some(placement) = self.casual_supply_placement(instance_id, req.npc_uid) else {
            return true;
        };
        let data = self.world_data.data().clone();
        let valid_interaction = data
            .row("NPCConfig", i64::from(actor.npc()))
            .and_then(|row| row.get("_iInteractID"))
            .and_then(serde_json::Value::as_array)
            .is_some_and(|ids| {
                ids.iter()
                    .any(|id| int_value(id) == Some(i64::from(req.interaction_id)))
            });
        let Some(match_state) = self.casual_battle.matches.get(&instance_id) else {
            return true;
        };
        let held = match_state
            .player(role.row.id)
            .is_some_and(|player| player.battlefield != 0)
            || role
                .buffs
                .iter()
                .any(|buff| buff.config_id == HOLD_BUFF && buff.expire_ms > crate::now_ms());
        let code = if match_state.stage == 0
            || role.dead
            || role.scene_loading
            || actor.npc() == LARGE_SUPPLIES && !self.casual_supply_available(actor.npc())
        {
            crate::npc::ERROR_NPC_MISSING
        } else if !valid_interaction {
            crate::npc::ERROR_NPC_PARAMETER
        } else if crate::distance_xz(role.pos, placement.pos) > SUPPLY_REACH {
            crate::npc::ERROR_NPC_TOO_FAR
        } else if held {
            crate::npc::ERROR_NPC_PARAMETER
        } else {
            0
        };
        self.send_game(
            session_id,
            crate::msg_id::NPC_INTERACTION,
            &ro3_proto::romsg::NpcInteractionRsp {
                result: code,
                req: Some(req),
            },
        );
        if code == 0 {
            self.casual_pickup_supply(session_id, instance_id, req.npc_uid, actor);
        }
        true
    }

    fn casual_pickup_supply(
        &mut self,
        session_id: u64,
        instance_id: i64,
        uid: i64,
        actor: crate::scripted::SceneActorInstance,
    ) {
        let group = self
            .casual_battle
            .matches
            .get(&instance_id)
            .and_then(|match_state| match_state.arena.supply_groups.get(&uid))
            .copied()
            .unwrap_or(0);
        let Some(placement) = self.casual_supply_placement(instance_id, uid) else {
            return;
        };
        let Some(pool) = self.casual_supply_pool(actor.npc()) else {
            return;
        };
        use rand::seq::SliceRandom;
        let Some(skill) = pool.choose(&mut rand::thread_rng()).copied() else {
            return;
        };
        let Some(elapsed) = self
            .casual_battle
            .matches
            .get(&instance_id)
            .map(|match_state| match_state.elapsed(crate::now_secs() as i64))
        else {
            return;
        };
        self.casual_remove_supply(instance_id, uid);
        if let Some(match_state) = self.casual_battle.matches.get_mut(&instance_id) {
            match_state.arena.refills.push((
                elapsed.saturating_add(SUPPLY_RESPAWN),
                group,
                crate::SpawnPoint {
                    id: actor.id.point as i32,
                    x: placement.pos[0],
                    y: placement.pos[1],
                    z: placement.pos[2],
                    face: placement.face,
                    config_id: actor.npc(),
                },
            ));
            if let Some(player) = match_state
                .players
                .values_mut()
                .find(|player| player.session_id == session_id)
            {
                player.battlefield = skill;
            }
        }
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return;
        };
        let until = self
            .casual_battle
            .matches
            .get(&instance_id)
            .map(|match_state| match_state.deadline().max(0) as u64 * 1000)
            .unwrap_or(0);
        let data = self.world_data.data().clone();
        let now = crate::now_ms();
        let added = if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            Some(crate::add_buff(
                &mut role.buffs,
                data.as_ref(),
                crate::BuffPlacement {
                    config_id: HOLD_BUFF,
                    duration_ms: until.saturating_sub(now).max(1000) as i64,
                    source_id: uid,
                    ..Default::default()
                },
                &mut self.buff_serial,
                now,
            ))
        } else {
            None
        };
        if let Some(change) = added {
            if !change.removed.is_empty() {
                self.publish_buff_removed(session_id, &change.removed);
            }
            if let Some(buff) = change.added {
                self.publish_buff_added(session_id, &buff);
            }
        }
        self.rebuild_player_properties(session_id);
        self.publish_player_stats(session_id, false);
        self.send_game(
            session_id,
            SKILL_SLOT_MODIFY,
            &SkillSlotModifyNotify {
                r#type: 2,
                skill_id: skill,
                slot: BATTLEFIELD_SLOT,
                interaction: true,
                enable: true,
                ..Default::default()
            },
        );
        self.casual_sync_wheel(session_id, role_id);
    }

    fn casual_madogear_spec(&self) -> Option<(ro3_data::MonsterTemplate, Vec<i64>, Vec<i64>)> {
        let data = self.world_data.data();
        let template = ro3_data::MonsterTemplate::resolve_vehicle(data, MADOGEAR)?;
        let seat_rows = crate::scripted_rides::vehicle_seat_rows(data, MADOGEAR)?;
        let seat_types = seat_rows
            .iter()
            .map(|seat| {
                data.row("VehicleSeatConfig", *seat)
                    .map(|row| ro3_data::int(row, "_iType"))
            })
            .collect::<Option<Vec<_>>>()?;
        (!seat_rows.is_empty()).then_some((template, seat_rows, seat_types))
    }

    fn casual_madogear_entity(&self, unit: &Madogear, now: u64) -> ro3_proto::romsg::EntityBase {
        let mut properties = vec![
            AoIProperty {
                idx: 101,
                data: unit.template.max_hp,
                base_data: unit.template.max_hp,
            },
            AoIProperty {
                idx: 2000,
                data: unit.hp,
                base_data: unit.hp,
            },
            AoIProperty {
                idx: 2002,
                data: i64::from(unit.template.level),
                base_data: i64::from(unit.template.level),
            },
            AoIProperty {
                idx: 113,
                data: i64::from(unit.template.speed_cm),
                base_data: i64::from(unit.template.speed_cm),
            },
        ];
        let carries = unit
            .seats
            .iter()
            .enumerate()
            .filter_map(|(seat, role)| {
                role.map(|role| AoICarry {
                    id: role as u64,
                    carry_slot: seat as i32,
                    carry_offset: Some(ro3_proto::romsg::Vec3::default()),
                    carry_type: unit.seat_types[seat] as i32,
                })
            })
            .collect::<Vec<_>>();
        let buffs = unit
            .buffs
            .iter()
            .filter(|buff| buff.expire_ms > now)
            .map(|buff| ro3_proto::romsg::BuffInfo {
                buff_guid: buff.config_id as i64,
                config_id: buff.config_id,
                expire_time: buff.expire_ms as i64,
                duration: buff.expire_ms.saturating_sub(now).min(i64::MAX as u64) as i32,
                pile_count: 1,
                is_total_time: true,
                source_id: unit.uid,
                ..Default::default()
            })
            .collect::<Vec<_>>();
        let _ = &mut properties;
        ro3_proto::romsg::EntityBase {
            uuid: unit.uid as u64,
            entity_template_id: MADOGEAR as u64,
            entity_type: 2,
            name: self
                .world_data
                .data()
                .row("NPCConfig", i64::from(MADOGEAR))
                .map(|row| self.world_data.data().display_text_of(row, "_kName"))
                .unwrap_or_default(),
            entity_camp: i64::from(unit.camp),
            owner: unit.owner,
            face: unit.face,
            state: ro3_proto::romsg::EntityState::Alive as i32,
            born_time_ms: unit.born_ms as i64,
            property: properties,
            notify_type: ro3_proto::romsg::entity_base::NotifyType::All as i32,
            movement_info: Some(MovementInfo {
                pos: Some(ro3_proto::romsg::Vec3 {
                    x: unit.pos[0],
                    y: unit.pos[1],
                    z: unit.pos[2],
                }),
                face: unit.face,
                server_time: now as i64,
                ..Default::default()
            }),
            buff_data: (!buffs.is_empty()).then_some(AoIBuffInfo {
                add_buffs: buffs,
                remove_buffs: Vec::new(),
            }),
            carry_info: (!carries.is_empty()).then_some(AoICarryInfo {
                all_carries: carries,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn casual_madogear_place(
        &self,
        session_id: u64,
        unit: &Madogear,
        seat: usize,
    ) -> Option<crate::scripted::ActorPlacement> {
        let data = self.world_data.data();
        let radius = data
            .row("NPCConfig", i64::from(MADOGEAR))
            .map(|row| ro3_data::int(row, "_iPrefabRadius") as f32 / 100.0)
            .unwrap_or(3.0)
            + 1.0;
        let mut angles = if seat == 0 {
            vec![unit.face + 90.0, unit.face - 90.0, unit.face]
        } else {
            vec![unit.face, unit.face + 90.0, unit.face - 90.0]
        };
        for angle in angles.drain(..) {
            let radians = angle.to_radians();
            let candidate = crate::scripted::ActorPlacement {
                pos: [
                    unit.pos[0] + radius * radians.sin(),
                    unit.pos[1],
                    unit.pos[2] + radius * radians.cos(),
                ],
                face: unit.face,
            };
            if self.casual_prepare_wall_crossed(session_id, candidate.pos) {
                continue;
            }
            return Some(candidate);
        }
        None
    }

    fn casual_madogear_sync(
        &self,
        instance_id: i64,
        unit: &Madogear,
        message: u32,
        body: impl prost::Message,
    ) {
        let Some(members) = self.scenes.get(&SCENE) else {
            return;
        };
        let mut parameters = Vec::new();
        parameters.extend_from_slice(&message.to_le_bytes());
        parameters.extend_from_slice(body.encode_to_vec().as_slice());
        let envelope = ro3_proto::phonest::EntityMessage {
            parameters,
            ..Default::default()
        }
        .encode_to_vec();
        for member in members {
            if member == &0 {
                continue;
            }
            let visible = self.sessions.get(member).is_some_and(|session| {
                session.role.as_ref().is_some_and(|role| {
                    role.instance_id == instance_id
                        && !role.scene_loading
                        && self.aoi.get(member).is_some_and(|visible| {
                            visible.contains(&crate::aoi::Entity::Npc(unit.uid))
                        })
                })
            });
            if visible {
                self.sessions[member].channel.send(2, envelope.clone());
            }
        }
    }

    fn casual_madogear_added(&mut self, unit: &Madogear) {
        let entity = self.casual_madogear_entity(unit, crate::now_ms());
        self.send_actor_aoi_enter(
            SCENE,
            unit.instance_id,
            unit.pos,
            entity,
            Some(crate::aoi::Entity::Npc(unit.uid)),
        );
        for buff in &unit.buffs {
            self.casual_madogear_buff_added(unit, buff);
        }
    }

    fn casual_summon_madogear(&mut self, session_id: u64, instance_id: i64, role_id: i64) -> bool {
        let Some((template, seat_rows, seat_types)) = self.casual_madogear_spec() else {
            return false;
        };
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return false;
        };
        let camp = self.casual_role_camp(role_id).unwrap_or(1);
        let radians = role.face.to_radians();
        let mut spot = ro3_data::MapPoint {
            x: role.pos[0] + 2.0 * radians.sin(),
            y: role.pos[1],
            z: role.pos[2] + 2.0 * radians.cos(),
            face: role.face,
        };
        spot = self.world_data.map(SCENE).standable(spot);
        if self.casual_prepare_wall_crossed(session_id, [spot.x, spot.y, spot.z]) {
            spot.x = role.pos[0];
            spot.z = role.pos[2];
        }
        let serial = self.casual_battle.madogear_serial.saturating_add(1);
        let uid = MADOGEAR_UID_BASE.saturating_add(serial as i64);
        if uid >= MADOGEAR_UID_END {
            return false;
        }
        self.casual_battle.madogear_serial = serial;
        let data = self.world_data.data().clone();
        let buffs = data
            .row("NPCConfig", i64::from(MADOGEAR))
            .and_then(|row| row.get("_kBornEventBuff"))
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.as_array())
            .filter_map(|entry| entry.first())
            .filter_map(ro3_data::int_value)
            .filter(|buff| *buff > 0 && data.row("BuffConfig", *buff).is_some())
            .map(|buff| MadogearBuff {
                config_id: buff.clamp(0, i64::from(i32::MAX)) as i32,
                expire_ms: u64::MAX,
            })
            .collect();
        let unit = Madogear {
            uid,
            instance_id,
            owner: role_id,
            camp,
            hp: template.max_hp,
            template,
            pos: [spot.x, spot.y, spot.z],
            face: spot.face,
            born_ms: crate::now_ms(),
            seat_rows: seat_rows.clone(),
            seat_types,
            seats: vec![None; seat_rows.len()],
            buffs,
            removed: false,
        };
        let Some(match_state) = self.casual_battle.matches.get_mut(&instance_id) else {
            return false;
        };
        match_state.arena.madogears.insert(uid, unit.clone());
        self.casual_madogear_added(&unit);
        for row in data.table("BattleEventPointConfig").values() {
            if ro3_data::int(row, "_iType") == 3001
                && row
                    .get("_kData")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|values| {
                        values
                            .iter()
                            .any(|value| ro3_data::int_value(value) == Some(MADOGEAR.into()))
                    })
            {
                if let Some(chat) = row.get("_iChatId").and_then(ro3_data::int_value) {
                    self.casual_broadcast_chat(instance_id, chat as i32, &[&role.row.name]);
                }
            }
        }
        true
    }

    pub(crate) fn casual_madogear_rider(&self, session_id: u64) -> Option<MadogearRider> {
        let role = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())?;
        let (instance_id, _) = self.casual_match(session_id)?;
        let unit = self
            .casual_battle
            .matches
            .get(&instance_id)?
            .arena
            .madogears
            .values()
            .find(|unit| !unit.removed && unit.seats.contains(&Some(role.row.id)))?;
        Some(MadogearRider {
            uid: unit.uid,
            seat: unit
                .seats
                .iter()
                .position(|seat| *seat == Some(role.row.id))?,
            interaction: MADOGEAR_INTERACT,
        })
    }

    fn casual_madogear_board(&mut self, session_id: u64, unit: &Madogear, seat: usize) -> bool {
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return false;
        };
        let previous = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.pos);
        let Some(match_state) = self.casual_battle.matches.get_mut(&unit.instance_id) else {
            return false;
        };
        let Some(live) = match_state.arena.madogears.get_mut(&unit.uid) else {
            return false;
        };
        if live.removed || live.seats[seat].is_some() {
            return false;
        }
        live.seats[seat] = Some(role_id);
        let live = live.clone();
        if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            if let Some(previous) = previous {
                role.pos = previous;
            }
            role.dead = false;
            crate::mark_checkpoint_dirty(role);
        }
        let interact = InteractChangeNtf {
            uid: role_id,
            data_info: Some(InteractInfo {
                e_type: ro3_proto::romsg::interact_info::EState::Vehicle as i32,
                state_id: 3,
                interact_config_id: MADOGEAR_INTERACT as i32,
                active_obj_id: unit.uid,
                ..Default::default()
            }),
            ..Default::default()
        };
        self.send_game(
            session_id,
            crate::war_projectiles::MSG_INTERACT_CHANGE_NTF,
            &interact,
        );
        self.broadcast_role(
            SCENE,
            role_id,
            session_id,
            crate::war_projectiles::MSG_INTERACT_CHANGE_NTF,
            &interact,
        );
        self.casual_madogear_carry(session_id, &live, seat, true);
        let change_3c = self
            .world_data
            .data()
            .row("VehicleSeatConfig", live.seat_rows[seat])
            .map(|row| ro3_data::int(row, "_iChange3C") as i32)
            .unwrap_or(0);
        self.send_game(
            session_id,
            crate::war_vehicles::MSG_CHANGE_3C_NTF,
            &Change3CNtf { cfg_id: change_3c },
        );
        true
    }

    fn casual_madogear_carry(&self, session_id: u64, unit: &Madogear, seat: usize, seated: bool) {
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return;
        };
        let carry_type = unit.seat_types[seat] as i32;
        let carry = AoICarry {
            id: if seated { role_id as u64 } else { 0 },
            carry_slot: seat as i32,
            carry_offset: Some(ro3_proto::romsg::Vec3::default()),
            carry_type,
        };
        let total = AoIInfoTotal {
            aoi_data: vec![
                AoIInfoSingle {
                    entity_uuid: role_id as u64,
                    carry_info: Some(AoICarryInfo {
                        be_carried: seated.then(|| AoICarry {
                            id: if seated { unit.uid as u64 } else { 0 },
                            carry_slot: seat as i32,
                            carry_offset: Some(ro3_proto::romsg::Vec3::default()),
                            carry_type,
                        }),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                AoIInfoSingle {
                    entity_uuid: unit.uid as u64,
                    carry_info: Some(if seated {
                        AoICarryInfo {
                            add_carries: vec![carry],
                            ..Default::default()
                        }
                    } else {
                        AoICarryInfo {
                            remove_carries: vec![AoICarry {
                                id: role_id as u64,
                                ..carry
                            }],
                            ..Default::default()
                        }
                    }),
                    ..Default::default()
                },
            ],
            ao_i_tick_ms: 50,
            tick_now_ms: crate::now_ms(),
            ..Default::default()
        };
        let members = self
            .sessions
            .iter()
            .filter_map(|(session, live)| {
                let role = live.role.as_ref()?;
                let visible = role.instance_id == unit.instance_id
                    && !role.scene_loading
                    && (session == &session_id
                        || self.aoi.get(session).is_some_and(|visible| {
                            visible.contains(&crate::aoi::Entity::Role(role_id))
                                || visible.contains(&crate::aoi::Entity::Npc(unit.uid))
                        }));
                visible.then_some(*session)
            })
            .collect::<Vec<_>>();
        for member in members {
            self.send_game(member, 31036, &total);
        }
    }

    pub(crate) fn casual_madogear_leave(
        &mut self,
        session_id: u64,
        rider: MadogearRider,
        interrupt: bool,
        beside: bool,
    ) {
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return;
        };
        let Some(match_state) = self
            .casual_battle
            .matches
            .values_mut()
            .find(|match_state| match_state.arena.madogears.contains_key(&rider.uid))
        else {
            return;
        };
        let Some(unit) = match_state.arena.madogears.get_mut(&rider.uid) else {
            return;
        };
        if unit.seats.get(rider.seat).copied().flatten() != Some(role_id) {
            return;
        }
        unit.seats[rider.seat] = None;
        let unit = unit.clone();
        let notify = InteractChangeNtf {
            uid: role_id,
            data_info: Some(InteractInfo {
                e_type: ro3_proto::romsg::interact_info::EState::Idle as i32,
                active_obj_id: unit.uid,
                ..Default::default()
            }),
            interrupt,
            ..Default::default()
        };
        self.send_game(
            session_id,
            crate::war_projectiles::MSG_INTERACT_CHANGE_NTF,
            &notify,
        );
        self.broadcast_role(
            SCENE,
            role_id,
            session_id,
            crate::war_projectiles::MSG_INTERACT_CHANGE_NTF,
            &notify,
        );
        self.casual_madogear_carry(session_id, &unit, rider.seat, false);
        let place = beside
            .then(|| self.casual_madogear_place(session_id, &unit, rider.seat))
            .flatten();
        if let Some(place) = place {
            if let Some(role) = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())
            {
                role.pos = place.pos;
                role.face = place.face;
                crate::mark_checkpoint_dirty(role);
            }
            let scene = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .map(|role| role.scene)
                .unwrap_or(SCENE);
            self.broadcast_role(
                scene,
                role_id,
                session_id,
                crate::msg_id::MOVEMENT_CHANGE,
                &crate::movement_at(
                    role_id,
                    place.pos,
                    place.face,
                    MovementTransitionType::MoveTransForceTeleport,
                ),
            );
            self.broadcast_role(
                scene,
                role_id,
                0,
                crate::msg_id::ENTITY_BASE_CHANGE,
                &ro3_proto::romsg::EntityBase {
                    uuid: role_id as u64,
                    cur_rider: 0,
                    notify_type: ro3_proto::romsg::entity_base::NotifyType::Rider as i32,
                    ..Default::default()
                },
            );
        }
    }

    async fn casual_madogear_remove(&mut self, unit: &Madogear) {
        let riders = unit
            .seats
            .iter()
            .flatten()
            .filter_map(|role| self.role_owner.get(role).map(|session| (*session, *role)))
            .collect::<Vec<_>>();
        for (session, role) in riders {
            if let Some(seat) = unit.seats.iter().position(|seat| *seat == Some(role)) {
                self.casual_madogear_leave(
                    session,
                    MadogearRider {
                        uid: unit.uid,
                        seat,
                        interaction: MADOGEAR_INTERACT,
                    },
                    true,
                    false,
                );
            }
        }
        self.casual_madogear_buff_removed(
            unit,
            &unit
                .buffs
                .iter()
                .map(|buff| i64::from(buff.config_id))
                .collect::<Vec<_>>(),
        );
        if let Some(match_state) = self.casual_battle.matches.get_mut(&unit.instance_id) {
            if let Some(live) = match_state.arena.madogears.get_mut(&unit.uid) {
                live.removed = true;
            }
            match_state.arena.madogears.remove(&unit.uid);
        }
        let tracked = self
            .aoi
            .iter()
            .filter(|(_, visible)| visible.contains(&crate::aoi::Entity::Npc(unit.uid)))
            .map(|(session, _)| *session)
            .collect::<Vec<_>>();
        for visible in self.aoi.values_mut() {
            visible.remove(&crate::aoi::Entity::Npc(unit.uid));
        }
        for session in tracked {
            self.send_game(
                session,
                crate::msg_id::SYNC_AOI_VIEW,
                &crate::scripted::actor_aoi_leave_data(vec![unit.uid as u64]),
            );
        }
    }

    pub(crate) async fn casual_madogear_interact_req_ready(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Option<bool> {
        let req = NpcInteractionReq::decode(body).ok()?;
        if !(MADOGEAR_UID_BASE..MADOGEAR_UID_END).contains(&req.npc_uid) {
            return Some(false);
        }
        self.casual_madogear_interact_req(session_id, req).await;
        Some(true)
    }

    async fn casual_madogear_interact_req(&mut self, session_id: u64, req: NpcInteractionReq) {
        let echo = |result: i32| NpcInteractionRsp {
            result,
            req: Some(req),
        };
        let Some(rider) = self.casual_madogear_rider(session_id) else {
            let Some(role) = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .cloned()
            else {
                return;
            };
            let Some((instance_id, camp)) = self.casual_match(session_id) else {
                self.send_game(
                    session_id,
                    crate::npc::INTERACTION,
                    &echo(crate::npc::ERROR_NPC_MISSING),
                );
                return;
            };
            let Some((stage, ending, unit)) = self
                .casual_battle
                .matches
                .get(&instance_id)
                .and_then(|match_state| {
                    match_state
                        .arena
                        .madogears
                        .get(&req.npc_uid)
                        .cloned()
                        .map(|unit| (match_state.stage, match_state.ending, unit))
                })
            else {
                self.send_game(
                    session_id,
                    crate::npc::INTERACTION,
                    &echo(crate::npc::ERROR_NPC_MISSING),
                );
                return;
            };
            let configured_seat = self
                .world_data
                .data()
                .row("NPCInteractConfig", MADOGEAR_INTERACT)
                .and_then(|row| {
                    let status_id = ro3_data::int(row, "_iStatusID");
                    let valid_status = self
                        .world_data
                        .data()
                        .row("GameplayStatusConfig", status_id)
                        .is_some_and(|status| ro3_data::int(status, "_iStatusType") == 3);
                    if !valid_status {
                        return None;
                    }
                    usize::try_from(ro3_data::int(row, "_iStatusLocation") - 1).ok()
                });
            let (code, seat) = if unit.removed
                || unit.camp != camp
                || role.dead
                || role.scene_loading
                || stage == 0
                || ending
            {
                (crate::npc::ERROR_NPC_MISSING, usize::MAX)
            } else if req.interaction_id != MADOGEAR_INTERACT as i32 {
                (crate::npc::ERROR_NPC_PARAMETER, usize::MAX)
            } else if let Some(seat) = configured_seat {
                if crate::distance_xz(role.pos, unit.pos) > 7.0 {
                    (crate::npc::ERROR_NPC_TOO_FAR, usize::MAX)
                } else if seat < unit.seats.len() && unit.seats[seat].is_none() {
                    (0, seat)
                } else {
                    (crate::npc::ERROR_NPC_PARAMETER, usize::MAX)
                }
            } else {
                (crate::npc::ERROR_NPC_PARAMETER, usize::MAX)
            };
            self.send_game(session_id, crate::npc::INTERACTION, &echo(code));
            if code == 0 {
                match crate::appearance::dismount_for_madogear(self, session_id).await {
                    Ok(_) => {
                        if !self.casual_madogear_board(session_id, &unit, seat) {
                            self.send_game(
                                session_id,
                                crate::npc::INTERACTION,
                                &echo(crate::ERROR_UNKNOWN),
                            );
                        }
                    }
                    Err(error) => {
                        warn!(session_id, %error, "Madogear pre-board dismount failed");
                        self.send_game(
                            session_id,
                            crate::npc::INTERACTION,
                            &echo(crate::ERROR_UNKNOWN),
                        );
                    }
                }
            }
            return;
        };
        let data = self.world_data.data().clone();
        let seat_row = self
            .casual_battle
            .matches
            .values()
            .find_map(|match_state| match_state.arena.madogears.get(&rider.uid))
            .and_then(|unit| unit.seat_rows.get(rider.seat).copied())
            .unwrap_or(0);
        let exit = data
            .row("VehicleSeatConfig", seat_row)
            .map(|row| ro3_data::int(row, "_iExitNpcAction"))
            .unwrap_or(0);
        let code = if i64::from(req.interaction_id) == exit {
            0
        } else {
            crate::npc::ERROR_NPC_PARAMETER
        };
        self.send_game(session_id, crate::npc::INTERACTION, &echo(code));
        if code == 0 {
            self.casual_madogear_leave(session_id, rider, false, true);
        }
    }

    pub(crate) fn casual_madogear_action(&mut self, session_id: u64, body: &[u8]) -> bool {
        let Some(rider) = self.casual_madogear_rider(session_id) else {
            return false;
        };
        let Ok(req) = UseInteractActionReq::decode(body) else {
            self.send_game(
                session_id,
                crate::war_vehicles::MSG_USE_INTERACT_ACTION,
                &UseInteractActionRes {
                    result: crate::ERROR_PARAMETER,
                },
            );
            return true;
        };
        let data = self.world_data.data().clone();
        let seat_row = self
            .casual_battle
            .matches
            .values()
            .find_map(|match_state| match_state.arena.madogears.get(&rider.uid))
            .and_then(|unit| unit.seat_rows.get(rider.seat).copied())
            .unwrap_or(0);
        let quit = data.row("VehicleSeatConfig", seat_row).is_some_and(|seat| {
            seat.get("_kGameplayBtnId")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|buttons| {
                    buttons
                        .iter()
                        .any(|button| ro3_data::int_value(button) == Some(req.button_id))
                })
                && data
                    .row("GameplayStatusButtonConfig", req.button_id)
                    .is_some_and(|button| {
                        button
                            .get("_kAction")
                            .and_then(serde_json::Value::as_array)
                            .into_iter()
                            .flatten()
                            .any(|action| {
                                action.as_array().is_some_and(|action| {
                                    action.first().and_then(ro3_data::int_value) == Some(5004)
                                })
                            })
                    })
        });
        if quit {
            self.casual_madogear_leave(session_id, rider, false, true);
        }
        self.send_game(
            session_id,
            crate::war_vehicles::MSG_USE_INTERACT_ACTION,
            &UseInteractActionRes {
                result: if quit {
                    0
                } else {
                    crate::war_machines::ERROR_NPC_PARAMETER
                },
            },
        );
        true
    }

    pub(crate) fn casual_madogear_change_seat(&mut self, session_id: u64, body: &[u8]) -> bool {
        let Some(rider) = self.casual_madogear_rider(session_id) else {
            return false;
        };
        let Ok(req) = ChangeVehicleSeatReq::decode(body) else {
            self.send_game(
                session_id,
                crate::war_vehicles::MSG_CHANGE_VEHICLE_SEAT,
                &ChangeVehicleSeatRes {
                    seat_idx: 0,
                    result: crate::ERROR_PARAMETER,
                },
            );
            return true;
        };
        let Some(unit) = self
            .casual_battle
            .matches
            .values()
            .find_map(|match_state| match_state.arena.madogears.get(&rider.uid))
            .cloned()
        else {
            return false;
        };
        let valid = usize::try_from(req.seat_idx).ok().is_some_and(|seat| {
            seat < unit.seats.len() && seat != rider.seat && unit.seats[seat].is_none()
        });
        if valid {
            let seat = req.seat_idx as usize;
            self.casual_madogear_leave(session_id, rider, false, false);
            self.casual_madogear_board(session_id, &unit, seat);
        }
        self.send_game(
            session_id,
            crate::war_vehicles::MSG_CHANGE_VEHICLE_SEAT,
            &ChangeVehicleSeatRes {
                seat_idx: req.seat_idx,
                result: if valid {
                    0
                } else {
                    crate::war_machines::ERROR_NPC_PARAMETER
                },
            },
        );
        true
    }

    pub(crate) fn casual_madogear_sync_face(&mut self, session_id: u64, body: &[u8]) -> bool {
        let Some(rider) = self.casual_madogear_rider(session_id) else {
            return false;
        };
        let Ok(req) = SyncVehicleReq::decode(body) else {
            return true;
        };
        if !req.face.is_finite() || !(-360.0..=720.0).contains(&req.face) || rider.seat != 0 {
            return true;
        }
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return true;
        };
        let Some(unit) = self
            .casual_battle
            .matches
            .values_mut()
            .find(|match_state| match_state.arena.madogears.contains_key(&rider.uid))
            .and_then(|match_state| match_state.arena.madogears.get_mut(&rider.uid))
        else {
            return true;
        };
        unit.face = req.face;
        if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            role.face = req.face;
            role.pos = unit.pos;
            crate::mark_checkpoint_dirty(role);
        }
        let unit = unit.clone();
        self.casual_madogear_sync(
            unit.instance_id,
            &unit,
            crate::msg_id::ENTITY_FACE_TO_ALL,
            ro3_proto::romsg::EntityFaceToAll {
                entity_id: unit.uid as u64,
                face: req.face,
                force: false,
            },
        );
        self.broadcast_role(
            SCENE,
            role_id,
            0,
            crate::msg_id::ENTITY_FACE_TO_ALL,
            &ro3_proto::romsg::EntityFaceToAll {
                entity_id: role_id as u64,
                face: req.face,
                force: false,
            },
        );
        true
    }

    pub(crate) fn casual_madogear_moved(&mut self, session_id: u64, req: &crate::WalkReq) -> bool {
        let Some(rider) = self.casual_madogear_rider(session_id) else {
            return false;
        };
        if rider.seat != 0 {
            return true;
        }
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return true;
        };
        let pos = req.pos.as_ref().map(|pos| [pos.x, pos.y, pos.z]);
        let Some(pos) = pos.filter(|pos| pos.iter().all(|value| value.is_finite())) else {
            return true;
        };
        if self.casual_prepare_wall_crossed(session_id, pos) {
            return true;
        }
        let Some(unit) = self
            .casual_battle
            .matches
            .values_mut()
            .find(|match_state| match_state.arena.madogears.contains_key(&rider.uid))
            .and_then(|match_state| match_state.arena.madogears.get_mut(&rider.uid))
        else {
            return true;
        };
        if unit.removed {
            return true;
        }
        unit.pos = pos;
        unit.face = req.face;
        let unit = unit.clone();
        if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            role.pos = pos;
            role.face = req.face;
            crate::mark_checkpoint_dirty(role);
        }
        self.casual_madogear_sync(
            unit.instance_id,
            &unit,
            crate::msg_id::MOVEMENT_CHANGE,
            crate::movement_change(
                unit.uid,
                role.pos,
                pos,
                req,
                i64::from(unit.template.speed_cm),
            ),
        );
        true
    }

    pub(crate) fn casual_madogear_skills(&self, session_id: u64) -> Vec<i32> {
        let Some(rider) = self.casual_madogear_rider(session_id) else {
            return Vec::new();
        };
        self.casual_battle
            .matches
            .values()
            .find_map(|match_state| match_state.arena.madogears.get(&rider.uid))
            .and_then(|unit| unit.seat_rows.get(rider.seat).copied())
            .and_then(|seat| self.world_data.data().row("VehicleSeatConfig", seat))
            .map(|seat| {
                ["_kMainSkills", "_kSkills"]
                    .into_iter()
                    .flat_map(|field| {
                        seat.get(field)
                            .and_then(serde_json::Value::as_array)
                            .into_iter()
                            .flatten()
                    })
                    .filter_map(ro3_data::int_value)
                    .filter_map(|skill| i32::try_from(skill).ok())
                    .filter(|skill| *skill > 0)
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(crate) async fn casual_madogear_damage(
        &mut self,
        session_id: u64,
        uid: i64,
        amount: i64,
    ) -> bool {
        if amount <= 0 {
            return false;
        }
        let Some((instance_id, camp)) = self.casual_match(session_id) else {
            return false;
        };
        let Some(unit) = self
            .casual_battle
            .matches
            .get_mut(&instance_id)
            .and_then(|match_state| match_state.arena.madogears.get_mut(&uid))
        else {
            return false;
        };
        if unit.removed || unit.camp == camp {
            return false;
        }
        unit.hp = unit.hp.saturating_sub(amount).max(0);
        let hp = unit.hp;
        let unit = unit.clone();
        self.casual_madogear_sync(
            instance_id,
            &unit,
            crate::msg_id::AOI_ATTR_CHANGE,
            crate::monster_hp_change(uid, hp),
        );
        if hp == 0 {
            let data = self.world_data.data().clone();
            let mut personal = 0_i64;
            let mut camp = 0_i64;
            for row in data.table("BattleEventPointConfig").values() {
                if int(row, "_iType") != 148
                    || !row
                        .get("_kGameType")
                        .and_then(serde_json::Value::as_array)
                        .is_some_and(|games| games.iter().any(|game| int_value(game) == Some(28)))
                    || !row
                        .get("_kData")
                        .and_then(serde_json::Value::as_array)
                        .is_some_and(|values| {
                            values
                                .iter()
                                .any(|value| int_value(value) == Some(i64::from(MADOGEAR)))
                        })
                {
                    continue;
                }
                let score = score_row(&data, int(row, "_iID"));
                personal = personal.saturating_add(score.personal);
                camp = camp.saturating_add(score.camp);
            }
            self.casual_award(instance_id, session_id, personal, camp);
            self.casual_madogear_remove(&unit).await;
        }
        true
    }

    pub(crate) fn casual_madogear_driver(&self, session_id: u64) -> bool {
        self.casual_madogear_rider(session_id)
            .is_some_and(|rider| rider.seat == 0)
    }

    pub(crate) fn casual_madogear_target(&self, session_id: u64, uid: i64) -> bool {
        let Some((instance_id, camp)) = self.casual_match(session_id) else {
            return false;
        };
        self.casual_battle
            .matches
            .get(&instance_id)
            .and_then(|match_state| match_state.arena.madogears.get(&uid))
            .is_some_and(|unit| !unit.removed && unit.camp != camp)
    }

    fn casual_madogear_buff_added(&mut self, unit: &Madogear, buff: &MadogearBuff) {
        let info = ro3_proto::romsg::BuffInfo {
            buff_guid: i64::from(buff.config_id),
            config_id: buff.config_id,
            expire_time: buff.expire_ms as i64,
            duration: buff
                .expire_ms
                .saturating_sub(crate::now_ms())
                .min(i64::MAX as u64) as i32,
            pile_count: 1,
            is_total_time: true,
            source_id: unit.uid,
            ..Default::default()
        };
        self.casual_madogear_sync(
            unit.instance_id,
            unit,
            crate::msg_id::BUFF_UPDATE,
            ro3_proto::romsg::BuffUpdateNotify {
                unit_id: unit.uid,
                buffs: vec![info],
                is_view_sync: false,
            },
        );
        self.casual_madogear_sync(
            unit.instance_id,
            unit,
            crate::msg_id::AOI_ATTR_CHANGE,
            ro3_proto::romsg::AoiAttrChange {
                entity_uuid: unit.uid as u64,
                buff_info: Some(AoIBuffInfo {
                    add_buffs: vec![info],
                    remove_buffs: Vec::new(),
                }),
                ..Default::default()
            },
        );
    }

    fn casual_madogear_buff_removed(&self, unit: &Madogear, guids: &[i64]) {
        if guids.is_empty() {
            return;
        }
        self.casual_madogear_sync(
            unit.instance_id,
            unit,
            crate::msg_id::BUFF_REMOVE,
            ro3_proto::romsg::BuffRemoveNotify {
                unit_id: unit.uid,
                buff_guids: guids.to_vec(),
            },
        );
        self.casual_madogear_sync(
            unit.instance_id,
            unit,
            crate::msg_id::AOI_ATTR_CHANGE,
            ro3_proto::romsg::AoiAttrChange {
                entity_uuid: unit.uid as u64,
                buff_info: Some(AoIBuffInfo {
                    add_buffs: Vec::new(),
                    remove_buffs: Vec::new(),
                }),
                ..Default::default()
            },
        );
    }

    fn casual_supply_available(&self, npc: i32) -> bool {
        npc != LARGE_SUPPLIES || self.casual_madogear_spec().is_some()
    }

    fn casual_supply_pool(&self, npc: i32) -> Option<Vec<i32>> {
        let data = self.world_data.data();
        let mut pool = data
            .table("SkillConfig")
            .values()
            .filter(|row| {
                row.get("_kSkillCategory")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|categories| {
                        categories
                            .iter()
                            .any(|category| int_value(category) == Some(BATTLEFIELD_CATEGORY))
                    })
            })
            .map(|row| int(row, "_iID").clamp(0, i64::from(i32::MAX)) as i32)
            .filter(|skill| *skill > 0)
            .filter(|skill| *skill == SUMMON_MADOGEAR || self.casual_supply_buff(*skill).is_some())
            .collect::<Vec<_>>();
        pool.sort_unstable();
        pool.dedup();
        pool.retain(|skill| npc != LARGE_SUPPLIES || *skill == SUMMON_MADOGEAR);
        pool.retain(|skill| npc != SUPPLIES || *skill != SUMMON_MADOGEAR);
        if npc == LARGE_SUPPLIES && self.casual_madogear_spec().is_none() {
            return None;
        }
        (!pool.is_empty()).then_some(pool)
    }

    fn casual_supply_buff(&self, skill: i32) -> Option<i32> {
        let data = self.world_data.data();
        let row = data.row("SkillConfig", i64::from(skill))?;
        let script = row
            .get("_kScriptLogic")
            .and_then(serde_json::Value::as_str)?;
        let icon = row.get("_kIcon").and_then(serde_json::Value::as_str)?;
        let suffix = icon.strip_prefix("icon_skill_gvgrelax_")?;
        if !script.starts_with("GVG_Relax_BUFF_") {
            return None;
        }
        let expected = format!("icon_buff_gvgrelax_{suffix}");
        data.table("BuffConfig")
            .values()
            .find(|buff| {
                buff.get("_kIcon").and_then(serde_json::Value::as_str) == Some(expected.as_str())
                    && int(buff, "_iTime") > 0
            })
            .map(|buff| int(buff, "_iID").clamp(0, i64::from(i32::MAX)) as i32)
    }

    fn casual_sync_wheel(&mut self, session_id: u64, role_id: i64) {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        let mut state = role.skills.clone();
        let skill = self
            .casual_battle
            .matches
            .values()
            .find_map(|match_state| match_state.player(role_id))
            .map(|player| player.battlefield)
            .unwrap_or(0);
        let wheel = state.skill_wheel.get_or_insert_with(Default::default);
        if skill > 0 {
            wheel.whell_skills.insert(
                BATTLEFIELD_SLOT,
                ro3_proto::romsg::SkillWheelSlot {
                    skill_config_id: skill,
                    enable: true,
                    is_interaction: true,
                    ..Default::default()
                },
            );
        } else {
            wheel.whell_skills.remove(&BATTLEFIELD_SLOT);
        }
        let version = self.next_sync_version(session_id, crate::msg_id::SKILL_DATA_SYNC);
        let increment = crate::skills::full_increment(&state, version);
        self.send_game(session_id, crate::msg_id::SKILL_DATA_SYNC, &increment);
    }

    pub(crate) fn casual_battlefield_landed(&mut self, session_id: u64, skill: i32) -> bool {
        let Some((instance_id, role_id)) =
            self.casual_match(session_id).and_then(|(instance, _)| {
                self.casual_battle
                    .matches
                    .get(&instance)?
                    .players
                    .values()
                    .find(|player| player.session_id == session_id)
                    .map(|player| (instance, player.role_id))
            })
        else {
            return false;
        };
        let held = self
            .casual_battle
            .matches
            .get(&instance_id)
            .and_then(|match_state| match_state.player(role_id))
            .map(|player| player.battlefield == skill)
            .unwrap_or(false);
        if !held {
            return false;
        }
        if let Some(match_state) = self.casual_battle.matches.get_mut(&instance_id) {
            if let Some(player) = match_state.player_mut(role_id) {
                player.battlefield = 0;
            }
            match_state.supply_effects.remove(&role_id);
        }
        self.casual_spend_hold(session_id);
        if skill == SUMMON_MADOGEAR {
            if self.casual_summon_madogear(session_id, instance_id, role_id) {
                let data = self.world_data.data().clone();
                let mut personal = 0_i64;
                let mut camp = 0_i64;
                for row in data.table("BattleEventPointConfig").values() {
                    if int(row, "_iType") != 149
                        || !row
                            .get("_kGameType")
                            .and_then(serde_json::Value::as_array)
                            .is_some_and(|games| {
                                games.iter().any(|game| int_value(game) == Some(28))
                            })
                        || !row
                            .get("_kData")
                            .and_then(serde_json::Value::as_array)
                            .is_some_and(|values| {
                                values
                                    .iter()
                                    .any(|value| int_value(value) == Some(i64::from(skill)))
                            })
                    {
                        continue;
                    }
                    let score = score_row(&data, int(row, "_iID"));
                    personal = personal.saturating_add(score.personal);
                    camp = camp.saturating_add(score.camp);
                }
                self.casual_award(instance_id, session_id, personal, camp);
            }
            self.casual_sync_wheel(session_id, role_id);
            return true;
        }
        let Some(buff) = self.casual_supply_buff(skill) else {
            self.casual_sync_wheel(session_id, role_id);
            return true;
        };
        let data = self.world_data.data().clone();
        let now = crate::now_ms();
        let added = if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            crate::add_buff(
                &mut role.buffs,
                data.as_ref(),
                crate::BuffPlacement {
                    config_id: buff,
                    source_id: role_id,
                    ..Default::default()
                },
                &mut self.buff_serial,
                now,
            )
        } else {
            self.casual_sync_wheel(session_id, role_id);
            return true;
        };
        if !added.removed.is_empty() {
            self.publish_buff_removed(session_id, &added.removed);
        }
        if let Some(added) = added.added {
            self.publish_buff_added(session_id, &added);
        }
        self.rebuild_player_properties(session_id);
        self.publish_player_stats(session_id, false);
        let pulse = match skill {
            16303001 => (16300601, 2_000, 5.0, Some((902701, 4_000)), false),
            16303501 => (16300501, 500, 5.0, Some((4900901, 1_500)), false),
            16304001 => (16300701, 2_000, 8.0, None, true),
            _ => (0, 0, 0.0, None, false),
        };
        if pulse.0 > 0 && data.row("SkillConfig", i64::from(pulse.0)).is_some() {
            self.casual_battle.effect_serial = self.casual_battle.effect_serial.saturating_add(1);
            let until_ms = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .and_then(|role| role.buffs.iter().find(|held| held.config_id == buff))
                .map_or(now, |held| held.expire_ms);
            if let Some(match_state) = self.casual_battle.matches.get_mut(&instance_id) {
                match_state.supply_effects.insert(
                    role_id,
                    SupplyEffect {
                        cast: skill,
                        buff,
                        pulse: pulse.0,
                        every_ms: pulse.1,
                        radius: pulse.2,
                        debuff: pulse.3,
                        heals: pulse.4,
                        until_ms,
                        next_ms: now,
                        serial: self.casual_battle.effect_serial,
                    },
                );
            }
        }
        self.casual_sync_wheel(session_id, role_id);
        true
    }

    fn casual_spend_hold(&mut self, session_id: u64) {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        let role_id = role.row.id;
        let skill = self
            .casual_battle
            .matches
            .values()
            .find_map(|match_state| match_state.player(role_id))
            .map(|player| player.battlefield)
            .unwrap_or(0);
        let guids = role
            .buffs
            .iter()
            .filter(|buff| buff.config_id == HOLD_BUFF)
            .map(|buff| buff.guid)
            .collect::<Vec<_>>();
        if let Some(player) = self
            .casual_battle
            .matches
            .values_mut()
            .find_map(|match_state| match_state.player_mut(role_id))
        {
            player.battlefield = 0;
        }
        self.casual_battle
            .matches
            .values_mut()
            .for_each(|match_state| {
                match_state.supply_effects.remove(&role_id);
            });
        if !guids.is_empty() {
            if let Some(role) = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())
            {
                role.buffs.retain(|buff| !guids.contains(&buff.guid));
            }
            self.publish_buff_removed(session_id, &guids);
            self.rebuild_player_properties(session_id);
            self.publish_player_stats(session_id, false);
        }
        if skill > 0 {
            self.send_game(
                session_id,
                SKILL_SLOT_MODIFY,
                &SkillSlotModifyNotify {
                    r#type: 4,
                    skill_id: skill,
                    slot: BATTLEFIELD_SLOT,
                    interaction: true,
                    ..Default::default()
                },
            );
            self.casual_sync_wheel(session_id, role_id);
        }
    }

    pub(crate) fn casual_player_died(&mut self, session_id: u64) {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        let role_id = role.row.id;
        self.casual_battle
            .matches
            .values_mut()
            .for_each(|match_state| {
                if let Some(player) = match_state.player_mut(role_id) {
                    player.streak = 0;
                }
                match_state.supply_effects.remove(&role_id);
            });
        self.casual_spend_hold(session_id);
        if let Some(rider) = self.casual_madogear_rider(session_id) {
            self.casual_madogear_leave(session_id, rider, true, false);
        }
    }

    fn casual_tick_supply_effects(&mut self, now: u64) {
        let due = self
            .casual_battle
            .matches
            .values()
            .flat_map(|match_state| {
                match_state
                    .supply_effects
                    .iter()
                    .filter_map(|(role, effect)| {
                        (effect.next_ms <= now && effect.until_ms > now)
                            .then_some((*role, effect.clone()))
                    })
            })
            .collect::<Vec<_>>();
        for (role, mut effect) in due {
            effect.next_ms = now.saturating_add(effect.every_ms.max(1) as u64);
            let Some(session) = self.role_owner.get(&role).copied() else {
                self.casual_battle
                    .matches
                    .values_mut()
                    .for_each(|match_state| {
                        match_state.supply_effects.remove(&role);
                    });
                continue;
            };
            let alive = self
                .sessions
                .get(&session)
                .and_then(|session| session.role.as_ref())
                .is_some_and(|live| {
                    !live.dead
                        && !live.scene_loading
                        && self.casual_match(session).is_some()
                        && live
                            .buffs
                            .iter()
                            .any(|buff| buff.config_id == effect.buff && buff.expire_ms > now)
                });
            if !alive {
                self.casual_battle
                    .matches
                    .values_mut()
                    .for_each(|match_state| {
                        match_state.supply_effects.remove(&role);
                    });
                continue;
            }
            if effect.heals {
                self.casual_pulse_heal(session, &effect, now);
            } else {
                self.casual_pulse_damage(session, &effect, now);
            }
            self.casual_battle
                .matches
                .values_mut()
                .for_each(|match_state| {
                    if let Some(live) = match_state.supply_effects.get_mut(&role) {
                        if live.serial == effect.serial {
                            live.next_ms = effect.next_ms;
                        }
                    }
                });
        }
    }

    fn casual_pulse_heal(&mut self, session_id: u64, effect: &SupplyEffect, now: u64) {
        let Some((instance, camp)) = self.casual_match(session_id) else {
            return;
        };
        let Some(caster) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return;
        };
        let Some(row) = self
            .world_data
            .data()
            .row("SkillConfig", i64::from(effect.pulse))
            .cloned()
        else {
            return;
        };
        self.casual_pulse_show(session_id, &row, caster.pos);
        let attack = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|live| {
                crate::property_value(&live.properties, crate::attr::ATK)
                    .max(crate::property_value(&live.properties, crate::attr::MATK))
            })
            .unwrap_or(0);
        let ratio = ro3_data::first_number(&row, "_kDamageParam1").unwrap_or(0.0);
        let amount = (attack as f64 * ratio / 10_000.0).round().max(0.0) as i64;
        if amount <= 0 {
            return;
        }
        let recipients = self
            .casual_battle
            .matches
            .get(&instance)
            .map(|match_state| {
                match_state
                    .players
                    .values()
                    .filter(|player| player.camp == camp && !player.left)
                    .filter_map(|player| {
                        let session = self.role_owner.get(&player.role_id)?;
                        let live = self.sessions.get(session)?.role.as_ref()?;
                        (!live.dead
                            && !live.scene_loading
                            && crate::distance_xz(caster.pos, live.pos) <= effect.radius)
                            .then_some((*session, player.role_id, live.pos))
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let swing = crate::PendingSwing {
            role: caster.row.id,
            target: caster.row.id,
            skill: effect.pulse,
            session_id: self.cast_serial.saturating_add(1),
            at_ms: now,
            heal: true,
            buff: false,
            area: true,
            center: caster.pos,
            face: caster.face,
            started_ms: now,
            chant_ms: 0,
        };
        let done = crate::property_value(&caster.properties, 207)
            + crate::property_value(&caster.properties, 1207);
        let mut dsts = Vec::new();
        for (target_session, target_id, _) in recipients {
            let Some(target) = self
                .sessions
                .get(&target_session)
                .and_then(|session| session.role.as_ref())
            else {
                continue;
            };
            let max_hp = crate::property_value(&target.properties, crate::attr::MAX_HP);
            let received = crate::property_value(&target.properties, 208)
                + crate::property_value(&target.properties, 1208);
            let actual = crate::modified_healing_amount(amount, done, received)
                .min(max_hp.saturating_sub(target.hp).max(0));
            if actual == 0 {
                continue;
            }
            if let Some(live) = self
                .sessions
                .get_mut(&target_session)
                .and_then(|session| session.role.as_mut())
            {
                live.hp = (live.hp + actual).min(max_hp);
                crate::set_property(&mut live.properties, crate::attr::HP, live.hp);
            }
            self.casual_healing(session_id, target_id, actual);
            self.publish_hp_sp(target_session);
            dsts.push(ro3_proto::romsg::DamageInfo {
                dst_id: target_id,
                damage: actual,
                damage_type: 1,
                dst_element: 1,
                ..Default::default()
            });
        }
        if !dsts.is_empty() {
            self.broadcast_role(
                caster.scene,
                caster.row.id,
                0,
                crate::msg_id::SKILL_HIT,
                &ro3_proto::romsg::SkillHitInfo {
                    src_id: caster.row.id,
                    skill_id: effect.pulse,
                    session_id: swing.session_id,
                    src_element: 1,
                    dsts,
                    ..Default::default()
                },
            );
        }
    }

    fn casual_pulse_damage(&mut self, session_id: u64, effect: &SupplyEffect, now: u64) {
        let Some((instance, _)) = self.casual_match(session_id) else {
            return;
        };
        let Some(caster) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return;
        };
        let Some(row) = self
            .world_data
            .data()
            .row("SkillConfig", i64::from(effect.pulse))
            .cloned()
        else {
            return;
        };
        self.casual_pulse_show(session_id, &row, caster.pos);
        let attacker = crate::attacker_stats(&caster.properties, caster.row.level);
        let skill = crate::HitSkill::from_row(&row, 1, 0, &attacker.attributes);
        let mut dsts = Vec::new();
        let enemies = self
            .casual_battle
            .matches
            .get(&instance)
            .map(|match_state| {
                match_state
                    .players
                    .values()
                    .filter(|player| {
                        player.camp != self.casual_role_camp(caster.row.id).unwrap_or(player.camp)
                            && !player.left
                    })
                    .filter_map(|player| {
                        let session = self.role_owner.get(&player.role_id)?;
                        let live = self.sessions.get(session)?.role.as_ref()?;
                        (!live.dead
                            && !live.scene_loading
                            && crate::distance_xz(caster.pos, live.pos) <= effect.radius)
                            .then_some((player.role_id, *session, live.clone()))
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for (role_id, target_session, mut target) in enemies {
            let defender = crate::DefenderStats {
                def: crate::property_value(&target.properties, crate::attr::DEF),
                mdef: crate::property_value(&target.properties, crate::attr::MDEF),
                flee: crate::property_value(&target.properties, crate::attr::FLEE),
                res_cri: crate::property_value(&target.properties, crate::attr::RES_CRI),
                ..Default::default()
            };
            let (damage, result) = crate::strike_damage(
                &attacker,
                skill,
                &defender,
                crate::HitRolls::roll(),
                crate::element_factor(self.world_data.data(), skill.element, 1),
            );
            let damage = self.absorb_player_shield(target_session, damage, skill.magic);
            let hp = target.hp.saturating_sub(damage).max(0);
            let dead = hp == 0;
            target.hp = hp;
            target.dead = dead;
            crate::set_property(&mut target.properties, crate::attr::HP, hp);
            if let Some(live) = self
                .sessions
                .get_mut(&target_session)
                .and_then(|session| session.role.as_mut())
            {
                *live = target;
            }
            self.casual_hit_by(session_id, role_id, damage);
            self.casual_damage(session_id, damage);
            self.publish_hp_sp(target_session);
            if dead {
                let stage = self
                    .casual_battle
                    .matches
                    .get(&instance)
                    .map_or(0, |match_state| match_state.stage);
                let revive_at = now.saturating_add(if stage == 2 { 5_000 } else { 10_000 });
                if let Some(live) = self
                    .sessions
                    .get_mut(&target_session)
                    .and_then(|session| session.role.as_mut())
                {
                    live.revive_deadline_ms = revive_at;
                }
                self.publish_life_state(target_session, true);
                self.send_revive_info(target_session, true);
                self.casual_player_killed(session_id, target_session);
            }
            if let Some((buff, duration)) = effect.debuff {
                self.casual_add_pulse_debuff(target_session, caster.row.id, buff, duration, now);
            }
            dsts.push(ro3_proto::romsg::DamageInfo {
                dst_id: role_id,
                damage,
                damage_type: 0,
                hit_result: result as i32,
                dst_element: 1,
                is_dead: dead,
                ..Default::default()
            });
        }
        let monsters = self
            .monsters
            .values()
            .filter(|unit| {
                unit.life == crate::MonsterLife::Alive
                    && unit.scene == caster.scene
                    && unit.instance_id == instance
                    && crate::distance_xz(caster.pos, unit.pos) <= effect.radius
            })
            .map(|unit| (unit.uid, unit.template.clone(), unit.pos))
            .collect::<Vec<_>>();
        for (uid, template, pos) in monsters {
            let defender = crate::DefenderStats {
                def: template.def,
                mdef: template.mdef,
                flee: template.flee,
                res_cri: template.res_cri,
                race: template.race,
                element: template.element,
                size: template.size,
                kind: if template.max_hp >= 100_000 {
                    crate::UnitKind::Boss
                } else {
                    crate::UnitKind::Normal
                },
                ..Default::default()
            };
            let (damage, result) = crate::strike_damage(
                &attacker,
                skill,
                &defender,
                crate::HitRolls::roll(),
                crate::element_factor(self.world_data.data(), skill.element, template.element),
            );
            let hp = self
                .monsters
                .get(&uid)
                .map_or(0, |unit| unit.hp)
                .saturating_sub(damage)
                .max(0);
            self.casual_boss_damage(session_id, uid, damage);
            if let Some(unit) = self.monsters.get_mut(&uid) {
                unit.hp = hp;
            }
            self.broadcast_monster(
                caster.scene,
                uid,
                0,
                crate::msg_id::AOI_ATTR_CHANGE,
                &crate::monster_hp_change(uid, hp),
            );
            if hp == 0 {
                self.kill_monster(uid, now);
                self.casual_monster_killed(session_id, uid);
            } else {
                self.add_hatred(uid, caster.row.id, damage, now);
            }
            dsts.push(ro3_proto::romsg::DamageInfo {
                dst_id: uid,
                damage,
                damage_type: 0,
                hit_result: result as i32,
                dst_element: template.element,
                is_dead: hp == 0,
                ..Default::default()
            });
            let _ = pos;
        }
        if !dsts.is_empty() {
            self.broadcast_role(
                caster.scene,
                caster.row.id,
                0,
                crate::msg_id::SKILL_HIT,
                &ro3_proto::romsg::SkillHitInfo {
                    src_id: caster.row.id,
                    skill_id: effect.pulse,
                    session_id: self.cast_serial.saturating_add(1),
                    src_element: skill.element,
                    dsts,
                    ..Default::default()
                },
            );
        }
    }

    fn casual_add_pulse_debuff(
        &mut self,
        session_id: u64,
        source: i64,
        buff: i32,
        duration: i64,
        now: u64,
    ) {
        let data = self.world_data.data().clone();
        let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        else {
            return;
        };
        let change = crate::add_buff(
            &mut role.buffs,
            data.as_ref(),
            crate::BuffPlacement {
                config_id: buff,
                duration_ms: duration,
                source_id: source,
                ..Default::default()
            },
            &mut self.buff_serial,
            now,
        );
        if !change.removed.is_empty() {
            self.publish_buff_removed(session_id, &change.removed);
        }
        if let Some(added) = change.added {
            self.publish_buff_added(session_id, &added);
        }
        self.rebuild_player_properties(session_id);
        self.publish_player_stats(session_id, false);
    }

    fn casual_pulse_show(&self, session_id: u64, row: &serde_json::Value, pos: [f32; 3]) {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        let skill = int(row, "_iID").clamp(0, i64::from(i32::MAX)) as i32;
        let Some(show) = self
            .world_data
            .data()
            .skill_template(int(row, "_iScriptShow"))
        else {
            return;
        };
        let Some(shows) = show.get("m_kShows").and_then(serde_json::Value::as_object) else {
            return;
        };
        let effects = shows
            .values()
            .filter_map(serde_json::Value::as_array)
            .flatten()
            .filter_map(|entry| entry.as_array())
            .filter(|entry| entry.len() == 2 && int_value(&entry[1]) == Some(2))
            .filter_map(|entry| int_value(&entry[0]))
            .filter_map(|effect| i32::try_from(effect).ok())
            .collect::<Vec<_>>();
        let notice = ro3_proto::romsg::SkillEffectDisplayNotify {
            source_id: role.row.id,
            master_id: role.row.id,
            target_id: role.row.id,
            effect_id: effects.first().copied().unwrap_or(0),
            effect_type: 2,
            target_pos: Some(ro3_proto::romsg::Vec3 {
                x: pos[0],
                y: pos[1],
                z: pos[2],
            }),
            skill_id: i64::from(skill),
            ..Default::default()
        };
        for effect in effects {
            let mut notice = notice;
            notice.effect_id = effect;
            self.broadcast_role(
                role.scene,
                role.row.id,
                0,
                crate::msg_id::SKILL_EFFECT_DISPLAY_NOTIFY,
                &notice,
            );
        }
    }

    pub(crate) fn casual_monster_killed(&mut self, session_id: u64, uid: i64) {
        let Some((instance_id, _)) = self.casual_match(session_id) else {
            return;
        };
        let now = crate::now_secs() as i64;
        let Some(match_state) = self.casual_battle.matches.get_mut(&instance_id) else {
            return;
        };
        let elapsed = match_state.elapsed(now);
        if let Some(kind) = match_state.arena.monsters.remove(&uid) {
            let Some(point) = self.monsters.get(&uid).map(|unit| crate::SpawnPoint {
                id: unit.home_point_id,
                x: unit.home[0],
                y: unit.home[1],
                z: unit.home[2],
                face: unit.face,
                config_id: unit.template.npc_id,
            }) else {
                return;
            };
            match kind {
                ArenaUnitKind::Monster { group } => {
                    match_state
                        .arena
                        .refills
                        .push((elapsed.saturating_add(30), group, point));
                }
                ArenaUnitKind::Boss => {
                    match_state.arena.boss = None;
                    match_state.arena.boss_due = elapsed.saturating_add(120);
                    match_state.arena.objective = 3;
                }
            }
        }
        let Some(unit) = self.monsters.get(&uid) else {
            return;
        };
        let npc_id = unit.template.npc_id;
        let npc_tag = self
            .world_data
            .data()
            .row("NpcConfig", i64::from(npc_id))
            .and_then(|row| row.get("_kNpcTag"))
            .and_then(serde_json::Value::as_array)
            .cloned()
            .unwrap_or_default();
        let data = self.world_data.data().clone();
        let mut personal = 0_i64;
        let mut camp = 0_i64;
        for row in data.table("BattleEventPointConfig").values() {
            let kind = int(row, "_iType");
            let tags = row.get("_kData").and_then(serde_json::Value::as_array);
            let matches = match kind {
                148 => tags.is_some_and(|values| {
                    values.first().and_then(|v| v.as_i64()) == Some(i64::from(npc_id))
                }),
                107 => tags.is_some_and(|values| {
                    values.iter().any(|value| {
                        value
                            .as_i64()
                            .is_some_and(|tag| npc_tag.contains(&serde_json::json!(tag)))
                    })
                }),
                _ => false,
            };
            if !matches
                || !row
                    .get("_kGameType")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|games| games.iter().any(|game| game.as_i64() == Some(28)))
            {
                continue;
            }
            let score = score_row(&data, int(row, "_iID"));
            personal = personal.saturating_add(score.personal);
            camp = camp.saturating_add(score.camp);
        }
        if personal != 0 || camp != 0 {
            self.casual_award(instance_id, session_id, personal, camp);
        }
    }

    pub(crate) fn casual_award(
        &mut self,
        instance_id: i64,
        session_id: u64,
        personal: i64,
        camp: i64,
    ) {
        let Some(match_state) = self.casual_battle.matches.get_mut(&instance_id) else {
            return;
        };
        if match_state.frozen.is_some() {
            return;
        }
        let factor = if match_state.stage == 2 { 2 } else { 1 };
        let Some(player) = match_state
            .players
            .values()
            .find(|player| player.session_id == session_id)
            .cloned()
        else {
            return;
        };
        match_state
            .camp_score
            .entry(player.camp)
            .and_modify(|score| *score = score.saturating_add(camp.saturating_mul(factor)))
            .or_insert(camp.saturating_mul(factor));
        if let Some(player) = match_state.player_mut(player.role_id) {
            player.score = player.score.saturating_add(personal.saturating_mul(factor));
        }
        let reached = match_state
            .camp_score
            .values()
            .any(|score| *score >= SCORE_LIMIT);
        self.broadcast_casual_base(instance_id);
        if reached {
            self.request_casual_end(instance_id);
        }
    }

    pub(crate) fn casual_boss_damage(&mut self, session_id: u64, uid: i64, amount: i64) {
        if amount <= 0 {
            return;
        }
        let Some((instance_id, _)) = self.casual_match(session_id) else {
            return;
        };
        let Some(match_state) = self.casual_battle.matches.get_mut(&instance_id) else {
            return;
        };
        if match_state.arena.boss != Some(uid) {
            return;
        }
        let Some(role_id) = match_state
            .players
            .values()
            .find(|player| player.session_id == session_id)
            .map(|player| player.role_id)
        else {
            return;
        };
        let Some(max_hp) = self
            .monsters
            .get(&uid)
            .map(|unit| unit.template.max_hp)
            .filter(|hp| *hp > 0)
        else {
            return;
        };
        let before = match_state
            .arena
            .boss_damage
            .get(&role_id)
            .copied()
            .unwrap_or(0);
        let after = before.saturating_add(amount);
        match_state.arena.boss_damage.insert(role_id, after);
        let steps = after.saturating_mul(100) / max_hp - before.saturating_mul(100) / max_hp;
        if steps <= 0 {
            return;
        }
        let data = self.world_data.data().clone();
        let mut personal = 0_i64;
        let mut camp = 0_i64;
        for row in data.table("BattleEventPointConfig").values() {
            if int(row, "_iType") != 156
                || !row
                    .get("_kGameType")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|games| games.iter().any(|game| game.as_i64() == Some(28)))
                || !row
                    .get("_kData")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|values| {
                        values.first().and_then(|v| v.as_i64()) == Some(i64::from(PHARAOH))
                    })
            {
                continue;
            }
            let score = score_row(&data, int(row, "_iID"));
            personal = personal.saturating_add(score.personal.saturating_mul(steps));
            camp = camp.saturating_add(score.camp.saturating_mul(steps));
        }
        if personal != 0 || camp != 0 {
            self.casual_award(instance_id, session_id, personal, camp);
        }
    }

    pub(crate) fn casual_player_killed(&mut self, killer: u64, victim: u64) {
        let (Some((instance_id, _)), Some((victim_instance, _))) =
            (self.casual_match(killer), self.casual_match(victim))
        else {
            return;
        };
        if instance_id != victim_instance {
            return;
        }
        let now = crate::now_secs() as i64;
        let Some(match_state) = self.casual_battle.matches.get_mut(&instance_id) else {
            return;
        };
        let Some(killer_id) = match_state
            .players
            .values()
            .find(|player| player.session_id == killer)
            .map(|player| player.role_id)
        else {
            return;
        };
        let Some(victim_id) = match_state
            .players
            .values()
            .find(|player| player.session_id == victim)
            .map(|player| player.role_id)
        else {
            return;
        };
        let Some((victim_camp, killer_camp)) = match_state
            .player(victim_id)
            .zip(match_state.player(killer_id))
            .map(|(victim, killer)| (victim.camp, killer.camp))
        else {
            return;
        };
        if killer_camp == victim_camp {
            return;
        }
        let assistants = match_state
            .player(victim_id)
            .map(|victim| {
                victim
                    .hit_by
                    .iter()
                    .filter(|(role, at)| **role != killer_id && now.saturating_sub(**at) <= 10)
                    .filter_map(|(role, _)| {
                        match_state.player(*role).map(|player| (*role, player.camp))
                    })
                    .filter(|(_, camp)| *camp != victim_camp)
                    .map(|(role, _)| role)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let revive_seconds = if match_state.stage == 2 {
            REVIVE_SECONDS / 2
        } else {
            REVIVE_SECONDS
        };
        if let Some(victim) = match_state.player_mut(victim_id) {
            victim.deaths = victim.deaths.saturating_add(1);
            victim.hit_by.clear();
            victim.dead_until = now.saturating_add(revive_seconds);
        }
        if let Some(killer) = match_state.player_mut(killer_id) {
            killer.kills = killer.kills.saturating_add(1);
            killer.streak = killer.streak.saturating_add(1);
        }
        let data = self.world_data.data().clone();
        let kill = score_row(&data, KILL_CAMP_ROW);
        let assist = score_row(&data, ASSIST_PERSONAL_ROW);
        for assistant in &assistants {
            if let Some(player) = match_state.player_mut(*assistant) {
                player.assists = player.assists.saturating_add(1);
            }
        }
        let factor = if match_state.stage == 2 { 2 } else { 1 };
        match_state
            .camp_score
            .entry(killer_camp)
            .and_modify(|score| *score = score.saturating_add(kill.camp.saturating_mul(factor)))
            .or_insert(kill.camp.saturating_mul(factor));
        if let Some(player) = match_state.player_mut(killer_id) {
            player.score = player
                .score
                .saturating_add(kill.personal.saturating_mul(factor));
        }
        for assistant in &assistants {
            if let Some(player) = match_state.player_mut(*assistant) {
                player.score = player
                    .score
                    .saturating_add(assist.personal.saturating_mul(factor));
            }
        }
        let reached = match_state
            .camp_score
            .values()
            .any(|score| *score >= SCORE_LIMIT);
        self.broadcast_casual_base(instance_id);
        self.casual_streak_chat(instance_id, killer_id);
        if reached {
            self.request_casual_end(instance_id);
        }
    }

    fn request_casual_end(&mut self, instance_id: i64) {
        if let Some(match_state) = self.casual_battle.matches.get_mut(&instance_id) {
            if !match_state.ending {
                match_state.ending = true;
                match_state.stage = 2;
                match_state.exit_at = crate::now_secs() as i64 + EXIT_SECONDS;
            }
        }
        let members = self
            .casual_battle
            .matches
            .get(&instance_id)
            .map(|match_state| {
                match_state
                    .players
                    .values()
                    .filter(|player| !player.left)
                    .map(|player| player.session_id)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for session_id in members {
            self.casual_spend_hold(session_id);
        }
        self.broadcast_casual_base(instance_id);
    }

    pub(crate) async fn finish_casual_match(&mut self, instance_id: i64) {
        let now = crate::now_secs() as i64;
        let Some(match_state) = self.casual_battle.matches.get(&instance_id) else {
            return;
        };
        if match_state.frozen.is_some() {
            return;
        }
        let win_camp = match_state.win_camp();
        let public = self.world_data.data().table("PublicParamConfig");
        let start_mmr = public
            .get("RelaxGVGStartMMR")
            .and_then(int_value)
            .unwrap_or(1000)
            .clamp(0, i64::from(i32::MAX)) as i32;
        let win_mmr = public
            .get("RelaxGVGWinMMR")
            .and_then(int_value)
            .unwrap_or(5)
            .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
        let lose_mmr = public
            .get("RelaxGVGLoseMMR")
            .and_then(int_value)
            .unwrap_or(-3)
            .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
        let mut settlements = Vec::new();
        let mut notices = HashMap::new();
        for player in match_state.players.values().filter(|player| !player.left) {
            let won = win_camp != 0 && player.camp == win_camp;
            let payout = CasualPayout {
                match_id: instance_id,
                role_id: player.role_id,
                battle_time: match_state.open,
                result_id: instance_id.to_string(),
                won,
                outcome: if win_camp == 0 {
                    3
                } else if won {
                    1
                } else {
                    2
                },
                start_mmr,
                mmr_delta: if win_camp == 0 {
                    0
                } else if won {
                    win_mmr
                } else {
                    lose_mmr
                },
                stats: CasualBattleStats {
                    personal_score: player.score,
                    damage: player.damage,
                    kills: player.kills,
                    assists: player.assists,
                    damage_taken: player.damage_taken,
                    healing: player.healing,
                },
            };
            let Ok(next) = self.next_ranked_state(player.role_id, &payout) else {
                continue;
            };
            let next_bytes = match next.encode() {
                Ok(bytes) => bytes,
                Err(error) => {
                    warn!(role = player.role_id, %error, "Mock Battle state encode failed");
                    continue;
                }
            };
            let expected = match self.roles.load_timed_battle(player.role_id).await {
                Ok(raw) => raw,
                Err(error) => {
                    warn!(role = player.role_id, %error, "Mock Battle state load failed");
                    continue;
                }
            };
            let notice = DungeonResultNotify {
                result_info: Some(match_state.result_info(player.role_id, now)),
                result_id: instance_id.to_string(),
            };
            let result = notice.encode_to_vec();
            let pools = if payout.stats.personal_score < 25 {
                Vec::new()
            } else if won {
                vec![(-85201_i32, 1_i64), (-85202, 1)]
            } else {
                vec![(-85201, 1)]
            };
            settlements.push(ro3_db::OnePieceSettlement {
                source_key: format!("casual-battle/{instance_id}/{}", player.role_id),
                match_id: instance_id,
                entry: ACTIVITY_ID,
                role_id: player.role_id,
                expected_timed: expected,
                next_timed: next_bytes,
                expected_task: None,
                next_task: None,
                grants: match serde_json::to_vec(&pools) {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        warn!(role = player.role_id, %error, "Mock Battle rewards encode failed");
                        continue;
                    }
                },
                costs: Vec::new(),
                result,
            });
            notices.insert(player.role_id, notice);
        }
        if settlements.len()
            != match_state
                .players
                .values()
                .filter(|player| !player.left)
                .count()
        {
            return;
        }
        let settled = settlements.clone();
        if let Some(match_state) = self.casual_battle.matches.get_mut(&instance_id) {
            match_state.ending = true;
            match_state.stage = 2;
            match_state.exit_at = now.saturating_add(EXIT_SECONDS);
            match_state.frozen = Some(settled);
            match_state.notices = notices;
            match_state.supply_effects.clear();
        }
        self.casual_broadcast_chat(instance_id, 5710, &[&EXIT_SECONDS.to_string()]);
        self.broadcast_casual_base(instance_id);
        if let Err(error) = self.freeze_casual_match(instance_id).await {
            let retry = crate::now_secs() as i64 + 1;
            if let Some(match_state) = self.casual_battle.matches.get_mut(&instance_id) {
                match_state.retry_at = retry;
            }
            warn!(instance_id, %error, "Mock Battle settlement pending");
        }
    }

    fn next_ranked_state(&self, role_id: i64, payout: &CasualPayout) -> Result<State, String> {
        let current = self.timed_battle.get(&role_id).cloned().unwrap_or_default();
        if current.casual_settled.contains(&payout.match_id) {
            return Ok(current);
        }
        let mut next = current;
        next.casual_settled.insert(payout.match_id);
        next.casual_mmr = (if next.casual_mmr == 0 {
            payout.start_mmr
        } else {
            next.casual_mmr
        })
        .saturating_add(payout.mmr_delta)
        .max(0);
        next.casual_records.insert(
            0,
            CasualBattleRecord {
                result_id: payout.result_id.clone(),
                battle_time: payout.battle_time,
                outcome: payout.outcome,
            },
        );
        next.casual_records.truncate(20);
        let stats = &payout.stats;
        next.casual_best.personal_score = next.casual_best.personal_score.max(stats.personal_score);
        next.casual_best.damage = next.casual_best.damage.max(stats.damage);
        next.casual_best.kills = next.casual_best.kills.max(stats.kills);
        next.casual_best.assists = next.casual_best.assists.max(stats.assists);
        next.casual_best.damage_taken = next.casual_best.damage_taken.max(stats.damage_taken);
        next.casual_best.healing = next.casual_best.healing.max(stats.healing);
        next.casual_total.personal_score = next
            .casual_total
            .personal_score
            .saturating_add(stats.personal_score);
        next.casual_total.damage = next.casual_total.damage.saturating_add(stats.damage);
        next.casual_total.kills = next.casual_total.kills.saturating_add(stats.kills);
        next.casual_total.assists = next.casual_total.assists.saturating_add(stats.assists);
        next.casual_total.damage_taken = next
            .casual_total
            .damage_taken
            .saturating_add(stats.damage_taken);
        next.casual_total.healing = next.casual_total.healing.saturating_add(stats.healing);
        Ok(next)
    }

    pub(crate) async fn freeze_casual_match(&mut self, instance_id: i64) -> Result<(), String> {
        let Some(existing) = self
            .casual_battle
            .matches
            .get(&instance_id)
            .and_then(|match_state| match_state.frozen.clone())
        else {
            return Ok(());
        };
        self.roles
            .save_casual_settlements(existing.clone())
            .await
            .map_err(|error| format!("Mock Battle settlement commit failed: {error}"))?;
        if let Some(match_state) = self.casual_battle.matches.get_mut(&instance_id) {
            match_state.settled = true;
        }
        for settlement in existing {
            let next = State::decode(&settlement.next_timed)
                .map_err(|error| format!("invalid Mock Battle timed state: {error}"))?;
            self.timed_battle.insert(settlement.role_id, next);
            if let Some(session) = self.role_owner.get(&settlement.role_id).copied() {
                self.send_casual_profile_sync(session);
                Box::pin(self.deliver_timed_battle_obligations(session)).await?;
            }
        }
        Ok(())
    }

    pub(crate) async fn tick_casual_runtime(&mut self) {
        let now = crate::now_secs() as i64;
        let ending = self
            .casual_battle
            .matches
            .values_mut()
            .filter_map(|match_state| {
                (match_state.ending && match_state.once("madogears-cleared"))
                    .then_some(match_state.instance_id)
            })
            .collect::<Vec<_>>();
        for instance in ending {
            self.casual_clear_madogears(instance).await;
        }
        for session in self.casual_keep_in_camp(now) {
            self.sync_aoi(session, true);
        }
        self.casual_tick_supply_effects(crate::now_ms());
        let now_ms = crate::now_ms();
        let expired = self
            .casual_battle
            .matches
            .values()
            .flat_map(|match_state| {
                match_state
                    .players
                    .values()
                    .filter(|player| {
                        player.battlefield != 0
                            && !player.left
                            && self
                                .sessions
                                .get(&player.session_id)
                                .and_then(|session| session.role.as_ref())
                                .is_some_and(|role| {
                                    !role.dead
                                        && !role.buffs.iter().any(|buff| {
                                            buff.config_id == HOLD_BUFF && buff.expire_ms > now_ms
                                        })
                                })
                    })
                    .map(|player| player.session_id)
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        for session_id in expired {
            self.casual_spend_hold(session_id);
        }
        let instances = self
            .casual_battle
            .matches
            .keys()
            .copied()
            .collect::<Vec<_>>();
        for instance_id in instances {
            let stage = self
                .casual_battle
                .matches
                .get(&instance_id)
                .map(|match_state| {
                    if match_state.ending {
                        return match_state.stage;
                    }
                    let elapsed = now.saturating_sub(match_state.open);
                    if elapsed < PREPARE_SECONDS {
                        0
                    } else if elapsed < PREPARE_SECONDS.saturating_add(MAIN_SECONDS) {
                        1
                    } else {
                        2
                    }
                })
                .unwrap_or(0);
            let changed = self
                .casual_battle
                .matches
                .get(&instance_id)
                .is_some_and(|match_state| !match_state.ending && match_state.stage != stage);
            if changed {
                if let Some(match_state) = self.casual_battle.matches.get_mut(&instance_id) {
                    match_state.stage = stage;
                    if stage == 2 {
                        match_state.arena.objective = 6;
                    }
                }
                self.broadcast_casual_base(instance_id);
            }
            let Some((ending, frozen, retry_at, settled, deadline)) = self
                .casual_battle
                .matches
                .get(&instance_id)
                .map(|match_state| {
                    (
                        match_state.ending,
                        match_state.frozen.is_none(),
                        match_state.retry_at,
                        match_state.settled,
                        match_state.deadline(),
                    )
                })
            else {
                continue;
            };
            if ending {
                if frozen {
                    self.finish_casual_match(instance_id).await;
                } else if !settled && now >= retry_at {
                    if let Err(error) = self.freeze_casual_match(instance_id).await {
                        let failures = self
                            .casual_battle
                            .matches
                            .get_mut(&instance_id)
                            .map(|match_state| {
                                match_state.failures = match_state.failures.saturating_add(1);
                                match_state.retry_at =
                                    now.saturating_add(1 << match_state.failures.min(6));
                                match_state.failures
                            })
                            .unwrap_or(0);
                        warn!(instance_id, failures, %error, "Mock Battle settlement retry scheduled");
                    }
                }
                if self
                    .casual_battle
                    .matches
                    .get(&instance_id)
                    .is_some_and(|match_state| match_state.settled && now >= match_state.exit_at)
                {
                    self.eject_casual_match(instance_id).await;
                }
            } else if now >= deadline {
                self.request_casual_end(instance_id);
            } else {
                self.casual_revive_tick(instance_id, now);
                self.casual_arena_tick(instance_id, now);
            }
        }
    }

    pub(crate) fn casual_revive_tick(&mut self, instance_id: i64, now: i64) {
        let due = self
            .casual_battle
            .matches
            .get(&instance_id)
            .map(|match_state| {
                match_state
                    .players
                    .values()
                    .filter(|player| {
                        !player.left
                            && !player.reviving
                            && player.dead_until > 0
                            && player.dead_until <= now
                    })
                    .map(|player| (player.session_id, player.role_id))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for (session_id, role_id) in due {
            let point = self
                .casual_battle
                .matches
                .get(&instance_id)
                .and_then(|match_state| match_state.player(role_id))
                .and_then(|player| {
                    self.world_data
                        .map(SCENE)
                        .points
                        .get(&if player.camp == 1 { 23 } else { 34 })
                        .copied()
                });
            let Some(point) = point else {
                continue;
            };
            if let Some(match_state) = self.casual_battle.matches.get_mut(&instance_id) {
                if let Some(player) = match_state.player_mut(role_id) {
                    player.reviving = true;
                }
            }
            self.revive_role_in_place(session_id);
            self.send_game(
                session_id,
                crate::msg_id::REVIVE,
                &ro3_proto::romsg::EntityReliveAck {
                    result: 0,
                    entity_id: role_id as u64,
                    ..Default::default()
                },
            );
            let Some(role) = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())
            else {
                continue;
            };
            role.pos = [point.x, point.y, point.z];
            role.face = point.face;
            role.revive_deadline_ms = 0;
            if let Some(match_state) = self.casual_battle.matches.get_mut(&instance_id) {
                if let Some(player) = match_state.player_mut(role_id) {
                    player.reviving = false;
                    player.dead_until = 0;
                }
            }
            self.publish_hp_sp(session_id);
            self.sync_aoi(session_id, true);
        }
    }

    fn casual_arena_tick(&mut self, instance_id: i64, now: i64) {
        let Some(match_state) = self.casual_battle.matches.get(&instance_id) else {
            return;
        };
        if match_state.stage == 0 {
            return;
        }
        let start = self
            .casual_battle
            .matches
            .get_mut(&instance_id)
            .is_some_and(|match_state| match_state.once("start"));
        if start {
            for group in EDGE_GROUPS {
                self.casual_spawn_group(instance_id, group, false);
            }
            self.casual_spawn_group(instance_id, ELITE_GROUP, true);
            if let Some(match_state) = self.casual_battle.matches.get_mut(&instance_id) {
                match_state.arena.started = true;
                match_state.arena.boss_due = BOSS_AT;
                match_state.arena.objective = 2;
            }
            self.casual_broadcast_chat(instance_id, 5703, &[]);
            self.broadcast_casual_base(instance_id);
        }
        let (outer_soon, outer, central_soon, central, deathmatch_soon) = self
            .casual_battle
            .matches
            .get_mut(&instance_id)
            .map(|match_state| {
                let elapsed = match_state.elapsed(now);
                (
                    elapsed >= OUTER_AT - 10 && match_state.once("outer-soon"),
                    elapsed >= OUTER_AT && match_state.once("outer"),
                    elapsed >= CENTRAL_AT - 10 && match_state.once("central-soon"),
                    elapsed >= CENTRAL_AT && match_state.once("central"),
                    elapsed >= MAIN_SECONDS - 10 && match_state.once("deathmatch-soon"),
                )
            })
            .unwrap_or_default();
        if outer_soon {
            self.casual_broadcast_chat(instance_id, OUTER_SOON_CHAT, &[]);
        }
        if outer {
            for group in EDGE_BUFF_GROUPS {
                self.casual_spawn_supplies(instance_id, group, SUPPLIES, true);
            }
            self.casual_spawn_supplies(instance_id, EDGE_HIGH_GROUP, LARGE_SUPPLIES, false);
            self.casual_broadcast_chat(instance_id, OUTER_CHAT, &[]);
        }
        if central_soon {
            self.casual_broadcast_chat(instance_id, CENTRAL_SOON_CHAT, &[]);
        }
        if central {
            self.casual_spawn_group(instance_id, CENTRAL_GROUP, false);
            self.casual_spawn_group(instance_id, CENTRAL_ELITE_GROUP, true);
            self.casual_spawn_supplies(instance_id, CENTRAL_BUFF_GROUP, SUPPLIES, true);
            self.casual_spawn_supplies(instance_id, CENTRAL_HIGH_GROUP, LARGE_SUPPLIES, false);
            self.casual_broadcast_chat(instance_id, CENTRAL_CHAT, &[]);
            if let Some(match_state) = self.casual_battle.matches.get_mut(&instance_id) {
                if match_state.arena.boss.is_none() {
                    match_state.arena.objective = 3;
                }
            }
            self.broadcast_casual_base(instance_id);
        }
        if deathmatch_soon {
            self.casual_broadcast_chat(instance_id, DEATHMATCH_SOON_CHAT, &[]);
            if let Some(match_state) = self.casual_battle.matches.get_mut(&instance_id) {
                match_state.arena.objective = 5;
            }
            self.broadcast_casual_base(instance_id);
        }
        self.casual_refill_tick(instance_id, now);
    }

    fn casual_spawn_group(&mut self, instance_id: i64, group: i32, elite: bool) {
        let map = self.world_data.map(SCENE);
        let Some(point_ids) = map.scene_groups.get(&group).cloned() else {
            return;
        };
        let points = point_ids
            .iter()
            .filter_map(|id| map.points.get(id).copied())
            .collect::<Vec<_>>();
        let kinds: &[i32] = if elite {
            &ELITE_MONSTERS
        } else {
            &NORMAL_MONSTERS
        };
        for (index, point) in points.iter().enumerate() {
            let npc = kinds[index % kinds.len()];
            let Some(template) = self.monster_template(npc) else {
                continue;
            };
            let unit = self.spawn_monster(
                SCENE,
                instance_id,
                template,
                crate::SpawnPoint {
                    id: point_ids[index] as i32,
                    x: point.x,
                    y: point.y,
                    z: point.z,
                    face: point.face,
                    config_id: npc,
                },
                group,
                0,
            );
            if let Some(match_state) = self.casual_battle.matches.get_mut(&instance_id) {
                match_state
                    .arena
                    .monsters
                    .insert(unit.uid, ArenaUnitKind::Monster { group });
            }
        }
    }

    fn casual_spawn_supplies(
        &mut self,
        instance_id: i64,
        group: i32,
        npc: i32,
        random_third: bool,
    ) {
        let map = self.world_data.map(SCENE);
        let Some(point_ids) = map.scene_groups.get(&group).cloned() else {
            return;
        };
        let mut ids = point_ids.clone();
        if random_third && ids.len() > 1 {
            use rand::seq::SliceRandom;
            ids.shuffle(&mut rand::thread_rng());
            ids.truncate(ids.len().div_ceil(3));
        }
        for id in ids {
            let Some(point) = map.points.get(&id).copied() else {
                continue;
            };
            self.casual_spawn_supply(instance_id, group, id, point, npc);
        }
    }

    fn casual_spawn_supply(
        &mut self,
        instance_id: i64,
        group: i32,
        point_id: i64,
        point: ro3_data::MapPoint,
        npc: i32,
    ) {
        let uid = (SUPPLY_UID_BASE as u64) | self.casual_battle.supply_serial.saturating_add(1);
        if uid >= SUPPLY_UID_END as u64 {
            return;
        }
        self.casual_battle.supply_serial += 1;
        let point = self.world_data.map(SCENE).standable(point);
        let actor = crate::scripted::SceneActorInstance {
            uid,
            id: crate::scripted::ActorId {
                npc,
                point: point_id,
            },
            kind: crate::scripted::ActorKind::Monster,
            buffs: Vec::new(),
            offset: [0.0; 2],
        };
        if let Some(match_state) = self.casual_battle.matches.get_mut(&instance_id) {
            match_state.arena.supplies.insert(uid as i64, actor);
            match_state.arena.supply_groups.insert(uid as i64, group);
        }
        self.sync_aoi_for_casual_supply(instance_id, [point.x, point.y, point.z], uid);
    }

    fn casual_refill_tick(&mut self, instance_id: i64, now: i64) {
        let Some(match_state) = self.casual_battle.matches.get(&instance_id) else {
            return;
        };
        let elapsed = match_state.elapsed(now);
        let due = match_state
            .arena
            .refills
            .iter()
            .filter(|(due, _, _)| *due <= elapsed)
            .cloned()
            .collect::<Vec<_>>();
        for (_, group, point) in due {
            let npc = point.config_id;
            if matches!(group, EDGE_HIGH_GROUP | CENTRAL_HIGH_GROUP) {
                self.casual_spawn_supply(
                    instance_id,
                    group,
                    i64::from(point.id),
                    ro3_data::MapPoint {
                        x: point.x,
                        y: point.y,
                        z: point.z,
                        face: point.face,
                    },
                    LARGE_SUPPLIES,
                );
            } else if group == CENTRAL_BUFF_GROUP || EDGE_BUFF_GROUPS.contains(&group) {
                self.casual_spawn_supply(
                    instance_id,
                    group,
                    i64::from(point.id),
                    ro3_data::MapPoint {
                        x: point.x,
                        y: point.y,
                        z: point.z,
                        face: point.face,
                    },
                    SUPPLIES,
                );
            } else if let Some(template) = self.monster_template(npc) {
                let unit = self.spawn_monster(SCENE, instance_id, template, point, group, 0);
                if let Some(match_state) = self.casual_battle.matches.get_mut(&instance_id) {
                    match_state
                        .arena
                        .monsters
                        .insert(unit.uid, ArenaUnitKind::Monster { group });
                }
            }
            if let Some(match_state) = self.casual_battle.matches.get_mut(&instance_id) {
                match_state
                    .arena
                    .refills
                    .retain(|(at, _candidate, spawn)| !(*at <= elapsed && spawn.id == point.id));
            }
        }
        let (boss_soon, spawn_boss) = {
            let Some(match_state) = self.casual_battle.matches.get_mut(&instance_id) else {
                return;
            };
            let boss_soon = match_state.arena.boss.is_none()
                && match_state.arena.boss_due > 0
                && match_state.arena.boss_due < MAIN_SECONDS
                && elapsed >= match_state.arena.boss_due - 10
                && match_state.once(&format!("boss-soon:{}", match_state.arena.boss_due));
            let spawn_boss = match_state.arena.boss.is_none()
                && match_state.arena.boss_due > 0
                && match_state.arena.boss_due < MAIN_SECONDS
                && elapsed >= match_state.arena.boss_due;
            (boss_soon, spawn_boss)
        };
        if boss_soon {
            self.casual_broadcast_chat(instance_id, BOSS_SOON_CHAT, &[]);
        }
        if spawn_boss {
            self.casual_spawn_boss(instance_id);
        }
    }

    fn casual_spawn_boss(&mut self, instance_id: i64) {
        let map = self.world_data.map(SCENE);
        let Some(point_id) = map.scene_groups.get(&144).and_then(|points| points.first()) else {
            return;
        };
        let Some(point) = map.points.get(point_id).copied() else {
            return;
        };
        let Some(template) = self.monster_template(PHARAOH) else {
            return;
        };
        let unit = self.spawn_monster(
            SCENE,
            instance_id,
            template,
            crate::SpawnPoint {
                id: *point_id as i32,
                x: point.x,
                y: point.y,
                z: point.z,
                face: point.face,
                config_id: PHARAOH,
            },
            144,
            0,
        );
        if let Some(match_state) = self.casual_battle.matches.get_mut(&instance_id) {
            match_state.arena.boss = Some(unit.uid);
            match_state.arena.boss_damage.clear();
            match_state.arena.boss_due = 0;
            match_state
                .arena
                .monsters
                .insert(unit.uid, ArenaUnitKind::Boss);
            match_state.arena.objective = 1;
        }
        let chats = self
            .world_data
            .data()
            .table("BattleEventPointConfig")
            .values()
            .filter(|row| {
                int(row, "_iType") == 3001
                    && row
                        .get("_kGameType")
                        .and_then(serde_json::Value::as_array)
                        .is_some_and(|games| games.iter().any(|game| game.as_i64() == Some(28)))
                    && row
                        .get("_kData")
                        .and_then(serde_json::Value::as_array)
                        .is_some_and(|values| {
                            values.first().and_then(|v| v.as_i64()) == Some(i64::from(PHARAOH))
                        })
            })
            .filter_map(|row| {
                let chat = int(row, "_iChatId");
                (chat > 0 && chat <= i64::from(i32::MAX)).then_some(chat as i32)
            })
            .collect::<Vec<_>>();
        for chat in chats {
            self.casual_broadcast_chat(instance_id, chat, &[]);
        }
        self.broadcast_casual_base(instance_id);
    }

    fn casual_broadcast_chat(&self, instance_id: i64, chat: i32, args: &[&str]) {
        let mut notice = ro3_proto::romsg::SystemBoardCastMsgNtf {
            source: ro3_proto::romsg::MsgSource::System as i32,
            chat_id: chat,
            ..Default::default()
        };
        for (index, arg) in args.iter().enumerate() {
            notice.param_list.insert(
                (index + 1) as i32,
                ro3_proto::romsg::ChatParameter {
                    params: vec![(*arg).into()],
                    r#type: ro3_proto::romsg::ChatParamType::ChatParamString as i32,
                    ..Default::default()
                },
            );
        }
        for (session, role) in &self.sessions {
            if role
                .role
                .as_ref()
                .is_some_and(|role| role.instance_id == instance_id && !role.scene_loading)
            {
                self.send_game(*session, 1022, &notice);
            }
        }
    }

    fn casual_streak_chat(&self, instance_id: i64, role_id: i64) {
        let data = self.world_data.data();
        let Some(player) = self
            .casual_battle
            .matches
            .get(&instance_id)
            .and_then(|match_state| match_state.player(role_id))
        else {
            return;
        };
        for row in data.table("BattleEventPointConfig").values() {
            if int(row, "_iType") != STREAK_TYPE
                || !row
                    .get("_kGameType")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|games| games.iter().any(|game| game.as_i64() == Some(28)))
            {
                continue;
            }
            let Some(threshold) = row
                .get("_kData")
                .and_then(serde_json::Value::as_array)
                .and_then(|values| values.first())
                .and_then(int_value)
            else {
                continue;
            };
            if threshold != i64::from(player.streak) {
                continue;
            }
            let mut notice = ro3_proto::romsg::SystemBoardCastMsgNtf {
                player_id: role_id,
                chat_id: int(row, "_iChatId").clamp(0, i64::from(i32::MAX)) as i32,
                ..Default::default()
            };
            notice.source = ro3_proto::romsg::MsgSource::System as i32;
            for (session, live) in &self.sessions {
                if live
                    .role
                    .as_ref()
                    .is_some_and(|live| live.instance_id == instance_id && !live.scene_loading)
                {
                    self.send_game(*session, 1022, &notice);
                }
            }
        }
    }

    async fn eject_casual_match(&mut self, instance_id: i64) {
        let Some(match_state) = self.casual_battle.matches.get(&instance_id) else {
            return;
        };
        let members = match_state
            .players
            .values()
            .filter(|player| !player.left)
            .map(|player| (player.session_id, player.role_id))
            .collect::<Vec<_>>();
        for (session_id, role_id) in members {
            let Some(raw) = self.roles.load_dungeon_state(role_id).await.ok().flatten() else {
                continue;
            };
            let Ok(state) = crate::dungeons::DungeonState::decode(&raw) else {
                continue;
            };
            let Some(position) = state.return_position else {
                continue;
            };
            self.cross_map_travel(
                session_id,
                position.scene,
                ro3_data::MapPoint {
                    x: position.x,
                    y: position.y,
                    z: position.z,
                    face: position.face,
                },
                0,
            );
        }
        self.casual_battle.matches.remove(&instance_id);
    }

    pub(crate) fn send_casual_profile_sync(&mut self, session_id: u64) {
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return;
        };
        let version = self.next_sync_version(session_id, PROFILE_SYNC);
        let Some(state) = self.timed_battle.get(&role_id) else {
            return;
        };
        let start = self
            .world_data
            .data()
            .table("PublicParamConfig")
            .get("RelaxGVGStartMMR")
            .and_then(int_value)
            .unwrap_or(1000)
            .clamp(0, i64::from(i32::MAX)) as i32;
        let profile = state.casual_profile(start, version);
        self.send_game(session_id, PROFILE_SYNC, &profile);
    }

    pub(crate) fn send_casual_phase_sync(&mut self, session_id: u64) {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        let mut daily = role.daily_activity.clone();
        let now = crate::now_secs() as i64;
        let windows = segments(
            self.world_data.data().as_ref(),
            now,
            self.config.utc_offset_seconds,
            self.config.server_open_time_secs as i64,
        );
        project_daily(&mut daily, &windows, now);
        let version = self.next_sync_version(session_id, crate::msg_id::DAILY_ACTIVITY_SYNC);
        self.send_game(
            session_id,
            crate::msg_id::DAILY_ACTIVITY_SYNC,
            &crate::progression::daily_increment(&daily, version),
        );
    }

    fn casual_admission(&self, session_id: u64) -> i32 {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return crate::ERROR_PARAMETER;
        };
        let data = self.world_data.data().as_ref();
        let level = data
            .row("DailyActivityConfig", i64::from(ACTIVITY_ID))
            .map(|row| int(row, "_iiLv"))
            .unwrap_or(0);
        if !self.timed_battle.contains_key(&role.row.id) {
            return crate::ERROR_PARAMETER;
        }
        if (role.row.level as i64) < level || !self.role_function_open(role, FUNCTION_ID) {
            return crate::ERROR_FEATURE_UNAVAILABLE;
        }
        if role.scene_loading
            || role.instance_id != 0
            || role.dead
            || self.casual_match(session_id).is_some()
            || self.casual_battle.groups.iter().any(|group| {
                group
                    .members
                    .iter()
                    .any(|(member, _)| *member == session_id)
            })
        {
            return crate::rift::ERROR_DUNGEON_BUSY;
        }
        0
    }

    pub(crate) async fn casual_battle_signup(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = CommonDailyActivityReq::decode(body).map_err(|_| "bad CommonDailyActivityReq")?;
        if !matches!(
            req.activity,
            Some(ro3_proto::romsg::common_daily_activity_req::Activity::CasualBattleSignUp(_))
        ) {
            // Other 43504 oneof branches belong to systems not present in this
            // shell; leave them unrouted rather than answering as Mock Battle.
            return Ok(());
        }
        let now = crate::now_secs() as i64;
        let window = current_window(
            self.world_data.data().as_ref(),
            now,
            self.config.utc_offset_seconds,
            self.config.server_open_time_secs as i64,
        );
        let mut error = if req.activity_id != ACTIVITY_ID {
            crate::ERROR_PARAMETER
        } else if window
            .as_ref()
            .is_none_or(|window| window.state != "Matching")
        {
            ERROR_ACTIVITY_PERIOD
        } else {
            self.casual_admission(session_id)
        };
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            self.send_game(
                session_id,
                SIGNUP,
                &CommonDailyActivityRes {
                    result: crate::ERROR_PARAMETER,
                    activity_id: req.activity_id,
                    request_id: req.request_id,
                    activity: Some(
                        ro3_proto::romsg::common_daily_activity_res::Activity::CasualBattleSignUp(
                            CasualBattleRes::default(),
                        ),
                    ),
                },
            );
            return Ok(());
        };
        let mut members = vec![(session_id, role.row.id)];
        if error == 0 {
            if let Some(party) = self.parties.team_of(role.row.id).cloned() {
                if party.leader != role.row.id {
                    error = crate::party::ERROR_NO_PERMISSION;
                } else {
                    for member in party
                        .members
                        .iter()
                        .filter(|member| member.guid != role.row.id)
                    {
                        let Some(member_session) = self.role_owner.get(&member.guid).copied()
                        else {
                            error = crate::party::ERROR_PLAYER_OFFLINE;
                            break;
                        };
                        error = self.casual_admission(member_session);
                        if error != 0 {
                            break;
                        }
                        let Some(member_role) = self
                            .sessions
                            .get(&member_session)
                            .and_then(|session| session.role.as_ref())
                        else {
                            error = crate::party::ERROR_PLAYER_OFFLINE;
                            break;
                        };
                        members.push((member_session, member_role.row.id));
                    }
                }
            }
        }
        if error == 0 {
            if let Some(window) = window.as_ref() {
                self.casual_battle.next_id = self.casual_battle.next_id.saturating_add(1);
                self.casual_battle.groups.push(Group {
                    id: self.casual_battle.next_id,
                    members: members.clone(),
                    window_start: window.start,
                });
            } else {
                error = crate::ERROR_UNKNOWN;
            }
        }
        self.send_game(
            session_id,
            SIGNUP,
            &CommonDailyActivityRes {
                result: error,
                activity_id: req.activity_id,
                request_id: req.request_id,
                activity: Some(
                    ro3_proto::romsg::common_daily_activity_res::Activity::CasualBattleSignUp(
                        CasualBattleRes::default(),
                    ),
                ),
            },
        );
        if error == 0 {
            let start = StartMatchResp {
                match_entry_id: ACTIVITY_ID,
                match_start_time: now,
                ..Default::default()
            };
            for (member, _) in members {
                self.send_game(member, crate::msg_id::DUNGEON_MATCH_START, &start);
            }
        }
        Ok(())
    }

    pub(crate) async fn cancel_casual_signup(
        &mut self,
        session_id: u64,
        _req: &CancelMatchReq,
    ) -> Result<(), String> {
        let role_id = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map_or(0, |role| role.row.id);
        let index = self.casual_battle.groups.iter().position(|group| {
            group
                .members
                .iter()
                .any(|(member, _)| *member == session_id)
        });
        let group = index.map(|index| self.casual_battle.groups.remove(index));
        self.send_game(
            session_id,
            crate::msg_id::DUNGEON_MATCH_CANCEL,
            &CancelMatchResp {
                match_entry_id: ACTIVITY_ID,
                cancel_player: role_id,
                ..Default::default()
            },
        );
        if let Some(group) = group {
            let reply = CancelMatchResp {
                match_entry_id: ACTIVITY_ID,
                cancel_player: role_id,
                ..Default::default()
            };
            for (member, _) in group
                .members
                .into_iter()
                .filter(|(member, _)| *member != session_id)
            {
                self.send_game(member, crate::msg_id::DUNGEON_MATCH_CANCEL, &reply);
            }
        }
        Ok(())
    }

    pub(crate) async fn tick_casual_battle(&mut self) {
        let now = crate::now_secs() as i64;
        let window = current_window(
            self.world_data.data().as_ref(),
            now,
            self.config.utc_offset_seconds,
            self.config.server_open_time_secs as i64,
        );
        let phase = window.as_ref().map_or_else(
            || "_close".to_owned(),
            |window| format!("{}/{}/{}", window.state, window.start, window.end),
        );
        if self.casual_battle.last_phase.as_ref() == Some(&phase) {
            Box::pin(self.tick_casual_runtime()).await;
            return;
        }
        self.casual_battle.last_phase = Some(phase);
        let sessions = self.sessions.keys().copied().collect::<Vec<_>>();
        for session_id in sessions {
            if self
                .sessions
                .get(&session_id)
                .is_some_and(|session| session.role.is_some())
            {
                self.send_casual_phase_sync(session_id);
            }
        }
        if let Some(start) = window
            .as_ref()
            .filter(|window| {
                window.state == "Battling" && self.casual_battle.formed_window != window.start
            })
            .map(|window| window.start)
        {
            self.casual_battle.formed_window = start;
            Box::pin(self.form_casual_matches(start)).await;
        } else if window
            .as_ref()
            .is_none_or(|window| window.state != "Matching" && window.state != "Battling")
        {
            let groups = std::mem::take(&mut self.casual_battle.groups);
            for group in groups {
                let notify = CancelMatchNotify {
                    match_entry_id: ACTIVITY_ID,
                    manual_cancel: true,
                };
                for (session_id, _) in group.members {
                    self.send_game(
                        session_id,
                        crate::msg_id::DUNGEON_MATCH_CANCEL_NOTIFY,
                        &notify,
                    );
                }
            }
        }
        Box::pin(self.tick_casual_runtime()).await;
    }

    async fn form_casual_matches(&mut self, window_start: i64) {
        let mut groups = std::mem::take(&mut self.casual_battle.groups);
        self.form_casual_round(window_start, &mut groups).await;
        self.casual_battle.groups = groups;
    }

    async fn form_casual_round(&mut self, window_start: i64, groups: &mut Vec<Group>) {
        if groups.len() <= 1 {
            return;
        }
        let (selected, mut queued, member_camps) = select_casual_round(groups);
        *groups = queued.clone();
        let camps = member_camps.clone();
        let mut members = selected
            .iter()
            .flat_map(|group| group.members.iter().copied())
            .collect::<Vec<_>>();
        members.sort_unstable_by_key(|(_, role)| *role);
        members.dedup_by_key(|(_, role)| *role);
        members.retain(|(session, role)| {
            self.sessions
                .get(session)
                .and_then(|session| session.role.as_ref())
                .is_some_and(|live| {
                    live.row.id == *role
                        && live.instance_id == 0
                        && !live.dead
                        && !live.scene_loading
                })
        });
        let present = members
            .iter()
            .map(|(_, role)| *role)
            .collect::<HashSet<_>>();
        if present
            .iter()
            .filter_map(|role| member_camps.get(role).copied())
            .collect::<HashSet<_>>()
            .len()
            < 2
        {
            let _ = members;
            queued.extend(selected);
            *groups = queued;
            return;
        }
        let Ok(instance_id) = self.roles.allocate_instance_id().await else {
            queued.extend(selected);
            *groups = queued;
            return;
        };
        self.next_instance_id = self.next_instance_id.max(instance_id);
        let now = crate::now_secs() as i64;
        let mut players = BTreeMap::new();
        for (session, role) in &members {
            let Some(live) = self
                .sessions
                .get(session)
                .and_then(|session| session.role.as_ref())
            else {
                continue;
            };
            let Some(&camp) = camps.get(role) else {
                continue;
            };
            players.insert(
                *role,
                Player {
                    session_id: *session,
                    role_id: *role,
                    name: live.row.name.clone(),
                    career: live.row.career,
                    camp,
                    ..Default::default()
                },
            );
        }
        self.casual_battle.matches.insert(
            instance_id,
            Match {
                instance_id,
                window_start,
                open: now,
                players,
                camp_score: BTreeMap::from([(1, 0), (2, 0)]),
                stage: 0,
                ..Default::default()
            },
        );
        let notify = CancelMatchNotify {
            match_entry_id: ACTIVITY_ID,
            manual_cancel: false,
        };
        for (session, _) in &members {
            self.send_game(
                *session,
                crate::msg_id::DUNGEON_MATCH_CANCEL_NOTIFY,
                &notify,
            );
        }
        if !self.persist_casual_return_points(&members).await {
            self.casual_battle.matches.remove(&instance_id);
            queued.extend(selected);
            for (session, _) in members {
                self.send_game(
                    session,
                    crate::msg_id::DUNGEON_MATCH_CANCEL_NOTIFY,
                    &CancelMatchNotify {
                        match_entry_id: ACTIVITY_ID,
                        manual_cancel: true,
                    },
                );
            }
            *groups = queued;
            return;
        }
        self.enter_casual_match(instance_id, members, member_camps)
            .await;
        *groups = queued;
    }

    async fn persist_casual_return_points(&self, members: &[(u64, i64)]) -> bool {
        let mut updates = Vec::new();
        for (_, role) in members {
            let Some(live) = self.sessions.values().find_map(|session| {
                session
                    .role
                    .as_ref()
                    .filter(|candidate| candidate.row.id == *role)
            }) else {
                return false;
            };
            let Ok(raw) = self.roles.load_dungeon_state(*role).await else {
                return false;
            };
            let Ok(mut current) = (match raw.as_deref() {
                Some(bytes) => crate::dungeons::DungeonState::decode(bytes),
                None => Ok(crate::dungeons::DungeonState::default()),
            }) else {
                return false;
            };
            current.return_position = Some(crate::dungeons::DungeonReturnPosition {
                scene: live.checkpoint.scene,
                x: live.checkpoint.pos[0],
                y: live.checkpoint.pos[1],
                z: live.checkpoint.pos[2],
                face: live.checkpoint.face,
            });
            let Ok(encoded) = current.encode() else {
                return false;
            };
            updates.push((*role, raw, encoded));
        }
        self.roles.save_dungeon_states(updates).await.is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn write(root: &std::path::Path, name: &str, value: serde_json::Value) {
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config").join(format!("{name}.json")),
            serde_json::to_vec(&value).unwrap(),
        )
        .unwrap();
    }

    async fn battle_fixture() -> (
        crate::LoopState,
        tokio::sync::mpsc::Receiver<ro3_net::Outbound>,
        crate::tests::TestRoot,
        i64,
        i64,
    ) {
        let (mut state, rx, cleanup) = crate::life_forge::tests::fixture().await;
        let root = cleanup.0.join("data");
        for (name, value) in [
            (
                "DailyActivityConfig",
                serde_json::json!({"3304":{"_iID":3304,"_iiLv":50,"_iFunction":5903,"_iTimeCtrlId":1084}}),
            ),
            (
                "TimeLimitConfig",
                serde_json::json!({"1":{"_iTimeLimitId":1084,"_iWeekStart":0,"_iWeekEnd":604799,"_strStateName":"Battling"}}),
            ),
            (
                "PublicParamConfig",
                serde_json::json!({"RelaxGVGStartMMR":1000,"RelaxGVGWinMMR":5,"RelaxGVGLoseMMR":-3}),
            ),
            (
                "BattleEventPointConfig",
                serde_json::json!({
                    "41003":{"_iID":41003,"_iType":2,"_iGameType":[28],"_kData":[41003],"_kScore":[2,20]},
                    "41006":{"_iID":41006,"_iType":2,"_iGameType":[28],"_kData":[41006],"_kScore":[4,20]},
                    "41019":{"_iID":41019,"_iType":2,"_iGameType":[28],"_kData":[41019],"_kScore":[2,6]}
                }),
            ),
            (
                "DropPoolConfig",
                serde_json::json!({"85201":{"_iDropGroup_1":[1,1000000,1,1]}}),
            ),
            (
                "DropGroupConfig",
                serde_json::json!({"1":[{"_iWeights":1,"_kDropItem":501,"_iMinNumber":1,"_iMaxNumber":1}]}),
            ),
            (
                "NPCConfig",
                serde_json::json!({
                    "16300001":{"_iID":16300001,"_iNPCType":1,"_iNpcTag":[16300001]},
                    "16300002":{"_iID":16300002,"_iNPCType":1,"_iNpcTag":[16300001]},
                    "16300003":{"_iID":16300003,"_iNPCType":1,"_iNpcTag":[16300001]},
                    "16300004":{"_iID":16300004,"_iNPCType":1,"_iNpcTag":[16300001]},
                    "16300009":{"_iID":16300009,"_iNPCType":1,"_iNpcTag":[16300003]},
                    "16300010":{"_iID":16300010,"_iNPCType":1,"_iNpcTag":[16300003]},
                    "16300011":{"_iID":16300011,"_iNPCType":1,"_iNpcTag":[16300003]},
                    "16300006":{"_iID":16300006,"_iNPCType":1,"_iNpcTag":[16300002]},
                    "16300007":{"_iID":16300007,"_iNPCType":1,"_iNpcTag":[16300001],"_iInteractID":[1630000701]},
                    "16300012":{"_iID":16300012,"_iNPCType":1,"_iNpcTag":[16300001],"_iInteractID":[1630001201]}
                    ,"16300008":{"_iID":16300008,"_iNPCType":2,"_iNPCSubType":103,"_iSubTypeValue":16300008,"_iAttribute":1,"_iAttributeVariated":115,"_iLevel":50,"_iSpeed":500,"_iCamp":1,"_iInteractID":[1630000801,4900025],"_iInteractDistance":3,"_iPrefabRadius":300,"_kBornEventBuff":[[4906801,-1,1,10000],[4900701,-1,1,10000]],"_kName":[]}
                }),
            ),
            (
                "SkillConfig",
                serde_json::json!({
                    "600101":{"_iID":600101,"_iBasicType":1,"_iIsNormalAtk":1,"_iDmgType":1,"_iRangeType":1,"_iRelease":1,"_iDistanceMax":300,"_iSkillID":600101,"_kDamageParam1":[100],"_iCD":1500},
                    "16303001":{"_iID":16303001,"_iBasicType":1,"_iDmgType":1,"_iRangeType":2,"_iRelease":2,"_kSkillCategory":[16300101],"_kScriptLogic":"GVG_Relax_BUFF_1","_kIcon":"icon_skill_gvgrelax_blaze","_kDamageParam1":[10000]},
                    "16303501":{"_iID":16303501,"_iBasicType":1,"_iDmgType":1,"_iRangeType":2,"_iRelease":2,"_kSkillCategory":[16300101],"_kScriptLogic":"GVG_Relax_BUFF_2","_kIcon":"icon_skill_gvgrelax_tornado","_kDamageParam1":[10000]},
                    "16304001":{"_iID":16304001,"_iBasicType":1,"_iDmgType":3,"_iRangeType":2,"_iRelease":2,"_kSkillCategory":[16300101],"_kScriptLogic":"GVG_Relax_BUFF_3","_kIcon":"icon_skill_gvgrelax_heal","_kDamageParam1":[10000]},
                    "16305501":{"_iID":16305501,"_iBasicType":1,"_iDmgType":0,"_iRangeType":1,"_iRelease":1,"_kSkillCategory":[16300101],"_kScriptLogic":"GVG_Relax_Summon","_kIcon":"icon_buff_common_transferrobot.png","_iScriptShow":163030},
                    "16304501":{"_iID":16304501,"_iBasicType":1,"_iDmgType":1,"_iRangeType":2,"_iRelease":2,"_kSkillCategory":[16300101],"_kScriptLogic":"GVG_Relax_BUFF_4","_kIcon":"icon_skill_gvgrelax_defend","_kDamageParam1":[10000]},
                    "16300601":{"_iID":16300601,"_iBasicType":1,"_iDmgType":1,"_iRangeType":2,"_iRelease":2,"_iDistanceMax":500,"_kDamageParam1":[10000]},
                    "16300501":{"_iID":16300501,"_iBasicType":1,"_iDmgType":1,"_iRangeType":2,"_iRelease":2,"_iDistanceMax":500,"_kDamageParam1":[10000]},
                    "16300701":{"_iID":16300701,"_iBasicType":1,"_iDmgType":3,"_iRangeType":2,"_iRelease":2,"_iDistanceMax":800,"_kDamageParam1":[10000]}
                    ,"16301001":{"_iID":16301001,"_iBasicType":1,"_iDmgType":1,"_iRangeType":2,"_iRelease":2,"_iDistanceMax":1000,"_iTargetMax":15,"_kDamageParam1":[240000],"_iActionTime":2100,"_iCD":2100}
                }),
            ),
            (
                "BuffConfig",
                serde_json::json!({
                    "16300001":{"_iID":16300001,"_iBuffID":16300001,"_iTime":600000,"_kIcon":"icon_buff_gvgrelax_hold"},
                    "16303101":{"_iID":16303101,"_iBuffID":16303101,"_iTime":60000,"_kIcon":"icon_buff_gvgrelax_blaze"},
                    "16303201":{"_iID":16303201,"_iBuffID":16303201,"_iTime":60000,"_kIcon":"icon_buff_gvgrelax_tornado"},
                    "16303301":{"_iID":16303301,"_iBuffID":16303301,"_iTime":60000,"_kIcon":"icon_buff_gvgrelax_heal"},
                    "16303401":{"_iID":16303401,"_iBuffID":16303401,"_iTime":60000,"_kIcon":"icon_buff_gvgrelax_defend"},
                    "902701":{"_iID":902701,"_iBuffID":902701,"_iTime":4000},
                    "4900901":{"_iID":4900901,"_iBuffID":4900901,"_iTime":1500}
                    ,"4906801":{"_iID":4906801,"_iBuffID":4906801,"_iTime":-1}
                    ,"4900701":{"_iID":4900701,"_iBuffID":4900701,"_iTime":-1}
                }),
            ),
            (
                "AttriMonsterConfig",
                serde_json::json!({"1":{"_iAttribute":1,"_kAttri":[101,100000,102,10000,103,100,104,100,105,10,106,10,109,100,110,100,111,0,112,0,113,500]}}),
            ),
            (
                "VehicleConfig",
                serde_json::json!({"16300008":{"_iID":16300008,"_kSeats":[16300008,16300009]}}),
            ),
            (
                "VehicleSeatConfig",
                serde_json::json!({"16300008":{"_iID":16300008,"_iType":0,"_iChange3C":10,"_iExitNpcAction":4900025,"_kGameplayBtnId":[43,44,45,46,47,48],"_kMainSkills":[16301001,16301101,16301201,16301301,16301501,16301401,16301601,16301701]},"16300009":{"_iID":16300009,"_iType":0,"_iChange3C":10,"_iExitNpcAction":4900025,"_kGameplayBtnId":[43,44,45,46,47,48],"_kMainSkills":[16301001,16301101,16301201,16301301,16301501,16301401,16301601,16301701]}}),
            ),
            (
                "NPCInteractConfig",
                serde_json::json!({"1630000801":{"_iInterID":1630000801,"_iStatusID":3,"_iStatusLocation":1,"_iNPCCondition":7100044}}),
            ),
            (
                "GameplayStatusConfig",
                serde_json::json!({"3":{"_iStatusID":3,"_iStatusType":3}}),
            ),
            (
                "GameplayStatusButtonConfig",
                serde_json::json!({
                    "43":{"_iButtonFuncType":0,"_kAction":[[5004,0]],"_iSkill":0},
                    "44":{"_iButtonFuncType":1,"_kAction":[[5001,16301001]],"_iSkill":16301001},
                    "45":{"_iButtonFuncType":2,"_kAction":[[5002,16301101]],"_iSkill":16301101},
                    "46":{"_iButtonFuncType":0,"_kAction":[[5003,0]],"_iSkill":0},
                    "47":{"_iButtonFuncType":0,"_kAction":[[5005,0]],"_iSkill":0},
                    "48":{"_iButtonFuncType":0,"_kAction":[[5006,0]],"_iSkill":0}
                }),
            ),
        ] {
            write(&root, name, value);
        }
        let data = Arc::new(GameData::load(&root));
        state.world_data = Arc::new(crate::WorldData::new(data));
        state.config.server_open_time_secs = 0;
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        state.load_timed_battle_for_role(role_id).await.unwrap();
        let mut peer = state.sessions[&1].clone();
        peer.id = 2;
        let peer_id = role_id + 1;
        let peer_role = peer.role.as_mut().unwrap();
        peer_role.row.id = peer_id;
        peer_role.checkpoint.id = peer_id;
        peer_role.row.level = 50;
        peer_role.row.name = "Peer".into();
        peer_role.dead = false;
        peer_role.scene_loading = false;
        peer_role.instance_id = 0;
        state.sessions.insert(2, peer);
        state.role_owner.insert(peer_id, 2);
        state.live_transports.insert(2);
        state.timed_battle.insert(peer_id, State::default());
        let account = format!("casual-test-{}", std::process::id());
        let created = state
            .roles
            .create(ro3_db::NewRole {
                account: &account,
                area: 0,
                name: "CasualPeer",
                sex: 1,
                career: 1000,
                hair: 0,
                spawn: ro3_db::Spawn::default(),
            })
            .await
            .unwrap();
        let peer_id = created.id;
        state
            .sessions
            .get_mut(&2)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .row
            .id = peer_id;
        state
            .sessions
            .get_mut(&2)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .checkpoint
            .id = peer_id;
        state.role_owner.insert(peer_id, 2);
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .row
            .level = 50;
        (state, rx, cleanup, role_id, peer_id)
    }

    fn add_match(state: &mut crate::LoopState, ids: [i64; 2]) -> i64 {
        let now = crate::now_secs() as i64;
        state.casual_battle.next_id += 1;
        let instance = 800000 + state.casual_battle.next_id;
        let mut players = BTreeMap::new();
        for (index, role) in ids.into_iter().enumerate() {
            let session = state.role_owner[&role];
            let (name, career) = {
                let live = state
                    .sessions
                    .get_mut(&session)
                    .unwrap()
                    .role
                    .as_mut()
                    .unwrap();
                live.instance_id = instance;
                live.scene = SCENE;
                (live.row.name.clone(), live.row.career)
            };
            players.insert(
                role,
                Player {
                    session_id: session,
                    role_id: role,
                    name,
                    career,
                    camp: (index + 1) as i32,
                    ..Default::default()
                },
            );
        }
        state.casual_battle.matches.insert(
            instance,
            Match {
                instance_id: instance,
                open: now,
                stage: 1,
                players,
                ..Default::default()
            },
        );
        instance
    }

    async fn arena_fixture() -> (
        crate::LoopState,
        tokio::sync::mpsc::Receiver<ro3_net::Outbound>,
        crate::tests::TestRoot,
        i64,
        i64,
    ) {
        let (mut state, rx, cleanup, hero, peer) = battle_fixture().await;
        let root = cleanup.0.join("data");
        write(
            &root,
            "MapConfig",
            serde_json::json!({format!("{SCENE}"):{"_iID":SCENE,"_kResSceneEditorName":"casual","_iGamePlayType":28}}),
        );
        std::fs::create_dir_all(root.join("sceneeditor")).unwrap();
        std::fs::write(
            root.join("sceneeditor/casual.json"),
            serde_json::to_vec(&serde_json::json!({
                "m_kAirWalls": {
                    "35": {"wallPoints": [{"x": 2.5, "z": 0.5}, {"x": 2.5, "z": 1.5}]},
                    "36": {"wallPoints": [{"x": 7.5, "z": 0.5}, {"x": 7.5, "z": 1.5}]}
                },
                "m_kAllPoints": {
                    "1": {"position": {"x": 0.5, "y": 0.0, "z": 0.5}, "direction": 0},
                    "2": {"position": {"x": 5.5, "y": 0.0, "z": 0.5}, "direction": 0},
                    "3": {"position": {"x": 8.5, "y": 0.0, "z": 0.5}, "direction": 0},
                    "4": {"position": {"x": 0.5, "y": 0.0, "z": 4.5}, "direction": 0},
                    "5": {"position": {"x": 5.5, "y": 0.0, "z": 4.5}, "direction": 0},
                    "6": {"position": {"x": 8.5, "y": 0.0, "z": 4.5}, "direction": 0},
                    "23": {"position": {"x": 0.5, "y": 0.0, "z": 0.5}, "direction": 0},
                    "34": {"position": {"x": 8.5, "y": 0.0, "z": 0.5}, "direction": 0},
                    "101": {"position": {"x": 5.5, "y": 0.0, "z": 0.5}, "direction": 0},
                    "201": {"position": {"x": 5.5, "y": 0.0, "z": 4.5}, "direction": 0},
                    "301": {"position": {"x": 8.5, "y": 0.0, "z": 4.5}, "direction": 0}
                },
                "m_kGroups": {
                    "24": {"Id": 24, "itemIdList": [1]},
                    "41": {"Id": 41, "itemIdList": [2]},
                    "44": {"Id": 44, "itemIdList": [3]},
                    "55": {"Id": 55, "itemIdList": [4]},
                    "65": {"Id": 65, "itemIdList": [5]},
                    "76": {"Id": 76, "itemIdList": [6]},
                    "79": {"Id": 79, "itemIdList": [6]},
                    "78": {"Id": 78, "itemIdList": [101]},
                    "80": {"Id": 80, "itemIdList": [201]},
                    "103": {"Id": 103, "itemIdList": [1, 2, 3, 4]},
                    "109": {"Id": 109, "itemIdList": []},
                    "117": {"Id": 117, "itemIdList": []},
                    "123": {"Id": 123, "itemIdList": []},
                    "131": {"Id": 131, "itemIdList": [301]},
                    "144": {"Id": 144, "itemIdList": [5]}
                }
            }))
            .unwrap(),
        )
        .unwrap();
        let data = Arc::new(GameData::load(&root));
        state.world_data = Arc::new(crate::WorldData::new(data));
        state.monster_templates.clear();
        state.world_data.map(SCENE);
        (state, rx, cleanup, hero, peer)
    }

    fn prepare_combat(state: &mut crate::LoopState, roles: [i64; 2]) {
        for role in roles {
            let session = state.role_owner[&role];
            let live = state
                .sessions
                .get_mut(&session)
                .unwrap()
                .role
                .as_mut()
                .unwrap();
            live.pos = [0.0; 3];
            live.hp = 100_000;
            live.sp = 100_000;
            live.dead = false;
            live.scene_loading = false;
            live.properties.clear();
            live.properties.extend([
                crate::AoIProperty {
                    idx: crate::attr::HP as i64,
                    data: 100_000,
                    base_data: 100_000,
                },
                crate::AoIProperty {
                    idx: crate::attr::MAX_HP as i64,
                    data: 100_000,
                    base_data: 100_000,
                },
                crate::AoIProperty {
                    idx: crate::attr::SP as i64,
                    data: 100_000,
                    base_data: 100_000,
                },
                crate::AoIProperty {
                    idx: crate::attr::MAX_SP as i64,
                    data: 100_000,
                    base_data: 100_000,
                },
            ]);
            for (attribute, value) in [
                (crate::attr::ATK, 5000),
                (crate::attr::MATK, 5000),
                (crate::attr::HIT, 5000),
                (crate::attr::DEF, 0),
                (crate::attr::MDEF, 0),
                (crate::attr::FLEE, 0),
            ] {
                crate::set_or_add_property(&mut live.properties, attribute, value);
            }
        }
    }

    #[test]
    fn balancing_keeps_parties_whole_and_caps_camps_at_forty() {
        let groups = (1..=17)
            .map(|id| Group {
                id,
                members: (0..5_u64)
                    .map(|member| (id as u64 * 10 + member, id * 100 + member as i64))
                    .collect::<Vec<_>>(),
                window_start: 1,
            })
            .collect::<Vec<_>>();
        let (left, right) = balance_groups(groups);
        assert_eq!(
            left.iter().map(|group| group.members.len()).sum::<usize>(),
            40
        );
        assert_eq!(
            right.iter().map(|group| group.members.len()).sum::<usize>(),
            40
        );
        assert!(left
            .iter()
            .chain(&right)
            .all(|group| group.members.len() == 5));
    }

    #[test]
    fn matching_forms_multiple_rounds_and_keeps_whole_parties_queued() {
        let groups = (1..=17)
            .map(|id| Group {
                id,
                members: (0..5_u64)
                    .map(|member| (id as u64 * 10 + member, id * 100 + member as i64))
                    .collect::<Vec<_>>(),
                window_start: 1,
            })
            .collect::<Vec<_>>();
        let (first, mut queued, camps) = select_casual_round(&groups);
        assert_eq!(
            first.iter().map(|group| group.members.len()).sum::<usize>(),
            80
        );
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].members.len(), 5);
        assert_eq!(camps.len(), 80);
        assert!(queued[0]
            .members
            .iter()
            .all(|(_, role)| !camps.contains_key(role)));
        queued.push(Group {
            id: 100,
            members: vec![(999, 999_999)],
            window_start: 1,
        });
        let (second, remaining, _) = select_casual_round(&queued);
        assert_eq!(second.len(), 2);
        assert_eq!(
            second
                .iter()
                .map(|group| group.members.len())
                .sum::<usize>(),
            6
        );
        assert!(remaining.is_empty());
    }

    #[tokio::test]
    async fn supplies_are_picked_up_once_and_spent_on_cast() {
        let (mut state, mut rx, _cleanup, hero, peer) = arena_fixture().await;
        let instance = add_match(&mut state, [hero, peer]);
        prepare_combat(&mut state, [hero, peer]);
        let point = *state.world_data.map(SCENE).points.get(&101).unwrap();
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [point.x, point.y, point.z];
        state.casual_spawn_supply(instance, EDGE_BUFF_GROUPS[0], 101, point, SUPPLIES);
        let uid = *state.casual_battle.matches[&instance]
            .arena
            .supplies
            .keys()
            .next()
            .unwrap();
        let request = ro3_proto::romsg::NpcInteractionReq {
            npc_uid: uid,
            interaction_id: 1630000701,
            ..Default::default()
        };
        assert!(state.casual_supply_interact(1, &request.encode_to_vec()));
        let pickup = crate::tests::chat_outputs(&mut rx);
        assert!(
            pickup
                .iter()
                .any(|(id, body)| *id == crate::msg_id::NPC_INTERACTION
                    && ro3_proto::romsg::NpcInteractionRsp::decode(body.as_slice())
                        .is_ok_and(|reply| reply.result == 0)),
            "pickup refused: {pickup:?}"
        );
        assert!(state
            .casual_supply_pool(SUPPLIES)
            .is_some_and(|pool| !pool.is_empty()));
        let skill = state.casual_battle.matches[&instance]
            .player(hero)
            .unwrap()
            .battlefield;
        assert!(skill > 0 && skill != SUMMON_MADOGEAR);
        assert!(!state.casual_battle.matches[&instance]
            .arena
            .supplies
            .contains_key(&uid));
        assert_eq!(
            state.casual_battle.matches[&instance].arena.refills.len(),
            1
        );
        assert!(state.sessions[&1]
            .role
            .as_ref()
            .unwrap()
            .buffs
            .iter()
            .any(|buff| buff.config_id == HOLD_BUFF));
        assert!(state.casual_supply_interact(1, &request.encode_to_vec()));
        assert!(crate::tests::chat_outputs(&mut rx)
            .iter()
            .any(|(id, body)| {
                *id == crate::msg_id::NPC_INTERACTION
                    && ro3_proto::romsg::NpcInteractionRsp::decode(body.as_slice())
                        .is_ok_and(|reply| reply.result == crate::npc::ERROR_NPC_MISSING)
            }));
        assert!(state.casual_battlefield_landed(1, skill));
        assert_eq!(
            state.casual_battle.matches[&instance]
                .player(hero)
                .unwrap()
                .battlefield,
            0
        );
        assert!(!state.sessions[&1]
            .role
            .as_ref()
            .unwrap()
            .buffs
            .iter()
            .any(|buff| buff.config_id == HOLD_BUFF));
        assert!(!state.casual_battlefield_landed(1, skill));
    }

    #[tokio::test]
    async fn supply_pulses_damage_enemies_heal_allies_and_stop_on_death() {
        let (mut state, _rx, _cleanup, hero, peer) = arena_fixture().await;
        let instance = add_match(&mut state, [hero, peer]);
        prepare_combat(&mut state, [hero, peer]);
        state
            .casual_battle
            .matches
            .get_mut(&instance)
            .unwrap()
            .player_mut(hero)
            .unwrap()
            .battlefield = 16303501;
        assert!(state.casual_battlefield_landed(1, 16303501));
        assert!(state.casual_battle.matches[&instance]
            .supply_effects
            .contains_key(&hero));
        state.casual_tick_supply_effects(crate::now_ms());
        assert!(
            state.casual_battle.matches[&instance]
                .player(peer)
                .unwrap()
                .damage_taken
                > 0
        );
        assert!(state.sessions[&2]
            .role
            .as_ref()
            .unwrap()
            .buffs
            .iter()
            .any(|buff| buff.config_id == 4900901));
        state
            .casual_battle
            .matches
            .get_mut(&instance)
            .unwrap()
            .player_mut(peer)
            .unwrap()
            .battlefield = 16304001;
        assert!(state.casual_battlefield_landed(2, 16304001));
        for session in [1, 2] {
            let live = state
                .sessions
                .get_mut(&session)
                .unwrap()
                .role
                .as_mut()
                .unwrap();
            live.hp = if session == 2 { 50_000 } else { 100_000 };
            crate::set_or_add_property(&mut live.properties, crate::attr::HP, live.hp);
            crate::set_or_add_property(&mut live.properties, crate::attr::MAX_HP, 100_000);
            crate::set_or_add_property(&mut live.properties, crate::attr::ATK, 5000);
            crate::set_or_add_property(&mut live.properties, crate::attr::MATK, 5000);
        }
        state
            .sessions
            .get_mut(&2)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .hp = 50_000;
        crate::set_property(
            &mut state
                .sessions
                .get_mut(&2)
                .unwrap()
                .role
                .as_mut()
                .unwrap()
                .properties,
            crate::attr::HP,
            50_000,
        );
        state.casual_tick_supply_effects(crate::now_ms());
        assert!(
            state.casual_battle.matches[&instance]
                .player(peer)
                .unwrap()
                .healing
                > 0
        );
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .dead = true;
        state.casual_player_died(1);
        assert!(!state.casual_battle.matches[&instance]
            .supply_effects
            .contains_key(&hero));
        assert_eq!(
            state.casual_battle.matches[&instance]
                .player(hero)
                .unwrap()
                .battlefield,
            0
        );
    }

    #[tokio::test]
    async fn arena_clock_spawns_each_phase_once_and_blocks_prepare_walls() {
        let (mut state, mut rx, _cleanup, hero, peer) = arena_fixture().await;
        let instance = add_match(&mut state, [hero, peer]);
        let now = crate::now_secs() as i64;
        state
            .casual_battle
            .matches
            .get_mut(&instance)
            .unwrap()
            .stage = 0;
        state.casual_battle.matches.get_mut(&instance).unwrap().open = now;
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [0.5, 0.0, 0.5];
        assert!(state.casual_prepare_wall_crossed(1, [4.0, 0.0, 0.5]));
        assert!(!state.casual_prepare_wall_crossed(1, [1.0, 0.0, 0.5]));
        state
            .casual_battle
            .matches
            .get_mut(&instance)
            .unwrap()
            .stage = 1;
        state.casual_arena_tick(instance, now + PREPARE_SECONDS + 1);
        assert_eq!(
            state.casual_battle.matches[&instance].arena.monsters.len(),
            5
        );
        state.casual_arena_tick(instance, now + PREPARE_SECONDS + OUTER_AT);
        assert!(state.casual_battle.matches[&instance]
            .arena
            .supplies
            .values()
            .any(|actor| actor.npc() == LARGE_SUPPLIES));
        let outer_count = state.casual_battle.matches[&instance].arena.supplies.len();
        state.casual_arena_tick(instance, now + PREPARE_SECONDS + OUTER_AT);
        assert_eq!(
            state.casual_battle.matches[&instance].arena.supplies.len(),
            outer_count
        );
        state.casual_arena_tick(instance, now + PREPARE_SECONDS + CENTRAL_AT);
        assert_eq!(
            state.casual_battle.matches[&instance].arena.monsters.len(),
            7
        );
        assert_eq!(state.casual_battle.matches[&instance].arena.objective, 3);
        state.casual_arena_tick(instance, now + PREPARE_SECONDS + BOSS_AT);
        assert!(state.casual_battle.matches[&instance].arena.boss.is_some());
        assert_eq!(state.casual_battle.matches[&instance].arena.objective, 1);
        state.casual_arena_tick(instance, now + PREPARE_SECONDS + MAIN_SECONDS - 10);
        assert_eq!(state.casual_battle.matches[&instance].arena.objective, 5);
        let chats = crate::tests::chat_outputs(&mut rx);
        for chat in [
            5703,
            OUTER_SOON_CHAT,
            OUTER_CHAT,
            CENTRAL_SOON_CHAT,
            CENTRAL_CHAT,
            BOSS_SOON_CHAT,
            DEATHMATCH_SOON_CHAT,
        ] {
            assert!(
                chats.iter().any(|(id, body)| *id == 1022
                    && ro3_proto::romsg::SystemBoardCastMsgNtf::decode(body.as_slice())
                        .is_ok_and(|notice| notice.chat_id == chat)),
                "missing chat {chat}"
            );
        }
        state
            .casual_battle
            .matches
            .get_mut(&instance)
            .unwrap()
            .stage = 2;
        assert!(!state.casual_prepare_wall_crossed(1, [4.0, 0.0, 0.5]));
    }

    #[tokio::test]
    async fn madogear_large_supply_boards_moves_and_destroys_with_its_rider() {
        let (mut state, mut rx, _cleanup, hero, peer) = arena_fixture().await;
        let instance = add_match(&mut state, [hero, peer]);
        prepare_combat(&mut state, [hero, peer]);
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [0.5, 0.0, 0.5];
        state
            .sessions
            .get_mut(&2)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [8.5, 0.0, 0.5];
        let point = *state.world_data.map(SCENE).points.get(&101).unwrap();
        state.casual_spawn_supply(instance, EDGE_HIGH_GROUP, 101, point, LARGE_SUPPLIES);
        let supply_uid = *state.casual_battle.matches[&instance]
            .arena
            .supplies
            .keys()
            .next()
            .unwrap();
        assert!(state.casual_supply_interact(
            1,
            &NpcInteractionReq {
                npc_uid: supply_uid,
                interaction_id: 1630001201,
                ..Default::default()
            }
            .encode_to_vec()
        ));
        let held = state.casual_battle.matches[&instance]
            .player(hero)
            .unwrap()
            .battlefield;
        assert_eq!(held, SUMMON_MADOGEAR);
        assert!(state.casual_battlefield_landed(1, held));
        let unit = state.casual_battle.matches[&instance]
            .arena
            .madogears
            .values()
            .next()
            .unwrap()
            .clone();
        assert_eq!(unit.camp, 1);
        assert_eq!(unit.seats, vec![None, None]);
        state.scenes.entry(SCENE).or_default().extend([1, 2]);
        state
            .aoi
            .entry(2)
            .or_default()
            .insert(crate::aoi::Entity::Npc(unit.uid));
        assert!(state.casual_madogear_target(2, unit.uid));
        assert!(!state.casual_madogear_target(1, unit.uid));
        assert!(state.casual_madogear_skills(1).is_empty());
        let board = NpcInteractionReq {
            npc_uid: unit.uid,
            interaction_id: MADOGEAR_INTERACT as i32,
            ..Default::default()
        };
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = unit.pos;
        assert!(state
            .casual_madogear_interact_req_ready(1, &board.encode_to_vec())
            .await
            .unwrap());
        assert_eq!(
            state.casual_battle.matches[&instance].arena.madogears[&unit.uid].seats,
            vec![Some(hero), None]
        );
        assert_eq!(state.casual_madogear_rider(1).unwrap().seat, 0);
        assert!(state.casual_madogear_skills(1).contains(&16301001));
        let face = SyncVehicleReq {
            face: 135.0,
            ..Default::default()
        };
        assert!(state.casual_madogear_sync_face(1, &face.encode_to_vec()));
        assert_eq!(
            state.casual_battle.matches[&instance].arena.madogears[&unit.uid].face,
            135.0
        );
        let outputs = crate::tests::chat_outputs(&mut rx);
        assert!(outputs
            .iter()
            .any(|(id, body)| *id == crate::msg_id::ENTITY_FACE_TO_ALL
                && ro3_proto::romsg::EntityFaceToAll::decode(body.as_slice()).is_ok_and(
                    |notice| { notice.entity_id == unit.uid as u64 && notice.face == 135.0 }
                )));
        assert!(state.casual_madogear_change_seat(
            1,
            &ChangeVehicleSeatReq {
                seat_idx: 0,
                ..Default::default()
            }
            .encode_to_vec()
        ));
        assert_eq!(state.casual_madogear_rider(1).unwrap().seat, 0);
        state.casual_madogear_seen(1);
        let outputs = crate::tests::chat_outputs(&mut rx);
        assert!(outputs.iter().any(|(id, body)| *id
            == crate::war_projectiles::MSG_INTERACT_CHANGE_NTF
            && InteractChangeNtf::decode(body.as_slice()).is_ok_and(|notice| {
                notice.data_info.as_ref().is_some_and(|info| {
                    info.active_obj_id == unit.uid
                        && info.interact_config_id == MADOGEAR_INTERACT as i32
                })
            })));
        let moved = crate::WalkReq {
            pos: Some(ro3_proto::romsg::Vec3 {
                x: unit.pos[0] + 1.0,
                y: unit.pos[1],
                z: unit.pos[2],
            }),
            face: 90.0,
            ..Default::default()
        };
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .control
            .forbid_move = false;
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .allowance
            .carry = None;
        state.config.walk_check = crate::walk::WalkCheck::Off;
        state.walk(1, &moved.encode_to_vec());
        let moved_unit = state.casual_battle.matches[&instance].arena.madogears[&unit.uid].clone();
        assert_eq!(state.casual_madogear_rider(1).unwrap().seat, 0);
        assert!((moved_unit.pos[0] - unit.pos[0] - 1.0).abs() < 0.001);
        assert_eq!(moved_unit.face, 90.0);
        state.casual_madogear_carry(1, &moved_unit, 0, true);
        let outputs = crate::tests::chat_outputs(&mut rx);
        assert!(outputs.iter().any(|(id, body)| *id == 31081
            && ro3_proto::romsg::MovementChangeNtf::decode(body.as_slice())
                .is_ok_and(|notice| notice.uid == unit.uid)));
        assert!(outputs.iter().any(|(id, body)| *id == 31036
            && AoIInfoTotal::decode(body.as_slice()).is_ok_and(|info| info.aoi_data.iter().any(
                |entry| entry.entity_uuid == hero as u64
                    && entry
                        .carry_info
                        .as_ref()
                        .and_then(|carry| carry.be_carried.as_ref())
                        .is_some_and(|carry| carry.id == unit.uid as u64)
            ))));
        assert!(state.casual_madogear_action(
            1,
            &UseInteractActionReq {
                button_id: 44,
                ..Default::default()
            }
            .encode_to_vec()
        ));
        assert!(state.casual_madogear_rider(1).is_some());
        assert!(state.casual_madogear_action(
            1,
            &UseInteractActionReq {
                button_id: 43,
                ..Default::default()
            }
            .encode_to_vec()
        ));
        assert!(state.casual_madogear_rider(1).is_none());
        let outputs = crate::tests::chat_outputs(&mut rx);
        assert!(outputs.iter().any(|(id, body)| *id
            == crate::war_vehicles::MSG_USE_INTERACT_ACTION
            && UseInteractActionRes::decode(body.as_slice())
                .is_ok_and(|response| response.result == 0)));
        assert!(outputs.iter().any(|(id, body)| *id == 31036
            && AoIInfoTotal::decode(body.as_slice()).is_ok_and(|info| info.aoi_data.iter().any(
                |entry| entry.entity_uuid == hero as u64
                    && entry
                        .carry_info
                        .as_ref()
                        .is_some_and(|carry| carry.be_carried.is_none())
            ))));
        assert!(state
            .casual_madogear_interact_req_ready(1, &board.encode_to_vec())
            .await
            .unwrap());
        assert!(state.casual_madogear_damage(2, unit.uid, i64::MAX).await);
        assert!(!state.casual_battle.matches[&instance]
            .arena
            .madogears
            .contains_key(&unit.uid));
        assert!(state.casual_madogear_rider(1).is_none());
        let outputs = crate::tests::chat_outputs(&mut rx);
        assert!(outputs.iter().any(|(id, body)| *id
            == crate::war_projectiles::MSG_INTERACT_CHANGE_NTF
            && InteractChangeNtf::decode(body.as_slice()).is_ok_and(|notice| notice.interrupt
                && notice.data_info.is_some_and(
                    |info| info.e_type == ro3_proto::romsg::interact_info::EState::Idle as i32
                ))));
        assert!(state.casual_battle.matches[&instance]
            .arena
            .madogears
            .is_empty());
    }

    #[tokio::test]
    async fn prepare_wall_bypass_returns_player_to_camp_start() {
        let (mut state, mut rx, _cleanup, hero, _peer) = arena_fixture().await;
        let instance = add_match(&mut state, [hero, _peer]);
        state
            .casual_battle
            .matches
            .get_mut(&instance)
            .unwrap()
            .stage = 0;
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [4.0, 0.0, 0.5];
        state.tick_casual_runtime().await;
        assert_eq!(
            state.sessions[&1].role.as_ref().unwrap().pos,
            [0.5, 0.0, 0.5]
        );
        let outputs = crate::tests::chat_outputs(&mut rx);
        assert!(outputs
            .iter()
            .any(|(id, body)| *id == crate::msg_id::MOVEMENT_CHANGE
                && ro3_proto::romsg::MovementChangeNtf::decode(body.as_slice())
                    .is_ok_and(|notice| notice.trans_type
                        == MovementTransitionType::MoveTransForceTeleport as i32)));
    }

    #[tokio::test]
    async fn arena_stages_scores_reports_and_atomically_settles_once() {
        let (mut state, mut rx, _cleanup, hero, peer) = battle_fixture().await;
        let instance = add_match(&mut state, [hero, peer]);
        state.casual_award(instance, 1, 20, 20);
        state.casual_player_killed(1, 2);
        state.casual_hit_by(2, hero, 10);
        state.casual_healing(2, peer, 12);
        assert_eq!(state.casual_battle.matches[&instance].camp_score[&1], 40);
        assert_eq!(
            state.casual_battle.matches[&instance]
                .player(hero)
                .unwrap()
                .kills,
            1
        );
        assert_eq!(
            state.casual_battle.matches[&instance]
                .player(hero)
                .unwrap()
                .damage_taken,
            10
        );
        assert_eq!(
            state.casual_battle.matches[&instance]
                .player(peer)
                .unwrap()
                .healing,
            12
        );
        state.request_casual_end(instance);
        Box::pin(state.tick_casual_runtime()).await;
        assert!(state.casual_battle.matches[&instance].settled);
        assert_eq!(state.casual_battle.matches[&instance].win_camp(), 1);
        let outputs = crate::tests::chat_outputs(&mut rx);
        assert!(outputs.iter().any(|(id, body)| {
            *id == 30117
                || *id == crate::msg_id::DUNGEON_BASE_INFO
                    && DungeonBaseInfoNotify::decode(body.as_slice()).is_ok_and(|info| {
                        info.vars.iter().any(|var| {
                            var.var_id == CAMP_SCORE_VAR && var.vi64 == vec![1, 40, 2, 0]
                        })
                    })
        }));
        assert!(outputs.iter().any(|(id, body)| {
            *id == RESULT_NOTIFY
                && DungeonResultNotify::decode(body.as_slice()).is_ok_and(|notice| {
                    notice.result_info.as_ref().is_some_and(|info| {
                        info.result == 1
                            && info.win_camp == 1
                            && info.meta_data.get("mvpPlayerId") == Some(&hero.to_string())
                    })
                })
        }));
        let timed =
            State::decode(&state.roles.load_timed_battle(hero).await.unwrap().unwrap()).unwrap();
        assert_eq!(timed.casual_mmr, 1005);
        assert_eq!(timed.casual_records.len(), 1);
        assert_eq!(timed.casual_total.kills, 1);
        assert!(state
            .roles
            .pending_timed_battle_obligations(hero)
            .await
            .unwrap()
            .is_empty());
        assert!(state.sessions[&1]
            .role
            .as_ref()
            .unwrap()
            .items
            .iter()
            .any(|item| item.entry == 501));
        state.finish_casual_match(instance).await;
        state.freeze_casual_match(instance).await.unwrap();
        let timed =
            State::decode(&state.roles.load_timed_battle(hero).await.unwrap().unwrap()).unwrap();
        assert_eq!(timed.casual_records.len(), 1);
        assert_eq!(timed.casual_mmr, 1005);
        assert_eq!(
            state.sessions[&1]
                .role
                .as_ref()
                .unwrap()
                .items
                .iter()
                .filter(|item| item.entry == 501)
                .map(|item| item.stack)
                .sum::<i32>(),
            2
        );
    }

    #[tokio::test]
    async fn pvp_hits_update_damage_taken_and_cannot_hit_allies() {
        let (mut state, _rx, _cleanup, hero, peer) = battle_fixture().await;
        let instance = add_match(&mut state, [hero, peer]);
        for (session, role) in [(1, hero), (2, peer)] {
            let live = state
                .sessions
                .get_mut(&session)
                .unwrap()
                .role
                .as_mut()
                .unwrap();
            live.pos = [0.0; 3];
            live.hp = 100_000;
            live.dead = false;
            live.properties.clear();
            live.properties.push(crate::AoIProperty {
                idx: crate::attr::HP as i64,
                data: 100_000,
                base_data: 100_000,
            });
            live.properties.push(crate::AoIProperty {
                idx: crate::attr::MAX_HP as i64,
                data: 100_000,
                base_data: 100_000,
            });
            crate::set_or_add_property(&mut live.properties, crate::attr::ATK, 5000);
            crate::set_or_add_property(&mut live.properties, crate::attr::HIT, 5000);
            crate::set_or_add_property(&mut live.properties, crate::attr::FLEE, 0);
            crate::set_or_add_property(&mut live.properties, crate::attr::DEF, 0);
            crate::set_or_add_property(&mut live.properties, crate::attr::MDEF, 0);
            let _ = role;
        }
        state.pending_swings.push(crate::PendingSwing {
            role: hero,
            target: peer,
            skill: 600101,
            session_id: 1,
            at_ms: crate::now_ms(),
            heal: false,
            buff: false,
            area: false,
            center: [0.0; 3],
            face: 0.0,
            started_ms: crate::now_ms(),
            chant_ms: 0,
        });
        let swing = state.pending_swings.remove(0);
        state.resolve_player_swing(swing, crate::now_ms()).await;
        assert!(
            state.casual_battle.matches[&instance]
                .player(hero)
                .unwrap()
                .damage
                > 0
        );
        assert!(
            state.casual_battle.matches[&instance]
                .player(peer)
                .unwrap()
                .damage_taken
                > 0
        );
        let camp = state.casual_battle.matches[&instance]
            .player(hero)
            .unwrap()
            .camp;
        state
            .casual_battle
            .matches
            .get_mut(&instance)
            .unwrap()
            .player_mut(peer)
            .unwrap()
            .camp = camp;
        state.pending_swings.push(crate::PendingSwing {
            role: hero,
            target: peer,
            skill: 600101,
            session_id: 2,
            at_ms: crate::now_ms(),
            heal: false,
            buff: false,
            area: false,
            center: [0.0; 3],
            face: 0.0,
            started_ms: crate::now_ms(),
            chant_ms: 0,
        });
        let swing = state.pending_swings.remove(0);
        state.resolve_player_swing(swing, crate::now_ms()).await;
        assert_eq!(
            state.casual_battle.matches[&instance]
                .player(hero)
                .unwrap()
                .damage,
            state.casual_battle.matches[&instance]
                .player(peer)
                .unwrap()
                .damage_taken
        );
    }

    #[tokio::test]
    async fn failed_freeze_retries_and_pending_result_replays_after_restart() {
        let (mut state, _rx, _cleanup, hero, peer) = battle_fixture().await;
        let instance = add_match(&mut state, [hero, peer]);
        state.role_owner.remove(&peer);
        state
            .roles
            .db()
            .write(|conn| {
                conn.execute_batch(
                    "CREATE TRIGGER fail_casual BEFORE INSERT ON timed_battle_obligation
                     BEGIN SELECT RAISE(ABORT, 'injected casual failure'); END;",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        state.request_casual_end(instance);
        Box::pin(state.tick_casual_runtime()).await;
        assert!(!state.casual_battle.matches[&instance].settled);
        state
            .roles
            .db()
            .write(|conn| {
                conn.execute_batch("DROP TRIGGER fail_casual;")?;
                Ok(())
            })
            .await
            .unwrap();
        Box::pin(state.tick_casual_runtime()).await;
        if !state.casual_battle.matches[&instance].settled {
            state
                .casual_battle
                .matches
                .get_mut(&instance)
                .unwrap()
                .retry_at = 0;
            Box::pin(state.tick_casual_runtime()).await;
        }
        assert!(state.casual_battle.matches[&instance].settled);
        let pending = state
            .roles
            .pending_timed_battle_obligations(peer)
            .await
            .unwrap();
        assert_eq!(pending.len(), 1);
        state.role_owner.insert(peer, 2);
        let raw = state.roles.load_timed_battle(peer).await.unwrap().unwrap();
        state
            .timed_battle
            .insert(peer, State::decode(&raw).unwrap());
        state.deliver_timed_battle_obligations(2).await.unwrap();
        assert!(state
            .roles
            .pending_timed_battle_obligations(peer)
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn virtual_team_actions_require_camp_and_squad_leadership() {
        let (mut state, mut rx, _cleanup, hero, peer) = battle_fixture().await;
        let instance = add_match(&mut state, [hero, peer]);
        state
            .casual_team_message(
                2,
                TEAM_TRANSFER,
                &ro3_proto::romsg::DungeonTeamTransferReq { target_guid: hero }.encode_to_vec(),
            )
            .await
            .unwrap();
        assert!(crate::tests::chat_outputs(&mut rx)
            .iter()
            .any(|(id, body)| {
                *id == TEAM_TRANSFER
                    && ro3_proto::romsg::DungeonTeamTransferResp::decode(body.as_slice())
                        .is_ok_and(|reply| reply.result == crate::ERROR_PARAMETER)
            }));
        state
            .casual_team_message(
                1,
                TEAM_TRANSFER,
                &ro3_proto::romsg::DungeonTeamTransferReq { target_guid: peer }.encode_to_vec(),
            )
            .await
            .unwrap();
        assert!(crate::tests::chat_outputs(&mut rx)
            .iter()
            .any(|(id, body)| {
                *id == TEAM_TRANSFER
                    && ro3_proto::romsg::DungeonTeamTransferResp::decode(body.as_slice())
                        .is_ok_and(|reply| reply.result == crate::ERROR_PARAMETER)
            }));
        assert_eq!(
            state.casual_battle.matches[&instance]
                .roster(1, &state.parties)
                .squads
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn failed_freeze_preserves_every_recipient_and_retries_the_same_result() {
        let (mut state, _rx, _cleanup, hero, peer) = battle_fixture().await;
        let instance = add_match(&mut state, [hero, peer]);
        state.casual_award(instance, 1, 30, 4500);
        state
            .roles
            .db()
            .write(move |conn| {
                conn.execute(
                    &format!(
                        "CREATE TRIGGER fail_peer BEFORE INSERT ON timed_battle_obligation
                     WHEN NEW.role_id = {peer}
                     BEGIN SELECT RAISE(ABORT, 'peer freeze failed'); END;",
                    ),
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        state.request_casual_end(instance);
        Box::pin(state.tick_casual_runtime()).await;
        assert!(!state.casual_battle.matches[&instance].settled);
        assert!(state
            .roles
            .pending_timed_battle_obligations(hero)
            .await
            .unwrap()
            .is_empty());
        assert!(state
            .roles
            .pending_timed_battle_obligations(peer)
            .await
            .unwrap()
            .is_empty());
        assert!(state.casual_battle.matches[&instance].retry_at > crate::now_secs() as i64);
        state
            .roles
            .db()
            .write(|conn| {
                conn.execute_batch("DROP TRIGGER fail_peer;")?;
                Ok(())
            })
            .await
            .unwrap();
        state
            .casual_battle
            .matches
            .get_mut(&instance)
            .unwrap()
            .retry_at = 0;
        Box::pin(state.tick_casual_runtime()).await;
        assert!(state.casual_battle.matches[&instance].settled);
        assert!(state
            .roles
            .pending_timed_battle_obligations(hero)
            .await
            .unwrap()
            .is_empty());
        assert!(state
            .roles
            .pending_timed_battle_obligations(peer)
            .await
            .unwrap()
            .is_empty());
        let record =
            State::decode(&state.roles.load_timed_battle(peer).await.unwrap().unwrap()).unwrap();
        assert_eq!(record.casual_records.len(), 1);
        assert_eq!(record.casual_mmr, 997);
    }

    #[test]
    fn authored_weekly_segments_cover_monday_and_friday_boundaries() {
        let root = std::env::temp_dir().join(format!(
            "ro3-casual-clock-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("config")).unwrap();
        write(
            &root,
            "TimeLimitConfig",
            serde_json::json!({
                "103":{"_iTimeLimitId":1084,"_iWeekStart":73800,"_iWeekEnd":74100,"_strStateName":"Matching"},
                "104":{"_iTimeLimitId":1084,"_iWeekStart":74100,"_iWeekEnd":74700,"_strStateName":"Battling"},
                "127":{"_iTimeLimitId":1084,"_iWeekStart":401400,"_iWeekEnd":401700,"_strStateName":"Matching"},
                "128":{"_iTimeLimitId":1084,"_iWeekStart":401700,"_iWeekEnd":402300,"_strStateName":"Battling"}
            }),
        );
        let data = GameData::load(&root);
        let monday = 19_996_i64;
        let at = |day: i64, hour: i64, minute: i64| day * 86_400 + hour * 3600 + minute * 60;
        assert_eq!(current_window(&data, at(monday, 20, 29), 0, 0), None);
        assert_eq!(
            current_window(&data, at(monday, 20, 30), 0, 0)
                .unwrap()
                .state,
            "Matching"
        );
        assert_eq!(
            current_window(&data, at(monday, 20, 35), 0, 0)
                .unwrap()
                .state,
            "Battling"
        );
        assert_eq!(current_window(&data, at(monday, 20, 45), 0, 0), None);
        let friday = monday + 4;
        assert_eq!(
            current_window(&data, at(friday, 15, 30), 0, 0)
                .unwrap()
                .state,
            "Matching"
        );
        assert_eq!(
            current_window(&data, at(friday, 15, 35), 0, 0)
                .unwrap()
                .state,
            "Battling"
        );
        assert_eq!(
            current_window(&data, at(friday, 15, 30), 0, at(friday, 12, 0)),
            None,
            "the opening partial week is omitted"
        );
        assert_eq!(
            current_window(&data, at(friday + 7, 15, 30), 0, at(friday, 12, 0))
                .unwrap()
                .state,
            "Matching"
        );
        let mut daily = ro3_proto::romsg::DbDailyActivityInfo::default();
        let windows = segments(&data, at(monday, 20, 29), 0, 0);
        project_daily(&mut daily, &windows, at(monday, 20, 29));
        let row = &daily.activity_data[&ACTIVITY_ID];
        assert_eq!(row.start_time, at(monday, 20, 30));
        assert_eq!(row.end_time, at(monday, 20, 35));
        assert_eq!(row.activity_info.as_ref().unwrap().state, "_close");
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn signup_cancel_and_profile_follow_the_availability_shell() {
        let (mut state, mut rx, cleanup) = crate::life_forge::tests::fixture().await;
        let root = cleanup.0.join("data");
        write(
            &root,
            "DailyActivityConfig",
            serde_json::json!({
                "3304":{"_iID":3304,"_iiLv":50,"_iFunction":5903,"_iTimeCtrlId":1084}
            }),
        );
        write(
            &root,
            "TimeLimitConfig",
            serde_json::json!({
                "1":{"_iTimeLimitId":1084,"_iWeekStart":0,"_iWeekEnd":604799,"_strStateName":"Matching"}
            }),
        );
        write(
            &root,
            "PublicParamConfig",
            serde_json::json!({"RelaxGVGStartMMR":1000}),
        );
        let data = Arc::new(GameData::load(&root));
        state.world_data = Arc::new(crate::WorldData::new(data));
        state.config.server_open_time_secs = 0;
        let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
        role.row.level = 50;
        role.dead = false;
        role.scene_loading = false;
        role.instance_id = 0;
        let role_id = role.row.id;
        state.load_timed_battle_for_role(role_id).await.unwrap();
        let request = CommonDailyActivityReq {
            activity_id: ACTIVITY_ID,
            request_id: 7,
            activity: Some(
                ro3_proto::romsg::common_daily_activity_req::Activity::CasualBattleSignUp(
                    ro3_proto::romsg::CasualBattleSignUpReq::default(),
                ),
            ),
        };
        let mut wrong_oneof = request;
        wrong_oneof.activity = Some(
            ro3_proto::romsg::common_daily_activity_req::Activity::Placeholder(Default::default()),
        );
        state
            .casual_battle_signup(1, &wrong_oneof.encode_to_vec())
            .await
            .unwrap();
        assert!(state.casual_battle.groups.is_empty());
        state.casual_battle.groups = std::mem::take(&mut state.casual_battle.groups);
        assert!(crate::tests::chat_outputs(&mut rx).is_empty());
        state
            .casual_battle_signup(1, &request.encode_to_vec())
            .await
            .unwrap();
        assert_eq!(state.casual_battle.groups.len(), 1);
        let outputs = crate::tests::chat_outputs(&mut rx);
        assert!(outputs.iter().any(|(id, body)| *id == SIGNUP
            && CommonDailyActivityRes::decode(body.as_slice())
                .is_ok_and(|reply| reply.result == 0 && reply.request_id == 7)));
        assert!(outputs
            .iter()
            .any(|(id, body)| *id == crate::msg_id::DUNGEON_MATCH_START
                && StartMatchResp::decode(body.as_slice())
                    .is_ok_and(|reply| reply.match_entry_id == ACTIVITY_ID)));
        state
            .casual_battle_signup(1, &request.encode_to_vec())
            .await
            .unwrap();
        assert!(crate::tests::chat_outputs(&mut rx)
            .iter()
            .any(|(id, body)| *id == SIGNUP
                && CommonDailyActivityRes::decode(body.as_slice())
                    .is_ok_and(|reply| reply.result == crate::rift::ERROR_DUNGEON_BUSY)));
        state
            .cancel_casual_signup(
                1,
                &CancelMatchReq {
                    match_entry_id: ACTIVITY_ID,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(state.casual_battle.groups.is_empty());
        assert!(crate::tests::chat_outputs(&mut rx)
            .iter()
            .any(|(id, body)| *id == crate::msg_id::DUNGEON_MATCH_CANCEL
                && CancelMatchResp::decode(body.as_slice())
                    .is_ok_and(|reply| reply.cancel_player == role_id)));
        let timed = state.timed_battle.remove(&role_id).unwrap();
        state
            .casual_battle_signup(1, &request.encode_to_vec())
            .await
            .unwrap();
        assert!(crate::tests::chat_outputs(&mut rx)
            .iter()
            .any(|(id, body)| {
                *id == SIGNUP
                    && CommonDailyActivityRes::decode(body.as_slice())
                        .is_ok_and(|reply| reply.result == crate::ERROR_PARAMETER)
            }));
        state.timed_battle.insert(role_id, timed);
        let member = |guid: i64, name: &str| ro3_db::PartyMember {
            guid,
            joined: 1,
            name: name.into(),
            career: 1000,
            level: 50,
            sex: 1,
            head_image: 0,
            guild_id: 0,
            guild_name: String::new(),
            map_id: 10111,
        };
        state.parties.rows.insert(
            88,
            ro3_db::PartyRow {
                team_id: 88,
                revision: 1,
                leader: role_id + 1,
                created: 1,
                target_id: 0,
                min_battle_point: 0,
                description: String::new(),
                area: String::new(),
                play_book_id: 0,
                members: vec![member(role_id + 1, "Other"), member(role_id, "Hero")],
            },
        );
        state
            .casual_battle_signup(1, &request.encode_to_vec())
            .await
            .unwrap();
        assert!(crate::tests::chat_outputs(&mut rx)
            .iter()
            .any(|(id, body)| {
                *id == SIGNUP
                    && CommonDailyActivityRes::decode(body.as_slice())
                        .is_ok_and(|reply| reply.result == crate::party::ERROR_NO_PERMISSION)
            }));
        state.parties.rows.get_mut(&88).unwrap().leader = role_id;
        state.parties.rows.get_mut(&88).unwrap().members[0].guid = role_id + 99;
        state
            .casual_battle_signup(1, &request.encode_to_vec())
            .await
            .unwrap();
        assert!(crate::tests::chat_outputs(&mut rx)
            .iter()
            .any(|(id, body)| {
                *id == SIGNUP
                    && CommonDailyActivityRes::decode(body.as_slice())
                        .is_ok_and(|reply| reply.result == crate::party::ERROR_PLAYER_OFFLINE)
            }));
        state.parties.rows.remove(&88);
        state.send_casual_profile_sync(1);
        assert!(crate::tests::chat_outputs(&mut rx)
            .iter()
            .any(|(id, body)| {
                *id == PROFILE_SYNC
                    && ro3_proto::romsg::DbCasualBattleInfoIncrement::decode(body.as_slice())
                        .is_ok_and(|profile| profile.mmr == Some(1000))
            }));
        state.send_casual_phase_sync(1);
        assert!(crate::tests::chat_outputs(&mut rx).iter().any(|(id, body)| {
            *id == crate::msg_id::DAILY_ACTIVITY_SYNC
                && ro3_proto::romsg::DbDailyActivityInfoIncrement::decode(body.as_slice())
                    .is_ok_and(|sync| {
                        sync.activity_data[&ACTIVITY_ID].value.as_ref().is_some_and(|value| {
                            matches!(value, ro3_proto::romsg::db_daily_activity_info_increment::activity_data_field_increment::Value::All(row)
                                if row.activity_info.as_ref().is_some_and(|info| info.state == "Matching"))
                        })
                    })
        }));
        let mut peer = state.sessions[&1].clone();
        peer.id = 2;
        let peer_role_id = role_id + 1;
        let peer_role = peer.role.as_mut().unwrap();
        peer_role.row.id = peer_role_id;
        peer_role.checkpoint.id = peer_role_id;
        state.sessions.insert(2, peer);
        state.role_owner.insert(peer_role_id, 2);
        state.live_transports.insert(2);
        state.timed_battle.insert(peer_role_id, State::default());
        state.parties.rows.insert(
            89,
            ro3_db::PartyRow {
                team_id: 89,
                revision: 1,
                leader: role_id,
                created: 1,
                target_id: 0,
                min_battle_point: 0,
                description: String::new(),
                area: String::new(),
                play_book_id: 0,
                members: vec![member(role_id, "Hero"), member(peer_role_id, "Peer")],
            },
        );
        state
            .casual_battle_signup(1, &request.encode_to_vec())
            .await
            .unwrap();
        assert_eq!(state.casual_battle.groups[0].members.len(), 2);
        crate::tests::chat_outputs(&mut rx);
        state
            .cancel_casual_signup(
                1,
                &CancelMatchReq {
                    match_entry_id: ACTIVITY_ID,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(
            crate::tests::chat_outputs(&mut rx)
                .iter()
                .filter(|(id, _)| *id == crate::msg_id::DUNGEON_MATCH_CANCEL)
                .count(),
            2,
            "cancel responses go to the canceller and every peer"
        );
        state.parties.rows.remove(&89);
        state
            .casual_battle_signup(1, &request.encode_to_vec())
            .await
            .unwrap();
        assert_eq!(state.casual_battle.groups.len(), 1);
        write(
            &root,
            "TimeLimitConfig",
            serde_json::json!({
                "1":{"_iTimeLimitId":1084,"_iWeekStart":0,"_iWeekEnd":604799,"_strStateName":"Battling"}
            }),
        );
        let data = Arc::new(GameData::load(&root));
        state.world_data = Arc::new(crate::WorldData::new(data));
        state.casual_battle.last_phase = None;
        state.casual_battle.formed_window = 0;
        Box::pin(state.tick_casual_battle()).await;
        assert_eq!(state.casual_battle.groups.len(), 1);
        assert_eq!(state.casual_battle.groups.len(), 1);
        let _ = cleanup;
    }
}

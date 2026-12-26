//! OnePiece / Rift Crisis world stones, party ready checks and private fights.
//!
//! Upstream `RiftBattleService.Rift.cs` / `.OnePiece.cs`. The public-world,
//! ready-check and private-room state all live on the single world loop.

use std::collections::{HashMap, HashSet};

use prost::Message;
use rand::Rng;
use ro3_data::{int, int_value, numbers, stats::attr, GameData, MapPoint, SpawnPoint};
use ro3_db::{OnePieceSettlement, PartyRow};
use ro3_proto::romsg::{
    custom_param, entity_base, AoIViewChangeData, ChatParamType, ChatParameter,
    ConfirmTeamDungeonReq, ConfirmTeamDungeonRsp, CustomData, CustomDataChange, CustomParam,
    DungeonBaseInfoNotify, DungeonInitData, DungeonRes, DungeonResData, DungeonResNotify,
    DungeonStageModuleData, EnterDungeonReq, EnterDungeonRsp, EntityBase, EntityState,
    HiddenTreasureGainItemInfo, HiddenTreasureInitData, HiddenTreasureMapInfoNotify,
    HiddenTreasureRoundInfo, HiddenTreasureRoundInfoReq, HiddenTreasureRoundInfoResp,
    HiddenTreasureSceneLineInfo, ItemBaseInfo, MovementInfo, MsgSource, NpcInteractionReq,
    NpcInteractionRsp, OnePieceDungeonResData, SystemBoardCastMsgNtf, TeamConfirmRemindersNotify,
    TeamConfirmRemindersReq, TeamConfirmRemindersResp, TeamEnterReadyQueueNotify, Vec3,
};

use crate::{aoi, RoleInWorld, WorldData};
use tracing::warn;

pub const MAP_INFO: u32 = 83350;
pub const ROUND_INFO: u32 = 83351;
pub const CONFIRM_READY: u32 = 30406;
pub const READY_QUEUE: u32 = 42033;
pub const REMIND: u32 = 42047;
pub const REMIND_NOTIFY: u32 = 42046;
const CUSTOM_DATA_CHANGE: u32 = 31018;
pub const UID_BASE: i64 = (1 << 46) | (1 << 45);
const UID_LIMIT: i64 = 1 << 47;
const ROUND_SECONDS: i64 = 7_200;
const STAR_DATA: i64 = 4_900_700;
const OPEN_CHAT: i64 = 9_001;
const CLOSED_CHAT: i64 = 9_002;
const SYSTEM_BROADCAST: u32 = 1_022;
const FUNCTION_ID: i64 = 95;
const MIN_LEVEL: i64 = 44;
const REACH: f32 = 10.0;
pub const ERROR_DUNGEON_BUSY: i32 = 7107;
pub const ERROR_STONE_TAKEN: i32 = 6753;
pub const ERROR_NO_PARTY: i32 = 6757;
pub const ERROR_PARTY_TOO_LARGE: i32 = 6754;
pub const ERROR_PARTY_TOO_SMALL: i32 = 6755;
pub const ERROR_MEMBER_INELIGIBLE: i32 = 6751;
pub const ERROR_MEMBER_LOCKED: i32 = 6758;
pub const ERROR_MEMBER_IN_VAULT: i32 = 6759;
pub const ERROR_DECLINED: i32 = 1250;

#[derive(Debug, Clone)]
pub struct Vote {
    pub id: i64,
    pub leader_session: u64,
    pub leader_role: i64,
    pub team: PartyRow,
    pub stone: Stone,
    pub stone_uid: i64,
    pub ready: HashSet<u64>,
    pub deadline_ms: u64,
    pub closed: bool,
}

#[derive(Debug, Clone)]
pub struct Run {
    pub id: i64,
    pub stone: Stone,
    pub team: PartyRow,
    pub leader_session: u64,
    pub leader_role: i64,
    pub members: Vec<u64>,
    pub loaded: HashSet<u64>,
    pub return_points: HashMap<i64, crate::dungeons::DungeonReturnPosition>,
    pub started_ms: u64,
    pub deadline_ms: u64,
    pub settled: bool,
    pub wipe_since_ms: Option<u64>,
    pub boss_uid: Option<i64>,
    pub spawning: bool,
    pub staged_rewards: Option<Vec<OnePieceSettlement>>,
}

#[derive(Debug, Clone)]
pub struct Stone {
    pub uid: i64,
    pub map: i64,
    pub point: MapPoint,
    pub npc_id: i32,
    pub star: i32,
    pub scene: i64,
    pub boss: i32,
    pub challenger: Option<i64>,
}

#[derive(Debug)]
pub struct Runtime {
    pub round: i64,
    seq: i64,
    pub stones: HashMap<i64, Stone>,
    pub map_totals: HashMap<i64, i32>,
    pub resolved: bool,
    pub votes: HashMap<i64, Vote>,
    votes_by_session: HashMap<u64, i64>,
    next_vote_id: i64,
    pub runs: HashMap<i64, Run>,
    runs_by_session: HashMap<u64, i64>,
    pub pending_settlements: Vec<(i64, bool)>,
}

impl Default for Runtime {
    fn default() -> Self {
        Self {
            round: -1,
            seq: 0,
            stones: HashMap::new(),
            map_totals: HashMap::new(),
            resolved: false,
            votes: HashMap::new(),
            votes_by_session: HashMap::new(),
            next_vote_id: 0,
            runs: HashMap::new(),
            runs_by_session: HashMap::new(),
            pending_settlements: Vec::new(),
        }
    }
}

impl Runtime {
    pub fn remaining(&self, map: i64) -> i32 {
        self.stones
            .values()
            .filter(|stone| stone.map == map)
            .count() as i32
    }

    pub fn vote_id(&self, session_id: u64) -> Option<i64> {
        self.votes_by_session.get(&session_id).copied()
    }

    pub fn run_id(&self, session_id: u64) -> Option<i64> {
        self.runs_by_session.get(&session_id).copied()
    }
}

pub fn is_rift_uid(uid: i64) -> bool {
    (UID_BASE..UID_LIMIT).contains(&uid)
}

fn hhmm(value: &serde_json::Value) -> Option<i64> {
    let value = int_value(value)?;
    (value >= 0).then_some(value)
}

/// The current or next local activity window. Overnight and weekday schedules
/// use the same [start, end) occurrences as `TimedTodoSchedule`.
pub fn window(data: &GameData, now_secs: i64, utc_offset: i64) -> Option<(i64, i64)> {
    let row = data.row("DailyActivityConfig", 200)?;
    let times = row.get("_kTime")?.as_array()?;
    let days = row.get("_kDay")?.as_array()?;
    if times.len() < 2 || days.is_empty() {
        return None;
    }
    let from = hhmm(&times[0])?;
    let until = hhmm(&times[1])?;
    let start_seconds = (from / 100) * 3_600 + (from % 100) * 60;
    let mut end_seconds = (until / 100) * 3_600 + (until % 100) * 60;
    if end_seconds <= start_seconds {
        end_seconds += 86_400;
    }
    let local = now_secs.saturating_add(utc_offset);
    let today = local.div_euclid(86_400);
    let mut nearest: Option<(i64, i64)> = None;
    // Yesterday's occurrence may still be active for an overnight window.
    for day_offset in -1..=7 {
        let day = today.saturating_add(day_offset);
        // 1970-01-01 was Thursday (weekday 4 in the Monday-first client calendar).
        let weekday = (day + 3).rem_euclid(7) + 1;
        if !days
            .iter()
            .filter_map(int_value)
            .any(|value| (((value - 1) % 7 + 7) % 7) + 1 == weekday)
        {
            continue;
        }
        let start = day.saturating_mul(86_400).saturating_add(start_seconds);
        let end = day.saturating_mul(86_400).saturating_add(end_seconds);
        if end > now_secs && nearest.is_none_or(|current| start < current.0) {
            nearest = Some((start, end));
        }
    }
    nearest
}

pub fn current_round(data: &GameData, now_secs: i64, utc_offset: i64) -> i64 {
    let Some((start, end)) = window(data, now_secs, utc_offset) else {
        return -1;
    };
    if now_secs < start || now_secs >= end {
        return -1;
    }
    start + (now_secs - start) / ROUND_SECONDS * ROUND_SECONDS
}

pub fn round_end(round: i64, data: &GameData, now_secs: i64, utc_offset: i64) -> i64 {
    let Some((start, end)) = window(data, now_secs, utc_offset) else {
        return 0;
    };
    let round = if round >= 0 { round } else { start };
    end.min(round.saturating_add(ROUND_SECONDS))
}

fn weighted_index<T>(items: &[T], weight: impl Fn(&T) -> i64, rng: &mut impl Rng) -> Option<usize> {
    if items.is_empty() {
        return None;
    }
    let total = items.iter().map(|item| weight(item).max(0)).sum::<i64>();
    if total <= 0 {
        return Some(rng.gen_range(0..items.len()));
    }
    let mut roll = rng.gen_range(0..total);
    for (index, item) in items.iter().enumerate() {
        roll -= weight(item).max(0);
        if roll < 0 {
            return Some(index);
        }
    }
    Some(items.len() - 1)
}

fn weighted<'a, T>(
    items: &'a [T],
    weight: impl Fn(&T) -> i64,
    rng: &mut impl Rng,
) -> Option<&'a T> {
    weighted_index(items, weight, rng).map(|index| &items[index])
}

fn pair_param(data: &GameData, name: &str, default: (i64, i64)) -> (i64, i64) {
    let Some(values) = data.table("PublicParamConfig").get(name) else {
        return default;
    };
    let values = values.as_array().cloned().unwrap_or_default();
    if values.len() != 2 {
        return default;
    }
    let first = values.first().and_then(int_value).unwrap_or(default.0);
    let second = values.get(1).and_then(int_value).unwrap_or(default.1);
    (first, second.max(first))
}

#[derive(Debug)]
struct MapCandidate {
    row: serde_json::Value,
    map: i64,
    points: Vec<MapPoint>,
}

fn map_points(world: &WorldData, map: i64, row: &serde_json::Value) -> Vec<MapPoint> {
    if !world.map_is_valid(map) {
        return Vec::new();
    }
    let world_map = world.map(map);
    let Some(ids) = row
        .get("_kMonsterPoint")
        .and_then(serde_json::Value::as_array)
    else {
        return Vec::new();
    };
    let mut result = Vec::new();
    for id in ids.iter().filter_map(int_value) {
        if let Some(point) = world_map.points.get(&id) {
            result.push(*point);
        }
    }
    result
}

fn star_row(data: &GameData, star: i32) -> Option<&serde_json::Value> {
    data.table("OnePieceMonsterConfig")
        .values()
        .find(|row| int(row, "_iStarId") == i64::from(star))
}

fn boss_variant(data: &GameData, base: i32, star: i32) -> i32 {
    if star <= 1 {
        return base;
    }
    let variant = base.saturating_add(star - 1);
    if let (Some(first), Some(next)) = (
        data.row("NPCConfig", i64::from(base)),
        data.row("NPCConfig", i64::from(variant)),
    ) {
        if data.text_of(first, "_kName") == data.text_of(next, "_kName") {
            return variant;
        }
    }
    base
}

fn add_stone(
    data: &GameData,
    world: &WorldData,
    runtime: &mut Runtime,
    map: i64,
    mut point: MapPoint,
    star: i32,
    rng: &mut impl Rng,
) -> bool {
    let Some(row) = star_row(data, star) else {
        return false;
    };
    let scenes = ro3_data::pairs(row, "_kDungeonList");
    let Some(scene) = weighted(&scenes, |(_, weight)| *weight as i64, rng).map(|(id, _)| *id)
    else {
        return false;
    };
    let Some(reward) = data.row("OnePieceRewardConfig", scene) else {
        return false;
    };
    if let Some(nav) = &world.map(map).nav {
        let Some([x, y, z]) = nav.nearest_walkable(point.x, point.z, point.y, 3) else {
            return false;
        };
        point.x = x;
        point.y = y;
        point.z = z;
    }
    let uid = UID_BASE
        .saturating_add(map.saturating_mul(4096))
        .saturating_add(runtime.seq.rem_euclid(4096));
    runtime.seq = runtime.seq.wrapping_add(1);
    if !is_rift_uid(uid) || runtime.stones.contains_key(&uid) {
        return false;
    }
    let npc_id = int(row, "_iId").clamp(0, i32::MAX as i64) as i32;
    let boss = boss_variant(
        data,
        int(reward, "_iMonsterId").clamp(0, i32::MAX as i64) as i32,
        star,
    );
    runtime.stones.insert(
        uid,
        Stone {
            uid,
            map,
            point,
            npc_id,
            star,
            scene,
            boss,
            challenger: None,
        },
    );
    *runtime.map_totals.entry(map).or_default() += 1;
    true
}

/// Place one complete round. Map and star selection are weighted; star budgets
/// are shared across every point in the round.
pub fn place_round(data: &GameData, world: &WorldData, runtime: &mut Runtime, rng: &mut impl Rng) {
    let mut maps = data
        .table("OnePieceMapConfig")
        .values()
        .filter_map(|row| {
            let map = int(row, "_iId");
            let points = map_points(world, map, row);
            (!points.is_empty()).then_some(MapCandidate {
                row: row.clone(),
                map,
                points,
            })
        })
        .collect::<Vec<_>>();
    let (low, high) = pair_param(data, "OnePieceMapRefresh", (3, 4));
    let count = if low <= 0 || high <= 0 {
        0
    } else {
        rng.gen_range(low..=high).max(0) as usize
    }
    .min(maps.len());
    let mut budgets = data
        .table("OnePieceMonsterConfig")
        .values()
        .map(|row| (int(row, "_iStarId"), int(row, "_iRefreshCount")))
        .collect::<HashMap<_, _>>();
    for _ in 0..count {
        let Some(index) =
            weighted_index(&maps, |candidate| int(&candidate.row, "_iMapWeight"), rng)
        else {
            break;
        };
        let candidate = maps.remove(index);
        for point in candidate.points {
            let stars = ro3_data::pairs(&candidate.row, "_kStarWeight")
                .into_iter()
                .filter(|(star, _)| budgets.get(star).copied().unwrap_or(0) > 0)
                .collect::<Vec<_>>();
            let Some((star, _)) = weighted(&stars, |(_, weight)| *weight as i64, rng) else {
                break;
            };
            if add_stone(
                data,
                world,
                runtime,
                candidate.map,
                point,
                (*star).clamp(0, i32::MAX as i64) as i32,
                rng,
            ) {
                if let Some(budget) = budgets.get_mut(star) {
                    *budget = budget.saturating_sub(1);
                }
            }
        }
    }
}

fn position(point: [f32; 3]) -> Vec3 {
    Vec3 {
        x: point[0],
        y: point[1],
        z: point[2],
    }
}

fn custom_data(stone: &Stone) -> CustomData {
    CustomData {
        id: STAR_DATA,
        custom_param: Some(CustomParam {
            tp: custom_param::ParamType::ListLong as i32,
            list_long_param: vec![
                i64::from(stone.star),
                stone.scene,
                i64::from(stone.challenger.is_none()),
            ],
            ..Default::default()
        }),
        ..Default::default()
    }
}

pub fn entity(data: &GameData, stone: &Stone, now_ms: u64) -> EntityBase {
    let npc = data.row("NPCConfig", i64::from(stone.npc_id));
    EntityBase {
        uuid: stone.uid as u64,
        entity_template_id: stone.npc_id as u64,
        entity_type: 2,
        state: EntityState::Alive.into(),
        name: npc.map_or_else(String::new, |row| data.text_of(row, "_kName")),
        entity_camp: npc.map_or(0, |row| int(row, "_iCamp")),
        born_time_ms: 0,
        movement_info: Some(MovementInfo {
            pos: Some(position([stone.point.x, stone.point.y, stone.point.z])),
            face: stone.point.face,
            server_time: now_ms as i64,
            ..Default::default()
        }),
        custom_datas: vec![custom_data(stone)],
        notify_type: entity_base::NotifyType::All as i32,
        ..Default::default()
    }
}

fn interaction_ids(data: &GameData, stone: &Stone) -> Vec<i64> {
    data.row("NPCConfig", i64::from(stone.npc_id))
        .map(|row| {
            numbers(row, "_iInteractID")
                .into_iter()
                .map(|value| value as i64)
                .collect()
        })
        .unwrap_or_default()
}

fn vault_items(data: &GameData) -> Vec<(i32, i64)> {
    let mut result = Vec::new();
    for name in ["OnePieceRewardPreview1", "OnePieceRewardPreview2"] {
        let Some(values) = data.table("PublicParamConfig").get(name) else {
            continue;
        };
        let values = values.as_array().cloned().unwrap_or_default();
        if values.len() == 2 {
            if let (Some(item), Some(restrict)) = (
                values.first().and_then(int_value),
                values.get(1).and_then(int_value),
            ) {
                result.push((item.clamp(0, i32::MAX as i64) as i32, restrict));
            }
        }
    }
    let params = data.table("PublicParamConfig");
    if let Some(box_id) = params
        .get("OnePieceMapBoxId")
        .and_then(int_value)
        .filter(|id| *id > 0)
    {
        result.push((
            box_id.clamp(0, i32::MAX as i64) as i32,
            params
                .get("OnePieceMapBoxReId")
                .and_then(int_value)
                .unwrap_or(0),
        ));
    }
    result
}

pub(crate) fn restrict_max(data: &GameData, id: i64) -> i64 {
    data.row("RestrictConfig", id)
        .map(|row| int(row, "_iMaxRestrictNum"))
        .unwrap_or(0)
}

fn rift_arrival(data: &GameData, world: &WorldData, scene: i64) -> Option<MapPoint> {
    let map = world.map(scene);
    map.spawn_groups
        .iter()
        .flat_map(|group| group.points.iter())
        .find(|point| point.id != 0)
        .map(|point| MapPoint {
            x: point.x,
            y: point.y,
            z: point.z,
            face: point.face,
        })
        .or(map.born)
        .filter(|_| data.row("OnePieceRewardConfig", scene).is_some())
}

fn restricted_extra(data: &GameData, group: i64) -> Result<Vec<(crate::awards::Grant, i64)>, ()> {
    let route = data.row("MultiverseGroupConfig", group).ok_or(())?;
    if int(route, "_itype") != 0 {
        return Err(());
    }
    let award = int(route, "_iValue_101");
    let award = if award > 0 {
        award
    } else {
        int(route, "_iValue_default")
    };
    let rows = data
        .row("AwardConfig", award)
        .and_then(serde_json::Value::as_array)
        .ok_or(())?;
    if rows.len() != 1 || int(&rows[0], "_iDropPool") != 0 {
        return Err(());
    }
    let tuples = rows[0]
        .get("_kAward")
        .and_then(serde_json::Value::as_array)
        .ok_or(())?;
    let mut result = Vec::new();
    for tuple in tuples {
        let tuple = tuple.as_array().ok_or(())?;
        if tuple.len() != 3 || tuple[2].as_i64() != Some(0) {
            return Err(());
        }
        let entry = tuple[0].as_i64().filter(|&entry| entry > 0).ok_or(())?;
        let count = tuple[1].as_i64().filter(|&count| count > 0).ok_or(())?;
        if data.row("ItemConfig", entry).is_none() {
            return Err(());
        }
        let mut restrictions = data
            .table("AwardRestricConfig")
            .values()
            .filter(|row| int(row, "_iRewardID") == award && int(row, "_iItemID") == entry);
        let restriction = restrictions.next();
        if restrictions.next().is_some()
            || int(
                restriction.map_or(&serde_json::Value::Null, |row| row),
                "_iReplaceAward",
            ) != 0
        {
            return Err(());
        }
        let cap = if let Some(restriction) = restriction {
            let id = int(restriction, "_iRestricid");
            let rule = data.row("RestrictConfig", id).ok_or(())?;
            let max = int(rule, "_iMaxRestrictNum");
            if int(rule, "_iRecoverType") != 2 || max <= 0 || max > i64::from(i32::MAX) {
                return Err(());
            }
            max
        } else {
            0
        };
        result.push((
            crate::awards::Grant {
                entry: entry as i32,
                count,
                bind: 0,
            },
            cap,
        ));
    }
    Ok(result)
}

fn grant_notice(grant: &crate::awards::Grant) -> ItemBaseInfo {
    ItemBaseInfo {
        item_entry: grant.entry,
        stack: grant.count.clamp(0, i64::from(i32::MAX)) as i32,
        ..Default::default()
    }
}

impl crate::LoopState {
    pub(crate) fn rift_candidates(&self, scene: i64, instance_id: i64) -> Vec<aoi::Candidate> {
        if instance_id != 0 {
            return Vec::new();
        }
        self.rift
            .stones
            .values()
            .filter(|stone| stone.map == scene)
            .map(|stone| aoi::Candidate {
                entity: aoi::Entity::Npc(stone.uid),
                pos: [stone.point.x, stone.point.y, stone.point.z],
            })
            .collect()
    }

    pub(crate) fn rift_entity(&self, scene: i64, uid: i64, now_ms: u64) -> Option<EntityBase> {
        self.rift
            .stones
            .get(&uid)
            .filter(|stone| stone.map == scene)
            .map(|stone| entity(self.world_data.data().as_ref(), stone, now_ms))
    }

    fn rift_open(&self, role: &RoleInWorld, now_secs: i64) -> bool {
        role.row.level as i64 >= MIN_LEVEL
            && self.rift.round >= 0
            && current_round(
                self.world_data.data().as_ref(),
                now_secs,
                self.config.utc_offset_seconds,
            ) >= 0
            && self.role_function_open(role, FUNCTION_ID)
    }

    fn rift_open_chat(&self, map: i64) -> Option<SystemBoardCastMsgNtf> {
        let data = self.world_data.data().as_ref();
        data.row("ChatConfig", OPEN_CHAT)?;
        let mut notify = SystemBoardCastMsgNtf {
            source: MsgSource::System as i32,
            chat_id: OPEN_CHAT as i32,
            ..Default::default()
        };
        for (index, value) in [(1, data.map_name(map)), (2, "1".to_owned())] {
            notify.param_list.insert(
                index,
                ChatParameter {
                    params: vec![value],
                    r#type: ChatParamType::ChatParamString as i32,
                },
            );
        }
        Some(notify)
    }

    fn rift_party_size(&self) -> (usize, usize) {
        let values = self
            .world_data
            .data()
            .table("PublicParamConfig")
            .get("OnePieceMapMembersNum")
            .and_then(serde_json::Value::as_array);
        let low = values
            .and_then(|values| values.first())
            .and_then(int_value)
            .unwrap_or(3)
            .max(1) as usize;
        let high = values
            .and_then(|values| values.get(1))
            .and_then(int_value)
            .unwrap_or(5)
            .max(low as i64) as usize;
        (low, high)
    }

    fn rift_member_error(&self, session_id: u64, stone: &Stone, own_vote: Option<i64>) -> i32 {
        if self
            .rift
            .vote_id(session_id)
            .is_some_and(|vote| Some(vote) != own_vote)
        {
            return ERROR_MEMBER_IN_VAULT;
        }
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return crate::party::ERROR_PLAYER_OFFLINE;
        };
        if role.scene_loading || role.instance_id != 0 {
            return ERROR_DUNGEON_BUSY;
        }
        if (role.row.level as i64) < MIN_LEVEL
            || !self.timed_battle.contains_key(&role.row.id)
            || !self.role_function_open(role, FUNCTION_ID)
        {
            return ERROR_MEMBER_LOCKED;
        }
        if role.dead || role.scene != stone.map {
            ERROR_MEMBER_INELIGIBLE
        } else {
            0
        }
    }

    fn rift_vote_changed(&self, vote: &Vote) -> bool {
        self.parties.team_of(vote.leader_role).is_none_or(|team| {
            team.team_id != vote.team.team_id
                || team.revision != vote.team.revision
                || team.leader != vote.leader_role
                || team
                    .members
                    .iter()
                    .map(|member| member.guid)
                    .collect::<Vec<_>>()
                    != vote
                        .team
                        .members
                        .iter()
                        .map(|member| member.guid)
                        .collect::<Vec<_>>()
        })
    }

    fn rift_init(vote: &Vote, stone: &Stone, wave_end_time: i64) -> DungeonInitData {
        DungeonInitData {
            hidden_treasure_init_data: Some(HiddenTreasureInitData {
                npc_scene_id: stone.map,
                npc_id: stone.uid,
                npc_entry_id: i64::from(stone.npc_id),
                monster_entry_id: i64::from(stone.boss),
                wave_end_time,
                player_ids: vote.team.members.iter().map(|member| member.guid).collect(),
            }),
            ..Default::default()
        }
    }

    fn send_rift_vote(&mut self, vote: &Vote, cancel: bool, error: i64, role: i64) {
        let stone = vote.stone.clone();
        let mut notify = TeamEnterReadyQueueNotify {
            dungeon_id: stone.scene,
            dungeon_init_data: Some(Self::rift_init(vote, &stone, 0)),
            cancel,
            cancel_error_code: error,
            cancel_role_id: role,
            ..Default::default()
        };
        for member in &vote.team.members {
            if let Some(session) = self.role_owner.get(&member.guid) {
                notify
                    .ready_queue
                    .insert(member.guid, vote.ready.contains(session));
            }
        }
        for member in &vote.team.members {
            if let Some(session) = self.role_owner.get(&member.guid) {
                self.send_game(*session, READY_QUEUE, &notify);
            }
        }
    }

    fn send_rift_stone_state(&mut self, stone: &Stone) {
        let change = CustomDataChange {
            entity_id: stone.uid,
            custom_datas: vec![custom_data(stone)],
        };
        let sessions = self
            .scenes
            .get(&stone.map)
            .into_iter()
            .flatten()
            .copied()
            .collect::<Vec<_>>();
        for session_id in sessions {
            let visible = self.sessions.get(&session_id).is_some_and(|session| {
                session.role.as_ref().is_some_and(|role| {
                    role.instance_id == 0 && !role.scene_loading && role.scene == stone.map
                })
            });
            if visible {
                self.send_game(session_id, CUSTOM_DATA_CHANGE, &change);
            }
        }
    }

    fn remove_rift_stone(&mut self, removed: &Stone) {
        if !self.rift.stones.contains_key(&removed.uid) {
            return;
        }
        self.rift.stones.remove(&removed.uid);
        let sessions = self
            .scenes
            .get(&removed.map)
            .into_iter()
            .flatten()
            .copied()
            .collect::<Vec<_>>();
        for session_id in sessions {
            if !self.sessions.get(&session_id).is_some_and(|session| {
                session.role.as_ref().is_some_and(|role| {
                    role.instance_id == 0 && !role.scene_loading && role.scene == removed.map
                })
            }) {
                continue;
            }
            self.send_game(
                session_id,
                crate::msg_id::SYNC_AOI_VIEW,
                &AoIViewChangeData {
                    leave_aoi: vec![removed.uid as u64],
                    ..Default::default()
                },
            );
            self.send_one_piece_map(session_id);
        }
        if self.rift.stones.is_empty() && self.rift.round >= 0 && !self.rift.resolved {
            self.rift.resolved = true;
            if self
                .world_data
                .data()
                .row("ChatConfig", CLOSED_CHAT)
                .is_some()
            {
                let notice = SystemBoardCastMsgNtf {
                    source: MsgSource::System as i32,
                    chat_id: CLOSED_CHAT as i32,
                    ..Default::default()
                };
                for (session_id, session) in &self.sessions {
                    if session.role.is_some() {
                        self.send_game(*session_id, SYSTEM_BROADCAST, &notice);
                    }
                }
            }
        }
    }

    pub(crate) fn cancel_rift_vote(&mut self, vote_id: i64, error: i32, role: i64) {
        let Some(mut vote) = self.rift.votes.remove(&vote_id) else {
            return;
        };
        vote.closed = true;
        self.rift
            .votes_by_session
            .retain(|_, current| *current != vote_id);
        if let Some(stone) = self.rift.stones.get_mut(&vote.stone_uid) {
            if stone.challenger == Some(vote.leader_role) {
                stone.challenger = None;
                let stone = stone.clone();
                self.send_rift_stone_state(&stone);
            }
        }
        self.send_rift_vote(&vote, true, i64::from(error), role);
    }

    /// Returns false when the scene is not an OnePiece reward entry.
    pub(crate) async fn try_enter_onepiece(
        &mut self,
        session_id: u64,
        req: &EnterDungeonReq,
    ) -> Result<bool, String> {
        if self
            .world_data
            .data()
            .row("OnePieceRewardConfig", req.scene_entry)
            .is_none()
        {
            return Ok(false);
        }
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            self.send_game(
                session_id,
                crate::msg_id::DUNGEON_ENTER,
                &EnterDungeonRsp {
                    result: crate::ERROR_PARAMETER,
                },
            );
            return Ok(true);
        };
        let now_secs = crate::now_secs() as i64;
        let named = req
            .init_data
            .as_ref()
            .and_then(|init| init.hidden_treasure_init_data.as_ref())
            .map(|init| init.npc_id)
            .unwrap_or(0);
        let nearest = self
            .rift
            .stones
            .values()
            .filter(|stone| stone.map == role.scene && stone.scene == req.scene_entry)
            .min_by(|left, right| {
                let left_distance =
                    (role.pos[0] - left.point.x).powi(2) + (role.pos[2] - left.point.z).powi(2);
                let right_distance =
                    (role.pos[0] - right.point.x).powi(2) + (role.pos[2] - right.point.z).powi(2);
                left_distance.total_cmp(&right_distance)
            })
            .cloned();
        let stone = (named != 0)
            .then_some(named)
            .filter(|uid| self.rift.stones.contains_key(uid))
            .and_then(|uid| self.rift.stones.get(&uid).cloned())
            .or(nearest);
        let stone_reference = |id: i64| {
            self.world_data
                .data()
                .table("OnePieceMonsterConfig")
                .values()
                .any(|row| {
                    let npc_id = int(row, "_iId");
                    npc_id == id
                        || self
                            .world_data
                            .data()
                            .row("NPCConfig", npc_id)
                            .is_some_and(|npc| {
                                ro3_data::numbers(npc, "_iInteractID")
                                    .iter()
                                    .any(|value| *value as i64 == id)
                            })
                })
        };
        let too_far = stone.as_ref().is_some_and(|stone| {
            (role.pos[0] - stone.point.x).powi(2) + (role.pos[2] - stone.point.z).powi(2)
                > REACH * REACH
        });
        let result = if !self.timed_battle.contains_key(&role.row.id) {
            crate::ERROR_PARAMETER
        } else if !self.rift_open(&role, now_secs) {
            crate::ERROR_FEATURE_UNAVAILABLE
        } else if stone.as_ref().is_none_or(|stone| role.scene != stone.map) {
            crate::npc::ERROR_NPC_MISSING
        } else if too_far {
            crate::npc::ERROR_NPC_TOO_FAR
        } else if role.scene_loading
            || role.instance_id != 0
            || role.dead
            || self.rift.vote_id(session_id).is_some()
        {
            ERROR_DUNGEON_BUSY
        } else if stone
            .as_ref()
            .is_some_and(|stone| stone.challenger.is_some())
        {
            ERROR_STONE_TAKEN
        } else if named != 0 && !self.rift.stones.contains_key(&named) && !stone_reference(named)
            || stone
                .as_ref()
                .is_some_and(|stone| stone.scene != req.scene_entry)
        {
            crate::ERROR_PARAMETER
        } else {
            0
        };
        let mut members = Vec::new();
        let mut team = None;
        let mut result = result;
        if result == 0 {
            let Some(stone) = stone.as_ref() else {
                return self
                    .finish_onepiece_entry(session_id, crate::ERROR_PARAMETER)
                    .await;
            };
            let Some(party) = self.parties.team_of(role.row.id).cloned() else {
                result = ERROR_NO_PARTY;
                return self.finish_onepiece_entry(session_id, result).await;
            };
            if party.leader != role.row.id {
                result = 274;
            } else {
                let (low, high) = self.rift_party_size();
                if party.members.len() < low {
                    result = ERROR_PARTY_TOO_SMALL;
                } else if party.members.len() > high {
                    result = ERROR_PARTY_TOO_LARGE;
                } else {
                    for member in &party.members {
                        let Some(member_session) = self.role_owner.get(&member.guid).copied()
                        else {
                            result = crate::party::ERROR_PLAYER_OFFLINE;
                            break;
                        };
                        let error = self.rift_member_error(member_session, stone, None);
                        if error != 0 {
                            result = error;
                            break;
                        }
                        members.push(member_session);
                    }
                    team = Some(party);
                }
            }
        }
        if result == 0 {
            if let Some(init) = req
                .init_data
                .as_ref()
                .and_then(|init| init.hidden_treasure_init_data.as_ref())
            {
                if !init.player_ids.is_empty() {
                    let mut expected = members
                        .iter()
                        .filter_map(|session| {
                            self.sessions
                                .get(session)
                                .and_then(|session| session.role.as_ref())
                                .map(|role| role.row.id)
                        })
                        .collect::<Vec<_>>();
                    let mut actual = init.player_ids.clone();
                    expected.sort_unstable();
                    actual.sort_unstable();
                    if expected != actual {
                        result = crate::ERROR_PARAMETER;
                    }
                }
            }
        }
        if result != 0 {
            return self.finish_onepiece_entry(session_id, result).await;
        }
        let (Some(stone), Some(team)) = (stone, team) else {
            return self
                .finish_onepiece_entry(session_id, crate::ERROR_PARAMETER)
                .await;
        };
        let Some(claimed) = self.rift.stones.get_mut(&stone.uid).map(|entry| {
            entry.challenger = Some(role.row.id);
            entry.clone()
        }) else {
            return self
                .finish_onepiece_entry(session_id, crate::npc::ERROR_NPC_MISSING)
                .await;
        };
        self.send_rift_stone_state(&claimed);
        self.rift.next_vote_id = self.rift.next_vote_id.saturating_add(1);
        let vote_id = self.rift.next_vote_id;
        let mut ready = HashSet::new();
        ready.insert(session_id);
        let deadline_ms = crate::now_ms().saturating_add(
            self.world_data
                .data()
                .table("PublicParamConfig")
                .get("GetInPositionMaxTime")
                .and_then(int_value)
                .unwrap_or(30)
                .max(1)
                .saturating_mul(1000) as u64,
        );
        let vote = Vote {
            id: vote_id,
            leader_session: session_id,
            leader_role: role.row.id,
            team,
            stone: stone.clone(),
            stone_uid: stone.uid,
            ready,
            deadline_ms,
            closed: false,
        };
        for member in &members {
            self.rift.votes_by_session.insert(*member, vote_id);
        }
        self.rift.votes.insert(vote_id, vote.clone());
        self.send_rift_vote(&vote, false, 0, 0);
        self.finish_onepiece_entry(session_id, 0).await
    }

    async fn finish_onepiece_entry(
        &mut self,
        session_id: u64,
        result: i32,
    ) -> Result<bool, String> {
        self.send_game(
            session_id,
            crate::msg_id::DUNGEON_ENTER,
            &EnterDungeonRsp { result },
        );
        Ok(true)
    }

    async fn begin_rift_run(&mut self, vote: Vote, stone: Stone) -> Result<(), String> {
        let data = self.world_data.data().clone();
        let Some(point) = rift_arrival(&data, &self.world_data, stone.scene) else {
            self.cancel_rift_vote(vote.id, crate::ERROR_PARAMETER, 0);
            return Ok(());
        };
        let mut members = Vec::new();
        let mut updates = Vec::new();
        let mut return_points = HashMap::new();
        for member in &vote.team.members {
            let Some(session_id) = self.role_owner.get(&member.guid).copied() else {
                self.cancel_rift_vote(vote.id, crate::party::ERROR_PLAYER_OFFLINE, member.guid);
                return Ok(());
            };
            let Some(role) = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
            else {
                self.cancel_rift_vote(vote.id, crate::party::ERROR_PLAYER_OFFLINE, member.guid);
                return Ok(());
            };
            let raw = self
                .roles
                .load_dungeon_state(role.row.id)
                .await
                .map_err(|error| error.to_string())?;
            let mut state = match raw.as_deref() {
                Some(bytes) => serde_json::from_slice::<crate::dungeons::DungeonState>(bytes)
                    .map_err(|error| format!("corrupt dungeon state: {error}"))?,
                None => crate::dungeons::DungeonState::default(),
            };
            let return_position = crate::dungeons::DungeonReturnPosition {
                scene: role.scene,
                x: role.pos[0],
                y: role.pos[1],
                z: role.pos[2],
                face: role.face,
            };
            state.return_position = Some(return_position.clone());
            let encoded = serde_json::to_vec(&state).map_err(|error| error.to_string())?;
            return_points.insert(role.row.id, return_position);
            updates.push((role.row.id, raw, encoded));
            members.push(session_id);
        }
        if let Err(error) = self.roles.save_dungeon_states(updates).await {
            warn!(%error, "Rift return-point save failed");
            self.cancel_rift_vote(vote.id, crate::ERROR_PARAMETER, 0);
            return Ok(());
        }
        self.next_instance_id = self.next_instance_id.saturating_add(1);
        let instance_id = self.next_instance_id;
        let started_ms = crate::now_ms();
        let run = Run {
            id: instance_id,
            stone,
            team: vote.team.clone(),
            leader_session: vote.leader_session,
            leader_role: vote.leader_role,
            members,
            loaded: HashSet::new(),
            return_points,
            started_ms,
            deadline_ms: started_ms.saturating_add(180_000),
            settled: false,
            wipe_since_ms: None,
            boss_uid: None,
            spawning: false,
            staged_rewards: None,
        };
        self.rift.runs.insert(instance_id, run.clone());
        for member in &run.members {
            self.rift.runs_by_session.insert(*member, instance_id);
        }
        self.rift.votes.remove(&vote.id);
        self.rift
            .votes_by_session
            .retain(|_, current| *current != vote.id);
        for member in &run.members {
            self.send_game(
                *member,
                crate::msg_id::DUNGEON_ENTER,
                &EnterDungeonRsp { result: 0 },
            );
            self.cross_map_travel(*member, run.stone.scene, point, instance_id);
        }
        Ok(())
    }

    pub(crate) fn rift_run_id(&self, session_id: u64) -> Option<i64> {
        self.rift.run_id(session_id)
    }

    pub(crate) fn in_rift_fight(&self, session_id: u64) -> bool {
        self.rift.run_id(session_id).is_some_and(|id| {
            self.rift.runs.get(&id).is_some_and(|run| {
                !run.settled
                    && self
                        .sessions
                        .get(&session_id)
                        .and_then(|session| session.role.as_ref())
                        .is_some_and(|role| role.instance_id == id)
            })
        })
    }

    fn present_rift_sessions(&self, run: &Run) -> Vec<u64> {
        run.members
            .iter()
            .copied()
            .filter(|session_id| {
                self.rift.runs_by_session.get(session_id) == Some(&run.id)
                    && self
                        .sessions
                        .get(session_id)
                        .and_then(|session| session.role.as_ref())
                        .is_some_and(|role| role.instance_id == run.id)
            })
            .collect()
    }

    pub(crate) fn on_rift_scene_loaded(&mut self, session_id: u64) {
        let Some(run_id) = self.rift.run_id(session_id) else {
            return;
        };
        let Some(run) = self.rift.runs.get(&run_id).cloned() else {
            return;
        };
        if run.settled {
            return;
        }
        if let Some(run) = self.rift.runs.get_mut(&run_id) {
            run.loaded.insert(session_id);
        }
        let init = HiddenTreasureInitData {
            npc_scene_id: run.stone.map,
            npc_id: run.stone.uid,
            npc_entry_id: i64::from(run.stone.npc_id),
            monster_entry_id: i64::from(run.stone.boss),
            wave_end_time: run.deadline_ms as i64,
            player_ids: run.team.members.iter().map(|member| member.guid).collect(),
        };
        self.send_game(
            session_id,
            crate::msg_id::DUNGEON_BASE_INFO,
            &DungeonBaseInfoNotify {
                dungeon_entry: run.stone.scene,
                dungeon_id: run.id,
                stage: 1,
                level: 1,
                init_data: Some(DungeonInitData {
                    hidden_treasure_init_data: Some(init),
                    ..Default::default()
                }),
                stage_module_data: Some(DungeonStageModuleData {
                    map_state: 1,
                    stage: 1,
                    stage_start_time: run.started_ms as i64,
                    stage_end_time: run.deadline_ms as i64,
                    ..Default::default()
                }),
                change_type: ro3_proto::romsg::dungeon_base_info_notify::EChangeType::All as i32,
                ..Default::default()
            },
        );
        if self
            .rift
            .runs
            .get(&run_id)
            .is_none_or(|run| run.boss_uid.is_some() || run.spawning)
        {
            return;
        }
        let data = self.world_data.data().clone();
        let Some(template) = ro3_data::MonsterTemplate::resolve(&data, run.stone.boss) else {
            self.rift.pending_settlements.push((run_id, false));
            return;
        };
        let Some(point) = rift_arrival(&data, &self.world_data, run.stone.scene) else {
            self.rift.pending_settlements.push((run_id, false));
            return;
        };
        if let Some(run) = self.rift.runs.get_mut(&run_id) {
            run.spawning = true;
        }
        let unit = self.spawn_monster(
            run.stone.scene,
            run.id,
            template,
            SpawnPoint {
                id: 0,
                x: point.x,
                y: point.y,
                z: point.z,
                face: point.face,
                config_id: run.stone.boss,
            },
            0,
            0,
        );
        let Some(run) = self.rift.runs.get_mut(&run_id) else {
            return;
        };
        run.spawning = false;
        run.boss_uid = Some(unit.uid);
        let loaded = run.loaded.iter().copied().collect::<Vec<_>>();
        for member in loaded {
            self.sync_aoi(member, false);
        }
    }

    pub(crate) fn queue_rift_kill(&mut self, instance_id: i64, uid: i64, _now_ms: u64) {
        let Some(run) = self.rift.runs.get(&instance_id) else {
            return;
        };
        if run.boss_uid == Some(uid) && !run.settled {
            self.rift.pending_settlements.push((instance_id, true));
        }
    }

    async fn stage_onepiece_rewards(
        &self,
        run: &Run,
        present: &[u64],
        now_ms: u64,
    ) -> Result<Vec<OnePieceSettlement>, ()> {
        let data = self.world_data.data().clone();
        let now_secs = (now_ms / 1000) as i64;
        let day = crate::timed_battle::day_index(now_secs, self.config.utc_offset_seconds);
        let week = crate::timed_battle::week_index(day);
        let star = data
            .table("OnePieceMonsterConfig")
            .values()
            .find(|row| int(row, "_iStarId") == i64::from(run.stone.star))
            .ok_or(())?;
        let mut settlements = Vec::new();
        for session_id in present {
            let role = self
                .sessions
                .get(session_id)
                .and_then(|session| session.role.as_ref())
                .ok_or(())?;
            let mut timed = self.timed_battle.get(&role.row.id).cloned().ok_or(())?;
            let expected_timed = self
                .roles
                .load_timed_battle(role.row.id)
                .await
                .map_err(|_| ())?;
            timed.reconcile_rift(day, week);
            let base = crate::awards::resolve(
                &data,
                int(star, "_iAward"),
                role.row.level,
                role.row.career,
                0,
                &mut rand::thread_rng(),
            )
            .map_err(|_| ())?;
            let mut extra = Vec::new();
            let extra_limit = data
                .table("PublicParamConfig")
                .get("OnePieceExtraRewardRestric")
                .and_then(int_value)
                .unwrap_or(1020);
            if i64::from(timed.one_piece_extra_used) < restrict_max(&data, extra_limit) {
                for (grant, cap) in restricted_extra(&data, int(star, "_iExtraAward"))? {
                    let prior = i64::from(
                        timed
                            .one_piece_week_items
                            .get(&grant.entry)
                            .copied()
                            .unwrap_or(0),
                    );
                    let count = if cap > 0 {
                        grant.count.min((cap - prior).max(0))
                    } else {
                        grant.count
                    };
                    if count <= 0 {
                        continue;
                    }
                    let grant = crate::awards::Grant { count, ..grant };
                    timed.one_piece_week_items.insert(
                        grant.entry,
                        i32::try_from(prior.saturating_add(count)).map_err(|_| ())?,
                    );
                    extra.push(grant);
                }
                if !extra.is_empty() {
                    timed.one_piece_extra_used = timed.one_piece_extra_used.saturating_add(1);
                }
            }
            if base.grants.is_empty() && extra.is_empty() {
                return Err(());
            }
            let elapsed = now_ms.saturating_sub(run.started_ms).max(1) as i64;
            let previous = timed
                .one_piece_best_milliseconds
                .get(&run.stone.scene)
                .copied()
                .unwrap_or(0);
            let record = previous == 0 || elapsed < previous;
            if record {
                timed
                    .one_piece_best_milliseconds
                    .insert(run.stone.scene, elapsed);
            }
            let mut task_update = None;
            if let Some((book, raw)) = role.task_book.as_ref() {
                let mut next = book.clone();
                crate::tasks::advance_onepiece_targets(&mut next, &self.task_index.defs, &data);
                let bytes = next.encode_to_vec();
                task_update = Some((raw.clone(), bytes));
            }
            let result = DungeonResNotify {
                dungeon_entry: run.stone.scene,
                res: DungeonRes::Success as i32,
                data: Some(DungeonResData {
                    data: Some(ro3_proto::romsg::dungeon_res_data::Data::OnePieceData(
                        OnePieceDungeonResData {
                            base_reward: base.grants.iter().map(grant_notice).collect(),
                            extra_reward: extra.iter().map(grant_notice).collect(),
                            pass_time: elapsed,
                            is_new_record: record,
                            boss_level: run.stone.star,
                        },
                    )),
                }),
                ..Default::default()
            }
            .encode_to_vec();
            let grants = serde_json::to_vec(
                &base
                    .grants
                    .iter()
                    .chain(extra.iter())
                    .map(|grant| (grant.entry, grant.count))
                    .collect::<Vec<(i32, i64)>>(),
            )
            .map_err(|_| ())?;
            let next_timed = timed.encode().map_err(|_| ())?;
            let (expected_task, next_task) = match task_update {
                Some((expected, next)) => (expected, Some(next)),
                None => (None, None),
            };
            settlements.push(OnePieceSettlement {
                source_key: format!(
                    "timed_battle/onepiece/{}/{}/{}/{}",
                    run.id, run.stone.uid, run.started_ms, role.row.id
                ),
                match_id: run.id,
                entry: run.stone.scene as i32,
                role_id: role.row.id,
                expected_timed,
                next_timed,
                expected_task,
                next_task,
                grants,
                costs: b"[]".to_vec(),
                result,
            });
        }
        Ok(settlements)
    }

    async fn settle_rift_run(&mut self, run_id: i64, win: bool) -> Result<(), String> {
        let Some(run) = self.rift.runs.get(&run_id).cloned() else {
            return Ok(());
        };
        if run.settled {
            return Ok(());
        }
        let now_ms = crate::now_ms();
        let present = self.present_rift_sessions(&run);
        let mut settlements = Vec::new();
        let mut win = win;
        if win {
            if let Some(cached) = run.staged_rewards.clone() {
                settlements = cached;
            } else {
                match self.stage_onepiece_rewards(&run, &present, now_ms).await {
                    Ok(staged) if !staged.is_empty() => {
                        if let Some(run) = self.rift.runs.get_mut(&run_id) {
                            run.staged_rewards = Some(staged.clone());
                        }
                        settlements = staged;
                    }
                    _ => win = false,
                }
            }
        }
        if win {
            if let Err(error) = self
                .roles
                .save_onepiece_settlements(settlements.clone())
                .await
            {
                warn!(run = run_id, %error, "Rift settlement commit failed; will retry");
                return Err(error.to_string());
            }
            for settlement in &settlements {
                let timed = crate::timed_battle::State::decode(&settlement.next_timed)
                    .map_err(|error| format!("invalid staged timed state: {error}"))?;
                self.timed_battle.insert(settlement.role_id, timed);
                if let Some(session) = self
                    .role_owner
                    .get(&settlement.role_id)
                    .copied()
                    .filter(|session| present.contains(session))
                {
                    if let Some(role) = self
                        .sessions
                        .get_mut(&session)
                        .and_then(|session| session.role.as_mut())
                    {
                        if let Some(bytes) = &settlement.next_task {
                            let book = ro3_proto::romsg::DbTaskInfo::decode(bytes.as_slice())
                                .map_err(|error| format!("invalid staged task book: {error}"))?;
                            role.task_book = Some((book, settlement.expected_task.clone()));
                        }
                    }
                }
            }
        }
        let lost = DungeonResNotify {
            dungeon_entry: run.stone.scene,
            res: DungeonRes::Fail as i32,
            data: Some(DungeonResData {
                data: Some(ro3_proto::romsg::dungeon_res_data::Data::OnePieceData(
                    OnePieceDungeonResData {
                        pass_time: now_ms.saturating_sub(run.started_ms) as i64,
                        is_new_record: false,
                        boss_level: run.stone.star,
                        ..Default::default()
                    },
                )),
            }),
            ..Default::default()
        }
        .encode_to_vec();
        if let Some(run) = self.rift.runs.get_mut(&run_id) {
            run.settled = true;
        }
        self.rift
            .runs_by_session
            .retain(|_, current| *current != run_id);
        if win {
            self.remove_rift_stone(&run.stone);
        } else if let Some(stone) = self.rift.stones.get_mut(&run.stone.uid) {
            if stone.challenger == Some(run.leader_role) {
                stone.challenger = None;
                let stone = stone.clone();
                self.send_rift_stone_state(&stone);
            }
        }
        for session_id in &present {
            if win {
                let Some(settlement) = settlements.iter().find(|settlement| {
                    self.sessions
                        .get(session_id)
                        .and_then(|session| session.role.as_ref())
                        .is_some_and(|role| role.row.id == settlement.role_id)
                }) else {
                    continue;
                };
                if let Err(error) = Box::pin(self.deliver_timed_battle_payload(
                    *session_id,
                    &settlement.source_key,
                    &settlement.grants,
                    &settlement.result,
                ))
                .await
                {
                    warn!(%error, "Rift award delivery deferred to login");
                }
            } else {
                self.send_game_encoded(*session_id, crate::msg_id::DUNGEON_RESULT, &lost);
            }
        }
        self.cleanup_instance_monsters(run_id);
        self.rift.runs.remove(&run_id);
        for session_id in present {
            let Some(role) = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
            else {
                continue;
            };
            let role_id = role.row.id;
            let return_point = run.return_points.get(&role_id).cloned().unwrap_or(
                crate::dungeons::DungeonReturnPosition {
                    scene: run.stone.map,
                    x: run.stone.point.x,
                    y: run.stone.point.y,
                    z: run.stone.point.z,
                    face: run.stone.point.face,
                },
            );
            if let Some(role) = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())
            {
                role.dead = false;
                role.hp = crate::property_value(&role.properties, attr::MAX_HP).max(1);
                role.sp = crate::property_value(&role.properties, attr::MAX_SP).max(0);
                role.revive_deadline_ms = 0;
            }
            self.cross_map_travel(
                session_id,
                return_point.scene,
                MapPoint {
                    x: return_point.x,
                    y: return_point.y,
                    z: return_point.z,
                    face: return_point.face,
                },
                0,
            );
        }
        Ok(())
    }

    pub(crate) async fn confirm_rift_ready(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<bool, String> {
        let Ok(req) = ConfirmTeamDungeonReq::decode(body) else {
            return Ok(false);
        };
        let Some(vote_id) = self.rift.vote_id(session_id) else {
            return Ok(false);
        };
        let Some(vote) = self.rift.votes.get(&vote_id).cloned() else {
            return Ok(false);
        };
        let error = if vote.closed {
            crate::ERROR_PARAMETER
        } else if self.rift_vote_changed(&vote) {
            crate::party::ERROR_MEMBER_LEFT
        } else {
            0
        };
        self.send_game(
            session_id,
            CONFIRM_READY,
            &ConfirmTeamDungeonRsp { result: error },
        );
        if vote.closed {
            return Ok(true);
        }
        if error != 0 || !req.is_agree {
            self.cancel_rift_vote(
                vote_id,
                if error != 0 { error } else { ERROR_DECLINED },
                self.sessions
                    .get(&session_id)
                    .and_then(|session| session.role.as_ref())
                    .map_or(0, |role| role.row.id),
            );
            return Ok(true);
        }
        let Some(vote) = self.rift.votes.get_mut(&vote_id).map(|vote| {
            vote.ready.insert(session_id);
            vote.clone()
        }) else {
            return Ok(true);
        };
        self.send_rift_vote(&vote, false, 0, 0);
        if vote.ready.len() != vote.team.members.len() {
            return Ok(true);
        }
        let Some(stone) = self.rift.stones.get(&vote.stone_uid).cloned() else {
            self.cancel_rift_vote(vote_id, crate::npc::ERROR_NPC_MISSING, 0);
            return Ok(true);
        };
        if self.rift.round < 0 || stone.challenger != Some(vote.leader_role) {
            self.cancel_rift_vote(vote_id, crate::npc::ERROR_NPC_MISSING, 0);
            return Ok(true);
        }
        for member in &vote.team.members {
            let Some(member_session) = self.role_owner.get(&member.guid).copied() else {
                self.cancel_rift_vote(vote_id, crate::party::ERROR_PLAYER_OFFLINE, member.guid);
                return Ok(true);
            };
            let error = self.rift_member_error(member_session, &stone, Some(vote_id));
            if error != 0 {
                self.cancel_rift_vote(vote_id, error, member.guid);
                return Ok(true);
            }
        }
        self.begin_rift_run(vote, stone).await?;
        Ok(true)
    }

    pub(crate) fn remind_rift_ready(&mut self, session_id: u64, body: &[u8]) -> bool {
        let Ok(req) = TeamConfirmRemindersReq::decode(body) else {
            return false;
        };
        let Some(vote_id) = self.rift.vote_id(session_id) else {
            return false;
        };
        let Some(vote) = self.rift.votes.get(&vote_id).cloned() else {
            return false;
        };
        let target = vote
            .team
            .members
            .iter()
            .find(|member| member.guid == req.reminders_guid)
            .and_then(|member| self.role_owner.get(&member.guid).copied());
        let leader_role = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map_or(0, |role| role.row.id);
        let error = if vote.closed
            || vote.leader_session != session_id
            || target.is_none()
            || target.is_some_and(|target| vote.ready.contains(&target))
            || req.player_id != leader_role
            || req.reminders_guid == leader_role
        {
            crate::party::ERROR_NO_PERMISSION
        } else {
            0
        };
        self.send_game(
            session_id,
            REMIND,
            &TeamConfirmRemindersResp { result: error },
        );
        if error == 0 {
            if let Some(target) = target {
                self.send_game(
                    target,
                    REMIND_NOTIFY,
                    &TeamConfirmRemindersNotify {
                        member_guid: leader_role,
                    },
                );
            }
        }
        true
    }

    pub(crate) fn rift_leave(&mut self, session_id: u64, instance_id: i64) {
        if instance_id == 0 {
            return;
        }
        let Some(run_id) = self.rift.run_id(session_id) else {
            return;
        };
        self.rift.runs_by_session.remove(&session_id);
        if let Some(run) = self.rift.runs.get_mut(&run_id) {
            run.loaded.remove(&session_id);
            if run.settled {
                return;
            }
        }
        let Some(run) = self.rift.runs.get(&run_id).cloned() else {
            return;
        };
        let present = self.present_rift_sessions(&run);
        if present.is_empty()
            || present.iter().all(|session| {
                self.sessions
                    .get(session)
                    .and_then(|session| session.role.as_ref())
                    .is_some_and(|role| role.dead)
            })
        {
            self.rift.pending_settlements.push((run_id, false));
        }
    }

    fn evict_unloaded_rift_members(&mut self, run_id: i64) {
        let Some(run) = self.rift.runs.get(&run_id).cloned() else {
            return;
        };
        let unloaded = run
            .members
            .iter()
            .copied()
            .filter(|session_id| !run.loaded.contains(session_id))
            .collect::<Vec<_>>();
        if unloaded.is_empty() {
            return;
        }
        if let Some(run) = self.rift.runs.get_mut(&run_id) {
            run.members
                .retain(|session_id| !unloaded.contains(session_id));
        }
        for session_id in &unloaded {
            self.rift.runs_by_session.remove(session_id);
        }
        for session_id in unloaded {
            let Some(role) = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
            else {
                continue;
            };
            let Some(point) = run.return_points.get(&role.row.id).cloned() else {
                continue;
            };
            self.cross_map_travel(
                session_id,
                point.scene,
                MapPoint {
                    x: point.x,
                    y: point.y,
                    z: point.z,
                    face: point.face,
                },
                0,
            );
        }
    }

    async fn tick_rift_runs(&mut self) {
        let pending = std::mem::take(&mut self.rift.pending_settlements);
        for (run_id, win) in pending {
            if let Err(error) = Box::pin(self.settle_rift_run(run_id, win)).await {
                warn!(run = run_id, %error, "Rift settlement retry queued");
                self.rift.pending_settlements.push((run_id, win));
            }
        }
        let now_ms = crate::now_ms();
        let mut failures = Vec::new();
        let runs = self
            .rift
            .runs
            .iter()
            .map(|(run_id, run)| (*run_id, run.clone()))
            .collect::<Vec<_>>();
        for (run_id, run) in runs {
            if run.settled {
                continue;
            }
            if now_ms >= run.started_ms.saturating_add(60_000) {
                self.evict_unloaded_rift_members(run_id);
            }
            let present = self.present_rift_sessions(&run);
            if now_ms >= run.deadline_ms || present.is_empty() {
                failures.push(run_id);
                continue;
            }
            let all_dead = present.iter().all(|session_id| {
                self.sessions
                    .get(session_id)
                    .and_then(|session| session.role.as_ref())
                    .is_some_and(|role| role.dead)
            });
            if all_dead {
                if let Some(run) = self.rift.runs.get_mut(&run_id) {
                    let since = *run.wipe_since_ms.get_or_insert(now_ms);
                    if now_ms.saturating_sub(since) >= 3_000 {
                        failures.push(run_id);
                    }
                }
            } else if let Some(run) = self.rift.runs.get_mut(&run_id) {
                run.wipe_since_ms = None;
            }
        }
        for run_id in failures {
            if let Err(error) = Box::pin(self.settle_rift_run(run_id, false)).await {
                warn!(run = run_id, %error, "Rift failure settlement retry queued");
                self.rift.pending_settlements.push((run_id, false));
            }
        }
    }

    pub(crate) async fn tick_rift(&mut self) {
        Box::pin(self.tick_rift_runs()).await;
        let now_secs = crate::now_secs() as i64;
        let round = current_round(
            self.world_data.data().as_ref(),
            now_secs,
            self.config.utc_offset_seconds,
        );
        if round == self.rift.round {
            let now_ms = crate::now_ms();
            let expired = self
                .rift
                .votes
                .values()
                .filter(|vote| !vote.closed && vote.deadline_ms <= now_ms)
                .map(|vote| vote.id)
                .collect::<Vec<_>>();
            for vote_id in expired {
                self.cancel_rift_vote(vote_id, crate::ERROR_PARAMETER, 0);
            }
            return;
        }
        let votes = self.rift.votes.keys().copied().collect::<Vec<_>>();
        for vote_id in votes {
            self.cancel_rift_vote(vote_id, crate::npc::ERROR_NPC_MISSING, 0);
        }
        let old_scenes = self
            .rift
            .stones
            .values()
            .map(|stone| stone.map)
            .collect::<HashSet<_>>();
        self.rift.round = round;
        self.rift.resolved = false;
        self.rift.stones.clear();
        self.rift.map_totals.clear();
        if round >= 0 {
            place_round(
                self.world_data.data().as_ref(),
                &self.world_data,
                &mut self.rift,
                &mut rand::thread_rng(),
            );
        }
        let new_scenes = self
            .rift
            .stones
            .values()
            .map(|stone| stone.map)
            .collect::<HashSet<_>>();
        let scenes = old_scenes.union(&new_scenes).copied().collect::<Vec<_>>();
        for scene in scenes {
            let sessions = self
                .scenes
                .get(&scene)
                .into_iter()
                .flatten()
                .copied()
                .collect::<Vec<_>>();
            for session_id in sessions {
                self.sync_aoi(session_id, false);
            }
        }
        let sessions = self.sessions.keys().copied().collect::<Vec<_>>();
        let viewers = sessions
            .iter()
            .copied()
            .filter(|session_id| {
                self.sessions
                    .get(session_id)
                    .is_some_and(|session| session.role.is_some())
            })
            .collect::<Vec<_>>();
        for session_id in &sessions {
            self.send_one_piece_map(*session_id);
        }
        for map in &new_scenes {
            if let Some(notice) = self.rift_open_chat(*map) {
                for session_id in &viewers {
                    self.send_game(*session_id, SYSTEM_BROADCAST, &notice);
                }
            }
        }
    }

    pub(crate) fn rift_interact(&mut self, session_id: u64, body: &[u8]) -> bool {
        let Ok(req) = NpcInteractionReq::decode(body) else {
            return false;
        };
        if !is_rift_uid(req.npc_uid) {
            return false;
        }
        let role = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref());
        let now_secs = crate::now_secs() as i64;
        let result = if let Some(role) = role {
            let Some(stone) = self.rift.stones.get(&req.npc_uid) else {
                return self.finish_rift_interaction(
                    session_id,
                    req,
                    crate::npc::ERROR_NPC_MISSING,
                );
            };
            if role.scene != stone.map
                || !interaction_ids(self.world_data.data().as_ref(), stone)
                    .contains(&i64::from(req.interaction_id))
            {
                crate::npc::ERROR_NPC_MISSING
            } else if role.scene_loading {
                crate::npc::ERROR_SWITCHING_SCENES
            } else {
                let dx = role.pos[0] - stone.point.x;
                let dz = role.pos[2] - stone.point.z;
                if dx * dx + dz * dz > REACH * REACH {
                    crate::npc::ERROR_NPC_TOO_FAR
                } else if !self.rift_open(role, now_secs) {
                    crate::ERROR_FEATURE_UNAVAILABLE
                } else if role.instance_id != 0 {
                    ERROR_DUNGEON_BUSY
                } else if stone.challenger.is_some() {
                    ERROR_STONE_TAKEN
                } else {
                    0
                }
            }
        } else {
            crate::npc::ERROR_NPC_MISSING
        };
        self.finish_rift_interaction(session_id, req, result)
    }

    fn finish_rift_interaction(
        &mut self,
        session_id: u64,
        req: NpcInteractionReq,
        result: i32,
    ) -> bool {
        if result == 0 {
            self.sync_rift_restriction(session_id);
        }
        self.send_game(
            session_id,
            32700,
            &NpcInteractionRsp {
                result,
                req: Some(req),
            },
        );
        true
    }

    pub(crate) fn send_one_piece_map(&mut self, session_id: u64) {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        let now_secs = crate::now_secs() as i64;
        let open = self.rift_open(role, now_secs);
        let notice = HiddenTreasureMapInfoNotify {
            round_state: i32::from(open),
            npc_count: if open {
                self.rift.remaining(role.scene)
            } else {
                0
            },
            end_time: round_end(
                self.rift.round,
                self.world_data.data().as_ref(),
                now_secs,
                self.config.utc_offset_seconds,
            ),
            max_npc_count: if open {
                self.rift.map_totals.get(&role.scene).copied().unwrap_or(0)
            } else {
                0
            },
        };
        self.send_game(session_id, MAP_INFO, &notice);
    }

    pub(crate) async fn one_piece_info(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let _ = HiddenTreasureRoundInfoReq::decode(body)
            .map_err(|_| "bad HiddenTreasureRoundInfoReq")?;
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            self.send_game(
                session_id,
                ROUND_INFO,
                &HiddenTreasureRoundInfoResp {
                    result: crate::ERROR_PARAMETER,
                    ..Default::default()
                },
            );
            return Ok(());
        };
        let now_secs = crate::now_secs() as i64;
        let open = self.rift_open(&role, now_secs);
        let (start, end) = window(
            self.world_data.data().as_ref(),
            now_secs,
            self.config.utc_offset_seconds,
        )
        .unwrap_or((0, 0));
        let mut response = HiddenTreasureRoundInfoResp {
            result: 0,
            is_open: open,
            cur_index: if open {
                ((self.rift.round - start) / ROUND_SECONDS + 1).clamp(0, i32::MAX as i64) as i32
            } else {
                0
            },
            next_open_time: if start > now_secs { start } else { 0 },
            ..Default::default()
        };
        let mut index = 1_i32;
        let mut round = start;
        while round < end {
            response.time_map.insert(
                index,
                HiddenTreasureRoundInfo {
                    index,
                    start_time: round.saturating_mul(1000),
                    end_time: end
                        .min(round.saturating_add(ROUND_SECONDS))
                        .saturating_mul(1000),
                },
            );
            round = round.saturating_add(ROUND_SECONDS);
            index = index.saturating_add(1);
        }
        let day = crate::timed_battle::day_index(now_secs, self.config.utc_offset_seconds);
        let week = crate::timed_battle::week_index(day);
        for (item, restrict) in vault_items(self.world_data.data().as_ref()) {
            let cur_gain_count = self
                .timed_battle
                .get(&role.row.id)
                .filter(|state| state.one_piece_week == week)
                .and_then(|state| state.one_piece_week_items.get(&item))
                .copied()
                .unwrap_or(0);
            response.item_info.push(HiddenTreasureGainItemInfo {
                item_id: item,
                cur_gain_count: i64::from(cur_gain_count),
                max_gain_count: restrict_max(self.world_data.data().as_ref(), restrict),
            });
        }
        if open {
            for (&map, &total) in &self.rift.map_totals {
                response.scene_info.insert(
                    map,
                    HiddenTreasureSceneLineInfo {
                        scene_uid: map,
                        scene_entry: map,
                        line_num: 1,
                        npc_remain_count: i64::from(self.rift.remaining(map)),
                        npc_round_count: i64::from(total),
                    },
                );
            }
        }
        self.send_game(session_id, ROUND_INFO, &response);
        self.sync_rift_restriction(session_id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::SeedableRng;
    use ro3_proto::romsg::EHiddenTreasureRoundState;
    use std::sync::Arc;

    fn write(root: &std::path::Path, name: &str, value: serde_json::Value) {
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config").join(format!("{name}.json")),
            serde_json::to_vec(&value).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn window_and_round_boundaries_follow_local_time_and_overnight_windows() {
        let root = std::env::temp_dir().join(format!(
            "ro3-rift-window-{}-{}",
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
            serde_json::json!({"200":{"_kTime":[1000,2200],"_kDay":[1,2,3,4,5,6,7]}}),
        );
        let data = GameData::load(&root);
        let at = |hour: i64, minute: i64| 20_000_i64 * 86_400 + hour * 3600 + minute * 60;
        assert_eq!(window(&data, at(9, 59), 0), Some((at(10, 0), at(22, 0))));
        assert_eq!(current_round(&data, at(9, 59), 0), -1);
        assert_eq!(current_round(&data, at(10, 0), 0), at(10, 0));
        assert_eq!(current_round(&data, at(11, 59), 0), at(10, 0));
        assert_eq!(current_round(&data, at(12, 0), 0), at(12, 0));
        assert_eq!(current_round(&data, at(21, 59), 0), at(20, 0));
        assert_eq!(current_round(&data, at(22, 0), 0), -1);
        write(
            &root,
            "DailyActivityConfig",
            serde_json::json!({"200":{"_kTime":[2200,1000],"_kDay":[1,2,3,4,5,6,7]}}),
        );
        let data = GameData::load(&root);
        assert_eq!(
            window(&data, at(23, 0), 0),
            Some((at(22, 0), at(10, 0) + 86_400))
        );
        write(
            &root,
            "DailyActivityConfig",
            serde_json::json!({"200":{"_kTime":[1000,2200],"_kDay":[5]}}),
        );
        let data = GameData::load(&root);
        assert_eq!(window(&data, at(12, 0), 0), Some((at(10, 0), at(22, 0))));
        write(
            &root,
            "DailyActivityConfig",
            serde_json::json!({"200":{"_kTime":[1000,2200],"_kDay":[1]}}),
        );
        let data = GameData::load(&root);
        assert_eq!(
            window(&data, at(12, 0), 0),
            Some((20_003 * 86_400 + 10 * 3_600, 20_003 * 86_400 + 22 * 3_600))
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn planner_places_distinct_weighted_maps_with_star_budgets_and_wire_identity() {
        let root = std::env::temp_dir().join(format!(
            "ro3-rift-place-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::create_dir_all(root.join("sceneeditor")).unwrap();
        write(
            &root,
            "PublicParamConfig",
            serde_json::json!({"OnePieceMapRefresh":[3,3]}),
        );
        let maps = serde_json::json!({
            "1":{"_iId":1,"_iMapWeight":1000,"_kMonsterPoint":[11,12],"_kStarWeight":[[1,1000],[2,1000]]},
            "2":{"_iId":2,"_iMapWeight":1000,"_kMonsterPoint":[21],"_kStarWeight":[[1,1000],[2,1000]]},
            "3":{"_iId":3,"_iMapWeight":1000,"_kMonsterPoint":[31],"_kStarWeight":[[1,1000],[2,1000]]}
        });
        write(&root, "OnePieceMapConfig", maps);
        write(
            &root,
            "OnePieceMonsterConfig",
            serde_json::json!({
                "101":{"_iId":101,"_iStarId":1,"_iRefreshCount":2,"_kDungeonList":[[1001,1000]]},
                "102":{"_iId":102,"_iStarId":2,"_iRefreshCount":2,"_kDungeonList":[[1002,1000]]}
            }),
        );
        write(
            &root,
            "OnePieceRewardConfig",
            serde_json::json!({
                "1001":{"_iId":1001,"_iMonsterId":201}, "1002":{"_iId":1002,"_iMonsterId":202}
            }),
        );
        write(
            &root,
            "NPCConfig",
            serde_json::json!({
                "101":{"_iID":101,"_iInteractID":[9001]}, "102":{"_iID":102,"_iInteractID":[9001]},
                "201":{"_iID":201,"_kName":[1]}, "202":{"_iID":202,"_kName":[2]}
            }),
        );
        write(
            &root,
            "MapConfig",
            serde_json::json!({
                "1":{"_iID":1,"_kResSceneEditorName":"map_1"},
                "2":{"_iID":2,"_kResSceneEditorName":"map_2"},
                "3":{"_iID":3,"_kResSceneEditorName":"map_3"}
            }),
        );
        for (map, ids) in [(1, &[11, 12][..]), (2, &[21][..]), (3, &[31][..])] {
            let mut points = serde_json::Map::new();
            for (index, id) in ids.iter().enumerate() {
                points.insert(id.to_string(), serde_json::json!({"position":{"x":*id as f32,"y":0.0,"z":index as f32},"direction":0.0}));
            }
            std::fs::write(
                root.join("sceneeditor").join(format!("map_{map}.json")),
                serde_json::to_vec(&serde_json::json!({"m_kAllPoints":points})).unwrap(),
            )
            .unwrap();
        }
        let data = Arc::new(GameData::load(&root));
        let world = WorldData::new(data.clone());
        let mut runtime = Runtime::default();
        place_round(
            &data,
            &world,
            &mut runtime,
            &mut rand::rngs::StdRng::seed_from_u64(7),
        );
        assert_eq!(runtime.map_totals.len(), 3);
        assert_eq!(runtime.stones.len(), 4);
        assert!(runtime.stones.keys().all(|uid| is_rift_uid(*uid)));
        assert!(runtime.stones.values().all(|stone| {
            let custom = custom_data(stone);
            let param = custom.custom_param.unwrap();
            param.list_long_param[0] == i64::from(stone.star)
                && param.list_long_param[1] == stone.scene
                && param.list_long_param[2] == 1
                && stone.boss == if stone.star == 1 { 201 } else { 202 }
        }));
        for star in 1..=2 {
            assert!(
                runtime
                    .stones
                    .values()
                    .filter(|stone| stone.star == star)
                    .count()
                    <= 2
            );
        }
        write(
            &root,
            "PublicParamConfig",
            serde_json::json!({"OnePieceMapRefresh":[1,2]}),
        );
        let data = Arc::new(GameData::load(&root));
        let world = WorldData::new(data.clone());
        let mut saw_upper_bound = false;
        for seed in 0..64 {
            let mut runtime = Runtime::default();
            place_round(
                &data,
                &world,
                &mut runtime,
                &mut rand::rngs::StdRng::seed_from_u64(seed),
            );
            assert!((1..=2).contains(&runtime.map_totals.len()));
            saw_upper_bound |= runtime.map_totals.len() == 2;
        }
        assert!(
            saw_upper_bound,
            "inclusive map-count upper bound was never drawn"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    fn request(stone: &Stone) -> NpcInteractionReq {
        NpcInteractionReq {
            npc_uid: stone.uid,
            interaction_id: 9001,
            scene_config_id: stone.map,
            ..Default::default()
        }
    }

    async fn world_fixture() -> (
        crate::LoopState,
        tokio::sync::mpsc::Receiver<ro3_net::Outbound>,
        crate::tests::TestRoot,
    ) {
        let (mut state, rx, cleanup) = crate::life_forge::tests::fixture().await;
        let data_root = cleanup.0.join("data");
        let root = data_root.as_path();
        write(
            root,
            "DailyActivityConfig",
            serde_json::json!({
                "200":{"_kTime":[0,2400],"_kDay":[1,2,3,4,5,6,7]}
            }),
        );
        write(
            root,
            "PublicParamConfig",
            serde_json::json!({
                "OnePieceMapRefresh":[1,1],
                "OnePieceRewardPreview1":[9001,1020],
                "OnePieceMapBoxId":9002,
                "OnePieceMapBoxReId":1021
            }),
        );
        write(
            root,
            "RestrictConfig",
            serde_json::json!({
                "1020":{"_iID":1020,"_iMaxRestrictNum":10},
                "1021":{"_iID":1021,"_iMaxRestrictNum":3}
            }),
        );
        write(root, "MapResource", serde_json::json!({}));
        write(
            root,
            "BackpackConfig",
            serde_json::json!({"1":{"_iID":1,"_iTabCapacity":1}}),
        );
        write(
            root,
            "MapConfig",
            serde_json::json!({
                "10111":{"_iID":10111,"_kResSceneEditorName":"map_a"},
                "1001":{"_iID":1001,"_kResSceneEditorName":"map_rift"}
            }),
        );
        write(
            root,
            "MapResource",
            serde_json::json!({"1":{"_iID":1,"_kNavDataName":"map_rift_dynamicmapdata.bytes"}}),
        );
        std::fs::write(
            root.join("nav/map_rift_dynamicmapdata.bytes"),
            ro3_data::nav::synthetic_grid(64, 64, &[], &[], 0, &[]),
        )
        .unwrap();
        std::fs::write(
            root.join("sceneeditor/map_rift.json"),
            serde_json::to_vec(&serde_json::json!({
                "m_kBornPoints":[{"isDefault":true,"position":{"x":10.0,"y":0.0,"z":10.0},"direction":0.0}],
                "kNpcList":{}
            }))
            .unwrap(),
        )
        .unwrap();
        write(
            root,
            "OnePieceMapConfig",
            serde_json::json!({
                "10111":{"_iId":10111,"_iMapWeight":1000,"_kMonsterPoint":[1],"_kStarWeight":[[1,1000]]}
            }),
        );
        write(
            root,
            "OnePieceMonsterConfig",
            serde_json::json!({
                "101":{"_iId":101,"_iStarId":1,"_iRefreshCount":10,"_iAward":9101,"_iExtraAward":9201,"_kDungeonList":[[1001,1000]]}
            }),
        );
        write(
            root,
            "MultiverseGroupConfig",
            serde_json::json!({
                "9101":{"_iType":0,"_iValue_default":1009101},
                "9201":{"_itype":0,"_iValue_default":1009201}
            }),
        );
        write(
            root,
            "AwardConfig",
            serde_json::json!({
                "1009101":[{"_kAward":[[501,1,0]],"_kEXP":{},"_kCondition":{}}],
                "1009201":[{"_kAward":[[502,1,0]],"_iDropPool":0}]
            }),
        );
        write(
            root,
            "AwardRestricConfig",
            serde_json::json!({"9201":{"_iRewardID":1009201,"_iItemID":502,"_iRestricid":1022}}),
        );
        write(
            root,
            "TaskConfig",
            serde_json::json!({
                "600001":{"_iTaskID":600001,"_iTaskType":5,"_kProgressTarget":[[103049,200,0,1023]]},
                "600002":{"_iTaskID":600002,"_iTaskType":5,"_kProgressTarget":[[106907,1]]}
            }),
        );
        write(
            root,
            "RestrictConfig",
            serde_json::json!({
                "1020":{"_iID":1020,"_iMaxRestrictNum":10,"_iRecoverType":1},
                "1021":{"_iID":1021,"_iMaxRestrictNum":3,"_iRecoverType":2},
                "1022":{"_iID":1022,"_iMaxRestrictNum":3,"_iRecoverType":2},
                "1023":{"_iID":1023,"_iMaxRestrictNum":1,"_iRecoverType":1}
            }),
        );
        write(
            root,
            "OnePieceRewardConfig",
            serde_json::json!({
                "1001":{"_iId":1001,"_iMonsterId":201}
            }),
        );
        write(
            root,
            "NPCConfig",
            serde_json::json!({
                "101":{"_iID":101,"_iInteractID":[9001],"_iCamp":1,"_kName":[1]},
                "201":{"_iID":201,"_iNPCType":1,"_iLevel":44,"_kName":[2]}
            }),
        );
        write(
            root,
            "ChatConfig",
            serde_json::json!({"9001":{"_iID":9001},"9002":{"_iID":9002}}),
        );
        std::fs::write(
            root.join("sceneeditor/map_a.json"),
            serde_json::to_vec(&serde_json::json!({
                "m_kAllPoints":{"1":{"position":{"x":405.0,"y":0.0,"z":505.0},"direction":0.0}},
                "kNpcList":{}
            }))
            .unwrap(),
        )
        .unwrap();
        let data = Arc::new(GameData::load(root));
        state.task_index = ro3_data::tasks::TaskIndex::new(&data);
        let world = Arc::new(WorldData::new(data.clone()));
        let map = world.map(10111);
        let mut point = *map.points.get(&1).expect("fixture map point");
        let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
        role.row.scene_entry = 10111;
        role.scene = 10111;
        role.row.level = 44;
        role.pos = [point.x, point.y, point.z];
        point.x = role.pos[0];
        point.y = role.pos[1];
        point.z = role.pos[2];
        let now = crate::now_secs() as i64;
        let round = current_round(&data, now, state.config.utc_offset_seconds);
        state.rift.round = round;
        state.rift.map_totals.insert(10111, 1);
        state.rift.stones.insert(
            UID_BASE + 10111 * 4096,
            Stone {
                uid: UID_BASE + 10111 * 4096,
                map: 10111,
                point,
                npc_id: 101,
                star: 1,
                scene: 1001,
                boss: 201,
                challenger: None,
            },
        );
        state.world_data = world;
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        state.load_timed_battle_for_role(role_id).await.unwrap();
        (state, rx, cleanup)
    }

    async fn party_fixture() -> (
        crate::LoopState,
        tokio::sync::mpsc::Receiver<ro3_net::Outbound>,
        crate::tests::TestRoot,
    ) {
        let (mut state, rx, cleanup) = world_fixture().await;
        let leader = state.sessions[&1].role.as_ref().unwrap().clone();
        let mut members = Vec::new();
        for offset in 0_i64..3 {
            let session_id = 1_u64 + offset as u64;
            let mut role_id = leader.row.id + offset;
            if offset != 0 {
                let stored = state
                    .roles
                    .create(ro3_db::NewRole {
                        account: &format!("rift-{role_id}"),
                        area: 1,
                        name: &format!("Rift{offset}"),
                        sex: leader.row.sex,
                        career: leader.row.career,
                        hair: leader.row.hair,
                        spawn: ro3_db::Spawn {
                            scene_entry: 10111,
                            x: leader.pos[0],
                            y: leader.pos[1],
                            z: leader.pos[2],
                            face: leader.face,
                        },
                    })
                    .await
                    .unwrap();
                role_id = stored.id;
                let mut session = state.sessions[&1].clone();
                session.id = session_id;
                session.account = format!("rift-{role_id}");
                let mut role = leader.clone();
                role.row = stored;
                role.row.name = format!("Rift{offset}");
                role.row.level = 44;
                role.checkpoint.id = role_id;
                session.role = Some(role);
                state.sessions.insert(session_id, session);
                state.load_timed_battle_for_role(role_id).await.unwrap();
                let book = ro3_proto::romsg::DbTaskInfo {
                    infos: [
                        (
                            600001,
                            ro3_proto::romsg::TaskInfo {
                                task_id: 600001,
                                status: 2,
                                complete_num: vec![0],
                                ..Default::default()
                            },
                        ),
                        (
                            600002,
                            ro3_proto::romsg::TaskInfo {
                                task_id: 600002,
                                status: 2,
                                complete_num: vec![0],
                                ..Default::default()
                            },
                        ),
                    ]
                    .into(),
                    ..Default::default()
                };
                let raw = book.encode_to_vec();
                crate::tasks::save_task_book(state.roles.db(), role_id, None, raw.clone())
                    .await
                    .unwrap();
                state
                    .sessions
                    .get_mut(&session_id)
                    .unwrap()
                    .role
                    .as_mut()
                    .unwrap()
                    .task_book = Some((book, Some(raw)));
            }
            state.role_owner.insert(role_id, session_id);
            state.live_transports.insert(session_id);
            members.push(ro3_db::PartyMember {
                guid: role_id,
                joined: 1,
                name: format!("Rift{offset}"),
                career: leader.row.career,
                level: 44,
                sex: leader.row.sex,
                head_image: 0,
                guild_id: 0,
                guild_name: String::new(),
                map_id: 10111,
            });
        }
        state.parties.rows.insert(
            77,
            PartyRow {
                team_id: 77,
                revision: 1,
                leader: leader.row.id,
                created: 1,
                target_id: 0,
                min_battle_point: 0,
                description: String::new(),
                area: String::new(),
                play_book_id: 0,
                members,
            },
        );
        state.scenes.insert(10111, HashSet::from([1, 2, 3]));
        (state, rx, cleanup)
    }

    #[tokio::test]
    async fn party_entry_ready_reminder_and_decline_follow_upstream_state_transitions() {
        let (mut state, mut rx, _cleanup) = party_fixture().await;
        let stone = state.rift.stones.values().next().unwrap().clone();
        let leader = state.sessions[&1].role.as_ref().unwrap().row.id;
        let member2 = state.sessions[&2].role.as_ref().unwrap().row.id;
        let member3 = state.sessions[&3].role.as_ref().unwrap().row.id;
        let req = EnterDungeonReq {
            scene_entry: stone.scene,
            init_data: Some(DungeonInitData {
                hidden_treasure_init_data: Some(HiddenTreasureInitData {
                    npc_scene_id: stone.map,
                    npc_id: stone.uid,
                    player_ids: vec![leader, member2, member3],
                    npc_entry_id: i64::from(stone.npc_id),
                    monster_entry_id: i64::from(stone.boss),
                    wave_end_time: 0,
                }),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(Box::pin(state.try_enter_onepiece(1, &req)).await.unwrap());
        assert_eq!(state.rift.stones[&stone.uid].challenger, Some(leader));
        let outputs = crate::tests::chat_outputs(&mut rx);
        assert!(outputs.iter().any(|(id, body)| {
            *id == crate::msg_id::DUNGEON_ENTER
                && EnterDungeonRsp::decode(body.as_slice()).is_ok_and(|reply| reply.result == 0)
        }));
        let ready = outputs
            .iter()
            .find_map(|(id, body)| {
                (*id == READY_QUEUE)
                    .then(|| TeamEnterReadyQueueNotify::decode(body.as_slice()).ok())
                    .flatten()
            })
            .unwrap();
        assert!(!ready.cancel);
        assert_eq!(ready.dungeon_id, stone.scene);
        assert!(ready.ready_queue[&leader]);
        assert!(!ready.ready_queue[&member2]);
        let init = ready
            .dungeon_init_data
            .unwrap()
            .hidden_treasure_init_data
            .unwrap();
        assert_eq!(init.player_ids, vec![leader, member2, member3]);
        assert_eq!(init.monster_entry_id, i64::from(stone.boss));
        assert!(outputs.iter().any(|(id, body)| {
            *id == CUSTOM_DATA_CHANGE
                && CustomDataChange::decode(body.as_slice()).is_ok_and(|change| {
                    change.custom_datas[0]
                        .custom_param
                        .as_ref()
                        .is_some_and(|param| param.list_long_param[2] == 0)
                })
        }));

        assert!(state
            .confirm_rift_ready(2, &ConfirmTeamDungeonReq { is_agree: true }.encode_to_vec())
            .await
            .unwrap());
        let outputs = crate::tests::chat_outputs(&mut rx);
        let confirm = outputs
            .iter()
            .find_map(|(id, body)| {
                (*id == CONFIRM_READY)
                    .then(|| ConfirmTeamDungeonRsp::decode(body.as_slice()).ok())
                    .flatten()
            })
            .unwrap();
        assert_eq!(confirm.result, 0);
        assert!(outputs.iter().any(|(id, body)| {
            *id == READY_QUEUE
                && TeamEnterReadyQueueNotify::decode(body.as_slice())
                    .is_ok_and(|notice| notice.ready_queue[&member2])
        }));

        assert!(state.remind_rift_ready(
            1,
            &TeamConfirmRemindersReq {
                player_id: leader,
                reminders_guid: member3,
            }
            .encode_to_vec(),
        ));
        let outputs = crate::tests::chat_outputs(&mut rx);
        assert!(outputs.iter().any(|(id, body)| {
            *id == REMIND
                && TeamConfirmRemindersResp::decode(body.as_slice())
                    .is_ok_and(|reply| reply.result == 0)
        }));
        assert!(outputs.iter().any(|(id, body)| {
            *id == REMIND_NOTIFY
                && TeamConfirmRemindersNotify::decode(body.as_slice())
                    .is_ok_and(|notice| notice.member_guid == leader)
        }));

        assert!(state
            .confirm_rift_ready(
                3,
                &ConfirmTeamDungeonReq { is_agree: false }.encode_to_vec(),
            )
            .await
            .unwrap());
        assert_eq!(state.rift.stones[&stone.uid].challenger, None);
        assert!(state.rift.votes.is_empty());
        let outputs = crate::tests::chat_outputs(&mut rx);
        assert!(outputs.iter().any(|(id, body)| {
            *id == READY_QUEUE
                && TeamEnterReadyQueueNotify::decode(body.as_slice()).is_ok_and(|notice| {
                    notice.cancel
                        && notice.cancel_error_code == i64::from(ERROR_DECLINED)
                        && notice.cancel_role_id == member3
                })
        }));
    }

    async fn entered_run() -> (
        crate::LoopState,
        tokio::sync::mpsc::Receiver<ro3_net::Outbound>,
        crate::tests::TestRoot,
        i64,
        Stone,
    ) {
        let (mut state, rx, cleanup) = party_fixture().await;
        let stone = state.rift.stones.values().next().unwrap().clone();
        let req = EnterDungeonReq {
            scene_entry: stone.scene,
            init_data: Some(DungeonInitData {
                hidden_treasure_init_data: Some(HiddenTreasureInitData {
                    npc_scene_id: stone.map,
                    npc_id: stone.uid,
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(Box::pin(state.try_enter_onepiece(1, &req)).await.unwrap());
        for session_id in [2, 3] {
            assert!(state
                .confirm_rift_ready(
                    session_id,
                    &ConfirmTeamDungeonReq { is_agree: true }.encode_to_vec(),
                )
                .await
                .unwrap());
        }
        let run_id = *state
            .rift
            .runs
            .keys()
            .next()
            .expect("all-ready private run");
        assert!(state.rift.votes.is_empty());
        assert!(state.rift.runs[&run_id]
            .members
            .iter()
            .all(|session_id| state.rift_run_id(*session_id) == Some(run_id)));
        (state, rx, cleanup, run_id, stone)
    }

    #[tokio::test]
    async fn all_ready_private_run_spawns_boss_and_commits_rewards_once_for_every_member() {
        let (mut state, mut rx, _cleanup, run_id, stone) = entered_run().await;
        let run = state.rift.runs[&run_id].clone();
        assert_eq!(run.members.len(), 3);
        assert!(run.deadline_ms >= run.started_ms + 180_000);
        for session_id in &run.members {
            state.on_rift_scene_loaded(*session_id);
        }
        assert_eq!(state.rift.runs[&run_id].loaded.len(), 3);
        let boss_uid = state.rift.runs[&run_id].boss_uid.unwrap();
        assert!(state.monsters.contains_key(&boss_uid));
        assert_eq!(state.instance_monsters[&run_id].len(), 1);
        let mut watcher = state.sessions[&1].clone();
        watcher.id = 4;
        let watcher_role = watcher.role.as_mut().unwrap();
        watcher_role.row.id += 1_000;
        watcher_role.instance_id = 0;
        watcher_role.scene = stone.map;
        watcher_role.row.scene_entry = stone.map;
        watcher_role.scene_loading = false;
        state.sessions.insert(4, watcher);
        state.live_transports.insert(4);
        state.scenes.entry(stone.map).or_default().insert(4);
        let outputs = crate::tests::chat_outputs(&mut rx);
        assert_eq!(
            outputs
                .iter()
                .filter(|(id, body)| *id == crate::msg_id::DUNGEON_BASE_INFO
                    && DungeonBaseInfoNotify::decode(body.as_slice()).is_ok_and(|notice| {
                        notice.dungeon_id == run_id
                            && notice
                                .init_data
                                .as_ref()
                                .and_then(|init| init.hidden_treasure_init_data.as_ref())
                                .is_some_and(|init| {
                                    init.monster_entry_id == i64::from(stone.boss)
                                        && init.npc_id == stone.uid
                                        && init.player_ids.len() == 3
                                        && init.wave_end_time == run.deadline_ms as i64
                                })
                    }))
                .count(),
            3
        );
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .dead = true;
        state.revive(
            1,
            &ro3_proto::romsg::EntityReliveReq::default().encode_to_vec(),
        );
        assert!(crate::tests::chat_outputs(&mut rx)
            .iter()
            .any(|(id, body)| {
                *id == crate::msg_id::REVIVE
                    && ro3_proto::romsg::EntityReliveAck::decode(body.as_slice())
                        .is_ok_and(|ack| ack.result == 566)
            }));
        // A kill already queued before the timeout callback still wins, matching
        // upstream's event ordering; bag capacity does not veto the frozen award.
        state.rift.runs.get_mut(&run_id).unwrap().deadline_ms = crate::now_ms() - 1;
        state.queue_rift_kill(run_id, boss_uid, crate::now_ms());
        state.tick_rift_runs().await;
        assert!(!state.rift.runs.contains_key(&run_id));
        assert!(!state.instance_monsters.contains_key(&run_id));
        assert!(!state.rift.stones.contains_key(&stone.uid));
        for session_id in run.members {
            let role = state.sessions[&session_id].role.as_ref().unwrap();
            assert_eq!(role.instance_id, 0);
            assert_eq!(role.scene, stone.map);
            assert_eq!(
                role.items
                    .iter()
                    .find(|item| item.entry == 501)
                    .unwrap()
                    .stack,
                3
            );
            assert_eq!(
                role.items
                    .iter()
                    .find(|item| item.entry == 502)
                    .unwrap()
                    .stack,
                1
            );
            let persisted = state.roles.load_items(role.row.id).await.unwrap();
            assert_eq!(persisted, role.items);
            let timed = state
                .roles
                .load_timed_battle(role.row.id)
                .await
                .unwrap()
                .unwrap();
            let timed = crate::timed_battle::State::decode(&timed).unwrap();
            assert_eq!(timed.one_piece_extra_used, 1);
            assert_eq!(timed.one_piece_week_items[&502], 1);
            assert!(timed.one_piece_best_milliseconds[&stone.scene] > 0);
            if let Some((book, _)) = &role.task_book {
                assert!(book
                    .infos
                    .iter()
                    .filter(|(task_id, _)| matches!(**task_id, 600001 | 600002))
                    .all(|(_, task)| task.status == 3));
            }
            assert!(state
                .roles
                .pending_timed_battle_obligations(role.row.id)
                .await
                .unwrap()
                .is_empty());
        }
        let outputs = crate::tests::chat_outputs(&mut rx);
        assert_eq!(
            outputs
                .iter()
                .filter(|(id, body)| *id == crate::msg_id::DUNGEON_RESULT
                    && DungeonResNotify::decode(body.as_slice())
                        .is_ok_and(|result| result.res == DungeonRes::Success as i32))
                .count(),
            3
        );
        assert!(outputs.iter().any(|(id, body)| {
            *id == 5038
                && ro3_proto::romsg::DbOnePieceInfo::decode(body.as_slice()).is_ok_and(|info| {
                    info.dungeon_min_pass_time
                        .get(&stone.scene)
                        .is_some_and(|ms| *ms > 0)
                })
        }));
        assert!(outputs.iter().any(|(id, body)| {
            *id == crate::msg_id::SYNC_AOI_VIEW
                && AoIViewChangeData::decode(body.as_slice())
                    .is_ok_and(|view| view.leave_aoi.contains(&(stone.uid as u64)))
        }));
        assert!(outputs.iter().any(|(id, body)| {
            *id == SYSTEM_BROADCAST
                && SystemBoardCastMsgNtf::decode(body.as_slice())
                    .is_ok_and(|notice| notice.chat_id == CLOSED_CHAT as i32)
        }));
    }

    #[tokio::test]
    async fn failed_settlement_retries_the_same_frozen_result() {
        let (mut state, mut rx, _cleanup, run_id, _stone) = entered_run().await;
        for session_id in [1, 2, 3] {
            state.on_rift_scene_loaded(session_id);
        }
        let boss_uid = state.rift.runs[&run_id].boss_uid.unwrap();
        state
            .roles
            .db()
            .write(|conn| {
                conn.execute_batch(
                    "CREATE TRIGGER fail_rift_obligation BEFORE INSERT ON timed_battle_obligation
                 BEGIN SELECT RAISE(ABORT, 'injected obligation failure'); END;",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        state.queue_rift_kill(run_id, boss_uid, crate::now_ms());
        state.tick_rift_runs().await;
        assert!(state.rift.runs.contains_key(&run_id));
        let frozen = state.rift.runs[&run_id]
            .staged_rewards
            .as_ref()
            .unwrap()
            .iter()
            .map(|settlement| settlement.result.clone())
            .collect::<Vec<_>>();
        state
            .roles
            .db()
            .write(|conn| {
                conn.execute_batch("DROP TRIGGER fail_rift_obligation;")?;
                Ok(())
            })
            .await
            .unwrap();
        tokio::task::yield_now().await;
        state.tick_rift_runs().await;
        assert!(!state.rift.runs.contains_key(&run_id));
        let results = crate::tests::chat_outputs(&mut rx)
            .into_iter()
            .filter_map(|(id, body)| (id == crate::msg_id::DUNGEON_RESULT).then_some(body))
            .collect::<Vec<_>>();
        assert_eq!(results, frozen);
    }

    #[tokio::test]
    async fn loading_timeout_evicts_only_unloaded_members_and_keeps_the_fight() {
        let (mut state, _rx, _cleanup, run_id, stone) = entered_run().await;
        state.on_rift_scene_loaded(1);
        state.on_rift_scene_loaded(2);
        let evicted_role = state.sessions[&3].role.as_ref().unwrap().row.id;
        state.rift.runs.get_mut(&run_id).unwrap().started_ms = crate::now_ms() - 60_001;
        state.tick_rift_runs().await;
        assert!(state.rift.runs.contains_key(&run_id));
        assert_eq!(state.rift.runs[&run_id].members, vec![1, 2]);
        assert_eq!(state.sessions[&3].role.as_ref().unwrap().instance_id, 0);
        assert_eq!(state.sessions[&3].role.as_ref().unwrap().scene, stone.map);
        let boss_uid = state.rift.runs[&run_id].boss_uid.unwrap();
        state.queue_rift_kill(run_id, boss_uid, crate::now_ms());
        state.tick_rift_runs().await;
        assert!(!state.rift.runs.contains_key(&run_id));
        let evicted = state.sessions[&3].role.as_ref().unwrap();
        assert!(!evicted.items.iter().any(|item| item.entry == 502));
        assert!(state
            .roles
            .pending_timed_battle_obligations(evicted_role)
            .await
            .unwrap()
            .is_empty());
        for session_id in [1, 2] {
            assert!(state.sessions[&session_id]
                .role
                .as_ref()
                .unwrap()
                .items
                .iter()
                .any(|item| item.entry == 502));
        }
    }

    #[tokio::test]
    async fn private_run_wipe_timeout_and_last_leave_fail_without_rewards() {
        for failure in ["wipe", "timeout", "leave", "leave-dead"] {
            let (mut state, _rx, _cleanup, run_id, _stone) = entered_run().await;
            let members = state.rift.runs[&run_id].members.clone();
            for session_id in &members {
                state.on_rift_scene_loaded(*session_id);
            }
            if failure == "wipe" {
                for session_id in &members {
                    state
                        .sessions
                        .get_mut(session_id)
                        .unwrap()
                        .role
                        .as_mut()
                        .unwrap()
                        .dead = true;
                }
                state.rift.runs.get_mut(&run_id).unwrap().wipe_since_ms =
                    Some(crate::now_ms().saturating_sub(3_000));
            } else if failure == "timeout" {
                state.rift.runs.get_mut(&run_id).unwrap().deadline_ms = crate::now_ms() - 1;
            } else if failure == "leave-dead" {
                for session_id in &members {
                    state
                        .sessions
                        .get_mut(session_id)
                        .unwrap()
                        .role
                        .as_mut()
                        .unwrap()
                        .dead = true;
                }
                state.rift_leave(1, run_id);
                assert!(state.rift.pending_settlements.contains(&(run_id, false)));
                let point = state.rift.runs[&run_id]
                    .return_points
                    .get(&state.sessions[&1].role.as_ref().unwrap().row.id)
                    .cloned()
                    .unwrap();
                state.cross_map_travel(
                    1,
                    point.scene,
                    MapPoint {
                        x: point.x,
                        y: point.y,
                        z: point.z,
                        face: point.face,
                    },
                    0,
                );
            } else {
                for session_id in members {
                    let point = state.rift.runs[&run_id]
                        .return_points
                        .get(&state.sessions[&session_id].role.as_ref().unwrap().row.id)
                        .cloned()
                        .unwrap();
                    state.rift_leave(session_id, run_id);
                    state.cross_map_travel(
                        session_id,
                        point.scene,
                        MapPoint {
                            x: point.x,
                            y: point.y,
                            z: point.z,
                            face: point.face,
                        },
                        0,
                    );
                }
            }
            state.tick_rift_runs().await;
            assert!(!state.rift.runs.contains_key(&run_id), "{failure}");
            assert!(!state.instance_monsters.contains_key(&run_id), "{failure}");
            for session_id in [1, 2, 3] {
                let role = state.sessions[&session_id].role.as_ref().unwrap();
                assert_eq!(role.instance_id, 0, "{failure}");
                assert!(
                    failure == "leave-dead" && session_id == 1 || !role.dead,
                    "{failure}"
                );
                assert_eq!(
                    role.items
                        .iter()
                        .find(|item| item.entry == 501)
                        .unwrap()
                        .stack,
                    2
                );
                assert!(
                    !role.items.iter().any(|item| item.entry == 502),
                    "{failure}"
                );
            }
        }
    }

    #[tokio::test]
    async fn ready_vote_survives_departure_and_cancellation_uses_its_stone_snapshot() {
        let (mut state, mut rx, _cleanup) = party_fixture().await;
        let stone = state.rift.stones.values().next().unwrap().clone();
        assert!(Box::pin(state.try_enter_onepiece(
            1,
            &EnterDungeonReq {
                scene_entry: stone.scene,
                ..Default::default()
            },
        ))
        .await
        .unwrap());
        let vote_id = state.rift.vote_id(1).unwrap();
        let generation = state.sessions[&1].role.as_ref().unwrap().scene_generation;
        state.leave_scene(1, stone.map, generation, 0);
        assert!(state.rift.votes.contains_key(&vote_id));
        state.rift.stones.remove(&stone.uid);
        state.cancel_rift_vote(vote_id, crate::party::ERROR_MEMBER_LEFT, 0);
        assert!(state.rift.votes.is_empty());
        assert!(crate::tests::chat_outputs(&mut rx)
            .iter()
            .any(|(id, body)| {
                *id == READY_QUEUE
                    && TeamEnterReadyQueueNotify::decode(body.as_slice()).is_ok_and(|notice| {
                        notice.cancel
                            && notice.dungeon_id == stone.scene
                            && notice.dungeon_init_data.is_some()
                    })
            }));
    }

    #[tokio::test]
    async fn interaction_refusal_order_echoes_and_tracker_uses_seconds_only_at_83350() {
        let (mut state, mut rx, _cleanup) = world_fixture().await;
        let stone = state.rift.stones.values().next().unwrap().clone();
        {
            let session = state.sessions.get_mut(&1).unwrap();
            let role = session.role.as_mut().unwrap();
            role.scene = 999;
            role.scene_loading = true;
        }
        assert!(state.rift_interact(1, &request(&stone).encode_to_vec()));
        let replies = crate::tests::chat_outputs(&mut rx);
        assert!(replies.iter().any(|(id, body)| {
            *id == crate::npc::INTERACTION
                && NpcInteractionRsp::decode(body.as_slice()).is_ok_and(|reply| {
                    reply.result == crate::npc::ERROR_NPC_MISSING
                        && reply.req.as_ref().map(|req| req.npc_uid) == Some(stone.uid)
                })
        }));
        assert_eq!(
            interaction_ids(state.world_data.data().as_ref(), &stone),
            vec![9001]
        );
        {
            let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
            role.scene = 10111;
            role.scene_loading = false;
            role.row.level = 1;
            role.pos = [stone.point.x + 100.0, stone.point.y, stone.point.z];
            assert_eq!(role.scene, stone.map);
        }
        assert!(state.rift_interact(1, &request(&stone).encode_to_vec()));
        let replies = crate::tests::chat_outputs(&mut rx);
        let far = replies
            .iter()
            .find_map(|(id, body)| {
                (*id == crate::npc::INTERACTION)
                    .then(|| NpcInteractionRsp::decode(body.as_slice()).ok())
                    .flatten()
            })
            .unwrap();
        assert_eq!(far.result, crate::npc::ERROR_NPC_TOO_FAR);
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [stone.point.x, stone.point.y, stone.point.z];
        assert!(state.rift_interact(1, &request(&stone).encode_to_vec()));
        assert!(crate::tests::chat_outputs(&mut rx)
            .iter()
            .any(|(id, body)| {
                *id == crate::npc::INTERACTION
                    && NpcInteractionRsp::decode(body.as_slice())
                        .is_ok_and(|reply| reply.result == crate::ERROR_FEATURE_UNAVAILABLE)
            }));
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .row
            .level = 44;
        assert!(state.rift_interact(1, &request(&stone).encode_to_vec()));
        assert!(crate::tests::chat_outputs(&mut rx)
            .iter()
            .any(|(id, body)| {
                *id == crate::npc::INTERACTION
                    && NpcInteractionRsp::decode(body.as_slice())
                        .is_ok_and(|reply| reply.result == 0)
            }));
        state.dungeon_match_by_session.insert(1, 99);
        assert!(state.rift_interact(1, &request(&stone).encode_to_vec()));
        assert!(crate::tests::chat_outputs(&mut rx)
            .iter()
            .any(|(id, body)| {
                *id == crate::npc::INTERACTION
                    && NpcInteractionRsp::decode(body.as_slice())
                        .is_ok_and(|reply| reply.result == 0)
            }));
        state.dungeon_match_by_session.remove(&1);
        state.rift.stones.get_mut(&stone.uid).unwrap().challenger = Some(7);
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .instance_id = 9;
        assert!(state.rift_interact(1, &request(&stone).encode_to_vec()));
        assert!(crate::tests::chat_outputs(&mut rx)
            .iter()
            .any(|(id, body)| {
                *id == crate::npc::INTERACTION
                    && NpcInteractionRsp::decode(body.as_slice())
                        .is_ok_and(|reply| reply.result == ERROR_DUNGEON_BUSY)
            }));
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .instance_id = 0;
        assert!(state.rift_interact(1, &request(&stone).encode_to_vec()));
        assert!(crate::tests::chat_outputs(&mut rx)
            .iter()
            .any(|(id, body)| {
                *id == crate::npc::INTERACTION
                    && NpcInteractionRsp::decode(body.as_slice())
                        .is_ok_and(|reply| reply.result == ERROR_STONE_TAKEN)
            }));
        state.rift.stones.get_mut(&stone.uid).unwrap().challenger = None;
        assert_eq!(state.rift_candidates(10111, 0).len(), 1);
        assert!(state.rift_candidates(10111, 9).is_empty());
        let entity = state.rift_entity(10111, stone.uid, 123).unwrap();
        assert_eq!(entity.uuid, stone.uid as u64);
        assert_eq!(entity.custom_datas.len(), 1);
        state.send_one_piece_map(1);
        let outputs = crate::tests::chat_outputs(&mut rx);
        let map = outputs
            .iter()
            .find_map(|(id, body)| {
                (*id == MAP_INFO)
                    .then(|| HiddenTreasureMapInfoNotify::decode(body.as_slice()).ok())
                    .flatten()
            })
            .unwrap();
        assert_eq!(map.round_state, EHiddenTreasureRoundState::Open as i32);
        assert_eq!(map.npc_count, 1);
        assert_eq!(map.max_npc_count, 1);
        assert!(map.end_time > 0 && map.end_time <= crate::now_secs() as i64 + 7200);
        state
            .one_piece_info(1, &HiddenTreasureRoundInfoReq::default().encode_to_vec())
            .await
            .unwrap();
        let outputs = crate::tests::chat_outputs(&mut rx);
        let info = outputs
            .iter()
            .find_map(|(id, body)| {
                (*id == ROUND_INFO)
                    .then(|| HiddenTreasureRoundInfoResp::decode(body.as_slice()).ok())
                    .flatten()
            })
            .unwrap();
        assert!(info.is_open);
        assert!(info.cur_index >= 1);
        assert_eq!(info.time_map.len(), 12);
        assert!(info.time_map.values().all(|round| {
            round.start_time % 1000 == 0
                && round.end_time % 1000 == 0
                && round.end_time > round.start_time
        }));
        assert_eq!(info.next_open_time, 0);
        assert_eq!(info.scene_info[&10111].npc_remain_count, 1);
        assert_eq!(info.item_info.len(), 2);
        assert_eq!(info.item_info[0].max_gain_count, 10);
        assert_eq!(info.item_info[1].max_gain_count, 3);

        let role = state.sessions.get_mut(&1).unwrap().role.take().unwrap();
        state
            .one_piece_info(1, &HiddenTreasureRoundInfoReq::default().encode_to_vec())
            .await
            .unwrap();
        state.sessions.get_mut(&1).unwrap().role = Some(role);
        assert!(crate::tests::chat_outputs(&mut rx)
            .iter()
            .any(|(id, body)| {
                *id == ROUND_INFO
                    && HiddenTreasureRoundInfoResp::decode(body.as_slice())
                        .is_ok_and(|reply| reply.result == crate::ERROR_PARAMETER)
            }));

        let retained = state.rift.stones.values().next().unwrap().uid;
        state.rift.stones.get_mut(&retained).unwrap().challenger = Some(7);
        state.tick_rift().await;
        assert_eq!(state.rift.stones[&retained].challenger, Some(7));
        state.rift.round = -2;
        state.rift.resolved = true;
        state.tick_rift().await;
        assert!(state.rift.round >= 0);
        assert!(!state.rift.resolved);
        assert_eq!(state.rift.stones.len(), 1);
        assert!(state
            .rift
            .stones
            .values()
            .all(|stone| stone.challenger.is_none()));
        let outputs = crate::tests::chat_outputs(&mut rx);
        let notice = outputs
            .iter()
            .find_map(|(id, body)| {
                (*id == SYSTEM_BROADCAST)
                    .then(|| SystemBoardCastMsgNtf::decode(body.as_slice()).ok())
                    .flatten()
            })
            .expect("round appearance broadcast");
        assert_eq!(notice.source, MsgSource::System as i32);
        assert_eq!(notice.chat_id, OPEN_CHAT as i32);
        assert_eq!(
            notice.param_list[&1].params,
            vec![state.world_data.data().as_ref().map_name(10111)]
        );
        assert_eq!(notice.param_list[&2].params, vec!["1".to_owned()]);
        assert_eq!(state.routes.owner(ROUND_INFO), "rift/onepiece-info");
    }
}

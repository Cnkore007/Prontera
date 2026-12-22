//! Open-world life collection: RefreshInfo population, 32700/32702 casts,
//! 33516 selected minigames and atomic collection settlement.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use prost::Message;
use rand::Rng;
use ro3_data::{int, int_value, GameData, GatheringSpawnPoint, MapPoint};
use ro3_proto::romsg::{entity_base, interact_info};
use ro3_proto::romsg::{
    CollectMinigameInfo, CollectionInfo, EntityBase, EntityState, FinishLifeJobGameReq,
    FinishLifeJobGameResp, InteractChangeNtf, InteractInfo, InteractPlayInfo, MovementInfo,
    NpcInteractionReq, NpcInteractionRsp, Vec3,
};

use crate::life_forge::{self, GatherPlan};
use crate::{aoi, FunctionContext, RoleInWorld};

pub const INTERACTION: u32 = 32700;
pub const STATE_CHANGE: u32 = 32702;
pub const MINIGAME: u32 = 33516;
pub const UID_BASE: i64 = 1 << 42;
const INTERACTION_SLACK: f32 = 1.5;
const MOVE_CANCEL_SQUARED: f32 = 0.01;
const MINIGAME_GRACE_MS: i64 = 5_000;

#[derive(Debug, Clone)]
pub struct Node {
    pub uid: i64,
    pub source: GatheringSpawnPoint,
    pub npc_id: i32,
    pub collection_id: i64,
    pub interaction_id: i32,
    pub name: String,
    pub camp: i32,
    pub pos: [f32; 3],
    pub face: f32,
    pub reach: f32,
    pub shared_limit: i32,
    pub personal_limit: i32,
    pub cooldown_seconds: i32,
    pub born_ms: i64,
    pub total: i32,
    pub personal: HashMap<i64, i32>,
    pub cooldowns: HashMap<i64, i64>,
    pub settling: bool,
}

impl Node {
    pub fn depleted(&self) -> bool {
        self.shared_limit > 0 && self.total >= self.shared_limit
    }

    fn collection(&self) -> CollectionInfo {
        // Genesis directly indexes both maps for every role, including roles
        // absent from the authoritative maps. Key zero keeps both Lua maps present.
        let mut info = CollectionInfo {
            total_collect_count: self.total,
            point_config_id: self.source.id,
            ..Default::default()
        };
        info.collect_cd.insert(0, 0);
        info.collect_count_by_player.insert(0, 0);
        for (&role, &end) in &self.cooldowns {
            info.collect_cd.insert(role, end);
        }
        for (&role, &count) in &self.personal {
            info.collect_count_by_player.insert(role, count);
        }
        info
    }

    pub fn entity(&self, now_ms: u64) -> EntityBase {
        EntityBase {
            uuid: self.uid as u64,
            entity_template_id: self.npc_id as u64,
            entity_type: 2,
            state: EntityState::Alive.into(),
            name: self.name.clone(),
            entity_camp: i64::from(self.camp),
            born_time_ms: self.born_ms,
            movement_info: Some(MovementInfo {
                pos: Some(position(self.pos)),
                face: self.face,
                server_time: now_ms as i64,
                ..Default::default()
            }),
            collection_info: Some(self.collection()),
            notify_type: entity_base::NotifyType::All as i32,
            ..Default::default()
        }
    }

    pub fn collection_change(&self) -> EntityBase {
        EntityBase {
            uuid: self.uid as u64,
            collection_info: Some(self.collection()),
            notify_type: entity_base::NotifyType::CollectionInfo as i32,
            ..Default::default()
        }
    }
}

#[derive(Debug)]
struct Group {
    points: Vec<GatheringSpawnPoint>,
    occupied: HashSet<i32>,
    refresh_seconds: i64,
}

impl Group {
    fn new(points: Vec<GatheringSpawnPoint>) -> Self {
        let refresh_seconds = points
            .first()
            .map_or(1, |point| i64::from(point.refresh_seconds).max(1));
        Self {
            points,
            occupied: HashSet::new(),
            refresh_seconds,
        }
    }

    fn target(&self) -> usize {
        self.points
            .first()
            .map_or(0, |point| point.target_population.max(0) as usize)
            .min(self.points.len())
    }

    fn minimum(&self) -> usize {
        self.points
            .first()
            .map_or(0, |point| point.minimum_population.max(0) as usize)
            .min(self.target())
    }
}

#[derive(Debug, Default)]
pub struct SceneGathering {
    pub scene: i64,
    pub nodes: BTreeMap<i64, Node>,
    groups: BTreeMap<(i32, i32), Group>,
    refills: BTreeMap<(i32, i32), Vec<i64>>,
}

impl SceneGathering {
    fn new(scene: i64) -> Self {
        Self {
            scene,
            ..Default::default()
        }
    }

    fn node(&self, uid: i64) -> Option<&Node> {
        self.nodes.get(&uid)
    }
}

#[derive(Debug, Clone)]
struct PlanState {
    job: Vec<u8>,
    life: (Vec<u8>, Vec<u8>),
    items: Vec<ro3_db::ItemRow>,
    currency: Vec<(i32, i64)>,
}

#[derive(Debug, Clone)]
pub(crate) struct PendingGather {
    pub node_uid: i64,
    pub scene: i64,
    pub start_pos: [f32; 3],
    pub start_ms: i64,
    pub end_ms: i64,
    pub game_id: i32,
    pub extra_main: Option<i32>,
    pub plan: Option<GatherPlan>,
    plan_state: Option<PlanState>,
    pub retry_at_ms: i64,
}

#[derive(Debug, Clone)]
pub(crate) struct Deadline {
    due_ms: i64,
}

fn position(pos: [f32; 3]) -> Vec3 {
    Vec3 {
        x: pos[0],
        y: pos[1],
        z: pos[2],
    }
}

fn distance_squared(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    dx * dx + dy * dy + dz * dz
}

fn nth_int(row: &serde_json::Value, field: &str, index: usize) -> i32 {
    row.get(field)
        .and_then(serde_json::Value::as_array)
        .and_then(|values| values.get(index))
        .and_then(int_value)
        .unwrap_or(0)
        .clamp(i32::MIN as i64, i32::MAX as i64) as i32
}

fn weighted_npc(point: &GatheringSpawnPoint) -> Option<i32> {
    let total = point
        .candidates
        .iter()
        .filter(|(_, weight)| *weight > 0)
        .map(|(_, weight)| i64::from(*weight))
        .sum::<i64>();
    if total <= 0 {
        return None;
    }
    let mut roll = rand::thread_rng().gen_range(0..total);
    for &(npc, weight) in &point.candidates {
        if weight <= 0 {
            continue;
        }
        roll -= i64::from(weight);
        if roll < 0 {
            return Some(npc);
        }
    }
    point
        .candidates
        .iter()
        .rev()
        .find(|(_, weight)| *weight > 0)
        .map(|(npc, _)| *npc)
}

fn grounded_valid(map: &ro3_data::MapWorld, point: MapPoint) -> Option<MapPoint> {
    let point = map.standable(point);
    if !point.x.is_finite() || !point.y.is_finite() || !point.z.is_finite() {
        return None;
    }
    if map
        .nav
        .as_ref()
        .is_some_and(|nav| !nav.is_walkable(point.x, point.y, point.z))
    {
        return None;
    }
    Some(point)
}

fn personal_count(job: &ro3_proto::romsg::DbLifeJobInfo, scene: i64, point: i32) -> i32 {
    job.general_collection_times_by_map
        .get(&scene)
        .and_then(|map| map.times.get(&i64::from(point)))
        .copied()
        .unwrap_or(0)
}

fn function_met(
    data: &GameData,
    role: &RoleInWorld,
    condition: i64,
    server_start_secs: u64,
) -> bool {
    crate::function_condition(
        &FunctionContext {
            data,
            role: &role.row,
            items: &role.items,
            currency: &role.currency,
            task_book: role.task_book.as_ref().map(|(book, _)| book),
            server_start_secs,
            now_secs: crate::now_secs(),
        },
        condition,
        0,
    )
}

fn interaction_error(
    data: &GameData,
    role: &RoleInWorld,
    node: &Node,
    server_start_secs: u64,
) -> i32 {
    let Some(interaction) = data.row("NPCInteractConfig", i64::from(node.interaction_id)) else {
        return crate::npc::ERROR_NPC_PARAMETER;
    };
    let Some(npc) = data.row("NPCConfig", i64::from(node.npc_id)) else {
        return crate::npc::ERROR_NPC_PARAMETER;
    };
    if int(interaction, "_iNPCCondition") != 0 {
        return crate::npc::ERROR_NPC_PARAMETER;
    }
    if [
        int(npc, "_kNpcShowCondition"),
        int(interaction, "_iCondition"),
        int(interaction, "_iButtenCond"),
    ]
    .into_iter()
    .any(|condition| !function_met(data, role, condition, server_start_secs))
    {
        return crate::life_jobs::ERROR_LIFE_REQUIREMENTS;
    }
    0
}

fn selected_game(data: &GameData, row: &serde_json::Value) -> i32 {
    let Some(options) = row.get("_iGameplay").and_then(serde_json::Value::as_array) else {
        return 0;
    };
    let choices = options
        .iter()
        .filter_map(|option| option.as_array())
        .filter(|option| option.len() >= 2)
        .filter_map(|option| Some((option[0].as_i64()?, option[1].as_i64()?)))
        .filter(|(weight, _)| *weight > 0)
        .collect::<Vec<_>>();
    let total = choices.iter().map(|(weight, _)| *weight).sum::<i64>();
    if total <= 0 {
        return 0;
    }
    let mut roll = rand::thread_rng().gen_range(0..total);
    for (weight, game) in choices {
        roll -= weight;
        if roll < 0 {
            return if game > 0 && data.row("LifeGameConfig", game).is_some() {
                game.clamp(0, i32::MAX as i64) as i32
            } else {
                0
            };
        }
    }
    0
}

fn gathering_end_duration(
    data: &GameData,
    life: &ro3_proto::romsg::DbLifeJobInfo,
    row: &serde_json::Value,
    game_id: i32,
) -> i64 {
    if game_id <= 0 {
        return i64::from(crate::life_titles::operation_duration(
            data, life, row, false,
        ));
    }
    let countdown = data
        .table("PublicParamConfig")
        .get("LifeJobGameCountdown")
        .and_then(int_value)
        .unwrap_or(0)
        .max(0)
        .saturating_mul(1000);
    let game = data.row("LifeGameConfig", i64::from(game_id));
    countdown.saturating_add(game.map_or(1, |game| int(game, "_iDuration").max(1)))
}

impl crate::LoopState {
    pub(crate) fn allocate_gathering_uid(&mut self) -> Option<i64> {
        let uid = self.next_gathering_uid;
        self.next_gathering_uid = self.next_gathering_uid.checked_add(1)?;
        (uid < 2 * UID_BASE).then_some(uid)
    }

    fn fill_gathering_group(
        &mut self,
        scene: i64,
        key: (i32, i32),
        target: usize,
        runtime: &mut SceneGathering,
    ) {
        let Some(points) = runtime.groups.get(&key).map(|group| group.points.clone()) else {
            return;
        };
        let now_ms = crate::now_ms() as i64;
        for point in points {
            if runtime
                .groups
                .get(&key)
                .is_none_or(|group| group.occupied.len() >= target)
            {
                break;
            }
            if runtime
                .groups
                .get(&key)
                .is_some_and(|group| group.occupied.contains(&point.id))
            {
                continue;
            }
            if !self.world_data.map_is_valid(scene) {
                return;
            }
            let map = self.world_data.map(scene);
            let Some(position) = grounded_valid(&map, point.point) else {
                continue;
            };
            let Some(npc_id) = weighted_npc(&point) else {
                continue;
            };
            let Some(npc) = self.world_data.data().row("NPCConfig", i64::from(npc_id)) else {
                continue;
            };
            let collection_id = int(npc, "_iSubTypeValue");
            if self
                .world_data
                .data()
                .row("LifeCollectionConfig", collection_id)
                .is_none()
            {
                continue;
            }
            let interaction_id = nth_int(npc, "_iInteractID", 0);
            if interaction_id <= 0
                || self
                    .world_data
                    .data()
                    .row("NPCInteractConfig", i64::from(interaction_id))
                    .is_none_or(|row| int(row, "_iStatusID") != 5)
            {
                continue;
            }
            let name = self.world_data.data().text_of(npc, "_kName");
            let camp = int(npc, "_iCamp").clamp(i32::MIN as i64, i32::MAX as i64) as i32;
            let reach = int(npc, "_iInteractDistance").max(1) as f32;
            let shared_limit = nth_int(npc, "_iCTimes", 0);
            let personal_limit = nth_int(npc, "_iCTimes", 1);
            let cooldown_seconds = int(npc, "_iInterval").max(0).min(i32::MAX as i64) as i32;
            let Some(uid) = self.allocate_gathering_uid() else {
                return;
            };
            let node = Node {
                uid,
                source: point.clone(),
                npc_id,
                collection_id,
                interaction_id,
                name,
                camp,
                pos: [position.x, position.y, position.z],
                face: position.face,
                reach,
                shared_limit,
                personal_limit,
                cooldown_seconds,
                born_ms: now_ms,
                total: 0,
                personal: HashMap::new(),
                cooldowns: HashMap::new(),
                settling: false,
            };
            if let Some(group) = runtime.groups.get_mut(&key) {
                group.occupied.insert(point.id);
            }
            runtime.nodes.insert(uid, node);
        }
    }

    /// Populate a public scene once. Reconnects and AOI resets never reset live nodes.
    pub(crate) fn ensure_gathering_scene(&mut self, scene: i64) {
        if !self.world_data.map_is_valid(scene)
            || self.world_data.map(scene).gathering_points.is_empty()
            || self.gathering.contains_key(&scene)
        {
            return;
        }
        let mut runtime = SceneGathering::new(scene);
        let mut groups = BTreeMap::<(i32, i32), Vec<GatheringSpawnPoint>>::new();
        for point in &self.world_data.map(scene).gathering_points {
            groups
                .entry((point.group_id, point.refresh_id))
                .or_default()
                .push(point.clone());
        }
        for (key, mut points) in groups {
            points.sort_by_key(|point| point.id);
            points.dedup_by_key(|point| point.id);
            runtime.groups.insert(key, Group::new(points));
        }
        let keys = runtime.groups.keys().copied().collect::<Vec<_>>();
        for key in keys {
            let target = runtime.groups[&key].target();
            self.fill_gathering_group(scene, key, target, &mut runtime);
        }
        let changed = !runtime.nodes.is_empty();
        self.gathering.insert(scene, runtime);
        if changed {
            self.gathering_sync_scene_aoi(scene);
        }
    }

    pub(crate) fn gathering_candidates(&self, scene: i64, instance_id: i64) -> Vec<aoi::Candidate> {
        if instance_id != 0 {
            return Vec::new();
        }
        self.gathering
            .get(&scene)
            .into_iter()
            .flat_map(|runtime| runtime.nodes.values())
            .map(|node| aoi::Candidate {
                entity: aoi::Entity::Npc(node.uid),
                pos: node.pos,
            })
            .collect()
    }

    pub(crate) fn gathering_entity(&self, scene: i64, uid: i64, now_ms: u64) -> Option<EntityBase> {
        self.gathering
            .get(&scene)?
            .node(uid)
            .map(|node| node.entity(now_ms))
    }

    fn gathering_sync_scene_aoi(&mut self, scene: i64) {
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

    fn gathering_node_error(
        &self,
        role: &RoleInWorld,
        session_id: u64,
        req: &NpcInteractionReq,
        now_ms: i64,
    ) -> i32 {
        if req.scene_config_id != role.scene || role.scene_loading {
            return crate::npc::ERROR_SWITCHING_SCENES;
        }
        let Some(node) = self
            .gathering
            .get(&role.scene)
            .and_then(|runtime| runtime.node(req.npc_uid))
        else {
            return crate::npc::ERROR_NPC_MISSING;
        };
        if role.dead || req.interaction_id != node.interaction_id {
            return crate::npc::ERROR_NPC_PARAMETER;
        }
        if !self
            .aoi
            .get(&session_id)
            .is_some_and(|visible| visible.contains(&aoi::Entity::Npc(node.uid)))
            || distance_squared(role.pos, node.pos) > (node.reach + INTERACTION_SLACK).powi(2)
        {
            return crate::npc::ERROR_NPC_TOO_FAR;
        }
        let job = &self.life_forge[&role.row.id].job;
        let saved = personal_count(job, role.scene, node.source.id);
        let live = node
            .personal
            .get(&role.row.id)
            .copied()
            .unwrap_or(0)
            .max(saved);
        if node.depleted()
            || node.settling
            || self.gathering_pending.contains_key(&session_id)
            || node.personal_limit > 0 && live >= node.personal_limit
            || node.cooldowns.get(&role.row.id).copied().unwrap_or(0) >= now_ms / 1000
        {
            return crate::ERROR_COOLDOWN;
        }
        let condition = interaction_error(
            self.world_data.data(),
            role,
            node,
            self.config.server_open_time_secs,
        );
        if condition != 0 {
            return condition;
        }
        life_forge::gather_error(
            self.world_data.data(),
            role,
            job,
            &self.life_jobs[&role.row.id].state,
            &role.currency,
            node.collection_id,
            crate::now_secs() as i64,
            self.config.utc_offset_seconds,
            self.config.server_open_time_secs,
        )
    }

    /// Claim the whole gathering UID namespace, including missing/retired actors.
    pub(crate) fn gathering_interact(&mut self, session_id: u64, body: &[u8]) -> bool {
        let Ok(req) = NpcInteractionReq::decode(body) else {
            return false;
        };
        if !(UID_BASE..2 * UID_BASE).contains(&req.npc_uid) {
            return false;
        }
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.clone())
        else {
            return true;
        };
        let now_ms = crate::now_ms() as i64;
        let result = self.gathering_node_error(&role, session_id, &req, now_ms);
        let mut selected = None;
        let mut end_ms = now_ms;
        if result == 0 {
            let node = &self.gathering[&role.scene].nodes[&req.npc_uid];
            let row = self
                .world_data
                .data()
                .row("LifeCollectionConfig", node.collection_id)
                .expect("validated")
                .clone();
            let game_id = selected_game(self.world_data.data(), &row);
            end_ms = end_ms.saturating_add(gathering_end_duration(
                self.world_data.data(),
                &self.life_forge[&role.row.id].job,
                &row,
                game_id,
            ));
            selected = Some(PendingGather {
                node_uid: node.uid,
                scene: role.scene,
                start_pos: role.pos,
                start_ms: now_ms,
                end_ms,
                game_id,
                extra_main: None,
                plan: None,
                plan_state: None,
                retry_at_ms: 0,
            });
            self.gathering_pending
                .insert(session_id, selected.clone().expect("selected"));
            if game_id > 0 {
                self.gathering_deadlines.insert(
                    session_id,
                    Deadline {
                        due_ms: end_ms.saturating_add(MINIGAME_GRACE_MS),
                    },
                );
            }
        }
        self.send_game(
            session_id,
            INTERACTION,
            &NpcInteractionRsp {
                result,
                req: Some(req),
            },
        );
        if let Some(pending) = selected {
            self.send_gathering_state(session_id, &pending, false);
        }
        true
    }

    fn send_gathering_state(&mut self, session_id: u64, pending: &PendingGather, interrupt: bool) {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        let mut info = InteractInfo {
            e_type: interact_info::EState::Idle as i32,
            ..Default::default()
        };
        if !interrupt {
            let node = &self.gathering[&pending.scene].nodes[&pending.node_uid];
            let collection = self
                .world_data
                .data()
                .row("LifeCollectionConfig", node.collection_id)
                .expect("validated");
            let mut collection_info = ro3_proto::romsg::CollectionState {
                play_info: Some(InteractPlayInfo {
                    play_config_id: nth_int(collection, "_iPlayParam", 0),
                    play_end_time_stamp: pending.end_ms,
                }),
                ..Default::default()
            };
            if pending.game_id > 0 {
                collection_info.minigame_info = Some(CollectMinigameInfo {
                    mini_game_id: pending.game_id,
                    round: 1,
                    npc_id: node.uid,
                    job_id: int(collection, "_iJobId").clamp(0, i32::MAX as i64) as i32,
                });
            }
            info = InteractInfo {
                e_type: interact_info::EState::Collection as i32,
                state_id: 5,
                active_obj_id: node.uid,
                interact_config_id: node.interaction_id,
                collection_info: Some(collection_info),
                ..Default::default()
            };
        }
        self.send_game(
            session_id,
            STATE_CHANGE,
            &InteractChangeNtf {
                uid: role.row.id,
                data_info: Some(info),
                interrupt,
            },
        );
    }

    pub(crate) fn cancel_gathering(&mut self, session_id: u64, notify: bool) {
        if self.gathering_pending.remove(&session_id).is_none() {
            self.gathering_deadlines.remove(&session_id);
            return;
        }
        self.gathering_deadlines.remove(&session_id);
        if notify {
            self.send_gathering_idle_interrupt(session_id);
        }
    }

    pub(crate) fn gathering_player_moved(&mut self, session_id: u64) {
        let Some(pending) = self.gathering_pending.get(&session_id) else {
            return;
        };
        let moved = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .is_some_and(|role| {
                distance_squared(role.pos, pending.start_pos) > MOVE_CANCEL_SQUARED
            });
        if moved {
            self.cancel_gathering(session_id, true);
        }
    }

    fn validate_pending(&self, session_id: u64, pending: &PendingGather, now_ms: i64) -> i32 {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return crate::npc::ERROR_NPC_MISSING;
        };
        if role.scene != pending.scene
            || role.instance_id != 0
            || role.scene_loading
            || role.dead
            || self
                .last_combat_ms
                .get(&role.row.id)
                .is_some_and(|last| *last >= pending.start_ms as u64)
            || distance_squared(role.pos, pending.start_pos) > MOVE_CANCEL_SQUARED
        {
            return crate::npc::ERROR_NPC_MISSING;
        }
        let Some(node) = self
            .gathering
            .get(&pending.scene)
            .and_then(|runtime| runtime.node(pending.node_uid))
        else {
            return crate::npc::ERROR_NPC_MISSING;
        };
        if node.depleted()
            || distance_squared(role.pos, node.pos) > (node.reach + INTERACTION_SLACK).powi(2)
        {
            return crate::npc::ERROR_NPC_MISSING;
        }
        let job = &self.life_forge[&role.row.id].job;
        let live = node
            .personal
            .get(&role.row.id)
            .copied()
            .unwrap_or(0)
            .max(personal_count(job, role.scene, node.source.id));
        if node.personal_limit > 0 && live >= node.personal_limit
            || node.cooldowns.get(&role.row.id).copied().unwrap_or(0) >= now_ms / 1000
        {
            return crate::ERROR_COOLDOWN;
        }
        interaction_error(
            self.world_data.data(),
            role,
            node,
            self.config.server_open_time_secs,
        )
    }

    async fn settle_gathering(&mut self, session_id: u64, extra_main: i32) -> i32 {
        let Some(pending) = self.gathering_pending.get(&session_id).cloned() else {
            return crate::ERROR_COOLDOWN;
        };
        let Some(runtime) = self.gathering.get_mut(&pending.scene) else {
            return crate::npc::ERROR_NPC_MISSING;
        };
        let Some(node) = runtime.nodes.get_mut(&pending.node_uid) else {
            return crate::npc::ERROR_NPC_MISSING;
        };
        if node.settling {
            return crate::ERROR_COOLDOWN;
        }
        // Reserve before the writer await; the single world loop cannot admit a
        // second consumer of a shared-limit-one node while this settlement runs.
        node.settling = true;
        let scene = pending.scene;
        let node_uid = pending.node_uid;
        let result = self
            .settle_gathering_reserved(session_id, pending, extra_main)
            .await;
        if let Some(node) = self
            .gathering
            .get_mut(&scene)
            .and_then(|runtime| runtime.nodes.get_mut(&node_uid))
        {
            node.settling = false;
        }
        result
    }

    async fn settle_gathering_reserved(
        &mut self,
        session_id: u64,
        pending: PendingGather,
        extra_main: i32,
    ) -> i32 {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.clone())
        else {
            return crate::npc::ERROR_NPC_MISSING;
        };
        let role_id = role.row.id;
        let now_secs = crate::now_secs() as i64;
        let now_ms = crate::now_ms() as i64;
        let mut result = self.validate_pending(session_id, &pending, now_ms);
        if result == 0 && pending.plan.is_some() {
            let matches = pending.plan_state.as_ref().is_some_and(|base| {
                base.job == self.life_forge[&role_id].bytes()
                    && base.life == self.life_jobs[&role_id].bytes()
                    && base.items == role.items
                    && base.currency == role.currency
            });
            if !matches {
                self.cancel_gathering(session_id, true);
                return crate::ERROR_COOLDOWN;
            }
        }
        if result != 0 && pending.plan.is_some() {
            self.cancel_gathering(session_id, true);
            return result;
        }
        if let Some(previous) = pending.extra_main {
            if previous != extra_main {
                return crate::ERROR_PARAMETER;
            }
        }
        let mut plan = pending.plan.clone();
        if result == 0 && plan.is_none() {
            let node = &self.gathering[&pending.scene].nodes[&pending.node_uid];
            match life_forge::resolve_gather(
                self.world_data.data(),
                &role,
                &self.life_forge[&role_id].job,
                &self.life_jobs[&role_id].state,
                &role.items,
                &role.currency,
                node.collection_id,
                pending.scene,
                node.source.id,
                extra_main,
                now_secs,
                self.config.utc_offset_seconds,
                self.config.server_open_time_secs,
            ) {
                Ok(resolved) => plan = Some(resolved),
                Err(error) => result = error,
            }
        }
        let Some(plan) = plan else {
            return result;
        };
        if let Some(pending) = self.gathering_pending.get_mut(&session_id) {
            pending.extra_main = Some(extra_main);
            pending.plan_state = Some(PlanState {
                job: self.life_forge[&role_id].bytes(),
                life: self.life_jobs[&role_id].bytes(),
                items: role.items.clone(),
                currency: role.currency.clone(),
            });
            pending.plan = Some(plan.clone());
        }
        let mut task_state = self.task_entry(session_id);
        let mut task_infos = Vec::new();
        if let Some((book, _)) = task_state.as_mut() {
            let changed = crate::tasks::evaluate_day_counter_tasks(
                &self.task_index.defs,
                book,
                self.wild_afk
                    .get(&role_id)
                    .map(|state| state.consumed_today_seconds),
                self.wild_afk
                    .get(&role_id)
                    .map(|state| state.info.sum_high_multiplier_time),
                Some(
                    plan.next_life
                        .daily_energy_used(now_secs, self.config.utc_offset_seconds),
                ),
            );
            if changed.is_empty() {
                task_state = None;
            } else {
                task_infos = changed;
            }
        }
        let job_bytes = plan.next_job.encode_to_vec();
        let (restrict, runtime_bytes) = life_forge::next_life_bytes(&plan.next_life);
        let life_update = self
            .life_jobs
            .get(&role_id)
            .map(|runtime| ro3_db::LifeStateUpdate {
                expected: runtime.persisted.clone(),
                restrict: restrict.clone(),
                runtime: runtime_bytes.clone(),
            });
        let task_update = task_state
            .as_ref()
            .map(|(book, raw)| (raw.clone(), book.encode_to_vec()));
        if let Err(error) = self
            .roles
            .save_life_job_action(
                role_id,
                plan.next_items.clone(),
                plan.next_currency.clone(),
                task_update,
                life_update,
                ro3_db::LifeJobUpdate {
                    expected: self.life_forge[&role_id].persisted.clone(),
                    next: job_bytes.clone(),
                },
            )
            .await
        {
            tracing::warn!(role = role_id, %error, "gathering save failed");
            self.gathering_deadlines.remove(&session_id);
            if let Some(pending) = self.gathering_pending.get_mut(&session_id) {
                pending.retry_at_ms = (crate::now_ms() as i64).saturating_add(1_000);
            }
            return crate::ERROR_UNKNOWN;
        }
        let life_runtime = self.life_forge.get_mut(&role_id).expect("loaded");
        life_runtime.job = plan.next_job;
        life_runtime.persisted = Some(job_bytes);
        let life_state = self.life_jobs.get_mut(&role_id).expect("loaded");
        life_state.state = plan.next_life;
        life_state.persisted = Some((restrict, runtime_bytes));
        if let Some(live) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            live.items = plan.next_items;
            live.currency = plan.next_currency;
            if let Some((book, _)) = task_state {
                let raw = book.encode_to_vec();
                live.task_book = Some((book, Some(raw)));
            }
        }

        // The source is now committed. Remove the pending interaction before any
        // fallible presentation so a replay cannot grant a second reward.
        self.gathering_pending.remove(&session_id);
        self.gathering_deadlines.remove(&session_id);
        let saved_count = personal_count(
            &self.life_forge[&role_id].job,
            pending.scene,
            self.gathering[&pending.scene].nodes[&pending.node_uid]
                .source
                .id,
        );
        let depleted = {
            let runtime = self.gathering.get_mut(&pending.scene).expect("runtime");
            let node = runtime.nodes.get_mut(&pending.node_uid).expect("node");
            node.total = node.total.saturating_add(1);
            node.personal.insert(role_id, saved_count);
            if node.cooldown_seconds > 0 {
                node.cooldowns
                    .insert(role_id, now_ms / 1000 + i64::from(node.cooldown_seconds));
            }
            node.depleted()
        };
        self.send_items_sync(session_id).await;
        self.send_life_sync(session_id);
        self.send_life_job_sync(session_id);
        self.send_life_health(session_id, None, 0);
        if !task_infos.is_empty() {
            self.send_task_increment(session_id, task_infos, Vec::new());
        }
        self.request_task_settle(session_id);
        let change = self.gathering[&pending.scene].nodes[&pending.node_uid].collection_change();
        self.broadcast_entity_at_instance(
            pending.scene,
            0,
            aoi::Entity::Npc(pending.node_uid),
            self.gathering[&pending.scene].nodes[&pending.node_uid].pos,
            0,
            crate::msg_id::ENTITY_BASE_CHANGE,
            &change,
        );
        if depleted {
            self.deplete_gathering_node(pending.scene, pending.node_uid);
        }
        self.send_gathering_idle(session_id);
        0
    }

    fn send_gathering_idle_interrupt(&mut self, session_id: u64) {
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return;
        };
        self.send_game(
            session_id,
            STATE_CHANGE,
            &InteractChangeNtf {
                uid: role_id,
                data_info: Some(InteractInfo {
                    e_type: interact_info::EState::Idle as i32,
                    ..Default::default()
                }),
                r#interrupt: true,
            },
        );
    }

    fn send_gathering_idle(&mut self, session_id: u64) {
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return;
        };
        self.send_game(
            session_id,
            STATE_CHANGE,
            &InteractChangeNtf {
                uid: role_id,
                data_info: Some(InteractInfo {
                    e_type: interact_info::EState::Idle as i32,
                    ..Default::default()
                }),
                ..Default::default()
            },
        );
    }

    fn deplete_gathering_node(&mut self, scene: i64, uid: i64) {
        let (key, refresh) = {
            let Some(runtime) = self.gathering.get_mut(&scene) else {
                return;
            };
            let Some(node) = runtime.nodes.remove(&uid) else {
                return;
            };
            let key = (node.source.group_id, node.source.refresh_id);
            if let Some(group) = runtime.groups.get_mut(&key) {
                group.occupied.remove(&node.source.id);
            }
            let refresh = runtime
                .groups
                .get(&key)
                .map_or(1, |group| group.refresh_seconds);
            (key, refresh)
        };
        if let Some(runtime) = self.gathering.get_mut(&scene) {
            runtime
                .refills
                .entry(key)
                .or_default()
                .push((crate::now_ms() as i64).saturating_add(refresh.saturating_mul(1000)));
        }
        self.gathering_sync_scene_aoi(scene);
    }

    pub(crate) async fn finish_gathering_minigame(
        &mut self,
        session_id: u64,
        req: FinishLifeJobGameReq,
    ) {
        let now_ms = crate::now_ms() as i64;
        let mut result = crate::npc::ERROR_NPC_PARAMETER;
        if let Some(pending) = self.gathering_pending.get(&session_id) {
            if pending.game_id > 0
                && pending.game_id == req.game_id
                && pending.node_uid == req.npc_guid
                && (1..=5).contains(&req.rating)
                && self
                    .world_data
                    .data()
                    .row("LifeGamePlayAward", i64::from(req.rating))
                    .is_some()
            {
                if now_ms < pending.end_ms
                    || now_ms > pending.end_ms.saturating_add(MINIGAME_GRACE_MS)
                {
                    result = crate::ERROR_COOLDOWN;
                } else {
                    let extra = self
                        .world_data
                        .data()
                        .row("LifeGamePlayAward", i64::from(req.rating))
                        .map(|row| int(row, "_iExtraAwardNum").clamp(0, 100) as i32)
                        .unwrap_or(0);
                    result = self.settle_gathering(session_id, extra).await;
                }
            }
        }
        self.send_game(session_id, MINIGAME, &FinishLifeJobGameResp { result });
    }

    pub(crate) async fn tick_gathering(&mut self) {
        let now_ms = crate::now_ms() as i64;
        let expired = self
            .gathering_deadlines
            .iter()
            .filter(|(_, deadline)| deadline.due_ms <= now_ms)
            .map(|(&session_id, _)| session_id)
            .collect::<Vec<_>>();
        for session_id in expired {
            self.cancel_gathering(session_id, true);
        }

        let mut spawn_scenes = BTreeSet::new();
        let due = self
            .gathering
            .iter()
            .flat_map(|(&scene, runtime)| {
                runtime.refills.iter().flat_map(move |(&key, dues)| {
                    dues.iter()
                        .filter(move |due| **due <= now_ms)
                        .map(move |_| (scene, key))
                })
            })
            .collect::<Vec<_>>();
        for (scene, key) in due {
            let Some(mut runtime) = self.gathering.remove(&scene) else {
                continue;
            };
            let dues = runtime.refills.get_mut(&key).expect("refill");
            let due = *dues.iter().find(|due| **due <= now_ms).expect("due refill");
            let index = dues
                .iter()
                .position(|value| *value == due)
                .expect("due refill");
            dues.remove(index);
            if dues.is_empty() {
                runtime.refills.remove(&key);
            }
            let group = runtime.groups.get(&key).expect("group");
            let occupied = group.occupied.len();
            let target = if occupied < group.minimum() {
                group.target()
            } else {
                group.target().min(occupied + 1)
            };
            self.fill_gathering_group(scene, key, target, &mut runtime);
            self.gathering.insert(scene, runtime);
            spawn_scenes.insert(scene);
        }
        for scene in spawn_scenes {
            self.gathering_sync_scene_aoi(scene);
        }

        let ready = self
            .gathering_pending
            .iter()
            .filter(|(_, pending)| {
                (pending.game_id == 0 || pending.plan.is_some())
                    && pending.end_ms <= now_ms
                    && pending.retry_at_ms <= now_ms
            })
            .map(|(&session_id, pending)| (session_id, pending.extra_main.unwrap_or(0)))
            .collect::<Vec<_>>();
        for (session_id, extra_main) in ready {
            let result = self.settle_gathering(session_id, extra_main).await;
            if result != 0
                && !self
                    .gathering_pending
                    .get(&session_id)
                    .is_some_and(|pending| pending.plan.is_some())
            {
                self.cancel_gathering(session_id, true);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use prost::Message;
    use ro3_proto::romsg::AoIViewChangeData;
    use std::sync::Arc;
    use tokio::sync::mpsc;

    async fn fixture() -> (
        crate::LoopState,
        mpsc::Receiver<ro3_net::Outbound>,
        crate::tests::TestRoot,
    ) {
        let (mut state, rx, cleanup) = crate::life_forge::tests::fixture().await;
        let root = cleanup.0.clone();
        for (name, value) in [
            (
                "NPCConfig.json",
                serde_json::json!({"9001":{"_iID":9001,"_iNPCType":2,"_iNPCSubType":12,"_iSubTypeValue":100100,"_kName":"Ore","_iCamp":1,"_iInteractDistance":2,"_iInteractID":[9002],"_iCTimes":[1,0],"_iInterval":0}}),
            ),
            (
                "NPCInteractConfig.json",
                serde_json::json!({"9002":{"_iStatusID":5,"_iNPCCondition":0,"_iCondition":0,"_iButtenCond":0}}),
            ),
            (
                "LifeCollectionConfig.json",
                serde_json::json!({"100100":{"_iCollectionId":100100,"_iJobId":2,"_iCondition":0,"_iVitalitycost":7,"_iNeedExp":10,"_iDropId":[300],"_iPlayParam":[123,1],"_kMultiverseArray":[0]}}),
            ),
            (
                "LifeDropConfig.json",
                serde_json::json!({"300":{"_iCondition":0,"_iMultiGroupIDId":112001,"_iDropRate":10000,"_iIsMain":1,"_iItemId":[502]}}),
            ),
            (
                "LifeGameConfig.json",
                serde_json::json!({"7001":{"_iID":7001,"_iDuration":1}}),
            ),
            (
                "LifeGamePlayAward.json",
                serde_json::json!({"5":{"_iID":5,"_iExtraAwardNum":2}}),
            ),
        ] {
            std::fs::write(
                root.join("data/config").join(name),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        let data = ro3_data::GameData::load(root.join("data"));
        state.task_index = ro3_data::tasks::TaskIndex::new(&data);
        state.world_data = Arc::new(crate::WorldData::new(Arc::new(data)));
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        {
            let job = &mut state.life_forge.get_mut(&role_id).unwrap().job;
            job.active_lifejob.insert(1, 2);
            let info = job.life_job_info_map.entry(2).or_default();
            info.job_level = 1;
            info.gather_info
                .get_or_insert_with(Default::default)
                .item_details
                .insert(100100, 1);
            job.life_job_un_lock_drop.insert(300, 1);
        }
        {
            let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
            role.scene = 10;
            role.row.scene_entry = 10;
            role.instance_id = 0;
            role.scene_loading = false;
            role.dead = false;
            role.pos = [0.0; 3];
        }
        state.scenes.insert(10, HashSet::from([1]));
        state.gathering.insert(10, SceneGathering::new(10));
        let point = GatheringSpawnPoint {
            id: 77,
            group_id: 8,
            refresh_id: 9,
            point: MapPoint {
                x: 0.0,
                y: 0.0,
                z: 0.0,
                face: 0.0,
            },
            candidates: vec![(9001, 1)],
            minimum_population: 1,
            target_population: 1,
            refresh_seconds: 30,
        };
        let uid = state.allocate_gathering_uid().unwrap();
        state.gathering.get_mut(&10).unwrap().groups.insert(
            (8, 9),
            Group {
                points: vec![point.clone()],
                occupied: HashSet::from([77]),
                refresh_seconds: 30,
            },
        );
        state.gathering.get_mut(&10).unwrap().nodes.insert(
            uid,
            Node {
                uid,
                source: point,
                npc_id: 9001,
                collection_id: 100100,
                interaction_id: 9002,
                name: "Ore".into(),
                camp: 1,
                pos: [0.0; 3],
                face: 0.0,
                reach: 2.0,
                shared_limit: 1,
                personal_limit: 0,
                cooldown_seconds: 0,
                born_ms: 0,
                total: 0,
                personal: HashMap::new(),
                cooldowns: HashMap::new(),
                settling: false,
            },
        );
        state.aoi.insert(1, HashSet::from([aoi::Entity::Npc(uid)]));
        (state, rx, cleanup)
    }

    fn request(uid: i64) -> NpcInteractionReq {
        NpcInteractionReq {
            npc_uid: uid,
            interaction_id: 9002,
            scene_config_id: 10,
            pos: Some(Vec3 {
                x: 9999.0,
                y: 9999.0,
                z: 9999.0,
            }),
            ..Default::default()
        }
    }

    fn outputs(rx: &mut mpsc::Receiver<ro3_net::Outbound>) -> Vec<(u32, Vec<u8>)> {
        crate::tests::chat_outputs(rx)
    }

    #[tokio::test]
    async fn collection_settles_atomically_depletes_and_refreshes_with_a_new_uid() {
        let (mut state, mut rx, _cleanup) = fixture().await;
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        let uid = *state.gathering[&10].nodes.keys().next().unwrap();
        assert!(state.gathering_interact(1, &request(uid).encode_to_vec()));
        let frames = outputs(&mut rx);
        assert!(frames.iter().any(|(id, body)| *id == INTERACTION
            && NpcInteractionRsp::decode(body.as_slice()).is_ok_and(
                |reply| reply.result == 0 && reply.req.as_ref().unwrap().npc_uid == uid
            )));
        assert!(frames.iter().any(|(id, body)| *id == STATE_CHANGE
            && InteractChangeNtf::decode(body.as_slice()).is_ok_and(|reply| reply
                .data_info
                .unwrap()
                .e_type
                == interact_info::EState::Collection as i32)));
        assert_eq!(
            state.sessions[&1].role.as_ref().unwrap().currency,
            vec![(407, 5)]
        );
        state.gathering_pending.get_mut(&1).unwrap().end_ms = 0;
        state.tick_gathering().await;
        assert!(state.gathering_pending.is_empty());
        let role = state.sessions[&1].role.as_ref().unwrap();
        assert_eq!(role.currency, vec![(407, 0)]);
        assert_eq!(
            role.items
                .iter()
                .find(|item| item.entry == 502)
                .unwrap()
                .stack,
            1
        );
        assert_eq!(
            state.life_jobs[&role_id].state.restrict.restrict_count[&crate::life_jobs::VIGOR_ID]
                .count,
            498
        );
        assert_eq!(
            state.life_forge[&role_id]
                .job
                .general_collection_times_by_map[&10]
                .times[&77],
            1
        );
        assert!(state.gathering[&10].nodes.is_empty());
        let frames = outputs(&mut rx);
        let change = frames
            .iter()
            .position(|(id, _)| *id == crate::msg_id::ENTITY_BASE_CHANGE)
            .unwrap();
        let idle = frames
            .iter()
            .position(|(id, body)| {
                *id == STATE_CHANGE
                    && InteractChangeNtf::decode(body.as_slice())
                        .is_ok_and(|reply| !reply.r#interrupt)
            })
            .unwrap();
        assert!(change < idle);
        assert!(frames
            .iter()
            .any(|(id, body)| *id == crate::msg_id::SYNC_AOI_VIEW
                && AoIViewChangeData::decode(body.as_slice())
                    .is_ok_and(|view| view.leave_aoi == vec![uid as u64])));
        // A replay has no pending source and cannot grant again.
        assert!(state.gathering_interact(1, &request(uid).encode_to_vec()));
        assert!(outputs(&mut rx).iter().any(|(id, body)| *id == INTERACTION
            && NpcInteractionRsp::decode(body.as_slice())
                .is_ok_and(|reply| reply.result == crate::npc::ERROR_NPC_MISSING)));
        state
            .gathering
            .get_mut(&10)
            .unwrap()
            .refills
            .insert((8, 9), vec![0]);
        state.tick_gathering().await;
        let new_uid = *state.gathering[&10].nodes.keys().next().unwrap();
        assert_ne!(new_uid, uid);
        assert_eq!(state.gathering[&10].nodes[&new_uid].total, 0);
    }

    #[tokio::test]
    async fn combat_during_cast_cancels_without_reward() {
        let (mut state, mut rx, _cleanup) = fixture().await;
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        let uid = *state.gathering[&10].nodes.keys().next().unwrap();
        assert!(state.gathering_interact(1, &request(uid).encode_to_vec()));
        outputs(&mut rx);
        let started = state.gathering_pending[&1].start_ms;
        state.last_combat_ms.insert(role_id, started as u64);
        state.gathering_pending.get_mut(&1).unwrap().end_ms = 0;
        state.tick_gathering().await;
        assert!(state.gathering_pending.is_empty());
        let role = state.sessions[&1].role.as_ref().unwrap();
        assert_eq!(role.currency, vec![(407, 5)]);
        assert!(!role.items.iter().any(|item| item.entry == 502));
        assert_eq!(state.gathering[&10].nodes[&uid].total, 0);
        assert!(outputs(&mut rx).iter().any(|(id, body)| *id == STATE_CHANGE
            && InteractChangeNtf::decode(body.as_slice()).is_ok_and(|reply| reply.r#interrupt)));
    }

    #[tokio::test]
    async fn movement_cancels_without_reward_and_minigame_rating_is_bounded() {
        let (mut state, mut rx, _cleanup) = fixture().await;
        let uid = *state.gathering[&10].nodes.keys().next().unwrap();
        state.gathering_interact(1, &request(uid).encode_to_vec());
        outputs(&mut rx);
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos[0] = 1.0;
        state.gathering_player_moved(1);
        assert!(state.gathering_pending.is_empty());
        state.tick_gathering().await;
        assert_eq!(
            state.sessions[&1].role.as_ref().unwrap().currency,
            vec![(407, 5)]
        );

        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [0.0; 3];
        state.gathering_interact(1, &request(uid).encode_to_vec());
        outputs(&mut rx);
        state
            .gathering
            .get_mut(&10)
            .unwrap()
            .nodes
            .get_mut(&uid)
            .unwrap()
            .shared_limit = 0;
        let pending = state.gathering_pending.get_mut(&1).unwrap();
        pending.game_id = 7001;
        pending.end_ms = (crate::now_ms() as i64) - 1;
        state
            .finish_gathering_minigame(
                1,
                FinishLifeJobGameReq {
                    game_id: 7001,
                    npc_guid: uid,
                    rating: 5,
                },
            )
            .await;
        assert!(outputs(&mut rx).iter().any(|(id, body)| *id == MINIGAME
            && FinishLifeJobGameResp::decode(body.as_slice())
                .is_ok_and(|reply| reply.result == 0)));
        assert_eq!(
            state.sessions[&1]
                .role
                .as_ref()
                .unwrap()
                .items
                .iter()
                .find(|item| item.entry == 502)
                .unwrap()
                .stack,
            3
        );
        state
            .finish_gathering_minigame(
                1,
                FinishLifeJobGameReq {
                    game_id: 7001,
                    npc_guid: uid,
                    rating: 5,
                },
            )
            .await;
        assert!(outputs(&mut rx).iter().any(|(id, body)| *id == MINIGAME
            && FinishLifeJobGameResp::decode(body.as_slice())
                .is_ok_and(|reply| reply.result == crate::npc::ERROR_NPC_PARAMETER)));
        assert_eq!(
            state.sessions[&1]
                .role
                .as_ref()
                .unwrap()
                .items
                .iter()
                .find(|item| item.entry == 502)
                .unwrap()
                .stack,
            3
        );
    }

    #[tokio::test]
    async fn cached_plan_cannot_overwrite_newer_role_state_after_a_failed_save() {
        let (mut state, mut rx, _cleanup) = fixture().await;
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        let uid = *state.gathering[&10].nodes.keys().next().unwrap();
        state
            .gathering
            .get_mut(&10)
            .unwrap()
            .nodes
            .get_mut(&uid)
            .unwrap()
            .shared_limit = 0;
        state.gathering_interact(1, &request(uid).encode_to_vec());
        outputs(&mut rx);
        state.gathering_pending.get_mut(&1).unwrap().end_ms = 0;
        let persisted = state.life_forge[&role_id].persisted.clone();
        state.life_forge.get_mut(&role_id).unwrap().persisted = Some(b"stale".into());
        state.tick_gathering().await;
        assert!(state.gathering_pending[&1].plan.is_some());
        state
            .life_forge
            .get_mut(&role_id)
            .unwrap()
            .job
            .life_job_info_map
            .get_mut(&2)
            .unwrap()
            .job_exp = 55;
        state.life_forge.get_mut(&role_id).unwrap().persisted = persisted;
        state.gathering_pending.get_mut(&1).unwrap().retry_at_ms = 0;
        state.tick_gathering().await;
        assert!(state.gathering_pending.is_empty());
        assert_eq!(
            state.life_forge[&role_id].job.life_job_info_map[&2].job_exp,
            55
        );
        assert_eq!(
            state.sessions[&1].role.as_ref().unwrap().currency,
            vec![(407, 5)]
        );
    }

    #[tokio::test]
    async fn failed_minigame_save_retries_the_frozen_source_automatically() {
        let (mut state, mut rx, _cleanup) = fixture().await;
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        let uid = *state.gathering[&10].nodes.keys().next().unwrap();
        state
            .gathering
            .get_mut(&10)
            .unwrap()
            .nodes
            .get_mut(&uid)
            .unwrap()
            .shared_limit = 0;
        state.gathering_interact(1, &request(uid).encode_to_vec());
        outputs(&mut rx);
        let pending = state.gathering_pending.get_mut(&1).unwrap();
        pending.game_id = 7001;
        pending.end_ms = (crate::now_ms() as i64) - 1;
        let persisted = state.life_forge[&role_id].persisted.clone();
        state.life_forge.get_mut(&role_id).unwrap().persisted = Some(b"stale".into());
        state
            .finish_gathering_minigame(
                1,
                FinishLifeJobGameReq {
                    game_id: 7001,
                    npc_guid: uid,
                    rating: 5,
                },
            )
            .await;
        assert!(outputs(&mut rx).iter().any(|(id, body)| *id == MINIGAME
            && FinishLifeJobGameResp::decode(body.as_slice())
                .is_ok_and(|reply| reply.result == crate::ERROR_UNKNOWN)));
        assert!(state.gathering_pending[&1].plan.is_some());
        assert!(!state.gathering_deadlines.contains_key(&1));
        state.life_forge.get_mut(&role_id).unwrap().persisted = persisted;
        state.gathering_pending.get_mut(&1).unwrap().retry_at_ms = 0;
        state.tick_gathering().await;
        assert!(state.gathering_pending.is_empty());
        assert_eq!(
            state.sessions[&1]
                .role
                .as_ref()
                .unwrap()
                .items
                .iter()
                .find(|item| item.entry == 502)
                .unwrap()
                .stack,
            3
        );
    }

    #[tokio::test]
    async fn minigame_duration_replaces_the_base_collection_presentation() {
        let (state, _rx, _cleanup) = fixture().await;
        let row = serde_json::json!({"_iPlayParam":[123,5000]});
        assert_eq!(
            gathering_end_duration(
                state.world_data.data(),
                &state.life_forge[&state.sessions[&1].role.as_ref().unwrap().row.id].job,
                &row,
                0
            ),
            5000
        );
        assert_eq!(
            gathering_end_duration(
                state.world_data.data(),
                &state.life_forge[&state.sessions[&1].role.as_ref().unwrap().row.id].job,
                &row,
                7001
            ),
            1
        );
    }

    #[test]
    fn gathering_entities_keep_collection_maps_and_use_npc_actor_semantics() {
        let node = Node {
            uid: UID_BASE + 7,
            source: GatheringSpawnPoint {
                id: 77,
                group_id: 8,
                refresh_id: 9,
                point: MapPoint {
                    x: 1.0,
                    y: 2.0,
                    z: 3.0,
                    face: 4.0,
                },
                candidates: vec![(9001, 1)],
                minimum_population: 1,
                target_population: 1,
                refresh_seconds: 30,
            },
            npc_id: 9001,
            collection_id: 100100,
            interaction_id: 9002,
            name: "Ore".into(),
            camp: 1,
            pos: [1.0, 2.0, 3.0],
            face: 4.0,
            reach: 2.0,
            shared_limit: 0,
            personal_limit: 0,
            cooldown_seconds: 0,
            born_ms: 123,
            total: 2,
            personal: HashMap::from([(9, 2)]),
            cooldowns: HashMap::from([(9, 99)]),
            settling: false,
        };
        let entity = node.entity(456);
        assert_eq!(entity.uuid, node.uid as u64);
        assert_eq!(entity.entity_type, 2);
        assert_eq!(entity.notify_type, entity_base::NotifyType::All as i32);
        let info = entity.collection_info.unwrap();
        assert_eq!(info.total_collect_count, 2);
        assert_eq!(info.point_config_id, 77);
        assert_eq!(info.collect_cd.get(&0), Some(&0));
        assert_eq!(info.collect_count_by_player.get(&0), Some(&0));
        assert_eq!(info.collect_cd.get(&9), Some(&99));
        assert_eq!(info.collect_count_by_player.get(&9), Some(&2));
        assert_eq!(
            node.collection_change().notify_type,
            entity_base::NotifyType::CollectionInfo as i32
        );
    }
}

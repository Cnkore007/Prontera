//! Allied scripted-dungeon companions (`RaidTrialsService.Companions` and
//! `CompanionUnit`). Companions own a separate UID namespace and runtime: they
//! are visible monster-type props, but are neither ordinary monsters nor room
//! wave members. Their damage is credited to a loaded participant without
//! making them targetable by players.

use std::collections::{HashMap, HashSet};

use ro3_data::{int, GameData, MapWorld, MonsterTemplate};
use ro3_proto::romsg::{
    AoIProperty, AoiAttrChange, DamageHitResult, DamageInfo, EntityBase, EntityState,
    MovementChangeNtf, MovementInfo, MovementTransitionType, MovementType, MovementWalk,
    SkillHitInfo, UseInSkillInfo, Vec3,
};

use super::{aoi, msg_id, scripted, MonsterCombat, MonsterLife, PendingKill};
use crate::{
    damage_branch, distance_xz, element_factor, facing_angle, monster_combat_hit_damage,
    monster_hp_change, monster_state_change, DefenderStats, HitRolls, HitSkill, LoopState,
    UnitKind,
};

/// Upstream `CompanionUnit.UidBase`. Kept below 2^53 for client Lua numbers.
pub(super) const COMPANION_UID_BASE: u64 = 1 << 50;
const MIN_ACTION_MS: u64 = 200;
const APPROACH_SHARE: f32 = 0.8;
const HOME_METRES: f32 = 0.25;
const WALK_RESEND_MS: u64 = 200;
const FIRST_SWING_DELAY_MS: u64 = 300;
const MAX_TICK_MS: u64 = 1_000;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct CompanionSkill {
    pub(super) id: i32,
    pub(super) cooldown_ms: u64,
    pub(super) action_ms: u64,
    pub(super) range: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct CompanionKit {
    pub(super) npc: i32,
    pub(super) template: MonsterTemplate,
    pub(super) skills: Vec<CompanionSkill>,
    pub(super) speed_cm: i32,
    pub(super) search_ms: u64,
    pub(super) attack_tick_ms: u64,
    pub(super) view_range: f32,
    pub(super) chase_distance: f32,
}

impl CompanionKit {
    /// Mirrors `CompanionUnit.Build`: a player-camp monster NPC with its own
    /// skill rows and a stay-in-place AI row. Missing or hostile data fails
    /// closed, so an unsupported companion cannot silently become an actor.
    pub(super) fn build(data: &GameData, npc: i32) -> Option<Self> {
        let row = data.row("NPCConfig", i64::from(npc))?;
        if int(row, "_iNPCType") != 1 {
            return None;
        }
        let template = MonsterTemplate::resolve(data, npc)?;
        if template.camp != 1 {
            return None;
        }
        let listed = row.get("_kSkills")?.as_array()?;
        if listed.is_empty() {
            return None;
        }
        let mut skills = Vec::with_capacity(listed.len());
        for value in listed {
            let id = i32::try_from(value.as_i64()?).ok()?;
            if id <= 0 {
                return None;
            }
            let skill = data.row("SkillConfig", i64::from(id))?;
            let cooldown_ms = int(skill, "_iCD").max(0) as u64;
            let action_ms = int(skill, "_iActionTime").max(MIN_ACTION_MS as i64) as u64;
            let range = int(skill, "_iDistanceMax") as f32 / 100.0;
            if !range.is_finite() || range < 0.0 {
                return None;
            }
            skills.push(CompanionSkill {
                id,
                cooldown_ms,
                action_ms,
                range,
            });
        }
        let ai = data.row("AIConfig", int(row, "_iAI"))?;
        if int(ai, "_iStayInPlace") != 1 {
            return None;
        }
        let view_range = int(ai, "_iViewRange") as f32 / 100.0;
        let chase_distance = int(ai, "_iChaseDistance") as f32 / 100.0;
        let speed_cm = i32::try_from(int(row, "_iSpeed").max(0)).ok()?;
        if !view_range.is_finite()
            || !chase_distance.is_finite()
            || view_range < 0.0
            || chase_distance < 0.0
        {
            return None;
        }
        Some(Self {
            npc,
            template,
            skills,
            speed_cm,
            search_ms: int(ai, "_iSearchTime").max(1) as u64,
            attack_tick_ms: int(ai, "_iAttackTickTime").max(0) as u64,
            view_range,
            chase_distance,
        })
    }
}

#[derive(Debug, Clone)]
pub(super) struct CompanionSpawn {
    pub(super) spec: scripted::SceneActor,
    pub(super) kit: CompanionKit,
    pub(super) placement: scripted::ActorPlacement,
}

pub(super) fn companion_spawn(
    data: &GameData,
    map: &MapWorld,
    spec: &scripted::SceneActor,
) -> Option<CompanionSpawn> {
    if !spec.companion || !spec.buffs.is_empty() {
        return None;
    }
    let point = *map.points.get(&spec.point)?;
    Some(CompanionSpawn {
        spec: spec.clone(),
        kit: CompanionKit::build(data, spec.npc)?,
        placement: scripted::actor_placement(point, spec.offset)?,
    })
}

#[derive(Debug, Clone)]
pub(super) struct PendingCompanionHit {
    pub(super) target: i64,
    pub(super) skill: CompanionSkill,
    pub(super) session_id: i64,
    pub(super) at_ms: u64,
}

#[derive(Debug, Clone)]
pub(super) struct CompanionUnit {
    pub(super) uid: u64,
    pub(super) scene: i64,
    pub(super) instance_id: i64,
    pub(super) npc: i32,
    pub(super) point: i64,
    pub(super) pos: [f32; 3],
    pub(super) home: [f32; 3],
    pub(super) face: f32,
    pub(super) hp: i64,
    pub(super) dead: bool,
    pub(super) kit: CompanionKit,
    target: Option<i64>,
    ready_ms: HashMap<i32, u64>,
    next_attack_ms: u64,
    next_search_ms: u64,
    next_walk_ms: u64,
    moving: bool,
    last_tick_ms: u64,
    born_time_ms: u64,
    pending_hits: Vec<PendingCompanionHit>,
    remove_at_ms: u64,
}

impl CompanionUnit {
    fn new(uid: u64, scene: i64, instance_id: i64, spawn: CompanionSpawn, now: u64) -> Self {
        let CompanionSpawn {
            spec,
            kit,
            placement,
        } = spawn;
        Self {
            uid,
            scene,
            instance_id,
            npc: spec.npc,
            point: spec.point,
            pos: placement.pos,
            home: placement.pos,
            face: placement.face,
            hp: kit.template.max_hp,
            dead: false,
            kit,
            target: None,
            ready_ms: HashMap::new(),
            next_attack_ms: 0,
            next_search_ms: 0,
            next_walk_ms: 0,
            moving: false,
            last_tick_ms: now,
            born_time_ms: now,
            pending_hits: Vec::new(),
            remove_at_ms: 0,
        }
    }

    pub(super) fn alive(&self) -> bool {
        !self.dead && self.hp > 0
    }

    pub(super) fn id(&self) -> scripted::ActorId {
        scripted::ActorId {
            npc: self.npc,
            point: self.point,
        }
    }

    fn skill(&self, id: i32) -> Option<CompanionSkill> {
        self.kit.skills.iter().copied().find(|skill| skill.id == id)
    }
}

#[derive(Debug, Clone, Default)]
struct InstanceCompanions {
    units: Vec<CompanionUnit>,
    fallen: HashSet<scripted::ActorId>,
}

#[derive(Debug, Clone, Default)]
pub(super) struct CompanionRuntime {
    next_serial: u64,
    instances: HashMap<i64, InstanceCompanions>,
}

#[derive(Debug, Clone, Default)]
pub(super) struct CompanionSync {
    pub(super) removed: Vec<CompanionUnit>,
    pub(super) added: Vec<CompanionUnit>,
}

#[derive(Debug, Clone)]
pub(super) struct DueCompanionHit {
    pub(super) instance_id: i64,
    pub(super) companion_uid: u64,
    pub(super) hit: PendingCompanionHit,
}

impl CompanionRuntime {
    pub(super) fn get(&self, uid: u64) -> Option<&CompanionUnit> {
        self.instances
            .values()
            .flat_map(|state| state.units.iter())
            .find(|unit| unit.uid == uid)
    }

    pub(super) fn get_mut(&mut self, uid: u64) -> Option<&mut CompanionUnit> {
        self.instances
            .values_mut()
            .flat_map(|state| state.units.iter_mut())
            .find(|unit| unit.uid == uid)
    }

    pub(super) fn units(&self, instance_id: i64) -> impl Iterator<Item = &CompanionUnit> {
        self.instances
            .get(&instance_id)
            .into_iter()
            .flat_map(|state| state.units.iter())
    }

    pub(super) fn sync(
        &mut self,
        instance_id: i64,
        scene: i64,
        spawns: &[CompanionSpawn],
        now: u64,
    ) -> Option<CompanionSync> {
        let wanted: HashSet<_> = spawns.iter().map(|spawn| spawn.spec.id()).collect();
        let state = self.instances.entry(instance_id).or_default();
        let living: HashSet<_> = state
            .units
            .iter()
            .filter(|unit| unit.alive())
            .map(CompanionUnit::id)
            .collect();
        let additions = spawns
            .iter()
            .filter(|spawn| {
                !living.contains(&spawn.spec.id()) && !state.fallen.contains(&spawn.spec.id())
            })
            .cloned()
            .collect::<Vec<_>>();
        let next_serial = self.next_serial.checked_add(additions.len() as u64)?;
        if next_serial >= COMPANION_UID_BASE {
            return None;
        }
        let removed = state
            .units
            .iter()
            .filter(|unit| unit.alive() && !wanted.contains(&unit.id()))
            .cloned()
            .collect();
        state
            .units
            .retain(|unit| unit.dead || wanted.contains(&unit.id()));
        let mut added = Vec::with_capacity(additions.len());
        for spawn in additions {
            self.next_serial = self.next_serial.checked_add(1)?;
            let unit = CompanionUnit::new(
                COMPANION_UID_BASE | self.next_serial,
                scene,
                instance_id,
                spawn,
                now,
            );
            added.push(unit.clone());
            state.units.push(unit);
        }
        Some(CompanionSync { removed, added })
    }

    pub(super) fn clear_instance(&mut self, instance_id: i64) -> Vec<CompanionUnit> {
        self.instances
            .remove(&instance_id)
            .map(|state| state.units)
            .unwrap_or_default()
    }

    pub(super) fn take_due_hits(&mut self, now: u64) -> Vec<DueCompanionHit> {
        let mut due = Vec::new();
        let mut instance_ids = self.instances.keys().copied().collect::<Vec<_>>();
        instance_ids.sort_unstable();
        for instance_id in instance_ids {
            let state = self
                .instances
                .get_mut(&instance_id)
                .expect("instance id collected");
            for unit in &mut state.units {
                unit.pending_hits.retain(|hit| {
                    if hit.at_ms <= now {
                        due.push(DueCompanionHit {
                            instance_id,
                            companion_uid: unit.uid,
                            hit: hit.clone(),
                        });
                        false
                    } else {
                        true
                    }
                });
            }
        }
        due.sort_by_key(|due| (due.hit.at_ms, due.companion_uid, due.hit.session_id));
        due
    }

    pub(super) fn take_expired_corpses(&mut self, now: u64) -> Vec<CompanionUnit> {
        let mut expired = Vec::new();
        let mut instance_ids = self.instances.keys().copied().collect::<Vec<_>>();
        instance_ids.sort_unstable();
        for instance_id in instance_ids {
            let state = self
                .instances
                .get_mut(&instance_id)
                .expect("instance id collected");
            state.units.retain(|unit| {
                if unit.dead && unit.remove_at_ms <= now {
                    expired.push(unit.clone());
                    false
                } else {
                    true
                }
            });
        }
        expired
    }

    pub(super) fn mark_fallen(&mut self, uid: u64, now: u64) -> bool {
        let Some((instance_id, id)) = self.get(uid).map(|unit| (unit.instance_id, unit.id()))
        else {
            return false;
        };
        let Some(unit) = self.get_mut(uid) else {
            return false;
        };
        if unit.dead {
            return false;
        }
        let was_moving = unit.moving;
        unit.moving = false;
        unit.hp = 0;
        unit.dead = true;
        unit.target = None;
        unit.pending_hits.clear();
        unit.remove_at_ms = now.saturating_add(u64::from(unit.kit.template.body_remain_ms));
        if let Some(state) = self.instances.get_mut(&instance_id) {
            state.fallen.insert(id);
        }
        was_moving
    }
}

#[derive(Debug, Clone)]
enum CompanionEvent {
    Movement {
        scene: i64,
        instance_id: i64,
        pos: [f32; 3],
        message: Box<MovementChangeNtf>,
    },
    Attack {
        uid: u64,
        scene: i64,
        instance_id: i64,
        pos: [f32; 3],
        target: i64,
        target_pos: [f32; 3],
        face: f32,
        skill: CompanionSkill,
        session_id: i64,
    },
}

fn companion_entity(unit: &CompanionUnit, now: u64) -> EntityBase {
    let actor = scripted::SceneActorInstance {
        uid: unit.uid,
        id: unit.id(),
        kind: scripted::ActorKind::Monster,
        buffs: Vec::new(),
        offset: [0.0, 0.0],
    };
    let profile = scripted::ActorEntityProfile {
        name: String::new(),
        camp: unit.kit.template.camp,
        element_type: unit.kit.template.element,
        level: unit.kit.template.level,
        max_hp: unit.kit.template.max_hp,
        hp: unit.hp,
        max_sp: unit.kit.template.max_sp,
        speed_cm: unit.kit.speed_cm,
    };
    let mut entity = scripted::actor_entity_snapshot(
        &actor,
        scripted::ActorPlacement {
            pos: unit.pos,
            face: unit.face,
        },
        &profile,
        &[],
        unit.born_time_ms,
        now,
    );
    entity.state = if unit.dead {
        EntityState::Dead as i32
    } else {
        EntityState::Alive as i32
    };
    entity
}

fn companion_candidate(unit: &CompanionUnit) -> aoi::Candidate {
    aoi::Candidate {
        entity: aoi::Entity::Monster(unit.uid as i64),
        pos: unit.pos,
    }
}

fn companion_stop(unit: &mut CompanionUnit, now: u64) -> Option<CompanionEvent> {
    if !unit.moving {
        return None;
    }
    unit.moving = false;
    Some(CompanionEvent::Movement {
        scene: unit.scene,
        instance_id: unit.instance_id,
        pos: unit.pos,
        message: Box::new(MovementChangeNtf {
            uid: unit.uid as i64,
            trans_type: MovementTransitionType::MoveTransNormal as i32,
            movement_info: Some(MovementInfo {
                pos: Some(Vec3 {
                    x: unit.pos[0],
                    y: unit.pos[1],
                    z: unit.pos[2],
                }),
                server_time: now as i64,
                face: unit.face,
                move_type: MovementType::MoveTypeNone as i32,
                ..Default::default()
            }),
            ..Default::default()
        }),
    })
}

fn walk_companion(
    unit: &mut CompanionUnit,
    x: f32,
    z: f32,
    metres: f32,
    now: u64,
) -> Option<CompanionEvent> {
    let distance = distance_xz(unit.pos, [x, unit.pos[1], z]);
    let delta = now.saturating_sub(unit.last_tick_ms).min(MAX_TICK_MS) as f32 / 1000.0;
    let step = metres.min(unit.kit.speed_cm.max(0) as f32 / 100.0 * delta);
    if step <= 0.0 || distance <= 0.0 {
        return companion_stop(unit, now);
    }
    let next = [
        unit.pos[0] + (x - unit.pos[0]) / distance * step,
        unit.pos[1],
        unit.pos[2] + (z - unit.pos[2]) / distance * step,
    ];
    if !next.iter().all(|value| value.is_finite())
        || distance_xz(next, unit.home) > unit.kit.chase_distance
    {
        return companion_stop(unit, now);
    }
    unit.face = facing_angle(unit.pos[0], unit.pos[2], x, z);
    unit.pos = next;
    unit.moving = true;
    if now < unit.next_walk_ms {
        return None;
    }
    unit.next_walk_ms = now.saturating_add(WALK_RESEND_MS);
    Some(CompanionEvent::Movement {
        scene: unit.scene,
        instance_id: unit.instance_id,
        pos: unit.pos,
        message: Box::new(MovementChangeNtf {
            uid: unit.uid as i64,
            trans_type: MovementTransitionType::MoveTransNormal as i32,
            movement_info: Some(MovementInfo {
                pos: Some(Vec3 {
                    x: unit.pos[0],
                    y: unit.pos[1],
                    z: unit.pos[2],
                }),
                server_time: now as i64,
                face: unit.face,
                move_type: MovementType::MoveTypeWalk as i32,
                move_duration: WALK_RESEND_MS as i32,
                movement_walk: Some(MovementWalk {
                    dir: unit.face,
                    speed: unit.kit.speed_cm.max(0) as f32 / 100.0,
                    end_height: unit.pos[1],
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        }),
    })
}

fn nearest_monster(unit: &CompanionUnit, targets: &[(i64, [f32; 3])]) -> Option<i64> {
    let mut nearest = None;
    let mut best = unit.kit.view_range;
    for &(uid, pos) in targets {
        let distance = distance_xz(unit.pos, pos);
        if distance <= best
            && nearest.is_none_or(|held| distance < best || distance == best && uid < held)
        {
            nearest = Some(uid);
            best = distance;
        }
    }
    nearest
}

fn tick_companion(
    unit: &mut CompanionUnit,
    targets: &[(i64, [f32; 3])],
    now: u64,
    next_cast_serial: &mut i64,
) -> Vec<CompanionEvent> {
    if !unit.alive() || now < unit.next_attack_ms {
        unit.last_tick_ms = now;
        return Vec::new();
    }
    let mut out = Vec::new();
    if unit
        .target
        .is_none_or(|target| !targets.iter().any(|(uid, _)| *uid == target))
        || now >= unit.next_search_ms
    {
        unit.next_search_ms = now.saturating_add(unit.kit.search_ms);
        unit.target = nearest_monster(unit, targets);
    }
    let Some(target_id) = unit.target else {
        let distance = distance_xz(unit.pos, unit.home);
        if let Some(event) = walk_companion(
            unit,
            unit.home[0],
            unit.home[2],
            distance - HOME_METRES,
            now,
        ) {
            out.push(event);
        }
        unit.last_tick_ms = now;
        return out;
    };
    let Some(&(_, target_pos)) = targets.iter().find(|(uid, _)| *uid == target_id) else {
        unit.target = None;
        unit.last_tick_ms = now;
        return out;
    };
    let distance = distance_xz(unit.pos, target_pos);
    let skill = unit.kit.skills.iter().copied().find(|skill| {
        now >= unit.ready_ms.get(&skill.id).copied().unwrap_or(0) && distance <= skill.range
    });
    if let Some(skill) = skill {
        if let Some(event) = companion_stop(unit, now) {
            out.push(event);
        }
        unit.ready_ms
            .insert(skill.id, now.saturating_add(skill.cooldown_ms));
        unit.next_attack_ms = now.saturating_add(skill.action_ms.max(unit.kit.attack_tick_ms));
        unit.face = facing_angle(unit.pos[0], unit.pos[2], target_pos[0], target_pos[2]);
        *next_cast_serial = next_cast_serial.saturating_add(1);
        let session_id = *next_cast_serial;
        let hit_ms = ((skill.action_ms as f64) * 0.4).round().max(1.0) as u64;
        unit.pending_hits.push(PendingCompanionHit {
            target: target_id,
            skill,
            session_id,
            at_ms: now.saturating_add(hit_ms),
        });
        out.push(CompanionEvent::Attack {
            uid: unit.uid,
            scene: unit.scene,
            instance_id: unit.instance_id,
            pos: unit.pos,
            target: target_id,
            target_pos,
            face: unit.face,
            skill,
            session_id,
        });
    } else {
        let reach = unit
            .kit
            .skills
            .iter()
            .filter(|skill| now >= unit.ready_ms.get(&skill.id).copied().unwrap_or(0))
            .map(|skill| skill.range)
            .fold(0.0_f32, f32::max);
        if reach <= 0.0 {
            if let Some(event) = companion_stop(unit, now) {
                out.push(event);
            }
        } else if let Some(event) = walk_companion(
            unit,
            target_pos[0],
            target_pos[2],
            distance - reach * APPROACH_SHARE,
            now,
        ) {
            out.push(event);
        }
    }
    unit.last_tick_ms = now;
    out
}

/// Upstream `CompanionCreditAmong`: first living participant, else first.
pub(super) fn select_companion_credit(
    participants: impl IntoIterator<Item = (i64, bool)>,
) -> Option<i64> {
    let mut participants = participants.into_iter().collect::<Vec<_>>();
    participants.sort_by_key(|(role, _)| *role);
    participants
        .iter()
        .find(|participant| !participant.1)
        .or_else(|| participants.first())
        .map(|(role, _)| *role)
}

impl LoopState {
    pub(super) fn sync_scripted_companions(
        &mut self,
        instance_id: i64,
        scene: i64,
        wanted: &[scripted::SceneActor],
    ) -> bool {
        let data = self.world_data.data().clone();
        let map = self.world_data.map(scene);
        let Some(spawns) = wanted
            .iter()
            .map(|spec| companion_spawn(data.as_ref(), &map, spec))
            .collect::<Option<Vec<_>>>()
        else {
            return false;
        };
        let Some(sync) =
            self.scripted_companions
                .sync(instance_id, scene, &spawns, crate::now_ms())
        else {
            return false;
        };
        for unit in sync.removed {
            self.send_companion_leave(&unit);
        }
        for unit in sync.added {
            self.send_companion_enter(&unit);
        }
        true
    }

    fn send_companion_enter(&mut self, unit: &CompanionUnit) {
        self.send_actor_aoi_enter(
            unit.scene,
            unit.instance_id,
            unit.pos,
            companion_entity(unit, crate::now_ms()),
            Some(aoi::Entity::Monster(unit.uid as i64)),
        );
    }

    fn send_companion_leave(&mut self, unit: &CompanionUnit) {
        let entity = aoi::Entity::Monster(unit.uid as i64);
        let tracked: Vec<u64> = self
            .aoi
            .iter()
            .filter(|(_, visible)| visible.contains(&entity))
            .map(|(session_id, _)| *session_id)
            .collect();
        for visible in self.aoi.values_mut() {
            visible.remove(&entity);
        }
        let mut viewers =
            self.actor_viewers(unit.scene, unit.instance_id, unit.pos, aoi::LEAVE_RADIUS);
        for session_id in tracked {
            let eligible = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .is_some_and(|role| {
                    !role.scene_loading
                        && role.scene == unit.scene
                        && role.instance_id == unit.instance_id
                });
            if eligible && !viewers.contains(&session_id) {
                viewers.push(session_id);
            }
        }
        let leave = scripted::actor_aoi_leave_data(vec![unit.uid]);
        for session_id in viewers {
            self.send_game(session_id, msg_id::SYNC_AOI_VIEW, &leave);
        }
    }

    pub(super) fn scripted_companion_candidates(
        &self,
        scene: i64,
        instance_id: i64,
    ) -> Vec<aoi::Candidate> {
        self.scripted_companions
            .units(instance_id)
            .filter(|unit| unit.scene == scene)
            .map(companion_candidate)
            .collect()
    }

    pub(super) fn scripted_companion_entity(
        &self,
        scene: i64,
        instance_id: i64,
        entity: aoi::Entity,
        now: u64,
    ) -> Option<EntityBase> {
        let aoi::Entity::Monster(uid) = entity else {
            return None;
        };
        let uid = u64::try_from(uid).ok()?;
        self.scripted_companions
            .get(uid)
            .filter(|unit| unit.scene == scene && unit.instance_id == instance_id)
            .map(|unit| companion_entity(unit, now))
    }

    pub(super) fn tick_scripted_companions(&mut self, now: u64) {
        let mut targets: HashMap<i64, Vec<(i64, [f32; 3])>> = HashMap::new();
        for unit in self
            .monsters
            .values()
            .filter(|unit| unit.life == MonsterLife::Alive)
        {
            targets
                .entry(unit.instance_id)
                .or_default()
                .push((unit.uid, unit.pos));
        }
        for list in targets.values_mut() {
            list.sort_by_key(|(uid, _)| *uid);
        }
        let mut runtime = std::mem::take(&mut self.scripted_companions);
        let mut events = Vec::new();
        let mut next_cast_serial = self.cast_serial;
        let mut instance_ids = runtime.instances.keys().copied().collect::<Vec<_>>();
        instance_ids.sort_unstable();
        for instance_id in instance_ids {
            let state = runtime
                .instances
                .get_mut(&instance_id)
                .expect("instance id collected");
            let empty = Vec::new();
            let instance_targets = targets.get(&instance_id).unwrap_or(&empty);
            for unit in &mut state.units {
                events.extend(tick_companion(
                    unit,
                    instance_targets,
                    now,
                    &mut next_cast_serial,
                ));
            }
        }
        self.cast_serial = next_cast_serial;
        self.scripted_companions = runtime;
        for event in events {
            match event {
                CompanionEvent::Movement {
                    scene,
                    instance_id,
                    pos,
                    message,
                    ..
                } => {
                    let uid = message.uid;
                    self.broadcast_entity_at_instance(
                        scene,
                        instance_id,
                        aoi::Entity::Monster(uid),
                        pos,
                        0,
                        msg_id::MOVEMENT_CHANGE,
                        message.as_ref(),
                    );
                }
                CompanionEvent::Attack {
                    uid,
                    scene,
                    instance_id,
                    pos,
                    target,
                    target_pos,
                    face,
                    skill,
                    session_id,
                } => {
                    let info = UseInSkillInfo {
                        src_id: uid as i64,
                        skill_id: skill.id,
                        target_id: target,
                        target_pos: Some(Vec3 {
                            x: target_pos[0],
                            y: target_pos[1],
                            z: target_pos[2],
                        }),
                        face,
                        session_id,
                        skill_ms: skill.action_ms as i32,
                        start_time: now as i64,
                        ..Default::default()
                    };
                    self.broadcast_entity_at_instance(
                        scene,
                        instance_id,
                        aoi::Entity::Monster(uid as i64),
                        pos,
                        0,
                        msg_id::USE_IN_SKILL,
                        &info,
                    );
                }
            }
        }
        for due in self.scripted_companions.take_due_hits(now) {
            self.resolve_companion_hit(due, now);
        }
        for unit in self.scripted_companions.take_expired_corpses(now) {
            self.send_companion_leave(&unit);
        }
    }

    pub(super) fn companion_credit(&self, instance_id: i64) -> Option<i64> {
        let script = self.instance_scripts.get(&instance_id)?;
        if self.completed_instances.contains(&instance_id) {
            return None;
        }
        let participants = self.sessions.iter().filter_map(|(session_id, session)| {
            if !self.live_transports.contains(session_id) || session.self_pending {
                return None;
            }
            let role = session.role.as_ref()?;
            (role.instance_id == instance_id
                && role.scene == script.scene.id
                && !role.scene_loading)
                .then_some((role.row.id, role.dead))
        });
        select_companion_credit(participants)
    }

    fn resolve_companion_hit(&mut self, due: DueCompanionHit, now: u64) {
        let Some(companion) = self.scripted_companions.get(due.companion_uid).cloned() else {
            return;
        };
        if !companion.alive() || companion.instance_id != due.instance_id {
            return;
        }
        let Some(skill) = companion.skill(due.hit.skill.id) else {
            return;
        };
        let Some(monster) = self.monsters.get(&due.hit.target).cloned() else {
            return;
        };
        if monster.life != MonsterLife::Alive
            || monster.scene != companion.scene
            || monster.instance_id != companion.instance_id
            || distance_xz(companion.pos, monster.pos) > skill.range + 2.0
        {
            return;
        }
        let Some(credit) = self.companion_credit(companion.instance_id) else {
            return;
        };
        let Some(session_id) = self.role_owner.get(&credit).copied() else {
            return;
        };
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return;
        };
        let data = self.world_data.data().clone();
        let Some(row) = data.row("SkillConfig", i64::from(skill.id)).cloned() else {
            return;
        };
        let branch = damage_branch(&row, Some(&monster.template), false, false);
        let hit_skill = HitSkill::from_row(
            &row,
            companion.kit.template.element,
            branch,
            &HashMap::new(),
        );
        let defender = DefenderStats {
            def: monster.combat.def,
            mdef: monster.combat.mdef,
            flee: monster.combat.flee,
            res_cri: monster.combat.res_cri,
            attributes: Default::default(),
            race: monster.template.race,
            element: monster.template.element,
            size: monster.template.size,
            kind: if monster.template.max_hp >= 100_000 {
                UnitKind::Boss
            } else {
                UnitKind::Normal
            },
        };
        let correction = element_factor(data.as_ref(), hit_skill.element, monster.template.element);
        let (damage, result) = monster_combat_hit_damage(
            &MonsterCombat::from_template(&companion.kit.template),
            &companion.kit.template,
            Some(hit_skill),
            &defender,
            HitRolls::roll(),
            correction,
        );
        let damage = self.guild_challenge_damage(companion.instance_id, monster.uid, damage);
        let hp = (monster.hp - damage).max(0);
        let hit = SkillHitInfo {
            src_id: companion.uid as i64,
            skill_id: skill.id,
            show_point: 1000002,
            session_id: due.hit.session_id,
            src_element: companion.kit.template.element,
            dsts: vec![DamageInfo {
                dst_id: monster.uid,
                damage,
                hit_result: result as i32,
                dst_element: monster.template.element,
                is_dead: hp == 0,
                ..Default::default()
            }],
            ..Default::default()
        };
        self.broadcast_companion_hit(&companion, &monster, &hit);
        if damage > 0 {
            self.record_territory_stat(companion.instance_id, credit, 0, damage);
        }
        if hp == 0 {
            if !self.guild_challenge_whale_back_script_spawned(companion.instance_id, monster.uid)
                && !self.melody_script_unit(companion.instance_id, monster.uid)
                && !self.guild_challenge_chaos_script_unit(companion.instance_id, monster.uid)
            {
                self.pending_kill_rewards.push(PendingKill {
                    role: credit,
                    monster_uid: monster.uid,
                    npc_id: monster.template.npc_id,
                    monster_level: monster.template.level,
                    scene_entry: role.row.scene_entry,
                    mvp: self.monsters.get(&monster.uid).and_then(|unit| unit.mvp),
                });
            }
            self.kill_monster(monster.uid, now);
            return;
        }
        if let Some(unit) = self.monsters.get_mut(&monster.uid) {
            unit.hp = hp;
        }
        self.broadcast_monster(
            companion.scene,
            monster.uid,
            0,
            msg_id::AOI_ATTR_CHANGE,
            &monster_hp_change(monster.uid, hp),
        );
        self.engage_companion(monster.uid, companion.uid, now);
        if damage > 0 {
            self.break_monster_hit_controls(monster.uid);
        }
        self.guild_challenge_damage_committed(companion.instance_id);
    }

    pub(super) fn engage_companion(&mut self, monster_uid: i64, companion_uid: u64, now: u64) {
        let Some(companion) = self.scripted_companions.get(companion_uid) else {
            return;
        };
        if !companion.alive() {
            return;
        }
        let Some(unit) = self.monsters.get_mut(&monster_uid) else {
            return;
        };
        if unit.life != MonsterLife::Alive
            || unit.scene != companion.scene
            || unit.instance_id != companion.instance_id
        {
            return;
        }
        if unit.companion_target.is_some_and(|held| {
            self.scripted_companions
                .get(held)
                .is_some_and(|held| held.alive())
        }) {
            return;
        }
        if unit.target.is_none() {
            unit.next_swing_ms = now.saturating_add(FIRST_SWING_DELAY_MS);
        }
        unit.companion_target = Some(companion_uid);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn damage_companion(
        &mut self,
        monster_uid: i64,
        companion_uid: u64,
        skill_id: i32,
        session_id: i64,
        show_point: i32,
        damages: bool,
        now: u64,
    ) {
        let Some(companion) = self.scripted_companions.get(companion_uid).cloned() else {
            return;
        };
        let Some(monster) = self.monsters.get(&monster_uid).cloned() else {
            return;
        };
        if !companion.alive()
            || monster.life != MonsterLife::Alive
            || monster.scene != companion.scene
            || monster.instance_id != companion.instance_id
        {
            return;
        }
        let data = self.world_data.data().clone();
        let row = data.row("SkillConfig", i64::from(skill_id)).cloned();
        let skill = row
            .as_ref()
            .map(|row| HitSkill::from_row(row, monster.template.element, 0, &HashMap::new()));
        let defender = DefenderStats {
            def: companion.kit.template.def,
            mdef: companion.kit.template.mdef,
            flee: companion.kit.template.flee,
            res_cri: companion.kit.template.res_cri,
            attributes: Default::default(),
            race: companion.kit.template.race,
            element: companion.kit.template.element,
            size: companion.kit.template.size,
            kind: UnitKind::Normal,
        };
        let correction = skill.map_or(0.0, |skill| {
            element_factor(data.as_ref(), skill.element, companion.kit.template.element)
        });
        let (damage, result) = if damages {
            if row.is_some() {
                monster_combat_hit_damage(
                    &monster.combat,
                    &monster.template,
                    skill,
                    &defender,
                    HitRolls::roll(),
                    correction,
                )
            } else {
                (monster.combat.atk.max(1), DamageHitResult::Normal)
            }
        } else {
            (0, DamageHitResult::Normal)
        };
        let hp = (companion.hp - damage).max(0);
        let hit = SkillHitInfo {
            src_id: monster.uid,
            skill_id,
            show_point,
            session_id,
            src_element: monster.template.element,
            dsts: vec![DamageInfo {
                dst_id: companion.uid as i64,
                damage,
                hit_result: result as i32,
                dst_element: companion.kit.template.element,
                is_dead: hp == 0,
                ..Default::default()
            }],
            ..Default::default()
        };
        self.broadcast_companion_hit(&companion, &monster, &hit);
        if let Some(unit) = self.scripted_companions.get_mut(companion.uid) {
            unit.hp = hp;
        }
        self.broadcast_entity_at_instance(
            companion.scene,
            companion.instance_id,
            aoi::Entity::Monster(companion.uid as i64),
            companion.pos,
            0,
            msg_id::AOI_ATTR_CHANGE,
            &AoiAttrChange {
                entity_uuid: companion.uid,
                property: vec![AoIProperty {
                    idx: 2000,
                    data: hp,
                    ..Default::default()
                }],
                ..Default::default()
            },
        );
        if hp > 0 {
            return;
        }
        if let Some(unit) = self.scripted_companions.get(companion.uid) {
            if unit.moving {
                let stop = MovementChangeNtf {
                    uid: companion.uid as i64,
                    trans_type: MovementTransitionType::MoveTransNormal as i32,
                    movement_info: Some(MovementInfo {
                        pos: Some(Vec3 {
                            x: companion.pos[0],
                            y: companion.pos[1],
                            z: companion.pos[2],
                        }),
                        server_time: now as i64,
                        face: companion.face,
                        move_type: MovementType::MoveTypeNone as i32,
                        ..Default::default()
                    }),
                    ..Default::default()
                };
                self.broadcast_entity_at_instance(
                    companion.scene,
                    companion.instance_id,
                    aoi::Entity::Monster(companion.uid as i64),
                    companion.pos,
                    0,
                    msg_id::MOVEMENT_CHANGE,
                    &stop,
                );
            }
        }
        self.scripted_companions.mark_fallen(companion.uid, now);
        self.broadcast_entity_at_instance(
            companion.scene,
            companion.instance_id,
            aoi::Entity::Monster(companion.uid as i64),
            companion.pos,
            0,
            msg_id::ENTITY_BASE_CHANGE,
            &monster_state_change(companion.uid as i64, &companion.kit.template, true),
        );
        for unit in self.monsters.values_mut() {
            if unit.companion_target == Some(companion.uid) {
                unit.companion_target = None;
            }
        }
    }

    fn broadcast_companion_hit(
        &self,
        companion: &CompanionUnit,
        monster: &super::MonsterUnit,
        hit: &SkillHitInfo,
    ) {
        let mut viewers = self.actor_viewers(
            companion.scene,
            companion.instance_id,
            companion.pos,
            aoi::LEAVE_RADIUS,
        );
        for session_id in self.actor_viewers(
            companion.scene,
            companion.instance_id,
            monster.pos,
            aoi::LEAVE_RADIUS,
        ) {
            if !viewers.contains(&session_id) {
                viewers.push(session_id);
            }
        }
        for session_id in viewers {
            self.send_game(session_id, msg_id::SKILL_HIT, hit);
        }
    }

    pub(super) fn clear_scripted_companions_for_instance(&mut self, instance_id: i64) {
        let removed = self.scripted_companions.clear_instance(instance_id);
        let uids: HashSet<_> = removed.iter().map(|unit| unit.uid).collect();
        for unit in self.monsters.values_mut() {
            if unit
                .companion_target
                .is_some_and(|target| uids.contains(&target))
            {
                unit.companion_target = None;
            }
        }
        for unit in removed {
            self.send_companion_leave(&unit);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use prost::Message;
    use serde_json::json;
    use tokio::sync::mpsc;

    use super::*;
    use crate::tests::{chat_outputs, dungeon_progress_state, TestRoot};
    use crate::{InstanceScript, WalkCheck};

    const INSTANCE: i64 = 9007;
    const SCENE: i64 = 20222;
    const COMPANION: i32 = 5300086;
    const HOSTILE: i32 = 5300080;
    const MONSTER: i32 = 5300003;

    fn write_json(root: &std::path::Path, name: &str, value: serde_json::Value) {
        std::fs::write(
            root.join("data/config").join(name),
            serde_json::to_vec(&value).unwrap(),
        )
        .unwrap();
    }

    async fn companion_state() -> (LoopState, mpsc::Receiver<ro3_net::Outbound>, TestRoot) {
        let (mut state, mut rx, cleanup) = dungeon_progress_state().await;
        let root = cleanup.0.clone();
        write_json(
            &root,
            "NPCConfig.json",
            json!({
                "7010001": {"_iID":7010001,"_iNPCType":2,"_kName":[1],"_iCamp":1,"_iInteractID":[8,9]},
                "150003": {"_iID":150003,"_iNPCType":1,"_iLevel":1,"_iAttribute":9002,"_iAI":20000001,"_iCamp":2,"_iElement":3,"_iRace":1,"_iSize":1,"_iDrop":900},
                "5300003": {"_iID":5300003,"_iNPCType":1,"_iLevel":40,"_iAttribute":9002,"_iAI":20000001,"_iCamp":2,"_iElement":3,"_iRace":1,"_iSize":1,"_kSkills":[600101]},
                "5300086": {"_iID":5300086,"_iNPCType":1,"_iLevel":20,"_iAttribute":9002,"_iAI":5300007,"_iCamp":1,"_iElement":3,"_iRace":1,"_iSize":1,"_iSpeed":300,"_iBodyRemainTime":500,"_kSkills":[5353901,5353601]},
                "5300080": {"_iID":5300080,"_iNPCType":1,"_iLevel":20,"_iAttribute":9002,"_iAI":5300007,"_iCamp":3,"_iElement":3,"_iRace":1,"_iSize":1,"_iSpeed":300,"_kSkills":[5353901,5353601]}
            }),
        );
        write_json(
            &root,
            "AIConfig.json",
            json!({
                "20000001": {"_iID":20000001,"_iRoamDis":0,"_iRoamTime":2000,"_iViewRange":800,"_iChaseDistance":1800},
                "5300007": {"_iID":5300007,"_iSearchTime":100,"_iAttackTickTime":1000,"_iViewRange":10000,"_iChaseDistance":5000,"_iStayInPlace":1}
            }),
        );
        write_json(
            &root,
            "SkillConfig.json",
            json!({
                "600101": {"_iID":600101,"_iBasicType":1,"_iIsNormalAtk":1,"_iDmgType":1,"_iRangeType":1,"_iRelease":1,"_iDistanceMax":300,"_iSkillID":600101,"_iActionTime":500,"_iCD":1500,"_kDamageParam1":[100]},
                "5353901": {"_iID":5353901,"_iBasicType":1,"_iDmgType":1,"_iRangeType":1,"_iRelease":1,"_iDistanceMax":600,"_iSkillID":5353901,"_iActionTime":500,"_iCD":15000,"_iSkillHit":10000,"_kDamageParam1":[10000]},
                "5353601": {"_iID":5353601,"_iBasicType":1,"_iDmgType":1,"_iRangeType":1,"_iRelease":1,"_iDistanceMax":400,"_iSkillID":5353601,"_iActionTime":500,"_iCD":2000,"_iSkillHit":10000,"_kDamageParam1":[10000]}
            }),
        );
        write_json(
            &root,
            "DungeonQuestConfig.json",
            json!({"1":{"_iID":1,"_iDungeonID":SCENE,"_iQuestID":1}}),
        );
        let map_path = root.join("data/sceneeditor/map_b.json");
        let mut map: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&map_path).unwrap()).unwrap();
        map["m_kAllPoints"]["2"] = json!({
            "position": {"x":412.0,"y":0.0,"z":505.0},
            "direction": 0.0
        });
        std::fs::write(map_path, serde_json::to_vec(&map).unwrap()).unwrap();
        state.world_data = Arc::new(crate::WorldData::new(Arc::new(ro3_data::GameData::load(
            root.join("data"),
        ))));
        state.monster_templates.clear();
        state.config.walk_check = WalkCheck::Enforce;
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        {
            let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
            role.scene = SCENE;
            role.row.scene_entry = SCENE;
            role.instance_id = INSTANCE;
            role.pos = [405.0, 0.0, 505.0];
            role.scene_loading = false;
            role.dead = false;
        }
        state.role_owner.insert(role_id, 1);
        state.live_transports.insert(1);
        state.join_scene(1);
        let _ = chat_outputs(&mut rx);
        (state, rx, cleanup)
    }

    fn companion_spec() -> scripted::SceneActor {
        scripted::SceneActor {
            npc: COMPANION,
            point: 1,
            buffs: Vec::new(),
            offset: [0.0, 0.0],
            companion: true,
        }
    }

    fn install_step(state: &mut LoopState) {
        let step = scripted::ScriptedStep {
            quest: 1,
            stage: "companions".into(),
            story: 0,
            complete: Vec::new(),
            ignore: Vec::new(),
            actors: Vec::new(),
            companions: vec![companion_spec()],
            teleport_after: 0,
            fight: vec![scripted::FightSpawn {
                npc: MONSTER,
                point: 2,
                route: None,
            }],
            mechanics: scripted::StepMechanics::default(),
            all: false,
            hold_after_ms: 0,
        };
        let scene = scripted::ScriptedScene {
            id: SCENE,
            name: "companion-test".into(),
            steps: vec![step],
            continues_to: 0,
        };
        assert!(state.validate_scripted_scene(&scene));
        state.instance_scripts.insert(
            INSTANCE,
            InstanceScript {
                scene,
                step: 0,
                seen: HashSet::new(),
                hold_until: None,
                step_generation: 0,
                step_started: false,
                actors: scripted::SceneActors::new(),
            },
        );
        state.start_script_step(INSTANCE);
        assert!(state.instance_scripts[&INSTANCE].step_started);
    }

    #[tokio::test]
    async fn companion_kit_and_credit_follow_upstream_rules() {
        let (state, _rx, _cleanup) = companion_state().await;
        let data = state.world_data.data();
        let kit = CompanionKit::build(data, COMPANION).unwrap();
        assert_eq!(kit.template.camp, 1);
        assert_eq!(kit.speed_cm, 300);
        assert_eq!(kit.search_ms, 100);
        assert_eq!(kit.attack_tick_ms, 1000);
        assert_eq!(kit.view_range, 100.0);
        assert_eq!(kit.skills[0].id, 5353901);
        assert_eq!(kit.skills[0].cooldown_ms, 15_000);
        assert_eq!(kit.skills[0].range, 6.0);
        assert!(CompanionKit::build(data, HOSTILE).is_none());
        assert!(CompanionKit::build(data, MONSTER).is_none());

        assert_eq!(select_companion_credit([(2, false), (1, true)]), Some(2));
        assert_eq!(select_companion_credit([(2, true), (1, true)]), Some(1));
        assert_eq!(select_companion_credit(Vec::<(i64, bool)>::new()), None);
    }

    #[tokio::test]
    async fn companion_fights_beside_participant_and_credits_the_kill() {
        let (mut state, mut rx, _cleanup) = companion_state().await;
        install_step(&mut state);
        let companion = state
            .scripted_companions
            .units(INSTANCE)
            .next()
            .unwrap()
            .clone();
        let monster = state
            .monsters
            .values()
            .find(|unit| unit.instance_id == INSTANCE)
            .unwrap()
            .clone();
        assert!(companion.uid >= COMPANION_UID_BASE);
        assert!(!state.instance_monsters[&INSTANCE].contains(&(companion.uid as i64)));
        assert!(state.aoi[&1].contains(&aoi::Entity::Monster(companion.uid as i64)));

        let rejected = crate::CastSkillReq {
            skill_id: 600101,
            target_id: companion.uid as i64,
            ..Default::default()
        };
        state.cast_skill(1, &rejected.encode_to_vec());
        let frames = chat_outputs(&mut rx);
        let response = frames
            .iter()
            .find(|(id, _)| *id == msg_id::USE_SKILL)
            .map(|(_, body)| crate::CastSkillRsp::decode(body.as_slice()).unwrap())
            .unwrap();
        assert_ne!(response.result, 0);

        state.monsters.get_mut(&monster.uid).unwrap().hp = 1;
        let start = crate::now_ms();
        for elapsed in (50..=2_000).step_by(50) {
            state.tick_scripted_companions(start + elapsed);
            if state
                .monsters
                .get(&monster.uid)
                .is_none_or(|unit| unit.life != MonsterLife::Alive)
            {
                break;
            }
        }
        assert!(matches!(
            state.monsters[&monster.uid].life,
            MonsterLife::Dead { .. }
        ));
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        assert!(state
            .pending_kill_rewards
            .iter()
            .any(|kill| kill.role == role_id && kill.monster_uid == monster.uid));
        assert!(state.pending_dungeon_completions.contains(&INSTANCE));
        assert!(state.scripted_companions.units(INSTANCE).next().is_none());

        let frames = chat_outputs(&mut rx);
        assert!(frames.iter().any(|(id, body)| {
            *id == msg_id::USE_IN_SKILL
                && UseInSkillInfo::decode(body.as_slice())
                    .map(|info| {
                        info.src_id == companion.uid as i64 && info.target_id == monster.uid
                    })
                    .unwrap_or(false)
        }));
        assert!(frames.iter().any(|(id, body)| {
            *id == msg_id::SKILL_HIT
                && SkillHitInfo::decode(body.as_slice())
                    .map(|hit| {
                        hit.src_id == companion.uid as i64
                            && hit
                                .dsts
                                .iter()
                                .any(|dst| dst.dst_id == monster.uid && dst.is_dead)
                    })
                    .unwrap_or(false)
        }));
    }

    #[tokio::test]
    async fn monster_answers_companion_and_a_fallen_companion_stays_down() {
        let (mut state, _rx, _cleanup) = companion_state().await;
        install_step(&mut state);
        let companion = state
            .scripted_companions
            .units(INSTANCE)
            .next()
            .unwrap()
            .clone();
        let monster = state
            .monsters
            .values()
            .find(|unit| unit.instance_id == INSTANCE)
            .unwrap()
            .clone();
        state
            .scripted_companions
            .get_mut(companion.uid)
            .unwrap()
            .next_attack_ms = u64::MAX;
        {
            let unit = state.monsters.get_mut(&monster.uid).unwrap();
            unit.pos = companion.pos;
            unit.home = companion.pos;
            unit.target = None;
            unit.next_swing_ms = 0;
        }
        state.engage_companion(monster.uid, companion.uid, crate::now_ms());
        state.monsters.get_mut(&monster.uid).unwrap().next_swing_ms = 0;
        state.tick_monsters().await;
        assert!(state.monsters[&monster.uid]
            .pending_hits
            .iter()
            .any(|hit| hit.target == companion.uid as i64));

        state.scripted_companions.get_mut(companion.uid).unwrap().hp = 1;
        state.damage_companion(
            monster.uid,
            companion.uid,
            600101,
            77,
            1000002,
            true,
            crate::now_ms(),
        );
        assert!(state.scripted_companions.get(companion.uid).unwrap().dead);
        assert!(state.monsters[&monster.uid].companion_target.is_none());
        assert!(state.sync_scripted_companions(INSTANCE, SCENE, &[companion_spec()]));
        assert_eq!(state.scripted_companions.units(INSTANCE).count(), 1);
        state.tick_scripted_companions(crate::now_ms() + 501);
        assert!(state.scripted_companions.units(INSTANCE).next().is_none());
        assert!(state.sync_scripted_companions(INSTANCE, SCENE, &[companion_spec()]));
        assert!(state.scripted_companions.units(INSTANCE).next().is_none());
    }

    #[tokio::test]
    async fn companion_validation_rejects_buffs_and_hostile_rows() {
        let (state, _rx, cleanup) = companion_state().await;
        let data = state.world_data.data();
        let map = state.world_data.map(SCENE);
        assert!(companion_spawn(data, &map, &companion_spec()).is_some());
        let mut hostile = companion_spec();
        hostile.npc = HOSTILE;
        assert!(companion_spawn(data, &map, &hostile).is_none());
        let mut buffed = companion_spec();
        buffed.buffs.push(1);
        assert!(companion_spawn(data, &map, &buffed).is_none());
        let _ = cleanup;
    }

    #[tokio::test]
    async fn companion_waits_on_cooldown_and_returns_home_without_a_target() {
        let (mut state, _rx, _cleanup) = companion_state().await;
        install_step(&mut state);
        let companion = state
            .scripted_companions
            .units(INSTANCE)
            .next()
            .unwrap()
            .clone();
        let monster = state
            .monsters
            .values()
            .find(|unit| unit.instance_id == INSTANCE)
            .unwrap()
            .clone();
        let now = crate::now_ms();
        {
            let unit = state.scripted_companions.get_mut(companion.uid).unwrap();
            unit.target = Some(monster.uid);
            unit.moving = true;
            unit.next_search_ms = u64::MAX;
            for skill in &unit.kit.skills {
                unit.ready_ms.insert(skill.id, u64::MAX);
            }
            let events = tick_companion(
                unit,
                &[(monster.uid, monster.pos)],
                now,
                &mut state.cast_serial,
            );
            assert_eq!(unit.pos, companion.pos);
            assert!(!unit.moving);
            assert!(events.iter().any(|event| matches!(
                event,
                CompanionEvent::Movement { message, .. }
                    if message.movement_info.as_ref().is_some_and(|info| {
                        info.move_type == MovementType::MoveTypeNone as i32
                    })
            )));
        }
        {
            let unit = state.scripted_companions.get_mut(companion.uid).unwrap();
            unit.target = None;
            unit.ready_ms.clear();
            unit.pos = [410.0, 0.0, 505.0];
            unit.last_tick_ms = now;
            for elapsed in (50..=2_000).step_by(50) {
                let _ = tick_companion(unit, &[], now + elapsed, &mut state.cast_serial);
            }
            assert!(distance_xz(unit.pos, unit.home) <= HOME_METRES);
        }
    }

    #[tokio::test]
    async fn aggressive_monster_prefers_players_and_immobile_monster_drops_unreachable_companion() {
        let (mut state, _rx, _cleanup) = companion_state().await;
        install_step(&mut state);
        let companion = state
            .scripted_companions
            .units(INSTANCE)
            .next()
            .unwrap()
            .clone();
        let monster = state
            .monsters
            .values()
            .find(|unit| unit.instance_id == INSTANCE)
            .unwrap()
            .clone();
        state
            .scripted_companions
            .get_mut(companion.uid)
            .unwrap()
            .next_attack_ms = u64::MAX;
        {
            let unit = state.monsters.get_mut(&monster.uid).unwrap();
            unit.pos = companion.pos;
            unit.home = companion.pos;
            unit.target = None;
            unit.template.aggressive = true;
            unit.template.view_range = 6.0;
        }
        state.engage_companion(monster.uid, companion.uid, crate::now_ms());
        state.monsters.get_mut(&monster.uid).unwrap().next_swing_ms = u64::MAX;
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        let role_pos = state.sessions[&1].role.as_ref().unwrap().pos;
        let players = HashMap::from([(
            role_id,
            crate::PlayerView {
                scene: SCENE,
                instance_id: INSTANCE,
                pos: role_pos,
                loading: false,
                dead: false,
            },
        )]);
        for now in [0, 50, 100, 150] {
            let _ = crate::tick_monster_with_companion(
                state.monsters.get_mut(&monster.uid).unwrap(),
                &[role_id],
                &players,
                None,
                now,
                Some(companion.pos),
            );
            if state.monsters[&monster.uid].target.is_some() {
                break;
            }
        }
        assert_eq!(state.monsters[&monster.uid].target, Some(role_id));

        {
            let unit = state.monsters.get_mut(&monster.uid).unwrap();
            unit.target = None;
            unit.pending_hits.clear();
            unit.pos = [companion.pos[0] + 12.0, companion.pos[1], companion.pos[2]];
            unit.home = unit.pos;
            unit.template.aggressive = false;
            unit.template.speed_cm = 0;
            unit.combat.speed_cm = 0;
            unit.companion_target = Some(companion.uid);
        }
        let _ = crate::tick_monster_with_companion(
            state.monsters.get_mut(&monster.uid).unwrap(),
            &[],
            &HashMap::new(),
            None,
            200,
            Some(companion.pos),
        );
        assert!(state.monsters[&monster.uid].companion_target.is_none());
        assert!(!state.monsters[&monster.uid]
            .pending_hits
            .iter()
            .any(|hit| hit.target == companion.uid as i64));
    }
}

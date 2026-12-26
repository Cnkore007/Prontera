use prost::Message;
use ro3_data::{int, MapWorld, SpawnPoint};
use ro3_proto::romsg::{
    CastSkillReq, CastSkillRsp, DungeonBaseInfoNotify, DungeonVar, InteractChangeNtf, InteractInfo,
    MovementChangeNtf, MovementInfo, MovementTransitionType, MovementType, MovementWalk,
    NpcInteractionReq, NpcInteractionRsp, UpperCannonState, UseInSkillInfo, UseInteractActionReq,
    UseInteractActionRes, Vec3,
};

use super::{aoi, msg_id, scripted, war_projectiles};
use crate::{distance_xz, facing_angle, MonsterLife, PendingSwing};

const CANNON_PROGRESS_VAR: i32 = 10003;
const QUIT_STATUS_ACTION: i64 = 5004;

fn contains_action(value: &serde_json::Value, action: i64) -> bool {
    match value {
        serde_json::Value::Array(values) => {
            values.iter().any(|value| contains_action(value, action))
        }
        _ => ro3_data::int_value(value) == Some(action),
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct CannonSeat {
    instance_id: i64,
    actor_uid: i64,
    interaction: i64,
    status: i32,
}

#[derive(Debug, Clone)]
pub(super) struct Flight {
    pub(super) instance_id: i64,
    pub(super) scene: i64,
    route: Vec<[f32; 3]>,
    next_leg: usize,
    due_at_ms: u64,
}

pub(super) fn fight_point(map: &MapWorld, spawn: &scripted::FightSpawn) -> Option<SpawnPoint> {
    let (id, point) = if let Some(route) = spawn.route {
        let point = *map.patrol_paths.get(&route)?.first()?;
        (0, point)
    } else {
        let point = map.points.get(&spawn.point)?;
        (
            i32::try_from(spawn.point).ok()?,
            [point.x, point.y, point.z],
        )
    };
    Some(SpawnPoint {
        id,
        x: point[0],
        y: point[1],
        z: point[2],
        face: 0.0,
        config_id: spawn.npc,
    })
}

impl crate::LoopState {
    pub(super) fn scripted_cannon_interaction(
        &self,
        session_id: u64,
        req: &NpcInteractionReq,
    ) -> Option<NpcInteractionRsp> {
        let role = self.sessions.get(&session_id)?.role.as_ref()?;
        let script = self.instance_scripts.get(&role.instance_id)?;
        let step = script.scene.steps.get(script.step)?;
        let cannon = step.mechanics.cannon?;
        if cannon.interaction != i64::from(req.interaction_id)
            || script.actors.get(req.npc_uid as u64).is_none()
        {
            return None;
        }
        let actor = script.actors.get(req.npc_uid as u64)?;
        let allowed = self
            .world_data
            .data()
            .row("NPCConfig", i64::from(actor.npc()))
            .and_then(|row| row.get("_iInteractID"))
            .and_then(serde_json::Value::as_array)
            .is_some_and(|ids| {
                ids.iter()
                    .any(|id| ro3_data::int_value(id) == Some(i64::from(req.interaction_id)))
            });
        if !allowed {
            return None;
        }
        let placement = script.actors.placement(req.npc_uid as u64)?;
        let dx = role.pos[0] - placement.pos[0];
        let dz = role.pos[2] - placement.pos[2];
        let result = if role.scene_loading {
            crate::npc::ERROR_SWITCHING_SCENES
        } else if role.dead {
            crate::ERROR_USE_WHILE_DEAD
        } else if dx * dx + dz * dz > crate::npc::INTERACT_REACH * crate::npc::INTERACT_REACH {
            crate::npc::ERROR_NPC_TOO_FAR
        } else if self.scripted_cannons.contains_key(&session_id) {
            crate::war_machines::ERROR_NPC_PARAMETER
        } else {
            0
        };
        Some(NpcInteractionRsp {
            result,
            req: Some(*req),
        })
    }

    pub(super) fn start_scripted_flight(&mut self, uid: i64, route_id: i64, now: u64) {
        let Some(unit) = self.monsters.get(&uid) else {
            return;
        };
        let Some(route) = self
            .world_data
            .map(unit.scene)
            .patrol_paths
            .get(&route_id)
            .cloned()
        else {
            return;
        };
        if route.is_empty() {
            return;
        }
        let instance_id = unit.instance_id;
        let scene = unit.scene;
        let speed_cm = unit.template.speed_cm;
        if let Some(unit) = self.monsters.get_mut(&uid) {
            unit.scripted_idle = true;
            unit.target = None;
            unit.threat.clear();
            unit.pos = route[0];
            unit.home = route[0];
        }
        if route.len() < 2 || speed_cm <= 0 {
            self.scripted_flights.insert(
                uid,
                Flight {
                    instance_id,
                    scene,
                    route,
                    next_leg: 1,
                    due_at_ms: u64::MAX,
                },
            );
            return;
        }
        self.scripted_flights.insert(
            uid,
            Flight {
                instance_id,
                scene,
                route,
                next_leg: 1,
                due_at_ms: now,
            },
        );
        self.advance_scripted_flight(uid, now);
    }

    fn advance_scripted_flight(&mut self, uid: i64, now: u64) {
        let Some(flight) = self.scripted_flights.get(&uid).cloned() else {
            return;
        };
        let Some(unit) = self.monsters.get(&uid) else {
            self.scripted_flights.remove(&uid);
            return;
        };
        if unit.life != MonsterLife::Alive
            || unit.instance_id != flight.instance_id
            || unit.scene != flight.scene
        {
            self.scripted_flights.remove(&uid);
            return;
        }
        let Some(&to) = flight.route.get(flight.next_leg) else {
            return;
        };
        let from = unit.pos;
        let speed = unit.template.speed_cm as f32 / 100.0;
        if speed <= 0.0 {
            self.scripted_flights.remove(&uid);
            return;
        }
        let metres = distance_xz(from, to);
        let duration = ((metres / speed) * 1000.0).ceil().max(1.0) as u64;
        let face = facing_angle(from[0], from[2], to[0], to[2]);
        let end_ms = now.saturating_add(duration);
        let movement = MovementChangeNtf {
            uid,
            trans_type: MovementTransitionType::MoveTransNormal as i32,
            movement_info: Some(MovementInfo {
                pos: Some(Vec3 {
                    x: from[0],
                    y: from[1],
                    z: from[2],
                }),
                server_time: now as i64,
                move_duration: duration as i32,
                face,
                move_type: MovementType::MoveTypeWalk as i32,
                movement_walk: Some(MovementWalk {
                    dir: face,
                    speed,
                    acc: 0.0,
                    end_height: to[1],
                }),
                ..Default::default()
            }),
        };
        if let Some(unit) = self.monsters.get_mut(&uid) {
            unit.pos = to;
            unit.face = face;
        }
        self.broadcast_monster(flight.scene, uid, 0, msg_id::MOVEMENT_CHANGE, &movement);
        if let Some(flight) = self.scripted_flights.get_mut(&uid) {
            flight.next_leg += 1;
            flight.due_at_ms = if flight.next_leg >= flight.route.len() {
                u64::MAX
            } else {
                end_ms
            };
        }
    }

    pub(super) fn advance_scripted_flights(&mut self, now: u64) {
        let due = self
            .scripted_flights
            .iter()
            .filter_map(|(uid, flight)| (flight.due_at_ms <= now).then_some(*uid))
            .collect::<Vec<_>>();
        for uid in due {
            self.advance_scripted_flight(uid, now);
        }
    }

    pub(super) fn clear_scripted_flights(&mut self, instance_id: i64) {
        self.scripted_flights
            .retain(|_, flight| flight.instance_id != instance_id);
    }

    pub(super) fn entity_always_visible(
        &self,
        scene: i64,
        instance_id: i64,
        entity: aoi::Entity,
    ) -> bool {
        let aoi::Entity::Monster(uid) = entity else {
            return false;
        };
        self.scripted_flights
            .get(&uid)
            .is_some_and(|flight| flight.scene == scene && flight.instance_id == instance_id)
    }

    pub(super) fn board_scripted_cannon(
        &mut self,
        session_id: u64,
        instance_id: i64,
        actor_uid: i64,
        interaction_id: i32,
    ) -> bool {
        if self.scripted_cannons.contains_key(&session_id) {
            return false;
        }
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return false;
        };
        if role.instance_id != instance_id || role.scene_loading || role.dead {
            return false;
        }
        let Some(script) = self.instance_scripts.get(&instance_id) else {
            return false;
        };
        let Some(step) = script.scene.steps.get(script.step) else {
            return false;
        };
        let Some(cannon) = step.mechanics.cannon else {
            return false;
        };
        if script.actors.get(actor_uid as u64).is_none() {
            return false;
        }
        if cannon.interaction != i64::from(interaction_id) {
            return false;
        }
        let data = self.world_data.data();
        let Some(status) = data
            .row("NPCInteractConfig", cannon.interaction)
            .map(|row| int(row, "_iStatusID"))
        else {
            return false;
        };
        if !data
            .row("GameplayStatusConfig", status)
            .is_some_and(|row| int(row, "_iStatusType") == 10)
        {
            return false;
        }
        let Ok(status) = i32::try_from(status) else {
            return false;
        };
        let seat = CannonSeat {
            instance_id,
            actor_uid,
            interaction: cannon.interaction,
            status,
        };
        self.scripted_cannons.insert(session_id, seat);
        self.send_scripted_cannon_status(session_id, seat);
        true
    }

    fn scripted_cannon_status(role_id: i64, seat: CannonSeat) -> InteractChangeNtf {
        InteractChangeNtf {
            uid: role_id,
            data_info: Some(InteractInfo {
                e_type: ro3_proto::romsg::interact_info::EState::UpperCannon as i32,
                state_id: i64::from(seat.status),
                interact_config_id: seat.interaction as i32,
                active_obj_id: seat.actor_uid,
                upper_cannon_info: Some(UpperCannonState {
                    cannon_gu_id: seat.actor_uid,
                }),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn send_scripted_cannon_status(&self, session_id: u64, seat: CannonSeat) {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        let notify = Self::scripted_cannon_status(role.row.id, seat);
        self.send_game(
            session_id,
            war_projectiles::MSG_INTERACT_CHANGE_NTF,
            &notify,
        );
        self.broadcast_role(
            role.scene,
            role.row.id,
            session_id,
            war_projectiles::MSG_INTERACT_CHANGE_NTF,
            &notify,
        );
    }

    pub(super) fn exit_scripted_cannon(&mut self, session_id: u64) {
        let Some(seat) = self.scripted_cannons.remove(&session_id) else {
            return;
        };
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        let notify = InteractChangeNtf {
            uid: role.row.id,
            data_info: Some(InteractInfo {
                e_type: ro3_proto::romsg::interact_info::EState::Idle as i32,
                active_obj_id: seat.actor_uid,
                ..Default::default()
            }),
            interrupt: false,
        };
        self.send_game(
            session_id,
            war_projectiles::MSG_INTERACT_CHANGE_NTF,
            &notify,
        );
        self.broadcast_role(
            role.scene,
            role.row.id,
            session_id,
            war_projectiles::MSG_INTERACT_CHANGE_NTF,
            &notify,
        );
    }

    pub(super) fn exit_scripted_cannons_for_instance(&mut self, instance_id: i64) {
        let sessions = self
            .scripted_cannons
            .iter()
            .filter_map(|(session_id, seat)| {
                (seat.instance_id == instance_id).then_some(*session_id)
            })
            .collect::<Vec<_>>();
        for session_id in &sessions {
            self.exit_scripted_cannon(*session_id);
        }
    }

    pub(super) fn scripted_cannon_action(&mut self, session_id: u64, body: &[u8]) -> bool {
        if !self.scripted_cannons.contains_key(&session_id) {
            return false;
        }
        let result = match UseInteractActionReq::decode(body) {
            Ok(req) if self.scripted_cannon_quit_button(req.button_id) => {
                self.exit_scripted_cannon(session_id);
                0
            }
            _ => crate::war_machines::ERROR_NPC_PARAMETER,
        };
        self.send_game(
            session_id,
            war_projectiles::MSG_USE_INTERACT_ACTION,
            &UseInteractActionRes { result },
        );
        true
    }

    fn scripted_cannon_quit_button(&self, button_id: i64) -> bool {
        self.world_data
            .data()
            .row("GameplayStatusButtonConfig", button_id)
            .is_some_and(|row| {
                int(row, "_iButtonFuncType") == 0
                    && row
                        .get("_kAction")
                        .and_then(serde_json::Value::as_array)
                        .is_some_and(|actions| {
                            actions
                                .iter()
                                .any(|action| contains_action(action, QUIT_STATUS_ACTION))
                        })
                    && self
                        .world_data
                        .data()
                        .row("ActionConfig", QUIT_STATUS_ACTION)
                        .is_some_and(|row| {
                            row.get("_iFunctionName")
                                .and_then(serde_json::Value::as_str)
                                == Some("QuitStatus")
                        })
            })
    }

    pub(super) fn scripted_cannon_fire(&mut self, session_id: u64, req: &CastSkillReq) -> bool {
        let skill = req.skill_id;
        let Some(seat) = self.scripted_cannons.get(&session_id).copied() else {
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
        let actor_active = self
            .instance_scripts
            .get(&seat.instance_id)
            .is_some_and(|script| script.actors.get(seat.actor_uid as u64).is_some());
        if !actor_active {
            self.exit_scripted_cannon(session_id);
            return false;
        }
        let Some(script) = self.instance_scripts.get(&seat.instance_id) else {
            return false;
        };
        let Some(step) = script.scene.steps.get(script.step) else {
            return false;
        };
        if step.mechanics.cannon.map(|cannon| cannon.fire) != Some(skill) {
            return false;
        }
        let refuse = |this: &Self, result: i32| {
            this.send_game(
                session_id,
                msg_id::USE_SKILL,
                &CastSkillRsp {
                    result,
                    is_auto_cast: req.is_auto_cast,
                    ..Default::default()
                },
            );
            true
        };
        if role.dead || role.scene_loading || role.instance_id != seat.instance_id {
            return refuse(self, 3004);
        }
        if role.control.forbidden & crate::forbidden_mask(4) != 0 {
            return refuse(self, 3004);
        }
        if req.is_extra_skill || req.op_unit_id != 0 && req.op_unit_id != role.row.id {
            return refuse(self, 3018);
        }
        if !req.face.is_finite()
            || req.target_pos.as_ref().is_some_and(|pos| {
                ![pos.x, pos.y, pos.z]
                    .into_iter()
                    .all(|coordinate| coordinate.is_finite())
            })
        {
            return refuse(self, crate::ERROR_PARAMETER);
        }
        let data = self.world_data.data();
        let Some(row) = data.row("SkillConfig", i64::from(skill)) else {
            return refuse(self, 3001);
        };
        if int(row, "_iBasicType") != 1 {
            return refuse(self, 3032);
        }
        let target_id = if req.target_id == 0 {
            req.targets_id.first().copied().unwrap_or(0)
        } else {
            req.target_id
        };
        let target = if target_id == 0 {
            None
        } else {
            self.monsters
                .get(&target_id)
                .filter(|unit| {
                    unit.life == MonsterLife::Alive
                        && unit.instance_id == seat.instance_id
                        && unit.scene == role.scene
                })
                .map(|unit| (unit.uid, unit.pos))
        };
        let target_pos = req
            .target_pos
            .map(|pos| [pos.x, pos.y, pos.z])
            .unwrap_or(role.pos);
        let now = crate::now_ms();
        let group = Self::skill_cooldown_group(row);
        let mode = int(row, "_iMode") as i32;
        if now < Self::skill_cooldown_end(&role, group, mode) {
            return refuse(self, 3012);
        }
        let skill_ms = u64::from(crate::player_skill_ms(row, &role.properties));
        let hit_ms = u64::from(crate::impact_offset(
            data.skill_template(int(row, "_iScriptShow")),
            skill_ms as u32,
        ));
        let role_id = role.row.id;
        let face = target.map_or(req.face, |(_, pos)| {
            facing_angle(role.pos[0], role.pos[2], pos[0], pos[2])
        });
        let cast_id = self.cast_serial;
        self.cast_serial = self.cast_serial.saturating_add(1);
        let cooldown_notice = if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            role.face = face;
            Self::start_skill_cooldown(role, data, row, Some(mode), now, skill_ms)
        } else {
            None
        };
        self.send_game(
            session_id,
            msg_id::USE_SKILL,
            &CastSkillRsp {
                result: 0,
                session_id: cast_id,
                is_auto_cast: req.is_auto_cast,
                ..Default::default()
            },
        );
        if let Some(notice) = cooldown_notice {
            self.send_game(session_id, msg_id::SKILL_CD_NOTIFY, &notice);
        }
        let info = UseInSkillInfo {
            src_id: role_id,
            skill_id: skill,
            target_id: target.map_or(0, |(uid, _)| uid),
            target_pos: Some(Vec3 {
                x: target_pos[0],
                y: target_pos[1],
                z: target_pos[2],
            }),
            face,
            session_id: cast_id,
            skill_ms: skill_ms as i32,
            start_time: now as i64,
            play_act: true,
            ..Default::default()
        };
        self.broadcast_role(role.scene, role_id, 0, msg_id::USE_IN_SKILL, &info);
        if let Some((target, center)) = target {
            self.pending_swings.push(PendingSwing {
                role: role_id,
                target,
                skill,
                session_id: cast_id,
                at_ms: now.saturating_add(hit_ms),
                heal: false,
                buff: false,
                area: false,
                center,
                face,
                started_ms: now,
                chant_ms: 0,
            });
        }
        true
    }

    pub(super) fn send_scripted_cannon_progress(&self, instance_id: i64) {
        let Some(script) = self.instance_scripts.get(&instance_id) else {
            return;
        };
        let Some(step) = script.scene.steps.get(script.step) else {
            return;
        };
        if step.mechanics.cannon.is_none() || step.fight.is_empty() {
            return;
        }
        let total = step.fight.len() as i64;
        let alive = self
            .monsters
            .values()
            .filter(|unit| {
                unit.instance_id == instance_id
                    && unit.scene == script.scene.id
                    && unit.life == MonsterLife::Alive
            })
            .count() as i64;
        let notify = DungeonBaseInfoNotify {
            dungeon_entry: script.scene.id,
            dungeon_id: instance_id,
            stage: (script.step + 1) as i32,
            level: 1,
            vars: vec![DungeonVar {
                var_id: CANNON_PROGRESS_VAR,
                vi64: vec![total.saturating_sub(alive).min(total), total],
                ..Default::default()
            }],
            change_type: ro3_proto::romsg::dungeon_base_info_notify::EChangeType::All as i32,
            ..Default::default()
        };
        for (session_id, session) in &self.sessions {
            if session
                .role
                .as_ref()
                .is_some_and(|role| role.instance_id == instance_id)
            {
                self.send_game(*session_id, msg_id::DUNGEON_BASE_INFO, &notify);
            }
        }
    }
}

//! Whale airship cannon puzzle and grappling-line boarding.

use ro3_data::int;
use ro3_proto::romsg::{
    CastSkillRsp, InteractChangeNtf, InteractInfo, NpcInteractionReq, NpcInteractionRsp,
    SystemBoardCastMsgNtf, UpperCannonState, UseInSkillInfo,
};

use super::guild_challenge::{self, CannonSeat};
use crate::{aoi, msg_id, npc, scripted, war_machines, war_projectiles};

const HOOK_GUN: i32 = 6100011;
const HEAVY_GUN: i32 = 6100012;
const RAPID_GUN: i32 = 6100013;
const LINE_MARKER: i32 = 6100016;
const HOOK_INTERACT: i32 = 6000014;
const HEAVY_INTERACT: i32 = 6000015;
const RAPID_INTERACT: i32 = 6000016;
const LINE_INTERACT: i32 = 6000017;
const HOOK_GATE: i32 = 6101301;
const HEAVY_GATE: i32 = 6101501;
const HOOK_FIRE: i32 = 6109101;
const HEAVY_FIRE: i32 = 6109201;
const RAPID_FIRE: i32 = 6109301;
const BACK_POINT: i64 = 39;
const RAPID_GUN_GROUP: i32 = 71;
const WEAK_PER_SHOT: i32 = 10;
const WEAK_TARGET: i32 = 100;

fn actor(npc: i32, point: i64, buffs: Vec<i32>) -> scripted::SceneActor {
    scripted::SceneActor {
        npc,
        point,
        buffs,
        offset: [0.0, 0.0],
        companion: false,
    }
}

impl crate::LoopState {
    fn whale_gun_specs(
        &self,
        run: &guild_challenge::Run,
        hooked: bool,
    ) -> Vec<scripted::SceneActor> {
        let data = self.world_data.data();
        let map = self.world_data.map(run.scene);
        let mut specs = data
            .table("NpcLevelPointRespawnConfig")
            .values()
            .filter(|row| int(row, "_iMapid") == 3011102 && int(row, "_iLevel") == -1)
            .filter_map(|row| {
                let npc = int(row, "_iNpcid") as i32;
                if !matches!(npc, HOOK_GUN | HEAVY_GUN) {
                    return None;
                }
                let point = int(row, "_iRespawnpointid");
                if !map.monster_points.contains(&point) {
                    return None;
                }
                let buff = if npc == HEAVY_GUN && !hooked {
                    vec![HEAVY_GATE]
                } else if npc == HOOK_GUN && hooked {
                    vec![HOOK_GATE]
                } else {
                    Vec::new()
                };
                Some(actor(npc, point, buff))
            })
            .collect::<Vec<_>>();
        specs.sort_by_key(|spec| (spec.npc, spec.point));
        if run
            .whale
            .is_some_and(|whale| matches!(whale.phase, 2 | 4 | 7))
        {
            if let Some(points) = map.scene_groups.get(&RAPID_GUN_GROUP) {
                specs.extend(
                    points
                        .iter()
                        .filter(|point| map.monster_points.contains(point))
                        .map(|point| actor(RAPID_GUN, *point, vec![HEAVY_GATE])),
                );
            }
        }
        if hooked && map.monster_points.contains(&57) {
            specs.push(actor(LINE_MARKER, 57, vec![HOOK_GATE]));
        }
        specs
    }

    pub(super) fn sync_guild_challenge_whale_actors(
        &mut self,
        run_id: i64,
        specs: &[scripted::SceneActor],
    ) {
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        let mut actors = self
            .guild_challenge_actors
            .remove(&run_id)
            .unwrap_or_default();
        let world_data = self.world_data.clone();
        let resolver = scripted::LoopActorResolver {
            world_data: world_data.as_ref(),
            scene: run.scene,
        };
        let mut serial = self.buff_serial;
        let _ = actors.sync_runtime(
            specs,
            &resolver,
            self,
            run.scene,
            run_id,
            &mut serial,
            crate::now_ms(),
        );
        self.buff_serial = serial;
        self.guild_challenge_actors.insert(run_id, actors);
    }

    pub(super) fn start_guild_challenge_cannons(&mut self, run_id: i64, phase: i32) {
        let Some(run) = self.guild_challenge.runs.get_mut(&run_id) else {
            return;
        };
        let Some(whale) = run.whale.as_mut() else {
            return;
        };
        whale.phase = phase;
        whale.weak = 0;
        whale.hooked = false;
        whale.boarded = false;
        let run = run.clone();
        let specs = self.whale_gun_specs(&run, false);
        self.sync_guild_challenge_whale_actors(run_id, &specs);
        self.guild_challenge_actors.entry(run_id).or_default();
        self.send_guild_challenge_base(&run, 1);
    }

    pub(super) fn clear_guild_challenge_whale_actors(&mut self, run_id: i64) {
        self.exit_guild_challenge_cannons_for_run(run_id);
        self.clear_guild_challenge_whale_back_actors(run_id);
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        let Some(mut actors) = self.guild_challenge_actors.remove(&run_id) else {
            return;
        };
        let world_data = self.world_data.clone();
        let resolver = scripted::LoopActorResolver {
            world_data: world_data.as_ref(),
            scene: run.scene,
        };
        actors.destroy_runtime(&resolver, self, run.scene, run_id);
        self.guild_challenge_actors.insert(run_id, actors);
    }

    pub(super) fn spawn_guild_challenge_whale_boss(&mut self, run_id: i64, phase: i32) {
        let (run, hp) = {
            let Some(run) = self.guild_challenge.runs.get_mut(&run_id) else {
                return;
            };
            let Some(whale) = run.whale.as_mut() else {
                return;
            };
            whale.phase = phase;
            let boss_hp = whale.boss_hp;
            (run.clone(), boss_hp)
        };
        self.exit_guild_challenge_cannons_for_run(run_id);
        // Keep the grappling marker alive after the first boarding so every
        // other member can follow it into the already-started fight. The back
        // fight also places its group-71 Rapid-Fire Cannons.
        let specs = self.whale_gun_specs(&run, true);
        self.sync_guild_challenge_whale_actors(run_id, &specs);
        if !self.spawn_guild_challenge_monsters(&run) {
            self.queue_guild_challenge_settlement(run_id, false);
            return;
        }
        if hp > 0 {
            let actor_uids = self
                .guild_challenge_actors
                .get(&run_id)
                .map(|actors| {
                    actors
                        .active()
                        .iter()
                        .map(|actor| actor.uid as i64)
                        .collect::<std::collections::HashSet<_>>()
                })
                .unwrap_or_default();
            if let Some(unit) = self.monsters.values_mut().find(|unit| {
                unit.instance_id == run_id
                    && unit.scene == run.scene
                    && unit.life == crate::MonsterLife::Alive
                    && !actor_uids.contains(&unit.uid)
            }) {
                unit.hp = hp.min(unit.template.max_hp).max(1);
                let uid = unit.uid;
                let hp = unit.hp;
                let change = crate::monster_hp_change(uid, hp);
                self.broadcast_monster(run.scene, uid, 0, msg_id::AOI_ATTR_CHANGE, &change);
            }
        }
        self.begin_guild_challenge_whale_back(run_id);
        self.send_guild_challenge_base(&run, 1);
    }

    fn whale_cannon_status(role_id: i64, seat: CannonSeat) -> InteractChangeNtf {
        InteractChangeNtf {
            uid: role_id,
            data_info: Some(InteractInfo {
                e_type: ro3_proto::romsg::interact_info::EState::UpperCannon as i32,
                state_id: seat.status,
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

    fn send_whale_cannon_status(&self, session_id: u64, seat: CannonSeat) {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        let notify = Self::whale_cannon_status(role.row.id, seat);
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

    pub(super) fn exit_guild_challenge_cannon(&mut self, session_id: u64) {
        let Some(seat) = self.guild_challenge.cannons.remove(&session_id) else {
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

    pub(super) fn exit_guild_challenge_cannons_for_run(&mut self, run_id: i64) {
        let mut sessions = self
            .guild_challenge
            .cannons
            .iter()
            .filter_map(|(session, seat)| (seat.run_id == run_id).then_some(*session))
            .collect::<Vec<_>>();
        if let Some(run) = self.guild_challenge.runs.get(&run_id) {
            sessions.extend(run.members.iter().copied());
        }
        sessions.sort_unstable();
        sessions.dedup();
        for session_id in sessions {
            self.exit_guild_challenge_cannon(session_id);
        }
        if let Some(run) = self.guild_challenge.runs.get(&run_id) {
            let members = run
                .members
                .iter()
                .copied()
                .collect::<std::collections::HashSet<_>>();
            self.guild_challenge
                .cannon_cooldowns
                .retain(|(session_id, _), _| !members.contains(session_id));
        }
    }

    /// Returns true when this opcode belongs to a Whale cannon rider. The only
    /// 32703 action used by CommonCannon is its leave button; firing is 31102.
    pub(super) fn guild_challenge_cannon_action(&mut self, session_id: u64) -> bool {
        if !self.guild_challenge.cannons.contains_key(&session_id) {
            return false;
        }
        self.exit_guild_challenge_cannon(session_id);
        true
    }

    pub(super) fn guild_challenge_actor_interaction(
        &mut self,
        session_id: u64,
        req: &NpcInteractionReq,
    ) -> Option<NpcInteractionRsp> {
        let role = self.sessions.get(&session_id)?.role.as_ref()?.clone();
        let run_id = self.guild_challenge_run_id(session_id)?;
        if role.instance_id != run_id || role.scene_loading || role.dead || role.row.guild_id == 0 {
            return None;
        }
        let run = self.guild_challenge.runs.get(&run_id)?.clone();
        if role.row.guild_id != run.guild_id {
            return None;
        }
        let whale = run.whale?;
        if run.scene != whale.head || whale.moving {
            return None;
        }
        let actors = self.guild_challenge_actors.get(&run_id)?;
        let actor = actors.get(req.npc_uid as u64)?.clone();
        let placement = actors.placement(actor.uid)?;
        let data = self.world_data.data();
        let allowed = data
            .row("NPCConfig", i64::from(actor.npc()))
            .and_then(|row| row.get("_iInteractID"))
            .and_then(serde_json::Value::as_array)
            .is_some_and(|ids| {
                ids.iter()
                    .any(|id| ro3_data::int_value(id) == Some(i64::from(req.interaction_id)))
            });
        let interaction = data
            .row("NPCInteractConfig", i64::from(req.interaction_id))
            .map(|row| int(row, "_iStatusID"))
            .unwrap_or(0);
        let mut response = NpcInteractionRsp {
            req: Some(*req),
            ..Default::default()
        };
        if !allowed || interaction == 0 && actor.npc() != LINE_MARKER {
            response.result = war_machines::ERROR_NPC_PARAMETER;
            return Some(response);
        }
        let dx = role.pos[0] - placement.pos[0];
        let dz = role.pos[2] - placement.pos[2];
        if dx * dx + dz * dz > npc::INTERACT_REACH * npc::INTERACT_REACH {
            response.result = npc::ERROR_NPC_TOO_FAR;
            return Some(response);
        }
        let seat = CannonSeat {
            run_id,
            actor_uid: actor.uid as i64,
            npc: actor.npc(),
            interaction: i64::from(req.interaction_id),
            status: interaction,
        };
        match (actor.npc(), req.interaction_id) {
            (HEAVY_GUN, HEAVY_INTERACT)
                if matches!(whale.phase, 1 | 6) && whale.weak < WEAK_TARGET =>
            {
                match self.guild_challenge.cannons.entry(session_id) {
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        entry.insert(seat);
                        self.send_whale_cannon_status(session_id, seat);
                    }
                    std::collections::hash_map::Entry::Occupied(_) => {
                        response.result = war_machines::ERROR_NPC_PARAMETER;
                    }
                }
            }
            (HOOK_GUN, HOOK_INTERACT)
                if matches!(whale.phase, 1 | 6) && whale.weak >= WEAK_TARGET && !whale.hooked =>
            {
                match self.guild_challenge.cannons.entry(session_id) {
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        entry.insert(seat);
                        self.send_whale_cannon_status(session_id, seat);
                    }
                    std::collections::hash_map::Entry::Occupied(_) => {
                        response.result = war_machines::ERROR_NPC_PARAMETER;
                    }
                }
            }
            (RAPID_GUN, RAPID_INTERACT) if matches!(whale.phase, 2 | 4 | 7) => {
                match self.guild_challenge.cannons.entry(session_id) {
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        entry.insert(seat);
                        self.send_whale_cannon_status(session_id, seat);
                    }
                    std::collections::hash_map::Entry::Occupied(_) => {
                        response.result = war_machines::ERROR_NPC_PARAMETER;
                    }
                }
            }
            (LINE_MARKER, LINE_INTERACT) if whale.hooked => {
                if let Some(point) = self
                    .world_data
                    .map(run.scene)
                    .points
                    .get(&BACK_POINT)
                    .copied()
                {
                    self.teleport_in_map(session_id, point);
                    if matches!(whale.phase, 1 | 6) {
                        if let Some(whale_state) = self
                            .guild_challenge
                            .runs
                            .get_mut(&run_id)
                            .and_then(|run| run.whale.as_mut())
                        {
                            whale_state.passed += 1;
                        }
                        self.spawn_guild_challenge_whale_boss(
                            run_id,
                            if whale.phase == 1 { 2 } else { 7 },
                        );
                        self.sync_guild_challenge_dungeon_tasks(run_id);
                    }
                } else {
                    response.result = war_machines::ERROR_NPC_PARAMETER;
                }
            }
            _ => response.result = war_machines::ERROR_NPC_PARAMETER,
        }
        Some(response)
    }

    pub(super) fn guild_challenge_rapid_fire_damage(&self, session_id: u64, skill: i32) -> bool {
        skill == RAPID_FIRE && self.guild_challenge_run_id(session_id).is_some()
    }

    pub(super) fn guild_challenge_cannon_fire(
        &mut self,
        session_id: u64,
        skill: i32,
        target_id: i64,
    ) -> bool {
        let Some(seat) = self.guild_challenge.cannons.get(&session_id).copied() else {
            return false;
        };
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return false;
        };
        if role.dead || role.scene_loading || role.instance_id != seat.run_id {
            return false;
        }
        if !matches!(
            (seat.npc, skill),
            (HEAVY_GUN, HEAVY_FIRE) | (HOOK_GUN, HOOK_FIRE) | (RAPID_GUN, RAPID_FIRE)
        ) {
            return false;
        }
        if role.control.forbidden & crate::forbidden_mask(4) != 0 {
            self.send_game(
                session_id,
                msg_id::USE_SKILL,
                &CastSkillRsp {
                    result: 3004,
                    ..Default::default()
                },
            );
            return true;
        }
        let Some(run) = self.guild_challenge.runs.get(&seat.run_id).cloned() else {
            return false;
        };
        if role.row.guild_id != run.guild_id || role.scene != run.scene {
            return false;
        }
        let Some(whale) = run.whale else {
            return false;
        };
        let rapid = seat.npc == RAPID_GUN;
        if whale.moving
            || run.settled
            || (rapid && !matches!(whale.phase, 2 | 4 | 7))
            || (!rapid && !matches!(whale.phase, 1 | 6))
        {
            return false;
        }
        let target = if rapid {
            let Some(unit) = self.monsters.get(&target_id).filter(|unit| {
                unit.life == crate::MonsterLife::Alive
                    && unit.instance_id == seat.run_id
                    && unit.scene == run.scene
            }) else {
                return false;
            };
            let range = self
                .world_data
                .data()
                .row("SkillConfig", i64::from(skill))
                .map(|row| int(row, "_iDistanceMax") as f32 / 100.0)
                .unwrap_or(0.0);
            if crate::distance_xz(role.pos, unit.pos) > range + 0.5 {
                return false;
            }
            Some((unit.uid, unit.pos))
        } else {
            None
        };
        let now = crate::now_ms();
        if now
            < self
                .guild_challenge
                .cannon_cooldowns
                .get(&(session_id, skill))
                .copied()
                .unwrap_or(0)
        {
            self.send_game(
                session_id,
                msg_id::USE_SKILL,
                &CastSkillRsp {
                    result: 3012,
                    ..Default::default()
                },
            );
            return true;
        }
        let (cd, action_ms) = self
            .world_data
            .data()
            .row("SkillConfig", i64::from(skill))
            .map(|row| {
                (
                    int(row, "_iCD").max(0) as u64,
                    int(row, "_iActionTime").max(0) as u64,
                )
            })
            .unwrap_or((0, 0));
        let skill_ms = cd.max(action_ms).max(1);
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return true;
        };
        let role_id = role.row.id;
        let cast_id = self.cast_serial;
        let face = target.map_or(role.face, |(_, pos)| {
            crate::facing_angle(role.pos[0], role.pos[2], pos[0], pos[2])
        });
        self.send_game(
            session_id,
            msg_id::USE_SKILL,
            &CastSkillRsp {
                result: 0,
                session_id: cast_id,
                ..Default::default()
            },
        );
        self.cast_serial += 1;
        let info = UseInSkillInfo {
            src_id: role_id,
            skill_id: skill,
            target_id: target.map_or(0, |(uid, _)| uid),
            target_pos: target.map(|(_, pos)| ro3_proto::romsg::Vec3 {
                x: pos[0],
                y: pos[1],
                z: pos[2],
            }),
            face,
            session_id: cast_id,
            skill_ms: skill_ms as i32,
            start_time: now as i64,
            play_act: true,
            ..Default::default()
        };
        self.broadcast_role(run.scene, role_id, 0, msg_id::USE_IN_SKILL, &info);
        if let Some((target, center)) = target {
            if let Some(role) = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())
            {
                role.face = face;
            }
            self.pending_swings.push(crate::PendingSwing {
                role: role_id,
                target,
                skill,
                session_id: cast_id,
                at_ms: now + skill_ms,
                heal: false,
                buff: false,
                area: false,
                center,
                face,
                started_ms: now,
                chant_ms: 0,
            });
        }
        if seat.npc == HEAVY_GUN && whale.weak < WEAK_TARGET {
            let weak = (whale.weak + WEAK_PER_SHOT).min(WEAK_TARGET);
            let updated_run = self
                .guild_challenge
                .runs
                .get_mut(&seat.run_id)
                .and_then(|run| {
                    let whale = run.whale.as_mut()?;
                    whale.weak = weak;
                    if weak == WEAK_TARGET {
                        whale.passed += 1;
                        Some(run.clone())
                    } else {
                        None
                    }
                });
            if let Some(run) = updated_run {
                let specs = self.whale_gun_specs(&run, true);
                self.sync_guild_challenge_whale_actors(seat.run_id, &specs);
                self.say_whale(seat.run_id, 6100003);
            }
        } else if seat.npc == HOOK_GUN && whale.weak >= WEAK_TARGET && !whale.hooked {
            let updated_run = self
                .guild_challenge
                .runs
                .get_mut(&seat.run_id)
                .and_then(|run| {
                    let whale = run.whale.as_mut()?;
                    whale.hooked = true;
                    whale.passed += 1;
                    Some(run.clone())
                });
            if let Some(run) = updated_run {
                let specs = self.whale_gun_specs(&run, true);
                self.sync_guild_challenge_whale_actors(seat.run_id, &specs);
                self.say_whale(seat.run_id, 6100005);
            }
        }
        if matches!(seat.npc, HEAVY_GUN | HOOK_GUN) {
            self.sync_guild_challenge_dungeon_tasks(seat.run_id);
        }
        self.guild_challenge
            .cannon_cooldowns
            .insert((session_id, skill), now + skill_ms);
        true
    }

    fn say_whale(&self, run_id: i64, chat: i32) {
        let Some(run) = self.guild_challenge.runs.get(&run_id) else {
            return;
        };
        let notice = SystemBoardCastMsgNtf {
            source: ro3_proto::romsg::MsgSource::System as i32,
            chat_id: chat,
            ..Default::default()
        };
        let recipients = self.guild_challenge_room_members(run);
        for session_id in recipients {
            self.send_game(session_id, scripted::SYSTEM_BOARD_CAST_MSG, &notice);
        }
    }

    pub(super) fn guild_challenge_actor_candidates(
        &self,
        _scene: i64,
        instance_id: i64,
    ) -> Vec<aoi::Candidate> {
        self.guild_challenge_actors
            .get(&instance_id)
            .map(|actors| {
                actors
                    .active()
                    .iter()
                    .filter_map(|actor| {
                        let placement = actors.placement(actor.uid)?;
                        let pos = [placement.pos[0], placement.pos[1], placement.pos[2]];
                        pos.iter()
                            .all(|value| value.is_finite())
                            .then_some(aoi::Candidate {
                                entity: scripted::actor_aoi_entity(actor),
                                pos,
                            })
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
}

//! Multi-scene Guild Challenge movement shared by the Ilmata Whale stages.
//!
//! The room id, membership, return points and activity clock survive a move. The
//! destination's authored units replace the previous room's units; the boss's
//! health is carried back to the head scene. The Chute also starts the client
//! slide and lends the Lope jump. Cannon controls remain a separate slice.

use ro3_data::{int, MapPoint};
use ro3_proto::romsg::{
    AoIProperty, AoiAttrChange, CustomDataChange, DungeonEventNotify, DungeonEventType, EventParams,
};

use super::guild_challenge::{self, WhaleRun};
use crate::{msg_id, scripted, walk};

pub(super) const STAGE_VAR: i32 = 142;
const PREPARATION: i32 = 0;
const FIGHT: i32 = 2;
const WASTES: i32 = 3;
const RALLY: i32 = 4;
const CHUTE: i32 = 5;
const CANNONS_AGAIN: i32 = 6;
const SLIDE_BUFF: i32 = 6003001;
pub(super) const LOPE_BUFF: i32 = 6000001;
pub(super) const DOUBLE_JUMP_BUFF: i32 = 6000501;
pub(super) const LOPE_JUMP: i32 = 4122201;
pub(super) const LOPE_DOUBLE_JUMP: i32 = 4122202;
pub(super) const LOPE_TRANSFORM: i64 = 12;
pub(super) const TRANSFORM_MARK: i32 = 2706;
const LOPE_NORMAL_SLOT: i64 = 1;
const CHUTE_BUFF_MS: i64 = 600_000;
const CHASE_HARD: i32 = 6100900;
const CHASE_EASY: i32 = 6106100;
const SLIDE_HARD: i32 = 6100800;
const SLIDE_EASY: i32 = 6106000;

pub(super) fn is_lope_skill(skill: i32) -> bool {
    matches!(skill, LOPE_JUMP | LOPE_DOUBLE_JUMP)
}

fn lope_transform_skill(data: &ro3_data::GameData) -> Option<i32> {
    let row = data.row("TransformConfig", LOPE_TRANSFORM)?;
    row.get("_kTransformBaseSkill")?
        .as_array()?
        .iter()
        .find_map(|tuple| {
            let tuple = tuple.as_array()?;
            let slot = tuple.first()?.as_i64()?;
            let skill = tuple.get(1)?.as_i64()?;
            (slot == LOPE_NORMAL_SLOT)
                .then(|| i32::try_from(skill).ok())
                .flatten()
        })
}

pub(super) fn whale_escape_skill(easy: bool, to_wastes: bool) -> i32 {
    match (easy, to_wastes) {
        (false, true) => CHASE_HARD,
        (true, true) => CHASE_EASY,
        (false, false) => SLIDE_HARD,
        (true, false) => SLIDE_EASY,
    }
}

pub(super) fn whale_for_scene(data: &ro3_data::GameData, scene: i64) -> Option<WhaleRun> {
    let row = data.row("DungeonConfig", scene)?;
    if int(row, "_iGamePlayType") != 19 {
        return None;
    }
    let head = int(row, "_iGamePlayGroup");
    let head_row = data.row("DungeonConfig", head)?;
    if int(head_row, "_iGamePlayType") != 19 {
        return None;
    }
    let members = data
        .table("DungeonConfig")
        .values()
        .filter(|candidate| {
            int(candidate, "_iGamePlayType") == 19 && int(candidate, "_iGamePlayGroup") == head
        })
        .collect::<Vec<_>>();
    let escape = |suffix: &str| {
        members
            .iter()
            .find(|candidate| {
                candidate
                    .get("_kResSceneEditorName")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|name| name.ends_with(suffix))
            })
            .map(|candidate| int(candidate, "_iID"))
    };
    let boneyard = escape("_02_c_sceneeditor")?;
    let chute = escape("_02_b_sceneeditor")?;
    Some(WhaleRun {
        head,
        boneyard,
        chute,
        phase: PREPARATION,
        boss_hp: 0,
        moving: false,
        escape: None,
        weak: 0,
        passed: 0,
        hooked: false,
        boarded: false,
    })
}

pub(super) fn escape_floor(phase: i32, max_hp: i64) -> i64 {
    let bp = match phase {
        FIGHT => 7000,
        RALLY => 4000,
        _ => return 0,
    };
    (max_hp.saturating_mul(bp) / 10_000).max(1)
}

pub(super) fn reached_finish(
    whale: WhaleRun,
    scene: i64,
    map: &ro3_data::MapWorld,
    pos: [f32; 3],
) -> bool {
    match (whale.phase, scene) {
        (WASTES, boneyard) if boneyard == whale.boneyard => [28].into_iter().any(|id| {
            map.regions
                .get(&id)
                .is_some_and(|region| region.contains(pos))
        }),
        (CHUTE, chute) if chute == whale.chute => [19, 20, 21].into_iter().any(|id| {
            map.regions
                .get(&id)
                .is_some_and(|region| region.contains(pos))
        }),
        _ => false,
    }
}

pub(super) fn arrival_point(data: &ro3_data::WorldData, scene: i64) -> Option<MapPoint> {
    let map = data.map(scene);
    let group = data
        .data()
        .row("DungeonConfig", scene)
        .map(|row| int(row, "_iBornGroup"))
        .unwrap_or(0);
    if group > 0 {
        if let Some(point) = map
            .spawn_groups
            .iter()
            .find(|spawn| i64::from(spawn.id) == group)
            .and_then(|spawn| spawn.points.first())
        {
            return Some(MapPoint {
                x: point.x,
                y: point.y,
                z: point.z,
                face: point.face,
            });
        }
    }
    map.arrival()
}

impl crate::LoopState {
    fn whale_chute_active(&self, session_id: u64) -> bool {
        self.guild_challenge_run_id(session_id)
            .is_some_and(|run_id| {
                self.guild_challenge.runs.get(&run_id).is_some_and(|run| {
                    run.whale.is_some_and(|whale| {
                        !whale.moving && whale.phase == CHUTE && whale.chute == run.scene
                    })
                })
            })
    }

    fn whale_lope_form(&self, session_id: u64) -> bool {
        self.guild_challenge_lope_active(session_id)
            && self.sessions.get(&session_id).is_some_and(|session| {
                session.role.as_ref().is_some_and(|role| {
                    role.buffs
                        .iter()
                        .any(|buff| buff.config_id == LOPE_BUFF && buff.expire_ms > crate::now_ms())
                })
            })
    }

    pub(super) fn guild_challenge_lope_active(&self, session_id: u64) -> bool {
        self.whale_chute_active(session_id)
            || self.guild_challenge_melody_lope_end(session_id) > 0
            || self.guild_challenge_chaos_court_lope_end(session_id) > 0
    }

    /// The Lope form turns the career normal-attack slot into the stage jump.
    /// A directly requested stage jump is also accepted while the stage's button
    /// buff is actually held.
    pub(super) fn guild_challenge_cast_skill(&self, session_id: u64, skill: i32) -> Option<i32> {
        if !self.guild_challenge_lope_active(session_id) {
            return None;
        }
        let normal = self
            .world_data
            .data()
            .row("SkillConfig", i64::from(skill))
            .is_some_and(|row| int(row, "_iIsNormalAtk") == 1);
        if normal && self.whale_lope_form(session_id) {
            let lope = lope_transform_skill(self.world_data.data())?;
            let double = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .is_some_and(|role| {
                    role.buffs.iter().any(|buff| {
                        buff.config_id == DOUBLE_JUMP_BUFF && buff.expire_ms > crate::now_ms()
                    })
                });
            return Some(if double { LOPE_DOUBLE_JUMP } else { lope });
        }
        (is_lope_skill(skill) && self.whale_lope_form(session_id)).then_some(skill)
    }

    pub(super) fn guild_challenge_lope_damage(&self, session_id: u64, skill: i32) -> bool {
        is_lope_skill(skill) && self.guild_challenge_lope_active(session_id)
    }

    pub(super) fn guild_challenge_lope_air(&self, session_id: u64, now: u64) -> bool {
        self.melody_lope_air
            .get(&session_id)
            .is_some_and(|until| *until >= now)
            || self.guild_challenge.sliding.contains(&session_id)
                && self
                    .sessions
                    .get(&session_id)
                    .and_then(|session| session.role.as_ref())
                    .is_some_and(|role| {
                        role.allowance
                            .carry
                            .as_ref()
                            .is_some_and(|carry| carry.end_ms >= now)
                    })
    }

    pub(super) fn guild_challenge_sliding(&self, session_id: u64) -> bool {
        self.whale_chute_active(session_id)
            && self.sessions.get(&session_id).is_some_and(|session| {
                session
                    .role
                    .as_ref()
                    .is_some_and(|role| role.buffs.iter().any(|buff| buff.config_id == SLIDE_BUFF))
            })
    }

    /// Start the slide for every member already loaded when the last migrant
    /// arrives, not just the session whose acknowledgement cleared the guard.
    pub(super) fn sync_guild_challenge_chute(&mut self, run_id: i64) {
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        if !run
            .whale
            .is_some_and(|whale| whale.phase == CHUTE && !whale.moving)
        {
            return;
        }
        for session_id in self.guild_challenge_room_members(&run) {
            self.start_guild_challenge_chute(session_id);
        }
    }

    pub(super) fn grant_whale_double_jump(&mut self, session_id: u64) {
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return;
        };
        let data = self.world_data.clone();
        let now = crate::now_ms();
        let mut serial = self.buff_serial;
        let change = {
            let Some(role) = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())
            else {
                return;
            };
            crate::add_buff(
                &mut role.buffs,
                data.data().as_ref(),
                crate::BuffPlacement {
                    config_id: DOUBLE_JUMP_BUFF,
                    duration_ms: 1_000,
                    source_id: role_id,
                    ..Default::default()
                },
                &mut serial,
                now,
            )
        };
        self.buff_serial = serial;
        if !change.removed.is_empty() {
            self.publish_buff_removed(session_id, &change.removed);
        }
        if let Some(added) = change.added {
            self.publish_buff_added(session_id, &added);
        }
    }

    fn send_whale_chute_state(&self, session_id: u64, state: i64) {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        self.send_game(
            session_id,
            msg_id::DUNGEON_EVENT,
            &DungeonEventNotify {
                dungeon_entry: role.scene,
                event_type: DungeonEventType::DungeonEventInvokeClientFunc as i32,
                stage_num: 1,
                level_num: 1,
                cli_funcname: "SyncWhaleBackState".into(),
                params: vec![EventParams {
                    int_params: vec![state],
                    ..Default::default()
                }],
                ..Default::default()
            },
        );
    }

    pub(super) fn set_whale_lope_transform(&self, session_id: u64, enabled: bool) {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        let change = AoiAttrChange {
            entity_uuid: role.row.id as u64,
            property: vec![AoIProperty {
                idx: i64::from(TRANSFORM_MARK),
                data: if enabled { LOPE_TRANSFORM } else { 0 },
                ..Default::default()
            }],
            ..Default::default()
        };
        self.broadcast_role(role.scene, role.row.id, 0, msg_id::AOI_ATTR_CHANGE, &change);
    }

    pub(super) fn start_guild_challenge_chute(&mut self, session_id: u64) {
        if !self.whale_chute_active(session_id) {
            return;
        }
        self.guild_challenge.sliding.insert(session_id);
        let Some((role_id, scene)) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| (role.row.id, role.scene))
        else {
            return;
        };
        self.send_whale_chute_state(session_id, 1);
        let slide = scripted::Slide {
            side_cm: 800,
            down_cm: 1_200,
            end_skill: 0,
            camera: 0,
            buff: 0,
        };
        let change = CustomDataChange {
            entity_id: role_id,
            custom_datas: scripted::slide_custom_data(&slide),
        };
        self.send_game(session_id, scripted::CUSTOM_DATA_CHANGE, &change);
        self.broadcast_role(
            scene,
            role_id,
            session_id,
            scripted::CUSTOM_DATA_CHANGE,
            &change,
        );
        let data = self.world_data.clone();
        let now = crate::now_ms();
        for config_id in [SLIDE_BUFF, LOPE_BUFF] {
            let mut serial = self.buff_serial;
            let buff = {
                let Some(role) = self
                    .sessions
                    .get_mut(&session_id)
                    .and_then(|session| session.role.as_mut())
                else {
                    return;
                };
                crate::add_buff(
                    &mut role.buffs,
                    data.data().as_ref(),
                    crate::BuffPlacement {
                        config_id,
                        duration_ms: CHUTE_BUFF_MS,
                        source_id: role_id,
                        ..Default::default()
                    },
                    &mut serial,
                    now,
                )
            };
            self.buff_serial = serial;
            if !buff.removed.is_empty() {
                self.publish_buff_removed(session_id, &buff.removed);
            }
            if let Some(added) = buff.added {
                self.publish_buff_added(session_id, &added);
            }
        }
        self.set_whale_lope_transform(session_id, true);
    }

    pub(super) fn stop_guild_challenge_chute(&mut self, session_id: u64) {
        if !self.guild_challenge.sliding.remove(&session_id) {
            return;
        }
        let active = self.whale_chute_active(session_id);
        let loading = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .is_some_and(|role| role.scene_loading);
        let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        else {
            return;
        };
        role.allowance
            .limit_to_speed(std::time::Instant::now(), walk::walk_speed(role.speed_cm));
        if loading || !active {
            return;
        }
        let role_id = role.row.id;
        let scene = role.scene;
        self.send_whale_chute_state(session_id, 2);
        let change = CustomDataChange {
            entity_id: role_id,
            custom_datas: vec![scripted::slide_state_custom_data(0)],
        };
        self.send_game(session_id, scripted::CUSTOM_DATA_CHANGE, &change);
        self.broadcast_role(
            scene,
            role_id,
            session_id,
            scripted::CUSTOM_DATA_CHANGE,
            &change,
        );
        let removed = {
            let Some(role) = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())
            else {
                return;
            };
            let mut removed = Vec::new();
            role.buffs.retain(|buff| {
                let remove = matches!(buff.config_id, SLIDE_BUFF | LOPE_BUFF | DOUBLE_JUMP_BUFF)
                    && buff.source_id == role_id;
                if remove {
                    removed.push(buff.guid);
                }
                !remove
            });
            removed
        };
        self.publish_buff_removed(session_id, &removed);
        self.set_whale_lope_transform(session_id, false);
    }

    pub(super) fn guild_challenge_actor_monster(&self, instance_id: i64, uid: i64) -> bool {
        self.guild_challenge_actors
            .get(&instance_id)
            .is_some_and(|actors| actors.get(uid as u64).is_some())
    }

    pub(super) fn guild_challenge_chaos_script_unit(&self, instance_id: i64, uid: i64) -> bool {
        self.chaos_court_runs
            .get(&instance_id)
            .is_some_and(|runtime| {
                runtime.script_units.contains(&uid) || runtime.summoned.contains(&uid)
            })
    }

    pub(super) fn guild_challenge_boss_hp(&self, run: &guild_challenge::Run) -> i64 {
        self.monsters
            .values()
            .find(|unit| {
                unit.instance_id == run.id
                    && unit.scene == run.scene
                    && unit.life == crate::MonsterLife::Alive
                    && !self.melody_script_unit(run.id, unit.uid)
                    && !self.guild_challenge_actor_monster(run.id, unit.uid)
                    && !self.guild_challenge_whale_back_script_spawned(run.id, unit.uid)
            })
            .map(|unit| unit.hp)
            .unwrap_or(0)
    }

    /// Clamp a hit before HP publication, so the phase floor is authoritative for
    /// normal attacks, skills and area damage alike.
    pub(super) fn guild_challenge_damage(&self, instance_id: i64, uid: i64, damage: i64) -> i64 {
        if let Some(damage) = self.guild_challenge_chaos_court_damage(instance_id, uid, damage) {
            return damage;
        }
        if let Some(damage) = self.guild_challenge_melody_damage(instance_id, uid, damage) {
            return damage;
        }
        if self.melody_script_unit(instance_id, uid) {
            return damage;
        }
        let Some(run) = self.guild_challenge.runs.get(&instance_id) else {
            return damage;
        };
        let Some(whale) = run.whale else {
            return damage;
        };
        if whale.moving {
            return 0;
        }
        if self.guild_challenge_whale_back_invulnerable(instance_id, uid) {
            return 0;
        }
        if self.guild_challenge_whale_back_script_spawned(instance_id, uid) {
            return damage;
        }
        let Some(unit) = self.monsters.get(&uid) else {
            return damage;
        };
        if self.guild_challenge_actor_monster(instance_id, uid) {
            return 0;
        }
        let floor = escape_floor(whale.phase, unit.template.max_hp);
        if floor == 0 {
            return damage;
        }
        damage.min(unit.hp.saturating_sub(floor).max(0))
    }

    pub(super) fn guild_challenge_damage_for_session(
        &self,
        instance_id: i64,
        uid: i64,
        session_id: u64,
        damage: i64,
    ) -> i64 {
        if self.melody_almagia(instance_id, uid) {
            return 0;
        }
        let damage =
            self.guild_challenge_chaos_court_note_damage(instance_id, uid, session_id, damage);
        if self.guild_challenge_chaos_script_unit(instance_id, uid) {
            return damage;
        }
        if self.melody_script_unit(instance_id, uid) {
            return damage;
        }
        self.guild_challenge_damage(instance_id, uid, damage)
    }

    /// Periodic damage reaches the same floor without going through the swing
    /// resolver. Refuse the death instead of letting a phase-II/IV boss die.
    pub(super) fn guild_challenge_blocks_death(&self, instance_id: i64, uid: i64) -> bool {
        if let Some(blocked) = self.guild_challenge_chaos_court_blocks_death(instance_id, uid) {
            return blocked;
        }
        if let Some(blocked) = self.guild_challenge_melody_blocks_death(instance_id, uid) {
            return blocked;
        }
        if self.melody_almagia(instance_id, uid) {
            return true;
        }
        let Some(run) = self.guild_challenge.runs.get(&instance_id) else {
            return false;
        };
        let Some(whale) = run.whale else {
            return false;
        };
        let Some(unit) = self.monsters.get(&uid) else {
            return false;
        };
        if self.guild_challenge_actor_monster(instance_id, uid) {
            return true;
        }
        if self.guild_challenge_whale_back_invulnerable(instance_id, uid) {
            return true;
        }
        if self.guild_challenge_whale_back_script_spawned(instance_id, uid) {
            return false;
        }
        if whale.moving {
            return unit.scene == run.scene;
        }
        let floor = escape_floor(whale.phase, unit.template.max_hp);
        floor > 0 && unit.scene == run.scene
    }

    /// End the in-flight guard once every remaining migrant has loaded. A member
    /// who leaves or disconnects must not hold the room in `moving` forever.
    pub(super) fn refresh_guild_challenge_whale_move(&mut self, run_id: i64) {
        let Some(run) = self.guild_challenge.runs.get_mut(&run_id) else {
            return;
        };
        if !run.whale.is_some_and(|whale| whale.moving) {
            return;
        }
        // Escape preparation owns the moving guard until its authored action
        // time completes; it is not a scene-load guard.
        if run.whale.is_some_and(|whale| whale.escape.is_some()) {
            return;
        }
        let loading = run.members.iter().any(|member| {
            self.sessions
                .get(member)
                .and_then(|session| session.role.as_ref())
                .is_some_and(|role| {
                    role.instance_id == run_id && role.scene == run.scene && role.scene_loading
                })
        });
        if !loading {
            let Some(whale) = run.whale.as_mut() else {
                return;
            };
            whale.moving = false;
        }
    }

    pub(super) fn guild_challenge_damage_committed(&mut self, instance_id: i64) {
        let Some(run) = self.guild_challenge.runs.get(&instance_id).cloned() else {
            return;
        };
        let Some(whale) = run.whale.filter(|whale| {
            !whale.moving && matches!(whale.phase, FIGHT | RALLY) && whale.head == run.scene
        }) else {
            return;
        };
        let Some(unit) = self.monsters.values().find(|unit| {
            unit.instance_id == instance_id
                && unit.scene == run.scene
                && unit.life == crate::MonsterLife::Alive
                && !self.guild_challenge_actor_monster(instance_id, unit.uid)
                && !self.guild_challenge_whale_back_script_spawned(instance_id, unit.uid)
        }) else {
            return;
        };
        if unit.hp <= escape_floor(whale.phase, unit.template.max_hp) {
            let target = if whale.phase == FIGHT {
                whale.boneyard
            } else {
                whale.chute
            };
            let phase = whale.phase + 1;
            self.begin_guild_challenge_whale_escape(instance_id, target, phase);
        }
    }

    fn begin_guild_challenge_whale_escape(&mut self, run_id: i64, target: i64, phase: i32) {
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        let Some(whale) = run.whale.filter(|whale| {
            !whale.moving && matches!(whale.phase, FIGHT | RALLY) && whale.head == run.scene
        }) else {
            return;
        };
        let Some(unit) = self.monsters.values().find(|unit| {
            unit.instance_id == run_id
                && unit.scene == run.scene
                && unit.life == crate::MonsterLife::Alive
                && !self.guild_challenge_actor_monster(run_id, unit.uid)
                && !self.guild_challenge_whale_back_script_spawned(run_id, unit.uid)
        }) else {
            return;
        };
        let boss = unit.uid;
        let easy = self
            .whale_back
            .get(&run_id)
            .is_some_and(|runtime| runtime.easy);
        let skill = whale_escape_skill(easy, whale.phase == FIGHT);
        let action_ms = self
            .world_data
            .data()
            .row("SkillConfig", i64::from(skill))
            .map(|row| int(row, "_iActionTime").max(0) as u64)
            .unwrap_or(0);
        self.whale_back_show(boss, skill);
        if action_ms == 0 {
            self.migrate_guild_challenge_whale(run_id, target, phase);
            return;
        }
        if let Some(unit) = self.monsters.get_mut(&boss) {
            unit.busy_until_ms = unit.busy_until_ms.max(crate::now_ms() + action_ms);
        }
        if let Some(run) = self.guild_challenge.runs.get_mut(&run_id) {
            if let Some(whale) = run.whale.as_mut() {
                whale.moving = true;
                whale.escape = Some(guild_challenge::WhaleEscape {
                    target,
                    phase,
                    ready_ms: crate::now_ms() + action_ms,
                });
            }
        }
    }

    pub(super) fn tick_guild_challenge_whale_escape(&mut self, run_id: i64) {
        let Some(escape) = self
            .guild_challenge
            .runs
            .get(&run_id)
            .and_then(|run| run.whale)
            .and_then(|whale| whale.escape)
            .filter(|escape| crate::now_ms() >= escape.ready_ms)
        else {
            return;
        };
        let Some(run) = self.guild_challenge.runs.get_mut(&run_id) else {
            return;
        };
        let Some(whale) = run.whale.as_mut() else {
            return;
        };
        whale.moving = false;
        whale.escape = None;
        self.migrate_guild_challenge_whale(run_id, escape.target, escape.phase);
    }

    pub(super) fn guild_challenge_player_moved(&mut self, session_id: u64) {
        let Some(run_id) = self.guild_challenge_run_id(session_id) else {
            return;
        };
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        if role.dead || role.scene_loading || role.instance_id != run_id {
            return;
        }
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        let Some(whale) = run.whale.filter(|whale| !whale.moving) else {
            return;
        };
        if !reached_finish(
            whale,
            role.scene,
            &self.world_data.map(role.scene),
            role.pos,
        ) {
            return;
        }
        let phase = if whale.phase == WASTES {
            RALLY
        } else {
            CANNONS_AGAIN
        };
        self.migrate_guild_challenge_whale(run_id, whale.head, phase);
    }

    fn migrate_guild_challenge_whale(&mut self, run_id: i64, scene: i64, phase: i32) {
        let Some(old) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        let Some(mut whale) = old.whale else {
            return;
        };
        if old.settled || whale.moving {
            return;
        }
        let point = if scene == whale.head && phase == RALLY {
            self.world_data.map(scene).points.get(&39).copied()
        } else {
            arrival_point(self.world_data.as_ref(), scene)
        };
        let Some(point) = point else {
            self.queue_guild_challenge_settlement(run_id, false);
            return;
        };
        let movers = old
            .members
            .iter()
            .copied()
            .filter(|session_id| {
                self.live_transports.contains(session_id)
                    && self.sessions.get(session_id).is_some_and(|session| {
                        session.role.as_ref().is_some_and(|role| {
                            role.row.guild_id == old.guild_id
                                && role.instance_id == run_id
                                && role.scene == old.scene
                        })
                    })
            })
            .collect::<Vec<_>>();
        if movers.is_empty() {
            self.queue_guild_challenge_settlement(run_id, false);
            return;
        }
        if old.scene == whale.chute {
            for session_id in &movers {
                self.stop_guild_challenge_chute(*session_id);
            }
        }
        if old.scene == whale.head {
            let hp = self.guild_challenge_boss_hp(&old);
            if hp > 0 {
                whale.boss_hp = hp;
            }
        }
        self.clear_guild_challenge_whale_actors(run_id);
        whale.phase = phase;
        whale.escape = None;
        whale.passed = match phase {
            RALLY => 3,
            CANNONS_AGAIN => 4,
            _ => whale.passed,
        };
        whale.moving = true;
        let old_scene = old.scene;
        if let Some(run) = self.guild_challenge.runs.get_mut(&run_id) {
            run.scene = scene;
            run.whale = Some(whale);
            run.loaded.clear();
        }
        for session_id in &movers {
            self.cross_map_travel(*session_id, scene, point, run_id);
        }
        // All old-room occupants now reference the destination. Remove the old
        // room explicitly rather than relying on the last mover's scene cleanup,
        // which is skipped while another member is still loading.
        self.cleanup_instance_monsters(run_id);
        if scene == whale.head {
            if phase == CANNONS_AGAIN {
                self.start_guild_challenge_cannons(run_id, phase);
            } else {
                self.spawn_guild_challenge_whale_boss(run_id, phase);
            }
        } else {
            self.spawn_guild_challenge_whale_units(run_id, scene);
        }
        // `moving` stays set until every migrated member acknowledges the new
        // scene, so room ticks cannot mistake an in-flight move for a wipe.
        debug_assert_ne!(old_scene, scene);
    }

    fn spawn_guild_challenge_whale_units(&mut self, run_id: i64, scene: i64) {
        let data = self.world_data.data().clone();
        let map = self.world_data.map(scene);
        let mut rows = data
            .table("NpcLevelPointRespawnConfig")
            .values()
            .filter(|row| int(row, "_iMapid") == scene && int(row, "_iLevel") == -1)
            .filter_map(|row| {
                let npc = int(row, "_iNpcid") as i32;
                ro3_data::MonsterTemplate::resolve(data.as_ref(), npc)?;
                let id = int(row, "_iRespawnpointid");
                if !map.monster_points.contains(&id) {
                    return None;
                }
                Some((id, npc, *map.points.get(&id)?))
            })
            .collect::<Vec<_>>();
        rows.sort_by_key(|(id, _, _)| *id);
        for (_, npc, point) in rows {
            let Some(template) = self.monster_template(npc) else {
                continue;
            };
            self.spawn_monster(
                scene,
                run_id,
                template,
                crate::SpawnPoint {
                    id: 0,
                    x: point.x,
                    y: point.y,
                    z: point.z,
                    face: point.face,
                    config_id: npc,
                },
                -1,
                0,
            );
        }
    }

    /// The start of a Whale encounter. Cannon sequencing remains a separate slice;
    /// the authoritative fight phase still carries the same escape floors.
    pub(super) fn begin_guild_challenge_whale(&mut self, run_id: i64) {
        self.start_guild_challenge_cannons(run_id, 1);
    }
}

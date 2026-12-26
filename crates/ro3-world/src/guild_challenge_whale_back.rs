//! Whaleback sky, airship-summon and elite script runtime.
//!
//! The authored level -1 rows place Hollow Jellyfish and Almagia's mouths over
//! the head scene. Jellyfish sting the players on the back; the unseen mouths
//! fire at the airship front. While the boss is engaged it calls airship waves
//! and four elites on their authored cooldowns. These units are script-spawned:
//! they do not satisfy the stage's clear count and do not grant kill rewards.

use std::collections::{HashMap, HashSet};

use ro3_data::int;
use ro3_proto::romsg::{
    ChatParamType, ChatParameter, MsgSource, SystemBoardCastMsgNtf, UseInSkillInfo,
};

use super::guild_challenge::Run;
use crate::{msg_id, scripted};

const PLACEMENT_SCENE: i64 = 3011108;
const JELLY_NPCS: [i32; 2] = [6090001, 6090006];
const JELLY_ATTACK: i32 = 6090101;
const MINION_NPCS: [i32; 2] = [6090002, 6090003];
const MINION_GROUPS: [i32; 3] = [98, 109, 110];
const MOUTH_NPCS: [i32; 2] = [6100034, 6100035];
const BACK_REGION: i64 = 54;
const CHAT_JELLIES: i32 = 6100004;
const CHAT_CLOUDS: i32 = 6100006;
const CHAT_MINIONS: i32 = 6100007;
const CLOUD_EXPLOSION: i32 = 6100700;
const CLOUD_TRACKING: i32 = 6103300;
const CLOUD_SIZES: [i32; 4] = [6100008, 6100018, 6100019, 6100020];
const CLOUD_ANCHOR: i64 = 39;
const CLOUD_STEP_MS: u64 = 2_500;
const CLOUD_RADIUS: f32 = 3.0;
const SUMMON_HARD: i32 = 6104500;
const SUMMON_EASY: i32 = 6106400;
const ELITES_HARD: i32 = 6103400;
const ELITES_EASY: i32 = 6105500;
const JELLY_REFILL_MS: u64 = 30_000;
const MINION_CAP: usize = 10;
const ELITE_SPREAD: f32 = 4.0;
const TICK_MS: u64 = 1_000;

type WhaleBackBoss = (i64, [f32; 3], Option<i64>, i64, i64);

#[derive(Debug)]
pub(super) struct WhaleBackCloud {
    pub(super) marked: i64,
    pub(super) x: f32,
    pub(super) z: f32,
    pub(super) skill: i32,
    pub(super) tracking: bool,
    pub(super) step: usize,
    pub(super) next_step_ms: u64,
}

#[derive(Debug, Default)]
pub(super) struct WhaleBackRuntime {
    pub(super) boss: i64,
    pub(super) easy: bool,
    pub(super) next_tick_ms: u64,
    pub(super) next_minions_ms: u64,
    pub(super) next_cloud_ms: u64,
    pub(super) next_elites_ms: u64,
    pub(super) cloud_count: usize,
    pub(super) cloud: Option<WhaleBackCloud>,
    pub(super) pulled: bool,
    pub(super) refill_ms: u64,
    pub(super) minion_wave: usize,
    pub(super) jellies: HashMap<i64, u64>,
    pub(super) mouths: HashMap<i64, u64>,
    pub(super) minions: Vec<i64>,
    pub(super) elites: Vec<i64>,
    pub(super) told_of_jellies: HashSet<u64>,
    pub script_spawned: HashSet<i64>,
    pub invulnerable: HashSet<i64>,
}

impl crate::LoopState {
    fn whale_back_cd(&self, skill: i32) -> u64 {
        self.world_data
            .data()
            .row("SkillConfig", i64::from(skill))
            .map(|row| int(row, "_iCD").max(0) as u64)
            .unwrap_or(0)
    }

    pub(super) fn whale_back_boss(&self, run: &Run) -> Option<WhaleBackBoss> {
        self.monsters
            .values()
            .find(|unit| {
                unit.instance_id == run.id
                    && unit.scene == run.scene
                    && unit.life == crate::MonsterLife::Alive
                    && !self.guild_challenge_actor_monster(run.id, unit.uid)
                    && self
                        .whale_back
                        .get(&run.id)
                        .is_none_or(|runtime| !runtime.script_spawned.contains(&unit.uid))
            })
            .map(|unit| {
                (
                    unit.uid,
                    unit.pos,
                    unit.target,
                    unit.hp,
                    unit.template.max_hp,
                )
            })
    }

    fn on_whale_back(&self, run: &Run, pos: [f32; 3]) -> bool {
        self.world_data
            .map(run.scene)
            .regions
            .get(&BACK_REGION)
            .is_some_and(|region| region.contains(pos))
    }

    fn whale_back_fighters(&self, run: &Run, on_back: Option<bool>) -> Vec<(u64, i64, [f32; 3])> {
        run.loaded
            .iter()
            .filter_map(|session_id| {
                let role = self.sessions.get(session_id)?.role.as_ref()?;
                let present = !role.dead
                    && !role.scene_loading
                    && role.instance_id == run.id
                    && role.scene == run.scene;
                (present && on_back.is_none_or(|back| self.on_whale_back(run, role.pos) == back))
                    .then_some((*session_id, role.row.id, role.pos))
            })
            .collect()
    }

    fn spawn_whale_back_monster(
        &mut self,
        run_id: i64,
        npc: i32,
        point_id: i64,
        pos: [f32; 3],
        idle: bool,
    ) -> Option<i64> {
        let run = self.guild_challenge.runs.get(&run_id)?.clone();
        let template = self.monster_template(npc)?;
        let mut unit = self.spawn_monster(
            run.scene,
            run_id,
            template,
            crate::SpawnPoint {
                id: i32::try_from(point_id).unwrap_or(0),
                x: pos[0],
                y: pos[1],
                z: pos[2],
                face: 0.0,
                config_id: npc,
            },
            -1,
            0,
        );
        unit.scripted_idle = idle;
        unit.target = None;
        unit.returning = false;
        let uid = unit.uid;
        self.monsters.insert(uid, unit);
        let runtime = self.whale_back.get_mut(&run_id)?;
        runtime.script_spawned.insert(uid);
        if MOUTH_NPCS.contains(&npc) {
            runtime.invulnerable.insert(uid);
        }
        Some(uid)
    }

    fn place_whale_back_sky(&mut self, run_id: i64, include_mouths: bool) {
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        let map = self.world_data.map(run.scene);
        let rows =
            self.world_data
                .data()
                .table("NpcLevelPointRespawnConfig")
                .values()
                .filter(|row| int(row, "_iMapid") == run.scene && int(row, "_iLevel") == -1)
                .filter_map(|row| {
                    let npc = int(row, "_iNpcid") as i32;
                    (JELLY_NPCS.contains(&npc) || (include_mouths && MOUTH_NPCS.contains(&npc)))
                        .then(|| {
                            let point = int(row, "_iRespawnpointid");
                            (npc, point, map.points.get(&point).copied())
                        })
                })
                .collect::<Vec<_>>();
        let now = crate::now_ms();
        let jelly_cd = self.whale_back_cd(JELLY_ATTACK).max(1);
        let mut jellies_spawned = 0usize;
        for (npc, point_id, point) in rows {
            let Some(point) = point else { continue };
            let pos = [point.x, point.y, point.z];
            let Some(uid) = self.spawn_whale_back_monster(run_id, npc, point_id, pos, true) else {
                continue;
            };
            let Some(runtime) = self.whale_back.get_mut(&run_id) else {
                continue;
            };
            if JELLY_NPCS.contains(&npc) {
                runtime.jellies.insert(uid, now + jelly_cd);
                jellies_spawned += 1;
            } else {
                runtime.mouths.insert(uid, now);
            }
        }
        if jellies_spawned > 0 {
            if let Some(runtime) = self.whale_back.get_mut(&run_id) {
                runtime.told_of_jellies.clear();
            }
        }
    }

    pub(super) fn begin_guild_challenge_whale_back(&mut self, run_id: i64) {
        self.end_guild_challenge_whale_back(run_id);
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        let Some((boss, _, _, _, _)) = self.whale_back_boss(&run) else {
            return;
        };
        let Some(boss_npc_id) = self.monsters.get(&boss).map(|unit| unit.template.npc_id) else {
            return;
        };
        let easy = self
            .world_data
            .data()
            .row("NPCConfig", i64::from(boss_npc_id))
            .and_then(|row| row.get("_iAISpecial"))
            .and_then(serde_json::Value::as_str)
            .is_some_and(|ai| ai.eq_ignore_ascii_case("kunBenSecStatEasy"));
        let now = crate::now_ms();
        let mut runtime = WhaleBackRuntime {
            boss,
            easy,
            next_tick_ms: now + TICK_MS,
            next_minions_ms: now + self.whale_back_cd(if easy { SUMMON_EASY } else { SUMMON_HARD }),
            next_cloud_ms: now + self.whale_back_cd(CLOUD_EXPLOSION),
            next_elites_ms: now + self.whale_back_cd(if easy { ELITES_EASY } else { ELITES_HARD }),
            ..Default::default()
        };
        runtime.script_spawned.clear();
        self.whale_back.insert(run_id, runtime);
        self.place_whale_back_sky(run_id, true);
        self.tell_guild_challenge_whale_back_jellies(run_id);
    }

    pub(super) fn tell_guild_challenge_whale_back_jellies(&mut self, run_id: i64) {
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        let Some(runtime) = self.whale_back.get_mut(&run_id) else {
            return;
        };
        if runtime.jellies.is_empty() {
            return;
        }
        let recipients = run
            .loaded
            .iter()
            .copied()
            .filter(|session_id| runtime.told_of_jellies.insert(*session_id))
            .collect::<Vec<_>>();
        let notice = SystemBoardCastMsgNtf {
            source: MsgSource::System as i32,
            chat_id: CHAT_JELLIES,
            ..Default::default()
        };
        for session_id in recipients {
            self.send_game(session_id, scripted::SYSTEM_BOARD_CAST_MSG, &notice);
        }
    }

    fn whale_back_say(&self, run_id: i64, chat_id: i32) {
        let Some(run) = self.guild_challenge.runs.get(&run_id) else {
            return;
        };
        let notice = SystemBoardCastMsgNtf {
            source: MsgSource::System as i32,
            chat_id,
            ..Default::default()
        };
        let recipients = self.guild_challenge_room_members(run);
        for session_id in recipients {
            self.send_game(session_id, scripted::SYSTEM_BOARD_CAST_MSG, &notice);
        }
    }

    fn sync_guild_challenge_whale_back_actor(
        &mut self,
        run_id: i64,
        spec: Option<scripted::SceneActor>,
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
        // Clouds belong to the same scene-actor set as the retained cannons and
        // grappling line. Sharing the collection also shares its UID allocator,
        // so a cloud can never reuse a live cannon UID in the AOI view.
        let mut specs = actors
            .active()
            .iter()
            .filter(|actor| actor.kind != scripted::ActorKind::Prop)
            .map(|actor| scripted::SceneActor {
                npc: actor.npc(),
                point: actor.point(),
                buffs: actor.buffs.clone(),
                offset: actor.offset,
                companion: false,
            })
            .collect::<Vec<_>>();
        specs.extend(spec);
        let mut serial = self.buff_serial;
        let _ = actors.sync_runtime(
            &specs,
            &resolver,
            self,
            run.scene,
            run_id,
            &mut serial,
            crate::now_ms(),
        );
        self.buff_serial = serial;
        if !actors.active().is_empty() {
            self.guild_challenge_actors.insert(run_id, actors);
        }
    }

    pub(super) fn clear_guild_challenge_whale_back_actors(&mut self, run_id: i64) {
        self.sync_guild_challenge_whale_back_actor(run_id, None);
    }

    fn whale_back_cloud_actor(
        &self,
        run_id: i64,
        x: f32,
        z: f32,
        npc: i32,
    ) -> Option<scripted::SceneActor> {
        let run = self.guild_challenge.runs.get(&run_id)?;
        let map = self.world_data.map(run.scene);
        let anchor = map.points.get(&CLOUD_ANCHOR)?;
        Some(scripted::SceneActor {
            npc,
            point: CLOUD_ANCHOR,
            buffs: Vec::new(),
            offset: [x - anchor.x, z - anchor.z],
            companion: false,
        })
    }

    fn whale_back_cloud_say(&self, run_id: i64) {
        let Some(run) = self.guild_challenge.runs.get(&run_id) else {
            return;
        };
        let mut notice = SystemBoardCastMsgNtf {
            source: MsgSource::System as i32,
            chat_id: CHAT_CLOUDS,
            ..Default::default()
        };
        notice.param_list.insert(
            1,
            ChatParameter {
                params: vec![(CLOUD_SIZES.len() as u64 * CLOUD_STEP_MS / 1000).to_string()],
                r#type: ChatParamType::ChatParamString as i32,
            },
        );
        for session_id in self.guild_challenge_room_members(run) {
            self.send_game(session_id, scripted::SYSTEM_BOARD_CAST_MSG, &notice);
        }
    }

    fn start_whale_back_cloud(&mut self, run_id: i64) {
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        let Some((boss, _, _, _, _)) = self.whale_back_boss(&run) else {
            return;
        };
        let Some((_, marked, pos)) = self
            .whale_back_fighters(&run, Some(true))
            .into_iter()
            .next()
        else {
            return;
        };
        let tracking = self
            .whale_back
            .get(&run_id)
            .is_some_and(|runtime| runtime.cloud_count % 2 == 1);
        let (skill, tracking) = if tracking {
            (CLOUD_TRACKING, true)
        } else {
            (CLOUD_EXPLOSION, false)
        };
        let next_cloud_ms = crate::now_ms() + self.whale_back_cd(skill).max(TICK_MS);
        let Some(runtime) = self.whale_back.get_mut(&run_id) else {
            return;
        };
        runtime.cloud_count += 1;
        runtime.next_cloud_ms = next_cloud_ms;
        let cast_id = self.whale_back_show(boss, skill);
        debug_assert_ne!(cast_id, 0);
        if let Some(unit) = self.monsters.get_mut(&boss) {
            let action_ms = self
                .world_data
                .data()
                .row("SkillConfig", i64::from(skill))
                .map(|row| int(row, "_iActionTime").max(0) as u64)
                .unwrap_or(0);
            unit.busy_until_ms = unit.busy_until_ms.max(crate::now_ms() + action_ms);
        }
        self.whale_back_cloud_say(run_id);
        let actor = self.whale_back_cloud_actor(run_id, pos[0], pos[2], CLOUD_SIZES[0]);
        self.sync_guild_challenge_whale_back_actor(run_id, actor);
        if let Some(runtime) = self.whale_back.get_mut(&run_id) {
            runtime.cloud = Some(WhaleBackCloud {
                marked,
                x: pos[0],
                z: pos[2],
                skill,
                tracking,
                step: 1,
                next_step_ms: crate::now_ms() + CLOUD_STEP_MS,
            });
        }
    }

    fn step_whale_back_cloud(&mut self, run_id: i64) {
        let Some(mut cloud) = self
            .whale_back
            .get_mut(&run_id)
            .and_then(|runtime| runtime.cloud.take())
        else {
            return;
        };
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        if cloud.tracking {
            if let Some((_, _, pos)) = self
                .whale_back_fighters(&run, None)
                .into_iter()
                .find(|(_, role_id, _)| *role_id == cloud.marked)
            {
                cloud.x = pos[0];
                cloud.z = pos[2];
            }
        }
        let actor = if cloud.step < CLOUD_SIZES.len() {
            self.whale_back_cloud_actor(run_id, cloud.x, cloud.z, CLOUD_SIZES[cloud.step])
        } else {
            None
        };
        self.sync_guild_challenge_whale_back_actor(run_id, actor);
        if cloud.step < CLOUD_SIZES.len() {
            cloud.step += 1;
            cloud.next_step_ms = crate::now_ms() + CLOUD_STEP_MS;
            if let Some(runtime) = self.whale_back.get_mut(&run_id) {
                runtime.cloud = Some(cloud);
            }
            return;
        }
        let Some((boss, _, _, _, _)) = self.whale_back_boss(&run) else {
            return;
        };
        let ratio = self
            .world_data
            .data()
            .row("NPCConfig", i64::from(CLOUD_SIZES[CLOUD_SIZES.len() - 1]))
            .map(|row| ro3_data::float(row, "_iModelRatio"))
            .unwrap_or(1.0);
        let radius = CLOUD_RADIUS * ratio;
        let victims = self
            .whale_back_fighters(&run, None)
            .into_iter()
            .filter(|(_, _, pos)| {
                let dx = pos[0] - cloud.x;
                let dz = pos[2] - cloud.z;
                dx * dx + dz * dz <= radius * radius
            })
            .collect::<Vec<_>>();
        let cast_id = self.whale_back_show(boss, cloud.skill);
        self.whale_back_hit(boss, cloud.skill, cast_id, &victims);
    }

    pub(super) fn whale_back_show(&mut self, uid: i64, skill: i32) -> i64 {
        let Some(unit) = self.monsters.get(&uid) else {
            return 0;
        };
        let scene = unit.scene;
        let instance_id = unit.instance_id;
        let action_ms = self
            .world_data
            .data()
            .row("SkillConfig", i64::from(skill))
            .map(|row| int(row, "_iActionTime").max(1) as i32)
            .unwrap_or(1);
        let cast_id = self.cast_serial;
        self.cast_serial += 1;
        let info = UseInSkillInfo {
            src_id: uid,
            skill_id: skill,
            session_id: cast_id,
            skill_ms: action_ms,
            start_time: crate::now_ms() as i64,
            play_act: true,
            ..Default::default()
        };
        if let Some(run) = self.guild_challenge.runs.get(&instance_id) {
            // A boss show is room-wide: gunners on the airship and fighters on
            // the back both need it even when the boss is outside their AOI.
            let recipients = self.guild_challenge_room_members(run);
            for session_id in recipients {
                self.send_game(session_id, msg_id::USE_IN_SKILL, &info);
            }
        } else {
            self.broadcast_monster(scene, uid, 0, msg_id::USE_IN_SKILL, &info);
        }
        cast_id
    }

    pub(super) fn whale_back_hit(
        &mut self,
        uid: i64,
        skill: i32,
        cast_id: i64,
        victims: &[(u64, i64, [f32; 3])],
    ) {
        let Some(template) = self.monsters.get(&uid).map(|unit| unit.template.clone()) else {
            return;
        };
        for (_, role_id, _) in victims {
            self.apply_monster_skill_hit(
                uid,
                &template,
                skill,
                *role_id,
                cast_id,
                1000002,
                true,
                crate::MonsterDebuffMode::None,
            );
        }
    }

    pub(super) fn engage_whale_back_unit(&mut self, run_id: i64, uid: i64, on_back: bool) {
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        let fighters = self.whale_back_fighters(&run, None);
        let side = fighters
            .iter()
            .filter(|(_, _, pos)| self.on_whale_back(&run, *pos) == on_back)
            .copied()
            .collect::<Vec<_>>();
        let pool = if side.is_empty() { &fighters } else { &side };
        let Some(unit) = self.monsters.get(&uid) else {
            return;
        };
        let Some((_, target, _)) = pool.iter().min_by(|left, right| {
            let left_distance = crate::distance_xz(left.2, unit.pos);
            let right_distance = crate::distance_xz(right.2, unit.pos);
            left_distance.total_cmp(&right_distance)
        }) else {
            return;
        };
        if let Some(unit) = self.monsters.get_mut(&uid) {
            crate::engage(unit, *target, crate::now_ms());
        }
    }

    fn remove_whale_back_units(&mut self, run_id: i64, uids: &[i64]) {
        let now = crate::now_ms();
        for uid in uids {
            if self.monsters.contains_key(uid) {
                self.remove_corpse(*uid, now);
            }
            if let Some(runtime) = self.whale_back.get_mut(&run_id) {
                runtime.script_spawned.remove(uid);
                runtime.invulnerable.remove(uid);
            }
        }
        if let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() {
            for session_id in self.guild_challenge_room_members(&run) {
                self.sync_aoi(session_id, false);
            }
        }
    }

    fn start_over_whale_back(&mut self, run_id: i64) {
        let Some(easy) = self.whale_back.get(&run_id).map(|runtime| runtime.easy) else {
            return;
        };
        let now = crate::now_ms();
        let next_minions_ms =
            now + self.whale_back_cd(if easy { SUMMON_EASY } else { SUMMON_HARD });
        let next_elites_ms = now + self.whale_back_cd(if easy { ELITES_EASY } else { ELITES_HARD });
        let next_cloud_ms = now + self.whale_back_cd(CLOUD_EXPLOSION);
        let Some(runtime) = self.whale_back.get_mut(&run_id) else {
            return;
        };
        let brought = runtime
            .minions
            .iter()
            .chain(runtime.elites.iter())
            .copied()
            .collect::<Vec<_>>();
        runtime.minions.clear();
        runtime.elites.clear();
        runtime.pulled = false;
        runtime.next_minions_ms = next_minions_ms;
        runtime.next_elites_ms = next_elites_ms;
        runtime.next_cloud_ms = next_cloud_ms;
        runtime.cloud = None;
        self.clear_guild_challenge_whale_back_actors(run_id);
        self.remove_whale_back_units(run_id, &brought);
    }

    fn summon_whale_back_minions(&mut self, run_id: i64) {
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        let Some(runtime) = self.whale_back.get(&run_id) else {
            return;
        };
        let living = runtime
            .minions
            .iter()
            .filter(|uid| {
                self.monsters
                    .get(*uid)
                    .is_some_and(|unit| unit.life == crate::MonsterLife::Alive)
            })
            .count();
        if living >= MINION_CAP {
            return;
        }
        let group = MINION_GROUPS[runtime.minion_wave % MINION_GROUPS.len()];
        if let Some(runtime) = self.whale_back.get_mut(&run_id) {
            runtime.minion_wave += 1;
        }
        let map = self.world_data.map(run.scene);
        let Some(points) = map.scene_groups.get(&group) else {
            return;
        };
        let points = points.clone();
        let mut rows = self
            .world_data
            .data()
            .table("NpcLevelPointRespawnConfig")
            .values()
            .filter(|row| int(row, "_iMapid") == PLACEMENT_SCENE && int(row, "_iLevel") == -1)
            .filter_map(|row| {
                let npc = int(row, "_iNpcid") as i32;
                let point = int(row, "_iRespawnpointid");
                (MINION_NPCS.contains(&npc) && points.contains(&point))
                    .then(|| (npc, point, map.points.get(&point).copied()))
            })
            .collect::<Vec<_>>();
        rows.sort_by_key(|(_, point, _)| *point);
        self.whale_back_say(run_id, CHAT_MINIONS);
        let mut spawned = 0usize;
        for (npc, point_id, point) in rows {
            if living + spawned >= MINION_CAP {
                break;
            }
            let Some(point) = point else { continue };
            let pos = [point.x, point.y, point.z];
            let Some(uid) = self.spawn_whale_back_monster(run_id, npc, point_id, pos, false) else {
                continue;
            };
            spawned += 1;
            if let Some(runtime) = self.whale_back.get_mut(&run_id) {
                runtime.minions.push(uid);
            }
            self.engage_whale_back_unit(run_id, uid, false);
        }
    }

    fn summon_whale_back_elites(&mut self, run_id: i64) {
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        let Some(runtime) = self.whale_back.get(&run_id) else {
            return;
        };
        if runtime.elites.iter().any(|uid| {
            self.monsters
                .get(uid)
                .is_some_and(|unit| unit.life == crate::MonsterLife::Alive)
        }) {
            return;
        }
        let Some((boss, boss_pos, _, _, _)) = self.whale_back_boss(&run) else {
            return;
        };
        let skill = if runtime.easy {
            ELITES_EASY
        } else {
            ELITES_HARD
        };
        let giants = self
            .world_data
            .data()
            .row("SkillConfig", i64::from(skill))
            .map(|row| ro3_data::numbers(row, "_kLogicData"))
            .unwrap_or_default();
        if giants.is_empty() {
            return;
        }
        if let Some(runtime) = self.whale_back.get_mut(&run_id) {
            runtime.elites.clear();
        }
        let giant_count = giants.len();
        for (index, npc) in giants.into_iter().enumerate() {
            let angle = std::f32::consts::TAU * index as f32 / giant_count as f32;
            let pos = [
                boss_pos[0] + ELITE_SPREAD * angle.cos(),
                boss_pos[1],
                boss_pos[2] + ELITE_SPREAD * angle.sin(),
            ];
            let Some(uid) = self.spawn_whale_back_monster(run_id, npc as i32, 0, pos, false) else {
                continue;
            };
            if let Some(runtime) = self.whale_back.get_mut(&run_id) {
                runtime.elites.push(uid);
            }
            self.engage_whale_back_unit(run_id, uid, true);
        }
        debug_assert_ne!(boss, 0);
    }

    pub(super) fn tick_guild_challenge_whale_back(&mut self, run_id: i64) {
        let now = crate::now_ms();
        let Some(runtime) = self.whale_back.get_mut(&run_id) else {
            return;
        };
        if now < runtime.next_tick_ms {
            return;
        }
        runtime.next_tick_ms = now + TICK_MS;
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            self.end_guild_challenge_whale_back(run_id);
            return;
        };
        let Some(whale) = run.whale else {
            self.end_guild_challenge_whale_back(run_id);
            return;
        };
        if run.settled || run.scene != whale.head || !matches!(whale.phase, 2 | 4 | 7) {
            self.end_guild_challenge_whale_back(run_id);
            return;
        }
        // A phase-4 return installs the back script before the migrants finish
        // loading. Keep it dormant until the shared move guard clears.
        if whale.moving {
            return;
        }
        let Some((boss, _, boss_target, boss_hp, boss_max_hp)) = self.whale_back_boss(&run) else {
            self.end_guild_challenge_whale_back(run_id);
            return;
        };
        if self
            .whale_back
            .get(&run_id)
            .is_none_or(|runtime| runtime.boss != boss)
        {
            self.end_guild_challenge_whale_back(run_id);
            return;
        }
        let alive = self
            .monsters
            .values()
            .filter(|unit| unit.life == crate::MonsterLife::Alive)
            .map(|unit| unit.uid)
            .collect::<HashSet<_>>();
        let mut due_jellies = Vec::new();
        let mut due_mouths = Vec::new();
        let mut refill = false;
        let jelly_cd = self.whale_back_cd(JELLY_ATTACK).max(1);
        let mouth_skills = self
            .whale_back
            .get(&run_id)
            .map(|runtime| {
                runtime
                    .mouths
                    .keys()
                    .filter_map(|uid| {
                        let unit = self.monsters.get(uid)?;
                        let skill = self
                            .world_data
                            .data()
                            .row("NPCConfig", i64::from(unit.template.npc_id))
                            .map(|row| {
                                ro3_data::numbers(row, "_kSkills")
                                    .first()
                                    .copied()
                                    .unwrap_or(0.0) as i32
                            })
                            .unwrap_or(0);
                        Some((*uid, (skill, self.whale_back_cd(skill).max(TICK_MS))))
                    })
                    .collect::<HashMap<_, _>>()
            })
            .unwrap_or_default();
        if let Some(runtime) = self.whale_back.get_mut(&run_id) {
            runtime.jellies.retain(|uid, _| alive.contains(uid));
            runtime.mouths.retain(|uid, _| alive.contains(uid));
            runtime.minions.retain(|uid| alive.contains(uid));
            runtime.elites.retain(|uid| alive.contains(uid));
            if runtime.jellies.is_empty() {
                if runtime.refill_ms == 0 {
                    runtime.refill_ms = now + JELLY_REFILL_MS;
                } else if now >= runtime.refill_ms {
                    runtime.refill_ms = 0;
                    refill = true;
                }
            }
            for (uid, at) in &mut runtime.jellies {
                if now >= *at {
                    *at = now + jelly_cd;
                    due_jellies.push(*uid);
                }
            }
            for (uid, at) in &mut runtime.mouths {
                if now >= *at {
                    let Some(&(skill, cd)) = mouth_skills.get(uid) else {
                        continue;
                    };
                    *at = now + cd;
                    if skill > 0 {
                        due_mouths.push((*uid, skill));
                    }
                }
            }
        }
        if refill {
            self.place_whale_back_sky(run_id, false);
            self.tell_guild_challenge_whale_back_jellies(run_id);
        }
        if !due_jellies.is_empty() {
            let victims = self.whale_back_fighters(&run, Some(true));
            let range = self
                .world_data
                .data()
                .row("SkillConfig", i64::from(JELLY_ATTACK))
                .map(|row| int(row, "_iDistanceMax") as f32 / 100.0)
                .unwrap_or(0.0);
            for uid in due_jellies {
                let Some(unit) = self.monsters.get(&uid) else {
                    continue;
                };
                let caught = victims
                    .iter()
                    .filter(|(_, _, pos)| crate::distance_xz(unit.pos, *pos) <= range)
                    .copied()
                    .collect::<Vec<_>>();
                if caught.is_empty() {
                    continue;
                }
                let cast_id = self.whale_back_show(uid, JELLY_ATTACK);
                self.whale_back_hit(uid, JELLY_ATTACK, cast_id, &caught);
            }
        }
        for (uid, skill) in due_mouths {
            let Some(target) = self
                .whale_back_fighters(&run, Some(false))
                .into_iter()
                .next()
            else {
                continue;
            };
            let cast_id = self.whale_back_show(uid, skill);
            self.whale_back_hit(uid, skill, cast_id, &[target]);
        }
        let cloud_step_due = self
            .whale_back
            .get(&run_id)
            .and_then(|runtime| runtime.cloud.as_ref())
            .is_some_and(|cloud| now >= cloud.next_step_ms);
        if cloud_step_due {
            self.step_whale_back_cloud(run_id);
        }
        if boss_target.is_none() {
            if self
                .whale_back
                .get(&run_id)
                .is_some_and(|runtime| runtime.pulled)
                && boss_hp >= boss_max_hp
            {
                self.start_over_whale_back(run_id);
            }
            return;
        }
        if let Some(runtime) = self.whale_back.get_mut(&run_id) {
            runtime.pulled = true;
        }
        let cloud_due = self.whale_back.get(&run_id).is_some_and(|runtime| {
            !runtime.easy && runtime.cloud.is_none() && now >= runtime.next_cloud_ms
        });
        if cloud_due {
            self.start_whale_back_cloud(run_id);
        }
        let Some((minions_due, elites_due, easy)) = self.whale_back.get(&run_id).map(|runtime| {
            (
                now >= runtime.next_minions_ms,
                now >= runtime.next_elites_ms,
                runtime.easy,
            )
        }) else {
            return;
        };
        if minions_due {
            let skill = if easy { SUMMON_EASY } else { SUMMON_HARD };
            let next_ms = now + self.whale_back_cd(skill).max(TICK_MS);
            if let Some(runtime) = self.whale_back.get_mut(&run_id) {
                runtime.next_minions_ms = next_ms;
            }
            self.summon_whale_back_minions(run_id);
        }
        if elites_due {
            let skill = if easy { ELITES_EASY } else { ELITES_HARD };
            let next_ms = now + self.whale_back_cd(skill).max(TICK_MS);
            if let Some(runtime) = self.whale_back.get_mut(&run_id) {
                runtime.next_elites_ms = next_ms;
            }
            self.summon_whale_back_elites(run_id);
        }
        debug_assert_ne!(boss, 0);
    }

    pub(super) fn end_guild_challenge_whale_back(&mut self, run_id: i64) {
        self.clear_guild_challenge_whale_back_actors(run_id);
        let Some(runtime) = self.whale_back.remove(&run_id) else {
            return;
        };
        let uids = runtime.script_spawned.iter().copied().collect::<Vec<_>>();
        self.remove_whale_back_units(run_id, &uids);
    }

    pub(super) fn guild_challenge_whale_back_script_spawned(
        &self,
        instance_id: i64,
        uid: i64,
    ) -> bool {
        self.whale_back
            .get(&instance_id)
            .is_some_and(|runtime| runtime.script_spawned.contains(&uid))
    }

    pub(super) fn guild_challenge_whale_back_invulnerable(
        &self,
        instance_id: i64,
        uid: i64,
    ) -> bool {
        self.whale_back
            .get(&instance_id)
            .is_some_and(|runtime| runtime.invulnerable.contains(&uid))
    }
}

//! Authoritative Guild Challenge preparation, encounter and clear-state runtime.
//!
//! This is the single-scene stage slice of `GuildChallengeService.cs`: shared
//! preparation, manager start/surrender, authored `NpcLevelPointRespawnConfig`
//! monsters, wipe/deadline settlement and durable guild progress. Reward
//! delivery and auction publication use the same committed clear boundary.

use std::collections::{HashMap, HashSet};

use prost::Message;
use ro3_data::{int, MapPoint};
use ro3_proto::romsg::{
    ClientDungeonEvent, DungeonBaseInfoNotify, DungeonRes, DungeonResData, DungeonResNotify,
    DungeonStageModuleData, DungeonVar, EnterDungeonReq, EnterDungeonRsp, GuildChallengeResData,
    NullArg,
};
use tracing::warn;

use super::guild_challenge::{self, Run};
use crate::msg_id;

fn var(id: i32, value: i64) -> DungeonVar {
    DungeonVar {
        var_id: id,
        vi64: vec![value],
        ..Default::default()
    }
}

impl crate::LoopState {
    pub(crate) fn guild_challenge_run_id(&self, session_id: u64) -> Option<i64> {
        self.guild_challenge
            .runs_by_session
            .get(&session_id)
            .copied()
    }

    pub(crate) fn in_guild_challenge_fight(&self, session_id: u64) -> bool {
        self.guild_challenge_run_id(session_id).is_some_and(|id| {
            self.guild_challenge.runs.get(&id).is_some_and(|run| {
                run.started_ms.is_some()
                    && !run.settled
                    && self
                        .sessions
                        .get(&session_id)
                        .and_then(|session| session.role.as_ref())
                        .is_some_and(|role| role.instance_id == id)
            })
        })
    }

    pub(super) fn active_guild_challenge_run(&self, guild_id: i64) -> Option<i64> {
        self.guild_challenge
            .runs
            .iter()
            .find(|(_, run)| run.guild_id == guild_id && !run.settled && !run.lobby)
            .map(|(id, _)| *id)
    }

    pub(super) fn guild_challenge_room_members(&self, run: &Run) -> Vec<u64> {
        run.members
            .iter()
            .copied()
            .filter(|session_id| {
                self.live_transports.contains(session_id)
                    && self.guild_challenge.runs_by_session.get(session_id) == Some(&run.id)
                    && run.loaded.contains(session_id)
                    && self
                        .sessions
                        .get(session_id)
                        .and_then(|session| session.role.as_ref())
                        .is_some_and(|role| role.instance_id == run.id)
            })
            .collect()
    }

    fn guild_challenge_present(&self, run: &Run) -> Vec<u64> {
        self.guild_challenge_room_members(run)
            .into_iter()
            .filter(|session_id| {
                self.sessions
                    .get(session_id)
                    .and_then(|session| session.role.as_ref())
                    .is_some_and(|role| role.row.guild_id == run.guild_id)
            })
            .collect()
    }

    fn guild_challenge_limit(data: &ro3_data::GameData, difficulty: i32) -> i64 {
        guild_challenge::configs(data)
            .into_iter()
            .find(|config| int(config, "_iLevel") == i64::from(difficulty))
            .map(|config| int(config, "_iLimitNum"))
            .unwrap_or(0)
    }

    fn guild_challenge_base(&self, run: &Run, stage: i32) -> DungeonBaseInfoNotify {
        let active = run.members.len() as i64;
        let limit = Self::guild_challenge_limit(self.world_data.data().as_ref(), run.difficulty);
        let started = if stage > 0 {
            run.started_ms.unwrap_or(0) as i64
        } else {
            0
        };
        let stage_end = if stage > 0 {
            let duration = self
                .world_data
                .data()
                .row("DungeonConfig", run.scene)
                .map(|row| int(row, "_iLimitTime"))
                .unwrap_or(0)
                .max(0);
            started.saturating_add(duration)
        } else {
            0
        };
        let mut vars = vec![
            var(901, i64::from(run.config_id)),
            var(902, i64::from(run.stage)),
            var(903, run.end),
            var(127, active),
            var(128, limit),
        ];
        if let Some(whale) = run.whale {
            vars.push(var(
                super::guild_challenge_whale::STAGE_VAR,
                i64::from(whale.phase),
            ));
        }
        DungeonBaseInfoNotify {
            dungeon_entry: run.scene,
            dungeon_id: run.id,
            stage,
            level: run.difficulty,
            vars,
            stage_module_data: Some(DungeonStageModuleData {
                map_state: i32::from(stage > 0),
                stage,
                map_state_start_time: started,
                map_state_end_time: run.end.saturating_mul(1000),
                stage_start_time: started,
                stage_end_time: stage_end,
                ..Default::default()
            }),
            change_type: ro3_proto::romsg::dungeon_base_info_notify::EChangeType::All as i32,
            ..Default::default()
        }
    }

    pub(super) fn send_guild_challenge_base(&mut self, run: &Run, stage: i32) {
        let recipients = self.guild_challenge_present(run);
        self.send_guild_challenge_base_to(run, stage, &recipients);
        for session_id in recipients {
            self.sync_dungeon_task(session_id);
        }
    }

    fn send_guild_challenge_base_to(&self, run: &Run, stage: i32, recipients: &[u64]) {
        let base = self.guild_challenge_base(run, stage);
        for session_id in recipients {
            self.send_game(*session_id, msg_id::DUNGEON_BASE_INFO, &base);
        }
    }

    async fn save_guild_challenge_return_point(
        &mut self,
        session_id: u64,
    ) -> Result<Option<crate::dungeons::DungeonReturnPosition>, String> {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return Ok(None);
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
        let position = crate::dungeons::DungeonReturnPosition {
            scene: role.scene,
            x: role.pos[0],
            y: role.pos[1],
            z: role.pos[2],
            face: role.face,
        };
        state.return_position = Some(position.clone());
        let next = serde_json::to_vec(&state).map_err(|error| error.to_string())?;
        self.roles
            .save_dungeon_states(vec![(role.row.id, raw, next)])
            .await
            .map_err(|error| error.to_string())?;
        Ok(Some(position))
    }

    pub(crate) async fn try_enter_guild_challenge(
        &mut self,
        session_id: u64,
        req: &EnterDungeonReq,
    ) -> Result<bool, String> {
        if !self.is_guild_challenge_scene(req.scene_entry) {
            return Ok(false);
        }
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return Ok(true);
        };
        let (guild_id, state) = match self.guild_challenge_context(session_id).await {
            Ok(context) => context,
            Err(code) => {
                self.send_game(
                    session_id,
                    msg_id::DUNGEON_ENTER,
                    &EnterDungeonRsp { result: code },
                );
                return Ok(true);
            }
        };
        let data = self.world_data.data().clone();
        let Some(config) = guild_challenge::configs(data.as_ref())
            .into_iter()
            .find(|config| int(config, "_iLevel") == i64::from(state.difficulty))
        else {
            self.send_game(
                session_id,
                msg_id::DUNGEON_ENTER,
                &EnterDungeonRsp {
                    result: crate::ERROR_FEATURE_UNAVAILABLE,
                },
            );
            return Ok(true);
        };
        let now = crate::now_secs() as i64;
        let open = guild_challenge::window(
            data.as_ref(),
            now,
            self.config.utc_offset_seconds,
            self.config.server_open_time_secs as i64,
        )
        .is_some_and(|window| window.contains(now));
        let scenes = guild_challenge::stage_scenes(config);
        let expected_scene = scenes
            .get(state.stage.saturating_sub(1).max(0) as usize)
            .copied()
            .unwrap_or(0);
        let limit = Self::guild_challenge_limit(data.as_ref(), state.difficulty);
        let continuation = self
            .guild_challenge
            .runs_by_session
            .get(&session_id)
            .and_then(|run_id| self.guild_challenge.runs.get(run_id).cloned())
            .or_else(|| self.guild_challenge.runs.get(&role.instance_id).cloned())
            .or_else(|| {
                self.active_guild_challenge_run(guild_id)
                    .and_then(|run_id| self.guild_challenge.runs.get(&run_id).cloned())
            });
        let continued = continuation.as_ref().filter(|run| {
            run.lobby
                && run.settled
                && run.guild_id == guild_id
                && run.cycle == state.cycle
                && run.difficulty == state.difficulty
                && run.config_id == int(config, "_iGuildChallengeId") as i32
                && run.stage + 1 == state.stage
                && scenes.get(run.stage as usize) == Some(&req.scene_entry)
        });
        let joining = continuation.as_ref().is_some_and(|run| {
            !run.lobby
                && !run.settled
                && run.guild_id == guild_id
                && run.cycle == state.cycle
                && run.difficulty == state.difficulty
                && run.stage == state.stage
                && run.scene == req.scene_entry
        });
        let active = self.active_guild_challenge_run(guild_id);
        let existing = active;
        let code = if !self.guild_challenge_available(&role) {
            crate::ERROR_FEATURE_UNAVAILABLE
        } else if !open {
            5801
        } else if req
            .init_data
            .as_ref()
            .is_some_and(|value| !value.encode_to_vec().is_empty())
            || req
                .param
                .as_ref()
                .is_some_and(|value| !value.encode_to_vec().is_empty())
        {
            crate::ERROR_PARAMETER
        } else if role.scene_loading {
            crate::npc::ERROR_SWITCHING_SCENES
        } else if role.dead {
            crate::ERROR_FEATURE_UNAVAILABLE
        } else if role.instance_id != 0 && continued.is_none() && !joining {
            7107
        } else if !state.selected || state.complete {
            crate::ERROR_FEATURE_UNAVAILABLE
        } else if expected_scene != req.scene_entry {
            crate::ERROR_PARAMETER
        } else if let Some(run_id) = existing {
            if let Some(run) = self.guild_challenge.runs.get(&run_id) {
                if run.cycle != state.cycle
                    || run.difficulty != state.difficulty
                    || run.stage != state.stage
                    || run.scene != req.scene_entry
                    || run.config_id != int(config, "_iGuildChallengeId") as i32
                {
                    crate::ERROR_PARAMETER
                } else if run.started_ms.is_some() {
                    7107
                } else if run.members.len() as i64 >= limit {
                    3507
                } else {
                    0
                }
            } else {
                crate::ERROR_PARAMETER
            }
        } else if limit <= 0
            || self
                .guild_challenge_spawn_rows(req.scene_entry, state.difficulty)
                .is_empty()
        {
            3720
        } else {
            0
        };
        if code != 0 {
            self.send_game(
                session_id,
                msg_id::DUNGEON_ENTER,
                &EnterDungeonRsp { result: code },
            );
            return Ok(true);
        }
        let Some(point) = self.world_data.map(req.scene_entry).arrival() else {
            self.send_game(
                session_id,
                msg_id::DUNGEON_ENTER,
                &EnterDungeonRsp { result: 3720 },
            );
            return Ok(true);
        };
        let is_new_room = existing.is_none() && continued.is_none();
        let new_return_point = if is_new_room {
            match self.save_guild_challenge_return_point(session_id).await {
                Ok(Some(position)) => Some(position),
                Ok(None) => None,
                Err(error) => {
                    warn!(session_id, %error, "Guild Challenge return-point save failed");
                    self.send_game(
                        session_id,
                        msg_id::DUNGEON_ENTER,
                        &EnterDungeonRsp {
                            result: crate::ERROR_PARAMETER,
                        },
                    );
                    return Ok(true);
                }
            }
        } else {
            None
        };
        if is_new_room && new_return_point.is_none() {
            self.send_game(
                session_id,
                msg_id::DUNGEON_ENTER,
                &EnterDungeonRsp {
                    result: crate::ERROR_PARAMETER,
                },
            );
            return Ok(true);
        };
        let run_id = if let Some(run_id) = existing {
            run_id
        } else {
            let Some(occurrence) = guild_challenge::window(
                data.as_ref(),
                now,
                self.config.utc_offset_seconds,
                self.config.server_open_time_secs as i64,
            ) else {
                self.send_game(
                    session_id,
                    msg_id::DUNGEON_ENTER,
                    &EnterDungeonRsp { result: 5801 },
                );
                return Ok(true);
            };
            self.next_instance_id = self.next_instance_id.saturating_add(1);
            let run_id = self.next_instance_id;
            self.guild_challenge.runs.insert(
                run_id,
                Run {
                    id: run_id,
                    nonce: rand::random(),
                    guild_id,
                    cycle: state.cycle,
                    difficulty: state.difficulty,
                    stage: state.stage,
                    scene: req.scene_entry,
                    config_id: int(config, "_iGuildChallengeId") as i32,
                    end: occurrence.end,
                    members: Vec::new(),
                    loaded: HashSet::new(),
                    return_points: HashMap::new(),
                    started_ms: None,
                    settled: false,
                    result: None,
                    whale: super::guild_challenge_whale::whale_for_scene(
                        data.as_ref(),
                        req.scene_entry,
                    ),
                    story: 0,
                    story_watchers: HashSet::new(),
                    story_deadline_ms: 0,
                    opening_sent: HashSet::new(),
                    lobby: false,
                    ending_done: false,
                },
            );
            run_id
        };
        if self
            .guild_challenge
            .runs
            .get(&run_id)
            .is_some_and(|run| !run.members.contains(&session_id))
        {
            let position = if let Some(position) = new_return_point {
                position
            } else if let Some(run) = continued.as_ref() {
                run.return_points.get(&role.row.id).cloned().unwrap_or(
                    crate::dungeons::DungeonReturnPosition {
                        scene: role.scene,
                        x: role.pos[0],
                        y: role.pos[1],
                        z: role.pos[2],
                        face: role.face,
                    },
                )
            } else {
                match self.save_guild_challenge_return_point(session_id).await {
                    Ok(Some(position)) => position,
                    Ok(None) => {
                        self.send_game(
                            session_id,
                            msg_id::DUNGEON_ENTER,
                            &EnterDungeonRsp {
                                result: crate::ERROR_PARAMETER,
                            },
                        );
                        return Ok(true);
                    }
                    Err(error) => {
                        warn!(session_id, %error, "Guild Challenge return-point save failed");
                        self.send_game(
                            session_id,
                            msg_id::DUNGEON_ENTER,
                            &EnterDungeonRsp {
                                result: crate::ERROR_PARAMETER,
                            },
                        );
                        return Ok(true);
                    }
                }
            };
            let Some(run) = self.guild_challenge.runs.get_mut(&run_id) else {
                return Ok(true);
            };
            run.members.push(session_id);
            run.return_points.insert(role.row.id, position);
            if let Some(previous) = continued.as_ref() {
                if let Some(mut previous) = self.guild_challenge.runs.get(&previous.id).cloned() {
                    previous.members.retain(|member| *member != session_id);
                    previous.loaded.remove(&session_id);
                    if previous.members.is_empty() {
                        if let Some(mut actors) = self.guild_challenge_actors.remove(&previous.id) {
                            let world_data = self.world_data.clone();
                            let resolver = crate::scripted::LoopActorResolver {
                                world_data: world_data.as_ref(),
                                scene: previous.scene,
                            };
                            actors.destroy_runtime(&resolver, self, previous.scene, previous.id);
                        }
                        self.guild_challenge.runs.remove(&previous.id);
                    } else {
                        self.guild_challenge.runs.insert(previous.id, previous);
                    }
                }
            }
            if let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() {
                self.send_guild_challenge_base(&run, i32::from(run.started_ms.is_some()));
            }
        }
        self.send_game(
            session_id,
            msg_id::DUNGEON_ENTER,
            &EnterDungeonRsp { result: 0 },
        );
        self.cross_map_travel(session_id, req.scene_entry, point, run_id);
        self.guild_challenge
            .runs_by_session
            .insert(session_id, run_id);
        self.broadcast_guild_challenge(guild_id).await?;
        Ok(true)
    }

    pub(crate) fn on_guild_challenge_scene_loaded(&mut self, session_id: u64) {
        let Some(run_id) = self.guild_challenge_run_id(session_id) else {
            return;
        };
        let was_moving = {
            let Some(run) = self.guild_challenge.runs.get_mut(&run_id) else {
                return;
            };
            run.loaded.insert(session_id);
            run.whale.is_some_and(|whale| whale.moving)
        };
        self.refresh_guild_challenge_whale_move(run_id);
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        if run.settled {
            let recipients = self.guild_challenge_room_members(&run);
            self.send_guild_challenge_base_to(&run, 2, &recipients);
            if let Some(result) = run.result.as_deref().filter(|_| run.ending_done) {
                self.send_game_encoded(session_id, msg_id::DUNGEON_RESULT, result);
            }
            self.sync_dungeon_task(session_id);
        } else {
            self.send_guild_challenge_base(&run, i32::from(run.started_ms.is_some()));
            self.guild_challenge_opening_story(run_id, session_id);
            self.sync_guild_challenge_lope(session_id);
            self.sync_guild_challenge_melody_staff(session_id);
            self.sync_guild_challenge_chaos_court(session_id);
            self.tell_guild_challenge_whale_back_jellies(run_id);
            if run
                .whale
                .is_some_and(|whale| whale.phase == 5 && !whale.moving)
            {
                if was_moving {
                    self.sync_guild_challenge_chute(run_id);
                } else {
                    self.start_guild_challenge_chute(session_id);
                }
            }
        }
    }

    fn guild_challenge_spawn_rows(&self, scene: i64, difficulty: i32) -> Vec<(i32, MapPoint)> {
        let data = self.world_data.data();
        let map = self.world_data.map(scene);
        let mut rows = data
            .table("NpcLevelPointRespawnConfig")
            .values()
            .filter(|row| {
                int(row, "_iMapid") == scene && int(row, "_iLevel") == i64::from(difficulty)
            })
            .filter_map(|row| {
                let npc = int(row, "_iNpcid") as i32;
                let npc_row = data.row("NPCConfig", i64::from(npc))?;
                if int(npc_row, "_iNPCType") != 1
                    || int(npc_row, "_iCamp") != 3
                    || int(npc_row, "_iNoSelected") != 0
                    || ro3_data::MonsterTemplate::resolve(data, npc).is_none()
                {
                    return None;
                }
                let point_id = int(row, "_iRespawnpointid");
                if !map.monster_points.contains(&point_id) {
                    return None;
                }
                let point = *map.points.get(&point_id)?;
                Some((point_id, npc, point))
            })
            .collect::<Vec<_>>();
        rows.sort_by_key(|(point_id, _, _)| *point_id);
        rows.into_iter()
            .map(|(_, npc, point)| (npc, point))
            .collect()
    }

    pub(super) fn spawn_guild_challenge_monsters(&mut self, run: &Run) -> bool {
        let rows = self.guild_challenge_spawn_rows(run.scene, run.difficulty);
        if rows.is_empty() {
            return false;
        }
        let mut spawned = 0usize;
        for (npc, point) in rows {
            let Some(template) = self.monster_template(npc) else {
                continue;
            };
            self.spawn_monster(
                run.scene,
                run.id,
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
            spawned += 1;
        }
        spawned > 0
    }

    fn guild_challenge_terminal_settlement_error(error: &str) -> bool {
        [
            "Guild Challenge config disappeared",
            "Guild Challenge reward config missing",
            "Guild Challenge reward group missing",
            "Guild Challenge personal reward refused",
            "unsupported Guild Challenge personal reward",
            "Guild Challenge personal reward could not be granted",
            "invalid Guild Challenge personal state",
        ]
        .iter()
        .any(|prefix| error.starts_with(prefix))
    }

    pub(super) fn queue_guild_challenge_settlement(&mut self, run_id: i64, win: bool) {
        if self
            .guild_challenge
            .runs
            .get(&run_id)
            .is_some_and(|run| run.settled)
            || self
                .guild_challenge
                .pending_settlements
                .iter()
                .any(|(pending, _)| *pending == run_id)
        {
            return;
        }
        self.guild_challenge.pending_settlements.push((run_id, win));
    }

    pub(crate) fn queue_guild_challenge_kill(&mut self, instance_id: i64) {
        let Some(run) = self.guild_challenge.runs.get(&instance_id).cloned() else {
            return;
        };
        if run.started_ms.is_none() || run.settled || run.whale.is_some_and(|whale| whale.moving) {
            return;
        }
        let present = self.guild_challenge_present(&run);
        if !present.is_empty()
            && present.iter().all(|session_id| {
                self.sessions
                    .get(session_id)
                    .and_then(|session| session.role.as_ref())
                    .is_some_and(|role| role.dead)
            })
        {
            self.queue_guild_challenge_settlement(instance_id, false);
            return;
        }
        let final_blow = run
            .whale
            .is_none_or(|whale| whale.head == run.scene && matches!(whale.phase, 2 | 7));
        if final_blow
            && !self.monsters.values().any(|unit| {
                unit.instance_id == instance_id
                    && unit.life == crate::MonsterLife::Alive
                    && !self.guild_challenge_whale_back_script_spawned(instance_id, unit.uid)
                    && !self.guild_challenge_chaos_script_unit(instance_id, unit.uid)
                    && !self.melody_script_unit(instance_id, unit.uid)
                    && self
                        .guild_challenge_actors
                        .get(&instance_id)
                        .is_none_or(|actors| actors.get(unit.uid as u64).is_none())
            })
        {
            self.queue_guild_challenge_settlement(instance_id, true);
        }
    }

    pub(crate) async fn guild_challenge_client_event(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<bool, String> {
        let Ok(req) = ClientDungeonEvent::decode(body) else {
            return Ok(false);
        };
        let Some(run_id) = self.guild_challenge_run_id(session_id) else {
            return Ok(false);
        };
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return Ok(false);
        };
        if run.settled {
            self.send_game(
                session_id,
                msg_id::DUNGEON_CLIENT_EVENT,
                &NullArg::default(),
            );
            return Ok(true);
        }
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return Ok(true);
        };
        if role.scene_loading {
            self.send_game(
                session_id,
                msg_id::DUNGEON_CLIENT_EVENT,
                &NullArg::default(),
            );
            return Ok(true);
        }
        let members = match self.guild_challenge_members(run.guild_id).await {
            Ok(members) => members,
            Err(_) => {
                self.send_game(
                    session_id,
                    msg_id::DUNGEON_CLIENT_EVENT,
                    &NullArg::default(),
                );
                return Ok(true);
            }
        };
        if !self.guild_challenge_manager(&members, role.row.id) {
            self.send_game(
                session_id,
                msg_id::DUNGEON_CLIENT_EVENT,
                &NullArg::default(),
            );
            return Ok(true);
        }
        match req.str_cmd.as_str() {
            "DungeonStart" if run.started_ms.is_none() => {
                let now = crate::now_secs() as i64;
                let open = guild_challenge::window(
                    self.world_data.data().as_ref(),
                    now,
                    self.config.utc_offset_seconds,
                    self.config.server_open_time_secs as i64,
                )
                .is_some_and(|window| window.contains(now));
                let loaded = self.guild_challenge_present(&run);
                let all_loaded = run
                    .members
                    .iter()
                    .filter(|member| {
                        self.guild_challenge.runs_by_session.get(member) == Some(&run.id)
                            && self
                                .sessions
                                .get(member)
                                .and_then(|session| session.role.as_ref())
                                .is_some_and(|role| role.row.guild_id == run.guild_id)
                    })
                    .all(|member| {
                        self.live_transports.contains(member) && run.loaded.contains(member)
                    });
                if open && now < run.end && !loaded.is_empty() && all_loaded {
                    let mut started = run.clone();
                    started.started_ms = Some(crate::now_ms());
                    let spawned =
                        started.whale.is_some() || self.spawn_guild_challenge_monsters(&started);
                    if spawned {
                        self.guild_challenge.runs.insert(run_id, started.clone());
                        if started.whale.is_some() {
                            self.begin_guild_challenge_whale(run_id);
                        } else {
                            self.begin_guild_challenge_melody(run_id);
                            self.begin_guild_challenge_chaos_court(run_id);
                            self.send_guild_challenge_base(&started, 1);
                        }
                        for member in loaded {
                            self.sync_aoi(member, false);
                        }
                        self.broadcast_guild_challenge(run.guild_id).await?;
                    } else {
                        self.queue_guild_challenge_settlement(run_id, false);
                    }
                }
            }
            "DungeonGiveUp" => self.queue_guild_challenge_settlement(run_id, false),
            _ => {}
        }
        self.send_game(
            session_id,
            msg_id::DUNGEON_CLIENT_EVENT,
            &NullArg::default(),
        );
        Ok(true)
    }

    /// Disconnect grace must not leave a role pointing at an instance it no
    /// longer participates in. Restore the committed public position in memory;
    /// reconnect will resynchronize that scene through the normal login path.
    pub(crate) fn guild_challenge_disconnect(&mut self, session_id: u64, instance_id: i64) {
        if instance_id == 0 {
            return;
        }
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        if role.instance_id != instance_id
            || self.guild_challenge.runs_by_session.get(&session_id) != Some(&instance_id)
        {
            return;
        }
        let position = self
            .guild_challenge
            .runs
            .get(&instance_id)
            .and_then(|run| run.return_points.get(&role.row.id))
            .cloned();
        let old = (role.scene, role.scene_generation, role.instance_id);
        self.leave_scene(session_id, old.0, old.1, old.2);
        let Some(position) = position else {
            return;
        };
        let generation = self.scene_generation(position.scene);
        if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            role.row.scene_entry = position.scene;
            role.scene = position.scene;
            role.scene_generation = generation;
            role.instance_id = 0;
            role.pos = [position.x, position.y, position.z];
            role.face = position.face;
            // The live client is still in the private scene. Reconnect resync must
            // send SWITCH_SCENE_LINE for the restored public destination.
            role.scene_loading = true;
            role.scene_loading_deadline_ms = crate::now_ms() + 90_000;
            role.scene_recovery_required = false;
            role.checkpoint = crate::live_checkpoint(role);
            role.dirty = true;
        }
        self.ensure_monsters_spawned(position.scene);
        self.join_scene(session_id);
    }

    pub(crate) fn guild_challenge_leave(&mut self, session_id: u64, instance_id: i64) {
        if instance_id == 0 {
            return;
        }
        self.cleanup_guild_challenge_chaos_court_member(session_id);
        self.stop_guild_challenge_chute(session_id);
        self.exit_guild_challenge_cannon(session_id);
        let Some(run_id) = self.guild_challenge.runs_by_session.remove(&session_id) else {
            return;
        };
        self.sync_dungeon_task(session_id);
        let Some(run) = self.guild_challenge.runs.get_mut(&run_id) else {
            return;
        };
        run.members.retain(|member| *member != session_id);
        run.loaded.remove(&session_id);
        let empty = run.members.is_empty();
        if run.settled {
            if empty {
                self.guild_challenge.runs.remove(&run_id);
            } else {
                let run = run.clone();
                let recipients = self.guild_challenge_room_members(&run);
                self.send_guild_challenge_base_to(&run, 2, &recipients);
            }
            return;
        }
        let was_moving = self
            .guild_challenge
            .runs
            .get(&run_id)
            .is_some_and(|run| run.whale.is_some_and(|whale| whale.moving));
        self.refresh_guild_challenge_whale_move(run_id);
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        let current_members = self.guild_challenge_present(&run);
        let all_dead = !current_members.is_empty()
            && current_members.iter().all(|member| {
                self.sessions
                    .get(member)
                    .and_then(|session| session.role.as_ref())
                    .is_some_and(|role| role.dead)
            });
        if empty || (run.started_ms.is_some() && current_members.is_empty()) || all_dead {
            self.queue_guild_challenge_settlement(run_id, false);
        } else {
            self.send_guild_challenge_base(&run, i32::from(run.started_ms.is_some()));
            if was_moving {
                self.sync_guild_challenge_chute(run_id);
            }
        }
    }

    pub(super) async fn finish_guild_challenge_run(
        &mut self,
        run_id: i64,
        result: Vec<u8>,
        recipients: &[u64],
        result_recipients: &[u64],
        guild_exists: bool,
    ) -> Result<(), String> {
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return Ok(());
        };
        if !run.ending_done {
            let success = ro3_proto::romsg::DungeonResNotify::decode(result.as_slice())
                .map(|result| result.res == ro3_proto::romsg::DungeonRes::Success as i32)
                .unwrap_or(false);
            if success {
                self.start_guild_challenge_ending(run_id, recipients);
            }
            if !self.guild_challenge_story_ready(run_id) {
                if let Some(run) = self.guild_challenge.runs.get_mut(&run_id) {
                    run.settled = true;
                    run.result = Some(result);
                }
                return Ok(());
            }
            if let Some(run) = self.guild_challenge.runs.get_mut(&run_id) {
                run.ending_done = true;
            }
        }
        for session_id in recipients {
            self.stop_guild_challenge_chute(*session_id);
        }
        if let Some(run) = self.guild_challenge.runs.get_mut(&run_id) {
            run.settled = true;
            run.result = Some(result.clone());
        }
        self.send_guild_challenge_base_to(&run, 2, recipients);
        for session_id in result_recipients {
            self.send_game_encoded(*session_id, msg_id::DUNGEON_RESULT, &result);
        }
        for session_id in recipients {
            self.sync_dungeon_task(*session_id);
        }
        self.cleanup_instance_monsters(run_id);
        self.cleanup_guild_challenge_melody(run_id);
        self.cleanup_guild_challenge_melody_staff(run_id);
        self.cleanup_guild_challenge_chaos_court(run_id);
        let won = ro3_proto::romsg::DungeonResNotify::decode(result.as_slice())
            .map(|result| result.res == ro3_proto::romsg::DungeonRes::Success as i32)
            .unwrap_or(false);
        if won {
            let specs = self.guild_challenge_story_specs(&run, true);
            self.sync_guild_challenge_story_actors(run_id, &specs);
            let lobby = self.guild_challenge_lobby(&run);
            if lobby != 0 {
                self.move_guild_challenge_to_lobby(run_id, lobby, result_recipients);
            } else {
                self.land_beside_guild_challenge_kafra(run_id, result_recipients);
            }
        }
        if run.members.is_empty() {
            self.guild_challenge.runs.remove(&run_id);
        }
        if guild_exists {
            self.broadcast_guild_challenge(run.guild_id).await?;
        }
        Ok(())
    }

    async fn settle_guild_challenge_run(&mut self, run_id: i64, win: bool) -> Result<(), String> {
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return Ok(());
        };
        if run.settled {
            return Ok(());
        }
        if run.story != 0 && !run.ending_done {
            self.reset_guild_challenge_ending(run_id);
        }
        let attempt_id = format!(
            "{}:{}:{}:{}:{}:{}:{:x}",
            run.guild_id,
            guild_challenge::SEASON_ID,
            run.cycle,
            run.difficulty,
            run.stage,
            run.id,
            run.nonce
        );
        let recipients = self.guild_challenge_room_members(&run);
        let present = self.guild_challenge_present(&run);
        if let Some(attempt) = self
            .roles
            .load_guild_challenge_attempt(attempt_id.clone())
            .await
            .map_err(|error| error.to_string())?
        {
            let guild_exists = self
                .guild_store
                .get(run.guild_id)
                .await
                .map_err(|error| error.to_string())?
                .is_some();
            let result_recipients = if attempt.won { &present } else { &recipients };
            return self
                .finish_guild_challenge_run(
                    run_id,
                    attempt.result,
                    &recipients,
                    result_recipients,
                    guild_exists,
                )
                .await;
        }
        if run.ending_done {
            let recipients = self.guild_challenge_room_members(&run);
            let guild_exists = self
                .guild_store
                .get(run.guild_id)
                .await
                .map_err(|error| error.to_string())?
                .is_some();
            return self
                .finish_guild_challenge_run(
                    run_id,
                    run.result.clone().unwrap_or_default(),
                    &recipients,
                    &recipients,
                    guild_exists,
                )
                .await;
        }
        let now = crate::now_secs() as i64;
        let guild_exists = self
            .guild_store
            .get(run.guild_id)
            .await
            .map_err(|error| error.to_string())?
            .is_some();
        let mut state = if guild_exists {
            Some(self.ensure_guild_challenge_state(run.guild_id).await?)
        } else {
            self.guild_challenge.states.remove(&run.guild_id);
            self.guild_challenge.next_call.remove(&run.guild_id);
            None
        };
        let open = guild_challenge::window(
            self.world_data.data().as_ref(),
            now,
            self.config.utc_offset_seconds,
            self.config.server_open_time_secs as i64,
        )
        .is_some_and(|window| window.contains(now));
        let success = win
            && !present.is_empty()
            && state.as_ref().is_some_and(|state| {
                state.cycle == run.cycle && now < run.end && open && run.started_ms.is_some()
            });
        let mut pass_time = 0_i64;
        let mut stage_time_ms = 0_i64;
        let mut is_new = false;
        let mut committed_state = None;
        if success {
            let mut state = state.take().expect("successful Guild Challenge state");
            let elapsed = crate::now_ms()
                .saturating_sub(run.started_ms.unwrap_or(crate::now_ms()))
                .max(1) as i64;
            stage_time_ms = elapsed;
            let data = self.world_data.data().clone();
            let Some(config) = guild_challenge::configs(data.as_ref())
                .into_iter()
                .find(|config| int(config, "_iLevel") == i64::from(run.difficulty))
            else {
                return Err("Guild Challenge config disappeared".into());
            };
            let stages = config
                .get("_kStageId")
                .and_then(serde_json::Value::as_array)
                .map(|stages| {
                    stages
                        .iter()
                        .filter_map(ro3_data::int_value)
                        .map(|stage| stage as i32)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let prior = stages
                .iter()
                .filter(|stage| **stage < run.stage)
                .filter_map(|stage| {
                    state
                        .stage_best_time_ms
                        .get(&format!("{}:{}", run.difficulty, stage))
                        .copied()
                })
                .sum::<i64>();
            pass_time = elapsed.saturating_add(prior);
            state.progress.insert(
                run.difficulty,
                state
                    .progress
                    .get(&run.difficulty)
                    .copied()
                    .unwrap_or(0)
                    .max(run.stage),
            );
            let key = format!("{}:{}", run.difficulty, run.stage);
            let stage_record = state
                .stage_best_time_ms
                .get(&key)
                .copied()
                .is_none_or(|old| elapsed < old);
            if stage_record {
                state.stage_best_time_ms.insert(key, elapsed);
            }
            if stages.iter().max().copied() == Some(run.stage) {
                let whole = stages.iter().all(|stage| {
                    *stage >= run.stage
                        || state
                            .progress
                            .get(&run.difficulty)
                            .is_some_and(|done| *done >= *stage)
                });
                state.complete = true;
                state.passed_difficulty = state.passed_difficulty.max(run.difficulty);
                is_new = whole
                    && state
                        .best_time_ms
                        .get(&run.difficulty)
                        .copied()
                        .is_none_or(|old| pass_time < old);
                if is_new {
                    state.best_time_ms.insert(run.difficulty, pass_time);
                }
            } else {
                state.stage = run.stage.saturating_add(1);
            }
            committed_state = Some(state);
        }
        let next_state = committed_state
            .as_ref()
            .map(guild_challenge::State::encode)
            .transpose()
            .map_err(|error| error.to_string())?;
        let state_update = next_state
            .as_ref()
            .map(|next| ro3_db::GuildChallengeUpdate {
                expected: self
                    .guild_challenge
                    .states
                    .get(&run.guild_id)
                    .and_then(|cached| cached.persisted.clone()),
                next: next.clone(),
            });
        let result = DungeonResNotify {
            dungeon_entry: run.scene,
            res: if success {
                DungeonRes::Success
            } else {
                DungeonRes::Fail
            } as i32,
            data: Some(DungeonResData {
                data: Some(
                    ro3_proto::romsg::dungeon_res_data::Data::GuildChallengeData(
                        GuildChallengeResData {
                            pass_difficult_time: pass_time as i32,
                            is_new,
                        },
                    ),
                ),
            }),
            ..Default::default()
        }
        .encode_to_vec();
        let data = self.world_data.data().clone();
        let reward_row = if success {
            Some(
                data.table("GuildChallengeRewardConfig")
                    .values()
                    .find(|row| {
                        int(row, "_iGuildChallengeId") == i64::from(run.config_id)
                            && int(row, "_iStage") == i64::from(run.stage)
                    })
                    .ok_or("Guild Challenge reward config missing")?,
            )
        } else {
            None
        };
        let open_day = ((now - self.config.server_open_time_secs as i64).max(0) / 86_400 + 1)
            .min(i64::from(i32::MAX)) as i32;
        let claim = format!("{}:{}:{}", guild_challenge::SEASON_ID, run.cycle, run.stage);
        let mut role_updates = Vec::new();
        let mut personal = std::collections::BTreeMap::new();
        let mut applied = Vec::new();
        for session_id in &present {
            let Some(role) = self
                .sessions
                .get(session_id)
                .and_then(|session| session.role.clone())
            else {
                continue;
            };
            let mut expected_personal = None;
            let mut next_personal = None;
            let mut reward = None;
            let mut next_items = None;
            if let Some(row) = reward_row {
                let raw = self
                    .roles
                    .load_guild_challenge_personal(role.row.id)
                    .await
                    .map_err(|error| error.to_string())?;
                let mut state = match raw.as_deref() {
                    Some(bytes) => {
                        guild_challenge::PersonalState::decode(bytes).map_err(|error| {
                            format!("invalid Guild Challenge personal state: {error}")
                        })?
                    }
                    None => guild_challenge::PersonalState::default(),
                };
                let mut goods = Vec::new();
                if !state.granted.contains_key(&claim) {
                    let group = int(row, "_kRewardStagePersonal");
                    if group > 0 {
                        let group_row = data
                            .row("MultiverseGroupConfig", group)
                            .ok_or("Guild Challenge reward group missing")?;
                        let playbook_field = format!("_iValue_{}", guild_challenge::PLAYBOOK_ID);
                        let playbook_value = int(group_row, &playbook_field);
                        let award = if playbook_value > 0 {
                            playbook_value
                        } else {
                            int(group_row, "_iValue_default")
                        };
                        let plan = crate::awards::resolve_award(
                            data.as_ref(),
                            award,
                            role.row.level,
                            role.row.career,
                            open_day,
                            &mut rand::thread_rng(),
                        )
                        .map_err(|_| "Guild Challenge personal reward refused")?;
                        for grant in plan.grants {
                            if grant.bind != 0
                                || grant.entry <= 0
                                || grant.entry == 100
                                || grant.count <= 0
                                || data.row("ItemConfig", i64::from(grant.entry)).is_none()
                            {
                                return Err("unsupported Guild Challenge personal reward".into());
                            }
                            goods.push(ro3_db::GuildChallengeGood {
                                entry: grant.entry,
                                count: grant.count,
                                bind: grant.bind,
                            });
                        }
                    }
                    let mut items = role.items.clone();
                    let mut currency = role.currency.clone();
                    let ordinary = goods
                        .iter()
                        .map(|good| (i64::from(good.entry), good.count))
                        .collect::<Vec<_>>();
                    if !ordinary.is_empty()
                        && crate::grant_items(data.as_ref(), &mut items, &mut currency, &ordinary)
                            == 0
                    {
                        return Err("Guild Challenge personal reward could not be granted".into());
                    }
                    state.granted.insert(claim.clone(), run.difficulty);
                    let bytes = state.encode().map_err(|error| error.to_string())?;
                    expected_personal = raw;
                    next_personal = Some(bytes);
                    if !goods.is_empty() {
                        reward = Some(ro3_db::GuildChallengeRoleReward {
                            items: items.clone(),
                            currency: currency.clone(),
                        });
                    }
                    next_items = Some((items, currency));
                }
                personal.insert(role.row.id, goods);
            }
            let mut next_task = None;
            if let Some((book, expected_task)) = role.task_book.as_ref() {
                let mut next = book.clone();
                if !crate::tasks::advance_guild_challenge_participation(
                    &mut next,
                    &self.task_index.defs,
                )
                .is_empty()
                {
                    next_task = Some((next.encode_to_vec(), expected_task.clone()));
                }
            }
            role_updates.push(ro3_db::GuildChallengeRoleUpdate {
                role_id: role.row.id,
                expected_personal,
                next_personal,
                expected_task: role
                    .task_book
                    .as_ref()
                    .and_then(|(_, expected)| expected.clone()),
                next_task: next_task.as_ref().map(|(bytes, _)| bytes.clone()),
                reward,
            });
            applied.push((*session_id, next_items, next_task));
        }
        let attempt = ro3_db::GuildChallengeAttemptRecord {
            id: attempt_id,
            guild_id: run.guild_id,
            season: guild_challenge::SEASON_ID,
            cycle: run.cycle,
            difficulty: run.difficulty,
            stage: run.stage,
            won: success,
            stage_time_ms,
            pass_time_ms: pass_time,
            is_new,
            result: result.clone(),
            personal,
            challenge_id: run.config_id,
            open_day,
        };
        self.roles
            .settle_guild_challenge(ro3_db::GuildChallengeSettlement {
                attempt,
                state: state_update,
                roles: role_updates,
            })
            .await
            .map_err(|error| error.to_string())?;
        if let Some(bytes) = next_state {
            let state = guild_challenge::State::decode(&bytes)
                .map_err(|error| format!("invalid committed Guild Challenge state: {error}"))?;
            self.guild_challenge.states.insert(
                run.guild_id,
                guild_challenge::Cached {
                    state,
                    persisted: Some(bytes),
                },
            );
        }
        for session_id in &present {
            if let Some(role_id) = self
                .sessions
                .get(session_id)
                .and_then(|session| session.role.as_ref())
                .map(|role| role.row.id)
            {
                self.guild_challenge.personal.remove(&role_id);
            }
        }
        for (session_id, items, task) in applied {
            if let Some((items, currency)) = items {
                if let Some(role) = self
                    .sessions
                    .get_mut(&session_id)
                    .and_then(|session| session.role.as_mut())
                {
                    role.items = items;
                    role.currency = currency;
                }
                self.send_items_sync(session_id).await;
            }
            if let Some((bytes, expected)) = task {
                let book = ro3_proto::romsg::DbTaskInfo::decode(bytes.as_slice())
                    .map_err(|_| "invalid committed Guild Challenge task book")?;
                self.store_task(session_id, book, Some(bytes));
                let _ = expected;
                self.settle_tasks(session_id).await;
            }
        }
        let result_recipients = if success { &present } else { &recipients };
        if success {
            let participants = present
                .iter()
                .filter_map(|session_id| {
                    self.sessions
                        .get(session_id)
                        .and_then(|session| session.role.as_ref())
                        .map(|role| role.row.id)
                })
                .collect::<Vec<_>>();
            if let Err(error) = self
                .publish_guild_challenge_auction(&run, &participants, open_day)
                .await
            {
                warn!(run_id, %error, "Guild Challenge auction publication deferred");
            }
        }
        self.finish_guild_challenge_run(
            run_id,
            result,
            &recipients,
            result_recipients,
            guild_exists,
        )
        .await
    }

    pub(crate) async fn tick_guild_challenge_runs(&mut self) -> Result<(), String> {
        let pending = std::mem::take(&mut self.guild_challenge.pending_settlements);
        for (run_id, win) in pending {
            if let Err(error) = self.settle_guild_challenge_run(run_id, win).await {
                if Self::guild_challenge_terminal_settlement_error(&error) {
                    warn!(run_id, %error, "Guild Challenge reward data invalid; settling failure");
                    if let Err(failure) = self.settle_guild_challenge_run(run_id, false).await {
                        warn!(run_id, %failure, "Guild Challenge failure settlement failed; will retry");
                        self.queue_guild_challenge_settlement(run_id, false);
                    }
                } else {
                    warn!(run_id, %error, "Guild Challenge settlement failed; will retry");
                    self.queue_guild_challenge_settlement(run_id, win);
                }
            }
        }
        let stale_slides = self
            .guild_challenge
            .sliding
            .iter()
            .copied()
            .filter(|session_id| !self.guild_challenge_sliding(*session_id))
            .collect::<Vec<_>>();
        for session_id in stale_slides {
            self.stop_guild_challenge_chute(session_id);
        }
        let now = crate::now_secs() as i64;
        let runs = self
            .guild_challenge
            .runs
            .keys()
            .copied()
            .collect::<Vec<_>>();
        for run_id in runs {
            let was_moving = self
                .guild_challenge
                .runs
                .get(&run_id)
                .is_some_and(|run| run.whale.is_some_and(|whale| whale.moving));
            self.refresh_guild_challenge_whale_move(run_id);
            self.tick_guild_challenge_whale_escape(run_id);
            if was_moving {
                self.sync_guild_challenge_chute(run_id);
            }
            let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
                continue;
            };
            if run.settled {
                if run.story != 0 && !run.ending_done && self.guild_challenge_story_ready(run_id) {
                    let recipients = self.guild_challenge_room_members(&run);
                    let result = run.result.clone().unwrap_or_default();
                    if let Err(error) = self
                        .finish_guild_challenge_run(run_id, result, &recipients, &recipients, true)
                        .await
                    {
                        warn!(run_id, %error, "Guild Challenge ending delivery failed; will retry");
                    }
                }
                continue;
            }
            if now >= run.end {
                self.queue_guild_challenge_settlement(run_id, false);
                continue;
            }
            if run.whale.is_some_and(|whale| whale.moving) {
                let now_ms = crate::now_ms();
                let stalled = run.members.iter().any(|session_id| {
                    self.sessions
                        .get(session_id)
                        .and_then(|session| session.role.as_ref())
                        .is_some_and(|role| {
                            role.instance_id == run_id
                                && role.scene == run.scene
                                && role.scene_loading
                                && role.scene_loading_deadline_ms <= now_ms
                        })
                });
                if stalled {
                    self.queue_guild_challenge_settlement(run_id, false);
                }
                continue;
            }
            if run.started_ms.is_some() {
                self.tick_guild_challenge_melody(run_id);
                self.tick_guild_challenge_melody_staff(run_id);
                self.tick_guild_challenge_chaos_court(run_id);
                self.tick_guild_challenge_whale_back(run_id);
                let present = self.guild_challenge_present(&run);
                let all_dead = !present.is_empty()
                    && present.iter().all(|session_id| {
                        self.sessions
                            .get(session_id)
                            .and_then(|session| session.role.as_ref())
                            .is_some_and(|role| role.dead)
                    });
                if present.is_empty() || all_dead {
                    self.queue_guild_challenge_settlement(run_id, false);
                }
            }
        }
        Ok(())
    }
}

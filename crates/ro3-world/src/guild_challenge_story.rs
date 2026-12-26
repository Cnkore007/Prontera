//! Ilmata opening/win stories and the won-stage Kafra/lobby handoff.

//! Upstream `GuildChallengeService.Ending.cs`: 3005 plays when stage 1 loads,
//! 3006/3007 precede the stage-1/2 result. All viewers finish or a 60-second
//! cap releases the result. The cap and Kafra landing are upstream-inferred.

use prost::Message;
use ro3_proto::romsg::{DungeonEventNotify, DungeonEventType, DungeonVar, PlotActingTriggerReq};

use super::guild_challenge::{self, Run};
use crate::{msg_id, scripted};

pub(super) const STORY_VAR: i32 = 100_020_016;
const OPENING: i64 = 3005;
const STORY_WAIT_MS: u64 = 60_000;
const KAFRA: i32 = 4_115_001;
const KAFRA_INTERACTION: i64 = 411_500_101;

fn lobby_arrival(scene: i64, lobby: i64) -> Option<i64> {
    match (scene, lobby) {
        (3_011_108, 3_011_109) => Some(19),
        (3_011_121, 3_011_122) => Some(16),
        (3_011_110, 3_011_114) => Some(26),
        _ => None,
    }
}

pub(super) fn win_story(stage: i32) -> i64 {
    match stage {
        1 => 3006,
        2 => 3007,
        _ => 0,
    }
}

fn story_event(scene: i64, plot: i64) -> DungeonEventNotify {
    DungeonEventNotify {
        dungeon_entry: scene,
        event_type: DungeonEventType::DungeonEventDungeonVarChange as i32,
        stage_num: 1,
        level_num: 1,
        vars: vec![DungeonVar {
            var_id: STORY_VAR,
            vi64: vec![plot],
            ..Default::default()
        }],
        ..Default::default()
    }
}

impl crate::LoopState {
    pub(super) fn guild_challenge_opening_story(&mut self, run_id: i64, session_id: u64) {
        let Some(run) = self.guild_challenge.runs.get(&run_id) else {
            return;
        };
        if run.stage != 1
            || run.started_ms.is_some()
            || run.settled
            || run.opening_sent.contains(&session_id)
            || self
                .world_data
                .data()
                .row("PlotInterpretation", OPENING)
                .is_none()
        {
            return;
        }
        let scene = run.scene;
        self.guild_challenge
            .runs
            .get_mut(&run_id)
            .unwrap()
            .opening_sent
            .insert(session_id);
        self.send_game(
            session_id,
            msg_id::DUNGEON_EVENT,
            &story_event(scene, OPENING),
        );
    }

    pub(crate) fn guild_challenge_plot_ended(&mut self, session_id: u64, body: &[u8]) -> bool {
        let Ok(req) = PlotActingTriggerReq::decode(body) else {
            return false;
        };
        let Some(run_id) = self.guild_challenge_run_id(session_id) else {
            return false;
        };
        let Some(run) = self.guild_challenge.runs.get_mut(&run_id) else {
            return false;
        };
        if run.story == 0 || run.story != req.plot_id {
            return false;
        }
        run.story_watchers.remove(&session_id);
        true
    }

    pub(super) fn guild_challenge_story_ready(&self, run_id: i64) -> bool {
        self.guild_challenge.runs.get(&run_id).is_some_and(|run| {
            run.story == 0
                || (!run.ending_done
                    && (run.story_watchers.is_empty() || crate::now_ms() >= run.story_deadline_ms))
        })
    }

    pub(super) fn start_guild_challenge_ending(&mut self, run_id: i64, recipients: &[u64]) {
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        let story = win_story(run.stage);
        if story == 0
            || self
                .world_data
                .data()
                .row("PlotInterpretation", story)
                .is_none()
        {
            return;
        }
        if run.story == story {
            return;
        }
        let present = self.guild_challenge_room_members(&run);
        let watchers = recipients
            .iter()
            .copied()
            .filter(|session_id| present.contains(session_id))
            .collect();
        let run = self.guild_challenge.runs.get_mut(&run_id).unwrap();
        run.story = story;
        run.story_watchers = watchers;
        run.story_deadline_ms = crate::now_ms().saturating_add(STORY_WAIT_MS);
        let event = story_event(run.scene, story);
        for session_id in recipients {
            self.send_game(*session_id, msg_id::DUNGEON_EVENT, &event);
        }
    }

    pub(super) fn reset_guild_challenge_ending(&mut self, run_id: i64) {
        if let Some(run) = self.guild_challenge.runs.get_mut(&run_id) {
            run.story = 0;
            run.story_watchers.clear();
            run.story_deadline_ms = 0;
        }
    }

    pub(super) fn guild_challenge_story_specs(
        &self,
        run: &Run,
        won: bool,
    ) -> Vec<scripted::SceneActor> {
        if !won {
            return Vec::new();
        }
        let mut specs = self
            .world_data
            .data()
            .table("NpcLevelPointRespawnConfig")
            .values()
            .filter(|row| {
                ro3_data::int(row, "_iMapid") == run.scene
                    && ro3_data::int(row, "_iLevel") == -1
                    && ro3_data::int(row, "_iNpcid") == i64::from(KAFRA)
            })
            .filter_map(|row| {
                let point = ro3_data::int(row, "_iRespawnpointid");
                self.world_data
                    .map(run.scene)
                    .monster_points
                    .contains(&point)
                    .then_some(scripted::SceneActor {
                        npc: KAFRA,
                        point,
                        buffs: Vec::new(),
                        offset: [0.0, 0.0],
                        companion: false,
                    })
            })
            .collect::<Vec<_>>();
        specs.sort_by_key(|spec| spec.point);
        specs
    }

    pub(super) fn guild_challenge_lobby(&self, run: &Run) -> i64 {
        let Some(head) = self.world_data.data().row("DungeonConfig", run.scene) else {
            return 0;
        };
        let group = ro3_data::int(head, "_iGamePlayGroup");
        if group == 0 {
            return 0;
        }
        let candidates = self
            .world_data
            .data()
            .table("DungeonConfig")
            .values()
            .filter(|row| {
                ro3_data::int(row, "_iGamePlayGroup") == group
                    && ro3_data::int(row, "_iGamePlayType") == 19
                    && ro3_data::int(row, "_iID") != run.scene
                    && !self
                        .world_data
                        .data()
                        .table("TaskConfig")
                        .values()
                        .any(|task| {
                            ro3_data::int(task, "_iDungeonID") == ro3_data::int(row, "_iID")
                        })
            })
            .map(|row| ro3_data::int(row, "_iID"))
            .min();
        candidates.unwrap_or(0)
    }

    pub(super) fn sync_guild_challenge_story_actors(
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

    pub(super) fn land_beside_guild_challenge_kafra(&mut self, run_id: i64, members: &[u64]) {
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        let Some(point) = self.world_data.map(run.scene).points.get(&76).copied() else {
            return;
        };
        for session_id in members {
            if self.guild_challenge_room_members(&run).contains(session_id) {
                self.teleport_in_map(*session_id, point);
            }
        }
    }

    pub(super) fn guild_challenge_kafra_interaction(
        &mut self,
        session_id: u64,
        req: &ro3_proto::romsg::NpcInteractionReq,
    ) -> Option<ro3_proto::romsg::NpcInteractionRsp> {
        let role = self.sessions.get(&session_id)?.role.as_ref()?;
        let run_id = self.guild_challenge_run_id(session_id)?;
        if role.instance_id != run_id || role.scene_loading || role.dead {
            return None;
        }
        let run = self.guild_challenge.runs.get(&run_id)?;
        if !run.settled || role.row.guild_id != run.guild_id {
            return None;
        }
        let actors = self.guild_challenge_actors.get(&run_id)?;
        let actor = actors.get(req.npc_uid as u64)?;
        if actor.npc() != KAFRA {
            return None;
        }
        let placement = actors.placement(actor.uid)?;
        let mut response = ro3_proto::romsg::NpcInteractionRsp {
            req: Some(*req),
            ..Default::default()
        };
        let allowed = self
            .world_data
            .data()
            .row("NPCConfig", i64::from(KAFRA))
            .and_then(|row| row.get("_iInteractID"))
            .and_then(serde_json::Value::as_array)
            .is_some_and(|ids| {
                ids.iter()
                    .any(|id| ro3_data::int_value(id) == Some(KAFRA_INTERACTION))
            });
        if !allowed || req.interaction_id as i64 != KAFRA_INTERACTION {
            response.result = crate::npc::ERROR_NPC_PARAMETER;
        } else if !run.lobby {
            response.result = crate::ERROR_FEATURE_UNAVAILABLE;
        } else {
            let dx = role.pos[0] - placement.pos[0];
            let dz = role.pos[2] - placement.pos[2];
            if dx * dx + dz * dz > crate::npc::INTERACT_REACH * crate::npc::INTERACT_REACH {
                response.result = crate::npc::ERROR_NPC_TOO_FAR;
            }
            if response.result == 0 && self.guild_challenge_next_stage_scene(run).is_none() {
                response.result = crate::ERROR_FEATURE_UNAVAILABLE;
            }
        }
        Some(response)
    }

    fn guild_challenge_next_stage_scene(&self, run: &Run) -> Option<i64> {
        let config = self
            .world_data
            .data()
            .table("GuildChallengeConfig")
            .values()
            .find(|row| ro3_data::int(row, "_iGuildChallengeId") == i64::from(run.config_id))?;
        let scenes = guild_challenge::stage_scenes(config);
        let next = *scenes.get(run.stage as usize)?;
        (run.stage < guild_challenge::stage_ids(config).len() as i32).then_some(next)
    }

    pub(super) fn move_guild_challenge_to_lobby(
        &mut self,
        run_id: i64,
        lobby: i64,
        members: &[u64],
    ) {
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        let map = self.world_data.map(lobby);
        let Some(point) = lobby_arrival(run.scene, lobby)
            .and_then(|point| map.points.get(&point).copied())
            .or_else(|| map.arrival())
        else {
            return;
        };
        let expected = lobby_for_run(self.world_data.data().as_ref(), &run).unwrap_or(0);
        if expected != lobby {
            return;
        }
        if let Some(mut actors) = self.guild_challenge_actors.remove(&run_id) {
            let world_data = self.world_data.clone();
            let resolver = scripted::LoopActorResolver {
                world_data: world_data.as_ref(),
                scene: run.scene,
            };
            actors.destroy_runtime(&resolver, self, run.scene, run_id);
        }
        let data = self.world_data.data();
        let specs = map
            .monster_points
            .iter()
            .filter_map(|point| {
                let row = data
                    .table("NpcLevelPointRespawnConfig")
                    .values()
                    .find(|row| {
                        ro3_data::int(row, "_iMapid") == lobby
                            && ro3_data::int(row, "_iLevel") == -1
                            && ro3_data::int(row, "_iNpcid") == i64::from(KAFRA)
                            && ro3_data::int(row, "_iRespawnpointid") == *point
                    })?;
                Some(scripted::SceneActor {
                    npc: ro3_data::int(row, "_iNpcid") as i32,
                    point: *point,
                    buffs: Vec::new(),
                    offset: [0.0, 0.0],
                    companion: false,
                })
            })
            .collect::<Vec<_>>();
        let mut run = run;
        run.settled = true;
        run.story = 0;
        run.story_watchers.clear();
        run.lobby = true;
        for session_id in members {
            if self.guild_challenge_room_members(&run).contains(session_id) {
                self.send_game(
                    *session_id,
                    msg_id::DUNGEON_ENTER,
                    &ro3_proto::romsg::EnterDungeonRsp { result: 0 },
                );
                self.cross_map_travel(*session_id, lobby, point, run_id);
                self.guild_challenge
                    .runs_by_session
                    .insert(*session_id, run_id);
            }
        }
        self.guild_challenge.runs.insert(run_id, run.clone());
        self.guild_challenge.runs.get_mut(&run_id).unwrap().scene = lobby;
        self.sync_guild_challenge_story_actors(run_id, &specs);
    }
}

fn lobby_for_run(data: &ro3_data::GameData, run: &Run) -> Option<i64> {
    let head = data.row("DungeonConfig", run.scene)?;
    let group = ro3_data::int(head, "_iGamePlayGroup");
    if group == 0 {
        return None;
    }
    data.table("DungeonConfig")
        .values()
        .filter(|row| {
            ro3_data::int(row, "_iGamePlayGroup") == group
                && ro3_data::int(row, "_iGamePlayType") == 19
                && ro3_data::int(row, "_iID") != run.scene
                && !data
                    .table("TaskConfig")
                    .values()
                    .any(|task| ro3_data::int(task, "_iDungeonID") == ro3_data::int(row, "_iID"))
        })
        .map(|row| ro3_data::int(row, "_iID"))
        .min()
}

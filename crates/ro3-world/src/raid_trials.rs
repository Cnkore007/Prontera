//! Authoritative raid-trial runtime. The first supported slice is Nasha's
//! static `stand` dance test; other upstream rules remain absent and fail closed.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::OnceLock;

use rand::rngs::StdRng;
use rand::seq::SliceRandom;
use rand::SeedableRng;
use ro3_proto::romsg::{
    ChatParamType, ChatParameter, MsgSource, SkillEndNotify, SkillInterruptedInfo,
    SystemBoardCastMsgNtf, UseInSkillInfo,
};
use serde::Deserialize;

use super::{aoi, boss_skills, msg_id, scripted};
use crate::{distance_xz, LoopState};

const TRIAL_TICK_MS: u64 = 500;
const TRIAL_GAP_MS: u64 = 6_000;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RaidDocument {
    version: u32,
    upstream: UpstreamRef,
    raids: BTreeMap<String, RaidScript>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UpstreamRef {
    repository: String,
    commit: String,
    path: String,
    key: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RaidScript {
    name: String,
    bosses: Vec<i32>,
    #[serde(rename = "evidence")]
    _evidence: Vec<String>,
    #[serde(rename = "guessed")]
    _guessed: Vec<String>,
    trials: Vec<RaidTrial>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
#[serde(rename_all = "camelCase")]
struct RaidTrial {
    name: String,
    start: TrialStart,
    tips: Vec<i32>,
    #[serde(default)]
    tip_param: String,
    window_ms: u64,
    boss: TrialBoss,
    objects: Vec<TrialObject>,
    rule: String,
    radius: f32,
    success: Option<TrialOutcome>,
    fail: TrialOutcome,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrialStart {
    #[serde(rename = "firstMs")]
    first_ms: u64,
    #[serde(default, rename = "everyMs")]
    every_ms: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrialBoss {
    hold: bool,
    show: i32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrialObject {
    npc: i32,
    at: TrialPlace,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrialPlace {
    points: Vec<i64>,
    #[serde(rename = "perPlayer")]
    per_player: u32,
    min: u32,
    max: u32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrialOutcome {
    who: String,
    #[serde(default, rename = "hpPercent")]
    hp_percent: u32,
    #[serde(default)]
    skill: i32,
    #[serde(default)]
    buff: i32,
    #[serde(default, rename = "buffMs")]
    buff_ms: u32,
    #[serde(default)]
    say: i32,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct RaidTrialCatalog {
    by_boss: HashMap<i32, RaidScript>,
}

impl RaidTrialCatalog {
    pub(crate) fn load() -> &'static Self {
        static CATALOG: OnceLock<RaidTrialCatalog> = OnceLock::new();
        CATALOG.get_or_init(|| {
            let document: RaidDocument = serde_json::from_str(include_str!("raid_trials.json"))
                .expect("embedded raid trial reconstruction is valid JSON");
            Self::from_document(&document).expect("embedded raid trial reconstruction is valid")
        })
    }

    fn from_document(document: &RaidDocument) -> Option<Self> {
        if document.version != 1
            || document.upstream.repository.is_empty()
            || document.upstream.commit.is_empty()
            || document.upstream.path.is_empty()
            || document.raids.is_empty()
        {
            return None;
        }
        let mut by_boss = HashMap::new();
        for script in document.raids.values() {
            if script.name.is_empty()
                || script.bosses.is_empty()
                || script.trials.len() != 1
                || script.bosses.iter().any(|boss| *boss <= 0)
                || !script.trials.iter().all(valid_trial)
            {
                return None;
            }
            for boss in &script.bosses {
                if by_boss.insert(*boss, script.clone()).is_some() {
                    return None;
                }
            }
        }
        if !document.raids.contains_key(&document.upstream.key) {
            return None;
        }
        Some(Self { by_boss })
    }

    pub(crate) fn for_boss(&self, npc: i32) -> Option<&RaidScript> {
        self.by_boss.get(&npc)
    }

    pub(crate) fn trial_skills(npc: i32) -> HashSet<i64> {
        let mut skills = HashSet::new();
        if let Some(script) = Self::load().for_boss(npc) {
            for trial in &script.trials {
                skills.insert(i64::from(trial.boss.show));
                add_outcome_skills(&mut skills, &trial.fail);
                if let Some(success) = &trial.success {
                    add_outcome_skills(&mut skills, success);
                }
            }
        }
        skills
    }
}

fn add_outcome_skills(skills: &mut HashSet<i64>, outcome: &TrialOutcome) {
    if outcome.skill > 0 {
        skills.insert(i64::from(outcome.skill));
    }
}

fn valid_trial(trial: &RaidTrial) -> bool {
    !trial.name.is_empty()
        && trial.start.first_ms > 0
        && !(trial.start.every_ms > 0 && trial.start.every_ms < 10_000)
        && trial.window_ms > 0
        && matches!(trial.tip_param.as_str(), "" | "countdown")
        && trial.rule == "stand"
        && trial.radius.is_finite()
        && trial.radius > 0.0
        && trial.boss.hold
        && trial.boss.show > 0
        && !trial.tips.is_empty()
        && trial.tips.iter().all(|tip| *tip > 0)
        && !trial.objects.is_empty()
        && trial.objects.iter().all(valid_object)
        && valid_outcome(&trial.fail, "failing")
        && trial
            .success
            .as_ref()
            .is_none_or(|success| valid_outcome(success, "passing"))
}

fn valid_object(object: &TrialObject) -> bool {
    let mut points = HashSet::new();
    object.npc > 0
        && !object.at.points.is_empty()
        && object.at.points.iter().all(|point| *point > 0)
        && object.at.points.iter().all(|point| points.insert(*point))
        && object.at.per_player > 0
        && object.at.min > 0
        && object.at.max >= object.at.min
}

fn valid_outcome(outcome: &TrialOutcome, who: &str) -> bool {
    outcome.who == who
        && outcome.hp_percent <= 100
        && (outcome.hp_percent == 0 || outcome.skill > 0)
        && (outcome.buff == 0 || outcome.buff_ms > 0)
        && outcome.say >= 0
}

#[derive(Debug, Clone)]
struct TrialRun {
    trial: RaidTrial,
    scene: i64,
    instance_id: i64,
    ends_at_ms: u64,
    actors: scripted::SceneActors,
    show_session_id: i64,
}

#[derive(Debug, Clone)]
pub(crate) struct RaidTrialRuntime {
    script: RaidScript,
    boss_uid: i64,
    scene: i64,
    engaged_at_ms: u64,
    next_due_ms: u64,
    quiet_until_ms: u64,
    next_tick_ms: u64,
    active: Option<TrialRun>,
}

impl RaidTrialRuntime {
    fn new(script: RaidScript, boss_uid: i64, scene: i64) -> Self {
        Self {
            script,
            boss_uid,
            scene,
            engaged_at_ms: 0,
            next_due_ms: u64::MAX,
            quiet_until_ms: 0,
            next_tick_ms: 0,
            active: None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct TrialParticipant {
    session_id: u64,
    role_id: i64,
    pos: [f32; 3],
}

impl LoopState {
    pub(crate) fn start_raid_trials_for_boss(
        &mut self,
        instance_id: i64,
        scene: i64,
        boss_uid: i64,
        npc: i32,
    ) {
        if self.completed_instances.contains(&instance_id)
            || self.raid_trials.contains_key(&instance_id)
        {
            return;
        }
        let Some(script) = RaidTrialCatalog::load().for_boss(npc).cloned() else {
            return;
        };
        self.raid_trials
            .insert(instance_id, RaidTrialRuntime::new(script, boss_uid, scene));
    }

    pub(crate) fn raid_trial_candidates(
        &self,
        scene: i64,
        instance_id: i64,
    ) -> Vec<aoi::Candidate> {
        self.raid_trials
            .get(&instance_id)
            .filter(|runtime| runtime.scene == scene)
            .and_then(|runtime| runtime.active.as_ref())
            .map(|run| self.scripted_actor_candidates(scene, &run.actors))
            .unwrap_or_default()
    }

    pub(crate) fn raid_trial_entity(
        &self,
        scene: i64,
        instance_id: i64,
        entity: aoi::Entity,
        now: u64,
    ) -> Option<ro3_proto::romsg::EntityBase> {
        let run = self.raid_trials.get(&instance_id)?.active.as_ref()?;
        let actor = scripted::actor_for_aoi_entity(&run.actors, entity)?;
        self.scripted_actor_entity(scene, &run.actors, actor, now)
    }

    pub(crate) fn tick_raid_trials(&mut self, now: u64) {
        let mut instance_ids = self.raid_trials.keys().copied().collect::<Vec<_>>();
        instance_ids.sort_unstable();
        for instance_id in instance_ids {
            let Some(checked) = self.raid_trials.get(&instance_id) else {
                continue;
            };
            if now < checked.next_tick_ms {
                continue;
            }
            if self.completed_instances.contains(&instance_id) {
                self.clear_raid_trials_for_instance(instance_id, now);
                continue;
            }
            let Some(mut runtime) = self.raid_trials.remove(&instance_id) else {
                continue;
            };
            runtime.next_tick_ms = now.saturating_add(TRIAL_TICK_MS);
            let boss = self.monsters.get(&runtime.boss_uid).cloned();
            let engaged = boss.as_ref().is_some_and(|unit| {
                unit.life == super::MonsterLife::Alive
                    && unit.hp > 0
                    && unit.target.is_some_and(|target| {
                        self.role_owner.get(&target).is_some_and(|session_id| {
                            self.sessions.get(session_id).is_some_and(|session| {
                                session.role.as_ref().is_some_and(|role| {
                                    !role.dead
                                        && !role.scene_loading
                                        && role.scene == runtime.scene
                                        && role.instance_id == instance_id
                                })
                            })
                        })
                    })
            });
            if !engaged {
                if let Some(run) = runtime.active.take() {
                    self.clear_raid_trial_run(&run, runtime.boss_uid, now);
                }
                runtime.engaged_at_ms = 0;
                runtime.next_due_ms = u64::MAX;
                self.raid_trials.insert(instance_id, runtime);
                continue;
            }
            if runtime.engaged_at_ms == 0 {
                runtime.engaged_at_ms = now;
                runtime.next_due_ms = runtime
                    .script
                    .trials
                    .iter()
                    .map(|trial| now.saturating_add(trial.start.first_ms))
                    .min()
                    .unwrap_or(u64::MAX);
            }
            if runtime
                .active
                .as_ref()
                .is_some_and(|run| now >= run.ends_at_ms)
            {
                self.end_raid_trial(&mut runtime, true, now);
            } else if runtime.active.is_none()
                && now >= runtime.next_due_ms
                && now >= runtime.quiet_until_ms
            {
                self.start_raid_trial(&mut runtime, now);
            }
            self.raid_trials.insert(instance_id, runtime);
        }
    }

    fn raid_trial_members(&self, instance_id: i64) -> Vec<u64> {
        let mut members = self
            .sessions
            .iter()
            .filter_map(|(session_id, session)| {
                let role = session.role.as_ref()?;
                (self.live_transports.contains(session_id)
                    && !session.self_pending
                    && role.instance_id == instance_id)
                    .then_some((role.row.id, *session_id))
            })
            .collect::<Vec<_>>();
        members.sort_by_key(|(role_id, _)| *role_id);
        members
            .into_iter()
            .map(|(_, session_id)| session_id)
            .collect()
    }

    fn raid_trial_participants(&self, instance_id: i64, scene: i64) -> Vec<TrialParticipant> {
        let mut participants = self
            .sessions
            .iter()
            .filter_map(|(session_id, session)| {
                if !self.live_transports.contains(session_id) || session.self_pending {
                    return None;
                }
                let role = session.role.as_ref()?;
                (!role.dead
                    && !role.scene_loading
                    && role.scene == scene
                    && role.instance_id == instance_id)
                    .then_some(TrialParticipant {
                        session_id: *session_id,
                        role_id: role.row.id,
                        pos: role.pos,
                    })
            })
            .collect::<Vec<_>>();
        participants.sort_by_key(|participant| participant.role_id);
        participants
    }

    fn validate_raid_trial(&self, scene: i64, trial: &RaidTrial) -> bool {
        let data = self.world_data.data();
        let map = self.world_data.map(scene);
        trial
            .tips
            .iter()
            .chain([&trial.fail.say])
            .chain(trial.success.as_ref().map(|outcome| &outcome.say))
            .all(|chat| *chat == 0 || data.row("ChatConfig", i64::from(*chat)).is_some())
            && data
                .row("SkillConfig", i64::from(trial.boss.show))
                .is_some()
            && (trial.fail.skill == 0
                || data
                    .row("SkillConfig", i64::from(trial.fail.skill))
                    .is_some())
            && (trial.success.as_ref().is_none_or(|success| {
                success.buff == 0 || data.row("BuffConfig", i64::from(success.buff)).is_some()
            }))
            && trial.objects.iter().all(|object| {
                data.row("NPCConfig", i64::from(object.npc))
                    .is_some_and(|row| ro3_data::int(row, "_iNPCType") == 4)
                    && object
                        .at
                        .points
                        .iter()
                        .all(|point| map.points.contains_key(point))
            })
    }

    fn start_raid_trial(&mut self, runtime: &mut RaidTrialRuntime, now: u64) {
        let Some(trial) = runtime.script.trials.first().cloned() else {
            return;
        };
        let participants = self.raid_trial_participants(
            self.monsters
                .get(&runtime.boss_uid)
                .map_or(0, |unit| unit.instance_id),
            runtime.scene,
        );
        if participants.is_empty() || !self.validate_raid_trial(runtime.scene, &trial) {
            return;
        }
        let Some(boss) = self.monsters.get(&runtime.boss_uid) else {
            return;
        };
        let instance_id = boss.instance_id;
        let boss_uid = boss.uid;
        let mut wanted = Vec::new();
        for object in &trial.objects {
            let mut points = object.at.points.clone();
            let seed = (boss_uid as u64).rotate_left(17) ^ now.rotate_left(31) ^ object.npc as u64;
            points.shuffle(&mut StdRng::seed_from_u64(seed));
            let count = (object.at.per_player as usize * participants.len())
                .clamp(object.at.min as usize, object.at.max as usize)
                .min(points.len());
            for point in points.into_iter().take(count) {
                wanted.push(scripted::SceneActor {
                    npc: object.npc,
                    point,
                    buffs: Vec::new(),
                    offset: [0.0, 0.0],
                    companion: false,
                });
            }
        }
        wanted.sort_by_key(|actor| actor.point);
        let mut actors = scripted::SceneActors::new();
        let resolver = scripted::LoopActorResolver {
            world_data: self.world_data.as_ref(),
            scene: runtime.scene,
        };
        if !actors.can_sync_runtime(&wanted, &resolver)
            || self
                .sync_scripted_actors(runtime.scene, instance_id, &mut actors, &wanted)
                .is_none()
        {
            return;
        }
        let ends_at_ms = now.saturating_add(trial.window_ms);
        runtime.next_due_ms = if trial.start.every_ms > 0 {
            ends_at_ms.saturating_add(trial.start.every_ms)
        } else {
            u64::MAX
        };
        runtime.active = Some(TrialRun {
            trial,
            scene: runtime.scene,
            instance_id,
            ends_at_ms,
            actors,
            show_session_id: 0,
        });
        for tip in &runtime.active.as_ref().unwrap().trial.tips {
            self.send_raid_trial_tip(instance_id, *tip, &runtime.active.as_ref().unwrap().trial);
        }
        let trial = runtime.active.as_ref().unwrap().trial.clone();
        if trial.boss.hold {
            if let Some(unit) = self.monsters.get_mut(&boss_uid) {
                unit.busy_until_ms = unit.busy_until_ms.max(ends_at_ms);
                unit.next_swing_ms = unit.next_swing_ms.max(ends_at_ms);
            }
            self.play_raid_trial_show(runtime.active.as_mut().unwrap(), boss_uid, now);
        }
    }

    fn send_raid_trial_tip(&mut self, instance_id: i64, tip: i32, trial: &RaidTrial) {
        let mut notice = SystemBoardCastMsgNtf {
            source: MsgSource::System as i32,
            chat_id: tip,
            ..Default::default()
        };
        if trial.tip_param == "countdown" {
            notice.param_list.insert(
                1,
                ChatParameter {
                    params: vec![(trial.window_ms.saturating_add(999) / 1000).to_string()],
                    r#type: ChatParamType::ChatParamString as i32,
                },
            );
        }
        for session_id in self.raid_trial_members(instance_id) {
            self.send_game(session_id, scripted::SYSTEM_BOARD_CAST_MSG, &notice);
        }
    }

    fn play_raid_trial_show(&mut self, run: &mut TrialRun, boss_uid: i64, now: u64) {
        let Some(boss) = self.monsters.get(&boss_uid) else {
            return;
        };
        let scene = boss.scene;
        let instance_id = boss.instance_id;
        let pos = boss.pos;
        let face = boss.face;
        let effect_level = self
            .world_data
            .data()
            .row("SkillConfig", i64::from(run.trial.boss.show))
            .map_or(0, |row| ro3_data::int(row, "_iSkillEffectLevel") as i32);
        self.cast_serial = self.cast_serial.saturating_add(1);
        run.show_session_id = self.cast_serial;
        let info = UseInSkillInfo {
            src_id: boss_uid,
            skill_id: run.trial.boss.show,
            target_pos: Some(ro3_proto::romsg::Vec3 {
                x: pos[0],
                y: pos[1],
                z: pos[2],
            }),
            face,
            session_id: run.show_session_id,
            skill_ms: run.trial.window_ms.min(i32::MAX as u64) as i32,
            start_time: now as i64,
            ..Default::default()
        };
        self.broadcast_entity_at_instance(
            scene,
            instance_id,
            aoi::Entity::Monster(boss_uid),
            pos,
            0,
            boss_skills::message_id_for_effect_level(effect_level),
            &info,
        );
    }

    fn end_raid_trial(&mut self, runtime: &mut RaidTrialRuntime, judge: bool, now: u64) {
        let Some(run) = runtime.active.take() else {
            return;
        };
        runtime.quiet_until_ms = now.saturating_add(TRIAL_GAP_MS);
        let boss = self.monsters.get(&runtime.boss_uid).cloned();
        let instance_id = run.instance_id;
        let boss_fights = boss.as_ref().is_some_and(|unit| {
            unit.life == super::MonsterLife::Alive
                && unit.hp > 0
                && unit.target.is_some()
                && !self.completed_instances.contains(&instance_id)
        });
        let participants = if judge && boss_fights {
            self.raid_trial_participants(instance_id, runtime.scene)
        } else {
            Vec::new()
        };
        let (passed, failing) = judge_stand_trial(&run, &participants);
        if judge && boss_fights {
            if !failing.is_empty() {
                self.apply_raid_trial_failure(runtime.boss_uid, &run.trial.fail, &failing);
            }
            if !passed.is_empty() {
                self.apply_raid_trial_success(
                    runtime.boss_uid,
                    run.trial.success.as_ref(),
                    &passed,
                    now,
                );
            }
        }
        self.clear_raid_trial_run(&run, runtime.boss_uid, now);
    }

    fn apply_raid_trial_failure(
        &mut self,
        boss_uid: i64,
        outcome: &TrialOutcome,
        failing: &[TrialParticipant],
    ) {
        let Some(boss) = self.monsters.get(&boss_uid) else {
            return;
        };
        let template = boss.template.clone();
        self.cast_serial = self.cast_serial.saturating_add(1);
        let session_id = self.cast_serial;
        for participant in failing {
            self.apply_monster_skill_hit_with_max_hp_basis_points(
                boss_uid,
                &template,
                outcome.skill,
                participant.role_id,
                session_id,
                outcome.hp_percent.saturating_mul(100),
                super::MonsterDebuffMode::Row,
            );
        }
        for participant in failing {
            if self
                .sessions
                .get(&participant.session_id)
                .and_then(|session| session.role.as_ref())
                .is_some_and(|role| !role.dead)
            {
                self.send_raid_trial_say(participant.session_id, outcome.say);
            }
        }
    }

    fn apply_raid_trial_success(
        &mut self,
        boss_uid: i64,
        outcome: Option<&TrialOutcome>,
        passed: &[TrialParticipant],
        now: u64,
    ) {
        let Some(outcome) = outcome else {
            return;
        };
        for participant in passed {
            let Some(session) = self.sessions.get(&participant.session_id) else {
                continue;
            };
            if session.role.as_ref().is_none_or(|role| role.dead) {
                continue;
            }
            if outcome.buff > 0 {
                self.add_raid_trial_buff(
                    participant.session_id,
                    outcome.buff,
                    outcome.buff_ms,
                    boss_uid,
                    now,
                );
            }
            self.send_raid_trial_say(participant.session_id, outcome.say);
        }
    }

    fn add_raid_trial_buff(
        &mut self,
        session_id: u64,
        config_id: i32,
        duration_ms: u32,
        source_id: i64,
        now: u64,
    ) {
        let data = self.world_data.data().clone();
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
                data.as_ref(),
                crate::BuffPlacement {
                    config_id,
                    duration_ms: i64::from(duration_ms),
                    source_id,
                    ..Default::default()
                },
                &mut self.buff_serial,
                now,
            )
        };
        if !change.removed.is_empty() {
            self.publish_buff_removed(session_id, &change.removed);
        }
        if let Some(buff) = &change.added {
            self.publish_buff_added(session_id, buff);
        }
        self.rebuild_player_properties(session_id);
        self.publish_player_stats(session_id, false);
    }

    fn send_raid_trial_say(&mut self, session_id: u64, chat: i32) {
        if chat <= 0 {
            return;
        }
        self.send_game(
            session_id,
            scripted::SYSTEM_BOARD_CAST_MSG,
            &SystemBoardCastMsgNtf {
                source: MsgSource::System as i32,
                chat_id: chat,
                ..Default::default()
            },
        );
    }

    fn clear_raid_trial_run(&mut self, run: &TrialRun, boss_uid: i64, now: u64) {
        if run.show_session_id > 0 {
            if let Some(boss) = self.monsters.get(&boss_uid) {
                let scene = boss.scene;
                let instance_id = boss.instance_id;
                let pos = boss.pos;
                self.broadcast_entity_at_instance(
                    scene,
                    instance_id,
                    aoi::Entity::Monster(boss_uid),
                    pos,
                    0,
                    msg_id::SKILL_END,
                    &SkillEndNotify {
                        src_id: boss_uid,
                        session_id: run.show_session_id,
                        r#type: ro3_proto::romsg::skill_end_notify::SkillEndType::Interrupted
                            as i32,
                        clear_effect: true,
                        interrupted_info: Some(SkillInterruptedInfo {
                            r#type:
                                ro3_proto::romsg::skill_interrupted_info::SkillInterruptType::State
                                    as i32,
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                );
            }
        }
        let mut actors = run.actors.clone();
        self.destroy_scripted_actors(run.scene, run.instance_id, &mut actors);
        if run.trial.boss.hold {
            if let Some(unit) = self.monsters.get_mut(&boss_uid) {
                unit.busy_until_ms = now;
                unit.next_swing_ms = unit.next_swing_ms.min(now);
            }
        }
    }

    pub(crate) fn clear_raid_trials_for_instance(&mut self, instance_id: i64, now: u64) {
        let Some(mut runtime) = self.raid_trials.remove(&instance_id) else {
            return;
        };
        if let Some(run) = runtime.active.take() {
            self.clear_raid_trial_run(&run, runtime.boss_uid, now);
        }
    }
}

fn judge_stand_trial(
    run: &TrialRun,
    participants: &[TrialParticipant],
) -> (Vec<TrialParticipant>, Vec<TrialParticipant>) {
    let circles = run
        .actors
        .active()
        .iter()
        .filter_map(|actor| {
            run.actors
                .placement(actor.uid)
                .map(|placement| placement.pos)
        })
        .collect::<Vec<_>>();
    participants.iter().fold(
        (Vec::new(), Vec::new()),
        |(mut passed, mut failing), participant| {
            if circles
                .iter()
                .any(|pos| distance_xz(*pos, participant.pos) <= run.trial.radius)
            {
                passed.push(*participant);
            } else {
                failing.push(*participant);
            }
            (passed, failing)
        },
    )
}

pub(crate) fn exclude_trial_skills(
    book: std::sync::Arc<ro3_data::boss_skills::BossSkillBook>,
    npc: i32,
) -> std::sync::Arc<ro3_data::boss_skills::BossSkillBook> {
    let excluded = RaidTrialCatalog::trial_skills(npc);
    if excluded.is_empty() {
        return book;
    }
    let mut book = book;
    std::sync::Arc::make_mut(&mut book)
        .skills
        .retain(|skill| !excluded.contains(&skill.id));
    book
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use prost::Message;
    use ro3_data::boss_skills::{BossSkill, BossSkillArea, BossSkillBook};
    use ro3_proto::romsg::SkillHitInfo;
    use serde_json::json;
    use tokio::sync::mpsc;

    use super::*;
    use crate::tests::{chat_outputs, dungeon_progress_state, TestRoot};
    use crate::{attr, set_or_add_property, WorldData};

    const INSTANCE: i64 = 9008;
    const SCENE: i64 = 20222;
    const BOSS: i32 = 14740100;
    const CIRCLE: i32 = 14740002;
    const SHOW: i32 = 14744200;
    const FAIL: i32 = 14740500;
    const SUCCESS: i32 = 14742501;

    fn write_json(root: &std::path::Path, name: &str, value: serde_json::Value) {
        std::fs::write(
            root.join("data/config").join(name),
            serde_json::to_vec(&value).unwrap(),
        )
        .unwrap();
    }

    async fn trial_state() -> (LoopState, mpsc::Receiver<ro3_net::Outbound>, TestRoot, i64) {
        let (mut state, mut rx, cleanup) = dungeon_progress_state().await;
        let root = cleanup.0.clone();
        write_json(
            &root,
            "NPCConfig.json",
            json!({
                "7010001": {"_iID":7010001,"_iNPCType":2,"_kName":[1],"_iCamp":1,"_iInteractID":[8,9]},
                "14740100": {"_iID":14740100,"_iNPCType":1,"_iNPCSubType":3,"_iLevel":80,"_iAttribute":9002,"_iAI":20000001,"_iCamp":2,"_iElement":3,"_iRace":1,"_iSize":1,"_iSpeed":0,"_kSkills":[600101,14744200,14740500]},
                "14740002": {"_iID":14740002,"_iNPCType":4,"_iLevel":1,"_iCamp":1}
            }),
        );
        write_json(
            &root,
            "AttriMonsterConfig.json",
            json!({"9002":{"_iID":9002,"_kAttri":[[101,100000],[102,1000],[103,100],[104,100],[105,50],[106,50],[109,100],[110,50],[111,0],[112,0],[113,0],[116,0]]}}),
        );
        write_json(
            &root,
            "AIConfig.json",
            json!({"20000001":{"_iID":20000001,"_iRoamDis":0,"_iRoamTime":2000,"_iViewRange":800,"_iChaseDistance":1800}}),
        );
        write_json(
            &root,
            "SkillConfig.json",
            json!({
                "600101": {"_iID":600101,"_iBasicType":1,"_iIsNormalAtk":1,"_iDmgType":1,"_iRangeType":1,"_iRelease":1,"_iDistanceMax":300,"_iSkillID":600101,"_iActionTime":500,"_iCD":1500,"_kDamageParam1":[100]},
                "14744200": {"_iID":14744200,"_iBasicType":1,"_iDmgType":1,"_iRangeType":1,"_iRelease":1,"_iDistanceMax":100,"_iSkillID":14744200,"_iActionTime":14660,"_iCD":999999,"_iScriptShow":1,"_iSkillEffectLevel":0,"_kDamageParam1":[0]},
                "14740500": {"_iID":14740500,"_iBasicType":1,"_iDmgType":1,"_iRangeType":1,"_iRelease":1,"_iDistanceMax":100,"_iSkillID":14740500,"_iActionTime":500,"_iCD":999999,"_iScriptShow":1,"_iSkillEffectLevel":0,"_kDamageParam1":[0]}
            }),
        );
        write_json(
            &root,
            "BuffConfig.json",
            json!({"14742501":{"_iID":14742501,"_iBuffID":14742501,"_iTime":30000,"_iStackType":0}}),
        );
        write_json(
            &root,
            "ChatConfig.json",
            json!({
                "4618":{"_iID":4618,"_iTime":4000},
                "4611":{"_iID":4611,"_iTime":15000},
                "4616":{"_iID":4616,"_iTime":4000},
                "4615":{"_iID":4615,"_iTime":4000}
            }),
        );
        let map_path = root.join("data/sceneeditor/map_b.json");
        let mut map: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&map_path).unwrap()).unwrap();
        map["m_kAllPoints"]["1"] = json!({
            "position": {"x":400.0,"y":0.0,"z":500.0},
            "direction": 0.0
        });
        for point in 601..=623 {
            map["m_kAllPoints"][point.to_string()] = json!({
                "position": {"x":401.0 + ((point - 601) % 8) as f64 * 10.0,"y":0.0,"z":501.0 + ((point - 601) / 8) as f64 * 10.0},
                "direction": 0.0
            });
        }
        std::fs::write(map_path, serde_json::to_vec(&map).unwrap()).unwrap();
        state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
            root.join("data"),
        ))));
        state.monster_templates.clear();
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        {
            let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
            role.scene = SCENE;
            role.row.scene_entry = SCENE;
            role.instance_id = INSTANCE;
            role.pos = [400.0, 0.0, 500.0];
            role.scene_loading = false;
            role.dead = false;
            role.hp = 1_000;
            set_or_add_property(&mut role.properties, attr::MAX_HP, 1_000);
            set_or_add_property(&mut role.properties, attr::HP, 1_000);
        }
        state.role_owner.insert(role_id, 1);
        state.live_transports.insert(1);
        state.join_scene(1);
        let _ = chat_outputs(&mut rx);
        let template = ro3_data::MonsterTemplate::resolve(state.world_data.data(), BOSS).unwrap();
        let boss = state.spawn_monster(
            SCENE,
            INSTANCE,
            template,
            ro3_data::SpawnPoint {
                id: 1,
                x: 400.0,
                y: 0.0,
                z: 500.0,
                face: 0.0,
                config_id: BOSS,
            },
            -1,
            0,
        );
        state.monsters.get_mut(&boss.uid).unwrap().target = Some(role_id);
        state.start_raid_trials_for_boss(INSTANCE, SCENE, boss.uid, BOSS);
        state.sync_aoi(1, false);
        let _ = chat_outputs(&mut rx);
        (state, rx, cleanup, boss.uid)
    }

    fn start_at(state: &mut LoopState, now: u64) {
        state.tick_raid_trials(now);
        state.tick_raid_trials(now + 25_000);
    }

    fn active_run(state: &LoopState) -> &TrialRun {
        state.raid_trials[&INSTANCE].active.as_ref().unwrap()
    }

    fn book_skill(id: i64) -> BossSkill {
        BossSkill {
            id,
            logic: String::new(),
            cd_ms: 0,
            chant_ms: 0,
            action_ms: 0,
            public_cd_ms: 0,
            from_phase: 0,
            to_phase: 0,
            once: false,
            area: BossSkillArea::Target,
            radius_m: 0.0,
            reach_m: 0.0,
            damages: false,
            hits_players: false,
            self_buffs: Vec::new(),
            hostile_buffs: Vec::new(),
            summon_npc: 0,
            summon_count: 0,
            summon_life_ms: 0,
            summon_blast: 0,
            ground_npc: 0,
            ground_life_ms: 0,
            ground_blast: 0,
            hit_ms: Vec::new(),
            ground_warnings: Vec::new(),
            hit_rings: Vec::new(),
            charge_effect: 0,
            charge_ms: 0,
            push_effect: 0,
            push_ms: 0,
            push_distance: 0.0,
        }
    }

    #[test]
    fn catalog_loads_only_the_supported_nasha_slice_and_excludes_owned_skills() {
        let catalog = RaidTrialCatalog::load();
        for boss in [14740100, 14740000, 14740200] {
            let script = catalog.for_boss(boss).unwrap();
            assert_eq!(script.trials.len(), 1);
            assert_eq!(script.trials[0].name, "Dance test");
            assert_eq!(script.trials[0].rule, "stand");
        }
        assert!(catalog.for_boss(14720026).is_none());
        assert_eq!(
            RaidTrialCatalog::trial_skills(BOSS),
            HashSet::from([i64::from(SHOW), i64::from(FAIL)])
        );
        let book = Arc::new(BossSkillBook {
            family: "test".into(),
            skills: vec![book_skill(i64::from(SHOW)), book_skill(600101)],
            phases: 1,
            phase_hp_bp: Vec::new(),
        });
        let filtered = exclude_trial_skills(book, BOSS);
        assert_eq!(
            filtered
                .skills
                .iter()
                .map(|skill| skill.id)
                .collect::<Vec<_>>(),
            vec![600101]
        );
    }

    #[test]
    fn catalog_rejects_unsupported_rules_and_duplicate_bosses() {
        let mut document: RaidDocument =
            serde_json::from_str(include_str!("raid_trials.json")).unwrap();
        document.raids.get_mut("nasha").unwrap().trials[0].rule = "avoid".into();
        assert!(RaidTrialCatalog::from_document(&document).is_none());

        let mut document: RaidDocument =
            serde_json::from_str(include_str!("raid_trials.json")).unwrap();
        let duplicate = document.raids["nasha"].clone();
        document.raids.insert("duplicate".into(), duplicate);
        assert!(RaidTrialCatalog::from_document(&document).is_none());
    }

    #[tokio::test]
    async fn dance_test_places_trigger_circles_and_holds_the_boss_with_countdown_tips() {
        let (mut state, mut rx, _cleanup, boss_uid) = trial_state().await;
        start_at(&mut state, 1_000);
        let run = active_run(&state);
        assert_eq!(run.actors.active().len(), 1);
        let actor = run.actors.active()[0].clone();
        assert_eq!(actor.kind, scripted::ActorKind::Trigger);
        assert_eq!(actor.kind.entity_type(), 4);
        assert_eq!(state.monsters[&boss_uid].busy_until_ms, 41_000);
        let frames = chat_outputs(&mut rx);
        let tips = frames
            .iter()
            .filter(|(id, _)| *id == scripted::SYSTEM_BOARD_CAST_MSG)
            .map(|(_, body)| SystemBoardCastMsgNtf::decode(body.as_slice()).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            tips.iter().map(|tip| tip.chat_id).collect::<Vec<_>>(),
            vec![4618, 4611]
        );
        assert_eq!(tips[1].param_list[&1].params, vec!["15"]);
        assert!(frames.iter().any(|(id, body)| {
            *id == msg_id::USE_IN_SKILL
                && UseInSkillInfo::decode(body.as_slice())
                    .map(|show| {
                        show.src_id == boss_uid && show.skill_id == SHOW && show.skill_ms == 15_000
                    })
                    .unwrap_or(false)
        }));
        let base = state
            .raid_trial_entity(SCENE, INSTANCE, aoi::Entity::Npc(actor.uid as i64), 26_000)
            .unwrap();
        assert_eq!(base.entity_type, 4);
        assert_eq!(base.entity_template_id, CIRCLE as u64);
    }

    #[tokio::test]
    async fn dancer_inside_a_circle_gets_perfect_state_and_the_circle_is_cleaned_up() {
        let (mut state, mut rx, _cleanup, boss_uid) = trial_state().await;
        start_at(&mut state, 1_000);
        let circle = active_run(&state)
            .actors
            .placement(active_run(&state).actors.active()[0].uid)
            .unwrap()
            .pos;
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = circle;
        let _ = chat_outputs(&mut rx);
        state.tick_raid_trials(41_000);
        let role = state.sessions[&1].role.as_ref().unwrap();
        assert_eq!(role.hp, crate::property_value(&role.properties, attr::HP));
        assert!(role.buffs.iter().any(|buff| buff.config_id == SUCCESS));
        assert!(state.raid_trials[&INSTANCE].active.is_none());
        assert_eq!(state.monsters[&boss_uid].busy_until_ms, 41_000);
        let frames = chat_outputs(&mut rx);
        assert!(frames.iter().any(|(id, body)| {
            *id == scripted::SYSTEM_BOARD_CAST_MSG
                && SystemBoardCastMsgNtf::decode(body.as_slice())
                    .map(|say| say.chat_id == 4616)
                    .unwrap_or(false)
        }));
        assert!(frames.iter().any(|(id, body)| {
            *id == msg_id::SYNC_AOI_VIEW
                && ro3_proto::romsg::AoIViewChangeData::decode(body.as_slice())
                    .map(|leave| !leave.leave_aoi.is_empty())
                    .unwrap_or(false)
        }));
        assert!(!frames.iter().any(|(id, _)| *id == msg_id::SKILL_HIT));
    }

    #[tokio::test]
    async fn dancer_outside_every_circle_takes_thirty_five_percent_of_max_hp() {
        let (mut state, mut rx, _cleanup, boss_uid) = trial_state().await;
        start_at(&mut state, 1_000);
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [380.0, 0.0, 520.0];
        let _ = chat_outputs(&mut rx);
        state.tick_raid_trials(41_000);
        let role = state.sessions[&1].role.as_ref().unwrap();
        assert_eq!(role.hp, 650);
        assert!(!role.buffs.iter().any(|buff| buff.config_id == SUCCESS));
        assert_eq!(state.monsters[&boss_uid].busy_until_ms, 41_000);
        let frames = chat_outputs(&mut rx);
        assert!(frames.iter().any(|(id, body)| {
            *id == msg_id::SKILL_HIT
                && SkillHitInfo::decode(body.as_slice())
                    .map(|hit| {
                        hit.src_id == boss_uid
                            && hit.skill_id == FAIL
                            && hit.dsts.iter().any(|dst| dst.damage == 350)
                    })
                    .unwrap_or(false)
        }));
        assert!(frames.iter().any(|(id, body)| {
            *id == scripted::SYSTEM_BOARD_CAST_MSG
                && SystemBoardCastMsgNtf::decode(body.as_slice())
                    .map(|say| say.chat_id == 4615)
                    .unwrap_or(false)
        }));
    }

    #[tokio::test]
    async fn disengage_cancels_without_a_verdict_and_reengagement_restarts_the_clock() {
        let (mut state, mut rx, _cleanup, boss_uid) = trial_state().await;
        start_at(&mut state, 1_000);
        let _ = chat_outputs(&mut rx);
        state.monsters.get_mut(&boss_uid).unwrap().target = None;
        state.tick_raid_trials(26_500);
        assert!(state.raid_trials[&INSTANCE].active.is_none());
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().hp, 1_000);
        assert!(!state.sessions[&1]
            .role
            .as_ref()
            .unwrap()
            .buffs
            .iter()
            .any(|buff| buff.config_id == SUCCESS));
        assert_eq!(state.monsters[&boss_uid].busy_until_ms, 26_500);
        assert!(!chat_outputs(&mut rx)
            .iter()
            .any(|(id, _)| *id == msg_id::SKILL_HIT));

        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        state.monsters.get_mut(&boss_uid).unwrap().target = Some(role_id);
        state.tick_raid_trials(27_000);
        let runtime = &state.raid_trials[&INSTANCE];
        assert_eq!(runtime.engaged_at_ms, 27_000);
        assert_eq!(runtime.next_due_ms, 52_000);
    }

    #[tokio::test]
    async fn missing_client_data_refuses_the_trial_without_partial_objects_or_tips() {
        let (mut state, mut rx, cleanup, _) = trial_state().await;
        let root = cleanup.0.clone();
        write_json(
            &root,
            "ChatConfig.json",
            json!({"4611":{"_iID":4611,"_iTime":15000}}),
        );
        state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
            root.join("data"),
        ))));
        start_at(&mut state, 1_000);
        assert!(state.raid_trials[&INSTANCE].active.is_none());
        assert!(chat_outputs(&mut rx).is_empty());
    }

    #[tokio::test]
    async fn late_aoi_sync_receives_the_active_trigger_circle() {
        let (mut state, mut rx, _cleanup, _) = trial_state().await;
        start_at(&mut state, 1_000);
        let run = active_run(&state);
        let actor = run.actors.active()[0].clone();
        let circle = run.actors.placement(actor.uid).unwrap().pos;
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [1_000.0, 0.0, 1_000.0];
        state.sync_aoi(1, false);
        let _ = chat_outputs(&mut rx);
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = circle;
        state.sync_aoi(1, false);
        let frames = chat_outputs(&mut rx);
        assert!(frames.iter().any(|(id, body)| {
            *id == msg_id::SYNC_AOI_VIEW
                && ro3_proto::romsg::AoIViewChangeData::decode(body.as_slice())
                    .map(|view| {
                        view.bases
                            .iter()
                            .any(|base| base.uuid == actor.uid && base.entity_type == 4)
                    })
                    .unwrap_or(false)
        }));
    }

    #[tokio::test]
    async fn multi_dungeon_boss_spawn_starts_the_supported_raid_runtime() {
        let (mut state, _rx, cleanup, _) = trial_state().await;
        let root = cleanup.0.clone();
        write_json(
            &root,
            "TenGameplayBossConfig.json",
            json!({"200":{"_iID":200,"_iBoss":BOSS}}),
        );
        state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
            root.join("data"),
        ))));
        state.monster_templates.clear();
        state.monsters.clear();
        state.instance_monsters.clear();
        state.raid_trials.clear();
        state.instance_init.insert(
            INSTANCE,
            ro3_proto::romsg::MultiDungeonInitData {
                multi_dungeon_id: 100,
                mark_id: 1,
                ..Default::default()
            },
        );
        state.spawn_instance_boss(SCENE, INSTANCE);
        let runtime = state.raid_trials.get(&INSTANCE).unwrap();
        let boss = state.monsters.get(&runtime.boss_uid).unwrap();
        assert_eq!(boss.template.npc_id, BOSS);
        assert!(boss.boss_rotation.is_none());
    }
}

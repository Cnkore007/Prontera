//! Nightmare's third-stage Chaos Court.
//!
//! Upstream `ChaosCourtService*.cs`. Skill rows supply shows, warnings and
//! action times; phase thresholds, rotations and hit geometry are inferred.

use std::collections::HashSet;

use rand::{rngs::StdRng, seq::SliceRandom, Rng, SeedableRng};
use ro3_data::{int, MapPoint};
use ro3_proto::romsg::{
    AoIProperty, AoiAttrChange, MsgSource, SkillEffectDisplayNotify, SkillStartMoveNotify,
    SystemBoardCastMsgNtf, UseInSkillInfo,
};

use super::guild_challenge::Run;
use super::guild_challenge_whale::{DOUBLE_JUMP_BUFF, LOPE_BUFF, TRANSFORM_MARK};
use crate::{msg_id, scripted};

pub(super) const BOSS_NPC: i32 = 6_020_004;
const BAGPIPE_REACH: f32 = 30.0;
const BAGPIPE_TARGETS: usize = 10;
const ALMAGIA_NPC: i32 = 6_020_005;
const STATUES: [i32; 2] = [6_020_011, 6_020_012];
const NOTE_NPCS: [i32; 2] = [6_020_013, 6_020_014];
const JELLY_NPC: i32 = 6_020_023;
const FIELD_NPC: i32 = 6_020_016;
const MUSIC_BOX_NPCS: [i32; 3] = [6_020_017, 6_020_018, 6_020_021];
const LIGHT_NPC: i32 = 6_020_022;
const RING_NPC: i32 = 6_020_015;
const RED_BUFF: i32 = 6_000_102;
const BLUE_BUFF: i32 = 6_000_303;
const PULL_BUFF: i32 = 6_205_201;
const PUSH_BUFF: i32 = 6_205_301;
const FIELD_RADIUS: f32 = 7.0;
const COURT_EDGE: f32 = 45.0;
const MEMORY_CIRCLE: f32 = 15.0;
const MEMORY_RING_OUTER: f32 = 50.0;
const BLACKHOLE_RADIUS: f32 = 11.0;
const MOVE_GAP_MS: u64 = 3_000;
const NOTE_LIFE_MS: u64 = 15_000;
const NOTE_BURST_MS: u64 = 15_000;
const JELLY_MS: u64 = 8_000;
const MEMORY_STEP_MS: u64 = 1_500;
const REPLAY_STEP_MS: u64 = 2_000;
const PILLAR_ROUNDS: usize = 8;
const PILLAR_ROUND_MS: u64 = 5_000;
const WAVE_LEAD_MS: u64 = 2_000;
const RING_AFTER_WAVE_MS: u64 = 1_000;
const PHASE_BP: [i32; 2] = [7_000, 4_000];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Move {
    Piccolo(i32),
    Laser(i32),
    Statues(i32),
    Memory(i32, i32),
    Drum(i32),
    Notes,
    KunSuck,
    Jellyfish,
    KunSpit,
    Blink(i32),
    Spotlight(i32),
    Shockwaves(i32),
    MusicBox,
    KunDive,
    KunVortex,
    Bagpipe,
}

#[derive(Debug, Clone)]
pub(super) struct Scheduled {
    pub at_ms: u64,
    pub serial: u64,
    pub action: Action,
}

#[derive(Debug, Clone)]
pub(super) enum Action {
    Hit {
        caster: i64,
        skill: i32,
        shape: Shape,
        at: [f32; 3],
        face: f32,
        show_point: i32,
    },
    Warn {
        caster: i64,
        effect: i32,
        skill: i32,
        at: [f32; 3],
        face: f32,
        target: i64,
    },
    Gfx {
        caster: i64,
        effect: i32,
        skill: i32,
        at: [f32; 3],
        face: f32,
    },
    Blink {
        caster: i64,
        skill: i32,
        to: [f32; 3],
    },
    Blast {
        caster: i64,
        skill: i32,
        at: [f32; 3],
        radius: f32,
    },
    NotesBurst,
    MusicBoxRound,
    BagpipeHit {
        caster: i64,
        skill: i32,
    },
    Clear(Vec<i64>),
    NoteAttack {
        note: i64,
        skill: i32,
    },
    Show {
        unit: i64,
        skill: i32,
    },
    CloseLopeWindow,
    WaveRing {
        at: [f32; 3],
    },
    NextPhase {
        next_phase: usize,
    },
}

#[derive(Debug, Clone, Copy)]
pub(super) enum Shape {
    Circle { radius: f32 },
    Ring { inner: f32, outer: f32 },
    Rect { length: f32, width: f32 },
    Half { face: f32 },
    OutsideLights,
    OutsideField,
    Edge,
    Centre,
    NotLopeAir,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MarkShape {
    Half,
    Circle,
    Ring,
}

#[derive(Debug, Clone, Copy)]
struct MemoryMark {
    shape: MarkShape,
    face: f32,
    mark: i32,
    fall: i32,
    hit: i32,
}

const MEMORY_MARKS: [MemoryMark; 6] = [
    MemoryMark {
        shape: MarkShape::Half,
        face: 0.0,
        mark: 6_200_701,
        fall: 6_200_704,
        hit: 6_201_501,
    },
    MemoryMark {
        shape: MarkShape::Half,
        face: 180.0,
        mark: 6_200_701,
        fall: 6_200_704,
        hit: 6_201_601,
    },
    MemoryMark {
        shape: MarkShape::Half,
        face: 90.0,
        mark: 6_200_701,
        fall: 6_200_704,
        hit: 6_201_701,
    },
    MemoryMark {
        shape: MarkShape::Half,
        face: 270.0,
        mark: 6_200_701,
        fall: 6_200_704,
        hit: 6_201_801,
    },
    MemoryMark {
        shape: MarkShape::Circle,
        face: 0.0,
        mark: 6_200_703,
        fall: 6_200_705,
        hit: 6_201_901,
    },
    MemoryMark {
        shape: MarkShape::Ring,
        face: 0.0,
        mark: 6_200_702,
        fall: 6_200_706,
        hit: 6_202_001,
    },
];

#[derive(Debug, Clone)]
pub(super) struct ChaosRun {
    pub boss: i64,
    pub phase: usize,
    pub next: usize,
    pub busy_until_ms: u64,
    pub transition: bool,
    pub almagia: Option<i64>,
    pub statues: Vec<i64>,
    pub script_units: HashSet<i64>,
    pub summoned: Vec<i64>,
    pub red: HashSet<u64>,
    pub blue: HashSet<u64>,
    pub red_roles: HashSet<i64>,
    pub blue_roles: HashSet<i64>,
    pub serial: u64,
    pub rng: StdRng,
    pub scheduled: Vec<Scheduled>,
    pub lope_until_ms: u64,
    pub forms: std::collections::HashMap<u64, i64>,
    pub boss_rotation: Option<crate::boss_skills::BossRotation>,
    pub boss_skills: Option<crate::boss_skills::BossPhaseOpener>,
}

impl ChaosRun {
    pub fn new(boss: i64, now: u64) -> Self {
        Self {
            boss,
            phase: 0,
            next: 0,
            busy_until_ms: now,
            transition: false,
            almagia: None,
            statues: Vec::new(),
            script_units: HashSet::new(),
            summoned: Vec::new(),
            red: HashSet::new(),
            blue: HashSet::new(),
            red_roles: HashSet::new(),
            blue_roles: HashSet::new(),
            serial: 0,
            rng: StdRng::seed_from_u64(0x6368_616f_732f_636f ^ (boss as u64).rotate_left(17) ^ now),
            scheduled: Vec::new(),
            lope_until_ms: 0,
            forms: std::collections::HashMap::new(),
            boss_rotation: None,
            boss_skills: None,
        }
    }

    pub fn shuffle<T>(&mut self, values: &mut [T]) {
        values.shuffle(&mut self.rng);
    }

    pub fn index(&mut self, len: usize) -> usize {
        if len == 0 {
            0
        } else {
            self.rng.gen_range(0..len)
        }
    }

    fn floor(&self, max_hp: i64) -> i64 {
        self.floor_for_phase(self.phase, max_hp)
    }

    fn floor_for_phase(&self, phase: usize, max_hp: i64) -> i64 {
        PHASE_BP.get(phase).map_or(0, |bp| {
            (max_hp.saturating_mul(i64::from(*bp)) / 10_000).max(1)
        })
    }

    pub(super) fn rotation(&self) -> &'static [Move] {
        match self.phase {
            0 => &[
                Move::Piccolo(6_200_401),
                Move::Laser(6_205_801),
                Move::Statues(6_205_501),
                Move::Memory(6_206_501, 6_206_601),
                Move::Drum(6_206_101),
                Move::Notes,
                Move::KunSuck,
                Move::Shockwaves(6_204_001),
                Move::Bagpipe,
            ],
            1 => &[
                Move::Piccolo(6_207_701),
                Move::Laser(6_205_901),
                Move::Statues(6_205_601),
                Move::Memory(6_206_701, 6_206_801),
                Move::Drum(6_206_201),
                Move::Notes,
                Move::Jellyfish,
                Move::KunSpit,
                Move::Blink(6_207_001),
                Move::Spotlight(6_204_401),
                Move::Blink(6_207_201),
                Move::Shockwaves(6_203_801),
                Move::Shockwaves(6_203_901),
                Move::Bagpipe,
            ],
            _ => &[
                Move::Piccolo(6_207_801),
                Move::Laser(6_206_001),
                Move::Statues(6_205_701),
                Move::Memory(6_202_301, 6_202_401),
                Move::Drum(6_206_301),
                Move::Notes,
                Move::Blink(6_207_001),
                Move::MusicBox,
                Move::Spotlight(6_206_401),
                Move::Blink(6_207_201),
                Move::KunDive,
                Move::Shockwaves(6_207_301),
                Move::Shockwaves(6_207_401),
                Move::KunVortex,
                Move::Bagpipe,
            ],
        }
    }
}

fn skill_ms(data: &ro3_data::GameData, skill: i32) -> u64 {
    data.row("SkillConfig", i64::from(skill))
        .map(|row| int(row, "_iActionTime").max(0) as u64)
        .unwrap_or(0)
}

fn warning_shape(
    data: &ro3_data::GameData,
    effect: i32,
) -> ro3_data::boss_skill_effects::BossSkillWarningShape {
    ro3_data::boss_skill_effects::warning_shape(data, i64::from(effect)).unwrap_or(
        ro3_data::boss_skill_effects::BossSkillWarningShape {
            duration_ms: 2_000,
            radius: 0.0,
            inner: 0.0,
            outer: 0.0,
            length: 0.0,
            width: 0.0,
        },
    )
}

impl crate::LoopState {
    pub(super) fn chaos_court_boss(&self, run: &Run) -> Option<i64> {
        self.monsters
            .values()
            .find(|unit| {
                unit.instance_id == run.id
                    && unit.scene == run.scene
                    && unit.life == crate::MonsterLife::Alive
                    && unit.template.npc_id == BOSS_NPC
            })
            .map(|unit| unit.uid)
    }

    pub(super) fn begin_guild_challenge_chaos_court(&mut self, run_id: i64) {
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        if run.scene != 3_011_110 {
            return;
        }
        let Some(boss) = self.chaos_court_boss(&run) else {
            return;
        };
        let now = crate::now_ms();
        let runtime = ChaosRun::new(boss, now);
        self.chaos_court_runs.insert(run_id, runtime);
        let map = self.world_data.map(run.scene);
        let rows = self
            .world_data
            .data()
            .table("NpcLevelPointRespawnConfig")
            .values()
            .filter(|row| int(row, "_iMapid") == run.scene && int(row, "_iLevel") == -1)
            .filter_map(|row| {
                let npc = int(row, "_iNpcid") as i32;
                let point = int(row, "_iRespawnpointid");
                if npc != ALMAGIA_NPC && !STATUES.contains(&npc) {
                    return None;
                }
                let at = map.points.get(&point).copied()?;
                Some((npc, point, at))
            })
            .collect::<Vec<_>>();
        drop(map);
        for (npc, point, at) in rows {
            if let Some(uid) = self.chaos_spawn_unit(run_id, npc, point, at, false, true) {
                if let Some(current) = self.chaos_court_runs.get_mut(&run_id) {
                    if npc == ALMAGIA_NPC {
                        current.almagia = Some(uid);
                    } else {
                        current.statues.push(uid);
                    }
                }
            }
        }
        if let Some(unit) = self.monsters.get_mut(&boss) {
            let runtime = self.chaos_court_runs.get_mut(&run_id).unwrap();
            runtime.boss_rotation = unit.boss_rotation.take();
            runtime.boss_skills = unit.boss_skills.take();
        }
        self.chaos_court_say(run_id, 6_200_009);
    }

    fn chaos_spawn_unit(
        &mut self,
        run_id: i64,
        npc: i32,
        point: i64,
        at: MapPoint,
        fights: bool,
        persistent: bool,
    ) -> Option<i64> {
        let run = self.guild_challenge.runs.get(&run_id)?.clone();
        let template = self.monster_template(npc)?;
        let mut unit = self.spawn_monster(
            run.scene,
            run_id,
            template,
            crate::SpawnPoint {
                id: i32::try_from(point).unwrap_or(0),
                x: at.x,
                y: at.y,
                z: at.z,
                face: at.face,
                config_id: npc,
            },
            -1,
            0,
        );
        let uid = unit.uid;
        if !fights {
            unit.scripted_idle = true;
            unit.control.forbidden |= crate::forbidden_mask(1);
        }
        self.monsters.insert(uid, unit);
        let runtime = self.chaos_court_runs.get_mut(&run_id);
        if let Some(runtime) = runtime {
            if persistent {
                runtime.script_units.insert(uid);
            } else {
                runtime.summoned.push(uid);
            }
        }
        Some(uid)
    }

    pub(super) fn chaos_court_fighters(&self, run: &Run) -> Vec<(u64, i64, [f32; 3])> {
        let mut fighters = run
            .members
            .iter()
            .filter_map(|session_id| {
                let role = self.sessions.get(session_id)?.role.as_ref()?;
                (!role.dead
                    && !role.scene_loading
                    && role.scene == run.scene
                    && role.instance_id == run.id)
                    .then_some((*session_id, role.row.id, role.pos))
            })
            .collect::<Vec<_>>();
        fighters.sort_unstable_by_key(|fighter| fighter.0);
        fighters
    }

    pub(super) fn chaos_shuffled_fighters(
        &mut self,
        run: &Run,
        count: usize,
    ) -> Vec<(u64, i64, [f32; 3])> {
        let mut fighters = self.chaos_court_fighters(run);
        if let Some(runtime) = self.chaos_court_runs.get_mut(&run.id) {
            fighters.shuffle(&mut runtime.rng);
        }
        fighters.truncate(count);
        fighters
    }

    fn chaos_shuffled_statues(&mut self, run_id: i64, count: usize) -> Vec<i64> {
        let mut statues = self
            .chaos_court_runs
            .get(&run_id)
            .map(|runtime| {
                runtime
                    .statues
                    .iter()
                    .copied()
                    .filter(|uid| {
                        self.monsters
                            .get(uid)
                            .is_some_and(|unit| unit.life == crate::MonsterLife::Alive)
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if let Some(runtime) = self.chaos_court_runs.get_mut(&run_id) {
            runtime.shuffle(&mut statues);
        }
        statues.truncate(count);
        statues
    }

    fn chaos_court_say(&self, run_id: i64, chat: i32) {
        let Some(run) = self.guild_challenge.runs.get(&run_id) else {
            return;
        };
        let notice = SystemBoardCastMsgNtf {
            source: MsgSource::Npc as i32,
            chat_id: chat,
            ..Default::default()
        };
        for session_id in self.guild_challenge_room_members(run) {
            self.send_game(session_id, scripted::SYSTEM_BOARD_CAST_MSG, &notice);
        }
    }

    fn chaos_show(&mut self, uid: i64, skill: i32) -> i64 {
        let Some(unit) = self.monsters.get(&uid) else {
            return 0;
        };
        let scene = unit.scene;
        let instance_id = unit.instance_id;
        let ms = skill_ms(self.world_data.data(), skill).max(1) as i32;
        let cast = self.cast_serial;
        self.cast_serial = self.cast_serial.saturating_add(1);
        let info = UseInSkillInfo {
            src_id: uid,
            skill_id: skill,
            session_id: cast,
            skill_ms: ms,
            start_time: crate::now_ms() as i64,
            play_act: true,
            ..Default::default()
        };
        if let Some(run) = self.guild_challenge.runs.get(&instance_id) {
            for session_id in self.guild_challenge_room_members(run) {
                self.send_game(session_id, msg_id::USE_IN_SKILL, &info);
            }
        } else {
            self.broadcast_monster(scene, uid, 0, msg_id::USE_IN_SKILL, &info);
        }
        if let Some(unit) = self.monsters.get_mut(&uid) {
            unit.busy_until_ms = unit.busy_until_ms.max(crate::now_ms() + ms as u64);
        }
        cast
    }

    fn chaos_warn(
        &self,
        caster: i64,
        effect: i32,
        skill: i32,
        at: [f32; 3],
        face: f32,
        target: i64,
    ) {
        let Some(unit) = self.monsters.get(&caster) else {
            return;
        };
        let info = SkillEffectDisplayNotify {
            source_id: caster,
            master_id: caster,
            target_id: target,
            effect_id: effect,
            target_pos: Some(ro3_proto::romsg::Vec3 {
                x: at[0],
                y: at[1],
                z: at[2],
            }),
            effect_type: 6,
            angle: face,
            skill_id: i64::from(skill),
            ..Default::default()
        };
        self.broadcast_monster(
            unit.scene,
            caster,
            0,
            msg_id::SKILL_EFFECT_DISPLAY_NOTIFY,
            &info,
        );
    }

    fn chaos_gfx(&self, caster: i64, effect: i32, skill: i32, at: [f32; 3], face: f32) {
        let Some(unit) = self.monsters.get(&caster) else {
            return;
        };
        let info = SkillEffectDisplayNotify {
            source_id: caster,
            master_id: caster,
            effect_id: effect,
            effect_type: 3,
            target_pos: Some(ro3_proto::romsg::Vec3 {
                x: at[0],
                y: at[1],
                z: at[2],
            }),
            angle: face,
            skill_id: i64::from(skill),
            ..Default::default()
        };
        self.broadcast_monster(
            unit.scene,
            caster,
            0,
            msg_id::SKILL_EFFECT_DISPLAY_NOTIFY,
            &info,
        );
    }

    fn chaos_shape_matches(
        &self,
        run: &Run,
        shape: Shape,
        at: [f32; 3],
        face: f32,
        pos: [f32; 3],
        session_id: u64,
    ) -> bool {
        let distance = crate::distance_xz(at, pos);
        match shape {
            Shape::Circle { radius } => distance <= radius,
            Shape::Ring { inner, outer } => distance >= inner && distance <= outer,
            Shape::Rect { length, width } => {
                let (forward, side) = crate::facing_offset(pos[0] - at[0], pos[2] - at[2], face);
                forward >= -0.5 && forward <= length && side.abs() <= width / 2.0
            }
            Shape::Half { face: half } => {
                crate::facing_offset(pos[0] - at[0], pos[2] - at[2], half).0 >= 0.0
            }
            Shape::OutsideLights => {
                let Some(runtime) = self.chaos_court_runs.get(&run.id) else {
                    return false;
                };
                !runtime.summoned.iter().any(|uid| {
                    self.monsters.get(uid).is_some_and(|unit| {
                        unit.template.npc_id == LIGHT_NPC
                            && crate::distance_xz(unit.pos, pos) <= FIELD_RADIUS
                    })
                })
            }
            Shape::OutsideField => {
                let Some(runtime) = self.chaos_court_runs.get(&run.id) else {
                    return false;
                };
                !runtime.summoned.iter().any(|uid| {
                    self.monsters.get(uid).is_some_and(|unit| {
                        unit.template.npc_id == FIELD_NPC
                            && crate::distance_xz(unit.pos, pos) <= FIELD_RADIUS
                    })
                })
            }
            Shape::Edge => distance >= COURT_EDGE,
            Shape::Centre => distance <= BLACKHOLE_RADIUS,
            Shape::NotLopeAir => !self.guild_challenge_lope_air(session_id, crate::now_ms()),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn chaos_hit(
        &mut self,
        run_id: i64,
        caster: i64,
        skill: i32,
        shape: Shape,
        at: [f32; 3],
        face: f32,
        show_point: i32,
    ) {
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        let Some(template) = self.monsters.get(&caster).map(|unit| unit.template.clone()) else {
            return;
        };
        let victims = self
            .chaos_court_fighters(&run)
            .into_iter()
            .filter(|(session_id, _, pos)| {
                self.chaos_shape_matches(&run, shape, at, face, *pos, *session_id)
            })
            .collect::<Vec<_>>();
        let cast = self.cast_serial;
        self.cast_serial = self.cast_serial.saturating_add(1);
        for (_, role_id, _) in victims {
            self.apply_monster_skill_hit_routed(
                caster,
                &template,
                skill,
                role_id,
                cast,
                show_point,
                true,
                crate::MonsterDebuffMode::None,
                caster,
                false,
            );
        }
    }

    fn chaos_schedule(&mut self, run_id: i64, delay_ms: u64, action: Action) {
        let Some(runtime) = self.chaos_court_runs.get_mut(&run_id) else {
            return;
        };
        runtime.scheduled.push(Scheduled {
            at_ms: crate::now_ms().saturating_add(delay_ms),
            serial: runtime.serial,
            action,
        });
    }

    fn chaos_clear(&mut self, run_id: i64, units: Vec<i64>) {
        for uid in units {
            if self.monsters.contains_key(&uid) {
                self.remove_corpse(uid, crate::now_ms());
            }
            if let Some(runtime) = self.chaos_court_runs.get_mut(&run_id) {
                runtime.summoned.retain(|unit| *unit != uid);
            }
        }
    }

    pub(super) fn chaos_clear_all(&mut self, run_id: i64) {
        let units = self
            .chaos_court_runs
            .get(&run_id)
            .map(|runtime| runtime.summoned.clone())
            .unwrap_or_default();
        self.chaos_clear(run_id, units);
        let members = self
            .guild_challenge
            .runs
            .get(&run_id)
            .map(|run| {
                let mut members = self.guild_challenge_room_members(run);
                members.extend(run.members.iter().copied());
                members.sort_unstable();
                members.dedup();
                members
            })
            .unwrap_or_default();
        for session_id in members {
            self.chaos_take_buff(session_id, RED_BUFF);
            self.chaos_take_buff(session_id, BLUE_BUFF);
            self.chaos_take_buff(session_id, PULL_BUFF);
            self.chaos_take_buff(session_id, PUSH_BUFF);
            if let Some(runtime) = self.chaos_court_runs.get_mut(&run_id) {
                runtime.red.remove(&session_id);
                runtime.blue.remove(&session_id);
                if let Some(role) = self
                    .sessions
                    .get(&session_id)
                    .and_then(|session| session.role.as_ref())
                {
                    runtime.red_roles.remove(&role.row.id);
                    runtime.blue_roles.remove(&role.row.id);
                }
            }
        }
    }

    fn chaos_give_buff(&mut self, session_id: u64, config: i32, duration_ms: u64, source: i64) {
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return;
        };
        let now = crate::now_ms();
        let data = self.world_data.clone();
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
                    config_id: config,
                    duration_ms: i64::try_from(duration_ms).unwrap_or(i64::MAX),
                    source_id: source,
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
        self.sync_guild_challenge_chaos_court_form(session_id);
        let _ = role_id;
    }

    fn chaos_take_buff(&mut self, session_id: u64, config: i32) {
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
                let remove = buff.config_id == config;
                if remove {
                    removed.push(buff.guid);
                }
                !remove
            });
            removed
        };
        self.publish_buff_removed(session_id, &removed);
        self.sync_guild_challenge_chaos_court_form(session_id);
    }

    fn sync_guild_challenge_chaos_court_form(&mut self, session_id: u64) {
        let form = self.chaos_court_note_form(session_id);
        let lope = self.guild_challenge_chaos_court_lope_end(session_id) > crate::now_ms();
        let form = if form > 0 {
            form
        } else if lope {
            super::guild_challenge_whale::LOPE_TRANSFORM
        } else {
            0
        };
        let Some(run_id) = self.guild_challenge_run_id(session_id) else {
            return;
        };
        let Some(runtime) = self.chaos_court_runs.get_mut(&run_id) else {
            return;
        };
        if runtime.forms.get(&session_id).copied().unwrap_or(0) == form {
            return;
        }
        runtime.forms.insert(session_id, form);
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
                data: form,
                ..Default::default()
            }],
            ..Default::default()
        };
        self.broadcast_role(role.scene, role.row.id, 0, msg_id::AOI_ATTR_CHANGE, &change);
    }

    pub(super) fn guild_challenge_chaos_court_lope_end(&self, session_id: u64) -> u64 {
        let Some(run_id) = self.guild_challenge_run_id(session_id) else {
            return 0;
        };
        let Some(runtime) = self.chaos_court_runs.get(&run_id) else {
            return 0;
        };
        let now = crate::now_ms();
        let present = self.sessions.get(&session_id).is_some_and(|session| {
            session.role.as_ref().is_some_and(|role| {
                !role.dead
                    && !role.scene_loading
                    && role.instance_id == run_id
                    && role.scene
                        == self
                            .monsters
                            .get(&runtime.boss)
                            .map(|unit| unit.scene)
                            .unwrap_or(-1)
            })
        });
        if present && runtime.lope_until_ms > now {
            runtime.lope_until_ms
        } else {
            0
        }
    }

    fn chaos_give_lope(&mut self, run_id: i64, session_id: u64, end: u64) {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        if role.dead || role.scene_loading {
            return;
        }
        let role_id = role.row.id;
        let now = crate::now_ms();
        if end <= now {
            return;
        }
        let data = self.world_data.clone();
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
                    config_id: LOPE_BUFF,
                    duration_ms: i64::try_from(end - now).unwrap_or(i64::MAX),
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
        self.sync_guild_challenge_chaos_court_form(session_id);
        let _ = run_id;
    }

    pub(super) fn chaos_open_lope_window(&mut self, run_id: i64, duration_ms: u64) {
        let end = crate::now_ms().saturating_add(duration_ms);
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        let Some(runtime) = self.chaos_court_runs.get_mut(&run_id) else {
            return;
        };
        if runtime.lope_until_ms >= end {
            return;
        }
        runtime.lope_until_ms = end;
        for session_id in self.guild_challenge_room_members(&run) {
            self.chaos_give_lope(run_id, session_id, end);
        }
    }

    fn chaos_close_lope_window(&mut self, run_id: i64) {
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        let members = self.guild_challenge_room_members(&run);
        if let Some(runtime) = self.chaos_court_runs.get_mut(&run_id) {
            runtime.lope_until_ms = 0;
        }
        for session_id in members {
            let Some(role_id) = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .map(|role| role.row.id)
            else {
                continue;
            };
            let removed = {
                let Some(role) = self
                    .sessions
                    .get_mut(&session_id)
                    .and_then(|session| session.role.as_mut())
                else {
                    continue;
                };
                let mut removed = Vec::new();
                role.buffs.retain(|buff| {
                    let remove = matches!(buff.config_id, LOPE_BUFF | DOUBLE_JUMP_BUFF)
                        && buff.source_id == role_id;
                    if remove {
                        removed.push(buff.guid);
                    }
                    !remove
                });
                removed
            };
            self.publish_buff_removed(session_id, &removed);
            self.sync_guild_challenge_chaos_court_form(session_id);
        }
    }

    pub(super) fn chaos_court_note_form(&self, session_id: u64) -> i64 {
        self.sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .and_then(|role| {
                if role.buffs.iter().any(|buff| buff.config_id == RED_BUFF) {
                    Some(10)
                } else if role.buffs.iter().any(|buff| buff.config_id == BLUE_BUFF) {
                    Some(11)
                } else {
                    None
                }
            })
            .unwrap_or(0)
    }

    fn chaos_dress_notes(&mut self, run_id: i64) {
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        let fighters = self.chaos_shuffled_fighters(&run, usize::MAX);
        let boss = self.chaos_court_runs[&run_id].boss;
        for (index, (session_id, _, _)) in fighters.iter().enumerate() {
            let (config, red) = if index % 2 == 0 {
                (RED_BUFF, true)
            } else {
                (BLUE_BUFF, false)
            };
            if red {
                self.chaos_court_runs
                    .get_mut(&run_id)
                    .unwrap()
                    .red
                    .insert(*session_id);
                if let Some(role) = self
                    .sessions
                    .get(session_id)
                    .and_then(|session| session.role.as_ref())
                {
                    self.chaos_court_runs
                        .get_mut(&run_id)
                        .unwrap()
                        .red_roles
                        .insert(role.row.id);
                }
            } else {
                self.chaos_court_runs
                    .get_mut(&run_id)
                    .unwrap()
                    .blue
                    .insert(*session_id);
                if let Some(role) = self
                    .sessions
                    .get(session_id)
                    .and_then(|session| session.role.as_ref())
                {
                    self.chaos_court_runs
                        .get_mut(&run_id)
                        .unwrap()
                        .blue_roles
                        .insert(role.row.id);
                }
            }
            self.chaos_give_buff(*session_id, config, NOTE_LIFE_MS, boss);
        }
        self.chaos_court_say(run_id, 4_200_003);
        self.chaos_court_say(run_id, 4_200_004);
    }

    pub(super) fn chaos_start_move(&mut self, run_id: i64, movement: Move) -> u64 {
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return 0;
        };
        let Some(runtime) = self.chaos_court_runs.get(&run_id).cloned() else {
            return 0;
        };
        let boss = runtime.boss;
        let serial = runtime.serial;
        match movement {
            Move::Piccolo(skill) => {
                self.chaos_show(boss, skill);
                let warning = warning_shape(self.world_data.data(), 6_200_402);
                let warn_ms = warning.duration_ms;
                let radius = if warning.radius > 0.0 {
                    warning.radius
                } else {
                    5.0
                };
                let fighters = self.chaos_shuffled_fighters(&run, runtime.phase + 1);
                let count = (runtime.phase + 1).min(fighters.len());
                for (_, _, pos) in fighters.into_iter().take(count) {
                    self.chaos_warn(boss, 6_200_402, skill, pos, 0.0, 0);
                    self.chaos_schedule(
                        run_id,
                        warn_ms,
                        Action::Hit {
                            caster: boss,
                            skill: 6_200_401,
                            shape: Shape::Circle { radius },
                            at: pos,
                            face: 0.0,
                            show_point: 0,
                        },
                    );
                }
                skill_ms(self.world_data.data(), skill).max(warn_ms)
            }
            Move::Laser(skill) => {
                let fighters = self.chaos_court_fighters(&run);
                if fighters.is_empty() {
                    return 0;
                }
                self.chaos_show(boss, skill);
                let count = self
                    .world_data
                    .data()
                    .row("SkillConfig", i64::from(skill))
                    .map(|row| {
                        ro3_data::numbers(row, "_kLogicData")
                            .get(1)
                            .copied()
                            .unwrap_or(1.0) as usize
                    })
                    .unwrap_or(1);
                let ms = skill_ms(self.world_data.data(), skill);
                for statue in self.chaos_shuffled_statues(run_id, count) {
                    let target_index = if let Some(runtime) = self.chaos_court_runs.get_mut(&run_id)
                    {
                        runtime.index(fighters.len())
                    } else {
                        0
                    };
                    let target = fighters[target_index].2;
                    let at = self
                        .monsters
                        .get(&statue)
                        .map(|unit| unit.pos)
                        .unwrap_or([0.0; 3]);
                    let face = crate::boss_skills::cast_face(at, target);
                    self.chaos_schedule(
                        run_id,
                        ms,
                        Action::Hit {
                            caster: statue,
                            skill: 6_200_101,
                            shape: Shape::Rect {
                                length: 98.0,
                                width: 8.0,
                            },
                            at,
                            face,
                            show_point: 6_200_101,
                        },
                    );
                }
                ms
            }
            Move::Statues(skill) => {
                self.chaos_show(boss, skill);
                let centre = self.chaos_centre(run.scene);
                let count = (runtime.phase + 1) * 2;
                let warning = warning_shape(self.world_data.data(), 6_200_202);
                let ms = warning.duration_ms;
                let length = if warning.length > 0.0 {
                    warning.length
                } else {
                    98.0
                };
                let width = if warning.width > 0.0 {
                    warning.width
                } else {
                    15.0
                };
                for statue in self.chaos_shuffled_statues(run_id, count) {
                    let Some(unit) = self.monsters.get(&statue) else {
                        continue;
                    };
                    let at = unit.pos;
                    let face = crate::boss_skills::cast_face(at, centre);
                    self.chaos_warn(statue, 6_200_202, skill, at, face, statue);
                    self.chaos_schedule(
                        run_id,
                        ms,
                        Action::Hit {
                            caster: statue,
                            skill: 6_200_201,
                            shape: Shape::Rect { length, width },
                            at,
                            face,
                            show_point: 0,
                        },
                    );
                }
                skill_ms(self.world_data.data(), skill).max(ms)
            }
            Move::Memory(show, strike) => {
                self.chaos_show(boss, show);
                let steps = runtime.phase + 2;
                let centre = self.chaos_centre(run.scene);
                let replay =
                    skill_ms(self.world_data.data(), show).max(steps as u64 * MEMORY_STEP_MS);
                for step in 0..steps {
                    let mark = MEMORY_MARKS[if let Some(runtime) =
                        self.chaos_court_runs.get_mut(&run_id)
                    {
                        runtime.index(MEMORY_MARKS.len())
                    } else {
                        (serial as usize + step) % MEMORY_MARKS.len()
                    }];
                    self.chaos_schedule(
                        run_id,
                        step as u64 * MEMORY_STEP_MS,
                        Action::Gfx {
                            caster: boss,
                            effect: mark.mark,
                            skill: show,
                            at: centre,
                            face: mark.face,
                        },
                    );
                    let shape = match mark.shape {
                        MarkShape::Half => Shape::Half { face: mark.face },
                        MarkShape::Circle => Shape::Circle {
                            radius: MEMORY_CIRCLE,
                        },
                        MarkShape::Ring => Shape::Ring {
                            inner: MEMORY_CIRCLE,
                            outer: MEMORY_RING_OUTER,
                        },
                    };
                    self.chaos_schedule(
                        run_id,
                        replay + (step as u64 + 1) * REPLAY_STEP_MS,
                        Action::Gfx {
                            caster: boss,
                            effect: mark.fall,
                            skill: strike,
                            at: centre,
                            face: mark.face,
                        },
                    );
                    self.chaos_schedule(
                        run_id,
                        replay + (step as u64 + 1) * REPLAY_STEP_MS,
                        Action::Hit {
                            caster: boss,
                            skill: mark.hit,
                            shape,
                            at: centre,
                            face: mark.face,
                            show_point: 0,
                        },
                    );
                }
                self.chaos_schedule(
                    run_id,
                    replay,
                    Action::Gfx {
                        caster: boss,
                        effect: 0,
                        skill: strike,
                        at: centre,
                        face: 0.0,
                    },
                );
                replay + (steps as u64 + 1) * REPLAY_STEP_MS
            }
            Move::Drum(skill) => {
                self.chaos_show(boss, skill);
                let at = self
                    .monsters
                    .get(&boss)
                    .map(|unit| unit.pos)
                    .unwrap_or([0.0; 3]);
                let strikes = if runtime.phase == 0 {
                    3
                } else {
                    runtime.phase + 3
                };
                let mut busy = 0;
                for index in 0..strikes {
                    let ring = if runtime.phase == 0 {
                        index % 3
                    } else if let Some(runtime) = self.chaos_court_runs.get_mut(&run_id) {
                        runtime.index(3)
                    } else {
                        serial as usize % 3
                    };
                    let (warning, hit) = match ring {
                        0 => (6_200_604, 6_200_601),
                        1 => (6_200_605, 6_200_701),
                        _ => (6_200_607, 6_200_801),
                    };
                    let shape_effect = warning_shape(self.world_data.data(), warning);
                    let shape = if ring == 0 {
                        Shape::Circle {
                            radius: if shape_effect.radius > 0.0 {
                                shape_effect.radius
                            } else {
                                15.0
                            },
                        }
                    } else {
                        Shape::Ring {
                            inner: if shape_effect.inner > 0.0 {
                                shape_effect.inner
                            } else if ring == 1 {
                                15.0
                            } else {
                                30.0
                            },
                            outer: if shape_effect.outer > 0.0 {
                                shape_effect.outer
                            } else if ring == 1 {
                                30.0
                            } else {
                                50.0
                            },
                        }
                    };
                    let delay = busy;
                    self.chaos_schedule(
                        run_id,
                        delay,
                        Action::Warn {
                            caster: boss,
                            effect: warning,
                            skill,
                            at,
                            face: 0.0,
                            target: 0,
                        },
                    );
                    self.chaos_schedule(
                        run_id,
                        delay + shape_effect.duration_ms,
                        Action::Hit {
                            caster: boss,
                            skill: hit,
                            shape,
                            at,
                            face: 0.0,
                            show_point: 0,
                        },
                    );
                    busy = delay + shape_effect.duration_ms;
                }
                skill_ms(self.world_data.data(), skill).max(busy)
            }
            Move::Notes => {
                self.chaos_show(boss, 6_203_301);
                let points = self.chaos_bubble_points(run_id);
                if points.len() >= 2 {
                    for (index, npc) in NOTE_NPCS.iter().enumerate() {
                        if let Some(uid) =
                            self.chaos_spawn_unit(run_id, *npc, 0, points[index], true, false)
                        {
                            self.monsters.get_mut(&uid).unwrap().scripted_idle = true;
                            let _ = uid;
                        }
                    }
                    self.chaos_dress_notes(run_id);
                    self.chaos_schedule(run_id, NOTE_BURST_MS, Action::NotesBurst);
                }
                skill_ms(self.world_data.data(), 6_203_301) + NOTE_LIFE_MS
            }
            Move::KunSuck => {
                let Some(kun) = runtime.almagia else { return 0 };
                let skill = 6_202_801;
                let boss_skill = 6_205_201;
                self.chaos_show(boss, 6_205_201);
                self.chaos_show(kun, skill);
                self.chaos_court_say(run_id, 6_200_007);
                let centre = self.chaos_centre(run.scene);
                let ms = skill_ms(self.world_data.data(), skill);
                let buff_ms = skill_ms(self.world_data.data(), boss_skill).max(ms);
                for (session_id, _, _) in self.chaos_court_fighters(&run) {
                    self.chaos_give_buff(session_id, PULL_BUFF, buff_ms, kun);
                }
                for at in (3_000..=buff_ms).step_by(3_000) {
                    self.chaos_schedule(
                        run_id,
                        at,
                        Action::Hit {
                            caster: kun,
                            skill,
                            shape: Shape::Centre,
                            at: centre,
                            face: 0.0,
                            show_point: 0,
                        },
                    );
                }
                buff_ms
            }
            Move::Jellyfish => {
                self.chaos_show(boss, 6_202_201);
                self.chaos_court_say(run_id, 6_200_003);
                let points = self.chaos_bubble_points(run_id);
                let mut jellies = Vec::new();
                let mut fields = Vec::new();
                for (index, point) in points.into_iter().take(6).enumerate() {
                    if let Some(uid) = self.chaos_spawn_unit(
                        run_id,
                        if index % 2 == 0 { JELLY_NPC } else { FIELD_NPC },
                        0,
                        point,
                        index % 2 == 0,
                        false,
                    ) {
                        if index % 2 == 0 {
                            jellies.push(uid);
                        } else {
                            fields.push(uid);
                        }
                    }
                }
                fields.extend(jellies.clone());
                for jelly in jellies {
                    self.chaos_schedule(
                        run_id,
                        JELLY_MS,
                        Action::Hit {
                            caster: jelly,
                            skill: 6_207_101,
                            shape: Shape::OutsideField,
                            at: [0.0; 3],
                            face: 0.0,
                            show_point: 0,
                        },
                    );
                }
                self.chaos_schedule(run_id, JELLY_MS, Action::Clear(fields));
                JELLY_MS + skill_ms(self.world_data.data(), 6_207_101)
            }
            Move::KunSpit => {
                let Some(kun) = runtime.almagia else { return 0 };
                let skill = 6_202_701;
                let boss_skill = 6_205_101;
                self.chaos_show(boss, 6_205_101);
                self.chaos_show(kun, skill);
                self.chaos_court_say(run_id, 6_200_008);
                let centre = self.chaos_centre(run.scene);
                let ms = skill_ms(self.world_data.data(), skill);
                let buff_ms = skill_ms(self.world_data.data(), boss_skill).max(ms);
                for (session_id, _, _) in self.chaos_court_fighters(&run) {
                    self.chaos_give_buff(session_id, PUSH_BUFF, buff_ms, kun);
                }
                for at in (3_000..=buff_ms).step_by(3_000) {
                    self.chaos_schedule(
                        run_id,
                        at,
                        Action::Hit {
                            caster: kun,
                            skill,
                            shape: Shape::Edge,
                            at: centre,
                            face: 0.0,
                            show_point: 0,
                        },
                    );
                }
                buff_ms
            }
            Move::Blink(skill) => {
                let point_id = self
                    .world_data
                    .data()
                    .row("SkillConfig", i64::from(skill))
                    .and_then(|row| ro3_data::numbers(row, "_kLogicData").first().copied())
                    .unwrap_or(0.0) as i64;
                let Some(point) = self
                    .world_data
                    .map(run.scene)
                    .points
                    .get(&point_id)
                    .copied()
                else {
                    return 0;
                };
                let to = [point.x, point.y, point.z];
                self.chaos_show(boss, skill);
                self.chaos_schedule(
                    run_id,
                    167,
                    Action::Blink {
                        caster: boss,
                        skill,
                        to,
                    },
                );
                self.chaos_schedule(
                    run_id,
                    833,
                    Action::Blast {
                        caster: boss,
                        skill,
                        at: to,
                        radius: 5.0,
                    },
                );
                skill_ms(self.world_data.data(), skill)
            }
            Move::Spotlight(skill) => {
                self.chaos_show(boss, skill);
                let count = if runtime.phase == 1 { 3 } else { 2 };
                let mut lights = Vec::new();
                for point in self.chaos_bubble_points(run_id).into_iter().take(count) {
                    if let Some(uid) =
                        self.chaos_spawn_unit(run_id, LIGHT_NPC, 0, point, false, false)
                    {
                        lights.push(uid);
                    }
                }
                let ms = skill_ms(self.world_data.data(), skill);
                self.chaos_schedule(
                    run_id,
                    ms,
                    Action::Hit {
                        caster: boss,
                        skill,
                        shape: Shape::OutsideLights,
                        at: [0.0; 3],
                        face: 0.0,
                        show_point: 0,
                    },
                );
                self.chaos_schedule(run_id, ms, Action::Clear(lights));
                ms
            }
            Move::Shockwaves(skill) => {
                let data = self
                    .world_data
                    .data()
                    .row("SkillConfig", i64::from(skill))
                    .map(|row| ro3_data::numbers(row, "_kLogicData"))
                    .unwrap_or_default();
                let count = data.first().copied().unwrap_or(1.0) as usize;
                let second = data.get(1).copied().unwrap_or(0.0) as u64;
                let together = matches!(skill, 6_203_901 | 6_204_001 | 6_207_401);
                let lead = if together && second > 0 {
                    second
                } else {
                    WAVE_LEAD_MS
                };
                let ms = lead + if together { 0 } else { count as u64 * second } + 1_000;
                self.chaos_open_lope_window(run_id, ms);
                self.chaos_show(boss, skill);
                self.chaos_schedule(run_id, ms, Action::CloseLopeWindow);
                if together {
                    let rings = self
                        .chaos_bubble_points(run_id)
                        .into_iter()
                        .take(count)
                        .filter_map(|point| {
                            self.chaos_spawn_unit(run_id, RING_NPC, 0, point, false, false)
                        })
                        .collect::<Vec<_>>();
                    self.chaos_schedule(run_id, lead + RING_AFTER_WAVE_MS, Action::Clear(rings));
                }
                let waves = if together { 1 } else { count };
                for wave in 0..waves {
                    let at = lead + wave as u64 * second;
                    if !together {
                        self.chaos_schedule(
                            run_id,
                            at,
                            Action::WaveRing {
                                at: self
                                    .monsters
                                    .get(&boss)
                                    .map(|unit| unit.pos)
                                    .unwrap_or([0.0; 3]),
                            },
                        );
                    }
                    self.chaos_schedule(
                        run_id,
                        at,
                        Action::Hit {
                            caster: boss,
                            skill,
                            shape: Shape::NotLopeAir,
                            at: self
                                .monsters
                                .get(&boss)
                                .map(|unit| unit.pos)
                                .unwrap_or([0.0; 3]),
                            face: 0.0,
                            show_point: 0,
                        },
                    );
                }
                skill_ms(self.world_data.data(), skill).max(ms)
            }
            Move::MusicBox => {
                self.chaos_show(boss, 6_204_101);
                let mut units = Vec::new();
                if let Some(centre) = self.world_data.map(run.scene).points.get(&20).copied() {
                    for npc in MUSIC_BOX_NPCS {
                        if let Some(uid) =
                            self.chaos_spawn_unit(run_id, npc, 20, centre, false, false)
                        {
                            units.push(uid);
                        }
                    }
                }
                for round in 0..PILLAR_ROUNDS {
                    self.chaos_schedule(
                        run_id,
                        round as u64 * PILLAR_ROUND_MS,
                        Action::MusicBoxRound,
                    );
                }
                let ms = skill_ms(self.world_data.data(), 6_204_101);
                self.chaos_schedule(run_id, ms, Action::Clear(units));
                ms
            }
            Move::KunDive => {
                let Some(kun) = runtime.almagia else { return 0 };
                let skill = 6_202_601;
                self.chaos_show(boss, 6_205_301);
                self.chaos_show(kun, skill);
                let warning = warning_shape(self.world_data.data(), 6_202_603);
                let radius = if warning.radius > 0.0 {
                    warning.radius
                } else {
                    5.0
                };
                for (_, _, pos) in self.chaos_shuffled_fighters(&run, 3) {
                    self.chaos_warn(kun, 6_202_603, skill, pos, 0.0, 0);
                    self.chaos_schedule(
                        run_id,
                        warning.duration_ms,
                        Action::Hit {
                            caster: kun,
                            skill,
                            shape: Shape::Circle { radius },
                            at: pos,
                            face: 0.0,
                            show_point: 0,
                        },
                    );
                }
                skill_ms(self.world_data.data(), skill)
            }
            Move::KunVortex => {
                let Some(kun) = runtime.almagia else { return 0 };
                let skill = 6_203_001;
                self.chaos_show(kun, skill);
                let centre = self.chaos_centre(run.scene);
                let warning = warning_shape(self.world_data.data(), 6_203_007);
                let shape = Shape::Ring {
                    inner: if warning.inner > 0.0 {
                        warning.inner
                    } else {
                        20.0
                    },
                    outer: if warning.outer > 0.0 {
                        warning.outer
                    } else {
                        45.0
                    },
                };
                for index in 0..5 {
                    let at = index * 5_000;
                    self.chaos_schedule(
                        run_id,
                        at,
                        Action::Warn {
                            caster: kun,
                            effect: 6_203_007,
                            skill,
                            at: centre,
                            face: 0.0,
                            target: 0,
                        },
                    );
                    self.chaos_schedule(
                        run_id,
                        at + warning.duration_ms,
                        Action::Hit {
                            caster: kun,
                            skill,
                            shape,
                            at: centre,
                            face: 0.0,
                            show_point: 0,
                        },
                    );
                }
                skill_ms(self.world_data.data(), skill)
            }
            Move::Bagpipe => {
                self.chaos_show(boss, 6_200_001);
                self.chaos_schedule(
                    run_id,
                    2_833,
                    Action::BagpipeHit {
                        caster: boss,
                        skill: 6_200_001,
                    },
                );
                skill_ms(self.world_data.data(), 6_200_001)
            }
        }
    }

    fn chaos_centre(&self, scene: i64) -> [f32; 3] {
        self.world_data
            .map(scene)
            .points
            .get(&20)
            .map(|point| [point.x, point.y, point.z])
            .unwrap_or([0.0; 3])
    }

    pub(super) fn chaos_bubble_points(&mut self, run_id: i64) -> Vec<MapPoint> {
        let Some(scene) = self.guild_challenge.runs.get(&run_id).map(|run| run.scene) else {
            return Vec::new();
        };
        let map = self.world_data.map(scene);
        let mut points = map
            .scene_groups
            .get(&25)
            .into_iter()
            .flatten()
            .filter_map(|point| map.points.get(point).copied())
            .collect::<Vec<_>>();
        points.sort_by(|left, right| {
            left.x
                .total_cmp(&right.x)
                .then(left.z.total_cmp(&right.z))
                .then(left.y.total_cmp(&right.y))
        });
        drop(map);
        if let Some(runtime) = self.chaos_court_runs.get_mut(&run_id) {
            runtime.shuffle(&mut points);
        }
        points
    }

    fn chaos_transition(&mut self, run_id: i64) {
        let Some((boss, mut next, hp, max_hp)) =
            self.chaos_court_runs.get(&run_id).and_then(|runtime| {
                let unit = self.monsters.get(&runtime.boss)?;
                Some((
                    runtime.boss,
                    runtime.phase + 1,
                    unit.hp,
                    unit.template.max_hp,
                ))
            })
        else {
            return;
        };
        while next < PHASE_BP.len()
            && hp <= self.chaos_court_runs[&run_id].floor_for_phase(next, max_hp)
        {
            next += 1;
        }
        if let Some(runtime) = self.chaos_court_runs.get_mut(&run_id) {
            runtime.transition = true;
            runtime.serial = runtime.serial.saturating_add(1);
        }
        for hit in [4_500, 7_320] {
            self.chaos_schedule(
                run_id,
                hit,
                Action::Hit {
                    caster: boss,
                    skill: 6_208_101,
                    shape: Shape::Circle {
                        radius: 1_000_000.0,
                    },
                    at: [0.0; 3],
                    face: 0.0,
                    show_point: 0,
                },
            );
        }
        self.chaos_clear_all(run_id);
        self.chaos_show(boss, 6_208_101);
        let busy = skill_ms(self.world_data.data(), 6_208_101);
        self.chaos_schedule(
            run_id,
            busy,
            Action::Show {
                unit: boss,
                skill: 6_207_901,
            },
        );
        if next == 2 {
            self.chaos_schedule(
                run_id,
                busy,
                Action::Show {
                    unit: boss,
                    skill: 6_207_601,
                },
            );
        }
        self.chaos_schedule(
            run_id,
            busy + if next == 2 {
                skill_ms(self.world_data.data(), 6_207_601)
            } else {
                0
            },
            Action::NextPhase { next_phase: next },
        );
    }

    pub(super) fn chaos_run_scheduled(&mut self, run_id: i64) {
        let now = crate::now_ms();
        let due = self
            .chaos_court_runs
            .get_mut(&run_id)
            .map(|runtime| {
                let mut due = Vec::new();
                runtime.scheduled.retain(|event| {
                    if event.at_ms <= now && event.serial == runtime.serial {
                        due.push(event.clone());
                        false
                    } else {
                        true
                    }
                });
                due
            })
            .unwrap_or_default();
        for event in due {
            match event.action {
                Action::Hit {
                    caster,
                    skill,
                    shape,
                    at,
                    face,
                    show_point,
                } => self.chaos_hit(run_id, caster, skill, shape, at, face, show_point),
                Action::Warn {
                    caster,
                    effect,
                    skill,
                    at,
                    face,
                    target,
                } => self.chaos_warn(caster, effect, skill, at, face, target),
                Action::Gfx {
                    caster,
                    effect,
                    skill,
                    at,
                    face,
                } => {
                    if effect > 0 {
                        self.chaos_gfx(caster, effect, skill, at, face);
                    }
                }
                Action::Blink { caster, skill, to } => self.chaos_blink(caster, skill, to),
                Action::Blast {
                    caster,
                    skill,
                    at,
                    radius,
                } => self.chaos_hit(run_id, caster, skill, Shape::Circle { radius }, at, 0.0, 0),
                Action::NotesBurst => self.chaos_notes_burst(run_id),
                Action::NoteAttack { note, skill } => self.chaos_note_attack(run_id, note, skill),
                Action::Show { unit, skill } => {
                    self.chaos_show(unit, skill);
                }
                Action::CloseLopeWindow => self.chaos_close_lope_window(run_id),
                Action::WaveRing { at } => {
                    let point = MapPoint {
                        x: at[0],
                        y: at[1],
                        z: at[2],
                        face: 0.0,
                    };
                    let rings = self
                        .chaos_spawn_unit(run_id, RING_NPC, 0, point, false, false)
                        .into_iter()
                        .collect::<Vec<_>>();
                    self.chaos_schedule(run_id, RING_AFTER_WAVE_MS, Action::Clear(rings));
                }
                Action::MusicBoxRound => self.chaos_music_box_round(run_id),
                Action::BagpipeHit { caster, skill } => {
                    self.chaos_bagpipe_hit(run_id, caster, skill)
                }
                Action::Clear(units) => self.chaos_clear(run_id, units),
                Action::NextPhase { next_phase } => {
                    if let Some(runtime) = self.chaos_court_runs.get_mut(&run_id) {
                        runtime.phase = next_phase;
                        runtime.next = 0;
                        runtime.transition = false;
                        runtime.busy_until_ms = crate::now_ms() + MOVE_GAP_MS;
                        runtime.scheduled.clear();
                    }
                }
            }
        }
    }

    fn chaos_blink(&mut self, caster: i64, skill: i32, to: [f32; 3]) {
        let Some(unit) = self.monsters.get(&caster) else {
            return;
        };
        let scene = unit.scene;
        let instance_id = unit.instance_id;
        let start = unit.pos;
        let info = SkillStartMoveNotify {
            entity_id: caster as u64,
            start_pos: Some(ro3_proto::romsg::Vec3 {
                x: start[0],
                y: start[1],
                z: start[2],
            }),
            end_pos: Some(ro3_proto::romsg::Vec3 {
                x: to[0],
                y: to[1],
                z: to[2],
            }),
            effect_id: skill,
            skill_config_id: skill,
            start_timestamp_ms: crate::now_ms() as i64,
            move_type: 2,
            move_time_ms: 667,
            ..Default::default()
        };
        self.broadcast_entity_at_instance(
            scene,
            instance_id,
            crate::aoi::Entity::Monster(caster),
            to,
            0,
            msg_id::SKILL_START_MOVE,
            &info,
        );
        if let Some(unit) = self.monsters.get_mut(&caster) {
            unit.pos = to;
            unit.home = to;
        }
    }

    fn chaos_notes_burst(&mut self, run_id: i64) {
        let Some(_run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        let notes = self
            .chaos_court_runs
            .get(&run_id)
            .map(|runtime| {
                runtime
                    .summoned
                    .iter()
                    .copied()
                    .filter(|uid| {
                        self.monsters
                            .get(uid)
                            .is_some_and(|unit| NOTE_NPCS.contains(&unit.template.npc_id))
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for uid in notes {
            let skill = if self.monsters[&uid].template.npc_id == NOTE_NPCS[0] {
                6_203_401
            } else {
                6_203_501
            };
            self.chaos_show(uid, skill);
            self.chaos_hit(
                run_id,
                uid,
                skill,
                Shape::Circle {
                    radius: 1_000_000.0,
                },
                [0.0; 3],
                0.0,
                0,
            );
        }
        self.chaos_clear_all(run_id);
    }

    fn chaos_note_attack(&mut self, run_id: i64, note: i64, skill: i32) {
        let Some(unit) = self.monsters.get(&note) else {
            return;
        };
        if unit.life != crate::MonsterLife::Alive {
            return;
        }
        let at = unit.pos;
        let face = unit.face;
        self.chaos_hit(
            run_id,
            note,
            skill,
            Shape::Circle { radius: 4.0 },
            at,
            face,
            0,
        );
        self.chaos_clear(run_id, vec![note]);
    }

    fn chaos_music_box_round(&mut self, run_id: i64) {
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        let Some(boss) = self
            .chaos_court_runs
            .get(&run_id)
            .map(|runtime| runtime.boss)
        else {
            return;
        };
        let warning = warning_shape(self.world_data.data(), 6_204_116);
        let radius = if warning.radius > 0.0 {
            warning.radius
        } else {
            7.0
        };
        for (_, _, pos) in self.chaos_shuffled_fighters(&run, 3) {
            self.chaos_warn(boss, 6_204_116, 6_204_101, pos, 0.0, 0);
            self.chaos_schedule(
                run_id,
                warning.duration_ms,
                Action::Hit {
                    caster: boss,
                    skill: 6_204_201,
                    shape: Shape::Circle { radius },
                    at: pos,
                    face: 0.0,
                    show_point: 0,
                },
            );
        }
    }

    pub(super) fn chaos_bagpipe_hit(&mut self, run_id: i64, caster: i64, skill: i32) {
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        let Some(at) = self.monsters.get(&caster).map(|unit| unit.pos) else {
            return;
        };
        let mut nearest = self
            .chaos_court_fighters(&run)
            .into_iter()
            .filter_map(|(session_id, role_id, pos)| {
                let distance = crate::distance_xz(at, pos);
                (distance <= BAGPIPE_REACH).then_some((session_id, role_id, distance))
            })
            .collect::<Vec<_>>();
        nearest.sort_by(|left, right| left.2.total_cmp(&right.2).then(left.0.cmp(&right.0)));
        nearest.truncate(BAGPIPE_TARGETS);
        let victims = nearest
            .into_iter()
            .map(|(session_id, _, _)| session_id)
            .collect::<HashSet<_>>();
        let Some(template) = self.monsters.get(&caster).map(|unit| unit.template.clone()) else {
            return;
        };
        let cast = self.cast_serial;
        self.cast_serial = self.cast_serial.saturating_add(1);
        for (session_id, role_id, _) in self.chaos_court_fighters(&run) {
            if victims.contains(&session_id) {
                self.apply_monster_skill_hit_routed(
                    caster,
                    &template,
                    skill,
                    role_id,
                    cast,
                    0,
                    true,
                    crate::MonsterDebuffMode::None,
                    caster,
                    false,
                );
            }
        }
    }

    pub(super) fn tick_guild_challenge_chaos_court(&mut self, run_id: i64) {
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            self.cleanup_guild_challenge_chaos_court(run_id);
            return;
        };
        let now = crate::now_ms();
        let Some(runtime) = self.chaos_court_runs.get(&run_id).cloned() else {
            return;
        };
        if run.settled
            || self
                .monsters
                .get(&runtime.boss)
                .is_none_or(|unit| unit.life != crate::MonsterLife::Alive || unit.hp <= 0)
        {
            self.cleanup_guild_challenge_chaos_court(run_id);
            return;
        }
        if self
            .chaos_court_runs
            .get(&run_id)
            .is_some_and(|runtime| runtime.lope_until_ms > 0 && runtime.lope_until_ms <= now)
        {
            self.chaos_close_lope_window(run_id);
        }
        for session_id in self.guild_challenge_room_members(&run) {
            self.sync_guild_challenge_chaos_court_form(session_id);
        }
        self.chaos_run_scheduled(run_id);
        self.chaos_note_touches(run_id);
        let runtime = self.chaos_court_runs.get(&run_id).cloned().unwrap();
        if runtime.transition {
            return;
        }
        let boss = self.monsters.get(&runtime.boss).cloned();
        let Some(boss) = boss else { return };
        if boss.target.is_none()
            && boss.hp >= boss.template.max_hp
            && (runtime.phase > 0 || runtime.transition)
        {
            if let Some(runtime) = self.chaos_court_runs.get_mut(&run_id) {
                runtime.phase = 0;
                runtime.next = 0;
                runtime.transition = false;
                runtime.busy_until_ms = now;
                runtime.serial += 1;
                runtime.scheduled.clear();
            }
            self.chaos_clear_all(run_id);
            return;
        }
        if !runtime.transition
            && boss.hp <= runtime.floor(boss.template.max_hp)
            && runtime.phase < 2
        {
            self.chaos_transition(run_id);
            return;
        }
        if !runtime.transition && boss.target.is_some() && now >= runtime.busy_until_ms {
            let movement = runtime.rotation()[runtime.next % runtime.rotation().len()];
            if let Some(runtime) = self.chaos_court_runs.get_mut(&run_id) {
                runtime.next += 1;
                runtime.serial += 1;
            }
            let busy = self.chaos_start_move(run_id, movement);
            if let Some(runtime) = self.chaos_court_runs.get_mut(&run_id) {
                runtime.busy_until_ms = now.saturating_add(busy + MOVE_GAP_MS);
            }
        }
    }

    fn chaos_note_touches(&mut self, run_id: i64) {
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        let Some(runtime) = self.chaos_court_runs.get(&run_id).cloned() else {
            return;
        };
        let fighters = self.chaos_court_fighters(&run);
        for note in runtime.summoned.clone() {
            let Some(unit) = self.monsters.get(&note) else {
                continue;
            };
            if !NOTE_NPCS.contains(&unit.template.npc_id) {
                continue;
            }
            let (at, npc) = (unit.pos, unit.template.npc_id);
            let (skill, colour) = if npc == NOTE_NPCS[0] {
                (6_203_401, &runtime.red)
            } else {
                (6_203_501, &runtime.blue)
            };
            if fighters.iter().any(|(session_id, _, pos)| {
                colour.contains(session_id) && crate::distance_xz(at, *pos) <= 4.0
            }) {
                self.chaos_schedule(run_id, 0, Action::NoteAttack { note, skill });
            }
        }
    }

    pub(super) fn cleanup_guild_challenge_chaos_court(&mut self, run_id: i64) {
        self.chaos_close_lope_window(run_id);
        self.chaos_clear_all(run_id);
        if let Some(runtime) = self.chaos_court_runs.remove(&run_id) {
            for uid in runtime.script_units {
                if self.monsters.contains_key(&uid) {
                    self.remove_corpse(uid, crate::now_ms());
                }
            }
            if let Some(unit) = self.monsters.get_mut(&runtime.boss) {
                unit.scripted_idle = false;
                unit.boss_rotation = runtime.boss_rotation;
                unit.boss_skills = runtime.boss_skills;
            }
        }
    }

    pub(super) fn guild_challenge_chaos_court_damage(
        &self,
        instance_id: i64,
        uid: i64,
        damage: i64,
    ) -> Option<i64> {
        let runtime = self.chaos_court_runs.get(&instance_id)?;
        let unit = self.monsters.get(&uid)?;
        if runtime.script_units.contains(&uid) {
            return Some(0);
        }
        if runtime.boss != uid {
            return None;
        }
        if runtime.transition {
            return Some(0);
        }
        let floor = runtime.floor(unit.template.max_hp);
        Some(damage.min(unit.hp.saturating_sub(floor).max(0)))
    }

    pub(super) fn guild_challenge_chaos_court_blocks_death(
        &self,
        instance_id: i64,
        uid: i64,
    ) -> Option<bool> {
        let runtime = self.chaos_court_runs.get(&instance_id)?;
        let unit = self.monsters.get(&uid)?;
        if runtime.script_units.contains(&uid) {
            return Some(true);
        }
        if runtime.boss != uid {
            return None;
        }
        Some(runtime.transition || runtime.floor(unit.template.max_hp) > 0)
    }

    pub(super) fn guild_challenge_chaos_court_note_damage(
        &self,
        instance_id: i64,
        uid: i64,
        session_id: u64,
        damage: i64,
    ) -> i64 {
        let Some(runtime) = self.chaos_court_runs.get(&instance_id) else {
            return damage;
        };
        let Some(unit) = self.monsters.get(&uid) else {
            return damage;
        };
        if unit.template.npc_id == NOTE_NPCS[0] {
            if runtime.red.contains(&session_id) {
                damage
            } else {
                0
            }
        } else if unit.template.npc_id == NOTE_NPCS[1] {
            if runtime.blue.contains(&session_id) {
                damage
            } else {
                0
            }
        } else {
            damage
        }
    }

    pub(super) fn sync_guild_challenge_chaos_court(&mut self, session_id: u64) {
        let Some(run_id) = self.guild_challenge_run_id(session_id) else {
            return;
        };
        let Some(runtime) = self.chaos_court_runs.get(&run_id) else {
            return;
        };
        let role_id = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id);
        let colour = if runtime.red.contains(&session_id) {
            Some(RED_BUFF)
        } else if runtime.blue.contains(&session_id) {
            Some(BLUE_BUFF)
        } else if role_id.is_some_and(|role_id| runtime.red_roles.contains(&role_id)) {
            Some(RED_BUFF)
        } else if role_id.is_some_and(|role_id| runtime.blue_roles.contains(&role_id)) {
            Some(BLUE_BUFF)
        } else {
            None
        };
        let Some(config) = colour else {
            return;
        };
        if self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .is_some_and(|role| {
                role.buffs
                    .iter()
                    .any(|buff| buff.config_id == config && buff.expire_ms > crate::now_ms())
            })
        {
            self.sync_guild_challenge_chaos_court_form(session_id);
            return;
        }
        self.chaos_give_buff(session_id, config, NOTE_LIFE_MS, runtime.boss);
    }

    pub(super) fn sync_guild_challenge_chaos_court_forms(&mut self, session_id: u64) {
        let Some(run_id) = self.guild_challenge_run_id(session_id) else {
            return;
        };
        if self.chaos_court_runs.contains_key(&run_id) {
            self.sync_guild_challenge_chaos_court_form(session_id);
        }
    }

    pub(super) fn cleanup_guild_challenge_chaos_court_member(&mut self, session_id: u64) {
        let Some(run_id) = self.guild_challenge_run_id(session_id) else {
            return;
        };
        if !self.chaos_court_runs.contains_key(&run_id) {
            return;
        }
        for config in [
            RED_BUFF,
            BLUE_BUFF,
            PULL_BUFF,
            PUSH_BUFF,
            LOPE_BUFF,
            DOUBLE_JUMP_BUFF,
        ] {
            self.chaos_take_buff(session_id, config);
        }
        if let Some(runtime) = self.chaos_court_runs.get_mut(&run_id) {
            runtime.forms.remove(&session_id);
        }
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
                data: 0,
                ..Default::default()
            }],
            ..Default::default()
        };
        self.broadcast_role(role.scene, role.row.id, 0, msg_id::AOI_ATTR_CHANGE, &change);
        if let Some(runtime) = self.chaos_court_runs.get_mut(&run_id) {
            runtime.red.remove(&session_id);
            runtime.blue.remove(&session_id);
            if let Some(role) = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
            {
                runtime.red_roles.remove(&role.row.id);
                runtime.blue_roles.remove(&role.row.id);
            }
        }
        self.melody_lope_air.remove(&session_id);
    }

    pub(super) fn sync_guild_challenge_chaos_court_lope(&mut self, session_id: u64) {
        let Some(run_id) = self.guild_challenge_run_id(session_id) else {
            return;
        };
        let end = self
            .chaos_court_runs
            .get(&run_id)
            .map_or(0, |runtime| runtime.lope_until_ms);
        if end > crate::now_ms() {
            self.chaos_give_lope(run_id, session_id, end);
        }
        self.sync_guild_challenge_chaos_court_form(session_id);
    }
}

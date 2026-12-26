//! Melody's Bagpipe fins and Almagia's Water Wall props.
//!
//! The skill row supplies the show and damage; `MelodyBulletsService.cs`
//! supplies the inferred lanes, travel time, swept collision and cleanup.

use std::collections::HashSet;

use ro3_data::{MapPoint, WorldData};
use ro3_proto::romsg::{
    EntityBase, EntityState, MovementChangeNtf, MovementInfo, MovementTransitionType, MovementType,
    MovementWalk, Vec3,
};

use crate::{msg_id, LoopState};

pub(super) const FIN_NPC: i32 = 6_000_003;
pub(super) const WALL_NPC: i32 = 6_000_007;
pub(super) const FIN_FAMILY: &str = "s01_gve01_skill02_";
pub(super) const WALL_STEM: &str = "s01_gve01kun_skill03_";
pub(super) const VORTEX_STEM: &str = "s01_gve01kun_skill04_";
const BULLET_SPEED: f32 = 7.0;
const FIN_HALF_WIDTH: f32 = 1.5;
const WALL_HALF_WIDTH: f32 = 11.5;
const STRIKE_DEPTH: f32 = 1.5;
const LONG_LANE: f32 = 70.0;
const SHORT_LANE: f32 = 60.0;
const LONG_WARNING: i32 = 6_002_001;
const SHORT_WARNING: i32 = 6_002_201;
const LONG_WARNING_MS: u64 = 1_500;
const SHORT_WARNING_MS: u64 = 2_000;
const FIRST_BLOW_MS: u64 = 3_533;
const SECOND_BLOW_MS: u64 = 2_533;
const WALL_BLOW_MS: u64 = 7_667;
const WALL_SWIM_MS: u64 = 13_800;
const WALL_LOPE_LEAD_MS: u64 = 2_000;
const VORTEX_WARNING: i32 = 6_024_003;
const VORTEX_WARNING_MS: u64 = 2_500;
const VORTEX_INNER: f32 = 20.0;
const VORTEX_OUTER: f32 = 45.0;
const VORTEX_PULSES: u64 = 5;
const VORTEX_PULSE_MS: u64 = 5_000;
const ARENA_MIDDLE_POINT: i64 = 20;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Lane {
    pub x: f32,
    pub z: f32,
    pub face: f32,
    pub length: f32,
    pub half_width: f32,
}

impl Lane {
    pub(super) fn at(self, along: f32, y: f32) -> [f32; 3] {
        let (dx, dz) = ahead(self.face);
        [self.x + dx * along, y, self.z + dz * along]
    }

    pub(super) fn touches(self, after: f32, up_to: f32, pos: [f32; 3]) -> bool {
        let (dx, dz) = ahead(self.face);
        let px = pos[0] - self.x;
        let pz = pos[2] - self.z;
        let along = px * dx + pz * dz;
        along >= after - STRIKE_DEPTH
            && along <= up_to + STRIKE_DEPTH
            && (px * dz - pz * dx).abs() <= self.half_width
    }
}

#[derive(Debug, Clone)]
pub(super) struct Volley {
    pub at_ms: u64,
    pub lanes: Vec<Lane>,
}

#[derive(Debug, Clone)]
pub(super) struct MelodyProp {
    pub uid: i64,
    pub run_id: i64,
    pub scene: i64,
    pub npc: i32,
    pub lane: Lane,
    pub height: f32,
    pub born_ms: u64,
    pub end_ms: u64,
    pub source: i64,
}

#[derive(Debug, Clone)]
pub(super) struct PropVolley {
    pub skill: i32,
    pub source: i64,
    pub damager: i64,
    pub started_ms: u64,
    pub end_ms: u64,
    pub props: Vec<i64>,
    pub struck: HashSet<u64>,
    pub last_tick_ms: Option<u64>,
}

#[derive(Debug, Clone)]
pub(super) struct VortexPulse {
    pub skill: i32,
    pub source: i64,
    pub damager: i64,
    pub at: [f32; 3],
}

#[derive(Debug, Clone)]
pub(super) enum MelodyWave {
    Warning {
        source: i64,
        skill: i32,
        effect: i32,
        pos: [f32; 3],
        face: f32,
    },
    Prop(MelodyProp),
    RemoveProp(i64),
    VortexStrike(VortexPulse),
    WallLope {
        run_id: i64,
        duration_ms: u64,
    },
}

#[derive(Debug, Default, Clone)]
pub(super) struct MelodyWaveRuntime {
    pub pending: Vec<(u64, MelodyWave)>,
    pub volleys: Vec<PropVolley>,
}

impl MelodyWaveRuntime {
    pub fn schedule(&mut self, delay_ms: u64, wave: MelodyWave) {
        self.pending
            .push((crate::now_ms().saturating_add(delay_ms), wave));
    }
}

fn ahead(face: f32) -> (f32, f32) {
    let radians = face.to_radians();
    (radians.sin(), radians.cos())
}

fn turn(face: f32) -> f32 {
    face.rem_euclid(360.0)
}

fn ring(x: f32, z: f32, face: f32, count: usize, length: f32) -> Vec<Lane> {
    (0..count)
        .map(|index| Lane {
            x,
            z,
            face: turn(face + index as f32 * 360.0 / count as f32),
            length,
            half_width: FIN_HALF_WIDTH,
        })
        .collect()
}

fn file(start: MapPoint, face: f32, length: f32) -> Vec<Lane> {
    let (dx, dz) = ahead(face);
    (0..3)
        .map(|index| {
            let side = (index as f32 - 1.0) * 5.0;
            Lane {
                x: start.x + dz * side,
                z: start.z - dx * side,
                face: turn(face),
                length,
                half_width: FIN_HALF_WIDTH,
            }
        })
        .collect()
}

fn triangle(world: &WorldData, scene: i64) -> Vec<Volley> {
    let map = world.map(scene);
    let (Some(right), Some(lower)) = (map.points.get(&78), map.points.get(&79)) else {
        return Vec::new();
    };
    let corners = [
        (right.x, right.z),
        (lower.x, lower.z),
        (2.0 * lower.x - right.x, right.z),
    ];
    let lanes = corners
        .iter()
        .enumerate()
        .flat_map(|(index, from)| {
            let to = corners[(index + 1) % corners.len()];
            let length = ((to.0 - from.0).powi(2) + (to.1 - from.1).powi(2)).sqrt();
            file(
                MapPoint {
                    x: from.0,
                    y: right.y,
                    z: from.1,
                    face: 0.0,
                },
                crate::facing_angle(from.0, from.1, to.0, to.1),
                length,
            )
        })
        .collect();
    vec![Volley { at_ms: 0, lanes }]
}

fn square_side(start: MapPoint, middle: MapPoint, length: f32) -> Vec<Lane> {
    let (dx, dz) = ahead(start.face);
    (-8..=8)
        .filter_map(|step| {
            let x = start.x + dz * step as f32 * 10.0;
            let z = start.z - dx * step as f32 * 10.0;
            (((x - middle.x) * dz - (z - middle.z) * dx).abs() <= 41.0).then_some(Lane {
                x,
                z,
                face: start.face,
                length,
                half_width: FIN_HALF_WIDTH,
            })
        })
        .collect()
}

fn square(world: &WorldData, scene: i64, easy: bool) -> Vec<Volley> {
    let map = world.map(scene);
    let (Some(middle), Some(left), Some(right), Some(upper), Some(lower)) = (
        map.points.get(&ARENA_MIDDLE_POINT),
        map.points.get(&71),
        map.points.get(&73),
        map.points.get(&72),
        map.points.get(&74),
    ) else {
        return Vec::new();
    };
    let across = right.x - left.x;
    let along = lower.z - upper.z;
    let side = |start: MapPoint, length| square_side(start, *middle, length);
    let mut volleys = vec![Volley {
        at_ms: 0,
        lanes: [side(*left, across), side(*right, across)].concat(),
    }];
    if !easy {
        volleys.push(Volley {
            at_ms: 2_000,
            lanes: [side(*upper, along), side(*lower, along)].concat(),
        });
    }
    volleys
}

pub(super) fn volleys(
    world: &WorldData,
    scene: i64,
    logic: &str,
    origin: [f32; 3],
    face: f32,
) -> Vec<Volley> {
    let logic = logic.to_ascii_lowercase();
    let Some(suffix) = logic.strip_prefix(FIN_FAMILY) else {
        return Vec::new();
    };
    match suffix.as_bytes() {
        [b'1'] => vec![Volley {
            at_ms: 0,
            lanes: ring(origin[0], origin[2], face, 12, LONG_LANE),
        }],
        [b'2'] => (0..3)
            .map(|index| Volley {
                at_ms: index * 1_000,
                lanes: ring(
                    origin[0],
                    origin[2],
                    face + index as f32 * 360.0 / 8.0 / 3.0,
                    8,
                    LONG_LANE,
                ),
            })
            .collect(),
        [b'3'] => triangle(world, scene),
        [b'4', ..] => square(world, scene, suffix == "4_2"),
        _ => Vec::new(),
    }
}

pub(super) fn walls(world: &WorldData, scene: i64) -> Vec<Lane> {
    let map = world.map(scene);
    let Some(lower) = map.points.get(&74) else {
        return Vec::new();
    };
    (21..=25)
        .filter_map(|id| map.points.get(&id).copied())
        .map(|point| Lane {
            x: point.x,
            z: point.z,
            face: point.face,
            length: (lower.z - point.z).abs(),
            half_width: WALL_HALF_WIDTH,
        })
        .collect()
}

pub(super) fn in_vortex(at: [f32; 3], pos: [f32; 3]) -> bool {
    let distance = crate::distance_xz(at, pos);
    (VORTEX_INNER..=VORTEX_OUTER).contains(&distance)
}

impl MelodyWaveRuntime {
    #[allow(clippy::too_many_arguments)]
    pub fn plan_fins(
        &mut self,
        world: &WorldData,
        scene: i64,
        logic: &str,
        origin: [f32; 3],
        face: f32,
        height: f32,
        source: i64,
        damager: i64,
        skill: i32,
    ) -> bool {
        let logic = logic.to_ascii_lowercase();
        if !logic.starts_with(FIN_FAMILY) {
            return false;
        }
        let first = logic
            .as_bytes()
            .get(FIN_FAMILY.len())
            .is_some_and(|value| matches!(*value, b'1' | b'2'));
        let volleys = volleys(world, scene, &logic, origin, face);
        if volleys.is_empty() {
            return false;
        }
        for volley in volleys {
            let blow = if first { FIRST_BLOW_MS } else { SECOND_BLOW_MS } + volley.at_ms;
            let warning = if first { LONG_WARNING } else { SHORT_WARNING };
            let warning_ms = if first {
                LONG_WARNING_MS
            } else {
                SHORT_WARNING_MS
            };
            for lane in &volley.lanes {
                let warning_length = if first { LONG_LANE } else { SHORT_LANE };
                let mut offsets = vec![0.0];
                if lane.length > warning_length {
                    offsets.push(lane.length - warning_length);
                }
                for along in offsets {
                    self.schedule(
                        blow.saturating_sub(warning_ms),
                        MelodyWave::Warning {
                            source,
                            skill,
                            effect: warning,
                            pos: lane.at(along, height),
                            face: lane.face,
                        },
                    );
                }
            }
            let started_ms = crate::now_ms().saturating_add(blow);
            let end_ms = started_ms.saturating_add(
                volley
                    .lanes
                    .iter()
                    .map(|lane| swim_ms(*lane))
                    .max()
                    .unwrap_or(0),
            );
            let props = volley
                .lanes
                .iter()
                .map(|lane| {
                    let uid = crate::allocate_melody_prop_uid();
                    self.schedule(
                        blow,
                        MelodyWave::Prop(MelodyProp {
                            uid,
                            run_id: 0,
                            scene,
                            npc: FIN_NPC,
                            lane: *lane,
                            height,
                            born_ms: started_ms,
                            end_ms: started_ms.saturating_add(swim_ms(*lane)),
                            source,
                        }),
                    );
                    uid
                })
                .collect::<Vec<_>>();
            self.volleys.push(PropVolley {
                skill,
                source,
                damager,
                started_ms,
                end_ms,
                props,
                struck: HashSet::new(),
                last_tick_ms: None,
            });
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    pub fn plan_wall(
        &mut self,
        world: &WorldData,
        scene: i64,
        run_id: i64,
        height: f32,
        source: i64,
        damager: i64,
        skill: i32,
    ) -> bool {
        let lanes = walls(world, scene);
        if lanes.is_empty() {
            return false;
        }
        let started_ms = crate::now_ms().saturating_add(WALL_BLOW_MS);
        let props = lanes
            .iter()
            .map(|lane| {
                let uid = crate::allocate_melody_prop_uid();
                self.schedule(
                    WALL_BLOW_MS,
                    MelodyWave::Prop(MelodyProp {
                        uid,
                        run_id: 0,
                        scene,
                        npc: WALL_NPC,
                        lane: *lane,
                        height,
                        born_ms: started_ms,
                        end_ms: started_ms.saturating_add(swim_ms(*lane)),
                        source,
                    }),
                );
                uid
            })
            .collect::<Vec<_>>();
        self.volleys.push(PropVolley {
            skill,
            source,
            damager,
            started_ms,
            end_ms: started_ms
                .saturating_add(lanes.iter().map(|lane| swim_ms(*lane)).max().unwrap_or(0)),
            props,
            struck: HashSet::new(),
            last_tick_ms: None,
        });
        self.schedule(
            WALL_BLOW_MS - WALL_LOPE_LEAD_MS,
            MelodyWave::WallLope {
                run_id,
                duration_ms: WALL_LOPE_LEAD_MS + WALL_SWIM_MS,
            },
        );
        true
    }

    pub fn plan_vortex(&mut self, at: [f32; 3], source: i64, damager: i64, skill: i32) {
        for index in 0..VORTEX_PULSES {
            let offset = index * VORTEX_PULSE_MS;
            self.schedule(
                offset,
                MelodyWave::Warning {
                    source,
                    skill,
                    effect: VORTEX_WARNING,
                    pos: at,
                    face: 0.0,
                },
            );
            self.schedule(
                offset + VORTEX_WARNING_MS,
                MelodyWave::VortexStrike(VortexPulse {
                    skill,
                    source,
                    damager,
                    at,
                }),
            );
        }
    }
}

fn swim_ms(lane: Lane) -> u64 {
    (lane.length / BULLET_SPEED * 1_000.0).max(1.0) as u64
}

impl Lane {
    fn position(self, height: f32, now: u64, born_ms: u64, end_ms: u64) -> [f32; 3] {
        let duration = end_ms.saturating_sub(born_ms).max(1);
        let progress = if now < born_ms {
            0.0
        } else {
            (now.saturating_sub(born_ms) as f32 / duration as f32).min(1.0)
        };
        self.at(self.length * progress, height)
    }
}

impl MelodyProp {
    fn position(&self, now: u64) -> [f32; 3] {
        self.lane
            .position(self.height, now, self.born_ms, self.end_ms)
    }
}

fn prop_speed(prop: &MelodyProp) -> f32 {
    let duration_ms = prop.end_ms.saturating_sub(prop.born_ms).max(1);
    prop.lane.length * 1_000.0 / duration_ms as f32
}

impl LoopState {
    pub(super) fn melody_prop_entity(&self, prop: &MelodyProp, now: u64) -> EntityBase {
        let pos = prop.position(now);
        EntityBase {
            uuid: prop.uid as u64,
            entity_template_id: prop.npc as u64,
            entity_type: 10,
            entity_camp: 2,
            state: EntityState::Alive as i32,
            born_time_ms: prop.born_ms as i64,
            face: prop.lane.face,
            owner: prop.source,
            ai_master_entity_id: prop.source as u64,
            notify_type: ro3_proto::romsg::entity_base::NotifyType::All as i32,
            movement_info: Some(MovementInfo {
                pos: Some(Vec3 {
                    x: pos[0],
                    y: pos[1],
                    z: pos[2],
                }),
                server_time: now as i64,
                face: prop.lane.face,
                move_duration: prop.end_ms.saturating_sub(now).max(1) as i32,
                move_type: MovementType::MoveTypeWalk as i32,
                movement_walk: Some(MovementWalk {
                    dir: prop.lane.face,
                    speed: prop_speed(prop),
                    acc: 0.0,
                    end_height: prop.height,
                }),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    pub(super) fn tick_guild_challenge_melody_waves(&mut self) {
        let now = crate::now_ms();
        let mut due = Vec::new();
        for encounter in self.melody_encounters.values_mut() {
            encounter.waves.pending.retain(|(at_ms, wave)| {
                if *at_ms <= now {
                    due.push(wave.clone());
                    false
                } else {
                    true
                }
            });
        }
        for wave in due {
            self.apply_melody_wave(wave, now);
        }
        self.tick_guild_challenge_melody_props(now);
    }

    pub(super) fn apply_melody_wave(&mut self, wave: MelodyWave, now: u64) {
        match wave {
            MelodyWave::Warning {
                source,
                skill,
                effect,
                pos,
                face,
            } => {
                let Some(unit) = self.monsters.get(&source) else {
                    return;
                };
                if unit.life != crate::MonsterLife::Alive {
                    return;
                }
                let info = ro3_proto::romsg::SkillEffectDisplayNotify {
                    source_id: source,
                    master_id: source,
                    target_id: source,
                    effect_id: effect,
                    effect_type: 6,
                    target_pos: Some(Vec3 {
                        x: pos[0],
                        y: pos[1],
                        z: pos[2],
                    }),
                    angle: face,
                    skill_id: i64::from(skill),
                    ..Default::default()
                };
                self.broadcast_entity_at_instance(
                    unit.scene,
                    unit.instance_id,
                    crate::aoi::Entity::Monster(source),
                    pos,
                    0,
                    msg_id::SKILL_EFFECT_DISPLAY_NOTIFY,
                    &info,
                );
            }
            MelodyWave::Prop(mut prop) => {
                let Some(source) = self.monsters.get(&prop.source) else {
                    let run_id = self.melody_encounters.iter().find_map(|(run_id, runtime)| {
                        runtime
                            .waves
                            .volleys
                            .iter()
                            .any(|volley| volley.props.contains(&prop.uid))
                            .then_some(*run_id)
                    });
                    let Some(run_id) = run_id else {
                        return;
                    };
                    prop.run_id = run_id;
                    let entity = self.melody_prop_entity(&prop, now);
                    let movement = move_packet(&prop, now);
                    let pos = prop.position(now);
                    let viewers =
                        self.actor_viewers(prop.scene, prop.run_id, pos, crate::aoi::VIEW_RADIUS);
                    let view = ro3_proto::romsg::AoIViewChangeData {
                        bases: vec![entity],
                        ..Default::default()
                    };
                    for session_id in viewers {
                        self.send_game(session_id, msg_id::SYNC_AOI_VIEW, &view);
                        self.send_game(session_id, msg_id::MOVEMENT_CHANGE, &movement);
                    }
                    self.melody_props.insert(prop.uid, prop);
                    return;
                };
                if source.life != crate::MonsterLife::Alive {
                    return;
                }
                prop.run_id = source.instance_id;
                let scene = prop.scene;
                let entity = self.melody_prop_entity(&prop, now);
                let movement = move_packet(&prop, now);
                let pos = prop.position(now);
                let viewers = self.actor_viewers(scene, prop.run_id, pos, crate::aoi::VIEW_RADIUS);
                let view = ro3_proto::romsg::AoIViewChangeData {
                    bases: vec![entity],
                    ..Default::default()
                };
                for session_id in viewers {
                    self.send_game(session_id, msg_id::SYNC_AOI_VIEW, &view);
                    self.send_game(session_id, msg_id::MOVEMENT_CHANGE, &movement);
                }
                self.melody_props.insert(prop.uid, prop);
            }
            MelodyWave::RemoveProp(uid) => {
                let Some(prop) = self.melody_props.remove(&uid) else {
                    return;
                };
                let pos = prop.position(now);
                let leave = ro3_proto::romsg::AoIViewChangeData {
                    leave_aoi: vec![uid as u64],
                    ..Default::default()
                };
                for session_id in
                    self.actor_viewers(prop.scene, prop.run_id, pos, crate::aoi::LEAVE_RADIUS)
                {
                    self.send_game(session_id, msg_id::SYNC_AOI_VIEW, &leave);
                }
                for visible in self.aoi.values_mut() {
                    visible.remove(&crate::aoi::Entity::Npc(uid));
                }
            }
            MelodyWave::VortexStrike(pulse) => {
                let Some(damager) = self.monsters.get(&pulse.damager) else {
                    return;
                };
                if damager.life != crate::MonsterLife::Alive {
                    return;
                }
                let template = damager.template.clone();
                let scene = damager.scene;
                let instance_id = damager.instance_id;
                let Some(run) = self.guild_challenge.runs.get(&instance_id).cloned() else {
                    return;
                };
                let victims = self
                    .guild_challenge_room_members(&run)
                    .into_iter()
                    .filter_map(|session_id| {
                        let role = self.sessions.get(&session_id)?.role.as_ref()?;
                        (!role.dead
                            && !role.scene_loading
                            && role.scene == scene
                            && role.instance_id == instance_id
                            && in_vortex(pulse.at, role.pos))
                        .then_some((role.row.id, session_id))
                    })
                    .collect::<Vec<_>>();
                let cast = self.cast_serial;
                self.cast_serial = self.cast_serial.saturating_add(1);
                for (role_id, session_id) in victims {
                    if self.guild_challenge_melody_evades(
                        pulse.source,
                        session_id,
                        pulse.skill,
                        crate::now_ms(),
                    ) {
                        continue;
                    }
                    self.apply_monster_skill_hit(
                        pulse.damager,
                        &template,
                        pulse.skill,
                        role_id,
                        cast,
                        1000002,
                        true,
                        crate::MonsterDebuffMode::Boss,
                    );
                }
            }
            MelodyWave::WallLope {
                run_id,
                duration_ms,
            } => {
                self.open_melody_lope_window(run_id, now, duration_ms);
            }
        }
    }

    fn tick_guild_challenge_melody_props(&mut self, now: u64) {
        let mut strikes = Vec::new();
        let run_ids = self.melody_encounters.keys().copied().collect::<Vec<_>>();
        for run_id in run_ids {
            let Some(encounter) = self.melody_encounters.get(&run_id).cloned() else {
                continue;
            };
            let Some(run) = self.guild_challenge.runs.get(&encounter.run_id) else {
                continue;
            };
            let fighters = run
                .members
                .iter()
                .filter_map(|session_id| {
                    let role = self.sessions.get(session_id)?.role.as_ref()?;
                    (!role.dead
                        && !role.scene_loading
                        && role.scene == run.scene
                        && role.instance_id == run_id)
                        .then_some((*session_id, role.row.id, role.pos))
                })
                .collect::<Vec<_>>();
            for (volley_index, volley) in encounter.waves.volleys.iter().enumerate() {
                let Some(damager) = self.monsters.get(&volley.damager) else {
                    continue;
                };
                if damager.life != crate::MonsterLife::Alive {
                    continue;
                }
                let template = damager.template.clone();
                let previous_tick = volley.last_tick_ms.unwrap_or(volley.started_ms);
                for (session_id, role_id, pos) in &fighters {
                    if volley.struck.contains(session_id) {
                        continue;
                    }
                    if self.guild_challenge_melody_evades(
                        volley.source,
                        *session_id,
                        volley.skill,
                        now,
                    ) {
                        continue;
                    }
                    let hit = volley.props.iter().any(|uid| {
                        self.melody_props.get(uid).is_some_and(|prop| {
                            let duration = prop.end_ms.saturating_sub(prop.born_ms).max(1);
                            let after = prop.lane.length
                                * (previous_tick.saturating_sub(prop.born_ms) as f32
                                    / duration as f32)
                                    .min(1.0);
                            let up_to = prop.lane.length
                                * (now.saturating_sub(prop.born_ms) as f32 / duration as f32)
                                    .min(1.0);
                            now >= prop.born_ms && prop.lane.touches(after, up_to, *pos)
                        })
                    });
                    if hit {
                        strikes.push((
                            run_id,
                            volley_index,
                            volley.damager,
                            template.clone(),
                            volley.skill,
                            *role_id,
                            *session_id,
                        ));
                    }
                }
            }
            if let Some(runtime) = self.melody_encounters.get_mut(&run_id) {
                for volley in &mut runtime.waves.volleys {
                    volley.last_tick_ms = Some(now);
                }
            }
        }
        let mut struck_by_volley = std::collections::HashMap::<(i64, usize), Vec<u64>>::new();
        for (run_id, volley_index, _, _, _, _, session_id) in &strikes {
            struck_by_volley
                .entry((*run_id, *volley_index))
                .or_default()
                .push(*session_id);
        }
        for ((run_id, volley_index), hits) in struck_by_volley {
            if let Some(runtime) = self.melody_encounters.get_mut(&run_id) {
                if let Some(volley) = runtime.waves.volleys.get_mut(volley_index) {
                    volley.struck.extend(hits);
                }
            }
        }
        let expired = self
            .melody_props
            .iter()
            .filter_map(|(uid, prop)| (prop.end_ms <= now).then_some(*uid))
            .collect::<Vec<_>>();
        for uid in expired {
            self.apply_melody_wave(MelodyWave::RemoveProp(uid), now);
        }
        for encounter in self.melody_encounters.values_mut() {
            encounter.waves.volleys.retain(|volley| {
                volley.end_ms > now
                    || volley
                        .props
                        .iter()
                        .any(|uid| self.melody_props.contains_key(uid))
            });
        }
        let cast = self.cast_serial;
        self.cast_serial = self.cast_serial.saturating_add(1);
        for (_, _, damager, template, skill, role_id, session_id) in strikes {
            self.apply_monster_skill_hit(
                damager,
                &template,
                skill,
                role_id,
                cast,
                1000002,
                true,
                crate::MonsterDebuffMode::Boss,
            );
            let _ = session_id;
        }
    }

    pub(super) fn cleanup_guild_challenge_melody_waves(&mut self, run_id: i64) {
        if let Some(runtime) = self.melody_encounters.get_mut(&run_id) {
            runtime.waves.pending.clear();
            runtime.waves.volleys.clear();
        }
        let uids = self
            .melody_props
            .iter()
            .filter_map(|(uid, prop)| (prop.run_id == run_id).then_some(*uid))
            .collect::<Vec<_>>();
        for uid in uids {
            self.apply_melody_wave(MelodyWave::RemoveProp(uid), crate::now_ms());
        }
    }

    pub(super) fn melody_prop_candidates(
        &self,
        scene: i64,
        instance_id: i64,
    ) -> Vec<crate::aoi::Candidate> {
        self.melody_props
            .values()
            .filter(|prop| prop.scene == scene && prop.run_id == instance_id)
            .map(|prop| crate::aoi::Candidate {
                entity: crate::aoi::Entity::Npc(prop.uid),
                pos: prop.position(crate::now_ms()),
            })
            .collect()
    }
}

fn move_packet(prop: &MelodyProp, now: u64) -> MovementChangeNtf {
    MovementChangeNtf {
        uid: prop.uid,
        trans_type: MovementTransitionType::MoveTransNormal as i32,
        movement_info: Some(MovementInfo {
            pos: Some(Vec3 {
                x: prop.lane.x,
                y: prop.height,
                z: prop.lane.z,
            }),
            server_time: now as i64,
            face: prop.lane.face,
            move_duration: prop.end_ms.saturating_sub(prop.born_ms).max(1) as i32,
            move_type: MovementType::MoveTypeWalk as i32,
            movement_walk: Some(MovementWalk {
                dir: prop.lane.face,
                speed: prop_speed(prop),
                acc: 0.0,
                end_height: prop.height,
            }),
            ..Default::default()
        }),
    }
}

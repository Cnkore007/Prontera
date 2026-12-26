//! Melody's authored Shadows and invulnerable Almagia casters.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::guild_challenge_melody_bullets::{
    MelodyWaveRuntime, FIN_FAMILY, VORTEX_STEM, WALL_STEM,
};
use crate::LoopState;
use ro3_data::{int, MapPoint};

const HARP_STEM: &str = "s01_gve01_skill08_1";
const LAST_HARP_STEM: &str = "s01_gve01_skill08_2";
const HARP_SKILL: i32 = 6_008_100;
const ALMAGIA_CAMP: i64 = 2;

#[derive(Debug, Clone)]
pub(super) struct MelodyUnitSpec {
    pub npc: i32,
    pub point: i64,
    pub hidden: bool,
}

#[derive(Debug, Clone)]
pub(super) struct MelodyCastSequence {
    pub caster: i64,
    pub rows: Vec<i32>,
    pub next: usize,
    pub retry_ms: u64,
    pub serial: u64,
    pub gone_after: bool,
    pub harp: bool,
}

#[derive(Debug, Clone)]
pub(super) struct MelodyEncounterRuntime {
    pub run_id: i64,
    pub specs: Vec<MelodyUnitSpec>,
    pub spawned: HashSet<i64>,
    pub shadows: HashSet<i64>,
    pub almagias: HashSet<i64>,
    pub almagia_leave_ms: HashMap<i64, u64>,
    pub casts: Vec<MelodyCastSequence>,
    pub waves: MelodyWaveRuntime,
    pub next_tick_ms: u64,
}

impl MelodyEncounterRuntime {
    pub fn new(run_id: i64, specs: Vec<MelodyUnitSpec>) -> Self {
        Self {
            run_id,
            specs,
            spawned: HashSet::new(),
            shadows: HashSet::new(),
            almagias: HashSet::new(),
            almagia_leave_ms: HashMap::new(),
            casts: Vec::new(),
            waves: MelodyWaveRuntime::default(),
            next_tick_ms: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MelodyStep {
    Harp,
    WaterWall,
    Vortex,
    Shadows,
    LastHarp,
}

impl MelodyStep {
    pub fn at(index: usize) -> Option<Self> {
        match index {
            0 => Some(Self::Harp),
            1 => Some(Self::WaterWall),
            2 => Some(Self::Vortex),
            3 | 5 | 7 => Some(Self::Shadows),
            6 => Some(Self::LastHarp),
            _ => None,
        }
    }
}

pub(super) fn melody_specs(
    data: &ro3_data::GameData,
    scene: i64,
    level: i32,
) -> Vec<MelodyUnitSpec> {
    let mut rows = data
        .table("NpcLevelPointRespawnConfig")
        .values()
        .filter(|row| int(row, "_iMapid") == scene && int(row, "_iLevel") == i64::from(level))
        .collect::<Vec<_>>();
    rows.sort_by_key(|row| int(row, "_iId"));
    let specs = rows
        .into_iter()
        .filter_map(|row| {
            let npc = int(row, "_iNpcid") as i32;
            let config = data.row("NPCConfig", i64::from(npc))?;
            (int(config, "_iNPCType") == 1 && int(config, "_iCamp") == ALMAGIA_CAMP).then_some(
                MelodyUnitSpec {
                    npc,
                    point: int(row, "_iRespawnpointid"),
                    hidden: int(config, "_iNoSelected") == 1,
                },
            )
        })
        .collect::<Vec<_>>();
    if specs.iter().any(|spec| spec.hidden) {
        specs
    } else {
        Vec::new()
    }
}

impl LoopState {
    pub(super) fn play_melody_boss_skill(&mut self, uid: i64, skill_id: i64, now: u64) {
        let Some(unit) = self.monsters.get(&uid).cloned() else {
            return;
        };
        let Some(target) = self
            .melody_runs
            .iter()
            .find_map(|(run_id, melody)| (melody.boss == uid).then_some(*run_id))
            .and_then(|run_id| self.melody_nearest_target(run_id, unit.pos))
        else {
            return;
        };
        let Some(run_id) = self
            .melody_runs
            .iter()
            .find_map(|(run_id, melody)| (melody.boss == uid).then_some(*run_id))
        else {
            return;
        };
        self.melody_cast_skill(run_id, uid, skill_id as i32, target.0, target.1, now);
    }

    pub(super) fn begin_guild_challenge_melody_encounter(&mut self, run_id: i64) {
        let Some(run) = self.guild_challenge.runs.get(&run_id) else {
            return;
        };
        let specs = melody_specs(self.world_data.data().as_ref(), run.scene, run.difficulty);
        self.melody_encounters
            .insert(run_id, MelodyEncounterRuntime::new(run_id, specs));
    }

    pub(super) fn melody_script_unit(&self, run_id: i64, uid: i64) -> bool {
        self.melody_encounters
            .get(&run_id)
            .is_some_and(|runtime| runtime.spawned.contains(&uid))
    }

    pub(super) fn melody_almagia(&self, run_id: i64, uid: i64) -> bool {
        self.melody_encounters
            .get(&run_id)
            .is_some_and(|runtime| runtime.almagias.contains(&uid))
    }

    pub(super) fn tick_guild_challenge_melody_encounter(&mut self, run_id: i64) {
        let now = crate::now_ms();
        if self
            .melody_encounters
            .get(&run_id)
            .is_none_or(|runtime| runtime.next_tick_ms > now)
        {
            return;
        }
        if let Some(runtime) = self.melody_encounters.get_mut(&run_id) {
            runtime.next_tick_ms = now.saturating_add(500);
        }
        let leaving = self
            .melody_encounters
            .get(&run_id)
            .map(|runtime| {
                runtime
                    .almagia_leave_ms
                    .iter()
                    .filter_map(|(uid, leave_ms)| (*leave_ms <= now).then_some(*uid))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for uid in leaving {
            self.remove_guild_challenge_melody_unit(uid);
        }
        self.advance_guild_challenge_melody_casts(run_id, now);
    }

    pub(super) fn play_guild_challenge_melody_step(&mut self, run_id: i64, step: MelodyStep) {
        match step {
            MelodyStep::Harp | MelodyStep::LastHarp => {
                let Some(melody) = self.melody_runs.get(&run_id) else {
                    return;
                };
                let serial = melody.serial;
                let boss = melody.boss;
                let stem = if step == MelodyStep::Harp {
                    HARP_STEM
                } else {
                    LAST_HARP_STEM
                };
                if step == MelodyStep::LastHarp {
                    self.spawn_guild_challenge_melody_almagias(run_id);
                    let leave_ms = crate::now_ms().saturating_add(33_000);
                    if let Some(runtime) = self.melody_encounters.get_mut(&run_id) {
                        for uid in &runtime.almagias {
                            runtime.almagia_leave_ms.entry(*uid).or_insert(leave_ms);
                        }
                    }
                    if let Some(skill) = self.melody_stage_skill(boss, stem) {
                        self.queue_melody_cast(
                            run_id,
                            boss,
                            vec![skill],
                            serial,
                            true,
                            false,
                            false,
                        );
                    } else {
                        self.queue_melody_cast(
                            run_id,
                            boss,
                            vec![HARP_SKILL],
                            serial,
                            true,
                            false,
                            false,
                        );
                    }
                }
                if step == MelodyStep::Harp {
                    self.spawn_guild_challenge_melody_almagias(run_id);
                    let leave_ms = crate::now_ms().saturating_add(35_000);
                    if let Some(runtime) = self.melody_encounters.get_mut(&run_id) {
                        for uid in &runtime.almagias {
                            runtime.almagia_leave_ms.entry(*uid).or_insert(leave_ms);
                        }
                    }
                }
            }
            MelodyStep::WaterWall => {
                self.spawn_guild_challenge_melody_shadows(run_id);
                self.spawn_guild_challenge_melody_almagias(run_id);
                let almagias = self
                    .melody_encounters
                    .get(&run_id)
                    .map(|runtime| runtime.almagias.iter().copied().collect::<Vec<_>>())
                    .unwrap_or_default();
                for uid in almagias {
                    let Some(unit) = self.monsters.get_mut(&uid) else {
                        continue;
                    };
                    unit.scripted_idle = true;
                    unit.control.forbidden |= crate::forbidden_mask(1);
                }
                self.queue_guild_challenge_melody_almagia_casts(run_id, WALL_STEM, true);
            }
            MelodyStep::Vortex => {
                self.spawn_guild_challenge_melody_almagias(run_id);
                self.queue_guild_challenge_melody_almagia_casts(run_id, VORTEX_STEM, true);
            }
            MelodyStep::Shadows => self.spawn_guild_challenge_melody_shadows(run_id),
        }
    }

    fn melody_stage_skill(&self, uid: i64, stem: &str) -> Option<i32> {
        let unit = self.monsters.get(&uid)?;
        let book = unit.boss_skills.as_ref()?;
        book.runtime
            .book
            .skills
            .iter()
            .find(|skill| skill.logic.to_ascii_lowercase().starts_with(stem))
            .map(|skill| skill.id as i32)
    }

    fn melody_skill_rows(&self, uid: i64, stem: &str) -> Vec<i32> {
        let Some(unit) = self.monsters.get(&uid) else {
            return Vec::new();
        };
        unit.boss_skills
            .as_ref()
            .map(|rotation| {
                let mut rows = rotation
                    .runtime
                    .book
                    .skills
                    .iter()
                    .filter(|skill| skill.logic.to_ascii_lowercase().starts_with(stem))
                    .map(|skill| skill.id as i32)
                    .collect::<Vec<_>>();
                rows.sort_unstable();
                rows
            })
            .unwrap_or_default()
    }

    fn queue_guild_challenge_melody_almagia_casts(
        &mut self,
        run_id: i64,
        stem: &str,
        gone_after: bool,
    ) {
        let Some(runtime) = self.melody_encounters.get(&run_id) else {
            return;
        };
        let serial = self.melody_runs.get(&run_id).map_or(0, |run| run.serial);
        let casters = runtime.almagias.iter().copied().collect::<Vec<_>>();
        for caster in casters {
            let rows = self.melody_skill_rows(caster, stem);
            self.queue_melody_cast(run_id, caster, rows, serial, false, false, gone_after);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn queue_melody_cast(
        &mut self,
        run_id: i64,
        caster: i64,
        rows: Vec<i32>,
        serial: u64,
        harp: bool,
        _wall: bool,
        gone_after: bool,
    ) {
        let Some(runtime) = self.melody_encounters.get_mut(&run_id) else {
            return;
        };
        runtime.casts.retain(|cast| cast.caster != caster);
        runtime.casts.push(MelodyCastSequence {
            caster,
            rows,
            next: 0,
            retry_ms: 0,
            serial,
            gone_after,
            harp,
        });
        runtime.next_tick_ms = 0;
    }

    fn advance_guild_challenge_melody_casts(&mut self, run_id: i64, now: u64) {
        let Some(runtime) = self.melody_encounters.get(&run_id).cloned() else {
            return;
        };
        for mut cast in runtime.casts {
            let live = self.melody_runs.get(&run_id).is_some_and(|melody| {
                melody.serial == cast.serial
                    && self
                        .monsters
                        .get(&melody.boss)
                        .is_some_and(|unit| unit.life == crate::MonsterLife::Alive)
            });
            if !live {
                if let Some(runtime) = self.melody_encounters.get_mut(&run_id) {
                    runtime
                        .casts
                        .retain(|pending| pending.caster != cast.caster);
                }
                continue;
            }
            let Some(unit) = self.monsters.get(&cast.caster).cloned() else {
                continue;
            };
            if unit.life != crate::MonsterLife::Alive {
                if let Some(runtime) = self.melody_encounters.get_mut(&run_id) {
                    runtime
                        .casts
                        .retain(|pending| pending.caster != cast.caster);
                }
                continue;
            }
            if cast.next >= cast.rows.len() {
                if cast.gone_after && unit.busy_until_ms <= now {
                    self.remove_guild_challenge_melody_unit(cast.caster);
                    continue;
                }
                if let Some(runtime) = self.melody_encounters.get_mut(&run_id) {
                    runtime
                        .casts
                        .retain(|pending| pending.caster != cast.caster);
                }
                continue;
            }
            if now < cast.retry_ms {
                continue;
            }
            let target = self.melody_nearest_target(run_id, unit.pos);
            let Some((target_id, target_pos, _)) = target else {
                continue;
            };
            let skill_id = cast.rows[cast.next];
            if !self.melody_cast_skill(run_id, cast.caster, skill_id, target_id, target_pos, now) {
                cast.retry_ms = now.saturating_add(500);
                if let Some(runtime) = self.melody_encounters.get_mut(&run_id) {
                    if let Some(pending) = runtime
                        .casts
                        .iter_mut()
                        .find(|pending| pending.caster == cast.caster)
                    {
                        pending.retry_ms = cast.retry_ms;
                    }
                }
                continue;
            }
            if cast.harp {
                self.melody_harp_started(run_id, now);
            }
            cast.next += 1;
            cast.retry_ms = 0;
            if let Some(runtime) = self.melody_encounters.get_mut(&run_id) {
                if let Some(pending) = runtime
                    .casts
                    .iter_mut()
                    .find(|pending| pending.caster == cast.caster)
                {
                    pending.next = cast.next;
                    pending.retry_ms = 0;
                }
            }
        }
    }

    fn melody_nearest_target(&self, run_id: i64, at: [f32; 3]) -> Option<(i64, [f32; 3], u64)> {
        let run = self.guild_challenge.runs.get(&run_id)?;
        self.guild_challenge_room_members(run)
            .into_iter()
            .filter_map(|session_id| {
                let role = self.sessions.get(&session_id)?.role.as_ref()?;
                (!role.dead
                    && !role.scene_loading
                    && role.scene == run.scene
                    && role.instance_id == run_id)
                    .then_some((role.row.id, role.pos, session_id))
            })
            .min_by(|left, right| {
                crate::distance_xz(left.1, at)
                    .total_cmp(&crate::distance_xz(right.1, at))
                    .then(left.2.cmp(&right.2))
            })
    }

    fn melody_cast_skill(
        &mut self,
        run_id: i64,
        caster: i64,
        skill_id: i32,
        target_id: i64,
        target_pos: [f32; 3],
        now: u64,
    ) -> bool {
        if self.melody_almagia(run_id, caster) {
            if let Some(unit) = self.monsters.get_mut(&caster) {
                unit.control.forbidden &= !(crate::forbidden_mask(1) | crate::forbidden_mask(2));
            }
        }
        let Some(unit) = self.monsters.get(&caster).cloned() else {
            return false;
        };
        if unit.life != crate::MonsterLife::Alive
            || unit.busy_until_ms > now
            || unit.control.forbidden & crate::forbidden_mask(4) != 0
        {
            return false;
        }
        let Some(skill) =
            ro3_data::boss_skills::BossSkillSets::new(self.world_data.data(), Default::default())
                .script_skill(i64::from(skill_id))
        else {
            return false;
        };
        let effective_chant =
            crate::boss_skills::effective_chant_ms(self.world_data.data(), &unit, &skill, now);
        let chant_shift = effective_chant - skill.chant_ms.max(0);
        let busy_ms = skill.busy_ms().saturating_add(chant_shift).max(0);
        let face = crate::boss_skills::cast_face(unit.pos, target_pos);
        let effect_level = self
            .world_data
            .data()
            .row("SkillConfig", i64::from(skill_id))
            .map_or(0, |row| ro3_data::int(row, "_iSkillEffectLevel") as i32);
        let (message_id, info) = crate::boss_skills::build_use_in_skill(
            crate::boss_skills::OpenerWireInput {
                src_id: caster,
                skill: &skill,
                target_id,
                target_pos,
                face,
                session_id: self.cast_serial.saturating_add(1),
                now_ms: now as i64,
                chant_ms: effective_chant,
            },
            effect_level,
        );
        let cast_serial;
        {
            let Some(unit) = self.monsters.get_mut(&caster) else {
                return false;
            };
            if unit.boss_rotation.is_none() {
                let template = unit.template.clone();
                let mut book = ro3_data::boss_skills::BossSkillSets::new(
                    self.world_data.data(),
                    Default::default(),
                )
                .for_npc(
                    i64::from(template.npc_id),
                    i64::from(template.normal_attack),
                );
                if let Some(book) = book.as_mut() {
                    let book = Arc::make_mut(book);
                    for skill in &mut book.skills {
                        if skill.from_phase == usize::MAX {
                            skill.from_phase = 0;
                            skill.to_phase = usize::MAX;
                        }
                    }
                }
                unit.boss_rotation = book.and_then(|book| {
                    crate::boss_skills::BossRotation::new(
                        book,
                        Default::default(),
                        self.world_data.data(),
                    )
                });
            }
            let Some(rotation) = unit.boss_rotation.as_mut() else {
                return false;
            };
            rotation.runtime.engage(now as i64);
            rotation.runtime.cast_serial = rotation.runtime.cast_serial.saturating_add(1);
            rotation.runtime.busy_until_ms = (now as i64).saturating_add(busy_ms);
            rotation.runtime.next_special_ms = (now as i64).saturating_add(
                busy_ms
                    .saturating_add(rotation.runtime.options.global_cooldown_ms)
                    .max(skill.public_cd_ms),
            );
            cast_serial = rotation.runtime.cast_serial;
            let max_hits = rotation.runtime.options.max_hits_per_cast;
            unit.face = face;
            unit.busy_until_ms = now.saturating_add(busy_ms as u64);
            unit.next_swing_ms = unit.busy_until_ms;
            let waves = skill.logic.to_ascii_lowercase().starts_with(FIN_FAMILY)
                || skill.logic.to_ascii_lowercase().starts_with(WALL_STEM)
                || skill.logic.to_ascii_lowercase().starts_with(VORTEX_STEM);
            if waves {
                let height = self
                    .world_data
                    .map(unit.scene)
                    .points
                    .get(&20)
                    .map_or(unit.pos[1], |point| point.y);
                if let (Some(runtime), Some(boss)) = (
                    self.melody_encounters.get_mut(&run_id),
                    self.melody_runs.get(&run_id).map(|melody| melody.boss),
                ) {
                    if skill.logic.to_ascii_lowercase().starts_with(FIN_FAMILY) {
                        runtime.waves.plan_fins(
                            self.world_data.as_ref(),
                            unit.scene,
                            &skill.logic,
                            unit.pos,
                            face,
                            height,
                            caster,
                            boss,
                            skill_id,
                        );
                    } else if skill.logic.to_ascii_lowercase().starts_with(WALL_STEM) {
                        runtime.waves.plan_wall(
                            self.world_data.as_ref(),
                            unit.scene,
                            run_id,
                            height,
                            caster,
                            boss,
                            skill_id,
                        );
                    } else {
                        runtime.waves.plan_vortex(unit.pos, caster, boss, skill_id);
                    }
                }
            } else {
                Self::queue_boss_ground_warnings(
                    unit,
                    &skill,
                    cast_serial,
                    target_id,
                    target_pos,
                    face,
                    now,
                    effective_chant,
                );
                let center = if skill.area == ro3_data::boss_skills::BossSkillArea::AroundTarget {
                    target_pos
                } else {
                    unit.pos
                };
                for (index, delay) in
                    crate::boss_skills::attack_points_ms(self.world_data.data(), &skill, max_hits)
                        .into_iter()
                        .enumerate()
                {
                    unit.pending_boss_hits.push(crate::pending_boss_hit_at(
                        self.world_data.data(),
                        &skill,
                        self.cast_serial.saturating_add(1),
                        cast_serial,
                        now.saturating_add(delay).saturating_add_signed(chant_shift),
                        index,
                        index == 0,
                        target_id,
                        center,
                        face,
                    ));
                }
            }
        }
        self.cast_serial = self.cast_serial.saturating_add(1);
        let scene = unit.scene;
        let instance_id = unit.instance_id;
        let origin = unit.pos;
        self.broadcast_entity_at_instance(
            scene,
            instance_id,
            crate::aoi::Entity::Monster(caster),
            origin,
            0,
            message_id,
            &info,
        );
        true
    }

    fn melody_harp_started(&mut self, run_id: i64, now: u64) {
        let Some(boss) = self.melody_runs.get(&run_id).map(|melody| melody.boss) else {
            return;
        };
        let Some(unit) = self.monsters.get(&boss) else {
            return;
        };
        let cast_serial = unit
            .boss_rotation
            .as_ref()
            .map_or(0, |rotation| rotation.runtime.cast_serial);
        let until = unit.busy_until_ms;
        let Some(melody) = self.melody_runs.get_mut(&run_id) else {
            return;
        };
        let final_harp = melody.next >= 7;
        let skill_id = if final_harp {
            super::guild_challenge_melody::HARP_SKILL
        } else {
            melody.harp_skill_id
        };
        melody.harp_started = true;
        melody.harp_final = final_harp;
        melody.harp_skill_id = skill_id;
        melody.harp_until_ms = until;
        melody.harp_cast_serial = cast_serial;
        if melody.hold_until_ms > now {
            let late = now.saturating_sub(melody.hold_from_ms);
            if late > 500 {
                melody.hold_until_ms = melody.hold_until_ms.saturating_add(late);
                melody.hold_from_ms = now;
                let end = melody.hold_until_ms;
                if let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() {
                    for session_id in self.guild_challenge_room_members(&run) {
                        self.melody_give_lope(session_id, end);
                    }
                }
            }
        }
    }

    fn spawn_guild_challenge_melody_shadows(&mut self, run_id: i64) {
        let Some(runtime) = self.melody_encounters.get(&run_id).cloned() else {
            return;
        };
        let specs = runtime
            .specs
            .iter()
            .filter(|spec| !spec.hidden)
            .cloned()
            .collect::<Vec<_>>();
        for spec in specs {
            let Some(scene) = self.guild_challenge.runs.get(&run_id).map(|run| run.scene) else {
                continue;
            };
            let Some(at) = self.world_data.map(scene).points.get(&spec.point).copied() else {
                continue;
            };
            let standing = self.monsters.values().any(|unit| {
                unit.instance_id == run_id
                    && unit.life == crate::MonsterLife::Alive
                    && unit.template.npc_id == spec.npc
                    && crate::distance_xz(unit.home, [at.x, at.y, at.z]) < 1.0
            });
            if !standing {
                self.spawn_guild_challenge_melody_unit(run_id, spec, at);
            }
        }
    }

    fn spawn_guild_challenge_melody_almagias(&mut self, run_id: i64) {
        let Some(runtime) = self.melody_encounters.get(&run_id).cloned() else {
            return;
        };
        let specs = runtime
            .specs
            .iter()
            .filter(|spec| spec.hidden)
            .cloned()
            .collect::<Vec<_>>();
        for spec in specs {
            let exists = self.monsters.values().any(|unit| {
                unit.instance_id == run_id
                    && unit.life == crate::MonsterLife::Alive
                    && unit.template.npc_id == spec.npc
                    && self.melody_almagia(run_id, unit.uid)
            });
            if exists {
                continue;
            }
            let Some(scene) = self.guild_challenge.runs.get(&run_id).map(|run| run.scene) else {
                continue;
            };
            let Some(at) = self.world_data.map(scene).points.get(&spec.point).copied() else {
                continue;
            };
            self.spawn_guild_challenge_melody_unit(run_id, spec, at);
        }
    }

    fn spawn_guild_challenge_melody_unit(
        &mut self,
        run_id: i64,
        spec: MelodyUnitSpec,
        at: MapPoint,
    ) -> Option<i64> {
        let run = self.guild_challenge.runs.get(&run_id)?.clone();
        let template = self.monster_template(spec.npc)?;
        let mut unit = self.spawn_monster(
            run.scene,
            run_id,
            template,
            crate::SpawnPoint {
                id: i32::try_from(spec.point).unwrap_or(0),
                x: at.x,
                y: at.y,
                z: at.z,
                face: at.face,
                config_id: spec.npc,
            },
            -1,
            0,
        );
        let uid = unit.uid;
        unit.scripted_idle = spec.hidden;
        if spec.hidden {
            unit.control.forbidden |= crate::forbidden_mask(1);
        }
        self.monsters.insert(uid, unit);
        if let Some(runtime) = self.melody_encounters.get_mut(&run_id) {
            runtime.spawned.insert(uid);
            if spec.hidden {
                runtime.almagias.insert(uid);
            } else {
                runtime.shadows.insert(uid);
            }
        }
        self.sync_all_aoi();
        if !spec.hidden {
            if let Some((target, _, _)) = self.melody_nearest_target(run_id, [at.x, at.y, at.z]) {
                if let Some(unit) = self.monsters.get_mut(&uid) {
                    crate::engage(unit, target, crate::now_ms());
                }
            }
        } else {
            let fighters = self
                .guild_challenge_room_members(&run)
                .into_iter()
                .filter_map(|session_id| {
                    let role = self.sessions.get(&session_id)?.role.as_ref()?;
                    (!role.dead
                        && !role.scene_loading
                        && role.scene == run.scene
                        && role.instance_id == run_id)
                        .then_some(role.row.id)
                })
                .collect::<Vec<_>>();
            let now = crate::now_ms();
            for target in fighters {
                if let Some(unit) = self.monsters.get_mut(&uid) {
                    crate::engage(unit, target, now);
                }
            }
        }
        Some(uid)
    }

    pub(super) fn remove_guild_challenge_melody_unit(&mut self, uid: i64) {
        let Some(unit) = self.monsters.get(&uid) else {
            return;
        };
        let run_id = unit.instance_id;
        self.remove_corpse(uid, crate::now_ms());
        if let Some(runtime) = self.melody_encounters.get_mut(&run_id) {
            runtime.spawned.remove(&uid);
            runtime.shadows.remove(&uid);
            runtime.almagias.remove(&uid);
            runtime.almagia_leave_ms.remove(&uid);
            runtime.casts.retain(|cast| cast.caster != uid);
        }
    }

    pub(super) fn cleanup_guild_challenge_melody_encounter(&mut self, run_id: i64) {
        let Some(runtime) = self.melody_encounters.remove(&run_id) else {
            return;
        };
        for uid in runtime.spawned {
            self.remove_corpse(uid, crate::now_ms());
        }
    }
}

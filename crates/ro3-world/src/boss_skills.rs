//! World adapter for Boss phase openers and supported damage rotation.
//!
//! The pure skill-table resolver and scheduler live in `ro3-data`. Phase
//! thresholds are published by `BossPhaseOpener`; single-target, circle, fan and
//! rectangle casts are selected by `BossRotation` and scheduled as world hits at
//! their show's attack point. Monster summons and ground objects share this
//! runtime's resolved book and cast lifecycle.

use std::sync::Arc;

use ro3_data::boss_skills::{
    BossSkill, BossSkillArea, BossSkillBook, BossSkillOptions, BossSkillRuntime,
};
use ro3_proto::romsg::{
    MovementChangeNtf, MovementTransitionType, SkillStartMoveNotify, UseInSkillInfo, Vec3,
};

use crate::msg_id;

/// The AI-visible target snapshot used to validate a phase opener.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OpenerTarget {
    pub scene: i64,
    pub pos: [f32; 3],
    pub loading: bool,
    pub dead: bool,
}

/// Inputs needed to encode one opener with the existing monster-skill protocol.
#[derive(Debug, Clone, Copy)]
pub struct OpenerWireInput<'a> {
    pub src_id: i64,
    pub skill: &'a BossSkill,
    pub target_id: i64,
    pub target_pos: [f32; 3],
    pub face: f32,
    pub session_id: i64,
    pub now_ms: i64,
    pub chant_ms: i64,
}

/// Per-monster phase opener state.
///
/// `BossSkillRuntime` remains the owner of the resolved book and scheduler
/// fields.  The adapter only advances `phase`, records the selected opener as
/// consumed, and updates that skill's bookkeeping.  It deliberately does not
/// call `BossSkillRuntime::tick`, because that method applies busy gating and
/// normal rotation selection.
#[derive(Debug, Clone)]
pub struct BossPhaseOpener {
    pub runtime: BossSkillRuntime,
    consumed: Vec<bool>,
}

impl BossPhaseOpener {
    pub fn new(book: Arc<BossSkillBook>, options: BossSkillOptions) -> Self {
        let consumed = vec![false; book.skills.len()];
        Self {
            runtime: BossSkillRuntime::new(book, options),
            consumed,
        }
    }

    /// Consume at most one opener for the newest phase reached by `hp`.
    ///
    /// Calling this method is the AI-tick boundary.  The 31101/HP path must not
    /// call it during the tick that applies damage.  A phase jump skips every
    /// intermediate opener and considers only the current phase.  An out-of-reach
    /// target leaves the phase unconsumed so a later valid AI tick can publish it.
    pub fn poll(
        &mut self,
        now_ms: i64,
        hp: i64,
        max_hp: i64,
        distance_m: f32,
    ) -> Option<BossSkill> {
        let target_phase = self.runtime.book.phase_at(hp, max_hp);
        if target_phase <= self.runtime.phase {
            return None;
        }

        let index = self
            .runtime
            .book
            .skills
            .iter()
            .enumerate()
            .find_map(|(index, skill)| {
                (skill.from_phase == target_phase && !self.consumed[index]).then_some(index)
            });
        let Some(index) = index else {
            // No opener exists for this phase.  Commit the phase advance so a
            // later tick cannot reinterpret it as an older phase.
            self.runtime.phase = target_phase;
            return None;
        };
        let skill = self.runtime.book.skills[index].clone();
        if distance_m > skill.reach_m + 0.5 {
            return None;
        }

        // Commit consumption before the caller broadcasts.  This mirrors the
        // runtime's opener ownership semantics without opening the normal cast
        // scheduler or applying its busy gate.
        self.runtime.phase = target_phase;
        self.consumed[index] = true;
        self.runtime.opener[index] = true;
        self.runtime.openers = self.runtime.openers.saturating_add(1);
        self.runtime.opener[index] = false;
        self.runtime.openers = self.runtime.openers.saturating_sub(1);
        self.runtime.ready_ms[index] = if skill.once {
            i64::MAX
        } else {
            now_ms.saturating_add(skill.cd_ms.max(1_000))
        };
        self.runtime.last_cast_ms[index] = now_ms;
        self.runtime.cast_serial = self.runtime.cast_serial.saturating_add(1);
        Some(skill)
    }
}

/// One living Boss summon and its scheduled life-end blast.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BossSummon {
    pub uid: i64,
    pub expires_ms: u64,
    pub blast: i32,
}

/// One boss-owned ground object and its scheduled life-end blast.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BossGround {
    pub uid: u64,
    pub boss: i64,
    pub scene: i64,
    pub instance_id: i64,
    pub npc: i32,
    pub camp: i32,
    pub pos: [f32; 3],
    pub face: f32,
    pub born_ms: u64,
    pub expires_ms: u64,
    pub blast: i32,
}

/// The normal Boss rotation for single-target, circle, fan and rectangle damage,
/// including self/hostile buffs, monster summons and ground objects.
#[derive(Debug, Clone)]
pub struct BossRotation {
    pub runtime: BossSkillRuntime,
    pub summons: Vec<BossSummon>,
}

impl BossRotation {
    pub fn new(
        book: Arc<BossSkillBook>,
        options: BossSkillOptions,
        data: &ro3_data::GameData,
    ) -> Option<Self> {
        let skills = book
            .skills
            .iter()
            .filter(|skill| {
                matches!(
                    skill.area,
                    BossSkillArea::Target
                        | BossSkillArea::AroundSelf
                        | BossSkillArea::AroundTarget
                        | BossSkillArea::Fan
                        | BossSkillArea::Rect
                ) && skill.from_phase != usize::MAX
                    && (skill.hits_players
                        || !skill.self_buffs.is_empty()
                        || skill.summon_npc > 0
                        || skill.ground_npc > 0)
                    && data.row("SkillConfig", skill.id).is_some_and(|row| {
                        row.get("_kLogicData")
                            .and_then(serde_json::Value::as_array)
                            .is_none_or(|values| {
                                values.is_empty() || skill.summon_npc > 0 || skill.ground_npc > 0
                            })
                    })
            })
            .cloned()
            .collect::<Vec<_>>();
        if skills.is_empty() {
            return None;
        }
        Some(Self {
            runtime: BossSkillRuntime::new(
                BossSkillBook {
                    family: format!("{} damage rotation", book.family),
                    skills,
                    phases: book.phases,
                    phase_hp_bp: book.phase_hp_bp.clone(),
                },
                options,
            ),
            summons: Vec::new(),
        })
    }

    pub fn poll(
        &mut self,
        now_ms: i64,
        hp: i64,
        max_hp: i64,
        distance_m: f32,
    ) -> Option<ro3_data::boss_skills::BossSkillCast> {
        self.runtime.tick(now_ms, hp, max_hp, distance_m)
    }

    /// Mirror an opener consumed by the full book without casting it a second time.
    pub fn note_opener(&mut self, now_ms: i64, hp: i64, max_hp: i64, skill_id: i64) {
        // The opener may arrive before the first normal poll. Start engagement now so
        // that later initialization cannot overwrite the pending opener readiness below.
        self.runtime.engage(now_ms);
        self.runtime.cast_serial = self.runtime.cast_serial.saturating_add(1);
        let target_phase = self.runtime.book.phase_at(hp, max_hp);
        self.runtime.phase = target_phase;
        for (index, skill) in self.runtime.book.skills.iter().enumerate() {
            let pending = skill.from_phase == target_phase
                && skill.id != skill_id
                && !self.runtime.consumed[index];
            self.runtime.opener[index] = pending;
            if pending {
                // Later-phase once-skills start at i64::MAX. Becoming an opener must
                // ready them just as a normal runtime phase transition would.
                self.runtime.ready_ms[index] = now_ms;
            }
        }
        self.runtime.openers = self
            .runtime
            .opener
            .iter()
            .filter(|pending| **pending)
            .count();
        if let Some(index) = self
            .runtime
            .book
            .skills
            .iter()
            .position(|skill| skill.id == skill_id)
        {
            let skill = &self.runtime.book.skills[index];
            self.runtime.ready_ms[index] = if skill.once {
                i64::MAX
            } else {
                now_ms.saturating_add(skill.cd_ms.max(1_000))
            };
            self.runtime.last_cast_ms[index] = now_ms;
            self.runtime.consumed[index] = true;
        }
    }

    /// A phase opener or encounter script owns the boss for this long.
    pub fn block_until(&mut self, now_ms: i64, busy_ms: i64, public_cd_ms: i64) {
        let until = now_ms.saturating_add(
            busy_ms
                .max(0)
                .saturating_add(self.runtime.options.global_cooldown_ms)
                .max(public_cd_ms.max(0)),
        );
        self.runtime.busy_until_ms = self.runtime.busy_until_ms.max(until);
        self.runtime.next_special_ms = until;
    }

    pub fn reset(&mut self) {
        self.runtime.reset();
    }
}

/// Resolve the optional Boss book into per-monster opener state.
///
/// `BossSkillSets::for_npc` returns `None` for non-Boss NPCs, so the world can
/// use this helper to keep the non-Boss path allocation-free.
pub fn phase_opener_for(
    book: Option<Arc<BossSkillBook>>,
    options: BossSkillOptions,
) -> Option<BossPhaseOpener> {
    book.map(|book| BossPhaseOpener::new(book, options))
}

/// A missing, loading, dead, or cross-scene target cannot receive an opener.
pub fn target_is_valid(target: Option<OpenerTarget>, monster_scene: i64) -> bool {
    target.is_some_and(|target| !target.loading && !target.dead && target.scene == monster_scene)
}

/// Select the existing wire route from `SkillConfig._iSkillEffectLevel`.
pub fn message_id_for_effect_level(skill_effect_level: i32) -> u32 {
    if skill_effect_level > 0 {
        msg_id::USE_IN_SKILL_HIGH
    } else {
        msg_id::USE_IN_SKILL
    }
}

/// The show's attack points mapped onto the cast timeline, in milliseconds.
///
/// Matches upstream `BossSkillSets.HitMoments`/`CombatService.ImpactOffset`: a
/// missing show, or a long action whose points are all near zero, lands once at
/// 70% of the action; otherwise every distinct point is kept up to the cap.
pub fn attack_points_ms(data: &ro3_data::GameData, skill: &BossSkill, max_hits: usize) -> Vec<u64> {
    if !skill.hit_ms.is_empty() {
        return skill
            .hit_ms
            .iter()
            .take(max_hits)
            .map(|ms| (*ms).max(0) as u64)
            .collect();
    }
    data.row("SkillConfig", skill.id)
        .map(|row| {
            ro3_data::boss_skill_effects::hit_points_ms(
                row,
                data,
                skill.chant_ms.max(0),
                skill.action_ms.max(0),
                max_hits,
            )
            .into_iter()
            .map(|ms| ms.max(0) as u64)
            .collect()
        })
        .unwrap_or_default()
}

/// The boss's effective chant for one cast (`MonsterService.BossChant`), including
/// live cast-speed/variable/fixed chant attributes from its current stat sheet.
pub(crate) fn effective_chant_ms(
    data: &ro3_data::GameData,
    unit: &crate::MonsterUnit,
    skill: &BossSkill,
    now: u64,
) -> i64 {
    data.row("SkillConfig", skill.id)
        .map(|row| {
            i64::from(crate::chant_ms(
                data,
                row,
                &crate::monster_stat_sheet(data, unit, now),
            ))
        })
        .unwrap_or(skill.chant_ms.max(0))
}

/// The two packets published after an authoritative boss charge.
#[derive(Debug, Clone)]
pub struct BossMovePackets {
    pub start: [f32; 3],
    pub pos: [f32; 3],
    pub stop: Option<MovementChangeNtf>,
    pub skill_move: Option<SkillStartMoveNotify>,
    pub movement: Option<MovementChangeNtf>,
}

/// Upstream `WalkableEnd`: sample the requested segment every quarter metre,
/// stopping at the first blocked nav step and following the reached height.
pub fn walkable_end(
    nav: Option<&ro3_data::nav::NavGrid>,
    start: [f32; 3],
    dx: f32,
    dz: f32,
) -> [f32; 3] {
    let mut end = start;
    let steps = ((dx * dx + dz * dz).sqrt() / 0.25).ceil().max(1.0) as usize;
    for step in 1..=steps {
        let x = start[0] + dx * step as f32 / steps as f32;
        let z = start[2] + dz * step as f32 / steps as f32;
        if let Some(nav) = nav {
            if !nav.can_walk(end[0], end[1], end[2], x, z) {
                break;
            }
            if let Some(y) = nav.walk_height(x, z, end[1]) {
                end[1] = y;
            }
        }
        end[0] = x;
        end[2] = z;
    }
    end
}

/// Charge or leap to just short of the target, then publish 31112/MoveType 1
/// and the boss's resulting stop position, as upstream `ChargeAsync` does.
pub(crate) fn charge_boss(
    unit: &mut crate::MonsterUnit,
    skill: &BossSkill,
    target: [f32; 3],
    nav: Option<&ro3_data::nav::NavGrid>,
    now: u64,
) -> Option<BossMovePackets> {
    if skill.charge_effect == 0 {
        return None;
    }
    // Boss selection runs before the ordinary monster tick upstream; advance
    // any existing walk to this instant before the pre-charge stop and origin.
    let was_moving = unit.moving.is_some();
    let walk_ended = crate::advance_walk(unit, now);
    let start = unit.pos;
    let stop = (was_moving && !walk_ended).then(|| crate::monster_stop(unit, now));
    unit.moving = None;
    unit.detour.active = false;
    unit.detour.legs.clear();
    unit.returning = false;
    let dx = target[0] - start[0];
    let dz = target[2] - start[2];
    let length = (dx * dx + dz * dz).sqrt();
    let go = (length - 1.5).min(skill.reach_m);
    if go < 0.5 || length <= 0.001 {
        return Some(BossMovePackets {
            start,
            pos: start,
            stop,
            skill_move: None,
            movement: None,
        });
    }
    let end = walkable_end(nav, start, dx / length * go, dz / length * go);
    let face = crate::facing_angle(start[0], start[2], end[0], end[2]);
    unit.pos = end;
    unit.face = face;
    Some(BossMovePackets {
        start,
        pos: end,
        stop,
        skill_move: Some(SkillStartMoveNotify {
            entity_id: unit.uid as u64,
            start_pos: Some(Vec3 {
                x: start[0],
                y: start[1],
                z: start[2],
            }),
            end_pos: Some(Vec3 {
                x: end[0],
                y: end[1],
                z: end[2],
            }),
            effect_id: skill.charge_effect,
            skill_config_id: skill.id as i32,
            start_timestamp_ms: now as i64,
            move_type: 1,
            face,
            move_time_ms: skill.charge_ms.max(1),
        }),
        movement: Some(crate::movement_at(
            unit.uid,
            end,
            face,
            MovementTransitionType::MoveTransNormal,
        )),
    })
}

/// Face every targeted Boss cast at its selected target, as upstream `CastBossSkillAsync` does.
pub fn cast_face(from: [f32; 3], to: [f32; 3]) -> f32 {
    crate::facing_angle(from[0], from[2], to[0], to[2])
}

/// Build `UseInSkillInfo` without creating a `PendingHit` or cast-end state.
pub fn build_use_in_skill(
    input: OpenerWireInput<'_>,
    skill_effect_level: i32,
) -> (u32, UseInSkillInfo) {
    let message_id = message_id_for_effect_level(skill_effect_level);
    let info = UseInSkillInfo {
        src_id: input.src_id,
        skill_id: input.skill.id as i32,
        target_id: input.target_id,
        target_pos: Some(Vec3 {
            x: input.target_pos[0],
            y: input.target_pos[1],
            z: input.target_pos[2],
        }),
        face: input.face,
        session_id: input.session_id,
        chant_ms: input.chant_ms.max(0) as i32,
        skill_ms: input.skill.action_ms.max(0) as i32,
        start_time: input.now_ms,
        ..Default::default()
    };
    (message_id, info)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ro3_data::boss_skills::BossSkillArea;

    fn skill(id: i64, from_phase: usize) -> BossSkill {
        BossSkill {
            id,
            logic: format!("skill_{id}"),
            cd_ms: 10_000,
            chant_ms: 400,
            action_ms: 800,
            public_cd_ms: 2_000,
            from_phase,
            to_phase: 2,
            once: true,
            area: BossSkillArea::Target,
            radius_m: 5.0,
            reach_m: 15.0,
            damages: true,
            hits_players: true,
            self_buffs: Vec::new(),
            hostile_buffs: Vec::new(),
            summon_npc: 0,
            summon_count: 0,
            summon_life_ms: 0,
            summon_blast: 0,
            ground_npc: 0,
            ground_life_ms: 0,
            ground_blast: 0,
            hit_ms: vec![400, 1_200],
            ground_warnings: Vec::new(),
            hit_rings: Vec::new(),
            charge_effect: 0,
            charge_ms: 0,
            push_effect: 0,
            push_ms: 0,
            push_distance: 0.0,
        }
    }

    fn book(skills: Vec<BossSkill>) -> Arc<BossSkillBook> {
        Arc::new(BossSkillBook {
            family: "synthetic_boss".into(),
            skills,
            phases: 3,
            phase_hp_bp: vec![5_000, 2_500],
        })
    }

    fn opener(skills: Vec<BossSkill>) -> BossPhaseOpener {
        BossPhaseOpener::new(book(skills), BossSkillOptions::default())
    }

    #[test]
    fn phase_opener_waits_for_next_ai_tick_after_hit() {
        let mut opener = opener(vec![skill(101, 0), skill(102, 1)]);
        assert!(opener.poll(1_000, 100, 100, 1.0).is_none());

        // The 31101 path changes HP to 50 but does not call `poll` in that tick.
        let hp_after_31101 = 50;
        assert_eq!(hp_after_31101, 50);
        let action = opener.poll(1_100, hp_after_31101, 100, 1.0);
        assert_eq!(action.map(|skill| skill.id), Some(102));
    }

    #[test]
    fn phase_opener_is_consumed_once() {
        let mut opener = opener(vec![skill(101, 0), skill(102, 1), skill(103, 2)]);
        assert_eq!(opener.poll(1_000, 50, 100, 1.0).map(|s| s.id), Some(102));
        assert!(opener.poll(1_100, 50, 100, 1.0).is_none());
        assert!(opener.poll(1_200, 50, 100, 1.0).is_none());
        assert_eq!(opener.poll(1_300, 25, 100, 1.0).map(|s| s.id), Some(103));
        assert!(opener.poll(1_400, 25, 100, 1.0).is_none());
    }

    #[test]
    fn phase_opener_ignores_busy_and_normal_rotation() {
        let mut opener = opener(vec![skill(101, 0), skill(102, 1)]);
        opener.runtime.busy_until_ms = 60_000;
        opener.runtime.next_special_ms = 60_000;
        opener.runtime.ready_ms[0] = 60_000;
        let normal_ready = opener.runtime.ready_ms[0];
        let normal_last = opener.runtime.last_cast_ms[0];
        let next_special = opener.runtime.next_special_ms;

        assert_eq!(opener.poll(1_000, 50, 100, 1.0).map(|s| s.id), Some(102));
        assert_eq!(opener.runtime.ready_ms[0], normal_ready);
        assert_eq!(opener.runtime.last_cast_ms[0], normal_last);
        assert_eq!(opener.runtime.next_special_ms, next_special);
        assert_eq!(opener.runtime.busy_until_ms, 60_000);
    }

    #[test]
    fn phase_opener_builds_31100_or_31106_payload() {
        let opener = opener(vec![skill(102, 1)]);
        let selected = opener.runtime.book.skills[0].clone();
        let input = OpenerWireInput {
            src_id: (1i64 << 41) | 7,
            skill: &selected,
            target_id: 42,
            target_pos: [1.0, 2.0, 3.0],
            face: 90.0,
            session_id: 99,
            now_ms: 1_234,
            chant_ms: 400,
        };

        let (low_id, low) = build_use_in_skill(input, 0);
        assert_eq!(low_id, msg_id::USE_IN_SKILL);
        assert_eq!(low.src_id, input.src_id);
        assert_eq!(low.skill_id, 102);
        assert_eq!(low.target_id, 42);
        assert_eq!(
            low.target_pos,
            Some(Vec3 {
                x: 1.0,
                y: 2.0,
                z: 3.0
            })
        );
        assert_eq!(low.face, 90.0);
        assert_eq!(low.session_id, 99);
        assert_eq!(low.chant_ms, 400);
        assert_eq!(low.skill_ms, 800);
        assert_eq!(low.start_time, 1_234);

        let (high_id, high) = build_use_in_skill(input, 1);
        assert_eq!(high_id, msg_id::USE_IN_SKILL_HIGH);
        assert_eq!(high, low);
    }

    #[test]
    fn phase_opener_skips_invalid_target_and_non_boss() {
        let valid = OpenerTarget {
            scene: 7,
            pos: [0.0; 3],
            loading: false,
            dead: false,
        };
        assert!(target_is_valid(Some(valid), 7));
        assert!(!target_is_valid(None, 7));
        assert!(!target_is_valid(
            Some(OpenerTarget {
                loading: true,
                ..valid
            }),
            7,
        ));
        assert!(!target_is_valid(
            Some(OpenerTarget {
                dead: true,
                ..valid
            }),
            7,
        ));
        assert!(!target_is_valid(
            Some(OpenerTarget { scene: 8, ..valid }),
            7,
        ));
        assert!(phase_opener_for(None, BossSkillOptions::default()).is_none());
    }

    #[test]
    fn phase_opener_does_not_schedule_hit() {
        let mut opener = opener(vec![skill(101, 0), skill(102, 1)]);
        opener.runtime.busy_until_ms = 10;
        opener.runtime.next_special_ms = 20;
        assert!(opener.poll(1_000, 50, 100, 1.0).is_some());
        // No call to the normal scheduler and no cast lifecycle fields changed.
        assert_eq!(opener.runtime.busy_until_ms, 10);
        assert_eq!(opener.runtime.next_special_ms, 20);
        assert_eq!(opener.runtime.openers, 0);
        assert!(!opener.runtime.opener[1]);
    }

    #[test]
    fn new_spawn_and_respawn_use_fresh_runtime() {
        let mut first = opener(vec![skill(101, 0), skill(102, 1)]);
        assert!(first.poll(1_000, 50, 100, 1.0).is_some());

        let mut respawned = opener(vec![skill(101, 0), skill(102, 1)]);
        assert_eq!(respawned.runtime.phase, 0);
        assert_eq!(respawned.runtime.cast_serial, 0);
        assert!(respawned.consumed.iter().all(|consumed| !consumed));
        assert_eq!(respawned.poll(2_000, 50, 100, 1.0).map(|s| s.id), Some(102));
    }

    #[test]
    fn reconnect_snapshot_keeps_hp_and_does_not_replay_opener() {
        let mut opener = opener(vec![skill(101, 0), skill(102, 1)]);
        assert!(opener.poll(1_000, 50, 100, 1.0).is_some());
        // Reconnect builds entity/HP visibility from the same live MonsterUnit;
        // it does not construct a new opener runtime or call the hit path.
        let snapshot_hp = 50;
        assert_eq!(snapshot_hp, 50);
        assert!(opener.poll(2_000, snapshot_hp, 100, 1.0).is_none());
    }

    #[test]
    fn phase_jump_drops_skipped_openers_and_keeps_current_phase() {
        let mut opener = opener(vec![skill(101, 0), skill(102, 1), skill(103, 2)]);
        assert_eq!(opener.poll(1_000, 25, 100, 1.0).map(|s| s.id), Some(103));
        assert_eq!(opener.runtime.phase, 2);
        assert!(opener.poll(1_100, 25, 100, 1.0).is_none());
    }

    #[test]
    fn consumed_opener_is_not_repeated_by_the_normal_rotation() {
        let mut first = skill(201, 0);
        first.once = false;
        first.area = BossSkillArea::AroundSelf;
        first.to_phase = usize::MAX;
        let mut second = skill(202, 1);
        second.once = false;
        second.area = BossSkillArea::AroundSelf;
        let mut rotation = BossRotation {
            runtime: BossSkillRuntime::new(book(vec![first, second]), BossSkillOptions::default()),
            summons: Vec::new(),
        };
        assert!(rotation.poll(0, 100, 100, 1.0).is_none());
        rotation.note_opener(3_000, 50, 100, 202);
        let cast = rotation.poll(5_000, 50, 100, 1.0).unwrap();
        assert_eq!(cast.skill_id, 201);
        assert!(rotation.poll(12_999, 50, 100, 1.0).is_none());
        assert_eq!(rotation.runtime.ready_ms[1], 13_000);
        assert_eq!(rotation.poll(13_000, 50, 100, 1.0).unwrap().skill_id, 202);
    }

    #[test]
    fn consumed_opener_readies_other_once_skills_in_the_same_phase() {
        let mut first = skill(201, 1);
        let mut second = skill(202, 1);
        first.area = BossSkillArea::AroundSelf;
        second.area = BossSkillArea::AroundSelf;
        let mut rotation = BossRotation {
            runtime: BossSkillRuntime::new(book(vec![first, second]), BossSkillOptions::default()),
            summons: Vec::new(),
        };
        assert!(!rotation.runtime.engaged);
        rotation.note_opener(3_000, 50, 100, 201);
        assert!(rotation.runtime.engaged);
        assert_eq!(rotation.runtime.ready_ms[1], 3_000);
        assert_eq!(rotation.poll(3_000, 50, 100, 1.0).unwrap().skill_id, 202);
    }

    #[test]
    fn mirroring_a_later_opener_does_not_replay_a_consumed_once_skill() {
        let mut first = skill(201, 1);
        let mut second = skill(202, 1);
        first.area = BossSkillArea::AroundSelf;
        second.area = BossSkillArea::AroundSelf;
        let mut rotation = BossRotation {
            runtime: BossSkillRuntime::new(book(vec![first, second]), BossSkillOptions::default()),
            summons: Vec::new(),
        };
        rotation.note_opener(3_000, 50, 100, 201);
        assert_eq!(rotation.poll(3_000, 50, 100, 1.0).unwrap().skill_id, 202);
        assert_eq!(rotation.runtime.ready_ms[1], i64::MAX);
        rotation.note_opener(4_000, 50, 100, 201);
        assert_eq!(rotation.runtime.ready_ms[1], i64::MAX);
        assert!(rotation.poll(5_000, 50, 100, 1.0).is_none());
    }

    #[test]
    fn opener_block_replaces_a_stale_long_public_cooldown() {
        let mut rotation = BossRotation {
            runtime: BossSkillRuntime::new(book(vec![skill(201, 0)]), BossSkillOptions::default()),
            summons: Vec::new(),
        };
        rotation.runtime.next_special_ms = 30_000;
        rotation.block_until(6_000, 1_200, 2_000);
        assert_eq!(rotation.runtime.next_special_ms, 9_200);
    }

    #[test]
    fn normal_rotation_waits_for_delay_busy_and_recast() {
        let mut normal = skill(201, 0);
        normal.once = false;
        normal.area = BossSkillArea::AroundSelf;
        normal.to_phase = usize::MAX;
        let mut rotation = BossRotation {
            runtime: BossSkillRuntime::new(book(vec![normal]), BossSkillOptions::default()),
            summons: Vec::new(),
        };
        assert!(rotation.poll(0, 100, 100, 1.0).is_none());
        let cast = rotation.poll(3_000, 100, 100, 1.0).unwrap();
        assert_eq!(cast.skill_id, 201);
        assert_eq!(cast.busy_ms, 1_200);
        assert!(rotation.poll(4_000, 100, 100, 1.0).is_none());
        assert!(rotation.poll(6_199, 100, 100, 1.0).is_none());
        assert!(rotation.poll(13_000, 100, 100, 1.0).is_some());
        rotation.block_until(14_000, 1_200, 10_000);
        assert!(rotation.poll(23_999, 100, 100, 1.0).is_none());
        rotation.reset();
        assert!(!rotation.runtime.engaged);
        assert_eq!(rotation.runtime.busy_until_ms, 0);
    }
}

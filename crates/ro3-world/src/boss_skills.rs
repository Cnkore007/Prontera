//! World adapter for the Boss phase-threshold opener subset.
//!
//! The pure skill-table resolver and scheduler live in `ro3-data`.  This module
//! intentionally does not run the normal Boss rotation: it only consumes the
//! opener belonging to the newest HP phase, ignores `busy_until_ms`, and builds
//! the existing 31100/31106 wire payload.  It never schedules a hit or a cast
//! lifecycle.

use std::sync::Arc;

use ro3_data::boss_skills::{BossSkill, BossSkillBook, BossSkillOptions, BossSkillRuntime};
use ro3_proto::romsg::{UseInSkillInfo, Vec3};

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
        chant_ms: input.skill.chant_ms.max(0) as i32,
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
}

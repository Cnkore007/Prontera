//! Temple of Melody's 30% Opening Movement.
//!
//! Upstream `MelodyStaffService.cs`. The handbook fixes the colour/touch
//! contract; the three-round timing, note counts, touch radius, knockback and
//! 30%-max-HP blast remain inferred from the server-only script.

use rand::seq::SliceRandom;
use rand::SeedableRng;
use std::collections::HashMap;

use ro3_proto::romsg::{
    AoIProperty, AoiAttrChange, DungeonEventNotify, DungeonEventType, EventParams, MsgSource,
    SkillEffectDisplayNotify, SkillStartMoveNotify, SystemBoardCastMsgNtf, UseInSkillInfo,
};

use super::guild_challenge::Run;
use super::guild_challenge_whale::TRANSFORM_MARK;
use crate::{msg_id, scripted};

const RED: usize = 0;
const BLUE: usize = 1;
const STAGE_MS: u64 = 52_000;
const FIRST_NOTES_MS: u64 = 5_633;
const NOTE_ROUND_MS: u64 = 15_000;
const NOTE_ROUNDS: u64 = 3;
const NOTE_TOUCH_METERS: f32 = 4.0;
const NOTE_KNOCK_METERS: f32 = 4.0;
const NOTE_KNOCK_AGAIN_MS: u64 = 1_000;
const NOTE_FADE_MS: u64 = 500;
const REBUILD_GAP_MS: u64 = 1_500;
const STAGE_AFTER_CAST_MS: u64 = 900;
const CAMERA: i32 = 57;
const CAMERA_FADE_MS: i32 = 1_000;
const MUSIC: i32 = 301_111_701;
const CAMERA_MASK_VAR: i32 = 10;
const STAGE_EFFECTS: [i32; 5] = [6_009_001, 6_009_002, 6_009_003, 6_009_004, 6_009_007];
const KNOCK_EFFECT: i32 = 4_339_915;
const BLAST_BP: u32 = 3_000;
const MOVEMENT_STEM: &str = "S01_gve01_skill09_1";
const FIRST_NOTE_POINT: i64 = 43;
const LAST_NOTE_POINT: i64 = 57;
const PLAYERS_PER_EXTRA_NOTE: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct NoteColour {
    pub buff: i32,
    pub ring: i32,
    pub form: i64,
    pub npc: i32,
    pub taken: i32,
    pub blast: i32,
    pub prompt: i32,
}

pub(super) const COLOURS: [NoteColour; 2] = [
    NoteColour {
        buff: 6_000_102,
        ring: 6_000_601,
        form: 10,
        npc: 6_000_016,
        taken: 6_009_013,
        blast: 6_009_015,
        prompt: 4_200_003,
    },
    NoteColour {
        buff: 6_000_303,
        ring: 6_000_701,
        form: 11,
        npc: 6_000_017,
        taken: 6_009_014,
        blast: 6_009_016,
        prompt: 4_200_004,
    },
];

#[derive(Debug, Clone)]
pub(super) struct GiantNote {
    pub point: i64,
    pub colour: usize,
    pub pos: [f32; 3],
    pub fade_at_ms: u64,
}

#[derive(Debug)]
pub(super) struct StaffRun {
    pub boss: i64,
    pub skill: i32,
    pub started_ms: u64,
    pub end_ms: u64,
    pub finish_ms: u64,
    pub raised: bool,
    pub teleported: bool,
    pub next_round: usize,
    pub colours: HashMap<i64, usize>,
    pub staged: HashMap<u64, u64>,
    pub notes: Vec<GiantNote>,
    pub forms: HashMap<u64, i64>,
    pub knocked_until: HashMap<i64, u64>,
    pub lost: bool,
    pub over: bool,
}

impl StaffRun {
    pub fn new(boss: i64, skill: i32, now: u64) -> Self {
        Self {
            boss,
            skill,
            started_ms: now,
            end_ms: now.saturating_add(STAGE_AFTER_CAST_MS + STAGE_MS),
            finish_ms: now.saturating_add(STAGE_AFTER_CAST_MS + STAGE_MS + REBUILD_GAP_MS),
            raised: false,
            teleported: false,
            next_round: 0,
            colours: HashMap::new(),
            staged: HashMap::new(),
            notes: Vec::new(),
            forms: HashMap::new(),
            knocked_until: HashMap::new(),
            lost: false,
            over: false,
        }
    }

    pub fn first_notes_ms(&self) -> u64 {
        self.started_ms
            .saturating_add(STAGE_AFTER_CAST_MS)
            .saturating_add(FIRST_NOTES_MS)
            .saturating_add(self.next_round.saturating_mul(NOTE_ROUND_MS as usize) as u64)
    }
}

pub(super) fn is_note_buff(config: i32) -> bool {
    COLOURS
        .iter()
        .any(|colour| config == colour.buff || config == colour.ring)
}

fn invoke(scene: i64, function: &str, args: &[i32]) -> DungeonEventNotify {
    DungeonEventNotify {
        dungeon_entry: scene,
        event_type: DungeonEventType::DungeonEventInvokeClientFunc as i32,
        stage_num: 1,
        level_num: 1,
        cli_funcname: function.into(),
        params: args
            .iter()
            .map(|value| EventParams {
                int_params: vec![i64::from(*value)],
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    }
}

fn scenery(scene: i64, mask: i64) -> DungeonEventNotify {
    DungeonEventNotify {
        dungeon_entry: scene,
        event_type: DungeonEventType::DungeonEventDungeonVarChange as i32,
        stage_num: 1,
        level_num: 1,
        vars: vec![ro3_proto::romsg::DungeonVar {
            var_id: CAMERA_MASK_VAR,
            vi64: vec![mask],
            ..Default::default()
        }],
        ..Default::default()
    }
}

impl crate::LoopState {
    pub(super) fn melody_staff_colour(&self, session_id: u64) -> Option<usize> {
        let role = self.sessions.get(&session_id)?.role.as_ref()?;
        if role.dead || role.scene_loading {
            return None;
        }
        COLOURS.iter().position(|colour| {
            role.buffs
                .iter()
                .any(|buff| buff.config_id == colour.buff && buff.expire_ms > crate::now_ms())
        })
    }

    fn melody_staff_present(run: &Run, session_id: u64) -> bool {
        run.loaded.contains(&session_id) && !run.settled
    }

    pub(super) fn melody_staff_fighters(&self, run: &Run) -> Vec<(u64, i64, [f32; 3])> {
        let mut fighters = run
            .members
            .iter()
            .filter(|session_id| Self::melody_staff_present(run, **session_id))
            .filter_map(|session_id| {
                let role = self.sessions.get(session_id)?.role.as_ref()?;
                (!role.dead
                    && !role.scene_loading
                    && role.scene == run.scene
                    && role.instance_id == run.id)
                    .then_some((*session_id, role.row.id, role.pos))
            })
            .collect::<Vec<_>>();
        fighters.sort_unstable_by_key(|(session_id, _, _)| *session_id);
        fighters
    }

    pub(super) fn melody_staff_form(&self, session_id: u64) -> i64 {
        self.melody_staff_colour(session_id)
            .map_or(0, |colour| COLOURS[colour].form)
    }

    pub(super) fn sync_guild_challenge_melody_staff_form(&mut self, session_id: u64) {
        let note = self.melody_staff_form(session_id);
        let lope = self.guild_challenge_melody_lope_end(session_id) > crate::now_ms()
            && self.sessions.get(&session_id).is_some_and(|session| {
                session.role.as_ref().is_some_and(|role| {
                    role.buffs.iter().any(|buff| {
                        buff.config_id == super::guild_challenge_whale::LOPE_BUFF
                            && buff.expire_ms > crate::now_ms()
                    })
                })
            });
        let form = if note > 0 {
            note
        } else if self
            .guild_challenge_run_id(session_id)
            .is_some_and(|run_id| self.chaos_court_runs.contains_key(&run_id))
            && self.chaos_court_note_form(session_id) > 0
        {
            self.chaos_court_note_form(session_id)
        } else if lope {
            super::guild_challenge_whale::LOPE_TRANSFORM
        } else {
            0
        };
        let Some(run_id) = self.guild_challenge_run_id(session_id) else {
            return;
        };
        let Some(staff) = self.melody_staff_runs.get_mut(&run_id) else {
            if form != 0 {
                self.set_transform_mark(session_id, form);
            }
            return;
        };
        let previous = staff.forms.insert(session_id, form).unwrap_or(0);
        if previous != form {
            self.set_transform_mark(session_id, form);
        }
    }

    fn set_transform_mark(&self, session_id: u64, form: i64) {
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

    fn melody_staff_actor_effect(&self, scene: i64, instance_id: i64, point: i64, effect: i32) {
        let Some(actors) = self.guild_challenge_actors.get(&instance_id) else {
            return;
        };
        let npc = [6_000_016, 6_000_017].into_iter().find(|npc| {
            actors
                .active()
                .iter()
                .any(|actor| actor.point() == point && actor.npc() == *npc)
        });
        let Some(npc) = npc else {
            return;
        };
        let uid = actors
            .active()
            .iter()
            .find(|actor| actor.point() == point && actor.npc() == npc)
            .map(|actor| actor.uid)
            .unwrap_or(0);
        let Some(placement) = actors.placement(uid) else {
            return;
        };
        let _ = npc;
        let info = SkillEffectDisplayNotify {
            source_id: uid as i64,
            master_id: uid as i64,
            target_id: uid as i64,
            effect_id: effect,
            effect_type: 3,
            target_pos: Some(ro3_proto::romsg::Vec3 {
                x: placement.pos[0],
                y: placement.pos[1],
                z: placement.pos[2],
            }),
            ..Default::default()
        };
        for session_id in self.actor_viewers(scene, instance_id, placement.pos, 68.0) {
            self.send_game(session_id, msg_id::SKILL_EFFECT_DISPLAY_NOTIFY, &info);
        }
    }

    fn melody_staff_give_buffs(&mut self, session_id: u64, colour: usize, end_ms: u64) {
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return;
        };
        let now = crate::now_ms();
        if end_ms <= now {
            return;
        }
        let data = self.world_data.clone();
        let colour = COLOURS[colour];
        let mut serial = self.buff_serial;
        for config in [colour.buff, colour.ring] {
            let has_buff = self.sessions.get(&session_id).is_some_and(|session| {
                session.role.as_ref().is_some_and(|role| {
                    role.buffs
                        .iter()
                        .any(|buff| buff.config_id == config && buff.expire_ms > now)
                })
            });
            if has_buff {
                continue;
            }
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
                        duration_ms: i64::try_from(end_ms - now).unwrap_or(i64::MAX),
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
        self.sync_guild_challenge_melody_staff_form(session_id);
    }

    fn melody_staff_take_buffs(&mut self, session_id: u64) {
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
                let remove = is_note_buff(buff.config_id);
                if remove {
                    removed.push(buff.guid);
                }
                !remove
            });
            removed
        };
        self.publish_buff_removed(session_id, &removed);
        self.sync_guild_challenge_melody_staff_form(session_id);
    }

    fn melody_staff_keep_staged(&mut self, run_id: i64, scene: i64) {
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        self.melody_staff_sync_notes(run_id);
        let now = crate::now_ms();
        let Some(staff) = self.melody_staff_runs.get(&run_id) else {
            return;
        };
        if !staff.raised || staff.end_ms <= now {
            return;
        }
        let fighters = self.melody_staff_fighters(&run);
        let staged = staff
            .staged
            .iter()
            .filter(|(session_id, _)| fighters.iter().any(|fighter| fighter.0 == **session_id))
            .map(|(session_id, generation)| (*session_id, *generation))
            .collect::<Vec<_>>();
        let boss = staff.boss;
        let end_ms = staff.end_ms;
        let colours = staff.colours.clone();
        let all_forms = fighters
            .iter()
            .map(|(session_id, role_id, _)| {
                let colour = colours.get(role_id).copied().or_else(|| {
                    self.sessions
                        .get(session_id)
                        .and_then(|session| session.role.as_ref())
                        .and_then(|role| {
                            role.buffs.iter().find_map(|buff| {
                                COLOURS
                                    .iter()
                                    .position(|colour| colour.buff == buff.config_id)
                            })
                        })
                });
                (
                    *session_id,
                    *role_id,
                    colour.map_or(0, |colour| COLOURS[colour].form),
                )
            })
            .collect::<Vec<_>>();
        for (session_id, role_id, _) in &fighters {
            let existing = self.melody_staff_colour(*session_id);
            let (red, blue) =
                fighters
                    .iter()
                    .fold((0usize, 0usize), |(red, blue), (id, other_role_id, _)| {
                        let colour = self.melody_staff_colour(*id).or_else(|| {
                            self.melody_staff_runs
                                .get(&run_id)
                                .and_then(|staff| staff.colours.get(other_role_id).copied())
                        });
                        match colour {
                            Some(RED) => (red + 1, blue),
                            Some(BLUE) => (red, blue + 1),
                            _ => (red, blue),
                        }
                    });
            let colour = existing
                .or_else(|| colours.get(role_id).copied())
                .unwrap_or_else(|| {
                    let red = red.saturating_sub(usize::from(existing == Some(RED)));
                    let blue = blue.saturating_sub(usize::from(existing == Some(BLUE)));
                    if red > blue {
                        BLUE
                    } else {
                        RED
                    }
                });
            if let Some(staff) = self.melody_staff_runs.get_mut(&run_id) {
                staff.colours.insert(*role_id, colour);
            }
            self.melody_staff_give_buffs(*session_id, colour, end_ms);
            let was_staged = staged.iter().any(|(id, _)| id == session_id);
            if !was_staged {
                if let Some(staff) = self.melody_staff_runs.get_mut(&run_id) {
                    staff.staged.insert(*session_id, now);
                }
                self.send_game(*session_id, msg_id::DUNGEON_EVENT, &scenery(scene, 2));
                if let Some(boss_pos) = self.monsters.get(&boss).map(|unit| unit.pos) {
                    for effect in STAGE_EFFECTS {
                        let info = SkillEffectDisplayNotify {
                            source_id: boss,
                            master_id: boss,
                            target_id: boss,
                            effect_id: effect,
                            effect_type: 3,
                            target_pos: Some(ro3_proto::romsg::Vec3 {
                                x: boss_pos[0],
                                y: boss_pos[1],
                                z: boss_pos[2],
                            }),
                            ..Default::default()
                        };
                        self.send_game(*session_id, msg_id::SKILL_EFFECT_DISPLAY_NOTIFY, &info);
                    }
                }
                let remaining =
                    i32::try_from(end_ms.saturating_sub(now).max(1)).unwrap_or(i32::MAX);
                self.send_game(
                    *session_id,
                    msg_id::DUNGEON_EVENT,
                    &invoke(
                        scene,
                        "SetMainCameraConfigId",
                        &[CAMERA, remaining, CAMERA_FADE_MS],
                    ),
                );
                self.send_game(
                    *session_id,
                    msg_id::DUNGEON_EVENT,
                    &invoke(scene, "PlayBGM", &[MUSIC]),
                );
                for (_, other_id, form) in &all_forms {
                    if other_id == role_id {
                        continue;
                    }
                    let change = AoiAttrChange {
                        entity_uuid: *other_id as u64,
                        property: vec![AoIProperty {
                            idx: i64::from(TRANSFORM_MARK),
                            data: *form,
                            ..Default::default()
                        }],
                        ..Default::default()
                    };
                    self.send_game(*session_id, msg_id::AOI_ATTR_CHANGE, &change);
                }
            }
        }
    }

    pub(super) fn begin_guild_challenge_melody_staff(&mut self, run_id: i64, now: u64) -> bool {
        if self.melody_staff_runs.contains_key(&run_id) {
            return false;
        }
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return false;
        };
        let Some(melody) = self.melody_runs.get(&run_id) else {
            return false;
        };
        if !melody.reached_movement() || melody.hold_until_ms <= now {
            return false;
        }
        let boss = melody.boss;
        let Some(unit) = self.monsters.get(&boss) else {
            return false;
        };
        if unit.busy_until_ms > now || unit.control.forbidden & crate::forbidden_mask(4) != 0 {
            return false;
        }
        let npc = unit.template.npc_id;
        let skill = if matches!(npc, 6_000_041 | 6_000_042) {
            self.world_data
                .data()
                .row("NPCConfig", i64::from(npc))
                .map(|row| ro3_data::numbers(row, "_kSkills"))
                .unwrap_or_default()
                .into_iter()
                .filter_map(|skill| i32::try_from(skill as i64).ok())
                .find(|skill| {
                    self.world_data
                        .data()
                        .row("SkillConfig", i64::from(*skill))
                        .and_then(|row| row.get("_kScriptLogic"))
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|logic| {
                            logic
                                .get(..MOVEMENT_STEM.len())
                                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(MOVEMENT_STEM))
                        })
                })
                .unwrap_or(0)
        } else {
            return false;
        };
        if self
            .world_data
            .data()
            .row("SkillConfig", i64::from(skill))
            .is_none()
        {
            return false;
        }
        let action_ms = self
            .world_data
            .data()
            .row("SkillConfig", i64::from(skill))
            .map(|row| ro3_data::int(row, "_iActionTime").max(1) as u64)
            .unwrap_or(1);
        let staff = StaffRun::new(boss, skill, now);
        let finish_ms = staff.finish_ms;
        self.melody_staff_runs.insert(run_id, staff);
        if let Some(melody) = self.melody_runs.get_mut(&run_id) {
            melody.movement_started = true;
        }
        let info = UseInSkillInfo {
            src_id: boss,
            skill_id: skill,
            session_id: self.cast_serial,
            skill_ms: action_ms.max(1) as i32,
            start_time: now as i64,
            play_act: true,
            ..Default::default()
        };
        self.cast_serial = self.cast_serial.saturating_add(1);
        if let Some(unit) = self.monsters.get_mut(&boss) {
            unit.scripted_idle = true;
            unit.busy_until_ms = finish_ms;
            unit.next_swing_ms = finish_ms;
            if let Some(rotation) = unit.boss_rotation.as_mut() {
                rotation.runtime.busy_until_ms = finish_ms as i64;
                rotation.runtime.next_special_ms = finish_ms as i64;
            }
        }
        for session_id in self.guild_challenge_room_members(&run) {
            self.send_game(session_id, msg_id::USE_IN_SKILL, &info);
        }
        if let Some(melody) = self.melody_runs.get_mut(&run_id) {
            melody.hold_until_ms = melody.hold_until_ms.max(finish_ms);
            melody.lope_until_ms = 0;
        }
        self.cleanup_melody_lope_window(run_id);
        true
    }

    fn melody_staff_clear_actors(&mut self, run_id: i64) {
        let scene = self.guild_challenge.runs.get(&run_id).map(|run| run.scene);
        let Some(scene) = scene else {
            return;
        };
        if let Some(mut actors) = self.guild_challenge_actors.remove(&run_id) {
            self.destroy_scripted_actors(scene, run_id, &mut actors);
        }
    }

    fn melody_staff_sync_notes(&mut self, run_id: i64) {
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        let Some(staff) = self.melody_staff_runs.get_mut(&run_id) else {
            return;
        };
        let live = staff
            .notes
            .iter()
            .filter(|note| note.fade_at_ms == 0)
            .map(|note| scripted::SceneActor {
                npc: COLOURS[note.colour].npc,
                point: note.point,
                buffs: Vec::new(),
                offset: [0.0; 2],
                companion: false,
            })
            .collect::<Vec<_>>();
        let placements = staff
            .notes
            .iter()
            .filter(|note| note.fade_at_ms == 0)
            .map(|note| {
                (
                    scripted::ActorId {
                        npc: COLOURS[note.colour].npc,
                        point: note.point,
                    },
                    scripted::ActorPlacement {
                        pos: note.pos,
                        face: 0.0,
                    },
                )
            })
            .collect::<HashMap<_, _>>();
        let expired = staff
            .notes
            .iter()
            .filter(|note| note.fade_at_ms > 0 && note.fade_at_ms <= crate::now_ms())
            .count();
        if expired > 0 {
            staff
                .notes
                .retain(|note| note.fade_at_ms == 0 || note.fade_at_ms > crate::now_ms());
        }
        staff
            .notes
            .retain(|note| note.fade_at_ms == 0 || note.fade_at_ms > crate::now_ms());
        let mut actors = self
            .guild_challenge_actors
            .remove(&run_id)
            .unwrap_or_default();
        let synced = self.sync_scripted_actors_with_placements(
            run.scene,
            run_id,
            &mut actors,
            &live,
            &placements,
        );
        if synced.is_none() {
            tracing::warn!(
                run_id,
                scene = run.scene,
                count = live.len(),
                "Opening Movement actor sync rejected"
            );
        }
        self.guild_challenge_actors.insert(run_id, actors);
    }

    fn melody_staff_drop_round(&mut self, run_id: i64) {
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        let map = self.world_data.map(run.scene);
        let mut points = (FIRST_NOTE_POINT..=LAST_NOTE_POINT)
            .filter_map(|point| map.points.get(&point).map(|at| (point, *at)))
            .collect::<Vec<_>>();
        let mut counts = [0usize; 2];
        for (session_id, _, _) in self.melody_staff_fighters(&run) {
            if let Some(colour) = self.melody_staff_colour(session_id) {
                counts[colour] += 1;
            }
        }
        let Some(staff) = self.melody_staff_runs.get_mut(&run_id) else {
            return;
        };
        let mut rng = rand::rngs::StdRng::seed_from_u64(
            crate::now_ms() ^ staff.next_round as u64 ^ run.id as u64,
        );
        points.shuffle(&mut rng);
        let mut next = 0usize;
        for colour in 0..2 {
            if counts[colour] == 0 {
                continue;
            }
            for _ in 1..=1 + counts[colour] / PLAYERS_PER_EXTRA_NOTE {
                let Some((point_id, point)) = points.get(next).copied() else {
                    break;
                };
                next += 1;
                let note_colour = COLOURS[colour];
                if self
                    .world_data
                    .data()
                    .row("NPCConfig", i64::from(note_colour.npc))
                    .is_none()
                {
                    continue;
                }
                staff.notes.push(GiantNote {
                    point: point_id,
                    colour,
                    pos: [point.x, point.y, point.z],
                    fade_at_ms: 0,
                });
            }
        }
        staff.next_round += 1;
        for session_id in self.guild_challenge_room_members(&run) {
            let Some(prompt) = self
                .melody_staff_colour(session_id)
                .map(|colour| COLOURS[colour].prompt)
            else {
                continue;
            };
            {
                let notice = SystemBoardCastMsgNtf {
                    source: MsgSource::System as i32,
                    chat_id: prompt,
                    ..Default::default()
                };
                self.send_game(session_id, scripted::SYSTEM_BOARD_CAST_MSG, &notice);
            }
        }
        self.melody_staff_sync_notes(run_id);
    }

    fn melody_staff_remove_note(&mut self, run_id: i64, point: i64, effect: i32) {
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        let Some(staff) = self.melody_staff_runs.get_mut(&run_id) else {
            return;
        };
        let Some(note) = staff.notes.iter_mut().find(|note| note.point == point) else {
            return;
        };
        if note.fade_at_ms > 0 {
            return;
        }
        note.fade_at_ms = crate::now_ms().saturating_add(NOTE_FADE_MS);
        self.melody_staff_actor_effect(run.scene, run_id, point, effect);
        self.melody_staff_sync_notes(run_id);
    }

    fn melody_staff_blast_notes(&mut self, run_id: i64) {
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        let Some((boss, skill, notes)) = self.melody_staff_runs.get(&run_id).map(|staff| {
            let notes = staff
                .notes
                .iter()
                .filter(|note| note.fade_at_ms == 0)
                .map(|note| (note.point, note.colour))
                .collect::<Vec<_>>();
            (staff.boss, staff.skill, notes)
        }) else {
            return;
        };
        if notes.is_empty() {
            return;
        }
        if let Some(staff) = self.melody_staff_runs.get_mut(&run_id) {
            staff.lost = true;
        }
        for (point, colour) in notes {
            self.melody_staff_remove_note(run_id, point, COLOURS[colour].blast);
        }
        let template = self.monsters.get(&boss).map(|unit| unit.template.clone());
        let Some(template) = template else {
            return;
        };
        let cast_id = self.cast_serial;
        self.cast_serial = self.cast_serial.saturating_add(1);
        for (_, role_id, _) in self.melody_staff_fighters(&run) {
            self.apply_monster_skill_hit_with_max_hp_basis_points(
                boss,
                &template,
                skill,
                role_id,
                cast_id,
                BLAST_BP,
                crate::MonsterDebuffMode::None,
            );
        }
    }

    fn melody_staff_touch_notes(&mut self, run_id: i64) {
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        let fighters = self.melody_staff_fighters(&run);
        let role_ids = fighters
            .iter()
            .map(|(session_id, role_id, _)| (*session_id, *role_id))
            .collect::<Vec<_>>();
        let Some((notes, knocked, boss, skill)) =
            self.melody_staff_runs.get(&run_id).map(|staff| {
                let notes = staff
                    .notes
                    .iter()
                    .filter(|note| note.fade_at_ms == 0)
                    .map(|note| (note.point, note.colour, note.pos))
                    .collect::<Vec<_>>();
                (notes, staff.knocked_until.clone(), staff.boss, staff.skill)
            })
        else {
            return;
        };
        for (session_id, _, pos) in &fighters {
            let Some(colour) = self.melody_staff_colour(*session_id) else {
                continue;
            };
            for (point, note_colour, note_pos) in &notes {
                let distance = crate::distance_xz(*note_pos, *pos);
                if *note_colour == colour && distance <= NOTE_TOUCH_METERS {
                    self.melody_staff_remove_note(run_id, *point, COLOURS[colour].taken);
                }
            }
        }
        let notes = self
            .melody_staff_runs
            .get(&run_id)
            .map(|staff| {
                staff
                    .notes
                    .iter()
                    .filter(|note| note.fade_at_ms == 0)
                    .map(|note| (note.point, note.colour, note.pos))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if fighters.iter().any(|(session_id, _, pos)| {
            self.melody_staff_colour(*session_id).is_some_and(|colour| {
                notes.iter().any(|(_, note_colour, note_pos)| {
                    *note_colour == colour
                        && crate::distance_xz(*note_pos, *pos) <= NOTE_TOUCH_METERS
                })
            })
        }) {
            for (session_id, _, pos) in &fighters {
                let Some(colour) = self.melody_staff_colour(*session_id) else {
                    continue;
                };
                for (point, note_colour, note_pos) in &notes {
                    if *note_colour == colour
                        && crate::distance_xz(*note_pos, *pos) <= NOTE_TOUCH_METERS
                    {
                        self.melody_staff_remove_note(run_id, *point, COLOURS[colour].taken);
                    }
                }
            }
            return;
        }
        let now = crate::now_ms();
        let touched = notes
            .iter()
            .filter(|(_, note_colour, note_pos)| {
                fighters.iter().any(|(session_id, _, pos)| {
                    self.melody_staff_colour(*session_id) == Some(*note_colour)
                        && crate::distance_xz(*note_pos, *pos) <= NOTE_TOUCH_METERS
                })
            })
            .map(|(point, _, _)| *point)
            .collect::<Vec<_>>();
        for (session_id, role_id, pos) in fighters {
            let role_id = role_ids
                .iter()
                .find(|(id, _)| *id == session_id)
                .map(|(_, role_id)| *role_id)
                .unwrap_or(role_id);
            let Some(colour) = self.melody_staff_colour(session_id) else {
                continue;
            };
            for (point, note_colour, note_pos) in &notes {
                let distance = crate::distance_xz(*note_pos, pos);
                if distance <= NOTE_TOUCH_METERS && *note_colour == colour {
                    self.melody_staff_remove_note(run_id, *point, COLOURS[colour].taken);
                    continue;
                }
                if *note_colour != colour && touched.contains(point) {
                    continue;
                }
                if distance > NOTE_TOUCH_METERS {
                    continue;
                }
                if knocked.get(&role_id).copied().unwrap_or(0) <= now {
                    if let Some(staff) = self.melody_staff_runs.get_mut(&run_id) {
                        staff
                            .knocked_until
                            .insert(role_id, now.saturating_add(NOTE_KNOCK_AGAIN_MS));
                    }
                    self.melody_staff_knock(run_id, boss, skill, session_id, role_id, *note_pos);
                }
            }
        }
    }

    fn melody_staff_knock(
        &mut self,
        run_id: i64,
        boss: i64,
        skill: i32,
        session_id: u64,
        role_id: i64,
        note_pos: [f32; 3],
    ) {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        let now = crate::now_ms();
        if role.dead
            || role.scene_loading
            || crate::resists_displacement(self.world_data.data(), &role.buffs, now)
        {
            return;
        }
        let start = role.pos;
        let dx = start[0] - note_pos[0];
        let dz = start[2] - note_pos[2];
        let length = (dx * dx + dz * dz).sqrt();
        if length < 0.001 {
            return;
        }
        let face = crate::boss_skills::cast_face(note_pos, start);
        let end = crate::boss_skills::walkable_end(
            self.world_data.map(role.scene).nav.as_deref(),
            start,
            dx / length * NOTE_KNOCK_METERS,
            dz / length * NOTE_KNOCK_METERS,
        );
        let (scene, instance_id) = {
            let Some(role) = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())
            else {
                return;
            };
            role.pos = end;
            role.allowance.carry = Some(crate::walk::SkillCarry::new(start, end, now, 500));
            crate::mark_checkpoint_dirty(role);
            (role.scene, role.instance_id)
        };
        self.gathering_player_moved(session_id);
        let movement = SkillStartMoveNotify {
            entity_id: role_id as u64,
            start_pos: Some(ro3_proto::romsg::Vec3 {
                x: start[0],
                y: start[1],
                z: start[2],
            }),
            end_pos: Some(ro3_proto::romsg::Vec3 {
                x: end[0],
                y: end[1],
                z: end[2],
            }),
            effect_id: KNOCK_EFFECT,
            skill_config_id: skill,
            start_timestamp_ms: now as i64,
            move_type: 2,
            face,
            move_time_ms: 500,
            ..Default::default()
        };
        self.send_game(session_id, msg_id::SKILL_START_MOVE, &movement);
        self.broadcast_entity_at_instance(
            scene,
            instance_id,
            crate::aoi::Entity::Role(role_id),
            end,
            session_id,
            msg_id::SKILL_START_MOVE,
            &movement,
        );
        let _ = (run_id, boss);
    }

    fn melody_staff_resync_stage(&mut self, run_id: i64, session_id: u64) {
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        let Some(staff) = self.melody_staff_runs.get_mut(&run_id) else {
            self.send_game(session_id, msg_id::DUNGEON_EVENT, &scenery(run.scene, 0));
            self.send_game(
                session_id,
                msg_id::DUNGEON_EVENT,
                &invoke(run.scene, "ResetBGM", &[]),
            );
            return;
        };
        if staff.over {
            self.send_game(session_id, msg_id::DUNGEON_EVENT, &scenery(run.scene, 0));
            self.send_game(
                session_id,
                msg_id::DUNGEON_EVENT,
                &invoke(run.scene, "ResetMainCameraConfigId", &[]),
            );
            self.send_game(
                session_id,
                msg_id::DUNGEON_EVENT,
                &invoke(run.scene, "ResetBGM", &[]),
            );
            return;
        }
        staff.staged.remove(&session_id);
        staff.forms.remove(&session_id);
        self.sync_guild_challenge_melody_staff_form(session_id);
        self.melody_staff_keep_staged(run_id, run.scene);
    }

    pub(super) fn sync_guild_challenge_melody_staff(&mut self, session_id: u64) {
        if let Some(run_id) = self.guild_challenge_run_id(session_id) {
            if self.melody_staff_runs.contains_key(&run_id) {
                self.melody_staff_resync_stage(run_id, session_id);
                return;
            }
            if let Some((boss, _, _)) = self.melody_staff_rebuilds.get(&run_id).copied() {
                let scene = self.guild_challenge.runs.get(&run_id).map(|run| run.scene);
                if scene
                    == self
                        .sessions
                        .get(&session_id)
                        .and_then(|session| session.role.as_ref())
                        .map(|role| role.scene)
                {
                    self.send_game(
                        session_id,
                        msg_id::SYNC_AOI_VIEW,
                        &ro3_proto::romsg::AoIViewChangeData {
                            leave_aoi: vec![boss as u64],
                            ..Default::default()
                        },
                    );
                    if let Some(visible) = self.aoi.get_mut(&session_id) {
                        visible.remove(&crate::aoi::Entity::Monster(boss));
                    }
                }
                return;
            }
        }
        self.sync_guild_challenge_melody_staff_form(session_id);
    }

    pub(super) fn clear_guild_challenge_melody_staff_form(&mut self, session_id: u64) {
        if self
            .guild_challenge_run_id(session_id)
            .is_some_and(|run_id| self.chaos_court_runs.contains_key(&run_id))
        {
            return;
        }
        let run_id = self.guild_challenge_run_id(session_id);
        let form = run_id
            .and_then(|run_id| self.melody_staff_runs.get_mut(&run_id))
            .and_then(|staff| staff.forms.remove(&session_id))
            .unwrap_or(0);
        if form != 0 {
            self.set_transform_mark(session_id, 0);
        }
    }

    fn melody_staff_clear_notes(&mut self, run_id: i64) {
        let Some(staff) = self.melody_staff_runs.get_mut(&run_id) else {
            return;
        };
        for note in &mut staff.notes {
            note.fade_at_ms = crate::now_ms();
        }
        self.melody_staff_sync_notes(run_id);
    }

    fn melody_staff_end(&mut self, run_id: i64, completed: bool) {
        let Some((boss, lost, over)) = self
            .melody_staff_runs
            .get(&run_id)
            .map(|staff| (staff.boss, staff.lost, staff.over))
        else {
            return;
        };
        if over {
            return;
        }
        if !self.guild_challenge.runs.contains_key(&run_id) {
            if let Some(unit) = self.monsters.get_mut(&boss) {
                unit.scripted_idle = false;
            }
            let affected = self
                .melody_staff_runs
                .get(&run_id)
                .map(|staff| {
                    staff
                        .forms
                        .keys()
                        .chain(staff.staged.keys())
                        .copied()
                        .collect::<std::collections::HashSet<_>>()
                })
                .unwrap_or_default();
            for session_id in affected {
                self.melody_staff_take_buffs(session_id);
                self.set_transform_mark(session_id, 0);
            }
            self.melody_staff_runs.remove(&run_id);
            self.melody_staff_rebuilds.remove(&run_id);
            return;
        }
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            self.melody_staff_runs.remove(&run_id);
            self.melody_staff_rebuilds.remove(&run_id);
            return;
        };
        if let Some(staff) = self.melody_staff_runs.get_mut(&run_id) {
            staff.over = true;
        }
        self.melody_staff_clear_notes(run_id);
        for session_id in run.members.iter().copied() {
            self.melody_staff_take_buffs(session_id);
        }
        self.send_game_to_room(&run, msg_id::DUNGEON_EVENT, &scenery(run.scene, 0));
        self.send_game_to_room(
            &run,
            msg_id::DUNGEON_EVENT,
            &invoke(run.scene, "ResetMainCameraConfigId", &[]),
        );
        self.send_game_to_room(
            &run,
            msg_id::DUNGEON_EVENT,
            &invoke(run.scene, "ResetBGM", &[]),
        );
        self.melody_staff_clear_actors(run_id);
        if completed {
            let effect = if lost { 6_009_018 } else { 6_009_017 };
            let leave = ro3_proto::romsg::AoIViewChangeData {
                leave_aoi: vec![boss as u64],
                ..Default::default()
            };
            let viewers = self.guild_challenge_room_members(&run);
            for session_id in &viewers {
                self.send_game(*session_id, msg_id::SYNC_AOI_VIEW, &leave);
                if let Some(visible) = self.aoi.get_mut(session_id) {
                    visible.remove(&crate::aoi::Entity::Monster(boss));
                }
            }
            self.melody_staff_rebuilds.insert(
                run_id,
                (boss, crate::now_ms().saturating_add(REBUILD_GAP_MS), effect),
            );
        } else {
            self.melody_staff_rebuilds.remove(&run_id);
            if let Some(unit) = self.monsters.get_mut(&boss) {
                unit.scripted_idle = false;
                unit.busy_until_ms = unit.busy_until_ms.max(crate::now_ms() + REBUILD_GAP_MS);
                unit.next_swing_ms = unit.next_swing_ms.max(crate::now_ms() + REBUILD_GAP_MS);
            }
        }
        self.melody_staff_runs.remove(&run_id);
    }

    fn send_game_to_room(&self, run: &Run, message_id: u32, body: &impl prost::Message) {
        for session_id in self.guild_challenge_room_members(run) {
            self.send_game(session_id, message_id, body);
        }
    }

    pub(super) fn tick_guild_challenge_melody_staff(&mut self, run_id: i64) {
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            self.cleanup_guild_challenge_melody_staff(run_id);
            return;
        };
        let now = crate::now_ms();
        let Some(snapshot) = self.melody_staff_runs.get(&run_id).map(|staff| {
            (
                staff.boss,
                staff.started_ms,
                staff.raised,
                staff.next_round,
                staff.end_ms,
                staff.finish_ms,
                staff.first_notes_ms(),
            )
        }) else {
            if let Some((boss, rebuild_at, effect)) =
                self.melody_staff_rebuilds.get(&run_id).cloned()
            {
                if now >= rebuild_at {
                    self.melody_staff_rebuilds.remove(&run_id);
                    self.melody_staff_finish_rebuild(run_id, boss, effect, now);
                }
            }
            return;
        };
        let (boss, started_ms, raised, mut next_round, end_ms, finish_ms, mut first_notes_ms) =
            snapshot;
        if run.settled
            || self
                .monsters
                .get(&boss)
                .is_none_or(|unit| unit.life != crate::MonsterLife::Alive || unit.hp <= 0)
        {
            self.melody_staff_end(run_id, false);
            return;
        }
        {
            if now >= started_ms + STAGE_AFTER_CAST_MS && !raised {
                if let Some(staff) = self.melody_staff_runs.get_mut(&run_id) {
                    staff.raised = true;
                }
                self.melody_staff_keep_staged(run_id, run.scene);
            }
            while now >= first_notes_ms && next_round < NOTE_ROUNDS as usize {
                self.melody_staff_blast_notes(run_id);
                self.melody_staff_drop_round(run_id);
                first_notes_ms += NOTE_ROUND_MS;
                next_round += 1;
            }
            if now
                >= started_ms + STAGE_AFTER_CAST_MS + FIRST_NOTES_MS + NOTE_ROUNDS * NOTE_ROUND_MS
            {
                self.melody_staff_blast_notes(run_id);
            }
            if raised && now < end_ms {
                self.melody_staff_keep_staged(run_id, run.scene);
                self.melody_staff_touch_notes(run_id);
                for session_id in self
                    .melody_staff_fighters(&run)
                    .iter()
                    .map(|fighter| fighter.0)
                {
                    self.sync_guild_challenge_melody_staff_form(session_id);
                }
                for (_, role_id, _) in self.melody_staff_fighters(&run) {
                    if let Some(unit) = self.monsters.get_mut(&boss) {
                        crate::engage(unit, role_id, now);
                        let threat = unit.threat.entry(role_id).or_insert_with(|| crate::Threat {
                            value: 0,
                            last_hit_ms: now,
                            declined_at_ms: now,
                        });
                        threat.last_hit_ms = now;
                    }
                }
            }
            let teleported = self
                .melody_staff_runs
                .get(&run_id)
                .is_some_and(|staff| staff.teleported);
            if now >= started_ms + STAGE_AFTER_CAST_MS + 467 && !teleported {
                let point = self.world_data.map(run.scene).points.get(&20).copied();
                if let Some(point) = point {
                    if let Some((pos, face)) = self.monsters.get_mut(&boss).map(|unit| {
                        unit.pos = [point.x, point.y, point.z];
                        unit.home = unit.pos;
                        unit.face = point.face;
                        (unit.pos, unit.face)
                    }) {
                        if let Some(staff) = self.melody_staff_runs.get_mut(&run_id) {
                            staff.teleported = true;
                        }
                        let movement = crate::movement_at(
                            boss,
                            pos,
                            face,
                            ro3_proto::romsg::MovementTransitionType::MoveTransForceTeleport,
                        );
                        self.broadcast_entity_at_instance(
                            run.scene,
                            run_id,
                            crate::aoi::Entity::Monster(boss),
                            pos,
                            0,
                            msg_id::MOVEMENT_CHANGE,
                            &movement,
                        );
                    }
                }
            }
            if now >= finish_ms {
                self.melody_staff_end(run_id, true);
            }
        }
    }

    fn melody_staff_finish_rebuild(&mut self, run_id: i64, boss: i64, effect: i32, now: u64) {
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        let Some(unit) = self.monsters.get(&boss).filter(|unit| {
            unit.life == crate::MonsterLife::Alive && unit.hp > 0 && unit.instance_id == run_id
        }) else {
            return;
        };
        let base = crate::monster_entity(unit, now);
        let pos = unit.pos;
        let info = SkillEffectDisplayNotify {
            source_id: boss,
            master_id: boss,
            target_id: boss,
            effect_id: effect,
            effect_type: 3,
            target_pos: Some(ro3_proto::romsg::Vec3 {
                x: pos[0],
                y: pos[1],
                z: pos[2],
            }),
            ..Default::default()
        };
        let view = ro3_proto::romsg::AoIViewChangeData {
            bases: vec![base],
            ..Default::default()
        };
        let viewers = self.guild_challenge_room_members(&run);
        for session_id in viewers {
            let still_present = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .is_some_and(|role| role.instance_id == run_id && role.scene == run.scene);
            if !still_present {
                continue;
            }
            self.send_game(session_id, msg_id::SYNC_AOI_VIEW, &view);
            self.send_game(session_id, msg_id::SKILL_EFFECT_DISPLAY_NOTIFY, &info);
            if let Some(visible) = self.aoi.get_mut(&session_id) {
                visible.insert(crate::aoi::Entity::Monster(boss));
            }
        }
        if let Some(unit) = self.monsters.get_mut(&boss) {
            unit.scripted_idle = false;
        }
    }

    pub(super) fn cleanup_guild_challenge_melody_staff(&mut self, run_id: i64) {
        self.melody_staff_end(run_id, false);
        self.melody_staff_rebuilds.remove(&run_id);
    }
}

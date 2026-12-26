//! Temple of Melody's health-led threshold guards and announcements.
//!
//! Upstream `ScriptedDungeonService.MelodyPhases.cs`. This slice owns the
//! authoritative hold/guard state and the Harp/Lope beats. Script units and
//! bullet mechanics live in `guild_challenge_melody_units` and
//! `guild_challenge_melody_bullets`; the 30% Movement lives in
//! `guild_challenge_melody_staff`.

use ro3_proto::romsg::{
    custom_param, CustomData, CustomDataChange, CustomParam, MsgSource, SystemBoardCastMsgNtf,
};

pub const CHAT_LOPE_RIPPLES: i32 = 4_200_001;
pub const CHAT_SPIRITS: i32 = 4_200_005;
pub const CHAT_SHADOW: i32 = 4_200_002;
pub const LOCK_HP_DATA: i64 = 4_002;
pub const BOSS_WILD_DATA: i64 = 73;
pub const BERSERK_MS: u64 = 15 * 60_000;
pub(super) const HARP_SKILL: i32 = 6_008_100;

/// Basis points of max HP and the hold at that threshold.
pub const THRESHOLDS: [(i32, u64); 8] = [
    (9_000, 35_000),
    (7_000, 0),
    (4_830, 55_000),
    (3_700, 0),
    (3_000, 55_000),
    (2_000, 0),
    (1_500, 33_000),
    (400, 0),
];

#[derive(Debug, Clone)]
pub struct MelodyRun {
    pub boss: i64,
    pub next: usize,
    pub hold_until_ms: u64,
    pub hold_from_ms: u64,
    pub serial: u64,
    pub guard_hp: i64,
    pub guard_triggered: std::cell::Cell<bool>,
    pub shown_lock: bool,
    pub shown_wild: i64,
    pub berserk_at_ms: u64,
    pub berserk_wall_ms: i64,
    pub lope_until_ms: u64,
    pub harp_skill_id: i32,
    pub harp_until_ms: u64,
    pub harp_cast_serial: i64,
    pub harp_started: bool,
    pub harp_final: bool,
    pub movement_started: bool,
    pub played_steps: u8,
}

impl MelodyRun {
    pub fn new(boss: i64, max_hp: i64) -> Self {
        let mut run = Self {
            boss,
            next: 0,
            hold_until_ms: 0,
            hold_from_ms: 0,
            serial: 0,
            guard_hp: 0,
            guard_triggered: std::cell::Cell::new(false),
            shown_lock: false,
            shown_wild: 0,
            berserk_at_ms: 0,
            berserk_wall_ms: 0,
            lope_until_ms: 0,
            harp_skill_id: 0,
            harp_until_ms: 0,
            harp_cast_serial: 0,
            harp_started: false,
            harp_final: false,
            movement_started: false,
            played_steps: 0,
        };
        run.guard_hp = next_hold(&run, max_hp);
        run
    }

    pub fn holding(&self, now: u64) -> bool {
        self.hold_until_ms > now
    }

    pub fn damage(&self, hp: i64, damage: i64, now: u64) -> i64 {
        if self.holding(now) {
            return 0;
        }
        if self.guard_hp > 0 {
            let allowed = hp.saturating_sub(self.guard_hp).max(0);
            if damage > 0 && damage >= allowed && hp > self.guard_hp {
                self.guard_triggered.set(true);
            }
            damage.min(allowed)
        } else {
            damage
        }
    }

    pub fn blocks_death(&self, hp: i64, now: u64) -> bool {
        self.holding(now) || self.guard_hp > 0 && hp <= self.guard_hp
    }

    pub fn restart(&mut self, max_hp: i64) {
        self.serial = self.serial.saturating_add(1);
        self.next = 0;
        self.hold_until_ms = 0;
        self.hold_from_ms = 0;
        self.guard_hp = next_hold(self, max_hp);
        self.guard_triggered.set(false);
        self.berserk_at_ms = 0;
        self.berserk_wall_ms = 0;
        // Upstream bumps only the director serial on a wipe. An already-open
        // Lope window and an already-cast Harp keep running; the next 90% beat
        // may open a new window/cast once this one is over.
        self.harp_started = false;
        self.harp_final = false;
        self.movement_started = false;
        self.played_steps = 0;
    }

    pub fn reached_movement(&self) -> bool {
        self.next >= 5
    }

    pub fn start_countdown(&mut self, now: u64) {
        if self.berserk_at_ms == 0 {
            self.berserk_at_ms = now.saturating_add(BERSERK_MS);
            self.berserk_wall_ms = self.berserk_at_ms as i64;
        }
    }

    /// Sync the lock and 15-minute wild/countdown marks, returning only changes.
    pub fn sync_bar(&mut self, unit: &mut crate::MonsterUnit, now: u64) -> Vec<CustomData> {
        let wild = if self.berserk_at_ms == 0 {
            0
        } else if now < self.berserk_at_ms {
            1
        } else {
            2
        };
        let mut changes = Vec::new();
        let locked = self.holding(now);
        if locked != self.shown_lock {
            self.shown_lock = locked;
            changes.push(long_custom_data(LOCK_HP_DATA, i64::from(locked)));
        }
        if wild != self.shown_wild {
            self.shown_wild = wild;
            changes.push(CustomData {
                id: BOSS_WILD_DATA,
                custom_param: Some(CustomParam {
                    tp: custom_param::ParamType::ListLong as i32,
                    list_long_param: vec![wild, self.berserk_wall_ms],
                    ..Default::default()
                }),
                ..Default::default()
            });
        }
        for change in &changes {
            unit.custom_data.retain(|data| data.id != change.id);
            if keep_custom_data(change) {
                unit.custom_data.push(change.clone());
            }
        }
        changes
    }

    /// Advance every reached threshold in order. Returns announcements and
    /// whether the boss was healed back to a hold threshold.
    pub fn advance(&mut self, hp: i64, max_hp: i64, now: u64) -> (Vec<i32>, Option<i64>) {
        let mut chats = Vec::new();
        let mut healed = None;
        if self.hold_until_ms > 0 && self.hold_until_ms > now {
            return (chats, healed);
        }
        if self.hold_until_ms > 0 {
            self.hold_until_ms = 0;
            self.guard_hp = next_hold(self, max_hp);
        }
        while self.next < THRESHOLDS.len() && self.hold_until_ms == 0 {
            let (bp, hold_ms) = THRESHOLDS[self.next];
            let threshold = hp_at(max_hp, bp);
            if hp > threshold {
                break;
            }
            self.next += 1;
            if let Some(chat) = chat_for(bp) {
                chats.push(chat);
            }
            if hold_ms > 0 {
                if self.guard_triggered.get() {
                    if hp < threshold {
                        healed = Some(threshold);
                    }
                    self.hold_from_ms = now;
                    self.hold_until_ms = now.saturating_add(hold_ms);
                    self.guard_hp = threshold;
                    break;
                }
                self.guard_triggered.set(false);
            }
            self.guard_hp = next_hold(self, max_hp);
        }
        (chats, healed)
    }
}

fn long_custom_data(id: i64, value: i64) -> CustomData {
    CustomData {
        id,
        custom_param: Some(CustomParam {
            tp: custom_param::ParamType::Long as i32,
            long_param: value,
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn keep_custom_data(data: &CustomData) -> bool {
    data.id == LOCK_HP_DATA
        && data
            .custom_param
            .as_ref()
            .is_some_and(|param| param.long_param != 0)
        || data.id == BOSS_WILD_DATA
            && data
                .custom_param
                .as_ref()
                .is_some_and(|param| param.list_long_param.first().copied().unwrap_or(0) != 0)
}

pub fn hp_at(max_hp: i64, bp: i32) -> i64 {
    (max_hp.saturating_mul(i64::from(bp)) / 10_000).max(1)
}

fn next_hold(run: &MelodyRun, max_hp: i64) -> i64 {
    THRESHOLDS[run.next..]
        .iter()
        .find(|(_, hold)| *hold > 0)
        .map(|(bp, _)| hp_at(max_hp, *bp))
        .unwrap_or(0)
}

fn chat_for(bp: i32) -> Option<i32> {
    match bp {
        9_000 => Some(CHAT_LOPE_RIPPLES),
        7_000 => Some(CHAT_SPIRITS),
        3_700 | 2_000 | 400 => Some(CHAT_SHADOW),
        _ => None,
    }
}

pub fn is_melody_scene(scene: i64) -> bool {
    matches!(scene, 3_011_130 | 3_011_120 | 3_011_107)
}

impl crate::LoopState {
    pub(super) fn begin_guild_challenge_melody(&mut self, run_id: i64) {
        let Some(run) = self.guild_challenge.runs.get(&run_id) else {
            return;
        };
        if !is_melody_scene(run.scene) || run.whale.is_some() {
            return;
        }
        let Some(boss) = self
            .monsters
            .values()
            .find(|unit| {
                unit.instance_id == run_id
                    && unit.scene == run.scene
                    && unit.life == crate::MonsterLife::Alive
                    && matches!(unit.template.npc_id, 6000041 | 6000042 | 6000004)
            })
            .map(|unit| (unit.uid, unit.template.max_hp))
        else {
            return;
        };
        self.melody_runs
            .insert(run_id, MelodyRun::new(boss.0, boss.1));
        self.begin_guild_challenge_melody_encounter(run_id);
    }

    pub(super) fn tick_guild_challenge_melody(&mut self, run_id: i64) {
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            self.melody_runs.remove(&run_id);
            self.cleanup_guild_challenge_melody_encounter(run_id);
            self.cleanup_guild_challenge_melody_waves(run_id);
            return;
        };
        let Some(melody) = self.melody_runs.get(&run_id).cloned() else {
            return;
        };
        let Some(unit) = self.monsters.get(&melody.boss).cloned() else {
            self.melody_runs.remove(&run_id);
            self.cleanup_guild_challenge_melody_staff(run_id);
            self.cleanup_guild_challenge_melody_waves(run_id);
            self.cleanup_guild_challenge_melody_encounter(run_id);
            return;
        };
        if run.settled || unit.life != crate::MonsterLife::Alive {
            self.melody_runs.remove(&run_id);
            self.cleanup_guild_challenge_melody_staff(run_id);
            self.cleanup_guild_challenge_melody_waves(run_id);
            self.cleanup_guild_challenge_melody_encounter(run_id);
            return;
        }
        let now = crate::now_ms();
        if melody.lope_until_ms > 0 && melody.lope_until_ms <= now {
            self.close_melody_lope_window(run_id);
        }
        for session_id in self.guild_challenge_room_members(&run) {
            self.sync_guild_challenge_melody_lope_form(session_id);
            self.sync_guild_challenge_melody_staff_form(session_id);
        }
        if unit.target.is_none() && (melody.next > 0 || melody.hold_until_ms > 0) {
            let scene = unit.scene;
            let uid = unit.uid;
            let max_hp = unit.template.max_hp;
            if unit.hp < max_hp {
                let change = crate::monster_hp_change(uid, max_hp);
                if let Some(monster) = self.monsters.get_mut(&uid) {
                    monster.hp = max_hp;
                }
                self.broadcast_monster(scene, uid, 0, crate::msg_id::AOI_ATTR_CHANGE, &change);
            }
            if let Some(melody) = self.melody_runs.get_mut(&run_id) {
                melody.restart(max_hp);
            }
            self.sync_melody_bar(run_id, uid, now);
            self.cleanup_guild_challenge_melody_staff(run_id);
            self.cleanup_guild_challenge_melody_waves(run_id);
            self.cleanup_guild_challenge_melody_encounter(run_id);
            self.begin_guild_challenge_melody_encounter(run_id);
            return;
        }
        if unit.target.is_some() || unit.hp < unit.template.max_hp {
            if let Some(melody) = self.melody_runs.get_mut(&run_id) {
                melody.start_countdown(now);
            }
        }
        let previous_next = melody.next;
        let movement_ready = melody.next == 4 && melody.guard_triggered.get();
        let Some((chats, healed)) = self
            .melody_runs
            .get_mut(&run_id)
            .map(|melody| melody.advance(unit.hp, unit.template.max_hp, now))
        else {
            return;
        };
        if let Some(hp) = healed {
            let scene = unit.scene;
            let uid = unit.uid;
            let change = crate::monster_hp_change(uid, hp);
            if let Some(monster) = self.monsters.get_mut(&uid) {
                monster.hp = hp;
            }
            self.broadcast_monster(scene, uid, 0, crate::msg_id::AOI_ATTR_CHANGE, &change);
        }
        for chat in chats {
            self.melody_say(&run, chat);
        }
        if previous_next == 0
            && self
                .melody_runs
                .get(&run_id)
                .is_some_and(|melody| melody.next > 0)
        {
            self.open_melody_lope_window(run_id, now, 35_000);
        }
        if previous_next < 6
            && self
                .melody_runs
                .get(&run_id)
                .is_some_and(|melody| melody.next >= 6)
        {
            self.open_melody_lope_window(run_id, now, 33_000);
        }
        if (self
            .melody_runs
            .get(&run_id)
            .is_some_and(|melody| melody.movement_started)
            || movement_ready)
            && !self.melody_staff_runs.contains_key(&run_id)
        {
            self.begin_guild_challenge_melody_staff(run_id, now);
        }
        for index in 0..8 {
            let bit = 1u8 << index;
            let Some((next, played_steps, harp_started)) = self
                .melody_runs
                .get(&run_id)
                .map(|melody| (melody.next, melody.played_steps, melody.harp_started))
            else {
                break;
            };
            if next > index && played_steps & bit == 0 {
                if index == 0 && !harp_started {
                    self.play_guild_challenge_melody_step(
                        run_id,
                        super::guild_challenge_melody_units::MelodyStep::Harp,
                    );
                    if self.cast_melody_harp(run_id, now) {
                        if let Some(melody) = self.melody_runs.get_mut(&run_id) {
                            melody.played_steps |= bit;
                        }
                    }
                    continue;
                }
                if let Some(step) = super::guild_challenge_melody_units::MelodyStep::at(index) {
                    self.play_guild_challenge_melody_step(run_id, step);
                    if let Some(melody) = self.melody_runs.get_mut(&run_id) {
                        melody.played_steps |= bit;
                    }
                }
            }
        }
        self.tick_guild_challenge_melody_encounter(run_id);
        self.tick_guild_challenge_melody_waves();
        self.sync_melody_bar(run_id, melody.boss, now);
    }

    fn sync_melody_bar(&mut self, run_id: i64, boss: i64, now: u64) {
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        let (Some(melody), Some(unit)) = (
            self.melody_runs.get_mut(&run_id),
            self.monsters.get_mut(&boss),
        ) else {
            return;
        };
        let changes = melody.sync_bar(unit, now);
        let recipients = self.guild_challenge_room_members(&run);
        for change in changes {
            let packet = CustomDataChange {
                entity_id: boss,
                custom_datas: vec![change],
                ..Default::default()
            };
            for session_id in &recipients {
                self.send_game(*session_id, crate::scripted::CUSTOM_DATA_CHANGE, &packet);
            }
        }
    }

    fn melody_say(&self, run: &crate::guild_challenge::Run, chat: i32) {
        let notice = SystemBoardCastMsgNtf {
            source: MsgSource::Npc as i32,
            chat_id: chat,
            ..Default::default()
        };
        for session_id in self.guild_challenge_room_members(run) {
            self.send_game(session_id, crate::scripted::SYSTEM_BOARD_CAST_MSG, &notice);
        }
    }

    pub(super) fn guild_challenge_melody_lope_end(&self, session_id: u64) -> u64 {
        let Some(run_id) = self.guild_challenge_run_id(session_id) else {
            return 0;
        };
        let Some(run) = self.guild_challenge.runs.get(&run_id) else {
            return 0;
        };
        let Some(melody) = self.melody_runs.get(&run_id) else {
            return 0;
        };
        let now = crate::now_ms();
        if run.settled || melody.lope_until_ms <= now {
            return 0;
        }
        if self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .is_some_and(|role| {
                !role.dead
                    && !role.scene_loading
                    && role.scene == run.scene
                    && role.instance_id == run_id
            })
        {
            melody.lope_until_ms
        } else {
            0
        }
    }

    pub(super) fn sync_guild_challenge_melody_lope(&mut self, session_id: u64) {
        let end = self.guild_challenge_melody_lope_end(session_id);
        if end > 0 {
            self.melody_give_lope(session_id, end);
        }
        self.sync_guild_challenge_melody_lope_form(session_id);
    }

    pub(super) fn sync_guild_challenge_lope(&mut self, session_id: u64) {
        self.sync_guild_challenge_melody_lope(session_id);
        self.sync_guild_challenge_chaos_court_lope(session_id);
    }

    /// Mirror the button buff into TransformMark. The director reconciles
    /// dispels/expiry on its next tick, as upstream's BuffService Changed event
    /// does; it never re-grants a manually removed button. Scene departure
    /// clears the cached form/airtime immediately.
    pub(super) fn sync_guild_challenge_melody_lope_form(&mut self, session_id: u64) {
        let on = self.guild_challenge_melody_lope_end(session_id) > 0
            && self.sessions.get(&session_id).is_some_and(|session| {
                session.role.as_ref().is_some_and(|role| {
                    role.buffs.iter().any(|buff| {
                        buff.config_id == super::guild_challenge_whale::LOPE_BUFF
                            && buff.expire_ms > crate::now_ms()
                    })
                })
            });
        let changed = if on {
            self.melody_lope_form.insert(session_id)
        } else {
            self.melody_lope_form.remove(&session_id)
        };
        if changed {
            self.set_whale_lope_transform(session_id, on);
        }
    }

    pub(super) fn melody_give_lope(&mut self, session_id: u64, end: u64) {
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
        let has_lope = role.buffs.iter().any(|buff| {
            buff.config_id == super::guild_challenge_whale::LOPE_BUFF
                && buff.expire_ms > crate::now_ms()
        });
        let data = self.world_data.clone();
        let now = crate::now_ms();
        if end <= now || has_lope {
            self.sync_guild_challenge_melody_lope_form(session_id);
            return;
        }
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
                    config_id: super::guild_challenge_whale::LOPE_BUFF,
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
        self.sync_guild_challenge_melody_lope_form(session_id);
    }

    fn melody_stop_lope(&mut self, session_id: u64) {
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return;
        };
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
                let remove = matches!(
                    buff.config_id,
                    super::guild_challenge_whale::LOPE_BUFF
                        | super::guild_challenge_whale::DOUBLE_JUMP_BUFF
                ) && buff.source_id == role_id;
                if remove {
                    removed.push(buff.guid);
                }
                !remove
            });
            removed
        };
        self.publish_buff_removed(session_id, &removed);
        if self.melody_lope_form.remove(&session_id) {
            self.set_whale_lope_transform(session_id, false);
        }
        self.melody_lope_air.remove(&session_id);
    }

    pub(super) fn open_melody_lope_window(&mut self, run_id: i64, now: u64, ms: u64) {
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        let end = now.saturating_add(ms);
        let Some(melody) = self.melody_runs.get_mut(&run_id) else {
            return;
        };
        if melody.lope_until_ms > end {
            return;
        }
        melody.lope_until_ms = end;
        for session_id in self.guild_challenge_room_members(&run) {
            self.melody_give_lope(session_id, end);
        }
    }

    fn close_melody_lope_window(&mut self, run_id: i64) {
        if let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() {
            for session_id in self.guild_challenge_room_members(&run) {
                self.melody_stop_lope(session_id);
            }
        }
        if let Some(melody) = self.melody_runs.get_mut(&run_id) {
            melody.lope_until_ms = 0;
        }
    }

    pub(super) fn cleanup_melody_lope_window(&mut self, run_id: i64) {
        self.close_melody_lope_window(run_id);
    }

    pub(super) fn cleanup_guild_challenge_melody(&mut self, run_id: i64) {
        self.close_melody_lope_window(run_id);
        self.cleanup_guild_challenge_melody_waves(run_id);
        self.cleanup_guild_challenge_melody_encounter(run_id);
        self.melody_runs.remove(&run_id);
        self.cleanup_guild_challenge_melody_staff(run_id);
    }

    pub(super) fn guild_challenge_melody_evades(
        &self,
        uid: i64,
        target_session: u64,
        skill_id: i32,
        now: u64,
    ) -> bool {
        let airborne = self
            .melody_lope_air
            .get(&target_session)
            .is_some_and(|until| *until >= now);
        if !airborne {
            return false;
        }
        if self.melody_encounters.values().any(|runtime| {
            runtime.almagias.contains(&uid)
                || runtime
                    .waves
                    .volleys
                    .iter()
                    .any(|volley| volley.source == uid)
                || runtime.waves.pending.iter().any(|(_, wave)| match wave {
                    super::guild_challenge_melody_bullets::MelodyWave::Warning {
                        source, ..
                    }
                    | super::guild_challenge_melody_bullets::MelodyWave::VortexStrike(
                        super::guild_challenge_melody_bullets::VortexPulse { source, .. },
                    ) => *source == uid,
                    _ => false,
                })
        }) {
            return true;
        }
        if let Some(melody) = self.melody_runs.values().find(|melody| melody.boss == uid) {
            let harp = melody.harp_until_ms > now
                && melody.harp_skill_id == skill_id
                && self
                    .monsters
                    .get(&uid)
                    .and_then(|unit| unit.boss_rotation.as_ref())
                    .is_some_and(|rotation| {
                        rotation.runtime.cast_serial == melody.harp_cast_serial
                    });
            if harp {
                return true;
            }
        }
        false
    }

    pub(super) fn melody_harp_skill_id(npc_id: i32) -> i32 {
        match npc_id {
            6000041 => 6008001,
            6000042 => 6008002,
            _ => 6008000,
        }
    }

    pub(super) fn cast_melody_harp(&mut self, run_id: i64, now: u64) -> bool {
        let Some(melody) = self.melody_runs.get(&run_id) else {
            return false;
        };
        let boss = melody.boss;
        if melody.harp_started {
            return false;
        }
        let Some(unit) = self.monsters.get(&melody.boss).cloned() else {
            return false;
        };
        if unit.life != crate::MonsterLife::Alive
            || unit.hp <= 0
            || unit.boss_rotation.is_none()
            || unit.control.forbidden & crate::forbidden_mask(4) != 0
            || unit.busy_until_ms > now
        {
            return false;
        }
        let template = unit.template.clone();
        let origin = unit.pos;
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return false;
        };
        let target = self
            .guild_challenge_room_members(&run)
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
                crate::distance_xz(left.1, origin).total_cmp(&crate::distance_xz(right.1, origin))
            });
        let Some((target_id, target_pos, _)) = target else {
            return false;
        };
        let final_harp = melody.next >= 7;
        let skill_id = if final_harp {
            HARP_SKILL
        } else {
            Self::melody_harp_skill_id(template.npc_id)
        };
        let Some(skill) =
            ro3_data::boss_skills::BossSkillSets::new(self.world_data.data(), Default::default())
                .script_skill(i64::from(skill_id))
        else {
            return false;
        };
        let Some(boss_unit) = self.monsters.get(&melody.boss) else {
            return false;
        };
        let effective_chant = crate::boss_skills::effective_chant_ms(
            self.world_data.data(),
            boss_unit,
            &skill,
            now,
        );
        let chant_shift = effective_chant - skill.chant_ms.max(0);
        let busy_ms = skill.busy_ms().saturating_add(chant_shift).max(0);
        let face = crate::boss_skills::cast_face(origin, target_pos);
        let effect_level = self
            .world_data
            .data()
            .row("SkillConfig", i64::from(skill_id))
            .map_or(0, |row| ro3_data::int(row, "_iSkillEffectLevel") as i32);
        let (message_id, info) = crate::boss_skills::build_use_in_skill(
            crate::boss_skills::OpenerWireInput {
                src_id: melody.boss,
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
        let center = if skill.area == ro3_data::boss_skills::BossSkillArea::AroundTarget {
            target_pos
        } else {
            origin
        };
        let harp_cast_serial;
        {
            let Some(unit) = self.monsters.get_mut(&melody.boss) else {
                return false;
            };
            let (serial, max_hits) = {
                let Some(rotation) = unit.boss_rotation.as_mut() else {
                    return false;
                };
                rotation.runtime.cast_serial = rotation.runtime.cast_serial.saturating_add(1);
                rotation.runtime.busy_until_ms = (now as i64).saturating_add(busy_ms);
                rotation.runtime.next_special_ms = (now as i64).saturating_add(
                    busy_ms
                        .saturating_add(rotation.runtime.options.global_cooldown_ms)
                        .max(skill.public_cd_ms),
                );
                (
                    rotation.runtime.cast_serial,
                    rotation.runtime.options.max_hits_per_cast,
                )
            };
            harp_cast_serial = serial;
            unit.face = face;
            unit.busy_until_ms = now.saturating_add(busy_ms as u64);
            unit.next_swing_ms = unit.next_swing_ms.max(unit.busy_until_ms);
            Self::queue_boss_ground_warnings(
                unit,
                &skill,
                serial,
                target_id,
                target_pos,
                face,
                now,
                effective_chant,
            );
            for (index, delay) in
                crate::boss_skills::attack_points_ms(self.world_data.data(), &skill, max_hits)
                    .into_iter()
                    .enumerate()
            {
                unit.pending_boss_hits.push(crate::pending_boss_hit_at(
                    self.world_data.data(),
                    &skill,
                    self.cast_serial.saturating_add(1),
                    serial,
                    now.saturating_add(delay).saturating_add_signed(chant_shift),
                    index,
                    index == 0,
                    target_id,
                    center,
                    face,
                ));
            }
        }
        self.cast_serial = self.cast_serial.saturating_add(1);
        let Some(run_state) = self.melody_runs.get_mut(&run_id) else {
            return false;
        };
        run_state.harp_started = true;
        run_state.harp_final = final_harp;
        run_state.harp_skill_id = skill_id;
        run_state.harp_until_ms = now.saturating_add(busy_ms as u64);
        run_state.harp_cast_serial = harp_cast_serial;
        if run_state.hold_until_ms > now {
            let late = now.saturating_sub(run_state.hold_from_ms);
            if late > 500 {
                run_state.hold_until_ms = run_state.hold_until_ms.saturating_add(late);
                run_state.hold_from_ms = now;
                run_state.lope_until_ms = run_state.hold_until_ms;
            }
        }
        self.broadcast_entity_at_instance(
            run.scene,
            run_id,
            crate::aoi::Entity::Monster(boss),
            origin,
            0,
            message_id,
            &info,
        );
        true
    }

    pub(super) fn guild_challenge_melody_damage(
        &self,
        instance_id: i64,
        uid: i64,
        damage: i64,
    ) -> Option<i64> {
        let melody = self.melody_runs.get(&instance_id)?;
        if self.melody_almagia(instance_id, uid) {
            return Some(0);
        }
        if melody.boss != uid {
            return None;
        }
        let unit = self.monsters.get(&uid)?;
        Some(melody.damage(unit.hp, damage, crate::now_ms()))
    }

    pub(super) fn guild_challenge_melody_blocks_death(
        &self,
        instance_id: i64,
        uid: i64,
    ) -> Option<bool> {
        let melody = self.melody_runs.get(&instance_id)?;
        if melody.boss != uid {
            return None;
        }
        let unit = self.monsters.get(&uid)?;
        Some(melody.blocks_death(unit.hp, crate::now_ms()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn holds_clamp_damage_and_advance_through_unheld_thresholds() {
        let max_hp = 1_000_000;
        let mut run = MelodyRun::new(7, max_hp);
        assert_eq!(run.guard_hp, 900_000);
        assert_eq!(run.damage(1_000_000, 100_000, 10), 100_000);
        let (chats, healed) = run.advance(900_000, max_hp, 20);
        assert_eq!(chats, vec![CHAT_LOPE_RIPPLES]);
        assert_eq!(healed, None);
        assert!(run.holding(20));
        assert_eq!(run.damage(900_000, 10, 20), 0);
        assert!(run.blocks_death(900_000, 20));

        let (_, expired_heal) = run.advance(900_000, max_hp, 35_020);
        assert_eq!(expired_heal, None);
        assert_eq!(run.damage(900_000, 500_000, 35_020), 417_000);
        let (_, healed) = run.advance(483_000, max_hp, 35_020);
        assert_eq!(healed, None);
        assert_eq!(run.next, 3);
        assert!(run.holding(35_020));
        assert_eq!(run.guard_hp, 483_000);
    }

    #[test]
    fn direct_health_loss_does_not_create_a_hold() {
        let mut run = MelodyRun::new(7, 1_000_000);
        let (_, healed) = run.advance(100_000, 1_000_000, 20);
        assert_eq!(healed, None);
        assert_eq!(run.next, 7);
        assert_eq!(run.hold_until_ms, 0);
        assert_eq!(run.guard_hp, 0);
    }

    #[test]
    fn harp_rows_follow_the_encounter_difficulty() {
        assert_eq!(crate::LoopState::melody_harp_skill_id(6000041), 6008001);
        assert_eq!(crate::LoopState::melody_harp_skill_id(6000042), 6008002);
        assert_eq!(crate::LoopState::melody_harp_skill_id(6000004), 6008000);
    }

    #[test]
    fn restart_restores_the_first_guard() {
        let mut run = MelodyRun::new(7, 1_000_000);
        run.advance(900_000, 1_000_000, 20);
        run.lope_until_ms = 55_000;
        run.harp_skill_id = 6008001;
        run.harp_until_ms = 50_000;
        run.harp_started = true;
        run.restart(1_000_000);
        assert_eq!(run.next, 0);
        assert_eq!(run.guard_hp, 900_000);
        assert_eq!(run.hold_until_ms, 0);
        assert_eq!(run.serial, 1);
        assert_eq!(run.lope_until_ms, 55_000);
        assert_eq!(run.harp_skill_id, 6008001);
        assert_eq!(run.harp_until_ms, 50_000);
        assert!(!run.harp_started);
    }
}

//! Field Bonus Time (`DBWildAFKInfo`, 5035 and the 434xx OnHook panel).
//!
//! The persisted JSON wrapper mirrors upstream `WildAfkService.State`: the
//! protobuf dataset plus the daily epoch, fractional clock and lifetime totals.
//! Session anchors are never serialized, so relogging cannot charge offline time.

use std::collections::BTreeMap;

use prost::Message;
use ro3_data::{int, int_value, GameData};
use ro3_proto::romsg::{
    db_wild_afk_info_increment as inc, AfkDropSnapshot, DbWildAfkInfo, DbWildAfkInfoIncrement,
};
use tracing::warn;

pub const SYNC: u32 = 5035;
pub const INFO: u32 = 43401;
pub const SAVE_CHARGE: u32 = 43403;
pub const COLLECTION: u32 = 43404;
pub const OFFLINE_REWARD: u32 = 43405;
pub const MAGNIFICATION: u32 = 43406;
pub const DUNGEON_START: u32 = 43408;
pub const START: u32 = 43409;
pub const PAUSE: u32 = 43410;
pub const SNAPSHOT: u32 = 43411;
pub const SUSPEND_REASON: u32 = 43412;
pub const SET_AUTO_BATTLE: u32 = 31054;

pub const ERROR_COOLDOWN: i32 = 161;
pub const ERROR_AFK_COLLECTION_INVALID: i32 = 2651;
pub const ERROR_AFK_TOGGLE_COOLDOWN: i32 = 2653;
pub const ERROR_AFK_NOT_ACTIVE: i32 = 2654;
pub const ERROR_AFK_TIME_EMPTY: i32 = 2655;
pub const ERROR_AFK_ALREADY_ACTIVE: i32 = 2656;
pub const ERROR_AFK_COLLECTION_FULL: i32 = 2657;
pub const ERROR_AFK_COLLECTION_EXISTS: i32 = 2658;
pub const ERROR_AFK_COLLECTION_MISSING: i32 = 2659;
pub const ERROR_AFK_NO_SUMMARY: i32 = 2660;
pub const ERROR_AFK_DUNGEON: i32 = 2661;

#[derive(Debug, Clone, Copy)]
pub struct Config {
    pub daily_seconds: i64,
    pub cap_seconds: i64,
    pub monitor_ms: i64,
    pub reset_hour: i64,
    pub record_limit: i64,
    pub snapshot_cooldown_secs: i64,
    pub toggle_cooldown_ms: i64,
    pub monster_limit: i64,
}

impl Config {
    pub fn from_data(data: &GameData) -> Self {
        let params = data.table("PublicParamConfig");
        let daily_seconds = params
            .get("OnHookDailyFightTime")
            .and_then(int_value)
            .unwrap_or(60)
            .max(0)
            .saturating_mul(60);
        let points = params.get("OnHookPointsLimit").and_then(int_value);
        let cap_seconds = points.filter(|value| *value > 0).unwrap_or_else(|| {
            params
                .get("OnHookFightTimeLimit")
                .and_then(int_value)
                .unwrap_or(180)
                .max(0)
                .saturating_mul(60)
        });
        Self {
            daily_seconds,
            cap_seconds,
            monitor_ms: params
                .get("OnHookConditionMonito")
                .and_then(int_value)
                .unwrap_or(10)
                .max(0)
                .saturating_mul(1000),
            reset_hour: params
                .get("OnHookDailyRefreshTime")
                .and_then(int_value)
                .unwrap_or(5),
            record_limit: params
                .get("OnHookRecordLimit")
                .and_then(int_value)
                .unwrap_or(8)
                .max(1),
            snapshot_cooldown_secs: params
                .get("OnHookAwardSnapshotCD")
                .and_then(int_value)
                .unwrap_or(5)
                .max(0),
            toggle_cooldown_ms: params
                .get("OnHookPauseButtonCD")
                .and_then(int_value)
                .unwrap_or(1)
                .max(0)
                .saturating_mul(1000),
            monster_limit: params
                .get("OnHookMonsterNum")
                .and_then(int_value)
                .unwrap_or(7)
                .max(0),
        }
    }

    /// The progression activity epoch for one of this clock's 05:00 boundaries.
    pub fn day_index(&self, epoch_secs: i64, offset_secs: i64) -> i64 {
        epoch_secs
            .saturating_add(offset_secs)
            .saturating_sub(self.reset_hour.saturating_mul(3600))
            .div_euclid(86_400)
    }

    pub fn epoch_ms(&self, now_ms: u64, offset_secs: i64) -> i64 {
        let shift = self.reset_hour.saturating_mul(3600);
        let local = i64::try_from(now_ms)
            .unwrap_or(i64::MAX)
            .saturating_div(1000)
            .saturating_add(offset_secs)
            .saturating_sub(shift);
        local
            .div_euclid(86_400)
            .saturating_mul(86_400)
            .saturating_add(shift)
            .saturating_sub(offset_secs)
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct State {
    #[serde(rename = "Data", default)]
    data: Vec<u8>,
    pub daily_epoch: i64,
    pub consumed_today_seconds: i64,
    pub remainder_ms: i64,
    pub last_toggle_ms: i64,
    #[serde(default)]
    pub total_drops: BTreeMap<i64, i64>,
    #[serde(skip)]
    pub info: DbWildAfkInfo,
    #[serde(skip)]
    pub accounted_at_ms: i64,
    #[serde(skip)]
    pub last_kill_at_ms: i64,
    #[serde(skip)]
    pub power_saving: bool,
    #[serde(skip)]
    pub last_reason: String,
    #[serde(skip)]
    pub transition_at_ms: Option<i64>,
    #[serde(skip)]
    pub persisted: Option<Vec<u8>>,
    #[serde(skip)]
    pub dirty: bool,
    #[serde(skip)]
    pub synced_info: Option<DbWildAfkInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reconcile {
    pub consumed: i64,
    pub reset: bool,
    pub exhausted: bool,
    pub reason: Option<&'static str>,
    pub ending_today_seconds: i64,
}

impl State {
    pub fn load(
        raw: Option<Vec<u8>>,
        config: &Config,
        now_ms: u64,
        offset_secs: i64,
        restore: bool,
    ) -> Result<Self, String> {
        let mut state = match raw.as_deref() {
            Some(bytes) => {
                let mut state: Self = serde_json::from_slice(bytes)
                    .map_err(|error| format!("invalid WildAFK: {error}"))?;
                if state.data.is_empty() {
                    return Err("WildAFK state is missing its dataset".into());
                }
                state.info = DbWildAfkInfo::decode(state.data.as_slice())
                    .map_err(|error| format!("invalid WildAFK dataset: {error}"))?;
                state.validate()?;
                state
            }
            None => Self {
                data: Vec::new(),
                daily_epoch: 0,
                consumed_today_seconds: 0,
                remainder_ms: 0,
                last_toggle_ms: 0,
                total_drops: BTreeMap::new(),
                info: DbWildAfkInfo::default(),
                accounted_at_ms: 0,
                last_kill_at_ms: 0,
                power_saving: false,
                last_reason: String::new(),
                transition_at_ms: None,
                persisted: None,
                dirty: true,
                synced_info: None,
            },
        };
        if !state.info.is_init {
            state.info.is_init = true;
            state.info.high_multiplier_time_seconds = config.daily_seconds;
            state.info.is_high_magnification = true;
            state.daily_epoch = config.epoch_ms(now_ms, offset_secs);
            state.dirty = true;
        }
        if restore {
            state.restore(config, now_ms, offset_secs);
        }
        state.info.is_suspended = state.info.is_high_magnification;
        state.accounted_at_ms = i64::try_from(now_ms).unwrap_or(i64::MAX);
        state.last_kill_at_ms = 0;
        state.persisted = raw;
        Ok(state)
    }

    fn validate(&self) -> Result<(), String> {
        if self.daily_epoch < 0
            || self.consumed_today_seconds < 0
            || self.remainder_ms < 0
            || self.last_toggle_ms < 0
            || self.info.high_multiplier_time_seconds < 0
            || self.info.today_kill_count < 0
            || self.info.sum_high_multiplier_time < 0
            || self.total_drops.values().any(|count| *count < 0)
            || self.info.daily_drop_records.values().any(|record| {
                record.monster_kill_count.values().any(|count| *count < 0)
                    || record.item_drop_count.values().any(|count| *count < 0)
                    || record
                        .monster_kill_count_from_team
                        .values()
                        .any(|count| *count < 0)
                    || record
                        .item_drop_count_from_team
                        .values()
                        .any(|count| *count < 0)
            })
            || self.info.current_snapshot.as_ref().is_some_and(|snapshot| {
                snapshot.item_drop_count.values().any(|count| *count < 0)
                    || snapshot
                        .item_drop_count_from_team
                        .values()
                        .any(|count| *count < 0)
            })
            || self
                .info
                .previous_snapshot
                .as_ref()
                .is_some_and(|snapshot| {
                    snapshot.item_drop_count.values().any(|count| *count < 0)
                        || snapshot
                            .item_drop_count_from_team
                            .values()
                            .any(|count| *count < 0)
                })
        {
            return Err("WildAFK state contains negative counters".into());
        }
        Ok(())
    }

    pub fn bytes(&mut self) -> Vec<u8> {
        self.data = self.info.encode_to_vec();
        serde_json::to_vec(self).expect("WildAFK state serializes")
    }

    fn restore(&mut self, config: &Config, now_ms: u64, offset_secs: i64) -> bool {
        let epoch = config.epoch_ms(now_ms, offset_secs);
        if epoch <= self.daily_epoch {
            return false;
        }
        let days = ((epoch - self.daily_epoch).max(1)).div_euclid(86_400);
        self.info.high_multiplier_time_seconds = self
            .info
            .high_multiplier_time_seconds
            .saturating_add(days.saturating_mul(config.daily_seconds))
            .min(config.cap_seconds);
        self.info.today_kill_count = 0;
        self.consumed_today_seconds = 0;
        self.info.is_high_magnification = true;
        self.info.is_suspended = true;
        self.daily_epoch = epoch;
        let mut days = self
            .info
            .daily_drop_records
            .keys()
            .copied()
            .collect::<Vec<_>>();
        days.sort_unstable_by_key(|day| std::cmp::Reverse(*day));
        for day in days.into_iter().skip(config.record_limit as usize) {
            self.info.daily_drop_records.remove(&day);
        }
        self.dirty = true;
        true
    }

    fn consume_until(&mut self, config: &Config, end_ms: i64) -> i64 {
        let until = end_ms.min(self.last_kill_at_ms.saturating_add(config.monitor_ms));
        self.remainder_ms = self
            .remainder_ms
            .saturating_add((until - self.accounted_at_ms).max(0));
        let consumed = self
            .info
            .high_multiplier_time_seconds
            .min(self.remainder_ms.div_euclid(1000));
        self.info.high_multiplier_time_seconds -= consumed;
        self.remainder_ms = if self.info.high_multiplier_time_seconds > 0 {
            self.remainder_ms % 1000
        } else {
            0
        };
        self.info.sum_high_multiplier_time =
            self.info.sum_high_multiplier_time.saturating_add(consumed);
        self.consumed_today_seconds = self.consumed_today_seconds.saturating_add(consumed);
        self.accounted_at_ms = self.accounted_at_ms.max(end_ms);
        self.dirty |= consumed > 0;
        consumed
    }

    /// Scene leave/loading and death are synchronous world events. Capture their
    /// exact boundary so the next reconcile cannot bill the post-transition gap.
    pub fn suspend_at_transition(&mut self, now_ms: u64) {
        if self.info.is_high_magnification {
            self.transition_at_ms
                .get_or_insert_with(|| i64::try_from(now_ms).unwrap_or(i64::MAX));
        }
    }

    /// `suspend_reason` is `Some` whenever the upstream `InactiveReason` is not
    /// `"active"`; its text is emitted only when the reason changes.
    pub fn reconcile(
        &mut self,
        config: &Config,
        now_ms: u64,
        offset_secs: i64,
        suspend_reason: Option<&'static str>,
        force_suspended: bool,
    ) -> Reconcile {
        let now = i64::try_from(now_ms).unwrap_or(i64::MAX);
        let transition_at_ms = self.transition_at_ms.take();
        let running = self.info.is_high_magnification && !self.info.is_suspended;
        let reset = config.epoch_ms(now_ms, offset_secs) > self.daily_epoch;
        let mut consumed = 0;
        let mut ending_today_seconds = self.consumed_today_seconds;
        if reset && running {
            consumed = self.consume_until(
                config,
                now.min(config.epoch_ms(now_ms, offset_secs).saturating_mul(1000)),
            );
            ending_today_seconds = self.consumed_today_seconds;
        }
        if reset {
            self.restore(config, now_ms, offset_secs);
            self.accounted_at_ms = self
                .accounted_at_ms
                .max(self.daily_epoch.saturating_mul(1000));
        }
        if running && !reset {
            let end = transition_at_ms.map_or(now, |transition| transition.min(now));
            consumed = self.consume_until(config, end);
        }
        if transition_at_ms.is_some() {
            // Upstream SuspendAsync clears the monitor anchor: resuming never
            // reuses the pre-transition kill to bill time after the boundary.
            self.last_kill_at_ms = 0;
        }
        self.accounted_at_ms = self.accounted_at_ms.max(now);
        let exhausted = running && self.info.high_multiplier_time_seconds <= 0;
        if self.info.high_multiplier_time_seconds <= 0 {
            self.info.high_multiplier_time_seconds = 0;
            self.info.is_high_magnification = false;
            self.remainder_ms = 0;
            self.dirty = true;
        }
        let reason = if force_suspended {
            None
        } else {
            suspend_reason
        };
        let was_suspended = self.info.is_suspended;
        self.info.is_suspended = self.info.is_high_magnification && reason.is_some();
        if self.info.is_suspended && !was_suspended {
            self.info.high_multiplier_paused_at = now.div_euclid(1000);
            self.dirty = true;
        }
        if reset || exhausted || was_suspended != self.info.is_suspended {
            self.dirty = true;
        }
        Reconcile {
            consumed,
            reset,
            exhausted,
            reason,
            ending_today_seconds,
        }
    }

    pub fn toggle_error(
        &self,
        config: &Config,
        enabled: bool,
        now_ms: u64,
        unlocked: bool,
        startable: bool,
    ) -> i32 {
        let now = i64::try_from(now_ms).unwrap_or(i64::MAX);
        if !unlocked {
            return crate::ERROR_FEATURE_UNAVAILABLE;
        }
        if enabled && !startable {
            return ERROR_AFK_DUNGEON;
        }
        if enabled && self.info.high_multiplier_time_seconds <= 0 {
            return ERROR_AFK_TIME_EMPTY;
        }
        if enabled == self.info.is_high_magnification {
            return if enabled {
                ERROR_AFK_ALREADY_ACTIVE
            } else {
                ERROR_AFK_NOT_ACTIVE
            };
        }
        if now.saturating_sub(self.last_toggle_ms) < config.toggle_cooldown_ms {
            return ERROR_AFK_TOGGLE_COOLDOWN;
        }
        0
    }

    pub fn apply_toggle(&mut self, enabled: bool, now_ms: u64, suspended: bool) {
        self.last_toggle_ms = i64::try_from(now_ms).unwrap_or(i64::MAX);
        self.info.is_high_magnification = enabled;
        self.info.is_suspended = enabled && suspended;
        if !enabled {
            self.info.high_multiplier_paused_at =
                i64::try_from(now_ms).unwrap_or(i64::MAX).div_euclid(1000);
        }
        self.dirty = true;
    }

    pub fn disable_from_setting(&mut self, now_ms: u64) {
        self.info.is_high_magnification = false;
        self.info.is_suspended = false;
        self.info.high_multiplier_paused_at =
            i64::try_from(now_ms).unwrap_or(i64::MAX).div_euclid(1000);
        self.dirty = true;
    }

    pub fn record_kill(
        &mut self,
        config: &Config,
        now_ms: u64,
        offset_secs: i64,
        npc_id: i32,
        drops: &[(i64, i64)],
        mvp_aggro: bool,
    ) -> Result<bool, String> {
        let now_secs = i64::try_from(now_ms).unwrap_or(i64::MAX).div_euclid(1000);
        let day = self.daily_epoch.min(config.epoch_ms(now_ms, offset_secs));
        if day <= 0 {
            return Err("WildAFK kill has no reconciled day".into());
        }
        if day == self.daily_epoch {
            self.info.today_kill_count = self
                .info
                .today_kill_count
                .checked_add(1)
                .ok_or("WildAFK kill counter overflow")?;
        }
        let record = self.info.daily_drop_records.entry(day).or_default();
        *record
            .monster_kill_count
            .entry(i64::from(npc_id))
            .or_default() += 1;
        for &(entry, count) in drops.iter().filter(|(_, count)| *count > 0) {
            let next = record
                .item_drop_count
                .get(&entry)
                .copied()
                .unwrap_or(0)
                .checked_add(count)
                .ok_or("WildAFK drop counter overflow")?;
            record.item_drop_count.insert(entry, next);
            let total = self
                .total_drops
                .get(&entry)
                .copied()
                .unwrap_or(0)
                .checked_add(count)
                .ok_or("WildAFK lifetime drop overflow")?;
            self.total_drops.insert(entry, total);
        }
        self.info.current_snapshot.get_or_insert(AfkDropSnapshot {
            timestamp: now_secs,
            ..Default::default()
        });
        self.info.previous_snapshot.get_or_insert(AfkDropSnapshot {
            timestamp: now_secs,
            ..Default::default()
        });
        let mut days = self
            .info
            .daily_drop_records
            .keys()
            .copied()
            .collect::<Vec<_>>();
        days.sort_unstable_by_key(|day| std::cmp::Reverse(*day));
        for old in days.into_iter().skip(config.record_limit as usize) {
            self.info.daily_drop_records.remove(&old);
        }
        self.dirty = true;
        Ok(!drops.iter().all(|(_, count)| *count <= 0) && !mvp_aggro)
    }

    pub fn snapshot_error(&self, config: &Config, now_ms: u64, unlocked: bool) -> i32 {
        if !unlocked {
            return crate::ERROR_FEATURE_UNAVAILABLE;
        }
        let now = i64::try_from(now_ms).unwrap_or(i64::MAX).div_euclid(1000);
        if self.info.current_snapshot.as_ref().is_some_and(|snapshot| {
            snapshot.timestamp > 0
                && now.saturating_sub(snapshot.timestamp) < config.snapshot_cooldown_secs
        }) {
            return ERROR_COOLDOWN;
        }
        0
    }

    pub fn apply_snapshot(&mut self, now_ms: u64) {
        let now = i64::try_from(now_ms).unwrap_or(i64::MAX).div_euclid(1000);
        self.info.previous_snapshot = Some(self.info.current_snapshot.clone().unwrap_or_default());
        self.info.current_snapshot = Some(AfkDropSnapshot {
            timestamp: now,
            item_drop_count: self
                .total_drops
                .iter()
                .map(|(entry, count)| (*entry, *count))
                .collect(),
            ..Default::default()
        });
        self.dirty = true;
    }
}

pub fn sync_increment(info: &DbWildAfkInfo, version: i64, full: bool) -> DbWildAfkInfoIncrement {
    let mut out = DbWildAfkInfoIncrement {
        version,
        sync_all_mark: full,
        ..Default::default()
    };
    if full {
        out.is_init = Some(info.is_init);
        out.is_high_magnification = Some(info.is_high_magnification);
        out.high_multiplier_time_seconds = Some(info.high_multiplier_time_seconds);
        out.today_kill_count = Some(info.today_kill_count);
        out.high_multiplier_paused_at = Some(info.high_multiplier_paused_at);
        out.sum_high_multiplier_time = Some(info.sum_high_multiplier_time);
        out.is_suspended = Some(info.is_suspended);
        out.monster_collection = Some(inc::MonsterCollectionFieldIncrement {
            value: Some(inc::monster_collection_field_increment::Value::All(
                inc::MonsterCollectionRepeatedOrigin {
                    value: info.monster_collection.clone(),
                },
            )),
        });
        out.daily_drop_records = info
            .daily_drop_records
            .iter()
            .map(|(day, record)| {
                (
                    *day,
                    inc::DailyDropRecordsFieldIncrement {
                        value: Some(inc::daily_drop_records_field_increment::Value::All(
                            record.clone(),
                        )),
                    },
                )
            })
            .collect();
        out.current_snapshot =
            info.current_snapshot
                .as_ref()
                .map(|snapshot| inc::CurrentSnapshotFieldIncrement {
                    value: Some(inc::current_snapshot_field_increment::Value::All(
                        snapshot.clone(),
                    )),
                });
        out.previous_snapshot =
            info.previous_snapshot
                .as_ref()
                .map(|snapshot| inc::PreviousSnapshotFieldIncrement {
                    value: Some(inc::previous_snapshot_field_increment::Value::All(
                        snapshot.clone(),
                    )),
                });
    }
    out
}

pub fn sync_update(
    previous: Option<&DbWildAfkInfo>,
    current: &DbWildAfkInfo,
    version: i64,
    full: bool,
) -> DbWildAfkInfoIncrement {
    let Some(previous) = previous.filter(|_| !full) else {
        return sync_increment(current, version, true);
    };
    if previous.monster_collection != current.monster_collection
        || previous.daily_drop_records != current.daily_drop_records
        || previous.current_snapshot != current.current_snapshot
        || previous.previous_snapshot != current.previous_snapshot
    {
        return sync_increment(current, version, true);
    }
    DbWildAfkInfoIncrement {
        version,
        is_init: (previous.is_init != current.is_init).then_some(current.is_init),
        is_high_magnification: (previous.is_high_magnification != current.is_high_magnification)
            .then_some(current.is_high_magnification),
        high_multiplier_time_seconds: (previous.high_multiplier_time_seconds
            != current.high_multiplier_time_seconds)
            .then_some(current.high_multiplier_time_seconds),
        today_kill_count: (previous.today_kill_count != current.today_kill_count)
            .then_some(current.today_kill_count),
        high_multiplier_paused_at: (previous.high_multiplier_paused_at
            != current.high_multiplier_paused_at)
            .then_some(current.high_multiplier_paused_at),
        sum_high_multiplier_time: (previous.sum_high_multiplier_time
            != current.sum_high_multiplier_time)
            .then_some(current.sum_high_multiplier_time),
        is_suspended: (previous.is_suspended != current.is_suspended)
            .then_some(current.is_suspended),
        ..Default::default()
    }
}

pub fn ordinary_npc(data: &GameData, npc_id: i32) -> bool {
    data.row("NPCConfig", i64::from(npc_id)).is_some_and(|npc| {
        int(npc, "_iWildMonsters") == 1 && matches!(int(npc, "_iNPCSubType"), 1 | 2)
    })
}

pub fn field_map(data: &GameData, scene: i64, instance_id: i64) -> bool {
    instance_id == 0
        && data.row("MapConfig", scene).is_some_and(|map| {
            matches!(int(map, "_iSceneType"), 1 | 6)
                || int(map, "_iSceneType") == 0
                    && data
                        .table("OnHookMonsterRecommendConfig")
                        .values()
                        .any(|row| int(row, "_iMapID") == scene)
        })
}

pub fn startable_map(data: &GameData, scene: i64, instance_id: i64) -> bool {
    field_map(data, scene, instance_id)
        || instance_id == 0
            && data
                .row("MapConfig", scene)
                .is_some_and(|map| int(map, "_iSceneType") == 0)
}

impl crate::LoopState {
    pub(crate) async fn load_wild_afk_for_role(&mut self, role_id: i64) -> Result<(), String> {
        let raw = self
            .roles
            .load_wild_afk(role_id)
            .await
            .map_err(|error| format!("WildAFK load failed: {error}"))?;
        let config = Config::from_data(self.world_data.data());
        let now = crate::now_ms();
        let preview = State::load(
            raw.clone(),
            &config,
            now,
            self.config.utc_offset_seconds,
            false,
        )?;
        let stored_role = self
            .roles
            .get(role_id)
            .await
            .map_err(|error| format!("role load failed: {error}"))?;
        let mut pending = false;
        if let Some(role) = stored_role {
            let daily = match role.daily_activity.as_deref() {
                Some(bytes) => Some(
                    ro3_proto::romsg::DbDailyActivityInfo::decode(bytes)
                        .map_err(|error| format!("invalid daily activity: {error}"))?,
                ),
                None => None,
            };
            let daily_epoch = self
                .roles
                .load_activity_epoch(role_id)
                .await
                .map_err(|error| format!("activity epoch load failed: {error}"))?
                .map(|(daily, _)| daily)
                .or_else(|| {
                    daily.as_ref().map(|daily| {
                        crate::progression::infer_activity_epoch(
                            daily,
                            self.config.utc_offset_seconds,
                        )
                        .0
                    })
                })
                .unwrap_or(0);
            let (tasks, _) = crate::tasks::load_task_book(self, role_id)
                .await
                .map_err(|error| format!("task book load failed: {error}"))?;
            pending = preview.consumed_today_seconds >= 3600
                && tasks.infos.contains_key(&500130)
                && tasks.complete_task_num.get(&500130).copied().unwrap_or(0) == 0
                && daily.is_some_and(|daily| daily.activity_data.contains_key(&106))
                && config.day_index(preview.daily_epoch, self.config.utc_offset_seconds)
                    == daily_epoch;
        }
        let state = State::load(raw, &config, now, self.config.utc_offset_seconds, !pending)?;
        let dirty = state.dirty;
        self.wild_afk.insert(role_id, state);
        if dirty {
            self.persist_wild_afk_state(role_id).await?;
        }
        Ok(())
    }

    pub(crate) async fn persist_wild_afk_state(&mut self, role_id: i64) -> Result<(), String> {
        let Some(state) = self.wild_afk.get_mut(&role_id) else {
            return Ok(());
        };
        let expected = state.persisted.clone();
        let next = state.bytes();
        self.roles
            .save_wild_afk(
                role_id,
                ro3_db::WildAfkUpdate {
                    expected,
                    next: next.clone(),
                },
            )
            .await
            .map_err(|error| format!("WildAFK save failed: {error}"))?;
        if let Some(state) = self.wild_afk.get_mut(&role_id) {
            state.persisted = Some(next);
            state.dirty = false;
        }
        Ok(())
    }

    pub(crate) fn send_wild_afk_sync(&mut self, session_id: u64, full: bool) {
        let Some((role_id, current, previous)) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .and_then(|role| {
                let state = self.wild_afk.get(&role.row.id)?;
                Some((role.row.id, state.info.clone(), state.synced_info.clone()))
            })
        else {
            return;
        };
        let version = self.next_sync_version(session_id, SYNC);
        let increment = sync_update(previous.as_ref(), &current, version, full);
        self.send_game(session_id, SYNC, &increment);
        if let Some(state) = self.wild_afk.get_mut(&role_id) {
            state.synced_info = Some(current);
        }
    }

    pub(crate) fn send_wild_afk_end_notice(&mut self, session_id: u64) {
        let Some(enabled) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .and_then(|role| self.wild_afk.get(&role.row.id))
            .map(|state| state.info.is_high_magnification)
        else {
            return;
        };
        if enabled {
            let version = self.next_sync_version(session_id, SYNC);
            self.send_game(
                session_id,
                SYNC,
                &DbWildAfkInfoIncrement {
                    version,
                    is_high_magnification: Some(true),
                    ..Default::default()
                },
            );
        }
    }

    fn wild_afk_role_context(
        &self,
        role: &crate::RoleInWorld,
        state: &State,
        now_ms: u64,
    ) -> (bool, bool, Option<&'static str>, bool) {
        let data = self.world_data.data();
        let unlocked = self.role_function_open(role, 18);
        let field = field_map(data, role.scene, role.instance_id);
        let startable = startable_map(data, role.scene, role.instance_id);
        let mvp_aggro = self.monsters.values().any(|unit| {
            unit.scene == role.scene
                && unit.instance_id == role.instance_id
                && unit.life == crate::MonsterLife::Alive
                && !unit.returning
                && unit.target == Some(role.row.id)
                && data
                    .row("NPCConfig", i64::from(unit.template.npc_id))
                    .is_some_and(|npc| matches!(int(npc, "_iNPCSubType"), 3 | 4))
        });
        let reason = if !unlocked || !field || role.scene_loading || role.dead {
            Some("")
        } else if mvp_aggro {
            Some("MvpHate")
        } else if state.last_kill_at_ms == 0
            || now_ms
                >= state
                    .last_kill_at_ms
                    .saturating_add(Config::from_data(data).monitor_ms) as u64
        {
            Some("NoKillTimeout")
        } else {
            None
        };
        (unlocked, startable, reason, mvp_aggro)
    }

    pub(crate) fn wild_afk_pending_daily_award(&self, role_id: i64) -> bool {
        let Some(state) = self.wild_afk.get(&role_id) else {
            return false;
        };
        self.wild_afk_pending_daily_award_for(
            role_id,
            state.consumed_today_seconds,
            state.daily_epoch,
        )
    }

    pub(crate) fn wild_afk_pending_daily_award_for(
        &self,
        role_id: i64,
        consumed_today_seconds: i64,
        afk_epoch: i64,
    ) -> bool {
        let Some(role) = self.sessions.values().find_map(|session| {
            let role = session.role.as_ref()?;
            (role.row.id == role_id).then_some(role)
        }) else {
            return false;
        };
        let config = Config::from_data(self.world_data.data());
        consumed_today_seconds >= 3600
            && role.daily_epoch == config.day_index(afk_epoch, self.config.utc_offset_seconds)
            && role.daily_activity.activity_data.contains_key(&106)
            && role.task_book.as_ref().is_some_and(|(book, _)| {
                book.infos.contains_key(&500130)
                    && book.complete_task_num.get(&500130).copied().unwrap_or(0) == 0
            })
    }

    pub(crate) async fn reconcile_wild_afk(
        &mut self,
        session_id: u64,
        persist_barrier: bool,
        force_suspended: bool,
        publish: bool,
    ) -> Result<Option<Reconcile>, String> {
        let role_id = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id);
        if let Some(role_id) = role_id {
            Box::pin(self.refresh_progression_activity(session_id)).await;
            let config = Config::from_data(self.world_data.data());
            if !self.wild_afk_pending_daily_award(role_id)
                && self.wild_afk.get(&role_id).is_some_and(|state| {
                    state.daily_epoch
                        < config.epoch_ms(crate::now_ms(), self.config.utc_offset_seconds)
                })
            {
                return Err("WildAFK daily reset did not commit".into());
            }
        }
        self.reconcile_wild_afk_inner(session_id, persist_barrier, force_suspended, publish)
            .await
    }

    pub(crate) async fn reconcile_wild_afk_inner(
        &mut self,
        session_id: u64,
        persist_barrier: bool,
        force_suspended: bool,
        publish: bool,
    ) -> Result<Option<Reconcile>, String> {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.clone())
        else {
            return Ok(None);
        };
        let role_id = role.row.id;
        if !self.wild_afk.contains_key(&role_id) {
            return Ok(None);
        }
        if self.wild_afk_pending_daily_award(role_id) {
            return Ok(None);
        }
        let now = crate::now_ms();
        let config = Config::from_data(self.world_data.data());
        let (_, _, reason, _) = {
            let state = self.wild_afk.get(&role_id).expect("loaded");
            self.wild_afk_role_context(&role, state, now)
        };
        let before = self.wild_afk[&role_id].info.encode_to_vec();
        let outcome = self.wild_afk.get_mut(&role_id).expect("loaded").reconcile(
            &config,
            now,
            self.config.utc_offset_seconds,
            reason,
            force_suspended,
        );
        let changed = self.wild_afk[&role_id].info.encode_to_vec() != before;
        if persist_barrier && (outcome.reset || outcome.exhausted || force_suspended) {
            self.persist_wild_afk_state(role_id).await?;
        }
        if publish && outcome.consumed > 0 {
            if let Err(error) = self
                .record_party_afk_consumption(session_id, role_id, outcome.consumed)
                .await
            {
                warn!(role = role_id, %error, "party AFK task refresh failed");
            }
        }
        if publish {
            if let Err(error) = self
                .refresh_wild_afk_tasks(session_id, self.wild_afk[&role_id].consumed_today_seconds)
                .await
            {
                warn!(role = role_id, %error, "WildAFK task refresh failed");
            }
        }
        if publish {
            if changed {
                self.send_wild_afk_sync(session_id, false);
            }
            if let Some(reason) = outcome.reason.filter(|reason| !reason.is_empty()) {
                if self.wild_afk[&role_id].last_reason != reason {
                    self.send_game(
                        session_id,
                        SUSPEND_REASON,
                        &ro3_proto::romsg::SuspendReasonRes {
                            reason: reason.into(),
                        },
                    );
                    self.wild_afk.get_mut(&role_id).expect("loaded").last_reason = reason.into();
                }
            } else {
                self.wild_afk
                    .get_mut(&role_id)
                    .expect("loaded")
                    .last_reason
                    .clear();
            }
        }
        Ok(Some(outcome))
    }

    pub(crate) async fn record_party_afk_consumption(
        &mut self,
        session_id: u64,
        role_id: i64,
        seconds: i64,
    ) -> Result<(), String> {
        if seconds <= 0 {
            return Ok(());
        }
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.clone())
        else {
            return Ok(());
        };
        let together = self.parties.team_of(role_id).is_some_and(|party| {
            party.members.iter().any(|member| {
                member.guid != role_id
                    && self
                        .role_owner
                        .get(&member.guid)
                        .is_some_and(|mate_session| {
                            self.sessions.get(mate_session).is_some_and(|mate| {
                                mate.role.as_ref().is_some_and(|mate_role| {
                                    mate_role.scene == role.scene
                                        && mate_role.instance_id == role.instance_id
                                        && self.wild_afk.get(&member.guid).is_some_and(|afk| {
                                            afk.info.is_high_magnification && !afk.info.is_suspended
                                        })
                                })
                            })
                        })
            })
        });
        if !together {
            return Ok(());
        }
        let previous_total = *self.party_afk_seconds.get(&session_id).unwrap_or(&0);
        let total = self.party_afk_seconds.entry(session_id).or_default();
        *total += seconds;
        let minutes = *total / 60;
        *total %= 60;
        if minutes <= 0 {
            return Ok(());
        }
        let Some((mut book, raw)) = self.task_entry(session_id) else {
            return Ok(());
        };
        let changed =
            crate::tasks::advance_party_afk_targets(&self.task_index.defs, &mut book, minutes);
        if changed.is_empty() {
            return Ok(());
        }
        let bytes = book.encode_to_vec();
        if let Err(error) =
            crate::tasks::save_task_book(self.roles.db(), role_id, raw, bytes.clone()).await
        {
            self.party_afk_seconds.insert(session_id, previous_total);
            return Err(format!("party AFK task save failed: {error}"));
        }
        if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            role.task_book = Some((book, Some(bytes)));
        }
        self.send_task_increment(session_id, changed, Vec::new());
        self.request_task_settle(session_id);
        Ok(())
    }

    pub(crate) async fn refresh_wild_afk_tasks(
        &mut self,
        session_id: u64,
        afk_seconds: i64,
    ) -> Result<(), String> {
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return Ok(());
        };
        let Some((mut book, raw)) = self.task_entry(session_id) else {
            return Ok(());
        };
        let lifetime_afk_seconds = self
            .wild_afk
            .get(&role_id)
            .map_or(0, |state| state.info.sum_high_multiplier_time);
        let vigor_spent = self.life_jobs.get(&role_id).map_or(0, |runtime| {
            runtime
                .state
                .daily_energy_used(crate::now_secs() as i64, self.config.utc_offset_seconds)
        });
        let changed = crate::tasks::evaluate_day_counter_tasks(
            &self.task_index.defs,
            &mut book,
            Some(afk_seconds),
            Some(lifetime_afk_seconds),
            Some(vigor_spent),
        );
        if changed.is_empty() {
            return Ok(());
        }
        let bytes = book.encode_to_vec();
        crate::tasks::save_task_book(self.roles.db(), role_id, raw.clone(), bytes.clone())
            .await
            .map_err(|error| format!("WildAFK task save failed: {error}"))?;
        if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            role.task_book = Some((book, Some(bytes)));
        }
        self.send_task_increment(session_id, changed, Vec::new());
        self.request_task_settle(session_id);
        Ok(())
    }

    pub(crate) async fn flush_wild_afk(&mut self, now_ms: u64) {
        if now_ms < self.next_wild_afk_flush_ms {
            return;
        }
        self.next_wild_afk_flush_ms = now_ms.saturating_add(30_000);
        let roles = self
            .wild_afk
            .iter()
            .filter_map(|(role_id, state)| state.dirty.then_some(*role_id))
            .collect::<Vec<_>>();
        for role_id in roles {
            if let Err(error) = self.persist_wild_afk_state(role_id).await {
                warn!(role = role_id, %error, "WildAFK checkpoint failed");
            }
        }
    }

    pub(crate) async fn tick_wild_afk(&mut self, now_ms: u64) {
        self.flush_wild_afk(now_ms).await;
    }

    pub(crate) async fn prepare_wild_afk_kill(
        &mut self,
        session_id: u64,
        npc_id: i32,
    ) -> Result<(bool, bool), String> {
        self.reconcile_wild_afk(session_id, true, false, true)
            .await?;
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.clone())
        else {
            return Ok((false, false));
        };
        let role_id = role.row.id;
        let Some(state) = self.wild_afk.get(&role_id) else {
            return Ok((false, false));
        };
        let (unlocked, _, _, mvp_aggro) = self.wild_afk_role_context(&role, state, crate::now_ms());
        let structural = unlocked
            && field_map(self.world_data.data(), role.scene, role.instance_id)
            && ordinary_npc(self.world_data.data(), npc_id);
        let bonus = structural
            && !role.dead
            && !role.scene_loading
            && !mvp_aggro
            && state.info.is_high_magnification
            && state.info.high_multiplier_time_seconds > 0;
        Ok((structural, bonus))
    }

    pub(crate) fn stage_wild_afk_kill(
        &mut self,
        role_id: i64,
        npc_id: i32,
        drops: &[(i64, i64)],
        base_exp: i64,
        job_exp: i64,
    ) -> Result<(ro3_db::WildAfkUpdate, State), String> {
        let config = Config::from_data(self.world_data.data());
        let (scene, instance_id) = self
            .sessions
            .values()
            .find_map(|session| {
                let role = session.role.as_ref()?;
                (role.row.id == role_id).then_some((role.scene, role.instance_id))
            })
            .expect("role scene");
        let mut next = self.wild_afk.get(&role_id).expect("loaded").clone();
        let mut records = drops.to_vec();
        if base_exp > 0 {
            records.push((100, base_exp));
        }
        if job_exp > 0 {
            records.push((101, job_exp));
        }
        let mvp_aggro = self.monsters.values().any(|unit| {
            unit.scene == scene
                && unit.instance_id == instance_id
                && unit.life == crate::MonsterLife::Alive
                && !unit.returning
                && unit.target == Some(role_id)
                && self
                    .world_data
                    .data()
                    .row("NPCConfig", i64::from(unit.template.npc_id))
                    .is_some_and(|npc| matches!(int(npc, "_iNPCSubType"), 3 | 4))
        });
        let at = crate::now_ms();
        let renew = next.record_kill(
            &config,
            at,
            self.config.utc_offset_seconds,
            npc_id,
            &records,
            mvp_aggro,
        )?;
        if renew {
            // Capture kill time before the reward transaction awaits SQLite.
            next.last_kill_at_ms = at as i64;
        }
        let expected = next.persisted.clone();
        let bytes = next.bytes();
        next.persisted = Some(bytes.clone());
        next.dirty = false;
        Ok((
            ro3_db::WildAfkUpdate {
                expected,
                next: bytes,
            },
            next,
        ))
    }

    pub(crate) fn apply_wild_afk_kill(&mut self, role_id: i64, next: State) {
        self.wild_afk.insert(role_id, next);
    }

    pub(crate) async fn leave_wild_afk(&mut self, session_id: u64) -> Result<(), String> {
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return Ok(());
        };
        self.reconcile_wild_afk(session_id, true, true, false)
            .await?;
        self.persist_wild_afk_state(role_id).await?;
        self.wild_afk.remove(&role_id);
        self.party_afk_seconds.remove(&session_id);
        Ok(())
    }

    pub(crate) async fn wild_afk_settings_changed(
        &mut self,
        session_id: u64,
        setting: &ro3_proto::romsg::SettingWildAfkInfo,
    ) -> Result<(), String> {
        if !setting.dis_able_consume_afk_time {
            return Ok(());
        }
        self.reconcile_wild_afk(session_id, false, false, true)
            .await?;
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return Ok(());
        };
        if let Some(state) = self.wild_afk.get_mut(&role_id) {
            state.disable_from_setting(crate::now_ms());
        }
        self.persist_wild_afk_state(role_id).await?;
        self.send_wild_afk_sync(session_id, true);
        Ok(())
    }

    pub(crate) async fn set_wild_afk_auto_battle(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req =
            ro3_proto::romsg::SetAutoBattleReq::decode(body).map_err(|_| "bad SetAutoBattleReq")?;
        self.reconcile_wild_afk(session_id, false, false, true)
            .await?;
        if let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        {
            if let Some(state) = self.wild_afk.get_mut(&role.row.id) {
                state.power_saving = !req.is_auto_battle;
            }
        }
        Ok(())
    }

    pub(crate) async fn handle_wild_afk_message(
        &mut self,
        session_id: u64,
        msg_id: u32,
        body: &[u8],
    ) -> Result<(), String> {
        match msg_id {
            INFO => {
                ro3_proto::romsg::WildAfkInfoReq::decode(body).map_err(|_| "bad WildAFKInfoReq")?;
                self.reconcile_wild_afk(session_id, false, false, true)
                    .await?;
                let role_id = self
                    .sessions
                    .get(&session_id)
                    .and_then(|session| session.role.as_ref())
                    .map(|role| role.row.id);
                let cur = role_id
                    .and_then(|role_id| self.wild_afk.get(&role_id))
                    .map_or(0, |state| state.info.high_multiplier_time_seconds);
                self.send_game(
                    session_id,
                    INFO,
                    &ro3_proto::romsg::WildAfkInfoRsp { cur_afk_time: cur },
                );
            }
            SAVE_CHARGE => {
                let req = ro3_proto::romsg::WildAfkSaveChargeReq::decode(body)
                    .map_err(|_| "bad WildAfkSaveChargeReq")?;
                if let Some(role) = self
                    .sessions
                    .get(&session_id)
                    .and_then(|session| session.role.as_ref())
                {
                    if let Some(state) = self.wild_afk.get_mut(&role.row.id) {
                        state.power_saving = req.is_save_charge;
                    }
                }
            }
            COLLECTION => {
                let req = ro3_proto::romsg::SetMonsterCollectionReq::decode(body)
                    .map_err(|_| "bad SetMonsterCollectionReq")?;
                self.reconcile_wild_afk(session_id, false, false, true)
                    .await?;
                let role_id = self
                    .sessions
                    .get(&session_id)
                    .and_then(|session| session.role.as_ref())
                    .map(|role| role.row.id);
                let config = Config::from_data(self.world_data.data());
                let unlocked = self.role_function_open(
                    self.sessions[&session_id].role.as_ref().expect("role"),
                    18,
                );
                let mut result = 0;
                if let Some(role_id) = role_id {
                    let state = self.wild_afk.get_mut(&role_id).expect("loaded");
                    let exists = state.info.monster_collection.contains(&req.monster_id);
                    let npc = self
                        .world_data
                        .data()
                        .row("NPCConfig", i64::from(req.monster_id));
                    result = if !unlocked {
                        crate::ERROR_FEATURE_UNAVAILABLE
                    } else if npc.is_none_or(|npc| int(npc, "_iWildMonsters") != 1) {
                        ERROR_AFK_COLLECTION_INVALID
                    } else if req.is_add && exists {
                        ERROR_AFK_COLLECTION_EXISTS
                    } else if !req.is_add && !exists {
                        ERROR_AFK_COLLECTION_MISSING
                    } else if req.is_add
                        && state.info.monster_collection.len() as i64 >= config.monster_limit
                    {
                        ERROR_AFK_COLLECTION_FULL
                    } else {
                        0
                    };
                    if result == 0 {
                        if req.is_add {
                            state.info.monster_collection.push(req.monster_id);
                        } else {
                            state
                                .info
                                .monster_collection
                                .retain(|id| *id != req.monster_id);
                        }
                        state.dirty = true;
                    }
                }
                if result == 0 {
                    if let Some(role_id) = role_id {
                        self.persist_wild_afk_state(role_id).await?;
                    }
                }
                self.send_game(
                    session_id,
                    COLLECTION,
                    &ro3_proto::romsg::SetMonsterCollectionRsp {
                        result,
                        monster_id: req.monster_id,
                        is_add: req.is_add,
                    },
                );
                self.send_wild_afk_sync(session_id, true);
            }
            OFFLINE_REWARD => {
                ro3_proto::romsg::ReceiveOfflineRewardReq::decode(body)
                    .map_err(|_| "bad ReceiveOfflineRewardReq")?;
                self.send_game(
                    session_id,
                    OFFLINE_REWARD,
                    &ro3_proto::romsg::ReceiveOfflineRewardRsp {
                        result: ERROR_AFK_NO_SUMMARY,
                    },
                );
            }
            DUNGEON_START => {
                ro3_proto::romsg::AfkDungeonStartReq::decode(body)
                    .map_err(|_| "bad AfkDungeonStartReq")?;
                self.send_game(
                    session_id,
                    DUNGEON_START,
                    &ro3_proto::romsg::AfkDungeonStartRsp {
                        result: crate::ERROR_FEATURE_UNAVAILABLE,
                    },
                );
            }
            MAGNIFICATION | START | PAUSE => {
                let enabled = if msg_id == MAGNIFICATION {
                    ro3_proto::romsg::SetHighMagnificationReq::decode(body)
                        .map_err(|_| "bad SetHighMagnificationReq")?
                        .status
                } else {
                    if msg_id == START {
                        ro3_proto::romsg::StartHighMultiplierTimeReq::decode(body)
                            .map_err(|_| "bad StartHighMultiplierTimeReq")?;
                    } else {
                        ro3_proto::romsg::PauseHighMultiplierTimeReq::decode(body)
                            .map_err(|_| "bad PauseHighMultiplierTimeReq")?;
                    }
                    msg_id == START
                };
                self.reconcile_wild_afk(session_id, false, false, true)
                    .await?;
                let role = self
                    .sessions
                    .get(&session_id)
                    .and_then(|session| session.role.clone())
                    .expect("role");
                let role_id = role.row.id;
                let config = Config::from_data(self.world_data.data());
                let now = crate::now_ms();
                let (unlocked, startable, reason, _) = {
                    let state = self.wild_afk.get(&role_id).expect("loaded");
                    self.wild_afk_role_context(&role, state, now)
                };
                let result = self.wild_afk[&role_id]
                    .toggle_error(&config, enabled, now, unlocked, startable);
                if result == 0 {
                    self.wild_afk
                        .get_mut(&role_id)
                        .expect("loaded")
                        .apply_toggle(enabled, now, reason.is_some());
                    self.persist_wild_afk_state(role_id).await?;
                }
                let state = &self.wild_afk[&role_id];
                if msg_id == MAGNIFICATION {
                    self.send_game(
                        session_id,
                        MAGNIFICATION,
                        &ro3_proto::romsg::SetHighMagnificationRsp {
                            result,
                            status: state.info.is_high_magnification,
                        },
                    );
                } else if enabled {
                    self.send_game(
                        session_id,
                        START,
                        &ro3_proto::romsg::StartHighMultiplierTimeRsp {
                            result,
                            remaining_time_seconds: state.info.high_multiplier_time_seconds,
                        },
                    );
                } else {
                    self.send_game(
                        session_id,
                        PAUSE,
                        &ro3_proto::romsg::PauseHighMultiplierTimeRsp {
                            result,
                            remaining_time_seconds: state.info.high_multiplier_time_seconds,
                            consumed_time_seconds: state.consumed_today_seconds,
                        },
                    );
                }
                self.send_wild_afk_sync(session_id, true);
                if result == 0 && enabled {
                    self.send_wild_afk_end_notice(session_id);
                }
            }
            SNAPSHOT => {
                ro3_proto::romsg::GenerateAfkDropSnapshotReq::decode(body)
                    .map_err(|_| "bad GenerateAFKDropSnapshotReq")?;
                self.reconcile_wild_afk(session_id, false, false, true)
                    .await?;
                let role = self
                    .sessions
                    .get(&session_id)
                    .and_then(|session| session.role.clone())
                    .expect("role");
                let role_id = role.row.id;
                let config = Config::from_data(self.world_data.data());
                let unlocked = self.role_function_open(&role, 18);
                let result =
                    self.wild_afk[&role_id].snapshot_error(&config, crate::now_ms(), unlocked);
                if result == 0 {
                    self.wild_afk
                        .get_mut(&role_id)
                        .expect("loaded")
                        .apply_snapshot(crate::now_ms());
                    self.persist_wild_afk_state(role_id).await?;
                }
                self.send_game(
                    session_id,
                    SNAPSHOT,
                    &ro3_proto::romsg::GenerateAfkDropSnapshotRsp { result },
                );
                self.send_wild_afk_sync(session_id, true);
            }
            _ => return Err("unknown WildAFK message".into()),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ro3_proto::romsg::DailyAfkDropRecord;

    fn config() -> Config {
        Config {
            daily_seconds: 3600,
            cap_seconds: 50400,
            monitor_ms: 10_000,
            reset_hour: 5,
            record_limit: 8,
            snapshot_cooldown_secs: 5,
            toggle_cooldown_ms: 1000,
            monster_limit: 7,
        }
    }

    fn state() -> State {
        State::load(None, &config(), 1_700_000_000_000, 8 * 3600, true).unwrap()
    }

    #[test]
    fn consumption_is_whole_second_capped_and_keeps_the_fraction() {
        let mut state = state();
        let cfg = config();
        state.info.is_suspended = false;
        state.last_kill_at_ms = state.accounted_at_ms;
        state.reconcile(
            &cfg,
            state.accounted_at_ms as u64 + 9_500,
            8 * 3600,
            Some("NoKillTimeout"),
            false,
        );
        assert_eq!(state.info.high_multiplier_time_seconds, 3591);
        assert_eq!(state.remainder_ms, 500);
        assert_eq!(state.consumed_today_seconds, 9);
        assert_eq!(state.info.sum_high_multiplier_time, 9);
        assert!(state.info.is_suspended);
    }

    #[test]
    fn rollover_reports_the_ending_period_seconds_before_zeroing_today() {
        let mut state = state();
        let cfg = config();
        let start = state.accounted_at_ms;
        let boundary = cfg.epoch_ms(start as u64, 8 * 3600) + 86_400;
        state.daily_epoch = boundary - 86_400;
        state.accounted_at_ms = boundary * 1000 - 1_000;
        state.last_kill_at_ms = state.accounted_at_ms;
        state.consumed_today_seconds = 3_599;
        state.info.is_suspended = false;
        assert_eq!(
            cfg.epoch_ms(boundary as u64 * 1000 + 5_000, 8 * 3600),
            boundary
        );
        let result = state.reconcile(
            &cfg,
            boundary as u64 * 1000 + 5_000,
            8 * 3600,
            Some("NoKillTimeout"),
            false,
        );
        assert!(result.reset);
        assert_eq!(result.ending_today_seconds, 3_600);
        assert_eq!(state.consumed_today_seconds, 0);
        assert_eq!(state.daily_epoch, boundary);
    }

    #[test]
    fn transition_settles_only_to_its_boundary_and_clears_the_monitor_anchor() {
        let mut state = state();
        let cfg = config();
        let start = state.accounted_at_ms;
        state.info.is_suspended = false;
        state.last_kill_at_ms = start;
        state.suspend_at_transition(start as u64 + 3_000);
        // Even if the client has already loaded the destination, the loading
        // interval itself must not be charged.
        let result = state.reconcile(
            &cfg,
            start as u64 + 9_000,
            8 * 3600,
            Some("NoKillTimeout"),
            false,
        );
        assert_eq!(result.consumed, 3);
        assert_eq!(state.info.sum_high_multiplier_time, 3);
        assert_eq!(state.accounted_at_ms, start + 9_000);
        assert_eq!(state.last_kill_at_ms, 0);
        assert!(state.info.is_suspended);
        state.reconcile(
            &cfg,
            start as u64 + 20_000,
            8 * 3600,
            Some("NoKillTimeout"),
            false,
        );
        assert_eq!(state.info.sum_high_multiplier_time, 3);
    }

    #[test]
    fn transition_clears_a_stale_anchor_even_when_already_suspended() {
        let mut state = state();
        let cfg = config();
        let start = state.accounted_at_ms;
        state.info.is_suspended = true;
        state.last_kill_at_ms = start;
        state.suspend_at_transition(start as u64 + 1_000);
        state.reconcile(&cfg, start as u64 + 2_000, 8 * 3600, Some("MvpHate"), false);
        assert_eq!(state.last_kill_at_ms, 0);
        assert_eq!(state.info.sum_high_multiplier_time, 0);
    }

    #[test]
    fn rollover_refills_calendar_days_and_never_carries_exhausted_fraction() {
        let mut state = state();
        let cfg = config();
        state.info.high_multiplier_time_seconds = 0;
        state.info.is_suspended = false;
        state.remainder_ms = 900;
        let next = state.accounted_at_ms as u64 + 2 * 86_400_000;
        let result = state.reconcile(&cfg, next, 8 * 3600, Some("NoKillTimeout"), false);
        assert!(result.reset);
        assert_eq!(state.info.high_multiplier_time_seconds, 7200);
        assert_eq!(state.remainder_ms, 0);
        assert_eq!(state.info.today_kill_count, 0);
        assert!(state.info.is_high_magnification);
    }

    #[test]
    fn kill_records_drops_exp_and_renews_only_for_positive_grants() {
        let mut state = state();
        let cfg = config();
        assert!(state
            .record_kill(
                &cfg,
                1_700_000_000_000,
                8 * 3600,
                9,
                &[(501, 2), (100, 10), (101, 5)],
                false
            )
            .unwrap());
        assert_eq!(state.info.today_kill_count, 1);
        assert_eq!(state.total_drops[&501], 2);
        assert_eq!(state.total_drops[&100], 10);
        assert!(state.info.current_snapshot.is_some());
        assert!(!state
            .record_kill(&cfg, 1_700_000_000_000, 8 * 3600, 9, &[], true)
            .unwrap());
    }

    #[test]
    fn toggle_validation_order_and_authoritative_status() {
        let mut state = state();
        let cfg = config();
        assert_eq!(state.toggle_error(&cfg, true, 0, false, true), 28);
        assert_eq!(
            state.toggle_error(&cfg, true, 0, true, false),
            ERROR_AFK_DUNGEON
        );
        assert_eq!(
            state.toggle_error(&cfg, true, 0, true, true),
            ERROR_AFK_ALREADY_ACTIVE
        );
        state.apply_toggle(false, 1000, false);
        assert!(!state.info.is_high_magnification);
        assert_eq!(state.info.high_multiplier_paused_at, 1);
        assert_eq!(
            state.toggle_error(&cfg, true, 1500, true, true),
            ERROR_AFK_TOGGLE_COOLDOWN
        );
        assert_eq!(state.toggle_error(&cfg, true, 2000, true, true), 0);
    }

    #[test]
    fn routine_sync_diffs_scalars_and_escalates_nested_changes() {
        let previous = DbWildAfkInfo {
            high_multiplier_time_seconds: 10,
            is_init: true,
            ..Default::default()
        };
        let mut current = previous.clone();
        current.high_multiplier_time_seconds = 11;
        let diff = sync_update(Some(&previous), &current, 3, false);
        assert!(!diff.sync_all_mark);
        assert_eq!(diff.high_multiplier_time_seconds, Some(11));
        assert_eq!(diff.is_init, None);
        current.monster_collection.push(9);
        assert!(sync_update(Some(&previous), &current, 4, false).sync_all_mark);
    }

    #[test]
    fn full_sync_preserves_false_zero_and_nested_maps() {
        let mut info = DbWildAfkInfo {
            is_suspended: false,
            high_multiplier_time_seconds: 0,
            ..Default::default()
        };
        info.daily_drop_records
            .insert(1, DailyAfkDropRecord::default());
        let sync = sync_increment(&info, 7, true);
        assert!(sync.sync_all_mark);
        assert_eq!(sync.is_suspended, Some(false));
        assert_eq!(sync.high_multiplier_time_seconds, Some(0));
        assert_eq!(sync.daily_drop_records.len(), 1);
    }
}

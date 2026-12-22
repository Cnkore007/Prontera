//! Life-job vigor state: durable restriction 1004, daily spending and 5018 projection.
//!
//! Upstream `LifeJobService` owns the 05:00-local day counter. Currency 407 is
//! visible/spendable vigor but remains ordinary currency until an action spends it.

use std::collections::BTreeMap;

use prost::Message;
use ro3_data::{int, int_value, GameData};
use ro3_proto::romsg::{DbRestrictInfo, RestrictInfo};

pub const LIFE_SYNC: u32 = 5010;
pub const RESTRICT_SYNC: u32 = 5018;
pub const VIGOR_ID: i32 = 1004;
pub const VIGOR_USES_ID: i32 = 1005;
pub const VIGOR_CURRENCY_ID: i32 = 407;
/// The exported client season currently served by Prontera's life-content filter.
pub const LIFE_PLAY_BOOK: i64 = 101;
pub const ERROR_LIFE_CONFIG: i32 = 6606;
pub const ERROR_LIFE_VIGOR: i32 = 6611;
pub const ERROR_LIFE_REQUIREMENTS: i32 = 6618;
pub const ERROR_LIFE_VIGOR_OVERFLOW: i32 = 6627;

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct LifeRuntime {
    pub energy_day: i64,
    pub energy_spent: i64,
    pub potion_day: i64,
    /// Last reconciled life-content playbook; zero means never reconciled.
    #[serde(default)]
    pub food_book: i64,
    /// Preserve fields written by other life-job services or newer servers.
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Default)]
pub struct Runtime {
    pub state: LifeState,
    pub persisted: Option<(Vec<u8>, Vec<u8>)>,
}

impl Runtime {
    pub fn load(
        raw: Option<(Vec<u8>, Vec<u8>)>,
        data: &GameData,
        now_secs: i64,
        offset: i64,
    ) -> Result<Self, i32> {
        let mut state = match raw.as_ref() {
            Some((restrict, runtime)) => Self::decode(restrict, runtime)?,
            None => LifeState::new(data, now_secs, offset),
        };
        state.reconcile_day(data, now_secs, offset);
        Ok(Self {
            state,
            persisted: raw,
        })
    }

    fn decode(restrict: &[u8], runtime: &[u8]) -> Result<LifeState, i32> {
        let restrict = DbRestrictInfo::decode(restrict).map_err(|_| ERROR_LIFE_CONFIG)?;
        let runtime: LifeRuntime =
            serde_json::from_slice(runtime).map_err(|_| ERROR_LIFE_CONFIG)?;
        if restrict
            .restrict_count
            .get(&VIGOR_ID)
            .is_none_or(|info| info.count < 0 || info.history_use_count < 0 || info.limit_count < 0)
            || runtime.energy_spent < 0
        {
            return Err(ERROR_LIFE_CONFIG);
        }
        Ok(LifeState { restrict, runtime })
    }

    pub fn bytes(&self) -> (Vec<u8>, Vec<u8>) {
        (
            self.state.restrict.encode_to_vec(),
            serde_json::to_vec(&self.state.runtime).expect("life runtime serializes"),
        )
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct LifeState {
    pub restrict: DbRestrictInfo,
    pub runtime: LifeRuntime,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VigorSpend {
    pub currency_used: i64,
    pub restriction_used: i64,
}

impl LifeState {
    pub fn new(data: &GameData, now_secs: i64, offset: i64) -> Self {
        let day = game_day(now_secs, offset);
        let vigor = RestrictInfo {
            id: VIGOR_ID,
            count: data
                .table("PublicParamConfig")
                .get("VitalityInitCount")
                .and_then(int_value)
                .unwrap_or(500),
            limit_count: restrict_max(data, VIGOR_ID),
            ..Default::default()
        };
        let uses = RestrictInfo {
            id: VIGOR_USES_ID,
            count: restrict_max(data, VIGOR_USES_ID),
            limit_count: restrict_max(data, VIGOR_USES_ID),
            ..Default::default()
        };
        Self {
            restrict: DbRestrictInfo {
                ro3_define_sync_version: 9998,
                restrict_count: [(VIGOR_ID, vigor), (VIGOR_USES_ID, uses)].into(),
            },
            runtime: LifeRuntime {
                energy_day: day,
                potion_day: day,
                food_book: LIFE_PLAY_BOOK,
                ..Default::default()
            },
        }
    }

    /// Resets only the daily-used counter and the display-only 1005 counter. The
    /// persistent 1004 balance never refills automatically.
    pub fn reconcile_day(&mut self, data: &GameData, now_secs: i64, offset: i64) -> bool {
        let before = self.restrict.encode_to_vec();
        let day = game_day(now_secs, offset);
        let mut changed = false;
        if self.runtime.energy_day != day {
            self.runtime.energy_day = day;
            self.runtime.energy_spent = 0;
            changed = true;
        }
        if self.runtime.potion_day != day {
            self.runtime.potion_day = day;
            if let Some(uses) = self.restrict.restrict_count.get_mut(&VIGOR_USES_ID) {
                uses.count = restrict_max(data, VIGOR_USES_ID);
                uses.limit_count = restrict_max(data, VIGOR_USES_ID);
                uses.last_recover_time = now_secs;
            }
            changed = true;
        }
        if let Some(uses) = self.restrict.restrict_count.get_mut(&VIGOR_USES_ID) {
            let limit = restrict_max(data, VIGOR_USES_ID);
            if uses.limit_count != limit {
                uses.limit_count = limit;
                changed = true;
            }
        }
        self.restrict.ro3_define_sync_version = 9998;
        changed || self.restrict.encode_to_vec() != before
    }

    pub fn daily_energy_used(&self, now_secs: i64, offset: i64) -> i64 {
        if self.runtime.energy_day == game_day(now_secs, offset) {
            self.runtime.energy_spent
        } else {
            0
        }
    }

    /// Upstream `UsableEnergy`/`UsableCap`: currency 407 tops up the visible
    /// balance up to the cap; excess currency is retained above the cap.
    pub fn projection(&self, data: &GameData, currency_407: i64) -> DbRestrictInfo {
        let mut visible = self.restrict.clone();
        visible.ro3_define_sync_version = 9998;
        let ordinary = restrict_max(data, VIGOR_ID);
        let held = self
            .restrict
            .restrict_count
            .get(&VIGOR_ID)
            .map_or(0, |info| info.count);
        let title_extra = self
            .restrict
            .restrict_count
            .get(&VIGOR_ID)
            .map_or(0, |info| info.limit_count.saturating_sub(ordinary).max(0));
        let extra_limit = data
            .table("PublicParamConfig")
            .get("VitalityExtraLimit")
            .and_then(int_value)
            .unwrap_or(5000);
        let cap = extra_limit.max(ordinary).saturating_add(title_extra);
        let currency = currency_407.max(0);
        let usable = held.max(held.saturating_add(currency).min(cap));
        if let Some(info) = visible.restrict_count.get_mut(&VIGOR_ID) {
            info.count = usable;
            info.limit_count = cap;
        }
        visible
    }

    /// Spends one action cost, using currency 407 before persisted vigor. The
    /// daily objective advances by the full cost even when currency pays all of it.
    pub fn spend(&mut self, amount: i64, currency_407: &mut i64) -> Result<VigorSpend, i32> {
        if amount < 0 || *currency_407 < 0 {
            return Err(ERROR_LIFE_CONFIG);
        }
        let currency_used = amount.min(*currency_407);
        let restriction_used = amount - currency_used;
        let info = self
            .restrict
            .restrict_count
            .get_mut(&VIGOR_ID)
            .ok_or(ERROR_LIFE_CONFIG)?;
        if info.count < restriction_used {
            return Err(ERROR_LIFE_VIGOR);
        }
        let history = info
            .history_use_count
            .checked_add(amount)
            .ok_or(ERROR_LIFE_VIGOR_OVERFLOW)?;
        let daily = self
            .runtime
            .energy_spent
            .checked_add(amount)
            .ok_or(ERROR_LIFE_VIGOR_OVERFLOW)?;
        info.count -= restriction_used;
        info.history_use_count = history;
        self.runtime.energy_spent = daily;
        *currency_407 -= currency_used;
        Ok(VigorSpend {
            currency_used,
            restriction_used,
        })
    }
}

pub fn sync_increment(
    state: &LifeState,
    data: &GameData,
    currency_407: i64,
    version: i64,
) -> ro3_proto::romsg::DbRestrictInfoIncrement {
    use ro3_proto::romsg::db_restrict_info_increment as inc;
    let visible = state.projection(data, currency_407);
    ro3_proto::romsg::DbRestrictInfoIncrement {
        version,
        sync_all_mark: true,
        restrict_count: visible
            .restrict_count
            .into_iter()
            .map(|(id, info)| {
                (
                    id,
                    inc::RestrictCountFieldIncrement {
                        value: Some(inc::restrict_count_field_increment::Value::All(info)),
                    },
                )
            })
            .collect(),
    }
}

pub(crate) fn game_day(now_secs: i64, offset: i64) -> i64 {
    (now_secs.saturating_add(offset).saturating_sub(5 * 3600)).div_euclid(86_400)
}

fn restrict_max(data: &GameData, id: i32) -> i64 {
    data.row("RestrictConfig", i64::from(id))
        .map(|row| int(row, "_iMaxRestrictNum"))
        .unwrap_or(0)
}

impl crate::LoopState {
    pub(crate) async fn load_life_state_for_role(&mut self, role_id: i64) -> Result<(), String> {
        let raw = self
            .roles
            .load_life_state(role_id)
            .await
            .map_err(|error| format!("life state load failed: {error}"))?;
        let runtime = Runtime::load(
            raw,
            self.world_data.data(),
            crate::now_secs() as i64,
            self.config.utc_offset_seconds,
        )
        .map_err(|error| format!("invalid life state: {error}"))?;
        let bytes = runtime.bytes();
        let changed = runtime.persisted.as_ref() != Some(&bytes);
        self.life_jobs.insert(role_id, runtime);
        if changed {
            self.persist_life_state(role_id, Some(bytes)).await?;
        }
        self.reconcile_life_vigor_limit(role_id).await?;
        Ok(())
    }

    pub(crate) async fn persist_life_state(
        &mut self,
        role_id: i64,
        bytes: Option<(Vec<u8>, Vec<u8>)>,
    ) -> Result<(), String> {
        let Some(runtime) = self.life_jobs.get_mut(&role_id) else {
            return Ok(());
        };
        let (restrict, runtime_bytes) = bytes.unwrap_or_else(|| runtime.bytes());
        let expected = runtime.persisted.clone();
        self.roles
            .save_life_state(
                role_id,
                ro3_db::LifeStateUpdate {
                    expected,
                    restrict: restrict.clone(),
                    runtime: runtime_bytes.clone(),
                },
            )
            .await
            .map_err(|error| format!("life state save failed: {error}"))?;
        if let Some(runtime) = self.life_jobs.get_mut(&role_id) {
            runtime.persisted = Some((restrict, runtime_bytes));
        }
        Ok(())
    }

    pub(crate) fn send_life_sync(&mut self, session_id: u64) {
        let Some((state, currency)) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .and_then(|role| {
                let state = self.life_jobs.get(&role.row.id)?;
                let currency = role
                    .currency
                    .iter()
                    .find(|(entry, _)| *entry == VIGOR_CURRENCY_ID)
                    .map_or(0, |(_, amount)| *amount);
                Some((state.state.clone(), currency))
            })
        else {
            return;
        };
        let version = self.next_sync_version(session_id, RESTRICT_SYNC);
        self.send_game(
            session_id,
            RESTRICT_SYNC,
            &sync_increment(&state, self.world_data.data(), currency, version),
        );
    }

    pub(crate) async fn leave_life_state(&mut self, session_id: u64) -> Result<(), String> {
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return Ok(());
        };
        if let Some(runtime) = self.life_jobs.get_mut(&role_id) {
            runtime.state.reconcile_day(
                self.world_data.data(),
                crate::now_secs() as i64,
                self.config.utc_offset_seconds,
            );
        }
        self.persist_life_state(role_id, None).await?;
        self.life_jobs.remove(&role_id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_ROOT: AtomicU64 = AtomicU64::new(0);

    fn data() -> GameData {
        let root = std::env::temp_dir().join(format!(
            "ro3-life-{}-{}",
            std::process::id(),
            NEXT_ROOT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config/PublicParamConfig.json"),
            br#"{"VitalityInitCount":500,"VitalityExtraLimit":5000}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("config/RestrictConfig.json"),
            br#"{"1004":{"_iID":1004,"_iMaxRestrictNum":7000},"1005":{"_iID":1005,"_iMaxRestrictNum":5}}"#,
        )
        .unwrap();
        GameData::load(root)
    }

    #[test]
    fn initializes_and_reconciles_without_refilling_vigor() {
        let data = data();
        let now = 1_700_000_000;
        let mut state = LifeState::new(&data, now, 8 * 3600);
        assert_eq!(state.restrict.restrict_count[&VIGOR_ID].count, 500);
        assert_eq!(state.restrict.restrict_count[&VIGOR_USES_ID].count, 5);
        assert_eq!(state.restrict.restrict_count[&VIGOR_USES_ID].limit_count, 5);
        state.spend(100, &mut 0).unwrap();
        assert!(!state.reconcile_day(&data, now + 1, 8 * 3600));
        assert_eq!(state.restrict.restrict_count[&VIGOR_ID].count, 400);
        assert_eq!(state.daily_energy_used(now + 1, 8 * 3600), 100);
        assert!(state.reconcile_day(&data, now + 86_400, 8 * 3600));
        assert_eq!(state.restrict.restrict_count[&VIGOR_ID].count, 400);
        assert_eq!(
            state.restrict.restrict_count[&VIGOR_USES_ID].last_recover_time,
            now + 86_400
        );
    }

    #[test]
    fn currency_pays_first_and_daily_counter_uses_full_cost() {
        let data = data();
        let now = 1_700_000_000;
        let mut state = LifeState::new(&data, now, 8 * 3600);
        let mut currency = 15;
        let spent = state.spend(20, &mut currency).unwrap();
        assert_eq!(
            spent,
            VigorSpend {
                currency_used: 15,
                restriction_used: 5,
            }
        );
        assert_eq!(currency, 0);
        assert_eq!(state.restrict.restrict_count[&VIGOR_ID].count, 495);
        assert_eq!(
            state.restrict.restrict_count[&VIGOR_ID].history_use_count,
            20
        );
        assert_eq!(state.daily_energy_used(now, 8 * 3600), 20);
    }

    #[test]
    fn projection_caps_top_up_but_retains_excess_currency() {
        let data = data();
        let now = 1_700_000_000;
        let mut state = LifeState::new(&data, now, 8 * 3600);
        state
            .restrict
            .restrict_count
            .get_mut(&VIGOR_ID)
            .unwrap()
            .count = 6900;
        let visible = state.projection(&data, 300);
        assert_eq!(visible.restrict_count[&VIGOR_ID].count, 7000);
        assert_eq!(visible.restrict_count[&VIGOR_ID].limit_count, 7000);
        state
            .restrict
            .restrict_count
            .get_mut(&VIGOR_ID)
            .unwrap()
            .count = 10;
        assert_eq!(
            state.projection(&data, 9000).restrict_count[&VIGOR_ID].count,
            7000
        );
    }

    #[test]
    fn insufficient_vigor_leaves_every_field_unchanged() {
        let data = data();
        let mut state = LifeState::new(&data, 1_700_000_000, 8 * 3600);
        state
            .restrict
            .restrict_count
            .get_mut(&VIGOR_ID)
            .unwrap()
            .count = 3;
        let before = state.clone();
        let mut currency = 2;
        assert_eq!(state.spend(6, &mut currency), Err(ERROR_LIFE_VIGOR));
        assert_eq!(state, before);
        assert_eq!(currency, 2);
    }
}

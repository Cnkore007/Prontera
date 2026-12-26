//! Durable timed-battle state shared by Rift and later timed activities.
//!
//! The upstream blob is JSON. Unknown fields are preserved so adding Rift does
//! not erase Survivor/Dragon Island/Mock Battle state written by another slice.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct CasualBattleRecord {
    pub result_id: String,
    pub battle_time: i64,
    pub outcome: i32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct CasualBattleStats {
    pub personal_score: i64,
    pub damage: i64,
    pub kills: i64,
    pub assists: i64,
    pub damage_taken: i64,
    pub healing: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ChickenCareerRecord {
    #[serde(default)]
    pub use_times: i32,
    #[serde(default)]
    pub first_place_count: i32,
    #[serde(default)]
    pub max_record_values: BTreeMap<i32, i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct State {
    #[serde(default)]
    pub one_piece_extra_day: i64,
    #[serde(default)]
    pub one_piece_extra_used: i32,
    #[serde(default)]
    pub one_piece_week: i64,
    #[serde(default)]
    pub one_piece_week_items: HashMap<i32, i32>,
    #[serde(default)]
    pub one_piece_best_milliseconds: HashMap<i64, i64>,
    #[serde(default)]
    pub casual_mmr: i32,
    #[serde(default)]
    pub casual_records: Vec<CasualBattleRecord>,
    #[serde(default)]
    pub casual_best: CasualBattleStats,
    #[serde(default)]
    pub casual_total: CasualBattleStats,
    #[serde(default)]
    pub casual_settled: std::collections::BTreeSet<i64>,
    #[serde(default)]
    pub chicken_rank: i32,
    #[serde(default)]
    pub chicken_score: i64,
    #[serde(default)]
    pub chicken_matches: i32,
    #[serde(default)]
    pub chicken_settled: BTreeSet<i64>,
    #[serde(default)]
    pub chicken_skill_library: BTreeMap<i32, i32>,
    #[serde(default)]
    pub chicken_career_library: BTreeMap<i32, i32>,
    #[serde(default)]
    pub chicken_career_records: BTreeMap<i32, ChickenCareerRecord>,
    #[serde(default)]
    pub chicken_exit_matches: i64,
    #[serde(flatten)]
    pub other: Map<String, Value>,
}

impl State {
    pub fn encode(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec(self)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(bytes)
    }

    /// Reconciles the daily extra counter and Monday-based weekly item caps.
    pub fn reconcile_rift(&mut self, day: i64, week: i64) {
        if self.one_piece_extra_day != day {
            self.one_piece_extra_day = day;
            self.one_piece_extra_used = 0;
        }
        if self.one_piece_week != week {
            self.one_piece_week = week;
            self.one_piece_week_items.clear();
        }
        // Legacy daily gain maps are dropped on the next Rift pay upstream.
        self.other.remove("OnePieceGains");
        self.other.remove("OnePieceItemGains");
        self.other.remove("ChickenRank");
        self.other.remove("ChickenScore");
        self.other.remove("ChickenMatches");
        self.other.remove("ChickenSettled");
    }
}

/// Game-calendar day number whose boundary is 05:00 realm-local time.
pub fn day_index(now_secs: i64, utc_offset_secs: i64) -> i64 {
    now_secs
        .saturating_add(utc_offset_secs)
        .saturating_sub(5 * 3_600)
        .div_euclid(86_400)
}

/// Monday day number for a game-calendar day (1970-01-01 was Thursday).
pub fn week_index(day: i64) -> i64 {
    day.saturating_sub((day + 3).rem_euclid(7))
}

impl crate::LoopState {
    /// Loads and reconciles the role's timed-battle blob before world publication.
    pub(crate) async fn load_timed_battle_for_role(&mut self, role_id: i64) -> Result<(), String> {
        let expected = self
            .roles
            .load_timed_battle(role_id)
            .await
            .map_err(|error| format!("timed-battle state load failed: {error}"))?;
        let mut state = match expected.as_deref() {
            Some(bytes) => State::decode(bytes)
                .map_err(|error| format!("invalid timed-battle state: {error}"))?,
            None => State::default(),
        };
        let now = crate::now_secs() as i64;
        let day = day_index(now, self.config.utc_offset_seconds);
        state.reconcile_rift(day, week_index(day));
        let next = state
            .encode()
            .map_err(|error| format!("timed-battle state encode: {error}"))?;
        if expected.as_ref() != Some(&next) {
            self.roles
                .save_timed_battle(
                    role_id,
                    ro3_db::TimedBattleUpdate {
                        expected: expected.clone(),
                        next: next.clone(),
                    },
                )
                .await
                .map_err(|error| format!("timed-battle state save failed: {error}"))?;
        }
        self.timed_battle.insert(role_id, state);
        let sessions = self
            .sessions
            .iter()
            .filter_map(|(session_id, session)| {
                session
                    .role
                    .as_ref()
                    .filter(|role| role.row.id == role_id)
                    .map(|_| *session_id)
            })
            .collect::<Vec<_>>();
        for session_id in sessions {
            self.sync_rift_restriction(session_id);
        }
        Ok(())
    }

    /// Publishes the OnePiece best-time asset (5038), including the wire-only
    /// zero keys the client's full Lua handler expects on login.
    pub(crate) fn send_timed_battle_sync(&mut self, session_id: u64, login: bool) {
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return;
        };
        let Some(state) = self.timed_battle.get(&role_id) else {
            return;
        };
        let info = ro3_proto::romsg::DbOnePieceInfo {
            ro3_define_sync_version: 9998,
            dungeon_min_pass_time: state.one_piece_best_milliseconds.clone(),
            npc_punish_time: HashMap::new(),
        };
        if login {
            let mut first = info.clone();
            first.dungeon_min_pass_time.insert(0, 0);
            first.npc_punish_time.insert(0, 0);
            self.send_game(session_id, 5038, &first);
        }
        self.send_game(session_id, 5038, &info);
    }

    /// Publishes the daily extra-award balance upstream overlays on restriction 5018.
    pub(crate) fn sync_rift_restriction(&mut self, session_id: u64) {
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return;
        };
        let data = self.world_data.data().clone();
        let id = data
            .table("PublicParamConfig")
            .get("OnePieceExtraRewardRestric")
            .and_then(ro3_data::int_value)
            .unwrap_or(1020);
        let max = crate::rift::restrict_max(&data, id);
        if max <= 0 {
            return;
        }
        let now = crate::now_secs() as i64;
        let offset = self.config.utc_offset_seconds;
        let day = day_index(now, offset);
        let used = self
            .timed_battle
            .get(&role_id)
            .filter(|state| state.one_piece_extra_day == day)
            .map_or(0, |state| i64::from(state.one_piece_extra_used));
        let day_start = day
            .saturating_mul(86_400)
            .saturating_add(5 * 3_600)
            .saturating_sub(offset);
        self.send_game(
            session_id,
            5018,
            &ro3_proto::romsg::DbRestrictInfoIncrement {
                version: 9998,
                sync_all_mark: true,
                restrict_count: [(
                    id as i32,
                    ro3_proto::romsg::db_restrict_info_increment::RestrictCountFieldIncrement {
                        value: Some(
                            ro3_proto::romsg::db_restrict_info_increment::restrict_count_field_increment::Value::All(
                                ro3_proto::romsg::RestrictInfo {
                                    id: id as i32,
                                    count: max.saturating_sub(used),
                                    limit_count: max,
                                    history_use_count: used,
                                    last_recover_time: day_start,
                                    next_recover_time: day_start.saturating_add(86_400),
                                },
                            ),
                        ),
                    },
                )]
                .into_iter()
                .collect(),
            },
        );
    }

    /// Applies one frozen award and its delivery marker atomically, then sends
    /// the frozen result. A crash can lose the presentation packet but cannot
    /// grant the award twice.
    pub(crate) async fn deliver_timed_battle_payload(
        &mut self,
        session_id: u64,
        source_key: &str,
        grants: &[u8],
        result: &[u8],
    ) -> Result<(), String> {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return Ok(());
        };
        let grants = serde_json::from_slice::<Vec<(i32, i64)>>(grants)
            .map_err(|error| format!("invalid timed-battle grants: {error}"))?;
        let entry = self
            .roles
            .db()
            .read({
                let source_key = source_key.to_owned();
                move |conn| {
                    Ok(conn
                        .query_row(
                            "SELECT entry FROM timed_battle_obligation WHERE source_key = ?1",
                            [source_key],
                            |row| row.get::<_, i32>(0),
                        )
                        .ok())
                }
            })
            .await
            .ok()
            .flatten();
        let costs = self
            .roles
            .db()
            .read({
                let source_key = source_key.to_owned();
                move |conn| {
                    Ok(conn
                        .query_row(
                            "SELECT costs FROM timed_battle_obligation WHERE source_key = ?1",
                            [source_key],
                            |row| row.get::<_, Vec<u8>>(0),
                        )
                        .ok())
                }
            })
            .await
            .ok()
            .flatten()
            .filter(|bytes| !bytes.is_empty())
            .map(|bytes| serde_json::from_slice::<Vec<(i32, i64)>>(&bytes))
            .transpose()
            .map_err(|error| format!("invalid timed-battle costs: {error}"))?
            .unwrap_or_default();
        let mut base_exp = 0_i64;
        let mut drops = Vec::new();
        for (entry_id, count) in grants {
            if entry_id < 0 && entry == Some(crate::casual_battle::ACTIVITY_ID) {
                drops.extend(crate::rewards::roll_pools(
                    self.world_data.data(),
                    &[i64::from(-entry_id)],
                    crate::rewards::KillContext {
                        level: role.row.level,
                        monster_level: role.row.level,
                        career: role.row.career,
                        scene_entry: role.scene,
                    },
                    &mut rand::thread_rng(),
                ));
                continue;
            }
            if count < 0 || entry_id == 101 {
                return Err("unsupported timed-battle grant".into());
            }
            if entry_id == 100 {
                base_exp = base_exp
                    .checked_add(count)
                    .ok_or("timed-battle EXP overflow")?;
            } else {
                drops.push((i64::from(entry_id), count));
            }
        }
        if drops
            .iter()
            .any(|(entry, count)| *entry == 101 || *count <= 0)
        {
            return Err("unsupported timed-battle grant".into());
        }
        let data = self.world_data.data().clone();
        let mut items = role.items.clone();
        let mut currency = role.currency.clone();
        for (entry, count) in costs {
            if let Some((_, held)) = currency.iter_mut().find(|(id, _)| *id == entry) {
                *held = held.saturating_sub(count);
            }
        }
        crate::grant_items(&data, &mut items, &mut currency, &drops);
        let progress =
            crate::award_box_progress(&data, &role, base_exp, self.config.server_open_time_secs)
                .map_err(|_| "timed-battle progression refused")?;
        let applied = self
            .roles
            .apply_timed_battle_obligation(
                source_key.to_owned(),
                ro3_db::TimedBattleAward {
                    role_id: role.row.id,
                    level: progress.level,
                    exp: progress.exp,
                    job_level: progress.job_level,
                    job_exp: progress.job_exp,
                    items: items.clone(),
                    currency: currency.clone(),
                },
            )
            .await
            .map_err(|error| format!("timed-battle award delivery failed: {error}"))?;
        if applied {
            if let Some(live) = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())
            {
                live.row.level = progress.level;
                live.row.exp = progress.exp;
                live.row.job_level = progress.job_level;
                live.row.job_exp = progress.job_exp;
                live.items = items;
                live.currency = currency;
            }
            self.send_items_sync(session_id).await;
            self.rebuild_player_properties(session_id);
            self.publish_player_stats(session_id, false);
            self.publish_power(session_id, false).await;
            self.tasks_reconnect_sync(session_id);
            self.send_life_sync(session_id);
            self.send_timed_battle_sync(session_id, false);
            self.sync_rift_restriction(session_id);
        }
        if entry == Some(crate::survivor::ENTRY) {
            self.send_game_encoded(session_id, crate::survivor::RESULT, result);
        } else if entry == Some(crate::casual_battle::ACTIVITY_ID) {
            self.send_game_encoded(session_id, crate::casual_battle::RESULT_NOTIFY, result);
        } else {
            self.send_game_encoded(session_id, crate::msg_id::DUNGEON_RESULT, result);
        }
        Ok(())
    }

    /// Replays frozen results and their unapplied awards after reconnect.
    pub(crate) async fn deliver_timed_battle_obligations(
        &mut self,
        session_id: u64,
    ) -> Result<(), String> {
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return Ok(());
        };
        let pending = self
            .roles
            .pending_timed_battle_obligations(role_id)
            .await
            .map_err(|error| format!("timed-battle obligation load failed: {error}"))?;
        for obligation in pending {
            Box::pin(self.deliver_timed_battle_payload(
                session_id,
                &obligation.source_key,
                &obligation.grants,
                &obligation.result,
            ))
            .await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rift_counters_reconcile_at_day_and_monday_boundaries() {
        let mut state = State {
            one_piece_extra_day: 10,
            one_piece_extra_used: 7,
            one_piece_week: 20,
            one_piece_week_items: HashMap::from([(1, 2)]),
            ..Default::default()
        };
        state.reconcile_rift(10, 20);
        assert_eq!(state.one_piece_extra_used, 7);
        assert_eq!(state.one_piece_week_items[&1], 2);
        state.reconcile_rift(11, 20);
        assert_eq!(state.one_piece_extra_used, 0);
        assert_eq!(state.one_piece_week_items[&1], 2);
        state.reconcile_rift(11, 21);
        assert!(state.one_piece_week_items.is_empty());
        // 1970-01-05 is Monday; the prior Thursday belongs to that week's start.
        assert_eq!(week_index(0), -3);
        assert_eq!(week_index(4), 4);
        assert_eq!(day_index(5 * 3_600 - 1, 0), -1);
        assert_eq!(day_index(5 * 3_600, 0), 0);
    }

    #[test]
    fn unknown_timed_battle_fields_round_trip_without_erasure() {
        let state = State {
            one_piece_extra_used: 2,
            chicken_rank: 7,
            other: Map::from_iter([(
                "FutureTimedBattleField".to_owned(),
                Value::Number(7_i64.into()),
            )]),
            ..Default::default()
        };
        let bytes = state.encode().unwrap();
        let decoded = State::decode(&bytes).unwrap();
        assert_eq!(decoded, state);
        assert_eq!(decoded.chicken_rank, 7);
        assert_eq!(
            decoded.other["FutureTimedBattleField"],
            Value::Number(7_i64.into())
        );
    }

    #[tokio::test]
    async fn login_replay_applies_frozen_award_once_before_result_delivery() {
        let (mut state, mut rx, _cleanup) = crate::life_forge::tests::fixture().await;
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        state.load_timed_battle_for_role(role_id).await.unwrap();
        state
            .roles
            .db()
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO timed_battle_obligation(
                        source_key, match_id, entry, role_id, grants, costs, next_state, result
                     ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    rusqlite::params![
                        "timed_battle/onepiece/replay",
                        1_i64,
                        3200101_i32,
                        role_id,
                        br#"[[501,1]]"#.as_slice(),
                        br#"[]"#.as_slice(),
                        br#"{}"#.as_slice(),
                        vec![9_u8, 8, 7]
                    ],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        state.deliver_timed_battle_obligations(1).await.unwrap();
        assert_eq!(
            state.sessions[&1]
                .role
                .as_ref()
                .unwrap()
                .items
                .iter()
                .find(|item| item.entry == 501)
                .unwrap()
                .stack,
            3
        );
        assert!(state
            .roles
            .pending_timed_battle_obligations(role_id)
            .await
            .unwrap()
            .is_empty());
        assert!(crate::tests::chat_outputs(&mut rx)
            .iter()
            .any(|(id, body)| *id == crate::msg_id::DUNGEON_RESULT && *body == vec![9, 8, 7]));
        state.deliver_timed_battle_obligations(1).await.unwrap();
        assert_eq!(
            state.sessions[&1]
                .role
                .as_ref()
                .unwrap()
                .items
                .iter()
                .find(|item| item.entry == 501)
                .unwrap()
                .stack,
            3
        );
    }

    #[tokio::test]
    async fn login_load_publishes_only_after_cas_and_rejects_corrupt_state() {
        let (mut state, _rx, _cleanup) = crate::life_forge::tests::fixture().await;
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        state.load_timed_battle_for_role(role_id).await.unwrap();
        assert!(state.timed_battle.contains_key(&role_id));
        let persisted = state
            .roles
            .load_timed_battle(role_id)
            .await
            .unwrap()
            .unwrap();
        state
            .roles
            .save_timed_battle(
                role_id,
                ro3_db::TimedBattleUpdate {
                    expected: Some(persisted),
                    next: b"not-json".to_vec(),
                },
            )
            .await
            .unwrap();
        let before = state.timed_battle[&role_id].clone();
        assert!(state.load_timed_battle_for_role(role_id).await.is_err());
        assert_eq!(state.timed_battle[&role_id], before);
    }
}

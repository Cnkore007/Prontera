//! Mock Battle / Leisure Forty availability, party signup and profile shell.
//!
//! Upstream `CasualBattleService.cs`. Arena formation, combat, virtual teams and
//! settlement are deliberately not claimed by this slice.

use prost::Message;
use ro3_data::{int, int_value, GameData};
use ro3_proto::romsg::{
    CancelMatchNotify, CancelMatchReq, CancelMatchResp, CasualBattleRes, CommonDailyActivityReq,
    CommonDailyActivityRes, DbDailyActivityData, PlayerActivityInfo, StartMatchResp,
};

use crate::timed_battle::{CasualBattleStats, State};

pub const ACTIVITY_ID: i32 = 3304;
pub const FUNCTION_ID: i64 = 5903;
pub const TIME_LIMIT_ID: i64 = 1084;
pub const PROFILE_SYNC: u32 = 5070;
pub const SIGNUP: u32 = 43504;
pub const ERROR_ACTIVITY_PERIOD: i32 = 5801;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
    pub state: String,
    pub start: i64,
    pub end: i64,
}

impl Window {
    pub fn contains(&self, now: i64) -> bool {
        self.start <= now && now < self.end
    }
}

#[derive(Debug, Clone)]
pub struct Group {
    pub id: i64,
    pub members: Vec<(u64, i64)>,
    pub window_start: i64,
}

#[derive(Debug, Default)]
pub struct Runtime {
    pub groups: Vec<Group>,
    pub next_id: i64,
    pub last_phase: Option<String>,
}

/// Evaluates the authored weekly TimeLimitConfig segments in realm-local time.
/// The 1084 rows use Monday-zero `_iWeekStart/_iWeekEnd` second offsets.
pub fn segments(data: &GameData, now: i64, offset: i64, server_open: i64) -> Vec<Window> {
    let local_day = now.saturating_add(offset).div_euclid(86_400);
    let monday = local_day.saturating_sub((local_day + 3).rem_euclid(7));
    let monday_unix = monday.saturating_mul(86_400).saturating_sub(offset);
    // ActivityClock anchors Week at the ceiling of the realm opening. A realm
    // opened after Monday therefore starts with the following week's segments.
    let anchor = if server_open > monday_unix {
        monday_unix.saturating_add(604_800)
    } else {
        monday_unix
    };
    let mut windows = Vec::new();
    for row in data.table("TimeLimitConfig").values() {
        if int(row, "_iTimeLimitId") != TIME_LIMIT_ID {
            continue;
        }
        let Some(start_offset) = row.get("_iWeekStart").and_then(int_value) else {
            continue;
        };
        let Some(end_offset) = row.get("_iWeekEnd").and_then(int_value) else {
            continue;
        };
        if start_offset < 0 || end_offset <= start_offset {
            continue;
        }
        let state = row
            .get("_strStateName")
            .and_then(serde_json::Value::as_str)
            .filter(|state| !state.is_empty())
            .unwrap_or("Start")
            .to_owned();
        let first_week = if anchor > now { 0 } else { -1 };
        for week in first_week..=1 {
            let start = anchor
                .saturating_add(week * 604_800)
                .saturating_add(start_offset);
            let end = anchor
                .saturating_add(week * 604_800)
                .saturating_add(end_offset);
            if start >= server_open && end > start {
                windows.push(Window {
                    state: state.clone(),
                    start,
                    end,
                });
            }
        }
    }
    windows.sort_by_key(|window| (window.start, window.end));
    windows
}

pub fn current_window(data: &GameData, now: i64, offset: i64, server_open: i64) -> Option<Window> {
    segments(data, now, offset, server_open)
        .into_iter()
        .find(|window| window.contains(now))
}

pub fn project_daily(
    daily: &mut ro3_proto::romsg::DbDailyActivityInfo,
    windows: &[Window],
    now: i64,
) {
    let current = windows.iter().find(|window| window.contains(now));
    let next = windows.iter().find(|window| window.start > now);
    let outer = current.or(next);
    let row = daily
        .activity_data
        .entry(ACTIVITY_ID)
        .or_insert_with(|| DbDailyActivityData {
            activity_id: ACTIVITY_ID,
            ..Default::default()
        });
    row.start_time = outer.map_or(1, |window| window.start);
    row.end_time = outer.map_or(2, |window| window.end);
    row.activity_info = Some(PlayerActivityInfo {
        activity_param: Some(Default::default()),
        activity_key: ACTIVITY_ID.to_string(),
        activity_instance: current.map_or(0, |window| window.start),
        state: current.map_or_else(|| "_close".to_owned(), |window| window.state.clone()),
        is_enter_complete: current.is_some(),
        playbook: 101,
        cur_start_time: current.map_or(0, |window| window.start),
        cur_end_time: current.map_or(0, |window| window.end),
        ..Default::default()
    });
}

fn wire_stats(stats: &CasualBattleStats) -> ro3_proto::romsg::CasualBattleStats {
    ro3_proto::romsg::CasualBattleStats {
        personal_score: stats.personal_score,
        damage: stats.damage,
        kills: stats.kills,
        assists: stats.assists,
        damage_taken: stats.damage_taken,
        healing: stats.healing,
    }
}

impl State {
    pub fn casual_profile(
        &self,
        start_mmr: i32,
        version: i64,
    ) -> ro3_proto::romsg::DbCasualBattleInfoIncrement {
        use ro3_proto::romsg::db_casual_battle_info_increment as inc;
        let records = self
            .casual_records
            .iter()
            .map(|record| ro3_proto::romsg::CasualBattleHistoryRecord {
                result_id: record.result_id.clone(),
                battle_time: record.battle_time,
                outcome: record.outcome,
            })
            .collect();
        ro3_proto::romsg::DbCasualBattleInfoIncrement {
            version,
            sync_all_mark: true,
            mmr: Some(if self.casual_mmr == 0 {
                start_mmr
            } else {
                self.casual_mmr
            }),
            recent_records: Some(inc::RecentRecordsFieldIncrement {
                value: Some(inc::recent_records_field_increment::Value::All(
                    inc::RecentRecordsRepeatedOrigin { value: records },
                )),
            }),
            best_record: Some(inc::BestRecordFieldIncrement {
                value: Some(inc::best_record_field_increment::Value::All(wire_stats(
                    &self.casual_best,
                ))),
            }),
            lifetime_total: Some(inc::LifetimeTotalFieldIncrement {
                value: Some(inc::lifetime_total_field_increment::Value::All(wire_stats(
                    &self.casual_total,
                ))),
            }),
        }
    }
}

impl crate::LoopState {
    pub(crate) fn send_casual_profile_sync(&mut self, session_id: u64) {
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return;
        };
        let version = self.next_sync_version(session_id, PROFILE_SYNC);
        let Some(state) = self.timed_battle.get(&role_id) else {
            return;
        };
        let start = self
            .world_data
            .data()
            .table("PublicParamConfig")
            .get("RelaxGVGStartMMR")
            .and_then(int_value)
            .unwrap_or(1000)
            .clamp(0, i64::from(i32::MAX)) as i32;
        let profile = state.casual_profile(start, version);
        self.send_game(session_id, PROFILE_SYNC, &profile);
    }

    pub(crate) fn send_casual_phase_sync(&mut self, session_id: u64) {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return;
        };
        let mut daily = role.daily_activity.clone();
        let now = crate::now_secs() as i64;
        let windows = segments(
            self.world_data.data().as_ref(),
            now,
            self.config.utc_offset_seconds,
            self.config.server_open_time_secs as i64,
        );
        project_daily(&mut daily, &windows, now);
        let version = self.next_sync_version(session_id, crate::msg_id::DAILY_ACTIVITY_SYNC);
        self.send_game(
            session_id,
            crate::msg_id::DAILY_ACTIVITY_SYNC,
            &crate::progression::daily_increment(&daily, version),
        );
    }

    fn casual_admission(&self, session_id: u64) -> i32 {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
        else {
            return crate::ERROR_PARAMETER;
        };
        let data = self.world_data.data().as_ref();
        let level = data
            .row("DailyActivityConfig", i64::from(ACTIVITY_ID))
            .map(|row| int(row, "_iiLv"))
            .unwrap_or(0);
        if !self.timed_battle.contains_key(&role.row.id) {
            return crate::ERROR_PARAMETER;
        }
        if (role.row.level as i64) < level || !self.role_function_open(role, FUNCTION_ID) {
            return crate::ERROR_FEATURE_UNAVAILABLE;
        }
        if role.scene_loading
            || role.instance_id != 0
            || role.dead
            || self.casual_battle.groups.iter().any(|group| {
                group
                    .members
                    .iter()
                    .any(|(member, _)| *member == session_id)
            })
        {
            return crate::rift::ERROR_DUNGEON_BUSY;
        }
        0
    }

    pub(crate) async fn casual_battle_signup(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let req = CommonDailyActivityReq::decode(body).map_err(|_| "bad CommonDailyActivityReq")?;
        if !matches!(
            req.activity,
            Some(ro3_proto::romsg::common_daily_activity_req::Activity::CasualBattleSignUp(_))
        ) {
            // Other 43504 oneof branches belong to systems not present in this
            // shell; leave them unrouted rather than answering as Mock Battle.
            return Ok(());
        }
        let now = crate::now_secs() as i64;
        let window = current_window(
            self.world_data.data().as_ref(),
            now,
            self.config.utc_offset_seconds,
            self.config.server_open_time_secs as i64,
        );
        let mut error = if req.activity_id != ACTIVITY_ID {
            crate::ERROR_PARAMETER
        } else if window
            .as_ref()
            .is_none_or(|window| window.state != "Matching")
        {
            ERROR_ACTIVITY_PERIOD
        } else {
            self.casual_admission(session_id)
        };
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            self.send_game(
                session_id,
                SIGNUP,
                &CommonDailyActivityRes {
                    result: crate::ERROR_PARAMETER,
                    activity_id: req.activity_id,
                    request_id: req.request_id,
                    activity: Some(
                        ro3_proto::romsg::common_daily_activity_res::Activity::CasualBattleSignUp(
                            CasualBattleRes::default(),
                        ),
                    ),
                },
            );
            return Ok(());
        };
        let mut members = vec![(session_id, role.row.id)];
        if error == 0 {
            if let Some(party) = self.parties.team_of(role.row.id).cloned() {
                if party.leader != role.row.id {
                    error = crate::party::ERROR_NO_PERMISSION;
                } else {
                    for member in party
                        .members
                        .iter()
                        .filter(|member| member.guid != role.row.id)
                    {
                        let Some(member_session) = self.role_owner.get(&member.guid).copied()
                        else {
                            error = crate::party::ERROR_PLAYER_OFFLINE;
                            break;
                        };
                        error = self.casual_admission(member_session);
                        if error != 0 {
                            break;
                        }
                        let member_role = self.sessions[&member_session].role.as_ref().unwrap();
                        members.push((member_session, member_role.row.id));
                    }
                }
            }
        }
        if error == 0 {
            self.casual_battle.next_id = self.casual_battle.next_id.saturating_add(1);
            self.casual_battle.groups.push(Group {
                id: self.casual_battle.next_id,
                members: members.clone(),
                window_start: window.as_ref().unwrap().start,
            });
        }
        self.send_game(
            session_id,
            SIGNUP,
            &CommonDailyActivityRes {
                result: error,
                activity_id: req.activity_id,
                request_id: req.request_id,
                activity: Some(
                    ro3_proto::romsg::common_daily_activity_res::Activity::CasualBattleSignUp(
                        CasualBattleRes::default(),
                    ),
                ),
            },
        );
        if error == 0 {
            let start = StartMatchResp {
                match_entry_id: ACTIVITY_ID,
                match_start_time: now,
                ..Default::default()
            };
            for (member, _) in members {
                self.send_game(member, crate::msg_id::DUNGEON_MATCH_START, &start);
            }
        }
        Ok(())
    }

    pub(crate) async fn cancel_casual_signup(
        &mut self,
        session_id: u64,
        _req: &CancelMatchReq,
    ) -> Result<(), String> {
        let role_id = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map_or(0, |role| role.row.id);
        let index = self.casual_battle.groups.iter().position(|group| {
            group
                .members
                .iter()
                .any(|(member, _)| *member == session_id)
        });
        let group = index.map(|index| self.casual_battle.groups.remove(index));
        self.send_game(
            session_id,
            crate::msg_id::DUNGEON_MATCH_CANCEL,
            &CancelMatchResp {
                match_entry_id: ACTIVITY_ID,
                cancel_player: role_id,
                ..Default::default()
            },
        );
        if let Some(group) = group {
            let reply = CancelMatchResp {
                match_entry_id: ACTIVITY_ID,
                cancel_player: role_id,
                ..Default::default()
            };
            for (member, _) in group
                .members
                .into_iter()
                .filter(|(member, _)| *member != session_id)
            {
                self.send_game(member, crate::msg_id::DUNGEON_MATCH_CANCEL, &reply);
            }
        }
        Ok(())
    }

    pub(crate) fn tick_casual_battle(&mut self) {
        let now = crate::now_secs() as i64;
        let window = current_window(
            self.world_data.data().as_ref(),
            now,
            self.config.utc_offset_seconds,
            self.config.server_open_time_secs as i64,
        );
        let phase = window.as_ref().map_or_else(
            || "_close".to_owned(),
            |window| format!("{}/{}/{}", window.state, window.start, window.end),
        );
        if self.casual_battle.last_phase.as_ref() == Some(&phase) {
            return;
        }
        self.casual_battle.last_phase = Some(phase);
        let sessions = self.sessions.keys().copied().collect::<Vec<_>>();
        for session_id in sessions {
            if self.sessions[&session_id].role.is_some() {
                self.send_casual_phase_sync(session_id);
            }
        }
        // This shell does not form arenas. End the HUD search honestly at the
        // Battling/closed boundary instead of leaving a permanent timer.
        if window
            .as_ref()
            .is_none_or(|window| window.state != "Matching")
        {
            let groups = std::mem::take(&mut self.casual_battle.groups);
            for group in groups {
                let notify = CancelMatchNotify {
                    match_entry_id: ACTIVITY_ID,
                    manual_cancel: true,
                };
                for (session_id, _) in group.members {
                    self.send_game(
                        session_id,
                        crate::msg_id::DUNGEON_MATCH_CANCEL_NOTIFY,
                        &notify,
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn write(root: &std::path::Path, name: &str, value: serde_json::Value) {
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config").join(format!("{name}.json")),
            serde_json::to_vec(&value).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn authored_weekly_segments_cover_monday_and_friday_boundaries() {
        let root = std::env::temp_dir().join(format!(
            "ro3-casual-clock-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("config")).unwrap();
        write(
            &root,
            "TimeLimitConfig",
            serde_json::json!({
                "103":{"_iTimeLimitId":1084,"_iWeekStart":73800,"_iWeekEnd":74100,"_strStateName":"Matching"},
                "104":{"_iTimeLimitId":1084,"_iWeekStart":74100,"_iWeekEnd":74700,"_strStateName":"Battling"},
                "127":{"_iTimeLimitId":1084,"_iWeekStart":401400,"_iWeekEnd":401700,"_strStateName":"Matching"},
                "128":{"_iTimeLimitId":1084,"_iWeekStart":401700,"_iWeekEnd":402300,"_strStateName":"Battling"}
            }),
        );
        let data = GameData::load(&root);
        let monday = 19_996_i64;
        let at = |day: i64, hour: i64, minute: i64| day * 86_400 + hour * 3600 + minute * 60;
        assert_eq!(current_window(&data, at(monday, 20, 29), 0, 0), None);
        assert_eq!(
            current_window(&data, at(monday, 20, 30), 0, 0)
                .unwrap()
                .state,
            "Matching"
        );
        assert_eq!(
            current_window(&data, at(monday, 20, 35), 0, 0)
                .unwrap()
                .state,
            "Battling"
        );
        assert_eq!(current_window(&data, at(monday, 20, 45), 0, 0), None);
        let friday = monday + 4;
        assert_eq!(
            current_window(&data, at(friday, 15, 30), 0, 0)
                .unwrap()
                .state,
            "Matching"
        );
        assert_eq!(
            current_window(&data, at(friday, 15, 35), 0, 0)
                .unwrap()
                .state,
            "Battling"
        );
        assert_eq!(
            current_window(&data, at(friday, 15, 30), 0, at(friday, 12, 0)),
            None,
            "the opening partial week is omitted"
        );
        assert_eq!(
            current_window(&data, at(friday + 7, 15, 30), 0, at(friday, 12, 0))
                .unwrap()
                .state,
            "Matching"
        );
        let mut daily = ro3_proto::romsg::DbDailyActivityInfo::default();
        let windows = segments(&data, at(monday, 20, 29), 0, 0);
        project_daily(&mut daily, &windows, at(monday, 20, 29));
        let row = &daily.activity_data[&ACTIVITY_ID];
        assert_eq!(row.start_time, at(monday, 20, 30));
        assert_eq!(row.end_time, at(monday, 20, 35));
        assert_eq!(row.activity_info.as_ref().unwrap().state, "_close");
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn signup_cancel_and_profile_follow_the_availability_shell() {
        let (mut state, mut rx, cleanup) = crate::life_forge::tests::fixture().await;
        let root = cleanup.0.join("data");
        write(
            &root,
            "DailyActivityConfig",
            serde_json::json!({
                "3304":{"_iID":3304,"_iiLv":50,"_iFunction":5903,"_iTimeCtrlId":1084}
            }),
        );
        write(
            &root,
            "TimeLimitConfig",
            serde_json::json!({
                "1":{"_iTimeLimitId":1084,"_iWeekStart":0,"_iWeekEnd":604799,"_strStateName":"Matching"}
            }),
        );
        write(
            &root,
            "PublicParamConfig",
            serde_json::json!({"RelaxGVGStartMMR":1000}),
        );
        let data = Arc::new(GameData::load(&root));
        state.world_data = Arc::new(crate::WorldData::new(data));
        state.config.server_open_time_secs = 0;
        let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
        role.row.level = 50;
        role.dead = false;
        role.scene_loading = false;
        role.instance_id = 0;
        let role_id = role.row.id;
        state.load_timed_battle_for_role(role_id).await.unwrap();
        let request = CommonDailyActivityReq {
            activity_id: ACTIVITY_ID,
            request_id: 7,
            activity: Some(
                ro3_proto::romsg::common_daily_activity_req::Activity::CasualBattleSignUp(
                    ro3_proto::romsg::CasualBattleSignUpReq::default(),
                ),
            ),
        };
        let mut wrong_oneof = request;
        wrong_oneof.activity = Some(
            ro3_proto::romsg::common_daily_activity_req::Activity::Placeholder(Default::default()),
        );
        state
            .casual_battle_signup(1, &wrong_oneof.encode_to_vec())
            .await
            .unwrap();
        assert!(state.casual_battle.groups.is_empty());
        assert!(crate::tests::chat_outputs(&mut rx).is_empty());
        state
            .casual_battle_signup(1, &request.encode_to_vec())
            .await
            .unwrap();
        assert_eq!(state.casual_battle.groups.len(), 1);
        let outputs = crate::tests::chat_outputs(&mut rx);
        assert!(outputs.iter().any(|(id, body)| *id == SIGNUP
            && CommonDailyActivityRes::decode(body.as_slice())
                .is_ok_and(|reply| reply.result == 0 && reply.request_id == 7)));
        assert!(outputs
            .iter()
            .any(|(id, body)| *id == crate::msg_id::DUNGEON_MATCH_START
                && StartMatchResp::decode(body.as_slice())
                    .is_ok_and(|reply| reply.match_entry_id == ACTIVITY_ID)));
        state
            .casual_battle_signup(1, &request.encode_to_vec())
            .await
            .unwrap();
        assert!(crate::tests::chat_outputs(&mut rx)
            .iter()
            .any(|(id, body)| *id == SIGNUP
                && CommonDailyActivityRes::decode(body.as_slice())
                    .is_ok_and(|reply| reply.result == crate::rift::ERROR_DUNGEON_BUSY)));
        state
            .cancel_casual_signup(
                1,
                &CancelMatchReq {
                    match_entry_id: ACTIVITY_ID,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(state.casual_battle.groups.is_empty());
        assert!(crate::tests::chat_outputs(&mut rx)
            .iter()
            .any(|(id, body)| *id == crate::msg_id::DUNGEON_MATCH_CANCEL
                && CancelMatchResp::decode(body.as_slice())
                    .is_ok_and(|reply| reply.cancel_player == role_id)));
        let timed = state.timed_battle.remove(&role_id).unwrap();
        state
            .casual_battle_signup(1, &request.encode_to_vec())
            .await
            .unwrap();
        assert!(crate::tests::chat_outputs(&mut rx)
            .iter()
            .any(|(id, body)| {
                *id == SIGNUP
                    && CommonDailyActivityRes::decode(body.as_slice())
                        .is_ok_and(|reply| reply.result == crate::ERROR_PARAMETER)
            }));
        state.timed_battle.insert(role_id, timed);
        let member = |guid: i64, name: &str| ro3_db::PartyMember {
            guid,
            joined: 1,
            name: name.into(),
            career: 1000,
            level: 50,
            sex: 1,
            head_image: 0,
            guild_id: 0,
            guild_name: String::new(),
            map_id: 10111,
        };
        state.parties.rows.insert(
            88,
            ro3_db::PartyRow {
                team_id: 88,
                revision: 1,
                leader: role_id + 1,
                created: 1,
                target_id: 0,
                min_battle_point: 0,
                description: String::new(),
                area: String::new(),
                play_book_id: 0,
                members: vec![member(role_id + 1, "Other"), member(role_id, "Hero")],
            },
        );
        state
            .casual_battle_signup(1, &request.encode_to_vec())
            .await
            .unwrap();
        assert!(crate::tests::chat_outputs(&mut rx)
            .iter()
            .any(|(id, body)| {
                *id == SIGNUP
                    && CommonDailyActivityRes::decode(body.as_slice())
                        .is_ok_and(|reply| reply.result == crate::party::ERROR_NO_PERMISSION)
            }));
        state.parties.rows.get_mut(&88).unwrap().leader = role_id;
        state.parties.rows.get_mut(&88).unwrap().members[0].guid = role_id + 99;
        state
            .casual_battle_signup(1, &request.encode_to_vec())
            .await
            .unwrap();
        assert!(crate::tests::chat_outputs(&mut rx)
            .iter()
            .any(|(id, body)| {
                *id == SIGNUP
                    && CommonDailyActivityRes::decode(body.as_slice())
                        .is_ok_and(|reply| reply.result == crate::party::ERROR_PLAYER_OFFLINE)
            }));
        state.parties.rows.remove(&88);
        state.send_casual_profile_sync(1);
        assert!(crate::tests::chat_outputs(&mut rx)
            .iter()
            .any(|(id, body)| {
                *id == PROFILE_SYNC
                    && ro3_proto::romsg::DbCasualBattleInfoIncrement::decode(body.as_slice())
                        .is_ok_and(|profile| profile.mmr == Some(1000))
            }));
        state.send_casual_phase_sync(1);
        assert!(crate::tests::chat_outputs(&mut rx).iter().any(|(id, body)| {
            *id == crate::msg_id::DAILY_ACTIVITY_SYNC
                && ro3_proto::romsg::DbDailyActivityInfoIncrement::decode(body.as_slice())
                    .is_ok_and(|sync| {
                        sync.activity_data[&ACTIVITY_ID].value.as_ref().is_some_and(|value| {
                            matches!(value, ro3_proto::romsg::db_daily_activity_info_increment::activity_data_field_increment::Value::All(row)
                                if row.activity_info.as_ref().is_some_and(|info| info.state == "Matching"))
                        })
                    })
        }));
        let mut peer = state.sessions[&1].clone();
        peer.id = 2;
        let peer_role_id = role_id + 1;
        let peer_role = peer.role.as_mut().unwrap();
        peer_role.row.id = peer_role_id;
        peer_role.checkpoint.id = peer_role_id;
        state.sessions.insert(2, peer);
        state.role_owner.insert(peer_role_id, 2);
        state.live_transports.insert(2);
        state.timed_battle.insert(peer_role_id, State::default());
        state.parties.rows.insert(
            89,
            ro3_db::PartyRow {
                team_id: 89,
                revision: 1,
                leader: role_id,
                created: 1,
                target_id: 0,
                min_battle_point: 0,
                description: String::new(),
                area: String::new(),
                play_book_id: 0,
                members: vec![member(role_id, "Hero"), member(peer_role_id, "Peer")],
            },
        );
        state
            .casual_battle_signup(1, &request.encode_to_vec())
            .await
            .unwrap();
        assert_eq!(state.casual_battle.groups[0].members.len(), 2);
        crate::tests::chat_outputs(&mut rx);
        state
            .cancel_casual_signup(
                1,
                &CancelMatchReq {
                    match_entry_id: ACTIVITY_ID,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(
            crate::tests::chat_outputs(&mut rx)
                .iter()
                .filter(|(id, _)| *id == crate::msg_id::DUNGEON_MATCH_CANCEL)
                .count(),
            2,
            "cancel responses go to the canceller and every peer"
        );
        state.parties.rows.remove(&89);
        state
            .casual_battle_signup(1, &request.encode_to_vec())
            .await
            .unwrap();
        assert_eq!(state.casual_battle.groups.len(), 1);
        write(
            &root,
            "TimeLimitConfig",
            serde_json::json!({
                "1":{"_iTimeLimitId":1084,"_iWeekStart":0,"_iWeekEnd":604799,"_strStateName":"Battling"}
            }),
        );
        let data = Arc::new(GameData::load(&root));
        state.world_data = Arc::new(crate::WorldData::new(data));
        state.tick_casual_battle();
        assert!(state.casual_battle.groups.is_empty());
        assert!(crate::tests::chat_outputs(&mut rx)
            .iter()
            .any(|(id, body)| {
                *id == crate::msg_id::DUNGEON_MATCH_CANCEL_NOTIFY
                    && CancelMatchNotify::decode(body.as_slice()).is_ok_and(|notice| {
                        notice.manual_cancel && notice.match_entry_id == ACTIVITY_ID
                    })
            }));
        let _ = cleanup;
    }
}

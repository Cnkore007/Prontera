//! Tavern rooms, chat/voice membership, gifts and durable stay counters.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};

use prost::Message;
use ro3_db::{DbError, EconomyCommit};
use ro3_proto::romsg as msg;

use crate::{LoopState, RoleInWorld};

pub const SYNC: u32 = 5043;
pub const CREATE: u32 = 82481;
pub const ENTER: u32 = 82482;
pub const EXIT: u32 = 82483;
pub const INVITE: u32 = 82484;
pub const INVITE_NOTIFY: u32 = 82485;
pub const INVITE_RESPONSE: u32 = 82486;
pub const APPLY_MIC: u32 = 82487;
pub const DOWN_MIC: u32 = 82488;
pub const TRANSFER: u32 = 82489;
pub const MIC_TYPE: u32 = 82490;
pub const GIFT: u32 = 82491;
pub const HANDLE_APPLY: u32 = 82492;
pub const MIC_ORDER: u32 = 82493;
pub const SET_INFO: u32 = 82494;
pub const FORBID: u32 = 82498;
pub const UNFORBID: u32 = 82499;
pub const KICK: u32 = 82500;
pub const UNKICK: u32 = 82501;
pub const SHUT_UP: u32 = 82504;
pub const UNSHUT_UP: u32 = 82505;
pub const INFO_CHANGE: u32 = 82506;
pub const USER_ENTER: u32 = 82507;
pub const GET: u32 = 82508;
pub const MUTE: u32 = 82514;
const FUNCTION: i64 = 2410;
const ERROR_PARAMETER: i32 = 82;
const ERROR_FEATURE: i32 = 2057;
const ERROR_NOT_FOUND: i32 = 2552;
const ERROR_BLOCKED: i32 = 2553;
const ERROR_NO_PERMISSION: i32 = 2554;
const ERROR_RECIPIENT_LEFT: i32 = 2555;
const ERROR_OFFLINE: i32 = 2563;
const ERROR_ALREADY_IN: i32 = 2571;
const ERROR_FULL: i32 = 2572;
const ERROR_TOO_QUICK: i32 = 2573;
const ERROR_GIFT_SELF: i32 = 2574;
const ERROR_NAME_LONG: i32 = 2576;
const ERROR_NAME_INVALID: i32 = 2577;
const ERROR_NOT_IN_ROOM: i32 = 2578;
const ERROR_BAD_TYPE: i32 = 2579;
const ERROR_BAD_LANGUAGE: i32 = 2580;
const ERROR_SHORT: i32 = 154;
const ERROR_CONFLICT: i32 = 1972;
static NEXT_OPERATION: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Default)]
pub struct Runtime {
    pub rooms: HashMap<i64, Room>,
    pub room_of: HashMap<i64, i64>,
}

#[derive(Clone)]
pub struct Room {
    pub owner: i64,
    pub created: i64,
    pub region: i32,
    pub topic: i32,
    pub language: i32,
    pub name: String,
    pub members: BTreeMap<i64, Member>,
    pub blocked: BTreeMap<i64, i64>,
    pub forbidden: BTreeMap<i64, i64>,
    pub applications: BTreeMap<i64, String>,
    pub speakers: Vec<i64>,
    pub mode: msg::SpeakAuthorityType,
    pub mic_closed: bool,
    pub hot: i32,
    pub last_hot: i32,
    pub last_hot_add: i32,
    pub transfer_ready: i64,
    pub info_ready: i64,
    pub gm_count: i32,
}

#[derive(Clone)]
pub struct Member {
    pub joined: i64,
    pub area: i32,
    pub offline_since_ms: u64,
}

impl Default for Room {
    fn default() -> Self {
        Self {
            owner: 0,
            created: 0,
            region: 1,
            topic: 0,
            language: 0,
            name: String::new(),
            members: BTreeMap::new(),
            blocked: BTreeMap::new(),
            forbidden: BTreeMap::new(),
            applications: BTreeMap::new(),
            speakers: Vec::new(),
            mode: msg::SpeakAuthorityType::Free,
            mic_closed: false,
            hot: 0,
            last_hot: 0,
            last_hot_add: 0,
            transfer_ready: 0,
            info_ready: 0,
            gm_count: 0,
        }
    }
}

#[derive(Clone, Default, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct RoleState {
    pub revision: i64,
    pub popularity: i32,
    pub week_popularity: i32,
    pub week_start: i64,
    pub act_days: i32,
    pub day_start: i64,
    pub today_seconds: i64,
    pub today_complete: bool,
    pub drink_owed: i32,
}

impl Runtime {
    pub fn summary(&self, guid: i64, room: &Room) -> msg::BarRoomSummary {
        msg::BarRoomSummary {
            bar_room_guid: guid,
            bar_room_type: room.topic,
            language_type: room.language,
            bar_room_name: room.name.clone(),
            hot_value: room.hot,
            region_id: room.region,
            member_list: room
                .members
                .iter()
                .map(|(id, member)| msg::MemberInfo {
                    member_id: *id,
                    area_id: i64::from(member.area),
                    join_time: member.joined,
                })
                .collect(),
            bar_room_tags: Vec::new(),
            ..Default::default()
        }
    }

    fn detail(&self, guid: i64, room: &Room, now: i64) -> msg::BarRoomTotalDetail {
        msg::BarRoomTotalDetail {
            bar_room_summary: Some(self.summary(guid, room)),
            black_list: room
                .blocked
                .iter()
                .map(|(id, value)| (*id, *value))
                .collect(),
            forbidden_speaker: room
                .forbidden
                .iter()
                .filter(|(_, until)| **until > now)
                .map(|(id, until)| (*id, *until))
                .collect(),
            apply_users: room
                .applications
                .iter()
                .map(|(id, value)| (*id, value.clone()))
                .collect(),
            cur_speaks: room
                .speakers
                .iter()
                .enumerate()
                .map(|(index, id)| msg::CurSpeakUsers {
                    user_id: *id,
                    mic_order: index as i32 + 1,
                })
                .collect(),
            history_hot: Some(msg::HistoryHotInfo {
                last_hot: room.last_hot,
                last_hot_add: room.last_hot_add,
            }),
            control_mic_type: room.mode as i32,
            is_close_mic: room.mic_closed,
            owner_guid: room.owner,
            create_time: room.created,
            transfer_cd: room.transfer_ready,
            gm_sp_room_count: room.gm_count,
            ..Default::default()
        }
    }

    pub fn may_speak(&self, role: i64, guid: i64, now: i64) -> bool {
        let Some(room) = self.rooms.get(&guid) else {
            return false;
        };
        room.members.contains_key(&role)
            && (room.owner == role
                || (!room.mic_closed
                    && room.forbidden.get(&role).copied().unwrap_or(0) <= now
                    && (room.mode == msg::SpeakAuthorityType::Free
                        || room.speakers.contains(&role))))
    }
}

fn param(data: &ro3_data::GameData, name: &str, default: i64) -> i64 {
    data.table("PublicParamConfig")
        .get(name)
        .and_then(|row| ro3_data::int_value(row.get("_kValue").unwrap_or(row)))
        .unwrap_or(default)
}

pub fn day_start(offset: i64) -> i64 {
    (crate::now_secs() as i64 + offset).div_euclid(86_400) * 86_400 - offset - 5 * 3_600
}

pub fn week_start(offset: i64) -> i64 {
    let day = day_start(offset);
    day - ((day + offset).div_euclid(86_400) + 3).rem_euclid(7) * 86_400
}

pub fn roll(mut state: RoleState, offset: i64) -> RoleState {
    let day = day_start(offset);
    let week = week_start(offset);
    if state.day_start != day {
        state.day_start = day;
        state.today_seconds = 0;
        state.today_complete = false;
    }
    if state.week_start != week {
        state.week_start = week;
        state.week_popularity = 0;
    }
    state
}

pub(crate) fn load(state: &LoopState, role_id: i64) -> RoleState {
    state
        .social_role_states
        .get(&role_id)
        .cloned()
        .map(|saved| RoleState {
            revision: saved.revision,
            ..serde_json::from_slice(&saved.tavern).unwrap_or_default()
        })
        .unwrap_or_default()
}

pub fn wire(state: &RoleState, role_id: i64, runtime: &Runtime) -> msg::DbBarRoomInfo {
    let mut info = msg::DbBarRoomInfo {
        popularity: state.popularity,
        act_days: state.act_days,
        in_bar_room_time: state.today_seconds.clamp(0, i32::MAX as i64) as i32,
        is_to_day_act_complete: state.today_complete,
        week_popularity: state.week_popularity,
        ..Default::default()
    };
    if let Some(guid) = runtime.room_of.get(&role_id) {
        info.bar_room_id = *guid;
        info.begin_bar_room_time = runtime
            .rooms
            .get(guid)
            .and_then(|room| room.members.get(&role_id))
            .map_or(0, |member| member.joined);
    }
    info
}

pub(crate) fn receipt_for(
    role: &RoleInWorld,
    label: &str,
    before: i64,
    after: i64,
) -> EconomyCommit {
    let sequence = NEXT_OPERATION.fetch_add(1, Ordering::Relaxed);
    let source = format!(
        "tavern:{}:{label}:{}:{}",
        role.row.id,
        crate::now_ms(),
        sequence
    );
    EconomyCommit {
        operation_id: source.clone(),
        actor_account: role.row.account.clone(),
        actor_role: role.row.id,
        command_kind: format!("tavern/{label}"),
        request_fingerprint: String::new(),
        source_key: source.clone(),
        intent_hash: String::new(),
        intent_payload: Vec::new(),
        outcome: Vec::new(),
        child_receipts: Vec::new(),
        before_revisions: before.to_string(),
        after_revisions: after.to_string(),
        leg_count: 1,
        effective_utc_ms: crate::now_ms() as i64,
    }
}

fn receipt(role: &RoleInWorld, label: &str, before: i64, after: i64) -> EconomyCommit {
    receipt_for(role, label, before, after)
}

async fn commit(
    state: &mut LoopState,
    role_id: i64,
    before: RoleState,
    mut next: RoleState,
    label: &str,
) -> Result<RoleState, DbError> {
    next.revision = before.revision + 1;
    let actor = state.sessions.values().find_map(|session| {
        session
            .role
            .as_ref()
            .filter(|role| role.row.id == role_id)
            .cloned()
    });
    let receipt = actor
        .as_ref()
        .map(|role| receipt(role, label, before.revision, next.revision));
    let encoded = serde_json::to_vec(&next)
        .map_err(|error| DbError::Commit(format!("encode tavern state: {error}")))?;
    state
        .social_store
        .commit_tavern(ro3_db::social_growth::TavernCommit {
            role_id,
            expected_revision: before.revision,
            state: encoded.clone(),
            costs: Vec::new(),
            grants: Vec::new(),
            stackable_grants: Vec::new(),
            grant_items: Vec::new(),
            reward_items: Default::default(),
            stack_limit: 99,
            receipt,
        })
        .await?;
    let previous = state
        .social_role_states
        .get(&role_id)
        .cloned()
        .unwrap_or_default();
    state.social_role_states.insert(
        role_id,
        ro3_db::social_growth::SocialRoleState {
            revision: next.revision,
            tavern: encoded,
            adventure_group: previous.adventure_group,
        },
    );
    Ok(next)
}

fn error(state: &LoopState, session: u64, msg_id: u32, code: i32) {
    let _ = match msg_id {
        CREATE => state.send_game(
            session,
            msg_id,
            &msg::CreateBarRoomResp {
                result: code,
                ..Default::default()
            },
        ),
        ENTER => state.send_game(
            session,
            msg_id,
            &msg::EnterBarRoomResp {
                result: code,
                ..Default::default()
            },
        ),
        EXIT => state.send_game(session, msg_id, &msg::ExitBarRoomResp { result: code }),
        GET => state.send_game(
            session,
            msg_id,
            &msg::BarRoomGetResp {
                result: code,
                ..Default::default()
            },
        ),
        INVITE => state.send_game(
            session,
            msg_id,
            &msg::InviteEnterBarRoomResp {
                result: code,
                ..Default::default()
            },
        ),
        INVITE_RESPONSE => state.send_game(
            session,
            msg_id,
            &msg::ResponseInviteEnterBarRoomResp {
                result: code,
                ..Default::default()
            },
        ),
        SET_INFO => state.send_game(session, msg_id, &msg::SetBarRoomInfoResp { result: code }),
        APPLY_MIC => state.send_game(session, msg_id, &msg::ApplyOpenMicResp { result: code }),
        HANDLE_APPLY => state.send_game(
            session,
            msg_id,
            &msg::OwnerHandleOpenMicResp {
                result: code,
                ..Default::default()
            },
        ),
        DOWN_MIC => state.send_game(session, msg_id, &msg::DownMicResp { result: code }),
        MIC_ORDER => state.send_game(session, msg_id, &msg::SetMicOrderResp { result: code }),
        MIC_TYPE => state.send_game(
            session,
            msg_id,
            &msg::ModifyControlMicTypeResp {
                result: code,
                ..Default::default()
            },
        ),
        GIFT => state.send_game(
            session,
            msg_id,
            &msg::PresentGiftResp {
                result: code,
                ..Default::default()
            },
        ),
        TRANSFER => state.send_game(session, msg_id, &msg::TransferOwnerResp { result: code }),
        FORBID => state.send_game(session, msg_id, &msg::ForbiddenUserResp { result: code }),
        UNFORBID => state.send_game(
            session,
            msg_id,
            &msg::CanecelForbiddenUserResp { result: code },
        ),
        KICK => state.send_game(session, msg_id, &msg::KickUserResp { result: code }),
        UNKICK => state.send_game(session, msg_id, &msg::CancelKickUserResp { result: code }),
        SHUT_UP => state.send_game(session, msg_id, &msg::ShutUpAllResp { result: code }),
        UNSHUT_UP => state.send_game(session, msg_id, &msg::CancelShutUpAllResp { result: code }),
        MUTE => state.send_game(
            session,
            msg_id,
            &msg::MuteBarRoomPlayerResp {
                result: code,
                ..Default::default()
            },
        ),
        _ => false,
    };
}

pub(crate) fn sync(state: &LoopState, session: u64) {
    let Some(role) = state
        .sessions
        .get(&session)
        .and_then(|session| session.role.as_ref())
    else {
        return;
    };
    let personal = load(state, role.row.id);
    state.send_game(session, SYNC, &wire(&personal, role.row.id, &state.tavern));
}

fn members(state: &LoopState, guid: i64) -> Vec<u64> {
    let Some(room) = state.tavern.rooms.get(&guid) else {
        return Vec::new();
    };
    state
        .sessions
        .iter()
        .filter_map(|(id, session)| {
            session
                .role
                .as_ref()
                .filter(|role| room.members.contains_key(&role.row.id))
                .map(|_| *id)
        })
        .collect()
}

fn push_change(state: &LoopState, guid: i64, except: Option<u64>) {
    let change = msg::BarRoomInfoUpdateNotify {
        bar_room_guid: guid,
    };
    for session in members(state, guid) {
        if Some(session) != except {
            state.send_game(session, INFO_CHANGE, &change);
        }
    }
}

fn room_channel(guid: i64) -> String {
    format!("10_{guid}")
}

pub fn is_room_channel(group: &str) -> Option<i64> {
    let rest = group
        .strip_prefix("10_")
        .or_else(|| group.strip_prefix("@TGS#_10_"))?;
    let guid = rest.parse::<i64>().ok()?;
    (guid > 0).then_some(guid)
}

pub(crate) fn room_chat_allowed(state: &LoopState, session: u64, group: &str) -> bool {
    is_room_channel(group).is_some_and(|guid| {
        state
            .sessions
            .get(&session)
            .and_then(|session| session.role.as_ref())
            .is_some_and(|role| state.tavern.room_of.get(&role.row.id) == Some(&guid))
    })
}

fn leave_chat(state: &mut LoopState, session: u64, guid: i64) {
    state.chat.leave(session, &room_channel(guid));
    state.chat.leave(session, &format!("@TGS#_10_{guid}"));
}

async fn leave(state: &mut LoopState, session: u64, reason: &str) {
    let Some(role_id) = state
        .sessions
        .get(&session)
        .and_then(|session| session.role.as_ref())
        .map(|role| role.row.id)
    else {
        return;
    };
    let Some(guid) = state.tavern.room_of.remove(&role_id) else {
        return;
    };
    let closed = {
        let Some(room) = state.tavern.rooms.get_mut(&guid) else {
            return;
        };
        room.members.remove(&role_id);
        room.speakers.retain(|id| *id != role_id);
        room.applications.remove(&role_id);
        let closed = room.members.is_empty();
        if !closed && room.owner == role_id {
            room.owner = room
                .speakers
                .iter()
                .copied()
                .find(|id| room.members.contains_key(id))
                .or_else(|| room.members.keys().next().copied())
                .unwrap_or(0);
        }
        closed
    };
    leave_chat(state, session, guid);
    if closed {
        state.tavern.rooms.remove(&guid);
    } else {
        push_change(state, guid, None);
    }
    let _ = reason;
    sync(state, session);
}

fn info_valid(data: &ro3_data::GameData, name: &str, topic: i32, language: i32) -> i32 {
    if name.trim().is_empty() || name.chars().any(char::is_control) {
        return ERROR_NAME_INVALID;
    }
    if name.chars().count() as i64 > param(data, "BarRoomNameLen", 18) {
        return ERROR_NAME_LONG;
    }
    let Some(row) = data.row("BarroomTypeConfig", i64::from(topic)) else {
        return ERROR_BAD_TYPE;
    };
    if ro3_data::int(row, "_iType") != 0 {
        return ERROR_BAD_TYPE;
    }
    let Some(row) = data.row("BarroomTypeConfig", i64::from(language)) else {
        return ERROR_BAD_LANGUAGE;
    };
    if ro3_data::int(row, "_iType") != 1 {
        return ERROR_BAD_LANGUAGE;
    }
    0
}

pub(crate) async fn request(state: &mut LoopState, session: u64, msg_id: u32, body: &[u8]) {
    let Some(role) = state
        .sessions
        .get(&session)
        .and_then(|session| session.role.as_ref())
        .cloned()
    else {
        return;
    };
    let open = state.role_function_open(&role, FUNCTION);
    if !open {
        error(state, session, msg_id, ERROR_FEATURE);
        return;
    }
    match msg_id {
        CREATE => create(state, session, body).await,
        ENTER => enter(state, session, body, false).await,
        EXIT => {
            let Ok(req) = msg::ExitBarRoomReq::decode(body) else {
                error(state, session, msg_id, ERROR_PARAMETER);
                return;
            };
            let code = if state.tavern.room_of.get(&role.row.id) == Some(&req.bar_room_guid) {
                0
            } else {
                ERROR_NOT_IN_ROOM
            };
            state.send_game(session, msg_id, &msg::ExitBarRoomResp { result: code });
            if code == 0 {
                leave(state, session, "exit").await;
            }
        }
        GET => {
            let detail = state
                .tavern
                .room_of
                .get(&role.row.id)
                .copied()
                .and_then(|guid| {
                    state
                        .tavern
                        .rooms
                        .get(&guid)
                        .map(|room| state.tavern.detail(guid, room, crate::now_secs() as i64))
                });
            let code = if detail.is_some() {
                0
            } else {
                ERROR_NOT_IN_ROOM
            };
            state.send_game(
                session,
                msg_id,
                &msg::BarRoomGetResp {
                    result: code,
                    info: detail,
                },
            );
        }
        SET_INFO => set_info(state, session, body).await,
        INVITE => invite(state, session, body).await,
        INVITE_RESPONSE => {
            if let Ok(req) = msg::ResponseInviteEnterBarRoomReq::decode(body) {
                if req.is_accept {
                    enter(
                        state,
                        session,
                        &msg::EnterBarRoomReq {
                            bar_room_guid: req.bar_room_guid,
                            area_id: role.row.area as i64,
                        }
                        .encode_to_vec(),
                        true,
                    )
                    .await;
                } else {
                    state.send_game(
                        session,
                        msg_id,
                        &msg::ResponseInviteEnterBarRoomResp {
                            result: 0,
                            bar_room_guid: req.bar_room_guid,
                            inviter_guid: role.row.id,
                            is_accept: false,
                            ..Default::default()
                        },
                    );
                }
            }
        }
        GIFT => gift(state, session, body).await,
        APPLY_MIC => apply_mic(state, session, body).await,
        HANDLE_APPLY => handle_apply(state, session, body).await,
        DOWN_MIC => down_mic(state, session, body).await,
        MIC_ORDER => mic_order(state, session, body).await,
        MIC_TYPE => mic_type(state, session, body).await,
        TRANSFER => transfer(state, session, body).await,
        FORBID => forbid(state, session, body, true).await,
        UNFORBID => forbid(state, session, body, false).await,
        KICK => kick(state, session, body, false).await,
        UNKICK => kick(state, session, body, true).await,
        SHUT_UP | UNSHUT_UP => close_mics(state, session, body, msg_id == SHUT_UP).await,
        MUTE => mute(state, session, body).await,
        _ => {}
    }
}

async fn create(state: &mut LoopState, session: u64, body: &[u8]) {
    let Ok(req) = msg::CreateBarRoomReq::decode(body) else {
        error(state, session, CREATE, ERROR_PARAMETER);
        return;
    };
    let Some(role) = state
        .sessions
        .get(&session)
        .and_then(|session| session.role.as_ref())
        .cloned()
    else {
        return;
    };
    let code = info_valid(
        state.world_data.data(),
        req.bar_room_name.trim(),
        req.bar_room_type,
        req.language_type,
    );
    if code != 0 {
        state.send_game(
            session,
            CREATE,
            &msg::CreateBarRoomResp {
                result: code,
                ..Default::default()
            },
        );
        return;
    }
    if state.tavern.room_of.contains_key(&role.row.id) {
        leave(state, session, "create").await;
    }
    let guid = state
        .tavern
        .rooms
        .keys()
        .copied()
        .max()
        .unwrap_or(9_000_000_000)
        .saturating_add(1);
    let now = crate::now_secs() as i64;
    let room = Room {
        owner: role.row.id,
        created: now,
        region: role.row.area,
        topic: req.bar_room_type,
        language: req.language_type,
        name: req.bar_room_name.trim().into(),
        members: BTreeMap::from([(
            role.row.id,
            Member {
                joined: now,
                area: role.row.area,
                offline_since_ms: 0,
            },
        )]),
        ..Default::default()
    };
    let detail = state.tavern.detail(guid, &room, now);
    state.tavern.rooms.insert(guid, room);
    state.tavern.room_of.insert(role.row.id, guid);
    state.chat.join(session, &room_channel(guid));
    state.chat.join(session, &format!("@TGS#_10_{guid}"));
    state.send_game(
        session,
        CREATE,
        &msg::CreateBarRoomResp {
            result: 0,
            info: Some(detail),
        },
    );
    sync(state, session);
}

async fn enter(state: &mut LoopState, session: u64, body: &[u8], invitation: bool) {
    let Ok(req) = msg::EnterBarRoomReq::decode(body) else {
        error(
            state,
            session,
            if invitation { INVITE_RESPONSE } else { ENTER },
            ERROR_PARAMETER,
        );
        return;
    };
    let Some(role) = state
        .sessions
        .get(&session)
        .and_then(|session| session.role.as_ref())
        .cloned()
    else {
        return;
    };
    let now = crate::now_secs() as i64;
    let code = match state.tavern.rooms.get(&req.bar_room_guid) {
        None => ERROR_NOT_FOUND,
        Some(room) if room.members.contains_key(&role.row.id) => ERROR_ALREADY_IN,
        Some(room) if room.blocked.contains_key(&role.row.id) => ERROR_BLOCKED,
        Some(room)
            if room.members.len() as i64
                >= param(state.world_data.data(), "BarroomPersonNum", 1000) =>
        {
            ERROR_FULL
        }
        _ => 0,
    };
    if code != 0 {
        if invitation {
            state.send_game(
                session,
                INVITE_RESPONSE,
                &msg::ResponseInviteEnterBarRoomResp {
                    result: code,
                    bar_room_guid: req.bar_room_guid,
                    inviter_guid: role.row.id,
                    is_accept: true,
                    ..Default::default()
                },
            );
        } else {
            state.send_game(
                session,
                ENTER,
                &msg::EnterBarRoomResp {
                    result: code,
                    ..Default::default()
                },
            );
        }
        return;
    }
    if state.tavern.room_of.contains_key(&role.row.id) {
        leave(state, session, "switch").await;
    }
    let Some(room) = state.tavern.rooms.get_mut(&req.bar_room_guid) else {
        return;
    };
    room.members.insert(
        role.row.id,
        Member {
            joined: now,
            area: role.row.area,
            offline_since_ms: 0,
        },
    );
    let detail = Runtime::default().detail(req.bar_room_guid, room, now);
    state.tavern.room_of.insert(role.row.id, req.bar_room_guid);
    state.chat.join(session, &room_channel(req.bar_room_guid));
    state
        .chat
        .join(session, &format!("@TGS#_10_{}", req.bar_room_guid));
    if invitation {
        state.send_game(
            session,
            INVITE_RESPONSE,
            &msg::ResponseInviteEnterBarRoomResp {
                result: 0,
                bar_room_guid: req.bar_room_guid,
                inviter_guid: role.row.id,
                is_accept: true,
                info: Some(detail),
                ..Default::default()
            },
        );
    } else {
        state.send_game(
            session,
            ENTER,
            &msg::EnterBarRoomResp {
                result: 0,
                info: Some(detail),
            },
        );
    }
    sync(state, session);
    let notice = msg::BarRoomUserEnterNotify {
        user_id: role.row.id,
        ..Default::default()
    };
    for member in members(state, req.bar_room_guid) {
        if member != session {
            state.send_game(member, USER_ENTER, &notice);
        }
    }
}

async fn set_info(state: &mut LoopState, session: u64, body: &[u8]) {
    let Ok(req) = msg::SetBarRoomInfoReq::decode(body) else {
        error(state, session, SET_INFO, ERROR_PARAMETER);
        return;
    };
    let Some(role_id) = state
        .sessions
        .get(&session)
        .and_then(|session| session.role.as_ref())
        .map(|role| role.row.id)
    else {
        return;
    };
    let Some(guid) = state.tavern.room_of.get(&role_id).copied() else {
        error(state, session, SET_INFO, ERROR_NOT_IN_ROOM);
        return;
    };
    let code = if guid != req.bar_room_guid {
        ERROR_NOT_IN_ROOM
    } else {
        info_valid(
            state.world_data.data(),
            req.bar_room_name.trim(),
            req.bar_room_type,
            req.language_type,
        )
    };
    let code = if code == 0
        && state
            .tavern
            .rooms
            .get(&guid)
            .is_some_and(|room| room.owner != role_id)
    {
        ERROR_NO_PERMISSION
    } else {
        code
    };
    if code != 0 {
        state.send_game(session, SET_INFO, &msg::SetBarRoomInfoResp { result: code });
        return;
    }
    let now = crate::now_secs() as i64;
    let Some(room) = state.tavern.rooms.get_mut(&guid) else {
        return;
    };
    if room.info_ready > now {
        state.send_game(
            session,
            SET_INFO,
            &msg::SetBarRoomInfoResp {
                result: ERROR_TOO_QUICK,
            },
        );
        return;
    }
    room.name = req.bar_room_name.trim().into();
    room.topic = req.bar_room_type;
    room.language = req.language_type;
    room.info_ready = now + param(state.world_data.data(), "BarroomSetInfoCd", 5);
    state.send_game(session, SET_INFO, &msg::SetBarRoomInfoResp { result: 0 });
    push_change(state, guid, Some(session));
}

async fn invite(state: &mut LoopState, session: u64, body: &[u8]) {
    let Ok(req) = msg::InviteEnterBarRoomReq::decode(body) else {
        error(state, session, INVITE, ERROR_PARAMETER);
        return;
    };
    let Some(role) = state
        .sessions
        .get(&session)
        .and_then(|session| session.role.as_ref())
        .cloned()
    else {
        return;
    };
    if state.tavern.room_of.get(&role.row.id) != Some(&req.bar_room_guid) {
        state.send_game(
            session,
            INVITE,
            &msg::InviteEnterBarRoomResp {
                result: ERROR_NOT_IN_ROOM,
                bar_room_guid: req.bar_room_guid,
                ..Default::default()
            },
        );
        return;
    }
    let mut targets = Vec::new();
    for target in req.target_guid_list.into_iter().take(50) {
        if let Some((id, _)) = state.sessions.iter().find(|(_, other)| {
            other
                .role
                .as_ref()
                .is_some_and(|other| other.row.id == target)
        }) {
            targets.push(*id);
        }
    }
    state.send_game(
        session,
        INVITE,
        &msg::InviteEnterBarRoomResp {
            result: 0,
            bar_room_guid: req.bar_room_guid,
            target_guid_list: targets
                .iter()
                .filter_map(|id| {
                    state
                        .sessions
                        .get(id)
                        .and_then(|session| session.role.as_ref())
                        .map(|role| role.row.id)
                })
                .collect(),
        },
    );
    let notice = msg::InviteEnterBarRoomNotify {
        bar_room_guid: req.bar_room_guid,
        inviter_guid: role.row.id,
        room_name: req.room_name,
        inviter_name: role.row.name.clone(),
        inviter_job: role.row.career,
        inviter_level: role.row.level,
        ..Default::default()
    };
    for target in targets {
        state.send_game(target, INVITE_NOTIFY, &notice);
    }
}

fn gift_values(data: &ro3_data::GameData, item: i32) -> (i64, i64) {
    let mut heat = 0i64;
    let mut star = 0i64;
    if let Some(effects) = data
        .row("ItemConfig", i64::from(item))
        .and_then(|row| row.get("_kUseEffect"))
        .and_then(|value| value.as_array())
    {
        for effect in effects {
            let Some(effect) = effect.as_array() else {
                continue;
            };
            let (Some(id), Some(value)) = (
                effect.first().and_then(ro3_data::int_value),
                effect.get(1).and_then(ro3_data::int_value),
            ) else {
                continue;
            };
            if id == 110 {
                heat = heat.saturating_add(value);
            }
            if id == 111 {
                star = star.saturating_add(value);
            }
        }
    }
    (heat, star)
}

async fn gift(state: &mut LoopState, session: u64, body: &[u8]) {
    let Ok(req) = msg::PresentGiftReq::decode(body) else {
        error(state, session, GIFT, ERROR_PARAMETER);
        return;
    };
    let Some(role) = state
        .sessions
        .get(&session)
        .and_then(|session| session.role.as_ref())
        .cloned()
    else {
        return;
    };
    let guid = state.tavern.room_of.get(&role.row.id).copied().unwrap_or(0);
    let (heat, star) = gift_values(state.world_data.data(), req.gift_id);
    let code = if guid == 0 || guid != req.bar_room_guid {
        ERROR_NOT_IN_ROOM
    } else if (heat == 0 && star == 0) || req.gift_num <= 0 || req.gift_num > 999 {
        ERROR_PARAMETER
    } else if req.target_guid == role.row.id {
        ERROR_GIFT_SELF
    } else if !state
        .tavern
        .rooms
        .get(&guid)
        .is_some_and(|room| room.members.contains_key(&req.target_guid))
    {
        ERROR_RECIPIENT_LEFT
    } else if !state.sessions.values().any(|session| {
        session
            .role
            .as_ref()
            .is_some_and(|role| role.row.id == req.target_guid)
    }) {
        ERROR_OFFLINE
    } else {
        0
    };
    if code != 0 {
        state.send_game(
            session,
            GIFT,
            &msg::PresentGiftResp {
                result: code,
                ..Default::default()
            },
        );
        return;
    }
    let sender = load(state, role.row.id);
    let receiver = load(state, req.target_guid);
    let mut next_sender = sender.clone();
    let mut next_receiver = roll(receiver.clone(), state.config.utc_offset_seconds);
    next_receiver.popularity = next_receiver
        .popularity
        .saturating_add((star * i64::from(req.gift_num)).min(i32::MAX as i64) as i32);
    next_receiver.week_popularity = next_receiver
        .week_popularity
        .saturating_add((star * i64::from(req.gift_num)).min(i32::MAX as i64) as i32);
    let hot_add = (heat * i64::from(req.gift_num)).min(i32::MAX as i64) as i32;
    let sender_state = match serde_json::to_vec(&next_sender) {
        Ok(bytes) => bytes,
        Err(error) => {
            tracing::warn!(role = role.row.id, %error, "failed to encode tavern sender state");
            state.send_game(
                session,
                GIFT,
                &msg::PresentGiftResp {
                    result: ERROR_CONFLICT,
                    ..Default::default()
                },
            );
            return;
        }
    };
    let receiver_state = match serde_json::to_vec(&next_receiver) {
        Ok(bytes) => bytes,
        Err(error) => {
            tracing::warn!(
                target = req.target_guid,
                %error,
                "failed to encode tavern receiver state"
            );
            state.send_game(
                session,
                GIFT,
                &msg::PresentGiftResp {
                    result: ERROR_CONFLICT,
                    ..Default::default()
                },
            );
            return;
        }
    };
    let result = state
        .social_store
        .commit_tavern_gift(ro3_db::social_growth::TavernGiftCommit {
            sender: role.row.id,
            sender_revision: sender.revision,
            sender_state,
            receiver: req.target_guid,
            receiver_revision: receiver.revision,
            receiver_state,
            cost: (req.gift_id, i64::from(req.gift_num)),
            receipt: receipt(&role, "gift", sender.revision, next_receiver.revision + 1),
        })
        .await;
    if let Err(error) = result {
        tracing::warn!(role = role.row.id, target = req.target_guid, %error, "tavern gift commit failed");
        let code = if matches!(error, DbError::EconomyConflict(_)) {
            ERROR_CONFLICT
        } else {
            ERROR_SHORT
        };
        state.send_game(
            session,
            GIFT,
            &msg::PresentGiftResp {
                result: code,
                ..Default::default()
            },
        );
        return;
    }
    next_sender.revision = sender.revision + 1;
    next_receiver.revision = receiver.revision + 1;
    let sender_saved = state
        .social_role_states
        .get(&role.row.id)
        .cloned()
        .unwrap_or_default();
    let sender_tavern = match serde_json::to_vec(&next_sender) {
        Ok(bytes) => bytes,
        Err(error) => {
            tracing::warn!(
                role = role.row.id,
                %error,
                "failed to encode committed tavern sender state"
            );
            sender_saved.tavern.clone()
        }
    };
    state.social_role_states.insert(
        role.row.id,
        ro3_db::social_growth::SocialRoleState {
            revision: next_sender.revision,
            tavern: sender_tavern,
            adventure_group: sender_saved.adventure_group,
        },
    );
    let receiver_saved = state
        .social_role_states
        .get(&req.target_guid)
        .cloned()
        .unwrap_or_default();
    let receiver_tavern = match serde_json::to_vec(&next_receiver) {
        Ok(bytes) => bytes,
        Err(error) => {
            tracing::warn!(
                target = req.target_guid,
                %error,
                "failed to encode committed tavern receiver state"
            );
            receiver_saved.tavern.clone()
        }
    };
    state.social_role_states.insert(
        req.target_guid,
        ro3_db::social_growth::SocialRoleState {
            revision: next_receiver.revision,
            tavern: receiver_tavern,
            adventure_group: receiver_saved.adventure_group,
        },
    );
    if let Some(room) = state.tavern.rooms.get_mut(&guid) {
        room.hot = room.hot.saturating_add(hot_add);
    }
    state.send_game(
        session,
        GIFT,
        &msg::PresentGiftResp {
            result: 0,
            item_id: req.gift_id,
            item_num: req.gift_num,
            gifter_user: role.row.name.clone(),
            receive_user: req.target_guid,
            user_bar_room_hot: (star * i64::from(req.gift_num)).min(i32::MAX as i64) as i32,
            hot_add,
        },
    );
    push_change(state, guid, Some(session));
    for (id, live) in state.sessions.iter() {
        if let Some(live_role) = live.role.as_ref() {
            if live_role.row.id == role.row.id || live_role.row.id == req.target_guid {
                let personal = if live_role.row.id == role.row.id {
                    next_sender.clone()
                } else {
                    next_receiver.clone()
                };
                let info = wire(&personal, live_role.row.id, &state.tavern);
                state.send_game(*id, SYNC, &info);
            }
        }
    }
}

async fn apply_mic(state: &mut LoopState, session: u64, body: &[u8]) {
    let Ok(req) = msg::ApplyOpenMicReq::decode(body) else {
        error(state, session, APPLY_MIC, ERROR_PARAMETER);
        return;
    };
    let Some(role_id) = state
        .sessions
        .get(&session)
        .and_then(|session| session.role.as_ref())
        .map(|role| role.row.id)
    else {
        return;
    };
    let Some(guid) = state.tavern.room_of.get(&role_id).copied() else {
        error(state, session, APPLY_MIC, ERROR_NOT_IN_ROOM);
        return;
    };
    let code = if guid != req.bar_room_guid || req.reason.chars().count() > 50 {
        ERROR_PARAMETER
    } else if state
        .tavern
        .rooms
        .get(&guid)
        .is_some_and(|room| room.mode == msg::SpeakAuthorityType::Free)
    {
        0
    } else {
        ERROR_PARAMETER
    };
    if code == 0 {
        if let Some(room) = state.tavern.rooms.get_mut(&guid) {
            room.applications.insert(role_id, req.reason);
        }
        push_change(state, guid, None);
    }
    state.send_game(session, APPLY_MIC, &msg::ApplyOpenMicResp { result: code });
}

async fn handle_apply(state: &mut LoopState, session: u64, body: &[u8]) {
    let Ok(req) = msg::OwnerHandleOpenMicReq::decode(body) else {
        error(state, session, HANDLE_APPLY, ERROR_PARAMETER);
        return;
    };
    let Some(role_id) = state
        .sessions
        .get(&session)
        .and_then(|session| session.role.as_ref())
        .map(|role| role.row.id)
    else {
        return;
    };
    let Some(guid) = state.tavern.room_of.get(&role_id).copied() else {
        error(state, session, HANDLE_APPLY, ERROR_NOT_IN_ROOM);
        return;
    };
    let Some(room) = state.tavern.rooms.get_mut(&guid) else {
        return;
    };
    let code = if room.owner != role_id || guid != req.bar_room_guid {
        ERROR_NO_PERMISSION
    } else if !room.applications.contains_key(&req.applyer_id) {
        2569
    } else {
        0
    };
    if code == 0 {
        room.applications.remove(&req.applyer_id);
        if req.is_agree {
            room.speakers.push(req.applyer_id);
        }
    }
    state.send_game(
        session,
        HANDLE_APPLY,
        &msg::OwnerHandleOpenMicResp {
            result: code,
            is_agree: req.is_agree,
        },
    );
    if code == 0 {
        push_change(state, guid, None);
    }
}

async fn down_mic(state: &mut LoopState, session: u64, body: &[u8]) {
    let Ok(req) = msg::DownMicReq::decode(body) else {
        error(state, session, DOWN_MIC, ERROR_PARAMETER);
        return;
    };
    let Some(role_id) = state
        .sessions
        .get(&session)
        .and_then(|session| session.role.as_ref())
        .map(|role| role.row.id)
    else {
        return;
    };
    let code = if state.tavern.room_of.get(&role_id) != Some(&req.bar_room_guid) {
        ERROR_NOT_IN_ROOM
    } else if state
        .tavern
        .rooms
        .get(&req.bar_room_guid)
        .is_some_and(|room| room.owner == role_id)
    {
        2561
    } else {
        0
    };
    if code == 0 {
        if let Some(room) = state.tavern.rooms.get_mut(&req.bar_room_guid) {
            room.speakers.retain(|id| *id != role_id);
        }
    }
    state.send_game(session, DOWN_MIC, &msg::DownMicResp { result: code });
}

async fn mic_order(state: &mut LoopState, session: u64, body: &[u8]) {
    let Ok(req) = msg::SetMicOrderReq::decode(body) else {
        error(state, session, MIC_ORDER, ERROR_PARAMETER);
        return;
    };
    let Some(role_id) = state
        .sessions
        .get(&session)
        .and_then(|session| session.role.as_ref())
        .map(|role| role.row.id)
    else {
        return;
    };
    let Some(room) = state.tavern.rooms.get_mut(&req.bar_room_guid) else {
        error(state, session, MIC_ORDER, ERROR_NOT_FOUND);
        return;
    };
    let code = if room.owner != role_id {
        ERROR_NO_PERMISSION
    } else if req.speak_users.len() as i64 > param(state.world_data.data(), "BarroomSpeakNum", 10)
        || req
            .speak_users
            .iter()
            .any(|speaker| !room.members.contains_key(&speaker.user_id))
    {
        ERROR_PARAMETER
    } else {
        0
    };
    if code == 0 {
        room.speakers = req
            .speak_users
            .iter()
            .map(|speaker| speaker.user_id)
            .collect();
    }
    state.send_game(session, MIC_ORDER, &msg::SetMicOrderResp { result: code });
    if code == 0 {
        push_change(state, req.bar_room_guid, None);
    }
}

async fn mic_type(state: &mut LoopState, session: u64, body: &[u8]) {
    let Ok(req) = msg::ModifyControlMicTypeReq::decode(body) else {
        error(state, session, MIC_TYPE, ERROR_PARAMETER);
        return;
    };
    let Some(role_id) = state
        .sessions
        .get(&session)
        .and_then(|session| session.role.as_ref())
        .map(|role| role.row.id)
    else {
        return;
    };
    let Some(room) = state.tavern.rooms.get_mut(&req.bar_room_guid) else {
        error(state, session, MIC_TYPE, ERROR_NOT_FOUND);
        return;
    };
    let code = if room.owner != role_id {
        ERROR_NO_PERMISSION
    } else if !(0..=2).contains(&req.control_mic_type) {
        ERROR_PARAMETER
    } else {
        0
    };
    if code == 0 {
        room.mode = if req.control_mic_type == 0 {
            msg::SpeakAuthorityType::Free
        } else if req.control_mic_type == 1 {
            msg::SpeakAuthorityType::Manual
        } else {
            msg::SpeakAuthorityType::Order
        };
    }
    state.send_game(
        session,
        MIC_TYPE,
        &msg::ModifyControlMicTypeResp {
            result: code,
            ..Default::default()
        },
    );
    if code == 0 {
        push_change(state, req.bar_room_guid, None);
    }
}

async fn transfer(state: &mut LoopState, session: u64, body: &[u8]) {
    let Ok(req) = msg::TransferOwnerReq::decode(body) else {
        error(state, session, TRANSFER, ERROR_PARAMETER);
        return;
    };
    let Some(role_id) = state
        .sessions
        .get(&session)
        .and_then(|session| session.role.as_ref())
        .map(|role| role.row.id)
    else {
        return;
    };
    let Some(room) = state.tavern.rooms.get_mut(&req.bar_room_guid) else {
        error(state, session, TRANSFER, ERROR_NOT_FOUND);
        return;
    };
    let now = crate::now_secs() as i64;
    let code = if room.owner != role_id {
        ERROR_NO_PERMISSION
    } else if room.transfer_ready > now {
        2575
    } else if !room.members.contains_key(&req.target_guid) {
        ERROR_RECIPIENT_LEFT
    } else {
        0
    };
    if code == 0 {
        room.owner = req.target_guid;
        room.transfer_ready = now + param(state.world_data.data(), "BarroomTransferCd", 30);
    }
    state.send_game(session, TRANSFER, &msg::TransferOwnerResp { result: code });
    if code == 0 {
        push_change(state, req.bar_room_guid, None);
    }
}

async fn forbid(state: &mut LoopState, session: u64, body: &[u8], forbidden: bool) {
    let Ok(req) = msg::ForbiddenUserReq::decode(body) else {
        error(
            state,
            session,
            if forbidden { FORBID } else { UNFORBID },
            ERROR_PARAMETER,
        );
        return;
    };
    let Some(role_id) = state
        .sessions
        .get(&session)
        .and_then(|session| session.role.as_ref())
        .map(|role| role.row.id)
    else {
        return;
    };
    let Some(room) = state.tavern.rooms.get_mut(&req.bar_room_guid) else {
        error(
            state,
            session,
            if forbidden { FORBID } else { UNFORBID },
            ERROR_NOT_FOUND,
        );
        return;
    };
    let code = if room.owner != role_id {
        ERROR_NO_PERMISSION
    } else {
        0
    };
    if code == 0 {
        if forbidden {
            room.forbidden.insert(
                req.target_guid,
                crate::now_secs() as i64
                    + param(state.world_data.data(), "BarroomForbiddentime", 86_400),
            );
        } else {
            room.forbidden.remove(&req.target_guid);
        }
    }
    state.send_game(
        session,
        if forbidden { FORBID } else { UNFORBID },
        &msg::ForbiddenUserResp { result: code },
    );
    if code == 0 {
        push_change(state, req.bar_room_guid, None);
    }
}

async fn kick(state: &mut LoopState, session: u64, body: &[u8], unblock: bool) {
    let Ok(req) = msg::CancelKickUserReq::decode(body) else {
        error(
            state,
            session,
            if unblock { UNKICK } else { KICK },
            ERROR_PARAMETER,
        );
        return;
    };
    let Some(role_id) = state
        .sessions
        .get(&session)
        .and_then(|session| session.role.as_ref())
        .map(|role| role.row.id)
    else {
        return;
    };
    let Some(room) = state.tavern.rooms.get_mut(&req.bar_room_guid) else {
        error(
            state,
            session,
            if unblock { UNKICK } else { KICK },
            ERROR_NOT_FOUND,
        );
        return;
    };
    let code = if room.owner != role_id {
        ERROR_NO_PERMISSION
    } else {
        0
    };
    if code == 0 {
        if unblock {
            room.blocked.remove(&req.target_guid);
        } else {
            room.blocked
                .insert(req.target_guid, crate::now_secs() as i64);
            room.members.remove(&req.target_guid);
            room.speakers.retain(|id| *id != req.target_guid);
            state.tavern.room_of.remove(&req.target_guid);
        }
    }
    state.send_game(
        session,
        if unblock { UNKICK } else { KICK },
        &msg::CancelKickUserResp { result: code },
    );
    if code == 0 {
        push_change(state, req.bar_room_guid, None);
    }
}

async fn close_mics(state: &mut LoopState, session: u64, body: &[u8], close: bool) {
    let Ok(req) = msg::ShutUpAllReq::decode(body) else {
        error(
            state,
            session,
            if close { SHUT_UP } else { UNSHUT_UP },
            ERROR_PARAMETER,
        );
        return;
    };
    let Some(role_id) = state
        .sessions
        .get(&session)
        .and_then(|session| session.role.as_ref())
        .map(|role| role.row.id)
    else {
        return;
    };
    let Some(room) = state.tavern.rooms.get_mut(&req.bar_room_guid) else {
        error(
            state,
            session,
            if close { SHUT_UP } else { UNSHUT_UP },
            ERROR_NOT_FOUND,
        );
        return;
    };
    let code = if room.owner != role_id {
        ERROR_NO_PERMISSION
    } else {
        0
    };
    if code == 0 {
        room.mic_closed = close;
    }
    state.send_game(
        session,
        if close { SHUT_UP } else { UNSHUT_UP },
        &msg::ShutUpAllResp { result: code },
    );
    if code == 0 {
        push_change(state, req.bar_room_guid, None);
    }
}

async fn mute(state: &mut LoopState, session: u64, body: &[u8]) {
    let Ok(req) = msg::MuteBarRoomPlayerReq::decode(body) else {
        error(state, session, MUTE, ERROR_PARAMETER);
        return;
    };
    let Some(role_id) = state
        .sessions
        .get(&session)
        .and_then(|session| session.role.as_ref())
        .map(|role| role.row.id)
    else {
        return;
    };
    let Some(room) = state.tavern.rooms.get_mut(&req.bar_room_uid) else {
        error(state, session, MUTE, ERROR_NOT_FOUND);
        return;
    };
    let code = if room.owner != role_id || !room.members.contains_key(&req.target_player_uid) {
        ERROR_NO_PERMISSION
    } else {
        0
    };
    if code == 0 {
        if req.is_mute {
            room.forbidden
                .insert(req.target_player_uid, crate::now_secs() as i64 + 300);
        } else {
            room.forbidden.remove(&req.target_player_uid);
        }
    }
    state.send_game(
        session,
        MUTE,
        &msg::MuteBarRoomPlayerResp {
            result: code,
            group_id: room_channel(req.bar_room_uid),
            is_mute: req.is_mute,
            target_player_uid: req.target_player_uid,
        },
    );
    if code == 0 {
        push_change(state, req.bar_room_uid, None);
    }
}

pub(crate) async fn load_for_role(state: &mut LoopState, role_id: i64) {
    if let Ok(Some(saved)) = state.social_store.load_role(role_id).await {
        state.social_role_states.insert(role_id, saved.clone());
        let mut personal: RoleState = serde_json::from_slice(&saved.tavern).unwrap_or_default();
        personal.revision = saved.revision;
        let personal = roll(personal, state.config.utc_offset_seconds);
        match serde_json::to_vec(&personal) {
            Ok(encoded) if encoded != saved.tavern => {
                let _ = commit(
                    state,
                    role_id,
                    RoleState {
                        revision: saved.revision,
                        ..personal.clone()
                    },
                    personal,
                    "roll",
                )
                .await;
            }
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(role = role_id, %error, "failed to encode rolled tavern state");
            }
        }
    }
    if state.social_role_states.get(&role_id).is_none() {
        let personal = roll(RoleState::default(), state.config.utc_offset_seconds);
        let tavern = match serde_json::to_vec(&personal) {
            Ok(bytes) => bytes,
            Err(error) => {
                tracing::warn!(role = role_id, %error, "failed to encode default tavern state");
                Vec::new()
            }
        };
        state.social_role_states.insert(
            role_id,
            ro3_db::social_growth::SocialRoleState {
                revision: 0,
                tavern,
                adventure_group: Vec::new(),
            },
        );
    }
}

pub(crate) async fn tick(state: &mut LoopState) {
    let now_ms = crate::now_ms();
    let now = now_ms as i64 / 1000;
    let mut dirty = Vec::new();
    for room in state.tavern.rooms.values_mut() {
        for (id, member) in &mut room.members {
            let online = state
                .sessions
                .values()
                .any(|session| session.role.as_ref().is_some_and(|role| role.row.id == *id));
            if online {
                member.offline_since_ms = 0;
            } else if member.offline_since_ms == 0 {
                member.offline_since_ms = now_ms;
            }
        }
        room.forbidden.retain(|_, until| *until > now);
    }
    let offline: Vec<_> = state
        .tavern
        .rooms
        .iter()
        .flat_map(|(guid, room)| {
            room.members
                .iter()
                .filter(|(_, member)| {
                    member.offline_since_ms != 0 && now_ms - member.offline_since_ms >= 300_000
                })
                .map(|(id, _)| (*id, *guid))
                .collect::<Vec<_>>()
        })
        .collect();
    for (role_id, guid) in offline {
        if let Some(session) = state
            .sessions
            .keys()
            .find(|id| {
                state
                    .sessions
                    .get(id)
                    .and_then(|session| session.role.as_ref())
                    .is_some_and(|role| role.row.id == role_id)
            })
            .copied()
        {
            leave(state, session, "offline").await;
        } else if let Some(room) = state.tavern.rooms.get_mut(&guid) {
            room.members.remove(&role_id);
            state.tavern.room_of.remove(&role_id);
        }
    }
    for session in state.sessions.keys().copied().collect::<Vec<_>>() {
        let Some(role) = state
            .sessions
            .get(&session)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            continue;
        };
        if !state.tavern.room_of.contains_key(&role.row.id) {
            continue;
        }
        let mut personal = load(state, role.row.id);
        let before = personal.clone();
        personal = roll(personal, state.config.utc_offset_seconds);
        personal.today_seconds = personal.today_seconds.saturating_add(1);
        let required = param(state.world_data.data(), "BarroomToDayActTime", 1200);
        if !personal.today_complete && personal.today_seconds >= required {
            personal.today_complete = true;
            personal.act_days = personal.act_days.saturating_add(1);
            personal.drink_owed = if personal.act_days % 7 == 0 {
                1_200_804
            } else if personal.act_days % 3 == 0 {
                1_200_803
            } else {
                1_200_802
            };
        }
        if personal != before {
            dirty.push((session, role.row.id, before, personal));
        }
    }
    for (session, role_id, before, personal) in dirty {
        if commit(state, role_id, before, personal, "stay")
            .await
            .is_ok()
        {
            advance_stay_task(state, session, 1).await;
            sync(state, session);
        }
    }
    for session in state.sessions.keys().copied().collect::<Vec<_>>() {
        let Some(role) = state
            .sessions
            .get(&session)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            continue;
        };
        let mut personal = load(state, role.row.id);
        if personal.drink_owed == 0 {
            continue;
        }
        let before = personal.clone();
        let drink = personal.drink_owed;
        personal.drink_owed = 0;
        let rewards =
            match crate::reward_items::reward_items(state.world_data.data(), &[(drink, 1)]) {
                Ok(rewards) => rewards,
                Err(error) => {
                    tracing::warn!(drink, error, "tavern daily drink cannot be materialized");
                    continue;
                }
            };
        let encoded = match serde_json::to_vec(&personal) {
            Ok(bytes) => bytes,
            Err(error) => {
                tracing::warn!(role = role.row.id, %error, "failed to encode tavern drink state");
                continue;
            }
        };
        if let Some(actor) = state
            .sessions
            .get(&session)
            .and_then(|session| session.role.as_ref())
        {
            let receipt = receipt(actor, "day", before.revision, before.revision + 1);
            if state
                .social_store
                .commit_tavern(ro3_db::social_growth::TavernCommit {
                    role_id: role.row.id,
                    expected_revision: before.revision,
                    state: encoded,
                    costs: Vec::new(),
                    grants: Vec::new(),
                    stackable_grants: Vec::new(),
                    grant_items: Vec::new(),
                    reward_items: rewards,
                    stack_limit: 999,
                    receipt: Some(receipt),
                })
                .await
                .is_ok()
            {
                let previous = state
                    .social_role_states
                    .get(&role.row.id)
                    .cloned()
                    .unwrap_or_default();
                personal.revision = before.revision + 1;
                let tavern = match serde_json::to_vec(&personal) {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        tracing::warn!(
                            role = role.row.id,
                            %error,
                            "failed to encode committed tavern drink state"
                        );
                        previous.tavern.clone()
                    }
                };
                state.social_role_states.insert(
                    role.row.id,
                    ro3_db::social_growth::SocialRoleState {
                        revision: personal.revision,
                        tavern,
                        adventure_group: previous.adventure_group,
                    },
                );
                if let Some(live) = state
                    .sessions
                    .get_mut(&session)
                    .and_then(|session| session.role.as_mut())
                {
                    live.items = state
                        .roles
                        .load_items(role.row.id)
                        .await
                        .unwrap_or_else(|_| live.items.clone());
                }
                sync(state, session);
            }
        }
    }
    let summaries: Vec<_> = state
        .tavern
        .rooms
        .iter()
        .map(|(guid, room)| state.tavern.summary(*guid, room))
        .collect();
    if let Some(party) = &state.config.party_service {
        let mut directory = party.rooms.lock();
        directory.clear();
        for summary in &summaries {
            directory.insert(summary.bar_room_guid, summary.encode_to_vec());
        }
    }
    if let Err(error) = state.social_store.save_directory(&summaries).await {
        tracing::warn!(%error, "tavern directory save failed");
    }
}

pub(crate) async fn advance_stay_task(state: &mut LoopState, session: u64, seconds: i64) {
    if seconds <= 0 {
        return;
    }
    let Some((mut book, raw)) = state.task_entry(session) else {
        return;
    };
    if !crate::tasks::advance_tavern_stay(&mut book, &state.task_index.defs, seconds).is_empty() {
        if let Err(error) = state.commit_task_state(session, book, raw).await {
            tracing::warn!(%error, "tavern task progress commit failed");
        }
    }
}

impl LoopState {
    pub(crate) async fn tick_tavern(&mut self) {
        super::tavern::tick(self).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::chat_outputs;
    use std::sync::Arc;

    #[tokio::test]
    async fn tavern_rooms_gifts_stay_and_directory_survive_restart() {
        let (root, roles, _) = crate::tests::checkpoint_fixture();
        let _cleanup = crate::tests::TestRoot(root.clone());
        let (mut state, _) = crate::tests::checkpoint_state(
            roles,
            Arc::new(ro3_data::WorldData::new(Arc::new(
                ro3_data::GameData::load(root.join("data")),
            ))),
        )
        .await;
        let mut receivers = Vec::new();
        for session_id in 1..=2u64 {
            let (tx, rx) = tokio::sync::mpsc::channel(256);
            if session_id == 2 {
                let mut role = crate::tests::card_role();
                let stored = state
                    .roles
                    .create(crate::NewRole {
                        account: "tavern-second",
                        area: 1,
                        name: "TavernSecond",
                        sex: 1,
                        career: 1000,
                        hair: 1,
                        spawn: crate::Spawn::default(),
                    })
                    .await
                    .unwrap();
                role.row.id = stored.id;
                state.sessions.insert(
                    session_id,
                    crate::Session {
                        id: session_id,
                        account: "tavern-second".into(),
                        channel: ro3_net::ChannelHandle::test_channel(tx),
                        self_pending: false,
                        reload_generation: None,
                        deferred: std::cell::RefCell::new(crate::DeferredGame::default()),
                        stage: crate::Stage::InWorld,
                        role: Some(role),
                        settings: None,
                        sync_versions: HashMap::new(),
                        view_limit: crate::aoi::MAX_VIEW,
                        name_board_limit: 1000,
                        name_board_snapshot: std::cell::RefCell::new(Vec::new()),
                        initial_ready: false,
                        interrupted_casts: Vec::new(),
                        unit_team_id: 0,
                    },
                );
                state.live_transports.insert(session_id);
            } else {
                state.sessions.get_mut(&1).unwrap().channel =
                    ro3_net::ChannelHandle::test_channel(tx);
            }
            receivers.push(rx);
        }
        let first = state.sessions[&1].role.as_ref().unwrap().row.id;
        let second = state.sessions[&2].role.as_ref().unwrap().row.id;
        state.chat.bind_role(first, 1);
        state.chat.bind_role(second, 2);
        let mut receivers: [tokio::sync::mpsc::Receiver<ro3_net::Outbound>; 2] =
            receivers.try_into().unwrap();
        for (name, value) in [
            (
                "FunctionConfig.json",
                serde_json::json!({"2410": {"_iID": 2410}}),
            ),
            (
                "BarroomTypeConfig.json",
                serde_json::json!({"1": {"_iID": 1, "_iType": 0}, "2": {"_iID": 2, "_iType": 1}}),
            ),
            (
                "ItemConfig.json",
                serde_json::json!({"9001": {"_iID": 9001, "_kUseEffect": [[110, 5], [111, 2]]}}),
            ),
        ] {
            std::fs::write(
                root.join(format!("data/config/{name}")),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        state.world_data = Arc::new(ro3_data::WorldData::new(Arc::new(
            ro3_data::GameData::load(root.join("data")),
        )));
        let party = Arc::new(ro3_micro::services::PartyService::default());
        state.config.party_service = Some(party.clone());
        for receiver in &mut receivers {
            let _ = chat_outputs(receiver);
        }
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .row
            .area = 1;
        state
            .sessions
            .get_mut(&2)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .row
            .area = 1;
        let item = crate::tests::card_item(90, 9001, 1, 0, 3);
        let currency = state.sessions[&1].role.as_ref().unwrap().currency.clone();
        state
            .roles
            .save_bag(first, vec![item], currency.clone())
            .await
            .unwrap();
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .currency = currency;
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .items = state.roles.load_items(first).await.unwrap();

        request(
            &mut state,
            1,
            CREATE,
            &msg::CreateBarRoomReq {
                bar_room_type: 1,
                language_type: 2,
                bar_room_name: "Tavern".into(),
                area_id: 1,
            }
            .encode_to_vec(),
        )
        .await;
        let created = chat_outputs(&mut receivers[0]);
        let response = msg::CreateBarRoomResp::decode(
            created
                .iter()
                .find(|(id, _)| *id == CREATE)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        assert_eq!(response.result, 0);
        let guid = response
            .info
            .unwrap()
            .bar_room_summary
            .unwrap()
            .bar_room_guid;
        assert_ne!(guid, first);
        assert_eq!(state.tavern.room_of[&first], guid);

        request(
            &mut state,
            2,
            ENTER,
            &msg::EnterBarRoomReq {
                bar_room_guid: guid,
                area_id: 1,
            }
            .encode_to_vec(),
        )
        .await;
        let entered = chat_outputs(&mut receivers[1]);
        assert_eq!(
            msg::EnterBarRoomResp::decode(
                entered
                    .iter()
                    .find(|(id, _)| *id == ENTER)
                    .unwrap_or_else(|| panic!("missing enter response: {entered:?}"))
                    .1
                    .as_slice()
            )
            .unwrap()
            .result,
            0
        );
        assert!(chat_outputs(&mut receivers[0])
            .iter()
            .any(|(id, _)| *id == USER_ENTER));

        request(
            &mut state,
            1,
            GIFT,
            &msg::PresentGiftReq {
                target_guid: second,
                gift_id: 9001,
                gift_num: 2,
                bar_room_guid: guid,
            }
            .encode_to_vec(),
        )
        .await;
        let gift = chat_outputs(&mut receivers[0]);
        let response = msg::PresentGiftResp::decode(
            gift.iter()
                .find(|(id, _)| *id == GIFT)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        assert_eq!(
            response.result,
            0,
            "gift items={:?}",
            state.roles.load_items(first).await.unwrap()
        );
        assert_eq!(response.result, 0);
        assert_eq!(response.hot_add, 10);
        assert_eq!(state.tavern.rooms[&guid].hot, 10);
        assert_eq!(load(&state, second).popularity, 4);
        assert_eq!(state.roles.load_items(first).await.unwrap()[0].stack, 1);

        state.tick_tavern().await;
        assert_eq!(load(&state, first).today_seconds, 1);
        assert_eq!(load(&state, second).today_seconds, 1);
        assert_eq!(party.rooms.lock().len(), 1);
        assert!(state.social_store.load_directory().await.unwrap().rooms[0].bar_room_guid == guid);

        request(
            &mut state,
            1,
            EXIT,
            &msg::ExitBarRoomReq {
                bar_room_guid: guid,
            }
            .encode_to_vec(),
        )
        .await;
        let _ = chat_outputs(&mut receivers[0]);
        assert!(!state.tavern.room_of.contains_key(&first));
        assert_eq!(state.tavern.rooms[&guid].owner, second);
        request(
            &mut state,
            2,
            EXIT,
            &msg::ExitBarRoomReq {
                bar_room_guid: guid,
            }
            .encode_to_vec(),
        )
        .await;
        let _ = chat_outputs(&mut receivers[1]);
        assert!(state.tavern.rooms.is_empty());
        assert_eq!(
            state
                .social_store
                .load_role(first)
                .await
                .unwrap()
                .unwrap()
                .tavern,
            state.social_role_states[&first].tavern
        );
    }
}

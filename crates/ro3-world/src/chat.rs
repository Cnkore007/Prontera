//! Text chat, owned entirely by the world loop.

//! Wire shapes follow upstream `ChatService`: Tencent.IM commands tunnel through
//! 77010/77011 as `u32 command || i32 error || protobuf`. Map/party groups and
//! command 3 text sends / command 4 pushes / command 1 leaves are supported.
//! Commands 11/12 cover private-message history handover and deletion. Raw
//! messages 77017-77019 carry the patched client's voice capability, uploads
//! and authorized fetches; clips use the upstream bounded in-memory lifetime.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use prost::Message;
use ro3_proto::tencent_im::{
    AudioChatMessage, NotifyNewAudioMessage, PlayAudioResponse, StopRecordAndSendAudioResponse,
};
use ro3_proto::tencent_im::{
    DeleteHistoryMessageRequest, DeleteHistoryMessageResponse, GetHistoryMessageRequest,
    GetHistoryMessageResponse, QuitChannelRequest as QuitRequest, QuitChannelResponse,
    SendTextChatMessageRequest, SendTextChatMessageResponse, TextChatMessage,
};

pub use ro3_proto::tencent_im::NotifyNewTextChatMessage;

pub const VOICE_CAPABILITY: u32 = 77017;
pub const VOICE_UPLOAD: u32 = 77018;
pub const VOICE_FETCH: u32 = 77019;
pub const START_RECORD_AUDIO: u32 = 5;
pub const STOP_RECORD_AND_SEND_AUDIO: u32 = 6;
pub const CANCEL_RECORD_AUDIO: u32 = 7;
pub const PLAY_AUDIO: u32 = 8;
pub const STOP_AUDIO: u32 = 9;
pub const NOTIFY_NEW_AUDIO: u32 = 10;
pub const DEFAULT_VOICE_SECONDS: u8 = 30;
pub const VOICE_SAMPLE_RATE: u32 = 8000;
pub const VOICE_HEADER_SIZE: usize = 16;
pub const VOICE_MAX_BYTES: u32 = (VOICE_HEADER_SIZE
    + (DEFAULT_VOICE_SECONDS as usize + 1) * VOICE_SAMPLE_RATE as usize / 2)
    as u32;
pub const VOICE_STORE_BYTES: usize = 8 * 1024 * 1024;
pub const VOICE_ACCOUNT_CLIPS: usize = 8;
pub const VOICE_CLIP_MS: u64 = 10 * 60_000;
pub const VOICE_FETCH_INTERVAL_MS: u64 = 10_000;
pub const FETCH_OK: u8 = 0;
pub const FETCH_MISSING: u8 = 1;
pub const FETCH_FORBIDDEN: u8 = 2;
pub const FETCH_BUSY: u8 = 3;

pub const SEND_TEXT: u32 = 3;
pub const NOTIFY_NEW_TEXT: u32 = 4;
pub const QUIT_CHANNEL: u32 = 1;
pub const GET_HISTORY: u32 = 11;
pub const DELETE_HISTORY: u32 = 12;
pub const MAX_CONTENT_CHARS: usize = 500;
pub const MAX_EXTRA_CHARS: usize = MAX_CONTENT_CHARS * 8;
pub const RATE_INTERVAL_MS: u64 = 10_000;
pub const RECENT_LINES: usize = 20;
pub const MAX_PRIVATE_CHAT_HISTORY: u32 = 100;

pub fn is_party_channel(group: &str) -> bool {
    group.starts_with("3_") || group.starts_with("@TGS#_3_")
}

/// Canonical party channel id; malformed party channels are handled fail-closed by the caller.
pub fn party_id(group: &str) -> Option<i64> {
    let rest = group
        .strip_prefix("3_")
        .or_else(|| group.strip_prefix("@TGS#_3_"))?;
    if rest.is_empty() || !rest.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let id = rest.parse::<i64>().ok()?;
    (id > 0 && id.to_string() == rest).then_some(id)
}

/// A canonical or legacy map group, normalized to the scene id.
pub fn map_scene(group: &str) -> Option<i64> {
    let digits = group
        .strip_prefix("4_")
        .or_else(|| group.strip_prefix("@TGS#_4_"))?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let scene = digits.parse::<i64>().ok()?;
    (scene > 0).then_some(scene)
}

pub fn private_role(target: &str) -> Option<i64> {
    let role = target.parse::<i64>().ok()?;
    (role > 0 && role.to_string() == target).then_some(role)
}

pub fn tunnel_frame(command: u32, error: i32, body: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(8 + body.len());
    frame.extend_from_slice(&command.to_le_bytes());
    frame.extend_from_slice(&error.to_le_bytes());
    frame.extend_from_slice(body);
    frame
}

pub fn parse_tunnel(frame: &[u8]) -> Option<(u32, &[u8])> {
    if frame.len() < 8 {
        return None;
    }
    let command = u32::from_le_bytes(frame[..4].try_into().ok()?);
    (matches!(
        command,
        SEND_TEXT
            | NOTIFY_NEW_TEXT
            | QUIT_CHANNEL
            | START_RECORD_AUDIO
            | STOP_RECORD_AND_SEND_AUDIO
            | CANCEL_RECORD_AUDIO
            | PLAY_AUDIO
            | STOP_AUDIO
            | NOTIFY_NEW_AUDIO
            | GET_HISTORY
            | DELETE_HISTORY
    ))
    .then_some((command, &frame[8..]))
}

pub fn legacy_voice_command(frame: &[u8]) -> Option<u32> {
    let (command, _) = parse_tunnel(frame)?;
    matches!(
        command,
        START_RECORD_AUDIO
            | STOP_RECORD_AND_SEND_AUDIO
            | CANCEL_RECORD_AUDIO
            | PLAY_AUDIO
            | STOP_AUDIO
    )
    .then_some(command)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Member {
    pub scene: i64,
    pub generation: u64,
    pub loading: bool,
}

pub struct VoiceRecipientContext<'a> {
    pub role_id: i64,
    pub scene: i64,
    pub generation: u64,
    pub loading: bool,
    pub members: &'a HashMap<u64, Member>,
}

#[derive(Default)]
pub struct ChatState {
    memberships: HashMap<u64, HashSet<String>>,
    groups: HashMap<String, HashSet<u64>>,
    history: HashMap<(i64, u64, String), VecDeque<TextChatMessage>>,
    next_send_ms: HashMap<u64, u64>,
    next_message_id: u64,
    online_roles: HashMap<i64, u64>,
    voice: VoiceState,
}

#[derive(Default)]
struct VoiceState {
    clips: BTreeMap<String, VoiceClip>,
    order: VecDeque<String>,
    bytes: usize,
    fetch_next_ms: HashMap<u64, u64>,
}

struct VoiceClip {
    account: String,
    listeners: HashSet<i64>,
    bytes: Vec<u8>,
    expires_ms: u64,
}

impl ChatState {
    pub fn new(now_ms: u64) -> Self {
        Self {
            next_message_id: now_ms,
            voice: VoiceState::default(),
            ..Default::default()
        }
    }

    pub fn bind_role(&mut self, role_id: i64, session_id: u64) {
        self.online_roles.insert(role_id, session_id);
    }

    pub fn unbind_role(&mut self, role_id: i64, session_id: u64) {
        if self.online_roles.get(&role_id) == Some(&session_id) {
            self.online_roles.remove(&role_id);
        }
    }

    pub fn private_recipients(
        &self,
        sender_session: u64,
        sender_role: i64,
        target: &str,
    ) -> Vec<u64> {
        let mut recipients = vec![sender_session];
        if let Some(target_role) = private_role(target) {
            if target_role != sender_role {
                if let Some(session) = self.online_roles.get(&target_role) {
                    recipients.push(*session);
                }
            }
        }
        recipients
    }

    /// Leaves and rejoining deliberately starts a new subscription and replays again.
    pub fn join(&mut self, session: u64, group: &str) -> bool {
        let added = self
            .memberships
            .entry(session)
            .or_default()
            .insert(group.into());
        self.groups.entry(group.into()).or_default().insert(session);
        added
    }

    pub fn leave(&mut self, session: u64, group: &str) -> bool {
        let mut removed = false;
        if let Some(groups) = self.memberships.get_mut(&session) {
            removed = groups.remove(group);
            if groups.is_empty() {
                self.memberships.remove(&session);
            }
        }
        if let Some(members) = self.groups.get_mut(group) {
            members.remove(&session);
            if members.is_empty() {
                self.groups.remove(group);
            }
        }
        removed
    }

    pub fn leave_session(&mut self, session: u64) {
        if let Some(groups) = self.memberships.remove(&session) {
            for group in groups {
                if let Some(members) = self.groups.get_mut(&group) {
                    members.remove(&session);
                    if members.is_empty() {
                        self.groups.remove(&group);
                    }
                }
            }
        }
        self.next_send_ms.remove(&session);
        self.voice.fetch_next_ms.remove(&session);
    }

    pub fn leave_scene(&mut self, session: u64, scene: i64, generation: u64) {
        let groups: Vec<_> = self
            .memberships
            .get(&session)
            .into_iter()
            .flatten()
            .cloned()
            .collect();
        for group in groups {
            if map_scene(&group) == Some(scene) {
                self.leave(session, &group);
            }
        }
        self.history
            .retain(|(history_scene, history_generation, _), _| {
                *history_scene != scene || *history_generation != generation
            });
    }

    pub fn replay(&self, group: &str, scene: i64, generation: u64) -> Vec<TextChatMessage> {
        self.history
            .get(&history_key(group, scene, generation))
            .map(|lines| lines.iter().cloned().collect::<Vec<_>>())
            .unwrap_or_default()
            .into_iter()
            .take(RECENT_LINES)
            .collect()
    }

    pub fn party_recipients(&self, group: &str, authorized: impl Fn(u64) -> bool) -> Vec<u64> {
        self.recipients_with(group, authorized)
    }

    /// Membership plus current scene state, not membership alone, grants delivery.
    pub fn recipients(
        &self,
        group: &str,
        scene: i64,
        generation: u64,
        members: &HashMap<u64, Member>,
    ) -> Vec<u64> {
        self.recipients_with(group, |session| {
            members.get(&session).is_some_and(|member| {
                member.scene == scene && member.generation == generation && !member.loading
            })
        })
    }

    fn recipients_with(&self, group: &str, allowed: impl Fn(u64) -> bool) -> Vec<u64> {
        let mut recipients: Vec<_> = self
            .groups
            .get(group)
            .into_iter()
            .flatten()
            .copied()
            .filter(|session| allowed(*session))
            .collect();
        recipients.sort_unstable();
        recipients
    }

    pub fn joined(&self, session: u64, group: &str) -> bool {
        self.memberships
            .get(&session)
            .is_some_and(|groups| groups.contains(group))
    }

    #[cfg(test)]
    pub fn reset_rate_limit(&mut self, session: u64) {
        self.next_send_ms.remove(&session);
    }

    pub fn clear_party(&mut self, party_id: i64) {
        for group in [format!("3_{party_id}"), format!("@TGS#_3_{party_id}")] {
            self.groups.remove(&group);
            self.memberships.retain(|_, groups| {
                groups.remove(&group);
                !groups.is_empty()
            });
            self.history.retain(|key, _| key.2 != group);
        }
    }

    pub fn leave_party_member(&mut self, session: u64, party_id: i64) {
        self.leave(session, &format!("3_{party_id}"));
        self.leave(session, &format!("@TGS#_3_{party_id}"));
    }

    /// Rust `chars().count()` counts Unicode scalar values, not .NET UTF-16 units.
    pub fn refuse(&mut self, session: u64, content: &str, extra: &str, now_ms: u64) -> bool {
        if content.chars().count() > MAX_CONTENT_CHARS || extra.chars().count() > MAX_EXTRA_CHARS {
            return true;
        }
        if self
            .next_send_ms
            .get(&session)
            .is_some_and(|next| now_ms < *next)
        {
            return true;
        }
        self.next_send_ms
            .insert(session, now_ms.saturating_add(RATE_INTERVAL_MS));
        false
    }

    pub fn remember_private(
        &mut self,
        sender: u64,
        group: &str,
        content: String,
        extra: String,
        now_ms: u64,
    ) -> TextChatMessage {
        self.message(sender, group, content, extra, now_ms)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn remember(
        &mut self,
        sender: u64,
        group: &str,
        scene: i64,
        generation: u64,
        content: String,
        extra: String,
        now_ms: u64,
    ) -> TextChatMessage {
        let message = self.message(sender, group, content, extra, now_ms);
        let lines = self
            .history
            .entry(history_key(group, scene, generation))
            .or_default();
        lines.push_back(message.clone());
        while lines.len() > RECENT_LINES {
            lines.pop_front();
        }
        message
    }

    pub fn recruitment_channels(&self) -> Vec<(String, Vec<u64>)> {
        self.groups
            .iter()
            .filter(|(group, _)| group.starts_with("8_") || group.starts_with("@TGS#_8_"))
            .map(|(group, members)| (group.clone(), members.iter().copied().collect()))
            .collect()
    }

    pub fn remember_actor(
        &mut self,
        sender_id: i64,
        group: &str,
        content: String,
        extra: String,
        now_ms: u64,
    ) -> TextChatMessage {
        let message = TextChatMessage {
            message_id: self.next_message_id.to_string(),
            sender_id: sender_id.to_string(),
            receive_id: group.into(),
            send_time: now_ms / 1000,
            content,
            extra_param: extra,
        };
        self.next_message_id = self.next_message_id.wrapping_add(1);
        let lines = self.history.entry(history_key(group, 0, 0)).or_default();
        lines.push_back(message.clone());
        while lines.len() > RECENT_LINES {
            lines.pop_front();
        }
        message
    }

    pub fn voice_message(
        &mut self,
        sender: u64,
        group: &str,
        clip_id: String,
        extra: String,
        duration: u32,
        now_ms: u64,
    ) -> AudioChatMessage {
        AudioChatMessage {
            message_id: self.next_message_id.to_string(),
            sender_id: sender.to_string(),
            receive_id: group.into(),
            send_time: now_ms / 1000,
            audio_file: clip_id,
            extra_param: extra,
            audio_duration: duration,
            ..Default::default()
        }
    }

    pub fn recipients_for(
        &self,
        session_id: u64,
        receive_id: &str,
        chat_type: u32,
        party_allowed: impl Fn(u64) -> bool,
        context: VoiceRecipientContext<'_>,
    ) -> Option<Vec<u64>> {
        let VoiceRecipientContext {
            role_id,
            scene,
            generation,
            loading,
            members,
        } = context;
        if chat_type == 1 {
            let target = private_role(receive_id)?;
            if target == role_id {
                return Some(vec![session_id]);
            }
            let recipient = self.online_roles.get(&target).copied()?;
            return Some(vec![session_id, recipient]);
        }
        if super::tavern::is_room_channel(receive_id).is_some() {
            if loading || !self.joined(session_id, receive_id) {
                return None;
            }
            let recipients = self.recipients_with(receive_id, |_| true);
            return (!recipients.is_empty()).then_some(recipients);
        }
        if chat_type != 2 || loading || !self.joined(session_id, receive_id) {
            return None;
        }
        if is_party_channel(receive_id) {
            return Some(self.party_recipients(receive_id, party_allowed));
        }
        if map_scene(receive_id) != Some(scene) {
            return None;
        }
        Some(self.recipients(receive_id, scene, generation, members))
    }

    pub fn voice_fetch_allowed(&mut self, session: u64, now_ms: u64) -> bool {
        if self
            .voice
            .fetch_next_ms
            .get(&session)
            .is_some_and(|next| now_ms < *next)
        {
            return false;
        }
        self.voice
            .fetch_next_ms
            .insert(session, now_ms.saturating_add(VOICE_FETCH_INTERVAL_MS));
        true
    }

    pub fn store_voice(
        &mut self,
        account: &str,
        listeners: HashSet<i64>,
        bytes: Vec<u8>,
        now_ms: u64,
    ) -> String {
        self.expire_voice(now_ms);
        let id = format!("v1_{:032x}", rand::random::<u128>());
        let mut own: Vec<_> = self
            .voice
            .order
            .iter()
            .filter(|id| {
                self.voice
                    .clips
                    .get(*id)
                    .is_some_and(|clip| clip.account == account)
            })
            .cloned()
            .collect();
        for old in own.drain(..own.len().saturating_sub(VOICE_ACCOUNT_CLIPS - 1)) {
            self.remove_voice(&old);
        }
        while !self.voice.order.is_empty()
            && self.voice.bytes.saturating_add(bytes.len()) > VOICE_STORE_BYTES
        {
            let oldest = self.voice.order.pop_front().expect("voice order");
            self.remove_voice(&oldest);
        }
        self.voice.bytes += bytes.len();
        self.voice.clips.insert(
            id.clone(),
            VoiceClip {
                account: account.into(),
                listeners,
                bytes,
                expires_ms: now_ms.saturating_add(VOICE_CLIP_MS),
            },
        );
        self.voice.order.push_back(id.clone());
        id
    }

    pub fn voice_clip(&self, id: &str, role_id: i64, now_ms: u64) -> (u8, Option<&[u8]>) {
        let Some(clip) = self.voice.clips.get(id) else {
            return (FETCH_MISSING, None);
        };
        if clip.expires_ms <= now_ms {
            return (FETCH_MISSING, None);
        }
        if !clip.listeners.contains(&role_id) {
            return (FETCH_FORBIDDEN, None);
        }
        (FETCH_OK, Some(clip.bytes.as_slice()))
    }

    pub fn expire_voice(&mut self, now_ms: u64) {
        let expired: Vec<_> = self
            .voice
            .clips
            .iter()
            .filter(|(_, clip)| clip.expires_ms <= now_ms)
            .map(|(id, _)| id.clone())
            .collect();
        for id in expired {
            self.remove_voice(&id);
        }
    }

    fn remove_voice(&mut self, id: &str) {
        if let Some(clip) = self.voice.clips.remove(id) {
            self.voice.bytes = self.voice.bytes.saturating_sub(clip.bytes.len());
        }
        self.voice.order.retain(|queued| queued != id);
    }

    fn message(
        &mut self,
        sender: u64,
        group: &str,
        content: String,
        extra: String,
        now_ms: u64,
    ) -> TextChatMessage {
        let message = TextChatMessage {
            message_id: self.next_message_id.to_string(),
            sender_id: sender.to_string(),
            receive_id: group.into(),
            send_time: now_ms / 1000,
            content,
            extra_param: extra,
        };
        self.next_message_id = self.next_message_id.wrapping_add(1);
        message
    }
}

fn history_key(group: &str, scene: i64, generation: u64) -> (i64, u64, String) {
    if is_party_channel(group) {
        (0, 0, group.into())
    } else {
        (scene, generation, group.into())
    }
}

pub fn send_request(frame: &[u8]) -> Option<SendTextChatMessageRequest> {
    let (command, body) = parse_tunnel(frame)?;
    (command == SEND_TEXT)
        .then(|| SendTextChatMessageRequest::decode(body).ok())
        .flatten()
}

pub fn quit_request(frame: &[u8]) -> Option<QuitRequest> {
    let (command, body) = parse_tunnel(frame)?;
    (command == QUIT_CHANNEL)
        .then(|| QuitRequest::decode(body).ok())
        .flatten()
}

pub fn history_request(frame: &[u8]) -> Option<GetHistoryMessageRequest> {
    let (command, body) = parse_tunnel(frame)?;
    (command == GET_HISTORY)
        .then(|| GetHistoryMessageRequest::decode(body).ok())
        .flatten()
}

pub fn delete_history_request(frame: &[u8]) -> Option<DeleteHistoryMessageRequest> {
    let (command, body) = parse_tunnel(frame)?;
    (command == DELETE_HISTORY)
        .then(|| DeleteHistoryMessageRequest::decode(body).ok())
        .flatten()
}

pub fn response(accepted: bool, message: Option<TextChatMessage>) -> SendTextChatMessageResponse {
    SendTextChatMessageResponse {
        chat_result: accepted,
        msg: message,
    }
}

pub fn push(message: TextChatMessage) -> NotifyNewTextChatMessage {
    NotifyNewTextChatMessage { msg: Some(message) }
}

pub fn push_audio(message: AudioChatMessage) -> NotifyNewAudioMessage {
    NotifyNewAudioMessage { msg: Some(message) }
}

pub fn stop_audio_response(
    accepted: bool,
    message: Option<AudioChatMessage>,
) -> StopRecordAndSendAudioResponse {
    StopRecordAndSendAudioResponse {
        chat_result: accepted,
        msg: message,
    }
}

pub fn capability_answer(role_id: i64) -> [u8; 15] {
    let mut body = [0; 15];
    body[0] = 1;
    body[1] = 1;
    body[2] = DEFAULT_VOICE_SECONDS;
    body[3..7].copy_from_slice(&VOICE_MAX_BYTES.to_le_bytes());
    body[7..15].copy_from_slice(&role_id.to_le_bytes());
    body
}

pub fn capability_request(body: &[u8]) -> bool {
    body.len() == 2 && body[0] == 1 && body[1] & 2 != 0
}

pub struct VoiceUpload {
    pub receive_id: String,
    pub chat_type: u32,
    pub extra: String,
    pub clip: Vec<u8>,
    pub duration: u32,
}

fn read_string16(body: &[u8], at: &mut usize) -> Option<String> {
    let length = usize::from(u16::from_le_bytes(body.get(*at..*at + 2)?.try_into().ok()?));
    *at += 2;
    let text = String::from_utf8(body.get(*at..*at + length)?.to_vec()).ok()?;
    *at += length;
    Some(text)
}

pub fn parse_voice_upload(body: &[u8]) -> Option<VoiceUpload> {
    let mut at = 0;
    let receive_id = read_string16(body, &mut at)?;
    let chat_type = u32::from_le_bytes(body.get(at..at + 4)?.try_into().ok()?);
    at += 4;
    let extra = read_string16(body, &mut at)?;
    let clip = body.get(at..)?.to_vec();
    let duration = voice_duration(&clip)?;
    if receive_id.is_empty()
        || receive_id.len() > 128
        || extra.chars().count() > MAX_EXTRA_CHARS
        || clip.len() > VOICE_MAX_BYTES as usize
    {
        return None;
    }
    Some(VoiceUpload {
        receive_id,
        chat_type,
        extra,
        clip,
        duration,
    })
}

pub fn voice_duration(clip: &[u8]) -> Option<u32> {
    if clip.len() < VOICE_HEADER_SIZE || &clip[..4] != b"RO3A" || clip[4] != 1 || clip[5] != 1 {
        return None;
    }
    let rate = u32::from(u16::from_le_bytes(clip[6..8].try_into().ok()?));
    let samples = u32::from_le_bytes(clip[8..12].try_into().ok()?);
    if rate != VOICE_SAMPLE_RATE
        || usize::try_from(samples).ok()?.checked_add(1)? / 2 != clip.len() - VOICE_HEADER_SIZE
    {
        return None;
    }
    let seconds = DEFAULT_VOICE_SECONDS as u32 + 1;
    if samples < rate * 4 / 5 || samples > rate * seconds {
        return None;
    }
    Some(samples.div_ceil(rate).max(1))
}

pub fn parse_voice_fetch(body: &[u8]) -> Option<&str> {
    if body.len() != usize::from(*body.first()?).checked_add(1)? {
        return None;
    }
    let id = std::str::from_utf8(body.get(1..)?).ok()?;
    (!id.is_empty() && id.bytes().all(|byte| byte.is_ascii_graphic())).then_some(id)
}

pub fn fetch_answer(status: u8, id: &str, clip: Option<&[u8]>) -> Vec<u8> {
    let id = id.as_bytes();
    let length = id.len().min(u8::MAX as usize) as u8;
    let payload = if status == FETCH_OK {
        clip.unwrap_or_default()
    } else {
        &[]
    };
    let mut body = Vec::with_capacity(2 + usize::from(length) + payload.len());
    body.push(status);
    body.push(length);
    body.extend_from_slice(&id[..usize::from(length)]);
    body.extend_from_slice(payload);
    body
}

pub fn legacy_play_response() -> PlayAudioResponse {
    PlayAudioResponse {
        chat_result: false,
        ..Default::default()
    }
}

pub fn quit_response(channel_id: String) -> QuitChannelResponse {
    QuitChannelResponse {
        chat_result: true,
        channel_id,
    }
}

pub fn history_response(request: &GetHistoryMessageRequest) -> GetHistoryMessageResponse {
    GetHistoryMessageResponse {
        chat_result: true,
        target_id: request.target_id.clone(),
        remain_cnt: 0,
        msg_list: Vec::new(),
        audio_msg_list: Vec::new(),
        chat_type: request.chat_type,
    }
}

pub fn delete_history_response(
    request: &DeleteHistoryMessageRequest,
) -> DeleteHistoryMessageResponse {
    DeleteHistoryMessageResponse {
        chat_result: true,
        chat_type: request.chat_type,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(scene: i64, generation: u64, loading: bool) -> Member {
        Member {
            scene,
            generation,
            loading,
        }
    }

    #[test]
    fn private_chat_targets_online_roles_without_group_history() {
        let mut chat = ChatState::new(1);
        chat.bind_role(10, 1);
        chat.bind_role(20, 2);
        assert_eq!(chat.private_recipients(1, 10, "20"), vec![1, 2]);
        assert_eq!(chat.private_recipients(1, 10, "99"), vec![1]);
        assert_eq!(chat.private_recipients(1, 10, "10"), vec![1]);
        for target in ["0", "-1", "+20", "020", "20 ", " 20", "abc"] {
            assert_eq!(private_role(target), None, "{target}");
            assert_eq!(chat.private_recipients(1, 10, target), vec![1]);
        }
        let message = chat.remember_private(10, "20", "hello".into(), String::new(), 1_000);
        assert_eq!(message.receive_id, "20");
        assert!(chat.replay("20", 0, 0).is_empty());
        chat.bind_role(10, 3);
        chat.unbind_role(10, 1);
        assert_eq!(chat.private_recipients(3, 10, "20"), vec![3, 2]);
    }

    #[test]
    fn parses_only_canonical_and_legacy_map_groups() {
        for group in ["4_10111", "@TGS#_4_10111"] {
            assert_eq!(map_scene(group), Some(10111));
        }
        for group in [
            "",
            "4_",
            "4_-1",
            "4_1_2",
            "1_10111",
            "2_1",
            "3_1",
            "5_1",
            "10_1",
            "@TGS#_1_1",
            " 4_1",
        ] {
            assert_eq!(map_scene(group), None, "{group}");
        }
    }

    #[test]
    fn party_channels_require_canonical_positive_ids() {
        for group in ["3_1", "3_9223372036854775807", "@TGS#_3_123"] {
            assert!(is_party_channel(group));
            assert_eq!(
                party_id(group),
                group[group.rfind('_').unwrap() + 1..].parse().ok()
            );
        }
        for group in [
            "3_0",
            "3_-1",
            "3_01",
            "3_abc",
            "3_",
            "3_+1",
            "3_ 1",
            "3_1 ",
            "3_1x",
            "3_9223372036854775808",
            "@TGS#_3_0",
            "@TGS#_3_01",
            "@TGS#_3_1x",
            "@TGS#_3_-1",
        ] {
            assert!(is_party_channel(group), "{group}");
            assert_eq!(party_id(group), None, "{group}");
        }
        assert_eq!(party_id("4_1"), None);
    }

    #[test]
    fn party_history_is_scene_independent_and_cross_scene_delivery_is_authorized() {
        let mut chat = ChatState::new(0);
        assert!(chat.join(1, "3_7"));
        chat.join(2, "3_7");
        chat.join(3, "3_7");
        for index in 1..=25 {
            chat.remember(
                1,
                "3_7",
                10,
                1,
                index.to_string(),
                String::new(),
                index * 1000,
            );
        }
        assert!(chat.join(4, "3_7"));
        assert!(!chat.join(4, "3_7"));
        let replay = chat.replay("3_7", 20, 2);
        assert_eq!(replay.len(), RECENT_LINES);
        assert_eq!(replay.first().unwrap().content, "6");
        assert_eq!(
            chat.party_recipients("3_7", |session| session != 3),
            vec![1, 2, 4]
        );
        chat.leave_scene(1, 10, 1);
        assert!(chat.joined(1, "3_7"));
        chat.join(1, "4_10");
        chat.leave_scene(1, 10, 1);
        assert!(!chat.joined(1, "4_10"));
        assert!(chat.joined(1, "3_7"));
        chat.leave_session(1);
        assert!(!chat.joined(1, "3_7"));
        chat.clear_party(7);
        assert!(chat.replay("3_7", 10, 1).is_empty());
        assert!(chat.party_recipients("3_7", |_| true).is_empty());
        assert!(chat
            .memberships
            .values()
            .all(|groups| !groups.contains("3_7")));
    }

    #[test]
    fn clearing_party_preserves_unrelated_channel_memberships_and_history() {
        let mut chat = ChatState::new(0);
        chat.join(1, "4_10");
        chat.join(1, "@TGS#_4_10");
        chat.join(1, "3_7");
        chat.join(1, "@TGS#_3_7");
        chat.join(2, "3_7");
        chat.join(2, "@TGS#_3_7");
        chat.join(3, "3_8");
        for group in ["4_10", "@TGS#_4_10", "3_7", "@TGS#_3_7"] {
            chat.remember(1, group, 10, 1, group.into(), String::new(), 0);
        }

        chat.clear_party(7);

        for session in [1, 2] {
            assert!(!chat.joined(session, "3_7"));
            assert!(!chat.joined(session, "@TGS#_3_7"));
        }
        assert!(chat.joined(1, "4_10"));
        assert!(chat.joined(1, "@TGS#_4_10"));
        assert!(chat.joined(3, "3_8"));
        assert!(!chat.memberships.contains_key(&2));
        assert!(!chat.groups.contains_key("3_7"));
        assert!(!chat.groups.contains_key("@TGS#_3_7"));
        assert!(chat
            .memberships
            .values()
            .all(|groups| !groups.contains("3_7") && !groups.contains("@TGS#_3_7")));
        assert!(chat.party_recipients("3_7", |_| true).is_empty());
        assert!(chat.party_recipients("@TGS#_3_7", |_| true).is_empty());
        let members = HashMap::from([
            (1, member(10, 1, false)),
            (2, member(10, 1, false)),
            (3, member(10, 1, false)),
        ]);
        assert_eq!(chat.recipients("4_10", 10, 1, &members), vec![1]);
        assert_eq!(chat.recipients("@TGS#_4_10", 10, 1, &members), vec![1]);
        for group in ["4_10", "@TGS#_4_10"] {
            assert_eq!(chat.replay(group, 10, 1).len(), 1);
        }
        assert!(chat.replay("3_7", 10, 1).is_empty());
        assert!(chat.replay("@TGS#_3_7", 10, 1).is_empty());

        chat.leave_session(1);
        assert!(!chat.joined(1, "4_10"));
        assert!(!chat.joined(1, "@TGS#_4_10"));
        assert!(chat.recipients("4_10", 10, 1, &members).is_empty());
        assert!(chat.recipients("@TGS#_4_10", 10, 1, &members).is_empty());
        chat.leave_session(3);
        assert!(chat.groups.is_empty());
        assert!(chat.memberships.is_empty());
    }

    #[test]
    fn malformed_frames_cannot_dispatch() {
        for len in 0..8 {
            assert!(parse_tunnel(&vec![0; len]).is_none());
        }
        assert!(send_request(&tunnel_frame(4, 0, &[])).is_none());
        assert!(send_request(&tunnel_frame(99, 0, &[])).is_none());
        assert!(send_request(&tunnel_frame(3, 0, &[0xff])).is_none());
        assert!(quit_request(&tunnel_frame(3, 0, &[])).is_none());
        let req = SendTextChatMessageRequest {
            receive_id: "4_1".into(),
            chat_type: 2,
            ..Default::default()
        };
        assert_eq!(
            send_request(&tunnel_frame(3, 7, &req.encode_to_vec()))
                .unwrap()
                .receive_id,
            "4_1"
        );
    }

    #[test]
    fn history_commands_decode_only_their_own_tunnels() {
        let history = GetHistoryMessageRequest {
            target_id: "20".into(),
            chat_type: 1,
            start_message_id: 3,
            count: 20,
            direction: 0,
        };
        let frame = tunnel_frame(GET_HISTORY, 0, &history.encode_to_vec());
        assert_eq!(history_request(&frame).unwrap(), history);
        assert!(send_request(&frame).is_none());
        assert!(quit_request(&frame).is_none());
        assert!(history_request(&tunnel_frame(GET_HISTORY, 0, &[0xff])).is_none());
        let response = history_response(&history);
        assert!(response.chat_result);
        assert_eq!(response.target_id, "20");
        assert_eq!(response.chat_type, 1);
        assert!(response.msg_list.is_empty());
        assert_eq!(response.remain_cnt, 0);

        let delete = DeleteHistoryMessageRequest {
            target_id: "20".into(),
            chat_type: 1,
            start_message_id: 3,
            count: 20,
        };
        let frame = tunnel_frame(DELETE_HISTORY, 0, &delete.encode_to_vec());
        assert_eq!(delete_history_request(&frame).unwrap(), delete);
        assert!(history_request(&frame).is_none());
        assert!(delete_history_request(&tunnel_frame(DELETE_HISTORY, 0, &[0xff])).is_none());
        let response = delete_history_response(&delete);
        assert!(response.chat_result);
        assert_eq!(response.chat_type, 1);
    }

    #[test]
    fn recipient_selection_requires_current_loaded_scene_membership() {
        let mut chat = ChatState::new(0);
        for session in 1..=5 {
            chat.join(session, "4_1");
        }
        chat.join(6, "4_2");
        let members = HashMap::from([
            (1, member(1, 10, false)),
            (2, member(1, 10, false)),
            (3, member(1, 10, true)),
            (4, member(1, 9, false)),
            (5, member(1, 11, false)),
            (6, member(2, 10, false)),
            (7, member(1, 10, false)),
        ]);
        assert_eq!(chat.recipients("4_1", 1, 10, &members), vec![1, 2]);
        chat.leave_session(1);
        assert_eq!(chat.recipients("4_1", 1, 10, &members), vec![2]);
        chat.leave(2, "4_1");
        assert!(chat.recipients("4_1", 1, 10, &members).is_empty());
    }

    #[test]
    fn first_join_replays_last_twenty_in_order_once() {
        let mut chat = ChatState::new(0);
        chat.join(1, "4_1");
        for index in 1..=25 {
            chat.remember(
                1,
                "4_1",
                1,
                10,
                index.to_string(),
                String::new(),
                index * 1000,
            );
        }
        assert!(chat.join(2, "4_1"));
        let replay = chat.replay("4_1", 1, 10);
        assert_eq!(
            replay
                .iter()
                .map(|line| line.content.as_str())
                .collect::<Vec<_>>(),
            (6..=25).map(|n| n.to_string()).collect::<Vec<_>>()
        );
        assert!(!chat.join(2, "4_1"));
        assert_eq!(chat.replay("4_1", 1, 10), replay);
        chat.leave(2, "4_1");
        assert!(chat.join(2, "4_1"));
        assert_eq!(chat.replay("4_1", 1, 10), replay);
        chat.leave_scene(2, 1, 10);
        assert!(chat
            .recipients("4_1", 1, 10, &HashMap::from([(2, member(1, 10, false))]))
            .is_empty());
    }

    #[test]
    fn refuses_length_and_rate_without_remembering() {
        let mut chat = ChatState::new(0);
        assert!(!chat.refuse(1, "ok", "", 0));
        assert!(chat.refuse(1, "again", "", 9_999));
        assert!(!chat.refuse(1, "ok", "", 10_000));
        assert!(chat.refuse(1, &"界".repeat(MAX_CONTENT_CHARS + 1), "", 20_000));
        assert!(chat.refuse(1, "", &"x".repeat(MAX_EXTRA_CHARS + 1), 20_000));
        assert_eq!(
            "😀".repeat(MAX_CONTENT_CHARS).chars().count(),
            MAX_CONTENT_CHARS
        );
        assert_eq!(chat.history.len(), 0);
    }

    #[test]
    fn unicode_limit_is_scalar_count_and_refusals_leave_history_unchanged() {
        let mut chat = ChatState::new(0);
        assert!(!chat.refuse(1, &"😀".repeat(MAX_CONTENT_CHARS), "", 0));
        assert!(chat.refuse(2, &"😀".repeat(MAX_CONTENT_CHARS + 1), "", 0));
        let accepted = chat.remember(1, "4_1", 1, 10, "kept".into(), String::new(), 0);
        assert!(chat.refuse(1, &"x".repeat(MAX_CONTENT_CHARS + 1), "", 1));
        assert!(chat.refuse(1, "rate", "", 2));
        assert_eq!(chat.replay("4_1", 1, 10), vec![accepted]);
    }

    fn test_clip(samples: u32) -> Vec<u8> {
        let mut clip = Vec::with_capacity(VOICE_HEADER_SIZE + (samples as usize).div_ceil(2));
        clip.extend_from_slice(b"RO3A");
        clip.extend_from_slice(&[1, 1]);
        clip.extend_from_slice(&VOICE_SAMPLE_RATE.to_le_bytes()[..2]);
        clip.extend_from_slice(&samples.to_le_bytes());
        clip.extend_from_slice(&[0, 0, 0, 0]);
        clip.resize(VOICE_HEADER_SIZE + (samples as usize).div_ceil(2), 0);
        clip
    }

    fn test_upload(receive_id: &str, chat_type: u32, clip: &[u8]) -> VoiceUpload {
        parse_voice_upload(&upload_frame(receive_id, chat_type, clip)).unwrap()
    }

    fn upload_frame(receive_id: &str, chat_type: u32, clip: &[u8]) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&(receive_id.len() as u16).to_le_bytes());
        body.extend_from_slice(receive_id.as_bytes());
        body.extend_from_slice(&chat_type.to_le_bytes());
        body.extend_from_slice(&0u16.to_le_bytes());
        body.extend_from_slice(clip);
        body
    }

    #[test]
    fn voice_upload_and_capability_frames_match_upstream() {
        let answer = capability_answer(0x0102_0304_0506_0708);
        assert_eq!(answer[..3], [1, 1, DEFAULT_VOICE_SECONDS]);
        assert_eq!(
            u32::from_le_bytes(answer[3..7].try_into().unwrap()),
            VOICE_MAX_BYTES
        );
        assert_eq!(
            u64::from_le_bytes(answer[7..].try_into().unwrap()),
            0x0102_0304_0506_0708
        );
        assert!(capability_request(&[1, 2]));
        assert!(!capability_request(&[1, 1]));
        let clip = test_clip(8_000);
        let upload = test_upload("20", 1, &clip);
        assert_eq!(upload.receive_id, "20");
        assert_eq!(upload.chat_type, 1);
        assert_eq!(upload.clip, clip);
        assert_eq!(upload.duration, 1);
        assert!(parse_voice_upload(&upload_frame("", 1, &clip)).is_none());
        assert!(parse_voice_upload(&upload_frame("20", 1, &clip[..clip.len() - 1])).is_none());
        assert!(parse_voice_upload(&upload_frame("20", 1, &test_clip(4_000))).is_none());
        assert!(parse_voice_upload(&upload_frame("20", 1, &test_clip(248_001))).is_none());
        let id = "v1_0123456789abcdef";
        let frame = fetch_answer(FETCH_OK, id, Some(&clip));
        assert_eq!(frame[0], FETCH_OK);
        assert!(!parse_voice_fetch(&[id.len() as u8]).is_some());
        let mut request = vec![id.len() as u8];
        request.extend_from_slice(id.as_bytes());
        assert_eq!(parse_voice_fetch(&request), Some(id));
        assert_eq!(fetch_answer(FETCH_BUSY, id, None).len(), 2 + id.len());
    }

    #[test]
    fn voice_clips_are_listener_scoped_rate_limited_and_evicted() {
        let mut chat = ChatState::new(0);
        let clip = test_clip(8_000);
        let first = chat.store_voice("one", HashSet::from([10, 20]), clip.clone(), 0);
        assert_eq!(
            chat.voice_clip(&first, 10, 1),
            (FETCH_OK, Some(clip.as_slice()))
        );
        assert_eq!(chat.voice_clip(&first, 30, 1), (FETCH_FORBIDDEN, None));
        assert!(chat.voice_fetch_allowed(1, 0));
        assert!(!chat.voice_fetch_allowed(1, 9_999));
        assert!(chat.voice_fetch_allowed(1, 10_000));
        assert_eq!(
            chat.voice_clip(&first, 10, VOICE_CLIP_MS),
            (FETCH_MISSING, None)
        );
        chat.expire_voice(VOICE_CLIP_MS);
        assert_eq!(chat.voice.bytes, 0);
        let mut previous = first.clone();
        for _ in 0..VOICE_ACCOUNT_CLIPS {
            previous = chat.store_voice("one", HashSet::from([10]), clip.clone(), 0);
        }
        assert_eq!(chat.voice_clip(&first, 10, 0), (FETCH_MISSING, None));
        assert_eq!(
            chat.voice_clip(&previous, 10, 0),
            (FETCH_OK, Some(clip.as_slice()))
        );
        chat.leave_session(1);
        assert!(chat.voice_fetch_allowed(1, 10_001));
    }

    #[test]
    fn voice_recipients_require_membership_and_current_scene() {
        let mut chat = ChatState::new(0);
        chat.bind_role(20, 2);
        chat.join(1, "4_10111");
        chat.join(2, "4_10111");
        chat.join(3, "4_10111");
        chat.join(1, "3_7");
        let members = HashMap::from([
            (1, member(10111, 1, false)),
            (2, member(10111, 1, false)),
            (3, member(10111, 2, false)),
        ]);
        assert_eq!(
            chat.recipients_for(
                1,
                "4_10111",
                2,
                |_| true,
                VoiceRecipientContext {
                    role_id: 10,
                    scene: 10111,
                    generation: 1,
                    loading: false,
                    members: &members
                }
            ),
            Some(vec![1, 2])
        );
        assert_eq!(
            chat.recipients_for(
                1,
                "20",
                1,
                |_| true,
                VoiceRecipientContext {
                    role_id: 10,
                    scene: 10111,
                    generation: 1,
                    loading: false,
                    members: &members
                }
            ),
            Some(vec![1, 2])
        );
        assert_eq!(
            chat.recipients_for(
                1,
                "30",
                1,
                |_| true,
                VoiceRecipientContext {
                    role_id: 10,
                    scene: 10111,
                    generation: 1,
                    loading: false,
                    members: &members
                }
            ),
            None
        );
        assert_eq!(
            chat.recipients_for(
                1,
                "3_7",
                2,
                |_| false,
                VoiceRecipientContext {
                    role_id: 10,
                    scene: 10111,
                    generation: 1,
                    loading: false,
                    members: &members
                }
            ),
            Some(Vec::new())
        );
        assert_eq!(
            chat.recipients_for(
                1,
                "4_20222",
                2,
                |_| true,
                VoiceRecipientContext {
                    role_id: 10,
                    scene: 10111,
                    generation: 1,
                    loading: false,
                    members: &members
                }
            ),
            None
        );
        assert_eq!(
            chat.recipients_for(
                1,
                "4_10111",
                2,
                |_| true,
                VoiceRecipientContext {
                    role_id: 10,
                    scene: 10111,
                    generation: 1,
                    loading: true,
                    members: &members
                }
            ),
            None
        );
    }
}

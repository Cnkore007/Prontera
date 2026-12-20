//! FriendService micro RPCs and the process-local active-role/push registry.
//!
//! Friend writes keep both directions and pending applications in one SQLite
//! transaction. The same active-role and push registry is shared with MailService.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use prost::Message;
use rmpv::Value;
use ro3_db::social::FriendStore;
use ro3_db::RoleStore;
use ro3_proto::phonest::MsPush;

use crate::mail::MailService;
use crate::msgpack::{fail, key, map_get, ret};
use crate::MicroConnection;

pub const FRIEND_SERVICE: &str = "FriendService";
pub const MAX_FRIENDS: usize = 500;
pub const MAX_APPLICANTS: usize = 50;
pub const FRAME_MICRO_PUSH: u16 = 35;

const TID_NO_DOCUMENT: &str = "TID_NO_DOCUMENT";
const TID_APPLY_DUPLICATE: &str = "TID_MS_FRIEND_APPLY_ALREADY_IN_APPLICATIONS";
const TID_APPLY_ALREADY_FRIENDS: &str = "TID_MS_FRIEND_APPLY_ALREADY_IN_FRIENDS";
const TID_APPLY_FRIEND_FULL: &str = "TID_MS_FRIEND_APPLY_FRIEND_FULL";
const TID_APPLY_APPLICANT_FULL: &str = "TID_MS_FRIEND_APPLY_APPLICANT_FULL";
const TID_ACCEPT_NOT_IN: &str = "TID_MS_FRIEND_ACCEPT_APPLICANT_NOT_IN";
const TID_ACCEPT_FULL_SELF: &str = "TID_MS_FRIEND_ACCEPT_FRIEND_FULL_SELF";
const TID_ACCEPT_FULL_OTHER: &str = "TID_MS_FRIEND_ACCEPT_FRIEND_FULL_OTHER";

static NEXT_PUSH_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug)]
struct PendingPush {
    service: String,
    method: String,
    params: Value,
}

/// Latest encrypted MicroGate connection for an account. Registration is by
/// connection id so a stale connection cannot remove its successor.
#[derive(Clone, Default)]
pub struct PushHub {
    connections: Arc<Mutex<HashMap<String, (u64, ro3_net::ChannelHandle)>>>,
    pending: Arc<Mutex<HashMap<String, Vec<PendingPush>>>>,
}

impl PushHub {
    pub fn register(&self, account: String, connection_id: u64, channel: ro3_net::ChannelHandle) {
        self.connections
            .lock()
            .insert(account.clone(), (connection_id, channel.clone()));
        if channel.is_open() && channel.is_encrypted() {
            let pending = self.pending.lock().remove(&account).unwrap_or_default();
            for notice in pending {
                self.push(&account, &notice.service, &notice.method, notice.params);
            }
        }
    }

    pub fn unregister(&self, account: &str, connection_id: u64) {
        let mut connections = self.connections.lock();
        if connections.get(account).map(|entry| entry.0) == Some(connection_id) {
            connections.remove(account);
        }
    }

    pub fn push(&self, account: &str, service: &str, method: &str, params: Value) -> bool {
        if !matches!(params, Value::Array(ref items) if !items.is_empty())
            && !matches!(params, Value::Map(_))
        {
            return false;
        }
        let mut connections = self.connections.lock();
        let Some((id, channel)) = connections.get(account) else {
            self.queue_pending(account, service, method, params);
            return false;
        };
        if !channel.is_open() || !channel.is_encrypted() {
            if !channel.is_open() {
                connections.remove(account);
            }
            self.queue_pending(account, service, method, params);
            return false;
        }
        let uuid = format!(
            "{:016x}{:016x}",
            now_nanos() as u64,
            NEXT_PUSH_ID.fetch_add(1, Ordering::Relaxed)
        );
        let push = MsPush {
            org_type: Some("WORLD".into()),
            ep_ids: vec![],
            msg_uuid: Some(uuid),
            service: service.into(),
            method: method.into(),
            params: Some(crate::msgpack::encode(&params)),
            server_id: None,
            to_client: None,
        };
        channel.send(FRAME_MICRO_PUSH, push.encode_to_vec());
        if !channel.is_open() {
            let current_id = *id;
            if connections.get(account).map(|entry| entry.0) == Some(current_id) {
                connections.remove(account);
            }
            self.queue_pending(account, service, method, params);
            return false;
        }
        true
    }

    fn queue_pending(&self, account: &str, service: &str, method: &str, params: Value) {
        let mut pending = self.pending.lock();
        let notices = pending.entry(account.to_string()).or_default();
        if let Some(existing) = notices
            .iter_mut()
            .find(|notice| notice.service == service && notice.method == method)
        {
            existing.params = params;
        } else {
            notices.push(PendingPush {
                service: service.into(),
                method: method.into(),
                params,
            });
        }
    }
}

fn now_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActiveRole {
    pub session_id: u64,
    pub role_id: i64,
}

/// Single-process shared active-role registry. Session tokens prevent stale
/// disconnects from removing a newer binding for the same account or role.
#[derive(Clone, Default)]
pub struct ActiveRoles {
    by_account: Arc<Mutex<HashMap<String, ActiveRole>>>,
    by_role: Arc<Mutex<HashMap<i64, (String, ActiveRole)>>>,
}

impl ActiveRoles {
    pub fn role_for_account(&self, account: &str) -> Option<i64> {
        self.by_account
            .lock()
            .get(account)
            .map(|entry| entry.role_id)
    }

    pub fn account_for_role(&self, role: i64) -> Option<String> {
        self.by_role.lock().get(&role).map(|entry| entry.0.clone())
    }

    /// Returns true only when the account/role/session binding changes.
    pub fn bind(&self, session_id: u64, account: String, role_id: i64) -> bool {
        let next = ActiveRole {
            session_id,
            role_id,
        };
        let mut accounts = self.by_account.lock();
        let mut roles = self.by_role.lock();
        if accounts.get(&account).copied() == Some(next) {
            return false;
        }
        if let Some(previous) = accounts.insert(account.clone(), next) {
            if roles.get(&previous.role_id).map(|entry| entry.1) == Some(previous) {
                roles.remove(&previous.role_id);
            }
        }
        roles.insert(role_id, (account, next));
        true
    }

    /// Returns true only when both session and role still match.
    pub fn unbind(&self, session_id: u64, account: &str, role_id: i64) -> bool {
        let expected = ActiveRole {
            session_id,
            role_id,
        };
        let mut accounts = self.by_account.lock();
        if accounts.get(account).copied() != Some(expected) {
            return false;
        }
        accounts.remove(account);
        let mut roles = self.by_role.lock();
        if roles.get(&role_id).map(|entry| entry.1) == Some(expected) {
            roles.remove(&role_id);
        }
        true
    }
}

/// Shared friend service state. Writes hold one async mutex across validation
/// and the durable transaction, making duplicate apply deterministic.
pub struct SocialState {
    pub friends: FriendStore,
    pub roles: Arc<RoleStore>,
    pub active: ActiveRoles,
    pub pushes: PushHub,
    pub mail: MailService,
    write_lock: tokio::sync::Mutex<()>,
}

impl SocialState {
    pub fn new(db: Arc<ro3_db::Db>, roles: Arc<RoleStore>) -> Self {
        let active = ActiveRoles::default();
        let pushes = PushHub::default();
        let mail = MailService::new(db.clone(), roles.clone(), active.clone(), pushes.clone());
        Self {
            friends: FriendStore::new(db),
            roles,
            active,
            pushes,
            mail,
            write_lock: tokio::sync::Mutex::new(()),
        }
    }

    pub fn with_game_data(self, data: Arc<ro3_data::GameData>) -> Self {
        self.mail.set_game_data(data);
        self
    }

    pub async fn presence_changed(&self, role_id: i64, online: bool) {
        let Ok(friends) = self.friends.friends(role_id).await else {
            return;
        };
        for friend in friends {
            if let Some(account) = self.active.account_for_role(friend) {
                self.pushes.push(
                    &account,
                    FRIEND_SERVICE,
                    "onFriendSyncStatus",
                    Value::Array(vec![Value::Map(vec![
                        (key("Uid"), Value::String(role_id.to_string().into())),
                        (
                            key("Status"),
                            Value::String(if online { "online" } else { "offline" }.into()),
                        ),
                    ])]),
                );
            }
        }
    }

    pub async fn bind_role(&self, session_id: u64, account: String, role_id: i64) {
        if self.active.bind(session_id, account, role_id) {
            self.presence_changed(role_id, true).await;
            if let Err(error) = self.mail.notify_pending(role_id).await {
                tracing::warn!(%error, role_id, "mail login notification failed");
            }
        }
    }

    pub async fn unbind_role(&self, session_id: u64, account: &str, role_id: i64) {
        if self.active.unbind(session_id, account, role_id) {
            self.presence_changed(role_id, false).await;
        }
    }

    pub async fn invoke(
        &self,
        conn: &MicroConnection,
        method: &str,
        params: &Value,
    ) -> Result<Value, String> {
        let account = conn.account().ok_or_else(|| "not verified".to_string())?;
        let role = self
            .active
            .role_for_account(&account)
            .ok_or_else(|| "no selected role".to_string())?;
        if uid(params, "Uid") != Some(role) {
            return Ok(fail("role mismatch"));
        }
        match method {
            "fetchFriendsInfo" => self.fetch_friends_info(role).await,
            "fetchApplicants" => {
                let applicants = self.friends.applicants(role).await.map_err(db_error)?;
                Ok(ok(vec![("Applicants", uid_rows(&applicants))]))
            }
            "apply" | "accept" | "refuse" | "remove" => {
                let _write = self.write_lock.lock().await;
                if conn.account().as_deref() != Some(account.as_str())
                    || self.active.role_for_account(&account) != Some(role)
                {
                    return Ok(fail("no selected role"));
                }
                match method {
                    "apply" => self.apply(role, uid(params, "Target")).await,
                    "accept" => self.accept(role, uid(params, "Applicant")).await,
                    "refuse" => self.refuse(role, uid(params, "Applicant")).await,
                    "remove" => self.remove(role, uid(params, "Target")).await,
                    _ => unreachable!(),
                }
            }
            _ => Ok(fail("unknown method")),
        }
    }

    async fn fetch_friends_info(&self, role: i64) -> Result<Value, String> {
        let friends = self.friends.friends(role).await.map_err(db_error)?;
        let relation_data = friends
            .iter()
            .map(|friend| {
                Value::Map(vec![
                    (key("Uid"), Value::String(friend.to_string().into())),
                    (key("DataMap"), Value::Map(vec![])),
                ])
            })
            .collect();
        Ok(ok(vec![
            ("Friends", uid_rows(&friends)),
            ("Blacklist", Value::Array(vec![])),
            ("BeBlacklist", Value::Array(vec![])),
            ("RelationData", Value::Array(relation_data)),
        ]))
    }

    async fn apply(&self, role: i64, target: Option<i64>) -> Result<Value, String> {
        let Some(target) = target else {
            return Ok(fail(TID_NO_DOCUMENT));
        };
        if target == role {
            return Ok(fail(TID_NO_DOCUMENT));
        }
        if self.roles.get(target).await.map_err(db_error)?.is_none() {
            return Ok(fail(TID_NO_DOCUMENT));
        }
        if self
            .friends
            .are_friends(role, target)
            .await
            .map_err(db_error)?
        {
            return Ok(fail(TID_APPLY_ALREADY_FRIENDS));
        }
        if self
            .friends
            .has_applied(target, role)
            .await
            .map_err(db_error)?
        {
            return Ok(fail(TID_APPLY_DUPLICATE));
        }
        if self.friends.friends(role).await.map_err(db_error)?.len() >= MAX_FRIENDS {
            return Ok(fail(TID_APPLY_FRIEND_FULL));
        }
        if self
            .friends
            .applicants(target)
            .await
            .map_err(db_error)?
            .len()
            >= MAX_APPLICANTS
        {
            return Ok(fail(TID_APPLY_APPLICANT_FULL));
        }
        self.friends
            .apply(target, role, now_secs())
            .await
            .map_err(db_error)?;
        self.push_to_role(
            target,
            "onFriendApply",
            Value::Array(vec![Value::String(role.to_string().into())]),
        );
        Ok(ok(vec![]))
    }

    async fn accept(&self, role: i64, applicant: Option<i64>) -> Result<Value, String> {
        let Some(applicant) = applicant else {
            return Ok(fail(TID_ACCEPT_NOT_IN));
        };
        if !self
            .friends
            .has_applied(role, applicant)
            .await
            .map_err(db_error)?
        {
            return Ok(fail(TID_ACCEPT_NOT_IN));
        }
        if self.friends.friends(role).await.map_err(db_error)?.len() >= MAX_FRIENDS {
            return Ok(fail(TID_ACCEPT_FULL_SELF));
        }
        if self
            .friends
            .friends(applicant)
            .await
            .map_err(db_error)?
            .len()
            >= MAX_FRIENDS
        {
            return Ok(fail(TID_ACCEPT_FULL_OTHER));
        }
        self.friends
            .link(role, applicant, now_secs())
            .await
            .map_err(db_error)?;
        self.push_to_role(
            applicant,
            "onFriendAccept",
            Value::Array(vec![Value::String(role.to_string().into())]),
        );
        Ok(ok(vec![(
            "Applicant",
            Value::String(applicant.to_string().into()),
        )]))
    }

    async fn refuse(&self, role: i64, applicant: Option<i64>) -> Result<Value, String> {
        let Some(applicant) = applicant else {
            return Ok(fail(TID_ACCEPT_NOT_IN));
        };
        self.friends
            .remove_application(role, applicant)
            .await
            .map_err(db_error)?;
        Ok(ok(vec![(
            "Applicant",
            Value::String(applicant.to_string().into()),
        )]))
    }

    async fn remove(&self, role: i64, target: Option<i64>) -> Result<Value, String> {
        let Some(target) = target else {
            return Ok(fail(TID_NO_DOCUMENT));
        };
        let had_link = self
            .friends
            .are_friends(role, target)
            .await
            .map_err(db_error)?
            || self
                .friends
                .are_friends(target, role)
                .await
                .map_err(db_error)?;
        self.friends.unlink(role, target).await.map_err(db_error)?;
        if had_link {
            self.push_to_role(
                target,
                "onFriendRemove",
                Value::Array(vec![Value::String(role.to_string().into())]),
            );
        }
        Ok(ok(vec![(
            "Target",
            Value::String(target.to_string().into()),
        )]))
    }

    fn push_to_role(&self, role: i64, method: &str, params: Value) {
        if let Some(account) = self.active.account_for_role(role) {
            self.pushes.push(&account, FRIEND_SERVICE, method, params);
        }
    }
}

/// Process-wide state shared by the MicroGate and the world loop.
///
/// Keying the registry by the database handle keeps isolated test/server
/// instances from sharing friend rows while all clones of one database still
/// share the same active-role registry.
pub fn shared_state(db: Arc<ro3_db::Db>, roles: Arc<RoleStore>) -> Arc<SocialState> {
    use std::sync::{Mutex, OnceLock, Weak};

    static SHARED: OnceLock<Mutex<HashMap<usize, Weak<SocialState>>>> = OnceLock::new();
    let key = Arc::as_ptr(&db) as usize;
    let mut states = SHARED
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(state) = states.get(&key).and_then(Weak::upgrade) {
        return state;
    }
    let state = Arc::new(SocialState::new(db, roles));
    states.insert(key, Arc::downgrade(&state));
    state
}

pub fn shared_state_with_data(
    db: Arc<ro3_db::Db>,
    roles: Arc<RoleStore>,
    data: Arc<ro3_data::GameData>,
) -> Arc<SocialState> {
    let state = shared_state(db, roles);
    state.mail.set_game_data(data);
    state
}

fn ok(entries: Vec<(&str, Value)>) -> Value {
    let mut entries: Vec<(Value, Value)> = entries
        .into_iter()
        .map(|(name, value)| (key(name), value))
        .collect();
    entries.insert(0, (key("Ret"), ret(true, "")));
    Value::Map(entries)
}

fn uid_rows(ids: &[i64]) -> Value {
    Value::Array(
        ids.iter()
            .map(|id| Value::Map(vec![(key("uid"), Value::String(id.to_string().into()))]))
            .collect(),
    )
}

fn uid(value: &Value, name: &str) -> Option<i64> {
    let value = map_get(value, name)?;
    match value {
        Value::String(text) => text.as_str()?.parse().ok(),
        Value::Integer(number) => i64::try_from(number.as_u64()?)
            .ok()
            .or_else(|| number.as_i64()),
        _ => None,
    }
    .filter(|id| *id > 0)
}

fn db_error(error: ro3_db::DbError) -> String {
    error.to_string()
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ro3_net::Outbound;
    use tokio::sync::mpsc;

    #[test]
    fn friend_uid_accepts_string_and_integer_rejects_malformed() {
        assert_eq!(
            uid(
                &Value::Map(vec![(key("Uid"), Value::String("42".into()))]),
                "Uid"
            ),
            Some(42)
        );
        assert_eq!(
            uid(
                &Value::Map(vec![(key("Uid"), Value::Integer(42.into()))]),
                "Uid"
            ),
            Some(42)
        );
        for value in [
            Value::Nil,
            Value::String("-1".into()),
            Value::String("x".into()),
            Value::Integer((-1).into()),
        ] {
            assert_eq!(uid(&Value::Map(vec![(key("Uid"), value)]), "Uid"), None);
        }
    }

    #[test]
    fn active_role_bind_is_idempotent_and_stale_unbind_is_ignored() {
        let active = ActiveRoles::default();
        assert!(active.bind(1, "alice".into(), 10));
        assert!(!active.bind(1, "alice".into(), 10));
        assert!(active.bind(2, "alice".into(), 11));
        assert!(!active.unbind(1, "alice", 10));
        assert_eq!(active.role_for_account("alice"), Some(11));
        assert!(active.unbind(2, "alice", 11));
        assert_eq!(active.role_for_account("alice"), None);
    }

    #[tokio::test]
    async fn push_hub_newest_connection_wins_and_stale_unregister_is_safe() {
        let hub = PushHub::default();
        let (old_tx, _old_rx) = mpsc::channel(8);
        let old = ro3_net::ChannelHandle::test_channel(old_tx);
        let (new_tx, mut new_rx) = mpsc::channel(8);
        let new = ro3_net::ChannelHandle::test_channel(new_tx);
        hub.register("alice".into(), old.id(), old.clone());
        hub.register("alice".into(), new.id(), new.clone());
        hub.unregister("alice", old.id());
        new.enable_encryption(vec![7; 16]);
        assert!(hub.push(
            "alice",
            FRIEND_SERVICE,
            "onFriendApply",
            Value::Array(vec![Value::String("10".into())])
        ));
        assert!(matches!(
            new_rx.recv().await.unwrap(),
            Outbound::EnableEncryption(_)
        ));
        let Outbound::Frame { index, body, .. } = new_rx.recv().await.unwrap() else {
            panic!("expected MsPush frame");
        };
        assert_eq!(index, FRAME_MICRO_PUSH);
        let push = MsPush::decode(body.as_ref()).unwrap();
        assert_eq!(push.org_type.as_deref(), Some("WORLD"));
        assert_eq!(push.service, FRIEND_SERVICE);
        assert_eq!(push.method, "onFriendApply");
        assert_eq!(push.msg_uuid.as_deref().map(|value| value.len()), Some(32));
        assert!(push.ep_ids.is_empty());
        let params = crate::msgpack::decode(push.params.as_deref().unwrap_or_default()).unwrap();
        assert!(matches!(params, Value::Array(items) if !items.is_empty()));
    }
}

#[cfg(test)]
mod spec_tests {
    use super::*;
    use ro3_db::{Db, DbConfig, NewRole, Spawn};
    use ro3_net::Outbound;
    use std::path::PathBuf;
    use tokio::sync::mpsc;

    static NEXT_ROOT: AtomicU64 = AtomicU64::new(1);

    struct Fixture {
        _root: PathBuf,
        state: Arc<SocialState>,
        alice: i64,
        bob: i64,
        alice_conn: MicroConnection,
        bob_conn: MicroConnection,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self._root);
        }
    }

    async fn fixture() -> Fixture {
        let root = std::env::temp_dir().join(format!(
            "ro3-friend-spec-{}-{}",
            std::process::id(),
            NEXT_ROOT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&root).unwrap();
        let db = Arc::new(Db::open(DbConfig::new(root.join("prontera.db"))).unwrap());
        let roles = Arc::new(RoleStore::new(db, 6));
        let alice = roles
            .create(NewRole {
                account: "alice",
                area: 1,
                name: "Alice",
                sex: 1,
                career: 1000,
                hair: 7,
                spawn: Spawn {
                    scene_entry: 10111,
                    x: 1.0,
                    y: 2.0,
                    z: 3.0,
                    face: 0.0,
                },
            })
            .await
            .unwrap()
            .id;
        let bob = roles
            .create(NewRole {
                account: "bob",
                area: 1,
                name: "Bob",
                sex: 1,
                career: 1000,
                hair: 7,
                spawn: Spawn {
                    scene_entry: 10111,
                    x: 1.0,
                    y: 2.0,
                    z: 3.0,
                    face: 0.0,
                },
            })
            .await
            .unwrap()
            .id;
        let state = Arc::new(SocialState::new(roles.db().clone(), roles));
        Fixture {
            _root: root,
            state,
            alice,
            bob,
            alice_conn: connection(1, Some("alice")),
            bob_conn: connection(2, Some("bob")),
        }
    }

    fn connection(id: u64, account: Option<&str>) -> MicroConnection {
        MicroConnection {
            id,
            remote: "127.0.0.1:9000".parse().unwrap(),
            session: Arc::new(Mutex::new(crate::services::MicroSessionData {
                account: account.map(str::to_string),
                ..Default::default()
            })),
        }
    }

    fn params(uid: i64, extra: &[(&str, Value)]) -> Value {
        let mut values = vec![(key("Uid"), Value::String(uid.to_string().into()))];
        values.extend(extra.iter().map(|(name, value)| (key(name), value.clone())));
        Value::Map(values)
    }

    async fn encrypted_channel() -> (ro3_net::ChannelHandle, mpsc::Receiver<Outbound>) {
        let (tx, mut rx) = mpsc::channel(32);
        let channel = ro3_net::ChannelHandle::test_channel(tx);
        channel.enable_encryption(vec![7; 16]);
        assert!(matches!(rx.try_recv(), Ok(Outbound::EnableEncryption(_))));
        (channel, rx)
    }

    async fn next_push(rx: &mut mpsc::Receiver<Outbound>) -> (MsPush, Value) {
        loop {
            let Outbound::Frame { index, body, .. } = rx.recv().await.unwrap() else {
                continue;
            };
            if index != FRAME_MICRO_PUSH {
                continue;
            }
            let push = MsPush::decode(body.as_ref()).unwrap();
            let values = crate::msgpack::decode(push.params.as_deref().unwrap()).unwrap();
            return (push, values);
        }
    }

    fn assert_no_push(rx: &mut mpsc::Receiver<Outbound>) {
        assert!(rx.try_recv().is_err(), "unexpected push");
    }

    async fn application_count(state: &SocialState, target: i64, applicant: i64) -> i64 {
        let db = state.roles.db().clone();
        db.read(move |conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM friend_application WHERE target=?1 AND applicant=?2",
                rusqlite::params![target, applicant],
                |row| row.get(0),
            )
            .map_err(ro3_db::DbError::from)
        })
        .await
        .unwrap()
    }

    async fn link_count(state: &SocialState, owner: i64, other: i64) -> i64 {
        let db = state.roles.db().clone();
        db.read(move |conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM friend_link WHERE owner=?1 AND other=?2",
                rusqlite::params![owner, other],
                |row| row.get(0),
            )
            .map_err(ro3_db::DbError::from)
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn friend_service_requires_verified_account_and_selected_role() {
        let fixture = fixture().await;
        let unverified = connection(9, None);
        assert_eq!(
            fixture
                .state
                .invoke(&unverified, "apply", &params(fixture.alice, &[]))
                .await,
            Err("not verified".into())
        );
        assert_eq!(
            fixture
                .state
                .invoke(&fixture.alice_conn, "apply", &params(fixture.alice, &[]))
                .await,
            Err("no selected role".into())
        );
        assert_eq!(
            application_count(&fixture.state, fixture.alice, fixture.bob).await,
            0
        );
    }

    #[tokio::test]
    async fn friend_service_rejects_uid_mismatch_without_write_or_push() {
        let fixture = fixture().await;
        fixture
            .state
            .bind_role(1, "alice".into(), fixture.alice)
            .await;
        let (_channel, mut rx) = encrypted_channel().await;
        fixture.state.pushes.register("bob".into(), 2, _channel);
        let reply = fixture
            .state
            .invoke(
                &fixture.alice_conn,
                "apply",
                &params(
                    fixture.bob,
                    &[("Target", Value::Integer(fixture.bob.into()))],
                ),
            )
            .await
            .unwrap();
        assert_eq!(map_get(&reply, "Ret"), Some(&ret(false, "role mismatch")));
        assert_eq!(
            application_count(&fixture.state, fixture.alice, fixture.bob).await,
            0
        );
        assert_no_push(&mut rx);
    }

    #[tokio::test]
    async fn apply_commits_before_push_and_uses_frame35_array() {
        let fixture = fixture().await;
        fixture
            .state
            .bind_role(1, "alice".into(), fixture.alice)
            .await;
        fixture.state.bind_role(2, "bob".into(), fixture.bob).await;
        let (channel, mut rx) = encrypted_channel().await;
        fixture.state.pushes.register("bob".into(), 2, channel);
        let reply = fixture
            .state
            .invoke(
                &fixture.alice_conn,
                "apply",
                &params(
                    fixture.alice,
                    &[("Target", Value::Integer(fixture.bob.into()))],
                ),
            )
            .await
            .unwrap();
        assert_eq!(map_get(&reply, "Ret"), Some(&ret(true, "")));
        assert_eq!(
            application_count(&fixture.state, fixture.bob, fixture.alice).await,
            1
        );
        let (push, values) = next_push(&mut rx).await;
        assert_eq!(push.method, "onFriendApply");
        assert_eq!(
            values,
            Value::Array(vec![Value::String(fixture.alice.to_string().into())])
        );
    }

    #[tokio::test]
    async fn apply_duplicate_returns_exact_tid_and_pushes_nothing() {
        let fixture = fixture().await;
        fixture
            .state
            .bind_role(1, "alice".into(), fixture.alice)
            .await;
        fixture.state.bind_role(2, "bob".into(), fixture.bob).await;
        let (channel, mut rx) = encrypted_channel().await;
        fixture.state.pushes.register("bob".into(), 2, channel);
        let request = params(
            fixture.alice,
            &[("Target", Value::Integer(fixture.bob.into()))],
        );
        fixture
            .state
            .invoke(&fixture.alice_conn, "apply", &request)
            .await
            .unwrap();
        next_push(&mut rx).await;
        let db = fixture.state.roles.db().clone();
        let target = fixture.bob;
        let applicant = fixture.alice;
        let before = db
            .read(move |conn| {
                conn.query_row(
                    "SELECT created FROM friend_application WHERE target=?1 AND applicant=?2",
                    rusqlite::params![target, applicant],
                    |row| row.get::<_, i64>(0),
                )
                .map_err(ro3_db::DbError::from)
            })
            .await
            .unwrap();
        let reply = fixture
            .state
            .invoke(&fixture.alice_conn, "apply", &request)
            .await
            .unwrap();
        assert_eq!(
            map_get(&reply, "Ret"),
            Some(&ret(false, TID_APPLY_DUPLICATE))
        );
        let after = db
            .read(move |conn| {
                conn.query_row(
                    "SELECT created FROM friend_application WHERE target=?1 AND applicant=?2",
                    rusqlite::params![target, applicant],
                    |row| row.get::<_, i64>(0),
                )
                .map_err(ro3_db::DbError::from)
            })
            .await
            .unwrap();
        assert_eq!(before, after);
        assert_no_push(&mut rx);
    }

    #[tokio::test]
    async fn apply_self_or_missing_target_returns_tid_no_document() {
        let fixture = fixture().await;
        fixture
            .state
            .bind_role(1, "alice".into(), fixture.alice)
            .await;
        for target in [fixture.alice, 999_999] {
            let reply = fixture
                .state
                .invoke(
                    &fixture.alice_conn,
                    "apply",
                    &params(fixture.alice, &[("Target", Value::Integer(target.into()))]),
                )
                .await
                .unwrap();
            assert_eq!(map_get(&reply, "Ret"), Some(&ret(false, TID_NO_DOCUMENT)));
        }
        assert_eq!(
            application_count(&fixture.state, fixture.bob, fixture.alice).await,
            0
        );
    }

    #[tokio::test]
    async fn apply_enforces_friend_and_applicant_limits() {
        let fixture = fixture().await;
        fixture
            .state
            .bind_role(1, "alice".into(), fixture.alice)
            .await;
        let db = fixture.state.roles.db().clone();
        let alice = fixture.alice;
        db.write(move |conn| {
            for other in 1_000..1_500 {
                conn.execute(
                    "INSERT INTO friend_link(owner,other,since,intimacy) VALUES(?1,?2,0,0)",
                    rusqlite::params![alice, other],
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
        let request = params(
            fixture.alice,
            &[("Target", Value::Integer(fixture.bob.into()))],
        );
        let reply = fixture
            .state
            .invoke(&fixture.alice_conn, "apply", &request)
            .await
            .unwrap();
        assert_eq!(
            map_get(&reply, "Ret"),
            Some(&ret(false, TID_APPLY_FRIEND_FULL))
        );
        let bob = fixture.bob;
        db.write(move |conn| {
            conn.execute(
                "DELETE FROM friend_link WHERE owner=?1",
                rusqlite::params![alice],
            )?;
            for applicant in 2_000..2_050 {
                conn.execute(
                    "INSERT INTO friend_application(target,applicant,created) VALUES(?1,?2,0)",
                    rusqlite::params![bob, applicant],
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
        let reply = fixture
            .state
            .invoke(&fixture.alice_conn, "apply", &request)
            .await
            .unwrap();
        assert_eq!(
            map_get(&reply, "Ret"),
            Some(&ret(false, TID_APPLY_APPLICANT_FULL))
        );
    }

    #[tokio::test]
    async fn accept_links_both_directions_clears_applications_and_pushes_once() {
        let fixture = fixture().await;
        fixture
            .state
            .bind_role(1, "alice".into(), fixture.alice)
            .await;
        fixture.state.bind_role(2, "bob".into(), fixture.bob).await;
        fixture
            .state
            .friends
            .apply(fixture.bob, fixture.alice, 1)
            .await
            .unwrap();
        fixture
            .state
            .friends
            .apply(fixture.alice, fixture.bob, 2)
            .await
            .unwrap();
        let (channel, mut rx) = encrypted_channel().await;
        fixture.state.pushes.register("alice".into(), 1, channel);
        let reply = fixture
            .state
            .invoke(
                &fixture.bob_conn,
                "accept",
                &params(
                    fixture.bob,
                    &[("Applicant", Value::Integer(fixture.alice.into()))],
                ),
            )
            .await
            .unwrap();
        assert_eq!(
            map_get(&reply, "Applicant"),
            Some(&Value::String(fixture.alice.to_string().into()))
        );
        assert_eq!(
            link_count(&fixture.state, fixture.alice, fixture.bob).await,
            1
        );
        assert_eq!(
            link_count(&fixture.state, fixture.bob, fixture.alice).await,
            1
        );
        assert_eq!(
            application_count(&fixture.state, fixture.bob, fixture.alice).await,
            0
        );
        assert_eq!(
            application_count(&fixture.state, fixture.alice, fixture.bob).await,
            0
        );
        let (push, values) = next_push(&mut rx).await;
        assert_eq!(push.method, "onFriendAccept");
        assert_eq!(
            values,
            Value::Array(vec![Value::String(fixture.bob.to_string().into())])
        );
        assert_no_push(&mut rx);
    }

    #[tokio::test]
    async fn accept_without_application_returns_exact_tid() {
        let fixture = fixture().await;
        fixture.state.bind_role(2, "bob".into(), fixture.bob).await;
        let reply = fixture
            .state
            .invoke(
                &fixture.bob_conn,
                "accept",
                &params(
                    fixture.bob,
                    &[("Applicant", Value::Integer(fixture.alice.into()))],
                ),
            )
            .await
            .unwrap();
        assert_eq!(map_get(&reply, "Ret"), Some(&ret(false, TID_ACCEPT_NOT_IN)));
        assert_eq!(
            link_count(&fixture.state, fixture.alice, fixture.bob).await,
            0
        );
    }

    #[tokio::test]
    async fn accept_enforces_both_friend_caps() {
        let fixture = fixture().await;
        fixture.state.bind_role(2, "bob".into(), fixture.bob).await;
        fixture
            .state
            .friends
            .apply(fixture.bob, fixture.alice, 1)
            .await
            .unwrap();
        let db = fixture.state.roles.db().clone();
        let bob = fixture.bob;
        db.write(move |conn| {
            for other in 1_000..1_500 {
                conn.execute(
                    "INSERT INTO friend_link(owner,other,since,intimacy) VALUES(?1,?2,0,0)",
                    rusqlite::params![bob, other],
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
        let request = params(
            fixture.bob,
            &[("Applicant", Value::Integer(fixture.alice.into()))],
        );
        let reply = fixture
            .state
            .invoke(&fixture.bob_conn, "accept", &request)
            .await
            .unwrap();
        assert_eq!(
            map_get(&reply, "Ret"),
            Some(&ret(false, TID_ACCEPT_FULL_SELF))
        );
        db.write(move |conn| {
            conn.execute(
                "DELETE FROM friend_link WHERE owner=?1",
                rusqlite::params![bob],
            )?;
            for other in 2_000..2_500 {
                conn.execute(
                    "INSERT INTO friend_link(owner,other,since,intimacy) VALUES(?1,?2,0,0)",
                    rusqlite::params![fixture.alice, other],
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
        let reply = fixture
            .state
            .invoke(&fixture.bob_conn, "accept", &request)
            .await
            .unwrap();
        assert_eq!(
            map_get(&reply, "Ret"),
            Some(&ret(false, TID_ACCEPT_FULL_OTHER))
        );
    }

    #[tokio::test]
    async fn refuse_removes_only_directional_application_and_never_pushes() {
        let fixture = fixture().await;
        fixture.state.bind_role(2, "bob".into(), fixture.bob).await;
        fixture
            .state
            .friends
            .apply(fixture.bob, fixture.alice, 1)
            .await
            .unwrap();
        fixture
            .state
            .friends
            .apply(fixture.alice, fixture.bob, 2)
            .await
            .unwrap();
        let (_channel, mut rx) = encrypted_channel().await;
        fixture.state.pushes.register("alice".into(), 1, _channel);
        let reply = fixture
            .state
            .invoke(
                &fixture.bob_conn,
                "refuse",
                &params(
                    fixture.bob,
                    &[("Applicant", Value::Integer(fixture.alice.into()))],
                ),
            )
            .await
            .unwrap();
        assert_eq!(
            map_get(&reply, "Applicant"),
            Some(&Value::String(fixture.alice.to_string().into()))
        );
        assert_eq!(
            application_count(&fixture.state, fixture.bob, fixture.alice).await,
            0
        );
        assert_eq!(
            application_count(&fixture.state, fixture.alice, fixture.bob).await,
            1
        );
        assert_no_push(&mut rx);
    }

    #[tokio::test]
    async fn remove_unlinks_both_directions_and_pushes_target_once() {
        let fixture = fixture().await;
        fixture
            .state
            .bind_role(1, "alice".into(), fixture.alice)
            .await;
        fixture.state.bind_role(2, "bob".into(), fixture.bob).await;
        fixture
            .state
            .friends
            .link(fixture.alice, fixture.bob, 1)
            .await
            .unwrap();
        let (channel, mut rx) = encrypted_channel().await;
        fixture.state.pushes.register("bob".into(), 2, channel);
        let reply = fixture
            .state
            .invoke(
                &fixture.alice_conn,
                "remove",
                &params(
                    fixture.alice,
                    &[("Target", Value::Integer(fixture.bob.into()))],
                ),
            )
            .await
            .unwrap();
        assert_eq!(
            map_get(&reply, "Target"),
            Some(&Value::String(fixture.bob.to_string().into()))
        );
        assert_eq!(
            link_count(&fixture.state, fixture.alice, fixture.bob).await,
            0
        );
        assert_eq!(
            link_count(&fixture.state, fixture.bob, fixture.alice).await,
            0
        );
        let (push, values) = next_push(&mut rx).await;
        assert_eq!(push.method, "onFriendRemove");
        assert_eq!(
            values,
            Value::Array(vec![Value::String(fixture.alice.to_string().into())])
        );
        assert_no_push(&mut rx);
        let repeated = fixture
            .state
            .invoke(
                &fixture.alice_conn,
                "remove",
                &params(
                    fixture.alice,
                    &[("Target", Value::Integer(fixture.bob.into()))],
                ),
            )
            .await
            .unwrap();
        assert_eq!(map_get(&repeated, "Ret"), Some(&ret(true, "")));
        assert_no_push(&mut rx);
    }

    #[tokio::test]
    async fn remove_without_friend_link_does_not_notify_target() {
        let fixture = fixture().await;
        fixture
            .state
            .bind_role(1, "alice".into(), fixture.alice)
            .await;
        fixture.state.bind_role(2, "bob".into(), fixture.bob).await;
        let (channel, mut rx) = encrypted_channel().await;
        fixture.state.pushes.register("bob".into(), 2, channel);
        let reply = fixture
            .state
            .invoke(
                &fixture.alice_conn,
                "remove",
                &params(
                    fixture.alice,
                    &[("Target", Value::Integer(fixture.bob.into()))],
                ),
            )
            .await
            .unwrap();
        assert_eq!(map_get(&reply, "Ret"), Some(&ret(true, "")));
        assert_eq!(
            link_count(&fixture.state, fixture.alice, fixture.bob).await,
            0
        );
        assert_eq!(
            link_count(&fixture.state, fixture.bob, fixture.alice).await,
            0
        );
        assert_no_push(&mut rx);
    }

    #[tokio::test]
    async fn fetch_applicants_returns_ordered_uid_rows() {
        let fixture = fixture().await;
        fixture
            .state
            .bind_role(1, "alice".into(), fixture.alice)
            .await;
        let db = fixture.state.roles.db().clone();
        let alice = fixture.alice;
        db.write(move |conn| {
            conn.execute(
                "INSERT INTO friend_application(target,applicant,created) VALUES(?1,99,20)",
                rusqlite::params![alice],
            )?;
            conn.execute(
                "INSERT INTO friend_application(target,applicant,created) VALUES(?1,77,10)",
                rusqlite::params![alice],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let reply = fixture
            .state
            .invoke(
                &fixture.alice_conn,
                "fetchApplicants",
                &params(fixture.alice, &[]),
            )
            .await
            .unwrap();
        assert_eq!(
            map_get(&reply, "Applicants"),
            Some(&Value::Array(vec![
                Value::Map(vec![(key("uid"), Value::String("77".into()))]),
                Value::Map(vec![(key("uid"), Value::String("99".into()))]),
            ]))
        );
    }

    #[tokio::test]
    async fn fetch_friends_info_keeps_all_verified_keys() {
        let fixture = fixture().await;
        fixture
            .state
            .bind_role(1, "alice".into(), fixture.alice)
            .await;
        let db = fixture.state.roles.db().clone();
        let alice = fixture.alice;
        db.write(move |conn| {
            conn.execute(
                "INSERT INTO friend_link(owner,other,since,intimacy) VALUES(?1,20,20,0)",
                rusqlite::params![alice],
            )?;
            conn.execute(
                "INSERT INTO friend_link(owner,other,since,intimacy) VALUES(?1,10,10,0)",
                rusqlite::params![alice],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let reply = fixture
            .state
            .invoke(
                &fixture.alice_conn,
                "fetchFriendsInfo",
                &params(fixture.alice, &[]),
            )
            .await
            .unwrap();
        assert_eq!(map_get(&reply, "Blacklist"), Some(&Value::Array(vec![])));
        assert_eq!(map_get(&reply, "BeBlacklist"), Some(&Value::Array(vec![])));
        assert_eq!(
            map_get(&reply, "Friends"),
            Some(&Value::Array(vec![
                Value::Map(vec![(key("uid"), Value::String("10".into()))]),
                Value::Map(vec![(key("uid"), Value::String("20".into()))]),
            ]))
        );
        let relation = map_get(&reply, "RelationData").unwrap();
        let Value::Array(rows) = relation else {
            panic!("RelationData must be an array");
        };
        assert_eq!(rows.len(), 2);
        for (row, id) in rows.iter().zip(["10", "20"]) {
            assert_eq!(map_get(row, "Uid"), Some(&Value::String(id.into())));
            assert!(matches!(map_get(row, "DataMap"), Some(Value::Map(items)) if items.is_empty()));
        }
    }

    #[tokio::test]
    async fn concurrent_apply_same_pair_commits_and_pushes_once() {
        let fixture = fixture().await;
        fixture
            .state
            .bind_role(1, "alice".into(), fixture.alice)
            .await;
        fixture.state.bind_role(2, "bob".into(), fixture.bob).await;
        let (channel, mut rx) = encrypted_channel().await;
        fixture.state.pushes.register("bob".into(), 2, channel);
        let request = params(
            fixture.alice,
            &[("Target", Value::Integer(fixture.bob.into()))],
        );
        let (left, right) = tokio::join!(
            fixture.state.invoke(&fixture.alice_conn, "apply", &request),
            fixture.state.invoke(&fixture.alice_conn, "apply", &request),
        );
        let mut successes = 0;
        for reply in [left.unwrap(), right.unwrap()] {
            if map_get(&reply, "Ret") == Some(&ret(true, "")) {
                successes += 1;
            } else {
                assert_eq!(
                    map_get(&reply, "Ret"),
                    Some(&ret(false, TID_APPLY_DUPLICATE))
                );
            }
        }
        assert_eq!(successes, 1);
        assert_eq!(
            application_count(&fixture.state, fixture.bob, fixture.alice).await,
            1
        );
        next_push(&mut rx).await;
        assert_no_push(&mut rx);
    }

    #[tokio::test]
    async fn db_failure_returns_ret_false_and_suppresses_push() {
        let fixture = fixture().await;
        fixture
            .state
            .bind_role(1, "alice".into(), fixture.alice)
            .await;
        fixture.state.bind_role(2, "bob".into(), fixture.bob).await;
        fixture
            .state
            .friends
            .apply(fixture.bob, fixture.alice, 1)
            .await
            .unwrap();
        let db = fixture.state.roles.db().clone();
        db.write(|conn| {
            conn.execute_batch("CREATE TRIGGER fail_friend_link BEFORE INSERT ON friend_link BEGIN SELECT RAISE(ABORT, 'injected'); END;")?;
            Ok(())
        }).await.unwrap();
        let (channel, mut rx) = encrypted_channel().await;
        fixture.state.pushes.register("alice".into(), 1, channel);
        let result = fixture
            .state
            .invoke(
                &fixture.bob_conn,
                "accept",
                &params(
                    fixture.bob,
                    &[("Applicant", Value::Integer(fixture.alice.into()))],
                ),
            )
            .await;
        assert!(result.is_err());
        assert_eq!(
            link_count(&fixture.state, fixture.alice, fixture.bob).await,
            0
        );
        assert_eq!(
            link_count(&fixture.state, fixture.bob, fixture.alice).await,
            0
        );
        assert_eq!(
            application_count(&fixture.state, fixture.bob, fixture.alice).await,
            1
        );
        assert_no_push(&mut rx);
    }

    #[tokio::test]
    async fn ms_push_has_world_org_nonempty_uuid_and_array_params() {
        let hub = PushHub::default();
        let (channel, mut rx) = encrypted_channel().await;
        hub.register("alice".into(), 1, channel);
        assert!(hub.push(
            "alice",
            FRIEND_SERVICE,
            "onFriendSyncStatus",
            Value::Array(vec![Value::Map(vec![
                (key("Uid"), Value::String("42".into())),
                (key("Status"), Value::String("online".into())),
            ])])
        ));
        let (push, values) = next_push(&mut rx).await;
        assert_eq!(push.org_type.as_deref(), Some("WORLD"));
        assert_eq!(push.service, FRIEND_SERVICE);
        assert!(push.ep_ids.is_empty());
        let uuid = push.msg_uuid.as_deref().unwrap();
        assert_eq!(uuid.len(), 32);
        assert!(uuid
            .chars()
            .all(|ch| ch.is_ascii_hexdigit() && !ch.is_ascii_uppercase()));
        assert!(matches!(values, Value::Array(items) if !items.is_empty()));
    }
}

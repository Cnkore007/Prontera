//! Micro services served on the MicroGate (port 20000).

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use prost::Message;
use rmpv::Value;
use ro3_net::BoxFuture;
use ro3_proto::romsg::{DbWardRobeInfo, RoleBaseInfo};

use crate::msgpack::{as_str, encode, fail, key, map_get, with_ret};
use crate::{GateAuthRegistry, MicroError};
use ro3_db::{AccountStore, RoleRow, RoleStore};

pub use crate::{equipment, rank};

/// The hair appearance slot in `RoleBaseInfo.appearances` (client `RoleProto.HairSlot`).
pub const HAIR_SLOT: i32 = 7;

#[derive(Clone)]
pub struct ClusterConfig {
    pub id: i32,
    pub name: String,
}

pub struct MicroServiceState {
    pub accounts: Arc<AccountStore>,
    pub roles: Arc<RoleStore>,
    pub cluster: ClusterConfig,
    pub gate_auths: Arc<GateAuthRegistry>,
    pub rank: Arc<rank::RankService>,
}

#[derive(Default)]
pub struct PartyService {
    pub rooms: parking_lot::Mutex<std::collections::HashMap<i64, Vec<u8>>>,
}

#[derive(Default)]
pub struct MicroSessionData {
    pub handshake_token: i64,
    pub account: Option<String>,
    pub gate_auth: Option<GateAuthBinding>,
}

#[derive(Clone, Debug)]
pub struct GateAuthBinding {
    pub caller_id: String,
    pub auth: [u8; 16],
}

#[derive(Clone)]
pub struct MicroConnection {
    pub id: u64,
    pub remote: SocketAddr,
    pub session: Arc<Mutex<MicroSessionData>>,
}

impl MicroConnection {
    pub fn account(&self) -> Option<String> {
        self.session.lock().account.clone()
    }
}

/// Replace the authenticated account without leaving the previous account's
/// push route attached to this connection. Re-registering the same account is a
/// no-op here; the gate performs its normal idempotent registration after the RPC.
fn replace_account(conn: &MicroConnection, state: &MicroServiceState, next: Option<String>) {
    let previous = {
        let mut session = conn.session.lock();
        if session.account == next {
            None
        } else {
            session.gate_auth = None;
            std::mem::replace(&mut session.account, next)
        }
    };
    if let Some(previous) = previous {
        crate::social::shared_state(state.roles.db().clone(), state.roles.clone())
            .pushes
            .unregister(&previous, conn.id);
    }
}

pub type ServiceReply = Result<Value, String>;

pub trait MicroService: Send + Sync {
    fn name(&self) -> &'static str;
    fn invoke<'a>(
        &'a self,
        conn: &'a MicroConnection,
        state: &'a MicroServiceState,
        method: &'a str,
        params: &'a Value,
    ) -> BoxFuture<'a, ServiceReply>;
}

/// Routes `MsRequest{service, method, params}` to the registered service.
pub struct MicroRouter {
    services: HashMap<&'static str, Arc<dyn MicroService>>,
    rank: Option<Arc<rank::RankService>>,
    social: Option<Arc<crate::social::SocialState>>,
    pub party: Arc<PartyService>,
}

impl MicroRouter {
    pub fn new() -> Self {
        let mut services: HashMap<&'static str, Arc<dyn MicroService>> = HashMap::new();
        for service in [
            Arc::new(LoginService) as Arc<dyn MicroService>,
            Arc::new(ClusterRecommendService),
            Arc::new(PlatformProxyService),
            Arc::new(PhonestGateService),
        ] {
            services.insert(service.name(), service);
        }
        Self {
            services,
            rank: None,
            social: None,
            party: Arc::new(PartyService::default()),
        }
    }

    /// Attach the read-only equipment leaderboard used by the server.
    pub fn with_rank(roles: Arc<RoleStore>, data: Arc<ro3_data::GameData>) -> Self {
        Self::with_rank_service(Arc::new(rank::RankService::new(roles, data)))
    }

    /// Attach an already configured rank service (also used by focused tests).
    pub fn with_rank_service(rank: Arc<rank::RankService>) -> Self {
        let mut router = Self::new();
        router.rank = Some(rank);
        router
    }

    /// Returns the service's MessagePack reply, or a `Ret` failure value.
    pub async fn invoke(
        &self,
        conn: &MicroConnection,
        state: &MicroServiceState,
        service: &str,
        method: &str,
        params: &Value,
    ) -> Value {
        let session_recovery = (service == "LoginService" && method == "verifySdk")
            || (service == "PhonestGate" && matches!(method, "bind" | "unbind"));
        if !session_recovery {
            let (account, binding) = {
                let session = conn.session.lock();
                (session.account.clone(), session.gate_auth.clone())
            };
            if let Some(account) = account {
                if let Some(binding) = binding {
                    let valid = state
                        .gate_auths
                        .verify(&binding.caller_id, &binding.auth)
                        .as_deref()
                        == Some(account.as_str());
                    if !valid {
                        replace_account(conn, state, None);
                        return fail("gate auth revoked");
                    }
                }
                if state.accounts.is_banned(&account).await.unwrap_or(true) {
                    replace_account(conn, state, None);
                    return fail("account banned");
                }
            }
        }
        if service == "RankService" {
            if conn.session.lock().account.is_none() {
                return fail("not verified");
            }
            let Some(rank) = &self.rank else {
                return fail("unknown service RankService");
            };
            return match rank.invoke(conn, state, method, params).await {
                Ok(value) => value,
                Err(message) => fail(message),
            };
        }
        if service == crate::mail::MAIL_SERVICE {
            if conn.session.lock().account.is_none() {
                return fail("not verified");
            }
            let social = crate::social::shared_state(state.roles.db().clone(), state.roles.clone());
            return match social.mail.invoke(conn, method, params).await {
                Ok(value) => value,
                Err(message) => fail(message),
            };
        }
        if service == crate::social::FRIEND_SERVICE {
            if conn.session.lock().account.is_none() {
                return fail("not verified");
            }
            let social = crate::social::shared_state(state.roles.db().clone(), state.roles.clone());
            return match social.invoke(conn, method, params).await {
                Ok(value) => value,
                Err(message) => fail(message),
            };
        }
        if service == "PartyService" {
            if conn.session.lock().account.is_none() {
                return fail("not verified");
            }
            return match self.party_summary(params) {
                Ok(value) => value,
                Err(message) => fail(message),
            };
        }
        let Some(handler) = self.services.get(service) else {
            return fail(format!("unknown service {service}"));
        };
        // Before sign-in the client may call only these two methods.
        if conn.session.lock().account.is_none()
            && !((service == "LoginService" && method == "verifySdk")
                || (service == "PhonestGate" && method == "bind"))
        {
            return fail("not verified");
        }
        match handler.invoke(conn, state, method, params).await {
            Ok(value) => value,
            Err(message) => fail(message),
        }
    }
}

impl MicroRouter {
    fn party_summary(&self, params: &Value) -> Result<Value, String> {
        use prost::Message;
        use rmpv::Value as Mp;

        let request = ro3_proto::ezmsg::PartyQuerySummaryRequest::decode(
            map_get(params, "partyQuerySummaryRequest")
                .and_then(Mp::as_slice)
                .unwrap_or(&[]),
        )
        .map_err(|_| "invalid PartyQuerySummaryRequest")?;
        if request.party_type != 4 && request.party_type != 0 {
            return Err("unsupported party type".into());
        }
        let start = request.start.max(0) as usize;
        let size = request.size.clamp(0, 100) as usize;
        let rooms = self.party.rooms.lock();
        let mut ordered: Vec<_> = rooms.iter().collect();
        ordered.sort_by(|a, b| b.0.cmp(a.0));
        let summaries = ordered
            .into_iter()
            .skip(start)
            .take(size)
            .map(|(_, payload)| {
                let summary = ro3_proto::romsg::BarRoomSummary::decode(payload.as_slice())
                    .map_err(|_| "invalid room summary")?;
                Ok(ro3_proto::ezmsg::PartySummary {
                    game_summary_data: summary.encode_to_vec(),
                    ..Default::default()
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        let response = ro3_proto::ezmsg::PartyQuerySummaryResponse {
            error: ro3_proto::ezmsg::PartyError::PartyOk as i32,
            summary_list: summaries,
        };
        Ok(with_ret(
            vec![(
                key("partyQuerySummaryResponse"),
                Mp::Binary(response.encode_to_vec()),
            )],
            true,
            "",
        ))
    }
}

impl Default for MicroRouter {
    fn default() -> Self {
        Self::new()
    }
}

struct LoginService;

impl MicroService for LoginService {
    fn name(&self) -> &'static str {
        "LoginService"
    }

    fn invoke<'a>(
        &'a self,
        conn: &'a MicroConnection,
        state: &'a MicroServiceState,
        method: &'a str,
        params: &'a Value,
    ) -> BoxFuture<'a, ServiceReply> {
        Box::pin(async move {
            match method {
                "verifySdk" => verify_sdk(conn, state, params).await,
                "getRoleInfo" => role_info(conn, state).await,
                _ => Ok(fail("unknown method")),
            }
        })
    }
}

async fn verify_sdk(
    conn: &MicroConnection,
    state: &MicroServiceState,
    params: &Value,
) -> ServiceReply {
    let ticket = map_get(params, "Ticket")
        .and_then(as_str)
        .map(str::to_string)
        .or_else(|| first_string(params));
    let Some(ticket) = ticket else {
        return Ok(fail("invalid ticket"));
    };
    let Some(account) = state
        .accounts
        .consume_token("sdk", &ticket)
        .await
        .map_err(|error| error.to_string())?
    else {
        return Ok(fail("invalid ticket"));
    };
    let sign = state
        .accounts
        .issue_token("engine", &account, 16)
        .await
        .map_err(|error| error.to_string())?;
    // A successful verification may switch accounts on an existing connection.
    // Drop only the old account's route; same-account verification keeps it.
    conn.session.lock().gate_auth = None;
    replace_account(conn, state, Some(account.clone()));
    let expired = now_secs() + 86_400;
    let token = Value::Map(vec![
        (key("Username"), Value::String(account.into())),
        (key("Expired"), Value::Integer(expired.into())),
        (key("Sign"), Value::String(sign.into())),
    ]);
    Ok(with_ret(
        vec![
            (key("Token"), Value::Binary(encode(&token))),
            (key("Expired"), Value::Integer(expired.into())),
        ],
        true,
        "",
    ))
}

async fn role_info(conn: &MicroConnection, state: &MicroServiceState) -> ServiceReply {
    let Some(account) = conn.account() else {
        return Ok(fail("not verified"));
    };
    let roles = state
        .roles
        .for_account(&account)
        .await
        .map_err(|error| error.to_string())?;
    let infos: Vec<Value> = roles
        .iter()
        .map(|role| {
            Value::Map(vec![
                (key("area"), Value::Integer((role.area as i64).into())),
                (key("baseInfo"), Value::Binary(base_info(role, &account))),
                (key("appearances"), Value::Binary(wardrobe_bytes(role))),
            ])
        })
        .collect();
    Ok(with_ret(
        vec![(key("RoleInfos"), Value::Array(infos))],
        true,
        "",
    ))
}

fn base_info(role: &RoleRow, account: &str) -> Vec<u8> {
    let info = RoleBaseInfo {
        id: role.id,
        name: role.name.clone(),
        sex: role.sex,
        career: role.career,
        level: role.level,
        job_level: 1,
        create_time: role.create_time,
        last_login_time: role.last_login_time,
        last_login_scene_line_num: 1,
        account: account.to_string(),
        born_area: role.area as i64,
        ..Default::default()
    };
    info.encode_to_vec()
}

fn wardrobe_bytes(role: &RoleRow) -> Vec<u8> {
    let mut wardrobe = DbWardRobeInfo::default();
    if role.hair != 0 {
        wardrobe.cur_use_appearances.insert(HAIR_SLOT, role.hair);
    }
    wardrobe.encode_to_vec()
}

struct ClusterRecommendService;

impl MicroService for ClusterRecommendService {
    fn name(&self) -> &'static str {
        "ClusterRecommendService"
    }

    fn invoke<'a>(
        &'a self,
        _conn: &'a MicroConnection,
        state: &'a MicroServiceState,
        method: &'a str,
        _params: &'a Value,
    ) -> BoxFuture<'a, ServiceReply> {
        Box::pin(async move {
            Ok(match method {
                "getRecommendCluster" => with_ret(
                    vec![(key("Cluster"), Value::Integer(state.cluster.id.into()))],
                    true,
                    "",
                ),
                _ => fail("unknown method"),
            })
        })
    }
}

struct PlatformProxyService;

impl MicroService for PlatformProxyService {
    fn name(&self) -> &'static str {
        "PlatformProxyService"
    }

    fn invoke<'a>(
        &'a self,
        _conn: &'a MicroConnection,
        _state: &'a MicroServiceState,
        method: &'a str,
        _params: &'a Value,
    ) -> BoxFuture<'a, ServiceReply> {
        Box::pin(async move {
            Ok(match method {
                "sensitiveCheck" => {
                    with_ret(vec![(key("Detected"), Value::Boolean(false))], true, "")
                }
                _ => fail("unknown method"),
            })
        })
    }
}

fn parse_gate_auth(value: &Value) -> Option<[u8; 16]> {
    match value {
        Value::Binary(raw) => raw.as_slice().try_into().ok(),
        Value::String(text) => {
            let decoded =
                base64::Engine::decode(&base64::engine::general_purpose::STANDARD, text.as_str()?)
                    .ok()?;
            decoded.as_slice().try_into().ok()
        }
        _ => None,
    }
}

struct PhonestGateService;

impl MicroService for PhonestGateService {
    fn name(&self) -> &'static str {
        "PhonestGate"
    }

    fn invoke<'a>(
        &'a self,
        conn: &'a MicroConnection,
        state: &'a MicroServiceState,
        method: &'a str,
        params: &'a Value,
    ) -> BoxFuture<'a, ServiceReply> {
        Box::pin(async move {
            match method {
                "bind" => {
                    let caller = map_get(params, "Id").and_then(as_str);
                    let auth = map_get(params, "Auth").and_then(parse_gate_auth);
                    let account = caller
                        .zip(auth)
                        .and_then(|(caller, auth)| state.gate_auths.verify(caller, &auth));
                    let allowed = match account.as_deref() {
                        Some(account) => match conn.account() {
                            Some(bound) if bound != account => false,
                            _ => !state.accounts.is_banned(account).await.unwrap_or(true),
                        },
                        None => false,
                    };
                    if allowed {
                        replace_account(conn, state, account);
                        if let (Some(caller), Some(auth)) = (caller, auth) {
                            conn.session.lock().gate_auth = Some(GateAuthBinding {
                                caller_id: caller.to_string(),
                                auth,
                            });
                        }
                        Ok(with_ret(vec![], true, ""))
                    } else {
                        Ok(fail("bind refused"))
                    }
                }
                "unbind" => {
                    replace_account(conn, state, None);
                    Ok(with_ret(vec![], true, ""))
                }
                "refreshAuth" => {
                    let caller = map_get(params, "Id").and_then(as_str);
                    let old_auth = map_get(params, "OldAuth").and_then(parse_gate_auth);
                    let account = conn.account();
                    let secret = caller.zip(old_auth).and_then(|(caller, old_auth)| {
                        state
                            .gate_auths
                            .refresh(caller, &old_auth, account.as_deref()?)
                    });
                    if let Some(secret) = secret {
                        if let Some(caller) = caller {
                            conn.session.lock().gate_auth = Some(GateAuthBinding {
                                caller_id: caller.to_string(),
                                auth: secret,
                            });
                        }
                        Ok(with_ret(
                            vec![(
                                key("Secret"),
                                Value::String(
                                    base64::Engine::encode(
                                        &base64::engine::general_purpose::STANDARD,
                                        secret,
                                    )
                                    .into(),
                                ),
                            )],
                            true,
                            "",
                        ))
                    } else {
                        Ok(fail("refresh refused"))
                    }
                }
                _ => Ok(fail("unknown method")),
            }
        })
    }
}

/// The gate handler: one instance per connection, holding its handshake state.
pub struct MicroGateHandler {
    pub shared: Arc<MicroGateState>,
    pub conn: MicroConnection,
    pub id: u64,
}

pub struct MicroGateState {
    pub router: MicroRouter,
    pub services: MicroServiceState,
    pub crypto: Arc<ro3_crypto::GateCrypto>,
}

fn decode_micro_params(service: &str, method: &str, bytes: &[u8]) -> Option<Value> {
    if service == "LoginService" && method == "getRoleInfo" {
        // The Genesis client pads this argument vector with eight zero bytes.
        // Upstream MessagePack ignores the trailing padding; the method itself
        // does not consume its arguments.
        let end = bytes
            .iter()
            .rposition(|&byte| byte != 0)
            .map_or(0, |pos| pos + 1);
        if let Some(value) = crate::msgpack::decode(&bytes[..end]) {
            return Some(value);
        }
    }
    crate::msgpack::decode(bytes)
}

impl ro3_net::FrameHandler for MicroGateHandler {
    fn handle<'a>(
        &'a self,
        channel: ro3_net::ChannelHandle,
        index: u16,
        body: bytes::Bytes,
    ) -> BoxFuture<'a, Result<ro3_net::InboundDirective, ro3_net::NetError>> {
        use ro3_proto::phonest::{EncryptKeyString, EncryptToken, MsRequest, MsResponse, Void};

        Box::pin(async move {
            match index {
                // requestEncryptToken
                1 => {
                    let token = ro3_crypto::GateCrypto::new_handshake_token();
                    self.conn.session.lock().handshake_token = token;
                    channel.send(10, EncryptToken { token }.encode_to_vec());
                    Ok(ro3_net::InboundDirective::None)
                }
                // confirmEncryptKey
                2 => {
                    let request = EncryptKeyString::decode(body.as_ref())
                        .map_err(|_| ro3_net::NetError::Protocol("bad EncryptKeyString"))?;
                    let token = self.conn.session.lock().handshake_token;
                    if token == 0 {
                        return Err(ro3_net::NetError::Protocol("confirm before token"));
                    }
                    let key = self
                        .shared
                        .crypto
                        .open_session_key(&request, token)
                        .map_err(ro3_net::NetError::Crypto)?;
                    channel.enable_encryption(key.clone());
                    channel.send(11, Void {}.encode_to_vec());
                    Ok(ro3_net::InboundDirective::Enable(key))
                }
                6 | 16 => Ok(ro3_net::InboundDirective::None),
                // MicroRequest
                33 => {
                    if !channel.is_encrypted() {
                        return Err(ro3_net::NetError::Protocol(
                            "micro request before handshake",
                        ));
                    }
                    let request = match MsRequest::decode(body.as_ref()) {
                        Ok(request) => request,
                        Err(_) => return Err(ro3_net::NetError::Protocol("bad MsRequest")),
                    };
                    let Some(params) = decode_micro_params(
                        &request.service,
                        &request.method,
                        request.params.as_deref().unwrap_or_default(),
                    ) else {
                        return Err(ro3_net::NetError::Protocol("bad msgpack params"));
                    };
                    let reply = self
                        .shared
                        .router
                        .invoke(
                            &self.conn,
                            &self.shared.services,
                            &request.service,
                            &request.method,
                            &params,
                        )
                        .await;
                    if request.rid.unwrap_or(0) != 0 {
                        let response = MsResponse {
                            rid: request.rid,
                            params: crate::msgpack::encode(&reply),
                            ..Default::default()
                        };
                        channel.send(34, response.encode_to_vec());
                    }
                    // MsPush(35) is routed to the newest encrypted connection
                    // verified for this account. Re-registering is idempotent.
                    if let Some(account) = self.conn.account() {
                        let social = self.shared.router.social.clone().unwrap_or_else(|| {
                            crate::social::shared_state(
                                self.shared.services.roles.db().clone(),
                                self.shared.services.roles.clone(),
                            )
                        });
                        social
                            .pushes
                            .register(account, self.conn.id, channel.clone());
                    }
                    Ok(ro3_net::InboundDirective::None)
                }
                _ => {
                    tracing::debug!(index, "micro gate: unknown rpc index");
                    Ok(ro3_net::InboundDirective::None)
                }
            }
        })
    }
}

fn first_string(value: &Value) -> Option<String> {
    match value {
        Value::Array(items) => items
            .iter()
            .find_map(|item| item.as_str().map(str::to_string)),
        _ => None,
    }
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn spawn_micro_gate(
    listener: tokio::net::TcpListener,
    state: Arc<MicroGateState>,
    metrics: Arc<ro3_net::Metrics>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut next_id = 0u64;
        loop {
            let Ok((socket, remote)) = listener.accept().await else {
                continue;
            };
            next_id += 1;
            let conn = MicroConnection {
                id: next_id,
                remote,
                session: Arc::new(Mutex::new(MicroSessionData::default())),
            };
            let handler = Arc::new(MicroGateHandler {
                shared: state.clone(),
                conn: conn.clone(),
                id: next_id,
            });
            let metrics = metrics.clone();
            let disconnect_state = state.clone();
            let disconnect_conn = conn;
            let on_disconnect = Arc::new(move || {
                let Some(account) = disconnect_conn.account() else {
                    return;
                };
                let social = disconnect_state.router.social.clone().unwrap_or_else(|| {
                    crate::social::shared_state(
                        disconnect_state.services.roles.db().clone(),
                        disconnect_state.services.roles.clone(),
                    )
                });
                social.pushes.unregister(&account, disconnect_conn.id);
            });
            tokio::spawn(async move {
                ro3_net::serve_connection(socket, handler, metrics, on_disconnect).await;
            });
        }
    })
}

impl From<MicroError> for String {
    fn from(error: MicroError) -> Self {
        error.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_ROOT: AtomicU64 = AtomicU64::new(1);

    async fn session_fixture() -> (std::path::PathBuf, MicroServiceState) {
        let root = std::env::temp_dir().join(format!(
            "ro3-micro-session-{}-{}",
            std::process::id(),
            NEXT_ROOT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&root).unwrap();
        let db = Arc::new(ro3_db::Db::open(ro3_db::DbConfig::new(root.join("test.db"))).unwrap());
        let roles = Arc::new(RoleStore::new(db.clone(), 6));
        let state = MicroServiceState {
            accounts: Arc::new(AccountStore::new(db, false)),
            rank: Arc::new(rank::RankService::new(
                roles.clone(),
                Arc::new(ro3_data::GameData::load(&root)),
            )),
            roles,
            cluster: ClusterConfig {
                id: 1,
                name: "test".into(),
            },
            gate_auths: GateAuthRegistry::new(),
        };
        (root, state)
    }

    fn encrypted_channel() -> (
        ro3_net::ChannelHandle,
        tokio::sync::mpsc::Receiver<ro3_net::Outbound>,
    ) {
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let channel = ro3_net::ChannelHandle::test_channel(tx);
        channel.enable_encryption(vec![7; 16]);
        assert!(matches!(
            rx.try_recv(),
            Ok(ro3_net::Outbound::EnableEncryption(_))
        ));
        (channel, rx)
    }

    fn ticket_params(ticket: String) -> Value {
        Value::Map(vec![(key("Ticket"), Value::String(ticket.into()))])
    }

    fn succeeded(reply: &Value) -> bool {
        map_get(reply, "Ret")
            .and_then(Value::as_array)
            .and_then(|ret| ret.first())
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    #[tokio::test]
    async fn unbind_clears_account_and_unregisters_push_route() {
        let (root, state) = session_fixture().await;
        let conn = MicroConnection {
            id: 41,
            remote: "127.0.0.1:1".parse().unwrap(),
            session: Arc::new(Mutex::new(MicroSessionData {
                account: Some("alice".into()),
                ..Default::default()
            })),
        };
        let social = crate::social::shared_state(state.roles.db().clone(), state.roles.clone());
        let (channel, mut rx) = encrypted_channel();
        social.pushes.register("alice".into(), conn.id, channel);
        let reply = MicroRouter::new()
            .invoke(&conn, &state, "PhonestGate", "unbind", &Value::Map(vec![]))
            .await;
        assert!(succeeded(&reply));
        assert_eq!(conn.account(), None);
        assert!(!social.pushes.push(
            "alice",
            crate::social::FRIEND_SERVICE,
            "onFriendSyncStatus",
            Value::Map(vec![])
        ));
        assert!(
            rx.try_recv().is_err(),
            "unbound route still receives pushes"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn revoked_gate_auth_and_bans_invalidate_bound_sessions() {
        let (root, state) = session_fixture().await;
        let auth = state.gate_auths.issue("ava-1", "alice");
        let conn = MicroConnection {
            id: 43,
            remote: "127.0.0.1:1".parse().unwrap(),
            session: Arc::new(Mutex::new(MicroSessionData {
                account: Some("alice".into()),
                gate_auth: Some(GateAuthBinding {
                    caller_id: "ava-1".into(),
                    auth,
                }),
                ..Default::default()
            })),
        };
        state.gate_auths.revoke("ava-1");
        let reply = MicroRouter::new()
            .invoke(
                &conn,
                &state,
                "LoginService",
                "getRoleInfo",
                &Value::Map(vec![]),
            )
            .await;
        assert!(!succeeded(&reply));
        assert_eq!(conn.account(), None);

        let auth = state.gate_auths.issue("ava-2", "alice");
        conn.session.lock().account = Some("alice".into());
        conn.session.lock().gate_auth = Some(GateAuthBinding {
            caller_id: "ava-2".into(),
            auth,
        });
        state.accounts.ban("alice", "test").await.unwrap();
        let reply = MicroRouter::new()
            .invoke(
                &conn,
                &state,
                "LoginService",
                "getRoleInfo",
                &Value::Map(vec![]),
            )
            .await;
        assert!(!succeeded(&reply));
        assert_eq!(conn.account(), None);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn verify_sdk_preserves_same_account_route_and_removes_switched_route() {
        let (root, state) = session_fixture().await;
        let alice_ticket = state
            .accounts
            .issue_token("sdk", "alice", 16)
            .await
            .unwrap();
        let bob_ticket = state.accounts.issue_token("sdk", "bob", 16).await.unwrap();
        let conn = MicroConnection {
            id: 42,
            remote: "127.0.0.1:1".parse().unwrap(),
            session: Arc::new(Mutex::new(MicroSessionData {
                account: Some("alice".into()),
                ..Default::default()
            })),
        };
        let social = crate::social::shared_state(state.roles.db().clone(), state.roles.clone());
        let (channel, mut rx) = encrypted_channel();
        social
            .pushes
            .register("alice".into(), conn.id, channel.clone());

        let same_account = verify_sdk(&conn, &state, &ticket_params(alice_ticket.clone()))
            .await
            .unwrap();
        assert!(succeeded(&same_account));
        assert_eq!(conn.account().as_deref(), Some("alice"));
        assert!(social.pushes.push(
            "alice",
            crate::social::FRIEND_SERVICE,
            "onFriendSyncStatus",
            Value::Map(vec![])
        ));
        assert!(matches!(
            rx.recv().await,
            Some(ro3_net::Outbound::Frame { .. })
        ));

        let replay = verify_sdk(&conn, &state, &ticket_params(alice_ticket))
            .await
            .unwrap();
        assert!(!succeeded(&replay), "SDK tickets must be single-use");

        let switched = verify_sdk(&conn, &state, &ticket_params(bob_ticket))
            .await
            .unwrap();
        assert!(succeeded(&switched));
        assert_eq!(conn.account().as_deref(), Some("bob"));
        assert!(!social.pushes.push(
            "alice",
            crate::social::FRIEND_SERVICE,
            "onFriendSyncStatus",
            Value::Map(vec![])
        ));
        assert!(
            rx.try_recv().is_err(),
            "old account route still receives pushes"
        );

        social.pushes.register("bob".into(), conn.id, channel);
        let bob_notice = social.pushes.push(
            "bob",
            crate::social::FRIEND_SERVICE,
            "onFriendSyncStatus",
            Value::Map(vec![]),
        );
        assert!(bob_notice);
        assert!(matches!(
            rx.recv().await,
            Some(ro3_net::Outbound::Frame { .. })
        ));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn role_info_accepts_client_zero_padding() {
        let params = [
            0x92, 0xd9, 0x03, 0x83, 0xa1, 0xff, 0xa0, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        assert!(crate::msgpack::decode(&params).is_none());
        assert!(decode_micro_params("LoginService", "getRoleInfo", &params).is_some());
        assert_eq!(
            decode_micro_params("LoginService", "verifySdk", &params),
            None
        );
    }

    #[tokio::test]
    async fn refresh_secret_round_trips_through_bind_and_raw_auth_still_works() {
        let root = std::env::temp_dir().join(format!("ro3-bind-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let db = Arc::new(ro3_db::Db::open(ro3_db::DbConfig::new(root.join("test.db"))).unwrap());
        let roles = Arc::new(RoleStore::new(db.clone(), 6));
        let state = MicroServiceState {
            accounts: Arc::new(AccountStore::new(db, false)),
            rank: Arc::new(rank::RankService::new(
                roles.clone(),
                Arc::new(ro3_data::GameData::load(&root)),
            )),
            roles,
            cluster: ClusterConfig {
                id: 1,
                name: "test".into(),
            },
            gate_auths: GateAuthRegistry::new(),
        };
        let old = state.gate_auths.issue("ava-1", "player");
        let conn = MicroConnection {
            id: 1,
            remote: "127.0.0.1:1".parse().unwrap(),
            session: Arc::new(Mutex::new(MicroSessionData {
                account: Some("player".into()),
                ..Default::default()
            })),
        };
        let params = Value::Map(vec![
            (key("Id"), Value::String("ava-1".into())),
            (key("OldAuth"), Value::Binary(old.to_vec())),
        ]);
        let reply = PhonestGateService
            .invoke(&conn, &state, "refreshAuth", &params)
            .await
            .unwrap();
        let secret = map_get(&reply, "Secret").unwrap().as_str().unwrap();
        let decoded =
            base64::Engine::decode(&base64::engine::general_purpose::STANDARD, secret).unwrap();
        assert_eq!(decoded.len(), 16);
        assert_ne!(decoded, old);
        let raw_bind = PhonestGateService
            .invoke(
                &conn,
                &state,
                "bind",
                &Value::Map(vec![
                    (key("Id"), Value::String("ava-1".into())),
                    (key("Auth"), Value::Binary(decoded.clone())),
                ]),
            )
            .await
            .unwrap();
        assert!(matches!(
            map_get(&raw_bind, "Ret")
                .and_then(Value::as_array)
                .and_then(|ret| ret.first())
                .and_then(Value::as_bool),
            Some(true)
        ));
        let refresh_params = |auth: Value| {
            Value::Map(vec![
                (key("Id"), Value::String("ava-1".into())),
                (key("OldAuth"), auth),
            ])
        };
        let refreshed = PhonestGateService
            .invoke(
                &conn,
                &state,
                "refreshAuth",
                &refresh_params(Value::String(secret.to_string().into())),
            )
            .await
            .unwrap();
        let next_secret = map_get(&refreshed, "Secret").unwrap().as_str().unwrap();
        let next_auth =
            base64::Engine::decode(&base64::engine::general_purpose::STANDARD, next_secret)
                .unwrap();
        assert_eq!(next_auth.len(), 16);
        assert_ne!(next_auth, decoded);
        let refresh_reply = PhonestGateService
            .invoke(
                &conn,
                &state,
                "refreshAuth",
                &refresh_params(Value::String(next_secret.into())),
            )
            .await
            .unwrap();
        let final_auth = base64::Engine::decode(
            &base64::engine::general_purpose::STANDARD,
            map_get(&refresh_reply, "Secret").unwrap().as_str().unwrap(),
        )
        .unwrap();
        assert!(state.gate_auths.verify("ava-1", &final_auth).is_some());
        let old_secret = secret.to_string();
        for malformed in [
            Value::String("not base64!".into()),
            Value::Binary(vec![0; 15]),
            Value::Binary(vec![0; 17]),
        ] {
            let reply = PhonestGateService
                .invoke(&conn, &state, "refreshAuth", &refresh_params(malformed))
                .await
                .unwrap();
            assert!(map_get(&reply, "Secret").is_none());
        }
        let reply = PhonestGateService
            .invoke(
                &conn,
                &state,
                "refreshAuth",
                &refresh_params(Value::String(old_secret.into())),
            )
            .await
            .unwrap();
        assert!(map_get(&reply, "Secret").is_none());
        for auth in [
            Value::String("not base64!".into()),
            Value::String(
                base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [1u8; 15])
                    .into(),
            ),
            Value::Binary(vec![0; 17]),
        ] {
            let params = Value::Map(vec![
                (key("Id"), Value::String("ava-1".into())),
                (key("Auth"), auth),
            ]);
            let reply = PhonestGateService
                .invoke(&conn, &state, "bind", &params)
                .await
                .unwrap();
            assert!(matches!(
                map_get(&reply, "Ret")
                    .and_then(Value::as_array)
                    .and_then(|ret| ret.first())
                    .and_then(Value::as_bool),
                Some(false)
            ));
        }
        let _ = std::fs::remove_dir_all(root);
    }
}

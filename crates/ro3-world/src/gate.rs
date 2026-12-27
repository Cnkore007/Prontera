//! GameGate (default port 33100): the encrypted channel, `ConnectServer`, and the
//! `EntityMessageIn` dispatch into the world loop.
//!
//! Frame indices (client → server): 1 `requestEncryptToken`, 2 `confirmEncryptKey`,
//! 3 `connectServer`, 4 `entityMessage`, 5 `channelMessage`. Server → client: 10
//! `responseEncryptToken`, 11 `confirmEncryptKey` ack, 1 `ConnectServerResp`, 2
//! `entityMessageOut`, 4 `CreateChannelEntity`, 5 `DisconnectClient`.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use parking_lot::Mutex;
use prost::Message;
use rmpv::Value;
use ro3_crypto::GateCrypto;
use ro3_db::AccountStore;
use ro3_net::{
    BoxFuture, ChannelHandle, ConnectionPolicy, FrameHandler, InboundDirective, Metrics, NetError,
};
use ro3_proto::phonest::{
    connect_server_req, connect_server_resp, ChannelEntityInfo, ConnectServerReq,
    ConnectServerResp, EncryptKeyString, EncryptToken, EntityMessage, Void,
};
use tracing::{debug, info, warn};

use crate::reconnect::{self, ConnectionContext, ReconnectBanStatus};
use crate::{SessionInit, WorldHandle};

const GAME_REQUEST_ENCRYPT_TOKEN: u16 = 1;
const GAME_CONFIRM_ENCRYPT_KEY: u16 = 2;
const GAME_CONNECT_SERVER: u16 = 3;
const GAME_ENTITY_MESSAGE_IN: u16 = 4;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
const LOGIN_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_CONNECTIONS_PER_IP: usize = 64;

const GAME_RESPONSE_ENCRYPT_TOKEN: u16 = 10;
const GAME_CONFIRM_ENCRYPT_KEY_ACK: u16 = 11;
const GAME_CONNECT_SERVER_RESP: u16 = 1;
const GAME_ENTITY_MESSAGE_OUT: u16 = 2;
const GAME_CREATE_CHANNEL_ENTITY: u16 = 4;

pub struct GameGateState {
    pub crypto: Arc<GateCrypto>,
    pub accounts: Arc<AccountStore>,
    pub world: WorldHandle,
}

#[derive(Default)]
struct SessionState {
    handshake_token: i64,
    account: Option<String>,
    entity_serial: u32,
    context: ConnectionContext,
}

pub struct GameConnectionHandler {
    shared: Arc<GameGateState>,
    session_id: u64,
    state: Mutex<SessionState>,
    #[cfg(test)]
    test_peer_ip: Option<std::net::IpAddr>,
}

impl GameConnectionHandler {
    #[cfg(test)]
    pub fn shared(&self) -> &Arc<GameGateState> {
        &self.shared
    }

    #[cfg(test)]
    pub fn disconnect_context(&self) -> ConnectionContext {
        self.state.lock().context
    }

    pub fn new(shared: Arc<GameGateState>, session_id: u64) -> Self {
        Self {
            shared,
            session_id,
            state: Mutex::new(SessionState::default()),
            #[cfg(test)]
            test_peer_ip: None,
        }
    }

    #[cfg(test)]
    pub fn with_test_peer_ip(&mut self, ip: std::net::IpAddr) {
        self.test_peer_ip = Some(ip);
    }

    fn remote_ip(&self, channel: &ChannelHandle) -> String {
        #[cfg(test)]
        if let Some(ip) = self.test_peer_ip {
            return ip.to_string();
        }
        channel.remote().ip().to_string()
    }

    async fn connect_server(&self, channel: &ChannelHandle, body: Bytes) -> Result<(), NetError> {
        let request = ConnectServerReq::decode(body.as_ref())
            .map_err(|_| NetError::Protocol("bad ConnectServerReq"))?;
        let req_type = request.r#type;
        if !channel.is_open() {
            return Ok(());
        }
        if !channel.is_encrypted() {
            warn!("game gate: connectServer before the encryption handshake");
            self.shared
                .world
                .metrics
                .gate_unencrypted_connect_refused
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.send_connect_response(channel, connect_server_resp::RespType::ConnectRefused);
            return Ok(());
        }
        if req_type == connect_server_req::ReqType::ReConnection as i32 {
            let context = self.context(channel);
            let entity_info = request.entity_info.map(Bytes::from);
            let auth = request.auth.map(Bytes::from);
            let candidate = auth.as_deref().and_then(reconnect::parse_auth);
            let remote_ip = self.remote_ip(channel);
            let (limited, limited_entity) = self
                .shared
                .world
                .reconnect_limited(
                    remote_ip.clone(),
                    entity_info.as_deref().and_then(reconnect::parse_mailbox),
                    candidate,
                )
                .await
                .unwrap_or((true, None));
            if limited {
                let _ = self
                    .shared
                    .world
                    .refuse_reconnect(remote_ip, limited_entity.as_deref(), channel.clone())
                    .await;
                return Ok(());
            }
            let account = match entity_info.as_deref().and_then(reconnect::parse_mailbox) {
                Some(entity) => match self.shared.world.reconnect_account(&entity).await {
                    Ok(Some(account)) => {
                        reconnect_ban_status(
                            &self.shared.accounts,
                            self.session_id,
                            account,
                            candidate.is_some(),
                        )
                        .await
                    }
                    Ok(None) => None,
                    Err(error) => {
                        warn!(%error, session = self.session_id, "reconnect account lookup failed; refusing");
                        None
                    }
                },
                None => None,
            };
            let accepted = match account {
                Some((_account, ban_status)) => {
                    self.shared
                        .world
                        .reconnect(
                            context,
                            remote_ip,
                            ban_status,
                            channel.clone(),
                            entity_info,
                            auth,
                        )
                        .await
                }
                None => {
                    let _ = self
                        .shared
                        .world
                        .refuse_reconnect(remote_ip, None, channel.clone())
                        .await;
                    Ok(None)
                }
            };
            match accepted {
                Ok(Some(account)) => self.state.lock().account = Some(account),
                Ok(None) => {}
                Err(error) => warn!(%error, "game gate: reconnect failed"),
            }
            return Ok(());
        }
        let is_new = req_type == connect_server_req::ReqType::NewConnection as i32;
        let is_switch = req_type == connect_server_req::ReqType::SwitchToAccount as i32;
        if !is_new && !is_switch {
            self.send_connect_response(channel, connect_server_resp::RespType::ConnectRefused);
            return Ok(());
        }
        let sign = request
            .token
            .as_deref()
            .and_then(ro3_micro::msgpack::decode)
            .and_then(|value| {
                ro3_micro::msgpack::map_get(&value, "Sign")
                    .and_then(|sign| sign.as_str())
                    .map(str::to_string)
            });
        let account = match sign {
            Some(sign) => self
                .shared
                .accounts
                .resolve_token("engine", &sign)
                .await
                .map_err(|error| {
                    warn!(%error, "game gate: engine token lookup failed");
                    NetError::Protocol("token store error")
                })?,
            None => None,
        };
        let Some(account) = account else {
            warn!("game gate: connectServer with an unknown engine sign");
            self.shared
                .world
                .metrics
                .gate_invalid_sign_refused
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.send_connect_response(channel, connect_server_resp::RespType::ConnectRefused);
            return Ok(());
        };
        if is_switch {
            let bound = self.state.lock().account.clone();
            if bound.as_deref() != Some(account.as_str()) {
                self.shared
                    .world
                    .metrics
                    .gate_switch_account_mismatch
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                self.send_connect_response(channel, connect_server_resp::RespType::ConnectRefused);
                return Ok(());
            }
        }
        // Publish the disconnect context before awaiting the world. A socket may
        // close while attach is in flight; its close callback must still resolve the
        // session once the world commits the attachment.
        let context = self.context(channel);
        let attached = if is_switch {
            self.shared
                .world
                .reattach_account(context, account.clone(), channel.clone())
                .await
        } else {
            self.shared
                .world
                .attach(SessionInit {
                    id: self.session_id,
                    account: account.clone(),
                    channel: channel.clone(),
                })
                .await
        };
        if let Err(error) = attached {
            warn!(%error, "game gate: world attach failed");
            self.send_connect_response(channel, connect_server_resp::RespType::Busy);
            return Ok(());
        }
        if !channel.is_open() {
            return Ok(());
        }
        self.state.lock().account = Some(account.clone());

        let response_type = if is_switch {
            connect_server_resp::RespType::SwitchToAccount
        } else {
            connect_server_resp::RespType::Connected
        };
        self.send_connect_response(channel, response_type);

        // Account-stage entity: the client enters the role-select scene on the RPC that
        // follows this entity, not on the connect result.
        let serial = {
            let mut state = self.state.lock();
            state.entity_serial += 1;
            state.entity_serial
        };
        let entity_id = format!("acc-{account}-{serial}");
        let info = ChannelEntityInfo {
            r#type: Some(b"ClientAccount".to_vec()),
            entity_id: Some(entity_id.as_bytes().to_vec()),
            channel_id: Some(1),
            channel_mode: Some(0),
            ..Default::default()
        };
        channel.send(GAME_CREATE_CHANNEL_ENTITY, info.encode_to_vec());
        channel.send(
            GAME_ENTITY_MESSAGE_OUT,
            EntityMessage {
                method_name: Some(b"OnQueueFinishedNotify".to_vec()),
                ..Default::default()
            }
            .encode_to_vec(),
        );
        info!(%account, session = self.session_id, is_switch, "game gate: account connected");
        Ok(())
    }

    fn send_connect_response(
        &self,
        channel: &ChannelHandle,
        response: connect_server_resp::RespType,
    ) {
        channel.send(
            GAME_CONNECT_SERVER_RESP,
            ConnectServerResp {
                r#type: response as i32,
                ..Default::default()
            }
            .encode_to_vec(),
        );
    }

    async fn entity_message(&self, channel: &ChannelHandle, body: Bytes) -> Result<(), NetError> {
        let message = EntityMessage::decode(body.as_ref())
            .map_err(|_| NetError::Protocol("bad EntityMessage"))?;
        let parameters = message.parameters.as_slice();
        match message.method_name.as_deref() {
            None => {
                if parameters.len() < 4 {
                    return Ok(());
                }
                let msg_id = u32::from_le_bytes(
                    parameters[..4]
                        .try_into()
                        .map_err(|_| NetError::Protocol("short game message"))?,
                );
                self.dispatch(channel, msg_id, Bytes::copy_from_slice(&parameters[4..]))
                    .await;
            }
            Some(method) if method == b"EZAdaptorCS" => {
                if !ro3_micro::msgpack::depth_ok_many(parameters) {
                    return Err(NetError::Protocol("bad EZAdaptorCS msgpack"));
                }
                let mut cursor = parameters;
                let id = rmpv::decode::read_value(&mut cursor)
                    .map_err(|_| NetError::Protocol("bad EZAdaptorCS id"))?;
                let body = rmpv::decode::read_value(&mut cursor)
                    .map_err(|_| NetError::Protocol("bad EZAdaptorCS body"))?;
                let Some(msg_id) = id.as_u64() else {
                    return Err(NetError::Protocol("EZAdaptorCS id is not an integer"));
                };
                let body = match body {
                    Value::Binary(bytes) => Bytes::from(bytes),
                    _ => Bytes::new(),
                };
                self.dispatch(channel, msg_id as u32, body).await;
            }
            Some(method) if method == b"SwitchToAccount" => {
                if let Err(error) = self
                    .shared
                    .world
                    .switch_to_account(self.context(channel))
                    .await
                {
                    warn!(%error, "switch to account failed");
                }
            }
            Some(method) if method == b"OnClientReadyInternal" => {
                let context = self.context(channel);
                if let Some(flags) = reconnect::parse_ready_flags(parameters) {
                    if let Err(error) = self.shared.world.ready(context, flags).await {
                        warn!(%error, "client ready refused");
                    }
                } else {
                    warn!(
                        connection = self.session_id,
                        generation = context.generation,
                        "malformed client ready RPC"
                    );
                }
            }
            Some(method) => {
                debug!(method = %String::from_utf8_lossy(method), "game gate: ignored rpc");
            }
        }
        Ok(())
    }

    async fn dispatch(&self, channel: &ChannelHandle, msg_id: u32, body: Bytes) {
        if let Err(error) = self
            .shared
            .world
            .message(self.context(channel), msg_id, body)
            .await
        {
            warn!(msg_id, %error, "game message refused");
        }
    }
}

impl GameConnectionHandler {
    fn context(&self, channel: &ChannelHandle) -> ConnectionContext {
        let context = ConnectionContext {
            connection_id: self.session_id,
            generation: channel.id(),
        };
        self.state.lock().context = context;
        context
    }
}

async fn reconnect_ban_status(
    accounts: &AccountStore,
    session_id: u64,
    account: String,
    valid_auth: bool,
) -> Option<(String, ReconnectBanStatus)> {
    if !valid_auth {
        return None;
    }
    match accounts.is_banned(&account).await {
        Ok(false) => Some((account, ReconnectBanStatus::Clear)),
        Ok(true) => Some((account, ReconnectBanStatus::Banned)),
        Err(error) => {
            warn!(%error, session_id, "reconnect ban check failed; refusing");
            Some((account, ReconnectBanStatus::Error))
        }
    }
}

impl FrameHandler for GameConnectionHandler {
    fn handle<'a>(
        &'a self,
        channel: ChannelHandle,
        index: u16,
        body: Bytes,
    ) -> BoxFuture<'a, Result<InboundDirective, NetError>> {
        Box::pin(async move {
            match index {
                GAME_REQUEST_ENCRYPT_TOKEN => {
                    let token = GateCrypto::new_handshake_token();
                    self.state.lock().handshake_token = token;
                    channel.send(
                        GAME_RESPONSE_ENCRYPT_TOKEN,
                        EncryptToken { token }.encode_to_vec(),
                    );
                    Ok(InboundDirective::None)
                }
                GAME_CONFIRM_ENCRYPT_KEY => {
                    let request = EncryptKeyString::decode(body.as_ref())
                        .map_err(|_| NetError::Protocol("bad EncryptKeyString"))?;
                    let token = self.state.lock().handshake_token;
                    if token == 0 {
                        return Err(NetError::Protocol("confirm before token"));
                    }
                    let key = self
                        .shared
                        .crypto
                        .open_session_key(&request, token)
                        .map_err(NetError::Crypto)?;
                    channel.enable_encryption(key.clone());
                    channel.send(GAME_CONFIRM_ENCRYPT_KEY_ACK, Void {}.encode_to_vec());
                    Ok(InboundDirective::Enable(key))
                }
                GAME_CONNECT_SERVER => {
                    self.connect_server(&channel, body).await?;
                    Ok(InboundDirective::None)
                }
                GAME_ENTITY_MESSAGE_IN => {
                    self.entity_message(&channel, body).await?;
                    Ok(InboundDirective::None)
                }
                5 => Ok(InboundDirective::None),
                other => {
                    debug!(index = other, "game gate: unknown rpc index");
                    Ok(InboundDirective::None)
                }
            }
        })
    }
}

/// RAII per-address admission count. Only non-loopback addresses are tracked.
struct ConnectionPermit {
    counts: Arc<Mutex<HashMap<std::net::IpAddr, usize>>>,
    ip: std::net::IpAddr,
}

impl Drop for ConnectionPermit {
    fn drop(&mut self) {
        let mut counts = self.counts.lock();
        if let Some(count) = counts.get_mut(&self.ip) {
            *count -= 1;
            if *count == 0 {
                counts.remove(&self.ip);
            }
        }
    }
}

fn try_acquire_connection(
    counts: &Arc<Mutex<HashMap<std::net::IpAddr, usize>>>,
    ip: std::net::IpAddr,
) -> Option<ConnectionPermit> {
    if ip.is_loopback() {
        return Some(ConnectionPermit {
            counts: counts.clone(),
            ip,
        });
    }
    let mut locked = counts.lock();
    let count = locked.entry(ip).or_default();
    if *count >= MAX_CONNECTIONS_PER_IP {
        return None;
    }
    *count += 1;
    Some(ConnectionPermit {
        counts: counts.clone(),
        ip,
    })
}

pub fn spawn_game_gate(
    listener: tokio::net::TcpListener,
    state: Arc<GameGateState>,
    metrics: Arc<Metrics>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let connections: Arc<Mutex<HashMap<std::net::IpAddr, usize>>> =
            Arc::new(Mutex::new(HashMap::new()));
        loop {
            let Ok((socket, remote)) = listener.accept().await else {
                continue;
            };
            let Some(_permit) = try_acquire_connection(&connections, remote.ip()) else {
                state
                    .world
                    .metrics
                    .gate_ip_conn_limited
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                warn!(%remote, "game gate: per-address connection limit reached");
                continue;
            };
            let session_id = state.world.next_session_id();
            let handler = Arc::new(GameConnectionHandler::new(state.clone(), session_id));
            let weak_handler = Arc::downgrade(&handler);
            let policy = ConnectionPolicy::new(HANDSHAKE_TIMEOUT, LOGIN_TIMEOUT, move || {
                weak_handler
                    .upgrade()
                    .is_some_and(|handler| handler.state.lock().account.is_some())
            });
            let world = state.world.clone();
            let disconnect_handler = handler.clone();
            let on_disconnect = Arc::new(move || {
                world.disconnect_now(disconnect_handler.state.lock().context);
            });
            let metrics = metrics.clone();
            tokio::spawn(async move {
                // Keep the permit alive until the socket task has fully exited.
                let _permit = _permit;
                ro3_net::serve_connection_with_policy(
                    socket,
                    handler,
                    metrics,
                    on_disconnect,
                    Some(policy),
                )
                .await;
            });
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gate_deadlines_and_address_limit_match_upstream() {
        assert_eq!(HANDSHAKE_TIMEOUT, Duration::from_secs(30));
        assert_eq!(LOGIN_TIMEOUT, Duration::from_secs(120));
        let counts = Arc::new(Mutex::new(HashMap::new()));
        let ip = "203.0.113.7".parse().unwrap();
        let permits: Vec<_> = (0..MAX_CONNECTIONS_PER_IP)
            .map(|_| try_acquire_connection(&counts, ip).unwrap())
            .collect();
        assert!(try_acquire_connection(&counts, ip).is_none());
        assert!(try_acquire_connection(&counts, "203.0.113.8".parse().unwrap()).is_some());
        drop(permits);
        assert!(try_acquire_connection(&counts, ip).is_some());
        assert!(counts.lock().is_empty());
        let loopback: Vec<_> = (0..MAX_CONNECTIONS_PER_IP + 1)
            .map(|_| try_acquire_connection(&counts, "127.0.0.1".parse().unwrap()).unwrap())
            .collect();
        drop(loopback);
        assert!(counts.lock().is_empty());
    }

    #[tokio::test]
    async fn gate_distinguishes_clear_banned_and_error_ban_checks() {
        let root = std::env::temp_dir().join(format!("ro3-gate-ban-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let db = Arc::new(ro3_db::Db::open(ro3_db::DbConfig::new(root.join("test.db"))).unwrap());
        let accounts = AccountStore::new(db.clone(), false);
        assert_eq!(
            reconnect_ban_status(&accounts, 1, "player".into(), true).await,
            Some(("player".into(), ReconnectBanStatus::Clear))
        );
        accounts.ban("player", "test").await.unwrap();
        assert_eq!(
            reconnect_ban_status(&accounts, 1, "player".into(), true).await,
            Some(("player".into(), ReconnectBanStatus::Banned))
        );
        db.write(|conn| {
            conn.execute_batch("DROP TABLE account_ban")
                .map_err(Into::into)
        })
        .await
        .unwrap();
        assert_eq!(
            reconnect_ban_status(&accounts, 1, "player".into(), true).await,
            Some(("player".into(), ReconnectBanStatus::Error))
        );
        assert!(reconnect_ban_status(&accounts, 1, "player".into(), false)
            .await
            .is_none());
        let _ = std::fs::remove_dir_all(root);
    }
}

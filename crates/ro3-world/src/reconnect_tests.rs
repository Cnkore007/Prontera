use super::*;
use ro3_net::{BoxFuture, FrameHandler, InboundDirective, StreamConverter};
use ro3_proto::phonest::{
    connect_server_req, connect_server_resp, ConnectServerReq, ConnectServerResp, EncryptToken,
    Void,
};
use std::time::Instant;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::task::JoinHandle;

async fn install_friend_push_channel(
    social: &std::sync::Arc<ro3_micro::social::SocialState>,
    role_id: i64,
    friend_role: i64,
    friend_account: &str,
) -> mpsc::Receiver<ro3_net::Outbound> {
    social.friends.link(role_id, friend_role, 1).await.unwrap();
    let (tx, mut rx) = mpsc::channel(16);
    let channel = ChannelHandle::test_channel(tx);
    channel.enable_encryption(vec![0; 16]);
    while rx.try_recv().is_ok() {}
    social
        .pushes
        .register(friend_account.to_string(), channel.id(), channel);
    social
        .bind_role(99, friend_account.to_string(), friend_role)
        .await;
    rx
}

fn next_friend_push(rx: &mut mpsc::Receiver<ro3_net::Outbound>) -> ro3_proto::phonest::MsPush {
    match rx.try_recv().expect("friend push frame") {
        ro3_net::Outbound::Frame { index, body, .. } => {
            assert_eq!(index, 35);
            let push = <ro3_proto::phonest::MsPush as prost::Message>::decode(body.as_ref())
                .expect("decode MsPush");
            assert_eq!(push.org_type.as_deref(), Some("WORLD"));
            assert_eq!(push.service, "FriendService");
            assert!(push.params.is_some());
            push
        }
        _ => panic!("expected a MsPush frame"),
    }
}

#[tokio::test]
async fn world_select_role_binds_after_successful_owner_insert() {
    let mut fixture = Fixture::new(60, true, false).await;
    let role_id = fixture.role_id;
    let account = fixture.state.sessions[&7].account.clone();
    let social = ro3_micro::social::shared_state(
        fixture.state.roles.db().clone(),
        fixture.state.roles.clone(),
    );
    social.unbind_role(7, &account, role_id).await;
    fixture.state.detach_role(7).await.unwrap();
    assert!(social.active.role_for_account(&account).is_none());

    let missing = AccountLoginSelectRoleReq {
        id: i64::MAX,
        ..Default::default()
    };
    fixture
        .state
        .select_role(7, &missing.encode_to_vec())
        .await
        .unwrap();
    assert!(social.active.role_for_account(&account).is_none());
    assert!(!fixture.state.role_owner.contains_key(&role_id));

    let request = AccountLoginSelectRoleReq {
        id: role_id,
        ..Default::default()
    };
    fixture
        .state
        .select_role(7, &request.encode_to_vec())
        .await
        .unwrap();
    assert_eq!(fixture.state.role_owner.get(&role_id), Some(&7));
    assert_eq!(social.active.role_for_account(&account), Some(role_id));
}

#[tokio::test]
async fn world_final_cleanup_unbinds_matching_role_and_emits_offline_once() {
    let mut fixture = Fixture::new(60, true, false).await;
    let role_id = fixture.role_id;
    let friend_role = role_id + 1000;
    let account = fixture.state.sessions[&7].account.clone();
    let social = ro3_micro::social::shared_state(
        fixture.state.roles.db().clone(),
        fixture.state.roles.clone(),
    );
    social.unbind_role(7, &account, role_id).await;
    let mut pushes = install_friend_push_channel(&social, role_id, friend_role, "friend").await;
    social.bind_role(7, account.clone(), role_id).await;
    assert_eq!(next_friend_push(&mut pushes).method, "onFriendSyncStatus");

    fixture.state.final_cleanup(7).await.unwrap();
    assert!(social.active.role_for_account(&account).is_none());
    assert!(social.active.account_for_role(role_id).is_none());
    assert_eq!(next_friend_push(&mut pushes).method, "onFriendSyncStatus");
    assert!(pushes.try_recv().is_err());
}

#[tokio::test]
async fn reconnect_grace_keeps_active_binding_without_status_flap() {
    let mut fixture = Fixture::new(60, true, false).await;
    let role_id = fixture.role_id;
    let friend_role = role_id + 1000;
    let account = fixture.state.sessions[&7].account.clone();
    let social = ro3_micro::social::shared_state(
        fixture.state.roles.db().clone(),
        fixture.state.roles.clone(),
    );
    social.unbind_role(7, &account, role_id).await;
    let mut pushes = install_friend_push_channel(&social, role_id, friend_role, "friend").await;
    social.bind_role(7, account.clone(), role_id).await;
    assert_eq!(next_friend_push(&mut pushes).method, "onFriendSyncStatus");

    fixture.state.disconnect(fixture.context(7)).await;
    assert_eq!(social.active.role_for_account(&account), Some(role_id));
    assert!(pushes.try_recv().is_err());

    fixture
        .state
        .expire_grace(Instant::now() + Duration::from_secs(61))
        .await;
    assert!(social.active.role_for_account(&account).is_none());
    assert_eq!(next_friend_push(&mut pushes).method, "onFriendSyncStatus");
    assert!(pushes.try_recv().is_err());
}

#[tokio::test]
async fn reconnect_after_final_cleanup_rebinds_and_emits_online() {
    let mut fixture = Fixture::new(60, true, false).await;
    let role_id = fixture.role_id;
    let friend_role = role_id + 1000;
    let account = fixture.state.sessions[&7].account.clone();
    let social = ro3_micro::social::shared_state(
        fixture.state.roles.db().clone(),
        fixture.state.roles.clone(),
    );
    social.unbind_role(7, &account, role_id).await;
    let mut pushes = install_friend_push_channel(&social, role_id, friend_role, "friend").await;
    social.bind_role(7, account.clone(), role_id).await;
    assert_eq!(next_friend_push(&mut pushes).method, "onFriendSyncStatus");
    fixture.state.final_cleanup(7).await.unwrap();
    assert_eq!(next_friend_push(&mut pushes).method, "onFriendSyncStatus");
    assert!(social.active.role_for_account(&account).is_none());

    let (tx, _rx) = mpsc::channel(16);
    let channel = ChannelHandle::test_channel(tx);
    fixture
        .state
        .attach(SessionInit {
            id: 7,
            account: account.clone(),
            channel,
        })
        .await
        .unwrap();
    let request = AccountLoginSelectRoleReq {
        id: role_id,
        ..Default::default()
    };
    fixture
        .state
        .select_role(7, &request.encode_to_vec())
        .await
        .unwrap();
    assert_eq!(social.active.role_for_account(&account), Some(role_id));
    assert_eq!(next_friend_push(&mut pushes).method, "onFriendSyncStatus");
    assert!(pushes.try_recv().is_err());
    assert_eq!(
        social.friends.friends(role_id).await.unwrap(),
        vec![friend_role]
    );
}

struct Capture(mpsc::Sender<ChannelHandle>);

struct GateCapture {
    handler: Arc<GameConnectionHandler>,
    captured: mpsc::Sender<ChannelHandle>,
}

impl FrameHandler for Capture {
    fn handle<'a>(
        &'a self,
        channel: ChannelHandle,
        _index: u16,
        _body: Bytes,
    ) -> BoxFuture<'a, Result<InboundDirective, ro3_net::NetError>> {
        Box::pin(async move {
            let _ = self.0.send(channel).await;
            Ok(InboundDirective::None)
        })
    }
}

impl FrameHandler for GateCapture {
    fn handle<'a>(
        &'a self,
        channel: ChannelHandle,
        index: u16,
        body: Bytes,
    ) -> BoxFuture<'a, Result<InboundDirective, ro3_net::NetError>> {
        Box::pin(async move {
            let _ = self.captured.send(channel.clone()).await;
            self.handler.handle(channel, index, body).await
        })
    }
}

struct TestWire {
    stream: TcpStream,
    converter: StreamConverter,
    plain: Vec<u8>,
    channel: ChannelHandle,
}

impl TestWire {
    async fn send(&mut self, index: u16, body: &[u8]) {
        let encrypted = self
            .converter
            .seal(&ro3_net::encode_frame(index, body))
            .unwrap();
        self.stream.write_all(&encrypted).await.unwrap();
    }

    async fn frame(&mut self) -> (u16, Vec<u8>) {
        loop {
            if self.plain.len() >= 6 {
                let length = i32::from_le_bytes(self.plain[..4].try_into().unwrap()) as usize;
                if self.plain.len() >= 4 + length {
                    let index = u16::from_le_bytes(self.plain[4..6].try_into().unwrap());
                    let body = self.plain[6..4 + length].to_vec();
                    self.plain.drain(..4 + length);
                    return (index, body);
                }
            }
            let mut chunk = [0u8; 16 * 1024];
            let read = tokio::time::timeout(Duration::from_secs(3), self.stream.read(&mut chunk))
                .await
                .unwrap()
                .unwrap();
            assert_ne!(read, 0, "transport closed");
            self.plain
                .extend(self.converter.open(&chunk[..read]).unwrap());
        }
    }

    async fn game(&mut self) -> (u32, Vec<u8>) {
        loop {
            let (index, body) = self.frame().await;
            if index != 2 {
                continue;
            }
            let message = EntityMessage::decode(body.as_slice()).unwrap();
            if message.method_name.is_some() || message.parameters.len() < 4 {
                continue;
            }
            let id = u32::from_le_bytes(message.parameters[..4].try_into().unwrap());
            return (id, message.parameters[4..].to_vec());
        }
    }
}

async fn transport() -> (ChannelHandle, TestWire, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut stream = TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let (socket, _) = listener.accept().await.unwrap();
    let (captured, mut receiver) = mpsc::channel(1);
    let server = tokio::spawn(ro3_net::serve_connection(
        socket,
        Arc::new(Capture(captured)),
        Arc::new(ro3_net::Metrics::default()),
        Arc::new(|| {}),
    ));
    stream
        .write_all(&ro3_net::encode_frame(1, b"open"))
        .await
        .unwrap();
    let channel = receiver.recv().await.unwrap();
    let key = vec![7u8; 20];
    channel.enable_encryption(key.clone());
    (
        channel.clone(),
        TestWire {
            stream,
            converter: StreamConverter::new(&key),
            plain: Vec::new(),
            channel: channel.clone(),
        },
        server,
    )
}

fn packed(value: Value) -> Bytes {
    let mut bytes = Vec::new();
    rmpv::encode::write_value(&mut bytes, &value).unwrap();
    Bytes::from(bytes)
}

struct Fixture {
    state: LoopState,
    accounts: Arc<ro3_db::AccountStore>,
    role_id: i64,
    gate_auth: [u8; 16],
    wire: Option<TestWire>,
    _root: std::path::PathBuf,
}

#[tokio::test]
async fn shutdown_drain_revokes_gate_auth_and_refuses_reconnect() {
    let mut fixture = Fixture::new(60, true, false).await;
    let (entity_info, auth) = fixture.request([3; 16]);
    let (_reply, _wait) = oneshot::channel();
    fixture.state.start_drain(Duration::from_secs(5), _reply);
    assert!(fixture
        .state
        .gate_auths
        .verify(&format!("ava-{}", fixture.role_id), &fixture.gate_auth)
        .is_none());
    let (channel, mut wire, server) = transport().await;
    fixture.state.connections.insert(
        99,
        ConnectionBinding {
            context: fixture.context(99),
            role_session_id: 99,
            channel: channel.clone(),
        },
    );
    let accepted = fixture
        .state
        .reconnect_transport(
            fixture.context(99),
            "127.0.0.1".into(),
            reconnect::ReconnectBanStatus::Clear,
            channel,
            entity_info,
            auth,
        )
        .await
        .unwrap();
    assert!(accepted.is_none());
    assert_eq!(wire.frame().await.0, 1);
    assert!(fixture.state.reconnect.by_session(7).is_none());
    server.abort();
}

const SNAPSHOT_IDS: [u32; 9] = [
    msg_id::ITEMS,
    msg_id::EQUIP_INFO,
    msg_id::STORAGE_HOLE_SYNC,
    msg_id::SHOP_SYNC,
    msg_id::ROLE_BASE_INFO,
    msg_id::FUNCTION_OPEN,
    msg_id::BASE_ATTR,
    msg_id::SKILL_DATA_SYNC,
    msg_id::POWER_CHANGE,
];

async fn read_snapshots(wire: &mut TestWire) {
    for expected in SNAPSHOT_IDS {
        assert_eq!(wire.game().await.0, expected);
    }
}

impl Fixture {
    async fn new(grace: u64, ready: bool, loading: bool) -> Self {
        Self::new_with_config(grace, ready, loading, &[], &[]).await
    }

    async fn new_with_config(
        grace: u64,
        ready: bool,
        loading: bool,
        config_files: &[(&str, serde_json::Value)],
        scene_files: &[(&str, serde_json::Value)],
    ) -> Self {
        static NEXT_DIR: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let seq = NEXT_DIR.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "ro3-reconnect-{}-{}-{seq}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("config")).unwrap();
        for (name, value) in config_files {
            std::fs::write(
                root.join("config").join(name),
                serde_json::to_vec(value).unwrap(),
            )
            .unwrap();
        }
        if !scene_files.is_empty() {
            std::fs::create_dir_all(root.join("sceneeditor")).unwrap();
            for (name, value) in scene_files {
                std::fs::write(
                    root.join("sceneeditor").join(name),
                    serde_json::to_vec(value).unwrap(),
                )
                .unwrap();
            }
        }
        let db = Arc::new(ro3_db::Db::open(ro3_db::DbConfig::new(root.join("test.db"))).unwrap());
        let accounts = Arc::new(ro3_db::AccountStore::new(db.clone(), true));
        accounts
            .login_or_register("player", "password", "test", "127.0.0.1")
            .await
            .unwrap();
        let roles = Arc::new(RoleStore::new(db.clone(), 6));
        let row = roles
            .create(NewRole {
                account: "player",
                area: 1,
                name: "Hero",
                sex: 1,
                career: 1000,
                hair: 1,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();
        let (channel, wire, server) = transport().await;
        let channel_id = channel.id();
        let world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(&root))));
        let mut state = LoopState::new(
            WorldConfig {
                reconnect_grace_seconds: grace,
                ..Default::default()
            },
            roles,
            world_data,
            Arc::new(WorldMetrics::default()),
            GateAuthRegistry::new(),
            Arc::new(parking_lot::Mutex::new(reconnect::RefusalLimiter::default())),
        );
        let role = RoleInWorld {
            row: row.clone(),
            scene: row.scene_entry,
            scene_generation: 1,
            instance_id: 0,
            pos: [11.0, 2.0, 13.0],
            face: 4.0,
            scene_loading: loading,
            scene_loading_deadline_ms: 0,
            scene_recovery_required: false,
            checkpoint: Checkpoint {
                id: row.id,
                revision: 0,
                scene: row.scene_entry,
                pos: [11.0, 2.0, 13.0],
                face: 4.0,
            },
            dirty: false,
            last_save: Instant::now(),
            retry_after: None,
            properties: Vec::new(),
            speed_cm: 0,
            allowance: Default::default(),
            walk_hold_until_ms: 0,
            walk_hold_cast_id: 0,
            hp: 10,
            sp: 10,
            dead: false,
            revive_deadline_ms: 0,
            next_swing_ms: 0,
            skill_cds: HashMap::new(),
            skill_cd_starts: HashMap::new(),
            skill_mode_cds: HashMap::new(),
            skill_mode_cd_starts: HashMap::new(),
            skills: Default::default(),
            skills_raw: None,
            stat_plans: Default::default(),
            auto_decompose: Default::default(),
            mvp_info: Default::default(),
            power: PowerSnapshot {
                current: power_unit(0),
                history: power_unit(0),
                package: Default::default(),
            },
            equip_levels: Default::default(),
            card_plans: Default::default(),
            talents: Default::default(),
            talent_attributes: Vec::new(),
            new_activity: Default::default(),
            new_activity_raw: None,
            daily_activity: Default::default(),
            daily_epoch: 0,
            weekly_epoch: 0,
            stage_rewards: Default::default(),
            growth_class: Default::default(),
            items: Vec::new(),
            currency: Vec::new(),
            item_use_times: Default::default(),
            shop: Default::default(),
            appearance: Default::default(),
            growth: Default::default(),
            task_book: None,
            item_cds: HashMap::new(),
            item_group_cds: HashMap::new(),
            buffs: Vec::new(),
            control: Default::default(),
        };
        state.sessions.insert(
            7,
            Session {
                id: 7,
                account: "player".into(),
                channel: channel.clone(),
                self_pending: false,
                reload_generation: None,
                deferred: RefCell::new(DeferredGame::default()),
                stage: Stage::InWorld,
                role: Some(role),
                settings: None,
                sync_versions: HashMap::new(),
                view_limit: crate::aoi::MAX_VIEW,
                name_board_limit: 1000,
                name_board_snapshot: RefCell::new(Vec::new()),
                initial_ready: ready,
                interrupted_casts: Vec::new(),
                unit_team_id: 0,
            },
        );
        state.role_owner.insert(row.id, 7);
        state.scenes.insert(row.scene_entry, HashSet::from([7]));
        state.scene_generations.insert(row.scene_entry, 1);
        state.connections.insert(
            7,
            ConnectionBinding {
                context: reconnect::ConnectionContext {
                    connection_id: 7,
                    generation: 7,
                },
                role_session_id: 7,
                channel,
            },
        );
        state.reconnect.issue(reconnect::ReconnectTicket::new(
            7,
            format!("ava-{}", row.id),
            1,
            [3; 16],
        ));
        state.live_channels.insert(channel_id);
        state.live_transports.insert(7);
        state.reconnect.by_session_mut(7).unwrap().client_ready = ready;
        let gate_auth = state.gate_auths.issue(&format!("ava-{}", row.id), "player");
        tokio::spawn(async move { server.await.unwrap() });
        Self {
            state,
            accounts,
            role_id: row.id,
            gate_auth,
            wire: Some(wire),
            _root: root,
        }
    }

    fn context(&self, id: u64) -> reconnect::ConnectionContext {
        reconnect::ConnectionContext {
            connection_id: id,
            generation: id,
        }
    }

    fn request(&self, auth: [u8; 16]) -> (Option<Bytes>, Option<Bytes>) {
        (
            Some(packed(Value::Array(vec![Value::String(
                format!("ava-{}", self.role_id).into(),
            )]))),
            Some(packed(Value::Binary(auth.to_vec()))),
        )
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self._root);
    }
}

#[tokio::test]
async fn grace_expiry_removes_map_chat_membership_and_history() {
    let mut fixture = Fixture::new(60, true, false).await;
    let scene = fixture.state.sessions[&7].role.as_ref().unwrap().scene;
    let generation = fixture.state.sessions[&7]
        .role
        .as_ref()
        .unwrap()
        .scene_generation;
    assert!(fixture.state.chat.join(7, "4_10111"));
    fixture.state.chat.remember(
        fixture.role_id as u64,
        "4_10111",
        scene,
        generation,
        "before grace".into(),
        String::new(),
        now_ms(),
    );
    fixture.state.disconnect(fixture.context(7)).await;
    assert!(fixture.state.chat.joined(7, "4_10111"));
    assert_eq!(
        fixture
            .state
            .chat
            .replay("4_10111", scene, generation)
            .len(),
        1
    );
    fixture
        .state
        .expire_grace(Instant::now() + Duration::from_secs(61))
        .await;
    assert!(!fixture.state.chat.joined(7, "4_10111"));
    assert!(fixture
        .state
        .chat
        .replay("4_10111", scene, generation)
        .is_empty());
    assert!(fixture.state.sessions.is_empty());
}

#[tokio::test]
async fn detaching_a_role_removes_map_chat_state() {
    let mut fixture = Fixture::new(60, true, false).await;
    let scene = fixture.state.sessions[&7].role.as_ref().unwrap().scene;
    let generation = fixture.state.sessions[&7]
        .role
        .as_ref()
        .unwrap()
        .scene_generation;
    assert!(fixture.state.chat.join(7, "4_10111"));
    fixture.state.chat.remember(
        fixture.role_id as u64,
        "4_10111",
        scene,
        generation,
        "before detach".into(),
        String::new(),
        now_ms(),
    );
    fixture.state.detach_role(7).await.unwrap();
    assert!(!fixture.state.chat.joined(7, "4_10111"));
    assert!(fixture
        .state
        .chat
        .replay("4_10111", scene, generation)
        .is_empty());
    assert!(fixture.state.reconnect.by_session(7).is_none());
    assert_eq!(fixture.state.sessions[&7].stage, Stage::RoleScreen);
}

async fn assert_reconnect_ban_refused_with_final_cleanup() {
    let mut fixture = Fixture::new(60, true, false).await;
    let refused_before = fixture.state.metrics.refused.load(Ordering::Relaxed);
    fixture.state.disconnect(fixture.context(7)).await;
    fixture.accounts.ban("player", "test").await.unwrap();
    let (channel, mut wire, server) = transport().await;
    let (entity_info, auth) = fixture.request([3; 16]);
    assert!(fixture
        .state
        .reconnect_transport(
            fixture.context(99),
            "127.0.0.1".into(),
            reconnect::ReconnectBanStatus::Banned,
            channel.clone(),
            entity_info,
            auth,
        )
        .await
        .unwrap()
        .is_none());
    assert_eq!(
        fixture.state.metrics.refused.load(Ordering::Relaxed),
        refused_before + 1
    );
    let (index, body) = wire.frame().await;
    assert_eq!(index, 1);
    assert_eq!(
        ConnectServerResp::decode(body.as_slice()).unwrap().r#type,
        connect_server_resp::RespType::ReconnectRefused as i32
    );
    assert!(fixture.state.sessions.is_empty());
    assert!(fixture.state.connections.is_empty());
    assert!(fixture.state.role_owner.is_empty());
    assert!(fixture.state.reconnect.by_session(7).is_none());
    assert!(fixture
        .state
        .gate_auths
        .verify(&format!("ava-{}", fixture.role_id), &fixture.gate_auth)
        .is_none());
    assert!(fixture
        .state
        .resolve_connection(fixture.context(99))
        .is_none());
    assert_eq!(fixture.state.limiter.lock().bucket_len("ip:127.0.0.1"), 1);
    assert_eq!(
        fixture
            .state
            .limiter
            .lock()
            .bucket_len(&format!("entity:ava-{}", fixture.role_id)),
        1
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(50), wire.frame())
            .await
            .is_err()
    );
    server.abort();
}

#[tokio::test]
async fn account_banned_during_grace_refuses_reconnect_and_cleans_finally() {
    assert_reconnect_ban_refused_with_final_cleanup().await;
}

#[tokio::test]
async fn reconnect_ban_check_error_preserves_grace_for_retry() {
    let mut fixture = Fixture::new(60, true, false).await;
    fixture.state.disconnect(fixture.context(7)).await;
    let old_ticket = fixture.state.reconnect.by_session(7).unwrap().wire_auth();
    let old_grace = fixture.state.reconnect.by_session(7).unwrap().grace_until;
    let (channel, mut wire, server) = transport().await;
    let (entity_info, auth) = fixture.request([3; 16]);
    assert!(fixture
        .state
        .reconnect_transport(
            fixture.context(99),
            "127.0.0.1".into(),
            reconnect::ReconnectBanStatus::Error,
            channel,
            entity_info,
            auth,
        )
        .await
        .unwrap()
        .is_none());
    let (index, body) = wire.frame().await;
    assert_eq!(index, 1);
    assert_eq!(
        ConnectServerResp::decode(body.as_slice()).unwrap().r#type,
        connect_server_resp::RespType::ReconnectRefused as i32
    );
    assert!(fixture.state.sessions.contains_key(&7));
    assert_eq!(
        fixture.state.reconnect.by_session(7).unwrap().wire_auth(),
        old_ticket
    );
    assert_eq!(
        fixture.state.reconnect.by_session(7).unwrap().grace_until,
        old_grace
    );
    assert_eq!(fixture.state.grace_expiries.len(), 1);
    assert_eq!(fixture.state.limiter.lock().bucket_len("ip:127.0.0.1"), 1);
    assert_eq!(
        fixture
            .state
            .limiter
            .lock()
            .bucket_len(&format!("entity:ava-{}", fixture.role_id)),
        1
    );
    let (channel, mut wire, server2) = transport().await;
    let (entity_info, auth) = fixture.request([3; 16]);
    assert!(fixture
        .state
        .reconnect_transport(
            fixture.context(100),
            "127.0.0.1".into(),
            reconnect::ReconnectBanStatus::Clear,
            channel,
            entity_info,
            auth,
        )
        .await
        .unwrap()
        .is_some());
    assert_eq!(wire.frame().await.0, 1);
    assert_eq!(
        fixture.state.resolve_connection(fixture.context(100)),
        Some(7)
    );
    server.abort();
    server2.abort();
}

#[tokio::test]
async fn reconnect_replays_interrupted_chant_and_retained_cooldowns() {
    let mut fixture = Fixture::new(60, true, false).await;
    let now = now_ms();
    let role_id = fixture.role_id;
    fixture
        .state
        .sessions
        .get_mut(&7)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .skill_cds
        .insert(42, now + 5000);
    fixture
        .state
        .sessions
        .get_mut(&7)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .skill_cd_starts
        .insert(42, now - 1500);
    let role = fixture
        .state
        .sessions
        .get_mut(&7)
        .unwrap()
        .role
        .as_mut()
        .unwrap();
    role.item_cds.insert(501, now + 7000);
    role.item_group_cds.insert(7, now + 9000);
    let root = fixture._root.clone();
    std::fs::write(
        root.join("config/ItemConfig.json"),
        r#"{"501":{"_iID":501,"_iType":9,"_iStackLimit":100,"_kCDGroup":[7,9000]}}"#,
    )
    .unwrap();
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(&root))));
    fixture.state.pending_swings.push(PendingSwing {
        role: role_id,
        target: 1,
        skill: 42,
        session_id: 1234,
        at_ms: now + 1000,
        heal: false,
        buff: false,
        area: false,
        center: [0.0; 3],
        face: 0.0,
        started_ms: now - 100,
        chant_ms: 1000,
    });
    fixture.state.disconnect(fixture.context(7)).await;
    assert_eq!(fixture.state.sessions[&7].interrupted_casts, vec![1234]);
    let (channel, mut wire, server) = transport().await;
    let (entity_info, auth) = fixture.request([3; 16]);
    fixture
        .state
        .reconnect_transport(
            reconnect::ConnectionContext {
                connection_id: 99,
                generation: channel.id(),
            },
            "127.0.0.1".into(),
            reconnect::ReconnectBanStatus::Clear,
            channel,
            entity_info,
            auth,
        )
        .await
        .unwrap();
    for _ in 0..3 {
        wire.frame().await;
    }
    fixture
        .state
        .client_ready(
            reconnect::ConnectionContext {
                connection_id: 99,
                generation: fixture.state.sessions[&7].channel.id(),
            },
            [true, true, true],
        )
        .await;
    assert_eq!(wire.game().await.0, msg_id::LOGIN_RECONNECT);
    assert_eq!(wire.game().await.0, msg_id::ENTITY_SELF);
    assert_eq!(wire.game().await.0, msg_id::SELF_INFO_END_FRAME_NOTIFY);
    let (id, body) = wire.game().await;
    assert_eq!(id, msg_id::SKILL_END);
    let ended = SkillEndNotify::decode(body.as_slice()).unwrap();
    assert_eq!(ended.src_id, role_id);
    assert_eq!(ended.session_id, 1234);
    assert_eq!(
        ended.r#type,
        ro3_proto::romsg::skill_end_notify::SkillEndType::Interrupted as i32
    );
    let (id, body) = wire.game().await;
    assert_eq!(id, msg_id::SKILL_CD_NOTIFY);
    let skills = SkillCdNotify::decode(body.as_slice()).unwrap();
    assert_eq!(skills.infos.len(), 1);
    assert_eq!(skills.infos[0].skill_id, 42);
    assert_eq!(skills.uuid, role_id);
    assert_eq!(skills.infos[0].skill_mode, 0);
    assert_eq!(skills.infos[0].cd_start_timestamp_ms, (now - 1500) as i64);
    assert_eq!(skills.infos[0].cd_end_timestamp_ms, (now + 5000) as i64);
    assert_eq!(
        skills.infos[0].cd_end_timestamp_ms - skills.infos[0].cd_start_timestamp_ms,
        6500
    );
    assert!(skills.not_play_cd_refresh_effect);
    let (id, body) = wire.game().await;
    assert_eq!(id, msg_id::ITEMS_CD_NOTIFY);
    let items = ItemsCdNotify::decode(body.as_slice()).unwrap();
    let item = items
        .items
        .iter()
        .find(|item| item.item_id == 501 && item.item_cd > 0)
        .unwrap();
    assert_eq!(item.item_cd, (now + 7000) as i64);
    assert_eq!(item.share_cd, (now + 9000) as i64);
    assert_eq!(
        fixture.state.sessions[&7]
            .role
            .as_ref()
            .unwrap()
            .skill_cds
            .get(&42),
        Some(&(now + 5000))
    );
    server.abort();
}

#[tokio::test]
async fn stale_generation_with_same_connection_id_is_rejected() {
    let mut fixture = Fixture::new(60, true, false).await;
    let auth = fixture.state.reconnect.by_session(7).unwrap().wire_auth();
    let (channel, mut wire, server) = transport().await;
    let (entity_info, candidate) = fixture.request([3; 16]);
    assert!(fixture
        .state
        .reconnect_transport(
            reconnect::ConnectionContext {
                connection_id: 7,
                generation: channel.id()
            },
            "127.0.0.1".into(),
            reconnect::ReconnectBanStatus::Clear,
            channel,
            entity_info,
            candidate,
        )
        .await
        .unwrap()
        .is_none());
    assert_eq!(wire.frame().await.0, 1);
    assert_eq!(
        fixture.state.reconnect.by_session(7).unwrap().wire_auth(),
        auth
    );
    assert_eq!(
        fixture.state.resolve_connection(fixture.context(7)),
        Some(7)
    );
    server.abort();
}

#[tokio::test]
async fn fresh_attach_uses_channel_generation_and_rejects_stale_messages() {
    let mut fixture = Fixture::new(60, true, false).await;
    let (channel, mut wire, server) = transport().await;
    let generation = channel.id();
    fixture
        .state
        .attach(SessionInit {
            id: 99,
            account: "other".into(),
            channel,
        })
        .await
        .unwrap();
    assert_eq!(
        fixture.state.connections[&99].context.generation,
        generation
    );
    fixture
        .state
        .handle(99, msg_id::HEARTBEAT, Bytes::new())
        .await
        .unwrap();
    assert_eq!(wire.game().await.0, msg_id::HEARTBEAT);
    fixture
        .state
        .connections
        .get_mut(&99)
        .unwrap()
        .context
        .generation = generation + 1;
    let stale = reconnect::ConnectionContext {
        connection_id: 99,
        generation,
    };
    assert!(fixture.state.resolve_connection(stale).is_none());
    assert!(tokio::time::timeout(Duration::from_millis(30), wire.game())
        .await
        .is_err());
    server.abort();
}

#[tokio::test]
async fn ready_before_role_select_is_transferred_to_new_ticket() {
    let mut fixture = Fixture::new(60, false, false).await;
    fixture.state.reconnect.revoke_session(7);
    fixture.state.role_owner.remove(&fixture.role_id);
    fixture
        .state
        .client_ready(fixture.context(7), [true, false, false])
        .await;
    assert!(fixture.state.sessions[&7].initial_ready);
    let role = fixture.state.roles.get(fixture.role_id).await.unwrap();
    fixture
        .state
        .select_role(
            7,
            &AccountLoginSelectRoleReq {
                area_id: 1,
                id: role.unwrap().id,
                account: "player".into(),
                ..Default::default()
            }
            .encode_to_vec(),
        )
        .await
        .unwrap();
    fixture
        .state
        .sessions
        .get_mut(&7)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .scene_loading = false;
    fixture
        .state
        .scenes
        .entry(fixture.state.sessions[&7].role.as_ref().unwrap().scene)
        .or_default()
        .insert(7);
    assert!(fixture.state.reconnect.by_session(7).unwrap().client_ready);
    assert!(fixture.state.eligible_for_grace(7));
    fixture.state.disconnect(fixture.context(7)).await;
    assert!(fixture
        .state
        .reconnect
        .by_session(7)
        .unwrap()
        .grace_until
        .is_some());
}

#[tokio::test]
async fn grace_expiry_and_fallback_do_not_scan_unrelated_sessions() {
    let mut fixture = Fixture::new(60, true, false).await;
    let mut unrelated = fixture.state.sessions[&7].clone();
    unrelated.id = 8;
    fixture.state.sessions.insert(8, unrelated);
    fixture
        .state
        .reconnect
        .issue(reconnect::ReconnectTicket::new(
            8,
            "ava-unrelated".into(),
            1,
            [9; 16],
        ));
    fixture
        .state
        .reconnect
        .by_session_mut(8)
        .unwrap()
        .grace_until = Some(Instant::now() - Duration::from_nanos(1));
    let token = reconnect::ResyncToken {
        session_id: 8,
        revision: 0,
        generation: 8,
    };
    fixture.state.reconnect.by_session_mut(8).unwrap().resync = Some(token);
    fixture
        .state
        .resync_fallbacks
        .insert(8, Instant::now() - Duration::from_nanos(1));
    fixture.state.expire_grace(Instant::now()).await;
    assert!(fixture.state.sessions.contains_key(&8));
    fixture
        .state
        .tick_deadlines(Instant::now() + Duration::from_secs(4));
    assert!(fixture.state.sessions.contains_key(&8));
    assert!(fixture.state.resync_fallbacks.is_empty());
    assert!(fixture
        .state
        .reconnect
        .by_session(8)
        .unwrap()
        .resync
        .is_none());
}

#[tokio::test]
async fn incoming_close_during_gate_ban_validation_preserves_old_transport_and_auth() {
    let root = std::env::temp_dir().join(format!("ro3-gate-close-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("config")).unwrap();
    let mut db_config = ro3_db::DbConfig::new(root.join("test.db"));
    db_config.read_pool = 1;
    let db = Arc::new(ro3_db::Db::open(db_config).unwrap());
    let accounts = Arc::new(ro3_db::AccountStore::new(db.clone(), true));
    accounts
        .login_or_register("player", "password", "test", "127.0.0.1")
        .await
        .unwrap();
    let sign = ro3_db::accounts::issue_engine_sign(&accounts, "player")
        .await
        .unwrap();
    let roles = Arc::new(RoleStore::new(db.clone(), 6));
    let role = roles
        .create(NewRole {
            account: "player",
            area: 1,
            name: "Hero",
            sex: 1,
            career: 1000,
            hair: 1,
            spawn: Spawn::default(),
        })
        .await
        .unwrap();
    let world = WorldHandle::start(
        WorldConfig::default(),
        roles,
        Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(&root)))),
        Arc::new(AtomicU64::new(0)),
        GateAuthRegistry::new(),
    );
    let shared = Arc::new(GameGateState {
        crypto: Arc::new(ro3_crypto::GateCrypto::load_or_create(&root).unwrap()),
        accounts,
        world: world.clone(),
    });
    let handler = Arc::new(GameConnectionHandler::new(shared.clone(), 1));
    let (old_channel, mut old_wire, old_server) = transport().await;
    handler
        .handle(
            old_channel.clone(),
            3,
            ConnectServerReq {
                r#type: connect_server_req::ReqType::NewConnection as i32,
                token: Some(
                    packed(Value::Map(vec![(
                        Value::String("Sign".into()),
                        Value::String(sign.into()),
                    )]))
                    .to_vec(),
                ),
                ..Default::default()
            }
            .encode_to_vec()
            .into(),
        )
        .await
        .unwrap();
    for _ in 0..3 {
        old_wire.frame().await;
    }
    let mut select = msg_id::LOGIN_ROLE_SELECT.to_le_bytes().to_vec();
    select.extend_from_slice(
        &AccountLoginSelectRoleReq {
            area_id: 1,
            id: role.id,
            account: "player".into(),
            ..Default::default()
        }
        .encode_to_vec(),
    );
    handler
        .handle(
            old_channel.clone(),
            4,
            EntityMessage {
                parameters: select,
                ..Default::default()
            }
            .encode_to_vec()
            .into(),
        )
        .await
        .unwrap();
    let (entity_info, auth) = loop {
        let (index, body) = old_wire.frame().await;
        if index != 4 {
            continue;
        }
        let info = ChannelEntityInfo::decode(body.as_slice()).unwrap();
        if info.r#type.as_deref() != Some(b"ClientAvatar") {
            continue;
        }
        let value = ro3_micro::msgpack::decode(info.reconnect_info.as_deref().unwrap()).unwrap();
        let auth = ro3_micro::msgpack::map_get(&value, "Auth")
            .and_then(|value| match value {
                Value::Binary(bytes) => ro3_micro::msgpack::decode(bytes),
                _ => None,
            })
            .and_then(|value| value.as_str().map(hex::decode))
            .transpose()
            .unwrap()
            .unwrap();
        let mailbox = ro3_micro::msgpack::map_get(&value, "Mailbox")
            .and_then(|value| match value {
                Value::Binary(bytes) => ro3_micro::msgpack::decode(bytes),
                _ => None,
            })
            .unwrap();
        let mut bytes = Vec::new();
        rmpv::encode::write_value(&mut bytes, &mailbox).unwrap();
        old_wire.frame().await;
        break (Bytes::from(bytes), auth);
    };
    let mut ready = Vec::new();
    for flag in [true, false, false] {
        rmpv::encode::write_value(&mut ready, &Value::Boolean(flag)).unwrap();
    }
    handler
        .handle(
            old_channel.clone(),
            4,
            EntityMessage {
                method_name: Some(b"OnClientReadyInternal".into()),
                parameters: ready,
                ..Default::default()
            }
            .encode_to_vec()
            .into(),
        )
        .await
        .unwrap();
    let mut loaded = msg_id::SCENE_LOADED.to_le_bytes().to_vec();
    loaded.extend_from_slice(
        &SceneLoadedReq {
            scene_id: role.scene_entry,
            ..Default::default()
        }
        .encode_to_vec(),
    );
    handler
        .handle(
            old_channel.clone(),
            4,
            EntityMessage {
                parameters: loaded,
                ..Default::default()
            }
            .encode_to_vec()
            .into(),
        )
        .await
        .unwrap();
    while tokio::time::timeout(Duration::from_millis(30), old_wire.frame())
        .await
        .is_ok()
    {}
    old_channel.close();
    world.disconnect_now(reconnect::ConnectionContext {
        connection_id: 1,
        generation: old_channel.id(),
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        world
            .reconnect_account(&format!("ava-{}", role.id))
            .await
            .unwrap(),
        Some("player".into())
    );
    let replacement_handler = Arc::new(GameConnectionHandler::new(shared, 2));
    let (incoming, _closed_wire, incoming_server) = transport().await;
    let request = ConnectServerReq {
        r#type: connect_server_req::ReqType::ReConnection as i32,
        entity_info: Some(entity_info.to_vec()),
        auth: Some(packed(Value::Binary(auth.clone())).to_vec()),
        ..Default::default()
    }
    .encode_to_vec();
    // Wait for the initial world tick (which runs tick_market -> active_stalls on
    // the shared read pool) before monopolizing the single read connection.
    tokio::time::timeout(Duration::from_secs(2), async {
        while world.metrics.ticks_total.load(Ordering::Relaxed) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("initial world tick did not complete");
    let (locked_tx, locked_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let lock_db = db.clone();
    let lock_thread = tokio::spawn(async move {
        lock_db
            .read(move |_conn| {
                let _ = locked_tx.send(());
                let _ = release_rx.recv();
                Ok(())
            })
            .await
            .unwrap();
    });
    locked_rx.await.unwrap();
    let mut admission = Box::pin(replacement_handler.handle(incoming.clone(), 3, request.into()));
    tokio::select! {
        _ = &mut admission => panic!("ban validation did not wait for the exclusive DB lock"),
        _ = tokio::time::sleep(Duration::from_millis(50)) => {}
    }
    tokio::time::timeout(Duration::from_millis(200), world.online())
        .await
        .expect("world loop stalled on AccountStore");
    incoming.close();
    release_tx.send(()).unwrap();
    (&mut admission).await.unwrap();
    lock_thread.await.unwrap();
    let (retry, mut retry_wire, retry_server) = transport().await;
    replacement_handler
        .handle(
            retry.clone(),
            3,
            ConnectServerReq {
                r#type: connect_server_req::ReqType::ReConnection as i32,
                entity_info: Some(entity_info.to_vec()),
                auth: Some(packed(Value::Binary(auth)).to_vec()),
                ..Default::default()
            }
            .encode_to_vec()
            .into(),
        )
        .await
        .unwrap();
    assert_eq!(retry_wire.frame().await.0, 1);
    assert_eq!(retry_wire.frame().await.0, 4);
    assert_eq!(retry_wire.frame().await.0, 2);
    old_server.abort();
    incoming_server.abort();
    retry_server.abort();
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn valid_ticket_ignores_a_full_nat_ip_bucket() {
    let mut fixture = Fixture::new(60, true, false).await;
    fixture.state.disconnect(fixture.context(7)).await;
    for id in 100..105 {
        let (channel, _wire, server) = transport().await;
        let (entity_info, auth) = fixture.request([0; 16]);
        assert!(fixture
            .state
            .reconnect_transport(
                fixture.context(id),
                "203.0.113.7".into(),
                reconnect::ReconnectBanStatus::Clear,
                channel,
                entity_info,
                auth,
            )
            .await
            .unwrap()
            .is_none());
        server.abort();
    }
    assert_eq!(fixture.state.limiter.lock().bucket_len("ip:203.0.113.7"), 5);
    let (channel, mut wire, server) = transport().await;
    let (entity_info, auth) = fixture.request([3; 16]);
    assert!(fixture
        .state
        .reconnect_transport(
            fixture.context(105),
            "203.0.113.7".into(),
            reconnect::ReconnectBanStatus::Clear,
            channel,
            entity_info,
            auth,
        )
        .await
        .unwrap()
        .is_some());
    assert_eq!(wire.frame().await.0, 1);
    assert_eq!(
        fixture.state.resolve_connection(fixture.context(105)),
        Some(7)
    );
    server.abort();
}

#[tokio::test]
async fn outbound_liveness_uses_stable_session_not_binding_scan() {
    let mut fixture = Fixture::new(60, true, false).await;
    let mut wire = fixture.wire.take().unwrap();
    fixture.state.live_transports.remove(&7);
    fixture
        .state
        .send_game(7, msg_id::GET_REWARD, &Void::default());
    assert!(fixture.state.sessions[&7]
        .deferred
        .borrow()
        .contains(msg_id::GET_REWARD));
    assert!(tokio::time::timeout(Duration::from_millis(50), wire.game())
        .await
        .is_err());
    let (other_channel, _other_wire, other_server) = transport().await;
    fixture.state.connections.insert(
        99,
        ConnectionBinding {
            context: fixture.context(99),
            role_session_id: 7,
            channel: other_channel,
        },
    );
    fixture.state.live_transports.insert(7);
    fixture
        .state
        .send_game(7, msg_id::ITEMS, &DbItemsInfoIncrement::default());
    assert_eq!(wire.game().await.0, msg_id::ITEMS);
    other_server.abort();
}

#[tokio::test]
async fn pending_resync_delivers_control_replies_but_not_gameplay() {
    let mut fixture = Fixture::new(60, true, false).await;
    fixture.state.disconnect(fixture.context(7)).await;
    let (channel, mut wire, server) = transport().await;
    let (entity_info, auth) = fixture.request([3; 16]);
    assert!(fixture
        .state
        .reconnect_transport(
            fixture.context(99),
            "127.0.0.1".into(),
            reconnect::ReconnectBanStatus::Clear,
            channel,
            entity_info,
            auth,
        )
        .await
        .unwrap()
        .is_some());
    for _ in 0..3 {
        wire.frame().await;
    }
    fixture
        .state
        .handle(7, msg_id::HEARTBEAT, Bytes::new())
        .await
        .unwrap();
    assert_eq!(wire.game().await.0, msg_id::HEARTBEAT);
    fixture.state.send_game(
        7,
        msg_id::ONE_PROPERTY_CHANGE,
        &OnePropertyChange::default(),
    );
    for msg_id in [
        msg_id::LOGOUT,
        msg_id::PRE_SWITCH_ROLE,
        msg_id::CLIENT_ENTER_MAIN_UI,
        msg_id::API_ERROR,
    ] {
        fixture.state.send_game(7, msg_id, &Void::default());
        assert_eq!(wire.game().await.0, msg_id);
    }
    assert!(tokio::time::timeout(Duration::from_millis(50), wire.game())
        .await
        .is_err());
    assert!(fixture.state.sessions[&7].self_pending);
    server.abort();
}

#[tokio::test]
async fn pending_resync_delivers_save_setting_and_scene_loaded_direct_replies_only() {
    let mut fixture = Fixture::new(60, true, false).await;
    fixture.state.disconnect(fixture.context(7)).await;
    let (channel, mut wire, server) = transport().await;
    let (entity_info, auth) = fixture.request([3; 16]);
    assert!(fixture
        .state
        .reconnect_transport(
            fixture.context(99),
            "127.0.0.1".into(),
            reconnect::ReconnectBanStatus::Clear,
            channel,
            entity_info,
            auth,
        )
        .await
        .unwrap()
        .is_some());
    for _ in 0..3 {
        wire.frame().await;
    }
    fixture
        .state
        .handle(
            7,
            msg_id::SAVE_SETTING,
            SaveSettingReq::default().encode_to_vec().into(),
        )
        .await
        .unwrap();
    assert_eq!(wire.game().await.0, msg_id::SAVE_SETTING);
    fixture
        .state
        .handle(
            7,
            msg_id::SCENE_LOADED,
            SceneLoadedReq {
                scene_id: fixture.state.sessions[&7]
                    .role
                    .as_ref()
                    .unwrap()
                    .row
                    .scene_entry,
                ..Default::default()
            }
            .encode_to_vec()
            .into(),
        )
        .await
        .unwrap();
    assert_eq!(wire.game().await.0, msg_id::SCENE_LOADED);
    let (peer_channel, mut peer_wire, peer_server) = transport().await;
    let mut peer = fixture.state.sessions[&7].clone();
    peer.id = 8;
    peer.self_pending = false;
    peer.channel = peer_channel;
    fixture.state.sessions.insert(8, peer);
    fixture
        .state
        .scenes
        .get_mut(&fixture.state.sessions[&7].role.as_ref().unwrap().scene)
        .unwrap()
        .insert(8);
    fixture
        .state
        .handle(
            7,
            msg_id::WALK,
            WalkReq {
                pos: Some(ro3_proto::romsg::Vec3 {
                    x: 2.0,
                    y: 0.0,
                    z: 2.0,
                }),
                ..Default::default()
            }
            .encode_to_vec()
            .into(),
        )
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(50), peer_wire.game())
            .await
            .is_err()
    );
    peer_server.abort();
    assert!(fixture.state.sessions[&7].self_pending);
    assert!(fixture.state.sessions[&7]
        .deferred
        .borrow()
        .packets
        .is_empty());
    assert!(tokio::time::timeout(Duration::from_millis(50), wire.game())
        .await
        .is_err());
    server.abort();
}

#[test]
fn resync_fallback_deadline_uses_swap_completion_after_slow_validation() {
    let validation_started = Instant::now();
    let swapped_at = validation_started + Duration::from_secs(30);
    let deadline = resync_fallback_deadline(swapped_at);
    assert_eq!(deadline, swapped_at + Duration::from_secs(3));
    assert!(deadline > swapped_at);
    assert!(deadline - validation_started > Duration::from_secs(3));
}

#[tokio::test]
async fn dead_role_resync_delivers_exactly_one_revive_info() {
    for queued in [false, true] {
        let mut fixture = Fixture::new(60, true, false).await;
        fixture.state.disconnect(fixture.context(7)).await;
        fixture
            .state
            .sessions
            .get_mut(&7)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .dead = true;
        if queued {
            fixture.state.send_revive_info(7, true);
        }
        let (channel, mut wire, server) = transport().await;
        let (entity_info, auth) = fixture.request([3; 16]);
        assert!(fixture
            .state
            .reconnect_transport(
                fixture.context(99),
                "127.0.0.1".into(),
                reconnect::ReconnectBanStatus::Clear,
                channel,
                entity_info,
                auth,
            )
            .await
            .unwrap()
            .is_some());
        for _ in 0..3 {
            wire.frame().await;
        }
        fixture
            .state
            .client_ready(fixture.context(99), [true, true, true])
            .await;
        let baseline = [
            msg_id::LOGIN_RECONNECT,
            msg_id::ENTITY_SELF,
            msg_id::SELF_INFO_END_FRAME_NOTIFY,
            msg_id::BUFF_UPDATE,
            msg_id::SYNC_AOI_VIEW,
        ];
        let mut ids = Vec::new();
        for expected in baseline.into_iter().chain(SNAPSHOT_IDS) {
            let (id, _) = wire.game().await;
            assert_eq!(id, expected);
            ids.push(id);
        }
        let (id, body) = wire.game().await;
        assert_eq!(id, msg_id::REVIVE_INFO);
        assert!(
            SyncClientPlayerReviveInfoNtf::decode(body.as_slice())
                .unwrap()
                .b_dead
        );
        assert!(tokio::time::timeout(Duration::from_millis(50), wire.game())
            .await
            .is_err());
        assert!(fixture.state.sessions[&7]
            .deferred
            .borrow()
            .packets
            .is_empty());
        server.abort();
    }
}

#[tokio::test]
async fn closed_channel_cannot_attach_or_reattach() {
    let mut fixture = Fixture::new(60, true, false).await;
    let (closed, _wire, server) = transport().await;
    closed.close();
    assert!(fixture
        .state
        .attach(SessionInit {
            id: 99,
            account: "player".into(),
            channel: closed.clone(),
        })
        .await
        .is_err());
    assert!(!fixture.state.sessions.contains_key(&99));
    assert!(!fixture.state.connections.contains_key(&99));
    assert!(!fixture.state.live_channels.contains(&99));
    fixture.state.detach_role(7).await.unwrap();
    assert!(fixture
        .state
        .reattach_account(fixture.context(7), "player".into(), closed)
        .await
        .is_err());
    assert!(fixture.state.sessions[&7].role.is_none());
    assert!(fixture.state.sessions[&7]
        .channel
        .same_channel(&fixture.state.connections[&7].channel));
    server.abort();
}

#[tokio::test]
async fn reattach_replaces_channel_liveness_and_preserves_stable_transport() {
    let mut fixture = Fixture::new(60, true, false).await;
    let old_channel_id = fixture.state.sessions[&7].channel.id();
    fixture.state.detach_role(7).await.unwrap();
    let (channel, mut wire, server) = transport().await;
    let new_channel_id = channel.id();
    fixture
        .state
        .reattach_account(fixture.context(7), "player".into(), channel)
        .await
        .unwrap();
    let replacement_context = reconnect::ConnectionContext {
        connection_id: 7,
        generation: new_channel_id,
    };
    assert!(!fixture.state.live_channels.contains(&old_channel_id));
    assert!(fixture.state.live_channels.contains(&new_channel_id));
    assert!(fixture.state.live_transports.contains(&7));
    fixture
        .state
        .handle(7, msg_id::HEARTBEAT, Bytes::new())
        .await
        .unwrap();
    assert_eq!(wire.game().await.0, msg_id::HEARTBEAT);
    fixture.state.disconnect(replacement_context).await;
    assert!(!fixture.state.live_channels.contains(&new_channel_id));
    assert!(!fixture.state.live_transports.contains(&7));
    server.abort();
}

#[tokio::test]
async fn initial_avatar_keeps_nested_reconnect_shape_and_separate_binary_gate_auth() {
    let mut fixture = Fixture::new(60, false, false).await;
    let row = fixture
        .state
        .roles
        .get(fixture.role_id)
        .await
        .unwrap()
        .unwrap();
    fixture.state.create_avatar(7, &row);
    let mut wire = fixture.wire.take().unwrap();
    let (index, body) = wire.frame().await;
    assert_eq!(index, 4);
    let avatar = ChannelEntityInfo::decode(body.as_slice()).unwrap();
    assert_eq!(avatar.r#type.as_deref(), Some(b"ClientAvatar".as_slice()));
    assert_eq!(avatar.channel_id, Some(2));
    let info = ro3_micro::msgpack::decode(avatar.reconnect_info.as_deref().unwrap()).unwrap();
    let auth = ro3_micro::msgpack::map_get(&info, "Auth")
        .and_then(|value| value.as_slice())
        .unwrap();
    let auth = ro3_micro::msgpack::decode(auth).unwrap();
    let auth = auth.as_str().unwrap();
    assert_eq!(auth.len(), 32);
    assert_eq!(
        reconnect::parse_auth(&packed(Value::String(auth.into()))),
        Some([3; 16])
    );
    let mailbox = ro3_micro::msgpack::map_get(&info, "Mailbox")
        .and_then(|value| value.as_slice())
        .unwrap();
    let mailbox = ro3_micro::msgpack::decode(mailbox).unwrap();
    assert_eq!(
        mailbox,
        Value::Array(
            fixture
                .state
                .reconnect
                .by_session(7)
                .unwrap()
                .mailbox
                .clone()
        )
    );
    let (index, body) = wire.frame().await;
    assert_eq!(index, 2);
    let message = EntityMessage::decode(body.as_slice()).unwrap();
    assert_eq!(
        message.method_name.as_deref(),
        Some(b"OnGetAuth".as_slice())
    );
    let mut cursor = message.parameters.as_slice();
    assert_eq!(
        rmpv::decode::read_value(&mut cursor).unwrap().as_str(),
        Some(format!("ava-{}", fixture.role_id).as_str())
    );
    assert_eq!(
        rmpv::decode::read_value(&mut cursor).unwrap().as_bool(),
        Some(false)
    );
    assert_eq!(
        rmpv::decode::read_value(&mut cursor).unwrap().as_bool(),
        Some(false)
    );
    let Value::Binary(gate_auth) = rmpv::decode::read_value(&mut cursor).unwrap() else {
        panic!("gate auth not binary")
    };
    assert_eq!(
        fixture
            .state
            .gate_auths
            .verify(&format!("ava-{}", fixture.role_id), &gate_auth)
            .as_deref(),
        Some("player")
    );
}

#[tokio::test]
async fn swap_keeps_stable_identity_rotates_auth_and_rejects_stale_work() {
    let mut fixture = Fixture::new(60, true, false).await;
    let saved_before = fixture
        .state
        .roles
        .get(fixture.role_id)
        .await
        .unwrap()
        .unwrap();
    fixture.state.disconnect(fixture.context(7)).await;
    assert!(fixture.state.sessions.contains_key(&7));
    assert!(fixture.state.role_owner.contains_key(&fixture.role_id));
    assert!(fixture.state.scenes[&10111].contains(&7));
    let (channel, mut wire, server) = transport().await;
    let (entity_info, auth) = fixture.request([3; 16]);
    assert!(fixture
        .state
        .reconnect_transport(
            fixture.context(99),
            "127.0.0.1".into(),
            reconnect::ReconnectBanStatus::Clear,
            channel,
            entity_info,
            auth
        )
        .await
        .unwrap()
        .is_some());
    assert_eq!(
        fixture.state.resolve_connection(fixture.context(99)),
        Some(7)
    );
    assert!(fixture
        .state
        .resolve_connection(fixture.context(7))
        .is_none());
    assert!(fixture
        .state
        .resolve_connection(fixture.context(100))
        .is_none());
    assert!(!fixture.state.sessions.contains_key(&99));
    assert!(!fixture.state.role_owner.contains_key(&99));
    assert!(!fixture.state.scenes[&10111].contains(&99));
    let ticket = fixture.state.reconnect.by_session(7).unwrap();
    assert_eq!(ticket.revision, 1);
    assert!(ticket.grace_until.is_none());
    assert_eq!(fixture.state.limiter.lock().bucket_len("ip:127.0.0.1"), 0);
    let rotated = reconnect::parse_auth(&packed(Value::String(ticket.wire_auth().into()))).unwrap();
    let (index, body) = wire.frame().await;
    assert_eq!(index, 1);
    assert_eq!(
        ConnectServerResp::decode(body.as_slice()).unwrap().r#type,
        3
    );
    let (index, body) = wire.frame().await;
    assert_eq!(index, 4);
    let avatar = ChannelEntityInfo::decode(body.as_slice()).unwrap();
    assert_eq!(avatar.channel_id, Some(2));
    let (index, body) = wire.frame().await;
    assert_eq!(index, 2);
    assert_eq!(
        EntityMessage::decode(body.as_slice())
            .unwrap()
            .method_name
            .as_deref(),
        Some(b"OnGetAuth".as_slice())
    );
    assert!(fixture
        .state
        .gate_auths
        .verify(&format!("ava-{}", fixture.role_id), &fixture.gate_auth)
        .is_none());
    fixture.state.disconnect(fixture.context(7)).await;
    fixture.state.disconnect(fixture.context(7)).await;
    assert!(fixture.state.sessions[&7].channel.is_open());
    let (loser, mut loser_wire, loser_server) = transport().await;
    let (entity_info, auth) = fixture.request([3; 16]);
    assert!(fixture
        .state
        .reconnect_transport(
            fixture.context(100),
            "127.0.0.1".into(),
            reconnect::ReconnectBanStatus::Clear,
            loser,
            entity_info,
            auth
        )
        .await
        .unwrap()
        .is_none());
    assert_eq!(loser_wire.frame().await.0, 1);
    assert_eq!(fixture.state.reconnect.by_session(7).unwrap().revision, 1);
    assert!(fixture.state.sessions[&7].channel.is_open());
    fixture.state.disconnect(fixture.context(100)).await;
    assert!(fixture.state.sessions[&7].channel.is_open());
    assert_ne!(rotated, [3; 16]);
    let saved_after = fixture
        .state
        .roles
        .get(fixture.role_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        [saved_after.pos_x, saved_after.pos_y, saved_after.pos_z],
        [saved_before.pos_x, saved_before.pos_y, saved_before.pos_z]
    );
    server.abort();
    loser_server.abort();
}

#[tokio::test]
async fn ready_and_fallback_claim_one_empty_resync_and_false_ready_cleans_once() {
    let mut fixture = Fixture::new(60, true, false).await;
    fixture.state.disconnect(fixture.context(7)).await;
    let (channel, mut wire, server) = transport().await;
    let (entity_info, auth) = fixture.request([3; 16]);
    fixture
        .state
        .reconnect_transport(
            fixture.context(99),
            "127.0.0.1".into(),
            reconnect::ReconnectBanStatus::Clear,
            channel,
            entity_info,
            auth,
        )
        .await
        .unwrap();
    wire.frame().await;
    wire.frame().await;
    wire.frame().await;
    fixture.state.publish_hp_sp(7);
    assert!(tokio::time::timeout(Duration::from_millis(50), wire.game())
        .await
        .is_err());
    fixture
        .state
        .client_ready(fixture.context(99), [true, true, true])
        .await;
    let mut ids = Vec::new();
    loop {
        let (id, _) = wire.game().await;
        ids.push(id);
        if id == msg_id::SYNC_AOI_VIEW {
            break;
        }
    }
    assert_eq!(
        ids,
        [
            msg_id::LOGIN_RECONNECT,
            msg_id::ENTITY_SELF,
            msg_id::SELF_INFO_END_FRAME_NOTIFY,
            msg_id::BUFF_UPDATE,
            msg_id::SYNC_AOI_VIEW,
        ]
    );
    read_snapshots(&mut wire).await;
    let token = reconnect::ResyncToken {
        session_id: 7,
        revision: 1,
        generation: 99,
    };
    fixture.state.claim_resync(token);
    assert!(tokio::time::timeout(Duration::from_millis(50), wire.game())
        .await
        .is_err());

    fixture.state.disconnect(fixture.context(99)).await;
    fixture.state.claim_resync(token);
    assert!(fixture
        .state
        .reconnect
        .by_session(7)
        .unwrap()
        .resync
        .is_none());
    let (channel, mut fallback_wire, fallback_server) = transport().await;
    let auth = reconnect::parse_auth(&packed(Value::String(
        fixture
            .state
            .reconnect
            .by_session(7)
            .unwrap()
            .wire_auth()
            .into(),
    )))
    .unwrap();
    let (entity_info, auth) = fixture.request(auth);
    fixture
        .state
        .reconnect_transport(
            fixture.context(100),
            "127.0.0.1".into(),
            reconnect::ReconnectBanStatus::Clear,
            channel,
            entity_info,
            auth,
        )
        .await
        .unwrap();
    fallback_wire.frame().await;
    fallback_wire.frame().await;
    fallback_wire.frame().await;
    fixture.state.resync_fallbacks.insert(7, Instant::now());
    fixture.state.tick_deadlines(Instant::now());
    assert_eq!(fallback_wire.game().await.0, msg_id::LOGIN_RECONNECT);
    assert_eq!(fallback_wire.game().await.0, msg_id::ENTITY_SELF);
    assert_eq!(
        fallback_wire.game().await.0,
        msg_id::SELF_INFO_END_FRAME_NOTIFY
    );
    assert_eq!(fallback_wire.game().await.0, msg_id::BUFF_UPDATE);
    assert_eq!(fallback_wire.game().await.0, msg_id::SYNC_AOI_VIEW);
    read_snapshots(&mut fallback_wire).await;
    fixture
        .state
        .client_ready(fixture.context(100), [true, true, true])
        .await;
    assert!(
        tokio::time::timeout(Duration::from_millis(50), fallback_wire.game())
            .await
            .is_err()
    );
    fixture
        .state
        .client_ready(fixture.context(100), [false, true, true])
        .await;
    assert!(fixture.state.sessions.is_empty());
    assert!(fixture.state.reconnect.by_session(7).is_none());
    fixture.state.final_cleanup(7).await.unwrap();
    assert!(fixture.state.sessions.is_empty());
    server.abort();
    fallback_server.abort();
}

#[tokio::test]
async fn grace_expiry_is_exact_idempotent_and_saves_final_position_once() {
    let mut fixture = Fixture::new(60, true, false).await;
    let entity = format!("ava-{}", fixture.role_id);
    assert!(fixture.state.chat.join(7, "4_10111"));
    let role = fixture
        .state
        .sessions
        .get_mut(&7)
        .unwrap()
        .role
        .as_mut()
        .unwrap();
    role.pos = [21.0, 22.0, 23.0];
    role.face = 24.0;
    mark_checkpoint_dirty(role);
    fixture.state.disconnect(fixture.context(7)).await;
    assert!(fixture.state.chat.joined(7, "4_10111"));
    let deadline = fixture
        .state
        .reconnect
        .by_session(7)
        .unwrap()
        .grace_until
        .unwrap();
    fixture
        .state
        .expire_grace(deadline - Duration::from_nanos(1))
        .await;
    assert!(fixture.state.sessions.contains_key(&7));
    fixture.state.expire_grace(deadline).await;
    assert!(fixture.state.sessions.is_empty());
    assert!(fixture.state.role_owner.is_empty());
    assert!(fixture.state.scenes.is_empty());
    assert!(fixture.state.reconnect.by_session(7).is_none());
    assert!(!fixture.state.chat.joined(7, "4_10111"));
    assert!(fixture
        .state
        .gate_auths
        .verify(&entity, &fixture.gate_auth)
        .is_none());
    assert!(fixture.state.pending_final_checkpoints.is_empty());
    fixture.state.expire_grace(deadline).await;
    fixture.state.final_cleanup(7).await.unwrap();
    let row = fixture
        .state
        .roles
        .get(fixture.role_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!([row.pos_x, row.pos_y, row.pos_z], [21.0, 22.0, 23.0]);
    assert_eq!(row.face, 24.0);
}

#[tokio::test]
async fn disabled_and_not_ready_disconnects_clean_immediately() {
    for (grace, ready) in [(0, true), (60, false)] {
        let mut fixture = Fixture::new(grace, ready, false).await;
        fixture.state.disconnect(fixture.context(7)).await;
        assert!(fixture.state.sessions.is_empty());
        assert!(fixture.state.role_owner.is_empty());
        assert!(fixture.state.reconnect.by_session(7).is_none());
        fixture.state.disconnect(fixture.context(7)).await;
        assert!(fixture.state.sessions.is_empty());
    }
}

#[tokio::test]
async fn ready_requires_the_exact_initial_or_reconnect_tuple() {
    let mut fixture = Fixture::new(60, false, false).await;
    fixture
        .state
        .client_ready(fixture.context(7), [true, true, false])
        .await;
    assert!(!fixture.state.eligible_for_grace(7));
    fixture
        .state
        .client_ready(fixture.context(7), [false, false, true])
        .await;
    assert!(fixture.state.sessions.contains_key(&7));
    fixture
        .state
        .client_ready(fixture.context(7), [true, false, false])
        .await;
    assert!(fixture.state.eligible_for_grace(7));
}

#[tokio::test]
async fn loading_disconnect_enters_grace_and_reconnect_announces_pending_scene() {
    let mut fixture = Fixture::new(60, true, true).await;
    let initially_joined = fixture.state.scenes.contains_key(&10111);
    fixture.state.disconnect(fixture.context(7)).await;
    assert!(fixture.state.sessions.contains_key(&7));
    assert!(fixture
        .state
        .reconnect
        .by_session(7)
        .unwrap()
        .grace_until
        .is_some());
    assert_eq!(fixture.state.scenes.contains_key(&10111), initially_joined);

    let (channel, mut wire, server) = transport().await;
    let (entity_info, auth) = fixture.request([3; 16]);
    assert!(fixture
        .state
        .reconnect_transport(
            fixture.context(99),
            "127.0.0.1".into(),
            reconnect::ReconnectBanStatus::Clear,
            channel,
            entity_info,
            auth
        )
        .await
        .unwrap()
        .is_some());
    wire.frame().await;
    wire.frame().await;
    wire.frame().await;
    assert!(fixture.state.sessions[&7].self_pending);
    fixture
        .state
        .scene_loaded(
            7,
            &SceneLoadedReq {
                scene_id: 10111,
                ..Default::default()
            }
            .encode_to_vec(),
        )
        .await;
    assert!(
        fixture.state.sessions[&7]
            .role
            .as_ref()
            .unwrap()
            .scene_loading
    );
    fixture
        .state
        .client_ready(fixture.context(99), [true, true, true])
        .await;
    assert_eq!(wire.game().await.0, msg_id::LOGIN_RECONNECT);
    assert_eq!(wire.game().await.0, msg_id::SWITCH_SCENE_LINE);
    assert!(!fixture.state.sessions[&7].self_pending);
    assert_eq!(fixture.state.sessions[&7].reload_generation, Some(1));
    assert!(
        fixture.state.sessions[&7]
            .role
            .as_ref()
            .unwrap()
            .scene_loading
    );
    assert_eq!(fixture.state.scenes.contains_key(&10111), initially_joined);
    fixture.state.final_cleanup(7).await.unwrap();
    server.abort();
}

#[tokio::test]
async fn loop_tick_expires_grace_once_and_late_reconnect_cannot_swap() {
    let mut fixture = Fixture::new(60, true, false).await;
    fixture.state.disconnect(fixture.context(7)).await;
    fixture
        .state
        .reconnect
        .by_session_mut(7)
        .unwrap()
        .grace_until = Some(Instant::now() - Duration::from_nanos(1));
    let due = Instant::now() - Duration::from_nanos(1);
    fixture.state.grace_expiries.insert((due, 7));
    let (channel, mut wire, server) = transport().await;
    let (entity_info, auth) = fixture.request([3; 16]);
    assert!(fixture
        .state
        .reconnect_transport(
            fixture.context(99),
            "127.0.0.1".into(),
            reconnect::ReconnectBanStatus::Clear,
            channel,
            entity_info,
            auth
        )
        .await
        .unwrap()
        .is_none());
    assert_eq!(wire.frame().await.0, 1);
    assert!(fixture
        .state
        .resolve_connection(fixture.context(99))
        .is_none());
    fixture.state.tick().await;
    fixture.state.tick().await;
    assert!(fixture.state.sessions.is_empty());
    assert!(fixture.state.role_owner.is_empty());
    assert!(fixture.state.reconnect.by_session(7).is_none());
    server.abort();
}

#[tokio::test]
async fn refusal_limit_blocks_bad_auth_without_mutating_ticket() {
    let mut fixture = Fixture::new(60, true, false).await;
    fixture.state.disconnect(fixture.context(7)).await;
    let before = fixture.state.reconnect.by_session(7).unwrap().wire_auth();
    let grace = fixture.state.reconnect.by_session(7).unwrap().grace_until;
    for id in 100..105 {
        let (channel, _wire, server) = transport().await;
        let (entity_info, auth) = fixture.request([0; 16]);
        assert!(fixture
            .state
            .reconnect_transport(
                fixture.context(id),
                "127.0.0.1".into(),
                reconnect::ReconnectBanStatus::Clear,
                channel,
                entity_info,
                auth
            )
            .await
            .unwrap()
            .is_none());
        server.abort();
    }
    let (channel, _wire, server) = transport().await;
    let (entity_info, auth) = fixture.request([0; 16]);
    assert!(fixture
        .state
        .reconnect_transport(
            fixture.context(105),
            "127.0.0.1".into(),
            reconnect::ReconnectBanStatus::Clear,
            channel,
            entity_info,
            auth
        )
        .await
        .unwrap()
        .is_none());
    let ticket = fixture.state.reconnect.by_session(7).unwrap();
    assert_eq!(ticket.wire_auth(), before);
    assert_eq!(ticket.grace_until, grace);
    assert!(ticket.resync.is_none());
    assert!(fixture.state.sessions.contains_key(&7));
    server.abort();
}

#[tokio::test]
async fn duplicate_fresh_login_during_resync_invalidates_token_and_cleans_once() {
    let mut fixture = Fixture::new(60, true, false).await;
    fixture.state.disconnect(fixture.context(7)).await;
    let (channel, _wire, server) = transport().await;
    let (entity_info, auth) = fixture.request([3; 16]);
    assert!(fixture
        .state
        .reconnect_transport(
            fixture.context(99),
            "127.0.0.1".into(),
            reconnect::ReconnectBanStatus::Clear,
            channel,
            entity_info,
            auth
        )
        .await
        .unwrap()
        .is_some());
    assert!(fixture
        .state
        .reconnect
        .by_session(7)
        .unwrap()
        .resync
        .is_some());
    fixture
        .state
        .send_game(7, msg_id::ITEMS, &DbItemsInfoIncrement::default());
    let (channel, _wire, fresh_server) = transport().await;
    fixture
        .state
        .attach(SessionInit {
            id: 100,
            account: "player".into(),
            channel,
        })
        .await
        .unwrap();
    assert!(fixture.state.sessions.get(&7).is_none());
    assert!(fixture.state.reconnect.by_session(7).is_none());
    assert!(!fixture.state.resync_fallbacks.contains_key(&7));
    assert!(fixture.state.sessions[&100]
        .deferred
        .borrow()
        .packets
        .is_empty());
    fixture.state.final_cleanup(7).await.unwrap();
    assert_eq!(fixture.state.sessions.len(), 1);
    server.abort();
    fresh_server.abort();
}

#[tokio::test]
async fn duplicate_fresh_login_revokes_grace_ticket_and_cleans_once() {
    let mut fixture = Fixture::new(60, true, false).await;
    fixture.state.disconnect(fixture.context(7)).await;
    let (channel, _wire, server) = transport().await;
    fixture
        .state
        .attach(SessionInit {
            id: 100,
            account: "player".into(),
            channel,
        })
        .await
        .unwrap();
    assert!(fixture.state.sessions.get(&7).is_none());
    assert!(fixture.state.reconnect.by_session(7).is_none());
    assert!(fixture.state.grace_expiries.is_empty());
    assert!(fixture.state.role_owner.is_empty());
    fixture.state.final_cleanup(7).await.unwrap();
    assert_eq!(fixture.state.sessions.len(), 1);
    server.abort();
}

#[tokio::test]
async fn pending_casts_cancel_on_grace_and_provisional_close_is_harmless() {
    let mut fixture = Fixture::new(60, true, false).await;
    fixture.state.pending_swings.push(PendingSwing {
        role: fixture.role_id,
        target: 1,
        skill: 1,
        session_id: 55,
        at_ms: u64::MAX,
        heal: false,
        buff: false,
        area: false,
        center: [0.0; 3],
        face: 0.0,
        started_ms: 0,
        chant_ms: 0,
    });
    fixture.state.pending_kill_rewards.push(PendingKill {
        role: fixture.role_id,
        monster_uid: 999,
        npc_id: 1,
        monster_level: 1,
        scene_entry: 10111,
        mvp: None,
    });
    fixture.state.disconnect(fixture.context(999)).await;
    assert_eq!(fixture.state.pending_swings.len(), 1);
    fixture.state.disconnect(fixture.context(7)).await;
    assert!(fixture.state.pending_swings.is_empty());
    assert_eq!(fixture.state.pending_kill_rewards.len(), 1);
    assert!(fixture.state.sessions.contains_key(&7));
    fixture.state.settle_kill_rewards().await;
    fixture.state.settle_kill_rewards().await;
    assert!(fixture.state.pending_kill_rewards.is_empty());
}

#[tokio::test]
async fn grace_keeps_buff_guid_but_expiry_is_reflected_in_one_resync() {
    let mut fixture = Fixture::new(60, true, false).await;
    let now = now_ms();
    let make_buff = |guid, expire_ms| ActiveBuff {
        guid,
        config_id: 9103,
        expire_ms,
        duration_ms: 60_000,
        pile: 1,
        source_id: fixture.role_id,
        shield: 0,
        state: 0,
        periodic_source: None,
        cooked_food_attribute: None,
        next_periodic_ms: 0,
    };
    fixture
        .state
        .sessions
        .get_mut(&7)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .buffs = vec![
        make_buff(900_001, now - 1),
        make_buff(900_002, now + 60_000),
    ];
    fixture.state.disconnect(fixture.context(7)).await;
    fixture.state.tick_buffs();
    let buffs = &fixture.state.sessions[&7].role.as_ref().unwrap().buffs;
    assert_eq!(buffs.len(), 1);
    assert_eq!(buffs[0].guid, 900_002);
    let (channel, mut wire, server) = transport().await;
    let (entity_info, auth) = fixture.request([3; 16]);
    fixture
        .state
        .reconnect_transport(
            fixture.context(99),
            "127.0.0.1".into(),
            reconnect::ReconnectBanStatus::Clear,
            channel,
            entity_info,
            auth,
        )
        .await
        .unwrap();
    wire.frame().await;
    wire.frame().await;
    wire.frame().await;
    fixture
        .state
        .client_ready(fixture.context(99), [true, true, true])
        .await;
    assert_eq!(wire.game().await.0, msg_id::LOGIN_RECONNECT);
    assert_eq!(wire.game().await.0, msg_id::ENTITY_SELF);
    assert_eq!(wire.game().await.0, msg_id::SELF_INFO_END_FRAME_NOTIFY);
    let (id, body) = wire.game().await;
    assert_eq!(id, msg_id::BUFF_UPDATE);
    let update = BuffUpdateNotify::decode(body.as_slice()).unwrap();
    assert!(update.is_view_sync);
    assert_eq!(
        update
            .buffs
            .iter()
            .map(|buff| buff.buff_guid)
            .collect::<Vec<_>>(),
        [900_002]
    );
    assert_eq!(wire.game().await.0, msg_id::SYNC_AOI_VIEW);
    read_snapshots(&mut wire).await;
    assert!(tokio::time::timeout(Duration::from_millis(50), wire.game())
        .await
        .is_err());
    server.abort();
}

#[tokio::test]
async fn valid_retry_on_refused_socket_survives_old_close_deadline() {
    let mut fixture = Fixture::new(60, true, false).await;
    fixture.state.disconnect(fixture.context(7)).await;
    let (channel, mut wire, server) = transport().await;
    let (entity_info, auth) = fixture.request([0; 16]);
    assert!(fixture
        .state
        .reconnect_transport(
            fixture.context(99),
            "127.0.0.1".into(),
            reconnect::ReconnectBanStatus::Clear,
            channel.clone(),
            entity_info,
            auth
        )
        .await
        .unwrap()
        .is_none());
    assert_eq!(wire.frame().await.0, 1);
    let deadline = fixture.state.refused_closes[0].0;
    let (entity_info, auth) = fixture.request([3; 16]);
    assert!(fixture
        .state
        .reconnect_transport(
            fixture.context(99),
            "127.0.0.1".into(),
            reconnect::ReconnectBanStatus::Clear,
            channel.clone(),
            entity_info,
            auth
        )
        .await
        .unwrap()
        .is_some());
    assert_eq!(wire.frame().await.0, 1);
    assert_eq!(wire.frame().await.0, 4);
    assert_eq!(wire.frame().await.0, 2);
    fixture
        .state
        .tick_deadlines(deadline + Duration::from_secs(1));
    assert!(fixture.state.refused_closes.is_empty());
    assert!(channel.is_open());
    assert!(fixture.state.live_channels.contains(&channel.id()));
    assert!(fixture.state.live_transports.contains(&7));
    assert_eq!(
        fixture.state.resolve_connection(fixture.context(99)),
        Some(7)
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(50), wire.frame())
            .await
            .is_err()
    );
    fixture
        .state
        .client_ready(fixture.context(99), [true, true, true])
        .await;
    assert_eq!(wire.game().await.0, msg_id::LOGIN_RECONNECT);
    server.abort();
}

#[tokio::test]
async fn bad_auth_entity_names_do_not_block_valid_retry_from_another_ip() {
    let mut fixture = Fixture::new(60, true, false).await;
    fixture.state.disconnect(fixture.context(7)).await;
    let entity = format!("ava-{}", fixture.role_id);
    for id in 100..105 {
        let (channel, _wire, server) = transport().await;
        let (entity_info, auth) = fixture.request([0; 16]);
        assert!(fixture
            .state
            .reconnect_transport(
                fixture.context(id),
                "127.0.0.1".into(),
                reconnect::ReconnectBanStatus::Clear,
                channel,
                entity_info,
                auth
            )
            .await
            .unwrap()
            .is_none());
        server.abort();
    }
    assert_eq!(fixture.state.limiter.lock().bucket_len("ip:127.0.0.1"), 5);
    assert_eq!(
        fixture
            .state
            .limiter
            .lock()
            .bucket_len(&format!("entity:{entity}")),
        0
    );
    let (channel, mut wire, server) = transport().await;
    let (entity_info, auth) = fixture.request([3; 16]);
    assert!(fixture
        .state
        .reconnect_transport(
            fixture.context(105),
            "127.0.0.2".into(),
            reconnect::ReconnectBanStatus::Clear,
            channel,
            entity_info,
            auth
        )
        .await
        .unwrap()
        .is_some());
    assert_eq!(wire.frame().await.0, 1);
    assert_eq!(fixture.state.limiter.lock().bucket_len("ip:127.0.0.2"), 0);
    server.abort();
}

#[tokio::test]
async fn reconnect_resync_reports_role_death_during_grace() {
    let mut fixture = Fixture::new(60, true, false).await;
    fixture
        .state
        .sessions
        .get_mut(&7)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .dead = true;
    fixture.state.disconnect(fixture.context(7)).await;
    let (channel, mut wire, server) = transport().await;
    let (entity_info, auth) = fixture.request([3; 16]);
    fixture
        .state
        .reconnect_transport(
            fixture.context(99),
            "127.0.0.1".into(),
            reconnect::ReconnectBanStatus::Clear,
            channel,
            entity_info,
            auth,
        )
        .await
        .unwrap();
    wire.frame().await;
    wire.frame().await;
    wire.frame().await;
    fixture
        .state
        .client_ready(fixture.context(99), [true, true, true])
        .await;
    assert_eq!(wire.game().await.0, msg_id::LOGIN_RECONNECT);
    let (id, body) = wire.game().await;
    assert_eq!(id, msg_id::ENTITY_SELF);
    let entity = EntitySelf::decode(body.as_slice()).unwrap().base.unwrap();
    assert_eq!(entity.state, EntityState::Dead as i32);
    assert_eq!(entity.player_life_status, EPlayerLifeStatus::Dead as i32);
    server.abort();
}

#[tokio::test]
async fn pending_resync_suppresses_gameplay_only_for_reconnecting_client() {
    let mut fixture = Fixture::new(60, true, false).await;
    let (peer_channel, mut peer_wire, peer_server) = transport().await;
    let mut peer = fixture.state.sessions[&7].clone();
    peer.id = 8;
    peer.account = "peer".into();
    peer.channel = peer_channel;
    let mut peer_role = peer.role.clone().unwrap();
    peer_role.row.id += 1;
    peer_role.row.name = "Peer".into();
    peer.role = Some(peer_role);
    fixture.state.sessions.insert(8, peer);
    fixture.state.connections.insert(
        8,
        ConnectionBinding {
            context: fixture.context(8),
            role_session_id: 8,
            channel: fixture.state.sessions[&8].channel.clone(),
        },
    );
    fixture
        .state
        .live_channels
        .insert(fixture.state.sessions[&8].channel.id());
    fixture.state.live_transports.insert(8);
    fixture.state.scenes.get_mut(&10111).unwrap().insert(8);
    fixture.state.disconnect(fixture.context(7)).await;
    let (channel, mut wire, server) = transport().await;
    let (entity_info, auth) = fixture.request([3; 16]);
    fixture
        .state
        .reconnect_transport(
            fixture.context(99),
            "127.0.0.1".into(),
            reconnect::ReconnectBanStatus::Clear,
            channel,
            entity_info,
            auth,
        )
        .await
        .unwrap();
    assert_eq!(wire.frame().await.0, 1);
    assert_eq!(wire.frame().await.0, 4);
    assert_eq!(wire.frame().await.0, 2);
    fixture.state.broadcast_scene(
        10111,
        0,
        msg_id::SYNC_AOI_VIEW,
        &AoIViewChangeData::default(),
    );
    assert_eq!(peer_wire.game().await.0, msg_id::SYNC_AOI_VIEW);
    fixture
        .state
        .broadcast_scene(10111, 0, msg_id::BUFF_UPDATE, &BuffUpdateNotify::default());
    assert_eq!(peer_wire.game().await.0, msg_id::BUFF_UPDATE);
    fixture.state.broadcast_scene(
        10111,
        0,
        msg_id::ONE_PROPERTY_CHANGE,
        &OnePropertyChange::default(),
    );
    assert_eq!(peer_wire.game().await.0, msg_id::ONE_PROPERTY_CHANGE);
    fixture.state.broadcast_scene(
        10111,
        0,
        msg_id::SELF_INFO_END_FRAME_NOTIFY,
        &SelfInfoEndFrameNotify::default(),
    );
    assert_eq!(peer_wire.game().await.0, msg_id::SELF_INFO_END_FRAME_NOTIFY);
    assert!(tokio::time::timeout(Duration::from_millis(50), wire.game())
        .await
        .is_err());
    fixture
        .state
        .client_ready(fixture.context(99), [true, true, true])
        .await;
    assert_eq!(wire.game().await.0, msg_id::LOGIN_RECONNECT);
    assert_eq!(wire.game().await.0, msg_id::ENTITY_SELF);
    server.abort();
    peer_server.abort();
}

#[tokio::test]
async fn pending_resync_logout_and_pre_switch_deliver_response_and_later_role_screen_traffic() {
    for request_id in [msg_id::LOGOUT, msg_id::PRE_SWITCH_ROLE] {
        let mut fixture = Fixture::new(60, true, false).await;
        fixture.state.disconnect(fixture.context(7)).await;
        let (channel, mut wire, server) = transport().await;
        let (entity_info, auth) = fixture.request([3; 16]);
        fixture
            .state
            .reconnect_transport(
                fixture.context(99),
                "127.0.0.1".into(),
                reconnect::ReconnectBanStatus::Clear,
                channel,
                entity_info,
                auth,
            )
            .await
            .unwrap();
        for _ in 0..3 {
            wire.frame().await;
        }
        assert!(fixture.state.sessions[&7].self_pending);
        fixture
            .state
            .send_game(7, msg_id::GET_REWARD, &Void::default());
        assert_eq!(
            fixture.state.sessions[&7].deferred.borrow().packets.len(),
            1
        );
        fixture
            .state
            .handle(7, request_id, Bytes::new())
            .await
            .unwrap();
        assert!(!fixture.state.sessions[&7].self_pending);
        assert!(fixture.state.sessions[&7]
            .deferred
            .borrow()
            .packets
            .is_empty());
        assert_eq!(wire.game().await.0, request_id);
        fixture
            .state
            .handle(7, msg_id::HEARTBEAT, Bytes::new())
            .await
            .unwrap();
        assert_eq!(wire.game().await.0, msg_id::HEARTBEAT);
        let create = AccountLoginCreateRoleReq {
            role_name: format!("Returned{request_id}"),
            area_id: 1,
            sex: 1,
            ..Default::default()
        };
        fixture
            .state
            .handle(7, msg_id::LOGIN_ROLE_CREATE, create.encode_to_vec().into())
            .await
            .unwrap();
        let (id, body) = wire.game().await;
        assert_eq!(id, msg_id::LOGIN_ROLE_CREATE);
        assert_eq!(
            AccountLoginCreateRoleResp::decode(body.as_slice())
                .unwrap()
                .result,
            0
        );
        assert!(fixture.state.reconnect.by_session(7).is_none());
        server.abort();
    }
}

#[tokio::test]
async fn duplicate_attach_preserves_live_session_and_role_ownership() {
    let mut fixture = Fixture::new(60, true, false).await;
    let original = fixture.state.sessions[&7].clone();
    let (channel, _wire, server) = transport().await;
    assert!(fixture
        .state
        .attach(SessionInit {
            id: 7,
            account: "attacker".into(),
            channel,
        })
        .await
        .is_err());
    let retained = &fixture.state.sessions[&7];
    assert_eq!(retained.account, original.account);
    assert!(retained.channel.same_channel(&original.channel));
    assert!(retained.channel.is_open());
    assert_eq!(retained.role.as_ref().unwrap().row.id, fixture.role_id);
    assert_eq!(fixture.state.role_owner.get(&fixture.role_id), Some(&7));
    assert!(fixture.state.scenes[&10111].contains(&7));
    assert!(fixture.state.reconnect.by_session(7).is_some());
    assert_eq!(
        fixture.state.resolve_connection(fixture.context(7)),
        Some(7)
    );
    server.abort();
}

#[tokio::test(flavor = "current_thread")]
async fn duplicate_attach_through_loop_preserves_original_binding() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let mut fixture = Fixture::new(60, true, false).await;
            let mut wire = fixture.wire.take().unwrap();
            let mut state = LoopState::new(
                fixture.state.config.clone(),
                fixture.state.roles.clone(),
                fixture.state.world_data.clone(),
                Arc::new(WorldMetrics::default()),
                fixture.state.gate_auths.clone(),
                fixture.state.limiter.clone(),
            );
            state.sessions.insert(7, fixture.state.sessions[&7].clone());
            state.role_owner.insert(fixture.role_id, 7);
            state.scenes.insert(10111, HashSet::from([7]));
            state
                .connections
                .insert(7, fixture.state.connections[&7].clone());
            let (tx, rx) = mpsc::channel(8);
            let loop_task = tokio::task::spawn_local(run_loop(
                rx,
                state,
                Arc::new(AtomicU64::new(1)),
                fixture.state.limiter.clone(),
            ));
            let (channel, _wire, server) = transport().await;
            let (reply, wait) = oneshot::channel();
            tx.send(Command::Attach {
                session: SessionInit {
                    id: 7,
                    account: "attacker".into(),
                    channel,
                },
                reply,
            })
            .await
            .unwrap();
            assert!(wait.await.unwrap().is_err());
            let (reply, wait) = oneshot::channel();
            tx.send(Command::SwitchToAccount {
                context: reconnect::ConnectionContext {
                    connection_id: 7,
                    generation: 7,
                },
                reply,
            })
            .await
            .unwrap();
            wait.await.unwrap().unwrap();
            let (index, body) = wire.frame().await;
            assert_eq!(index, 2);
            assert_eq!(
                EntityMessage::decode(body.as_slice())
                    .unwrap()
                    .method_name
                    .as_deref(),
                Some(b"SwitchToAccountCB".as_slice())
            );
            drop(tx);
            loop_task.await.unwrap();
            server.abort();
        })
        .await;
}

#[tokio::test]
async fn refused_close_bound_keeps_every_newest_socket() {
    let mut fixture = Fixture::new(60, true, false).await;
    let (channel, _wire, server) = transport().await;
    let (newest, newest_wire, newest_server) = transport().await;
    let oldest = Instant::now();
    fixture.state.refused_closes = (0..4096).map(|_| (oldest, channel.clone())).collect();
    fixture.state.send_refusal(newest.clone());
    assert_eq!(fixture.state.refused_closes.len(), 4096);
    assert!(fixture
        .state
        .refused_closes
        .back()
        .unwrap()
        .1
        .same_channel(&newest));
    fixture
        .state
        .tick_deadlines(oldest + Duration::from_secs(2));
    assert!(fixture.state.refused_closes.is_empty());
    server.abort();
    newest_server.abort();
    drop(newest_wire);
}

#[tokio::test]
async fn refused_close_deduplicates_evicts_oldest_and_retires_at_deadline() {
    let mut fixture = Fixture::new(60, true, false).await;
    let (channel, wire, server) = transport().await;
    fixture.state.send_refusal(channel.clone());
    let first = fixture.state.refused_closes[0].0;
    tokio::time::sleep(Duration::from_millis(5)).await;
    fixture.state.send_refusal(channel.clone());
    assert_eq!(fixture.state.refused_closes.len(), 1);
    assert_eq!(fixture.state.refused_closes[0].0, first);
    let (second, mut second_wire, second_server) = transport().await;
    fixture.state.send_refusal(second.clone());
    assert_eq!(fixture.state.refused_closes.len(), 2);
    fixture.state.tick_deadlines(first + Duration::from_secs(2));
    assert!(fixture.state.refused_closes.is_empty());
    assert_eq!(second_wire.frame().await.0, 1);
    assert_eq!(second_wire.frame().await.0, 5);
    fixture
        .state
        .refused_closes
        .push_back((first, second.clone()));
    fixture.state.tick_deadlines(first + Duration::from_secs(2));
    assert!(fixture.state.refused_closes.is_empty());
    drop(wire);
    server.abort();
    drop(second_wire);
    second_server.abort();
}

#[tokio::test]
async fn refused_close_cap_discards_live_channel_timer_without_retiring() {
    let mut fixture = Fixture::new(60, true, false).await;
    let (live, mut live_wire, live_server) = transport().await;
    let (newest, mut newest_wire, newest_server) = transport().await;
    fixture.state.live_channels.insert(live.id());
    let oldest = Instant::now();
    fixture.state.refused_closes = (0..4096).map(|_| (oldest, live.clone())).collect();
    fixture.state.send_refusal(newest);
    assert_eq!(fixture.state.refused_closes.len(), 4096);
    assert!(live.is_open());
    assert_eq!(newest_wire.frame().await.0, 1);
    assert!(
        tokio::time::timeout(Duration::from_millis(50), live_wire.frame())
            .await
            .is_err()
    );
    fixture.state.live_channels.remove(&live.id());
    fixture
        .state
        .tick_deadlines(oldest + Duration::from_secs(2));
    let (index, body) = live_wire.frame().await;
    assert_eq!(index, 5);
    assert_eq!(
        DisconnectClientInfo::decode(body.as_slice())
            .unwrap()
            .reason,
        16
    );
    live_server.abort();
    newest_server.abort();
}

#[tokio::test]
async fn bound_connection_cannot_present_another_accounts_valid_ticket() {
    let mut fixture = Fixture::new(60, true, false).await;
    fixture
        .accounts
        .login_or_register("other", "password", "test", "127.0.0.1")
        .await
        .unwrap();
    let role = fixture
        .state
        .roles
        .create(NewRole {
            account: "other",
            area: 1,
            name: "Other",
            sex: 1,
            career: 1000,
            hair: 1,
            spawn: Spawn::default(),
        })
        .await
        .unwrap();
    let (other_channel, _other_wire, other_server) = transport().await;
    let mut other_session = fixture.state.sessions[&7].clone();
    other_session.id = 8;
    other_session.account = "other".into();
    other_session.channel = other_channel.clone();
    let other_role = other_session.role.as_mut().unwrap();
    other_role.row = role.clone();
    other_role.scene = role.scene_entry;
    fixture.state.sessions.insert(8, other_session);
    fixture.state.role_owner.insert(role.id, 8);
    fixture
        .state
        .scenes
        .entry(role.scene_entry)
        .or_default()
        .insert(8);
    fixture
        .state
        .reconnect
        .issue(reconnect::ReconnectTicket::new(
            8,
            format!("ava-{}", role.id),
            1,
            [4; 16],
        ));
    fixture
        .state
        .reconnect
        .by_session_mut(8)
        .unwrap()
        .client_ready = true;
    fixture.state.connections.insert(
        8,
        ConnectionBinding {
            context: fixture.context(8),
            role_session_id: 8,
            channel: other_channel,
        },
    );
    fixture.state.disconnect(fixture.context(8)).await;
    let original_binding = fixture.state.connections[&7].clone();
    let original_auth = fixture.state.reconnect.by_session(7).unwrap().wire_auth();
    let other_auth = [4; 16];
    let (incoming, mut wire, incoming_server) = transport().await;
    let other_info = packed(Value::Array(vec![Value::String(
        format!("ava-{}", role.id).into(),
    )]));
    assert!(fixture
        .state
        .reconnect_transport(
            fixture.context(7),
            "127.0.0.1".into(),
            reconnect::ReconnectBanStatus::Clear,
            incoming,
            Some(other_info),
            Some(packed(Value::Binary(other_auth.to_vec()))),
        )
        .await
        .unwrap()
        .is_none());
    assert_eq!(
        fixture.state.connections[&7].context,
        original_binding.context
    );
    assert_eq!(
        fixture.state.connections[&7].role_session_id,
        original_binding.role_session_id
    );
    assert!(fixture.state.connections[&7]
        .channel
        .same_channel(&original_binding.channel));
    assert!(fixture
        .state
        .live_channels
        .contains(&original_binding.channel.id()));
    assert!(fixture.state.live_transports.contains(&7));
    assert_eq!(
        fixture.state.reconnect.by_session(7).unwrap().wire_auth(),
        original_auth
    );
    assert!(fixture
        .state
        .reconnect
        .by_session(8)
        .unwrap()
        .valid_auth(other_auth));
    assert!(fixture.state.resolve_connection(fixture.context(7)) == Some(7));
    assert_eq!(wire.frame().await.0, 1);
    let (replacement, mut replacement_wire, replacement_server) = transport().await;
    assert!(fixture
        .state
        .reconnect_transport(
            fixture.context(99),
            "127.0.0.1".into(),
            reconnect::ReconnectBanStatus::Clear,
            replacement,
            Some(packed(Value::Array(vec![Value::String(
                format!("ava-{}", role.id).into(),
            )]))),
            Some(packed(Value::Binary(other_auth.to_vec()))),
        )
        .await
        .unwrap()
        .is_some());
    for _ in 0..3 {
        replacement_wire.frame().await;
    }
    incoming_server.abort();
    other_server.abort();
    replacement_server.abort();
}

#[tokio::test]
async fn cross_socket_reconnect_then_switch_and_duplicate_new_connection_wire_flow() {
    cross_socket_switch_wire_flow(true).await;
}

#[tokio::test]
async fn switch_to_account_without_prior_rpc_reaches_role_screen() {
    cross_socket_switch_wire_flow(false).await;
}

async fn cross_socket_switch_wire_flow(rpc_first: bool) {
    reconnect_gate_wire_flow(rpc_first, false).await;
}

#[tokio::test]
async fn gate_wrong_auth_and_world_refusals_share_limiter_across_nat() {
    reconnect_gate_wire_flow(false, true).await;
}

static GATE_WIRE_ROOT_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn reconnect_gate_wire_root(rpc_first: bool) -> std::path::PathBuf {
    let unique = GATE_WIRE_ROOT_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "ro3-gate-switch-{}-{unique}-{rpc_first}",
        std::process::id()
    ))
}

#[test]
fn reconnect_gate_wire_roots_are_unique_for_identical_parameters() {
    let roots: std::collections::HashSet<_> =
        (0..128).map(|_| reconnect_gate_wire_root(false)).collect();
    assert_eq!(roots.len(), 128);
}

async fn reconnect_gate_wire_flow(rpc_first: bool, check_admission: bool) {
    let root = reconnect_gate_wire_root(rpc_first);
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("config")).unwrap();
    let db = Arc::new(ro3_db::Db::open(ro3_db::DbConfig::new(root.join("test.db"))).unwrap());
    let accounts = Arc::new(ro3_db::AccountStore::new(db.clone(), true));
    accounts
        .login_or_register("player", "password", "test", "127.0.0.1")
        .await
        .unwrap();
    let sign = ro3_db::accounts::issue_engine_sign(&accounts, "player")
        .await
        .unwrap();
    let roles = Arc::new(RoleStore::new(db, 6));
    let role = roles
        .create(NewRole {
            account: "player",
            area: 1,
            name: "Hero",
            sex: 1,
            career: 1000,
            hair: 1,
            spawn: Spawn::default(),
        })
        .await
        .unwrap();
    let world = WorldHandle::start(
        WorldConfig::default(),
        roles,
        Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(&root)))),
        Arc::new(AtomicU64::new(0)),
        GateAuthRegistry::new(),
    );
    let shared = Arc::new(GameGateState {
        crypto: Arc::new(ro3_crypto::GateCrypto::load_or_create(&root).unwrap()),
        accounts,
        world: world.clone(),
    });
    let handler = Arc::new(GameConnectionHandler::new(shared.clone(), 1));
    let (channel, mut wire, old_server) = transport().await;
    let request = |kind| {
        ConnectServerReq {
            r#type: kind as i32,
            token: Some(
                packed(Value::Map(vec![(
                    Value::String("Sign".into()),
                    Value::String(sign.clone().into()),
                )]))
                .to_vec(),
            ),
            ..Default::default()
        }
        .encode_to_vec()
    };
    handler
        .handle(
            channel.clone(),
            3,
            request(connect_server_req::ReqType::NewConnection).into(),
        )
        .await
        .unwrap();
    for _ in 0..3 {
        wire.frame().await;
    }
    let mut select = Vec::new();
    select.extend_from_slice(&msg_id::LOGIN_ROLE_SELECT.to_le_bytes());
    select.extend_from_slice(
        &AccountLoginSelectRoleReq {
            area_id: 1,
            id: role.id,
            account: "player".into(),
            ..Default::default()
        }
        .encode_to_vec(),
    );
    handler
        .handle(
            channel.clone(),
            4,
            EntityMessage {
                parameters: select,
                ..Default::default()
            }
            .encode_to_vec()
            .into(),
        )
        .await
        .unwrap();
    let (entity_info, auth) = loop {
        let (index, body) = wire.frame().await;
        if index != 4 {
            continue;
        }
        let info = ChannelEntityInfo::decode(body.as_slice()).unwrap();
        if info.r#type.as_deref() != Some(b"ClientAvatar") {
            continue;
        }
        let value = ro3_micro::msgpack::decode(info.reconnect_info.as_deref().unwrap()).unwrap();
        let auth = ro3_micro::msgpack::map_get(&value, "Auth")
            .and_then(|value| match value {
                Value::Binary(bytes) => ro3_micro::msgpack::decode(bytes),
                _ => None,
            })
            .and_then(|value| value.as_str().map(hex::decode))
            .transpose()
            .unwrap()
            .unwrap();
        let entity_info = ro3_micro::msgpack::map_get(&value, "Mailbox")
            .and_then(|value| match value {
                Value::Binary(bytes) => ro3_micro::msgpack::decode(bytes),
                _ => None,
            })
            .map(|value| {
                let mut bytes = Vec::new();
                rmpv::encode::write_value(&mut bytes, &value).unwrap();
                Bytes::from(bytes)
            })
            .unwrap();
        assert_eq!(wire.frame().await.0, 2);
        break (entity_info, auth);
    };
    let mut ready = Vec::new();
    for flag in [true, false, false] {
        rmpv::encode::write_value(&mut ready, &Value::Boolean(flag)).unwrap();
    }
    handler
        .handle(
            channel.clone(),
            4,
            EntityMessage {
                method_name: Some(b"OnClientReadyInternal".to_vec()),
                parameters: ready,
                ..Default::default()
            }
            .encode_to_vec()
            .into(),
        )
        .await
        .unwrap();
    let mut scene_loaded = Vec::new();
    scene_loaded.extend_from_slice(&msg_id::SCENE_LOADED.to_le_bytes());
    scene_loaded.extend_from_slice(
        &SceneLoadedReq {
            scene_id: role.scene_entry,
            ..Default::default()
        }
        .encode_to_vec(),
    );
    handler
        .handle(
            channel.clone(),
            4,
            EntityMessage {
                parameters: scene_loaded,
                ..Default::default()
            }
            .encode_to_vec()
            .into(),
        )
        .await
        .unwrap();
    while tokio::time::timeout(Duration::from_millis(50), wire.frame())
        .await
        .is_ok()
    {}
    let accounts = shared.accounts.clone();
    let lookups_before = world
        .metrics
        .reconnect_account_lookups
        .load(Ordering::Relaxed);
    let bans_before = accounts.ban_checks.load(Ordering::Relaxed);
    if check_admission {
        let entity = reconnect::parse_mailbox(&entity_info).unwrap();
        for _ in 0..5 {
            gate_reconnect_request(
                shared.clone(),
                10,
                "127.0.0.1".parse().unwrap(),
                Some(entity_info.to_vec()),
                Some(packed(Value::Binary([0; 16].to_vec())).to_vec()),
            )
            .await;
        }
        assert_eq!(
            world.refusal_counts("127.0.0.1", Some(&entity)).await,
            (5, 0)
        );
        assert_eq!(
            world
                .metrics
                .reconnect_account_lookups
                .load(Ordering::Relaxed),
            lookups_before + 5
        );
        assert_eq!(accounts.ban_checks.load(Ordering::Relaxed), bans_before + 5);
        for (candidate_entity, candidate_auth) in [
            (
                Some(entity_info.to_vec()),
                Some(packed(Value::Binary([0; 16].to_vec())).to_vec()),
            ),
            (Some(b"malformed".to_vec()), None),
            (Some(packed(Value::String("unknown".into())).to_vec()), None),
        ] {
            gate_reconnect_request(
                shared.clone(),
                11,
                "127.0.0.1".parse().unwrap(),
                candidate_entity,
                candidate_auth,
            )
            .await;
            assert_eq!(
                world
                    .metrics
                    .reconnect_account_lookups
                    .load(Ordering::Relaxed),
                lookups_before + 5,
                "limited candidate reached account lookup"
            );
            assert_eq!(accounts.ban_checks.load(Ordering::Relaxed), bans_before + 5);
        }
        for index in 0..5 {
            let ip = format!("127.0.0.{}", index + 2);
            let (channel, _wire, server) = transport().await;
            assert!(world
                .reconnect(
                    reconnect::ConnectionContext {
                        connection_id: 20 + index,
                        generation: 1,
                    },
                    ip.clone(),
                    reconnect::ReconnectBanStatus::Error,
                    channel,
                    Some(entity_info.clone()),
                    Some(packed(Value::Binary(auth.to_vec()))),
                )
                .await
                .unwrap()
                .is_none());
            server.abort();
            assert_eq!(
                world.refusal_counts(&ip, Some(&entity)).await,
                (1, index as usize + 1),
                "ip={ip}"
            );
        }
        assert_eq!(
            world
                .metrics
                .reconnect_account_lookups
                .load(Ordering::Relaxed),
            lookups_before + 5
        );
        assert_eq!(accounts.ban_checks.load(Ordering::Relaxed), bans_before + 5);
        gate_reconnect_request(
            shared.clone(),
            30,
            "127.0.0.7".parse().unwrap(),
            Some(entity_info.to_vec()),
            Some(packed(Value::Binary(auth.to_vec())).to_vec()),
        )
        .await;
        assert_eq!(
            world.refusal_counts("127.0.0.7", Some(&entity)).await,
            (0, 5)
        );
        assert_eq!(
            world
                .metrics
                .reconnect_account_lookups
                .load(Ordering::Relaxed),
            lookups_before + 5,
            "authenticated entity limit did not reach gate admission"
        );
        assert_eq!(accounts.ban_checks.load(Ordering::Relaxed), bans_before + 5);
        world.reset_refusal_limiter().await;
        for index in 0..5 {
            gate_reconnect_request(
                shared.clone(),
                31,
                "127.0.0.8".parse().unwrap(),
                Some(packed(Value::String("unknown".into())).to_vec()),
                None,
            )
            .await;
            assert_eq!(
                world.refusal_counts("127.0.0.8", Some(&entity)).await,
                (index + 1, 0)
            );
        }
        assert_eq!(
            world.refusal_counts("127.0.0.8", Some(&entity)).await,
            (5, 0)
        );
        assert_eq!(
            world.refusal_counts("127.0.0.1", Some(&entity)).await,
            (0, 0),
            "injected peer IP, not the loopback socket address, must fill the NAT bucket"
        );
    }
    let mut replacement_handler = Arc::new(GameConnectionHandler::new(shared, 2));
    Arc::get_mut(&mut replacement_handler)
        .unwrap()
        .with_test_peer_ip("127.0.0.8".parse().unwrap());
    let (mut wire, server) = gate_transport(replacement_handler.clone()).await;
    wire.send(
        3,
        &ConnectServerReq {
            r#type: connect_server_req::ReqType::ReConnection as i32,
            entity_info: Some(entity_info.to_vec()),
            auth: Some(packed(Value::Binary(auth.to_vec())).to_vec()),
            ..Default::default()
        }
        .encode_to_vec(),
    )
    .await;
    let (index, body) = wire.frame().await;
    assert_eq!(index, 1);
    assert_eq!(
        ConnectServerResp::decode(body.as_slice()).unwrap().r#type,
        connect_server_resp::RespType::Reconnected as i32
    );
    if check_admission {
        assert_eq!(
            world
                .metrics
                .reconnect_account_lookups
                .load(Ordering::Relaxed),
            lookups_before + 6
        );
        assert_eq!(accounts.ban_checks.load(Ordering::Relaxed), bans_before + 6);
    }
    let (index, body) = wire.frame().await;
    assert_eq!(index, 4, "unexpected frame: {body:?}");
    assert_eq!(wire.frame().await.0, 2);
    if rpc_first {
        wire.send(
            4,
            &EntityMessage {
                method_name: Some(b"SwitchToAccount".to_vec()),
                ..Default::default()
            }
            .encode_to_vec(),
        )
        .await;
        let (index, body) = wire.frame().await;
        assert_eq!(index, 2);
        assert_eq!(
            EntityMessage::decode(body.as_slice())
                .unwrap()
                .method_name
                .as_deref(),
            Some(b"SwitchToAccountCB".as_slice())
        );
    }
    wire.send(3, &request(connect_server_req::ReqType::SwitchToAccount))
        .await;
    let (index, body) = wire.frame().await;
    assert_eq!(index, 1);
    assert_eq!(
        ConnectServerResp::decode(body.as_slice()).unwrap().r#type,
        connect_server_resp::RespType::SwitchToAccount as i32
    );
    assert_eq!(wire.frame().await.0, 4);
    assert_eq!(wire.frame().await.0, 2);
    wire.send(3, &request(connect_server_req::ReqType::NewConnection))
        .await;
    let (index, body) = wire.frame().await;
    assert_eq!(index, 1);
    assert_eq!(
        ConnectServerResp::decode(body.as_slice()).unwrap().r#type,
        connect_server_resp::RespType::Busy as i32
    );
    let (closed, mut closed_wire, closed_server) = transport().await;
    closed.close();
    handler
        .handle(
            closed,
            3,
            request(connect_server_req::ReqType::NewConnection).into(),
        )
        .await
        .unwrap();
    let mut byte = [0u8; 1];
    assert_eq!(closed_wire.stream.read(&mut byte).await.unwrap(), 0);
    assert_eq!(world.online().await, 1);
    world.shutdown().await;
    old_server.abort();
    server.abort();
    closed_server.abort();
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn deferred_state_queue_is_bounded_coalesced_and_cleared() {
    let mut deferred = DeferredGame::default();
    deferred.push(msg_id::ITEMS, vec![1; 8]);
    deferred.push(msg_id::ITEMS, vec![2; 4]);
    assert_eq!(deferred.packets.len(), 1);
    assert_eq!(deferred.packets[0].1, vec![2; 4]);
    for index in 0..DEFERRED_GAME_LIMIT {
        deferred.push(msg_id::GET_REWARD, vec![index as u8; 16]);
    }
    assert_eq!(deferred.packets.len(), DEFERRED_GAME_LIMIT);
    assert_eq!(
        deferred.bytes,
        deferred
            .packets
            .iter()
            .map(|(_, body)| body.len())
            .sum::<usize>()
    );
    assert_eq!(deferred.packets.len(), DEFERRED_GAME_LIMIT);
    for msg_id in SNAPSHOT_IDS {
        assert!(!DeferredGame::accepts(msg_id));
    }
    assert!(!DeferredGame::accepts(msg_id::POWER_PACKAGE));
    assert_eq!(deferred.packets.len(), DEFERRED_GAME_LIMIT);
    deferred.clear();
    deferred.push(msg_id::GET_REWARD, vec![1; 8]);
    deferred.push(msg_id::REVIVE_INFO, vec![2; 8]);
    assert!(!DeferredGame::accepts(msg_id::POWER_CHANGE));
    assert!(!DeferredGame::accepts(msg_id::POWER_PACKAGE));
    assert_eq!(deferred.packets.len(), 2);
    assert_eq!(deferred.packets[0].0, msg_id::GET_REWARD);
    assert_eq!(deferred.packets[1].0, msg_id::REVIVE_INFO);
    deferred.clear();
    assert!(deferred.packets.is_empty());
    assert_eq!(deferred.bytes, 0);
}

#[tokio::test]
async fn deferred_notices_flush_after_current_snapshots_in_order() {
    let mut fixture = Fixture::new(60, true, false).await;
    fixture.state.disconnect(fixture.context(7)).await;
    let (channel, mut wire, server) = transport().await;
    let (entity_info, auth) = fixture.request([3; 16]);
    fixture
        .state
        .reconnect_transport(
            fixture.context(99),
            "127.0.0.1".into(),
            reconnect::ReconnectBanStatus::Clear,
            channel,
            entity_info,
            auth,
        )
        .await
        .unwrap();
    for _ in 0..3 {
        wire.frame().await;
    }
    let expected = [msg_id::GET_REWARD, msg_id::REVIVE_INFO];
    for &msg_id in &expected {
        fixture.state.send_game(7, msg_id, &Void::default());
    }
    for msg_id in SNAPSHOT_IDS {
        for _ in 0..512 {
            fixture.state.send_game(7, msg_id, &Void::default());
        }
    }
    fixture
        .state
        .send_game(7, msg_id::SYNC_AOI_VIEW, &AoIViewChangeData::default());
    fixture
        .state
        .client_ready(fixture.context(99), [true, true, true])
        .await;
    let mut ids = Vec::new();
    loop {
        let (id, _) = wire.game().await;
        ids.push(id);
        if id == msg_id::REVIVE_INFO {
            break;
        }
    }
    assert_eq!(
        &ids[..5],
        &[
            msg_id::LOGIN_RECONNECT,
            msg_id::ENTITY_SELF,
            msg_id::SELF_INFO_END_FRAME_NOTIFY,
            msg_id::BUFF_UPDATE,
            msg_id::SYNC_AOI_VIEW
        ]
    );
    let mut expected_ids = SNAPSHOT_IDS.to_vec();
    expected_ids.extend_from_slice(&expected);
    assert_eq!(&ids[5..], &expected_ids);
    assert!(fixture.state.sessions[&7]
        .deferred
        .borrow()
        .packets
        .is_empty());
    server.abort();
}

#[tokio::test]
async fn kill_settling_during_grace_replays_committed_bag_exp_and_rewards_after_baseline() {
    let mut fixture = Fixture::new(60, true, false).await;
    let root = fixture._root.clone();
    for (name, body) in [
        ("NPCConfig", r#"{"1":{"_iID":1,"_iDrop":1}}"#),
        (
            "BaseLvLimitConfig",
            r#"{"10001":{"_iID":10001,"_iDay":1,"_iBaseLimit":99,"_iServerLv":1}}"#,
        ),
        (
            "MultiverseGroupConfig",
            r#"{"1":{"_iID":1,"_iValue_default":1}}"#,
        ),
        ("NPCDropConfig", r#"{"1":{"0":{"_iDropPool1":1}}}"#),
        (
            "DropPoolConfig",
            r#"{"1":{"_iDropGroup_1":[1,1000000,1,2]}}"#,
        ),
        (
            "DropGroupConfig",
            r#"{"1":[{"_iWeights":1,"_kDropItem":501,"_iMinNumber":2,"_iMaxNumber":2},{"_iWeights":1,"_kDropItem":100,"_iMinNumber":120,"_iMaxNumber":120}]}"#,
        ),
        (
            "ItemConfig",
            r#"{"501":{"_iID":501,"_iType":9,"_iStackLimit":100}}"#,
        ),
    ] {
        std::fs::write(root.join("config").join(format!("{name}.json")), body).unwrap();
    }
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(&root))));
    fixture.state.disconnect(fixture.context(7)).await;
    let (channel, mut wire, server) = transport().await;
    let (entity_info, auth) = fixture.request([3; 16]);
    fixture
        .state
        .reconnect_transport(
            fixture.context(99),
            "127.0.0.1".into(),
            reconnect::ReconnectBanStatus::Clear,
            channel,
            entity_info,
            auth,
        )
        .await
        .unwrap();
    for _ in 0..3 {
        wire.frame().await;
    }
    fixture.state.pending_kill_rewards.push(PendingKill {
        role: fixture.role_id,
        monster_uid: 999,
        npc_id: 1,
        monster_level: 1,
        scene_entry: 10111,
        mvp: None,
    });
    fixture.state.settle_kill_rewards().await;
    let saved = fixture
        .state
        .roles
        .get(fixture.role_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved.exp, 120);
    assert_eq!(
        fixture
            .state
            .roles
            .load_items(fixture.role_id)
            .await
            .unwrap()
            .iter()
            .map(|item| item.stack)
            .sum::<i32>(),
        2
    );
    fixture
        .state
        .client_ready(fixture.context(99), [true, true, true])
        .await;
    let mut ids = Vec::new();
    let mut bodies = HashMap::new();
    loop {
        let (id, body) = wire.game().await;
        ids.push(id);
        bodies.insert(id, body);
        if ids.iter().filter(|&&id| id == msg_id::GET_REWARD).count() == 2 {
            break;
        }
    }
    assert_eq!(
        &ids[..5],
        &[
            msg_id::LOGIN_RECONNECT,
            msg_id::ENTITY_SELF,
            msg_id::SELF_INFO_END_FRAME_NOTIFY,
            msg_id::BUFF_UPDATE,
            msg_id::SYNC_AOI_VIEW
        ]
    );
    assert!(ids[4..].contains(&msg_id::ITEMS));
    assert!(ids[4..].contains(&msg_id::ROLE_BASE_INFO));
    assert!(ids[4..].contains(&msg_id::GET_REWARD));
    let items = DbItemsInfoIncrement::decode(bodies[&msg_id::ITEMS].as_slice()).unwrap();
    let stacks: i32 = items
        .pack_info
        .values()
        .flat_map(|pack| {
            pack.value
                .as_ref()
                .into_iter()
                .flat_map(|value| match value {
                    db_items_info_increment::pack_info_field_increment::Value::All(pack) => {
                        pack.items.values()
                    }
                    _ => panic!("expected full bag snapshot"),
                })
                .map(|item| item.stack)
        })
        .sum();
    assert_eq!(stacks, 2);
    let rewards = GetRewardNotify::decode(bodies[&msg_id::GET_REWARD].as_slice()).unwrap();
    assert_eq!(rewards.reward_type, vec![1]);
    assert_eq!(rewards.rewards[0].item_entry, rewards::BASE_EXP_ITEM as i32);
    assert_eq!(rewards.rewards[0].stack, 120);
    server.abort();
}

#[tokio::test]
async fn daily_cap_drops_kill_base_exp_but_keeps_drops() {
    let mut fixture = Fixture::new(60, true, false).await;
    let root = fixture._root.clone();
    for (name, body) in [
        ("NPCConfig", r#"{"1":{"_iID":1,"_iDrop":1}}"#),
        (
            "BaseLvLimitConfig",
            r#"{"10001":{"_iID":10001,"_iDay":1,"_iBaseLimit":1,"_iServerLv":1}}"#,
        ),
        (
            "MultiverseGroupConfig",
            r#"{"1":{"_iID":1,"_iValue_default":1}}"#,
        ),
        ("NPCDropConfig", r#"{"1":{"0":{"_iDropPool1":1}}}"#),
        (
            "DropPoolConfig",
            r#"{"1":{"_iDropGroup_1":[1,1000000,1,2]}}"#,
        ),
        (
            "DropGroupConfig",
            r#"{"1":[{"_iWeights":1,"_kDropItem":501,"_iMinNumber":2,"_iMaxNumber":2},{"_iWeights":1,"_kDropItem":100,"_iMinNumber":120,"_iMaxNumber":120}]}"#,
        ),
        (
            "ItemConfig",
            r#"{"501":{"_iID":501,"_iType":9,"_iStackLimit":100}}"#,
        ),
    ] {
        std::fs::write(root.join("config").join(format!("{name}.json")), body).unwrap();
    }
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(&root))));
    fixture.state.pending_kill_rewards.push(PendingKill {
        role: fixture.role_id,
        monster_uid: 999,
        npc_id: 1,
        monster_level: 1,
        scene_entry: 10111,
        mvp: None,
    });
    fixture.state.settle_kill_rewards().await;
    let saved = fixture
        .state
        .roles
        .get(fixture.role_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((saved.level, saved.exp), (1, 0));
    assert_eq!(
        fixture
            .state
            .roles
            .load_items(fixture.role_id)
            .await
            .unwrap()
            .iter()
            .map(|item| item.stack)
            .sum::<i32>(),
        2
    );
}

#[tokio::test]
async fn half_open_kill_converges_from_baseline_snapshots_without_deferred_packets() {
    let mut fixture = Fixture::new(60, true, false).await;
    {
        let role = fixture
            .state
            .sessions
            .get_mut(&7)
            .unwrap()
            .role
            .as_mut()
            .unwrap();
        role.equip_levels.current_equip_plan = 2;
        role.equip_levels.inited = true;
        role.equip_levels.equip_plans.insert(
            2,
            ro3_db::EquipPlan {
                plan_name: "Reconnect".into(),
                ..Default::default()
            },
        );
    }
    let root = fixture._root.clone();
    for (name, body) in [
        ("NPCConfig", r#"{"1":{"_iID":1,"_iDrop":1}}"#),
        (
            "BaseLvLimitConfig",
            r#"{"10001":{"_iID":10001,"_iDay":1,"_iBaseLimit":99,"_iServerLv":1}}"#,
        ),
        (
            "MultiverseGroupConfig",
            r#"{"1":{"_iID":1,"_iValue_default":1}}"#,
        ),
        ("NPCDropConfig", r#"{"1":{"0":{"_iDropPool1":1}}}"#),
        (
            "DropPoolConfig",
            r#"{"1":{"_iDropGroup_1":[1,1000000,1,2]}}"#,
        ),
        (
            "DropGroupConfig",
            r#"{"1":[{"_iWeights":1,"_kDropItem":501,"_iMinNumber":2,"_iMaxNumber":2},{"_iWeights":1,"_kDropItem":100,"_iMinNumber":120,"_iMaxNumber":120}]}"#,
        ),
        (
            "ItemConfig",
            r#"{"501":{"_iID":501,"_iType":9,"_iStackLimit":100}}"#,
        ),
    ] {
        std::fs::write(root.join("config").join(format!("{name}.json")), body).unwrap();
    }
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(&root))));
    fixture.state.pending_kill_rewards.push(PendingKill {
        role: fixture.role_id,
        monster_uid: 999,
        npc_id: 1,
        monster_level: 1,
        scene_entry: 10111,
        mvp: None,
    });
    fixture.state.settle_kill_rewards().await;
    assert!(fixture.state.sessions[&7].channel.is_open());
    assert!(fixture.state.sessions[&7]
        .deferred
        .borrow()
        .packets
        .is_empty());
    let mut old_wire = fixture.wire.take().unwrap();
    let mut old_rewards = 0;
    loop {
        let (id, _) = old_wire.game().await;
        if id == msg_id::GET_REWARD {
            old_rewards += 1;
            if old_rewards == 2 {
                break;
            }
        }
    }
    let (channel, mut wire, server) = transport().await;
    let (entity_info, auth) = fixture.request([3; 16]);
    assert!(fixture
        .state
        .reconnect_transport(
            fixture.context(99),
            "127.0.0.1".into(),
            reconnect::ReconnectBanStatus::Clear,
            channel,
            entity_info,
            auth,
        )
        .await
        .unwrap()
        .is_some());
    for _ in 0..3 {
        wire.frame().await;
    }
    fixture
        .state
        .client_ready(fixture.context(99), [true, true, true])
        .await;
    for expected in [
        msg_id::LOGIN_RECONNECT,
        msg_id::ENTITY_SELF,
        msg_id::SELF_INFO_END_FRAME_NOTIFY,
        msg_id::BUFF_UPDATE,
        msg_id::SYNC_AOI_VIEW,
    ] {
        assert_eq!(wire.game().await.0, expected);
    }
    let mut bodies = HashMap::new();
    for expected in SNAPSHOT_IDS {
        let (id, body) = wire.game().await;
        assert_eq!(id, expected);
        bodies.insert(id, body);
    }
    let saved = fixture
        .state
        .roles
        .get(fixture.role_id)
        .await
        .unwrap()
        .unwrap();
    let base = RoleBaseInfoIncrement::decode(bodies[&msg_id::ROLE_BASE_INFO].as_slice()).unwrap();
    assert_eq!(base.exp, Some(saved.exp));
    assert_eq!(base.level, Some(saved.level));
    assert_eq!(saved.exp, 120);
    let items = DbItemsInfoIncrement::decode(bodies[&msg_id::ITEMS].as_slice()).unwrap();
    let stacks: i32 = items
        .pack_info
        .values()
        .flat_map(|pack| {
            pack.value
                .as_ref()
                .into_iter()
                .flat_map(|value| match value {
                    db_items_info_increment::pack_info_field_increment::Value::All(pack) => {
                        pack.items.values()
                    }
                    _ => panic!("expected full bag snapshot"),
                })
        })
        .map(|item| item.stack)
        .sum();
    assert_eq!(stacks, 2);
    let equip = DbEquipInfoIncrement::decode(bodies[&msg_id::EQUIP_INFO].as_slice()).unwrap();
    assert_eq!(
        equip.current_equip_plan,
        Some(
            fixture.state.sessions[&7]
                .role
                .as_ref()
                .unwrap()
                .equip_levels
                .current_equip_plan
        )
    );
    assert_eq!(equip.inited, Some(true));
    let plan = equip.equip_plans[&2].value.as_ref().unwrap();
    let db_equip_info_increment::equip_plans_field_increment::Value::All(plan) = plan else {
        panic!("expected full equipment plan snapshot");
    };
    assert_eq!(plan.plan_name, "Reconnect");
    assert!(tokio::time::timeout(Duration::from_millis(50), wire.game())
        .await
        .is_err());
    server.abort();
}

#[tokio::test]
async fn spatial_aoi_enters_at_view_radius_and_leaves_after_leave_radius() {
    let mut fixture = Fixture::new(0, true, false).await;
    let (peer_channel, _peer_wire, peer_server) = transport().await;
    let mut peer = fixture.state.sessions[&7].role.as_ref().unwrap().clone();
    peer.row.id += 1;
    peer.row.name = "DistancePeer".into();
    peer.pos = [200.0, 2.0, 13.0];
    let peer_id = peer.row.id;
    fixture.state.sessions.insert(
        8,
        Session {
            id: 8,
            account: "peer".into(),
            channel: peer_channel,
            self_pending: false,
            reload_generation: None,
            deferred: RefCell::new(DeferredGame::default()),
            stage: Stage::InWorld,
            role: Some(peer),
            settings: None,
            sync_versions: HashMap::new(),
            view_limit: crate::aoi::MAX_VIEW,
            name_board_limit: 1000,
            name_board_snapshot: RefCell::new(Vec::new()),
            initial_ready: true,
            interrupted_casts: Vec::new(),
            unit_team_id: 0,
        },
    );
    fixture.state.role_owner.insert(peer_id, 8);
    fixture.state.scenes.get_mut(&10111).unwrap().insert(8);
    tokio::spawn(async move { peer_server.await.unwrap() });

    fixture.state.sync_aoi(7, true);
    let (id, body) = fixture.wire.as_mut().unwrap().game().await;
    assert_eq!(id, msg_id::SYNC_AOI_VIEW);
    let view = AoIViewChangeData::decode(body.as_slice()).unwrap();
    assert!(view.b_reset);
    assert!(view.bases.iter().all(|base| base.uuid != peer_id as u64));

    fixture
        .state
        .sessions
        .get_mut(&8)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .pos = [50.0, 2.0, 13.0];
    fixture.state.sync_aoi(7, false);
    let (id, body) = fixture.wire.as_mut().unwrap().game().await;
    assert_eq!(id, msg_id::SYNC_AOI_VIEW);
    let view = AoIViewChangeData::decode(body.as_slice()).unwrap();
    assert!(view.bases.iter().any(|base| base.uuid == peer_id as u64));

    fixture
        .state
        .sessions
        .get_mut(&8)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .pos = [91.0, 2.0, 13.0];
    fixture.state.sync_aoi(7, false);
    let (id, body) = fixture.wire.as_mut().unwrap().game().await;
    assert_eq!(id, msg_id::SYNC_AOI_VIEW);
    let view = AoIViewChangeData::decode(body.as_slice()).unwrap();
    assert_eq!(view.leave_aoi, vec![peer_id as u64]);
}

#[tokio::test]
async fn reconnect_baseline_resets_stale_entities_and_always_syncs_empty_buffs() {
    let mut fixture = Fixture::new(60, true, false).await;
    let (peer_channel, mut peer_wire, peer_server) = transport().await;
    let peer_channel_id = peer_channel.id();
    fixture.state.live_channels.insert(peer_channel_id);
    fixture.state.live_transports.insert(8);
    let mut peer = fixture.state.sessions[&7].role.as_ref().unwrap().clone();
    peer.row.id += 1;
    peer.row.name = "DepartedPeer".into();
    fixture.state.sessions.insert(
        8,
        Session {
            id: 8,
            account: "peer".into(),
            channel: peer_channel,
            self_pending: false,
            reload_generation: None,
            deferred: RefCell::new(DeferredGame::default()),
            stage: Stage::InWorld,
            role: Some(peer),
            settings: None,
            sync_versions: HashMap::new(),
            view_limit: crate::aoi::MAX_VIEW,
            name_board_limit: 1000,
            name_board_snapshot: RefCell::new(Vec::new()),
            initial_ready: true,
            interrupted_casts: Vec::new(),
            unit_team_id: 0,
        },
    );
    fixture.state.scenes.get_mut(&10111).unwrap().insert(8);
    let template = MonsterTemplate {
        npc_id: 150001,
        level: 5,
        max_hp: 500,
        max_sp: 10,
        atk: 20,
        matk: 5,
        def: 3,
        mdef: 2,
        hit: 12,
        flee: 8,
        cri: 1,
        res_cri: 2,
        cast_speed: 10000,
        speed_cm: 140,
        element: 3,
        race: 1,
        size: 1,
        camp: 2,
        aggressive: false,
        roam_distance: 5.0,
        roam_time_ms: 2500,
        view_range: 8.0,
        leash_distance: 18.0,
        normal_attack: 600101,
        skill_ms: 700,
        swing_interval_ms: 1500,
        attack_range: 2.0,
        hit_point_ms: 350,
        body_remain_ms: 500,
        hatred_decline_speed: 1000,
        hatred_decline_time_ms: 2000,
        min_hatred_decline: 1,
    };
    let uid = (1i64 << 41) | 9;
    let monster = MonsterUnit {
        uid,
        scene: 10111,
        instance_id: 0,
        pos: [200.0, 0.0, 210.0],
        face: 0.0,
        home: [200.0, 0.0, 210.0],
        next_roam_ms: 0,
        moving: None,
        target: None,
        companion_target: None,
        threat: HashMap::new(),
        hatred: HatredRules {
            exceed_bp: 3000,
            heal_bp: 5000,
            clear_distance: 30.0,
            clear_time_ms: 10_000,
        },
        returning: false,
        boss_skills: None,
        boss_rotation: None,
        custom_data: Vec::new(),
        mvp: None,
        next_swing_ms: 0,
        busy_until_ms: 0,
        next_chase_ms: 0,
        next_path_ms: 0,
        detour: Detour::default(),
        pending_hits: Vec::new(),
        pending_boss_hits: Vec::new(),
        pending_boss_warnings: Vec::new(),
        scripted_idle: false,
        group_id: 9,
        home_point_id: 1,
        respawn_seconds: 7,
        life: MonsterLife::Alive,
        invulnerable: false,
        tower_damage_ratio: 0,
        tower_taken_ratio: 0,
        training_dummy: false,
        hp: 500,
        born_time_ms: 1234,
        buffs: Vec::new(),
        combat: MonsterCombat::from_template(&template),
        control: UnitControl::default(),
        template,
    };
    fixture.state.monsters.insert(uid, monster);
    fixture
        .state
        .scene_monsters
        .entry(10111)
        .or_default()
        .insert(uid);
    fixture.state.join_scene(7);
    let (id, body) = peer_wire.game().await;
    assert_eq!(id, msg_id::SYNC_AOI_VIEW);
    assert!(!AoIViewChangeData::decode(body.as_slice()).unwrap().b_reset);
    fixture.state.disconnect(fixture.context(7)).await;
    fixture.state.sessions.remove(&8);
    fixture.state.monsters.remove(&uid);
    fixture
        .state
        .scene_monsters
        .get_mut(&10111)
        .unwrap()
        .remove(&uid);
    let (channel, mut wire, server) = transport().await;
    let (entity_info, auth) = fixture.request([3; 16]);
    fixture
        .state
        .reconnect_transport(
            fixture.context(99),
            "127.0.0.1".into(),
            reconnect::ReconnectBanStatus::Clear,
            channel,
            entity_info,
            auth,
        )
        .await
        .unwrap();
    for _ in 0..3 {
        wire.frame().await;
    }
    fixture
        .state
        .client_ready(fixture.context(99), [true, true, true])
        .await;
    assert_eq!(wire.game().await.0, msg_id::LOGIN_RECONNECT);
    assert_eq!(wire.game().await.0, msg_id::ENTITY_SELF);
    assert_eq!(wire.game().await.0, msg_id::SELF_INFO_END_FRAME_NOTIFY);
    let (id, body) = wire.game().await;
    assert_eq!(id, msg_id::BUFF_UPDATE);
    let buffs = BuffUpdateNotify::decode(body.as_slice()).unwrap();
    assert!(buffs.is_view_sync);
    assert_eq!(buffs.unit_id, fixture.role_id);
    assert!(buffs.buffs.is_empty());
    let (id, body) = wire.game().await;
    assert_eq!(id, msg_id::SYNC_AOI_VIEW);
    let view = AoIViewChangeData::decode(body.as_slice()).unwrap();
    assert!(view.b_reset);
    assert!(view.leave_aoi.is_empty());
    assert!(view.bases.iter().all(|base| {
        base.uuid != fixture.role_id as u64
            && base.uuid != (fixture.role_id + 1) as u64
            && base.uuid != uid as u64
    }));
    assert_eq!(
        view.bases.len(),
        fixture.state.world_data.map(10111).npcs.len()
    );
    server.abort();
    peer_server.abort();
}

#[tokio::test]
async fn reconnect_resync_publishes_active_card_stats_and_power() {
    let mut fixture = Fixture::new(60, true, false).await;
    let root = fixture._root.clone();
    for (table, value) in [
        (
            "ItemConfig",
            serde_json::json!({
                "620": {"_iID": 620, "_iType": 5, "_iEquipPart": 4},
                "700": {"_iID": 700, "_iType": 4, "_iSubType": 400,
                    "_iCardPart": 3, "_iQuality": 1}
            }),
        ),
        (
            "EquipGridConfig",
            serde_json::json!({"3": {"_iID": 3, "_iGridCategory": 1}}),
        ),
        (
            "CardConfig",
            serde_json::json!({"1": {"_iID": 1, "_iCardID": 700, "_iTier": 0,
                "_kBasicAttribute": [[103, 13]], "_iPower": 9}}),
        ),
        (
            "CardUpgradeConfig",
            serde_json::json!({"1": {"_iID": 1, "_iLevel": 0, "_iParts": 3,
                "_iQuality": 1, "_iPower": 2}}),
        ),
        (
            "AttributeConfig",
            serde_json::json!({"103": {"_iID": 103, "_iPreAttri": 103,
                "_iCalculateType": 1, "_iDataType": 0}}),
        ),
    ] {
        std::fs::write(
            root.join(format!("config/{table}.json")),
            serde_json::to_vec(&value).unwrap(),
        )
        .unwrap();
    }
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(&root))));
    let item = |guid, entry, grid| ItemRow {
        guid,
        entry,
        stack: 1,
        pack: if grid >= 0 { 2 } else { 3 },
        sort: guid,
        expire_tm: 0,
        is_locked: false,
        bind_type: 0,
        bind_expire: 0,
        grid,
        attrs: Default::default(),
        enchantments: Default::default(),
    };
    fixture
        .state
        .sessions
        .get_mut(&7)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .items = vec![item(1, 620, 3), item(2, 700, -31)];
    fixture.state.rebuild_player_properties(7);
    let expected_power = compute_power(
        fixture.state.world_data.data(),
        &fixture.state.sessions[&7].role.as_ref().unwrap().row,
        &fixture.state.sessions[&7].role.as_ref().unwrap().items,
        &ro3_db::EquipLevels::default(),
        &Default::default(),
        false,
    );
    fixture
        .state
        .sessions
        .get_mut(&7)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .power = expected_power.clone();
    fixture.state.reconnect_resync(7);
    let mut wire = fixture.wire.take().unwrap();
    let (id, _) = wire.game().await;
    assert_eq!(id, msg_id::LOGIN_RECONNECT);
    let (id, body) = wire.game().await;
    assert_eq!(id, msg_id::ENTITY_SELF);
    let self_info = EntitySelf::decode(body.as_slice()).unwrap();
    let properties = self_info.base.unwrap().property;
    assert!(properties
        .iter()
        .any(|property| property.idx == 103 && property.data == 13));
    loop {
        let (id, body) = wire.game().await;
        if id == msg_id::ROLE_BASE_INFO {
            let base = RoleBaseInfoIncrement::decode(body.as_slice()).unwrap();
            assert_eq!(base.cur_power.unwrap().value, Some(
                ro3_proto::romsg::role_base_info_increment::cur_power_field_increment::Value::All(
                    expected_power.current,
                ),
            ));
            break;
        }
    }

    fixture
        .state
        .sessions
        .get_mut(&7)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .items[0]
        .grid = 0;
    fixture.state.rebuild_player_properties(7);
    fixture.state.reconnect_resync(7);
    loop {
        let (id, body) = wire.game().await;
        if id == msg_id::ENTITY_SELF {
            let self_info = EntitySelf::decode(body.as_slice()).unwrap();
            let properties = self_info.base.unwrap().property;
            assert!(properties
                .iter()
                .any(|property| property.idx == 103 && property.data == 0));
            break;
        }
    }
}

#[tokio::test]
async fn reconnect_preserves_authoritative_revive_deadline_and_revive_clears_it() {
    let mut fixture = Fixture::new(60, true, false).await;
    let deadline_ms = now_ms() + 5_000;
    let old_wire = fixture.wire.as_mut().unwrap();
    {
        let role = fixture
            .state
            .sessions
            .get_mut(&7)
            .unwrap()
            .role
            .as_mut()
            .unwrap();
        role.hp = 0;
        role.dead = true;
        role.revive_deadline_ms = deadline_ms;
    }
    fixture.state.send_revive_info(7, true);
    let (id, body) = old_wire.game().await;
    assert_eq!(id, msg_id::REVIVE_INFO);
    let normal = SyncClientPlayerReviveInfoNtf::decode(body.as_slice()).unwrap();
    assert!(normal.b_dead);
    assert_eq!(
        normal.revive_time,
        i64::try_from(deadline_ms / 1000).unwrap()
    );
    fixture.state.disconnect(fixture.context(7)).await;
    let (channel, mut wire, server) = transport().await;
    let (entity_info, auth) = fixture.request([3; 16]);
    fixture
        .state
        .reconnect_transport(
            fixture.context(99),
            "127.0.0.1".into(),
            reconnect::ReconnectBanStatus::Clear,
            channel,
            entity_info,
            auth,
        )
        .await
        .unwrap();
    for _ in 0..3 {
        wire.frame().await;
    }
    fixture
        .state
        .client_ready(fixture.context(99), [true, true, true])
        .await;
    let (_id, body) = loop {
        let message = wire.game().await;
        if message.0 == msg_id::REVIVE_INFO {
            break message;
        }
    };
    let reconnect = SyncClientPlayerReviveInfoNtf::decode(body.as_slice()).unwrap();
    assert!(reconnect.b_dead);
    assert_eq!(reconnect.revive_time, normal.revive_time);
    assert_eq!(reconnect.revive_time, now_secs() as i64 + 5);
    fixture
        .state
        .revive(7, &EntityReliveReq::default().encode_to_vec());
    let (id, body) = loop {
        let message = wire.game().await;
        if message.0 == msg_id::REVIVE_INFO {
            break message;
        }
    };
    assert_eq!(id, msg_id::REVIVE_INFO);
    assert_eq!(
        SyncClientPlayerReviveInfoNtf::decode(body.as_slice())
            .unwrap()
            .revive_time,
        0
    );
    assert_eq!(
        fixture.state.sessions[&7]
            .role
            .as_ref()
            .unwrap()
            .revive_deadline_ms,
        0
    );
    server.abort();
}

#[tokio::test]
async fn reattach_rejects_other_account_and_stale_context_without_detaching_role() {
    let mut fixture = Fixture::new(60, true, false).await;
    let (channel, _wire, server) = transport().await;
    assert!(fixture
        .state
        .reattach_account(fixture.context(7), "other".into(), channel.clone())
        .await
        .is_err());
    assert!(fixture
        .state
        .reattach_account(
            reconnect::ConnectionContext {
                connection_id: 7,
                generation: 6
            },
            "player".into(),
            channel
        )
        .await
        .is_err());
    assert!(fixture.state.sessions[&7].role.is_some());
    assert_eq!(fixture.state.sessions[&7].stage, Stage::InWorld);
    server.abort();
}

async fn gate_fixture() -> (
    Arc<GameConnectionHandler>,
    WorldHandle,
    Arc<ro3_db::AccountStore>,
    std::path::PathBuf,
) {
    let root = std::env::temp_dir().join(format!(
        "ro3-gate-lifecycle-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("config")).unwrap();
    let db = Arc::new(ro3_db::Db::open(ro3_db::DbConfig::new(root.join("test.db"))).unwrap());
    let accounts = Arc::new(ro3_db::AccountStore::new(db.clone(), true));
    accounts
        .login_or_register("player", "password", "test", "127.0.0.1")
        .await
        .unwrap();
    let world = WorldHandle::start(
        WorldConfig::default(),
        Arc::new(RoleStore::new(db, 6)),
        Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(&root)))),
        Arc::new(AtomicU64::new(0)),
        GateAuthRegistry::new(),
    );
    let handler = Arc::new(GameConnectionHandler::new(
        Arc::new(GameGateState {
            crypto: Arc::new(ro3_crypto::GateCrypto::load_or_create(&root).unwrap()),
            accounts: accounts.clone(),
            world: world.clone(),
        }),
        1,
    ));
    (handler, world, accounts, root)
}

async fn new_connection_request(accounts: &ro3_db::AccountStore) -> Bytes {
    let sign = ro3_db::accounts::issue_engine_sign(accounts, "player")
        .await
        .unwrap();
    ConnectServerReq {
        r#type: connect_server_req::ReqType::NewConnection as i32,
        token: Some(
            packed(Value::Map(vec![(
                Value::String("Sign".into()),
                Value::String(sign.into()),
            )]))
            .to_vec(),
        ),
        ..Default::default()
    }
    .encode_to_vec()
    .into()
}

async fn gate_transport(handler: Arc<GameConnectionHandler>) -> (TestWire, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let socket = TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let mut stream = socket
        .connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let (socket, _) = listener.accept().await.unwrap();
    let disconnect_handler = handler.clone();
    let (captured, mut receiver) = mpsc::channel(1);
    let server = tokio::spawn(ro3_net::serve_connection(
        socket,
        Arc::new(GateCapture {
            handler: handler.clone(),
            captured,
        }),
        Arc::new(ro3_net::Metrics::default()),
        Arc::new(move || {
            disconnect_handler
                .shared()
                .world
                .disconnect_now(disconnect_handler.disconnect_context());
        }),
    ));
    stream
        .write_all(&ro3_net::encode_frame(1, b""))
        .await
        .unwrap();
    let mut plain = Vec::new();
    let token = loop {
        if plain.len() >= 6 {
            let length = i32::from_le_bytes(plain[..4].try_into().unwrap()) as usize;
            if plain.len() >= 4 + length {
                let index = u16::from_le_bytes(plain[4..6].try_into().unwrap());
                let body = plain[6..4 + length].to_vec();
                plain.drain(..4 + length);
                assert_eq!(index, 10);
                break EncryptToken::decode(body.as_slice()).unwrap().token;
            }
        }
        let mut chunk = [0u8; 1024];
        let read = stream.read(&mut chunk).await.unwrap();
        assert_ne!(read, 0);
        plain.extend_from_slice(&chunk[..read]);
    };
    let key = vec![9u8; 20];
    let envelope = handler_crypto_seal(&handler, &key, token);
    stream
        .write_all(&ro3_net::encode_frame(2, &envelope.encode_to_vec()))
        .await
        .unwrap();
    let mut wire = TestWire {
        stream,
        converter: StreamConverter::new(&key),
        plain: Vec::new(),
        channel: receiver.recv().await.unwrap(),
    };
    assert_eq!(wire.frame().await.0, 11);
    (wire, server)
}

async fn gate_reconnect_request(
    shared: Arc<GameGateState>,
    session_id: u64,
    ip: std::net::IpAddr,
    entity_info: Option<Vec<u8>>,
    auth: Option<Vec<u8>>,
) -> TestWire {
    let mut handler = GameConnectionHandler::new(shared, session_id);
    handler.with_test_peer_ip(ip);
    let handler = Arc::new(handler);
    let (mut wire, server) = gate_transport(handler.clone()).await;
    assert_eq!(
        wire.channel.remote().ip(),
        "127.0.0.1".parse::<std::net::IpAddr>().unwrap()
    );
    wire.send(
        3,
        &ConnectServerReq {
            r#type: connect_server_req::ReqType::ReConnection as i32,
            entity_info,
            auth,
            ..Default::default()
        }
        .encode_to_vec(),
    )
    .await;
    assert_eq!(wire.frame().await.0, 1);
    server.abort();
    wire
}

fn handler_crypto_seal(
    handler: &GameConnectionHandler,
    key: &[u8],
    token: i64,
) -> ro3_proto::phonest::EncryptKeyString {
    handler
        .shared()
        .crypto
        .seal_session_key(key, token)
        .unwrap()
}

#[tokio::test]
async fn gate_malformed_and_unknown_reconnects_record_ip_refusals() {
    for malformed in [true, false] {
        let (handler, world, accounts, root) = gate_fixture().await;
        let (mut wire, server) = gate_transport(handler.clone()).await;
        for _ in 0..5 {
            let request = ConnectServerReq {
                r#type: connect_server_req::ReqType::ReConnection as i32,
                entity_info: Some(if malformed {
                    b"malformed".to_vec()
                } else {
                    packed(Value::String("unknown".into())).to_vec()
                }),
                auth: None,
                ..Default::default()
            };
            wire.send(3, &request.encode_to_vec()).await;
            assert_eq!(wire.frame().await.0, 1);
        }
        assert_eq!(world.refusal_counts("127.0.0.1", None).await, (5, 0));
        assert!(world.refusal_counts("127.0.0.1", Some("unknown")).await.1 == 0);
        let lookups_before = world
            .metrics
            .reconnect_account_lookups
            .load(Ordering::Relaxed);
        let bans_before = accounts.ban_checks.load(Ordering::Relaxed);
        wire.send(
            3,
            &ConnectServerReq {
                r#type: connect_server_req::ReqType::ReConnection as i32,
                entity_info: Some(if malformed {
                    b"malformed".to_vec()
                } else {
                    packed(Value::String("unknown".into())).to_vec()
                }),
                auth: None,
                ..Default::default()
            }
            .encode_to_vec(),
        )
        .await;
        assert_eq!(wire.frame().await.0, 1);
        assert_eq!(world.refusal_counts("127.0.0.1", None).await, (5, 0));
        assert_eq!(
            world
                .metrics
                .reconnect_account_lookups
                .load(Ordering::Relaxed),
            lookups_before
        );
        assert_eq!(accounts.ban_checks.load(Ordering::Relaxed), bans_before);
        server.abort();
        world.shutdown().await;
        let _ = std::fs::remove_dir_all(root);
    }
}

#[tokio::test]
async fn gate_close_immediately_after_connected_cleans_session_and_allows_login() {
    let (handler, world, accounts, root) = gate_fixture().await;
    let (mut wire, mut server) = gate_transport(handler.clone()).await;
    let request = new_connection_request(&accounts).await;
    wire.send(3, &request).await;
    assert_eq!(wire.frame().await.0, 1);
    tokio::time::timeout(Duration::from_secs(2), async {
        while world.online().await != 1 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    drop(wire);
    tokio::time::timeout(Duration::from_secs(5), &mut server)
        .await
        .expect("connection driver should finish")
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while world.online().await != 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(world.connection_counts(1).await, (0, 0, 0, 0));
    let (next_channel, mut next_wire, next_server) = transport().await;
    let next_handler = Arc::new(GameConnectionHandler::new(handler.shared().clone(), 2));
    next_handler.handle(next_channel, 3, request).await.unwrap();
    let (index, body) = next_wire.frame().await;
    assert_eq!(index, 1);
    assert_eq!(
        ConnectServerResp::decode(body.as_slice()).unwrap().r#type,
        connect_server_resp::RespType::Connected as i32
    );
    assert_eq!(world.online().await, 1);
    world.shutdown().await;
    server.abort();
    next_server.abort();
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn final_cleanup_removes_grace_deadline_for_live_displaced_and_expired_sessions() {
    for expired in [false, true] {
        let mut fixture = Fixture::new(60, true, false).await;
        fixture.state.disconnect(fixture.context(7)).await;
        if expired {
            fixture
                .state
                .expire_grace(Instant::now() + Duration::from_secs(61))
                .await;
            assert!(fixture.state.sessions.is_empty());
            fixture.state.grace_expiries.insert((Instant::now(), 7));
        }
        fixture.state.final_cleanup(7).await.unwrap();
        assert!(fixture.state.grace_expiries.is_empty());
        fixture
            .state
            .expire_grace(Instant::now() + Duration::from_secs(62))
            .await;
        assert!(fixture.state.grace_expiries.is_empty());
        fixture.state.final_cleanup(7).await.unwrap();
    }
}

#[tokio::test]
async fn normal_same_account_logins_displace_without_counting_refusals() {
    let mut fixture = Fixture::new(60, true, false).await;
    let refused_before = fixture.state.metrics.refused.load(Ordering::Relaxed);
    let (old_channel, _old_wire, old_server) = transport().await;
    fixture
        .state
        .attach(SessionInit {
            id: 8,
            account: "player".into(),
            channel: old_channel,
        })
        .await
        .unwrap();
    assert!(!fixture.state.sessions.contains_key(&7));
    assert_eq!(
        fixture.state.metrics.refused.load(Ordering::Relaxed),
        refused_before
    );
    let (new_channel, _new_wire, new_server) = transport().await;
    fixture
        .state
        .attach(SessionInit {
            id: 9,
            account: "player".into(),
            channel: new_channel,
        })
        .await
        .unwrap();
    assert!(!fixture.state.sessions.contains_key(&8));
    assert!(fixture.state.sessions.contains_key(&9));
    assert_eq!(
        fixture.state.metrics.refused.load(Ordering::Relaxed),
        refused_before
    );
    old_server.abort();
    new_server.abort();
}

#[tokio::test]
async fn closed_fallback_claim_is_consumed_without_success() {
    let mut fixture = Fixture::new(60, true, false).await;
    fixture.state.disconnect(fixture.context(7)).await;
    let (channel, _wire, server) = transport().await;
    let (entity_info, auth) = fixture.request([3; 16]);
    assert!(fixture
        .state
        .reconnect_transport(
            fixture.context(99),
            "127.0.0.1".into(),
            reconnect::ReconnectBanStatus::Clear,
            channel,
            entity_info,
            auth,
        )
        .await
        .unwrap()
        .is_some());
    fixture.state.sessions[&7].channel.close();
    fixture.state.resync_fallbacks.insert(7, Instant::now());
    fixture.state.tick_deadlines(Instant::now());
    assert!(!fixture.state.resync_fallbacks.contains_key(&7));
    assert!(fixture
        .state
        .reconnect
        .by_session(7)
        .unwrap()
        .resync
        .is_none());
    assert!(fixture.state.sessions[&7].self_pending);
    fixture.state.tick_deadlines(Instant::now());
    assert!(!fixture.state.resync_fallbacks.contains_key(&7));
    server.abort();
}

#[tokio::test]
async fn stale_fallback_claim_is_consumed_without_resync() {
    let mut fixture = Fixture::new(60, true, false).await;
    fixture.state.disconnect(fixture.context(7)).await;
    let (channel, _wire, server) = transport().await;
    let (entity_info, auth) = fixture.request([3; 16]);
    assert!(fixture
        .state
        .reconnect_transport(
            fixture.context(99),
            "127.0.0.1".into(),
            reconnect::ReconnectBanStatus::Clear,
            channel,
            entity_info,
            auth,
        )
        .await
        .unwrap()
        .is_some());
    let stale = reconnect::ResyncToken {
        session_id: 7,
        revision: 0,
        generation: 0,
    };
    fixture.state.resync_fallbacks.insert(7, Instant::now());
    fixture.state.claim_resync(stale);
    assert!(!fixture.state.resync_fallbacks.contains_key(&7));
    assert!(fixture
        .state
        .reconnect
        .by_session(7)
        .unwrap()
        .resync
        .is_none());
    assert!(fixture.state.sessions[&7].self_pending);
    server.abort();
}

#[tokio::test]
async fn role_detach_and_reselection_do_not_replay_stale_interrupted_cast() {
    let mut fixture = Fixture::new(60, true, false).await;
    fixture.state.pending_swings.push(PendingSwing {
        role: fixture.role_id,
        target: 1,
        skill: 42,
        session_id: 1234,
        at_ms: u64::MAX,
        heal: false,
        buff: false,
        area: false,
        center: [0.0; 3],
        face: 0.0,
        started_ms: 0,
        chant_ms: 1000,
    });
    fixture.state.disconnect(fixture.context(7)).await;
    assert_eq!(fixture.state.sessions[&7].interrupted_casts, vec![1234]);
    let (channel, _wire, server) = transport().await;
    fixture
        .state
        .reconnect_transport(
            fixture.context(99),
            "127.0.0.1".into(),
            reconnect::ReconnectBanStatus::Clear,
            channel,
            fixture.request([3; 16]).0,
            fixture.request([3; 16]).1,
        )
        .await
        .unwrap()
        .unwrap();
    assert!(fixture.state.sessions[&7].self_pending);
    Box::pin(fixture.state.handle(7, msg_id::LOGOUT, Bytes::new()))
        .await
        .unwrap();
    assert!(fixture.state.sessions[&7].interrupted_casts.is_empty());
    Box::pin(
        fixture.state.handle(
            7,
            msg_id::LOGIN_ROLE_SELECT,
            AccountLoginSelectRoleReq {
                area_id: 1,
                id: fixture.role_id,
                account: "player".into(),
                ..Default::default()
            }
            .encode_to_vec()
            .into(),
        ),
    )
    .await
    .unwrap();
    Box::pin(
        fixture.state.handle(
            7,
            msg_id::SCENE_LOADED,
            SceneLoadedReq {
                scene_id: fixture.state.sessions[&7]
                    .role
                    .as_ref()
                    .unwrap()
                    .row
                    .scene_entry,
                ..Default::default()
            }
            .encode_to_vec()
            .into(),
        ),
    )
    .await
    .unwrap();
    let context = fixture.state.connections[&99].context;
    fixture
        .state
        .reconnect
        .issue(reconnect::ReconnectTicket::new(
            7,
            format!("ava-{}", fixture.role_id),
            1,
            [3; 16],
        ));
    fixture
        .state
        .reconnect
        .by_session_mut(7)
        .unwrap()
        .client_ready = true;
    fixture.state.disconnect(context).await;
    assert!(fixture.state.eligible_for_grace(7));
    let (reconnected, mut wire, _reconnect_server) = transport().await;
    let generation = reconnected.id();
    let (entity_info, auth) = fixture.request([3; 16]);
    let entity = reconnect::parse_mailbox(entity_info.as_deref().unwrap()).unwrap();
    let auth = reconnect::parse_auth(auth.as_deref().unwrap()).unwrap();
    assert!(fixture
        .state
        .reconnect
        .by_entity(&entity)
        .unwrap()
        .valid_auth(auth));
    assert!(reconnected.is_open() && reconnected.is_encrypted());
    assert!(!fixture.state.connections.contains_key(&99));
    assert!(fixture
        .state
        .reconnect_transport(
            reconnect::ConnectionContext {
                connection_id: 99,
                generation: reconnected.id()
            },
            "127.0.0.1".into(),
            reconnect::ReconnectBanStatus::Clear,
            reconnected,
            entity_info,
            Some(packed(Value::Binary(auth.to_vec()))),
        )
        .await
        .unwrap()
        .is_some());
    for _ in 0..3 {
        wire.frame().await;
    }
    fixture
        .state
        .client_ready(
            reconnect::ConnectionContext {
                connection_id: 99,
                generation,
            },
            [true, true, true],
        )
        .await;
    for _ in 0..3 {
        assert_ne!(wire.game().await.0, msg_id::SKILL_END);
    }
    for _ in 0..7 {
        assert_ne!(wire.game().await.0, msg_id::SKILL_END);
    }
    server.abort();
    _reconnect_server.abort();
}

#[tokio::test]
async fn pending_resync_refuses_item_and_skill_mutation_but_allows_heartbeat() {
    let mut fixture = Fixture::new(60, true, false).await;
    let role_id = fixture.role_id;
    let scene = fixture.state.sessions[&7].role.as_ref().unwrap().scene;
    let pos = ro3_proto::romsg::Vec3 {
        x: 11.0,
        y: 2.0,
        z: 13.0,
    };
    let root = fixture._root.clone();
    std::fs::write(
        root.join("config/ItemConfig.json"),
        r#"{"501":{"_iID":501,"_iType":9,"_iStackLimit":100,"_iCD":[5000],"_kCDGroup":[7,9000]}}"#,
    )
    .unwrap();
    std::fs::write(
        root.join("config/SkillConfig.json"),
        r#"{"1":{"_iID":1,"_iBasicType":1,"_iIsNormalAtk":1,"_iDistanceMax":100,"_iCD":5000}}"#,
    )
    .unwrap();
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(&root))));
    fixture
        .state
        .sessions
        .get_mut(&7)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .items
        .push(ItemRow {
            guid: 1,
            entry: 501,
            stack: 3,
            pack: 1,
            sort: 1,
            expire_tm: 0,
            is_locked: false,
            bind_type: 0,
            bind_expire: 0,
            grid: 0,
            attrs: Default::default(),
            enchantments: Default::default(),
        });
    fixture.state.disconnect(fixture.context(7)).await;
    let (channel, mut wire, server) = transport().await;
    let (entity_info, auth) = fixture.request([3; 16]);
    assert!(fixture
        .state
        .reconnect_transport(
            fixture.context(99),
            "127.0.0.1".into(),
            reconnect::ReconnectBanStatus::Clear,
            channel,
            entity_info,
            auth,
        )
        .await
        .unwrap()
        .is_some());
    for _ in 0..3 {
        wire.frame().await;
    }
    let refused_before = fixture.state.metrics.refused.load(Ordering::Relaxed);
    fixture
        .state
        .handle(
            7,
            msg_id::USE_ITEM,
            ItemUseReq {
                item_guid: 1,
                item_count: 1,
                ..Default::default()
            }
            .encode_to_vec()
            .into(),
        )
        .await
        .unwrap();
    fixture
        .state
        .handle(
            7,
            msg_id::USE_SKILL,
            CastSkillReq {
                skill_id: 1,
                target_id: role_id,
                target_pos: Some(pos),
                ..Default::default()
            }
            .encode_to_vec()
            .into(),
        )
        .await
        .unwrap();
    let role = fixture.state.sessions[&7].role.as_ref().unwrap();
    assert_eq!(role.items[0].stack, 3);
    assert!(role.item_cds.is_empty());
    assert!(role.item_group_cds.is_empty());
    assert!(role.skill_cds.is_empty());
    assert!(role.skill_cd_starts.is_empty());
    assert_eq!(role.next_swing_ms, 0);
    assert_eq!(role.scene, scene);
    assert!(fixture.state.pending_swings.is_empty());
    assert_eq!(
        fixture.state.metrics.refused.load(Ordering::Relaxed),
        refused_before + 2
    );
    assert!(fixture.state.sessions[&7]
        .deferred
        .borrow()
        .packets
        .is_empty());
    assert!(tokio::time::timeout(Duration::from_millis(50), wire.game())
        .await
        .is_err());
    fixture
        .state
        .handle(7, msg_id::HEARTBEAT, Bytes::new())
        .await
        .unwrap();
    assert_eq!(wire.game().await.0, msg_id::HEARTBEAT);
    server.abort();
}

#[tokio::test]
async fn settled_reconnect_emits_task_snapshot_after_baseline_without_duplicating_state() {
    let scene = ro3_db::SPAWN_SCENE_ENTRY;
    let task_config = serde_json::json!({
        "7": {
            "_iTaskID": 7,
            "_kAcceptTask": [3],
            "_kDeliverTask": [3],
            "_kProgressTarget": [[104001, 9, scene, 11]]
        }
    });
    let scene_key = scene.to_string();
    let map_config = serde_json::json!({
        scene_key: {"_iID": scene, "_kName": [2], "_kResSceneEditorName": "quest"}
    });
    let scene_editor = serde_json::json!({
        "m_kAllPoints": {
            "9": {"position": {"x": 11.0, "y": 2.0, "z": 13.0}, "direction": 0.0}
        }
    });
    let mut fixture = Fixture::new_with_config(
        60,
        true,
        false,
        &[
            ("TaskConfig.json", task_config),
            ("MapConfig.json", map_config),
        ],
        &[("quest.json", scene_editor)],
    )
    .await;
    fixture.state.tasks_login_sync(7).await;
    fixture
        .state
        .handle_task_message(
            7,
            tasks::TASK_ACCEPT,
            &ro3_proto::romsg::TaskAcceptReq { id: 7, npc_id: 0 }.encode_to_vec(),
        )
        .await
        .unwrap();
    fixture
        .state
        .handle_task_message(
            7,
            tasks::CLIENT_NPC_INTERACT,
            &ro3_proto::romsg::ClientNpcInteractReq {
                npc_uid: 0,
                dialog_id: 11,
                areapointid: 9,
                sort_id: 0,
            }
            .encode_to_vec(),
        )
        .await
        .unwrap();

    let (channel, mut wire, server) = transport().await;
    let (entity_info, candidate) = fixture.request([3; 16]);
    assert!(fixture
        .state
        .reconnect_transport(
            fixture.context(99),
            "127.0.0.1".into(),
            reconnect::ReconnectBanStatus::Clear,
            channel,
            entity_info,
            candidate,
        )
        .await
        .unwrap()
        .is_some());
    for _ in 0..3 {
        wire.frame().await;
    }
    fixture
        .state
        .client_ready(fixture.context(99), [true, true, true])
        .await;

    let baseline = [
        msg_id::LOGIN_RECONNECT,
        msg_id::ENTITY_SELF,
        msg_id::SELF_INFO_END_FRAME_NOTIFY,
        msg_id::BUFF_UPDATE,
        msg_id::SYNC_AOI_VIEW,
    ];
    for expected in baseline.into_iter().chain(SNAPSHOT_IDS) {
        let (id, _) = wire.game().await;
        assert_eq!(id, expected);
    }
    let (id, body) = wire.game().await;
    assert_eq!(id, tasks::TASK_INFO_SYNC);
    let synced = ro3_proto::romsg::DbTaskInfoIncrement::decode(body.as_slice()).unwrap();
    assert!(synced.version > 0);
    assert!(synced.sync_all_mark);
    assert_eq!(synced.infos.len(), 1);
    let Some(ro3_proto::romsg::db_task_info_increment::infos_field_increment::Value::All(info)) =
        synced.infos[&7].value.as_ref()
    else {
        panic!("expected full task info entry");
    };
    assert_eq!(info.status, 3);
    assert_eq!(info.complete_num, vec![1]);
    assert!(tokio::time::timeout(Duration::from_millis(50), wire.game())
        .await
        .is_err());
    server.abort();
}

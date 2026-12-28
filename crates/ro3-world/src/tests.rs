use super::*;

mod skill_cleanse_tests;

pub(crate) use suite::{
    card_item, card_role, chat_outputs, checkpoint_fixture, checkpoint_fixture_root,
    checkpoint_state, dungeon_progress_state, party_buff_swing, test_channel, test_game_frame,
    TestRoot,
};

mod suite {
    use ro3_db::{Db, DbConfig};
    use serde_json::json;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize};

    pub(crate) struct RecordingCheckpoints {
        inner: Arc<RoleStore>,
        failures: AtomicBool,
        persistent_failure: AtomicBool,
        writes: AtomicUsize,
        close_on_write: parking_lot::Mutex<Option<ChannelHandle>>,
    }

    impl CheckpointStore for RecordingCheckpoints {
        fn write_checkpoint(
            &self,
            checkpoint: Checkpoint,
        ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + '_>> {
            self.writes.fetch_add(1, Ordering::Relaxed);
            if let Some(channel) = self.close_on_write.lock().take() {
                channel.close();
            }
            if self.persistent_failure.load(Ordering::Relaxed)
                || self.failures.swap(false, Ordering::Relaxed)
            {
                return Box::pin(async { Err(DbError::Closed) });
            }
            Box::pin(async move {
                <RoleStore as CheckpointStore>::write_checkpoint(&self.inner, checkpoint).await
            })
        }
    }

    struct TestChannel(Arc<parking_lot::Mutex<Option<ChannelHandle>>>);

    impl ro3_net::FrameHandler for TestChannel {
        fn handle<'a>(
            &'a self,
            channel: ChannelHandle,
            _index: u16,
            _body: Bytes,
        ) -> Pin<
            Box<
                dyn Future<Output = Result<ro3_net::InboundDirective, ro3_net::NetError>>
                    + Send
                    + 'a,
            >,
        > {
            Box::pin(async move {
                *self.0.lock() = Some(channel);
                Ok(ro3_net::InboundDirective::None)
            })
        }
    }

    pub(crate) async fn test_channel() -> ChannelHandle {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let captured = Arc::new(parking_lot::Mutex::new(None));
        let handler = Arc::new(TestChannel(captured.clone()));
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            ro3_net::serve_connection(
                socket,
                handler,
                Arc::new(ro3_net::Metrics::default()),
                Arc::new(|| {}),
            )
            .await;
        });
        let client = tokio::net::TcpStream::connect(address).await.unwrap();
        client.set_nodelay(true).unwrap();
        use tokio::io::AsyncWriteExt;
        let (_reader, mut writer) = client.into_split();
        writer
            .write_all(&ro3_net::encode_frame(1, b"x"))
            .await
            .unwrap();
        let channel = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Some(channel) = captured.lock().clone() {
                    break channel;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        server.abort();
        channel
    }

    pub(crate) fn checkpoint_fixture_root() -> std::path::PathBuf {
        static NEXT_ROOT: AtomicU64 = AtomicU64::new(0);
        loop {
            let root = std::env::temp_dir().join(format!(
                "ro3-checkpoint-{}-{}",
                std::process::id(),
                NEXT_ROOT.fetch_add(1, Ordering::Relaxed)
            ));
            match std::fs::create_dir(&root) {
                Ok(()) => return root,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("failed to create checkpoint test root: {error}"),
            }
        }
    }

    pub(crate) fn checkpoint_fixture() -> (std::path::PathBuf, Arc<RoleStore>, Arc<WorldData>) {
        let root = checkpoint_fixture_root();
        std::fs::create_dir_all(root.join("data/config")).unwrap();
        std::fs::create_dir_all(root.join("data/sceneeditor")).unwrap();
        std::fs::create_dir_all(root.join("data/nav")).unwrap();
        std::fs::write(
            root.join("data/config/MapConfig.json"),
            r#"{"10111":{"_iID":10111,"_kName":[1],"_kResSceneEditorName":"map_a","_iMapResourceID":501},
                "20222":{"_iID":20222,"_kName":[2],"_kResSceneEditorName":"map_b","_iMapResourceID":502}}"#,
        ).unwrap();
        std::fs::write(
            root.join("data/config/MapResource.json"),
            r#"{"501":{"_iID":501,"_kNavDataName":"map_a_dynamicmapdata.bytes"},"502":{"_iID":502,"_kNavDataName":"map_b_dynamicmapdata.bytes"}}"#,
        ).unwrap();
        std::fs::write(
            root.join("data/config/Localization_en.json"),
            r#"{"1":{"_iID":1,"_kDes":"Map A"},"2":{"_iID":2,"_kDes":"Map B"}}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("data/config/NPCConfig.json"),
            r#"{"7010001":{"_iID":7010001,"_kName":[1],"_iCamp":1,"_iInteractID":[8,9]}}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("data/config/SkillConfig.json"),
            r#"{"600101":{"_iID":600101,"_iBasicType":1,"_iIsNormalAtk":1,
                "_iDmgType":1,"_iRangeType":1,"_iRelease":1,"_iDistanceMax":300,
                "_iSkillID":600101,"_kDamageParam1":[100]}}"#,
        )
        .unwrap();
        for (name, born, kafra) in [
            ("map_a", (1.0, 2.0, 3.0), (4.0, 5.0, 6.0)),
            ("map_b", (11.0, 12.0, 13.0), (401.0, 0.0, 501.0)),
        ] {
            std::fs::write(
                root.join(format!("data/nav/{name}_dynamicmapdata.bytes")),
                ro3_data::nav::synthetic_grid(64, 64, &[], &[], 0, &[]),
            )
            .unwrap();
            let mut npcs = serde_json::json!({
                "0": {"NpcTag": 28, "NpcId": 7010001, "IsKaPuLaPos": true,
                    "x": kafra.0, "y": kafra.1, "z": kafra.2, "eulerAnglesY": 90.0, "Id": 1, "AreaID": 2}
            });
            if name == "map_a" {
                npcs["1"] = serde_json::json!({"NpcTag": 26, "NpcId": 7010001,
                    "x": 1.0, "y": 2.0, "z": 3.0, "eulerAnglesY": 0.0, "Id": 3,
                    "TravelPointID": 4, "TravelTargetInfoArray": [{"MapID": 20222, "TravelPointID": 4}]});
                npcs["2"] = serde_json::json!({"NpcTag": 26, "NpcId": 7010001,
                    "x": 7.0, "y": 8.0, "z": 9.0, "eulerAnglesY": 0.0,
                    "TravelPointID": 5, "TravelTargetInfoArray": [{"MapID": 10111, "TravelPointID": 5}],
                    "FootholdPos_x": 1.0, "FootholdPosRot": 180.0});
            } else {
                npcs["1"] = serde_json::json!({"NpcTag": 26, "NpcId": 7010001,
                    "x": 11.0, "y": 12.0, "z": 13.0, "eulerAnglesY": 0.0, "TravelPointID": 4,
                    "FootholdPos_x": 1.0, "FootholdPosRot": 90.0});
            }
            let scene = serde_json::json!({
                "m_kBornPoints": [{"isDefault": true,
                    "position": {"x": born.0, "y": born.1, "z": born.2}, "direction": 45.0}],
                "kNpcList": npcs
            });
            std::fs::write(
                root.join(format!("data/sceneeditor/{name}.json")),
                serde_json::to_vec(&scene).unwrap(),
            )
            .unwrap();
        }
        std::fs::write(
            root.join("data/sceneeditor/MapLinkData.json"),
            br#"{"Capra":{"20222":{}}}"#,
        )
        .unwrap();
        let db = Arc::new(Db::open(DbConfig::new(root.join("prontera.db"))).unwrap());
        let roles = Arc::new(RoleStore::new(db, 6));
        let data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
            root.join("data"),
        ))));
        assert!(data.map(10111).nav.is_some());
        assert!(data.map(20222).nav.is_some());
        assert_ne!(data.map(10111).born, data.map(20222).born);
        (root, roles, data)
    }

    pub(crate) async fn checkpoint_state(
        roles: Arc<RoleStore>,
        data: Arc<WorldData>,
    ) -> (LoopState, Arc<RecordingCheckpoints>) {
        let mut state = LoopState::new(
            WorldConfig {
                position_save_interval: Duration::from_millis(1),
                ..Default::default()
            },
            roles.clone(),
            data,
            Arc::new(WorldMetrics::default()),
            GateAuthRegistry::new(),
            Arc::new(parking_lot::Mutex::new(reconnect::RefusalLimiter::default())),
        );
        let writer = Arc::new(RecordingCheckpoints {
            inner: roles,
            failures: AtomicBool::new(false),
            persistent_failure: AtomicBool::new(false),
            writes: AtomicUsize::new(0),
            close_on_write: parking_lot::Mutex::new(None),
        });
        state.stores.checkpoints = writer.clone();
        let channel = test_channel().await;
        let stored = match state
            .roles
            .for_account("checkpoint")
            .await
            .unwrap()
            .into_iter()
            .next()
        {
            Some(role) => role,
            None => state
                .roles
                .create(NewRole {
                    account: "checkpoint",
                    area: 1,
                    name: "Hero",
                    sex: 1,
                    career: 1000,
                    hair: 7,
                    spawn: Spawn {
                        scene_entry: 10111,
                        x: 1.0,
                        y: 2.0,
                        z: 3.0,
                        face: 45.0,
                    },
                })
                .await
                .unwrap(),
        };
        let mut role = card_role();
        role.row.id = stored.id;
        role.checkpoint = Checkpoint {
            id: stored.id,
            revision: 0,
            scene: 10111,
            pos: [1.0, 2.0, 3.0],
            face: 45.0,
        };
        role.pos = role.checkpoint.pos;
        role.face = role.checkpoint.face;
        role.last_save = std::time::Instant::now() - Duration::from_secs(10);
        role.retry_after = None;
        state.sessions.insert(
            1,
            Session {
                id: 1,
                account: "checkpoint".into(),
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
                initial_ready: false,
                interrupted_casts: Vec::new(),
                unit_team_id: 0,
            },
        );
        let context = reconnect::ConnectionContext {
            connection_id: 1,
            generation: channel.id(),
        };
        let channel_id = channel.id();
        state.connections.insert(
            1,
            ConnectionBinding {
                context,
                role_session_id: 1,
                channel,
            },
        );
        state.role_owner.insert(stored.id, 1);
        state.live_channels.insert(channel_id);
        state.live_transports.insert(1);
        (state, writer)
    }

    async fn party_buff_state() -> (LoopState, Arc<WorldData>) {
        let (root, roles, _) = checkpoint_fixture();
        let _cleanup = TestRoot(root.clone());
        std::fs::create_dir_all(root.join("data/skills")).unwrap();
        std::fs::write(
            root.join("data/config/SkillConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "800001": {"_iID": 800001, "_iBasicType": 1, "_kScriptLogic": "Praefatio",
                           "_iScriptShow": 800001, "_iRelease": 1, "_iDistanceMax": 500,
                           "_kBuff1": [[9001, 10000, 5000]]},
                "800002": {"_iID": 800002, "_iBasicType": 1, "_kScriptLogic": "Praefatio",
                           "_iScriptShow": 800001, "_iRangeType": 2, "_kRange": [50000],
                           "_iTargetMax": 10, "_kBuff1": [[9001, 10000, 5000]]},
                "800003": {"_iID": 800003, "_iBasicType": 1, "_kScriptLogic": "Offertorium",
                           "_iScriptShow": 800001, "_iRelease": 1, "_iDistanceMax": 500,
                           "_bMovement": 1, "_iMode": 2, "_iCdModeGroup": -1, "_iCD": 5000,
                           "_iPubCD": [3000], "_iPubCDGroup": [800004],
                           "_kDescData": ["30", "20", "20", "5"], "_kBuff1": [[9002, 10000, 2000]]},
                "800004": {"_iID": 800004, "_iBasicType": 1, "_kScriptLogic": "Offertorium",
                           "_iScriptShow": 800001, "_iRelease": 1, "_iDistanceMax": 500,
                           "_kDescData": ["30", "20", "20"]},
                "800005": {"_iID": 800005, "_iBasicType": 1, "_iSkillID": 81000,
                           "_iMode": 0, "_iCdModeGroup": 1, "_iCD": 4000},
                "800006": {"_iID": 800006, "_iBasicType": 1, "_iSkillID": 81000,
                           "_iMode": 2, "_iCdModeGroup": 1, "_iCD": 4000},
                "800007": {"_iID": 800007, "_iBasicType": 1, "_kScriptLogic": "Praefatio",
                           "_iScriptShow": 800001, "_iRelease": 1, "_iDistanceMax": 500,
                           "_bMovement": 0, "_iActionTime": 1000,
                           "_kBuff1": [[9001, 10000, 5000]]}
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            root.join("data/config/BuffConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "9001": {"_iID": 9001, "_iBuffID": 9001, "_iTime": 5000,
                         "_kChangeAttri": [[101, 10]]},
                "9002": {"_iID": 9002, "_iBuffID": 9002, "_iTime": 2000}
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(root.join("data/config/AttributeConfig.json"), b"{}").unwrap();
        std::fs::write(
            root.join("data/skills/skill_800001.json"),
            br#"{"800001":{"m_kSelectInfo":[{"m_kSelectType":2,"m_kSelectSubType":2},{"m_kSelectType":2,"m_kSelectSubType":16}]}}"#,
        )
        .unwrap();
        let data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
            root.join("data"),
        ))));
        let (mut state, _) = checkpoint_state(roles, data.clone()).await;
        let first = state.sessions[&1].role.as_ref().unwrap().row.id;
        for session_id in [2u64, 3] {
            let id = session_id as i64;
            let channel = test_channel().await;
            let mut role = card_role();
            role.row.id = id;
            role.checkpoint.id = id;
            role.scene_generation = 1;
            state.rebuild_player_properties(1);
            let session = Session {
                id: session_id,
                account: format!("party-{id}"),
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
                initial_ready: false,
                interrupted_casts: Vec::new(),
                unit_team_id: 0,
            };
            state.sessions.insert(session_id, session);
            state.role_owner.insert(id, session_id);
            state.live_channels.insert(channel.id());
            state.live_transports.insert(session_id);
        }
        let mut party = ro3_db::PartyRow {
            team_id: 1,
            revision: 0,
            leader: first,
            min_battle_point: 0,
            description: String::new(),
            area: "1".into(),
            play_book_id: 0,
            created: 0,
            target_id: 0,
            members: vec![state.party_member(first).unwrap()],
        };
        party.members.push(state.party_member(2).unwrap());
        state.parties.apply(party::PartyChange {
            team_id: 1,
            before: None,
            after: Some(party),
        });
        for session in [1, 2, 3] {
            state.rebuild_player_properties(session);
            state.scenes.entry(10111).or_default().insert(session);
        }
        (state, data)
    }

    pub(crate) fn party_buff_swing(role: i64, skill: i32, area: bool) -> PendingSwing {
        PendingSwing {
            role,
            target: 2,
            skill,
            session_id: 1,
            at_ms: now_ms(),
            heal: false,
            buff: true,
            area,
            center: [0.0; 3],
            face: 0.0,
            started_ms: now_ms(),
            chant_ms: 0,
        }
    }

    async fn hymn_state() -> (LoopState, Arc<WorldData>) {
        let (mut state, data) = party_buff_state().await;
        for session_id in [1, 2, 3] {
            let role = state
                .sessions
                .get_mut(&session_id)
                .unwrap()
                .role
                .as_mut()
                .unwrap();
            role.hp = 100;
            set_or_add_property(&mut role.properties, attr::HP, 100);
            set_or_add_property(&mut role.properties, attr::MAX_HP, 1_000);
            set_or_add_property(&mut role.properties, attr::MATK, 100);
            role.pos = [0.0; 3];
        }
        state
            .sessions
            .get_mut(&2)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [10.0, 0.0, 0.0];
        (state, data)
    }

    fn start_test_hymn(state: &mut LoopState) -> ActiveHymn {
        let caster = state.sessions[&1].role.as_ref().unwrap().row.id;
        state.resolve_buff_swing(party_buff_swing(caster, 800003, false));
        for session_id in [1, 2, 3] {
            let role = state
                .sessions
                .get_mut(&session_id)
                .unwrap()
                .role
                .as_mut()
                .unwrap();
            role.hp = 100;
            set_or_add_property(&mut role.properties, attr::HP, 100);
            set_or_add_property(&mut role.properties, attr::MAX_HP, 1_000);
            set_or_add_property(&mut role.properties, attr::MATK, 100);
        }
        assert_eq!(state.scene_rt.hymns.len(), 1);
        state.scene_rt.hymns[0]
    }

    #[tokio::test]
    async fn hymn_ticks_reselect_party_around_caster_and_use_description_healing() {
        let (mut state, _) = hymn_state().await;
        let hymn = start_test_hymn(&mut state);
        let before = state.sessions[&2].role.as_ref().unwrap().hp;
        let buffs_before = state.sessions[&2].role.as_ref().unwrap().buffs.clone();
        state.tick_hymns(hymn.next_tick_ms - 1);
        assert_eq!(state.sessions[&2].role.as_ref().unwrap().hp, before);
        state.tick_hymns(hymn.next_tick_ms);
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().hp, 140);
        assert_eq!(state.sessions[&2].role.as_ref().unwrap().hp, 140);
        assert_eq!(state.sessions[&3].role.as_ref().unwrap().hp, 100);
        assert_eq!(
            state.scene_rt.hymns[0].next_tick_ms,
            hymn.next_tick_ms + 1_000
        );
        assert_eq!(
            state.sessions[&2].role.as_ref().unwrap().buffs,
            buffs_before
        );

        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [100.0, 0.0, 0.0];
        state
            .sessions
            .get_mut(&2)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .hp = 980;
        set_property(
            &mut state
                .sessions
                .get_mut(&2)
                .unwrap()
                .role
                .as_mut()
                .unwrap()
                .properties,
            attr::HP,
            980,
        );
        state.tick_hymns(hymn.next_tick_ms + 1_000);
        assert_eq!(state.sessions[&2].role.as_ref().unwrap().hp, 980);
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().hp, 180);
        state
            .sessions
            .get_mut(&2)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [100.0, 0.0, 0.0];
        state.tick_hymns(hymn.next_tick_ms + 2_000);
        assert_eq!(state.sessions[&2].role.as_ref().unwrap().hp, 1_000);
        state.tick_hymns(hymn.ends_ms + 1);
        assert!(state.scene_rt.hymns.is_empty());
        state.tick_hymns(hymn.ends_ms + 10_000);
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().hp, 220);
    }

    #[tokio::test]
    async fn hymn_rechecks_loading_death_scene_and_connected_ownership() {
        for invalidate in 0..7 {
            let (mut state, _) = hymn_state().await;
            let hymn = start_test_hymn(&mut state);
            let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
            match invalidate {
                0 => role.dead = true,
                1 => role.scene_loading = true,
                2 => role.scene_generation += 1,
                _ => {}
            }
            if invalidate >= 3 {
                let member = state.sessions.get_mut(&2).unwrap().role.as_mut().unwrap();
                match invalidate {
                    3 => {
                        state.role_owner.remove(&2);
                    }
                    4 => member.dead = true,
                    5 => member.scene_loading = true,
                    6 => member.scene = 20222,
                    _ => {}
                }
            }
            state.tick_hymns(hymn.next_tick_ms);
            if invalidate >= 3 {
                assert_eq!(state.sessions[&2].role.as_ref().unwrap().hp, 100);
                assert_eq!(state.sessions[&1].role.as_ref().unwrap().hp, 140);
            } else {
                assert!(state.scene_rt.hymns.is_empty());
            }
        }
    }

    #[tokio::test]
    async fn hymn_keeps_running_when_no_party_member_is_in_range() {
        let (mut state, _) = hymn_state().await;
        let caster = state.sessions[&1].role.as_ref().unwrap().row.id;
        let hymn = start_test_hymn(&mut state);
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [200.0, 0.0, 0.0];
        state.tick_hymns(hymn.next_tick_ms);
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().hp, 140);
        assert_eq!(state.sessions[&2].role.as_ref().unwrap().hp, 100);
        state.role_owner.remove(&caster);
        state.tick_hymns(hymn.next_tick_ms + 1_000);
        assert!(state.scene_rt.hymns.is_empty());
    }

    #[tokio::test]
    async fn hymn_membership_changes_apply_on_the_next_tick() {
        let (mut state, _) = hymn_state().await;
        let hymn = start_test_hymn(&mut state);
        let left = state.parties.leave(2).unwrap();
        state.parties.apply(left);
        state.tick_hymns(hymn.next_tick_ms);
        assert_eq!(state.sessions[&2].role.as_ref().unwrap().hp, 100);
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().hp, 140);
    }

    #[tokio::test]
    async fn hymn_survives_stable_owner_replacement_but_full_cleanup_stops_it() {
        let (mut state, _) = hymn_state().await;
        let caster = state.sessions[&1].role.as_ref().unwrap().row.id;
        let hymn = start_test_hymn(&mut state);
        let replacement = test_channel().await;
        let session_id = state.role_owner[&caster];
        state.sessions.get_mut(&session_id).unwrap().channel = replacement;
        state.tick_hymns(hymn.next_tick_ms);
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().hp, 140);
        state.final_cleanup(session_id).await.unwrap();
        assert!(state.scene_rt.hymns.is_empty());
        assert!(!state.role_owner.contains_key(&caster));
    }

    #[tokio::test]
    async fn hymn_cleanup_is_bounded_by_shutdown_deadline() {
        let (mut state, _) = hymn_state().await;
        let _hymn = start_test_hymn(&mut state);
        let (reply, _wait) = oneshot::channel();
        state.start_drain(Duration::from_millis(10), reply);
        tokio::time::sleep(Duration::from_millis(15)).await;
        assert!(state.drain_finished(std::time::Instant::now()).await);
        assert!(state.scene_rt.hymns.is_empty());
        assert!(state.sessions.is_empty());
        state.complete_drain();
    }

    #[tokio::test]
    async fn hymn_stops_on_death_travel_cancel_and_restart_has_one_loop() {
        let (mut state, _) = hymn_state().await;
        let caster = state.sessions[&1].role.as_ref().unwrap().row.id;
        let _hymn = start_test_hymn(&mut state);
        state.cancel_role_casts(1, caster, 10111);
        assert!(state.scene_rt.hymns.is_empty());
        let _hymn = start_test_hymn(&mut state);
        state.clear_player_death_buffs(1);
        assert!(state.scene_rt.hymns.is_empty());
        let _hymn = start_test_hymn(&mut state);
        let _ = start_test_hymn(&mut state);
        assert_eq!(state.scene_rt.hymns.len(), 1);
        state.scene_rt.hymns[0].scene_generation += 1;
        state.tick_hymns(state.scene_rt.hymns[0].next_tick_ms);
        assert!(state.scene_rt.hymns.is_empty());
    }

    #[tokio::test]
    async fn hymn_cast_requires_valid_description_and_never_starts_before_hit() {
        let (mut state, _) = hymn_state().await;
        let caster = state.sessions[&1].role.as_ref().unwrap().row.id;
        state.resolve_buff_swing(party_buff_swing(caster, 800004, false));
        assert!(state.scene_rt.hymns.is_empty());
        state.cast_skill(
            1,
            &CastSkillReq {
                skill_id: 800003,
                target_id: caster,
                ..Default::default()
            }
            .encode_to_vec(),
        );
        assert!(state.scene_rt.hymns.is_empty());
        assert_eq!(state.pending_swings.len(), 1);
        state.cancel_role_casts(1, caster, 10111);
        assert!(state.scene_rt.hymns.is_empty());
    }

    #[tokio::test]
    async fn party_buff_impacts_revalidate_membership_scene_and_offline_ownership() {
        let (mut state, _) = party_buff_state().await;
        let first = state.sessions[&1].role.as_ref().unwrap().row.id;
        let row = state
            .world_data
            .data()
            .row("SkillConfig", 800002)
            .unwrap()
            .clone();
        assert_eq!(
            (
                state.parties.team_id_of(first),
                state.parties.team_id_of(2),
                state.parties.team_id_of(3)
            ),
            (1, 1, 0)
        );
        assert_eq!(row["_kScriptLogic"], "Praefatio", "{row}");
        assert!(state.skill_buff_recipient(&row, first, 2));
        assert!(!state.skill_buff_recipient(&row, first, 3));
        state
            .sessions
            .get_mut(&2)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .dead = true;
        assert!(!state.skill_buff_recipient(&row, first, 2));
        state
            .sessions
            .get_mut(&2)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .dead = false;
        state
            .sessions
            .get_mut(&2)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .scene_loading = true;
        assert!(!state.skill_buff_recipient(&row, first, 2));
        state
            .sessions
            .get_mut(&2)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .scene_loading = false;
        let base_max_hp = property_value(
            &state.sessions[&1].role.as_ref().unwrap().properties,
            attr::MAX_HP,
        );
        state.resolve_buff_swing(party_buff_swing(first, 800002, true));
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().buffs.len(), 1);
        assert_eq!(state.sessions[&2].role.as_ref().unwrap().buffs.len(), 1);
        assert!(state.sessions[&3].role.as_ref().unwrap().buffs.is_empty());
        assert!(
            property_value(
                &state.sessions[&1].role.as_ref().unwrap().properties,
                attr::MAX_HP,
            ) > base_max_hp
        );
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .buffs[0]
            .expire_ms = 0;
        state.tick_buffs();
        assert!(state.sessions[&1].role.as_ref().unwrap().buffs.is_empty());
        assert_eq!(
            property_value(
                &state.sessions[&1].role.as_ref().unwrap().properties,
                attr::MAX_HP,
            ),
            base_max_hp
        );

        let before = state.parties.team_of(2).unwrap().clone();
        state.parties.apply(party::PartyChange {
            team_id: 1,
            before: Some(before.clone()),
            after: None,
        });
        state.resolve_buff_swing(party_buff_swing(first, 800002, true));
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().buffs.len(), 1);
        assert_eq!(state.sessions[&2].role.as_ref().unwrap().buffs.len(), 1);
        assert_eq!(
            (state.parties.team_id_of(first), state.parties.team_id_of(2)),
            (0, 0)
        );
        assert!(!state.skill_buff_recipient(&row, first, 2));

        state.parties.apply(party::PartyChange {
            team_id: 1,
            before: None,
            after: Some(before),
        });
        state
            .sessions
            .get_mut(&2)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .scene = 20222;
        state.resolve_buff_swing(party_buff_swing(first, 800002, true));
        assert_eq!(state.sessions[&2].role.as_ref().unwrap().buffs.len(), 1);
        state
            .sessions
            .get_mut(&2)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .scene = 10111;
        state
            .sessions
            .get_mut(&2)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .buffs
            .clear();
        state.role_owner.remove(&2);
        state.resolve_buff_swing(party_buff_swing(first, 800001, false));
        assert!(state.sessions[&2].role.as_ref().unwrap().buffs.is_empty());
    }

    #[tokio::test]
    async fn party_buff_locked_cast_refuses_non_party_target_without_a_swing() {
        let (mut state, _) = party_buff_state().await;
        state.cast_skill(
            1,
            &CastSkillReq {
                skill_id: 800001,
                target_id: 3,
                ..Default::default()
            }
            .encode_to_vec(),
        );
        assert!(state.pending_swings.is_empty());
    }

    #[tokio::test]
    async fn successful_cast_immediately_publishes_skill_cooldown() {
        let (mut state, _) = hymn_state().await;
        let caster = state.sessions[&1].role.as_ref().unwrap().row.id;
        let (tx, mut rx) = tokio::sync::mpsc::channel(32);
        state.sessions.get_mut(&1).unwrap().channel = ChannelHandle::test_channel(tx);
        state.cast_skill(
            1,
            &CastSkillReq {
                skill_id: 800003,
                target_id: caster,
                ..Default::default()
            }
            .encode_to_vec(),
        );
        let (msg_id, payload) = test_game_frame(rx.recv().await.unwrap());
        assert_eq!(msg_id, msg_id::USE_SKILL);
        assert_eq!(CastSkillRsp::decode(payload.as_slice()).unwrap().result, 0);
        let (msg_id, payload) = test_game_frame(rx.recv().await.unwrap());
        assert_eq!(msg_id, msg_id::SKILL_CD_NOTIFY);
        let notice = SkillCdNotify::decode(payload.as_slice()).unwrap();
        assert_eq!(notice.uuid, caster);
        assert!(notice.infos.iter().any(|info| {
            info.skill_id == 800003
                && info.skill_mode == 2
                && info.cd_end_timestamp_ms > info.cd_start_timestamp_ms
        }));
        assert!(notice.infos.iter().any(|info| info.skill_id == 800004));
        while rx.try_recv().is_ok() {}
        state.cast_skill(
            1,
            &CastSkillReq {
                skill_id: 800003,
                target_id: caster,
                ..Default::default()
            }
            .encode_to_vec(),
        );
        let (msg_id, payload) = test_game_frame(rx.recv().await.unwrap());
        assert_eq!(msg_id, msg_id::USE_SKILL);
        assert_eq!(
            CastSkillRsp::decode(payload.as_slice()).unwrap().result,
            3012
        );
    }

    #[test]
    fn skill_cooldown_notice_covers_modes_public_groups_and_longest_end() {
        let root = std::env::temp_dir().join(format!("ro3-skill-cd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config/SkillConfig.json"),
            br#"{"800003":{"_iID":800003,"_iSkillID":800003,"_iMode":2,"_iCdModeGroup":-1,"_iCD":5000,"_iPubCD":[3000],"_iPubCDGroup":[800004]},"800004":{"_iID":800004,"_iSkillID":800004,"_iMode":0},"800005":{"_iID":800005,"_iSkillID":81000,"_iMode":0,"_iCdModeGroup":1,"_iCD":4000},"800006":{"_iID":800006,"_iSkillID":81000,"_iMode":2,"_iCdModeGroup":1,"_iCD":4000}}"#,
        )
        .unwrap();
        let data = ro3_data::GameData::load(&root);
        let mut role = card_role();
        set_or_add_property(&mut role.properties, attr::PER_CD, 1000);
        set_or_add_property(&mut role.properties, attr::PER_PUB_CD, 2000);
        let now = 10_000;
        let row = data.row("SkillConfig", 800003).unwrap();
        let notice =
            LoopState::start_skill_cooldown(&mut role, &data, row, Some(2), now, 0).unwrap();
        assert!(notice.infos.contains(&SkillCdInfo {
            skill_id: 800003,
            skill_mode: 2,
            cd_start_timestamp_ms: now as i64,
            cd_end_timestamp_ms: (now + 4500) as i64,
        }));
        assert!(notice.infos.contains(&SkillCdInfo {
            skill_id: 800004,
            skill_mode: 0,
            cd_start_timestamp_ms: now as i64,
            cd_end_timestamp_ms: (now + 2400) as i64,
        }));
        role.skill_mode_cds.insert((800003, 2), now + 9000);
        let longest =
            LoopState::start_skill_cooldown(&mut role, &data, row, Some(2), now, 0).unwrap();
        assert_eq!(longest.infos[0].cd_end_timestamp_ms, (now + 9000) as i64);

        role.skill_mode_cds.clear();
        role.skill_cds.clear();
        let row = data.row("SkillConfig", 800005).unwrap();
        let shared = LoopState::start_skill_cooldown(&mut role, &data, row, None, now, 0).unwrap();
        assert_eq!(role.skill_mode_cds[&(81000, 0)], now + 3600);
        assert_eq!(role.skill_mode_cds[&(81000, 2)], now + 3600);
        assert!(
            shared.infos.iter().any(|info| info.skill_mode == 0),
            "{shared:?}"
        );
        assert!(
            shared.infos.iter().any(|info| info.skill_mode == 2),
            "{shared:?}"
        );
    }

    #[tokio::test]
    async fn lock_cast_blocks_walking_until_hit_or_cancel() {
        let (mut state, _) = hymn_state().await;
        let caster = state.sessions[&1].role.as_ref().unwrap().row.id;
        let (tx, _rx) = tokio::sync::mpsc::channel(64);
        state.sessions.get_mut(&1).unwrap().channel = ChannelHandle::test_channel(tx);
        state.cast_skill(
            1,
            &CastSkillReq {
                skill_id: 800007,
                target_id: caster,
                ..Default::default()
            }
            .encode_to_vec(),
        );
        assert!(state.sessions[&1].role.as_ref().unwrap().walk_hold_until_ms > now_ms());
        assert!(
            state.sessions[&1]
                .role
                .as_ref()
                .unwrap()
                .control
                .forbid_move
        );
        let before = state.sessions[&1].role.as_ref().unwrap().pos;
        state.walk(
            1,
            &WalkReq {
                pos: Some(Vec3 {
                    x: before[0] + 1.0,
                    y: before[1],
                    z: before[2],
                }),
                ..Default::default()
            }
            .encode_to_vec(),
        );
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().pos, before);
        let swing = state.pending_swings.pop().unwrap();
        state.resolve_player_swing(swing, now_ms()).await;
        assert_eq!(
            state.sessions[&1].role.as_ref().unwrap().walk_hold_until_ms,
            0
        );
        assert!(
            !state.sessions[&1]
                .role
                .as_ref()
                .unwrap()
                .control
                .forbid_move
        );

        // The test clock may be inside the first cast's cooldown; clear only that cooldown.
        {
            let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
            role.skill_cds.clear();
            role.skill_mode_cds.clear();
        }
        state.cast_skill(
            1,
            &CastSkillReq {
                skill_id: 800007,
                target_id: caster,
                ..Default::default()
            }
            .encode_to_vec(),
        );
        assert!(state.sessions[&1].role.as_ref().unwrap().walk_hold_until_ms > now_ms());
        state.cancel_role_casts(1, caster, 10111);
        assert_eq!(
            state.sessions[&1].role.as_ref().unwrap().walk_hold_until_ms,
            0
        );
        assert!(
            !state.sessions[&1]
                .role
                .as_ref()
                .unwrap()
                .control
                .forbid_move
        );
    }

    #[tokio::test]
    async fn lock_cast_walk_hold_expires_on_the_tick() {
        let (mut state, _) = hymn_state().await;
        let caster = state.sessions[&1].role.as_ref().unwrap().row.id;
        let (tx, _rx) = tokio::sync::mpsc::channel(64);
        state.sessions.get_mut(&1).unwrap().channel = ChannelHandle::test_channel(tx);
        state.cast_skill(
            1,
            &CastSkillReq {
                skill_id: 800007,
                target_id: caster,
                ..Default::default()
            }
            .encode_to_vec(),
        );
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .walk_hold_until_ms = now_ms() - 1;
        state.tick_buffs();
        assert_eq!(
            state.sessions[&1].role.as_ref().unwrap().walk_hold_until_ms,
            0
        );
        assert!(
            !state.sessions[&1]
                .role
                .as_ref()
                .unwrap()
                .control
                .forbid_move
        );
    }

    #[test]
    fn only_lock_casts_hold_the_caster() {
        let (_root, _, data) = checkpoint_fixture();
        let data = data.data();
        let base = serde_json::json!({"_bMovement": 0, "_iScriptShow": 0});
        assert_eq!(
            LoopState::cast_walk_hold_ms(data, &base, 0, 1000),
            Some(1000)
        );
        let normal = serde_json::json!({"_bMovement": 0, "_iIsNormalAtk": 1, "_iScriptShow": 0});
        assert_eq!(LoopState::cast_walk_hold_ms(data, &normal, 0, 1000), None);
        let tagged = serde_json::json!({"_bMovement": 0, "_kSkilltag": [100], "_iScriptShow": 0});
        assert_eq!(LoopState::cast_walk_hold_ms(data, &tagged, 0, 1000), None);
        let walkable = serde_json::json!({
            "_bMovement": 0, "_iChantMoveEffect": 1, "_iScriptShow": 0
        });
        assert_eq!(
            LoopState::cast_walk_hold_ms(data, &walkable, 500, 1000),
            None
        );
    }

    #[test]
    fn skill_cover_buffs_replace_guid_while_other_refreshes_keep_it() {
        let root = std::env::temp_dir().join(format!("ro3-cover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config/BuffConfig.json"),
            br#"{"9001":{"_iID":9001,"_iBuffID":9001,"_iTime":5000,"_iStackType":4},"9002":{"_iID":9002,"_iBuffID":9002,"_iTime":5000,"_iStackType":5}}"#,
        )
        .unwrap();
        let data = ro3_data::GameData::load(&root);
        let mut buffs = Vec::new();
        let mut serial = 0;
        let placement = |config_id| BuffPlacement {
            config_id,
            duration_ms: 5000,
            source_id: 1,
            shield_per_pile: 0,
            periodic_source: None,
        };
        let first = add_skill_buff(&mut buffs, &data, placement(9001), &mut serial, 1_000)
            .added
            .unwrap();
        let cover = add_skill_buff(&mut buffs, &data, placement(9001), &mut serial, 2_000);
        let renewed = cover.added.unwrap();
        assert_eq!(cover.removed, vec![first.guid]);
        assert_ne!(renewed.guid, first.guid);
        assert_eq!(renewed.pile, 1);
        assert_eq!(renewed.expire_ms, 7_000);
        let reset = add_skill_buff(&mut buffs, &data, placement(9002), &mut serial, 3_000)
            .added
            .unwrap();
        let reset_again = add_skill_buff(&mut buffs, &data, placement(9002), &mut serial, 4_000)
            .added
            .unwrap();
        assert_eq!(reset.guid, reset_again.guid);
        let ordinary = add_buff(&mut buffs, &data, placement(9002), &mut serial, 4_500)
            .added
            .unwrap();
        assert_eq!(ordinary.guid, reset.guid);
    }

    fn shutdown_loop(state: LoopState) -> (WorldHandle, Arc<AtomicU64>) {
        let limiter = state.limiter.clone();
        let (tx, rx) = mpsc::channel(64);
        let online = Arc::new(AtomicU64::new(1));
        let loop_online = online.clone();
        std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(run_loop(rx, state, loop_online, limiter));
        });
        (
            WorldHandle {
                tx,
                online: online.clone(),
                next_session: Arc::new(AtomicU64::new(10)),
                metrics: Arc::new(WorldMetrics::default()),
                message_metrics: None,
            },
            online,
        )
    }

    #[tokio::test]
    async fn shutdown_drains_live_session_then_saves_final_position() {
        let (root, roles, data) = checkpoint_fixture();
        let _cleanup = TestRoot(root.clone());
        let (mut state, writer) = checkpoint_state(roles.clone(), data).await;
        let context = state.connections[&1].context;
        let channel = state.sessions[&1].channel.clone();
        let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
        let role_id = role.row.id;
        role.pos = [91.0, 92.0, 93.0];
        role.checkpoint.pos = role.pos;
        let (world, online) = shutdown_loop(state);
        let drain = tokio::spawn({
            let world = world.clone();
            async move {
                world
                    .shutdown_with_drain(Duration::from_secs(2))
                    .await
                    .unwrap()
            }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(world.online().await, 1);
        world.disconnect_now(context);
        tokio::time::timeout(Duration::from_secs(2), drain)
            .await
            .unwrap()
            .unwrap();
        assert!(!channel.is_open());
        assert_eq!(online.load(Ordering::Relaxed), 0);
        assert_eq!(writer.writes.load(Ordering::Relaxed), 1);
        let saved = roles.get(role_id).await.unwrap().unwrap();
        assert_eq!((saved.pos_x, saved.pos_y, saved.pos_z), (91.0, 92.0, 93.0));
    }

    #[tokio::test]
    async fn shutdown_deadline_force_closes_and_repeated_calls_are_idempotent() {
        let (root, roles, data) = checkpoint_fixture();
        let _cleanup = TestRoot(root.clone());
        let (mut state, writer) = checkpoint_state(roles.clone(), data).await;
        let channel = state.sessions[&1].channel.clone();
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .checkpoint
            .pos = [7.0, 8.0, 9.0];
        let (world, _) = shutdown_loop(state);
        let first = tokio::spawn({
            let world = world.clone();
            async move {
                world
                    .shutdown_with_drain(Duration::from_millis(100))
                    .await
                    .unwrap()
            }
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        let second = tokio::spawn({
            let world = world.clone();
            async move {
                world
                    .shutdown_with_drain(Duration::from_secs(10))
                    .await
                    .unwrap()
            }
        });
        tokio::time::timeout(Duration::from_secs(2), async {
            first.await.unwrap();
            second.await.unwrap();
        })
        .await
        .unwrap();
        assert!(!channel.is_open());
        assert_eq!(writer.writes.load(Ordering::Relaxed), 1);
        world
            .shutdown_with_drain(Duration::from_secs(1))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn shutdown_reports_failed_final_checkpoint_instead_of_success() {
        let (root, roles, data) = checkpoint_fixture();
        let _cleanup = TestRoot(root.clone());
        let (state, writer) = checkpoint_state(roles, data).await;
        writer.persistent_failure.store(true, Ordering::Relaxed);
        let (world, _) = shutdown_loop(state);
        let error = tokio::time::timeout(
            Duration::from_secs(2),
            world.shutdown_with_drain(Duration::from_millis(10)),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert!(error.contains("unpersisted"));
    }

    #[test]
    fn repeated_drain_keeps_the_first_deadline() {
        let mut state = LoopState::new(
            WorldConfig::default(),
            Arc::new(RoleStore::new(
                Arc::new(Db::open(DbConfig::new(":memory:")).unwrap()),
                6,
            )),
            Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
                std::env::temp_dir(),
            )))),
            Arc::new(WorldMetrics::default()),
            GateAuthRegistry::new(),
            Arc::new(parking_lot::Mutex::new(reconnect::RefusalLimiter::default())),
        );
        let (first, _) = oneshot::channel();
        let (second, _) = oneshot::channel();
        state.start_drain(Duration::from_millis(10), first);
        let deadline = state.lifecycle.drain.deadline;
        state.start_drain(Duration::from_secs(10), second);
        assert_eq!(state.lifecycle.drain.deadline, deadline);
        assert_eq!(state.lifecycle.drain.replies.len(), 2);
    }

    #[test]
    fn checkpoint_fixture_roots_are_unique_across_parallel_calls() {
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..64)
                .map(|_| scope.spawn(checkpoint_fixture_root))
                .collect();
            let roots: Vec<_> = handles
                .into_iter()
                .map(|handle| handle.join().unwrap())
                .collect();
            let _cleanup: Vec<_> = roots.iter().cloned().map(TestRoot).collect();
            let roots: std::collections::HashSet<_> = roots.into_iter().collect();
            assert_eq!(roots.len(), 64);
        });
    }

    pub(crate) struct TestRoot(pub(crate) std::path::PathBuf);

    impl Drop for TestRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn checkpoint_retries_without_movement_and_rejects_stale_captures() {
        let (_root, roles, data) = checkpoint_fixture();
        let (mut state, writer) = checkpoint_state(roles, data).await;
        let clock = Arc::new(crate::clock::ManualClock::from_system());
        state.clock = clock.clone();
        let interval = Duration::from_millis(20);
        state.config.position_save_interval = interval;
        let now = state.now_instant();
        let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
        let role_id = role.row.id;
        role.last_save = now - Duration::from_secs(10);
        role.pos = [7.0, 8.0, 9.0];
        role.face = 123.0;
        mark_checkpoint_dirty(role);
        writer.failures.store(true, Ordering::Relaxed);
        state.tick().await;
        assert!(state.sessions[&1].role.as_ref().unwrap().dirty);
        assert_eq!(writer.writes.load(Ordering::Relaxed), 1);
        state.tick().await;
        assert_eq!(writer.writes.load(Ordering::Relaxed), 1);
        clock.advance(interval);
        let saved = state.roles.get(role_id).await.unwrap().unwrap();
        assert_eq!(
            (
                saved.scene_entry,
                saved.pos_x,
                saved.pos_y,
                saved.pos_z,
                saved.face
            ),
            (10111, 1.0, 2.0, 3.0, 45.0)
        );
        state.tick().await;
        assert!(!state.sessions[&1].role.as_ref().unwrap().dirty);
        assert_eq!(writer.writes.load(Ordering::Relaxed), 2);
        let saved = state.roles.get(role_id).await.unwrap().unwrap();
        assert_eq!(
            (
                saved.scene_entry,
                saved.pos_x,
                saved.pos_y,
                saved.pos_z,
                saved.face
            ),
            (10111, 7.0, 8.0, 9.0, 123.0)
        );

        let captured = state.sessions[&1].role.as_ref().unwrap().checkpoint;
        let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
        role.pos = [10.0, 11.0, 12.0];
        role.face = 234.0;
        mark_checkpoint_dirty(role);
        let writes = writer.writes.load(Ordering::Relaxed);
        state.save_checkpoint(captured).await.unwrap();
        assert_eq!(writer.writes.load(Ordering::Relaxed), writes);
        assert!(state.sessions[&1].role.as_ref().unwrap().dirty);
        let now = state.now_instant();
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .last_save = now - Duration::from_secs(10);
        state.tick().await;
        let saved = state.roles.get(role_id).await.unwrap().unwrap();
        assert_eq!(
            (saved.pos_x, saved.pos_y, saved.pos_z, saved.face),
            (10.0, 11.0, 12.0, 234.0)
        );
    }

    #[tokio::test]
    async fn failed_periodic_checkpoint_retries_at_interval_without_blocking_ticks() {
        let (_root, roles, data) = checkpoint_fixture();
        let (mut state, writer) = checkpoint_state(roles, data).await;
        let clock = Arc::new(crate::clock::ManualClock::from_system());
        state.clock = clock.clone();
        let interval = Duration::from_millis(20);
        state.config.position_save_interval = interval;
        let now = state.now_instant();
        let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
        let role_id = role.row.id;
        role.last_save = now - Duration::from_secs(10);
        role.pos = [7.0, 8.0, 9.0];
        mark_checkpoint_dirty(role);
        writer.persistent_failure.store(true, Ordering::Relaxed);

        state.tick().await;
        assert_eq!(writer.writes.load(Ordering::Relaxed), 1);
        let last_save = state.sessions[&1].role.as_ref().unwrap().last_save;
        for _ in 0..3 {
            clock.advance(interval);
            tokio::time::timeout(Duration::from_millis(100), state.tick())
                .await
                .expect("checkpoint failure must not stall the game tick");
        }
        assert_eq!(writer.writes.load(Ordering::Relaxed), 4);
        let role = state.sessions[&1].role.as_ref().unwrap();
        assert!(role.dirty);
        assert_eq!(role.last_save, last_save);

        writer.persistent_failure.store(false, Ordering::Relaxed);
        clock.advance(interval);
        state.tick().await;
        assert_eq!(writer.writes.load(Ordering::Relaxed), 5);
        let role = state.sessions[&1].role.as_ref().unwrap();
        assert!(!role.dirty);
        assert!(role.last_save > last_save);
        let saved = state.roles.get(role_id).await.unwrap().unwrap();
        assert_eq!((saved.pos_x, saved.pos_y, saved.pos_z), (7.0, 8.0, 9.0));
    }

    async fn assert_final_checkpoint_survives_removal(removal: &str) {
        let (_root, roles, data) = checkpoint_fixture();
        let (mut state, writer) = checkpoint_state(roles.clone(), data).await;
        let clock = Arc::new(crate::clock::ManualClock::from_system());
        state.clock = clock.clone();
        let interval = Duration::from_millis(20);
        state.config.position_save_interval = interval;
        let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
        let role_id = role.row.id;
        role.pos = [7.0, 8.0, 9.0];
        role.face = 123.0;
        mark_checkpoint_dirty(role);
        let expected = role.checkpoint;
        writer.persistent_failure.store(true, Ordering::Relaxed);
        match removal {
            "disconnect" => state.disconnect(state.connections[&1].context).await,
            "leave" => state.detach_role(1).await.unwrap(),
            "displacement" => {
                let channel = test_channel().await;
                state
                    .attach(SessionInit {
                        id: 2,
                        account: "checkpoint".into(),
                        channel,
                    })
                    .await
                    .unwrap();
            }
            _ => unreachable!(),
        }
        assert_eq!(writer.writes.load(Ordering::Relaxed), 1);
        assert!(state.pending_final_checkpoints.contains_key(&role_id));
        assert!(!state.role_owner.contains_key(&role_id));
        assert_eq!(
            state.pending_final_checkpoints[&role_id].checkpoint,
            expected
        );
        if removal == "disconnect" || removal == "displacement" {
            assert!(!state.sessions.contains_key(&1));
        } else {
            assert!(state.sessions[&1].role.is_none());
        }
        let stale = roles.get(role_id).await.unwrap().unwrap();
        assert_eq!((stale.pos_x, stale.pos_y, stale.pos_z), (1.0, 2.0, 3.0));

        if removal == "disconnect" {
            let channel = test_channel().await;
            state
                .attach(SessionInit {
                    id: 2,
                    account: "checkpoint".into(),
                    channel,
                })
                .await
                .unwrap();
        }
        let select_session = if removal == "leave" { 1 } else { 2 };
        let request = AccountLoginSelectRoleReq {
            id: role_id,
            ..Default::default()
        }
        .encode_to_vec();
        state.select_role(select_session, &request).await.unwrap();
        assert!(state.sessions[&select_session].role.is_none());
        assert!(state.pending_final_checkpoints.contains_key(&role_id));
        assert_eq!(state.metrics.role_selects.load(Ordering::Relaxed), 0);

        let writes = writer.writes.load(Ordering::Relaxed);
        state.tick().await;
        assert_eq!(writer.writes.load(Ordering::Relaxed), writes);
        assert!(state.pending_final_checkpoints.contains_key(&role_id));
        clock.advance(interval);
        state.tick().await;
        assert_eq!(writer.writes.load(Ordering::Relaxed), writes + 1);
        assert!(state.pending_final_checkpoints.contains_key(&role_id));
        state.tick().await;
        assert_eq!(writer.writes.load(Ordering::Relaxed), writes + 1);
        writer.persistent_failure.store(false, Ordering::Relaxed);
        clock.advance(interval);
        state.tick().await;
        assert!(!state.pending_final_checkpoints.contains_key(&role_id));
        assert_eq!(writer.writes.load(Ordering::Relaxed), writes + 2);
        let saved = roles.get(role_id).await.unwrap().unwrap();
        assert_eq!(
            (
                saved.scene_entry,
                saved.pos_x,
                saved.pos_y,
                saved.pos_z,
                saved.face
            ),
            (10111, 7.0, 8.0, 9.0, 123.0)
        );
        state.select_role(select_session, &request).await.unwrap();
        let selected = state.sessions[&select_session].role.as_ref().unwrap();
        assert_eq!(
            (
                selected.checkpoint.scene,
                selected.checkpoint.pos,
                selected.checkpoint.face
            ),
            (expected.scene, expected.pos, expected.face)
        );
        assert_eq!(state.role_owner.get(&role_id), Some(&select_session));
    }

    #[tokio::test]
    async fn attach_rechecks_channel_after_displacement_cleanup() {
        let (_root, roles, data) = checkpoint_fixture();
        let (mut state, writer) = checkpoint_state(roles, data).await;
        let old_session = state.sessions[&1].role.as_ref().unwrap().row.id;
        mark_checkpoint_dirty(state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap());
        let fresh = test_channel().await;
        writer.persistent_failure.store(true, Ordering::Relaxed);
        writer.close_on_write.lock().replace(fresh.clone());

        let result = state
            .attach(SessionInit {
                id: 2,
                account: "checkpoint".into(),
                channel: fresh,
            })
            .await;
        assert!(result.unwrap_err().contains("channel is closed"));
        assert!(!state.sessions.contains_key(&2));
        assert!(!state.connections.contains_key(&2));
        assert!(!state.live_transports.contains(&2));
        assert!(!state.sessions.contains_key(&1));
        assert!(!state.role_owner.contains_key(&old_session));
        assert!(state.pending_final_checkpoints.contains_key(&old_session));
    }

    #[tokio::test]
    async fn disconnect_final_checkpoint_retries_and_blocks_stale_reselection() {
        assert_final_checkpoint_survives_removal("disconnect").await;
    }

    #[tokio::test]
    async fn role_leave_final_checkpoint_retries_and_blocks_stale_reselection() {
        assert_final_checkpoint_survives_removal("leave").await;
    }

    #[tokio::test]
    async fn displacement_final_checkpoint_retries_and_blocks_stale_reselection() {
        assert_final_checkpoint_survives_removal("displacement").await;
    }

    #[test]
    fn pending_final_checkpoints_are_bounded_without_evicting_authoritative_tuples() {
        let (_root, roles, data) = checkpoint_fixture();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (mut state, writer) = runtime.block_on(checkpoint_state(roles, data));
        for id in 2..=MAX_PENDING_FINAL_CHECKPOINTS + 1 {
            assert!(state.reserve_final_checkpoint(Checkpoint {
                id: id as i64,
                revision: 0,
                scene: 10111,
                pos: [1.0, 2.0, 3.0],
                face: 45.0,
            }));
        }
        let overflow = Checkpoint {
            id: MAX_PENDING_FINAL_CHECKPOINTS as i64 + 2,
            revision: 0,
            scene: 10111,
            pos: [4.0, 5.0, 6.0],
            face: 45.0,
        };
        assert!(!state.reserve_final_checkpoint(overflow));
        assert_eq!(
            state.pending_final_checkpoints.len(),
            MAX_PENDING_FINAL_CHECKPOINTS
        );
        assert!(state.reserve_final_checkpoint(state.pending_final_checkpoints[&2].checkpoint));
        assert_eq!(
            state.pending_final_checkpoints.len(),
            MAX_PENDING_FINAL_CHECKPOINTS
        );
        assert!(!state.pending_final_checkpoints.contains_key(&overflow.id));
        state.role_owner.insert(1, 1);
        runtime.block_on(state.disconnect(state.connections[&1].context));
        assert!(state.sessions[&1].role.is_some());
        assert_eq!(state.role_owner.get(&1), Some(&1));
        assert!(state.connections.contains_key(&1));
        assert!(state.lifecycle.pending_session_cleanups.contains(&1));
        assert!(runtime.block_on(state.detach_role(1)).is_err());
        assert!(state.sessions[&1].role.is_some());
        assert!(state.lifecycle.pending_role_cleanups.contains(&1));
        assert_eq!(
            state.pending_final_checkpoints.len(),
            MAX_PENDING_FINAL_CHECKPOINTS
        );

        // Free one slot through the normal durable path; the tick must retry both
        // queued cleanups without another client command.
        let releasable = state.pending_final_checkpoints[&2].checkpoint;
        runtime.block_on(state.save_final_checkpoint(releasable));
        assert_eq!(
            state.pending_final_checkpoints.len(),
            MAX_PENDING_FINAL_CHECKPOINTS - 1
        );
        runtime.block_on(state.tick());
        assert!(!state.sessions.contains_key(&1));
        assert!(!state.connections.contains_key(&1));
        assert!(state.lifecycle.pending_session_cleanups.is_empty());
        assert!(state.lifecycle.pending_role_cleanups.is_empty());
        assert!(state.pending_final_checkpoints.len() <= MAX_PENDING_FINAL_CHECKPOINTS);
        assert!(writer.writes.load(Ordering::Relaxed) >= 2);
    }

    #[tokio::test]
    async fn select_role_capacity_failure_aborts_without_orphaning_current_role() {
        let (_root, roles, data) = checkpoint_fixture();
        let (mut state, _writer) = checkpoint_state(roles.clone(), data).await;
        let current = state.sessions[&1].role.as_ref().unwrap().row.id;
        let target = roles
            .create(NewRole {
                account: "checkpoint",
                area: 1,
                name: "Other",
                sex: 1,
                career: 1000,
                hair: 7,
                spawn: Spawn {
                    scene_entry: 10111,
                    x: 1.0,
                    y: 2.0,
                    z: 3.0,
                    face: 45.0,
                },
            })
            .await
            .unwrap();
        let mut id = 2i64;
        while state.pending_final_checkpoints.len() < MAX_PENDING_FINAL_CHECKPOINTS {
            if id != target.id && id != current {
                assert!(state.reserve_final_checkpoint(Checkpoint {
                    id,
                    revision: 0,
                    scene: 10111,
                    pos: [1.0, 2.0, 3.0],
                    face: 45.0,
                }));
            }
            id += 1;
        }
        {
            let session = state.sessions.get_mut(&1).unwrap();
            session.self_pending = true;
            session.interrupted_casts.push(99);
            session
                .deferred
                .get_mut()
                .push(msg_id::GET_REWARD, vec![1, 2, 3]);
        }
        let request = AccountLoginSelectRoleReq {
            id: target.id,
            ..Default::default()
        };
        assert!(state
            .select_role(1, &request.encode_to_vec())
            .await
            .is_err());
        let session = &state.sessions[&1];
        assert_eq!(session.role.as_ref().unwrap().row.id, current);
        assert_eq!(session.stage, Stage::InWorld);
        assert!(session.self_pending);
        assert_eq!(session.interrupted_casts, vec![99]);
        assert_eq!(session.deferred.borrow().packets.len(), 1);
        assert_eq!(state.role_owner.get(&current), Some(&1));
        assert!(!state.role_owner.contains_key(&target.id));
    }

    #[tokio::test]
    async fn false_ready_capacity_failure_is_idempotent_and_retryable() {
        let (_root, roles, data) = checkpoint_fixture();
        let (mut state, writer) = checkpoint_state(roles, data).await;
        for id in 2..=MAX_PENDING_FINAL_CHECKPOINTS + 1 {
            assert!(state.reserve_final_checkpoint(Checkpoint {
                id: id as i64,
                revision: 0,
                scene: 10111,
                pos: [1.0, 2.0, 3.0],
                face: 45.0,
            }));
        }
        state.reconnect.issue(reconnect::ReconnectTicket::new(
            1,
            "entity-1".into(),
            1,
            [7; 16],
        ));
        let context = state.connections[&1].context;
        state.client_ready(context, [false, true, true]).await;
        state.client_ready(context, [false, true, true]).await;
        assert!(state.sessions.contains_key(&1));
        assert!(state.connections.contains_key(&1));
        assert!(state.live_transports.contains(&1));
        assert!(state.reconnect.by_session(1).is_some());
        assert!(state.sessions[&1].channel.is_open());
        assert!(state.lifecycle.pending_session_cleanups.contains(&1));

        let releasable = state.pending_final_checkpoints[&2].checkpoint;
        state.save_final_checkpoint(releasable).await;
        state.tick().await;
        assert!(!state.sessions.contains_key(&1));
        assert!(!state.connections.contains_key(&1));
        assert!(state.reconnect.by_session(1).is_none());
        assert!(writer.writes.load(Ordering::Relaxed) >= 2);
    }

    #[tokio::test]
    async fn grace_expiry_capacity_failure_keeps_session_retryable() {
        let (_root, roles, data) = checkpoint_fixture();
        let (mut state, _writer) = checkpoint_state(roles, data).await;
        state.config.reconnect_grace_seconds = 60;
        {
            let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
            role.row.scene_entry = role.scene;
            let scene = role.scene;
            state.scenes.entry(scene).or_default().insert(1);
        }
        let mut ticket = reconnect::ReconnectTicket::new(1, "entity-1".into(), 1, [7; 16]);
        ticket.client_ready = true;
        state.reconnect.issue(ticket);
        state.disconnect(state.connections[&1].context).await;
        assert!(state
            .reconnect
            .by_session(1)
            .is_some_and(|ticket| ticket.grace_until.is_some()));
        assert!(state.sessions.contains_key(&1));
        assert!(!state.connections.contains_key(&1));
        assert!(!state.live_transports.contains(&1));
        for id in 2..=MAX_PENDING_FINAL_CHECKPOINTS + 1 {
            assert!(state.reserve_final_checkpoint(Checkpoint {
                id: id as i64,
                revision: 0,
                scene: 10111,
                pos: [1.0, 2.0, 3.0],
                face: 45.0,
            }));
        }
        let now = std::time::Instant::now();
        state.expire_grace(now + Duration::from_secs(120)).await;
        assert!(state.sessions.contains_key(&1));
        assert!(state.reconnect.by_session(1).is_some());
        assert!(state.lifecycle.pending_session_cleanups.contains(&1));
        assert_eq!(state.grace_expiries.len(), 1);
    }

    #[tokio::test]
    async fn live_npc_query_excludes_dead_foreign_and_unconfigured_monster_points() {
        let (_root, roles, data) = checkpoint_fixture();
        let (mut state, _writer) = checkpoint_state(roles, data).await;
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        state.sessions.get_mut(&1).unwrap().channel = ChannelHandle::test_channel(tx);
        state.live_transports.insert(1);
        let mut monster = test_monster();
        monster.scene = 10111;
        monster.home_point_id = 9;
        monster.template.npc_id = 7010001;
        state.monsters.insert(monster.uid, monster);
        let mut dead = test_monster();
        dead.uid = 999999;
        dead.scene = 10111;
        dead.home_point_id = 10;
        dead.template.npc_id = 7010001;
        dead.life = MonsterLife::Dead {
            remove_at_ms: u64::MAX,
        };
        state.monsters.insert(dead.uid, dead);
        let mut foreign = test_monster();
        foreign.uid = 999998;
        foreign.scene = 20222;
        foreign.home_point_id = 11;
        foreign.template.npc_id = 7010001;
        state.monsters.insert(foreign.uid, foreign);
        let mut unconfigured = test_monster();
        unconfigured.uid = 999997;
        unconfigured.scene = 10111;
        unconfigured.home_point_id = 12;
        state.monsters.insert(unconfigured.uid, unconfigured);
        state.query_current_npc(
            1,
            &QueryCurrentNpcReq {
                point_i_ds: vec![9, 10, 11, 12, 1, 2, 3, 9],
                npc_config_id: 7010001,
            }
            .encode_to_vec(),
        );
        let (msg_id, payload) = test_game_frame(rx.recv().await.unwrap());
        assert_eq!(msg_id, msg_id::QUERY_CURRENT_NPC);
        assert_eq!(
            QueryCurrentNpcResp::decode(payload.as_slice())
                .unwrap()
                .point_i_ds,
            vec![9, 1, 2, 3]
        );
    }

    #[tokio::test]
    async fn public_monster_is_a_valid_normal_attack_target() {
        let (root, roles, data) = checkpoint_fixture();
        let _cleanup = TestRoot(root);
        let (mut state, _) = checkpoint_state(roles, data).await;
        let (tx, _rx) = tokio::sync::mpsc::channel(16);
        state.sessions.get_mut(&1).unwrap().channel = ChannelHandle::test_channel(tx);
        let mut monster = test_monster();
        monster.pos = [2.0, 2.0, 4.0];
        let uid = monster.uid;
        state.monsters.insert(uid, monster);
        state.cast_skill(
            1,
            &CastSkillReq {
                skill_id: 600101,
                target_id: uid,
                ..Default::default()
            }
            .encode_to_vec(),
        );
        assert_eq!(state.pending_swings.len(), 1);
    }

    #[tokio::test]
    async fn ordinary_repeated_scene_loaded_is_refused() {
        let (root, roles, data) = checkpoint_fixture();
        let _cleanup = TestRoot(root);
        let (mut state, _) = checkpoint_state(roles, data).await;
        let (tx, mut rx) = tokio::sync::mpsc::channel(256);
        state.sessions.get_mut(&1).unwrap().channel = ChannelHandle::test_channel(tx);
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .scene_loading = true;
        let request = SceneLoadedReq {
            scene_id: 10111,
            view_max_count: 99,
            name_board_max_count: 250,
            lod_high_count: 8,
            ..Default::default()
        }
        .encode_to_vec();
        state.scene_loaded(1, &request).await;
        while rx.try_recv().is_ok() {}
        state.scene_loaded(1, &request).await;
        let (msg_id, payload) = test_game_frame(rx.recv().await.unwrap());
        assert_eq!(msg_id, msg_id::SCENE_LOADED);
        assert_eq!(
            SceneLoadedResp::decode(payload.as_slice()).unwrap().result,
            ERROR_SCENE_MISSING
        );
    }

    pub(crate) fn test_game_frame(frame: ro3_net::Outbound) -> (u32, Vec<u8>) {
        let ro3_net::Outbound::Frame { body, .. } = frame else {
            panic!("expected an outbound game frame");
        };
        let envelope = EntityMessage::decode(body.as_ref()).unwrap_or_else(|error| {
            panic!(
                "invalid game frame: len={} prefix={:?}: {error}",
                body.len(),
                &body[..body.len().min(16)]
            )
        });
        let msg_id = u32::from_le_bytes(envelope.parameters[..4].try_into().unwrap());
        (msg_id, envelope.parameters[4..].to_vec())
    }

    pub(crate) async fn party_chat_state(
    ) -> (LoopState, [mpsc::Receiver<ro3_net::Outbound>; 3], i64, i64) {
        let (_root, roles, data) = checkpoint_fixture();
        let (mut state, _) = checkpoint_state(roles, data).await;
        let mut receivers = Vec::new();
        for session_id in 1..=3u64 {
            let (tx, rx) = mpsc::channel(256);
            if session_id != 1 {
                let mut role = card_role();
                let stored = state
                    .roles
                    .create(NewRole {
                        account: "party-chat",
                        area: 1,
                        name: if session_id == 2 {
                            "PartyChat2"
                        } else {
                            "PartyChat3"
                        },
                        sex: 1,
                        career: 1000,
                        hair: 7,
                        spawn: Spawn {
                            scene_entry: 10111,
                            x: 1.0,
                            y: 2.0,
                            z: 3.0,
                            face: 45.0,
                        },
                    })
                    .await
                    .unwrap();
                role.row.id = stored.id;
                role.checkpoint.id = stored.id;
                role.scene_generation = 1;
                let channel = ChannelHandle::test_channel(tx);
                state.sessions.insert(
                    session_id,
                    Session {
                        id: session_id,
                        account: format!("party-chat-{session_id}"),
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
                        initial_ready: false,
                        interrupted_casts: Vec::new(),
                        unit_team_id: 0,
                    },
                );
                state.role_owner.insert(stored.id, session_id);
                state.live_channels.insert(channel.id());
                state.live_transports.insert(session_id);
            } else {
                state.sessions.get_mut(&session_id).unwrap().channel =
                    ChannelHandle::test_channel(tx);
            }
            receivers.push(rx);
        }
        let first = state.sessions[&1].role.as_ref().unwrap().row.id;
        let second = state.sessions[&2].role.as_ref().unwrap().row.id;
        state.chat.unbind_role(second, 2);
        state.chat.bind_role(first, 1);
        state.chat.bind_role(second, 2);
        let party = ro3_db::PartyRow {
            team_id: 1,
            revision: 0,
            leader: first,
            created: 0,
            target_id: 0,
            min_battle_point: 0,
            description: String::new(),
            area: "1".into(),
            play_book_id: 0,
            members: vec![
                state.party_member(first).unwrap(),
                state.party_member(second).unwrap(),
            ],
        };
        let saved = state
            .stores
            .party_store
            .commit(0, Some(party), None)
            .await
            .unwrap()
            .unwrap();
        let team_id = saved.team_id;
        state.parties.apply(party::PartyChange {
            team_id,
            before: None,
            after: Some(saved.clone()),
        });
        (state, receivers.try_into().unwrap(), first, team_id)
    }

    pub(crate) fn chat_outputs(rx: &mut mpsc::Receiver<ro3_net::Outbound>) -> Vec<(u32, Vec<u8>)> {
        let mut outputs = Vec::new();
        while let Ok(frame) = rx.try_recv() {
            outputs.push(test_game_frame(frame));
        }
        outputs
    }

    fn item_exchange_item(guid: i64, entry: i32, stack: i32) -> ItemRow {
        ItemRow {
            guid,
            entry,
            stack,
            pack: 1,
            sort: guid,
            expire_tm: 0,
            is_locked: false,
            bind_type: 0,
            bind_expire: 0,
            grid: 0,
            attrs: Default::default(),
            enchantments: Default::default(),
        }
    }

    async fn item_exchange_state() -> (
        LoopState,
        mpsc::Receiver<ro3_net::Outbound>,
        TestRoot,
        Arc<ro3_data::GameData>,
    ) {
        let (root, roles, _) = checkpoint_fixture();
        let cleanup = TestRoot(root.clone());
        std::fs::write(
            root.join("data/config/ItemConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "1": {"_iID": 1, "_iType": 1},
                "2": {"_iID": 2, "_iType": 1},
                "3": {"_iID": 3, "_iType": 1},
                "7": {"_iID": 7, "_iType": 1},
                "8": {"_iID": 8, "_iType": 1},
                "501": {"_iID": 501, "_iType": 9, "_iStackLimit": 100},
                "502": {"_iID": 502, "_iType": 9, "_iStackLimit": 100}
            }))
            .unwrap(),
        )
        .unwrap();
        // Function 7005 must be gated for the 2057 refusal case: a missing FunctionConfig row
        // means ungated, so the row exists with a condition list that is absent (fails closed).
        std::fs::write(
            root.join("data/config/FunctionConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "7005": {"_iID": 7005, "_kOpenCondition": 97005}
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            root.join("data/config/ItemExchangeConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "1": {"_iID": 1, "_iRate": 2, "_iSingleLimit": 0, "_iTargetID": 2},
                "3": {"_iID": 3, "_iRate": 2, "_iSingleLimit": 3, "_iTargetID": 2, "_iFunction": 7005},
                "6": {"_iID": 6, "_iRate": 2, "_iSingleLimit": 0, "_iTargetID": 2},
                "7": {"_iID": 7, "_iRate": 2147483647_i64, "_iSingleLimit": 0, "_iTargetID": 2},
                "8": {"_iID": 8, "_iRate": 2, "_iSingleLimit": 3, "_iTargetID": 2},
                "501": {"_iID": 501, "_iRate": 2, "_iSingleLimit": 0, "_iTargetID": 2},
                "502": {"_iID": 502, "_iRate": 2, "_iSingleLimit": 0, "_iTargetID": 502}
            })).unwrap(),
        ).unwrap();
        let data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
            root.join("data"),
        ))));
        let (mut state, _) = checkpoint_state(roles, data.clone()).await;
        let (tx, rx) = mpsc::channel(256);
        state.sessions.get_mut(&1).unwrap().channel = ChannelHandle::test_channel(tx);
        {
            let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
            role.items = vec![item_exchange_item(7001, 501, 9)];
            role.currency = vec![(1, 10), (2, 4)];
        }
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        state
            .roles
            .save_bag(
                role_id,
                state.sessions[&1].role.as_ref().unwrap().items.clone(),
                state.sessions[&1].role.as_ref().unwrap().currency.clone(),
            )
            .await
            .unwrap();
        (state, rx, cleanup, data.data().clone())
    }

    async fn item_exchange_send(state: &mut LoopState, session_id: u64, body: &[u8]) {
        state
            .handle(
                session_id,
                msg_id::ITEM_EXCHANGE,
                Bytes::from(body.to_vec()),
            )
            .await
            .unwrap();
    }

    async fn item_exchange_outputs(
        rx: &mut mpsc::Receiver<ro3_net::Outbound>,
    ) -> Vec<(u32, Vec<u8>)> {
        let first = test_game_frame(rx.recv().await.unwrap());
        let mut outputs = vec![first];
        while let Ok(frame) = rx.try_recv() {
            outputs.push(test_game_frame(frame));
        }
        outputs
    }

    fn item_exchange_response(outputs: &[(u32, Vec<u8>)]) -> i64 {
        assert!(
            !outputs.iter().any(|(id, _)| *id == msg_id::ITEMS),
            "refusal/commit failure must not publish 5009"
        );
        assert!(
            !outputs.iter().any(|(id, _)| *id == msg_id::SHOP_SYNC),
            "exchange must not publish 5024"
        );
        let responses = outputs
            .iter()
            .filter(|(id, _)| *id == msg_id::ITEM_EXCHANGE)
            .collect::<Vec<_>>();
        assert_eq!(responses.len(), 1);
        ro3_proto::romsg::ItemExchangeResp::decode(responses[0].1.as_slice())
            .unwrap()
            .result
    }

    /// `block_on` cannot be used inside a `#[tokio::test]`, so the read is awaited by the caller.
    async fn item_exchange_receipt_count(roles: &RoleStore) -> i64 {
        roles
            .db()
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM operation_receipt WHERE command_kind = 'cd13a/shop-currency-redemption'",
                    [],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn item_exchange_success_commits_receipt_and_bag_before_5009_then_2005() {
        let (mut state, mut rx, _cleanup, data) = item_exchange_state().await;
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        assert_eq!(item_exchange_receipt_count(&state.roles).await, 0);
        item_exchange_send(
            &mut state,
            1,
            &ro3_proto::romsg::ItemExchangeReq {
                item_id: 1,
                count: 3,
            }
            .encode_to_vec(),
        )
        .await;
        let first = test_game_frame(rx.recv().await.unwrap());
        assert_eq!(first.0, msg_id::ITEMS);
        let increment = ro3_proto::romsg::DbItemsInfoIncrement::decode(first.1.as_slice()).unwrap();
        let role = state.sessions[&1].role.as_ref().unwrap();
        assert_eq!(
            increment,
            items_increment(
                &data,
                &role.items,
                &role.currency,
                &role.auto_decompose,
                increment.version,
            )
        );
        assert_eq!(
            increment.currency[&1].value,
            Some(
                ro3_proto::romsg::db_items_info_increment::currency_field_increment::Value::All(7)
            )
        );
        assert_eq!(
            increment.currency[&2].value,
            Some(
                ro3_proto::romsg::db_items_info_increment::currency_field_increment::Value::All(10)
            )
        );
        let second = test_game_frame(rx.recv().await.unwrap());
        assert_eq!(second.0, msg_id::ITEM_EXCHANGE);
        assert_eq!(
            ro3_proto::romsg::ItemExchangeResp::decode(second.1.as_slice())
                .unwrap()
                .result,
            0
        );
        assert!(rx.try_recv().is_err());
        let role = state.sessions[&1].role.as_ref().unwrap();
        assert_eq!(role.currency, vec![(1, 7), (2, 10)]);
        assert_eq!(
            role.items
                .iter()
                .map(|item| (item.entry, item.stack))
                .collect::<Vec<_>>(),
            vec![(501, 9)]
        );
        assert_eq!(
            state.roles.load_currency(role_id).await.unwrap(),
            vec![(1, 7), (2, 10)]
        );
        assert_eq!(item_exchange_receipt_count(&state.roles).await, 1);
    }

    #[tokio::test]
    async fn item_exchange_refusal_matrix_sends_only_2005_without_writes() {
        let (mut state, mut rx, _cleanup, _) = item_exchange_state().await;
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        let before_items = state.sessions[&1].role.as_ref().unwrap().items.clone();
        let cases = [
            (999, 1, ERROR_PARAMETER),
            (1, 0, ERROR_PARAMETER),
            (1, -1, ERROR_PARAMETER),
            (8, 4, shop::ERROR_SINGLE_EXCHANGE_LIMIT),
            (7, 2, shop::ERROR_SINGLE_EXCHANGE_LIMIT),
            (501, 10, shop::ERROR_ITEMS_SHORT),
            (1, 11, shop::ERROR_CURRENCY_SHORT),
            (3, 1, shop::ERROR_FUNCTION_LOCKED),
        ];
        for (item_id, count, expected) in cases {
            item_exchange_send(
                &mut state,
                1,
                &ro3_proto::romsg::ItemExchangeReq { item_id, count }.encode_to_vec(),
            )
            .await;
            let outputs = item_exchange_outputs(&mut rx).await;
            assert_eq!(
                item_exchange_response(&outputs),
                i64::from(expected),
                "item {item_id} count {count}"
            );
            let role = state.sessions[&1].role.as_ref().unwrap();
            assert_eq!(role.currency, vec![(1, 10), (2, 4)]);
            assert_eq!(role.items, before_items);
        }
        assert_eq!(
            state.roles.load_currency(role_id).await.unwrap(),
            vec![(1, 10), (2, 4)]
        );
        assert_eq!(item_exchange_receipt_count(&state.roles).await, 0);
    }

    #[tokio::test]
    async fn item_exchange_commit_failure_rolls_back_and_sends_only_2005_unknown() {
        let (mut state, mut rx, _cleanup, _) = item_exchange_state().await;
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        let before_items = state.sessions[&1].role.as_ref().unwrap().items.clone();
        let before_currency = state.sessions[&1].role.as_ref().unwrap().currency.clone();
        state.roles.db().write(|conn| {
            conn.execute("CREATE TRIGGER fail_exchange_receipt BEFORE INSERT ON operation_receipt BEGIN SELECT RAISE(ABORT, 'injected receipt failure'); END", [])?;
            Ok(())
        }).await.unwrap();
        item_exchange_send(
            &mut state,
            1,
            &ro3_proto::romsg::ItemExchangeReq {
                item_id: 1,
                count: 2,
            }
            .encode_to_vec(),
        )
        .await;
        let outputs = item_exchange_outputs(&mut rx).await;
        assert_ne!(item_exchange_response(&outputs), 0);
        let role = state.sessions[&1].role.as_ref().unwrap();
        assert_eq!(role.currency, before_currency);
        assert_eq!(role.items, before_items);
        assert_eq!(
            state.roles.load_currency(role_id).await.unwrap(),
            before_currency
        );
        assert_eq!(state.roles.load_items(role_id).await.unwrap(), before_items);
        assert_eq!(item_exchange_receipt_count(&state.roles).await, 0);
        state
            .roles
            .db()
            .write(|conn| {
                conn.execute("DROP TRIGGER fail_exchange_receipt", [])?;
                Ok(())
            })
            .await
            .unwrap();
        state.roles.db().write(|conn| { conn.execute("CREATE TRIGGER fail_exchange_item BEFORE INSERT ON item BEGIN SELECT RAISE(ABORT, 'injected bag failure'); END", [])?; Ok(()) }).await.unwrap();
        item_exchange_send(
            &mut state,
            1,
            &ro3_proto::romsg::ItemExchangeReq {
                item_id: 1,
                count: 2,
            }
            .encode_to_vec(),
        )
        .await;
        let output = test_game_frame(rx.recv().await.unwrap());
        assert_eq!(output.0, msg_id::ITEM_EXCHANGE);
        assert_ne!(
            ro3_proto::romsg::ItemExchangeResp::decode(output.1.as_slice())
                .unwrap()
                .result,
            0
        );
        assert_eq!(
            state.roles.load_currency(role_id).await.unwrap(),
            before_currency
        );
        assert_eq!(state.roles.load_items(role_id).await.unwrap(), before_items);
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn item_exchange_serializes_requests_and_prevents_double_spend() {
        let (mut state, mut rx, _cleanup, _) = item_exchange_state().await;
        let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
        role.currency = vec![(1, 3), (2, 0)];
        let role_id = role.row.id;
        state
            .roles
            .save_bag(role_id, role.items.clone(), role.currency.clone())
            .await
            .unwrap();
        let req = ro3_proto::romsg::ItemExchangeReq {
            item_id: 1,
            count: 2,
        }
        .encode_to_vec();
        // LoopState is the server's single writer; queue both frames without awaiting I/O between them.
        item_exchange_send(&mut state, 1, &req).await;
        item_exchange_send(&mut state, 1, &req).await;
        let mut outputs = Vec::new();
        while let Ok(frame) = rx.try_recv() {
            outputs.push(test_game_frame(frame));
        }
        assert_eq!(
            outputs
                .iter()
                .filter(|(id, _)| *id == msg_id::ITEMS)
                .count(),
            1
        );
        let results = outputs
            .iter()
            .filter(|(id, _)| *id == msg_id::ITEM_EXCHANGE)
            .map(|(_, body)| {
                ro3_proto::romsg::ItemExchangeResp::decode(body.as_slice())
                    .unwrap()
                    .result
            })
            .collect::<Vec<_>>();
        assert_eq!(results.len(), 2);
        assert_eq!(results.iter().filter(|result| **result == 0).count(), 1);
        assert_eq!(
            results
                .iter()
                .filter(|result| **result == i64::from(shop::ERROR_CURRENCY_SHORT))
                .count(),
            1
        );
        // One exchange of count 2 at _iRate 2 credits 4, the same count * rate the success test asserts.
        assert_eq!(
            state.sessions[&1].role.as_ref().unwrap().currency,
            vec![(1, 1), (2, 4)]
        );
        assert_eq!(
            state.roles.load_currency(role_id).await.unwrap(),
            vec![(1, 1), (2, 4)]
        );
        assert_eq!(item_exchange_receipt_count(&state.roles).await, 1);
    }

    #[tokio::test]
    async fn item_exchange_reconnect_syncs_committed_balances() {
        let (mut state, mut rx, _cleanup, data) = item_exchange_state().await;
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        item_exchange_send(
            &mut state,
            1,
            &ro3_proto::romsg::ItemExchangeReq {
                item_id: 1,
                count: 2,
            }
            .encode_to_vec(),
        )
        .await;
        let _ = test_game_frame(rx.recv().await.unwrap());
        let _ = test_game_frame(rx.recv().await.unwrap());
        state.sessions.get_mut(&1).unwrap().role = None;
        let restored = state.roles.get(role_id).await.unwrap().unwrap();
        let mut role = card_role();
        role.row = restored;
        let (items, currency) = tokio::join!(
            state.roles.load_items(role_id),
            state.roles.load_currency(role_id)
        );
        role.items = items.unwrap();
        role.currency = currency.unwrap();
        state.sessions.get_mut(&1).unwrap().role = Some(role);
        let restored_version = state.next_sync_version(1, msg_id::ITEMS);
        state.send_items_snapshot(1, restored_version);
        let outputs = item_exchange_outputs(&mut rx).await;
        assert_eq!(outputs.len(), 1);
        assert_eq!(outputs[0].0, msg_id::ITEMS);
        let increment =
            ro3_proto::romsg::DbItemsInfoIncrement::decode(outputs[0].1.as_slice()).unwrap();
        assert_eq!(
            increment.currency[&1].value,
            Some(
                ro3_proto::romsg::db_items_info_increment::currency_field_increment::Value::All(8)
            )
        );
        assert_eq!(
            increment.currency[&2].value,
            Some(
                ro3_proto::romsg::db_items_info_increment::currency_field_increment::Value::All(8)
            )
        );
        assert_eq!(
            state.sessions[&1].role.as_ref().unwrap().currency,
            vec![(1, 8), (2, 8)]
        );
        let _ = data;
        assert_eq!(item_exchange_receipt_count(&state.roles).await, 1);
    }

    #[tokio::test]
    async fn item_exchange_bad_body_is_rejected_without_mutation() {
        let (mut state, mut rx, _cleanup, _) = item_exchange_state().await;
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        let before_items = state.sessions[&1].role.as_ref().unwrap().items.clone();
        let before_currency = state.sessions[&1].role.as_ref().unwrap().currency.clone();
        assert!(state
            .handle(1, msg_id::ITEM_EXCHANGE, Bytes::from_static(&[0x80]))
            .await
            .is_err());
        assert!(rx.try_recv().is_err());
        assert_eq!(
            state.sessions[&1].role.as_ref().unwrap().currency,
            before_currency
        );
        assert_eq!(
            state.sessions[&1].role.as_ref().unwrap().items,
            before_items
        );
        assert_eq!(
            state.roles.load_currency(role_id).await.unwrap(),
            before_currency
        );
        assert_eq!(item_exchange_receipt_count(&state.roles).await, 0);
    }

    fn chat_join_req(group: &str) -> Vec<u8> {
        JoinChatChannelReq {
            group_id: group.into(),
        }
        .encode_to_vec()
    }

    fn chat_send_req(group: &str, content: &str) -> Vec<u8> {
        chat::tunnel_frame(
            chat::SEND_TEXT,
            0,
            &ro3_proto::tencent_im::SendTextChatMessageRequest {
                receive_id: group.into(),
                chat_type: 2,
                content: content.into(),
                ..Default::default()
            }
            .encode_to_vec(),
        )
    }

    fn assert_chat_refusal(outputs: &[(u32, Vec<u8>)], join: bool, group: &str) {
        if join {
            let (_, body) = outputs
                .iter()
                .find(|(id, _)| *id == msg_id::JOIN_CHAT_CHANNEL)
                .unwrap();
            let response = JoinChatChannelRsp::decode(body.as_slice()).unwrap();
            assert_eq!(response.result, 462);
            assert_eq!(response.req.unwrap().group_id, group);
        } else {
            let (_, body) = outputs
                .iter()
                .find(|(id, _)| *id == msg_id::CHAT_TUNNEL_DOWN)
                .unwrap();
            let (command, body) = chat::parse_tunnel(body).unwrap();
            assert_eq!(command, chat::SEND_TEXT);
            let response =
                ro3_proto::tencent_im::SendTextChatMessageResponse::decode(body).unwrap();
            assert!(!response.chat_result);
            assert!(response.msg.is_none());
        }
    }

    fn chat_private_send_req(target: i64, content: &str) -> Vec<u8> {
        chat::tunnel_frame(
            chat::SEND_TEXT,
            0,
            &ro3_proto::tencent_im::SendTextChatMessageRequest {
                receive_id: target.to_string(),
                chat_type: 1,
                content: content.into(),
                ..Default::default()
            }
            .encode_to_vec(),
        )
    }

    fn chat_history_req(target: i64) -> Vec<u8> {
        chat::tunnel_frame(
            chat::GET_HISTORY,
            0,
            &ro3_proto::tencent_im::GetHistoryMessageRequest {
                target_id: target.to_string(),
                chat_type: 1,
                count: 20,
                ..Default::default()
            }
            .encode_to_vec(),
        )
    }

    fn chat_delete_history_req(target: i64) -> Vec<u8> {
        chat::tunnel_frame(
            chat::DELETE_HISTORY,
            0,
            &ro3_proto::tencent_im::DeleteHistoryMessageRequest {
                target_id: target.to_string(),
                chat_type: 1,
                count: 20,
                ..Default::default()
            }
            .encode_to_vec(),
        )
    }

    fn chat_tunnel_command(body: &[u8]) -> (u32, Vec<u8>) {
        chat::parse_tunnel(body)
            .map(|(command, body)| (command, body.to_vec()))
            .unwrap()
    }

    #[tokio::test]
    async fn offline_private_chat_hands_over_once_and_delete_clears_pending() {
        let (mut state, mut receivers, _, _) = party_chat_state().await;
        let first = state.sessions[&1].role.as_ref().unwrap().row.id;
        let second = state.sessions[&2].role.as_ref().unwrap().row.id;
        state.chat.unbind_role(second, 2);
        for receiver in &mut receivers {
            assert!(chat_outputs(receiver).is_empty());
        }

        state
            .chat_tunnel(1, &chat_private_send_req(second, "offline hello"))
            .await;
        let sent = chat_outputs(&mut receivers[0]);
        let (command, body) = chat_tunnel_command(
            &sent
                .iter()
                .find(|(id, _)| *id == msg_id::CHAT_TUNNEL_DOWN)
                .unwrap()
                .1,
        );
        assert_eq!(command, chat::SEND_TEXT);
        assert!(
            ro3_proto::tencent_im::SendTextChatMessageResponse::decode(body.as_slice())
                .unwrap()
                .chat_result
        );
        assert!(chat_outputs(&mut receivers[1]).is_empty());
        let pending = state
            .roles
            .db()
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM private_chat WHERE sender_id = ?1 AND recipient_id = ?2 AND delivered = 0",
                    (first, second),
                    |row| row.get::<_, i64>(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(pending, 1);

        state.chat.bind_role(second, 2);
        state.chat_tunnel(2, &chat_history_req(first)).await;
        let handed_over = chat_outputs(&mut receivers[1]);
        assert_eq!(handed_over.len(), 2);
        let (command, body) = chat_tunnel_command(&handed_over[0].1);
        assert_eq!(command, chat::GET_HISTORY);
        let history =
            ro3_proto::tencent_im::GetHistoryMessageResponse::decode(body.as_slice()).unwrap();
        assert!(history.chat_result);
        assert!(history.msg_list.is_empty());
        let (command, body) = chat_tunnel_command(&handed_over[1].1);
        assert_eq!(command, chat::NOTIFY_NEW_TEXT);
        let message = ro3_proto::tencent_im::NotifyNewTextChatMessage::decode(body.as_slice())
            .unwrap()
            .msg
            .unwrap();
        assert_eq!(message.content, "offline hello");
        assert_eq!(message.sender_id, first.to_string());
        assert_eq!(message.receive_id, second.to_string());

        state.chat_tunnel(2, &chat_history_req(first)).await;
        let repeated = chat_outputs(&mut receivers[1]);
        assert_eq!(repeated.len(), 1);
        let (command, _) = chat_tunnel_command(&repeated[0].1);
        assert_eq!(command, chat::GET_HISTORY);

        state.chat.unbind_role(second, 2);
        state.chat.reset_rate_limit(1);
        state
            .chat_tunnel(1, &chat_private_send_req(second, "delete me"))
            .await;
        assert_eq!(chat_outputs(&mut receivers[0]).len(), 2);
        state.chat.bind_role(second, 2);
        state.chat_tunnel(2, &chat_delete_history_req(first)).await;
        let deleted = chat_outputs(&mut receivers[1]);
        assert_eq!(deleted.len(), 1);
        let (command, body) = chat_tunnel_command(&deleted[0].1);
        assert_eq!(command, chat::DELETE_HISTORY);
        assert!(
            ro3_proto::tencent_im::DeleteHistoryMessageResponse::decode(body.as_slice())
                .unwrap()
                .chat_result
        );
        state.chat_tunnel(2, &chat_history_req(first)).await;
        assert_eq!(chat_outputs(&mut receivers[1]).len(), 1);
    }

    #[tokio::test]
    async fn offline_private_chat_write_failure_refuses_ack_and_push() {
        let (mut state, mut receivers, _, _) = party_chat_state().await;
        let second = state.sessions[&2].role.as_ref().unwrap().row.id;
        state.chat.unbind_role(second, 2);
        for receiver in &mut receivers {
            assert!(chat_outputs(receiver).is_empty());
        }
        state
            .roles
            .db()
            .write(|conn| {
                conn.execute_batch(
                    "CREATE TRIGGER fail_private_chat BEFORE INSERT ON private_chat
                     BEGIN SELECT RAISE(ABORT, 'injected private chat failure'); END;",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        state
            .chat_tunnel(1, &chat_private_send_req(second, "not committed"))
            .await;
        let outputs = chat_outputs(&mut receivers[0]);
        assert_eq!(outputs.len(), 1);
        let (command, body) = chat_tunnel_command(&outputs[0].1);
        assert_eq!(command, chat::SEND_TEXT);
        assert!(
            !ro3_proto::tencent_im::SendTextChatMessageResponse::decode(body.as_slice())
                .unwrap()
                .chat_result
        );
        assert!(chat_outputs(&mut receivers[1]).is_empty());
        let count = state
            .roles
            .db()
            .read(|conn| {
                Ok(
                    conn.query_row("SELECT COUNT(*) FROM private_chat", [], |row| {
                        row.get::<_, i64>(0)
                    })?,
                )
            })
            .await
            .unwrap();
        assert_eq!(count, 0);
    }

    fn voice_test_clip(samples: u32) -> Vec<u8> {
        let mut clip = Vec::with_capacity(chat::VOICE_HEADER_SIZE + (samples as usize).div_ceil(2));
        clip.extend_from_slice(b"RO3A");
        clip.extend_from_slice(&[1, 1]);
        clip.extend_from_slice(&chat::VOICE_SAMPLE_RATE.to_le_bytes()[..2]);
        clip.extend_from_slice(&samples.to_le_bytes());
        clip.extend_from_slice(&[0, 0, 0, 0]);
        clip.resize(chat::VOICE_HEADER_SIZE + (samples as usize).div_ceil(2), 0);
        clip
    }

    fn voice_upload_frame(receive_id: &str, clip: &[u8]) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&(receive_id.len() as u16).to_le_bytes());
        body.extend_from_slice(receive_id.as_bytes());
        body.extend_from_slice(&1u32.to_le_bytes());
        body.extend_from_slice(&0u16.to_le_bytes());
        body.extend_from_slice(clip);
        body
    }

    #[tokio::test]
    async fn voice_upload_routes_to_private_listener_and_fetch_enforces_ownership() {
        let (mut state, mut receivers, first, second) = party_chat_state().await;
        for receiver in &mut receivers {
            assert!(chat_outputs(receiver).is_empty());
        }
        let role_id = first;
        state.chat.bind_role(first, 1);
        state.chat.bind_role(second, 2);
        state.voice_capability(1, &[1, 2]);
        let capability = chat_outputs(&mut receivers[0]);
        assert_eq!(capability.len(), 1);
        assert_eq!(capability[0].0, msg_id::VOICE_CAPABILITY);
        assert_eq!(capability[0].1[0], 1);
        assert_eq!(
            u64::from_le_bytes(capability[0].1[7..15].try_into().unwrap()),
            role_id as u64
        );
        let clip = voice_test_clip(8_000);
        state.voice_upload(1, &voice_upload_frame(&second.to_string(), &clip));
        let sent = chat_outputs(&mut receivers[0]);
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0].0, msg_id::CHAT_TUNNEL_DOWN);
        assert_eq!(sent[1].0, msg_id::CHAT_TUNNEL_DOWN);
        let (command, body) = chat::parse_tunnel(&sent[0].1).unwrap();
        assert_eq!(command, chat::STOP_RECORD_AND_SEND_AUDIO);
        let message = ro3_proto::tencent_im::StopRecordAndSendAudioResponse::decode(body)
            .unwrap()
            .msg
            .unwrap();
        assert!(message.audio_file.starts_with("v1_"));
        assert_eq!(message.audio_duration, 1);
        let pushed = chat_outputs(&mut receivers[1]);
        assert_eq!(pushed.len(), 1);
        let (command, body) = chat::parse_tunnel(&pushed[0].1).unwrap();
        assert_eq!(command, chat::NOTIFY_NEW_AUDIO);
        assert_eq!(
            ro3_proto::tencent_im::NotifyNewAudioMessage::decode(body)
                .unwrap()
                .msg
                .unwrap()
                .audio_file,
            message.audio_file
        );
        assert!(chat_outputs(&mut receivers[2]).is_empty());

        let mut request = vec![message.audio_file.len() as u8];
        request.extend_from_slice(message.audio_file.as_bytes());
        state.voice_fetch(2, &request);
        let fetched = chat_outputs(&mut receivers[1]);
        assert_eq!(fetched.len(), 1);
        assert_eq!(fetched[0].0, msg_id::VOICE_FETCH);
        assert_eq!(fetched[0].1[0], chat::FETCH_OK);
        assert_eq!(&fetched[0].1[2 + message.audio_file.len()..], clip);
        state.voice_fetch(2, &request);
        assert_eq!(chat_outputs(&mut receivers[1])[0].1[0], chat::FETCH_BUSY);
        state.voice_fetch(3, &request);
        assert_eq!(
            chat_outputs(&mut receivers[2])[0].1[0],
            chat::FETCH_FORBIDDEN
        );
        state.voice_upload(1, &voice_upload_frame(&second.to_string(), &clip[..4]));
        assert_eq!(chat_outputs(&mut receivers[0]).len(), 1);
        state.voice_upload(1, &voice_upload_frame("999999", &clip));
        assert_eq!(chat_outputs(&mut receivers[0]).len(), 1);
    }

    pub(crate) async fn dungeon_progress_state(
    ) -> (LoopState, mpsc::Receiver<ro3_net::Outbound>, TestRoot) {
        let (root, roles, _) = checkpoint_fixture();
        let cleanup = TestRoot(root.clone());
        for (name, value) in [
            (
                "JobConfig.json",
                serde_json::json!({"1000": {"_iID": 1000, "_iDungeonJobPositionID": [11, 12, 99]}}),
            ),
            (
                "DungeonJobPositionConfig.json",
                serde_json::json!({"11": {"_iID": 11}, "12": {"_iID": 12}}),
            ),
            (
                "TenGameplayConfig.json",
                serde_json::json!({
                    "100": {"_iID": 100, "_iGroup": 1, "_iDifficulty": 1, "_kBoss": [[1, 200, 7]]},
                    "101": {"_iID": 101, "_iGroup": 1, "_iDifficulty": 1, "_kBoss": [[1, 201, 7]], "_kLimit": [1, 2]},
                    "102": {"_iID": 102, "_iGroup": 1, "_iDifficulty": 1, "_kBoss": [[1, 202, 7]], "_kLimit": [1, 4]}
                }),
            ),
            (
                "TenGameplayBossConfig.json",
                serde_json::json!({
                    "200": {"_iID": 200, "_iDungeon": 300, "_iPartAward": 400},
                    "201": {"_iID": 201, "_iDungeon": 30333, "_iBoss": 150003, "_iPartAward": 402, "_iMatchID": 9001, "_iPersonAward": 400},
                    "202": {"_iID": 202, "_iDungeon": 30333, "_iBoss": 150003, "_iPartAward": 402, "_iMatchID": 9002, "_iPersonAward": 400}
                }),
            ),
            (
                "MatchConfig.json",
                serde_json::json!({
                    "9001": {"_iID": 9001, "_iMatchType": 2, "_iStartQuantity": 2},
                    "9002": {"_iID": 9002, "_iMatchType": 2, "_iStartQuantity": 4}
                }),
            ),
            (
                "GuildPositionConfig.json",
                serde_json::json!({"2": {"_iID": 2, "_iPositionNum": 2}}),
            ),
            (
                "SiegeSettlementPrimaryAward.json",
                serde_json::json!({
                    "1": {"_iID": 1, "_iAwardGroupID": 1001007, "_kRank": [1, 1], "_kMultiverseArray": [101]}
                }),
            ),
            (
                "SiegeSettlementSeniorAward.json",
                serde_json::json!({
                    "1": {"_iID": 1, "_iAwardGroupID": 1001008, "_kRank": [1, 10], "_kMultiverseArray": [101]}
                }),
            ),
            (
                "MailConfig.json",
                serde_json::json!({
                    "1017": {"_iID": 1017, "_iTimerMethod": 0, "_kTimes": 30},
                    "1018": {"_iID": 1018, "_iTimerMethod": 0, "_kTimes": 30}
                }),
            ),
            (
                "GuildBuildingConfig.json",
                serde_json::json!({
                    "1": {"_iID": 1, "_iType": 1, "_iLv": 1, "_iNewCostMoney": [107, 100], "_iTime": 1},
                    "2": {"_iID": 2, "_iType": 1, "_iLv": 2, "_iNewCostMoney": [107, 200], "_iTime": 1}
                }),
            ),
            (
                "LC_ConditionList.json",
                serde_json::json!({
                    "1": {"_iID": 1, "m_kSubConditionList": [[9008, 1, 4, 1]]},
                    "2": {"_iID": 2, "m_kSubConditionList": [[9008, 1, 4, 2]]}
                }),
            ),
            (
                "SpecialEffectConfig.json",
                serde_json::json!({
                    "50": {"_iID": 50, "_kSpecialEffect": [[1, 101, 10]]}
                }),
            ),
            (
                "GuildLeagueRankConfig.json",
                serde_json::json!({
                    "1": {"_iID": 1, "_iRank": 1, "_iGroupNum": 1}
                }),
            ),
            (
                "DailyActivityConfig.json",
                serde_json::json!({
                    "129": {"_iID": 129, "_kDay": [1], "_kTime": [0, 1]},
                    "109": {"_iID": 109, "_kDay": [1], "_kTime": [0, 2359]},
                    "110": {"_iID": 110, "_kDay": [6], "_kTime": [2000, 2100]},
                    "111": {"_iID": 111, "_kDay": [13], "_kTime": [2000, 2100]}
                }),
            ),
            ("DailyActivityCustomConfig.json", serde_json::json!({})),
            (
                "GuildWarTechConfig.json",
                serde_json::json!({
                    "1": {"_iID": 1, "_iGroup": 1, "_iLv": 1, "_iLimit": 1, "_iCostMoney": [126, 10], "_iPlayingMethodID": [1000], "_iSpSkillID": [50]},
                    "2": {"_iID": 2, "_iGroup": 1, "_iLv": 2, "_iLimit": 2, "_iCostMoney": [126, 20], "_iPlayingMethodID": [1000], "_iSpSkillID": [50]}
                }),
            ),
            (
                "GuildSettingConfig.json",
                serde_json::json!({
                    "GuildCreateCost": {"_kValue": [501, 2]},
                    "GuildCreateCostShow": {"_kValue": [501, 2]},
                    "GuildResponsePeopleLimit": {"_kValue": 3},
                    "GuildResponseTimeLimit": {"_kValue": 86400},
                    "GuildResponseMaxNum": {"_kValue": 50},
                    "GuildPersonResponseMaxNum": {"_kValue": 10},
                    "GuildResponseInviteTime": {"_kValue": 30},
                    "GuildLeaguePeopleNum": {"_kValue": 1},
                    "GuildLeagueActive": {"_kValue": 100},
                    "GuildLeagueSceneID": {"_kValue": [2210101, 2220101]},
                    "GuildMap": {"_kValue": 4000101},
                    "GuildGatherCost": {"_kValue": [104, 5]},
                    "GuildGatherCD": {"_kValue": 300},
                    "GuildGatherInviteTime": {"_kValue": 60},
                    "GuildMassEmailNum": {"_kValue": 2},
                    "GuildMassEmailCD": {"_kValue": 3600},
                    "GuildEmailContentNumNew": {"_kValue": [0, 80]}
                }),
            ),
            (
                "DungeonQuestConfig.json",
                serde_json::json!({
                    "1": {"_iID": 1, "_iDungeonID": 1011301, "_iQuestID": 1},
                    "2": {"_iID": 2, "_iDungeonID": 1011301, "_iQuestID": 2}
                }),
            ),
            (
                "GVGWarZoneConfig.json",
                serde_json::json!({
                    "1": {"_iID": 1, "_iType": 1, "_iBelongID": 0},
                    "2": {"_iID": 2, "_iType": 2, "_iBelongID": 1, "_iNPCID": 5300003, "_iDungeonPointID": 1},
                    "3": {"_iID": 3, "_iType": 3, "_iBelongID": 2}
                }),
            ),
            (
                "TerritoryWarStageConfig.json",
                serde_json::json!({"1": {"_iStageID": 1, "_iStageType": 4, "_iTimeLimitID": 1, "_iResultRule": 1}}),
            ),
            (
                "TimeLimitConfig.json",
                serde_json::json!({"1": {"_iTimeLimitId": 1, "_iGreenWichStart": 1, "_iGreenWichEnd": 2_000_000_000}}),
            ),
            (
                "PublicParamConfig.json",
                serde_json::json!({
                    "TerritoryAuctionMinGuildMemberCount": 1,
                    "TerritoryAuctionMinBidCost": 100,
                    "TerritoryAuctionBidIncrementRatio": 1000,
                    "TerritoryAuctionPointSeatCount": 1
                }),
            ),
            (
                "TenGameplayRefreshTimeConfig.json",
                serde_json::json!({"1": {"_iID": 1, "_iGroupID": 1, "_iRewardNumRefreshType": 1, "_iRewardNumRefreshParam": [5], "_iRewardMaxNum": 3, "_iAddRewardNum": 2}}),
            ),
            (
                "DungeonConfig.json",
                serde_json::json!({
                    "20222": {"_iID": 20222, "_iDungeonType": 1, "_iGamePlayType": 6, "_iRoleCntLimit": 1},
                    "30333": {"_iID": 30333, "_iDungeonType": 1, "_iGamePlayType": 6, "_iRoleCntLimit": 4},
                    "1011301": {"_iID": 1011301, "_iDungeonType": 1, "_iGamePlayType": 6, "_iRoleCntLimit": 1, "_iLimitTime": 60000}
                }),
            ),
            (
                "MapConfig.json",
                serde_json::json!({
                    "10111": {"_iID": 10111, "_kName": [1], "_kResSceneEditorName": "map_a", "_iMapResourceID": 501, "_kGuildWhitelist": [1, 1]},
                    "20222": {"_iID": 20222, "_kName": [2], "_kResSceneEditorName": "map_b", "_iMapResourceID": 502, "_kGuildWhitelist": [1, 1]},
                    "30333": {"_iID": 30333, "_kName": [2], "_kResSceneEditorName": "map_c", "_iMapResourceID": 501},
                    "2210101": {"_iID": 2210101, "_kName": [2], "_kResSceneEditorName": "map_b", "_iMapResourceID": 501},
                    "2220101": {"_iID": 2220101, "_kName": [2], "_kResSceneEditorName": "map_b", "_iMapResourceID": 501},
                    "4000101": {"_iID": 4000101, "_kName": [2], "_kResSceneEditorName": "map_b", "_iMapResourceID": 501},
                    "1011301": {"_iID": 1011301, "_kName": [2], "_kResSceneEditorName": "map_script", "_iMapResourceID": 501}
                }),
            ),
            (
                "NPCConfig.json",
                serde_json::json!({
                    "7010001": {"_iID": 7010001, "_iNPCType": 2, "_kName": [1], "_iCamp": 1, "_iInteractID": [8, 9]},
                    "150003": {"_iID": 150003, "_iNPCType": 1, "_iLevel": 1, "_iAttribute": 9002,
                               "_iAI": 20000001, "_iCamp": 2, "_iElement": 3, "_iRace": 1, "_iSize": 1, "_iDrop": 900},
                    "5300003": {"_iID": 5300003, "_iNPCType": 1, "_iLevel": 40, "_iAttribute": 9002,
                                "_iAI": 20000001, "_iCamp": 2, "_iElement": 3, "_iRace": 1, "_iSize": 1, "_iDrop": 900}
                }),
            ),
            (
                "AIConfig.json",
                serde_json::json!({"20000001": {"_iID": 20000001, "_iRoamDis": 0, "_iRoamTime": 2000, "_iViewRange": 800, "_iChaseDistance": 1800}}),
            ),
            (
                "AttriMonsterConfig.json",
                serde_json::json!({"9002": {"_iID": 9002, "_kAttri": [[101, 60], [102, 10], [103, 5], [104, 1], [105, 3], [106, 2], [109, 12], [110, 8], [111, 1], [113, 140]]}}),
            ),
            (
                "MultiverseGroupConfig.json",
                serde_json::json!({"400": {"_iID": 400, "_iType": 0, "_iValue_default": 401}, "402": {"_iID": 402, "_iType": 0, "_iValue_default": 403}, "1001006": {"_iID": 1001006, "_iType": 0, "_iValue_default": 1001006}, "1001007": {"_iID": 1001007, "_iType": 0, "_iValue_default": 1001007}, "1001008": {"_iID": 1001008, "_iType": 0, "_iValue_default": 1001008}}),
            ),
            (
                "AwardConfig.json",
                serde_json::json!({"401": [{"_kAward": [[501, 2, 0], [7, 5, 0]]}], "403": [{"_kAward": [[502, 3, 0]]}], "1001006": [{"_kAward": [[501, 2, 0], [7, 5, 0]]}], "1001007": [{"_kAward": [[502, 1, 0]]}], "1001008": [{"_kAward": [[7, 2, 0]]}]}),
            ),
            (
                "ItemConfig.json",
                serde_json::json!({
                    "501": {"_iID": 501, "_iType": 9, "_iStackLimit": 100},
                    "7": {"_iID": 7, "_iType": 1},
                    "502": {"_iID": 502, "_iType": 2}
                }),
            ),
            (
                "BackpackConfig.json",
                serde_json::json!({"1": {"_iID": 1, "_iTabCapacity": 60}}),
            ),
        ] {
            std::fs::write(
                root.join("data/config").join(name),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        std::fs::write(
            root.join("data/sceneeditor/map_b.json"),
            serde_json::to_vec(&serde_json::json!({
                "m_kBornPoints": [{"isDefault": true, "position": {"x": 400.0, "y": 0.0, "z": 500.0}, "direction": 0.0}],
                "m_kAllPoints": {
                    "1": {"position": {"x": 405.0, "y": 0.0, "z": 505.0}, "direction": 0.0}
                },
                "kNpcList": {},
                "m_kWorldMonsterSpawnPoints": {
                    "1": {"Id": 1, "monsterGroupId": 9, "m_kConfigIds": [150003],
                          "position": {"x": 405.0, "y": 0.0, "z": 505.0}, "direction": 180.0},
                    "2": {"Id": 2, "monsterGroupId": 10, "m_kConfigIds": [150003],
                          "position": {"x": 410.0, "y": 0.0, "z": 510.0}, "direction": 180.0}
                },
                "m_kWorldMonsterSpawnGroups": {
                    "9": {"Id": 9, "m_bUseMaxMinRefreshId": false,
                          "genNumberRandomRange": {"x": 1.0}, "reSpawnTime": {"x": 7.0}},
                    "10": {"Id": 10, "m_bUseMaxMinRefreshId": false,
                           "genNumberRandomRange": {"x": 1.0}, "reSpawnTime": {"x": 7.0}}
                }
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            root.join("data/sceneeditor/map_c.json"),
            serde_json::to_vec(&serde_json::json!({
                "m_kBornPoints": [{"isDefault": true, "position": {"x": 600.0, "y": 0.0, "z": 700.0}, "direction": 0.0}],
                "kNpcList": {}
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            root.join("data/sceneeditor/map_script.json"),
            serde_json::to_vec(&serde_json::json!({
                "m_kBornPoints": [{"isDefault": true, "position": {"x": 116.1, "y": 0.0, "z": 72.8}, "direction": 0.0}],
                "m_kAllPoints": {
                    "20": {"position": {"x": 104.5, "y": 0.0, "z": 102.2}, "direction": 0.0}
                },
                "kNpcList": {}
            }))
            .unwrap(),
        )
        .unwrap();
        let data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
            root.join("data"),
        ))));
        assert_eq!(data.map(20222).spawn_groups.len(), 2);
        let (mut state, _) = checkpoint_state(roles, data).await;
        let (tx, rx) = mpsc::channel(256);
        state.sessions.get_mut(&1).unwrap().channel = ChannelHandle::test_channel(tx);
        (state, rx, cleanup)
    }

    async fn scripted_ride_state() -> (LoopState, mpsc::Receiver<ro3_net::Outbound>, TestRoot) {
        let (mut state, rx, cleanup) = dungeon_progress_state().await;
        let root = cleanup.0.clone();
        let update = |name: &str, value: serde_json::Value| {
            std::fs::write(
                root.join("data/config").join(name),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        };
        update(
            "DungeonConfig.json",
            serde_json::json!({
                "1000301": {"_iID":1000301,"_iDungeonType":1,"_iGamePlayType":6,"_iRoleCntLimit":1},
                "1000401": {"_iID":1000401,"_iDungeonType":1,"_iGamePlayType":6,"_iRoleCntLimit":1}
            }),
        );
        update(
            "DungeonQuestConfig.json",
            serde_json::json!({
                "1": {"_iID":1,"_iDungeonID":1000301,"_iQuestID":1},
                "3": {"_iID":3,"_iDungeonID":1000301,"_iQuestID":3},
                "4": {"_iID":4,"_iDungeonID":1000301,"_iQuestID":4},
                "5": {"_iID":5,"_iDungeonID":1000301,"_iQuestID":5}
            }),
        );
        update(
            "MapConfig.json",
            serde_json::json!({
                "1000301": {"_iID":1000301,"_kName":[2],"_kResSceneEditorName":"map_script","_iMapResourceID":501},
                "1000401": {"_iID":1000401,"_kName":[2],"_kResSceneEditorName":"map_script","_iMapResourceID":501}
            }),
        );
        update(
            "NPCConfig.json",
            serde_json::json!({
                "5300041": {"_iID":5300041,"_iNPCType":2,"_iLevel":30,"_iCamp":1,"_kName":[1],"_iInteractID":[5300028]},
                "5300005": {"_iID":5300005,"_iNPCType":2,"_iLevel":30,"_iCamp":1,"_kName":[1],"_iInteractID":[5300005,5300009,5300015],"_iNPCSubType":103,"_iSubTypeValue":1,"_iUnitID":500},
                "5300055": {"_iID":5300055,"_iNPCType":2,"_iLevel":30,"_iCamp":1,"_kName":[1],"_iInteractID":[5300010]}
            }),
        );
        update(
            "UnitConfig.json",
            serde_json::json!({"500": {"_iID":500,"_fSpeed":500.0}}),
        );
        update(
            "NPCInteractConfig.json",
            serde_json::json!({
                "5300005": {"_iID":5300005,"_iStatusID":3,"_iStatusLocation":1,"_iEXECAction":[210,5300005]},
                "5300015": {"_iID":5300015,"_iStatusID":3,"_iStatusLocation":2},
                "5300009": {"_iID":5300009,"_iEXECAction":[210,5300009]},
                "5300028": {"_iID":5300028,"_iEXECAction":[210,5300028]},
                "5300010": {"_iID":5300010,"_iEXECAction":[210,5300010]}
            }),
        );
        update(
            "GameplayStatusConfig.json",
            serde_json::json!({"3": {"_iID":3,"_iStatusType":3}}),
        );
        update(
            "VehicleConfig.json",
            serde_json::json!({"1": {"_iID":1,"_kSeats":[5300005,5300006]}}),
        );
        update(
            "VehicleSeatConfig.json",
            serde_json::json!({
                "5300005": {"_iID":5300005,"_iType":0,"_iChange3C":9,"_kGameplayBtnId":[26]},
                "5300006": {"_iID":5300006,"_iType":1,"_iChange3C":10,"_kGameplayBtnId":[26]}
            }),
        );
        update(
            "GameplayStatusButtonConfig.json",
            serde_json::json!({
                "26": {"_iID":26,"_iButtonFuncType":0,"_kAction":[[5004]]}
            }),
        );
        update(
            "ActionConfig.json",
            serde_json::json!({"5004": {"_iID":5004,"_iFunctionName":"QuitStatus"}}),
        );
        update(
            "BuffConfig.json",
            serde_json::json!({
                "5301401": {"_iID":5301401,"_iBuffID":53014,"_iTime":60000},
                "5365201": {"_iID":5365201,"_iBuffID":53652,"_iTime":60000},
                "5365301": {"_iID":5365301,"_iBuffID":53653,"_iTime":60000},
                "5365401": {"_iID":5365401,"_iBuffID":53654,"_iTime":60000}
            }),
        );
        std::fs::write(
            root.join("data/sceneeditor/map_script.json"),
            serde_json::to_vec(&serde_json::json!({
                "m_kBornPoints": [{"isDefault":true,"position":{"x":0.0,"y":0.0,"z":0.0},"direction":0.0}],
                "m_kAllPoints": {
                    "23": {"position":{"x":0.0,"y":0.0,"z":5.0},"direction":0.0},
                    "29": {"position":{"x":0.0,"y":0.0,"z":0.0},"direction":0.0},
                    "27": {"position":{"x":5.0,"y":0.0,"z":5.0},"direction":0.0},
                    "31": {"position":{"x":25.0,"y":0.0,"z":0.0},"direction":90.0}
                },
                "m_kGuidePoints": {
                    "26": {"pointList":[{"x":0.0,"y":0.0,"z":0.0},{"x":1.0,"y":0.0,"z":0.0}]},
                    "33": {"pointList":[{"x":0.0,"y":0.0,"z":0.0},{"x":1.0,"y":0.0,"z":0.0}]},
                    "34": {"pointList":[{"x":0.0,"y":0.0,"z":0.0},{"x":1.0,"y":0.0,"z":0.0}]},
                    "35": {"pointList":[{"x":0.0,"y":0.0,"z":0.0},{"x":10.0,"y":0.0,"z":0.0}]},
                    "36": {"pointList":[{"x":10.0,"y":0.0,"z":0.0},{"x":30.0,"y":0.0,"z":0.0}]}
                },
                "m_kRegins": {
                    "31": {"center":{"x":25.0,"y":0.0,"z":0.0},"width":4.0,"length":4.0,"shapeType":2,"direction":0.0}
                },
                "kNpcList": {}
            }))
            .unwrap(),
        )
        .unwrap();
        state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
            root.join("data"),
        ))));
        state.config.walk_check = WalkCheck::Enforce;
        (state, rx, cleanup)
    }

    fn install_scripted_ride_step(state: &mut LoopState, step_index: usize) -> u64 {
        const INSTANCE: i64 = 9100;
        let scene = state
            .dungeon_rt
            .scripted_catalog
            .get(1000301)
            .unwrap()
            .clone();
        state.instance_scripts.insert(
            INSTANCE,
            InstanceScript {
                scene,
                step: step_index,
                seen: HashSet::new(),
                hold_until: None,
                step_generation: 0,
                step_started: false,
                actors: scripted::SceneActors::new(),
            },
        );
        {
            let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
            role.scene = 1000301;
            role.row.scene_entry = 1000301;
            role.instance_id = INSTANCE;
            role.scene_loading = false;
            role.pos = [1.0, 0.0, 0.0];
            role.face = 90.0;
        }
        state.scenes.entry(1000301).or_default().insert(1);
        state.start_script_step(INSTANCE);
        state.instance_scripts[&INSTANCE]
            .actors
            .active()
            .iter()
            .find(|actor| actor.npc() == 5300005)
            .unwrap()
            .uid
    }

    #[tokio::test]
    async fn deniro_script_admits_with_ride_drive_and_continuation() {
        let (state, _rx, _cleanup) = scripted_ride_state().await;
        let scene = state.dungeon_rt.scripted_catalog.get(1000301).unwrap();
        assert!(state.validate_scripted_scene(scene));
        assert_eq!(scene.continues_to, 1000401);
        assert_eq!(scene.continue_after_ms(), 3_000);
    }

    #[tokio::test]
    async fn scripted_alone_ride_clears_buffs_moves_and_reshows_carrier() {
        const INSTANCE: i64 = 9100;
        let (mut state, mut rx, _cleanup) = scripted_ride_state().await;
        let old_uid = install_scripted_ride_step(&mut state, 2);
        assert!(state.instance_scripts[&INSTANCE]
            .actors
            .active()
            .iter()
            .any(|actor| { actor.uid == old_uid && actor.buffs.contains(&5365301) }));
        let _ = chat_outputs(&mut rx);
        state
            .instance_scripts
            .get_mut(&INSTANCE)
            .unwrap()
            .seen
            .insert(0);
        state.advance_script_instance_with_carrier(INSTANCE, Some(old_uid), false);
        assert!(state.scripted_rides.contains_key(&INSTANCE));
        assert!(state.instance_scripts[&INSTANCE]
            .actors
            .active()
            .iter()
            .find(|actor| actor.uid == old_uid)
            .unwrap()
            .buffs
            .is_empty());
        {
            let run = state.scripted_rides.get_mut(&INSTANCE).unwrap();
            run.start_at_ms = 0;
            run.duration_ms = 1_000;
            run.due_at_ms = 0;
        }
        state.advance_scripted_rides(crate::now_ms());
        assert_eq!(state.instance_scripts[&INSTANCE].step, 3);
        assert!(state.instance_scripts[&INSTANCE].actors.is_retired(old_uid));
        let shown = state.instance_scripts[&INSTANCE]
            .actors
            .active()
            .iter()
            .find(|actor| actor.npc() == 5300005)
            .unwrap();
        assert_ne!(shown.uid, old_uid);
        assert_eq!(
            state.instance_scripts[&INSTANCE]
                .actors
                .placement(shown.uid)
                .unwrap()
                .pos,
            [10.0, 0.0, 0.0]
        );
    }

    #[tokio::test]
    async fn scripted_drive_syncs_seat_holds_exit_samples_region_and_continues() {
        const INSTANCE: i64 = 9100;
        let (mut state, mut rx, _cleanup) = scripted_ride_state().await;
        let actor_uid = install_scripted_ride_step(&mut state, 3);
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        let _ = chat_outputs(&mut rx);
        state.npc_interact(
            1,
            &NpcInteractionReq {
                npc_uid: actor_uid as i64,
                interaction_id: 5300005,
                pos: Some(Vec3 {
                    x: 1.0,
                    y: 0.0,
                    z: 0.0,
                }),
                scene_config_id: 1000301,
                target_scene_entry: 0,
                timestamp: 1,
                ..Default::default()
            }
            .encode_to_vec(),
        );
        let frames = chat_outputs(&mut rx);
        assert!(frames.iter().any(|(id, body)| {
            *id == msg_id::NPC_INTERACTION
                && NpcInteractionRsp::decode(body.as_slice()).is_ok_and(|reply| reply.result == 0)
        }));
        assert!(state.scripted_ride_seats.contains_key(&1));
        assert!(frames.iter().any(|(id, body)| {
            *id == war_projectiles::MSG_INTERACT_CHANGE_NTF
                && InteractChangeNtf::decode(body.as_slice()).is_ok_and(|notice| {
                    notice.data_info.is_some_and(|info| {
                        info.e_type == ro3_proto::romsg::interact_info::EState::Vehicle as i32
                            && info.active_obj_id == actor_uid as i64
                    })
                })
        }));
        assert!(frames.iter().any(|(id, body)| {
            *id == war_vehicles::MSG_CHANGE_3C_NTF
                && Change3CNtf::decode(body.as_slice()).is_ok_and(|notice| notice.cfg_id == 9)
        }));
        assert!(frames.iter().any(|(id, body)| {
            *id == 31036
                && AoIInfoTotal::decode(body.as_slice()).is_ok_and(|info| {
                    info.ao_i_tick_ms == 50
                        && info.aoi_data.len() == 2
                        && info.aoi_data[1].carry_info.as_ref().is_some_and(|carry| {
                            carry.add_carries.len() == 1
                                && carry.add_carries[0].id == role_id as u64
                                && carry.add_carries[0].carry_slot == 0
                        })
                })
        }));
        assert_eq!(
            state.scripted_rides[&INSTANCE].phase,
            scripted_rides::RidePhase::Driving
        );
        state.start_script_step(INSTANCE);
        assert!(state.scripted_rides.contains_key(&INSTANCE));
        assert!(state.scripted_ride_holds(1));

        let refused = UseInteractActionReq {
            button_id: 26,
            ..Default::default()
        };
        assert!(state.scripted_ride_action(1, &refused.encode_to_vec()));
        assert!(chat_outputs(&mut rx).iter().any(|(id, body)| {
            *id == war_vehicles::MSG_USE_INTERACT_ACTION
                && UseInteractActionRes::decode(body.as_slice())
                    .is_ok_and(|reply| reply.result != 0)
        }));
        assert!(state.scripted_ride_seats.contains_key(&1));

        state.walk(
            1,
            &WalkReq {
                pos: Some(Vec3 {
                    x: 30.0,
                    y: 0.0,
                    z: 0.0,
                }),
                dir: 90.0,
                face: 90.0,
                speed_rate: 1.0,
                ..Default::default()
            }
            .encode_to_vec(),
        );
        assert_eq!(
            state.sessions[&1].role.as_ref().unwrap().pos,
            [30.0, 0.0, 0.0]
        );
        assert!(!state.scripted_ride_seats.contains_key(&1));
        assert_eq!(
            state.scripted_rides[&INSTANCE].phase,
            scripted_rides::RidePhase::ExitHold
        );
        state.scripted_rides.get_mut(&INSTANCE).unwrap().due_at_ms = 0;
        state.advance_scripted_rides(crate::now_ms());
        assert_eq!(state.instance_scripts[&INSTANCE].step, 4);
        let continuation = state.dungeon_rt.scripted_mechanics.continuations[&INSTANCE];
        assert_eq!(continuation.from_scene, 1000301);
        assert_eq!(continuation.to_scene, 1000401);
        assert!(continuation.due_at_ms >= crate::now_ms() + 2_900);
        assert!(!state.pending_dungeon_completions.contains(&INSTANCE));
    }

    #[tokio::test]
    async fn scripted_vehicle_seat_change_and_driver_face_sync() {
        const INSTANCE: i64 = 9100;
        let (mut state, mut rx, _cleanup) = scripted_ride_state().await;
        let actor_uid = install_scripted_ride_step(&mut state, 3);
        assert!(state.board_scripted_ride(1, INSTANCE, actor_uid, 5300005));
        state
            .instance_scripts
            .get_mut(&INSTANCE)
            .unwrap()
            .seen
            .insert(0);
        state.advance_script_instance_with_carrier(INSTANCE, Some(actor_uid), false);
        let _ = chat_outputs(&mut rx);

        let change = ChangeVehicleSeatReq { seat_idx: 1 };
        assert!(state.scripted_ride_change_seat(1, &change.encode_to_vec()));
        let frames = chat_outputs(&mut rx);
        assert!(frames.iter().any(|(id, body)| {
            *id == war_vehicles::MSG_CHANGE_VEHICLE_SEAT
                && ChangeVehicleSeatRes::decode(body.as_slice())
                    .is_ok_and(|reply| reply.result == 0 && reply.seat_idx == 1)
        }));
        assert!(frames.iter().any(|(id, body)| {
            *id == war_vehicles::MSG_CHANGE_3C_NTF
                && Change3CNtf::decode(body.as_slice()).is_ok_and(|notice| notice.cfg_id == 10)
        }));

        let face = SyncVehicleReq { face: 180.0 };
        assert!(state.scripted_ride_sync_face(1, &face.encode_to_vec()));
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().face, 90.0);
        let change = ChangeVehicleSeatReq { seat_idx: 0 };
        assert!(state.scripted_ride_change_seat(1, &change.encode_to_vec()));
        let _ = chat_outputs(&mut rx);
        assert!(state.scripted_ride_sync_face(1, &face.encode_to_vec()));
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().face, 180.0);
        assert_eq!(
            state.instance_scripts[&INSTANCE]
                .actors
                .placement(actor_uid)
                .unwrap()
                .face,
            180.0
        );
    }

    #[tokio::test]
    async fn scripted_ride_cleanup_releases_seat_and_runtime() {
        const INSTANCE: i64 = 9100;
        let (mut state, mut rx, _cleanup) = scripted_ride_state().await;
        let actor_uid = install_scripted_ride_step(&mut state, 3);
        assert!(state.board_scripted_ride(1, INSTANCE, actor_uid, 5300005));
        state
            .instance_scripts
            .get_mut(&INSTANCE)
            .unwrap()
            .seen
            .insert(0);
        state.advance_script_instance_with_carrier(INSTANCE, Some(actor_uid), false);
        assert!(state.scripted_rides.contains_key(&INSTANCE));
        let _ = chat_outputs(&mut rx);
        state.cleanup_instance_monsters(INSTANCE);
        assert!(!state.scripted_ride_seats.contains_key(&1));
        assert!(!state.scripted_rides.contains_key(&INSTANCE));
        assert!(!state.instance_scripts.contains_key(&INSTANCE));
        assert!(chat_outputs(&mut rx).iter().any(|(id, body)| {
            *id == war_projectiles::MSG_INTERACT_CHANGE_NTF
                && InteractChangeNtf::decode(body.as_slice()).is_ok_and(|notice| {
                    notice.data_info.is_some_and(|info| {
                        info.e_type == ro3_proto::romsg::interact_info::EState::Idle as i32
                    })
                })
        }));
    }

    fn dungeon_sync(outputs: &[(u32, Vec<u8>)]) -> ro3_proto::romsg::DbMultiDungeonInfoIncrement {
        let (_, body) = outputs
            .iter()
            .rev()
            .find(|(id, _)| *id == msg_id::DUNGEON_SYNC)
            .unwrap();
        ro3_proto::romsg::DbMultiDungeonInfoIncrement::decode(body.as_slice()).unwrap()
    }

    #[tokio::test]
    async fn scripted_guide_ways_sync_base_step_changes_and_clear() {
        const INSTANCE: i64 = 7001;
        let (mut state, mut rx, cleanup) = dungeon_progress_state().await;
        let root = cleanup.0.clone();
        let path = root.join("data/sceneeditor/map_script.json");
        let mut document: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        document["m_kGuidePoints"] = serde_json::json!({
            "25": {"pointList": [{"x":1.0,"y":0.0,"z":2.0},{"x":3.0,"y":0.0,"z":4.0}]},
            "33": {"pointList": [{"x":5.0,"y":0.0,"z":6.0},{"x":7.0,"y":0.0,"z":8.0}]}
        });
        std::fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();
        state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
            root.join("data"),
        ))));
        assert_eq!(state.world_data.map(1011301).guide_routes, vec![25, 33]);

        let step = |routes| scripted::ScriptedStep {
            quest: 1,
            stage: "guide".into(),
            story: 0,
            complete: vec![scripted::Trigger {
                kind: scripted::TriggerKind::Point,
                id: 20,
                radius: 1.0,
                interaction: false,
            }],
            ignore: Vec::new(),
            actors: Vec::new(),
            companions: Vec::new(),
            teleport_after: 0,
            fight: Vec::new(),
            mechanics: scripted::StepMechanics {
                guides: routes,
                ..Default::default()
            },
            all: false,
            hold_after_ms: 0,
        };
        state.instance_scripts.insert(
            INSTANCE,
            InstanceScript {
                scene: scripted::ScriptedScene {
                    id: 1011301,
                    name: "guides".into(),
                    steps: vec![step(Some(vec![25])), step(Some(Vec::new()))],
                    continues_to: 0,
                },
                step: 0,
                seen: HashSet::new(),
                hold_until: None,
                step_generation: 0,
                step_started: false,
                actors: scripted::SceneActors::new(),
            },
        );
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .instance_id = INSTANCE;

        let base = state.scripted_base_info(1011301, INSTANCE).unwrap();
        assert_eq!(base.stage, 1);
        assert_eq!(base.vars[0].var_id, scripted::GUIDE_WAY_VAR);
        assert_eq!(base.vars[0].vi64, vec![25]);

        let _ = chat_outputs(&mut rx);
        state.start_script_step(INSTANCE);
        let outputs = chat_outputs(&mut rx);
        let event = outputs
            .iter()
            .rev()
            .find(|(id, _)| *id == msg_id::DUNGEON_EVENT)
            .map(|(_, body)| DungeonEventNotify::decode(body.as_slice()).unwrap())
            .unwrap();
        assert_eq!(
            event.event_type,
            ro3_proto::romsg::DungeonEventType::DungeonEventDungeonVarChange as i32
        );
        assert_eq!(event.vars[0].var_id, scripted::GUIDE_WAY_VAR);
        assert_eq!(event.vars[0].vi64, vec![25]);

        state
            .instance_scripts
            .get_mut(&INSTANCE)
            .unwrap()
            .seen
            .insert(0);
        state.advance_script_instance(INSTANCE);
        let outputs = chat_outputs(&mut rx);
        let event = outputs
            .iter()
            .rev()
            .find(|(id, _)| *id == msg_id::DUNGEON_EVENT)
            .map(|(_, body)| DungeonEventNotify::decode(body.as_slice()).unwrap())
            .unwrap();
        assert!(event.vars[0].vi64.is_empty());

        state
            .instance_scripts
            .get_mut(&INSTANCE)
            .unwrap()
            .seen
            .insert(0);
        state.advance_script_instance(INSTANCE);
        let outputs = chat_outputs(&mut rx);
        let event = outputs
            .iter()
            .rev()
            .find(|(id, _)| *id == msg_id::DUNGEON_EVENT)
            .map(|(_, body)| DungeonEventNotify::decode(body.as_slice()).unwrap())
            .unwrap();
        assert_eq!(event.stage_num, 2);
        assert_eq!(event.vars[0].var_id, scripted::GUIDE_WAY_VAR);
        assert!(event.vars[0].vi64.is_empty());
        assert!(state.pending_dungeon_completions.contains(&INSTANCE));

        // Scenes without per-step guides retain upstream's all-routes default.
        for step in &mut state
            .instance_scripts
            .get_mut(&INSTANCE)
            .unwrap()
            .scene
            .steps
        {
            step.mechanics.guides = None;
        }
        state.completed_instances.insert(INSTANCE);
        let settled = state.scripted_base_info(1011301, INSTANCE).unwrap();
        assert!(settled.vars[0].vi64.is_empty());
        state.completed_instances.remove(&INSTANCE);
        state.instance_scripts.get_mut(&INSTANCE).unwrap().step = 0;
        let active = state.scripted_base_info(1011301, INSTANCE).unwrap();
        assert_eq!(active.vars[0].vi64, vec![25, 33]);
    }

    #[tokio::test]
    async fn maya_script_admits_with_authored_guide_routes() {
        let (mut state, _rx, cleanup) = dungeon_progress_state().await;
        let root = cleanup.0.clone();
        let update = |name: &str, mutate: &dyn Fn(&mut serde_json::Value)| {
            let path = root.join("data/config").join(name);
            let mut value: serde_json::Value = std::fs::read(&path)
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or_else(|| serde_json::json!({}));
            mutate(&mut value);
            std::fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
        };
        update("DungeonConfig.json", &|value| {
            value["1000401"] = serde_json::json!({"_iID":1000401,"_iRoleCntLimit":1});
        });
        update("DungeonQuestConfig.json", &|value| {
            for (index, id) in (1..=5).enumerate() {
                value[id.to_string()] = serde_json::json!({
                    "_iID":id,"_iDungeonID":1000401,"_iQuestID":index + 1
                });
            }
        });
        update("MapConfig.json", &|value| {
            value["1000401"] = serde_json::json!({
                "_iID":1000401,"_kName":[2],"_kResSceneEditorName":"map_maya","_iMapResourceID":501
            });
        });
        update("NPCConfig.json", &|value| {
            for id in [5300006, 5300056, 5300026, 5300052] {
                value[id.to_string()] = serde_json::json!({
                    "_iID":id,"_iNPCType":if id == 5300006 {1}else{2},"_iLevel":30,
                    "_iAttribute":9002,"_iAI":20000001,"_iCamp":2,"_iElement":3,
                    "_iRace":1,"_iSize":1,"_iDrop":900
                });
            }
        });
        update("BuffConfig.json", &|value| {
            value["5301401"] = serde_json::json!({"_iID":5301401,"_iBuffID":53014,"_iTime":60000});
        });
        std::fs::write(
            root.join("data/sceneeditor/map_maya.json"),
            serde_json::to_vec(&serde_json::json!({
                "m_kBornPoints":[{"isDefault":true,"position":{"x":0.0,"y":0.0,"z":0.0},"direction":0.0}],
                "m_kAllPoints":{
                    "21":{"position":{"x":10.0,"y":0.0,"z":10.0},"direction":0.0},
                    "26":{"position":{"x":20.0,"y":0.0,"z":20.0},"direction":0.0},
                    "32":{"position":{"x":30.0,"y":0.0,"z":30.0},"direction":0.0},
                    "34":{"position":{"x":40.0,"y":0.0,"z":40.0},"direction":0.0}
                },
                "m_kGuidePoints":{
                    "25":{"pointList":[{"x":0.0,"y":0.0,"z":0.0},{"x":30.0,"y":0.0,"z":30.0}]},
                    "33":{"pointList":[{"x":20.0,"y":0.0,"z":20.0},{"x":40.0,"y":0.0,"z":40.0}]}
                },
                "kNpcList":{}
            }))
            .unwrap(),
        )
        .unwrap();
        state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
            root.join("data"),
        ))));
        let mut scene = state
            .dungeon_rt
            .scripted_catalog
            .get(1000401)
            .unwrap()
            .clone();
        assert!(state.validate_scripted_scene(&scene));
        assert_eq!(state.scripted_guide_ways(&scene, 1, false), Some(vec![25]));
        assert_eq!(state.scripted_guide_ways(&scene, 4, false), Some(vec![33]));
        assert_eq!(state.scripted_guide_ways(&scene, 5, true), Some(Vec::new()));

        scene.steps[1].mechanics.guides = Some(vec![999]);
        assert!(!state.validate_scripted_scene(&scene));
    }

    #[tokio::test]
    async fn airship_script_admits_with_cannons_and_patrols() {
        let (mut state, _rx, cleanup) = dungeon_progress_state().await;
        let root = cleanup.0.clone();
        let update = |name: &str, mutate: &dyn Fn(&mut serde_json::Value)| {
            let path = root.join("data/config").join(name);
            let mut value: serde_json::Value = std::fs::read(&path)
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or_else(|| serde_json::json!({}));
            mutate(&mut value);
            std::fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
        };
        update("DungeonConfig.json", &|value| {
            value["1000501"] =
                serde_json::json!({"_iID":1000501,"_iRoleCntLimit":1,"_iLimitTime":60000});
        });
        update("DungeonQuestConfig.json", &|value| {
            for id in 1..=6 {
                value[id.to_string()] = serde_json::json!({
                    "_iID":id,"_iDungeonID":1000501,"_iQuestID":id
                });
            }
        });
        update("MapConfig.json", &|value| {
            value["1000501"] = serde_json::json!({
                "_iID":1000501,"_kName":[2],"_kResSceneEditorName":"map_airship","_iMapResourceID":501
            });
        });
        update("BuffConfig.json", &|value| {
            value["5364501"] = serde_json::json!({"_iID":5364501,"_iBuffID":53645,"_iTime":60000});
        });
        update("NPCConfig.json", &|value| {
            for npc in [
                5300022, 5300031, 5300032, 5300033, 5300034, 5300035, 5300038, 5300061, 5300062,
                5300063, 5300064, 5300065,
            ] {
                value[npc.to_string()] = serde_json::json!({
                    "_iID":npc,"_iNPCType":2,"_iLevel":30,"_iInteractID":[5300006]
                });
            }
            for npc in [
                5300015, 5300018, 5300042, 5300043, 5300044, 5300045, 5300046, 5300047, 5300048,
                5300049, 5300050, 5300053,
            ] {
                value[npc.to_string()] = serde_json::json!({
                    "_iID":npc,"_iNPCType":1,"_iLevel":20,"_iAttribute":9002,
                    "_iAI":20000001,"_iCamp":2,"_iElement":3,"_iRace":1,"_iSize":1,"_iDrop":900
                });
            }
        });
        update("NPCInteractConfig.json", &|value| {
            value["5300006"] = serde_json::json!({"_iID":5300006,"_iStatusID":12});
            for interaction in [
                5300031, 5300032, 5300033, 5300034, 5300048, 5300049, 5300050, 5300051, 5300052,
            ] {
                value[interaction.to_string()] = serde_json::json!({"_iID":interaction});
            }
        });
        update("GameplayStatusConfig.json", &|value| {
            value["12"] = serde_json::json!({"_iID":12,"_iStatusType":10});
        });
        update("GameplayStatusButtonConfig.json", &|value| {
            value["28"] = serde_json::json!({"_iID":28,"_iButtonFuncType":0,"_kAction":[["5004"]]});
        });
        update("ActionConfig.json", &|value| {
            value["5004"] = serde_json::json!({"_iID":5004,"_iFunctionName":"QuitStatus"});
        });
        update("SkillConfig.json", &|value| {
            value["5353001"] = serde_json::json!({
                "_iID":5353001,"_iSkillID":5353001,"_iBasicType":1,"_iCD":500,
                "_iActionTime":500,"_iDistanceMax":10000,"_iDmgType":1,"_kDamageParam1":[3000]
            });
        });
        let mut points = serde_json::Map::new();
        for (index, point) in [
            22, 24, 40, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 52, 54, 55, 56, 57, 58,
        ]
        .into_iter()
        .enumerate()
        {
            points.insert(
                point.to_string(),
                serde_json::json!({
                    "position":{"x":index as f32 * 5.0,"y":0.0,"z":index as f32 * 5.0},
                    "direction":0.0
                }),
            );
        }
        std::fs::write(
            root.join("data/sceneeditor/map_airship.json"),
            serde_json::to_vec(&serde_json::json!({
                "m_kBornPoints":[{"isDefault":true,"position":{"x":0.0,"y":0.0,"z":0.0},"direction":0.0}],
                "m_kAllPoints":points,
                "kPatrolList":[
                    {"id":97,"pathPoints":[[100.0,20.0,100.0],[110.0,20.0,110.0],[120.0,20.0,120.0]]},
                    {"id":95,"pathPoints":[[130.0,20.0,130.0],[140.0,20.0,140.0]]},
                    {"id":96,"pathPoints":[[150.0,20.0,150.0],[160.0,20.0,160.0]]}
                ],
                "kNpcList":{}
            }))
            .unwrap(),
        )
        .unwrap();
        state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
            root.join("data"),
        ))));
        let scene = state
            .dungeon_rt
            .scripted_catalog
            .get(1000501)
            .unwrap()
            .clone();
        assert!(state.validate_scripted_scene(&scene));
        assert_eq!(state.world_data.map(1000501).patrol_paths.len(), 3);

        let mut missing_route = scene.clone();
        missing_route.steps[1].fight[0].route = Some(999);
        assert!(!state.validate_scripted_scene(&missing_route));
        let mut missing_cannon_actor = scene.clone();
        missing_cannon_actor.steps[1].actors.clear();
        assert!(!state.validate_scripted_scene(&missing_cannon_actor));
    }

    #[tokio::test]
    async fn scripted_cannon_boards_fires_and_tracks_patrol_ship_progress() {
        const INSTANCE: i64 = 7002;
        let (mut state, mut rx, cleanup) = dungeon_progress_state().await;
        let root = cleanup.0.clone();
        let update = |name: &str, mutate: &dyn Fn(&mut serde_json::Value)| {
            let path = root.join("data/config").join(name);
            let mut value: serde_json::Value = std::fs::read(&path)
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or_else(|| serde_json::json!({}));
            mutate(&mut value);
            std::fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
        };
        update("NPCConfig.json", &|value| {
            value["5300022"] = serde_json::json!({
                "_iID":5300022,"_iNPCType":2,"_iLevel":30,"_iInteractID":[5300006]
            });
        });
        update("NPCInteractConfig.json", &|value| {
            value["5300006"] = serde_json::json!({"_iID":5300006,"_iStatusID":12});
        });
        update("GameplayStatusConfig.json", &|value| {
            value["12"] = serde_json::json!({"_iID":12,"_iStatusType":10});
        });
        update("GameplayStatusButtonConfig.json", &|value| {
            value["28"] = serde_json::json!({"_iID":28,"_iButtonFuncType":0,"_kAction":[["5004"]]});
        });
        update("ActionConfig.json", &|value| {
            value["5004"] = serde_json::json!({"_iID":5004,"_iFunctionName":"QuitStatus"});
        });
        update("SkillConfig.json", &|value| {
            value["5353001"] = serde_json::json!({
                "_iID":5353001,"_iSkillID":5353001,"_iBasicType":1,"_iCD":500,
                "_iActionTime":500,"_iDistanceMax":10000,"_iDmgType":1,"_kDamageParam1":[3000]
            });
        });
        let path = root.join("data/sceneeditor/map_script.json");
        let mut document: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        document["kPatrolList"] = serde_json::json!([
            {"id":97,"pathPoints":[[100.0,20.0,100.0],[110.0,20.0,110.0],[120.0,20.0,120.0]]}
        ]);
        std::fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();
        state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
            root.join("data"),
        ))));
        state.instance_scripts.insert(
            INSTANCE,
            InstanceScript {
                scene: scripted::ScriptedScene {
                    id: 1011301,
                    name: "cannon".into(),
                    steps: vec![scripted::ScriptedStep {
                        quest: 1,
                        stage: "cannon".into(),
                        story: 0,
                        complete: Vec::new(),
                        ignore: Vec::new(),
                        actors: vec![scripted::SceneActor {
                            npc: 5300022,
                            point: 20,
                            buffs: Vec::new(),
                            offset: [0.0, 0.0],
                            companion: false,
                        }],
                        companions: Vec::new(),
                        teleport_after: 0,
                        fight: vec![scripted::FightSpawn {
                            npc: 150003,
                            point: 0,
                            route: Some(97),
                        }],
                        mechanics: scripted::StepMechanics {
                            cannon: Some(scripted::Cannon {
                                interaction: 5300006,
                                fire: 5353001,
                            }),
                            ..Default::default()
                        },
                        all: false,
                        hold_after_ms: 0,
                    }],
                    continues_to: 0,
                },
                step: 0,
                seen: HashSet::new(),
                hold_until: None,
                step_generation: 0,
                step_started: false,
                actors: scripted::SceneActors::new(),
            },
        );
        {
            let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
            role.scene = 1011301;
            role.instance_id = INSTANCE;
            role.scene_loading = false;
            role.pos = [104.5, 0.0, 102.2];
        }
        state.start_script_step(INSTANCE);
        let actor_uid = state.instance_scripts[&INSTANCE].actors.active()[0].uid as i64;
        let ship_uid = state
            .monsters
            .values()
            .find(|unit| unit.instance_id == INSTANCE)
            .unwrap()
            .uid;
        assert!(state.scripted_flights.contains_key(&ship_uid));
        assert!(state.monsters[&ship_uid].scripted_idle);
        assert!(state.entity_always_visible(1011301, INSTANCE, aoi::Entity::Monster(ship_uid)));
        state.advance_scripted_flights(crate::now_ms() + 20_000);
        state.advance_scripted_flights(crate::now_ms() + 40_000);
        assert_eq!(state.monsters[&ship_uid].pos, [120.0, 20.0, 120.0]);

        let _ = chat_outputs(&mut rx);
        let request = NpcInteractionReq {
            npc_uid: actor_uid,
            interaction_id: 5300006,
            ..Default::default()
        };
        state.npc_interact(1, &request.encode_to_vec());
        assert!(state.scripted_cannons.contains_key(&1));
        let outputs = chat_outputs(&mut rx);
        assert!(outputs.iter().any(|(id, _)| *id == msg_id::NPC_INTERACTION));
        assert!(outputs.iter().any(|(id, _)| {
            *id == war_projectiles::MSG_INTERACT_CHANGE_NTF
                && ro3_proto::romsg::InteractChangeNtf::decode(
                    outputs
                        .iter()
                        .find(|(candidate, _)| candidate == id)
                        .unwrap()
                        .1
                        .as_slice(),
                )
                .unwrap()
                .data_info
                .unwrap()
                .e_type
                    == ro3_proto::romsg::interact_info::EState::UpperCannon as i32
        }));

        assert!(state.scripted_cannon_action(
            1,
            &ro3_proto::romsg::UseInteractActionReq {
                button_id: 28,
                ..Default::default()
            }
            .encode_to_vec(),
        ));
        assert!(!state.scripted_cannons.contains_key(&1));
        state.npc_interact(1, &request.encode_to_vec());
        assert!(state.scripted_cannons.contains_key(&1));

        let _ = chat_outputs(&mut rx);
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        state.cast_skill(
            1,
            &CastSkillReq {
                skill_id: 5353001,
                op_unit_id: role_id,
                targets_id: vec![999_999],
                target_pos: Some(ro3_proto::romsg::Vec3 {
                    x: 300.0,
                    y: 240.0,
                    z: 450.0,
                }),
                ..Default::default()
            }
            .encode_to_vec(),
        );
        assert!(state.pending_swings.is_empty());
        let outputs = chat_outputs(&mut rx);
        assert!(outputs.iter().any(|(id, body)| {
            *id == msg_id::USE_SKILL
                && ro3_proto::romsg::CastSkillRsp::decode(body.as_slice())
                    .unwrap()
                    .result
                    == 0
        }));

        assert!(state.scripted_cannon_action(
            1,
            &ro3_proto::romsg::UseInteractActionReq {
                button_id: 28,
                ..Default::default()
            }
            .encode_to_vec(),
        ));
        state.npc_interact(1, &request.encode_to_vec());
        let _ = chat_outputs(&mut rx);
        state.cast_skill(
            1,
            &CastSkillReq {
                skill_id: 5353001,
                op_unit_id: role_id,
                targets_id: vec![999_999],
                ..Default::default()
            }
            .encode_to_vec(),
        );
        let outputs = chat_outputs(&mut rx);
        assert!(outputs.iter().any(|(id, body)| {
            *id == msg_id::USE_SKILL
                && ro3_proto::romsg::CastSkillRsp::decode(body.as_slice())
                    .unwrap()
                    .result
                    == 3012
        }));

        {
            let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
            role.skill_cds.clear();
            role.skill_mode_cds.clear();
            role.skill_cd_starts.clear();
            role.skill_mode_cd_starts.clear();
        }
        state.cast_skill(
            1,
            &CastSkillReq {
                skill_id: 5353001,
                op_unit_id: role_id,
                targets_id: vec![ship_uid],
                target_pos: Some(ro3_proto::romsg::Vec3 {
                    x: state.monsters[&ship_uid].pos[0],
                    y: state.monsters[&ship_uid].pos[1],
                    z: state.monsters[&ship_uid].pos[2],
                }),
                ..Default::default()
            }
            .encode_to_vec(),
        );
        assert_eq!(state.pending_swings.len(), 1);
        let outputs = chat_outputs(&mut rx);
        assert!(outputs.iter().any(|(id, body)| {
            *id == msg_id::USE_SKILL
                && ro3_proto::romsg::CastSkillRsp::decode(body.as_slice())
                    .unwrap()
                    .result
                    == 0
        }));

        state.kill_monster(ship_uid, crate::now_ms());
        let outputs = chat_outputs(&mut rx);
        assert!(outputs.iter().any(|(id, body)| {
            *id == msg_id::DUNGEON_BASE_INFO
                && ro3_proto::romsg::DungeonBaseInfoNotify::decode(body.as_slice())
                    .unwrap()
                    .vars
                    .iter()
                    .any(|var| var.var_id == 10003 && var.vi64 == vec![1, 1])
        }));
        assert!(!state.scripted_cannons.contains_key(&1));
        assert!(!state.scripted_flights.contains_key(&ship_uid));
        assert!(state.pending_dungeon_completions.contains(&INSTANCE));
    }

    #[tokio::test]
    async fn dungeon_progress_sync_position_guide_and_corruption_policy() {
        let (mut state, mut rx, _cleanup) = dungeon_progress_state().await;
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        state.send_dungeon_sync(1).await;
        let outputs = chat_outputs(&mut rx);
        let sync = dungeon_sync(&outputs);
        assert!(sync.sync_all_mark);
        assert_eq!(sync.job_position, Some(0));
        assert!(sync.dungeon_info.contains_key(&100));
        assert!(sync.multi_dungeon_unlock_index.contains_key(&100));

        state
            .dungeon_set_job_position(
                1,
                &MultiDungeonSetJobPositionReq { job_position: 11 }.encode_to_vec(),
            )
            .await
            .unwrap();
        let outputs = chat_outputs(&mut rx);
        let (_, body) = outputs
            .iter()
            .find(|(id, _)| *id == msg_id::DUNGEON_SET_JOB_POSITION)
            .unwrap();
        assert_eq!(
            MultiDungeonSetJobPositionResp::decode(body.as_slice())
                .unwrap()
                .result,
            0
        );
        assert_eq!(dungeon_sync(&outputs).job_position, Some(11));
        let raw = state
            .roles
            .load_dungeon_state(role_id)
            .await
            .unwrap()
            .unwrap();
        assert!(String::from_utf8_lossy(&raw).contains("\"JobPosition\":11"));

        state
            .dungeon_set_job_position(
                1,
                &MultiDungeonSetJobPositionReq { job_position: 99 }.encode_to_vec(),
            )
            .await
            .unwrap();
        let outputs = chat_outputs(&mut rx);
        assert_eq!(outputs.len(), 1);
        let (_, body) = outputs.first().unwrap();
        assert_eq!(
            MultiDungeonSetJobPositionResp::decode(body.as_slice())
                .unwrap()
                .result,
            ERROR_PARAMETER
        );

        state
            .dungeon_set_guide(
                1,
                &MultiDungeonSetJobPositionGuideFlagReq { guide_flag: true }.encode_to_vec(),
            )
            .await
            .unwrap();
        let outputs = chat_outputs(&mut rx);
        let (_, body) = outputs
            .iter()
            .find(|(id, _)| *id == msg_id::DUNGEON_SET_GUIDE)
            .unwrap();
        let response = MultiDungeonSetJobPositionGuideFlagResp::decode(body.as_slice()).unwrap();
        assert_eq!(response.result, 0);
        assert!(response.guide_flag);
        assert_eq!(dungeon_sync(&outputs).first_setted, Some(true));

        state
            .roles
            .db()
            .write(|conn| {
                conn.execute_batch(
                    "CREATE TRIGGER reject_dungeon_state BEFORE UPDATE OF dungeon_state ON role
                     BEGIN SELECT RAISE(ABORT, 'injected dungeon state failure'); END;",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        state
            .dungeon_set_guide(
                1,
                &MultiDungeonSetJobPositionGuideFlagReq { guide_flag: false }.encode_to_vec(),
            )
            .await
            .unwrap();
        let outputs = chat_outputs(&mut rx);
        assert_eq!(outputs.len(), 1);
        let (_, body) = outputs.first().unwrap();
        let response = MultiDungeonSetJobPositionGuideFlagResp::decode(body.as_slice()).unwrap();
        assert_eq!(response.result, ERROR_PARAMETER);
        assert!(response.guide_flag);
        state
            .roles
            .db()
            .write(|conn| {
                conn.execute_batch("DROP TRIGGER reject_dungeon_state;")?;
                Ok(())
            })
            .await
            .unwrap();

        let raw = state
            .roles
            .load_dungeon_state(role_id)
            .await
            .unwrap()
            .unwrap();
        state
            .roles
            .save_dungeon_state(role_id, Some(raw.clone()), b"corrupt".to_vec())
            .await
            .unwrap();
        state.send_dungeon_sync(1).await;
        assert_eq!(dungeon_sync(&chat_outputs(&mut rx)).job_position, Some(0));
        assert_eq!(
            state.roles.load_dungeon_state(role_id).await.unwrap(),
            Some(b"corrupt".to_vec())
        );
    }

    #[tokio::test]
    async fn scripted_seek_tick_sends_ordered_1022_and_settles_only_on_win() {
        let (mut state, mut rx, cleanup) = dungeon_progress_state().await;
        let root = cleanup.0.clone();
        let mut editor: serde_json::Value = serde_json::from_slice(
            &std::fs::read(root.join("data/sceneeditor/map_a.json")).unwrap(),
        )
        .unwrap();
        editor["m_kAllPoints"] = serde_json::json!({
            "67": {"position": {"x": 1.0, "y": 2.0, "z": 3.0}, "direction": 0.0},
            "68": {"position": {"x": 6.0, "y": 2.0, "z": 3.0}, "direction": 0.0},
            "78": {"position": {"x": 30.0, "y": 2.0, "z": 3.0}, "direction": 0.0}
        });
        std::fs::write(
            root.join("data/sceneeditor/map_a.json"),
            serde_json::to_vec(&editor).unwrap(),
        )
        .unwrap();
        std::fs::write(
            root.join("data/config/ChatConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "5310005": {"_iID": 5310005}, "5310006": {"_iID": 5310006},
                "5310007": {"_iID": 5310007}, "5310010": {"_iID": 5310010, "_iTime": 5000},
                "5310011": {"_iID": 5310011}, "5310012": {"_iID": 5310012},
                "5310013": {"_iID": 5310013}, "5310014": {"_iID": 5310014}
            }))
            .unwrap(),
        )
        .unwrap();
        state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
            root.join("data"),
        ))));
        const INSTANCE: i64 = 9001;
        let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
        role.scene = 10111;
        role.instance_id = INSTANCE;
        role.scene_loading = false;
        role.pos = [10.0, 2.0, 3.0];
        state.scenes.entry(10111).or_default().insert(1);
        state
            .instance_deadlines
            .insert(INSTANCE, now_ms() + 600_000);
        let step = scripted::ScriptedStep {
            quest: 1,
            stage: "seek".into(),
            story: 0,
            complete: [67, 78]
                .into_iter()
                .map(|id| scripted::Trigger {
                    kind: scripted::TriggerKind::Point,
                    id,
                    radius: 3.0,
                    interaction: false,
                })
                .collect(),
            ignore: Vec::new(),
            actors: vec![scripted::SceneActor {
                npc: 7010001,
                point: 67,
                buffs: Vec::new(),
                offset: [0.0, 0.0],
                companion: false,
            }],
            companions: Vec::new(),
            teleport_after: 0,
            fight: Vec::new(),
            mechanics: scripted::StepMechanics {
                seek: Some(scripted::Seek {
                    rounds: 2,
                    searched_radius: 8.0,
                    opening: vec![5310011, 5310012, 5310013],
                    round: 5310005,
                    countdown: 5310010,
                    longer: 5310006,
                    won: 5310007,
                    found: 5310014,
                }),
                ..Default::default()
            },
            all: false,
            hold_after_ms: 0,
        };
        state.instance_scripts.insert(
            INSTANCE,
            InstanceScript {
                scene: scripted::ScriptedScene {
                    id: 10111,
                    name: "seek".into(),
                    steps: vec![step],
                    continues_to: 0,
                },
                step: 0,
                seen: HashSet::new(),
                hold_until: None,
                step_generation: 0,
                step_started: false,
                actors: scripted::SceneActors::new(),
            },
        );
        state.start_script_step(INSTANCE);
        let actor_uid = state.instance_scripts[&INSTANCE].actors.active()[0].uid;

        async fn drain(
            state: &mut LoopState,
            rx: &mut mpsc::Receiver<ro3_net::Outbound>,
        ) -> Vec<ro3_proto::romsg::SystemBoardCastMsgNtf> {
            state
                .dungeon_rt
                .scripted_mechanics
                .seeks
                .get_mut(&INSTANCE)
                .unwrap()
                .due_at_ms = 0;
            state.tick().await;
            chat_outputs(rx)
                .into_iter()
                .filter_map(|(id, body)| {
                    (id == scripted::SYSTEM_BOARD_CAST_MSG).then(|| {
                        ro3_proto::romsg::SystemBoardCastMsgNtf::decode(body.as_slice()).unwrap()
                    })
                })
                .collect()
        }
        // Walking into a hiding point must not complete the step.
        state.script_player_moved(1);
        assert_eq!(state.instance_scripts[&INSTANCE].step, 0);
        let expected = [
            5310011, 5310012, 5310013, 5310005, 5310010, 5310014, 5310005, 5310010, 5310006,
            5310005, 5310010, 5310007,
        ];
        let mut seen = Vec::new();
        for chat in expected {
            let frames = drain(&mut state, &mut rx).await;
            assert_eq!(frames.len(), 1);
            assert_eq!(frames[0].chat_id, chat);
            assert_eq!(frames[0].source, ro3_proto::romsg::MsgSource::Npc as i32);
            assert_eq!(frames[0].player_id, actor_uid as i64);
            seen.push(chat);
            if chat == 5310014 {
                // Found: reset, move to the second place for the next round.
                state
                    .sessions
                    .get_mut(&1)
                    .unwrap()
                    .role
                    .as_mut()
                    .unwrap()
                    .pos = [30.0, 2.0, 3.0];
            }
            if chat == 5310006 {
                state
                    .sessions
                    .get_mut(&1)
                    .unwrap()
                    .role
                    .as_mut()
                    .unwrap()
                    .pos = [1.0, 2.0, 3.0];
            }
        }
        assert_eq!(seen, expected);
        assert_eq!(state.instance_scripts[&INSTANCE].step, 1);
        assert!(state.completed_instances.contains(&INSTANCE));
        assert!(!state.pending_dungeon_completions.contains(&INSTANCE));
        assert!(!state
            .dungeon_rt
            .scripted_mechanics
            .seeks
            .contains_key(&INSTANCE));
        assert!(state.instance_scripts[&INSTANCE].actors.active().is_empty());
        assert!(state.instance_scripts[&INSTANCE]
            .actors
            .is_retired(actor_uid));
        // A stale generation arriving after settlement is discarded, not replayed.
        let seek = state.instance_scripts[&INSTANCE].scene.steps[0]
            .mechanics
            .seek
            .clone()
            .unwrap();
        state.dungeon_rt.scripted_mechanics.start_seek(
            INSTANCE,
            10111,
            0,
            &seek,
            &state.instance_scripts[&INSTANCE].scene.steps[0].complete,
            0,
        );
        state.tick().await;
        assert!(!state
            .dungeon_rt
            .scripted_mechanics
            .seeks
            .contains_key(&INSTANCE));
        assert!(chat_outputs(&mut rx)
            .iter()
            .all(|(id, _)| *id != scripted::SYSTEM_BOARD_CAST_MSG));
    }

    #[tokio::test]
    async fn scripted_seek_waits_for_all_members_and_does_not_restart_on_scene_load() {
        let (mut state, _rx, _cleanup) = dungeon_progress_state().await;
        const INSTANCE: i64 = 9002;
        let mut second = state.sessions[&1].clone();
        second.id = 2;
        second.account = "seek-second".into();
        let second_role = second.role.as_mut().unwrap();
        second_role.row.id += 1;
        second_role.instance_id = INSTANCE;
        second_role.scene_loading = true;
        state.sessions.insert(2, second);
        let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
        role.instance_id = INSTANCE;
        role.scene_loading = false;
        let step = scripted::ScriptedStep {
            quest: 1,
            stage: "seek".into(),
            story: 0,
            complete: vec![scripted::Trigger {
                kind: scripted::TriggerKind::Point,
                id: 67,
                radius: 3.0,
                interaction: false,
            }],
            ignore: Vec::new(),
            actors: Vec::new(),
            companions: Vec::new(),
            teleport_after: 0,
            fight: Vec::new(),
            mechanics: scripted::StepMechanics {
                seek: Some(scripted::Seek {
                    rounds: 2,
                    searched_radius: 8.0,
                    opening: vec![5310011, 5310012, 5310013],
                    round: 5310005,
                    countdown: 5310010,
                    longer: 5310006,
                    won: 5310007,
                    found: 5310014,
                }),
                ..Default::default()
            },
            all: false,
            hold_after_ms: 0,
        };
        state.instance_scripts.insert(
            INSTANCE,
            InstanceScript {
                scene: scripted::ScriptedScene {
                    id: 10111,
                    name: "seek".into(),
                    steps: vec![step],
                    continues_to: 0,
                },
                step: 0,
                seen: HashSet::new(),
                hold_until: None,
                step_generation: 0,
                step_started: false,
                actors: scripted::SceneActors::new(),
            },
        );
        assert!(!state.script_step_ready_to_start(INSTANCE));
        state
            .sessions
            .get_mut(&2)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .scene_loading = false;
        assert!(state.script_step_ready_to_start(INSTANCE));
        state.start_script_step(INSTANCE);
        let generation = state.instance_scripts[&INSTANCE].step_generation;
        {
            let runtime = state
                .dungeon_rt
                .scripted_mechanics
                .seeks
                .get_mut(&INSTANCE)
                .unwrap();
            runtime.round = 2;
            runtime.searched.insert(67);
            runtime.due_at_ms = 12_345;
        }
        state.start_script_step(INSTANCE);
        assert_eq!(
            state.instance_scripts[&INSTANCE].step_generation,
            generation
        );
        let runtime = &state.dungeon_rt.scripted_mechanics.seeks[&INSTANCE];
        assert_eq!(runtime.round, 2);
        assert_eq!(runtime.searched, HashSet::from([67]));
        assert_eq!(runtime.due_at_ms, 12_345);
    }

    #[tokio::test]
    async fn scripted_seek_counts_dead_and_reconnect_pending_members_at_lookup() {
        let (mut state, mut rx, cleanup) = dungeon_progress_state().await;
        let root = cleanup.0.clone();
        let mut editor: serde_json::Value = serde_json::from_slice(
            &std::fs::read(root.join("data/sceneeditor/map_a.json")).unwrap(),
        )
        .unwrap();
        editor["m_kAllPoints"] = serde_json::json!({
            "67": {"position": {"x": 1.0, "y": 2.0, "z": 3.0}, "direction": 0.0},
            "78": {"position": {"x": 30.0, "y": 2.0, "z": 3.0}, "direction": 0.0}
        });
        std::fs::write(
            root.join("data/sceneeditor/map_a.json"),
            serde_json::to_vec(&editor).unwrap(),
        )
        .unwrap();
        std::fs::write(
            root.join("data/config/ChatConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "5310005": {"_iID": 5310005}, "5310006": {"_iID": 5310006},
                "5310007": {"_iID": 5310007}, "5310010": {"_iID": 5310010, "_iTime": 5000},
                "5310011": {"_iID": 5310011}, "5310012": {"_iID": 5310012},
                "5310013": {"_iID": 5310013}, "5310014": {"_iID": 5310014}
            }))
            .unwrap(),
        )
        .unwrap();
        state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
            root.join("data"),
        ))));
        const INSTANCE: i64 = 9003;
        let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
        role.instance_id = INSTANCE;
        role.scene = 10111;
        role.scene_loading = false;
        role.pos = [1.0, 2.0, 3.0];
        let mut second = state.sessions[&1].clone();
        second.id = 2;
        second.account = "seek-second".into();
        let second_role = second.role.as_mut().unwrap();
        second_role.row.id += 1;
        second_role.instance_id = INSTANCE;
        second_role.scene = 10111;
        second_role.scene_loading = false;
        second_role.pos = [10.0, 2.0, 3.0];
        second_role.dead = true;
        state.sessions.insert(2, second);
        state
            .instance_deadlines
            .insert(INSTANCE, now_ms() + 600_000);
        state.scenes.entry(10111).or_default().extend([1, 2]);
        let step = scripted::ScriptedStep {
            quest: 1,
            stage: "seek".into(),
            story: 0,
            complete: vec![scripted::Trigger {
                kind: scripted::TriggerKind::Point,
                id: 67,
                radius: 3.0,
                interaction: false,
            }],
            ignore: Vec::new(),
            actors: Vec::new(),
            companions: Vec::new(),
            teleport_after: 0,
            fight: Vec::new(),
            mechanics: scripted::StepMechanics {
                seek: Some(scripted::Seek {
                    rounds: 2,
                    searched_radius: 8.0,
                    opening: vec![5310011, 5310012, 5310013],
                    round: 5310005,
                    countdown: 5310010,
                    longer: 5310006,
                    won: 5310007,
                    found: 5310014,
                }),
                ..Default::default()
            },
            all: false,
            hold_after_ms: 0,
        };
        state.instance_scripts.insert(
            INSTANCE,
            InstanceScript {
                scene: scripted::ScriptedScene {
                    id: 10111,
                    name: "seek".into(),
                    steps: vec![step],
                    continues_to: 0,
                },
                step: 0,
                seen: HashSet::new(),
                hold_until: None,
                step_generation: 0,
                step_started: false,
                actors: scripted::SceneActors::new(),
            },
        );
        state.start_script_step(INSTANCE);
        for _ in 0..5 {
            state
                .dungeon_rt
                .scripted_mechanics
                .seeks
                .get_mut(&INSTANCE)
                .unwrap()
                .due_at_ms = 0;
            state.tick().await;
            let _ = chat_outputs(&mut rx);
        }
        state
            .dungeon_rt
            .scripted_mechanics
            .seeks
            .get_mut(&INSTANCE)
            .unwrap()
            .due_at_ms = 0;
        state.tick().await;
        assert!(chat_outputs(&mut rx).iter().any(|(id, body)| {
            *id == scripted::SYSTEM_BOARD_CAST_MSG
                && ro3_proto::romsg::SystemBoardCastMsgNtf::decode(body.as_slice())
                    .is_ok_and(|notify| notify.chat_id == 5310014)
        }));
        assert_eq!(
            state.dungeon_rt.scripted_mechanics.seeks[&INSTANCE].round,
            1
        );
        assert!(state.dungeon_rt.scripted_mechanics.seeks[&INSTANCE]
            .searched
            .is_empty());

        state
            .sessions
            .get_mut(&2)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .dead = false;
        state.sessions.get_mut(&2).unwrap().self_pending = true;
        for _ in 0..2 {
            state
                .dungeon_rt
                .scripted_mechanics
                .seeks
                .get_mut(&INSTANCE)
                .unwrap()
                .due_at_ms = 0;
            state.tick().await;
            let _ = chat_outputs(&mut rx);
        }
        state
            .dungeon_rt
            .scripted_mechanics
            .seeks
            .get_mut(&INSTANCE)
            .unwrap()
            .due_at_ms = 0;
        state.tick().await;
        assert!(chat_outputs(&mut rx).iter().any(|(id, body)| {
            *id == scripted::SYSTEM_BOARD_CAST_MSG
                && ro3_proto::romsg::SystemBoardCastMsgNtf::decode(body.as_slice())
                    .is_ok_and(|notify| notify.chat_id == 5310014)
        }));
    }

    #[tokio::test]
    async fn wild_afk_protocol_persists_toggle_and_refuses_unsupported_paths() {
        let (mut state, mut rx, cleanup) = dungeon_progress_state().await;
        let root = cleanup.0.clone();
        std::fs::write(
            root.join("data/config/PublicParamConfig.json"),
            br#"{"OnHookDailyFightTime":60,"OnHookPointsLimit":50400,"OnHookConditionMonito":10,"OnHookPauseButtonCD":1,"OnHookAwardSnapshotCD":5}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("data/config/MapConfig.json"),
            br#"{"10111":{"_iID":10111,"_iSceneType":1},"20222":{"_iID":20222,"_iSceneType":1}}"#,
        )
        .unwrap();
        state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
            root.join("data"),
        ))));
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        state.load_wild_afk_for_role(role_id).await.unwrap();
        assert!(state.roles.load_wild_afk(role_id).await.unwrap().is_some());
        assert_eq!(
            state.wild_afk[&role_id].info.high_multiplier_time_seconds,
            3600
        );
        state.send_wild_afk_sync(1, true);
        assert!(chat_outputs(&mut rx).iter().any(|(id, body)| {
            *id == wild_afk::SYNC
                && ro3_proto::romsg::DbWildAfkInfoIncrement::decode(body.as_slice())
                    .is_ok_and(|sync| sync.sync_all_mark && sync.is_init == Some(true))
        }));

        state
            .handle_wild_afk_message(1, wild_afk::INFO, &[])
            .await
            .unwrap();
        let frames = chat_outputs(&mut rx);
        assert!(frames.iter().any(|(id, body)| {
            *id == wild_afk::INFO
                && ro3_proto::romsg::WildAfkInfoRsp::decode(body.as_slice())
                    .is_ok_and(|response| response.cur_afk_time == 3600)
        }));

        state
            .handle_wild_afk_message(1, wild_afk::PAUSE, &[])
            .await
            .unwrap();
        assert!(chat_outputs(&mut rx).iter().any(|(id, body)| {
            *id == wild_afk::PAUSE
                && ro3_proto::romsg::PauseHighMultiplierTimeRsp::decode(body.as_slice())
                    .is_ok_and(|response| response.result == 0)
        }));
        let raw = state.roles.load_wild_afk(role_id).await.unwrap().unwrap();
        let reloaded = wild_afk::State::load(
            Some(raw),
            &wild_afk::Config::from_data(state.world_data.data()),
            now_ms(),
            state.config.utc_offset_seconds,
            true,
        )
        .unwrap();
        assert!(!reloaded.info.is_high_magnification);

        state
            .handle_wild_afk_message(1, wild_afk::OFFLINE_REWARD, &[])
            .await
            .unwrap();
        state
            .handle_wild_afk_message(1, wild_afk::DUNGEON_START, &[])
            .await
            .unwrap();
        let frames = chat_outputs(&mut rx);
        assert!(frames.iter().any(|(id, body)| {
            *id == wild_afk::OFFLINE_REWARD
                && ro3_proto::romsg::ReceiveOfflineRewardRsp::decode(body.as_slice())
                    .is_ok_and(|response| response.result == wild_afk::ERROR_AFK_NO_SUMMARY)
        }));
        assert!(frames.iter().any(|(id, body)| {
            *id == wild_afk::DUNGEON_START
                && ro3_proto::romsg::AfkDungeonStartRsp::decode(body.as_slice())
                    .is_ok_and(|response| response.result == ERROR_FEATURE_UNAVAILABLE)
        }));
        state.party_afk_seconds.insert(1, 59);
        state.leave_wild_afk(1).await.unwrap();
        assert!(!state.party_afk_seconds.contains_key(&1));
        assert!(!state.wild_afk.contains_key(&role_id));
    }

    #[tokio::test]
    async fn wild_afk_kill_qualification_requires_active_ordinary_field_monster() {
        let (mut state, _rx, cleanup) = dungeon_progress_state().await;
        let root = cleanup.0.clone();
        std::fs::write(
            root.join("data/config/PublicParamConfig.json"),
            br#"{"OnHookDailyFightTime":60,"OnHookPointsLimit":50400,"OnHookConditionMonito":10}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("data/config/MapConfig.json"),
            br#"{"10111":{"_iID":10111,"_iSceneType":1},"20222":{"_iID":20222,"_iSceneType":1}}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("data/config/NPCConfig.json"),
            br#"{"9":{"_iID":9,"_iWildMonsters":1,"_iNPCSubType":1},"10":{"_iID":10,"_iWildMonsters":1,"_iNPCSubType":3}}"#,
        )
        .unwrap();
        state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
            root.join("data"),
        ))));
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        {
            let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
            role.scene = 10111;
            role.scene_loading = false;
            role.dead = false;
        }
        state.load_wild_afk_for_role(role_id).await.unwrap();
        {
            let afk = state.wild_afk.get_mut(&role_id).unwrap();
            afk.info.is_suspended = false;
            afk.last_kill_at_ms = now_ms() as i64;
        }
        assert_eq!(
            state.prepare_wild_afk_kill(1, 9).await.unwrap(),
            (true, true)
        );
        assert_eq!(
            state.prepare_wild_afk_kill(1, 10).await.unwrap(),
            (false, false)
        );
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .instance_id = 7;
        assert_eq!(
            state.prepare_wild_afk_kill(1, 9).await.unwrap(),
            (false, false)
        );
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .instance_id = 0;
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .dead = true;
        assert_eq!(
            state.prepare_wild_afk_kill(1, 9).await.unwrap(),
            (true, false)
        );
        let before = now_ms() as i64;
        let (_, mut next) = state
            .stage_wild_afk_kill(role_id, 9, &[(501, 1)], 0, 0)
            .unwrap();
        assert!(next.last_kill_at_ms >= before);
        next.last_kill_at_ms = 123;
        state.apply_wild_afk_kill(role_id, next);
        assert_eq!(state.wild_afk[&role_id].last_kill_at_ms, 123);
    }

    #[tokio::test]
    async fn wild_afk_task_progress_retries_after_a_cas_failure() {
        let (mut state, _rx, cleanup) = dungeon_progress_state().await;
        let root = cleanup.0.clone();
        std::fs::write(
            root.join("data/config/PublicParamConfig.json"),
            br#"{"OnHookDailyFightTime":60,"OnHookPointsLimit":50400}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("data/config/TaskConfig.json"),
            br#"{"500130":{"_iTaskID":500130,"_iTaskType":5,"_kProgressTarget":[[106901,3600]]}}"#,
        )
        .unwrap();
        let data = ro3_data::GameData::load(root.join("data"));
        state.task_index = ro3_data::tasks::TaskIndex::new(&data);
        state.world_data = Arc::new(WorldData::new(Arc::new(data)));
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        state.load_wild_afk_for_role(role_id).await.unwrap();
        state
            .wild_afk
            .get_mut(&role_id)
            .unwrap()
            .consumed_today_seconds = 60;
        let book = ro3_proto::romsg::DbTaskInfo {
            infos: [(
                500130,
                ro3_proto::romsg::TaskInfo {
                    task_id: 500130,
                    status: 2,
                    complete_num: vec![0],
                    ..Default::default()
                },
            )]
            .into(),
            ..Default::default()
        };
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .task_book = Some((book.clone(), Some(b"stale".to_vec())));
        assert!(state.refresh_wild_afk_tasks(1, 60).await.is_err());
        assert_eq!(
            state.sessions[&1]
                .role
                .as_ref()
                .unwrap()
                .task_book
                .as_ref()
                .unwrap()
                .0
                .infos[&500130]
                .complete_num,
            vec![0]
        );
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .task_book = Some((book, None));
        state.refresh_wild_afk_tasks(1, 60).await.unwrap();
        assert_eq!(
            state.sessions[&1]
                .role
                .as_ref()
                .unwrap()
                .task_book
                .as_ref()
                .unwrap()
                .0
                .infos[&500130]
                .complete_num,
            vec![60]
        );
    }

    #[tokio::test]
    async fn life_state_login_projects_vigor_and_currency_top_up() {
        let (mut state, mut rx, cleanup) = dungeon_progress_state().await;
        let root = cleanup.0.clone();
        std::fs::write(
            root.join("data/config/PublicParamConfig.json"),
            br#"{"VitalityInitCount":500,"VitalityExtraLimit":5000}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("data/config/RestrictConfig.json"),
            br#"{"1004":{"_iID":1004,"_iMaxRestrictNum":7000},"1005":{"_iID":1005,"_iMaxRestrictNum":5}}"#,
        )
        .unwrap();
        state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
            root.join("data"),
        ))));
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        state.load_life_state_for_role(role_id).await.unwrap();
        assert!(state
            .roles
            .load_life_state(role_id)
            .await
            .unwrap()
            .is_some());
        assert_eq!(
            state.life_jobs[&role_id].state.restrict.restrict_count[&1004].count,
            500
        );
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .currency
            .push((407, 100));
        state.send_life_sync(1);
        assert!(chat_outputs(&mut rx).iter().any(|(id, body)| {
            *id == life_jobs::RESTRICT_SYNC
                && ro3_proto::romsg::DbRestrictInfoIncrement::decode(body.as_slice())
                    .is_ok_and(|sync| {
                        sync.sync_all_mark
                            && sync.restrict_count.get(&1004).is_some_and(|field| {
                                matches!(
                                    field.value,
                                    Some(
                                        ro3_proto::romsg::db_restrict_info_increment::restrict_count_field_increment::Value::All(info)
                                    ) if info.count == 600 && info.limit_count == 7000
                                )
                            })
                    })
        }));
    }

    #[tokio::test]
    async fn daily_reset_reissues_tracking_quest_in_the_same_rollover() {
        let (mut state, _rx, cleanup) = dungeon_progress_state().await;
        let root = cleanup.0.clone();
        std::fs::write(
            root.join("data/config/PublicParamConfig.json"),
            br#"{"OnHookDailyFightTime":60,"OnHookPointsLimit":50400}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("data/config/TaskConfig.json"),
            br#"{"500130":{"_iTaskID":500130,"_iTaskType":5,"_kProgressTarget":[[106901,3600]]}}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("data/config/DailyActivityConfig.json"),
            br#"{"106":{"_iID":106,"_iCount":7,"_iResetTimeType":5,"_kTaskProgress":[500130]}}"#,
        )
        .unwrap();
        let data = ro3_data::GameData::load(root.join("data"));
        state.task_index = ro3_data::tasks::TaskIndex::new(&data);
        state.world_data = Arc::new(WorldData::new(Arc::new(data)));
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        state.load_wild_afk_for_role(role_id).await.unwrap();
        let today =
            (now_secs() as i64 + state.config.utc_offset_seconds - 5 * 3600).div_euclid(86_400);
        let monday = today - (today + 3).rem_euclid(7);
        {
            let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
            role.daily_epoch = today - 1;
            role.weekly_epoch = monday;
            role.daily_activity.activity_data.insert(
                106,
                ro3_proto::romsg::DbDailyActivityData {
                    activity_id: 106,
                    activity_state: 1,
                    start_time: today - 1,
                    end_time: today,
                    tasks: [(500130, 2)].into(),
                    task_complete_times: 2,
                    ..Default::default()
                },
            );
            role.task_book = Some((
                ro3_proto::romsg::DbTaskInfo {
                    infos: [(
                        500130,
                        ro3_proto::romsg::TaskInfo {
                            task_id: 500130,
                            status: 3,
                            ..Default::default()
                        },
                    )]
                    .into(),
                    ..Default::default()
                },
                None,
            ));
        }
        assert!(state.refresh_progression_activity(1).await);
        let role = state.sessions[&1].role.as_ref().unwrap();
        let (book, raw) = role.task_book.as_ref().unwrap();
        assert!(raw.is_some());
        let task = book.infos.get(&500130).expect("reissued in this rollover");
        assert_eq!(task.status, 2);
        assert_eq!(task.complete_num, vec![0]);
        assert_eq!(book.complete_task_num.get(&500130), Some(&0));
        assert_eq!(
            role.daily_activity.activity_data[&106].task_complete_times,
            0
        );
    }

    #[tokio::test]
    async fn wild_afk_boundary_second_settles_the_ending_daily_award() {
        let (mut state, _rx, cleanup) = dungeon_progress_state().await;
        let root = cleanup.0.clone();
        std::fs::write(
            root.join("data/config/PublicParamConfig.json"),
            br#"{"OnHookDailyFightTime":60,"OnHookPointsLimit":50400,"OnHookConditionMonito":10}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("data/config/TaskConfig.json"),
            br#"{"500130":{"_iTaskID":500130,"_iTaskType":5,"_kDeliverTask":[1],"_kProgressTarget":[[106901,3600]]}}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("data/config/DailyActivityConfig.json"),
            br#"{"106":{"_iID":106,"_iCount":7,"_iResetTimeType":5,"_kTaskProgress":[500130]}}"#,
        )
        .unwrap();
        let data = ro3_data::GameData::load(root.join("data"));
        state.task_index = ro3_data::tasks::TaskIndex::new(&data);
        state.world_data = Arc::new(WorldData::new(Arc::new(data)));
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        state.load_wild_afk_for_role(role_id).await.unwrap();
        let config = wild_afk::Config::from_data(state.world_data.data());
        let epoch = config.epoch_ms(now_ms(), state.config.utc_offset_seconds);
        let today = config.day_index(epoch, state.config.utc_offset_seconds);
        {
            let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
            role.daily_epoch = today - 1;
            role.daily_activity.activity_data.insert(
                106,
                ro3_proto::romsg::DbDailyActivityData {
                    activity_id: 106,
                    activity_state: 1,
                    ..Default::default()
                },
            );
            role.task_book = Some((
                ro3_proto::romsg::DbTaskInfo {
                    infos: [(
                        500130,
                        ro3_proto::romsg::TaskInfo {
                            task_id: 500130,
                            status: 2,
                            complete_num: vec![3_599],
                            ..Default::default()
                        },
                    )]
                    .into(),
                    ..Default::default()
                },
                None,
            ));
            let afk = state.wild_afk.get_mut(&role_id).unwrap();
            afk.daily_epoch = epoch - 86_400;
            afk.consumed_today_seconds = 3_599;
            afk.info.high_multiplier_time_seconds = 100;
            afk.info.is_suspended = false;
            afk.accounted_at_ms = epoch * 1000 - 1_000;
            afk.last_kill_at_ms = afk.accounted_at_ms;
        }
        assert!(!state.wild_afk_pending_daily_award(role_id));
        assert!(state.refresh_progression_activity(1).await);
        let role = state.sessions[&1].role.as_ref().unwrap();
        let (book, _) = role.task_book.as_ref().unwrap();
        assert_eq!(book.complete_task_num.get(&500130), Some(&1));
        assert_eq!(
            role.daily_activity.activity_data[&106].task_complete_times,
            1
        );
        assert_eq!(role.daily_epoch, today);
        assert_eq!(state.wild_afk[&role_id].daily_epoch, epoch);
        assert_eq!(
            state.wild_afk[&role_id].info.high_multiplier_time_seconds,
            3_699
        );
    }

    #[tokio::test]
    async fn wild_afk_pending_daily_award_holds_rollover_until_delivery() {
        let (mut state, _rx, cleanup) = dungeon_progress_state().await;
        let root = cleanup.0.clone();
        std::fs::write(
            root.join("data/config/PublicParamConfig.json"),
            br#"{"OnHookDailyFightTime":60,"OnHookPointsLimit":50400}"#,
        )
        .unwrap();
        state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
            root.join("data"),
        ))));
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        state.load_wild_afk_for_role(role_id).await.unwrap();
        let config = wild_afk::Config::from_data(state.world_data.data());
        let current_epoch = config.epoch_ms(now_ms(), state.config.utc_offset_seconds);
        let old_epoch = current_epoch - 86_400;
        let old_day = config.day_index(current_epoch, state.config.utc_offset_seconds) - 1;
        {
            let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
            role.daily_epoch = old_day;
            role.daily_activity.activity_data.insert(
                106,
                ro3_proto::romsg::DbDailyActivityData {
                    activity_id: 106,
                    activity_state: 1,
                    ..Default::default()
                },
            );
            role.task_book = Some((
                ro3_proto::romsg::DbTaskInfo {
                    infos: [(
                        500130,
                        ro3_proto::romsg::TaskInfo {
                            task_id: 500130,
                            status: 2,
                            complete_num: vec![3600],
                            ..Default::default()
                        },
                    )]
                    .into(),
                    ..Default::default()
                },
                None,
            ));
            let afk = state.wild_afk.get_mut(&role_id).unwrap();
            afk.daily_epoch = old_epoch;
            afk.consumed_today_seconds = 3600;
            afk.info.high_multiplier_time_seconds = 100;
        }
        assert!(state.wild_afk_pending_daily_award(role_id));
        assert!(state
            .reconcile_wild_afk(1, true, false, true)
            .await
            .unwrap()
            .is_none());
        assert_eq!(
            state.wild_afk[&role_id].info.high_multiplier_time_seconds,
            100
        );
        std::fs::write(
            root.join("data/config/TaskConfig.json"),
            br#"{"500130":{"_iTaskID":500130,"_iTaskType":5,"_kDeliverTask":[1],"_kProgressTarget":[[106901,3600]]}}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("data/config/DailyActivityConfig.json"),
            br#"{"106":{"_iID":106,"_iCount":1,"_iResetTimeType":5,"_kTaskProgress":[500130]}}"#,
        )
        .unwrap();
        let data = ro3_data::GameData::load(root.join("data"));
        state.task_index = ro3_data::tasks::TaskIndex::new(&data);
        state.world_data = Arc::new(WorldData::new(Arc::new(data)));
        // Login must load the durable task book before progression refresh checks
        // the held award; the in-memory role starts with no task book.
        let bytes = state.sessions[&1]
            .role
            .as_ref()
            .unwrap()
            .task_book
            .as_ref()
            .unwrap()
            .0
            .encode_to_vec();
        tasks::save_task_book(state.roles.db(), role_id, None, bytes)
            .await
            .unwrap();
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .task_book = None;
        state.send_login_sync(1).await;
        assert!(!state.wild_afk_pending_daily_award(role_id));
        assert_eq!(
            state.sessions[&1]
                .role
                .as_ref()
                .unwrap()
                .daily_activity
                .activity_data[&106]
                .task_complete_times,
            1
        );
        assert_eq!(
            state.wild_afk[&role_id].daily_epoch,
            config.epoch_ms(now_ms(), state.config.utc_offset_seconds)
        );
        assert_eq!(
            state.wild_afk[&role_id].info.high_multiplier_time_seconds,
            3700
        );
    }

    #[tokio::test]
    async fn scripted_hold_advances_only_after_its_deadline() {
        let (mut state, mut rx, _cleanup) = dungeon_progress_state().await;
        state
            .enter_dungeon(
                1,
                &EnterDungeonReq {
                    scene_entry: 1011301,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        let _ = chat_outputs(&mut rx);
        state
            .scene_loaded(
                1,
                &SceneLoadedReq {
                    scene_id: 1011301,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await;
        let _ = chat_outputs(&mut rx);
        let instance_id = state.sessions[&1].role.as_ref().unwrap().instance_id;
        {
            let script = state.instance_scripts.get_mut(&instance_id).unwrap();
            script.scene.steps[0].complete.clear();
            script.scene.steps[0].hold_after_ms = 100;
        }
        state.advance_script_instance(instance_id);
        assert_eq!(state.instance_scripts[&instance_id].step, 0);
        state.tick().await;
        assert_eq!(state.instance_scripts[&instance_id].step, 0);
        state
            .instance_scripts
            .get_mut(&instance_id)
            .unwrap()
            .hold_until = Some(0);
        state.tick().await;
        assert_eq!(state.instance_scripts[&instance_id].step, 1);
        assert!(state.instance_scripts[&instance_id].hold_until.is_none());
        assert_eq!(state.instance_monsters[&instance_id].len(), 1);
        let _ = chat_outputs(&mut rx);
    }

    #[tokio::test]
    async fn dungeon_admission_rejects_dead_and_loading_roles_with_upstream_codes() {
        for (dead, loading, expected) in [(true, false, 28), (false, true, 284)] {
            let (mut state, mut rx, _cleanup) = dungeon_progress_state().await;
            {
                let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
                role.dead = dead;
                role.scene_loading = loading;
            }
            state
                .enter_dungeon(
                    1,
                    &EnterDungeonReq {
                        scene_entry: 20222,
                        ..Default::default()
                    }
                    .encode_to_vec(),
                )
                .await
                .unwrap();
            let response = chat_outputs(&mut rx)
                .iter()
                .find(|(id, _)| *id == msg_id::DUNGEON_ENTER)
                .map(|(_, body)| EnterDungeonRsp::decode(body.as_slice()).unwrap())
                .unwrap();
            assert_eq!(response.result, expected);
            assert_eq!(state.sessions[&1].role.as_ref().unwrap().instance_id, 0);
        }
    }

    #[test]
    fn dance_party_mode_26_requires_a_reconstructed_scripted_scene() {
        let (_root, _, _data) = checkpoint_fixture();
        let catalog = scripted::ScriptedCatalog::load();
        let dance = serde_json::json!({"_iDungeonType": 1, "_iGamePlayType": 26});
        assert!(LoopState::ordinary_dungeon_mode(&catalog, 1010601, &dance));
        assert!(!LoopState::ordinary_dungeon_mode(&catalog, 999999, &dance));
        let ordinary = serde_json::json!({"_iDungeonType": 1, "_iGamePlayType": 6});
        assert!(LoopState::ordinary_dungeon_mode(
            &catalog, 999999, &ordinary
        ));
    }

    #[tokio::test]
    async fn scripted_dungeon_reaches_point_spawns_boss_and_completes_once() {
        let (mut state, mut rx, _cleanup) = dungeon_progress_state().await;
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .speed_cm = 700;
        state
            .enter_dungeon(
                1,
                &EnterDungeonReq {
                    scene_entry: 1000201,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        let rejected = chat_outputs(&mut rx);
        assert_eq!(
            EnterDungeonRsp::decode(
                rejected
                    .iter()
                    .find(|(id, _)| *id == msg_id::DUNGEON_ENTER)
                    .unwrap()
                    .1
                    .as_slice()
            )
            .unwrap()
            .result,
            ERROR_PARAMETER
        );
        let entered = state
            .enter_dungeon(
                1,
                &EnterDungeonReq {
                    scene_entry: 1011301,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await;
        assert!(entered.is_ok());
        let outputs = chat_outputs(&mut rx);
        let response = outputs
            .iter()
            .find(|(id, _)| *id == msg_id::DUNGEON_ENTER)
            .map(|(_, body)| EnterDungeonRsp::decode(body.as_slice()).unwrap())
            .unwrap();
        assert_eq!(response.result, 0);
        let instance_id = state.sessions[&1].role.as_ref().unwrap().instance_id;
        assert!(instance_id > 0);
        assert!(state.instance_scripts.contains_key(&instance_id));

        state
            .scene_loaded(
                1,
                &SceneLoadedReq {
                    scene_id: 1011301,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await;
        let outputs = chat_outputs(&mut rx);
        assert!(state
            .instance_monsters
            .get(&instance_id)
            .is_none_or(|monsters| monsters.is_empty()));
        assert_eq!(state.instance_scripts[&instance_id].step, 0);
        let event = outputs
            .iter()
            .find(|(id, _)| *id == msg_id::DUNGEON_EVENT)
            .map(|(_, body)| DungeonEventNotify::decode(body.as_slice()).unwrap())
            .unwrap();
        assert_eq!(event.stage_num, 1);

        // Outside the trigger radius the step must not advance.
        state.walk(
            1,
            &WalkReq {
                pos: Some(Vec3 {
                    x: 116.1,
                    y: 0.0,
                    z: 80.0,
                }),
                ..Default::default()
            }
            .encode_to_vec(),
        );
        assert_eq!(state.instance_scripts[&instance_id].step, 0);

        // The end of the reconstructed guide line is within 17 m of point 20.
        state.walk(
            1,
            &WalkReq {
                pos: Some(Vec3 {
                    x: 109.6,
                    y: 0.0,
                    z: 87.0,
                }),
                ..Default::default()
            }
            .encode_to_vec(),
        );
        assert_eq!(state.instance_scripts[&instance_id].step, 1);
        let outputs = chat_outputs(&mut rx);
        let event = outputs
            .iter()
            .rev()
            .find(|(id, _)| *id == msg_id::DUNGEON_EVENT)
            .map(|(_, body)| DungeonEventNotify::decode(body.as_slice()).unwrap())
            .unwrap();
        assert_eq!(event.stage_num, 2);
        assert_eq!(state.instance_monsters[&instance_id].len(), 1);
        let boss_uid = *state.instance_monsters[&instance_id].iter().next().unwrap();
        assert_eq!(state.monsters[&boss_uid].template.npc_id, 5300003);
        state.walk(
            1,
            &WalkReq {
                pos: Some(Vec3 {
                    x: 106.0,
                    y: 0.0,
                    z: 94.0,
                }),
                ..Default::default()
            }
            .encode_to_vec(),
        );
        state.tick().await;
        let _ = chat_outputs(&mut rx);
        assert!(state.aoi[&1].contains(&aoi::Entity::Monster(boss_uid)));

        state.kill_monster(boss_uid, now_ms());
        state.settle_kill_rewards().await;
        let settled = chat_outputs(&mut rx);
        let results = settled
            .iter()
            .filter(|(id, _)| *id == msg_id::DUNGEON_RESULT)
            .map(|(_, body)| DungeonResNotify::decode(body.as_slice()).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].res, ro3_proto::romsg::DungeonRes::Success as i32);
        state.complete_dungeon_instance(instance_id).await;
        assert_eq!(
            chat_outputs(&mut rx)
                .iter()
                .filter(|(id, _)| *id == msg_id::DUNGEON_RESULT)
                .count(),
            0
        );
    }

    #[tokio::test]
    async fn scripted_actor_runtime_syncs_aoi_interacts_and_retires_on_cleanup() {
        let (mut state, mut rx, _cleanup) = dungeon_progress_state().await;
        const INSTANCE: i64 = 9001;
        let actor = scripted::SceneActor {
            npc: 7010001,
            point: 1,
            buffs: Vec::new(),
            offset: [0.0, 0.0],
            companion: false,
        };
        let interaction_step = scripted::ScriptedStep {
            quest: 1,
            stage: "actor".into(),
            story: 0,
            complete: vec![scripted::Trigger {
                kind: scripted::TriggerKind::Message,
                id: 8,
                radius: 0.0,
                interaction: true,
            }],
            ignore: Vec::new(),
            actors: vec![actor],
            companions: Vec::new(),
            teleport_after: 0,
            fight: Vec::new(),
            mechanics: scripted::StepMechanics::default(),
            all: false,
            hold_after_ms: 0,
        };
        let mut final_step = interaction_step.clone();
        final_step.complete.clear();
        final_step.actors.clear();
        let scene = scripted::ScriptedScene {
            id: 20222,
            name: "actor-runtime".into(),
            steps: vec![interaction_step, final_step],
            continues_to: 0,
        };
        state.instance_scripts.insert(
            INSTANCE,
            InstanceScript {
                scene,
                step: 0,
                seen: HashSet::new(),
                hold_until: None,
                step_generation: 0,
                step_started: false,
                actors: scripted::SceneActors::new(),
            },
        );
        {
            let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
            role.scene = 20222;
            role.row.scene_entry = 20222;
            role.instance_id = INSTANCE;
            role.pos = [405.0, 0.0, 505.0];
            role.scene_loading = false;
        }
        state.join_scene(1);
        let _ = chat_outputs(&mut rx);
        state.start_script_step(INSTANCE);
        let uid = state.instance_scripts[&INSTANCE].actors.active()[0].uid;
        assert!(scripted::is_scene_actor_uid(uid));
        assert_eq!(
            state.instance_scripts[&INSTANCE].actors.active()[0].npc(),
            7010001
        );

        state.sync_aoi(1, true);
        let frames = chat_outputs(&mut rx);
        let view = frames
            .iter()
            .find(|(id, _)| *id == msg_id::SYNC_AOI_VIEW)
            .map(|(_, body)| AoIViewChangeData::decode(body.as_slice()).unwrap())
            .unwrap();
        assert!(view.bases.iter().any(|base| base.uuid == uid));

        state.script_trigger(
            INSTANCE,
            scripted::TriggerKind::Message,
            8,
            [405.0, 0.0, 505.0],
        );
        assert_eq!(state.instance_scripts[&INSTANCE].step, 0);

        state.npc_interact(
            1,
            &NpcInteractionReq {
                npc_uid: uid as i64,
                interaction_id: 8,
                pos: Some(Vec3 {
                    x: 405.0,
                    y: 0.0,
                    z: 505.0,
                }),
                scene_config_id: 20222,
                target_scene_entry: 0,
                timestamp: 42,
                ..Default::default()
            }
            .encode_to_vec(),
        );
        let interaction_frames = chat_outputs(&mut rx);
        let response = interaction_frames
            .iter()
            .find(|(id, _)| *id == msg_id::NPC_INTERACTION)
            .map(|(_, body)| NpcInteractionRsp::decode(body.as_slice()).unwrap())
            .unwrap();
        assert_eq!(response.result, 0);
        assert_eq!(state.instance_scripts[&INSTANCE].step, 1);
        assert!(state.instance_scripts[&INSTANCE].actors.active().is_empty());
        assert!(state.instance_scripts[&INSTANCE].actors.is_retired(uid));
        assert!(interaction_frames.iter().any(|(id, body)| {
            *id == msg_id::SYNC_AOI_VIEW
                && AoIViewChangeData::decode(body.as_slice())
                    .map(|view| view.leave_aoi.contains(&uid))
                    .unwrap_or(false)
        }));

        state.cleanup_instance_monsters(INSTANCE);
        assert!(!state.instance_scripts.contains_key(&INSTANCE));
        let frames = chat_outputs(&mut rx);
        assert!(!frames.iter().any(|(id, body)| {
            *id == msg_id::SYNC_AOI_VIEW
                && AoIViewChangeData::decode(body.as_slice())
                    .map(|view| view.leave_aoi.contains(&uid))
                    .unwrap_or(false)
        }));
    }

    #[tokio::test]
    async fn scripted_leave_after_clear_uses_five_second_ejection() {
        let (mut state, _rx, _cleanup) = dungeon_progress_state().await;
        let mut mechanics = scripted::StepMechanics::default();
        mechanics.clear_policy.leaves_after_clear = true;
        let scene = scripted::ScriptedScene {
            id: 3120703,
            name: "leave-after-clear".into(),
            steps: vec![scripted::ScriptedStep {
                quest: 1,
                stage: "clear".into(),
                story: 0,
                complete: Vec::new(),
                ignore: Vec::new(),
                actors: Vec::new(),
                companions: Vec::new(),
                teleport_after: 0,
                fight: Vec::new(),
                mechanics,
                all: false,
                hold_after_ms: 0,
            }],
            continues_to: 0,
        };
        state.instance_scripts.insert(
            9002,
            InstanceScript {
                scene,
                step: 0,
                seen: HashSet::new(),
                hold_until: None,
                step_generation: 0,
                step_started: false,
                actors: scripted::SceneActors::new(),
            },
        );
        let before = now_ms();
        assert!(state.schedule_scripted_leave_after_clear(9002));
        let deadline = state.dungeon_rt.pending_ejections[&9002];
        assert!(deadline >= before + 5_000 && deadline <= now_ms() + 5_000);
        assert_eq!(state.dungeon_rt.ejection_attempts[&9002], 0);
        assert!(!state.schedule_scripted_leave_after_clear(9003));
    }

    #[tokio::test]
    async fn escort_cart_is_a_main_scene_area_attack_target() {
        let (mut state, _rx, _cleanup) = dungeon_progress_state().await;
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        {
            let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
            role.scene = 20222;
            role.row.scene_entry = 20222;
            role.instance_id = 0;
            role.pos = [405.0, 0.0, 505.0];
            role.scene_loading = false;
        }
        let cart = territory_escort::EscortCartState {
            id: 1,
            guild: 200,
            owner: role_id,
            round: 1,
            cart_type: territory_escort::ESCORT_CART_NORMAL,
            point: 1,
            count: 1,
            origin_count: 1,
            damage_tier: 0,
            current_hp: 1_000,
            started: 0,
            scene: 20222,
        };
        let mut ledger = territory_escort::EscortLedger::default();
        ledger.carts.insert(cart.id, cart);
        state.territory_escort = territory_escort::EscortRuntime::from_ledger(ledger).unwrap();
        let spec = territory_escort::EscortCartActorSpec {
            cart_id: 1,
            entity_template_id: 150_003,
            position: [405.0, 0.0, 505.0],
            max_hp: 1_000,
            hp: 1_000,
        };
        state
            .dungeon_rt
            .territory_escort_carts
            .sync(
                state.territory_escort.ledger(),
                std::slice::from_ref(&spec),
                true,
                |_| Some(9_004),
            )
            .unwrap();
        let swing = PendingSwing {
            role: role_id,
            target: 9_004,
            skill: 1,
            session_id: 1,
            at_ms: 0,
            heal: false,
            buff: false,
            area: true,
            center: [405.0, 0.0, 505.0],
            face: 0.0,
            started_ms: 0,
            chant_ms: 0,
        };
        let row = serde_json::json!({
            "_iRelease": 1,
            "_kRange": [50_000],
            "_iAreaHeightRange": 0,
            "_iTargetMax": 10
        });
        assert_eq!(state.area_victims(&swing, &row, 20222), vec![9_004]);
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .instance_id = 1;
        assert!(state.area_victims(&swing, &row, 20222).is_empty());
    }

    #[tokio::test]
    async fn player_swing_commits_escort_cart_damage_once() {
        let (root, roles, _) = checkpoint_fixture();
        let _cleanup = TestRoot(root.clone());
        std::fs::create_dir_all(root.join("data/config")).unwrap();
        let now = now_secs() as i64;
        for (name, value) in [
            (
                "SkillConfig.json",
                serde_json::json!({
                    "600101": {"_iID": 600101, "_iIsNormalAtk": 1, "_iSkillHit": 10000,
                               "_kDamageParam1": [10000], "_iDistanceMax": 500, "_iDmgType": 1}
                }),
            ),
            (
                "NPCConfig.json",
                serde_json::json!({
                    "4910001": {"_iID": 4910001, "_iNPCType": 1, "_iLevel": 1,
                                "_iAttribute": 1, "_iElement": 1}
                }),
            ),
            (
                "AttriMonsterConfig.json",
                serde_json::json!({"1": {"_iID": 1, "_kAttri": [[101, 1000], [105, 0]]}}),
            ),
            (
                "TerritoryWarStageConfig.json",
                serde_json::json!({
                    "1": {"_iStageID": 1, "_iStageType": 2, "_iTimeLimitID": 1, "_iResultRule": 0}
                }),
            ),
            (
                "TimeLimitConfig.json",
                serde_json::json!({
                    "1": {"_iId": 1, "_iTimeLimitId": 1,
                          "_iGreenWichStart": now - 10, "_iGreenWichEnd": now + 100}
                }),
            ),
            (
                "EscortCartConfig.json",
                serde_json::json!({
                    "4910001": {"_iID": 4910001, "_iMaxTransportNum": 1000,
                                "_kDamageLevelArgs": [[0, 66], [0, 33], [0, 1]],
                                "_kDrops": [[4910003, 1], [4910003, 2], [4910003, 3]]}
                }),
            ),
            ("EscortPointAreaConfig.json", serde_json::json!({})),
        ] {
            std::fs::write(
                root.join("data/config").join(name),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        let data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
            root.join("data"),
        ))));
        let (mut state, _) = checkpoint_state(roles, data).await;
        let (tx, mut rx) = mpsc::channel(256);
        state.sessions.get_mut(&1).unwrap().channel = ChannelHandle::test_channel(tx);
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        state.rebuild_player_properties(1);
        let guild_id = state
            .guild_store
            .create(
                role_id,
                "cart-attacker".into(),
                1,
                1,
                1,
                String::new(),
                Vec::new(),
                now,
            )
            .await
            .unwrap();
        {
            let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
            role.scene = 20222;
            role.row.scene_entry = 20222;
            role.instance_id = 0;
            role.pos = [405.0, 0.0, 505.0];
            role.scene_loading = false;
            role.dead = false;
        }
        let cart = territory_escort::EscortCartState {
            id: 1,
            guild: guild_id + 1,
            owner: role_id,
            round: 1,
            cart_type: territory_escort::ESCORT_CART_NORMAL,
            point: 1,
            count: 10,
            origin_count: 10,
            damage_tier: 0,
            current_hp: 1_000,
            started: 0,
            scene: 20222,
        };
        let mut ledger = territory_escort::EscortLedger {
            season_start: i64::try_from(state.config.server_open_time_secs).unwrap_or(i64::MAX),
            play_book: territory_escort::ESCORT_PLAY_BOOK as i32,
            next_cart_id: 2,
            next_cargo_id: 1,
            ..Default::default()
        };
        ledger.carts.insert(cart.id, cart);
        let runtime = territory_escort::EscortRuntime::from_ledger(ledger).unwrap();
        let store = ro3_db::EscortStore::new(state.roles.db().clone());
        let role_bytes = runtime
            .snapshot()
            .roles
            .into_iter()
            .map(|(id, state)| (id, state.to_json().unwrap()))
            .collect();
        store
            .save_snapshot(runtime.ledger().to_json().unwrap(), role_bytes, Vec::new())
            .await
            .unwrap();
        state.territory_escort = runtime;
        let spec = territory_escort::EscortCartActorSpec {
            cart_id: 1,
            entity_template_id: 4_910_001,
            position: [405.0, 0.0, 505.0],
            max_hp: 1_000,
            hp: 1_000,
        };
        state
            .dungeon_rt
            .territory_escort_carts
            .sync(
                state.territory_escort.ledger(),
                std::slice::from_ref(&spec),
                true,
                |_| Some(9_005),
            )
            .unwrap();
        let swing = PendingSwing {
            role: role_id,
            target: 9_005,
            skill: 600101,
            session_id: 1,
            at_ms: now_ms(),
            heal: false,
            buff: false,
            area: false,
            center: [405.0, 0.0, 505.0],
            face: 0.0,
            started_ms: now_ms(),
            chant_ms: 0,
        };
        assert!(
            territory_escort::EscortConfig::from_data(state.world_data.data())
                .stage_at(now, territory_escort::ESCORT_PLAY_BOOK)
                .is_some()
        );
        let membership = state.guild_store.for_role(role_id).await.unwrap().unwrap();
        assert_eq!(membership.0.id, guild_id);
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .properties = vec![
            AoIProperty {
                idx: i64::from(attr::ATK),
                data: 5_000,
                base_data: 5_000,
            },
            AoIProperty {
                idx: i64::from(attr::HIT),
                data: 10_000,
                base_data: 10_000,
            },
        ];
        let role = state.sessions[&1].role.as_ref().unwrap();
        assert!(attacker_stats(&role.properties, role.row.level).atk > 0);
        {
            let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
            role.pos[0] += 10.0;
            role.face = 1.5;
        }
        state.join_scene(1);
        state.role_owner.insert(role_id, 1);
        state.sync_territory_escort_cart_actors();
        let move_frames = chat_outputs(&mut rx);
        assert!(move_frames.iter().any(|(id, body)| {
            *id == msg_id::MOVEMENT_CHANGE
                && MovementChangeNtf::decode(body.as_slice())
                    .map(|notify| {
                        notify.uid == 9_005
                            && notify.movement_info.is_some_and(|info| {
                                info.pos.is_some_and(|pos| (pos.x - 412.0).abs() < 0.001)
                                    && (info.face - 1.5).abs() < 0.001
                            })
                    })
                    .unwrap_or(false)
        }));
        state.resolve_player_swing(swing, now_ms()).await;
        assert!(state.territory_escort.cart(1).is_none());
        assert!(state.dungeon_rt.territory_escort_carts.actor(1).is_none());
        assert!(matches!(
            state.monsters.get(&9_005).map(|unit| unit.life),
            Some(MonsterLife::Dead { .. })
        ));
        let persisted =
            territory_escort::EscortLedger::from_json(&store.load_ledger().await.unwrap().unwrap())
                .unwrap();
        assert!(!persisted.carts.contains_key(&1));
        let frames = chat_outputs(&mut rx);
        assert!(frames.iter().any(|(id, body)| {
            *id == msg_id::SKILL_HIT
                && SkillHitInfo::decode(body.as_slice())
                    .map(|hit| {
                        hit.dsts
                            .iter()
                            .any(|dst| dst.dst_id == 9_005 && dst.is_dead)
                    })
                    .unwrap_or(false)
        }));
        assert!(frames.iter().any(|(id, body)| {
            *id == territory_escort::MSG_ESCORT_CART_VAR_NTF
                && ro3_proto::romsg::TerritoryWarsEscortCartInfoChange::decode(body.as_slice())
                    .map(|notify| {
                        notify.uuid == 1
                            && notify.cart_varinfo.is_some_and(|info| {
                                info.cur_num == 4 && info.follow_player == role_id
                            })
                    })
                    .unwrap_or(false)
        }));
        assert!(frames.iter().any(|(id, body)| {
            *id == territory_escort::MSG_ESCORT_SCORE
                && ro3_proto::romsg::TerritoryWarsEscortGuildPlayerScoreRes::decode(body.as_slice())
                    .map(|score| score.score > 0 && score.award_states.len() == 5)
                    .unwrap_or(false)
        }));
        assert!(frames.iter().any(|(id, body)| {
            *id == territory_escort::MSG_ESCORT_CART_NTF
                && ro3_proto::romsg::TerritoryWarsEscortCartNtf::decode(body.as_slice())
                    .map(|notify| {
                        notify.reason
                            == ro3_proto::romsg::TerritoryWarEscortCartChangeReason::Destroy as i32
                            && notify.cart_info.is_some_and(|cart| {
                                cart.cart_id == 1 && cart.owner_player_id == role_id
                            })
                    })
                    .unwrap_or(false)
        }));
    }

    #[tokio::test]
    async fn shelter_warns_busies_boss_and_hits_only_exposed_players() {
        let (root, roles, _) = checkpoint_fixture();
        let _cleanup = TestRoot(root.clone());
        std::fs::write(
            root.join("data/config/NPCConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "7010001": {"_iID": 7010001, "_iNPCType": 2, "_kName": [1], "_iCamp": 1, "_iInteractID": [8, 9]},
                "5300010": {"_iID": 5300010, "_iNPCType": 1, "_iLevel": 10, "_iAttribute": 1, "_iElement": 1},
                "5300011": {"_iID": 5300011, "_iNPCType": 2, "_kName": [1], "_iCamp": 3, "_iInteractID": []}
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            root.join("data/config/AttriMonsterConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "1": {"_iID": 1, "_kAttri": [[101, 5000], [103, 100], [105, 0]]}
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            root.join("data/config/SkillConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "5340301": {"_iID": 5340301, "_iSkillHit": 10000, "_kDamageParam1": [10000], "_iDmgType": 1}
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            root.join("data/sceneeditor/map_b.json"),
            serde_json::to_vec(&serde_json::json!({
                "m_kBornPoints": [{"isDefault": true, "position": {"x": 405.0, "y": 0.0, "z": 505.0}, "direction": 0.0}],
                "m_kAllPoints": {"1": {"position": {"x": 405.0, "y": 0.0, "z": 505.0}, "direction": 0.0}},
                "kNpcList": {}
            }))
            .unwrap(),
        )
        .unwrap();
        let data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
            root.join("data"),
        ))));
        let (mut state, _) = checkpoint_state(roles, data).await;
        let (tx, mut rx) = mpsc::channel(256);
        state.sessions.get_mut(&1).unwrap().channel = ChannelHandle::test_channel(tx);
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        {
            let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
            role.scene = 20222;
            role.row.scene_entry = 20222;
            role.instance_id = 9007;
            role.pos = [415.0, 0.0, 505.0];
            role.hp = 1_000;
            role.dead = false;
            role.scene_loading = false;
            set_property(&mut role.properties, attr::HP, 1_000);
        }
        state.role_owner.insert(role_id, 1);
        state.join_scene(1);
        let template =
            ro3_data::MonsterTemplate::resolve(state.world_data.data(), 5300010).unwrap();
        let boss = state.spawn_monster(
            20222,
            9007,
            template,
            SpawnPoint {
                id: 0,
                x: 405.0,
                y: 0.0,
                z: 505.0,
                face: 0.0,
                config_id: 5300010,
            },
            -1,
            0,
        );
        let mut actors = scripted::SceneActors::new();
        let cover = scripted::SceneActor {
            npc: 5300011,
            point: 1,
            buffs: Vec::new(),
            offset: [6.0, 0.0],
            companion: false,
        };
        assert!(state
            .sync_scripted_actors(20222, 9007, &mut actors, std::slice::from_ref(&cover))
            .is_some());
        state.sync_aoi(1, false);
        state.instance_scripts.insert(
            9007,
            InstanceScript {
                scene: scripted::ScriptedScene {
                    id: 20222,
                    name: "shelter".into(),
                    steps: Vec::new(),
                    continues_to: 0,
                },
                step: 0,
                seen: HashSet::new(),
                hold_until: None,
                step_generation: 0,
                step_started: false,
                actors,
            },
        );
        let shelter = scripted::Shelter {
            boss: 5300010,
            cover: 5300011,
            tip: 4370002,
            skill: 5340301,
            every_ms: 20_000,
            warn_ms: 4_000,
            width: 1.5,
            depth: 6.0,
        };
        state.run_shelter_event(scripted::ShelterEvent {
            instance_id: 9007,
            scene: 20222,
            shelter,
            phase: scripted::ShelterPhase::Warn,
            due_at_ms: 0,
        });
        assert!(state.monsters[&boss.uid].busy_until_ms >= now_ms() + 3_900);
        assert!(chat_outputs(&mut rx)
            .iter()
            .any(|(id, _)| *id == scripted::SYSTEM_BOARD_CAST_MSG));

        let cover_uid = state.instance_scripts[&9007].actors.active()[0].uid;
        assert_eq!(
            state.instance_scripts[&9007]
                .actors
                .placement(cover_uid)
                .unwrap()
                .pos,
            [411.0, 0.0, 505.0]
        );
        state.run_shelter_event(scripted::ShelterEvent {
            instance_id: 9007,
            scene: 20222,
            shelter,
            phase: scripted::ShelterPhase::Strike,
            due_at_ms: 0,
        });
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().hp, 1_000);
        assert!(chat_outputs(&mut rx).is_empty());

        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [405.0, 0.0, 505.0];
        state.run_shelter_event(scripted::ShelterEvent {
            instance_id: 9007,
            scene: 20222,
            shelter,
            phase: scripted::ShelterPhase::Strike,
            due_at_ms: 0,
        });
        assert!(state.sessions[&1].role.as_ref().unwrap().hp < 1_000);
        assert!(chat_outputs(&mut rx)
            .iter()
            .any(|(id, _)| *id == msg_id::SKILL_HIT));
    }

    #[tokio::test]
    async fn dungeon_enter_leave_isolates_private_instance_and_recovers_return_point() {
        let (mut state, mut rx, _cleanup) = dungeon_progress_state().await;
        let first = state.sessions[&1].role.as_ref().unwrap().row.id;
        let (tx, _public_rx) = mpsc::channel(256);
        let mut public_role = card_role();
        public_role.row.id = 2;
        public_role.checkpoint.id = 2;
        public_role.scene = 20222;
        public_role.row.scene_entry = 20222;
        public_role.scene_generation = 1;
        public_role.scene_loading = false;
        let channel = ChannelHandle::test_channel(tx);
        state.live_channels.insert(channel.id());
        state.sessions.insert(
            2,
            Session {
                id: 2,
                account: "public".into(),
                channel,
                self_pending: false,
                reload_generation: None,
                deferred: RefCell::new(DeferredGame::default()),
                stage: Stage::InWorld,
                role: Some(public_role),
                settings: None,
                sync_versions: HashMap::new(),
                view_limit: crate::aoi::MAX_VIEW,
                name_board_limit: 1000,
                name_board_snapshot: RefCell::new(Vec::new()),
                initial_ready: false,
                interrupted_casts: Vec::new(),
                unit_team_id: 0,
            },
        );
        state.role_owner.insert(2, 2);
        state.live_transports.insert(2);
        state.join_scene(2);

        let rejected = EnterDungeonReq {
            scene_entry: 20222,
            init_data: Some(ro3_proto::romsg::DungeonInitData {
                multi_dungeon_init_data: Some(ro3_proto::romsg::MultiDungeonInitData {
                    multi_dungeon_id: 100,
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        };
        state
            .enter_dungeon(1, &rejected.encode_to_vec())
            .await
            .unwrap();
        let outputs = chat_outputs(&mut rx);
        assert_eq!(
            EnterDungeonRsp::decode(
                outputs
                    .iter()
                    .find(|(id, _)| *id == msg_id::DUNGEON_ENTER)
                    .unwrap()
                    .1
                    .as_slice()
            )
            .unwrap()
            .result,
            ERROR_PARAMETER
        );
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().instance_id, 0);

        state
            .enter_dungeon(
                1,
                &EnterDungeonReq {
                    scene_entry: 20222,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        let outputs = chat_outputs(&mut rx);
        assert!(outputs
            .iter()
            .any(|(id, _)| *id == msg_id::SWITCH_SCENE_LINE));
        let instance_id = state.sessions[&1].role.as_ref().unwrap().instance_id;
        assert!(instance_id > 0);
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().scene, 20222);
        let raw = state
            .roles
            .load_dungeon_state(first)
            .await
            .unwrap()
            .unwrap();
        let stored = dungeons::DungeonState::decode(&raw).unwrap();
        assert_eq!(stored.return_position.unwrap().scene, 10111);

        state
            .scene_loaded(
                1,
                &SceneLoadedReq {
                    scene_id: 20222,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await;
        let outputs = chat_outputs(&mut rx);
        let base = outputs
            .iter()
            .find(|(id, _)| *id == msg_id::DUNGEON_BASE_INFO)
            .unwrap();
        let base = DungeonBaseInfoNotify::decode(base.1.as_slice()).unwrap();
        assert_eq!(
            (base.dungeon_entry, base.dungeon_id, base.stage),
            (20222, instance_id, 1)
        );
        let private_uids = &state.instance_monsters[&instance_id];
        assert_eq!(private_uids.len(), 1);
        let monster_uid = *private_uids.iter().next().unwrap();
        assert_eq!(state.monsters[&monster_uid].instance_id, instance_id);
        assert!(state
            .scene_monsters
            .get(&20222)
            .is_none_or(|uids| !uids.contains(&monster_uid)));
        assert!(state.aoi[&1].contains(&aoi::Entity::Monster(monster_uid)));
        assert!(!state.aoi[&1].contains(&aoi::Entity::Role(2)));
        assert!(!state.aoi[&2].contains(&aoi::Entity::Role(first)));
        assert_eq!(state.dungeon_rt.instance_waves[&instance_id], 1);
        assert_eq!(state.monsters[&monster_uid].group_id, -1);
        state.kill_monster(monster_uid, now_ms());
        let _ = chat_outputs(&mut rx);
        assert_eq!(state.dungeon_rt.instance_waves[&instance_id], 2);
        assert!(matches!(
            state.monsters[&monster_uid].life,
            MonsterLife::Dead { .. }
        ));
        let next_alive: Vec<i64> = state.instance_monsters[&instance_id]
            .iter()
            .copied()
            .filter(|uid| {
                state
                    .monsters
                    .get(uid)
                    .is_some_and(|unit| unit.life == MonsterLife::Alive)
            })
            .collect();
        assert_eq!(next_alive.len(), 1);
        assert!(!next_alive.contains(&monster_uid));
        state.chat_join(1, &chat_join_req("4_20222"));
        let refused = chat_outputs(&mut rx);
        let (_, body) = refused
            .iter()
            .find(|(id, _)| *id == msg_id::JOIN_CHAT_CHANNEL)
            .unwrap();
        assert_eq!(
            JoinChatChannelRsp::decode(body.as_slice()).unwrap().result,
            ERROR_PARAMETER
        );

        state
            .leave_dungeon(1, &LeaveDungeonReq::default().encode_to_vec())
            .await
            .unwrap();
        let outputs = chat_outputs(&mut rx);
        assert!(outputs.iter().any(|(id, _)| *id == msg_id::DUNGEON_LEAVE));
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().instance_id, 0);
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().scene, 10111);
        assert!(!state.instance_monsters.contains_key(&instance_id));
        assert!(!state.monsters.contains_key(&monster_uid));
        state
            .scene_loaded(
                1,
                &SceneLoadedReq {
                    scene_id: 10111,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await;
        let _ = chat_outputs(&mut rx);
        let raw = state
            .roles
            .load_dungeon_state(first)
            .await
            .unwrap()
            .unwrap();
        assert!(dungeons::DungeonState::decode(&raw)
            .unwrap()
            .return_position
            .is_none());

        state
            .enter_dungeon(
                1,
                &EnterDungeonReq {
                    scene_entry: 20222,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        state
            .scene_loaded(
                1,
                &SceneLoadedReq {
                    scene_id: 20222,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await;
        let _ = chat_outputs(&mut rx);
        state.detach_role(1).await.unwrap();
        state.tick().await;
        state
            .select_role(
                1,
                &AccountLoginSelectRoleReq {
                    id: first,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        let recovered = state.sessions[&1].role.as_ref().unwrap();
        assert_eq!((recovered.scene, recovered.instance_id), (10111, 0));
        state
            .scene_loaded(
                1,
                &SceneLoadedReq {
                    scene_id: 10111,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await;
        let raw = state
            .roles
            .load_dungeon_state(first)
            .await
            .unwrap()
            .unwrap();
        assert!(dungeons::DungeonState::decode(&raw)
            .unwrap()
            .return_position
            .is_none());
        let (old_tx, mut rx) = mpsc::channel(256);
        let old_channel = ChannelHandle::test_channel(old_tx);
        state.live_channels.remove(&state.sessions[&1].channel.id());
        state.live_channels.insert(old_channel.id());
        state.sessions.get_mut(&1).unwrap().channel = old_channel;

        let multi_request = |mark_id| {
            EnterDungeonReq {
                scene_entry: 30333,
                init_data: Some(ro3_proto::romsg::DungeonInitData {
                    multi_dungeon_init_data: Some(ro3_proto::romsg::MultiDungeonInitData {
                        multi_dungeon_id: 101,
                        mark_id,
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            }
            .encode_to_vec()
        };
        state.enter_dungeon(1, &multi_request(2)).await.unwrap();
        let rejected = chat_outputs(&mut rx);
        let (_, body) = rejected
            .iter()
            .find(|(id, _)| *id == msg_id::DUNGEON_ENTER)
            .unwrap();
        assert_eq!(
            EnterDungeonRsp::decode(body.as_slice()).unwrap().result,
            ERROR_PARAMETER
        );
        state.enter_dungeon(1, &multi_request(1)).await.unwrap();
        let entered = chat_outputs(&mut rx);
        let (_, body) = entered
            .iter()
            .find(|(id, _)| *id == msg_id::DUNGEON_ENTER)
            .unwrap();
        assert_eq!(EnterDungeonRsp::decode(body.as_slice()).unwrap().result, 0);
        let multi_instance = state.sessions[&1].role.as_ref().unwrap().instance_id;
        assert!(multi_instance > 0);
        state
            .scene_loaded(
                1,
                &SceneLoadedReq {
                    scene_id: 30333,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await;
        let outputs = chat_outputs(&mut rx);
        let (_, body) = outputs
            .iter()
            .find(|(id, _)| *id == msg_id::DUNGEON_BASE_INFO)
            .unwrap();
        let base = DungeonBaseInfoNotify::decode(body.as_slice()).unwrap();
        let init = base.init_data.unwrap().multi_dungeon_init_data.unwrap();
        assert_eq!((init.multi_dungeon_id, init.mark_id), (101, 1));
        assert_eq!(state.dungeon_rt.instance_waves[&multi_instance], usize::MAX);
        let boss_uid = *state.instance_monsters[&multi_instance]
            .iter()
            .next()
            .unwrap();
        assert_eq!(state.monsters[&boss_uid].template.npc_id, 150003);
        state
            .instance_started_ms
            .insert(multi_instance, now_ms().saturating_sub(1234));
        state.kill_monster(boss_uid, now_ms());
        state.settle_kill_rewards().await;
        let settled = chat_outputs(&mut rx);
        let result = settled
            .iter()
            .find(|(id, _)| *id == msg_id::DUNGEON_RESULT)
            .map(|(_, body)| DungeonResNotify::decode(body.as_slice()).unwrap())
            .unwrap();
        assert_eq!(result.rewards.get(&501), Some(&2));
        assert_eq!(result.rewards.get(&7), Some(&5));
        assert_eq!(
            state
                .roles
                .load_items(first)
                .await
                .unwrap()
                .iter()
                .find(|item| item.entry == 501)
                .unwrap()
                .stack,
            2
        );
        assert_eq!(
            state.roles.load_currency(first).await.unwrap(),
            vec![(7, 5)]
        );
        let raw = state
            .roles
            .load_dungeon_state(first)
            .await
            .unwrap()
            .unwrap();
        let record = &dungeons::DungeonState::decode(&raw).unwrap().records["101:1"];
        assert!(record.passed);
        assert!(record.fastest_ms > 0);
        assert!(state
            .roles
            .load_items(first)
            .await
            .unwrap()
            .iter()
            .all(|item| item.entry != 502));
        let claim = |mark_id| {
            ClaimFirstPassAwardReq {
                multi_dungeon_id: 101,
                mark_id,
            }
            .encode_to_vec()
        };
        state.claim_dungeon_first_pass(1, &claim(1)).await.unwrap();
        let claimed = chat_outputs(&mut rx);
        let response = claimed
            .iter()
            .find(|(id, _)| *id == msg_id::DUNGEON_CLAIM_FIRST_PASS)
            .map(|(_, body)| ClaimFirstPassAwardResp::decode(body.as_slice()).unwrap())
            .unwrap();
        assert_eq!(response.result, 0);
        assert_eq!(
            state
                .roles
                .load_items(first)
                .await
                .unwrap()
                .iter()
                .filter(|item| item.entry == 502)
                .map(|item| item.stack)
                .sum::<i32>(),
            3
        );
        let raw = state
            .roles
            .load_dungeon_state(first)
            .await
            .unwrap()
            .unwrap();
        assert!(dungeons::DungeonState::decode(&raw)
            .unwrap()
            .first_pass_paid
            .contains("101:1"));
        state.claim_dungeon_first_pass(1, &claim(1)).await.unwrap();
        let duplicate = chat_outputs(&mut rx);
        let response = duplicate
            .iter()
            .find(|(id, _)| *id == msg_id::DUNGEON_CLAIM_FIRST_PASS)
            .map(|(_, body)| ClaimFirstPassAwardResp::decode(body.as_slice()).unwrap())
            .unwrap();
        assert_eq!(response.result, ERROR_REWARD_CLAIMED);
        assert_eq!(
            state
                .roles
                .load_items(first)
                .await
                .unwrap()
                .iter()
                .filter(|item| item.entry == 502)
                .map(|item| item.stack)
                .sum::<i32>(),
            3
        );
        state.completed_instances.remove(&multi_instance);
        state.complete_dungeon_instance(multi_instance).await;
        let replay = chat_outputs(&mut rx);
        let replay = replay
            .iter()
            .find(|(id, _)| *id == msg_id::DUNGEON_RESULT)
            .map(|(_, body)| DungeonResNotify::decode(body.as_slice()).unwrap())
            .unwrap();
        assert!(replay.rewards.is_empty());
        assert_eq!(
            state
                .roles
                .load_items(first)
                .await
                .unwrap()
                .iter()
                .find(|item| item.entry == 501)
                .unwrap()
                .stack,
            2
        );
        let mut recovered_items = state.sessions[&1].role.as_ref().unwrap().items.clone();
        recovered_items
            .iter_mut()
            .find(|item| item.entry == 501)
            .unwrap()
            .stack += 2;
        let recovery_payload = ro3_db::DungeonSettlementPayload {
            auction_clear: None,
            realm_first_pass: None,
            expected_state: Some(raw.clone()),
            state: raw,
            level: state.sessions[&1].role.as_ref().unwrap().row.level,
            exp: state.sessions[&1].role.as_ref().unwrap().row.exp,
            job_level: state.sessions[&1].role.as_ref().unwrap().row.job_level,
            job_exp: state.sessions[&1].role.as_ref().unwrap().row.job_exp,
            items: recovered_items,
            currency: vec![(7, 15)],
            rewards: [(501, 2), (7, 5)].into(),
            delta_version: 1,
            granted_exp: 0,
            granted_job_exp: 0,
            scene: 30333,
            dungeon_id: 123,
        };
        state
            .roles
            .stage_dungeon_settlement(
                "recovery-test".into(),
                first,
                &recovery_payload,
                now_secs() as i64,
            )
            .await
            .unwrap();
        assert_eq!(
            state
                .roles
                .pending_dungeon_journal(first)
                .await
                .unwrap()
                .len(),
            1
        );
        state.recover_dungeon_settlements(1).await;
        assert!(state
            .roles
            .pending_dungeon_journal(first)
            .await
            .unwrap()
            .is_empty());
        assert_eq!(
            state
                .roles
                .load_items(first)
                .await
                .unwrap()
                .iter()
                .find(|item| item.entry == 501)
                .unwrap()
                .stack,
            4
        );
        let recovered = chat_outputs(&mut rx);
        assert!(recovered
            .iter()
            .any(|(id, _)| *id == msg_id::DUNGEON_RESULT));
        assert!(state
            .dungeon_rt
            .pending_ejections
            .contains_key(&multi_instance));
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .scene_loading = true;
        state.dungeon_rt.pending_ejections.insert(multi_instance, 0);
        state.tick().await;
        assert_eq!(
            state.sessions[&1].role.as_ref().unwrap().instance_id,
            multi_instance
        );
        assert_eq!(state.dungeon_rt.ejection_attempts[&multi_instance], 1);
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .scene_loading = false;
        state.dungeon_rt.pending_ejections.insert(multi_instance, 0);
        state.tick().await;
        let role = state.sessions[&1].role.as_ref().unwrap();
        assert_eq!((role.instance_id, role.scene), (0, 10111));
        assert!(!state
            .dungeon_rt
            .pending_ejections
            .contains_key(&multi_instance));
    }

    #[tokio::test]
    async fn ordinary_dungeon_publishes_durable_auction_from_eligible_clear() {
        let (mut state, mut rx, cleanup) = dungeon_progress_state().await;
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        let guild_id = state
            .guild_store
            .create(
                role_id,
                "DungeonAuctionGuild".into(),
                1000,
                1,
                100,
                String::new(),
                Vec::new(),
                crate::now_secs() as i64,
            )
            .await
            .unwrap();
        let root = cleanup.0.clone();
        let mut boss: serde_json::Value = serde_json::from_slice(
            &std::fs::read(root.join("data/config/TenGameplayBossConfig.json")).unwrap(),
        )
        .unwrap();
        boss["201"]["_iGuildAward"] = serde_json::json!([[1, 900]]);
        let mut groups: serde_json::Value = serde_json::from_slice(
            &std::fs::read(root.join("data/config/MultiverseGroupConfig.json")).unwrap(),
        )
        .unwrap();
        groups["900"] =
            serde_json::json!({"_iID":900,"_iType":0,"_iValue_101":901,"_iValue_default":901});
        let mut awards: serde_json::Value = serde_json::from_slice(
            &std::fs::read(root.join("data/config/AwardConfig.json")).unwrap(),
        )
        .unwrap();
        awards["901"] = serde_json::json!([{"_kAward":[[502,1,1]]}]);
        let tabs: serde_json::Value = serde_json::json!({
            "4":{"_iID":4,"_iAuctionType":4,"_KTypeParam":[1]},
            "1002":{"_iID":1002,"_iAuctionType":1,"_kDailyActivity":[109]}
        });
        let prices: serde_json::Value = serde_json::json!({
            "502":{"_iID":502,"_iAuction":1,"_iAuctionPrice":500,"_iSellPrice":900,
                "_iBaseRaisePrice":50,"_iDungeonPrice":100,"_iDungeonPriceMax":700,
                "_iTimeLast":120,"_iCurrency":7,"_iTypeAttr":2}
        });
        for (name, value) in [
            ("TenGameplayBossConfig.json", boss),
            ("MultiverseGroupConfig.json", groups),
            ("AwardConfig.json", awards),
            ("AuctionTabConfig.json", tabs),
            ("AuctionConfig.json", prices),
        ] {
            std::fs::write(
                root.join("data/config").join(name),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
            root.join("data"),
        ))));
        state
            .enter_dungeon(
                1,
                &EnterDungeonReq {
                    scene_entry: 30333,
                    init_data: Some(ro3_proto::romsg::DungeonInitData {
                        multi_dungeon_init_data: Some(ro3_proto::romsg::MultiDungeonInitData {
                            multi_dungeon_id: 101,
                            mark_id: 1,
                            ..Default::default()
                        }),
                        ..Default::default()
                    }),
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        let instance_id = state.sessions[&1].role.as_ref().unwrap().instance_id;
        assert!(instance_id > 0);
        let _ = chat_outputs(&mut rx);
        state.complete_dungeon_instance(instance_id).await;
        let _ = state.tick_activity_auction_publications().await;
        let runs = state.roles.dungeon_auction_runs(true).await.unwrap();
        assert!(
            runs.is_empty(),
            "pending runs: {runs:?}; lots: {:?}",
            state
                .roles
                .guild_challenge_auction_lots(guild_id)
                .await
                .unwrap()
        );
        assert!(runs.is_empty());
        let lots = state
            .roles
            .guild_challenge_auction_lots(guild_id)
            .await
            .unwrap();
        assert_eq!(lots.len(), 1);
        assert_eq!(
            lots[0].auction_type,
            ro3_proto::romsg::AuctionType::Dungeon as i32
        );
        assert_eq!(lots[0].src_type, 4);
        assert_eq!(lots[0].run_id, instance_id);
        assert_eq!(lots[0].eligible, vec![role_id]);
        assert_eq!(
            (
                lots[0].entry,
                lots[0].bind,
                lots[0].price,
                lots[0].max_price
            ),
            (502, 1, 100, 700)
        );
        assert_eq!(lots[0].end - lots[0].start, 120);
        state.complete_dungeon_instance(instance_id).await;
        assert_eq!(
            state
                .roles
                .guild_challenge_auction_lots(guild_id)
                .await
                .unwrap()
                .len(),
            1
        );
        let _ = cleanup;
    }

    #[tokio::test]
    async fn guild_league_auction_publishes_win_loss_tiers_and_filters_participants() {
        let (mut state, _rx, cleanup) = dungeon_progress_state().await;
        let leader = state.sessions[&1].role.as_ref().unwrap().row.id;
        let mut roles = Vec::new();
        for index in 0..22 {
            roles.push(
                state
                    .roles
                    .create(NewRole {
                        account: &format!("league-auction-{index}"),
                        area: 1,
                        name: &format!("LeagueAuction{index}"),
                        sex: 1,
                        career: 1000,
                        hair: 0,
                        spawn: Spawn::default(),
                    })
                    .await
                    .unwrap(),
            );
        }
        let blue = state
            .guild_store
            .create(
                leader,
                "LeagueAuctionBlue".into(),
                1000,
                1,
                100,
                String::new(),
                Vec::new(),
                crate::now_secs() as i64,
            )
            .await
            .unwrap();
        for role in &roles[1..21] {
            state
                .guild_store
                .add_member(
                    blue,
                    role.id,
                    format!("Blue{}", role.id),
                    1000,
                    1,
                    10,
                    crate::now_secs() as i64,
                )
                .await
                .unwrap();
        }
        let red = state
            .guild_store
            .create(
                roles[21].id,
                "LeagueAuctionRed".into(),
                1000,
                1,
                100,
                String::new(),
                Vec::new(),
                crate::now_secs() as i64,
            )
            .await
            .unwrap();
        {
            let session = state.sessions.get_mut(&1).unwrap();
            let role = session.role.as_mut().unwrap();
            role.row.guild_id = blue;
        }
        let root = cleanup.0.clone();
        let ranks: serde_json::Value = serde_json::json!({
            "1":{"_iID":1,"_iRank":1,"_iGroupNum":1,
                "_kAuctionAwardList":[[1,900],[20,901]],
                "_kAuctionLoseAwardList":[[1,902]]}
        });
        let groups: serde_json::Value = serde_json::json!({
            "900":{"_iID":900,"_iType":0,"_iValue_101":910,"_iValue_default":910},
            "901":{"_iID":901,"_iType":0,"_iValue_101":911,"_iValue_default":911},
            "902":{"_iID":902,"_iType":0,"_iValue_101":912,"_iValue_default":912}
        });
        let awards: serde_json::Value = serde_json::json!({
            "910":[{"_kAward":[[502,1,0]]}],
            "911":[{"_kAward":[[502,2,0]]}],
            "912":[{"_kAward":[[502,3,0]]}]
        });
        let tabs: serde_json::Value = serde_json::json!({
            "1002":{"_iID":1002,"_iAuctionType":1,"_kDailyActivity":[109]}
        });
        let prices: serde_json::Value = serde_json::json!({
            "502":{"_iID":502,"_iAuction":1,"_iAuctionPrice":500,"_iSellPrice":900,
                "_iBaseRaisePrice":50,"_iCurrency":7,"_iTypeAttr":2}
        });
        let mut settings: serde_json::Value = serde_json::from_slice(
            &std::fs::read(root.join("data/config/GuildSettingConfig.json")).unwrap(),
        )
        .unwrap();
        for (key, value) in [
            ("GuildLeagueAuctionAwardNeedScore", 1000),
            ("GuildLeagueAuctionNeedScore", 20),
            ("GuildLeagueAuctionNeedNum", 20),
            ("GuildLeagueJoinAwardFailedMailID", 1124),
        ] {
            settings[key] = serde_json::json!({"_kValue":value});
        }
        let public: serde_json::Value = serde_json::json!({
            "GuildAuctionExhibit":{"_kValue":5},"GuildAuctionTime":{"_kValue":30}
        });
        for (name, value) in [
            ("GuildLeagueRankConfig.json", ranks),
            ("MultiverseGroupConfig.json", groups),
            ("AwardConfig.json", awards),
            ("AuctionTabConfig.json", tabs),
            ("AuctionConfig.json", prices),
            ("GuildSettingConfig.json", settings),
            ("PublicParamConfig.json", public),
        ] {
            std::fs::write(
                root.join("data/config").join(name),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
            root.join("data"),
        ))));
        state
            .guild_league_store
            .register(1, vec![(blue, 100), (red, 90)])
            .await
            .unwrap();
        state
            .guild_league_store
            .register_pairs(1, vec![(1, 1, 1, blue, red)])
            .await
            .unwrap();
        let participants = std::iter::once(ro3_db::dungeon_auction::GuildLeagueParticipantInput {
            role_id: leader,
            guild_id: blue,
            score: 20,
        })
        .chain((1..21).map(
            |index| ro3_db::dungeon_auction::GuildLeagueParticipantInput {
                role_id: roles[index].id,
                guild_id: blue,
                score: 20,
            },
        ))
        .chain(std::iter::once(
            ro3_db::dungeon_auction::GuildLeagueParticipantInput {
                role_id: roles[21].id,
                guild_id: red,
                score: 100,
            },
        ))
        .collect::<Vec<_>>();
        let input = guild_league::LeagueMatchSettlementInput {
            tournament_index: 1,
            tier: 1,
            group_order: 1,
            round: 1,
            pair: crate::league::LeaguePair {
                pair_order: 1,
                blue_guild_id: blue,
                red_guild_id: red,
            },
            finish: ro3_db::league::GuildLeagueMatchFinish::Scored {
                blue_score: 1200,
                red_score: 900,
            },
            reward_obligations: Vec::new(),
            participants: participants.clone(),
            ended_at: crate::now_secs() as i64,
        };
        let report = state.settle_league_match(input.clone()).await.unwrap();
        assert_eq!(
            report.match_settlement,
            ro3_db::league::GuildLeagueSettlement::Committed
        );
        state.publish_pending_guild_league_auctions().await.unwrap();
        let mailbox = ro3_db::social::MailboxStore::new(state.roles.db().clone());
        let red_mail = mailbox.load(roles[21].id).await.unwrap().unwrap();
        let red_mail = ro3_db::mailbox::decode(Some(red_mail)).unwrap();
        assert!(red_mail.letters.iter().any(|letter| {
            letter.template_id == 1124 && letter.source_key.starts_with("guild-league:")
        }));
        let blue_lots = state
            .roles
            .guild_challenge_auction_lots(blue)
            .await
            .unwrap();
        assert_eq!(blue_lots.len(), 2);
        let after_publish = state.roles.pending_guild_league_auctions().await.unwrap();
        assert!(after_publish.is_empty());
        assert!(blue_lots.iter().all(|lot| lot.eligible.len() == 21));
        assert!(blue_lots
            .iter()
            .all(|lot| lot.src_type == 1002 && lot.auction_type == 1));
        assert!(state
            .roles
            .guild_challenge_auction_lots(red)
            .await
            .unwrap()
            .is_empty());
        let mailbox = ro3_db::social::MailboxStore::new(state.roles.db().clone());
        let rejected = mailbox.load(roles[21].id).await.unwrap().unwrap();
        let rejected = ro3_db::mailbox::decode(Some(rejected)).unwrap();
        assert!(rejected.letters.iter().any(|letter| {
            letter.template_id == 1124 && letter.source_key.starts_with("guild-league:1:1:1:1:1:")
        }));
        let pending = state.roles.pending_guild_league_auctions().await.unwrap();
        assert!(pending.is_empty());
        state.publish_pending_guild_league_auctions().await.unwrap();
        assert_eq!(
            state
                .roles
                .guild_challenge_auction_lots(blue)
                .await
                .unwrap()
                .len(),
            2
        );
        assert!(state
            .roles
            .pending_guild_league_auctions()
            .await
            .unwrap()
            .is_empty());
        let replay = state.settle_league_match(input).await.unwrap();
        assert_eq!(
            replay.match_settlement,
            ro3_db::league::GuildLeagueSettlement::Replay
        );
        let _ = cleanup;
    }

    #[tokio::test]
    async fn party_multi_boss_shares_one_private_instance_and_return_barrier() {
        let (mut state, mut rx, _cleanup) = dungeon_progress_state().await;
        let first = state.sessions[&1].role.as_ref().unwrap().row.id;
        let stored_second = state
            .roles
            .create(NewRole {
                account: "party-dungeon",
                area: 1,
                name: "PartyDungeon2",
                sex: 1,
                career: 1000,
                hair: 0,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();
        let (tx2, mut rx2) = mpsc::channel(256);
        let channel2 = ChannelHandle::test_channel(tx2);
        let mut second_role = card_role();
        second_role.row.id = stored_second.id;
        second_role.checkpoint.id = stored_second.id;
        second_role.scene_generation = 1;
        second_role.scene_loading = false;
        state.live_channels.insert(channel2.id());
        state.sessions.insert(
            2,
            Session {
                id: 2,
                account: "party-dungeon".into(),
                channel: channel2,
                self_pending: false,
                reload_generation: None,
                deferred: RefCell::new(DeferredGame::default()),
                stage: Stage::InWorld,
                role: Some(second_role),
                settings: None,
                sync_versions: HashMap::new(),
                view_limit: crate::aoi::MAX_VIEW,
                name_board_limit: 1000,
                name_board_snapshot: RefCell::new(Vec::new()),
                initial_ready: false,
                interrupted_casts: Vec::new(),
                unit_team_id: 0,
            },
        );
        state.role_owner.insert(stored_second.id, 2);
        state.live_transports.insert(2);
        let party = ro3_db::PartyRow {
            team_id: 1,
            revision: 0,
            leader: first,
            created: 0,
            target_id: 0,
            min_battle_point: 0,
            description: String::new(),
            area: "1".into(),
            play_book_id: 0,
            members: vec![
                state.party_member(first).unwrap(),
                state.party_member(stored_second.id).unwrap(),
            ],
        };
        let saved = state
            .stores
            .party_store
            .commit(0, Some(party), None)
            .await
            .unwrap()
            .unwrap();
        state.parties.apply(party::PartyChange {
            team_id: saved.team_id,
            before: None,
            after: Some(saved.clone()),
        });
        let match_data = MatchData {
            multi_dungeon: Some(ro3_proto::romsg::MultiDungeonMatchData {
                dungeon_id: 30333,
                multi_dungeon_id: 101,
                mark_id: 1,
            }),
            match_entry_id: 9001,
            ..Default::default()
        };
        let start = StartMatchReq {
            match_entry_id: 9001,
            match_data: Some(match_data.clone()),
            ..Default::default()
        };
        state
            .start_dungeon_match(1, &start.encode_to_vec())
            .await
            .unwrap();
        for receiver in [&mut rx, &mut rx2] {
            let outputs = chat_outputs(receiver);
            let (_, body) = outputs
                .iter()
                .find(|(id, _)| *id == msg_id::DUNGEON_MATCH_START)
                .unwrap();
            assert_eq!(StartMatchResp::decode(body.as_slice()).unwrap().result, 0);
            assert!(outputs
                .iter()
                .any(|(id, _)| *id == msg_id::DUNGEON_MATCH_READY_NOTIFY));
        }
        state
            .cancel_dungeon_match(
                1,
                &CancelMatchReq {
                    match_entry_id: 9001,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        let cancelled = chat_outputs(&mut rx);
        assert!(cancelled
            .iter()
            .any(|(id, _)| *id == msg_id::DUNGEON_MATCH_CANCEL));
        assert!(chat_outputs(&mut rx2)
            .iter()
            .any(|(id, _)| *id == msg_id::DUNGEON_MATCH_CANCEL_NOTIFY));

        state
            .start_dungeon_match(1, &start.encode_to_vec())
            .await
            .unwrap();
        let _ = chat_outputs(&mut rx);
        let _ = chat_outputs(&mut rx2);
        let second_role = state.sessions[&2].role.as_ref().unwrap().row.id;
        state
            .remind_dungeon_match(
                1,
                &MatchReadyReminderReq {
                    match_entry_id: 9001,
                    player_id: first,
                    reminded_player_id: second_role,
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        assert!(chat_outputs(&mut rx)
            .iter()
            .any(|(id, _)| *id == msg_id::DUNGEON_MATCH_REMINDER));
        assert!(chat_outputs(&mut rx2)
            .iter()
            .any(|(id, _)| *id == msg_id::DUNGEON_MATCH_REMINDER_NOTIFY));
        state
            .remind_dungeon_match(
                1,
                &MatchReadyReminderReq {
                    match_entry_id: 9001,
                    player_id: first,
                    reminded_player_id: second_role,
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        let repeated = chat_outputs(&mut rx);
        let (_, body) = repeated
            .iter()
            .find(|(id, _)| *id == msg_id::DUNGEON_MATCH_REMINDER)
            .unwrap();
        assert_eq!(
            MatchReadyReminderResp::decode(body.as_slice())
                .unwrap()
                .result,
            ERROR_PARAMETER
        );
        for session_id in [1, 2] {
            let role_id = state.sessions[&session_id].role.as_ref().unwrap().row.id;
            state
                .ready_dungeon_match(
                    session_id,
                    &MatchReadyReq {
                        match_entry_id: 9001,
                        player_id: role_id,
                        is_ready: true,
                    }
                    .encode_to_vec(),
                )
                .await
                .unwrap();
        }
        let _ = chat_outputs(&mut rx);
        let _ = chat_outputs(&mut rx2);
        let instance_id = state.sessions[&1].role.as_ref().unwrap().instance_id;
        assert!(instance_id > 0);
        assert_eq!(
            state.sessions[&2].role.as_ref().unwrap().instance_id,
            instance_id
        );
        for role_id in [first, stored_second.id] {
            let raw = state
                .roles
                .load_dungeon_state(role_id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                dungeons::DungeonState::decode(&raw)
                    .unwrap()
                    .return_position
                    .unwrap()
                    .scene,
                10111
            );
        }
        for session_id in [1, 2] {
            state
                .scene_loaded(
                    session_id,
                    &SceneLoadedReq {
                        scene_id: 30333,
                        ..Default::default()
                    }
                    .encode_to_vec(),
                )
                .await;
        }
        let _ = chat_outputs(&mut rx);
        let _ = chat_outputs(&mut rx2);
        assert_eq!(state.instance_monsters[&instance_id].len(), 1);
        assert!(state.aoi[&1].contains(&aoi::Entity::Role(stored_second.id)));
        assert!(state.aoi[&2].contains(&aoi::Entity::Role(first)));
        state
            .leave_dungeon(1, &LeaveDungeonReq::default().encode_to_vec())
            .await
            .unwrap();
        assert!(state.instance_monsters.contains_key(&instance_id));
        assert_eq!(
            state.sessions[&2].role.as_ref().unwrap().instance_id,
            instance_id
        );
        state
            .leave_dungeon(2, &LeaveDungeonReq::default().encode_to_vec())
            .await
            .unwrap();
        assert!(!state.instance_monsters.contains_key(&instance_id));
        assert!(!state.instance_init.contains_key(&instance_id));
    }

    #[tokio::test]
    async fn dungeon_timeout_settles_failure_once_and_clears_actors() {
        let (mut state, mut rx, _cleanup) = dungeon_progress_state().await;
        state
            .enter_dungeon(
                1,
                &EnterDungeonReq {
                    scene_entry: 20222,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        let instance_id = state.sessions[&1].role.as_ref().unwrap().instance_id;
        state
            .scene_loaded(
                1,
                &SceneLoadedReq {
                    scene_id: 20222,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await;
        let _ = chat_outputs(&mut rx);
        assert!(!state.instance_monsters[&instance_id].is_empty());
        state.instance_deadlines.insert(instance_id, 0);
        state.tick().await;
        let failed = chat_outputs(&mut rx);
        let results = failed
            .iter()
            .filter(|(id, _)| *id == msg_id::DUNGEON_RESULT)
            .collect::<Vec<_>>();
        assert_eq!(results.len(), 1);
        let result = DungeonResNotify::decode(results[0].1.as_slice()).unwrap();
        assert_eq!(result.res, ro3_proto::romsg::DungeonRes::Fail as i32);
        assert!(state.instance_monsters.get(&instance_id).is_none());
        assert!(state
            .monsters
            .values()
            .all(|unit| unit.instance_id != instance_id));
        state.tick().await;
        assert_eq!(
            chat_outputs(&mut rx)
                .iter()
                .filter(|(id, _)| *id == msg_id::DUNGEON_RESULT)
                .count(),
            0
        );
    }

    #[tokio::test]
    async fn territory_login_sync_and_queries_publish_durable_ownership() {
        let (mut state, mut rx, _cleanup) = dungeon_progress_state().await;
        let founder = state.sessions[&1].role.as_ref().unwrap().row.id;
        state.send_territory_sync(1).await;
        let login = chat_outputs(&mut rx);
        assert!(login
            .iter()
            .any(|(id, _)| *id == msg_id::TERRITORY_STAGE_NOTIFY));
        assert!(login
            .iter()
            .any(|(id, _)| *id == msg_id::TERRITORY_MAP_NOTIFY));
        assert!(login
            .iter()
            .any(|(id, _)| *id == msg_id::TERRITORY_GUILD_NOTIFY));

        state
            .territory_map(
                1,
                &ro3_proto::romsg::TerritoryWarsGetMapDataReq {
                    point_ids: vec![3],
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        let outputs = chat_outputs(&mut rx);
        let (_, body) = outputs
            .iter()
            .find(|(id, _)| *id == msg_id::TERRITORY_MAP_QUERY)
            .unwrap();
        let response =
            ro3_proto::romsg::TerritoryWarsGetMapDataResp::decode(body.as_slice()).unwrap();
        assert_eq!(response.result, 0);
        assert_eq!(response.data.unwrap().point_datas[&3].zone_id, 1);

        let guild_id = state
            .guild_store
            .create(
                founder,
                "TerritoryOwner".into(),
                1000,
                1,
                100,
                String::new(),
                Vec::new(),
                crate::now_secs() as i64,
            )
            .await
            .unwrap();
        state
            .roles
            .db()
            .write(move |conn| {
                conn.execute("UPDATE guild SET materials = 100 WHERE id = ?1", [guild_id])?;
                Ok(())
            })
            .await
            .unwrap();
        state
            .guild_store
            .upgrade_guild_tech(
                guild_id,
                state.config.server_open_time_secs as i64,
                1,
                0,
                1,
                10,
            )
            .await
            .unwrap();
        state
            .territory_store
            .set_owners(vec![(1, guild_id), (2, guild_id), (3, guild_id)], 100)
            .await
            .unwrap();
        state
            .territory_map(
                1,
                &ro3_proto::romsg::TerritoryWarsGetMapDataReq::default().encode_to_vec(),
            )
            .await
            .unwrap();
        let outputs = chat_outputs(&mut rx);
        let (_, body) = outputs
            .iter()
            .find(|(id, _)| *id == msg_id::TERRITORY_MAP_QUERY)
            .unwrap();
        let response =
            ro3_proto::romsg::TerritoryWarsGetMapDataResp::decode(body.as_slice()).unwrap();
        let data = response.data.unwrap();
        for owner in [
            data.zone_datas[&1].strategy_guild_id,
            data.state_datas[&2].strategy_guild_id,
            data.point_datas[&3].strategy_guild_id,
        ] {
            assert_eq!(owner, guild_id);
        }
        assert_eq!(
            data.point_datas[&3]
                .strategy_guild_info
                .as_ref()
                .unwrap()
                .name,
            "TerritoryOwner"
        );

        state
            .territory_store
            .set_owners(vec![(2, 0)], 200)
            .await
            .unwrap();
        state
            .roles
            .db()
            .write(move |conn| {
                conn.execute(
                    "UPDATE guild SET auction_materials = 1000 WHERE id = ?1",
                    [guild_id],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        state
            .territory_auction_bid(
                1,
                &ro3_proto::romsg::TerritoryAuctionBidReq {
                    zone_id: 2,
                    target_bid: 100,
                    current_bid: 0,
                }
                .encode_to_vec(),
                false,
            )
            .await
            .unwrap();
        let bid = chat_outputs(&mut rx);
        if let Some((_, body)) = bid.iter().find(|(id, _)| *id == msg_id::COMMON_ERROR) {
            panic!(
                "auction bid failed: {:?}",
                ro3_proto::romsg::CommonErrorNtf::decode(body.as_slice()).unwrap()
            );
        }
        assert_eq!(
            ro3_proto::romsg::TerritoryAuctionBidRes::decode(
                bid.iter()
                    .find(|(id, _)| *id == msg_id::TERRITORY_AUCTION_BID)
                    .unwrap()
                    .1
                    .as_slice()
            )
            .unwrap()
            .actual_bid,
            100
        );
        let ranks = ro3_proto::romsg::TerritoryAuctionRankDataNtf::decode(
            bid.iter()
                .find(|(id, _)| *id == msg_id::TERRITORY_AUCTION_RANK_NOTIFY)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        assert_eq!(ranks.zones[0].entries[0].guild_id, guild_id);
        assert_eq!(ranks.zones[0].entries[0].bid_amount, 100);
        state
            .territory_auction_query(
                1,
                &ro3_proto::romsg::TerritoryAuctionQueryReq {}.encode_to_vec(),
                false,
            )
            .await
            .unwrap();
        assert!(chat_outputs(&mut rx)
            .iter()
            .any(|(id, _)| *id == msg_id::TERRITORY_AUCTION_RANK_NOTIFY));

        state
            .territory_auto_bid_set(
                1,
                &ro3_proto::romsg::TerritoryAutoBidSetReq {
                    zone_id: 2,
                    initial_bid: 200,
                    max_bid: 400,
                    style: 2,
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        let auto_set = chat_outputs(&mut rx);
        assert!(auto_set
            .iter()
            .any(|(id, _)| *id == msg_id::TERRITORY_AUTO_BID_SET));
        assert!(auto_set
            .iter()
            .any(|(id, _)| *id == msg_id::TERRITORY_AUTO_BID_NOTIFY));
        state
            .roles
            .db()
            .write(|conn| {
                conn.execute("UPDATE territory_auction_auto SET next_bid = 0", [])?;
                Ok(())
            })
            .await
            .unwrap();
        state.process_territory_auto_bids().await;
        let auto_bid = chat_outputs(&mut rx);
        assert!(auto_bid
            .iter()
            .any(|(id, _)| *id == msg_id::TERRITORY_AUTO_BID_NOTIFY));
        let bids = state
            .territory_store
            .auction_bids(
                state
                    .territory_auction_rounds
                    .iter()
                    .copied()
                    .next()
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            bids.iter()
                .find(|bid| bid.guild_id == guild_id)
                .unwrap()
                .amount,
            200
        );
        state
            .territory_auto_bid_cancel(
                1,
                &ro3_proto::romsg::TerritoryAutoBidCancelReq { zone_id: 2 }.encode_to_vec(),
            )
            .await
            .unwrap();
        let cancelled = chat_outputs(&mut rx);
        assert!(cancelled
            .iter()
            .any(|(id, _)| *id == msg_id::TERRITORY_AUTO_BID_CANCEL));
        let notice = ro3_proto::romsg::TerritoryAutoBidSettingChangeNtf::decode(
            cancelled
                .iter()
                .find(|(id, _)| *id == msg_id::TERRITORY_AUTO_BID_NOTIFY)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        assert_eq!(notice.is_active, 0);

        state
            .territory_store
            .enqueue_territory(founder, 3, 10111, [0.0, 0.0, 0.0], 100)
            .await
            .unwrap();
        state.territory_queue_roles.insert(founder);
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [10.0, 0.0, 10.0];
        state.process_territory_queue().await;
        let area = chat_outputs(&mut rx);
        assert_eq!(
            ro3_proto::romsg::TerritoryWarQueueAreaStatusNotify::decode(
                area.iter()
                    .find(|(id, _)| *id == msg_id::TERRITORY_QUEUE_AREA)
                    .unwrap()
                    .1
                    .as_slice()
            )
            .unwrap()
            .status,
            1
        );
        state
            .roles
            .db()
            .write(move |conn| {
                conn.execute(
                    "UPDATE territory_queue SET away_since = ?1 WHERE role_id = ?2",
                    (crate::now_secs() as i64 - 6, founder),
                )?;
                Ok(())
            })
            .await
            .unwrap();
        state.process_territory_queue().await;
        let expired = chat_outputs(&mut rx);
        assert_eq!(
            ro3_proto::romsg::TerritoryWarQueueNotify::decode(
                expired
                    .iter()
                    .find(|(id, _)| *id == msg_id::TERRITORY_QUEUE_NOTIFY)
                    .unwrap()
                    .1
                    .as_slice()
            )
            .unwrap()
            .exit_reason,
            7
        );
        state
            .territory_store
            .enqueue_territory(founder, 3, 10111, [0.0, 0.0, 0.0], 100)
            .await
            .unwrap();
        state
            .territory_queue_cancel(
                1,
                &ro3_proto::romsg::TerritoryWarQueueCancelReq {}.encode_to_vec(),
            )
            .await
            .unwrap();
        let queue_cancel = chat_outputs(&mut rx);
        assert_eq!(
            ro3_proto::romsg::TerritoryWarQueueCancelRes::decode(
                queue_cancel
                    .iter()
                    .find(|(id, _)| *id == msg_id::TERRITORY_QUEUE_CANCEL)
                    .unwrap()
                    .1
                    .as_slice()
            )
            .unwrap()
            .result,
            0
        );
        let queue_notice = ro3_proto::romsg::TerritoryWarQueueNotify::decode(
            queue_cancel
                .iter()
                .find(|(id, _)| *id == msg_id::TERRITORY_QUEUE_NOTIFY)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        assert_eq!(queue_notice.exit_reason, 3);
        assert!(state
            .territory_store
            .territory_queue(founder)
            .await
            .unwrap()
            .is_none());

        state
            .territory_stage(
                1,
                &ro3_proto::romsg::GetTerritoryWarsStageReq::default().encode_to_vec(),
            )
            .await
            .unwrap();
        let outputs = chat_outputs(&mut rx);
        let (_, body) = outputs
            .iter()
            .find(|(id, _)| *id == msg_id::TERRITORY_STAGE_QUERY)
            .unwrap();
        assert_eq!(
            ro3_proto::romsg::GetTerritoryWarsStageResp::decode(body.as_slice())
                .unwrap()
                .result,
            0
        );
        state
            .territory_guild(
                1,
                &ro3_proto::romsg::TerritoryWarsGetGuildDataReq::default().encode_to_vec(),
            )
            .await
            .unwrap();
        let outputs = chat_outputs(&mut rx);
        assert!(outputs
            .iter()
            .any(|(id, _)| *id == msg_id::TERRITORY_GUILD_QUERY));

        let queue_row = state
            .territory_store
            .enqueue_territory(
                founder,
                2,
                10111,
                state.sessions[&1].role.as_ref().unwrap().pos,
                crate::now_secs() as i64,
            )
            .await
            .unwrap();
        state.territory_queue_roles.insert(founder);
        state.process_territory_queue().await;
        let countdown = chat_outputs(&mut rx);
        assert_eq!(
            ro3_proto::romsg::TerritoryWarQueueEnterNotify::decode(
                countdown
                    .iter()
                    .find(|(id, _)| *id == msg_id::TERRITORY_QUEUE_ENTER_NOTIFY)
                    .unwrap()
                    .1
                    .as_slice()
            )
            .unwrap()
            .enter_time,
            (queue_row.joined + 3) * 1000
        );
        state
            .territory_store
            .remove_territory_queue(founder)
            .await
            .unwrap();
        state.territory_queue_roles.remove(&founder);

        state
            .admit_territory(
                1,
                2,
                20222,
                crate::now_secs() as i64 + 100,
                vec![guild_id],
                guild_id,
            )
            .await
            .unwrap();
        let instance_id = state.sessions[&1].role.as_ref().unwrap().instance_id;
        assert!(instance_id > 0);
        assert!(state.territory_instances.contains_key(&instance_id));
        state.refresh_guild_tech_attributes(1).await;
        assert_eq!(state.guild_tech_role_attrs[&founder], vec![(101, 10.0)]);
        state
            .territory_instances
            .get_mut(&instance_id)
            .unwrap()
            .phase = 2;
        state
            .scene_loaded(
                1,
                &SceneLoadedReq {
                    scene_id: 20222,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await;
        let loaded = chat_outputs(&mut rx);
        let base = ro3_proto::romsg::DungeonBaseInfoNotify::decode(
            loaded
                .iter()
                .find(|(id, _)| *id == msg_id::DUNGEON_BASE_INFO)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        let init = base.init_data.unwrap().territory_war_init_data.unwrap();
        assert_eq!(base.dungeon_id, instance_id);
        assert_eq!(init.guild_ids.get(&guild_id), Some(&guild_id));
        assert_eq!(init.point_war_zone_id_guild.get(&2), Some(&guild_id));
        assert!(init.end_time > crate::now_secs() as i64 * 1000);
        let objective_uid = state.territory_instances[&instance_id]
            .objective_uid
            .unwrap();
        assert_eq!(state.monsters[&objective_uid].template.npc_id, 5300003);
        assert_eq!(state.monsters[&objective_uid].instance_id, instance_id);
        assert!(state.aoi[&1].contains(&aoi::Entity::Monster(objective_uid)));
        state.ensure_territory_objective(instance_id);
        assert_eq!(state.instance_monsters[&instance_id].len(), 5);
        let field_uid = state.territory_instances[&instance_id].fields[0].uid;
        let field_pos = state.monsters[&field_uid].pos;
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = field_pos;
        {
            let instance = state.territory_instances.get_mut(&instance_id).unwrap();
            let field = instance
                .fields
                .iter_mut()
                .find(|field| field.uid == field_uid)
                .unwrap();
            field.challenger_guild = guild_id;
            field.progress = 90;
            instance.last_capture_tick = crate::now_ms() as i64 - 1000;
        }
        state.process_territory_capture().await;
        assert_eq!(
            state.territory_instances[&instance_id]
                .fields
                .iter()
                .find(|field| field.uid == field_uid)
                .unwrap()
                .owner_guild,
            guild_id
        );
        assert_eq!(
            state
                .territory_store
                .owners()
                .await
                .unwrap()
                .iter()
                .find(|owner| owner.zone_id == 100)
                .unwrap()
                .guild_id,
            guild_id
        );
        assert!(
            state
                .handle_territory_objective_kill(founder, field_uid)
                .await
        );
        assert!(
            !state
                .handle_territory_objective_kill(founder, field_uid)
                .await
        );
        assert_eq!(
            state.territory_instances[&instance_id]
                .scores
                .get(&guild_id),
            Some(&2)
        );
        state.record_territory_stat(instance_id, founder, 0, 123);
        state.record_territory_stat(instance_id, founder, 1, 45);
        state.record_territory_stat(instance_id, founder, 2, 67);
        state.record_territory_stat(instance_id, founder, 4, 1);
        assert!(
            state
                .capture_territory_objective(founder, objective_uid)
                .await
        );
        assert!(
            !state
                .capture_territory_objective(founder, objective_uid)
                .await
        );
        assert!(state.territory_instances[&instance_id].settled);
        assert_eq!(
            state
                .territory_store
                .guild_owners(guild_id)
                .await
                .unwrap()
                .iter()
                .find(|owner| owner.zone_id == 2)
                .unwrap()
                .guild_id,
            guild_id
        );
        let captured = chat_outputs(&mut rx);
        assert!(captured
            .iter()
            .any(|(id, _)| *id == msg_id::TERRITORY_MAP_NOTIFY));
        let result = ro3_proto::romsg::TerritoryWarsDungeonResultNotify::decode(
            captured
                .iter()
                .find(|(id, _)| *id == msg_id::TERRITORY_RESULT_NOTIFY)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        let result = result.common_result_info.unwrap();
        assert_eq!(result.win_entity_id, guild_id);
        assert_eq!(result.result_param, vec![guild_id, 2]);
        let stats = &result.scene_statistics[&instance_id].role_statistics[&founder];
        assert_eq!(stats.total_damage, 123);
        assert_eq!(stats.total_be_damage, 45);
        assert_eq!(stats.total_cure, 67);
        assert_eq!(stats.totalscore, 2);
        assert_eq!(stats.extra_data[&1021005].long_value, 1);
        assert!(state
            .territory_store
            .pending_territory_rewards(founder)
            .await
            .unwrap()
            .is_empty());
        assert_eq!(
            state
                .roles
                .load_items(founder)
                .await
                .unwrap()
                .iter()
                .find(|item| item.entry == 501)
                .unwrap()
                .stack,
            2
        );
        assert_eq!(
            state.roles.load_currency(founder).await.unwrap(),
            vec![(7, 7)]
        );
        assert_eq!(
            state
                .roles
                .load_items(founder)
                .await
                .unwrap()
                .iter()
                .filter(|item| item.entry == 502)
                .map(|item| item.stack)
                .sum::<i32>(),
            1
        );
        state
            .territory_instances
            .get_mut(&instance_id)
            .unwrap()
            .end_time = 0;
        state.expire_territory_instances().await;
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().instance_id, 0);
        assert!(!state.territory_instances.contains_key(&instance_id));
        assert!(state.instance_monsters.get(&instance_id).is_none());
    }

    #[tokio::test]
    async fn territory_timeout_awards_score_winner_instead_of_drawing() {
        let (mut state, mut rx, _cleanup) = dungeon_progress_state().await;
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        let guild_id = state
            .guild_store
            .create(
                role_id,
                "TimeoutWinner".into(),
                1000,
                1,
                100,
                String::new(),
                Vec::new(),
                crate::now_secs() as i64,
            )
            .await
            .unwrap();
        let instance_id = 99_001;
        state.territory_instances.insert(
            instance_id,
            crate::territory::TerritoryInstance {
                zone_id: 2,
                scene: 30333,
                start_time: 1,
                end_time: 0,
                owner: 0,
                guild_ids: vec![guild_id],
                npc_id: 5300003,
                point_id: 1,
                objective_uid: None,
                phase: 1,
                fields_spawned: false,
                fields: Vec::new(),
                scores: std::collections::HashMap::from([(guild_id, 2)]),
                role_stats: std::collections::HashMap::new(),
                last_capture_tick: 0,
                settled: false,
            },
        );
        {
            let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
            role.instance_id = instance_id;
            role.scene_loading = true;
        }
        state.expire_territory_instances().await;
        let instance = &state.territory_instances[&instance_id];
        assert!(instance.settled);
        assert_eq!(instance.owner, guild_id);
        let outputs = chat_outputs(&mut rx);
        let result = ro3_proto::romsg::TerritoryWarsDungeonResultNotify::decode(
            outputs
                .iter()
                .find(|(id, _)| *id == msg_id::TERRITORY_RESULT_NOTIFY)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        let result = result.common_result_info.unwrap();
        assert_eq!(result.result, 1);
        assert_eq!(result.win_entity_id, guild_id);
        assert_eq!(result.result_param, vec![guild_id, 2]);
        assert!(state
            .territory_store
            .pending_territory_rewards(role_id)
            .await
            .unwrap()
            .is_empty());
        assert_eq!(
            state
                .roles
                .load_items(role_id)
                .await
                .unwrap()
                .iter()
                .find(|item| item.entry == 501)
                .unwrap()
                .stack,
            2
        );
        assert_eq!(
            state
                .roles
                .load_items(role_id)
                .await
                .unwrap()
                .iter()
                .filter(|item| item.entry == 502)
                .map(|item| item.stack)
                .sum::<i32>(),
            1
        );
    }

    #[test]
    fn dungeon_match_group_picker_uses_whole_parties() {
        assert_eq!(pick_dungeon_groups(&[2, 2, 1], 5), Some(vec![0, 1, 2]));
        assert_eq!(pick_dungeon_groups(&[4, 3, 2], 5), Some(vec![1, 2]));
        assert_eq!(pick_dungeon_groups(&[3, 2], 4), None);
        assert_eq!(
            pick_dungeon_groups(&[1, 1, 1, 1], 4),
            Some(vec![0, 1, 2, 3])
        );
    }

    #[tokio::test]
    async fn cross_party_match_queue_forms_full_room_and_shares_instance() {
        let (mut state, rx, _cleanup) = dungeon_progress_state().await;
        let mut receivers = vec![rx];
        for session_id in 2..=4u64 {
            let stored = state
                .roles
                .create(NewRole {
                    account: "match-solo",
                    area: 1,
                    name: &format!("MatchSolo{session_id}"),
                    sex: 1,
                    career: 1000,
                    hair: 0,
                    spawn: Spawn::default(),
                })
                .await
                .unwrap();
            let (tx, receiver) = mpsc::channel(256);
            let channel = ChannelHandle::test_channel(tx);
            let mut role = card_role();
            role.row.id = stored.id;
            role.checkpoint.id = stored.id;
            role.scene_loading = false;
            state.live_channels.insert(channel.id());
            state.sessions.insert(
                session_id,
                Session {
                    id: session_id,
                    account: format!("match-solo-{session_id}"),
                    channel,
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
                    initial_ready: false,
                    interrupted_casts: Vec::new(),
                    unit_team_id: 0,
                },
            );
            state.role_owner.insert(stored.id, session_id);
            state.live_transports.insert(session_id);
            receivers.push(receiver);
        }
        let request = StartMatchReq {
            match_entry_id: 9002,
            match_data: Some(MatchData {
                multi_dungeon: Some(ro3_proto::romsg::MultiDungeonMatchData {
                    dungeon_id: 30333,
                    multi_dungeon_id: 102,
                    mark_id: 1,
                }),
                match_entry_id: 9002,
                ..Default::default()
            }),
            ..Default::default()
        };
        for session_id in 1..=3u64 {
            state
                .start_dungeon_match(session_id, &request.encode_to_vec())
                .await
                .unwrap();
            let _ = chat_outputs(&mut receivers[session_id as usize - 1]);
        }
        assert!(state.dungeon_matches.is_empty());
        assert_eq!(state.dungeon_rt.dungeon_match_queue[&9002].len(), 3);
        state
            .start_dungeon_match(4, &request.encode_to_vec())
            .await
            .unwrap();
        assert_eq!(state.dungeon_matches.len(), 1);
        let match_id = *state.dungeon_matches.keys().next().unwrap();
        assert_eq!(state.dungeon_matches[&match_id].members.len(), 4);
        assert!(state.dungeon_rt.dungeon_match_queue.get(&9002).is_none());
        for receiver in &mut receivers {
            let _ = chat_outputs(receiver);
        }
        for session_id in 1..=4u64 {
            let role_id = state.sessions[&session_id].role.as_ref().unwrap().row.id;
            state
                .ready_dungeon_match(
                    session_id,
                    &MatchReadyReq {
                        match_entry_id: 9002,
                        player_id: role_id,
                        is_ready: true,
                    }
                    .encode_to_vec(),
                )
                .await
                .unwrap();
        }
        for receiver in &mut receivers {
            let _ = chat_outputs(receiver);
        }
        let instance_id = state.sessions[&1].role.as_ref().unwrap().instance_id;
        assert!(instance_id > 0);
        for session_id in 1..=4u64 {
            assert_eq!(
                state.sessions[&session_id]
                    .role
                    .as_ref()
                    .unwrap()
                    .instance_id,
                instance_id
            );
        }
        assert!(state.dungeon_matches.is_empty());
        assert!(state.dungeon_match_by_session.is_empty());
    }

    #[tokio::test]
    async fn guild_responder_invites_cancel_and_expiry_refund_the_founder() {
        let (mut state, mut rx, _cleanup) = dungeon_progress_state().await;
        state.config.guild_founding = GuildFoundingMode::Responders;
        state.config.mail = Some(
            ro3_micro::MailService::new(
                state.roles.db().clone(),
                state.roles.clone(),
                ro3_micro::ActiveRoles::default(),
                ro3_micro::PushHub::default(),
            )
            .with_game_data(state.world_data.data().clone()),
        );
        let founder = state.sessions[&1].role.as_ref().unwrap().row.id;
        let stored = state
            .roles
            .create(NewRole {
                account: "founding-invite",
                area: 1,
                name: "InviteHelper",
                sex: 1,
                career: 1000,
                hair: 0,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();
        let (tx, mut helper_rx) = mpsc::channel(256);
        let channel = ChannelHandle::test_channel(tx);
        let mut helper_role = card_role();
        helper_role.row.id = stored.id;
        helper_role.checkpoint.id = stored.id;
        state.live_channels.insert(channel.id());
        state.sessions.insert(
            2,
            Session {
                id: 2,
                account: "founding-invite".into(),
                channel,
                self_pending: false,
                reload_generation: None,
                deferred: RefCell::new(DeferredGame::default()),
                stage: Stage::InWorld,
                role: Some(helper_role),
                settings: None,
                sync_versions: HashMap::new(),
                view_limit: crate::aoi::MAX_VIEW,
                name_board_limit: 1000,
                name_board_snapshot: RefCell::new(Vec::new()),
                initial_ready: false,
                interrupted_casts: Vec::new(),
                unit_team_id: 0,
            },
        );
        state.role_owner.insert(stored.id, 2);
        state.live_transports.insert(2);
        async fn give_cost(state: &mut LoopState, founder: i64) {
            let items = vec![card_item(1, 501, 0, 0, 2)];
            state
                .roles
                .save_bag(founder, items.clone(), vec![])
                .await
                .unwrap();
            state
                .sessions
                .get_mut(&1)
                .unwrap()
                .role
                .as_mut()
                .unwrap()
                .items = items;
        }
        give_cost(&mut state, founder).await;
        let create = |name: &str| ro3_proto::romsg::GuildCreateReq {
            name: name.into(),
            ..Default::default()
        };
        state
            .guild_create(1, &create("InviteGuild").encode_to_vec())
            .await
            .unwrap();
        let created = chat_outputs(&mut rx);
        let guild_id = created
            .iter()
            .find(|(id, _)| *id == msg_id::GUILD_FULL)
            .map(|(_, body)| ro3_proto::romsg::GuildFullInfoNtf::decode(body.as_slice()).unwrap())
            .unwrap()
            .guid;
        assert!(state.chat.join(2, "8_1"));
        state
            .guild_recruit(
                1,
                &ro3_proto::romsg::GuildRecruitReq {
                    content: "Join our founding".into(),
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        let recruit = chat_outputs(&mut rx);
        assert_eq!(
            ro3_proto::romsg::GuildRecruitResp::decode(
                recruit
                    .iter()
                    .find(|(id, _)| *id == msg_id::GUILD_RECRUIT)
                    .unwrap()
                    .1
                    .as_slice()
            )
            .unwrap()
            .result,
            0
        );
        let pushed = chat_outputs(&mut helper_rx);
        let (command, body) = crate::chat::parse_tunnel(
            pushed
                .iter()
                .find(|(id, _)| *id == msg_id::CHAT_TUNNEL_DOWN)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        assert_eq!(command, crate::chat::NOTIFY_NEW_TEXT);
        let message = crate::chat::NotifyNewTextChatMessage::decode(body)
            .unwrap()
            .msg
            .unwrap();
        assert_eq!(message.sender_id, founder.to_string());
        assert_eq!(message.receive_id, "8_1");
        let extra: serde_json::Value = serde_json::from_str(&message.extra_param).unwrap();
        assert_eq!(extra["templateId"], 100);
        assert!(extra["commonData"]
            .as_str()
            .unwrap()
            .contains(&guild_id.to_string()));
        state
            .guild_recruit(
                1,
                &ro3_proto::romsg::GuildRecruitReq {
                    content: "Again".into(),
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        assert_eq!(
            ro3_proto::romsg::GuildRecruitResp::decode(
                chat_outputs(&mut rx)
                    .iter()
                    .find(|(id, _)| *id == msg_id::GUILD_RECRUIT)
                    .unwrap()
                    .1
                    .as_slice()
            )
            .unwrap()
            .result,
            161
        );
        state
            .guild_helper_invite(
                1,
                &ro3_proto::romsg::InviteCreateHelperTokenReq {
                    invite_player_id: stored.id,
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        let invited = chat_outputs(&mut rx);
        let token = ro3_proto::romsg::InviteCreateHelperTokenRes::decode(
            invited
                .iter()
                .find(|(id, _)| *id == msg_id::GUILD_HELPER_INVITE)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        assert_eq!(token.result, 0);
        assert!(token.token > 0);
        let notice = chat_outputs(&mut helper_rx);
        assert_eq!(
            ro3_proto::romsg::InviteCreateHelperNotify::decode(
                notice
                    .iter()
                    .find(|(id, _)| *id == msg_id::GUILD_HELPER_INVITE_NOTIFY)
                    .unwrap()
                    .1
                    .as_slice()
            )
            .unwrap()
            .guild_id,
            guild_id
        );
        state
            .guild_helper_invite_ope(
                2,
                &ro3_proto::romsg::InviteCreateHelperOpeReq {
                    token: token.token,
                    agree: true,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        assert_eq!(
            ro3_proto::romsg::InviteCreateHelperOpeRes::decode(
                chat_outputs(&mut helper_rx)
                    .iter()
                    .find(|(id, _)| *id == msg_id::GUILD_HELPER_INVITE_OPE)
                    .unwrap()
                    .1
                    .as_slice()
            )
            .unwrap()
            .result,
            0
        );
        let _ = chat_outputs(&mut rx);
        assert_eq!(state.guild_store.members(guild_id).await.unwrap().len(), 2);
        state
            .guild_helper_invite_ope(
                2,
                &ro3_proto::romsg::InviteCreateHelperOpeReq {
                    token: token.token,
                    agree: true,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        assert_eq!(
            ro3_proto::romsg::InviteCreateHelperOpeRes::decode(
                chat_outputs(&mut helper_rx)
                    .iter()
                    .find(|(id, _)| *id == msg_id::GUILD_HELPER_INVITE_OPE)
                    .unwrap()
                    .1
                    .as_slice()
            )
            .unwrap()
            .result,
            crate::guilds::ERR_INVITATION_INVALID
        );
        state
            .guild_cancel_create(
                1,
                &ro3_proto::romsg::GuildCancelCreateReq {}.encode_to_vec(),
            )
            .await
            .unwrap();
        let cancelled = chat_outputs(&mut rx);
        assert_eq!(
            ro3_proto::romsg::GuildCancleCreateResp::decode(
                cancelled
                    .iter()
                    .find(|(id, _)| *id == msg_id::GUILD_CANCEL_CREATE)
                    .unwrap()
                    .1
                    .as_slice()
            )
            .unwrap()
            .result,
            0
        );
        assert!(state.guild_store.get(guild_id).await.unwrap().is_none());
        assert!(state
            .guild_store
            .for_role(stored.id)
            .await
            .unwrap()
            .is_none());
        assert_eq!(state.roles.load_items(founder).await.unwrap()[0].stack, 2);
        let mailbox = ro3_db::social::MailboxStore::new(state.roles.db().clone())
            .load(founder)
            .await
            .unwrap()
            .unwrap();
        let mailbox: serde_json::Value = serde_json::from_slice(&mailbox).unwrap();
        assert_eq!(mailbox["Letters"][0]["TemplateId"], 1018);
        assert_eq!(mailbox["Letters"][0]["ContentParams"][0], 24);
        assert_eq!(mailbox["Letters"][0]["ContentParams"][1], 3);
        let _ = chat_outputs(&mut helper_rx);

        give_cost(&mut state, founder).await;
        state
            .guild_create(1, &create("ExpiredGuild").encode_to_vec())
            .await
            .unwrap();
        let created = chat_outputs(&mut rx);
        let expired_id = created
            .iter()
            .find(|(id, _)| *id == msg_id::GUILD_FULL)
            .map(|(_, body)| ro3_proto::romsg::GuildFullInfoNtf::decode(body.as_slice()).unwrap())
            .unwrap()
            .guid;
        state
            .roles
            .db()
            .write(move |conn| {
                conn.execute(
                    "UPDATE guild SET helper_deadline = 0 WHERE id = ?1",
                    [expired_id],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        state.expire_guild_foundings().await;
        assert!(state.guild_store.get(expired_id).await.unwrap().is_none());
        assert_eq!(state.roles.load_items(founder).await.unwrap()[0].stack, 2);
        let mailbox = ro3_db::social::MailboxStore::new(state.roles.db().clone())
            .load(founder)
            .await
            .unwrap()
            .unwrap();
        let mailbox: serde_json::Value = serde_json::from_slice(&mailbox).unwrap();
        assert_eq!(mailbox["Letters"][1]["TemplateId"], 1018);
        let _ = chat_outputs(&mut rx);
    }

    #[tokio::test]
    async fn guild_responders_queue_approve_and_form_a_normal_guild() {
        let (mut state, mut rx, _cleanup) = dungeon_progress_state().await;
        state.config.guild_founding = GuildFoundingMode::Responders;
        state.config.mail = Some(
            ro3_micro::MailService::new(
                state.roles.db().clone(),
                state.roles.clone(),
                ro3_micro::ActiveRoles::default(),
                ro3_micro::PushHub::default(),
            )
            .with_game_data(state.world_data.data().clone()),
        );
        let founder = state.sessions[&1].role.as_ref().unwrap().row.id;
        let cost_items = vec![card_item(1, 501, 0, 0, 2)];
        state
            .roles
            .save_bag(founder, cost_items.clone(), vec![])
            .await
            .unwrap();
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .items = cost_items;
        let mut receivers = Vec::new();
        for session_id in 2..=3u64 {
            let stored = state
                .roles
                .create(NewRole {
                    account: "founding-helper",
                    area: 1,
                    name: &format!("Helper{session_id}"),
                    sex: 1,
                    career: 1000,
                    hair: 0,
                    spawn: Spawn::default(),
                })
                .await
                .unwrap();
            let (tx, receiver) = mpsc::channel(256);
            let channel = ChannelHandle::test_channel(tx);
            let mut role = card_role();
            role.row.id = stored.id;
            role.checkpoint.id = stored.id;
            state.live_channels.insert(channel.id());
            state.sessions.insert(
                session_id,
                Session {
                    id: session_id,
                    account: "founding-helper".into(),
                    channel,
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
                    initial_ready: false,
                    interrupted_casts: Vec::new(),
                    unit_team_id: 0,
                },
            );
            state.role_owner.insert(stored.id, session_id);
            state.live_transports.insert(session_id);
            receivers.push(receiver);
        }

        state
            .guild_create(
                1,
                &ro3_proto::romsg::GuildCreateReq {
                    name: "Responders".into(),
                    announce: "found together".into(),
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        let created = chat_outputs(&mut rx);
        let guild_id = created
            .iter()
            .find(|(id, _)| *id == msg_id::GUILD_FULL)
            .map(|(_, body)| ro3_proto::romsg::GuildFullInfoNtf::decode(body.as_slice()).unwrap())
            .unwrap()
            .guid;
        assert!(guild_id > 0);
        let pre = created
            .iter()
            .find(|(id, _)| *id == msg_id::GUILD_FULL)
            .map(|(_, body)| ro3_proto::romsg::GuildFullInfoNtf::decode(body.as_slice()).unwrap())
            .unwrap();
        assert_eq!(pre.status, ro3_proto::romsg::GuildStatus::PreCreate as i32);
        assert!(pre.create_helper_end_time > crate::now_ms() as i64);
        assert_eq!(pre.max_create_helper_num, 3);
        assert!(state.roles.load_items(founder).await.unwrap().is_empty());
        for enabled in [true, false] {
            state
                .guild_edit(
                    1,
                    &ro3_proto::romsg::GuildEditReq {
                        tp: 7,
                        auto_create_helper: enabled,
                        ..Default::default()
                    }
                    .encode_to_vec(),
                )
                .await
                .unwrap();
            let edited = chat_outputs(&mut rx);
            assert_eq!(
                ro3_proto::romsg::GuildEditResp::decode(
                    edited
                        .iter()
                        .find(|(id, _)| *id == msg_id::GUILD_EDIT)
                        .unwrap()
                        .1
                        .as_slice()
                )
                .unwrap()
                .result,
                0
            );
            assert_eq!(
                state
                    .guild_store
                    .founding(guild_id)
                    .await
                    .unwrap()
                    .unwrap()
                    .auto_create_helper,
                enabled
            );
        }

        let recommend = || ro3_proto::romsg::PullRecommendPlayersReq {
            r#type: 0,
            label: ro3_proto::romsg::RecommendLabel::InviteJoinGuildHelper as i32,
        };
        state
            .guild_recommend_players(1, &recommend().encode_to_vec())
            .await
            .unwrap();
        let recommended = chat_outputs(&mut rx);
        let list = ro3_proto::romsg::PullRecommendPlayersRes::decode(
            recommended
                .iter()
                .find(|(id, _)| *id == msg_id::GUILD_RECOMMEND_PLAYERS)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        assert_eq!(list.result, 0);
        assert_eq!(list.recommend_list.len(), 2);
        assert!(list.recommend_list.iter().all(|player| !player.is_invited));
        state
            .guild_recommend_players(1, &recommend().encode_to_vec())
            .await
            .unwrap();
        assert_eq!(
            ro3_proto::romsg::PullRecommendPlayersRes::decode(
                chat_outputs(&mut rx)
                    .iter()
                    .find(|(id, _)| *id == msg_id::GUILD_RECOMMEND_PLAYERS)
                    .unwrap()
                    .1
                    .as_slice()
            )
            .unwrap()
            .result,
            10023
        );

        for (index, session_id) in (2..=3u64).enumerate() {
            state
                .guild_helper_respond(
                    session_id,
                    &ro3_proto::romsg::GuildCreateHelperOpeReq {
                        guild_ids: vec![guild_id],
                        ..Default::default()
                    }
                    .encode_to_vec(),
                )
                .await
                .unwrap();
            let response = chat_outputs(&mut receivers[index]);
            assert!(
                ro3_proto::romsg::GuildCreateHelperOpeResp::decode(
                    response
                        .iter()
                        .find(|(id, _)| *id == msg_id::GUILD_HELPER_RESPOND)
                        .unwrap()
                        .1
                        .as_slice()
                )
                .unwrap()
                .helper_result[0]
                    .success
            );
            if index == 0 {
                let founder_output = chat_outputs(&mut rx);
                assert_eq!(
                    ro3_proto::romsg::GuildRedotNotify::decode(
                        founder_output
                            .iter()
                            .find(|(id, _)| *id == msg_id::GUILD_HELPER_REDOT)
                            .unwrap()
                            .1
                            .as_slice()
                    )
                    .unwrap()
                    .count,
                    1
                );
            }
        }
        assert_eq!(state.guild_store.helpers(guild_id).await.unwrap().len(), 2);
        state
            .guild_helper_pull(
                1,
                &ro3_proto::romsg::PullCreateHelperApplyReq {}.encode_to_vec(),
            )
            .await
            .unwrap();
        let pulled = chat_outputs(&mut rx);
        assert_eq!(
            ro3_proto::romsg::PullCreateHelperApplyRes::decode(
                pulled
                    .iter()
                    .find(|(id, _)| *id == msg_id::GUILD_HELPER_PULL)
                    .unwrap()
                    .1
                    .as_slice()
            )
            .unwrap()
            .create_helper_apply_data
            .len(),
            2
        );

        state
            .guild_helper_decide(
                1,
                &ro3_proto::romsg::CreateHelperApplyOpeReq {
                    agree: true,
                    is_batch: true,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        let decided = chat_outputs(&mut rx);
        let decision = ro3_proto::romsg::CreateHelperApplyOpeRes::decode(
            decided
                .iter()
                .find(|(id, _)| *id == msg_id::GUILD_HELPER_DECIDE)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        assert_eq!(decision.result, 0);
        assert_eq!(decision.player_id_list.len(), 2);
        let formed = decided
            .iter()
            .rev()
            .find(|(id, _)| *id == msg_id::GUILD_FULL)
            .map(|(_, body)| ro3_proto::romsg::GuildFullInfoNtf::decode(body.as_slice()).unwrap())
            .unwrap();
        assert_eq!(formed.status, ro3_proto::romsg::GuildStatus::Normal as i32);
        assert_eq!(formed.member_info.len(), 3);
        assert!(state
            .guild_store
            .helpers(guild_id)
            .await
            .unwrap()
            .is_empty());
        let mailbox = ro3_db::social::MailboxStore::new(state.roles.db().clone())
            .load(founder)
            .await
            .unwrap()
            .unwrap();
        let mailbox: serde_json::Value = serde_json::from_slice(&mailbox).unwrap();
        let founded = &mailbox["Letters"][0];
        assert_eq!(founded["TemplateId"], 1017);
        assert_eq!(founded["ContentParams"][0], "Responders");
        state
            .guild_event(
                1,
                &ro3_proto::romsg::GuildEventReq {
                    count: 20,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        let events = chat_outputs(&mut rx);
        let event = ro3_proto::romsg::GuildEventResp::decode(
            events
                .iter()
                .find(|(id, _)| *id == msg_id::GUILD_EVENT)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        let founding = event
            .datas
            .iter()
            .find(|event| event.data.as_ref().unwrap().event_cfg_id == 13)
            .unwrap()
            .data
            .as_ref()
            .unwrap();
        assert_eq!(founding.player_id.len(), 3);
        assert_eq!(founding.param.as_ref().unwrap().param[0].str_param, "Hero");
        assert!(founding
            .param
            .as_ref()
            .unwrap()
            .param
            .iter()
            .all(|param| { param.tp == ro3_proto::romsg::LanguageParamType::Str as i32 }));
        for receiver in &mut receivers {
            let _ = chat_outputs(receiver);
        }
    }

    #[tokio::test]
    async fn guild_league_queries_publish_calendar_and_empty_brackets() {
        let (mut state, mut rx, _cleanup) = dungeon_progress_state().await;
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        let guild_id = state
            .guild_store
            .create(
                role_id,
                "LeagueGuild".into(),
                1000,
                1,
                100,
                String::new(),
                Vec::new(),
                crate::now_secs() as i64,
            )
            .await
            .unwrap();
        let second = state
            .roles
            .create(NewRole {
                account: "league-second",
                area: 1,
                name: "LeagueSecond",
                sex: 1,
                career: 1000,
                hair: 0,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();
        state
            .guild_store
            .create(
                second.id,
                "LeagueGuild2".into(),
                1000,
                1,
                50,
                String::new(),
                Vec::new(),
                crate::now_secs() as i64,
            )
            .await
            .unwrap();
        for index in 0..6 {
            let role = state
                .roles
                .create(NewRole {
                    account: "league-extra",
                    area: 1,
                    name: &format!("LeagueExtra{index}"),
                    sex: 1,
                    career: 1000,
                    hair: 0,
                    spawn: Spawn::default(),
                })
                .await
                .unwrap();
            state
                .guild_store
                .create(
                    role.id,
                    format!("LeagueExtraGuild{index}"),
                    1000,
                    1,
                    10,
                    String::new(),
                    Vec::new(),
                    crate::now_secs() as i64,
                )
                .await
                .unwrap();
        }
        let (week_start, previous_week_start) = state.guild_week_starts(crate::now_secs() as i64);
        for (guild, _) in state.guild_store.list("", 100).await.unwrap() {
            state
                .roles
                .save_bag(guild.leader_id, vec![], vec![(106, 100)])
                .await
                .unwrap();
            state
                .guild_store
                .deposit_guild_currencies(
                    guild.leader_id,
                    guild.id,
                    vec![(106, 100)],
                    previous_week_start,
                    previous_week_start - 7 * 86_400,
                )
                .await
                .unwrap();
            state
                .guild_store
                .guild_activity(guild.id, week_start, previous_week_start)
                .await
                .unwrap();
        }
        state
            .guild_league_mgr(
                1,
                &ro3_proto::romsg::GetGuildLeagueMgrDataReq {
                    playerid: role_id,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        let mgr = chat_outputs(&mut rx);
        let response = ro3_proto::romsg::GetGuildLeagueMgrDataRsp::decode(
            mgr.iter()
                .find(|(id, _)| *id == msg_id::GUILD_LEAGUE_MGR)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        assert_eq!(response.result, 0);
        assert!(response.activity_info.is_some());
        assert_eq!(response.rank_guild_info.len(), 8);
        assert_eq!(response.rank_guild_info[0].guild_id, guild_id);
        assert_eq!(response.my_guild_info.unwrap().guild_id, guild_id);
        state
            .guild_league_info(
                1,
                &ro3_proto::romsg::GetGuildLeagueInfoReq { playerid: role_id }.encode_to_vec(),
            )
            .await
            .unwrap();
        let info = chat_outputs(&mut rx);
        assert!(ro3_proto::romsg::GetGuildLeagueInfoRsp::decode(
            info.iter()
                .find(|(id, _)| *id == msg_id::GUILD_LEAGUE_INFO)
                .unwrap()
                .1
                .as_slice()
        )
        .unwrap()
        .info
        .unwrap()
        .history
        .is_empty());
        state
            .guild_league_group(
                1,
                &ro3_proto::romsg::GetGuildLeagueGroupInfoReq {
                    playerid: role_id,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        let group = chat_outputs(&mut rx);
        let response = ro3_proto::romsg::GetGuildLeagueGroupInfoRsp::decode(
            group
                .iter()
                .find(|(id, _)| *id == msg_id::GUILD_LEAGUE_GROUP)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        assert_eq!(response.result, 0);
        assert_eq!(response.info.len(), 4);
        assert!(response.info[0].blue_guild.is_some());
        assert!(response.info[0].red_guild.is_some());

        state
            .enter_dungeon(
                1,
                &EnterDungeonReq {
                    scene_entry: 2210101,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        let entered = chat_outputs(&mut rx);
        assert_eq!(
            EnterDungeonRsp::decode(
                entered
                    .iter()
                    .find(|(id, _)| *id == msg_id::DUNGEON_ENTER)
                    .unwrap()
                    .1
                    .as_slice()
            )
            .unwrap()
            .result,
            0
        );
        let instance_id = state.sessions[&1].role.as_ref().unwrap().instance_id;
        assert!(instance_id > 0);
        assert!(state.league_instance_data.contains_key(&instance_id));
        state
            .scene_loaded(
                1,
                &SceneLoadedReq {
                    scene_id: 2210101,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await;
        let loaded = chat_outputs(&mut rx);
        let base = ro3_proto::romsg::DungeonBaseInfoNotify::decode(
            loaded
                .iter()
                .find(|(id, _)| *id == msg_id::DUNGEON_BASE_INFO)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        let init = base.init_data.unwrap().guild_league_init_str.unwrap();
        assert_eq!(init.cur_stage, 1);
        assert!(init.info.unwrap().blue_guild.is_some());

        state
            .league_instance_data
            .get_mut(&instance_id)
            .unwrap()
            .end_time = 0;
        state.settle_due_league_matches().await;
        let settled = chat_outputs(&mut rx);
        let result = ro3_proto::romsg::GuildLeagueDungeonResultNtf::decode(
            settled
                .iter()
                .find(|(id, _)| *id == msg_id::GUILD_LEAGUE_RESULT)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        assert_eq!(result.result, 0);
        assert!(result.history.unwrap().result_info.is_some());
        state
            .guild_league_info(
                1,
                &ro3_proto::romsg::GetGuildLeagueInfoReq { playerid: role_id }.encode_to_vec(),
            )
            .await
            .unwrap();
        let history = chat_outputs(&mut rx);
        assert_eq!(
            ro3_proto::romsg::GetGuildLeagueInfoRsp::decode(
                history
                    .iter()
                    .find(|(id, _)| *id == msg_id::GUILD_LEAGUE_INFO)
                    .unwrap()
                    .1
                    .as_slice()
            )
            .unwrap()
            .info
            .unwrap()
            .history
            .len(),
            1
        );
        let tournament = guild_league::current_tournament(
            state.world_data.data(),
            state.config.server_open_time_secs as i64,
            state.config.utc_offset_seconds,
            crate::now_secs() as i64,
        )
        .unwrap();
        let group = state
            .guild_league_store
            .pairs(tournament.index as i64)
            .await
            .unwrap()
            .into_iter()
            .find(|pair| pair.blue_guild_id == guild_id || pair.red_guild_id == guild_id)
            .unwrap();
        for pair in state
            .guild_league_store
            .pairs(tournament.index as i64)
            .await
            .unwrap()
            .iter()
            .filter(|pair| pair.tier == group.tier && pair.group_order == group.group_order)
        {
            state
                .guild_league_store
                .settle_match(
                    tournament.index as i64,
                    1,
                    pair.pair_order,
                    pair.blue_guild_id,
                    pair.red_guild_id,
                    crate::now_secs() as i64,
                )
                .await
                .unwrap();
        }
        let semifinal = state
            .league_pairs_for_round(tournament, 2, group.tier, group.group_order)
            .await;
        assert_eq!(semifinal.len(), 4);
        assert!(semifinal.iter().all(|pair| pair.1 > 0 && pair.2 > 0));
    }

    #[tokio::test]
    async fn guild_create_invite_ack_kick_leave_and_disband_are_durable() {
        let (mut state, mut rx, _cleanup) = dungeon_progress_state().await;
        let first = state.sessions[&1].role.as_ref().unwrap().row.id;
        let stored_second = state
            .roles
            .create(NewRole {
                account: "guild-world",
                area: 1,
                name: "GuildMember",
                sex: 1,
                career: 1000,
                hair: 0,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();
        let (tx2, mut rx2) = mpsc::channel(256);
        let channel2 = ChannelHandle::test_channel(tx2);
        let mut second_role = card_role();
        second_role.row.id = stored_second.id;
        second_role.checkpoint.id = stored_second.id;
        second_role.scene_loading = false;
        state.live_channels.insert(channel2.id());
        state.sessions.insert(
            2,
            Session {
                id: 2,
                account: "guild-world".into(),
                channel: channel2,
                self_pending: false,
                reload_generation: None,
                deferred: RefCell::new(DeferredGame::default()),
                stage: Stage::InWorld,
                role: Some(second_role),
                settings: None,
                sync_versions: HashMap::new(),
                view_limit: crate::aoi::MAX_VIEW,
                name_board_limit: 1000,
                name_board_snapshot: RefCell::new(Vec::new()),
                initial_ready: false,
                interrupted_casts: Vec::new(),
                unit_team_id: 0,
            },
        );
        state.role_owner.insert(stored_second.id, 2);
        state.live_transports.insert(2);

        let create = ro3_proto::romsg::GuildCreateReq {
            name: "IronGuild".into(),
            announce: "notice".into(),
            ..Default::default()
        };
        state
            .guild_create(
                1,
                &ro3_proto::romsg::GuildCreateReq {
                    only_check: true,
                    ..create.clone()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        let checked = chat_outputs(&mut rx);
        assert_eq!(
            ro3_proto::romsg::GuildCreateResp::decode(
                checked
                    .iter()
                    .find(|(id, _)| *id == msg_id::GUILD_CREATE)
                    .unwrap()
                    .1
                    .as_slice()
            )
            .unwrap()
            .result,
            0
        );
        assert!(state.guild_store.for_role(first).await.unwrap().is_none());

        state
            .guild_create(1, &create.encode_to_vec())
            .await
            .unwrap();
        let refused = chat_outputs(&mut rx);
        assert_eq!(
            ro3_proto::romsg::GuildCreateResp::decode(
                refused
                    .iter()
                    .find(|(id, _)| *id == msg_id::GUILD_CREATE)
                    .unwrap()
                    .1
                    .as_slice()
            )
            .unwrap()
            .result,
            ERROR_PARAMETER
        );
        assert!(state.guild_store.for_role(first).await.unwrap().is_none());

        let cost_items = vec![
            card_item(1, 501, 0, 0, 1),
            card_item(2, 501, 0, 0, 1),
            card_item(3, 7, 0, 0, 9),
        ];
        state
            .roles
            .save_bag(first, cost_items.clone(), vec![(7, 4)])
            .await
            .unwrap();
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .items = cost_items;
        state
            .guild_create(1, &create.encode_to_vec())
            .await
            .unwrap();
        let created = chat_outputs(&mut rx);
        assert_eq!(
            ro3_proto::romsg::GuildCreateResp::decode(
                created
                    .iter()
                    .find(|(id, _)| *id == msg_id::GUILD_CREATE)
                    .unwrap()
                    .1
                    .as_slice()
            )
            .unwrap()
            .result,
            0
        );
        assert!(created.iter().any(|(id, _)| *id == msg_id::ITEMS));
        let committed = state.roles.load_items(first).await.unwrap();
        assert!(!committed.iter().any(|item| item.entry == 501));
        assert_eq!(
            committed.iter().find(|item| item.entry == 7).unwrap().stack,
            9
        );
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().items, committed);
        assert_eq!(
            state.roles.load_currency(first).await.unwrap(),
            vec![(7, 4)]
        );
        let (_, body) = created
            .iter()
            .find(|(id, _)| *id == msg_id::GUILD_SYNC)
            .unwrap();
        let sync = ro3_proto::romsg::DbRoleGuildInfoIncrement::decode(body.as_slice()).unwrap();
        let guild_id = sync.guild_id.unwrap();
        assert!(guild_id > 0);
        let (_, body) = created
            .iter()
            .find(|(id, _)| *id == msg_id::GUILD_FULL)
            .unwrap();
        let full = ro3_proto::romsg::GuildFullInfoNtf::decode(body.as_slice()).unwrap();
        assert_eq!(full.member_info.len(), 1);
        assert_eq!(full.member_info[0].official, 1);
        assert_eq!(full.building.len(), 1);
        assert_eq!(full.building[0].building_id, 1);
        assert_eq!(full.building[0].level, 1);
        state
            .roles
            .save_bag(
                first,
                vec![],
                vec![(104, 5), (105, 6), (106, 100), (107, 50)],
            )
            .await
            .unwrap();
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .currency = vec![(104, 5), (105, 6), (106, 100), (107, 50)];
        state.send_items_sync(1).await;
        assert!(state
            .roles
            .load_currency(first)
            .await
            .unwrap()
            .iter()
            .all(|(_, amount)| *amount == 0));
        let (week_start, previous_week_start) = state.guild_week_starts(crate::now_secs() as i64);
        assert_eq!(
            state
                .guild_store
                .guild_activity(guild_id, week_start, previous_week_start)
                .await
                .unwrap()
                .0,
            100
        );
        let _ = chat_outputs(&mut rx);

        state
            .roles
            .db()
            .write(move |conn| {
                conn.execute("UPDATE guild SET materials = 100 WHERE id = ?1", [guild_id])?;
                Ok(())
            })
            .await
            .unwrap();
        state
            .guild_tech_query(1, &ro3_proto::romsg::QueryGuildTechReq {}.encode_to_vec())
            .await
            .unwrap();
        let tech_query = chat_outputs(&mut rx);
        assert_eq!(
            ro3_proto::romsg::QueryGuildTechRes::decode(
                tech_query
                    .iter()
                    .find(|(id, _)| *id == msg_id::GUILD_TECH_QUERY)
                    .unwrap()
                    .1
                    .as_slice()
            )
            .unwrap()
            .tech_info
            .unwrap()
            .tech_level[&1],
            0
        );
        state
            .guild_tech_operate(
                1,
                &ro3_proto::romsg::OperateGuildTechReq {
                    tech_id: 1,
                    level: 1,
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        let tech_upgrade = chat_outputs(&mut rx);
        let upgraded = ro3_proto::romsg::OperateGuildTechRes::decode(
            tech_upgrade
                .iter()
                .find(|(id, _)| *id == msg_id::GUILD_TECH_OPERATE)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        assert_eq!(upgraded.result, 0);
        assert_eq!(upgraded.tech_info.unwrap().tech_level[&1], 1);
        assert_eq!(
            state
                .territory_store
                .guild_treasury(guild_id)
                .await
                .unwrap()
                .0,
            90
        );
        assert_eq!(
            state
                .guild_store
                .guild_building_level(guild_id, 1)
                .await
                .unwrap(),
            1
        );
        state
            .guild_tech_operate(
                1,
                &ro3_proto::romsg::OperateGuildTechReq {
                    tech_id: 1,
                    level: 2,
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        let locked = chat_outputs(&mut rx);
        assert_eq!(
            ro3_proto::romsg::OperateGuildTechRes::decode(
                locked
                    .iter()
                    .find(|(id, _)| *id == msg_id::GUILD_TECH_OPERATE)
                    .unwrap()
                    .1
                    .as_slice()
            )
            .unwrap()
            .result,
            542
        );
        state
            .roles
            .db()
            .write(move |conn| {
                conn.execute(
                    "UPDATE guild SET contribution = 100 WHERE id = ?1",
                    [guild_id],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        state
            .guild_build_upgrade(
                1,
                &ro3_proto::romsg::GuildBuildLevelUpReq { building_id: 1 }.encode_to_vec(),
            )
            .await
            .unwrap();
        let build = chat_outputs(&mut rx);
        let build_response = ro3_proto::romsg::GuildBuildLevelUpResp::decode(
            build
                .iter()
                .find(|(id, _)| *id == msg_id::GUILD_BUILD_UPGRADE)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        assert_eq!(build_response.result, 0);
        assert!(build_response.end_level_up_time > crate::now_ms() as i64);
        assert!(build.iter().any(|(id, _)| *id == msg_id::GUILD_BASE_CHANGE));
        state
            .roles
            .db()
            .write(move |conn| {
                conn.execute(
                    "UPDATE guild_building SET end_time = 1 WHERE guild_id = ?1",
                    [guild_id],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        state.complete_guild_buildings().await;
        assert_eq!(
            state
                .guild_store
                .guild_building_level(guild_id, 1)
                .await
                .unwrap(),
            2
        );

        state
            .guild_recommend(
                2,
                &ro3_proto::romsg::GuildRecommendListReq {
                    search_name: "Iron".into(),
                    count: 10,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        let recommended = chat_outputs(&mut rx2);
        let (_, body) = recommended
            .iter()
            .find(|(id, _)| *id == msg_id::GUILD_RECOMMEND)
            .unwrap();
        let recommended =
            ro3_proto::romsg::GuildRecommendListResp::decode(body.as_slice()).unwrap();
        assert_eq!(recommended.guilds.len(), 1);
        assert_eq!(recommended.guilds[0].guid, guild_id);
        state
            .guild_edit(
                1,
                &ro3_proto::romsg::GuildEditReq {
                    tp: ro3_proto::romsg::guild_edit_req::EditType::EditAnnounce as i32,
                    announce: "updated".into(),
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        let edited = chat_outputs(&mut rx);
        assert!(edited
            .iter()
            .any(|(id, _)| *id == msg_id::GUILD_BASE_CHANGE));
        assert_eq!(
            state
                .guild_store
                .get(guild_id)
                .await
                .unwrap()
                .unwrap()
                .announce,
            "updated"
        );

        state
            .guild_invite(
                1,
                &ro3_proto::romsg::GuildInviteReq {
                    tar_player_id: vec![stored_second.id],
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        let _ = chat_outputs(&mut rx);
        let invited = chat_outputs(&mut rx2);
        let (_, body) = invited
            .iter()
            .find(|(id, _)| *id == msg_id::GUILD_INVITE_NOTIFY)
            .unwrap();
        let notify = ro3_proto::romsg::GuildInviteNtf::decode(body.as_slice()).unwrap();
        assert_eq!(notify.info.unwrap().guid, guild_id);
        state
            .guild_invite_ack(
                2,
                &ro3_proto::romsg::GuildInviteAckReq {
                    guild_id,
                    accept: true,
                    token: notify.token,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        assert!(state
            .guild_store
            .for_role(stored_second.id)
            .await
            .unwrap()
            .is_some());
        let _ = chat_outputs(&mut rx);
        let _ = chat_outputs(&mut rx2);
        state
            .guild_change_official(
                1,
                &ro3_proto::romsg::GuildChangeOfficialReq {
                    tar_player_id: stored_second.id,
                    tar_official: 2,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        assert_eq!(
            state
                .guild_store
                .for_role(stored_second.id)
                .await
                .unwrap()
                .unwrap()
                .1
                .official,
            2
        );
        state
            .guild_edit(
                1,
                &ro3_proto::romsg::GuildEditReq {
                    tp: ro3_proto::romsg::guild_edit_req::EditType::EditOfficalRight as i32,
                    right: Some(ro3_proto::romsg::GuildOfficalRight {
                        data: vec![ro3_proto::romsg::OfficalRight {
                            right_type: 2,
                            abled_official: vec![7, 9],
                        }],
                    }),
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        assert_eq!(
            state.guild_store.rights(guild_id).await.unwrap(),
            vec![(2, vec![7, 9])]
        );
        state
            .guild_news(
                1,
                &ro3_proto::romsg::GuildNewsReq::default().encode_to_vec(),
            )
            .await
            .unwrap();
        let news = chat_outputs(&mut rx);
        assert!(news.iter().any(|(id, _)| *id == msg_id::GUILD_NEWS));
        state
            .guild_event(
                1,
                &ro3_proto::romsg::GuildEventReq::default().encode_to_vec(),
            )
            .await
            .unwrap();
        let events = chat_outputs(&mut rx);
        assert!(events.iter().any(|(id, _)| *id == msg_id::GUILD_EVENT));
        let _ = chat_outputs(&mut rx2);

        state
            .guild_kick(
                1,
                &ro3_proto::romsg::GuildMemberKickReq {
                    tar_player_i_ds: vec![stored_second.id],
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        assert!(state
            .guild_store
            .for_role(stored_second.id)
            .await
            .unwrap()
            .is_none());
        let _ = chat_outputs(&mut rx);
        let _ = chat_outputs(&mut rx2);

        state
            .guild_apply(
                2,
                &ro3_proto::romsg::GuildEnterApplyReq {
                    guild_ids: vec![guild_id],
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        let _ = chat_outputs(&mut rx2);
        assert!(chat_outputs(&mut rx)
            .iter()
            .any(|(id, _)| *id == msg_id::GUILD_APPLY_CHANGE));
        state
            .guild_apply_ope(
                1,
                &ro3_proto::romsg::GuildEnterApplyOpeReq {
                    agree: true,
                    player_ids: vec![stored_second.id],
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        assert!(state
            .guild_store
            .for_role(stored_second.id)
            .await
            .unwrap()
            .is_some());
        assert!(state
            .guild_store
            .applications(guild_id)
            .await
            .unwrap()
            .is_empty());
        let _ = chat_outputs(&mut rx);
        let _ = chat_outputs(&mut rx2);
        state
            .guild_kick(
                1,
                &ro3_proto::romsg::GuildMemberKickReq {
                    tar_player_i_ds: vec![stored_second.id],
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        let _ = chat_outputs(&mut rx);
        let _ = chat_outputs(&mut rx2);

        state
            .guild_invite(
                1,
                &ro3_proto::romsg::GuildInviteReq {
                    tar_player_id: vec![stored_second.id],
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        let _ = chat_outputs(&mut rx);
        let invited = chat_outputs(&mut rx2);
        let (_, body) = invited
            .iter()
            .find(|(id, _)| *id == msg_id::GUILD_INVITE_NOTIFY)
            .unwrap();
        let notify = ro3_proto::romsg::GuildInviteNtf::decode(body.as_slice()).unwrap();
        state
            .guild_invite_ack(
                2,
                &ro3_proto::romsg::GuildInviteAckReq {
                    guild_id,
                    accept: true,
                    token: notify.token,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        let _ = chat_outputs(&mut rx);
        let _ = chat_outputs(&mut rx2);

        state
            .guild_leave(
                1,
                &ro3_proto::romsg::GuildMemberLeaveReq::default().encode_to_vec(),
            )
            .await
            .unwrap();
        assert_eq!(
            state
                .guild_store
                .get(guild_id)
                .await
                .unwrap()
                .unwrap()
                .leader_id,
            stored_second.id
        );
        assert!(state.guild_store.for_role(first).await.unwrap().is_none());
        let _ = chat_outputs(&mut rx);
        let _ = chat_outputs(&mut rx2);
        state
            .guild_leave(
                2,
                &ro3_proto::romsg::GuildMemberLeaveReq::default().encode_to_vec(),
            )
            .await
            .unwrap();
        assert!(state.guild_store.get(guild_id).await.unwrap().is_none());
        assert!(state
            .guild_store
            .for_role(stored_second.id)
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn guild_convene_charges_funds_notifies_and_teleports_with_guards() {
        let (mut state, mut rx, _cleanup) = dungeon_progress_state().await;
        let first = state.sessions[&1].role.as_ref().unwrap().row.id;
        let stored_second = state
            .roles
            .create(NewRole {
                account: "guild-rally",
                area: 1,
                name: "RallyMember",
                sex: 1,
                career: 1000,
                hair: 0,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();
        let (tx2, mut rx2) = mpsc::channel(256);
        let channel2 = ChannelHandle::test_channel(tx2);
        let mut second_role = card_role();
        second_role.row.id = stored_second.id;
        second_role.checkpoint.id = stored_second.id;
        second_role.scene = 10111;
        second_role.scene_loading = false;
        state.live_channels.insert(channel2.id());
        state.sessions.insert(
            2,
            Session {
                id: 2,
                account: "guild-rally".into(),
                channel: channel2,
                self_pending: false,
                reload_generation: None,
                deferred: RefCell::new(DeferredGame::default()),
                stage: Stage::InWorld,
                role: Some(second_role),
                settings: None,
                sync_versions: HashMap::new(),
                view_limit: crate::aoi::MAX_VIEW,
                name_board_limit: 1000,
                name_board_snapshot: RefCell::new(Vec::new()),
                initial_ready: false,
                interrupted_casts: Vec::new(),
                unit_team_id: 0,
            },
        );
        state.role_owner.insert(stored_second.id, 2);
        state.live_transports.insert(2);
        let guild_id = state
            .guild_store
            .create(
                first,
                "RallyGuild".into(),
                1000,
                1,
                0,
                String::new(),
                vec![],
                100,
            )
            .await
            .unwrap();
        state
            .guild_store
            .add_member(
                guild_id,
                stored_second.id,
                "RallyMember".into(),
                1000,
                1,
                0,
                100,
            )
            .await
            .unwrap();
        state
            .roles
            .save_bag(first, vec![], vec![(104, 20)])
            .await
            .unwrap();
        let (week_start, previous_week_start) = state.guild_week_starts(crate::now_secs() as i64);
        state
            .guild_store
            .deposit_guild_currencies(
                first,
                guild_id,
                vec![(104, 20)],
                week_start,
                previous_week_start,
            )
            .await
            .unwrap();

        state
            .guild_convene(1, &ro3_proto::romsg::GuildConveneReq {}.encode_to_vec())
            .await
            .unwrap();
        let caller_frames = chat_outputs(&mut rx);
        let convene = ro3_proto::romsg::GuildConveneRes::decode(
            caller_frames
                .iter()
                .find(|(id, _)| *id == msg_id::GUILD_CONVENE)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        assert_eq!(convene.result, 0);
        let resource = ro3_proto::romsg::GuildBaseInfoChangeNtf::decode(
            caller_frames
                .iter()
                .find(|(id, _)| *id == msg_id::GUILD_BASE_CHANGE)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        assert_eq!(resource.resource.unwrap().money, 15);
        let member_frames = chat_outputs(&mut rx2);
        let notify = ro3_proto::romsg::GuildConveneNtf::decode(
            member_frames
                .iter()
                .find(|(id, _)| *id == msg_id::GUILD_CONVENE_NOTIFY)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        assert_eq!(notify.player_id, first);
        assert!(notify.token > 0);
        let token = notify.token;

        state
            .guild_convene(2, &ro3_proto::romsg::GuildConveneReq {}.encode_to_vec())
            .await
            .unwrap();
        let denied = ro3_proto::romsg::GuildConveneRes::decode(
            chat_outputs(&mut rx2)
                .iter()
                .find(|(id, _)| *id == msg_id::GUILD_CONVENE)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        assert_eq!(denied.result, 466);

        let caller_position = state.sessions[&1].role.as_ref().unwrap().pos;
        state
            .guild_confirm_convene(
                2,
                &ro3_proto::romsg::ConfirmConveneReq { token }.encode_to_vec(),
            )
            .await
            .unwrap();
        let confirmed = ro3_proto::romsg::ConfirmConveneRes::decode(
            chat_outputs(&mut rx2)
                .iter()
                .find(|(id, _)| *id == msg_id::GUILD_CONFIRM_CONVENE)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        assert_eq!(confirmed.result, 0);
        assert_eq!(
            state.sessions[&2].role.as_ref().unwrap().pos,
            caller_position
        );

        {
            let role = state.sessions.get_mut(&2).unwrap().role.as_mut().unwrap();
            role.scene = 20222;
            role.scene_loading = false;
        }
        state
            .guild_confirm_convene(
                2,
                &ro3_proto::romsg::ConfirmConveneReq { token }.encode_to_vec(),
            )
            .await
            .unwrap();
        let cross_map = ro3_proto::romsg::ConfirmConveneRes::decode(
            chat_outputs(&mut rx2)
                .iter()
                .find(|(id, _)| *id == msg_id::GUILD_CONFIRM_CONVENE)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        assert_eq!(cross_map.result, 0);
        assert_eq!(state.sessions[&2].role.as_ref().unwrap().scene, 10111);
        assert!(state.sessions[&2].role.as_ref().unwrap().scene_loading);

        {
            let role = state.sessions.get_mut(&2).unwrap().role.as_mut().unwrap();
            role.scene = 30333;
            role.scene_loading = false;
        }
        state
            .guild_confirm_convene(
                2,
                &ro3_proto::romsg::ConfirmConveneReq { token }.encode_to_vec(),
            )
            .await
            .unwrap();
        let bad_area = ro3_proto::romsg::ConfirmConveneRes::decode(
            chat_outputs(&mut rx2)
                .iter()
                .find(|(id, _)| *id == msg_id::GUILD_CONFIRM_CONVENE)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        assert_eq!(bad_area.result, 10033);

        state.guild_rallies.get_mut(&token).unwrap().expires_ms = crate::now_ms() - 1;
        state
            .guild_confirm_convene(
                2,
                &ro3_proto::romsg::ConfirmConveneReq { token }.encode_to_vec(),
            )
            .await
            .unwrap();
        let expired = ro3_proto::romsg::ConfirmConveneRes::decode(
            chat_outputs(&mut rx2)
                .iter()
                .find(|(id, _)| *id == msg_id::GUILD_CONFIRM_CONVENE)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        assert_eq!(expired.result, 10030);

        state
            .guild_convene(1, &ro3_proto::romsg::GuildConveneReq {}.encode_to_vec())
            .await
            .unwrap();
        let cooldown = ro3_proto::romsg::GuildConveneRes::decode(
            chat_outputs(&mut rx)
                .iter()
                .find(|(id, _)| *id == msg_id::GUILD_CONVENE)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        assert_eq!(cooldown.result, 10032);
        assert_eq!(
            state.guild_store.guild_resources(guild_id).await.unwrap().0,
            15
        );

        state.guild_last_rally_ms.clear();
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .scene = 30333;
        state
            .guild_convene(1, &ro3_proto::romsg::GuildConveneReq {}.encode_to_vec())
            .await
            .unwrap();
        let caller_area = ro3_proto::romsg::GuildConveneRes::decode(
            chat_outputs(&mut rx)
                .iter()
                .find(|(id, _)| *id == msg_id::GUILD_CONVENE)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        assert_eq!(caller_area.result, 10031);

        state.guild_last_rally_ms.clear();
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .scene = 10111;
        state
            .roles
            .db()
            .write(move |conn| {
                conn.execute("UPDATE guild SET funds = 0 WHERE id = ?1", [guild_id])?;
                Ok(())
            })
            .await
            .unwrap();
        state
            .guild_convene(1, &ro3_proto::romsg::GuildConveneReq {}.encode_to_vec())
            .await
            .unwrap();
        let poor = ro3_proto::romsg::GuildConveneRes::decode(
            chat_outputs(&mut rx)
                .iter()
                .find(|(id, _)| *id == msg_id::GUILD_CONVENE)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        assert_eq!(poor.result, 484);
    }

    #[tokio::test]
    async fn guild_broad_email_validates_and_delivers_category_three_mail() {
        let (mut state, mut rx, _cleanup) = dungeon_progress_state().await;
        let first = state.sessions[&1].role.as_ref().unwrap().row.id;
        let leader_name = state.sessions[&1].role.as_ref().unwrap().row.name.clone();
        let stored_second = state
            .roles
            .create(NewRole {
                account: "guild-mail",
                area: 1,
                name: "MailMember",
                sex: 1,
                career: 1000,
                hair: 0,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();
        let (tx2, mut rx2) = mpsc::channel(256);
        let channel2 = ChannelHandle::test_channel(tx2);
        let mut second_role = card_role();
        second_role.row.id = stored_second.id;
        second_role.checkpoint.id = stored_second.id;
        second_role.scene_loading = false;
        state.live_channels.insert(channel2.id());
        state.sessions.insert(
            2,
            Session {
                id: 2,
                account: "guild-mail".into(),
                channel: channel2,
                self_pending: false,
                reload_generation: None,
                deferred: RefCell::new(DeferredGame::default()),
                stage: Stage::InWorld,
                role: Some(second_role),
                settings: None,
                sync_versions: HashMap::new(),
                view_limit: crate::aoi::MAX_VIEW,
                name_board_limit: 1000,
                name_board_snapshot: RefCell::new(Vec::new()),
                initial_ready: false,
                interrupted_casts: Vec::new(),
                unit_team_id: 0,
            },
        );
        state.role_owner.insert(stored_second.id, 2);
        state.live_transports.insert(2);
        let guild_id = state
            .guild_store
            .create(
                first,
                "MailGuild".into(),
                1000,
                1,
                0,
                String::new(),
                vec![],
                100,
            )
            .await
            .unwrap();
        state
            .guild_store
            .add_member(
                guild_id,
                stored_second.id,
                "MailMember".into(),
                1000,
                1,
                0,
                100,
            )
            .await
            .unwrap();
        let mail = MailService::new(
            state.roles.db().clone(),
            state.roles.clone(),
            ro3_micro::ActiveRoles::default(),
            ro3_micro::PushHub::default(),
        );
        state.config.mail = Some(mail);
        state.config.guild_blocked_words = vec!["bad".into()];
        let letter = |content: &str| {
            ro3_proto::romsg::GuildBroadEmailReq {
                info: None,
                req: Some(ro3_proto::romsg::SendGuildMailReq {
                    title: "SpoofedTitle".into(),
                    content: content.into(),
                    expire_time: 0,
                }),
                language: String::new(),
            }
            .encode_to_vec()
        };

        state.guild_broad_email(2, &letter("hello")).await.unwrap();
        let denied = ro3_proto::romsg::GuildBroadEmailResp::decode(
            chat_outputs(&mut rx2)
                .iter()
                .find(|(id, _)| *id == msg_id::GUILD_BROAD_EMAIL)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        assert_eq!(denied.result, 466);

        state.guild_broad_email(1, &letter(" ")).await.unwrap();
        let empty = ro3_proto::romsg::GuildBroadEmailResp::decode(
            chat_outputs(&mut rx)
                .iter()
                .find(|(id, _)| *id == msg_id::GUILD_BROAD_EMAIL)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        assert_eq!(empty.result, 10026);

        state
            .guild_broad_email(1, &letter(&"x".repeat(81)))
            .await
            .unwrap();
        let long = ro3_proto::romsg::GuildBroadEmailResp::decode(
            chat_outputs(&mut rx)
                .iter()
                .find(|(id, _)| *id == msg_id::GUILD_BROAD_EMAIL)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        assert_eq!(long.result, 10027);

        state
            .guild_broad_email(1, &letter("bad word"))
            .await
            .unwrap();
        let sensitive = ro3_proto::romsg::GuildBroadEmailResp::decode(
            chat_outputs(&mut rx)
                .iter()
                .find(|(id, _)| *id == msg_id::GUILD_BROAD_EMAIL)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        assert_eq!(sensitive.result, 33);

        state
            .guild_broad_email(1, &letter("Raid at eight"))
            .await
            .unwrap();
        let sent = ro3_proto::romsg::GuildBroadEmailResp::decode(
            chat_outputs(&mut rx)
                .iter()
                .find(|(id, _)| *id == msg_id::GUILD_BROAD_EMAIL)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        assert_eq!(sent.result, 0);
        assert_eq!(sent.broad_email_limit, 1);
        assert!(sent.next_broad_email_time > crate::now_ms() as i64);
        let member_frames = chat_outputs(&mut rx2);
        let change = ro3_proto::romsg::GuildBaseInfoChangeNtf::decode(
            member_frames
                .iter()
                .find(|(id, _)| *id == msg_id::GUILD_BASE_CHANGE)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        assert_eq!(
            change.tp,
            ro3_proto::romsg::guild_base_info_change_ntf::ChangeType::ChangeBroadEmail as i32
        );
        assert_eq!(change.next_broad_email_time, sent.next_broad_email_time);
        assert_eq!(change.broad_email_limit, 1);

        let mailbox = ro3_db::social::MailboxStore::new(state.roles.db().clone());
        for role_id in [first, stored_second.id] {
            let raw = mailbox.load(role_id).await.unwrap().unwrap();
            let value: serde_json::Value = serde_json::from_slice(&raw).unwrap();
            let letter = value["Letters"]
                .as_array()
                .unwrap()
                .iter()
                .find(|letter| letter["Category"] == 3)
                .unwrap();
            assert_eq!(letter["Title"], "MailGuild");
            assert_eq!(letter["Content"], "Raid at eight");
            assert_eq!(letter["Sender"], leader_name);
            assert_eq!(letter["SenderId"], first.to_string());
        }

        state.guild_broad_email(1, &letter("again")).await.unwrap();
        let cooldown = ro3_proto::romsg::GuildBroadEmailResp::decode(
            chat_outputs(&mut rx)
                .iter()
                .find(|(id, _)| *id == msg_id::GUILD_BROAD_EMAIL)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        assert_eq!(cooldown.result, 161);
        assert_eq!(cooldown.broad_email_limit, 1);

        state
            .roles
            .db()
            .write(move |conn| {
                conn.execute(
                    "UPDATE guild SET next_broad_email_ms = 0 WHERE id = ?1",
                    [guild_id],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        state.guild_broad_email(1, &letter("again")).await.unwrap();
        let second = ro3_proto::romsg::GuildBroadEmailResp::decode(
            chat_outputs(&mut rx)
                .iter()
                .find(|(id, _)| *id == msg_id::GUILD_BROAD_EMAIL)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        assert_eq!(second.result, 0);
        assert_eq!(second.broad_email_limit, 2);

        state
            .roles
            .db()
            .write(move |conn| {
                conn.execute(
                    "UPDATE guild SET next_broad_email_ms = 0 WHERE id = ?1",
                    [guild_id],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        state.guild_broad_email(1, &letter("third")).await.unwrap();
        let daily = ro3_proto::romsg::GuildBroadEmailResp::decode(
            chat_outputs(&mut rx)
                .iter()
                .find(|(id, _)| *id == msg_id::GUILD_BROAD_EMAIL)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        assert_eq!(daily.result, 10025);

        state.send_guild_sync(1).await;
        let full = ro3_proto::romsg::GuildFullInfoNtf::decode(
            chat_outputs(&mut rx)
                .iter()
                .find(|(id, _)| *id == msg_id::GUILD_FULL)
                .unwrap()
                .1
                .as_slice(),
        )
        .unwrap();
        assert_eq!(full.broad_email_limit, 2);
        assert_eq!(full.next_broad_email_time, 0);
        let raw = mailbox.load(stored_second.id).await.unwrap().unwrap();
        let value: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(
            value["Letters"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|letter| letter["Category"] == 3)
                .count(),
            2
        );
    }

    #[tokio::test]
    async fn party_chat_authorization_history_and_cross_scene_delivery() {
        let (mut state, mut receivers, _, team_id) = party_chat_state().await;
        let party_group = format!("3_{team_id}");
        for (session, group) in [(3u64, "3_1"), (3, "3_999"), (3, "3_01"), (3, "@TGS#_3_1x")] {
            state.chat_join(session, &chat_join_req(group));
            let outputs = chat_outputs(&mut receivers[2]);
            assert!(outputs
                .iter()
                .all(|(id, _)| *id != msg_id::CHAT_TUNNEL_DOWN));
            assert_chat_refusal(&outputs, true, group);
        }
        state
            .chat_tunnel(3, &chat_send_req(&party_group, "intruder"))
            .await;
        assert_chat_refusal(&chat_outputs(&mut receivers[2]), false, &party_group);
        assert!(state.chat.replay(&party_group, 0, 0).is_empty());
        for session in [1, 2] {
            state.chat_join(session, &chat_join_req(&party_group));
            assert_eq!(
                JoinChatChannelRsp::decode(
                    chat_outputs(&mut receivers[session as usize - 1])
                        .remove(0)
                        .1
                        .as_slice()
                )
                .unwrap()
                .result,
                0
            );
        }
        state
            .sessions
            .get_mut(&2)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .scene = 20222;
        for index in 0..25 {
            state.chat.reset_rate_limit(1);
            state
                .chat_tunnel(1, &chat_send_req(&party_group, &format!("line-{index}")))
                .await;
            let leader = chat_outputs(&mut receivers[0]);
            assert!(leader.iter().all(|(id, _)| *id == msg_id::CHAT_TUNNEL_DOWN));
            let peer = chat_outputs(&mut receivers[1]);
            assert_eq!(peer.len(), 1, "cross-scene member must receive one push");
        }
        state.chat.leave_session(2);
        state.chat_join(2, &chat_join_req(&party_group));
        assert_eq!(
            state.chat.replay(&party_group, 0, 0).len(),
            chat::RECENT_LINES
        );
        let replay = chat_outputs(&mut receivers[1]);
        assert_eq!(replay.len(), chat::RECENT_LINES + 1);
        let lines: Vec<_> = replay
            .iter()
            .filter_map(|(_, body)| {
                let command = u32::from_le_bytes(body[..4].try_into().ok()?);
                (command == chat::NOTIFY_NEW_TEXT)
                    .then(|| chat::NotifyNewTextChatMessage::decode(&body[8..]).ok())
                    .flatten()
            })
            .collect();
        assert_eq!(lines.len(), chat::RECENT_LINES);
        assert_eq!(
            lines.first().unwrap().msg.as_ref().unwrap().content,
            "line-5"
        );
        state.chat_join(2, &chat_join_req(&party_group));
        let repeated = chat_outputs(&mut receivers[1]);
        assert_eq!(repeated.len(), 1, "repeated join only ACKs");
        state.chat.join(1, "4_10111");
        state.leave_scene(1, 10111, 1, 1);
        assert!(!state.chat.joined(1, "4_10111"));
        assert!(state.chat.joined(1, &party_group));
        state.chat_join(3, &chat_join_req(&party_group));
        assert_eq!(
            chat_outputs(&mut receivers[2]).len(),
            1,
            "refused join never replays"
        );
    }

    #[tokio::test]
    async fn party_chat_cleanup_follows_committed_leave_kick_and_disband() {
        let (mut state, mut receivers, leader, team_id) = party_chat_state().await;
        let party_group = format!("3_{team_id}");
        let legacy_group = format!("@TGS#_3_{team_id}");
        let before = state.parties.rows[&team_id].clone();
        state.chat_join(1, &chat_join_req(&party_group));
        state.chat_join(2, &chat_join_req(&party_group));
        state.chat_join(1, &chat_join_req("4_10111"));
        state.chat_join(2, &chat_join_req("4_10111"));
        state.chat_join(2, &chat_join_req(&legacy_group));
        state.chat_join(1, &chat_join_req(&legacy_group));
        chat_outputs(&mut receivers[0]);
        chat_outputs(&mut receivers[1]);
        state
            .chat_tunnel(1, &chat_send_req(&party_group, "before leave"))
            .await;
        chat_outputs(&mut receivers[0]);
        chat_outputs(&mut receivers[1]);
        let mut stale = before.clone();
        stale.revision -= 1;
        assert!(state
            .commit_party_change(party::PartyChange {
                team_id,
                before: Some(stale),
                after: Some(before.clone()),
            })
            .await
            .is_err());
        assert!(state.chat.joined(2, &party_group));
        assert!(state.chat.joined(2, &legacy_group));
        let mut after = before.clone();
        after.members.retain(|member| member.guid != leader + 1);
        after.revision += 1;
        state
            .commit_party_change(party::PartyChange {
                team_id,
                before: Some(before),
                after: Some(after),
            })
            .await
            .unwrap();
        assert!(!state.chat.joined(2, &party_group));
        assert!(!state.chat.joined(2, &legacy_group));
        assert!(state.chat.joined(2, "4_10111"));
        state
            .chat_tunnel(2, &chat_send_req(&party_group, "after leave"))
            .await;
        assert_chat_refusal(&chat_outputs(&mut receivers[1]), false, &party_group);
        state.chat_join(2, &chat_join_req(&party_group));
        assert_chat_refusal(&chat_outputs(&mut receivers[1]), true, &party_group);
        state.chat.reset_rate_limit(1);
        state
            .chat_tunnel(1, &chat_send_req(&party_group, "after departure"))
            .await;
        assert!(
            chat_outputs(&mut receivers[1]).is_empty(),
            "departed member receives nothing"
        );
        state.chat.reset_rate_limit(1);
        state
            .chat_tunnel(1, &chat_send_req(&legacy_group, "legacy before disband"))
            .await;
        chat_outputs(&mut receivers[0]);
        assert_eq!(state.chat.replay(&party_group, 0, 0).len(), 2);
        assert_eq!(state.chat.replay(&legacy_group, 0, 0).len(), 1);
        let before = state.parties.rows[&team_id].clone();
        let disbanded = party::PartyChange {
            team_id,
            before: Some(before),
            after: None,
        };
        state.commit_party_change(disbanded).await.unwrap();
        assert!(!state.chat.joined(1, &party_group));
        assert!(state.chat.joined(1, "4_10111"));
        assert!(state.chat.joined(2, "4_10111"));
        assert!(state.chat.replay(&party_group, 0, 0).is_empty());
        assert!(state.chat.replay(&legacy_group, 0, 0).is_empty());
        assert!(state
            .chat
            .party_recipients(&party_group, |_| true)
            .is_empty());
        assert!(state
            .chat
            .party_recipients(&legacy_group, |_| true)
            .is_empty());
        chat_outputs(&mut receivers[1]);
        chat_outputs(&mut receivers[0]);
        state.chat.reset_rate_limit(1);
        state
            .chat_tunnel(1, &chat_send_req("4_10111", "map after disband"))
            .await;
        let leader = chat_outputs(&mut receivers[0]);
        assert_eq!(leader.len(), 2);
        assert_eq!(leader[0].0, msg_id::CHAT_TUNNEL_DOWN);
        let (command, body) = chat::parse_tunnel(&leader[0].1).unwrap();
        assert_eq!(command, chat::SEND_TEXT);
        let response = ro3_proto::tencent_im::SendTextChatMessageResponse::decode(body).unwrap();
        assert!(response.chat_result);
        assert_eq!(response.msg.unwrap().content, "map after disband");
        let peer = chat_outputs(&mut receivers[1]);
        assert_eq!(peer.len(), 1, "disbanded member still receives map chat");
        let command = u32::from_le_bytes(peer[0].1[..4].try_into().unwrap());
        assert_eq!(command, chat::NOTIFY_NEW_TEXT);
        let line = chat::NotifyNewTextChatMessage::decode(&peer[0].1[8..]).unwrap();
        assert_eq!(line.msg.unwrap().content, "map after disband");
    }

    fn npc_request(index: i64, interaction: i32, target: i64) -> NpcInteractionReq {
        NpcInteractionReq {
            npc_uid: (1i64 << 40) | (10111 << 16) | index,
            interaction_id: interaction,
            pos: Some(Vec3 {
                x: 1.0,
                y: 2.0,
                z: 3.0,
            }),
            scene_config_id: 10111,
            target_scene_entry: target,
            timestamp: 42,
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn npc_portal_cross_map_travel_checkpoints_only_after_loaded() {
        let (_root, roles, data) = checkpoint_fixture();
        let (mut state, _writer) = checkpoint_state(roles, data.clone()).await;
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        state.sessions.get_mut(&1).unwrap().channel = ChannelHandle::test_channel(tx);
        state.live_transports.insert(1);
        let mut expected = data.map(20222).portal(4).unwrap().arrival();
        expected.y = data
            .map(20222)
            .nav
            .as_ref()
            .unwrap()
            .walk_height(expected.x, expected.z, expected.y)
            .unwrap();
        let request = npc_request(1, npc::INTERACT_PORTAL, 20222);
        state.npc_interact(1, &request.encode_to_vec());
        let (msg_id, payload) = test_game_frame(rx.recv().await.unwrap());
        assert_eq!(msg_id, msg_id::NPC_INTERACTION);
        let echo = NpcInteractionRsp::decode(payload.as_slice()).unwrap();
        assert_eq!((echo.result, echo.req), (0, Some(request)));
        let (msg_id, payload) = test_game_frame(rx.recv().await.unwrap());
        assert_eq!(msg_id, msg_id::SWITCH_SCENE_LINE);
        assert_eq!(
            SwitchSceneLineResp::decode(payload.as_slice())
                .unwrap()
                .scene_entry,
            20222
        );
        let role = state.sessions[&1].role.as_ref().unwrap();
        let role_id = role.row.id;
        assert_eq!((role.scene, role.checkpoint.scene), (20222, 10111));
        assert_eq!(role.pos, [expected.x, expected.y, expected.z]);
        assert_eq!(role.face, expected.face);
        assert!(role.scene_loading);
        assert!(!state.scenes.contains_key(&10111));
        state.tick().await;
        let saved = state.roles.get(role_id).await.unwrap().unwrap();
        assert_eq!(saved.scene_entry, 10111);
        state
            .scene_loaded(
                1,
                &SceneLoadedReq {
                    scene_id: 20222,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await;
        state.tick().await;
        let saved = state.roles.get(role_id).await.unwrap().unwrap();
        assert_eq!(
            (
                saved.scene_entry,
                saved.pos_x,
                saved.pos_y,
                saved.pos_z,
                saved.face
            ),
            (20222, expected.x, expected.y, expected.z, expected.face)
        );
    }

    #[tokio::test]
    async fn name_boards_exclude_aoi_players_and_use_guild_limit_and_snapshot() {
        let (mut state, _) = party_buff_state().await;
        let first = state.sessions[&1].role.as_ref().unwrap().row.id;
        for session_id in [1, 2, 3] {
            state.join_scene(session_id);
        }
        state
            .sessions
            .get_mut(&2)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .row
            .guild_id = 42;
        state.aoi.insert(
            1,
            HashSet::from([aoi::Entity::Role(2), aoi::Entity::Role(3)]),
        );
        let (tx, mut rx) = tokio::sync::mpsc::channel(32);
        state.sessions.get_mut(&1).unwrap().channel = ChannelHandle::test_channel(tx);
        state.sessions[&1].name_board_snapshot.borrow_mut().clear();
        state.send_name_boards(1);
        let (msg_id, payload) = test_game_frame(rx.recv().await.unwrap());
        assert_eq!(msg_id, msg_id::NAME_BOARDS);
        let notice = NameBoardListNotify::decode(payload.as_slice()).unwrap();
        assert_eq!(notice.datas.len(), 1);
        assert_eq!(notice.datas[0].uid, first as u64);

        state.aoi.get_mut(&1).unwrap().remove(&aoi::Entity::Role(2));
        state.send_name_boards(1);
        let (_, payload) = test_game_frame(rx.recv().await.unwrap());
        let notice = NameBoardListNotify::decode(payload.as_slice()).unwrap();
        assert_eq!(notice.datas.len(), 1);
        assert_eq!(notice.datas[0].uid, 2);
        assert_eq!(notice.datas[0].guild_id, 42);
        state.send_name_boards(1);
        assert!(rx.try_recv().is_err(), "unchanged snapshots are not resent");
    }

    #[tokio::test]
    async fn change_view_cfg_applies_player_cap_and_echoes_requested_fields() {
        let (_root, roles, data) = checkpoint_fixture();
        let (mut state, _writer) = checkpoint_state(roles, data).await;
        let (tx, mut rx) = tokio::sync::mpsc::channel(32);
        state.sessions.get_mut(&1).unwrap().channel = ChannelHandle::test_channel(tx);
        state.live_transports.insert(1);
        let request = ChangeViewCfgReq {
            view_max_count: 3,
            name_board_max_count: 7,
            lod_high_count: 9,
        };
        state.change_view_cfg(1, &request.encode_to_vec());
        let (msg_id, payload) = test_game_frame(rx.recv().await.unwrap());
        assert_eq!(msg_id, msg_id::CHANGE_VIEW_CFG);
        let response = ChangeViewCfgResp::decode(payload.as_slice()).unwrap();
        assert_eq!(response.result, 0);
        assert_eq!(response.view_max_count, 3);
        assert_eq!(response.name_board_max_count, 7);
        assert_eq!(response.lod_high_count, 9);
        assert_eq!(state.sessions[&1].view_limit, 3);
        assert_eq!(state.sessions[&1].name_board_limit, 7);
        while rx.try_recv().is_ok() {}

        state.change_view_cfg(
            1,
            &ChangeViewCfgReq {
                view_max_count: 0,
                name_board_max_count: 1001,
                lod_high_count: 0,
            }
            .encode_to_vec(),
        );
        let (_, payload) = test_game_frame(rx.recv().await.unwrap());
        assert_eq!(
            ChangeViewCfgResp::decode(payload.as_slice())
                .unwrap()
                .view_max_count,
            0
        );
        assert_eq!(
            state.sessions[&1].view_limit, 3,
            "zero keeps the current cap"
        );
        assert_eq!(state.sessions[&1].name_board_limit, 1000);
        while rx.try_recv().is_ok() {}

        state.change_view_cfg(
            1,
            &ChangeViewCfgReq {
                view_max_count: 999,
                ..Default::default()
            }
            .encode_to_vec(),
        );
        let (_, payload) = test_game_frame(rx.recv().await.unwrap());
        let _ = ChangeViewCfgResp::decode(payload.as_slice()).unwrap();
        assert_eq!(state.sessions[&1].view_limit, aoi::MAX_VIEW);
    }

    #[tokio::test]
    async fn scene_loaded_rejects_ordinary_duplicates_and_preserves_pending_load() {
        let (_root, roles, data) = checkpoint_fixture();
        let (mut state, _writer) = checkpoint_state(roles, data).await;
        let (tx, mut rx) = tokio::sync::mpsc::channel(128);
        state.sessions.get_mut(&1).unwrap().channel = ChannelHandle::test_channel(tx);
        state.live_transports.insert(1);
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .scene_loading = true;
        state
            .scene_loaded(
                1,
                &SceneLoadedReq {
                    scene_id: 99999,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await;
        let (msg_id, payload) = test_game_frame(rx.recv().await.unwrap());
        assert_eq!(msg_id, msg_id::SCENE_LOADED);
        assert_eq!(
            SceneLoadedResp::decode(payload.as_slice()).unwrap().result,
            ERROR_SCENE_MISSING
        );
        assert!(state.sessions[&1].role.as_ref().unwrap().scene_loading);

        state
            .scene_loaded(
                1,
                &SceneLoadedReq {
                    scene_id: 10111,
                    view_max_count: 2,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await;
        let (msg_id, payload) = test_game_frame(rx.recv().await.unwrap());
        assert_eq!(msg_id, msg_id::SCENE_LOADED);
        assert_eq!(
            SceneLoadedResp::decode(payload.as_slice()).unwrap().result,
            0
        );
        assert!(!state.sessions[&1].role.as_ref().unwrap().scene_loading);
        assert_eq!(state.sessions[&1].view_limit, 2);
        while rx.try_recv().is_ok() {}

        state
            .scene_loaded(
                1,
                &SceneLoadedReq {
                    scene_id: 10111,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await;
        let (msg_id, payload) = test_game_frame(rx.recv().await.unwrap());
        assert_eq!(msg_id, msg_id::SCENE_LOADED);
        assert_eq!(
            SceneLoadedResp::decode(payload.as_slice()).unwrap().result,
            ERROR_SCENE_MISSING
        );
        assert!(
            rx.try_recv().is_err(),
            "a duplicate publishes no scene data"
        );
    }

    #[tokio::test]
    async fn reconnect_reload_generation_allows_exactly_one_presentation_resync() {
        let (_root, roles, data) = checkpoint_fixture();
        let (mut state, _writer) = checkpoint_state(roles, data).await;
        let (tx, mut rx) = tokio::sync::mpsc::channel(128);
        state.sessions.get_mut(&1).unwrap().channel = ChannelHandle::test_channel(tx);
        state.live_transports.insert(1);
        let generation = state.sessions[&1].role.as_ref().unwrap().scene_generation;
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .scene_loading = true;
        state.reconnect_resync(1);
        assert_eq!(state.sessions[&1].reload_generation, Some(generation));
        while rx.try_recv().is_ok() {}

        let request = SceneLoadedReq {
            scene_id: 10111,
            ..Default::default()
        }
        .encode_to_vec();
        state.scene_loaded(1, &request).await;
        let (msg_id, payload) = test_game_frame(rx.recv().await.unwrap());
        assert_eq!(msg_id, msg_id::SCENE_LOADED);
        assert_eq!(
            SceneLoadedResp::decode(payload.as_slice()).unwrap().result,
            0
        );
        assert_eq!(state.sessions[&1].reload_generation, Some(generation));
        while rx.try_recv().is_ok() {}

        // The reconnect explicitly re-announced this generation; its second ACK is legal once.
        state.scene_loaded(1, &request).await;
        let (msg_id, payload) = test_game_frame(rx.recv().await.unwrap());
        assert_eq!(msg_id, msg_id::SCENE_LOADED);
        assert_eq!(
            SceneLoadedResp::decode(payload.as_slice()).unwrap().result,
            0
        );
        let mut saw_self = false;
        while let Ok(frame) = rx.try_recv() {
            let (msg_id, _) = test_game_frame(frame);
            assert_ne!(
                msg_id,
                msg_id::ROLE_BASE_INFO,
                "repeat is presentation-only"
            );
            saw_self |= msg_id == msg_id::ENTITY_SELF;
        }
        assert!(saw_self);
        state.scene_loaded(1, &request).await;
        let (_, payload) = test_game_frame(rx.recv().await.unwrap());
        assert_eq!(
            SceneLoadedResp::decode(payload.as_slice()).unwrap().result,
            ERROR_SCENE_MISSING
        );
    }

    #[tokio::test]
    async fn same_map_npc_portal_and_refusals_do_not_switch_scenes() {
        let (_root, roles, data) = checkpoint_fixture();
        let (mut state, _writer) = checkpoint_state(roles, data).await;
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [7.0, 8.0, 9.0];
        state.npc_interact(
            1,
            &npc_request(2, npc::INTERACT_PORTAL, 10111).encode_to_vec(),
        );
        let role = state.sessions[&1].role.as_ref().unwrap();
        assert_eq!(
            (role.scene, role.pos, role.face),
            (10111, [8.0, 0.0, 9.0], 180.0)
        );
        assert!(!role.scene_loading && role.dirty);
        let checkpoint = role.checkpoint;
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [100.0, 100.0, 100.0];
        for request in [
            npc_request(1, npc::INTERACT_PORTAL, 20222),
            NpcInteractionReq {
                npc_uid: 123,
                ..npc_request(1, npc::INTERACT_PORTAL, 20222)
            },
            NpcInteractionReq {
                scene_config_id: 20222,
                ..npc_request(1, npc::INTERACT_PORTAL, 20222)
            },
            NpcInteractionReq {
                interaction_id: 1,
                ..npc_request(1, npc::INTERACT_PORTAL, 20222)
            },
        ] {
            state.npc_interact(1, &request.encode_to_vec());
            let role = state.sessions[&1].role.as_ref().unwrap();
            assert_eq!((role.scene, role.checkpoint), (10111, checkpoint));
        }
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [1.0, 2.0, 3.0];
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .dead = true;
        state.npc_interact(
            1,
            &npc_request(1, npc::INTERACT_PORTAL, 20222).encode_to_vec(),
        );
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().scene, 10111);
    }

    #[tokio::test]
    async fn wing_destination_is_checkpointed_only_after_scene_loaded() {
        let (_root, roles, data) = checkpoint_fixture();
        let (mut state, _writer) = checkpoint_state(roles, data).await;
        state.butterfly_wing_jump(1, 20222);
        let role = state.sessions[&1].role.as_ref().unwrap();
        let role_id = role.row.id;
        assert_eq!((role.scene, role.checkpoint.scene), (20222, 10111));
        assert_eq!(role.pos, [401.0, 0.0, 501.0]);
        assert!(role.scene_loading);
        state.tick().await;
        state
            .scene_loaded(
                1,
                &SceneLoadedReq {
                    scene_id: 10111,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await;
        assert!(state.sessions[&1].role.as_ref().unwrap().scene_loading);
        state
            .scene_loaded(
                1,
                &SceneLoadedReq {
                    scene_id: 20222,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await;
        assert!(!state.sessions[&1].role.as_ref().unwrap().scene_loading);
        state.tick().await;
        let saved = state.roles.get(role_id).await.unwrap().unwrap();
        assert_eq!(
            (
                saved.scene_entry,
                saved.pos_x,
                saved.pos_y,
                saved.pos_z,
                saved.face
            ),
            (20222, 401.0, 0.0, 501.0, 90.0)
        );
    }

    #[tokio::test]
    async fn disconnect_while_loading_keeps_last_loaded_scene_and_final_cleanup_saves_destination()
    {
        let (_root, roles, data) = checkpoint_fixture();
        let (mut state, _writer) = checkpoint_state(roles.clone(), data.clone()).await;
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        state.butterfly_wing_jump(1, 20222);
        state.disconnect(state.connections[&1].context).await;
        let saved = roles.get(role_id).await.unwrap().unwrap();
        assert_eq!(
            (saved.scene_entry, saved.pos_x, saved.pos_y, saved.pos_z),
            (10111, 1.0, 2.0, 3.0)
        );

        let (mut state, _writer) = checkpoint_state(roles.clone(), data.clone()).await;
        state.butterfly_wing_jump(1, 20222);
        state
            .scene_loaded(
                1,
                &SceneLoadedReq {
                    scene_id: 20222,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await;
        state.final_cleanup(1).await.unwrap();
        let saved = roles.get(role_id).await.unwrap().unwrap();
        assert_eq!(
            (
                saved.scene_entry,
                saved.pos_x,
                saved.pos_y,
                saved.pos_z,
                saved.face
            ),
            (20222, 401.0, 0.0, 501.0, 90.0)
        );

        let (mut state, _writer) = checkpoint_state(roles.clone(), data).await;
        state.butterfly_wing_jump(1, 20222);
        state
            .scene_loaded(
                1,
                &SceneLoadedReq {
                    scene_id: 20222,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await;
        state.disconnect(state.connections[&1].context).await;
        let saved = roles.get(role_id).await.unwrap().unwrap();
        assert_eq!(
            (
                saved.scene_entry,
                saved.pos_x,
                saved.pos_y,
                saved.pos_z,
                saved.face
            ),
            (20222, 401.0, 0.0, 501.0, 90.0)
        );
        assert_eq!(
            WorldConfig::default().position_save_interval,
            Duration::from_secs(5)
        );
    }
    use super::*;

    #[test]
    fn friendly_area_recipients_use_radius_nearest_order_and_target_cap() {
        let recipients = select_friendly_recipients(
            1,
            [0.0, 0.0, 0.0],
            5.0,
            2,
            vec![
                (10, 3, [4.0, 0.0, 0.0]),
                (11, 2, [1.0, 0.0, 0.0]),
                (12, 4, [9.0, 0.0, 0.0]),
                (13, 1, [0.0, 0.0, 0.0]),
            ],
        );
        assert_eq!(
            recipients
                .into_iter()
                .map(|item| item.1)
                .collect::<Vec<_>>(),
            vec![1, 2]
        );
    }

    #[tokio::test]
    async fn allocate_stats_rejects_extreme_values_without_a_world_loop_stall() {
        let (_root, roles, data) = checkpoint_fixture();
        let (mut state, _writer) = checkpoint_state(roles, data).await;
        let plan_index = state.sessions[&1]
            .role
            .as_ref()
            .unwrap()
            .stat_plans
            .cur_plan_index;
        let before = state.sessions[&1]
            .role
            .as_ref()
            .map(|role| (role.row.stats, role.stat_plans.clone()))
            .unwrap();
        let request = AllocateAttrPointReq {
            plan_index,
            points: HashMap::from([(1, i32::MAX)]),
            ..Default::default()
        };
        tokio::time::timeout(
            Duration::from_secs(1),
            state.allocate_stats(1, &request.encode_to_vec()),
        )
        .await
        .expect("extreme stat must not iterate over its value")
        .unwrap();
        let after = state.sessions[&1]
            .role
            .as_ref()
            .map(|role| (role.row.stats, role.stat_plans.clone()))
            .unwrap();
        assert_eq!(after, before);
    }

    #[tokio::test]
    async fn invalid_stat_keys_are_rejected_before_cost_calculation() {
        let (_root, roles, data) = checkpoint_fixture();
        let (mut state, _writer) = checkpoint_state(roles, data).await;
        let plan_index = state.sessions[&1]
            .role
            .as_ref()
            .unwrap()
            .stat_plans
            .cur_plan_index;
        let request = AllocateAttrPointReq {
            plan_index,
            points: HashMap::from([(7, i32::MAX)]),
            ..Default::default()
        };
        tokio::time::timeout(
            Duration::from_secs(1),
            state.allocate_stats(1, &request.encode_to_vec()),
        )
        .await
        .expect("invalid stat key must be rejected directly")
        .unwrap();
        assert!(state.sessions[&1].role.is_some());
    }

    #[tokio::test]
    async fn settings_commit_failure_preserves_memory_and_allows_retry() {
        let (_root, roles, data) = checkpoint_fixture();
        let (mut state, _writer) = checkpoint_state(roles.clone(), data).await;
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        let previous = DbSettingInfo {
            client_setting: HashMap::from([(200, vec![1])]),
            ..Default::default()
        };
        state.sessions.get_mut(&1).unwrap().settings = Some(previous.clone());
        state
            .roles
            .db()
            .write(|conn| {
                conn.execute_batch(
                    "CREATE TRIGGER fail_settings BEFORE UPDATE OF settings ON role \
                 BEGIN SELECT RAISE(ABORT, 'settings failure'); END;",
                )
                .map_err(Into::into)
            })
            .await
            .unwrap();
        let update = DbSettingInfo {
            client_setting: HashMap::from([(201, vec![2])]),
            ..Default::default()
        };
        let request = SaveSettingReq {
            db_setting_info: Some(update.clone()),
            ..Default::default()
        };
        state
            .save_settings(1, &request.encode_to_vec())
            .await
            .unwrap();
        assert_eq!(state.sessions[&1].settings, Some(previous.clone()));

        state
            .roles
            .db()
            .write(|conn| {
                conn.execute_batch("DROP TRIGGER fail_settings")
                    .map_err(Into::into)
            })
            .await
            .unwrap();
        state
            .save_settings(1, &request.encode_to_vec())
            .await
            .unwrap();
        let mut expected = previous;
        expected.merge(update.encode_to_vec().as_slice()).unwrap();
        assert_eq!(state.sessions[&1].settings, Some(expected.clone()));
        let stored = roles.get(role_id).await.unwrap().unwrap();
        assert_eq!(
            DbSettingInfo::decode(stored.settings.as_deref().unwrap()).unwrap(),
            expected
        );
    }

    #[tokio::test]
    async fn chat_tunnel_obeys_pending_resync_and_live_transport_suppression() {
        let (_root, roles, data) = checkpoint_fixture();
        let (mut state, _writer) = checkpoint_state(roles, data).await;
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        state.sessions.get_mut(&1).unwrap().channel = ChannelHandle::test_channel(tx);
        state.live_transports.insert(1);
        let message = chat::NotifyNewTextChatMessage::default();

        state.sessions.get_mut(&1).unwrap().self_pending = true;
        state.send_chat_tunnel(1, chat::NOTIFY_NEW_TEXT, &message);
        assert!(tokio::time::timeout(Duration::from_millis(20), rx.recv())
            .await
            .is_err());

        state.sessions.get_mut(&1).unwrap().self_pending = false;
        state.send_chat_tunnel(1, chat::NOTIFY_NEW_TEXT, &message);
        assert!(tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .unwrap()
            .is_some());

        state.live_transports.remove(&1);
        state.send_chat_tunnel(1, chat::NOTIFY_NEW_TEXT, &message);
        assert!(tokio::time::timeout(Duration::from_millis(20), rx.recv())
            .await
            .is_err());
    }

    #[tokio::test]
    async fn leave_scene_uses_explicit_instance_after_role_is_removed() {
        let (_root, roles, data) = checkpoint_fixture();
        let (mut state, _writer) = checkpoint_state(roles, data).await;
        let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
        role.instance_id = 77;
        let scene = role.scene;
        let generation = role.scene_generation;
        state.scenes.entry(scene).or_default().insert(1);
        state.dungeon_rt.instance_waves.insert(77, 2);
        state.instance_started_ms.insert(77, 1);
        state.completed_instances.insert(77);
        state.sessions.get_mut(&1).unwrap().role.take();

        state.leave_scene(1, scene, generation, 77);
        assert!(!state.dungeon_rt.instance_waves.contains_key(&77));
        assert!(!state.instance_started_ms.contains_key(&77));
        assert!(!state.completed_instances.contains(&77));
        assert!(!state
            .scenes
            .get(&scene)
            .is_some_and(|members| members.contains(&1)));
    }

    #[test]
    fn extracts_the_settings_submessage() {
        let settings = DbSettingInfo {
            client_setting: HashMap::from([(200, vec![1, 2, 3])]),
            ..Default::default()
        };
        let request = SaveSettingReq {
            db_setting_info: Some(settings.clone()),
            ..Default::default()
        };
        let wire = request.encode_to_vec();
        let payload = save_setting_payload(&wire).expect("field 2 is present");
        let decoded = DbSettingInfo::decode(payload).unwrap();
        assert_eq!(decoded.client_setting.get(&200), Some(&vec![1, 2, 3]));
    }

    #[test]
    fn ignores_requests_without_settings() {
        let request = SaveSettingReq::default();
        let wire = request.encode_to_vec();
        assert!(save_setting_payload(&wire).is_none());
        assert!(save_setting_payload(&[0x0a, 0x02, 0xff, 0xff]).is_none());
    }

    #[test]
    fn settings_sync_is_a_full_state_increment() {
        let settings = DbSettingInfo {
            client_setting: HashMap::from([(200, vec![7])]),
            common_setting: HashMap::from([(300, 42)]),
            wild_afk_info: Some(ro3_proto::romsg::SettingWildAfkInfo::default()),
            ..Default::default()
        };
        let increment = settings_sync(&settings);
        assert_eq!(increment.version, 1);
        assert!(increment.sync_all_mark);
        let client = increment.client_setting.get(&200).unwrap();
        match client.value.as_ref().unwrap() {
            ro3_proto::romsg::db_setting_info_increment::client_setting_field_increment::Value::All(bytes) => {
                assert_eq!(bytes, &vec![7]);
            }
            _ => panic!("client setting is not an `all` value"),
        }
        let common = increment.common_setting.get(&300).unwrap();
        match common.value.as_ref().unwrap() {
            ro3_proto::romsg::db_setting_info_increment::common_setting_field_increment::Value::All(value) => {
                assert_eq!(*value, 42);
            }
            _ => panic!("common setting is not an `all` value"),
        }
        assert!(increment.wild_afk_info.is_some());
    }

    #[test]
    fn self_entity_carries_identity_and_position() {
        let role = RoleRow {
            id: 9,
            account: "player".into(),
            area: 1,
            name: "Hero".into(),
            sex: 1,
            career: 1000,
            level: 1,
            hair: 3,
            create_time: 0,
            last_login_time: 0,
            scene_entry: 10111,
            pos_x: 156.0,
            pos_y: 0.0,
            pos_z: 192.0,
            face: 0.0,
            settings: None,
            exp: 0,
            job_level: 1,
            job_exp: 0,
            bonus_points: 0,
            stats: [1, 1, 1, 1, 1, 1],
            stat_plans: None,
            auto_decompose: None,
            power_record: None,
            equip_levels: None,
            card_plans: None,
            shop: None,
            season_talent: None,
            new_activity_info: None,
            daily_activity: None,
            stage_rewards: None,
            growth_class: None,
            skill_info: None,
            guild_id: 0,
        };
        let entity = self_entity(
            &role,
            &[],
            [156.0, 0.0, 192.0],
            0.5,
            &[],
            UnitControl::default(),
            false,
            0,
        );
        assert_eq!(entity.uuid, 9);
        assert_eq!(entity.name, "Hero");
        assert_eq!(entity.entity_type, 3);
        assert_eq!(entity.cur_use_appearances.get(&HAIR_SLOT), Some(&3));
        let movement = entity.movement_info.unwrap();
        assert_eq!(movement.pos.unwrap().z, 192.0);
        assert_eq!(entity.notify_type, entity_base::NotifyType::All as i32);
        assert!(entity.property.is_empty());
    }

    #[test]
    fn player_properties_fall_back_without_attribute_config() {
        let root = std::env::temp_dir().join(format!(
            "ro3-world-props-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("config")).unwrap();
        let data = ro3_data::GameData::load(&root);
        let role = RoleRow {
            id: 9,
            account: "player".into(),
            area: 1,
            name: "Hero".into(),
            sex: 1,
            career: 1000,
            level: 1,
            hair: 3,
            create_time: 0,
            last_login_time: 0,
            scene_entry: 10111,
            pos_x: 156.0,
            pos_y: 0.0,
            pos_z: 192.0,
            face: 0.0,
            settings: None,
            exp: 0,
            job_level: 1,
            job_exp: 0,
            bonus_points: 0,
            stats: [1, 1, 1, 1, 1, 1],
            stat_plans: None,
            auto_decompose: None,
            power_record: None,
            equip_levels: None,
            card_plans: None,
            shop: None,
            season_talent: None,
            new_activity_info: None,
            daily_activity: None,
            stage_rewards: None,
            growth_class: None,
            skill_info: None,
            guild_id: 0,
        };
        let properties = player_properties(
            &data,
            &role,
            &[],
            &[],
            &ro3_db::EquipLevels::default(),
            &[],
            &[],
            &[],
            &[],
        );
        let value = |idx: i32| {
            properties
                .iter()
                .find(|property| property.idx == i64::from(idx))
                .map(|property| property.data)
        };
        assert_eq!(value(attr::MAX_HP), Some(100));
        assert_eq!(value(attr::HP), Some(100));
        assert_eq!(value(attr::SPEED), Some(700));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn npc_entity_uses_the_world_data_shape() {
        let npc = ro3_data::WorldNpc {
            uid: (1i64 << 40) | (10111 << 16) | 2,
            scene: 10111,
            kind: ro3_data::WorldNpcKind::Npc,
            npc_id: 7010001,
            name: "Guide".into(),
            camp: 1,
            x: 160.0,
            y: 0.5,
            z: 190.0,
            face: 90.0,
            is_kapula_arrival: false,
            entry: serde_json::Value::Null,
        };
        let entity = npc_entity(&npc);
        assert_eq!(entity.uuid, npc.uid as u64);
        assert_eq!(entity.entity_template_id, 7010001);
        assert_eq!(entity.entity_type, 2); // UT_Npc
        assert_eq!(entity.name, "Guide");
        let movement = entity.movement_info.unwrap();
        let pos = movement.pos.unwrap();
        assert_eq!((pos.x, pos.y, pos.z), (160.0, 0.5, 190.0));
        assert_eq!(movement.face, 90.0);
    }

    fn test_monster() -> MonsterUnit {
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
        MonsterUnit {
            uid: (1i64 << 41) | 7,
            scene: 10111,
            instance_id: 0,
            pos: [200.0, 0.0, 210.0],
            face: 270.0,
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
            boss_skills: None,
            boss_rotation: None,
            custom_data: Vec::new(),
            mvp: None,
            combat: MonsterCombat::from_template(&template),
            control: UnitControl::default(),
            template,
        }
    }

    #[test]
    fn monster_entity_carries_live_stats() {
        let unit = test_monster();
        let entity = monster_entity(&unit, 99);
        assert_eq!(entity.uuid, unit.uid as u64);
        assert_eq!(entity.entity_type, 1);
        assert_eq!(entity.entity_template_id, 150001);
        assert_eq!(entity.entity_camp, 2);
        assert_eq!(entity.element_type, 3);
        assert_eq!(entity.born_time_ms, 1234);
        let property = |idx: i64| {
            entity
                .property
                .iter()
                .find(|property| property.idx == idx)
                .map(|property| property.data)
        };
        assert_eq!(property(101), Some(500));
        assert_eq!(property(2000), Some(500));
        assert_eq!(property(2002), Some(5));
        assert_eq!(property(113), Some(140));
        assert_eq!(entity.movement_info.unwrap().pos.unwrap().z, 210.0);
    }

    #[test]
    fn hostile_buffs_overlay_monster_stats_and_control_masks() {
        let root = std::env::temp_dir().join(format!("ro3-hostile-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config/BuffConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "9101": {"_iID": 9101, "_iBuffID": 9101, "_iTime": 5000,
                         "_iType": 2, "_kBuffCategory": [14], "_kChangeAttri": [[113, -40], [114, -2000]]},
                "9102": {"_iID": 9102, "_iBuffID": 9016, "_iType": 2, "_kBuffCategory": [37]},
                "9103": {"_iID": 9103, "_iBuffID": 9103, "_iType": 1, "_kBuffCategory": [20]},
                "9104": {"_iID": 9104, "_iBuffID": 9025, "_iType": 2}
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            root.join("config/SpecialStatusConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "18": {"_kForbidden": [3, 5], "_iStaggerType": 1}
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            root.join("config/AttributeConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "115": {"_iID": 115, "_iPreAttri": 115, "_iCalculateType": 1, "_iDataType": 0},
                "114": {"_iID": 114, "_iPreAttri": 115, "_iCalculateType": 4, "_iDataType": 1}
            }))
            .unwrap(),
        )
        .unwrap();
        let data = ro3_data::GameData::load(&root);
        let mut unit = test_monster();
        let mut serial = 1;
        add_buff(
            &mut unit.buffs,
            &data,
            BuffPlacement {
                config_id: 9101,
                duration_ms: 5000,
                source_id: 7,
                shield_per_pile: 0,
                periodic_source: None,
            },
            &mut serial,
            1_000,
        );
        let sheet = monster_stat_sheet(&data, &unit, 1_000);
        assert_eq!(sheet.value(attr::SPEED), 100);
        assert_eq!(sheet.value(attr::BASE_ASPD), 80);
        let combat = monster_combat(&sheet);
        assert_eq!((combat.speed_cm, combat.base_aspd), (100, 80));
        assert_eq!(unit_control(&data, &unit.buffs, 1_000).forbidden, 0);
        add_buff(
            &mut unit.buffs,
            &data,
            BuffPlacement {
                config_id: 9102,
                duration_ms: 5000,
                source_id: 7,
                shield_per_pile: 0,
                periodic_source: None,
            },
            &mut serial,
            1_000,
        );
        let control = unit_control(&data, &unit.buffs, 1_000);
        assert_eq!(control.status, 1 << 17);
        assert_eq!(control.forbidden, 4 | 16);
        assert_eq!(control.stagger, 2);
        assert!(control.forbid_move && control.forbid_attack);
        // A live control-immune holder refuses incoming controls, not ordinary debuffs.
        add_buff(
            &mut unit.buffs,
            &data,
            BuffPlacement {
                config_id: 9103,
                duration_ms: 5000,
                source_id: 7,
                shield_per_pile: 0,
                periodic_source: None,
            },
            &mut serial,
            1_000,
        );
        assert!(unit_resists_control(
            &data,
            &unit.buffs,
            data.row("BuffConfig", 9102).unwrap(),
            1_000
        ));
        assert!(!unit_resists_control(
            &data,
            &unit.buffs,
            data.row("BuffConfig", 9101).unwrap(),
            1_000
        ));
        add_buff(
            &mut unit.buffs,
            &data,
            BuffPlacement {
                config_id: 9104,
                duration_ms: 5000,
                source_id: 7,
                shield_per_pile: 0,
                periodic_source: None,
            },
            &mut serial,
            1_000,
        );
        assert!(unit_control(&data, &unit.buffs, 1_000).blind);
        assert!(!unit_control(&data, &unit.buffs, 6_001).forbid_move);
    }

    #[test]
    fn hostile_tag_rules_scale_duration_and_guaranteed_chances_land() {
        let root = std::env::temp_dir().join(format!("ro3-tags-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config/BuffConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "9201": {"_iID": 9201, "_iBuffID": 9201, "_iType": 2,
                         "_iTime": 5000, "_kBuffCategory": [14]}
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            root.join("config/BuffTagConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "1": {"_kBuffCategory": [14], "_iFormula": 2, "_iAtkAttrID": 700, "_iDefAttrID": 701}
            }))
            .unwrap(),
        )
        .unwrap();
        let data = ro3_data::GameData::load(&root);
        let caster = data.compute_stats(&HashMap::from([(700, 420.0)]));
        let target = data.compute_stats(&HashMap::from([(701, 420.0)]));
        let chance = tag_factor(&data, 420, 0, 1);
        assert!((chance - 1.42).abs() < 1e-9, "{chance}");
        assert!((tag_factor(&data, -10_000, 0, 1) - 0.1).abs() < 1e-9);
        assert!(
            (tag_factor(&data, 420, 420, 2) - (1.0 - (420.0f64 / 1_420.0).powi(2))).abs() < 1e-9
        );
        assert!(rand::thread_rng().gen_bool(1.0));
        assert_eq!(caster.value(700), 420);
        assert_eq!(target.value(701), 420);
        let roll = hostile_buff_roll(&data, 9201, 10_000.0, 1_000, &caster, &target);
        assert!(roll.is_some(), "tags={:?}", data.table("BuffTagConfig"));
        let (_, duration) = roll.unwrap();
        assert_eq!(duration, 913);
        let (_, duration) = hostile_buff_roll(&data, 9201, 10_000.0, 0, &caster, &target).unwrap();
        assert_eq!(duration, 4_563);
        assert!(hostile_buff_roll(&data, 9201, 0.0, 1_000, &caster, &target).is_none());
        std::fs::write(
            root.join("config/PublicParamConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "FormulaParamState1": 20, "FormulaParamState2": 500
            }))
            .unwrap(),
        )
        .unwrap();
        let custom = ro3_data::GameData::load(&root);
        assert!((tag_factor(&custom, 420, 0, 1) - 1.84).abs() < 1e-9);
        let (_, duration) =
            hostile_buff_roll(&custom, 9201, 10_000.0, 1_000, &caster, &target).unwrap();
        assert_eq!(duration, 792);
    }

    #[test]
    fn halo_rules_inherit_group_levels_and_select_nearest_targets() {
        let root = std::env::temp_dir().join(format!("ro3-halo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config/HaloConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "1": {"_iID": 1, "_iRadius": 500, "_iTickTime": 250, "_iTargetMax": 2,
                      "_iTargetType": 1, "_iExtraTarget": [1]}
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            root.join("config/BuffConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "1": {"_iID": 1, "_iBuffID": 10, "_kLogicData": [2, 1, 999]},
                "2": {"_iID": 2, "_iBuffID": 20},
                "3": {"_iID": 3, "_iBuffID": 10, "_kLogicData": [4]},
                "4": {"_iID": 4, "_iBuffID": 40}
            }))
            .unwrap(),
        )
        .unwrap();
        let data = ro3_data::GameData::load(&root);
        let rule = halo_rule(&data, data.row("BuffConfig", 1).unwrap()).unwrap();
        assert_eq!((rule.radius, rule.tick_ms, rule.target_max), (5.0, 250, 2));
        assert!(rule.include_self && !rule.hostile);
        assert_eq!(rule.applied, vec![2]);
        assert_eq!(rule.id, 1);
        let inherited = halo_rule(&data, data.row("BuffConfig", 3).unwrap()).unwrap();
        assert_eq!(inherited.id, 3);
        assert_eq!(inherited.applied, vec![4]);
        assert_eq!(inherited.radius, 5.0);
        let players = vec![
            (1, 7, [0.0, 0.0, 0.0]),
            (2, 8, [1.0, 0.0, 0.0]),
            (3, 9, [4.0, 0.0, 0.0]),
            (4, 10, [6.0, 0.0, 0.0]),
        ];
        let targets = select_halo_targets(7, [0.0; 3], &rule, players.clone(), Vec::new());
        assert_eq!(targets, vec![HaloTarget::Player(7), HaloTarget::Player(8)]);
        let hostile = HaloRule {
            hostile: true,
            include_self: false,
            target_max: 1,
            ..rule
        };
        let targets = select_halo_targets(
            7,
            [0.0; 3],
            &hostile,
            players,
            vec![(20, [2.0, 0.0, 0.0]), (21, [3.0, 0.0, 0.0])],
        );
        assert_eq!(targets, vec![HaloTarget::Monster(20)]);
    }

    #[test]
    fn kings_grace_counts_live_slow_piles_and_stacks_every_tick() {
        let live = |config_id, pile, expire_ms| ActiveBuff {
            guid: config_id as i64,
            config_id,
            expire_ms,
            duration_ms: 3_000,
            pile,
            source_id: 7,
            shield: 0,
            state: 0,
            periodic_source: None,
            cooked_food_attribute: None,
            next_periodic_ms: 0,
        };
        let buffs = vec![
            live(1_162_101, 2, 2_000),
            live(1_162_101, 3, 2_000),
            live(1_162_101, 5, 500),
            live(9_026_101, 5, 2_000),
        ];
        assert_eq!(kings_grace_piles(&buffs, 1_000), 5);
        assert_eq!(kings_grace_piles(&buffs, 2_000), 0);
        let rule = HaloRule {
            id: 1_162_001,
            radius: 5.0,
            tick_ms: 200,
            target_max: 5,
            hostile: true,
            include_self: false,
            applied: vec![1_162_101],
        };
        assert!(stacks_every_tick(&rule));
        assert!(!stacks_every_tick(&HaloRule {
            id: 1_162_101,
            ..rule
        }));
    }

    #[test]
    fn periodic_rules_require_client_formulas_and_tick_at_expiry() {
        let root = std::env::temp_dir().join(format!("ro3-periodic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config/BuffConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "1": {"_iID": 1, "_iBuffID": 1, "_iType": 2, "_iDmgType": 2,
                      "_iEleType": 4, "_kData1": [6000], "_kDamageFormulaExtra": ["T_Xplus1_Xplus2_Xisbuff"],
                      "_kDamageParamExtra": [[0.5, 0, 0]]},
                "2": {"_iID": 2, "_iBuffID": 2, "_kDamageFormulaExtra": ["T_AXaddBadd3_etc"],
                      "_kDamageParamExtra": [[0, 0, 101, 30]]},
                "3": {"_iID": 3, "_iBuffID": 3, "_iType": 2, "_iDmgType": 1, "_kData1": [1000]}
            })).unwrap(),
        ).unwrap();
        let data = ro3_data::GameData::load(&root);
        let damage = periodic_rule(&data, data.row("BuffConfig", 1).unwrap()).unwrap();
        assert!(matches!(damage.kind, PeriodicKind::Damage));
        assert_eq!(
            (
                damage.interval_ms,
                damage.magic,
                damage.element,
                damage.ratio
            ),
            (500, true, 4, 6000)
        );
        let heal = periodic_rule(&data, data.row("BuffConfig", 2).unwrap()).unwrap();
        assert!(matches!(heal.kind, PeriodicKind::Heal));
        assert_eq!(
            (heal.interval_ms, heal.heal_attr, heal.heal_flat),
            (1000, 101, 30)
        );
        assert!(periodic_rule(&data, data.row("BuffConfig", 3).unwrap()).is_none());
        let mut buff = ActiveBuff {
            guid: 1,
            config_id: 1,
            expire_ms: 2_500,
            duration_ms: 2_500,
            pile: 2,
            source_id: 7,
            shield: 0,
            state: 0,
            periodic_source: None,
            cooked_food_attribute: None,
            next_periodic_ms: 0,
        };
        assert!(!periodic_due(&mut buff, damage, 499));
        assert!(periodic_due(&mut buff, damage, 500));
        assert!(periodic_due(&mut buff, damage, 2_500));
        assert!(!periodic_due(&mut buff, damage, 2_501));
        let mut short = ActiveBuff {
            expire_ms: 200,
            duration_ms: 200,
            next_periodic_ms: 0,
            ..buff
        };
        assert!(!periodic_due(&mut short, damage, 199));
        assert!(periodic_due(&mut short, damage, 200));
        assert_eq!(periodic_heal_amount(1_000, 500, 30), 80);
        let source = PeriodicSource {
            uid: 7,
            atk: 100,
            matk: 200,
            level: 10,
            element: 1,
        };
        let defender = DefenderStats {
            def: 20,
            mdef: 40,
            flee: 0,
            res_cri: 0,
            attributes: Default::default(),
            race: 0,
            element: 0,
            size: 0,
            kind: Default::default(),
        };
        assert_eq!(
            periodic_damage_amount(source, defender, damage, 2, &data, 1),
            200
        );
    }

    #[test]
    fn periodic_damage_keeps_the_applier_snapshot() {
        let root = std::env::temp_dir().join(format!("ro3-periodic-source-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(root.join("config/BuffConfig.json"), serde_json::to_vec(&serde_json::json!({
            "1": {"_iID": 1, "_iBuffID": 1, "_iType": 2, "_iDmgType": 2, "_kData1": [1000],
                  "_kDamageFormulaExtra": ["T_Xplus1_Xplus2_Xisbuff"], "_kDamageParamExtra": [[1, 0, 0]]}
        })).unwrap()).unwrap();
        let data = ro3_data::GameData::load(&root);
        let source = PeriodicSource {
            uid: 7,
            atk: 10,
            matk: 99,
            level: 5,
            element: 1,
        };
        let mut buffs = Vec::new();
        let mut serial = 900_000;
        let first = add_buff(
            &mut buffs,
            &data,
            BuffPlacement {
                config_id: 1,
                duration_ms: 2_000,
                source_id: 7,
                shield_per_pile: 0,
                periodic_source: Some(source),
            },
            &mut serial,
            1_000,
        )
        .added
        .unwrap();
        assert_eq!(first.periodic_source, Some(source));
        let next = PeriodicSource {
            matk: 500,
            ..source
        };
        let refreshed = add_buff(
            &mut buffs,
            &data,
            BuffPlacement {
                config_id: 1,
                duration_ms: 2_000,
                source_id: 7,
                shield_per_pile: 0,
                periodic_source: Some(next),
            },
            &mut serial,
            1_500,
        )
        .added
        .unwrap();
        assert_eq!(refreshed.guid, first.guid);
        assert_eq!(refreshed.periodic_source, Some(next));
    }

    #[test]
    fn control_decay_shortens_duration_then_grants_immunity() {
        let root = std::env::temp_dir().join(format!("ro3-decay-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config/BuffConfig.json"),
            br#"{"9000":{"_iID":9000,"_iBuffID":9000,"_iType":1,"_kBuffCategory":[20]}}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("config/SpecialStatusDecay.json"),
            serde_json::to_vec(&serde_json::json!({
                "1": {"_iID": 1, "_iDecayType": 10000, "_iDecayRatio": 5000,
                      "_iImmunityTime": 10000, "_iImmunodetection": 3,
                      "_iIntervalDetection": 5000, "_kBuffCategory": [13]}
            }))
            .unwrap(),
        )
        .unwrap();
        let data = ro3_data::GameData::load(&root);
        let control = serde_json::json!({"_iType": 2, "_kBuffCategory": [13, 37]});
        let other = serde_json::json!({"_iType": 2, "_kBuffCategory": [14, 37]});
        let mut tracks = HashMap::new();
        for (now, expected) in [
            (1_000, Some(10_000)),
            (2_000, Some(5_000)),
            (3_000, None),
            (4_000, None),
        ] {
            assert_eq!(
                incoming_player_buff_duration(
                    &data,
                    (7, 9, 10111),
                    &control,
                    10_000,
                    now,
                    &[],
                    &mut tracks,
                ),
                expected
            );
        }
        let immune = [ActiveBuff {
            guid: 900_100,
            config_id: 9000,
            expire_ms: 10_000,
            duration_ms: 10_000,
            pile: 1,
            source_id: 7,
            shield: 0,
            state: 0,
            periodic_source: None,
            cooked_food_attribute: None,
            next_periodic_ms: 0,
        }];
        assert_eq!(
            incoming_player_buff_duration(
                &data,
                (7, 9, 10111),
                &other,
                10_000,
                4_000,
                &immune,
                &mut tracks
            ),
            None
        );
        assert_eq!(
            control_decay_duration(&data, 10111, (7, 9), &other, 10_000, 4_000, &mut tracks),
            Some(10_000)
        );
        // A self-applied control bypasses an active immunity window.
        assert_eq!(
            incoming_player_buff_duration(
                &data,
                (7, 7, 10111),
                &control,
                10_000,
                4_000,
                &[],
                &mut tracks
            ),
            Some(10_000)
        );
        assert_eq!(
            control_decay_duration(&data, 10111, (7, 9), &control, 10_000, 25_000, &mut tracks),
            Some(10_000)
        );
    }

    #[test]
    fn monster_outgoing_damage_reads_the_live_combat_overlay() {
        let template = test_monster().template;
        let mut combat = MonsterCombat::from_template(&template);
        combat.atk = 40;
        assert_eq!(
            monster_combat_hit_damage(
                &combat,
                &template,
                None,
                &DefenderStats::default(),
                fixed_rolls(),
                0.0,
            )
            .0,
            40
        );
        assert_eq!(
            monster_combat_hit_damage(
                &combat,
                &template,
                Some(test_skill()),
                &DefenderStats::default(),
                fixed_rolls(),
                0.0,
            )
            .0,
            40
        );
    }

    #[test]
    fn monster_control_flags_stop_swings_and_blind_limits_acquisition() {
        let mut unit = test_monster();
        unit.target = Some(7);
        unit.next_swing_ms = 0;
        unit.control.forbid_attack = true;
        let players = HashMap::from([(
            7,
            PlayerView {
                scene: unit.scene,
                instance_id: 0,
                pos: unit.pos,
                loading: false,
                dead: false,
            },
        )]);
        let target_pos = unit.pos;
        assert!(fight(&mut unit, None, 7, target_pos, 1_000).is_empty());
        unit.control.blind = true;
        assert!(nearest_target(&unit, &[7], &players).is_some());
        let players = HashMap::from([(
            7,
            PlayerView {
                scene: unit.scene,
                instance_id: 0,
                pos: [206.0, 0.0, 210.0],
                loading: false,
                dead: false,
            },
        )]);
        assert!(nearest_target(&unit, &[7], &players).is_none());
    }

    #[test]
    fn monster_targeting_never_crosses_private_instances() {
        let mut unit = test_monster();
        unit.instance_id = 5;
        let players = HashMap::from([
            (
                7,
                PlayerView {
                    scene: unit.scene,
                    instance_id: 4,
                    pos: unit.pos,
                    loading: false,
                    dead: false,
                },
            ),
            (
                8,
                PlayerView {
                    scene: unit.scene,
                    instance_id: 5,
                    pos: [206.0, 0.0, 210.0],
                    loading: false,
                    dead: false,
                },
            ),
        ]);
        assert_eq!(nearest_target(&unit, &[7, 8], &players), Some(8));
        assert_eq!(nearest_target(&unit, &[7], &players), None);
    }

    #[test]
    fn heal_formula_reads_the_level_bonus() {
        let row = serde_json::json!({
            "_kDamageFormulaExtra": ["T_AXadd0_Xisskilllv"],
            "_kDamageParamExtra": [[1, 10, 0, 1]]
        });
        assert!((LoopState::heal_formula_factor(&row, 100) - 1.1).abs() < 1e-9);
        let plain = serde_json::json!({});
        assert_eq!(LoopState::heal_formula_factor(&plain, 50), 1.0);
    }

    #[test]
    fn sorting_a_pack_follows_the_item_sort_order() {
        let root = std::env::temp_dir().join(format!(
            "ro3-sort-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config/ItemConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "501": {"_iID": 501, "_iSort": 20},
                "502": {"_iID": 502, "_iSort": 10},
                "503": {"_iID": 503, "_iSort": 10}
            }))
            .unwrap(),
        )
        .unwrap();
        let data = ro3_data::GameData::load(&root);
        let row = |guid, entry, stack, pack, sort| ItemRow {
            guid,
            entry,
            stack,
            pack,
            sort,
            expire_tm: 0,
            is_locked: false,
            bind_type: 0,
            bind_expire: 0,
            grid: 0,
            attrs: Default::default(),
            enchantments: Default::default(),
        };
        let mut items = vec![
            row(1, 501, 1, 1, 1),
            row(2, 502, 1, 1, 2),
            row(3, 503, 4, 1, 3),
            row(4, 501, 1, 2, 1),
        ];
        assert_eq!(sort_pack(&data, &mut items, 1), 3);
        // _iSort 10 rows first (entry 502 before 503, whose stack is larger only after entry),
        // then _iSort 20. Pack 2 keeps its sort.
        assert_eq!(
            items.iter().map(|item| item.sort).collect::<Vec<_>>(),
            vec![3, 1, 2, 1]
        );
        assert_eq!(sort_pack(&data, &mut items, 1), 0);
    }

    #[test]
    fn item_use_effects_recover_flat_and_percent_pools() {
        let data = ro3_data::GameData::load(std::env::temp_dir().join("ro3-item-effects-test"));
        let recover = |row: &serde_json::Value, count, hp, sp| {
            item_effects(&data, row, count, 1000, 500, hp, sp)
                .map(|effects| (effects.hp, effects.sp))
        };
        // `[100, 1 HP / 2 SP, flat, per-10000 of max]`; both are multiplied by the count and
        // clamped to what the pool is missing.
        let row = serde_json::json!({
            "_iIsUse": 1,
            "_iUseEffect": [[100, 1, 50, 1000], [100, 2, 10, 0]],
        });
        assert_eq!(recover(&row, 2, 100, 100), Ok((300, 20)));
        assert_eq!(recover(&row, 2, 950, 490), Ok((50, 10)));
        let buff = serde_json::json!({"_iIsUse": 1, "_iUseEffect": [[203, 9001]]});
        let effects = item_effects(&data, &buff, 2, 1000, 500, 0, 0).unwrap();
        assert_eq!((effects.hp, effects.sp), (0, 0));
        assert_eq!(effects.buffs, vec![9001]);
        let wing = serde_json::json!({"_iIsUse": 1, "_iUseEffect": [[101, 0]]});
        assert!(
            item_effects(&data, &wing, 1, 1000, 500, 0, 0)
                .unwrap()
                .jump_same_map
        );
        let butterfly = serde_json::json!({"_iIsUse": 1, "_iUseEffect": [[102, 0], [104]]});
        assert_eq!(
            item_effects(&data, &butterfly, 1, 1000, 500, 0, 0).err(),
            Some(ERROR_FEATURE_UNAVAILABLE)
        );
        let mixed = serde_json::json!({
            "_iIsUse": 1,
            "_iUseEffect": [[100, 1, 50, 0], [203, 9001]],
        });
        assert_eq!(recover(&mixed, 2, 0, 0), Ok((100, 0)));
        let unsupported = serde_json::json!({"_iIsUse": 1, "_iUseEffect": [[999, 1]]});
        assert_eq!(
            recover(&unsupported, 1, 0, 0),
            Err(ERROR_FEATURE_UNAVAILABLE)
        );
        let inert = serde_json::json!({"_iIsUse": 0, "_iUseEffect": []});
        assert_eq!(recover(&inert, 1, 0, 0), Err(ERROR_ITEM_CANNOT_BE_USED));
    }

    #[test]
    fn item_combine_validates_costs_and_commits_bag_and_currency_together() {
        let root = std::env::temp_dir().join(format!(
            "ro3-combine-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config/ItemConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "501": {"_iID": 501, "_iType": 9, "_iStackLimit": 100},
                "7": {"_iID": 7, "_iType": 1},
                "602": {"_iID": 602, "_iType": 9, "_iStackLimit": 100,
                        "_kCombine": [[501, 2], [7, 5]]},
                "604": {"_iID": 604, "_iType": 9, "_iStackLimit": 100,
                        "_kCombine": [[501, -1]]}
            }))
            .unwrap(),
        )
        .unwrap();
        let data = ro3_data::GameData::load(&root);
        let row = |guid, entry, stack| ItemRow {
            guid,
            entry,
            stack,
            pack: 1,
            sort: guid,
            expire_tm: 0,
            is_locked: false,
            bind_type: 0,
            bind_expire: 0,
            grid: 0,
            attrs: Default::default(),
            enchantments: Default::default(),
        };
        let items = vec![row(1, 501, 3), row(2, 501, 3)];
        let currency = vec![(7, 10)];
        assert_eq!(
            combine_exchange(&data, &items, &currency, 602, 2, &[(7, 9), (501, 4)]),
            Err(ERROR_PARAMETER)
        );
        assert_eq!(
            combine_exchange(&data, &items, &[(7, 9)], 602, 2, &[]),
            Err(ERROR_ITEMS_SHORT)
        );
        assert_eq!(
            combine_exchange(&data, &items, &currency, 604, 1, &[]),
            Err(ERROR_ITEMS_SHORT)
        );
        assert_eq!(
            items.iter().map(|item| item.stack).collect::<Vec<_>>(),
            vec![3, 3]
        );
        assert_eq!(currency, vec![(7, 10)]);
        let (combined, currency) =
            combine_exchange(&data, &items, &currency, 602, 2, &[(7, 10), (501, 4)]).unwrap();
        assert_eq!(currency, vec![(7, 0)]);
        assert_eq!(
            combined
                .iter()
                .map(|item| (item.entry, item.stack))
                .collect::<Vec<_>>(),
            vec![(501, 2), (602, 2)]
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn auto_decompose_setting_validates_tabs_conditions_and_options() {
        let root = std::env::temp_dir().join(format!(
            "ro3-auto-decompose-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config/DecomposeConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "1": {"_iID": 1, "_kAutomatic": [1]},
                "2": {"_iID": 2, "_kAutomatic": []}
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            root.join("config/DecomposeConditionConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "1": {"_iID": 1, "_kParam": [2, 3]}
            }))
            .unwrap(),
        )
        .unwrap();
        let data = ro3_data::GameData::load(&root);
        let setting = |tab_id, options: Vec<i32>| ItemAutoDecomposeSettingReq {
            tab_id,
            option_setting: [(1, ro3_proto::romsg::OptionGroup { options })].into(),
            is_open: true,
        };
        assert_eq!(
            validate_auto_decompose_setting(&data, &setting(99, vec![2])),
            Err(ERROR_DECOMPOSE_TAB_MISSING)
        );
        assert_eq!(
            validate_auto_decompose_setting(&data, &setting(2, vec![2])),
            Err(ERROR_PARAMETER)
        );
        assert_eq!(
            validate_auto_decompose_setting(&data, &setting(1, vec![2, 2])),
            Err(ERROR_PARAMETER)
        );
        assert_eq!(
            validate_auto_decompose_setting(&data, &setting(1, vec![99])),
            Err(ERROR_PARAMETER)
        );
        assert_eq!(
            validate_auto_decompose_setting(&data, &setting(1, vec![2, 3])),
            Ok(())
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn auto_decompose_only_consumes_new_unlocked_quantity_and_grants_returns_once() {
        let root = std::env::temp_dir().join(format!(
            "ro3-auto-loot-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config/ItemConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "501": {"_iID": 501, "_iType": 9, "_iQuality": 2, "_iStackLimit": 100,
                        "_kDecompose": [[7, 2]]},
                "502": {"_iID": 502, "_iType": 9, "_iQuality": 2, "_iStackLimit": 100,
                        "_kDecompose": [[501, 1]]},
                "7": {"_iID": 7, "_iType": 1}
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            root.join("config/DecomposeConfig.json"),
            br#"{"1":{"_iID":1,"_kAutomatic":[1],"_iType":[9]}}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("config/DecomposeConditionConfig.json"),
            br#"{"1":{"_iID":1,"_iType":1,"_kParam":[2]}}"#,
        )
        .unwrap();
        let data = ro3_data::GameData::load(&root);
        let setting = ItemAutoDecomposeSettingReq {
            tab_id: 1,
            option_setting: [(1, ro3_proto::romsg::OptionGroup { options: vec![2] })].into(),
            is_open: true,
        };
        let settings = AutoDecomposeSetting {
            tab_option_setting: [(1, setting)].into(),
        };
        let row = |guid, entry, stack, is_locked| ItemRow {
            guid,
            entry,
            stack,
            pack: 1,
            sort: guid,
            expire_tm: 0,
            is_locked,
            bind_type: 0,
            bind_expire: 0,
            grid: 0,
            attrs: Default::default(),
            enchantments: Default::default(),
        };
        let mut items = vec![
            row(1, 501, 5, false),
            row(2, 501, 3, false),
            row(3, 502, 1, false),
        ];
        items[2].stack += 2;
        items[0].stack += 2;
        items[1].is_locked = true;
        items[1].stack += 4;
        let before: HashMap<i64, i32> = [(1, 5), (2, 3), (3, 1)].into();
        let mut currency = Vec::new();
        let notice = auto_decompose_award(&data, &settings, &before, &mut items, &mut currency);
        assert_eq!(notice.decompose_item_info.get(&501), Some(&2));
        assert_eq!(notice.decompose_item_info.get(&502), Some(&2));
        assert_eq!(currency, vec![(7, 4)]);
        // The old units and newly gained locked units survive; returns may restack the
        // original instance and are never recursively dismantled.
        assert_eq!(items.iter().find(|item| item.guid == 1).unwrap().stack, 7);
        assert_eq!(items.iter().find(|item| item.guid == 2).unwrap().stack, 7);
        assert_eq!(
            items
                .iter()
                .filter(|item| item.entry == 501)
                .map(|item| item.stack)
                .sum::<i32>(),
            14
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn item_lock_sets_protection_without_toggling_and_preserves_inputs() {
        let items = vec![
            ItemRow {
                guid: 1,
                entry: 501,
                stack: 2,
                pack: 1,
                sort: 1,
                expire_tm: 0,
                is_locked: false,
                bind_type: 0,
                bind_expire: 0,
                grid: 0,
                attrs: Default::default(),
                enchantments: Default::default(),
            },
            ItemRow {
                grid: 3,
                ..ItemRow {
                    guid: 2,
                    entry: 601,
                    stack: 1,
                    pack: 2,
                    sort: 2,
                    expire_tm: 0,
                    is_locked: false,
                    bind_type: 0,
                    bind_expire: 0,
                    grid: 0,
                    attrs: Default::default(),
                    enchantments: Default::default(),
                }
            },
        ];
        assert_eq!(
            lock_decompose_protection(&items, 99, true),
            Err(ERROR_ITEM_MISSING)
        );
        assert!(items.iter().all(|item| !item.is_locked));
        let (locked, grid) = lock_decompose_protection(&items, 1, true).unwrap();
        assert_eq!(grid, 0);
        assert!(locked[0].is_locked);
        let (relocked, _) = lock_decompose_protection(&locked, 1, true).unwrap();
        assert!(relocked[0].is_locked);
        let (unlocked, grid) = lock_decompose_protection(&locked, 2, false).unwrap();
        assert_eq!(grid, 3);
        assert!(!unlocked[1].is_locked);
        assert!(locked[0].is_locked);
    }

    #[test]
    fn item_decompose_validates_instances_and_grants_returns_atomically() {
        let root = std::env::temp_dir().join(format!(
            "ro3-decompose-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config/ItemConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "501": {"_iID": 501, "_iType": 9, "_iStackLimit": 100},
                "7": {"_iID": 7, "_iType": 1},
                "602": {"_iID": 602, "_iType": 9, "_iStackLimit": 100,
                        "_kDecompose": [[501, 2], [7, 5]]},
                "603": {"_iID": 603, "_iType": 9, "_iStackLimit": 100},
                "604": {"_iID": 604, "_iType": 5, "_iEquipId": 1, "_iQuality": 2,
                        "_kDecompose": [[501, 1]]}
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            root.join("config/EquipConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "1": {"_iID": 1, "_iRank": 3, "_kBasicAttribute": [[101, 50]]}
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            root.join("config/EquipReturnConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "31": {"_iID": 31, "_iRank": 3, "_iQuality": 2, "_iEntriesNum": 1,
                       "_iSpecialNum": 1, "_kReturn": [[501, 8], [7, 20]]}
            }))
            .unwrap(),
        )
        .unwrap();
        let data = ro3_data::GameData::load(&root);
        let row = |guid, entry, stack| ItemRow {
            guid,
            entry,
            stack,
            pack: 1,
            sort: guid,
            expire_tm: 0,
            is_locked: false,
            bind_type: 0,
            bind_expire: 0,
            grid: 0,
            attrs: Default::default(),
            enchantments: Default::default(),
        };
        let mut gear = row(3, 604, 1);
        gear.attrs.insert(100, 11);
        gear.attrs.insert(140, 7);
        gear.attrs.insert(80, 22);
        let items = vec![row(1, 602, 3), row(2, 603, 1), gear];
        let currency = vec![(7, 10)];
        assert_eq!(
            decompose_exchange(&data, &items, &currency, &[]),
            Err(ERROR_NOTHING_TO_DECOMPOSE)
        );
        assert_eq!(
            decompose_exchange(&data, &items, &currency, &[(9, 1)]),
            Err(ERROR_ITEM_MISSING)
        );
        assert_eq!(
            decompose_exchange(&data, &items, &currency, &[(1, 4)]),
            Err(ERROR_ITEMS_SHORT)
        );
        assert_eq!(
            decompose_exchange(&data, &items, &currency, &[(2, 1)]),
            Err(ERROR_PARAMETER)
        );
        assert_eq!(
            items.iter().map(|item| item.stack).collect::<Vec<_>>(),
            vec![3, 1, 1]
        );
        assert_eq!(currency, vec![(7, 10)]);
        let (decomposed, currency) =
            decompose_exchange(&data, &items, &currency, &[(1, 2)]).unwrap();
        assert_eq!(currency, vec![(7, 20)]);
        assert_eq!(
            decomposed
                .iter()
                .map(|item| (item.entry, item.stack))
                .collect::<Vec<_>>(),
            vec![(602, 1), (603, 1), (604, 1), (501, 4)]
        );
        let (gear_decomposed, gear_currency) =
            decompose_exchange(&data, &items, &currency, &[(3, 1)]).unwrap();
        assert_eq!(gear_currency, vec![(7, 40)]);
        assert_eq!(
            gear_decomposed
                .iter()
                .map(|item| item.entry)
                .collect::<Vec<_>>(),
            vec![602, 603, 501]
        );
        assert_eq!(
            gear_decomposed
                .iter()
                .find(|item| item.entry == 501)
                .map(|item| item.stack),
            Some(8)
        );
        let mut worn = items[2].clone();
        worn.grid = 3;
        assert_eq!(
            equipment_attributes(&data, std::slice::from_ref(&worn)),
            vec![(101, 50.0), (11, 7.0)]
        );
        worn.attrs.insert(30, 103);
        worn.attrs.insert(60, 9);
        assert_eq!(
            equipment_attributes(&data, &[worn.clone()]),
            vec![(103, 9.0), (11, 7.0)]
        );
        worn.enchantments = [(
            7001,
            ro3_db::ItemEnchantment {
                attr: [(1, 2), (14, 4)].into(),
                get_time: 10,
            },
        )]
        .into();
        let mut with_enchants = equipment_attributes(&data, std::slice::from_ref(&worn));
        with_enchants.sort_by_key(|&(id, _)| id);
        assert_eq!(
            with_enchants,
            vec![(1, 2.0), (11, 7.0), (14, 4.0), (103, 9.0)]
        );
        worn.grid = 0;
        assert!(equipment_attributes(&data, std::slice::from_ref(&worn)).is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn equipment_creation_rolls_base_entries_and_specials() {
        let root = std::env::temp_dir().join(format!(
            "ro3-equip-roll-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("config")).unwrap();
        for (table, value) in [
            (
                "ItemConfig",
                serde_json::json!({
                    "605": {"_iID": 605, "_iType": 5, "_iEquipId": 2, "_iQuality": 2},
                    "606": {"_iID": 606, "_iType": 5, "_iEquipId": 3, "_iQuality": 2}
                }),
            ),
            (
                "EquipConfig",
                serde_json::json!({
                    "2": {"_iID": 2, "_iIfAppraise": 0, "_kBasicAttribute": [[101, 100, 200], [103, 10]],
                          "_kFixedEntries": [[109, 4]], "_iEntries": 1,
                          "_kFixedSpecialAttribute": [22, 23], "_kSpecial": [[2, 10000]]},
                    "3": {"_iID": 3, "_iIfAppraise": 1, "_kBasicAttribute": [[101, 100]]}
                }),
            ),
            (
                "EquipAttriRandom",
                serde_json::json!({
                    "1": {"_iID": 1, "_iQuality": 2, "_iWeight": 1, "_iRatio": 5000}
                }),
            ),
            (
                "AttributeConfig",
                serde_json::json!({
                    "101": {"_iID": 101, "_iPower": 3},
                    "109": {"_iID": 109, "_iPower": 5}
                }),
            ),
            (
                "EquipEntryRandom",
                serde_json::json!({
                    "1": {"_iID": 1, "_iQuality": 2, "_iWeight": 1, "_iNum": 1}
                }),
            ),
            (
                "EquipAttriGroupConfig",
                serde_json::json!({
                    "1": {"_iID": 1, "_iGroup": 1, "_iWeight": 1, "_iAttriID": 103, "_iMin": 2, "_iMax": 2},
                    "2": {"_iID": 2, "_iGroup": 1, "_iWeight": 1, "_iAttriID": 105, "_iMin": 3, "_iMax": 3}
                }),
            ),
            (
                "EquipSpecialGroupConfig",
                serde_json::json!({
                    "1": {"_iID": 1, "_iGroup": 2, "_iWeight": 1, "_iSpecialID": 23},
                    "2": {"_iID": 2, "_iGroup": 2, "_iWeight": 1, "_iSpecialID": 24}
                }),
            ),
            (
                "SpecialEffectConfig",
                serde_json::json!({
                    "22": {"_iID": 22, "_iGroupID": 9, "_iPower": 7},
                    "23": {"_iID": 23, "_iGroupID": 9},
                    "24": {"_iID": 24, "_iGroupID": 0}
                }),
            ),
        ] {
            std::fs::write(
                root.join(format!("config/{table}.json")),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        let data = ro3_data::GameData::load(&root);
        let attrs = roll_equipment_attributes(&data, 605, |max| max.saturating_sub(1)).unwrap();
        assert_eq!(attrs.get(&3), Some(&1));
        assert_eq!(attrs.get(&30), Some(&101));
        assert_eq!(attrs.get(&60), Some(&150));
        assert_eq!(attrs.get(&100), Some(&109));
        assert_eq!(attrs.get(&140), Some(&4));
        assert_eq!(attrs.get(&101), Some(&105));
        assert_eq!(attrs.get(&141), Some(&3));
        assert_eq!(attrs.get(&80), Some(&22));
        assert_eq!(attrs.get(&81), Some(&24));
        assert_eq!(attrs.len(), 11);
        let pending = roll_equipment_attributes(&data, 606, |_| 0).unwrap();
        assert_eq!(pending, [(3, 0), (30, 101), (60, 100)].into());
        assert_eq!(roll_equipment_attributes(&data, 7, |_| 0), None);
        let item = ItemRow {
            guid: 1,
            entry: 606,
            stack: 1,
            pack: 1,
            sort: 1,
            expire_tm: 0,
            is_locked: false,
            bind_type: 0,
            bind_expire: 0,
            grid: 0,
            attrs: pending,
            enchantments: Default::default(),
        };
        let (appraised, replies) =
            appraise_equipment(&data, std::slice::from_ref(&item), &[1], |_| 0).unwrap();
        assert_eq!(appraised[0].attrs.get(&3), Some(&1));
        assert_eq!(appraised[0].attrs.get(&60), Some(&100));
        assert_eq!(
            replies[0]
                .item_infos
                .get(&3)
                .and_then(|value| value.val.as_ref()),
            Some(&ItemAttrVal::LongVal(1))
        );
        assert_eq!(
            replies[0]
                .item_infos
                .get(&2)
                .and_then(|value| value.val.as_ref()),
            Some(&ItemAttrVal::LongVal(300))
        );
        assert_eq!(
            appraise_equipment(&data, std::slice::from_ref(&item), &[], |_| 0),
            Err(ERROR_PARAMETER)
        );
        assert_eq!(
            appraise_equipment(&data, std::slice::from_ref(&item), &[1, 1], |_| 0),
            Err(ERROR_PARAMETER)
        );
        assert_eq!(
            appraise_equipment(&data, &[item], &[2], |_| 0),
            Err(ERROR_ITEM_MISSING)
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn equipment_score_publishes_weighted_entries_specials_and_limits() {
        let root = std::env::temp_dir().join(format!(
            "ro3-equip-score-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("config")).unwrap();
        for (table, value) in [
            (
                "ItemConfig",
                serde_json::json!({
                    "605": {"_iID": 605, "_iType": 5},
                    "606": {"_iID": 606, "_iType": 1}
                }),
            ),
            (
                "AttributeConfig",
                serde_json::json!({
                    "1": {"_iID": 1, "_iPower": 3},
                    "2": {"_iID": 2, "_iPower": -10},
                    "3": {"_iID": 3, "_iPower": i64::MAX},
                    "4": {"_iID": 4, "_iPower": 2},
                    "5": {"_iID": 5, "_iPower": 0.5},
                    "6": {"_iID": 6, "_iPower": 0.4},
                    "7": {"_iID": 7, "_iPower": 1e1},
                    "8": {"_iID": 8, "_iPower": "bad"}
                }),
            ),
            (
                "SpecialEffectConfig",
                serde_json::json!({"10": {"_iID": 10, "_iPower": 7}}),
            ),
        ] {
            std::fs::write(
                root.join(format!("config/{table}.json")),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        let data = ro3_data::GameData::load(&root);
        let item = ItemRow {
            guid: 1,
            entry: 605,
            stack: 1,
            pack: 1,
            sort: 1,
            expire_tm: 0,
            is_locked: false,
            bind_type: 0,
            bind_expire: 0,
            grid: 0,
            attrs: [(3, 1), (30, 1), (60, 4), (100, 4), (140, 4), (80, 10)].into(),
            enchantments: [(
                7001,
                ro3_db::ItemEnchantment {
                    attr: [(1, 4)].into(),
                    get_time: 123,
                },
            )]
            .into(),
        };
        // Base 4*3 + entries 4*2 + special 7 = 27.
        assert_eq!(equipment_rating(&data, &item), 27);
        let mut unappraised = item.clone();
        unappraised.attrs.remove(&3);
        assert_eq!(equipment_rating(&data, &unappraised), 0);
        let mut ordinary = item.clone();
        ordinary.entry = 606;
        assert_eq!(equipment_rating(&data, &ordinary), 0);
        let mut negative = item.clone();
        negative.attrs = [(3, 1), (30, 2), (60, 1)].into();
        assert_eq!(equipment_rating(&data, &negative), 0);
        let mut saturated = item.clone();
        saturated.attrs = [(3, 1), (30, 3), (60, i64::MAX), (31, 3), (61, i64::MAX)].into();
        assert_eq!(equipment_rating(&data, &saturated), i64::MAX);
        let mut half = item.clone();
        half.attrs = [(3, 1), (30, 5), (60, 1)].into();
        assert_eq!(equipment_rating(&data, &half), 1);
        half.attrs = [(3, 1), (30, 6), (60, 1), (80, 10)].into();
        assert_eq!(equipment_rating(&data, &half), 7); // 0.4 + 7 rounds to 7.
        half.attrs = [(3, 1), (30, 6), (60, 1)].into();
        assert_eq!(equipment_rating(&data, &half), 0);
        half.attrs = [(3, 1), (30, 7), (60, 2)].into();
        assert_eq!(equipment_rating(&data, &half), 20);
        half.attrs = [(3, 1), (30, 8), (60, 2), (80, 10)].into();
        assert_eq!(equipment_rating(&data, &half), 7); // Non-numeric power is ignored.
        half.attrs = [(3, 1), (30, 2), (60, 1)].into();
        assert_eq!(equipment_rating(&data, &half), 0); // -0.5 clamps before rounding.
        for row in [item.clone(), unappraised] {
            let base = item_base_info(&data, &row);
            let score = base.item_infos.get(&2).and_then(|value| value.val.as_ref());
            assert_eq!(
                score,
                Some(&ItemAttrVal::LongVal(equipment_rating(&data, &row)))
            );
            let sync = items_increment(
                &data,
                std::slice::from_ref(&row),
                &[],
                &Default::default(),
                1,
            );
            let pack = match &sync.pack_info.get(&1).unwrap().value {
                Some(
                    ro3_proto::romsg::db_items_info_increment::pack_info_field_increment::Value::All(
                        pack,
                    ),
                ) => pack,
                other => panic!("unexpected pack {other:?}"),
            };
            assert_eq!(pack.items.get(&1).unwrap().item_infos, base.item_infos);
            assert_eq!(pack.items.get(&1).unwrap().enchantment, base.enchantment);
            assert_eq!(base.enchantment[&7001].get_time, 123);
            assert_eq!(base.enchantment[&7001].attr, [(1, 4)].into());
        }
        let mut worn = item.clone();
        worn.grid = 1;
        let sync = equip_increment(&data, &[worn], &ro3_db::EquipLevels::default(), 0, 1);
        let info = match &sync.items.get(&1).unwrap().value {
            Some(ro3_proto::romsg::db_equip_info_increment::items_field_increment::Value::All(
                info,
            )) => info,
            other => panic!("unexpected worn item {other:?}"),
        };
        assert_eq!(
            info.item_infos.get(&2).and_then(|value| value.val.as_ref()),
            Some(&ItemAttrVal::LongVal(27))
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn area_heals_include_the_caster_and_nearest_players() {
        let candidates = vec![
            (1, 10, [30.0, 0.0, 0.0]),
            (2, 20, [3.0, 0.0, 0.0]),
            (3, 30, [1.0, 0.0, 0.0]),
            (4, 40, [2.0, 0.0, 0.0]),
        ];
        let selected = select_friendly_recipients(10, [0.0; 3], 5.0, 3, candidates);
        assert_eq!(
            selected
                .into_iter()
                .map(|(_, id, _)| id)
                .collect::<Vec<_>>(),
            vec![30, 40, 20]
        );
        let alone = select_friendly_recipients(
            10,
            [0.0; 3],
            5.0,
            1,
            vec![(1, 10, [0.0; 3]), (2, 20, [30.0; 3])],
        );
        assert_eq!(alone, vec![(1, 10, [0.0; 3])]);
    }

    #[test]
    fn equipment_grids_follow_the_part_and_the_weapon_form() {
        assert_eq!(equip_grids(2, false), &[1]);
        assert_eq!(equip_grids(2, true), &[1, 2]);
        assert_eq!(equip_grids(4, false), &[3]);
        assert_eq!(equip_grids(7, false), &[6, 7]);
        assert!(equip_grids(0, false).is_empty());
        let row = |guid, pack, sort, grid| ItemRow {
            guid,
            entry: 601,
            stack: 1,
            pack,
            sort,
            expire_tm: 0,
            is_locked: false,
            bind_type: 0,
            bind_expire: 0,
            grid,
            attrs: Default::default(),
            enchantments: Default::default(),
        };
        let items = vec![row(1, 1, 5, 0), row(2, 2, 2, 3), row(3, 2, 9, 0)];
        // A worn row's sort does not count; a bag row's does.
        assert_eq!(next_bag_sort(&items, 2), 10);
        assert_eq!(next_bag_sort(&items, 1), 6);
        // 5007 lists the worn item and the active plan's grid map.
        let data = ro3_data::GameData::load(std::env::temp_dir().join("ro3-equip-grid-test"));
        let info = equip_increment(&data, &items, &ro3_db::EquipLevels::default(), 0, 7);
        assert_eq!(info.version, 7);
        assert!(info.sync_all_mark);
        assert!(info.items.contains_key(&2));
        assert!(!info.items.contains_key(&1));
        assert_eq!(info.current_equip_plan, Some(0));
        let plan = match &info.equip_plans.get(&0).unwrap().value {
            Some(
                ro3_proto::romsg::db_equip_info_increment::equip_plans_field_increment::Value::All(
                    plan,
                ),
            ) => plan,
            other => panic!("unexpected plan value {other:?}"),
        };
        assert_eq!(plan.items_equip_grid.get(&3), Some(&2));
    }

    #[test]
    fn buff_tuples_skip_malformed_rows() {
        let row = serde_json::json!({
            "_kBuff1": [[9001, 10000, 5000], [9002, 5000], [0, 1, 1], [9003, 2500, 0]]
        });
        assert_eq!(
            buff_tuples(&row),
            vec![(9001, 10000.0, 5000), (9003, 2500.0, 0)]
        );
        assert!(buff_tuples(&serde_json::json!({})).is_empty());
    }

    fn cooked_food_rows() -> (serde_json::Value, serde_json::Value) {
        (
            serde_json::json!({
                "_iID": 982601, "_iBuffID": 9826, "_iTime": 120000, "_iOffline": 1,
                "_iShowIcon": 1, "_iStackType": 1, "_iMaxStack": 3,
                "_kLogicData": [9826, 985301, 20, 40], "_kChangeAttri": [[101, 1]]
            }),
            serde_json::json!({
                "_iID": 985301, "_iBuffID": 9826, "_iTime": 120000, "_iOffline": 1,
                "_iShowIcon": 0, "_kChangeAttri": [[105, 0]]
            }),
        )
    }

    fn cooked_food_data(
        parent: serde_json::Value,
        child: serde_json::Value,
    ) -> (ro3_data::GameData, TestRoot) {
        let root = checkpoint_fixture_root();
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config/BuffConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                (parent["_iID"].to_string()): parent,
                (child["_iID"].to_string()): child
            }))
            .unwrap(),
        )
        .unwrap();
        (ro3_data::GameData::load(&root), TestRoot(root))
    }

    #[test]
    fn cooked_food_rows_validate_children_and_roll_inclusive_bounds() {
        use rand::rngs::mock::StepRng;

        for (visible, group, child_id, attribute, min, max) in [
            (982601, 9826, 985301, 105, 20, 40),
            (982701, 9827, 985401, 106, 20, 40),
            (982301, 9823, 985201, 103, 45, 90),
        ] {
            let (mut parent, mut child) = cooked_food_rows();
            parent["_iID"] = json!(visible);
            parent["_iBuffID"] = json!(group);
            parent["_kLogicData"] = json!([group, child_id, min, max]);
            child["_iID"] = json!(child_id);
            child["_iBuffID"] = json!(group);
            child["_kChangeAttri"] = json!([[attribute, 0]]);
            let (data, _cleanup) = cooked_food_data(parent, child);
            let row = data.row("BuffConfig", i64::from(visible)).unwrap();
            assert_eq!(
                cooked_food_attribute_with_rng(&data, row, &mut StepRng::new(0, 1)),
                Some((i64::from(attribute), min))
            );
            let range = (max - min + 1) as u64;
            let upper_endpoint = 0_u64.wrapping_sub(u64::MAX / range);
            assert_eq!(
                cooked_food_attribute_with_rng(&data, row, &mut StepRng::new(upper_endpoint, 0)),
                Some((i64::from(attribute), max))
            );
        }
    }

    #[test]
    fn cooked_food_malformed_rows_fail_closed() {
        use rand::rngs::mock::StepRng;

        for case in [
            "outside_group",
            "logic_not_array",
            "logic_short",
            "child_group",
            "child_missing",
            "min_zero",
            "min_fractional",
            "range_reversed",
            "range_overflow",
            "child_group_mismatch",
            "child_icon",
            "child_time",
            "child_offline",
            "changes_empty",
            "changes_extra",
            "change_extra_column",
            "stat_zero",
            "stat_fractional",
            "placeholder_nonzero",
            "placeholder_fractional",
        ] {
            let (mut parent, mut child) = cooked_food_rows();
            match case {
                "outside_group" => parent["_iBuffID"] = json!(9850),
                "logic_not_array" => parent["_kLogicData"] = json!({}),
                "logic_short" => parent["_kLogicData"] = json!([9826, 985301, 20]),
                "child_group" => parent["_kLogicData"][0] = json!(9827),
                "child_missing" => parent["_kLogicData"][1] = json!(999999),
                "min_zero" => parent["_kLogicData"][2] = json!(0),
                "min_fractional" => parent["_kLogicData"][2] = json!(20.5),
                "range_reversed" => parent["_kLogicData"] = json!([9826, 985301, 40, 20]),
                "range_overflow" => parent["_kLogicData"] = json!([9826, 985301, 20, i32::MAX]),
                "child_group_mismatch" => child["_iBuffID"] = json!(9827),
                "child_icon" => child["_iShowIcon"] = json!(1),
                "child_time" => child["_iTime"] = json!(120001),
                "child_offline" => child["_iOffline"] = json!(0),
                "changes_empty" => child["_kChangeAttri"] = json!([]),
                "changes_extra" => child["_kChangeAttri"] = json!([[105, 0], [106, 0]]),
                "change_extra_column" => child["_kChangeAttri"] = json!([[105, 0, 1]]),
                "stat_zero" => child["_kChangeAttri"] = json!([[0, 0]]),
                "stat_fractional" => child["_kChangeAttri"] = json!([[105.5, 0]]),
                "placeholder_nonzero" => child["_kChangeAttri"] = json!([[105, 1]]),
                "placeholder_fractional" => child["_kChangeAttri"] = json!([[105, 0.5]]),
                _ => unreachable!(),
            }
            let (data, _cleanup) = cooked_food_data(parent, child);
            let row = data.row("BuffConfig", 982601).unwrap();
            assert!(
                cooked_food_attribute_with_rng(&data, row, &mut StepRng::new(0, 1)).is_none(),
                "{case}"
            );
        }
    }

    #[test]
    fn cooked_food_roll_is_applied_once_and_kept_for_the_buff_lifetime() {
        let (parent, child) = cooked_food_rows();
        let (data, _cleanup) = cooked_food_data(parent, child);
        let placement = BuffPlacement {
            config_id: 982601,
            duration_ms: 0,
            source_id: 7,
            shield_per_pile: 0,
            periodic_source: None,
        };
        let mut buffs = Vec::new();
        let mut serial = 0;
        let first = add_buff(&mut buffs, &data, placement, &mut serial, 1_000)
            .added
            .unwrap();
        let (attribute, rolled) = first.cooked_food_attribute.unwrap();
        assert_eq!(attribute, 105);
        assert!((20..=40).contains(&rolled));
        assert_eq!(
            buff_attributes(&data, &buffs),
            vec![(101, 1.0), (105, rolled as f64)]
        );
        assert_eq!(
            buff_attributes(&data, &buffs),
            buff_attributes(&data, &buffs)
        );

        // A refresh keeps the existing roll, even while the normal row attributes pile.
        buffs[0].cooked_food_attribute = Some((105, 31));
        let refreshed = add_buff(&mut buffs, &data, placement, &mut serial, 2_000)
            .added
            .unwrap();
        assert_eq!(refreshed.guid, first.guid);
        assert_eq!(refreshed.pile, 2);
        assert_eq!(refreshed.cooked_food_attribute, Some((105, 31)));
        assert_eq!(
            buff_attributes(&data, &buffs),
            vec![(101, 2.0), (105, 31.0)]
        );

        // Expiry ends that lifetime; a later placement owns a new table-defined roll.
        let later = add_buff(&mut buffs, &data, placement, &mut serial, 200_000)
            .added
            .unwrap();
        let (attribute, rolled) = later.cooked_food_attribute.unwrap();
        assert_eq!(attribute, 105);
        assert!((20..=40).contains(&rolled));
    }

    #[test]
    fn buffs_stack_by_group_and_piles_scale_attributes() {
        let root = std::env::temp_dir().join(format!(
            "ro3-buffs-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config/BuffConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "9001": {
                    "_iID": 9001, "_iBuffID": 9001, "_iTime": 5000,
                    "_iStackType": 1, "_iMaxStack": 3, "_kChangeAttri": [[101, 10]]
                },
                "9002": {"_iID": 9002, "_iBuffID": 9002, "_kChangeAttri": [[102, 5]]},
                "9003": {"_iID": 9003, "_iBuffID": 9001, "_kChangeAttri": [[103, 1]]},
                "9004": {"_iID": 9004, "_iBuffID": 9004, "_iStackType": 1,
                         "_iMaxStack": 3, "_kBuffCategory": [30]},
                "9005": {"_iID": 9005, "_iBuffID": 14117, "_kBuffCategory": [30]}
            }))
            .unwrap(),
        )
        .unwrap();
        let data = ro3_data::GameData::load(&root);
        let mut buffs = Vec::new();
        let mut serial = 900_000;
        let first = add_buff(
            &mut buffs,
            &data,
            BuffPlacement {
                config_id: 9001,
                duration_ms: 0,
                source_id: 7,
                shield_per_pile: 0,
                periodic_source: None,
            },
            &mut serial,
            1_000,
        )
        .added
        .unwrap();
        // No explicit duration: `_iTime`; a new GUID.
        assert_eq!((first.duration_ms, first.expire_ms), (5_000, 6_000));
        assert_eq!(first.pile, 1);
        assert_eq!(first.guid, 900_001);
        // A refresh keeps the GUID and adds a pile up to `_iMaxStack`.
        let second = add_buff(
            &mut buffs,
            &data,
            BuffPlacement {
                config_id: 9001,
                duration_ms: 0,
                source_id: 7,
                shield_per_pile: 0,
                periodic_source: None,
            },
            &mut serial,
            2_000,
        )
        .added
        .unwrap();
        assert_eq!((second.guid, second.pile), (900_001, 2));
        assert_eq!(second.expire_ms, 7_000);
        add_buff(
            &mut buffs,
            &data,
            BuffPlacement {
                config_id: 9001,
                duration_ms: 0,
                source_id: 7,
                shield_per_pile: 0,
                periodic_source: None,
            },
            &mut serial,
            2_500,
        );
        let fourth = add_buff(
            &mut buffs,
            &data,
            BuffPlacement {
                config_id: 9001,
                duration_ms: 0,
                source_id: 7,
                shield_per_pile: 0,
                periodic_source: None,
            },
            &mut serial,
            2_600,
        )
        .added
        .unwrap();
        assert_eq!(fourth.pile, 3);
        assert_eq!(buff_attributes(&data, &buffs), vec![(101, 30.0)]);
        // A different config row in the same group replaces the buff and reports the old GUID.
        let replacement = add_buff(
            &mut buffs,
            &data,
            BuffPlacement {
                config_id: 9003,
                duration_ms: 0,
                source_id: 7,
                shield_per_pile: 0,
                periodic_source: None,
            },
            &mut serial,
            3_000,
        );
        assert_eq!(replacement.removed, vec![900_001]);
        let replacement = replacement.added.unwrap();
        assert_eq!(replacement.pile, 1);
        assert_eq!(replacement.guid, 900_002);
        // A zero-time row keeps the 60 s fallback.
        let plain = add_buff(
            &mut buffs,
            &data,
            BuffPlacement {
                config_id: 9002,
                duration_ms: 0,
                source_id: 7,
                shield_per_pile: 0,
                periodic_source: None,
            },
            &mut serial,
            3_000,
        )
        .added
        .unwrap();
        assert_eq!((plain.duration_ms, plain.expire_ms), (60_000, 63_000));
        let wire = wire_buff(&plain);
        assert_eq!(wire.expire_time, 63_000);
        assert_eq!(wire.duration, 60_000);
        assert_eq!(wire.pile_count, 1);
        assert!(wire.is_total_time);
        // A shield buff keeps its unspent shield, and each pile adds one shield up to the cap.
        let first_shield = add_buff(
            &mut buffs,
            &data,
            BuffPlacement {
                config_id: 9004,
                duration_ms: 0,
                source_id: 7,
                shield_per_pile: 200,
                periodic_source: None,
            },
            &mut serial,
            4_000,
        )
        .added
        .unwrap();
        assert_eq!(first_shield.shield, 200);
        let second_shield = add_buff(
            &mut buffs,
            &data,
            BuffPlacement {
                config_id: 9004,
                duration_ms: 0,
                source_id: 7,
                shield_per_pile: 200,
                periodic_source: None,
            },
            &mut serial,
            4_100,
        )
        .added
        .unwrap();
        assert_eq!((second_shield.pile, second_shield.shield), (2, 400));
        assert_eq!(live_shield(&buffs, 4_100), 400);
        assert!(!shield_physical_only(&data, 9004));
        assert!(shield_physical_only(&data, 9005));
    }

    #[test]
    fn shield_rules_scale_by_attribute_or_magic_attack() {
        let caster = StatSheet {
            data: HashMap::from([
                (attr::MAX_HP, 1000),
                (attr::MATK, 500),
                (attr::PER_SHIELD_BONUS, 1000),
            ]),
            base: HashMap::new(),
        };
        let recipient = StatSheet {
            data: HashMap::from([(attr::MAX_HP, 300)]),
            base: HashMap::new(),
        };
        // 20% of the caster's max HP, +10% shield efficiency.
        let share = serde_json::json!({
            "_iBuffID": 1411701, "_kBuffCategory": [30],
            "_kDamageFormulaExtra": ["T_AXadd0_etc"],
            "_kDamageParamExtra": [[0, 2000, 101, 3]]
        });
        assert!(shield_buff(&share));
        assert_eq!(shield_attribute_amount(&share, &caster, &recipient), 200);
        assert_eq!(shield_amount(&share, &caster, &recipient), 220);
        // Source 2 reads the recipient's attribute instead.
        let recipient_share = serde_json::json!({
            "_iBuffID": 1, "_kBuffCategory": [30],
            "_kDamageFormulaExtra": ["T_AXadd0_etc"],
            "_kDamageParamExtra": [[2, 10000, 101, 3]]
        });
        assert_eq!(
            shield_attribute_amount(&recipient_share, &caster, &recipient),
            300
        );
        // Without an attribute share, a magic row's `_kData1` is a MATK ratio in basis points.
        let magic = serde_json::json!({
            "_iBuffID": 14117, "_kBuffCategory": [30], "_iDmgType": 2, "_kData1": [4000]
        });
        assert_eq!(shield_amount(&magic, &caster, &recipient), 220);
        // A row without the shield tag carries nothing.
        let plain = serde_json::json!({"_iBuffID": 9, "_kData1": [4000]});
        assert!(!shield_buff(&plain));
        assert_eq!(shield_amount(&plain, &caster, &recipient), 0);
        assert_eq!(stacked_shield(0, 200, 1), 200);
        assert_eq!(stacked_shield(200, 200, 2), 400);
        assert_eq!(stacked_shield(400, 200, 2), 400);
    }

    #[test]
    fn drops_fill_stacks_and_the_bag_sync_lists_them() {
        let root = std::env::temp_dir().join(format!(
            "ro3-bag-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config/ItemConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "501": {"_iID": 501, "_iType": 9, "_iStackLimit": 5}
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            root.join("config/BackpackConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "1": {"_iID": 1, "_iTabCapacity": 60, "_iTabContent": [2, 3, 9]}
            }))
            .unwrap(),
        )
        .unwrap();
        let data = ro3_data::GameData::load(&root);
        let mut items = Vec::new();
        let mut currency = Vec::new();
        assert_eq!(
            grant_items(&data, &mut items, &mut currency, &[(501, 7)]),
            2
        );
        assert_eq!(items.len(), 2);
        assert_eq!((items[0].stack, items[1].stack), (5, 2));
        assert_eq!(items[0].pack, 1);
        assert_ne!(items[0].guid, items[1].guid);
        // A second grant tops the open stack up before opening a new one.
        assert_eq!(
            grant_items(&data, &mut items, &mut currency, &[(501, 3)]),
            1
        );
        assert_eq!(
            items.iter().map(|item| item.stack).collect::<Vec<_>>(),
            vec![5, 5]
        );
        let mut use_times = DbItemsInfo::default();
        use_times.use_times.insert(501, 2);
        let increment = items_increment_with_use_times(
            &data,
            &items,
            &[(7, 50)],
            &AutoDecomposeSetting::default(),
            &use_times,
            1,
        );
        let pack = match &increment
            .pack_info
            .get(&1)
            .and_then(|field| field.value.as_ref())
        {
            Some(db_items_info_increment::pack_info_field_increment::Value::All(pack)) => pack,
            _ => panic!("5009 carries no full pack 1"),
        };
        assert_eq!(pack.pack_capacity, 60);
        assert_eq!(pack.items.len(), 2);
        assert_eq!(
            pack.sorted_index.get(&items[0].guid).copied(),
            Some(items[0].sort)
        );
        let balance = match &increment
            .currency
            .get(&7)
            .and_then(|field| field.value.as_ref())
        {
            Some(db_items_info_increment::currency_field_increment::Value::All(amount)) => *amount,
            _ => panic!("5009 carries no currency 7"),
        };
        assert_eq!(balance, 50);
        let used = match &increment
            .use_times
            .get(&501)
            .and_then(|field| field.value.as_ref())
        {
            Some(db_items_info_increment::use_times_field_increment::Value::All(count)) => *count,
            _ => panic!("5009 carries no use count for 501"),
        };
        assert_eq!(used, 2);
        assert!(!increment.use_times.contains_key(&0));
    }

    #[test]
    fn area_shapes_take_circles_fans_and_the_fix_circle_offset() {
        let center = [0.0, 0.0, 0.0];
        // A 3 m circle: the 0.1 m slack lets a 3.1 m point in, 3.2 m does not.
        assert!(inside_area(center, 0.0, 8, &[300.0], [0.0, 0.0, 3.1]));
        assert!(!inside_area(center, 0.0, 8, &[300.0], [0.0, 0.0, 3.2]));
        // A 90° fan facing +z: ahead is in, the side line is out.
        assert!(inside_area(center, 0.0, 4, &[300.0, 90.0], [1.0, 0.0, 2.0]));
        assert!(!inside_area(
            center,
            0.0,
            4,
            &[300.0, 90.0],
            [2.0, 0.0, 0.0]
        ));
        // A FixCircle's _kRange[3] moves the centre forward.
        assert!(inside_area(
            center,
            0.0,
            2,
            &[200.0, 0.0, 0.0, 100.0],
            [0.0, 0.0, 2.9]
        ));
        assert!(!inside_area(
            center,
            0.0,
            2,
            &[200.0, 0.0, 0.0, 100.0],
            [0.0, 0.0, -1.2]
        ));
        // Facing 90° is +x.
        let (forward, side) = facing_offset(1.0, 0.0, 90.0);
        assert!((forward - 1.0).abs() < 1e-5 && side.abs() < 1e-5);
    }

    #[test]
    fn chant_reads_cast_speed_and_its_parameters() {
        let root = std::env::temp_dir().join(format!(
            "ro3-chant-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config/PublicParamConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "VariableChantPerParamA": 1,
                "VariableChantPerParamB": 400,
                "VariableChantPerParamC": 1,
                "FinalAtkSpdThdAndCastSpdThd": [500, 400]
            }))
            .unwrap(),
        )
        .unwrap();
        let data = ro3_data::GameData::load(&root);
        let row = serde_json::json!({"_iChantVar": 1000, "_iChantFix": 500});
        let sheet = |speed: i64| StatSheet {
            data: HashMap::from([(attr::CAST_SPEED, speed)]),
            base: HashMap::new(),
        };
        // No cast speed: the full 1000 + 500.
        assert_eq!(chant_ms(&data, &row, &sheet(0)), 1500);
        // 400 cast speed halves the variable part.
        assert_eq!(chant_ms(&data, &row, &sheet(400)), 1000);
        // Past the cap the speed stops helping.
        assert_eq!(chant_ms(&data, &row, &sheet(1000)), 1000);
    }

    #[test]
    fn a_heal_is_clamped_to_the_missing_hp() {
        // MATK 100 × 30% + 20 = 50.
        assert_eq!(heal_amount(100, 3000.0, 20.0, 1.0, 80), 50);
        // A full target takes nothing, and the formula's level bonus scales the part.
        assert_eq!(heal_amount(100, 3000.0, 20.0, 1.0, 0), 0);
        assert_eq!(heal_amount(100, 3000.0, 20.0, 1.1, 80), 53);
    }

    #[test]
    fn hatred_turns_at_the_configured_margin() {
        // 3000 bp means the challenger needs strictly more than 130% of the target.
        assert!(!exceeds_hatred(130, 100, 3000));
        assert!(exceeds_hatred(131, 100, 3000));
        assert!(exceeds_hatred(1, 0, 3000));
        assert!(!exceeds_hatred(0, 1, 3000));
    }

    #[test]
    fn threat_declines_on_its_period() {
        let mut entry = Threat {
            value: 1000,
            last_hit_ms: 0,
            declined_at_ms: 0,
        };
        // One 2 s step of 10%: 900.
        decline_threat(&mut entry, 2000, 1000, 1, 2000);
        assert_eq!(entry.value, 900);
        assert_eq!(entry.declined_at_ms, 2000);
        // Three more steps (now 8 s): 900 -> 810 -> 729 -> 657 (the share is floored).
        decline_threat(&mut entry, 2000, 1000, 1, 8000);
        assert_eq!(entry.value, 657);
        assert_eq!(entry.declined_at_ms, 8000);
        // A partial period does nothing.
        decline_threat(&mut entry, 2000, 1000, 1, 9000);
        assert_eq!(entry.value, 657);
    }

    #[test]
    fn threat_declines_by_the_floor_at_least() {
        let mut entry = Threat {
            value: 1000,
            last_hit_ms: 0,
            declined_at_ms: 0,
        };
        decline_threat(&mut entry, 1000, 0, 7, 1000);
        assert_eq!(entry.value, 993);
        // The entry never goes below zero.
        decline_threat(&mut entry, 1000, 10_000, 50, 100_000);
        assert_eq!(entry.value, 0);
    }

    #[test]
    fn stray_threat_entries_leave_the_table() {
        let mut unit = test_monster();
        let now = 20_000;
        unit.threat.insert(
            1,
            Threat {
                value: 100,
                last_hit_ms: now,
                declined_at_ms: now,
            },
        );
        unit.threat.insert(
            2,
            Threat {
                value: 100,
                last_hit_ms: now,
                declined_at_ms: now,
            },
        );
        unit.threat.insert(
            3,
            Threat {
                value: 100,
                last_hit_ms: 0,
                declined_at_ms: now,
            },
        );
        let players = HashMap::from([
            (
                1,
                PlayerView {
                    scene: unit.scene,
                    instance_id: 0,
                    pos: [200.0, 0.0, 215.0],
                    loading: false,
                    dead: false,
                },
            ),
            (
                2,
                PlayerView {
                    scene: unit.scene,
                    instance_id: 0,
                    pos: [400.0, 0.0, 210.0],
                    loading: false,
                    dead: false,
                },
            ),
            (
                3,
                PlayerView {
                    scene: unit.scene,
                    instance_id: 0,
                    pos: [201.0, 0.0, 210.0],
                    loading: false,
                    dead: false,
                },
            ),
        ]);
        update_hatred(&mut unit, &players, now);
        // 1 is near and fresh, 2 is beyond HateClearDistance, 3 has been stale for 10 s.
        assert_eq!(unit.threat.keys().copied().collect::<Vec<_>>(), vec![1]);

        // The current target stays even when it is far or stale.
        unit.threat.clear();
        unit.target = Some(2);
        unit.threat.insert(
            2,
            Threat {
                value: 100,
                last_hit_ms: 0,
                declined_at_ms: now,
            },
        );
        update_hatred(&mut unit, &players, now);
        assert_eq!(unit.threat.len(), 1);
        assert!(unit.threat.contains_key(&2));
    }

    #[test]
    fn a_lost_target_selects_the_best_remaining_hated_player() {
        let mut unit = test_monster();
        unit.target = Some(1);
        let mut players = players_at(1, unit.scene, unit.pos);
        players.get_mut(&1).unwrap().dead = true;
        players.insert(
            2,
            PlayerView {
                scene: unit.scene,
                instance_id: unit.instance_id,
                pos: [unit.pos[0] + 2.0, unit.pos[1], unit.pos[2]],
                loading: false,
                dead: false,
            },
        );
        players.insert(
            3,
            PlayerView {
                scene: unit.scene,
                instance_id: unit.instance_id,
                pos: [unit.pos[0] + 1.0, unit.pos[1], unit.pos[2]],
                loading: false,
                dead: false,
            },
        );
        players.get_mut(&3).unwrap().loading = true;
        for (role, value) in [(1, 100), (2, 50), (3, 200)] {
            unit.threat.insert(
                role,
                Threat {
                    value,
                    last_hit_ms: 100,
                    declined_at_ms: 100,
                },
            );
        }
        assert_eq!(next_hated(&mut unit, &players, 1), Some(2));
        assert!(!unit.threat.contains_key(&1));
        assert!(!unit.threat.contains_key(&3));

        unit.threat.clear();
        unit.threat.insert(
            2,
            Threat {
                value: 50,
                last_hit_ms: 100,
                declined_at_ms: 100,
            },
        );
        unit.threat.insert(
            3,
            Threat {
                value: 50,
                last_hit_ms: 100,
                declined_at_ms: 100,
            },
        );
        players.get_mut(&3).unwrap().loading = false;
        assert_eq!(
            next_hated(&mut unit, &players, 1),
            Some(3),
            "nearest breaks a tie"
        );
    }

    #[test]
    fn a_monster_switches_target_instead_of_returning_while_others_hate_it() {
        let mut unit = test_monster();
        unit.target = Some(1);
        unit.next_roam_ms = u64::MAX;
        let mut players = players_at(1, unit.scene, unit.pos);
        players.get_mut(&1).unwrap().dead = true;
        players.insert(
            2,
            PlayerView {
                scene: unit.scene,
                instance_id: unit.instance_id,
                pos: [unit.pos[0] + 1.0, unit.pos[1], unit.pos[2]],
                loading: false,
                dead: false,
            },
        );
        for role in [1, 2] {
            unit.threat.insert(
                role,
                Threat {
                    value: 10,
                    last_hit_ms: 50,
                    declined_at_ms: 50,
                },
            );
        }
        tick_monster(&mut unit, &[1, 2], &players, None, 50);
        assert_eq!(unit.target, Some(2));
        assert!(!unit.returning);
    }

    #[tokio::test]
    async fn healing_adds_hatred_only_on_monsters_fighting_the_healed_player() {
        let (mut state, _) = hymn_state().await;
        let healer = state.sessions[&1].role.as_ref().unwrap().row.id;
        let mut unit = test_monster();
        unit.uid = 9001;
        unit.scene = 10111;
        unit.instance_id = 0;
        unit.target = Some(2);
        unit.hatred.heal_bp = 5000;
        unit.threat.insert(
            2,
            Threat {
                value: 100,
                last_hit_ms: 1,
                declined_at_ms: 1,
            },
        );
        state.monsters.insert(unit.uid, unit);
        let mut other = test_monster();
        other.uid = 9002;
        other.scene = 20222;
        other.threat.insert(
            2,
            Threat {
                value: 100,
                last_hit_ms: 1,
                declined_at_ms: 1,
            },
        );
        state.monsters.insert(other.uid, other);

        state.add_heal_hatred(healer, 2, 0, 100);
        assert!(!state.monsters[&9001].threat.contains_key(&healer));
        state.add_heal_hatred(healer, 2, 100, 100);
        assert_eq!(state.monsters[&9001].threat[&healer].value, 50);
        assert_eq!(state.monsters[&9001].target, Some(2));
        assert!(!state.monsters[&9002].threat.contains_key(&healer));
        state.add_heal_hatred(healer, 2, 1000, 200);
        assert_eq!(state.monsters[&9001].target, Some(healer));

        state
            .sessions
            .get_mut(&3)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .dead = true;
        state.add_heal_hatred(3, 2, 1000, 300);
        assert!(!state.monsters[&9001].threat.contains_key(&3));
    }

    #[test]
    fn player_movement_broadcast_multiplies_base_speed_and_rate() {
        let walk = WalkReq {
            dir: 90.0,
            face: 45.0,
            speed_rate: 0.5,
            ..Default::default()
        };
        let moving = movement_change(7, [0.0; 3], [1.0, 0.0, 0.0], &walk, 700);
        let info = moving.movement_info.unwrap();
        assert_eq!(info.move_type, MovementType::MoveTypeWalk as i32);
        assert_eq!(info.movement_walk.unwrap().speed, 3.5);
        let stopped = movement_change(
            7,
            [0.0; 3],
            [1.0, 0.0, 0.0],
            &WalkReq {
                b_stop: true,
                ..walk
            },
            700,
        );
        assert_eq!(
            stopped.movement_info.unwrap().move_type,
            MovementType::MoveTypeNone as i32
        );
        let teleported = movement_change(7, [0.0; 3], [11.0, 0.0, 0.0], &walk, 700);
        assert_eq!(
            teleported.trans_type,
            MovementTransitionType::MoveTransForceTeleport as i32
        );
        assert_eq!(
            teleported.movement_info.unwrap().move_type,
            MovementType::MoveTypeNone as i32
        );
    }

    #[test]
    fn a_walk_segment_reports_its_direction_and_duration() {
        let mut unit = test_monster();
        // 5 m at 1.4 m/s = 3571 ms.
        let message = walk_to(&mut unit, None, [203.0, 0.0, 214.0], 1.0, 1000).expect("a walk");
        assert_eq!(message.uid, unit.uid);
        let info = message.movement_info.unwrap();
        assert_eq!(info.move_type, MovementType::MoveTypeWalk as i32);
        assert_eq!(info.move_duration, 3571);
        assert_eq!(info.pos.unwrap().x, 200.0);
        let walk = info.movement_walk.unwrap();
        assert_eq!(walk.speed, 1.4);
        assert!((walk.dir - 36.8699).abs() < 0.01);
        let segment = unit.moving.expect("the segment is in progress");
        assert_eq!((segment.start_ms, segment.end_ms), (1000, 4571));
        // A client that meets it mid-walk continues the segment from the entity base.
        let entity = monster_entity(&unit, 2000);
        let movement = entity.movement_info.unwrap();
        assert_eq!(movement.move_type, MovementType::MoveTypeWalk as i32);
        assert_eq!(movement.move_duration, 2571);
    }

    #[test]
    fn roam_stays_within_the_roam_distance_of_home() {
        let mut unit = test_monster();
        let mut started = None;
        for attempt in 0..100 {
            if let Some(message) = roam(&mut unit, None, 1000 + attempt) {
                started = Some(message);
                break;
            }
        }
        let message = started.expect("a roam within 100 tries");
        assert_eq!(
            message.movement_info.unwrap().move_type,
            MovementType::MoveTypeWalk as i32
        );
        let to = unit.moving.unwrap().to;
        let dx = to[0] - unit.home[0];
        let dz = to[2] - unit.home[2];
        assert!((dx * dx + dz * dz).sqrt() <= unit.template.roam_distance + 0.001);
    }

    #[test]
    fn a_monster_walk_follows_the_nav_grid() {
        let nav = walk::test_nav(&[(2, 2)]);
        let mut unit = test_monster();
        unit.pos = [1.5, 0.0, 2.5];
        // The blocked cell stands between the monster and the point.
        assert!(walk_to(&mut unit, Some(&nav), [3.5, 0.0, 2.5], 1.0, 1000).is_none());
        let message = walk_to(&mut unit, Some(&nav), [1.5, 0.0, 3.5], 1.0, 2000)
            .expect("a walk along a free cell");
        let info = message.movement_info.unwrap();
        assert_eq!(info.pos.unwrap().z, 2.5);
        // The end height is the walkable layer's, not the point's y hint.
        assert_eq!(info.movement_walk.unwrap().end_height, 0.0);
        assert_eq!(unit.moving.unwrap().to, [1.5, 0.0, 3.5]);
    }

    fn players_at(id: i64, scene: i64, pos: [f32; 3]) -> HashMap<i64, PlayerView> {
        HashMap::from([(
            id,
            PlayerView {
                scene,
                instance_id: 0,
                pos,
                loading: false,
                dead: false,
            },
        )])
    }

    /// The movement an action carries, for tests whose subject is not a swing.
    fn movement_of(action: &MonsterAction) -> &MovementChangeNtf {
        match action {
            MonsterAction::Movement(message) => message.as_ref(),
            MonsterAction::Swing(_) => panic!("expected a movement, got a swing"),
        }
    }

    #[test]
    fn an_aggressive_monster_engages_on_its_look_tick_only() {
        let mut unit = test_monster();
        unit.next_roam_ms = u64::MAX;
        let players = players_at(7, unit.scene, [202.0, 0.0, 210.0]);
        let viewers = [7];
        // uid ends in 7: its looks fall on the ticks where now/50 + 7 divides by four.
        assert!(!looks_around(0, unit.uid));
        assert!(looks_around(50, unit.uid));
        tick_monster(&mut unit, &viewers, &players, None, 50);
        assert_eq!(unit.target, None, "a calm monster ignores the player");
        unit.template.aggressive = true;
        assert!(tick_monster(&mut unit, &viewers, &players, None, 0).is_empty());
        assert_eq!(unit.target, None, "not its look tick yet");
        assert!(tick_monster(&mut unit, &viewers, &players, None, 50).is_empty());
        assert_eq!(unit.target, Some(7));
        assert_eq!(unit.next_swing_ms, 350);
    }

    #[test]
    fn a_chase_leg_approaches_then_stops_in_reach() {
        let mut unit = test_monster();
        unit.target = Some(7);
        unit.next_swing_ms = 1000;
        let players = players_at(7, unit.scene, [204.0, 0.0, 210.0]);
        // 4 m away, so a 2.4 m leg ends short of the target.
        let out = tick_monster(&mut unit, &[7], &players, None, 1500);
        assert_eq!(out.len(), 1);
        assert_eq!(
            movement_of(&out[0])
                .movement_info
                .as_ref()
                .unwrap()
                .move_type,
            MovementType::MoveTypeWalk as i32
        );
        let segment = unit.moving.expect("the chase leg");
        assert_eq!(segment.to, [202.4, 0.0, 210.0]);
        // In reach: it faces the target and swings, moving its swing clock on.
        unit.moving = None;
        unit.pos = [202.0, 0.0, 210.0];
        let out = tick_monster(&mut unit, &[7], &players, None, 4000);
        assert_eq!(out.len(), 1);
        let MonsterAction::Swing(swing) = &out[0] else {
            panic!("a swing in reach");
        };
        assert_eq!(swing.target, 7);
        assert_eq!(swing.skill, 600101);
        assert_eq!(swing.hit_point_ms, 350);
        assert_eq!(unit.face, 90.0);
        assert_eq!(unit.next_swing_ms, 5500);
        // The interval has not passed: no second swing yet.
        assert!(tick_monster(&mut unit, &[7], &players, None, 5000).is_empty());
    }

    #[test]
    fn a_chase_walks_round_a_wall() {
        let nav = walk::test_nav(&[(2, 2)]);
        let mut unit = test_monster();
        unit.pos = [1.5, 0.0, 2.5];
        unit.home = [1.5, 0.0, 2.5];
        unit.target = Some(7);
        let players = players_at(7, unit.scene, [5.5, 0.0, 2.5]);
        let out = tick_monster(&mut unit, &[7], &players, Some(&nav), 1000);
        assert_eq!(out.len(), 1);
        assert_eq!(
            movement_of(&out[0])
                .movement_info
                .as_ref()
                .unwrap()
                .move_type,
            MovementType::MoveTypeWalk as i32
        );
        assert!(
            unit.detour.active,
            "the straight leg crosses the blocked cell"
        );
        assert_eq!(unit.detour.goal, [5.5, 2.5]);
        assert!(unit.moving.is_some());
        assert_eq!(unit.next_path_ms, 2000);
    }

    #[test]
    fn a_wall_between_a_monster_and_its_target_holds_the_swing() {
        let nav = walk::test_nav(&[(2, 2)]);
        let mut unit = test_monster();
        unit.pos = [1.5, 0.0, 2.5];
        unit.home = [1.5, 0.0, 2.5];
        unit.target = Some(7);
        let players = players_at(7, unit.scene, [3.5, 0.0, 2.5]);
        // 2 m away is within the 2.5 m reach, but the blocked cell sits on the line: it
        // walks instead of swinging.
        let out = tick_monster(&mut unit, &[7], &players, Some(&nav), 1000);
        assert_eq!(unit.next_swing_ms, 0);
        assert_eq!(out.len(), 1);
        assert!(unit.moving.is_some());
    }

    #[test]
    fn the_leash_gives_up_the_fight_and_walks_home_at_twice_the_speed() {
        let mut unit = test_monster();
        unit.pos = [12.0, 0.0, 10.0];
        unit.home = [10.0, 0.0, 10.0];
        unit.target = Some(7);
        let players = players_at(7, unit.scene, [10.0, 0.0, 40.0]);
        // 30 m from home, past the leash (18 m) and the 2.5 m reach slack.
        let out = tick_monster(&mut unit, &[7], &players, None, 5000);
        assert_eq!(out.len(), 1);
        assert_eq!(unit.target, None);
        assert!(unit.returning);
        let segment = unit.moving.expect("a walk home");
        assert_eq!(segment.to, [10.0, 0.0, 10.0]);
        assert!((segment.speed - 2.8).abs() < 1e-6);
        // 2 m at 2.8 m/s ends 714 ms later: the stop ends the return.
        let out = tick_monster(&mut unit, &[], &HashMap::new(), None, 5714);
        assert_eq!(out.len(), 1);
        assert_eq!(
            movement_of(&out[0])
                .movement_info
                .as_ref()
                .unwrap()
                .move_type,
            MovementType::MoveTypeNone as i32
        );
        assert!(!unit.returning);
        assert!(unit.moving.is_none());
    }

    #[test]
    fn a_returning_monster_does_not_engage() {
        let mut unit = test_monster();
        unit.template.aggressive = true;
        unit.returning = true;
        unit.pos = [205.0, 0.0, 210.0];
        unit.home = [200.0, 0.0, 210.0];
        unit.moving = Some(WalkSegment {
            from: [205.0, 0.0, 210.0],
            to: [200.0, 0.0, 210.0],
            start_ms: 0,
            end_ms: 100_000,
            speed: 1.4,
        });
        let players = players_at(7, unit.scene, [205.0, 0.0, 210.0]);
        assert!(tick_monster(&mut unit, &[7], &players, None, 50).is_empty());
        assert_eq!(unit.target, None);
        assert!(unit.returning);
    }

    #[test]
    fn a_monster_that_cannot_walk_gets_no_reach_slack_on_its_leash() {
        let mut unit = test_monster();
        unit.home = [0.0, 0.0, 0.0];
        assert!(!out_of_leash(&unit, [0.0, 0.0, 20.0])); // 20 <= 18 + 2.5
        assert!(out_of_leash(&unit, [0.0, 0.0, 20.6]));
        unit.combat.speed_cm = 0;
        assert!(out_of_leash(&unit, [0.0, 0.0, 19.0]));
        assert!(!out_of_leash(&unit, [0.0, 0.0, 17.5]));
    }

    #[test]
    fn a_dead_player_is_neither_engaged_nor_kept_as_a_target() {
        let mut unit = test_monster();
        unit.template.aggressive = true;
        unit.next_roam_ms = u64::MAX;
        unit.pos = [202.0, 0.0, 210.0];
        let mut players = players_at(7, unit.scene, [202.0, 0.0, 210.0]);
        players.get_mut(&7).unwrap().dead = true;
        tick_monster(&mut unit, &[7], &players, None, 50);
        assert_eq!(unit.target, None, "a corpse is not a target");
        // A fight whose target dies ends and walks home.
        unit.target = Some(7);
        tick_monster(&mut unit, &[7], &players, None, 100);
        assert_eq!(unit.target, None);
        assert!(unit.returning);
    }

    #[test]
    fn damage_formula_uses_penetration_attributes_and_crit_damage() {
        let attacker = AttackerStats {
            atk: 100,
            cri: 10_000,
            level: 10,
            attributes: HashMap::from([(209, 10_000)]),
            ..Default::default()
        };
        let defender = DefenderStats {
            def: 100,
            ..Default::default()
        };
        let skill = HitSkill {
            crit_rate: 1.0,
            ..test_skill()
        };
        let rolls = HitRolls {
            hit: 0.0,
            damage_float: 0.5,
            crit: 0.0,
        };
        let (base, result) = strike_damage(&attacker, skill, &defender, rolls, 0.0);
        assert_eq!(result, DamageHitResult::Critical);
        assert_eq!(base, 167); // round(100 * 200/300 * 2.5)

        let penetrating = AttackerStats {
            attributes: HashMap::from([(209, 10_000), (217, 100)]),
            ..attacker
        };
        let (penetrated, _) = strike_damage(&penetrating, skill, &defender, rolls, 0.0);
        assert_eq!(penetrated, 250);
    }

    #[test]
    fn damage_formula_extra_scales_only_the_ratio() {
        let row = serde_json::json!({
            "_iID": 1160201,
            "_iDmgType": 1,
            "_kDamageParam1": [10000],
            "_kDamageParam2": [20],
            "_kDamageFormulaExtra": ["AXaddBplus1"],
            "_kDamageParamExtra": [[1, 115, 10000]],
        });
        let skill = HitSkill::from_row(&row, 1, 0, &HashMap::from([(115, 5000)]));
        assert_eq!(skill.formula_factor, 1.5);
        let attacker = AttackerStats {
            atk: 100,
            level: 10,
            ..Default::default()
        };
        let (damage, _) = strike_damage(
            &attacker,
            skill,
            &DefenderStats::default(),
            fixed_rolls(),
            0.0,
        );
        assert_eq!(damage, 170);
    }

    #[test]
    fn healing_multiplies_done_and_received_modifiers() {
        assert_eq!(modified_healing_amount(1_000, 2_000, -5_000), 600);
        assert_eq!(modified_healing_amount(1_000, -20_000, 0), 0);
    }

    /// A hit skill with fixed fields, for the damage tests.
    fn test_skill() -> HitSkill {
        HitSkill {
            magic: false,
            ratio: 10_000.0,
            flat: 0.0,
            never_miss: true,
            crit_rate: 0.0,
            element: 1,
            formula_factor: 1.0,
            skill_hit: true,
            ranged: false,
            skill_id: 0,
        }
    }

    #[test]
    fn conditional_damage_uses_each_targets_branch() {
        let mut target = test_monster().template;
        target.race = 1;
        target.element = 1;
        let row = serde_json::json!({
            "_kScriptLogic": "Soul_Strike",
            "_kDamageParam1": [10000, 15000],
            "_kDamageParam2": [20, 30],
            "_iDmgType": 1,
            "_iEleType": 1,
        });
        assert_eq!(damage_branch(&row, Some(&target), false, false), 0);
        target.race = 5;
        assert_eq!(damage_branch(&row, Some(&target), false, false), 1);
        target.race = 1;
        target.element = 10;
        assert_eq!(damage_branch(&row, Some(&target), false, false), 1);
        assert_eq!(damage_branch(&row, None, false, false), 0);
        let skill = HitSkill::from_row(&row, 1, 1, &HashMap::new());
        assert_eq!((skill.ratio, skill.flat), (15000.0, 30.0));

        let magnus = serde_json::json!({
            "_kScriptLogic": "Magnus_Exorcismus",
            "_kDamageParam1": [10000, 20000],
        });
        for (race, element, expected) in [(3, 1, 1), (5, 1, 1), (1, 8, 1), (1, 10, 1), (1, 1, 0)] {
            target.race = race;
            target.element = element;
            assert_eq!(
                damage_branch(&magnus, Some(&target), false, false),
                expected
            );
        }
        let holy = serde_json::json!({
            "_kScriptLogic": "HolyCross",
            "_kDamageParam1": [10000, 20000],
            "_kDamageParam2": [20],
        });
        assert_eq!(damage_branch(&holy, None, true, false), 1);
        assert_eq!(HitSkill::from_row(&holy, 1, 1, &HashMap::new()).flat, 0.0);
        let ambush = serde_json::json!({
            "_kScriptLogic": "Ambush",
            "_kDamageParam1": [10000, 20000],
        });
        assert_eq!(damage_branch(&ambush, None, false, true), 1);
        assert_eq!(damage_branch(&ambush, None, false, false), 0);
        let short = serde_json::json!({
            "_kScriptLogic": "ShieldPress",
            "_kDamageParam1": [10000],
        });
        assert_eq!(damage_branch(&short, Some(&target), false, false), 0);
    }

    /// The hit roll passes, the damage float is exactly 1.0 and the crit roll misses.
    fn fixed_rolls() -> HitRolls {
        HitRolls {
            hit: 0.0,
            damage_float: 0.5,
            crit: 0.99,
        }
    }

    #[test]
    fn a_swing_without_a_skill_row_deals_the_monsters_attack() {
        let unit = test_monster();
        let (damage, result) = monster_hit_damage(
            &unit.template,
            None,
            &DefenderStats::default(),
            fixed_rolls(),
            10_000.0,
        );
        // The roll-free fallback ignores defense and the element correction.
        assert_eq!((damage, result), (20, DamageHitResult::Normal));
    }

    #[test]
    fn a_hit_rolls_against_flee_unless_the_skill_never_misses() {
        let template = test_monster().template; // hit 12
        let defender = DefenderStats {
            flee: 5_000,
            attributes: Default::default(),
            race: 0,
            element: 0,
            size: 0,
            kind: Default::default(),
            ..Default::default()
        };
        // 1 - 5000/5600 + 12/612 * 0.5 ≈ 0.117, clamped to 0.3: 0.5 misses, 0.1 hits.
        let skill = HitSkill {
            never_miss: false,
            ..test_skill()
        };
        let (miss, result) = monster_hit_damage(
            &template,
            Some(skill),
            &defender,
            HitRolls {
                hit: 0.5,
                ..fixed_rolls()
            },
            0.0,
        );
        assert_eq!((miss, result), (0, DamageHitResult::Miss));
        let (hit, _) = monster_hit_damage(
            &template,
            Some(skill),
            &defender,
            HitRolls {
                hit: 0.1,
                ..fixed_rolls()
            },
            0.0,
        );
        assert_eq!(hit, 20);
        // _iSkillHit 10000 never misses: the hit roll is not read.
        let never = HitSkill {
            never_miss: true,
            ..skill
        };
        let (hit, _) = monster_hit_damage(
            &template,
            Some(never),
            &defender,
            HitRolls {
                hit: 0.99,
                ..fixed_rolls()
            },
            0.0,
        );
        assert_eq!(hit, 20);
    }

    #[test]
    fn defense_shrinks_a_hit_by_twenty_levels_per_atk_level() {
        // Level 5, atk 20, matk 5.
        let template = test_monster().template;
        // Physical: 20 * 100/(100 + 100) = 10.
        let defender = DefenderStats {
            def: 100,
            attributes: Default::default(),
            race: 0,
            element: 0,
            size: 0,
            kind: Default::default(),
            ..Default::default()
        };
        assert_eq!(
            monster_hit_damage(&template, Some(test_skill()), &defender, fixed_rolls(), 0.0).0,
            10
        );
        // Magic reads MATK and MDEF: 5 * 100/(100 + 100) = 2.5 -> 3.
        let magic = HitSkill {
            magic: true,
            ..test_skill()
        };
        let defender = DefenderStats {
            def: 100,
            mdef: 100,
            attributes: Default::default(),
            race: 0,
            element: 0,
            size: 0,
            kind: Default::default(),
            ..Default::default()
        };
        assert_eq!(
            monster_hit_damage(&template, Some(magic), &defender, fixed_rolls(), 0.0).0,
            3
        );
    }

    #[test]
    fn the_element_table_scales_the_hit() {
        let template = test_monster().template; // atk 20
        let defender = DefenderStats::default();
        // +50% on the hit.
        assert_eq!(
            monster_hit_damage(
                &template,
                Some(test_skill()),
                &defender,
                fixed_rolls(),
                5_000.0
            )
            .0,
            30
        );
        // The correction is clamped to [0.1, 10]: -20000 leaves a tenth.
        assert_eq!(
            monster_hit_damage(
                &template,
                Some(test_skill()),
                &defender,
                fixed_rolls(),
                -20_000.0
            )
            .0,
            2
        );
    }

    #[test]
    fn a_crit_roll_multiplies_the_hit() {
        let mut template = test_monster().template;
        template.cri = 10_000; // 100% before the skill's _iSkillCri
        let skill = HitSkill {
            crit_rate: 1.0,
            ..test_skill()
        };
        let (damage, result) = monster_hit_damage(
            &template,
            Some(skill),
            &DefenderStats::default(),
            HitRolls {
                crit: 0.5,
                ..fixed_rolls()
            },
            0.0,
        );
        assert_eq!((damage, result), (30, DamageHitResult::Critical));
        // Crit resistance takes the rate down to zero.
        let defender = DefenderStats {
            res_cri: 10_000,
            attributes: Default::default(),
            race: 0,
            element: 0,
            size: 0,
            kind: Default::default(),
            ..Default::default()
        };
        let (damage, result) = monster_hit_damage(
            &template,
            Some(skill),
            &defender,
            HitRolls {
                crit: 0.5,
                ..fixed_rolls()
            },
            0.0,
        );
        assert_eq!((damage, result), (20, DamageHitResult::Normal));
    }

    #[test]
    fn a_player_hit_reads_the_players_attack_and_the_monsters_defense() {
        // A level-10 Novice: ATK 60 against DEF 100 → 60 * 200/(200+100) = 40.
        let attacker = AttackerStats {
            atk: 60,
            matk: 0,
            hit: 30,
            cri: 0,
            level: 10,
            attributes: Default::default(),
            race: 0,
            element: 0,
            size: 0,
            kind: Default::default(),
        };
        let defender = DefenderStats {
            def: 100,
            attributes: Default::default(),
            race: 0,
            element: 0,
            size: 0,
            kind: Default::default(),
            ..Default::default()
        };
        let (damage, result) =
            strike_damage(&attacker, test_skill(), &defender, fixed_rolls(), 0.0);
        assert_eq!((damage, result), (40, DamageHitResult::Normal));
        // A magic skill reads the player's MATK and the monster's MDEF (0 here).
        let magic = HitSkill {
            magic: true,
            ..test_skill()
        };
        let attacker = AttackerStats {
            matk: 60,
            attributes: Default::default(),
            race: 0,
            element: 0,
            size: 0,
            kind: Default::default(),
            ..attacker
        };
        assert_eq!(
            strike_damage(&attacker, magic, &defender, fixed_rolls(), 0.0).0,
            60
        );
    }

    #[test]
    fn impact_offset_maps_the_attack_point_onto_the_action() {
        // No show template: the default 0.2 of the action.
        assert_eq!(impact_offset(None, 1000), 200);
        // A show without m_kState: the point is a fraction of the whole action.
        let show = serde_json::json!({"700001": {"m_kAtkPoints": [0.35]}});
        assert_eq!(impact_offset(show.get("700001"), 1000), 350);
        // m_kState.Time [start, chant end, action end] rescales the point between them.
        let show = serde_json::json!({"700001": {"m_kAtkPoints": [0.3],
                                                 "m_kState": {"Time": [0, 0.1, 0.5]}}});
        assert_eq!(impact_offset(show.get("700001"), 1000), 500);
        // A point inside the chant settles at 0: a normal attack has no chant time.
        let show = serde_json::json!({"700001": {"m_kAtkPoints": [0.05],
                                                 "m_kState": {"Time": [0, 0.1, 0.5]}}});
        assert_eq!(impact_offset(show.get("700001"), 1000), 0);
        // A point past the action end lands when the action ends.
        let show = serde_json::json!({"700001": {"m_kAtkPoints": [0.9],
                                                 "m_kState": {"Time": [0, 0.1, 0.5]}}});
        assert_eq!(impact_offset(show.get("700001"), 1000), 1000);
    }

    #[test]
    fn a_players_action_time_scales_with_aspd() {
        let row = serde_json::json!({"_iActionTime": 800, "_iActionTimeInfluence": 100});
        let aspd = |value: i64| {
            vec![AoIProperty {
                idx: i64::from(attr::BASE_ASPD),
                data: value,
                base_data: value,
            }]
        };
        // ASPD 115 (1.15x) shortens an 800 ms action to 800/1.15 ≈ 696 ms.
        assert_eq!(player_skill_ms(&row, &aspd(115)), 696);
        // ASPD 100 leaves the action time.
        assert_eq!(player_skill_ms(&row, &aspd(100)), 800);
        // Without _iActionTimeInfluence, ASPD changes nothing.
        let row = serde_json::json!({"_iActionTime": 500});
        assert_eq!(player_skill_ms(&row, &aspd(150)), 500);
    }

    #[test]
    fn skill_costs_follow_the_cost_tuples() {
        let props = |pairs: &[(i32, i64)]| {
            pairs
                .iter()
                .map(|&(idx, data)| AoIProperty {
                    idx: i64::from(idx),
                    data,
                    base_data: data,
                })
                .collect::<Vec<_>>()
        };
        let properties = props(&[
            (attr::MAX_HP, 1000),
            (attr::HP, 900),
            (attr::MAX_SP, 200),
            (attr::SP, 150),
            (attr::STR, 10),
        ]);
        // [1, SP, percent of max, flat]: 10% of 200 plus 5.
        let row = serde_json::json!({"_kCost": [[1, 2001, 1000, 5]]});
        let cost = skill_cost(&row, &properties).unwrap();
        assert_eq!((cost.hp, cost.sp), (0, 25));
        // [7, HP, basis attribute, per 10000]: 20% of STR (10) is 2 HP.
        let row = serde_json::json!({"_kCost": [[7, 2000, 1, 2000]]});
        let cost = skill_cost(&row, &properties).unwrap();
        assert_eq!((cost.hp, cost.sp), (2, 0));
        // The two-element type-4 markers are skipped.
        let row = serde_json::json!({"_kCost": [[4, 7], [1, 2001, 1000, 5]]});
        assert_eq!(skill_cost(&row, &properties).unwrap().sp, 25);
    }

    #[test]
    fn unsupported_skill_costs_refuse_the_cast() {
        let properties = vec![AoIProperty {
            idx: i64::from(attr::SP),
            data: 100,
            base_data: 100,
        }];
        // An item cost needs the item store.
        let row = serde_json::json!({"_kCost": [[2, 501, 1]]});
        assert!(skill_cost(&row, &properties).is_none());
        // A malformed tuple refuses too.
        let row = serde_json::json!({"_kCost": [[1, 2001]]});
        assert!(skill_cost(&row, &properties).is_none());
    }

    #[test]
    fn sp_cost_deduction_reads_its_two_attributes() {
        let properties = |flat: i64, per: i64| {
            vec![
                AoIProperty {
                    idx: i64::from(attr::SP_DEDUCTION),
                    data: flat,
                    base_data: flat,
                },
                AoIProperty {
                    idx: i64::from(attr::PER_SP_DEDUCTION),
                    data: per,
                    base_data: per,
                },
            ]
        };
        assert_eq!(modified_sp_cost(&properties(0, 0), 20), 20);
        // 20 + 5 = 25, then reduced 10%: 22.5 rounds up to 23.
        assert_eq!(modified_sp_cost(&properties(5, -1000), 20), 23);
        assert_eq!(modified_sp_cost(&properties(0, 0), 0), 0);
    }

    #[test]
    fn a_corpse_entity_is_dead_and_out_of_hp() {
        let mut unit = test_monster();
        unit.hp = 0;
        unit.life = MonsterLife::Dead { remove_at_ms: 999 };
        let entity = monster_entity(&unit, 99);
        assert_eq!(entity.state, EntityState::Dead as i32);
        let hp = entity
            .property
            .iter()
            .find(|property| property.idx == 2000)
            .map(|property| property.data);
        assert_eq!(hp, Some(0));
        let base = monster_state_change(unit.uid, &unit.template, true);
        assert_eq!(base.notify_type, entity_base::NotifyType::Base as i32);
        assert_eq!(base.state, EntityState::Dead as i32);
        assert_eq!(base.entity_template_id, 150001);
    }

    #[test]
    fn function_open_conditions_cover_progression_items_time_and_parents() {
        let root = std::env::temp_dir().join(format!(
            "ro3-functions-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("config")).unwrap();
        for (table, value) in [
            (
                "ItemConfig",
                serde_json::json!({
                    "501": {"_iID": 501, "_iType": 2},
                    "7": {"_iID": 7, "_iType": 1}
                }),
            ),
            (
                "FunctionConfig",
                serde_json::json!({
                    "1": {"_iID": 1, "_kOpenCondition": 1},
                    "2": {"_iID": 2, "_kOpenCondition": 2},
                    "3": {"_iID": 3, "_kOpenCondition": 3},
                    "4": {"_iID": 4, "_kOpenCondition": 4},
                    "5": {"_iID": 5, "_kOpenCondition": 5},
                    "6": {"_iID": 6, "_kOpenCondition": 6},
                    "7": {"_iID": 7, "_kOpenCondition": 7},
                    "8": {"_iID": 8, "_kOpenCondition": 8},
                    "9": {"_iID": 9, "_kOpenCondition": 9},
                    "10": {"_iID": 10, "_kOpenCondition": 10},
                    "11": {"_iID": 11, "_kOpenCondition": 11},
                    "25": {"_iID": 25, "_kOpenCondition": 0},
                    "5902": {"_iID": 5902, "_kOpenCondition": 0},
                    "0": {"_iID": 0, "_kOpenCondition": 0}
                }),
            ),
            (
                "LC_ConditionList",
                serde_json::json!({
                    "1": {"m_kSubConditionList": [{"m_kData": [1002, 2]}]},
                    "2": {"m_kSubConditionList": [{"m_kData": [1002, 2], "m_bInverse": true}]},
                    "3": {"m_kSubConditionList": [{"m_kData": [1020, 501, 2]}, {"m_kData": [1020, 7, 3]}]},
                    "4": {"m_kSubConditionList": [{"m_kData": [1100, 1]}]},
                    "5": {"m_kSubConditionList": [{"m_kData": [1100, 6]}]},
                    "6": {"m_kSubConditionList": [{"m_kData": [1100, 5]}]},
                    "7": {"m_kSubConditionList": [{"m_kData": [3031, 2]}]},
                    "8": {"m_kSubConditionList": [{"m_kData": [3030, 100]}]},
                    "9": {"m_kSubConditionList": [{"m_kData": [1019, 1]}]},
                    "10": {"m_kSubConditionList": [{"m_kData": [1101, 123]}]},
                    "11": {"m_kSubConditionList": [{"m_kData": []}, {"notData": true}]},
                    "12": {"m_kSubConditionList": [{"m_kData": [4004, 123]}]}
                }),
            ),
        ] {
            std::fs::write(
                root.join(format!("config/{table}.json")),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        let data = ro3_data::GameData::load(&root);
        let mut role = test_role_row();
        let row = |guid, grid, stack| ItemRow {
            guid,
            entry: 501,
            stack,
            pack: 1,
            sort: 1,
            expire_tm: 0,
            is_locked: false,
            bind_type: 0,
            bind_expire: 0,
            grid,
            attrs: Default::default(),
            enchantments: Default::default(),
        };
        let mut items = vec![row(1, 0, 2), row(2, 1, 99)];
        let currency = vec![(7, 3)];
        fn context<'a>(
            data: &'a ro3_data::GameData,
            role: &'a RoleRow,
            items: &'a [ItemRow],
            currency: &'a [(i32, i64)],
            now_secs: u64,
        ) -> FunctionContext<'a> {
            FunctionContext {
                data,
                role,
                items,
                currency,
                task_book: None,
                server_start_secs: 1_000,
                now_secs,
            }
        }
        let early = context(&data, &role, &items, &currency, 1_099);
        assert!(!function_condition(&early, 1, 0));
        assert!(function_condition(&early, 2, 0));
        assert!(function_condition(&early, 3, 0));
        assert!(!function_condition(&early, 4, 0));
        assert!(!function_condition(&early, 5, 0));
        assert!(!function_condition(&early, 7, 0));
        assert!(!function_condition(&early, 8, 0));
        assert!(function_condition(&early, 9, 0));
        assert!(!function_condition(&early, 10, 0));
        assert!(
            function_condition(&early, 12, 0),
            "no task book means no quest gate"
        );
        let empty_book = ro3_proto::romsg::DbTaskInfo::default();
        assert!(function_task_book(Some(&empty_book)).is_none());
        assert!(function_condition(&early, 11, 0));
        assert!(!function_condition(&early, 999, 0));
        assert!(function_open(&early, 999, 0));
        assert!(!function_open(&early, 1003, 0));
        let mut book = ro3_proto::romsg::DbTaskInfo::default();
        book.infos.insert(
            123,
            ro3_proto::romsg::TaskInfo {
                task_id: 123,
                status: ro3_proto::romsg::TaskState::Running as i32,
                ..Default::default()
            },
        );
        {
            let mut running = context(&data, &role, &items, &currency, 1_099);
            running.task_book = Some(&book);
            assert!(function_task_book(Some(&book)).is_some());
            assert!(function_condition(&running, 10, 0));
            assert!(!function_condition(&running, 12, 0));
        }
        book.infos.get_mut(&123).unwrap().status = ro3_proto::romsg::TaskState::Delivery as i32;
        {
            let mut delivered = context(&data, &role, &items, &currency, 1_099);
            delivered.task_book = Some(&book);
            assert!(!function_condition(&delivered, 10, 0));
            assert!(function_condition(&delivered, 12, 0));
        }
        book.infos.get_mut(&123).unwrap().status = ro3_proto::romsg::TaskState::Running as i32;
        book.complete_task_num.insert(123, 1);
        {
            let mut repeated = context(&data, &role, &items, &currency, 1_099);
            repeated.task_book = Some(&book);
            assert!(function_condition(&repeated, 10, 0));
            assert!(function_condition(&repeated, 12, 0));
        }
        items[0].stack = 1;
        assert!(!function_condition(
            &context(&data, &role, &items, &currency, 1_100),
            3,
            0
        ));
        items[0].stack = 2;
        role.level = 2;
        let unlocked = context(&data, &role, &items, &currency, 87_500);
        assert!(function_condition(&unlocked, 1, 0));
        assert!(!function_condition(&unlocked, 2, 0));
        assert!(function_condition(&unlocked, 4, 0));
        assert!(function_condition(&unlocked, 7, 0));
        assert!(function_condition(&unlocked, 8, 0));
        let increment = function_increment(&unlocked, 9);
        assert_eq!(increment.version, 9);
        assert!(increment.sync_all_mark);
        let mut ids: Vec<_> = increment.function_open_infos.keys().copied().collect();
        ids.sort_unstable();
        assert_eq!(ids, vec![1, 3, 4, 7, 8, 9, 11]);
        assert_eq!(server_open_day(1_000, 999), 0);
        let _ = std::fs::remove_dir_all(root);
    }

    pub(crate) fn card_role() -> RoleInWorld {
        RoleInWorld {
            row: test_role_row(),
            scene: 10111,
            scene_generation: 1,
            instance_id: 0,
            pos: [0.0; 3],
            face: 0.0,
            scene_loading: false,
            scene_loading_deadline_ms: 0,
            scene_recovery_required: false,
            checkpoint: Checkpoint {
                id: 1,
                revision: 0,
                scene: 10111,
                pos: [0.0; 3],
                face: 0.0,
            },
            dirty: false,
            last_save: std::time::Instant::now(),
            retry_after: None,
            properties: Vec::new(),
            speed_cm: 0,
            allowance: Default::default(),
            walk_hold_until_ms: 0,
            walk_hold_cast_id: 0,
            hp: 0,
            sp: 0,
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
            card_plans: DbStorageHoleInfo {
                current_plan: 1,
                inited: true,
                ..Default::default()
            },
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
        }
    }

    pub(crate) fn card_item(guid: i64, entry: i32, pack: i32, grid: i32, stack: i32) -> ItemRow {
        ItemRow {
            guid,
            entry,
            stack,
            pack,
            sort: guid,
            expire_tm: 0,
            is_locked: false,
            bind_type: 0,
            bind_expire: 0,
            grid,
            attrs: Default::default(),
            enchantments: Default::default(),
        }
    }

    fn card_progress_data() -> ro3_data::GameData {
        let root = std::env::temp_dir().join(format!(
            "ro3-card-progress-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("config")).unwrap();
        for (table, value) in [
            (
                "ItemConfig",
                serde_json::json!({
                    "700": {"_iID": 700, "_iType": 4, "_iSubType": 400, "_iCardPart": 3, "_iQuality": 1},
                    "701": {"_iID": 701, "_iType": 2},
                    "7": {"_iID": 7, "_iType": 1}
                }),
            ),
            (
                "CardConfig",
                serde_json::json!({
                    "1": {"_iID": 1, "_iCardID": 700, "_iTier": 0, "_iLevel": 15,
                        "_kCost": [[700, 2], [7, 5]]},
                    "2": {"_iID": 2, "_iCardID": 700, "_iTier": 1, "_iLevel": 15,
                        "_kCost": [[701, 2], [7, 5]]}
                }),
            ),
            (
                "CardUpgradeConfig",
                serde_json::json!({
                    "1": {"_iID": 1, "_iLevel": 0, "_iParts": 3, "_iQuality": 1,
                        "_iCost": [[701, 1], [7, 3]]},
                    "2": {"_iID": 2, "_iLevel": 1, "_iParts": 3, "_iQuality": 1,
                        "_iCost": [[701, 1], [7, 3]]},
                    "3": {"_iID": 3, "_iLevel": 15, "_iParts": 3, "_iQuality": 1,
                        "_iCost": [[701, 1], [7, 3]]}
                }),
            ),
            (
                "EquipGridConfig",
                serde_json::json!({"3": {"_iID": 3, "_iGridCategory": 1}}),
            ),
        ] {
            std::fs::write(
                root.join(format!("config/{table}.json")),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        ro3_data::GameData::load(&root)
    }

    #[test]
    fn card_level_up_preserves_target_and_commits_materials_and_currency() {
        let data = card_progress_data();
        let mut role = card_role();
        role.items = vec![card_item(1, 700, 1, 0, 1), card_item(2, 701, 1, 0, 2)];
        role.currency = vec![(7, 10)];
        let change = cards::progress::level_up(&data, &role, 1, 1, 0, 0).unwrap();
        assert_eq!(change.target_guid, 1);
        assert_eq!(change.items[0].attrs[&501], 1);
        assert_eq!(change.items[1].stack, 1);
        assert_eq!(change.currency, vec![(7, 7)]);
        assert!(!change.plans_changed);

        role.items.truncate(1);
        assert_eq!(
            cards::progress::level_up(&data, &role, 1, 1, 0, 0),
            Err(cards::progress::ERROR_ITEMS_SHORT)
        );
        assert_eq!(
            role.items[0].attrs.get(&501),
            None,
            "staging never mutates live state"
        );
    }

    #[test]
    fn card_star_up_requires_pristine_copies_and_reserves_the_target() {
        let data = card_progress_data();
        let mut role = card_role();
        role.items = vec![card_item(1, 700, 1, 0, 1), card_item(2, 700, 1, 0, 3)];
        role.currency = vec![(7, 10)];
        let change = cards::progress::star_up(&data, &role, 1, 1, 0, 0).unwrap();
        assert_eq!(change.items[0].attrs[&502], 1);
        assert_eq!(change.items[1].stack, 1);
        assert_eq!(change.currency, vec![(7, 5)]);

        role.items = vec![
            card_item(1, 700, 1, 0, 1),
            card_item(2, 700, 1, 0, 1),
            card_item(3, 700, 1, 0, 1),
        ];
        let split = cards::progress::star_up(&data, &role, 1, 1, 0, 0).unwrap();
        assert_eq!(split.items.len(), 1);
        assert_eq!(split.items[0].guid, 1);
        assert_eq!(split.items[0].attrs[&502], 1);

        role.items[1].attrs.insert(501, 1);
        assert_eq!(
            cards::progress::star_up(&data, &role, 1, 1, 0, 0),
            Err(cards::progress::ERROR_ITEMS_SHORT)
        );
    }

    #[test]
    fn socketed_card_star_up_accepts_equipment_guid_and_captures_active_plan() {
        let data = card_progress_data();
        let mut role = card_role();
        role.items = vec![
            card_item(1, 700, 1, -31, 1),
            card_item(2, 700, 1, 0, 2),
            card_item(10, 620, 2, 3, 1),
        ];
        role.currency = vec![(7, 10)];
        let change = cards::progress::star_up(&data, &role, 4, 10, 3, 1).unwrap();
        assert!(change.socketed);
        assert!(change.plans_changed);
        assert_eq!(change.items[0].attrs[&502], 1);
        assert_eq!(
            cards::progress::level_up(&data, &role, 2, 1, 0, 0),
            Err(cards::progress::ERROR_FEATURE_UNAVAILABLE)
        );
    }

    #[test]
    fn card_progress_caps_and_missing_rows_fail_closed() {
        let data = card_progress_data();
        let mut role = card_role();
        let mut max_level = card_item(1, 700, 1, 0, 1);
        max_level.attrs.insert(501, 15);
        role.items = vec![max_level, card_item(2, 701, 1, 0, 5)];
        role.currency = vec![(7, 10)];
        assert_eq!(
            cards::progress::level_up(&data, &role, 1, 1, 0, 0),
            Err(cards::progress::ERROR_CARD_RANK_FIRST)
        );
        role.items[0].attrs.insert(501, 0);
        role.items[0].attrs.insert(502, 1);
        assert_eq!(
            cards::progress::star_up(&data, &role, 1, 1, 0, 0),
            Err(cards::progress::ERROR_CARD_MAX_STAR)
        );
    }

    #[test]
    fn card_sockets_stage_splits_replacements_merges_and_validate_rules() {
        let root = std::env::temp_dir().join(format!(
            "ro3-cards-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config/ItemConfig.json"),
            r#"{
                "620":{"_iID":620,"_iType":5,"_iEquipPart":4},
                "700":{"_iID":700,"_iType":4,"_iSubType":400,"_iCardPart":3,"_iQuality":1,"_iStackLimit":5,"_iIfSameCard":1},
                "701":{"_iID":701,"_iType":4,"_iSubType":400,"_iCardPart":3,"_iQuality":1,"_iStackLimit":5},
                "702":{"_iID":702,"_iType":4,"_iSubType":400,"_iCardPart":6,"_iQuality":1,"_iIsEleCard":1},
                "703":{"_iID":703,"_iType":4,"_iSubType":400,"_iCardPart":8,"_iQuality":1},
                "704":{"_iID":704,"_iType":4,"_iSubType":400,"_iCardPart":6,"_iQuality":1}
            }"#,
        )
        .unwrap();
        std::fs::write(
            root.join("config/EquipGridConfig.json"),
            r#"{"1":{"_iID":1,"_iGridCategory":1,"_kSocketOpen1":1,"_kSocketOpen2":1},
                "3":{"_iID":3,"_iGridCategory":1,"_kSocketOpen1":1,"_kSocketOpen2":1},
                "4":{"_iID":4,"_iGridCategory":1,"_kSocketOpen1":1},
                "6":{"_iID":6,"_iGridCategory":1,"_kSocketOpen1":1},
                "7":{"_iID":7,"_iGridCategory":1,"_kSocketOpen1":1},
                "8":{"_iID":8,"_iGridCategory":3,"_kSocketOpen1":1},
                "9":{"_iID":9,"_iGridCategory":3}}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("config/LC_ConditionList.json"),
            r#"{"1":{"_iID":1,"m_kSubConditionList":[]}}"#,
        )
        .unwrap();
        let data = ro3_data::GameData::load(&root);
        let mut role = card_role();
        role.items = vec![card_item(1, 700, 3, 0, 3), card_item(2, 620, 2, 3, 1)];
        assert_eq!(
            cards::plan_insert(&data, &role, 99, 3, 1, 0).unwrap_err(),
            150
        );
        role.items.push(card_item(6, 620, 2, 0, 1));
        assert_eq!(
            cards::plan_insert(&data, &role, 6, 3, 1, 0).unwrap_err(),
            82
        );
        assert_eq!(
            cards::plan_insert(&data, &role, 1, 3, 0, 0).unwrap_err(),
            1806
        );
        assert_eq!(
            cards::plan_insert(&data, &role, 1, 99, 1, 0).unwrap_err(),
            654
        );
        assert_eq!(
            cards::plan_insert(&data, &role, 1, 4, 1, 0).unwrap_err(),
            654
        );
        assert_eq!(
            cards::plan_insert(&data, &role, 1, 3, 3, 0).unwrap_err(),
            1811
        );

        let staged = cards::plan_insert(&data, &role, 1, 3, 1, 0).unwrap();
        assert_eq!(staged.len(), 4);
        let inserted_guid = staged.iter().find(|item| item.grid == -31).unwrap().guid;
        assert_eq!(inserted_guid, 7);
        assert_ne!(inserted_guid, 1);
        assert_eq!(staged.iter().find(|item| item.guid == 1).unwrap().stack, 2);
        assert_eq!(
            staged.iter().map(|item| i64::from(item.stack)).sum::<i64>(),
            5
        );
        assert_eq!(role.items[0].stack, 3, "live state is unchanged");
        role.items = staged;
        assert_eq!(
            cards::plan_insert(&data, &role, 1, 3, 2, 0).unwrap_err(),
            1816
        );

        let element = card_item(4, 702, 3, 0, 1);
        role.items.push(element);
        role.items = cards::plan_insert(&data, &role, 4, 6, 1, 0).unwrap();
        role.items.push(card_item(8, 702, 3, 0, 1));
        assert_eq!(
            cards::plan_insert(&data, &role, 8, 7, 1, 0).unwrap_err(),
            1818
        );
        role.items = cards::plan_remove(&data, &role, 6, 1).unwrap().0;
        let fashion = card_item(5, 703, 3, 0, 1);
        role.items.push(card_item(9, 701, 3, 0, 1));
        role.items.push(fashion);
        let staged = cards::plan_insert(&data, &role, 9, 3, 1, 0).unwrap();
        assert!(staged.iter().any(|item| item.guid == 9 && item.grid == -31));
        assert!(staged
            .iter()
            .any(|item| item.entry == 700 && item.grid == 0 && item.stack == 3));
        assert!(!staged.iter().any(|item| item.guid == inserted_guid));
        role.items = staged;
        let (removed, back) = cards::plan_remove(&data, &role, 3, 1).unwrap();
        assert_eq!(back, 9);
        assert_eq!(
            removed.iter().find(|item| item.entry == 700).unwrap().stack,
            3
        );
        assert_eq!(removed.iter().find(|item| item.guid == 9).unwrap().grid, 0);
        role.items = removed;
        assert_eq!(cards::plan_remove(&data, &role, 3, 1).unwrap_err(), 1810);
        assert!(cards::storage_pack(&data, &role.items).card_info.is_empty());
        // Invalid source slots must not alias another socket or the bag's grid zero.
        role.items.push(card_item(14, 700, 3, -21, 1));
        for src in [(1, 11), (1, -10), (3, i32::MAX), (3, i32::MIN)] {
            assert_eq!(
                cards::plan_transfer(&data, &role, src, (3, 1), 0).unwrap_err(),
                1806
            );
        }
        assert_eq!(
            role.items.iter().find(|item| item.guid == 14).unwrap().grid,
            -21
        );
        assert_eq!(role.items[0].grid, 0);
        assert_eq!(
            cards::plan_transfer(&data, &role, (3, 0), (3, 1), 0).unwrap_err(),
            1806
        );
        role.items.extend([
            card_item(10, 704, 3, -61, 1),
            card_item(11, 704, 3, -71, 1),
            card_item(12, 703, 3, -81, 1),
        ]);
        assert_eq!(
            cards::plan_transfer(&data, &role, (8, 1), (6, 1), 0).unwrap_err(),
            654
        );
        let staged = cards::plan_transfer(&data, &role, (6, 1), (7, 1), 0).unwrap();
        assert!(staged
            .iter()
            .any(|item| item.guid == 10 && item.grid == -71));
        assert!(staged
            .iter()
            .any(|item| item.guid == 11 && item.grid == -61));
        role.items = staged;
        // Reciprocal checks include the other moved card, including a same-slot request.
        let source_index = role.items.iter().position(|item| item.guid == 10).unwrap();
        role.items[source_index].entry = 702;
        assert_eq!(
            cards::plan_transfer(&data, &role, (7, 1), (7, 1), 0).unwrap_err(),
            1818
        );
        role.items.push(card_item(13, 702, 3, -82, 1));
        assert_eq!(
            cards::plan_transfer(&data, &role, (6, 1), (7, 1), 0).unwrap_err(),
            1818
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn card_attributes_follow_active_gear_and_all_socketed_cards_add_power() {
        let root = std::env::temp_dir().join(format!(
            "ro3-card-stats-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config/ItemConfig.json"),
            r#"{"620":{"_iID":620,"_iType":5,"_iEquipPart":4},
                "700":{"_iID":700,"_iType":4,"_iSubType":400,"_iCardPart":3,"_iQuality":1},
                "703":{"_iID":703,"_iType":4,"_iSubType":400,"_iCardPart":8,"_iQuality":1}}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("config/EquipGridConfig.json"),
            r#"{"3":{"_iID":3,"_iGridCategory":1},"8":{"_iID":8,"_iGridCategory":3}}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("config/CardConfig.json"),
            r#"{"1":{"_iID":1,"_iCardID":700,"_iTier":1,"_kBasicAttribute":[[1,10],[101,5]],"_iPower":7,"_iFlashPower":11},
                "2":{"_iID":2,"_iCardID":703,"_iTier":1,"_kBasicAttribute":[[2,4]],"_iPower":3}}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("config/CardUpgradeConfig.json"),
            r#"{"1":{"_iID":1,"_iLevel":0,"_iParts":3,"_iQuality":1,"_iAttr":[[101,3]],"_iPower":2}}"#,
        )
        .unwrap();
        let data = ro3_data::GameData::load(&root);
        let mut role = card_role();
        let mut card = card_item(1, 700, 3, -31, 1);
        card.attrs.insert(502, 1);
        let mut fashion = card_item(2, 703, 3, -81, 1);
        fashion.attrs.insert(502, 1);
        role.items = vec![card, fashion, card_item(3, 700, 3, 0, 1)];
        assert_eq!(cards::attributes(&data, 1000, &role.items), vec![(2, 4.0)]);
        role.items.push(card_item(4, 620, 2, 3, 1));
        assert_eq!(
            cards::attributes(&data, 1000, &role.items),
            vec![(1, 10.0), (101, 5.0), (101, 3.0), (2, 4.0)]
        );
        assert_eq!(cards::power(&data, &role.items), 12);
        let pack = cards::storage_pack(&data, &role.items);
        assert_eq!(pack.card_info.len(), 2);
        assert_eq!(pack.card_info[&3].card_slot_info[&1].item_guid, 1);
        let info = item_base_info(&data, &role.items[0]);
        for id in [501, 502, 530] {
            assert!(info.item_infos.contains_key(&id));
        }
        let levels = ro3_db::EquipLevels::default();
        let power = compute_power(
            &data,
            &role.row,
            &role.items,
            &levels,
            &Default::default(),
            false,
        );
        assert_eq!(power.package.card_fill_in_equip_score, Some(power_unit(12)));
        assert_eq!(power.package.card_suit_score, Some(power_unit(0)));
        assert!(power.current.normal_power >= 12);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn card_tiers_upgrades_and_duplicates_share_the_rounded_stat_pipeline() {
        let root = std::env::temp_dir().join(format!(
            "ro3-card-sheet-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("config")).unwrap();
        for (table, value) in [
            (
                "ItemConfig",
                serde_json::json!({"700": {"_iID": 700, "_iType": 4, "_iSubType": 400,
                    "_iCardPart": 3, "_iQuality": 1}}),
            ),
            (
                "EquipGridConfig",
                serde_json::json!({"3": {"_iID": 3, "_iGridCategory": 1},
                    "8": {"_iID": 8, "_iGridCategory": 3}}),
            ),
            (
                "CardConfig",
                serde_json::json!({
                    "1": {"_iID": 1, "_iCardID": 700, "_iTier": 0,
                        "_kBasicAttribute": [[1, 1], [103, 3.4]]},
                    "2": {"_iID": 2, "_iCardID": 700, "_iTier": 1,
                        "_kBasicAttribute": [[1, 4], [103, 3.4]]}
                }),
            ),
            (
                "CardUpgradeConfig",
                serde_json::json!({
                    "1": {"_iID": 1, "_iLevel": 1, "_iParts": 3, "_iQuality": 1,
                        "_iAttr": [[105, 2.5]]},
                    "2": {"_iID": 2, "_iLevel": 1, "_iParts": 3, "_iQuality": 2,
                        "_iAttr": [[105, 99]]}
                }),
            ),
            (
                "AttributeConfig",
                serde_json::json!({
                    "1": {"_iID": 1, "_iPreAttri": 0, "_iCalculateType": 1, "_iDataType": 0},
                    "103": {"_iID": 103, "_iPreAttri": 103, "_iCalculateType": 1, "_iDataType": 0},
                    "105": {"_iID": 105, "_iPreAttri": 105, "_iCalculateType": 1, "_iDataType": 0}
                }),
            ),
            (
                "AttributeConversionConfig",
                serde_json::json!({"1": {"_iID": 1, "_iDistanceType": 1,
                    "_kAttribute1": [[103, 2]], "_kAttribute2": [[103, 2]]}}),
            ),
        ] {
            std::fs::write(
                root.join(format!("config/{table}.json")),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        let data = ro3_data::GameData::load(&root);
        let mut role = card_role();
        let mut first = card_item(1, 700, 3, -81, 1);
        first.attrs.extend([(501, 1), (502, 1)]);
        let mut second = card_item(2, 700, 3, -82, 1);
        second.attrs.extend([(501, 1), (502, 1)]);
        role.items = vec![first, second];
        let extras = equipment_and_card_attributes(&data, role.row.career, &role.items);
        assert_eq!(extras.len(), 6, "{extras:?}");
        let (base, raw): (Vec<_>, Vec<_>) =
            extras.into_iter().partition(|(id, _)| (1..=6).contains(id));
        let sheet = player_sheet_with_split(&data, role.row.career, 1, [0; 6], &base, &raw);
        assert_eq!(sheet.value(1), 8);
        assert_eq!(sheet.value(103), 23); // (8 STR * 2 + 2 * 3.4 ATK).ceil()
        assert_eq!(sheet.value(105), 5); // Two 2.5 DEF upgrades, rounded only at publication.
        role.items[0].attrs.insert(502, 0);
        let lower_tier = equipment_and_card_attributes(&data, role.row.career, &role.items);
        assert_eq!(
            lower_tier
                .iter()
                .filter(|(id, _)| *id == 1)
                .map(|(_, v)| *v)
                .sum::<f64>(),
            5.0
        );
        let _ = std::fs::remove_dir_all(root);
    }

    async fn unequip_state(
        bag_count: i32,
    ) -> (
        LoopState,
        Arc<RoleStore>,
        mpsc::Receiver<ro3_net::Outbound>,
        TestRoot,
    ) {
        let (root, roles, _data) = checkpoint_fixture();
        for (table, value) in [
            (
                "ItemConfig",
                serde_json::json!({"620": {"_iID": 620, "_iType": 5, "_iEquipPart": 4}}),
            ),
            (
                "BackpackConfig",
                serde_json::json!({"2": {"_iID": 2, "_iTabCapacity": 2, "_iTabContent": [5]}}),
            ),
        ] {
            std::fs::write(
                root.join(format!("data/config/{table}.json")),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        let data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
            root.join("data"),
        ))));
        let (mut state, _) = checkpoint_state(roles.clone(), data).await;
        let (tx, rx) = mpsc::channel(256);
        state.sessions.get_mut(&1).unwrap().channel = ChannelHandle::test_channel(tx);
        let (role_id, items, currency, blob) = {
            let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
            let mut worn = card_item(1, 620, 2, 3, 1);
            worn.attrs.insert(3, 1);
            let mut items = vec![worn, card_item(100, 620, 1, 0, 1)];
            items.extend(
                (2_i64..2 + i64::from(bag_count)).map(|guid| card_item(guid, 620, 2, 0, 1)),
            );
            role.items = items;
            role.equip_levels = ro3_db::EquipLevels {
                equip_plans: [(
                    0,
                    ro3_db::EquipPlan {
                        items_equip_grid: [(3, 1)].into(),
                        plan_name: "Current".into(),
                    },
                )]
                .into(),
                current_equip_plan: 0,
                inited: true,
                ..Default::default()
            };
            (
                role.row.id,
                role.items.clone(),
                role.currency.clone(),
                serde_json::to_vec(&role.equip_levels).unwrap(),
            )
        };
        roles
            .save_equip_upgrade(role_id, items, currency, blob)
            .await
            .unwrap();
        (state, roles, rx, TestRoot(root))
    }

    fn unequip_request() -> EquipItemOprReq {
        use ro3_proto::romsg::EquipItemOprType;
        EquipItemOprReq {
            opr: EquipItemOprType::EquipOprTypeUnEquip as i32,
            pos: 3,
            item_guid: 1,
        }
    }

    fn equip_outputs(rx: &mut mpsc::Receiver<ro3_net::Outbound>) -> Vec<(u32, Vec<u8>)> {
        let mut outputs = Vec::new();
        while let Ok(frame) = rx.try_recv() {
            outputs.push(test_game_frame(frame));
        }
        outputs
    }

    fn equip_response(outputs: &[(u32, Vec<u8>)]) -> EquipItemOprResp {
        let responses = outputs
            .iter()
            .filter(|(id, _)| *id == msg_id::EQUIP_OPR)
            .collect::<Vec<_>>();
        assert_eq!(responses.len(), 1);
        EquipItemOprResp::decode(responses[0].1.as_slice()).unwrap()
    }

    #[tokio::test]
    async fn unequip_refuses_full_destination_bag_without_mutating_state() {
        let (mut state, roles, mut rx, _cleanup) = unequip_state(2).await;
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        let before_items = state.sessions[&1].role.as_ref().unwrap().items.clone();
        let before_levels = state.sessions[&1]
            .role
            .as_ref()
            .unwrap()
            .equip_levels
            .clone();
        let before_bag = roles.load_items(role_id).await.unwrap();
        let before_blob = roles.get(role_id).await.unwrap().unwrap().equip_levels;

        state
            .equip_item(1, &unequip_request().encode_to_vec())
            .await
            .unwrap();

        let outputs = equip_outputs(&mut rx);
        assert!(!outputs.iter().any(|(id, _)| *id == msg_id::ITEMS));
        assert!(!outputs.iter().any(|(id, _)| *id == msg_id::EQUIP_INFO));
        let reply = equip_response(&outputs);
        assert_eq!(reply.result, ERROR_BAG_FULL);
        assert_eq!(reply.pos, 3);
        assert!(reply.item.is_none());
        let role = state.sessions[&1].role.as_ref().unwrap();
        assert_eq!(role.items, before_items);
        assert_eq!(role.equip_levels, before_levels);
        assert_eq!(roles.load_items(role_id).await.unwrap(), before_bag);
        assert_eq!(
            roles.get(role_id).await.unwrap().unwrap().equip_levels,
            before_blob
        );
    }

    #[tokio::test]
    async fn unequip_succeeds_with_a_free_destination_bag_slot() {
        let (mut state, roles, mut rx, _cleanup) = unequip_state(1).await;
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;

        state
            .equip_item(1, &unequip_request().encode_to_vec())
            .await
            .unwrap();

        let outputs = equip_outputs(&mut rx);
        assert!(outputs.iter().any(|(id, _)| *id == msg_id::ITEMS));
        assert!(outputs.iter().any(|(id, _)| *id == msg_id::EQUIP_INFO));
        let reply = equip_response(&outputs);
        assert_eq!(reply.result, 0);
        assert_eq!(reply.pos, 3);
        assert_eq!(reply.item.unwrap().item_guid, 1);
        let role = state.sessions[&1].role.as_ref().unwrap();
        let worn = role.items.iter().find(|item| item.guid == 1).unwrap();
        assert_eq!((worn.grid, worn.pack, worn.sort), (0, 2, 3));
        assert!(role.equip_levels.equip_plans[&0]
            .items_equip_grid
            .is_empty());
        let persisted = roles.load_items(role_id).await.unwrap();
        assert_eq!(persisted.iter().find(|item| item.guid == 1).unwrap(), worn);
        assert_eq!(
            persisted
                .iter()
                .filter(|item| item.grid == 0 && item.pack == 2)
                .count(),
            2
        );
        let saved = roles.get(role_id).await.unwrap().unwrap();
        let levels: ro3_db::EquipLevels =
            serde_json::from_slice(saved.equip_levels.as_deref().unwrap()).unwrap();
        assert_eq!(levels, role.equip_levels);
    }

    #[tokio::test]
    async fn equipping_a_replacement_refuses_a_full_destination_bag() {
        let (mut state, roles, mut rx, _cleanup) = unequip_state(2).await;
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        let before_levels = state.sessions[&1]
            .role
            .as_ref()
            .unwrap()
            .equip_levels
            .clone();
        let before_bag = roles.load_items(role_id).await.unwrap();
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .items
            .iter_mut()
            .find(|item| item.guid == 100)
            .unwrap()
            .attrs
            .insert(3, 1);
        let before_items = state.sessions[&1].role.as_ref().unwrap().items.clone();

        state
            .equip_item(
                1,
                &EquipItemOprReq {
                    opr: ro3_proto::romsg::EquipItemOprType::EquipOprTypeEquip as i32,
                    pos: 3,
                    item_guid: 100,
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();

        let outputs = equip_outputs(&mut rx);
        assert_eq!(equip_response(&outputs).result, ERROR_BAG_FULL);
        assert!(!outputs.iter().any(|(id, _)| *id == msg_id::ITEMS));
        let role = state.sessions[&1].role.as_ref().unwrap();
        assert_eq!(role.items, before_items);
        assert_eq!(role.equip_levels, before_levels);
        assert_eq!(roles.load_items(role_id).await.unwrap(), before_bag);
    }

    fn card_skill_outputs(rx: &mut mpsc::Receiver<ro3_net::Outbound>) -> Vec<(u32, Vec<u8>)> {
        let mut outputs = Vec::new();
        while let Ok(frame) = rx.try_recv() {
            let ro3_net::Outbound::Frame { body, .. } = frame else {
                continue;
            };
            let Ok(envelope) = EntityMessage::decode(body.as_ref()) else {
                continue;
            };
            let id = u32::from_le_bytes(envelope.parameters[..4].try_into().unwrap());
            outputs.push((id, envelope.parameters[4..].to_vec()));
        }
        outputs
    }

    fn synced_skill_plans(
        outputs: &[(u32, Vec<u8>)],
    ) -> (Vec<i32>, Vec<ro3_proto::romsg::SkillPlan>) {
        use ro3_proto::romsg::db_skill_data_increment::{
            skill_assign_plans_field_increment::Value as PlansValue,
            skill_list_field_increment::Value as ListValue,
        };
        let payload = outputs
            .iter()
            .rev()
            .find(|(id, _)| *id == msg_id::SKILL_DATA_SYNC)
            .unwrap_or_else(|| panic!("missing skill sync: {outputs:?}"))
            .1
            .as_slice();
        let increment = ro3_proto::romsg::DbSkillDataIncrement::decode(payload).unwrap();
        let plans = increment.skill_assign_plans.unwrap().value.unwrap();
        let PlansValue::All(plans) = plans else {
            panic!("expected full skill plans");
        };
        let ListValue::All(skill_list) = increment.skill_list.unwrap().value.unwrap() else {
            panic!("expected full skill list");
        };
        (skill_list.value, plans.value)
    }

    async fn reselect_card_skill_role(state: &mut LoopState, roles: &Arc<RoleStore>, role_id: i64) {
        {
            let role = state.sessions[&1].role.as_ref().unwrap();
            roles
                .save_skill_info(
                    role_id,
                    role.skills_raw.clone(),
                    role.skills.encode_to_vec(),
                )
                .await
                .unwrap();
            roles
                .save_bag(role_id, role.items.clone(), role.currency.clone())
                .await
                .unwrap();
        }
        state.sessions.get_mut(&1).unwrap().role = None;
        state.role_owner.remove(&role_id);
        state
            .select_role(
                1,
                &AccountLoginSelectRoleReq {
                    id: role_id,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn card_skill_slots_survive_relog_and_follow_socket_and_equipment_changes() {
        use ro3_proto::romsg::{EquipItemOprReq, EquipmentCardInsertReq, EquipmentCardRemoveReq};

        let (root, roles, _) = checkpoint_fixture();
        let _cleanup = TestRoot(root.clone());
        for (table, value) in [
            (
                "JobConfig",
                serde_json::json!({"1000": {"_iID": 1000, "_iJobRank": 1,
                    "_kSkillNormalID": [600101]}}),
            ),
            (
                "JobLvConfig",
                serde_json::json!({"101": {"_iID": 101, "_iSkillPoint": 1}}),
            ),
            ("SkillTreeConfig", serde_json::json!({})),
            (
                "SkillConfig",
                serde_json::json!({
                    "600101": {"_iID": 600101, "_iSkillID": 600101, "_iLevel": 1,
                        "_iMode": 0, "_iMaxLevel": 1, "_iBasicType": 1, "_iIsNormalAtk": 1},
                    "600102": {"_iID": 600102, "_iSkillID": 600102, "_iLevel": 1,
                        "_iMode": 0, "_iMaxLevel": 1, "_iBasicType": 1}
                }),
            ),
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
                serde_json::json!({"3": {"_iID": 3, "_iGridCategory": 1, "_kSocketOpen1": 3}}),
            ),
            (
                "CardConfig",
                serde_json::json!({"1": {"_iID": 1, "_iCardID": 700, "_iTier": 0,
                    "_kSkillAttribute": [10], "_iPower": 0}}),
            ),
            (
                "SpecialEffectConfig",
                serde_json::json!({"10": {"_iID": 10, "_kSpecialEffect": [[3, 600102]]}}),
            ),
            (
                "BackpackConfig",
                serde_json::json!({"2": {"_iID": 2, "_iTabCapacity": 60, "_iTabContent": [5]}}),
            ),
            (
                "LC_ConditionList",
                serde_json::json!({"3": {"_iID": 3, "m_kSubConditionList": []}}),
            ),
        ] {
            std::fs::write(
                root.join(format!("data/config/{table}.json")),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        let data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
            root.join("data"),
        ))));
        let (mut state, _) = checkpoint_state(roles.clone(), data).await;
        let (tx, mut rx) = mpsc::channel(512);
        state.sessions.get_mut(&1).unwrap().channel = ChannelHandle::test_channel(tx);
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        let mut gear = card_item(1, 620, 2, 3, 1);
        gear.attrs.insert(3, 1);
        let mut card = card_item(2, 700, 2, -31, 1);
        card.attrs.insert(502, 0);
        let items = vec![gear, card];
        let mut saved = skills::fresh(
            &state.skill_index,
            &state.sessions[&1].role.as_ref().unwrap().row,
        );
        let granted = cards::skill_grants(state.world_data.data(), 1000, &items);
        assert_eq!(granted, HashMap::from([(600_102, 1)]));
        for (is_manual, socket_num) in [(true, 1), (false, 2)] {
            let req = ro3_proto::romsg::SkillLoadReq {
                op_type: ro3_proto::romsg::SkillLoadOperation::SkillLoadOpLoad as i32,
                is_manual,
                socket_num,
                info: Some(ro3_proto::romsg::SkillData {
                    skill_id: 600_102,
                    skill_level: 1,
                }),
                replace_info: None,
            };
            assert_eq!(
                skills::load_skill(
                    &state.skill_index,
                    &state.sessions[&1].role.as_ref().unwrap().row,
                    &mut saved,
                    &granted,
                    &req,
                )
                .result,
                0
            );
        }
        roles
            .save_skill_info(role_id, None, saved.encode_to_vec())
            .await
            .unwrap();
        roles.save_bag(role_id, items, Vec::new()).await.unwrap();

        let assert_slots = |state: &LoopState, active: bool| {
            let role = state.sessions[&1].role.as_ref().unwrap();
            let granted =
                cards::skill_grants(state.world_data.data(), role.row.career, &role.items);
            let shown = skills::shown(&state.skill_index, &role.row, &role.skills, &granted);
            let plan = &shown.skill_assign_plans[0];
            assert_eq!(
                plan.manual_load_skill[1].skill_id,
                if active { 600_102 } else { 0 }
            );
            assert_eq!(
                plan.auto_load_skill[2].skill_id,
                if active { 600_102 } else { 0 }
            );
            assert_eq!(shown.skill_list.contains(&600_102), active);
            assert_eq!(plan.skill_assigns.contains_key(&600_102), active);
            assert!(!role.skills.skill_assign_plans[0]
                .skill_assigns
                .contains_key(&600_102));
            assert_eq!(
                skills::learned_row_level(
                    &state.skill_index,
                    &role.row,
                    &role.skills,
                    &granted,
                    600102,
                )
                .is_some(),
                active
            );
        };

        // The saved bar predates login reconciliation; the loaded card must keep both slots.
        state.sessions.get_mut(&1).unwrap().role = None;
        state.role_owner.remove(&role_id);
        state
            .select_role(
                1,
                &AccountLoginSelectRoleReq {
                    id: role_id,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        assert_slots(&state, true);
        let _ = card_skill_outputs(&mut rx);

        // A second login reconciles the same saved slots against the same derived grant.
        reselect_card_skill_role(&mut state, &roles, role_id).await;
        assert_slots(&state, true);
        let _ = card_skill_outputs(&mut rx);

        state
            .remove_card(
                1,
                &EquipmentCardRemoveReq {
                    equip_pos: 3,
                    slot_index: 1,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        assert_slots(&state, false);
        let revoked = synced_skill_plans(&card_skill_outputs(&mut rx));
        assert_eq!(revoked.1[0].manual_load_skill[1].skill_id, 0);
        assert_eq!(revoked.1[0].auto_load_skill[2].skill_id, 0);

        state
            .insert_card(
                1,
                &EquipmentCardInsertReq {
                    equip_pos: 3,
                    card_guid: 2,
                    slot_index: 1,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        assert_slots(&state, true);
        let restored = synced_skill_plans(&card_skill_outputs(&mut rx));
        assert_eq!(restored.1[0].manual_load_skill[1].skill_id, 600_102);
        assert_eq!(restored.1[0].auto_load_skill[2].skill_id, 600_102);

        state
            .equip_item(
                1,
                &EquipItemOprReq {
                    opr: ro3_proto::romsg::EquipItemOprType::EquipOprTypeUnEquip as i32,
                    pos: 3,
                    item_guid: 1,
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        assert_slots(&state, false);
        let revoked = synced_skill_plans(&card_skill_outputs(&mut rx));
        assert!(!revoked.0.contains(&600_102));

        state
            .equip_item(
                1,
                &EquipItemOprReq {
                    opr: ro3_proto::romsg::EquipItemOprType::EquipOprTypeEquip as i32,
                    pos: 3,
                    item_guid: 1,
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        assert_slots(&state, true);
        let restored = synced_skill_plans(&card_skill_outputs(&mut rx));
        assert_eq!(restored.1[0].manual_load_skill[1].skill_id, 600_102);
        assert_eq!(restored.1[0].auto_load_skill[2].skill_id, 600_102);
    }

    #[tokio::test]
    async fn job_transform_resyncs_career_dependent_card_skill_grants() {
        let (root, roles, _) = checkpoint_fixture();
        let _cleanup = TestRoot(root.clone());
        for (table, value) in [
            (
                "JobConfig",
                serde_json::json!({
                    "1000": {"_iID": 1000, "_iJobRank": 1, "_kWeaponForm": [3],
                        "_kSkillNormalID": [600101]},
                    "1001": {"_iID": 1001, "_iParentId": 1000, "_iNotTransformJob": 1,
                        "_iJobRank": 2, "_kWeaponForm": [1], "_kSkillNormalID": [600101]}
                }),
            ),
            (
                "JobLvConfig",
                serde_json::json!({"201": {"_iID": 201, "_iMaxJobLv": 50}}),
            ),
            (
                "SkillTreeConfig",
                serde_json::json!({
                    "1": {"_iJob": 1000, "_iX1": 600104},
                    "2": {"_iJob": 1001, "_iX1": 600103}
                }),
            ),
            (
                "SkillConfig",
                serde_json::json!({
                    "600101": {"_iID": 600101, "_iSkillID": 600101, "_iLevel": 1,
                        "_iMode": 0, "_iMaxLevel": 1, "_iBasicType": 1, "_iIsNormalAtk": 1},
                    "600102": {"_iID": 600102, "_iSkillID": 600102, "_iLevel": 1,
                        "_iMode": 0, "_iMaxLevel": 1, "_iBasicType": 1},
                    "600103": {"_iID": 600103, "_iSkillID": 600103, "_iLevel": 1,
                        "_iMode": 0, "_iMaxLevel": 1, "_iBasicType": 1},
                    "600104": {"_iID": 600104, "_iSkillID": 600104, "_iLevel": 1,
                        "_iMode": 0, "_iMaxLevel": 1, "_iBasicType": 1}
                }),
            ),
            (
                "ItemConfig",
                serde_json::json!({
                    "621": {"_iID": 621, "_iType": 5, "_iEquipPart": 1},
                    "700": {"_iID": 700, "_iType": 4, "_iSubType": 400,
                        "_iCardPart": 1, "_iQuality": 1}
                }),
            ),
            (
                "EquipGridConfig",
                serde_json::json!({"1": {"_iID": 1, "_iGridCategory": 1}}),
            ),
            (
                "CardConfig",
                serde_json::json!({"1": {"_iID": 1, "_iCardID": 700, "_iTier": 0,
                    "_kSkillAttribute": [10], "_iPower": 0}}),
            ),
            (
                "SpecialEffectConfig",
                serde_json::json!({"10": {"_iID": 10, "_kSpecialEffect": [[3, 600102]]}}),
            ),
        ] {
            std::fs::write(
                root.join(format!("data/config/{table}.json")),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        let data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
            root.join("data"),
        ))));
        let (mut state, _) = checkpoint_state(roles, data).await;
        let (tx, mut rx) = mpsc::channel(256);
        state.sessions.get_mut(&1).unwrap().channel = ChannelHandle::test_channel(tx);
        let initial_skills = {
            let role = state.sessions[&1].role.as_ref().unwrap();
            skills::fresh(&state.skill_index, &role.row)
        };
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .skills = initial_skills;
        {
            let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
            role.row.level = 10;
            role.row.job_level = 10;
            let mut weapon = card_item(1, 621, 2, 1, 1);
            weapon.attrs.insert(3, 1);
            let mut card = card_item(2, 700, 2, -11, 1);
            card.attrs.insert(502, 0);
            role.items = vec![weapon, card];
        }
        state.send_skill_sync(1);
        let (before, _) = synced_skill_plans(&card_skill_outputs(&mut rx));
        assert!(before.contains(&600_102));
        assert!(before.contains(&600_104));
        assert!(!before.contains(&600_103));

        state
            .transform_job(1, &PlayerTransformJobReq { job_id: 1001 }.encode_to_vec())
            .await
            .unwrap();

        let (after, _) = synced_skill_plans(&card_skill_outputs(&mut rx));
        assert!(!after.contains(&600_102));
        assert!(after.contains(&600_103));
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().row.career, 1001);
    }

    #[tokio::test]
    async fn card_stat_lifecycle_survives_gear_and_saved_plan_changes() {
        use ro3_proto::romsg::{EquipItemOprType, EquipPosType};

        let (root, roles, _) = checkpoint_fixture();
        let _cleanup = TestRoot(root.clone());
        for (table, value) in [
            (
                "ItemConfig",
                serde_json::json!({
                    "620": {"_iID": 620, "_iType": 5, "_iEquipPart": 4, "_iEquipId": 2},
                    "621": {"_iID": 621, "_iType": 5, "_iEquipPart": 4, "_iEquipId": 2},
                    "700": {"_iID": 700, "_iType": 4, "_iSubType": 400,
                        "_iCardPart": 3, "_iQuality": 1},
                    "702": {"_iID": 702, "_iType": 4, "_iSubType": 400,
                        "_iCardPart": 3, "_iQuality": 1},
                    "703": {"_iID": 703, "_iType": 4, "_iSubType": 400,
                        "_iCardPart": 3, "_iQuality": 1}
                }),
            ),
            (
                "EquipConfig",
                serde_json::json!({"2": {"_iID": 2, "_kBasicAttribute": [[103, 20]]}}),
            ),
            (
                "EquipGridConfig",
                serde_json::json!({
                    "3": {"_iID": 3, "_iGridCategory": 1, "_kSocketOpen1": 3,
                        "_kSocketOpen2": 3},
                    "8": {"_iID": 8, "_iGridCategory": 3, "_kSocketOpen1": 3}
                }),
            ),
            (
                "CardConfig",
                serde_json::json!({"1": {"_iID": 1, "_iCardID": 700, "_iTier": 0,
                    "_kBasicAttribute": [[103, 3]], "_iPower": 9},
                    "2": {"_iID": 2, "_iCardID": 702, "_iTier": 0,
                        "_kBasicAttribute": [[103, 3]], "_iPower": 9},
                    "3": {"_iID": 3, "_iCardID": 703, "_iTier": 0,
                        "_kBasicAttribute": [[103, 5]], "_iPower": 9}}),
            ),
            (
                "CardUpgradeConfig",
                serde_json::json!({"1": {"_iID": 1, "_iLevel": 0, "_iParts": 3,
                    "_iQuality": 1, "_iAttr": [[103, 2]], "_iPower": 2}}),
            ),
            (
                "BackpackConfig",
                serde_json::json!({"2": {"_iID": 2, "_iTabCapacity": 60, "_iTabContent": [5]},
                    "3": {"_iID": 3, "_iTabCapacity": 60}}),
            ),
            (
                "LC_ConditionList",
                serde_json::json!({"3": {"_iID": 3, "m_kSubConditionList": []}}),
            ),
            (
                "AttributeConfig",
                serde_json::json!({"103": {"_iID": 103, "_iPreAttri": 103,
                    "_iCalculateType": 1, "_iDataType": 0}}),
            ),
        ] {
            std::fs::write(
                root.join(format!("data/config/{table}.json")),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        let data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
            root.join("data"),
        ))));
        let (mut state, _) = checkpoint_state(roles.clone(), data.clone()).await;
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        let mut first_gear = card_item(1, 620, 1, 0, 1);
        first_gear.attrs.insert(3, 1);
        let mut second_gear = card_item(3, 621, 1, 0, 1);
        second_gear.attrs.insert(3, 1);
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .items = vec![
            first_gear,
            card_item(2, 700, 3, 0, 1),
            second_gear,
            card_item(4, 702, 3, 0, 1),
            card_item(5, 703, 3, 0, 1),
        ];
        let plans = &mut state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .card_plans;
        plans.storage_plans.insert(1, Default::default());
        plans.storage_plans.insert(2, Default::default());
        state.rebuild_player_properties(1);
        let base = property_value(
            &state.sessions[&1].role.as_ref().unwrap().properties,
            attr::ATK,
        );
        let equip = |guid| {
            EquipItemOprReq {
                opr: EquipItemOprType::EquipOprTypeEquip as i32,
                pos: EquipPosType::Armor as i32,
                item_guid: guid,
            }
            .encode_to_vec()
        };
        state.equip_item(1, &equip(1)).await.unwrap();
        assert_eq!(
            property_value(
                &state.sessions[&1].role.as_ref().unwrap().properties,
                attr::ATK
            ),
            base + 20
        );
        state
            .insert_card(
                1,
                &EquipmentCardInsertReq {
                    equip_pos: 3,
                    card_guid: 2,
                    slot_index: 1,
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        let card = state.sessions[&1]
            .role
            .as_ref()
            .unwrap()
            .items
            .iter()
            .find(|item| item.guid == 2)
            .unwrap()
            .clone();
        assert_eq!(card.grid, -31);
        assert_eq!(
            property_value(
                &state.sessions[&1].role.as_ref().unwrap().properties,
                attr::ATK
            ),
            base + 25
        );
        assert_eq!(
            compute_power(
                data.data(),
                &state.sessions[&1].role.as_ref().unwrap().row,
                &state.sessions[&1].role.as_ref().unwrap().items,
                &state.sessions[&1].role.as_ref().unwrap().equip_levels,
                &Default::default(),
                false
            )
            .package
            .card_fill_in_equip_score,
            Some(power_unit(11))
        );

        state
            .equip_item(
                1,
                &EquipItemOprReq {
                    opr: EquipItemOprType::EquipOprTypeUnEquip as i32,
                    pos: 3,
                    item_guid: 1,
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        assert!(state.sessions[&1]
            .role
            .as_ref()
            .unwrap()
            .items
            .iter()
            .any(|item| item.guid == 2 && item.grid == -31));
        assert_eq!(
            property_value(
                &state.sessions[&1].role.as_ref().unwrap().properties,
                attr::ATK
            ),
            base
        );
        state.equip_item(1, &equip(3)).await.unwrap();
        assert_eq!(
            property_value(
                &state.sessions[&1].role.as_ref().unwrap().properties,
                attr::ATK
            ),
            base + 25
        );

        let mut levels = state.sessions[&1]
            .role
            .as_ref()
            .unwrap()
            .equip_levels
            .clone();
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .items
            .iter_mut()
            .find(|item| item.guid == 1)
            .unwrap()
            .pack = 2;
        levels.equip_plans.insert(
            1,
            ro3_db::EquipPlan {
                items_equip_grid: [(3, 1)].into(),
                plan_name: "First".into(),
            },
        );
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .equip_levels = levels;
        state
            .switch_equipment_plan(1, &EquipSwitchPlanReq { target_index: 1 }.encode_to_vec())
            .await
            .unwrap();
        assert!(state.sessions[&1]
            .role
            .as_ref()
            .unwrap()
            .items
            .iter()
            .any(|item| item.guid == 1 && item.grid == 3));
        assert_eq!(
            property_value(
                &state.sessions[&1].role.as_ref().unwrap().properties,
                attr::ATK
            ),
            base + 25
        );
        assert!(state.sessions[&1]
            .role
            .as_ref()
            .unwrap()
            .items
            .iter()
            .any(|item| item.guid == 3 && item.grid == 0));

        state
            .rename_card_plan(
                1,
                &StorageholeChangeNameReq {
                    target_index: 1,
                    name: "Cards".into(),
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        state
            .switch_card_plan(1, &CardSwitchPlanReq { target_index: 2 }.encode_to_vec())
            .await
            .unwrap();
        assert_eq!(
            state.sessions[&1]
                .role
                .as_ref()
                .unwrap()
                .items
                .iter()
                .find(|item| item.guid == 2)
                .unwrap()
                .grid,
            0
        );
        assert_eq!(
            property_value(
                &state.sessions[&1].role.as_ref().unwrap().properties,
                attr::ATK
            ),
            base + 20
        );
        state
            .switch_card_plan(1, &CardSwitchPlanReq { target_index: 1 }.encode_to_vec())
            .await
            .unwrap();
        assert_eq!(
            property_value(
                &state.sessions[&1].role.as_ref().unwrap().properties,
                attr::ATK
            ),
            base + 25
        );
        assert!(roles
            .load_items(role_id)
            .await
            .unwrap()
            .iter()
            .any(|item| item.guid == 2 && item.grid == -31));

        state
            .remove_card(
                1,
                &EquipmentCardRemoveReq {
                    equip_pos: 3,
                    slot_index: 1,
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        assert_eq!(
            property_value(
                &state.sessions[&1].role.as_ref().unwrap().properties,
                attr::ATK
            ),
            base + 20
        );
        assert!(roles
            .load_items(role_id)
            .await
            .unwrap()
            .iter()
            .any(|item| item.guid == 2 && item.grid == 0));

        state
            .insert_card(
                1,
                &EquipmentCardInsertReq {
                    equip_pos: 3,
                    card_guid: 4,
                    slot_index: 1,
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        assert_eq!(
            property_value(
                &state.sessions[&1].role.as_ref().unwrap().properties,
                attr::ATK
            ),
            base + 25
        );
        state
            .insert_card(
                1,
                &EquipmentCardInsertReq {
                    equip_pos: 3,
                    card_guid: 5,
                    slot_index: 2,
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        assert!(
            state.sessions[&1]
                .role
                .as_ref()
                .unwrap()
                .items
                .iter()
                .any(|item| item.guid == 5 && item.grid == -32),
            "{:?}",
            state.sessions[&1]
                .role
                .as_ref()
                .unwrap()
                .items
                .iter()
                .map(|item| (item.guid, item.entry, item.grid))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            cards::attributes(
                data.data(),
                state.sessions[&1].role.as_ref().unwrap().row.career,
                &state.sessions[&1].role.as_ref().unwrap().items,
            ),
            vec![(103, 3.0), (103, 2.0), (103, 5.0), (103, 2.0)]
        );
        assert_eq!(
            property_value(
                &state.sessions[&1].role.as_ref().unwrap().properties,
                attr::ATK
            ),
            base + 32
        );
        state
            .transfer_card(
                1,
                &EquipmentCardTransferReq {
                    src_equip_pos: 3,
                    src_equip_slot: 1,
                    dest_equip_pos: 3,
                    dest_equip_slot: 2,
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        assert_eq!(
            property_value(
                &state.sessions[&1].role.as_ref().unwrap().properties,
                attr::ATK
            ),
            base + 32
        );
        assert!(state.sessions[&1]
            .role
            .as_ref()
            .unwrap()
            .items
            .iter()
            .any(|item| item.guid == 4 && item.grid == -32));
        assert!(state.sessions[&1]
            .role
            .as_ref()
            .unwrap()
            .items
            .iter()
            .any(|item| item.guid == 5 && item.grid == -31));
        state
            .remove_card(
                1,
                &EquipmentCardRemoveReq {
                    equip_pos: 3,
                    slot_index: 1,
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        assert_eq!(
            property_value(
                &state.sessions[&1].role.as_ref().unwrap().properties,
                attr::ATK
            ),
            base + 25
        );
        assert_eq!(
            compute_power(
                data.data(),
                &state.sessions[&1].role.as_ref().unwrap().row,
                &state.sessions[&1].role.as_ref().unwrap().items,
                &state.sessions[&1].role.as_ref().unwrap().equip_levels,
                &Default::default(),
                false
            )
            .package
            .card_fill_in_equip_score,
            Some(power_unit(11))
        );
        state
            .remove_card(
                1,
                &EquipmentCardRemoveReq {
                    equip_pos: 3,
                    slot_index: 2,
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        assert_eq!(
            property_value(
                &state.sessions[&1].role.as_ref().unwrap().properties,
                attr::ATK
            ),
            base + 20
        );
        let saved = roles.load_items(role_id).await.unwrap();
        assert!(saved.iter().any(|item| item.guid == 4 && item.grid == 0));
        assert!(saved.iter().any(|item| item.guid == 5 && item.grid == 0));
    }

    #[test]
    fn card_plans_capture_switch_exact_copies_and_publish_power() {
        let root = std::env::temp_dir().join(format!(
            "ro3-card-plans-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config/ItemConfig.json"),
            r#"{"620":{"_iID":620,"_iType":5,"_iEquipPart":4},
                "700":{"_iID":700,"_iType":4,"_iSubType":400,"_iCardPart":3,"_iQuality":1,"_iStackLimit":5,"_iIfSameCard":1},
                "701":{"_iID":701,"_iType":4,"_iSubType":400,"_iCardPart":3,"_iQuality":1,"_iStackLimit":5},
                "703":{"_iID":703,"_iType":4,"_iSubType":400,"_iCardPart":7,"_iQuality":1},
                "704":{"_iID":704,"_iType":4,"_iSubType":400,"_iCardPart":3,"_iQuality":1}}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("config/EquipGridConfig.json"),
            r#"{"3":{"_iID":3,"_iGridCategory":1,"_kSocketOpen1":1,"_kSocketOpen2":1},
                "8":{"_iID":8,"_iGridCategory":3,"_kSocketOpen1":1}}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("config/LC_ConditionList.json"),
            r#"{"1":{"_iID":1,"m_kSubConditionList":[]}}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("config/PublicParamConfig.json"),
            r#"{"SchemeNum":5,"SchemeNameNumMax":8}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("config/CardConfig.json"),
            r#"{"1":{"_iID":1,"_iCardID":700,"_iTier":1,"_iPower":7,"_iFlashPower":11},
                "2":{"_iID":2,"_iCardID":703,"_iTier":0,"_iPower":3},
                "3":{"_iID":3,"_iCardID":701,"_iTier":0,"_iPower":5}}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("config/CardUpgradeConfig.json"),
            r#"{"1":{"_iID":1,"_iLevel":0,"_iParts":3,"_iQuality":1,"_iPower":2}}"#,
        )
        .unwrap();
        let data = ro3_data::GameData::load(&root);
        let mut role = card_role();
        let mut old = card_item(1, 700, 3, -31, 1);
        old.attrs.insert(502, 1);
        role.items = vec![
            old,
            card_item(2, 701, 3, 0, 2),
            card_item(3, 703, 3, 0, 1),
            card_item(4, 700, 3, 0, 1),
            card_item(5, 620, 2, 3, 1),
        ];
        role.items[3].attrs.insert(502, 1);
        let plans = cards::plans::new_plans(&data, &role.items);
        assert_eq!(plans.current_plan, 1);
        assert!(plans.inited);
        assert_eq!(plans.storage_plans.len(), 5);
        assert_eq!(plans.storage_plans[&2].plan_name, "Plan 2");
        assert_eq!(
            plans.storage_plans[&2].card_info[&1].card_slot_info[&1].item_id,
            0
        );
        assert_eq!(
            plans.storage_plans[&1].card_info[&3].card_slot_info[&1].item_id,
            700
        );
        role.card_plans = plans;
        let no_op = cards::plans::switch_plan(&data, &role, 1, 0).unwrap();
        assert_eq!(no_op.0, role.items);
        assert_eq!(no_op.1, role.card_plans);
        assert_eq!(
            cards::plans::switch_plan(&data, &role, 99, 0).unwrap_err(),
            82
        );

        let choice = |entry, expire| ro3_proto::romsg::DbSlotItemInfo {
            item_id: i64::from(entry),
            item_bind_info: Some(ro3_proto::romsg::ItemBindInfo {
                expire_time_stamp: expire,
                ..Default::default()
            }),
            ..Default::default()
        };
        let target = role.card_plans.storage_plans.get_mut(&2).unwrap();
        target.card_info.clear();
        target.card_info.insert(
            3,
            ro3_proto::romsg::DbInsertCardInfo {
                card_slot_info: HashMap::from([
                    (1, choice(701, 0)),
                    // Missing copy leaves this socket empty.
                    (2, choice(704, 0)),
                ]),
            },
        );
        target.card_info.insert(
            8,
            ro3_proto::romsg::DbInsertCardInfo {
                card_slot_info: HashMap::from([(1, choice(703, 0))]),
            },
        );
        assert_eq!(cards::address_error(&data, 3, 1), 0);
        assert_eq!(cards::address_error(&data, 3, 2), 0);
        assert_eq!(cards::address_error(&data, 8, 1), 0);
        assert_eq!(cards::socket_error(&data, &role, 3, 1, 0), 0);
        assert_eq!(cards::socket_error(&data, &role, 3, 2, 0), 0);
        assert_eq!(cards::socket_error(&data, &role, 8, 1, 0), 0);
        assert!(cards::fits_grid(&data, &role, 701, 3));
        assert!(cards::fits_grid(&data, &role, 704, 3));
        assert!(cards::fits_grid(&data, &role, 703, 8));
        let (items, plans) = cards::plans::switch_plan(&data, &role, 2, 0).unwrap();
        assert_eq!(plans.current_plan, 2);
        assert_eq!(
            plans.storage_plans[&1].card_info[&3].card_slot_info[&1].item_id,
            700
        );
        assert_eq!(
            plans.storage_plans[&2].card_info[&3].card_slot_info.len(),
            1
        );
        assert_eq!(
            plans.storage_plans[&2].card_info[&3].card_slot_info[&1].item_id,
            701
        );
        let inserted = items.iter().find(|item| item.grid == -31).unwrap();
        assert_eq!(inserted.entry, 701);
        assert_eq!(inserted.stack, 1);
        assert!(items
            .iter()
            .any(|item| item.entry == 701 && item.grid == 0 && item.stack == 1));
        assert!(items
            .iter()
            .any(|item| item.guid == 4 && item.stack == 2 && item.grid == 0));
        assert!(!items.iter().any(|item| item.grid == -32));
        assert!(items.iter().any(|item| item.grid == -81));

        role.items = items;
        role.card_plans = plans;
        let sync = cards::plans::snapshot(&data, &role.items, &role.card_plans, 7);
        assert_eq!(sync.version, 7);
        assert!(sync.sync_all_mark);
        assert_eq!(sync.current_plan, Some(2));
        let current = match sync.storage_plans[&2].value.as_ref().unwrap() {
            ro3_proto::romsg::db_storage_hole_info_increment::storage_plans_field_increment::Value::All(plan) => plan,
            _ => panic!("full current plan"),
        };
        let inactive = match sync.storage_plans[&1].value.as_ref().unwrap() {
            ro3_proto::romsg::db_storage_hole_info_increment::storage_plans_field_increment::Value::All(plan) => plan,
            _ => panic!("full inactive plan"),
        };
        assert_eq!(current.power.unwrap().normal_power, 10);
        assert_eq!(inactive.power.unwrap().normal_power, 7);
        let stored = cards::plans::storage_blob(role.card_plans.clone());
        let decoded = DbStorageHoleInfo::decode(stored.as_slice()).unwrap();
        assert!(decoded
            .storage_plans
            .values()
            .all(|plan| plan.power.is_none()));

        // A sealed target address fails the whole switch before any state is staged.
        role.card_plans
            .storage_plans
            .get_mut(&1)
            .unwrap()
            .card_info
            .insert(
                3,
                ro3_proto::romsg::DbInsertCardInfo {
                    card_slot_info: HashMap::from([(3, choice(701, 0))]),
                },
            );
        assert_eq!(
            cards::plans::switch_plan(&data, &role, 1, 0).unwrap_err(),
            654
        );

        // Exact expiry is part of saved identity; a mismatched copy is not selected.
        role.card_plans
            .storage_plans
            .get_mut(&1)
            .unwrap()
            .card_info
            .clear();
        role.card_plans
            .storage_plans
            .get_mut(&1)
            .unwrap()
            .card_info
            .insert(
                8,
                ro3_proto::romsg::DbInsertCardInfo {
                    card_slot_info: HashMap::from([(1, choice(703, 99))]),
                },
            );
        let (items, plans) = cards::plans::switch_plan(&data, &role, 1, 0).unwrap();
        assert!(!items.iter().any(|item| item.grid < 0));
        assert_eq!(
            plans.storage_plans[&1].card_info[&1].card_slot_info[&1].item_id,
            0
        );

        // Same-name cards conflict during placement: the first copy is socketed and the
        // second requested slot is omitted from the captured target layout.
        role.items = items;
        role.card_plans = plans;
        let mut duplicate = choice(700, 0);
        duplicate.star_level = 1;
        role.card_plans
            .storage_plans
            .get_mut(&2)
            .unwrap()
            .card_info
            .clear();
        role.card_plans
            .storage_plans
            .get_mut(&2)
            .unwrap()
            .card_info
            .insert(
                3,
                ro3_proto::romsg::DbInsertCardInfo {
                    card_slot_info: HashMap::from([(1, duplicate), (2, duplicate)]),
                },
            );
        let (items, plans) = cards::plans::switch_plan(&data, &role, 2, 0).unwrap();
        assert_eq!(items.iter().filter(|item| item.grid == -31).count(), 1);
        assert!(!items.iter().any(|item| item.grid == -32));
        assert_eq!(
            plans.storage_plans[&2].card_info[&3].card_slot_info.len(),
            1
        );

        let mut broken = role.card_plans.clone();
        broken.current_plan = 99;
        assert!(cards::plans::repair_current(&mut broken));
        assert_eq!(broken.current_plan, 1);
        assert!(!cards::plans::repair_current(&mut broken));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn equipment_plans_validate_two_handed_repeats_and_prune_deleted_instances() {
        let root = std::env::temp_dir().join(format!(
            "ro3-equipment-plans-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config/ItemConfig.json"),
            r#"{"620":{"_iID":620,"_iType":5,"_iEquipPart":1},
                "605":{"_iID":605,"_iType":5,"_iEquipPart":4},
                "606":{"_iID":606,"_iType":5,"_iEquipPart":3}}"#,
        )
        .unwrap();
        let data = ro3_data::GameData::load(&root);
        let role = RoleInWorld {
            row: test_role_row(),
            scene: 10111,
            scene_generation: 1,
            instance_id: 0,
            pos: [0.0; 3],
            face: 0.0,
            scene_loading: false,
            scene_loading_deadline_ms: 0,
            scene_recovery_required: false,
            checkpoint: Checkpoint {
                id: 1,
                revision: 0,
                scene: 10111,
                pos: [0.0; 3],
                face: 0.0,
            },
            dirty: false,
            last_save: std::time::Instant::now(),
            retry_after: None,
            properties: Vec::new(),
            speed_cm: 0,
            allowance: Default::default(),
            walk_hold_until_ms: 0,
            walk_hold_cast_id: 0,
            hp: 0,
            sp: 0,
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
            card_plans: DbStorageHoleInfo {
                current_plan: 1,
                inited: true,
                ..Default::default()
            },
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
        let item = |guid, entry| ItemRow {
            guid,
            entry,
            stack: 1,
            pack: 2,
            sort: guid,
            expire_tm: 0,
            is_locked: false,
            bind_type: 0,
            bind_expire: 0,
            grid: 0,
            attrs: Default::default(),
            enchantments: Default::default(),
        };
        let weapon = item(1, 620);
        let armor = item(2, 605);
        let off_hand = item(3, 606);
        let items = [weapon, armor, off_hand];
        let mut plan = ro3_db::EquipPlan {
            items_equip_grid: [(1, 1), (2, 1)].into(),
            ..Default::default()
        };
        assert_eq!(
            equipment_plan_placements(&data, &plan, &items, &role).unwrap(),
            [(1, 1)].into()
        );
        plan.items_equip_grid.insert(3, 2);
        let placed = equipment_plan_placements(&data, &plan, &items, &role).unwrap();
        assert_eq!(placed, std::collections::BTreeMap::from([(1, 1), (2, 3)]));
        plan.items_equip_grid.insert(2, 3);
        assert_eq!(
            equipment_plan_placements(&data, &plan, &items, &role).unwrap_err(),
            ERROR_EQUIP_SLOT
        );
        plan.items_equip_grid.remove(&2);
        plan.items_equip_grid.insert(3, 1);
        assert_eq!(
            equipment_plan_placements(&data, &plan, &items, &role).unwrap_err(),
            ERROR_EQUIP_SLOT
        );
        plan.items_equip_grid.clear();
        plan.items_equip_grid.insert(4, 2);
        assert_eq!(
            equipment_plan_placements(&data, &plan, &items, &role).unwrap_err(),
            ERROR_EQUIP_SLOT
        );
        plan.items_equip_grid.clear();
        plan.items_equip_grid.insert(1, 99);
        assert_eq!(
            equipment_plan_placements(&data, &plan, &items, &role).unwrap_err(),
            ERROR_ITEM_MISSING
        );
        plan.items_equip_grid.clear();
        plan.items_equip_grid.insert(1, 4);
        assert_eq!(
            equipment_plan_placements(&data, &plan, &[item(4, 999)], &role).unwrap_err(),
            ERROR_NOT_EQUIPMENT
        );

        let mut worn = items[1].clone();
        worn.grid = 3;
        let mut levels = ro3_db::EquipLevels {
            current_equip_plan: 9,
            ..Default::default()
        };
        levels.equip_plans.insert(
            1,
            ro3_db::EquipPlan {
                items_equip_grid: [(1, 99), (3, 2)].into(),
                plan_name: "Keep".into(),
            },
        );
        assert!(initialize_equip_plans(
            &data,
            &mut levels,
            std::slice::from_ref(&worn)
        ));
        assert_eq!(levels.current_equip_plan, 0);
        assert_eq!(levels.equip_plans.len(), EQUIP_PLAN_COUNT as usize);
        assert_eq!(levels.equip_plans[&1].plan_name, "Keep");
        assert_eq!(levels.equip_plans[&1].items_equip_grid, [(3, 2)].into());
        assert_eq!(levels.equip_plans[&0].items_equip_grid, [(3, 2)].into());
        assert!(levels.inited);
        assert!(!initialize_equip_plans(
            &data,
            &mut levels,
            std::slice::from_ref(&worn)
        ));
        let mut weapon = items[0].clone();
        weapon.grid = 1;
        assert!(initialize_equip_plans(
            &data,
            &mut levels,
            std::slice::from_ref(&weapon)
        ));
        assert_eq!(
            levels.equip_plans[&0].items_equip_grid,
            [(1, 1), (2, 1)].into()
        );
        levels
            .equip_plans
            .get_mut(&1)
            .unwrap()
            .items_equip_grid
            .insert(1, 99);
        assert!(prune_equipment_plans(
            &mut levels,
            std::slice::from_ref(&weapon)
        ));
        assert!(!levels.equip_plans[&1].items_equip_grid.contains_key(&1));
        assert!(!prune_equipment_plans(
            &mut levels,
            std::slice::from_ref(&weapon)
        ));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn player_power_combines_base_stats_and_worn_rank_and_keeps_history() {
        let root = std::env::temp_dir().join(format!(
            "ro3-power-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("config")).unwrap();
        for (table, value) in [
            (
                "BaseLvConfig",
                serde_json::json!({"1": {"_iID": 1, "_iPower": 120}}),
            ),
            (
                "AttributeConfig",
                serde_json::json!({
                    "1": {"_iID": 1, "_iPower": 2},
                    "2": {"_iID": 2, "_iPower": 0.5},
                    "3": {"_iID": 3, "_iPower": 0.5},
                    "101": {"_iID": 101, "_iPower": 2}
                }),
            ),
            (
                "ItemConfig",
                serde_json::json!({"605": {"_iID": 605, "_iType": 5, "_iEquipPart": 4, "_iEquipId": 1},
                    "620": {"_iID": 620, "_iType": 5, "_iEquipPart": 1, "_iEquipId": 1}}),
            ),
            (
                "EquipConfig",
                serde_json::json!({"1": {"_iID": 1, "_iPower": 30}}),
            ),
            (
                "Enchantment",
                serde_json::json!({"7001": {"_iID": 7001, "_iPower": 7, "_iSeasonPower": 5}}),
            ),
            (
                "StrengthenTable",
                serde_json::json!({
                    "1": {"_iEquipType": 3, "_iStrengthenInterval": 1, "_iLev": 1, "_iPower": 40, "_kDeplete": [[7, 2]], "_kAttr": [[101, 5]]},
                    "2": {"_iEquipType": 3, "_iStrengthenInterval": 2, "_iLev": 1, "_iPower": 70, "_kDeplete": [[7, 3]], "_kAttr": [[101, 9]]}
                }),
            ),
            (
                "RefiningTable",
                serde_json::json!({
                    "1": {"_iEquipType": 3, "_iRefiningInterval": 1, "_iLev": 1, "_iPower": 50, "_iSuccess": 10000, "_kDeplete": [[7, 4]], "_kAttr": [[101, 7]]},
                    "2": {"_iEquipType": 3, "_iRefiningInterval": 2, "_iLev": 1, "_iPower": 80, "_iSuccess": 0, "_iSuccessNum": 250, "_iDemote": 5000, "_kDeplete": [[7, 5]], "_kBlessingDeplete01": [501, 1], "_kBlessingDeplete02": [502, 1, 5000], "_kAttr": [[101, 11]]},
                    "3": {"_iEquipType": 4, "_iRefiningInterval": 1, "_iLev": 1, "_iPower": 10, "_iSuccess": 10000, "_iSafeLev": 1},
                    "4": {"_iEquipType": 4, "_iRefiningInterval": 2, "_iLev": 1, "_iPower": 20, "_iSuccess": 0, "_iSuccessNum": 250, "_iDemote": 5000}
                }),
            ),
            (
                "StrengthenEffectTable",
                serde_json::json!({"1": {"_iEffectLev": 1, "_iPower": 20, "_kRequest": [1, 1], "_kEffect": [[101, 3]]}}),
            ),
            (
                "RefiningEffectTable",
                serde_json::json!({"2": {"_iEffectLev": 2, "_iPower": 30, "_kRequest": [1, 1], "_kEffect": [[101, 4]]}}),
            ),
        ] {
            std::fs::write(
                root.join(format!("config/{table}.json")),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        let data = ro3_data::GameData::load(&root);
        let mut role = test_role_row();
        role.stats = [2, 2, 2, 1, 1, 1];
        assert_eq!(stat_point_power(&data, role.stats), 3); // 1×2 + 1×0.5 + 1×0.5.
        role.stats = [6, 1, 1, 1, 1, 1];
        let worn = ItemRow {
            guid: 1,
            entry: 605,
            stack: 1,
            pack: 2,
            sort: 1,
            expire_tm: 0,
            is_locked: false,
            bind_type: 0,
            bind_expire: 0,
            grid: 3,
            attrs: [(3, 1), (30, 101), (60, 50)].into(),
            enchantments: Default::default(),
        };
        let mut bag = worn.clone();
        bag.grid = 0;
        let power = compute_power(
            &data,
            &role,
            std::slice::from_ref(&worn),
            &ro3_db::EquipLevels::default(),
            &Default::default(),
            false,
        );
        assert_eq!(power.current, power_unit(260)); // 120 base + 10 points + 100 rating + 30 rank.
        assert_eq!(power.history, power.current);
        assert_eq!(power.package.level_up_add_point_score, Some(power_unit(10)));
        assert_eq!(power.package.equip_rank_score, Some(power_unit(130)));
        assert_eq!(
            compute_power(
                &data,
                &role,
                &[bag.clone()],
                &ro3_db::EquipLevels::default(),
                &Default::default(),
                false
            )
            .current,
            power_unit(130)
        );

        let mut enchanted = worn.clone();
        enchanted.enchantments = [(
            7001,
            ro3_db::ItemEnchantment {
                attr: [(1, 2)].into(),
                get_time: 10,
            },
        )]
        .into();
        let power = compute_power(
            &data,
            &role,
            std::slice::from_ref(&enchanted),
            &ro3_db::EquipLevels::default(),
            &Default::default(),
            false,
        );
        assert_eq!(power.current.normal_power, 267);
        assert_eq!(power.current.season_power, 5);
        assert_eq!(power.history.normal_power, 267);
        assert_eq!(power.history.season_power, 5);
        assert_eq!(power.package.equip_rank_score.unwrap().normal_power, 137);
        assert_eq!(power.package.equip_rank_score.unwrap().season_power, 5);
        let mut bag_enchanted = enchanted;
        bag_enchanted.grid = 0;
        assert_eq!(
            compute_power(
                &data,
                &role,
                &[bag_enchanted],
                &ro3_db::EquipLevels::default(),
                &Default::default(),
                false
            )
            .current
            .normal_power,
            130
        );

        let mut levels = ro3_db::EquipLevels::default();
        let (planned, costs) = strengthen_plan(&data, &levels, 3, 2, 1).unwrap();
        assert_eq!(planned.strength.get(&3), Some(&2));
        assert_eq!(costs, vec![(7, 2), (7, 3)]);
        assert_eq!(
            strengthen_plan(&data, &levels, 3, 1, 0).unwrap_err(),
            ERROR_STRENGTHEN_PARAMETER
        );
        assert_eq!(
            strengthen_plan(&data, &levels, 4, 1, 1).unwrap_err(),
            ERROR_STRENGTHEN_PARAMETER
        );
        levels = planned;
        let success = refine_plan(&data, &levels, 3, 1, &[], 0, 0).unwrap();
        assert!(success.success);
        assert_eq!(success.levels.refine.get(&3), Some(&1));
        assert_eq!(success.costs, vec![(7, 4)]);
        levels = success.levels;
        levels.luck.insert(3, 100);
        let failed = refine_plan(&data, &levels, 3, 1, &[], 100, 0).unwrap();
        assert!(!failed.success);
        assert_eq!(failed.levels.refine.get(&3), Some(&0));
        assert_eq!(failed.levels.luck.get(&3), Some(&350));
        let guard = RefineItemHelperStruct {
            item_entry: 501,
            item_count: 1,
            ..Default::default()
        };
        let protected =
            refine_plan(&data, &levels, 3, 1, std::slice::from_ref(&guard), 100, 0).unwrap();
        assert!(protected.protect);
        assert_eq!(protected.levels.refine.get(&3), Some(&1));
        assert_eq!(protected.levels.luck.get(&3), Some(&350));
        let lucky = RefineItemHelperStruct {
            item_entry: 502,
            item_count: 1,
            ..Default::default()
        };
        let boosted = refine_plan(&data, &levels, 3, 1, &[lucky], 4_999, 0).unwrap();
        assert!(boosted.success);
        assert_eq!(boosted.bonus, 5_000);
        assert!(!boosted.levels.luck.contains_key(&3));
        assert_eq!(
            refine_plan(
                &data,
                &levels,
                3,
                1,
                &[RefineItemHelperStruct {
                    item_entry: 999,
                    item_count: 1,
                    ..Default::default()
                }],
                0,
                0,
            )
            .unwrap_err(),
            ERROR_REFINE_PARAMETER
        );
        let safe = refine_plan(&data, &ro3_db::EquipLevels::default(), 3, 1, &[], 0, 0).unwrap();
        assert!(safe.success); // level 1 is deterministic in this fixture.
        assert_eq!(safe.levels.refine.get(&3), Some(&1));
        let mut safe_levels = ro3_db::EquipLevels::default();
        safe_levels.refine.insert(4, 1);
        let safe_failure = refine_plan(&data, &safe_levels, 4, 1, &[], 0, 0).unwrap();
        assert!(!safe_failure.success);
        assert_eq!(safe_failure.levels.refine.get(&4), Some(&1));
        assert!(!safe_failure.levels.luck.contains_key(&4));

        levels.refine.insert(3, 1);
        levels.craft_info.insert(
            3001,
            ro3_db::EquipCraftInfo {
                rank: 3,
                equip_type: 1,
                orange_guarantee: 1,
                red_guarantee: 2,
                craft_count: 3,
            },
        );
        levels.craft_rank_count.insert(3, 3);
        let progressed = compute_power(
            &data,
            &role,
            std::slice::from_ref(&worn),
            &levels,
            &Default::default(),
            false,
        );
        assert_eq!(progressed.current, power_unit(430));
        assert_eq!(
            progressed.package.equip_strengthen_score,
            Some(power_unit(90))
        );
        assert_eq!(progressed.package.equip_refine_score, Some(power_unit(80)));
        // A saved plan counts pieces from any bag tab, but resonance belongs to the
        // currently worn set, not to the hypothetical placements.
        let mut planned_item = worn.clone();
        planned_item.pack = 1;
        planned_item.grid = 0;
        let planned = DbEquipPlan {
            items_equip_grid: [(3, planned_item.guid)].into(),
            ..Default::default()
        };
        assert_eq!(
            equipment_plan_power(
                &data,
                std::slice::from_ref(&planned_item),
                &levels,
                &planned
            ),
            power_unit(250)
        );
        assert_eq!(
            equipment_plan_power(&data, std::slice::from_ref(&worn), &levels, &planned),
            power_unit(300)
        );
        // A two-handed repeat in grid 2 is neither another item nor another progression grid.
        planned_item.entry = 620;
        let repeat = DbEquipPlan {
            items_equip_grid: [(1, planned_item.guid), (2, planned_item.guid)].into(),
            ..Default::default()
        };
        levels.strength.insert(1, 2);
        levels.strength.insert(2, 2);
        assert_eq!(
            equipment_plan_power(&data, &[planned_item], &levels, &repeat),
            power_unit(130)
        );
        let attrs = equipment_progression_attributes(&data, std::slice::from_ref(&worn), &levels);
        assert_eq!(attrs, vec![(101, 9.0), (101, 7.0), (101, 3.0), (101, 4.0)]);
        let raw = ro3_data::stats::own_attributes_with_split(
            &data,
            role.career,
            role.level,
            role.stats,
            &[],
            &attrs,
        );
        assert_eq!(raw.get(&101), Some(&23.0));
        let with_equipment = ro3_data::stats::own_attributes_with_split(
            &data,
            role.career,
            role.level,
            role.stats,
            &[(101, 50.0)],
            &attrs,
        );
        assert_eq!(with_equipment.get(&101), Some(&73.0));
        let sync = equip_increment(&data, std::slice::from_ref(&worn), &levels, 0, 1);
        assert_eq!(sync.refine_effect_lv, Some(2));
        let mut plans = ro3_db::EquipLevels::default();
        assert!(initialize_equip_plans(
            &data,
            &mut plans,
            std::slice::from_ref(&worn)
        ));
        assert_eq!(plans.equip_plans.len(), EQUIP_PLAN_COUNT as usize);
        assert_eq!(
            plans.equip_plans[&0].items_equip_grid.get(&3),
            Some(&worn.guid)
        );
        plans.equip_plans.get_mut(&0).unwrap().plan_name = "First".into();
        let plan_sync = equip_increment(&data, std::slice::from_ref(&worn), &plans, 0, 2);
        assert_eq!(plan_sync.current_equip_plan, Some(0));
        assert_eq!(plan_sync.inited, Some(true));
        assert_eq!(plan_sync.equip_plans.len(), EQUIP_PLAN_COUNT as usize);
        assert!(matches!(
            &plan_sync.equip_plans[&0].value,
            Some(db_equip_info_increment::equip_plans_field_increment::Value::All(plan))
                if plan.plan_name == "First" && plan.items_equip_grid.get(&3) == Some(&1)
                    && plan.power == Some(power_unit(130))
        ));
        assert!(matches!(
            &plan_sync.equip_plans[&1].value,
            Some(db_equip_info_increment::equip_plans_field_increment::Value::All(plan))
                if plan.items_equip_grid.is_empty() && plan.power == Some(power_unit(0))
        ));
        assert_eq!(sync.refine_effect_lv, Some(2));
        assert_eq!(sync.items_refine.len(), 7);
        assert_eq!(sync.items_strength.len(), 7);
        assert_eq!(sync.refine_lucky_add.len(), 1);
        let craft_counter = match &sync.craft_info[&3001].value {
            Some(db_equip_info_increment::craft_info_field_increment::Value::All(counter)) => {
                counter
            }
            _ => panic!("full craft counter"),
        };
        assert_eq!((craft_counter.rank, craft_counter.equip_type), (3, 1));
        assert_eq!(
            (craft_counter.orange_guarantee, craft_counter.red_guarantee),
            (1, 2)
        );
        assert_eq!(craft_counter.craft_count, 3);
        assert!(matches!(
            sync.craft_rank_count[&3].value,
            Some(db_equip_info_increment::craft_rank_count_field_increment::Value::All(3))
        ));
        assert!(equipment_progression_attributes(&data, &[bag], &levels).is_empty());
        let record = encode_power_record(&PowerSnapshot {
            current: power_unit(10),
            history: power_unit(500),
            package: PlayerPowerPackage::default(),
        });
        assert_eq!(record.len(), 32);
        role.power_record = Some(record);
        assert_eq!(
            compute_power(
                &data,
                &role,
                &[worn],
                &ro3_db::EquipLevels::default(),
                &Default::default(),
                false
            )
            .history,
            power_unit(500)
        );
        role.power_record = Some(vec![1, 2, 3]);
        assert_eq!(
            compute_power(
                &data,
                &role,
                &[],
                &ro3_db::EquipLevels::default(),
                &Default::default(),
                false
            )
            .history,
            power_unit(130)
        );
        let _ = std::fs::remove_dir_all(root);
    }

    fn test_role_row() -> RoleRow {
        RoleRow {
            id: 9,
            account: "player".into(),
            area: 1,
            name: "Hero".into(),
            sex: 1,
            career: 1000,
            level: 1,
            hair: 3,
            create_time: 0,
            last_login_time: 0,
            scene_entry: 10111,
            pos_x: 156.0,
            pos_y: 0.0,
            pos_z: 192.0,
            face: 0.0,
            settings: None,
            exp: 0,
            job_level: 1,
            job_exp: 0,
            bonus_points: 0,
            stats: [1, 1, 1, 1, 1, 1],
            stat_plans: None,
            auto_decompose: None,
            power_record: None,
            equip_levels: None,
            card_plans: None,
            shop: None,
            season_talent: None,
            new_activity_info: None,
            daily_activity: None,
            stage_rewards: None,
            growth_class: None,
            skill_info: None,
            guild_id: 0,
        }
    }

    #[test]
    fn stat_plans_start_with_five_plans_and_the_earned_budget() {
        let root = std::env::temp_dir().join(format!(
            "ro3-world-plans-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("config")).unwrap();
        let data = ro3_data::GameData::load(&root);
        let role = test_role_row();
        let plans = load_stat_plans(&data, &role);
        assert_eq!(plans.cur_plan_index, 0);
        assert_eq!(plans.all_attr_points, 48);
        assert_eq!(plans.all_plan_base_property.len(), 5);
        for index in 0..5 {
            let plan = plans.all_plan_base_property.get(&index).unwrap();
            assert_eq!(plan_values(plan), [1; 6]);
            assert_eq!(plan.attr_points, 48);
            assert_eq!(plan.used_attr_points, 0);
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_stat_plan_increment_carries_every_plan_as_a_full_value() {
        let root = std::env::temp_dir().join(format!(
            "ro3-world-plan-inc-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("config")).unwrap();
        let data = ro3_data::GameData::load(&root);
        let plans = load_stat_plans(&data, &test_role_row());
        let increment = base_attr_increment(&data, 48, &plans, 3);
        assert_eq!(increment.version, 3);
        assert!(increment.sync_all_mark);
        assert_eq!(increment.cur_plan_index, Some(0));
        assert_eq!(increment.all_attr_points, Some(48));
        assert_eq!(increment.all_plan_base_property.len(), 5);
        let entry = increment.all_plan_base_property.get(&2).unwrap();
        match entry.value.as_ref().unwrap() {
            ro3_proto::romsg::base_attr_info_increment::all_plan_base_property_field_increment::Value::All(plan) => {
                assert_eq!(plan_values(plan), [1; 6]);
                assert_eq!(plan.attr_points, 48);
            }
            _ => panic!("a plan must travel as an `all` value"),
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_base_info_increment_carries_level_and_exp() {
        let mut role = test_role_row();
        role.exp = 12;
        role.job_level = 3;
        role.job_exp = 7;
        let power = PowerSnapshot {
            current: power_unit(123),
            history: power_unit(456),
            package: PlayerPowerPackage::default(),
        };
        let increment = role_base_info_increment(&role, &power, 1);
        assert_eq!(increment.level, Some(1));
        assert_eq!(increment.exp, Some(12));
        assert_eq!(increment.job_level, Some(3));
        assert_eq!(increment.job_exp, Some(7));
        assert!(increment.sync_all_mark);
    }

    #[test]
    fn player_control_masks_gate_item_use_and_appear_in_entity_snapshots() {
        let root = std::env::temp_dir().join(format!(
            "ro3-world-player-control-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config/ItemConfig.json"),
            r#"{"501":{"_iID":501,"_iUseEffect":[[100,1,10,0]]}}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("config/SpecialStatusConfig.json"),
            r#"{"18":{"_iID":18,"_kForbidden":[3,4,5,12],"_iStaggerType":1}}"#,
        )
        .unwrap();
        let data = ro3_data::GameData::load(&root);
        let mut role = RoleInWorld {
            row: test_role_row(),
            scene: 10111,
            scene_generation: 1,
            instance_id: 0,
            pos: [156.0, 0.0, 192.0],
            face: 0.0,
            scene_loading: false,
            scene_loading_deadline_ms: 0,
            scene_recovery_required: false,
            checkpoint: Checkpoint {
                id: 1,
                revision: 0,
                scene: 10111,
                pos: [156.0, 0.0, 192.0],
                face: 0.0,
            },
            dirty: false,
            last_save: std::time::Instant::now(),
            retry_after: None,
            properties: Vec::new(),
            speed_cm: 300,
            allowance: walk::WalkAllowance::default(),
            walk_hold_until_ms: 0,
            walk_hold_cast_id: 0,
            hp: 100,
            sp: 50,
            dead: false,
            revive_deadline_ms: 0,
            next_swing_ms: 0,
            skill_cds: HashMap::new(),
            skill_cd_starts: HashMap::new(),
            skill_mode_cds: HashMap::new(),
            skill_mode_cd_starts: HashMap::new(),
            skills: Default::default(),
            skills_raw: None,
            item_cds: HashMap::new(),
            item_group_cds: HashMap::new(),
            buffs: Vec::new(),
            control: UnitControl::default(),
            stat_plans: BaseAttrInfo::default(),
            auto_decompose: AutoDecomposeSetting::default(),
            equip_levels: ro3_db::EquipLevels::default(),
            card_plans: DbStorageHoleInfo {
                current_plan: 1,
                inited: true,
                ..Default::default()
            },
            talents: Default::default(),
            talent_attributes: Vec::new(),
            new_activity: Default::default(),
            new_activity_raw: None,
            daily_activity: Default::default(),
            daily_epoch: 0,
            weekly_epoch: 0,
            stage_rewards: Default::default(),
            growth_class: Default::default(),
            mvp_info: Default::default(),
            power: PowerSnapshot {
                current: power_unit(0),
                history: power_unit(0),
                package: PlayerPowerPackage::default(),
            },
            items: vec![ItemRow {
                guid: 1,
                entry: 501,
                stack: 2,
                pack: 1,
                sort: 1,
                expire_tm: 0,
                is_locked: false,
                bind_type: 0,
                bind_expire: 0,
                grid: 0,
                attrs: Default::default(),
                enchantments: Default::default(),
            }],
            currency: Vec::new(),
            item_use_times: Default::default(),
            shop: Default::default(),
            appearance: Default::default(),
            growth: Default::default(),
            task_book: None,
        };
        let request = ItemUseReq {
            item_guid: 1,
            item_count: 1,
            ..Default::default()
        };
        assert_eq!(item_use_check(&data, &role, &request, 1_000), 0);
        let control = unit_control(
            &data,
            &[ActiveBuff {
                guid: 900_001,
                config_id: 9016,
                expire_ms: 2_000,
                duration_ms: 1_000,
                pile: 1,
                source_id: 9,
                shield: 0,
                state: 18,
                periodic_source: None,
                cooked_food_attribute: None,
                next_periodic_ms: 0,
            }],
            1_000,
        );
        role.control = control;
        assert_eq!(role.control.status, 1 << 17);
        assert_eq!(role.control.forbidden, 0x81c);
        assert_eq!(role.control.stagger, 2);
        assert_eq!(
            item_use_check(&data, &role, &request, 1_000),
            ERROR_ITEM_USE_FORBIDDEN
        );
        let entity = self_entity(
            &role.row,
            &role.properties,
            role.pos,
            role.face,
            &role.buffs,
            role.control,
            role.dead,
            0,
        );
        assert_eq!(
            entity.obj_state.unwrap().data.unwrap().values,
            vec![1 << 17]
        );
        assert_eq!(entity.obj_forbid.unwrap().data.unwrap().values, vec![0x81c]);
        assert_eq!(entity.obj_stagger.unwrap().stagger_mask, 2);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn scene_clear_rows_require_the_explicit_flag() {
        assert!(row_clears_on_scene(&serde_json::json!({"_iSceneClear": 1})));
        assert!(!row_clears_on_scene(
            &serde_json::json!({"_iSceneClear": 0})
        ));
        assert!(!row_clears_on_scene(
            &serde_json::json!({"_iSceneClear": 2})
        ));
        assert!(!row_clears_on_scene(&serde_json::json!({"_iDeadClear": 1})));
    }

    #[test]
    fn freeze_petrify_sleep_and_lex_aeterna_break_on_positive_hits() {
        let buff = |config_id, state| ActiveBuff {
            guid: 1,
            config_id,
            expire_ms: 10_000,
            duration_ms: 10_000,
            pile: 1,
            source_id: 7,
            shield: 0,
            state,
            periodic_source: None,
            cooked_food_attribute: None,
            next_periodic_ms: 0,
        };
        for (config_id, state) in [
            (902001, 11),
            (902101, 12),
            (902201, 19),
            (1410201, 0),
            (4340301, 12),
        ] {
            assert!(buff_breaks_on_damage(&buff(config_id, state)));
        }
        assert!(!buff_breaks_on_damage(&buff(901601, 18)));
        assert!(!buff_breaks_on_damage(&buff(910001, 0)));
    }

    #[test]
    fn a_refused_walk_moves_the_player_back_with_a_forced_teleport() {
        let message = movement_at(
            9,
            [156.0, 0.0, 192.0],
            45.0,
            MovementTransitionType::MoveTransForceTeleport,
        );
        assert_eq!(message.uid, 9);
        assert_eq!(
            message.trans_type,
            MovementTransitionType::MoveTransForceTeleport as i32
        );
        let info = message.movement_info.unwrap();
        assert_eq!(info.move_type, MovementType::MoveTypeNone as i32);
        assert_eq!(info.pos.unwrap().x, 156.0);
        assert_eq!(info.face, 45.0);
    }

    #[tokio::test]
    async fn disconnect_now_waits_for_queue_capacity_without_blocking_callback() {
        let (tx, mut rx) = mpsc::channel(1);
        let (reply, _wait) = oneshot::channel();
        tx.send(Command::Online { reply }).await.unwrap();
        let world = WorldHandle {
            tx,
            online: Arc::new(AtomicU64::new(0)),
            next_session: Arc::new(AtomicU64::new(1)),
            metrics: Arc::new(WorldMetrics::default()),
            message_metrics: None,
        };
        let context = reconnect::ConnectionContext {
            connection_id: 42,
            generation: 7,
        };
        let callback = tokio::task::spawn_blocking(move || {
            world.disconnect_now(context);
        });
        tokio::time::timeout(Duration::from_secs(1), callback)
            .await
            .unwrap()
            .unwrap();
        let Command::Online { .. } = rx.recv().await.unwrap() else {
            panic!("queue filler must be delivered first");
        };
        let Command::Disconnect { context: delivered } =
            tokio::time::timeout(Duration::from_secs(1), rx.recv())
                .await
                .unwrap()
                .unwrap()
        else {
            panic!("disconnect must be delivered after capacity frees");
        };
        assert_eq!(delivered, context);
    }
}

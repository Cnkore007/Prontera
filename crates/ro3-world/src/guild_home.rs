//! Guild home private-room entry and base projection.

use prost::Message;

use crate::{msg_id, LoopState, ERROR_PARAMETER};

#[derive(Debug, Clone)]
pub(crate) struct GuildHomeInstance {
    pub guild_id: i64,
    pub scene: i64,
}

impl LoopState {
    pub(crate) fn guild_home_scene(&self) -> i64 {
        self.world_data
            .data()
            .table("GuildSettingConfig")
            .get("GuildMap")
            .and_then(|row| row.get("_kValue"))
            .and_then(serde_json::Value::as_i64)
            .filter(|scene| *scene > 0)
            .unwrap_or(4000101)
    }

    fn send_guild_home_error(&self, session_id: u64, via_dungeon: bool) {
        if via_dungeon {
            self.send_game(
                session_id,
                msg_id::DUNGEON_ENTER,
                &ro3_proto::romsg::EnterDungeonRsp {
                    result: ERROR_PARAMETER,
                },
            );
        } else {
            self.send_game(
                session_id,
                msg_id::GUILD_ENTER_HOME,
                &ro3_proto::romsg::GuildEnterHomeResp {
                    result: ERROR_PARAMETER,
                    ..Default::default()
                },
            );
        }
    }

    pub(crate) async fn enter_guild_home(
        &mut self,
        session_id: u64,
        via_dungeon: bool,
    ) -> Result<(), String> {
        let scene = self.guild_home_scene();
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            return Ok(());
        };
        let Some((guild, _)) = self.guild_store.for_role(role.row.id).await.ok().flatten() else {
            self.send_guild_home_error(session_id, via_dungeon);
            return Ok(());
        };
        if role.dead || role.scene_loading || role.instance_id != 0 {
            self.send_guild_home_error(session_id, via_dungeon);
            return Ok(());
        }
        let Some(point) = self.world_data.map(scene).arrival() else {
            self.send_guild_home_error(session_id, via_dungeon);
            return Ok(());
        };
        // Resolve the guild's live instance first so a stale or config-mismatched
        // mapping fails closed before touching the role's return-position state.
        let existing = match self.guild_home_instances.get(&guild.id).copied() {
            Some(instance_id) => match self.guild_home_data.get(&instance_id) {
                Some(instance) if instance.guild_id == guild.id && instance.scene == scene => {
                    Some(instance_id)
                }
                Some(_) => {
                    self.send_guild_home_error(session_id, via_dungeon);
                    return Ok(());
                }
                None => {
                    self.guild_home_instances.remove(&guild.id);
                    None
                }
            },
            None => None,
        };
        // Every entry persists this role's own return point, including entries that
        // reuse an instance kept alive by other guild members.
        let raw = match self.roles.load_dungeon_state(role.row.id).await {
            Ok(raw) => raw,
            Err(error) => {
                tracing::warn!(role = role.row.id, %error, "guild home state load failed");
                self.send_guild_home_error(session_id, via_dungeon);
                return Ok(());
            }
        };
        let mut state = match raw.as_deref() {
            Some(bytes) => match crate::dungeons::DungeonState::decode(bytes) {
                Ok(state) => state,
                Err(error) => {
                    tracing::warn!(role = role.row.id, %error, "guild home state is corrupt");
                    self.send_guild_home_error(session_id, via_dungeon);
                    return Ok(());
                }
            },
            None => crate::dungeons::DungeonState::default(),
        };
        state.return_position = Some(crate::dungeons::DungeonReturnPosition {
            scene: role.scene,
            x: role.pos[0],
            y: role.pos[1],
            z: role.pos[2],
            face: role.face,
        });
        let encoded = match state.encode() {
            Ok(encoded) => encoded,
            Err(error) => {
                tracing::warn!(role = role.row.id, %error, "guild home state encode failed");
                self.send_guild_home_error(session_id, via_dungeon);
                return Ok(());
            }
        };
        if let Err(error) = self
            .roles
            .save_dungeon_states(vec![(role.row.id, raw, encoded)])
            .await
        {
            tracing::warn!(role = role.row.id, %error, "guild home return save failed");
            self.send_guild_home_error(session_id, via_dungeon);
            return Ok(());
        }
        let instance_id = match existing {
            Some(instance_id) => instance_id,
            None => {
                self.next_instance_id = self.next_instance_id.saturating_add(1);
                let instance_id = self.next_instance_id;
                self.guild_home_instances.insert(guild.id, instance_id);
                self.guild_home_data.insert(
                    instance_id,
                    GuildHomeInstance {
                        guild_id: guild.id,
                        scene,
                    },
                );
                self.instance_started_ms
                    .insert(instance_id, crate::now_ms());
                instance_id
            }
        };
        if via_dungeon {
            self.send_game(
                session_id,
                msg_id::DUNGEON_ENTER,
                &ro3_proto::romsg::EnterDungeonRsp { result: 0 },
            );
        } else {
            self.send_game(
                session_id,
                msg_id::GUILD_ENTER_HOME,
                &ro3_proto::romsg::GuildEnterHomeResp {
                    result: 0,
                    guild_scene_id: instance_id,
                },
            );
        }
        self.cross_map_travel(session_id, scene, point, instance_id);
        Ok(())
    }

    pub(crate) async fn guild_enter_home(
        &mut self,
        session_id: u64,
        body: &[u8],
    ) -> Result<(), String> {
        let _ = ro3_proto::romsg::GuildEnterHomeReq::decode(body)
            .map_err(|_| "bad guild enter home request")?;
        self.enter_guild_home(session_id, false).await
    }

    pub(crate) fn guild_home_base_info(
        &self,
        scene: i64,
        instance_id: i64,
    ) -> Option<ro3_proto::romsg::DungeonBaseInfoNotify> {
        let instance = self.guild_home_data.get(&instance_id)?;
        if instance.scene != scene
            || self.guild_home_instances.get(&instance.guild_id) != Some(&instance_id)
        {
            return None;
        }
        Some(ro3_proto::romsg::DungeonBaseInfoNotify {
            dungeon_entry: instance.scene,
            dungeon_id: instance_id,
            stage: 1,
            level: 1,
            init_data: Some(ro3_proto::romsg::DungeonInitData {
                guild_home_init_data: Some(ro3_proto::romsg::GuildHomeInitData {
                    guild_id: instance.guild_id,
                    ..Default::default()
                }),
                ..Default::default()
            }),
            change_type: ro3_proto::romsg::dungeon_base_info_notify::EChangeType::All as i32,
            ..Default::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dungeons::DungeonState;
    use crate::reconnect;
    use crate::{
        power_unit, Checkpoint, DeferredGame, PowerSnapshot, RoleInWorld, Session, Stage,
        WorldConfig, WorldMetrics,
    };
    use ro3_data::{GameData, WorldData};
    use ro3_db::{Db, DbConfig, NewRole, RoleRow, RoleStore, Spawn};
    use ro3_micro::GateAuthRegistry;
    use ro3_net::{ChannelHandle, Outbound};
    use ro3_proto::phonest::EntityMessage;
    use ro3_proto::romsg::{
        DbStorageHoleInfo, DungeonBaseInfoNotify, EnterDungeonRsp, GuildEnterHomeReq,
        GuildEnterHomeResp, LeaveDungeonRsp,
    };
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    use tokio::sync::mpsc;

    const WORLD_SCENE: i64 = 10111;
    const GUILD_HOME_SCENE: i64 = 4000101;
    const OTHER_GUILD_HOME_SCENE: i64 = 4000102;

    struct TempRoot(PathBuf);

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn fixture_root() -> PathBuf {
        static NEXT_ROOT: AtomicU64 = AtomicU64::new(0);
        loop {
            let root = std::env::temp_dir().join(format!(
                "ro3-guild-home-{}-{}",
                std::process::id(),
                NEXT_ROOT.fetch_add(1, Ordering::Relaxed)
            ));
            match std::fs::create_dir(&root) {
                Ok(()) => return root,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("failed to create guild home test root: {error}"),
            }
        }
    }

    fn fixture_data(root: &Path) {
        std::fs::create_dir_all(root.join("data/config")).unwrap();
        std::fs::create_dir_all(root.join("data/sceneeditor")).unwrap();
        std::fs::create_dir_all(root.join("data/nav")).unwrap();
        std::fs::write(
            root.join("data/config/MapConfig.json"),
            serde_json::json!({
                "10111": {"_iID": 10111, "_kName": [1], "_kResSceneEditorName": "map_a", "_iMapResourceID": 501},
                "4000101": {"_iID": 4000101, "_kName": [2], "_kResSceneEditorName": "map_home", "_iMapResourceID": 502},
                "4000102": {"_iID": 4000102, "_kName": [3], "_kResSceneEditorName": "map_home2", "_iMapResourceID": 503}
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            root.join("data/config/MapResource.json"),
            serde_json::json!({
                "501": {"_iID": 501, "_kNavDataName": "map_a_dynamicmapdata.bytes"},
                "502": {"_iID": 502, "_kNavDataName": "map_home_dynamicmapdata.bytes"},
                "503": {"_iID": 503, "_kNavDataName": "map_home2_dynamicmapdata.bytes"}
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            root.join("data/config/Localization_en.json"),
            r#"{"1":{"_iID":1,"_kDes":"Map A"},"2":{"_iID":2,"_kDes":"Guild Home"},"3":{"_iID":3,"_kDes":"Guild Home 2"}}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("data/config/GuildSettingConfig.json"),
            serde_json::json!({"GuildMap": {"_kValue": GUILD_HOME_SCENE}}).to_string(),
        )
        .unwrap();
        for (name, born) in [
            ("map_a", (1.0, 2.0, 3.0)),
            ("map_home", (10.0, 0.0, 20.0)),
            ("map_home2", (30.0, 0.0, 40.0)),
        ] {
            std::fs::write(
                root.join(format!("data/nav/{name}_dynamicmapdata.bytes")),
                ro3_data::nav::synthetic_grid(64, 64, &[], &[], 0, &[]),
            )
            .unwrap();
            let scene = serde_json::json!({
                "m_kBornPoints": [{"isDefault": true,
                    "position": {"x": born.0, "y": born.1, "z": born.2}, "direction": 0.0}],
                "kNpcList": {}
            });
            std::fs::write(
                root.join(format!("data/sceneeditor/{name}.json")),
                serde_json::to_vec(&scene).unwrap(),
            )
            .unwrap();
        }
    }

    fn fixture() -> (TempRoot, Arc<RoleStore>, Arc<WorldData>) {
        let root = fixture_root();
        fixture_data(&root);
        let db = Arc::new(Db::open(DbConfig::new(root.join("prontera.db"))).unwrap());
        let roles = Arc::new(RoleStore::new(db, 6));
        let data = Arc::new(WorldData::new(Arc::new(GameData::load(root.join("data")))));
        assert_eq!(data.map(WORLD_SCENE).arrival().unwrap().x, 1.0);
        assert_eq!(data.map(GUILD_HOME_SCENE).arrival().unwrap().x, 10.0);
        assert_eq!(data.map(OTHER_GUILD_HOME_SCENE).arrival().unwrap().x, 30.0);
        (TempRoot(root), roles, data)
    }

    fn role_world(row: RoleRow, scene: i64, pos: [f32; 3], face: f32) -> RoleInWorld {
        let id = row.id;
        RoleInWorld {
            row,
            scene,
            scene_generation: 1,
            instance_id: 0,
            pos,
            face,
            scene_loading: false,
            scene_loading_deadline_ms: 0,
            scene_recovery_required: false,
            checkpoint: Checkpoint {
                id,
                revision: 0,
                scene,
                pos,
                face,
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

    fn insert_session(
        state: &mut LoopState,
        session_id: u64,
        role: RoleInWorld,
    ) -> mpsc::Receiver<Outbound> {
        let (tx, rx) = mpsc::channel(256);
        let channel = ChannelHandle::test_channel(tx);
        let account = role.row.account.clone();
        let role_id = role.row.id;
        let scene = role.scene;
        state.sessions.insert(
            session_id,
            Session {
                id: session_id,
                account,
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
                initial_ready: true,
                interrupted_casts: Vec::new(),
                unit_team_id: 0,
            },
        );
        state.role_owner.insert(role_id, session_id);
        state.live_transports.insert(session_id);
        state.live_channels.insert(channel.id());
        state.scenes.entry(scene).or_default().insert(session_id);
        rx
    }

    async fn fixture_state() -> (
        LoopState,
        mpsc::Receiver<Outbound>,
        TempRoot,
        Arc<RoleStore>,
        Arc<WorldData>,
        i64,
    ) {
        let (root, roles, data) = fixture();
        let stored = roles
            .create(NewRole {
                account: "guildhome",
                area: 1,
                name: "Hero",
                sex: 1,
                career: 1000,
                hair: 3,
                spawn: Spawn {
                    scene_entry: WORLD_SCENE,
                    x: 1.0,
                    y: 2.0,
                    z: 3.0,
                    face: 0.0,
                },
            })
            .await
            .unwrap();
        let role_id = stored.id;
        let mut state = LoopState::new(
            WorldConfig::default(),
            roles.clone(),
            data.clone(),
            Arc::new(WorldMetrics::default()),
            GateAuthRegistry::new(),
            Arc::new(parking_lot::Mutex::new(reconnect::RefusalLimiter::default())),
        );
        let rx = insert_session(
            &mut state,
            1,
            role_world(stored, WORLD_SCENE, [12.0, 3.0, -4.0], 90.0),
        );
        (state, rx, root, roles, data, role_id)
    }

    async fn create_guild(state: &mut LoopState, role_id: i64) -> i64 {
        state
            .guild_store
            .create(
                role_id,
                "HomeGuild".into(),
                1000,
                1,
                0,
                String::new(),
                Vec::new(),
                100,
            )
            .await
            .unwrap()
    }

    fn outputs(rx: &mut mpsc::Receiver<Outbound>) -> Vec<(u32, Vec<u8>)> {
        let mut frames = Vec::new();
        while let Ok(frame) = rx.try_recv() {
            let Outbound::Frame { body, .. } = frame else {
                panic!("expected an outbound game frame");
            };
            let envelope = EntityMessage::decode(body.as_ref()).unwrap();
            let msg_id = u32::from_le_bytes(envelope.parameters[..4].try_into().unwrap());
            frames.push((msg_id, envelope.parameters[4..].to_vec()));
        }
        frames
    }

    fn guild_enter_response(rx: &mut mpsc::Receiver<Outbound>) -> GuildEnterHomeResp {
        let frames = outputs(rx);
        let (_, body) = frames
            .iter()
            .rev()
            .find(|(id, _)| *id == msg_id::GUILD_ENTER_HOME)
            .expect("guild enter home response");
        GuildEnterHomeResp::decode(body.as_slice()).unwrap()
    }

    #[tokio::test]
    async fn entry_without_guild_is_rejected() {
        let (mut state, mut rx, _root, _roles, _data, role_id) = fixture_state().await;
        state
            .guild_enter_home(1, &GuildEnterHomeReq::default().encode_to_vec())
            .await
            .unwrap();
        assert_eq!(guild_enter_response(&mut rx).result, ERROR_PARAMETER);
        state.enter_guild_home(1, true).await.unwrap();
        let frames = outputs(&mut rx);
        let (_, body) = frames
            .iter()
            .find(|(id, _)| *id == msg_id::DUNGEON_ENTER)
            .expect("dungeon enter error response");
        assert_eq!(
            EnterDungeonRsp::decode(body.as_slice()).unwrap().result,
            ERROR_PARAMETER
        );
        assert!(state.guild_home_instances.is_empty());
        assert!(state.guild_home_data.is_empty());
        assert_eq!(state.next_instance_id, 0);
        let role = state.sessions[&1].role.as_ref().unwrap();
        assert_eq!(role.scene, WORLD_SCENE);
        assert_eq!(role.instance_id, 0);
        assert!(state
            .roles
            .load_dungeon_state(role_id)
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn entry_saves_return_position_and_creates_instance() {
        let (mut state, mut rx, _root, _roles, data, role_id) = fixture_state().await;
        let guild_id = create_guild(&mut state, role_id).await;
        state
            .guild_enter_home(1, &GuildEnterHomeReq::default().encode_to_vec())
            .await
            .unwrap();
        let response = guild_enter_response(&mut rx);
        assert_eq!(response.result, 0);
        let instance_id = response.guild_scene_id;
        assert!(instance_id > 0);
        assert_eq!(
            state.guild_home_instances.get(&guild_id),
            Some(&instance_id)
        );
        let instance = state.guild_home_data.get(&instance_id).unwrap();
        assert_eq!(instance.guild_id, guild_id);
        assert_eq!(instance.scene, GUILD_HOME_SCENE);
        assert!(state.instance_started_ms.contains_key(&instance_id));

        let point = data.map(GUILD_HOME_SCENE).arrival().unwrap();
        let role = state.sessions[&1].role.as_ref().unwrap();
        assert_eq!(role.scene, GUILD_HOME_SCENE);
        assert_eq!(role.instance_id, instance_id);
        assert!(role.scene_loading);
        assert_eq!(role.pos, [point.x, point.y, point.z]);

        let raw = state
            .roles
            .load_dungeon_state(role_id)
            .await
            .unwrap()
            .unwrap();
        let return_position = DungeonState::decode(&raw).unwrap().return_position.unwrap();
        assert_eq!(return_position.scene, WORLD_SCENE);
        assert_eq!(return_position.x, 12.0);
        assert_eq!(return_position.y, 3.0);
        assert_eq!(return_position.z, -4.0);
        assert_eq!(return_position.face, 90.0);
    }

    #[tokio::test]
    async fn reentry_reuses_live_instance_and_refreshes_return_position() {
        let (mut state, mut rx, _root, _roles, _data, role_id) = fixture_state().await;
        let guild_id = create_guild(&mut state, role_id).await;
        let stored_mate = state
            .roles
            .create(NewRole {
                account: "guildhome2",
                area: 1,
                name: "Mate",
                sex: 1,
                career: 1000,
                hair: 3,
                spawn: Spawn {
                    scene_entry: WORLD_SCENE,
                    x: 5.0,
                    y: 0.0,
                    z: 6.0,
                    face: 0.0,
                },
            })
            .await
            .unwrap();
        let mate_id = stored_mate.id;
        let mut mate_rx = insert_session(
            &mut state,
            2,
            role_world(stored_mate, WORLD_SCENE, [5.0, 0.0, 6.0], 0.0),
        );
        state
            .guild_store
            .add_member(guild_id, mate_id, "Mate".into(), 1000, 1, 0, 100)
            .await
            .unwrap();

        state
            .guild_enter_home(1, &GuildEnterHomeReq::default().encode_to_vec())
            .await
            .unwrap();
        let instance_id = guild_enter_response(&mut rx).guild_scene_id;
        assert!(instance_id > 0);
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .scene_loading = false;
        state.scenes.entry(GUILD_HOME_SCENE).or_default().insert(1);

        // The second member enters from a different position and reuses the live
        // instance, while persisting their own return point.
        state
            .guild_enter_home(2, &GuildEnterHomeReq::default().encode_to_vec())
            .await
            .unwrap();
        let mate_response = guild_enter_response(&mut mate_rx);
        assert_eq!(mate_response.result, 0);
        assert_eq!(mate_response.guild_scene_id, instance_id);
        assert_eq!(state.next_instance_id, instance_id);
        let mate_return = DungeonState::decode(
            &state
                .roles
                .load_dungeon_state(mate_id)
                .await
                .unwrap()
                .unwrap(),
        )
        .unwrap()
        .return_position
        .unwrap();
        assert_eq!(mate_return.scene, WORLD_SCENE);
        assert_eq!(mate_return.x, 5.0);
        assert_eq!(mate_return.z, 6.0);
        state
            .sessions
            .get_mut(&2)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .scene_loading = false;
        state.scenes.entry(GUILD_HOME_SCENE).or_default().insert(2);

        // The first member leaves; the mate keeps the instance alive.
        state.leave_dungeon(1, &[]).await.unwrap();
        let frames = outputs(&mut rx);
        let (_, body) = frames
            .iter()
            .find(|(id, _)| *id == msg_id::DUNGEON_LEAVE)
            .expect("leave dungeon response");
        assert_eq!(LeaveDungeonRsp::decode(body.as_slice()).unwrap().result, 0);
        assert_eq!(
            state.guild_home_instances.get(&guild_id),
            Some(&instance_id)
        );
        assert!(state.guild_home_data.contains_key(&instance_id));
        {
            let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
            assert_eq!(role.scene, WORLD_SCENE);
            assert_eq!(role.instance_id, 0);
            role.scene_loading = false;
            role.pos = [30.0, 31.0, 32.0];
            role.face = 45.0;
        }

        state
            .guild_enter_home(1, &GuildEnterHomeReq::default().encode_to_vec())
            .await
            .unwrap();
        let reentry = guild_enter_response(&mut rx);
        assert_eq!(reentry.result, 0);
        assert_eq!(reentry.guild_scene_id, instance_id);
        assert_eq!(state.next_instance_id, instance_id);
        assert_eq!(
            state.sessions[&1].role.as_ref().unwrap().instance_id,
            instance_id
        );
        let refreshed = DungeonState::decode(
            &state
                .roles
                .load_dungeon_state(role_id)
                .await
                .unwrap()
                .unwrap(),
        )
        .unwrap()
        .return_position
        .unwrap();
        assert_eq!(refreshed.scene, WORLD_SCENE);
        assert_eq!(refreshed.x, 30.0);
        assert_eq!(refreshed.y, 31.0);
        assert_eq!(refreshed.z, 32.0);
        assert_eq!(refreshed.face, 45.0);
        let mate_again = DungeonState::decode(
            &state
                .roles
                .load_dungeon_state(mate_id)
                .await
                .unwrap()
                .unwrap(),
        )
        .unwrap()
        .return_position
        .unwrap();
        assert_eq!(mate_again.x, 5.0);
        assert_eq!(mate_again.z, 6.0);
    }

    #[tokio::test]
    async fn loading_member_keeps_shared_instance_alive_when_loaded_member_leaves() {
        let (mut state, mut rx, _root, _roles, _data, role_id) = fixture_state().await;
        let guild_id = create_guild(&mut state, role_id).await;
        let stored_mate = state
            .roles
            .create(NewRole {
                account: "guildhome2",
                area: 1,
                name: "Mate",
                sex: 1,
                career: 1000,
                hair: 3,
                spawn: Spawn {
                    scene_entry: WORLD_SCENE,
                    x: 5.0,
                    y: 0.0,
                    z: 6.0,
                    face: 0.0,
                },
            })
            .await
            .unwrap();
        let mate_id = stored_mate.id;
        let mut mate_rx = insert_session(
            &mut state,
            2,
            role_world(stored_mate, WORLD_SCENE, [5.0, 0.0, 6.0], 0.0),
        );
        state
            .guild_store
            .add_member(guild_id, mate_id, "Mate".into(), 1000, 1, 0, 100)
            .await
            .unwrap();

        state
            .guild_enter_home(1, &GuildEnterHomeReq::default().encode_to_vec())
            .await
            .unwrap();
        let instance_id = guild_enter_response(&mut rx).guild_scene_id;
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .scene_loading = false;
        state.scenes.entry(GUILD_HOME_SCENE).or_default().insert(1);

        state
            .guild_enter_home(2, &GuildEnterHomeReq::default().encode_to_vec())
            .await
            .unwrap();
        assert_eq!(
            guild_enter_response(&mut mate_rx).guild_scene_id,
            instance_id
        );
        assert!(state.sessions[&2].role.as_ref().unwrap().scene_loading);

        state.leave_dungeon(1, &[]).await.unwrap();
        assert_eq!(
            state.guild_home_instances.get(&guild_id),
            Some(&instance_id)
        );
        assert!(state.guild_home_data.contains_key(&instance_id));
        assert_eq!(
            state.sessions[&2].role.as_ref().unwrap().instance_id,
            instance_id
        );

        state
            .sessions
            .get_mut(&2)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .scene_loading = false;
        state.scenes.entry(GUILD_HOME_SCENE).or_default().insert(2);
        state.leave_dungeon(2, &[]).await.unwrap();
        assert!(!state.guild_home_instances.contains_key(&guild_id));
        assert!(!state.guild_home_data.contains_key(&instance_id));
    }

    #[tokio::test]
    async fn entry_fails_closed_for_busy_role_and_corrupt_state() {
        let (mut state, mut rx, _root, _roles, _data, role_id) = fixture_state().await;
        let _guild_id = create_guild(&mut state, role_id).await;
        let body = GuildEnterHomeReq::default().encode_to_vec();

        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .dead = true;
        state.guild_enter_home(1, &body).await.unwrap();
        assert_eq!(guild_enter_response(&mut rx).result, ERROR_PARAMETER);
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .dead = false;

        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .scene_loading = true;
        state.guild_enter_home(1, &body).await.unwrap();
        assert_eq!(guild_enter_response(&mut rx).result, ERROR_PARAMETER);
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .scene_loading = false;

        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .instance_id = 9;
        state.guild_enter_home(1, &body).await.unwrap();
        assert_eq!(guild_enter_response(&mut rx).result, ERROR_PARAMETER);
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .instance_id = 0;

        state
            .roles
            .save_dungeon_state(role_id, None, b"not-json".to_vec())
            .await
            .unwrap();
        state.guild_enter_home(1, &body).await.unwrap();
        assert_eq!(guild_enter_response(&mut rx).result, ERROR_PARAMETER);

        assert!(state.guild_home_instances.is_empty());
        assert!(state.guild_home_data.is_empty());
        assert_eq!(state.next_instance_id, 0);
        let role = state.sessions[&1].role.as_ref().unwrap();
        assert_eq!(role.scene, WORLD_SCENE);
        assert_eq!(role.instance_id, 0);
        assert_eq!(
            state.roles.load_dungeon_state(role_id).await.unwrap(),
            Some(b"not-json".to_vec())
        );
    }

    #[tokio::test]
    async fn guild_home_base_info_projects_and_validates_instance() {
        let (mut state, mut rx, _root, _roles, _data, role_id) = fixture_state().await;
        let guild_id = create_guild(&mut state, role_id).await;
        state
            .guild_enter_home(1, &GuildEnterHomeReq::default().encode_to_vec())
            .await
            .unwrap();
        let instance_id = guild_enter_response(&mut rx).guild_scene_id;

        let base = state
            .guild_home_base_info(GUILD_HOME_SCENE, instance_id)
            .expect("guild home base projection");
        let decoded = DungeonBaseInfoNotify::decode(base.encode_to_vec().as_slice()).unwrap();
        assert_eq!(decoded.dungeon_entry, GUILD_HOME_SCENE);
        assert_eq!(decoded.dungeon_id, instance_id);
        assert_eq!(decoded.stage, 1);
        assert_eq!(decoded.level, 1);
        assert_eq!(
            decoded.change_type,
            ro3_proto::romsg::dungeon_base_info_notify::EChangeType::All as i32
        );
        assert_eq!(
            decoded
                .init_data
                .unwrap()
                .guild_home_init_data
                .unwrap()
                .guild_id,
            guild_id
        );

        // A different requested scene or unknown instance does not project.
        assert!(state
            .guild_home_base_info(OTHER_GUILD_HOME_SCENE, instance_id)
            .is_none());
        assert!(state
            .guild_home_base_info(GUILD_HOME_SCENE, instance_id + 1)
            .is_none());
        // Orphaned data without its guild-to-instance mapping does not project.
        state.guild_home_instances.remove(&guild_id);
        assert!(state
            .guild_home_base_info(GUILD_HOME_SCENE, instance_id)
            .is_none());
    }

    #[tokio::test]
    async fn changed_guild_map_scene_fails_closed_instead_of_mixing_scenes() {
        let (mut state, mut rx, root, _roles, _data, role_id) = fixture_state().await;
        let guild_id = create_guild(&mut state, role_id).await;
        state
            .guild_enter_home(1, &GuildEnterHomeReq::default().encode_to_vec())
            .await
            .unwrap();
        let old_instance = guild_enter_response(&mut rx).guild_scene_id;

        // Another guild member keeps the old-scene instance alive while this role
        // is back in the world.
        {
            let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
            role.scene = WORLD_SCENE;
            role.instance_id = 0;
            role.scene_loading = false;
            role.pos = [7.0, 8.0, 9.0];
            role.face = 10.0;
        }
        std::fs::write(
            root.0.join("data/config/GuildSettingConfig.json"),
            serde_json::json!({"GuildMap": {"_kValue": OTHER_GUILD_HOME_SCENE}}).to_string(),
        )
        .unwrap();
        state.world_data = Arc::new(WorldData::new(Arc::new(GameData::load(
            root.0.join("data"),
        ))));
        assert_eq!(state.guild_home_scene(), OTHER_GUILD_HOME_SCENE);

        state
            .guild_enter_home(1, &GuildEnterHomeReq::default().encode_to_vec())
            .await
            .unwrap();
        assert_eq!(guild_enter_response(&mut rx).result, ERROR_PARAMETER);
        assert_eq!(
            state.guild_home_instances.get(&guild_id),
            Some(&old_instance)
        );
        assert_eq!(
            state.guild_home_data.get(&old_instance).unwrap().scene,
            GUILD_HOME_SCENE
        );
        assert_eq!(state.next_instance_id, old_instance);
        let role = state.sessions[&1].role.as_ref().unwrap();
        assert_eq!(role.scene, WORLD_SCENE);
        assert_eq!(role.instance_id, 0);
        // Fail closed before persisting this entry's return point.
        let unchanged = DungeonState::decode(
            &state
                .roles
                .load_dungeon_state(role_id)
                .await
                .unwrap()
                .unwrap(),
        )
        .unwrap()
        .return_position
        .unwrap();
        assert_eq!(unchanged.x, 12.0);
        assert_eq!(unchanged.z, -4.0);
    }

    #[tokio::test]
    async fn stale_instance_mapping_is_replaced_with_new_scene_instance() {
        let (mut state, mut rx, root, _roles, _data, role_id) = fixture_state().await;
        let guild_id = create_guild(&mut state, role_id).await;
        state
            .guild_enter_home(1, &GuildEnterHomeReq::default().encode_to_vec())
            .await
            .unwrap();
        let old_instance = guild_enter_response(&mut rx).guild_scene_id;
        // Simulate a stale guild mapping whose instance data disappeared.
        state.guild_home_data.remove(&old_instance);
        {
            let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
            role.scene = WORLD_SCENE;
            role.instance_id = 0;
            role.scene_loading = false;
            role.pos = [15.0, 16.0, 17.0];
            role.face = 20.0;
        }
        std::fs::write(
            root.0.join("data/config/GuildSettingConfig.json"),
            serde_json::json!({"GuildMap": {"_kValue": OTHER_GUILD_HOME_SCENE}}).to_string(),
        )
        .unwrap();
        state.world_data = Arc::new(WorldData::new(Arc::new(GameData::load(
            root.0.join("data"),
        ))));

        state
            .guild_enter_home(1, &GuildEnterHomeReq::default().encode_to_vec())
            .await
            .unwrap();
        let response = guild_enter_response(&mut rx);
        assert_eq!(response.result, 0);
        let new_instance = response.guild_scene_id;
        assert!(new_instance > old_instance);
        assert_eq!(
            state.guild_home_instances.get(&guild_id),
            Some(&new_instance)
        );
        assert_eq!(
            state.guild_home_data.get(&new_instance).unwrap().scene,
            OTHER_GUILD_HOME_SCENE
        );
        assert!(!state.guild_home_data.contains_key(&old_instance));
        let role = state.sessions[&1].role.as_ref().unwrap();
        assert_eq!(role.scene, OTHER_GUILD_HOME_SCENE);
        assert_eq!(role.instance_id, new_instance);
    }
}

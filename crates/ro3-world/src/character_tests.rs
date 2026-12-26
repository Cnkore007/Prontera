use super::*;
use ro3_net::Outbound;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::mpsc;

struct Fixture {
    state: LoopState,
    frames: mpsc::Receiver<Outbound>,
    role_id: i64,
    root: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

async fn fixture() -> Fixture {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let root = std::env::temp_dir().join(format!(
        "ro3-job-handler-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(root.join("config")).unwrap();
    for (name, body) in [
        (
            "JobConfig",
            r#"{"1000":{"_iID":1000,"_iJobRank":1},
                "1001":{"_iID":1001,"_iParentId":1000,"_iNotTransformJob":1,"_iJobRank":2},
                "1003":{"_iID":1003,"_iParentId":1001,"_iNotTransformJob":1,"_iJobRank":3}}"#,
        ),
        (
            "JobLvConfig",
            r#"{"201":{"_iID":201,"_iMaxJobLv":50},
                "202":{"_iID":202,"_iJobeExp":0},
                "203":{"_iID":203,"_iJobeExp":100}}"#,
        ),
    ] {
        std::fs::write(root.join("config").join(format!("{name}.json")), body).unwrap();
    }
    let data = Arc::new(ro3_data::GameData::load(&root));
    let db = Arc::new(ro3_db::Db::open(ro3_db::DbConfig::new(root.join("prontera.db"))).unwrap());
    let roles = Arc::new(RoleStore::new(db.clone(), 6));
    let mut created = roles
        .create(NewRole {
            account: "job-transform",
            area: 1,
            name: "JobTransform",
            sex: 1,
            career: NOVICE_CAREER,
            hair: 3,
            spawn: Spawn::default(),
        })
        .await
        .unwrap();
    created.level = 10;
    created.job_level = 10;
    created.job_exp = 55;
    roles
        .save_progress(created.id, 10, 0, 10, 55)
        .await
        .unwrap();
    let role_id = created.id;
    let properties = player_properties(
        data.as_ref(),
        &created,
        &[],
        &[],
        &Default::default(),
        &[],
        &[],
        &[],
        &[],
    );
    let hp = property_value(&properties, attr::HP).max(1);
    let sp = property_value(&properties, attr::SP).max(0);
    let role = RoleInWorld {
        row: created.clone(),
        scene: 10111,
        scene_generation: 1,
        instance_id: 0,
        pos: [156.0, 0.0, 192.0],
        face: 0.0,
        scene_loading: false,
        scene_loading_deadline_ms: 0,
        scene_recovery_required: false,
        checkpoint: Checkpoint {
            id: role_id,
            revision: 0,
            scene: 10111,
            pos: [156.0, 0.0, 192.0],
            face: 0.0,
        },
        dirty: false,
        last_save: Instant::now(),
        retry_after: None,
        properties,
        speed_cm: 300,
        allowance: walk::WalkAllowance::default(),
        walk_hold_until_ms: 0,
        walk_hold_cast_id: 0,
        hp,
        sp,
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
        stat_plans: load_stat_plans(data.as_ref(), &created),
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
        items: Vec::new(),
        currency: Vec::new(),
        item_use_times: Default::default(),
        shop: Default::default(),
        appearance: Default::default(),
        growth: Default::default(),
        task_book: None,
    };
    let (tx, frames) = mpsc::channel(128);
    let mut state = LoopState::new(
        WorldConfig::default(),
        roles,
        Arc::new(WorldData::new(data)),
        Arc::new(WorldMetrics::default()),
        GateAuthRegistry::new(),
        Arc::new(parking_lot::Mutex::new(reconnect::RefusalLimiter::default())),
    );
    state.sessions.insert(
        1,
        Session {
            id: 1,
            account: "job-transform".into(),
            channel: ChannelHandle::test_channel(tx),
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
    state.live_transports.insert(1);
    state.scenes.insert(10111, HashSet::from([1]));
    Fixture {
        state,
        frames,
        role_id,
        root,
    }
}

fn request(job_id: i32) -> Vec<u8> {
    PlayerTransformJobReq { job_id }.encode_to_vec()
}

fn frames(frames: &mut mpsc::Receiver<Outbound>) -> Vec<(u32, Vec<u8>)> {
    let mut result = Vec::new();
    while let Ok(Outbound::Frame { body, .. }) = frames.try_recv() {
        let message = EntityMessage::decode(body).unwrap();
        let (id, payload) = message.parameters.split_at(4);
        result.push((u32::from_le_bytes(id.try_into().unwrap()), payload.to_vec()));
    }
    result
}

#[tokio::test]
async fn transform_commits_before_reply_then_publishes_base_model_and_stats() {
    let mut fixture = fixture().await;
    fixture
        .state
        .transform_job(1, &request(1001))
        .await
        .unwrap();
    let saved = fixture
        .state
        .roles
        .get(fixture.role_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((saved.career, saved.job_level, saved.job_exp), (1001, 3, 0));
    let frames = frames(&mut fixture.frames);
    assert_eq!(frames[0].0, msg_id::TRANSFORM_JOB);
    assert_eq!(
        PlayerTransformJobResp::decode(frames[0].1.as_slice())
            .unwrap()
            .result,
        0
    );
    let response = frames
        .iter()
        .position(|(id, _)| *id == msg_id::TRANSFORM_JOB)
        .unwrap();
    let base = frames
        .iter()
        .position(|(id, _)| *id == msg_id::ROLE_BASE_INFO)
        .unwrap();
    let model = frames
        .iter()
        .position(|(id, _)| *id == msg_id::ENTITY_BASE_CHANGE)
        .unwrap();
    let stats = frames
        .iter()
        .position(|(id, _)| *id == msg_id::ONE_PROPERTY_CHANGE)
        .unwrap();
    assert!(
        response < base && base < model && model < stats,
        "{frames:?}"
    );
    let entity = EntityBase::decode(frames[model].1.as_slice()).unwrap();
    assert_eq!(entity.entity_template_id, 1001);
    let role = fixture.state.sessions[&1].role.as_ref().unwrap();
    assert_eq!(
        (role.row.career, role.row.job_level, role.row.job_exp),
        (1001, 3, 0)
    );
}

fn install_card_data(fixture: &Fixture) {
    for (name, body) in [
        (
            "ItemConfig",
            r#"{"700":{"_iID":700,"_iType":4,"_iSubType":400,"_iCardPart":3,"_iQuality":1},
                "701":{"_iID":701,"_iType":2,"_iStackLimit":99},"7":{"_iID":7,"_iType":1}}"#,
        ),
        (
            "CardConfig",
            r#"{"1":{"_iID":1,"_iCardID":700,"_iTier":0,"_iLevel":15,"_kCost":[[700,1],[7,1]]},
                "2":{"_iID":2,"_iCardID":700,"_iTier":1,"_iLevel":15}}"#,
        ),
        (
            "CardUpgradeConfig",
            r#"{"1":{"_iID":1,"_iLevel":0,"_iParts":3,"_iQuality":1,"_iCost":[[701,1],[7,2]]},
                "2":{"_iID":2,"_iLevel":1,"_iParts":3,"_iQuality":1,"_iCost":[[701,1],[7,2]]}}"#,
        ),
        ("EquipGridConfig", r#"{"3":{"_iID":3,"_iGridCategory":1}}"#),
        (
            "BackpackConfig",
            r#"{"1":{"_iID":1,"_iTabCapacity":60,"_iTabContent":[2,4]}}"#,
        ),
    ] {
        std::fs::write(
            fixture.root.join("config").join(format!("{name}.json")),
            body,
        )
        .unwrap();
    }
}

#[tokio::test]
async fn card_level_up_commits_bag_and_currency_before_reply() {
    let mut fixture = fixture().await;
    install_card_data(&fixture);
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        &fixture.root,
    ))));
    let items = vec![
        ItemRow {
            guid: 1,
            entry: 700,
            stack: 1,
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
            guid: 2,
            entry: 701,
            stack: 2,
            pack: 1,
            sort: 2,
            expire_tm: 0,
            is_locked: false,
            bind_type: 0,
            bind_expire: 0,
            grid: 0,
            attrs: Default::default(),
            enchantments: Default::default(),
        },
    ];
    fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .items = items.clone();
    fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .currency = vec![(7, 5)];
    fixture
        .state
        .roles
        .save_bag(fixture.role_id, items, vec![(7, 5)])
        .await
        .unwrap();
    let request = CardLevelUpReq {
        source_type: ro3_proto::romsg::CardLevelSourceType::Pack as i32,
        guid: 1,
        ..Default::default()
    };
    fixture
        .state
        .card_level_up(1, &request.encode_to_vec())
        .await
        .unwrap();
    let saved = fixture
        .state
        .roles
        .get(fixture.role_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved.career, 1000);
    let saved_items = fixture
        .state
        .roles
        .load_items(fixture.role_id)
        .await
        .unwrap();
    assert_eq!(saved_items[0].attrs[&501], 1);
    assert_eq!(saved_items[1].stack, 1);
    assert_eq!(
        fixture
            .state
            .roles
            .load_currency(fixture.role_id)
            .await
            .unwrap(),
        vec![(7, 3)]
    );
    let frames = frames(&mut fixture.frames);
    assert_eq!(frames[0].0, msg_id::ITEMS);
    let response = frames
        .iter()
        .position(|(id, _)| *id == msg_id::CARD_LEVEL_UP)
        .unwrap();
    assert!(response > 0);
    assert_eq!(
        CardLevelUpResp::decode(frames[response].1.as_slice())
            .unwrap()
            .new_level,
        1
    );
}

#[tokio::test]
async fn socketed_card_star_up_replies_before_item_and_plan_sync() {
    let mut fixture = fixture().await;
    install_card_data(&fixture);
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        &fixture.root,
    ))));
    let items = vec![
        ItemRow {
            guid: 1,
            entry: 700,
            stack: 1,
            pack: 1,
            sort: 1,
            expire_tm: 0,
            is_locked: false,
            bind_type: 0,
            bind_expire: 0,
            grid: -31,
            attrs: Default::default(),
            enchantments: Default::default(),
        },
        ItemRow {
            guid: 2,
            entry: 700,
            stack: 1,
            pack: 1,
            sort: 2,
            expire_tm: 0,
            is_locked: false,
            bind_type: 0,
            bind_expire: 0,
            grid: 0,
            attrs: Default::default(),
            enchantments: Default::default(),
        },
        ItemRow {
            guid: 10,
            entry: 620,
            stack: 1,
            pack: 2,
            sort: 1,
            expire_tm: 0,
            is_locked: false,
            bind_type: 0,
            bind_expire: 0,
            grid: 3,
            attrs: Default::default(),
            enchantments: Default::default(),
        },
    ];
    fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .items = items.clone();
    fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .currency = vec![(7, 5)];
    fixture
        .state
        .roles
        .save_bag(fixture.role_id, items, vec![(7, 5)])
        .await
        .unwrap();
    let request = CardStarUpReq {
        source_type: ro3_proto::romsg::CardLevelSourceType::Equip as i32,
        guid: 10,
        slot_index: 1,
        grid_type: ro3_proto::romsg::EquipGridType::Armor as i32,
        ..Default::default()
    };
    fixture
        .state
        .card_star_up(1, &request.encode_to_vec())
        .await
        .unwrap();
    let frames = frames(&mut fixture.frames);
    assert_eq!(frames[0].0, msg_id::CARD_STAR_UP);
    assert!(frames.iter().any(|(id, _)| *id == msg_id::ITEMS));
    assert!(frames
        .iter()
        .any(|(id, _)| *id == msg_id::STORAGE_HOLE_SYNC));
    assert_eq!(
        CardStarUpResp::decode(frames[0].1.as_slice())
            .unwrap()
            .new_star_num,
        1
    );
    let saved_items = fixture
        .state
        .roles
        .load_items(fixture.role_id)
        .await
        .unwrap();
    assert_eq!(saved_items[0].attrs[&502], 1);
}

#[tokio::test]
async fn claim_mail_commits_attachments_before_world_reply_and_sync() {
    let mut fixture = fixture().await;
    install_card_data(&fixture);
    let data = Arc::new(ro3_data::GameData::load(&fixture.root));
    fixture.state.world_data = Arc::new(WorldData::new(data.clone()));
    let mail = ro3_micro::MailService::new(
        fixture.state.roles.db().clone(),
        fixture.state.roles.clone(),
        ro3_micro::ActiveRoles::default(),
        ro3_micro::PushHub::default(),
    )
    .with_game_data(data);
    let id = mail
        .deliver_system_mail_with_attachments(
            fixture.role_id,
            "奖励".into(),
            "领取".into(),
            vec![
                ro3_micro::MailAttachment {
                    entry: 701,
                    count: 2,
                },
                ro3_micro::MailAttachment { entry: 7, count: 5 },
            ],
        )
        .await
        .unwrap();
    fixture.state.config.mail = Some(mail);
    let request = ClaimMailReq { mail_uid: vec![id] };
    fixture
        .state
        .claim_mail(1, &request.encode_to_vec())
        .await
        .unwrap();
    let saved = fixture
        .state
        .roles
        .load_items(fixture.role_id)
        .await
        .unwrap();
    assert_eq!(saved[0].entry, 701);
    assert_eq!(saved[0].stack, 2);
    assert_eq!(
        fixture
            .state
            .roles
            .load_currency(fixture.role_id)
            .await
            .unwrap(),
        vec![(7, 5)]
    );
    let frames = frames(&mut fixture.frames);
    let reply = frames
        .iter()
        .position(|(id, _)| *id == msg_id::CLAIM_MAIL)
        .unwrap();
    assert!(frames
        .iter()
        .take(reply)
        .any(|(id, _)| *id == msg_id::ITEMS));
    assert_eq!(
        ClaimMailRsp::decode(frames[reply].1.as_slice())
            .unwrap()
            .result,
        0
    );
}

#[tokio::test]
async fn mvp_killing_blow_award_commits_before_death_and_result_notifications() {
    let mut fixture = fixture().await;
    install_card_data(&fixture);
    std::fs::write(
        fixture.root.join("config/MultiverseGroupConfig.json"),
        br#"{"910":{"_iType":0,"_iValue_default":904}}"#,
    )
    .unwrap();
    std::fs::write(
        fixture.root.join("config/AwardConfig.json"),
        br#"{"904":[{"_kAward":[[701,2,0]]}]}"#,
    )
    .unwrap();
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        &fixture.root,
    ))));
    fixture.state.role_owner.insert(fixture.role_id, 1);
    fixture.state.pending_kill_rewards.push(PendingKill {
        role: fixture.role_id,
        monster_uid: 999,
        npc_id: 1,
        monster_level: 1,
        scene_entry: 10111,
        mvp: Some(crate::mvp::Marker {
            cfg_id: 9,
            last_award: 910,
            ui_level: 5,
        }),
    });
    fixture.state.settle_kill_rewards().await;
    let receipts: i64 = fixture
        .state
        .roles
        .db()
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM operation_receipt WHERE command_kind = 'cd13a/kill-reward'",
                [],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(receipts, 1);
    let saved = fixture
        .state
        .roles
        .load_items(fixture.role_id)
        .await
        .unwrap();
    assert_eq!(saved[0].entry, 701);
    assert_eq!(saved[0].stack, 2);
    let frames = frames(&mut fixture.frames);
    let dead = frames
        .iter()
        .position(|(id, _)| *id == msg_id::MVP_DEAD_NOTIFY)
        .unwrap();
    let result = frames
        .iter()
        .position(|(id, _)| *id == msg_id::MVP_RESULT_NOTIFY)
        .unwrap();
    assert!(dead < result);
    assert_eq!(
        MvpResultNtf::decode(frames[result].1.as_slice())
            .unwrap()
            .awards[0]
            .count,
        2
    );
}

#[tokio::test]
async fn mvp_brief_info_returns_configured_wild_mvps_before_their_scenes_load() {
    let mut fixture = fixture().await;
    std::fs::write(
        fixture.root.join("config/NPCConfig.json"),
        br#"{"1":{"_iID":1,"_iLevel":40},"2":{"_iID":2,"_iLevel":50}}"#,
    )
    .unwrap();
    std::fs::write(
        fixture.root.join("config/MVPConfig.json"),
        br#"[
            {"_iID":9,"_iNPCID":2,"_iMapID":10220,"_iRefreshTime":3600,"_iLevelDiff":5},
            {"_iID":2,"_iNPCID":1,"_iMapID":10153,"_iRefreshTime":1800,"_iLevelDiff":0}
        ]"#,
    )
    .unwrap();
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        &fixture.root,
    ))));
    fixture
        .state
        .mvp_brief_info(
            1,
            &ro3_proto::romsg::MvpBriefInfoReq { area: 0 }.encode_to_vec(),
        )
        .await
        .unwrap();
    let frames = frames(&mut fixture.frames);
    let response = frames
        .iter()
        .find(|(id, _)| *id == msg_id::MVP_BRIEF_INFO)
        .unwrap();
    let response = ro3_proto::romsg::MvpBriefInfoRsp::decode(response.1.as_slice()).unwrap();
    assert_eq!(response.result, 0);
    assert_eq!(
        response
            .infos
            .iter()
            .map(|info| (info.cfg_id, info.state, info.level))
            .collect::<Vec<_>>(),
        vec![
            (2, MvpState::Reborn as i32, 40),
            (9, MvpState::Reborn as i32, 55),
        ]
    );
    assert!(response.infos.iter().all(|info| info.state_time > 0));
}

#[tokio::test]
async fn mvp_award_num_projects_and_persists_banks_before_reply() {
    let mut fixture = fixture().await;
    std::fs::write(
        fixture.root.join("config/PublicParamConfig.json"),
        br#"{"MvpJoinBankCap":70,"MvpSideBankCap":42}"#,
    )
    .unwrap();
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        &fixture.root,
    ))));
    fixture
        .state
        .mvp_award_num(
            1,
            &ro3_proto::romsg::MvpAwardNumReq {
                player_id: fixture.role_id,
                area: 0,
            }
            .encode_to_vec(),
        )
        .await
        .unwrap();
    let initial_frames = frames(&mut fixture.frames);
    let response = initial_frames
        .iter()
        .find(|(id, _)| *id == msg_id::MVP_AWARD_NUM)
        .unwrap();
    let response = ro3_proto::romsg::MvpAwardNumRsp::decode(response.1.as_slice()).unwrap();
    assert_eq!(response.result, 0);
    let info = response.info.unwrap();
    assert!(info.mvp_bank_initialized);
    assert_eq!(
        (
            info.join_remain,
            info.team_remain,
            info.first_remain,
            info.last_remain
        ),
        (5, 3, 3, 3)
    );
    let stored = fixture
        .state
        .roles
        .load_mvp_info(fixture.role_id)
        .await
        .unwrap();
    assert_eq!(stored.join_remain, Some(5));
    assert_eq!(stored.last_remain, Some(3));
    assert_eq!(
        fixture.state.sessions[&1].role.as_ref().unwrap().mvp_info,
        info
    );
    fixture
        .state
        .mvp_award_num(
            1,
            &ro3_proto::romsg::MvpAwardNumReq {
                player_id: fixture.role_id + 1,
                area: 0,
            }
            .encode_to_vec(),
        )
        .await
        .unwrap();
    let frames = frames(&mut fixture.frames);
    let response = frames
        .iter()
        .find(|(id, _)| *id == msg_id::MVP_AWARD_NUM)
        .unwrap();
    assert_eq!(
        ro3_proto::romsg::MvpAwardNumRsp::decode(response.1.as_slice())
            .unwrap()
            .result,
        ERROR_PARAMETER
    );
    assert_eq!(
        fixture
            .state
            .roles
            .load_mvp_info(fixture.role_id)
            .await
            .unwrap(),
        stored
    );
}

#[tokio::test]
async fn mvp_killing_blow_spends_the_persisted_shared_bank_atomically() {
    let mut fixture = fixture().await;
    install_card_data(&fixture);
    std::fs::write(
        fixture.root.join("config/PublicParamConfig.json"),
        br#"{"MvpJoinBankCap":70,"MvpSideBankCap":42}"#,
    )
    .unwrap();
    std::fs::write(
        fixture.root.join("config/MultiverseGroupConfig.json"),
        br#"{"910":{"_iType":0,"_iValue_default":904}}"#,
    )
    .unwrap();
    std::fs::write(
        fixture.root.join("config/AwardConfig.json"),
        br#"{"904":[{"_kAward":[[701,2,0]]}]}"#,
    )
    .unwrap();
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        &fixture.root,
    ))));
    let expected = fixture
        .state
        .roles
        .load_mvp_info(fixture.role_id)
        .await
        .unwrap();
    let mut next = expected;
    next.join_remain = Some(5);
    next.team_remain = Some(3);
    next.first_remain = Some(3);
    next.last_remain = Some(2);
    next.end_num = 1;
    next.last_time = now_ms() as i64;
    fixture
        .state
        .roles
        .save_mvp_info(ro3_db::MvpInfoUpdate { expected, next })
        .await
        .unwrap();
    fixture.state.role_owner.insert(fixture.role_id, 1);
    fixture.state.pending_kill_rewards.push(PendingKill {
        role: fixture.role_id,
        monster_uid: 999,
        npc_id: 1,
        monster_level: 1,
        scene_entry: 10111,
        mvp: Some(crate::mvp::Marker {
            cfg_id: 9,
            last_award: 910,
            ui_level: 5,
        }),
    });
    fixture.state.settle_kill_rewards().await;
    let stored = fixture
        .state
        .roles
        .load_mvp_info(fixture.role_id)
        .await
        .unwrap();
    assert_eq!((stored.last_remain, stored.end_num), (Some(1), 2));
    let frames = frames(&mut fixture.frames);
    let result = frames
        .iter()
        .find(|(id, _)| *id == msg_id::MVP_RESULT_NOTIFY)
        .unwrap();
    let result = MvpResultNtf::decode(result.1.as_slice()).unwrap();
    assert_eq!(result.awards[0].count, 2);
    let info = result.player_info.unwrap();
    assert_eq!((info.last_remain, info.end_num), (1, 2));
    assert!(info.mvp_bank_initialized);
}

#[tokio::test]
async fn talent_upgrade_commits_cost_plan_and_attributes_before_reply() {
    let mut fixture = fixture().await;
    install_card_data(&fixture);
    for (name, body) in [
        (
            "FunctionConfig",
            r#"{"10":{"_iID":10,"_kOpenCondition":0}}"#,
        ),
        (
            "SeasonTalentTreeConfig",
            r#"{"1":{"_iId":1,"_iNeedLevel":0,"_iTreeCondition":0,"_kMultiverseArray":[1]}}"#,
        ),
        (
            "SeasonTalentConfig",
            r#"{"10":{"_iId":10,"_iTalentTreeID":1,"_iIsStartPoint":1,"_iMaxLevel":1,"_iLevelGroupId":1,"_iType":0}}"#,
        ),
        (
            "SeasonTalentEffectConfig",
            r#"{"20":{"_iId":20,"_iGroup":1,"_iLevel":1,"_iJobId":0,"_kAttrs":[[1,2]],"_kCosts":[[7,1]]}}"#,
        ),
    ] {
        std::fs::write(
            fixture.root.join("config").join(format!("{name}.json")),
            body,
        )
        .unwrap();
    }
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        &fixture.root,
    ))));
    let mut book = ro3_proto::romsg::DbTaskInfo::default();
    book.complete_task_num.insert(10101170, 1);
    book.complete_task_num.insert(10103160, 1);
    let role = fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap();
    role.task_book = Some((book, None));
    role.currency = vec![(7, 5)];
    fixture
        .state
        .roles
        .save_bag(fixture.role_id, Vec::new(), vec![(7, 5)])
        .await
        .unwrap();
    let request = SeasonTalentUpgradeReq { talent_id: 10 };
    fixture
        .state
        .talent_upgrade(1, &request.encode_to_vec())
        .await
        .unwrap();
    assert_eq!(
        fixture
            .state
            .roles
            .load_currency(fixture.role_id)
            .await
            .unwrap(),
        vec![(7, 4)]
    );
    let role = fixture.state.sessions[&1].role.as_ref().unwrap();
    assert_eq!(role.talents.plan[&0].talent_nodes[&10].current_level, 1);
    assert_eq!(role.talent_attributes, vec![(1, 2.0)]);
    let frames = frames(&mut fixture.frames);
    let response = frames
        .iter()
        .position(|(id, _)| *id == msg_id::SEASON_TALENT_UPGRADE)
        .unwrap();
    assert!(frames
        .iter()
        .take(response)
        .any(|(id, _)| *id == msg_id::SEASON_TALENT_SYNC));
    assert_eq!(
        SeasonTalentUpgradeResp::decode(frames[response].1.as_slice())
            .unwrap()
            .result,
        0
    );
}

#[tokio::test]
async fn seven_day_signup_claim_commits_reward_and_claim_marker() {
    let mut fixture = fixture().await;
    install_card_data(&fixture);
    for (name, body) in [
        (
            "NewActivityConfig",
            r#"{"1":{"_iID":1,"_iActivityType":8,"_kOpenCondition":0}}"#,
        ),
        (
            "SevenDaySignUpConfig",
            r#"{"1":{"_iID":1,"_iRewardDate":1,"_iRewardID":910}}"#,
        ),
        (
            "MultiverseGroupConfig",
            r#"{"910":{"_iType":0,"_iValue_default":904}}"#,
        ),
        (
            "AwardConfig",
            r#"{"904":[{"_kAward":[[701,2,0],[7,5,0]]}]}"#,
        ),
    ] {
        std::fs::write(
            fixture.root.join("config").join(format!("{name}.json")),
            body,
        )
        .unwrap();
    }
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        &fixture.root,
    ))));
    fixture.state.refresh_new_activity(1).await;
    fixture.state.claim_activity_reward(1, 1, 1).await.unwrap();
    let saved = fixture
        .state
        .roles
        .load_items(fixture.role_id)
        .await
        .unwrap();
    assert_eq!(saved[0].entry, 701);
    assert_eq!(saved[0].stack, 2);
    assert_eq!(
        fixture
            .state
            .roles
            .load_currency(fixture.role_id)
            .await
            .unwrap(),
        vec![(7, 5)]
    );
    let role = fixture.state.sessions[&1].role.as_ref().unwrap();
    assert!(role.new_activity.activity_info[&1]
        .activity_param
        .as_ref()
        .unwrap()
        .val
        .as_ref()
        .is_some());
    assert_eq!(
        fixture.state.claim_activity_reward(1, 1, 1).await,
        Err(activities::ERROR_CLAIMED)
    );
}

#[tokio::test]
async fn daily_stage_and_growth_rank_rewards_commit_once() {
    let mut fixture = fixture().await;
    install_card_data(&fixture);
    for (name, body) in [
        (
            "GenericStageRewardsConfig",
            r#"{"1":{"_iID":1,"_iType":7,"_iScore":1,"_iAward":910}}"#,
        ),
        (
            "BecomeStrongerRankConfig",
            r#"{"1":{"_iID":1,"_iStandard":1,"_iReward":910}}"#,
        ),
        (
            "MultiverseGroupConfig",
            r#"{"910":{"_iType":0,"_iValue_default":904}}"#,
        ),
        ("AwardConfig", r#"{"904":[{"_kAward":[[701,2,0]]}]}"#),
    ] {
        std::fs::write(
            fixture.root.join("config").join(format!("{name}.json")),
            body,
        )
        .unwrap();
    }
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        &fixture.root,
    ))));
    fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .daily_activity
        .week_activity = 1;
    fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .growth_class
        .rank_progress = 1;
    fixture.state.claim_stage_reward(1, 1).await.unwrap();
    fixture.state.claim_growth_reward(1, 1).await.unwrap();
    let saved = fixture
        .state
        .roles
        .load_items(fixture.role_id)
        .await
        .unwrap();
    assert_eq!(saved.iter().map(|item| item.stack).sum::<i32>(), 4);
    assert_eq!(
        fixture.state.claim_stage_reward(1, 1).await,
        Err(progression::ERROR_CLAIMED)
    );
    assert_eq!(
        fixture.state.claim_growth_reward(1, 1).await,
        Err(progression::ERROR_CLAIMED)
    );
}

#[tokio::test]
async fn invalid_transform_replies_without_mutating_live_or_durable_role() {
    let mut fixture = fixture().await;
    fixture
        .state
        .transform_job(1, &request(1003))
        .await
        .unwrap();
    let saved = fixture
        .state
        .roles
        .get(fixture.role_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (saved.career, saved.job_level, saved.job_exp),
        (1000, 10, 55)
    );
    let frames = frames(&mut fixture.frames);
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].0, msg_id::TRANSFORM_JOB);
    let response = PlayerTransformJobResp::decode(frames[0].1.as_slice()).unwrap();
    assert_eq!((response.result, response.job_id), (2054, 1003));
}

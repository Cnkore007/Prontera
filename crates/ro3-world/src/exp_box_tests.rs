use super::*;
use ro3_net::Outbound;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(1);

fn temp_root(prefix: &str) -> std::path::PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let seq = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("{prefix}-{}-{nanos}-{seq}", std::process::id()))
}

#[test]
fn exp_box_temp_roots_are_unique_across_threads() {
    let handles: Vec<_> = (0..32)
        .map(|_| std::thread::spawn(|| temp_root("ro3-exp-box-test")))
        .collect();
    let roots: std::collections::HashSet<_> = handles
        .into_iter()
        .map(|handle| handle.join().unwrap())
        .collect();
    assert_eq!(roots.len(), 32);
}

struct Fixture {
    state: LoopState,
    frames: mpsc::Receiver<Outbound>,
    db: Arc<ro3_db::Db>,
    role_id: i64,
    guid: i64,
}

async fn make_fixture() -> Fixture {
    make_fixture_with_limit(99).await
}

async fn make_fixture_with_limit(base_limit: i32) -> Fixture {
    let root = temp_root("ro3-exp-box");
    let config = root.join("config");
    std::fs::create_dir_all(&config).unwrap();
    let limit_table = format!(
        r#"{{"10001":{{"_iID":10001,"_iDay":1,"_iBaseLimit":{base_limit},"_iServerLv":1}}}}"#
    );
    let tables = [
        (
            "BackpackConfig",
            r#"{"0":{"_iID":0,"_iTabCapacity":99},"1":{"_iID":1,"_iTabCapacity":99}}"#,
        ),
        (
            "ItemConfig",
            r#"{
              "501":{"_iID":501,"_iType":9,"_iStackLimit":100},
              "7":{"_iID":7,"_iType":1},
              "607":{"_iID":607,"_iType":9,"_iIsUse":1,"_iGroupUse":1,"_iStackLimit":99,"_iAward":910,"_kAwardperformance":[5]},
              "608":{"_iID":608,"_iType":9,"_iIsUse":1,"_iGroupUse":1,"_iStackLimit":99,"_iAward":911,"_kAwardperformance":[5]},
              "609":{"_iID":609,"_iType":9,"_iIsUse":1,"_iGroupUse":1,"_iSubType":303,"_iStackLimit":99,"_iAward":912},
              "610":{"_iID":610,"_iType":9,"_iIsUse":1,"_iGroupUse":1,"_iStackLimit":99,"_iAward":913}
            }"#,
        ),
        (
            "MultiverseGroupConfig",
            r#"{"910":{"_iType":0,"_iValue_default":904},
                "911":{"_iType":0,"_iValue_default":905},
                "912":{"_iType":0,"_iValue_default":906},
                "913":{"_iType":0,"_iValue_default":907}}"#,
        ),
        (
            "AwardConfig",
            r#"{"904":[{"_kEXP":[1,120]}],
                "905":[{"_kEXP":[1,120],"_kAward":[[501,3,0],[7,5,0]]}],
                "906":[{"_kEXP":[1,120],"_kAward":[[501,3,0]]}],
                "907":[{"_kEXP":[1,2147483647]}]}"#,
        ),
        (
            "BaseLvConfig",
            r#"{"1":{"_iID":1,"_iBaseExp":100,"_iStatusPoint":0,"_iPower":120},
                "2":{"_iID":2,"_iBaseExp":1000,"_iStatusPoint":3,"_iPower":240}}"#,
        ),
        ("BaseLvLimitConfig", limit_table.as_str()),
        (
            "JobLvConfig",
            r#"{"101":{"_iID":101,"_iMaxJobLv":2,"_iJobeExp":20},
                "102":{"_iID":102,"_iMaxJobLv":2,"_iJobeExp":20}}"#,
        ),
        (
            "PublicParamConfig",
            r#"{"BaseToJobConversionPercent":1000}"#,
        ),
        (
            "AttriBaseLvConfig",
            r#"{"1":{"_iID":1,"_kAttrs":[101,10]}}"#,
        ),
    ];
    for (name, contents) in tables {
        std::fs::write(config.join(format!("{name}.json")), contents).unwrap();
    }
    let data = Arc::new(ro3_data::GameData::load(&root));
    let db = Arc::new(ro3_db::Db::open(ro3_db::DbConfig::new(root.join("prontera.db"))).unwrap());
    let roles = Arc::new(RoleStore::new(db.clone(), 6));
    let created = roles
        .create(NewRole {
            account: "exp-box",
            area: 1,
            name: "ExpBox",
            sex: 1,
            career: 1000,
            hair: 3,
            spawn: Spawn::default(),
        })
        .await
        .unwrap();
    let items = vec![ItemRow {
        guid: 1,
        entry: 607,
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
    }];
    roles
        .save_bag(created.id, items.clone(), vec![(7, 50)])
        .await
        .unwrap();
    let properties = player_properties(
        data.as_ref(),
        &created,
        &items,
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
            id: created.id,
            revision: 0,
            scene: 10111,
            pos: [156.0, 0.0, 192.0],
            face: 0.0,
        },
        dirty: false,
        last_save: std::time::Instant::now(),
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
        items,
        currency: vec![(7, 50)],
        item_use_times: Default::default(),
        shop: Default::default(),
        appearance: Default::default(),
        growth: Default::default(),
        task_book: None,
    };
    let (frame_tx, frames) = mpsc::channel(128);
    let mut state = LoopState::new(
        WorldConfig::default(),
        roles,
        Arc::new(ro3_data::WorldData::new(data)),
        Arc::new(WorldMetrics::default()),
        GateAuthRegistry::new(),
        Arc::new(parking_lot::Mutex::new(reconnect::RefusalLimiter::default())),
    );
    state.sessions.insert(
        1,
        Session {
            id: 1,
            account: "exp-box".into(),
            channel: ChannelHandle::test_channel(frame_tx),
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
        db,
        role_id: created.id,
        guid: 1,
    }
}

fn request(fixture: &Fixture, count: i32) -> Vec<u8> {
    ItemUseReq {
        item_guid: fixture.guid,
        item_count: count,
        ..Default::default()
    }
    .encode_to_vec()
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
async fn daily_cap_drops_box_base_exp_but_consumes_boxes_and_keeps_job_exp() {
    let mut fixture = make_fixture_with_limit(1).await;
    fixture
        .state
        .use_item(1, &request(&fixture, 2))
        .await
        .unwrap();
    let role = fixture.state.sessions[&1].role.as_ref().unwrap();
    assert_eq!((role.row.level, role.row.exp), (1, 0));
    assert_eq!((role.row.job_level, role.row.job_exp), (2, 4));
    assert!(role.items.is_empty());
    let saved = fixture
        .state
        .roles
        .get(fixture.role_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((saved.level, saved.exp), (1, 0));
    assert_eq!((saved.job_level, saved.job_exp), (2, 4));
    let frames = frames(&mut fixture.frames);
    assert_eq!(
        ItemUseResp::decode(frames[0].1.as_slice()).unwrap().result,
        0
    );
    assert!(frames.iter().any(|(id, _)| *id == msg_id::ITEMS));
    assert!(!frames
        .iter()
        .any(|(id, _)| *id == msg_id::ONE_PROPERTY_CHANGE));
}

#[tokio::test]
async fn two_boxes_aggregate_exp_before_job_conversion_and_publish_once() {
    let mut fixture = make_fixture().await;
    fixture
        .state
        .use_item(1, &request(&fixture, 2))
        .await
        .unwrap();
    let role = fixture.state.sessions[&1].role.as_ref().unwrap();
    assert_eq!((role.row.level, role.row.exp), (2, 140));
    assert_eq!((role.row.job_level, role.row.job_exp), (2, 4));
    assert!(role.items.is_empty());
    let saved = fixture
        .state
        .roles
        .get(fixture.role_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((saved.level, saved.exp), (2, 140));
    assert_eq!((saved.job_level, saved.job_exp), (2, 4));
    let frames = frames(&mut fixture.frames);
    assert_eq!(frames[0].0, msg_id::USE_ITEM);
    assert_eq!(
        ItemUseResp::decode(frames[0].1.as_slice()).unwrap().result,
        0
    );
    assert_eq!(frames[1].0, msg_id::ITEMS);
    let notices: Vec<_> = frames
        .iter()
        .filter(|(id, _)| *id == msg_id::GET_REWARD)
        .collect();
    assert_eq!(notices.len(), 1);
    let notice = GetRewardNotify::decode(notices[0].1.as_slice()).unwrap();
    assert_eq!(notice.reward_type, vec![5]);
    assert_eq!(notice.rewards[0].item_entry, 100);
    assert_eq!(notice.rewards[0].stack, 240);
    let ids: Vec<_> = frames.iter().map(|(id, _)| *id).collect();
    for expected in [
        msg_id::ROLE_BASE_INFO,
        msg_id::FUNCTION_OPEN,
        msg_id::POWER_CHANGE,
        msg_id::POWER_PACKAGE,
        msg_id::BASE_ATTR,
    ] {
        assert!(ids.contains(&expected), "missing {expected}: {ids:?}");
    }
    assert!(ids.contains(&31008) && ids.contains(&31048));
}

#[tokio::test]
async fn mixed_box_commits_bag_currency_and_progress_and_supports_choice() {
    let mut fixture = make_fixture().await;
    fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .items[0]
        .entry = 608;
    fixture
        .state
        .roles
        .save_bag(
            fixture.role_id,
            fixture.state.sessions[&1]
                .role
                .as_ref()
                .unwrap()
                .items
                .clone(),
            vec![(7, 50)],
        )
        .await
        .unwrap();
    fixture
        .state
        .use_item(1, &request(&fixture, 1))
        .await
        .unwrap();
    let role = fixture.state.sessions[&1].role.as_ref().unwrap();
    assert_eq!(role.items.len(), 2);
    let ordinary = role.items.iter().find(|item| item.entry == 501).unwrap();
    assert_eq!(ordinary.stack, 3);
    assert_eq!(
        role.items
            .iter()
            .find(|item| item.entry == 608)
            .unwrap()
            .stack,
        1
    );
    assert_eq!(role.currency, vec![(7, 55)]);
    assert_eq!((role.row.level, role.row.exp), (2, 20));
    assert_eq!((role.row.job_level, role.row.job_exp), (1, 12));
    let saved = fixture
        .state
        .roles
        .get(fixture.role_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((saved.level, saved.exp), (2, 20));
    assert_eq!((saved.job_level, saved.job_exp), (1, 12));
    assert_eq!(
        fixture
            .state
            .roles
            .load_currency(fixture.role_id)
            .await
            .unwrap(),
        vec![(7, 55)]
    );
    let saved_items = fixture
        .state
        .roles
        .load_items(fixture.role_id)
        .await
        .unwrap();
    assert_eq!(
        saved_items
            .iter()
            .find(|item| item.entry == 501)
            .unwrap()
            .stack,
        3
    );
    assert_eq!(
        saved_items
            .iter()
            .find(|item| item.entry == 608)
            .unwrap()
            .stack,
        1
    );
    let frames = frames(&mut fixture.frames);
    let notice = frames
        .iter()
        .find(|(id, _)| *id == msg_id::GET_REWARD)
        .unwrap();
    let notice = GetRewardNotify::decode(notice.1.as_slice()).unwrap();
    let goods: Vec<_> = notice
        .rewards
        .iter()
        .map(|item| (item.item_entry, item.stack))
        .collect();
    assert_eq!(goods, vec![(7, 5), (100, 120), (501, 3)]);

    let mut choice = make_fixture().await;
    choice
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .items[0]
        .entry = 609;
    let body = ItemUseReq {
        item_guid: choice.guid,
        item_count: 1,
        item_param: vec![ro3_proto::romsg::ItemUseParamInfo {
            var: Some(ItemUseParam::SelfChooseGift(
                ro3_proto::romsg::item_use_param_info::SelfChooseGift {
                    choose_gift: HashMap::from([(1, 1)]),
                },
            )),
        }],
        ..Default::default()
    };
    choice
        .state
        .use_item(1, &body.encode_to_vec())
        .await
        .unwrap();
    let role = choice.state.sessions[&1].role.as_ref().unwrap();
    assert_eq!((role.row.level, role.row.exp), (2, 20));
    assert_eq!(role.items.len(), 1);
    assert_eq!((role.items[0].entry, role.items[0].stack), (609, 1));
}

#[tokio::test]
async fn malformed_or_overflowing_exp_refuses_before_consumption() {
    let mut fixture = make_fixture().await;
    fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .items[0]
        .entry = 610;
    fixture
        .state
        .use_item(1, &request(&fixture, 2))
        .await
        .unwrap();
    let role = fixture.state.sessions[&1].role.as_ref().unwrap();
    assert_eq!(role.items[0].stack, 2);
    assert_eq!((role.row.level, role.row.exp), (1, 0));
    let frames = frames(&mut fixture.frames);
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].0, msg_id::USE_ITEM);
    assert_ne!(
        ItemUseResp::decode(frames[0].1.as_slice()).unwrap().result,
        0
    );
    assert_eq!(
        fixture
            .state
            .roles
            .load_items(fixture.role_id)
            .await
            .unwrap()[0]
            .stack,
        2
    );
}

#[tokio::test]
async fn failed_progress_commit_leaves_live_and_durable_state_unchanged() {
    assert_failed_commit(
        "CREATE TRIGGER fail_progress BEFORE UPDATE OF level ON role
         BEGIN SELECT RAISE(ABORT, 'injected'); END;",
    )
    .await;
}

#[tokio::test]
async fn failed_bag_commit_leaves_live_and_durable_state_unchanged() {
    assert_failed_commit(
        "CREATE TRIGGER fail_bag BEFORE INSERT ON item
         BEGIN SELECT RAISE(ABORT, 'injected'); END;",
    )
    .await;
}

async fn assert_failed_commit(trigger: &str) {
    let trigger = trigger.to_owned();
    let mut fixture = make_fixture().await;
    fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .items[0]
        .entry = 608;
    let before = fixture.state.sessions[&1]
        .role
        .as_ref()
        .unwrap()
        .items
        .clone();
    fixture
        .state
        .roles
        .save_bag(fixture.role_id, before.clone(), vec![(7, 50)])
        .await
        .unwrap();
    fixture
        .db
        .write(move |connection| {
            connection.execute_batch(&trigger)?;
            Ok(())
        })
        .await
        .unwrap();
    fixture
        .state
        .use_item(1, &request(&fixture, 1))
        .await
        .unwrap();
    let role = fixture.state.sessions[&1].role.as_ref().unwrap();
    assert_eq!(role.items, before);
    assert_eq!(role.currency, vec![(7, 50)]);
    assert_eq!((role.row.level, role.row.exp), (1, 0));
    assert_eq!((role.row.job_level, role.row.job_exp), (1, 0));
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
            .unwrap(),
        before
    );
    assert_eq!(
        fixture
            .state
            .roles
            .load_currency(fixture.role_id)
            .await
            .unwrap(),
        vec![(7, 50)]
    );
    let frames = frames(&mut fixture.frames);
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].0, msg_id::USE_ITEM);
    assert_ne!(
        ItemUseResp::decode(frames[0].1.as_slice()).unwrap().result,
        0
    );
}

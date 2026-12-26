use super::*;
use crate::{
    player_properties, power_unit, BaseAttrInfo, ChannelHandle, DbStorageHoleInfo, LoopState,
    NewRole, PowerSnapshot, RoleInWorld, RoleStore, Session, Spawn, WorldConfig, WorldData,
    WorldMetrics,
};
use ro3_net::Outbound;
use ro3_proto::phonest::EntityMessage;
use std::cell::RefCell;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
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

async fn make_fixture(base_exp: i64, initial_exp: i64) -> Fixture {
    make_fixture_with_limit(base_exp, initial_exp, 99).await
}

async fn make_fixture_with_limit(base_exp: i64, initial_exp: i64, base_limit: i32) -> Fixture {
    static NEXT_DIR: AtomicU64 = AtomicU64::new(1);
    let seq = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "ro3-task-delivery-{}-{nonce}-{seq}",
        std::process::id()
    ));
    let config = root.join("config");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::create_dir_all(root.join("sceneeditor")).unwrap();
    let tables = serde_json::json!({
        "TaskConfig": {"7": {
            "_iTaskID": 7,
            "_iIfReset": 1,
            "_iIfGiveUp": 1,
            "_kAcceptTask": [3],
            "_kDeliverTask": [3],
            "_kProgressTarget": [[104001, 9, 10, 11]],
            "_kEXECAction": [["20", "1", "1"]],
            "_kEXP": [1, base_exp],
            "_iAward": 910
        }, "8": {
            "_iTaskID": 8,
            "_kEXECAction": [["36", "11"]]
        }, "9": {
            "_iTaskID": 9,
            "_kAcceptTask": [3],
            "_kDeliverTask": [3],
            "_kProgressTarget": [[104002, 150001, 1]]
        }, "10": {
            "_iTaskID": 10,
            "_kAcceptTask": [3],
            "_kDeliverTask": [3],
            "_kProgressTarget": [[104003, 10, 5]]
        }, "11": {
            "_iTaskID": 11,
            "_kAcceptTask": [3],
            "_kDeliverTask": [3],
            "_kProgressTarget": [[104003, 10, 5]]
        }, "12": {
            "_iTaskID": 12,
            "_kAcceptTask": [3],
            "_kDeliverTask": [3],
            "_kProgressTarget": [[103042, 2, 2]]
        }, "13": {
            "_iTaskID": 13,
            "_kAcceptTask": [3],
            "_kDeliverTask": [3],
            "_kProgressTarget": [[101002, 1]]
        }, "14": {
            "_iTaskID": 14,
            "_kAcceptTask": [3],
            "_kDeliverTask": [3],
            "_kProgressTarget": [[104004, 7]]
        }, "15": {
            "_iTaskID": 15,
            "_kAcceptTask": [3],
            "_kDeliverTask": [3],
            "_kProgressTarget": [[101019, 1]]
        }, "16": {
            "_iTaskID": 16,
            "_kAcceptTask": [3],
            "_kDeliverTask": [3],
            "_kProgressTarget": [[103050, 1, 2]]
        }, "17": {
            "_iTaskID": 17,
            "_kAcceptTask": [3],
            "_kDeliverTask": [3],
            "_kProgressTarget": [[103051, 1, 2, 1]]
        }, "18": {
            "_iTaskID": 18,
            "_kAcceptTask": [3],
            "_kDeliverTask": [3],
            "_kProgressTarget": [[103046, 901, 1]]
        }, "19": {
            "_iTaskID": 19,
            "_kAcceptTask": [3],
            "_kDeliverTask": [3],
            "_kProgressTarget": [[104001, 9, 10, 11]],
            "_kTrack": [["142", "10", "9"]]
        }, "20": {
            "_iTaskID": 20,
            "_iTaskType": 1,
            "_kAcceptTask": [1],
            "_kDeliverTask": [3],
            "_kProgressTarget": [[104001, 9, 10, 11]]
        }, "100": {
            "_iTaskID": 100,
            "_kAcceptTask": [3],
            "_kDeliverTask": [3],
            "_kProgressTarget": [[106701, 1]]
        }},
        "ActionConfig": {
            "1": {"_iID": 1, "_iEXECHost": 0},
            "20": {"_iID": 20, "_iEXECHost": 2},
            "36": {"_iID": 36, "_iEXECHost": 0},
            "41": {"_iID": 41, "_iEXECHost": 0},
            "345": {"_iID": 345, "_iEXECHost": 0},
            "621": {"_iID": 621, "_iEXECHost": 1}
        },
        "JobConfig": {
            "1000": {"_iID": 1000, "_iJobRank": 1, "_iParentId": 0},
            "1100": {"_iID": 1100, "_iParentId": 1000, "_iNotTransformJob": 1, "_iJobRank": 2}
        },
        "NPCConfig": {"9": {"_iID": 9, "_iInteractID": [901]}},
        "ItemConfig": {
            "1": {"_iID": 1, "_iType": 2, "_iStackLimit": 99},
            "2": {"_iID": 2, "_iType": 2, "_iStackLimit": 99, "_iIsUse": 1,
                  "_iGroupUse": 1, "_iUseEffect": [[100, 1, 0, 0]]},
            "7": {"_iID": 7, "_iType": 1},
            "3": {"_iID": 3, "_iType": 5, "_iQuality": 1, "_iStackLimit": 1,
                  "_iEquipPart": 2, "_iLevelNeed": 1},
            "1253013": {"_iID": 1253013, "_iType": 9, "_iStackLimit": 9999},
            "1253014": {"_iID": 1253014, "_iType": 9, "_iStackLimit": 9999}
        },
        "MultiverseGroupConfig": {"910": {"_iType": 0, "_iValue_default": 904}},
        "AwardConfig": {"904": [{"_kEXP": [1, 30], "_kAward": [[7, 5, 0]]}]},
        "BaseLvConfig": {
            "1": {"_iID": 1, "_iBaseExp": 100, "_iStatusPoint": 3},
            "2": {"_iID": 2, "_iBaseExp": 1000, "_iStatusPoint": 3}
        },
        "BaseLvLimitConfig": {"10001": {"_iID": 10001, "_iBaseLimit": base_limit}},
        "FunctionConfig": {"44": {"_iID": 44, "_kOpenCondition": 1}},
        "LC_ConditionList": {"1": {"m_kSubConditionList": [{"m_kData": [4004, 7]}]}},
        "JobLvConfig": {
            "101": {"_iID": 101, "_iMaxJobLv": 2, "_iJobeExp": 20},
            "201": {"_iID": 201, "_iMaxJobLv": 50},
            "202": {"_iID": 202, "_iJobeExp": 0},
            "203": {"_iID": 203, "_iJobeExp": 100}
        },
        "MapConfig": {"10": {"_iID": 10, "_kName": [2], "_kResSceneEditorName": "quest"}}
    });
    for (name, rows) in tables.as_object().unwrap() {
        std::fs::write(
            config.join(format!("{name}.json")),
            serde_json::to_vec(rows).unwrap(),
        )
        .unwrap();
    }
    std::fs::write(
        root.join("sceneeditor/quest.json"),
        serde_json::to_vec(&serde_json::json!({
            "m_kAllPoints": {
                "9": {"position": {"x": 0.0, "y": 0.0, "z": 0.0}, "direction": 0.0}
            },
            "kNpcList": {
                "0": {"NpcTag": 2, "IsServerNpc": true, "NpcId": 9,
                      "x": 0.0, "y": 0.0, "z": 0.0, "FaceDirection": 0.0, "Id": 9}
            },
            "m_kRegins": {
                "5": {"center": {"x": 0.0, "y": 0.0, "z": 0.0}, "width": 2.0, "length": 2.0,
                      "actions": "36|11", "shapeType": 2, "direction": 0.0}
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let data = Arc::new(ro3_data::GameData::load(&root));
    let db = Arc::new(ro3_db::Db::open(ro3_db::DbConfig::new(root.join("prontera.db"))).unwrap());
    let roles = Arc::new(RoleStore::new(db.clone(), 6));
    let mut created = roles
        .create(NewRole {
            account: "task-delivery",
            area: 1,
            name: "TaskDelivery",
            sex: 1,
            career: 1000,
            hair: 3,
            spawn: Spawn::default(),
        })
        .await
        .unwrap();
    created.exp = initial_exp;
    created.job_exp = 7;
    roles
        .save_progress(
            created.id,
            created.level,
            created.exp,
            created.job_level,
            created.job_exp,
        )
        .await
        .unwrap();
    let items = vec![ro3_db::ItemRow {
        guid: 1,
        entry: 1,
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
    let role_id = created.id;
    let hp = crate::property_value(&properties, crate::attr::HP).max(1);
    let sp = crate::property_value(&properties, crate::attr::SP).max(0);
    let role = RoleInWorld {
        row: created,
        scene: 10,
        scene_generation: 1,
        instance_id: 0,
        pos: [0.0, 0.0, 0.0],
        face: 0.0,
        scene_loading: false,
        scene_loading_deadline_ms: 0,
        scene_recovery_required: false,
        checkpoint: crate::Checkpoint {
            id: role_id,
            revision: 0,
            scene: 10,
            pos: [0.0, 0.0, 0.0],
            face: 0.0,
        },
        dirty: false,
        last_save: std::time::Instant::now(),
        retry_after: None,
        properties,
        speed_cm: 300,
        allowance: crate::walk::WalkAllowance::default(),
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
        control: crate::UnitControl::default(),
        stat_plans: BaseAttrInfo::default(),
        auto_decompose: crate::AutoDecomposeSetting::default(),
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
            package: Default::default(),
        },
        items,
        currency: vec![(7, 50)],
        item_use_times: Default::default(),
        shop: Default::default(),
        appearance: Default::default(),
        growth: Default::default(),
        task_book: None,
    };
    let (frame_tx, frames) = mpsc::channel(256);
    let mut state = LoopState::new(
        WorldConfig::default(),
        roles,
        Arc::new(WorldData::new(data)),
        Arc::new(WorldMetrics::default()),
        crate::GateAuthRegistry::new(),
        Arc::new(parking_lot::Mutex::new(
            crate::reconnect::RefusalLimiter::default(),
        )),
    );
    state.sessions.insert(
        1,
        Session {
            id: 1,
            account: "task-delivery".into(),
            channel: ChannelHandle::test_channel(frame_tx),
            self_pending: false,
            reload_generation: None,
            deferred: RefCell::new(crate::DeferredGame::default()),
            stage: crate::Stage::InWorld,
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
    state.scenes.insert(10, HashSet::from([1]));
    Fixture {
        state,
        frames,
        role_id,
        root,
    }
}

async fn stored_book(fixture: &Fixture) -> DbTaskInfo {
    let role = fixture.role_id;
    fixture
        .state
        .roles
        .db()
        .read(move |conn| {
            let bytes: Vec<u8> =
                conn.query_row("SELECT task_book FROM role WHERE id = ?1", [role], |row| {
                    row.get(0)
                })?;
            Ok(bytes)
        })
        .await
        .map(|bytes| DbTaskInfo::decode(bytes.as_slice()).unwrap())
        .unwrap()
}

async fn accept_and_progress(fixture: &mut Fixture) {
    fixture.state.tasks_login_sync(1).await;
    fixture
        .state
        .handle_task_message(
            1,
            TASK_ACCEPT,
            &TaskAcceptReq { id: 7, npc_id: 0 }.encode_to_vec(),
        )
        .await
        .unwrap();
    assert_eq!(stored_book(fixture).await.infos[&7].status, TASK_RUNNING);
    fixture
        .state
        .handle_task_message(
            1,
            CLIENT_NPC_INTERACT,
            &ClientNpcInteractReq {
                npc_uid: 0,
                dialog_id: 11,
                areapointid: 9,
                sort_id: 0,
            }
            .encode_to_vec(),
        )
        .await
        .unwrap();
    let book = stored_book(fixture).await;
    assert_eq!(book.infos[&7].status, TASK_FINISH);
    assert_eq!(book.infos[&7].complete_num, vec![1]);
}

async fn deliver(fixture: &mut Fixture) {
    fixture
        .state
        .handle_task_message(
            1,
            TASK_DELIVERY,
            &TaskDeliveryReq {
                req: vec![ro3_proto::romsg::TaskDeliverySingleReq { id: 7, npc_id: 0 }],
            }
            .encode_to_vec(),
        )
        .await
        .unwrap();
}

fn frames(fixture: &mut Fixture) -> Vec<(u32, Vec<u8>)> {
    let mut out = Vec::new();
    while let Ok(Outbound::Frame { body, .. }) = fixture.frames.try_recv() {
        let message = EntityMessage::decode(body).unwrap();
        let (id, payload) = message.parameters.split_at(4);
        out.push((u32::from_le_bytes(id.try_into().unwrap()), payload.to_vec()));
    }
    out
}

fn frame_ids(fixture: &mut Fixture) -> Vec<u32> {
    frames(fixture).into_iter().map(|(id, _)| id).collect()
}

fn last_function_open(fixture: &mut Fixture) -> crate::FunctionOpenInfoIncrement {
    frames(fixture)
        .into_iter()
        .rev()
        .find(|(id, _)| *id == crate::msg_id::FUNCTION_OPEN)
        .map(|(_, body)| crate::FunctionOpenInfoIncrement::decode(body.as_slice()).unwrap())
        .expect("function sync")
}

#[tokio::test]
async fn quest_delivery_commits_accept_dialog_economy_and_progress_through_db() {
    let mut fixture = make_fixture(40, 20).await;
    accept_and_progress(&mut fixture).await;
    deliver(&mut fixture).await;
    let book = stored_book(&fixture).await;
    assert_eq!(book.infos[&7].status, TASK_STATUS_DELIVERY);
    assert_eq!(book.infos[&7].complete_num, vec![1]);
    assert_eq!(book.complete_task_num[&7], 1);
    let saved = fixture
        .state
        .roles
        .get(fixture.role_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((saved.level, saved.exp), (1, 90));
    assert_eq!((saved.job_level, saved.job_exp), (1, 7));
    let items = fixture
        .state
        .roles
        .load_items(fixture.role_id)
        .await
        .unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!((items[0].entry, items[0].stack), (1, 1));
    assert_eq!(
        fixture
            .state
            .roles
            .load_currency(fixture.role_id)
            .await
            .unwrap(),
        vec![(7, 55)]
    );
    let receipts: i64 = fixture
        .state
        .roles
        .db()
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM operation_receipt WHERE command_kind = 'cd13a/task-delivery'",
                [],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(receipts, 1);
    let role = fixture.state.sessions[&1].role.as_ref().unwrap();
    assert_eq!((role.row.level, role.row.exp), (1, 90));
    assert_eq!((role.row.job_level, role.row.job_exp), (1, 7));
    assert_eq!(role.currency, vec![(7, 55)]);
    let ids = frame_ids(&mut fixture);
    assert!(ids.contains(&crate::msg_id::ROLE_BASE_INFO), "{ids:?}");
    assert!(
        !ids.contains(&crate::msg_id::ONE_PROPERTY_CHANGE),
        "{ids:?}"
    );
}

#[tokio::test]
async fn task_follow_reset_and_give_up_persist_authoritative_state() {
    let mut fixture = make_fixture(40, 20).await;
    accept_and_progress(&mut fixture).await;
    let _ = frames(&mut fixture);

    fixture
        .state
        .handle_task_message(
            1,
            TASK_FOLLOW,
            &TaskFollowReq {
                id: 7,
                follow: true,
            }
            .encode_to_vec(),
        )
        .await
        .unwrap();
    assert!(stored_book(&fixture).await.infos[&7].follow);
    let response = frames(&mut fixture)
        .into_iter()
        .find(|(id, _)| *id == TASK_FOLLOW)
        .map(|(_, body)| TaskFollowResp::decode(body.as_slice()).unwrap())
        .unwrap();
    assert_eq!(response.result, 0);

    fixture
        .state
        .handle_task_message(1, TASK_RESET, &TaskResetReq { id: 7 }.encode_to_vec())
        .await
        .unwrap();
    let reset = stored_book(&fixture).await;
    assert_eq!(reset.infos[&7].status, TASK_RUNNING);
    assert_eq!(reset.infos[&7].complete_num, vec![0]);
    let response = frames(&mut fixture)
        .into_iter()
        .find(|(id, _)| *id == TASK_RESET)
        .map(|(_, body)| TaskResetResp::decode(body.as_slice()).unwrap())
        .unwrap();
    assert_eq!(response.result, 0);

    fixture
        .state
        .handle_task_message(1, TASK_GIVE_UP, &TaskGiveUpReq { id: 7 }.encode_to_vec())
        .await
        .unwrap();
    assert!(!stored_book(&fixture).await.infos.contains_key(&7));
    let response = frames(&mut fixture)
        .into_iter()
        .find(|(id, _)| *id == TASK_GIVE_UP)
        .map(|(_, body)| TaskGiveUpResp::decode(body.as_slice()).unwrap())
        .unwrap();
    assert_eq!(response.result, 0);
}

#[tokio::test]
async fn task_npc_chat_records_only_delivered_configured_chats() {
    let mut fixture = make_fixture(40, 20).await;
    let mut book = fixture.state.task_book(1);
    book.infos.insert(
        8,
        TaskInfo {
            task_id: 8,
            status: TASK_STATUS_DELIVERY,
            ..Default::default()
        },
    );
    fixture.state.store_task(1, book, None);

    fixture
        .state
        .handle_task_message(
            1,
            TASK_NPC_CHAT,
            &TaskNpcChatReq { chat_id: 11 }.encode_to_vec(),
        )
        .await
        .unwrap();
    assert_eq!(stored_book(&fixture).await.npc_chat_ids[&11], 1);
    let response = frames(&mut fixture)
        .into_iter()
        .find(|(id, _)| *id == TASK_NPC_CHAT)
        .map(|(_, body)| TaskNpcChatResp::decode(body.as_slice()).unwrap())
        .unwrap();
    assert_eq!(response.result, 0);

    fixture
        .state
        .handle_task_message(
            1,
            TASK_NPC_CHAT,
            &TaskNpcChatReq { chat_id: 12 }.encode_to_vec(),
        )
        .await
        .unwrap();
    let response = frames(&mut fixture)
        .into_iter()
        .find(|(id, _)| *id == TASK_NPC_CHAT)
        .map(|(_, body)| TaskNpcChatResp::decode(body.as_slice()).unwrap())
        .unwrap();
    assert_eq!(response.result, ERROR_TASK_REQUIREMENTS);
}

#[tokio::test]
async fn task_branch_selection_requires_pending_authoritative_offer() {
    let mut fixture = make_fixture(40, 20).await;
    let mut book = fixture.state.task_book(1);
    book.wait_select_branch.insert(5, 1);
    fixture.state.store_task(1, book, None);

    fixture
        .state
        .handle_task_message(
            1,
            TASK_SELECT_BRANCH,
            &SelectTaskQuestBranchReq { branch_id: 5 }.encode_to_vec(),
        )
        .await
        .unwrap();
    let stored = stored_book(&fixture).await;
    assert!(stored.select_branch[&5]);
    assert!(stored.wait_select_branch.is_empty());
    let response = frames(&mut fixture)
        .into_iter()
        .find(|(id, _)| *id == TASK_SELECT_BRANCH)
        .map(|(_, body)| SelectTaskQuestBranchResp::decode(body.as_slice()).unwrap())
        .unwrap();
    assert_eq!(response.req.unwrap().branch_id, 5);

    fixture
        .state
        .handle_task_message(
            1,
            TASK_SELECT_BRANCH,
            &SelectTaskQuestBranchReq { branch_id: 6 }.encode_to_vec(),
        )
        .await
        .unwrap();
    assert!(frames(&mut fixture)
        .iter()
        .any(|(id, body)| *id == crate::msg_id::API_ERROR
            && ApiErrorMsg::decode(body.as_slice()).unwrap().error_code
                == i64::from(ERROR_TASK_REQUIREMENTS)));
}

#[tokio::test]
async fn kill_targets_commit_with_rewards_in_one_transaction() {
    let mut fixture = make_fixture(40, 20).await;
    fixture.state.tasks_login_sync(1).await;
    fixture
        .state
        .handle_task_message(
            1,
            TASK_ACCEPT,
            &TaskAcceptReq { id: 9, npc_id: 0 }.encode_to_vec(),
        )
        .await
        .unwrap();
    let accepted = stored_book(&fixture).await;
    assert_eq!(accepted.infos[&9].status, TASK_RUNNING);
    assert_eq!(
        fixture.state.task_index.defs[&9].targets,
        vec![vec![104002, 150001, 1]]
    );
    fixture.state.role_owner.insert(fixture.role_id, 1);
    let _ = frames(&mut fixture);
    fixture.state.pending_kill_rewards.push(crate::PendingKill {
        role: fixture.role_id,
        monster_uid: 777,
        npc_id: 150001,
        monster_level: 1,
        scene_entry: 10,
        mvp: Some(crate::mvp::Marker {
            cfg_id: 9,
            last_award: 0,
            ui_level: 1,
        }),
    });
    fixture.state.settle_kill_rewards().await;
    let book = stored_book(&fixture).await;
    assert_eq!(book.infos[&9].complete_num, vec![1]);
    assert_eq!(book.infos[&9].status, TASK_FINISH);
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
}

#[tokio::test]
async fn area_reports_require_proximity_and_commit_task_progress() {
    let mut fixture = make_fixture(40, 20).await;
    fixture.state.tasks_login_sync(1).await;
    for task in [11, 10] {
        fixture
            .state
            .handle_task_message(
                1,
                TASK_ACCEPT,
                &TaskAcceptReq {
                    id: task,
                    npc_id: 0,
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
    }
    let _ = frames(&mut fixture);
    fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .pos = [100.0, 0.0, 0.0];
    fixture
        .state
        .handle_task_message(
            1,
            CLIENT_ENTER_AREA,
            &ClientEnterAreaReq { area_id: 5 }.encode_to_vec(),
        )
        .await
        .unwrap();
    assert_eq!(stored_book(&fixture).await.infos[&11].complete_num, vec![0]);

    fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .pos = [0.0, 0.0, 0.0];
    fixture
        .state
        .handle_task_message(
            1,
            CLIENT_ENTER_AREA,
            &ClientEnterAreaReq { area_id: 5 }.encode_to_vec(),
        )
        .await
        .unwrap();
    let book = stored_book(&fixture).await;
    assert_eq!(book.infos[&10].status, TASK_FINISH);
    assert_eq!(book.infos[&11].status, TASK_FINISH);
}

#[tokio::test]
async fn item_use_targets_commit_with_the_bag_transaction() {
    let mut fixture = make_fixture(40, 20).await;
    fixture.state.tasks_login_sync(1).await;
    fixture
        .state
        .handle_task_message(
            1,
            TASK_ACCEPT,
            &TaskAcceptReq { id: 12, npc_id: 0 }.encode_to_vec(),
        )
        .await
        .unwrap();
    let item = ro3_db::ItemRow {
        guid: 2,
        entry: 2,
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
    };
    let mut items = fixture.state.sessions[&1]
        .role
        .as_ref()
        .unwrap()
        .items
        .clone();
    items.push(item);
    let currency = fixture.state.sessions[&1]
        .role
        .as_ref()
        .unwrap()
        .currency
        .clone();
    fixture
        .state
        .roles
        .save_bag(fixture.role_id, items.clone(), currency.clone())
        .await
        .unwrap();
    let role = fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap();
    role.items = items;
    role.currency = currency;

    fixture
        .state
        .use_item(
            1,
            &ro3_proto::romsg::ItemUseReq {
                item_guid: 2,
                item_count: 2,
                ..Default::default()
            }
            .encode_to_vec(),
        )
        .await
        .unwrap();
    let book = stored_book(&fixture).await;
    assert_eq!(book.infos[&12].complete_num, vec![2]);
    assert_eq!(book.infos[&12].status, TASK_FINISH);
    assert!(fixture
        .state
        .roles
        .load_items(fixture.role_id)
        .await
        .unwrap()
        .iter()
        .all(|item| item.guid != 2));
}

#[tokio::test]
async fn settle_auto_accepts_and_auto_delivers_a_chain_with_one_task_sync() {
    let mut fixture = make_fixture(0, 0).await;
    fixture.state.tasks_login_sync(1).await;
    let _ = frames(&mut fixture);
    for (id, pre) in [(21, Vec::new()), (22, vec![21])] {
        fixture.state.task_index.defs.insert(
            id,
            ro3_data::tasks::TaskDef {
                id,
                task_type: 1,
                stronger_rank: 0,
                pre,
                condition: 0,
                if_reset: 0,
                if_give_up: 0,
                accept: 1,
                deliver: 1,
                targets: vec![vec![TARGET_BASE_LEVEL, 1]],
                award: 0,
                exp: 0,
                exp_valid: true,
                accept_args: vec![1],
                deliver_args: vec![1],
                accept_actions: Vec::new(),
                exec_actions: Vec::new(),
                track: Vec::new(),
            },
        );
    }
    fixture.state.settle_tasks(1).await;
    let book = stored_book(&fixture).await;
    assert_eq!(book.infos[&21].status, TASK_STATUS_DELIVERY);
    assert_eq!(book.infos[&22].status, TASK_STATUS_DELIVERY);
    assert_eq!(
        frame_ids(&mut fixture)
            .into_iter()
            .filter(|id| *id == TASK_INFO_SYNC)
            .count(),
        1
    );
}

#[tokio::test]
async fn login_evaluates_passive_level_rank_and_task_done_targets() {
    let mut fixture = make_fixture(40, 20).await;
    fixture.state.tasks_login_sync(1).await;
    for task in [13, 14, 15, 16, 17] {
        fixture
            .state
            .handle_task_message(
                1,
                TASK_ACCEPT,
                &TaskAcceptReq {
                    id: task,
                    npc_id: 0,
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
    }
    fixture.state.tasks_login_sync(1).await;
    let book = stored_book(&fixture).await;
    assert_eq!(book.infos[&13].status, TASK_FINISH);
    assert_eq!(book.infos[&15].status, TASK_FINISH);
    assert_eq!(book.infos[&16].status, TASK_FINISH);
    assert_eq!(book.infos[&17].status, TASK_FINISH);
    assert_eq!(book.infos[&14].status, TASK_RUNNING);

    accept_and_progress(&mut fixture).await;
    deliver(&mut fixture).await;
    fixture.state.tasks_login_sync(1).await;
    assert_eq!(stored_book(&fixture).await.infos[&14].status, TASK_FINISH);
}

#[tokio::test]
async fn client_interaction_targets_require_nearby_configured_npc() {
    let mut fixture = make_fixture(40, 20).await;
    fixture.state.tasks_login_sync(1).await;
    fixture
        .state
        .handle_task_message(
            1,
            TASK_ACCEPT,
            &TaskAcceptReq { id: 18, npc_id: 0 }.encode_to_vec(),
        )
        .await
        .unwrap();
    let _ = frames(&mut fixture);
    fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .pos = [100.0, 0.0, 0.0];
    fixture
        .state
        .handle_task_message(
            1,
            TRIGGER_TASK_EVENT,
            &TriggerTaskEventReq {
                task_id: 901,
                goal_count: 1,
            }
            .encode_to_vec(),
        )
        .await
        .unwrap();
    let response = frames(&mut fixture)
        .into_iter()
        .find(|(id, _)| *id == TRIGGER_TASK_EVENT)
        .map(|(_, body)| TriggerTaskEventResp::decode(body.as_slice()).unwrap())
        .unwrap();
    assert_eq!(response.result, ERROR_TASK_REQUIREMENTS);
    assert_eq!(stored_book(&fixture).await.infos[&18].complete_num, vec![0]);

    fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .pos = [0.0, 0.0, 0.0];
    fixture
        .state
        .handle_task_message(
            1,
            TRIGGER_TASK_EVENT,
            &TriggerTaskEventReq {
                task_id: 901,
                goal_count: 1,
            }
            .encode_to_vec(),
        )
        .await
        .unwrap();
    let response = frames(&mut fixture)
        .into_iter()
        .find(|(id, _)| *id == TRIGGER_TASK_EVENT)
        .map(|(_, body)| TriggerTaskEventResp::decode(body.as_slice()).unwrap())
        .unwrap();
    assert_eq!(response.result, 0);
    assert_eq!(stored_book(&fixture).await.infos[&18].status, TASK_FINISH);
}

#[tokio::test]
async fn task_track_teleport_uses_the_running_tasks_authored_point() {
    let mut fixture = make_fixture(40, 20).await;
    fixture.state.tasks_login_sync(1).await;
    fixture
        .state
        .handle_task_message(
            1,
            TASK_ACCEPT,
            &TaskAcceptReq { id: 19, npc_id: 0 }.encode_to_vec(),
        )
        .await
        .unwrap();
    fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .pos = [50.0, 0.0, 0.0];
    fixture
        .state
        .handle_task_message(
            1,
            TASK_TRACK_TELEPORT,
            &TaskTrackTeleportReq { task_id: 19 }.encode_to_vec(),
        )
        .await
        .unwrap();
    assert_eq!(
        fixture.state.sessions[&1].role.as_ref().unwrap().pos,
        [0.0, 0.0, 0.0]
    );
}

#[tokio::test]
async fn login_auto_accepts_ready_main_side_and_connect_tasks_once() {
    let mut fixture = make_fixture(40, 20).await;
    fixture.state.tasks_login_sync(1).await;
    assert_eq!(stored_book(&fixture).await.infos[&20].status, TASK_RUNNING);
    fixture.state.tasks_login_sync(1).await;
    let book = stored_book(&fixture).await;
    assert_eq!(book.infos[&20].status, TASK_RUNNING);
    assert_eq!(book.infos.keys().filter(|id| **id == 20).count(), 1);
}

#[tokio::test]
async fn pyd_download_finishes_only_the_configured_task_once() {
    let mut fixture = make_fixture(40, 20).await;
    fixture.state.tasks_login_sync(1).await;
    fixture
        .state
        .handle_task_message(
            1,
            TASK_ACCEPT,
            &TaskAcceptReq { id: 100, npc_id: 0 }.encode_to_vec(),
        )
        .await
        .unwrap();
    let _ = frames(&mut fixture);
    fixture
        .state
        .handle_task_message(
            1,
            FINISH_PYD_TASK,
            &FinishPydTaskReq::default().encode_to_vec(),
        )
        .await
        .unwrap();
    let response = frames(&mut fixture)
        .into_iter()
        .find(|(id, _)| *id == FINISH_PYD_TASK)
        .map(|(_, body)| FinishPydTaskResp::decode(body.as_slice()).unwrap())
        .unwrap();
    assert_eq!(response.result, 0);
    assert_eq!(stored_book(&fixture).await.infos[&100].status, TASK_FINISH);

    fixture
        .state
        .handle_task_message(
            1,
            FINISH_PYD_TASK,
            &FinishPydTaskReq::default().encode_to_vec(),
        )
        .await
        .unwrap();
    let response = frames(&mut fixture)
        .into_iter()
        .find(|(id, _)| *id == FINISH_PYD_TASK)
        .map(|(_, body)| FinishPydTaskResp::decode(body.as_slice()).unwrap())
        .unwrap();
    assert_eq!(response.result, ERROR_TASK_STATUS);
}

#[tokio::test]
async fn quest_exp_crosses_base_level_threshold_with_remainder_and_publishes_level_up() {
    let mut fixture = make_fixture(80, 20).await;
    accept_and_progress(&mut fixture).await;
    let _ = frame_ids(&mut fixture);
    deliver(&mut fixture).await;
    let expected = fixture.state.world_data.data().apply_exp_on_day(
        1000,
        Progress {
            level: 1,
            exp: 20,
            job_level: 1,
            job_exp: 7,
        },
        110,
        0,
        1,
    );
    let saved = fixture
        .state
        .roles
        .get(fixture.role_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (saved.level, saved.exp, saved.job_level, saved.job_exp),
        (
            expected.level,
            expected.exp,
            expected.job_level,
            expected.job_exp
        )
    );
    assert_eq!((expected.level, expected.exp), (2, 30));
    let role = fixture.state.sessions[&1].role.as_ref().unwrap();
    assert_eq!(
        (
            role.row.level,
            role.row.exp,
            role.row.job_level,
            role.row.job_exp
        ),
        (
            expected.level,
            expected.exp,
            expected.job_level,
            expected.job_exp
        )
    );
    let ids = frame_ids(&mut fixture);
    let pos = |msg_id| {
        ids.iter()
            .position(|&id| id == msg_id)
            .unwrap_or_else(|| panic!("missing msg_id {msg_id} in {ids:?}"))
    };
    assert!(pos(crate::msg_id::ITEMS) < pos(crate::msg_id::ROLE_BASE_INFO));
    assert!(pos(crate::msg_id::ROLE_BASE_INFO) < pos(crate::msg_id::BASE_ATTR));
    assert!(pos(crate::msg_id::BASE_ATTR) < pos(crate::msg_id::ONE_PROPERTY_CHANGE));
    assert!(pos(crate::msg_id::ONE_PROPERTY_CHANGE) < pos(crate::msg_id::AOI_ATTR_CHANGE));
    assert!(pos(crate::msg_id::AOI_ATTR_CHANGE) < pos(TASK_DELIVERY));
    assert!(pos(TASK_DELIVERY) < pos(TASK_INFO_SYNC));
    assert_eq!(
        ids.iter()
            .filter(|&&id| id == crate::msg_id::ONE_PROPERTY_CHANGE)
            .count(),
        1
    );
}

#[tokio::test]
async fn daily_cap_drops_quest_base_exp_but_still_commits_task_rewards() {
    let mut fixture = make_fixture_with_limit(80, 20, 1).await;
    accept_and_progress(&mut fixture).await;
    deliver(&mut fixture).await;
    let saved = fixture
        .state
        .roles
        .get(fixture.role_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((saved.level, saved.exp), (1, 0));
    assert_eq!(saved.job_exp, 7, "quest job EXP policy is unchanged");
    assert_eq!(
        fixture
            .state
            .roles
            .load_currency(fixture.role_id)
            .await
            .unwrap(),
        vec![(7, 55)]
    );
    let ids = frame_ids(&mut fixture);
    assert!(ids.contains(&TASK_DELIVERY));
    assert!(!ids.contains(&crate::msg_id::ONE_PROPERTY_CHANGE));
}

#[tokio::test]
async fn delivered_task_condition_updates_function_sync_after_commit() {
    let mut fixture = make_fixture(1, 0).await;
    accept_and_progress(&mut fixture).await;
    assert!(!last_function_open(&mut fixture)
        .function_open_infos
        .contains_key(&44));
    deliver(&mut fixture).await;
    let open = last_function_open(&mut fixture);
    assert!(open.function_open_infos.contains_key(&44));
    assert_eq!(
        stored_book(&fixture).await.infos[&7].status,
        TASK_STATUS_DELIVERY
    );
}

#[tokio::test]
async fn overflowing_quest_exp_refuses_delivery_without_consuming_or_writing() {
    let mut fixture = make_fixture(10, i64::MAX - 1).await;
    accept_and_progress(&mut fixture).await;
    let before = stored_book(&fixture).await;
    deliver(&mut fixture).await;
    assert_eq!(stored_book(&fixture).await, before);
    let saved = fixture
        .state
        .roles
        .get(fixture.role_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((saved.level, saved.exp), (1, i64::MAX - 1));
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
    assert_eq!(
        fixture
            .state
            .roles
            .load_currency(fixture.role_id)
            .await
            .unwrap(),
        vec![(7, 50)]
    );
    let role = fixture.state.sessions[&1].role.as_ref().unwrap();
    assert_eq!((role.row.level, role.row.exp), (1, i64::MAX - 1));
    assert_eq!(role.items[0].stack, 2);
}

#[tokio::test]
async fn task_delivery_cas_conflict_leaves_db_and_live_state_unchanged() {
    let mut fixture = make_fixture(40, 20).await;
    accept_and_progress(&mut fixture).await;
    let _ = frame_ids(&mut fixture);

    let mut competing = stored_book(&fixture).await;
    competing.complete_task_num.insert(999, 1);
    let competing_bytes = competing.encode_to_vec();
    let role_id = fixture.role_id;
    let written = competing_bytes.clone();
    fixture
        .state
        .roles
        .db()
        .write(move |conn| {
            conn.execute(
                "UPDATE role SET task_book = ?2 WHERE id = ?1",
                rusqlite::params![role_id, written],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    deliver(&mut fixture).await;

    assert_eq!(stored_book(&fixture).await, competing);
    let saved = fixture
        .state
        .roles
        .get(fixture.role_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((saved.level, saved.exp), (1, 20));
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
    assert_eq!(
        fixture
            .state
            .roles
            .load_currency(fixture.role_id)
            .await
            .unwrap(),
        vec![(7, 50)]
    );
    let role = fixture.state.sessions[&1].role.as_ref().unwrap();
    assert_eq!((role.row.level, role.row.exp), (1, 20));
    assert_eq!(role.items[0].stack, 2);
    assert_eq!(role.currency, vec![(7, 50)]);

    let emitted = frames(&mut fixture);
    assert!(emitted.iter().any(|(id, body)| {
        *id == crate::msg_id::API_ERROR
            && ApiErrorMsg::decode(body.as_slice())
                .map(|msg| msg.error_code == i64::from(ERROR_UNKNOWN))
                .unwrap_or(false)
    }));
    let delivery_resp = emitted
        .iter()
        .find_map(|(id, body)| {
            (*id == TASK_DELIVERY).then(|| TaskDeliveryResp::decode(body.as_slice()).unwrap())
        })
        .expect("TASK_DELIVERY response");
    assert!(delivery_resp.data.is_empty());
}

#[tokio::test]
async fn task_delivery_mixed_batch_commits_valid_and_refuses_invalid_and_duplicate() {
    let mut fixture = make_fixture(40, 20).await;
    accept_and_progress(&mut fixture).await;
    let _ = frame_ids(&mut fixture);

    fixture
        .state
        .handle_task_message(
            1,
            TASK_DELIVERY,
            &TaskDeliveryReq {
                req: vec![
                    ro3_proto::romsg::TaskDeliverySingleReq { id: 999, npc_id: 0 },
                    ro3_proto::romsg::TaskDeliverySingleReq { id: 7, npc_id: 0 },
                    ro3_proto::romsg::TaskDeliverySingleReq { id: 7, npc_id: 0 },
                ],
            }
            .encode_to_vec(),
        )
        .await
        .unwrap();

    let book = stored_book(&fixture).await;
    assert_eq!(book.infos[&7].status, TASK_STATUS_DELIVERY);
    assert_eq!(book.complete_task_num[&7], 1);
    let saved = fixture
        .state
        .roles
        .get(fixture.role_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((saved.level, saved.exp), (1, 90));

    let emitted = frames(&mut fixture);
    let error_codes: Vec<i64> = emitted
        .iter()
        .filter(|(id, _)| *id == crate::msg_id::API_ERROR)
        .map(|(_, body)| ApiErrorMsg::decode(body.as_slice()).unwrap().error_code)
        .collect();
    assert_eq!(
        error_codes,
        vec![
            i64::from(ERROR_TASK_NO_CONFIG),
            i64::from(ERROR_TASK_STATUS)
        ]
    );

    let delivery_resp = emitted
        .iter()
        .find_map(|(id, body)| {
            (*id == TASK_DELIVERY).then(|| TaskDeliveryResp::decode(body.as_slice()).unwrap())
        })
        .expect("TASK_DELIVERY response");
    assert_eq!(delivery_resp.data.len(), 1);
    assert_eq!(delivery_resp.data[0].id, 7);
    assert_eq!(delivery_resp.data[0].result, 0);

    let ids: Vec<u32> = emitted.iter().map(|(id, _)| *id).collect();
    let pos = |msg_id| ids.iter().position(|&id| id == msg_id).unwrap();
    assert!(pos(crate::msg_id::ITEMS) < pos(crate::msg_id::ROLE_BASE_INFO));
    assert!(pos(crate::msg_id::ROLE_BASE_INFO) < pos(TASK_DELIVERY));
    assert!(pos(TASK_DELIVERY) < pos(TASK_INFO_SYNC));
}

#[tokio::test]
async fn load_task_book_preserves_unknown_progress_when_export_is_partial() {
    let fixture = make_fixture(40, 20).await;
    let mut book = DbTaskInfo::default();
    book.infos.insert(
        999,
        TaskInfo {
            task_id: 999,
            status: TASK_RUNNING,
            complete_num: vec![3],
            ..Default::default()
        },
    );
    book.complete_task_num.insert(999, 2);
    let raw = book.encode_to_vec();
    let raw_for_db = raw.clone();
    fixture
        .state
        .roles
        .db()
        .write(move |conn| {
            conn.execute(
                "UPDATE role SET task_book = ?2 WHERE id = ?1",
                rusqlite::params![fixture.role_id, raw_for_db],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let (loaded, stored) = load_task_book(&fixture.state, fixture.role_id)
        .await
        .unwrap();
    assert_eq!(loaded.infos[&999].complete_num, vec![3]);
    assert_eq!(loaded.complete_task_num[&999], 2);
    assert_eq!(stored.as_deref(), Some(raw.as_slice()));

    let persisted: Vec<u8> = fixture
        .state
        .roles
        .db()
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT task_book FROM role WHERE id = ?1",
                [fixture.role_id],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(persisted, raw);
}

#[tokio::test]
async fn load_task_book_propagates_sqlite_errors_instead_of_returning_empty_book() {
    let fixture = make_fixture(40, 20).await;
    fixture
        .state
        .roles
        .db()
        .write(|conn| {
            conn.execute_batch("ALTER TABLE role DROP COLUMN task_book;")?;
            Ok(())
        })
        .await
        .unwrap();

    let err = load_task_book(&fixture.state, fixture.role_id)
        .await
        .expect_err("missing task_book column must surface as a SQLite error");
    assert!(
        err.to_string().contains("task_book"),
        "unexpected error: {err}"
    );
}

#[tokio::test]
async fn task_book_cache_is_scoped_to_role_and_evicted_on_session_removal() {
    let mut fixture = make_fixture(40, 20).await;
    accept_and_progress(&mut fixture).await;
    assert!(fixture.state.sessions[&1]
        .role
        .as_ref()
        .unwrap()
        .task_book
        .as_ref()
        .is_some_and(|(book, _)| book.infos.contains_key(&7)));

    let removed = fixture.state.sessions.remove(&1).unwrap();
    assert!(fixture.state.task_entry(1).is_none());

    let mut fresh_role = removed.role.unwrap();
    fresh_role.task_book = None;
    let (frame_tx, _frames) = mpsc::channel(16);
    fixture.state.sessions.insert(
        1,
        Session {
            id: 1,
            account: "task-delivery".into(),
            channel: ChannelHandle::test_channel(frame_tx),
            self_pending: false,
            reload_generation: None,
            deferred: RefCell::new(crate::DeferredGame::default()),
            stage: crate::Stage::InWorld,
            role: Some(fresh_role),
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
    assert!(fixture.state.task_entry(1).is_none());
}

fn novice_item(guid: i64, entry: i32, stack: i32, pack: i32, grid: i32) -> ro3_db::ItemRow {
    ro3_db::ItemRow {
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

fn novice_task(
    id: i64,
    task_type: i32,
    pre: &[i64],
    deliver: &[i64],
    targets: Vec<Vec<i64>>,
    exec_actions: Vec<Vec<String>>,
) -> ro3_data::tasks::TaskDef {
    ro3_data::tasks::TaskDef {
        id,
        task_type,
        stronger_rank: 0,
        pre: pre.to_vec(),
        condition: 0,
        if_reset: 0,
        if_give_up: 0,
        accept: 1,
        deliver: deliver[0],
        targets,
        award: 0,
        exp: 0,
        exp_valid: true,
        accept_args: vec![1],
        deliver_args: deliver.to_vec(),
        accept_actions: Vec::new(),
        exec_actions,
        track: Vec::new(),
    }
}

async fn novice_dialog(fixture: &mut Fixture, dialog_id: i32) {
    fixture
        .state
        .handle_task_message(
            1,
            CLIENT_NPC_INTERACT,
            &ClientNpcInteractReq {
                npc_uid: 0,
                dialog_id,
                areapointid: 9,
                sort_id: 0,
            }
            .encode_to_vec(),
        )
        .await
        .unwrap();
    fixture.state.settle_tasks(1).await;
}

async fn novice_area(fixture: &mut Fixture) {
    fixture
        .state
        .handle_task_message(
            1,
            CLIENT_ENTER_AREA,
            &ClientEnterAreaReq { area_id: 5 }.encode_to_vec(),
        )
        .await
        .unwrap();
    fixture.state.settle_tasks(1).await;
}

async fn novice_deliver(fixture: &mut Fixture, id: i64) {
    fixture
        .state
        .handle_task_message(
            1,
            TASK_DELIVERY,
            &TaskDeliveryReq {
                req: vec![ro3_proto::romsg::TaskDeliverySingleReq { id, npc_id: 9 }],
            }
            .encode_to_vec(),
        )
        .await
        .unwrap();
    fixture.state.settle_tasks(1).await;
}

#[tokio::test]
async fn novice_main_story_reaches_first_job_change() {
    let mut fixture = make_fixture(0, 0).await;
    let role_id = fixture.role_id;
    let currency = fixture.state.sessions[&1]
        .role
        .as_ref()
        .unwrap()
        .currency
        .clone();
    let mut items = fixture.state.sessions[&1]
        .role
        .as_ref()
        .unwrap()
        .items
        .clone();
    items.extend([
        novice_item(10, 1253013, 5, 1, 0),
        novice_item(11, 1253014, 5, 1, 0),
        novice_item(12, 3, 1, 2, 1),
        novice_item(13, 3, 1, 2, 2),
        novice_item(14, 3, 1, 2, 3),
    ]);
    fixture
        .state
        .roles
        .save_bag(role_id, items.clone(), currency.clone())
        .await
        .unwrap();
    let role = fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap();
    role.items = items;
    role.currency = currency;

    let tasks = [
        novice_task(
            101000,
            1,
            &[999999],
            &[1],
            vec![vec![TARGET_DIALOG, 9, 10, 11]],
            vec![],
        ),
        novice_task(
            101010,
            1,
            &[101000],
            &[1],
            vec![vec![TARGET_AREA, 10, 5]],
            vec![vec!["36".into(), "5350019".into()]],
        ),
        novice_task(
            101020,
            1,
            &[101010],
            &[1],
            vec![vec![TARGET_DIALOG, 9, 10, 12]],
            vec![],
        ),
        novice_task(
            101030,
            1,
            &[101020],
            &[1],
            vec![vec![TARGET_COLLECT, 1253013, 5]],
            vec![],
        ),
        novice_task(
            101040,
            1,
            &[101030],
            &[1],
            vec![vec![TARGET_BASE_LEVEL, 1]],
            vec![],
        ),
        novice_task(
            101050,
            1,
            &[101040],
            &[1],
            vec![vec![TARGET_EQUIPMENT_QUALITY, 1, 1]],
            vec![],
        ),
        novice_task(
            101060,
            1,
            &[101050],
            &[1],
            vec![vec![TARGET_BASE_LEVEL, 1]],
            vec![],
        ),
        novice_task(
            101070,
            18,
            &[101060],
            &[2, 9, 10, 9, 0],
            vec![vec![TARGET_SUBMIT, 1253013, 5, 1]],
            vec![vec!["345".into(), "1300018".into()]],
        ),
        novice_task(
            101080,
            1,
            &[101070],
            &[1],
            vec![vec![TARGET_COLLECT, 1253014, 5]],
            vec![],
        ),
        novice_task(
            101090,
            18,
            &[101080],
            &[2, 9, 10, 9, 0],
            vec![vec![TARGET_SUBMIT, 1253014, 5, 1]],
            vec![],
        ),
        novice_task(
            101100,
            1,
            &[101090],
            &[1],
            vec![vec![TARGET_EQUIPMENT_QUALITY, 1, 3]],
            vec![],
        ),
        novice_task(
            101110,
            1,
            &[101100],
            &[1],
            vec![vec![TARGET_BASE_LEVEL, 1]],
            vec![],
        ),
        novice_task(
            101120,
            1,
            &[101110],
            &[1],
            vec![vec![TARGET_AREA, 10, 5]],
            vec![vec!["41".into(), "12".into()], vec!["621".into()]],
        ),
        novice_task(
            101122,
            1,
            &[101120],
            &[1],
            vec![vec![TARGET_AREA, 10, 5]],
            vec![vec![
                "1".into(),
                "TOPBAR".into(),
                "UI_Sys_GrowthManualPopPanel".into(),
                "1".into(),
            ]],
        ),
        novice_task(
            101130,
            1,
            &[101122],
            &[1],
            vec![vec![TARGET_AREA, 10, 5]],
            vec![vec!["36".into(), "5350021".into()]],
        ),
        novice_task(
            102000,
            1,
            &[101130],
            &[1],
            vec![vec![TARGET_DIALOG, 9, 10, 14]],
            vec![],
        ),
        novice_task(
            102005,
            1,
            &[102000],
            &[1],
            vec![vec![TARGET_DIALOG, 9, 10, 15]],
            vec![],
        ),
        novice_task(
            102010,
            1,
            &[102005],
            &[1],
            vec![vec![TARGET_AREA, 10, 5]],
            vec![vec!["36".into(), "5350018".into()]],
        ),
        novice_task(
            102011,
            1,
            &[102010],
            &[1],
            vec![vec![TARGET_DIALOG, 9, 10, 16]],
            vec![],
        ),
        novice_task(
            102012,
            1,
            &[102011],
            &[1],
            vec![vec![TARGET_BASE_LEVEL, 1]],
            vec![],
        ),
        novice_task(
            102013,
            1,
            &[102012],
            &[1],
            vec![vec![TARGET_BASE_LEVEL, 1]],
            vec![],
        ),
        novice_task(
            102014,
            1,
            &[102011],
            &[1],
            vec![vec![TARGET_DIALOG, 9, 10, 17]],
            vec![],
        ),
        novice_task(
            102015,
            1,
            &[102014],
            &[1],
            vec![vec![TARGET_CLIENT_INTERACT, 901, 1]],
            vec![],
        ),
        novice_task(
            102016,
            1,
            &[102015],
            &[1],
            vec![vec![TARGET_JOB_CHANGE, 1000]],
            vec![],
        ),
    ];
    fixture.state.task_index.defs.clear();
    for task in tasks {
        fixture.state.task_index.defs.insert(task.id, task);
    }

    fixture.state.tasks_login_sync(1).await;
    assert_eq!(
        stored_book(&fixture).await.infos[&101000].status,
        TASK_RUNNING
    );

    novice_dialog(&mut fixture, 11).await;
    assert_eq!(
        stored_book(&fixture).await.infos[&101010].status,
        TASK_RUNNING
    );
    novice_area(&mut fixture).await;
    assert_eq!(
        stored_book(&fixture).await.infos[&101020].status,
        TASK_RUNNING
    );
    novice_dialog(&mut fixture, 12).await;
    assert_eq!(
        stored_book(&fixture).await.infos[&101070].status,
        TASK_FINISH
    );

    novice_deliver(&mut fixture, 101070).await;
    assert_eq!(
        stored_book(&fixture).await.infos[&101090].status,
        TASK_FINISH
    );
    assert!(fixture
        .state
        .roles
        .load_items(role_id)
        .await
        .unwrap()
        .iter()
        .all(|item| item.entry != 1253013));

    novice_deliver(&mut fixture, 101090).await;
    assert_eq!(
        stored_book(&fixture).await.infos[&101120].status,
        TASK_RUNNING
    );
    assert!(fixture
        .state
        .roles
        .load_items(role_id)
        .await
        .unwrap()
        .iter()
        .all(|item| item.entry != 1253014));

    novice_area(&mut fixture).await;
    assert_eq!(
        stored_book(&fixture).await.infos[&101122].status,
        TASK_RUNNING
    );
    novice_area(&mut fixture).await;
    assert_eq!(
        stored_book(&fixture).await.infos[&101130].status,
        TASK_RUNNING
    );
    novice_area(&mut fixture).await;
    assert_eq!(
        stored_book(&fixture).await.infos[&102000].status,
        TASK_RUNNING
    );

    novice_dialog(&mut fixture, 14).await;
    assert_eq!(
        stored_book(&fixture).await.infos[&102005].status,
        TASK_RUNNING
    );
    novice_dialog(&mut fixture, 15).await;
    assert_eq!(
        stored_book(&fixture).await.infos[&102010].status,
        TASK_RUNNING
    );
    novice_area(&mut fixture).await;
    assert_eq!(
        stored_book(&fixture).await.infos[&102011].status,
        TASK_RUNNING
    );
    novice_dialog(&mut fixture, 16).await;
    assert_eq!(
        stored_book(&fixture).await.infos[&102014].status,
        TASK_RUNNING
    );
    novice_dialog(&mut fixture, 17).await;
    assert_eq!(
        stored_book(&fixture).await.infos[&102015].status,
        TASK_RUNNING
    );

    fixture
        .state
        .handle_task_message(
            1,
            TRIGGER_TASK_EVENT,
            &TriggerTaskEventReq {
                task_id: 901,
                goal_count: 1,
            }
            .encode_to_vec(),
        )
        .await
        .unwrap();
    fixture.state.settle_tasks(1).await;
    let before_job_change = stored_book(&fixture).await;
    assert_eq!(before_job_change.infos[&102016].status, TASK_RUNNING);
    assert_eq!(before_job_change.infos[&102016].complete_num, vec![0]);

    {
        let role = fixture
            .state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap();
        role.row.level = 10;
        role.row.job_level = 10;
        role.row.job_exp = 0;
    }
    fixture
        .state
        .roles
        .save_progress(role_id, 10, 0, 10, 0)
        .await
        .unwrap();
    fixture
        .state
        .transform_job(
            1,
            &ro3_proto::romsg::PlayerTransformJobReq { job_id: 1100 }.encode_to_vec(),
        )
        .await
        .unwrap();
    fixture.state.settle_tasks(1).await;

    assert_eq!(
        stored_book(&fixture).await.infos[&102016].status,
        TASK_STATUS_DELIVERY
    );
    assert_eq!(
        fixture
            .state
            .roles
            .get(role_id)
            .await
            .unwrap()
            .unwrap()
            .career,
        1100
    );
}

#[tokio::test]
async fn equipping_equipment_settles_quality_targets() {
    use ro3_proto::romsg::{EquipItemOprReq, EquipItemOprType, EquipPosType};

    let mut fixture = make_fixture(0, 0).await;
    let role_id = fixture.role_id;
    let currency = fixture.state.sessions[&1]
        .role
        .as_ref()
        .unwrap()
        .currency
        .clone();
    let mut items = fixture.state.sessions[&1]
        .role
        .as_ref()
        .unwrap()
        .items
        .clone();
    let mut equipment = novice_item(12, 3, 1, 1, 0);
    equipment.attrs.insert(3, 1);
    items.push(equipment);
    fixture
        .state
        .roles
        .save_bag(role_id, items.clone(), currency.clone())
        .await
        .unwrap();
    let role = fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap();
    role.items = items;
    role.currency = currency;
    let task = novice_task(
        101050,
        1,
        &[],
        &[1],
        vec![vec![TARGET_EQUIPMENT_QUALITY, 1, 1]],
        vec![],
    );
    fixture.state.task_index.defs.clear();
    fixture.state.task_index.defs.insert(task.id, task);

    fixture.state.tasks_login_sync(1).await;
    assert_eq!(
        stored_book(&fixture).await.infos[&101050].status,
        TASK_RUNNING
    );
    assert_eq!(
        stored_book(&fixture).await.infos[&101050].complete_num,
        vec![0]
    );

    fixture
        .state
        .equip_item(
            1,
            &EquipItemOprReq {
                opr: EquipItemOprType::EquipOprTypeEquip as i32,
                pos: EquipPosType::MainHand as i32,
                item_guid: 12,
            }
            .encode_to_vec(),
        )
        .await
        .unwrap();
    let response = frames(&mut fixture)
        .into_iter()
        .find(|(id, _)| *id == crate::msg_id::EQUIP_OPR)
        .map(|(_, body)| ro3_proto::romsg::EquipItemOprResp::decode(body.as_slice()).unwrap())
        .unwrap();
    assert_eq!(response.result, 0);
    fixture.state.settle_pending_tasks().await;
    assert_eq!(
        stored_book(&fixture).await.infos[&101050].status,
        TASK_STATUS_DELIVERY
    );
}

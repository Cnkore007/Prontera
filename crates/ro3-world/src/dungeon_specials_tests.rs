use prost::Message;

use super::dungeon_specials;
use super::msg_id;
use super::tests::chat_outputs;
const INSTANCE: i64 = 91001;
const SCENE: i64 = 2100011;

fn write_json(root: &std::path::Path, name: &str, value: serde_json::Value) {
    std::fs::write(
        root.join("data/config").join(name),
        serde_json::to_vec(&value).unwrap(),
    )
    .unwrap();
}

async fn training_state() -> (
    super::LoopState,
    tokio::sync::mpsc::Receiver<ro3_net::Outbound>,
    super::tests::TestRoot,
) {
    let (mut state, mut rx, cleanup) = super::tests::dungeon_progress_state().await;
    let root = cleanup.0.clone();
    write_json(
        &root,
        "NewActivityConfig.json",
        serde_json::json!({"119":{"_iID":119,"_kOpenCondition":0,"_kStartTime":[1,0],"_kEndTime":[1,2000000000]}}),
    );
    write_json(
        &root,
        "DungeonConfig.json",
        serde_json::json!({
            "2100009":{"_iID":2100009,"_iGamePlayType":21,"_iRoleCntLimit":1},
            "2100011":{"_iID":2100011,"_iGamePlayType":21,"_iRoleCntLimit":1}
        }),
    );
    write_json(
        &root,
        "NPCConfig.json",
        serde_json::json!({
            "3500000":{"_iID":3500000,"_iNPCType":1,"_iLevel":1,"_iAttribute":9002,"_iAI":20000001,"_iCamp":2,"_iElement":1,"_iRace":2,"_iSize":2},
            "3500001":{"_iID":3500001,"_iNPCType":1,"_iLevel":1,"_iAttribute":9002,"_iAI":20000001,"_iCamp":2,"_iElement":1,"_iRace":2,"_iSize":2}
        }),
    );
    write_json(
        &root,
        "AIConfig.json",
        serde_json::json!({"20000001":{"_iID":20000001,"_iRoamDis":0,"_iRoamTime":2000,"_iViewRange":0,"_iChaseDistance":0}}),
    );
    write_json(
        &root,
        "AttriMonsterConfig.json",
        serde_json::json!({"9002":{"_iID":9002,"_kAttri":[[101,1000],[102,10],[103,5],[104,1],[105,3],[106,2],[109,12],[110,8],[111,1],[113,140]]}}),
    );
    write_json(
        &root,
        "PublicParamConfig.json",
        serde_json::json!({"0":{"_iID":0,"TrainingChallengeTimeLimit":60}}),
    );
    let map = serde_json::json!({
        "m_kBornPoints":[{"isDefault":true,"position":{"x":400.0,"y":0.0,"z":500.0},"direction":0.0}],
        "m_kAllPoints":{"1":{"position":{"x":400.0,"y":0.0,"z":500.0},"direction":0.0}},
        "kNpcList":{}
    });
    for name in ["map_train", "map_challenge"] {
        std::fs::write(
            root.join("data/sceneeditor").join(format!("{name}.json")),
            serde_json::to_vec(&map).unwrap(),
        )
        .unwrap();
    }
    write_json(
        &root,
        "MapConfig.json",
        serde_json::json!({
            "2100009":{"_iID":2100009,"_kName":[1],"_kResSceneEditorName":"map_train","_iMapResourceID":501},
            "2100011":{"_iID":2100011,"_kName":[1],"_kResSceneEditorName":"map_challenge","_iMapResourceID":501}
        }),
    );
    state.world_data = std::sync::Arc::new(super::WorldData::new(std::sync::Arc::new(
        ro3_data::GameData::load(root.join("data")),
    )));
    state.task_index = ro3_data::tasks::TaskIndex::new(state.world_data.data());
    state.monster_templates.clear();
    let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
    {
        let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
        role.scene = SCENE;
        role.row.scene_entry = SCENE;
        role.instance_id = INSTANCE;
        role.scene_loading = false;
        role.dead = false;
    }
    state.role_owner.insert(role_id, 1);
    state.live_transports.insert(1);
    state.join_scene(1);
    let _ = chat_outputs(&mut rx);
    (state, rx, cleanup)
}

async fn store_task_book(
    state: &super::LoopState,
    role_id: i64,
    book: &ro3_proto::romsg::DbTaskInfo,
) -> Vec<u8> {
    let bytes = book.encode_to_vec();
    crate::tasks::save_task_book(state.roles.db(), role_id, None, bytes.clone())
        .await
        .unwrap();
    bytes
}

fn running_task(task_id: i64) -> ro3_proto::romsg::TaskInfo {
    ro3_proto::romsg::TaskInfo {
        task_id,
        status: 2,
        complete_num: vec![0],
        ..Default::default()
    }
}

fn tower_attempt(instance_id: i64) -> dungeon_specials::TowerAttempt {
    dungeon_specials::TowerAttempt {
        instance_id,
        layer_config_id: 1,
        floor: 1,
        scene: SCENE,
        started_at_ms: 0,
        ends_at_ms: 60_000,
        spawned: 0,
        killed: Default::default(),
        settled: false,
        session_id: 1,
        loaded: true,
        spawns: Vec::new(),
        hp_ratio: 10_000,
        damage_ratio: 10_000,
        suppression_taken: 0,
        suppression_dealt: 0,
        suppression_buff: 0,
        first_reward: 0,
        next_spawn_ms: 0,
        floor_json: serde_json::json!({"_iPetOnBattle":1}),
        dead_pet_ids: Default::default(),
        pet_ids: vec![0; 4],
        owned_pets: Default::default(),
    }
}

#[tokio::test]
async fn training_countdown_is_authoritative_and_damage_starts_after_it() {
    let (mut state, mut rx, _cleanup) = training_state().await;
    state.training_attempts.insert(
        1,
        dungeon_specials::TrainingAttempt {
            instance_id: INSTANCE,
            dummy_uid: 0,
            challenge: true,
            race: 2,
            element: 1,
            size: 2,
            running: false,
            begin_ms: 0,
            end_ms: 0,
            damage: 0,
            settled: false,
            finishing: false,
        },
    );
    let template = state.monster_template(3500001).unwrap();
    let dummy = state.spawn_monster(
        SCENE,
        INSTANCE,
        template,
        ro3_data::SpawnPoint {
            id: 1,
            x: 400.0,
            y: 0.0,
            z: 500.0,
            face: 0.0,
            config_id: 3500001,
        },
        -1,
        0,
    );
    state.monsters.get_mut(&dummy.uid).unwrap().scripted_idle = true;
    state.monsters.get_mut(&dummy.uid).unwrap().training_dummy = true;
    state.training_attempts.get_mut(&1).unwrap().dummy_uid = dummy.uid;
    let _ = chat_outputs(&mut rx);
    assert!(
        state
            .training_client_event(
                1,
                &ro3_proto::romsg::ClientDungeonEvent {
                    str_cmd: "OnPileChallengeStart".into(),
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
    );
    let attempt = state.training_attempts[&1].clone();
    assert!(attempt.running);
    assert!(attempt.begin_ms > super::now_ms());
    assert_eq!(attempt.end_ms - attempt.begin_ms, 60_000);
    state.record_training_damage(INSTANCE, dummy.uid, 100);
    assert_eq!(state.training_attempts[&1].damage, 0);
    let frames = chat_outputs(&mut rx);
    let snapshot = frames
        .iter()
        .find(|(id, body)| {
            *id == msg_id::DUNGEON_BASE_INFO
                && ro3_proto::romsg::DungeonBaseInfoNotify::decode(body.as_slice())
                    .unwrap()
                    .dungeon_id
                    == INSTANCE
        })
        .map(|(_, body)| ro3_proto::romsg::DungeonBaseInfoNotify::decode(body.as_slice()).unwrap())
        .unwrap();
    assert_eq!(snapshot.stage, 105);
    assert_eq!(
        snapshot
            .vars
            .iter()
            .find(|var| var.var_id == 3500000)
            .unwrap()
            .vi64,
        vec![attempt.end_ms as i64]
    );
    assert_eq!(
        snapshot
            .vars
            .iter()
            .find(|var| var.var_id == 302)
            .unwrap()
            .vi64,
        vec![3000, 50074]
    );
    assert_eq!(
        snapshot
            .vars
            .iter()
            .find(|var| var.var_id == 301)
            .unwrap()
            .vi64,
        vec![attempt.begin_ms as i64]
    );
    state.training_attempts.get_mut(&1).unwrap().begin_ms = 0;
    state.record_training_damage(INSTANCE, dummy.uid, 1234);
    assert_eq!(state.training_attempts[&1].damage, 1234);
}

#[tokio::test]
async fn training_finish_persists_result_and_advances_dummy_challenge_once() {
    let (mut state, mut rx, cleanup) = training_state().await;
    let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
    write_json(
        &cleanup.0,
        "TaskConfig.json",
        serde_json::json!({
            "10200120": {
                "_iTaskID": 10200120,
                "_iTaskType": 2,
                "_kPreTask": [],
                "_kAcceptTask": [1],
                "_kDeliverTask": [0],
                "_kProgressTarget": [[210006, 1]],
                "_kAcceptAction": [],
                "_kEXECAction": [],
                "_kTrack": []
            }
        }),
    );
    state.world_data = std::sync::Arc::new(super::WorldData::new(std::sync::Arc::new(
        ro3_data::GameData::load(cleanup.0.join("data")),
    )));
    state.task_index = ro3_data::tasks::TaskIndex::new(state.world_data.data());
    let mut book = ro3_proto::romsg::DbTaskInfo::default();
    book.infos.insert(
        10200120,
        ro3_proto::romsg::TaskInfo {
            task_id: 10200120,
            status: 2,
            complete_num: vec![0],
            ..Default::default()
        },
    );
    let book_bytes = book.encode_to_vec();
    crate::tasks::save_task_book(state.roles.db(), role_id, None, book_bytes.clone())
        .await
        .unwrap();
    state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .task_book = Some((book, Some(book_bytes)));
    let previous = state
        .roles
        .load_dungeon_state(role_id)
        .await
        .unwrap()
        .unwrap_or_default();
    state
        .roles
        .save_dungeon_state(role_id, None, previous.clone())
        .await
        .unwrap();
    state.training_attempts.insert(
        1,
        dungeon_specials::TrainingAttempt {
            instance_id: INSTANCE,
            dummy_uid: 0,
            challenge: true,
            race: 2,
            element: 1,
            size: 2,
            running: true,
            begin_ms: super::now_ms().saturating_sub(60_000),
            end_ms: super::now_ms(),
            damage: 123_456,
            settled: false,
            finishing: false,
        },
    );
    let _ = chat_outputs(&mut rx);
    state.finish_training(1, SCENE, 2057, 123_456).await;
    assert_eq!(
        state
            .roles
            .load_training_state(role_id)
            .await
            .unwrap()
            .map(|bytes| {
                ro3_proto::romsg::DbTrainingGroundInfo::decode(bytes.as_slice()).unwrap()
            }),
        Some(ro3_proto::romsg::DbTrainingGroundInfo {
            max_dps: 2057,
            ..Default::default()
        })
    );
    let (book, _) = state.sessions[&1]
        .role
        .as_ref()
        .unwrap()
        .task_book
        .clone()
        .unwrap();
    assert_eq!(book.infos[&10200120].complete_num, vec![1]);
    state.finish_training(1, SCENE, 2057, 123_456).await;
    let (book, _) = state.sessions[&1]
        .role
        .as_ref()
        .unwrap()
        .task_book
        .clone()
        .unwrap();
    assert_eq!(book.infos[&10200120].complete_num, vec![1]);
    let saved = crate::tasks::load_task_book(&state, role_id)
        .await
        .unwrap()
        .0;
    assert_eq!(saved.infos[&10200120].complete_num, vec![1]);
}

#[tokio::test]
async fn training_update_requires_the_open_practice_attempt_and_keeps_the_saved_dummy() {
    let (mut state, _rx, _cleanup) = training_state().await;
    let template = state.monster_template(3500000).unwrap();
    let dummy = state.spawn_monster(
        SCENE,
        INSTANCE,
        template,
        ro3_data::SpawnPoint {
            id: 1,
            x: 400.0,
            y: 0.0,
            z: 500.0,
            face: 0.0,
            config_id: 3500000,
        },
        -1,
        0,
    );
    state.monsters.get_mut(&dummy.uid).unwrap().scripted_idle = true;
    state.monsters.get_mut(&dummy.uid).unwrap().training_dummy = true;
    state.training_attempts.insert(
        1,
        dungeon_specials::TrainingAttempt {
            instance_id: INSTANCE,
            dummy_uid: dummy.uid,
            challenge: false,
            race: 2,
            element: 1,
            size: 2,
            running: false,
            begin_ms: 0,
            end_ms: 0,
            damage: 0,
            settled: false,
            finishing: false,
        },
    );
    state.sessions.get_mut(&1).unwrap().self_pending = false;
    let request = ro3_proto::romsg::TrainingUpdateWoodNpcAttrReq {
        race: 3,
        element: 4,
        body_type: 1,
        ..Default::default()
    }
    .encode_to_vec();
    let (tx, response_rx) = tokio::sync::mpsc::channel(64);
    state.sessions.get_mut(&1).unwrap().channel = ro3_net::ChannelHandle::test_channel(tx);
    state.live_channels.insert(state.sessions[&1].channel.id());
    let mut rx = response_rx;
    state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .scene = 0;
    state.training_update(1, &request).await.unwrap();
    let frames = chat_outputs(&mut rx);
    let response = frames
        .iter()
        .find(|(id, _)| *id == dungeon_specials::TRAINING_UPDATE)
        .map(|(_, body)| {
            ro3_proto::romsg::TrainingUpdateWoodNpcAttrResp::decode(body.as_slice()).unwrap()
        })
        .unwrap();
    assert_ne!(response.result, 0);
    assert_eq!(state.training_attempts[&1].dummy_uid, dummy.uid);
    assert!(state.monsters.contains_key(&dummy.uid));
    assert_eq!(state.training_attempts[&1].race, 2);
}

#[tokio::test]
async fn training_cannot_settle_after_leaving_or_while_another_finish_is_pending() {
    let (mut state, mut rx, _cleanup) = training_state().await;
    let attempt = dungeon_specials::TrainingAttempt {
        instance_id: INSTANCE,
        dummy_uid: 0,
        challenge: true,
        race: 2,
        element: 1,
        size: 2,
        running: true,
        begin_ms: super::now_ms().saturating_sub(61_000),
        end_ms: super::now_ms().saturating_sub(1_000),
        damage: 60_000,
        settled: false,
        finishing: false,
    };
    state.training_attempts.insert(1, attempt.clone());
    let _ = chat_outputs(&mut rx);
    state.finish_training(1, SCENE, 1000, 60_000).await;
    let frames = chat_outputs(&mut rx);
    assert!(frames.iter().any(|(id, _)| *id == msg_id::DUNGEON_RESULT));
    assert!(frames
        .iter()
        .any(|(id, _)| *id == dungeon_specials::TRAINING_SYNC));
    state.finish_training(1, SCENE, 1000, 60_000).await;
    let frames = chat_outputs(&mut rx);
    assert!(!frames.iter().any(|(id, _)| *id == msg_id::DUNGEON_RESULT));

    let mut pending = attempt.clone();
    pending.finishing = true;
    state.training_attempts.insert(1, pending);
    state.finish_training(1, SCENE, 1000, 60_000).await;
    let frames = chat_outputs(&mut rx);
    assert!(!frames.iter().any(|(id, _)| *id == msg_id::DUNGEON_RESULT));

    let mut departed = attempt;
    state.training_attempts.insert(1, departed.clone());
    state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .instance_id = INSTANCE + 1;
    state.finish_training(1, SCENE, 1000, 60_000).await;
    let frames = chat_outputs(&mut rx);
    assert!(!frames.iter().any(|(id, _)| *id == msg_id::DUNGEON_RESULT));
    departed.instance_id = INSTANCE + 1;
    state.training_attempts.insert(1, departed);
    state.finish_training(1, SCENE, 1000, 60_000).await;
    let frames = chat_outputs(&mut rx);
    assert!(frames.iter().any(|(id, _)| *id == msg_id::DUNGEON_RESULT));
}

#[tokio::test]
async fn tower_settlement_commits_participation_wins_and_floor_targets_once() {
    let (mut state, mut rx, cleanup) = training_state().await;
    let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
    write_json(
        &cleanup.0,
        "TaskConfig.json",
        serde_json::json!({
            "306040":{"_iTaskID":306040,"_kProgressTarget":[[101007,1]]},
            "110005":{"_iTaskID":110005,"_kProgressTarget":[[101010,2]]},
            "100025":{"_iTaskID":100025,"_kProgressTarget":[[101014,3]]},
            "100026":{"_iTaskID":100026,"_kProgressTarget":[[104008,3]]},
            "100027":{"_iTaskID":100027,"_kProgressTarget":[[101014,2]]},
            "100028":{"_iTaskID":100028,"_kProgressTarget":[[104008,2]]}
        }),
    );
    write_json(
        &cleanup.0,
        "PetFloorConfig.json",
        serde_json::json!({"1":{"_iID":1,"_iFloor":1},"2":{"_iID":2,"_iFloor":2},"3":{"_iID":3,"_iFloor":3}}),
    );
    state.world_data = std::sync::Arc::new(super::WorldData::new(std::sync::Arc::new(
        ro3_data::GameData::load(cleanup.0.join("data")),
    )));
    state.task_index = ro3_data::tasks::TaskIndex::new(state.world_data.data());
    let mut book = ro3_proto::romsg::DbTaskInfo::default();
    for id in [306040, 110005, 100025, 100026, 100027, 100028] {
        book.infos.insert(id, running_task(id));
    }
    let task_bytes = store_task_book(&state, role_id, &book).await;
    state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .task_book = Some((book, Some(task_bytes)));
    let previous = state
        .roles
        .load_dungeon_state(role_id)
        .await
        .unwrap()
        .unwrap_or_default();
    state
        .roles
        .save_dungeon_state(role_id, None, previous.clone())
        .await
        .unwrap();
    state
        .tower_attempts
        .insert(INSTANCE, tower_attempt(INSTANCE));
    let _ = chat_outputs(&mut rx);
    state.settle_tower_attempt(INSTANCE, true).await;
    let (book, _) = state.sessions[&1]
        .role
        .as_ref()
        .unwrap()
        .task_book
        .clone()
        .unwrap();
    assert_eq!(book.infos[&306040].status, 3);
    assert_eq!(book.infos[&110005].complete_num, vec![1]);
    assert_eq!(book.infos[&100025].complete_num, vec![1]);
    assert_eq!(book.infos[&100026].complete_num, vec![1]);
    let saved = crate::tasks::load_task_book(&state, role_id)
        .await
        .unwrap()
        .0;
    assert_eq!(saved.infos[&306040].status, 3);
    assert_eq!(saved.infos[&110005].complete_num, vec![1]);
    state.settle_tower_attempt(INSTANCE, true).await;
    let saved = crate::tasks::load_task_book(&state, role_id)
        .await
        .unwrap()
        .0;
    assert_eq!(saved.infos[&110005].complete_num, vec![1]);
    let instance = INSTANCE + 1;
    state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .instance_id = instance;
    let mut attempt = tower_attempt(instance);
    attempt.floor = 2;
    attempt.layer_config_id = 2;
    state.tower_attempts.insert(instance, attempt);
    state.settle_tower_attempt(instance, true).await;
    let saved = crate::tasks::load_task_book(&state, role_id)
        .await
        .unwrap()
        .0;
    assert_eq!(saved.infos[&110005].status, 3);
    assert_eq!(saved.infos[&100025].complete_num, vec![2]);
    state.refresh_special_dungeon_tasks(1).await;
    let saved = crate::tasks::load_task_book(&state, role_id)
        .await
        .unwrap()
        .0;
    assert_eq!(saved.infos[&100025].complete_num, vec![2]);
    assert_eq!(saved.infos[&100026].complete_num, vec![2]);
    assert_eq!(saved.infos[&100027].status, 3);
    assert_eq!(saved.infos[&100028].status, 3);
}

#[tokio::test]
async fn valhalla_clear_and_late_task_refresh_use_the_cleared_layer() {
    let (mut state, mut rx, cleanup) = training_state().await;
    let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
    write_json(
        &cleanup.0,
        "TaskConfig.json",
        serde_json::json!({
            "302040":{"_iTaskID":302040,"_kProgressTarget":[[334001,100001]]}
        }),
    );
    write_json(
        &cleanup.0,
        "HeroicSpiritLayerConfig.json",
        serde_json::json!({"100001":{"_iID":100001}}),
    );
    state.world_data = std::sync::Arc::new(super::WorldData::new(std::sync::Arc::new(
        ro3_data::GameData::load(cleanup.0.join("data")),
    )));
    state.task_index = ro3_data::tasks::TaskIndex::new(state.world_data.data());
    let mut book = ro3_proto::romsg::DbTaskInfo::default();
    book.infos.insert(302040, running_task(302040));
    let task_bytes = store_task_book(&state, role_id, &book).await;
    state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .task_book = Some((book, Some(task_bytes)));
    let previous = state
        .roles
        .load_dungeon_state(role_id)
        .await
        .unwrap()
        .unwrap_or_default();
    state
        .roles
        .save_dungeon_state(role_id, None, previous)
        .await
        .unwrap();
    state.valhalla_attempts.insert(
        INSTANCE,
        dungeon_specials::ValhallaAttempt {
            challenge_id: 100001,
            scene: SCENE,
            boss_id: 3500000,
            point: ro3_data::MapPoint {
                x: 400.0,
                y: 0.0,
                z: 500.0,
                face: 0.0,
            },
            reward_group: 0,
            settled: false,
        },
    );
    let _ = chat_outputs(&mut rx);
    state.complete_valhalla_attempt(INSTANCE).await;
    let saved = crate::tasks::load_task_book(&state, role_id)
        .await
        .unwrap()
        .0;
    assert_eq!(saved.infos[&302040].status, 3);
    state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .task_book = None;
    state.refresh_special_dungeon_tasks(1).await;
    let saved = crate::tasks::load_task_book(&state, role_id)
        .await
        .unwrap()
        .0;
    assert_eq!(saved.infos[&302040].status, 3);
}

#[tokio::test]
async fn training_reset_respawns_the_dummy_and_sends_idle_snapshot() {
    let (mut state, mut rx, _cleanup) = training_state().await;
    let template = state.monster_template(3500001).unwrap();
    let first = state.spawn_monster(
        SCENE,
        INSTANCE,
        template.clone(),
        ro3_data::SpawnPoint {
            id: 1,
            x: 400.0,
            y: 0.0,
            z: 500.0,
            face: 0.0,
            config_id: 3500001,
        },
        -1,
        0,
    );
    state.training_attempts.insert(
        1,
        dungeon_specials::TrainingAttempt {
            instance_id: INSTANCE,
            dummy_uid: first.uid,
            challenge: true,
            race: 2,
            element: 1,
            size: 2,
            running: true,
            begin_ms: super::now_ms() + 3000,
            end_ms: super::now_ms() + 63_000,
            damage: 1000,
            settled: false,
            finishing: false,
        },
    );
    let _ = chat_outputs(&mut rx);
    state.training_reset(1, &[]).await.unwrap();
    let attempt = state.training_attempts[&1].clone();
    assert!(!attempt.running);
    assert_eq!(attempt.damage, 0);
    assert_ne!(attempt.dummy_uid, first.uid);
    assert!(!state.monsters.contains_key(&first.uid));
    assert!(state.monsters.contains_key(&attempt.dummy_uid));
    let frames = chat_outputs(&mut rx);
    let snapshot = frames
        .iter()
        .find_map(|(id, body)| {
            (*id == msg_id::DUNGEON_BASE_INFO)
                .then(|| ro3_proto::romsg::DungeonBaseInfoNotify::decode(body.as_slice()).unwrap())
        })
        .unwrap();
    assert_eq!(snapshot.stage, 104);
    assert!(
        snapshot
            .vars
            .iter()
            .find(|var| var.var_id == 3500000)
            .unwrap()
            .vi64
            == vec![0]
    );
}

#[tokio::test]
async fn realm_preparation_auto_starts_and_uses_the_shared_revive_pool() {
    let (mut state, mut rx, _cleanup) = training_state().await;
    let instance = INSTANCE + 1;
    let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
    {
        let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
        role.instance_id = instance;
        role.dead = true;
        role.hp = 0;
    }
    state.realm_attempts.insert(
        instance,
        dungeon_specials::RealmAttempt {
            instance_id: instance,
            scene: 3020101,
            leader_role_id: state.sessions[&1].role.as_ref().unwrap().row.id,
            preparing: true,
            started_at_ms: 0,
            ends_at_ms: super::now_ms() + 120_000,
            preparation_ends_at_ms: super::now_ms() + 120_000,
            boss_uid: 0,
            blessing: serde_json::json!({"_kBuffID":[],"_iAddReviveNum":1}),
            revive_limit: 3,
            revives_used: 0,
        },
    );
    state.tick_realm_attempts(super::now_ms() + 120_001);
    assert!(!state.realm_attempts[&instance].preparing);
    let mut expected = 3;
    for result in [0, 0, 0, 570] {
        let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
        role.dead = true;
        role.hp = 0;
        let _ = chat_outputs(&mut rx);
        state.revive(
            1,
            &ro3_proto::romsg::EntityReliveReq::default().encode_to_vec(),
        );
        let frames = chat_outputs(&mut rx);
        let ack = frames
            .iter()
            .find(|(id, _)| *id == msg_id::REVIVE)
            .map(|(_, body)| ro3_proto::romsg::EntityReliveAck::decode(body.as_slice()).unwrap())
            .unwrap();
        assert_eq!(ack.result, result);
        expected -= i32::from(result == 0);
        assert_eq!(state.realm_attempts[&instance].revives_left(), expected);
    }
    state.cleanup_instance_monsters(instance);
    assert!(!state.realm_attempts.contains_key(&instance));
    assert_eq!(role_id, state.sessions[&1].role.as_ref().unwrap().row.id);
}

#[tokio::test]
async fn tower_pet_death_promotes_the_next_living_formation_member_once() {
    let (mut state, _rx, cleanup) = training_state().await;
    let root = cleanup.0.clone();
    for (name, value) in [
        (
            "PetBaseConfig.json",
            serde_json::json!({"1":{"_iID":1,"_iMonster":10,"_iQuality":3},"2":{"_iID":2,"_iMonster":10,"_iQuality":3}}),
        ),
        (
            "NPCConfig.json",
            serde_json::json!({"10":{"_iID":10,"_iNPCType":7,"_iAttributeVariated":1,"_iBattleAttributeVariated":1,"_iElement":1,"_iCamp":1,"_iSpeed":300}}),
        ),
        (
            "AttriMonsterConfig.json",
            serde_json::json!({"1001":{"_iID":1001,"_kAttri":[[101,1000],[102,10],[103,5],[104,1],[105,3],[106,2],[109,12],[110,8],[111,1],[113,140]]}}),
        ),
        (
            "PetStarConfig.json",
            serde_json::json!({"1":{"_iID":1,"_iPetID":1,"_iStar":1,"_iStage":0,"_iBaseAttr":10000,"_kActiveSkill":[]},"2":{"_iID":2,"_iPetID":2,"_iStar":1,"_iStage":0,"_iBaseAttr":10000,"_kActiveSkill":[]}}),
        ),
        ("PetAttrChangeConfig.json", serde_json::json!({})),
        (
            "PetSetLimitConfig.json",
            serde_json::json!({"1":{"_iID":1,"_iCondition":0}}),
        ),
        (
            "PublicParamConfig.json",
            serde_json::json!({"0":{"_iID":0,"TrainingChallengeTimeLimit":60}}),
        ),
    ] {
        write_json(&root, name, value);
    }
    state.world_data = std::sync::Arc::new(super::WorldData::new(std::sync::Arc::new(
        ro3_data::GameData::load(root.join("data")),
    )));
    state.monster_templates.clear();
    let role = state.sessions[&1].role.as_ref().unwrap().clone();
    let pets = std::collections::BTreeMap::from([
        (
            1,
            dungeon_specials::TowerPetState {
                level: 1,
                star: 1,
                star_progress: 0,
            },
        ),
        (
            2,
            dungeon_specials::TowerPetState {
                level: 1,
                star: 1,
                star_progress: 0,
            },
        ),
    ]);
    let attempt = dungeon_specials::TowerAttempt {
        instance_id: INSTANCE,
        layer_config_id: 1,
        floor: 1,
        scene: SCENE,
        started_at_ms: 0,
        ends_at_ms: 60_000,
        spawned: 0,
        killed: Default::default(),
        settled: false,
        session_id: 1,
        loaded: true,
        spawns: Vec::new(),
        hp_ratio: 10_000,
        damage_ratio: 10_000,
        suppression_taken: 0,
        suppression_dealt: 0,
        suppression_buff: 0,
        first_reward: 0,
        next_spawn_ms: 0,
        floor_json: serde_json::json!({"_iPetOnBattle":1}),
        dead_pet_ids: Default::default(),
        pet_ids: vec![1, 2, 0, 0],
        owned_pets: pets,
    };
    state.tower_attempts.insert(INSTANCE, attempt);
    state.tower_spawn_pets(INSTANCE);
    assert_eq!(state.tower_pets.len(), 1);
    let first = state.tower_pets.values().next().unwrap().clone();
    assert_eq!(first.pet_id, 1);
    state.tower_replace_dead_pet(INSTANCE, first.uid);
    assert_eq!(state.tower_pets.len(), 1);
    let second = state.tower_pets.values().next().unwrap().clone();
    assert_eq!(second.pet_id, 2);
    state.tower_replace_dead_pet(INSTANCE, second.uid);
    assert!(state.tower_pets.is_empty());
    assert_eq!(state.tower_attempts[&INSTANCE].dead_pet_ids.len(), 2);
    assert_eq!(
        role.row.id,
        state.sessions[&1].role.as_ref().unwrap().row.id
    );
}

#[tokio::test]
async fn tower_pet_support_waits_for_forty_percent_and_publishes_shield_and_heal() {
    let (mut state, mut rx, cleanup) = training_state().await;
    let root = cleanup.0.clone();
    for (name, value) in [
        (
            "PetBaseConfig.json",
            serde_json::json!({"1":{"_iID":1,"_iMonster":10,"_iQuality":3}}),
        ),
        (
            "NPCConfig.json",
            serde_json::json!({"10":{"_iID":10,"_iNPCType":7,"_iAttributeVariated":1,"_iElement":1,"_iCamp":1,"_iSpeed":300}}),
        ),
        (
            "AttriMonsterConfig.json",
            serde_json::json!({"1001":{"_iID":1001,"_kAttri":[[101,1000],[103,100],[104,50],[107,50],[115,200]]}}),
        ),
        (
            "PetStarConfig.json",
            serde_json::json!({"1":{"_iID":1,"_iPetID":1,"_iStar":1,"_iStage":0,"_iBaseAttr":10000,"_kActiveSkill":[9001]}}),
        ),
        ("PetAttrChangeConfig.json", serde_json::json!({})),
        (
            "PetSetLimitConfig.json",
            serde_json::json!({"1":{"_iID":1,"_iCondition":0}}),
        ),
        (
            "SkillConfig.json",
            serde_json::json!({
                "9001":{"_iID":9001,"_iActionTime":1000,"_iCD":500,"_iDmgType":1,"_iRangeType":1,"_iTargetMax":2,"_kScriptLogic":"ChaoXiSongGe","_kRange":[1000],"_kDamageParam1":[10000],"_kDamageParam2":[],"_kBuff1":[]}
            }),
        ),
        (
            "BuffConfig.json",
            serde_json::json!({"9002":{"_iID":9002,"_iBuffID":9002,"_iTime":10000,"_iStackType":0}}),
        ),
        (
            "PublicParamConfig.json",
            serde_json::json!({"0":{"_iID":0,"TrainingChallengeTimeLimit":60}}),
        ),
    ] {
        write_json(&root, name, value);
    }
    state.world_data = std::sync::Arc::new(super::WorldData::new(std::sync::Arc::new(
        ro3_data::GameData::load(root.join("data")),
    )));
    state.monster_templates.clear();
    let role = state.sessions[&1].role.as_ref().unwrap().clone();
    let hp = role.hp.max(1_000);
    super::set_or_add_property(
        &mut state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .properties,
        super::attr::MAX_HP,
        hp,
    );
    state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .hp = hp - 100;
    super::set_property(
        &mut state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .properties,
        super::attr::HP,
        hp - 100,
    );
    let attempt = dungeon_specials::TowerAttempt {
        instance_id: INSTANCE,
        layer_config_id: 1,
        floor: 1,
        scene: SCENE,
        started_at_ms: 0,
        ends_at_ms: 60_000,
        spawned: 0,
        killed: Default::default(),
        settled: false,
        session_id: 1,
        loaded: true,
        spawns: Vec::new(),
        hp_ratio: 10_000,
        damage_ratio: 10_000,
        suppression_taken: 0,
        suppression_dealt: 0,
        suppression_buff: 0,
        first_reward: 0,
        next_spawn_ms: 0,
        floor_json: serde_json::json!({"_iPetOnBattle":1}),
        dead_pet_ids: Default::default(),
        pet_ids: vec![1, 0, 0, 0],
        owned_pets: std::collections::BTreeMap::from([(
            1,
            dungeon_specials::TowerPetState {
                level: 1,
                star: 1,
                star_progress: 0,
            },
        )]),
    };
    state.tower_attempts.insert(INSTANCE, attempt);
    state.tower_spawn_pets(INSTANCE);
    let pet = state.tower_pets.values().next().unwrap().clone();
    assert_eq!(pet.skills.len(), 1);
    state.start_tower_pet_support(pet.uid, pet.skills[0].clone(), 400);
    let cast = state.tower_pet_casts[0].clone();
    assert_eq!(cast.at_ms, 800);
    assert_eq!(cast.cast_id, state.cast_serial);
    let frames = chat_outputs(&mut rx);
    let use_skill = frames
        .iter()
        .find(|(id, _)| *id == msg_id::USE_IN_SKILL)
        .map(|(_, body)| ro3_proto::romsg::UseInSkillInfo::decode(body.as_slice()).unwrap())
        .unwrap();
    assert_eq!(use_skill.session_id, cast.cast_id);
    state.tick_tower_pet_casts(799);
    assert_eq!(state.sessions[&1].role.as_ref().unwrap().hp, hp - 100);
    let _ = chat_outputs(&mut rx);
    state.tick_tower_pet_casts(800);
    assert_eq!(state.sessions[&1].role.as_ref().unwrap().hp, hp - 50);
    let frames = chat_outputs(&mut rx);
    assert!(frames.iter().any(|(id, body)| {
        *id == msg_id::SKILL_HIT
            && ro3_proto::romsg::SkillHitInfo::decode(body.as_slice())
                .unwrap()
                .dsts
                .iter()
                .any(|dst| {
                    dst.dst_id == role.row.id
                        && dst.damage == 50
                        && dst.damage_type == ro3_proto::romsg::DamageType::Heal as i32
                })
    }));
    assert!(frames.iter().any(|(id, body)| {
        *id == msg_id::AOI_ATTR_CHANGE
            && ro3_proto::romsg::AoiAttrChange::decode(body.as_slice())
                .unwrap()
                .property
                .iter()
                .any(|property| property.idx == super::attr::HP as i64 && property.data == hp - 50)
    }));
}

#[tokio::test]
async fn tower_pet_shield_absorbs_before_hp_and_cleans_up_with_the_instance() {
    let (mut state, mut rx, cleanup) = training_state().await;
    let root = cleanup.0.clone();
    for (name, value) in [
        (
            "PetBaseConfig.json",
            serde_json::json!({"1":{"_iID":1,"_iMonster":10,"_iQuality":3}}),
        ),
        (
            "NPCConfig.json",
            serde_json::json!({"10":{"_iID":10,"_iNPCType":7,"_iAttributeVariated":1,"_iElement":1,"_iCamp":1,"_iSpeed":300}}),
        ),
        (
            "AttriMonsterConfig.json",
            serde_json::json!({"1001":{"_iID":1001,"_kAttri":[[101,1000],[103,100],[104,50],[115,200]]}}),
        ),
        (
            "PetStarConfig.json",
            serde_json::json!({"1":{"_iID":1,"_iPetID":1,"_iStar":1,"_iStage":0,"_iBaseAttr":10000,"_kActiveSkill":[9002]}}),
        ),
        ("PetAttrChangeConfig.json", serde_json::json!({})),
        (
            "PetSetLimitConfig.json",
            serde_json::json!({"1":{"_iID":1,"_iCondition":0}}),
        ),
        (
            "SkillConfig.json",
            serde_json::json!({
                "9002":{"_iID":9002,"_iActionTime":1000,"_iCD":500,"_iDmgType":1,"_iRangeType":1,"_kScriptLogic":"manzushouhu","_kRange":[1000],"_iTargetMax":1,"_kDamageParam1":[0],"_kBuff1":[[9002,10000,10000]]},
                "600101":{"_iID":600101,"_iDmgType":1,"_iActionTime":500,"_kDamageParam1":[10000]}
            }),
        ),
        (
            "BuffConfig.json",
            serde_json::json!({"9002":{"_iID":9002,"_iBuffID":9002,"_iTime":10000,"_iStackType":0,"_kBuffCategory":[30],"_iDmgType":1,"_kDamageFormulaExtra":["T_AXadd0_etc"],"_kDamageParamExtra":[[1,5000,101,3]]}}),
        ),
        (
            "PublicParamConfig.json",
            serde_json::json!({"0":{"_iID":0,"TrainingChallengeTimeLimit":60}}),
        ),
    ] {
        write_json(&root, name, value);
    }
    state.world_data = std::sync::Arc::new(super::WorldData::new(std::sync::Arc::new(
        ro3_data::GameData::load(root.join("data")),
    )));
    state.monster_templates.clear();
    let attempt = dungeon_specials::TowerAttempt {
        instance_id: INSTANCE,
        layer_config_id: 1,
        floor: 1,
        scene: SCENE,
        started_at_ms: 0,
        ends_at_ms: 60_000,
        spawned: 0,
        killed: Default::default(),
        settled: false,
        session_id: 1,
        loaded: true,
        spawns: Vec::new(),
        hp_ratio: 10_000,
        damage_ratio: 10_000,
        suppression_taken: 0,
        suppression_dealt: 0,
        suppression_buff: 0,
        first_reward: 0,
        next_spawn_ms: 0,
        floor_json: serde_json::json!({"_iPetOnBattle":1}),
        dead_pet_ids: Default::default(),
        pet_ids: vec![1, 0, 0, 0],
        owned_pets: std::collections::BTreeMap::from([(
            1,
            dungeon_specials::TowerPetState {
                level: 1,
                star: 1,
                star_progress: 0,
            },
        )]),
    };
    state.tower_attempts.insert(INSTANCE, attempt);
    state.tower_spawn_pets(INSTANCE);
    let pet = state.tower_pets.values().next().unwrap().clone();
    state.start_tower_pet_support(pet.uid, pet.skills[0].clone(), 400);
    state.tick_tower_pet_casts(1200);
    state.tower_pets.get_mut(&pet.uid).unwrap().buffs[0].expire_ms = super::now_ms() + 10_000;
    assert_eq!(state.tower_pets[&pet.uid].buffs[0].shield, 500);
    assert_eq!(state.absorb_tower_pet_shield(pet.uid, 200, false), 0);
    assert_eq!(state.tower_pets[&pet.uid].buffs[0].shield, 300);
    assert_eq!(state.tower_pets[&pet.uid].hp, 1000);
    let _ = chat_outputs(&mut rx);
    assert_eq!(state.absorb_tower_pet_shield(pet.uid, 400, false), 100);
    assert!(state.tower_pets[&pet.uid].buffs.is_empty());
    assert!(chat_outputs(&mut rx)
        .iter()
        .any(|(id, _)| *id == msg_id::BUFF_REMOVE));
    state.tower_replace_dead_pet(INSTANCE, pet.uid);
    state.cleanup_instance_monsters(INSTANCE);
    assert!(state.tower_pets.is_empty());
    assert!(state.tower_pet_casts.is_empty());
}

#[tokio::test]
async fn tower_formation_uses_the_owned_pet_blob_and_rejects_duplicates() {
    let (mut state, _rx, cleanup) = training_state().await;
    let root = cleanup.0.clone();
    for (name, value) in [
        (
            "PetBaseConfig.json",
            serde_json::json!({"1":{"_iID":1,"_iMonster":10,"_iQuality":3}}),
        ),
        (
            "NPCConfig.json",
            serde_json::json!({"10":{"_iID":10,"_iNPCType":7,"_iAttributeVariated":1}}),
        ),
        (
            "AttriMonsterConfig.json",
            serde_json::json!({"1001":{"_iID":1001,"_kAttri":[[101,1000]]}}),
        ),
        (
            "PetStarConfig.json",
            serde_json::json!({"1":{"_iID":1,"_iPetID":1,"_iStar":1,"_iStage":0,"_iBaseAttr":10000}}),
        ),
        ("PetAttrChangeConfig.json", serde_json::json!({})),
        (
            "PetSetLimitConfig.json",
            serde_json::json!({"1":{"_iID":1,"_iCondition":0}}),
        ),
        (
            "PublicParamConfig.json",
            serde_json::json!({"0":{"_iID":0,"TrainingChallengeTimeLimit":60}}),
        ),
    ] {
        write_json(&root, name, value);
    }
    state.world_data = std::sync::Arc::new(super::WorldData::new(std::sync::Arc::new(
        ro3_data::GameData::load(root.join("data")),
    )));
    let mut role = state.sessions[&1].role.as_ref().unwrap().clone();
    role.row.level = 50;
    let owned = std::collections::BTreeMap::from([(
        1,
        dungeon_specials::TowerPetState {
            level: 1,
            star: 1,
            star_progress: 0,
        },
    )]);
    assert_eq!(
        super::tower_pets::formation_code(
            state.world_data.data(),
            &role,
            &owned,
            &[1, 0, 0, 0],
            |_| true,
        ),
        0
    );
    assert_ne!(
        super::tower_pets::formation_code(
            state.world_data.data(),
            &role,
            &owned,
            &[1, 1, 0, 0],
            |_| true,
        ),
        0
    );
    assert_ne!(
        super::tower_pets::formation_code(
            state.world_data.data(),
            &role,
            &owned,
            &[2, 0, 0, 0],
            |_| true,
        ),
        0
    );
}

#[tokio::test]
async fn valhalla_timeout_fails_once_and_clears_the_attempt() {
    let (mut state, mut rx, _cleanup) = training_state().await;
    state.instance_deadlines.insert(INSTANCE, 0);
    state.valhalla_attempts.insert(
        INSTANCE,
        dungeon_specials::ValhallaAttempt {
            challenge_id: 7,
            scene: SCENE,
            boss_id: 3500000,
            point: ro3_data::MapPoint {
                x: 400.0,
                y: 0.0,
                z: 500.0,
                face: 0.0,
            },
            reward_group: 0,
            settled: false,
        },
    );
    let _ = chat_outputs(&mut rx);
    state.tick_dungeon_deadlines();
    state.settle_kill_rewards().await;
    assert!(state.completed_instances.contains(&INSTANCE));
    assert!(state.valhalla_attempts.contains_key(&INSTANCE));
    assert!(!state.valhalla_attempts[&INSTANCE].settled);
    assert!(chat_outputs(&mut rx).iter().any(|(id, body)| {
        *id == msg_id::DUNGEON_RESULT
            && ro3_proto::romsg::DungeonResNotify::decode(body.as_slice())
                .unwrap()
                .res
                == ro3_proto::romsg::DungeonRes::Fail as i32
    }));
    state.cleanup_instance_monsters(INSTANCE);
    assert!(!state.valhalla_attempts.contains_key(&INSTANCE));
}

#[tokio::test]
async fn realm_start_battle_uses_the_run_leader_even_after_leadership_changes() {
    let (mut state, mut rx, _cleanup) = training_state().await;
    let instance = INSTANCE + 1;
    let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
    state.realm_attempts.insert(
        instance,
        dungeon_specials::RealmAttempt {
            instance_id: instance,
            scene: 3020101,
            leader_role_id: role_id,
            preparing: true,
            started_at_ms: 0,
            ends_at_ms: super::now_ms() + 120_000,
            preparation_ends_at_ms: super::now_ms() + 120_000,
            boss_uid: 0,
            blessing: serde_json::json!({"_kBuffID":[],"_iAddReviveNum":0}),
            revive_limit: 3,
            revives_used: 0,
        },
    );
    state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .instance_id = instance;
    let _ = chat_outputs(&mut rx);
    state
        .realm_start_battle(
            1,
            &ro3_proto::romsg::DungeonModuleButtonReq {
                button_id: 1,
                ..Default::default()
            }
            .encode_to_vec(),
        )
        .await
        .unwrap();
    let response = chat_outputs(&mut rx)
        .into_iter()
        .find(|(id, _)| *id == dungeon_specials::REALM_START_BATTLE)
        .map(|(_, body)| {
            ro3_proto::romsg::DungeonModuleButtonResp::decode(body.as_slice()).unwrap()
        })
        .unwrap();
    assert_eq!(response.result, 0);
    assert!(!state.realm_attempts[&instance].preparing);
}

#[tokio::test]
async fn realm_preparation_sends_dungeon_sync_and_the_function_button_snapshot() {
    let (mut state, mut rx, cleanup) = training_state().await;
    let root = cleanup.0.clone();
    write_json(
        &root,
        "TenGameplayConfig.json",
        serde_json::json!({"100101":{"_iID":100101,"_iGamePlayType":22,"_iGroup":1,"_kBoss":[[1,200,7]]}}),
    );
    write_json(
        &root,
        "TenGameplayBossConfig.json",
        serde_json::json!({"200":{"_iID":200,"_iBoss":3500000,"_iPersonAward":0,"_iOriginalReviveNum":3}}),
    );
    write_json(
        &root,
        "DungeonConfig.json",
        serde_json::json!({"3020101":{"_iID":3020101,"_iGamePlayType":22,"_iRoleCntLimit":1,"_iLimitTime":1200}}),
    );
    state.world_data = std::sync::Arc::new(super::WorldData::new(std::sync::Arc::new(
        ro3_data::GameData::load(root.join("data")),
    )));
    state.instance_init.insert(
        INSTANCE,
        ro3_proto::romsg::MultiDungeonInitData {
            multi_dungeon_id: 100101,
            mark_id: 1,
            dungeon_id: INSTANCE,
            ..Default::default()
        },
    );
    state
        .instance_leaders
        .insert(INSTANCE, state.sessions[&1].role.as_ref().unwrap().row.id);
    state
        .initialize_realm_attempt(INSTANCE, 3020101, state.instance_init[&INSTANCE])
        .await;
    let _ = chat_outputs(&mut rx);
    state.send_dungeon_sync(1).await;
    let frames = chat_outputs(&mut rx);
    assert!(frames.iter().any(|(id, _)| *id == msg_id::DUNGEON_SYNC));
    let snapshot = frames
        .iter()
        .find(|(id, body)| {
            *id == msg_id::DUNGEON_BASE_INFO
                && ro3_proto::romsg::DungeonBaseInfoNotify::decode(body.as_slice())
                    .unwrap()
                    .dungeon_id
                    == INSTANCE
        })
        .map(|(_, body)| ro3_proto::romsg::DungeonBaseInfoNotify::decode(body.as_slice()).unwrap())
        .unwrap();
    assert_eq!(
        snapshot
            .vars
            .iter()
            .find(|var| var.var_id == 1001)
            .unwrap()
            .vi64,
        vec![1]
    );
    assert_eq!(
        snapshot
            .vars
            .iter()
            .find(|var| var.var_id == 140)
            .unwrap()
            .vi64,
        vec![3]
    );
}

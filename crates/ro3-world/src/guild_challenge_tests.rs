use super::*;
use prost::Message;
use ro3_net::Outbound;
use ro3_proto::romsg::{
    ClientDungeonEvent, DungeonBaseInfoNotify, DungeonCallMemberNtf, DungeonCallMemberReq,
    DungeonCallMemberRsp, DungeonRes, DungeonResNotify, GuildChallenge,
    GuildDungeonChallengeOpenReq, GuildDungeonChallengeOpenResp, GuildDungeonChallengeReq,
    GuildDungeonChallengeResp, GuildDungeonChallengeSync, NullArg, SwitchSceneLineResp,
};
use std::sync::Arc;
use tokio::sync::mpsc;

struct Fixture {
    state: LoopState,
    leader_frames: mpsc::Receiver<Outbound>,
    member_frames: mpsc::Receiver<Outbound>,
    cleanup: crate::tests::TestRoot,
    guild_id: i64,
}

impl Fixture {
    fn leader_id(&self) -> i64 {
        self.state.sessions[&1].role.as_ref().unwrap().row.id
    }
}

fn outputs(frames: &mut mpsc::Receiver<Outbound>) -> Vec<(u32, Vec<u8>)> {
    let mut result = Vec::new();
    while let Ok(Outbound::Frame { body, .. }) = frames.try_recv() {
        let message = EntityMessage::decode(body).unwrap();
        let (id, payload) = message.parameters.split_at(4);
        result.push((u32::from_le_bytes(id.try_into().unwrap()), payload.to_vec()));
    }
    result
}

fn response<T: prost::Message + Default>(frames: &[(u32, Vec<u8>)], id: u32) -> T {
    T::decode(
        frames
            .iter()
            .rev()
            .find(|(message, _)| *message == id)
            .unwrap()
            .1
            .as_slice(),
    )
    .unwrap()
}

async fn fixture() -> Fixture {
    let (mut state, mut leader_frames, cleanup) = crate::tests::dungeon_progress_state().await;
    let root = cleanup.0.clone();
    for (name, value) in [
        (
            "DailyActivityConfig.json",
            serde_json::json!({
                "125": {"_iID":125,"_iiLv":50,"_iFunction":1324,"_iIsCustome":0,
                        "_kDay":[1,2,3,4,5,6,7],"_kTime":[0,2400]}
            }),
        ),
        (
            "GuildChallengeConfig.json",
            serde_json::json!({
                "1001":{"_iGuildChallengeId":1001,"_iActivityId":125,"_iLevel":1,"_iLimitNum":120,
                        "_kCondition":51000000,"_kStageId":[1],"_kDungeonId":[3011130],
                        "_kMultiverseArray":[101]},
                "1002":{"_iGuildChallengeId":1002,"_iActivityId":125,"_iLevel":2,"_iLimitNum":120,
                        "_kCondition":51000001,"_kStageId":[1,2],
                        "_kDungeonId":[3011120,3011121],"_kMultiverseArray":[101]},
                "1003":{"_iGuildChallengeId":1003,"_iActivityId":125,"_iLevel":3,"_iLimitNum":120,
                        "_kCondition":51000002,"_kStageId":[1,2,3],
                        "_kDungeonId":[3011107,3011108,3011110],"_kMultiverseArray":[101]}
            }),
        ),
        (
            "LC_ConditionList.json",
            serde_json::json!({
                "51000000":{"m_kSubConditionList":[{"m_kData":[3031,1]}]},
                "51000001":{"m_kSubConditionList":[{"m_kData":[6510,1001]}]},
                "51000002":{"m_kSubConditionList":[{"m_kData":[6510,1002]}]}
            }),
        ),
        (
            "PublicParamConfig.json",
            serde_json::json!({"GuildChallengeSet":[1,3],"GVESummonButtonCd":10,
                               "GuildAuctionExhibit":0,"GuildAuctionTime":30}),
        ),
    ] {
        std::fs::write(
            root.join("data/config").join(name),
            serde_json::to_vec(&value).unwrap(),
        )
        .unwrap();
    }
    std::fs::write(
        root.join("data/config/GuildChallengeRewardConfig.json"),
        serde_json::to_vec(&serde_json::json!({
            "1":{"_iGuildChallengeId":1001,"_iStage":1,"_kRewardStagePersonal":160111,
                 "_kRewardStageAuction":0}
        }))
        .unwrap(),
    )
    .unwrap();
    for (id, point) in [(3011108, 19), (3011121, 16), (3011110, 26)] {
        let lobby = id + 1;
        let mut maps: serde_json::Value = serde_json::from_slice(
            &std::fs::read(root.join("data/config/DungeonConfig.json")).unwrap(),
        )
        .unwrap();
        maps[lobby.to_string()] = serde_json::json!({
            "_iID":lobby,"_kName":[1],"_kResSceneEditorName":format!("lobby_{lobby}"),
            "_iMapResourceID":501,"_iGamePlayType":19,"_iGamePlayGroup":id,"_iLimitTime":36000000
        });
        std::fs::write(
            root.join("data/config/DungeonConfig.json"),
            serde_json::to_vec(&maps).unwrap(),
        )
        .unwrap();
        std::fs::write(
            root.join("data/sceneeditor").join(format!("lobby_{lobby}.json")),
            serde_json::to_vec(&serde_json::json!({
                "m_kBornPoints":[{"isDefault":true,"position":{"x":10.0,"y":0.0,"z":10.0},"direction":0.0}],
                "m_kAllPoints":{point.to_string():{"position":{"x":12.0,"y":0.0,"z":12.0},"direction":0.0,"monsterType":0}},
                "kNpcList":{},"m_kWorldMonsterSpawnPoints":{},"m_kWorldMonsterSpawnGroups":{}
            }))
            .unwrap(),
        )
        .unwrap();
    }
    std::fs::write(
        root.join("data/config/AuctionTabConfig.json"),
        serde_json::to_vec(&serde_json::json!({
            "1003":{"_iID":1003,"_iAuctionType":1,"_iType":1,"_kDailyActivity":[125]}
        }))
        .unwrap(),
    )
    .unwrap();
    let mut items: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("data/config/ItemConfig.json")).unwrap())
            .unwrap();
    items["1200000"] = serde_json::json!({"_iID":1200000,"_iType":2,"_iStackLimit":99});
    std::fs::write(
        root.join("data/config/ItemConfig.json"),
        serde_json::to_vec(&items).unwrap(),
    )
    .unwrap();
    std::fs::write(
        root.join("data/config/AuctionConfig.json"),
        serde_json::to_vec(&serde_json::json!({
            "1200000":{"_iID":1200000,"_iAuction":1,"_iAuctionPrice":500,"_iBaseRaisePrice":100,
                       "_iSellPrice":2000,"_iCurrency":1,"_iType":1,"_iTypeAttr":2}
        }))
        .unwrap(),
    )
    .unwrap();
    let mut multiverse: serde_json::Value = serde_json::from_slice(
        &std::fs::read(root.join("data/config/MultiverseGroupConfig.json")).unwrap(),
    )
    .unwrap();
    multiverse["160111"] =
        serde_json::json!({"_iID":160111,"_iType":0,"_iValue_default":100160111});
    std::fs::write(
        root.join("data/config/MultiverseGroupConfig.json"),
        serde_json::to_vec(&multiverse).unwrap(),
    )
    .unwrap();
    let mut awards: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("data/config/AwardConfig.json")).unwrap())
            .unwrap();
    awards["100160111"] = serde_json::json!([{
        "_iID":100160111,"_iDropPool":0,"_kAward":[[1,5000,0],[102,1500,0]],
        "_kEXP":{},"_kCondition":{},"_kServerOpenDay":{}
    }]);
    std::fs::write(
        root.join("data/config/AwardConfig.json"),
        serde_json::to_vec(&awards).unwrap(),
    )
    .unwrap();
    let mut items: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("data/config/ItemConfig.json")).unwrap())
            .unwrap();
    items["1"] = serde_json::json!({"_iID":1,"_iType":1});
    items["102"] = serde_json::json!({"_iID":102,"_iType":1});
    std::fs::write(
        root.join("data/config/ItemConfig.json"),
        serde_json::to_vec(&items).unwrap(),
    )
    .unwrap();
    let mut maps: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("data/config/MapConfig.json")).unwrap())
            .unwrap();
    maps["3011130"] = serde_json::json!({
        "_iID":3011130,"_kName":[1],"_kResSceneEditorName":"map_gc","_iMapResourceID":501
    });
    std::fs::write(
        root.join("data/config/MapConfig.json"),
        serde_json::to_vec(&maps).unwrap(),
    )
    .unwrap();
    let mut npcs: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("data/config/NPCConfig.json")).unwrap())
            .unwrap();
    npcs["6000041"] = serde_json::json!({
        "_iID":6000041,"_iNPCType":1,"_iNPCSubType":3,"_iLevel":5,"_iAttribute":9001,
        "_iAI":20000001,"_iCamp":3,"_iNoSelected":0,"_iElement":3,"_iRace":1,"_iSize":1,"_iDrop":900,
        "_iAISpecial":"KunBenBoss_GVE_Easy","_kSkills":[600101]
    });
    std::fs::write(
        root.join("data/config/NPCConfig.json"),
        serde_json::to_vec(&npcs).unwrap(),
    )
    .unwrap();
    let mut attributes: serde_json::Value = serde_json::from_slice(
        &std::fs::read(root.join("data/config/AttriMonsterConfig.json")).unwrap(),
    )
    .unwrap();
    attributes["9001"] = serde_json::json!({"_iID":9001,"_kAttri":[[101,100000]]});
    std::fs::write(
        root.join("data/config/AttriMonsterConfig.json"),
        serde_json::to_vec(&attributes).unwrap(),
    )
    .unwrap();
    std::fs::write(
        root.join("data/config/NpcLevelPointRespawnConfig.json"),
        serde_json::to_vec(&serde_json::json!({
            "6000019":{"_iId":6000019,"_iLevel":1,"_iMapid":3011130,
                       "_iNpcid":6000041,"_iRespawnpointid":20}
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        root.join("data/sceneeditor/map_gc.json"),
        serde_json::to_vec(&serde_json::json!({
            "m_kBornPoints":[{"isDefault":true,"position":{"x":156.0,"y":0.0,"z":192.0},"direction":0.0}],
            "m_kAllPoints":{"20":{"position":{"x":160.0,"y":0.0,"z":192.0},"direction":0.0,"monsterType":0}},
            "kNpcList":{},"m_kWorldMonsterSpawnPoints":{},"m_kWorldMonsterSpawnGroups":{}
        }))
        .unwrap(),
    )
    .unwrap();
    let mut tasks = serde_json::json!({
        "706070":{"_iTaskID":706070,"_iTaskType":7,"_kPreTask":{},"_iCondition":0,
                  "_kAcceptTask":[1],"_kDeliverTask":[0],"_kProgressTarget":[[103014,1]],
                  "_kEXP":{},"_iAward":0,"_kAcceptAction":[],"_kEXECAction":[],"_kTrack":[]}
    });
    for (id, scene, pre, target) in [
        (9000002, 3011108, 0, serde_json::json!([200003, 100])),
        (9000013, 3011108, 9000002, serde_json::json!([210005, 1])),
        (9000014, 3011108, 9000013, serde_json::json!([210005, 1])),
        (9000015, 3011108, 9000014, serde_json::json!([210005, 1])),
        (9000016, 3011108, 9000015, serde_json::json!([200003, 100])),
        (9000017, 3011108, 9000016, serde_json::json!([210005, 1])),
        (9000018, 3011108, 9000017, serde_json::json!([210005, 1])),
        (
            9000019,
            3011108,
            9000018,
            serde_json::json!([210004, 6100000, 1]),
        ),
        (9000020, 3011112, 0, serde_json::json!([210005, 1])),
        (9000021, 3011111, 0, serde_json::json!([210005, 1])),
    ] {
        tasks[id.to_string()] = serde_json::json!({
            "_iTaskID":id,"_iTaskType":if scene == 3011108 {24}else{4},
            "_iTaskSonType":2,"_iDungeonID":scene,
            "_kPreTask":if pre == 0 {serde_json::json!({})}else{serde_json::json!([pre])},
            "_iCondition":0,"_kProgressTarget":[target],"_kEXP":{},"_iAward":0,
            "_kAcceptAction":[],"_kEXECAction":[],"_kTrack":[]
        });
    }
    std::fs::write(
        root.join("data/config/TaskConfig.json"),
        serde_json::to_vec(&tasks).unwrap(),
    )
    .unwrap();
    state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        root.join("data"),
    ))));
    state.task_index = ro3_data::tasks::TaskIndex::new(state.world_data.data());
    assert!(ro3_data::MonsterTemplate::resolve(state.world_data.data(), 6000041).is_some());
    assert!(state.world_data.map(3011130).monster_points.contains(&20));
    state.config.server_open_time_secs = 0;
    state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .row
        .level = 99;
    let leader_id = state.sessions[&1].role.as_ref().unwrap().row.id;
    let guild_id = state
        .guild_store
        .create(
            leader_id,
            "ChallengeGuild".into(),
            1000,
            99,
            100,
            String::new(),
            vec![],
            1,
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
        .row
        .guild_id = guild_id;
    state.role_owner.insert(leader_id, 1);

    let member = state
        .roles
        .create(NewRole {
            account: "challenge-member",
            area: 1,
            name: "ChallengeMember",
            sex: 1,
            career: NOVICE_CAREER,
            hair: 0,
            spawn: Spawn::default(),
        })
        .await
        .unwrap();
    state
        .guild_store
        .add_member(
            guild_id,
            member.id,
            member.name.clone(),
            member.career,
            99,
            100,
            1,
        )
        .await
        .unwrap();
    let mut member_role = state.sessions[&1].role.as_ref().unwrap().clone();
    member_role.row = member;
    member_role.row.level = 99;
    member_role.row.guild_id = guild_id;
    let member_id = member_role.row.id;
    let (member_tx, member_frames) = mpsc::channel(128);
    state.sessions.insert(
        2,
        Session {
            id: 2,
            account: "challenge-member".into(),
            channel: ChannelHandle::test_channel(member_tx),
            self_pending: false,
            reload_generation: None,
            deferred: RefCell::new(DeferredGame::default()),
            stage: Stage::InWorld,
            role: Some(member_role),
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
    state.role_owner.insert(member_id, 2);
    state.live_transports.insert(2);
    outputs(&mut leader_frames);
    Fixture {
        state,
        leader_frames,
        member_frames,
        cleanup,
        guild_id,
    }
}

#[test]
fn personal_state_round_trip_preserves_unknown_fields() {
    let state =
        guild_challenge::PersonalState::decode(br#"{"Granted":{"1:2:3":2},"Future":7}"#).unwrap();
    assert_eq!(state.granted.get("1:2:3"), Some(&2));
    assert_eq!(state.other.get("Future"), Some(&serde_json::json!(7)));
    assert_eq!(
        guild_challenge::PersonalState::decode(&state.encode().unwrap()).unwrap(),
        state
    );
}

#[tokio::test]
async fn manager_open_call_permissions_cooldown_and_persistence_are_authoritative() {
    let mut fixture = fixture().await;
    fixture.state.guild_challenge_login(1).await.unwrap();
    let login = outputs(&mut fixture.leader_frames);
    let sync: GuildDungeonChallengeSync = response(&login, guild_challenge::SYNC);
    assert_eq!(sync.data_info.unwrap().cur_time_max_diffiulty, 1);

    let forged = GuildDungeonChallengeSync {
        data_info: Some(GuildChallenge {
            cur_time_max_diffiulty: 3,
            ..Default::default()
        }),
        ..Default::default()
    }
    .encode_to_vec();
    fixture
        .state
        .handle(1, guild_challenge::SYNC, Bytes::from(forged))
        .await
        .unwrap();
    assert!(outputs(&mut fixture.leader_frames).is_empty());
    fixture
        .state
        .guild_challenge_info(1, &GuildDungeonChallengeReq {}.encode_to_vec())
        .await
        .unwrap();
    let info = outputs(&mut fixture.leader_frames);
    let info: GuildDungeonChallengeResp = response(&info, guild_challenge::INFO);
    assert_eq!(
        info.data.unwrap().data_info.unwrap().cur_time_max_diffiulty,
        1
    );

    fixture
        .state
        .guild_challenge_open(
            2,
            &GuildDungeonChallengeOpenReq {
                difficulty: 1,
                stage: 1,
            }
            .encode_to_vec(),
        )
        .await
        .unwrap();
    let denied = outputs(&mut fixture.member_frames);
    assert_eq!(
        response::<GuildDungeonChallengeOpenResp>(&denied, guild_challenge::OPEN).result,
        guild_challenge::ERROR_GUILD_PERMISSION
    );

    for (difficulty, stage, expected) in
        [(1, 2, ERROR_PARAMETER), (2, 1, ERROR_FEATURE_UNAVAILABLE)]
    {
        fixture
            .state
            .guild_challenge_open(
                1,
                &GuildDungeonChallengeOpenReq { difficulty, stage }.encode_to_vec(),
            )
            .await
            .unwrap();
        let frames = outputs(&mut fixture.leader_frames);
        assert_eq!(
            response::<GuildDungeonChallengeOpenResp>(&frames, guild_challenge::OPEN).result,
            expected
        );
    }

    fixture
        .state
        .guild_challenge_open(
            1,
            &GuildDungeonChallengeOpenReq {
                difficulty: 1,
                stage: 1,
            }
            .encode_to_vec(),
        )
        .await
        .unwrap();
    let opened = outputs(&mut fixture.leader_frames);
    assert_eq!(
        response::<GuildDungeonChallengeOpenResp>(&opened, guild_challenge::OPEN).result,
        0
    );
    assert!(opened.iter().any(|(id, _)| *id == guild_challenge::SYNC));
    fixture
        .state
        .guild_challenge_info(1, &GuildDungeonChallengeReq {}.encode_to_vec())
        .await
        .unwrap();
    let info = outputs(&mut fixture.leader_frames);
    let info: GuildDungeonChallengeResp = response(&info, guild_challenge::INFO);
    let selected = info.data.unwrap();
    assert_eq!((selected.cur_difficulty, selected.cur_stage), (1, 1));
    let notice = selected.dungeon_ntf.unwrap();
    assert_eq!(notice.scene_entry_id, 3011130);
    let ro3_proto::romsg::scene_call_data::Val::GuildChallengeData(call) =
        notice.call_data.unwrap().val.unwrap();
    assert_eq!(call.config_id, 1001);

    fixture
        .state
        .guild_challenge_call(
            1,
            &DungeonCallMemberReq {
                dungeon_id: 3011120,
            }
            .encode_to_vec(),
        )
        .await
        .unwrap();
    assert_eq!(
        response::<DungeonCallMemberRsp>(
            &outputs(&mut fixture.leader_frames),
            guild_challenge::CALL
        )
        .result,
        ERROR_PARAMETER
    );
    fixture
        .state
        .guild_challenge_call(
            1,
            &DungeonCallMemberReq {
                dungeon_id: 3011130,
            }
            .encode_to_vec(),
        )
        .await
        .unwrap();
    let called = outputs(&mut fixture.leader_frames);
    assert_eq!(
        response::<DungeonCallMemberRsp>(&called, guild_challenge::CALL).result,
        0
    );
    assert_eq!(
        response::<DungeonCallMemberNtf>(&called, guild_challenge::CALL_NOTIFY).u_id,
        fixture.leader_id()
    );
    let peer = outputs(&mut fixture.member_frames);
    assert_eq!(
        response::<DungeonCallMemberNtf>(&peer, guild_challenge::CALL_NOTIFY).scene_entry_id,
        3011130
    );
    fixture
        .state
        .guild_challenge_call(
            1,
            &DungeonCallMemberReq {
                dungeon_id: 3011130,
            }
            .encode_to_vec(),
        )
        .await
        .unwrap();
    assert_eq!(
        response::<DungeonCallMemberRsp>(
            &outputs(&mut fixture.leader_frames),
            guild_challenge::CALL
        )
        .result,
        ERROR_COOLDOWN
    );

    let persisted = fixture
        .state
        .guild_store
        .load_challenge(fixture.guild_id)
        .await
        .unwrap()
        .unwrap();
    let expected = guild_challenge::State::decode(&persisted).unwrap();
    fixture.state.guild_challenge.states.clear();
    assert_eq!(
        fixture
            .state
            .ensure_guild_challenge_state(fixture.guild_id)
            .await
            .unwrap(),
        expected
    );
    fixture
        .state
        .guild_store
        .disband(fixture.guild_id, fixture.leader_id())
        .await
        .unwrap();
    fixture.state.tick_guild_challenge().await.unwrap();
    assert!(!fixture
        .state
        .guild_challenge
        .states
        .contains_key(&fixture.guild_id));
    assert!(!fixture
        .state
        .guild_challenge
        .next_call
        .contains_key(&fixture.guild_id));
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn daily_projection_uses_the_open_activity_window() {
    let mut fixture = fixture().await;
    fixture.state.send_progression_activity_sync(1);
    let frames = outputs(&mut fixture.leader_frames);
    let daily: ro3_proto::romsg::DbDailyActivityInfoIncrement =
        response(&frames, msg_id::DAILY_ACTIVITY_SYNC);
    let row = daily.activity_data[&(guild_challenge::ACTIVITY_ID as i32)]
        .value
        .as_ref()
        .unwrap();
    let ro3_proto::romsg::db_daily_activity_info_increment::activity_data_field_increment::Value::All(row) = row else {
        panic!("expected full daily activity row");
    };
    assert!(row.start_time > 0);
    assert!(row.end_time > row.start_time);
    let _ = fixture.cleanup;
}

async fn enter_shared_preparation(fixture: &mut Fixture, sessions: &[u64]) -> i64 {
    enter_shared_preparation_in(fixture, sessions, 3011130).await
}

async fn enter_shared_preparation_in(
    fixture: &mut Fixture,
    sessions: &[u64],
    scene_entry: i64,
) -> i64 {
    fixture
        .state
        .guild_challenge_open(
            1,
            &GuildDungeonChallengeOpenReq {
                difficulty: 1,
                stage: 1,
            }
            .encode_to_vec(),
        )
        .await
        .unwrap();
    outputs(&mut fixture.leader_frames);
    outputs(&mut fixture.member_frames);
    let mut run_id = 0;
    for session_id in sessions {
        fixture
            .state
            .enter_dungeon(
                *session_id,
                &EnterDungeonReq {
                    scene_entry,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        let frames = if *session_id == 1 {
            outputs(&mut fixture.leader_frames)
        } else {
            outputs(&mut fixture.member_frames)
        };
        assert_eq!(
            response::<EnterDungeonRsp>(&frames, msg_id::DUNGEON_ENTER).result,
            0
        );
        run_id = fixture.state.guild_challenge_run_id(*session_id).unwrap();
        fixture
            .state
            .sessions
            .get_mut(session_id)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .scene_loading = false;
        fixture.state.on_guild_challenge_scene_loaded(*session_id);
    }
    outputs(&mut fixture.leader_frames);
    outputs(&mut fixture.member_frames);
    run_id
}

async fn start_encounter(fixture: &mut Fixture, run_id: i64) -> i64 {
    let start = ClientDungeonEvent {
        str_cmd: "DungeonStart".into(),
        ..Default::default()
    }
    .encode_to_vec();
    fixture
        .state
        .guild_challenge_client_event(1, &start)
        .await
        .unwrap();
    outputs(&mut fixture.leader_frames);
    assert!(fixture.state.guild_challenge.runs[&run_id]
        .started_ms
        .is_some());
    assert_eq!(fixture.state.monsters.len(), 1);
    let monster = fixture.state.monsters.values().next().unwrap().uid;
    fixture.state.monsters.get_mut(&monster).unwrap().life = crate::MonsterLife::Dead {
        remove_at_ms: crate::now_ms() + 1_000,
    };
    monster
}

async fn accept_participation(fixture: &mut Fixture, sessions: &[u64]) {
    for session_id in sessions {
        let role_id = fixture.state.sessions[session_id]
            .role
            .as_ref()
            .unwrap()
            .row
            .id;
        let (mut book, expected) = fixture
            .state
            .task_entry(*session_id)
            .unwrap_or_else(|| (ro3_proto::romsg::DbTaskInfo::default(), None));
        book.infos.insert(
            706070,
            ro3_proto::romsg::TaskInfo {
                task_id: 706070,
                status: 2,
                complete_num: vec![0],
                ..Default::default()
            },
        );
        book.complete_task_num.entry(706070).or_insert(0);
        let bytes = book.encode_to_vec();
        crate::tasks::save_task_book(fixture.state.roles.db(), role_id, expected, bytes.clone())
            .await
            .unwrap();
        fixture.state.store_task(*session_id, book, Some(bytes));
    }
}

fn enable_story(fixture: &mut Fixture) {
    let root = fixture.cleanup.0.clone();
    std::fs::write(
        root.join("data/config/PlotInterpretation.json"),
        serde_json::to_vec(&serde_json::json!({
            "3005":{"_iID":3005,"_kSkip":[1]},"3006":{"_iID":3006,"_kSkip":[1]},
            "3007":{"_iID":3007,"_kSkip":[1]}
        }))
        .unwrap(),
    )
    .unwrap();
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        root.join("data"),
    ))));
}

fn finish_plot(fixture: &mut Fixture, session_id: u64, plot: i64) {
    assert!(fixture.state.guild_challenge_plot_ended(
        session_id,
        &ro3_proto::romsg::PlotActingTriggerReq { plot_id: plot }.encode_to_vec(),
    ));
}

#[tokio::test]
async fn opening_and_win_stories_are_once_per_member_and_gate_results() {
    let mut fixture = fixture().await;
    enable_story(&mut fixture);
    accept_participation(&mut fixture, &[1, 2]).await;
    let run_id = enter_shared_preparation(&mut fixture, &[1, 2]).await;
    for session_id in [1, 2] {
        assert!(fixture.state.guild_challenge.runs[&run_id]
            .opening_sent
            .contains(&session_id));
    }
    fixture.state.on_guild_challenge_scene_loaded(1);
    assert!(outputs(&mut fixture.leader_frames)
        .iter()
        .all(|(id, _)| *id != msg_id::DUNGEON_EVENT));
    start_encounter(&mut fixture, run_id).await;
    fixture.state.queue_guild_challenge_kill(run_id);
    fixture.state.tick_guild_challenge_runs().await.unwrap();
    assert!(fixture.state.guild_challenge.runs[&run_id].settled);
    assert!(!fixture.state.guild_challenge.runs[&run_id].ending_done);
    assert!(outputs(&mut fixture.leader_frames)
        .iter()
        .all(|(id, _)| *id != msg_id::DUNGEON_RESULT));
    finish_plot(&mut fixture, 1, 3006);
    fixture.state.tick_guild_challenge_runs().await.unwrap();
    assert!(outputs(&mut fixture.leader_frames)
        .iter()
        .all(|(id, _)| *id != msg_id::DUNGEON_RESULT));
    finish_plot(&mut fixture, 2, 3006);
    fixture.state.tick_guild_challenge_runs().await.unwrap();
    assert!(fixture.state.guild_challenge.runs[&run_id].ending_done);
    assert!(outputs(&mut fixture.leader_frames)
        .iter()
        .any(|(id, _)| *id == msg_id::DUNGEON_RESULT));
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn win_story_timeout_releases_result_without_replaying_it() {
    let mut fixture = fixture().await;
    enable_story(&mut fixture);
    accept_participation(&mut fixture, &[1]).await;
    let run_id = enter_shared_preparation(&mut fixture, &[1]).await;
    start_encounter(&mut fixture, run_id).await;
    fixture.state.queue_guild_challenge_kill(run_id);
    fixture.state.tick_guild_challenge_runs().await.unwrap();
    assert!(!fixture.state.guild_challenge.runs[&run_id].ending_done);
    fixture
        .state
        .guild_challenge
        .runs
        .get_mut(&run_id)
        .unwrap()
        .story_deadline_ms = 0;
    fixture.state.tick_guild_challenge_runs().await.unwrap();
    assert!(fixture.state.guild_challenge.runs[&run_id].ending_done);
    assert!(outputs(&mut fixture.leader_frames)
        .iter()
        .any(|(id, _)| *id == msg_id::DUNGEON_RESULT));
    fixture.state.on_guild_challenge_scene_loaded(1);
    assert!(outputs(&mut fixture.leader_frames)
        .iter()
        .all(|(id, _)| *id != msg_id::DUNGEON_EVENT));
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn won_whale_stage_lands_in_its_untracked_lobby_and_spawns_kafra_once() {
    let mut fixture = fixture().await;
    enable_story(&mut fixture);
    accept_participation(&mut fixture, &[1, 2]).await;
    let run_id = enter_shared_preparation(&mut fixture, &[1, 2]).await;
    let root = fixture.cleanup.0.clone();
    let mut dungeons: serde_json::Value = serde_json::from_slice(
        &std::fs::read(root.join("data/config/DungeonConfig.json")).unwrap(),
    )
    .unwrap();
    dungeons["3011108"] = serde_json::json!({
        "_iID":3011108,"_kName":[1],"_kResSceneEditorName":"stage_whale",
        "_iMapResourceID":501,"_iGamePlayType":19,"_iGamePlayGroup":3011108,"_iLimitTime":36000000
    });
    dungeons["3011109"] = serde_json::json!({
        "_iID":3011109,"_kName":[1],"_kResSceneEditorName":"lobby_3011109",
        "_iMapResourceID":501,"_iGamePlayType":19,"_iGamePlayGroup":3011108,"_iLimitTime":36000000
    });
    std::fs::write(
        root.join("data/config/DungeonConfig.json"),
        serde_json::to_vec(&dungeons).unwrap(),
    )
    .unwrap();
    std::fs::write(
        root.join("data/sceneeditor/stage_whale.json"),
        serde_json::to_vec(&serde_json::json!({
            "m_kBornPoints":[{"isDefault":true,"position":{"x":1.0,"y":0.0,"z":1.0},"direction":0.0}],
            "m_kAllPoints":{"20":{"position":{"x":2.0,"y":0.0,"z":2.0},"direction":0.0,"monsterType":0}},
            "kNpcList":{},"m_kWorldMonsterSpawnPoints":{},"m_kWorldMonsterSpawnGroups":{}
        }))
        .unwrap(),
    ).unwrap();
    let mut respawns: serde_json::Value = serde_json::from_slice(
        &std::fs::read(root.join("data/config/NpcLevelPointRespawnConfig.json")).unwrap(),
    )
    .unwrap();
    respawns["kafra"] =
        serde_json::json!({"_iMapid":3011109,"_iLevel":-1,"_iNpcid":4115001,"_iRespawnpointid":19});
    respawns["boss"] =
        serde_json::json!({"_iMapid":3011108,"_iLevel":1,"_iNpcid":6000041,"_iRespawnpointid":20});
    std::fs::write(
        root.join("data/config/NpcLevelPointRespawnConfig.json"),
        serde_json::to_vec(&respawns).unwrap(),
    )
    .unwrap();
    let mut challenges: serde_json::Value = serde_json::from_slice(
        &std::fs::read(root.join("data/config/GuildChallengeConfig.json")).unwrap(),
    )
    .unwrap();
    challenges["1001"]["_kDungeonId"] = serde_json::json!([3011108]);
    std::fs::write(
        root.join("data/config/GuildChallengeConfig.json"),
        serde_json::to_vec(&challenges).unwrap(),
    )
    .unwrap();
    let mut rewards: serde_json::Value = serde_json::from_slice(
        &std::fs::read(root.join("data/config/GuildChallengeRewardConfig.json")).unwrap(),
    )
    .unwrap();
    rewards["1"]["_kRewardStageAuction"] = serde_json::json!(0);
    std::fs::write(
        root.join("data/config/GuildChallengeRewardConfig.json"),
        serde_json::to_vec(&rewards).unwrap(),
    )
    .unwrap();
    let mut tasks: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("data/config/TaskConfig.json")).unwrap())
            .unwrap();
    tasks["9000002"]["_iDungeonID"] = serde_json::json!(3011108);
    std::fs::write(
        root.join("data/config/TaskConfig.json"),
        serde_json::to_vec(&tasks).unwrap(),
    )
    .unwrap();
    let mut npcs: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("data/config/NPCConfig.json")).unwrap())
            .unwrap();
    npcs["4115001"] = serde_json::json!({"_iID":4115001,"_iNPCType":2,"_iInteractID":[411500101]});
    std::fs::write(
        root.join("data/config/NPCConfig.json"),
        serde_json::to_vec(&npcs).unwrap(),
    )
    .unwrap();
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        root.join("data"),
    ))));
    fixture
        .state
        .guild_challenge
        .runs
        .get_mut(&run_id)
        .unwrap()
        .scene = 3011108;
    for session_id in [1, 2] {
        let role = fixture
            .state
            .sessions
            .get_mut(&session_id)
            .unwrap()
            .role
            .as_mut()
            .unwrap();
        role.scene = 3011108;
        role.instance_id = run_id;
    }
    start_encounter(&mut fixture, run_id).await;
    fixture.state.queue_guild_challenge_kill(run_id);
    fixture.state.tick_guild_challenge_runs().await.unwrap();
    assert_eq!(fixture.state.guild_challenge.runs[&run_id].story, 3006);
    for session_id in [1, 2] {
        finish_plot(&mut fixture, session_id, 3006);
    }
    fixture.state.tick_guild_challenge_runs().await.unwrap();
    assert!(fixture.state.guild_challenge.runs[&run_id].lobby);
    assert_eq!(fixture.state.guild_challenge.runs[&run_id].scene, 3011109);
    for session_id in [1, 2] {
        assert_eq!(
            fixture.state.sessions[&session_id]
                .role
                .as_ref()
                .unwrap()
                .scene,
            3011109
        );
        fixture.state.on_guild_challenge_scene_loaded(session_id);
    }
    assert_eq!(
        fixture.state.guild_challenge_actors[&run_id]
            .active()
            .iter()
            .filter(|actor| actor.npc() == 4115001)
            .count(),
        1
    );
    let _ = fixture.cleanup;
}

async fn install_two_stage_lobby(fixture: &mut Fixture) {
    let root = fixture.cleanup.0.clone();
    let mut dungeons: serde_json::Value = serde_json::from_slice(
        &std::fs::read(root.join("data/config/DungeonConfig.json")).unwrap(),
    )
    .unwrap();
    for (scene, group) in [(3011120, 3011121), (3011121, 3011121), (3011122, 3011121)] {
        dungeons[scene.to_string()] = serde_json::json!({
            "_iID":scene,"_kName":[1],"_kResSceneEditorName":"map_gc",
            "_iMapResourceID":501,"_iGamePlayType":19,"_iGamePlayGroup":group,
            "_iLimitTime":36000000
        });
    }
    std::fs::write(
        root.join("data/config/DungeonConfig.json"),
        serde_json::to_vec(&dungeons).unwrap(),
    )
    .unwrap();
    let points = serde_json::json!({
        "20":{"position":{"x":160.0,"y":0.0,"z":192.0},"direction":0.0,"monsterType":0},
        "75":{"position":{"x":164.0,"y":0.0,"z":192.0},"direction":0.0,"monsterType":0},
        "16":{"position":{"x":10.0,"y":0.0,"z":10.0},"direction":0.0,"monsterType":0},
        "21":{"position":{"x":160.0,"y":0.0,"z":192.0},"direction":0.0,"monsterType":0},
        "26":{"position":{"x":12.0,"y":0.0,"z":12.0},"direction":0.0,"monsterType":0}
    });
    std::fs::write(
        root.join("data/sceneeditor/map_gc.json"),
        serde_json::to_vec(&serde_json::json!({
            "m_kBornPoints":[{"isDefault":true,"position":{"x":156.0,"y":0.0,"z":192.0},"direction":0.0}],
            "m_kAllPoints":points,"kNpcList":{},"m_kWorldMonsterSpawnPoints":{},
            "m_kWorldMonsterSpawnGroups":{}
        })).unwrap(),
    ).unwrap();
    let mut respawns: serde_json::Value = serde_json::from_slice(
        &std::fs::read(root.join("data/config/NpcLevelPointRespawnConfig.json")).unwrap(),
    )
    .unwrap();
    respawns["lobby_boss"] =
        serde_json::json!({"_iMapid":3011120,"_iLevel":1,"_iNpcid":6000041,"_iRespawnpointid":20});
    respawns["next_boss"] =
        serde_json::json!({"_iMapid":3011121,"_iLevel":1,"_iNpcid":6000041,"_iRespawnpointid":21});
    respawns["lobby_kafra"] =
        serde_json::json!({"_iMapid":3011121,"_iLevel":-1,"_iNpcid":4115001,"_iRespawnpointid":75});
    respawns["flats_kafra"] =
        serde_json::json!({"_iMapid":3011122,"_iLevel":-1,"_iNpcid":4115001,"_iRespawnpointid":16});
    std::fs::write(
        root.join("data/config/NpcLevelPointRespawnConfig.json"),
        serde_json::to_vec(&respawns).unwrap(),
    )
    .unwrap();
    let mut npcs: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("data/config/NPCConfig.json")).unwrap())
            .unwrap();
    npcs["4115001"] = serde_json::json!({"_iID":4115001,"_iNPCType":2,"_iInteractID":[411500101]});
    std::fs::write(
        root.join("data/config/NPCConfig.json"),
        serde_json::to_vec(&npcs).unwrap(),
    )
    .unwrap();
    let mut rewards: serde_json::Value = serde_json::from_slice(
        &std::fs::read(root.join("data/config/GuildChallengeRewardConfig.json")).unwrap(),
    )
    .unwrap();
    let mut challenges: serde_json::Value = serde_json::from_slice(
        &std::fs::read(root.join("data/config/GuildChallengeConfig.json")).unwrap(),
    )
    .unwrap();
    challenges["1001"]["_kStageId"] = serde_json::json!([1, 2]);
    challenges["1001"]["_kDungeonId"] = serde_json::json!([3011120, 3011121]);
    std::fs::write(
        root.join("data/config/GuildChallengeConfig.json"),
        serde_json::to_vec(&challenges).unwrap(),
    )
    .unwrap();
    for stage in [1, 2] {
        rewards[stage.to_string()] = serde_json::json!({
            "_iGuildChallengeId":1001,"_iStage":stage,"_kRewardStagePersonal":0,
            "_kRewardStageAuction":0
        });
    }
    std::fs::write(
        root.join("data/config/GuildChallengeRewardConfig.json"),
        serde_json::to_vec(&rewards).unwrap(),
    )
    .unwrap();
    let mut tasks: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("data/config/TaskConfig.json")).unwrap())
            .unwrap();
    tasks["9000020"]["_iDungeonID"] = serde_json::json!(3011120);
    tasks["9000021"]["_iDungeonID"] = serde_json::json!(3011121);
    std::fs::write(
        root.join("data/config/TaskConfig.json"),
        serde_json::to_vec(&tasks).unwrap(),
    )
    .unwrap();
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        root.join("data"),
    ))));
}

#[tokio::test]
async fn kafra_confirms_lobby_and_client_enters_the_next_stage_for_each_member() {
    let mut fixture = fixture().await;
    enable_story(&mut fixture);
    install_two_stage_lobby(&mut fixture).await;
    let run_id = enter_shared_preparation_in(&mut fixture, &[2], 3011120).await;
    fixture
        .state
        .guild_challenge
        .runs
        .get_mut(&run_id)
        .unwrap()
        .members
        .push(1);
    fixture
        .state
        .guild_challenge
        .runs_by_session
        .insert(1, run_id);
    fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .instance_id = run_id;
    fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .scene_loading = false;
    fixture.state.on_guild_challenge_scene_loaded(1);
    outputs(&mut fixture.leader_frames);
    outputs(&mut fixture.member_frames);
    fixture
        .state
        .guild_challenge
        .runs
        .get_mut(&run_id)
        .unwrap()
        .scene = 3011120;
    for session_id in [1, 2] {
        let role = fixture
            .state
            .sessions
            .get_mut(&session_id)
            .unwrap()
            .role
            .as_mut()
            .unwrap();
        role.scene = 3011120;
        role.instance_id = run_id;
    }
    start_encounter(&mut fixture, run_id).await;
    fixture.state.queue_guild_challenge_kill(run_id);
    fixture.state.tick_guild_challenge_runs().await.unwrap();
    assert_eq!(fixture.state.guild_challenge.runs[&run_id].story, 3006);
    for session_id in [1, 2] {
        finish_plot(&mut fixture, session_id, 3006);
    }
    fixture.state.tick_guild_challenge_runs().await.unwrap();
    assert!(fixture.state.guild_challenge.runs[&run_id].lobby);
    assert_eq!(fixture.state.guild_challenge.runs[&run_id].scene, 3011122);
    for session_id in [1, 2] {
        assert_eq!(
            fixture.state.sessions[&session_id]
                .role
                .as_ref()
                .unwrap()
                .scene,
            3011122
        );
        fixture
            .state
            .sessions
            .get_mut(&session_id)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .scene_loading = false;
        fixture.state.on_guild_challenge_scene_loaded(session_id);
    }
    let pos = fixture.state.guild_challenge_actors[&run_id]
        .placement(
            fixture.state.guild_challenge_actors[&run_id]
                .active()
                .iter()
                .find(|actor| actor.npc() == 4115001)
                .unwrap()
                .uid,
        )
        .unwrap()
        .pos;
    fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .pos = pos;
    let kafra = fixture
        .state
        .guild_challenge_kafra_interaction(
            1,
            &ro3_proto::romsg::NpcInteractionReq {
                npc_uid: fixture.state.guild_challenge_actors[&run_id]
                    .active()
                    .iter()
                    .find(|actor| actor.npc() == 4115001)
                    .map(|actor| actor.uid as i64)
                    .unwrap_or(0),
                interaction_id: 411500101,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(kafra.result, 0);
    assert_eq!(
        fixture.state.sessions[&1]
            .role
            .as_ref()
            .unwrap()
            .instance_id,
        run_id
    );
    assert!(
        !fixture.state.sessions[&1]
            .role
            .as_ref()
            .unwrap()
            .scene_loading
    );
    assert_eq!(fixture.state.guild_challenge.runs[&run_id].stage, 1);
    assert_eq!(
        fixture.state.sessions[&1].role.as_ref().unwrap().scene,
        3011122
    );
    assert_eq!(
        fixture.state.sessions[&2].role.as_ref().unwrap().scene,
        3011122
    );
    fixture
        .state
        .enter_dungeon(
            1,
            &EnterDungeonReq {
                scene_entry: 3011121,
                ..Default::default()
            }
            .encode_to_vec(),
        )
        .await
        .unwrap();
    assert_eq!(
        response::<EnterDungeonRsp>(&outputs(&mut fixture.leader_frames), msg_id::DUNGEON_ENTER)
            .result,
        0
    );
    let next_run_id = fixture.state.guild_challenge_run_id(1).unwrap();
    assert_ne!(next_run_id, run_id);
    assert!(fixture.state.guild_challenge.runs.contains_key(&run_id));
    assert_eq!(fixture.state.guild_challenge.runs[&next_run_id].stage, 2);
    assert_eq!(
        fixture.state.guild_challenge.runs[&next_run_id].scene,
        3011121
    );
    assert_eq!(
        fixture.state.guild_challenge.runs[&next_run_id]
            .loaded
            .len(),
        0
    );
    assert_eq!(
        fixture.state.sessions[&2].role.as_ref().unwrap().scene,
        3011122
    );
    fixture.state.on_guild_challenge_scene_loaded(1);
    fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .scene_loading = false;
    assert!(fixture.state.guild_challenge.runs[&next_run_id]
        .started_ms
        .is_none());
    assert!(
        !fixture.state.sessions[&2]
            .role
            .as_ref()
            .unwrap()
            .scene_loading
    );
    assert_eq!(
        fixture.state.sessions[&2]
            .role
            .as_ref()
            .unwrap()
            .instance_id,
        run_id
    );
    assert_eq!(
        fixture.state.guild_challenge.states[&fixture.guild_id]
            .state
            .stage,
        2
    );
    assert_eq!(fixture.state.guild_challenge.runs[&next_run_id].stage, 2);
    assert_eq!(
        fixture.state.guild_challenge.runs[&next_run_id].scene,
        3011121
    );
    assert!(!fixture.state.guild_challenge.runs[&next_run_id].lobby);
    assert!(fixture.state.live_transports.contains(&2));
    assert_eq!(
        fixture.state.sessions[&2]
            .role
            .as_ref()
            .unwrap()
            .row
            .guild_id,
        fixture.guild_id
    );
    fixture
        .state
        .enter_dungeon(
            2,
            &EnterDungeonReq {
                scene_entry: 3011121,
                ..Default::default()
            }
            .encode_to_vec(),
        )
        .await
        .unwrap();
    assert_eq!(
        response::<EnterDungeonRsp>(&outputs(&mut fixture.member_frames), msg_id::DUNGEON_ENTER)
            .result,
        0
    );
    assert_eq!(fixture.state.guild_challenge_run_id(2), Some(next_run_id));
    assert_eq!(
        fixture.state.guild_challenge.runs[&next_run_id]
            .members
            .len(),
        2
    );
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn guild_challenge_auction_publication_and_protocol_flow_are_idempotent() {
    let mut fixture = fixture().await;
    let run_id = enter_shared_preparation(&mut fixture, &[1, 2]).await;
    let root = fixture.cleanup.0.clone();
    let mut rewards: serde_json::Value = serde_json::from_slice(
        &std::fs::read(root.join("data/config/GuildChallengeRewardConfig.json")).unwrap(),
    )
    .unwrap();
    rewards["1"]["_kRewardStageAuction"] = serde_json::json!(9001);
    let mut groups: serde_json::Value = serde_json::from_slice(
        &std::fs::read(root.join("data/config/MultiverseGroupConfig.json")).unwrap(),
    )
    .unwrap();
    groups["9001"] = serde_json::json!({"_iID":9001,"_iValue_101":9002,"_iValue_default":9002});
    let mut awards: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("data/config/AwardConfig.json")).unwrap())
            .unwrap();
    awards["9002"] = serde_json::json!([{
        "_iID":9002,"_iDropPool":0,"_kAward":[[1200000,2,0]],"_kEXP":{},"_kCondition":{},"_kServerOpenDay":{}
    }]);
    for (name, value) in [
        ("GuildChallengeRewardConfig.json", rewards),
        ("MultiverseGroupConfig.json", groups),
        ("AwardConfig.json", awards),
    ] {
        std::fs::write(
            root.join("data/config").join(name),
            serde_json::to_vec(&value).unwrap(),
        )
        .unwrap();
    }
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        root.join("data"),
    ))));
    let run = fixture.state.guild_challenge.runs[&run_id].clone();
    let participants = [
        fixture.leader_id(),
        fixture.state.sessions[&2].role.as_ref().unwrap().row.id,
    ];
    fixture
        .state
        .publish_guild_challenge_auction(&run, &participants, 1)
        .await
        .unwrap();
    fixture
        .state
        .publish_guild_challenge_auction(&run, &participants, 1)
        .await
        .unwrap();
    let before_recovery = fixture
        .state
        .roles
        .guild_challenge_auction_lots(fixture.guild_id)
        .await
        .unwrap();
    let source_key = before_recovery[0].source_key.clone();
    let mut recovered_run = guild_challenge::Run {
        id: 0,
        nonce: 0,
        guild_id: run.guild_id,
        cycle: run.cycle,
        difficulty: run.difficulty,
        stage: run.stage,
        scene: 0,
        config_id: run.config_id,
        end: 0,
        members: Vec::new(),
        loaded: HashSet::new(),
        return_points: HashMap::new(),
        started_ms: None,
        settled: true,
        result: None,
        whale: None,
        story: 0,
        story_watchers: HashSet::new(),
        story_deadline_ms: 0,
        opening_sent: HashSet::new(),
        lobby: false,
        ending_done: true,
    };
    recovered_run.nonce = u128::from_str_radix(source_key.rsplit_once(':').unwrap().1, 16).unwrap();
    recovered_run.id = source_key
        .rsplit_once(':')
        .unwrap()
        .0
        .rsplit_once(':')
        .unwrap()
        .1
        .parse()
        .unwrap();
    fixture
        .state
        .publish_guild_challenge_auction(&recovered_run, &participants, 1)
        .await
        .unwrap();
    assert_eq!(
        fixture
            .state
            .roles
            .guild_challenge_auction_lots(fixture.guild_id)
            .await
            .unwrap(),
        before_recovery
    );
    let mut repeated_clear = run.clone();
    repeated_clear.nonce = repeated_clear.nonce.wrapping_add(1);
    fixture
        .state
        .publish_guild_challenge_auction(&repeated_clear, &participants, 1)
        .await
        .unwrap();
    let lots = fixture
        .state
        .roles
        .guild_challenge_auction_lots(fixture.guild_id)
        .await
        .unwrap();
    assert_eq!(lots.len(), 4);
    assert!(lots
        .iter()
        .all(|lot| lot.src_type == 1003 && lot.entry == 1200000 && lot.id > 0));
    assert_eq!(
        lots.iter()
            .map(|lot| lot.source_key.as_str())
            .collect::<std::collections::HashSet<_>>()
            .len(),
        2
    );
    assert_eq!(
        fixture.state.guild_challenge.states[&fixture.guild_id]
            .state
            .auction_entries,
        vec![1200000, 1200000, 1200000, 1200000]
    );
    outputs(&mut fixture.leader_frames);
    fixture
        .state
        .guild_challenge_auction_request(
            1,
            guild_challenge_auction::QUERY,
            &ro3_proto::romsg::QueryAuctionReq {
                auction_type: ro3_proto::romsg::AuctionType::Guild as i32,
                src_type: 1003,
                start_index: 1,
                end_index: 500,
                ..Default::default()
            }
            .encode_to_vec(),
        )
        .await;
    let frames = outputs(&mut fixture.leader_frames);
    let query =
        response::<ro3_proto::romsg::QueryAuctionRes>(&frames, guild_challenge_auction::QUERY);
    assert_eq!(query.total_num, 4);
    assert_eq!(query.auctions.len(), 4);
    let id = query.auctions[0].auction_id;
    let mut lot = fixture
        .state
        .roles
        .guild_challenge_auction_lots(fixture.guild_id)
        .await
        .unwrap()
        .into_iter()
        .find(|lot| lot.id == id)
        .unwrap();
    lot.start = crate::now_secs() as i64 - 1;
    lot.state = 2;
    fixture
        .state
        .roles
        .db()
        .write(move |conn| {
            conn.execute(
                "UPDATE guild_challenge_auction_lot SET start = ?2, payload = ?3 WHERE id = ?1",
                rusqlite::params![id, lot.start, serde_json::to_vec(&lot).unwrap()],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    for session_id in [1, 2] {
        let role = fixture
            .state
            .sessions
            .get_mut(&session_id)
            .unwrap()
            .role
            .as_mut()
            .unwrap();
        role.currency.push((1, 10_000));
    }
    fixture
        .state
        .roles
        .save_bag(
            fixture.leader_id(),
            fixture.state.sessions[&1]
                .role
                .as_ref()
                .unwrap()
                .items
                .clone(),
            fixture.state.sessions[&1]
                .role
                .as_ref()
                .unwrap()
                .currency
                .clone(),
        )
        .await
        .unwrap();
    fixture
        .state
        .guild_challenge_auction_request(
            1,
            guild_challenge_auction::BID,
            &ro3_proto::romsg::BiddingAuctionReq {
                auction_id: id,
                price: 500,
                op_type: ro3_proto::romsg::BiddingType::Manual as i32,
                guild_id: fixture.guild_id,
                ..Default::default()
            }
            .encode_to_vec(),
        )
        .await;
    let response = response::<ro3_proto::romsg::BiddingAuctionRes>(
        &outputs(&mut fixture.leader_frames),
        guild_challenge_auction::BID,
    );
    assert_eq!(response.result, 0);
    assert!(response.bidding_auction_item.is_some());
    let _ = fixture.cleanup;
}

async fn publish_test_auction(fixture: &mut Fixture) -> ro3_db::GuildChallengeAuctionLot {
    let root = fixture.cleanup.0.clone();
    let mut rewards: serde_json::Value = serde_json::from_slice(
        &std::fs::read(root.join("data/config/GuildChallengeRewardConfig.json")).unwrap(),
    )
    .unwrap();
    rewards["1"]["_kRewardStageAuction"] = serde_json::json!(9001);
    let mut groups: serde_json::Value = serde_json::from_slice(
        &std::fs::read(root.join("data/config/MultiverseGroupConfig.json")).unwrap(),
    )
    .unwrap();
    groups["9001"] = serde_json::json!({"_iID":9001,"_iValue_101":9002,"_iValue_default":9002});
    let mut awards: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("data/config/AwardConfig.json")).unwrap())
            .unwrap();
    awards["9002"] = serde_json::json!([{
        "_iID":9002,"_iDropPool":0,"_kAward":[[1200000,1,0]],
        "_kEXP":{},"_kCondition":{},"_kServerOpenDay":{}
    }]);
    for (name, value) in [
        ("GuildChallengeRewardConfig.json", rewards),
        ("MultiverseGroupConfig.json", groups),
        ("AwardConfig.json", awards),
    ] {
        std::fs::write(
            root.join("data/config").join(name),
            serde_json::to_vec(&value).unwrap(),
        )
        .unwrap();
    }
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        root.join("data"),
    ))));
    let run_id = enter_shared_preparation(fixture, &[1]).await;
    let run = fixture.state.guild_challenge.runs[&run_id].clone();
    fixture
        .state
        .publish_guild_challenge_auction(
            &run,
            &[
                fixture.leader_id(),
                fixture.state.sessions[&2].role.as_ref().unwrap().row.id,
            ],
            1,
        )
        .await
        .unwrap();
    fixture
        .state
        .roles
        .guild_challenge_auction_lots(fixture.guild_id)
        .await
        .unwrap()
        .remove(0)
}

async fn save_test_auction_lot(fixture: &Fixture, lot: &ro3_db::GuildChallengeAuctionLot) {
    let lot = lot.clone();
    let payload = serde_json::to_vec(&lot).unwrap();
    fixture
        .state
        .roles
        .db()
        .write(move |conn| {
            conn.execute(
                "UPDATE guild_challenge_auction_lot SET state = ?2, start = ?3, end = ?4, payload = ?5 WHERE id = ?1",
                rusqlite::params![lot.id, lot.state, lot.start, lot.end, payload],
            )?;
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn fixed_auction_purchase_delivers_once_and_expiring_bid_syncs_items() {
    let mut fixture = fixture().await;
    let fixed = publish_test_auction(&mut fixture).await;
    let mut manual = fixed.clone();
    manual.id += 1;
    manual.key = format!("{}:second", manual.key);
    manual.source_key = format!("{}:second", manual.source_key);
    manual.owner = 0;
    manual.reserve = 0;
    manual.price = 500;
    manual.state = 1;
    fixture
        .state
        .roles
        .publish_guild_challenge_auction(
            manual.source_key.clone(),
            fixture.guild_id,
            vec![manual.clone()],
        )
        .await
        .unwrap();
    manual = fixture
        .state
        .roles
        .guild_challenge_auction_lots(fixture.guild_id)
        .await
        .unwrap()
        .into_iter()
        .find(|lot| lot.source_key == manual.source_key)
        .unwrap();
    manual.start = crate::now_secs() as i64 - 1;
    manual.state = 2;
    let manual_id = manual.id;
    fixture
        .state
        .roles
        .db()
        .write(move |conn| {
            let id = manual.id;
            let payload = serde_json::to_vec(&manual).unwrap();
            conn.execute(
                "UPDATE guild_challenge_auction_lot SET state = 2, start = ?2, payload = ?3 WHERE id = ?1",
                rusqlite::params![id, manual.start, payload],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    for session_id in [1, 2] {
        let role = fixture
            .state
            .sessions
            .get_mut(&session_id)
            .unwrap()
            .role
            .as_mut()
            .unwrap();
        role.currency.push((1, 10_000));
    }
    let member = fixture.state.sessions[&2].role.as_ref().unwrap();
    fixture
        .state
        .roles
        .save_bag(member.row.id, member.items.clone(), member.currency.clone())
        .await
        .unwrap();
    let mut fixed = fixed;
    fixed.start = crate::now_secs() as i64 - 1;
    fixed.state = 2;
    fixed.bind = 1;
    let fixed_payload = serde_json::to_vec(&fixed).unwrap();
    fixture
        .state
        .roles
        .db()
        .write(move |conn| {
            conn.execute(
                "UPDATE guild_challenge_auction_lot SET start = ?2, payload = ?3 WHERE id = ?1",
                rusqlite::params![fixed.id, fixed.start, fixed_payload],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let leader = fixture.state.sessions[&1].role.as_ref().unwrap();
    fixture
        .state
        .roles
        .save_bag(leader.row.id, leader.items.clone(), leader.currency.clone())
        .await
        .unwrap();
    outputs(&mut fixture.leader_frames);
    fixture
        .state
        .guild_challenge_auction_request(
            2,
            guild_challenge_auction::BID,
            &ro3_proto::romsg::BiddingAuctionReq {
                auction_id: fixed.id,
                price: 2000,
                op_type: ro3_proto::romsg::BiddingType::Fixed as i32,
                guild_id: fixture.guild_id,
                ..Default::default()
            }
            .encode_to_vec(),
        )
        .await;
    let frames = outputs(&mut fixture.member_frames);
    assert_eq!(
        response::<ro3_proto::romsg::BiddingAuctionRes>(&frames, guild_challenge_auction::BID)
            .result,
        0
    );
    assert_eq!(
        currency(fixture.state.sessions[&2].role.as_ref().unwrap(), 1),
        8000
    );
    let mailbox = ro3_db::social::MailboxStore::new(fixture.state.roles.db().clone());
    let member_id = fixture.state.sessions[&2].role.as_ref().unwrap().row.id;
    let bytes = mailbox.load(member_id).await.unwrap().unwrap();
    let stored: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert!(
        stored["Letters"]
            .as_array()
            .unwrap()
            .iter()
            .any(|letter| { letter["SourceKey"] == format!("auction:{}:award", fixed.id) }),
        "missing fixed award in {stored}"
    );
    let award = stored["Letters"]
        .as_array()
        .unwrap()
        .iter()
        .find(|letter| letter["TemplateId"] == 1042)
        .unwrap();
    assert_eq!(award["SourceKey"], format!("auction:{}:award", fixed.id));
    assert_eq!(award["Attachments"][0]["Entry"], 1200000);
    assert_eq!(award["Bind"][0], 1);
    let mail = ro3_micro::MailService::new(
        fixture.state.roles.db().clone(),
        fixture.state.roles.clone(),
        ro3_micro::ActiveRoles::default(),
        ro3_micro::PushHub::default(),
    )
    .with_game_data(fixture.state.world_data.data().clone());
    fixture.state.config.mail = Some(mail);
    let mail_id = award["Id"].as_str().unwrap().to_string();
    outputs(&mut fixture.member_frames);
    fixture
        .state
        .claim_mail(
            2,
            &ro3_proto::romsg::ClaimMailReq {
                mail_uid: vec![mail_id.clone()],
            }
            .encode_to_vec(),
        )
        .await
        .unwrap();
    let claimed = fixture.state.roles.load_items(member_id).await.unwrap();
    let item = claimed.iter().find(|item| item.entry == 1200000).unwrap();
    assert_eq!(item.stack, 1);
    assert_eq!(item.bind_type, 1);
    assert_eq!(
        response::<ro3_proto::romsg::ClaimMailRsp>(
            &outputs(&mut fixture.member_frames),
            msg_id::CLAIM_MAIL
        )
        .result,
        0
    );
    fixture
        .state
        .claim_mail(
            2,
            &ro3_proto::romsg::ClaimMailReq {
                mail_uid: vec![mail_id],
            }
            .encode_to_vec(),
        )
        .await
        .unwrap();
    assert_eq!(
        response::<ro3_proto::romsg::ClaimMailRsp>(
            &outputs(&mut fixture.member_frames),
            msg_id::CLAIM_MAIL
        )
        .result,
        150
    );
    assert_eq!(
        fixture
            .state
            .roles
            .load_items(member_id)
            .await
            .unwrap()
            .iter()
            .filter(|item| item.entry == 1200000)
            .map(|item| item.stack)
            .sum::<i32>(),
        1
    );
    fixture
        .state
        .guild_challenge_auction_request(
            1,
            guild_challenge_auction::BID,
            &ro3_proto::romsg::BiddingAuctionReq {
                auction_id: manual_id,
                price: 600,
                op_type: ro3_proto::romsg::BiddingType::Manual as i32,
                guild_id: fixture.guild_id,
                ..Default::default()
            }
            .encode_to_vec(),
        )
        .await;
    assert_eq!(
        response::<ro3_proto::romsg::BiddingAuctionRes>(
            &outputs(&mut fixture.leader_frames),
            guild_challenge_auction::BID
        )
        .result,
        0
    );
    assert_eq!(
        fixture.state.role_owner.get(&fixture.leader_id()).copied(),
        Some(1)
    );
    let expiring = fixture
        .state
        .roles
        .guild_challenge_auction_lots(fixture.guild_id)
        .await
        .unwrap()
        .into_iter()
        .find(|lot| lot.id == manual_id)
        .unwrap();
    assert_eq!(expiring.owner, fixture.leader_id());
    let mut expired = expiring.clone();
    expired.end = crate::now_secs() as i64 - 1;
    let payload = serde_json::to_vec(&expired).unwrap();
    let lot_id = expired.id;
    fixture
        .state
        .roles
        .db()
        .write(move |conn| {
            conn.execute(
                "UPDATE guild_challenge_auction_lot SET end = ?2, payload = ?3 WHERE id = ?1",
                rusqlite::params![lot_id, expired.end, payload],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let winner = fixture.leader_id();
    assert!(fixture.state.roles.get(winner).await.unwrap().is_some());
    let stored = fixture
        .state
        .roles
        .guild_challenge_auction_lots(fixture.guild_id)
        .await
        .unwrap()
        .into_iter()
        .find(|lot| lot.id == lot_id)
        .unwrap();
    assert_eq!(stored, expired);
    fixture.state.next_guild_challenge_auction_tick_ms = 0;
    fixture.state.next_guild_challenge_auction_tick_ms = 0;
    fixture.state.tick_guild_challenge_auctions().await.unwrap();
    let bytes = mailbox.load(winner).await.unwrap().unwrap();
    let stored: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let award = stored["Letters"]
        .as_array()
        .unwrap()
        .iter()
        .find(|letter| letter["SourceKey"] == format!("auction:{}:award", lot_id))
        .unwrap();
    assert_eq!(award["Attachments"][0]["Entry"], 1200000);
    assert_eq!(
        fixture.state.sessions[&1]
            .role
            .as_ref()
            .unwrap()
            .items
            .iter()
            .filter(|item| item.entry == 1200000)
            .map(|item| item.stack)
            .sum::<i32>(),
        0
    );
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn world_auction_accepts_non_guild_buyers_and_keeps_participant_dividends() {
    let mut fixture = fixture().await;
    let mut lot = publish_test_auction(&mut fixture).await;
    let leader = fixture.state.sessions[&1].role.as_ref().unwrap().clone();
    let member = fixture.state.sessions[&2].role.as_ref().unwrap().clone();
    let outsider_row = fixture
        .state
        .roles
        .create(ro3_db::NewRole {
            account: "world-buyer",
            area: 1,
            name: "WorldBuyer",
            sex: 1,
            career: NOVICE_CAREER,
            hair: 0,
            spawn: ro3_db::Spawn::default(),
        })
        .await
        .unwrap();
    let outsider_id = outsider_row.id;
    let mut outsider = leader.clone();
    outsider.row = outsider_row;
    for role in [&leader, &member, &outsider] {
        fixture
            .state
            .roles
            .save_bag(role.row.id, Vec::new(), vec![(1, 10_000)])
            .await
            .unwrap();
    }
    lot.auction_type = ro3_proto::romsg::AuctionType::World as i32;
    lot.src_type = 2;
    lot.start = crate::now_secs() as i64 - 1;
    lot.end = crate::now_secs() as i64 + 600;
    lot.state = 2;
    let updated = lot.clone();
    fixture
        .state
        .roles
        .db()
        .write(move |conn| {
            conn.execute(
                "UPDATE guild_challenge_auction_lot SET state = 2, start = ?2, end = ?3, payload = ?4 WHERE id = ?1",
                rusqlite::params![lot.id, lot.start, lot.end, serde_json::to_vec(&updated).unwrap()],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let response = fixture
        .state
        .guild_challenge_auction_bid(
            1,
            &outsider,
            &ro3_proto::romsg::BiddingAuctionReq {
                auction_id: lot.id,
                price: 2_000,
                op_type: ro3_proto::romsg::BiddingType::Fixed as i32,
                ..Default::default()
            },
        )
        .await;
    assert_eq!(response.result, 0);
    assert_eq!(
        response.auction_type,
        ro3_proto::romsg::AuctionType::World as i32
    );
    assert_eq!(
        fixture
            .state
            .roles
            .load_currency(outsider_id)
            .await
            .unwrap(),
        vec![(1, 8_000)]
    );
    let bonuses = fixture
        .state
        .roles
        .guild_challenge_auction_dividends(member.row.id)
        .await
        .unwrap();
    assert_eq!(bonuses.len(), 1);
    assert_eq!(bonuses[0].3, 1_000);
    assert_eq!(bonuses[0].0, format!("world:{}", lot.id));
    let query = ro3_proto::romsg::QueryAuctionReq {
        auction_type: ro3_proto::romsg::AuctionType::World as i32,
        src_type: 0,
        start_index: 1,
        end_index: 100,
        auction_item_types: vec![1],
        ..Default::default()
    };
    fixture
        .state
        .guild_challenge_auction_request(1, guild_challenge_auction::QUERY, &query.encode_to_vec())
        .await;
    outputs(&mut fixture.leader_frames);
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn auction_auto_limit_increase_only_debits_the_difference_and_is_idempotent() {
    let mut fixture = fixture().await;
    let mut lot = publish_test_auction(&mut fixture).await;
    lot.start = crate::now_secs() as i64 - 1;
    lot.end = crate::now_secs() as i64 + 600;
    lot.state = 2;
    lot.owner = fixture.leader_id();
    lot.reserve = 600;
    lot.price = 500;
    lot.auto = true;
    lot.joined.push(lot.owner);
    let lot_id = lot.id;
    let payload = serde_json::to_vec(&lot).unwrap();
    fixture
        .state
        .roles
        .db()
        .write(move |conn| {
            conn.execute(
                "UPDATE guild_challenge_auction_lot SET state = 2, start = ?2, end = ?3, payload = ?4 WHERE id = ?1",
                rusqlite::params![lot.id, lot.start, lot.end, payload],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let leader = fixture.state.sessions[&1].role.as_ref().unwrap().clone();
    let role_id = leader.row.id;
    fixture
        .state
        .roles
        .save_bag(role_id, leader.items.clone(), vec![(1, 10_000)])
        .await
        .unwrap();
    let request = ro3_proto::romsg::BiddingAuctionReq {
        auction_id: lot_id,
        price: 900,
        op_type: ro3_proto::romsg::BiddingType::Auto as i32,
        guild_id: fixture.guild_id,
        ..Default::default()
    };
    let response = fixture
        .state
        .guild_challenge_auction_bid(1, &leader, &request)
        .await;
    assert_eq!(response.result, 0);
    assert_eq!(response.cur_price, 500);
    assert_eq!(
        response
            .auction_item
            .unwrap()
            .cur_max_auto_bidding
            .unwrap()
            .max_price,
        900
    );
    assert_eq!(
        fixture.state.roles.load_currency(role_id).await.unwrap(),
        vec![(1, 9_700)]
    );
    let repeated = fixture
        .state
        .guild_challenge_auction_bid(1, &leader, &request)
        .await;
    assert_eq!(repeated.result, 0);
    assert_eq!(repeated.cur_price, 500);
    assert_eq!(
        fixture.state.roles.load_currency(role_id).await.unwrap(),
        vec![(1, 9_700)]
    );
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn auction_function_gates_filter_queries_and_refuse_bids() {
    let mut fixture = fixture().await;
    let mut lot = publish_test_auction(&mut fixture).await;
    lot.start = crate::now_secs() as i64 - 1;
    lot.end = crate::now_secs() as i64 + 600;
    lot.state = 2;
    let payload = serde_json::to_vec(&lot).unwrap();
    fixture
        .state
        .roles
        .db()
        .write(move |conn| {
            conn.execute(
                "UPDATE guild_challenge_auction_lot SET state = 2, start = ?2, end = ?3, payload = ?4 WHERE id = ?1",
                rusqlite::params![lot.id, lot.start, lot.end, payload],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let root = fixture.cleanup.0.clone();
    std::fs::write(
        root.join("data/config/FunctionConfig.json"),
        serde_json::to_vec(&serde_json::json!({
            "4": {"_iID":4,"_kOpenCondition":999999},
            "401": {"_iID":401,"_kOpenCondition":0},
            "402": {"_iID":402,"_kOpenCondition":0}
        }))
        .unwrap(),
    )
    .unwrap();
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        root.join("data"),
    ))));
    let query = ro3_proto::romsg::QueryAuctionReq {
        auction_type: ro3_proto::romsg::AuctionType::Guild as i32,
        start_index: 1,
        end_index: 100,
        ..Default::default()
    };
    fixture
        .state
        .guild_challenge_auction_request(1, guild_challenge_auction::QUERY, &query.encode_to_vec())
        .await;
    assert_eq!(
        response::<ro3_proto::romsg::QueryAuctionRes>(
            &outputs(&mut fixture.leader_frames),
            guild_challenge_auction::QUERY
        )
        .auctions
        .len(),
        0
    );
    let role = fixture.state.sessions[&1].role.as_ref().unwrap().clone();
    let response = fixture
        .state
        .guild_challenge_auction_bid(
            1,
            &role,
            &ro3_proto::romsg::BiddingAuctionReq {
                auction_id: lot.id,
                price: 600,
                op_type: ro3_proto::romsg::BiddingType::Manual as i32,
                guild_id: fixture.guild_id,
                ..Default::default()
            },
        )
        .await;
    assert_eq!(response.result, 2100);
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn auction_cancel_and_history_follow_upstream_authority_rules() {
    let mut fixture = fixture().await;
    let lot = publish_test_auction(&mut fixture).await;
    let leader = fixture.state.sessions[&1].role.as_ref().unwrap().clone();
    let outsider_row = fixture
        .state
        .roles
        .create(ro3_db::NewRole {
            account: "history-outsider",
            area: 1,
            name: "HistoryOutsider",
            sex: 1,
            career: NOVICE_CAREER,
            hair: 0,
            spawn: ro3_db::Spawn::default(),
        })
        .await
        .unwrap();
    let mut outsider = leader.clone();
    outsider.row = outsider_row;
    outsider.row.guild_id = 0;
    let open = ro3_proto::romsg::BiddingAuctionReq {
        auction_id: lot.id,
        price: lot.fixed_price as i32,
        op_type: ro3_proto::romsg::BiddingType::Manual as i32,
        guild_id: fixture.guild_id,
        ..Default::default()
    };
    outsider.items.clear();
    outsider.currency = vec![(1, 10_000)];
    fixture
        .state
        .roles
        .save_bag(
            outsider.row.id,
            outsider.items.clone(),
            outsider.currency.clone(),
        )
        .await
        .unwrap();
    let denied = fixture
        .state
        .guild_challenge_auction_bid(1, &outsider, &open)
        .await;
    assert_eq!(denied.result, 2100);
    outputs(&mut fixture.leader_frames);
    fixture
        .state
        .guild_challenge_auction_request(
            2,
            guild_challenge_auction::CANCEL,
            &ro3_proto::romsg::CancelBiddingAuctionReq {
                auction_id: lot.id,
                guild_id: fixture.guild_id,
            }
            .encode_to_vec(),
        )
        .await;
    assert_eq!(
        response::<ro3_proto::romsg::CancelBiddingAuctionRes>(
            &outputs(&mut fixture.member_frames),
            guild_challenge_auction::CANCEL
        )
        .result,
        1204
    );
    let settled = ro3_db::GuildChallengeAuctionLot {
        state: 3,
        end: crate::now_secs() as i64 + 100,
        winner: leader.row.id,
        owner: leader.row.id,
        reserve: 600,
        price: 600,
        joined: vec![leader.row.id],
        ..lot.clone()
    };
    save_test_auction_lot(&fixture, &settled).await;
    outputs(&mut fixture.member_frames);
    fixture
        .state
        .guild_challenge_auction_request(
            2,
            guild_challenge_auction::CANCEL,
            &ro3_proto::romsg::CancelBiddingAuctionReq {
                auction_id: lot.id,
                guild_id: fixture.guild_id,
            }
            .encode_to_vec(),
        )
        .await;
    assert_eq!(
        response::<ro3_proto::romsg::CancelBiddingAuctionRes>(
            &outputs(&mut fixture.member_frames),
            guild_challenge_auction::CANCEL
        )
        .result,
        2117
    );
    let request = ro3_proto::romsg::QueryHistoryAuctionReq {
        auction_type: ro3_proto::romsg::AuctionType::Guild as i32,
        guild_id: fixture.guild_id,
        ..Default::default()
    };
    fixture
        .state
        .guild_challenge_auction_request(
            1,
            guild_challenge_auction::HISTORY,
            &request.encode_to_vec(),
        )
        .await;
    let history = response::<ro3_proto::romsg::QueryHistoryAuctionRes>(
        &outputs(&mut fixture.leader_frames),
        guild_challenge_auction::HISTORY,
    );
    assert_eq!(history.history_auctions.len(), 1);
    assert_eq!(history.history_auctions[0].auction_id, lot.id);
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn dungeon_auction_mail_uses_function_templates_and_run_identity() {
    let mut fixture = fixture().await;
    let mut lot = publish_test_auction(&mut fixture).await;
    lot.auction_type = ro3_proto::romsg::AuctionType::Dungeon as i32;
    lot.guild_id = 0;
    lot.run_id = 4321;
    lot.eligible = vec![
        fixture.leader_id(),
        fixture.state.sessions[&2].role.as_ref().unwrap().row.id,
    ];
    lot.start = crate::now_secs() as i64 - 1;
    lot.end = crate::now_secs() as i64 + 600;
    lot.state = 2;
    save_test_auction_lot(&fixture, &lot).await;
    let leader = fixture.state.sessions[&1].role.as_ref().unwrap().clone();
    let member = fixture.state.sessions[&2].role.as_ref().unwrap().clone();
    for role in [&leader, &member] {
        fixture
            .state
            .roles
            .save_bag(role.row.id, Vec::new(), vec![(1, 10_000)])
            .await
            .unwrap();
    }
    assert_eq!(
        fixture
            .state
            .guild_challenge_auction_bid(
                1,
                &leader,
                &ro3_proto::romsg::BiddingAuctionReq {
                    auction_id: lot.id,
                    price: 500,
                    op_type: ro3_proto::romsg::BiddingType::Manual as i32,
                    ..Default::default()
                },
            )
            .await
            .result,
        0
    );
    fixture.state.next_guild_challenge_auction_tick_ms = 0;
    fixture.state.tick_guild_challenge_auctions().await.unwrap();
    let saved = fixture
        .state
        .roles
        .guild_challenge_auction_lot(lot.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved.state, 2, "tick unexpectedly settled lot: {saved:?}");
    fixture
        .state
        .guild_challenge_auction_bid(
            2,
            &member,
            &ro3_proto::romsg::BiddingAuctionReq {
                auction_id: lot.id,
                price: 600,
                op_type: ro3_proto::romsg::BiddingType::Manual as i32,
                ..Default::default()
            },
        )
        .await;
    let outbid_response = fixture
        .state
        .guild_challenge_auction_bid(
            2,
            &member,
            &ro3_proto::romsg::BiddingAuctionReq {
                auction_id: lot.id,
                price: 600,
                op_type: ro3_proto::romsg::BiddingType::Manual as i32,
                ..Default::default()
            },
        )
        .await;
    assert_eq!(outbid_response.result, 0, "{outbid_response:?}");
    let pending = fixture
        .state
        .roles
        .guild_challenge_auction_pending_mail()
        .await
        .unwrap();
    assert!(pending.is_empty(), "pending mail: {pending:?}");
    let mailbox = ro3_db::social::MailboxStore::new(fixture.state.roles.db().clone());
    let bytes = mailbox
        .load(fixture.leader_id())
        .await
        .unwrap()
        .expect("leader mailbox");
    let stored: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let outbid = stored["Letters"]
        .as_array()
        .unwrap()
        .iter()
        .find(|letter| letter["TemplateId"] == 1055)
        .unwrap();
    assert_eq!(outbid["ContentParams"], serde_json::json!([401, 1200000]));
    let response = fixture
        .state
        .guild_challenge_auction_bid(
            2,
            &member,
            &ro3_proto::romsg::BiddingAuctionReq {
                auction_id: lot.id,
                price: lot.fixed_price as i32,
                op_type: ro3_proto::romsg::BiddingType::Fixed as i32,
                ..Default::default()
            },
        )
        .await;
    assert_eq!(response.result, 0);
    assert_eq!(
        response
            .bidding_auction_item
            .unwrap()
            .dungeon_auction_data
            .unwrap()
            .qu_unique_id,
        4321
    );
    let bytes = mailbox.load(member.row.id).await.unwrap().unwrap();
    let stored: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let award = stored["Letters"]
        .as_array()
        .unwrap()
        .iter()
        .find(|letter| letter["TemplateId"] == 1053)
        .unwrap();
    assert_eq!(award["ContentParams"], serde_json::json!([401, 1200000]));
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn dungeon_auction_quit_is_final_and_all_pass_settles_to_an_eligible_role() {
    let mut fixture = fixture().await;
    let mut lot = publish_test_auction(&mut fixture).await;
    let leader = fixture.state.sessions[&1].role.as_ref().unwrap().clone();
    let member = fixture.state.sessions[&2].role.as_ref().unwrap().clone();
    for role in [&leader, &member] {
        fixture
            .state
            .roles
            .save_bag(role.row.id, Vec::new(), vec![(1, 10_000)])
            .await
            .unwrap();
    }
    lot.auction_type = ro3_proto::romsg::AuctionType::Dungeon as i32;
    lot.guild_id = 0;
    lot.eligible = vec![leader.row.id, member.row.id, 990001];
    lot.run_id = 901;
    lot.start = crate::now_secs() as i64 - 1;
    lot.end = crate::now_secs() as i64 + 600;
    lot.state = 1;
    let updated = lot.clone();
    fixture
        .state
        .roles
        .db()
        .write(move |conn| {
            conn.execute(
                "UPDATE guild_challenge_auction_lot SET state = 1, start = ?2, end = ?3, payload = ?4 WHERE id = ?1",
                rusqlite::params![lot.id, lot.start, lot.end, serde_json::to_vec(&updated).unwrap()],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    for session_id in [1, 2] {
        fixture
            .state
            .sessions
            .get_mut(&session_id)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .instance_id = lot.run_id;
    }
    for session_id in [1, 2] {
        outputs(if session_id == 1 {
            &mut fixture.leader_frames
        } else {
            &mut fixture.member_frames
        });
        fixture
            .state
            .guild_challenge_auction_request(
                session_id,
                guild_challenge_auction::QUIT,
                &ro3_proto::romsg::QuitAuctionReq {
                    auction_id: lot.id,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await;
        let frames = outputs(if session_id == 1 {
            &mut fixture.leader_frames
        } else {
            &mut fixture.member_frames
        });
        assert_eq!(
            response::<ro3_proto::romsg::QuitAuctionRes>(&frames, guild_challenge_auction::QUIT)
                .result,
            0
        );
        let changed = response::<ro3_proto::romsg::DungeonAuctionItemChangeNotify>(
            &frames,
            guild_challenge_auction::DUNGEON_CHANGED,
        );
        assert_eq!(changed.auction_id, lot.id);
        assert_eq!(changed.pre_bidding, session_id == 1);
    }
    let saved = fixture
        .state
        .roles
        .guild_challenge_auction_lots(fixture.guild_id)
        .await
        .unwrap()
        .remove(0);
    assert_eq!(saved.give_up.len(), 2);
    assert!(saved.end <= crate::now_secs() as i64);
    fixture.state.next_guild_challenge_auction_tick_ms = 0;
    fixture.state.tick_guild_challenge_auctions().await.unwrap();
    let settled = fixture
        .state
        .roles
        .guild_challenge_auction_lots(fixture.guild_id)
        .await
        .unwrap()
        .remove(0);
    assert_eq!(settled.state, 3);
    assert!(settled.random_award);
    assert!(settled.eligible.contains(&settled.winner));
    assert!(fixture
        .state
        .roles
        .guild_challenge_auction_dividends(leader.row.id)
        .await
        .unwrap()
        .is_empty());
    assert!(fixture
        .state
        .roles
        .guild_challenge_auction_dividends(member.row.id)
        .await
        .unwrap()
        .is_empty());
    let frames = outputs(&mut fixture.leader_frames);
    assert!(frames
        .iter()
        .any(|(id, _)| *id == guild_challenge_auction::DUNGEON_DONE));
    let _ = fixture.cleanup;
}

fn currency(role: &crate::RoleInWorld, entry: i32) -> i64 {
    role.currency
        .iter()
        .find(|(known, _)| *known == entry)
        .map_or(0, |(_, amount)| *amount)
}

#[tokio::test]
async fn manager_starts_shared_encounter_and_clear_advances_guild_state() {
    let mut fixture = fixture().await;
    fixture.state.guild_challenge_login(1).await.unwrap();
    outputs(&mut fixture.leader_frames);
    fixture
        .state
        .guild_challenge_open(
            1,
            &GuildDungeonChallengeOpenReq {
                difficulty: 1,
                stage: 1,
            }
            .encode_to_vec(),
        )
        .await
        .unwrap();
    outputs(&mut fixture.leader_frames);
    outputs(&mut fixture.member_frames);

    fixture
        .state
        .enter_dungeon(
            1,
            &EnterDungeonReq {
                scene_entry: 3011120,
                ..Default::default()
            }
            .encode_to_vec(),
        )
        .await
        .unwrap();
    assert_eq!(
        response::<EnterDungeonRsp>(&outputs(&mut fixture.leader_frames), msg_id::DUNGEON_ENTER)
            .result,
        ERROR_PARAMETER
    );

    for session_id in [1, 2] {
        fixture
            .state
            .enter_dungeon(
                session_id,
                &EnterDungeonReq {
                    scene_entry: 3011130,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        let frames = if session_id == 1 {
            outputs(&mut fixture.leader_frames)
        } else {
            outputs(&mut fixture.member_frames)
        };
        assert_eq!(
            response::<EnterDungeonRsp>(&frames, msg_id::DUNGEON_ENTER).result,
            0
        );
        let run_id = fixture.state.guild_challenge_run_id(session_id).unwrap();
        fixture
            .state
            .sessions
            .get_mut(&session_id)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .scene_loading = false;
        fixture.state.on_guild_challenge_scene_loaded(session_id);
        assert!(fixture.state.guild_challenge.runs[&run_id]
            .loaded
            .contains(&session_id));
    }
    let run_id = fixture.state.guild_challenge_run_id(1).unwrap();
    assert_eq!(fixture.state.guild_challenge_run_id(2), Some(run_id));
    assert_eq!(fixture.state.guild_challenge.runs[&run_id].members.len(), 2);
    outputs(&mut fixture.leader_frames);
    outputs(&mut fixture.member_frames);

    let start = ClientDungeonEvent {
        str_cmd: "DungeonStart".into(),
        ..Default::default()
    }
    .encode_to_vec();
    fixture
        .state
        .guild_challenge_client_event(2, &start)
        .await
        .unwrap();
    let _: NullArg = response::<NullArg>(
        &outputs(&mut fixture.member_frames),
        msg_id::DUNGEON_CLIENT_EVENT,
    );
    assert!(fixture.state.guild_challenge.runs[&run_id]
        .started_ms
        .is_none());
    assert!(fixture.state.monsters.is_empty());

    fixture
        .state
        .guild_challenge_client_event(1, &start)
        .await
        .unwrap();
    outputs(&mut fixture.leader_frames);
    assert!(fixture.state.guild_challenge.runs[&run_id]
        .started_ms
        .is_some());
    assert_eq!(fixture.state.monsters.len(), 1);
    let monster = fixture.state.monsters.values().next().unwrap().uid;
    fixture.state.monsters.get_mut(&monster).unwrap().life = crate::MonsterLife::Dead {
        remove_at_ms: crate::now_ms() + 1_000,
    };
    fixture.state.queue_guild_challenge_kill(run_id);
    fixture.state.tick_guild_challenge_runs().await.unwrap();

    let leader_settlement = outputs(&mut fixture.leader_frames);
    let leader_result = response::<DungeonResNotify>(&leader_settlement, msg_id::DUNGEON_RESULT);
    let member_result =
        response::<DungeonResNotify>(&outputs(&mut fixture.member_frames), msg_id::DUNGEON_RESULT);
    assert_eq!(
        leader_result.res,
        ro3_proto::romsg::DungeonRes::Success as i32
    );
    assert_eq!(
        member_result.res,
        ro3_proto::romsg::DungeonRes::Success as i32
    );
    assert!(fixture.state.guild_challenge.runs[&run_id].settled);
    assert_eq!(
        response::<DungeonBaseInfoNotify>(&leader_settlement, msg_id::DUNGEON_BASE_INFO).stage,
        2
    );
    assert!(
        response::<GuildDungeonChallengeSync>(&leader_settlement, guild_challenge::SYNC)
            .dungeon_ntf
            .is_none()
    );
    let state = fixture
        .state
        .ensure_guild_challenge_state(fixture.guild_id)
        .await
        .unwrap();
    assert_eq!(state.progress.get(&1), Some(&1));
    assert!(state.complete);
    assert_eq!(state.passed_difficulty, 1);
    assert!(state.best_time_ms.get(&1).is_some());
    for session_id in [1, 2] {
        let role = fixture
            .state
            .sessions
            .get(&session_id)
            .unwrap()
            .role
            .as_ref()
            .unwrap();
        assert_eq!(role.instance_id, run_id);
        assert_eq!(role.scene, 3011130);
    }
    let leave = ro3_proto::romsg::LeaveDungeonReq::default().encode_to_vec();
    for session_id in [1, 2] {
        fixture
            .state
            .leave_dungeon(session_id, &leave)
            .await
            .unwrap();
        if session_id == 1 {
            outputs(&mut fixture.leader_frames);
        } else {
            outputs(&mut fixture.member_frames);
        }
    }
    assert!(!fixture.state.guild_challenge.runs.contains_key(&run_id));
    for session_id in [1, 2] {
        let role = fixture
            .state
            .sessions
            .get(&session_id)
            .unwrap()
            .role
            .as_ref()
            .unwrap();
        assert_eq!(role.instance_id, 0);
        assert_eq!(role.scene, 10111);
    }
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn disconnect_restores_public_scene_and_detaches_participation() {
    let mut fixture = fixture().await;
    let run_id = enter_shared_preparation(&mut fixture, &[1, 2]).await;
    start_encounter(&mut fixture, run_id).await;

    fixture.state.guild_challenge_disconnect(1, run_id);
    assert_eq!(fixture.state.guild_challenge_run_id(1), None);
    assert_eq!(fixture.state.guild_challenge.runs[&run_id].members, vec![2]);
    let role = fixture.state.sessions[&1].role.as_ref().unwrap();
    assert_eq!(role.instance_id, 0);
    assert_eq!(role.scene, 10111);
    assert_eq!(role.checkpoint.scene, 10111);
    assert!(role.scene_loading);
    assert!(fixture.state.scenes[&10111].contains(&1));
    fixture.state.reconnect_resync(1);
    let resync = outputs(&mut fixture.leader_frames);
    assert_eq!(
        response::<SwitchSceneLineResp>(&resync, msg_id::SWITCH_SCENE_LINE).scene_id,
        10111
    );

    fixture.state.queue_guild_challenge_kill(run_id);
    fixture.state.tick_guild_challenge_runs().await.unwrap();
    let result =
        response::<DungeonResNotify>(&outputs(&mut fixture.member_frames), msg_id::DUNGEON_RESULT);
    assert_eq!(result.res, DungeonRes::Success as i32);
    assert!(outputs(&mut fixture.leader_frames)
        .iter()
        .all(|(id, _)| *id != msg_id::DUNGEON_RESULT));
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn former_member_does_not_block_manager_start() {
    let mut fixture = fixture().await;
    let run_id = enter_shared_preparation(&mut fixture, &[1, 2]).await;
    fixture
        .state
        .sessions
        .get_mut(&2)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .row
        .guild_id = 0;

    start_encounter(&mut fixture, run_id).await;
    assert_eq!(fixture.state.guild_challenge.runs[&run_id].members.len(), 2);
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn clear_grants_personal_currency_and_participation_atomically() {
    let mut fixture = fixture().await;
    accept_participation(&mut fixture, &[1, 2]).await;
    let before = [1, 2].map(|session_id| {
        let role = fixture.state.sessions[&session_id].role.as_ref().unwrap();
        (currency(role, 1), currency(role, 102))
    });
    let run_id = enter_shared_preparation(&mut fixture, &[1, 2]).await;
    start_encounter(&mut fixture, run_id).await;
    fixture.state.queue_guild_challenge_kill(run_id);
    fixture.state.tick_guild_challenge_runs().await.unwrap();
    assert!(fixture.state.guild_challenge.runs[&run_id].settled);
    let cycle = fixture.state.guild_challenge.states[&fixture.guild_id]
        .state
        .cycle;
    let claim = format!("1:{cycle}:1");
    for (index, session_id) in [1, 2].into_iter().enumerate() {
        let role = fixture.state.sessions[&session_id].role.as_ref().unwrap();
        assert_eq!(currency(role, 1), before[index].0 + 5_000);
        assert_eq!(currency(role, 102), before[index].1 + 1_500);
        let task = fixture.state.task_entry(session_id).unwrap().0;
        assert_eq!(task.infos[&706070].complete_num, vec![1]);
        let raw = fixture
            .state
            .roles
            .load_guild_challenge_personal(role.row.id)
            .await
            .unwrap()
            .unwrap();
        let personal = guild_challenge::PersonalState::decode(&raw).unwrap();
        assert_eq!(personal.granted.get(&claim), Some(&1));
    }
    let attempt_id = format!(
        "{}:1:{}:1:1:{}:{:x}",
        fixture.guild_id, cycle, run_id, fixture.state.guild_challenge.runs[&run_id].nonce
    );
    let attempt = fixture
        .state
        .roles
        .load_guild_challenge_attempt(attempt_id)
        .await
        .unwrap()
        .unwrap();
    assert!(attempt.won);
    assert_eq!(attempt.personal.len(), 2);
    let journal = fixture
        .state
        .roles
        .guild_challenge_attempts(fixture.guild_id)
        .await
        .unwrap();
    assert_eq!(journal.len(), 1);
    assert!(journal[0].stage_time_ms > 0);
    assert!(journal[0].pass_time_ms >= journal[0].stage_time_ms);
    fixture.state.guild_challenge_login(1).await.unwrap();
    let sync: GuildDungeonChallengeSync =
        response(&outputs(&mut fixture.leader_frames), guild_challenge::SYNC);
    assert!(sync.data_info.unwrap().difficulty_info[&1].stage_reward[&1]);
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn personal_stage_reward_is_claimed_once_across_attempts() {
    let mut fixture = fixture().await;
    accept_participation(&mut fixture, &[1]).await;
    let before = {
        let role = fixture.state.sessions[&1].role.as_ref().unwrap();
        (currency(role, 1), currency(role, 102))
    };
    let run_id = enter_shared_preparation(&mut fixture, &[1]).await;
    let cycle = fixture.state.guild_challenge.states[&fixture.guild_id]
        .state
        .cycle;
    let claim = format!("1:{cycle}:1");
    let role_id = fixture.leader_id();
    let personal = format!(r#"{{"Granted":{{"{}":1}}}}"#, claim).into_bytes();
    fixture
        .state
        .roles
        .db()
        .write(move |conn| {
            conn.execute(
                "INSERT INTO role_guild_challenge(role_id, payload) VALUES(?1, ?2)",
                rusqlite::params![role_id, personal],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    start_encounter(&mut fixture, run_id).await;
    fixture.state.queue_guild_challenge_kill(run_id);
    fixture.state.tick_guild_challenge_runs().await.unwrap();
    let role = fixture.state.sessions[&1].role.as_ref().unwrap();
    assert_eq!((currency(role, 1), currency(role, 102)), before);
    assert_eq!(
        fixture.state.task_entry(1).unwrap().0.infos[&706070].complete_num,
        vec![1]
    );
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn failed_attempt_credits_participation_without_personal_currency() {
    let mut fixture = fixture().await;
    accept_participation(&mut fixture, &[1]).await;
    let before = {
        let role = fixture.state.sessions[&1].role.as_ref().unwrap();
        (currency(role, 1), currency(role, 102))
    };
    let run_id = enter_shared_preparation(&mut fixture, &[1]).await;
    start_encounter(&mut fixture, run_id).await;
    let give_up = ClientDungeonEvent {
        str_cmd: "DungeonGiveUp".into(),
        ..Default::default()
    }
    .encode_to_vec();
    fixture
        .state
        .guild_challenge_client_event(1, &give_up)
        .await
        .unwrap();
    fixture.state.tick_guild_challenge_runs().await.unwrap();
    let role = fixture.state.sessions[&1].role.as_ref().unwrap();
    assert_eq!((currency(role, 1), currency(role, 102)), before);
    let task = fixture.state.task_entry(1).unwrap().0;
    assert_eq!(task.infos[&706070].complete_num, vec![1]);
    assert!(fixture
        .state
        .roles
        .load_guild_challenge_personal(role.row.id)
        .await
        .unwrap()
        .is_none());
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn invalid_reward_data_settles_failure_and_still_credits_participation() {
    let mut fixture = fixture().await;
    accept_participation(&mut fixture, &[1]).await;
    let run_id = enter_shared_preparation(&mut fixture, &[1]).await;
    start_encounter(&mut fixture, run_id).await;
    let root = fixture.cleanup.0.clone();
    std::fs::remove_file(root.join("data/config/GuildChallengeRewardConfig.json")).unwrap();
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        root.join("data"),
    ))));
    fixture.state.task_index = ro3_data::tasks::TaskIndex::new(fixture.state.world_data.data());

    fixture.state.queue_guild_challenge_kill(run_id);
    fixture.state.tick_guild_challenge_runs().await.unwrap();
    assert!(fixture.state.guild_challenge.runs[&run_id].settled);
    assert!(fixture.state.guild_challenge.pending_settlements.is_empty());
    assert_eq!(
        fixture.state.task_entry(1).unwrap().0.infos[&706070].complete_num,
        vec![1]
    );
    let result =
        response::<DungeonResNotify>(&outputs(&mut fixture.leader_frames), msg_id::DUNGEON_RESULT);
    assert_eq!(result.res, DungeonRes::Fail as i32);
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn preparation_survives_departure_while_another_member_is_loading() {
    let mut fixture = fixture().await;
    let run_id = enter_shared_preparation(&mut fixture, &[1, 2]).await;
    fixture
        .state
        .guild_challenge
        .runs
        .get_mut(&run_id)
        .unwrap()
        .loaded
        .remove(&2);
    fixture
        .state
        .sessions
        .get_mut(&2)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .scene_loading = true;

    fixture.state.guild_challenge_leave(1, run_id);
    assert!(!fixture.state.guild_challenge.runs[&run_id].settled);
    assert!(fixture.state.guild_challenge.pending_settlements.is_empty());
    assert_eq!(fixture.state.guild_challenge.runs[&run_id].members, vec![2]);
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn last_current_member_leaving_a_former_occupant_fails_the_run() {
    let mut fixture = fixture().await;
    let run_id = enter_shared_preparation(&mut fixture, &[1, 2]).await;
    start_encounter(&mut fixture, run_id).await;
    fixture
        .state
        .sessions
        .get_mut(&2)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .row
        .guild_id = 0;

    fixture.state.guild_challenge_leave(1, run_id);
    fixture.state.tick_guild_challenge_runs().await.unwrap();
    assert!(fixture.state.guild_challenge.runs[&run_id].settled);
    assert!(fixture.state.guild_challenge.pending_settlements.is_empty());
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn former_member_cannot_clear_for_their_previous_guild() {
    let mut fixture = fixture().await;
    let run_id = enter_shared_preparation(&mut fixture, &[1]).await;
    start_encounter(&mut fixture, run_id).await;
    fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .row
        .guild_id = 0;

    fixture.state.queue_guild_challenge_kill(run_id);
    fixture.state.tick_guild_challenge_runs().await.unwrap();
    assert!(fixture.state.guild_challenge.runs[&run_id].settled);
    let frozen = fixture.state.guild_challenge.runs[&run_id]
        .result
        .as_deref()
        .unwrap();
    assert_eq!(
        DungeonResNotify::decode(frozen).unwrap().res,
        DungeonRes::Fail as i32
    );
    let result =
        response::<DungeonResNotify>(&outputs(&mut fixture.leader_frames), msg_id::DUNGEON_RESULT);
    assert_eq!(result.res, DungeonRes::Fail as i32);
    let state = fixture
        .state
        .ensure_guild_challenge_state(fixture.guild_id)
        .await
        .unwrap();
    assert!(state.progress.is_empty());
    assert!(!state.complete);
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn disbanded_guild_settles_failure_once_without_retrying() {
    let mut fixture = fixture().await;
    let run_id = enter_shared_preparation(&mut fixture, &[1, 2]).await;
    start_encounter(&mut fixture, run_id).await;
    fixture
        .state
        .guild_challenge
        .next_call
        .insert(fixture.guild_id, crate::now_secs() as i64 + 10);
    fixture
        .state
        .guild_store
        .disband(fixture.guild_id, fixture.leader_id())
        .await
        .unwrap();
    fixture.state.send_guild_sync(1).await;
    fixture.state.send_guild_sync(2).await;
    assert_eq!(
        fixture.state.sessions[&1]
            .role
            .as_ref()
            .unwrap()
            .row
            .guild_id,
        0
    );
    assert_eq!(
        fixture.state.sessions[&2]
            .role
            .as_ref()
            .unwrap()
            .row
            .guild_id,
        0
    );
    assert!(fixture
        .state
        .guild_store
        .get(fixture.guild_id)
        .await
        .unwrap()
        .is_none());

    fixture.state.queue_guild_challenge_kill(run_id);
    fixture.state.tick_guild_challenge_runs().await.unwrap();
    assert!(fixture.state.guild_challenge.runs[&run_id].settled);
    assert!(fixture.state.guild_challenge.pending_settlements.is_empty());
    assert!(!fixture
        .state
        .guild_challenge
        .next_call
        .contains_key(&fixture.guild_id));
    for frames in [&mut fixture.leader_frames, &mut fixture.member_frames] {
        let result = response::<DungeonResNotify>(&outputs(frames), msg_id::DUNGEON_RESULT);
        assert_eq!(result.res, DungeonRes::Fail as i32);
    }
    fixture.state.tick_guild_challenge_runs().await.unwrap();
    assert!(fixture.state.guild_challenge.pending_settlements.is_empty());
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn return_point_failure_does_not_leave_an_empty_run() {
    let mut fixture = fixture().await;
    let role_id = fixture.leader_id();
    let raw = fixture
        .state
        .roles
        .load_dungeon_state(role_id)
        .await
        .unwrap();
    fixture
        .state
        .roles
        .save_dungeon_states(vec![(role_id, raw, b"corrupt".to_vec())])
        .await
        .unwrap();
    fixture.state.guild_challenge_login(1).await.unwrap();
    outputs(&mut fixture.leader_frames);
    fixture
        .state
        .guild_challenge_open(
            1,
            &GuildDungeonChallengeOpenReq {
                difficulty: 1,
                stage: 1,
            }
            .encode_to_vec(),
        )
        .await
        .unwrap();
    outputs(&mut fixture.leader_frames);

    fixture
        .state
        .enter_dungeon(
            1,
            &EnterDungeonReq {
                scene_entry: 3011130,
                ..Default::default()
            }
            .encode_to_vec(),
        )
        .await
        .unwrap();
    assert_eq!(
        response::<EnterDungeonRsp>(&outputs(&mut fixture.leader_frames), msg_id::DUNGEON_ENTER)
            .result,
        ERROR_PARAMETER
    );
    assert!(fixture.state.guild_challenge.runs.is_empty());
    assert_eq!(
        fixture.state.active_guild_challenge_run(fixture.guild_id),
        None
    );
    fixture
        .state
        .roles
        .save_dungeon_states(vec![(
            role_id,
            Some(b"corrupt".to_vec()),
            serde_json::to_vec(&crate::dungeons::DungeonState::default()).unwrap(),
        )])
        .await
        .unwrap();
    fixture
        .state
        .enter_dungeon(
            1,
            &EnterDungeonReq {
                scene_entry: 3011130,
                ..Default::default()
            }
            .encode_to_vec(),
        )
        .await
        .unwrap();
    assert_eq!(
        response::<EnterDungeonRsp>(&outputs(&mut fixture.leader_frames), msg_id::DUNGEON_ENTER)
            .result,
        0
    );
    assert_eq!(fixture.state.guild_challenge.runs.len(), 1);
    let _ = fixture.cleanup;
}

async fn whale_fixture() -> Fixture {
    let mut fixture = fixture().await;
    let root = fixture.cleanup.0.clone();
    let mut dungeons: serde_json::Value = serde_json::from_slice(
        &std::fs::read(root.join("data/config/DungeonConfig.json")).unwrap_or_default(),
    )
    .unwrap_or_else(|_| serde_json::json!({}));
    for (scene, editor, group) in [
        (3011108, "sc_pm_monsterwhale_02_dg02_sceneeditor", 3011108),
        (3011112, "sc_pm_monsterwhale_02_c_sceneeditor", 3011108),
        (3011111, "sc_pm_monsterwhale_02_b_sceneeditor", 3011108),
    ] {
        dungeons[scene.to_string()] = serde_json::json!({
            "_iID":scene,"_iGamePlayType":19,"_iGamePlayGroup":group,
            "_iBornGroup":0,"_iLimitTime":36000000,"_kResSceneEditorName":editor
        });
    }
    std::fs::write(
        root.join("data/config/DungeonConfig.json"),
        serde_json::to_vec(&dungeons).unwrap(),
    )
    .unwrap();
    for (name, rows) in [
        (
            "BuffConfig.json",
            serde_json::json!({
                "6003001":{"_iID":6003001,"_iBuffID":60030,"_iTime":600000,"_iSceneClear":1},
                "6000001":{"_iID":6000001,"_iBuffID":60000,"_iTime":600000,"_iSceneClear":1},
                "6000501":{"_iID":6000501,"_iBuffID":60005,"_iTime":1000,"_iSceneClear":1},
                "6101301":{"_iID":6101301,"_iBuffID":61013,"_iTime":600000,"_iSceneClear":1},
                "6101501":{"_iID":6101501,"_iBuffID":61015,"_iTime":600000,"_iSceneClear":1}
            }),
        ),
        (
            "SkillConfig.json",
            serde_json::json!({
                "4122201":{"_iID":4122201,"_iBasicType":1,"_iIsNormalAtk":0,"_iSkillID":41222,
                           "_iMode":0,"_iDmgType":1,"_iRangeType":2,"_iRelease":2,"_kDamageParam1":[200000]},
                "4122202":{"_iID":4122202,"_iBasicType":1,"_iIsNormalAtk":0,"_iSkillID":41222,
                           "_iMode":1,"_iDmgType":1,"_iRangeType":2,"_iRelease":2,"_kDamageParam1":[200000]},
                "6109101":{"_iID":6109101,"_iBasicType":1,"_iIsNormalAtk":0,"_iCD":0,"_iActionTime":500},
                "6109201":{"_iID":6109201,"_iBasicType":1,"_iIsNormalAtk":0,"_iCD":0,"_iActionTime":500},
                "6109301":{"_iID":6109301,"_iBasicType":1,"_iIsNormalAtk":0,"_iCD":0,"_iActionTime":16,
                           "_iDmgType":1,"_iRangeType":2,"_iDistanceMax":99000,"_kDamageParam1":[80000]},
                "6090101":{"_iID":6090101,"_iCD":10000,"_iActionTime":2266,"_iDistanceMax":2000,
                           "_iDmgType":1,"_kDamageParam1":[200000]},
                "6104500":{"_iID":6104500,"_iCD":35000},
                "6106400":{"_iID":6106400,"_iCD":35000},
                "6103400":{"_iID":6103400,"_iCD":45000,
                           "_kLogicData":[6090010,6100028,6100029,6100030]},
                "6105500":{"_iID":6105500,"_iCD":45000,
                           "_kLogicData":[6090025,6100031,6100032,6100033]},
                "6106200":{"_iID":6106200,"_iCD":5000,"_iActionTime":1000,"_iDmgType":1,
                           "_iDistanceMax":99900,"_kDamageParam1":[230000]},
                "6106300":{"_iID":6106300,"_iCD":5000,"_iActionTime":1000,"_iDmgType":1,
                           "_iDistanceMax":99900,"_kDamageParam1":[230000]},
                "6100700":{"_iID":6100700,"_iCD":45000,"_iActionTime":5000,"_iDmgType":1,
                           "_iDistanceMax":10000,"_kDamageParam1":[40000]},
                "6103300":{"_iID":6103300,"_iCD":45000,"_iActionTime":5001,"_iDmgType":1,
                           "_iDistanceMax":10000,"_kDamageParam1":[40000,120000]}
            }),
        ),
        (
            "TransformConfig.json",
            serde_json::json!({"12":{"_iID":12,"_kTransformBaseSkill":[[1,4122201]]}}),
        ),
        (
            "NPCInteractConfig.json",
            serde_json::json!({
                "6000014":{"_iInterID":6000014,"_iStatusID":14},
                "6000015":{"_iInterID":6000015,"_iStatusID":15},
                "6000016":{"_iInterID":6000016,"_iStatusID":16},
                "6000017":{"_iInterID":6000017,"_iStatusID":0}
            }),
        ),
        (
            "GameplayStatusConfig.json",
            serde_json::json!({
                "14":{"_iID":14,"_iStatusType":10},
                "15":{"_iID":15,"_iStatusType":10},
                "16":{"_iID":16,"_iStatusType":10}
            }),
        ),
        (
            "NPCConfig.json",
            serde_json::json!({
                "6100000":{"_iID":6100000,"_iNPCType":1,"_iNPCSubType":3,"_iLevel":5,"_iAttribute":9001,
                           "_iAI":20000001,"_iCamp":3,"_iNoSelected":0,"_iElement":3,"_iRace":1,
                           "_iSize":1,"_iDrop":900,"_iAISpecial":"kunBenSecStat"},
                "6100011":{"_iID":6100011,"_iNPCType":2,"_iInteractID":[6000014]},
                "6100012":{"_iID":6100012,"_iNPCType":2,"_iInteractID":[6000015]},
                "6100013":{"_iID":6100013,"_iNPCType":2,"_iInteractID":[6000016]},
                "6100016":{"_iID":6100016,"_iNPCType":1,"_iInteractID":[6000017],
                           "_iLevel":1,"_iAttribute":9001,"_iCamp":1,"_iNoSelected":1},
                "6090001":{"_iID":6090001,"_iNPCType":1,"_iLevel":5,"_iAttribute":9001,
                           "_iAI":20000001,"_iCamp":3,"_iNoSelected":0,"_kSkills":[6090101]},
                "6090006":{"_iID":6090006,"_iNPCType":1,"_iLevel":5,"_iAttribute":9001,
                           "_iAI":20000001,"_iCamp":3,"_iNoSelected":0,"_kSkills":[6090101]},
                "6090002":{"_iID":6090002,"_iNPCType":1,"_iLevel":5,"_iAttribute":9001,
                           "_iAI":20000001,"_iCamp":3,"_iNoSelected":0},
                "6090003":{"_iID":6090003,"_iNPCType":1,"_iLevel":5,"_iAttribute":9001,
                           "_iAI":20000001,"_iCamp":3,"_iNoSelected":0},
                "6100034":{"_iID":6100034,"_iNPCType":1,"_iLevel":5,"_iAttribute":9001,
                           "_iAI":20000001,"_iCamp":3,"_iNoSelected":1,"_kSkills":[6106200]},
                "6100035":{"_iID":6100035,"_iNPCType":1,"_iLevel":5,"_iAttribute":9001,
                           "_iAI":20000001,"_iCamp":3,"_iNoSelected":1,"_kSkills":[6106300]},
                "6090010":{"_iID":6090010,"_iNPCType":1,"_iLevel":5,"_iAttribute":9001,
                           "_iAI":20000001,"_iCamp":3,"_iNoSelected":0},
                "6100028":{"_iID":6100028,"_iNPCType":1,"_iLevel":5,"_iAttribute":9001,
                           "_iAI":20000001,"_iCamp":3,"_iNoSelected":0},
                "6100029":{"_iID":6100029,"_iNPCType":1,"_iLevel":5,"_iAttribute":9001,
                           "_iAI":20000001,"_iCamp":3,"_iNoSelected":0},
                "6100030":{"_iID":6100030,"_iNPCType":1,"_iLevel":5,"_iAttribute":9001,
                           "_iAI":20000001,"_iCamp":3,"_iNoSelected":0},
                "6100008":{"_iID":6100008,"_iNPCType":10,"_iLevel":5,"_iCamp":2,
                           "_iName":[1],"_iModelRatio":1},
                "6100018":{"_iID":6100018,"_iNPCType":10,"_iLevel":5,"_iCamp":2,
                           "_iName":[1],"_iModelRatio":1},
                "6100019":{"_iID":6100019,"_iNPCType":10,"_iLevel":5,"_iCamp":2,
                           "_iName":[1],"_iModelRatio":1},
                "6100020":{"_iID":6100020,"_iNPCType":10,"_iLevel":5,"_iCamp":2,
                           "_iName":[1],"_iModelRatio":1}
            }),
        ),
    ] {
        let path = root.join("data/config").join(name);
        let mut value: serde_json::Value = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_else(|| serde_json::json!({}));
        for (key, row) in rows.as_object().unwrap() {
            value[key] = row.clone();
        }
        std::fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
    }
    let mut maps: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("data/config/MapConfig.json")).unwrap())
            .unwrap();
    let respawns = serde_json::json!({
        "7000001":{"_iId":7000001,"_iLevel":3,"_iMapid":3011108,
                   "_iNpcid":6100000,"_iRespawnpointid":20},
        "7000002":{"_iId":7000002,"_iLevel":-1,"_iMapid":3011112,
                   "_iNpcid":6100000,"_iRespawnpointid":20},
        "7000003":{"_iId":7000003,"_iLevel":-1,"_iMapid":3011111,
                   "_iNpcid":6100000,"_iRespawnpointid":20},
        "7000004":{"_iId":7000004,"_iLevel":-1,"_iMapid":3011102,
                   "_iNpcid":6100011,"_iRespawnpointid":56},
        "7000005":{"_iId":7000005,"_iLevel":-1,"_iMapid":3011102,
                   "_iNpcid":6100012,"_iRespawnpointid":59},
        "7000006":{"_iId":7000006,"_iLevel":-1,"_iMapid":3011108,
                   "_iNpcid":6090001,"_iRespawnpointid":28},
        "7000007":{"_iId":7000007,"_iLevel":-1,"_iMapid":3011108,
                   "_iNpcid":6090006,"_iRespawnpointid":29},
        "7000008":{"_iId":7000008,"_iLevel":-1,"_iMapid":3011108,
                   "_iNpcid":6100034,"_iRespawnpointid":135},
        "7000009":{"_iId":7000009,"_iLevel":-1,"_iMapid":3011108,
                   "_iNpcid":6090002,"_iRespawnpointid":99},
        "7000010":{"_iId":7000010,"_iLevel":-1,"_iMapid":3011108,
                   "_iNpcid":6090003,"_iRespawnpointid":122}
    });
    for (scene, editor, regions) in [
        (
            3011108,
            "sc_pm_monsterwhale_02_dg02_sceneeditor",
            serde_json::json!({
                "54":{"center":{"x":150.0,"y":0.0,"z":100.0},"width":10.0,"length":5.0,"shapeType":1}
            }),
        ),
        (
            3011112,
            "sc_pm_monsterwhale_02_c_sceneeditor",
            serde_json::json!({
                "28":{"center":{"x":500.0,"y":0.0,"z":500.0},"width":10.0,"length":10.0,"shapeType":1}
            }),
        ),
        (
            3011111,
            "sc_pm_monsterwhale_02_b_sceneeditor",
            serde_json::json!({
                "19":{"center":{"x":500.0,"y":0.0,"z":500.0},"width":10.0,"length":10.0,"shapeType":1}
            }),
        ),
    ] {
        maps[scene.to_string()] = serde_json::json!({
            "_iID":scene,"_kName":[1],"_kResSceneEditorName":editor,"_iMapResourceID":501
        });
        let mut points = serde_json::json!({
            "20":{"position":{"x":110.0,"y":0.0,"z":100.0},"direction":0.0,"monsterType":0}
        });
        if scene == 3011108 {
            for (id, x) in [(56, 120.0), (57, 130.0), (59, 140.0), (39, 150.0)] {
                points[id.to_string()] = serde_json::json!({
                    "position":{"x":x,"y":0.0,"z":100.0},"direction":0.0,"monsterType":0
                });
            }
            for id in 72..=76 {
                points[id.to_string()] = serde_json::json!({
                    "position":{"x":160.0,"y":0.0,"z":100.0},"direction":0.0,"monsterType":0
                });
            }
            for (id, x) in [
                (28, 155.0),
                (29, 156.0),
                (99, 250.0),
                (122, 260.0),
                (135, 300.0),
            ] {
                points[id.to_string()] = serde_json::json!({
                    "position":{"x":x,"y":0.0,"z":100.0},"direction":0.0,"monsterType":0
                });
            }
        }
        let groups = if scene == 3011108 {
            serde_json::json!({
                "71":{"Id":71,"itemIdList":[72,73,74,75,76]},
                "98":{"Id":98,"itemIdList":[99]},
                "110":{"Id":110,"itemIdList":[122]}
            })
        } else {
            serde_json::json!({})
        };
        std::fs::write(
            root.join("data/sceneeditor").join(format!("{editor}.json")),
            serde_json::to_vec(&serde_json::json!({
                "m_kBornPoints":[{"isDefault":true,"position":{"x":100.0,"y":0.0,"z":100.0},"direction":0.0}],
                "m_kAllPoints":points,"m_kGroups":groups,
                "kNpcList":{},"m_kWorldMonsterSpawnPoints":{},"m_kWorldMonsterSpawnGroups":{},
                "m_kRegins":regions
            })).unwrap(),
        )
        .unwrap();
    }
    std::fs::write(
        root.join("data/config/MapConfig.json"),
        serde_json::to_vec(&maps).unwrap(),
    )
    .unwrap();
    std::fs::write(
        root.join("data/config/NpcLevelPointRespawnConfig.json"),
        serde_json::to_vec(&respawns).unwrap(),
    )
    .unwrap();
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        root.join("data"),
    ))));
    fixture
}

fn install_whale_rotation_skill(fixture: &mut Fixture) {
    let root = fixture.cleanup.0.clone();
    let path = root.join("data/config/SkillConfig.json");
    let mut rows: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    rows["6100001"] = serde_json::json!({
        "_iID":6100001,"_iCD":10000,"_iActionTime":5000,"_iScriptShow":900001,
        "_iDmgType":1,"_iRangeType":2,"_iRelease":2,"_iDistanceMax":1500,
        "_iTargetMax":1,"_kRange":[500],"_kDamageParam1":[200000],
        "_kScriptLogic":"S01_gve01_Stat2_rotation1"
    });
    std::fs::write(path, serde_json::to_vec(&rows).unwrap()).unwrap();
    std::fs::create_dir_all(root.join("data/skills")).unwrap();
    std::fs::write(
        root.join("data/skills/skill_900001.json"),
        serde_json::to_vec(&serde_json::json!({
            "900001":{"m_kAtkPoints":[0.7,1.4],"m_kState":{"Time":[0.0,0.0,5.0]},"m_fAtkRange":5.0}
        }))
        .unwrap(),
    )
    .unwrap();
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        root.join("data"),
    ))));
}

fn install_whale_shape_skills(fixture: &mut Fixture) {
    install_whale_rotation_skill(fixture);
    let root = fixture.cleanup.0.clone();
    let path = root.join("data/config/SkillConfig.json");
    let mut rows: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    for (skill, release, range_type, range, logic) in [
        (
            6100010,
            1,
            1,
            serde_json::json!([500]),
            "S01_gve01_Stat2_shape_target",
        ),
        (
            6100011,
            4,
            2,
            serde_json::json!([500, 90]),
            "S01_gve01_Stat2_shape_fan",
        ),
        (
            6100012,
            1,
            2,
            serde_json::json!([500]),
            "S01_gve01_Stat2_shape_circle",
        ),
        (
            6100013,
            3,
            2,
            serde_json::json!([500, 300]),
            "S01_gve01_Stat2_shape_rect",
        ),
    ] {
        rows[skill.to_string()] = serde_json::json!({
            "_iID":skill,"_iCD":10000,"_iActionTime":1000,"_iScriptShow":900001,
            "_iDmgType":1,"_iRangeType":range_type,"_iRelease":release,"_iDistanceMax":1500,
            "_iTargetMax":10,"_kRange":range,"_kDamageParam1":[200000],
            "_kScriptLogic":logic
        });
    }
    std::fs::write(path, serde_json::to_vec(&rows).unwrap()).unwrap();
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        root.join("data"),
    ))));
}

fn install_whale_summon_skill(fixture: &mut Fixture) {
    install_whale_rotation_skill(fixture);
    let root = fixture.cleanup.0.clone();
    let skill_path = root.join("data/config/SkillConfig.json");
    let mut skills: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&skill_path).unwrap()).unwrap();
    skills["6100040"] = serde_json::json!({
        "_iID":6100040,"_iCD":10000,"_iActionTime":1000,"_iScriptShow":900001,
        "_iDmgType":1,"_iRangeType":1,"_iRelease":1,"_iDistanceMax":1500,
        "_iTargetMax":1,"_kRange":[500],"_kDamageParam1":[],"_kLogicData":[6100041],
        "_kDescData":["","3"],"_kScriptLogic":"S01_gve01_Stat2_summon"
    });
    skills["6100042"] = serde_json::json!({
        "_iID":6100042,"_iCD":0,"_iActionTime":1000,"_iScriptShow":900001,
        "_iDmgType":1,"_iRangeType":2,"_iRelease":2,"_iTargetMax":10,
        "_kRange":[500],"_kDamageParam1":[10000],
        "_kBuff2":[[6100202,10000,5000]]
    });
    std::fs::write(skill_path, serde_json::to_vec(&skills).unwrap()).unwrap();
    let npc_path = root.join("data/config/NPCConfig.json");
    let mut npcs: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&npc_path).unwrap()).unwrap();
    npcs["6100041"] = serde_json::json!({
        "_iID":6100041,"_iNPCType":1,"_iLevel":5,"_iAttribute":9001,
        "_iAI":20000001,"_iCamp":3,"_iNoSelected":0,"_iElement":3,"_iRace":1,
        "_iSize":1,"_iDrop":900,"_kRespawnSkill":6100042,
        "_kBornEventBuff":[[5002801,5000,1,10000]]
    });
    std::fs::write(npc_path, serde_json::to_vec(&npcs).unwrap()).unwrap();
    let buff_path = root.join("data/config/BuffConfig.json");
    let mut buffs: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&buff_path).unwrap()).unwrap();
    buffs["6100202"] = serde_json::json!({
        "_iID":6100202,"_iBuffID":6100202,"_iType":2,"_iTime":5000
    });
    std::fs::write(buff_path, serde_json::to_vec(&buffs).unwrap()).unwrap();
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        root.join("data"),
    ))));
}

fn install_whale_ground_skill(fixture: &mut Fixture) {
    install_whale_rotation_skill(fixture);
    let root = fixture.cleanup.0.clone();
    let skill_path = root.join("data/config/SkillConfig.json");
    let mut skills: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&skill_path).unwrap()).unwrap();
    skills["6100050"] = serde_json::json!({
        "_iID":6100050,"_iCD":10000,"_iActionTime":5000,"_iScriptShow":900001,
        "_iDmgType":1,"_iRangeType":1,"_iRelease":1,"_iDistanceMax":1500,
        "_iTargetMax":1,"_kRange":[500],"_kDamageParam1":[10000],"_kLogicData":[6100051],
        "_kScriptLogic":"S01_gve01_Stat2_ground"
    });
    skills["6100052"] = serde_json::json!({
        "_iID":6100052,"_iCD":0,"_iActionTime":1000,"_iScriptShow":900001,
        "_iDmgType":1,"_iRangeType":2,"_iRelease":2,"_iTargetMax":10,
        "_kRange":[500],"_kDamageParam1":[10000],
        "_kBuff2":[[6100202,10000,5000]]
    });
    std::fs::write(skill_path, serde_json::to_vec(&skills).unwrap()).unwrap();
    let npc_path = root.join("data/config/NPCConfig.json");
    let mut npcs: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&npc_path).unwrap()).unwrap();
    npcs["6100051"] = serde_json::json!({
        "_iID":6100051,"_iNPCType":4,"_iCamp":3,"_kRespawnSkill":6100052
    });
    std::fs::write(npc_path, serde_json::to_vec(&npcs).unwrap()).unwrap();
    let buff_path = root.join("data/config/BuffConfig.json");
    let mut buffs: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&buff_path).unwrap()).unwrap();
    buffs["6100202"] = serde_json::json!({
        "_iID":6100202,"_iBuffID":6100202,"_iType":2,"_iTime":5000
    });
    std::fs::write(buff_path, serde_json::to_vec(&buffs).unwrap()).unwrap();
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        root.join("data"),
    ))));
}

fn install_whale_buff_skills(fixture: &mut Fixture) {
    install_whale_rotation_skill(fixture);
    let root = fixture.cleanup.0.clone();
    let skill_path = root.join("data/config/SkillConfig.json");
    let mut skills: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&skill_path).unwrap()).unwrap();
    for (skill, buff_field, buff) in [
        (
            6100020,
            "_kBuff1",
            serde_json::json!([[6100200, 10_000, 5_000]]),
        ),
        (
            6100021,
            "_kBuff2",
            serde_json::json!([[6100201, 10_000, 5_000]]),
        ),
    ] {
        let mut row = serde_json::json!({
            "_iID":skill,"_iCD":10000,"_iActionTime":1000,"_iScriptShow":900001,
            "_iDmgType":1,"_iRangeType":1,"_iRelease":1,"_iDistanceMax":1500,
            "_iTargetMax":1,"_kRange":[500],"_kDamageParam1":[],
            "_kScriptLogic":format!("S01_gve01_Stat2_buff_{skill}")
        });
        row[buff_field] = buff;
        skills[skill.to_string()] = row;
    }
    std::fs::write(skill_path, serde_json::to_vec(&skills).unwrap()).unwrap();
    let buff_path = root.join("data/config/BuffConfig.json");
    let mut buffs: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&buff_path).unwrap()).unwrap();
    buffs["6100200"] = serde_json::json!({
        "_iID":6100200,"_iBuffID":6100200,"_iType":1,"_iTime":5000,
        "_kChangeAttri":[[113,100]]
    });
    buffs["6100201"] = serde_json::json!({
        "_iID":6100201,"_iBuffID":6100201,"_iType":2,"_iTime":5000
    });
    std::fs::write(buff_path, serde_json::to_vec(&buffs).unwrap()).unwrap();
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        root.join("data"),
    ))));
}

fn install_whale_opener_skills(fixture: &mut Fixture) {
    install_whale_rotation_skill(fixture);
    let root = fixture.cleanup.0.clone();
    let path = root.join("data/config/SkillConfig.json");
    let mut rows: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let mut skill = rows["6100001"].clone();
    skill["_iID"] = serde_json::json!(6100002);
    skill["_kScriptLogic"] = serde_json::json!("S01_gve01_Stat2_rotation2");
    rows["6100002"] = skill;
    std::fs::write(path, serde_json::to_vec(&rows).unwrap()).unwrap();
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        root.join("data"),
    ))));
}

fn install_whale_escape_skills(fixture: &mut Fixture) {
    let root = fixture.cleanup.0.clone();
    let path = root.join("data/config/SkillConfig.json");
    let mut rows: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    for (skill, action_ms) in [
        (6100900, 9666),
        (6106100, 9666),
        (6100800, 5533),
        (6106000, 5533),
    ] {
        rows[skill.to_string()] = serde_json::json!({
            "_iID": skill,
            "_iCD": 45000,
            "_iActionTime": action_ms,
        });
    }
    std::fs::write(path, serde_json::to_vec(&rows).unwrap()).unwrap();
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        root.join("data"),
    ))));
}

async fn enter_whale_cannons(fixture: &mut Fixture) -> i64 {
    let mut state = guild_challenge::State::default();
    state.season = guild_challenge::SEASON_ID;
    state.cycle = guild_challenge::window(
        fixture.state.world_data.data(),
        crate::now_secs() as i64,
        fixture.state.config.utc_offset_seconds,
        0,
    )
    .unwrap()
    .start;
    state.activated = true;
    state.unlocked = 3;
    state.passed_difficulty = 3;
    state.selected = true;
    state.difficulty = 3;
    state.stage = 2;
    fixture.state.guild_challenge.states.insert(
        fixture.guild_id,
        guild_challenge::Cached {
            state,
            persisted: None,
        },
    );
    let role = fixture.state.sessions[&1].role.as_ref().unwrap();
    assert!(
        fixture.state.guild_challenge_available(role),
        "activity/function unavailable"
    );
    assert!(
        guild_challenge::window(
            fixture.state.world_data.data(),
            crate::now_secs() as i64,
            fixture.state.config.utc_offset_seconds,
            0
        )
        .is_some(),
        "window closed"
    );
    fixture
        .state
        .enter_dungeon(
            1,
            &EnterDungeonReq {
                scene_entry: 3011108,
                ..Default::default()
            }
            .encode_to_vec(),
        )
        .await
        .unwrap();
    assert_eq!(
        response::<EnterDungeonRsp>(&outputs(&mut fixture.leader_frames), msg_id::DUNGEON_ENTER)
            .result,
        0
    );
    let run_id = fixture.state.guild_challenge_run_id(1).unwrap();
    fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .scene_loading = false;
    fixture.state.on_guild_challenge_scene_loaded(1);
    let start = ClientDungeonEvent {
        str_cmd: "DungeonStart".into(),
        ..Default::default()
    }
    .encode_to_vec();
    fixture
        .state
        .guild_challenge_client_event(1, &start)
        .await
        .unwrap();
    outputs(&mut fixture.leader_frames);
    run_id
}

fn interact_whale_actor(
    fixture: &mut Fixture,
    run_id: i64,
    npc: i32,
    interaction: i32,
) -> ro3_proto::romsg::NpcInteractionRsp {
    interact_whale_actor_as(fixture, run_id, 1, npc, interaction)
}

fn interact_whale_actor_as(
    fixture: &mut Fixture,
    run_id: i64,
    session_id: u64,
    npc: i32,
    interaction: i32,
) -> ro3_proto::romsg::NpcInteractionRsp {
    let actor = fixture.state.guild_challenge_actors[&run_id]
        .active()
        .iter()
        .find(|actor| actor.npc() == npc)
        .cloned()
        .unwrap();
    let pos = fixture.state.guild_challenge_actors[&run_id]
        .placement(actor.uid)
        .unwrap()
        .pos;
    fixture
        .state
        .sessions
        .get_mut(&session_id)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .pos = pos;
    let request = ro3_proto::romsg::NpcInteractionReq {
        npc_uid: actor.uid as i64,
        interaction_id: interaction,
        ..Default::default()
    };
    fixture
        .state
        .guild_challenge_actor_interaction(session_id, &request)
        .unwrap()
}

async fn board_whale(fixture: &mut Fixture, run_id: i64) {
    assert_eq!(
        interact_whale_actor(fixture, run_id, 6100012, 6000015).result,
        0
    );
    for _ in 0..10 {
        fixture
            .state
            .guild_challenge
            .cannon_cooldowns
            .remove(&(1, 6109201));
        assert!(fixture.state.guild_challenge_cannon_fire(1, 6109201, 0));
    }
    assert_eq!(
        fixture.state.guild_challenge.runs[&run_id]
            .whale
            .unwrap()
            .weak,
        100
    );
    assert!(fixture.state.guild_challenge_cannon_action(1));
    assert_eq!(
        interact_whale_actor(fixture, run_id, 6100011, 6000014).result,
        0
    );
    assert!(fixture.state.guild_challenge_cannon_fire(1, 6109101, 0));
    assert!(
        fixture.state.guild_challenge.runs[&run_id]
            .whale
            .unwrap()
            .hooked
    );
    assert!(fixture.state.guild_challenge_cannon_action(1));
    let expected = if fixture.state.guild_challenge.runs[&run_id]
        .whale
        .unwrap()
        .phase
        == 1
    {
        2
    } else {
        7
    };
    assert_eq!(
        interact_whale_actor(fixture, run_id, 6100016, 6000017).result,
        0
    );
    assert_eq!(
        fixture.state.guild_challenge.runs[&run_id]
            .whale
            .unwrap()
            .phase,
        expected
    );
    assert!(fixture
        .state
        .monsters
        .values()
        .any(|unit| unit.instance_id == run_id && unit.scene == 3011108));
    let _ = outputs(&mut fixture.leader_frames);
}

async fn enter_whale(fixture: &mut Fixture) -> i64 {
    let run_id = enter_whale_cannons(fixture).await;
    board_whale(fixture, run_id).await;
    run_id
}

fn arrive(fixture: &mut Fixture, scene: i64) -> Vec<(u32, Vec<u8>)> {
    let role = fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap();
    role.scene_loading = false;
    role.scene = scene;
    fixture.state.on_guild_challenge_scene_loaded(1);
    outputs(&mut fixture.leader_frames)
}

fn whale_boss_uid(fixture: &Fixture, run_id: i64) -> i64 {
    fixture
        .state
        .monsters
        .values()
        .find(|unit| {
            unit.instance_id == run_id
                && unit.scene == 3011108
                && unit.template.npc_id == 6100000
                && unit.life == crate::MonsterLife::Alive
        })
        .unwrap()
        .uid
}

#[tokio::test]
async fn whale_normal_rotation_plays_the_show_and_hits_at_the_attack_point() {
    let mut fixture = whale_fixture().await;
    install_whale_rotation_skill(&mut fixture);
    let run_id = enter_whale(&mut fixture).await;
    let boss = whale_boss_uid(&fixture, run_id);
    let leader = fixture.leader_id();
    fixture.state.melody_lope_air.clear();
    let member = fixture.state.sessions[&2].role.as_ref().unwrap().row.id;
    let observer_id = member + 1_000_000;
    let (observer_tx, _observer_frames) = mpsc::channel(128);
    let mut observer = fixture.state.sessions[&2].clone();
    observer.id = 3;
    observer.account = "challenge-observer".into();
    observer.channel = ChannelHandle::test_channel(observer_tx);
    observer.role.as_mut().unwrap().row.id = observer_id;
    fixture.state.sessions.insert(3, observer);
    fixture.state.role_owner.insert(observer_id, 3);
    let boss_pos = fixture.state.monsters[&boss].pos;
    fixture.state.clock = Arc::new(crate::clock::ManualClock::from_system());
    let now = fixture.state.now_ms();
    {
        let unit = fixture.state.monsters.get_mut(&boss).unwrap();
        unit.target = Some(leader);
        unit.scripted_idle = true;
        unit.face = 270.0;
        unit.busy_until_ms = 0;
        unit.next_swing_ms = u64::MAX;
        unit.boss_skills = None;
        let rotation = unit.boss_rotation.as_mut().unwrap();
        assert_eq!(rotation.runtime.book.skills.len(), 1);
        assert_eq!(
            boss_skills::attack_points_ms(
                fixture.state.world_data.data(),
                &rotation.runtime.book.skills[0],
                rotation.runtime.options.max_hits_per_cast,
            ),
            vec![700, 1_400]
        );
        assert_eq!(
            boss_skills::attack_points_ms(
                fixture.state.world_data.data(),
                &rotation.runtime.book.skills[0],
                1,
            ),
            vec![700]
        );
        rotation.runtime.engaged = true;
        rotation.runtime.ready_ms.fill(now as i64);
    }
    for (session_id, forward) in [(1, 4.0), (2, 5.0), (3, 6.0)] {
        let role = fixture
            .state
            .sessions
            .get_mut(&session_id)
            .unwrap()
            .role
            .as_mut()
            .unwrap();
        role.scene = 3011108;
        role.instance_id = run_id;
        role.scene_loading = false;
        role.dead = false;
        role.hp = 1_000_000;
        set_property(&mut role.properties, attr::MAX_HP, 1_000_000);
        set_property(&mut role.properties, attr::HP, 1_000_000);
        role.pos = [boss_pos[0], boss_pos[1], boss_pos[2] + forward];
    }
    let viewers = fixture.state.scenes.entry(3011108).or_default();
    viewers.insert(1);
    viewers.insert(2);
    viewers.insert(3);
    fixture.state.sync_aoi(1, false);
    fixture.state.sync_aoi(2, false);
    fixture.state.sync_aoi(3, false);
    assert!(fixture.state.scenes[&3011108].contains(&1));
    assert!(fixture.state.aoi[&1]
        .iter()
        .any(|entity| *entity == aoi::Entity::Monster(boss)));
    let leader_hp = fixture.state.sessions[&1].role.as_ref().unwrap().hp;
    let member_hp = fixture.state.sessions[&2].role.as_ref().unwrap().hp;
    let observer_hp = fixture.state.sessions[&3].role.as_ref().unwrap().hp;
    let _ = outputs(&mut fixture.leader_frames);
    let _ = outputs(&mut fixture.member_frames);

    fixture.state.tick_monsters().await;
    assert_eq!(fixture.state.monsters[&boss].pending_boss_hits.len(), 2);
    let frames = outputs(&mut fixture.leader_frames);
    let show: ro3_proto::romsg::UseInSkillInfo = response(&frames, msg_id::USE_IN_SKILL);
    assert_eq!(show.src_id, boss);
    assert_eq!(show.skill_id, 6100001);
    assert_eq!(show.target_id, 0);
    assert_eq!(show.face, 0.0);
    assert_eq!(fixture.state.monsters[&boss].face, 0.0);
    assert_eq!(show.skill_ms, 5_000);
    assert_eq!(
        fixture.state.sessions[&1].role.as_ref().unwrap().hp,
        leader_hp
    );
    assert_eq!(
        fixture.state.sessions[&2].role.as_ref().unwrap().hp,
        member_hp
    );
    assert_eq!(
        fixture.state.sessions[&3].role.as_ref().unwrap().hp,
        observer_hp
    );
    let hit = fixture.state.monsters[&boss].pending_boss_hits[0];
    assert!(hit.at_ms > fixture.state.now_ms());
    assert_eq!(hit.at_ms, now + 700);
    assert_eq!(hit.area, ro3_data::boss_skills::BossSkillArea::AroundSelf);
    assert_eq!(hit.face, 0.0);

    // Upstream captures the area origin when the cast starts. Moving the boss during
    // the show must not move the circle: the old footprint still hits, the new one does not.
    fixture.state.monsters.get_mut(&boss).unwrap().pos[0] += 10.0;
    let moved = fixture.state.monsters[&boss].pos;
    for (session_id, pos) in [
        (1, [boss_pos[0], boss_pos[1], boss_pos[2] + 4.0]),
        (2, [boss_pos[0], boss_pos[1], boss_pos[2] + 5.0]),
        (3, [moved[0], moved[1], moved[2] + 4.0]),
    ] {
        fixture
            .state
            .sessions
            .get_mut(&session_id)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = pos;
    }
    fixture.state.sync_aoi(1, false);
    fixture.state.sync_aoi(2, false);
    fixture.state.sync_aoi(3, false);
    let _ = outputs(&mut fixture.leader_frames);
    let _ = outputs(&mut fixture.member_frames);

    fixture
        .state
        .monsters
        .get_mut(&boss)
        .unwrap()
        .pending_boss_hits[0]
        .at_ms = 0;
    fixture.state.tick_monsters().await;
    let frames = outputs(&mut fixture.leader_frames);
    let landed: ro3_proto::romsg::SkillHitInfo = response(&frames, msg_id::SKILL_HIT);
    assert!(fixture.state.sessions[&1].role.as_ref().unwrap().hp < leader_hp);
    assert_eq!(
        fixture.state.sessions[&2].role.as_ref().unwrap().hp,
        member_hp
    );
    assert_eq!(
        fixture.state.sessions[&3].role.as_ref().unwrap().hp,
        observer_hp
    );
    assert_eq!(landed.skill_id, 6100001);
    assert_eq!(landed.session_id, show.session_id);
    assert_eq!(landed.dsts.len(), 1);
    assert_eq!(landed.dsts[0].dst_id, leader);
    assert!(landed.dsts[0].damage > 0);
    assert_eq!(landed.show_point, 1000002);
    assert_eq!(fixture.state.monsters[&boss].pending_boss_hits.len(), 1);
    let hp_after_first = fixture.state.sessions[&1].role.as_ref().unwrap().hp;
    assert_eq!(
        fixture.state.monsters[&boss].pending_boss_hits[0].at_ms,
        now + 1_400
    );

    fixture
        .state
        .monsters
        .get_mut(&boss)
        .unwrap()
        .pending_boss_hits[0]
        .at_ms = 0;
    fixture.state.tick_monsters().await;
    assert!(fixture.state.sessions[&1].role.as_ref().unwrap().hp < hp_after_first);
    assert!(fixture.state.monsters[&boss].pending_boss_hits.is_empty());
    let frames = outputs(&mut fixture.leader_frames);
    let second: ro3_proto::romsg::SkillHitInfo = response(&frames, msg_id::SKILL_HIT);
    assert_eq!(second.session_id, show.session_id);
    assert_eq!(second.show_point, 1000002);

    fixture
        .state
        .monsters
        .get_mut(&boss)
        .unwrap()
        .pending_boss_hits
        .push(crate::PendingBossHit {
            skill: 6100001,
            session_id: 1,
            cast_serial: 0,
            at_ms: 0,
            first_hit: true,
            area: ro3_data::boss_skills::BossSkillArea::AroundSelf,
            target: 0,
            center: [0.0; 3],
            radius: 5.0,
            reach: 15.0,
            width: 3.0,
            angle: 120.0,
            face: 0.0,
            ring: None,
        });
    fixture.state.kill_monster(boss, fixture.state.now_ms());
    assert!(fixture
        .state
        .monsters
        .get(&boss)
        .is_none_or(|unit| unit.pending_boss_hits.is_empty()));
}

#[tokio::test]
async fn whale_supported_phase_opener_also_lands_its_area_hit() {
    let mut fixture = whale_fixture().await;
    install_whale_opener_skills(&mut fixture);
    let run_id = enter_whale(&mut fixture).await;
    let boss = whale_boss_uid(&fixture, run_id);
    let leader = fixture.leader_id();
    let boss_pos = fixture.state.monsters[&boss].pos;
    {
        let unit = fixture.state.monsters.get_mut(&boss).unwrap();
        unit.target = Some(leader);
        unit.scripted_idle = true;
        unit.face = 270.0;
        unit.busy_until_ms = 0;
        unit.next_swing_ms = u64::MAX;
        unit.hp = unit.template.max_hp / 2;
    }
    let role = fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap();
    role.scene = 3011108;
    role.instance_id = run_id;
    role.scene_loading = false;
    role.dead = false;
    role.hp = 100_000;
    set_property(&mut role.properties, attr::HP, 100_000);
    role.pos = [boss_pos[0], boss_pos[1], boss_pos[2] + 4.0];
    fixture.state.scenes.entry(3011108).or_default().insert(1);
    fixture.state.sync_aoi(1, false);
    let _ = outputs(&mut fixture.leader_frames);

    fixture.state.tick_monsters().await;
    assert_eq!(fixture.state.monsters[&boss].pending_boss_hits.len(), 2);
    let pending = fixture.state.monsters[&boss].pending_boss_hits[0];
    assert_eq!(pending.skill, 6100002);
    assert_eq!(
        fixture.state.sessions[&1].role.as_ref().unwrap().hp,
        100_000
    );
    let frames = outputs(&mut fixture.leader_frames);
    let show: ro3_proto::romsg::UseInSkillInfo = response(&frames, msg_id::USE_IN_SKILL);
    assert_eq!(show.skill_id, 6100002);
    assert_eq!(show.target_id, 0);
    assert_eq!(show.face, 0.0);
    assert_eq!(fixture.state.monsters[&boss].face, 0.0);

    fixture
        .state
        .monsters
        .get_mut(&boss)
        .unwrap()
        .pending_boss_hits[0]
        .at_ms = 0;
    fixture.state.tick_monsters().await;
    assert!(fixture.state.sessions[&1].role.as_ref().unwrap().hp < 100_000);
    let frames = outputs(&mut fixture.leader_frames);
    let landed: ro3_proto::romsg::SkillHitInfo = response(&frames, msg_id::SKILL_HIT);
    assert_eq!(landed.skill_id, 6100002);
    assert_eq!(landed.show_point, 1000002);
    assert_eq!(landed.session_id, show.session_id);
    assert_eq!(landed.dsts[0].dst_id, leader);
}

#[tokio::test]
async fn whale_boss_damage_shapes_match_upstream_geometry() {
    let mut fixture = whale_fixture().await;
    let run_id = enter_whale(&mut fixture).await;
    let boss = whale_boss_uid(&fixture, run_id);
    install_whale_shape_skills(&mut fixture);
    let book = ro3_data::boss_skills::BossSkillSets::new(
        fixture.state.world_data.data(),
        Default::default(),
    )
    .for_npc(6100000, 600101)
    .unwrap();
    let rotation =
        boss_skills::BossRotation::new(book, Default::default(), fixture.state.world_data.data())
            .unwrap();
    for area in [
        ro3_data::boss_skills::BossSkillArea::Target,
        ro3_data::boss_skills::BossSkillArea::AroundSelf,
        ro3_data::boss_skills::BossSkillArea::AroundTarget,
        ro3_data::boss_skills::BossSkillArea::Fan,
        ro3_data::boss_skills::BossSkillArea::Rect,
    ] {
        assert!(rotation
            .runtime
            .book
            .skills
            .iter()
            .any(|skill| skill.area == area));
    }
    let skills = rotation.runtime.book.skills.clone();
    fixture.state.monsters.get_mut(&boss).unwrap().boss_rotation = Some(rotation);
    let template = fixture.state.monsters[&boss].template.clone();
    let center = fixture.state.monsters[&boss].pos;
    let north = [center[0], center[1], center[2] + 4.0];
    assert_eq!(boss_skills::cast_face(center, north), 0.0);
    let leader = fixture.leader_id();
    let member = fixture.state.sessions[&2].role.as_ref().unwrap().row.id;
    for (session_id, pos) in [
        (1, [center[0], center[1], center[2] + 4.0]),
        (2, [center[0] + 4.0, center[1], center[2]]),
    ] {
        let role = fixture
            .state
            .sessions
            .get_mut(&session_id)
            .unwrap()
            .role
            .as_mut()
            .unwrap();
        role.scene = 3011108;
        role.instance_id = run_id;
        role.scene_loading = false;
        role.dead = false;
        role.hp = 100_000;
        set_property(&mut role.properties, attr::HP, 100_000);
        role.pos = pos;
    }
    let reset_hp = |fixture: &mut Fixture| {
        for session_id in [1, 2] {
            let role = fixture
                .state
                .sessions
                .get_mut(&session_id)
                .unwrap()
                .role
                .as_mut()
                .unwrap();
            role.hp = 100_000;
            role.dead = false;
            set_property(&mut role.properties, attr::HP, 100_000);
        }
    };

    let skill = skills.iter().find(|skill| skill.id == 6100010).unwrap();
    let hit = pending_boss_hit(
        fixture.state.world_data.data(),
        skill,
        1,
        0,
        member,
        center,
        0.0,
    );
    fixture.state.resolve_boss_area_hit(boss, &template, hit);
    assert_eq!(
        fixture.state.sessions[&1].role.as_ref().unwrap().hp,
        100_000
    );
    assert!(fixture.state.sessions[&2].role.as_ref().unwrap().hp < 100_000);

    reset_hp(&mut fixture);
    fixture
        .state
        .sessions
        .get_mut(&2)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .pos = [center[0] + 100.0, center[1], center[2]];
    let hit = pending_boss_hit(
        fixture.state.world_data.data(),
        skill,
        4,
        0,
        member,
        center,
        0.0,
    );
    fixture.state.resolve_boss_area_hit(boss, &template, hit);
    assert_eq!(
        fixture.state.sessions[&2].role.as_ref().unwrap().hp,
        100_000
    );
    fixture
        .state
        .sessions
        .get_mut(&2)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .pos = [center[0] + 4.0, center[1], center[2]];

    reset_hp(&mut fixture);
    let skill = skills.iter().find(|skill| skill.id == 6100011).unwrap();
    let hit = pending_boss_hit(
        fixture.state.world_data.data(),
        skill,
        2,
        0,
        leader,
        center,
        0.0,
    );
    fixture.state.resolve_boss_area_hit(boss, &template, hit);
    assert!(fixture.state.sessions[&1].role.as_ref().unwrap().hp < 100_000);
    assert_eq!(
        fixture.state.sessions[&2].role.as_ref().unwrap().hp,
        100_000
    );

    reset_hp(&mut fixture);
    fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .pos = [center[0], center[1], center[2] + 11.0];
    let aimed = [center[0], center[1], center[2] + 10.0];
    let skill = skills.iter().find(|skill| skill.id == 6100012).unwrap();
    let hit = pending_boss_hit(
        fixture.state.world_data.data(),
        skill,
        3,
        0,
        leader,
        aimed,
        0.0,
    );
    fixture.state.resolve_boss_area_hit(boss, &template, hit);
    assert!(fixture.state.sessions[&1].role.as_ref().unwrap().hp < 100_000);
    assert_eq!(
        fixture.state.sessions[&2].role.as_ref().unwrap().hp,
        100_000
    );

    reset_hp(&mut fixture);
    fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .pos = [center[0], center[1], center[2] + 4.0];
    let skill = skills.iter().find(|skill| skill.id == 6100013).unwrap();
    let hit = pending_boss_hit(
        fixture.state.world_data.data(),
        skill,
        4,
        0,
        leader,
        center,
        0.0,
    );
    assert_eq!(hit.width, 3.0);
    fixture.state.resolve_boss_area_hit(boss, &template, hit);
    assert!(fixture.state.sessions[&1].role.as_ref().unwrap().hp < 100_000);
    assert_eq!(
        fixture.state.sessions[&2].role.as_ref().unwrap().hp,
        100_000
    );

    reset_hp(&mut fixture);
    fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .pos = [center[0], center[1], center[2] + 6.0];
    let hit = pending_boss_hit(
        fixture.state.world_data.data(),
        skill,
        5,
        0,
        leader,
        center,
        0.0,
    );
    fixture.state.resolve_boss_area_hit(boss, &template, hit);
    assert_eq!(
        fixture.state.sessions[&1].role.as_ref().unwrap().hp,
        100_000
    );
    assert_eq!(
        fixture.state.sessions[&2].role.as_ref().unwrap().hp,
        100_000
    );

    reset_hp(&mut fixture);
    let skill = skills.iter().find(|skill| skill.id == 6100010).unwrap();
    let hit = pending_boss_hit(
        fixture.state.world_data.data(),
        skill,
        6,
        0,
        member,
        center,
        0.0,
    );
    fixture
        .state
        .monsters
        .get_mut(&boss)
        .unwrap()
        .boss_rotation
        .as_mut()
        .unwrap()
        .reset();
    fixture.state.resolve_boss_area_hit(boss, &template, hit);
    assert_eq!(
        fixture.state.sessions[&2].role.as_ref().unwrap().hp,
        100_000
    );
}

#[tokio::test]
async fn whale_boss_summons_spawn_blast_expire_and_clean_up_with_the_boss() {
    let mut fixture = whale_fixture().await;
    install_whale_summon_skill(&mut fixture);
    let run_id = enter_whale(&mut fixture).await;
    let boss = whale_boss_uid(&fixture, run_id);
    let leader = fixture.leader_id();
    let boss_pos = fixture.state.monsters[&boss].pos;
    {
        let unit = fixture.state.monsters.get_mut(&boss).unwrap();
        unit.target = Some(leader);
        unit.scripted_idle = true;
        unit.busy_until_ms = 0;
        unit.next_swing_ms = u64::MAX;
        unit.boss_skills = None;
        let rotation = unit.boss_rotation.as_mut().unwrap();
        let summon = rotation
            .runtime
            .book
            .skills
            .iter()
            .find(|skill| skill.summon_npc == 6100041)
            .unwrap();
        assert_eq!(summon.summon_count, 3);
        let summon_index = rotation
            .runtime
            .book
            .skills
            .iter()
            .position(|skill| skill.id == summon.id)
            .unwrap();
        rotation.runtime.engaged = true;
        rotation.runtime.ready_ms.fill(i64::MAX);
        rotation.runtime.ready_ms[summon_index] = crate::now_ms() as i64;
    }
    let role = fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap();
    role.scene = 3011108;
    role.instance_id = run_id;
    role.scene_loading = false;
    role.dead = false;
    role.hp = 100_000;
    set_property(&mut role.properties, attr::HP, 100_000);
    role.pos = boss_pos;
    let _ = outputs(&mut fixture.leader_frames);

    fixture.state.tick_monsters().await;
    assert_eq!(fixture.state.monsters[&boss].pending_boss_hits.len(), 2);
    fixture
        .state
        .monsters
        .get_mut(&boss)
        .unwrap()
        .pending_boss_hits[0]
        .at_ms = 0;
    fixture.state.tick_monsters().await;
    let minions = fixture
        .state
        .monsters
        .values()
        .filter(|unit| {
            unit.instance_id == run_id
                && unit.scene == 3011108
                && unit.template.npc_id == 6100041
                && unit.life == MonsterLife::Alive
        })
        .map(|unit| unit.uid)
        .collect::<Vec<_>>();
    assert_eq!(minions.len(), 3);
    assert_eq!(
        fixture.state.monsters[&boss]
            .boss_rotation
            .as_ref()
            .unwrap()
            .summons
            .len(),
        3
    );
    assert!(minions
        .iter()
        .all(|uid| fixture.state.monsters[uid].scripted_idle));
    assert_eq!(
        fixture.state.sessions[&1].role.as_ref().unwrap().hp,
        100_000
    );

    for summon in &mut fixture
        .state
        .monsters
        .get_mut(&boss)
        .unwrap()
        .boss_rotation
        .as_mut()
        .unwrap()
        .summons
    {
        summon.expires_ms = 0;
    }
    fixture.state.tick_monsters().await;
    assert!(fixture.state.sessions[&1].role.as_ref().unwrap().hp < 100_000);
    assert!(fixture.state.sessions[&1]
        .role
        .as_ref()
        .unwrap()
        .buffs
        .iter()
        .any(|buff| buff.config_id == 6100202));
    assert!(fixture
        .state
        .monsters
        .values()
        .all(|unit| unit.template.npc_id != 6100041 || unit.life != MonsterLife::Alive));
    assert!(fixture.state.monsters[&boss]
        .boss_rotation
        .as_ref()
        .unwrap()
        .summons
        .is_empty());

    let template =
        ro3_data::MonsterTemplate::resolve(fixture.state.world_data.data(), 6100041).unwrap();
    let lingering = fixture.state.spawn_monster(
        3011108,
        run_id,
        template,
        SpawnPoint {
            id: 0,
            x: boss_pos[0],
            y: boss_pos[1],
            z: boss_pos[2],
            face: 0.0,
            config_id: 6100041,
        },
        -1,
        0,
    );
    fixture
        .state
        .monsters
        .get_mut(&boss)
        .unwrap()
        .boss_rotation
        .as_mut()
        .unwrap()
        .summons
        .push(boss_skills::BossSummon {
            uid: lingering.uid,
            expires_ms: u64::MAX,
            blast: 0,
        });
    fixture.state.kill_monster(boss, crate::now_ms());
    assert!(!fixture.state.monsters.contains_key(&lingering.uid));
}

async fn whale_ground_fixture() -> (Fixture, i64, i64, i64) {
    let mut fixture = whale_fixture().await;
    install_whale_ground_skill(&mut fixture);
    let run_id = enter_whale(&mut fixture).await;
    let boss = whale_boss_uid(&fixture, run_id);
    let leader = fixture.leader_id();
    let boss_pos = fixture.state.monsters[&boss].pos;
    let role = fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap();
    role.scene = 3011108;
    role.instance_id = run_id;
    role.scene_loading = false;
    role.dead = false;
    role.hp = 100_000;
    set_property(&mut role.properties, attr::HP, 100_000);
    role.pos = [boss_pos[0], boss_pos[1], boss_pos[2] + 1.0];
    fixture.state.scenes.entry(3011108).or_default().insert(1);
    (fixture, run_id, boss, leader)
}

fn place_whale_test_ground(fixture: &mut Fixture, boss: i64, leader: i64) {
    let template = fixture.state.monsters[&boss].template.clone();
    let center = fixture.state.monsters[&boss].pos;
    let (skill, serial) = {
        let rotation = fixture.state.monsters[&boss]
            .boss_rotation
            .as_ref()
            .unwrap();
        (
            rotation
                .runtime
                .book
                .skills
                .iter()
                .find(|skill| skill.id == 6100050)
                .unwrap()
                .clone(),
            rotation.runtime.cast_serial,
        )
    };
    let hit = pending_boss_hit_at(
        fixture.state.world_data.data(),
        &skill,
        serial,
        serial,
        0,
        0,
        true,
        leader,
        center,
        0.0,
    );
    fixture.state.resolve_boss_area_hit(boss, &template, hit);
}

#[tokio::test]
async fn whale_boss_ground_objects_place_blast_and_clean_up_with_the_boss() {
    let mut fixture = whale_fixture().await;
    install_whale_ground_skill(&mut fixture);
    let run_id = enter_whale(&mut fixture).await;
    let boss = whale_boss_uid(&fixture, run_id);
    let leader = fixture.leader_id();
    let boss_pos = fixture.state.monsters[&boss].pos;
    {
        let unit = fixture.state.monsters.get_mut(&boss).unwrap();
        unit.target = Some(leader);
        unit.scripted_idle = true;
        unit.busy_until_ms = 0;
        unit.next_swing_ms = u64::MAX;
        unit.boss_skills = None;
        let rotation = unit.boss_rotation.as_mut().unwrap();
        let ground = rotation
            .runtime
            .book
            .skills
            .iter()
            .find(|skill| skill.ground_npc == 6100051)
            .unwrap();
        assert_eq!(ground.ground_life_ms, 5_000);
        assert_eq!(ground.ground_blast, 6100052);
        assert!(ground.hits_players);
        let ground_index = rotation
            .runtime
            .book
            .skills
            .iter()
            .position(|skill| skill.id == ground.id)
            .unwrap();
        rotation.runtime.engaged = true;
        rotation.runtime.ready_ms.fill(i64::MAX);
        rotation.runtime.ready_ms[ground_index] = crate::now_ms() as i64;
    }
    let leader_pos = [boss_pos[0], boss_pos[1], boss_pos[2] + 4.0];
    let role = fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap();
    role.scene = 3011108;
    role.instance_id = run_id;
    role.scene_loading = false;
    role.dead = false;
    role.hp = 100_000;
    set_property(&mut role.properties, attr::HP, 100_000);
    role.pos = leader_pos;
    fixture.state.scenes.entry(3011108).or_default().insert(1);
    let _ = outputs(&mut fixture.leader_frames);

    fixture.state.tick_monsters().await;
    assert_eq!(fixture.state.monsters[&boss].pending_boss_hits.len(), 2);
    fixture
        .state
        .monsters
        .get_mut(&boss)
        .unwrap()
        .pending_boss_hits[0]
        .at_ms = 0;
    fixture.state.tick_monsters().await;
    assert_eq!(fixture.state.boss_grounds.len(), 1);
    let ground_uid = *fixture.state.boss_grounds.keys().next().unwrap();
    let ground = fixture.state.boss_grounds[&ground_uid];
    assert_eq!(ground.npc, 6100051);
    assert_eq!(ground.boss, boss);
    assert_eq!(ground.pos, leader_pos);
    assert_eq!(ground.expires_ms - ground.born_ms, 5_000);
    assert!(fixture.state.sessions[&1].role.as_ref().unwrap().hp < 100_000);
    let frames = outputs(&mut fixture.leader_frames);
    let view = ro3_proto::romsg::AoIViewChangeData::decode(
        frames
            .iter()
            .rev()
            .find(|(message, _)| *message == msg_id::SYNC_AOI_VIEW)
            .unwrap()
            .1
            .as_slice(),
    )
    .unwrap();
    let base = view
        .bases
        .iter()
        .find(|base| base.uuid == ground_uid)
        .unwrap();
    assert_eq!(base.entity_type, 4);
    assert_eq!(base.entity_template_id, 6100051);
    assert_eq!(base.owner, boss);
    assert_eq!(base.ai_master_entity_id, boss as u64);

    // The blast is routed to the victim's viewers and names the ground object,
    // even when the damaging boss has moved outside the victim's AOI.
    fixture.state.monsters.get_mut(&boss).unwrap().pos =
        [boss_pos[0] + 100.0, boss_pos[1], boss_pos[2]];
    let role = fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap();
    role.hp = 100_000;
    set_property(&mut role.properties, attr::HP, 100_000);
    fixture
        .state
        .boss_grounds
        .get_mut(&ground_uid)
        .unwrap()
        .expires_ms = 0;
    fixture.state.tick_monsters().await;
    assert!(fixture.state.sessions[&1].role.as_ref().unwrap().hp < 100_000);
    assert!(fixture.state.sessions[&1]
        .role
        .as_ref()
        .unwrap()
        .buffs
        .iter()
        .any(|buff| buff.config_id == 6100202));
    assert!(fixture.state.boss_grounds.is_empty());
    let frames = outputs(&mut fixture.leader_frames);
    let hit_frame = frames
        .iter()
        .rev()
        .find(|(message, _)| *message == msg_id::SKILL_HIT)
        .unwrap_or_else(|| {
            panic!(
                "missing skill hit; frames: {:?}",
                frames.iter().map(|(id, _)| *id).collect::<Vec<_>>()
            )
        });
    let hit = ro3_proto::romsg::SkillHitInfo::decode(hit_frame.1.as_slice()).unwrap();
    assert_eq!(hit.src_id, ground_uid as i64);
    assert!(hit.session_id > 0);
    let view = ro3_proto::romsg::AoIViewChangeData::decode(
        frames
            .iter()
            .rev()
            .find(|(message, _)| *message == msg_id::SYNC_AOI_VIEW)
            .unwrap()
            .1
            .as_slice(),
    )
    .unwrap();
    assert!(view.leave_aoi.contains(&ground_uid));

    let template = fixture.state.monsters[&boss].template.clone();
    let (skill, serial) = {
        let rotation = fixture.state.monsters[&boss]
            .boss_rotation
            .as_ref()
            .unwrap();
        (
            rotation
                .runtime
                .book
                .skills
                .iter()
                .find(|skill| skill.id == 6100050)
                .unwrap()
                .clone(),
            rotation.runtime.cast_serial,
        )
    };
    let hit = pending_boss_hit_at(
        fixture.state.world_data.data(),
        &skill,
        serial,
        serial,
        0,
        0,
        true,
        leader,
        boss_pos,
        0.0,
    );
    fixture.state.resolve_boss_area_hit(boss, &template, hit);
    assert_eq!(fixture.state.boss_grounds.len(), 1);
    fixture.state.kill_monster(boss, crate::now_ms());
    assert!(fixture.state.boss_grounds.is_empty());
}

#[tokio::test]
async fn whale_boss_grounds_disengage_and_silence_without_a_blast() {
    let (mut fixture, _run_id, boss, leader) = whale_ground_fixture().await;
    place_whale_test_ground(&mut fixture, boss, leader);
    assert_eq!(fixture.state.boss_grounds.len(), 1);
    let hp_before = fixture.state.sessions[&1].role.as_ref().unwrap().hp;
    let ground_uid = *fixture.state.boss_grounds.keys().next().unwrap();
    {
        let unit = fixture.state.monsters.get_mut(&boss).unwrap();
        unit.target = None;
        unit.busy_until_ms = crate::now_ms() + 10_000;
    }
    fixture
        .state
        .boss_grounds
        .get_mut(&ground_uid)
        .unwrap()
        .expires_ms = 0;
    fixture.state.tick_monsters().await;
    assert!(fixture.state.boss_grounds.is_empty());
    assert_eq!(
        fixture.state.sessions[&1].role.as_ref().unwrap().hp,
        hp_before
    );

    fixture.state.monsters.get_mut(&boss).unwrap().target = Some(leader);
    fixture
        .state
        .monsters
        .get_mut(&boss)
        .unwrap()
        .control
        .forbidden |= forbidden_mask(4);
    place_whale_test_ground(&mut fixture, boss, leader);
    assert!(fixture.state.boss_grounds.is_empty());

    fixture
        .state
        .monsters
        .get_mut(&boss)
        .unwrap()
        .control
        .forbidden &= !forbidden_mask(4);
    place_whale_test_ground(&mut fixture, boss, leader);
    assert_eq!(fixture.state.boss_grounds.len(), 1);
    let hp_before = fixture.state.sessions[&1].role.as_ref().unwrap().hp;
    let ground_uid = *fixture.state.boss_grounds.keys().next().unwrap();
    fixture
        .state
        .monsters
        .get_mut(&boss)
        .unwrap()
        .control
        .forbidden |= forbidden_mask(4);
    fixture.state.monsters.get_mut(&boss).unwrap().busy_until_ms = crate::now_ms() + 10_000;
    fixture
        .state
        .boss_grounds
        .get_mut(&ground_uid)
        .unwrap()
        .expires_ms = 0;
    fixture.state.tick_monsters().await;
    assert!(fixture.state.boss_grounds.is_empty());
    assert_eq!(
        fixture.state.sessions[&1].role.as_ref().unwrap().hp,
        hp_before
    );
}

#[tokio::test]
async fn whale_boss_ground_expiry_yields_to_an_earlier_lethal_swing() {
    let (mut fixture, _run_id, boss, leader) = whale_ground_fixture().await;
    place_whale_test_ground(&mut fixture, boss, leader);
    assert_eq!(fixture.state.boss_grounds.len(), 1);
    let hp_before = fixture.state.sessions[&1].role.as_ref().unwrap().hp;
    let ground_uid = *fixture.state.boss_grounds.keys().next().unwrap();
    let now = crate::now_ms();
    {
        let unit = fixture.state.monsters.get_mut(&boss).unwrap();
        unit.hp = 1;
        unit.busy_until_ms = now + 10_000;
    }
    fixture
        .state
        .boss_grounds
        .get_mut(&ground_uid)
        .unwrap()
        .expires_ms = now - 1;
    fixture.state.pending_swings.push(PendingSwing {
        role: leader,
        target: boss,
        skill: 600101,
        session_id: 1,
        at_ms: now - 2,
        heal: false,
        buff: false,
        area: false,
        center: fixture.state.monsters[&boss].pos,
        face: 0.0,
        started_ms: now.saturating_sub(100),
        chant_ms: 0,
    });
    fixture.state.tick_monsters().await;
    assert!(fixture
        .state
        .monsters
        .get(&boss)
        .is_none_or(|unit| unit.life != MonsterLife::Alive));
    assert!(fixture.state.boss_grounds.is_empty());
    assert_eq!(
        fixture.state.sessions[&1].role.as_ref().unwrap().hp,
        hp_before
    );
}

fn install_whale_warning_skill(fixture: &mut Fixture) {
    install_whale_rotation_skill(fixture);
    let root = fixture.cleanup.0.clone();
    let skill_path = root.join("data/config/SkillConfig.json");
    let mut skills: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&skill_path).unwrap()).unwrap();
    skills["6100001"]["_iRelease"] = serde_json::json!(2);
    skills["6100001"]["_iRangeType"] = serde_json::json!(2);
    skills["6100001"]["_iTargetMax"] = serde_json::json!(10);
    skills["6100001"]["_kRange"] = serde_json::json!([2400]);
    skills["6100001"]["_kDamageParam1"] = serde_json::json!([10000]);
    std::fs::write(skill_path, serde_json::to_vec(&skills).unwrap()).unwrap();
    std::fs::write(
        root.join("data/skills/skill_900001.json"),
        serde_json::to_vec(&serde_json::json!({
            "900001":{
                "m_kAtkPoints":[1.5,3.5],"m_kState":{"Time":[0.0,0.0,5.0]},
                "m_kShows":{"9000010":[[9000100,1],[9000101,1]]},
                "m_kPoints":{"9000010":[1.5,3.5]}
            }
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        root.join("data/skills/Lua_Config_EffectData.json"),
        serde_json::to_vec(&serde_json::json!({
            "9000100":{"m_kPoint":{"m_kGfxList":[{"m_kGfxName":"eruption","m_kBindRotate":[0.0,0.0,0.0]}]}},
            "9000101":{"m_kPoint":{"m_kGfxList":[{"m_kGfxName":"eruption","m_kBindRotate":[0.0,-120.0,0.0]}]}},
            "90000100":{"m_kPoint":{"m_kWarningRange":{"m_fDuration":0.5,"m_eShapeType":1,"m_eTargetType":0,"m_fRadius":24.0}}},
            "90000101":{"m_kPoint":{"m_kWarningRange":{"m_fDuration":0.5,"m_eShapeType":1,"m_eTargetType":0,"m_fRadius":24.0}}}
        }))
        .unwrap(),
    )
    .unwrap();
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        root.join("data"),
    ))));
}

fn install_whale_ring_skill(fixture: &mut Fixture) {
    install_whale_rotation_skill(fixture);
    let root = fixture.cleanup.0.clone();
    let skill_path = root.join("data/config/SkillConfig.json");
    let mut skills: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&skill_path).unwrap()).unwrap();
    skills["6100001"]["_iRelease"] = serde_json::json!(2);
    skills["6100001"]["_iRangeType"] = serde_json::json!(2);
    skills["6100001"]["_iTargetMax"] = serde_json::json!(10);
    skills["6100001"]["_kRange"] = serde_json::json!([2400]);
    skills["6100001"]["_kDamageParam1"] = serde_json::json!([10000]);
    std::fs::write(skill_path, serde_json::to_vec(&skills).unwrap()).unwrap();
    std::fs::write(
        root.join("data/skills/skill_900001.json"),
        serde_json::to_vec(&serde_json::json!({
            "900001":{
                "m_kAtkPoints":[1.5,2.5,3.5],"m_kState":{"Time":[0.0,0.0,5.0]},
                "m_kShows":{"9000010":[[90000100,1],[90000101,1],[90000102,1]]},
                "m_kPoints":{"9000010":[0.5,1.5,2.5]}
            }
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        root.join("data/skills/Lua_Config_EffectData.json"),
        serde_json::to_vec(&serde_json::json!({
            "90000100":{"m_kPoint":{"m_kWarningRange":{"m_fDuration":1.0,"m_eShapeType":1,"m_eTargetType":0,"m_fRadius":8.0}}},
            "90000101":{"m_kPoint":{"m_kWarningRange":{"m_fDuration":1.0,"m_eShapeType":5,"m_eTargetType":0,"m_fInnerRadius":8.0,"m_fOuterRadius":16.0}}},
            "90000102":{"m_kPoint":{"m_kWarningRange":{"m_fDuration":1.0,"m_eShapeType":5,"m_eTargetType":0,"m_fInnerRadius":16.0,"m_fOuterRadius":24.0}}}
        }))
        .unwrap(),
    )
    .unwrap();
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        root.join("data"),
    ))));
}

fn install_whale_chant_skill(fixture: &mut Fixture) {
    install_whale_warning_skill(fixture);
    let root = fixture.cleanup.0.clone();
    let skill_path = root.join("data/config/SkillConfig.json");
    let mut skills: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&skill_path).unwrap()).unwrap();
    skills["6100001"]["_iChantFix"] = serde_json::json!(1_000);
    std::fs::write(skill_path, serde_json::to_vec(&skills).unwrap()).unwrap();
    let buff_path = root.join("data/config/BuffConfig.json");
    let mut buffs: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&buff_path).unwrap()).unwrap();
    buffs["6100300"] = serde_json::json!({
        "_iID":6100300,"_iBuffID":6100300,"_iType":2,"_iTime":60000,
        "_kChangeAttri":[[attr::FIX_CHANT,-500]]
    });
    std::fs::write(buff_path, serde_json::to_vec(&buffs).unwrap()).unwrap();
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        root.join("data"),
    ))));
}

fn install_whale_charge_skill(fixture: &mut Fixture) {
    install_whale_rotation_skill(fixture);
    let root = fixture.cleanup.0.clone();
    let skill_path = root.join("data/config/SkillConfig.json");
    let mut skills: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&skill_path).unwrap()).unwrap();
    skills["6100001"]["_iRelease"] = serde_json::json!(1);
    skills["6100001"]["_iRangeType"] = serde_json::json!(1);
    skills["6100001"]["_iTargetMax"] = serde_json::json!(1);
    skills["6100001"]["_kDamageParam1"] = serde_json::json!([10000]);
    std::fs::write(skill_path, serde_json::to_vec(&skills).unwrap()).unwrap();
    std::fs::write(
        root.join("data/skills/Lua_Config_EffectData.json"),
        serde_json::to_vec(&serde_json::json!({
            "90000100":{"m_kPoint":{"m_bMovement":true,"m_iMovementTime":450,"m_kMoveCurveName":"charge"}}
        }))
        .unwrap(),
    )
    .unwrap();
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        root.join("data"),
    ))));
}

fn install_whale_push_skill(fixture: &mut Fixture, curve: &str) {
    install_whale_rotation_skill(fixture);
    let root = fixture.cleanup.0.clone();
    let skill_path = root.join("data/config/SkillConfig.json");
    let mut skills: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&skill_path).unwrap()).unwrap();
    skills["6100001"]["_iRelease"] = serde_json::json!(2);
    skills["6100001"]["_iRangeType"] = serde_json::json!(2);
    skills["6100001"]["_iTargetMax"] = serde_json::json!(10);
    skills["6100001"]["_kRange"] = serde_json::json!([2400]);
    skills["6100001"]["_kDamageParam1"] = serde_json::json!([10000]);
    std::fs::write(skill_path, serde_json::to_vec(&skills).unwrap()).unwrap();
    std::fs::write(
        root.join("data/skills/Lua_Config_EffectData.json"),
        serde_json::to_vec(&serde_json::json!({
            "90000100":{"m_kPoint":{"m_bMovement":true,"m_iMovementTime":600,"m_kMoveCurveName":curve}}
        }))
        .unwrap(),
    )
    .unwrap();
    let buff_path = root.join("data/config/BuffConfig.json");
    let mut buffs: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&buff_path).unwrap()).unwrap();
    buffs["6100301"] = serde_json::json!({
        "_iID":6100301,"_iBuffID":6100301,"_iType":1,"_iTime":60000,"_kBuffCategory":[19]
    });
    std::fs::write(buff_path, serde_json::to_vec(&buffs).unwrap()).unwrap();
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        root.join("data"),
    ))));
}

fn install_whale_knockback_skill(fixture: &mut Fixture) {
    install_whale_push_skill(fixture, "击退");
}

fn install_whale_pull_skill(fixture: &mut Fixture) {
    install_whale_push_skill(fixture, "勾");
}

fn whale_open_forward_line(
    nav: &ro3_data::nav::NavGrid,
    near: [f32; 3],
    distance: f32,
) -> [f32; 3] {
    for radius in 0..=40 {
        for dx in -radius..=radius {
            for dz in -radius..=radius {
                let x = near[0] + dx as f32;
                let z = near[2] + dz as f32;
                if let Some(y) = nav.walk_height(x, z, near[1]) {
                    if nav.can_walk(x, y, z, x, z + distance) {
                        return [x, y, z];
                    }
                }
            }
        }
    }
    panic!("no open forward nav line near {near:?}");
}

async fn whale_effect_fixture(install: fn(&mut Fixture)) -> (Fixture, i64, i64, i64, [f32; 3]) {
    let mut fixture = whale_fixture().await;
    install(&mut fixture);
    let run_id = enter_whale(&mut fixture).await;
    let boss = whale_boss_uid(&fixture, run_id);
    let leader = fixture.leader_id();
    let boss_pos = fixture.state.monsters[&boss].pos;
    fixture.state.clock = Arc::new(crate::clock::ManualClock::from_system());
    let now = fixture.state.now_ms() as i64;
    {
        let unit = fixture.state.monsters.get_mut(&boss).unwrap();
        unit.target = Some(leader);
        unit.scripted_idle = true;
        unit.busy_until_ms = 0;
        unit.next_swing_ms = u64::MAX;
        unit.boss_skills = None;
        let rotation = unit.boss_rotation.as_mut().unwrap();
        assert_eq!(rotation.runtime.book.skills.len(), 1);
        rotation.runtime.engaged = true;
        rotation.runtime.ready_ms.fill(now);
    }
    {
        let role = fixture
            .state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap();
        role.scene = 3011108;
        role.instance_id = run_id;
        role.scene_loading = false;
        role.dead = false;
        role.hp = 100_000;
        set_property(&mut role.properties, attr::HP, 100_000);
        role.pos = [boss_pos[0], boss_pos[1], boss_pos[2] + 4.0];
    }
    fixture.state.scenes.entry(3011108).or_default().insert(1);
    fixture.state.sync_aoi(1, false);
    let _ = outputs(&mut fixture.leader_frames);
    (fixture, run_id, boss, leader, boss_pos)
}

#[tokio::test]
async fn whale_boss_server_warnings_follow_eruptions_and_stop_with_the_cast() {
    let (mut fixture, _run_id, boss, leader, boss_pos) =
        whale_effect_fixture(install_whale_warning_skill).await;
    let now = fixture.state.now_ms();
    fixture.state.tick_monsters().await;
    let pending = fixture.state.monsters[&boss].pending_boss_warnings.clone();
    assert_eq!(pending.len(), 2);
    assert_eq!(pending[0].at_ms, now + 1_000);
    assert_eq!(pending[1].at_ms, now + 3_000);
    assert_eq!(pending[0].effect, 90000100);
    assert_eq!(pending[1].effect, 90000101);
    assert_eq!(pending[0].target, leader);
    assert_eq!(pending[0].pos, boss_pos);
    assert_eq!(pending[0].angle, 0.0);
    assert_eq!(pending[1].angle, 240.0);

    for hit in &mut fixture
        .state
        .monsters
        .get_mut(&boss)
        .unwrap()
        .pending_boss_hits
    {
        hit.at_ms = u64::MAX;
    }
    fixture
        .state
        .monsters
        .get_mut(&boss)
        .unwrap()
        .pending_boss_warnings[0]
        .at_ms = 0;
    fixture.state.tick_monsters().await;
    let warning: ro3_proto::romsg::SkillEffectDisplayNotify = response(
        &outputs(&mut fixture.leader_frames),
        msg_id::SKILL_EFFECT_DISPLAY_NOTIFY,
    );
    assert_eq!(warning.source_id, boss);
    assert_eq!(warning.master_id, boss);
    assert_eq!(warning.target_id, leader);
    assert_eq!(warning.effect_id, 90000100);
    assert_eq!(warning.effect_type, 6);
    assert_eq!(warning.skill_id, 6100001);
    assert_eq!(warning.target_pos.unwrap().z, boss_pos[2]);
    assert_eq!(warning.angle, 0.0);

    let unit = fixture.state.monsters.get_mut(&boss).unwrap();
    unit.pending_boss_warnings[0].at_ms = 0;
    unit.control.forbidden |= forbidden_mask(4);
    fixture.state.tick_monsters().await;
    assert!(fixture.state.monsters[&boss]
        .pending_boss_warnings
        .is_empty());
    assert!(outputs(&mut fixture.leader_frames)
        .iter()
        .all(|(id, _)| *id != msg_id::SKILL_EFFECT_DISPLAY_NOTIFY));

    let unit = fixture.state.monsters.get_mut(&boss).unwrap();
    unit.control.forbidden &= !forbidden_mask(4);
    unit.pending_boss_warnings.push(pending[1]);
    unit.target = None;
    fixture.state.tick_monsters().await;
    assert!(fixture.state.monsters[&boss]
        .pending_boss_warnings
        .is_empty());
    assert!(outputs(&mut fixture.leader_frames)
        .iter()
        .all(|(id, _)| *id != msg_id::SKILL_EFFECT_DISPLAY_NOTIFY));

    fixture
        .state
        .monsters
        .get_mut(&boss)
        .unwrap()
        .pending_boss_warnings
        .push(pending[0]);
    fixture.state.kill_monster(boss, fixture.state.now_ms());
    assert!(fixture
        .state
        .monsters
        .get(&boss)
        .is_none_or(|unit| unit.pending_boss_warnings.is_empty()));
}

#[tokio::test]
async fn whale_boss_silence_prevents_invisible_casts_and_cooldown_consumption() {
    let (mut fixture, _run_id, boss, _leader, _center) =
        whale_effect_fixture(install_whale_warning_skill).await;
    let ready = fixture.state.monsters[&boss]
        .boss_rotation
        .as_ref()
        .unwrap()
        .runtime
        .ready_ms
        .clone();
    let serial = fixture.state.monsters[&boss]
        .boss_rotation
        .as_ref()
        .unwrap()
        .runtime
        .cast_serial;
    fixture
        .state
        .monsters
        .get_mut(&boss)
        .unwrap()
        .control
        .forbidden |= forbidden_mask(4);
    fixture.state.tick_monsters().await;
    let unit = &fixture.state.monsters[&boss];
    assert_eq!(unit.busy_until_ms, 0);
    assert!(unit.pending_boss_hits.is_empty());
    assert!(unit.pending_boss_warnings.is_empty());
    assert_eq!(unit.boss_rotation.as_ref().unwrap().runtime.ready_ms, ready);
    assert_eq!(
        unit.boss_rotation.as_ref().unwrap().runtime.cast_serial,
        serial
    );
    assert!(outputs(&mut fixture.leader_frames)
        .iter()
        .all(|(id, _)| *id != msg_id::USE_IN_SKILL));

    fixture
        .state
        .monsters
        .get_mut(&boss)
        .unwrap()
        .control
        .forbidden &= !forbidden_mask(4);
    fixture.state.tick_monsters().await;
    assert_eq!(fixture.state.monsters[&boss].pending_boss_hits.len(), 2);
    assert_eq!(fixture.state.monsters[&boss].pending_boss_warnings.len(), 2);
    let show: ro3_proto::romsg::UseInSkillInfo =
        response(&outputs(&mut fixture.leader_frames), msg_id::USE_IN_SKILL);
    assert_eq!(show.skill_id, 6100001);
}

#[tokio::test]
async fn whale_boss_effective_chant_shifts_warnings_hits_and_busy_time() {
    let (mut fixture, _run_id, boss, _leader, _center) =
        whale_effect_fixture(install_whale_chant_skill).await;
    let now = fixture.state.now_ms();
    fixture
        .state
        .monsters
        .get_mut(&boss)
        .unwrap()
        .buffs
        .push(ActiveBuff {
            guid: 1,
            config_id: 6100300,
            expire_ms: now + 60_000,
            duration_ms: 60_000,
            pile: 1,
            source_id: boss,
            shield: 0,
            state: 0,
            periodic_source: None,
            cooked_food_attribute: None,
            next_periodic_ms: 0,
        });
    let skill = fixture.state.monsters[&boss]
        .boss_rotation
        .as_ref()
        .unwrap()
        .runtime
        .book
        .skills[0]
        .clone();
    assert_eq!(skill.chant_ms, 1_000);
    fixture.state.tick_monsters().await;
    let show: ro3_proto::romsg::UseInSkillInfo =
        response(&outputs(&mut fixture.leader_frames), msg_id::USE_IN_SKILL);
    assert_eq!(show.chant_ms, 500);
    let unit = &fixture.state.monsters[&boss];
    assert_eq!(unit.busy_until_ms, now + 5_500);
    let rotation_busy = unit.boss_rotation.as_ref().unwrap().runtime.busy_until_ms;
    assert_eq!(rotation_busy, now as i64 + 5_500);
    assert_eq!(
        unit.pending_boss_warnings[0].at_ms,
        now + 1_500,
        "warning at {}, now {now}, base {:?}",
        unit.pending_boss_warnings[0].at_ms,
        skill.ground_warnings
    );
    assert_eq!(unit.pending_boss_hits[0].at_ms, now + 2_000);
}

#[tokio::test]
async fn whale_boss_charge_moves_before_the_show_and_captures_the_new_origin() {
    let (mut fixture, _run_id, boss, leader, _start) =
        whale_effect_fixture(install_whale_charge_skill).await;
    let nav = fixture.state.world_data.map(3011108).nav.clone().unwrap();
    let near = nav.nearest_walkable(110.0, 100.0, 0.0, 100).unwrap();
    let walk_from = whale_open_forward_line(&nav, near, 2.5);
    let segment_from = [walk_from[0] - 5.0, walk_from[1], walk_from[2]];
    fixture.state.monsters.get_mut(&boss).unwrap().pos = segment_from;
    let now = fixture.state.now_ms();
    fixture.state.monsters.get_mut(&boss).unwrap().moving = Some(WalkSegment {
        from: segment_from,
        to: [walk_from[0] + 5.0, walk_from[1], walk_from[2]],
        start_ms: now - 5_000,
        end_ms: now + 5_000,
        speed: 1.0,
    });
    let start = walk_from;
    assert_eq!(fixture.state.monsters[&boss].target, Some(leader));
    fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .pos = [start[0], start[1], start[2] + 4.0];
    fixture.state.tick_monsters().await;
    let frames = outputs(&mut fixture.leader_frames);
    let moved: ro3_proto::romsg::SkillStartMoveNotify = response(&frames, msg_id::SKILL_START_MOVE);
    assert_eq!(fixture.state.monsters[&boss].pending_boss_hits.len(), 2);
    let end = fixture.state.monsters[&boss].pos;
    assert!(
        (start[2] + 2.5 - end[2]).abs() <= 0.001,
        "start {start:?}, packet {:?}, end {end:?}, target {:?}",
        moved.start_pos,
        fixture.state.sessions[&1].role.as_ref().unwrap().pos
    );
    assert_eq!(end[0], start[0]);
    assert_eq!(fixture.state.monsters[&boss].face, 0.0);
    assert_eq!(fixture.state.monsters[&boss].busy_until_ms, now + 5_450);
    assert_eq!(
        fixture.state.monsters[&boss].pending_boss_hits[0].center,
        end
    );
    assert_eq!(moved.entity_id, boss as u64);
    assert_eq!(moved.start_pos.unwrap().z, start[2]);
    assert!((moved.end_pos.unwrap().z - end[2]).abs() <= 0.001);
    assert_eq!(moved.effect_id, 90000100);
    assert_eq!(moved.skill_config_id, 6100001);
    assert_eq!(moved.move_type, 1);
    assert_eq!(moved.move_time_ms, 450);
    let show: ro3_proto::romsg::UseInSkillInfo = response(&frames, msg_id::USE_IN_SKILL);
    assert_eq!(show.target_id, leader);
    assert_eq!(show.target_pos.unwrap().z, start[2] + 4.0);
    let move_index = frames
        .iter()
        .position(|(id, _)| *id == msg_id::SKILL_START_MOVE)
        .unwrap();
    let show_index = frames
        .iter()
        .position(|(id, _)| *id == msg_id::USE_IN_SKILL)
        .unwrap();
    let stop_index = frames
        .iter()
        .position(|(id, _)| *id == msg_id::MOVEMENT_CHANGE)
        .unwrap();
    let stop: ro3_proto::romsg::MovementChangeNtf =
        ro3_proto::romsg::MovementChangeNtf::decode(frames[stop_index].1.as_slice()).unwrap();
    assert_eq!(stop.movement_info.unwrap().pos.unwrap().z, start[2]);
    assert!(stop_index < move_index && move_index < show_index);
}

#[tokio::test]
async fn whale_boss_knockback_moves_victims_and_respects_displacement_immunity() {
    let (mut fixture, run_id, boss, leader, _center) =
        whale_effect_fixture(install_whale_knockback_skill).await;
    let nav = fixture.state.world_data.map(3011108).nav.clone().unwrap();
    let near = nav.nearest_walkable(110.0, 100.0, 0.0, 100).unwrap();
    let center = whale_open_forward_line(&nav, near, 11.0);
    fixture.state.monsters.get_mut(&boss).unwrap().pos = center;
    let member = fixture.state.sessions[&2].role.as_ref().unwrap().row.id;
    for (session_id, distance) in [(1, 4.0), (2, 8.0)] {
        let role = fixture
            .state
            .sessions
            .get_mut(&session_id)
            .unwrap()
            .role
            .as_mut()
            .unwrap();
        role.scene = 3011108;
        role.instance_id = run_id;
        role.scene_loading = false;
        role.dead = false;
        role.hp = 100_000;
        set_property(&mut role.properties, attr::HP, 100_000);
        role.pos = [center[0], center[1], center[2] + distance];
        fixture
            .state
            .scenes
            .entry(3011108)
            .or_default()
            .insert(session_id);
        fixture.state.sync_aoi(session_id, false);
    }
    let now = fixture.state.now_ms();
    fixture
        .state
        .sessions
        .get_mut(&2)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .buffs
        .push(ActiveBuff {
            guid: 2,
            config_id: 6100301,
            expire_ms: now + 60_000,
            duration_ms: 60_000,
            pile: 1,
            source_id: member,
            shield: 0,
            state: 0,
            periodic_source: None,
            cooked_food_attribute: None,
            next_periodic_ms: 0,
        });
    fixture.state.tick_monsters().await;
    fixture
        .state
        .monsters
        .get_mut(&boss)
        .unwrap()
        .pending_boss_hits[0]
        .at_ms = 0;
    fixture.state.tick_monsters().await;
    assert!(
        (fixture.state.sessions[&1].role.as_ref().unwrap().pos[2] - center[2] - 7.0).abs() <= 0.001
    );
    assert!(
        (fixture.state.sessions[&2].role.as_ref().unwrap().pos[2] - center[2] - 8.0).abs() <= 0.001
    );
    assert!(fixture.state.sessions[&1].role.as_ref().unwrap().hp < 100_000);
    assert!(fixture.state.sessions[&2].role.as_ref().unwrap().hp < 100_000);
    let leader_frames = outputs(&mut fixture.leader_frames);
    let leader_move: ro3_proto::romsg::SkillStartMoveNotify =
        response(&leader_frames, msg_id::SKILL_START_MOVE);
    assert_eq!(leader_move.entity_id, leader as u64);
    assert_eq!(leader_move.move_type, 2);
    assert_eq!(leader_move.effect_id, 90000100);
    assert_eq!(leader_move.move_time_ms, 600);
    assert!((leader_move.start_pos.unwrap().z - center[2] - 4.0).abs() <= 0.001);
    assert!((leader_move.end_pos.unwrap().z - center[2] - 7.0).abs() <= 0.001);
    let late_walk = ro3_proto::romsg::WalkReq {
        pos: Some(ro3_proto::romsg::Vec3 {
            x: center[0],
            y: center[1],
            z: center[2] + 4.0,
        }),
        dir: 0.0,
        b_stop: true,
        face: 0.0,
        speed_rate: 0.0,
    };
    fixture.state.walk(1, &late_walk.encode_to_vec());
    assert!(
        (fixture.state.sessions[&1].role.as_ref().unwrap().pos[2] - center[2] - 7.0).abs() <= 0.001
    );
    let member_frames = outputs(&mut fixture.member_frames);
    assert!(member_frames.iter().any(|(id, body)| {
        if *id != msg_id::SKILL_START_MOVE {
            return false;
        }
        ro3_proto::romsg::SkillStartMoveNotify::decode(body.as_slice())
            .is_ok_and(|moved| moved.entity_id == leader as u64)
    }));
    assert!(!member_frames.iter().any(|(id, body)| {
        if *id != msg_id::SKILL_START_MOVE {
            return false;
        }
        ro3_proto::romsg::SkillStartMoveNotify::decode(body.as_slice())
            .is_ok_and(|moved| moved.entity_id == member as u64)
    }));
}

#[tokio::test]
async fn whale_boss_pull_stops_one_metre_in_front_of_the_boss() {
    let (mut fixture, _run_id, boss, _leader, _center) =
        whale_effect_fixture(install_whale_pull_skill).await;
    let nav = fixture.state.world_data.map(3011108).nav.clone().unwrap();
    let near = nav.nearest_walkable(110.0, 100.0, 0.0, 100).unwrap();
    let center = whale_open_forward_line(&nav, near, 4.0);
    fixture.state.monsters.get_mut(&boss).unwrap().pos = center;
    fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .pos = [center[0], center[1], center[2] + 4.0];
    fixture.state.tick_monsters().await;
    fixture
        .state
        .monsters
        .get_mut(&boss)
        .unwrap()
        .pending_boss_hits[0]
        .at_ms = 0;
    fixture.state.tick_monsters().await;
    assert!(
        (fixture.state.sessions[&1].role.as_ref().unwrap().pos[2] - center[2] - 1.0).abs() <= 0.001
    );
    let moved: ro3_proto::romsg::SkillStartMoveNotify = response(
        &outputs(&mut fixture.leader_frames),
        msg_id::SKILL_START_MOVE,
    );
    assert_eq!(moved.move_type, 2);
    assert!((moved.start_pos.unwrap().z - center[2] - 4.0).abs() <= 0.001);
    assert!((moved.end_pos.unwrap().z - center[2] - 1.0).abs() <= 0.001);
}

#[tokio::test]
async fn whale_boss_ringed_waves_hit_only_their_marked_annulus() {
    let (mut fixture, run_id, boss, _leader, center) =
        whale_effect_fixture(install_whale_ring_skill).await;
    let member = fixture.state.sessions[&2].role.as_ref().unwrap().row.id;
    let observer_id = member + 1_000_000;
    let (observer_tx, _observer_frames) = mpsc::channel(128);
    let mut observer = fixture.state.sessions[&2].clone();
    observer.id = 3;
    observer.account = "challenge-ring-observer".into();
    observer.channel = ChannelHandle::test_channel(observer_tx);
    observer.role.as_mut().unwrap().row.id = observer_id;
    fixture.state.sessions.insert(3, observer);
    fixture.state.role_owner.insert(observer_id, 3);
    for (session_id, distance) in [(1, 4.0), (2, 12.0), (3, 20.0)] {
        let role = fixture
            .state
            .sessions
            .get_mut(&session_id)
            .unwrap()
            .role
            .as_mut()
            .unwrap();
        role.scene = 3011108;
        role.instance_id = run_id;
        role.scene_loading = false;
        role.dead = false;
        role.hp = 100_000;
        set_property(&mut role.properties, attr::HP, 100_000);
        role.pos = [center[0], center[1], center[2] + distance];
        fixture
            .state
            .scenes
            .entry(3011108)
            .or_default()
            .insert(session_id);
        fixture.state.sync_aoi(session_id, false);
    }

    fixture.state.tick_monsters().await;
    let unit = fixture.state.monsters[&boss].clone();
    assert!(unit.pending_boss_warnings.is_empty());
    assert_eq!(unit.pending_boss_hits.len(), 3);
    assert_eq!(
        unit.pending_boss_hits
            .iter()
            .map(|hit| hit.ring.unwrap())
            .collect::<Vec<_>>(),
        vec![
            ro3_data::boss_skill_effects::BossHitRing {
                inner: 0.0,
                outer: 8.0
            },
            ro3_data::boss_skill_effects::BossHitRing {
                inner: 8.0,
                outer: 16.0
            },
            ro3_data::boss_skill_effects::BossHitRing {
                inner: 16.0,
                outer: 24.0
            },
        ]
    );
    for (index, damaged) in [(0, 1), (1, 2), (2, 3)] {
        for session_id in [1, 2, 3] {
            let role = fixture
                .state
                .sessions
                .get_mut(&session_id)
                .unwrap()
                .role
                .as_mut()
                .unwrap();
            role.hp = 100_000;
            role.dead = false;
            set_property(&mut role.properties, attr::HP, 100_000);
        }
        fixture
            .state
            .monsters
            .get_mut(&boss)
            .unwrap()
            .pending_boss_hits[0]
            .at_ms = 0;
        fixture.state.tick_monsters().await;
        for session_id in [1, 2, 3] {
            let hp = fixture.state.sessions[&session_id]
                .role
                .as_ref()
                .unwrap()
                .hp;
            if session_id == damaged {
                assert!(hp < 100_000, "wave {index} missed session {session_id}");
            } else {
                assert_eq!(hp, 100_000, "wave {index} hit session {session_id}");
            }
        }
    }
    assert!(fixture.state.monsters[&boss].pending_boss_hits.is_empty());
}

fn install_melody_harp_data(fixture: &mut Fixture) {
    let root = fixture.cleanup.0.clone();
    let skill_path = root.join("data/config/SkillConfig.json");
    let mut skills: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&skill_path).unwrap()).unwrap();
    for (id, mode) in [(4122201, 0), (4122202, 1)] {
        skills[id.to_string()] = serde_json::json!({
            "_iID":id,"_iBasicType":1,"_iIsNormalAtk":0,"_iSkillID":41222,
            "_iMode":mode,"_iDmgType":1,"_iRangeType":2,"_iRelease":2,
            "_iDistanceMax":1000,"_kDamageParam1":[200000]
        });
    }
    skills["6001001"] = serde_json::json!({
        "_iID":6001001,"_iCD":35000,"_iActionTime":1000,"_iScriptShow":60081,
        "_iDmgType":1,"_iRangeType":2,"_iRelease":2,"_iTargetMax":10,
        "_kDamageParam1":[140800],"_kScriptLogic":"S01_gve01_skill01"
    });
    skills["6008001"] = serde_json::json!({
        "_iID":6008001,"_iCD":1000,"_iActionTime":30266,"_iScriptShow":60080,
        "_iDmgType":1,"_iRangeType":2,"_iRelease":1,"_iTargetMax":10,
        "_kRange":[0],"_kDamageParam1":[140800],
        "_kScriptLogic":"S01_gve01_skill08_1_2"
    });
    std::fs::write(skill_path, serde_json::to_vec(&skills).unwrap()).unwrap();
    std::fs::create_dir_all(root.join("data/skills")).unwrap();
    std::fs::write(
        root.join("data/skills/skill_60080.json"),
        serde_json::to_vec(&serde_json::json!({
            "60080":{"m_kAtkPoints":[0.25,0.75],"m_kState":{"Time":[0.0,0.0,30.0]}}
        }))
        .unwrap(),
    )
    .unwrap();
    for (name, value) in [
        (
            "BuffConfig.json",
            serde_json::json!({
                "6000001":{"_iID":6000001,"_iBuffID":60000,"_iTime":600000,"_iSceneClear":1},
                "6000501":{"_iID":6000501,"_iBuffID":60005,"_iTime":1000,"_iSceneClear":1}
            }),
        ),
        (
            "TransformConfig.json",
            serde_json::json!({"12":{"_iID":12,"_kTransformBaseSkill":[[1,4122201]]}}),
        ),
    ] {
        std::fs::write(
            root.join("data/config").join(name),
            serde_json::to_vec(&value).unwrap(),
        )
        .unwrap();
    }
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        root.join("data"),
    ))));
}

fn install_melody_p2_data(fixture: &mut Fixture) {
    let root = fixture.cleanup.0.clone();
    let npc_path = root.join("data/config/NPCConfig.json");
    let mut npcs: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&npc_path).unwrap()).unwrap();
    for (npc, attribute, hidden) in [
        (6_000_003, 9002, 1),
        (6_000_007, 9002, 1),
        (6_000_040, 9002, 0),
        (6_000_043, 9002, 1),
    ] {
        npcs[npc.to_string()] = serde_json::json!({
            "_iID":npc,"_iNPCType":if npc == 6_000_003 || npc == 6_000_007 {10} else {1},
            "_iNPCSubType":6,"_iLevel":5,"_iAttribute":attribute,"_iAI":25000009,
            "_iCamp":2,"_iNoSelected":hidden,"_iElement":3,"_iRace":1,"_iSize":1,
            "_iAISpecial":if npc == 6_000_043 {"Kun_GVE"} else {""},
            "_kSkills":if npc == 6_000_040 {vec![6003300]} else {Vec::<i32>::new()}
        });
    }
    std::fs::write(npc_path, serde_json::to_vec(&npcs).unwrap()).unwrap();
    let attribute_path = root.join("data/config/AttriMonsterConfig.json");
    let mut attributes: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&attribute_path).unwrap()).unwrap();
    attributes["9002"] = serde_json::json!({"_iID":9002,"_kAttri":[[101,100000],[103,100]]});
    std::fs::write(attribute_path, serde_json::to_vec(&attributes).unwrap()).unwrap();
    let skill_path = root.join("data/config/SkillConfig.json");
    let mut skills: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&skill_path).unwrap()).unwrap();
    for (skill, show, action, logic, damage) in [
        (6_002_000, 60020, 7333, "S01_gve01_skill02_1", 277300),
        (6_002_200, 60022, 6333, "S01_gve01_skill02_3", 300000),
        (6_023_000, 60230, 12000, "S01_gve01kun_skill03_1", 256000),
        (6_024_000, 60240, 28500, "S01_gve01kun_skill04_1", 192000),
        (6_024_100, 60240, 28500, "S01_gve01kun_skill04_1", 192000),
        (6_008_100, 60080, 30266, "S01_gve01_skill08_2", 140800),
        (6_003_300, 60033, 4800, "S01_gve01_skill03_4", 100000),
    ] {
        skills[skill.to_string()] = serde_json::json!({
            "_iID":skill,"_iCD":1000,"_iActionTime":action,"_iScriptShow":show,
            "_iDmgType":1,"_iRangeType":2,"_iRelease":2,"_iTargetMax":10,
            "_kDamageParam1":[damage],"_kScriptLogic":logic
        });
    }
    std::fs::write(skill_path, serde_json::to_vec(&skills).unwrap()).unwrap();
    std::fs::write(
        root.join("data/config/NpcLevelPointRespawnConfig.json"),
        serde_json::to_vec(&serde_json::json!({
            "6000019":{"_iId":6000019,"_iLevel":1,"_iMapid":3011130,"_iNpcid":6000041,"_iRespawnpointid":19},
            "6000020":{"_iId":6000020,"_iLevel":1,"_iMapid":3011130,"_iNpcid":6000043,"_iRespawnpointid":20},
            "6000027":{"_iId":6000027,"_iLevel":1,"_iMapid":3011130,"_iNpcid":6000040,"_iRespawnpointid":27},
            "6000028":{"_iId":6000028,"_iLevel":1,"_iMapid":3011130,"_iNpcid":6000040,"_iRespawnpointid":28},
            "6000029":{"_iId":6000029,"_iLevel":1,"_iMapid":3011130,"_iNpcid":6000040,"_iRespawnpointid":29}
        }))
        .unwrap(),
    )
    .unwrap();
    let scene_path = root.join("data/sceneeditor/map_gc.json");
    let mut scene: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&scene_path).unwrap()).unwrap();
    let mut points = scene["m_kAllPoints"].as_object().unwrap().clone();
    for point in [
        19, 20, 21, 22, 23, 24, 25, 27, 28, 29, 71, 72, 73, 74, 78, 79,
    ] {
        points.insert(
            point.to_string(),
            serde_json::json!({
                "position":{"x":160.0 + point as f64,"y":0.0,"z":192.0 + point as f64},
                "direction":0.0,"monsterType":0
            }),
        );
    }
    scene["m_kAllPoints"] = serde_json::Value::Object(points);
    std::fs::write(scene_path, serde_json::to_vec(&scene).unwrap()).unwrap();
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        root.join("data"),
    ))));
}

async fn melody_p2_fixture() -> (Fixture, i64, i64) {
    let (mut fixture, run_id, boss) = melody_fixture().await;
    install_melody_p2_data(&mut fixture);
    let template = fixture.state.monsters[&boss].template.clone();
    let book = ro3_data::boss_skills::BossSkillSets::new(
        fixture.state.world_data.data(),
        Default::default(),
    )
    .for_npc(
        i64::from(template.npc_id),
        i64::from(template.normal_attack),
    )
    .unwrap();
    let rotation = crate::boss_skills::BossRotation::new(
        book.clone(),
        Default::default(),
        fixture.state.world_data.data(),
    )
    .unwrap();
    fixture.state.monsters.get_mut(&boss).unwrap().boss_rotation = Some(rotation);
    fixture.state.monsters.get_mut(&boss).unwrap().boss_skills = Some(
        crate::boss_skills::BossPhaseOpener::new(book, Default::default()),
    );
    fixture.state.begin_guild_challenge_melody_encounter(run_id);
    for session_id in [1, 2] {
        let role = fixture
            .state
            .sessions
            .get_mut(&session_id)
            .unwrap()
            .role
            .as_mut()
            .unwrap();
        role.pos = [160.0 + session_id as f32, 0.0, 192.0];
        role.hp = 100_000;
        set_property(&mut role.properties, attr::HP, 100_000);
        set_property(&mut role.properties, attr::MAX_HP, 100_000);
    }
    (fixture, run_id, boss)
}

#[tokio::test]
async fn melody_water_wall_spawns_invulnerable_almagia_and_opens_lope_before_launch() {
    let (mut fixture, run_id, boss) = melody_p2_fixture().await;
    fixture.state.play_guild_challenge_melody_step(
        run_id,
        super::guild_challenge_melody_units::MelodyStep::WaterWall,
    );
    fixture.state.tick_guild_challenge_melody_encounter(run_id);
    let runtime = fixture
        .state
        .melody_encounters
        .get(&run_id)
        .unwrap()
        .clone();
    assert_eq!(runtime.shadows.len(), 3);
    assert_eq!(runtime.almagias.len(), 1);
    let almagia = *runtime.almagias.iter().next().unwrap();
    assert!(fixture.state.melody_almagia(run_id, almagia));
    assert_eq!(
        fixture
            .state
            .guild_challenge_damage(run_id, almagia, i64::MAX),
        0
    );
    assert!(fixture.state.guild_challenge_blocks_death(run_id, almagia));
    assert!(!fixture.state.melody_lope_form.contains(&1));
    let pending = runtime.waves.pending.len();
    assert!(pending > 0);
    let lope_at = runtime
        .waves
        .pending
        .iter()
        .find_map(|(at_ms, wave)| match wave {
            super::guild_challenge_melody_bullets::MelodyWave::WallLope { .. } => Some(*at_ms),
            _ => None,
        })
        .unwrap();
    let now = lope_at.saturating_sub(1);
    fixture
        .state
        .melody_encounters
        .get_mut(&run_id)
        .unwrap()
        .waves
        .pending
        .retain(|(at_ms, _)| *at_ms > now);
    fixture.state.tick_guild_challenge_melody_encounter(run_id);
    fixture.state.tick_guild_challenge_melody_waves();
    assert!(!fixture.state.melody_lope_form.contains(&1));
    let lope_wave = runtime
        .waves
        .pending
        .iter()
        .find_map(|(_, wave)| match wave {
            super::guild_challenge_melody_bullets::MelodyWave::WallLope {
                run_id: wave_run_id,
                duration_ms,
                ..
            } => Some((
                super::guild_challenge_melody_bullets::MelodyWave::WallLope {
                    run_id: *wave_run_id,
                    duration_ms: *duration_ms,
                },
                *duration_ms,
            )),
            _ => None,
        });
    let (lope_wave, duration_ms) = lope_wave.unwrap();
    fixture.state.remove_guild_challenge_melody_unit(almagia);
    fixture
        .state
        .melody_encounters
        .get_mut(&run_id)
        .unwrap()
        .waves
        .pending = vec![(0, lope_wave)];
    let before_ms = crate::now_ms();
    fixture.state.tick_guild_challenge_melody_waves();
    let after_ms = crate::now_ms();
    assert!(fixture.state.melody_lope_form.contains(&1));
    let lope_until_ms = fixture.state.melody_runs[&run_id].lope_until_ms;
    assert!(lope_until_ms >= before_ms + duration_ms);
    assert!(lope_until_ms <= after_ms + duration_ms);
    let _ = boss;
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn melody_harp_retries_do_not_extend_almagia_lifetime() {
    let (mut fixture, run_id, boss) = melody_p2_fixture().await;
    let now = crate::now_ms();
    let runtime = &mut fixture.state.melody_encounters.get_mut(&run_id).unwrap();
    runtime.next_tick_ms = now;
    fixture.state.play_guild_challenge_melody_step(
        run_id,
        super::guild_challenge_melody_units::MelodyStep::Shadows,
    );
    fixture.state.play_guild_challenge_melody_step(
        run_id,
        super::guild_challenge_melody_units::MelodyStep::Harp,
    );
    let almagia = *fixture.state.melody_encounters[&run_id]
        .almagias
        .iter()
        .next()
        .unwrap();
    let leave = fixture.state.melody_encounters[&run_id].almagia_leave_ms[&almagia];
    let later = leave.saturating_add(60_000);
    fixture
        .state
        .melody_encounters
        .get_mut(&run_id)
        .unwrap()
        .next_tick_ms = later;
    fixture.state.play_guild_challenge_melody_step(
        run_id,
        super::guild_challenge_melody_units::MelodyStep::Harp,
    );
    assert_eq!(
        fixture.state.melody_encounters[&run_id].almagia_leave_ms[&almagia],
        leave
    );
    fixture
        .state
        .melody_encounters
        .get_mut(&run_id)
        .unwrap()
        .almagia_leave_ms
        .insert(almagia, crate::now_ms());
    fixture
        .state
        .melody_encounters
        .get_mut(&run_id)
        .unwrap()
        .next_tick_ms = 0;
    fixture.state.tick_guild_challenge_melody_encounter(run_id);
    assert!(!fixture.state.monsters.contains_key(&almagia));
    let _ = boss;
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn melody_final_harp_uses_second_row_without_first_harp_prompt() {
    let (mut fixture, run_id, boss) = melody_p2_fixture().await;
    let max_hp = fixture.state.monsters[&boss].template.max_hp;
    let hp = super::guild_challenge_melody::hp_at(max_hp, 1_500);
    fixture.state.monsters.get_mut(&boss).unwrap().hp = hp;
    fixture.state.melody_runs.get_mut(&run_id).unwrap().next = 5;
    fixture
        .state
        .melody_runs
        .get_mut(&run_id)
        .unwrap()
        .guard_triggered
        .set(true);
    fixture
        .state
        .melody_runs
        .get_mut(&run_id)
        .unwrap()
        .hold_until_ms = 0;
    fixture
        .state
        .melody_runs
        .get_mut(&run_id)
        .unwrap()
        .harp_started = true;
    fixture
        .state
        .melody_runs
        .get_mut(&run_id)
        .unwrap()
        .harp_skill_id = 6008001;
    outputs(&mut fixture.leader_frames);
    outputs(&mut fixture.member_frames);
    fixture.state.tick_guild_challenge_melody(run_id);
    let melody = fixture.state.melody_runs[&run_id].clone();
    assert!(melody.harp_started);
    assert_eq!(melody.harp_skill_id, 6_008_100);
    assert!(melody.harp_final);
    assert!(melody.lope_until_ms > crate::now_ms());
    let frames = outputs(&mut fixture.leader_frames);
    let shows = frames
        .iter()
        .filter(|(id, _)| matches!(*id, msg_id::USE_IN_SKILL | msg_id::USE_IN_SKILL_HIGH))
        .filter_map(|(_, body)| ro3_proto::romsg::UseInSkillInfo::decode(body.as_slice()).ok())
        .collect::<Vec<_>>();
    assert!(shows.iter().any(|show| show.skill_id == 6_008_100));
    assert!(!frames.iter().any(|(id, body)| {
        *id == scripted::SYSTEM_BOARD_CAST_MSG
            && ro3_proto::romsg::SystemBoardCastMsgNtf::decode(body.as_slice())
                .is_ok_and(|chat| chat.chat_id == super::guild_challenge_melody::CHAT_LOPE_RIPPLES)
    }));
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn melody_water_wall_survives_almagia_departure_and_cleans_up() {
    let (mut fixture, run_id, boss) = melody_p2_fixture().await;
    fixture.state.play_guild_challenge_melody_step(
        run_id,
        super::guild_challenge_melody_units::MelodyStep::WaterWall,
    );
    fixture.state.tick_guild_challenge_melody_encounter(run_id);
    let almagia = *fixture.state.melody_encounters[&run_id]
        .almagias
        .iter()
        .next()
        .unwrap();
    let pending = fixture.state.melody_encounters[&run_id]
        .waves
        .pending
        .clone();
    let launched_ms = crate::now_ms();
    for (_, wave) in pending {
        fixture.state.apply_melody_wave(wave, launched_ms);
    }
    assert_eq!(fixture.state.melody_props.len(), 5);
    assert!(fixture.state.melody_props.values().all(|prop| {
        prop.npc == 6_000_007
            && prop.source == almagia
            && prop.run_id == run_id
            && prop.scene == 3011130
            && prop.lane.half_width == 11.5
            && prop.lane.length > 0.0
    }));
    let uid = *fixture.state.melody_props.keys().next().unwrap();
    fixture.state.remove_guild_challenge_melody_unit(almagia);
    assert_eq!(fixture.state.melody_props.len(), 5);
    let remaining = fixture.state.melody_encounters[&run_id]
        .waves
        .pending
        .clone();
    assert!(!remaining.is_empty());
    for (_, wave) in remaining {
        fixture.state.apply_melody_wave(wave, launched_ms);
    }
    assert_eq!(fixture.state.melody_props.len(), 5);
    fixture.state.cleanup_guild_challenge_melody(run_id);
    assert!(!fixture.state.melody_props.contains_key(&uid));
    assert!(fixture.state.melody_props.is_empty());
    let _ = boss;
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn melody_fins_publish_type_ten_props_and_hit_once_per_volley() {
    let (mut fixture, run_id, boss) = melody_p2_fixture().await;
    let now = crate::now_ms();
    fixture.state.monsters.get_mut(&boss).unwrap().pos = [160.0, 0.0, 192.0];
    fixture.state.monsters.get_mut(&boss).unwrap().home = [160.0, 0.0, 192.0];
    fixture.state.play_melody_boss_skill(boss, 6_002_000, now);
    let runtime = fixture.state.melody_encounters.get(&run_id).unwrap();
    assert_eq!(runtime.waves.volleys.len(), 1);
    assert_eq!(runtime.waves.volleys[0].props.len(), 12);
    assert_eq!(runtime.waves.pending.len(), 24);
    let launch = runtime.waves.volleys[0].started_ms;
    let pending = runtime.waves.pending.clone();
    for (_, wave) in pending {
        fixture.state.apply_melody_wave(wave, launch);
    }
    fixture
        .state
        .melody_encounters
        .get_mut(&run_id)
        .unwrap()
        .waves
        .pending
        .clear();
    assert_eq!(fixture.state.melody_props.len(), 12);
    let uid = *fixture.state.melody_props.keys().next().unwrap();
    let prop = fixture.state.melody_props[&uid].clone();
    let entity = fixture.state.melody_prop_entity(&prop, launch);
    assert_eq!(entity.entity_type, 10);
    assert_eq!(entity.entity_template_id, 6_000_003);
    assert_eq!(entity.owner, boss);
    let leader = fixture.leader_id();
    fixture.state.melody_lope_air.clear();
    fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .pos = [160.0, 0.0, 193.5];
    fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .hp = 100_000;
    set_property(
        fixture
            .state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .properties
            .as_mut(),
        attr::HP,
        100_000,
    );
    fixture
        .state
        .melody_encounters
        .get_mut(&run_id)
        .unwrap()
        .waves
        .volleys[0]
        .started_ms = now;
    for uid in &fixture.state.melody_encounters[&run_id].waves.volleys[0].props {
        let prop = fixture.state.melody_props.get_mut(uid).unwrap();
        prop.born_ms = now;
        prop.end_ms = now.saturating_add(10_000);
    }
    fixture
        .state
        .melody_encounters
        .get_mut(&run_id)
        .unwrap()
        .waves
        .volleys[0]
        .last_tick_ms = Some(now);
    fixture.state.tick_guild_challenge_melody_waves();
    let hp_after = fixture.state.sessions[&1].role.as_ref().unwrap().hp;
    assert!(hp_after < 100_000);
    assert_eq!(
        fixture.state.melody_encounters[&run_id].waves.volleys[0]
            .struck
            .len(),
        1
    );
    fixture.state.tick_guild_challenge_melody_waves();
    assert_eq!(
        fixture.state.sessions[&1].role.as_ref().unwrap().hp,
        hp_after
    );
    assert_eq!(
        fixture.state.melody_encounters[&run_id].waves.volleys[0]
            .struck
            .len(),
        1
    );
    let _ = leader;
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn melody_water_wall_sweeps_players_once_and_respects_lope_air() {
    let (mut fixture, run_id, _boss) = melody_p2_fixture().await;
    fixture.state.play_guild_challenge_melody_step(
        run_id,
        super::guild_challenge_melody_units::MelodyStep::WaterWall,
    );
    fixture.state.tick_guild_challenge_melody_encounter(run_id);
    let pending = fixture.state.melody_encounters[&run_id]
        .waves
        .pending
        .clone();
    let now = crate::now_ms();
    for (_, wave) in pending {
        fixture.state.apply_melody_wave(wave, now);
    }
    let volley = fixture.state.melody_encounters[&run_id].waves.volleys[0].clone();
    let prop = volley
        .props
        .iter()
        .find_map(|uid| fixture.state.melody_props.get(uid).cloned())
        .unwrap();
    let born_ms = now.saturating_sub(900);
    let previous_tick = born_ms.saturating_sub(100);
    let wall =
        super::guild_challenge_melody_bullets::walls(fixture.state.world_data.as_ref(), 3011130)
            .into_iter()
            .find(|lane| lane.touches(0.0, lane.length, lane.at(lane.length * 0.5, prop.height)))
            .unwrap();
    let offset = wall.length * 0.5;
    let (dx, dz) = (wall.face.to_radians().sin(), wall.face.to_radians().cos());
    for session_id in [1, 2] {
        let role = fixture
            .state
            .sessions
            .get_mut(&session_id)
            .unwrap()
            .role
            .as_mut()
            .unwrap();
        role.pos = [wall.x + dx * offset, prop.height, wall.z + dz * offset];
        role.hp = 100_000;
        set_property(&mut role.properties, attr::HP, 100_000);
        set_property(&mut role.properties, attr::MAX_HP, 100_000);
    }
    for uid in &volley.props {
        let prop = fixture.state.melody_props.get_mut(uid).unwrap();
        prop.born_ms = born_ms;
        prop.end_ms = born_ms.saturating_add(1_000);
    }
    let runtime = fixture.state.melody_encounters.get_mut(&run_id).unwrap();
    runtime.waves.volleys[0].started_ms = born_ms;
    runtime.waves.volleys[0].last_tick_ms = Some(previous_tick);
    runtime.waves.volleys[0].end_ms = born_ms.saturating_add(1_000);
    fixture.state.melody_lope_air.clear();
    fixture
        .state
        .melody_lope_air
        .insert(2, now.saturating_add(900));
    fixture.state.tick_guild_challenge_melody_waves();
    assert!(fixture.state.sessions[&1].role.as_ref().unwrap().hp < 100_000);
    assert_eq!(
        fixture.state.sessions[&2].role.as_ref().unwrap().hp,
        100_000
    );
    assert_eq!(
        fixture.state.melody_encounters[&run_id].waves.volleys[0]
            .struck
            .len(),
        1
    );
    fixture.state.tick_guild_challenge_melody_waves();
    assert!(fixture.state.sessions[&1].role.as_ref().unwrap().hp < 100_000);
    let runtime = fixture.state.melody_encounters.get_mut(&run_id).unwrap();
    runtime.waves.volleys[0].end_ms = now.saturating_sub(1);
    for uid in &runtime.waves.volleys[0].props {
        fixture.state.melody_props.get_mut(uid).unwrap().end_ms = now.saturating_sub(1);
    }
    fixture.state.tick_guild_challenge_melody_waves();
    assert!(fixture.state.melody_props.is_empty());
    assert!(fixture.state.melody_encounters[&run_id]
        .waves
        .volleys
        .is_empty());
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn melody_vortex_uses_ring_and_airborne_lope_evasion() {
    let (mut fixture, run_id, _boss) = melody_p2_fixture().await;
    fixture.state.play_guild_challenge_melody_step(
        run_id,
        super::guild_challenge_melody_units::MelodyStep::Vortex,
    );
    fixture.state.tick_guild_challenge_melody_encounter(run_id);
    let runtime = fixture
        .state
        .melody_encounters
        .get(&run_id)
        .unwrap()
        .clone();
    assert_eq!(runtime.waves.volleys.len(), 0);
    let almagia = *runtime.almagias.iter().next().unwrap();
    let pulse = runtime
        .waves
        .pending
        .iter()
        .find_map(|(_, wave)| match wave {
            super::guild_challenge_melody_bullets::MelodyWave::VortexStrike(pulse) => {
                Some(pulse.clone())
            }
            _ => None,
        })
        .unwrap();
    let at = pulse.at;
    let leader = fixture.leader_id();
    fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .pos = [at[0] + 30.0, at[1], at[2]];
    let now = crate::now_ms();
    fixture
        .state
        .melody_lope_air
        .insert(1, crate::now_ms().saturating_add(900));
    fixture
        .state
        .melody_runs
        .get_mut(&run_id)
        .unwrap()
        .lope_until_ms = now.saturating_add(35_000);
    let hp_before = fixture.state.sessions[&1].role.as_ref().unwrap().hp;
    let pulses = runtime
        .waves
        .pending
        .iter()
        .filter(|(_, wave)| {
            matches!(
                wave,
                super::guild_challenge_melody_bullets::MelodyWave::VortexStrike(_)
            )
        })
        .count();
    assert_eq!(pulses, 5);
    for (_, wave) in runtime.waves.pending.iter().filter(|(_, wave)| {
        matches!(
            wave,
            super::guild_challenge_melody_bullets::MelodyWave::VortexStrike(_)
        )
    }) {
        fixture.state.apply_melody_wave(wave.clone(), now);
        assert_eq!(
            fixture.state.sessions[&1].role.as_ref().unwrap().hp,
            hp_before
        );
    }
    fixture
        .state
        .melody_encounters
        .get_mut(&run_id)
        .unwrap()
        .waves
        .pending
        .clear();
    fixture.state.tick_guild_challenge_melody_encounter(run_id);
    fixture.state.apply_melody_wave(
        super::guild_challenge_melody_bullets::MelodyWave::VortexStrike(pulse),
        now,
    );
    assert_eq!(
        fixture.state.sessions[&1].role.as_ref().unwrap().hp,
        hp_before
    );
    fixture.state.melody_lope_air.remove(&1);
    fixture.state.apply_melody_wave(
        super::guild_challenge_melody_bullets::MelodyWave::VortexStrike(
            super::guild_challenge_melody_bullets::VortexPulse {
                skill: 6_024_000,
                source: almagia,
                damager: _boss,
                at,
            },
        ),
        now,
    );
    assert!(fixture.state.sessions[&1].role.as_ref().unwrap().hp < hp_before);
    let _ = leader;
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn melody_shadows_deduplicate_and_do_not_satisfy_clear_or_rewards() {
    let (mut fixture, run_id, boss) = melody_p2_fixture().await;
    fixture.state.play_guild_challenge_melody_step(
        run_id,
        super::guild_challenge_melody_units::MelodyStep::Shadows,
    );
    let shadows = fixture.state.melody_encounters[&run_id]
        .shadows
        .iter()
        .copied()
        .collect::<Vec<_>>();
    assert_eq!(shadows.len(), 3);
    fixture.state.play_guild_challenge_melody_step(
        run_id,
        super::guild_challenge_melody_units::MelodyStep::Shadows,
    );
    assert_eq!(fixture.state.melody_encounters[&run_id].shadows.len(), 3);
    fixture.state.monsters.get_mut(&boss).unwrap().life = crate::MonsterLife::Dead {
        remove_at_ms: crate::now_ms() + 60_000,
    };
    fixture.state.queue_guild_challenge_kill(run_id);
    assert!(fixture
        .state
        .guild_challenge
        .pending_settlements
        .iter()
        .any(|(id, win)| *id == run_id && *win));
    let shadow = shadows[0];
    let damage = fixture
        .state
        .guild_challenge_damage(run_id, shadow, i64::MAX);
    assert_eq!(damage, i64::MAX);
    fixture.state.kill_monster(shadow, crate::now_ms());
    assert!(!fixture
        .state
        .pending_kill_rewards
        .iter()
        .any(|kill| kill.monster_uid == shadow));
    fixture.state.cleanup_guild_challenge_melody(run_id);
    assert!(fixture.state.melody_encounters.get(&run_id).is_none());
    assert!(fixture.state.monsters.get(&shadow).is_none());
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn melody_all_thresholds_play_once_and_missing_wave_data_fails_closed() {
    let (mut fixture, run_id, boss) = melody_p2_fixture().await;
    let max_hp = fixture.state.monsters[&boss].template.max_hp;
    fixture.state.melody_runs.get_mut(&run_id).unwrap().next = 7;
    fixture
        .state
        .melody_runs
        .get_mut(&run_id)
        .unwrap()
        .harp_started = true;
    fixture
        .state
        .melody_runs
        .get_mut(&run_id)
        .unwrap()
        .guard_triggered
        .set(true);
    fixture.state.monsters.get_mut(&boss).unwrap().hp =
        super::guild_challenge_melody::hp_at(max_hp, 400);
    fixture.state.tick_guild_challenge_melody(run_id);
    let played = fixture.state.melody_runs[&run_id].played_steps;
    assert_eq!(played, 0xef);
    assert_eq!(fixture.state.melody_encounters[&run_id].shadows.len(), 3);
    fixture.state.tick_guild_challenge_melody(run_id);
    assert_eq!(fixture.state.melody_runs[&run_id].played_steps, played);
    let root = fixture.cleanup.0.clone();
    let scene_path = root.join("data/sceneeditor/map_gc.json");
    let mut scene: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&scene_path).unwrap()).unwrap();
    let points = scene["m_kAllPoints"].as_object_mut().unwrap();
    for point in 21..=25 {
        points.remove(&point.to_string());
    }
    std::fs::write(scene_path, serde_json::to_vec(&scene).unwrap()).unwrap();
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        root.join("data"),
    ))));
    let empty = fixture.state.melody_encounters[&run_id].waves.volleys.len();
    let mut waves = super::guild_challenge_melody_bullets::MelodyWaveRuntime::default();
    assert!(!waves.plan_wall(
        fixture.state.world_data.as_ref(),
        3011130,
        run_id,
        0.0,
        1,
        boss,
        6_023_000,
    ));
    assert!(waves.pending.is_empty());
    assert_eq!(
        empty,
        fixture.state.melody_encounters[&run_id].waves.volleys.len()
    );
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn melody_sound_blade_shapes_cover_ring_spin_triangle_and_square() {
    let (fixture, _run_id, boss) = melody_p2_fixture().await;
    let world = fixture.state.world_data.clone();
    let origin = [160.0, 0.0, 192.0];
    let ring = super::guild_challenge_melody_bullets::volleys(
        world.as_ref(),
        3011130,
        "S01_gve01_skill02_1",
        origin,
        0.0,
    );
    assert_eq!(ring.len(), 1);
    assert_eq!(ring[0].lanes.len(), 12);
    assert!(ring[0].lanes.iter().all(|lane| lane.length == 70.0));
    let spin = super::guild_challenge_melody_bullets::volleys(
        world.as_ref(),
        3011130,
        "S01_gve01_skill02_2",
        origin,
        0.0,
    );
    assert_eq!(spin.len(), 3);
    assert!(spin.iter().all(|volley| volley.lanes.len() == 8));
    assert_eq!(spin[0].at_ms, 0);
    assert_eq!(spin[1].at_ms, 1_000);
    assert_eq!(spin[2].at_ms, 2_000);
    let triangle = super::guild_challenge_melody_bullets::volleys(
        world.as_ref(),
        3011130,
        "S01_gve01_skill02_3",
        origin,
        0.0,
    );
    assert_eq!(triangle[0].lanes.len(), 9);
    let square = super::guild_challenge_melody_bullets::volleys(
        world.as_ref(),
        3011130,
        "S01_gve01_skill02_4",
        origin,
        0.0,
    );
    assert_eq!(square.len(), 2);
    assert_eq!(square[1].at_ms, 2_000);
    let easy = super::guild_challenge_melody_bullets::volleys(
        world.as_ref(),
        3011130,
        "S01_gve01_skill02_4_2",
        origin,
        0.0,
    );
    assert_eq!(easy.len(), 1);
    let missing = super::guild_challenge_melody_bullets::volleys(
        world.as_ref(),
        3011130,
        "S01_gve01_skill02_unknown",
        origin,
        0.0,
    );
    assert!(missing.is_empty());
    let _ = boss;
    let _ = fixture.cleanup;
}

async fn melody_fixture() -> (Fixture, i64, i64) {
    let mut fixture = fixture().await;
    install_melody_harp_data(&mut fixture);
    let run_id = enter_shared_preparation(&mut fixture, &[1, 2]).await;
    let start = ClientDungeonEvent {
        str_cmd: "DungeonStart".into(),
        ..Default::default()
    };
    fixture
        .state
        .guild_challenge_client_event(1, &start.encode_to_vec())
        .await
        .unwrap();
    outputs(&mut fixture.leader_frames);
    outputs(&mut fixture.member_frames);
    let boss = fixture
        .state
        .monsters
        .values()
        .find(|unit| unit.instance_id == run_id && unit.template.npc_id == 6000041)
        .unwrap()
        .uid;
    let leader = fixture.leader_id();
    fixture.state.monsters.get_mut(&boss).unwrap().target = Some(leader);
    let viewers = fixture.state.scenes.entry(3011130).or_default();
    viewers.insert(1);
    viewers.insert(2);
    fixture.state.sync_aoi(1, false);
    fixture.state.sync_aoi(2, false);
    outputs(&mut fixture.leader_frames);
    outputs(&mut fixture.member_frames);
    (fixture, run_id, boss)
}

#[tokio::test]
async fn melody_health_holds_clamp_damage_announce_and_restart() {
    let (mut fixture, run_id, boss) = melody_fixture().await;
    let max_hp = fixture.state.monsters[&boss].template.max_hp;
    assert!(fixture.state.aoi[&1]
        .iter()
        .any(|entity| *entity == aoi::Entity::Monster(boss)));
    assert!(!fixture.state.sessions[&1].self_pending);
    assert_eq!(
        fixture.state.melody_runs[&run_id].guard_hp,
        super::guild_challenge_melody::hp_at(max_hp, 9_000)
    );
    let first_damage = fixture.state.guild_challenge_damage(run_id, boss, max_hp);
    assert_eq!(first_damage, max_hp / 10);
    fixture.state.monsters.get_mut(&boss).unwrap().hp -= first_damage;
    fixture.state.tick_guild_challenge_melody(run_id);
    assert!(fixture.state.melody_runs[&run_id].holding(crate::now_ms()));
    assert_eq!(fixture.state.guild_challenge_damage(run_id, boss, 10), 0);
    assert!(fixture.state.guild_challenge_blocks_death(run_id, boss));
    let frames = outputs(&mut fixture.leader_frames);
    assert!(fixture.state.melody_runs[&run_id].shown_lock);
    assert_eq!(fixture.state.monsters[&boss].custom_data.len(), 2);
    let chat: ro3_proto::romsg::SystemBoardCastMsgNtf =
        response(&frames, scripted::SYSTEM_BOARD_CAST_MSG);
    assert_eq!(
        chat.chat_id,
        super::guild_challenge_melody::CHAT_LOPE_RIPPLES
    );
    let lock = frames
        .iter()
        .filter(|(id, _)| *id == scripted::CUSTOM_DATA_CHANGE)
        .filter_map(|(_, body)| ro3_proto::romsg::CustomDataChange::decode(body.as_slice()).ok())
        .find_map(|change| {
            change
                .custom_datas
                .into_iter()
                .find(|data| data.id == super::guild_challenge_melody::LOCK_HP_DATA)
        })
        .unwrap_or_else(|| {
            panic!(
                "missing lock packet; ids {:?}",
                frames.iter().map(|(id, _)| *id).collect::<Vec<_>>()
            )
        });
    assert_eq!(lock.custom_param.as_ref().unwrap().long_param, 1);
    assert_eq!(fixture.state.monsters[&boss].custom_data.len(), 2);
    let entity = crate::monster_entity(&fixture.state.monsters[&boss], crate::now_ms());
    assert_eq!(entity.custom_datas.len(), 2);
    assert!(fixture.state.monsters[&boss]
        .custom_data
        .iter()
        .any(|data| data.id == super::guild_challenge_melody::BOSS_WILD_DATA));
    fixture
        .state
        .melody_runs
        .get_mut(&run_id)
        .unwrap()
        .berserk_at_ms = crate::now_ms().saturating_sub(1);
    fixture.state.tick_guild_challenge_melody(run_id);
    let wild = outputs(&mut fixture.leader_frames)
        .iter()
        .filter(|(id, _)| *id == scripted::CUSTOM_DATA_CHANGE)
        .filter_map(|(_, body)| ro3_proto::romsg::CustomDataChange::decode(body.as_slice()).ok())
        .find_map(|change| {
            change
                .custom_datas
                .into_iter()
                .find(|data| data.id == super::guild_challenge_melody::BOSS_WILD_DATA)
        })
        .unwrap();
    assert_eq!(wild.custom_param.unwrap().list_long_param[0], 2);

    fixture
        .state
        .melody_runs
        .get_mut(&run_id)
        .unwrap()
        .hold_until_ms = crate::now_ms().saturating_sub(1);
    fixture.state.tick_guild_challenge_melody(run_id);
    assert_eq!(
        fixture.state.melody_runs[&run_id].guard_hp,
        super::guild_challenge_melody::hp_at(max_hp, 4_830)
    );
    let hp_before = fixture.state.monsters[&boss].hp;
    let damage = fixture.state.guild_challenge_damage(run_id, boss, max_hp);
    assert_eq!(
        damage,
        hp_before - super::guild_challenge_melody::hp_at(max_hp, 4_830)
    );
    fixture.state.monsters.get_mut(&boss).unwrap().hp -= damage;
    fixture.state.tick_guild_challenge_melody(run_id);
    let melody = &fixture.state.melody_runs[&run_id];
    assert_eq!(melody.next, 3);
    assert_eq!(
        melody.guard_hp,
        super::guild_challenge_melody::hp_at(max_hp, 4_830)
    );
    assert_eq!(fixture.state.monsters[&boss].hp, melody.guard_hp);
    let chat: ro3_proto::romsg::SystemBoardCastMsgNtf = response(
        &outputs(&mut fixture.leader_frames),
        scripted::SYSTEM_BOARD_CAST_MSG,
    );
    assert_eq!(chat.chat_id, super::guild_challenge_melody::CHAT_SPIRITS);

    fixture
        .state
        .melody_runs
        .get_mut(&run_id)
        .unwrap()
        .hold_until_ms = crate::now_ms().saturating_sub(1);
    fixture.state.tick_guild_challenge_melody(run_id);
    let damage = fixture.state.guild_challenge_damage(run_id, boss, max_hp);
    fixture.state.monsters.get_mut(&boss).unwrap().hp -= damage;
    fixture.state.tick_guild_challenge_melody(run_id);
    assert_eq!(fixture.state.melody_runs[&run_id].next, 5);
    assert_eq!(
        fixture.state.monsters[&boss].hp,
        super::guild_challenge_melody::hp_at(max_hp, 3_000)
    );

    fixture.state.monsters.get_mut(&boss).unwrap().target = None;
    fixture.state.monsters.get_mut(&boss).unwrap().hp = max_hp - 123;
    fixture.state.tick_guild_challenge_melody(run_id);
    assert_eq!(fixture.state.monsters[&boss].hp, max_hp);
    assert_eq!(fixture.state.melody_runs[&run_id].next, 0);
    assert_eq!(
        fixture.state.melody_runs[&run_id].guard_hp,
        super::guild_challenge_melody::hp_at(max_hp, 9_000)
    );
    assert!(fixture.state.monsters[&boss].custom_data.is_empty());

    fixture.state.kill_monster(boss, crate::now_ms());
    fixture.state.tick_guild_challenge_melody(run_id);
    assert!(!fixture.state.melody_runs.contains_key(&run_id));
}

#[tokio::test]
async fn melody_harp_opens_lope_and_airborne_victims_evade() {
    let (mut fixture, run_id, boss) = melody_fixture().await;
    let max_hp = fixture.state.monsters[&boss].template.max_hp;
    let center = fixture.state.monsters[&boss].pos;
    for (session_id, offset) in [(1, 2.0), (2, 4.0)] {
        let role = fixture
            .state
            .sessions
            .get_mut(&session_id)
            .unwrap()
            .role
            .as_mut()
            .unwrap();
        role.pos = [center[0], center[1], center[2] + offset];
        role.hp = 100_000;
        set_property(&mut role.properties, attr::HP, 100_000);
    }
    fixture
        .state
        .sessions
        .get_mut(&2)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .scene_loading = true;
    let leader = fixture.leader_id();
    let damage = fixture.state.guild_challenge_damage(run_id, boss, max_hp);
    fixture.state.monsters.get_mut(&boss).unwrap().hp -= damage;
    let now = crate::now_ms();
    fixture.state.tick_guild_challenge_melody(run_id);
    let opened_at = crate::now_ms();
    let melody = &fixture.state.melody_runs[&run_id];
    assert!(melody.lope_until_ms > opened_at);
    assert!(melody.lope_until_ms <= opened_at + 35_000);
    assert!(melody.harp_started);
    assert_eq!(melody.harp_skill_id, 6008001);
    assert!(fixture.state.melody_lope_form.contains(&1));
    assert!(!fixture.state.melody_lope_form.contains(&2));
    assert!(fixture.state.sessions[&1]
        .role
        .as_ref()
        .unwrap()
        .buffs
        .iter()
        .any(|buff| buff.config_id == 6000001));
    assert!(!fixture.state.sessions[&1]
        .role
        .as_ref()
        .unwrap()
        .buffs
        .iter()
        .any(|buff| buff.config_id == 6000501));
    assert_eq!(
        fixture.state.guild_challenge_cast_skill(1, 600101),
        Some(4122201)
    );

    let frames = outputs(&mut fixture.leader_frames);
    assert!(
        frames.iter().any(|(id, _)| *id == msg_id::USE_IN_SKILL),
        "missing Harp show; ids {:?}",
        frames.iter().map(|(id, _)| *id).collect::<Vec<_>>()
    );
    let show: ro3_proto::romsg::UseInSkillInfo = response(&frames, msg_id::USE_IN_SKILL);
    assert_eq!(show.skill_id, 6008001);
    assert_eq!(show.src_id, boss);
    assert_eq!(show.target_id, leader);
    assert!(frames.iter().any(|(id, body)| {
        *id == msg_id::AOI_ATTR_CHANGE
            && ro3_proto::romsg::AoiAttrChange::decode(body.as_slice()).is_ok_and(|change| {
                change.property.iter().any(|property| {
                    property.idx == super::guild_challenge_whale::TRANSFORM_MARK as i64
                        && property.data == super::guild_challenge_whale::LOPE_TRANSFORM
                })
            })
    }));
    assert_eq!(fixture.state.monsters[&boss].pending_boss_hits.len(), 2);
    for hit in &fixture.state.monsters[&boss].pending_boss_hits {
        assert_eq!(hit.skill, 6008001);
        assert_eq!(hit.area, ro3_data::boss_skills::BossSkillArea::AroundTarget);
        assert!(hit.at_ms > now);
    }

    fixture
        .state
        .sessions
        .get_mut(&2)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .scene_loading = false;
    fixture.state.on_guild_challenge_scene_loaded(2);
    assert!(fixture.state.melody_lope_form.contains(&2));
    assert_eq!(
        fixture.state.guild_challenge_cast_skill(2, 600101),
        Some(4122201)
    );
    let member_lope = fixture.state.sessions[&2]
        .role
        .as_ref()
        .unwrap()
        .buffs
        .iter()
        .find(|buff| buff.config_id == 6000001)
        .unwrap()
        .guid;
    fixture
        .state
        .sessions
        .get_mut(&2)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .buffs
        .retain(|buff| buff.guid != member_lope);
    fixture.state.publish_buff_removed(2, &[member_lope]);
    fixture.state.tick_guild_challenge_melody(run_id);
    assert!(!fixture.state.melody_lope_form.contains(&2));
    assert_eq!(fixture.state.guild_challenge_cast_skill(2, 600101), None);

    let boss_hp = fixture.state.monsters[&boss].hp;
    fixture.state.pending_swings.push(crate::PendingSwing {
        role: leader,
        target: boss,
        skill: 4122201,
        session_id: 1,
        at_ms: 0,
        heal: false,
        buff: false,
        area: false,
        center,
        face: 0.0,
        started_ms: 0,
        chant_ms: 0,
    });
    let swing = fixture.state.pending_swings.pop().unwrap();
    let jump_at = crate::now_ms();
    fixture.state.resolve_player_swing(swing, jump_at).await;
    assert_eq!(fixture.state.monsters[&boss].hp, boss_hp);
    assert_eq!(fixture.state.melody_lope_air[&1], jump_at + 900);
    assert!(fixture.state.sessions[&1]
        .role
        .as_ref()
        .unwrap()
        .buffs
        .iter()
        .any(|buff| buff.config_id == 6000501));
    assert_eq!(
        fixture.state.guild_challenge_cast_skill(1, 600101),
        Some(4122202)
    );

    let template = fixture.state.monsters[&boss].template.clone();
    let member_hp = fixture.state.sessions[&2].role.as_ref().unwrap().hp;
    let hit = fixture.state.monsters[&boss].pending_boss_hits[0];
    fixture.state.resolve_boss_area_hit(boss, &template, hit);
    assert_eq!(
        fixture.state.sessions[&1].role.as_ref().unwrap().hp,
        100_000
    );
    assert!(fixture.state.sessions[&2].role.as_ref().unwrap().hp < member_hp);

    fixture.state.melody_lope_air.insert(1, 0);
    let hit = fixture.state.monsters[&boss].pending_boss_hits[1];
    fixture.state.resolve_boss_area_hit(boss, &template, hit);
    assert!(fixture.state.sessions[&1].role.as_ref().unwrap().hp < 100_000);
    assert!(!fixture
        .state
        .guild_challenge_melody_evades(boss, 1, 6008000, crate::now_ms()));

    fixture
        .state
        .melody_lope_air
        .insert(1, crate::now_ms() + 900);
    assert!(fixture
        .state
        .guild_challenge_melody_evades(boss, 1, 6008001, crate::now_ms()));
    let harp_serial = fixture.state.melody_runs[&run_id].harp_cast_serial;
    fixture
        .state
        .monsters
        .get_mut(&boss)
        .unwrap()
        .boss_rotation
        .as_mut()
        .unwrap()
        .runtime
        .cast_serial += 1;
    assert!(!fixture
        .state
        .guild_challenge_melody_evades(boss, 1, 6008001, crate::now_ms()));
    fixture
        .state
        .monsters
        .get_mut(&boss)
        .unwrap()
        .boss_rotation
        .as_mut()
        .unwrap()
        .runtime
        .cast_serial = harp_serial;

    let lope = fixture.state.melody_runs[&run_id].lope_until_ms;
    let harp = fixture.state.melody_runs[&run_id].harp_until_ms;
    fixture.state.monsters.get_mut(&boss).unwrap().target = None;
    fixture.state.monsters.get_mut(&boss).unwrap().hp -= 1;
    fixture.state.tick_guild_challenge_melody(run_id);
    let melody = &fixture.state.melody_runs[&run_id];
    assert_eq!(melody.next, 0);
    assert!(!melody.harp_started);
    assert_eq!(melody.lope_until_ms, lope);
    assert_eq!(melody.harp_until_ms, harp);
    assert_eq!(fixture.state.monsters[&boss].hp, max_hp);
    assert!(fixture.state.melody_lope_form.contains(&1));

    fixture.state.cleanup_guild_challenge_melody(run_id);
    assert!(!fixture.state.melody_runs.contains_key(&run_id));
    assert!(fixture.state.melody_lope_form.is_empty());
    assert!(fixture.state.melody_lope_air.is_empty());
    for session_id in [1, 2] {
        assert!(!fixture.state.sessions[&session_id]
            .role
            .as_ref()
            .unwrap()
            .buffs
            .iter()
            .any(|buff| matches!(buff.config_id, 6000001 | 6000501)));
    }
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn melody_late_harp_extends_the_hold_and_lope_window() {
    let (mut fixture, run_id, boss) = melody_fixture().await;
    let max_hp = fixture.state.monsters[&boss].template.max_hp;
    fixture.state.monsters.get_mut(&boss).unwrap().busy_until_ms = crate::now_ms() + 10_000;
    let damage = fixture.state.guild_challenge_damage(run_id, boss, max_hp);
    fixture.state.monsters.get_mut(&boss).unwrap().hp -= damage;
    let now = crate::now_ms();
    fixture.state.tick_guild_challenge_melody(run_id);
    assert!(fixture.state.melody_runs[&run_id].holding(now));
    assert!(!fixture.state.melody_runs[&run_id].harp_started);
    let hold = fixture.state.melody_runs[&run_id].hold_until_ms;
    let lope = fixture.state.melody_runs[&run_id].lope_until_ms;
    fixture
        .state
        .melody_runs
        .get_mut(&run_id)
        .unwrap()
        .hold_from_ms = now.saturating_sub(600);
    fixture.state.monsters.get_mut(&boss).unwrap().busy_until_ms = 0;
    fixture.state.tick_guild_challenge_melody(run_id);
    let melody = &fixture.state.melody_runs[&run_id];
    assert!(melody.harp_started);
    assert!(melody.hold_until_ms >= hold + 600);
    assert_eq!(melody.lope_until_ms, melody.hold_until_ms);
    assert!(melody.lope_until_ms >= lope + 600);
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn melody_opening_movement_plays_three_rounds_and_cleans_up() {
    let (mut fixture, run_id, boss) = melody_fixture().await;
    let root = fixture.cleanup.0.clone();
    install_melody_opening_data(&root, &mut fixture.state, &[6_009_001]);
    let max_hp = fixture.state.monsters[&boss].template.max_hp;
    for (session_id, offset) in [(1, 0.0), (2, 16.0)] {
        let role = fixture
            .state
            .sessions
            .get_mut(&session_id)
            .unwrap()
            .role
            .as_mut()
            .unwrap();
        role.pos = [160.0 + offset, 0.0, 192.0];
        role.hp = 1_000_000;
        set_property(&mut role.properties, attr::MAX_HP, 1_000_000);
        set_property(&mut role.properties, attr::HP, 1_000_000);
    }
    fixture.state.melody_runs.get_mut(&run_id).unwrap().next = 4;
    fixture
        .state
        .melody_runs
        .get_mut(&run_id)
        .unwrap()
        .guard_triggered
        .set(true);
    fixture.state.melody_runs.get_mut(&run_id).unwrap().guard_hp =
        super::guild_challenge_melody::hp_at(max_hp, 3_000);
    fixture.state.monsters.get_mut(&boss).unwrap().hp =
        super::guild_challenge_melody::hp_at(max_hp, 3_000);
    fixture.state.tick_guild_challenge_melody(run_id);
    assert!(
        fixture.state.melody_runs[&run_id].movement_started,
        "movement did not start"
    );
    let staff = fixture.state.melody_staff_runs.get(&run_id).unwrap();
    assert!(!staff.raised);
    assert_eq!(staff.next_round, 0);
    let started = staff.started_ms;
    let frames = outputs(&mut fixture.leader_frames);
    let show: ro3_proto::romsg::UseInSkillInfo = response(&frames, msg_id::USE_IN_SKILL);
    assert_eq!(show.skill_id, 6_009_001);
    assert_eq!(show.src_id, boss);

    fixture
        .state
        .melody_staff_runs
        .get_mut(&run_id)
        .unwrap()
        .started_ms = crate::now_ms().saturating_sub(1_000);
    fixture.state.tick_guild_challenge_melody_staff(run_id);
    let first_fades = fixture.state.melody_staff_runs[&run_id]
        .notes
        .iter()
        .map(|note| note.fade_at_ms)
        .collect::<Vec<_>>();
    assert!(
        first_fades.iter().all(|fade| *fade > crate::now_ms()),
        "fades={first_fades:?} now={}",
        crate::now_ms()
    );
    assert!(fixture.state.melody_staff_runs[&run_id].raised);
    assert_eq!(fixture.state.monsters[&boss].pos, [160.0, 0.0, 192.0]);
    for session_id in [1, 2] {
        let role = fixture.state.sessions[&session_id].role.as_ref().unwrap();
        assert!(role.buffs.iter().any(|buff| {
            matches!(
                buff.config_id,
                6_000_102 | 6_000_303 | 6_000_601 | 6_000_701
            )
        }));
    }
    let forms = fixture.state.melody_staff_runs[&run_id]
        .forms
        .values()
        .copied()
        .collect::<std::collections::HashSet<_>>();
    assert!(
        forms == std::collections::HashSet::from([10, 11]),
        "forms={forms:?} fighters={:?} colours={:?}",
        fixture
            .state
            .melody_staff_fighters(&fixture.state.guild_challenge.runs[&run_id]),
        fixture.state.melody_staff_runs[&run_id].colours
    );
    assert!(forms.contains(&10) && forms.contains(&11));

    fixture
        .state
        .melody_staff_runs
        .get_mut(&run_id)
        .unwrap()
        .started_ms = crate::now_ms().saturating_sub(6_600);
    fixture.state.tick_guild_challenge_melody_staff(run_id);
    assert_eq!(fixture.state.melody_staff_runs[&run_id].next_round, 1);
    let notes = fixture.state.melody_staff_runs[&run_id].notes.clone();
    assert_eq!(notes.len(), 2);
    assert_eq!(fixture.state.world_data.map(3011130).points.len(), 16);
    let resolver = scripted::LoopActorResolver {
        world_data: fixture.state.world_data.as_ref(),
        scene: 3011130,
    };
    let wanted = notes
        .iter()
        .map(|note| scripted::SceneActor {
            npc: if note.colour == 0 {
                6_000_016
            } else {
                6_000_017
            },
            point: note.point,
            buffs: Vec::new(),
            offset: [0.0; 2],
            companion: false,
        })
        .collect::<Vec<_>>();
    assert!(scripted::validate_actors(&wanted, &resolver).is_some());
    let mut actors = fixture
        .state
        .guild_challenge_actors
        .remove(&run_id)
        .unwrap_or_default();
    let placements = notes
        .iter()
        .map(|note| {
            (
                scripted::ActorId {
                    npc: if note.colour == 0 {
                        6_000_016
                    } else {
                        6_000_017
                    },
                    point: note.point,
                },
                scripted::ActorPlacement {
                    pos: note.pos,
                    face: 0.0,
                },
            )
        })
        .collect();
    assert!(fixture
        .state
        .sync_scripted_actors_with_placements(3011130, run_id, &mut actors, &wanted, &placements)
        .is_some());
    fixture.state.guild_challenge_actors.insert(run_id, actors);
    fixture
        .state
        .melody_staff_runs
        .get_mut(&run_id)
        .unwrap()
        .started_ms = crate::now_ms().saturating_sub(6_600);
    assert_eq!(
        fixture.state.guild_challenge_actors[&run_id].active().len(),
        2
    );
    let same_colour = notes
        .iter()
        .find(|note| note.colour == fixture.state.melody_staff_colour(1).unwrap())
        .unwrap();
    let wrong_colour = notes
        .iter()
        .find(|note| note.colour != fixture.state.melody_staff_colour(1).unwrap())
        .unwrap();
    for session_id in [1, 2] {
        fixture
            .state
            .sessions
            .get_mut(&session_id)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [0.0, 0.0, 0.0];
    }
    fixture
        .state
        .melody_staff_runs
        .get_mut(&run_id)
        .unwrap()
        .started_ms = crate::now_ms().saturating_sub(1_000);
    fixture
        .state
        .melody_staff_runs
        .get_mut(&run_id)
        .unwrap()
        .knocked_until
        .clear();
    fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .pos = [
        same_colour.pos[0],
        same_colour.pos[1],
        same_colour.pos[2] + 3.5,
    ];
    fixture.state.tick_guild_challenge_melody_staff(run_id);
    assert!(fixture.state.melody_staff_runs[&run_id]
        .notes
        .iter()
        .find(|note| note.point == same_colour.point)
        .is_some_and(|note| note.fade_at_ms > 0));

    fixture
        .state
        .melody_staff_runs
        .get_mut(&run_id)
        .unwrap()
        .started_ms = crate::now_ms().saturating_sub(1_000);
    fixture
        .state
        .melody_staff_runs
        .get_mut(&run_id)
        .unwrap()
        .knocked_until
        .clear();
    fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .pos = [
        wrong_colour.pos[0],
        wrong_colour.pos[1],
        wrong_colour.pos[2] + 3.5,
    ];
    fixture
        .state
        .melody_staff_runs
        .get_mut(&run_id)
        .unwrap()
        .notes
        .retain(|note| note.point != wrong_colour.point || note.fade_at_ms == 0);
    let wrong_colour_point = wrong_colour.point;
    if !fixture.state.melody_staff_runs[&run_id]
        .notes
        .iter()
        .any(|note| note.point == wrong_colour_point)
    {
        let mut wrong_colour = wrong_colour.clone();
        wrong_colour.fade_at_ms = 0;
        fixture
            .state
            .melody_staff_runs
            .get_mut(&run_id)
            .unwrap()
            .notes
            .push(wrong_colour);
    }
    fixture.state.tick_guild_challenge_melody_staff(run_id);
    assert!(
        fixture.state.melody_staff_runs[&run_id]
            .notes
            .iter()
            .find(|note| note.point == wrong_colour_point)
            .is_some_and(|note| note.fade_at_ms == 0),
        "notes={:?} fighters={:?}",
        fixture.state.melody_staff_runs[&run_id].notes,
        fixture
            .state
            .melody_staff_fighters(&fixture.state.guild_challenge.runs[&run_id])
    );
    assert!(fixture.state.melody_staff_runs[&run_id]
        .knocked_until
        .contains_key(&fixture.state.sessions[&1].role.as_ref().unwrap().row.id));
    assert!(fixture.state.melody_staff_runs[&run_id]
        .notes
        .iter()
        .find(|note| note.point == wrong_colour_point)
        .is_some_and(|note| note.fade_at_ms == 0));

    let before_hp = fixture.state.sessions[&2].role.as_ref().unwrap().hp;
    for session_id in [1, 2] {
        fixture
            .state
            .sessions
            .get_mut(&session_id)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [0.0, 0.0, 0.0];
    }
    fixture
        .state
        .melody_staff_runs
        .get_mut(&run_id)
        .unwrap()
        .next_round = 2;
    fixture
        .state
        .melody_staff_runs
        .get_mut(&run_id)
        .unwrap()
        .started_ms = crate::now_ms().saturating_sub(51_600);
    fixture.state.tick_guild_challenge_melody_staff(run_id);
    assert!(fixture.state.melody_staff_runs[&run_id].lost);
    let hit = outputs(&mut fixture.member_frames)
        .into_iter()
        .filter_map(|(id, body)| {
            (id == msg_id::SKILL_HIT)
                .then(|| ro3_proto::romsg::SkillHitInfo::decode(body.as_slice()).ok())
                .flatten()
        })
        .find(|hit| {
            hit.dsts
                .iter()
                .any(|dst| dst.dst_id == fixture.state.sessions[&2].role.as_ref().unwrap().row.id)
        })
        .unwrap();
    assert_eq!(hit.show_point, 1_000_002);
    assert!(fixture.state.sessions[&2].role.as_ref().unwrap().hp < before_hp);
    let lost = fixture.state.melody_staff_runs[&run_id].lost;
    assert!(lost);

    fixture
        .state
        .melody_staff_runs
        .get_mut(&run_id)
        .unwrap()
        .finish_ms = crate::now_ms();
    fixture.state.tick_guild_challenge_melody_staff(run_id);
    assert!(!fixture.state.melody_staff_runs.contains_key(&run_id));
    assert!(!fixture.state.guild_challenge_actors.contains_key(&run_id));
    for session_id in [1, 2] {
        assert!(fixture.state.sessions[&session_id]
            .role
            .as_ref()
            .unwrap()
            .buffs
            .iter()
            .all(|buff| !matches!(
                buff.config_id,
                6_000_102 | 6_000_303 | 6_000_601 | 6_000_701
            )));
    }
    let frames = outputs(&mut fixture.leader_frames);
    assert!(frames.iter().any(|(id, body)| {
        *id == msg_id::DUNGEON_EVENT
            && ro3_proto::romsg::DungeonEventNotify::decode(body.as_slice()).is_ok_and(|event| {
                event.cli_funcname == "ResetMainCameraConfigId"
                    || event.cli_funcname == "ResetBGM"
                    || event
                        .vars
                        .iter()
                        .any(|var| var.var_id == 10 && var.vi64 == vec![0])
            })
    }));
    let rebuild = fixture.state.melody_staff_rebuilds[&run_id].2;
    let boss = fixture.state.melody_staff_rebuilds[&run_id].0;
    assert!(
        fixture.state.monsters[&boss].life == crate::MonsterLife::Alive
            && fixture.state.monsters[&boss].hp > 0
            && fixture.state.monsters[&boss].instance_id == run_id,
        "life={:?} hp={} instance={}",
        fixture.state.monsters[&boss].life,
        fixture.state.monsters[&boss].hp,
        fixture.state.monsters[&boss].instance_id
    );
    assert!(fixture
        .state
        .guild_challenge_room_members(&fixture.state.guild_challenge.runs[&run_id])
        .contains(&1));
    let role = fixture.state.sessions[&1].role.as_ref().unwrap();
    let boss_scene = fixture.state.monsters[&boss].scene;
    assert!(
        role.instance_id == run_id && role.scene == 3011130 && boss_scene == role.scene,
        "instance={} scene={} boss_scene={} run={}",
        role.instance_id,
        role.scene,
        boss_scene,
        run_id
    );
    assert!(!fixture.state.aoi[&1].contains(&crate::aoi::Entity::Monster(boss)));
    fixture
        .state
        .melody_staff_rebuilds
        .get_mut(&run_id)
        .unwrap()
        .1 = crate::now_ms();
    fixture.state.tick_guild_challenge_melody_staff(run_id);
    assert!(fixture.state.aoi[&1].contains(&crate::aoi::Entity::Monster(boss)));
    let frames = outputs(&mut fixture.leader_frames);
    let view: ro3_proto::romsg::AoIViewChangeData = response(&frames, msg_id::SYNC_AOI_VIEW);
    assert_eq!(view.bases.len(), 1);
    assert_eq!(view.bases[0].uuid, boss as u64);
    let effect: ro3_proto::romsg::SkillEffectDisplayNotify =
        response(&frames, msg_id::SKILL_EFFECT_DISPLAY_NOTIFY);
    assert_eq!(effect.effect_id, rebuild);
    assert!(!fixture.state.monsters[&boss].scripted_idle);
    let _ = (started, fixture.cleanup);
}

async fn chaos_court_fixture() -> (Fixture, i64, i64) {
    let mut fixture = fixture().await;
    let root = fixture.cleanup.0.clone();
    let mut dungeons: serde_json::Value = serde_json::from_slice(
        &std::fs::read(root.join("data/config/DungeonConfig.json")).unwrap_or_default(),
    )
    .unwrap_or_else(|_| serde_json::json!({}));
    dungeons["3011110"] = serde_json::json!({
        "_iID":3011110,"_iGamePlayType":1,"_iBornGroup":0,"_iLimitTime":36000000,
        "_kResSceneEditorName":"sc_pm_monsterwhale_04_dg01"
    });
    std::fs::write(
        root.join("data/config/DungeonConfig.json"),
        serde_json::to_vec(&dungeons).unwrap(),
    )
    .unwrap();
    let mut maps: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("data/config/MapConfig.json")).unwrap())
            .unwrap();
    maps["3011110"] = serde_json::json!({
        "_iID":3011110,"_kName":[1],"_kResSceneEditorName":"sc_pm_monsterwhale_04_dg01_sceneeditor",
        "_iMapResourceID":501
    });
    std::fs::write(
        root.join("data/config/MapConfig.json"),
        serde_json::to_vec(&maps).unwrap(),
    )
    .unwrap();
    let mut npcs: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("data/config/NPCConfig.json")).unwrap())
            .unwrap();
    for npc in [
        6_020_004, 6_020_005, 6_020_011, 6_020_012, 6_020_013, 6_020_014, 6_020_015, 6_020_016,
        6_020_017, 6_020_018, 6_020_021, 6_020_022, 6_020_023,
    ] {
        npcs[npc.to_string()] = serde_json::json!({
            "_iID":npc,"_iNPCType":1,"_iNPCSubType":3,"_iLevel":99,"_iAttribute":9001,
            "_iAI":20000001,"_iCamp":3,"_iNoSelected":0,"_iElement":3,"_iRace":1,
            "_iSize":1,"_iDrop":900,"_iAISpecial":if npc == 6_020_004 {"S01_gve01_Stat3_Boss"} else {""},
            "_kSkills":if npc == 6_020_004 {serde_json::json!([6_204_501, 6_204_502])} else {serde_json::json!([])}
        });
    }
    std::fs::write(
        root.join("data/config/NPCConfig.json"),
        serde_json::to_vec(&npcs).unwrap(),
    )
    .unwrap();
    let mut skills: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("data/config/SkillConfig.json")).unwrap())
            .unwrap();
    for skill in [
        6_200_001, 6_200_101, 6_200_201, 6_200_401, 6_201_501, 6_201_601, 6_201_701, 6_201_801,
        6_201_901, 6_202_001, 6_202_201, 6_202_301, 6_202_401, 6_202_601, 6_202_701, 6_202_801,
        6_203_001, 6_203_301, 6_203_401, 6_203_501, 6_203_801, 6_203_901, 6_204_001, 6_204_101,
        6_204_201, 6_204_401, 6_204_501, 6_205_101, 6_205_201, 6_205_301, 6_205_501, 6_205_601,
        6_205_701, 6_205_801, 6_205_901, 6_206_001, 6_206_101, 6_206_201, 6_206_301, 6_206_401,
        6_206_501, 6_206_601, 6_206_701, 6_206_801, 6_207_001, 6_207_101, 6_207_201, 6_207_301,
        6_207_401, 6_207_601, 6_207_701, 6_207_801, 6_208_101,
    ] {
        skills[skill.to_string()] = serde_json::json!({
            "_iID":skill,"_iCD":0,"_iActionTime":1000,"_iDmgType":1,"_iRangeType":2,
            "_iRelease":2,"_iTargetMax":10,"_kDamageParam1":[1000]
        });
    }
    skills["6204501"] = serde_json::json!({
        "_iID":6204501,"_iIsNormalAtk":1,"_iCD":2000,"_iActionTime":1000,
        "_iDmgType":1,"_iRangeType":2,"_iRelease":2,"_kDamageParam1":[1000]
    });
    skills["6204502"] = serde_json::json!({
        "_iID":6204502,"_iCD":10000,"_iActionTime":1000,"_iScriptShow":900001,
        "_iDmgType":1,"_iRangeType":2,"_iRelease":2,"_kRange":[500],
        "_kDamageParam1":[1000],"_kScriptLogic":"S01_gve01_Stat3_rotation1"
    });
    for skill in [6_205_801, 6_205_901, 6_206_001] {
        skills[skill.to_string()]["_kLogicData"] = serde_json::json!([1, 1]);
    }
    for skill in [6_207_001, 6_207_201] {
        skills[skill.to_string()]["_kLogicData"] = serde_json::json!([20]);
    }
    for skill in [6_203_901, 6_204_001, 6_207_401] {
        skills[skill.to_string()]["_kLogicData"] = serde_json::json!([1, 2000]);
    }
    skills["6204101"]["_iActionTime"] = serde_json::json!(46_500);
    std::fs::write(
        root.join("data/config/SkillConfig.json"),
        serde_json::to_vec(&skills).unwrap(),
    )
    .unwrap();
    let mut effects: serde_json::Value = serde_json::json!({});
    for (effect, duration) in [
        (6_200_402, 0.5),
        (6_200_202, 1.5),
        (6_200_604, 0.75),
        (6_200_605, 1.0),
        (6_200_607, 1.25),
        (6_202_603, 2.5),
        (6_203_007, 1.5),
        (6_204_116, 1.75),
    ] {
        effects[effect.to_string()] = serde_json::json!({
            "m_kPoint":{"m_kWarningRange":{
                "m_fDuration":duration,"m_eShapeType":1,"m_fRadius":9.0,
                "m_fInnerRadius":15.0,"m_fOuterRadius":30.0,
                "m_fLength":98.0,"m_fWidth":15.0
            }}
        });
    }
    std::fs::create_dir_all(root.join("data/skills")).unwrap();
    std::fs::write(
        root.join("data/skills/Lua_Config_EffectData.json"),
        serde_json::to_vec(&effects).unwrap(),
    )
    .unwrap();
    let mut buffs: serde_json::Value = serde_json::json!({});
    for config in [6_000_102, 6_000_303, 6_205_201, 6_205_301] {
        buffs[config.to_string()] = serde_json::json!({
            "_iID":config,"_iBuffID":config % 10000,"_iTime":60000,"_iSceneClear":1
        });
    }
    std::fs::write(
        root.join("data/config/BuffConfig.json"),
        serde_json::to_vec(&buffs).unwrap(),
    )
    .unwrap();
    std::fs::write(
        root.join("data/config/TransformConfig.json"),
        serde_json::to_vec(&serde_json::json!({
            "12":{"_iID":12,"_kTransformBaseSkill":[[1,4122201]]}
        }))
        .unwrap(),
    )
    .unwrap();
    let mut chaos_buffs: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("data/config/BuffConfig.json")).unwrap())
            .unwrap();
    for config in [6_000_001, 6_000_501] {
        chaos_buffs[config.to_string()] = serde_json::json!({
            "_iID":config,"_iBuffID":config % 10000,"_iTime":600000,"_iSceneClear":1
        });
    }
    std::fs::write(
        root.join("data/config/BuffConfig.json"),
        serde_json::to_vec(&chaos_buffs).unwrap(),
    )
    .unwrap();
    let mut rows = serde_json::Map::new();
    rows.insert(
        "boss".into(),
        serde_json::json!({"_iId":1,"_iLevel":3,"_iMapid":3011110,"_iNpcid":6020004,"_iRespawnpointid":20}),
    );
    rows.insert(
        "kun".into(),
        serde_json::json!({"_iId":2,"_iLevel":-1,"_iMapid":3011110,"_iNpcid":6020005,"_iRespawnpointid":20}),
    );
    for index in 0..8 {
        rows.insert(
            format!("statue{index}"),
            serde_json::json!({"_iId":10 + index,"_iLevel":-1,"_iMapid":3011110,
                "_iNpcid":if index % 2 == 0 {6020011} else {6020012},"_iRespawnpointid":30 + index}),
        );
    }
    std::fs::write(
        root.join("data/config/NpcLevelPointRespawnConfig.json"),
        serde_json::to_vec(&rows).unwrap(),
    )
    .unwrap();
    let mut points = serde_json::Map::new();
    for point in [20, 30, 31, 32, 33, 34, 35, 36, 37, 57] {
        points.insert(
            point.to_string(),
            serde_json::json!({"position":{"x":70.0 + point as f64,"y":0.0,"z":90.0},"direction":0.0,"monsterType":0}),
        );
    }
    for point in 40..=46 {
        points.insert(
            point.to_string(),
            serde_json::json!({"position":{"x":70.0 + point as f64,"y":0.0,"z":110.0},"direction":0.0,"monsterType":0}),
        );
    }
    std::fs::write(
        root.join("data/sceneeditor/sc_pm_monsterwhale_04_dg01_sceneeditor.json"),
        serde_json::to_vec(&serde_json::json!({
            "m_kBornPoints":[{"isDefault":true,"position":{"x":70.0,"y":0.0,"z":90.0},"direction":0.0}],
            "m_kAllPoints":points,
            "m_kGroups":{"bubble":{"Id":25,"itemIdList":(40..=46).map(|point| serde_json::json!(point)).collect::<Vec<_>>()}},
            "kNpcList":{},"m_kWorldMonsterSpawnPoints":{},"m_kWorldMonsterSpawnGroups":{}
        }))
        .unwrap(),
    )
    .unwrap();
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        root.join("data"),
    ))));
    let cycle = guild_challenge::window(
        fixture.state.world_data.data(),
        crate::now_secs() as i64,
        fixture.state.config.utc_offset_seconds,
        0,
    )
    .unwrap()
    .start;
    let challenge = guild_challenge::State {
        season: guild_challenge::SEASON_ID,
        cycle,
        activated: true,
        unlocked: 3,
        passed_difficulty: 2,
        selected: true,
        difficulty: 3,
        stage: 3,
        ..Default::default()
    };
    fixture.state.guild_challenge.states.insert(
        fixture.guild_id,
        guild_challenge::Cached {
            state: challenge,
            persisted: None,
        },
    );
    let state = &mut fixture.state;
    for session_id in [1, 2] {
        state
            .enter_dungeon(
                session_id,
                &EnterDungeonReq {
                    scene_entry: 3_011_110,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await
            .unwrap();
        let frames = if session_id == 1 {
            outputs(&mut fixture.leader_frames)
        } else {
            outputs(&mut fixture.member_frames)
        };
        assert_eq!(
            response::<EnterDungeonRsp>(&frames, msg_id::DUNGEON_ENTER).result,
            0
        );
        state
            .sessions
            .get_mut(&session_id)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .scene_loading = false;
        state.on_guild_challenge_scene_loaded(session_id);
    }
    for session_id in [1, 2] {
        if session_id == 1 {
            state
                .guild_challenge_client_event(
                    1,
                    &ClientDungeonEvent {
                        str_cmd: "DungeonStart".into(),
                        ..Default::default()
                    }
                    .encode_to_vec(),
                )
                .await
                .unwrap();
        }
        outputs(&mut fixture.leader_frames);
        outputs(&mut fixture.member_frames);
        let run_id = state.guild_challenge_run_id(session_id).unwrap();
        assert!(state.chaos_court_runs.contains_key(&run_id));
    }
    let run_id = state.guild_challenge_run_id(1).unwrap();
    let boss = state.chaos_court_runs[&run_id].boss;
    for session_id in [1, 2] {
        let role = state
            .sessions
            .get_mut(&session_id)
            .unwrap()
            .role
            .as_mut()
            .unwrap();
        role.dead = false;
        role.hp = 1_000_000;
        set_property(&mut role.properties, attr::HP, 1_000_000);
    }
    (fixture, run_id, boss)
}

#[tokio::test]
async fn chaos_court_places_instruments_skips_phases_and_cleans_up() {
    let (mut fixture, run_id, _boss) = chaos_court_fixture().await;
    let state = &mut fixture.state;
    let runtime = state.chaos_court_runs[&run_id].clone();
    assert_eq!(runtime.statues.len(), 8);
    assert!(runtime.almagia.is_some());
    assert!(runtime.script_units.contains(&runtime.almagia.unwrap()));
    assert!(!state.monsters[&runtime.boss].scripted_idle);
    assert!(state.monsters[&runtime.boss].boss_rotation.is_none());
    assert_eq!(runtime.phase, 0);
    assert_eq!(state.monsters[&runtime.boss].template.max_hp, 100_000);
    assert_eq!(state.chaos_court_runs[&run_id].boss, runtime.boss);
    assert_eq!(
        state.guild_challenge_damage(run_id, runtime.boss, i64::MAX),
        state.monsters[&runtime.boss].hp - 70_000
    );
    state.monsters.get_mut(&runtime.boss).unwrap().hp = 10;
    state.monsters.get_mut(&runtime.boss).unwrap().target = None;
    state.monsters.get_mut(&runtime.boss).unwrap().hp = 1_000_000;
    state.tick_guild_challenge_chaos_court(run_id);
    state.monsters.get_mut(&runtime.boss).unwrap().target = None;
    state.monsters.get_mut(&runtime.boss).unwrap().hp = 10;
    state.monsters.get_mut(&runtime.boss).unwrap().hp = 60_000;
    state.tick_guild_challenge_chaos_court(run_id);
    assert!(state.chaos_court_runs[&run_id].transition);
    for index in 0..state.chaos_court_runs[&run_id].scheduled.len() {
        state.chaos_court_runs.get_mut(&run_id).unwrap().scheduled[index].at_ms = crate::now_ms();
    }
    assert!(
        state.chaos_court_runs[&run_id]
            .scheduled
            .iter()
            .any(|event| matches!(
                event.action,
                super::guild_challenge_chaos_court::Action::NextPhase { .. }
            )),
        "events={:?}",
        state.chaos_court_runs[&run_id].scheduled
    );
    state.tick_guild_challenge_chaos_court(run_id);
    assert_eq!(state.chaos_court_runs[&run_id].phase, 1);
    assert!(!state.chaos_court_runs[&run_id].transition);
    assert_eq!(
        state.guild_challenge_damage(run_id, runtime.boss, i64::MAX),
        state.monsters[&runtime.boss].hp - 40_000
    );
    state.monsters.get_mut(&runtime.boss).unwrap().hp = 10;
    state.tick_guild_challenge_chaos_court(run_id);
    assert!(state.chaos_court_runs[&run_id].transition);
    for index in 0..state.chaos_court_runs[&run_id].scheduled.len() {
        state.chaos_court_runs.get_mut(&run_id).unwrap().scheduled[index].at_ms = crate::now_ms();
    }
    state.tick_guild_challenge_chaos_court(run_id);
    state.tick_guild_challenge_chaos_court(run_id);
    assert_eq!(state.chaos_court_runs[&run_id].phase, 2);
    assert!(!state.chaos_court_runs[&run_id].transition);
    assert_eq!(
        state.guild_challenge_damage(run_id, runtime.boss, i64::MAX),
        state.monsters[&runtime.boss].hp
    );
    for session_id in [1, 2] {
        let role = state
            .sessions
            .get_mut(&session_id)
            .unwrap()
            .role
            .as_mut()
            .unwrap();
        role.dead = false;
        role.hp = 1_000_000;
        set_property(&mut role.properties, attr::HP, 1_000_000);
    }
    let movement = state.chaos_court_runs[&run_id].rotation()[0];
    state.chaos_court_runs.get_mut(&run_id).unwrap().next = 0;
    state.chaos_court_runs.get_mut(&run_id).unwrap().serial += 1;
    state.chaos_start_move(run_id, movement);
    let frames = outputs(&mut fixture.leader_frames);
    let show: ro3_proto::romsg::UseInSkillInfo = response(&frames, msg_id::USE_IN_SKILL);
    assert_eq!(show.skill_id, 6_207_801);
    let warning =
        ro3_data::boss_skill_effects::warning_shape(state.world_data.data(), 6_200_402).unwrap();
    assert_eq!(warning.duration_ms, 500);
    assert_eq!(warning.radius, 9.0);
    assert!(state.chaos_court_runs[&run_id]
        .scheduled
        .iter()
        .any(|event| {
            event.at_ms <= crate::now_ms() + warning.duration_ms
                && matches!(
                    event.action,
                    super::guild_challenge_chaos_court::Action::Hit {
                        skill: 6_200_401,
                        ..
                    }
                )
        }));
    state.chaos_start_move(run_id, super::guild_challenge_chaos_court::Move::Notes);
    let notes = state.chaos_court_runs[&run_id].summoned.clone();
    assert_eq!(notes.len(), 2);
    assert!(notes.iter().all(|uid| state.monsters[uid].scripted_idle));
    let red_note = notes
        .iter()
        .copied()
        .find(|uid| state.monsters[uid].template.npc_id == 6_020_013)
        .unwrap();
    assert!(
        !state.chaos_court_runs[&run_id].red.is_empty()
            || !state.chaos_court_runs[&run_id].blue.is_empty(),
        "red={:?} blue={:?} note={} sessions={:?}",
        state.chaos_court_runs[&run_id].red,
        state.chaos_court_runs[&run_id].blue,
        state.monsters[&red_note].template.npc_id,
        [1, 2]
            .into_iter()
            .map(|session_id| {
                let session = &state.sessions[&session_id];
                let role = session.role.as_ref().unwrap();
                (
                    session_id,
                    role.scene,
                    role.instance_id,
                    role.dead,
                    role.scene_loading,
                )
            })
            .collect::<Vec<_>>()
    );
    let red_session = [1, 2]
        .into_iter()
        .find(|session_id| {
            state.guild_challenge_chaos_court_note_damage(run_id, red_note, *session_id, 100) == 100
        })
        .unwrap();
    let other_session = if red_session == 1 { 2 } else { 1 };
    assert_eq!(
        state.guild_challenge_chaos_court_note_damage(run_id, red_note, other_session, 100),
        0
    );
    let at = state.monsters[&red_note].pos;
    state
        .sessions
        .get_mut(&red_session)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .pos = at;
    state.tick_guild_challenge_chaos_court(run_id);
    state.tick_guild_challenge_chaos_court(run_id);
    assert!(!state.monsters.contains_key(&red_note));
    let blue_note = notes.iter().copied().find(|uid| *uid != red_note).unwrap();
    for index in 0..state.chaos_court_runs[&run_id].scheduled.len() {
        state.chaos_court_runs.get_mut(&run_id).unwrap().scheduled[index].at_ms = crate::now_ms();
    }
    state.tick_guild_challenge_chaos_court(run_id);
    assert!(!state.monsters.contains_key(&blue_note));
    assert!(state.chaos_court_runs[&run_id].red.is_empty());
    assert!(state.chaos_court_runs[&run_id].blue.is_empty());
    state.cleanup_guild_challenge_chaos_court(run_id);
    assert!(!state.chaos_court_runs.contains_key(&run_id));
    assert!(!state
        .monsters
        .values()
        .any(|unit| unit.instance_id == run_id && unit.template.npc_id != 6_020_004));
    let _ = fixture.cleanup;
}

async fn melody_opening_fixture() -> (Fixture, i64, i64) {
    let (mut fixture, run_id, boss) = melody_fixture().await;
    let root = fixture.cleanup.0.clone();
    let npc_path = root.join("data/config/NPCConfig.json");
    let mut npcs: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&npc_path).unwrap()).unwrap();
    for npc in [6_000_016, 6_000_017] {
        npcs[npc.to_string()] = serde_json::json!({
            "_iID":npc,"_iNPCType":2,"_iCamp":3,"_iNoSelected":1
        });
    }
    npcs["6000041"]["_kSkills"] = serde_json::json!([6_001_001, 6_009_001]);
    std::fs::write(npc_path, serde_json::to_vec(&npcs).unwrap()).unwrap();
    let skill_path = root.join("data/config/SkillConfig.json");
    let mut skills: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&skill_path).unwrap()).unwrap();
    skills["6009001"] = serde_json::json!({
        "_iID":6009001,"_iCD":0,"_iActionTime":1000,"_iScriptShow":60090,
        "_iDmgType":1,"_iRangeType":2,"_iRelease":2,"_iTargetMax":10,
        "_kDamageParam1":[1000],"_kScriptLogic":"s01_gve01_SKILL09_1_Test"
    });
    std::fs::write(skill_path, serde_json::to_vec(&skills).unwrap()).unwrap();
    std::fs::create_dir_all(root.join("data/skills")).unwrap();
    std::fs::write(
        root.join("data/skills/skill_60090.json"),
        serde_json::to_vec(&serde_json::json!({
            "60090":{"m_kAtkPoints":[0.0],"m_kState":{"Time":[0.0,0.0,1.0]}}
        }))
        .unwrap(),
    )
    .unwrap();
    let mut buffs: serde_json::Value = serde_json::json!({});
    for config in [6_000_102, 6_000_303, 6_000_601, 6_000_701] {
        buffs[config.to_string()] = serde_json::json!({
            "_iID":config,"_iBuffID":config % 10000,"_iTime":60000,"_iSceneClear":1
        });
    }
    std::fs::write(
        root.join("data/config/BuffConfig.json"),
        serde_json::to_vec(&buffs).unwrap(),
    )
    .unwrap();
    let mut scene: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("data/sceneeditor/map_gc.json")).unwrap())
            .unwrap();
    let mut points = scene["m_kAllPoints"].as_object().unwrap().clone();
    for point in 43..=57 {
        points.insert(
            point.to_string(),
            serde_json::json!({
                "position":{"x":164.0 + (point - 43) as f64,"y":0.0,"z":192.0},
                "direction":0.0,"monsterType":0
            }),
        );
    }
    points.remove("47");
    scene["m_kAllPoints"] = serde_json::Value::Object(points);
    std::fs::write(
        root.join("data/sceneeditor/map_gc.json"),
        serde_json::to_vec(&scene).unwrap(),
    )
    .unwrap();
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        root.join("data"),
    ))));
    for session_id in [1, 2] {
        let role = fixture
            .state
            .sessions
            .get_mut(&session_id)
            .unwrap()
            .role
            .as_mut()
            .unwrap();
        role.pos = [0.0, 0.0, 0.0];
        role.hp = 1_000_000;
        set_property(&mut role.properties, attr::MAX_HP, 1_000_000);
        set_property(&mut role.properties, attr::HP, 1_000_000);
    }
    let max_hp = fixture.state.monsters[&boss].template.max_hp;
    fixture.state.melody_runs.get_mut(&run_id).unwrap().next = 4;
    fixture
        .state
        .melody_runs
        .get_mut(&run_id)
        .unwrap()
        .guard_triggered
        .set(true);
    fixture.state.melody_runs.get_mut(&run_id).unwrap().guard_hp =
        super::guild_challenge_melody::hp_at(max_hp, 3_000);
    fixture.state.monsters.get_mut(&boss).unwrap().hp =
        super::guild_challenge_melody::hp_at(max_hp, 3_000);
    fixture.state.tick_guild_challenge_melody(run_id);
    assert!(fixture.state.melody_staff_runs.contains_key(&run_id));
    assert_eq!(fixture.state.melody_staff_runs[&run_id].skill, 6_009_001);
    outputs(&mut fixture.leader_frames);
    outputs(&mut fixture.member_frames);
    (fixture, run_id, boss)
}

#[tokio::test]
async fn melody_opening_sparse_points_and_single_colour_drop_correct_notes() {
    let (mut fixture, run_id, _boss) = melody_opening_fixture().await;
    fixture
        .state
        .melody_staff_runs
        .get_mut(&run_id)
        .unwrap()
        .started_ms = crate::now_ms().saturating_sub(7_000);
    fixture.state.tick_guild_challenge_melody_staff(run_id);
    let staff = &fixture.state.melody_staff_runs[&run_id];
    let counts = [0, 1].map(|colour| {
        staff
            .notes
            .iter()
            .filter(|note| note.colour == colour && note.fade_at_ms == 0)
            .count()
    });
    assert_eq!(counts, [1, 1]);
    let notes = fixture.state.melody_staff_runs[&run_id].notes.clone();
    for note in &notes {
        let point = fixture.state.world_data.map(3011130).points[&note.point];
        assert_eq!(note.pos, [point.x, point.y, point.z]);
    }
    let leader_frames = outputs(&mut fixture.leader_frames);
    let member_frames = outputs(&mut fixture.member_frames);
    for session_id in [1, 2] {
        let colour = fixture.state.melody_staff_colour(session_id).unwrap();
        let frames = if session_id == 1 {
            &leader_frames
        } else {
            &member_frames
        };
        let prompts = frames
            .iter()
            .filter(|(id, _)| *id == scripted::SYSTEM_BOARD_CAST_MSG)
            .filter_map(|(_, body)| {
                ro3_proto::romsg::SystemBoardCastMsgNtf::decode(body.as_slice()).ok()
            })
            .map(|notice| notice.chat_id)
            .collect::<Vec<_>>();
        assert_eq!(
            prompts,
            vec![if colour == 0 { 4_200_003 } else { 4_200_004 }]
        );
    }
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn melody_opening_failed_cleanup_restores_boss_and_forms() {
    let (mut fixture, run_id, boss) = melody_opening_fixture().await;
    let raised = fixture.state.melody_staff_runs[&run_id].raised;
    fixture
        .state
        .melody_staff_runs
        .get_mut(&run_id)
        .unwrap()
        .started_ms = crate::now_ms().saturating_sub(1_000);
    fixture.state.tick_guild_challenge_melody_staff(run_id);
    assert!(raised || fixture.state.melody_staff_runs[&run_id].raised);
    fixture.state.aoi.insert(
        1,
        [crate::aoi::Entity::Role(fixture.leader_id())]
            .into_iter()
            .collect(),
    );
    fixture.state.scenes.entry(3011130).or_default().insert(1);
    fixture.state.cleanup_guild_challenge_melody_staff(run_id);
    assert!(!fixture.state.melody_staff_runs.contains_key(&run_id));
    assert!(!fixture.state.monsters[&boss].scripted_idle);
    assert!(fixture.state.monsters[&boss].busy_until_ms >= crate::now_ms());
    assert!(fixture.state.melody_staff_runs.is_empty());
    assert!(fixture.state.sessions[&1]
        .role
        .as_ref()
        .unwrap()
        .buffs
        .iter()
        .all(|buff| !super::guild_challenge_melody_staff::is_note_buff(buff.config_id)));
    fixture.state.guild_challenge.runs.remove(&run_id);
    give_test_buff(&mut fixture.state, 1, 6_000_102, 60_000);
    fixture.state.melody_staff_runs.insert(
        run_id,
        super::guild_challenge_melody_staff::StaffRun::new(boss, 6_009_001, crate::now_ms()),
    );
    fixture
        .state
        .melody_staff_runs
        .get_mut(&run_id)
        .unwrap()
        .staged
        .insert(1, 1);
    fixture.state.cleanup_guild_challenge_melody_staff(run_id);
    assert!(!fixture.state.melody_staff_runs.contains_key(&run_id));
    assert!(fixture.state.sessions[&1]
        .role
        .as_ref()
        .unwrap()
        .buffs
        .iter()
        .all(|buff| !super::guild_challenge_melody_staff::is_note_buff(buff.config_id)));
    let frames = outputs(&mut fixture.leader_frames);
    assert!(frames.iter().any(|(id, body)| {
        *id == msg_id::AOI_ATTR_CHANGE
            && ro3_proto::romsg::AoiAttrChange::decode(body.as_slice()).is_ok_and(|change| {
                change.entity_uuid == fixture.leader_id() as u64
                    && change
                        .property
                        .iter()
                        .any(|property| property.idx == 2706 && property.data == 0)
            })
    }));
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn melody_opening_without_movement_skill_fails_closed() {
    let (mut fixture, run_id, _boss) = melody_opening_fixture().await;
    let root = fixture.cleanup.0.clone();
    let path = root.join("data/config/SkillConfig.json");
    let mut skills: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    skills["6009001"]["_kScriptLogic"] = serde_json::json!("S01_gve01_other");
    std::fs::write(path, serde_json::to_vec(&skills).unwrap()).unwrap();
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        root.join("data"),
    ))));
    fixture.state.melody_staff_runs.remove(&run_id);
    fixture
        .state
        .melody_runs
        .get_mut(&run_id)
        .unwrap()
        .movement_started = false;
    fixture
        .state
        .monsters
        .get_mut(&_boss)
        .unwrap()
        .scripted_idle = false;
    fixture
        .state
        .monsters
        .get_mut(&_boss)
        .unwrap()
        .busy_until_ms = 0;
    let melody = fixture.state.melody_runs.get(&run_id).unwrap();
    let now = crate::now_ms();
    assert!(melody.hold_until_ms > now);
    assert!(!fixture
        .state
        .begin_guild_challenge_melody_staff(run_id, now));
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn melody_opening_preserves_npc_skill_order() {
    let (mut fixture, run_id, boss) = melody_opening_fixture().await;
    let root = fixture.cleanup.0.clone();
    install_melody_opening_data(&root, &mut fixture.state, &[6_009_001, 6_009_002]);
    let npc_path = root.join("data/config/NPCConfig.json");
    let mut npcs: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&npc_path).unwrap()).unwrap();
    npcs["6000041"]["_kSkills"] = serde_json::json!([6_001_001, 6_009_002, 6_009_001]);
    std::fs::write(npc_path, serde_json::to_vec(&npcs).unwrap()).unwrap();
    let skill_path = root.join("data/config/SkillConfig.json");
    let mut skills: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&skill_path).unwrap()).unwrap();
    skills["6009002"] = serde_json::json!({
        "_iID":6009002,"_iCD":0,"_iActionTime":1000,"_iScriptShow":60090,
        "_iDmgType":1,"_iRangeType":2,"_iRelease":2,"_iTargetMax":10,
        "_kDamageParam1":[1000],"_kScriptLogic":"s01_gve01_SKILL09_1_Test"
    });
    std::fs::write(skill_path, serde_json::to_vec(&skills).unwrap()).unwrap();
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        root.join("data"),
    ))));
    fixture.state.melody_staff_runs.remove(&run_id);
    fixture
        .state
        .melody_runs
        .get_mut(&run_id)
        .unwrap()
        .movement_started = false;
    fixture.state.monsters.get_mut(&boss).unwrap().scripted_idle = false;
    fixture.state.monsters.get_mut(&boss).unwrap().busy_until_ms = 0;
    assert!(fixture
        .state
        .begin_guild_challenge_melody_staff(run_id, crate::now_ms()));
    assert_eq!(fixture.state.melody_staff_runs[&run_id].skill, 6_009_002);
    let _ = fixture.cleanup;
}

fn install_melody_opening_data(
    root: &std::path::Path,
    state: &mut crate::LoopState,
    movement_skills: &[i64],
) {
    let npc_path = root.join("data/config/NPCConfig.json");
    let mut npcs: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&npc_path).unwrap()).unwrap();
    for npc in [6_000_016, 6_000_017] {
        npcs[npc.to_string()] = serde_json::json!({
            "_iID":npc,"_iNPCType":2,"_iCamp":3,"_iNoSelected":1
        });
    }
    npcs["6000041"]["_kSkills"] = serde_json::json!([6_001_001, 6_009_001, 6_009_002]);
    std::fs::write(npc_path, serde_json::to_vec(&npcs).unwrap()).unwrap();
    let skill_path = root.join("data/config/SkillConfig.json");
    let mut skills: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&skill_path).unwrap()).unwrap();
    for skill in movement_skills {
        let script = if *skill == 6_009_001 { 60_090 } else { 60_091 };
        skills[skill.to_string()] = serde_json::json!({
            "_iID":skill,"_iCD":0,"_iActionTime":1000,"_iScriptShow":script,
            "_iDmgType":1,"_iRangeType":2,"_iRelease":2,"_iTargetMax":10,
            "_kDamageParam1":[1000],
            "_kScriptLogic":if *skill == 6_009_001 {
                "S01_gve01_skill09_1"
            } else {
                "s01_gve01_SKILL09_1_Test"
            }
        });
        std::fs::create_dir_all(root.join("data/skills")).unwrap();
        std::fs::write(
            root.join(format!("data/skills/skill_{script}.json")),
            serde_json::to_vec(&serde_json::json!({
                script.to_string():{
                    "m_kAtkPoints":[0.0],"m_kState":{"Time":[0.0,0.0,1.0]}
                }
            }))
            .unwrap(),
        )
        .unwrap();
    }
    std::fs::write(skill_path, serde_json::to_vec(&skills).unwrap()).unwrap();
    let mut buffs: serde_json::Value = serde_json::json!({});
    for config in [6_000_102, 6_000_303, 6_000_601, 6_000_701] {
        buffs[config.to_string()] = serde_json::json!({
            "_iID":config,"_iBuffID":config % 10000,"_iTime":60000,"_iSceneClear":1
        });
    }
    std::fs::write(
        root.join("data/config/BuffConfig.json"),
        serde_json::to_vec(&buffs).unwrap(),
    )
    .unwrap();
    let mut scene: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("data/sceneeditor/map_gc.json")).unwrap())
            .unwrap();
    let mut points = scene["m_kAllPoints"].as_object().unwrap().clone();
    for point in 43..=57 {
        points.insert(
            point.to_string(),
            serde_json::json!({
                "position":{"x":164.0 + (point - 43) as f64,"y":0.0,"z":192.0},
                "direction":0.0,"monsterType":0
            }),
        );
    }
    scene["m_kAllPoints"] = serde_json::Value::Object(points);
    scene["m_kGroups"] = serde_json::json!({
        "melody": {"Id":43,"itemIdList":(43..=57).map(|point| serde_json::json!(point)).collect::<Vec<_>>()}
    });
    std::fs::write(
        root.join("data/sceneeditor/map_gc.json"),
        serde_json::to_vec(&scene).unwrap(),
    )
    .unwrap();
    state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        root.join("data"),
    ))));
}

#[tokio::test]
async fn melody_opening_late_reconnect_receives_rebuilt_boss() {
    let (mut fixture, run_id, boss) = melody_opening_fixture().await;
    fixture
        .state
        .melody_staff_runs
        .get_mut(&run_id)
        .unwrap()
        .finish_ms = crate::now_ms();
    fixture.state.tick_guild_challenge_melody_staff(run_id);
    assert!(fixture.state.melody_staff_rebuilds.contains_key(&run_id));
    fixture.state.sync_guild_challenge_melody_staff(1);
    fixture
        .state
        .melody_staff_rebuilds
        .get_mut(&run_id)
        .unwrap()
        .1 = crate::now_ms();
    outputs(&mut fixture.leader_frames);
    fixture.state.tick_guild_challenge_melody_staff(run_id);
    assert!(fixture.state.aoi[&1].contains(&crate::aoi::Entity::Monster(boss)));
    let frames = outputs(&mut fixture.leader_frames);
    assert!(frames.iter().any(|(id, body)| {
        *id == msg_id::SYNC_AOI_VIEW
            && ro3_proto::romsg::AoIViewChangeData::decode(body.as_slice())
                .is_ok_and(|view| view.bases.iter().any(|base| base.uuid == boss as u64))
    }));
    assert!(!fixture.state.monsters[&boss].scripted_idle);
    let _ = fixture.cleanup;
}

fn give_test_buff(state: &mut LoopState, session_id: u64, config_id: i32, duration_ms: u64) {
    let role = state
        .sessions
        .get_mut(&session_id)
        .unwrap()
        .role
        .as_mut()
        .unwrap();
    let now = crate::now_ms();
    role.buffs.push(crate::ActiveBuff {
        guid: state.buff_serial,
        config_id,
        expire_ms: now + duration_ms,
        duration_ms: duration_ms as i64,
        pile: 1,
        source_id: role.row.id,
        shield: 0,
        state: 0,
        periodic_source: None,
        cooked_food_attribute: None,
        next_periodic_ms: 0,
    });
    state.buff_serial += 1;
}

#[tokio::test]
async fn chaos_court_member_cleanup_removes_buffs_and_transform() {
    let (mut fixture, run_id, _boss) = chaos_court_fixture().await;
    fixture.state.aoi.insert(
        1,
        [crate::aoi::Entity::Role(fixture.leader_id())]
            .into_iter()
            .collect(),
    );
    fixture.state.scenes.entry(3011110).or_default().insert(1);
    give_test_buff(&mut fixture.state, 1, 6_000_102, 60_000);
    give_test_buff(&mut fixture.state, 1, 6_205_201, 60_000);
    fixture.state.chaos_open_lope_window(run_id, 60_000);
    fixture.state.cleanup_guild_challenge_chaos_court_member(1);
    let role = fixture.state.sessions[&1].role.as_ref().unwrap();
    assert!(role
        .buffs
        .iter()
        .all(|buff| !matches!(buff.config_id, 6_000_102 | 6_205_201)));
    let frames = outputs(&mut fixture.leader_frames);
    assert!(frames.iter().any(|(id, body)| {
        *id == msg_id::AOI_ATTR_CHANGE
            && ro3_proto::romsg::AoiAttrChange::decode(body.as_slice()).is_ok_and(|change| {
                change.entity_uuid == role.row.id as u64
                    && change
                        .property
                        .iter()
                        .any(|property| property.idx == 2706 && property.data == 0)
            })
    }));
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn chaos_court_reconnect_restores_colour_without_repeated_form_broadcasts() {
    let (mut fixture, run_id, _boss) = chaos_court_fixture().await;
    fixture.state.aoi.insert(
        1,
        [crate::aoi::Entity::Role(fixture.leader_id())]
            .into_iter()
            .collect(),
    );
    fixture.state.scenes.entry(3011110).or_default().insert(1);
    let member_role = fixture.state.sessions[&2].role.as_ref().unwrap().row.id;
    fixture.state.aoi.insert(
        2,
        [crate::aoi::Entity::Role(member_role)]
            .into_iter()
            .collect(),
    );
    fixture.state.scenes.entry(3011110).or_default().insert(2);
    fixture
        .state
        .chaos_court_runs
        .get_mut(&run_id)
        .unwrap()
        .blue_roles
        .insert(member_role);
    give_test_buff(&mut fixture.state, 2, 6_000_501, 60_000);
    fixture.state.sync_guild_challenge_chaos_court(2);
    assert!(fixture.state.sessions[&2]
        .role
        .as_ref()
        .unwrap()
        .buffs
        .iter()
        .any(|buff| buff.config_id == 6_000_501));
    let frames = outputs(&mut fixture.member_frames);
    assert!(frames.iter().any(|(id, body)| {
        *id == msg_id::AOI_ATTR_CHANGE
            && ro3_proto::romsg::AoiAttrChange::decode(body.as_slice()).is_ok_and(|change| {
                change.entity_uuid == member_role as u64
                    && change
                        .property
                        .iter()
                        .any(|property| property.idx == 2706 && property.data == 11)
            })
    }));
    outputs(&mut fixture.leader_frames);
    outputs(&mut fixture.member_frames);
    for _ in 0..3 {
        fixture.state.tick_guild_challenge_chaos_court(run_id);
    }
    let frames = outputs(&mut fixture.leader_frames);
    let member_frames = outputs(&mut fixture.member_frames);
    for session_frames in [&frames, &member_frames] {
        assert!(!session_frames
            .iter()
            .any(|(id, _)| *id == msg_id::AOI_ATTR_CHANGE));
    }
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn chaos_court_bagpipe_selects_only_the_nearest_ten_players() {
    let (mut fixture, run_id, boss) = chaos_court_fixture().await;
    let state = &mut fixture.state;
    let base_pos = state.monsters[&boss].pos;
    state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .pos = base_pos;
    state
        .sessions
        .get_mut(&2)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .pos = base_pos;
    for index in 0_u64..10 {
        let mut session = state.sessions[&2].clone();
        session.id = 100 + index;
        let role = session.role.as_mut().unwrap();
        role.row.id += 1_000 + index as i64;
        role.pos = [base_pos[0] + index as f32 + 1.0, base_pos[1], base_pos[2]];
        state.role_owner.insert(role.row.id, session.id);
        state.sessions.insert(session.id, session);
        state.live_transports.insert(100 + index);
        let run = state.guild_challenge.runs.get_mut(&run_id).unwrap();
        run.members.push(100 + index);
        run.loaded.insert(100 + index);
        state
            .guild_challenge
            .runs_by_session
            .insert(100 + index, run_id);
    }
    state.chaos_start_move(run_id, super::guild_challenge_chaos_court::Move::Bagpipe);
    state.chaos_court_runs[&run_id]
        .scheduled
        .iter()
        .find_map(|event| match &event.action {
            super::guild_challenge_chaos_court::Action::BagpipeHit { .. } => Some(()),
            _ => None,
        })
        .unwrap();
    let before = state.sessions[&109].role.as_ref().unwrap().hp;
    state.chaos_bagpipe_hit(run_id, boss, 6_200_001);
    assert_eq!(state.sessions[&109].role.as_ref().unwrap().hp, before);
    assert!(state.sessions[&100].role.as_ref().unwrap().hp < before);
    assert!(state.sessions[&1].role.as_ref().unwrap().hp < before);
    assert!(state.sessions[&2].role.as_ref().unwrap().hp < before);
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn chaos_court_bubble_shuffle_uses_the_requested_instance_rng() {
    let (mut fixture, run_id, boss) = chaos_court_fixture().await;
    let state = &mut fixture.state;
    let mut second_run = state.guild_challenge.runs[&run_id].clone();
    let second_id = run_id + 10_000;
    second_run.id = second_id;
    state.guild_challenge.runs.insert(second_id, second_run);
    let mut second_runtime = super::guild_challenge_chaos_court::ChaosRun::new(boss, 123);
    second_runtime.rng = rand::SeedableRng::seed_from_u64(999);
    state.chaos_court_runs.insert(second_id, second_runtime);
    state.chaos_court_runs.get_mut(&run_id).unwrap().rng = rand::SeedableRng::seed_from_u64(999);
    let baseline_second = state.chaos_bubble_points(second_id);
    state.chaos_court_runs.get_mut(&run_id).unwrap().rng = rand::SeedableRng::seed_from_u64(999);
    let first = state.chaos_bubble_points(run_id);
    assert_eq!(first, baseline_second);
    let next_first = state.chaos_bubble_points(run_id);
    assert_ne!(first, next_first);
    state.chaos_court_runs.get_mut(&second_id).unwrap().rng = rand::SeedableRng::seed_from_u64(999);
    assert_eq!(state.chaos_bubble_points(second_id), baseline_second);
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn chaos_court_sequential_shockwaves_spawn_and_remove_each_ring() {
    let (mut fixture, run_id, boss) = chaos_court_fixture().await;
    let root = fixture.cleanup.0.clone();
    let path = root.join("data/config/SkillConfig.json");
    let mut skills: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    skills["6203801"] = serde_json::json!({
        "_iID":6203801,"_iCD":0,"_iActionTime":1000,"_iDmgType":1,
        "_iRangeType":2,"_iRelease":2,"_kDamageParam1":[1000],"_kLogicData":[2,250]
    });
    std::fs::write(path, serde_json::to_vec(&skills).unwrap()).unwrap();
    fixture.state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
        root.join("data"),
    ))));
    let state = &mut fixture.state;
    state.chaos_start_move(
        run_id,
        super::guild_challenge_chaos_court::Move::Shockwaves(6_203_801),
    );
    let wave_rings = state.chaos_court_runs[&run_id]
        .scheduled
        .iter()
        .filter(|event| {
            matches!(
                event.action,
                super::guild_challenge_chaos_court::Action::WaveRing { .. }
            )
        })
        .count();
    assert_eq!(wave_rings, 2);
    for event in &mut state.chaos_court_runs.get_mut(&run_id).unwrap().scheduled {
        event.at_ms = crate::now_ms();
    }
    state.chaos_run_scheduled(run_id);
    assert!(state
        .monsters
        .values()
        .any(|unit| unit.template.npc_id == 6_020_015));
    state.melody_lope_air.insert(1, crate::now_ms() + 1_000);
    let leader_hp = state.sessions[&1].role.as_ref().unwrap().hp;
    let member_hp = state.sessions[&2].role.as_ref().unwrap().hp;
    state.chaos_hit(
        run_id,
        boss,
        6_203_801,
        super::guild_challenge_chaos_court::Shape::NotLopeAir,
        state.monsters[&boss].pos,
        0.0,
        0,
    );
    assert_eq!(state.sessions[&1].role.as_ref().unwrap().hp, leader_hp);
    assert!(state.sessions[&2].role.as_ref().unwrap().hp < member_hp);
    for event in &mut state.chaos_court_runs.get_mut(&run_id).unwrap().scheduled {
        event.at_ms = crate::now_ms();
    }
    state.chaos_run_scheduled(run_id);
    assert!(!state
        .monsters
        .values()
        .any(|unit| unit.template.npc_id == 6_020_015));
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn chaos_court_spotlight_and_jellyfish_protect_their_safe_zones() {
    let (mut fixture, run_id, boss) = chaos_court_fixture().await;
    let state = &mut fixture.state;
    state.chaos_court_runs.get_mut(&run_id).unwrap().phase = 1;
    state.chaos_start_move(
        run_id,
        super::guild_challenge_chaos_court::Move::Spotlight(6_206_401),
    );
    let lights = state.chaos_court_runs[&run_id].summoned.clone();
    assert_eq!(lights.len(), 3);
    let safe = state.monsters[&lights[0]].pos;
    state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .pos = safe;
    state
        .sessions
        .get_mut(&2)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .pos = [0.0, 0.0, 0.0];
    for session_id in [1, 2] {
        let role = state
            .sessions
            .get_mut(&session_id)
            .unwrap()
            .role
            .as_mut()
            .unwrap();
        role.dead = false;
        role.hp = 1_000_000;
        set_property(&mut role.properties, attr::HP, 1_000_000);
    }
    let leader_hp = state.sessions[&1].role.as_ref().unwrap().hp;
    let member_hp = state.sessions[&2].role.as_ref().unwrap().hp;
    outputs(&mut fixture.leader_frames);
    outputs(&mut fixture.member_frames);
    state.chaos_hit(
        run_id,
        boss,
        6_206_401,
        super::guild_challenge_chaos_court::Shape::OutsideLights,
        [0.0; 3],
        0.0,
        0,
    );
    outputs(&mut fixture.leader_frames);
    outputs(&mut fixture.member_frames);
    assert_eq!(state.sessions[&1].role.as_ref().unwrap().hp, leader_hp);
    assert!(state.sessions[&2].role.as_ref().unwrap().hp < member_hp);
    state.chaos_clear_all(run_id);

    state.chaos_start_move(run_id, super::guild_challenge_chaos_court::Move::Jellyfish);
    let units = state.chaos_court_runs[&run_id].summoned.clone();
    let field = units
        .iter()
        .copied()
        .find(|uid| state.monsters[uid].template.npc_id == 6_020_016)
        .unwrap();
    let field_pos = state.monsters[&field].pos;
    state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .pos = field_pos;
    state
        .sessions
        .get_mut(&2)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .pos = [0.0, 0.0, 0.0];
    for session_id in [1, 2] {
        let role = state
            .sessions
            .get_mut(&session_id)
            .unwrap()
            .role
            .as_mut()
            .unwrap();
        role.dead = false;
        role.hp = 1_000_000;
        set_property(&mut role.properties, attr::HP, 1_000_000);
    }
    let leader_hp = state.sessions[&1].role.as_ref().unwrap().hp;
    let member_hp = state.sessions[&2].role.as_ref().unwrap().hp;
    outputs(&mut fixture.leader_frames);
    outputs(&mut fixture.member_frames);
    state.chaos_hit(
        run_id,
        boss,
        6_207_101,
        super::guild_challenge_chaos_court::Shape::OutsideField,
        [0.0; 3],
        0.0,
        0,
    );
    outputs(&mut fixture.leader_frames);
    outputs(&mut fixture.member_frames);
    assert_eq!(state.sessions[&1].role.as_ref().unwrap().hp, leader_hp);
    assert!(state.sessions[&2].role.as_ref().unwrap().hp < member_hp);
    for event in &mut state.chaos_court_runs.get_mut(&run_id).unwrap().scheduled {
        event.at_ms = crate::now_ms();
    }
    state.tick_guild_challenge_chaos_court(run_id);
    assert!(!state.monsters.contains_key(&field));
    assert!(state.chaos_court_runs[&run_id].summoned.is_empty());
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn chaos_court_shockwaves_open_lope_and_music_box_cleans_up() {
    let (mut fixture, run_id, _boss) = chaos_court_fixture().await;
    let state = &mut fixture.state;
    state.aoi.insert(
        1,
        [crate::aoi::Entity::Role(
            state.sessions[&1].role.as_ref().unwrap().row.id,
        )]
        .into_iter()
        .collect(),
    );
    state.scenes.entry(3011110).or_default().insert(1);
    state.chaos_start_move(
        run_id,
        super::guild_challenge_chaos_court::Move::Shockwaves(6_203_901),
    );
    assert!(state.guild_challenge_lope_active(1));
    assert!(state.sessions[&1]
        .role
        .as_ref()
        .unwrap()
        .buffs
        .iter()
        .any(|buff| buff.config_id == 6_000_001));
    let frames = outputs(&mut fixture.leader_frames);
    assert!(frames.iter().any(|(id, body)| {
        *id == msg_id::AOI_ATTR_CHANGE
            && ro3_proto::romsg::AoiAttrChange::decode(body.as_slice()).is_ok_and(|change| {
                change
                    .property
                    .iter()
                    .any(|property| property.idx == 2706 && property.data == 12)
            })
    }));
    assert!(state
        .monsters
        .values()
        .any(|unit| unit.template.npc_id == 6_020_015));
    state.chaos_clear_all(run_id);

    state.chaos_start_move(run_id, super::guild_challenge_chaos_court::Move::MusicBox);
    let music_boxes = state.chaos_court_runs[&run_id].summoned.clone();
    assert_eq!(music_boxes.len(), 3);
    for event in &mut state.chaos_court_runs.get_mut(&run_id).unwrap().scheduled {
        event.at_ms = crate::now_ms();
    }
    state.tick_guild_challenge_chaos_court(run_id);
    assert!(music_boxes
        .iter()
        .all(|uid| !state.monsters.contains_key(uid)));
    assert!(state.chaos_court_runs[&run_id].summoned.is_empty());
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn chaos_court_random_selection_advances_and_boss_rotation_is_restored() {
    let (mut fixture, run_id, boss) = chaos_court_fixture().await;
    let state = &mut fixture.state;
    assert!(state.monsters[&boss].boss_rotation.is_none());
    let saved = state.chaos_court_runs[&run_id].boss_rotation.clone();
    let skills = saved.as_ref().unwrap().runtime.book.skills.clone();
    assert!(skills.iter().any(|skill| skill.id == 6_204_502));
    state.chaos_open_lope_window(run_id, 60_000);
    assert_eq!(
        state.guild_challenge_cast_skill(1, 6_204_501),
        Some(4_122_201)
    );
    let run = state.guild_challenge.runs[&run_id].clone();
    let first = state.chaos_shuffled_fighters(&run, 1);
    let second = state.chaos_shuffled_fighters(&run, 1);
    let mut orders = std::collections::HashSet::new();
    for _ in 0..16 {
        orders.insert(state.chaos_shuffled_fighters(&run, 1)[0].0);
    }
    assert!(orders.len() > 1);
    assert!(!first.is_empty() && !second.is_empty());
    assert_eq!(
        format!("{:?}", state.chaos_court_runs[&run_id].boss_rotation),
        format!("{saved:?}")
    );
    state.cleanup_guild_challenge_chaos_court(run_id);
    assert_eq!(
        format!("{:?}", state.monsters[&boss].boss_rotation),
        format!("{saved:?}")
    );
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn whale_boss_self_and_hostile_buffs_use_upstream_targeting() {
    let mut fixture = whale_fixture().await;
    install_whale_buff_skills(&mut fixture);
    let run_id = enter_whale(&mut fixture).await;
    let boss = whale_boss_uid(&fixture, run_id);
    let book = ro3_data::boss_skills::BossSkillSets::new(
        fixture.state.world_data.data(),
        Default::default(),
    )
    .for_npc(6100000, 600101)
    .unwrap();
    let rotation =
        boss_skills::BossRotation::new(book, Default::default(), fixture.state.world_data.data())
            .unwrap();
    let skills = rotation.runtime.book.skills.clone();
    fixture.state.monsters.get_mut(&boss).unwrap().boss_rotation = Some(rotation);
    let template = fixture.state.monsters[&boss].template.clone();
    let center = fixture.state.monsters[&boss].pos;
    let leader = fixture.leader_id();
    let role = fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap();
    role.scene = 3011108;
    role.instance_id = run_id;
    role.scene_loading = false;
    role.dead = false;
    role.hp = 100;
    set_property(&mut role.properties, attr::HP, 100);
    role.pos = [center[0], center[1], center[2] + 4.0];

    let self_skill = skills.iter().find(|skill| skill.id == 6100020).unwrap();
    assert!(!self_skill.damages);
    assert!(!self_skill.hits_players);
    assert_eq!(self_skill.self_buffs.len(), 1);
    let mut hit = pending_boss_hit(
        fixture.state.world_data.data(),
        self_skill,
        1,
        0,
        leader,
        center,
        0.0,
    );
    fixture.state.resolve_boss_area_hit(boss, &template, hit);
    let first = fixture.state.monsters[&boss]
        .buffs
        .iter()
        .find(|buff| buff.config_id == 6100200)
        .unwrap()
        .clone();
    assert_eq!(fixture.state.sessions[&1].role.as_ref().unwrap().hp, 100);
    hit.first_hit = false;
    fixture.state.resolve_boss_area_hit(boss, &template, hit);
    let second = fixture.state.monsters[&boss]
        .buffs
        .iter()
        .find(|buff| buff.config_id == 6100200)
        .unwrap();
    assert_eq!(second.guid, first.guid);
    assert_eq!(second.expire_ms, first.expire_ms);
    assert_eq!(second.pile, first.pile);

    let hostile_skill = skills.iter().find(|skill| skill.id == 6100021).unwrap();
    assert!(!hostile_skill.damages);
    assert!(hostile_skill.hits_players);
    assert_eq!(hostile_skill.hostile_buffs.len(), 1);
    let hit = pending_boss_hit(
        fixture.state.world_data.data(),
        hostile_skill,
        2,
        0,
        leader,
        center,
        0.0,
    );
    fixture.state.resolve_boss_area_hit(boss, &template, hit);
    assert_eq!(fixture.state.sessions[&1].role.as_ref().unwrap().hp, 100);
    assert!(fixture.state.sessions[&1]
        .role
        .as_ref()
        .unwrap()
        .buffs
        .iter()
        .any(|buff| buff.config_id == 6100201 && buff.source_id == boss));
}

#[tokio::test]
async fn whale_cannons_open_the_grapple_and_board_the_boss_fight() {
    let mut fixture = whale_fixture().await;
    let run_id = enter_whale_cannons(&mut fixture).await;
    assert_eq!(
        fixture.state.guild_challenge.runs[&run_id]
            .whale
            .unwrap()
            .phase,
        1
    );
    assert!(fixture
        .state
        .monsters
        .values()
        .all(|unit| unit.instance_id != run_id || unit.scene != 3011108));
    let actors = &fixture.state.guild_challenge_actors[&run_id];
    assert!(actors.active().iter().any(|actor| actor.npc() == 6100012));
    assert!(!actors.active().iter().any(|actor| actor.npc() == 6100016));
    assert_eq!(
        interact_whale_actor(&mut fixture, run_id, 6100011, 6000014).result,
        war_machines::ERROR_NPC_PARAMETER
    );
    assert_eq!(
        interact_whale_actor(&mut fixture, run_id, 6100012, 6000015).result,
        0
    );
    assert!(fixture.state.guild_challenge.cannons.contains_key(&1));
    let frames = outputs(&mut fixture.leader_frames);
    let seat = response::<ro3_proto::romsg::InteractChangeNtf>(
        &frames,
        war_projectiles::MSG_INTERACT_CHANGE_NTF,
    );
    assert_eq!(
        seat.data_info.unwrap().e_type,
        ro3_proto::romsg::interact_info::EState::UpperCannon as i32
    );
    let fired_at = crate::now_ms();
    assert!(fixture.state.guild_challenge_cannon_fire(1, 6109201, 0));
    assert!(fixture.state.guild_challenge.cannon_cooldowns[&(1, 6109201)] >= fired_at + 500);
    assert_eq!(
        fixture.state.guild_challenge.runs[&run_id]
            .whale
            .unwrap()
            .weak,
        10
    );
    assert!(fixture.state.guild_challenge_cannon_action(1));
    assert_eq!(
        interact_whale_actor(&mut fixture, run_id, 6100012, 6000015).result,
        0
    );
    assert!(fixture.state.guild_challenge_cannon_fire(1, 6109201, 0));
    assert_eq!(
        fixture.state.guild_challenge.runs[&run_id]
            .whale
            .unwrap()
            .weak,
        10
    );
    fixture
        .state
        .guild_challenge
        .cannon_cooldowns
        .insert((1, 6109201), crate::now_ms() + 10_000);
    assert!(fixture.state.guild_challenge_cannon_fire(1, 6109201, 0));
    assert_eq!(
        fixture.state.guild_challenge.runs[&run_id]
            .whale
            .unwrap()
            .weak,
        10
    );
    fixture
        .state
        .guild_challenge
        .cannon_cooldowns
        .remove(&(1, 6109201));
    assert!(fixture.state.guild_challenge_cannon_action(1));
    board_whale(&mut fixture, run_id).await;
    assert_eq!(
        fixture.state.guild_challenge.runs[&run_id]
            .whale
            .unwrap()
            .passed,
        3
    );
    assert!(fixture.state.guild_challenge_actors[&run_id]
        .active()
        .iter()
        .any(|actor| actor.npc() == 6100016));
    let bosses = fixture
        .state
        .monsters
        .values()
        .filter(|unit| unit.template.npc_id == 6100000)
        .count();
    fixture
        .state
        .guild_challenge
        .runs
        .get_mut(&run_id)
        .unwrap()
        .members
        .push(2);
    fixture
        .state
        .guild_challenge
        .runs_by_session
        .insert(2, run_id);
    let member = fixture
        .state
        .sessions
        .get_mut(&2)
        .unwrap()
        .role
        .as_mut()
        .unwrap();
    member.instance_id = run_id;
    member.scene = 3011108;
    member.scene_loading = false;
    assert_eq!(
        interact_whale_actor_as(&mut fixture, run_id, 2, 6100016, 6000017).result,
        0
    );
    assert_eq!(
        fixture
            .state
            .monsters
            .values()
            .filter(|unit| unit.template.npc_id == 6100000)
            .count(),
        bosses
    );
    assert_eq!(
        fixture.state.sessions[&2].role.as_ref().unwrap().pos[0],
        150.0
    );
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn whale_rapid_fire_cannons_seat_fire_and_clean_up_with_the_back_fight() {
    let mut fixture = whale_fixture().await;
    let run_id = enter_whale(&mut fixture).await;
    assert_eq!(
        fixture.state.world_data.map(3011108).scene_groups.get(&71),
        Some(&vec![72, 73, 74, 75, 76])
    );
    assert_eq!(
        fixture.state.guild_challenge_actors[&run_id]
            .active()
            .iter()
            .filter(|actor| actor.npc() == 6100013)
            .count(),
        5
    );
    assert!(fixture.state.guild_challenge_actors[&run_id]
        .active()
        .iter()
        .any(|actor| actor.npc() == 6100016));
    let boss = whale_boss_uid(&fixture, run_id);
    assert!(!fixture.state.guild_challenge_cannon_fire(1, 6109301, boss));
    assert_eq!(
        interact_whale_actor(&mut fixture, run_id, 6100013, 6000016).result,
        0
    );
    assert_eq!(fixture.state.guild_challenge.cannons[&1].status, 16);
    {
        let role = fixture
            .state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap();
        role.control.forbidden |= crate::forbidden_mask(4);
    }
    assert!(fixture.state.guild_challenge_cannon_fire(1, 6109301, boss));
    assert!(fixture.state.pending_swings.is_empty());
    {
        let role = fixture
            .state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap();
        role.control.forbidden &= !crate::forbidden_mask(4);
    }
    assert!(!fixture.state.guild_challenge_cannon_fire(1, 6109201, boss));
    assert!(!fixture
        .state
        .guild_challenge_cannon_fire(1, 6109301, 999999));
    let hp = fixture.state.monsters[&boss].hp;
    {
        let role = fixture
            .state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap();
        crate::set_or_add_property(&mut role.properties, ro3_data::stats::attr::ATK, 1_000);
        crate::set_or_add_property(&mut role.properties, ro3_data::stats::attr::HIT, 1_000_000);
    }
    fixture.state.monsters.get_mut(&boss).unwrap().combat.flee = 0;
    assert!(fixture.state.guild_challenge_cannon_fire(1, 6109301, boss));
    assert_eq!(fixture.state.pending_swings.len(), 1);
    let swing = fixture.state.pending_swings.pop().unwrap();
    assert_eq!(swing.skill, 6109301);
    assert_eq!(swing.target, boss);
    fixture
        .state
        .resolve_player_swing(swing, crate::now_ms())
        .await;
    assert!(fixture.state.monsters[&boss].hp < hp);
    fixture
        .state
        .guild_challenge
        .cannon_cooldowns
        .insert((1, 6109301), crate::now_ms() + 10_000);
    assert!(fixture.state.guild_challenge_cannon_fire(1, 6109301, boss));
    assert!(fixture.state.pending_swings.is_empty());
    assert!(fixture.state.guild_challenge_cannon_action(1));
    fixture.state.clear_guild_challenge_whale_actors(run_id);
    assert!(fixture.state.guild_challenge_actors[&run_id]
        .active()
        .is_empty());
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn whaleback_sky_script_hits_each_front_and_mouths_are_invulnerable() {
    let mut fixture = whale_fixture().await;
    let run_id = enter_whale(&mut fixture).await;
    assert!(fixture.state.world_data.map(3011108).scene_groups[&98].contains(&99));
    assert!(ro3_data::MonsterTemplate::resolve(fixture.state.world_data.data(), 6090002).is_some());
    {
        let runtime = &fixture.state.whale_back[&run_id];
        assert_eq!(runtime.jellies.len(), 2);
        assert_eq!(runtime.mouths.len(), 1);
        for uid in runtime.jellies.keys().chain(runtime.mouths.keys()) {
            assert!(fixture.state.monsters[uid].scripted_idle);
        }
    }
    let jelly = *fixture.state.whale_back[&run_id]
        .jellies
        .keys()
        .next()
        .unwrap();
    let mouth = *fixture.state.whale_back[&run_id]
        .mouths
        .keys()
        .next()
        .unwrap();
    fixture.state.monsters.get_mut(&jelly).unwrap().combat.hit = 1_000_000;
    fixture.state.monsters.get_mut(&mouth).unwrap().combat.hit = 1_000_000;
    assert_eq!(
        fixture.state.guild_challenge_damage(run_id, mouth, 1_000),
        0
    );
    assert!(fixture.state.guild_challenge_blocks_death(run_id, mouth));
    {
        let role = fixture
            .state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap();
        role.pos = [150.0, 0.0, 100.0];
        role.hp = 1_000;
        crate::set_or_add_property(&mut role.properties, ro3_data::stats::attr::HP, 1_000);
        crate::set_or_add_property(&mut role.properties, ro3_data::stats::attr::FLEE, 0);
    }
    {
        let runtime = fixture.state.whale_back.get_mut(&run_id).unwrap();
        runtime.next_tick_ms = 0;
        for at in runtime.mouths.values_mut() {
            *at = crate::now_ms() + 60_000;
        }
        runtime.jellies.insert(jelly, 0);
    }
    fixture.state.tick_guild_challenge_whale_back(run_id);
    assert!(fixture.state.sessions[&1].role.as_ref().unwrap().hp < 1_000);
    {
        let role = fixture
            .state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap();
        role.pos = [300.0, 0.0, 100.0];
        role.hp = 1_000;
        crate::set_or_add_property(&mut role.properties, ro3_data::stats::attr::HP, 1_000);
        crate::set_or_add_property(&mut role.properties, ro3_data::stats::attr::FLEE, 0);
    }
    {
        let runtime = fixture.state.whale_back.get_mut(&run_id).unwrap();
        runtime.next_tick_ms = 0;
        runtime.jellies.insert(jelly, 0);
    }
    fixture.state.tick_guild_challenge_whale_back(run_id);
    assert_eq!(fixture.state.sessions[&1].role.as_ref().unwrap().hp, 1_000);
    {
        let runtime = fixture.state.whale_back.get_mut(&run_id).unwrap();
        runtime.next_tick_ms = 0;
        runtime.mouths.insert(mouth, 0);
    }
    fixture.state.tick_guild_challenge_whale_back(run_id);
    assert!(fixture.state.sessions[&1].role.as_ref().unwrap().hp < 1_000);
    let old_jellies = fixture.state.whale_back[&run_id]
        .jellies
        .keys()
        .copied()
        .collect::<Vec<_>>();
    for uid in old_jellies {
        fixture.state.remove_corpse(uid, crate::now_ms());
    }
    {
        let runtime = fixture.state.whale_back.get_mut(&run_id).unwrap();
        runtime.jellies.clear();
        runtime.next_tick_ms = 0;
    }
    fixture.state.tick_guild_challenge_whale_back(run_id);
    {
        let runtime = fixture.state.whale_back.get_mut(&run_id).unwrap();
        runtime.refill_ms = 1;
        runtime.next_tick_ms = 0;
    }
    let _ = outputs(&mut fixture.leader_frames);
    fixture.state.tick_guild_challenge_whale_back(run_id);
    {
        let runtime = &fixture.state.whale_back[&run_id];
        assert_eq!(runtime.jellies.len(), 2);
        assert_eq!(runtime.mouths.len(), 1);
        assert!(runtime.told_of_jellies.contains(&1));
    }
    assert_eq!(
        response::<ro3_proto::romsg::SystemBoardCastMsgNtf>(
            &outputs(&mut fixture.leader_frames),
            scripted::SYSTEM_BOARD_CAST_MSG
        )
        .chat_id,
        6100004
    );
    let scripted = fixture.state.whale_back[&run_id]
        .script_spawned
        .iter()
        .copied()
        .collect::<Vec<_>>();
    fixture.state.end_guild_challenge_whale_back(run_id);
    assert!(!fixture.state.whale_back.contains_key(&run_id));
    assert!(scripted
        .iter()
        .all(|uid| !fixture.state.monsters.contains_key(uid)));
    let _ = fixture.cleanup;
}

fn whale_back_cloud_count(fixture: &Fixture, run_id: i64) -> usize {
    fixture
        .state
        .guild_challenge_actors
        .get(&run_id)
        .map(|actors| {
            actors
                .active()
                .iter()
                .filter(|actor| actor.kind == scripted::ActorKind::Prop)
                .count()
        })
        .unwrap_or(0)
}

fn tick_whale_back_cloud(fixture: &mut Fixture, run_id: i64) {
    let runtime = fixture.state.whale_back.get_mut(&run_id).unwrap();
    runtime.next_tick_ms = 0;
    if let Some(cloud) = runtime.cloud.as_mut() {
        cloud.next_step_ms = 0;
    }
    fixture.state.tick_guild_challenge_whale_back(run_id);
}

#[tokio::test]
async fn whaleback_cloud_explosion_and_tracking_follow_then_clean_up() {
    let mut fixture = whale_fixture().await;
    let run_id = enter_whale(&mut fixture).await;
    let boss = whale_boss_uid(&fixture, run_id);
    let leader = fixture.leader_id();
    fixture.state.monsters.get_mut(&boss).unwrap().target = Some(leader);
    {
        let runtime = fixture.state.whale_back.get_mut(&run_id).unwrap();
        assert!(!runtime.easy);
        runtime.easy = true;
        runtime.next_tick_ms = 0;
        runtime.next_cloud_ms = 0;
    }
    fixture.state.tick_guild_challenge_whale_back(run_id);
    assert!(fixture.state.whale_back[&run_id].cloud.is_none());
    assert_eq!(whale_back_cloud_count(&fixture, run_id), 0);
    {
        let runtime = fixture.state.whale_back.get_mut(&run_id).unwrap();
        runtime.easy = false;
        runtime.next_tick_ms = 0;
        runtime.next_cloud_ms = 0;
    }
    let _ = outputs(&mut fixture.leader_frames);
    fixture.state.tick_guild_challenge_whale_back(run_id);
    {
        let runtime = &fixture.state.whale_back[&run_id];
        let cloud = runtime.cloud.as_ref().unwrap();
        assert_eq!(cloud.skill, 6100700);
        assert!(!cloud.tracking);
        let actors = &fixture.state.guild_challenge_actors[&run_id];
        let actor = actors
            .active()
            .iter()
            .find(|actor| actor.kind == scripted::ActorKind::Prop)
            .unwrap();
        assert_eq!(actor.npc(), 6100008);
        assert_eq!(actor.kind, scripted::ActorKind::Prop);
        let unique = actors
            .active()
            .iter()
            .map(|actor| actor.uid)
            .collect::<HashSet<_>>()
            .len();
        assert_eq!(unique, actors.active().len());
        let entity = scripted::actor_aoi_entity(actor);
        assert!(fixture
            .state
            .guild_challenge_actor_candidates(3011108, run_id)
            .iter()
            .any(|candidate| candidate.entity == entity));
        let base = fixture
            .state
            .scripted_actor_entity(3011108, actors, actor, crate::now_ms())
            .unwrap();
        assert_eq!(base.entity_type, 10);
    }
    {
        let role = fixture
            .state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap();
        role.pos = [500.0, 0.0, 100.0];
        role.hp = 500_000;
        crate::set_or_add_property(&mut role.properties, ro3_data::stats::attr::HP, 500_000);
    }
    for npc in [6100018, 6100019, 6100020] {
        {
            let runtime = fixture.state.whale_back.get_mut(&run_id).unwrap();
            runtime.next_tick_ms = 0;
            runtime.cloud.as_mut().unwrap().next_step_ms = 0;
        }
        fixture.state.tick_guild_challenge_whale_back(run_id);
        let actors = &fixture.state.guild_challenge_actors[&run_id];
        assert_eq!(
            actors
                .active()
                .iter()
                .find(|actor| actor.kind == scripted::ActorKind::Prop)
                .unwrap()
                .npc(),
            npc
        );
    }
    tick_whale_back_cloud(&mut fixture, run_id);
    assert_eq!(
        fixture.state.sessions[&1].role.as_ref().unwrap().hp,
        500_000
    );
    assert_eq!(whale_back_cloud_count(&fixture, run_id), 0);
    fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .pos = [150.0, 0.0, 100.0];
    {
        let runtime = fixture.state.whale_back.get_mut(&run_id).unwrap();
        runtime.next_tick_ms = 0;
        runtime.next_cloud_ms = 0;
    }
    fixture.state.tick_guild_challenge_whale_back(run_id);
    {
        let runtime = &fixture.state.whale_back[&run_id];
        let cloud = runtime.cloud.as_ref().unwrap();
        assert_eq!(cloud.skill, 6103300);
        assert!(cloud.tracking);
    }
    fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .pos = [154.0, 0.0, 100.0];
    tick_whale_back_cloud(&mut fixture, run_id);
    {
        let actors = &fixture.state.guild_challenge_actors[&run_id];
        let actor = actors
            .active()
            .iter()
            .find(|actor| actor.kind == scripted::ActorKind::Prop)
            .unwrap();
        let placement = actors.placement(actor.uid).unwrap();
        assert_eq!(actor.npc(), 6100018);
        assert!(
            (placement.pos[0] - 154.0).abs() < 0.001,
            "cloud x={} actor x={} role={:?}",
            fixture.state.whale_back[&run_id].cloud.as_ref().unwrap().x,
            placement.pos[0],
            fixture.state.sessions[&1].role.as_ref().unwrap().pos
        );
    }
    tick_whale_back_cloud(&mut fixture, run_id);
    tick_whale_back_cloud(&mut fixture, run_id);
    tick_whale_back_cloud(&mut fixture, run_id);
    assert!(fixture.state.sessions[&1].role.as_ref().unwrap().hp < 500_000);
    assert_eq!(whale_back_cloud_count(&fixture, run_id), 0);
    fixture.state.end_guild_challenge_whale_back(run_id);
    assert!(!fixture.state.whale_back.contains_key(&run_id));
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn whaleback_boss_summons_waves_and_elites_without_stage_clear_or_rewards() {
    let mut fixture = whale_fixture().await;
    let run_id = enter_whale(&mut fixture).await;
    let boss = whale_boss_uid(&fixture, run_id);
    let leader = fixture.leader_id();
    fixture.state.monsters.get_mut(&boss).unwrap().target = Some(leader);
    {
        let run = &fixture.state.guild_challenge.runs[&run_id];
        assert!(!run.settled && !run.whale.unwrap().moving);
        assert_eq!(run.scene, run.whale.unwrap().head);
        assert_eq!(run.whale.unwrap().phase, 2);
        assert_eq!(fixture.state.whale_back[&run_id].boss, boss);
        assert_eq!(fixture.state.whale_back_boss(run).unwrap().0, boss);
    }
    {
        let runtime = fixture.state.whale_back.get_mut(&run_id).unwrap();
        runtime.next_tick_ms = 0;
        runtime.next_minions_ms = 0;
        runtime.next_elites_ms = 0;
    }
    let _ = outputs(&mut fixture.leader_frames);
    fixture.state.tick_guild_challenge_whale_back(run_id);
    let summon_notice = response::<ro3_proto::romsg::SystemBoardCastMsgNtf>(
        &outputs(&mut fixture.leader_frames),
        scripted::SYSTEM_BOARD_CAST_MSG,
    );
    assert_eq!(summon_notice.chat_id, 6100007);
    {
        let runtime = &fixture.state.whale_back[&run_id];
        assert_eq!(runtime.minions.len(), 1);
        assert_eq!(runtime.elites.len(), 4);
        assert!(runtime.pulled);
        for uid in runtime.minions.iter().chain(runtime.elites.iter()) {
            assert!(fixture.state.monsters[uid].target.is_some());
            assert!(runtime.script_spawned.contains(uid));
        }
    }
    let jelly = *fixture.state.whale_back[&run_id]
        .jellies
        .keys()
        .next()
        .unwrap();
    fixture.state.monsters.get_mut(&jelly).unwrap().hp = 1;
    {
        let role = fixture
            .state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap();
        crate::set_or_add_property(&mut role.properties, ro3_data::stats::attr::ATK, 1_000);
        crate::set_or_add_property(&mut role.properties, ro3_data::stats::attr::HIT, 1_000_000);
    }
    let center = fixture.state.monsters[&jelly].pos;
    fixture.state.pending_swings.push(crate::PendingSwing {
        role: leader,
        target: jelly,
        skill: 6109301,
        session_id: 1,
        at_ms: 0,
        heal: false,
        buff: false,
        area: false,
        center,
        face: 0.0,
        started_ms: 0,
        chant_ms: 0,
    });
    let swing = fixture.state.pending_swings.pop().unwrap();
    fixture
        .state
        .resolve_player_swing(swing, crate::now_ms())
        .await;
    assert!(fixture.state.pending_kill_rewards.is_empty());
    assert!(
        !fixture.state.monsters.contains_key(&jelly)
            || fixture.state.monsters[&jelly].life != crate::MonsterLife::Alive
    );
    let minion = fixture.state.whale_back[&run_id].minions[0];
    fixture.state.monsters.get_mut(&minion).unwrap().hp = 1;
    let periodic = crate::ActiveBuff {
        guid: 2,
        config_id: 2,
        expire_ms: crate::now_ms() + 10_000,
        duration_ms: 10_000,
        pile: 1,
        source_id: leader,
        shield: 0,
        state: 0,
        periodic_source: Some(crate::PeriodicSource {
            uid: leader,
            atk: 1,
            matk: 1,
            level: 99,
            element: 0,
        }),
        cooked_food_attribute: None,
        next_periodic_ms: 0,
    };
    let rule = crate::PeriodicRule {
        kind: crate::PeriodicKind::Damage,
        interval_ms: 1_000,
        magic: false,
        element: 0,
        ratio: 0,
        heal_attr: 0,
        heal_ratio: 0,
        heal_flat: 0,
    };
    fixture
        .state
        .apply_periodic_monster(minion, &periodic, rule, i64::MAX);
    assert!(fixture.state.pending_kill_rewards.is_empty());
    fixture.state.monsters.get_mut(&boss).unwrap().target = None;
    fixture.state.monsters.get_mut(&boss).unwrap().hp =
        fixture.state.monsters[&boss].template.max_hp;
    {
        let runtime = fixture.state.whale_back.get_mut(&run_id).unwrap();
        runtime.next_tick_ms = 0;
    }
    fixture.state.tick_guild_challenge_whale_back(run_id);
    {
        let runtime = &fixture.state.whale_back[&run_id];
        assert!(runtime.minions.is_empty());
        assert!(runtime.elites.is_empty());
        assert!(!runtime.pulled);
    }
    fixture
        .state
        .guild_challenge
        .runs
        .get_mut(&run_id)
        .unwrap()
        .whale
        .as_mut()
        .unwrap()
        .phase = 7;
    fixture.state.kill_monster(boss, crate::now_ms());
    assert!(fixture
        .state
        .guild_challenge
        .pending_settlements
        .contains(&(run_id, true)));
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn whale_dungeon_task_chain_tracks_weak_steps_and_scene_changes() {
    let mut fixture = whale_fixture().await;
    let run_id = enter_whale_cannons(&mut fixture).await;
    fixture
        .state
        .store_task(1, ro3_proto::romsg::DbTaskInfo::default(), None);
    assert!(fixture.state.task_entry(1).is_some());
    let _ = outputs(&mut fixture.leader_frames);
    fixture.state.sync_dungeon_task(1);
    let sync = response::<ro3_proto::romsg::DbTaskInfoIncrement>(
        &outputs(&mut fixture.leader_frames),
        tasks::TASK_INFO_SYNC,
    );
    let info = match sync.infos[&9000002].value.as_ref().unwrap() {
        ro3_proto::romsg::db_task_info_increment::infos_field_increment::Value::All(info) => info,
        _ => panic!("full task sync expected"),
    };
    assert_eq!(info.complete_num, vec![0]);
    fixture
        .state
        .guild_challenge
        .runs
        .get_mut(&run_id)
        .unwrap()
        .whale
        .as_mut()
        .unwrap()
        .weak = 30;
    fixture.state.sync_dungeon_task(1);
    let sync = response::<ro3_proto::romsg::DbTaskInfoIncrement>(
        &outputs(&mut fixture.leader_frames),
        tasks::TASK_INFO_SYNC,
    );
    let info = match sync.infos[&9000002].value.as_ref().unwrap() {
        ro3_proto::romsg::db_task_info_increment::infos_field_increment::Value::All(info) => info,
        _ => panic!("full task sync expected"),
    };
    assert_eq!(info.complete_num, vec![30]);
    fixture
        .state
        .guild_challenge
        .runs
        .get_mut(&run_id)
        .unwrap()
        .whale
        .as_mut()
        .unwrap()
        .passed = 3;
    fixture.state.sync_dungeon_task(1);
    let sync = response::<ro3_proto::romsg::DbTaskInfoIncrement>(
        &outputs(&mut fixture.leader_frames),
        tasks::TASK_INFO_SYNC,
    );
    assert!(sync.infos.contains_key(&9000015));
    assert!(!sync.infos.contains_key(&9000002));
    fixture
        .state
        .guild_challenge
        .runs
        .get_mut(&run_id)
        .unwrap()
        .scene = 3011112;
    fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .scene = 3011112;
    fixture.state.sync_dungeon_task(1);
    let sync = response::<ro3_proto::romsg::DbTaskInfoIncrement>(
        &outputs(&mut fixture.leader_frames),
        tasks::TASK_INFO_SYNC,
    );
    assert!(sync.infos.contains_key(&9000020));
    assert!(!sync.infos.contains_key(&9000015));
    fixture
        .state
        .guild_challenge
        .runs
        .get_mut(&run_id)
        .unwrap()
        .loaded
        .remove(&1);
    fixture
        .state
        .finish_guild_challenge_run(run_id, Vec::new(), &[1], &[], false)
        .await
        .unwrap();
    assert!(fixture.state.guild_challenge.runs[&run_id].settled);
    let sync = response::<ro3_proto::romsg::DbTaskInfoIncrement>(
        &outputs(&mut fixture.leader_frames),
        tasks::TASK_INFO_SYNC,
    );
    assert!(!sync.infos.contains_key(&9000020));
    let _ = outputs(&mut fixture.leader_frames);
    fixture.state.on_guild_challenge_scene_loaded(1);
    let sync = response::<ro3_proto::romsg::DbTaskInfoIncrement>(
        &outputs(&mut fixture.leader_frames),
        tasks::TASK_INFO_SYNC,
    );
    assert!(!sync.infos.contains_key(&9000020));
    let _ = fixture.cleanup;
}

#[test]
fn whale_escape_preparation_uses_the_authored_difficulty_skills() {
    assert_eq!(
        super::guild_challenge_whale::whale_escape_skill(false, true),
        6100900
    );
    assert_eq!(
        super::guild_challenge_whale::whale_escape_skill(true, true),
        6106100
    );
    assert_eq!(
        super::guild_challenge_whale::whale_escape_skill(false, false),
        6100800
    );
    assert_eq!(
        super::guild_challenge_whale::whale_escape_skill(true, false),
        6106000
    );
}

#[tokio::test]
async fn whale_escape_waits_for_the_boss_preparation_show() {
    let mut fixture = whale_fixture().await;
    install_whale_escape_skills(&mut fixture);
    let run_id = enter_whale(&mut fixture).await;
    let boss = whale_boss_uid(&fixture, run_id);
    fixture.state.monsters.get_mut(&boss).unwrap().hp = super::guild_challenge_whale::escape_floor(
        2,
        fixture.state.monsters[&boss].template.max_hp,
    );
    fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .pos = [120.0, 0.0, 100.0];
    fixture.state.sync_aoi(1, false);
    let _ = outputs(&mut fixture.leader_frames);
    fixture.state.guild_challenge_damage_committed(run_id);
    {
        let run = &fixture.state.guild_challenge.runs[&run_id];
        let whale = run.whale.unwrap();
        assert_eq!(run.scene, whale.head);
        assert!(whale.moving);
        let escape = whale.escape.unwrap();
        assert_eq!(escape.target, whale.boneyard);
        assert_eq!(escape.phase, 3);
        assert!(escape.ready_ms > crate::now_ms());
    }
    assert!(fixture.state.monsters[&boss].busy_until_ms > crate::now_ms());
    let show = response::<ro3_proto::romsg::UseInSkillInfo>(
        &outputs(&mut fixture.leader_frames),
        msg_id::USE_IN_SKILL,
    );
    assert_eq!(show.skill_id, 6100900);
    let cast_serial = fixture.state.cast_serial;
    fixture.state.guild_challenge_damage_committed(run_id);
    assert_eq!(fixture.state.cast_serial, cast_serial);
    fixture.state.refresh_guild_challenge_whale_move(run_id);
    assert!(
        fixture.state.guild_challenge.runs[&run_id]
            .whale
            .unwrap()
            .moving
    );
    fixture
        .state
        .guild_challenge
        .runs
        .get_mut(&run_id)
        .unwrap()
        .whale
        .as_mut()
        .unwrap()
        .escape
        .as_mut()
        .unwrap()
        .ready_ms = 0;
    fixture.state.tick_guild_challenge_runs().await.unwrap();
    let run = &fixture.state.guild_challenge.runs[&run_id];
    assert_eq!(run.scene, 3011112);
    assert_eq!(run.whale.unwrap().phase, 3);
    assert!(run.whale.unwrap().escape.is_none());
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn whale_migration_preserves_run_membership_and_boss_health() {
    let mut fixture = whale_fixture().await;
    let run_id = enter_whale(&mut fixture).await;
    assert_eq!(
        fixture.state.guild_challenge.runs[&run_id]
            .whale
            .unwrap()
            .phase,
        2
    );
    let boss = whale_boss_uid(&fixture, run_id);
    let max_hp = fixture.state.monsters[&boss].template.max_hp;
    assert_eq!(max_hp, 100_000);
    let floor = super::guild_challenge_whale::escape_floor(2, max_hp);
    assert_eq!(floor, 70_000);
    assert_eq!(super::guild_challenge_whale::escape_floor(7, max_hp), 0);
    fixture.state.monsters.get_mut(&boss).unwrap().hp = floor;
    fixture.state.guild_challenge_damage_committed(run_id);
    fixture.state.tick_guild_challenge_runs().await.unwrap();
    let run = &fixture.state.guild_challenge.runs[&run_id];
    assert_eq!(run.scene, 3011112);
    assert_eq!(run.whale.unwrap().phase, 3);
    assert!(run.whale.unwrap().moving);
    assert!(fixture
        .state
        .monsters
        .values()
        .all(|unit| unit.scene == 3011112));
    assert_eq!(fixture.state.guild_challenge_run_id(1), Some(run_id));
    assert!(!fixture
        .state
        .guild_challenge
        .pending_settlements
        .iter()
        .any(|(id, _)| *id == run_id));
    let frames = arrive(&mut fixture, 3011112);
    assert!(
        !fixture.state.guild_challenge.runs[&run_id]
            .whale
            .unwrap()
            .moving
    );
    let base = response::<DungeonBaseInfoNotify>(&frames, msg_id::DUNGEON_BASE_INFO);
    assert_eq!(
        base.vars.iter().find(|var| var.var_id == 142).unwrap().vi64,
        [3]
    );

    fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .pos = [500.0, 0.0, 500.0];
    fixture.state.script_player_moved(1);
    assert_eq!(fixture.state.guild_challenge.runs[&run_id].scene, 3011108);
    assert_eq!(
        fixture.state.sessions[&1].role.as_ref().unwrap().pos[0],
        150.0
    );
    assert_eq!(
        fixture.state.guild_challenge.runs[&run_id]
            .whale
            .unwrap()
            .phase,
        4
    );
    assert!(fixture.state.whale_back.contains_key(&run_id));
    fixture.state.tick_guild_challenge_whale_back(run_id);
    assert!(fixture.state.whale_back.contains_key(&run_id));
    arrive(&mut fixture, 3011108);
    assert_eq!(
        fixture.state.guild_challenge_actors[&run_id]
            .active()
            .iter()
            .filter(|actor| actor.npc() == 6100013)
            .count(),
        5
    );
    let boss = whale_boss_uid(&fixture, run_id);
    assert_eq!(fixture.state.monsters[&boss].hp, floor);
    let second_floor = super::guild_challenge_whale::escape_floor(4, max_hp);
    fixture.state.monsters.get_mut(&boss).unwrap().hp = second_floor;
    fixture.state.guild_challenge_damage_committed(run_id);
    assert_eq!(fixture.state.guild_challenge.runs[&run_id].scene, 3011111);
    assert_eq!(
        fixture.state.guild_challenge.runs[&run_id]
            .whale
            .unwrap()
            .phase,
        5
    );
    arrive(&mut fixture, 3011111);
    fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .pos = [500.0, 0.0, 500.0];
    fixture.state.script_player_moved(1);
    assert_eq!(fixture.state.guild_challenge.runs[&run_id].scene, 3011108);
    assert_eq!(
        fixture.state.guild_challenge.runs[&run_id]
            .whale
            .unwrap()
            .phase,
        6
    );
    arrive(&mut fixture, 3011108);
    board_whale(&mut fixture, run_id).await;
    assert_eq!(
        fixture.state.guild_challenge.runs[&run_id]
            .whale
            .unwrap()
            .passed,
        7
    );
    let boss = whale_boss_uid(&fixture, run_id);
    assert_eq!(fixture.state.monsters[&boss].hp, second_floor);
    fixture.state.kill_monster(boss, crate::now_ms());
    assert!(fixture
        .state
        .guild_challenge
        .pending_settlements
        .contains(&(run_id, true)));
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn whale_escape_units_do_not_clear_the_stage() {
    let mut fixture = whale_fixture().await;
    let run_id = enter_whale(&mut fixture).await;
    let boss = whale_boss_uid(&fixture, run_id);
    fixture.state.monsters.get_mut(&boss).unwrap().hp = super::guild_challenge_whale::escape_floor(
        2,
        fixture.state.monsters[&boss].template.max_hp,
    );
    fixture.state.guild_challenge_damage_committed(run_id);
    arrive(&mut fixture, 3011112);
    let units = fixture
        .state
        .monsters
        .values()
        .filter(|unit| unit.scene == 3011112)
        .map(|unit| unit.uid)
        .collect::<Vec<_>>();
    assert!(!units.is_empty());
    for uid in units {
        fixture.state.monsters.get_mut(&uid).unwrap().life = crate::MonsterLife::Dead {
            remove_at_ms: crate::now_ms() + 1_000,
        };
    }
    fixture.state.queue_guild_challenge_kill(run_id);
    assert!(fixture.state.guild_challenge.pending_settlements.is_empty());
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn whale_periodic_damage_stops_at_the_phase_floor_without_kill_rewards() {
    let mut fixture = whale_fixture().await;
    let run_id = enter_whale(&mut fixture).await;
    let boss = whale_boss_uid(&fixture, run_id);
    let source = crate::PeriodicSource {
        uid: fixture.leader_id(),
        atk: 1,
        matk: 1,
        level: 99,
        element: 0,
    };
    let buff = crate::ActiveBuff {
        guid: 1,
        config_id: 1,
        expire_ms: crate::now_ms() + 10_000,
        duration_ms: 10_000,
        pile: 1,
        source_id: source.uid,
        shield: 0,
        state: 0,
        periodic_source: Some(source),
        cooked_food_attribute: None,
        next_periodic_ms: 0,
    };
    let rule = crate::PeriodicRule {
        kind: crate::PeriodicKind::Damage,
        interval_ms: 1_000,
        magic: false,
        element: 0,
        ratio: 0,
        heal_attr: 0,
        heal_ratio: 0,
        heal_flat: 0,
    };
    fixture
        .state
        .apply_periodic_monster(boss, &buff, rule, i64::MAX);
    assert!(!fixture.state.monsters.contains_key(&boss));
    assert!(fixture.state.pending_kill_rewards.is_empty());
    assert_eq!(
        fixture.state.guild_challenge.runs[&run_id]
            .whale
            .unwrap()
            .boss_hp,
        70_000
    );
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn whale_migration_departure_releases_the_loading_guard() {
    let mut fixture = whale_fixture().await;
    let run_id = enter_whale(&mut fixture).await;
    let boss = whale_boss_uid(&fixture, run_id);
    fixture.state.monsters.get_mut(&boss).unwrap().hp = super::guild_challenge_whale::escape_floor(
        2,
        fixture.state.monsters[&boss].template.max_hp,
    );
    fixture.state.guild_challenge_damage_committed(run_id);
    fixture
        .state
        .guild_challenge
        .runs
        .get_mut(&run_id)
        .unwrap()
        .members
        .push(2);
    fixture
        .state
        .guild_challenge
        .runs_by_session
        .insert(2, run_id);
    let role = fixture
        .state
        .sessions
        .get_mut(&2)
        .unwrap()
        .role
        .as_mut()
        .unwrap();
    role.instance_id = run_id;
    role.scene = 3011112;
    role.scene_loading = true;
    arrive(&mut fixture, 3011112);
    assert!(
        fixture.state.guild_challenge.runs[&run_id]
            .whale
            .unwrap()
            .moving
    );
    fixture.state.guild_challenge_leave(2, run_id);
    assert!(
        !fixture.state.guild_challenge.runs[&run_id]
            .whale
            .unwrap()
            .moving
    );
    assert!(fixture.state.guild_challenge.pending_settlements.is_empty());
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn whale_stalled_scene_load_fails_instead_of_soft_locking() {
    let mut fixture = whale_fixture().await;
    let run_id = enter_whale(&mut fixture).await;
    let boss = whale_boss_uid(&fixture, run_id);
    fixture.state.monsters.get_mut(&boss).unwrap().hp = super::guild_challenge_whale::escape_floor(
        2,
        fixture.state.monsters[&boss].template.max_hp,
    );
    fixture.state.guild_challenge_damage_committed(run_id);
    fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .scene_loading_deadline_ms = 0;
    fixture.state.tick_guild_challenge_runs().await.unwrap();
    assert!(fixture
        .state
        .guild_challenge
        .pending_settlements
        .contains(&(run_id, false)));
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn whale_final_combat_waits_for_every_migrant_to_load() {
    let mut fixture = whale_fixture().await;
    let run_id = enter_whale(&mut fixture).await;
    let boss = whale_boss_uid(&fixture, run_id);
    fixture
        .state
        .guild_challenge
        .runs
        .get_mut(&run_id)
        .unwrap()
        .whale
        .as_mut()
        .unwrap()
        .phase = 7;
    fixture
        .state
        .guild_challenge
        .runs
        .get_mut(&run_id)
        .unwrap()
        .whale
        .as_mut()
        .unwrap()
        .moving = true;
    assert_eq!(
        fixture.state.guild_challenge_damage(run_id, boss, i64::MAX),
        0
    );
    fixture.state.kill_monster(boss, crate::now_ms());
    assert_eq!(
        fixture.state.monsters[&boss].life,
        crate::MonsterLife::Alive
    );
    fixture.state.monsters.get_mut(&boss).unwrap().life = crate::MonsterLife::Dead {
        remove_at_ms: crate::now_ms() + 1_000,
    };
    fixture.state.queue_guild_challenge_kill(run_id);
    assert!(fixture.state.guild_challenge.pending_settlements.is_empty());
    let _ = fixture.cleanup;
}

#[tokio::test]
async fn whale_chute_starts_slide_and_lends_lope_until_the_return() {
    let mut fixture = whale_fixture().await;
    let run_id = enter_whale(&mut fixture).await;
    let mut boss = whale_boss_uid(&fixture, run_id);
    for phase in [2, 4] {
        fixture.state.monsters.get_mut(&boss).unwrap().hp =
            super::guild_challenge_whale::escape_floor(
                phase,
                fixture.state.monsters[&boss].template.max_hp,
            );
        fixture.state.guild_challenge_damage_committed(run_id);
        let escape = if phase == 2 { 3011112 } else { 3011111 };
        if phase == 2 {
            arrive(&mut fixture, escape);
            fixture
                .state
                .sessions
                .get_mut(&1)
                .unwrap()
                .role
                .as_mut()
                .unwrap()
                .pos = [500.0, 0.0, 500.0];
            fixture.state.script_player_moved(1);
            arrive(&mut fixture, 3011108);
            boss = whale_boss_uid(&fixture, run_id);
        }
    }
    fixture
        .state
        .guild_challenge
        .runs
        .get_mut(&run_id)
        .unwrap()
        .members
        .push(2);
    fixture
        .state
        .guild_challenge
        .runs_by_session
        .insert(2, run_id);
    let member = fixture
        .state
        .sessions
        .get_mut(&2)
        .unwrap()
        .role
        .as_mut()
        .unwrap();
    member.instance_id = run_id;
    member.scene = 3011111;
    member.scene_loading = true;
    assert!(
        fixture.state.guild_challenge.runs[&run_id]
            .whale
            .unwrap()
            .moving
    );
    assert_eq!(
        fixture.state.sessions[&2].role.as_ref().unwrap().scene,
        3011111
    );
    let frames = arrive(&mut fixture, 3011111);
    assert!(!fixture.state.sessions[&1]
        .role
        .as_ref()
        .unwrap()
        .buffs
        .iter()
        .any(|buff| buff.config_id == 6000001));
    fixture
        .state
        .sessions
        .get_mut(&2)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .scene_loading = false;
    fixture.state.on_guild_challenge_scene_loaded(2);
    let _ = outputs(&mut fixture.member_frames);
    let frames = [frames, outputs(&mut fixture.leader_frames)].concat();
    assert!(frames
        .iter()
        .any(|(id, _)| *id == scripted::CUSTOM_DATA_CHANGE));
    let event = response::<ro3_proto::romsg::DungeonEventNotify>(&frames, msg_id::DUNGEON_EVENT);
    assert_eq!(event.cli_funcname, "SyncWhaleBackState");
    assert_eq!(event.params[0].int_params, [1]);
    let role = fixture.state.sessions[&1].role.as_ref().unwrap();
    assert!(role.buffs.iter().any(|buff| buff.config_id == 6003001));
    assert!(role.buffs.iter().any(|buff| buff.config_id == 6000001));
    assert!(fixture.state.sessions[&2]
        .role
        .as_ref()
        .unwrap()
        .buffs
        .iter()
        .any(|buff| buff.config_id == 6000001));
    assert!(fixture.state.guild_challenge_sliding(1));
    assert_eq!(
        fixture.state.guild_challenge_cast_skill(1, 600101),
        Some(4122201)
    );
    assert_eq!(
        fixture.state.guild_challenge_cast_skill(1, 4122201),
        Some(4122201)
    );
    assert!(fixture.state.guild_challenge_lope_damage(1, 4122201));
    fixture.state.grant_whale_double_jump(1);
    assert_eq!(
        fixture.state.guild_challenge_cast_skill(1, 600101),
        Some(4122202)
    );
    fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap()
        .pos = [500.0, 0.0, 500.0];
    fixture.state.script_player_moved(1);
    let role = fixture.state.sessions[&1].role.as_ref().unwrap();
    assert!(!role
        .buffs
        .iter()
        .any(|buff| matches!(buff.config_id, 6003001 | 6000001 | 6000501)));
    assert_eq!(fixture.state.guild_challenge_cast_skill(1, 600101), None);
    assert!(fixture.state.guild_challenge.sliding.is_empty());
    let role = fixture
        .state
        .sessions
        .get_mut(&1)
        .unwrap()
        .role
        .as_mut()
        .unwrap();
    let available = role
        .allowance
        .available(std::time::Instant::now(), walk::walk_speed(role.speed_cm));
    assert!(available <= walk::walk_speed(role.speed_cm) * 1.5 * 5.0 + 1.5 + 1e-6);
    let _ = fixture.cleanup;
}

use super::*;

async fn cleanse_state() -> LoopState {
    let (root, roles, _) = checkpoint_fixture();
    let _cleanup = TestRoot(root.clone());
    std::fs::create_dir_all(root.join("data/skills")).unwrap();
    std::fs::write(
        root.join("data/config/SkillConfig.json"),
        serde_json::to_vec(&serde_json::json!({
            "800001": {"_iID": 800001, "_iBasicType": 1, "_kScriptLogic": "Cleanse2",
                       "_iScriptShow": 800001, "_iRelease": 1, "_iDistanceMax": 500,
                       "_kLogicData": [6, 5, 13, 9, 10]},
            "800002": {"_iID": 800002, "_iBasicType": 1, "_kScriptLogic": "Cleanse",
                       "_iScriptShow": 800001, "_iRangeType": 2, "_kRange": [50000],
                       "_iTargetMax": 10, "_kLogicData": [6, 5]},
            "800003": {"_iID": 800003, "_iBasicType": 1, "_kScriptLogic": "Cleanse",
                       "_iScriptShow": 800001, "_iRelease": 1, "_iDistanceMax": 500,
                       "_iDmgType": 3, "_kDamageParam1": [10000], "_kDamageParam2": [10],
                       "_kLogicData": [6, 5]},
            "800004": {"_iID": 800004, "_iBasicType": 1, "_kScriptLogic": "PoisonBoom",
                       "_iScriptShow": 800001, "_iRelease": 1, "_iDistanceMax": 500,
                       "_kBuff1": [[1501101, 10000, 5000]]}
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        root.join("data/config/BuffConfig.json"),
        serde_json::to_vec(&serde_json::json!({
            "9023": {"_iID": 9023, "_iBuffID": 9023, "_iType": 2, "_iDisperse": 1,
                     "_iTime": 60000, "_kBuffCategory": [6, 37]},
            "9065": {"_iID": 9065, "_iBuffID": 9065, "_iType": 2, "_iDisperse": 1,
                     "_iTime": 60000, "_kBuffCategory": [56, 37]},
            "9084": {"_iID": 9084, "_iBuffID": 9084, "_iType": 2, "_iDisperse": 1,
                     "_iTime": 60000, "_kBuffCategory": [85, 37]},
            "9020": {"_iID": 9020, "_iBuffID": 9020, "_iType": 2, "_iDisperse": 1,
                     "_iTime": 60000, "_kBuffCategory": [9, 37]},
            "4115501": {"_iID": 4115501, "_iBuffID": 4115501, "_iType": 2, "_iDisperse": 0,
                        "_iTime": 60000, "_kBuffCategory": [9, 37]},
            "9001": {"_iID": 9001, "_iBuffID": 9001, "_iType": 1, "_iDisperse": 1,
                     "_iTime": 60000, "_kBuffCategory": [6]},
            "9002": {"_iID": 9002, "_iBuffID": 9002, "_iType": 2, "_iDisperse": 1,
                     "_iTime": 60000, "_kBuffCategory": [7, 6]},
            "9003": {"_iID": 9003, "_iBuffID": 9003, "_iType": 2, "_iDisperse": 1,
                     "_iTime": 60000, "_kBuffCategory": []},
            "903001": {"_iID": 903001, "_iBuffID": 903001, "_iType": 2, "_iDisperse": 1,
                       "_iTime": 60000, "_kBuffCategory": [1, 37]},
            "907201": {"_iID": 907201, "_iBuffID": 907201, "_iType": 2, "_iDisperse": 1,
                       "_iTime": 60000, "_kBuffCategory": [51, 37]},
            "909101": {"_iID": 909101, "_iBuffID": 909101, "_iType": 2, "_iDisperse": 0,
                       "_iTime": 60000, "_kBuffCategory": [80, 37]},
            "1501101": {"_iID": 1501101, "_iBuffID": 1501101, "_iType": 1, "_iDisperse": 0,
                        "_iTime": 5000, "_kBuffCategory": [23]}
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
    let (mut state, _) = checkpoint_state(roles, data).await;
    for session_id in [2u64, 3] {
        let id = session_id as i64;
        let channel = test_channel().await;
        let mut role = card_role();
        role.row.id = id;
        role.checkpoint.id = id;
        role.scene_generation = 1;
        let session = Session {
            id: session_id,
            account: format!("cleanse-{id}"),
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
    for session_id in [1, 2, 3] {
        state.rebuild_player_properties(session_id);
        state.scenes.entry(10111).or_default().insert(session_id);
        let role = state
            .sessions
            .get_mut(&session_id)
            .unwrap()
            .role
            .as_mut()
            .unwrap();
        role.hp = 100;
        role.pos = [0.0; 3];
        set_or_add_property(&mut role.properties, attr::HP, 100);
        set_or_add_property(&mut role.properties, attr::MAX_HP, 1_000);
        set_or_add_property(&mut role.properties, attr::MATK, 100);
    }
    state
}

fn add_test_buff(state: &mut LoopState, session_id: u64, config_id: i32) -> i64 {
    let now = now_ms();
    let role = state
        .sessions
        .get_mut(&session_id)
        .unwrap()
        .role
        .as_mut()
        .unwrap();
    let source_id = role.row.id;
    add_buff(
        &mut role.buffs,
        state.world_data.data(),
        BuffPlacement {
            config_id,
            duration_ms: 60_000,
            source_id,
            shield_per_pile: 0,
            periodic_source: None,
        },
        &mut state.buff_serial,
        now,
    )
    .added
    .unwrap()
    .guid
}

fn has_test_buff(state: &LoopState, session_id: u64, config_id: i32) -> bool {
    state.sessions[&session_id]
        .role
        .as_ref()
        .unwrap()
        .buffs
        .iter()
        .any(|buff| buff.config_id == config_id)
}

#[test]
fn cleanse_rules_match_only_eligible_first_categories() {
    let row = |script: &str, logic: &[i32]| serde_json::json!({"_kScriptLogic": script, "_kLogicData": logic});
    assert_eq!(
        LoopState::skill_cleanse_kinds(&row("Cleanse", &[6, 5])),
        vec![6, 5]
    );
    assert_eq!(
        LoopState::skill_cleanse_kinds(&row("PoisonBoom", &[999])),
        vec![1]
    );
    assert_eq!(
        LoopState::skill_cleanse_kinds(&row("jieduji", &[])),
        vec![1]
    );
    assert!(LoopState::skill_cleanse_kinds(&row("Heal", &[6])).is_empty());
    for (kind, expected) in [(6, true), (56, true), (85, true), (5, false)] {
        let buff = serde_json::json!({
            "_iType": 2, "_iDisperse": 1, "_kBuffCategory": [kind, 999]
        });
        assert_eq!(LoopState::skill_cleanses_buff(&[6], &buff), expected);
    }
    for buff in [
        serde_json::json!({"_iType": 1, "_iDisperse": 1, "_kBuffCategory": [6]}),
        serde_json::json!({"_iType": 2, "_iDisperse": 0, "_kBuffCategory": [6]}),
        serde_json::json!({"_iType": 2, "_iDisperse": 1, "_kBuffCategory": [999, 6]}),
        serde_json::json!({"_iType": 2, "_iDisperse": 1, "_kBuffCategory": []}),
    ] {
        assert!(!LoopState::skill_cleanses_buff(&[6], &buff));
    }
    for (kind, expected) in [(1, true), (51, true), (80, true), (6, false)] {
        let buff = serde_json::json!({"_iType": 2, "_iDisperse": 0, "_kBuffCategory": [kind]});
        assert_eq!(LoopState::skill_poison_buff(&buff), expected);
    }
    assert!(!LoopState::skill_poison_buff(&serde_json::json!({
        "_iType": 1, "_iDisperse": 1, "_kBuffCategory": [1]
    })));
}

#[tokio::test]
async fn locked_cleanse_cast_removes_copies_but_preserves_other_buffs() {
    let mut state = cleanse_state().await;
    for config_id in [9023, 9065, 9084, 9020, 4115501, 9001, 9002, 9003] {
        add_test_buff(&mut state, 2, config_id);
    }
    let target = state.sessions[&2].role.as_ref().unwrap().row.id;
    state.cast_skill(
        1,
        &CastSkillReq {
            skill_id: 800001,
            target_id: target,
            ..Default::default()
        }
        .encode_to_vec(),
    );
    assert_eq!(state.pending_swings.len(), 1);
    let swing = state.pending_swings.pop().unwrap();
    state.resolve_player_swing(swing, now_ms()).await;
    for config_id in [9023, 9065, 9084, 9020] {
        assert!(!has_test_buff(&state, 2, config_id), "kept {config_id}");
    }
    for config_id in [4115501, 9001, 9002, 9003] {
        assert!(has_test_buff(&state, 2, config_id), "removed {config_id}");
    }
}

#[tokio::test]
async fn area_cleanse_reaches_each_loaded_recipient() {
    let mut state = cleanse_state().await;
    for session_id in [1, 2, 3] {
        add_test_buff(&mut state, session_id, 9023);
    }
    let caster = state.sessions[&1].role.as_ref().unwrap().row.id;
    state.resolve_buff_swing(party_buff_swing(caster, 800002, true));
    for session_id in [1, 2, 3] {
        assert!(!has_test_buff(&state, session_id, 9023));
    }
}

#[tokio::test]
async fn healing_cleanse_removes_the_targets_status_and_restores_hp() {
    let mut state = cleanse_state().await;
    add_test_buff(&mut state, 2, 9023);
    let target = state.sessions[&2].role.as_ref().unwrap().row.id;
    {
        let role = state.sessions.get_mut(&2).unwrap().role.as_mut().unwrap();
        role.hp = 50;
        set_or_add_property(&mut role.properties, attr::HP, 50);
    }
    state.cast_skill(
        1,
        &CastSkillReq {
            skill_id: 800003,
            target_id: target,
            ..Default::default()
        }
        .encode_to_vec(),
    );
    let swing = state.pending_swings.pop().unwrap();
    assert!(swing.heal);
    assert_eq!(swing.target, target);
    state.resolve_player_swing(swing, now_ms()).await;
    let target_hp = state.sessions[&2].role.as_ref().unwrap().hp;
    assert!(target_hp > 0);
    assert!(!has_test_buff(&state, 2, 9023));
    assert_eq!(
        property_value(
            &state.sessions[&2].role.as_ref().unwrap().properties,
            attr::HP
        ),
        target_hp
    );
}

#[tokio::test]
async fn detoxify_removes_poison_copies_and_rejects_new_poison_until_expiry() {
    let mut state = cleanse_state().await;
    for config_id in [903001, 907201, 909101, 9023] {
        add_test_buff(&mut state, 2, config_id);
    }
    let target = state.sessions[&2].role.as_ref().unwrap().row.id;
    let row = state
        .world_data
        .data()
        .row("SkillConfig", 800004)
        .unwrap()
        .clone();
    assert!(state.apply_skill_cleanse(2, &row));
    for config_id in [903001, 907201, 909101] {
        assert!(!has_test_buff(&state, 2, config_id));
    }
    assert!(has_test_buff(&state, 2, 9023));

    let poison_row = state
        .world_data
        .data()
        .row("BuffConfig", 903001)
        .unwrap()
        .clone();
    let now = now_ms();
    let mut buffs = Vec::new();
    add_buff(
        &mut buffs,
        state.world_data.data(),
        BuffPlacement {
            config_id: 1501101,
            duration_ms: 5_000,
            source_id: target,
            shield_per_pile: 0,
            periodic_source: None,
        },
        &mut state.buff_serial,
        now,
    );
    let source = state.sessions[&1].role.as_ref().unwrap().row.id;
    assert!(incoming_player_buff_duration(
        state.world_data.data(),
        (target, source, 10111),
        &poison_row,
        5_000,
        now,
        &buffs,
        &mut state.control_decay,
    )
    .is_none());
    let ordinary_row = state
        .world_data
        .data()
        .row("BuffConfig", 9001)
        .unwrap()
        .clone();
    assert_eq!(
        incoming_player_buff_duration(
            state.world_data.data(),
            (target, source, 10111),
            &ordinary_row,
            5_000,
            now,
            &buffs,
            &mut state.control_decay,
        ),
        Some(5_000)
    );
    assert_eq!(
        incoming_player_buff_duration(
            state.world_data.data(),
            (target, target, 10111),
            &poison_row,
            5_000,
            now,
            &buffs,
            &mut state.control_decay,
        ),
        Some(5_000)
    );
    buffs.clear();
    assert_eq!(
        incoming_player_buff_duration(
            state.world_data.data(),
            (target, source, 10111),
            &poison_row,
            5_000,
            now,
            &buffs,
            &mut state.control_decay,
        ),
        Some(5_000)
    );
}

#[tokio::test]
async fn detoxify_cast_cleanses_before_granting_poison_immunity() {
    let mut state = cleanse_state().await;
    for config_id in [903001, 907201, 909101] {
        add_test_buff(&mut state, 1, config_id);
    }
    let caster = state.sessions[&1].role.as_ref().unwrap().row.id;
    state.cast_skill(
        1,
        &CastSkillReq {
            skill_id: 800004,
            target_id: caster,
            ..Default::default()
        }
        .encode_to_vec(),
    );
    let swing = state.pending_swings.pop().unwrap();
    assert!(swing.buff);
    state.resolve_player_swing(swing, now_ms()).await;
    for config_id in [903001, 907201, 909101] {
        assert!(!has_test_buff(&state, 1, config_id));
    }
    assert!(has_test_buff(&state, 1, 1501101));
}

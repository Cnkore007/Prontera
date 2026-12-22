use super::*;
use crate::GameData;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(0);

fn write(path: &Path, value: &Value) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
}

fn load_data(npcs: Value, skills: Value, templates: &[(i64, Value)]) -> GameData {
    let root = std::env::temp_dir().join(format!(
        "ro3-boss-skills-{}-{}",
        std::process::id(),
        NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed)
    ));
    write(&root.join("config/NPCConfig.json"), &npcs);
    write(&root.join("config/SkillConfig.json"), &skills);
    for (show, template) in templates {
        write(&root.join(format!("skills/skill_{show}.json")), template);
    }
    let data = GameData::load(&root);
    let _ = std::fs::remove_dir_all(&root);
    data
}

fn npc(id: i64, npc_type: i64, subtype: i64, skills: Vec<i64>) -> Value {
    json!({
        "_iID": id,
        "_iNPCType": npc_type,
        "_iNPCSubType": subtype,
        "_kSkills": skills,
    })
}

fn skill(id: i64, logic: &str, cd_ms: i64) -> Value {
    json!({
        "_iID": id,
        "_iIsNormalAtk": 0,
        "_kScriptLogic": logic,
        "_iDmgType": 1,
        "_iActionTime": 100,
        "_iChantFix": 0,
        "_iChantVar": 0,
        "_iScriptShow": 1,
        "_iCD": cd_ms,
        "_kDamageParam1": [100],
        "_kDamageParam2": [],
        "_kBuff1": [],
        "_kBuff2": [],
        "_kLogicData": [],
        "_iDistanceMax": 500,
        "_iRangeType": 0,
        "_iRelease": 1,
        "_kRange": [500],
        "_iTargetMax": 1,
        "_iPubCD": [0],
    })
}

fn with(mut row: Value, changes: &[(&str, Value)]) -> Value {
    let Value::Object(map) = &mut row else {
        panic!("fixture row must be an object")
    };
    for (field, value) in changes {
        map.insert((*field).to_string(), value.clone());
    }
    row
}

fn table(rows: Vec<Value>) -> Value {
    Value::Object(
        rows.into_iter()
            .map(|row| {
                let id = row["_iID"].as_i64().unwrap().to_string();
                (id, row)
            })
            .collect(),
    )
}

fn resolve(npcs: Value, skills: Value, normal_skill: i64) -> Option<Arc<BossSkillBook>> {
    let data = load_data(npcs, skills, &[]);
    BossSkillSets::new(&data, BossSkillOptions::default()).for_npc(1, normal_skill)
}

fn one_skill_book(rows: Vec<Value>) -> Option<Arc<BossSkillBook>> {
    resolve(
        table(vec![npc(
            1,
            1,
            4,
            rows.iter()
                .map(|row| row["_iID"].as_i64().unwrap())
                .collect(),
        )]),
        table(rows),
        0,
    )
}

#[test]
fn boss_skill_area_shapes_match_upstream_release_mapping() {
    for (release, range_type, expected) in [
        (1, 2, BossSkillArea::AroundTarget),
        (3, 2, BossSkillArea::Rect),
        (5, 2, BossSkillArea::Rect),
        (6, 2, BossSkillArea::Rect),
        (7, 2, BossSkillArea::Rect),
        (8, 2, BossSkillArea::AroundTarget),
    ] {
        let row = with(
            skill(10, "Test_Shape", 4_000),
            &[
                ("_iRelease", json!(release)),
                ("_iRangeType", json!(range_type)),
                ("_kRange", json!([500, 300])),
            ],
        );
        let book = one_skill_book(vec![row]).unwrap();
        assert_eq!(book.skills[0].area, expected, "release {release}");
    }
    let row = with(
        skill(10, "Test_TargetCircle", 4_000),
        &[
            ("_iRelease", json!(8)),
            ("_iRangeType", json!(2)),
            ("_iDistanceMax", json!(1_500)),
            ("_kRange", json!([0])),
        ],
    );
    let book = one_skill_book(vec![row]).unwrap();
    assert_eq!(book.skills[0].area, BossSkillArea::AroundTarget);
    assert_eq!(book.skills[0].reach_m, 15.0);
}

#[test]
fn script_skill_resolves_rows_outside_the_generic_rotation() {
    let data = load_data(
        table(vec![npc(1, 1, 4, vec![10])]),
        table(vec![
            with(skill(10, "Melody_Harp", 1_000), &[("_iRelease", json!(8))]),
            with(
                skill(11, "NormalAttack", 4_000),
                &[("_iIsNormalAtk", json!(1))],
            ),
            with(skill(12, "NoTiming", 4_000), &[("_iActionTime", json!(0))]),
            with(skill(13, "NoShow", 4_000), &[("_iScriptShow", json!(0))]),
        ]),
        &[(1, json!({"1": {"m_kAtkPoints": [0.7]}}))],
    );
    let sets = BossSkillSets::new(&data, BossSkillOptions::default());
    let skill = sets.script_skill(10).unwrap();
    assert_eq!(skill.id, 10);
    assert_eq!(skill.logic, "Melody_Harp");
    assert_eq!(skill.cd_ms, 1_000);
    assert_eq!(skill.area, BossSkillArea::AroundTarget);
    assert!(skill.damages);
    assert!(skill.hits_players);
    assert!(sets.script_skill(11).is_none());
    assert!(sets.script_skill(12).is_none());
    assert!(sets.script_skill(13).is_none());
    assert!(sets.script_skill(99).is_none());
}

#[test]
fn boss_skill_buffs_split_self_hostile_damage_and_player_hits() {
    let root = std::env::temp_dir().join(format!(
        "ro3-boss-buffs-{}-{}",
        std::process::id(),
        NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed)
    ));
    write(
        &root.join("config/NPCConfig.json"),
        &table(vec![npc(1, 1, 4, vec![10, 11, 12])]),
    );
    write(
        &root.join("config/SkillConfig.json"),
        &table(vec![
            with(
                skill(10, "SelfBuff", 4_000),
                &[
                    ("_kDamageParam1", json!([])),
                    ("_kBuff1", json!([[100, 10_000, 4_000]])),
                    ("_kBuff2", json!([[100, 5_000, 3_000]])),
                ],
            ),
            with(
                skill(11, "HostileDamage", 4_000),
                &[("_kBuff2", json!([[200, 10_000, 2_000]]))],
            ),
            with(
                skill(12, "HostileOnly", 4_000),
                &[
                    ("_kDamageParam1", json!([])),
                    ("_kBuff2", json!([[200, 10_000, 2_000]])),
                ],
            ),
        ]),
    );
    write(
        &root.join("config/BuffConfig.json"),
        &json!({
            "100":{"_iID":100,"_iType":1,"_iTime":5000},
            "200":{"_iID":200,"_iType":2,"_iTime":5000}
        }),
    );
    let data = GameData::load(&root);
    let _ = std::fs::remove_dir_all(&root);
    let book = BossSkillSets::new(&data, BossSkillOptions::default())
        .for_npc(1, 0)
        .unwrap();
    let self_buff = book.skills.iter().find(|skill| skill.id == 10).unwrap();
    assert!(!self_buff.damages);
    assert!(!self_buff.hits_players);
    assert_eq!(self_buff.self_buffs.len(), 2);
    assert!(self_buff.self_buffs.iter().all(|buff| buff.id == 100));
    assert!(self_buff.hostile_buffs.is_empty());
    let hostile_damage = book.skills.iter().find(|skill| skill.id == 11).unwrap();
    assert!(hostile_damage.damages);
    assert!(hostile_damage.hits_players);
    assert_eq!(hostile_damage.hostile_buffs[0].id, 200);
    let hostile_only = book.skills.iter().find(|skill| skill.id == 12).unwrap();
    assert!(!hostile_only.damages);
    assert!(hostile_only.hits_players);
}

#[test]
fn boss_skill_summon_resolves_npc_count_life_and_blast() {
    let root = std::env::temp_dir().join(format!(
        "ro3-boss-summon-{}-{}",
        std::process::id(),
        NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed)
    ));
    write(
        &root.join("config/NPCConfig.json"),
        &table(vec![
            npc(1, 1, 4, vec![10, 5_209_701]),
            with(
                npc(2, 1, 4, vec![]),
                &[
                    ("_kRespawnSkill", json!(11)),
                    ("_kBornEventBuff", json!([[5002801, 5_000, 1, 10_000]])),
                ],
            ),
            with(
                npc(5_001_035, 1, 4, vec![]),
                &[("_kRespawnSkill", json!(21))],
            ),
        ]),
    );
    write(
        &root.join("config/SkillConfig.json"),
        &table(vec![
            with(
                skill(10, "Summon", 4_000),
                &[
                    ("_kLogicData", json!([2])),
                    ("_kDescData", json!(["", "4"])),
                    ("_kDamageParam1", json!([])),
                ],
            ),
            skill(11, "Blast", 4_000),
            with(
                skill(5_209_701, "ReconstructedSummon", 4_000),
                &[("_kDamageParam1", json!([]))],
            ),
            with(
                skill(21, "TimedBlast", 4_000),
                &[
                    ("_iActionTime", json!(16_000)),
                    ("_kDescData", json!(["", "15"])),
                ],
            ),
        ]),
    );
    let data = GameData::load(&root);
    let _ = std::fs::remove_dir_all(&root);
    let book = BossSkillSets::new(&data, BossSkillOptions::default())
        .for_npc(1, 0)
        .unwrap();
    let summon = &book.skills[0];
    assert_eq!(summon.summon_npc, 2);
    assert_eq!(summon.summon_count, 4);
    assert_eq!(summon.summon_life_ms, 5_000);
    assert_eq!(summon.summon_blast, 11);
    assert!(!summon.hits_players);
    let reconstructed = book
        .skills
        .iter()
        .find(|skill| skill.id == 5_209_701)
        .unwrap();
    assert_eq!(reconstructed.summon_npc, 5_001_035);
    assert_eq!(reconstructed.summon_life_ms, 15_000);
    assert_eq!(reconstructed.summon_blast, 21);
}

#[test]
fn boss_skill_ground_resolves_reconstructed_npc_life_and_blast() {
    let root = std::env::temp_dir().join(format!(
        "ro3-boss-ground-{}-{}",
        std::process::id(),
        NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed)
    ));
    write(
        &root.join("config/NPCConfig.json"),
        &table(vec![
            npc(1, 1, 3, vec![5_210_601, 5_207_101]),
            with(
                npc(5_001_042, 4, 0, vec![]),
                &[("_kRespawnSkill", json!(5_214_901))],
            ),
            npc(5_001_031, 4, 0, vec![]),
        ]),
    );
    write(
        &root.join("config/SkillConfig.json"),
        &table(vec![
            with(
                skill(5_210_601, "ReconstructedGround", 4_000),
                &[
                    ("_iActionTime", json!(5_000)),
                    ("_kDamageParam1", json!([])),
                ],
            ),
            with(
                skill(5_207_101, "ShortGround", 4_000),
                &[
                    ("_iActionTime", json!(1_000)),
                    ("_kDamageParam1", json!([])),
                ],
            ),
            skill(5_214_901, "GravestoneBlast", 4_000),
        ]),
    );
    let data = GameData::load(&root);
    let _ = std::fs::remove_dir_all(&root);
    let book = BossSkillSets::new(&data, BossSkillOptions::default())
        .for_npc(1, 0)
        .unwrap();
    let tombstone = book
        .skills
        .iter()
        .find(|skill| skill.id == 5_210_601)
        .unwrap();
    assert_eq!(tombstone.ground_npc, 5_001_042);
    assert_eq!(tombstone.ground_life_ms, 5_000);
    assert_eq!(tombstone.ground_blast, 5_214_901);
    assert!(!tombstone.hits_players);
    let horong = book
        .skills
        .iter()
        .find(|skill| skill.id == 5_207_101)
        .unwrap();
    assert_eq!(horong.ground_npc, 5_001_031);
    assert_eq!(horong.ground_life_ms, 3_000);
    assert_eq!(horong.ground_blast, 0);
}

#[test]
fn boss_skill_subtype_gate_accepts_only_npc_type_1_subtypes_3_4_6() {
    for subtype in 0..=7 {
        let data = load_data(
            table(vec![npc(1, 1, subtype, vec![10])]),
            table(vec![skill(10, "Test_Aoe", 4000)]),
            &[],
        );
        assert_eq!(
            BossSkillSets::new(&data, BossSkillOptions::default())
                .for_npc(1, 0)
                .is_some(),
            matches!(subtype, 3 | 4 | 6),
            "subtype {subtype}"
        );
    }
    let town = load_data(
        table(vec![npc(1, 2, 6, vec![10])]),
        table(vec![skill(10, "Test_Aoe", 4000)]),
        &[],
    );
    assert!(BossSkillSets::new(&town, BossSkillOptions::default())
        .for_npc(1, 0)
        .is_none());
    let missing = load_data(json!({}), table(vec![skill(10, "Test_Aoe", 4000)]), &[]);
    assert!(BossSkillSets::new(&missing, BossSkillOptions::default())
        .for_npc(99, 0)
        .is_none());
}

#[test]
fn boss_skill_filters_normal_swing_heal_and_unplayable_rows() {
    let rows = vec![
        skill(1, "Normal", 4000),
        with(skill(2, "Boss_NormalAttack1", 4000), &[]),
        with(
            skill(3, "FlaggedSwing", 4000),
            &[("_iIsNormalAtk", json!(1))],
        ),
        with(skill(4, "Heal", 4000), &[("_iDmgType", json!(3))]),
        with(skill(5, "NoTiming", 4000), &[("_iActionTime", json!(0))]),
        with(skill(6, "NoShow", 4000), &[("_iScriptShow", json!(0))]),
        with(
            skill(7, "NoEffect", 4000),
            &[("_kDamageParam1", json!([])), ("_kDamageParam2", json!([]))],
        ),
        skill(20, "Playable", 4000),
        with(
            skill(30, "Summon", 4000),
            &[("_kDamageParam1", json!([])), ("_kLogicData", json!([100]))],
        ),
        with(
            skill(40, "Ground", 4000),
            &[("_kDamageParam1", json!([])), ("_kLogicData", json!([101]))],
        ),
    ];
    let data = load_data(
        table(vec![
            npc(1, 1, 4, (1..=40).collect()),
            npc(100, 1, 0, vec![]),
            npc(101, 4, 0, vec![]),
        ]),
        table(rows),
        &[],
    );
    let book = BossSkillSets::new(&data, BossSkillOptions::default())
        .for_npc(1, 1)
        .unwrap();
    assert_eq!(
        book.skills.iter().map(|skill| skill.id).collect::<Vec<_>>(),
        vec![20, 30, 40]
    );
}

#[test]
fn boss_skill_placeholder_cooldown_rule_matches_upstream() {
    let short = one_skill_book(vec![skill(1, "Short", 1000), skill(2, "Zero", 0)]).unwrap();
    assert_eq!(short.skills.len(), 1);
    assert_eq!(short.skills[0].id, 1);
    assert_eq!(short.skills[0].cd_ms, 15_000);

    let mixed = one_skill_book(vec![skill(1, "Short", 1000), skill(2, "Real", 4000)]).unwrap();
    assert_eq!(mixed.skills.len(), 1);
    assert_eq!(mixed.skills[0].id, 2);
    assert_eq!(mixed.skills[0].cd_ms, 4000);

    let wipe_participates = one_skill_book(vec![
        skill(1, "Short", 1000),
        with(
            skill(2, "Wipe", 4000),
            &[("_kDamageParam1", json!([9_999_999]))],
        ),
    ]);
    assert!(wipe_participates.is_none());

    assert!(one_skill_book(vec![with(
        skill(1, "Heal", 4000),
        &[("_iDmgType", json!(3))]
    )])
    .is_none());
}

#[test]
fn boss_skill_numbered_variants_form_phase_tiers() {
    let book = one_skill_book(vec![
        skill(1, "Test_Aoe", 4000),
        skill(2, "Test_Aoe2", 4000),
        skill(3, "Test_Aoe3", 4000),
    ])
    .unwrap();
    assert_eq!(book.phases, 3);
    assert_eq!(book.phase_hp_bp, vec![5000, 2500]);
    assert_eq!(
        book.skills
            .iter()
            .map(|skill| (skill.from_phase, skill.to_phase))
            .collect::<Vec<_>>(),
        vec![(0, 0), (1, 1), (2, usize::MAX)]
    );

    let skill_numbers = one_skill_book(vec![
        skill(1, "Skill1", 4000),
        skill(2, "Skill2", 4000),
        skill(3, "Skill3", 4000),
        skill(4, "Skill4", 4000),
        skill(5, "Skill5", 4000),
    ])
    .unwrap();
    assert_eq!(skill_numbers.phases, 1);
    assert!(skill_numbers.phase_hp_bp.is_empty());

    let too_many = one_skill_book(vec![
        skill(1, "Test_Aoe", 4000),
        skill(2, "Test_Aoe2", 4000),
        skill(3, "Test_Aoe3", 4000),
        skill(4, "Test_Aoe4", 4000),
        skill(5, "Test_Aoe5", 4000),
    ])
    .unwrap();
    assert_eq!(too_many.phases, 1);
}

#[test]
fn boss_skill_once_9999999_ms_starts_phase_one_and_is_spent() {
    let book = one_skill_book(vec![
        skill(1, "Normal", 10_000),
        skill(2, "Once", 9_999_999),
    ])
    .unwrap();
    assert_eq!(book.phases, 2);
    assert_eq!(book.phase_hp_bp, vec![5000]);
    assert_eq!(book.skills[1].from_phase, 1);
    assert!(book.skills[1].once);

    let mut runtime = BossSkillRuntime::new(book.clone(), BossSkillOptions::default());
    assert!(runtime.tick(0, 100, 100, 0.0).is_none());
    assert_eq!(runtime.ready_ms[1], i64::MAX);
    assert!(runtime.tick(3000, 100, 100, 0.0).is_some());
    assert!(runtime.tick(6000, 49, 100, 0.0).is_some());
    assert_eq!(runtime.last_cast_ms[1], 6000);
    assert_eq!(runtime.ready_ms[1], i64::MAX);
    assert!(runtime.tick(20_000, 49, 100, 0.0).is_some());
    assert_eq!(runtime.last_cast_ms[1], 6000);

    let not_once = one_skill_book(vec![skill(1, "Long", 999_999)]).unwrap();
    assert_eq!(not_once.phases, 1);
    assert!(!not_once.skills[0].once);
}

#[test]
fn boss_skill_phase_at_uses_at_or_below_bp_and_handles_zero_max_hp() {
    let book = one_skill_book(vec![
        skill(1, "Test_Aoe", 4000),
        skill(2, "Test_Aoe2", 4000),
        skill(3, "Test_Aoe3", 4000),
    ])
    .unwrap();
    assert_eq!(book.phase_at(100, 100), 0);
    assert_eq!(book.phase_at(50, 100), 1);
    assert_eq!(book.phase_at(25, 100), 2);
    assert_eq!(book.phase_at(10, 100), 2);
    assert_eq!(book.phase_at(0, 0), 0);
}

#[test]
fn boss_skill_reach_uses_target_distance_or_area_radius() {
    let target = one_skill_book(vec![with(
        skill(1, "Target", 4000),
        &[("_iDistanceMax", json!(50))],
    )])
    .unwrap();
    assert_eq!(target.skills[0].reach_m, 2.0);
    let anywhere = one_skill_book(vec![with(
        skill(1, "Anywhere", 4000),
        &[("_iDistanceMax", json!(9999))],
    )])
    .unwrap();
    assert_eq!(anywhere.skills[0].reach_m, 15.0);

    let area = one_skill_book(vec![with(
        skill(1, "Area", 4000),
        &[
            ("_iRangeType", json!(2)),
            ("_iRelease", json!(0)),
            ("_kRange", json!([800])),
        ],
    )])
    .unwrap();
    assert_eq!(area.skills[0].radius_m, 8.0);
    assert_eq!(area.skills[0].reach_m, 8.0);

    let data = load_data(
        table(vec![npc(1, 1, 4, vec![1, 2, 3])]),
        table(vec![
            with(
                skill(1, "ShowArea", 4000),
                &[
                    ("_iScriptShow", json!(7)),
                    ("_iRangeType", json!(2)),
                    ("_kRange", json!([5])),
                ],
            ),
            with(
                skill(2, "DefaultArea", 4000),
                &[("_iRangeType", json!(2)), ("_kRange", json!([0]))],
            ),
            with(
                skill(3, "CappedArea", 4000),
                &[("_iRangeType", json!(2)), ("_kRange", json!([800]))],
            ),
        ]),
        &[(7, json!({"1": {"m_fAtkRange": 6.0}}))],
    );
    let options = BossSkillOptions {
        max_reach: 4.0,
        ..Default::default()
    };
    let book = BossSkillSets::new(&data, options).for_npc(1, 0).unwrap();
    assert_eq!(book.skills[0].radius_m, 6.0);
    assert_eq!(book.skills[0].reach_m, 4.0);
    assert_eq!(book.skills[1].radius_m, 5.0);
    assert_eq!(book.skills[1].reach_m, 4.0);

    let tolerant = one_skill_book(vec![with(
        skill(1, "Target", 4000),
        &[("_iDistanceMax", json!(50))],
    )])
    .unwrap();
    let mut runtime = BossSkillRuntime::new(tolerant.clone(), BossSkillOptions::default());
    assert!(runtime.tick(0, 100, 100, 0.0).is_none());
    assert!(runtime.tick(3000, 100, 100, 2.4).is_some());
    let mut runtime = BossSkillRuntime::new(tolerant, BossSkillOptions::default());
    assert!(runtime.tick(0, 100, 100, 0.0).is_none());
    assert!(runtime.tick(3000, 100, 100, 2.6).is_none());
}

#[test]
fn boss_skill_scheduler_respects_first_delay_busy_public_gap_and_recast_cd() {
    let book = one_skill_book(vec![
        with(
            skill(1, "One", 10_000),
            &[("_iChantFix", json!(500)), ("_iActionTime", json!(500))],
        ),
        with(
            skill(2, "Two", 4000),
            &[
                ("_iChantFix", json!(500)),
                ("_iActionTime", json!(500)),
                ("_iPubCD", json!([10_000])),
            ],
        ),
    ])
    .unwrap();
    let mut runtime = BossSkillRuntime::new(book, BossSkillOptions::default());
    assert!(runtime.tick(0, 100, 100, 0.0).is_none());
    assert!(runtime.tick(2999, 100, 100, 0.0).is_none());
    assert!(runtime.tick(3000, 100, 100, 0.0).is_some());
    assert_eq!(runtime.last_cast_ms[0], 3000);
    assert_eq!(runtime.busy_until_ms, 4000);
    assert_eq!(runtime.next_special_ms, 6000);
    assert!(runtime.tick(3999, 100, 100, 0.0).is_none());
    assert!(runtime.tick(5999, 100, 100, 0.0).is_none());
    assert!(runtime.tick(6000, 100, 100, 0.0).is_some());
    assert_eq!(runtime.last_cast_ms[1], 6000);
    assert_eq!(runtime.next_special_ms, 16_000);
    assert!(runtime.tick(13_000, 100, 100, 0.0).is_none());
    assert!(runtime.tick(15_999, 100, 100, 0.0).is_none());
    assert!(runtime.tick(16_000, 100, 100, 0.0).is_some());
    assert_eq!(runtime.last_cast_ms[0], 16_000);
}

#[test]
fn boss_skill_phase_opener_beats_normal_and_bypasses_only_global_gap() {
    let book = one_skill_book(vec![
        // A mixed family retains only rows with a real cooldown, so the normal
        // rotation row must itself clear the 3000ms placeholder cutoff.
        with(skill(1, "Normal", 10_000), &[("_iActionTime", json!(500))]),
        skill(2, "Once", 9_999_999),
    ])
    .unwrap();
    let mut runtime = BossSkillRuntime::new(book.clone(), BossSkillOptions::default());
    assert!(runtime.tick(0, 100, 100, 0.0).is_none());
    assert!(runtime.tick(3000, 100, 100, 0.0).is_some());
    assert_eq!(runtime.next_special_ms, 5500);
    assert!(runtime.tick(5000, 49, 100, 0.0).is_some());
    assert_eq!(runtime.last_cast_ms[1], 5000);

    let mut runtime = BossSkillRuntime::new(book, BossSkillOptions::default());
    assert!(runtime.tick(0, 100, 100, 0.0).is_none());
    assert!(runtime.tick(3000, 100, 100, 0.0).is_some());
    assert!(runtime.tick(7000, 49, 100, 100.0).is_none());
    assert_eq!(runtime.openers, 1);
}

#[test]
fn boss_skill_phase_jump_drops_skipped_openers_and_keeps_current_phase() {
    let book = one_skill_book(vec![
        skill(1, "Test_Aoe", 10_000),
        skill(2, "Test_Aoe2", 10_000),
        skill(3, "Test_Aoe3", 10_000),
    ])
    .unwrap();
    let mut runtime = BossSkillRuntime::new(book, BossSkillOptions::default());
    assert!(runtime.tick(0, 100, 100, 0.0).is_none());
    assert!(runtime.tick(3000, 100, 100, 0.0).is_some());
    assert!(runtime.tick(6000, 10, 100, 100.0).is_none());
    assert_eq!(runtime.phase, 2);
    assert_eq!(runtime.openers, 1);
    assert_eq!(runtime.opener.iter().filter(|&&flag| flag).count(), 1);
    assert!(!runtime.opener[1]);
    assert!(runtime.opener[2]);
}

#[test]
fn boss_skill_reset_restarts_first_delay_and_invalidates_cast_serial() {
    let book = one_skill_book(vec![skill(1, "Only", 10_000)]).unwrap();
    let mut runtime = BossSkillRuntime::new(book, BossSkillOptions::default());
    assert!(runtime.tick(0, 100, 100, 0.0).is_none());
    assert!(runtime.tick(3000, 100, 100, 0.0).is_some());
    let serial = runtime.cast_serial;
    runtime.reset();
    assert!(runtime.cast_serial > serial);
    assert!(!runtime.engaged);
    assert_eq!(runtime.phase, 0);
    assert!(runtime.ready_ms.iter().all(|&value| value == 0));
    assert!(runtime.last_cast_ms.iter().all(|&value| value == 0));
    assert!(runtime.opener.iter().all(|&flag| !flag));
    assert_eq!(runtime.openers, 0);
    assert_eq!(runtime.busy_until_ms, 0);
    assert_eq!(runtime.next_special_ms, 0);
    assert!(runtime.tick(100_000, 100, 100, 0.0).is_none());
    assert!(runtime.tick(102_999, 100, 100, 0.0).is_none());
    assert!(runtime.tick(103_000, 100, 100, 0.0).is_some());
}

#[test]
fn boss_skill_missing_or_malformed_data_degrades_to_none() {
    let missing_npc = load_data(json!({}), table(vec![skill(1, "Playable", 4000)]), &[]);
    assert!(
        BossSkillSets::new(&missing_npc, BossSkillOptions::default())
            .for_npc(1, 0)
            .is_none()
    );

    let missing_skill = load_data(table(vec![npc(1, 1, 4, vec![99])]), json!({}), &[]);
    assert!(
        BossSkillSets::new(&missing_skill, BossSkillOptions::default())
            .for_npc(1, 0)
            .is_none()
    );

    let malformed = load_data(
        table(vec![with(
            npc(1, 1, 4, vec![1]),
            &[("_kSkills", json!("bad"))],
        )]),
        table(vec![skill(1, "Playable", 4000)]),
        &[],
    );
    assert!(BossSkillSets::new(&malformed, BossSkillOptions::default())
        .for_npc(1, 0)
        .is_none());

    let no_timing = one_skill_book(vec![with(
        skill(1, "NoTiming", 4000),
        &[
            ("_iActionTime", json!(0)),
            ("_iChantFix", json!(0)),
            ("_iChantVar", json!(0)),
        ],
    )]);
    assert!(no_timing.is_none());
}

#[test]
fn ilmata_whaleback_rotation_comes_from_ai_blocks_not_empty_npc_skill_lists() {
    let data = load_data(
        table(vec![
            with(
                npc(6100000, 1, 6, vec![]),
                &[("_iAISpecial", json!("kunBenSecStat"))],
            ),
            with(
                npc(6100024, 1, 6, vec![]),
                &[("_iAISpecial", json!("kunBenSecStatEasy"))],
            ),
            npc(6090001, 1, 0, vec![]),
        ]),
        table(vec![
            skill(6100000, "S01_gve01_Stat2_skill01_1", 45_000),
            skill(6100100, "S01_gve01_Stat2_skill02_1", 45_000),
            skill(6100700, "S01_gve01_Stat2_skill08_1", 45_000),
            skill(6101100, "S01_gve01_Stat2_skill12_1", 2_166),
            with(
                skill(6102700, "S01_gve01_Stat2_skill25_1", 1_000),
                &[("_iScriptShow", json!(0))],
            ),
            with(
                skill(6103400, "S01_gve01_Stat2_skill32_1", 45_000),
                &[("_iScriptShow", json!(0)), ("_iActionTime", json!(0))],
            ),
            skill(6104400, "SeaMonsterATk6", 45_000),
            with(
                skill(6104500, "S01_gve01_Stat2_skill45_1", 35_000),
                &[("_iScriptShow", json!(0)), ("_iActionTime", json!(0))],
            ),
            skill(6104600, "S01_gve01_Stat2_skill46_1", 45_000),
            with(
                skill(6105500, "S01_gve01_Stat2_skill55_1", 45_000),
                &[("_iScriptShow", json!(0)), ("_iActionTime", json!(0))],
            ),
            skill(6106100, "S01_gve01_Stat2_skill61_1", 45_000),
        ]),
        &[],
    );
    let sets = BossSkillSets::new(&data, BossSkillOptions::default());
    let hard = sets.for_npc(6100000, 6101100).unwrap();
    assert_eq!(hard.family, "Ilmata kunBenSecStat");
    assert_eq!(
        hard.skills.iter().map(|skill| skill.id).collect::<Vec<_>>(),
        vec![6100000, 6100100, 6100700]
    );
    assert_eq!(hard.skills[0].from_phase, 0);
    assert_eq!(hard.skills[1].from_phase, 0);
    assert!(hard.skills[2..]
        .iter()
        .all(|skill| skill.from_phase == usize::MAX));
    let mut runtime = BossSkillRuntime::new(hard, BossSkillOptions::default());
    assert!(runtime.tick(0, 100, 100, 0.0).is_none());
    assert_eq!(
        runtime.tick(3_000, 100, 100, 0.0).unwrap().skill_id,
        6100000
    );

    let easy = sets.for_npc(6100024, 6101100).unwrap();
    assert_eq!(easy.family, "Ilmata kunBenSecStatEasy");
    assert_eq!(
        easy.skills.iter().map(|skill| skill.id).collect::<Vec<_>>(),
        vec![6104600, 6106100]
    );
    assert_eq!(easy.skills[0].from_phase, 0);
    assert!(easy.skills[1..]
        .iter()
        .all(|skill| skill.from_phase == usize::MAX));
}

#[test]
fn ilmata_variants_select_the_difficulty_rows_and_keep_script_casts_out_of_rotation() {
    let data = load_data(
        table(vec![
            with(
                npc(6000021, 1, 6, vec![]),
                &[("_iAISpecial", json!("KunBenBoss_GVE_Easy"))],
            ),
            with(
                npc(6000040, 1, 6, vec![]),
                &[("_iAISpecial", json!("KunBenBoss_GVE_Normal"))],
            ),
        ]),
        table(vec![
            skill(6001000, "S01_gve01_skill01_1", 45_000),
            skill(6001001, "S01_gve01_skill02_1", 45_000),
            skill(6001002, "S01_gve01_skill02_1_2", 45_000),
            skill(6001003, "S01_gve01_skill02_1_3", 45_000),
            skill(6008000, "S01_gve01_skill08_1", 45_000),
            skill(6008001, "S01_gve01_skill08_1_2", 45_000),
            skill(6008002, "S01_gve01_skill08_1_3", 45_000),
            skill(6021000, "S01_gve01kun_skill01_1", 45_000),
        ]),
        &[],
    );
    let sets = BossSkillSets::new(&data, BossSkillOptions::default());
    let easy = sets.for_npc(6000021, 0).unwrap();
    assert_eq!(
        easy.skills.iter().map(|skill| skill.id).collect::<Vec<_>>(),
        vec![6001000, 6001002, 6008001]
    );
    assert_eq!(easy.skills[0].from_phase, 0);
    assert_eq!(easy.skills[2].from_phase, usize::MAX);
    let normal = sets.for_npc(6000040, 0).unwrap();
    assert_eq!(
        normal
            .skills
            .iter()
            .map(|skill| skill.id)
            .collect::<Vec<_>>(),
        vec![6001000, 6001003, 6008002]
    );
    assert_eq!(normal.skills[2].from_phase, usize::MAX);
}

use super::scripted::{
    parse_scene, parse_seek, seek_chat, validate_seek, ActorResolver, MechanicsRuntime,
    ScriptedCatalog, Seek, SeekEvent, SeekLook, SeekParticipant, Trigger, TriggerKind,
    SEEK_FALLBACK_COUNTDOWN_MS,
};
use ro3_data::MapPoint;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

#[derive(Clone)]
struct Resolver {
    points: HashMap<i64, MapPoint>,
    chats: HashSet<i32>,
    times: HashMap<i32, u64>,
}

impl Resolver {
    fn new() -> Self {
        let points = HashMap::from([
            (
                67,
                MapPoint {
                    x: 0.0,
                    y: 0.0,
                    z: 0.0,
                    face: 0.0,
                },
            ),
            (
                68,
                MapPoint {
                    x: 5.0,
                    y: 0.0,
                    z: 0.0,
                    face: 0.0,
                },
            ),
            (
                78,
                MapPoint {
                    x: 30.0,
                    y: 0.0,
                    z: 0.0,
                    face: 0.0,
                },
            ),
            (
                79,
                MapPoint {
                    x: 60.0,
                    y: 0.0,
                    z: 0.0,
                    face: 0.0,
                },
            ),
        ]);
        let chats = HashSet::from([
            5310005, 5310006, 5310007, 5310010, 5310011, 5310012, 5310013, 5310014,
        ]);
        Self {
            points,
            chats,
            times: HashMap::from([(5310010, 5_000)]),
        }
    }
}

impl ActorResolver for Resolver {
    fn npc_type(&self, npc: i32) -> Option<i64> {
        (npc == 400097).then_some(1)
    }
    fn has_point(&self, point: i64) -> bool {
        self.points.contains_key(&point)
    }
    fn has_buff(&self, _buff: i32) -> bool {
        false
    }
    fn has_chat(&self, chat: i32) -> bool {
        self.chats.contains(&chat)
    }
    fn chat_time_ms(&self, chat: i32) -> Option<u64> {
        self.times.get(&chat).copied()
    }
    fn scene_point(&self, point: i64) -> Option<MapPoint> {
        self.points.get(&point).copied()
    }
}

fn seek() -> Seek {
    Seek {
        rounds: 2,
        searched_radius: 8.0,
        opening: vec![5310011, 5310012, 5310013],
        round: 5310005,
        countdown: 5310010,
        longer: 5310006,
        won: 5310007,
        found: 5310014,
    }
}

fn triggers() -> Vec<Trigger> {
    [67, 68, 78, 79]
        .into_iter()
        .map(|id| Trigger {
            kind: TriggerKind::Point,
            id,
            radius: 3.0,
            interaction: false,
        })
        .collect()
}

fn actor() -> Vec<super::scripted::SceneActor> {
    vec![super::scripted::SceneActor {
        npc: 400097,
        point: 67,
        buffs: Vec::new(),
        offset: [0.0, 0.0],
        companion: false,
    }]
}

fn participant(role: i64, x: f32) -> SeekParticipant {
    SeekParticipant {
        role,
        pos: [x, 0.0, 0.0],
    }
}

fn take(
    runtime: &mut MechanicsRuntime,
    generation: u64,
    now: u64,
    members: &[SeekParticipant],
    resolver: &Resolver,
) -> Vec<SeekEvent> {
    runtime
        .take_due_seek(1, generation, now, 1234, members, resolver)
        .unwrap_or_default()
}

fn chats(events: &[SeekEvent]) -> Vec<i32> {
    events
        .iter()
        .filter_map(|event| match event {
            SeekEvent::Say(notify) => Some(notify.chat_id),
            _ => None,
        })
        .collect()
}

fn start_round(runtime: &mut MechanicsRuntime, generation: u64, resolver: &Resolver) {
    // Opening callbacks at 1000/2500/4000, then round chat at 5500.
    for now in [1_000, 2_500, 4_000] {
        take(runtime, generation, now, &[], resolver);
    }
    assert_eq!(
        chats(&take(runtime, generation, 5_500, &[], resolver)),
        [5310005]
    );
    assert_eq!(runtime.seeks[&1].due_at_ms, 8_500);
    assert!(take(runtime, generation, 8_499, &[], resolver).is_empty());
    assert_eq!(
        chats(&take(runtime, generation, 8_500, &[], resolver)),
        [5310010]
    );
    assert_eq!(runtime.seeks[&1].due_at_ms, 13_500);
    assert!(take(runtime, generation, 13_499, &[], resolver).is_empty());
}

#[test]
fn opening_countdown_and_lookup_timing_is_exact() {
    let resolver = Resolver::new();
    let mut runtime = MechanicsRuntime::default();
    runtime.start_seek(1, 42, 7, &seek(), &triggers(), 1_000);
    assert_eq!(runtime.seeks[&1].round, 1);
    assert!(runtime.seeks[&1].searched.is_empty());
    let first = take(&mut runtime, 7, 1_000, &[], &resolver);
    assert_eq!(chats(&first), [5310011]);
    let notify = match &first[0] {
        SeekEvent::Say(notify) => notify,
        _ => panic!(),
    };
    assert_eq!(notify.chat_id, 5310011);
    assert_eq!(notify.player_id, 1234);
    assert_eq!(notify.source, ro3_proto::romsg::MsgSource::Npc as i32);
    assert_eq!(
        chats(&take(&mut runtime, 7, 2_500, &[], &resolver)),
        [5310012]
    );
    assert_eq!(
        chats(&take(&mut runtime, 7, 4_000, &[], &resolver)),
        [5310013]
    );
    assert_eq!(runtime.seeks[&1].due_at_ms, 5_500);
    assert_eq!(
        chats(&take(&mut runtime, 7, 5_500, &[], &resolver)),
        [5310005]
    );
    assert_eq!(
        chats(&take(&mut runtime, 7, 8_500, &[], &resolver)),
        [5310010]
    );
    assert!(take(&mut runtime, 7, 13_499, &[], &resolver).is_empty());
    // An empty lookup is a no-op and cancels future work.
    let empty = take(&mut runtime, 7, 13_500, &[], &resolver);
    assert_eq!(empty, vec![SeekEvent::Look(SeekLook::Empty)]);
    assert!(!runtime.seeks.contains_key(&1));
    assert_eq!(seek_chat(1, 0).player_id, 0);
}

#[test]
fn found_resets_round_and_searched_points_without_reopening() {
    let resolver = Resolver::new();
    let mut runtime = MechanicsRuntime::default();
    runtime.start_seek(1, 42, 7, &seek(), &triggers(), 1_000);
    start_round(&mut runtime, 7, &resolver);
    let found = take(&mut runtime, 7, 13_500, &[participant(1, 10.0)], &resolver);
    assert_eq!(chats(&found), [5310014]);
    assert!(found.contains(&SeekEvent::Look(SeekLook::Found)));
    assert_eq!(runtime.seeks[&1].round, 1);
    assert!(runtime.seeks[&1].searched.is_empty());
    assert_eq!(runtime.seeks[&1].due_at_ms, 16_500);
    assert!(take(&mut runtime, 7, 16_499, &[], &resolver).is_empty());
    assert_eq!(
        chats(&take(&mut runtime, 7, 16_500, &[], &resolver)),
        [5310005]
    );
    // The reset reuses the round phase; there are no more opening bubbles.
    assert_eq!(runtime.seeks[&1].due_at_ms, 19_500);
}

#[test]
fn searched_radius_marks_neighbours_and_repeated_point_fails() {
    let resolver = Resolver::new();
    let mut runtime = MechanicsRuntime::default();
    runtime.start_seek(1, 42, 7, &seek(), &triggers(), 1_000);
    start_round(&mut runtime, 7, &resolver);
    let passed = take(&mut runtime, 7, 13_500, &[participant(1, 0.0)], &resolver);
    assert_eq!(chats(&passed), [5310006]);
    assert!(passed
        .iter()
        .all(|event| !matches!(event, SeekEvent::Look(_))));
    assert_eq!(runtime.seeks[&1].round, 2);
    assert_eq!(runtime.seeks[&1].searched, HashSet::from([67, 68]));
    take(&mut runtime, 7, 16_500, &[], &resolver);
    take(&mut runtime, 7, 19_500, &[], &resolver);
    let repeated = take(&mut runtime, 7, 24_500, &[participant(1, 0.0)], &resolver);
    assert_eq!(chats(&repeated), [5310014]);
    assert_eq!(runtime.seeks[&1].round, 1);
    assert!(runtime.seeks[&1].searched.is_empty());
}

#[test]
fn every_member_must_hide_and_final_second_place_wins() {
    let resolver = Resolver::new();
    let mut runtime = MechanicsRuntime::default();
    runtime.start_seek(1, 42, 7, &seek(), &triggers(), 1_000);
    start_round(&mut runtime, 7, &resolver);
    let found = take(
        &mut runtime,
        7,
        13_500,
        &[participant(1, 0.0), participant(2, 10.0)],
        &resolver,
    );
    assert!(found.contains(&SeekEvent::Look(SeekLook::Found)));
    take(&mut runtime, 7, 16_500, &[], &resolver);
    take(&mut runtime, 7, 19_500, &[], &resolver);
    take(
        &mut runtime,
        7,
        24_500,
        &[participant(1, 0.0), participant(2, 5.0)],
        &resolver,
    );
    take(&mut runtime, 7, 27_500, &[], &resolver);
    take(&mut runtime, 7, 30_500, &[], &resolver);
    // Both members must use a place that round one did not search.
    let won = take(
        &mut runtime,
        7,
        35_500,
        &[participant(1, 60.0), participant(2, 30.0)],
        &resolver,
    );
    assert_eq!(chats(&won), [5310007]);
    assert!(won.contains(&SeekEvent::Look(SeekLook::Won {
        completion_index: 3,
        point: 79
    })));
    assert!(!runtime.seeks.contains_key(&1));
    assert!(take(&mut runtime, 7, 99_999, &[participant(1, 30.0)], &resolver).is_empty());
}

#[test]
fn generation_replacement_and_cleanup_cancel_old_timers() {
    let resolver = Resolver::new();
    let mut runtime = MechanicsRuntime::default();
    runtime.start_seek(1, 42, 7, &seek(), &triggers(), 1_000);
    take(&mut runtime, 7, 1_000, &[], &resolver);
    runtime.start_seek(1, 42, 8, &seek(), &triggers(), 2_000);
    assert!(take(&mut runtime, 7, 5_500, &[], &resolver).is_empty());
    assert_eq!(runtime.seeks[&1].due_at_ms, 2_000);
    assert_eq!(
        chats(&take(&mut runtime, 8, 2_000, &[], &resolver)),
        [5310011]
    );
    runtime.clear_instance(1);
    assert!(!runtime.seeks.contains_key(&1));
    assert!(take(&mut runtime, 8, 99_999, &[], &resolver).is_empty());
}

#[test]
fn countdown_fallback_is_only_for_absent_rows() {
    let mut resolver = Resolver::new();
    resolver.times.clear();
    let mut runtime = MechanicsRuntime::default();
    runtime.start_seek(1, 42, 7, &seek(), &triggers(), 1_000);
    take(&mut runtime, 7, 1_000, &[], &resolver);
    take(&mut runtime, 7, 2_500, &[], &resolver);
    take(&mut runtime, 7, 4_000, &[], &resolver);
    let invalid = take(&mut runtime, 7, 5_500, &[], &resolver);
    assert_eq!(chats(&invalid), [5310005]);
    assert_eq!(invalid.last(), Some(&SeekEvent::InvalidCountdown));
    assert!(!runtime.seeks.contains_key(&1));

    resolver.chats.remove(&5310010);
    runtime.start_seek(1, 42, 8, &seek(), &triggers(), 1_000);
    for now in [1_000, 2_500, 4_000, 5_500, 8_500] {
        take(&mut runtime, 8, now, &[], &resolver);
    }
    assert_eq!(
        runtime.seeks[&1].due_at_ms,
        8_500 + SEEK_FALLBACK_COUNTDOWN_MS
    );
}

fn scene_value() -> Value {
    json!({
        "name": "seek", "steps": [{
            "quest": 1, "stage": "seek", "actors": [{"npc": 400097, "point": 67}],
            "complete": [{"point": 67, "radius": 3}, {"point": 78, "radius": 3}],
            "seek": {"rounds": 2, "searchedRadius": 8, "opening": [5310011],
                "round": 5310005, "countdown": 5310010, "longer": 5310006,
                "won": 5310007, "found": 5310014}
        }]
    })
}

#[test]
fn parser_and_catalog_validation_reject_invalid_seek_shapes() {
    let value = scene_value();
    assert!(parse_scene(Some(1), &value).is_some());
    assert!(ScriptedCatalog::load().get(3120802).is_some());
    assert!(!ScriptedCatalog::load().is_rejected(3120802));
    assert!(validate_seek(
        &actor(),
        &triggers(),
        &seek(),
        &Resolver::new()
    ));

    for mutate in [
        |v: &mut Value| v["steps"][0]["seek"]["rounds"] = json!(0),
        |v: &mut Value| v["steps"][0]["seek"]["rounds"] = json!(-1),
        |v: &mut Value| v["steps"][0]["seek"]["searchedRadius"] = json!(-1),
        |v: &mut Value| v["steps"][0]["actors"] = json!([]),
        |v: &mut Value| v["steps"][0]["complete"] = json!([]),
        |v: &mut Value| v["steps"][0]["complete"][0] = json!({"region": 67}),
        |v: &mut Value| v["steps"][0]["complete"][0]["radius"] = json!(0),
        |v: &mut Value| v["steps"][0]["seek"]["unknown"] = json!(1),
        |v: &mut Value| v["steps"][0]["seek"]["opening"] = json!("bad"),
        |v: &mut Value| v["steps"][0]["seek"]["why"] = json!(1),
        |v: &mut Value| v["steps"][0]["slide"] = json!({"side": 1, "down": 2}),
        |v: &mut Value| v["steps"][0]["all"] = json!(true),
    ] {
        let mut bad = value.clone();
        mutate(&mut bad);
        assert!(parse_scene(Some(1), &bad).is_none(), "{bad}");
    }
    assert!(parse_seek(&json!({})).is_none());
    let mut missing_chat = seek();
    missing_chat.found = 999;
    assert!(!validate_seek(
        &actor(),
        &triggers(),
        &missing_chat,
        &Resolver::new()
    ));
    let mut bad_time = Resolver::new();
    bad_time.times.clear();
    assert!(!validate_seek(&actor(), &triggers(), &seek(), &bad_time));
}

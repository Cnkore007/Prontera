//! Authoritative raid-trial runtime backed by upstream
//! `Reconstructed/raid-trials.json`. The reconstructed encounter boundaries and
//! inferred timings are kept in the embedded document rather than invented here.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::OnceLock;

use rand::rngs::StdRng;
use rand::seq::SliceRandom;
use rand::Rng;
use rand::SeedableRng;
use ro3_proto::romsg::{
    ChatParamType, ChatParameter, ContinueTurningChangeNtf, ContinueTurningInfo, CustomData,
    CustomDataChange, CustomParam, MovementChangeNtf, MovementInfo, MovementTransitionType,
    MovementType, MovementWalk, MsgSource, NpcInteractionReq, NpcInteractionRsp,
    SkillEffectDisplayNotify, SkillEndNotify, SkillInterruptedInfo, SkillStartMoveNotify,
    SystemBoardCastMsgNtf, UseInSkillInfo, Vec3,
};
use serde::Deserialize;

use super::{aoi, boss_skills, msg_id, scripted};
use crate::{distance_xz, LoopState};

const TRIAL_TICK_MS: u64 = 500;
const TRIAL_GAP_MS: u64 = 6_000;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RaidDocument {
    version: u32,
    upstream: UpstreamRef,
    #[serde(rename = "about")]
    _about: String,
    #[serde(rename = "contract")]
    _contract: serde_json::Value,
    raids: BTreeMap<String, RaidScript>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UpstreamRef {
    repository: String,
    commit: String,
    path: String,
    keys: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RaidScript {
    name: String,
    bosses: Vec<i32>,
    #[serde(rename = "evidence")]
    _evidence: Vec<String>,
    #[serde(rename = "guessed")]
    _guessed: Vec<String>,
    #[serde(rename = "why", default)]
    _why: Vec<String>,
    trials: Vec<RaidTrial>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
#[serde(rename_all = "camelCase")]
struct RaidTrial {
    name: String,
    #[serde(rename = "why", default)]
    _why: String,
    start: TrialStart,
    #[serde(default)]
    tips: Vec<i32>,
    #[serde(default)]
    tip_param: String,
    window_ms: u64,
    #[serde(default)]
    boss: TrialBoss,
    #[serde(default)]
    colors: Vec<i32>,
    #[serde(default)]
    assign: bool,
    #[serde(default)]
    marks: Option<TrialMarks>,
    #[serde(default, rename = "tipByCount")]
    tip_by_count: BTreeMap<u32, i32>,
    #[serde(default)]
    carry: TrialCarry,
    #[serde(default, rename = "warnEffect")]
    warn_effect: i32,
    #[serde(default, rename = "warnEveryMs")]
    warn_every_ms: u64,
    #[serde(default)]
    collide: Option<TrialOutcome>,
    #[serde(default)]
    replay: Option<TrialReplay>,
    #[serde(default)]
    charge: Option<TrialCharge>,
    #[serde(default)]
    pull: Option<TrialPull>,
    #[serde(default)]
    link: Option<TrialLink>,
    #[serde(default)]
    objects: Vec<TrialObjectSpec>,
    rule: String,
    #[serde(default)]
    radius: f32,
    #[serde(default)]
    width: f32,
    #[serde(default)]
    depth: f32,
    success: Option<TrialOutcome>,
    fail: TrialOutcome,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrialStart {
    #[serde(default, rename = "firstMs")]
    first_ms: u64,
    #[serde(default, rename = "everyMs")]
    every_ms: u64,
    #[serde(default)]
    hp: Vec<u32>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
#[serde(default)]
#[derive(Default)]
struct TrialBoss {
    hold: bool,
    show: i32,
    #[serde(default)]
    invulnerable: bool,
    #[serde(default)]
    breakers: Vec<i64>,
    #[serde(default)]
    casts: Vec<TrialCast>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrialMarks {
    count: u32,
    #[serde(default)]
    buff: i32,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrialCarry {
    #[serde(default)]
    buff: i32,
    #[serde(default)]
    ms: u32,
    #[serde(default)]
    say: i32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrialReplay {
    tip: i32,
    #[serde(rename = "stepTip")]
    step_tip: i32,
    show: i64,
    #[serde(rename = "stepMs")]
    step_ms: u64,
    pool: Vec<TrialReplayStep>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
#[serde(rename_all = "camelCase")]
struct TrialReplayStep {
    skill: i64,
    #[serde(default, rename = "warnEffect")]
    warn_effect: i32,
    #[serde(default, rename = "delayMs")]
    delay_ms: u64,
    shape: String,
    radius: f32,
    #[serde(default)]
    width: f32,
    #[serde(default, rename = "innerRadius")]
    inner_radius: f32,
    #[serde(default, rename = "yawDeg")]
    yaw_deg: f32,
    #[serde(default, rename = "hpPercent")]
    hp_percent: u32,
    #[serde(default)]
    buff: i32,
    #[serde(default, rename = "buffMs")]
    buff_ms: u32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrialCharge {
    skill: i64,
    #[serde(rename = "warnEffect")]
    warn_effect: i32,
    #[serde(rename = "aimMs")]
    aim_ms: u64,
    #[serde(rename = "atMs")]
    at_ms: u64,
    #[serde(rename = "gapMs")]
    gap_ms: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
#[serde(rename_all = "camelCase")]
struct TrialPull {
    at_ms: u64,
    stop_metres: f32,
    effect: i32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrialLink {
    metres: f32,
    line: i32,
    stretched: i32,
    #[serde(rename = "stretchedMs")]
    stretched_ms: u64,
    effect: i32,
    gap: f32,
    #[serde(rename = "againMs")]
    again_ms: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrialCast {
    skill: i64,
    #[serde(rename = "everyMs")]
    every_ms: u64,
    #[serde(default)]
    beam: Option<(f32, f32)>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
#[serde(rename_all = "camelCase")]
#[derive(Default)]
struct TrialObjectSpec {
    #[serde(rename = "npc", deserialize_with = "deserialize_npcs")]
    npc: Vec<i32>,
    #[serde(rename = "why", default)]
    _why: String,
    at: TrialPlace,
    #[serde(default)]
    buffs: Vec<i32>,
    #[serde(default)]
    monster: bool,
    #[serde(default)]
    hits: u32,
    #[serde(default, rename = "match")]
    matching: bool,
    #[serde(default, rename = "use")]
    use_kind: String,
    #[serde(default)]
    chosen: bool,
    #[serde(default, rename = "markBuff")]
    mark_buff: i32,
    #[serde(default, rename = "markMs")]
    mark_ms: u32,
    #[serde(default)]
    linked: bool,
    #[serde(default)]
    lane: Option<(f32, f32)>,
    #[serde(default)]
    still: bool,
    #[serde(default)]
    sweep: bool,
    #[serde(default)]
    collide: bool,
    #[serde(default, rename = "cancelSameColor")]
    cancel_same_color: bool,
    #[serde(default, rename = "approachMs")]
    approach_ms: u64,
    #[serde(default)]
    tether: i32,
    #[serde(default)]
    chase: Option<TrialChase>,
    #[serde(default)]
    shuffle: Option<TrialShuffle>,
    #[serde(default, rename = "chosenGfx")]
    chosen_gfx: i32,
    #[serde(default)]
    fuse: Option<TrialFuse>,
    #[serde(default)]
    show: i64,
    #[serde(default)]
    spin: Option<TrialSpin>,
    #[serde(default)]
    knock: Option<TrialKnock>,
    #[serde(default)]
    burst: Option<TrialBurst>,
    #[serde(default)]
    waves: Option<TrialWaves>,
}

fn deserialize_npcs<'de, D>(deserializer: D) -> Result<Vec<i32>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Npcs {
        One(i32),
        Many(Vec<i32>),
    }
    Ok(match Npcs::deserialize(deserializer)? {
        Npcs::One(npc) => vec![npc],
        Npcs::Many(npcs) => npcs,
    })
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrialChase {
    #[serde(rename = "everyMs")]
    every_ms: u64,
    speed: f32,
    wander: f32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrialShuffle {
    #[serde(rename = "startMs")]
    start_ms: u64,
    swaps: u32,
    #[serde(rename = "everyMs")]
    every_ms: u64,
    skill: i64,
    effect: i32,
    #[serde(rename = "moveMs")]
    move_ms: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrialFuse {
    count: u32,
    buff: i32,
    #[serde(rename = "atMs")]
    at_ms: u64,
    early: i32,
    late: i32,
    glow: i32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrialSpin {
    #[serde(rename = "warnMs")]
    warn_ms: u64,
    #[serde(rename = "warnEffects")]
    warn_effects: Vec<i32>,
    #[serde(rename = "beamEffect")]
    beam_effect: i32,
    beams: u32,
    degrees: f32,
    length: f32,
    width: f32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrialKnock {
    metres: f32,
    effect: i32,
    #[serde(rename = "againMs")]
    again_ms: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrialBurst {
    npc: i32,
    lanes: u32,
    length: f32,
    width: f32,
    #[serde(rename = "atMs")]
    at_ms: u64,
    ms: u64,
    #[serde(rename = "warnEffect")]
    warn_effect: i32,
    #[serde(rename = "warnMs")]
    warn_ms: u64,
    #[serde(rename = "gapMs")]
    gap_ms: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrialWaves {
    count: u32,
    #[serde(default, rename = "everyMs")]
    every_ms: u64,
    #[serde(rename = "crossMs")]
    cross_ms: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
#[serde(default)]
struct TrialPlace {
    points: Vec<i64>,
    #[serde(default)]
    regions: Vec<i64>,
    #[serde(default)]
    group: i64,
    #[serde(default)]
    #[serde(rename = "onMarked")]
    on_marked: bool,
    #[serde(rename = "perPlayer")]
    per_player: u32,
    min: u32,
    max: u32,
    #[serde(default)]
    count: u32,
    #[serde(default)]
    #[serde(rename = "atBoss")]
    at_boss: bool,
    #[serde(default)]
    inward: f32,
    #[serde(rename = "onPlayers")]
    on_players: bool,
}

impl Default for TrialPlace {
    fn default() -> Self {
        Self {
            points: Vec::new(),
            regions: Vec::new(),
            group: 0,
            on_marked: false,
            per_player: 0,
            min: 0,
            max: u32::MAX,
            count: 0,
            at_boss: false,
            inward: 0.0,
            on_players: false,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrialOutcome {
    #[serde(default = "default_failing")]
    who: String,
    #[serde(default, rename = "hpPercent")]
    hp_percent: u32,
    #[serde(rename = "why", default)]
    _why: String,
    #[serde(default, rename = "perObject")]
    per_object: bool,
    #[serde(default, rename = "capPercent")]
    cap_percent: u32,
    #[serde(default)]
    skill: i32,
    #[serde(default)]
    buff: i32,
    #[serde(default, rename = "buffMs")]
    buff_ms: u32,
    #[serde(default)]
    say: i32,
    #[serde(default)]
    stagger: i32,
    #[serde(default, rename = "staggerMs")]
    stagger_ms: u32,
}

fn default_failing() -> String {
    "failing".into()
}

#[derive(Debug, Clone, Default)]
pub(crate) struct RaidTrialCatalog {
    by_boss: HashMap<i32, RaidScript>,
}

impl RaidTrialCatalog {
    pub(crate) fn load() -> &'static Self {
        static CATALOG: OnceLock<RaidTrialCatalog> = OnceLock::new();
        CATALOG.get_or_init(|| {
            let document: RaidDocument = serde_json::from_str(include_str!("raid_trials.json"))
                .expect("embedded raid trial reconstruction is valid JSON");
            Self::from_document(&document).expect("embedded raid trial reconstruction is valid")
        })
    }

    fn from_document(document: &RaidDocument) -> Option<Self> {
        if document.version != 1
            || document.upstream.repository.is_empty()
            || document.upstream.commit.is_empty()
            || document.upstream.path.is_empty()
            || document.raids.is_empty()
        {
            return None;
        }
        let mut by_boss = HashMap::new();
        for script in document.raids.values() {
            if script.name.is_empty()
                || script.bosses.is_empty()
                || script.trials.is_empty()
                || script.bosses.iter().any(|boss| *boss <= 0)
                || !script.trials.iter().all(valid_trial)
            {
                return None;
            }
            for boss in &script.bosses {
                if by_boss.insert(*boss, script.clone()).is_some() {
                    return None;
                }
            }
        }
        let upstream_keys = document.upstream.keys.iter().collect::<HashSet<_>>();
        if upstream_keys.len() != document.upstream.keys.len()
            || upstream_keys.len() != document.raids.len()
            || upstream_keys
                .into_iter()
                .any(|key| !document.raids.contains_key(key))
        {
            return None;
        }
        Some(Self { by_boss })
    }

    pub(crate) fn for_boss(&self, npc: i32) -> Option<&RaidScript> {
        self.by_boss.get(&npc)
    }

    pub(crate) fn trial_skills(npc: i32) -> HashSet<i64> {
        let mut skills = HashSet::new();
        if let Some(script) = Self::load().for_boss(npc) {
            for trial in &script.trials {
                if trial.boss.show > 0 {
                    skills.insert(i64::from(trial.boss.show));
                }
                if let Some(charge) = &trial.charge {
                    if charge.skill > 0 {
                        skills.insert(charge.skill);
                    }
                }
                add_outcome_skills(&mut skills, &trial.fail);
                if let Some(success) = &trial.success {
                    add_outcome_skills(&mut skills, success);
                }
                if let Some(collide) = &trial.collide {
                    add_outcome_skills(&mut skills, collide);
                }
                for object in &trial.objects {
                    if let Some(shuffle) = &object.shuffle {
                        if shuffle.skill > 0 {
                            skills.insert(shuffle.skill);
                        }
                    }
                    if object.show > 0 {
                        skills.insert(object.show);
                    }
                }
                if let Some(replay) = &trial.replay {
                    if replay.show > 0 {
                        skills.insert(replay.show);
                    }
                    for step in &replay.pool {
                        if step.skill > 0 {
                            skills.insert(step.skill);
                        }
                    }
                }
            }
            for trial in &script.trials {
                for cast in &trial.boss.casts {
                    skills.remove(&cast.skill);
                }
                for breaker in &trial.boss.breakers {
                    skills.remove(breaker);
                }
            }
        }
        skills
    }
}

fn add_outcome_skills(skills: &mut HashSet<i64>, outcome: &TrialOutcome) {
    if outcome.skill > 0 {
        skills.insert(i64::from(outcome.skill));
    }
    if outcome.stagger > 0 {
        skills.insert(i64::from(outcome.stagger));
    }
}

fn valid_trial(trial: &RaidTrial) -> bool {
    let positive_radius = trial.radius.is_finite() && trial.radius > 0.0;
    let shape_valid = match trial.rule.as_str() {
        "stand" | "spread" | "occupy" | "collect" | "compose" | "carry" | "lure" => {
            positive_radius && trial.width == 0.0 && trial.depth == 0.0
        }
        "avoid" => {
            trial.radius >= 0.0
                && trial.width == 0.0
                && trial.depth == 0.0
                && (trial.radius > 0.0 || trial.link.is_some())
        }
        "guard" | "kill" => positive_radius && trial.width == 0.0 && trial.depth == 0.0,
        "shelter" => {
            trial.radius == 0.0
                && trial.width.is_finite()
                && trial.width > 0.0
                && trial.depth.is_finite()
                && trial.depth > 0.0
                && !trial.objects.is_empty()
        }
        "charge" => {
            trial.width.is_finite()
                && trial.width > 0.0
                && trial.charge.as_ref().is_some_and(|charge| {
                    charge.skill > 0
                        && charge.at_ms > 0
                        && charge.aim_ms <= charge.at_ms
                        && charge
                            .at_ms
                            .saturating_add(trial.marks.as_ref().map_or(0, |marks| {
                                marks.count.saturating_sub(1) as u64 * charge.gap_ms
                            }))
                            < trial.window_ms
                })
                && trial.marks.as_ref().is_some_and(|marks| marks.count > 0)
        }
        _ => false,
    };
    !trial.name.is_empty()
        && (trial.start.first_ms > 0 || !trial.start.hp.is_empty())
        && !(trial.start.every_ms > 0 && trial.start.every_ms < 10_000)
        && trial.window_ms > 0
        && matches!(trial.tip_param.as_str(), "" | "countdown" | "marked")
        && shape_valid
        && (!trial.boss.hold || trial.boss.show > 0)
        && trial.tips.iter().all(|tip| *tip > 0)
        && trial.tip_by_count.keys().all(|count| *count > 0)
        && trial.tip_by_count.values().all(|tip| *tip > 0)
        && trial.objects.iter().all(valid_object)
        && valid_outcome(&trial.fail)
        && valid_outcome_option(trial.collide.as_ref())
        && (trial.rule != "spread" || trial.marks.is_some())
        && (trial.rule == "spread"
            || trial.rule == "charge"
            || trial.rule == "guard"
            || trial.marks.is_none()
            || trial.rule == "kill"
            || trial.rule == "avoid")
        && (trial.rule != "compose"
            || trial
                .replay
                .as_ref()
                .is_some_and(|replay| !replay.pool.is_empty()))
        && trial.pull.as_ref().is_none_or(|pull| {
            pull.at_ms < trial.window_ms && pull.stop_metres > 0.0 && pull.effect > 0
        })
        && trial.link.as_ref().is_none_or(|link| {
            trial.marks.as_ref().is_some_and(|marks| marks.count >= 2)
                && link.metres > 0.0
                && link.line > 0
                && link.effect > 0
                && link.gap > 0.0
                && link.gap * 2.0 < link.metres
                && link.again_ms <= 60_000
                && link.stretched_ms <= 60_000
        })
        && trial.success.as_ref().is_none_or(valid_outcome)
}

fn valid_outcome_option(outcome: Option<&TrialOutcome>) -> bool {
    outcome.is_none_or(valid_outcome)
}

fn valid_outcome(outcome: &TrialOutcome) -> bool {
    matches!(
        outcome.who.as_str(),
        "failing" | "all" | "marked" | "passing" | "inside"
    ) && outcome.hp_percent <= 100
        && (outcome.hp_percent == 0 || outcome.skill > 0)
        && outcome.cap_percent <= 100
        && (outcome.buff == 0 || outcome.buff_ms > 0)
        && outcome.say >= 0
        && (outcome.stagger == 0 || outcome.stagger_ms > 0)
}

fn valid_object(object: &TrialObjectSpec) -> bool {
    if object.npc.is_empty()
        || object.npc.iter().any(|npc| *npc < 0)
        || (object.npc.contains(&0)
            && (object.npc.len() != 1
                || object.monster
                || object.burst.is_none()
                || object.sweep
                || object.lane.is_some()
                || object.tether > 0
                || object.chase.is_some()
                || object.shuffle.is_some()
                || object.fuse.is_some()
                || object.spin.is_some()
                || object.linked))
    {
        return false;
    }
    if (object.sweep || object.collide) && object.lane.is_none() {
        return false;
    }
    if object.lane.is_some_and(|(length, width)| {
        !length.is_finite() || !width.is_finite() || length <= 0.0 || width <= 0.0
    }) {
        return false;
    }
    if object.approach_ms > 0 && (!object.monster || object.still) {
        return false;
    }
    if object
        .chase
        .as_ref()
        .is_some_and(|chase| chase.every_ms == 0 || chase.speed <= 0.0 || chase.wander < 0.0)
    {
        return false;
    }
    if object.shuffle.as_ref().is_some_and(|shuffle| {
        !object.monster
            || shuffle.swaps == 0
            || shuffle.every_ms == 0
            || shuffle.move_ms == 0
            || shuffle.effect <= 0
    }) {
        return false;
    }
    if object
        .fuse
        .as_ref()
        .is_some_and(|fuse| fuse.count == 0 || fuse.at_ms == 0 || fuse.buff <= 0)
    {
        return false;
    }
    if object.spin.as_ref().is_some_and(|spin| {
        object.monster
            || spin.warn_ms == 0
            || spin.beams == 0
            || spin.degrees <= 0.0
            || spin.length <= 0.0
            || spin.width <= 0.0
    }) {
        return false;
    }
    if object.burst.as_ref().is_some_and(|burst| {
        object.monster
            || object.sweep
            || burst.lanes == 0
            || burst.length <= 0.0
            || burst.width <= 0.0
            || burst.at_ms == 0
            || burst.ms == 0
            || burst.warn_ms > burst.at_ms
            || burst.gap_ms == 0
    }) {
        return false;
    }
    if object.waves.as_ref().is_some_and(|waves| {
        !object.sweep
            || object.monster
            || object.npc.len() != 1
            || waves.count == 0
            || waves.cross_ms == 0
    }) {
        return false;
    }
    if object
        .knock
        .as_ref()
        .is_some_and(|knock| !object.sweep || knock.metres <= 0.0 || knock.effect <= 0)
    {
        return false;
    }
    let mut points = HashSet::new();
    object
        .at
        .points
        .iter()
        .all(|point| *point > 0 && points.insert(*point))
        && object.at.regions.iter().all(|region| *region > 0)
        && (object.at.per_player == 0 || (object.at.min > 0 && object.at.max >= object.at.min))
        && (object.at.inward.is_finite() && (0.0..=1.0).contains(&object.at.inward))
}

#[derive(Debug, Clone)]
struct TrialRun {
    trial: RaidTrial,
    scene: i64,
    instance_id: i64,
    ends_at_ms: u64,
    actors: scripted::SceneActors,
    show_session_id: i64,
    marked_role_ids: HashSet<i64>,
    marked_buffs: Vec<(u64, i64)>,
    objects: Vec<TrialObjectRun>,
    collected_buffs: Vec<(u64, i64)>,
    assigned_buffs: Vec<(u64, i64)>,
    carry_buffs: Vec<(u64, i64)>,
    color_by_role: HashMap<i64, usize>,
    swept_role_ids: HashSet<i64>,
    collided: bool,
    recorded: Vec<usize>,
    next_tick_ms: u64,
    events: Vec<RaidTrialEvent>,
    knock_again_ms: HashMap<i64, u64>,
    cast_indices: BTreeMap<usize, u64>,
    warn_next_ms: u64,
    pull_fired: bool,
    charge_aims: HashMap<i64, [f32; 3]>,
    charge_fired: HashSet<i64>,
    approach_arrivals: u32,
    tether_lines: Option<Vec<i64>>,
    links: Vec<TrialPair>,
    waves: BTreeMap<usize, u32>,
}

#[derive(Debug, Clone)]
struct TrialPair {
    a: i64,
    b: i64,
    again_ms: u64,
    red_until_ms: u64,
}

#[derive(Debug, Clone)]
struct TrialReplayRun {
    replay: TrialReplay,
    steps: Vec<usize>,
    next_at_ms: Vec<u64>,
    next_index: usize,
    hit_steps: Vec<(u64, usize, [f32; 3], f32)>,
    show_session_id: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RaidTrialEventKind {
    Pull,
}

#[derive(Debug, Clone)]
struct RaidTrialEvent {
    at_ms: u64,
    kind: RaidTrialEventKind,
    target_id: u64,
    pos: [f32; 3],
}

#[derive(Debug, Clone)]
struct TrialObjectRun {
    spec_index: usize,
    spec: TrialObjectSpec,
    point: i64,
    actor_uid: u64,
    npc: i32,
    pos: [f32; 3],
    face: f32,
    color: Option<usize>,
    chosen: bool,
    gone: bool,
    pickup: bool,
    monster_uid: Option<i64>,
    replay_step: Option<usize>,
    sweep_start_ms: u64,
    sweep_end_ms: u64,
    travelled: f32,
    seen: HashMap<i64, [f32; 2]>,
    judged_travelled: f32,
    next_hunt_ms: u64,
    hunt_target: Option<i64>,
    hunt_end_ms: u64,
    hunt_from: [f32; 3],
    hunt_to: [f32; 3],
    next_shuffle_ms: u64,
    shuffle_from: Option<[f32; 3]>,
    shuffle_to: Option<[f32; 3]>,
    shuffle_end_ms: u64,
    shuffles_done: u32,
    spin_direction: f32,
    burst_warned: bool,
    fuse_marked: bool,
    fuse_early: bool,
    spin_started: bool,
    fuse_early_due_ms: Option<u64>,
    mark_expire_ms: Option<u64>,
}

impl TrialObjectRun {
    fn area(&self, trial: &RaidTrial, pos: [f32; 3]) -> bool {
        object_in_area(
            self.pos,
            self.face,
            self.travelled,
            self.spec().lane,
            self.spec().sweep,
            trial.radius,
            pos,
        )
    }

    fn spec(&self) -> &TrialObjectSpec {
        &self.spec
    }
}

#[derive(Debug, Clone)]
pub(crate) struct RaidTrialRuntime {
    script: RaidScript,
    boss_uid: i64,
    scene: i64,
    engaged_at_ms: u64,
    next_due_ms: Vec<u64>,
    quiet_until_ms: u64,
    next_tick_ms: u64,
    active: Option<TrialRun>,
    hp_fired: HashSet<(usize, u32)>,
    replay_offset: usize,
    replay: Option<TrialReplayRun>,
}

impl RaidTrialRuntime {
    fn new(script: RaidScript, boss_uid: i64, scene: i64) -> Self {
        let next_due_ms = vec![u64::MAX; script.trials.len()];
        Self {
            script,
            boss_uid,
            scene,
            engaged_at_ms: 0,
            next_due_ms,
            quiet_until_ms: 0,
            next_tick_ms: 0,
            active: None,
            hp_fired: HashSet::new(),
            replay_offset: 0,
            replay: None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct TrialParticipant {
    session_id: u64,
    role_id: i64,
    pos: [f32; 3],
    face: f32,
}

fn trial_circle_positions(run: &TrialRun) -> Vec<[f32; 3]> {
    let circles = run
        .actors
        .active()
        .iter()
        .filter_map(|actor| {
            run.actors
                .placement(actor.uid)
                .map(|placement| placement.pos)
        })
        .collect::<Vec<_>>();
    circles
}

impl LoopState {
    pub(crate) fn raid_trial_damage(
        &mut self,
        instance_id: i64,
        role_id: i64,
        monster_uid: i64,
        damage: i64,
    ) -> i64 {
        let Some(run) = self
            .raid_trials
            .get(&instance_id)
            .and_then(|runtime| runtime.active.as_ref())
        else {
            return damage;
        };
        let Some(object) = run
            .objects
            .iter()
            .find(|object| object.monster_uid == Some(monster_uid) && !object.gone)
        else {
            return damage;
        };
        if object.spec.matching
            && object.color.is_some()
            && run.color_by_role.get(&role_id).copied() != object.color
        {
            return 0;
        }
        if object.spec.hits > 0 && damage > 0 {
            let players = self
                .raid_trial_participants(instance_id, run.scene)
                .len()
                .max(1) as i64;
            let max_hp = self
                .monsters
                .get(&monster_uid)
                .map_or(1, |unit| unit.template.max_hp);
            return ((max_hp + object.spec.hits as i64 * players - 1)
                / (object.spec.hits as i64 * players))
                .max(1);
        }
        damage
    }

    pub(crate) fn raid_trial_boss_hit(
        &mut self,
        instance_id: i64,
        role_id: i64,
        monster_uid: i64,
        damage: i64,
        now: u64,
    ) {
        let (solved, carry_buff) = {
            let Some(runtime) = self.raid_trials.get_mut(&instance_id) else {
                return;
            };
            let Some(run) = runtime.active.as_mut() else {
                return;
            };
            if run.trial.rule != "carry"
                || damage <= 0
                || run.trial.carry.buff == 0
                || monster_uid != runtime.boss_uid
            {
                return;
            }
            let Some(session_id) = self.role_owner.get(&role_id).copied() else {
                return;
            };
            let carried = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .is_some_and(|role| {
                    role.buffs
                        .iter()
                        .any(|buff| buff.config_id == run.trial.carry.buff && buff.expire_ms > now)
                });
            if !carried {
                return;
            }
            let carry_buff = run.trial.carry.buff;
            for object in &mut run.objects {
                object.gone = true;
            }
            (true, carry_buff)
        };
        if solved {
            let Some(session_id) = self.role_owner.get(&role_id).copied() else {
                return;
            };
            let removed = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())
                .map(|role| {
                    let guids = role
                        .buffs
                        .iter()
                        .filter(|buff| buff.config_id == carry_buff && buff.expire_ms > now)
                        .map(|buff| buff.guid)
                        .collect::<Vec<_>>();
                    role.buffs.retain(|buff| !guids.contains(&buff.guid));
                    guids
                })
                .unwrap_or_default();
            self.publish_buff_removed(session_id, &removed);
            self.rebuild_player_properties(session_id);
            self.publish_player_stats(session_id, false);
            if let Some(mut runtime) = self.raid_trials.remove(&instance_id) {
                self.end_raid_trial(&mut runtime, true, now);
                self.raid_trials.insert(instance_id, runtime);
            }
        }
    }

    pub(crate) fn raid_trial_unit(&self, instance_id: i64, monster_uid: i64) -> bool {
        self.raid_trials
            .get(&instance_id)
            .and_then(|runtime| runtime.active.as_ref())
            .is_some_and(|run| {
                run.objects
                    .iter()
                    .any(|object| object.monster_uid == Some(monster_uid))
            })
    }

    pub(crate) fn raid_trial_object_killed(&mut self, instance_id: i64, monster_uid: i64) {
        let solved = {
            let Some(run) = self
                .raid_trials
                .get_mut(&instance_id)
                .and_then(|runtime| runtime.active.as_mut())
            else {
                return;
            };
            let Some(object) = run
                .objects
                .iter_mut()
                .find(|object| object.monster_uid == Some(monster_uid) && !object.gone)
            else {
                return;
            };
            object.gone = true;
            run.trial.rule == "kill"
                && run
                    .objects
                    .iter()
                    .filter(|object| !object.pickup)
                    .all(|object| object.gone)
        };
        if solved {
            if let Some(mut runtime) = self.raid_trials.remove(&instance_id) {
                self.end_raid_trial(&mut runtime, true, crate::now_ms());
                self.raid_trials.insert(instance_id, runtime);
            }
        }
    }

    pub(crate) fn raid_trial_breaker_area(&mut self, boss_uid: i64, hit: &super::PendingBossHit) {
        let Some(instance_id) = self.raid_trials.iter().find_map(|(instance_id, runtime)| {
            let run = runtime.active.as_ref()?;
            (runtime.boss_uid == boss_uid
                && run.trial.boss.breakers.contains(&i64::from(hit.skill)))
            .then_some(*instance_id)
        }) else {
            return;
        };
        let caught = self
            .raid_trials
            .get(&instance_id)
            .and_then(|runtime| runtime.active.as_ref())
            .map(|run| {
                run.objects
                    .iter()
                    .filter(|object| !object.gone && in_boss_hit_area(hit, object.pos))
                    .map(|object| (object.actor_uid, object.monster_uid))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for (actor_uid, monster_uid) in caught {
            if let Some(mut runtime) = self.raid_trials.remove(&instance_id) {
                if let Some(active) = runtime.active.as_mut() {
                    self.remove_raid_trial_object(active, actor_uid, crate::now_ms());
                }
                self.raid_trials.insert(instance_id, runtime);
            }
            if let Some(monster_uid) = monster_uid {
                self.kill_monster(monster_uid, crate::now_ms());
            }
        }
        let solved = self
            .raid_trials
            .get(&instance_id)
            .and_then(|runtime| runtime.active.as_ref())
            .is_some_and(|run| {
                run.trial.rule == "kill"
                    && if run.objects.iter().any(|object| object.chosen) {
                        run.objects
                            .iter()
                            .filter(|object| object.chosen)
                            .all(|object| object.gone)
                    } else {
                        run.objects
                            .iter()
                            .filter(|object| !object.pickup)
                            .all(|object| object.gone)
                    }
            });
        if solved {
            if let Some(mut runtime) = self.raid_trials.remove(&instance_id) {
                self.end_raid_trial(&mut runtime, true, crate::now_ms());
                self.raid_trials.insert(instance_id, runtime);
            }
        }
    }
}

fn in_boss_hit_area(hit: &super::PendingBossHit, pos: [f32; 3]) -> bool {
    let distance = distance_xz(hit.center, pos);
    let Some((forward, side)) =
        facing_offset(pos[0] - hit.center[0], pos[2] - hit.center[2], hit.face)
    else {
        return false;
    };
    match hit.area {
        ro3_data::boss_skills::BossSkillArea::Target => distance <= hit.radius + 0.1,
        ro3_data::boss_skills::BossSkillArea::AroundSelf
        | ro3_data::boss_skills::BossSkillArea::AroundTarget => distance <= hit.radius + 0.1,
        ro3_data::boss_skills::BossSkillArea::Fan => {
            distance <= hit.radius + 0.1
                && (distance < 0.5
                    || f64::from(side.abs()).atan2(f64::from(forward))
                        <= hit.angle.to_radians() / 2.0)
        }
        ro3_data::boss_skills::BossSkillArea::Rect => {
            forward >= -0.5 && forward <= hit.radius + 0.1 && side.abs() <= hit.width / 2.0 + 0.1
        }
    }
}

impl LoopState {
    pub(crate) fn raid_trial_interaction(
        &mut self,
        session_id: u64,
        req: &NpcInteractionReq,
    ) -> Option<NpcInteractionRsp> {
        let role = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())?
            .clone();
        let instance_id = role.instance_id;
        let active = self.raid_trials.get(&instance_id)?.active.as_ref()?;
        let object = active
            .objects
            .iter()
            .find(|object| object.actor_uid as i64 == req.npc_uid)?;
        let usable = object.pickup || object.spec.linked;
        let mut response = NpcInteractionRsp {
            result: crate::npc::ERROR_NPC_PARAMETER,
            req: Some(*req),
        };
        if !usable || object.gone || object.npc == 0 {
            return Some(response);
        }
        if role.dead {
            response.result = crate::ERROR_USE_WHILE_DEAD;
            return Some(response);
        }
        if role.scene_loading {
            response.result = crate::npc::ERROR_SWITCHING_SCENES;
            return Some(response);
        }
        if distance_xz(role.pos, object.pos) > crate::npc::INTERACT_REACH {
            response.result = crate::npc::ERROR_NPC_TOO_FAR;
            return Some(response);
        }
        let actors = active.actors.clone();
        response = actors
            .handle_interaction(req, self.world_data.data(), crate::now_ms())?
            .response;
        if response.result != 0 {
            return Some(response);
        }
        let now = crate::now_ms();
        let boss_uid = self.raid_trials.get(&instance_id)?.boss_uid;
        if object.spec.use_kind == "color" {
            let Some(color) = object.color else {
                response.result = crate::npc::ERROR_NPC_PARAMETER;
                return Some(response);
            };
            let Some(buff) = active.trial.colors.get(color).copied() else {
                response.result = crate::npc::ERROR_NPC_PARAMETER;
                return Some(response);
            };
            let (ends_at_ms, colors) = {
                let runtime = self.raid_trials.get(&instance_id)?;
                let run = runtime.active.as_ref()?;
                (run.ends_at_ms, run.trial.colors.clone())
            };
            let removed = {
                let role = self.sessions.get_mut(&session_id)?.role.as_mut()?;
                role.buffs
                    .iter()
                    .filter(|old| colors.contains(&old.config_id))
                    .map(|old| old.guid)
                    .collect::<Vec<_>>()
            };
            if !removed.is_empty() {
                let role = self.sessions.get_mut(&session_id)?.role.as_mut()?;
                role.buffs.retain(|old| !removed.contains(&old.guid));
                self.publish_buff_removed(session_id, &removed);
            }
            if let Some(guid) = self.add_raid_trial_buff(
                session_id,
                buff,
                u32::try_from(ends_at_ms.saturating_sub(now).saturating_add(2_000))
                    .unwrap_or(u32::MAX),
                boss_uid,
                now,
            ) {
                let Some(run) = self.raid_trials.get_mut(&instance_id)?.active.as_mut() else {
                    return Some(response);
                };
                run.assigned_buffs.push((session_id, guid));
            }
            if let Some(run) = self.raid_trials.get_mut(&instance_id)?.active.as_mut() {
                run.color_by_role.insert(role.row.id, color);
            }
            self.rebuild_player_properties(session_id);
            self.publish_player_stats(session_id, false);
        } else if object.spec.use_kind == "warp" || object.spec.linked {
            let target = {
                let run = self.raid_trials.get(&instance_id)?.active.as_ref()?;
                let mut kind = run
                    .objects
                    .iter()
                    .filter(|other| other.spec_index == object.spec_index && !other.gone)
                    .collect::<Vec<_>>();
                let position = kind
                    .iter()
                    .position(|other| other.actor_uid == object.actor_uid)
                    .unwrap_or(0);
                kind.remove((position + 1) % kind.len()).pos
            };
            let (scene, role_id, pos) = {
                let role = self.sessions.get_mut(&session_id)?.role.as_mut()?;
                role.pos = [target[0] + 1.0, target[1], target[2]];
                (role.scene, role.row.id, role.pos)
            };
            self.broadcast_entity_at_instance(
                scene,
                instance_id,
                aoi::Entity::Role(role_id),
                pos,
                0,
                msg_id::MOVEMENT_CHANGE,
                &MovementChangeNtf {
                    uid: role_id,
                    movement_info: Some(MovementInfo {
                        pos: Some(Vec3 {
                            x: pos[0],
                            y: pos[1],
                            z: pos[2],
                        }),
                        server_time: now as i64,
                        move_type: MovementType::MoveTypeNone as i32,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            );
        }
        Some(response)
    }

    pub(crate) fn start_raid_trials_for_boss(
        &mut self,
        instance_id: i64,
        scene: i64,
        boss_uid: i64,
        npc: i32,
    ) {
        if self.completed_instances.contains(&instance_id)
            || self.raid_trials.contains_key(&instance_id)
        {
            return;
        }
        let Some(script) = RaidTrialCatalog::load().for_boss(npc).cloned() else {
            return;
        };
        self.raid_trials
            .insert(instance_id, RaidTrialRuntime::new(script, boss_uid, scene));
    }

    pub(crate) fn raid_trial_candidates(
        &self,
        scene: i64,
        instance_id: i64,
    ) -> Vec<aoi::Candidate> {
        self.raid_trials
            .get(&instance_id)
            .filter(|runtime| runtime.scene == scene)
            .and_then(|runtime| runtime.active.as_ref())
            .map(|run| self.scripted_actor_candidates(scene, &run.actors))
            .unwrap_or_default()
    }

    pub(crate) fn raid_trial_entity(
        &self,
        scene: i64,
        instance_id: i64,
        entity: aoi::Entity,
        now: u64,
    ) -> Option<ro3_proto::romsg::EntityBase> {
        let run = self.raid_trials.get(&instance_id)?.active.as_ref()?;
        let actor = scripted::actor_for_aoi_entity(&run.actors, entity)?;
        self.scripted_actor_entity(scene, &run.actors, actor, now)
    }

    fn sync_trial_actor(&mut self, run: &mut TrialRun, actor_uid: u64, pos: [f32; 3], face: f32) {
        if let Some(monster_uid) = run
            .objects
            .iter()
            .find(|object| object.actor_uid == actor_uid)
            .and_then(|object| object.monster_uid)
        {
            if let Some(monster) = self.monsters.get_mut(&monster_uid) {
                monster.pos = pos;
                monster.face = face;
            }
        }
        let wanted = run
            .actors
            .active()
            .iter()
            .map(|actor| scripted::SceneActor {
                npc: actor.npc(),
                point: actor.point(),
                buffs: run
                    .actors
                    .buffs(actor.uid)
                    .unwrap_or(&[])
                    .iter()
                    .map(|buff| buff.config_id)
                    .collect(),
                offset: actor.offset,
                companion: false,
            })
            .collect::<Vec<_>>();
        let mut placements = HashMap::new();
        for actor in run.actors.active() {
            let placement = if actor.uid == actor_uid {
                scripted::ActorPlacement { pos, face }
            } else if let Some(other) = run
                .objects
                .iter()
                .find(|other| other.actor_uid == actor.uid)
            {
                scripted::ActorPlacement {
                    pos: other.pos,
                    face: other.face,
                }
            } else if let Some(placement) = run.actors.placement(actor.uid) {
                placement
            } else {
                continue;
            };
            placements.insert(actor.id, placement);
        }
        let _ = self.sync_scripted_actors_with_placements(
            run.scene,
            run.instance_id,
            &mut run.actors,
            &wanted,
            &placements,
        );
    }

    pub(crate) fn tick_raid_trials(&mut self, now: u64) {
        let mut instance_ids = self.raid_trials.keys().copied().collect::<Vec<_>>();
        instance_ids.sort_unstable();
        let replay_bosses = self
            .raid_trials
            .values()
            .filter(|runtime| runtime.replay.is_some())
            .map(|runtime| runtime.boss_uid)
            .collect::<Vec<_>>();
        for boss_uid in replay_bosses {
            self.advance_raid_trial_replay(boss_uid, now);
        }
        for instance_id in instance_ids {
            let Some(checked) = self.raid_trials.get(&instance_id) else {
                continue;
            };
            if now < checked.next_tick_ms {
                continue;
            }
            if self.completed_instances.contains(&instance_id) {
                self.clear_raid_trials_for_instance(instance_id, now);
                continue;
            }
            let Some(mut runtime) = self.raid_trials.remove(&instance_id) else {
                continue;
            };
            runtime.next_tick_ms = now.saturating_add(TRIAL_TICK_MS);
            let boss = self.monsters.get(&runtime.boss_uid).cloned();
            let engaged = boss.as_ref().is_some_and(|unit| {
                unit.life == super::MonsterLife::Alive
                    && unit.hp > 0
                    && unit.target.is_some_and(|target| {
                        self.role_owner.get(&target).is_some_and(|session_id| {
                            self.sessions.get(session_id).is_some_and(|session| {
                                session.role.as_ref().is_some_and(|role| {
                                    !role.dead
                                        && !role.scene_loading
                                        && role.scene == runtime.scene
                                        && role.instance_id == instance_id
                                })
                            })
                        })
                    })
            });
            if !engaged {
                if let Some(boss) = self.monsters.get_mut(&runtime.boss_uid) {
                    boss.invulnerable = false;
                }
                if let Some(run) = runtime.active.take() {
                    self.clear_raid_trial_run(&run, runtime.boss_uid, now);
                }
                runtime.replay = None;
                runtime.engaged_at_ms = 0;
                runtime.next_due_ms.fill(u64::MAX);
                runtime.hp_fired.clear();
                runtime.replay_offset = 0;
                self.raid_trials.insert(instance_id, runtime);
                continue;
            }
            if runtime.engaged_at_ms == 0 {
                runtime.engaged_at_ms = now;
                for (due, trial) in runtime.next_due_ms.iter_mut().zip(&runtime.script.trials) {
                    *due = if trial.start.first_ms > 0 {
                        now.saturating_add(trial.start.first_ms)
                    } else {
                        u64::MAX
                    };
                }
            }
            if let Some(run) = runtime.active.as_mut() {
                if now >= run.next_tick_ms {
                    run.next_tick_ms = now.saturating_add(TRIAL_TICK_MS);
                    self.advance_raid_trial(run, runtime.boss_uid, now);
                }
                if now >= run.ends_at_ms {
                    self.end_raid_trial(&mut runtime, true, now);
                }
            } else if runtime.active.is_none() && now >= runtime.quiet_until_ms {
                let boss = self.monsters.get(&runtime.boss_uid).cloned();
                let protected_phase = boss.as_ref().is_some_and(|boss| {
                    runtime
                        .script
                        .trials
                        .iter()
                        .enumerate()
                        .any(|(index, trial)| {
                            trial.boss.invulnerable
                                && trial.start.hp.iter().any(|hp| {
                                    !runtime.hp_fired.contains(&(index, *hp))
                                        && boss.hp.saturating_mul(100)
                                            <= i64::from(*hp).saturating_mul(boss.template.max_hp)
                                })
                        })
                });
                let due = runtime
                    .next_due_ms
                    .iter()
                    .enumerate()
                    .filter(|(index, due)| {
                        let timed = now >= **due;
                        let threshold = runtime.script.trials[*index]
                            .start
                            .hp
                            .iter()
                            .copied()
                            .filter(|hp| {
                                boss.as_ref().is_some_and(|boss| {
                                    boss.hp.saturating_mul(100)
                                        <= i64::from(*hp).saturating_mul(boss.template.max_hp)
                                }) && !runtime.hp_fired.contains(&(*index, *hp))
                            })
                            .max();
                        (timed
                            || (threshold.is_some()
                                && runtime.script.trials[*index].boss.invulnerable))
                            && !protected_phase
                    })
                    .min_by_key(|(index, due)| (**due, *index))
                    .map(|(index, _)| index);
                if let Some(index) = due {
                    if runtime.script.trials[index].boss.invulnerable {
                        if let Some(boss) = self.monsters.get_mut(&runtime.boss_uid) {
                            boss.invulnerable = true;
                        }
                    }
                    self.start_raid_trial(&mut runtime, index, now);
                }
            }
            self.raid_trials.insert(instance_id, runtime);
        }
    }

    fn raid_trial_members(&self, instance_id: i64) -> Vec<u64> {
        let mut members = self
            .sessions
            .iter()
            .filter_map(|(session_id, session)| {
                let role = session.role.as_ref()?;
                (self.live_transports.contains(session_id)
                    && !session.self_pending
                    && role.instance_id == instance_id)
                    .then_some((role.row.id, *session_id))
            })
            .collect::<Vec<_>>();
        members.sort_by_key(|(role_id, _)| *role_id);
        members
            .into_iter()
            .map(|(_, session_id)| session_id)
            .collect()
    }

    fn raid_trial_participants(&self, instance_id: i64, scene: i64) -> Vec<TrialParticipant> {
        let mut participants = self
            .sessions
            .iter()
            .filter_map(|(session_id, session)| {
                if !self.live_transports.contains(session_id) || session.self_pending {
                    return None;
                }
                let role = session.role.as_ref()?;
                (!role.dead
                    && !role.scene_loading
                    && role.scene == scene
                    && role.instance_id == instance_id)
                    .then_some(TrialParticipant {
                        session_id: *session_id,
                        role_id: role.row.id,
                        pos: role.pos,
                        face: role.face,
                    })
            })
            .collect::<Vec<_>>();
        participants.sort_by_key(|participant| participant.role_id);
        participants
    }

    fn validate_raid_trial(&self, scene: i64, trial: &RaidTrial) -> bool {
        let data = self.world_data.data();
        let map = self.world_data.map(scene);
        trial
            .tips
            .iter()
            .chain([&trial.fail.say])
            .chain(trial.success.as_ref().map(|outcome| &outcome.say))
            .all(|chat| *chat == 0 || data.row("ChatConfig", i64::from(*chat)).is_some())
            && (trial.boss.show == 0
                || data
                    .row("SkillConfig", i64::from(trial.boss.show))
                    .is_some())
            && (trial.fail.skill == 0
                || data
                    .row("SkillConfig", i64::from(trial.fail.skill))
                    .is_some())
            && (trial.success.as_ref().is_none_or(|success| {
                success.skill == 0 || data.row("SkillConfig", i64::from(success.skill)).is_some()
            }))
            && (trial
                .success
                .as_ref()
                .is_none_or(|success| success.buff == 0 || valid_buff(data, success.buff)))
            && (trial.fail.buff == 0 || valid_buff(data, trial.fail.buff))
            && trial
                .marks
                .as_ref()
                .is_none_or(|marks| marks.buff == 0 || valid_buff(data, marks.buff))
            && trial.objects.iter().all(|object| {
                object.npc.iter().all(|npc| {
                    *npc == 0
                        || data.row("NPCConfig", i64::from(*npc)).is_some_and(|row| {
                            if object.monster {
                                matches!(ro3_data::int(row, "_iNPCType"), 1 | 7)
                            } else {
                                true
                            }
                        })
                }) && object
                    .at
                    .points
                    .iter()
                    .all(|point| map.points.contains_key(point))
                    && object
                        .at
                        .regions
                        .iter()
                        .all(|region| map.regions.contains_key(region))
            })
    }

    fn start_raid_trial(&mut self, runtime: &mut RaidTrialRuntime, index: usize, now: u64) {
        let Some(trial) = runtime.script.trials.get(index).cloned() else {
            return;
        };
        let participants = self.raid_trial_participants(
            self.monsters
                .get(&runtime.boss_uid)
                .map_or(0, |unit| unit.instance_id),
            runtime.scene,
        );
        if participants.is_empty() || !self.validate_raid_trial(runtime.scene, &trial) {
            if !participants.is_empty() {
                runtime.next_due_ms[index] = u64::MAX;
            }
            return;
        }
        let Some(boss) = self.monsters.get(&runtime.boss_uid) else {
            return;
        };
        let instance_id = boss.instance_id;
        let boss_uid = boss.uid;
        if trial.link.is_some()
            && trial.marks.as_ref().is_some_and(|marks| marks.count >= 4)
            && participants.len() < 4
        {
            runtime.next_due_ms[index] = if trial.start.every_ms > 0 {
                now.saturating_add(trial.start.every_ms)
            } else {
                u64::MAX
            };
            return;
        }
        for hp in trial.start.hp.iter().copied().filter(|hp| {
            boss.hp.saturating_mul(100) <= i64::from(*hp).saturating_mul(boss.template.max_hp)
        }) {
            runtime.hp_fired.insert((index, hp));
        }
        let mut rng = StdRng::seed_from_u64(
            (boss_uid as u64).rotate_left(17) ^ now.rotate_left(31) ^ index as u64,
        );
        let mut assigned_colors = HashMap::new();
        if trial.assign && !trial.colors.is_empty() {
            let mut order = participants.clone();
            order.shuffle(&mut rng);
            let offset = rng.gen_range(0..trial.colors.len());
            for (position, participant) in order.iter().enumerate() {
                assigned_colors.insert(
                    participant.role_id,
                    (offset + position) % trial.colors.len(),
                );
            }
        }
        let mut marked = participants.clone();
        marked.shuffle(&mut rng);
        let mut mark_count = trial
            .marks
            .as_ref()
            .map_or(0, |marks| marks.count as usize)
            .min(marked.len());
        if trial.link.is_some() {
            mark_count /= 2;
        }
        marked.truncate(mark_count);
        let marked_role_ids = marked
            .iter()
            .map(|participant| participant.role_id)
            .collect::<HashSet<_>>();
        let mut wanted = Vec::new();
        let mut placements = HashMap::new();
        let mut objects = Vec::new();
        let authored_points = trial
            .objects
            .iter()
            .flat_map(|object| object.at.points.iter().copied())
            .collect::<HashSet<_>>();
        let mut anchors = self
            .world_data
            .map(runtime.scene)
            .points
            .keys()
            .copied()
            .filter(|point| *point > 0 && !authored_points.contains(point))
            .collect::<Vec<_>>();
        anchors.sort_unstable();
        let mut anchors = anchors.into_iter();
        let mut replay_offset = runtime.replay_offset;
        for (spec_index, object) in trial.objects.iter().enumerate() {
            if object.monster {
                let map = self.world_data.map(runtime.scene);
                let places = object
                    .at
                    .points
                    .iter()
                    .filter_map(|point| map.points.get(point).copied().map(|value| (*point, value)))
                    .collect::<Vec<_>>();
                let count = if object.at.count > 0 {
                    object.at.count as usize
                } else if object.at.per_player > 0 {
                    (object.at.per_player as usize * participants.len())
                        .clamp(object.at.min as usize, object.at.max as usize)
                } else {
                    places.len()
                };
                let mut places = places;
                places.shuffle(&mut rng);
                places.truncate(count.min(places.len()));
                let chosen = if object.chosen && !places.is_empty() {
                    Some(rng.gen_range(0..places.len()))
                } else {
                    None
                };
                for (position, point) in places.into_iter().enumerate() {
                    let color = if object.npc.len() <= 1 {
                        None
                    } else {
                        Some(position % object.npc.len())
                    };
                    let npc = color.map_or(object.npc[0], |color| object.npc[color]);
                    objects.push(TrialObjectRun {
                        spec_index,
                        spec: object.clone(),
                        point: point.0,
                        actor_uid: 0,
                        npc,
                        pos: [point.1.x, point.1.y, point.1.z],
                        face: point.1.face,
                        color,
                        chosen: chosen == Some(position),
                        gone: false,
                        pickup: false,
                        monster_uid: None,
                        replay_step: None,
                        sweep_start_ms: u64::MAX,
                        sweep_end_ms: u64::MAX,
                        travelled: 0.0,
                        seen: HashMap::new(),
                        judged_travelled: 0.0,
                        next_hunt_ms: u64::MAX,
                        hunt_target: None,
                        hunt_end_ms: 0,
                        hunt_from: [point.1.x, point.1.y, point.1.z],
                        hunt_to: [point.1.x, point.1.y, point.1.z],
                        next_shuffle_ms: object
                            .shuffle
                            .as_ref()
                            .map_or(u64::MAX, |shuffle| now.saturating_add(shuffle.start_ms)),
                        shuffles_done: 0,
                        shuffle_from: None,
                        shuffle_to: None,
                        shuffle_end_ms: 0,
                        spin_direction: if rng.gen_bool(0.5) { 1.0 } else { -1.0 },
                        burst_warned: false,
                        fuse_marked: false,
                        fuse_early: false,
                        spin_started: false,
                        fuse_early_due_ms: None,
                        mark_expire_ms: None,
                    });
                }
                continue;
            }
            let map = self.world_data.map(runtime.scene);
            let map_points = object
                .at
                .points
                .iter()
                .filter_map(|point| map.points.get(point).copied())
                .collect::<Vec<_>>();
            let mut dynamic = object
                .at
                .regions
                .iter()
                .filter_map(|region| map.regions.get(region))
                .map(|region| scripted::ActorPlacement {
                    pos: [region.x, region.y, region.z],
                    face: region.direction,
                })
                .collect::<Vec<_>>();
            if let Ok(group) = i32::try_from(object.at.group) {
                dynamic.extend(
                    map.scene_groups
                        .get(&group)
                        .into_iter()
                        .flatten()
                        .filter_map(|point| map.points.get(point))
                        .map(|point| scripted::ActorPlacement {
                            pos: [point.x, point.y, point.z],
                            face: point.face,
                        }),
                );
            }
            if object.at.at_boss {
                dynamic.push(scripted::ActorPlacement {
                    pos: boss.pos,
                    face: boss.face,
                });
            }
            for participant in &participants {
                if object.at.on_players
                    || (object.at.on_marked && marked_role_ids.contains(&participant.role_id))
                {
                    dynamic.push(scripted::ActorPlacement {
                        pos: participant.pos,
                        face: participant.face,
                    });
                }
            }
            if object.at.inward > 0.0 {
                for placement in &mut dynamic {
                    placement.pos[0] += (boss.pos[0] - placement.pos[0]) * object.at.inward;
                    placement.pos[2] += (boss.pos[2] - placement.pos[2]) * object.at.inward;
                }
            }
            let total = map_points.len() + dynamic.len();
            let wanted_count = if object.at.count > 0 {
                object.at.count as usize
            } else if object.at.per_player > 0 {
                (object.at.per_player as usize * participants.len())
                    .clamp(object.at.min as usize, object.at.max as usize)
            } else {
                total
            };
            let every = object.at.on_players || object.at.on_marked || object.at.at_boss;
            let mut indexed = object
                .at
                .points
                .iter()
                .copied()
                .zip(map_points)
                .map(|(point, value)| {
                    (
                        point,
                        scripted::ActorPlacement {
                            pos: [value.x, value.y, value.z],
                            face: value.face,
                        },
                    )
                })
                .chain(
                    dynamic
                        .into_iter()
                        .enumerate()
                        .map(|(index, placement)| (1_000_000 + index as i64, placement)),
                )
                .collect::<Vec<_>>();
            if !every && wanted_count < indexed.len() {
                indexed.shuffle(&mut rng);
                indexed.truncate(wanted_count.min(total));
            }
            indexed.sort_by_key(|(point, _)| *point);
            let chosen_index = if object.chosen && !indexed.is_empty() {
                Some(rng.gen_range(0..indexed.len()))
            } else {
                None
            };
            let held_colors = assigned_colors
                .values()
                .copied()
                .collect::<HashSet<_>>()
                .into_iter()
                .collect::<Vec<_>>();
            for (position, (point, placement)) in indexed.into_iter().enumerate() {
                let point = if point < 1_000_000 {
                    point
                } else if let Some(point) = anchors.next() {
                    point
                } else {
                    return;
                };
                let color = if object.npc.len() <= 1 {
                    None
                } else if !object.use_kind.is_empty() {
                    Some(position % object.npc.len())
                } else if !held_colors.is_empty() {
                    Some(held_colors[position % held_colors.len()])
                } else {
                    Some(rng.gen_range(0..object.npc.len()))
                };
                let npc = color.map_or(object.npc[0], |color| object.npc[color]);
                let replay_step = if trial.rule == "compose" {
                    trial
                        .replay
                        .as_ref()
                        .map(|replay| (replay_offset + position) % replay.pool.len())
                } else {
                    None
                };
                let (sweep_start_ms, sweep_end_ms) = if let Some(waves) = &object.waves {
                    (now, now.saturating_add(waves.cross_ms.max(1)))
                } else if object.sweep {
                    (now, now.saturating_add(trial.window_ms))
                } else {
                    (u64::MAX, u64::MAX)
                };
                let actor_id = scripted::ActorId { npc, point };
                let mut actor_buffs = object.buffs.clone();
                if chosen_index == Some(position) && object.chosen_gfx > 0 {
                    actor_buffs.push(object.chosen_gfx);
                }
                if chosen_index == Some(position) && object.mark_buff > 0 {
                    actor_buffs.push(object.mark_buff);
                }
                let mark_expire_ms = chosen_index == Some(position) && object.mark_ms > 0;
                if npc > 0 {
                    wanted.push(scripted::SceneActor {
                        npc,
                        point,
                        buffs: actor_buffs,
                        offset: [0.0, 0.0],
                        companion: false,
                    });
                    placements.insert(actor_id, placement);
                }
                objects.push(TrialObjectRun {
                    spec_index,
                    spec: object.clone(),
                    point,
                    actor_uid: if npc == 0 {
                        (1_u64 << 63) | spec_index as u64
                    } else {
                        0
                    },
                    npc,
                    pos: placement.pos,
                    face: placement.face,
                    color,
                    chosen: chosen_index == Some(position),
                    gone: false,
                    pickup: !object.use_kind.is_empty(),
                    monster_uid: None,
                    replay_step,
                    sweep_start_ms,
                    sweep_end_ms,
                    travelled: 0.0,
                    seen: HashMap::new(),
                    judged_travelled: 0.0,
                    next_hunt_ms: now.saturating_add(500),
                    hunt_target: None,
                    hunt_end_ms: 0,
                    hunt_from: placement.pos,
                    hunt_to: placement.pos,
                    next_shuffle_ms: object
                        .shuffle
                        .as_ref()
                        .map_or(u64::MAX, |shuffle| now.saturating_add(shuffle.start_ms)),
                    shuffles_done: 0,
                    shuffle_from: None,
                    shuffle_to: None,
                    shuffle_end_ms: 0,
                    spin_direction: if rng.gen_bool(0.5) { 1.0 } else { -1.0 },
                    burst_warned: false,
                    fuse_marked: false,
                    fuse_early: false,
                    spin_started: false,
                    fuse_early_due_ms: None,
                    mark_expire_ms: mark_expire_ms.then(|| {
                        now.saturating_add(if mark_expire_ms {
                            u64::from(object.mark_ms)
                        } else {
                            trial.window_ms
                        })
                    }),
                });
            }
            if trial.rule == "compose" {
                if let Some(pool_len) = trial
                    .replay
                    .as_ref()
                    .map(|replay| replay.pool.len())
                    .filter(|&len| len > 0)
                {
                    replay_offset = (replay_offset
                        + objects
                            .iter()
                            .filter(|object| object.spec_index == spec_index)
                            .count())
                        % pool_len;
                }
            }
        }
        runtime.replay_offset = replay_offset;
        wanted.sort_by_key(|actor| actor.point);
        let mut actors = scripted::SceneActors::new();
        if self
            .sync_scripted_actors_with_placements(
                runtime.scene,
                instance_id,
                &mut actors,
                &wanted,
                &placements,
            )
            .is_none()
        {
            runtime.next_due_ms[index] = u64::MAX;
            return;
        }
        let ends_at_ms = now.saturating_add(trial.window_ms);
        runtime.next_due_ms[index] = if trial.start.every_ms > 0 {
            ends_at_ms.saturating_add(trial.start.every_ms)
        } else {
            u64::MAX
        };
        let mut run = TrialRun {
            trial: trial.clone(),
            scene: runtime.scene,
            instance_id,
            ends_at_ms,
            actors,
            show_session_id: 0,
            marked_role_ids: marked_role_ids.clone(),
            marked_buffs: Vec::new(),
            objects,
            collected_buffs: Vec::new(),
            assigned_buffs: Vec::new(),
            carry_buffs: Vec::new(),
            color_by_role: assigned_colors,
            swept_role_ids: HashSet::new(),
            collided: false,
            recorded: Vec::new(),
            next_tick_ms: now.saturating_add(TRIAL_TICK_MS),
            events: Vec::new(),
            knock_again_ms: HashMap::new(),
            cast_indices: BTreeMap::new(),
            warn_next_ms: now.saturating_add(trial.warn_every_ms.max(1)),
            pull_fired: false,
            charge_aims: HashMap::new(),
            charge_fired: HashSet::new(),
            approach_arrivals: 0,
            tether_lines: None,
            links: Vec::new(),
            waves: BTreeMap::new(),
        };
        run.links = marked
            .chunks(2)
            .filter(|pair| pair.len() == 2)
            .map(|pair| TrialPair {
                a: pair[0].role_id,
                b: pair[1].role_id,
                again_ms: now,
                red_until_ms: 0,
            })
            .collect();
        for object in &mut run.objects {
            if let Some(actor) = run
                .actors
                .active()
                .iter()
                .find(|actor| actor.id.npc == object.npc && actor.id.point == object.point)
            {
                object.actor_uid = actor.uid;
            }
        }
        for index in 0..run.objects.len() {
            if !run.objects[index].spec.monster {
                continue;
            }
            let object = &run.objects[index];
            let Some(template) = self.monster_template(object.npc) else {
                continue;
            };
            let monster = self.spawn_monster(
                run.scene,
                run.instance_id,
                template,
                ro3_data::SpawnPoint {
                    id: object.spec.at.points.first().copied().unwrap_or(0) as i32,
                    x: object.pos[0],
                    y: object.pos[1],
                    z: object.pos[2],
                    face: object.face,
                    config_id: object.npc,
                },
                -1,
                0,
            );
            run.objects[index].monster_uid = Some(monster.uid);
        }
        for (role_id, color) in &run.color_by_role {
            if let Some(buff) = run.trial.colors.get(*color) {
                if let Some(session_id) = participants
                    .iter()
                    .find(|participant| participant.role_id == *role_id)
                    .map(|participant| participant.session_id)
                {
                    if let Some(guid) = self.add_raid_trial_buff(
                        session_id,
                        *buff,
                        u32::try_from(run.trial.window_ms.saturating_add(2_000))
                            .unwrap_or(u32::MAX),
                        boss_uid,
                        now,
                    ) {
                        run.assigned_buffs.push((session_id, guid));
                    }
                }
            }
        }
        if let Some(marks) = &run.trial.marks {
            let mark_ms =
                u32::try_from(run.trial.window_ms.saturating_add(1_000)).unwrap_or(u32::MAX);
            for participant in &participants {
                if !run.marked_role_ids.contains(&participant.role_id) {
                    continue;
                }
                if marks.buff > 0 {
                    if let Some(guid) = self.add_raid_trial_buff(
                        participant.session_id,
                        marks.buff,
                        mark_ms,
                        boss_uid,
                        now,
                    ) {
                        run.marked_buffs.push((participant.session_id, guid));
                    }
                }
            }
        }
        let trial = run.trial.clone();
        let count = run.objects.iter().filter(|object| !object.pickup).count() as u32;
        runtime.active = Some(run);
        let tips = trial
            .tip_by_count
            .get(&count)
            .copied()
            .into_iter()
            .chain(trial.tips.iter().copied())
            .collect::<Vec<_>>();
        for tip in tips {
            self.send_raid_trial_tip(instance_id, tip, &trial);
        }
        if trial.boss.hold {
            if let Some(unit) = self.monsters.get_mut(&boss_uid) {
                unit.busy_until_ms = unit.busy_until_ms.max(ends_at_ms);
                unit.next_swing_ms = unit.next_swing_ms.max(ends_at_ms);
            }
        }
        if trial.boss.show > 0 {
            if let Some(active) = runtime.active.as_mut() {
                self.play_raid_trial_show(active, boss_uid, now);
            }
        }
        if let Some(charge) = trial.charge.as_ref() {
            let charge = charge.clone();
            let targets = participants
                .iter()
                .filter(|participant| marked_role_ids.contains(&participant.role_id))
                .copied()
                .collect::<Vec<_>>();
            for target in targets {
                let Some(boss) = self.monsters.get(&boss_uid).cloned() else {
                    continue;
                };
                self.raid_trial_warning(
                    boss_uid,
                    target,
                    charge.warn_effect,
                    charge.skill as i32,
                    0.0,
                    Some(&boss),
                );
            }
        }
        if let Some(active) = runtime.active.as_mut() {
            self.advance_raid_trial_fuses(active, &participants, boss_uid, now);
        }
    }

    fn send_raid_trial_tip(&mut self, instance_id: i64, tip: i32, trial: &RaidTrial) {
        let mut notice = SystemBoardCastMsgNtf {
            source: MsgSource::System as i32,
            chat_id: tip,
            ..Default::default()
        };
        if trial.tip_param == "countdown" {
            notice.param_list.insert(
                1,
                ChatParameter {
                    params: vec![(trial.window_ms.saturating_add(999) / 1000).to_string()],
                    r#type: ChatParamType::ChatParamString as i32,
                },
            );
        }
        for session_id in self.raid_trial_members(instance_id) {
            self.send_game(session_id, scripted::SYSTEM_BOARD_CAST_MSG, &notice);
        }
    }

    fn play_raid_trial_show(&mut self, run: &mut TrialRun, boss_uid: i64, now: u64) {
        let Some(boss) = self.monsters.get(&boss_uid).cloned() else {
            return;
        };
        let scene = boss.scene;
        let instance_id = boss.instance_id;
        let pos = boss.pos;
        let face = boss.face;
        let effect_level = self
            .world_data
            .data()
            .row("SkillConfig", i64::from(run.trial.boss.show))
            .map_or(0, |row| ro3_data::int(row, "_iSkillEffectLevel") as i32);
        self.cast_serial = self.cast_serial.saturating_add(1);
        run.show_session_id = self.cast_serial;
        let info = UseInSkillInfo {
            src_id: boss_uid,
            skill_id: run.trial.boss.show,
            target_pos: Some(ro3_proto::romsg::Vec3 {
                x: pos[0],
                y: pos[1],
                z: pos[2],
            }),
            face,
            session_id: run.show_session_id,
            skill_ms: run.trial.window_ms.min(i32::MAX as u64) as i32,
            start_time: now as i64,
            ..Default::default()
        };
        self.broadcast_entity_at_instance(
            scene,
            instance_id,
            aoi::Entity::Monster(boss_uid),
            pos,
            0,
            boss_skills::message_id_for_effect_level(effect_level),
            &info,
        );
    }

    fn end_raid_trial(&mut self, runtime: &mut RaidTrialRuntime, judge: bool, now: u64) {
        let Some(run) = runtime.active.take() else {
            return;
        };
        runtime.quiet_until_ms = now.saturating_add(TRIAL_GAP_MS);
        let boss = self.monsters.get(&runtime.boss_uid).cloned();
        let instance_id = run.instance_id;
        let boss_fights = boss.as_ref().is_some_and(|unit| {
            unit.life == super::MonsterLife::Alive
                && unit.hp > 0
                && unit.target.is_some()
                && !self.completed_instances.contains(&instance_id)
        });
        let participants = if judge && boss_fights {
            self.raid_trial_participants(instance_id, runtime.scene)
        } else {
            Vec::new()
        };
        let boss_pos = boss.as_ref().map_or([0.0; 3], |unit| unit.pos);
        let (passed, failing, party_failed) = judge_trial_at(&run, &participants, boss_pos);
        if judge && boss_fights {
            let left = run
                .objects
                .iter()
                .filter(|object| !object.gone && !object.pickup)
                .count() as u32;
            if party_failed || !failing.is_empty() {
                let mut reached = if party_failed {
                    participants.clone()
                } else {
                    failing
                        .iter()
                        .filter(|participant| !run.swept_role_ids.contains(&participant.role_id))
                        .copied()
                        .collect::<Vec<_>>()
                };
                reached.retain(|participant| match run.trial.fail.who.as_str() {
                    "marked" => run.marked_role_ids.contains(&participant.role_id),
                    "inside" => run.objects.iter().any(|object| {
                        !object.gone && !object.pickup && object.area(&run.trial, participant.pos)
                    }),
                    _ => true,
                });
                self.apply_raid_trial_failure(
                    runtime.boss_uid,
                    &run.trial.fail,
                    &reached,
                    now,
                    left,
                );
            }
            if !passed.is_empty() {
                self.apply_raid_trial_success(
                    runtime.boss_uid,
                    run.trial.success.as_ref(),
                    &passed,
                    now,
                );
            }
        }
        self.clear_raid_trial_run(&run, runtime.boss_uid, now);
        if judge && boss_fights && run.trial.rule == "compose" && !run.recorded.is_empty() {
            self.start_raid_trial_replay(runtime, &run, runtime.boss_uid, now);
        }
    }

    fn apply_raid_trial_failure(
        &mut self,
        boss_uid: i64,
        outcome: &TrialOutcome,
        failing: &[TrialParticipant],
        now: u64,
        left: u32,
    ) {
        let Some(boss) = self.monsters.get(&boss_uid) else {
            return;
        };
        let template = boss.template.clone();
        self.cast_serial = self.cast_serial.saturating_add(1);
        let session_id = self.cast_serial;
        let percent = if outcome.per_object {
            outcome
                .hp_percent
                .saturating_mul(left.max(1))
                .min(outcome.cap_percent)
        } else {
            outcome.hp_percent
        };
        for participant in failing {
            self.apply_monster_skill_hit_with_max_hp_basis_points(
                boss_uid,
                &template,
                outcome.skill,
                participant.role_id,
                session_id,
                percent.saturating_mul(100),
                super::MonsterDebuffMode::Row,
            );
            if outcome.buff > 0
                && self
                    .sessions
                    .get(&participant.session_id)
                    .and_then(|session| session.role.as_ref())
                    .is_some_and(|role| !role.dead)
            {
                self.add_raid_trial_buff(
                    participant.session_id,
                    outcome.buff,
                    outcome.buff_ms,
                    boss_uid,
                    now,
                );
            }
        }
        for participant in failing {
            if self
                .sessions
                .get(&participant.session_id)
                .and_then(|session| session.role.as_ref())
                .is_some_and(|role| !role.dead)
            {
                self.send_raid_trial_say(participant.session_id, outcome.say);
            }
        }
    }

    fn apply_raid_trial_success(
        &mut self,
        boss_uid: i64,
        outcome: Option<&TrialOutcome>,
        passed: &[TrialParticipant],
        now: u64,
    ) {
        let Some(outcome) = outcome else {
            return;
        };
        for participant in passed {
            let Some(session) = self.sessions.get(&participant.session_id) else {
                continue;
            };
            if session.role.as_ref().is_none_or(|role| role.dead) {
                continue;
            }
            if outcome.buff > 0 {
                self.add_raid_trial_buff(
                    participant.session_id,
                    outcome.buff,
                    outcome.buff_ms,
                    boss_uid,
                    now,
                );
            }
            self.send_raid_trial_say(participant.session_id, outcome.say);
        }
    }

    pub(crate) fn add_raid_trial_buff(
        &mut self,
        session_id: u64,
        config_id: i32,
        duration_ms: u32,
        source_id: i64,
        now: u64,
    ) -> Option<i64> {
        self.add_raid_trial_buff_with_shield(session_id, config_id, duration_ms, source_id, now, 0)
    }

    pub(crate) fn add_raid_trial_buff_with_shield(
        &mut self,
        session_id: u64,
        config_id: i32,
        duration_ms: u32,
        source_id: i64,
        now: u64,
        shield_per_pile: i64,
    ) -> Option<i64> {
        let data = self.world_data.data().clone();
        let change = {
            let role = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())?;
            crate::add_buff(
                &mut role.buffs,
                data.as_ref(),
                crate::BuffPlacement {
                    config_id,
                    duration_ms: i64::from(duration_ms),
                    source_id,
                    shield_per_pile,
                    ..Default::default()
                },
                &mut self.buff_serial,
                now,
            )
        };
        if !change.removed.is_empty() {
            self.publish_buff_removed(session_id, &change.removed);
        }
        if let Some(buff) = &change.added {
            self.publish_buff_added(session_id, buff);
        }
        self.rebuild_player_properties(session_id);
        self.publish_player_stats(session_id, false);
        change.added.as_ref().map(|buff| buff.guid)
    }

    fn send_raid_trial_say(&mut self, session_id: u64, chat: i32) {
        if chat <= 0 {
            return;
        }
        self.send_game(
            session_id,
            scripted::SYSTEM_BOARD_CAST_MSG,
            &SystemBoardCastMsgNtf {
                source: MsgSource::System as i32,
                chat_id: chat,
                ..Default::default()
            },
        );
    }

    fn advance_raid_trial(&mut self, run: &mut TrialRun, boss_uid: i64, now: u64) {
        let participants = self.raid_trial_participants(run.instance_id, run.scene);
        self.expire_raid_trial_marks(run, now);
        self.advance_raid_trial_events(run, now);
        self.advance_raid_trial_sweeps(run, &participants, now);
        self.advance_raid_trial_collisions(run, now);
        self.advance_raid_trial_approaches(run, &participants, boss_uid, now);
        self.trial_touches(run, &participants, now);
        self.advance_raid_trial_hunts(run, &participants, now);
        self.advance_raid_trial_hunt_hits(run, &participants, boss_uid, now);
        self.advance_raid_trial_spin_hits(run, &participants, boss_uid, now);
        self.advance_raid_trial_shuffles(run, &participants, now);
        self.advance_raid_trial_spins(run, &participants, now);
        self.advance_raid_trial_bursts(run, boss_uid, now);
        self.advance_raid_trial_links(run, &participants, boss_uid, now);
        self.advance_raid_trial_fuses(run, &participants, boss_uid, now);
        self.advance_raid_trial_waves(run, now);
        self.remove_finished_raid_trial_waves(run, now);
        self.advance_raid_trial_charges(run, &participants, boss_uid, now);
        self.advance_raid_trial_specials(run, &participants, boss_uid, now);
        self.advance_raid_trial_events(run, now);
    }

    fn expire_raid_trial_marks(&mut self, run: &mut TrialRun, now: u64) {
        let expired = run
            .objects
            .iter()
            .filter(|object| object.mark_expire_ms.is_some_and(|due| now >= due))
            .filter_map(|object| {
                run.actors
                    .buffs(object.actor_uid)
                    .map(|buffs| (object.actor_uid, object.spec.mark_buff, buffs.to_vec()))
            })
            .collect::<Vec<_>>();
        for (actor_uid, config_id, buffs) in expired {
            let guids = buffs
                .iter()
                .filter(|buff| buff.config_id == config_id)
                .map(|buff| buff.guid)
                .collect::<Vec<_>>();
            if guids.is_empty() {
                continue;
            }
            let wanted = run
                .actors
                .active()
                .iter()
                .map(|actor| scripted::SceneActor {
                    npc: actor.npc(),
                    point: actor.point(),
                    buffs: run
                        .actors
                        .buffs(actor.uid)
                        .unwrap_or(&[])
                        .iter()
                        .map(|buff| buff.config_id)
                        .filter(|buff| actor.uid != actor_uid || *buff != config_id)
                        .collect(),
                    offset: actor.offset,
                    companion: false,
                })
                .collect::<Vec<_>>();
            let placements = run
                .actors
                .active()
                .iter()
                .filter_map(|actor| {
                    run.actors
                        .placement(actor.uid)
                        .map(|placement| (actor.id, placement))
                })
                .collect::<HashMap<_, _>>();
            self.sync_scripted_actors_with_placements(
                run.scene,
                run.instance_id,
                &mut run.actors,
                &wanted,
                &placements,
            );
            if let Some(object) = run
                .objects
                .iter_mut()
                .find(|object| object.actor_uid == actor_uid)
            {
                object.mark_expire_ms = None;
            }
        }
    }

    fn advance_raid_trial_bursts(&mut self, run: &mut TrialRun, boss_uid: i64, now: u64) {
        let started = run.ends_at_ms.saturating_sub(run.trial.window_ms);
        let mut zones = run
            .objects
            .iter()
            .filter(|object| !object.gone)
            .filter_map(|object| {
                let burst = object.spec.burst.clone()?;
                Some((object.actor_uid, burst, object.pos, object.face))
            })
            .collect::<Vec<_>>();
        zones.sort_by_key(|(uid, _, _, _)| *uid);
        for (index, (actor_uid, burst, pos, face)) in zones.into_iter().enumerate() {
            let gap = run
                .objects
                .iter()
                .filter(|object| !object.gone && object.spec.burst.is_some())
                .take(index)
                .last()
                .and_then(|object| object.spec.burst.as_ref())
                .map_or(0, |previous| previous.gap_ms);
            let at = started
                .saturating_add(burst.at_ms)
                .saturating_add(index as u64 * gap);
            if now >= at.saturating_sub(burst.warn_ms)
                && !run
                    .objects
                    .iter()
                    .any(|object| object.actor_uid == actor_uid && object.burst_warned)
            {
                for lane in 0..burst.lanes {
                    let angle = normalize_angle(face + lane as f32 * 360.0 / burst.lanes as f32);
                    self.send_trial_object_warning(
                        run,
                        boss_uid,
                        pos,
                        angle,
                        burst.warn_effect,
                        run.trial.fail.skill,
                    );
                }
                if let Some(object) = run
                    .objects
                    .iter_mut()
                    .find(|object| object.actor_uid == actor_uid)
                {
                    object.burst_warned = true;
                }
            }
            if now < at {
                continue;
            }
            self.remove_raid_trial_object(run, actor_uid, now);
            for lane in 0..burst.lanes {
                let angle = normalize_angle(face + lane as f32 * 360.0 / burst.lanes as f32);
                let point = 3_000_000 + run.objects.len() as i64 + lane as i64;
                let spec = TrialObjectSpec {
                    npc: vec![burst.npc],
                    at: TrialPlace::default(),
                    lane: Some((burst.length, burst.width)),
                    sweep: true,
                    ..Default::default()
                };
                let actor = scripted::SceneActor {
                    npc: burst.npc,
                    point,
                    buffs: Vec::new(),
                    offset: [0.0, 0.0],
                    companion: false,
                };
                let mut wanted = run
                    .actors
                    .active()
                    .iter()
                    .map(|actor| scripted::SceneActor {
                        npc: actor.npc(),
                        point: actor.point(),
                        buffs: run
                            .actors
                            .buffs(actor.uid)
                            .unwrap_or(&[])
                            .iter()
                            .map(|buff| buff.config_id)
                            .collect(),
                        offset: actor.offset,
                        companion: false,
                    })
                    .collect::<Vec<_>>();
                let mut placements = HashMap::new();
                for object in &run.objects {
                    if object.gone {
                        continue;
                    }
                    if let Some(actor) = run.actors.get(object.actor_uid) {
                        placements.insert(
                            actor.id,
                            scripted::ActorPlacement {
                                pos: object.pos,
                                face: object.face,
                            },
                        );
                    }
                }
                let actor_id = scripted::ActorId {
                    npc: burst.npc,
                    point,
                };
                placements.insert(actor_id, scripted::ActorPlacement { pos, face: angle });
                wanted.push(actor);
                if self
                    .sync_scripted_actors_with_placements(
                        run.scene,
                        run.instance_id,
                        &mut run.actors,
                        &wanted,
                        &placements,
                    )
                    .is_none()
                {
                    continue;
                }
                let actor_uid = run
                    .actors
                    .active()
                    .iter()
                    .find(|actor| actor.id == actor_id)
                    .map_or(0, |actor| actor.uid);
                run.objects.push(TrialObjectRun {
                    spec_index: usize::MAX,
                    spec,
                    point,
                    actor_uid,
                    npc: burst.npc,
                    pos,
                    face: angle,
                    color: None,
                    chosen: false,
                    gone: false,
                    pickup: false,
                    monster_uid: None,
                    replay_step: None,
                    sweep_start_ms: at,
                    sweep_end_ms: at.saturating_add(burst.ms.max(1)),
                    travelled: 0.0,
                    seen: HashMap::new(),
                    judged_travelled: 0.0,
                    next_hunt_ms: u64::MAX,
                    hunt_target: None,
                    hunt_end_ms: 0,
                    hunt_from: pos,
                    hunt_to: pos,
                    next_shuffle_ms: u64::MAX,
                    shuffles_done: 0,
                    shuffle_from: None,
                    shuffle_to: None,
                    shuffle_end_ms: 0,
                    spin_direction: 1.0,
                    burst_warned: false,
                    fuse_marked: false,
                    fuse_early: false,
                    spin_started: false,
                    fuse_early_due_ms: None,
                    mark_expire_ms: None,
                });
            }
        }
    }

    fn send_trial_object_warning(
        &mut self,
        run: &TrialRun,
        boss_uid: i64,
        pos: [f32; 3],
        angle: f32,
        effect: i32,
        skill: i32,
    ) {
        let notice = SkillEffectDisplayNotify {
            source_id: boss_uid,
            master_id: boss_uid,
            target_id: 0,
            effect_id: effect,
            target_pos: Some(Vec3 {
                x: pos[0],
                y: pos[1],
                z: pos[2],
            }),
            effect_type: 6,
            angle,
            skill_id: i64::from(skill),
            ..Default::default()
        };
        self.broadcast_entity_at_instance(
            run.scene,
            run.instance_id,
            aoi::Entity::Monster(boss_uid),
            pos,
            0,
            msg_id::SKILL_EFFECT_DISPLAY_NOTIFY,
            &notice,
        );
    }

    fn advance_raid_trial_specials(
        &mut self,
        run: &mut TrialRun,
        participants: &[TrialParticipant],
        boss_uid: i64,
        now: u64,
    ) {
        let started = run.ends_at_ms.saturating_sub(run.trial.window_ms);
        if !run.pull_fired {
            if let Some(pull) = run
                .trial
                .pull
                .as_ref()
                .filter(|pull| now >= started + pull.at_ms)
            {
                run.pull_fired = true;
                if let Some(boss) = self.monsters.get(&boss_uid) {
                    let boss_pos = boss.pos;
                    let stop = pull.stop_metres;
                    for participant in participants {
                        if distance_xz(participant.pos, boss_pos) > stop {
                            let dx = boss_pos[0] - participant.pos[0];
                            let dz = boss_pos[2] - participant.pos[2];
                            let distance = dx.hypot(dz);
                            let next = if distance > 0.01 {
                                [
                                    participant.pos[0] + dx / distance * (distance - stop),
                                    participant.pos[1],
                                    participant.pos[2] + dz / distance * (distance - stop),
                                ]
                            } else {
                                participant.pos
                            };
                            run.events.push(RaidTrialEvent {
                                at_ms: now,
                                kind: RaidTrialEventKind::Pull,
                                target_id: participant.session_id,
                                pos: next,
                            });
                        }
                    }
                }
            }
        }
        if run.trial.warn_effect > 0 && now >= run.warn_next_ms {
            run.warn_next_ms = now.saturating_add(run.trial.warn_every_ms.max(TRIAL_TICK_MS));
            let boss = self.monsters.get(&boss_uid).cloned();
            let effect = run.trial.warn_effect;
            let skill = run.trial.fail.skill;
            for participant in participants {
                if run.trial.marks.is_none() || run.marked_role_ids.contains(&participant.role_id) {
                    self.raid_trial_warning(
                        boss_uid,
                        *participant,
                        effect,
                        skill,
                        0.0,
                        boss.as_ref(),
                    );
                }
            }
        }
        let casts = run.trial.boss.casts.clone();
        for (index, cast) in casts.iter().enumerate() {
            let next = run
                .cast_indices
                .entry(index)
                .or_insert(started.saturating_add(cast.every_ms));
            if now < *next || participants.is_empty() {
                continue;
            }
            *next = now.saturating_add(cast.every_ms.max(TRIAL_TICK_MS));
            let target_index = (now as usize / cast.every_ms.max(1) as usize) % participants.len();
            let target = participants[target_index];
            if let (Some((length, width)), Some(boss)) = (cast.beam, self.monsters.get(&boss_uid)) {
                let boss_pos = boss.pos;
                let face = facing_angle(boss_pos[0], boss_pos[2], target.pos[0], target.pos[2]);
                self.play_raid_trial_skill_at(
                    boss_uid,
                    cast.skill as i32,
                    target.pos,
                    face,
                    now,
                    2000,
                );
                let mut hits = Vec::new();
                for object in &run.objects {
                    let Some((forward, side)) = facing_offset(
                        object.pos[0] - boss_pos[0],
                        object.pos[2] - boss_pos[2],
                        face,
                    ) else {
                        continue;
                    };
                    if forward >= 0.0 && forward <= length && side.abs() <= width * 0.5 {
                        hits.push(object.actor_uid);
                    }
                }
                for actor_uid in hits {
                    self.remove_raid_trial_object(run, actor_uid, now);
                }
            } else {
                self.apply_trial_cast_damage(boss_uid, cast.skill as i32, target, now);
                self.play_raid_trial_skill_at(
                    boss_uid,
                    cast.skill as i32,
                    target.pos,
                    facing_angle(
                        self.monsters.get(&boss_uid).map_or(0.0, |boss| boss.pos[0]),
                        self.monsters.get(&boss_uid).map_or(0.0, |boss| boss.pos[2]),
                        target.pos[0],
                        target.pos[2],
                    ),
                    now,
                    1000,
                );
            }
        }
    }

    fn apply_trial_cast_damage(
        &mut self,
        boss_uid: i64,
        skill: i32,
        target: TrialParticipant,
        now: u64,
    ) {
        let Some(boss) = self.monsters.get(&boss_uid) else {
            return;
        };
        let template = boss.template.clone();
        let session_id = self.cast_serial.saturating_add(1);
        self.cast_serial = session_id;
        self.apply_monster_skill_hit(
            boss_uid,
            &template,
            skill,
            target.role_id,
            session_id,
            1000002,
            true,
            super::MonsterDebuffMode::Row,
        );
        let _ = now;
    }

    fn raid_trial_warning(
        &mut self,
        boss_uid: i64,
        participant: TrialParticipant,
        effect: i32,
        skill: i32,
        yaw: f32,
        boss: Option<&super::MonsterUnit>,
    ) {
        let Some(boss) = boss else {
            return;
        };
        let notice = SkillEffectDisplayNotify {
            source_id: boss_uid,
            master_id: boss_uid,
            target_id: participant.role_id,
            effect_id: effect,
            target_pos: Some(Vec3 {
                x: participant.pos[0],
                y: participant.pos[1],
                z: participant.pos[2],
            }),
            effect_type: 6,
            angle: boss.face + yaw,
            skill_id: i64::from(skill),
            ..Default::default()
        };
        self.broadcast_entity_at_instance(
            boss.scene,
            boss.instance_id,
            aoi::Entity::Monster(boss_uid),
            participant.pos,
            0,
            msg_id::SKILL_EFFECT_DISPLAY_NOTIFY,
            &notice,
        );
    }

    fn advance_raid_trial_collisions(&mut self, run: &mut TrialRun, now: u64) {
        let mut contacts = Vec::new();
        let moving = run
            .objects
            .iter()
            .filter(|object| object.spec.sweep && object.spec.lane.is_some() && !object.gone)
            .collect::<Vec<_>>();
        for (index, first) in moving.iter().enumerate() {
            for second in &moving[index + 1..] {
                let different =
                    first.color.is_some() && second.color.is_some() && first.color != second.color;
                if !first.spec.collide
                    || !second.spec.collide
                    || (!different
                        && !first.spec.cancel_same_color
                        && !second.spec.cancel_same_color)
                {
                    continue;
                }
                let a0 = object_position(first.pos, first.face, first.judged_travelled);
                let a1 = object_position(first.pos, first.face, first.travelled);
                let b0 = object_position(second.pos, second.face, second.judged_travelled);
                let b1 = object_position(second.pos, second.face, second.travelled);
                let closest = closest_approach(a0, a1, b0, b1);
                if closest.0 <= run.trial.radius.max(1.5).powi(2) {
                    contacts.push((closest.1, first.actor_uid, second.actor_uid, different));
                }
            }
        }
        contacts.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut explosions = 0;
        for (_, first, second, different) in contacts {
            if run.objects.iter().any(|object| {
                (object.actor_uid == first || object.actor_uid == second) && object.gone
            }) {
                continue;
            }
            self.remove_raid_trial_object(run, first, now);
            self.remove_raid_trial_object(run, second, now);
            explosions += usize::from(different);
        }
        for object in &mut run.objects {
            object.judged_travelled = object.travelled;
        }
        if explosions > 0 {
            run.collided = true;
            if let Some(outcome) = run.trial.collide.as_ref() {
                let participants = self.raid_trial_participants(run.instance_id, run.scene);
                let boss_uid = self
                    .raid_trials
                    .get(&run.instance_id)
                    .map_or(0, |runtime| runtime.boss_uid);
                self.apply_raid_trial_failure(
                    boss_uid,
                    outcome,
                    &participants,
                    now,
                    explosions as u32,
                );
            }
        }
    }

    fn advance_raid_trial_approaches(
        &mut self,
        run: &mut TrialRun,
        participants: &[TrialParticipant],
        boss_uid: i64,
        now: u64,
    ) {
        let Some(boss) = self.monsters.get(&boss_uid) else {
            return;
        };
        let boss_pos = boss.pos;
        let radius = run.trial.radius.max(1.0);
        let mut arrived = Vec::new();
        for object in &mut run.objects {
            if object.gone || object.spec.approach_ms == 0 {
                continue;
            }
            let [x, y, z] = object.pos;
            let dx = boss_pos[0] - x;
            let dz = boss_pos[2] - z;
            let distance = dx.hypot(dz);
            if distance <= radius {
                arrived.push(object.actor_uid);
                continue;
            }
            let step = distance.min(
                (object.spec.approach_ms.max(100) as f32 / 1000.0)
                    * (TRIAL_TICK_MS as f32 / 1000.0),
            );
            object.pos = [x + dx / distance * step, y, z + dz / distance * step];
            object.face = facing_angle(x, z, boss_pos[0], boss_pos[2]);
        }
        for actor_uid in &arrived {
            self.remove_raid_trial_object(run, *actor_uid, now);
        }
        if !arrived.is_empty() {
            run.approach_arrivals = run.approach_arrivals.saturating_add(arrived.len() as u32);
            let most = run.trial.fail.hp_percent.max(1);
            let cap = run.trial.fail.cap_percent / most;
            let shares = cap
                .saturating_sub(run.approach_arrivals.saturating_sub(arrived.len() as u32))
                .min(arrived.len() as u32);
            if shares == 0 {
                return;
            }
            self.apply_raid_trial_failure(boss_uid, &run.trial.fail, participants, now, shares);
        }
        if run.trial.rule == "lure"
            && run
                .objects
                .iter()
                .any(|object| !object.pickup && !object.gone && object.spec.approach_ms > 0)
        {
            if let Some(mut runtime) = self.raid_trials.remove(&run.instance_id) {
                self.end_raid_trial(&mut runtime, true, now);
                self.raid_trials.insert(run.instance_id, runtime);
            }
        }
    }

    fn advance_raid_trial_hunt_hits(
        &mut self,
        run: &mut TrialRun,
        participants: &[TrialParticipant],
        boss_uid: i64,
        now: u64,
    ) {
        let caught = participants
            .iter()
            .filter(|participant| {
                !run.swept_role_ids.contains(&participant.role_id)
                    && run.objects.iter().any(|object| {
                        !object.gone
                            && object.spec.chase.is_some()
                            && distance_xz(object.pos, participant.pos) <= run.trial.radius.max(1.0)
                    })
            })
            .copied()
            .collect::<Vec<_>>();
        if !caught.is_empty() {
            self.raid_trial_caught(run, boss_uid, caught, now);
        }
    }

    fn advance_raid_trial_spin_hits(
        &mut self,
        run: &mut TrialRun,
        participants: &[TrialParticipant],
        boss_uid: i64,
        now: u64,
    ) {
        let elapsed = now.saturating_sub(run.ends_at_ms.saturating_sub(run.trial.window_ms));
        let previous_elapsed = elapsed.saturating_sub(TRIAL_TICK_MS);
        let mut caught = Vec::new();
        for object in &run.objects {
            let Some(spin) = object.spec.spin.as_ref() else {
                continue;
            };
            if object.gone || !object.spin_started || elapsed < spin.warn_ms {
                continue;
            }
            let direction = object.spin_direction;
            let window = run.trial.window_ms.saturating_sub(spin.warn_ms).max(1);
            let previous =
                direction * spin.degrees * previous_elapsed.saturating_sub(spin.warn_ms) as f32
                    / window as f32;
            let current = direction * spin.degrees * elapsed.saturating_sub(spin.warn_ms) as f32
                / window as f32;
            for participant in participants {
                if !run.swept_role_ids.contains(&participant.role_id)
                    && spin_beam_hit(
                        [object.pos[0], object.pos[2]],
                        object.face,
                        (previous, current),
                        (spin.beams, spin.length, spin.width),
                        [participant.pos[0], participant.pos[2]],
                    )
                {
                    caught.push(*participant);
                }
            }
        }
        if !caught.is_empty() {
            self.raid_trial_caught(run, boss_uid, caught, now);
        }
    }

    fn advance_raid_trial_fuse_hits(
        &mut self,
        run: &mut TrialRun,
        participants: &[TrialParticipant],
        boss_uid: i64,
        now: u64,
    ) {
        let caught = participants
            .iter()
            .filter(|participant| {
                run.objects.iter().any(|object| {
                    let due = if object.fuse_early {
                        object.fuse_early_due_ms.is_some_and(|due| now >= due)
                    } else {
                        now >= run.ends_at_ms
                    };
                    !object.gone
                        && object.spec.fuse.is_some()
                        && due
                        && object.area(&run.trial, participant.pos)
                })
            })
            .copied()
            .collect::<Vec<_>>();
        if !caught.is_empty() {
            run.swept_role_ids
                .extend(caught.iter().map(|participant| participant.role_id));
            self.apply_raid_trial_failure(boss_uid, &run.trial.fail, &caught, now, 1);
        }
    }

    fn advance_raid_trial_waves(&mut self, run: &mut TrialRun, now: u64) {
        let started = run.ends_at_ms.saturating_sub(run.trial.window_ms);
        let specs = run
            .trial
            .objects
            .iter()
            .enumerate()
            .filter_map(|(index, spec)| {
                spec.waves
                    .as_ref()
                    .map(|waves| (index, spec.clone(), waves.clone()))
            })
            .collect::<Vec<_>>();
        for (spec_index, spec, waves) in specs {
            let spawned = run.waves.entry(spec_index).or_insert(1);
            while *spawned < waves.count
                && now >= started.saturating_add(*spawned as u64 * waves.every_ms.max(1))
            {
                *spawned += 1;
                let map = self.world_data.map(run.scene);
                let mut places = spec
                    .at
                    .points
                    .iter()
                    .filter_map(|point| map.points.get(point).copied())
                    .collect::<Vec<_>>();
                let fighters = self.raid_trial_participants(run.instance_id, run.scene);
                let wanted_count = if spec.at.count > 0 {
                    spec.at.count as usize
                } else if spec.at.per_player > 0 {
                    (spec.at.per_player as usize * fighters.len())
                        .clamp(spec.at.min as usize, spec.at.max as usize)
                } else {
                    places.len()
                };
                let mut rng = StdRng::seed_from_u64(
                    now ^ run.instance_id as u64 ^ (spec_index as u64).rotate_left(17),
                );
                places.shuffle(&mut rng);
                places.truncate(wanted_count.min(places.len()));
                for authored in places {
                    let authored_point = authored;
                    let point = spec
                        .at
                        .points
                        .iter()
                        .copied()
                        .find(|point| {
                            self.world_data
                                .map(run.scene)
                                .points
                                .get(point)
                                .is_some_and(|candidate| {
                                    candidate.x == authored_point.x
                                        && candidate.y == authored_point.y
                                        && candidate.z == authored_point.z
                                })
                        })
                        .unwrap_or(0);
                    if point == 0 {
                        continue;
                    }
                    let placement = scripted::ActorPlacement {
                        pos: [authored.x, authored.y, authored.z],
                        face: authored.face,
                    };
                    let mut placed = TrialObjectRun {
                        spec_index,
                        spec: spec.clone(),
                        point,
                        actor_uid: 0,
                        npc: spec.npc[0],
                        pos: placement.pos,
                        face: placement.face,
                        color: None,
                        chosen: false,
                        gone: false,
                        pickup: false,
                        monster_uid: None,
                        replay_step: None,
                        sweep_start_ms: started
                            .saturating_add(*spawned as u64 * waves.every_ms.max(1))
                            .saturating_sub(waves.every_ms.max(1)),
                        sweep_end_ms: started
                            .saturating_add(*spawned as u64 * waves.every_ms.max(1))
                            .saturating_add(waves.cross_ms.max(1)),
                        travelled: 0.0,
                        seen: HashMap::new(),
                        judged_travelled: 0.0,
                        next_hunt_ms: u64::MAX,
                        hunt_target: None,
                        hunt_end_ms: 0,
                        hunt_from: placement.pos,
                        hunt_to: placement.pos,
                        next_shuffle_ms: u64::MAX,
                        shuffles_done: 0,
                        shuffle_from: None,
                        shuffle_to: None,
                        shuffle_end_ms: 0,
                        spin_direction: 1.0,
                        burst_warned: false,
                        fuse_marked: false,
                        fuse_early: false,
                        spin_started: false,
                        fuse_early_due_ms: None,
                        mark_expire_ms: None,
                    };
                    let world_data = self.world_data.clone();
                    let mut buff_serial = std::mem::take(&mut self.buff_serial);
                    let actor = {
                        let resolver = scripted::LoopActorResolver {
                            world_data: world_data.as_ref(),
                            scene: run.scene,
                        };
                        run.actors.spawn_runtime_actor(
                            scripted::SceneActor {
                                npc: placed.npc,
                                point,
                                buffs: spec.buffs.clone(),
                                offset: [0.0, 0.0],
                                companion: false,
                            },
                            scripted::ActorPlacement {
                                pos: placed.pos,
                                face: placed.face,
                            },
                            &resolver,
                            self,
                            run.scene,
                            run.instance_id,
                            &mut buff_serial,
                            now,
                        )
                    };
                    self.buff_serial = buff_serial;
                    let Some(actor) = actor else {
                        continue;
                    };
                    placed.actor_uid = actor.uid;
                    run.objects.push(placed);
                }
            }
        }
    }

    fn remove_finished_raid_trial_waves(&mut self, run: &mut TrialRun, now: u64) {
        let finished = run
            .objects
            .iter()
            .filter(|object| {
                object.spec.waves.is_some()
                    && !object.gone
                    && object.sweep_end_ms != u64::MAX
                    && now >= object.sweep_end_ms
            })
            .map(|object| object.actor_uid)
            .collect::<Vec<_>>();
        for actor_uid in finished {
            self.remove_raid_trial_object(run, actor_uid, now);
        }
    }

    fn raid_trial_caught(
        &mut self,
        run: &mut TrialRun,
        boss_uid: i64,
        caught: Vec<TrialParticipant>,
        now: u64,
    ) {
        run.swept_role_ids
            .extend(caught.iter().map(|participant| participant.role_id));
        self.apply_raid_trial_failure(boss_uid, &run.trial.fail, &caught, now, 1);
    }

    fn advance_raid_trial_events(&mut self, run: &mut TrialRun, now: u64) {
        let mut due = Vec::new();
        run.events.retain(|event| {
            if event.at_ms <= now {
                due.push(event.clone());
                false
            } else {
                true
            }
        });
        for event in due {
            match event.kind {
                RaidTrialEventKind::Pull => {
                    self.raid_trial_pull(run, event.target_id, event.pos, now)
                }
            }
        }
    }

    fn advance_raid_trial_sweeps(
        &mut self,
        run: &mut TrialRun,
        participants: &[TrialParticipant],
        now: u64,
    ) {
        for object in &mut run.objects {
            let Some((length, width)) = object.spec.lane else {
                continue;
            };
            if !object.spec.sweep
                || object.gone
                || now < object.sweep_start_ms
                || now > object.sweep_end_ms
            {
                continue;
            }
            let previous = object.travelled;
            let elapsed = now.saturating_sub(object.sweep_start_ms);
            let duration = object
                .sweep_end_ms
                .saturating_sub(object.sweep_start_ms)
                .max(1);
            object.travelled = length * elapsed as f32 / duration as f32;
            object.pos[0] += object.face.to_radians().sin() * (object.travelled - previous);
            object.pos[2] += object.face.to_radians().cos() * (object.travelled - previous);
            for participant in participants {
                let Some((forward, side)) = facing_offset(
                    participant.pos[0] - object.pos[0],
                    participant.pos[2] - object.pos[2],
                    object.face,
                ) else {
                    continue;
                };
                let now_local = [forward - object.travelled, side];
                let before = object
                    .seen
                    .get(&participant.role_id)
                    .copied()
                    .unwrap_or([forward - object.judged_travelled, side]);
                object.seen.insert(participant.role_id, now_local);
                let half = width * 0.5;
                if segment_hits_square(before, now_local, half) {
                    run.swept_role_ids.insert(participant.role_id);
                    let knock_due = object.spec.knock.as_ref().is_none_or(|_| {
                        run.knock_again_ms
                            .get(&participant.role_id)
                            .copied()
                            .unwrap_or(0)
                            <= now
                    });
                    if knock_due {
                        if let Some(knock) = object.spec.knock.as_ref() {
                            let pushed = event_pull(participant, object.face, knock.metres);
                            run.events.push(RaidTrialEvent {
                                at_ms: now,
                                kind: RaidTrialEventKind::Pull,
                                target_id: participant.session_id,
                                pos: pushed,
                            });
                            run.knock_again_ms
                                .insert(participant.role_id, now.saturating_add(knock.again_ms));
                        }
                    }
                }
            }
        }
    }

    fn trial_touches(&mut self, run: &mut TrialRun, participants: &[TrialParticipant], now: u64) {
        if !matches!(
            run.trial.rule.as_str(),
            "collect" | "carry" | "guard" | "compose"
        ) {
            return;
        }
        let mut touched = Vec::new();
        for object in &run.objects {
            if object.gone || object.pickup || object.npc == 0 {
                continue;
            }
            if let Some(participant) = participants.iter().find(|participant| {
                object.area(&run.trial, participant.pos)
                    && (!object.spec.matching
                        || object.color.is_none()
                        || run.color_by_role.get(&participant.role_id).copied() == object.color)
            }) {
                touched.push((object.actor_uid, *participant));
            }
        }
        for (actor_uid, participant) in touched {
            let Some(object_index) = run
                .objects
                .iter()
                .position(|object| object.actor_uid == actor_uid && !object.gone)
            else {
                continue;
            };
            if run.trial.rule == "compose" {
                if let Some(step) = run.objects[object_index].replay_step {
                    if !run.recorded.contains(&step) {
                        run.recorded.push(step);
                        if let Some(replay) = run.trial.replay.as_ref() {
                            self.send_raid_trial_say(participant.session_id, replay.step_tip);
                        }
                    }
                }
            }
            self.remove_raid_trial_object(run, actor_uid, now);
            if run.trial.rule == "collect" {
                if let Some(reward) = run
                    .trial
                    .success
                    .as_ref()
                    .filter(|success| success.buff > 0)
                {
                    if let Some(guid) = self.add_raid_trial_buff(
                        participant.session_id,
                        reward.buff,
                        reward.buff_ms.max(1_000),
                        self.raid_trials
                            .get(&run.instance_id)
                            .map_or(0, |runtime| runtime.boss_uid),
                        now,
                    ) {
                        run.collected_buffs.push((participant.session_id, guid));
                    }
                }
            } else if run.trial.carry.buff > 0 {
                if let Some(guid) = self.add_raid_trial_buff(
                    participant.session_id,
                    run.trial.carry.buff,
                    run.trial.carry.ms.max(1_000),
                    self.raid_trials
                        .get(&run.instance_id)
                        .map_or(0, |runtime| runtime.boss_uid),
                    now,
                ) {
                    run.carry_buffs.push((participant.session_id, guid));
                }
                self.send_raid_trial_say(participant.session_id, run.trial.carry.say);
            }
        }
    }

    fn advance_raid_trial_hunts(
        &mut self,
        run: &mut TrialRun,
        participants: &[TrialParticipant],
        now: u64,
    ) {
        for index in 0..run.objects.len() {
            let object = &mut run.objects[index];
            let Some(chase) = object.spec.chase.as_ref() else {
                continue;
            };
            if object.gone || participants.is_empty() {
                continue;
            }
            if object.hunt_end_ms > now {
                let elapsed = now
                    .saturating_sub(object.next_hunt_ms.saturating_sub(chase.every_ms))
                    .min(
                        object
                            .hunt_end_ms
                            .saturating_sub(object.next_hunt_ms.saturating_sub(chase.every_ms)),
                    );
                let duration = object
                    .hunt_end_ms
                    .saturating_sub(object.next_hunt_ms.saturating_sub(chase.every_ms))
                    .max(1);
                let ratio = elapsed as f32 / duration as f32;
                object.pos = [
                    object.hunt_from[0] + (object.hunt_to[0] - object.hunt_from[0]) * ratio,
                    object.hunt_from[1],
                    object.hunt_from[2] + (object.hunt_to[2] - object.hunt_from[2]) * ratio,
                ];
            } else if now >= object.next_hunt_ms {
                let target_index =
                    (now as usize / chase.every_ms.max(1) as usize) % participants.len();
                let target = participants[target_index];
                let angle = (target.role_id as f32).to_radians();
                object.hunt_from = object.pos;
                object.hunt_to = [
                    target.pos[0] + angle.sin() * chase.wander,
                    target.pos[1],
                    target.pos[2] + angle.cos() * chase.wander,
                ];
                object.hunt_end_ms = now.saturating_add(chase.every_ms);
                object.hunt_target = Some(target.role_id);
                object.next_hunt_ms = now.saturating_add(chase.every_ms);
                object.face = facing_angle(
                    object.pos[0],
                    object.pos[2],
                    object.hunt_to[0],
                    object.hunt_to[2],
                );
                let actor_uid = object.actor_uid;
                let message = raid_trial_move_message(
                    actor_uid,
                    object.pos,
                    object.face,
                    chase.speed,
                    now,
                    chase.every_ms,
                );
                self.send_game_to_trial_viewers(
                    run.instance_id,
                    object.pos,
                    msg_id::MOVEMENT_CHANGE,
                    &message,
                );
            }
            if object.hunt_target.is_some() {
                for participant in participants {
                    if distance_xz(object.pos, participant.pos) <= run.trial.radius {
                        run.swept_role_ids.insert(participant.role_id);
                    }
                }
            }
        }
    }

    fn advance_raid_trial_shuffles(
        &mut self,
        run: &mut TrialRun,
        participants: &[TrialParticipant],
        now: u64,
    ) {
        if participants.is_empty() {
            return;
        }
        for index in 0..run.objects.len() {
            let (before, after) = run.objects.split_at_mut(index);
            let Some((object, rest)) = after.split_first_mut() else {
                continue;
            };
            let Some(shuffle) = object.spec.shuffle.as_ref() else {
                continue;
            };
            if object.shuffles_done >= shuffle.swaps {
                continue;
            }
            let spec_index = object.spec_index;
            if object.gone || now < object.next_shuffle_ms {
                continue;
            }
            let others = before
                .iter()
                .chain(rest.iter())
                .enumerate()
                .filter(|(_, other)| other.spec_index == spec_index && !other.gone)
                .map(|(other_index, _)| {
                    if other_index < index {
                        other_index
                    } else {
                        other_index + 1
                    }
                })
                .collect::<Vec<_>>();
            if others.len() < 2 {
                object.next_shuffle_ms = u64::MAX;
                continue;
            }
            let other_index = (now as usize / shuffle.every_ms.max(1) as usize) % others.len();
            let other = if others[other_index] < index {
                &before[others[other_index]]
            } else {
                &rest[others[other_index] - index - 1]
            };
            if other.actor_uid == object.actor_uid {
                continue;
            }
            let from = object.pos;
            let to = other.pos;
            object.shuffle_from = Some(from);
            object.shuffle_to = Some(to);
            object.shuffle_end_ms = now.saturating_add(shuffle.move_ms);
            object.next_shuffle_ms = now.saturating_add(shuffle.every_ms);
            object.shuffles_done = object.shuffles_done.saturating_add(1);
            let actor_uid = object.actor_uid;
            let distance = distance_xz(from, to);
            let speed = (distance * 1000.0 / shuffle.move_ms.max(1) as f32).max(0.01);
            let face = facing_angle(from[0], from[2], to[0], to[2]);
            let other_actor_uid = other.actor_uid;
            let other_from = to;
            let other_face = facing_angle(to[0], to[2], from[0], from[2]);
            self.cast_serial = self.cast_serial.saturating_add(1);
            for (uid, origin, direction) in [
                (actor_uid, from, face),
                (other_actor_uid, other_from, other_face),
            ] {
                let show = UseInSkillInfo {
                    src_id: uid as i64,
                    skill_id: shuffle.skill as i32,
                    target_id: uid as i64,
                    target_pos: Some(Vec3 {
                        x: origin[0],
                        y: origin[1],
                        z: origin[2],
                    }),
                    face: direction,
                    session_id: self.cast_serial,
                    skill_ms: shuffle.move_ms as i32,
                    start_time: now as i64,
                    ..Default::default()
                };
                self.broadcast_entity_at_instance(
                    run.scene,
                    run.instance_id,
                    aoi::Entity::Npc(uid as i64),
                    origin,
                    0,
                    msg_id::USE_IN_SKILL,
                    &show,
                );
                let effect = SkillEffectDisplayNotify {
                    source_id: uid as i64,
                    master_id: uid as i64,
                    target_id: uid as i64,
                    effect_id: shuffle.effect,
                    effect_type: 1,
                    target_pos: Some(Vec3 {
                        x: origin[0],
                        y: origin[1],
                        z: origin[2],
                    }),
                    skill_id: shuffle.skill,
                    ..Default::default()
                };
                self.broadcast_entity_at_instance(
                    run.scene,
                    run.instance_id,
                    aoi::Entity::Npc(uid as i64),
                    origin,
                    0,
                    msg_id::SKILL_EFFECT_DISPLAY_NOTIFY,
                    &effect,
                );
            }
            let message =
                raid_trial_move_message(actor_uid, from, face, speed, now, shuffle.move_ms);
            self.send_game_to_trial_viewers(
                run.instance_id,
                from,
                msg_id::MOVEMENT_CHANGE,
                &message,
            );
            let message = raid_trial_move_message(
                other_actor_uid,
                other_from,
                other_face,
                speed,
                now,
                shuffle.move_ms,
            );
            self.send_game_to_trial_viewers(
                run.instance_id,
                other_from,
                msg_id::MOVEMENT_CHANGE,
                &message,
            );
        }
        for index in 0..run.objects.len() {
            let object = &mut run.objects[index];
            if let (Some(from), Some(to)) = (object.shuffle_from, object.shuffle_to) {
                if now >= object.shuffle_end_ms {
                    object.pos = to;
                    object.shuffle_from = None;
                    object.shuffle_to = None;
                    let actor_uid = object.actor_uid;
                    let face = object.face;
                    self.sync_trial_actor(run, actor_uid, to, face);
                } else if now >= object.shuffle_end_ms.saturating_sub(500) {
                    let ratio = 1.0 - (object.shuffle_end_ms.saturating_sub(now) as f32 / 500.0);
                    object.pos = [
                        from[0] + (to[0] - from[0]) * ratio,
                        from[1],
                        from[2] + (to[2] - from[2]) * ratio,
                    ];
                }
            }
        }
    }

    fn advance_raid_trial_spins(
        &mut self,
        run: &mut TrialRun,
        participants: &[TrialParticipant],
        now: u64,
    ) {
        let elapsed = now.saturating_sub(run.ends_at_ms.saturating_sub(run.trial.window_ms));
        let previous_elapsed = elapsed.saturating_sub(TRIAL_TICK_MS);
        for index in 0..run.objects.len() {
            let Some(spin) = run.objects[index].spec.spin.clone() else {
                continue;
            };
            if run.objects[index].gone {
                continue;
            }
            let object = &mut run.objects[index];
            if elapsed < spin.warn_ms {
                let actor_uid = object.actor_uid;
                let pos = object.pos;
                let effects = spin.warn_effects.clone();
                for effect in effects {
                    if effect > 0 {
                        let notice = SkillEffectDisplayNotify {
                            source_id: actor_uid as i64,
                            master_id: actor_uid as i64,
                            target_id: actor_uid as i64,
                            effect_id: effect,
                            effect_type: 6,
                            target_pos: Some(Vec3 {
                                x: pos[0],
                                y: pos[1],
                                z: pos[2],
                            }),
                            angle: object.face,
                            skill_id: i64::from(run.trial.fail.skill),
                            ..Default::default()
                        };
                        self.broadcast_entity_at_instance(
                            run.scene,
                            run.instance_id,
                            aoi::Entity::Npc(actor_uid as i64),
                            pos,
                            0,
                            msg_id::SKILL_EFFECT_DISPLAY_NOTIFY,
                            &notice,
                        );
                    }
                }
                continue;
            }
            if !object.spin_started {
                object.spin_started = true;
                let duration = run.trial.window_ms.saturating_sub(spin.warn_ms).max(1);
                let turning = ContinueTurningInfo {
                    face: object.face,
                    server_time: now as i64,
                    angle_speed: object.spin_direction * spin.degrees * 1000.0 / duration as f32,
                    turn_duration: duration as i32,
                    ..Default::default()
                };
                let message = ContinueTurningChangeNtf {
                    uid: object.actor_uid as i64,
                    turning_info: Some(turning),
                };
                self.broadcast_entity_at_instance(
                    run.scene,
                    run.instance_id,
                    aoi::Entity::Npc(object.actor_uid as i64),
                    object.pos,
                    0,
                    31085,
                    &message,
                );
                let beam_effect = if spin.beam_effect > 0 {
                    Some((object.actor_uid, object.pos, spin.beam_effect))
                } else {
                    None
                };
                if let Some((actor_uid, pos, effect)) = beam_effect {
                    let notice = SkillEffectDisplayNotify {
                        source_id: actor_uid as i64,
                        master_id: actor_uid as i64,
                        target_id: actor_uid as i64,
                        effect_id: effect,
                        effect_type: 1,
                        target_pos: Some(Vec3 {
                            x: pos[0],
                            y: pos[1],
                            z: pos[2],
                        }),
                        skill_id: i64::from(run.trial.fail.skill),
                        ..Default::default()
                    };
                    self.broadcast_entity_at_instance(
                        run.scene,
                        run.instance_id,
                        aoi::Entity::Npc(actor_uid as i64),
                        pos,
                        0,
                        msg_id::SKILL_EFFECT_DISPLAY_NOTIFY,
                        &notice,
                    );
                }
            }
            let direction = object.spin_direction;
            let window = run.trial.window_ms.saturating_sub(spin.warn_ms).max(1);
            let prev_delta =
                direction * spin.degrees * previous_elapsed.saturating_sub(spin.warn_ms) as f32
                    / window as f32;
            let cur_delta = direction * spin.degrees * elapsed.saturating_sub(spin.warn_ms) as f32
                / window as f32;
            for participant in participants {
                if spin_beam_hit(
                    [object.pos[0], object.pos[2]],
                    object.face,
                    (prev_delta, cur_delta),
                    (spin.beams, spin.length, spin.width),
                    [participant.pos[0], participant.pos[2]],
                ) {
                    run.swept_role_ids.insert(participant.role_id);
                }
            }
        }
    }

    fn advance_raid_trial_links(
        &mut self,
        run: &mut TrialRun,
        participants: &[TrialParticipant],
        boss_uid: i64,
        now: u64,
    ) {
        let Some(link) = run.trial.link.as_ref().cloned() else {
            return;
        };
        for pair in &mut run.links {
            let (Some(a), Some(b)) = (
                participants
                    .iter()
                    .find(|participant| participant.role_id == pair.a),
                participants
                    .iter()
                    .find(|participant| participant.role_id == pair.b),
            ) else {
                continue;
            };
            if now < pair.again_ms || distance_xz(a.pos, b.pos) <= link.metres {
                continue;
            }
            pair.again_ms = now.saturating_add(link.again_ms.max(TRIAL_TICK_MS));
            pair.red_until_ms = now.saturating_add(link.stretched_ms);
            let midpoint = [
                (a.pos[0] + b.pos[0]) * 0.5,
                (a.pos[1] + b.pos[1]) * 0.5,
                (a.pos[2] + b.pos[2]) * 0.5,
            ];
            for target in [a, b] {
                let dx = midpoint[0] - target.pos[0];
                let dz = midpoint[2] - target.pos[2];
                let distance = dx.hypot(dz);
                let next = if distance > link.gap {
                    [
                        target.pos[0] + dx / distance * (distance - link.gap),
                        target.pos[1],
                        target.pos[2] + dz / distance * (distance - link.gap),
                    ]
                } else {
                    target.pos
                };
                run.events.push(RaidTrialEvent {
                    at_ms: now,
                    kind: RaidTrialEventKind::Pull,
                    target_id: target.session_id,
                    pos: next,
                });
            }
        }
        self.sync_raid_trial_tethers(run, boss_uid, now, &link);
    }

    fn sync_raid_trial_tethers(
        &mut self,
        run: &mut TrialRun,
        boss_uid: i64,
        now: u64,
        link: &TrialLink,
    ) {
        let mut lines = Vec::new();
        for object in &run.objects {
            if object.gone || object.spec.tether <= 0 {
                continue;
            }
            let uid = object.monster_uid.unwrap_or(object.actor_uid as i64);
            lines.extend([uid, uid, i64::from(object.spec.tether), boss_uid]);
        }
        for pair in &run.links {
            let red = now < pair.red_until_ms && link.stretched > 0;
            lines.extend([
                if red { -pair.a } else { pair.a },
                pair.b,
                i64::from(if red { link.stretched } else { link.line }),
                pair.a,
            ]);
        }
        if run.tether_lines.as_ref() == Some(&lines) {
            return;
        }
        let mut custom_data = self
            .monsters
            .get(&boss_uid)
            .map(|boss| boss.custom_data.clone())
            .unwrap_or_default();
        custom_data.retain(|data| data.id != 64);
        if !lines.is_empty() {
            custom_data.push(CustomData {
                id: 64,
                custom_param: Some(CustomParam {
                    tp: ro3_proto::romsg::custom_param::ParamType::ListLong as i32,
                    list_long_param: lines.clone(),
                    ..Default::default()
                }),
                ..Default::default()
            });
        }
        if let Some(boss) = self.monsters.get_mut(&boss_uid) {
            boss.custom_data = custom_data.clone();
        }
        self.broadcast_entity_at_instance(
            run.scene,
            run.instance_id,
            aoi::Entity::Monster(boss_uid),
            self.monsters
                .get(&boss_uid)
                .map_or([0.0; 3], |boss| boss.pos),
            0,
            scripted::CUSTOM_DATA_CHANGE,
            &CustomDataChange {
                entity_id: boss_uid,
                custom_datas: vec![CustomData {
                    id: 64,
                    custom_param: Some(CustomParam {
                        tp: ro3_proto::romsg::custom_param::ParamType::ListLong as i32,
                        list_long_param: lines.clone(),
                        ..Default::default()
                    }),
                    ..Default::default()
                }],
            },
        );
        run.tether_lines = Some(lines);
    }

    fn advance_raid_trial_fuses(
        &mut self,
        run: &mut TrialRun,
        participants: &[TrialParticipant],
        boss_uid: i64,
        now: u64,
    ) {
        let started = run.ends_at_ms.saturating_sub(run.trial.window_ms);
        for index in 0..run.objects.len() {
            let Some(fuse) = run.objects[index].spec.fuse.clone() else {
                continue;
            };
            if run.objects[index].gone || run.objects[index].fuse_marked || now < started {
                continue;
            }
            let mine = run
                .objects
                .iter()
                .enumerate()
                .filter(|(_, object)| {
                    object.spec_index == run.objects[index].spec_index && !object.gone
                })
                .map(|(index, _)| index)
                .collect::<Vec<_>>();
            let count = (fuse.count as usize).min(mine.len().saturating_sub(1));
            let mut rng = StdRng::seed_from_u64(
                run.ends_at_ms.saturating_sub(run.trial.window_ms) ^ run.objects[index].actor_uid,
            );
            let mut chosen = mine;
            chosen.shuffle(&mut rng);
            for object_index in chosen.into_iter().take(count) {
                let actor_uid = run.objects[object_index].actor_uid;
                run.objects[object_index].fuse_early = true;
                run.objects[object_index].fuse_early_due_ms =
                    Some(started.saturating_add(fuse.at_ms));
                if fuse.buff > 0 {
                    let mut actors = run.actors.clone();
                    let world_data = self.world_data.clone();
                    let resolver = scripted::LoopActorResolver {
                        world_data: world_data.as_ref(),
                        scene: run.scene,
                    };
                    let mut serial = self.buff_serial;
                    actors.apply_runtime_buff(
                        actor_uid,
                        fuse.buff,
                        &resolver,
                        self,
                        run.scene,
                        run.instance_id,
                        &mut serial,
                        now,
                    );
                    self.buff_serial = serial;
                    run.actors = actors;
                }
                if fuse.glow > 0 {
                    self.send_trial_object_effect(run, actor_uid, fuse.glow);
                }
            }
            for object_index in 0..run.objects.len() {
                if run.objects[object_index].spec_index != run.objects[index].spec_index
                    || run.objects[object_index].gone
                {
                    continue;
                }
                let actor_uid = run.objects[object_index].actor_uid;
                let has_buff = run
                    .actors
                    .buffs(actor_uid)
                    .is_some_and(|buffs| buffs.iter().any(|buff| buff.config_id == fuse.buff));
                let effect = if has_buff { fuse.early } else { fuse.late };
                self.send_trial_object_effect(run, actor_uid, effect);
                run.objects[object_index].fuse_marked = true;
            }
        }
        self.advance_raid_trial_fuse_hits(run, participants, boss_uid, now);
        let mut expired = Vec::new();
        for index in 0..run.objects.len() {
            let object = run.objects[index].clone();
            let Some(fuse) = object.spec.fuse.as_ref() else {
                continue;
            };
            if object.gone || now < started {
                continue;
            }
            if !object.fuse_marked {
                let has_buff = run
                    .actors
                    .buffs(object.actor_uid)
                    .is_some_and(|buffs| buffs.iter().any(|buff| buff.config_id == fuse.buff));
                let effect = if has_buff { fuse.early } else { fuse.late };
                self.send_trial_object_effect(run, object.actor_uid, effect);
                run.objects[index].fuse_marked = true;
            }
            let due = object
                .fuse_early_due_ms
                .unwrap_or_else(|| started.saturating_add(run.trial.window_ms));
            if now >= due {
                expired.push(object.actor_uid);
            }
        }
        for actor_uid in expired {
            self.remove_raid_trial_object(run, actor_uid, now);
        }
    }

    fn send_trial_object_effect(&self, run: &TrialRun, actor_uid: u64, effect: i32) {
        if effect <= 0 {
            return;
        }
        let Some(object) = run
            .objects
            .iter()
            .find(|object| object.actor_uid == actor_uid)
        else {
            return;
        };
        let notice = SkillEffectDisplayNotify {
            source_id: actor_uid as i64,
            master_id: actor_uid as i64,
            target_id: actor_uid as i64,
            effect_id: effect,
            target_pos: Some(Vec3 {
                x: object.pos[0],
                y: object.pos[1],
                z: object.pos[2],
            }),
            effect_type: 1,
            skill_id: i64::from(run.trial.fail.skill),
            ..Default::default()
        };
        self.broadcast_entity_at_instance(
            run.scene,
            run.instance_id,
            aoi::Entity::Monster(actor_uid as i64),
            object.pos,
            0,
            msg_id::SKILL_EFFECT_DISPLAY_NOTIFY,
            &notice,
        );
    }

    fn advance_raid_trial_charges(
        &mut self,
        run: &mut TrialRun,
        participants: &[TrialParticipant],
        boss_uid: i64,
        now: u64,
    ) {
        let Some(charge) = run.trial.charge.as_ref() else {
            return;
        };
        let Some(boss) = self.monsters.get(&boss_uid).cloned() else {
            return;
        };
        let started = run.ends_at_ms.saturating_sub(run.trial.window_ms);
        let marked = participants
            .iter()
            .filter(|participant| run.marked_role_ids.contains(&participant.role_id))
            .copied()
            .collect::<Vec<_>>();
        for (index, target) in marked.iter().enumerate() {
            let at_ms = charge.at_ms.saturating_add(index as u64 * charge.gap_ms);
            if now < started.saturating_add(at_ms) {
                continue;
            }
            let aim_ms = charge.aim_ms.saturating_add(index as u64 * charge.gap_ms);
            if run.charge_fired.contains(&target.role_id) {
                continue;
            }
            if now >= started.saturating_add(aim_ms) {
                run.charge_aims.entry(target.role_id).or_insert(target.pos);
            }
            let Some(aim) = run.charge_aims.get(&target.role_id).copied() else {
                continue;
            };
            let (ux, uz, stop) = charge_lane(
                &run.objects
                    .iter()
                    .filter(|object| !object.gone)
                    .collect::<Vec<_>>(),
                boss.pos,
                aim,
            );
            let map = self.world_data.map(run.scene);
            let nav = map.nav.as_deref();
            let lane = boss_skills::walkable_end(nav, boss.pos, ux * stop, uz * stop);
            let ran = distance_xz(boss.pos, lane);
            let face = facing_angle(boss.pos[0], boss.pos[2], aim[0], aim[2]);
            self.raid_trial_warning(
                boss_uid,
                *target,
                charge.warn_effect,
                charge.skill as i32,
                0.0,
                Some(&boss),
            );
            let caught = participants
                .iter()
                .filter(|participant| {
                    in_charge_lane(
                        boss.pos,
                        ux,
                        uz,
                        ran + 1.5 + 0.25,
                        run.trial.width,
                        participant.pos,
                    )
                })
                .copied()
                .collect::<Vec<_>>();
            run.swept_role_ids
                .extend(caught.iter().map(|participant| participant.role_id));
            run.charge_fired.insert(target.role_id);
            if !caught.is_empty() {
                self.apply_raid_trial_failure(boss_uid, &run.trial.fail, &caught, now, 1);
            }
            if ran >= 0.5 {
                self.broadcast_entity_at_instance(
                    run.scene,
                    run.instance_id,
                    aoi::Entity::Monster(boss_uid),
                    lane,
                    0,
                    msg_id::SKILL_START_MOVE,
                    &SkillStartMoveNotify {
                        entity_id: boss_uid as u64,
                        start_pos: Some(Vec3 {
                            x: boss.pos[0],
                            y: boss.pos[1],
                            z: boss.pos[2],
                        }),
                        end_pos: Some(Vec3 {
                            x: lane[0],
                            y: lane[1],
                            z: lane[2],
                        }),
                        skill_config_id: charge.skill as i32,
                        effect_id: 0,
                        move_type: 1,
                        start_timestamp_ms: now as i64,
                        face,
                        move_time_ms: 300,
                    },
                );
                if let Some(boss) = self.monsters.get_mut(&boss_uid) {
                    boss.pos = lane;
                    boss.face = face;
                    boss.moving = None;
                    boss.detour.active = false;
                    boss.detour.legs.clear();
                    boss.returning = false;
                }
            }
            self.broadcast_entity_at_instance(
                run.scene,
                run.instance_id,
                aoi::Entity::Monster(boss_uid),
                boss.pos,
                0,
                msg_id::MOVEMENT_CHANGE,
                &MovementChangeNtf {
                    uid: boss_uid,
                    movement_info: self.monsters.get(&boss_uid).and_then(|boss| {
                        crate::movement_at(
                            boss_uid,
                            boss.pos,
                            boss.face,
                            MovementTransitionType::MoveTransNormal,
                        )
                        .movement_info
                    }),
                    ..Default::default()
                },
            );
        }
    }

    fn send_game_to_trial_viewers<M: prost::Message>(
        &self,
        instance_id: i64,
        pos: [f32; 3],
        message_id: u32,
        message: &M,
    ) {
        for session_id in self.raid_trial_members(instance_id) {
            if let Some(role) = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
            {
                if distance_xz(role.pos, pos) <= aoi::VIEW_RADIUS {
                    self.send_game(session_id, message_id, message);
                }
            }
        }
    }

    fn raid_trial_pull(&mut self, run: &mut TrialRun, session_id: u64, pos: [f32; 3], now: u64) {
        if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            role.pos = pos;
        }
        let role_id = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
            .unwrap_or(0);
        self.broadcast_entity_at_instance(
            run.scene,
            run.instance_id,
            aoi::Entity::Role(role_id),
            pos,
            0,
            msg_id::MOVEMENT_CHANGE,
            &MovementChangeNtf {
                uid: role_id,
                movement_info: Some(MovementInfo {
                    pos: Some(Vec3 {
                        x: pos[0],
                        y: pos[1],
                        z: pos[2],
                    }),
                    server_time: now as i64,
                    move_type: MovementType::MoveTypeNone as i32,
                    ..Default::default()
                }),
                ..Default::default()
            },
        );
    }

    fn remove_raid_trial_object(&mut self, run: &mut TrialRun, actor_uid: u64, now: u64) {
        let Some(index) = run
            .objects
            .iter()
            .position(|object| object.actor_uid == actor_uid && !object.gone)
        else {
            return;
        };
        run.objects[index].gone = true;
        let _ = run
            .actors
            .remove_runtime_actor(actor_uid, self, run.scene, run.instance_id);
        let _ = now;
    }

    fn play_raid_trial_skill_at(
        &mut self,
        boss_uid: i64,
        skill: i32,
        target_pos: [f32; 3],
        face: f32,
        now: u64,
        duration_ms: i32,
    ) -> i64 {
        let Some(boss) = self.monsters.get(&boss_uid).cloned() else {
            return 0;
        };
        let scene = boss.scene;
        let instance_id = boss.instance_id;
        let pos = boss.pos;
        let effect_level = self
            .world_data
            .data()
            .row("SkillConfig", i64::from(skill))
            .map_or(0, |row| ro3_data::int(row, "_iSkillEffectLevel") as i32);
        let session_id = self.cast_serial.saturating_add(1);
        self.cast_serial = session_id;
        self.broadcast_entity_at_instance(
            scene,
            instance_id,
            aoi::Entity::Monster(boss_uid),
            pos,
            0,
            boss_skills::message_id_for_effect_level(effect_level),
            &UseInSkillInfo {
                src_id: boss_uid,
                skill_id: skill,
                target_id: boss_uid,
                target_pos: Some(Vec3 {
                    x: target_pos[0],
                    y: target_pos[1],
                    z: target_pos[2],
                }),
                face,
                session_id,
                skill_ms: duration_ms,
                start_time: now as i64,
                ..Default::default()
            },
        );
        session_id
    }

    fn interrupt_raid_trial_show(&mut self, boss_uid: i64, session_id: i64) {
        let Some(boss) = self.monsters.get(&boss_uid) else {
            return;
        };
        self.broadcast_entity_at_instance(
            boss.scene,
            boss.instance_id,
            aoi::Entity::Monster(boss_uid),
            boss.pos,
            0,
            msg_id::SKILL_END,
            &SkillEndNotify {
                src_id: boss_uid,
                session_id,
                r#type: ro3_proto::romsg::skill_end_notify::SkillEndType::Interrupted as i32,
                clear_effect: true,
                ..Default::default()
            },
        );
    }

    fn start_raid_trial_replay(
        &mut self,
        runtime: &mut RaidTrialRuntime,
        run: &TrialRun,
        boss_uid: i64,
        now: u64,
    ) {
        let Some(replay) = run.trial.replay.as_ref() else {
            return;
        };
        if run.recorded.is_empty() {
            return;
        }
        let step_ms = replay.step_ms.max(500);
        let next_at_ms = (1..=run.recorded.len())
            .map(|index| now.saturating_add(index as u64 * step_ms))
            .collect();
        for session_id in self.raid_trial_members(run.instance_id) {
            self.send_raid_trial_say(session_id, replay.tip);
        }
        let total_ms = (run.recorded.len() as u64).saturating_add(1) * step_ms;
        let show_session_id = self.play_raid_trial_skill_at(
            boss_uid,
            replay.show as i32,
            self.monsters
                .get(&boss_uid)
                .map_or([0.0; 3], |boss| boss.pos),
            self.monsters.get(&boss_uid).map_or(0.0, |boss| boss.face),
            now,
            total_ms.min(i32::MAX as u64) as i32,
        );
        runtime.replay = Some(TrialReplayRun {
            replay: replay.clone(),
            steps: run.recorded.clone(),
            next_at_ms,
            next_index: 0,
            hit_steps: Vec::new(),
            show_session_id,
        });
        if let Some(boss) = self.monsters.get_mut(&boss_uid) {
            boss.busy_until_ms = boss.busy_until_ms.max(now.saturating_add(total_ms));
        }
        runtime.quiet_until_ms = runtime
            .quiet_until_ms
            .max(now.saturating_add(total_ms + TRIAL_GAP_MS));
    }

    fn advance_raid_trial_replay(&mut self, boss_uid: i64, now: u64) {
        let Some(instance_id) = self.raid_trials.iter().find_map(|(instance_id, runtime)| {
            (runtime.boss_uid == boss_uid && runtime.replay.is_some()).then_some(*instance_id)
        }) else {
            return;
        };
        let Some(state) = self
            .raid_trials
            .get(&instance_id)
            .and_then(|runtime| runtime.replay.clone())
        else {
            return;
        };
        let replay = state.replay.clone();
        let mut state = state.clone();
        let mut hits = Vec::new();
        while state.next_index < state.next_at_ms.len() && now >= state.next_at_ms[state.next_index]
        {
            let step_index = state.steps[state.next_index];
            let step = replay.pool[step_index].clone();
            let boss = self
                .monsters
                .get(&boss_uid)
                .cloned()
                .expect("replay boss checked by caller");
            self.play_raid_trial_skill_at(
                boss_uid,
                step.skill as i32,
                boss.pos,
                boss.face,
                now,
                replay.step_ms.max(1000) as i32,
            );
            if step.warn_effect > 0 {
                for participant in self.raid_trial_participants(instance_id, boss.scene) {
                    self.raid_trial_warning(
                        boss_uid,
                        participant,
                        step.warn_effect,
                        step.skill as i32,
                        step.yaw_deg,
                        Some(&boss),
                    );
                }
            }
            let delay = if step.delay_ms > 0 {
                step.delay_ms
            } else {
                replay.step_ms / 2
            };
            state.hit_steps.push((
                state.next_at_ms[state.next_index].saturating_add(delay),
                step_index,
                boss.pos,
                boss.face,
            ));
            state.next_index += 1;
        }
        let mut pending = Vec::new();
        for (at, step, origin, face) in state.hit_steps.drain(..) {
            if at <= now {
                hits.push((step, origin, face));
            } else {
                pending.push((at, step, origin, face));
            }
        }
        state.hit_steps = pending;
        if state.next_index == state.steps.len() && state.hit_steps.is_empty() {
            let replay = self
                .raid_trials
                .get_mut(&instance_id)
                .and_then(|runtime| runtime.replay.take());
            if let Some(replay) = replay {
                self.interrupt_raid_trial_show(boss_uid, replay.show_session_id);
            }
            if let Some(runtime) = self.raid_trials.get_mut(&instance_id) {
                runtime.replay = None;
            }
        } else if let Some(runtime) = self.raid_trials.get_mut(&instance_id) {
            runtime.replay = Some(state);
        }
        let scene = self.monsters.get(&boss_uid).map_or(0, |boss| boss.scene);
        let template = self
            .monsters
            .get(&boss_uid)
            .map(|boss| boss.template.clone());
        let Some(template) = template else {
            return;
        };
        for (step, origin, face) in hits {
            let step = &replay.pool[step];
            if step.hp_percent == 0 {
                continue;
            }
            let caught = self
                .raid_trial_participants(instance_id, scene)
                .into_iter()
                .filter(|participant| in_replay_shape(step, origin, face, participant.pos))
                .collect::<Vec<_>>();
            self.cast_serial = self.cast_serial.saturating_add(1);
            for participant in caught {
                self.apply_monster_skill_hit_with_max_hp_basis_points(
                    boss_uid,
                    &template,
                    step.skill as i32,
                    participant.role_id,
                    self.cast_serial,
                    step.hp_percent.saturating_mul(100),
                    super::MonsterDebuffMode::Row,
                );
                if step.buff > 0
                    && self
                        .sessions
                        .get(&participant.session_id)
                        .and_then(|session| session.role.as_ref())
                        .is_some_and(|role| !role.dead)
                {
                    self.add_raid_trial_buff(
                        participant.session_id,
                        step.buff,
                        step.buff_ms.max(1000),
                        boss_uid,
                        now,
                    );
                }
            }
        }
    }

    fn clear_raid_trial_run(&mut self, run: &TrialRun, boss_uid: i64, now: u64) {
        if run.trial.link.is_some() || run.objects.iter().any(|object| object.spec.tether > 0) {
            let mut custom_data = self
                .monsters
                .get(&boss_uid)
                .map(|boss| boss.custom_data.clone())
                .unwrap_or_default();
            custom_data.retain(|data| data.id != 64);
            if let Some(boss) = self.monsters.get_mut(&boss_uid) {
                boss.custom_data = custom_data.clone();
            }
            if let Some(boss) = self.monsters.get(&boss_uid) {
                self.broadcast_entity_at_instance(
                    boss.scene,
                    boss.instance_id,
                    aoi::Entity::Monster(boss_uid),
                    boss.pos,
                    0,
                    scripted::CUSTOM_DATA_CHANGE,
                    &CustomDataChange {
                        entity_id: boss_uid,
                        custom_datas: vec![CustomData {
                            id: 64,
                            ..Default::default()
                        }],
                    },
                );
            }
        }
        if run.show_session_id > 0 {
            if let Some(boss) = self.monsters.get(&boss_uid) {
                let scene = boss.scene;
                let instance_id = boss.instance_id;
                let pos = boss.pos;
                self.broadcast_entity_at_instance(
                    scene,
                    instance_id,
                    aoi::Entity::Monster(boss_uid),
                    pos,
                    0,
                    msg_id::SKILL_END,
                    &SkillEndNotify {
                        src_id: boss_uid,
                        session_id: run.show_session_id,
                        r#type: ro3_proto::romsg::skill_end_notify::SkillEndType::Interrupted
                            as i32,
                        clear_effect: true,
                        interrupted_info: Some(SkillInterruptedInfo {
                            r#type:
                                ro3_proto::romsg::skill_interrupted_info::SkillInterruptType::State
                                    as i32,
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                );
            }
        }
        let mut actors = run.actors.clone();
        self.destroy_scripted_actors(run.scene, run.instance_id, &mut actors);
        let monster_uids = run
            .objects
            .iter()
            .filter_map(|object| object.monster_uid)
            .collect::<Vec<_>>();
        for uid in monster_uids {
            if let Some(unit) = self.monsters.get(&uid) {
                let scene = unit.scene;
                let instance_id = unit.instance_id;
                self.broadcast_entity_at_instance(
                    scene,
                    instance_id,
                    aoi::Entity::Monster(uid),
                    unit.pos,
                    0,
                    msg_id::SYNC_AOI_VIEW,
                    &scripted::actor_aoi_leave_data(vec![uid as u64]),
                );
            }
            self.monsters.remove(&uid);
            if let Some(units) = self.instance_monsters.get_mut(&run.instance_id) {
                units.remove(&uid);
            }
        }
        if run.trial.boss.hold {
            if let Some(unit) = self.monsters.get_mut(&boss_uid) {
                unit.busy_until_ms = now;
                unit.next_swing_ms = unit.next_swing_ms.min(now);
            }
        }
        if run.trial.boss.invulnerable {
            if let Some(boss) = self.monsters.get_mut(&boss_uid) {
                boss.invulnerable = false;
            }
        }
        if run.trial.charge.is_some() {
            if let Some(boss) = self.monsters.get_mut(&boss_uid) {
                boss.pos = boss.home;
            }
        }
        let mut removed = BTreeMap::<u64, Vec<i64>>::new();
        for session_id in self.raid_trial_members(run.instance_id) {
            let guids = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .map(|role| {
                    role.buffs
                        .iter()
                        .filter(|buff| {
                            let dealt = run
                                .assigned_buffs
                                .iter()
                                .chain(&run.marked_buffs)
                                .chain(&run.collected_buffs)
                                .chain(&run.carry_buffs)
                                .any(|(candidate, guid)| {
                                    *candidate == session_id && *guid == buff.guid
                                });
                            dealt
                                || (run.trial.assign && run.trial.colors.contains(&buff.config_id))
                                || run
                                    .trial
                                    .marks
                                    .as_ref()
                                    .is_some_and(|marks| marks.buff == buff.config_id)
                                || (run.trial.carry.buff > 0
                                    && run.trial.carry.buff == buff.config_id)
                        })
                        .map(|buff| buff.guid)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            if !guids.is_empty() {
                removed.entry(session_id).or_default().extend(guids);
            }
        }
        for (session_id, guids) in removed {
            let guids = guids
                .into_iter()
                .collect::<HashSet<_>>()
                .into_iter()
                .collect::<Vec<_>>();
            if let Some(role) = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())
            {
                role.buffs.retain(|buff| !guids.contains(&buff.guid));
            }
            self.publish_buff_removed(session_id, &guids);
            self.rebuild_player_properties(session_id);
            self.publish_player_stats(session_id, false);
        }
    }

    pub(crate) fn clear_raid_trials_for_instance(&mut self, instance_id: i64, now: u64) {
        let Some(mut runtime) = self.raid_trials.remove(&instance_id) else {
            return;
        };
        if let Some(run) = runtime.active.take() {
            self.clear_raid_trial_run(&run, runtime.boss_uid, now);
        }
        if let Some(replay) = runtime.replay.take() {
            if replay.show_session_id > 0 {
                self.interrupt_raid_trial_show(runtime.boss_uid, replay.show_session_id);
            }
        }
    }
}

fn judge_trial_at(
    run: &TrialRun,
    participants: &[TrialParticipant],
    boss_pos: [f32; 3],
) -> (Vec<TrialParticipant>, Vec<TrialParticipant>, bool) {
    let circles = trial_circle_positions(run);
    let spread_failing =
        spread_failing_role_ids(participants, &run.marked_role_ids, run.trial.radius);
    let objects = run
        .objects
        .iter()
        .filter(|object| !object.gone && !object.pickup)
        .collect::<Vec<_>>();
    let mut party_failed = match run.trial.rule.as_str() {
        "occupy" => objects.iter().any(|object| {
            !participants
                .iter()
                .any(|participant| object.area(&run.trial, participant.pos))
        }),
        "collect" | "compose" => !objects.is_empty(),
        "kill" => {
            let chosen = objects
                .iter()
                .filter(|object| object.chosen)
                .collect::<Vec<_>>();
            if chosen.is_empty() {
                !objects.is_empty()
            } else {
                chosen.iter().any(|object| !object.gone)
            }
        }
        "carry" => !run.objects.iter().all(|object| object.gone) || run.objects.is_empty(),
        "lure" => {
            !objects.is_empty()
                && !objects
                    .iter()
                    .any(|object| distance_xz(object.pos, boss_pos) <= run.trial.radius)
        }
        _ => false,
    };
    party_failed |= run.collided;
    let (passed, failing) = participants.iter().fold(
        (Vec::new(), Vec::new()),
        |(mut passed, mut failing), participant| {
            let failed = match run.trial.rule.as_str() {
                "stand" => !circles.iter().any(|pos| {
                    objects.iter().any(|object| {
                        distance_xz(*pos, object.pos) < 0.01
                            && distance_xz(*pos, participant.pos) <= run.trial.radius
                    })
                }),
                "avoid" => {
                    circles.iter().any(|pos| {
                        objects.iter().any(|object| {
                            let static_object = !object.spec.sweep
                                && object.spec.chase.is_none()
                                && object.spec.spin.is_none()
                                && object.spec.fuse.is_none()
                                && object.spec.burst.is_none();
                            static_object
                                && distance_xz(*pos, object.pos) < 0.01
                                && distance_xz(*pos, participant.pos) <= run.trial.radius
                        })
                    }) || run.swept_role_ids.contains(&participant.role_id)
                }
                "shelter" => !circles.iter().any(|cover| {
                    sheltered(
                        boss_pos,
                        *cover,
                        participant.pos,
                        run.trial.width,
                        run.trial.depth,
                    )
                }),
                "spread" => spread_failing.contains(&participant.role_id),
                "guard" => {
                    run.marked_role_ids.contains(&participant.role_id)
                        && !participants.iter().any(|guard| {
                            distance_xz(guard.pos, participant.pos) <= run.trial.radius
                                && run
                                    .carry_buffs
                                    .iter()
                                    .any(|(session_id, _)| *session_id == guard.session_id)
                        })
                }
                "charge" => run.swept_role_ids.contains(&participant.role_id),
                _ => true,
            };
            if failed {
                failing.push(*participant);
            } else {
                passed.push(*participant);
            }
            (passed, failing)
        },
    );
    (passed, failing, party_failed)
}

fn facing_offset(dx: f32, dz: f32, face: f32) -> Option<(f32, f32)> {
    let angle = face.to_radians();
    let sin = angle.sin();
    let cos = angle.cos();
    let forward = dx * sin + dz * cos;
    let side = dx * cos - dz * sin;
    [dx, dz, forward, side]
        .iter()
        .all(|value| value.is_finite())
        .then_some((forward, side))
}

fn raid_trial_move_message(
    actor_uid: u64,
    pos: [f32; 3],
    face: f32,
    speed: f32,
    now: u64,
    duration_ms: u64,
) -> MovementChangeNtf {
    MovementChangeNtf {
        uid: actor_uid as i64,
        trans_type: MovementTransitionType::MoveTransNormal as i32,
        movement_info: Some(MovementInfo {
            pos: Some(Vec3 {
                x: pos[0],
                y: pos[1],
                z: pos[2],
            }),
            server_time: now as i64,
            move_duration: duration_ms as i32,
            face,
            move_type: MovementType::MoveTypeWalk as i32,
            movement_walk: Some(MovementWalk {
                dir: face,
                speed,
                end_height: pos[1],
                ..Default::default()
            }),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn facing_angle(from_x: f32, from_z: f32, to_x: f32, to_z: f32) -> f32 {
    (to_x - from_x).atan2(to_z - from_z).to_degrees()
}

fn object_position(pos: [f32; 3], face: f32, travelled: f32) -> [f32; 3] {
    let angle = face.to_radians();
    [
        pos[0] + angle.sin() * travelled,
        pos[1],
        pos[2] + angle.cos() * travelled,
    ]
}

fn closest_approach(a0: [f32; 3], a1: [f32; 3], b0: [f32; 3], b1: [f32; 3]) -> (f32, f32) {
    let px = a0[0] - b0[0];
    let pz = a0[2] - b0[2];
    let vx = (a1[0] - a0[0]) - (b1[0] - b0[0]);
    let vz = (a1[2] - a0[2]) - (b1[2] - b0[2]);
    let vv = vx * vx + vz * vz;
    let time = if vv > 1e-6 {
        (-(px * vx + pz * vz) / vv).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let dx = px + vx * time;
    let dz = pz + vz * time;
    (dx * dx + dz * dz, time)
}

fn object_in_area(
    pos: [f32; 3],
    face: f32,
    travelled: f32,
    lane: Option<(f32, f32)>,
    sweep: bool,
    radius: f32,
    target: [f32; 3],
) -> bool {
    let dx = target[0] - pos[0];
    let dz = target[2] - pos[2];
    let Some(lane) = lane else {
        return dx * dx + dz * dz <= radius * radius;
    };
    let Some((forward, side)) = facing_offset(dx, dz, face) else {
        return false;
    };
    if side.abs() > lane.1 * 0.5 {
        return false;
    }
    if sweep {
        (forward - travelled).abs() <= lane.1 * 0.5
    } else {
        forward >= -lane.1 * 0.5 && forward <= lane.0
    }
}

fn segment_hits_square(a: [f32; 2], b: [f32; 2], half: f32) -> bool {
    let mut start: f32 = 0.0;
    let mut end: f32 = 1.0;
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    for (p, q) in [
        (-dx, a[0] + half),
        (dx, half - a[0]),
        (-dy, a[1] + half),
        (dy, half - a[1]),
    ] {
        if p == 0.0 {
            if q < 0.0 {
                return false;
            }
            continue;
        }
        let ratio = q / p;
        if p < 0.0 {
            start = start.max(ratio);
        } else {
            end = end.min(ratio);
        }
        if start > end {
            return false;
        }
    }
    true
}

fn normalize_angle(angle: f32) -> f32 {
    ((angle % 360.0) + 360.0) % 360.0
}

fn wrap180(angle: f32) -> f32 {
    let normalized = normalize_angle(angle);
    if normalized > 180.0 {
        normalized - 360.0
    } else {
        normalized
    }
}

fn spin_beam_hit(
    origin: [f32; 2],
    start_face: f32,
    sweep: (f32, f32),
    beam: (u32, f32, f32),
    pos: [f32; 2],
) -> bool {
    let [ox, oz] = origin;
    let [px, pz] = pos;
    let (prev_delta, cur_delta) = sweep;
    let (beams, length, width) = beam;
    if beams == 0 || length <= 0.0 || width <= 0.0 {
        return false;
    }
    let dx = px - ox;
    let dz = pz - oz;
    let distance_sq = dx * dx + dz * dz;
    if distance_sq > length * length {
        return false;
    }
    let half_width = width * 0.5;
    if distance_sq <= half_width * half_width {
        return true;
    }
    let distance = distance_sq.sqrt();
    let target_angle = dx.atan2(dz).to_degrees();
    let half_angle = (half_width / distance).clamp(0.0, 1.0).asin().to_degrees();
    let step = 360.0 / beams as f32;
    let sweep = cur_delta - prev_delta;
    let low = sweep.min(0.0) - half_angle;
    let high = sweep.max(0.0) + half_angle;
    (0..beams).any(|index| {
        let relative = wrap180(target_angle - (start_face + index as f32 * step + prev_delta));
        (low..=high).contains(&relative)
            || (low..=high).contains(&(relative + 360.0))
            || (low..=high).contains(&(relative - 360.0))
    })
}

fn charge_lane(objects: &[&TrialObjectRun], boss: [f32; 3], target: [f32; 3]) -> (f32, f32, f32) {
    let dx = target[0] - boss[0];
    let dz = target[2] - boss[2];
    let distance = dx.hypot(dz);
    if distance < 0.5 {
        return (0.0, 0.0, 0.0);
    }
    let ux = dx / distance;
    let uz = dz / distance;
    let mut stop = (distance.min(100.0) - 1.5).max(0.0);
    for object in objects {
        let ox = object.pos[0] - boss[0];
        let oz = object.pos[2] - boss[2];
        let along = ox * ux + oz * uz;
        let across = (ox * uz - oz * ux).abs();
        if along > 0.0 && along - 1.5 < stop + 1.5 && across <= 1.5 {
            stop = stop.min((along - 3.0).max(0.0));
        }
    }
    (ux, uz, stop)
}

fn in_charge_lane(boss: [f32; 3], ux: f32, uz: f32, reach: f32, width: f32, pos: [f32; 3]) -> bool {
    let dx = pos[0] - boss[0];
    let dz = pos[2] - boss[2];
    let along = dx * ux + dz * uz;
    along >= 0.0 && along <= reach && (dx * uz - dz * ux).abs() <= width * 0.5
}

fn in_replay_shape(step: &TrialReplayStep, origin: [f32; 3], face: f32, pos: [f32; 3]) -> bool {
    let pos = [pos[0] - origin[0], pos[1] - origin[1], pos[2] - origin[2]];
    match step.shape.as_str() {
        "rect" => {
            facing_offset(pos[0], pos[2], face + step.yaw_deg).is_some_and(|(forward, side)| {
                forward >= -step.inner_radius
                    && forward <= step.radius
                    && side.abs() <= step.width * 0.5
            })
        }
        "ring" => {
            let distance_sq = pos[0] * pos[0] + pos[2] * pos[2];
            distance_sq >= step.inner_radius * step.inner_radius
                && distance_sq <= step.radius * step.radius
        }
        _ => {
            let distance_sq = pos[0] * pos[0] + pos[2] * pos[2];
            distance_sq >= step.inner_radius * step.inner_radius
                && distance_sq <= step.radius * step.radius
        }
    }
}

fn event_pull(participant: &TrialParticipant, face: f32, distance: f32) -> [f32; 3] {
    let angle = face.to_radians();
    [
        participant.pos[0] + angle.sin() * distance,
        participant.pos[1],
        participant.pos[2] + angle.cos() * distance,
    ]
}

fn sheltered(
    boss_pos: [f32; 3],
    cover_pos: [f32; 3],
    pos: [f32; 3],
    width: f32,
    depth: f32,
) -> bool {
    let vx = cover_pos[0] - boss_pos[0];
    let vz = cover_pos[2] - boss_pos[2];
    let distance = vx.hypot(vz);
    if distance < 0.5 {
        return false;
    }
    let ux = vx / distance;
    let uz = vz / distance;
    let wx = pos[0] - boss_pos[0];
    let wz = pos[2] - boss_pos[2];
    let along = wx * ux + wz * uz;
    let across = (wx * uz - wz * ux).abs();
    along >= distance && along <= distance + depth && across <= width
}

fn spread_failing_role_ids(
    participants: &[TrialParticipant],
    marked_role_ids: &HashSet<i64>,
    radius: f32,
) -> HashSet<i64> {
    let mut failing = HashSet::new();
    for marked in participants
        .iter()
        .filter(|participant| marked_role_ids.contains(&participant.role_id))
    {
        for other in participants {
            if other.role_id != marked.role_id && distance_xz(marked.pos, other.pos) <= radius {
                failing.insert(marked.role_id);
                failing.insert(other.role_id);
            }
        }
    }
    failing
}

fn valid_buff(data: &ro3_data::GameData, buff: i32) -> bool {
    data.row("BuffConfig", i64::from(buff))
        .is_some_and(|row| ro3_data::int(row, "_iBuffID") > 0)
}

pub(crate) fn exclude_trial_skills(
    book: std::sync::Arc<ro3_data::boss_skills::BossSkillBook>,
    npc: i32,
) -> std::sync::Arc<ro3_data::boss_skills::BossSkillBook> {
    let excluded = RaidTrialCatalog::trial_skills(npc);
    if excluded.is_empty() {
        return book;
    }
    let mut book = book;
    std::sync::Arc::make_mut(&mut book)
        .skills
        .retain(|skill| !excluded.contains(&skill.id));
    book
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use prost::Message;
    use ro3_data::boss_skills::{BossSkill, BossSkillArea, BossSkillBook};
    use ro3_proto::romsg::SkillHitInfo;
    use serde_json::json;
    use tokio::sync::mpsc;

    use super::*;
    use crate::tests::{chat_outputs, dungeon_progress_state, TestRoot};
    use crate::{attr, set_or_add_property, WorldData};

    const INSTANCE: i64 = 9008;
    const SCENE: i64 = 20222;
    const BOSS: i32 = 14740100;
    const CIRCLE: i32 = 14740002;
    const SHOW: i32 = 14744200;
    const FAIL: i32 = 14740500;
    const SUCCESS: i32 = 14742501;

    fn write_json(root: &std::path::Path, name: &str, value: serde_json::Value) {
        std::fs::write(
            root.join("data/config").join(name),
            serde_json::to_vec(&value).unwrap(),
        )
        .unwrap();
    }

    fn npc_rows(boss: i32, triggers: &[i32]) -> serde_json::Value {
        let mut rows = json!({
            "7010001": {"_iID":7010001,"_iNPCType":2,"_kName":[1],"_iCamp":1,"_iInteractID":[8,9]}
        });
        rows[boss.to_string()] = json!({
            "_iID": boss,
            "_iNPCType": 1,
            "_iNPCSubType": 3,
            "_iLevel": 80,
            "_iAttribute": 9002,
            "_iAI": 20000001,
            "_iCamp": 2,
            "_iElement": 3,
            "_iRace": 1,
            "_iSize": 1,
            "_iSpeed": 0,
            "_kSkills": [600101]
        });
        for trigger in triggers {
            rows[trigger.to_string()] = json!({
                "_iID": trigger,
                "_iNPCType": 4,
                "_iLevel": 1,
                "_iCamp": 1
            });
        }

        rows
    }

    fn skill_rows(ids: &[i32]) -> serde_json::Value {
        let mut rows = json!({
            "600101": {"_iID":600101,"_iBasicType":1,"_iIsNormalAtk":1,"_iDmgType":1,"_iRangeType":1,"_iRelease":1,"_iDistanceMax":300,"_iSkillID":600101,"_iActionTime":500,"_iCD":1500,"_kDamageParam1":[100]}
        });
        for id in ids {
            if *id > 0 {
                rows[id.to_string()] = json!({
                    "_iID": id,
                    "_iBasicType": 1,
                    "_iDmgType": 1,
                    "_iRangeType": 1,
                    "_iRelease": 1,
                    "_iDistanceMax": 100,
                    "_iSkillID": id,
                    "_iActionTime": 500,
                    "_iCD": 999999,
                    "_iScriptShow": 1,
                    "_iSkillEffectLevel": 0,
                    "_kDamageParam1": [0]
                });
            }
        }
        rows
    }

    fn buff_rows(ids: &[i32]) -> serde_json::Value {
        let mut rows = serde_json::Map::new();
        for id in ids {
            rows.insert(
                id.to_string(),
                json!({"_iID":id,"_iBuffID":id,"_iTime":30000,"_iStackType":0}),
            );
        }
        serde_json::Value::Object(rows)
    }

    fn chat_rows(ids: &[i32]) -> serde_json::Value {
        let mut rows = serde_json::Map::new();
        for id in ids {
            rows.insert(id.to_string(), json!({"_iID":id,"_iTime":4000}));
        }
        serde_json::Value::Object(rows)
    }

    async fn trial_state_for(
        boss_npc: i32,
        triggers: &[i32],
        skills: &[i32],
        buffs: &[i32],
        chats: &[i32],
        extra_points: &[(i64, [f32; 3])],
    ) -> (LoopState, mpsc::Receiver<ro3_net::Outbound>, TestRoot, i64) {
        let (mut state, mut rx, cleanup) = dungeon_progress_state().await;
        let root = cleanup.0.clone();
        write_json(&root, "NPCConfig.json", npc_rows(boss_npc, triggers));
        write_json(
            &root,
            "AttriMonsterConfig.json",
            json!({"9002":{"_iID":9002,"_kAttri":[[101,100000],[102,1000],[103,100],[104,100],[105,50],[106,50],[109,100],[110,50],[111,0],[112,0],[113,0],[116,0]]}}),
        );
        write_json(
            &root,
            "AIConfig.json",
            json!({"20000001":{"_iID":20000001,"_iRoamDis":0,"_iRoamTime":2000,"_iViewRange":800,"_iChaseDistance":1800}}),
        );
        write_json(&root, "SkillConfig.json", skill_rows(skills));
        write_json(&root, "BuffConfig.json", buff_rows(buffs));
        write_json(&root, "ChatConfig.json", chat_rows(chats));
        let map_path = root.join("data/sceneeditor/map_b.json");
        let mut map: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&map_path).unwrap()).unwrap();
        map["m_kAllPoints"]["1"] = json!({
            "position": {"x":400.0,"y":0.0,"z":500.0},
            "direction": 0.0
        });
        for point in 601..=623 {
            map["m_kAllPoints"][point.to_string()] = json!({
                "position": {"x":401.0 + ((point - 601) % 8) as f64 * 10.0,"y":0.0,"z":501.0 + ((point - 601) / 8) as f64 * 10.0},
                "direction": 0.0
            });
        }
        for (point, pos) in extra_points {
            map["m_kAllPoints"][point.to_string()] = json!({
                "position": {"x":pos[0],"y":pos[1],"z":pos[2]},
                "direction": 0.0
            });
        }
        std::fs::write(map_path, serde_json::to_vec(&map).unwrap()).unwrap();
        state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
            root.join("data"),
        ))));
        state.monster_templates.clear();
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        {
            let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
            role.scene = SCENE;
            role.row.scene_entry = SCENE;
            role.instance_id = INSTANCE;
            role.pos = [400.0, 0.0, 500.0];
            role.face = 90.0;
            role.scene_loading = false;
            role.dead = false;
            role.hp = 1_000;
            set_or_add_property(&mut role.properties, attr::MAX_HP, 1_000);
            set_or_add_property(&mut role.properties, attr::HP, 1_000);
        }
        state.role_owner.insert(role_id, 1);
        state.live_transports.insert(1);
        state.join_scene(1);
        let _ = chat_outputs(&mut rx);
        let template =
            ro3_data::MonsterTemplate::resolve(state.world_data.data(), boss_npc).unwrap();
        let boss = state.spawn_monster(
            SCENE,
            INSTANCE,
            template,
            ro3_data::SpawnPoint {
                id: 1,
                x: 400.0,
                y: 0.0,
                z: 500.0,
                face: 0.0,
                config_id: boss_npc,
            },
            -1,
            0,
        );
        state.monsters.get_mut(&boss.uid).unwrap().target = Some(role_id);
        state.start_raid_trials_for_boss(INSTANCE, SCENE, boss.uid, boss_npc);
        state.sync_aoi(1, false);
        let _ = chat_outputs(&mut rx);
        (state, rx, cleanup, boss.uid)
    }

    async fn trial_state() -> (LoopState, mpsc::Receiver<ro3_net::Outbound>, TestRoot, i64) {
        trial_state_for(
            BOSS,
            &[CIRCLE],
            &[SHOW, FAIL],
            &[SUCCESS],
            &[4618, 4611, 4616, 4615],
            &[],
        )
        .await
    }

    async fn maya_state() -> (LoopState, mpsc::Receiver<ro3_net::Outbound>, TestRoot, i64) {
        let (mut state, rx, cleanup, boss_uid) =
            trial_state_for(4340005, &[4340015], &[4342301], &[4340301], &[], &[]).await;
        state
            .raid_trials
            .get_mut(&INSTANCE)
            .unwrap()
            .script
            .trials
            .retain(|trial| trial.name == "Petrify Mist");
        state
            .raid_trials
            .get_mut(&INSTANCE)
            .unwrap()
            .next_due_ms
            .truncate(1);
        (state, rx, cleanup, boss_uid)
    }

    async fn osiris_state() -> (LoopState, mpsc::Receiver<ro3_net::Outbound>, TestRoot, i64) {
        let (mut state, rx, cleanup, boss_uid) =
            trial_state_for(4360004, &[4360008], &[4361701], &[], &[5004], &[]).await;
        state
            .raid_trials
            .get_mut(&INSTANCE)
            .unwrap()
            .script
            .trials
            .retain(|trial| trial.name == "Astral Shift");
        state
            .raid_trials
            .get_mut(&INSTANCE)
            .unwrap()
            .next_due_ms
            .truncate(1);
        (state, rx, cleanup, boss_uid)
    }

    async fn orc_hero_state() -> (LoopState, mpsc::Receiver<ro3_net::Outbound>, TestRoot, i64) {
        trial_state_for(43100003, &[], &[4310901], &[4311601], &[], &[]).await
    }

    async fn orc_hero_blade_state() -> (LoopState, mpsc::Receiver<ro3_net::Outbound>, TestRoot, i64)
    {
        let (mut state, rx, cleanup, boss_uid) = orc_hero_state().await;
        state
            .raid_trials
            .get_mut(&INSTANCE)
            .unwrap()
            .script
            .trials
            .retain(|trial| trial.name == "Blade Deflection");
        state
            .raid_trials
            .get_mut(&INSTANCE)
            .unwrap()
            .next_due_ms
            .truncate(1);
        let _ = boss_uid;
        (state, rx, cleanup, boss_uid)
    }

    async fn baphomet_state() -> (LoopState, mpsc::Receiver<ro3_net::Outbound>, TestRoot, i64) {
        let (mut state, rx, cleanup, boss_uid) = trial_state_for(
            4390000,
            &[4390004],
            &[4393301, 4392501],
            &[],
            &[4314472, 4314475],
            &[
                (29, [400.0, 0.0, 520.0]),
                (30, [420.0, 0.0, 520.0]),
                (31, [440.0, 0.0, 520.0]),
                (32, [440.0, 0.0, 500.0]),
                (33, [420.0, 0.0, 480.0]),
                (34, [400.0, 0.0, 480.0]),
            ],
        )
        .await;
        state
            .raid_trials
            .get_mut(&INSTANCE)
            .unwrap()
            .script
            .trials
            .truncate(2);
        state
            .raid_trials
            .get_mut(&INSTANCE)
            .unwrap()
            .next_due_ms
            .truncate(2);
        (state, rx, cleanup, boss_uid)
    }

    async fn named_trial_state(
        boss: i32,
        name: &str,
        skills: &[i32],
        buffs: &[i32],
        chats: &[i32],
        points: &[(i64, [f32; 3])],
    ) -> (LoopState, mpsc::Receiver<ro3_net::Outbound>, TestRoot, i64) {
        let script = RaidTrialCatalog::load().for_boss(boss).unwrap();
        let required = script
            .trials
            .iter()
            .find(|trial| trial.name == name)
            .unwrap();
        let npcs = script
            .trials
            .iter()
            .flat_map(|trial| trial.objects.iter())
            .flat_map(|object| object.npc.iter().copied())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let (mut state, rx, cleanup, boss_uid) =
            trial_state_for(boss, &npcs, skills, buffs, chats, points).await;
        assert!(required
            .objects
            .iter()
            .all(|object| object.at.points.iter().all(|point| state
                .world_data
                .map(SCENE)
                .points
                .contains_key(point))));
        let runtime = state.raid_trials.get_mut(&INSTANCE).unwrap();
        let index = runtime
            .script
            .trials
            .iter()
            .position(|trial| trial.name == name)
            .unwrap();
        runtime.script.trials = vec![runtime.script.trials[index].clone()];
        if runtime.script.trials[0].start.first_ms == 0 {
            runtime.script.trials[0].start.first_ms = 25_000;
        }
        runtime.next_due_ms = vec![u64::MAX];
        runtime.engaged_at_ms = 0;
        runtime.next_tick_ms = 0;
        (state, rx, cleanup, boss_uid)
    }

    fn attach_trial_participants(state: &mut LoopState) {
        let first = state.sessions[&1].role.as_ref().unwrap().clone();
        for session_id in 2_u64..=4 {
            let mut role = first.clone();
            role.row.id = 100_000_000 + i64::try_from(session_id).unwrap();
            role.row.name = format!("Trial{}", role.row.id);
            role.checkpoint.id = role.row.id;
            role.last_save = std::time::Instant::now();
            role.pos = [400.0 + (session_id as f32 - 1.0) * 2.0, 0.0, 500.0];
            let (tx, _rx) = mpsc::channel(32);
            state.sessions.insert(
                session_id,
                crate::Session {
                    id: session_id,
                    account: format!("trial-{session_id}"),
                    channel: ro3_net::ChannelHandle::test_channel(tx),
                    self_pending: false,
                    reload_generation: None,
                    deferred: std::cell::RefCell::new(crate::DeferredGame::default()),
                    stage: crate::Stage::InWorld,
                    role: Some(role.clone()),
                    settings: None,
                    sync_versions: HashMap::new(),
                    view_limit: aoi::MAX_VIEW,
                    name_board_limit: 1000,
                    name_board_snapshot: std::cell::RefCell::new(Vec::new()),
                    initial_ready: false,
                    interrupted_casts: Vec::new(),
                    unit_team_id: 0,
                },
            );
            state.role_owner.insert(role.row.id, session_id);
            state.live_transports.insert(session_id);
            state.join_scene(session_id);
        }
    }

    fn start_at(state: &mut LoopState, now: u64) {
        start_first_at(state, now, 25_000);
    }

    fn start_first_at(state: &mut LoopState, now: u64, first_ms: u64) {
        state.tick_raid_trials(now);
        state.tick_raid_trials(now.saturating_add(first_ms));
    }

    fn active_run(state: &LoopState) -> &TrialRun {
        state.raid_trials[&INSTANCE].active.as_ref().unwrap()
    }

    fn book_skill(id: i64) -> BossSkill {
        BossSkill {
            id,
            logic: String::new(),
            cd_ms: 0,
            chant_ms: 0,
            action_ms: 0,
            public_cd_ms: 0,
            from_phase: 0,
            to_phase: 0,
            once: false,
            area: BossSkillArea::Target,
            radius_m: 0.0,
            reach_m: 0.0,
            damages: false,
            hits_players: false,
            self_buffs: Vec::new(),
            hostile_buffs: Vec::new(),
            summon_npc: 0,
            summon_count: 0,
            summon_life_ms: 0,
            summon_blast: 0,
            ground_npc: 0,
            ground_life_ms: 0,
            ground_blast: 0,
            hit_ms: Vec::new(),
            ground_warnings: Vec::new(),
            hit_rings: Vec::new(),
            charge_effect: 0,
            charge_ms: 0,
            push_effect: 0,
            push_ms: 0,
            push_distance: 0.0,
        }
    }

    #[test]
    fn catalog_loads_all_upstream_scripts_and_excludes_owned_skills() {
        let document: RaidDocument =
            serde_json::from_str(include_str!("raid_trials.json")).unwrap();
        for (key, script) in &document.raids {
            for trial in &script.trials {
                assert!(
                    valid_trial(trial),
                    "invalid supported trial {key}: {}",
                    trial.name
                );
            }
        }
        let catalog = RaidTrialCatalog::load();
        assert_eq!(document.raids.len(), 16);
        assert_eq!(
            document
                .raids
                .values()
                .map(|script| script.trials.len())
                .sum::<usize>(),
            50
        );
        assert_eq!(
            document
                .raids
                .values()
                .flat_map(|script| &script.trials)
                .map(|trial| trial.rule.as_str())
                .collect::<std::collections::BTreeSet<_>>(),
            std::collections::BTreeSet::from([
                "stand", "avoid", "shelter", "spread", "guard", "occupy", "collect", "kill",
                "carry", "lure", "compose", "charge"
            ])
        );
        for (boss, expected) in [
            (14740100, 1),
            (4340005, 4),
            (4360004, 2),
            (4370000, 4),
            (43100003, 3),
            (4390000, 6),
            (14720026, 3),
            (14761100, 4),
            (14780007, 3),
            (43200006, 2),
            (4380000, 4),
            (4300001, 2),
            (4330001, 4),
        ] {
            let script = catalog.for_boss(boss).unwrap();
            assert_eq!(
                script.trials.len(),
                expected,
                "unexpected trial count for boss {boss}"
            );
        }
        assert_eq!(
            RaidTrialCatalog::trial_skills(BOSS),
            HashSet::from([i64::from(SHOW), i64::from(FAIL)])
        );
        let book = Arc::new(BossSkillBook {
            family: "test".into(),
            skills: vec![book_skill(i64::from(SHOW)), book_skill(600101)],
            phases: 1,
            phase_hp_bp: Vec::new(),
        });
        let filtered = exclude_trial_skills(book, BOSS);
        assert_eq!(
            filtered
                .skills
                .iter()
                .map(|skill| skill.id)
                .collect::<Vec<_>>(),
            vec![600101]
        );
        assert_eq!(
            RaidTrialCatalog::trial_skills(4340005),
            HashSet::from([4342301, 4343401, 4342601, 4340601])
        );
        assert_eq!(
            RaidTrialCatalog::trial_skills(4390000),
            HashSet::from([4393301, 4392501, 4391901, 4391601, 4392801])
        );
    }

    #[test]
    fn catalog_rejects_unsupported_rules_and_duplicate_bosses() {
        let mut document: RaidDocument =
            serde_json::from_str(include_str!("raid_trials.json")).unwrap();
        document.raids.get_mut("nasha").unwrap().trials[0].rule = "unknown".into();
        assert!(RaidTrialCatalog::from_document(&document).is_none());

        let mut document: RaidDocument =
            serde_json::from_str(include_str!("raid_trials.json")).unwrap();
        let duplicate = document.raids["nasha"].clone();
        document.raids.insert("duplicate".into(), duplicate);
        assert!(RaidTrialCatalog::from_document(&document).is_none());
    }

    #[test]
    fn shelter_geometry_matches_the_upstream_shadow() {
        let boss = [400.0, 0.0, 500.0];
        let cover = [400.0, 0.0, 520.0];
        assert!(sheltered(boss, cover, [400.0, 0.0, 523.0], 2.0, 6.0));
        assert!(sheltered(boss, cover, [402.0, 0.0, 523.0], 2.0, 6.0));
        assert!(!sheltered(boss, cover, [402.1, 0.0, 523.0], 2.0, 6.0));
        assert!(!sheltered(boss, cover, [400.0, 0.0, 510.0], 2.0, 6.0));
        assert!(!sheltered(boss, cover, [400.0, 0.0, 527.0], 2.0, 6.0));
        assert!(!sheltered(boss, boss, [400.0, 0.0, 501.0], 2.0, 6.0));
    }

    #[test]
    fn spread_marks_nearby_players_once() {
        let participants = vec![
            TrialParticipant {
                session_id: 1,
                role_id: 11,
                pos: [0.0, 0.0, 0.0],
                face: 0.0,
            },
            TrialParticipant {
                session_id: 2,
                role_id: 12,
                pos: [4.0, 0.0, 0.0],
                face: 0.0,
            },
            TrialParticipant {
                session_id: 3,
                role_id: 13,
                pos: [8.0, 0.0, 0.0],
                face: 0.0,
            },
            TrialParticipant {
                session_id: 4,
                role_id: 14,
                pos: [30.0, 0.0, 0.0],
                face: 0.0,
            },
        ];
        assert_eq!(
            spread_failing_role_ids(&participants, &HashSet::from([11, 12]), 5.0),
            HashSet::from([11, 12, 13])
        );
        assert_eq!(
            spread_failing_role_ids(&participants, &HashSet::from([14]), 5.0),
            HashSet::new()
        );
    }

    #[tokio::test]
    async fn dance_test_places_trigger_circles_and_holds_the_boss_with_countdown_tips() {
        let (mut state, mut rx, _cleanup, boss_uid) = trial_state().await;
        start_at(&mut state, 1_000);
        let run = active_run(&state);
        assert_eq!(run.actors.active().len(), 1);
        let actor = run.actors.active()[0].clone();
        assert_eq!(actor.kind, scripted::ActorKind::Trigger);
        assert_eq!(actor.kind.entity_type(), 4);
        assert_eq!(state.monsters[&boss_uid].busy_until_ms, 41_000);
        let frames = chat_outputs(&mut rx);
        let tips = frames
            .iter()
            .filter(|(id, _)| *id == scripted::SYSTEM_BOARD_CAST_MSG)
            .map(|(_, body)| SystemBoardCastMsgNtf::decode(body.as_slice()).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            tips.iter().map(|tip| tip.chat_id).collect::<Vec<_>>(),
            vec![4618, 4611]
        );
        assert_eq!(tips[1].param_list[&1].params, vec!["15"]);
        assert!(frames.iter().any(|(id, body)| {
            *id == msg_id::USE_IN_SKILL
                && UseInSkillInfo::decode(body.as_slice())
                    .map(|show| {
                        show.src_id == boss_uid && show.skill_id == SHOW && show.skill_ms == 15_000
                    })
                    .unwrap_or(false)
        }));
        let base = state
            .raid_trial_entity(SCENE, INSTANCE, aoi::Entity::Npc(actor.uid as i64), 26_000)
            .unwrap();
        assert_eq!(base.entity_type, 4);
        assert_eq!(base.entity_template_id, CIRCLE as u64);
    }

    #[tokio::test]
    async fn dancer_inside_a_circle_gets_perfect_state_and_the_circle_is_cleaned_up() {
        let (mut state, mut rx, _cleanup, boss_uid) = trial_state().await;
        start_at(&mut state, 1_000);
        let circle = active_run(&state)
            .actors
            .placement(active_run(&state).actors.active()[0].uid)
            .unwrap()
            .pos;
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = circle;
        let _ = chat_outputs(&mut rx);
        state.tick_raid_trials(41_000);
        let role = state.sessions[&1].role.as_ref().unwrap();
        assert_eq!(role.hp, crate::property_value(&role.properties, attr::HP));
        assert!(role.buffs.iter().any(|buff| buff.config_id == SUCCESS));
        assert!(state.raid_trials[&INSTANCE].active.is_none());
        assert_eq!(state.monsters[&boss_uid].busy_until_ms, 41_000);
        let frames = chat_outputs(&mut rx);
        assert!(frames.iter().any(|(id, body)| {
            *id == scripted::SYSTEM_BOARD_CAST_MSG
                && SystemBoardCastMsgNtf::decode(body.as_slice())
                    .map(|say| say.chat_id == 4616)
                    .unwrap_or(false)
        }));
        assert!(frames.iter().any(|(id, body)| {
            *id == msg_id::SYNC_AOI_VIEW
                && ro3_proto::romsg::AoIViewChangeData::decode(body.as_slice())
                    .map(|leave| !leave.leave_aoi.is_empty())
                    .unwrap_or(false)
        }));
        assert!(!frames.iter().any(|(id, _)| *id == msg_id::SKILL_HIT));
    }

    #[tokio::test]
    async fn dancer_outside_every_circle_takes_thirty_five_percent_of_max_hp() {
        let (mut state, mut rx, _cleanup, boss_uid) = trial_state().await;
        start_at(&mut state, 1_000);
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [380.0, 0.0, 520.0];
        let _ = chat_outputs(&mut rx);
        state.tick_raid_trials(41_000);
        let role = state.sessions[&1].role.as_ref().unwrap();
        assert_eq!(role.hp, 650);
        assert!(!role.buffs.iter().any(|buff| buff.config_id == SUCCESS));
        assert_eq!(state.monsters[&boss_uid].busy_until_ms, 41_000);
        let frames = chat_outputs(&mut rx);
        assert!(frames.iter().any(|(id, body)| {
            *id == msg_id::SKILL_HIT
                && SkillHitInfo::decode(body.as_slice())
                    .map(|hit| {
                        hit.src_id == boss_uid
                            && hit.skill_id == FAIL
                            && hit.dsts.iter().any(|dst| dst.damage == 350)
                    })
                    .unwrap_or(false)
        }));
        assert!(frames.iter().any(|(id, body)| {
            *id == scripted::SYSTEM_BOARD_CAST_MSG
                && SystemBoardCastMsgNtf::decode(body.as_slice())
                    .map(|say| say.chat_id == 4615)
                    .unwrap_or(false)
        }));
    }

    #[tokio::test]
    async fn petrify_mist_freezes_player_circles_and_repeats_after_the_window() {
        let (mut state, mut rx, _cleanup, _) = maya_state().await;
        start_first_at(&mut state, 1_000, 55_000);
        state.tick_raid_trials(56_000);
        let run = active_run(&state);
        assert_eq!(run.trial.name, "Petrify Mist");
        assert_eq!(run.actors.active().len(), 1);
        let actor = run.actors.active()[0].clone();
        assert_eq!(actor.npc(), 4340015);
        assert_eq!(
            run.actors.placement(actor.uid).unwrap().pos,
            [400.0, 0.0, 500.0]
        );
        assert_eq!(run.actors.placement(actor.uid).unwrap().face, 90.0);
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [420.0, 0.0, 500.0];
        let _ = chat_outputs(&mut rx);
        state.tick_raid_trials(60_000);
        let role = state.sessions[&1].role.as_ref().unwrap();
        assert_eq!(role.hp, 1_000);
        assert!(!role.buffs.iter().any(|buff| buff.config_id == 4340301));
        assert_eq!(state.raid_trials[&INSTANCE].next_due_ms, vec![130_000]);
        assert!(!chat_outputs(&mut rx)
            .iter()
            .any(|(id, _)| *id == msg_id::SKILL_HIT));

        state.tick_raid_trials(130_000);
        let run = active_run(&state);
        let actor = run.actors.active()[0].clone();
        assert_eq!(
            run.actors.placement(actor.uid).unwrap().pos,
            [420.0, 0.0, 500.0]
        );
    }

    #[tokio::test]
    async fn petrify_mist_damages_and_petrifies_players_who_stay() {
        let (mut state, mut rx, _cleanup, boss_uid) = maya_state().await;
        start_first_at(&mut state, 1_000, 55_000);
        let _ = chat_outputs(&mut rx);
        state.tick_raid_trials(60_000);
        let role = state.sessions[&1].role.as_ref().unwrap();
        assert!(role.hp < 1_000);
        assert!(role.buffs.iter().any(|buff| buff.config_id == 4340301));
        assert!(state.raid_trials[&INSTANCE].active.is_none());
        assert!(chat_outputs(&mut rx).iter().any(|(id, body)| {
            *id == msg_id::SKILL_HIT
                && SkillHitInfo::decode(body.as_slice())
                    .map(|hit| {
                        hit.src_id == boss_uid
                            && hit.skill_id == 4342301
                            && hit.dsts.iter().any(|dst| dst.damage == 300)
                    })
                    .unwrap_or(false)
        }));
    }

    #[tokio::test]
    async fn astral_shift_uses_frozen_player_circles_and_thirty_five_percent_damage() {
        let (mut state, mut rx, _cleanup, boss_uid) = osiris_state().await;
        start_first_at(&mut state, 1_000, 55_000);
        let _ = chat_outputs(&mut rx);
        state.tick_raid_trials(61_000);
        let role = state.sessions[&1].role.as_ref().unwrap();
        assert_eq!(role.hp, 650);
        assert!(chat_outputs(&mut rx).iter().any(|(id, body)| {
            *id == msg_id::SKILL_HIT
                && SkillHitInfo::decode(body.as_slice())
                    .map(|hit| {
                        hit.src_id == boss_uid
                            && hit.skill_id == 4361701
                            && hit.dsts.iter().any(|dst| dst.damage == 350)
                    })
                    .unwrap_or(false)
        }));
    }

    #[tokio::test]
    async fn demonic_pillar_spares_players_in_a_pillar_shadow() {
        let (mut state, mut rx, _cleanup, _) = baphomet_state().await;
        start_first_at(&mut state, 1_000, 30_000);
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [400.0, 0.0, 523.0];
        let _ = chat_outputs(&mut rx);
        state.tick_raid_trials(39_000);
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().hp, 1_000);
        assert!(!chat_outputs(&mut rx)
            .iter()
            .any(|(id, _)| *id == msg_id::SKILL_HIT));
    }

    #[tokio::test]
    async fn demonic_pillar_damages_exposed_players() {
        let (mut state, mut rx, _cleanup, boss_uid) = baphomet_state().await;
        start_first_at(&mut state, 1_000, 30_000);
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [400.0, 0.0, 510.0];
        let _ = chat_outputs(&mut rx);
        state.tick_raid_trials(39_000);
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().hp, 500);
        assert!(chat_outputs(&mut rx).iter().any(|(id, body)| {
            *id == msg_id::SKILL_HIT
                && SkillHitInfo::decode(body.as_slice())
                    .map(|hit| {
                        hit.src_id == boss_uid
                            && hit.skill_id == 4393301
                            && hit.dsts.iter().any(|dst| dst.damage == 500)
                    })
                    .unwrap_or(false)
        }));
    }

    #[tokio::test]
    async fn baphomet_trials_follow_due_order_and_the_quiet_gap() {
        let (mut state, mut rx, _cleanup, boss_uid) = baphomet_state().await;
        start_first_at(&mut state, 1_000, 30_000);
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [400.0, 0.0, 523.0];
        let _ = chat_outputs(&mut rx);
        state.tick_raid_trials(39_000);
        assert_eq!(
            state.raid_trials[&INSTANCE].next_due_ms,
            vec![109_000, 45_000]
        );
        assert_eq!(state.raid_trials[&INSTANCE].quiet_until_ms, 45_000);
        state.tick_raid_trials(44_000);
        assert!(state.raid_trials[&INSTANCE].active.is_none());
        state.tick_raid_trials(45_000);
        assert_eq!(active_run(&state).trial.name, "Pillar blast");
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [400.0, 0.0, 520.0];
        let _ = chat_outputs(&mut rx);
        state.tick_raid_trials(50_000);
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().hp, 700);
        assert_eq!(
            state.raid_trials[&INSTANCE].next_due_ms,
            vec![109_000, 120_000]
        );
        assert!(chat_outputs(&mut rx).iter().any(|(id, body)| {
            *id == msg_id::SKILL_HIT
                && SkillHitInfo::decode(body.as_slice())
                    .map(|hit| {
                        hit.src_id == boss_uid
                            && hit.skill_id == 4392501
                            && hit.dsts.iter().any(|dst| dst.damage == 300)
                    })
                    .unwrap_or(false)
        }));
    }

    #[tokio::test]
    async fn silk_spit_stretches_tethers_and_pulls_players_to_the_configured_gap() {
        let (mut state, mut rx, _cleanup, boss_uid) =
            named_trial_state(4340005, "Silk Spit", &[4340601], &[4340201], &[], &[]).await;
        attach_trial_participants(&mut state);
        start_first_at(&mut state, 1_000, 70_000);
        assert_eq!(active_run(&state).links.len(), 1);
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        let linked_role_id = active_run(&state)
            .links
            .iter()
            .find(|pair| pair.a == role_id || pair.b == role_id)
            .map(|pair| if pair.a == role_id { pair.b } else { pair.a });
        let Some(linked_role_id) = linked_role_id else {
            panic!("role {role_id} was not linked");
        };
        let linked_pos = state
            .sessions
            .values()
            .find_map(|session| {
                session
                    .role
                    .as_ref()
                    .filter(|role| role.row.id == linked_role_id)
                    .map(|role| role.pos)
            })
            .unwrap();
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [linked_pos[0] + 12.0, linked_pos[1], linked_pos[2]];
        let original_pos = state.sessions[&1].role.as_ref().unwrap().pos;
        let _ = chat_outputs(&mut rx);
        state.tick_raid_trials(73_000);
        assert!(state.sessions[&1].role.as_ref().unwrap().pos != original_pos);
        assert!(active_run(&state)
            .links
            .iter()
            .any(|pair| { pair.a == role_id || pair.b == role_id }));
        assert!(state.monsters[&boss_uid]
            .custom_data
            .iter()
            .any(|data| data.id == 64));
        state.tick_raid_trials(91_000);
        assert!(state.raid_trials[&INSTANCE].active.is_none());
        assert!(!state.monsters[&boss_uid]
            .custom_data
            .iter()
            .any(|data| data.id == 64));
    }

    #[tokio::test]
    async fn compose_records_the_touched_order_and_replays_each_shape_once() {
        let (mut state, mut rx, _cleanup, _) = named_trial_state(
            14780007,
            "Compose Movement",
            &[
                14780101, 14780201, 14780301, 14780401, 14780501, 14780601, 14782101, 14783701,
                14783101,
            ],
            &[14780101, 14780201, 14780301, 14780401, 14780501, 14780601],
            &[4606, 4608, 4601],
            &[
                (118, [400.0, 0.0, 520.0]),
                (119, [420.0, 0.0, 520.0]),
                (120, [440.0, 0.0, 520.0]),
            ],
        )
        .await;
        state
            .monsters
            .get_mut(&state.raid_trials[&INSTANCE].boss_uid)
            .unwrap()
            .hp = state.monsters[&state.raid_trials[&INSTANCE].boss_uid]
            .template
            .max_hp
            * 80
            / 100;
        start_at(&mut state, 1_000);
        assert!(
            state.raid_trials[&INSTANCE].active.is_some(),
            "trial did not start: valid={} due={:?}",
            state.validate_raid_trial(SCENE, &state.raid_trials[&INSTANCE].script.trials[0]),
            state.raid_trials[&INSTANCE].next_due_ms
        );
        let positions = active_run(&state)
            .objects
            .iter()
            .filter(|object| !object.pickup)
            .map(|object| object.pos)
            .collect::<Vec<_>>();
        for (index, pos) in positions.into_iter().enumerate() {
            state
                .sessions
                .get_mut(&1)
                .unwrap()
                .role
                .as_mut()
                .unwrap()
                .pos = pos;
            let _ = chat_outputs(&mut rx);
            state.tick_raid_trials(26_500 + index as u64 * 500);
            assert!(
                state.raid_trials[&INSTANCE].active.is_some(),
                "trial ended early at {}: boss={:?} recorded={:?}",
                index,
                state.monsters[&state.raid_trials[&INSTANCE].boss_uid].target,
                active_run(&state).recorded
            );
            assert_eq!(active_run(&state).recorded.len(), index + 1);
        }
        state.tick_raid_trials(56_000);
        assert!(state.raid_trials[&INSTANCE].active.is_none());
        assert!(
            state.raid_trials[&INSTANCE].replay.is_some(),
            "replay was not scheduled: next={:?} quiet={} boss={:?} completed={}",
            state.raid_trials[&INSTANCE].next_due_ms,
            state.raid_trials[&INSTANCE].quiet_until_ms,
            state.monsters[&state.raid_trials[&INSTANCE].boss_uid].target,
            state.completed_instances.contains(&INSTANCE)
        );
        assert_eq!(
            state.raid_trials[&INSTANCE]
                .replay
                .as_ref()
                .map(|replay| replay.steps.len()),
            Some(3),
            "recorded={:?} boss={:?}",
            state.raid_trials[&INSTANCE]
                .replay
                .as_ref()
                .map(|replay| &replay.steps),
            state.monsters[&state.raid_trials[&INSTANCE].boss_uid].target
        );
        let replay = state.raid_trials[&INSTANCE].replay.clone().unwrap();
        assert_eq!(replay.steps.len(), 3);
        assert_eq!(
            replay
                .steps
                .iter()
                .copied()
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            3
        );
        let _ = chat_outputs(&mut rx);
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [400.0, 0.0, 516.0];
        state.tick_raid_trials(58_000);
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().hp, 500);
        state.tick_raid_trials(70_000);
        assert!(state.raid_trials[&INSTANCE].replay.is_none());
    }

    #[tokio::test]
    async fn charge_uses_frozen_aim_stops_at_cover_and_fires_once() {
        let (mut state, mut rx, cleanup, _) = named_trial_state(
            4390000,
            "Charge",
            &[4391901, 4393301],
            &[],
            &[4314473],
            &[
                (29, [400.0, 0.0, 520.0]),
                (30, [420.0, 0.0, 520.0]),
                (31, [440.0, 0.0, 520.0]),
                (32, [440.0, 0.0, 500.0]),
                (33, [420.0, 0.0, 480.0]),
                (34, [400.0, 0.0, 480.0]),
            ],
        )
        .await;
        std::fs::write(
            cleanup.0.join("data/nav/map_b_dynamicmapdata.bytes"),
            ro3_data::nav::synthetic_grid(1024, 1024, &[], &[], 0, &[]),
        )
        .unwrap();
        state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
            cleanup.0.join("data"),
        ))));
        attach_trial_participants(&mut state);
        start_first_at(&mut state, 1_000, 55_000);
        let marked_role_id = *active_run(&state).marked_role_ids.iter().next().unwrap();
        let marked_session = state
            .sessions
            .iter()
            .find_map(|(session_id, session)| {
                session
                    .role
                    .as_ref()
                    .filter(|role| role.row.id == marked_role_id)
                    .map(|_| *session_id)
            })
            .unwrap();
        state
            .sessions
            .get_mut(&marked_session)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [400.0, 0.0, 560.0];
        state.tick_raid_trials(59_500);
        state
            .sessions
            .get_mut(&marked_session)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [400.0, 0.0, 518.0];
        let _ = chat_outputs(&mut rx);
        state.tick_raid_trials(60_000);
        let _ = chat_outputs(&mut rx);
        assert_eq!(active_run(&state).charge_fired.len(), 1);
        assert_eq!(
            state.monsters[&state.raid_trials[&INSTANCE].boss_uid].pos,
            [400.0, 0.0, 516.5]
        );
        assert_eq!(
            state.sessions[&marked_session].role.as_ref().unwrap().hp,
            400,
            "marked={:?} swept={:?} aims={:?} pos={:?} boss={:?}",
            active_run(&state).marked_role_ids,
            active_run(&state).swept_role_ids,
            active_run(&state).charge_aims,
            state.sessions[&marked_session].role.as_ref().unwrap().pos,
            state.monsters[&state.raid_trials[&INSTANCE].boss_uid].pos
        );
        let hp = state.sessions[&marked_session].role.as_ref().unwrap().hp;
        state.tick_raid_trials(60_500);
        assert_eq!(
            state.sessions[&marked_session].role.as_ref().unwrap().hp,
            hp
        );
        assert_eq!(active_run(&state).charge_fired.len(), 1);
    }

    #[tokio::test]
    async fn carry_consumes_the_blade_buff_and_solves_on_the_boss_hit() {
        let (mut state, mut rx, _cleanup, boss_uid) = named_trial_state(
            43100003,
            "Lost Giant Blade",
            &[4311501, 4311801, 4311701],
            &[4310401],
            &[4311, 4314403, 4314404, 4314405],
            &[
                (18, [400.0, 0.0, 520.0]),
                (19, [420.0, 0.0, 520.0]),
                (20, [440.0, 0.0, 520.0]),
                (21, [400.0, 0.0, 560.0]),
                (22, [420.0, 0.0, 560.0]),
                (23, [440.0, 0.0, 560.0]),
                (24, [400.0, 0.0, 600.0]),
                (25, [420.0, 0.0, 600.0]),
            ],
        )
        .await;
        start_first_at(&mut state, 1_000, 30_000);
        let blade_pos = active_run(&state).objects[0].pos;
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = blade_pos;
        let _ = chat_outputs(&mut rx);
        state.tick_raid_trials(34_001);
        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        assert!(state.sessions[&1]
            .role
            .as_ref()
            .unwrap()
            .buffs
            .iter()
            .any(|buff| buff.config_id == 4310401));
        let _ = chat_outputs(&mut rx);
        state.raid_trial_boss_hit(INSTANCE, role_id, boss_uid, 1, 32_000);
        assert!(state.raid_trials[&INSTANCE].active.is_none());
        assert!(!state.sessions[&1]
            .role
            .as_ref()
            .unwrap()
            .buffs
            .iter()
            .any(|buff| buff.config_id == 4310401));
        assert!(chat_outputs(&mut rx)
            .iter()
            .any(|(id, _)| *id == msg_id::BUFF_REMOVE));
    }

    #[tokio::test]
    async fn boss_breakers_destroy_only_the_ships_inside_the_landed_area() {
        let (mut state, mut rx, _cleanup, boss_uid) = named_trial_state(
            43200006,
            "Ghost ships",
            &[4323101, 4322501, 4323201],
            &[],
            &[5002, 5350035],
            &[
                (31, [400.0, 0.0, 520.0]),
                (32, [430.0, 0.0, 520.0]),
                (33, [400.0, 0.0, 560.0]),
                (34, [430.0, 0.0, 560.0]),
                (35, [400.0, 0.0, 600.0]),
                (36, [430.0, 0.0, 600.0]),
                (37, [400.0, 0.0, 640.0]),
                (38, [430.0, 0.0, 640.0]),
                (39, [400.0, 0.0, 680.0]),
                (40, [430.0, 0.0, 680.0]),
            ],
        )
        .await;
        start_first_at(&mut state, 1_000, 35_000);
        let ship = active_run(&state).objects[0].clone();
        let _ = chat_outputs(&mut rx);
        state.raid_trial_breaker_area(
            boss_uid,
            &super::super::PendingBossHit {
                area: ro3_data::boss_skills::BossSkillArea::AroundTarget,
                center: ship.pos,
                radius: 5.0,
                face: 0.0,
                skill: 4323101,
                session_id: 1,
                cast_serial: 1,
                at_ms: 35_000,
                first_hit: true,
                target: 0,
                reach: 0.0,
                width: 0.0,
                angle: 0.0,
                ring: None,
            },
        );
        assert!(state.raid_trials[&INSTANCE].active.is_some());
        assert_eq!(
            active_run(&state)
                .objects
                .iter()
                .filter(|object| !object.gone)
                .count(),
            1
        );
        let remaining = active_run(&state)
            .objects
            .iter()
            .find(|object| !object.gone)
            .unwrap()
            .clone();
        state.raid_trial_breaker_area(
            boss_uid,
            &super::super::PendingBossHit {
                area: ro3_data::boss_skills::BossSkillArea::AroundTarget,
                center: remaining.pos,
                radius: 5.0,
                face: 0.0,
                skill: 4323101,
                session_id: 1,
                cast_serial: 1,
                at_ms: 35_000,
                first_hit: true,
                target: 0,
                reach: 0.0,
                width: 0.0,
                angle: 0.0,
                ring: None,
            },
        );
        assert!(state.raid_trials[&INSTANCE].active.is_none());
        assert!(state.raid_trials[&INSTANCE].script.trials[0]
            .boss
            .breakers
            .contains(&4323101));
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().hp, 1_000);
    }

    #[tokio::test]
    async fn hornet_waves_spawn_each_row_once_and_are_cleaned_up() {
        let (mut state, _rx, _cleanup, _) = named_trial_state(
            4330001,
            "Hornet Formation",
            &[4331301],
            &[],
            &[4314409],
            &[
                (22, [400.0, 0.0, 500.0]),
                (23, [400.0, 0.0, 510.0]),
                (24, [400.0, 0.0, 520.0]),
                (25, [400.0, 0.0, 530.0]),
                (26, [400.0, 0.0, 540.0]),
                (27, [400.0, 0.0, 550.0]),
                (48, [380.0, 0.0, 500.0]),
                (49, [390.0, 0.0, 500.0]),
                (50, [410.0, 0.0, 500.0]),
                (51, [420.0, 0.0, 500.0]),
                (52, [430.0, 0.0, 500.0]),
                (53, [440.0, 0.0, 500.0]),
            ],
        )
        .await;
        start_first_at(&mut state, 1_000, 25_000);
        assert_eq!(
            active_run(&state)
                .objects
                .iter()
                .filter(|object| !object.gone)
                .count(),
            8
        );
        state.tick_raid_trials(33_001);
        assert_eq!(
            active_run(&state)
                .objects
                .iter()
                .filter(|object| !object.gone)
                .count(),
            16
        );
        state.tick_raid_trials(41_001);
        assert_eq!(
            active_run(&state)
                .objects
                .iter()
                .filter(|object| !object.gone)
                .count(),
            16
        );
        state.tick_raid_trials(46_001);
        assert!(state.raid_trials[&INSTANCE].active.is_none());
        assert!(state.raid_trials[&INSTANCE].active.is_none());
        assert!(state.raid_trial_candidates(SCENE, INSTANCE).is_empty());
    }

    #[tokio::test]
    async fn pharaoh_death_ray_marks_its_sweep_and_hits_only_once() {
        let (mut state, _rx, _cleanup, _) = named_trial_state(
            4370001,
            "Death Ray",
            &[4375101],
            &[4375201],
            &[],
            &[(30, [400.0, 0.0, 500.0])],
        )
        .await;
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [450.0, 0.0, 500.0];
        start_first_at(&mut state, 1_000, 85_000);
        let object = active_run(&state).objects[0].clone();
        assert!(object.spec.spin.is_some());
        assert_eq!(object.spin_direction.abs(), 1.0);
        assert!(!object.spin_started);
        state.tick_raid_trials(89_000);
        assert!(active_run(&state).objects[0].spin_started);
        assert!(state
            .sessions
            .values()
            .all(|session| session.role.as_ref().is_some_and(|role| role.hp == 1_000)));
    }

    #[tokio::test]
    async fn charged_bells_explode_on_their_own_fuse_deadlines_once() {
        let (mut state, mut rx, _cleanup, _) = named_trial_state(
            4380000,
            "Charged bells",
            &[4380801],
            &[4380001],
            &[5008],
            &[
                (24, [400.0, 0.0, 500.0]),
                (25, [410.0, 0.0, 500.0]),
                (26, [420.0, 0.0, 500.0]),
                (27, [430.0, 0.0, 500.0]),
            ],
        )
        .await;
        attach_trial_participants(&mut state);
        start_first_at(&mut state, 1_000, 85_000);
        state.tick_raid_trials(86_000);
        assert_eq!(active_run(&state).ends_at_ms, 98_000);
        assert!(active_run(&state)
            .objects
            .iter()
            .all(|object| object.fuse_marked || object.fuse_early_due_ms.is_some()));
        let early = active_run(&state)
            .objects
            .iter()
            .filter(|object| object.fuse_early)
            .map(|object| object.pos)
            .collect::<Vec<_>>();
        assert_eq!(early.len(), 2);
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = early[0];
        let _ = chat_outputs(&mut rx);
        state.tick_raid_trials(91_000);
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().hp, 1_000);
        state.tick_raid_trials(92_500);
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().hp, 600);
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [400.0, 0.0, 450.0];
        let _ = chat_outputs(&mut rx);
        state.tick_raid_trials(97_999);
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().hp, 600);
        state.tick_raid_trials(98_500);
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().hp, 600);
        assert!(state.raid_trials[&INSTANCE].active.is_none());
    }

    #[tokio::test]
    async fn blade_deflection_marks_and_cleans_up_without_nearby_players() {
        let (mut state, mut rx, _cleanup, _) = orc_hero_blade_state().await;
        start_first_at(&mut state, 1_000, 80_000);
        let run = active_run(&state);
        assert_eq!(run.trial.name, "Blade Deflection");
        assert_eq!(run.marked_role_ids.len(), 1);
        assert!(state.sessions[&1]
            .role
            .as_ref()
            .unwrap()
            .buffs
            .iter()
            .any(|buff| buff.config_id == 4311601));
        let _ = chat_outputs(&mut rx);
        state.tick_raid_trials(87_000);
        let role = state.sessions[&1].role.as_ref().unwrap();
        assert_eq!(
            role.hp,
            crate::property_value(&role.properties, attr::MAX_HP)
        );
        assert!(!role.buffs.iter().any(|buff| buff.config_id == 4311601));
        assert_eq!(state.raid_trials[&INSTANCE].next_due_ms, vec![157_000]);
        assert!(!chat_outputs(&mut rx)
            .iter()
            .any(|(id, _)| *id == msg_id::SKILL_HIT));
    }

    #[tokio::test]
    async fn disengage_cancels_without_a_verdict_and_reengagement_restarts_the_clock() {
        let (mut state, mut rx, _cleanup, boss_uid) = trial_state().await;
        start_at(&mut state, 1_000);
        let _ = chat_outputs(&mut rx);
        state.monsters.get_mut(&boss_uid).unwrap().target = None;
        state.tick_raid_trials(26_500);
        assert!(state.raid_trials[&INSTANCE].active.is_none());
        assert_eq!(state.sessions[&1].role.as_ref().unwrap().hp, 1_000);
        assert!(!state.sessions[&1]
            .role
            .as_ref()
            .unwrap()
            .buffs
            .iter()
            .any(|buff| buff.config_id == SUCCESS));
        assert_eq!(state.monsters[&boss_uid].busy_until_ms, 26_500);
        assert!(!chat_outputs(&mut rx)
            .iter()
            .any(|(id, _)| *id == msg_id::SKILL_HIT));

        let role_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        state.monsters.get_mut(&boss_uid).unwrap().target = Some(role_id);
        state.tick_raid_trials(27_000);
        let runtime = &state.raid_trials[&INSTANCE];
        assert_eq!(runtime.engaged_at_ms, 27_000);
        assert_eq!(runtime.next_due_ms, vec![52_000]);
    }

    #[tokio::test]
    async fn missing_client_data_refuses_the_trial_without_partial_objects_or_tips() {
        let (mut state, mut rx, cleanup, _) = trial_state().await;
        let root = cleanup.0.clone();
        write_json(
            &root,
            "ChatConfig.json",
            json!({"4611":{"_iID":4611,"_iTime":15000}}),
        );
        state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
            root.join("data"),
        ))));
        start_at(&mut state, 1_000);
        assert!(state.raid_trials[&INSTANCE].active.is_none());
        assert!(chat_outputs(&mut rx).is_empty());
    }

    #[tokio::test]
    async fn late_aoi_sync_receives_the_active_trigger_circle() {
        let (mut state, mut rx, _cleanup, _) = trial_state().await;
        start_at(&mut state, 1_000);
        let run = active_run(&state);
        let actor = run.actors.active()[0].clone();
        let circle = run.actors.placement(actor.uid).unwrap().pos;
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = [1_000.0, 0.0, 1_000.0];
        state.sync_aoi(1, false);
        let _ = chat_outputs(&mut rx);
        state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .pos = circle;
        state.sync_aoi(1, false);
        let frames = chat_outputs(&mut rx);
        assert!(frames.iter().any(|(id, body)| {
            *id == msg_id::SYNC_AOI_VIEW
                && ro3_proto::romsg::AoIViewChangeData::decode(body.as_slice())
                    .map(|view| {
                        view.bases
                            .iter()
                            .any(|base| base.uuid == actor.uid && base.entity_type == 4)
                    })
                    .unwrap_or(false)
        }));
    }

    #[tokio::test]
    async fn multi_dungeon_boss_spawn_starts_the_supported_raid_runtime() {
        let (mut state, _rx, cleanup, _) = trial_state().await;
        let root = cleanup.0.clone();
        write_json(
            &root,
            "TenGameplayBossConfig.json",
            json!({"200":{"_iID":200,"_iBoss":BOSS}}),
        );
        state.world_data = Arc::new(WorldData::new(Arc::new(ro3_data::GameData::load(
            root.join("data"),
        ))));
        state.monster_templates.clear();
        state.monsters.clear();
        state.instance_monsters.clear();
        state.raid_trials.clear();
        state.instance_init.insert(
            INSTANCE,
            ro3_proto::romsg::MultiDungeonInitData {
                multi_dungeon_id: 100,
                mark_id: 1,
                ..Default::default()
            },
        );
        state.spawn_instance_boss(SCENE, INSTANCE);
        let runtime = state.raid_trials.get(&INSTANCE).unwrap();
        let boss = state.monsters.get(&runtime.boss_uid).unwrap();
        assert_eq!(boss.template.npc_id, BOSS);
        assert!(boss.boss_rotation.is_none());
    }

    #[tokio::test]
    async fn occupy_requires_every_zone_and_kill_requires_only_the_chosen_object() {
        let document: RaidDocument =
            serde_json::from_str(include_str!("raid_trials.json")).unwrap();
        let occupy = document.raids["mirko-normal"]
            .trials
            .iter()
            .find(|trial| trial.rule == "occupy")
            .unwrap()
            .clone();
        let kill = document.raids["mirko-normal"]
            .trials
            .iter()
            .find(|trial| trial.rule == "kill")
            .unwrap()
            .clone();
        let mut run = TrialRun {
            trial: occupy,
            scene: SCENE,
            instance_id: INSTANCE,
            ends_at_ms: 10_000,
            actors: scripted::SceneActors::new(),
            show_session_id: 0,
            marked_role_ids: HashSet::new(),
            marked_buffs: Vec::new(),
            objects: vec![TrialObjectRun {
                spec_index: 0,
                spec: document.raids["mirko-normal"]
                    .trials
                    .iter()
                    .find(|trial| trial.rule == "occupy")
                    .unwrap()
                    .objects[0]
                    .clone(),
                point: 1,
                actor_uid: 0,
                npc: 14780006,
                pos: [0.0, 0.0, 0.0],
                face: 0.0,
                color: None,
                chosen: false,
                gone: false,
                pickup: false,
                monster_uid: None,
                replay_step: None,
                sweep_start_ms: 0,
                sweep_end_ms: 0,
                travelled: 0.0,
                seen: HashMap::new(),
                judged_travelled: 0.0,
                next_hunt_ms: 0,
                hunt_target: None,
                hunt_end_ms: 0,
                hunt_from: [0.0; 3],
                hunt_to: [0.0; 3],
                next_shuffle_ms: 0,
                shuffles_done: 0,
                shuffle_from: None,
                shuffle_to: None,
                shuffle_end_ms: 0,
                spin_direction: 1.0,
                burst_warned: false,
                fuse_marked: false,
                fuse_early: false,
                spin_started: false,
                fuse_early_due_ms: None,
                mark_expire_ms: None,
            }],
            collected_buffs: Vec::new(),
            assigned_buffs: Vec::new(),
            carry_buffs: Vec::new(),
            color_by_role: HashMap::new(),
            swept_role_ids: HashSet::new(),
            collided: false,
            recorded: Vec::new(),
            next_tick_ms: 0,
            events: Vec::new(),
            knock_again_ms: HashMap::new(),
            cast_indices: BTreeMap::new(),
            warn_next_ms: 0,
            pull_fired: false,
            charge_aims: HashMap::new(),
            charge_fired: HashSet::new(),
            approach_arrivals: 0,
            tether_lines: None,
            links: Vec::new(),
            waves: BTreeMap::new(),
        };
        let participant = TrialParticipant {
            session_id: 1,
            role_id: 11,
            pos: [0.0, 0.0, 0.0],
            face: 0.0,
        };
        assert!(!judge_trial_at(&run, &[participant], [0.0; 3]).2);
        run.objects[0].pos = [30.0, 0.0, 30.0];
        assert!(judge_trial_at(&run, &[participant], [0.0; 3]).2);
        run.trial = kill;
        run.objects[0].chosen = false;
        run.objects[0].gone = false;
        assert!(judge_trial_at(&run, &[participant], [0.0; 3]).2);
        run.objects[0].chosen = true;
        run.objects[0].gone = true;
        assert!(!judge_trial_at(&run, &[participant], [0.0; 3]).2);
    }

    #[test]
    fn replay_shapes_are_relative_to_the_cast_origin() {
        let step = TrialReplayStep {
            skill: 1,
            warn_effect: 0,
            delay_ms: 0,
            shape: "rect".into(),
            radius: 30.0,
            width: 60.0,
            inner_radius: 0.0,
            yaw_deg: 0.0,
            hp_percent: 40,
            buff: 0,
            buff_ms: 0,
        };
        assert!(in_replay_shape(
            &step,
            [400.0, 0.0, 500.0],
            0.0,
            [400.0, 0.0, 520.0]
        ));
        assert!(!in_replay_shape(
            &step,
            [400.0, 0.0, 500.0],
            0.0,
            [400.0, 0.0, 550.0]
        ));
        assert!(!in_replay_shape(
            &step,
            [400.0, 0.0, 500.0],
            0.0,
            [600.0, 0.0, 500.0]
        ));
    }
}

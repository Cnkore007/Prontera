//! Tower, Valhalla, Realm of the Gods and Training state and packet handlers.

//! The durable role state lives in the existing dungeon-state JSON blob, so a
//! floor clear, statue level, DPS record and honor claim commit together with the
//! ordinary revision check. Realm first clears use the existing server-state
//! table and are independent of a role's rewards.

use std::collections::{BTreeMap, BTreeSet};

use ro3_data::{int, GameData};
use ro3_proto::romsg::{
    ClimTowerEndNotify, ClimTowerInfoRsp, DbClimTower, DbHeroicSpiritInfo, DbMultiDungeonAwardInfo,
    DbMultiDungeonHonor, DbMultiDungeonSacredBlessings, DbOdinStatue, DungeonBaseInfoNotify,
    DungeonInitData, DungeonStageModuleData, GetRewardNotify,
};
use serde::{Deserialize, Serialize};

pub const TOWER_SYNC: u32 = 5065;
pub const TOWER_START: u32 = 32801;
pub const TOWER_END: u32 = 32802;
pub const TOWER_SET_PETS: u32 = 32803;
pub const TOWER_INFO: u32 = 32805;
pub const TOWER_FIRST_PASS: u32 = 32807;
pub const TOWER_CLAIM_FIRST_PASS: u32 = 32808;
pub const TOWER_PET_DEAD: u32 = 32809;
pub const VALHALLA_SYNC: u32 = 5046;
pub const VALHALLA_CHALLENGE: u32 = 83490;
pub const VALHALLA_PRAY: u32 = 83491;
pub const TRAINING_SYNC: u32 = 5069;
pub const TRAINING_MODE: u32 = 84061;
pub const TRAINING_AIM_AWARD: u32 = 84062;
pub const TRAINING_EXIT: u32 = 84063;
pub const TRAINING_UPDATE: u32 = 84064;
pub const TRAINING_RECONNECT: u32 = 84065;
pub const TRAINING_CHALLENGE_RECONNECT: u32 = 84066;
pub const TRAINING_RESET: u32 = 84067;
pub const TRAINING_COUNTDOWN_MS: u64 = 3_000;
pub const TRAINING_FINISH_VAR: i32 = 3500000;
pub const TRAINING_COUNTDOWN_TIME_VAR: i32 = 301;
pub const TRAINING_COUNTDOWN_PARAMS_VAR: i32 = 302;
pub const TRAINING_START_WAR_WORD: i64 = 50074;
pub const REALM_HALL_OF_FAME: u32 = 82583;
pub const REALM_MARK_BLESSINGS: u32 = 82588;
pub const REALM_CLAIM_HONOR: u32 = 82589;
pub const REALM_START_BATTLE: u32 = 30125;
pub const REALM_PREPARATION_MS: u64 = 120_000;
pub const REALM_ENRAGE_SECONDS: i64 = 600;
pub const REALM_SCENES: [i64; 5] = [3020101, 3020102, 3020103, 3020104, 3020108];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct TowerState {
    pub pet_ids: Vec<i32>,
    pub cleared_floor: i64,
    pub layer_config_id: i64,
    pub last_layer_config_id: i64,
    pub challenge_time_ms: i64,
    pub remain_duration: i32,
    pub reward_record: BTreeMap<i64, bool>,
    pub first_pass_claimed_floor: i64,
}

impl Default for TowerState {
    fn default() -> Self {
        Self {
            pet_ids: vec![0; 4],
            cleared_floor: 0,
            layer_config_id: 0,
            last_layer_config_id: 0,
            challenge_time_ms: 0,
            remain_duration: 0,
            reward_record: BTreeMap::new(),
            first_pass_claimed_floor: 0,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct TowerPetState {
    pub level: i32,
    pub star: i32,
    pub star_progress: i32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ValhallaState {
    pub finished_challenges: BTreeSet<i64>,
    pub latest_challenge_id: i64,
    pub statue_level: i64,
    pub statue_exp: i64,
    pub statue_initialized: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct TrainingState {
    pub max_dps: i64,
    pub claimed_award_ids: BTreeSet<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct RealmState {
    pub blessings_seen: BTreeMap<i64, i64>,
    pub honors: BTreeMap<String, BTreeMap<i64, i32>>,
}

#[derive(Debug, Clone, Default)]
pub struct TrainingAttempt {
    pub instance_id: i64,
    pub dummy_uid: i64,
    pub challenge: bool,
    pub race: i32,
    pub element: i32,
    pub size: i32,
    pub running: bool,
    pub begin_ms: u64,
    pub end_ms: u64,
    pub damage: i64,
    pub settled: bool,
    pub finishing: bool,
}

#[derive(Debug, Clone)]
pub struct ValhallaAttempt {
    pub challenge_id: i64,
    pub scene: i64,
    pub boss_id: i32,
    pub point: ro3_data::MapPoint,
    pub reward_group: i64,
    pub settled: bool,
}

#[derive(Debug, Clone)]
pub struct TowerAttempt {
    pub instance_id: i64,
    pub layer_config_id: i64,
    pub floor: i64,
    pub scene: i64,
    pub started_at_ms: u64,
    pub ends_at_ms: u64,
    pub spawned: usize,
    pub killed: BTreeSet<i64>,
    pub settled: bool,
    pub session_id: u64,
    pub loaded: bool,
    pub spawns: Vec<(i32, ro3_data::MapPoint, u64)>,
    pub hp_ratio: i64,
    pub damage_ratio: i64,
    pub suppression_taken: i64,
    pub suppression_dealt: i64,
    pub suppression_buff: i32,
    pub first_reward: i64,
    pub next_spawn_ms: u64,
    pub floor_json: serde_json::Value,
    pub dead_pet_ids: BTreeSet<i32>,
    pub pet_ids: Vec<i32>,
    pub owned_pets: BTreeMap<i32, TowerPetState>,
}

#[derive(Debug, Clone)]
pub struct RealmAttempt {
    pub instance_id: i64,
    pub scene: i64,
    pub leader_role_id: i64,
    pub preparing: bool,
    pub started_at_ms: u64,
    pub ends_at_ms: u64,
    pub preparation_ends_at_ms: u64,
    pub boss_uid: i64,
    pub blessing: serde_json::Value,
    pub revive_limit: i32,
    pub revives_used: i32,
}

impl RealmAttempt {
    pub fn revives_left(&self) -> i32 {
        self.revive_limit.saturating_sub(self.revives_used).max(0)
    }
}

pub fn fits_play_book(books: &[i64], play_book: i64) -> bool {
    books.is_empty()
        || books == [0]
        || (books.len() > 1 && books[1] == -1 && play_book >= books[0])
        || books.contains(&play_book)
}

pub fn tower_difficulty_ratio(
    floor: &serde_json::Value,
    attribute: i64,
    challenge_ms: i64,
    now_ms: i64,
) -> i64 {
    if challenge_ms <= 0 {
        return 10_000;
    }
    let Some(rows) = floor
        .get("_kDynamicDifficulty")
        .or_else(|| floor.get("_kDynamicDifficultyRatio"))
        .and_then(serde_json::Value::as_array)
    else {
        return 10_000;
    };
    for row in rows {
        let Some(row) = row.as_array() else { continue };
        if row.len() < 3 || row[0].as_i64() != Some(attribute) {
            continue;
        }
        let step = row[1].as_i64().unwrap_or(0).max(0);
        let cap = row[2].as_i64().unwrap_or(0).clamp(0, 9_999);
        let now_day = (now_ms / 1000)
            .saturating_add(3 * 3_600_000)
            .div_euclid(86_400);
        let then_day = (challenge_ms / 1000)
            .saturating_add(3 * 3_600_000)
            .div_euclid(86_400);
        let days = now_day.saturating_sub(then_day).clamp(0, 9_999);
        return 10_000 - (days.saturating_mul(step)).min(cap);
    }
    10_000
}

pub fn tower_suppression(
    data: &GameData,
    floor: &serde_json::Value,
    power: i64,
    difficulty_ratio: i64,
) -> (i32, i64, i64) {
    let Some(row) = data.row("PowerSuppressConfig", int(floor, "_iPowerSuppress")) else {
        return (0, 0, 0);
    };
    let recommend = int(floor, "_iPowerRecommend").saturating_mul(difficulty_ratio.max(1)) / 10_000;
    let percent = if recommend > 0 {
        power.saturating_mul(100) as f64 / recommend as f64
    } else {
        f64::MAX
    };
    let levels = row
        .get("_kApplicableLevel")
        .and_then(serde_json::Value::as_array);
    let buffs = row
        .get("_kApplicableBuff")
        .and_then(serde_json::Value::as_array);
    let mut buff = 0;
    if let (Some(levels), Some(buffs)) = (levels, buffs) {
        for (level, id) in levels.iter().zip(buffs) {
            if percent >= level.as_f64().unwrap_or(0.0) {
                buff = id.as_i64().unwrap_or(0) as i32;
            }
        }
    }
    let Some(config) = data.row("BuffConfig", i64::from(buff)) else {
        return (0, 0, 0);
    };
    let mut dealt = 0_i64;
    let mut taken = 0_i64;
    if let Some(rows) = config
        .get("_kChangeAttri")
        .and_then(serde_json::Value::as_array)
    {
        for row in rows {
            let Some(row) = row.as_array() else { continue };
            if row.len() < 2 {
                continue;
            }
            match row[0].as_i64() {
                Some(215) => dealt = dealt.saturating_add(row[1].as_i64().unwrap_or(0)),
                Some(216) => taken = taken.saturating_add(row[1].as_i64().unwrap_or(0)),
                _ => {}
            }
        }
    }
    (buff, dealt, taken)
}

pub fn tower_proto(state: &TowerState) -> DbClimTower {
    DbClimTower {
        complete_time: 0,
        remain_duration: state.remain_duration,
        is_can_sweep: false,
        pet_ids: if state.pet_ids.is_empty() {
            vec![0; 4]
        } else {
            state.pet_ids.clone()
        },
        cur_day: 0,
        challenge_time: state.challenge_time_ms,
        layer_conf_id: state.layer_config_id,
        last_layer_conf_id: state.last_layer_config_id,
        is_newbee_init: true,
        reward_record: state
            .reward_record
            .iter()
            .map(|(id, paid)| (*id, *paid))
            .collect(),
        server_first_pass_claimed_layer: state.first_pass_claimed_floor,
        ..Default::default()
    }
}

pub fn valhalla_proto(state: &ValhallaState) -> DbHeroicSpiritInfo {
    DbHeroicSpiritInfo {
        finished_challenge: state
            .finished_challenges
            .iter()
            .map(|id| (*id, 1))
            .collect(),
        latest_challenge_id: state.latest_challenge_id,
        odin_statue: Some(DbOdinStatue {
            cur_exp: state.statue_exp,
            cur_lv: state.statue_level,
            inited: i64::from(state.statue_initialized),
        }),
        ..Default::default()
    }
}

pub fn valhalla_field_exp_bonus(data: &GameData, level: i64) -> i64 {
    let mut levels = data
        .table("HeroicSpiritLevelConfig")
        .values()
        .filter(|row| int(row, "_iLevel") <= level)
        .collect::<Vec<_>>();
    levels.sort_by_key(|row| int(row, "_iLevel"));
    levels
        .iter()
        .flat_map(|row| ro3_data::pairs(row, "_kAttributes"))
        .filter(|(id, _)| *id == 4008)
        .map(|(_, value)| value as i64)
        .sum()
}

pub fn tower_info(data: &GameData, state: &TowerState, open: bool) -> ClimTowerInfoRsp {
    let layer = data
        .row("PetFloorConfig", state.layer_config_id)
        .map_or(0, |row| int(row, "_iFloor"));
    ClimTowerInfoRsp {
        result: if open { 0 } else { 7100 },
        layer: i32::try_from(layer).unwrap_or(i32::MAX),
        is_can_sweep: false,
        pet_ids: tower_proto(state).pet_ids,
        cur_day: 0,
        duration_time: 0,
        passed_max_layer_conf_id: state.layer_config_id,
        last_layer_conf_id: state.last_layer_config_id,
        ..Default::default()
    }
}

pub fn tower_start_plan(
    data: &GameData,
    map: &ro3_data::MapWorld,
    floor: &serde_json::Value,
) -> Option<Vec<(i32, ro3_data::MapPoint, u64)>> {
    let groups = floor
        .get("_kMonsterGroup")
        .and_then(serde_json::Value::as_array)?;
    let mut spawns = Vec::new();
    for group in groups {
        let group = group.as_array()?;
        if group.len() < 3 {
            return None;
        }
        let id = i32::try_from(group[0].as_i64()?).ok()?;
        let npc = i32::try_from(group[1].as_i64()?).ok()?;
        let delay = u64::try_from(group[2].as_i64()?).ok()?;
        ro3_data::MonsterTemplate::resolve(data, npc)?;
        let points = map.scene_groups.get(&id)?;
        for point in points {
            let point = map.points.get(point)?;
            spawns.push((npc, *point, delay));
        }
    }
    (!spawns.is_empty()).then_some(spawns)
}

pub fn tower_snapshot(attempt: &TowerAttempt) -> DungeonBaseInfoNotify {
    DungeonBaseInfoNotify {
        dungeon_entry: attempt.scene,
        dungeon_id: attempt.instance_id,
        stage: 1,
        level: 1,
        init_data: Some(DungeonInitData {
            climb_tower_init: Some(ro3_proto::romsg::ClimbTowerInit {
                layer_conf_id: attempt.layer_config_id,
            }),
            ..Default::default()
        }),
        change_type: 2,
        stage_module_data: Some(DungeonStageModuleData {
            map_state: 1,
            stage: 1,
            map_state_start_time: attempt.started_at_ms as i64,
            map_state_end_time: attempt.ends_at_ms as i64,
            stage_start_time: attempt.started_at_ms as i64,
            stage_end_time: attempt.ends_at_ms as i64,
            ..Default::default()
        }),
        ..Default::default()
    }
}

pub fn tower_end(
    won: bool,
    attempt: &TowerAttempt,
    state: &TowerState,
    now_ms: i64,
    previous_layer_config_id: i64,
) -> ClimTowerEndNotify {
    ClimTowerEndNotify {
        result: 0,
        layer: attempt.floor as i32,
        cur_time: now_ms,
        duration: attempt
            .ends_at_ms
            .saturating_sub(attempt.started_at_ms)
            .min(i32::MAX as u64) as i32,
        reward_notify: Some(GetRewardNotify::default()),
        clim_tower_result: won,
        is_new_record: won && state.layer_config_id > previous_layer_config_id,
        passed_max_layer_conf_id: state.layer_config_id,
        ..Default::default()
    }
}

pub fn tower_difficulty(floor: &serde_json::Value, challenge_ms: i64, now_ms: u64) -> (i64, i64) {
    (
        tower_difficulty_ratio(floor, 1011, challenge_ms, now_ms as i64),
        tower_difficulty_ratio(floor, 215, challenge_ms, now_ms as i64),
    )
}

pub fn fixed_award(data: &GameData, group: i64, play_book: i64) -> Option<Vec<(i32, i64)>> {
    if group == 0 {
        return Some(Vec::new());
    }
    let multiverse = data.row("MultiverseGroupConfig", group)?;
    let selected = multiverse
        .get(format!("_iValue_{play_book}"))
        .and_then(serde_json::Value::as_i64)
        .filter(|award| *award > 0)
        .or_else(|| {
            multiverse
                .get("_iValue_default")
                .and_then(serde_json::Value::as_i64)
        })?;
    let rows = data.row("AwardConfig", selected)?.as_array()?;
    let row = if rows.len() == 1 {
        rows.first()?
    } else {
        return None;
    };
    let mut grants = Vec::new();
    for tuple in row.get("_kAward")?.as_array()? {
        let tuple = tuple.as_array()?;
        if tuple.len() < 3 {
            return None;
        }
        let entry = i32::try_from(tuple[0].as_i64()?).ok()?;
        let count = tuple[1].as_i64()?;
        if entry <= 0 || count <= 0 || data.row("ItemConfig", i64::from(entry)).is_none() {
            return None;
        }
        grants.push((entry, count));
    }
    Some(grants)
}

pub fn training_dps(damage: i64, duration_seconds: i64) -> i64 {
    damage / duration_seconds.max(1)
}

pub fn training_duration(data: &GameData) -> i64 {
    data.row("PublicParamConfig", 0)
        .and_then(|row| row.get("TrainingChallengeTimeLimit"))
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(60)
        .max(1)
}

pub fn training_gate(
    data: &GameData,
    server_start: u64,
    now: i64,
    condition_met: impl Fn(i64) -> bool,
) -> i32 {
    let Some(row) = data.row("NewActivityConfig", 119) else {
        return crate::activities::ERROR_UNAVAILABLE;
    };
    if !condition_met(int(row, "_kOpenCondition")) {
        return crate::activities::ERROR_LOCKED;
    }
    if !crate::activities::window_contains(data, row, now, server_start as i64) {
        return crate::activities::ERROR_WINDOW;
    }
    0
}

pub fn valhalla_scene(layer: &serde_json::Value) -> i64 {
    layer
        .get("_iDungeonId")
        .or_else(|| layer.get("_iDungeonID"))
        .or_else(|| layer.get("_iDungeon"))
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(0)
}

pub fn valhalla_boss_point(map: &ro3_data::MapWorld) -> Option<ro3_data::MapPoint> {
    let points = map.scripted_monster_points.values().collect::<Vec<_>>();
    let tagged = points
        .iter()
        .filter(|point| point.name.eq_ignore_ascii_case("BOSS"))
        .collect::<Vec<_>>();
    if tagged.len() == 1 {
        return Some(tagged[0].point);
    }
    let mut points = points;
    points.sort_by_key(|point| point.id);
    let fallback = points.first().copied().map(|point| point.point);
    points
        .into_iter()
        .find(|point| point.group_id == 0)
        .map(|point| point.point)
        .or(fallback)
}

pub fn prayer_cost(data: &GameData, state: &ValhallaState) -> Option<(i32, i64)> {
    let level = data
        .table("HeroicSpiritLevelConfig")
        .values()
        .find(|row| int(row, "_iLevel") == state.statue_level)?;
    let exp = int(level, "_iExp");
    let per_coin = data
        .row("PublicParamConfig", 0)
        .and_then(|row| row.get("HeroSpiritItemExp"))
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(2)
        .max(1);
    let coin = data
        .row("PublicParamConfig", 0)
        .and_then(|row| row.get("HeroSpiritItemId"))
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(2_000_001);
    (exp > 0).then(|| {
        (
            coin.clamp(0, i32::MAX as i64) as i32,
            (exp - state.statue_exp + per_coin - 1) / per_coin,
        )
    })
}

pub fn root_job(data: &GameData, mut job: i64) -> i64 {
    for _ in 0..10 {
        if job == 1000 {
            return job;
        }
        let Some(row) = data.row("JobConfig", job) else {
            return 0;
        };
        let parent = int(row, "_iParentId");
        if parent == 1000 {
            return job;
        }
        job = parent;
    }
    0
}

pub fn prayer(state: &ValhallaState, data: &GameData, coins: i64) -> Option<ValhallaState> {
    let level = |level| {
        data.table("HeroicSpiritLevelConfig")
            .values()
            .find(|row| int(row, "_iLevel") == level)
    };
    let exp = int(level(state.statue_level)?, "_iExp");
    if exp <= 0 || coins <= 0 {
        return None;
    }
    let mut next = state.clone();
    let per_coin = data
        .row("PublicParamConfig", 0)
        .and_then(|row| row.get("HeroSpiritItemExp"))
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(2)
        .max(1);
    next.statue_exp = next
        .statue_exp
        .saturating_add(coins.saturating_mul(per_coin));
    while let Some(row) = level(next.statue_level) {
        let needed = int(row, "_iExp");
        if needed <= 0 || next.statue_exp < needed {
            break;
        }
        next.statue_exp -= needed;
        next.statue_level += 1;
    }
    next.statue_initialized = true;
    Some(next)
}

pub fn realm_blessing_buffs(blessing: Option<&serde_json::Value>) -> Vec<i32> {
    blessing
        .and_then(|row| row.get("_kBuffID"))
        .and_then(serde_json::Value::as_array)
        .map(|ids| {
            ids.iter()
                .filter_map(serde_json::Value::as_i64)
                .filter_map(|id| i32::try_from(id).ok())
                .filter(|id| *id > 0)
                .collect()
        })
        .unwrap_or_default()
}

pub fn realm_blessing_revives(blessing: Option<&serde_json::Value>) -> i32 {
    blessing.map_or(0, |row| {
        int(row, "_iAddReviveNum").clamp(0, i32::MAX as i64) as i32
    })
}

fn realm_honor_met(
    data: &GameData,
    honors: &BTreeMap<i64, i32>,
    goal: i64,
    duration_ms: i64,
    revives_left: i32,
    enrage_seconds: i64,
) -> bool {
    let Some(goal_row) = data.row("TenGameplayFinalTrialConfig", goal) else {
        return false;
    };
    let Some(condition) = data.row("LC_ConditionList", int(goal_row, "_kAchieveConditions")) else {
        return false;
    };
    let Some(conditions) = condition
        .get("m_kSubConditionList")
        .and_then(serde_json::Value::as_array)
    else {
        return false;
    };
    !conditions.is_empty()
        && conditions.iter().all(|sub| {
            let args = sub.get("m_kData").and_then(serde_json::Value::as_array);
            let met = match args
                .and_then(|args| args.first())
                .and_then(serde_json::Value::as_i64)
            {
                Some(7004) => {
                    enrage_seconds.saturating_sub(duration_ms / 1000)
                        > args.map(|args| args[1].as_i64().unwrap_or(0)).unwrap_or(0)
                }
                Some(7005) => {
                    revives_left
                        >= args.map(|args| args[1].as_i64().unwrap_or(0)).unwrap_or(0) as i32
                }
                Some(7006) => honors
                    .get(&args.map(|args| args[1].as_i64().unwrap_or(0)).unwrap_or(0))
                    .is_some_and(|state| *state >= 1),
                _ => false,
            };
            if sub
                .get("m_bInverse")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
            {
                !met
            } else {
                met
            }
        })
}

pub fn realm_blessing(
    data: &GameData,
    hall: Option<&ro3_proto::romsg::DbMultiDungeonHallOfFame>,
    boss: &serde_json::Value,
    now_secs: i64,
) -> Option<ro3_proto::romsg::DbMultiDungeonSacredBlessings> {
    let group = int(boss, "_kBlessingID");
    if group == 0 || int(boss, "_iBlessingBuffUnlockType") != 1 {
        return None;
    }
    let condition = data.row("LC_ConditionList", int(boss, "_kBlessingBuffUnlock"))?;
    let mut unlock_boss = 0;
    let mut days = 0;
    for sub in condition.get("m_kSubConditionList")?.as_array()? {
        let args = sub.get("m_kData")?.as_array()?;
        if args.first().and_then(serde_json::Value::as_i64) == Some(3034) {
            unlock_boss = args.get(1).and_then(serde_json::Value::as_i64)? as i32;
            days = args.get(2).and_then(serde_json::Value::as_i64).unwrap_or(0);
            break;
        }
    }
    let first = hall?;
    if first.multi_dungeon_boss_id != unlock_boss {
        return None;
    }
    let unlock = first.pass_timestamp / 1000 + days * 86_400;
    let mut info = ro3_proto::romsg::DbMultiDungeonSacredBlessings {
        first_pass_team_leader_name: first.team_leader_name.clone(),
        team_leader_id: first.team_leader_id,
        first_unlock_time: unlock,
        ..Default::default()
    };
    if now_secs >= unlock {
        let mut levels = data
            .table("TenGameplayBuffConfig")
            .values()
            .filter(|row| int(row, "_iGroupType") == group)
            .collect::<Vec<_>>();
        levels.sort_by_key(|row| int(row, "_iLevel"));
        for row in levels {
            if now_secs >= unlock + int(row, "_iUnlockDay") * 86_400 {
                info.unlock_sacred_blessing_id = int(row, "_iID");
            }
        }
    }
    Some(info)
}

pub fn realm_honors(
    data: &GameData,
    state: &RealmState,
    key: &str,
    boss: &serde_json::Value,
    duration_ms: i64,
    revives_left: i32,
    enrage_seconds: i64,
) -> BTreeMap<i64, i32> {
    let mut honors = state.honors.get(key).cloned().unwrap_or_default();
    realm_honors_into(
        data,
        &mut honors,
        boss,
        duration_ms,
        revives_left,
        enrage_seconds,
    );
    honors
}

pub fn realm_honors_into(
    data: &GameData,
    honors: &mut BTreeMap<i64, i32>,
    boss: &serde_json::Value,
    duration_ms: i64,
    revives_left: i32,
    enrage_seconds: i64,
) {
    let Some(ids) = boss
        .get("_kFinalTrialID")
        .and_then(serde_json::Value::as_array)
    else {
        return;
    };
    for _ in 0..2 {
        for id in ids.iter().filter_map(serde_json::Value::as_i64) {
            if honors.get(&id).copied().unwrap_or(0) >= 1 {
                continue;
            }
            if realm_honor_met(data, honors, id, duration_ms, revives_left, enrage_seconds) {
                honors.insert(id, 1);
            }
        }
    }
}

pub fn realm_award_view(
    data: &GameData,
    state: &RealmState,
    key: &str,
    boss: &serde_json::Value,
    hall: Option<&ro3_proto::romsg::DbMultiDungeonHallOfFame>,
    now_secs: i64,
) -> (
    Option<DbMultiDungeonSacredBlessings>,
    Option<DbMultiDungeonHonor>,
) {
    let blessing = realm_blessing(data, hall, boss, now_secs).map(|mut blessing| {
        blessing.is_need_tip = blessing.unlock_sacred_blessing_id != 0
            && state.blessings_seen.get(&int(boss, "_iBoss")).copied()
                != Some(blessing.unlock_sacred_blessing_id);
        blessing
    });
    let ids = boss
        .get("_kFinalTrialID")
        .and_then(serde_json::Value::as_array);
    let honor = ids.filter(|ids| !ids.is_empty()).map(|ids| {
        let saved = state.honors.get(key);
        DbMultiDungeonHonor {
            honor_info: ids
                .iter()
                .filter_map(serde_json::Value::as_i64)
                .filter(|id| *id > 0)
                .map(|id| {
                    (
                        id,
                        saved
                            .and_then(|honors| honors.get(&id))
                            .copied()
                            .unwrap_or(0),
                    )
                })
                .collect(),
        }
    });
    (blessing, honor)
}

pub fn apply_realm_award_view(
    award: &mut DbMultiDungeonAwardInfo,
    blessing: Option<DbMultiDungeonSacredBlessings>,
    honor: Option<DbMultiDungeonHonor>,
) {
    award.sacred_blessings = blessing;
    award.honor = honor;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tower_playbook_and_daily_decay_match_upstream() {
        assert!(fits_play_book(&[], 101));
        assert!(fits_play_book(&[0], 101));
        assert!(fits_play_book(&[100, -1], 101));
        assert!(!fits_play_book(&[100, -1], 99));
        assert!(!fits_play_book(&[100], 101));
        let floor = serde_json::json!({"_kDynamicDifficulty":[[1011, 100, 2000]]});
        assert_eq!(tower_difficulty_ratio(&floor, 1011, 0, 100), 10000);
        assert_eq!(
            tower_difficulty_ratio(&floor, 1011, 1_000, 86_400_000),
            9900
        );
        assert_eq!(
            tower_difficulty_ratio(&floor, 1011, 1_000, 86_400_000 * 100),
            8000
        );
    }

    #[test]
    fn training_and_prayer_use_authoritative_arithmetic() {
        assert_eq!(training_dps(123_456, 60), 2057);
        assert!(prayer(&ValhallaState::default(), &GameData::load("data"), 1).is_none());
    }

    #[test]
    fn training_activity_gate_checks_configuration_unlock_and_window() {
        let root = crate::tests::TestRoot(std::env::temp_dir().join(format!(
            "ro3-training-gate-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )));
        std::fs::create_dir_all(root.0.join("config")).unwrap();
        std::fs::write(
            root.0.join("config/NewActivityConfig.json"),
            br#"{"119":{"_iID":119,"_kOpenCondition":7,"_kStartTime":[1,100],"_kEndTime":[1,200]}}"#,
        )
        .unwrap();
        let data = GameData::load(&root.0);
        assert_eq!(training_gate(&data, 0, 150, |_| true), 0);
        assert_eq!(training_gate(&data, 0, 150, |_| false), 2057);
        assert_eq!(training_gate(&data, 0, 200, |_| true), 5801);
        assert_eq!(
            training_gate(&GameData::load("data"), 0, 150, |_| true),
            3902
        );
    }

    #[test]
    fn valhalla_boss_point_prefers_the_unique_authored_boss_marker() {
        let mut map = ro3_data::MapWorld::default();
        map.scripted_monster_points.insert(
            2,
            ro3_data::ScriptedMonsterPoint {
                id: 2,
                point: ro3_data::MapPoint {
                    x: 2.0,
                    y: 0.0,
                    z: 0.0,
                    face: 0.0,
                },
                group_id: 0,
                name: "start".into(),
            },
        );
        map.scripted_monster_points.insert(
            9,
            ro3_data::ScriptedMonsterPoint {
                id: 9,
                point: ro3_data::MapPoint {
                    x: 9.0,
                    y: 0.0,
                    z: 0.0,
                    face: 0.0,
                },
                group_id: 90,
                name: "BOSS".into(),
            },
        );
        assert_eq!(valhalla_boss_point(&map).unwrap().x, 9.0);
        map.scripted_monster_points.remove(&9);
        assert_eq!(valhalla_boss_point(&map).unwrap().x, 2.0);
    }

    #[test]
    fn tower_pet_attribute_multipliers_are_per_attribute() {
        let root = crate::tests::TestRoot(std::env::temp_dir().join(format!(
            "ro3-tower-pet-stats-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )));
        std::fs::create_dir_all(root.0.join("config")).unwrap();
        for (name, value) in [
            (
                "PetBaseConfig.json",
                serde_json::json!({"1":{"_iID":1,"_iMonster":10,"_iQuality":5}}),
            ),
            (
                "NPCConfig.json",
                serde_json::json!({"10":{"_iID":10,"_iAttributeVariated":1,"_iSpeed":300}}),
            ),
            (
                "AttriMonsterConfig.json",
                serde_json::json!({"1001":{"_iID":1001,"_kAttri":[[101,1000],[103,100],[104,50],[113,300]]}}),
            ),
            (
                "PetStarConfig.json",
                serde_json::json!({"1":{"_iID":1,"_iPetID":1,"_iStar":1,"_iStage":0,"_iBaseAttr":10000,"_kActiveSkill":[]}}),
            ),
            (
                "PetAttrChangeConfig.json",
                serde_json::json!({"1":{"_iID":1,"_iQuality":5,"_iStar":1,"_iStage":0,"_kAttrPerc":[[101,45000],[103,12000],[104,8000]]}}),
            ),
            (
                "PublicParamConfig.json",
                serde_json::json!({"0":{"_iID":0,"PetNotImproveBaseAttr":[113]}}),
            ),
        ] {
            std::fs::write(
                root.0.join("config").join(name),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        let data = GameData::load(&root.0);
        let stats = crate::tower_pets::stats(
            &data,
            1,
            &TowerPetState {
                level: 1,
                star: 1,
                star_progress: 0,
            },
        )
        .unwrap();
        assert_eq!(stats[&101], 4500.0);
        assert_eq!(stats[&103], 120.0);
        assert_eq!(stats[&104], 40.0);
        assert_eq!(stats[&113], 300.0);
    }

    #[test]
    fn realm_honors_resolve_dependencies_and_blessing_view_marks_new_levels() {
        let root = crate::tests::TestRoot(std::env::temp_dir().join(format!(
            "ro3-realm-honors-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )));
        std::fs::create_dir_all(root.0.join("config")).unwrap();
        for (name, value) in [
            (
                "TenGameplayFinalTrialConfig.json",
                serde_json::json!({"1":{"_iID":1,"_kAchieveConditions":10},"2":{"_iID":2,"_kAchieveConditions":11}}),
            ),
            (
                "LC_ConditionList.json",
                serde_json::json!({"10":{"m_kSubConditionList":[{"m_kData":[7005,2,0]}]},"11":{"m_kSubConditionList":[{"m_kData":[7006,1,0]}]},"20":{"m_kSubConditionList":[{"m_kData":[3034,99,0]}]}}),
            ),
            (
                "TenGameplayBuffConfig.json",
                serde_json::json!({"50":{"_iID":50,"_iGroupType":5,"_iLevel":1,"_iUnlockDay":0,"_kBuffID":[500]}}),
            ),
        ] {
            std::fs::write(
                root.0.join("config").join(name),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        let data = GameData::load(&root.0);
        let boss = serde_json::json!({"_iBoss":99,"_kFinalTrialID":[2,1],"_kBlessingID":5,"_iBlessingBuffUnlockType":1,"_kBlessingBuffUnlock":20});
        let mut honors = BTreeMap::new();
        realm_honors_into(&data, &mut honors, &boss, 60_000, 3, 600);
        assert_eq!(honors, BTreeMap::from([(1, 1), (2, 1)]));
        let hall = ro3_proto::romsg::DbMultiDungeonHallOfFame {
            multi_dungeon_boss_id: 99,
            pass_timestamp: 1_000_000,
            team_leader_id: 7,
            team_leader_name: "Leader".into(),
            ..Default::default()
        };
        let (blessing, view) = realm_award_view(
            &data,
            &RealmState::default(),
            "1:1",
            &boss,
            Some(&hall),
            1_000_000,
        );
        let blessing = blessing.unwrap();
        assert_eq!(blessing.unlock_sacred_blessing_id, 50);
        assert!(blessing.is_need_tip);
        assert_eq!(view.unwrap().honor_info.get(&2), Some(&0));
    }
}

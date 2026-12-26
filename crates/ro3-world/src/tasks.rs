// Narrow, fail-closed TaskConfig/ActionConfig quest slice.
// All mutable quest state is touched by the single game-loop thread.
//! The cache tuple and atomic delivery write deliberately keep the CAS revision and
//! transaction inputs together; these shapes are private to this single owner.
#![allow(
    clippy::type_complexity,
    clippy::too_many_arguments,
    clippy::needless_update
)]

use std::collections::{BTreeMap, HashMap, HashSet};

use prost::Message;
use ro3_data::{int, progress::Progress, MapWorld};
#[cfg(test)]
use ro3_data::{MapPoint, MapRegion, WorldNpc, WorldNpcKind};
use ro3_proto::romsg::{
    db_task_info_increment, ApiErrorMsg, ClientEnterAreaReq, ClientNpcInteractReq, DbSkillData,
    DbTaskInfo, DbTaskInfoIncrement, ErrorParam, FinishPydTaskReq, FinishPydTaskResp,
    SelectTaskQuestBranchReq, SelectTaskQuestBranchResp, TaskAcceptReq, TaskAcceptResp,
    TaskDeliveryReq, TaskDeliveryResp, TaskDeliverySingleReq, TaskDeliverySingleResp,
    TaskFollowReq, TaskFollowResp, TaskGiveUpReq, TaskGiveUpResp, TaskInfo, TaskNpcChatReq,
    TaskNpcChatResp, TaskResetReq, TaskResetResp, TaskTrackTeleportReq, TriggerTaskEventReq,
    TriggerTaskEventResp,
};
use rusqlite::OptionalExtension;
use tracing::warn;

use crate::{LoopState, ERROR_PARAMETER, ERROR_UNKNOWN};

pub const TASK_INFO_SYNC: u32 = 5027;
pub const TASK_ACCEPT: u32 = 31202;
pub const TASK_GIVE_UP: u32 = 31203;
pub const TASK_RESET: u32 = 31204;
pub const TASK_DELIVERY: u32 = 31205;
pub const TASK_FOLLOW: u32 = 31206;
pub const CLIENT_NPC_INTERACT: u32 = 31208;
pub const TASK_NPC_CHAT: u32 = 31212;
pub const TASK_SELECT_BRANCH: u32 = 31215;
pub const CLIENT_ENTER_AREA: u32 = 31209;
pub const TRIGGER_TASK_EVENT: u32 = 31214;
pub const TASK_TRACK_TELEPORT: u32 = 30016;
pub const FINISH_PYD_TASK: u32 = 31213;

pub(crate) const TASK_RUNNING: i32 = 2;
const TASK_FINISH: i32 = 3;
const TASK_STATUS_DELIVERY: i32 = 4;
const TARGET_DIALOG: i64 = 104001;
const TARGET_AREA: i64 = 104003;
const TARGET_KILL: i64 = 104002;
const TARGET_KILL_INVOLVED: i64 = 104014;
const TARGET_KILL_ON_MAP: i64 = 310001;
const TARGET_MAP_KILL: i64 = 103043;
const TARGET_USE: i64 = 103042;
const TARGET_EQUIPMENT_QUALITY: i64 = 106002;
const TARGET_BASE_LEVEL: i64 = 101002;
const TARGET_JOB_CHANGE: i64 = 104005;
const TARGET_SKILL_POINTS: i64 = 104012;
const TARGET_STAT_POINTS: i64 = 104013;
const TARGET_TASK_DONE: i64 = 104004;
const TARGET_JOB_RANK: i64 = 101019;
const TARGET_COLLECT: i64 = 103050;
const TARGET_SUBMIT: i64 = 103051;
const TARGET_CLIENT_INTERACT: i64 = 103046;
const TARGET_PYD_DOWNLOAD: i64 = 106701;
const TARGET_AFK_TIME: i64 = 106901;
const TARGET_RESTRICT_USE: i64 = 106906;
const TARGET_ONEPIECE_COUNT: i64 = 103049;
const TARGET_VAULT_JOIN: i64 = 106907;
const TARGET_GVE_JOIN: i64 = 103014;
const TARGET_DUMMY_CHALLENGE: i64 = 210006;
const TARGET_TOWER_JOIN: i64 = 101007;
const TARGET_TOWER_WIN: i64 = 101010;
const TARGET_TOWER_FLOOR: i64 = 101014;
const TARGET_TOWER_FLOOR_REACHED: i64 = 104008;
const TARGET_VALHALLA_LAYER: i64 = 334001;
const TARGET_CONNECT_AFK: i64 = 106014;
const TARGET_TAVERN_STAY: i64 = 106010;
const ACTION_CONSUME_ITEM: i64 = 20;
const ACTION_ENTER_CUT_SCENE: i64 = 621;
const ERROR_TASK_MISSING: i32 = 100;
const ERROR_TASK_EXISTS: i32 = 101;
const ERROR_TASK_NO_CONFIG: i32 = 102;
const ERROR_TASK_STATUS: i32 = 103;
const ERROR_TASK_PREREQUISITE: i32 = 104;
const ERROR_TASK_REQUIREMENTS: i32 = 105;
const ERROR_TASK_NO_GIVE_UP: i32 = 107;
const ERROR_ITEMS_SHORT: i32 = 154;
const NPC_REACH_SQUARED: f32 = 144.0;

/// `TaskService.IsDelivered`: no task book means nothing is quest-gated; otherwise the
/// monotonic completion counter or status 4 proves delivery.
pub(crate) fn is_delivered(book: Option<&DbTaskInfo>, task_id: i64) -> bool {
    let Some(book) = book else {
        return true;
    };
    book.complete_task_num.get(&task_id).copied().unwrap_or(0) > 0
        || book
            .infos
            .get(&task_id)
            .is_some_and(|info| info.status == TASK_STATUS_DELIVERY)
}

/// `FunctionService` condition 1101: the task currently exists in Running state.
pub(crate) fn is_running(book: Option<&DbTaskInfo>, task_id: i64) -> bool {
    book.and_then(|book| book.infos.get(&task_id))
        .is_some_and(|info| info.status == TASK_RUNNING)
}

use ro3_data::tasks::{TaskDef, TaskIndex, RETIRED_ROOT_PREREQUISITE};

#[cfg(test)]
fn task_defs(data: &ro3_data::GameData) -> HashMap<i64, TaskDef> {
    TaskIndex::new(data).defs
}

fn dungeon_target(target: &[i64]) -> bool {
    match target {
        [kind, required] if *required > 0 => {
            matches!(*kind, 200000 | 200001 | 200003 | 210003 | 210005)
        }
        [kind, _, required] if *required > 0 => *kind == 210004,
        _ => false,
    }
}

/// Scene-editor dungeon tasks in prerequisite order, matching the live tracker chain.
fn dungeon_task_chain(
    data: &ro3_data::GameData,
    defs: &HashMap<i64, TaskDef>,
    scene: i64,
) -> Vec<TaskDef> {
    let mut left = data
        .table("TaskConfig")
        .values()
        .filter(|row| {
            let kind = int(row, "_iTaskType");
            let son = int(row, "_iTaskSonType");
            int(row, "_iDungeonID") == scene && (kind == 4 || (kind == 24 && matches!(son, 2 | 3)))
        })
        .filter_map(|row| defs.get(&int(row, "_iTaskID")).cloned())
        .filter(|def| {
            !def.targets.is_empty() && def.targets.iter().all(|target| dungeon_target(target))
        })
        .collect::<Vec<_>>();
    left.sort_by_key(|def| def.id);
    let mut chain = Vec::new();
    while !left.is_empty() {
        let position = left
            .iter()
            .position(|def| {
                def.pre.iter().all(|pre| {
                    chain.iter().any(|done: &TaskDef| done.id == *pre)
                        || left.iter().all(|other| other.id != *pre)
                })
            })
            .unwrap_or(0);
        chain.push(left.remove(position));
    }
    chain
}

// 0 is a client/no-op slot; -1 is malformed or unknown.
fn server_opcode(data: &ro3_data::GameData, action: &[String]) -> i64 {
    if action.is_empty() || action[0].is_empty() {
        return 0;
    }
    let Ok(op) = action[0].parse::<i64>() else {
        return -1;
    };
    let Some(row) = data.row("ActionConfig", op) else {
        return -1;
    };
    if matches!(int(row, "_iEXECHost"), 1 | 2) {
        op
    } else {
        0
    }
}

fn accept_actions_supported(data: &ro3_data::GameData, def: &TaskDef) -> bool {
    def.accept_actions
        .iter()
        .all(|action| server_opcode(data, action) == 0)
}

fn delivery_actions(data: &ro3_data::GameData, def: &TaskDef) -> Option<Vec<(i32, i32)>> {
    let mut costs = Vec::new();
    for action in &def.exec_actions {
        match server_opcode(data, action) {
            0 => {}
            ACTION_ENTER_CUT_SCENE if action.len() == 1 => {}
            ACTION_CONSUME_ITEM
                if action.len() == 3
                    && action[1].parse::<i32>().is_ok()
                    && action[2].parse::<i32>().is_ok_and(|count| count > 0) =>
            {
                let item = action[1].parse::<i32>().ok()?;
                let count = action[2].parse::<i32>().ok()?;
                if item <= 0 || data.row("ItemConfig", i64::from(item)).is_none() {
                    return None;
                }
                costs.push((item, count));
            }
            _ => return None,
        }
    }
    Some(costs)
}

fn delivered(book: &DbTaskInfo, id: i64) -> bool {
    book.complete_task_num.get(&id).copied().unwrap_or(0) > 0
        || book
            .infos
            .get(&id)
            .is_some_and(|info| info.status == TASK_STATUS_DELIVERY)
}

fn prerequisite_delivered(book: &DbTaskInfo, id: i64) -> bool {
    id == RETIRED_ROOT_PREREQUISITE || delivered(book, id)
}

fn active(info: &TaskInfo) -> bool {
    matches!(info.status, TASK_RUNNING | TASK_FINISH)
}

fn required(target: &[i64]) -> i64 {
    match target.first().copied() {
        Some(TARGET_DIALOG | TARGET_AREA) => 1,
        Some(TARGET_KILL | TARGET_KILL_INVOLVED) => target.last().copied().unwrap_or(0),
        Some(TARGET_KILL_ON_MAP) => target.get(1).copied().unwrap_or(0),
        Some(TARGET_MAP_KILL) => target.get(2).copied().unwrap_or(0),
        Some(TARGET_USE | TARGET_EQUIPMENT_QUALITY) => target.get(2).copied().unwrap_or(0),
        Some(TARGET_BASE_LEVEL | TARGET_SKILL_POINTS | TARGET_STAT_POINTS) => {
            target.get(1).copied().unwrap_or(0)
        }
        Some(TARGET_JOB_CHANGE | TARGET_TASK_DONE | TARGET_JOB_RANK) => 1,
        Some(TARGET_AFK_TIME) => target.get(1).copied().unwrap_or(0),
        Some(TARGET_RESTRICT_USE) => target.get(2).copied().unwrap_or(0),
        Some(TARGET_CONNECT_AFK | TARGET_TAVERN_STAY) => target.get(1).copied().unwrap_or(0),
        Some(TARGET_PYD_DOWNLOAD) => 1,
        Some(TARGET_VALHALLA_LAYER) => 1,
        Some(TARGET_COLLECT | TARGET_SUBMIT | TARGET_CLIENT_INTERACT) => {
            target.get(2).copied().unwrap_or(0)
        }
        _ => target.get(1).copied().unwrap_or(0),
    }
}

fn supported_target(target: &[i64]) -> bool {
    match target.first().copied() {
        Some(
            TARGET_TOWER_JOIN
            | TARGET_TOWER_WIN
            | TARGET_TOWER_FLOOR
            | TARGET_TOWER_FLOOR_REACHED
            | TARGET_VALHALLA_LAYER,
        ) => target.len() == 2 && target[1] > 0,
        Some(TARGET_EQUIPMENT_QUALITY) => target.len() == 3 && target[1] >= 0 && target[2] > 0,
        Some(
            TARGET_DIALOG
            | TARGET_AREA
            | TARGET_KILL
            | TARGET_KILL_INVOLVED
            | TARGET_KILL_ON_MAP
            | TARGET_MAP_KILL
            | TARGET_USE
            | TARGET_BASE_LEVEL
            | TARGET_JOB_CHANGE
            | TARGET_SKILL_POINTS
            | TARGET_STAT_POINTS
            | TARGET_TASK_DONE
            | TARGET_JOB_RANK
            | TARGET_COLLECT
            | TARGET_SUBMIT
            | TARGET_CLIENT_INTERACT
            | TARGET_PYD_DOWNLOAD
            | TARGET_AFK_TIME
            | TARGET_RESTRICT_USE
            | TARGET_CONNECT_AFK
            | TARGET_TAVERN_STAY
            | TARGET_ONEPIECE_COUNT
            | TARGET_VAULT_JOIN
            | TARGET_GVE_JOIN
            | TARGET_DUMMY_CHALLENGE,
        ) => true,
        _ => false,
    }
}

pub(crate) fn advance_tavern_stay(
    book: &mut DbTaskInfo,
    defs: &HashMap<i64, TaskDef>,
    seconds: i64,
) -> Vec<TaskInfo> {
    let mut changed = Vec::new();
    if seconds <= 0 {
        return changed;
    }
    for info in book.infos.values_mut() {
        if info.status != TASK_RUNNING {
            continue;
        }
        let Some(def) = defs.get(&info.task_id) else {
            continue;
        };
        let mut advanced = false;
        for (index, target) in def.targets.iter().enumerate() {
            if index >= info.complete_num.len() || target.first() != Some(&TARGET_TAVERN_STAY) {
                continue;
            }
            let needed = required(target);
            if needed <= 0 || info.complete_num[index] >= needed {
                continue;
            }
            info.complete_num[index] = info.complete_num[index].saturating_add(seconds).min(needed);
            advanced = true;
        }
        if advanced {
            if !def.targets.is_empty()
                && def.targets.iter().all(|target| supported_target(target))
                && def.targets.iter().enumerate().all(|(index, target)| {
                    info.complete_num.get(index).copied().unwrap_or(0) >= required(target)
                })
            {
                info.status = TASK_FINISH;
            }
            changed.push(info.clone());
        }
    }
    changed
}

fn kill_target_matches(target: &[i64], npc_id: i32, scene: i64) -> bool {
    let npc_id = i64::from(npc_id);
    match target.first().copied() {
        Some(TARGET_KILL | TARGET_KILL_INVOLVED) => {
            target.len() >= 3 && target[1..target.len() - 1].contains(&npc_id)
        }
        Some(TARGET_KILL_ON_MAP) => target.len() == 3 && target[2] == scene,
        Some(TARGET_MAP_KILL) => target.len() == 3 && target[1] == scene,
        _ => false,
    }
}

pub(crate) fn advance_kill_targets(
    book: &mut DbTaskInfo,
    defs: &HashMap<i64, TaskDef>,
    npc_id: i32,
    scene: i64,
) -> Vec<TaskInfo> {
    let mut changed = Vec::new();
    for info in book.infos.values_mut() {
        if info.status != TASK_RUNNING {
            continue;
        }
        let Some(def) = defs.get(&info.task_id) else {
            continue;
        };
        let mut advanced = false;
        for (index, target) in def.targets.iter().enumerate() {
            if index >= info.complete_num.len() || !kill_target_matches(target, npc_id, scene) {
                continue;
            }
            let needed = required(target);
            if needed <= 0 || info.complete_num[index] >= needed {
                continue;
            }
            info.complete_num[index] = (info.complete_num[index] + 1).min(needed);
            advanced = true;
        }
        if advanced {
            if !def.targets.is_empty()
                && def.targets.iter().all(|target| supported_target(target))
                && def.targets.iter().enumerate().all(|(index, target)| {
                    info.complete_num.get(index).copied().unwrap_or(0) >= required(target)
                })
            {
                info.status = TASK_FINISH;
            }
            changed.push(info.clone());
        }
    }
    changed
}

pub(crate) fn advance_guild_challenge_participation(
    book: &mut DbTaskInfo,
    defs: &HashMap<i64, TaskDef>,
) -> Vec<TaskInfo> {
    let mut changed = Vec::new();
    for info in book.infos.values_mut() {
        if info.status != TASK_RUNNING {
            continue;
        }
        let Some(def) = defs.get(&info.task_id) else {
            continue;
        };
        let mut advanced = false;
        for (index, target) in def.targets.iter().enumerate() {
            if index >= info.complete_num.len() || target.len() != 2 || target[0] != TARGET_GVE_JOIN
            {
                continue;
            }
            let needed = required(target);
            if needed <= 0 || info.complete_num[index] >= needed {
                continue;
            }
            info.complete_num[index] = (info.complete_num[index] + 1).min(needed);
            advanced = true;
        }
        if advanced {
            if !def.targets.is_empty()
                && def.targets.iter().all(|target| supported_target(target))
                && def.targets.iter().enumerate().all(|(index, target)| {
                    info.complete_num.get(index).copied().unwrap_or(0) >= required(target)
                })
            {
                info.status = TASK_FINISH;
            }
            changed.push(info.clone());
        }
    }
    changed
}

pub(crate) fn advance_training_challenge(
    book: &mut DbTaskInfo,
    defs: &HashMap<i64, TaskDef>,
) -> Vec<TaskInfo> {
    let mut changed = Vec::new();
    for info in book.infos.values_mut() {
        if info.status != TASK_RUNNING {
            continue;
        }
        let Some(def) = defs.get(&info.task_id) else {
            continue;
        };
        let mut advanced = false;
        for (index, target) in def.targets.iter().enumerate() {
            if index >= info.complete_num.len()
                || target.len() != 2
                || target[0] != TARGET_DUMMY_CHALLENGE
            {
                continue;
            }
            let needed = required(target);
            if needed <= 0 || info.complete_num[index] >= needed {
                continue;
            }
            info.complete_num[index] = (info.complete_num[index] + 1).min(needed);
            advanced = true;
        }
        if advanced {
            if !def.targets.is_empty()
                && def.targets.iter().all(|target| supported_target(target))
                && def.targets.iter().enumerate().all(|(index, target)| {
                    info.complete_num.get(index).copied().unwrap_or(0) >= required(target)
                })
            {
                info.status = TASK_FINISH;
            }
            changed.push(info.clone());
        }
    }
    changed
}

fn cleared_tower_floor(data: &ro3_data::GameData, state: &crate::dungeons::DungeonState) -> i64 {
    data.row("PetFloorConfig", state.tower.layer_config_id)
        .map_or(0, |row| ro3_data::int(row, "_iFloor"))
}

/// Applies committed Tower/Valhalla state and, for Tower, one settled attempt.
/// `tower_settlement` is `Some(true)` for a win and `Some(false)` for a loss.
pub(crate) fn advance_special_dungeon_tasks(
    data: &ro3_data::GameData,
    defs: &HashMap<i64, TaskDef>,
    book: &mut DbTaskInfo,
    state: &crate::dungeons::DungeonState,
    tower_settlement: Option<bool>,
) -> Vec<TaskInfo> {
    let tower_floor = cleared_tower_floor(data, state);
    let mut changed = Vec::new();
    for info in book.infos.values_mut() {
        if info.status != TASK_RUNNING {
            continue;
        }
        let Some(def) = defs.get(&info.task_id) else {
            continue;
        };
        let mut advanced = false;
        for (index, target) in def.targets.iter().enumerate() {
            if index >= info.complete_num.len() || !supported_target(target) {
                continue;
            }
            let needed = required(target);
            let current = info.complete_num[index];
            let value = match target[0] {
                TARGET_TOWER_JOIN if tower_settlement.is_some() => current.saturating_add(1),
                TARGET_TOWER_WIN if tower_settlement == Some(true) => current.saturating_add(1),
                TARGET_TOWER_FLOOR | TARGET_TOWER_FLOOR_REACHED => tower_floor,
                TARGET_VALHALLA_LAYER
                    if data.row("HeroicSpiritLayerConfig", target[1]).is_some() =>
                {
                    i64::from(state.valhalla.finished_challenges.contains(&target[1]))
                }
                _ => current,
            }
            .min(needed);
            if value > current {
                info.complete_num[index] = value;
                advanced = true;
            }
        }
        if advanced {
            if !def.targets.is_empty()
                && def.targets.iter().all(|target| supported_target(target))
                && def.targets.iter().enumerate().all(|(index, target)| {
                    info.complete_num.get(index).copied().unwrap_or(0) >= required(target)
                })
            {
                info.status = TASK_FINISH;
            }
            changed.push(info.clone());
        }
    }
    changed
}

pub(crate) fn advance_area_targets(
    book: &mut DbTaskInfo,
    defs: &HashMap<i64, TaskDef>,
    scene: i64,
    area_id: i64,
) -> Vec<TaskInfo> {
    let mut changed = Vec::new();
    for info in book.infos.values_mut() {
        if info.status != TASK_RUNNING {
            continue;
        }
        let Some(def) = defs.get(&info.task_id) else {
            continue;
        };
        let mut advanced = false;
        for (index, target) in def.targets.iter().enumerate() {
            if index >= info.complete_num.len()
                || target.len() < 3
                || target[0] != TARGET_AREA
                || target[1] != scene
                || target[2] != area_id
            {
                continue;
            }
            info.complete_num[index] = info.complete_num[index].saturating_add(1).min(1);
            advanced = true;
        }
        if advanced {
            if !def.targets.is_empty()
                && def.targets.iter().all(|target| supported_target(target))
                && def.targets.iter().enumerate().all(|(index, target)| {
                    info.complete_num.get(index).copied().unwrap_or(0) >= required(target)
                })
            {
                info.status = TASK_FINISH;
            }
            changed.push(info.clone());
        }
    }
    changed
}

pub(crate) fn advance_use_targets(
    book: &mut DbTaskInfo,
    defs: &HashMap<i64, TaskDef>,
    item_entry: i32,
    count: i32,
) -> Vec<TaskInfo> {
    let mut changed = Vec::new();
    if count <= 0 {
        return changed;
    }
    for info in book.infos.values_mut() {
        if info.status != TASK_RUNNING {
            continue;
        }
        let Some(def) = defs.get(&info.task_id) else {
            continue;
        };
        let mut advanced = false;
        for (index, target) in def.targets.iter().enumerate() {
            if index >= info.complete_num.len()
                || target.len() != 3
                || target[0] != TARGET_USE
                || target[1] != i64::from(item_entry)
            {
                continue;
            }
            let needed = required(target);
            if needed <= 0 || info.complete_num[index] >= needed {
                continue;
            }
            info.complete_num[index] = (info.complete_num[index] + i64::from(count)).min(needed);
            advanced = true;
        }
        if advanced {
            if !def.targets.is_empty()
                && def.targets.iter().all(|target| supported_target(target))
                && def.targets.iter().enumerate().all(|(index, target)| {
                    info.complete_num.get(index).copied().unwrap_or(0) >= required(target)
                })
            {
                info.status = TASK_FINISH;
            }
            changed.push(info.clone());
        }
    }
    changed
}

fn onepiece_needed(data: &ro3_data::GameData, target: &[i64]) -> i64 {
    match target.first().copied() {
        Some(TARGET_ONEPIECE_COUNT) if target.len() >= 4 && target[1] == 200 => data
            .row("RestrictConfig", target[3])
            .map(|row| int(row, "_iMaxRestrictNum"))
            .unwrap_or(0),
        Some(TARGET_VAULT_JOIN) => target.get(1).copied().unwrap_or(0),
        _ => 0,
    }
}

/// Upstream `StageOnePieceReward`: one cleared Rift advances both the daily
/// activity count and the party-vault join objective.
pub(crate) fn advance_onepiece_targets(
    book: &mut DbTaskInfo,
    defs: &HashMap<i64, TaskDef>,
    data: &ro3_data::GameData,
) -> Vec<TaskInfo> {
    let mut changed = Vec::new();
    for info in book.infos.values_mut() {
        if info.status != TASK_RUNNING {
            continue;
        }
        let Some(def) = defs.get(&info.task_id) else {
            continue;
        };
        let mut advanced = false;
        for (index, target) in def.targets.iter().enumerate() {
            let needed = onepiece_needed(data, target);
            if needed <= 0 || index >= info.complete_num.len() || info.complete_num[index] >= needed
            {
                continue;
            }
            info.complete_num[index] += 1;
            advanced = true;
        }
        if advanced {
            let complete = !def.targets.is_empty()
                && def.targets.iter().enumerate().all(|(index, target)| {
                    let needed = onepiece_needed(data, target);
                    let current = info.complete_num.get(index).copied().unwrap_or(0);
                    if needed > 0 {
                        current >= needed
                    } else {
                        supported_target(target) && current >= required(target)
                    }
                });
            if complete {
                info.status = TASK_FINISH;
            }
            changed.push(info.clone());
        }
    }
    changed
}

fn career_descendant(data: &ro3_data::GameData, mut career: i32, ancestor: i32) -> bool {
    let mut seen = HashSet::new();
    while seen.insert(career) {
        let Some(row) = data.row("JobConfig", i64::from(career)) else {
            break;
        };
        career = int(row, "_iParentId") as i32;
        if career == ancestor {
            return true;
        }
        if career <= 0 {
            break;
        }
    }
    false
}

fn passive_value(
    data: &ro3_data::GameData,
    delivered_tasks: &HashSet<i64>,
    role: &ro3_db::RoleRow,
    skills: &DbSkillData,
    items: &[ro3_db::ItemRow],
    skill_index: &crate::skills::SkillIndex,
    target: &[i64],
) -> i64 {
    match target.first().copied() {
        Some(TARGET_BASE_LEVEL) => i64::from(role.level),
        Some(TARGET_SKILL_POINTS) => {
            i64::from(crate::skills::spent_points(skill_index, role, skills))
        }
        Some(TARGET_STAT_POINTS) => role
            .stats
            .iter()
            .map(|value| i64::from((*value - 1).max(0)))
            .sum(),
        Some(TARGET_JOB_RANK) => data
            .row("JobConfig", i64::from(role.career))
            .map_or(0, |row| int(row, "_iJobRank")),
        Some(TARGET_JOB_CHANGE) => i64::from(career_descendant(
            data,
            role.career,
            target.get(1).copied().unwrap_or(0) as i32,
        )),
        Some(TARGET_TASK_DONE) => {
            i64::from(delivered_tasks.contains(&target.get(1).copied().unwrap_or(0)))
        }
        Some(TARGET_COLLECT | TARGET_SUBMIT) => {
            if target.len() < 3
                || (target[0] == TARGET_SUBMIT && (target.len() < 4 || target[3] != 1))
            {
                0
            } else {
                items
                    .iter()
                    .filter(|item| item.entry as i64 == target[1])
                    .map(|item| i64::from(item.stack))
                    .sum()
            }
        }
        Some(TARGET_EQUIPMENT_QUALITY) if target.len() == 3 => items
            .iter()
            .filter(|item| {
                item.grid > 0
                    && data
                        .row("ItemConfig", i64::from(item.entry))
                        .is_some_and(|row| {
                            int(row, "_iType") == 5 && int(row, "_iQuality") >= target[1]
                        })
            })
            .count() as i64,
        _ => 0,
    }
}

pub(crate) fn evaluate_passive_tasks(
    data: &ro3_data::GameData,
    defs: &HashMap<i64, TaskDef>,
    book: &mut DbTaskInfo,
    role: &ro3_db::RoleRow,
    skills: &DbSkillData,
    items: &[ro3_db::ItemRow],
) -> Vec<TaskInfo> {
    let skill_index = crate::skills::SkillIndex::new(data);
    let delivered_tasks: HashSet<i64> = book
        .complete_task_num
        .iter()
        .filter_map(|(id, count)| (*count > 0).then_some(*id))
        .chain(
            book.infos
                .iter()
                .filter_map(|(id, info)| (info.status == TASK_STATUS_DELIVERY).then_some(*id)),
        )
        .collect();
    let mut changed = Vec::new();
    for info in book.infos.values_mut() {
        if info.status != TASK_RUNNING {
            continue;
        }
        let Some(def) = defs.get(&info.task_id) else {
            continue;
        };
        let mut advanced = false;
        for (index, target) in def.targets.iter().enumerate() {
            if index >= info.complete_num.len()
                || !matches!(
                    target.first().copied(),
                    Some(
                        TARGET_BASE_LEVEL
                            | TARGET_JOB_CHANGE
                            | TARGET_SKILL_POINTS
                            | TARGET_STAT_POINTS
                            | TARGET_TASK_DONE
                            | TARGET_JOB_RANK
                            | TARGET_COLLECT
                            | TARGET_SUBMIT
                            | TARGET_EQUIPMENT_QUALITY
                    )
                )
            {
                continue;
            }
            let needed = required(target);
            if needed <= 0 {
                continue;
            }
            let value = passive_value(
                data,
                &delivered_tasks,
                role,
                skills,
                items,
                &skill_index,
                target,
            )
            .min(needed);
            if value > info.complete_num[index] {
                info.complete_num[index] = value;
                advanced = true;
            }
        }
        if advanced {
            if !def.targets.is_empty()
                && def.targets.iter().all(|target| supported_target(target))
                && def.targets.iter().enumerate().all(|(index, target)| {
                    info.complete_num.get(index).copied().unwrap_or(0) >= required(target)
                })
            {
                info.status = TASK_FINISH;
            }
            changed.push(info.clone());
        }
    }
    changed
}

/// `106901` reads today's Bonus Time seconds for daily tracking quests and lifetime
/// `SumHighMultiplierTime` for ordinary quests; `106906` is vigor spent today.
pub(crate) fn evaluate_day_counter_tasks(
    defs: &HashMap<i64, TaskDef>,
    book: &mut DbTaskInfo,
    afk_seconds: Option<i64>,
    lifetime_afk_seconds: Option<i64>,
    vigor_spent: Option<i64>,
) -> Vec<TaskInfo> {
    let mut changed = Vec::new();
    for info in book.infos.values_mut() {
        if info.status != TASK_RUNNING {
            continue;
        }
        let Some(def) = defs.get(&info.task_id) else {
            continue;
        };
        let afk_seconds = if def.task_type == 5 {
            afk_seconds
        } else {
            lifetime_afk_seconds
        };
        let mut advanced = false;
        for (index, target) in def.targets.iter().enumerate() {
            if index >= info.complete_num.len() {
                continue;
            }
            let value = match target.first().copied() {
                Some(TARGET_AFK_TIME) => afk_seconds.map(|seconds| seconds.div_euclid(60) * 60),
                Some(TARGET_RESTRICT_USE) => vigor_spent,
                _ => continue,
            };
            let Some(value) = value else {
                continue;
            };
            let needed = required(target);
            if needed <= 0 {
                continue;
            }
            let next = info.complete_num[index].max(value.max(0).min(needed));
            if info.complete_num[index] != next {
                info.complete_num[index] = next;
                advanced = true;
            }
        }
        if advanced {
            if !def.targets.is_empty()
                && def.targets.iter().all(|target| supported_target(target))
                && def.targets.iter().enumerate().all(|(index, target)| {
                    info.complete_num.get(index).copied().unwrap_or(0) >= required(target)
                })
            {
                info.status = TASK_FINISH;
            }
            changed.push(info.clone());
        }
    }
    changed
}

pub(crate) fn advance_party_afk_targets(
    defs: &HashMap<i64, TaskDef>,
    book: &mut DbTaskInfo,
    minutes: i64,
) -> Vec<TaskInfo> {
    if minutes <= 0 {
        return Vec::new();
    }
    let mut changed = Vec::new();
    for info in book.infos.values_mut() {
        if info.status != TASK_RUNNING {
            continue;
        }
        let Some(def) = defs.get(&info.task_id) else {
            continue;
        };
        let mut advanced = false;
        for (index, target) in def.targets.iter().enumerate() {
            if index >= info.complete_num.len()
                || target.len() != 2
                || target[0] != TARGET_CONNECT_AFK
            {
                continue;
            }
            let needed = required(target);
            if needed <= 0 || info.complete_num[index] >= needed {
                continue;
            }
            info.complete_num[index] = info.complete_num[index].saturating_add(minutes).min(needed);
            advanced = true;
        }
        if advanced {
            if !def.targets.is_empty()
                && def.targets.iter().all(|target| supported_target(target))
                && def.targets.iter().enumerate().all(|(index, target)| {
                    info.complete_num.get(index).copied().unwrap_or(0) >= required(target)
                })
            {
                info.status = TASK_FINISH;
            }
            changed.push(info.clone());
        }
    }
    changed
}

pub(crate) fn advance_interact_targets(
    book: &mut DbTaskInfo,
    defs: &HashMap<i64, TaskDef>,
    interaction_id: i32,
    goal_count: i32,
) -> Vec<TaskInfo> {
    let mut changed = Vec::new();
    if goal_count <= 0 {
        return changed;
    }
    for info in book.infos.values_mut() {
        if info.status != TASK_RUNNING {
            continue;
        }
        let Some(def) = defs.get(&info.task_id) else {
            continue;
        };
        let mut advanced = false;
        for (index, target) in def.targets.iter().enumerate() {
            if index >= info.complete_num.len()
                || target.len() != 3
                || target[0] != TARGET_CLIENT_INTERACT
                || target[1] != i64::from(interaction_id)
                || target[2] != i64::from(goal_count)
            {
                continue;
            }
            info.complete_num[index] = i64::from(goal_count);
            advanced = true;
        }
        if advanced {
            if !def.targets.is_empty()
                && def.targets.iter().all(|target| supported_target(target))
                && def.targets.iter().enumerate().all(|(index, target)| {
                    info.complete_num.get(index).copied().unwrap_or(0) >= required(target)
                })
            {
                info.status = TASK_FINISH;
            }
            changed.push(info.clone());
        }
    }
    changed
}

/// `TaskService.Complete`: every supported objective has reached its required count.
fn completed_targets(def: &TaskDef, info: &TaskInfo) -> bool {
    !def.targets.is_empty()
        && def.targets.len() == info.complete_num.len()
        && def
            .targets
            .iter()
            .zip(&info.complete_num)
            .all(|(target, count)| {
                supported_target(target) && required(target) > 0 && *count == required(target)
            })
}

fn targets_supported(def: &TaskDef) -> bool {
    !def.targets.is_empty()
        && def
            .targets
            .iter()
            .all(|target| supported_target(target) && required(target) > 0)
}

fn submission_costs(data: &ro3_data::GameData, def: &TaskDef) -> Option<Vec<(i32, i32)>> {
    let mut costs = Vec::new();
    for target in &def.targets {
        if target.first().copied() != Some(TARGET_SUBMIT) {
            continue;
        }
        if target.len() != 4 || target[3] != 1 {
            return None;
        }
        let item = i32::try_from(target[1]).ok()?;
        let count = i32::try_from(target[2]).ok()?;
        if item <= 0 || count <= 0 || data.row("ItemConfig", i64::from(item)).is_none() {
            return None;
        }
        costs.push((item, count));
    }
    Some(costs)
}

fn within_horizontal_reach(pos: [f32; 3], x: f32, z: f32, reach_squared: f32) -> bool {
    pos.into_iter().all(|value| value.is_finite()) && x.is_finite() && z.is_finite() && {
        let dx = pos[0] - x;
        let dz = pos[2] - z;
        dx * dx + dz * dz <= reach_squared
    }
}

fn near(pos: [f32; 3], x: f32, z: f32) -> bool {
    within_horizontal_reach(pos, x, z, NPC_REACH_SQUARED)
}

fn interaction_npc_near(map: &MapWorld, npc_id: i64, pos: [f32; 3]) -> bool {
    map.npcs
        .iter()
        .filter(|npc| i64::from(npc.npc_id) == npc_id)
        .any(|npc| within_horizontal_reach(pos, npc.x, npc.z, 15.0 * 15.0))
        || map.task_npc_points.get(&npc_id).is_some_and(|points| {
            points
                .iter()
                .any(|point| within_horizontal_reach(pos, point.x, point.z, 15.0 * 15.0))
        })
}

fn region_contains(map: &MapWorld, area_id: i64, pos: [f32; 3]) -> bool {
    map.regions
        .get(&area_id)
        .is_some_and(|region| region.near(pos))
}

// Accept/delivery carry the configured NPC id, not the scene entity uid.
fn npc_position(
    map: &MapWorld,
    args: &[i64],
    requested_npc_id: i64,
    pos: [f32; 3],
    loading: bool,
) -> Option<(f32, f32)> {
    if loading || args.len() < 5 || map.scene != args[2] {
        return None;
    }
    if let Some(npc) = map.npcs.iter().find(|npc| {
        i64::from(npc.npc_id) == args[1]
            && i64::from(npc.npc_id) == requested_npc_id
            && npc.scene == args[2]
    }) {
        return near(pos, npc.x, npc.z).then_some((npc.x, npc.z));
    }
    if requested_npc_id == args[1] {
        if let Some(point) = map
            .task_npc_points
            .get(&args[1])
            .and_then(|points| points.iter().find(|point| near(pos, point.x, point.z)))
        {
            return Some((point.x, point.z));
        }
    }
    if requested_npc_id != 0 {
        return None;
    }
    let point = map
        .points
        .iter()
        .find(|(id, _)| (**id) == args[3])
        .map(|(_, point)| point)?;
    near(pos, point.x, point.z).then_some((point.x, point.z))
}

fn dialog_matches(
    map: &MapWorld,
    target: &[i64],
    req: &ClientNpcInteractReq,
    pos: [f32; 3],
    loading: bool,
) -> bool {
    if loading
        || target.len() != 4
        || target[0] != TARGET_DIALOG
        || target[2] != map.scene
        || target[3] != i64::from(req.dialog_id)
    {
        return false;
    }
    let npc = map.npcs.iter().find(|npc| npc.uid == req.npc_uid);
    let npc_match = npc.is_some_and(|npc| {
        i64::from(npc.npc_id) == target[1] && npc.scene == map.scene && near(pos, npc.x, npc.z)
    });
    let point_match = map.points.iter().any(|(id, point)| {
        (*id) == target[1] && (*id) == req.areapointid && near(pos, point.x, point.z)
    });
    npc_match || point_match
}

fn client_story_dialog_matches(
    data: &ro3_data::GameData,
    def: &TaskDef,
    map: &MapWorld,
    target: &[i64],
    req: &ClientNpcInteractReq,
    loading: bool,
) -> bool {
    if loading
        || def.task_type != 1
        || target.len() != 4
        || target[0] != TARGET_DIALOG
        || target[1] <= 0
        || target[2] != map.scene
        || target[3] != i64::from(req.dialog_id)
        || (req.npc_uid == 0 && req.areapointid != target[1])
    {
        return false;
    }
    if map.points.contains_key(&target[1])
        || map
            .npcs
            .iter()
            .any(|npc| i64::from(npc.npc_id) == target[1])
        || map.task_npc_points.contains_key(&target[1])
    {
        return false;
    }
    let virtual_point = target[1] == target[3] && data.row("DialogueConfig", target[3]).is_some();
    let client_npc = data.row("NPCConfig", target[1]).is_some();
    virtual_point || client_npc
}

fn normalize(index: &TaskIndex, book: &mut DbTaskInfo) -> bool {
    let defs = &index.defs;
    let before = book.encode_to_vec();
    let unknown: Vec<i64> = book
        .infos
        .keys()
        .filter(|id| !defs.contains_key(id))
        .copied()
        .collect();
    if !unknown.is_empty() {
        warn!(
            task_ids = ?unknown,
            "preserving task progress missing from the current export"
        );
    }
    for (id, info) in &mut book.infos {
        let Some(def) = defs.get(id) else {
            continue;
        };
        let slots = def.targets.len().max(1);
        info.complete_num.resize(slots, 0);
        book.complete_task_num.entry(*id).or_insert(0);
    }
    book.encode_to_vec() != before
}

pub(crate) async fn load_task_book(
    state: &LoopState,
    role: i64,
) -> Result<(DbTaskInfo, Option<Vec<u8>>), ro3_db::DbError> {
    let raw = state
        .roles
        .db()
        .read(move |conn| {
            let raw: Option<Vec<u8>> = conn
                .query_row("SELECT task_book FROM role WHERE id = ?1", [role], |row| {
                    row.get::<_, Option<Vec<u8>>>(0)
                })
                .optional()?
                .flatten();
            Ok(raw)
        })
        .await?;
    let mut book = match raw.as_deref() {
        Some(bytes) => DbTaskInfo::decode(bytes)
            .map_err(|error| ro3_db::DbError::Commit(format!("invalid task book: {error}")))?,
        None => DbTaskInfo::default(),
    };
    let mut stored_raw = raw;
    if normalize(&state.task_index, &mut book) {
        let bytes = book.encode_to_vec();
        save_task_book(state.roles.db(), role, stored_raw.clone(), bytes.clone()).await?;
        stored_raw = Some(bytes);
    }
    Ok((book, stored_raw))
}

pub(crate) async fn save_task_book(
    db: &ro3_db::Db,
    role: i64,
    expected: Option<Vec<u8>>,
    bytes: Vec<u8>,
) -> Result<(), ro3_db::DbError> {
    db.write(move |conn| {
        let changed = conn.execute(
            "UPDATE role SET task_book = ?2 WHERE id = ?1 AND task_book IS ?3",
            rusqlite::params![role, bytes, expected],
        )?;
        if changed != 1 {
            return Err(ro3_db::DbError::Commit(
                "task-book revision conflict".into(),
            ));
        }
        Ok(())
    })
    .await
}

fn replace_bag(
    conn: &rusqlite::Connection,
    role: i64,
    items: &[ro3_db::ItemRow],
    currency: &[(i32, i64)],
) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM item WHERE role_id = ?1", [role])?;
    for item in items {
        let attrs = serde_json::to_string(&item.attrs)
            .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
        let enchantments = serde_json::to_string(&item.enchantments)
            .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
        conn.execute(
            "INSERT INTO item(role_id,guid,entry,stack,pack,sort,expire_tm,is_locked,grid,attrs,enchantments,
                              bind_type,bind_expire)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
            rusqlite::params![
                role,
                item.guid,
                item.entry,
                item.stack,
                item.pack,
                item.sort,
                item.expire_tm,
                item.is_locked,
                item.grid,
                attrs,
                enchantments,
                item.bind_type,
                item.bind_expire
            ],
        )?;
    }
    conn.execute("DELETE FROM currency WHERE role_id = ?1", [role])?;
    for (entry, amount) in currency {
        conn.execute(
            "INSERT INTO currency(role_id,entry,amount) VALUES(?1,?2,?3)",
            rusqlite::params![role, entry, amount],
        )?;
    }
    Ok(())
}

fn task_receipt(
    role: &ro3_db::RoleRow,
    task_id: i64,
    expected: &Option<Vec<u8>>,
    costs: &[(i32, i32)],
    ordinary: &[(i64, i64)],
    exp: i64,
    now: u64,
) -> ro3_db::EconomyCommit {
    use sha2::{Digest, Sha256};
    let revision = expected
        .as_deref()
        .map(|bytes| hex::encode(Sha256::digest(bytes)))
        .unwrap_or_default();
    let source_key = format!("task:{}:{task_id}:{revision}:{now}", role.id);
    let intent = serde_json::json!({
        "task_id": task_id,
        "costs": costs,
        "items": ordinary,
        "base_exp": exp,
    });
    let outcome = serde_json::json!({"result": 0, "task_id": task_id});
    ro3_db::EconomyCommit {
        operation_id: source_key.clone(),
        actor_account: role.account.clone(),
        actor_role: role.id,
        command_kind: "cd13a/task-delivery".into(),
        request_fingerprint: hex::encode(Sha256::digest(
            format!("{task_id}:{revision}").as_bytes(),
        )),
        source_key,
        intent_hash: hex::encode(Sha256::digest(
            serde_json::to_vec(&intent).unwrap_or_default(),
        )),
        intent_payload: serde_json::to_vec(&intent).unwrap_or_default(),
        outcome: serde_json::to_vec(&outcome).unwrap_or_default(),
        child_receipts: Vec::new(),
        before_revisions: serde_json::json!([
            "task_book",
            "progress",
            "bag",
            "currency",
            "daily",
            "stage",
            "growth"
        ])
        .to_string(),
        after_revisions: serde_json::json!([
            "task_book",
            "progress",
            "bag",
            "currency",
            "daily",
            "stage",
            "growth"
        ])
        .to_string(),
        leg_count: 7,
        effective_utc_ms: now as i64,
    }
}

async fn persist_delivery(
    db: &ro3_db::Db,
    role: i64,
    expected: Option<Vec<u8>>,
    book: &DbTaskInfo,
    level: i32,
    exp: i64,
    job_level: i32,
    job_exp: i64,
    items: &[ro3_db::ItemRow],
    currency: &[(i32, i64)],
    daily: &ro3_proto::romsg::DbDailyActivityInfo,
    stage: &ro3_proto::romsg::DbStageRewardInfo,
    growth: &ro3_proto::romsg::DbGrowthClassInfo,
    daily_epoch: i64,
    weekly_epoch: i64,
    receipt: ro3_db::EconomyCommit,
) -> Result<(), ro3_db::DbError> {
    let bytes = book.encode_to_vec();
    let daily = daily.encode_to_vec();
    let stage = stage.encode_to_vec();
    let growth = growth.encode_to_vec();
    let items = items.to_vec();
    let currency = currency.to_vec();
    db.write(move |conn| {
        let appended = ro3_db::append_economy_receipt_in(conn, &receipt)?;
        if matches!(appended, ro3_db::EconomyAppend::Replay(_)) {
            return Ok(());
        }
        let changed = conn.execute(
            "UPDATE role SET task_book=?2,level=?3,exp=?4,job_level=?5,job_exp=?6,
             daily_activity=?8,stage_rewards=?9,growth_class=?10
             WHERE id=?1 AND task_book IS ?7",
            rusqlite::params![
                role, bytes, level, exp, job_level, job_exp, expected, daily, stage, growth
            ],
        )?;
        if changed != 1 {
            return Err(ro3_db::DbError::Commit(
                "task-book revision conflict".into(),
            ));
        }
        replace_bag(conn, role, &items, &currency)?;
        ro3_db::roles::save_activity_epoch_in(conn, role, daily_epoch, weekly_epoch)?;
        Ok(())
    })
    .await
}

fn consume(items: &mut Vec<ro3_db::ItemRow>, costs: &[(i32, i32)]) -> bool {
    for (entry, count) in costs {
        let mut left = i64::from(*count);
        let have: i64 = items
            .iter()
            .filter(|item| item.entry == *entry)
            .map(|item| i64::from(item.stack))
            .sum();
        if have < left {
            return false;
        }
        for item in items.iter_mut().filter(|item| item.entry == *entry) {
            let take = left.min(i64::from(item.stack));
            item.stack -= take as i32;
            left -= take;
            if left == 0 {
                break;
            }
        }
    }
    items.retain(|item| item.stack > 0);
    true
}

fn accept_refusal(
    data: &ro3_data::GameData,
    defs: &HashMap<i64, TaskDef>,
    book: &DbTaskInfo,
    req: &TaskAcceptReq,
    map: &MapWorld,
    pos: [f32; 3],
    loading: bool,
) -> i32 {
    match defs.get(&req.id) {
        None => ERROR_TASK_NO_CONFIG,
        Some(_) if book.infos.get(&req.id).is_some_and(active) => ERROR_TASK_EXISTS,
        Some(def) if delivered(book, def.id) || !matches!(def.accept, 2 | 3) => ERROR_TASK_STATUS,
        Some(def) if !def.pre.iter().all(|pre| prerequisite_delivered(book, *pre)) => {
            ERROR_TASK_PREREQUISITE
        }
        Some(def) if def.condition != 0 || !accept_actions_supported(data, def) => {
            ERROR_TASK_REQUIREMENTS
        }
        Some(def) if def.accept == 2 => {
            if npc_position(map, &def.accept_args, req.npc_id, pos, loading).is_some() {
                0
            } else {
                ERROR_TASK_REQUIREMENTS
            }
        }
        Some(_) => 0,
    }
}

fn advance_dialog(
    data: &ro3_data::GameData,
    book: &mut DbTaskInfo,
    defs: &HashMap<i64, TaskDef>,
    map: &MapWorld,
    req: &ClientNpcInteractReq,
    pos: [f32; 3],
    loading: bool,
) -> Vec<TaskInfo> {
    let mut changed = Vec::new();
    for info in book
        .infos
        .values_mut()
        .filter(|info| info.status == TASK_RUNNING)
    {
        let Some(def) = defs.get(&info.task_id) else {
            continue;
        };
        let mut moved = false;
        for (index, target) in def.targets.iter().enumerate() {
            if index >= info.complete_num.len()
                || !(dialog_matches(map, target, req, pos, loading)
                    || client_story_dialog_matches(data, def, map, target, req, loading))
            {
                continue;
            }
            let next = info.complete_num[index]
                .saturating_add(1)
                .min(required(target));
            if next > info.complete_num[index] {
                info.complete_num[index] = next;
                moved = true;
            }
        }
        if moved {
            if completed_targets(def, info) {
                info.status = TASK_FINISH;
            }
            changed.push(info.clone());
        }
    }
    changed
}

pub fn is_task_message(msg_id: u32) -> bool {
    matches!(
        msg_id,
        TASK_ACCEPT
            | TASK_GIVE_UP
            | TASK_RESET
            | TASK_DELIVERY
            | TASK_FOLLOW
            | CLIENT_NPC_INTERACT
            | TASK_NPC_CHAT
            | TASK_SELECT_BRANCH
            | CLIENT_ENTER_AREA
            | TRIGGER_TASK_EVENT
            | TASK_TRACK_TELEPORT
            | FINISH_PYD_TASK
    )
}

impl LoopState {
    /// Reconciles quests accepted after a special dungeon was already cleared.
    pub(crate) async fn refresh_special_dungeon_tasks(&mut self, session_id: u64) {
        if !self.world_data.data().has_table("TaskConfig") {
            return;
        }
        if !self.task_index.defs.values().any(|def| {
            def.targets.iter().any(|target| {
                matches!(
                    target.first().copied(),
                    Some(
                        TARGET_TOWER_JOIN
                            | TARGET_TOWER_WIN
                            | TARGET_TOWER_FLOOR
                            | TARGET_TOWER_FLOOR_REACHED
                            | TARGET_VALHALLA_LAYER
                    )
                )
            })
        }) {
            return;
        }
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return;
        };
        let (raw, task) = tokio::join!(
            self.roles.load_dungeon_state(role_id),
            load_task_book(self, role_id)
        );
        let Ok(Some(raw)) = raw else {
            return;
        };
        let state = match crate::dungeons::DungeonState::decode(&raw) {
            Ok(state) => state,
            Err(error) => {
                warn!(role = role_id, %error, "special dungeon task refresh found corrupt state");
                return;
            }
        };
        let Ok((mut book, expected)) = task else {
            return;
        };
        let changed = advance_special_dungeon_tasks(
            self.world_data.data(),
            &self.task_index.defs,
            &mut book,
            &state,
            None,
        );
        if changed.is_empty() {
            return;
        }
        let bytes = book.encode_to_vec();
        if let Err(error) = save_task_book(self.roles.db(), role_id, expected, bytes.clone()).await
        {
            warn!(role = role_id, %error, "special dungeon task refresh save failed");
            return;
        }
        self.store_task(session_id, book, Some(bytes));
        self.send_task_increment(session_id, changed, Vec::new());
        self.send_function_sync(session_id);
        self.request_task_settle(session_id);
    }

    pub(crate) async fn handle_task_message(
        &mut self,
        session_id: u64,
        msg_id: u32,
        body: &[u8],
    ) -> Result<(), String> {
        match msg_id {
            TASK_ACCEPT => self.task_accept(session_id, body).await,
            TASK_GIVE_UP => self.task_give_up(session_id, body).await,
            TASK_RESET => self.task_reset(session_id, body).await,
            TASK_DELIVERY => self.task_delivery(session_id, body).await,
            TASK_FOLLOW => self.task_follow(session_id, body).await,
            CLIENT_NPC_INTERACT => self.task_dialog(session_id, body).await,
            TASK_NPC_CHAT => self.task_npc_chat(session_id, body).await,
            TASK_SELECT_BRANCH => self.task_select_branch(session_id, body).await,
            CLIENT_ENTER_AREA => self.task_enter_area(session_id, body).await,
            TRIGGER_TASK_EVENT => self.task_trigger_event(session_id, body).await,
            TASK_TRACK_TELEPORT => self.task_track_teleport(session_id, body).await,
            FINISH_PYD_TASK => self.task_finish_pyd(session_id, body).await,
            _ => Ok(()),
        }
    }

    pub(crate) fn task_entry(&self, session_id: u64) -> Option<(DbTaskInfo, Option<Vec<u8>>)> {
        self.sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .and_then(|role| role.task_book.clone())
    }

    fn task_book(&self, session_id: u64) -> DbTaskInfo {
        self.task_entry(session_id)
            .map(|entry| entry.0)
            .unwrap_or_default()
    }

    pub(crate) fn store_task(&mut self, session_id: u64, book: DbTaskInfo, raw: Option<Vec<u8>>) {
        if let Some(role) = self
            .sessions
            .get_mut(&session_id)
            .and_then(|session| session.role.as_mut())
        {
            role.task_book = Some((book, raw));
        }
    }

    fn auto_accept_tasks(&self, book: &mut DbTaskInfo, role: &crate::RoleInWorld) -> Vec<i64> {
        let mut accepted = Vec::new();
        let defs = self.task_index.defs.clone();
        for def in defs.values() {
            if def.accept != 1 || !matches!(def.task_type, 1 | 2 | 18 | 19) {
                continue;
            }
            if book.infos.get(&def.id).is_some_and(active) || delivered(book, def.id) {
                continue;
            }
            if !def.pre.iter().all(|pre| prerequisite_delivered(book, *pre)) {
                continue;
            }
            let context = crate::FunctionContext {
                data: self.world_data.data(),
                role: &role.row,
                items: &role.items,
                currency: &role.currency,
                task_book: Some(book),
                server_start_secs: self.config.server_open_time_secs,
                now_secs: crate::now_secs(),
            };
            if def.condition != 0 && !crate::function_condition(&context, def.condition, 0) {
                continue;
            }
            if !accept_actions_supported(self.world_data.data(), def)
                || !targets_supported(def)
                || delivery_actions(self.world_data.data(), def).is_none()
                || submission_costs(self.world_data.data(), def).is_none()
            {
                continue;
            }
            book.infos.insert(
                def.id,
                TaskInfo {
                    task_id: def.id,
                    status: TASK_RUNNING,
                    complete_num: vec![0; def.targets.len().max(1)],
                    start_time: crate::now_secs() as i64,
                    ..Default::default()
                },
            );
            book.complete_task_num.entry(def.id).or_insert(0);
            accepted.push(def.id);
        }
        for row in self.world_data.data().table("DailyActivityConfig").values() {
            let activity_id = ro3_data::int(row, "_iID") as i32;
            let weekly_count = ro3_data::int(row, "_iCount");
            let Some(activity) = role.daily_activity.activity_data.get(&activity_id) else {
                continue;
            };
            if activity_id <= 0
                || weekly_count <= 0
                || i64::from(activity.task_complete_times) >= weekly_count
                || activity.activity_state != 1
            {
                continue;
            }
            let Some(tasks) = row
                .get("_kTaskProgress")
                .and_then(serde_json::Value::as_array)
            else {
                continue;
            };
            for task_id in tasks.iter().filter_map(ro3_data::int_value) {
                let Some(def) = defs.get(&task_id) else {
                    continue;
                };
                if def.task_type != 5
                    || book.infos.get(&def.id).is_some_and(active)
                    || delivered(book, def.id)
                    || !def.pre.iter().all(|pre| prerequisite_delivered(book, *pre))
                    || !accept_actions_supported(self.world_data.data(), def)
                    || !targets_supported(def)
                    || delivery_actions(self.world_data.data(), def).is_none()
                    || submission_costs(self.world_data.data(), def).is_none()
                {
                    continue;
                }
                let context = crate::FunctionContext {
                    data: self.world_data.data(),
                    role: &role.row,
                    items: &role.items,
                    currency: &role.currency,
                    task_book: Some(book),
                    server_start_secs: self.config.server_open_time_secs,
                    now_secs: crate::now_secs(),
                };
                if def.condition != 0 && !crate::function_condition(&context, def.condition, 0) {
                    continue;
                }
                book.infos.insert(
                    def.id,
                    TaskInfo {
                        task_id: def.id,
                        status: TASK_RUNNING,
                        complete_num: vec![0; def.targets.len().max(1)],
                        start_time: crate::now_secs() as i64,
                        ..Default::default()
                    },
                );
                book.complete_task_num.entry(def.id).or_insert(0);
                accepted.push(def.id);
            }
        }
        accepted
    }

    pub(crate) fn request_task_settle(&mut self, session_id: u64) {
        if self.task_entry(session_id).is_some() {
            self.task_settle_pending.insert(session_id);
        }
    }

    pub(crate) async fn settle_pending_tasks(&mut self) {
        let pending = std::mem::take(&mut self.task_settle_pending);
        for session_id in pending {
            self.settle_tasks(session_id).await;
        }
    }

    /// Fixed-point task reconciliation: passive targets, completion, auto delivery and
    /// auto accept repeat until stable, with one coalesced 5027 at the end.
    pub(crate) async fn settle_tasks(&mut self, session_id: u64) {
        if !self.world_data.data().has_table("TaskConfig") {
            return;
        }
        if !self.task_settling.insert(session_id) {
            self.task_settle_pending.insert(session_id);
            return;
        }
        for round in 0..64 {
            let Some((mut book, raw)) = self.task_entry(session_id) else {
                break;
            };
            let Some(role) = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.clone())
            else {
                break;
            };
            let mut changed = evaluate_passive_tasks(
                self.world_data.data(),
                &self.task_index.defs,
                &mut book,
                &role.row,
                &role.skills,
                &role.items,
            );
            for info in book.infos.values_mut() {
                if info.status == TASK_RUNNING
                    && self
                        .task_index
                        .defs
                        .get(&info.task_id)
                        .is_some_and(|def| completed_targets(def, info))
                {
                    info.status = TASK_FINISH;
                    changed.push(info.clone());
                }
            }
            let mut moved = !changed.is_empty();
            if moved {
                self.send_task_increment(session_id, changed, Vec::new());
                let bytes = book.encode_to_vec();
                if let Err(error) =
                    save_task_book(self.roles.db(), role.row.id, raw, bytes.clone()).await
                {
                    warn!(role = role.row.id, %error, "task settle save failed");
                    self.task_settle_sync.remove(&session_id);
                    break;
                }
                self.store_task(session_id, book.clone(), Some(bytes));
            }

            let auto_deliver: Vec<i64> = book
                .infos
                .values()
                .filter(|info| {
                    info.status == TASK_FINISH
                        && self
                            .task_index
                            .defs
                            .get(&info.task_id)
                            .is_some_and(|def| def.deliver == 1)
                })
                .map(|info| info.task_id)
                .collect();
            for task_id in auto_deliver {
                let request = TaskDeliveryReq {
                    req: vec![TaskDeliverySingleReq {
                        id: task_id,
                        npc_id: 0,
                    }],
                };
                let _ = self
                    .task_delivery_inner(session_id, &request.encode_to_vec(), true)
                    .await;
                moved |= self
                    .task_book(session_id)
                    .infos
                    .get(&task_id)
                    .is_some_and(|info| info.status == TASK_STATUS_DELIVERY);
            }

            let Some(role) = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.clone())
            else {
                break;
            };
            let mut book = self.task_book(session_id);
            let accepted = self.auto_accept_tasks(&mut book, &role);
            if !accepted.is_empty() {
                moved = true;
                let infos = accepted
                    .iter()
                    .filter_map(|id| book.infos.get(id).cloned())
                    .collect();
                self.send_task_increment(session_id, infos, Vec::new());
                let bytes = book.encode_to_vec();
                let expected = self.task_entry(session_id).and_then(|entry| entry.1);
                if let Err(error) =
                    save_task_book(self.roles.db(), role.row.id, expected, bytes.clone()).await
                {
                    warn!(role = role.row.id, %error, "task auto-accept save failed");
                    self.task_settle_sync.remove(&session_id);
                    break;
                }
                self.store_task(session_id, book, Some(bytes));
            }
            if !moved {
                break;
            }
            if round == 63 {
                warn!(session_id, "task settlement reached the 64-round limit");
            }
        }
        self.task_settling.remove(&session_id);
        if let Some((infos, counts)) = self.task_settle_sync.remove(&session_id) {
            self.send_task_increment(session_id, infos, counts);
        }
    }

    pub(crate) async fn tasks_login_sync(&mut self, session_id: u64) {
        if !self.world_data.data().has_table("TaskConfig") {
            return;
        }
        let Some(role_snapshot) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.clone())
        else {
            return;
        };
        let role_id = role_snapshot.row.id;
        match load_task_book(self, role_id).await {
            Ok((mut book, mut raw)) => {
                let original = book.clone();
                let auto_accepted = self.auto_accept_tasks(&mut book, &role_snapshot);
                let passive_changed = !evaluate_passive_tasks(
                    self.world_data.data(),
                    &self.task_index.defs,
                    &mut book,
                    &role_snapshot.row,
                    &role_snapshot.skills,
                    &role_snapshot.items,
                )
                .is_empty();
                let afk_seconds: (i64, i64) = self.wild_afk.get(&role_id).map_or((0, 0), |state| {
                    (
                        state.consumed_today_seconds,
                        state.info.sum_high_multiplier_time,
                    )
                });
                let vigor_spent = self.life_jobs.get(&role_id).map_or(0, |runtime| {
                    runtime
                        .state
                        .daily_energy_used(crate::now_secs() as i64, self.config.utc_offset_seconds)
                });
                let day_counter_changed = !evaluate_day_counter_tasks(
                    &self.task_index.defs,
                    &mut book,
                    Some(afk_seconds.0),
                    Some(afk_seconds.1),
                    Some(vigor_spent),
                )
                .is_empty();
                if !auto_accepted.is_empty() || passive_changed || day_counter_changed {
                    let bytes = book.encode_to_vec();
                    match save_task_book(self.roles.db(), role_id, raw.clone(), bytes.clone()).await
                    {
                        Ok(()) => raw = Some(bytes),
                        Err(error) => {
                            warn!(role = role_id, %error, "task login reconciliation save failed");
                            book = original;
                        }
                    }
                }
                self.store_task(session_id, book.clone(), raw);
                self.send_task_full(session_id, book);
            }
            Err(error) => warn!(role = role_id, %error, "task-book load failed"),
        }
    }

    pub(crate) fn tasks_reconnect_sync(&mut self, session_id: u64) {
        if !self.world_data.data().has_table("TaskConfig") {
            return;
        }
        if let Some((book, _)) = self.task_entry(session_id) {
            self.send_task_full(session_id, book);
        }
    }

    pub(crate) fn dungeon_run_task(&self, session_id: u64) -> Option<TaskInfo> {
        let run_id = self.guild_challenge_run_id(session_id)?;
        let run = self.guild_challenge.runs.get(&run_id)?;
        if run.settled {
            return None;
        }
        let role = self.sessions.get(&session_id)?.role.as_ref()?;
        if role.instance_id != run_id || role.scene != run.scene {
            return None;
        }
        let whale = run.whale?;
        let passed = if role.scene == whale.head {
            whale.passed
        } else {
            0
        };
        let passed = usize::try_from(passed).unwrap_or(0);
        let chain = dungeon_task_chain(self.world_data.data(), &self.task_index.defs, role.scene);
        for (index, def) in chain.iter().enumerate() {
            let counts = def
                .targets
                .iter()
                .map(|target| {
                    let required = target.last().copied().unwrap_or(0);
                    let count = if index < passed {
                        required
                    } else if index == passed
                        && target.first() == Some(&200003)
                        && role.scene == whale.head
                    {
                        i64::from(whale.weak).clamp(0, required)
                    } else {
                        0
                    };
                    count
                })
                .collect::<Vec<_>>();
            if counts
                .iter()
                .zip(&def.targets)
                .all(|(count, target)| count == target.last().unwrap_or(&0))
            {
                continue;
            }
            return Some(TaskInfo {
                task_id: def.id,
                status: TASK_RUNNING,
                complete_num: counts,
                ..Default::default()
            });
        }
        None
    }

    pub(crate) fn sync_dungeon_task(&mut self, session_id: u64) {
        if let Some((book, _)) = self.task_entry(session_id) {
            self.send_task_full(session_id, book);
        }
    }

    pub(crate) fn sync_guild_challenge_dungeon_tasks(&mut self, run_id: i64) {
        let Some(run) = self.guild_challenge.runs.get(&run_id).cloned() else {
            return;
        };
        let recipients = self.guild_challenge_room_members(&run);
        for session_id in recipients {
            self.sync_dungeon_task(session_id);
        }
    }

    fn send_task_full(&mut self, session_id: u64, mut book: DbTaskInfo) {
        if let Some(extra) = self.dungeon_run_task(session_id) {
            book.infos.insert(extra.task_id, extra);
        }
        let version = self.next_sync_version(session_id, TASK_INFO_SYNC);
        let increment = DbTaskInfoIncrement {
            version,
            sync_all_mark: true,
            infos: book
                .infos
                .into_iter()
                .map(|(id, info)| {
                    (
                        id,
                        db_task_info_increment::InfosFieldIncrement {
                            value: Some(
                                db_task_info_increment::infos_field_increment::Value::All(info),
                            ),
                        },
                    )
                })
                .collect(),
            complete_task_num: book
                .complete_task_num
                .into_iter()
                .map(|(id, count)| {
                    (
                        id,
                        db_task_info_increment::CompleteTaskNumFieldIncrement {
                            value: Some(
                                db_task_info_increment::complete_task_num_field_increment::Value::All(
                                    count,
                                ),
                            ),
                        },
                    )
                })
                .collect(),
            npc_chat_ids: book
                .npc_chat_ids
                .into_iter()
                .map(|(id, value)| {
                    (
                        id,
                        db_task_info_increment::NpcChatIdsFieldIncrement {
                            value: Some(
                                db_task_info_increment::npc_chat_ids_field_increment::Value::All(
                                    value,
                                ),
                            ),
                        },
                    )
                })
                .collect(),
            quest_branch: Some(book.quest_branch),
            select_branch: book
                .select_branch
                .into_iter()
                .map(|(id, value)| {
                    (
                        id,
                        db_task_info_increment::SelectBranchFieldIncrement {
                            value: Some(
                                db_task_info_increment::select_branch_field_increment::Value::All(
                                    value,
                                ),
                            ),
                        },
                    )
                })
                .collect(),
            wait_select_branch: book
                .wait_select_branch
                .into_iter()
                .map(|(id, value)| {
                    (
                        id,
                        db_task_info_increment::WaitSelectBranchFieldIncrement {
                            value: Some(
                                db_task_info_increment::wait_select_branch_field_increment::Value::All(
                                    value,
                                ),
                            ),
                        },
                    )
                })
                .collect(),
        };
        self.send_game(session_id, TASK_INFO_SYNC, &increment);
    }

    pub(crate) fn send_task_increment(
        &mut self,
        session_id: u64,
        infos: Vec<TaskInfo>,
        counts: Vec<(i64, i32)>,
    ) {
        if infos.is_empty() && counts.is_empty() {
            return;
        }
        if self.task_settling.contains(&session_id) {
            let (pending_infos, pending_counts) =
                self.task_settle_sync.entry(session_id).or_default();
            let mut by_id = pending_infos
                .drain(..)
                .map(|info| (info.task_id, info))
                .collect::<BTreeMap<_, _>>();
            for info in infos {
                by_id.insert(info.task_id, info);
            }
            *pending_infos = by_id.into_values().collect();
            let mut counts_by_id = pending_counts.drain(..).collect::<BTreeMap<_, _>>();
            for (id, count) in counts {
                counts_by_id.insert(id, count);
            }
            *pending_counts = counts_by_id.into_iter().collect();
            return;
        }
        let version = self.next_sync_version(session_id, TASK_INFO_SYNC);
        let increment = DbTaskInfoIncrement {
            version,
            sync_all_mark: false,
            infos: infos
                .into_iter()
                .map(|info| {
                    let id = info.task_id;
                    (
                        id,
                        db_task_info_increment::InfosFieldIncrement {
                            value: Some(
                                db_task_info_increment::infos_field_increment::Value::All(info),
                            ),
                        },
                    )
                })
                .collect(),
            complete_task_num: counts
                .into_iter()
                .map(|(id, count)| {
                    (
                        id,
                        db_task_info_increment::CompleteTaskNumFieldIncrement {
                            value: Some(
                                db_task_info_increment::complete_task_num_field_increment::Value::All(
                                    count,
                                ),
                            ),
                        },
                    )
                })
                .collect(),
            ..Default::default()
        };
        self.send_game(session_id, TASK_INFO_SYNC, &increment);
    }

    fn task_api_error(&self, session_id: u64, origin: u32, code: i32, task: i64) {
        self.send_game(
            session_id,
            crate::msg_id::API_ERROR,
            &ApiErrorMsg {
                error_code: i64::from(code),
                origin_msg_id: i64::from(origin),
                error_params: vec![ErrorParam {
                    param_type: 7,
                    param_value: vec![task.to_string()],
                }],
                ..Default::default()
            },
        );
    }

    pub(crate) async fn commit_task_state(
        &mut self,
        session_id: u64,
        book: DbTaskInfo,
        expected: Option<Vec<u8>>,
    ) -> Result<(), ro3_db::DbError> {
        let Some(role_id) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| role.row.id)
        else {
            return Ok(());
        };
        let bytes = book.encode_to_vec();
        save_task_book(self.roles.db(), role_id, expected, bytes.clone()).await?;
        self.store_task(session_id, book.clone(), Some(bytes));
        self.send_task_full(session_id, book);
        Ok(())
    }

    async fn task_give_up(&mut self, session_id: u64, body: &[u8]) -> Result<(), String> {
        let Ok(req) = TaskGiveUpReq::decode(body) else {
            self.task_api_error(session_id, TASK_GIVE_UP, ERROR_PARAMETER, 0);
            return Ok(());
        };
        let Some((mut book, raw)) = self.task_entry(session_id) else {
            return Ok(());
        };
        let result = if !book.infos.contains_key(&req.id) {
            ERROR_TASK_MISSING
        } else if let Some(def) = self.task_index.defs.get(&req.id) {
            if !book.infos.get(&req.id).is_some_and(active) {
                ERROR_TASK_STATUS
            } else if def.if_give_up != 1 {
                ERROR_TASK_NO_GIVE_UP
            } else {
                0
            }
        } else {
            ERROR_TASK_NO_CONFIG
        };
        if result == 0 {
            book.infos.remove(&req.id);
            if let Err(error) = self.commit_task_state(session_id, book, raw).await {
                warn!(task = req.id, %error, "task abandon commit failed");
                self.task_api_error(session_id, TASK_GIVE_UP, ERROR_UNKNOWN, req.id);
                return Ok(());
            }
        }
        self.send_game(
            session_id,
            TASK_GIVE_UP,
            &TaskGiveUpResp { result, id: req.id },
        );
        Ok(())
    }

    async fn task_reset(&mut self, session_id: u64, body: &[u8]) -> Result<(), String> {
        let Ok(req) = TaskResetReq::decode(body) else {
            self.task_api_error(session_id, TASK_RESET, ERROR_PARAMETER, 0);
            return Ok(());
        };
        let Some((mut book, raw)) = self.task_entry(session_id) else {
            return Ok(());
        };
        let def = self.task_index.defs.get(&req.id);
        let result = if !book.infos.contains_key(&req.id) {
            ERROR_TASK_MISSING
        } else if let Some(def) = def {
            if !book.infos.get(&req.id).is_some_and(active) {
                ERROR_TASK_STATUS
            } else if def.if_reset != 1 {
                ERROR_TASK_NO_GIVE_UP
            } else {
                0
            }
        } else {
            ERROR_TASK_NO_CONFIG
        };
        if result == 0 {
            let slots = def.map_or(1, |def| def.targets.len().max(1));
            book.infos.insert(
                req.id,
                TaskInfo {
                    task_id: req.id,
                    status: TASK_RUNNING,
                    complete_num: vec![0; slots],
                    start_time: crate::now_secs() as i64,
                    ..Default::default()
                },
            );
            if let Err(error) = self.commit_task_state(session_id, book, raw).await {
                warn!(task = req.id, %error, "task reset commit failed");
                self.task_api_error(session_id, TASK_RESET, ERROR_UNKNOWN, req.id);
                return Ok(());
            }
        }
        self.send_game(
            session_id,
            TASK_RESET,
            &TaskResetResp { result, id: req.id },
        );
        Ok(())
    }

    async fn task_follow(&mut self, session_id: u64, body: &[u8]) -> Result<(), String> {
        let Ok(req) = TaskFollowReq::decode(body) else {
            self.task_api_error(session_id, TASK_FOLLOW, ERROR_PARAMETER, 0);
            return Ok(());
        };
        let Some((mut book, raw)) = self.task_entry(session_id) else {
            return Ok(());
        };
        let result = if let Some(info) = book.infos.get_mut(&req.id) {
            info.follow = req.follow;
            if let Err(error) = self.commit_task_state(session_id, book, raw).await {
                warn!(task = req.id, %error, "task follow commit failed");
                self.task_api_error(session_id, TASK_FOLLOW, ERROR_UNKNOWN, req.id);
                return Ok(());
            }
            0
        } else {
            ERROR_TASK_MISSING
        };
        self.send_game(
            session_id,
            TASK_FOLLOW,
            &TaskFollowResp {
                result,
                id: req.id,
                follow: req.follow,
            },
        );
        Ok(())
    }

    async fn task_npc_chat(&mut self, session_id: u64, body: &[u8]) -> Result<(), String> {
        let Ok(req) = TaskNpcChatReq::decode(body) else {
            self.task_api_error(session_id, TASK_NPC_CHAT, ERROR_PARAMETER, 0);
            return Ok(());
        };
        let Some((mut book, raw)) = self.task_entry(session_id) else {
            return Ok(());
        };
        let allowed = req.chat_id > 0
            && book.infos.values().any(|info| {
                info.status == TASK_STATUS_DELIVERY
                    && self.task_index.defs.get(&info.task_id).is_some_and(|def| {
                        def.exec_actions.iter().any(|action| {
                            action.len() >= 2
                                && action[0] == "36"
                                && action[1].parse::<i32>().ok() == Some(req.chat_id)
                        })
                    })
            });
        if allowed && !book.npc_chat_ids.contains_key(&i64::from(req.chat_id)) {
            book.npc_chat_ids.insert(i64::from(req.chat_id), 1);
            if let Err(error) = self.commit_task_state(session_id, book, raw).await {
                warn!(chat = req.chat_id, %error, "task npc chat commit failed");
                self.task_api_error(
                    session_id,
                    TASK_NPC_CHAT,
                    ERROR_UNKNOWN,
                    i64::from(req.chat_id),
                );
                return Ok(());
            }
        }
        self.send_game(
            session_id,
            TASK_NPC_CHAT,
            &TaskNpcChatResp {
                result: if allowed { 0 } else { ERROR_TASK_REQUIREMENTS },
                chat_id: req.chat_id,
            },
        );
        Ok(())
    }

    async fn task_select_branch(&mut self, session_id: u64, body: &[u8]) -> Result<(), String> {
        let Ok(req) = SelectTaskQuestBranchReq::decode(body) else {
            self.task_api_error(session_id, TASK_SELECT_BRANCH, ERROR_PARAMETER, 0);
            return Ok(());
        };
        let Some((mut book, raw)) = self.task_entry(session_id) else {
            return Ok(());
        };
        let pending = req.branch_id > 0
            && book.wait_select_branch.contains_key(&req.branch_id)
            && !book
                .select_branch
                .get(&req.branch_id)
                .copied()
                .unwrap_or(false);
        if !pending {
            self.task_api_error(
                session_id,
                TASK_SELECT_BRANCH,
                ERROR_TASK_REQUIREMENTS,
                req.branch_id,
            );
            return Ok(());
        }
        book.select_branch.insert(req.branch_id, true);
        book.wait_select_branch.clear();
        if let Err(error) = self.commit_task_state(session_id, book, raw).await {
            warn!(branch = req.branch_id, %error, "task branch commit failed");
            self.task_api_error(session_id, TASK_SELECT_BRANCH, ERROR_UNKNOWN, req.branch_id);
            return Ok(());
        }
        self.send_game(
            session_id,
            TASK_SELECT_BRANCH,
            &SelectTaskQuestBranchResp { req: Some(req) },
        );
        Ok(())
    }

    async fn task_enter_area(&mut self, session_id: u64, body: &[u8]) -> Result<(), String> {
        let Ok(req) = ClientEnterAreaReq::decode(body) else {
            self.task_api_error(session_id, CLIENT_ENTER_AREA, ERROR_PARAMETER, 0);
            return Ok(());
        };
        let Some((scene, pos, loading)) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| (role.scene, role.pos, role.scene_loading))
        else {
            return Ok(());
        };
        if loading {
            return Ok(());
        }
        let map = self.world_data.map(scene);
        if !region_contains(&map, req.area_id, pos) {
            return Ok(());
        }
        let Some((mut book, raw)) = self.task_entry(session_id) else {
            return Ok(());
        };
        if advance_area_targets(&mut book, &self.task_index.defs, scene, req.area_id).is_empty() {
            return Ok(());
        }
        if let Err(error) = self.commit_task_state(session_id, book, raw).await {
            warn!(area = req.area_id, %error, "task area commit failed");
            self.task_api_error(session_id, CLIENT_ENTER_AREA, ERROR_UNKNOWN, req.area_id);
        }
        Ok(())
    }

    async fn task_trigger_event(&mut self, session_id: u64, body: &[u8]) -> Result<(), String> {
        let Ok(req) = TriggerTaskEventReq::decode(body) else {
            self.task_api_error(session_id, TRIGGER_TASK_EVENT, ERROR_PARAMETER, 0);
            return Ok(());
        };
        let Some((scene, pos, loading)) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| (role.scene, role.pos, role.scene_loading))
        else {
            return Ok(());
        };
        let mut result = ERROR_TASK_REQUIREMENTS;
        if !loading && req.goal_count > 0 {
            let npc_id = req.task_id / 100;
            let map = self.world_data.map(scene);
            let near = interaction_npc_near(&map, i64::from(npc_id), pos);
            if near {
                let Some((mut book, raw)) = self.task_entry(session_id) else {
                    return Ok(());
                };
                if !advance_interact_targets(
                    &mut book,
                    &self.task_index.defs,
                    req.task_id,
                    req.goal_count,
                )
                .is_empty()
                {
                    if let Err(error) = self.commit_task_state(session_id, book, raw).await {
                        warn!(interaction = req.task_id, %error, "task interaction commit failed");
                        self.task_api_error(
                            session_id,
                            TRIGGER_TASK_EVENT,
                            ERROR_UNKNOWN,
                            i64::from(req.task_id),
                        );
                        return Ok(());
                    }
                    result = 0;
                }
            }
        }
        self.send_game(
            session_id,
            TRIGGER_TASK_EVENT,
            &TriggerTaskEventResp {
                result,
                task_id: req.task_id,
                goal_count: req.goal_count,
            },
        );
        Ok(())
    }

    async fn task_track_teleport(&mut self, session_id: u64, body: &[u8]) -> Result<(), String> {
        let Ok(req) = TaskTrackTeleportReq::decode(body) else {
            self.task_api_error(session_id, TASK_TRACK_TELEPORT, ERROR_PARAMETER, 0);
            return Ok(());
        };
        let Some((scene, loading, dead)) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .map(|role| (role.scene, role.scene_loading, role.dead))
        else {
            return Ok(());
        };
        let target = if !loading && !dead {
            let Some((book, _)) = self.task_entry(session_id) else {
                return Ok(());
            };
            let Some(info) = book
                .infos
                .get(&req.task_id)
                .filter(|info| info.status == TASK_RUNNING)
            else {
                return Ok(());
            };
            let Some(def) = self.task_index.defs.get(&req.task_id) else {
                return Ok(());
            };
            let step = def.targets.iter().enumerate().find_map(|(index, target)| {
                (info.complete_num.get(index).copied().unwrap_or(0) < required(target))
                    .then_some(index)
            });
            step.and_then(|index| def.track.get(index))
                .and_then(|action| {
                    if action.len() < 3 || !matches!(action[0].as_str(), "142" | "143") {
                        return None;
                    }
                    let target_scene = action[1].parse::<i64>().ok()?;
                    let point_id = action[2].parse::<i64>().ok()?;
                    let point = self
                        .world_data
                        .map(target_scene)
                        .points
                        .get(&point_id)
                        .copied()?;
                    Some((target_scene, point))
                })
        } else {
            None
        };
        let Some((target_scene, point)) = target else {
            self.task_api_error(
                session_id,
                TASK_TRACK_TELEPORT,
                ERROR_TASK_REQUIREMENTS,
                req.task_id,
            );
            return Ok(());
        };
        if target_scene == scene {
            self.teleport_in_map(session_id, point);
        } else {
            self.cross_map_travel(session_id, target_scene, point, 0);
        }
        Ok(())
    }

    async fn task_finish_pyd(&mut self, session_id: u64, body: &[u8]) -> Result<(), String> {
        let Ok(_req) = FinishPydTaskReq::decode(body) else {
            self.task_api_error(session_id, FINISH_PYD_TASK, ERROR_PARAMETER, 0);
            return Ok(());
        };
        let Some((mut book, raw)) = self.task_entry(session_id) else {
            return Ok(());
        };
        let task_id = 100;
        let mut result = if let Some(def) = self.task_index.defs.get(&task_id) {
            if let Some(info) = book.infos.get(&task_id) {
                if info.status != TASK_RUNNING
                    || info.complete_num != vec![0]
                    || def.targets != vec![vec![TARGET_PYD_DOWNLOAD, 1]]
                {
                    ERROR_TASK_STATUS
                } else {
                    0
                }
            } else {
                ERROR_TASK_MISSING
            }
        } else {
            ERROR_TASK_NO_CONFIG
        };
        if result == 0 {
            if let Some(info) = book.infos.get_mut(&task_id) {
                info.complete_num = vec![1];
                info.status = TASK_FINISH;
            }
            if let Err(error) = self.commit_task_state(session_id, book, raw).await {
                warn!(%error, "PYD task finish commit failed");
                self.task_api_error(session_id, FINISH_PYD_TASK, ERROR_UNKNOWN, task_id);
                return Ok(());
            }
        }
        if result != 0 {
            result = if result == ERROR_TASK_NO_CONFIG {
                ERROR_TASK_NO_CONFIG
            } else if result == ERROR_TASK_MISSING {
                ERROR_TASK_MISSING
            } else {
                ERROR_TASK_STATUS
            };
        }
        self.send_game(session_id, FINISH_PYD_TASK, &FinishPydTaskResp { result });
        Ok(())
    }

    async fn task_accept(&mut self, session_id: u64, body: &[u8]) -> Result<(), String> {
        let Ok(req) = TaskAcceptReq::decode(body) else {
            self.task_api_error(session_id, TASK_ACCEPT, ERROR_PARAMETER, 0);
            return Ok(());
        };
        let Some((role_id, scene, pos, loading)) =
            self.sessions.get(&session_id).and_then(|session| {
                let role = session.role.as_ref()?;
                Some((role.row.id, role.scene, role.pos, role.scene_loading))
            })
        else {
            return Ok(());
        };
        let defs = self.task_index.defs.clone();
        let mut book = self.task_book(session_id);
        let map = self.world_data.map(scene);
        let result = accept_refusal(
            self.world_data.data(),
            &defs,
            &book,
            &req,
            &map,
            pos,
            loading,
        );
        if result != 0 {
            self.send_game(
                session_id,
                TASK_ACCEPT,
                &TaskAcceptResp {
                    result,
                    id: req.id,
                    npc_id: req.npc_id,
                },
            );
            return Ok(());
        }
        let Some(def) = defs.get(&req.id) else {
            self.send_game(
                session_id,
                TASK_ACCEPT,
                &TaskAcceptResp {
                    result: ERROR_TASK_NO_CONFIG,
                    id: req.id,
                    npc_id: req.npc_id,
                },
            );
            return Ok(());
        };
        let info = TaskInfo {
            task_id: req.id,
            status: TASK_RUNNING,
            complete_num: vec![0; def.targets.len().max(1)],
            start_time: crate::now_ms() as i64,
            follow: true,
            ..Default::default()
        };
        book.infos.insert(req.id, info.clone());
        let bytes = book.encode_to_vec();
        let expected = self.task_entry(session_id).and_then(|entry| entry.1);
        if let Err(error) = save_task_book(self.roles.db(), role_id, expected, bytes.clone()).await
        {
            warn!(role = role_id, %error, "task accept commit failed");
            self.send_game(
                session_id,
                TASK_ACCEPT,
                &TaskAcceptResp {
                    result: ERROR_UNKNOWN,
                    id: req.id,
                    npc_id: req.npc_id,
                },
            );
            return Ok(());
        }
        self.store_task(session_id, book, Some(bytes));
        self.refresh_special_dungeon_tasks(session_id).await;
        self.request_task_settle(session_id);
        self.send_game(
            session_id,
            TASK_ACCEPT,
            &TaskAcceptResp {
                result: 0,
                id: req.id,
                npc_id: req.npc_id,
            },
        );
        self.send_task_increment(session_id, vec![info], Vec::new());
        self.send_function_sync(session_id);
        Ok(())
    }

    async fn task_dialog(&mut self, session_id: u64, body: &[u8]) -> Result<(), String> {
        let Ok(req) = ClientNpcInteractReq::decode(body) else {
            return Ok(());
        };
        let Some((role_id, scene, pos, loading)) =
            self.sessions.get(&session_id).and_then(|session| {
                let role = session.role.as_ref()?;
                Some((role.row.id, role.scene, role.pos, role.scene_loading))
            })
        else {
            return Ok(());
        };
        let defs = self.task_index.defs.clone();
        let mut book = self.task_book(session_id);
        let map = self.world_data.map(scene);
        let changed = advance_dialog(
            self.world_data.data(),
            &mut book,
            &defs,
            &map,
            &req,
            pos,
            loading,
        );
        if changed.is_empty() {
            return Ok(());
        }
        let bytes = book.encode_to_vec();
        let expected = self.task_entry(session_id).and_then(|entry| entry.1);
        if let Err(error) = save_task_book(self.roles.db(), role_id, expected, bytes.clone()).await
        {
            warn!(role = role_id, %error, "task dialog commit failed");
            return Ok(());
        }
        self.store_task(session_id, book, Some(bytes));
        let changed_any = !changed.is_empty();
        self.send_task_increment(session_id, changed, Vec::new());
        if changed_any {
            self.send_function_sync(session_id);
        }
        Ok(())
    }

    async fn task_delivery(&mut self, session_id: u64, body: &[u8]) -> Result<(), String> {
        // Coalesce the manual delivery and any automatic follow-ups into one 5027 flush.
        self.task_settling.insert(session_id);
        let result = self.task_delivery_inner(session_id, body, false).await;
        self.task_settling.remove(&session_id);
        result?;
        self.settle_tasks(session_id).await;
        Ok(())
    }

    fn task_delivery_error(&self, session_id: u64, automatic: bool, code: i32, task_id: i64) {
        if !automatic {
            self.task_api_error(session_id, TASK_DELIVERY, code, task_id);
        }
    }

    async fn task_delivery_inner(
        &mut self,
        session_id: u64,
        body: &[u8],
        automatic: bool,
    ) -> Result<(), String> {
        let Ok(req) = TaskDeliveryReq::decode(body) else {
            self.task_delivery_error(session_id, automatic, ERROR_PARAMETER, 0);
            return Ok(());
        };
        let defs = self.task_index.defs.clone();
        let mut committed = Vec::new();
        let mut changed_infos = Vec::new();
        let mut changed_counts = Vec::new();
        let mut economic = false;
        let mut progression = false;
        let mut levelled = false;
        for one in req.req {
            let Some((role_id, scene, pos, loading)) =
                self.sessions.get(&session_id).and_then(|session| {
                    let role = session.role.as_ref()?;
                    Some((role.row.id, role.scene, role.pos, role.scene_loading))
                })
            else {
                break;
            };
            let mut book = self.task_book(session_id);
            let Some(def) = defs.get(&one.id) else {
                self.task_delivery_error(session_id, automatic, ERROR_TASK_NO_CONFIG, one.id);
                continue;
            };
            let Some(info) = book.infos.get(&one.id) else {
                self.task_delivery_error(session_id, automatic, ERROR_TASK_MISSING, one.id);
                continue;
            };
            if info.status != TASK_FINISH
                || !(if automatic {
                    def.deliver == 1
                } else {
                    matches!(def.deliver, 2 | 3)
                })
            {
                self.task_delivery_error(session_id, automatic, ERROR_TASK_STATUS, one.id);
                continue;
            }
            if !completed_targets(def, info) {
                self.task_delivery_error(session_id, automatic, ERROR_TASK_REQUIREMENTS, one.id);
                continue;
            }
            if def.deliver == 2 {
                let map = self.world_data.map(scene);
                if npc_position(&map, &def.deliver_args, one.npc_id, pos, loading).is_none() {
                    self.task_delivery_error(
                        session_id,
                        automatic,
                        ERROR_TASK_REQUIREMENTS,
                        one.id,
                    );
                    continue;
                }
            }
            if !def.exp_valid {
                self.task_delivery_error(session_id, automatic, ERROR_TASK_REQUIREMENTS, one.id);
                continue;
            }
            let Some(mut costs) = delivery_actions(self.world_data.data(), def) else {
                self.task_delivery_error(session_id, automatic, ERROR_TASK_REQUIREMENTS, one.id);
                continue;
            };
            let Some(submitted) = submission_costs(self.world_data.data(), def) else {
                self.task_delivery_error(session_id, automatic, ERROR_TASK_REQUIREMENTS, one.id);
                continue;
            };
            costs.extend(submitted);
            let role_snapshot = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .cloned();
            let Some(role) = role_snapshot else {
                continue;
            };
            let mut items = role.items.clone();
            let mut currency = role.currency.clone();
            if !consume(&mut items, &costs) {
                self.task_delivery_error(session_id, automatic, ERROR_ITEMS_SHORT, one.id);
                continue;
            }
            if def.award < 0 {
                self.task_delivery_error(session_id, automatic, ERROR_TASK_REQUIREMENTS, one.id);
                continue;
            }
            let now_secs = crate::now_secs();
            let open_day = i32::try_from(ro3_data::GameData::server_day(
                self.config.server_open_time_secs,
                now_secs,
            ))
            .unwrap_or(i32::MAX);
            let plan = if def.award > 0 {
                match crate::awards::resolve(
                    self.world_data.data(),
                    def.award,
                    role.row.level,
                    role.row.career,
                    open_day,
                    &mut rand::thread_rng(),
                ) {
                    Ok(plan) => plan,
                    Err(_) => {
                        self.task_api_error(
                            session_id,
                            TASK_DELIVERY,
                            ERROR_TASK_REQUIREMENTS,
                            one.id,
                        );
                        continue;
                    }
                }
            } else {
                crate::awards::Plan { grants: Vec::new() }
            };
            let mut ordinary = Vec::new();
            let mut exp = def.exp;
            let mut unresolved = false;
            for grant in plan.grants {
                if grant.entry == 100 {
                    let Some(next) = exp.checked_add(grant.count) else {
                        unresolved = true;
                        break;
                    };
                    exp = next;
                } else if grant.bind == 0
                    && grant.count > 0
                    && grant.entry > 0
                    && self
                        .world_data
                        .data()
                        .row("ItemConfig", i64::from(grant.entry))
                        .is_some()
                {
                    ordinary.push((i64::from(grant.entry), grant.count));
                } else {
                    unresolved = true;
                    break;
                }
            }
            if role.row.exp.checked_add(exp).is_none() {
                self.task_delivery_error(session_id, automatic, ERROR_TASK_REQUIREMENTS, one.id);
                continue;
            };
            if unresolved || exp > i64::from(i32::MAX) {
                self.task_delivery_error(session_id, automatic, ERROR_TASK_REQUIREMENTS, one.id);
                continue;
            }
            let progress = self.world_data.data().apply_exp_on_day(
                role.row.career,
                Progress {
                    level: role.row.level,
                    exp: role.row.exp,
                    job_level: role.row.job_level,
                    job_exp: role.row.job_exp,
                },
                exp,
                0,
                ro3_data::GameData::server_day(self.config.server_open_time_secs, now_secs),
            );
            let step_levelled = progress.level > role.row.level;
            crate::grant_items(self.world_data.data(), &mut items, &mut currency, &ordinary);
            let Some(info) = book.infos.get_mut(&one.id) else {
                warn!(
                    role = role_id,
                    task = one.id,
                    "task missing during delivery"
                );
                self.task_delivery_error(session_id, automatic, ERROR_TASK_MISSING, one.id);
                continue;
            };
            info.status = TASK_STATUS_DELIVERY;
            let count = book
                .complete_task_num
                .get(&one.id)
                .copied()
                .unwrap_or(0)
                .saturating_add(1);
            book.complete_task_num.insert(one.id, count);
            let bytes = book.encode_to_vec();
            let expected = self.task_entry(session_id).and_then(|entry| entry.1);
            let mut daily = role.daily_activity.clone();
            let mut growth = role.growth_class.clone();
            let mut daily_epoch = role.daily_epoch;
            let mut weekly_epoch = role.weekly_epoch;
            crate::progression::record_task(
                self.world_data.data(),
                &mut daily,
                one.id,
                now_secs as i64,
                self.config.utc_offset_seconds,
                &mut daily_epoch,
                &mut weekly_epoch,
                Some(&mut book),
            );
            crate::progression::record_growth_task(&mut growth, def.task_type, def.stronger_rank);
            let receipt = task_receipt(
                &role.row,
                one.id,
                &expected,
                &costs,
                &ordinary,
                exp,
                crate::now_ms(),
            );
            let result = persist_delivery(
                self.roles.db(),
                role_id,
                expected,
                &book,
                progress.level,
                progress.exp,
                progress.job_level,
                progress.job_exp,
                &items,
                &currency,
                &daily,
                &role.stage_rewards,
                &growth,
                daily_epoch,
                weekly_epoch,
                receipt,
            )
            .await;
            if let Err(error) = result {
                warn!(role = role_id, task = one.id, %error, "task delivery commit failed");
                self.task_delivery_error(session_id, automatic, ERROR_UNKNOWN, one.id);
                continue;
            }
            if def.task_type == 23 {
                let bond_points = ordinary
                    .iter()
                    .filter(|(entry, _)| *entry == i64::from(crate::adventure_group::BOND_POINTS))
                    .map(|(_, count)| *count)
                    .sum();
                crate::adventure_group::task_delivered(
                    self,
                    role_id,
                    def.task_type,
                    &[(crate::adventure_group::BOND_POINTS, bond_points)],
                )
                .await;
            }
            if let Some(live) = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())
            {
                live.items = items;
                live.currency = currency;
                live.daily_activity = daily;
                live.daily_epoch = daily_epoch;
                live.weekly_epoch = weekly_epoch;
                live.growth_class = growth;
                live.row.level = progress.level;
                live.row.exp = progress.exp;
                live.row.job_level = progress.job_level;
                live.row.job_exp = progress.job_exp;
            }
            let updated_info = book.infos.get(&one.id).cloned();
            self.store_task(session_id, book, Some(bytes));
            if let Some(updated_info) = updated_info {
                changed_infos.push(updated_info);
            }
            changed_counts.push((one.id, count));
            committed.push(TaskDeliverySingleResp {
                result: 0,
                id: one.id,
                npc_id: one.npc_id,
            });
            economic |= !costs.is_empty() || !ordinary.is_empty();
            progression |= exp != 0;
            levelled |= step_levelled;
        }
        if economic {
            self.send_items_sync(session_id).await;
        }
        if progression {
            self.send_base_info_sync(session_id);
            self.publish_power(session_id, false).await;
            if levelled {
                self.publish_level_up(session_id);
            }
        } else {
            self.send_function_sync(session_id);
        }
        if !automatic {
            self.send_game(
                session_id,
                TASK_DELIVERY,
                &TaskDeliveryResp { data: committed },
            );
        }
        self.send_task_increment(session_id, changed_infos, changed_counts);
        self.send_progression_activity_sync(session_id);
        self.refresh_talents(session_id);
        self.send_talent_sync(session_id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    #[test]
    fn delivered_predicate_uses_history_or_status_and_no_book_is_ungated() {
        assert!(is_delivered(None, 7));
        assert!(!is_running(None, 7));
        let mut book = DbTaskInfo::default();
        assert!(!is_delivered(Some(&book), 7));
        book.infos.insert(
            7,
            TaskInfo {
                task_id: 7,
                status: TASK_RUNNING,
                ..Default::default()
            },
        );
        assert!(is_running(Some(&book), 7));
        assert!(!is_delivered(Some(&book), 7));
        book.infos.get_mut(&7).unwrap().status = TASK_STATUS_DELIVERY;
        assert!(is_delivered(Some(&book), 7));
        book.infos.get_mut(&7).unwrap().status = TASK_RUNNING;
        book.complete_task_num.insert(7, 1);
        assert!(is_delivered(Some(&book), 7));
    }
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_ROOT: AtomicU64 = AtomicU64::new(0);

    fn data(tables: Value) -> ro3_data::GameData {
        let root = std::env::temp_dir().join(format!(
            "ro3-task-tests-{}-{}",
            std::process::id(),
            NEXT_ROOT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(root.join("config")).unwrap();
        for (name, rows) in tables.as_object().unwrap() {
            std::fs::write(
                root.join("config").join(format!("{name}.json")),
                serde_json::to_vec(rows).unwrap(),
            )
            .unwrap();
        }
        ro3_data::GameData::load(root)
    }

    fn task_data(rows: Value) -> ro3_data::GameData {
        data(json!({
            "TaskConfig": rows,
            "ActionConfig": {},
            "ItemConfig": {}
        }))
    }

    fn test_map() -> MapWorld {
        MapWorld {
            scene: 10,
            nav: None,
            born: None,
            revive: None,
            npcs: vec![WorldNpc {
                uid: 42,
                scene: 10,
                kind: WorldNpcKind::Npc,
                npc_id: 9,
                name: "quest npc".into(),
                camp: 0,
                x: 0.0,
                y: 0.0,
                z: 0.0,
                face: 0.0,
                is_kapula_arrival: false,
                entry: json!({}),
            }],
            points: HashMap::from([(
                9,
                MapPoint {
                    x: 0.0,
                    y: 0.0,
                    z: 0.0,
                    face: 0.0,
                },
            )]),
            task_npc_points: HashMap::new(),
            monster_points: Default::default(),
            scripted_monster_points: Default::default(),
            off_ground_points: Vec::new(),
            spawn_groups: Vec::new(),
            scene_groups: Default::default(),
            gathering_points: Vec::new(),
            regions: HashMap::new(),
            guide_routes: Vec::new(),
            guide_paths: HashMap::new(),
            patrol_paths: HashMap::new(),
            air_walls: HashMap::new(),
        }
    }

    #[test]
    fn interaction_and_area_validation_fail_closed_when_authored_geometry_is_missing() {
        let mut map = test_map();
        assert!(interaction_npc_near(&map, 9, [0.0, 0.0, 0.0]));
        assert!(!interaction_npc_near(&map, 10, [0.0, 0.0, 0.0]));
        assert!(!interaction_npc_near(&map, 9, [16.0, 0.0, 0.0]));
        map.task_npc_points.insert(
            10,
            vec![MapPoint {
                x: 0.0,
                y: 0.0,
                z: 0.0,
                face: 0.0,
            }],
        );
        assert!(interaction_npc_near(&map, 10, [0.0, 0.0, 0.0]));
        assert!(!interaction_npc_near(&map, 10, [16.0, 0.0, 0.0]));

        map.npcs.clear();
        assert!(!interaction_npc_near(&map, 9, [0.0, 0.0, 0.0]));
        assert!(!region_contains(&map, 5, [0.0, 0.0, 0.0]));

        map.regions.insert(
            5,
            MapRegion {
                id: 5,
                x: 0.0,
                y: 0.0,
                z: 0.0,
                width: 4.0,
                length: 4.0,
                actions: String::new(),
                shape: 1,
                direction: 0.0,
            },
        );
        assert!(region_contains(&map, 5, [0.0, 0.0, 0.0]));
        assert!(!region_contains(&map, 5, [20.0, 0.0, 0.0]));
        assert!(!region_contains(&map, 6, [0.0, 0.0, 0.0]));
    }

    #[test]
    fn day_counter_objectives_clamp_committed_seconds_and_spending() {
        let data = task_data(json!({
            "1": {"_iTaskID": 1, "_iTaskType": 5, "_kProgressTarget": [[106901, 3600]]},
            "2": {"_iTaskID": 2, "_iTaskType": 5, "_kProgressTarget": [[106906, 1004, 100]]}
        }));
        let defs = task_defs(&data);
        let mut book = DbTaskInfo::default();
        book.infos.insert(
            1,
            TaskInfo {
                task_id: 1,
                status: TASK_RUNNING,
                complete_num: vec![0],
                ..Default::default()
            },
        );
        book.infos.insert(
            2,
            TaskInfo {
                task_id: 2,
                status: TASK_RUNNING,
                complete_num: vec![0],
                ..Default::default()
            },
        );
        assert_eq!(
            evaluate_day_counter_tasks(&defs, &mut book, Some(1_800), Some(7_200), Some(50)).len(),
            2
        );
        assert_eq!(book.infos[&1].complete_num, vec![1_800]);
        assert_eq!(book.infos[&2].complete_num, vec![50]);
        assert_eq!(
            evaluate_day_counter_tasks(&defs, &mut book, Some(3_600), Some(7_200), Some(100)).len(),
            2
        );
        assert_eq!(book.infos[&1].status, TASK_FINISH);
        assert_eq!(book.infos[&2].status, TASK_FINISH);
        assert!(
            evaluate_day_counter_tasks(&defs, &mut book, Some(0), Some(7_200), Some(0)).is_empty()
        );
    }

    #[test]
    fn afk_target_uses_lifetime_seconds_unless_it_is_daily_tracking() {
        let data = task_data(json!({
            "1": {"_iTaskID": 1, "_iTaskType": 2, "_kProgressTarget": [[106901, 3600]]},
            "2": {"_iTaskID": 2, "_iTaskType": 5, "_kProgressTarget": [[106901, 3600]]}
        }));
        let defs = task_defs(&data);
        let mut book = DbTaskInfo::default();
        for id in [1, 2] {
            book.infos.insert(
                id,
                TaskInfo {
                    task_id: id,
                    status: TASK_RUNNING,
                    complete_num: vec![0],
                    ..Default::default()
                },
            );
        }
        assert_eq!(
            evaluate_day_counter_tasks(&defs, &mut book, Some(60), Some(7_200), None).len(),
            2
        );
        assert_eq!(book.infos[&1].complete_num, vec![3_600]);
        assert_eq!(book.infos[&1].status, TASK_FINISH);
        assert_eq!(book.infos[&2].complete_num, vec![60]);
        assert_eq!(book.infos[&2].status, TASK_RUNNING);
    }

    #[test]
    fn party_afk_target_advances_in_whole_minutes() {
        let data = task_data(json!({
            "3": {"_iTaskID": 3, "_iTaskType": 19, "_kProgressTarget": [[106014, 5]]}
        }));
        let defs = task_defs(&data);
        let mut book = DbTaskInfo::default();
        book.infos.insert(
            3,
            TaskInfo {
                task_id: 3,
                status: TASK_RUNNING,
                complete_num: vec![0],
                ..Default::default()
            },
        );
        assert_eq!(advance_party_afk_targets(&defs, &mut book, 2).len(), 1);
        assert_eq!(book.infos[&3].complete_num, vec![2]);
        assert_eq!(advance_party_afk_targets(&defs, &mut book, 5).len(), 1);
        assert_eq!(book.infos[&3].status, TASK_FINISH);
        assert_eq!(book.infos[&3].complete_num, vec![5]);
    }

    #[tokio::test]
    async fn daily_tracking_tasks_are_auto_accepted_once_per_day() {
        use std::sync::Arc;
        let (mut state, _rx, cleanup) = crate::tests::dungeon_progress_state().await;
        let root = cleanup.0.clone();
        std::fs::write(
            root.join("data/config/TaskConfig.json"),
            br#"{"500130":{"_iTaskID":500130,"_iTaskType":5,"_kProgressTarget":[[106901,3600]]}}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("data/config/DailyActivityConfig.json"),
            br#"{"106":{"_iID":106,"_iCount":1,"_kTaskProgress":[500130]}}"#,
        )
        .unwrap();
        let data = ro3_data::GameData::load(root.join("data"));
        state.task_index = TaskIndex::new(&data);
        state.world_data = Arc::new(crate::WorldData::new(Arc::new(data)));
        {
            let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
            role.daily_activity.activity_data.insert(
                106,
                ro3_proto::romsg::DbDailyActivityData {
                    activity_id: 106,
                    activity_state: 1,
                    ..Default::default()
                },
            );
        }
        let mut role = state.sessions[&1].role.as_ref().unwrap().clone();
        let mut book = DbTaskInfo::default();
        assert_eq!(state.auto_accept_tasks(&mut book, &role), vec![500130]);
        assert!(state.auto_accept_tasks(&mut book, &role).is_empty());
        book.complete_task_num.insert(500130, 1);
        book.infos.remove(&500130);
        assert!(state.auto_accept_tasks(&mut book, &role).is_empty());
        let activity = role.daily_activity.activity_data.get_mut(&106).unwrap();
        activity.task_complete_times = 1;
        assert!(state.auto_accept_tasks(&mut book, &role).is_empty());
    }

    #[test]
    fn task_defs_preserve_slots_and_fail_closed() {
        let data = task_data(json!({"7": {
            "_iTaskID": 7, "_iCondition": 0, "_kAcceptTask": [2, 9, 10, 0, 11],
            "_kDeliverTask": [2, 9, 10, 0, 11], "_kPreTask": [],
            "_kProgressTarget": [[104001, 9, 10, 11]], "_iAward": 0, "_kEXP": [1, 5],
            "_kAcceptAction": [[], [""], ["20", "1", "1"]],
            "_kEXECAction": [[], [""], ["20", "1", "1"]]
        }}));
        let def = task_defs(&data).remove(&7).unwrap();
        assert_eq!(def.accept_args, vec![2, 9, 10, 0, 11]);
        assert_eq!(def.accept_actions[0], Vec::<String>::new());
        assert_eq!(def.accept_actions[1], vec![""]);
        assert_eq!(server_opcode(&data, &def.accept_actions[0]), 0);
        assert_eq!(server_opcode(&data, &def.accept_actions[2]), -1);
        assert!(!accept_actions_supported(&data, &def));
    }

    #[test]
    fn task_npc_positions_validate_manual_accept_and_delivery() {
        let mut map = test_map();
        map.npcs.clear();
        map.task_npc_points.insert(
            9,
            vec![MapPoint {
                x: 1.0,
                y: 0.0,
                z: 2.0,
                face: 0.0,
            }],
        );
        let args = [2, 9, 10, 9, 0];
        assert_eq!(
            npc_position(&map, &args, 9, [1.0, 0.0, 2.0], false),
            Some((1.0, 2.0))
        );
        assert_eq!(npc_position(&map, &args, 9, [14.0, 0.0, 2.0], false), None);
        assert_eq!(npc_position(&map, &args, 8, [1.0, 0.0, 2.0], false), None);
        assert_eq!(npc_position(&map, &args, 9, [1.0, 0.0, 2.0], true), None);
    }

    #[test]
    fn login_normalization_preserves_unknown_and_resizes_known() {
        let data = task_data(
            json!({"7": {"_iTaskID": 7, "_kProgressTarget": [[104001, 9, 10, 11], [104001, 9, 10, 12]]}}),
        );
        let mut book = DbTaskInfo::default();
        book.infos.insert(
            7,
            TaskInfo {
                task_id: 7,
                status: TASK_RUNNING,
                complete_num: vec![1],
                ..Default::default()
            },
        );
        book.infos.insert(
            99,
            TaskInfo {
                task_id: 99,
                status: TASK_RUNNING,
                complete_num: vec![2],
                ..Default::default()
            },
        );
        book.complete_task_num.insert(99, 1);
        let index = TaskIndex::new(&data);
        assert!(normalize(&index, &mut book));
        assert_eq!(
            book.infos[&99],
            TaskInfo {
                task_id: 99,
                status: TASK_RUNNING,
                complete_num: vec![2],
                ..Default::default()
            }
        );
        assert_eq!(book.complete_task_num[&99], 1);
        assert_eq!(book.infos[&7].complete_num, vec![1, 0]);
        assert!(book.complete_task_num.contains_key(&7));
        let empty = DbTaskInfo::default();
        assert!(!normalize(&index, &mut empty.clone()));
        assert!(empty.infos.is_empty());
        assert!(empty.complete_task_num.is_empty());
    }

    #[test]
    fn kill_targets_advance_and_finish_without_double_counting() {
        let data = task_data(json!({
            "7":{"_iTaskID":7,"_kProgressTarget":[
                [104002,9,2],
                [310001,1,10],
                [103043,10,1]
            ]}
        }));
        let defs = TaskIndex::new(&data).defs;
        let mut book = DbTaskInfo::default();
        book.infos.insert(
            7,
            TaskInfo {
                task_id: 7,
                status: TASK_RUNNING,
                complete_num: vec![0, 0, 0],
                ..Default::default()
            },
        );
        let changed = advance_kill_targets(&mut book, &defs, 9, 10);
        assert_eq!(changed.len(), 1);
        assert_eq!(book.infos[&7].complete_num, vec![1, 1, 1]);
        assert_eq!(book.infos[&7].status, TASK_RUNNING);
        let changed = advance_kill_targets(&mut book, &defs, 9, 10);
        assert_eq!(changed.len(), 1);
        assert_eq!(book.infos[&7].complete_num, vec![2, 1, 1]);
        assert_eq!(book.infos[&7].status, TASK_FINISH);
        assert!(advance_kill_targets(&mut book, &defs, 9, 10).is_empty());
    }

    #[test]
    fn area_targets_finish_only_for_the_matching_scene_and_area() {
        let data = task_data(json!({
            "7":{"_iTaskID":7,"_kProgressTarget":[[104003,10,5]]}
        }));
        let defs = TaskIndex::new(&data).defs;
        let mut book = DbTaskInfo::default();
        book.infos.insert(
            7,
            TaskInfo {
                task_id: 7,
                status: TASK_RUNNING,
                complete_num: vec![0],
                ..Default::default()
            },
        );
        assert!(advance_area_targets(&mut book, &defs, 11, 5).is_empty());
        assert!(advance_area_targets(&mut book, &defs, 10, 6).is_empty());
        assert_eq!(advance_area_targets(&mut book, &defs, 10, 5).len(), 1);
        assert_eq!(book.infos[&7].status, TASK_FINISH);
    }

    #[test]
    fn item_use_targets_count_units_and_finish_at_the_required_total() {
        let data = task_data(json!({
            "7":{"_iTaskID":7,"_kProgressTarget":[[103042,501,3]]}
        }));
        let defs = TaskIndex::new(&data).defs;
        let mut book = DbTaskInfo::default();
        book.infos.insert(
            7,
            TaskInfo {
                task_id: 7,
                status: TASK_RUNNING,
                complete_num: vec![0],
                ..Default::default()
            },
        );
        assert_eq!(advance_use_targets(&mut book, &defs, 502, 1).len(), 0);
        assert_eq!(advance_use_targets(&mut book, &defs, 501, 2).len(), 1);
        assert_eq!(book.infos[&7].complete_num, vec![2]);
        assert_eq!(book.infos[&7].status, TASK_RUNNING);
        assert_eq!(advance_use_targets(&mut book, &defs, 501, 2).len(), 1);
        assert_eq!(book.infos[&7].complete_num, vec![3]);
        assert_eq!(book.infos[&7].status, TASK_FINISH);
    }

    #[test]
    fn tower_targets_use_cleared_floor_and_settled_attempts() {
        let data = data(json!({
            "TaskConfig": {
                "1":{"_iTaskID":1,"_kProgressTarget":[[101007,1]]},
                "2":{"_iTaskID":2,"_kProgressTarget":[[101010,2]]},
                "3":{"_iTaskID":3,"_kProgressTarget":[[101014,3]]},
                "4":{"_iTaskID":4,"_kProgressTarget":[[104008,3]]}
            },
            "PetFloorConfig": {"7":{"_iID":7,"_iFloor":3}}
        }));
        let defs = TaskIndex::new(&data).defs;
        let mut state = crate::dungeons::DungeonState::default();
        state.tower.layer_config_id = 7;
        let mut book = DbTaskInfo::default();
        for id in 1..=4 {
            book.infos.insert(
                id,
                TaskInfo {
                    task_id: id,
                    status: TASK_RUNNING,
                    complete_num: vec![0],
                    ..Default::default()
                },
            );
        }
        assert_eq!(
            advance_special_dungeon_tasks(&data, &defs, &mut book, &state, None).len(),
            2
        );
        assert_eq!(book.infos[&1].complete_num, vec![0]);
        assert_eq!(book.infos[&2].complete_num, vec![0]);
        assert_eq!(book.infos[&3].status, TASK_FINISH);
        assert_eq!(book.infos[&4].status, TASK_FINISH);
        assert_eq!(
            advance_special_dungeon_tasks(&data, &defs, &mut book, &state, Some(false)).len(),
            1
        );
        assert_eq!(book.infos[&1].status, TASK_FINISH);
        assert_eq!(book.infos[&2].complete_num, vec![0]);
        assert_eq!(
            advance_special_dungeon_tasks(&data, &defs, &mut book, &state, Some(true)).len(),
            1
        );
        assert_eq!(book.infos[&2].complete_num, vec![1]);
        assert_eq!(
            advance_special_dungeon_tasks(&data, &defs, &mut book, &state, Some(true)).len(),
            1
        );
        assert_eq!(book.infos[&2].status, TASK_FINISH);
        assert!(
            advance_special_dungeon_tasks(&data, &defs, &mut book, &state, Some(true)).is_empty()
        );
    }

    #[test]
    fn valhalla_targets_require_the_configured_cleared_layer() {
        let data = data(json!({
            "TaskConfig": {
                "7":{"_iTaskID":7,"_kProgressTarget":[[334001,100002]]},
                "8":{"_iTaskID":8,"_kProgressTarget":[[334001,999]]}
            },
            "HeroicSpiritLayerConfig": {
                "100001":{"_iID":100001},
                "100002":{"_iID":100002}
            }
        }));
        let defs = TaskIndex::new(&data).defs;
        let mut state = crate::dungeons::DungeonState::default();
        state.valhalla.finished_challenges.insert(100001);
        let mut book = DbTaskInfo::default();
        for id in [7, 8] {
            book.infos.insert(
                id,
                TaskInfo {
                    task_id: id,
                    status: TASK_RUNNING,
                    complete_num: vec![0],
                    ..Default::default()
                },
            );
        }
        assert!(advance_special_dungeon_tasks(&data, &defs, &mut book, &state, None).is_empty());
        state.valhalla.finished_challenges.insert(100002);
        let changed = advance_special_dungeon_tasks(&data, &defs, &mut book, &state, None);
        assert_eq!(changed.len(), 1);
        assert_eq!(book.infos[&7].status, TASK_FINISH);
        assert_eq!(book.infos[&8].complete_num, vec![0]);
        assert_eq!(book.infos[&8].status, TASK_RUNNING);
    }

    #[test]
    fn delivery_requires_supported_completed_targets() {
        let data = task_data(
            json!({"7": {"_iTaskID": 7, "_kProgressTarget": [[104001, 9, 10, 11]], "_kDeliverTask": [2, 9, 10, 0, 11]}}),
        );
        let def = task_defs(&data).remove(&7).unwrap();
        let mut info = TaskInfo {
            task_id: 7,
            status: TASK_FINISH,
            complete_num: vec![1],
            ..Default::default()
        };
        assert!(completed_targets(&def, &info));
        info.complete_num[0] = 0;
        assert!(!completed_targets(&def, &info));
        info.complete_num[0] = 2;
        assert!(!completed_targets(&def, &info));
        info.complete_num = Vec::new();
        assert!(!completed_targets(&def, &info));
        info.complete_num = vec![1];
        let mut unsupported = def.clone();
        unsupported.targets[0][0] = 104002;
        assert!(!completed_targets(&unsupported, &info));
        unsupported.targets[0].pop();
        assert!(!completed_targets(&unsupported, &info));
        let submit = TaskDef {
            targets: vec![vec![TARGET_SUBMIT, 1, 2, 1]],
            ..def.clone()
        };
        info.complete_num[0] = 2;
        assert!(completed_targets(&submit, &info));
        info.complete_num[0] = 1;
        assert!(!completed_targets(&submit, &info));
    }

    #[test]
    fn accept_rejects_duplicate_prerequisite_unknown_wrong_mode_and_unsupported_actions() {
        let data = data(json!({
            "TaskConfig": {
                "7": {"_iTaskID": 7, "_kAcceptTask": [2,9,10,0,11]},
                "8": {"_iTaskID": 8, "_kAcceptTask": [3], "_kPreTask": [7]},
                "9": {"_iTaskID": 9, "_kAcceptTask": [1]},
                "10": {"_iTaskID": 10, "_kAcceptTask": [3], "_kAcceptAction": [["99"]]}
            },
            "ActionConfig": {"99": {"_iID": 99, "_iEXECHost": 1}},
            "ItemConfig": {}
        }));
        let defs = task_defs(&data);
        let mut book = DbTaskInfo::default();
        book.infos.insert(
            7,
            TaskInfo {
                task_id: 7,
                status: TASK_RUNNING,
                complete_num: vec![0],
                ..Default::default()
            },
        );
        let before = book.encode_to_vec();
        let map = test_map();
        assert_eq!(
            accept_refusal(
                &data,
                &defs,
                &book,
                &TaskAcceptReq { id: 7, npc_id: 9 },
                &map,
                [0.0, 0.0, 0.0],
                false
            ),
            ERROR_TASK_EXISTS
        );
        assert_eq!(
            accept_refusal(
                &data,
                &defs,
                &book,
                &TaskAcceptReq { id: 8, npc_id: 0 },
                &map,
                [0.0, 0.0, 0.0],
                false
            ),
            ERROR_TASK_PREREQUISITE
        );
        assert_eq!(
            accept_refusal(
                &data,
                &defs,
                &book,
                &TaskAcceptReq { id: 999, npc_id: 0 },
                &map,
                [0.0, 0.0, 0.0],
                false
            ),
            ERROR_TASK_NO_CONFIG
        );
        assert_eq!(
            accept_refusal(
                &data,
                &defs,
                &book,
                &TaskAcceptReq { id: 9, npc_id: 0 },
                &map,
                [0.0, 0.0, 0.0],
                false
            ),
            ERROR_TASK_STATUS
        );
        assert_eq!(
            accept_refusal(
                &data,
                &defs,
                &book,
                &TaskAcceptReq { id: 10, npc_id: 0 },
                &map,
                [0.0, 0.0, 0.0],
                false
            ),
            ERROR_TASK_REQUIREMENTS
        );
        assert_eq!(book.encode_to_vec(), before);
        let empty = DbTaskInfo::default();
        assert_eq!(
            accept_refusal(
                &data,
                &defs,
                &empty,
                &TaskAcceptReq { id: 7, npc_id: 9 },
                &map,
                [0.0, 0.0, 0.0],
                false
            ),
            0
        );
        assert_eq!(
            accept_refusal(
                &data,
                &defs,
                &empty,
                &TaskAcceptReq { id: 7, npc_id: 9 },
                &map,
                [13.0, 0.0, 0.0],
                false
            ),
            ERROR_TASK_REQUIREMENTS
        );
        assert_eq!(
            accept_refusal(
                &data,
                &defs,
                &empty,
                &TaskAcceptReq { id: 7, npc_id: 9 },
                &map,
                [0.0, 0.0, 0.0],
                true
            ),
            ERROR_TASK_REQUIREMENTS
        );
    }

    #[test]
    fn dialog_progress_requires_matching_scene_npc_or_point_dialog_and_12m() {
        let map = test_map();
        let target = vec![104001, 9, 10, 11];
        let valid = ClientNpcInteractReq {
            npc_uid: 42,
            dialog_id: 11,
            areapointid: 0,
            sort_id: 0,
        };
        assert!(dialog_matches(
            &map,
            &target,
            &valid,
            [0.0, 0.0, 0.0],
            false
        ));
        assert!(!dialog_matches(
            &map,
            &target,
            &ClientNpcInteractReq {
                dialog_id: 12,
                ..valid
            },
            [0.0, 0.0, 0.0],
            false
        ));
        assert!(!dialog_matches(
            &map,
            &target,
            &ClientNpcInteractReq {
                npc_uid: 43,
                ..valid
            },
            [0.0, 0.0, 0.0],
            false
        ));
        assert!(!dialog_matches(
            &map,
            &target,
            &valid,
            [13.0, 0.0, 0.0],
            false
        ));
        assert!(!dialog_matches(
            &map,
            &target,
            &valid,
            [f32::NAN, 0.0, 0.0],
            false
        ));
        assert!(!dialog_matches(
            &map,
            &target,
            &valid,
            [0.0, 0.0, 0.0],
            true
        ));
        let mut wrong_scene = target.clone();
        wrong_scene[2] = 11;
        assert!(!dialog_matches(
            &map,
            &wrong_scene,
            &valid,
            [0.0, 0.0, 0.0],
            false
        ));
        let point = ClientNpcInteractReq {
            npc_uid: 0,
            dialog_id: 11,
            areapointid: 9,
            sort_id: 0,
        };
        assert!(dialog_matches(
            &map,
            &target,
            &point,
            [0.0, 0.0, 0.0],
            false
        ));
        assert!(!dialog_matches(
            &map,
            &target,
            &ClientNpcInteractReq {
                areapointid: 8,
                ..point
            },
            [0.0, 0.0, 0.0],
            false
        ));
    }

    #[test]
    fn client_story_dialog_fallback_requires_missing_geometry_and_matching_identity() {
        let data = data(json!({
            "TaskConfig": {
                "7": {"_iTaskID": 7, "_iTaskType": 1, "_kProgressTarget": [[104001, 1010001, 10, 1010001]]},
                "8": {"_iTaskID": 8, "_iTaskType": 1, "_kProgressTarget": [[104001, 200014, 10, 20001401]]},
                "9": {"_iTaskID": 9, "_iTaskType": 2, "_kProgressTarget": [[104001, 1010001, 10, 1010001]]}
            },
            "DialogueConfig": {"1010001": {"_iID": 1010001}},
            "NPCConfig": {"200014": {"_iID": 200014}}
        }));
        let defs = task_defs(&data);
        let map = test_map();
        let virtual_point = ClientNpcInteractReq {
            npc_uid: 0,
            dialog_id: 1010001,
            areapointid: 1010001,
            sort_id: 0,
        };
        assert!(client_story_dialog_matches(
            &data,
            &defs[&7],
            &map,
            &defs[&7].targets[0],
            &virtual_point,
            false
        ));
        assert!(!client_story_dialog_matches(
            &data,
            &defs[&7],
            &map,
            &defs[&7].targets[0],
            &ClientNpcInteractReq {
                areapointid: 0,
                ..virtual_point
            },
            false
        ));
        assert!(!client_story_dialog_matches(
            &data,
            &defs[&7],
            &map,
            &defs[&7].targets[0],
            &virtual_point,
            true
        ));
        assert!(!client_story_dialog_matches(
            &data,
            &defs[&9],
            &map,
            &defs[&9].targets[0],
            &virtual_point,
            false
        ));

        let client_npc = ClientNpcInteractReq {
            npc_uid: 77,
            dialog_id: 20001401,
            areapointid: 0,
            sort_id: 0,
        };
        assert!(client_story_dialog_matches(
            &data,
            &defs[&8],
            &map,
            &defs[&8].targets[0],
            &client_npc,
            false
        ));
        assert!(client_story_dialog_matches(
            &data,
            &defs[&8],
            &map,
            &defs[&8].targets[0],
            &ClientNpcInteractReq {
                npc_uid: 0,
                areapointid: 200014,
                ..client_npc
            },
            false
        ));
        assert!(!client_story_dialog_matches(
            &data,
            &defs[&8],
            &map,
            &defs[&8].targets[0],
            &ClientNpcInteractReq {
                npc_uid: 0,
                areapointid: 0,
                ..client_npc
            },
            false
        ));

        let mut authored = map.clone();
        authored.points.insert(
            1010001,
            MapPoint {
                x: 100.0,
                y: 0.0,
                z: 100.0,
                face: 0.0,
            },
        );
        assert!(!client_story_dialog_matches(
            &data,
            &defs[&7],
            &authored,
            &defs[&7].targets[0],
            &virtual_point,
            false
        ));
    }

    #[test]
    fn dialog_progress_clamps_at_required_and_finishes_only_exact_targets() {
        let data = task_data(
            json!({"7": {"_iTaskID": 7, "_kProgressTarget": [[104001,9,10,11],[104001,9,10,12]]}}),
        );
        let defs = task_defs(&data);
        let map = test_map();
        let mut book = DbTaskInfo::default();
        book.infos.insert(
            7,
            TaskInfo {
                task_id: 7,
                status: TASK_RUNNING,
                complete_num: vec![0, 0],
                ..Default::default()
            },
        );
        let first = ClientNpcInteractReq {
            npc_uid: 42,
            dialog_id: 11,
            areapointid: 0,
            sort_id: 0,
        };
        let second = ClientNpcInteractReq {
            dialog_id: 12,
            ..first
        };
        assert_eq!(
            advance_dialog(
                &data,
                &mut book,
                &defs,
                &map,
                &first,
                [0.0, 0.0, 0.0],
                false
            )
            .len(),
            1
        );
        assert_eq!(book.infos[&7].complete_num, vec![1, 0]);
        assert_eq!(book.infos[&7].status, TASK_RUNNING);
        assert!(advance_dialog(
            &data,
            &mut book,
            &defs,
            &map,
            &first,
            [0.0, 0.0, 0.0],
            false
        )
        .is_empty());
        assert_eq!(
            advance_dialog(
                &data,
                &mut book,
                &defs,
                &map,
                &second,
                [0.0, 0.0, 0.0],
                false
            )
            .len(),
            1
        );
        assert_eq!(book.infos[&7].complete_num, vec![1, 1]);
        assert_eq!(book.infos[&7].status, TASK_FINISH);
        assert!(advance_dialog(
            &data,
            &mut book,
            &defs,
            &map,
            &second,
            [0.0, 0.0, 0.0],
            false
        )
        .is_empty());
        assert_eq!(book.infos[&7].complete_num, vec![1, 1]);
    }

    #[test]
    fn unsupported_delivery_action_or_award_does_not_consume() {
        let data = data(json!({
            "TaskConfig": {
                "7": {"_iTaskID": 7, "_kEXECAction": [["20","1","1"]]},
                "8": {"_iTaskID": 8, "_kEXECAction": [["20","1"]]},
                "9": {"_iTaskID": 9, "_kEXECAction": [["77","1","1"]]},
                "10": {"_iTaskID": 10, "_kEXECAction": [["20","404","1"]]}
            },
            "ActionConfig": {
                "20": {"_iID": 20, "_iEXECHost": 2},
                "77": {"_iID": 77, "_iEXECHost": 2}
            },
            "ItemConfig": {"1": {"_iID": 1, "_iType": 2, "_iStackLimit": 99}}
        }));
        let defs = task_defs(&data);
        assert_eq!(delivery_actions(&data, &defs[&7]), Some(vec![(1, 1)]));
        assert_eq!(delivery_actions(&data, &defs[&8]), None);
        assert_eq!(delivery_actions(&data, &defs[&9]), None);
        assert_eq!(delivery_actions(&data, &defs[&10]), None);
        assert!(crate::awards::resolve(&data, 404, 1, 1000, 1, &mut rand::thread_rng()).is_err());
    }

    #[test]
    fn schema_twenty_preserves_the_task_book_schema() {
        assert!(std::hint::black_box(ro3_db::SCHEMA_VERSION) >= 20);
    }
}

#[cfg(test)]
#[path = "task_delivery_tests.rs"]
mod delivery_tests;

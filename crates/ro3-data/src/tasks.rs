//! Typed, cached view of `TaskConfig` plus the narrow action/target shapes the server owns.

use std::collections::HashMap;

use crate::{int, int_value, GameData};

pub const RETIRED_ROOT_PREREQUISITE: i64 = 999999;

#[derive(Debug, Clone)]
pub struct TaskDef {
    pub id: i64,
    pub task_type: i32,
    pub stronger_rank: i32,
    pub pre: Vec<i64>,
    pub condition: i64,
    pub if_reset: i64,
    pub if_give_up: i64,
    pub accept: i64,
    pub deliver: i64,
    pub targets: Vec<Vec<i64>>,
    pub award: i64,
    pub exp: i64,
    pub exp_valid: bool,
    pub accept_args: Vec<i64>,
    pub deliver_args: Vec<i64>,
    pub accept_actions: Vec<Vec<String>>,
    pub exec_actions: Vec<Vec<String>>,
    pub track: Vec<Vec<String>>,
}

#[derive(Debug, Default)]
pub struct TaskIndex {
    pub defs: HashMap<i64, TaskDef>,
}

impl TaskIndex {
    pub fn new(data: &GameData) -> Self {
        let defs = data
            .table("TaskConfig")
            .values()
            .filter_map(|row| {
                let id = int(row, "_iTaskID");
                if id == 0 {
                    return None;
                }
                let accept_args = longs(row, "_kAcceptTask");
                let deliver_args = longs(row, "_kDeliverTask");
                let exp_values = longs(row, "_kEXP");
                let exp_valid = exp_values.is_empty()
                    || (exp_values.len() >= 2
                        && exp_values[0] == 1
                        && exp_values[1] > 0
                        && exp_values[1] <= i64::from(i32::MAX));
                let exp = if exp_valid && exp_values.len() >= 2 {
                    exp_values[1]
                } else {
                    0
                };
                Some((
                    id,
                    TaskDef {
                        id,
                        task_type: int(row, "_iTaskType") as i32,
                        stronger_rank: int(row, "_iStrongerRank") as i32,
                        pre: longs(row, "_kPreTask"),
                        condition: int(row, "_iCondition"),
                        if_reset: int(row, "_iIfReset"),
                        if_give_up: int(row, "_iIfGiveUp"),
                        accept: accept_args.first().copied().unwrap_or(0),
                        deliver: deliver_args.first().copied().unwrap_or(0),
                        targets: targets(row),
                        award: int(row, "_iAward"),
                        exp,
                        exp_valid,
                        accept_args,
                        deliver_args,
                        accept_actions: actions(row, "_kAcceptAction"),
                        exec_actions: actions(row, "_kEXECAction"),
                        track: actions(row, "_kTrack"),
                    },
                ))
            })
            .collect();
        Self { defs }
    }
}

fn longs(row: &serde_json::Value, field: &str) -> Vec<i64> {
    row.get(field)
        .and_then(serde_json::Value::as_array)
        .map(|values| {
            values
                .iter()
                .map(|value| int_value(value).unwrap_or(0))
                .collect()
        })
        .unwrap_or_default()
}

fn actions(row: &serde_json::Value, field: &str) -> Vec<Vec<String>> {
    row.get(field)
        .and_then(serde_json::Value::as_array)
        .map(|slots| {
            slots
                .iter()
                .map(|slot| {
                    slot.as_array()
                        .map(|values| {
                            values
                                .iter()
                                .map(|value| match value {
                                    serde_json::Value::String(text) => text.clone(),
                                    other => other.to_string(),
                                })
                                .collect()
                        })
                        .unwrap_or_default()
                })
                .collect()
        })
        .unwrap_or_default()
}

fn targets(row: &serde_json::Value) -> Vec<Vec<i64>> {
    row.get("_kProgressTarget")
        .and_then(serde_json::Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter(|target| target.as_array().is_some_and(|target| !target.is_empty()))
                .map(|target| {
                    target
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|value| int_value(value).unwrap_or(0))
                        .collect()
                })
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn indexes_the_supported_task_shape_once() {
        let root = std::env::temp_dir().join(format!("ro3-task-index-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config/TaskConfig.json"),
            serde_json::to_vec(&json!({
                "7":{"_iTaskID":7,"_iTaskType":20,"_iStrongerRank":2,"_kPreTask":[6],
                     "_kAcceptTask":[3],"_kDeliverTask":[2,9,10,0,11],
                     "_kProgressTarget":[[104001,9,10,11]],"_kEXP":[1,40],
                     "_iAward":910,"_kEXECAction":[["20","1","1"]]}
            }))
            .unwrap(),
        )
        .unwrap();
        let data = GameData::load(&root);
        let index = TaskIndex::new(&data);
        let def = &index.defs[&7];
        assert_eq!(def.task_type, 20);
        assert_eq!(def.stronger_rank, 2);
        assert_eq!(def.pre, vec![6]);
        assert_eq!(def.accept, 3);
        assert_eq!(def.deliver_args, vec![2, 9, 10, 0, 11]);
        assert_eq!(def.targets, vec![vec![104001, 9, 10, 11]]);
        assert_eq!((def.exp, def.exp_valid), (40, true));
        assert_eq!(def.exec_actions, vec![vec!["20", "1", "1"]]);
        let _ = std::fs::remove_dir_all(root);
    }
}

//! Narrow season-talent owner: two reachable trees, ordinary attribute effects,
//! five plans, paid upgrades and plan switching. Unsupported profession/PvP/proc
//! nodes fail closed.

use std::collections::BTreeMap;

use prost::Message;
use ro3_data::{int, numbers, GameData};
use ro3_proto::romsg::{
    db_season_talent_increment, DbSeasonTalent, DbSeasonTalentIncrement, DbSeasonTalentNode,
    SeasonTalentPlan,
};

use crate::{FunctionContext, ItemRow, RoleInWorld};

pub const ERROR_INVALID: i32 = 6258;
pub const ERROR_LOCKED: i32 = 6265;
pub const ERROR_MAX_LEVEL: i32 = 319;
pub const ERROR_FEATURE: i32 = 28;
pub const ERROR_ITEMS_SHORT: i32 = 154;
pub const ERROR_CURRENCY_SHORT: i32 = 192;

#[derive(Debug, Clone, PartialEq)]
pub struct Upgrade {
    pub talents: DbSeasonTalent,
    pub items: Vec<ItemRow>,
    pub currency: Vec<(i32, i64)>,
}

pub fn decode(bytes: Option<&[u8]>) -> Result<DbSeasonTalent, String> {
    match bytes {
        None => Ok(seed(&BTreeMap::new())),
        Some(bytes) => {
            DbSeasonTalent::decode(bytes).map_err(|error| format!("invalid season talent: {error}"))
        }
    }
}

fn seed(nodes: &BTreeMap<i64, DbSeasonTalentNode>) -> DbSeasonTalent {
    let mut talents = DbSeasonTalent {
        ro3_define_sync_version: 9998,
        cur_plan_id: 0,
        talent_nodes: nodes.clone().into_iter().collect(),
        ..Default::default()
    };
    for plan in 0..5 {
        talents.plan.insert(
            plan,
            SeasonTalentPlan {
                talent_nodes: nodes.clone().into_iter().collect(),
                plan_name: format!("Plan {}", plan + 1),
            },
        );
    }
    talents
}

fn graph(data: &GameData) -> BTreeMap<i64, (&serde_json::Value, i64)> {
    data.table("SeasonTalentConfig")
        .values()
        .filter_map(|row| {
            let id = int(row, "_iId");
            (id > 0).then_some((id, (row, int(row, "_iTalentTreeID"))))
        })
        .collect()
}

fn trees(data: &GameData) -> Vec<i64> {
    let mut trees = data
        .table("SeasonTalentTreeConfig")
        .values()
        .map(|row| int(row, "_iId"))
        .filter(|id| *id > 0)
        .collect::<Vec<_>>();
    trees.sort_unstable();
    trees.dedup();
    trees.into_iter().take(2).collect()
}

fn effect<'a>(
    data: &'a GameData,
    node: &serde_json::Value,
    level: i64,
    career: i32,
) -> Option<&'a serde_json::Value> {
    let group = int(node, "_iLevelGroupId");
    let rows = data
        .table("SeasonTalentEffectConfig")
        .iter()
        .filter(|(_, row)| {
            let job = int(row, "_iJobId");
            int(row, "_iGroup") == group
                && int(row, "_iLevel") == level
                && (job == 0 || job == i64::from(career))
        })
        .collect::<Vec<_>>();
    rows.iter()
        .find(|(_, row)| int(row, "_iJobId") == i64::from(career))
        .or_else(|| rows.iter().find(|(_, row)| int(row, "_iJobId") == 0))
        .map(|(_, row)| *row)
}

fn supported(node: &serde_json::Value, effect: &serde_json::Value) -> bool {
    int(node, "_iType") == 0
        && !ro3_data::pairs(effect, "_kAttrs").is_empty()
        && effect
            .get("_kCosts")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|values| !values.is_empty())
        && effect
            .get("_kSpecialEffectList")
            .and_then(serde_json::Value::as_array)
            .is_none_or(|values| values.is_empty())
        && effect
            .get("_kProfessionID")
            .and_then(serde_json::Value::as_array)
            .is_none_or(|values| values.is_empty())
        && int(effect, "_iSkillPoint") == 0
        && int(effect, "_kSkillPointCosts") == 0
}

fn context<'a>(role: &'a RoleInWorld, data: &'a GameData, start: u64) -> FunctionContext<'a> {
    FunctionContext {
        data,
        role: &role.row,
        items: &role.items,
        currency: &role.currency,
        task_book: role.task_book.as_ref().map(|(book, _)| book),
        server_start_secs: start,
        now_secs: crate::now_secs(),
    }
}

fn total_level(talents: &DbSeasonTalent) -> i64 {
    talents
        .plan
        .get(&talents.cur_plan_id)
        .map(|plan| {
            plan.talent_nodes
                .values()
                .map(|node| node.current_level)
                .sum()
        })
        .unwrap_or(0)
}

/// Function 1003 availability. The task/function prerequisites are evaluated before
/// any talent graph is exposed to the client.
pub(crate) fn available(data: &GameData, role: &RoleInWorld, start: u64) -> bool {
    available_for(&context(role, data, start))
}

pub(crate) fn available_for(context: &FunctionContext<'_>) -> bool {
    let data = context.data;
    if !crate::tasks::is_delivered(context.task_book, 10101170)
        || !crate::tasks::is_delivered(context.task_book, 10103160)
        || !crate::function_open(context, 10, 0)
    {
        return false;
    }
    let nodes = graph(data);
    let allowed = trees(data);
    !nodes.is_empty()
        && allowed.iter().any(|tree| {
            nodes.values().any(|(_, node_tree)| node_tree == tree)
                && tree_open_for(context, *tree, 0)
        })
}

fn tree_open(data: &GameData, role: &RoleInWorld, start: u64, tree: i64, total: i64) -> bool {
    tree_open_for(&context(role, data, start), tree, total)
}

fn tree_open_for(context: &FunctionContext<'_>, tree: i64, total: i64) -> bool {
    let data = context.data;
    let Some(row) = data.row("SeasonTalentTreeConfig", tree) else {
        return false;
    };
    let playbook = row
        .get("_kMultiverseArray")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|values| values.iter().any(|value| value.as_i64() == Some(1)));
    playbook
        && total >= int(row, "_iNeedLevel")
        && crate::function_condition(context, int(row, "_iTreeCondition"), 0)
}

pub(crate) fn refresh(
    data: &GameData,
    role: &RoleInWorld,
    start: u64,
    talents: &mut DbSeasonTalent,
) -> Vec<(i64, f64)> {
    let nodes = graph(data);
    if nodes.is_empty() {
        talents.plan.clear();
        talents.talent_nodes.clear();
        talents.unlocked_node.clear();
        talents.unlocked_trees.clear();
        return Vec::new();
    }
    if talents.plan.is_empty() {
        *talents = seed(&BTreeMap::new());
    }
    talents.ro3_define_sync_version = 9998;
    if !talents.plan.contains_key(&talents.cur_plan_id) {
        talents.cur_plan_id = 0;
    }
    for id in nodes.keys() {
        talents.talent_nodes.entry(*id).or_default();
        for plan in talents.plan.values_mut() {
            plan.talent_nodes.entry(*id).or_default();
        }
    }
    let total = total_level(talents);
    talents.unlocked_trees.clear();
    for tree in trees(data) {
        talents
            .unlocked_trees
            .insert(tree, tree_open(data, role, start, tree, total));
    }
    let active = talents.cur_plan_id;
    let plan = talents.plan.get(&active).cloned().unwrap_or_default();
    let mut attrs = Vec::new();
    talents.unlocked_node.clear();
    for (id, (node, tree)) in &nodes {
        if !allowed_tree(talents, *tree) {
            continue;
        }
        let parent_ready =
            int(node, "_iIsStartPoint") == 1 || has_parent_ready(data, &nodes, &plan, *id);
        let activated = parent_ready
            && total >= int(node, "_iNeedLevel")
            && talents.unlocked_trees.get(tree).copied().unwrap_or(false);
        talents.unlocked_node.insert(*id, activated);
        if let Some(level) = plan.talent_nodes.get(id).map(|node| node.current_level) {
            if level > 0 {
                if let Some(effect) = effect(data, node, level, role.row.career) {
                    if supported(node, effect) {
                        attrs.extend(ro3_data::pairs(effect, "_kAttrs"));
                    }
                }
            }
        }
    }
    talents.talent_nodes.clear();
    for (id, node) in &nodes {
        let level = talents
            .plan
            .values()
            .filter_map(|plan| plan.talent_nodes.get(id).map(|node| node.current_level))
            .max()
            .unwrap_or(0);
        talents.talent_nodes.insert(
            *id,
            DbSeasonTalentNode {
                talent_id: *id,
                current_level: level,
                is_activated: talents.unlocked_node.get(id).copied().unwrap_or(false),
            },
        );
        let _ = node;
    }
    attrs
}

fn allowed_tree(talents: &DbSeasonTalent, tree: i64) -> bool {
    talents.unlocked_trees.get(&tree).copied().unwrap_or(false)
}

fn has_parent_ready(
    data: &GameData,
    nodes: &BTreeMap<i64, (&serde_json::Value, i64)>,
    plan: &SeasonTalentPlan,
    child: i64,
) -> bool {
    nodes.iter().any(|(id, (node, _))| {
        numbers(node, "_kAfterids").contains(&(child as f64))
            && plan
                .talent_nodes
                .get(id)
                .map(|node| node.current_level)
                .unwrap_or(0)
                >= int(
                    data.row("SeasonTalentConfig", *id)
                        .unwrap_or(&serde_json::Value::Null),
                    "_iMaxLevel",
                )
    })
}

fn costs(value: &serde_json::Value) -> BTreeMap<i32, i64> {
    let mut result = BTreeMap::new();
    if let Some(values) = value.as_array() {
        if values.len() >= 2 && values[0].is_number() && values[1].is_number() {
            let entry = ro3_data::number(&values[0]).unwrap_or(0.0) as i32;
            let count = ro3_data::number(&values[1]).unwrap_or(0.0) as i64;
            if entry > 0 && count > 0 {
                result.insert(entry, count);
            }
        } else {
            for pair in values {
                let Some(pair) = pair.as_array() else {
                    continue;
                };
                if pair.len() < 2 {
                    continue;
                }
                let entry = ro3_data::number(&pair[0]).unwrap_or(0.0) as i32;
                let count = ro3_data::number(&pair[1]).unwrap_or(0.0) as i64;
                if entry > 0 && count > 0 {
                    *result.entry(entry).or_default() = result
                        .get(&entry)
                        .copied()
                        .unwrap_or(0)
                        .saturating_add(count);
                }
            }
        }
    }
    result
}

fn pay(
    data: &GameData,
    items: &mut Vec<ItemRow>,
    currency: &mut Vec<(i32, i64)>,
    value: &serde_json::Value,
) -> Result<(), i32> {
    for (entry, mut needed) in costs(value) {
        let row = data
            .row("ItemConfig", i64::from(entry))
            .ok_or(ERROR_FEATURE)?;
        if int(row, "_iType") == 1 {
            let amount = currency
                .iter_mut()
                .find(|(id, _)| *id == entry)
                .map(|(_, amount)| amount)
                .ok_or(ERROR_CURRENCY_SHORT)?;
            if *amount < needed {
                return Err(ERROR_CURRENCY_SHORT);
            }
            *amount -= needed;
        } else {
            while needed > 0 {
                let index = items
                    .iter()
                    .position(|item| item.grid == 0 && item.entry == entry && item.stack > 0)
                    .ok_or(ERROR_ITEMS_SHORT)?;
                let taken = i64::from(items[index].stack).min(needed);
                items[index].stack -= taken as i32;
                needed -= taken;
                if items[index].stack == 0 {
                    items.remove(index);
                }
            }
        }
    }
    currency.retain(|(_, amount)| *amount > 0);
    Ok(())
}

pub(crate) fn upgrade(
    data: &GameData,
    role: &RoleInWorld,
    start: u64,
    talents: &mut DbSeasonTalent,
    id: i64,
) -> Result<Upgrade, i32> {
    if !available(data, role, start) {
        return Err(ERROR_FEATURE);
    }
    let nodes = graph(data);
    if talents.plan.is_empty() {
        *talents = seed(&BTreeMap::new());
    }
    let (node, tree) = nodes.get(&id).copied().ok_or(ERROR_INVALID)?;
    if !trees(data).contains(&tree) {
        return Err(ERROR_INVALID);
    }
    let active = talents.cur_plan_id;
    let current = talents
        .plan
        .get(&active)
        .and_then(|plan| plan.talent_nodes.get(&id))
        .map(|node| node.current_level)
        .unwrap_or(0);
    if current >= int(node, "_iMaxLevel") {
        return Err(ERROR_MAX_LEVEL);
    }
    let next = current + 1;
    let effect = effect(data, node, next, role.row.career).ok_or(ERROR_FEATURE)?;
    if !supported(node, effect) {
        return Err(ERROR_FEATURE);
    }
    let mut next_talents = talents.clone();
    let total = total_level(&next_talents);
    if !tree_open(data, role, start, tree, total)
        || total < int(node, "_iNeedLevel")
        || !(int(node, "_iIsStartPoint") == 1
            || next_talents
                .plan
                .get(&active)
                .is_some_and(|plan| has_parent_ready(data, &nodes, plan, id)))
    {
        return Err(ERROR_LOCKED);
    }
    let mut items = role.items.clone();
    let mut currency = role.currency.clone();
    pay(
        data,
        &mut items,
        &mut currency,
        effect.get("_kCosts").unwrap_or(&serde_json::Value::Null),
    )?;
    let plan = next_talents.plan.get_mut(&active).ok_or(ERROR_INVALID)?;
    plan.talent_nodes.insert(
        id,
        DbSeasonTalentNode {
            talent_id: id,
            current_level: next,
            is_activated: true,
        },
    );
    refresh(data, role, start, &mut next_talents);
    Ok(Upgrade {
        talents: next_talents,
        items,
        currency,
    })
}

pub fn full_increment(talents: &DbSeasonTalent, version: i64) -> DbSeasonTalentIncrement {
    use db_season_talent_increment::*;
    DbSeasonTalentIncrement {
        version,
        sync_all_mark: true,
        plan: talents
            .plan
            .iter()
            .map(|(id, plan)| {
                (
                    *id,
                    PlanFieldIncrement {
                        value: Some(plan_field_increment::Value::All(plan.clone())),
                    },
                )
            })
            .collect(),
        unlocked_trees: talents
            .unlocked_trees
            .iter()
            .map(|(id, open)| {
                (
                    *id,
                    UnlockedTreesFieldIncrement {
                        value: Some(unlocked_trees_field_increment::Value::All(*open)),
                    },
                )
            })
            .collect(),
        unlocked_node: talents
            .unlocked_node
            .iter()
            .map(|(id, open)| {
                (
                    *id,
                    UnlockedNodeFieldIncrement {
                        value: Some(unlocked_node_field_increment::Value::All(*open)),
                    },
                )
            })
            .collect(),
        talent_nodes: talents
            .talent_nodes
            .iter()
            .map(|(id, node)| {
                (
                    *id,
                    TalentNodesFieldIncrement {
                        value: Some(talent_nodes_field_increment::Value::All(*node)),
                    },
                )
            })
            .collect(),
        battle_oath_level: Some(talents.battle_oath_level),
        battle_oath_max_level: Some(talents.battle_oath_max_level),
        cur_plan_id: Some(talents.cur_plan_id),
    }
}

pub fn switch_plan(talents: &mut DbSeasonTalent, plan: i64) -> bool {
    if !talents.plan.contains_key(&plan) {
        return false;
    }
    talents.cur_plan_id = plan;
    true
}

pub fn rename_plan(talents: &mut DbSeasonTalent, plan: i64, name: String) -> bool {
    let Some(target) = talents.plan.get_mut(&plan) else {
        return false;
    };
    if name.trim().is_empty() || name.chars().count() > 8 || name.chars().any(char::is_control) {
        return false;
    }
    target.plan_name = name;
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn graph_uses_reverse_parent_edges_and_seeds_five_plans() {
        let root = std::env::temp_dir().join(format!("ro3-talents-{}", std::process::id()));
        std::fs::create_dir_all(root.join("config")).unwrap();
        for (name, value) in [
            (
                "SeasonTalentTreeConfig",
                json!({"1":{"_iId":1,"_iNeedLevel":0,"_kMultiverseArray":[1]}}),
            ),
            (
                "SeasonTalentConfig",
                json!({
                    "10":{"_iId":10,"_iTalentTreeID":1,"_iIsStartPoint":1,"_iMaxLevel":1,"_iLevelGroupId":1,"_kAfterids":[11]},
                    "11":{"_iId":11,"_iTalentTreeID":1,"_iMaxLevel":1,"_iLevelGroupId":1}
                }),
            ),
            (
                "SeasonTalentEffectConfig",
                json!({
                    "20":{"_iId":20,"_iGroup":1,"_iLevel":1,"_iJobId":0,"_kAttrs":[[1,2]],"_kCosts":[[7,1]]},
                    "21":{"_iId":21,"_iGroup":1,"_iLevel":2,"_iJobId":0,"_kAttrs":[[1,3]],"_kCosts":[[7,1]]}
                }),
            ),
            ("ItemConfig", json!({"7":{"_iID":7,"_iType":1}})),
        ] {
            std::fs::write(
                root.join("config").join(format!("{name}.json")),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        let data = GameData::load(&root);
        let mut talents = seed(&BTreeMap::new());
        assert_eq!(talents.plan.len(), 5);
        talents.plan.get_mut(&0).unwrap().talent_nodes.insert(
            10,
            DbSeasonTalentNode {
                talent_id: 10,
                current_level: 1,
                is_activated: true,
            },
        );
        let nodes = graph(&data);
        assert!(has_parent_ready(&data, &nodes, &talents.plan[&0], 11));
        let _ = std::fs::remove_dir_all(root);
    }
}

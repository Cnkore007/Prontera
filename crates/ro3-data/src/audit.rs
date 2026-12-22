//! Read-only content audits for the client export. These checks never mutate or copy
//! client assets; they report broken references and coverage gaps before gameplay use.

use serde::Serialize;
use serde_json::Value;

use crate::tasks::RETIRED_ROOT_PREREQUISITE;
use crate::{int, numbers, GameData, WorldData};

#[derive(Debug, Clone, Default, Serialize)]
pub struct ContentAudit {
    pub tables: usize,
    pub equipment_by_rank: std::collections::BTreeMap<i32, usize>,
    pub equipment_total: usize,
    pub craft_recipes: usize,
    pub enchantments: usize,
    pub special_effects: usize,
    pub card_upgrade_rows: usize,
    pub non_cash_shop_commodities: usize,
    pub currency_entries: usize,
    pub maps_total: usize,
    pub maps_with_arrival: usize,
    pub maps_with_nav: usize,
    pub maps_with_npcs: usize,
    pub maps_with_spawns: usize,
    pub maps_with_unreachable_npcs: usize,
    pub maps_with_unreachable_spawns: usize,
    pub tasks_total: usize,
    pub tasks_supported: usize,
    pub tasks_unsupported: usize,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

impl ContentAudit {
    pub fn ok(&self) -> bool {
        self.errors.is_empty()
    }
}

fn pairs(row: &Value, field: &str) -> Vec<(i64, i64)> {
    row.get(field)
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(|pair| {
                    let pair = pair.as_array()?;
                    Some((
                        crate::number(pair.first()?)? as i64,
                        crate::number(pair.get(1)?)? as i64,
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn triples(row: &Value, field: &str) -> Vec<(i64, i64, i64)> {
    row.get(field)
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(|value| {
                    let value = value.as_array()?;
                    Some((
                        crate::number(value.first()?)? as i64,
                        crate::number(value.get(1)?)? as i64,
                        crate::number(value.get(2)?)? as i64,
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Audits the equipment/craft/refine/enchant/card/map references that the current
/// server actually consumes. Counts are data-driven; the inventory's expected totals
/// are not hard-coded because private-server exports may differ.
pub fn audit(data: &GameData, world: &WorldData) -> ContentAudit {
    let mut report = ContentAudit {
        tables: data.tables.len(),
        ..Default::default()
    };
    for required in ["ItemConfig", "EquipConfig", "MapConfig"] {
        if !data.has_table(required) {
            report
                .errors
                .push(format!("required table {required} is missing"));
        }
    }

    for row in data.table("ItemConfig").values() {
        if int(row, "_iType") != 5 {
            continue;
        }
        report.equipment_total += 1;
        let equip_id = int(row, "_iEquipId");
        let Some(equip) = data.row("EquipConfig", equip_id) else {
            report.errors.push(format!(
                "equipment {} references missing EquipConfig {equip_id}",
                int(row, "_iID")
            ));
            continue;
        };
        let rank = int(equip, "_iRank") as i32;
        *report.equipment_by_rank.entry(rank).or_default() += 1;
        if !(1..=7).contains(&rank) {
            report.warnings.push(format!(
                "equipment {} has rank {rank}; T8-T15 remains closed",
                int(row, "_iID")
            ));
        }
    }

    for row in data.table("EquipCraftConfig").values() {
        report.craft_recipes += 1;
        let rank = int(row, "_iRank");
        if !(1..=7).contains(&rank) {
            report.warnings.push(format!(
                "craft recipe {} is outside T1-T7",
                int(row, "_iID")
            ));
        }
        for (_, entry) in pairs(row, "_kQualityEquipID") {
            if !data.table("ItemConfig").contains_key(&entry.to_string()) {
                report.errors.push(format!(
                    "craft recipe {} references missing item {entry}",
                    int(row, "_iID")
                ));
            }
        }
        for (entry, count) in pairs(row, "_kCost") {
            if count > 0 && !data.table("ItemConfig").contains_key(&entry.to_string()) {
                report.errors.push(format!(
                    "craft recipe {} cost references missing item {entry}",
                    int(row, "_iID")
                ));
            }
        }
    }

    for grid in 1..=7 {
        for level in 1..=18 {
            if data.table("RefiningTable").values().any(|row| {
                int(row, "_iEquipType") == grid && int(row, "_iRefiningInterval") == level
            }) {
                continue;
            }
            report.warnings.push(format!(
                "RefiningTable has no grid {grid} level {level} row"
            ));
        }
    }

    for row in data.table("Enchantment").values() {
        report.enchantments += 1;
        for id in numbers(row, "_iEnchantIDs") {
            if !data.table("EnchantIDConfig").contains_key(&id.to_string()) {
                report.errors.push(format!(
                    "enchantment {} references missing EnchantIDConfig {id}",
                    int(row, "_iID")
                ));
            }
        }
        for id in numbers(row, "_iSkills") {
            if !data
                .table("SpecialEffectConfig")
                .contains_key(&id.to_string())
            {
                report.errors.push(format!(
                    "enchantment {} references missing SpecialEffectConfig {id}",
                    int(row, "_iID")
                ));
            }
        }
    }
    report.special_effects = data.table("SpecialEffectConfig").len();
    report.card_upgrade_rows = data.table("CardUpgradeConfig").len();
    for row in data.table("CardUpgradeConfig").values() {
        let level = int(row, "_iLevel");
        if !(0..=15).contains(&level) {
            report.warnings.push(format!(
                "CardUpgradeConfig row {} is outside level 0..15",
                int(row, "_iID")
            ));
        }
    }

    for row in data.table("ItemConfig").values() {
        if int(row, "_iType") == 1 {
            report.currency_entries += 1;
        }
    }
    for row in data.table("ShopCommodityConfig").values() {
        let class = int(row, "_iClassID");
        let shop = data
            .table("ShopConfig")
            .values()
            .find(|shop| int(shop, "_iClassID") == class);
        if shop.is_some_and(|shop| matches!(int(shop, "_iShopType"), 2 | 3)) {
            report.non_cash_shop_commodities += 1;
            let goods = int(row, "_iItemId");
            if !data.table("ItemConfig").contains_key(&goods.to_string()) {
                report.errors.push(format!(
                    "shop commodity {} references missing item {goods}",
                    int(row, "_iID")
                ));
            }
        }
    }

    for row in data.table("MapConfig").values() {
        let scene = int(row, "_iID");
        if scene <= 0 {
            continue;
        }
        report.maps_total += 1;
        let map = world.map(scene);
        if map.arrival().is_some() {
            report.maps_with_arrival += 1;
        } else {
            report
                .warnings
                .push(format!("map {scene} has no authored arrival"));
        }
        if map.nav.is_some() {
            report.maps_with_nav += 1;
        } else {
            report.warnings.push(format!("map {scene} has no nav grid"));
        }
        if !map.npcs.is_empty() {
            report.maps_with_npcs += 1;
        }
        if !map.spawn_groups.is_empty() {
            report.maps_with_spawns += 1;
        }
        if let (Some(nav), Some(arrival)) = (map.nav.as_ref(), map.arrival()) {
            let reach = nav.reachable(&[[arrival.x, arrival.y, arrival.z]]);
            if map
                .npcs
                .iter()
                .any(|npc| !reach.contains(nav, npc.x, npc.y, npc.z))
            {
                report.maps_with_unreachable_npcs += 1;
                report.warnings.push(format!(
                    "map {scene} has NPCs unreachable from its authored arrival"
                ));
            }
            if map
                .spawn_groups
                .iter()
                .flat_map(|group| group.points.iter())
                .any(|point| !reach.contains(nav, point.x, point.y, point.z))
            {
                report.maps_with_unreachable_spawns += 1;
                report.warnings.push(format!(
                    "map {scene} has monster spawns unreachable from its authored arrival"
                ));
            }
        }
    }
    audit_tasks(data, world, &mut report);
    report
}

fn task_longs(row: &Value, field: &str) -> Vec<i64> {
    row.get(field)
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .map(|value| crate::int_value(value).unwrap_or(0))
                .collect()
        })
        .unwrap_or_default()
}

fn task_actions(row: &Value, field: &str) -> Vec<Vec<String>> {
    row.get(field)
        .and_then(Value::as_array)
        .map(|slots| {
            slots
                .iter()
                .map(|slot| {
                    slot.as_array()
                        .map(|values| {
                            values
                                .iter()
                                .map(|value| match value {
                                    Value::String(text) => text.clone(),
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

fn action_opcode(
    data: &GameData,
    action: &[String],
    task_id: i64,
    report: &mut ContentAudit,
) -> Option<i64> {
    if action.is_empty() || action[0].is_empty() {
        return Some(0);
    }
    let Ok(opcode) = action[0].parse::<i64>() else {
        report
            .errors
            .push(format!("task {task_id} has a non-numeric action opcode"));
        return None;
    };
    let Some(row) = data.row("ActionConfig", opcode) else {
        report.errors.push(format!(
            "task {task_id} references missing ActionConfig {opcode}"
        ));
        return None;
    };
    Some(match int(row, "_iEXECHost") {
        1 | 2 => opcode,
        _ => 0,
    })
}

fn audit_task_award(
    data: &GameData,
    task_id: i64,
    award_id: i64,
    report: &mut ContentAudit,
) -> bool {
    if award_id <= 0 {
        return true;
    }
    let Some(group) = data.row("MultiverseGroupConfig", award_id) else {
        report.errors.push(format!(
            "task {task_id} references missing MultiverseGroupConfig {award_id}"
        ));
        return false;
    };
    if int(group, "_iType") != 0 {
        report.warnings.push(format!(
            "task {task_id} award group {award_id} uses unsupported type {}",
            int(group, "_iType")
        ));
        return false;
    }
    let award = int(group, "_iValue_default");
    let Some(rows) = data.row("AwardConfig", award) else {
        report.errors.push(format!(
            "task {task_id} references missing AwardConfig {award}"
        ));
        return false;
    };
    let entries: Vec<&Value> = match rows {
        Value::Array(values) => values.iter().collect(),
        other => vec![other],
    };
    let mut valid = true;
    for entry in entries {
        let exp = task_longs(entry, "_kEXP");
        if !(exp.is_empty()
            || (exp.len() >= 2 && exp[0] == 1 && exp[1] > 0 && exp[1] <= i64::from(i32::MAX)))
        {
            report
                .errors
                .push(format!("task {task_id} award {award} has invalid Base EXP"));
            valid = false;
        }
        for (item, count, bind) in crate::audit::triples(entry, "_kAward") {
            if bind != 0 {
                report.warnings.push(format!(
                    "task {task_id} award {award} grants bound item {item}; binding is not ported"
                ));
                valid = false;
            }
            if count <= 0 || (item != 100 && data.row("ItemConfig", item).is_none()) {
                report.errors.push(format!(
                    "task {task_id} award {award} references invalid item {item} x{count}"
                ));
                valid = false;
            }
        }
        for pool in numbers(entry, "_iDropPool") {
            if data.row("DropPoolConfig", pool as i64).is_none() {
                report.errors.push(format!(
                    "task {task_id} award {award} references missing DropPoolConfig {pool}"
                ));
                valid = false;
            }
        }
    }
    valid
}

fn audit_tasks(data: &GameData, world: &WorldData, report: &mut ContentAudit) {
    if !data.has_table("TaskConfig") {
        report
            .warnings
            .push("TaskConfig is missing; task audit skipped".into());
        return;
    }
    let mut tasks = std::collections::HashMap::new();
    for (key, row) in data.table("TaskConfig") {
        let id = int(row, "_iTaskID");
        if id <= 0 {
            report
                .errors
                .push(format!("TaskConfig row {key} has invalid task id {id}"));
            continue;
        }
        if tasks.insert(id, row).is_some() {
            report.errors.push(format!("duplicate TaskConfig id {id}"));
        }
    }
    report.tasks_total = tasks.len();

    for (id, row) in &tasks {
        let before_errors = report.errors.len();
        let before_warnings = report.warnings.len();
        let mut supported = true;
        let pre = task_longs(row, "_kPreTask");
        for required in &pre {
            if *required != RETIRED_ROOT_PREREQUISITE && !tasks.contains_key(required) {
                report.errors.push(format!(
                    "task {id} references missing prerequisite {required}"
                ));
            }
        }
        if int(row, "_iCondition") != 0 {
            report.warnings.push(format!(
                "task {id} uses unsupported condition {}",
                int(row, "_iCondition")
            ));
            supported = false;
        }
        let accept = task_longs(row, "_kAcceptTask");
        let deliver = task_longs(row, "_kDeliverTask");
        if !matches!(accept.first().copied().unwrap_or(0), 1..=3) {
            report
                .warnings
                .push(format!("task {id} has unsupported accept mode"));
            supported = false;
        }
        if !matches!(deliver.first().copied().unwrap_or(0), 1..=3) {
            report
                .warnings
                .push(format!("task {id} has unsupported delivery mode"));
            supported = false;
        }
        for (kind, args) in [("accept", &accept), ("delivery", &deliver)] {
            if args.len() >= 5 && args[1] > 0 && data.row("NPCConfig", args[1]).is_none() {
                report.errors.push(format!(
                    "task {id} {kind} references missing NPCConfig {}",
                    args[1]
                ));
            }
        }
        let targets = row
            .get("_kProgressTarget")
            .and_then(Value::as_array)
            .map(|values| {
                values
                    .iter()
                    .filter_map(|value| value.as_array())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if targets.is_empty() {
            report
                .warnings
                .push(format!("task {id} has no progress target"));
            supported = false;
        }
        for target in targets {
            let Some(kind_value) = target.first() else {
                report
                    .warnings
                    .push(format!("task {id} has an empty progress target"));
                supported = false;
                continue;
            };
            let kind = crate::int_value(kind_value).unwrap_or(0);
            match kind {
                104001 => {
                    if target.len() != 4 {
                        report
                            .warnings
                            .push(format!("task {id} has a malformed dialog target"));
                        supported = false;
                        continue;
                    }
                    let npc = crate::int_value(&target[1]).unwrap_or(0);
                    let scene = crate::int_value(&target[2]).unwrap_or(0);
                    let dialog = crate::int_value(&target[3]).unwrap_or(0);
                    let map = world.map(scene);
                    let authored = map.points.contains_key(&npc)
                        || map
                            .npcs
                            .iter()
                            .any(|npc_entry| i64::from(npc_entry.npc_id) == npc)
                        || map.task_npc_points.contains_key(&npc);
                    let client_story = int(row, "_iTaskType") == 1
                        && data.row("MapConfig", scene).is_some()
                        && ((npc == dialog && data.row("DialogueConfig", dialog).is_some())
                            || data.row("NPCConfig", npc).is_some());
                    if npc > 0 && !authored && !client_story {
                        report.errors.push(format!(
                            "task {id} dialog target references missing scene {scene} point/NPC {npc}"
                        ));
                    }
                }
                104003 => {
                    if target.len() < 3
                        || data
                            .row("MapConfig", crate::int_value(&target[1]).unwrap_or(0))
                            .is_none()
                    {
                        report
                            .warnings
                            .push(format!("task {id} has a malformed area target"));
                        supported = false;
                    }
                }
                101002 | 104012 | 104013 | 101019 => {
                    if target.len() != 2 || crate::int_value(&target[1]).unwrap_or(0) <= 0 {
                        report
                            .warnings
                            .push(format!("task {id} has a malformed passive target"));
                        supported = false;
                    }
                }
                104005 => {
                    if target.len() != 2
                        || data
                            .row("JobConfig", crate::int_value(&target[1]).unwrap_or(0))
                            .is_none()
                    {
                        report
                            .warnings
                            .push(format!("task {id} has a malformed job-change target"));
                        supported = false;
                    }
                }
                104004 => {
                    if target.len() != 2
                        || !tasks.contains_key(&crate::int_value(&target[1]).unwrap_or(0))
                    {
                        report
                            .warnings
                            .push(format!("task {id} has a malformed task-done target"));
                        supported = false;
                    }
                }
                106701 => {
                    if target.len() != 2 || crate::int_value(&target[1]) != Some(1) {
                        report
                            .warnings
                            .push(format!("task {id} has a malformed PYD download target"));
                        supported = false;
                    }
                }
                103046 => {
                    if target.len() != 3 || crate::int_value(&target[2]).unwrap_or(0) <= 0 {
                        report
                            .warnings
                            .push(format!("task {id} has a malformed client-interact target"));
                        supported = false;
                    } else {
                        let interaction = crate::int_value(&target[1]).unwrap_or(0);
                        let npc = interaction / 100;
                        if let Some(row) = data.row("NPCConfig", npc) {
                            let listed = row
                                .get("_iInteractID")
                                .and_then(Value::as_array)
                                .is_some_and(|ids| {
                                    ids.iter()
                                        .any(|id| crate::int_value(id) == Some(interaction))
                                });
                            if !listed {
                                report.warnings.push(format!("task {id} interaction {interaction} is absent from NPCConfig {npc}"));
                            }
                        }
                    }
                }
                103050 | 103051 => {
                    let submit_ok = kind != 103051
                        || (target.len() == 4 && crate::int_value(&target[3]) == Some(1));
                    if !submit_ok
                        || target.len() < 3
                        || crate::int_value(&target[2]).unwrap_or(0) <= 0
                        || data
                            .row("ItemConfig", crate::int_value(&target[1]).unwrap_or(0))
                            .is_none()
                    {
                        report
                            .warnings
                            .push(format!("task {id} has a malformed collect/submit target"));
                        supported = false;
                    }
                }
                103042 => {
                    if target.len() != 3
                        || crate::int_value(&target[2]).unwrap_or(0) <= 0
                        || data
                            .row("ItemConfig", crate::int_value(&target[1]).unwrap_or(0))
                            .is_none()
                    {
                        report
                            .warnings
                            .push(format!("task {id} has a malformed item-use target"));
                        supported = false;
                    }
                }
                106002 => {
                    if target.len() != 3
                        || crate::int_value(&target[1]).is_none_or(|quality| quality < 0)
                        || crate::int_value(&target[2]).is_none_or(|count| count <= 0)
                    {
                        report.warnings.push(format!(
                            "task {id} has a malformed equipment-quality target"
                        ));
                        supported = false;
                    }
                }
                104002 | 104014 => {
                    if target.len() < 3
                        || crate::int_value(target.last().unwrap()).unwrap_or(0) <= 0
                    {
                        report
                            .warnings
                            .push(format!("task {id} has a malformed kill target"));
                        supported = false;
                        continue;
                    }
                    for npc in target[1..target.len() - 1]
                        .iter()
                        .filter_map(crate::int_value)
                    {
                        if npc > 0 && data.row("NPCConfig", npc).is_none() {
                            report.errors.push(format!(
                                "task {id} kill target references missing NPCConfig {npc}"
                            ));
                        }
                    }
                }
                310001 => {
                    if target.len() != 3
                        || crate::int_value(&target[1]).unwrap_or(0) <= 0
                        || data
                            .row("MapConfig", crate::int_value(&target[2]).unwrap_or(0))
                            .is_none()
                    {
                        report
                            .warnings
                            .push(format!("task {id} has a malformed kill-on-map target"));
                        supported = false;
                    }
                }
                103043 => {
                    if target.len() != 3
                        || crate::int_value(&target[2]).unwrap_or(0) <= 0
                        || data
                            .row("MapConfig", crate::int_value(&target[1]).unwrap_or(0))
                            .is_none()
                    {
                        report
                            .warnings
                            .push(format!("task {id} has a malformed map-kill target"));
                        supported = false;
                    }
                }
                _ => {
                    report.warnings.push(format!(
                        "task {id} has a progress target outside the supported dialog/kill subset"
                    ));
                    supported = false;
                }
            }
        }
        let before_track_warnings = report.warnings.len();
        for action in task_actions(row, "_kTrack") {
            if action.is_empty() || action[0].is_empty() {
                continue;
            }
            if action[0] == "1" {
                if action.len() < 2 {
                    report
                        .warnings
                        .push(format!("task {id} has a malformed UI track action"));
                    supported = false;
                }
                continue;
            }
            if !matches!(action[0].as_str(), "142" | "143")
                || action.len() < 3
                || action[1].parse::<i64>().is_err()
                || action[2].parse::<i64>().is_err()
            {
                report
                    .warnings
                    .push(format!("task {id} has an unsupported track action"));
                supported = false;
                continue;
            }
            let scene = action[1].parse::<i64>().unwrap_or(0);
            let point = action[2].parse::<i64>().unwrap_or(0);
            if data.row("MapConfig", scene).is_none()
                || !world.map(scene).points.contains_key(&point)
            {
                report.warnings.push(format!(
                    "task {id} track references missing scene {scene} point {point}"
                ));
            }
        }
        let track_warnings = report.warnings.len() - before_track_warnings;
        for action in task_actions(row, "_kAcceptAction") {
            match action_opcode(data, &action, *id, report) {
                Some(0) => {}
                Some(_) => {
                    report.warnings.push(format!(
                        "task {id} has an unsupported server-side accept action"
                    ));
                    supported = false;
                }
                None => {}
            }
        }
        for action in task_actions(row, "_kEXECAction") {
            match action_opcode(data, &action, *id, report) {
                Some(0) => {}
                Some(20) if action.len() == 3 => {
                    let item = action[1].parse::<i64>().unwrap_or(0);
                    let count = action[2].parse::<i64>().unwrap_or(0);
                    if item <= 0 || count <= 0 || data.row("ItemConfig", item).is_none() {
                        report.errors.push(format!(
                            "task {id} delivery action references invalid item {item} x{count}"
                        ));
                    }
                }
                Some(621) if action.len() == 1 => {}
                Some(_) => {
                    report.warnings.push(format!(
                        "task {id} has an unsupported server-side delivery action"
                    ));
                    supported = false;
                }
                None => {}
            }
        }
        let exp = task_longs(row, "_kEXP");
        if !(exp.is_empty()
            || (exp.len() >= 2 && exp[0] == 1 && exp[1] > 0 && exp[1] <= i64::from(i32::MAX)))
        {
            report
                .errors
                .push(format!("task {id} has invalid Base EXP"));
        }
        if !audit_task_award(data, *id, int(row, "_iAward"), report) {
            supported = false;
        }
        if report.errors.len() == before_errors
            && report.warnings.len() - track_warnings == before_warnings
            && supported
        {
            report.tasks_supported += 1;
        } else {
            report.tasks_unsupported += 1;
        }
    }

    const MAX_PREREQUISITE_STEPS: usize = 1_000_000;
    let mut visited = std::collections::HashSet::new();
    let mut steps_remaining = MAX_PREREQUISITE_STEPS;
    for id in tasks.keys() {
        visit(*id, &tasks, &mut visited, &mut steps_remaining, report);
    }
}

/// Iterative depth-first traversal: malformed prerequisite chains cannot overflow the stack,
/// `active` detects back edges, and one shared work budget bounds pathological graphs.
fn visit(
    root: i64,
    tasks: &std::collections::HashMap<i64, &Value>,
    visited: &mut std::collections::HashSet<i64>,
    steps_remaining: &mut usize,
    report: &mut ContentAudit,
) {
    let mut active = std::collections::HashSet::new();
    let mut stack = vec![(root, false)];
    while let Some((id, expanded)) = stack.pop() {
        if *steps_remaining == 0 {
            report
                .errors
                .push("task prerequisite traversal exceeded its work limit".into());
            return;
        }
        *steps_remaining -= 1;
        if expanded {
            active.remove(&id);
            visited.insert(id);
            continue;
        }
        if visited.contains(&id) {
            continue;
        }
        if !active.insert(id) {
            report
                .errors
                .push(format!("task prerequisite cycle includes {id}"));
            continue;
        }
        let Some(row) = tasks.get(&id) else {
            active.remove(&id);
            visited.insert(id);
            continue;
        };
        stack.push((id, true));
        let prerequisites = task_longs(row, "_kPreTask");
        for prerequisite in prerequisites.into_iter().rev() {
            if !visited.contains(&prerequisite) {
                stack.push((prerequisite, false));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    static NEXT: AtomicU64 = AtomicU64::new(0);

    fn data() -> GameData {
        let root = std::env::temp_dir().join(format!(
            "ro3-audit-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::create_dir_all(root.join("sceneeditor")).unwrap();
        for (name, value) in [
            (
                "ItemConfig",
                json!({
                    "1": {"_iID": 1, "_iType": 5, "_iEquipId": 10},
                    "2": {"_iID": 2, "_iType": 2}
                }),
            ),
            ("EquipConfig", json!({"10": {"_iID": 10, "_iRank": 1}})),
            (
                "EquipCraftConfig",
                json!({
                    "20": {"_iID": 20, "_iRank": 1, "_kQualityEquipID": [[1, 1]], "_kCost": [[2, 1]]}
                }),
            ),
            ("EnchantIDConfig", json!({"30": {"_iID": 30}})),
            (
                "Enchantment",
                json!({
                    "40": {"_iID": 40, "_iEnchantIDs": [30], "_iSkills": [50]}
                }),
            ),
            ("SpecialEffectConfig", json!({"50": {"_iID": 50}})),
            (
                "CardUpgradeConfig",
                json!({"60": {"_iID": 60, "_iLevel": 0}}),
            ),
            ("MapConfig", json!({})),
        ] {
            std::fs::write(
                root.join("config").join(format!("{name}.json")),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        GameData::load(&root)
    }

    #[test]
    fn task_audit_reports_supported_subset_broken_references_and_cycles() {
        let root = std::env::temp_dir().join(format!(
            "ro3-audit-tasks-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::create_dir_all(root.join("sceneeditor")).unwrap();
        std::fs::write(
            root.join("sceneeditor/quest.json"),
            serde_json::to_vec(&json!({
                "m_kTaskPoints": {
                    "9": {"npcId": 9, "position": {"x": 0.0, "y": 0.0, "z": 0.0}, "eulerAnglesY": 0.0}
                }
            }))
            .unwrap(),
        )
        .unwrap();
        for (name, value) in [
            ("ItemConfig", json!({})),
            ("EquipConfig", json!({})),
            (
                "MapConfig",
                json!({"10": {"_iID": 10, "_kResSceneEditorName": "quest"}}),
            ),
            ("NPCConfig", json!({"9":{"_iID":9}})),
            ("ActionConfig", json!({})),
            (
                "TaskConfig",
                json!({
                    "7":{"_iTaskID":7,"_kAcceptTask":[3],"_kDeliverTask":[3],"_kProgressTarget":[[104001,9,10,11]]},
                    "8":{"_iTaskID":8,"_kPreTask":[999]},
                    "9":{"_iTaskID":9,"_kPreTask":[10]},
                    "10":{"_iTaskID":10,"_kPreTask":[9]},
                    "11":{"_iTaskID":11,"_kProgressTarget":[[1,9,10,11]]},
                    "12":{"_iTaskID":12,"_kEXECAction":[["99","1","1"]]},
                    "13":{"_iTaskID":13,"_kProgressTarget":[[]]}
                }),
            ),
        ] {
            std::fs::write(
                root.join("config").join(format!("{name}.json")),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        let data = Arc::new(GameData::load(&root));
        let world = WorldData::new(data.clone());
        let report = audit(data.as_ref(), &world);
        assert_eq!(report.tasks_total, 7);
        assert_eq!(report.tasks_supported, 1);
        assert_eq!(report.tasks_unsupported, 6);
        assert!(report.errors.iter().any(|error| error.contains("999")));
        assert!(report.errors.iter().any(|error| error.contains("cycle")));
        assert!(report
            .errors
            .iter()
            .any(|error| error.contains("ActionConfig 99")));
        assert!(report
            .warnings
            .iter()
            .any(|warning| warning.contains("empty progress target")));
        assert!(report
            .warnings
            .iter()
            .any(|warning| warning.contains("supported dialog/kill")));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn task_audit_accepts_retired_root_and_first_chapter_target_shapes() {
        let root =
            std::env::temp_dir().join(format!("ro3-audit-first-chapter-{}", std::process::id()));
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::create_dir_all(root.join("sceneeditor")).unwrap();
        std::fs::write(
            root.join("sceneeditor/quest.json"),
            serde_json::to_vec(&json!({
                "m_kTaskPoints": {
                    "11": {"position": {"x": 1.0, "y": 2.0, "z": 3.0}, "eulerAnglesY": 90.0}
                }
            }))
            .unwrap(),
        )
        .unwrap();
        for (name, value) in [
            ("ItemConfig", json!({})),
            ("EquipConfig", json!({})),
            (
                "MapConfig",
                json!({"10": {"_iID": 10, "_kResSceneEditorName": "quest"}}),
            ),
            (
                "ActionConfig",
                json!({
                    "1": {"_iID": 1, "_iEXECHost": 0},
                    "621": {"_iID": 621, "_iEXECHost": 1}
                }),
            ),
            (
                "TaskConfig",
                json!({
                    "101000": {
                        "_iTaskID": 101000,
                        "_iTaskType": 1,
                        "_kPreTask": [999999],
                        "_kAcceptTask": [1],
                        "_kDeliverTask": [1],
                        "_kProgressTarget": [[106002, 1, 1], [104001, 11, 10, 12]],
                        "_kTrack": [
                            ["1", "TOPBAR", "UI_Sys_BagPanel", "2"],
                            ["142", "10", "999", "-1"]
                        ],
                        "_kEXECAction": [["1", "TOPBAR", "UI_Sys_BagPanel"], ["621"]]
                    }
                }),
            ),
        ] {
            std::fs::write(
                root.join("config").join(format!("{name}.json")),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        let data = Arc::new(GameData::load(&root));
        let world = WorldData::new(data.clone());
        let report = audit(data.as_ref(), &world);
        assert_eq!(report.tasks_total, 1);
        assert_eq!(report.tasks_supported, 1);
        assert_eq!(report.tasks_unsupported, 0);
        assert!(report.ok(), "{:?}", report.errors);
        assert!(!report.errors.iter().any(|error| error.contains("999999")));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn task_audit_handles_deep_prerequisite_chains_iteratively() {
        let root = std::env::temp_dir().join(format!(
            "ro3-audit-deep-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(root.join("config")).unwrap();
        let mut tasks = serde_json::Map::new();
        for id in 1..=5_000_i64 {
            let mut row = serde_json::Map::new();
            row.insert("_iTaskID".into(), json!(id));
            if id > 1 {
                row.insert("_kPreTask".into(), json!([id - 1]));
            }
            tasks.insert(id.to_string(), Value::Object(row));
        }
        for (name, value) in [
            ("ItemConfig", json!({})),
            ("EquipConfig", json!({})),
            ("MapConfig", json!({})),
            ("TaskConfig", Value::Object(tasks)),
        ] {
            std::fs::write(
                root.join("config").join(format!("{name}.json")),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        let data = Arc::new(GameData::load(&root));
        let world = WorldData::new(data.clone());
        let report = audit(data.as_ref(), &world);
        assert_eq!(report.tasks_total, 5_000);
        assert!(!report.errors.iter().any(|error| error.contains("cycle")));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn audit_reports_consumed_content_and_broken_references() {
        let data = Arc::new(data());
        let world = WorldData::new(data.clone());
        let report = audit(data.as_ref(), &world);
        assert!(report.ok(), "{:?}", report.errors);
        assert_eq!(report.equipment_total, 1);
        assert_eq!(report.equipment_by_rank[&1], 1);
        assert_eq!(report.craft_recipes, 1);
        assert_eq!(report.enchantments, 1);
        assert_eq!(report.special_effects, 1);
        assert_eq!(report.card_upgrade_rows, 1);
        assert_eq!(report.maps_total, 0);

        let root = std::env::temp_dir().join(format!(
            "ro3-audit-bad-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config/ItemConfig.json"),
            br#"{"1":{"_iID":1,"_iType":5,"_iEquipId":999}}"#,
        )
        .unwrap();
        std::fs::write(root.join("config/EquipConfig.json"), b"{}").unwrap();
        std::fs::write(root.join("config/MapConfig.json"), b"{}").unwrap();
        let data = Arc::new(GameData::load(&root));
        let world = WorldData::new(data.clone());
        let report = audit(data.as_ref(), &world);
        assert!(!report.ok());
        assert!(report.errors.iter().any(|error| error.contains("999")));
        let _ = std::fs::remove_dir_all(root);
    }
}

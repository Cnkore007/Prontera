//! Saved card-plan state, switching, renaming and full 5026 snapshots.
//!
//! The five-plan count and eight-rune name limit are inferred from
//! `PublicParamConfig.SchemeNum`/`SchemeNameNumMax`, matching upstream `CardService`.

use std::collections::HashMap;

use prost::Message;
use ro3_data::GameData;
use ro3_proto::romsg::db_storage_hole_info_increment::{
    storage_plans_field_increment, treasure_times_field_increment, StoragePlansFieldIncrement,
    TreasureTimesFieldIncrement,
};
use ro3_proto::romsg::{
    DbInsertCardInfo, DbSlotItemInfo, DbStorageHoleInfo, DbStorageHoleInfoIncrement,
    DbStoragePlanInfo, ItemBindInfo, PowerUnit,
};

use super::{socket_error, to_bag};
use crate::{ItemRow, RoleInWorld};

pub(super) const ERROR_PARAMETER: i32 = 82;
pub(super) const ERROR_EQUIP_SLOT: i32 = 654;

/// Config-derived limits, with the values established by upstream's shipped config as fallback.
pub(crate) fn limits(data: &GameData) -> (i32, usize) {
    let value = |key, fallback| {
        data.table("PublicParamConfig")
            .get(key)
            .and_then(ro3_data::int_value)
            .unwrap_or(fallback)
    };
    (
        value("SchemeNum", 5).max(1) as i32,
        value("SchemeNameNumMax", 8).max(1) as usize,
    )
}

fn selection(item: &ItemRow) -> DbSlotItemInfo {
    DbSlotItemInfo {
        item_id: i64::from(item.entry),
        star_level: item.attrs.get(&502).copied().unwrap_or(0),
        treasured: item.attrs.get(&530).copied().unwrap_or(0),
        // This port has no separate bind-type column yet; unbound (0) plus the persisted bind
        // expiry is the same identity the original `Selection` records.
        item_bind_info: Some(ItemBindInfo {
            item_bind_type: 0,
            expire_time_stamp: item.expire_tm,
        }),
    }
}

fn matches(item: &ItemRow, choice: &DbSlotItemInfo) -> bool {
    let Some(bind) = choice.item_bind_info else {
        return false;
    };
    item.grid == 0
        && item.stack > 0
        && i64::from(item.entry) == choice.item_id
        && item.attrs.get(&502).copied().unwrap_or(0) == choice.star_level
        && item.attrs.get(&530).copied().unwrap_or(0) == choice.treasured
        && bind.item_bind_type == 0
        && bind.expire_time_stamp == item.expire_tm
}

fn with_placeholder(mut plan: DbStoragePlanInfo) -> DbStoragePlanInfo {
    if plan.card_info.is_empty() {
        plan.card_info.insert(
            1,
            DbInsertCardInfo {
                card_slot_info: HashMap::from([(1, DbSlotItemInfo::default())]),
            },
        );
    }
    plan
}

/// Snapshots the live socket layout into the current plan (`CaptureActive`).
pub(crate) fn capture_active(plans: &mut DbStorageHoleInfo, items: &[ItemRow]) {
    let Some(plan) = plans.storage_plans.get_mut(&plans.current_plan) else {
        return;
    };
    let mut captured = DbStoragePlanInfo {
        plan_name: plan.plan_name.clone(),
        power: None,
        card_info: HashMap::new(),
    };
    for item in items.iter().filter(|item| item.grid < 0) {
        let (grid, socket) = super::socket_address(item.grid);
        captured
            .card_info
            .entry(grid)
            .or_default()
            .card_slot_info
            .insert(socket, selection(item));
    }
    *plan = with_placeholder(captured);
}

/// New roles start on plan 1; inactive plans carry the Lua reader's empty nested slot.
pub(crate) fn new_plans(data: &GameData, items: &[ItemRow]) -> DbStorageHoleInfo {
    let (count, _) = limits(data);
    let mut plans = DbStorageHoleInfo {
        storage_plans: HashMap::new(),
        current_plan: 1,
        inited: true,
        ..Default::default()
    };
    for index in 1..=count {
        plans.storage_plans.insert(
            index,
            with_placeholder(DbStoragePlanInfo {
                plan_name: format!("Plan {index}"),
                ..Default::default()
            }),
        );
    }
    capture_active(&mut plans, items);
    plans
}

/// Repairs only an invalid current-plan index, as upstream login does.
pub(crate) fn repair_current(plans: &mut DbStorageHoleInfo) -> bool {
    if plans.storage_plans.contains_key(&plans.current_plan) {
        false
    } else {
        plans.current_plan = 1;
        true
    }
}

/// Removes presentation-only power before writing the role blob.
pub(crate) fn storage_blob(mut plans: DbStorageHoleInfo) -> Vec<u8> {
    for plan in plans.storage_plans.values_mut() {
        plan.power = None;
    }
    plans.encode_to_vec()
}

fn selected_power(data: &GameData, choice: &DbSlotItemInfo) -> i64 {
    if choice.item_id <= 0 {
        return 0;
    }
    let entry = choice.item_id as i32;
    let mut total = 0_i64;
    if let Some(row) = super::card_row(data, entry, choice.star_level) {
        total = total.saturating_add(ro3_data::int(
            row,
            if choice.treasured == 1 {
                "_iFlashPower"
            } else {
                "_iPower"
            },
        ));
    }
    total
}

/// Fills live power into a clone for 5026. The current plan uses actual socketed instances;
/// inactive plans use the saved entry/star/flash selection.
pub(crate) fn snapshot(
    data: &GameData,
    items: &[ItemRow],
    plans: &DbStorageHoleInfo,
    version: i64,
) -> DbStorageHoleInfoIncrement {
    let mut wire = plans.clone();
    for (index, plan) in &mut wire.storage_plans {
        let total = if *index == plans.current_plan {
            super::power(data, items)
        } else {
            plan.card_info
                .values()
                .flat_map(|grid| grid.card_slot_info.values())
                .fold(0_i64, |sum, choice| {
                    sum.saturating_add(selected_power(data, choice))
                })
        };
        plan.power = Some(PowerUnit {
            normal_power: total,
            season_power: 0,
        });
    }
    DbStorageHoleInfoIncrement {
        version,
        sync_all_mark: true,
        storage_plans: wire
            .storage_plans
            .into_iter()
            .map(|(index, plan)| {
                (
                    index,
                    StoragePlansFieldIncrement {
                        value: Some(storage_plans_field_increment::Value::All(plan)),
                    },
                )
            })
            .collect(),
        current_plan: Some(wire.current_plan),
        inited: Some(wire.inited),
        treasure_times: wire
            .treasure_times
            .into_iter()
            .map(|(entry, times)| {
                (
                    entry,
                    TreasureTimesFieldIncrement {
                        value: Some(treasure_times_field_increment::Value::All(times)),
                    },
                )
            })
            .collect(),
    }
}

fn target_slots(plan: &DbStoragePlanInfo) -> Vec<(i32, i32, DbSlotItemInfo)> {
    let mut slots = plan
        .card_info
        .iter()
        .flat_map(|(grid, cards)| {
            cards
                .card_slot_info
                .iter()
                .filter(|(_, choice)| choice.item_id > 0)
                .map(move |(socket, choice)| (*grid, *socket, *choice))
        })
        .collect::<Vec<_>>();
    slots.sort_by_key(|(grid, socket, _)| (*grid, *socket));
    slots
}

/// Returns the first exact matching bag instance, then splits one copy from its stack.
fn place_one(items: &mut Vec<ItemRow>, choice: &DbSlotItemInfo, address: i32) -> bool {
    let Some(index) = items
        .iter()
        .filter(|item| matches(item, choice))
        .map(|item| item.guid)
        .min()
        .and_then(|guid| items.iter().position(|item| item.guid == guid))
    else {
        return false;
    };
    let mut guid = items[index].guid;
    if items[index].stack > 1 {
        items[index].stack -= 1;
        let mut one = items[index].clone();
        one.guid = items.iter().map(|item| item.guid).max().unwrap_or(0) + 1;
        one.stack = 1;
        one.sort = 0;
        guid = one.guid;
        items.push(one);
    }
    let item = items
        .iter_mut()
        .find(|item| item.guid == guid)
        .expect("staged card copy");
    item.grid = address;
    true
}

/// Validates the complete target before staging any move. Missing copies and rule conflicts
/// leave their target sockets empty, matching upstream `SwitchPlanAsync`.
pub(crate) fn switch_plan(
    data: &GameData,
    role: &RoleInWorld,
    target_index: i32,
    server_start_secs: u64,
) -> Result<(Vec<ItemRow>, DbStorageHoleInfo), i32> {
    let mut plans = role.card_plans.clone();
    let Some(target) = plans.storage_plans.get(&target_index) else {
        return Err(ERROR_PARAMETER);
    };
    if target_index == plans.current_plan {
        return Ok((role.items.clone(), plans));
    }
    let slots = target_slots(target);
    for (grid, socket, choice) in &slots {
        if socket_error(data, role, *grid, *socket, server_start_secs) != 0
            || !super::fits_grid(data, role, choice.item_id as i32, *grid)
        {
            return Err(ERROR_EQUIP_SLOT);
        }
    }

    let mut items = role.items.clone();
    capture_active(&mut plans, &items);
    let socketed = items
        .iter()
        .filter(|item| item.grid < 0)
        .map(|item| item.guid)
        .collect::<Vec<_>>();
    for guid in socketed {
        to_bag(data, &mut items, guid);
    }
    for (grid, socket, choice) in slots {
        let conflict =
            super::insert_rule_error(data, &items, choice.item_id as i32, &[(grid, socket)], &[])
                != 0;
        if !conflict {
            place_one(&mut items, &choice, super::socket_grid(grid, socket));
        }
    }
    plans.current_plan = target_index;
    capture_active(&mut plans, &items);
    Ok((items, plans))
}

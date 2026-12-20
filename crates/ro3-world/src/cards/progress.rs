//! Deterministic card level/star upgrades (`CardService.LevelUp`/`StarUp`).

use std::collections::BTreeMap;

use super::{address_error, card_row, is_card, item_attr, socket_grid, upgrade_row};
use crate::{ItemRow, RoleInWorld};
use ro3_data::GameData;
use ro3_proto::romsg::DbStorageHoleInfo;

pub(crate) const ERROR_PARAMETER: i32 = 82;
pub(crate) const ERROR_FEATURE_UNAVAILABLE: i32 = 28;
pub(crate) const ERROR_ITEM_MISSING: i32 = 150;
pub(crate) const ERROR_ITEM_NO_CONFIG: i32 = 151;
pub(crate) const ERROR_ITEMS_SHORT: i32 = 154;
pub(crate) const ERROR_CURRENCY_SHORT: i32 = 192;
pub(crate) const ERROR_CARD_MAX_LEVEL: i32 = 1801;
pub(crate) const ERROR_CARD_MAX_STAR: i32 = 1802;
pub(crate) const ERROR_CARD_RANK_FIRST: i32 = 1803;

type Payment = (Vec<ItemRow>, Vec<(i32, i64)>);

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Change {
    pub target_guid: i64,
    pub items: Vec<ItemRow>,
    pub currency: Vec<(i32, i64)>,
    pub plans: DbStorageHoleInfo,
    pub socketed: bool,
    pub plans_changed: bool,
}

fn target_index(
    data: &GameData,
    role: &RoleInWorld,
    source: i32,
    guid: i64,
    grid: i32,
    socket: i32,
) -> Result<usize, i32> {
    match source {
        1 => {
            let index = role
                .items
                .iter()
                .position(|item| item.guid == guid && item.grid == 0)
                .ok_or(ERROR_ITEM_MISSING)?;
            if is_card(data, role.items[index].entry) {
                Ok(index)
            } else {
                Err(ERROR_ITEM_MISSING)
            }
        }
        4 => {
            let error = address_error(data, grid, socket);
            if error != 0 {
                return Err(error);
            }
            let index = role
                .items
                .iter()
                .position(|item| item.grid == socket_grid(grid, socket))
                .ok_or(ERROR_ITEM_MISSING)?;
            if !is_card(data, role.items[index].entry) {
                return Err(ERROR_ITEM_MISSING);
            }
            let same_grid = |item: &ItemRow| {
                (item.grid > 0 && item.grid == grid)
                    || (item.grid < 0 && super::socket_address(item.grid).0 == grid)
            };
            if !role
                .items
                .iter()
                .any(|item| item.guid == guid && same_grid(item))
            {
                return Err(ERROR_ITEM_MISSING);
            }
            Ok(index)
        }
        2 | 3 => Err(ERROR_FEATURE_UNAVAILABLE),
        _ => Err(ERROR_PARAMETER),
    }
}

fn cost_pairs(value: &serde_json::Value) -> Vec<(i64, i64)> {
    let Some(values) = value.as_array() else {
        return Vec::new();
    };
    if values.len() >= 2 && values[0].is_number() && values[1].is_number() {
        return vec![(
            ro3_data::int_value(&values[0]).unwrap_or(0),
            ro3_data::int_value(&values[1]).unwrap_or(0),
        )];
    }
    values
        .iter()
        .filter_map(|pair| {
            let pair = pair.as_array()?;
            if pair.len() < 2 {
                return None;
            }
            Some((
                ro3_data::int_value(&pair[0])?,
                ro3_data::int_value(&pair[1])?,
            ))
        })
        .collect()
}

fn grouped_costs(value: &serde_json::Value) -> BTreeMap<i64, i64> {
    let mut costs = BTreeMap::<i64, i64>::new();
    for (entry, count) in cost_pairs(value) {
        if entry > 0 && count > 0 {
            *costs.entry(entry).or_default() = costs
                .get(&entry)
                .copied()
                .unwrap_or(0)
                .saturating_add(count);
        }
    }
    costs
}

fn pay(
    data: &GameData,
    role: &RoleInWorld,
    value: &serde_json::Value,
    target_guid: i64,
    pristine: bool,
) -> Result<Payment, i32> {
    let costs = grouped_costs(value);
    if costs.is_empty() {
        return Err(ERROR_PARAMETER);
    }
    let mut items = role.items.clone();
    let mut currency = role.currency.clone();
    let mut currency_cost = BTreeMap::<i32, i64>::new();
    for (entry, count) in costs {
        let Some(row) = data.row("ItemConfig", entry) else {
            return Err(ERROR_ITEM_NO_CONFIG);
        };
        if ro3_data::int(row, "_iType") == 1 {
            *currency_cost.entry(entry as i32).or_default() = currency_cost
                .get(&(entry as i32))
                .copied()
                .unwrap_or(0)
                .saturating_add(count);
            continue;
        }
        let mut needed = count;
        while needed > 0 {
            let index = items
                .iter()
                .enumerate()
                .filter(|(_, item)| {
                    item.grid == 0
                        && i64::from(item.entry) == entry
                        && (!pristine
                            || (item_attr(item, 501) == 0
                                && item_attr(item, 502) == 0
                                && item_attr(item, 530) == 0))
                        && i64::from(item.stack) > i64::from(item.guid == target_guid)
                })
                .min_by_key(|(_, item)| (item.guid == target_guid, item.guid))
                .map(|(index, _)| index);
            let Some(index) = index else {
                return Err(ERROR_ITEMS_SHORT);
            };
            let reserved = i64::from(items[index].guid == target_guid);
            let taken = (i64::from(items[index].stack) - reserved).min(needed);
            items[index].stack -= taken as i32;
            needed -= taken;
            if items[index].stack == 0 {
                items.remove(index);
            }
        }
        if needed != 0 {
            return Err(ERROR_ITEMS_SHORT);
        }
    }
    for (entry, count) in currency_cost {
        let Some((_, amount)) = currency.iter_mut().find(|(id, _)| *id == entry) else {
            return Err(ERROR_CURRENCY_SHORT);
        };
        if *amount < count {
            return Err(ERROR_CURRENCY_SHORT);
        }
        *amount -= count;
    }
    currency.retain(|(_, amount)| *amount > 0);
    Ok((items, currency))
}

fn change(
    data: &GameData,
    role: &RoleInWorld,
    address: (i32, i64, i32, i32),
    attr: i32,
    next: i64,
    cost: &serde_json::Value,
    options: (bool, bool),
) -> Result<Change, i32> {
    let (source, guid, grid, socket) = address;
    let (pristine, capture_plan) = options;
    let index = target_index(data, role, source, guid, grid, socket)?;
    let target_guid = role.items[index].guid;
    let socketed = role.items[index].grid < 0;
    let (mut items, currency) = pay(data, role, cost, target_guid, pristine)?;
    let target = items
        .iter_mut()
        .find(|item| item.guid == target_guid)
        .expect("reserved target survives payment");
    target.attrs.insert(attr, next);
    let mut plans = role.card_plans.clone();
    let plans_changed = capture_plan && socketed;
    if plans_changed {
        super::plans::capture_active(&mut plans, &items);
    }
    Ok(Change {
        target_guid,
        items,
        currency,
        plans,
        socketed,
        plans_changed,
    })
}

pub(crate) fn level_up(
    data: &GameData,
    role: &RoleInWorld,
    source: i32,
    guid: i64,
    grid: i32,
    socket: i32,
) -> Result<Change, i32> {
    let index = target_index(data, role, source, guid, grid, socket)?;
    let card = &role.items[index];
    let level = item_attr(card, 501);
    let tier = item_attr(card, 502);
    let config = card_row(data, card.entry, tier).ok_or(ERROR_PARAMETER)?;
    let Some(item) = data.row("ItemConfig", i64::from(card.entry)) else {
        return Err(ERROR_PARAMETER);
    };
    let current = upgrade_row(
        data,
        level,
        ro3_data::int(item, "_iCardPart"),
        ro3_data::int(item, "_iQuality"),
    )
    .ok_or(ERROR_PARAMETER)?;
    let cap = ro3_data::int(config, "_iLevel");
    if cap > 0 && level >= cap {
        return Err(ERROR_CARD_RANK_FIRST);
    }
    if upgrade_row(
        data,
        level + 1,
        ro3_data::int(item, "_iCardPart"),
        ro3_data::int(item, "_iQuality"),
    )
    .is_none()
    {
        return Err(ERROR_CARD_MAX_LEVEL);
    }
    change(
        data,
        role,
        (source, guid, grid, socket),
        501,
        level + 1,
        current.get("_iCost").unwrap_or(&serde_json::Value::Null),
        (false, false),
    )
}

pub(crate) fn star_up(
    data: &GameData,
    role: &RoleInWorld,
    source: i32,
    guid: i64,
    grid: i32,
    socket: i32,
) -> Result<Change, i32> {
    let index = target_index(data, role, source, guid, grid, socket)?;
    let card = &role.items[index];
    let tier = item_attr(card, 502);
    let config = card_row(data, card.entry, tier).ok_or(ERROR_PARAMETER)?;
    if card_row(data, card.entry, tier + 1).is_none() {
        return Err(ERROR_CARD_MAX_STAR);
    }
    change(
        data,
        role,
        (source, guid, grid, socket),
        502,
        tier + 1,
        config.get("_kCost").unwrap_or(&serde_json::Value::Null),
        (true, true),
    )
}

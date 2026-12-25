//! Equipment card sockets: validation, staged item moves, active attributes and power.
//!
//! Mirrors `CardService` sockets and `EquipmentStunts.ActiveCards`. A socketed card keeps its
//! item row and uses `grid = -(equipGrid * 10 + socket)`; no second copy of its state exists.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::{item_base_info, FunctionContext, ItemRow, RoleInWorld};
use ro3_data::GameData;
use ro3_proto::romsg::{DbStoragePack, DbStoragePackCardInfo};

pub(super) mod plans;
pub(super) mod progress;

pub(super) const ERROR_PARAMETER: i32 = 82;
pub(super) const ERROR_ITEM_MISSING: i32 = 150;
pub(super) const ERROR_EQUIP_SLOT: i32 = 654;
pub(super) const ERROR_SLOT_INDEX: i32 = 1806;
pub(super) const ERROR_SLOT_EMPTY: i32 = 1810;
pub(super) const ERROR_SLOT_SEALED: i32 = 1811;
pub(super) const ERROR_CARD_SAME_NAME: i32 = 1816;
pub(super) const ERROR_CARD_SAME_ELEMENT: i32 = 1818;

pub(super) fn is_card(data: &GameData, entry: i32) -> bool {
    data.row("ItemConfig", i64::from(entry)).is_some_and(|row| {
        ro3_data::int(row, "_iType") == 4 && ro3_data::int(row, "_iSubType") == 400
    })
}

pub(super) fn socket_grid(grid: i32, socket: i32) -> i32 {
    -(grid * 10 + socket)
}

pub(super) fn socket_address(grid: i32) -> (i32, i32) {
    (-grid / 10, -grid % 10)
}

fn valid_grid(data: &GameData, grid: i32) -> bool {
    data.row("EquipGridConfig", i64::from(grid))
        .is_some_and(|row| matches!(ro3_data::int(row, "_iGridCategory"), 1 | 3))
}

pub(super) fn address_error(data: &GameData, grid: i32, socket: i32) -> i32 {
    if !(1..=4).contains(&socket) {
        ERROR_SLOT_INDEX
    } else if !valid_grid(data, grid) {
        ERROR_EQUIP_SLOT
    } else {
        0
    }
}

fn card_part(data: &GameData, entry: i32) -> i32 {
    data.row("ItemConfig", i64::from(entry))
        .map_or(0, |row| ro3_data::int(row, "_iCardPart") as i32)
}

fn grids_for_part(part: i32, grid: i32) -> bool {
    match part {
        1 => grid == 1,
        2 => grid == 2,
        3 => grid == 3,
        4 => grid == 4,
        5 => grid == 5,
        6 => matches!(grid, 6 | 7),
        7 => grid == 8,
        8 => grid == 9,
        9 => grid == 10,
        _ => false,
    }
}

pub(super) fn fits_grid(data: &GameData, role: &RoleInWorld, entry: i32, grid: i32) -> bool {
    let part = card_part(data, entry);
    grids_for_part(part, grid)
        || (part == 1
            && grid == 2
            && crate::dual_wields(data, role.row.career)
            && role.items.iter().any(|item| {
                item.pack == 2 && item.grid == 2 && crate::item_part(data, item.entry) == 2
            }))
}

pub(super) fn socket_error(
    data: &GameData,
    role: &RoleInWorld,
    grid: i32,
    socket: i32,
    server_start_secs: u64,
) -> i32 {
    let error = address_error(data, grid, socket);
    if error != 0 {
        return error;
    }
    let Some(row) = data.row("EquipGridConfig", i64::from(grid)) else {
        return ERROR_EQUIP_SLOT;
    };
    let condition = row
        .get(format!("_kSocketOpen{socket}"))
        .and_then(ro3_data::number)
        .unwrap_or(0.0) as i64;
    if condition <= 0 {
        return ERROR_SLOT_SEALED;
    }
    if matches!(grid, 1 | 2)
        && !role
            .items
            .iter()
            .any(|item| item.pack == 2 && item.grid == grid)
    {
        return ERROR_EQUIP_SLOT;
    }
    let context = FunctionContext {
        data,
        role: &role.row,
        items: &role.items,
        currency: &role.currency,
        task_book: role.task_book.as_ref().map(|(book, _)| book),
        server_start_secs,
        now_secs: crate::now_secs(),
    };
    if crate::function_condition(&context, condition, 0) {
        0
    } else {
        ERROR_SLOT_SEALED
    }
}

pub(super) fn insert_rule_error(
    data: &GameData,
    items: &[ItemRow],
    entry: i32,
    excluded: &[(i32, i32)],
    additional: &[i32],
) -> i32 {
    let Some(row) = data.row("ItemConfig", i64::from(entry)) else {
        return 0;
    };
    let others = items
        .iter()
        .filter(|item| item.grid < 0)
        .filter_map(|item| {
            let (grid, socket) = socket_address(item.grid);
            (!excluded.contains(&(grid, socket))).then_some(item.entry)
        })
        .chain(additional.iter().copied())
        .collect::<Vec<_>>();
    if ro3_data::int(row, "_iIfSameCard") != 0 && others.contains(&entry) {
        return ERROR_CARD_SAME_NAME;
    }
    let is_element = |other: i32| {
        data.row("ItemConfig", i64::from(other))
            .is_some_and(|row| ro3_data::int(row, "_iIsEleCard") != 0)
    };
    if ro3_data::int(row, "_iIsEleCard") != 0 && others.iter().copied().any(is_element) {
        return ERROR_CARD_SAME_ELEMENT;
    }
    let group = ro3_data::int(row, "_iCardGroup");
    if group != 0
        && others.iter().copied().any(|other| {
            data.row("ItemConfig", i64::from(other))
                .is_some_and(|row| ro3_data::int(row, "_iCardGroup") == group)
        })
    {
        return ERROR_CARD_SAME_NAME;
    }
    0
}

fn same_state(a: &ItemRow, b: &ItemRow) -> bool {
    a.pack == b.pack
        && a.entry == b.entry
        && a.expire_tm == b.expire_tm
        && a.is_locked == b.is_locked
        && a.bind_type == b.bind_type
        && a.bind_expire == b.bind_expire
        && a.attrs == b.attrs
        && a.enchantments == b.enchantments
}

pub(super) fn to_bag(data: &GameData, items: &mut Vec<ItemRow>, guid: i64) -> i64 {
    let Some(index) = items.iter().position(|item| item.guid == guid) else {
        return guid;
    };
    let card = items[index].clone();
    let limit = data
        .row("ItemConfig", i64::from(card.entry))
        .map_or(1, |row| ro3_data::int(row, "_iStackLimit").max(1) as i32);
    if let Some(stack) = items
        .iter_mut()
        .find(|item| item.grid == 0 && item.stack < limit && same_state(item, &card))
    {
        stack.stack += 1;
        let back = stack.guid;
        items.remove(index);
        return back;
    }
    let sort = crate::next_bag_sort(items, card.pack);
    items[index].grid = 0;
    items[index].sort = sort;
    card.guid
}

/// Validates and stages one complete insert without mutating live state.
pub(super) fn plan_insert(
    data: &GameData,
    role: &RoleInWorld,
    guid: i64,
    grid: i32,
    socket: i32,
    server_start_secs: u64,
) -> Result<Vec<ItemRow>, i32> {
    let Some(card) = role
        .items
        .iter()
        .find(|item| item.guid == guid && item.grid == 0)
    else {
        return Err(ERROR_ITEM_MISSING);
    };
    if !is_card(data, card.entry) {
        return Err(ERROR_PARAMETER);
    }
    let error = address_error(data, grid, socket);
    if error != 0 {
        return Err(error);
    }
    if !fits_grid(data, role, card.entry, grid) {
        return Err(ERROR_EQUIP_SLOT);
    }
    let error = socket_error(data, role, grid, socket, server_start_secs);
    if error != 0 {
        return Err(error);
    }
    let error = insert_rule_error(data, &role.items, card.entry, &[(grid, socket)], &[]);
    if error != 0 {
        return Err(error);
    }
    let mut items = role.items.clone();
    let next_guid = items.iter().map(|item| item.guid).max().unwrap_or(0) + 1;
    let address = socket_grid(grid, socket);
    if items.iter().any(|item| item.grid == address) {
        let old = items
            .iter()
            .find(|item| item.grid == address)
            .expect("socket occupant")
            .guid;
        to_bag(data, &mut items, old);
    }
    let index = items
        .iter()
        .position(|item| item.guid == guid)
        .expect("validated card");
    let mut inserted_guid = guid;
    if items[index].stack > 1 {
        items[index].stack -= 1;
        let mut one = items[index].clone();
        one.guid = next_guid;
        one.stack = 1;
        one.sort = 0;
        inserted_guid = one.guid;
        items.push(one);
    }
    let index = items
        .iter()
        .position(|item| item.guid == inserted_guid)
        .expect("staged card");
    items[index].grid = address;
    Ok(items)
}

/// Validates and stages one removal without mutating live state.
pub(super) fn plan_remove(
    data: &GameData,
    role: &RoleInWorld,
    grid: i32,
    socket: i32,
) -> Result<(Vec<ItemRow>, i64), i32> {
    let error = address_error(data, grid, socket);
    if error != 0 {
        return Err(error);
    }
    let address = socket_grid(grid, socket);
    let Some(card) = role.items.iter().find(|item| item.grid == address) else {
        return Err(ERROR_SLOT_EMPTY);
    };
    let mut items = role.items.clone();
    let back = to_bag(data, &mut items, card.guid);
    Ok((items, back))
}

/// Validates and stages an atomic move/swap between two socketed-card addresses.
/// `CardService.TransferAsync`; the client omits CheckCardInsert here, so each moved card is
/// checked against the cards it stays beside rather than the set it temporarily leaves.
pub(super) fn plan_transfer(
    data: &GameData,
    role: &RoleInWorld,
    src: (i32, i32),
    dst: (i32, i32),
    server_start_secs: u64,
) -> Result<Vec<ItemRow>, i32> {
    let (src_grid, src_socket) = src;
    let (dst_grid, dst_socket) = dst;
    // Validate before encoding: an out-of-range slot can otherwise alias another socket
    // (grid 1/slot 11 encodes grid 2/slot 1) or even a bag item (grid 1/slot -10 encodes 0).
    let error = address_error(data, src_grid, src_socket);
    if error != 0 {
        return Err(error);
    }
    let source = role
        .items
        .iter()
        .find(|item| item.grid == socket_grid(src_grid, src_socket))
        .ok_or(ERROR_SLOT_EMPTY)?;
    if !fits_grid(data, role, source.entry, dst_grid) {
        return Err(ERROR_EQUIP_SLOT);
    }
    let error = socket_error(data, role, dst_grid, dst_socket, server_start_secs);
    if error != 0 {
        return Err(error);
    }
    let destination = role
        .items
        .iter()
        .find(|item| item.grid == socket_grid(dst_grid, dst_socket));
    if destination.is_some_and(|item| !fits_grid(data, role, item.entry, src_grid)) {
        return Err(ERROR_EQUIP_SLOT);
    }
    let excluded = [src, dst];
    let reciprocal = destination.map_or(&[][..], |item| std::slice::from_ref(&item.entry));
    let error = insert_rule_error(data, &role.items, source.entry, &excluded, reciprocal);
    if error != 0 {
        return Err(error);
    }
    if let Some(destination) = destination {
        let mut beside = role.items.clone();
        beside.retain(|item| item.grid != source.grid);
        let error = insert_rule_error(
            data,
            &beside,
            destination.entry,
            &[dst],
            std::slice::from_ref(&source.entry),
        );
        if error != 0 {
            return Err(error);
        }
    }
    let mut items = role.items.clone();
    let source_index = items
        .iter()
        .position(|item| item.guid == source.guid)
        .expect("validated source card");
    items[source_index].grid = socket_grid(dst_grid, dst_socket);
    if let Some(destination) = destination {
        let destination_index = items
            .iter()
            .position(|item| item.guid == destination.guid)
            .expect("validated destination card");
        items[destination_index].grid = socket_grid(src_grid, src_socket);
    }
    Ok(items)
}

fn card_row(data: &GameData, entry: i32, tier: i64) -> Option<&serde_json::Value> {
    data.table("CardConfig")
        .iter()
        .filter(|(_, row)| {
            ro3_data::int(row, "_iCardID") == i64::from(entry)
                && ro3_data::int(row, "_iTier") == tier
        })
        .min_by_key(|(key, _)| *key)
        .map(|(_, row)| row)
}

fn upgrade_row(data: &GameData, level: i64, part: i64, quality: i64) -> Option<&serde_json::Value> {
    data.table("CardUpgradeConfig")
        .iter()
        .filter(|(_, row)| {
            ro3_data::int(row, "_iLevel") == level
                && ro3_data::int(row, "_iParts") == part
                && ro3_data::int(row, "_iQuality") == quality
        })
        .min_by_key(|(key, _)| *key)
        .map(|(_, row)| row)
}

fn item_attr(item: &ItemRow, id: i32) -> i64 {
    item.attrs.get(&id).copied().unwrap_or(0)
}

fn weapon_socket_active(
    data: &GameData,
    career: i32,
    grid: i32,
    socket: i32,
    main: i32,
    vice: i32,
) -> bool {
    let part = |entry| crate::item_part(data, entry);
    let Some(forms) = data.row("JobConfig", i64::from(career)).map(|row| {
        ro3_data::numbers(row, "_kWeaponForm")
            .into_iter()
            .map(|form| form as i32)
            .collect::<Vec<_>>()
    }) else {
        return if grid == 1 { main != 0 } else { vice != 0 };
    };
    if forms.len() != 1 && !forms.contains(&1) {
        if grid != 1 {
            return false;
        }
        if main != 0 {
            if part(main) == 1 {
                return true;
            }
            if part(main) == 2 {
                return if vice != 0 && part(vice) == 2 {
                    true
                } else {
                    socket <= 2
                };
            }
        }
        return vice != 0 && (part(vice) == 1 || (part(vice) == 2 && socket > 2));
    }
    let worn = if grid == 1 { main } else { vice };
    if worn == 0 {
        return false;
    }
    if forms.len() != 1 && !forms.contains(&3) {
        return if grid == 1 {
            (part(worn) == 2 && socket < 4) || part(worn) == 1
        } else {
            part(worn) == 3 && socket == 1
        };
    }
    if forms.as_slice() == [1] {
        return grid == 1 && part(worn) == 2 && socket < 4;
    }
    if forms.as_slice() == [2] {
        return grid == 1;
    }
    true
}

/// The socketed copies whose gear is active, shared by attributes and skill grants.
/// Fashion cards remain active without worn gear; weapon sockets follow the career form.
fn active_cards<'a>(
    data: &'a GameData,
    career: i32,
    items: &'a [ItemRow],
) -> impl Iterator<Item = &'a ItemRow> {
    let mut main = 0;
    let mut vice = 0;
    let mut worn = HashSet::new();
    for item in items.iter().filter(|item| item.pack == 2 && item.grid > 0) {
        match item.grid {
            1 => main = item.entry,
            2 => vice = item.entry,
            grid => {
                worn.insert(grid);
            }
        }
    }
    items
        .iter()
        .filter(|item| item.grid < 0)
        .filter(move |card| {
            let (grid, socket) = socket_address(card.grid);
            let fashion = data
                .row("EquipGridConfig", i64::from(grid))
                .is_some_and(|row| ro3_data::int(row, "_iGridCategory") == 3);
            fashion
                || if grid > 2 {
                    worn.contains(&grid)
                } else {
                    weapon_socket_active(data, career, grid, socket, main, vice)
                }
        })
}

fn card_effect_ids(data: &GameData, card: &ItemRow) -> Vec<i64> {
    let Some(row) = card_row(data, card.entry, item_attr(card, 502)) else {
        return Vec::new();
    };
    let mut ids = ro3_data::numbers(row, "_kSkillAttribute")
        .into_iter()
        .filter_map(|id| (id > 0.0 && id.fract() == 0.0).then_some(id as i64))
        .collect::<Vec<_>>();
    if item_attr(card, 530) == 1 {
        ids.extend(
            ro3_data::numbers(row, "_kFlashAttribute")
                .into_iter()
                .filter_map(|id| (id > 0.0 && id.fract() == 0.0).then_some(id as i64)),
        );
    }
    ids
}

/// Active cards' `SpecialEffectConfig` Skill(3) grants, keeping the highest row level
/// configured for each skill group. These grants are derived, never learned allocations.
pub(super) fn skill_grants(data: &GameData, career: i32, items: &[ItemRow]) -> HashMap<i32, i32> {
    let mut granted = HashMap::new();
    for card in active_cards(data, career, items) {
        for effect_id in card_effect_ids(data, card) {
            let Some(effect) = data.row("SpecialEffectConfig", effect_id) else {
                continue;
            };
            let Some(operations) = effect
                .get("_kSpecialEffect")
                .and_then(|value| value.as_array())
            else {
                continue;
            };
            for operation in operations {
                let Some(operation) = operation.as_array().filter(|op| op.len() == 2) else {
                    continue;
                };
                if ro3_data::int_value(&operation[0]) != Some(3) {
                    continue;
                }
                let row_id = operation[1].as_i64().or_else(|| {
                    operation[1]
                        .as_str()
                        .and_then(|text| text.trim().parse::<i64>().ok())
                });
                let Some(row_id) = row_id else {
                    continue;
                };
                let Some(skill) = data.row("SkillConfig", row_id) else {
                    continue;
                };
                let group = ro3_data::int(skill, "_iSkillID") as i32;
                let level = ro3_data::int(skill, "_iLevel") as i32;
                if group > 0 && level > 0 {
                    let slot = granted.entry(group).or_insert(0);
                    *slot = (*slot).max(level);
                }
            }
        }
    }
    granted
}

/// Active socketed-card raw attributes (`EquipmentStunts.ActiveCards` plus the stat sheet's
/// CardConfig/CardUpgradeConfig loop). Ids 1..6 are split into base stats by the caller.
pub(super) fn attributes(data: &GameData, career: i32, items: &[ItemRow]) -> Vec<(i64, f64)> {
    let mut attributes = Vec::new();
    for card in active_cards(data, career, items) {
        let Some(row) = card_row(data, card.entry, item_attr(card, 502)) else {
            continue;
        };
        attributes.extend(ro3_data::pairs(row, "_kBasicAttribute"));
        if let Some(item_row) = data.row("ItemConfig", i64::from(card.entry)) {
            let part = ro3_data::int(item_row, "_iCardPart");
            let quality = ro3_data::int(item_row, "_iQuality");
            if let Some(upgrade) = upgrade_row(data, item_attr(card, 501), part, quality) {
                attributes.extend(ro3_data::pairs(upgrade, "_iAttr"));
            }
        }
    }
    attributes
}

/// Every socketed card contributes fill-in power, even while its gear is absent.
pub(super) fn power(data: &GameData, items: &[ItemRow]) -> i64 {
    let mut total = 0_i64;
    for card in items.iter().filter(|item| item.grid < 0) {
        let star = item_attr(card, 502);
        if let Some(row) = card_row(data, card.entry, star) {
            let field = if item_attr(card, 530) == 1 {
                "_iFlashPower"
            } else {
                "_iPower"
            };
            total = total.saturating_add(ro3_data::int(row, field));
        }
        if let Some(item_row) = data.row("ItemConfig", i64::from(card.entry)) {
            if let Some(upgrade) = upgrade_row(
                data,
                item_attr(card, 501),
                ro3_data::int(item_row, "_iCardPart"),
                ro3_data::int(item_row, "_iQuality"),
            ) {
                total = total.saturating_add(ro3_data::int(upgrade, "_iPower"));
            }
        }
    }
    total
}

/// 5009's full storage pack, including an explicit empty map after the last removal.
pub(super) fn storage_pack(data: &GameData, items: &[ItemRow]) -> DbStoragePack {
    let mut card_info: BTreeMap<i32, DbStoragePackCardInfo> = BTreeMap::new();
    for card in items.iter().filter(|item| item.grid < 0) {
        let (grid, socket) = socket_address(card.grid);
        card_info
            .entry(grid)
            .or_default()
            .card_slot_info
            .insert(socket, item_base_info(data, card));
    }
    DbStoragePack {
        card_info: card_info.into_iter().collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(guid: i64, entry: i32, grid: i32) -> ItemRow {
        ItemRow {
            guid,
            entry,
            stack: 1,
            pack: if grid == 0 { 1 } else { 2 },
            sort: guid,
            expire_tm: 0,
            is_locked: false,
            bind_type: 0,
            bind_expire: 0,
            grid,
            attrs: Default::default(),
            enchantments: Default::default(),
        }
    }

    #[test]
    fn skill_grants_follow_active_sockets_effects_and_highest_skill_level() {
        let root = crate::tests::checkpoint_fixture_root();
        let _cleanup = crate::tests::TestRoot(root.clone());
        std::fs::create_dir_all(root.join("config")).unwrap();
        for (table, value) in [
            (
                "ItemConfig",
                serde_json::json!({
                    "620": {"_iID": 620, "_iType": 5, "_iEquipPart": 4},
                    "700": {"_iID": 700, "_iType": 4, "_iSubType": 400, "_iCardPart": 3},
                    "701": {"_iID": 701, "_iType": 4, "_iSubType": 400, "_iCardPart": 8},
                    "702": {"_iID": 702, "_iType": 4, "_iSubType": 400, "_iCardPart": 3}
                }),
            ),
            (
                "EquipGridConfig",
                serde_json::json!({
                    "3": {"_iID": 3, "_iGridCategory": 1},
                    "8": {"_iID": 8, "_iGridCategory": 3}
                }),
            ),
            (
                "CardConfig",
                serde_json::json!({
                    "1": {"_iID": 1, "_iCardID": 700, "_iTier": 0,
                        "_kSkillAttribute": [10], "_kFlashAttribute": [11]},
                    "2": {"_iID": 2, "_iCardID": 701, "_iTier": 0,
                        "_kSkillAttribute": [12]},
                    "3": {"_iID": 3, "_iCardID": 702, "_iTier": 0,
                        "_kSkillAttribute": [13]},
                    "4": {"_iID": 4, "_iCardID": 700, "_iTier": 1,
                        "_kSkillAttribute": [14]}
                }),
            ),
            (
                "SpecialEffectConfig",
                serde_json::json!({
                    "10": {"_iID": 10, "_kSpecialEffect": [
                        [3, 1001], [3, "1002"], [1, 5], [3, 9999], [3, 1003, 7], [3, 1007]]},
                    "11": {"_iID": 11, "_kSpecialEffect": [[3, 1003]]},
                    "12": {"_iID": 12, "_kSpecialEffect": [[3, 1004]]},
                    "13": {"_iID": 13, "_kSpecialEffect": [[3, 1005]]},
                    "14": {"_iID": 14, "_kSpecialEffect": [[3, 1006]]}
                }),
            ),
            (
                "SkillConfig",
                serde_json::json!({
                    "1001": {"_iID": 1001, "_iSkillID": 20044, "_iLevel": 1},
                    "1002": {"_iID": 1002, "_iSkillID": 20044, "_iLevel": 2},
                    "1003": {"_iID": 1003, "_iSkillID": 20045, "_iLevel": 1},
                    "1004": {"_iID": 1004, "_iSkillID": 20046, "_iLevel": 1},
                    "1005": {"_iID": 1005, "_iSkillID": 20047, "_iLevel": 0},
                    "1006": {"_iID": 1006, "_iSkillID": 20048, "_iLevel": 3},
                    "1007": {"_iID": 1007, "_iSkillID": 0, "_iLevel": 1}
                }),
            ),
        ] {
            std::fs::write(
                root.join(format!("config/{table}.json")),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        let data = GameData::load(&root);
        let mut card = item(1, 700, -31);
        card.attrs.insert(502, 0);
        card.attrs.insert(530, 1);
        let mut fashion = item(2, 701, -81);
        fashion.attrs.insert(502, 0);
        let mut other = item(3, 702, -32);
        other.attrs.insert(502, 0);
        let mut items = vec![item(4, 620, 3), card, fashion, other, item(5, 700, 0)];

        assert_eq!(
            skill_grants(&data, 1000, &items),
            HashMap::from([(20_044, 2), (20_045, 1), (20_046, 1)])
        );
        items.retain(|item| item.guid != 4);
        assert_eq!(
            skill_grants(&data, 1000, &items),
            HashMap::from([(20_046, 1)])
        );
        items.push(item(4, 620, 3));
        items
            .iter_mut()
            .find(|item| item.guid == 1)
            .unwrap()
            .attrs
            .insert(502, 1);
        assert_eq!(
            skill_grants(&data, 1000, &items),
            HashMap::from([(20_046, 1), (20_048, 3)])
        );
        items.retain(|item| item.guid != 2);
        assert_eq!(
            skill_grants(&data, 1000, &items),
            HashMap::from([(20_048, 3)])
        );
    }
}

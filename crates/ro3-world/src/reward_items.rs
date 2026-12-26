//! Shared award materialization for item, currency and exact-instance grants.

use std::collections::BTreeMap;

use rand::Rng;
use ro3_data::{int, GameData};

use crate::ItemRow;

#[derive(Debug, Clone)]
pub enum RewardGrant {
    Stackable(ro3_db::StackableGrant),
    Instance(ItemRow),
    Currency(i32, i64),
    List(Vec<RewardGrant>),
}

pub fn item_pack(data: &GameData, row: &serde_json::Value) -> i32 {
    let kind = int(row, "_iType");
    for pack in 1..=5 {
        if let Some(content) = data
            .row("BackpackConfig", pack)
            .and_then(|row| row.get("_iTabContent"))
            .and_then(serde_json::Value::as_array)
        {
            if content
                .iter()
                .any(|value| ro3_data::int_value(value) == Some(kind))
            {
                return pack as i32;
            }
        }
    }
    1
}

fn pack_capacity(data: &GameData, pack: i32) -> i32 {
    data.row("BackpackConfig", i64::from(pack))
        .map(|row| int(row, "_iTabCapacity").clamp(1, i64::from(i32::MAX)) as i32)
        .filter(|capacity| *capacity > 0)
        .unwrap_or(500)
}

pub fn stackable_grant(data: &GameData, entry: i32, count: i64) -> Option<ro3_db::StackableGrant> {
    let row = data.row("ItemConfig", i64::from(entry))?;
    let kind = int(row, "_iType");
    if kind == 5
        || entry == 3
        || data.row("TotemConfig", i64::from(entry)).is_some()
        || data.row("EmblemConfig", i64::from(entry)).is_some()
    {
        return None;
    }
    Some(ro3_db::StackableGrant {
        entry,
        count,
        pack: item_pack(data, row),
        capacity: pack_capacity(data, item_pack(data, row)),
        stack_limit: if kind == 1 {
            1
        } else {
            int(row, "_iStackLimit").clamp(1, i64::from(i32::MAX)) as i32
        },
    })
}

pub fn reward_instance(
    data: &GameData,
    entry: i32,
    count: i64,
    now: u64,
) -> Result<Vec<ItemRow>, &'static str> {
    if count <= 0 {
        return Err("invalid reward count");
    }
    if entry == 3 {
        return Ok(Vec::new());
    }
    let row = data
        .row("ItemConfig", i64::from(entry))
        .ok_or("unknown reward item")?;
    let limit = if int(row, "_iType") == 5 {
        1
    } else {
        int(row, "_iStackLimit").clamp(1, i64::from(i32::MAX)) as i32
    };
    let mut left = count;
    let mut items = Vec::new();
    while left > 0 {
        let stack = left.min(i64::from(limit)) as i32;
        left -= i64::from(stack);
        let mut item = ItemRow {
            guid: 0,
            entry,
            stack,
            pack: item_pack(data, row),
            sort: 0,
            expire_tm: acquire_expiry(data, entry, now),
            is_locked: false,
            bind_type: 0,
            bind_expire: 0,
            grid: 0,
            attrs: BTreeMap::new(),
            enchantments: Default::default(),
        };
        if let Some(attrs) = instance_attributes(data, entry) {
            item.attrs = attrs;
        } else if int(row, "_iType") == 5 {
            return Err("equipment reward has no EquipConfig");
        }
        items.push(item);
    }
    Ok(items)
}

pub fn reward_grants(
    data: &GameData,
    grants: &[(i32, i64)],
) -> Result<Vec<RewardGrant>, &'static str> {
    grants
        .iter()
        .map(|&(entry, count)| -> Result<RewardGrant, &'static str> {
            let row = data
                .row("ItemConfig", i64::from(entry))
                .ok_or("unknown reward item")?;
            if int(row, "_iType") == 1 {
                if count <= 0 {
                    return Err("invalid currency reward count");
                }
                Ok(RewardGrant::Currency(entry, count))
            } else if let Some(grant) = stackable_grant(data, entry, count) {
                Ok(RewardGrant::Stackable(grant))
            } else {
                if count <= 0 {
                    return Err("invalid instance reward count");
                }
                let mut items = reward_instance(data, entry, count, crate::now_secs())?.into_iter();
                let first = items.next().ok_or("empty instance reward")?;
                let mut grants = vec![RewardGrant::Instance(first)];
                grants.extend(items.map(RewardGrant::Instance));
                Ok(RewardGrant::List(grants))
            }
        })
        .flat_map(|grant| match grant {
            Ok(RewardGrant::List(grants)) => grants.into_iter().map(Ok).collect::<Vec<_>>(),
            other => vec![other],
        })
        .collect()
}

pub fn reward_items(
    data: &GameData,
    grants: &[(i32, i64)],
) -> Result<ro3_db::RewardItems, &'static str> {
    let mut rewards = ro3_db::RewardItems::default();
    for grant in reward_grants(data, grants)? {
        match grant {
            RewardGrant::Currency(entry, count) => {
                rewards.currency.push((entry, count));
            }
            RewardGrant::Stackable(grant) => rewards.stackable.push(grant),
            RewardGrant::Instance(item) => {
                let capacity = pack_capacity(
                    data,
                    item_pack(
                        data,
                        data.row("ItemConfig", i64::from(item.entry))
                            .ok_or("unknown reward item")?,
                    ),
                );
                rewards
                    .instances
                    .push(ro3_db::InstanceGrant { item, capacity });
            }
            RewardGrant::List(grants) => {
                for grant in grants {
                    match grant {
                        RewardGrant::Currency(entry, count) => {
                            rewards.currency.push((entry, count))
                        }
                        RewardGrant::Stackable(grant) => rewards.stackable.push(grant),
                        RewardGrant::Instance(item) => {
                            let capacity = pack_capacity(data, item.pack);
                            rewards
                                .instances
                                .push(ro3_db::InstanceGrant { item, capacity });
                        }
                        RewardGrant::List(_) => return Err("nested reward list"),
                    }
                }
            }
        }
    }
    Ok(rewards)
}

fn instance_attributes(data: &GameData, entry: i32) -> Option<BTreeMap<i32, i64>> {
    if data.row("TotemConfig", i64::from(entry)).is_some() {
        return crate::character_growth::totem_attributes(
            data,
            entry,
            int(data.row("TotemConfig", i64::from(entry))?, "_iIfAppraise") == 0,
        );
    }
    if let Some(config) = data.row("EmblemConfig", i64::from(entry)) {
        let mut attrs = BTreeMap::from([(1001, 0), (1002, 0), (1003, 0)]);
        for (index, attribute) in config
            .get("_kPrimaryAttribute")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .take(10)
            .enumerate()
        {
            let values = attribute.as_array()?;
            if values.len() < 3 {
                continue;
            }
            let min = values[1].as_i64().unwrap_or(0);
            let max = values[2].as_i64().unwrap_or(min);
            attrs.insert(1031 + index as i32, values[0].as_i64().unwrap_or(0));
            attrs.insert(
                1041 + index as i32,
                if max <= min {
                    min
                } else {
                    rand::thread_rng().gen_range(min..=max)
                },
            );
        }
        let mut item = ItemRow {
            guid: 0,
            entry,
            stack: 1,
            pack: item_pack(data, data.row("ItemConfig", i64::from(entry))?),
            sort: 0,
            expire_tm: 0,
            is_locked: false,
            bind_type: 0,
            bind_expire: 0,
            grid: 0,
            attrs,
            enchantments: Default::default(),
        };
        crate::character_growth::ensure_emblem_attributes(data, &mut item);
        return Some(item.attrs);
    }
    if int(data.row("ItemConfig", i64::from(entry))?, "_iType") == 5 {
        return crate::roll_equipment_attributes(data, entry, |max| {
            if max == 0 {
                0
            } else {
                rand::thread_rng().gen_range(0..max)
            }
        });
    }
    None
}

fn acquire_expiry(data: &GameData, entry: i32, now: u64) -> i64 {
    data.row("ItemConfig", i64::from(entry))
        .and_then(|row| row.get("_kTimeBoundPara"))
        .and_then(serde_json::Value::as_array)
        .and_then(|values| values.first())
        .and_then(serde_json::Value::as_i64)
        .filter(|_| {
            data.row("ItemConfig", i64::from(entry))
                .is_some_and(|row| int(row, "_iTimeBoundEnum") == 1)
        })
        .map(|minutes| now as i64 + minutes.saturating_mul(60))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (std::path::PathBuf, GameData) {
        let root = std::env::temp_dir().join(format!(
            "ro3-reward-items-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let config = root.join("config");
        std::fs::create_dir_all(&config).unwrap();
        for (name, value) in [
            (
                "ItemConfig.json",
                serde_json::json!({
                    "3": {"_iID": 3, "_iType": 1},
                    "9001": {"_iID": 9001, "_iType": 2, "_iStackLimit": 10},
                    "9100": {"_iID": 9100, "_iType": 5, "_iEquipId": 1, "_iQuality": 1},
                    "9200": {"_iID": 9200, "_iType": 7, "_iStackLimit": 1}
                }),
            ),
            (
                "BackpackConfig.json",
                serde_json::json!({
                    "1": {"_iID": 1, "_iTabContent": [2], "_iTabCapacity": 2},
                    "2": {"_iID": 2, "_iTabContent": [5], "_iTabCapacity": 1},
                    "4": {"_iID": 4, "_iTabContent": [7], "_iTabCapacity": 1}
                }),
            ),
            (
                "EquipConfig.json",
                serde_json::json!({"1": {"_iID": 1, "_iIfAppraise": 0, "_kBasicAttribute": [[101, 10, 20]]}}),
            ),
            (
                "TotemConfig.json",
                serde_json::json!({"9200": {"_iID": 9200, "_iIfAppraise": 0, "_kBasicAttribute": [[101, 5, 5]], "_kBornSkill": [], "_kSkillGroup": [], "_kSkillNumInit": []}}),
            ),
        ] {
            std::fs::write(config.join(name), serde_json::to_vec(&value).unwrap()).unwrap();
        }
        let data = GameData::load(root.clone());
        (root, data)
    }

    #[test]
    fn materializes_currency_stacks_gear_and_totems_from_configuration() {
        let (root, data) = fixture();
        let rewards = reward_items(&data, &[(3, 25), (9001, 25), (9100, 2), (9200, 1)]).unwrap();
        assert_eq!(rewards.currency, vec![(3, 25)]);
        assert_eq!(rewards.stackable[0].pack, 1);
        assert_eq!(rewards.stackable[0].capacity, 2);
        assert_eq!(rewards.stackable[0].stack_limit, 10);
        assert_eq!(rewards.instances.len(), 3);
        let gear = rewards
            .instances
            .iter()
            .filter(|grant| grant.item.entry == 9100)
            .collect::<Vec<_>>();
        assert_eq!(gear.len(), 2);
        assert!(gear
            .iter()
            .all(|grant| grant.item.stack == 1 && grant.item.pack == 2));
        assert!(gear.iter().all(|grant| grant.item.attrs[&3] == 1));
        assert!(gear
            .iter()
            .all(|grant| (10..=20).contains(&grant.item.attrs[&60])));
        let totem = &rewards
            .instances
            .iter()
            .find(|grant| grant.item.entry == 9200)
            .unwrap()
            .item;
        assert_eq!(totem.pack, 4);
        assert_eq!(totem.attrs[&230], 5);
        assert_eq!(totem.attrs[&3], 1);
        assert!(reward_items(&data, &[(9999, 1)]).is_err());
        let _ = std::fs::remove_dir_all(root);
    }
}

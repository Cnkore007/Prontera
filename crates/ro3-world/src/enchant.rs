//! Equipment enchantment (`EnchantService`): validation, inclusive attribute rolls and
//! same-group/unique replacement. The caller owns function gates, payment and persistence.

use rand::Rng;
use ro3_data::GameData;
use ro3_db::{ItemEnchantment, ItemRow};

pub const ERROR_PARAMETER: i32 = 672;
pub const ERROR_MATERIALS: i32 = 673;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub equip_guid: i64,
    pub installed: i32,
    pub replacement: i32,
    pub enchantment: ItemEnchantment,
    pub cost: Vec<(i32, i64)>,
}

/// Exact numeric array shape; malformed or out-of-range values fail closed.
fn numbers(row: &serde_json::Value, field: &str) -> Option<Vec<i64>> {
    row.get(field)?
        .as_array()?
        .iter()
        .map(|value| value.as_i64())
        .collect()
}

fn star_level(data: &GameData, stars: i64) -> i64 {
    data.table("PublicParamConfig")
        .get("EnchantStarsLevel")
        .and_then(|value| value.as_array())
        .into_iter()
        .flatten()
        .find_map(|pair| {
            let pair = pair.as_array()?;
            if pair.len() == 2 && pair[0].as_i64() == Some(stars) {
                pair[1].as_i64()
            } else {
                None
            }
        })
        .unwrap_or(0)
}

/// The upstream validation chain, in its refusal order. No state is mutated.
pub fn plan(
    data: &GameData,
    items: &[ItemRow],
    equip_guid: i64,
    scroll_guid: i64,
    now: u64,
    rng: &mut impl Rng,
) -> Result<Plan, i32> {
    let equip = items
        .iter()
        .find(|item| item.guid == equip_guid)
        .ok_or(150)?;
    let scroll = items
        .iter()
        .find(|item| item.guid == scroll_guid && item.grid == 0)
        .ok_or(150)?;
    let gear = data.row("ItemConfig", i64::from(equip.entry)).ok_or(659)?;
    if ro3_data::int(gear, "_iType") != 5 {
        return Err(659);
    }
    if equip.grid < 0 || equip.stack != 1 {
        return Err(ERROR_PARAMETER);
    }
    if equip.attrs.get(&3) != Some(&1) {
        return Err(653);
    }
    let slots = ro3_data::int(gear, "_iEnchantSlot") as i32;
    if slots <= 0 || equip.enchantments.len() as i32 > slots {
        return Err(ERROR_PARAMETER);
    }
    if scroll.stack < 1 {
        return Err(ERROR_MATERIALS);
    }
    let scroll_row = data.row("ItemConfig", i64::from(scroll.entry));
    if !scroll_row.is_some_and(|row| {
        ro3_data::int(row, "_iType") == 9 && ro3_data::int(row, "_iSubType") == 931
    }) {
        return Err(ERROR_PARAMETER);
    }
    // The JSON loader does not retain source order; the lowest table key is the stable
    // equivalent of upstream's first matching row when an export contains duplicates.
    let enchant = data
        .table("Enchantment")
        .iter()
        .filter(|(_, row)| {
            numbers(row, "_iItem").is_some_and(|entries| entries.contains(&i64::from(scroll.entry)))
        })
        .min_by_key(|(key, _)| *key)
        .map(|(_, row)| row)
        .ok_or(ERROR_PARAMETER)?;
    if !numbers(enchant, "_kEquipType")
        .is_some_and(|parts| parts.contains(&ro3_data::int(gear, "_iEquipPart")))
    {
        return Err(ERROR_PARAMETER);
    }
    let stars = ro3_data::int(enchant, "_iStars");
    if star_level(data, stars) <= 0 || ro3_data::int(gear, "_iLevelNeed") > star_level(data, stars)
    {
        return Err(ERROR_PARAMETER);
    }
    let price = numbers(enchant, "_kEnchanCost").filter(|price| {
        price.len() == 2
            && price[0] > 0
            && price[0] <= i64::from(i32::MAX)
            && price[1] >= 0
            && data.row("ItemConfig", price[0]).is_some()
    });
    let Some(price) = price else {
        return Err(ERROR_PARAMETER);
    };
    let (enchantment, replacement) =
        roll_and_replace(data, enchant, &equip.enchantments, slots, now, rng)?;
    let installed = ro3_data::int(enchant, "_iID") as i32;
    Ok(Plan {
        equip_guid,
        installed,
        replacement,
        enchantment,
        cost: vec![(price[0] as i32, price[1])],
    })
}

fn roll_and_replace(
    data: &GameData,
    enchant: &serde_json::Value,
    existing: &std::collections::HashMap<i32, ItemEnchantment>,
    slots: i32,
    now: u64,
    rng: &mut impl Rng,
) -> Result<(ItemEnchantment, i32), i32> {
    let templates = numbers(enchant, "_iEnchantIDs").unwrap_or_default();
    let skills = numbers(enchant, "_iSkills").unwrap_or_default();
    let attr = if templates.is_empty() {
        if !skills.is_empty()
            && skills
                .iter()
                .all(|id| data.row("SpecialEffectConfig", *id).is_some())
        {
            Default::default()
        } else {
            return Err(ERROR_PARAMETER);
        }
    } else {
        let mut ranges = Vec::with_capacity(templates.len());
        for id in templates {
            let template = data.row("EnchantIDConfig", id).ok_or(ERROR_PARAMETER)?;
            let range = numbers(template, "_kAttrs").filter(|range| {
                range.len() == 3
                    && range[0] > 0
                    && range[0] <= i64::from(i32::MAX)
                    && range[1] >= i64::from(i32::MIN)
                    && range[2] <= i64::from(i32::MAX)
                    && range[1] <= range[2]
            });
            ranges.push(range.ok_or(ERROR_PARAMETER)?);
        }
        let index = rng.gen_range(0..ranges.len());
        let range = &ranges[index];
        [(range[0] as i32, rng.gen_range(range[1]..=range[2]) as i32)].into()
    };
    let group = ro3_data::int(enchant, "_iEquipGroup");
    let unique = ro3_data::int(enchant, "_iIfUnique") == 1;
    let mut keys: Vec<i32> = existing.keys().copied().collect();
    keys.sort_unstable();
    let mut conflicts = Vec::new();
    for &id in &keys {
        let old = data
            .row("Enchantment", i64::from(id))
            .ok_or(ERROR_PARAMETER)?;
        if ro3_data::int(old, "_iEquipGroup") == group
            || (unique && ro3_data::int(old, "_iIfUnique") == 1)
        {
            conflicts.push(id);
        }
    }
    if conflicts.len() > 1 {
        return Err(ERROR_PARAMETER);
    }
    let replacement = if let Some(id) = conflicts.first() {
        *id
    } else if (existing.len() as i32) < slots {
        0
    } else {
        keys[rng.gen_range(0..keys.len())]
    };
    let now = i64::try_from(now).unwrap_or(i64::MAX);
    let get_time = now.max(
        existing
            .values()
            .map(|value| value.get_time)
            .max()
            .unwrap_or(0)
            .saturating_add(1),
    );
    Ok((ItemEnchantment { attr, get_time }, replacement))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::rngs::StdRng;
    use rand::SeedableRng;
    use ro3_data::GameData;
    use serde_json::json;

    fn data() -> GameData {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "ro3-enchant-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(root.join("config")).unwrap();
        for (table, value) in [
            (
                "ItemConfig",
                json!({
                    "501": {"_iID": 501, "_iType": 5, "_iEquipPart": 3, "_iLevelNeed": 80, "_iEnchantSlot": 2},
                    "502": {"_iID": 502, "_iType": 9, "_iSubType": 931},
                    "503": {"_iID": 503, "_iType": 9, "_iSubType": 931},
                    "7": {"_iID": 7, "_iType": 1}
                }),
            ),
            (
                "PublicParamConfig",
                json!({"EnchantStarsLevel": [[1, 80], [2, 90]]}),
            ),
            (
                "Enchantment",
                json!({
                    "11": {"_iID": 11, "_iItem": [502], "_kEquipType": [3], "_iStars": 1,
                           "_kEnchanCost": [7, 5], "_iEnchantIDs": [101, 102], "_iEquipGroup": 1, "_iIfUnique": 0},
                    "12": {"_iID": 12, "_iItem": [503], "_kEquipType": [3], "_iStars": 2,
                           "_kEnchanCost": [7, 0], "_iSkills": [900], "_iEquipGroup": 2, "_iIfUnique": 1},
                    "13": {"_iID": 13, "_iEquipGroup": 3, "_iIfUnique": 0},
                    "14": {"_iID": 14, "_iEquipGroup": 4, "_iIfUnique": 0}
                }),
            ),
            (
                "EnchantIDConfig",
                json!({
                    "101": {"_iID": 101, "_kAttrs": [1, -2, 2]},
                    "102": {"_iID": 102, "_kAttrs": [14, 7, 7]}
                }),
            ),
            ("SpecialEffectConfig", json!({"900": {"_iID": 900}})),
        ] {
            std::fs::write(
                root.join(format!("config/{table}.json")),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        GameData::load(&root)
    }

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
            attrs: [(3, 1)].into(),
            enchantments: Default::default(),
        }
    }

    #[test]
    fn validation_order_rolls_and_replaces() {
        let data = data();
        let gear = item(1, 501, 0);
        let scroll = item(2, 502, 0);
        let mut rng = StdRng::seed_from_u64(1);
        let planned = plan(&data, &[gear.clone(), scroll.clone()], 1, 2, 100, &mut rng).unwrap();
        assert_eq!(planned.cost, vec![(7, 5)]);
        assert_eq!(planned.enchantment.get_time, 100);
        assert_eq!(planned.enchantment.attr.len(), 1);
        assert!(planned
            .enchantment
            .attr
            .values()
            .all(|value| (-2..=7).contains(value)));
        assert_eq!(planned.replacement, 0);
        let epoch = plan(&data, &[gear.clone(), scroll.clone()], 1, 2, 0, &mut rng).unwrap();
        assert_eq!(epoch.enchantment.get_time, 1);
        let mut bad = gear.clone();
        bad.entry = 7;
        assert_eq!(
            plan(&data, &[bad, scroll.clone()], 1, 2, 100, &mut rng).unwrap_err(),
            659
        );
        let mut bad = gear.clone();
        bad.attrs.clear();
        assert_eq!(
            plan(&data, &[bad, scroll.clone()], 1, 2, 100, &mut rng).unwrap_err(),
            653
        );
        let mut bad = scroll.clone();
        bad.entry = 7;
        assert_eq!(
            plan(&data, &[gear.clone(), bad], 1, 2, 100, &mut rng).unwrap_err(),
            672
        );
        let mut full = gear;
        full.enchantments = [
            (
                11,
                ItemEnchantment {
                    attr: Default::default(),
                    get_time: 200,
                },
            ),
            (
                13,
                ItemEnchantment {
                    attr: Default::default(),
                    get_time: 50,
                },
            ),
        ]
        .into();
        let plan = plan(&data, &[full.clone(), scroll], 1, 2, 100, &mut rng).unwrap();
        assert_eq!(plan.replacement, 11);
        assert_eq!(plan.enchantment.get_time, 201);
        assert_eq!(full.enchantments.len(), 2);
        let _ = std::fs::remove_dir_all(data.root());
    }

    #[test]
    fn replacement_is_monotonic_and_skill_only_rows_install_empty_attrs() {
        let data = data();
        let mut gear = item(1, 501, 0);
        gear.enchantments = [(
            12,
            ItemEnchantment {
                attr: Default::default(),
                get_time: 500,
            },
        )]
        .into();
        let scroll = item(2, 503, 0);
        let mut rng = StdRng::seed_from_u64(2);
        let plan = plan(&data, &[gear.clone(), scroll], 1, 2, 100, &mut rng).unwrap();
        assert_eq!(plan.replacement, 12);
        assert!(plan.enchantment.attr.is_empty());
        assert_eq!(plan.enchantment.get_time, 501);
        let _ = std::fs::remove_dir_all(data.root());
    }

    #[test]
    fn full_slots_evict_either_sorted_key_and_refusals_do_not_mutate() {
        let data = data();
        let path = data.root().join("config/Enchantment.json");
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        value["11"]["_iIfUnique"] = serde_json::json!(1);
        std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        let data = GameData::load(data.root());
        let mut gear = item(1, 501, 0);
        gear.enchantments = [
            (
                13,
                ItemEnchantment {
                    attr: Default::default(),
                    get_time: 50,
                },
            ),
            (
                14,
                ItemEnchantment {
                    attr: Default::default(),
                    get_time: 50,
                },
            ),
        ]
        .into();
        let scroll = item(2, 502, 0);
        let before = gear.clone();
        let mut counts = [0; 2];
        for seed in 0..100 {
            let mut rng = StdRng::seed_from_u64(seed);
            let planned =
                plan(&data, &[gear.clone(), scroll.clone()], 1, 2, 100, &mut rng).unwrap();
            assert!(matches!(planned.replacement, 13 | 14));
            assert_eq!(planned.enchantment.get_time, 100);
            counts[usize::from(planned.replacement == 14)] += 1;
        }
        assert!(counts.iter().all(|count| *count > 0));
        assert_eq!(gear, before);
        let mut too_many = gear.clone();
        too_many.enchantments.insert(15, ItemEnchantment::default());
        assert_eq!(
            plan(
                &data,
                &[too_many, scroll.clone()],
                1,
                2,
                100,
                &mut StdRng::seed_from_u64(1)
            )
            .unwrap_err(),
            672
        );
        let mut empty_scroll = scroll.clone();
        empty_scroll.stack = 0;
        assert_eq!(
            plan(
                &data,
                &[gear.clone(), empty_scroll],
                1,
                2,
                100,
                &mut StdRng::seed_from_u64(1)
            )
            .unwrap_err(),
            673
        );
        let mut worn_scroll = scroll.clone();
        worn_scroll.grid = 3;
        assert_eq!(
            plan(
                &data,
                &[gear.clone(), worn_scroll],
                1,
                2,
                100,
                &mut StdRng::seed_from_u64(1)
            )
            .unwrap_err(),
            150
        );
        let mut missing_gear = gear.clone();
        missing_gear.entry = 999;
        assert_eq!(
            plan(
                &data,
                &[missing_gear, scroll.clone()],
                1,
                2,
                100,
                &mut StdRng::seed_from_u64(1)
            )
            .unwrap_err(),
            659
        );
        assert_eq!(gear, before);
        let mut conflicting = gear.clone();
        conflicting.enchantments = [
            (11, ItemEnchantment::default()),
            (12, ItemEnchantment::default()),
        ]
        .into();
        assert_eq!(
            plan(
                &data,
                &[conflicting, scroll.clone()],
                1,
                2,
                100,
                &mut StdRng::seed_from_u64(1)
            )
            .unwrap_err(),
            672
        );
        let mut unknown = gear.clone();
        unknown.enchantments = [(15, ItemEnchantment::default())].into();
        assert_eq!(
            plan(
                &data,
                &[unknown, scroll],
                1,
                2,
                100,
                &mut StdRng::seed_from_u64(1)
            )
            .unwrap_err(),
            672
        );
        assert_eq!(gear, before);
        let _ = std::fs::remove_dir_all(data.root());
    }

    #[test]
    fn duplicate_scroll_rows_choose_the_lowest_stable_key() {
        let data = data();
        let path = data.root().join("config/Enchantment.json");
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        value["10"] = value["11"].clone();
        value["10"]["_iID"] = serde_json::json!(10);
        value["10"]["_kEnchanCost"] = serde_json::json!([7, 9]);
        std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        let data = GameData::load(data.root());
        let planned = plan(
            &data,
            &[item(1, 501, 0), item(2, 502, 0)],
            1,
            2,
            100,
            &mut StdRng::seed_from_u64(1),
        )
        .unwrap();
        assert_eq!(planned.installed, 10);
        assert_eq!(planned.cost, vec![(7, 9)]);
        let _ = std::fs::remove_dir_all(data.root());
    }

    #[test]
    fn roll_includes_both_bounds_and_malformed_configs_refuse() {
        let data = data();
        let path = data.root().join("config/Enchantment.json");
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        value["11"]["_iEnchantIDs"] = serde_json::json!([101]);
        std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        let data = GameData::load(data.root());
        let gear = item(1, 501, 0);
        let scroll = item(2, 502, 0);
        let mut seen = std::collections::HashSet::new();
        for seed in 0..40 {
            let planned = plan(
                &data,
                &[gear.clone(), scroll.clone()],
                1,
                2,
                100,
                &mut StdRng::seed_from_u64(seed),
            )
            .unwrap();
            seen.insert(planned.enchantment.attr[&1]);
        }
        assert_eq!(seen, [-2, -1, 0, 1, 2].into());
        let path = data.root().join("config/EnchantIDConfig.json");
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        value["101"]["_kAttrs"] = serde_json::json!([1, 5, 4]);
        std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        let data = GameData::load(data.root());
        assert_eq!(
            plan(
                &data,
                &[gear, scroll],
                1,
                2,
                100,
                &mut StdRng::seed_from_u64(1)
            )
            .unwrap_err(),
            672
        );
        let _ = std::fs::remove_dir_all(data.root());
    }
}

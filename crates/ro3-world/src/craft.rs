//! Equipment craft planning: recipe lookup, weighted quality draws and pity counters.
//!
//! Mirrors `EquipmentService.CraftAsync` without touching live state. A successful plan is
//! committed with its material payment and the resulting unappraised equipment instance.

use rand::Rng;
use ro3_data::{int, number, GameData};
use ro3_db::EquipCraftInfo;

pub const ERROR_PARAMETER: i32 = 661;
pub const ERROR_MATERIALS: i32 = 662;
const QUALITY_ORANGE: i64 = 5;
const QUALITY_RED: i64 = 6;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub recipe_id: i32,
    pub rank: i32,
    pub subtype: i32,
    pub entry: i32,
    pub quality: i64,
    pub counter: EquipCraftInfo,
    pub rank_count: i64,
    pub cost: Vec<(i32, i64)>,
}

fn pairs(row: &serde_json::Value, field: &str) -> Vec<(i64, i64)> {
    let Some(serde_json::Value::Array(items)) = row.get(field) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let serde_json::Value::Array(pair) = item else {
                return None;
            };
            Some((
                pair.first().and_then(number)? as i64,
                pair.get(1).and_then(number)? as i64,
            ))
        })
        .collect()
}

fn weight(data: &GameData, rank: i32, quality: i64) -> i64 {
    // The JSON loader does not retain source order. The lowest key is the stable
    // equivalent of upstream's first matching row for duplicate quality definitions.
    data.table("EquipCraftQualityConfig")
        .iter()
        .filter(|(_, row)| {
            int(row, "_iRank") == i64::from(rank) && int(row, "_iQuality") == quality
        })
        .min_by_key(|(key, _)| *key)
        .map_or(0, |(_, row)| int(row, "_iWeight"))
}

pub fn recipe(data: &GameData, rank: i32, subtype: i32) -> Option<&serde_json::Value> {
    data.table("EquipCraftConfig")
        .iter()
        .filter(|(_, row)| {
            int(row, "_iRank") == i64::from(rank) && int(row, "_iEquipType") == i64::from(subtype)
        })
        .min_by_key(|(key, _)| *key)
        .map(|(_, row)| row)
}

/// Chooses the stable first recipe for `(rank, subtype)`, applies both pity thresholds,
/// and draws from the eligible output pool. Zero-weight natural pools have no output;
/// a forced pity pool with no positive weights draws uniformly, as upstream does.
pub fn plan(
    data: &GameData,
    rank: i32,
    subtype: i32,
    counter: Option<&EquipCraftInfo>,
    rank_count: i64,
    rng: &mut impl Rng,
) -> Result<Plan, i32> {
    let recipe = recipe(data, rank, subtype).ok_or(ERROR_PARAMETER)?;
    let recipe_id = i32::try_from(int(recipe, "_iID")).unwrap_or(0);
    let outputs: Vec<_> = pairs(recipe, "_kQualityEquipID")
        .into_iter()
        .map(|(quality, entry)| {
            (
                quality,
                i32::try_from(entry).unwrap_or(0),
                weight(data, rank, quality),
            )
        })
        .collect();
    let orange_at = int(recipe, "_iOrangeGuarantee");
    let red_at = int(recipe, "_iRedGuarantee");
    let held = counter.cloned().unwrap_or(EquipCraftInfo {
        rank,
        equip_type: subtype,
        ..Default::default()
    });
    let can_orange = orange_at > 0 && outputs.iter().any(|output| output.0 >= QUALITY_ORANGE);
    let can_red = red_at > 0 && outputs.iter().any(|output| output.0 >= QUALITY_RED);
    let red_due = can_red && i64::from(held.red_guarantee) + 1 >= red_at;
    let orange_due = can_orange && i64::from(held.orange_guarantee) + 1 >= orange_at;
    let floor = if red_due {
        QUALITY_RED
    } else if orange_due {
        QUALITY_ORANGE
    } else {
        0
    };
    let pool: Vec<_> = outputs.iter().filter(|output| output.0 >= floor).collect();
    let weighted: Vec<_> = pool.iter().filter(|output| output.2 > 0).copied().collect();
    let uniform = weighted.is_empty() && floor > 0;
    let candidates = if uniform { pool } else { weighted };
    let (entry, quality) = if candidates.is_empty() {
        (0, 0)
    } else if uniform {
        let output = candidates[rng.gen_range(0..candidates.len())];
        (output.1, output.0)
    } else {
        let total: i64 = candidates.iter().map(|output| output.2).sum();
        let mut roll = rng.gen_range(0..total);
        let mut selected = *candidates.last().expect("nonempty");
        for output in &candidates {
            if roll < output.2 {
                selected = output;
                break;
            }
            roll -= output.2;
        }
        (selected.1, selected.0)
    };
    if entry == 0 {
        return Err(ERROR_PARAMETER);
    }
    let previous_count = held.craft_count;
    let mut next = held;
    next.craft_count = next.craft_count.saturating_add(1);
    if can_red {
        next.red_guarantee = if quality >= QUALITY_RED {
            0
        } else {
            next.red_guarantee.saturating_add(1)
        };
    }
    if can_orange {
        next.orange_guarantee = if quality >= QUALITY_ORANGE {
            0
        } else {
            next.orange_guarantee.saturating_add(1)
        };
    }
    let made_count = i64::from(next.craft_count - previous_count);
    let cost = pairs(recipe, "_kCost")
        .into_iter()
        .map(|(entry, count)| (i32::try_from(entry).unwrap_or(0), count))
        .collect();
    Ok(Plan {
        recipe_id,
        rank,
        subtype,
        entry,
        quality,
        counter: next,
        rank_count: rank_count.saturating_add(made_count),
        cost,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{rngs::StdRng, SeedableRng};
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    fn fixture() -> GameData {
        let unique = format!(
            "{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let root = std::env::temp_dir().join(format!("ro3-craft-{unique}"));
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config/EquipCraftConfig.json"),
            r#"{"3001":{"_iID":3001,"_iRank":3,"_iEquipType":1,"_iOrangeGuarantee":2,"_iRedGuarantee":4,"_kCost":[[1254007,1],[1200704,2]],"_kQualityEquipID":[[4,2010340],[5,2010350],[6,2010360]]},"3002":{"_iID":3002,"_iRank":3,"_iEquipType":2,"_iOrangeGuarantee":0,"_iRedGuarantee":0,"_kCost":[],"_kQualityEquipID":[[5,2010350]]}}"#,
        ).unwrap();
        std::fs::write(
            root.join("config/EquipCraftQualityConfig.json"),
            r#"{"34":{"_iRank":3,"_iQuality":4,"_iWeight":7},"35":{"_iRank":3,"_iQuality":5,"_iWeight":3}}"#,
        ).unwrap();
        GameData::load(root)
    }

    #[test]
    fn weighted_draw_and_pity_fallbacks_follow_upstream() {
        let data = fixture();
        let mut rng = StdRng::seed_from_u64(1);
        let first = plan(&data, 3, 2, None, 0, &mut rng).unwrap();
        assert_eq!((first.entry, first.quality), (2010350, 5));
        assert_eq!(first.counter.craft_count, 1);
        assert_eq!(first.counter.orange_guarantee, 0);
        assert_eq!(first.rank_count, 1);

        // Quality 4 has all the weight, so both orange and red thresholds stay due.
        let second = plan(&data, 3, 1, None, 7, &mut rng).unwrap();
        assert_eq!((second.entry, second.quality), (2010340, 4));
        assert_eq!(second.counter.orange_guarantee, 1);
        assert_eq!(second.counter.red_guarantee, 1);

        // On the second craft, orange is due. Quality 5 weighs 3, quality 6 has no
        // weight, so the forced orange pool uses only quality 5 (not uniform over red).
        let third = plan(&data, 3, 1, Some(&second.counter), 8, &mut rng).unwrap();
        assert_eq!((third.entry, third.quality), (2010350, 5));
        assert_eq!(third.counter.orange_guarantee, 0);
        assert_eq!(third.counter.red_guarantee, 2);
        assert_eq!(third.rank_count, 9);
        let _ = std::fs::remove_dir_all(data.root());
    }

    #[test]
    fn forced_zero_weight_pool_is_uniform_and_bad_recipes_refuse() {
        let data = fixture();
        let mut rng = StdRng::seed_from_u64(9);
        let held = EquipCraftInfo {
            rank: 3,
            equip_type: 1,
            orange_guarantee: 1,
            red_guarantee: 3,
            craft_count: 12,
        };
        for _ in 0..40 {
            let result = plan(&data, 3, 1, Some(&held), 12, &mut rng).unwrap();
            assert_eq!(result.quality, QUALITY_RED);
            assert_eq!(result.entry, 2010360);
            assert_eq!(result.counter.red_guarantee, 0);
            assert_eq!(result.counter.orange_guarantee, 0);
            assert_eq!(result.rank_count, 13);
        }
        assert_eq!(
            plan(&data, -1, 2, None, 0, &mut rng).err(),
            Some(ERROR_PARAMETER)
        );
        assert_eq!(
            plan(&data, 3, 70, None, 0, &mut rng).err(),
            Some(ERROR_PARAMETER)
        );
        let _ = std::fs::remove_dir_all(data.root());
    }
}

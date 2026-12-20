//! Committed-item projection shared by the game loop and Micro equipment ranks.
//!//! `ItemBaseInfo.itemInfos[2]` and the leaderboard score must always use this
//! implementation so 5009/5007 and RankService cannot disagree.

use ro3_data::GameData;
use ro3_db::ItemRow;
use ro3_proto::romsg::{item_attr_value, EnchantAttr, ItemAttrValue, ItemBaseInfo};

/// `ItemBaseInfo` of a committed row, as 5009/5007/31400 carry it.
pub fn item_base_info(data: &GameData, item: &ItemRow) -> ItemBaseInfo {
    let mut infos: std::collections::HashMap<i32, ItemAttrValue> = item
        .attrs
        .iter()
        .map(|(&id, &value)| {
            (
                id,
                ItemAttrValue {
                    val: Some(item_attr_value::Val::LongVal(value)),
                },
            )
        })
        .collect();
    if let Some(row) = data.row("ItemConfig", i64::from(item.entry)) {
        if ro3_data::int(row, "_iType") == 4 && ro3_data::int(row, "_iSubType") == 400 {
            for id in [501, 502, 530] {
                infos.entry(id).or_insert(ItemAttrValue {
                    val: Some(item_attr_value::Val::LongVal(0)),
                });
            }
        }
        if ro3_data::int(row, "_iType") == 5 {
            infos.insert(
                2,
                ItemAttrValue {
                    val: Some(item_attr_value::Val::LongVal(equipment_rating(data, item))),
                },
            );
        }
    }
    ItemBaseInfo {
        item_guid: item.guid,
        item_entry: item.entry,
        stack: item.stack,
        expire_tm: item.expire_tm,
        is_locked: item.is_locked,
        item_infos: infos,
        enchantment: item
            .enchantments
            .iter()
            .map(|(&id, installed)| {
                (
                    id,
                    EnchantAttr {
                        attr: installed.attr.clone(),
                        get_time: installed.get_time,
                    },
                )
            })
            .collect(),
        ..Default::default()
    }
}

/// A JSON number as an exact signed coefficient and decimal scale.
fn rating_decimal(row: &serde_json::Value) -> Option<(i128, u32)> {
    let number = row.get("_iPower")?.as_number()?.to_string();
    let (mantissa, exponent) = match number.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, Some(exponent.parse::<i32>().ok()?)),
        None => (number.as_str(), None),
    };
    let exponent = exponent.unwrap_or(0);
    let negative = mantissa.starts_with('-');
    let mantissa = mantissa.strip_prefix(['-', '+']).unwrap_or(mantissa);
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = format!("{whole}{fraction}");
    let coefficient = digits.parse::<i128>().ok()? * if negative { -1 } else { 1 };
    let scale = i32::try_from(fraction.len()).ok()? - exponent;
    if scale >= 0 {
        Some((coefficient, scale as u32))
    } else {
        coefficient
            .checked_mul(10_i128.checked_pow(scale.unsigned_abs())?)
            .map(|coefficient| (coefficient, 0))
    }
}

/// Weighted intrinsic score. Unappraised and non-equipment items score zero;
/// fractional powers round halves away from zero after the nonnegative clamp.
pub fn equipment_rating(data: &GameData, item: &ItemRow) -> i64 {
    if item.attrs.get(&3) != Some(&1)
        || data
            .row("ItemConfig", i64::from(item.entry))
            .is_none_or(|row| ro3_data::int(row, "_iType") != 5)
    {
        return 0;
    }
    let score = (|| -> Option<i64> {
        let mut terms = Vec::new();
        for (keys, values) in [(30, 60), (100, 140)] {
            for slot in 0..20 {
                let (Some(id), Some(value)) = (
                    item.attrs.get(&(keys + slot)),
                    item.attrs.get(&(values + slot)),
                ) else {
                    break;
                };
                if let Some((weight, scale)) =
                    data.row("AttributeConfig", *id).and_then(rating_decimal)
                {
                    terms.push(((*value as i128).checked_mul(weight)?, scale));
                }
            }
        }
        for slot in 0..10 {
            let Some(id) = item.attrs.get(&(80 + slot)) else {
                break;
            };
            if let Some(term) = data
                .row("SpecialEffectConfig", *id)
                .and_then(rating_decimal)
            {
                terms.push(term);
            }
        }
        let scale = terms.iter().map(|(_, scale)| *scale).max().unwrap_or(0);
        let mut score = 0_i128;
        for (coefficient, term_scale) in terms {
            let coefficient = coefficient.checked_mul(10_i128.checked_pow(scale - term_scale)?)?;
            score = score.checked_add(coefficient)?;
        }
        if score <= 0 {
            return Some(0);
        }
        let divisor = 10_i128.checked_pow(scale)?;
        let quotient = score / divisor;
        if quotient >= i64::MAX as i128 {
            return Some(i64::MAX);
        }
        let rounded = quotient + i128::from(scale > 0 && score % divisor >= divisor / 2);
        Some(i64::try_from(rounded).unwrap_or(i64::MAX))
    })();
    score.unwrap_or(i64::MAX)
}

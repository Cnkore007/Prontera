//! Basic NPC/point commodity purchases (`ShopService`), excluding fashion/card/tower shops.

use std::collections::{BTreeMap, BTreeSet};

use ro3_data::{int, int_value};
use ro3_proto::romsg::{
    db_shop_info_increment, BatchBuyCommodityItemResult, BatchBuyCommodityReq,
    BatchBuyCommodityResp, BuyCommodityReq, BuyCommodityResp, DbShopInfoIncrement, ItemExchangeReq,
};

pub const ITEM_EXCHANGE: u32 = 2005;
pub const SHOP_SYNC: u32 = 5024;
pub const BUY_COMMODITY: u32 = 82332;
pub const BATCH_BUY_COMMODITY: u32 = 82340;
pub const ERROR_SHOP_NO_CONFIG: i32 = 2301;
pub const ERROR_SHOP_CLOSED: i32 = 2302;
pub const ERROR_NOT_FOR_SALE: i32 = 2303;
pub const ERROR_PURCHASE_LIMIT: i32 = 2304;
pub const ERROR_PURCHASE_REQUIREMENTS: i32 = 2311;
pub const ERROR_SHOP_MISSING: i32 = 2323;
pub const ERROR_CURRENCY_SHORT: i32 = 192;
pub const ERROR_ITEMS_SHORT: i32 = 154;
pub const ERROR_BAG_FULL: i32 = 159;
pub const ERROR_PARAMETER: i32 = 82;
pub const ERROR_SINGLE_EXCHANGE_LIMIT: i32 = 209;
pub const ERROR_FUNCTION_LOCKED: i32 = 2057;

/// Only ordinary NPC (3) and point (2) shops are admitted by this slice.
const SHOP_TYPES: [i64; 2] = [2, 3];
/// No season owner exists yet; upstream's fallback playbook and season-one counter (inferred).
const PLAYBOOK: i64 = 1;
const SEASON: i32 = 1;

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ShopState {
    #[serde(default)]
    pub bought: BTreeMap<i32, Counter>,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Counter {
    pub count: i32,
    #[serde(default)]
    pub period: String,
}

pub struct Gates<'a> {
    pub function_open: &'a dyn Fn(i64) -> bool,
    pub condition_met: &'a dyn Fn(i64) -> bool,
}

struct Offer {
    unit_price: i32,
    currency: i32,
    goods: i32,
    goods_per_unit: i32,
    family: i64,
}

pub struct PurchaseOutcome {
    pub result: i32,
    pub price: i32,
    pub buy_times: i32,
    pub items: Vec<ro3_db::ItemRow>,
    pub currency: Vec<(i32, i64)>,
    pub shop: ShopState,
}

impl PurchaseOutcome {
    pub fn committed(&self) -> bool {
        self.result == 0
    }
}

/// Client `ItemExchangeConfig` row, keyed by the item paid for the exchange.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ItemExchangeConfig {
    function: i64,
    id: i64,
    rate: i64,
    single_limit: i64,
    target_id: i64,
}

/// A detached item/currency snapshot staged by `ITEM_EXCHANGE` validation.
///
/// This slice deliberately performs no persistence or publication. Every refusal returns
/// copies of the inputs; a success pays costs before granting rate-scaled goods on copies.
pub struct ItemExchangeOutcome {
    pub result: i32,
    pub items: Vec<ro3_db::ItemRow>,
    pub currency: Vec<(i32, i64)>,
}

type ItemExchangeSnapshot = (Vec<ro3_db::ItemRow>, Vec<(i32, i64)>);

impl ItemExchangeOutcome {
    pub fn committed(&self) -> bool {
        self.result == 0
    }
}

/// Stages one client `ItemExchangeReq` without touching live role state.
///
/// Upstream validation order is preserved: config/item validity, function gate, positive
/// count, single-exchange limit, multiplication overflow, then copy-only cost and goods
/// staging. IDs outside the Rust `i32` item/currency domain are rejected as parameter errors
/// (inferred; upstream directly casts these protocol/config values to `int`).
pub fn item_exchange(
    data: &ro3_data::GameData,
    items: &[ro3_db::ItemRow],
    currency: &[(i32, i64)],
    req: &ItemExchangeReq,
    gates: &Gates<'_>,
) -> ItemExchangeOutcome {
    match stage_item_exchange(data, items, currency, req, gates) {
        Ok((items, currency)) => ItemExchangeOutcome {
            result: 0,
            items,
            currency,
        },
        Err(result) => ItemExchangeOutcome {
            result,
            items: items.to_vec(),
            currency: currency.to_vec(),
        },
    }
}

fn stage_item_exchange(
    data: &ro3_data::GameData,
    items: &[ro3_db::ItemRow],
    currency: &[(i32, i64)],
    req: &ItemExchangeReq,
    gates: &Gates<'_>,
) -> Result<ItemExchangeSnapshot, i32> {
    let paid_item = i32::try_from(req.item_id).map_err(|_| ERROR_PARAMETER)?;
    let config = item_exchange_config(data, paid_item).ok_or(ERROR_PARAMETER)?;
    let target_item = i32::try_from(config.target_id).map_err(|_| ERROR_PARAMETER)?;
    if config.rate <= 0
        || config.target_id <= 0
        || data.row("ItemConfig", i64::from(paid_item)).is_none()
        || data.row("ItemConfig", config.target_id).is_none()
    {
        return Err(ERROR_PARAMETER);
    }
    if config.function > 0 && !(gates.function_open)(config.function) {
        return Err(ERROR_FUNCTION_LOCKED);
    }
    if req.count <= 0 {
        return Err(ERROR_PARAMETER);
    }
    if config.single_limit > 0 && req.count > config.single_limit {
        return Err(ERROR_SINGLE_EXCHANGE_LIMIT);
    }
    if req.count > i64::from(i32::MAX) / config.rate {
        return Err(ERROR_SINGLE_EXCHANGE_LIMIT);
    }
    let gained = req.count * config.rate;
    let (mut next_items, mut next_currency) =
        super::pay_exchange_costs(data, items, currency, &[(paid_item, req.count)]).map_err(
            |_| {
                if data
                    .row("ItemConfig", i64::from(paid_item))
                    .is_some_and(|row| int(row, "_iType") == 1)
                {
                    ERROR_CURRENCY_SHORT
                } else {
                    ERROR_ITEMS_SHORT
                }
            },
        )?;
    super::grant_items(
        data,
        &mut next_items,
        &mut next_currency,
        &[(i64::from(target_item), gained)],
    );
    Ok((next_items, next_currency))
}

fn item_exchange_config(data: &ro3_data::GameData, paid_item: i32) -> Option<ItemExchangeConfig> {
    let row = data.row("ItemExchangeConfig", i64::from(paid_item))?;
    Some(ItemExchangeConfig {
        function: int(row, "_iFunction"),
        id: int(row, "_iID"),
        rate: int(row, "_iRate"),
        single_limit: int(row, "_iSingleLimit"),
        target_id: int(row, "_iTargetID"),
    })
}

/// One independent batch line. Refusals return detached copies; successful lines are
/// committed separately by the caller, matching upstream's per-item transactions.
#[allow(clippy::too_many_arguments)]
pub fn purchase(
    data: &ro3_data::GameData,
    items: &[ro3_db::ItemRow],
    currency: &[(i32, i64)],
    shop: &ShopState,
    commodity_id: i32,
    count: i32,
    now_secs: u64,
    gates: &Gates<'_>,
) -> PurchaseOutcome {
    purchase_at(
        data,
        items,
        currency,
        shop,
        commodity_id,
        count,
        now_secs,
        0,
        gates,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn purchase_at(
    data: &ro3_data::GameData,
    items: &[ro3_db::ItemRow],
    currency: &[(i32, i64)],
    shop: &ShopState,
    commodity_id: i32,
    count: i32,
    now_secs: u64,
    utc_offset_seconds: i64,
    gates: &Gates<'_>,
) -> PurchaseOutcome {
    let row = data.row("ShopCommodityConfig", i64::from(commodity_id));
    let price = row.map_or(0, unit_price);
    let bought = current_bought_at(data, shop, commodity_id, now_secs, utc_offset_seconds);
    let result = resolve(data, row, count, bought, gates).and_then(|offer| {
        let total = i64::from(offer.unit_price) * i64::from(count);
        let costs = if offer.currency > 0 && total > 0 {
            vec![(offer.currency, total)]
        } else {
            vec![]
        };
        let (mut next_items, mut next_currency) =
            super::pay_exchange_costs(data, items, currency, &costs).map_err(|_| {
                if costs.iter().any(|&(entry, _)| {
                    data.row("ItemConfig", i64::from(entry))
                        .is_some_and(|row| int(row, "_iType") == 1)
                }) {
                    ERROR_CURRENCY_SHORT
                } else {
                    ERROR_ITEMS_SHORT
                }
            })?;
        let goods = i64::from(offer.goods_per_unit) * i64::from(count);
        super::grant_items(
            data,
            &mut next_items,
            &mut next_currency,
            &[(i64::from(offer.goods), goods)],
        );
        for pack in 1..=5 {
            let capacity = data
                .row("BackpackConfig", pack)
                .map(|row| int(row, "_iTabCapacity"))
                .unwrap_or(0);
            let occupied = |bag: &[ro3_db::ItemRow]| {
                bag.iter()
                    .filter(|item| item.grid == 0 && item.pack == pack as i32)
                    .count() as i64
            };
            let before = occupied(items);
            let after = occupied(&next_items);
            if (capacity <= 0 || after > capacity) && after > before {
                return Err(ERROR_BAG_FULL);
            }
        }
        let mut next_shop = shop.clone();
        next_shop.bought.insert(
            commodity_id,
            Counter {
                count: bought + count,
                period: period_at(offer.family, now_secs, utc_offset_seconds),
            },
        );
        Ok(PurchaseOutcome {
            result: 0,
            price: offer.unit_price,
            buy_times: bought + count,
            items: next_items,
            currency: next_currency,
            shop: next_shop,
        })
    });
    match result {
        Ok(outcome) => outcome,
        Err(result) => PurchaseOutcome {
            result,
            price,
            buy_times: bought,
            items: items.to_vec(),
            currency: currency.to_vec(),
            shop: shop.clone(),
        },
    }
}

fn resolve(
    data: &ro3_data::GameData,
    row: Option<&serde_json::Value>,
    count: i32,
    bought: i32,
    gates: &Gates<'_>,
) -> Result<Offer, i32> {
    let row = row.ok_or(ERROR_SHOP_NO_CONFIG)?;
    if count < 1 {
        return Err(ERROR_PARAMETER);
    }
    let class = int(row, "_iClassID");
    let shop = data
        .table("ShopConfig")
        .values()
        .find(|shop| int(shop, "_iClassID") == class)
        .ok_or(ERROR_SHOP_MISSING)?;
    if !SHOP_TYPES.contains(&int(shop, "_iShopType")) {
        return Err(ERROR_SHOP_MISSING);
    }
    let function = int(shop, "_iFunctionId");
    if function > 0 && !(gates.function_open)(function) {
        return Err(ERROR_SHOP_CLOSED);
    }
    for field in ["_iIsBuy", "_iIsLock"] {
        let condition = int(row, field);
        if condition > 0 && !(gates.condition_met)(condition) {
            return Err(ERROR_PURCHASE_REQUIREMENTS);
        }
    }
    if let Some(variants) = row
        .get("_kMultiverseArray")
        .and_then(serde_json::Value::as_array)
    {
        let books: BTreeSet<i64> = variants.iter().filter_map(int_value).collect();
        if !books.is_empty() && !books.contains(&0) && !books.contains(&PLAYBOOK) {
            return Err(ERROR_NOT_FOR_SALE);
        }
    }
    let limit = int(row, "_iPurchaseNum").min(i64::from(i32::MAX)) as i32;
    if limit > 0 && i64::from(bought) + i64::from(count) > i64::from(limit) {
        return Err(ERROR_PURCHASE_LIMIT);
    }
    if i64::from(bought) + i64::from(count) > i64::from(i32::MAX) {
        return Err(ERROR_PARAMETER);
    }
    if int(row, "_iAppearanceId") != 0 {
        return Err(ERROR_SHOP_NO_CONFIG);
    }
    let goods = int(row, "_iItemId");
    let currency = price_part(row, 0);
    let unit_price = unit_price(row);
    if unit_price < 0
        || currency < 0
        || currency > i64::from(i32::MAX)
        || currency > 0 && data.row("ItemConfig", currency).is_none()
        || goods <= 0
        || goods > i64::from(i32::MAX)
        || data.row("ItemConfig", goods).is_none()
    {
        return Err(ERROR_SHOP_NO_CONFIG);
    }
    let goods_per_unit = int(row, "_iItemPerMount")
        .max(int(row, "_iIsShowCount"))
        .max(1);
    if !(1..=i64::from(i32::MAX)).contains(&goods_per_unit)
        || goods_per_unit * i64::from(count) > i64::from(i32::MAX)
    {
        return Err(ERROR_PARAMETER);
    }
    Ok(Offer {
        unit_price,
        currency: currency as i32,
        goods: goods as i32,
        goods_per_unit: goods_per_unit as i32,
        family: int(row, "_iPurchaseTimesLimit"),
    })
}

fn price_part(row: &serde_json::Value, index: usize) -> i64 {
    row.get("_kItemPerPrice")
        .and_then(serde_json::Value::as_array)
        .and_then(|values| values.get(index))
        .and_then(int_value)
        .unwrap_or(0)
}

/// `_iDiscount` is in basis points, rounded up. Merchant skill discounts are excluded.
fn unit_price(row: &serde_json::Value) -> i32 {
    let amount = price_part(row, 1);
    let discount = int(row, "_iDiscount");
    let mut price = amount as f64;
    if discount > 0 {
        price *= discount as f64 / 10_000.0;
    }
    price.ceil().clamp(0.0, f64::from(i32::MAX)) as i32
}

pub fn current_bought(
    data: &ro3_data::GameData,
    shop: &ShopState,
    commodity_id: i32,
    now_secs: u64,
) -> i32 {
    current_bought_at(data, shop, commodity_id, now_secs, 0)
}

pub fn current_bought_at(
    data: &ro3_data::GameData,
    shop: &ShopState,
    commodity_id: i32,
    now_secs: u64,
    utc_offset_seconds: i64,
) -> i32 {
    let Some(counter) = shop.bought.get(&commodity_id) else {
        return 0;
    };
    let family = data
        .row("ShopCommodityConfig", i64::from(commodity_id))
        .map_or(0, |row| int(row, "_iPurchaseTimesLimit"));
    if family == 5 && counter.period.is_empty() {
        return counter.count;
    }
    if counter.period != period_at(family, now_secs, utc_offset_seconds) {
        return 0;
    }
    counter.count
}

/// 05:00 game-day resets. The zero-offset wrapper is kept for synthetic tests; runtime uses
/// `period_at` with the realm's configured UTC offset.
pub fn period(family: i64, now_secs: u64) -> String {
    period_at(family, now_secs, 0)
}

pub fn period_at(family: i64, now_secs: u64, utc_offset_seconds: i64) -> String {
    let day = game_day(now_secs, utc_offset_seconds);
    match family {
        1 => {
            let (year, month, date) = civil_from_days(day);
            format!("{year:04}{month:02}{date:02}")
        }
        2 => {
            let monday = day - (day + 3).rem_euclid(7);
            format!("{}W{:02}", iso_week_year(monday), iso_week(monday))
        }
        3 => {
            let (year, month, _) = civil_from_days(day);
            format!("{year:04}{month:02}")
        }
        5 => format!("S{SEASON}"),
        _ => String::new(),
    }
}

fn game_day(now_secs: u64, utc_offset_seconds: i64) -> i64 {
    let shifted = i64::try_from(now_secs).unwrap_or(i64::MAX) + utc_offset_seconds - 5 * 3600;
    shifted.div_euclid(86_400)
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    (year, month, day)
}

fn iso_week(monday: i64) -> i64 {
    let thursday = monday + 3;
    (thursday - civil_to_days(civil_from_days(thursday).0, 1, 1)).div_euclid(7) + 1
}

fn iso_week_year(monday: i64) -> i64 {
    civil_from_days(monday + 3).0
}

fn civil_to_days(year: i64, month: i64, day: i64) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let mp = month + if month > 2 { -3 } else { 9 };
    (era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + (153 * mp + 2) / 5 + day - 1) - 719_468
}

/// Full 5024 increment; only current, positive purchase counters are published.
pub fn sync(
    data: &ro3_data::GameData,
    shop: &ShopState,
    now_secs: u64,
    version: i64,
) -> DbShopInfoIncrement {
    sync_at(data, shop, now_secs, 0, version)
}

pub fn sync_at(
    data: &ro3_data::GameData,
    shop: &ShopState,
    now_secs: u64,
    utc_offset_seconds: i64,
    version: i64,
) -> DbShopInfoIncrement {
    let mut increment = DbShopInfoIncrement {
        version,
        sync_all_mark: true,
        shopping_cart_protocol_version: Some(0),
        ..Default::default()
    };
    for &commodity in shop.bought.keys() {
        let count = current_bought_at(data, shop, commodity, now_secs, utc_offset_seconds);
        if count > 0 {
            increment.commodity_buy_times.insert(
                commodity,
                db_shop_info_increment::CommodityBuyTimesFieldIncrement {
                    value: Some(
                        db_shop_info_increment::commodity_buy_times_field_increment::Value::All(
                            count,
                        ),
                    ),
                },
            );
        }
    }
    increment
}

pub fn single_response(req: &BuyCommodityReq, outcome: &PurchaseOutcome) -> BuyCommodityResp {
    BuyCommodityResp {
        result: outcome.result,
        commodity_id: req.commodity_id,
        count: req.count,
        price: outcome.price,
        buy_times: outcome.buy_times,
    }
}

pub fn batch_response(
    req: &BatchBuyCommodityReq,
    outcomes: &[PurchaseOutcome],
) -> BatchBuyCommodityResp {
    let results = req
        .items
        .iter()
        .zip(outcomes)
        .map(|(item, outcome)| BatchBuyCommodityItemResult {
            commodity_id: item.commodity_id,
            result: outcome.result,
            count: item.count,
            price: outcome.price,
            buy_times: outcome.buy_times,
        })
        .collect::<Vec<_>>();
    // Upstream's first failing line / empty-batch rule is explicitly inferred.
    let result = results.first().map_or(ERROR_PARAMETER, |first| {
        results
            .iter()
            .find(|item| item.result != 0)
            .map_or(first.result, |item| item.result)
    });
    BatchBuyCommodityResp { result, results }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ro3_db::ItemRow;
    use ro3_proto::romsg::BatchBuyCommodityItem;

    const NOW: u64 = 1_796_965_200;
    static NEXT_ROOT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    fn fixture() -> (std::path::PathBuf, ro3_data::GameData) {
        let root = std::env::temp_dir().join(format!(
            "ro3-shop-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let root = root.with_extension(format!(
            "{}",
            NEXT_ROOT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(root.join("config")).unwrap();
        let tables = serde_json::json!({
            "ShopConfig": {
                "9701": {"_iClassID": 9701, "_iShopType": 3},
                "9702": {"_iClassID": 9702, "_iShopType": 3, "_iFunctionId": 77},
                "900": {"_iClassID": 900, "_iShopType": 2}
            },
            "ShopCommodityConfig": {
                "9801": {"_iID": 9801, "_iClassID": 9701, "_iItemId": 501,
                         "_kItemPerPrice": [1, 25], "_iItemPerMount": 1,
                         "_iPurchaseTimesLimit": 1},
                "9802": {"_iID": 9802, "_iClassID": 9701, "_iItemId": 501,
                         "_kItemPerPrice": [1, 10], "_iPurchaseNum": 1},
                "9803": {"_iID": 9803, "_iClassID": 9702, "_iItemId": 501,
                         "_kItemPerPrice": [1, 10]},
                "9804": {"_iID": 9804, "_iClassID": 9701, "_iItemId": 501,
                         "_kItemPerPrice": [1, 10], "_iIsBuy": 88},
                "9805": {"_iID": 9805, "_iClassID": 9701, "_iItemId": 501,
                         "_kItemPerPrice": [1, 10], "_kMultiverseArray": [99]},
                "9806": {"_iID": 9806, "_iClassID": 9701, "_iItemId": 501,
                         "_kItemPerPrice": [1, 100], "_iDiscount": 3333,
                         "_iIsShowCount": 4},
                "9807": {"_iID": 9807, "_iClassID": 9701, "_iItemId": 999,
                         "_kItemPerPrice": [1, 10]},
                "9808": {"_iID": 9808, "_iClassID": 900, "_iItemId": 501,
                         "_kItemPerPrice": [1, 0]},
                "9809": {"_iID": 9809, "_iClassID": 9701, "_iItemId": 503,
                         "_kItemPerPrice": [1, 10], "_iPurchaseTimesLimit": 5}
                ,"9813": {"_iID": 9813, "_iClassID": 9701, "_iItemId": 501,
                          "_kItemPerPrice": [502, 2]}
            },
            "ItemConfig": {
                "1": {"_iID": 1, "_iType": 1},
                "2": {"_iID": 2, "_iType": 1},
                "3": {"_iID": 3, "_iType": 1},
                "4": {"_iID": 4, "_iType": 1},
                "5": {"_iID": 5, "_iType": 1},
                "6": {"_iID": 6, "_iType": 1},
                "7": {"_iID": 7, "_iType": 1},
                "8": {"_iID": 8, "_iType": 1},
                "99": {"_iID": 99, "_iType": 1},
                "100": {"_iID": 100, "_iType": 1},
                "501": {"_iID": 501, "_iType": 9, "_iStackLimit": 100},
                "503": {"_iID": 503, "_iType": 5, "_iStackLimit": 1}
                ,"502": {"_iID": 502, "_iType": 9, "_iStackLimit": 100}
            },
            "ItemExchangeConfig": {
                "1": {"_iFunction": 0, "_iID": 1, "_iRate": 3,
                      "_iSingleLimit": 0, "_iTargetID": 2},
                "3": {"_iFunction": 7005, "_iID": 3, "_iRate": 3,
                      "_iSingleLimit": 5, "_iTargetID": 1},
                "9": {"_iFunction": 0, "_iID": 9, "_iRate": 1,
                      "_iSingleLimit": 0, "_iTargetID": 1},
                "10": {"_iFunction": 0, "_iID": 10, "_iRate": 1,
                       "_iSingleLimit": 0, "_iTargetID": 2_147_483_648_i64},
                "4": {"_iFunction": 0, "_iID": 4, "_iRate": 0,
                      "_iSingleLimit": 0, "_iTargetID": 1},
                "5": {"_iFunction": 0, "_iID": 5, "_iRate": 1,
                      "_iSingleLimit": 0, "_iTargetID": 0},
                "6": {"_iFunction": 0, "_iID": 6, "_iRate": 2,
                      "_iSingleLimit": 0, "_iTargetID": 1},
                "7": {"_iFunction": 0, "_iID": 7, "_iRate": 2147483647,
                      "_iSingleLimit": 0, "_iTargetID": 1},
                "8": {"_iFunction": 0, "_iID": 8, "_iRate": 2,
                      "_iSingleLimit": -1, "_iTargetID": 1},
                "99": {"_iFunction": 0, "_iID": 99, "_iRate": 1,
                      "_iSingleLimit": 0, "_iTargetID": 1},
                "100": {"_iFunction": 0, "_iID": 100, "_iRate": 1,
                       "_iSingleLimit": 0, "_iTargetID": 101},
                "102": {"_iFunction": 0, "_iID": 102, "_iRate": 1,
                       "_iSingleLimit": 0, "_iTargetID": 1},
                "501": {"_iFunction": 0, "_iID": 501, "_iRate": 2,
                       "_iSingleLimit": 0, "_iTargetID": 1}
            },
            "BackpackConfig": {
                "1": {"_iID": 1, "_iTabCapacity": 2, "_iTabContent": [9]},
                "2": {"_iID": 2, "_iTabCapacity": 1, "_iTabContent": [5]},
                "3": {"_iID": 3, "_iTabCapacity": 1, "_iTabContent": []},
                "4": {"_iID": 4, "_iTabCapacity": 1, "_iTabContent": []},
                "5": {"_iID": 5, "_iTabCapacity": 1, "_iTabContent": []}
            }
        });
        for (name, value) in tables.as_object().unwrap() {
            std::fs::write(
                root.join(format!("config/{name}.json")),
                serde_json::to_vec(value).unwrap(),
            )
            .unwrap();
        }
        let data = ro3_data::GameData::load(&root);
        (root, data)
    }

    fn gates() -> Gates<'static> {
        Gates {
            function_open: &|_| true,
            condition_met: &|_| true,
        }
    }

    fn item(guid: i64, entry: i32, pack: i32, stack: i32) -> ItemRow {
        ItemRow {
            guid,
            entry,
            stack,
            pack,
            sort: guid,
            expire_tm: 0,
            is_locked: false,
            bind_type: 0,
            bind_expire: 0,
            grid: 0,
            attrs: Default::default(),
            enchantments: Default::default(),
        }
    }

    #[test]
    fn item_exchange_config_reads_client_fields() {
        let (root, data) = fixture();
        assert_eq!(
            item_exchange_config(&data, 3),
            Some(ItemExchangeConfig {
                function: 7005,
                id: 3,
                rate: 3,
                single_limit: 5,
                target_id: 1,
            })
        );

        for (paid_item, count) in [(999, 1), (4, 1), (5, 1), (9, 1), (100, 1), (10, 1)] {
            let items = vec![item(1, 501, 1, 10)];
            let currency = vec![(1, 100), (3, 100), (100, 100)];
            let req = ItemExchangeReq {
                item_id: i64::from(paid_item),
                count,
            };
            let outcome = item_exchange(&data, &items, &currency, &req, &gates());
            assert_eq!(outcome.result, ERROR_PARAMETER, "paid item {paid_item}");
            assert_eq!(outcome.items, items);
            assert_eq!(outcome.currency, currency);
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn item_exchange_stages_rate_goods_on_copies() {
        let (root, data) = fixture();
        let items = Vec::new();
        let currency = vec![(1, 10), (2, 5)];
        let req = ItemExchangeReq {
            item_id: 1,
            count: 2,
        };
        let outcome = item_exchange(&data, &items, &currency, &req, &gates());
        assert_eq!(outcome.result, 0);
        assert!(outcome.items.is_empty());
        assert_eq!(outcome.currency, vec![(1, 8), (2, 11)]);
        assert!(items.is_empty());
        assert_eq!(currency, vec![(1, 10), (2, 5)]);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn item_exchange_stages_bag_item_cost() {
        let (root, data) = fixture();
        let mut equipped = item(2, 501, 2, 100);
        equipped.grid = 1;
        let items = vec![item(1, 501, 1, 3), equipped];
        let currency = vec![(1, 7)];
        let req = ItemExchangeReq {
            item_id: 501,
            count: 2,
        };
        let outcome = item_exchange(&data, &items, &currency, &req, &gates());
        assert_eq!(outcome.result, 0);
        assert_eq!(outcome.items[0].stack, 1);
        assert_eq!(outcome.items[1], items[1]);
        assert_eq!(outcome.currency, vec![(1, 11)]);
        assert_eq!(items[0].stack, 3);
        assert_eq!(currency, vec![(1, 7)]);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn item_exchange_single_limit_refuses_without_trimming() {
        let (root, data) = fixture();
        let items = Vec::new();
        let currency = vec![(3, 10), (1, 0)];
        let req = ItemExchangeReq {
            item_id: 3,
            count: 6,
        };
        let outcome = item_exchange(&data, &items, &currency, &req, &gates());
        assert_eq!(outcome.result, ERROR_SINGLE_EXCHANGE_LIMIT);
        assert!(outcome.items.is_empty());
        assert_eq!(outcome.currency, currency);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn item_exchange_rate_overflow_returns_209_without_mutation() {
        let (root, data) = fixture();
        for (item_id, count, currency) in [
            (
                6,
                i64::from(i32::MAX),
                vec![(6, i64::from(i32::MAX)), (1, 0)],
            ),
            (7, 2, vec![(7, 2), (1, 0)]),
        ] {
            let items = Vec::new();
            let req = ItemExchangeReq { item_id, count };
            let outcome = item_exchange(&data, &items, &currency, &req, &gates());
            assert_eq!(outcome.result, ERROR_SINGLE_EXCHANGE_LIMIT);
            assert!(outcome.items.is_empty());
            assert_eq!(outcome.currency, currency);
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn item_exchange_shortage_maps_192_and_154() {
        let (root, data) = fixture();
        let currency = vec![(3, 0), (1, 0)];
        let req = ItemExchangeReq {
            item_id: 3,
            count: 1,
        };
        let outcome = item_exchange(&data, &[], &currency, &req, &gates());
        assert_eq!(outcome.result, ERROR_CURRENCY_SHORT);
        assert!(outcome.items.is_empty());
        assert_eq!(outcome.currency, currency);

        let items = vec![item(1, 501, 1, 1)];
        let currency = vec![(1, 7)];
        let req = ItemExchangeReq {
            item_id: 501,
            count: 2,
        };
        let outcome = item_exchange(&data, &items, &currency, &req, &gates());
        assert_eq!(outcome.result, ERROR_ITEMS_SHORT);
        assert_eq!(outcome.items, items);
        assert_eq!(outcome.currency, currency);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn item_exchange_rejects_bad_count_and_locked_function() {
        let (root, data) = fixture();
        let currency = vec![(1, 10), (3, 10)];
        for count in [0, -1] {
            let req = ItemExchangeReq { item_id: 1, count };
            let outcome = item_exchange(&data, &[], &currency, &req, &gates());
            assert_eq!(outcome.result, ERROR_PARAMETER);
            assert_eq!(outcome.currency, currency);
        }

        let calls = std::cell::RefCell::new(Vec::new());
        let locked = Gates {
            function_open: &|function| {
                calls.borrow_mut().push(function);
                false
            },
            condition_met: &|_| true,
        };
        let req = ItemExchangeReq {
            item_id: 3,
            count: 1,
        };
        let outcome = item_exchange(&data, &[], &currency, &req, &locked);
        assert_eq!(outcome.result, ERROR_FUNCTION_LOCKED);
        assert_eq!(calls.borrow().as_slice(), &[7005]);
        assert_eq!(outcome.currency, currency);

        let calls = std::cell::Cell::new(0);
        let ungated = Gates {
            function_open: &|_| {
                calls.set(calls.get() + 1);
                false
            },
            condition_met: &|_| true,
        };
        let req = ItemExchangeReq {
            item_id: 1,
            count: 1,
        };
        let outcome = item_exchange(&data, &[], &currency, &req, &ungated);
        assert_eq!(outcome.result, 0);
        assert_eq!(calls.get(), 0);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn item_exchange_nonpositive_single_limit_is_unlimited() {
        let (root, data) = fixture();
        for (item_id, count, paid, target, target_id) in [(1, 2, 10, 6, 2), (8, 3, 10, 6, 1)] {
            let items = Vec::new();
            let currency = vec![(item_id, paid), (target_id, 0)];
            let req = ItemExchangeReq {
                item_id: i64::from(item_id),
                count,
            };
            let outcome = item_exchange(&data, &items, &currency, &req, &gates());
            assert_eq!(outcome.result, 0);
            assert_eq!(
                outcome.currency,
                vec![(item_id, paid - count), (target_id, target)]
            );
            assert_eq!(currency, vec![(item_id, paid), (target_id, 0)]);
        }

        let currency = vec![(8, i64::from(i32::MAX)), (1, 0)];
        let req = ItemExchangeReq {
            item_id: 8,
            count: i64::from(i32::MAX),
        };
        let outcome = item_exchange(&data, &[], &currency, &req, &gates());
        assert_eq!(outcome.result, ERROR_SINGLE_EXCHANGE_LIMIT);
        assert_eq!(outcome.currency, currency);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn authoritative_price_bundle_and_purchase_commit_on_copies() {
        let (root, data) = fixture();
        let items = Vec::new();
        let currency = vec![(1, 100)];
        let shop = ShopState::default();
        let req = BuyCommodityReq {
            commodity_id: 9806,
            count: 2,
            price: 1,
            npc_id: 999,
        };
        let outcome = purchase(
            &data,
            &items,
            &currency,
            &shop,
            req.commodity_id,
            req.count,
            NOW,
            &gates(),
        );
        assert_eq!(outcome.result, 0);
        assert_eq!(outcome.price, 34);
        assert_eq!(outcome.currency, vec![(1, 32)]);
        assert_eq!(outcome.items[0].stack, 8);
        assert_eq!(single_response(&req, &outcome).buy_times, 2);
        assert!(items.is_empty());
        assert_eq!(currency, vec![(1, 100)]);
        assert!(shop.bought.is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn refusals_cover_shortage_limits_capacity_config_functions_and_variants() {
        let (root, data) = fixture();
        let cases = [
            (9801, 1, vec![(1, 24)], Vec::new(), ERROR_CURRENCY_SHORT),
            (9802, 2, vec![(1, 100)], Vec::new(), ERROR_PURCHASE_LIMIT),
            (
                9801,
                1,
                vec![(1, 100)],
                vec![item(1, 501, 1, 100), item(2, 501, 1, 100)],
                ERROR_BAG_FULL,
            ),
            (
                9809,
                1,
                vec![(1, 100)],
                vec![item(1, 503, 2, 1)],
                ERROR_BAG_FULL,
            ),
            (9807, 1, vec![(1, 100)], Vec::new(), ERROR_SHOP_NO_CONFIG),
            (9999, 1, vec![(1, 100)], Vec::new(), ERROR_SHOP_NO_CONFIG),
            (9801, 0, vec![(1, 100)], Vec::new(), ERROR_PARAMETER),
            (9813, 1, vec![(1, 100)], Vec::new(), ERROR_ITEMS_SHORT),
        ];
        for (commodity, count, currency, items, expected) in cases {
            let outcome = purchase(
                &data,
                &items,
                &currency,
                &ShopState::default(),
                commodity,
                count,
                NOW,
                &gates(),
            );
            assert_eq!(outcome.result, expected, "commodity {commodity}");
            assert_eq!(outcome.items, items);
            assert_eq!(outcome.currency, currency);
            assert!(outcome.shop.bought.is_empty());
        }
        let closed = Gates {
            function_open: &|_| false,
            condition_met: &|_| false,
        };
        for (commodity, expected) in [
            (9803, ERROR_SHOP_CLOSED),
            (9804, ERROR_PURCHASE_REQUIREMENTS),
        ] {
            assert_eq!(
                purchase(
                    &data,
                    &[],
                    &[(1, 100)],
                    &ShopState::default(),
                    commodity,
                    1,
                    NOW,
                    &closed
                )
                .result,
                expected
            );
        }
        assert_eq!(
            purchase(
                &data,
                &[],
                &[(1, 100)],
                &ShopState::default(),
                9805,
                1,
                NOW,
                &gates()
            )
            .result,
            ERROR_NOT_FOR_SALE
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn counters_reset_at_five_and_publish_only_current_positive_values() {
        let (root, data) = fixture();
        let mut shop = ShopState::default();
        shop.bought.insert(
            9801,
            Counter {
                count: 2,
                period: period(1, NOW - 86_400),
            },
        );
        let bought = current_bought(&data, &shop, 9801, NOW);
        assert_eq!(bought, 0);
        let sync = sync(&data, &shop, NOW, 7);
        assert_eq!(sync.version, 7);
        assert!(sync.sync_all_mark);
        assert_eq!(sync.shopping_cart_protocol_version, Some(0));
        assert!(sync.commodity_buy_times.is_empty());
        assert_eq!(period(1, 1_796_965_199), "20261210");
        assert_eq!(period(1, NOW), "20261211");
        assert_eq!(period_at(1, NOW, 8 * 3600), period(1, NOW + 8 * 3600));
        assert_eq!(period_at(1, NOW, -5 * 3600), period(1, NOW - 5 * 3600));
        assert_eq!(period(2, 1_609_502_400), "2020W53");
        assert_eq!(period(2, 1_609_752_000), "2021W01");
        assert_eq!(period(3, NOW), "202612");
        assert_eq!(period(4, NOW), "");
        assert_eq!(period(5, NOW), "S1");
        shop.bought.insert(
            9809,
            Counter {
                count: 1,
                period: String::new(),
            },
        );
        assert_eq!(current_bought(&data, &shop, 9809, NOW), 1);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn batch_results_are_per_line_and_empty_batch_is_parameter_error() {
        let (root, data) = fixture();
        let mut req = BatchBuyCommodityReq::default();
        req.items.push(BatchBuyCommodityItem {
            commodity_id: 9808,
            count: 1,
            price: 999,
        });
        req.items.push(BatchBuyCommodityItem {
            commodity_id: 9801,
            count: 1,
            price: 0,
        });
        let first = purchase(
            &data,
            &[],
            &[],
            &ShopState::default(),
            9808,
            1,
            NOW,
            &gates(),
        );
        let second = purchase(
            &data,
            &first.items,
            &first.currency,
            &first.shop,
            9801,
            1,
            NOW,
            &gates(),
        );
        assert_eq!(first.result, 0);
        assert_eq!(second.result, ERROR_CURRENCY_SHORT);
        let response = batch_response(&req, &[first, second]);
        assert_eq!(response.result, ERROR_CURRENCY_SHORT);
        assert_eq!(response.results.len(), 2);
        assert_eq!(response.results[0].result, 0);
        assert_eq!(response.results[1].result, ERROR_CURRENCY_SHORT);
        let empty = batch_response(&BatchBuyCommodityReq::default(), &[]);
        assert_eq!(empty.result, ERROR_PARAMETER);
        let _ = std::fs::remove_dir_all(root);
    }
}

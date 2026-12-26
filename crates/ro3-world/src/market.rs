//! Player trade house and stalls (`TradeService`, `StallsService`).

use prost::Message;
use ro3_data::{int, int_value, GameData};
use ro3_db::{ItemRow, MarketError, StallRow, TradeListing, TradePreferences};
use ro3_proto::romsg::{
    BuyTradeInfo, BuyTradeInfoEntity, BuyTradeInfoResponse, CAllItemInventoryInfoByItemId,
    CAllItemInventoryInfoByItemIdResponse, CCommodityInfo, CFindSpuRecentTransationPrice,
    CFindSpuRecentTransationPriceRequest, CFindSpuRecentTransationPriceResponse,
    CFindUserCreditScore, CFindUserCreditScoreRequest, CFindUserCreditScoreResponse,
    CPreTradeTopOrderDto, CPreTradeTopQueryPage, CPreTradeTopQueryRequest,
    CPreTradeTopQueryResponse, CPreTradeTopRequest, CPreTradeTopResponse,
    CQueryAllItemInventoryInfoByItemIdRequest, CQueryMultiProductByParamWithPageResp,
    CQueryMultiProductByParamWithPageRespData, CQueryPenaltyOrdersPage, CQueryPenaltyOrdersRequest,
    CQueryPenaltyOrdersResponse, CQueryPlayerBoothInfoResp, CQueryProductByParamWithPage,
    CQueryProductByParamWithPageResp, CQueryProductBySkuId, CQueryProductBySkuIdResp,
    CQuerySaleTradeInfoRequest, CRefundPreTradeTopDto, CRefundPreTradeTopRequest,
    CRefundPreTradeTopResponse, CSaleTradeInfo, CSaleTradeInfoEntity, CSaleTradeInfoResponse,
    CSearchTopPropsRequest, CSearchTopPropsResp, ChangeSkuPriceReq, ChangeSkuPriceResp,
    DbUserTradeInfoIncrement, FindItemPrice, FindItemPriceRequest, FindItemPriceResponse,
    ItemInventoryInfo, ItemInventoryInfoByItemId, ItemInventoryInfoByItemIdResponse, LongLongPair,
    PlayerStallsBuyItemReq, PlayerStallsBuyItemResp, PlayerStallsEndReq, PlayerStallsEndResp,
    PlayerStallsInfoReq, PlayerStallsInfoResp, PlayerStallsPutItemReq, PlayerStallsPutItemRsp,
    PlayerStallsQueryItemPriceReq, PlayerStallsQueryItemPriceResp, PlayerStallsRemoveItemReq,
    PlayerStallsRemoveItemRsp, PlayerStallsShareCheckReq, PlayerStallsShareCheckResp,
    PlayerStallsSyncBuyerStallsInfoReq, PlayerStallsSyncBuyerStallsInfoResp,
    PlayerStallsTopItemReq, PlayerStallsTopItemRsp, PlayerStallsUpdateItemPriceItemRsp,
    PlayerStallsUpdateItemPriceReq, PlayerStartStallsReq, PlayerStartStallsRsp,
    PlayerUpdateStallsNameReq, PlayerUpdateStallsNameResp, QueryBuyTradeInfoRequest,
    QueryItemInventoryInfoByItemIdRequest, QueryProductBySkuIdReq, RefreshTradeMarketReq,
    RefreshTradeMarketResp, SChangeSkuPriceResp, SQueryMultiProductByParamRequest,
    SQueryProductByParamRequest, StallsBaseInfo, StallsInfo, StallsItemInfo, StallsRecord,
    StallsSyncToBuyerInfo, TradeAttionReq, TradeAttionResp, TradeBuyItemsReq, TradeBuyItemsResp,
    TradeBuyNormalItemsReq, TradeBuyNormalItemsResp, TradeCareInfo, TradePutOffItemReq,
    TradePutOffItemResp, TradePutOnItemReq, TradePutOnItemResp, TradeUnLockCubeReq,
    TradeUnLockCubeResp,
};
use tracing::warn;

use crate::{LoopState, RoleInWorld};

pub const TRADE_SYNC: u32 = 5033;
pub const STALL_SYNC: u32 = 5058;
pub const QUERY_PRODUCT: u32 = 32602;
pub const QUERY_INVENTORY: u32 = 32603;
pub const FIND_PRICE: u32 = 32604;
pub const BUY_HISTORY: u32 = 32605;
pub const SALE_HISTORY: u32 = 32606;
pub const OWN_BOOTH: u32 = 32607;
pub const CREDIT: u32 = 32608;
pub const RECENT_PRICE: u32 = 32609;
pub const SEARCH: u32 = 32610;
pub const BUY_TOP: u32 = 32612;
pub const PUT_ON: u32 = 32613;
pub const UNLOCK_SLOT: u32 = 32614;
pub const PUT_OFF: u32 = 32615;
pub const FOLLOW: u32 = 32616;
pub const REFRESH: u32 = 32617;
pub const QUERY_SKUS: u32 = 32618;
pub const BUY_NORMAL: u32 = 32619;
pub const REPRICE: u32 = 32620;
pub const QUERY_ALL_INVENTORY: u32 = 32621;
pub const PENALTIES: u32 = 32623;
pub const MULTI_QUERY: u32 = 32625;
pub const PREORDER: u32 = 32626;
pub const QUERY_PREORDERS: u32 = 32628;
pub const REFUND_PREORDER: u32 = 32629;
pub const STALL_START: u32 = 33401;
pub const STALL_PUT: u32 = 33403;
pub const STALL_REMOVE: u32 = 33404;
pub const STALL_UPDATE: u32 = 33405;
pub const STALL_BUY: u32 = 33406;
pub const STALL_END: u32 = 33407;
pub const STALL_INFO: u32 = 33408;
pub const STALL_VIEW: u32 = 33409;
pub const STALL_RENAME: u32 = 33410;
pub const STALL_LEAVE: u32 = 33414;
pub const STALL_PRICES: u32 = 33415;
pub const STALL_TOP: u32 = 33417;
pub const STALL_SHARE: u32 = 33418;
const TRADE_FUNCTION: i64 = 2;
const STALL_FUNCTION: i64 = 3;
const TRADE_TAX_BASIS_POINTS: i64 = 900;

fn error_code(error: ro3_db::DbError) -> i32 {
    match error {
        ro3_db::DbError::Market(error) => error.code(),
        _ => 1972,
    }
}

fn integer(value: &str) -> i32 {
    value.parse().unwrap_or(0)
}

fn number(row: Option<&serde_json::Value>, field: &str, default: i64) -> i64 {
    row.and_then(|row| row.get(field))
        .and_then(int_value)
        .unwrap_or(default)
}

fn public_param(data: &GameData, name: &str, default: i64) -> i64 {
    data.table("PublicParamConfig")
        .values()
        .find_map(|row| row.get(name))
        .and_then(int_value)
        .unwrap_or(default)
}

fn values(row: &serde_json::Value, name: &str) -> Vec<i64> {
    row.get(name)
        .and_then(serde_json::Value::as_array)
        .map(|rows| rows.iter().filter_map(int_value).collect())
        .unwrap_or_default()
}

fn trade_config(data: &GameData, entry: i32) -> Option<&serde_json::Value> {
    let row = data.row("TradeConfig", i64::from(entry))?;
    (int(row, "_iTrade") == 1).then_some(row)
}

fn stall_config(data: &GameData, entry: i32) -> Option<&serde_json::Value> {
    let row = data.row("TradeConfig", i64::from(entry))?;
    (int(row, "_iTrade") == 2).then_some(row)
}

fn price_range(data: &GameData, row: &serde_json::Value) -> (i32, i32) {
    let base = int(row, "_iBasePrice").max(1) as i32;
    let range = values(row, "_kStableRange");
    let min = range.first().copied().unwrap_or(10).clamp(1, 1000);
    let max = range.get(1).copied().unwrap_or(min).clamp(min, 1000);
    let ceiling =
        public_param(data, "TradeLimitPrice", 999_999_999).clamp(1, i64::from(i32::MAX)) as i32;
    let min = ((i64::from(base) * min + 9) / 10).clamp(1, i64::from(ceiling)) as i32;
    let max = ((i64::from(base) * max) / 10).clamp(i64::from(min), i64::from(ceiling)) as i32;
    (min, max)
}

fn price_ladder(data: &GameData, row: &serde_json::Value) -> Vec<f64> {
    let (min, max) = price_range(data, row);
    let base = int(row, "_iBasePrice").max(1) as i32;
    let step = (i64::from(base) / 10).max(1);
    let mut ladder = (0..21)
        .map(|offset| i64::from(min) + offset * step)
        .filter(|price| *price <= i64::from(max))
        .collect::<Vec<_>>();
    if !ladder.contains(&i64::from(base)) && base >= min && base <= max {
        ladder.push(i64::from(base));
    }
    if !ladder.contains(&i64::from(max)) {
        ladder.push(i64::from(max));
    }
    ladder.sort_unstable();
    ladder.dedup();
    ladder.into_iter().map(|price| price as f64).collect()
}

fn stall_price_valid(_data: &GameData, row: &serde_json::Value, price: i32, currency: i32) -> bool {
    let range = values(row, "_kStableRange");
    let (min, max) = if int(row, "_iTradeType") == 1 || range.len() < 2 {
        (10, 10)
    } else {
        (range[0].clamp(1, 1000), range[1].clamp(range[0], 1000))
    };
    let base = int(row, "_iBasePrice").max(1);
    let low = (base * min + 5) / 10;
    let high = (base * max + 5) / 10;
    price > 0
        && price as i64 >= low
        && price as i64 <= high
        && currency == int(row, "_iMoney") as i32
}

fn listing_fee(data: &GameData, price: i32, quantity: i32, currency: i32) -> i64 {
    let row = data.table("PublicParamConfig").values().find(|row| {
        row.get("ShelvesTaxationZeny").is_some() || row.get("ShelvesTaxationMiao").is_some()
    });
    let (rate, interval) = match currency {
        1 => (
            number(row, "ShelvesTaxationMiao", 700),
            row.and_then(|row| row.get("ShelvesTaxationIntervalMiao"))
                .and_then(serde_json::Value::as_array)
                .map(|rows| rows.iter().filter_map(int_value).collect::<Vec<_>>())
                .unwrap_or_default(),
        ),
        2 => (
            number(row, "ShelvesTaxationZeny", 800),
            row.and_then(|row| row.get("ShelvesTaxationIntervalZeny"))
                .and_then(serde_json::Value::as_array)
                .map(|rows| rows.iter().filter_map(int_value).collect::<Vec<_>>())
                .unwrap_or_default(),
        ),
        _ => return -1,
    };
    if rate < 0 {
        return -1;
    }
    let raw = (price as i64 * quantity as i64 * rate + 9_999) / 10_000;
    let min = interval.first().copied().unwrap_or(0);
    let max = interval.get(1).copied().unwrap_or(i64::MAX);
    raw.clamp(min, max)
}

fn special_type(data: &GameData, item: &ItemRow) -> i32 {
    let kind = data
        .row("ItemConfig", i64::from(item.entry))
        .map_or(0, |row| int(row, "_iType"));
    match kind {
        5 | 7 => i32::from(item.attrs.get(&3).copied().unwrap_or(0) == 1) + 1,
        4 => i32::from(item.attrs.get(&530).copied().unwrap_or(0) == 1) + 3,
        _ => 0,
    }
}

fn transaction_item_error(data: &GameData, item: &ItemRow, now: i64) -> i32 {
    if item.grid != 0 {
        return MarketError::NotTradeable.code();
    }
    if item.is_locked {
        return MarketError::ItemLocked.code();
    }
    if item.bind_type == 1 || item.bind_type == 2 && item.bind_expire > now {
        return 734;
    }
    if item.attrs.get(&10001).copied().unwrap_or(0) > 0 {
        return MarketError::NotTradeable.code();
    }
    let Some(row) = data.row("ItemConfig", i64::from(item.entry)) else {
        return 151;
    };
    match int(row, "_iType") {
        4 if item.attrs.get(&501).copied().unwrap_or(0) > 0
            || item.attrs.get(&502).copied().unwrap_or(0) > 0 =>
        {
            718
        }
        8 if item.attrs.get(&1001).copied().unwrap_or(0) > 0
            || item.attrs.get(&1003).copied().unwrap_or(0) > 0 =>
        {
            719
        }
        5 if item.attrs.get(&3).copied().unwrap_or(0) > 0 => {
            let entries = item
                .attrs
                .iter()
                .filter(|(key, value)| (100..=119).contains(*key) && **value > 0)
                .count();
            let specials = item
                .attrs
                .iter()
                .filter(|(key, value)| (80..=89).contains(*key) && **value > 0)
                .count();
            if entries < 2 && specials < 1 {
                735
            } else {
                0
            }
        }
        7 if item.attrs.get(&3).copied().unwrap_or(0) > 0 => {
            let skills = (240..250)
                .map(|key| item.attrs.get(&key).copied().unwrap_or(0))
                .take_while(|skill| *skill > 0)
                .collect::<Vec<_>>();
            let talents = skills
                .iter()
                .filter(|skill| {
                    data.row("TotemSkillConfig", **skill)
                        .is_some_and(|row| int(row, "_bIsTalentSkill") == 1)
                })
                .count();
            let pairs = data
                .table("PublicParamConfig")
                .values()
                .find_map(|row| row.get("TotemIfGem"))
                .and_then(serde_json::Value::as_array);
            let rare = pairs.is_some_and(|pairs| {
                pairs.iter().any(|pair| {
                    pair.as_array().is_some_and(|pair| {
                        pair.len() == 2
                            && skills.len() as i64 >= pair[0].as_i64().unwrap_or(i64::MAX)
                            && talents as i64 >= pair[1].as_i64().unwrap_or(i64::MAX)
                    })
                })
            });
            if !rare && data.row("TradeConfig", i64::from(item.entry)).is_none() {
                735
            } else {
                0
            }
        }
        _ => 0,
    }
}

fn trade_page(
    data: &GameData,
    rows: &[TradeListing],
    page_no: i32,
    page_size: i32,
) -> CQueryProductByParamWithPage {
    let page_no = page_no.max(1);
    let page_size = page_size.clamp(1, 100);
    let start = ((page_no - 1) as usize).saturating_mul(page_size as usize);
    CQueryProductByParamWithPage {
        item_id: 0,
        is_publicity: false,
        page_no,
        page_size,
        total_count: rows.len() as i32,
        tax_rate: TRADE_TAX_BASIS_POINTS as f64 / 10_000.0,
        data_list: rows
            .iter()
            .skip(start)
            .take(page_size as usize)
            .map(|row| commodity(data, row))
            .collect(),
        ..Default::default()
    }
}

fn commodity(data: &GameData, listing: &TradeListing) -> CCommodityInfo {
    let config = data.row("TradeConfig", i64::from(listing.entry));
    CCommodityInfo {
        item_id: listing.entry.to_string(),
        item_level: 0,
        item_type: config.map_or(0, |row| int(row, "_iType") as i32),
        sku_id: listing.sku.clone(),
        spu_id: format!("spu-{}", listing.entry),
        spu_name: config
            .and_then(|row| row.get("_kSpuName"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .into(),
        quantity: i64::from(listing.quantity),
        sale_time: listing.created_ms / 1000,
        suspension_time: listing.expires_ms / 1000,
        put_on_sale_time: listing.created_ms / 1000,
        take_down_time: listing.expires_ms / 1000,
        publicity_time: listing.public_until_ms / 1000,
        user_role_id: listing.seller_id.to_string(),
        area_server_id: "1".into(),
        currency_type: listing.currency,
        item_price: listing.price as f64,
        status: 1,
        item_base_info: crate::item_base_info(data, &listing.item).encode_to_vec(),
        item_special_type: listing.special_type,
        base_sku_id: listing.sku.clone(),
        recommended_price: config
            .map_or(listing.price as f64, |row| price_range(data, row).0 as f64),
        ..Default::default()
    }
}

fn stall_base(row: &StallRow) -> StallsBaseInfo {
    StallsBaseInfo {
        stalls_title: row.title.clone(),
        stalls_id: row.owner_id,
        scene_id: 1,
        open_ts: row.open_time,
        scene_entry_id: row.scene_entry,
        scene_line_num: i64::from(row.line_number.max(1)),
        ..Default::default()
    }
}

fn stall_buyer_view(row: &StallRow, data: &GameData, line: i32) -> StallsSyncToBuyerInfo {
    StallsSyncToBuyerInfo {
        baseinfo: Some(StallsBaseInfo {
            scene_line_num: if line > 0 { i64::from(line) } else { 1 },
            ..stall_base(row)
        }),
        itembase: stall_view(row, data).itembase,
        timeout: row.expires,
        pos: Some(ro3_proto::romsg::Vec3 {
            x: row.x,
            y: row.y,
            z: row.z,
        }),
        avatarinfo: Some(ro3_proto::romsg::PlayerAvatarInfo {
            sendid: row.owner_id,
            sendername: row.owner_name.clone(),
            ..Default::default()
        }),
        scene_entry_id: row.scene_entry,
        scene_line_num: if line > 0 { line } else { 1 },
        b_end: row.ended,
        ..Default::default()
    }
}

fn stall_view(row: &StallRow, data: &GameData) -> StallsInfo {
    StallsInfo {
        baseinfo: Some(stall_base(row)),
        itembase: row
            .stock
            .iter()
            .map(|item| StallsItemInfo {
                stalls_item_id: item.id,
                itembase: Some(crate::item_base_info(data, &item.item)),
                price: item.price,
                pricetype: item.currency,
                ..Default::default()
            })
            .collect(),
        timeout: row.expires,
        pos: Some(ro3_proto::romsg::Vec3 {
            x: row.x,
            y: row.y,
            z: row.z,
        }),
        allgainmoney: row.gains.clone().into_iter().collect(),
        maxgrid: row.max_grid,
        record: row
            .records
            .iter()
            .map(|record| StallsRecord {
                item_entry_id: i64::from(record.item_entry),
                item_num: i64::from(record.quantity),
                buytime: record.bought_at,
                tradetax: record.tax,
                gainmoney: record.gain,
                buyerid: record.buyer_id,
                buyername: record.buyer_name.clone(),
                coin_entry_id: i64::from(record.currency),
                ..Default::default()
            })
            .collect(),
        b_end: row.ended,
        cur_tax: Some(LongLongPair {
            key: row.tax_basis_points,
            value: 0,
        }),
        ..Default::default()
    }
}

fn stall_increment(row: Option<&StallRow>) -> ro3_proto::romsg::DbStallsInfoIncrement {
    use ro3_proto::romsg::db_stalls_info_increment as increment;
    ro3_proto::romsg::DbStallsInfoIncrement {
        sync_all_mark: true,
        stalls_scene_id: Some(if row.is_some() { 1 } else { 0 }),
        stall_end_ts: Some(row.map_or(0, |row| row.expires)),
        need_notify: Some(false),
        week_money: Some(increment::WeekMoneyFieldIncrement {
            value: Some(increment::week_money_field_increment::Value::All(
                LongLongPair {
                    key: row.map_or(0, |row| row.week_start),
                    value: row.map_or(0, |row| row.week_money),
                },
            )),
        }),
        cur_tax: Some(increment::CurTaxFieldIncrement {
            value: Some(increment::cur_tax_field_increment::Value::All(
                LongLongPair {
                    key: row.map_or(0, |row| row.tax_basis_points),
                    value: 0,
                },
            )),
        }),
        ..Default::default()
    }
}

fn trade_increment(preferences: &TradePreferences, version: i64) -> DbUserTradeInfoIncrement {
    use ro3_proto::romsg::db_user_trade_info_increment as increment;
    DbUserTradeInfoIncrement {
        version,
        sync_all_mark: true,
        trade_times: preferences
            .trade_times
            .iter()
            .map(|(entry, count)| {
                (
                    *entry,
                    increment::TradeTimesFieldIncrement {
                        value: Some(increment::trade_times_field_increment::Value::All(*count)),
                    },
                )
            })
            .collect(),
        attention_item_types: preferences
            .attention_items
            .iter()
            .map(|(kind, items)| {
                (
                    *kind,
                    increment::AttentionItemTypesFieldIncrement {
                        value: Some(increment::attention_item_types_field_increment::Value::All(
                            TradeCareInfo {
                                item_id_list: items.clone().into_iter().collect(),
                            },
                        )),
                    },
                )
            })
            .collect(),
        attention_unique_items: preferences
            .attention_skus
            .iter()
            .map(|(sku, at)| {
                (
                    sku.clone(),
                    increment::AttentionUniqueItemsFieldIncrement {
                        value: Some(
                            increment::attention_unique_items_field_increment::Value::All(*at),
                        ),
                    },
                )
            })
            .collect(),
        last_refresh_time: Some(preferences.last_refresh_ms),
        stalls_num: Some(preferences.stalls_num),
        credit_point: Some(preferences.credit),
        last_client_refresh_time: Some(preferences.last_client_refresh_ms),
        ..Default::default()
    }
}

fn inventory_summaries(
    rows: &[TradeListing],
    requested: Vec<(i32, String)>,
    publicity: bool,
    special_type: i32,
    now: i64,
) -> ItemInventoryInfoByItemId {
    ItemInventoryInfoByItemId {
        item_inventory_infos: requested
            .into_iter()
            .map(|(entry, item_id)| {
                let matching = rows.iter().filter(|row| {
                    row.entry == entry
                        && row.expires_ms > now
                        && (publicity == (row.public_until_ms > now))
                        && (special_type == 0 || row.special_type == special_type)
                });
                let mut quantity = 0_i64;
                let mut min = f64::INFINITY;
                let mut max = 0.0_f64;
                for row in matching {
                    quantity = quantity.saturating_add(i64::from(row.quantity));
                    min = min.min(f64::from(row.price));
                    max = max.max(f64::from(row.price));
                }
                ItemInventoryInfo {
                    item_id,
                    inventory_quantity: quantity.clamp(0, i64::from(i32::MAX)) as i32,
                    min_price: if min.is_finite() { min } else { 0.0 },
                    max_price: max,
                    is_publicity: publicity,
                    item_special_type: special_type,
                    ..Default::default()
                }
            })
            .collect(),
    }
}

fn filter_values(value: &str) -> Vec<String> {
    if !value.starts_with('[') {
        return vec![value.to_owned()];
    }
    serde_json::from_str::<Vec<serde_json::Value>>(value)
        .map(|values| {
            values
                .into_iter()
                .filter_map(|value| match value {
                    serde_json::Value::String(text) => Some(text),
                    serde_json::Value::Number(number) => Some(number.to_string()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

#[allow(clippy::too_many_arguments)]
fn filter_row(
    data: &GameData,
    listing: &TradeListing,
    item_id: &str,
    special_type: i32,
    publicity: bool,
    role_id: &str,
    sku: &str,
    filters: &[ro3_proto::romsg::SFieldWhereFilter],
    now: i64,
) -> bool {
    if (integer(item_id) != 0 && listing.entry != integer(item_id))
        || (special_type != 0 && listing.special_type != special_type)
        || publicity != (listing.public_until_ms > now)
        || listing.expires_ms <= now
        || (!role_id.is_empty() && listing.seller_id.to_string() != role_id)
        || (!sku.is_empty() && listing.sku != sku)
    {
        return false;
    }
    filters.iter().all(|filter| {
        let candidate = match filter.field_name.as_str() {
            "item_id" => listing.entry.to_string(),
            "item_type" => data
                .row("TradeConfig", i64::from(listing.entry))
                .map_or_else(String::new, |row| int(row, "_iType").to_string()),
            "sku_id" => listing.sku.clone(),
            "spu_id" => format!("spu-{}", listing.entry),
            "item_price" => listing.price.to_string(),
            "currency_type" => listing.currency.to_string(),
            _ => String::new(),
        };
        if candidate.is_empty() {
            return false;
        }
        let values = filter_values(&filter.logical_value);
        match filter.logical_operator.as_str() {
            "in" | "=" => values
                .iter()
                .any(|value| value.eq_ignore_ascii_case(&candidate)),
            ">=" | "<=" => candidate
                .parse::<f64>()
                .ok()
                .zip(filter.logical_value.parse::<f64>().ok())
                .is_some_and(|(actual, wanted)| {
                    if filter.logical_operator == ">=" {
                        actual >= wanted
                    } else {
                        actual <= wanted
                    }
                }),
            _ => false,
        }
    })
}

fn credibility_tier(data: &GameData, score: i32) -> i32 {
    let mut tier = 1;
    let mut top = 0;
    for (key, row) in data.table("TradeCredibilityConfig") {
        let range = values(row, "_kCredibilityScores");
        if range.len() != 2 {
            continue;
        }
        if i64::from(score) >= range[0] && i64::from(score) <= range[1] {
            return key.parse().unwrap_or(1);
        }
        if range[1] > top {
            top = range[1];
            if score as i64 > range[1] {
                tier = key.parse().unwrap_or(1);
            }
        }
    }
    tier
}

fn preorder_wire(data: &GameData, order: &ro3_db::TradePreorder) -> CPreTradeTopOrderDto {
    CPreTradeTopOrderDto {
        pre_trade_id: order.id.clone(),
        user_role_id: order.buyer_id.to_string(),
        item_id: order.entry.to_string(),
        sku_id: order.sku.clone(),
        quantity: order.quantity,
        status: order.status,
        create_time: order.created_ms,
        sale_begin_time: (order.sale_begin_ms + 999) / 1000,
        price: i64::from(order.price),
        item_base_info: crate::item_base_info(data, &order.item).encode_to_vec(),
        ..Default::default()
    }
}

impl LoopState {
    pub(crate) fn stall_actor_uid(&self, row: &StallRow) -> i64 {
        7_000_000_000_000_i64.saturating_add(row.owner_id)
    }

    pub(crate) fn stall_actor_entity(&self, row: &StallRow) -> ro3_proto::romsg::EntityBase {
        let data = self.world_data.data();
        ro3_proto::romsg::EntityBase {
            uuid: self.stall_actor_uid(row) as u64,
            entity_template_id: public_param(data, "StallsModelId", 25_000_002) as u64,
            entity_type: 9,
            name: row.title.clone(),
            state: ro3_proto::romsg::EntityState::Alive as i32,
            face: row.face,
            stalls_info: Some(ro3_proto::romsg::NpcStallsData {
                carrer: i64::from(row.career),
                stalls_id: row.owner_id,
                sex: row.sex,
                level: row.level,
                cur_use_appearances: row.appearances.clone().into_iter().collect(),
                ..Default::default()
            }),
            movement_info: Some(ro3_proto::romsg::MovementInfo {
                pos: Some(ro3_proto::romsg::Vec3 {
                    x: row.x,
                    y: row.y,
                    z: row.z,
                }),
                face: row.face,
                move_type: ro3_proto::romsg::MovementType::MoveTypeNone as i32,
                ..Default::default()
            }),
            notify_type: ro3_proto::romsg::entity_base::NotifyType::All as i32,
            ..Default::default()
        }
    }

    fn role_and_market_gate(&self, session_id: u64, stall: bool) -> Option<(RoleInWorld, i32)> {
        let role = self.sessions.get(&session_id)?.role.clone()?;
        let function = if stall {
            STALL_FUNCTION
        } else {
            TRADE_FUNCTION
        };
        if !self.role_function_open(&role, function) {
            return Some((role, crate::ERROR_FEATURE_UNAVAILABLE));
        }
        if role.dead || role.scene_loading {
            return Some((role, crate::ERROR_PARAMETER));
        }
        if stall && role.instance_id != 0 {
            return Some((role, crate::ERROR_PARAMETER));
        }
        Some((role, 0))
    }

    async fn preferences(&self, role_id: i64) -> TradePreferences {
        match self.market.preferences(role_id).await {
            Ok(mut preferences) => {
                if preferences.stalls_num == 0 {
                    preferences.stalls_num = 6;
                }
                if preferences.credit == 0 {
                    preferences.credit = 1000;
                }
                preferences
            }
            Err(error) => {
                warn!(role_id, %error, "trade preferences unavailable");
                TradePreferences {
                    stalls_num: 6,
                    credit: 1000,
                    ..Default::default()
                }
            }
        }
    }

    pub(crate) async fn market_login_sync(&mut self, session_id: u64) {
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.clone())
        else {
            return;
        };
        let preferences = self.preferences(role.row.id).await;
        let version = self.next_sync_version(session_id, TRADE_SYNC);
        self.send_game(
            session_id,
            TRADE_SYNC,
            &trade_increment(&preferences, version),
        );
        let stall = self.market.stall(role.row.id).await.ok().flatten();
        self.send_game(session_id, STALL_SYNC, &stall_increment(stall.as_ref()));
    }

    pub(crate) async fn tick_market(&mut self) {
        let now = crate::now_ms();
        if now < self.next_market_tick_ms {
            return;
        }
        self.next_market_tick_ms = now.saturating_add(5_000);
        if let Err(error) = self.market.expire(now as i64).await {
            warn!(%error, "trade listing expiry failed");
        }
        if let Err(error) = self.market.expire_stalls(crate::now_secs() as i64).await {
            warn!(%error, "stall expiry failed");
        }
        if let Err(error) = self.market.settle_preorders(now as i64).await {
            warn!(%error, "trade preorder settlement failed");
        }
        self.refresh_stalls().await;
    }

    pub(crate) async fn refresh_stalls(&mut self) {
        let rows = self.market.active_stalls().await.unwrap_or_default();
        let previous = self.stalls.clone();
        self.stalls = rows.into_iter().map(|row| (row.owner_id, row)).collect();
        let changed = previous.len() != self.stalls.len()
            || previous
                .iter()
                .any(|(id, row)| self.stalls.get(id) != Some(row));
        if changed {
            self.sync_all_aoi();
            let sessions = self.sessions.keys().copied().collect::<Vec<_>>();
            for session_id in sessions {
                let viewed = self.viewed_stalls.get(&session_id).copied().unwrap_or(0);
                if viewed == 0 {
                    continue;
                }
                if let Some(row) = self.stalls.get(&viewed) {
                    self.send_game(
                        session_id,
                        33413,
                        &ro3_proto::romsg::PlayerStallsSyncBuyerStallsInfoNtf {
                            info: Some(stall_buyer_view(row, self.world_data.data(), 1)),
                        },
                    );
                } else if let Some(row) = previous.get(&viewed) {
                    self.send_game(
                        session_id,
                        33413,
                        &ro3_proto::romsg::PlayerStallsSyncBuyerStallsInfoNtf {
                            info: Some(stall_buyer_view(row, self.world_data.data(), 1)),
                        },
                    );
                    self.viewed_stalls.remove(&session_id);
                }
            }
        }
    }

    async fn publish_stall(&mut self, session_id: u64, row: &StallRow) {
        self.stalls.insert(row.owner_id, row.clone());
        self.sync_all_aoi();
        self.send_game(session_id, STALL_SYNC, &stall_increment(Some(row)));
        self.send_game(
            session_id,
            33411,
            &ro3_proto::romsg::PlayerStallsChangeNtf {
                last_alive_time: crate::now_secs() as i64,
                info: Some(stall_view(row, self.world_data.data())),
            },
        );
        if row.ended {
            self.send_game(
                session_id,
                33416,
                &ro3_proto::romsg::EndStallsInfoNtf {
                    info: Some(stall_view(row, self.world_data.data())),
                },
            );
        }
    }

    async fn trade_list(&mut self, session_id: u64, body: &[u8]) {
        let Ok(request) = TradePutOnItemReq::decode(body) else {
            return;
        };
        let Some((role, gate)) = self.role_and_market_gate(session_id, false) else {
            return;
        };
        if gate != 0 {
            self.send_game(
                session_id,
                PUT_ON,
                &TradePutOnItemResp {
                    result: gate,
                    ..Default::default()
                },
            );
            return;
        }
        let data = self.world_data.data().clone();
        let Some(item) = role
            .items
            .iter()
            .find(|item| item.guid == request.item_guid)
            .filter(|item| {
                trade_config(&data, item.entry).is_some()
                    && transaction_item_error(&data, item, crate::now_secs() as i64) == 0
            })
        else {
            self.send_game(
                session_id,
                PUT_ON,
                &TradePutOnItemResp {
                    result: MarketError::NotTradeable.code(),
                    ..Default::default()
                },
            );
            return;
        };
        let Some(config) = trade_config(&data, item.entry) else {
            return;
        };
        if request.currency_type != int(config, "_iMoney") as i32 {
            self.send_game(
                session_id,
                PUT_ON,
                &TradePutOnItemResp {
                    result: MarketError::Parameter.code(),
                    ..Default::default()
                },
            );
            return;
        }
        let preferences = self.preferences(role.row.id).await;
        let now = crate::now_ms() as i64;
        let top = int(config, "_iTradeType") == 1;
        let show_hours = public_param(
            &data,
            if top {
                "TradeListingsTopShowTime"
            } else {
                "TradeListingsGeneralShowTime"
            },
            if top { 168 } else { 24 },
        )
        .max(1);
        let special = special_type(
            &data,
            role.items
                .iter()
                .find(|item| item.guid == request.item_guid)
                .unwrap(),
        );
        let hide_seconds = data
            .table("TradeItemHideTime")
            .values()
            .map(|row| int(row, "_kHideTimeMin"))
            .min()
            .unwrap_or(1800)
            .max(0);
        let public_until = if top || special == 2 {
            now.saturating_add(hide_seconds * 1000)
        } else {
            0
        };
        let fee = listing_fee(
            &data,
            request.item_price,
            request.quantity,
            request.currency_type,
        );
        let result = self
            .market
            .list(ro3_db::TradeListRequest {
                role_id: role.row.id,
                item_guid: request.item_guid,
                price: request.item_price,
                currency: request.currency_type,
                quantity: request.quantity,
                min_price: price_range(&data, config).0,
                max_price: price_range(&data, config).1,
                quantity_limit: int(config, "_iShelveLimit")
                    .min(int(config, "_iTradeStackMaxNum"))
                    .max(1) as i32,
                slots: preferences.stalls_num,
                fee,
                now_ms: now,
                expires_ms: now.saturating_add(show_hours * 3_600_000),
                public_until_ms: public_until,
                special_type: special,
            })
            .await;
        match result {
            Ok(result) => {
                if let Some(role) = self
                    .sessions
                    .get_mut(&session_id)
                    .and_then(|session| session.role.as_mut())
                {
                    role.items = result.items;
                    role.currency = result.currency;
                }
                self.send_items_sync(session_id).await;
                let listings = self
                    .market
                    .seller_listings(role.row.id)
                    .await
                    .unwrap_or_default();
                {
                    self.send_game(
                        session_id,
                        PUT_ON,
                        &TradePutOnItemResp {
                            result: 0,
                            tax: fee.max(0) as f64,
                            item_id: result.listing.entry,
                            booth_infos: listings
                                .iter()
                                .map(|listing| commodity(&data, listing))
                                .collect(),
                        },
                    );
                }
            }
            Err(error) => {
                self.send_game(
                    session_id,
                    PUT_ON,
                    &TradePutOnItemResp {
                        result: error_code(error),
                        ..Default::default()
                    },
                );
            }
        }
    }

    async fn trade_buy(&mut self, session_id: u64, body: &[u8], premium: bool) {
        let request = if premium {
            TradeBuyItemsReq::decode(body).map(|request| {
                (
                    request.item_id,
                    request.spu_id,
                    request.sku_id,
                    request.total_quantity,
                    request.price,
                    request.total_price,
                )
            })
        } else {
            TradeBuyNormalItemsReq::decode(body).map(|request| {
                (
                    request.item_id,
                    request.spu_id,
                    String::new(),
                    request.total_quantity,
                    request.price,
                    request.total_price,
                )
            })
        };
        let Ok((entry, spu, sku, quantity, quote, total)) = request else {
            return;
        };
        let Some((role, gate)) = self.role_and_market_gate(session_id, false) else {
            return;
        };
        let data = self.world_data.data().clone();
        let Some(config) = trade_config(&data, entry) else {
            let code = MarketError::NotTradeable.code();
            if premium {
                self.send_game(session_id, BUY_TOP, &TradeBuyItemsResp { result: code });
            } else {
                self.send_game(
                    session_id,
                    BUY_NORMAL,
                    &TradeBuyNormalItemsResp { result: code },
                );
            }
            return;
        };
        if gate != 0
            || (premium && sku.is_empty())
            || (!premium && spu.is_empty())
            || (int(config, "_iTradeType") == 1 && !premium)
            || quantity > int(config, "_iBuyLimit") as i32
        {
            let code = if gate == 0 {
                MarketError::Parameter.code()
            } else {
                gate
            };
            if premium {
                self.send_game(session_id, BUY_TOP, &TradeBuyItemsResp { result: code });
            } else {
                self.send_game(
                    session_id,
                    BUY_NORMAL,
                    &TradeBuyNormalItemsResp { result: code },
                );
            }
            return;
        }
        let rows = self.market.listings(Some(entry)).await.unwrap_or_default();
        let candidates = rows
            .iter()
            .filter(|row| {
                row.seller_id != role.row.id
                    && row.price == quote
                    && row.expires_ms > crate::now_ms() as i64
                    && if premium {
                        row.sku == sku
                            && (int(config, "_iTradeType") == 1
                                || row.special_type == 2
                                || row.special_type == 4)
                    } else {
                        format!("spu-{}", row.entry) == spu
                            && row.special_type != 2
                            && row.special_type != 4
                    }
            })
            .collect::<Vec<_>>();
        if candidates.is_empty()
            || candidates
                .iter()
                .all(|row| row.public_until_ms > crate::now_ms() as i64)
            || candidates
                .iter()
                .map(|row| row.currency)
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                > 1
        {
            let code = if candidates.is_empty() {
                MarketError::Gone.code()
            } else if candidates
                .iter()
                .all(|row| row.public_until_ms > crate::now_ms() as i64)
            {
                MarketError::Publicity.code()
            } else {
                MarketError::Parameter.code()
            };
            if premium {
                self.send_game(session_id, BUY_TOP, &TradeBuyItemsResp { result: code });
            } else {
                self.send_game(
                    session_id,
                    BUY_NORMAL,
                    &TradeBuyNormalItemsResp { result: code },
                );
            }
            return;
        }
        let currency = rows
            .iter()
            .find(|row| (!premium || row.sku == sku) && row.price == quote)
            .map(|row| row.currency)
            .unwrap_or(int(config, "_iMoney") as i32);
        let result = self
            .market
            .buy(ro3_db::TradeBuyRequest {
                buyer_id: role.row.id,
                entry,
                quantity,
                quote,
                total: i64::from(total),
                currency,
                sku: (!sku.is_empty()).then_some(sku),
                premium,
                fee_basis_points: trade_fee_basis_points(&data, currency),
                now_ms: crate::now_ms() as i64,
            })
            .await;
        let code = match result {
            Ok(_) => 0,
            Err(error) => error_code(error),
        };
        if code == 0 {
            let currency = self
                .roles
                .load_currency(role.row.id)
                .await
                .unwrap_or_default();
            if let Some(role) = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())
            {
                role.currency = currency;
            }
            self.send_items_sync(session_id).await;
        }
        if premium {
            self.send_game(session_id, BUY_TOP, &TradeBuyItemsResp { result: code });
        } else {
            self.send_game(
                session_id,
                BUY_NORMAL,
                &TradeBuyNormalItemsResp { result: code },
            );
        }
    }

    async fn trade_query(&mut self, session_id: u64, body: &[u8]) {
        let Ok(request) = SQueryProductByParamRequest::decode(body) else {
            return;
        };
        let Some((_role, gate)) = self.role_and_market_gate(session_id, false) else {
            return;
        };
        if gate != 0 {
            return;
        }
        let now = crate::now_ms() as i64;
        let mut rows = self.market.listings(None).await.unwrap_or_default();
        rows.retain(|row| {
            (integer(&request.item_id) == 0 || row.entry == integer(&request.item_id))
                && (request.is_publicity == (row.public_until_ms > 0 && row.public_until_ms > now))
                && row.expires_ms > now
                && (request.user_role_id.is_empty()
                    || row.seller_id.to_string() == request.user_role_id)
                && (request.share_sku_id.is_empty() || row.sku == request.share_sku_id)
                && (request.item_special_type == 0 || row.special_type == request.item_special_type)
        });
        let descending = request
            .sort_filed
            .get("item_price")
            .is_some_and(|value| value == "Desc");
        rows.sort_by(|left, right| {
            let order = if descending {
                right.price.cmp(&left.price)
            } else {
                left.price.cmp(&right.price)
            };
            order
                .then(left.created_ms.cmp(&right.created_ms))
                .then(left.sku.cmp(&right.sku))
        });
        let page = trade_page(
            self.world_data.data(),
            &rows,
            request.page_no,
            request.page_size,
        );
        self.send_game(
            session_id,
            QUERY_PRODUCT,
            &CQueryProductByParamWithPageResp {
                data: Some(page),
                ..Default::default()
            },
        );
    }

    async fn trade_inventory(&mut self, session_id: u64, body: &[u8]) {
        let Ok(request) = QueryItemInventoryInfoByItemIdRequest::decode(body) else {
            return;
        };
        let Some((_, gate)) = self.role_and_market_gate(session_id, false) else {
            return;
        };
        if gate != 0 {
            return;
        }
        let now = crate::now_ms() as i64;
        let rows = self.market.listings(None).await.unwrap_or_default();
        let result = inventory_summaries(
            &rows,
            request
                .item_ids
                .iter()
                .map(|id| (integer(id), id.clone()))
                .collect(),
            request.is_publicity,
            request.item_special_type,
            now,
        );
        self.send_game(
            session_id,
            QUERY_INVENTORY,
            &ItemInventoryInfoByItemIdResponse {
                data: Some(result),
                ..Default::default()
            },
        );
    }

    async fn trade_all_inventory(&mut self, session_id: u64, body: &[u8]) {
        let Ok(request) = CQueryAllItemInventoryInfoByItemIdRequest::decode(body) else {
            return;
        };
        let Some((_, gate)) = self.role_and_market_gate(session_id, false) else {
            return;
        };
        if gate != 0 {
            return;
        }
        let now = crate::now_ms() as i64;
        let rows = self.market.listings(None).await.unwrap_or_default();
        let summarize =
            |groups: std::collections::HashMap<i32, ro3_proto::romsg::TradeSpecialTypeInfo>| {
                groups
                    .into_iter()
                    .map(|(special, group)| {
                        (
                            special,
                            inventory_summaries(
                                &rows,
                                group
                                    .itemid
                                    .iter()
                                    .map(|id| (integer(id), id.clone()))
                                    .collect(),
                                true,
                                special,
                                now,
                            ),
                        )
                    })
                    .collect()
            };
        self.send_game(
            session_id,
            QUERY_ALL_INVENTORY,
            &CAllItemInventoryInfoByItemIdResponse {
                data: Some(CAllItemInventoryInfoByItemId {
                    item_info: summarize(request.item_info),
                    publicity_item_info: summarize(request.publicity_item_info),
                }),
                ..Default::default()
            },
        );
    }

    async fn trade_price(&mut self, session_id: u64, body: &[u8]) {
        let Ok(request) = FindItemPriceRequest::decode(body) else {
            return;
        };
        let Some((_, gate)) = self.role_and_market_gate(session_id, false) else {
            return;
        };
        if gate != 0 {
            return;
        }
        let data = self.world_data.data().clone();
        let Some(row) = trade_config(&data, integer(&request.item_id)) else {
            let code = MarketError::NotTradeable.code();
            self.send_game(
                session_id,
                FIND_PRICE,
                &FindItemPriceResponse {
                    code,
                    errno: code,
                    errmsg: "Item cannot be traded".into(),
                    ..Default::default()
                },
            );
            return;
        };
        let (min, max) = price_range(&data, row);
        let entry = integer(&request.item_id);
        self.send_game(
            session_id,
            FIND_PRICE,
            &FindItemPriceResponse {
                data: Some(FindItemPrice {
                    item_id: request.item_id.clone(),
                    spu_id: if request.spu_id.is_empty() {
                        format!("spu-{entry}")
                    } else {
                        request.spu_id
                    },
                    item_ext_info: request.item_ext_info,
                    min_price: min as f64,
                    max_price: max as f64,
                    recommended_price: int(row, "_iBasePrice").max(1) as f64,
                    price_ladder: price_ladder(&data, row),
                    ..Default::default()
                }),
                ..Default::default()
            },
        );
    }

    async fn trade_credit(&mut self, session_id: u64, body: &[u8]) {
        let Ok(request) = CFindUserCreditScoreRequest::decode(body) else {
            return;
        };
        let Some((role, gate)) = self.role_and_market_gate(session_id, false) else {
            return;
        };
        if gate != 0 {
            return;
        }
        let requested = request.user_role_id.parse::<i64>().unwrap_or(0);
        let role_id = if requested > 0 {
            requested
        } else {
            role.row.id
        };
        let preferences = self.preferences(role_id).await;
        self.send_game(
            session_id,
            CREDIT,
            &CFindUserCreditScoreResponse {
                data: Some(CFindUserCreditScore {
                    user_role_id: role_id.to_string(),
                    user_credit_score: preferences.credit,
                    user_credit_score_rate: credibility_tier(
                        self.world_data.data(),
                        preferences.credit,
                    ),
                    low_credit_score_threshold: public_param(
                        self.world_data.data(),
                        "TradeCreditMin",
                        0,
                    ) as i32,
                    credit_score_ratio: 0,
                    ..Default::default()
                }),
                query_reason: request.query_reason,
                ..Default::default()
            },
        );
    }

    async fn trade_recent(&mut self, session_id: u64, body: &[u8]) {
        let Ok(request) = CFindSpuRecentTransationPriceRequest::decode(body) else {
            return;
        };
        let Some((_, gate)) = self.role_and_market_gate(session_id, false) else {
            return;
        };
        if gate != 0 {
            return;
        }
        let entry = integer(&request.item_id);
        let rows = self
            .market
            .history_for_entry(entry)
            .await
            .unwrap_or_default();
        let mut prices = rows
            .iter()
            .map(|row| row.unit_price as f64)
            .collect::<Vec<_>>();
        prices.sort_by(f64::total_cmp);
        let recent = rows
            .iter()
            .take(20)
            .rev()
            .map(|row| row.unit_price as f64)
            .collect::<Vec<_>>();
        self.send_game(
            session_id,
            RECENT_PRICE,
            &CFindSpuRecentTransationPriceResponse {
                data: Some(CFindSpuRecentTransationPrice {
                    spu_id: format!("spu-{entry}"),
                    min_price: prices.first().copied().unwrap_or(0.0),
                    max_price: prices.last().copied().unwrap_or(0.0),
                    avg_price: if prices.is_empty() {
                        0.0
                    } else {
                        prices.iter().sum::<f64>() / prices.len() as f64
                    },
                    point_price: recent,
                }),
                ..Default::default()
            },
        );
    }

    async fn trade_skus(&mut self, session_id: u64, body: &[u8]) {
        let Ok(request) = QueryProductBySkuIdReq::decode(body) else {
            return;
        };
        let Some((_, gate)) = self.role_and_market_gate(session_id, false) else {
            return;
        };
        if gate != 0 {
            return;
        }
        let rows = self.market.listings(None).await.unwrap_or_default();
        self.send_game(
            session_id,
            QUERY_SKUS,
            &CQueryProductBySkuIdResp {
                data: Some(CQueryProductBySkuId {
                    commodity_infos: rows
                        .iter()
                        .filter(|row| request.sku_ids.contains(&row.sku))
                        .map(|row| commodity(self.world_data.data(), row))
                        .collect(),
                }),
                ..Default::default()
            },
        );
    }

    async fn trade_search(&mut self, session_id: u64, body: &[u8]) {
        let Ok(request) = CSearchTopPropsRequest::decode(body) else {
            return;
        };
        let Some((_, gate)) = self.role_and_market_gate(session_id, false) else {
            return;
        };
        if gate != 0 {
            return;
        };
        let now = crate::now_ms() as i64;
        let mut rows = self.market.listings(None).await.unwrap_or_default();
        rows.retain(|row| {
            filter_row(
                self.world_data.data(),
                row,
                &request.item_id,
                0,
                request.is_publicity,
                &request.user_role_id,
                "",
                &request.where_filed,
                now,
            )
        });
        rows.sort_by(|left, right| {
            left.price
                .cmp(&right.price)
                .then(left.created_ms.cmp(&right.created_ms))
                .then(left.sku.cmp(&right.sku))
        });
        self.send_game(
            session_id,
            SEARCH,
            &CSearchTopPropsResp {
                data: Some(trade_page(
                    self.world_data.data(),
                    &rows,
                    request.page_no,
                    request.page_size,
                )),
                ..Default::default()
            },
        );
    }

    async fn trade_multi(&mut self, session_id: u64, body: &[u8]) {
        let Ok(request) = SQueryMultiProductByParamRequest::decode(body) else {
            return;
        };
        let Some((_, gate)) = self.role_and_market_gate(session_id, false) else {
            return;
        };
        if gate != 0 {
            return;
        }
        let now = crate::now_ms() as i64;
        let rows = self.market.listings(None).await.unwrap_or_default();
        let mut pages = Vec::new();
        for query in request.items.iter().take(1024) {
            let mut filtered = rows
                .iter()
                .filter(|row| {
                    filter_row(
                        self.world_data.data(),
                        row,
                        &query.item_id,
                        query.item_special_type,
                        query.is_publicity,
                        &query.user_role_id,
                        &query.share_sku_id,
                        &query.where_filed,
                        now,
                    )
                })
                .cloned()
                .collect::<Vec<_>>();
            let descending = query
                .sort_filed
                .get("item_price")
                .is_some_and(|value| value == "Desc");
            filtered.sort_by(|left, right| {
                if descending {
                    right.price.cmp(&left.price)
                } else {
                    left.price.cmp(&right.price)
                }
                .then(left.created_ms.cmp(&right.created_ms))
                .then(left.sku.cmp(&right.sku))
            });
            pages.push(trade_page(
                self.world_data.data(),
                &filtered,
                query.page_no,
                query.page_size,
            ));
        }
        self.send_game(
            session_id,
            MULTI_QUERY,
            &CQueryMultiProductByParamWithPageResp {
                data: Some(CQueryMultiProductByParamWithPageRespData { items: pages }),
                ..Default::default()
            },
        );
    }

    async fn trade_penalties(&mut self, session_id: u64, body: &[u8]) {
        let Ok(request) = CQueryPenaltyOrdersRequest::decode(body) else {
            return;
        };
        let Some((_, gate)) = self.role_and_market_gate(session_id, false) else {
            return;
        };
        if gate != 0 {
            return;
        }
        self.send_game(
            session_id,
            PENALTIES,
            &CQueryPenaltyOrdersResponse {
                data: Some(CQueryPenaltyOrdersPage {
                    page_no: request.page_no.max(1),
                    total_count: 0,
                    ..Default::default()
                }),
                ..Default::default()
            },
        );
    }

    async fn trade_unlock(&mut self, session_id: u64, body: &[u8]) {
        let Ok(request) = TradeUnLockCubeReq::decode(body) else {
            return;
        };
        let _ = request;
        let Some((role, gate)) = self.role_and_market_gate(session_id, false) else {
            return;
        };
        if gate != 0 {
            self.send_game(
                session_id,
                UNLOCK_SLOT,
                &TradeUnLockCubeResp { result: gate },
            );
            return;
        }
        let preferences = self.preferences(role.row.id).await;
        let place = preferences.stalls_num.saturating_add(1);
        let spend = self
            .world_data
            .data()
            .row("TradeConfigUnlockPlace", i64::from(place))
            .and_then(|row| row.get("_kSpend"))
            .and_then(serde_json::Value::as_array)
            .map(|values| {
                (
                    values.first().and_then(int_value).unwrap_or(0),
                    values.get(1).and_then(int_value).unwrap_or(0),
                )
            })
            .unwrap_or((0, 0));
        if self
            .world_data
            .data()
            .row("TradeConfigUnlockPlace", i64::from(place))
            .is_none()
        {
            self.send_game(
                session_id,
                UNLOCK_SLOT,
                &TradeUnLockCubeResp {
                    result: MarketError::Space.code(),
                },
            );
            return;
        }
        let mut next = preferences;
        next.stalls_num = place;
        match self
            .market
            .save_preferences_and_debit(role.row.id, next.clone(), spend.0 as i32, spend.1)
            .await
        {
            Ok(currency) => {
                if let Some(role) = self
                    .sessions
                    .get_mut(&session_id)
                    .and_then(|session| session.role.as_mut())
                {
                    role.currency = currency;
                }
                let version = self.next_sync_version(session_id, TRADE_SYNC);
                self.send_game(session_id, TRADE_SYNC, &trade_increment(&next, version));
                self.send_game(session_id, UNLOCK_SLOT, &TradeUnLockCubeResp { result: 0 });
            }
            Err(error) => {
                self.send_game(
                    session_id,
                    UNLOCK_SLOT,
                    &TradeUnLockCubeResp {
                        result: error_code(error),
                    },
                );
            }
        }
    }

    async fn trade_preorder(&mut self, session_id: u64, body: &[u8]) {
        let Ok(request) = CPreTradeTopRequest::decode(body) else {
            return;
        };
        let Some((role, gate)) = self.role_and_market_gate(session_id, false) else {
            return;
        };
        if gate != 0 {
            self.send_game(session_id, PREORDER, &CPreTradeTopResponse { result: gate });
            return;
        }
        if request.total_quantity <= 0
            || request.price <= 0
            || i64::from(request.price) * i64::from(request.total_quantity)
                != i64::from(request.total_price)
            || request.spu_id != format!("spu-{}", request.item_id)
        {
            self.send_game(
                session_id,
                PREORDER,
                &CPreTradeTopResponse {
                    result: MarketError::Parameter.code(),
                },
            );
            return;
        }
        let rows = self
            .market
            .listings(Some(request.item_id))
            .await
            .unwrap_or_default();
        let currency = rows
            .iter()
            .find(|row| row.sku == request.sku_id)
            .map(|row| row.currency);
        let Some(currency) = currency else {
            self.send_game(
                session_id,
                PREORDER,
                &CPreTradeTopResponse {
                    result: MarketError::Gone.code(),
                },
            );
            return;
        };
        let limit = public_param(self.world_data.data(), "TradePreMaxNum", 30)
            .clamp(1, i32::MAX as i64) as i32;
        let data = self.world_data.data();
        let buy_limit = int(
            data.row("TradeConfig", i64::from(request.item_id))
                .unwrap_or(&serde_json::Value::Null),
            "_iBuyLimit",
        )
        .clamp(1, i32::MAX as i64) as i32;
        let result = self
            .market
            .reserve_preorder(ro3_db::TradePreorderRequest {
                buyer_id: role.row.id,
                entry: request.item_id,
                sku: request.sku_id,
                quantity: request.total_quantity,
                price: request.price,
                currency,
                now_ms: crate::now_ms() as i64,
                limit,
                buy_limit,
            })
            .await;
        let code = match result {
            Ok(order) => {
                if let Some(role) = self
                    .sessions
                    .get_mut(&session_id)
                    .and_then(|session| session.role.as_mut())
                {
                    role.currency = self
                        .roles
                        .load_currency(role.row.id)
                        .await
                        .unwrap_or_default();
                }
                self.send_items_sync(session_id).await;
                let sale_time = rows
                    .iter()
                    .find(|row| row.sku == order.sku)
                    .map(|row| (row.public_until_ms + 999) / 1000)
                    .unwrap_or(0);
                self.send_game(
                    session_id,
                    32622,
                    &ro3_proto::romsg::SkuQueueNtf {
                        item_id: order.entry,
                        price: order.price,
                        quantity: order.quantity,
                        sale_time,
                        sku_id: order.sku,
                    },
                );
                0
            }
            Err(error) => error_code(error),
        };
        self.send_game(session_id, PREORDER, &CPreTradeTopResponse { result: code });
    }

    async fn trade_preorders(&mut self, session_id: u64, body: &[u8]) {
        let Ok(request) = CPreTradeTopQueryRequest::decode(body) else {
            return;
        };
        let Some((role, gate)) = self.role_and_market_gate(session_id, false) else {
            return;
        };
        if gate != 0 {
            return;
        }
        let rows = self.market.preorders(role.row.id).await.unwrap_or_default();
        let page_no = request.page_no.max(1);
        let page_size = request.page_size.clamp(1, 100);
        let start = ((page_no - 1) as usize).saturating_mul(page_size as usize);
        let data = rows
            .iter()
            .skip(start)
            .take(page_size as usize)
            .map(|order| preorder_wire(self.world_data.data(), order))
            .collect();
        self.send_game(
            session_id,
            QUERY_PREORDERS,
            &CPreTradeTopQueryResponse {
                data: Some(CPreTradeTopQueryPage {
                    page_no,
                    page_size,
                    total_count: rows.len() as i32,
                    pre_trade_order: data,
                }),
                ..Default::default()
            },
        );
    }

    async fn trade_refund_preorder(&mut self, session_id: u64, body: &[u8]) {
        let Ok(request) = CRefundPreTradeTopRequest::decode(body) else {
            return;
        };
        let Some((role, gate)) = self.role_and_market_gate(session_id, false) else {
            return;
        };
        if gate != 0 {
            return;
        }
        let mut ids = request.pre_trade_order_ids.clone();
        ids.sort();
        ids.dedup();
        if ids.is_empty() || ids.len() != request.pre_trade_order_ids.len() {
            self.send_game(
                session_id,
                REFUND_PREORDER,
                &CRefundPreTradeTopResponse {
                    code: MarketError::Parameter.code(),
                    errno: MarketError::Parameter.code(),
                    errmsg: "Refund refused".into(),
                    ..Default::default()
                },
            );
            return;
        }
        let orders = match self
            .market
            .acknowledge_preorders(role.row.id, &ids, request.is_reward)
            .await
        {
            Ok(orders) => orders,
            Err(error) => {
                let code = error_code(error);
                self.send_game(
                    session_id,
                    REFUND_PREORDER,
                    &CRefundPreTradeTopResponse {
                        code,
                        errno: code,
                        errmsg: "Refund refused".into(),
                        ..Default::default()
                    },
                );
                return;
            }
        };
        if orders.iter().any(|order| !order.status.eq(&2)) {
            if let Some(role) = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())
            {
                role.currency = self
                    .roles
                    .load_currency(role.row.id)
                    .await
                    .unwrap_or_default();
            }
        }
        self.send_game(
            session_id,
            REFUND_PREORDER,
            &CRefundPreTradeTopResponse {
                data: Some(CRefundPreTradeTopDto {
                    orders: orders
                        .iter()
                        .map(|order| preorder_wire(self.world_data.data(), order))
                        .collect(),
                    is_reward: request.is_reward,
                }),
                ..Default::default()
            },
        );
    }

    async fn trade_delist(&mut self, session_id: u64, body: &[u8]) {
        let Ok(request) = TradePutOffItemReq::decode(body) else {
            return;
        };
        let Some((role, gate)) = self.role_and_market_gate(session_id, false) else {
            return;
        };
        if gate != 0 {
            self.send_game(
                session_id,
                PUT_OFF,
                &TradePutOffItemResp {
                    result: gate,
                    ..Default::default()
                },
            );
            return;
        }
        let result = self
            .market
            .delist(ro3_db::TradeDelistRequest {
                role_id: role.row.id,
                entry: request.item_id,
                sku: request.sku_id,
                quantity: request.quantity,
            })
            .await;
        let code = match result {
            Ok(_) => 0,
            Err(error) => error_code(error),
        };
        let listings = if code == 0 {
            self.market
                .seller_listings(role.row.id)
                .await
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        self.send_game(
            session_id,
            PUT_OFF,
            &TradePutOffItemResp {
                result: code,
                booth_infos: listings
                    .iter()
                    .map(|row| commodity(self.world_data.data(), row))
                    .collect(),
            },
        );
    }

    async fn trade_reprice(&mut self, session_id: u64, body: &[u8]) {
        let Ok(request) = ChangeSkuPriceReq::decode(body) else {
            return;
        };
        let Some((role, gate)) = self.role_and_market_gate(session_id, false) else {
            return;
        };
        if gate != 0 {
            return;
        }
        let rows = self
            .market
            .seller_listings(role.row.id)
            .await
            .unwrap_or_default();
        let Some(listing) = rows.iter().find(|row| row.sku == request.sku_id) else {
            self.send_game(
                session_id,
                REPRICE,
                &ChangeSkuPriceResp {
                    code: MarketError::Gone.code(),
                    errno: MarketError::Gone.code(),
                    ..Default::default()
                },
            );
            return;
        };
        let data = self.world_data.data().clone();
        let Some(config) = trade_config(&data, listing.entry) else {
            return;
        };
        let price = if request.sku_price.is_finite()
            && request.sku_price.fract() == 0.0
            && request.sku_price > 0.0
            && request.sku_price <= i32::MAX as f64
        {
            request.sku_price as i32
        } else {
            0
        };
        let (min, max) = price_range(&data, config);
        match self
            .market
            .reprice(role.row.id, &request.sku_id, price, min, max)
            .await
        {
            Ok(changed) => {
                let rows = self
                    .market
                    .seller_listings(role.row.id)
                    .await
                    .unwrap_or_default();
                self.send_game(
                    session_id,
                    REPRICE,
                    &ChangeSkuPriceResp {
                        code: 0,
                        data: Some(SChangeSkuPriceResp {
                            sku_id: changed.sku.clone(),
                            spu_id: format!("spu-{}", changed.entry),
                            item_id: changed.entry.to_string(),
                            final_price: changed.price as f64,
                            price_diff: (changed.price - listing.price) as f64,
                            sku_price: changed.price as f64,
                            recommended_price: int(config, "_iBasePrice") as f64,
                            commodity_info: Some(commodity(&data, &changed)),
                            booth_infos: rows.iter().map(|row| commodity(&data, row)).collect(),
                        }),
                        ..Default::default()
                    },
                );
            }
            Err(error) => {
                let code = error_code(error);
                self.send_game(
                    session_id,
                    REPRICE,
                    &ChangeSkuPriceResp {
                        code,
                        errno: code,
                        ..Default::default()
                    },
                );
            }
        }
    }

    async fn trade_booth(&mut self, session_id: u64) {
        let Some((role, gate)) = self.role_and_market_gate(session_id, false) else {
            return;
        };
        if gate != 0 {
            return;
        }
        let rows = self
            .market
            .seller_listings(role.row.id)
            .await
            .unwrap_or_default();
        self.send_game(
            session_id,
            OWN_BOOTH,
            &CQueryPlayerBoothInfoResp {
                data: Some(trade_page(self.world_data.data(), &rows, 1, 100)),
                ..Default::default()
            },
        );
    }

    async fn trade_history(&mut self, session_id: u64, body: &[u8], buyer: bool) {
        if buyer {
            if QueryBuyTradeInfoRequest::decode(body).is_err() {
                return;
            }
        } else if CQuerySaleTradeInfoRequest::decode(body).is_err() {
            return;
        }
        let Some((role, gate)) = self.role_and_market_gate(session_id, false) else {
            return;
        };
        if gate != 0 {
            return;
        }
        let rows = self
            .market
            .history(role.row.id, buyer)
            .await
            .unwrap_or_default();
        if buyer {
            let data = BuyTradeInfoEntity {
                buy_trade_infos: rows
                    .iter()
                    .map(|row| BuyTradeInfo {
                        order_id: row.id.clone(),
                        serial_number: row.id.clone(),
                        item_id: row.entry.to_string(),
                        spu_id: format!("spu-{}", row.entry),
                        total_price: (row.unit_price * row.quantity) as f64,
                        quantity: i64::from(row.quantity),
                        sale_time: row.created_ms / 1000,
                        user_role_id: role.row.id.to_string(),
                        item_base_info: crate::item_base_info(self.world_data.data(), &row.item)
                            .encode_to_vec(),
                        ..Default::default()
                    })
                    .collect(),
            };
            self.send_game(
                session_id,
                BUY_HISTORY,
                &BuyTradeInfoResponse {
                    data: Some(data),
                    ..Default::default()
                },
            );
        } else {
            let data = CSaleTradeInfoEntity {
                sale_trade_infos: rows
                    .iter()
                    .map(|row| CSaleTradeInfo {
                        order_id: row.id.clone(),
                        serial_number: row.id.clone(),
                        item_id: row.entry.to_string(),
                        spu_id: format!("spu-{}", row.entry),
                        sku_id: String::new(),
                        sale_price: row.unit_price as f64,
                        total_price: (row.unit_price * row.quantity) as f64,
                        quantity: i64::from(row.quantity),
                        sale_time: row.created_ms / 1000,
                        user_role_id: role.row.id.to_string(),
                        item_base_info: crate::item_base_info(self.world_data.data(), &row.item)
                            .encode_to_vec(),
                        ..Default::default()
                    })
                    .collect(),
            };
            self.send_game(
                session_id,
                SALE_HISTORY,
                &CSaleTradeInfoResponse {
                    data: Some(data),
                    ..Default::default()
                },
            );
        }
    }

    async fn trade_preferences_update(&mut self, session_id: u64, body: &[u8]) {
        let Ok(request) = TradeAttionReq::decode(body) else {
            return;
        };
        let Some((role, gate)) = self.role_and_market_gate(session_id, false) else {
            return;
        };
        if gate != 0 {
            return;
        }
        let mut preferences = self.preferences(role.row.id).await;
        let result = match (request.op_type, request.attion_type) {
            (1 | 2, 1) => {
                let items = preferences.attention_items.entry(request.key).or_default();
                if request.op_type == 1 {
                    items.insert(request.id.clone(), crate::now_ms() as i64);
                } else {
                    items.remove(&request.id);
                }
                if items.is_empty() {
                    preferences.attention_items.remove(&request.key);
                }
                0
            }
            (1 | 2, 2) => {
                if request.op_type == 1 {
                    preferences
                        .attention_skus
                        .insert(request.id.clone(), crate::now_ms() as i64);
                } else {
                    preferences.attention_skus.remove(&request.id);
                }
                0
            }
            _ => MarketError::Parameter.code(),
        };
        if result == 0 {
            if self
                .market
                .save_preferences(role.row.id, preferences.clone())
                .await
                .is_err()
            {
                return;
            }
            let version = self.next_sync_version(session_id, TRADE_SYNC);
            self.send_game(
                session_id,
                TRADE_SYNC,
                &trade_increment(&preferences, version),
            );
        }
        self.send_game(
            session_id,
            FOLLOW,
            &TradeAttionResp {
                result,
                op_type: request.op_type,
                attion_type: request.attion_type,
                id: request.id,
            },
        );
    }

    async fn trade_refresh(&mut self, session_id: u64, body: &[u8]) {
        let Ok(_) = RefreshTradeMarketReq::decode(body) else {
            return;
        };
        let Some((role, gate)) = self.role_and_market_gate(session_id, false) else {
            return;
        };
        if gate != 0 {
            return;
        }
        let mut preferences = self.preferences(role.row.id).await;
        let now = crate::now_ms() as i64;
        let result = if now - preferences.last_client_refresh_ms
            < public_param(self.world_data.data(), "TradeRefreshCd", 300) * 1000
        {
            MarketError::Parameter.code()
        } else {
            preferences.last_refresh_ms = now;
            preferences.last_client_refresh_ms = now;
            match self.market.save_preferences(role.row.id, preferences).await {
                Ok(()) => 0,
                Err(error) => error_code(error),
            }
        };
        self.send_game(session_id, REFRESH, &RefreshTradeMarketResp { result });
    }

    async fn stall_start(&mut self, session_id: u64, body: &[u8]) {
        let Ok(request) = PlayerStartStallsReq::decode(body) else {
            return;
        };
        let Some((role, gate)) = self.role_and_market_gate(session_id, true) else {
            return;
        };
        if gate != 0 {
            self.send_game(
                session_id,
                STALL_START,
                &PlayerStartStallsRsp {
                    result: gate,
                    ..Default::default()
                },
            );
            return;
        }
        let data = self.world_data.data().clone();
        let allowed_maps = data
            .table("PublicParamConfig")
            .values()
            .find_map(|row| row.get("StallsMapID").and_then(serde_json::Value::as_array))
            .map(|rows| rows.iter().filter_map(int_value).collect::<Vec<_>>())
            .unwrap_or_default();
        if !allowed_maps.is_empty() && !allowed_maps.contains(&role.scene) {
            self.send_game(
                session_id,
                STALL_START,
                &PlayerStartStallsRsp {
                    result: MarketError::Parameter.code(),
                    ..Default::default()
                },
            );
            return;
        }
        let mut valid = true;
        for put in &request.itembase {
            let Some(item) = role.items.iter().find(|item| item.guid == put.itemid) else {
                valid = false;
                break;
            };
            let Some(config) = stall_config(&data, item.entry) else {
                valid = false;
                break;
            };
            if !stall_price_valid(&data, config, put.price, put.pricetype)
                || put.itemnum <= 0
                || put.itemnum > i64::from(item.stack)
                || put.itemnum > int(config, "_iShelveLimit")
                || transaction_item_error(&data, item, crate::now_secs() as i64) != 0
            {
                valid = false;
                break;
            }
        }
        let max_grid = public_param(&data, "StallsDefaultPlaidNum", 10) as i32;
        if !valid || request.itembase.is_empty() || request.itembase.len() > max_grid as usize {
            self.send_game(
                session_id,
                STALL_START,
                &PlayerStartStallsRsp {
                    result: MarketError::Quantity.code(),
                    ..Default::default()
                },
            );
            return;
        }
        let fee = values(
            data.table("PublicParamConfig")
                .values()
                .find(|row| row.get("StallsExpenses").is_some())
                .unwrap_or(&serde_json::Value::Null),
            "StallsExpenses",
        );
        let now = crate::now_secs() as i64;
        let result = self
            .market
            .start_stall(ro3_db::StallStartRequest {
                role_id: role.row.id,
                owner_name: role.row.name.clone(),
                scene_entry: role.scene,
                line_number: 1,
                career: role.row.career,
                sex: role.row.sex,
                level: role.row.level,
                area: role.row.area,
                appearances: std::collections::BTreeMap::from([(crate::HAIR_SLOT, role.row.hair)]),
                x: role.pos[0],
                y: role.pos[1],
                z: role.pos[2],
                face: role.face,
                title: request.stalls_title,
                items: request
                    .itembase
                    .into_iter()
                    .map(|put| {
                        (
                            put.itemid,
                            i32::try_from(put.itemnum).unwrap_or(0),
                            put.price,
                            put.pricetype,
                        )
                    })
                    .collect(),
                max_grid,
                fee: fee.get(1).copied().unwrap_or(0),
                fee_currency: fee.first().copied().unwrap_or(1) as i32,
                now,
                expires: now.saturating_add(public_param(&data, "StallsTime", 604_800)),
            })
            .await;
        match result {
            Ok((row, items, currency)) => {
                if let Some(role) = self
                    .sessions
                    .get_mut(&session_id)
                    .and_then(|session| session.role.as_mut())
                {
                    role.items = items;
                    role.currency = currency;
                }
                self.send_items_sync(session_id).await;
                self.send_game(
                    session_id,
                    STALL_START,
                    &PlayerStartStallsRsp {
                        result: 0,
                        info: Some(stall_view(&row, &data)),
                    },
                );
                self.publish_stall(session_id, &row).await;
            }
            Err(error) => {
                self.send_game(
                    session_id,
                    STALL_START,
                    &PlayerStartStallsRsp {
                        result: error_code(error),
                        ..Default::default()
                    },
                );
            }
        }
    }

    async fn stall_put(&mut self, session_id: u64, body: &[u8]) {
        let Ok(request) = PlayerStallsPutItemReq::decode(body) else {
            return;
        };
        let Some((role, gate)) = self.role_and_market_gate(session_id, true) else {
            return;
        };
        if gate != 0 {
            self.send_game(
                session_id,
                STALL_PUT,
                &PlayerStallsPutItemRsp {
                    result: gate,
                    ..Default::default()
                },
            );
            return;
        }
        let data = self.world_data.data().clone();
        let Some(put) = request.put_item else {
            return;
        };
        let Some(item) = role.items.iter().find(|item| item.guid == put.itemid) else {
            self.send_game(
                session_id,
                STALL_PUT,
                &PlayerStallsPutItemRsp {
                    result: MarketError::ItemMissing.code(),
                    ..Default::default()
                },
            );
            return;
        };
        let Some(config) = stall_config(&data, item.entry) else {
            self.send_game(
                session_id,
                STALL_PUT,
                &PlayerStallsPutItemRsp {
                    result: MarketError::NotTradeable.code(),
                    ..Default::default()
                },
            );
            return;
        };
        if !stall_price_valid(&data, config, put.price, put.pricetype)
            || put.itemnum <= 0
            || put.itemnum > i64::from(item.stack)
            || transaction_item_error(&data, item, crate::now_secs() as i64) != 0
        {
            self.send_game(
                session_id,
                STALL_PUT,
                &PlayerStallsPutItemRsp {
                    result: MarketError::Quantity.code(),
                    ..Default::default()
                },
            );
            return;
        }
        match self
            .market
            .stall_put(
                role.row.id,
                put.itemid,
                i32::try_from(put.itemnum).unwrap_or(0),
                put.price,
                put.pricetype,
            )
            .await
        {
            Ok((row, items, currency)) => {
                if let Some(role) = self
                    .sessions
                    .get_mut(&session_id)
                    .and_then(|session| session.role.as_mut())
                {
                    role.items = items;
                    role.currency = currency;
                }
                self.send_items_sync(session_id).await;
                let view = stall_view(&row, &data);
                self.send_game(
                    session_id,
                    STALL_PUT,
                    &PlayerStallsPutItemRsp {
                        result: 0,
                        baseinfo: view.itembase.last().cloned(),
                    },
                );
                self.publish_stall(session_id, &row).await;
            }
            Err(error) => {
                self.send_game(
                    session_id,
                    STALL_PUT,
                    &PlayerStallsPutItemRsp {
                        result: error_code(error),
                        ..Default::default()
                    },
                );
            }
        }
    }

    async fn stall_remove(&mut self, session_id: u64, body: &[u8]) {
        let Ok(request) = PlayerStallsRemoveItemReq::decode(body) else {
            return;
        };
        let Some((role, gate)) = self.role_and_market_gate(session_id, true) else {
            return;
        };
        if gate != 0 {
            self.send_game(
                session_id,
                STALL_REMOVE,
                &PlayerStallsRemoveItemRsp { result: gate },
            );
            return;
        }
        let result = self
            .market
            .stall_remove(role.row.id, request.stalls_item_id)
            .await;
        let code = match result {
            Ok(row) => {
                self.publish_stall(session_id, &row).await;
                0
            }
            Err(error) => error_code(error),
        };
        self.send_game(
            session_id,
            STALL_REMOVE,
            &PlayerStallsRemoveItemRsp { result: code },
        );
    }

    async fn stall_update(&mut self, session_id: u64, body: &[u8]) {
        let Ok(request) = PlayerStallsUpdateItemPriceReq::decode(body) else {
            return;
        };
        let Some((role, gate)) = self.role_and_market_gate(session_id, true) else {
            return;
        };
        if gate != 0 {
            self.send_game(
                session_id,
                STALL_UPDATE,
                &PlayerStallsUpdateItemPriceItemRsp { result: gate },
            );
            return;
        }
        let result = self
            .market
            .stall_update(role.row.id, request.stalls_item_id, request.price)
            .await;
        let code = match result {
            Ok(row) => {
                self.publish_stall(session_id, &row).await;
                0
            }
            Err(error) => error_code(error),
        };
        self.send_game(
            session_id,
            STALL_UPDATE,
            &PlayerStallsUpdateItemPriceItemRsp { result: code },
        );
    }

    async fn stall_top(&mut self, session_id: u64, body: &[u8]) {
        let Ok(request) = PlayerStallsTopItemReq::decode(body) else {
            return;
        };
        let Some((role, gate)) = self.role_and_market_gate(session_id, true) else {
            return;
        };
        if gate != 0 {
            self.send_game(
                session_id,
                STALL_TOP,
                &PlayerStallsTopItemRsp {
                    result: gate,
                    ..Default::default()
                },
            );
            return;
        }
        match self
            .market
            .stall_top(role.row.id, request.stall_item_id)
            .await
        {
            Ok(row) => {
                self.publish_stall(session_id, &row).await;
                self.send_game(
                    session_id,
                    STALL_TOP,
                    &PlayerStallsTopItemRsp {
                        result: 0,
                        info: Some(stall_view(&row, self.world_data.data())),
                    },
                );
            }
            Err(error) => {
                self.send_game(
                    session_id,
                    STALL_TOP,
                    &PlayerStallsTopItemRsp {
                        result: error_code(error),
                        ..Default::default()
                    },
                );
            }
        }
    }

    async fn stall_rename(&mut self, session_id: u64, body: &[u8]) {
        let Ok(request) = PlayerUpdateStallsNameReq::decode(body) else {
            return;
        };
        let Some((role, gate)) = self.role_and_market_gate(session_id, true) else {
            return;
        };
        if gate != 0 {
            self.send_game(
                session_id,
                STALL_RENAME,
                &PlayerUpdateStallsNameResp {
                    result: gate,
                    ..Default::default()
                },
            );
            return;
        }
        match self
            .market
            .stall_rename(role.row.id, request.stalls_title.clone())
            .await
        {
            Ok(row) => {
                self.publish_stall(session_id, &row).await;
                self.send_game(
                    session_id,
                    STALL_RENAME,
                    &PlayerUpdateStallsNameResp {
                        result: 0,
                        stalls_title: request.stalls_title,
                    },
                );
            }
            Err(error) => {
                self.send_game(
                    session_id,
                    STALL_RENAME,
                    &PlayerUpdateStallsNameResp {
                        result: error_code(error),
                        ..Default::default()
                    },
                );
            }
        }
    }

    async fn stall_end(&mut self, session_id: u64, body: &[u8]) {
        let Ok(_) = PlayerStallsEndReq::decode(body) else {
            return;
        };
        let Some((role, gate)) = self.role_and_market_gate(session_id, true) else {
            return;
        };
        if gate != 0 {
            self.send_game(session_id, STALL_END, &PlayerStallsEndResp { result: gate });
            return;
        }
        let result = self.market.stall_end(role.row.id).await;
        let code = match result {
            Ok(row) => {
                self.publish_stall(session_id, &row).await;
                0
            }
            Err(error) => error_code(error),
        };
        self.send_game(session_id, STALL_END, &PlayerStallsEndResp { result: code });
    }

    async fn stall_info(&mut self, session_id: u64, body: &[u8]) {
        let Ok(_) = PlayerStallsInfoReq::decode(body) else {
            return;
        };
        let Some((role, gate)) = self.role_and_market_gate(session_id, true) else {
            return;
        };
        if gate != 0 {
            return;
        }
        let row = self
            .market
            .stall(role.row.id)
            .await
            .ok()
            .flatten()
            .filter(|row| !row.ended);
        self.send_game(
            session_id,
            STALL_INFO,
            &PlayerStallsInfoResp {
                current_stalls_id: row.as_ref().map_or(0, |row| row.owner_id),
                info: row
                    .as_ref()
                    .map(|row| stall_view(row, self.world_data.data())),
                ..Default::default()
            },
        );
    }

    async fn stall_view_request(&mut self, session_id: u64, body: &[u8]) {
        let Ok(request) = PlayerStallsSyncBuyerStallsInfoReq::decode(body) else {
            return;
        };
        let Some((role, gate)) = self.role_and_market_gate(session_id, true) else {
            return;
        };
        if gate != 0 {
            return;
        }
        if request.stalls_id <= 0
            || request.system_stall_id != 0
            || request.scene_entry_id != role.scene
        {
            self.send_game(
                session_id,
                STALL_VIEW,
                &PlayerStallsSyncBuyerStallsInfoResp {
                    result: MarketError::Parameter.code(),
                    ..Default::default()
                },
            );
            return;
        }
        let row = self
            .market
            .stall(request.stalls_id)
            .await
            .ok()
            .flatten()
            .filter(|row| !row.ended && row.scene_entry == role.scene);
        let distance = row.as_ref().map_or(f64::INFINITY, |row| {
            ((row.x - role.pos[0]).powi(2) + (row.z - role.pos[2]).powi(2)).sqrt() as f64
        });
        if distance > public_param(self.world_data.data(), "BoothRange", 5) as f64 {
            self.send_game(
                session_id,
                STALL_VIEW,
                &PlayerStallsSyncBuyerStallsInfoResp {
                    result: MarketError::Parameter.code(),
                    ..Default::default()
                },
            );
            return;
        }
        if row.is_some() {
            self.viewed_stalls.insert(session_id, request.stalls_id);
        } else {
            self.viewed_stalls.remove(&session_id);
        }
        let info = row
            .as_ref()
            .map(|row| stall_buyer_view(row, self.world_data.data(), 1));
        self.send_game(
            session_id,
            STALL_VIEW,
            &PlayerStallsSyncBuyerStallsInfoResp {
                result: if row.is_some() {
                    0
                } else {
                    MarketError::Gone.code()
                },
                info,
            },
        );
    }

    async fn stall_buy(&mut self, session_id: u64, body: &[u8]) {
        let Ok(request) = PlayerStallsBuyItemReq::decode(body) else {
            return;
        };
        let Some((role, gate)) = self.role_and_market_gate(session_id, true) else {
            return;
        };
        if gate != 0 {
            self.send_game(
                session_id,
                STALL_BUY,
                &PlayerStallsBuyItemResp { result: gate },
            );
            return;
        }
        if request.stalls_id <= 0
            || request.system_stall_id != 0
            || request.stalls_id == role.row.id
        {
            self.send_game(
                session_id,
                STALL_BUY,
                &PlayerStallsBuyItemResp {
                    result: MarketError::Parameter.code(),
                },
            );
            return;
        }
        let Some(row) = self
            .market
            .stall(request.stalls_id)
            .await
            .ok()
            .flatten()
            .filter(|row| !row.ended && row.scene_entry == role.scene)
        else {
            self.send_game(
                session_id,
                STALL_BUY,
                &PlayerStallsBuyItemResp {
                    result: MarketError::Gone.code(),
                },
            );
            return;
        };
        if ((row.x - role.pos[0]).powi(2) + (row.z - role.pos[2]).powi(2)).sqrt()
            > public_param(self.world_data.data(), "BoothRange", 5) as f32
        {
            self.send_game(
                session_id,
                STALL_BUY,
                &PlayerStallsBuyItemResp {
                    result: MarketError::Parameter.code(),
                },
            );
            return;
        }
        let Some(item) = row
            .stock
            .iter()
            .find(|item| item.id == request.stalls_item_id)
        else {
            self.send_game(
                session_id,
                STALL_BUY,
                &PlayerStallsBuyItemResp {
                    result: MarketError::ItemMissing.code(),
                },
            );
            return;
        };
        let Some(config) = stall_config(self.world_data.data(), item.item.entry) else {
            self.send_game(
                session_id,
                STALL_BUY,
                &PlayerStallsBuyItemResp {
                    result: MarketError::NotTradeable.code(),
                },
            );
            return;
        };
        if !stall_price_valid(self.world_data.data(), config, request.price, item.currency)
            || request.num <= 0
            || request.num > int(config, "_iBuyLimit") as i32
        {
            self.send_game(
                session_id,
                STALL_BUY,
                &PlayerStallsBuyItemResp {
                    result: MarketError::Quantity.code(),
                },
            );
            return;
        }
        match self
            .market
            .stall_buy(ro3_db::StallBuyRequest {
                buyer_id: role.row.id,
                buyer_name: role.row.name.clone(),
                owner_id: request.stalls_id,
                item_id: request.stalls_item_id,
                quantity: request.num,
                price: request.price,
                now: crate::now_secs() as i64,
                tax_basis_points: None,
            })
            .await
        {
            Ok((row, _, currency)) => {
                if let Some(role) = self
                    .sessions
                    .get_mut(&session_id)
                    .and_then(|session| session.role.as_mut())
                {
                    role.currency = currency;
                }
                self.send_items_sync(session_id).await;
                self.send_game(
                    session_id,
                    STALL_BUY,
                    &PlayerStallsBuyItemResp { result: 0 },
                );
                self.publish_stall(session_id, &row).await;
            }
            Err(error) => {
                self.send_game(
                    session_id,
                    STALL_BUY,
                    &PlayerStallsBuyItemResp {
                        result: error_code(error),
                    },
                );
            }
        }
    }

    async fn stall_prices(&mut self, session_id: u64, body: &[u8]) {
        let Ok(request) = PlayerStallsQueryItemPriceReq::decode(body) else {
            return;
        };
        let Some((_, gate)) = self.role_and_market_gate(session_id, true) else {
            return;
        };
        if gate != 0 {
            return;
        }
        let data = self.world_data.data().clone();
        let prices = request
            .item_id
            .iter()
            .filter_map(|id| {
                let row = stall_config(&data, *id as i32)?;
                let range = values(row, "_kStableRange");
                Some((
                    *id,
                    ro3_proto::romsg::StallItemPrice {
                        min_percent: range.first().copied().unwrap_or(10) as i32,
                        max_percent: range.get(1).copied().unwrap_or(10) as i32,
                    },
                ))
            })
            .collect();
        self.send_game(
            session_id,
            STALL_PRICES,
            &PlayerStallsQueryItemPriceResp {
                result: 0,
                item_price: prices,
            },
        );
    }

    async fn stall_share(&mut self, session_id: u64, body: &[u8]) {
        let Ok(request) = PlayerStallsShareCheckReq::decode(body) else {
            return;
        };
        let Some((_, gate)) = self.role_and_market_gate(session_id, true) else {
            return;
        };
        if gate != 0 {
            return;
        }
        let now = crate::now_secs() as i64;
        let result = if request.share_data.chars().any(char::is_control)
            || request.share_data.chars().count()
                > public_param(self.world_data.data(), "StallsShareWordCount", 20) as usize
        {
            MarketError::Parameter.code()
        } else if self
            .stall_share_at
            .get(&session_id)
            .is_some_and(|previous| {
                now - *previous < public_param(self.world_data.data(), "StallsShareCDTime", 180)
            })
        {
            2220
        } else {
            self.stall_share_at.insert(session_id, now);
            0
        };
        self.send_game(
            session_id,
            STALL_SHARE,
            &PlayerStallsShareCheckResp { result },
        );
    }

    pub(crate) async fn market_request(&mut self, session_id: u64, message: u32, body: &[u8]) {
        match message {
            QUERY_PRODUCT => self.trade_query(session_id, body).await,
            QUERY_INVENTORY => self.trade_inventory(session_id, body).await,
            FIND_PRICE => self.trade_price(session_id, body).await,
            BUY_HISTORY => self.trade_history(session_id, body, true).await,
            SALE_HISTORY => self.trade_history(session_id, body, false).await,
            OWN_BOOTH => self.trade_booth(session_id).await,
            CREDIT => self.trade_credit(session_id, body).await,
            RECENT_PRICE => self.trade_recent(session_id, body).await,
            SEARCH => self.trade_search(session_id, body).await,
            PUT_ON => self.trade_list(session_id, body).await,
            UNLOCK_SLOT => self.trade_unlock(session_id, body).await,
            PUT_OFF => self.trade_delist(session_id, body).await,
            FOLLOW => self.trade_preferences_update(session_id, body).await,
            REFRESH => self.trade_refresh(session_id, body).await,
            QUERY_SKUS => self.trade_skus(session_id, body).await,
            BUY_TOP => self.trade_buy(session_id, body, true).await,
            BUY_NORMAL => self.trade_buy(session_id, body, false).await,
            REPRICE => self.trade_reprice(session_id, body).await,
            QUERY_ALL_INVENTORY => self.trade_all_inventory(session_id, body).await,
            PENALTIES => self.trade_penalties(session_id, body).await,
            MULTI_QUERY => self.trade_multi(session_id, body).await,
            PREORDER => self.trade_preorder(session_id, body).await,
            QUERY_PREORDERS => self.trade_preorders(session_id, body).await,
            REFUND_PREORDER => self.trade_refund_preorder(session_id, body).await,
            STALL_START => self.stall_start(session_id, body).await,
            STALL_PUT => self.stall_put(session_id, body).await,
            STALL_REMOVE => self.stall_remove(session_id, body).await,
            STALL_UPDATE => self.stall_update(session_id, body).await,
            STALL_TOP => self.stall_top(session_id, body).await,
            STALL_RENAME => self.stall_rename(session_id, body).await,
            STALL_END => self.stall_end(session_id, body).await,
            STALL_INFO => self.stall_info(session_id, body).await,
            STALL_VIEW => self.stall_view_request(session_id, body).await,
            STALL_BUY => self.stall_buy(session_id, body).await,
            STALL_PRICES => self.stall_prices(session_id, body).await,
            STALL_SHARE => self.stall_share(session_id, body).await,
            STALL_LEAVE => {
                let Ok(request) = ro3_proto::romsg::PlayerStallsBuyerLeaveStallsReq::decode(body)
                else {
                    return;
                };
                let _ = request;
                self.viewed_stalls.remove(&session_id);
            }
            _ => {}
        }
    }
}

fn trade_fee_basis_points(data: &GameData, currency: i32) -> i64 {
    let suffix = match currency {
        2 => "Zeny",
        3 => "Miao",
        _ => return 0,
    };
    let mut rows = data.table("TradeConfigTax").values().collect::<Vec<_>>();
    rows.sort_by_key(|row| int(row, &format!("_kAmount{suffix}")));
    let mut rate = 0;
    for row in rows {
        if 1 > int(row, &format!("_kAmount{suffix}")) {
            rate = int(row, &format!("_kTax{suffix}"));
        }
    }
    rate
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{checkpoint_fixture, checkpoint_state, TestRoot};
    use ro3_db::{mailbox, NewRole, Spawn};
    use std::collections::HashMap;
    use std::sync::Arc;

    struct Fixture {
        state: LoopState,
        _cleanup: TestRoot,
    }

    async fn fixture() -> Fixture {
        let (root, roles, _data) = checkpoint_fixture();
        std::fs::write(
            root.join("data/config/TradeConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "501": {"_iID": 501, "_iTrade": 1, "_iTradeType": 2, "_iType": 4,
                    "_iMoney": 1, "_iBasePrice": 100, "_kStableRange": [10, 20],
                    "_iShelveLimit": 10, "_iTradeStackMaxNum": 10, "_iBuyLimit": 10},
                "502": {"_iID": 502, "_iTrade": 2, "_iTradeType": 2, "_iType": 4,
                    "_iMoney": 1, "_iBasePrice": 50, "_kStableRange": [10, 20],
                    "_iShelveLimit": 10, "_iBuyLimit": 10}
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            root.join("data/config/ItemConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "501": {"_iID": 501, "_iType": 4, "_iStackLimit": 10},
                "502": {"_iID": 502, "_iType": 4, "_iStackLimit": 10}
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            root.join("data/config/PublicParamConfig.json"),
            serde_json::to_vec(&serde_json::json!({
                "ShelvesTaxationMiao": 0,
                "ShelvesTaxationZeny": 0,
                "StallsMapID": [10111],
                "StallsExpenses": [1, 0],
                "StallsTime": 3600,
                "BoothRange": 5,
                "StallsDefaultPlaidNum": 10,
                "StallsModelId": 25000002
            }))
            .unwrap(),
        )
        .unwrap();
        let data = Arc::new(crate::WorldData::new(Arc::new(GameData::load(
            root.join("data"),
        ))));
        let (mut state, _) = checkpoint_state(roles.clone(), data).await;
        let seller_id = state.sessions[&1].role.as_ref().unwrap().row.id;
        let item = ItemRow {
            guid: 1,
            entry: 501,
            stack: 5,
            pack: 1,
            sort: 1,
            expire_tm: 0,
            is_locked: false,
            bind_type: 0,
            bind_expire: 0,
            grid: 0,
            attrs: [(80, 7)].into_iter().collect(),
            enchantments: Default::default(),
        };
        roles
            .save_bag(seller_id, vec![item], vec![(1, 1000), (2, 1000)])
            .await
            .unwrap();
        let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
        role.items = roles.load_items(seller_id).await.unwrap();
        role.currency = roles.load_currency(seller_id).await.unwrap();
        let buyer = roles
            .create(NewRole {
                account: "market-buyer",
                area: 1,
                name: "Buyer",
                sex: 2,
                career: 1000,
                hair: 1,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();
        roles
            .save_bag(buyer.id, Vec::new(), vec![(1, 1000), (2, 1000)])
            .await
            .unwrap();
        let mut role = crate::tests::card_role();
        role.row = buyer;
        role.items = Vec::new();
        role.currency = vec![(1, 1000), (2, 1000)];
        let channel = state.sessions[&1].channel.clone();
        state.sessions.insert(
            2,
            crate::Session {
                id: 2,
                account: "market-buyer".into(),
                channel,
                self_pending: false,
                reload_generation: None,
                deferred: Default::default(),
                stage: crate::Stage::InWorld,
                role: Some(role),
                settings: None,
                sync_versions: HashMap::new(),
                view_limit: crate::aoi::MAX_VIEW,
                name_board_limit: 100,
                name_board_snapshot: Default::default(),
                initial_ready: false,
                interrupted_casts: Vec::new(),
                unit_team_id: 0,
            },
        );
        let buyer_id = state.sessions[&2].role.as_ref().unwrap().row.id;
        state.role_owner.insert(buyer_id, 2);
        state.scenes.entry(10111).or_default().extend([1, 2]);
        Fixture {
            state,
            _cleanup: TestRoot(root),
        }
    }

    #[tokio::test]
    async fn listing_queries_and_pooled_purchase_commit_before_replies() {
        let mut fixture = fixture().await;
        fixture
            .state
            .market_request(
                1,
                PUT_ON,
                &TradePutOnItemReq {
                    item_guid: 1,
                    item_price: 100,
                    currency_type: 1,
                    quantity: 2,
                    item_name: "501".into(),
                }
                .encode_to_vec(),
            )
            .await;
        let listings = fixture
            .state
            .market
            .seller_listings(fixture.state.sessions[&1].role.as_ref().unwrap().row.id)
            .await
            .unwrap();
        assert_eq!(listings.len(), 1);
        fixture
            .state
            .market_request(
                2,
                QUERY_PRODUCT,
                &SQueryProductByParamRequest {
                    item_id: "501".into(),
                    page_size: 10,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await;
        fixture
            .state
            .market_request(
                2,
                BUY_NORMAL,
                &TradeBuyNormalItemsReq {
                    item_id: 501,
                    spu_id: "spu-501".into(),
                    total_quantity: 2,
                    price: 100,
                    total_price: 200,
                }
                .encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture
                .state
                .roles
                .load_currency(fixture.state.sessions[&2].role.as_ref().unwrap().row.id)
                .await
                .unwrap(),
            vec![(1, 800), (2, 1000)]
        );
        assert!(fixture
            .state
            .market
            .seller_listings(listings[0].seller_id)
            .await
            .unwrap()
            .is_empty());
        let buyer_id = fixture.state.sessions[&2].role.as_ref().unwrap().row.id;
        let mailbox = mailbox::decode(
            fixture
                .state
                .roles
                .db()
                .read(move |conn| {
                    Ok(conn.query_row(
                        "SELECT payload FROM mailbox WHERE role_id = ?1",
                        [buyer_id],
                        |row| row.get::<_, Option<Vec<u8>>>(0),
                    )?)
                })
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            mailbox.letters[0].item_snapshots[0].as_ref().unwrap().attrs[&80],
            7
        );
    }

    #[tokio::test]
    async fn stall_start_projects_actor_and_buy_delivers_exact_item_and_record() {
        let mut fixture = fixture().await;
        let seller = fixture.state.sessions[&1].role.as_ref().unwrap().row.id;
        let item = ItemRow {
            guid: 2,
            entry: 502,
            pack: 1,
            sort: 2,
            ..fixture.state.sessions[&1].role.as_ref().unwrap().items[0].clone()
        };
        fixture
            .state
            .roles
            .save_bag(
                seller,
                vec![
                    fixture.state.sessions[&1].role.as_ref().unwrap().items[0].clone(),
                    item,
                ],
                vec![(1, 1000), (2, 1000)],
            )
            .await
            .unwrap();
        fixture
            .state
            .sessions
            .get_mut(&1)
            .unwrap()
            .role
            .as_mut()
            .unwrap()
            .items = fixture.state.roles.load_items(seller).await.unwrap();
        fixture
            .state
            .market_request(
                1,
                STALL_START,
                &PlayerStartStallsReq {
                    stalls_title: "Market".into(),
                    itembase: vec![ro3_proto::romsg::StallsPutItem {
                        itemid: 2,
                        itemnum: 2,
                        price: 50,
                        pricetype: 1,
                    }],
                }
                .encode_to_vec(),
            )
            .await;
        assert!(fixture.state.stalls.contains_key(&seller));
        fixture.state.sync_aoi(2, true);
        assert!(fixture.state.aoi[&2].iter().any(|entity| {
            matches!(entity, crate::aoi::Entity::Npc(uid) if *uid == fixture.state.stall_actor_uid(&fixture.state.stalls[&seller]))
        }));
        let item_id = fixture.state.stalls[&seller].stock[0].id;
        fixture
            .state
            .market_request(
                2,
                STALL_BUY,
                &PlayerStallsBuyItemReq {
                    stalls_id: seller,
                    stalls_item_id: item_id,
                    num: 1,
                    price: 50,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
            .await;
        assert_eq!(
            fixture
                .state
                .roles
                .load_currency(fixture.state.sessions[&2].role.as_ref().unwrap().row.id)
                .await
                .unwrap(),
            vec![(1, 950), (2, 1000)]
        );
        assert_eq!(fixture.state.stalls[&seller].stock[0].item.stack, 1);
    }
}

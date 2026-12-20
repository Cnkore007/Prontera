//! Guild black market (83900-83908) configuration, read-only queries and pure trade state machine.
//!
//! Upstream evidence (`server/Game/Guild/GuildWartimeService.Market.cs` and
//! `GuildWartimeService.cs`):
//! - Gate order: `Own(s)` (a current guild member; otherwise `NotInGuild`), guild status
//!   `Normal` (`FeatureUnavailable`), FunctionConfig Guild Black Market (`FeatureUnavailable`),
//!   and for mutating requests (`List`/`Unlist`/`Buy`/`Update`) `GuildPermissionConfig` 25
//!   (`GuildPermission`). Upstream's constant is `MarketFunction = 78`; the proto enum's
//!   `Function_GuildBlackMarket = 1344` and `Function_GuildMoneyRank = 1335` are not the id the
//!   service checks. `GuildRight.BlackMarket = 25` and leader official 1 always has the right.
//! - Booth/commodity parameters come from `PublicParamConfig` (`BlackMarketPriceAdjust`
//!   `[500,4,4]`, `BlackMarketSellStep` 10, `BlackMarketStallCount` 6,
//!   `BlackMarketListCooldownSec` 1, `BlackMarketDelayRangeSec` `[300,600]` where only the
//!   first entry is used as `max(0, delay[0])`, `BlackMarketItemValidSec` 86400,
//!   `BlackMarketFeeRate` 250 basis points, `BlackMarketRecentAvgSample` 10 clamped to
//!   1..=1000) and `GuildSettingConfig.GuildMaterialsMax` 1_000_000. The guild material item
//!   is `GuildService.GuildMaterialItem` 126. Missing keys use the upstream `??` defaults;
//!   a missing required table or a malformed present value fails closed.
//! - Read-only 83900/83903/83906 and 83905 project `MarketState` into the proto responses.
//!   83905 marks this guild's sell records read after building the response (upstream ignores
//!   the save result; here the read flags change only when the persist callback succeeds).
//! - List/Unlist/Buy/Update and expiry follow upstream order and arithmetic: price must be a
//!   positive multiple of `price_adjust[0]` inside `[max(0, avg - step*low), avg + step*high]`;
//!   count is positive and a multiple of `sell_step`; one guild holds at most `stall_count`
//!   booths and lists at most once per `list_cooldown_sec`; unlisting/updating/purchasing
//!   refunds or grants materials up to `GuildMaterialsMax` with excess discarded when
//!   `confirm` is true (otherwise `Parameter`); buys match same-price active stalls of other
//!   guilds FIFO by `(CreatedMs, Id ordinal)`, charge the buyer `unitPrice * count` Guild
//!   Funds (104), pay each seller `amount - trunc(amount * feeRate / 10000)` Guild Funds, and
//!   append one `order-*` trade per fill, keeping the last 168 Unix-hour price buckets and the
//!   configured recent-price window.
//! - Every state change is staged on a copy. The caller's callback performs payment,
//!   material delivery/refund, guild balance persistence and the market save; when it returns
//!   false the runtime state is untouched and the response reports `GuildMissing` (upstream's
//!   failed `SaveMarketAsync` result). Failed callbacks never consume `NextId` or reorder stalls.
//!
//! LoopState integration in this module adapts 83900-83906/83908, loads and saves the
//! singleton SQLite `guild_market` blob (corrupt bytes fail closed), runs `expire_due`
//! before every request, commits guild funds/materials, market state and the economy
//! receipt atomically, pushes 32231 `GuildBaseInfoChangeNtf` resource updates, and sends
//! 83907 `BlackMarketSellRecordNtf` to online seller-guild members after a buy. The
//! upstream 32214 guild purchase log is not wired: `32214` is
//! `TT_GUILD_MEMBER_CHANGE_NTF` (`GuildMemberInfoChangeNtf`), not a guild news/event log,
//! and no GuildLog cfg id/params exist for market trades, so no invented log entry is
//! written or pushed. Requires `ro3-proto`'s `MG_GuildBlackMarket.proto` bindings; a
//! missing binding is a compile failure rather than a silently invented message shape.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

use prost::Message;
use ro3_data::{int_value, GameData};
use ro3_db::guild_market::{GuildMarketBalanceUpdate, GuildMarketStore};
use ro3_db::EconomyCommit;
use ro3_proto::romsg::{
    BlackMarketBigStack, BlackMarketBoothInfo, BlackMarketBuyRecordInfo,
    BlackMarketPriceHistoryInfo, BlackMarketSellRecordInfo, BlackMarketSellRecordNtf,
    BuyBlackMarketItemReq, BuyBlackMarketItemRsp, GetBlackMarketBoothReq, GetBlackMarketBoothRsp,
    GetBlackMarketBuyRecordsReq, GetBlackMarketBuyRecordsRsp, GetBlackMarketItemsReq,
    GetBlackMarketItemsRsp, GetBlackMarketSellRecordsReq, GetBlackMarketSellRecordsRsp,
    GuildBaseInfoChangeNtf, GuildResource, ListOnBlackMarketReq, ListOnBlackMarketRsp,
    UnlistFromBlackMarketReq, UnlistFromBlackMarketRsp, UpdateBlackMarketBoothReq,
    UpdateBlackMarketBoothRsp,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::warn;

use crate::{LoopState, RoleInWorld};

/// `MG_Define.proto`: `TT_GET_BLACK_MARKET_BOOTH` (83900).
pub(crate) const MSG_MARKET_BOOTH: u32 = 83900;
/// `MG_Define.proto`: `TT_LIST_ON_BLACK_MARKET` (83901).
pub(crate) const MSG_MARKET_LIST: u32 = 83901;
/// `MG_Define.proto`: `TT_UNLIST_FROM_BLACK_MARKET` (83902).
pub(crate) const MSG_MARKET_UNLIST: u32 = 83902;
/// `MG_Define.proto`: `TT_GET_BLACK_MARKET_ITEMS` (83903).
pub(crate) const MSG_MARKET_ITEMS: u32 = 83903;
/// `MG_Define.proto`: `TT_BUY_BLACK_MARKET_ITEM` (83904).
pub(crate) const MSG_MARKET_BUY: u32 = 83904;
/// `MG_Define.proto`: `TT_GET_BLACK_MARKET_SELL_RECORDS` (83905).
pub(crate) const MSG_MARKET_SELL_RECORDS: u32 = 83905;
/// `MG_Define.proto`: `TT_GET_BLACK_MARKET_BUY_RECORDS` (83906).
pub(crate) const MSG_MARKET_BUY_RECORDS: u32 = 83906;
/// `MG_Define.proto`: `TT_BLACK_MARKET_SELL_RECORD_NTF` (83907).
pub(crate) const MSG_MARKET_SELL_RECORD_NTF: u32 = 83907;
/// `MG_Define.proto`: `TT_UPDATE_BLACK_MARKET_BOOTH` (83908).
pub(crate) const MSG_MARKET_UPDATE: u32 = 83908;

/// `GuildWartimeService.Market.cs`: `MarketFunction = 78` (FunctionConfig: Guild Black Market).
pub(crate) const MARKET_FUNCTION_ID: i64 = 78;
/// `GuildWartimeService.Market.cs`: `GuildRight.BlackMarket` (`GuildPermissionConfig` 25).
pub(crate) const MARKET_RIGHT_BLACK_MARKET: i64 = 25;
/// `GuildService.GuildMaterialItem`: LC_GuildHelper.GUILD_MATERIALS_ITEM_ID (materials 126).
pub(crate) const GUILD_MATERIAL_ITEM: i64 = 126;
/// `GuildStatus.Normal`.
pub(crate) const GUILD_STATUS_NORMAL: i32 = 2;

/// `ErrorCodes.Unknown`.
pub(crate) const ERROR_UNKNOWN: i32 = 24;
/// `ErrorCodes.FeatureUnavailable`.
pub(crate) const ERROR_FEATURE_UNAVAILABLE: i32 = 28;
/// `ErrorCodes.Parameter`.
pub(crate) const ERROR_PARAMETER: i32 = 82;
/// `ErrorCodes.ItemsShort`.
pub(crate) const ERROR_ITEMS_SHORT: i32 = 154;
/// `ErrorCodes.Cooldown`.
pub(crate) const ERROR_COOLDOWN: i32 = 161;
/// `ErrorCodes.GuildFull`.
pub(crate) const ERROR_GUILD_FULL: i32 = 453;
/// `ErrorCodes.NotInGuild`.
pub(crate) const ERROR_NOT_IN_GUILD: i32 = 462;
/// `ErrorCodes.GuildMissing`.
pub(crate) const ERROR_GUILD_MISSING: i32 = 464;
/// `ErrorCodes.GuildPermission`.
pub(crate) const ERROR_GUILD_PERMISSION: i32 = 466;
/// `ErrorCodes.GuildFundsShort`.
pub(crate) const ERROR_GUILD_FUNDS_SHORT: i32 = 484;

const DEFAULT_RECENT_AVG_PRICE: i64 = 100;
const MAX_PRICE_HISTORY: usize = 168;
/// Keep the singleton trade ledger bounded while retaining the most recent fills.
const MAX_TRADE_HISTORY: usize = 1_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MarketConfig {
    /// Required tables and present values parsed without error. False fails every request closed.
    pub valid: bool,
    pub price_adjust: Vec<i64>,
    pub sell_step: i64,
    pub stall_count: i64,
    pub list_cooldown_sec: i64,
    pub delay_sec: i64,
    pub item_valid_sec: i64,
    pub fee_rate: i64,
    pub recent_avg_sample: i64,
    pub materials_max: i64,
}

fn public_param<'a>(data: &'a GameData, key: &str) -> Option<&'a Value> {
    let row = data.table("PublicParamConfig").get(key)?;
    if row.is_object() {
        row.get("_kValue")
    } else {
        Some(row)
    }
}

fn parse_param_i64(data: &GameData, key: &str) -> Result<Option<i64>, ()> {
    match public_param(data, key) {
        None => Ok(None),
        Some(value) => int_value(value).map(Some).ok_or(()),
    }
}

fn parse_param_i64_array(data: &GameData, key: &str) -> Result<Option<Vec<i64>>, ()> {
    match public_param(data, key) {
        None => Ok(None),
        Some(Value::Array(items)) => items
            .iter()
            .map(int_value)
            .collect::<Option<Vec<_>>>()
            .map(Some)
            .ok_or(()),
        Some(_) => Err(()),
    }
}

fn guild_setting<'a>(data: &'a GameData, key: &str) -> Option<&'a Value> {
    let row = data.table("GuildSettingConfig").get(key)?;
    if row.is_object() {
        row.get("_kValue")
    } else {
        Some(row)
    }
}

fn parse_materials_max(data: &GameData) -> Result<Option<i64>, ()> {
    match guild_setting(data, "GuildMaterialsMax") {
        None => Ok(None),
        Some(value) => int_value(value)
            .filter(|value| *value >= 0)
            .map(Some)
            .ok_or(()),
    }
}

impl MarketConfig {
    /// Parses the upstream booth/commodity settings. Missing keys keep upstream `??` defaults;
    /// a missing required table or malformed present value sets `valid = false`.
    pub(crate) fn from_data(data: &GameData) -> Self {
        let mut valid = data.has_table("PublicParamConfig") && data.has_table("GuildSettingConfig");

        let price_adjust = match parse_param_i64_array(data, "BlackMarketPriceAdjust") {
            Ok(Some(value)) => value,
            Ok(None) => vec![500, 4, 4],
            Err(()) => {
                valid = false;
                vec![500, 4, 4]
            }
        };
        fn param_or(data: &GameData, key: &str, fallback: i64, valid: &mut bool) -> i64 {
            match parse_param_i64(data, key) {
                Ok(Some(value)) => value,
                Ok(None) => fallback,
                Err(()) => {
                    *valid = false;
                    fallback
                }
            }
        }
        let sell_step = param_or(data, "BlackMarketSellStep", 10, &mut valid);
        let stall_count = param_or(data, "BlackMarketStallCount", 6, &mut valid);
        let list_cooldown_sec = param_or(data, "BlackMarketListCooldownSec", 1, &mut valid);
        let item_valid_sec = param_or(data, "BlackMarketItemValidSec", 86_400, &mut valid);
        let fee_rate = param_or(data, "BlackMarketFeeRate", 250, &mut valid);
        if fee_rate < 0 {
            valid = false;
        }
        let recent_avg_sample = param_or(data, "BlackMarketRecentAvgSample", 10, &mut valid);
        let delay_range = match parse_param_i64_array(data, "BlackMarketDelayRangeSec") {
            Ok(Some(value)) => value,
            Ok(None) => vec![300, 600],
            Err(()) => {
                valid = false;
                vec![300, 600]
            }
        };
        let delay_sec = delay_range.first().copied().unwrap_or(300).max(0);
        let materials_max = match parse_materials_max(data) {
            Ok(Some(value)) => value,
            Ok(None) => 1_000_000,
            Err(()) => {
                valid = false;
                1_000_000
            }
        };
        Self {
            valid,
            price_adjust,
            sell_step,
            stall_count,
            list_cooldown_sec,
            delay_sec,
            item_valid_sec,
            fee_rate,
            recent_avg_sample,
            materials_max,
        }
    }

    /// Upstream `Math.Clamp(pub.BlackMarketRecentAvgSample ?? 10, 1, 1000)`.
    fn price_sample_window(&self) -> usize {
        self.recent_avg_sample.clamp(1, 1000) as usize
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "PascalCase")]
pub(crate) struct MarketState {
    pub next_id: i64,
    pub recent_avg_price: i64,
    pub recent_prices: Vec<i64>,
    pub price_history: Vec<MarketPrice>,
    pub stalls: Vec<MarketStall>,
    pub recovery_stalls: Vec<MarketStall>,
    pub trades: Vec<MarketTrade>,
    pub last_listed_ms: BTreeMap<i64, i64>,
}

impl Default for MarketState {
    fn default() -> Self {
        Self {
            next_id: 0,
            recent_avg_price: DEFAULT_RECENT_AVG_PRICE,
            recent_prices: Vec::new(),
            price_history: Vec::new(),
            stalls: Vec::new(),
            recovery_stalls: Vec::new(),
            trades: Vec::new(),
            last_listed_ms: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "PascalCase")]
pub(crate) struct MarketPrice {
    pub average: i64,
    pub date_hour: i32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "PascalCase")]
pub(crate) struct MarketStall {
    pub id: String,
    pub guild_id: i64,
    pub unit_price: i64,
    pub total_count: i64,
    pub remain_count: i64,
    pub created_ms: i64,
    pub available_ms: i64,
    pub expires_ms: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "PascalCase")]
pub(crate) struct MarketTrade {
    pub id: String,
    pub seller_guild_id: i64,
    pub buyer_guild_id: i64,
    pub unit_price: i64,
    pub count: i64,
    pub fee: i64,
    pub time_ms: i64,
    pub read: bool,
}

fn trim_trade_history(trades: &mut Vec<MarketTrade>) {
    if trades.len() > MAX_TRADE_HISTORY {
        let drop = trades.len() - MAX_TRADE_HISTORY;
        trades.drain(0..drop);
    }
}

/// Purely held market book. Intended `LoopState` field:
/// `guild_market: guild_market::MarketRuntime` (default).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct MarketRuntime {
    market: MarketState,
}

impl MarketRuntime {
    pub(crate) fn new(market: MarketState) -> Self {
        Self { market }
    }

    pub(crate) fn market(&self) -> &MarketState {
        &self.market
    }

    pub(crate) fn load_market(&mut self, mut market: MarketState) {
        trim_trade_history(&mut market.trades);
        self.market = market;
    }

    pub(crate) fn market_mut(&mut self) -> &mut MarketState {
        &mut self.market
    }
}

/// Calling guild as upstream `GuildStore.State` sees it. `members` maps role id to
/// `Official`; `rights` is the persisted `(right, officials)` table.
#[derive(Debug, Clone)]
pub(crate) struct MarketCallerGuild<'a> {
    pub id: i64,
    pub status: i32,
    pub materials: i64,
    pub money: i64,
    pub members: &'a BTreeMap<i64, i64>,
    pub rights: &'a [(i64, Vec<i64>)],
}

#[derive(Debug, Clone)]
pub(crate) struct MarketCaller<'a> {
    pub role_id: i64,
    pub function_open: bool,
    pub guild: Option<MarketCallerGuild<'a>>,
}

impl MarketCaller<'_> {
    /// Upstream `Own(s)` + membership check.
    fn own_guild(&self) -> Option<&MarketCallerGuild<'_>> {
        self.guild
            .as_ref()
            .filter(|guild| guild.members.contains_key(&self.role_id))
    }

    fn gate(&self, config: &MarketConfig, mutation: bool) -> i32 {
        if !config.valid {
            return ERROR_FEATURE_UNAVAILABLE;
        }
        let Some(guild) = self.own_guild() else {
            return ERROR_NOT_IN_GUILD;
        };
        if guild.status != GUILD_STATUS_NORMAL {
            return ERROR_FEATURE_UNAVAILABLE;
        }
        if !self.function_open {
            return ERROR_FEATURE_UNAVAILABLE;
        }
        if mutation {
            let official = guild.members[&self.role_id];
            let allowed = official == 1
                || guild.rights.iter().any(|(right, officials)| {
                    *right == MARKET_RIGHT_BLACK_MARKET && officials.contains(&official)
                });
            if !allowed {
                return ERROR_GUILD_PERMISSION;
            }
        }
        0
    }
}

/// Snapshot of another guild's balances for seller credits or expiry refunds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MarketGuildAccount {
    pub guild_id: i64,
    pub materials: i64,
    pub money: i64,
}

/// One guild's resulting balance after a commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MarketBalanceChange {
    pub guild_id: i64,
    pub materials_before: i64,
    pub materials_after: i64,
    pub money_before: i64,
    pub money_after: i64,
    pub discarded: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ListTerms {
    pub guild_id: i64,
    pub stall_id: String,
    pub unit_price: i64,
    pub count: i64,
    pub listed_at_ms: i64,
    pub available_ms: i64,
    pub expires_ms: i64,
    pub materials_before: i64,
    pub materials_after: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnlistTerms {
    pub guild_id: i64,
    pub stall_id: String,
    pub remain_count: i64,
    pub materials_before: i64,
    pub materials_after: i64,
    pub discarded: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UpdateTerms {
    pub guild_id: i64,
    pub stall_id: String,
    pub unit_price: i64,
    pub count: i64,
    pub difference: i64,
    pub materials_before: i64,
    pub materials_after: i64,
    pub discarded: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BuyFill {
    pub stall_id: String,
    pub seller_guild_id: i64,
    pub count: i64,
    pub amount: i64,
    pub fee: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BuyTerms {
    pub buyer_guild_id: i64,
    pub unit_price: i64,
    pub buy_count: i64,
    pub total: i64,
    pub total_fees: i64,
    pub discarded: i64,
    pub traded_at_ms: i64,
    pub fills: Vec<BuyFill>,
    pub buyer_change: MarketBalanceChange,
    pub seller_changes: Vec<MarketBalanceChange>,
    pub trades: Vec<MarketTrade>,
    pub notify_sell_record_guilds: Vec<i64>,
    pub resource_changed_guilds: Vec<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExpireTerms {
    pub now_ms: i64,
    pub cap: i64,
    pub expired_stall_ids: Vec<String>,
    pub removed_stalls: Vec<MarketStall>,
    pub recovery_stalls: Vec<MarketStall>,
    pub guild_changes: Vec<MarketBalanceChange>,
    pub discarded: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SellRecordsReadTerms {
    pub guild_id: i64,
    pub order_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ListOutcome {
    pub response: ListOnBlackMarketRsp,
    pub terms: Option<ListTerms>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct UnlistOutcome {
    pub response: UnlistFromBlackMarketRsp,
    pub terms: Option<UnlistTerms>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct UpdateOutcome {
    pub response: UpdateBlackMarketBoothRsp,
    pub terms: Option<UpdateTerms>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct BuyOutcome {
    pub response: BuyBlackMarketItemRsp,
    pub terms: Option<BuyTerms>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExpireOutcome {
    pub result: i32,
    pub committed: bool,
    pub terms: Option<ExpireTerms>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SellRecordsOutcome {
    pub response: GetBlackMarketSellRecordsRsp,
    pub marked_read: bool,
    pub read_terms: Option<SellRecordsReadTerms>,
}

fn check_market_price(config: &MarketConfig, market: &MarketState, price: i64) -> i32 {
    let adjust = &config.price_adjust;
    if adjust.len() < 3 || adjust[0] <= 0 || price <= 0 || price % adjust[0] != 0 {
        return ERROR_PARAMETER;
    }
    let step = i128::from(adjust[0]);
    let lower = (i128::from(market.recent_avg_price) - step * i128::from(adjust[1])).max(0);
    let upper = i128::from(market.recent_avg_price) + step * i128::from(adjust[2]);
    let price = i128::from(price);
    if price >= lower && price <= upper {
        0
    } else {
        ERROR_PARAMETER
    }
}

fn price_history_infos(market: &MarketState) -> Vec<BlackMarketPriceHistoryInfo> {
    market
        .price_history
        .iter()
        .map(|price| BlackMarketPriceHistoryInfo {
            avg_price: price.average,
            date_hour: price.date_hour,
        })
        .collect()
}

fn record_market_price_sample(
    market: &mut MarketState,
    config: &MarketConfig,
    unit_price: i64,
    traded_at_ms: i64,
) {
    market.recent_prices.push(unit_price);
    let limit = config.price_sample_window();
    while market.recent_prices.len() > limit {
        market.recent_prices.remove(0);
    }
    let sum: i128 = market
        .recent_prices
        .iter()
        .map(|value| i128::from(*value))
        .sum();
    market.recent_avg_price = (sum / market.recent_prices.len() as i128) as i64;
    let hour = traded_at_ms / 3_600_000;
    let date_hour = hour as i32;
    if market
        .price_history
        .last()
        .is_some_and(|last| last.date_hour == date_hour)
    {
        if let Some(last) = market.price_history.last_mut() {
            last.average = market.recent_avg_price;
        }
    } else {
        market.price_history.push(MarketPrice {
            average: market.recent_avg_price,
            date_hour,
        });
    }
    if market.price_history.len() > MAX_PRICE_HISTORY {
        let drop = market.price_history.len() - MAX_PRICE_HISTORY;
        market.price_history.drain(0..drop);
    }
}

impl MarketRuntime {
    /// 83900: own booths, recent average and price history. Gate is read-only.
    pub(crate) fn booth(
        &self,
        config: &MarketConfig,
        caller: &MarketCaller<'_>,
    ) -> GetBlackMarketBoothRsp {
        if !config.valid {
            return GetBlackMarketBoothRsp {
                result: ERROR_FEATURE_UNAVAILABLE,
                ..Default::default()
            };
        }
        let gate = caller.gate(config, false);
        let booths: Vec<BlackMarketBoothInfo> = caller
            .own_guild()
            .map(|guild| {
                self.market
                    .stalls
                    .iter()
                    .filter(|stall| stall.guild_id == guild.id)
                    .map(|stall| BlackMarketBoothInfo {
                        stall_unique_id: stall.id.clone(),
                        unit_price: stall.unit_price,
                        total_count: stall.total_count,
                        remain_count: stall.remain_count,
                        expire_time_ms: stall.expires_ms,
                        display_available_time_ms: stall.available_ms,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let result = if gate != 0 {
            gate
        } else if booths.is_empty() {
            ERROR_GUILD_MISSING
        } else {
            0
        };
        GetBlackMarketBoothRsp {
            result,
            price_history: price_history_infos(&self.market),
            booths,
            recent_avg_price: self.market.recent_avg_price,
        }
    }

    /// 83903: aggregate active offers by unit price, ascending.
    pub(crate) fn items(
        &self,
        config: &MarketConfig,
        caller: &MarketCaller<'_>,
        now_ms: i64,
    ) -> GetBlackMarketItemsRsp {
        if !config.valid {
            return GetBlackMarketItemsRsp {
                result: ERROR_FEATURE_UNAVAILABLE,
                ..Default::default()
            };
        }
        let gate = caller.gate(config, false);
        let mut stacked: BTreeMap<i64, i64> = BTreeMap::new();
        for stall in self.market.stalls.iter().filter(|stall| {
            stall.available_ms <= now_ms && stall.expires_ms > now_ms && stall.remain_count > 0
        }) {
            *stacked.entry(stall.unit_price).or_insert(0) += stall.remain_count;
        }
        let items: Vec<BlackMarketBigStack> = stacked
            .into_iter()
            .map(|(unit_price, total_remain_count)| BlackMarketBigStack {
                unit_price,
                total_remain_count,
            })
            .collect();
        let result = if gate != 0 {
            gate
        } else if items.is_empty() {
            ERROR_GUILD_MISSING
        } else {
            0
        };
        GetBlackMarketItemsRsp {
            result,
            price_history: price_history_infos(&self.market),
            items,
            recent_avg_price: self.market.recent_avg_price,
        }
    }

    /// 83901: list guild materials on the black market.
    pub(crate) fn list(
        &mut self,
        config: &MarketConfig,
        caller: &MarketCaller<'_>,
        req: &ListOnBlackMarketReq,
        now_ms: i64,
        commit: &mut dyn FnMut(&ListTerms) -> bool,
    ) -> ListOutcome {
        let gate = caller.gate(config, true);
        if gate != 0 {
            return ListOutcome {
                response: ListOnBlackMarketRsp { result: gate },
                terms: None,
            };
        }
        let guild = caller.own_guild().expect("gate validated guild");
        let mut code = check_market_price(config, &self.market, req.unit_price);
        if code == 0
            && (config.sell_step <= 0 || req.count <= 0 || req.count % config.sell_step != 0)
        {
            code = ERROR_PARAMETER;
        }
        if code == 0
            && self
                .market
                .stalls
                .iter()
                .filter(|stall| stall.guild_id == guild.id)
                .count() as i64
                >= config.stall_count
        {
            code = ERROR_GUILD_FULL;
        }
        let cooldown_ms = config.list_cooldown_sec.saturating_mul(1_000);
        if code == 0
            && self
                .market
                .last_listed_ms
                .get(&guild.id)
                .copied()
                .unwrap_or(0)
                .saturating_add(cooldown_ms)
                > now_ms
        {
            code = ERROR_COOLDOWN;
        }
        if code == 0 && guild.materials < req.count {
            code = ERROR_ITEMS_SHORT;
        }
        if code == 0 {
            let next_id = match self.market.next_id.checked_add(1) {
                Some(value) => value,
                None => {
                    return ListOutcome {
                        response: ListOnBlackMarketRsp {
                            result: ERROR_PARAMETER,
                        },
                        terms: None,
                    }
                }
            };
            let delay_ms = match config.delay_sec.checked_mul(1_000) {
                Some(value) => value,
                None => {
                    return ListOutcome {
                        response: ListOnBlackMarketRsp {
                            result: ERROR_PARAMETER,
                        },
                        terms: None,
                    }
                }
            };
            let valid_ms = match config.item_valid_sec.checked_mul(1_000) {
                Some(value) => value,
                None => {
                    return ListOutcome {
                        response: ListOnBlackMarketRsp {
                            result: ERROR_PARAMETER,
                        },
                        terms: None,
                    }
                }
            };
            let (Some(available_ms), Some(expires_ms)) =
                (now_ms.checked_add(delay_ms), now_ms.checked_add(valid_ms))
            else {
                return ListOutcome {
                    response: ListOnBlackMarketRsp {
                        result: ERROR_PARAMETER,
                    },
                    terms: None,
                };
            };
            let stall_id = format!("stall-{next_id}");
            let terms = ListTerms {
                guild_id: guild.id,
                stall_id: stall_id.clone(),
                unit_price: req.unit_price,
                count: req.count,
                listed_at_ms: now_ms,
                available_ms,
                expires_ms,
                materials_before: guild.materials,
                materials_after: guild.materials - req.count,
            };
            if !commit(&terms) {
                return ListOutcome {
                    response: ListOnBlackMarketRsp {
                        result: ERROR_GUILD_MISSING,
                    },
                    terms: Some(terms),
                };
            }
            let mut next = self.market.clone();
            next.next_id = next_id;
            next.stalls.push(MarketStall {
                id: stall_id,
                guild_id: guild.id,
                unit_price: req.unit_price,
                total_count: req.count,
                remain_count: req.count,
                created_ms: now_ms,
                available_ms,
                expires_ms,
            });
            next.last_listed_ms.insert(guild.id, now_ms);
            self.market = next;
            return ListOutcome {
                response: ListOnBlackMarketRsp { result: 0 },
                terms: Some(terms),
            };
        }
        ListOutcome {
            response: ListOnBlackMarketRsp { result: code },
            terms: None,
        }
    }

    /// 83902: take a booth down and return its remaining escrow materials.
    pub(crate) fn unlist(
        &mut self,
        config: &MarketConfig,
        caller: &MarketCaller<'_>,
        req: &UnlistFromBlackMarketReq,
        commit: &mut dyn FnMut(&UnlistTerms) -> bool,
    ) -> UnlistOutcome {
        let gate = caller.gate(config, true);
        if gate != 0 {
            return UnlistOutcome {
                response: UnlistFromBlackMarketRsp { result: gate },
                terms: None,
            };
        }
        let guild = caller.own_guild().expect("gate validated guild");
        let Some(stall) = self
            .market
            .stalls
            .iter()
            .find(|stall| stall.id == req.stall_unique_id && stall.guild_id == guild.id)
            .cloned()
        else {
            return UnlistOutcome {
                response: UnlistFromBlackMarketRsp {
                    result: ERROR_PARAMETER,
                },
                terms: None,
            };
        };
        let cap = i128::from(config.materials_max);
        let before = i128::from(guild.materials);
        let remain = i128::from(stall.remain_count);
        if !req.confirm && before > cap - remain {
            return UnlistOutcome {
                response: UnlistFromBlackMarketRsp {
                    result: ERROR_PARAMETER,
                },
                terms: None,
            };
        }
        let total = before + remain;
        let after = total.min(cap);
        let discarded = total - after;
        let (Ok(materials_after), Ok(discarded)) = (i64::try_from(after), i64::try_from(discarded))
        else {
            return UnlistOutcome {
                response: UnlistFromBlackMarketRsp {
                    result: ERROR_PARAMETER,
                },
                terms: None,
            };
        };
        let terms = UnlistTerms {
            guild_id: guild.id,
            stall_id: stall.id.clone(),
            remain_count: stall.remain_count,
            materials_before: guild.materials,
            materials_after,
            discarded,
        };
        if !commit(&terms) {
            return UnlistOutcome {
                response: UnlistFromBlackMarketRsp {
                    result: ERROR_GUILD_MISSING,
                },
                terms: Some(terms),
            };
        }
        let mut next = self.market.clone();
        next.stalls
            .retain(|candidate| candidate.id != stall.id || candidate.guild_id != stall.guild_id);
        self.market = next;
        UnlistOutcome {
            response: UnlistFromBlackMarketRsp { result: 0 },
            terms: Some(terms),
        }
    }

    /// 83908: change a booth's price and remaining count, settling the escrow difference.
    pub(crate) fn update(
        &mut self,
        config: &MarketConfig,
        caller: &MarketCaller<'_>,
        req: &UpdateBlackMarketBoothReq,
        commit: &mut dyn FnMut(&UpdateTerms) -> bool,
    ) -> UpdateOutcome {
        let gate = caller.gate(config, true);
        if gate != 0 {
            return UpdateOutcome {
                response: UpdateBlackMarketBoothRsp { result: gate },
                terms: None,
            };
        }
        let guild = caller.own_guild().expect("gate validated guild");
        let Some(stall_index) = self
            .market
            .stalls
            .iter()
            .position(|stall| stall.id == req.stall_unique_id && stall.guild_id == guild.id)
        else {
            return UpdateOutcome {
                response: UpdateBlackMarketBoothRsp {
                    result: ERROR_PARAMETER,
                },
                terms: None,
            };
        };
        let stall = self.market.stalls[stall_index].clone();
        let mut code = check_market_price(config, &self.market, req.unit_price);
        if code == 0
            && (config.sell_step <= 0 || req.count <= 0 || req.count % config.sell_step != 0)
        {
            code = ERROR_PARAMETER;
        }
        let difference = match req.count.checked_sub(stall.remain_count) {
            Some(value) => value,
            None => {
                code = ERROR_PARAMETER;
                0
            }
        };
        if code == 0 && difference > 0 && guild.materials < difference {
            code = ERROR_ITEMS_SHORT;
        }
        let cap = i128::from(config.materials_max);
        let before = i128::from(guild.materials);
        let diff = i128::from(difference);
        if code == 0 && difference < 0 && !req.confirm && before > cap + diff {
            code = ERROR_PARAMETER;
        }
        if code != 0 {
            return UpdateOutcome {
                response: UpdateBlackMarketBoothRsp { result: code },
                terms: None,
            };
        }
        let total = before - diff;
        let after = if difference > 0 {
            total
        } else {
            total.min(cap)
        };
        let discarded = if difference > 0 { 0 } else { total - after };
        let Some(total_count) = stall.total_count.checked_add(difference) else {
            return UpdateOutcome {
                response: UpdateBlackMarketBoothRsp {
                    result: ERROR_PARAMETER,
                },
                terms: None,
            };
        };
        let (Ok(materials_after), Ok(discarded)) = (i64::try_from(after), i64::try_from(discarded))
        else {
            return UpdateOutcome {
                response: UpdateBlackMarketBoothRsp {
                    result: ERROR_PARAMETER,
                },
                terms: None,
            };
        };
        let terms = UpdateTerms {
            guild_id: guild.id,
            stall_id: stall.id.clone(),
            unit_price: req.unit_price,
            count: req.count,
            difference,
            materials_before: guild.materials,
            materials_after,
            discarded,
        };
        if !commit(&terms) {
            return UpdateOutcome {
                response: UpdateBlackMarketBoothRsp {
                    result: ERROR_GUILD_MISSING,
                },
                terms: Some(terms),
            };
        }
        let mut next = self.market.clone();
        let next_stall = &mut next.stalls[stall_index];
        next_stall.unit_price = req.unit_price;
        next_stall.total_count = total_count;
        next_stall.remain_count = req.count;
        self.market = next;
        UpdateOutcome {
            response: UpdateBlackMarketBoothRsp { result: 0 },
            terms: Some(terms),
        }
    }

    /// 83904: buy guild materials from the cheapest matching active booths FIFO.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn buy(
        &mut self,
        config: &MarketConfig,
        caller: &MarketCaller<'_>,
        req: &BuyBlackMarketItemReq,
        now_ms: i64,
        seller_lookup: &dyn Fn(i64) -> Option<MarketGuildAccount>,
        commit: &mut dyn FnMut(&BuyTerms) -> bool,
    ) -> BuyOutcome {
        let gate = caller.gate(config, true);
        if gate != 0 {
            return BuyOutcome {
                response: BuyBlackMarketItemRsp { result: gate },
                terms: None,
            };
        }
        let guild = caller.own_guild().expect("gate validated guild");
        let mut code = if req.unit_price <= 0 || req.buy_count <= 0 {
            ERROR_PARAMETER
        } else {
            0
        };
        let mut eligible: Vec<usize> = self
            .market
            .stalls
            .iter()
            .enumerate()
            .filter(|(_, stall)| {
                stall.unit_price == req.unit_price
                    && stall.available_ms <= now_ms
                    && stall.expires_ms > now_ms
                    && stall.remain_count > 0
                    && stall.guild_id != guild.id
            })
            .map(|(index, _)| index)
            .collect();
        eligible.sort_by(|left, right| {
            let a = &self.market.stalls[*left];
            let b = &self.market.stalls[*right];
            (a.created_ms, a.id.as_str()).cmp(&(b.created_ms, b.id.as_str()))
        });
        let available: i128 = eligible
            .iter()
            .map(|index| i128::from(self.market.stalls[*index].remain_count))
            .sum();
        if code == 0 && available < i128::from(req.buy_count) {
            code = ERROR_ITEMS_SHORT;
        }
        let total = if code == 0 {
            match req.unit_price.checked_mul(req.buy_count) {
                Some(value) => value,
                None => {
                    code = ERROR_PARAMETER;
                    0
                }
            }
        } else {
            0
        };
        if code == 0 && guild.money < total {
            code = ERROR_GUILD_FUNDS_SHORT;
        }
        let cap = i128::from(config.materials_max);
        let materials_before = i128::from(guild.materials);
        if code == 0 && !req.confirm && materials_before > cap - i128::from(req.buy_count) {
            code = ERROR_PARAMETER;
        }
        if code != 0 {
            return BuyOutcome {
                response: BuyBlackMarketItemRsp { result: code },
                terms: None,
            };
        }

        let mut remaining = req.buy_count;
        let mut fills = Vec::new();
        let mut sellers: BTreeMap<i64, MarketGuildAccount> = BTreeMap::new();
        let mut seller_order = Vec::new();
        let mut seller_credits: BTreeMap<i64, i128> = BTreeMap::new();
        let mut total_fees = 0_i64;
        for index in eligible {
            if remaining == 0 {
                break;
            }
            let stall = self.market.stalls[index].clone();
            let count = remaining.min(stall.remain_count);
            if let std::collections::btree_map::Entry::Vacant(entry) = sellers.entry(stall.guild_id)
            {
                let Some(account) = seller_lookup(stall.guild_id) else {
                    return BuyOutcome {
                        response: BuyBlackMarketItemRsp {
                            result: ERROR_GUILD_MISSING,
                        },
                        terms: None,
                    };
                };
                seller_order.push(stall.guild_id);
                entry.insert(account);
            }
            let Some(amount) = count.checked_mul(req.unit_price) else {
                return BuyOutcome {
                    response: BuyBlackMarketItemRsp {
                        result: ERROR_PARAMETER,
                    },
                    terms: None,
                };
            };
            let fee_product = i128::from(amount) * i128::from(config.fee_rate);
            let fee = fee_product / 10_000;
            let Ok(fee) = i64::try_from(fee) else {
                return BuyOutcome {
                    response: BuyBlackMarketItemRsp {
                        result: ERROR_PARAMETER,
                    },
                    terms: None,
                };
            };
            let Some(next_fees) = total_fees.checked_add(fee) else {
                return BuyOutcome {
                    response: BuyBlackMarketItemRsp {
                        result: ERROR_PARAMETER,
                    },
                    terms: None,
                };
            };
            total_fees = next_fees;
            *seller_credits.entry(stall.guild_id).or_insert(0) +=
                i128::from(amount) - i128::from(fee);
            fills.push(BuyFill {
                stall_id: stall.id.clone(),
                seller_guild_id: stall.guild_id,
                count,
                amount,
                fee,
            });
            remaining -= count;
        }
        let mut seller_changes = Vec::new();
        for guild_id in &seller_order {
            let account = sellers[guild_id];
            let credit = seller_credits.get(guild_id).copied().unwrap_or(0);
            if credit < 0 || credit > i128::from(i64::MAX) - i128::from(account.money) {
                return BuyOutcome {
                    response: BuyBlackMarketItemRsp {
                        result: ERROR_PARAMETER,
                    },
                    terms: None,
                };
            }
            seller_changes.push(MarketBalanceChange {
                guild_id: *guild_id,
                materials_before: account.materials,
                materials_after: account.materials,
                money_before: account.money,
                money_after: account.money + credit as i64,
                discarded: 0,
            });
        }
        let total_materials = materials_before + i128::from(req.buy_count);
        let materials_after = total_materials.min(cap);
        let discarded = total_materials - materials_after;
        let (Ok(materials_after), Ok(discarded)) =
            (i64::try_from(materials_after), i64::try_from(discarded))
        else {
            return BuyOutcome {
                response: BuyBlackMarketItemRsp {
                    result: ERROR_PARAMETER,
                },
                terms: None,
            };
        };
        let buyer_change = MarketBalanceChange {
            guild_id: guild.id,
            materials_before: guild.materials,
            materials_after,
            money_before: guild.money,
            money_after: guild.money - total,
            discarded,
        };
        let mut next = self.market.clone();
        let mut next_id = next.next_id;
        let mut trades = Vec::new();
        let mut remaining = req.buy_count;
        for fill in &fills {
            let stall = next
                .stalls
                .iter_mut()
                .find(|stall| stall.id == fill.stall_id && stall.guild_id == fill.seller_guild_id)
                .expect("validated fill references a stall");
            stall.remain_count -= fill.count;
            let Some(id) = next_id.checked_add(1) else {
                return BuyOutcome {
                    response: BuyBlackMarketItemRsp {
                        result: ERROR_PARAMETER,
                    },
                    terms: None,
                };
            };
            next_id = id;
            trades.push(MarketTrade {
                id: format!("order-{id}"),
                seller_guild_id: fill.seller_guild_id,
                buyer_guild_id: guild.id,
                unit_price: req.unit_price,
                count: fill.count,
                fee: fill.fee,
                time_ms: now_ms,
                read: false,
            });
            remaining -= fill.count;
        }
        debug_assert_eq!(remaining, 0);
        next.next_id = next_id;
        next.stalls.retain(|stall| stall.remain_count != 0);
        next.trades.extend(trades.iter().cloned());
        trim_trade_history(&mut next.trades);
        record_market_price_sample(&mut next, config, req.unit_price, now_ms);
        let mut resource_changed_guilds = vec![guild.id];
        resource_changed_guilds.extend(seller_order.iter().copied());
        let terms = BuyTerms {
            buyer_guild_id: guild.id,
            unit_price: req.unit_price,
            buy_count: req.buy_count,
            total,
            total_fees,
            discarded,
            traded_at_ms: now_ms,
            fills: fills.clone(),
            buyer_change: buyer_change.clone(),
            seller_changes: seller_changes.clone(),
            trades: trades.clone(),
            notify_sell_record_guilds: seller_order.clone(),
            resource_changed_guilds,
        };
        if !commit(&terms) {
            return BuyOutcome {
                response: BuyBlackMarketItemRsp {
                    result: ERROR_GUILD_MISSING,
                },
                terms: Some(terms),
            };
        }
        self.market = next;
        BuyOutcome {
            response: BuyBlackMarketItemRsp { result: 0 },
            terms: Some(terms),
        }
    }

    /// 83905: sell records, descending by time; marks this guild's records read after the
    /// response is built when the persist callback succeeds (upstream saves and ignores result).
    pub(crate) fn sell_records(
        &mut self,
        config: &MarketConfig,
        caller: &MarketCaller<'_>,
        persist_read: &mut dyn FnMut(&SellRecordsReadTerms) -> bool,
    ) -> SellRecordsOutcome {
        if !config.valid {
            return SellRecordsOutcome {
                response: GetBlackMarketSellRecordsRsp {
                    result: ERROR_FEATURE_UNAVAILABLE,
                    ..Default::default()
                },
                marked_read: false,
                read_terms: None,
            };
        }
        let gate = caller.gate(config, false);
        let guild_id = caller.own_guild().map(|guild| guild.id);
        let mut records: Vec<usize> = self
            .market
            .trades
            .iter()
            .enumerate()
            .filter(|(_, trade)| Some(trade.seller_guild_id) == guild_id)
            .map(|(index, _)| index)
            .collect();
        records.sort_by(|left, right| {
            self.market.trades[*right]
                .time_ms
                .cmp(&self.market.trades[*left].time_ms)
        });
        let infos: Vec<BlackMarketSellRecordInfo> = records
            .iter()
            .map(|index| {
                let trade = &self.market.trades[*index];
                BlackMarketSellRecordInfo {
                    order_id: trade.id.clone(),
                    unit_price: trade.unit_price,
                    count: trade.count,
                    fee: trade.fee,
                    counterpart_guild_id: trade.buyer_guild_id,
                    trade_time_ms: trade.time_ms,
                    is_read: trade.read,
                }
            })
            .collect();
        let result = if gate != 0 {
            gate
        } else if infos.is_empty() {
            ERROR_GUILD_MISSING
        } else {
            0
        };
        let response = GetBlackMarketSellRecordsRsp {
            result,
            records: infos,
        };
        if gate == 0 && !records.is_empty() {
            let read_terms = SellRecordsReadTerms {
                guild_id: guild_id.expect("gate validated guild"),
                order_ids: records
                    .iter()
                    .map(|index| self.market.trades[*index].id.clone())
                    .collect(),
            };
            if persist_read(&read_terms) {
                for index in &records {
                    self.market.trades[*index].read = true;
                }
                return SellRecordsOutcome {
                    response,
                    marked_read: true,
                    read_terms: Some(read_terms),
                };
            }
            return SellRecordsOutcome {
                response,
                marked_read: false,
                read_terms: Some(read_terms),
            };
        }
        SellRecordsOutcome {
            response,
            marked_read: false,
            read_terms: None,
        }
    }

    /// 83906: buy records, descending by time (no read side effect).
    pub(crate) fn buy_records(
        &self,
        config: &MarketConfig,
        caller: &MarketCaller<'_>,
    ) -> GetBlackMarketBuyRecordsRsp {
        if !config.valid {
            return GetBlackMarketBuyRecordsRsp {
                result: ERROR_FEATURE_UNAVAILABLE,
                ..Default::default()
            };
        }
        let gate = caller.gate(config, false);
        let guild_id = caller.own_guild().map(|guild| guild.id);
        let mut records: Vec<&MarketTrade> = self
            .market
            .trades
            .iter()
            .filter(|trade| Some(trade.buyer_guild_id) == guild_id)
            .collect();
        records.sort_by_key(|left| std::cmp::Reverse(left.time_ms));
        let infos: Vec<BlackMarketBuyRecordInfo> = records
            .into_iter()
            .map(|trade| BlackMarketBuyRecordInfo {
                order_id: trade.id.clone(),
                unit_price: trade.unit_price,
                count: trade.count,
                trade_time_ms: trade.time_ms,
            })
            .collect();
        let result = if gate != 0 {
            gate
        } else if infos.is_empty() {
            ERROR_GUILD_MISSING
        } else {
            0
        };
        GetBlackMarketBuyRecordsRsp {
            result,
            records: infos,
        }
    }

    /// Upstream expiry reconciliation: expired stalls refund their remainder capped at
    /// `GuildMaterialsMax`; stalls whose guild no longer exists move to `RecoveryStalls`.
    pub(crate) fn expire_due(
        &mut self,
        config: &MarketConfig,
        now_ms: i64,
        guild_lookup: &dyn Fn(i64) -> Option<MarketGuildAccount>,
        commit: &mut dyn FnMut(&ExpireTerms) -> bool,
    ) -> ExpireOutcome {
        if !config.valid {
            return ExpireOutcome {
                result: ERROR_FEATURE_UNAVAILABLE,
                committed: false,
                terms: None,
            };
        }
        let mut accounts: BTreeMap<i64, Option<MarketGuildAccount>> = BTreeMap::new();
        let mut expired_indices = Vec::new();
        for (index, stall) in self.market.stalls.iter().enumerate() {
            let lookup = accounts
                .entry(stall.guild_id)
                .or_insert_with(|| guild_lookup(stall.guild_id));
            if stall.expires_ms <= now_ms || lookup.is_none() {
                expired_indices.push(index);
            }
        }
        if expired_indices.is_empty() {
            return ExpireOutcome {
                result: 0,
                committed: false,
                terms: None,
            };
        }
        let mut removed_stalls = Vec::new();
        let mut recovery_stalls = Vec::new();
        let mut expired_stall_ids = Vec::new();
        let mut guild_order = Vec::new();
        let mut running: BTreeMap<i64, (MarketGuildAccount, i64, i64)> = BTreeMap::new();
        let mut discarded_total = 0_i64;
        let cap = i128::from(config.materials_max);
        for index in &expired_indices {
            let stall = self.market.stalls[*index].clone();
            removed_stalls.push(stall.clone());
            expired_stall_ids.push(stall.id.clone());
            let Some(account) = accounts.get(&stall.guild_id).copied().flatten() else {
                recovery_stalls.push(stall);
                continue;
            };
            let entry = running.entry(stall.guild_id).or_insert_with(|| {
                guild_order.push(stall.guild_id);
                (account, account.materials, 0)
            });
            let current = i128::from(entry.1);
            let remain = i128::from(stall.remain_count);
            let total = current + remain;
            let after = total.min(cap);
            let discarded = total - after;
            let Ok(after_i64) = i64::try_from(after) else {
                return ExpireOutcome {
                    result: ERROR_PARAMETER,
                    committed: false,
                    terms: None,
                };
            };
            let Ok(discarded_i64) = i64::try_from(discarded) else {
                return ExpireOutcome {
                    result: ERROR_PARAMETER,
                    committed: false,
                    terms: None,
                };
            };
            entry.1 = after_i64;
            entry.2 = entry.2.saturating_add(discarded_i64);
            discarded_total = discarded_total.saturating_add(discarded_i64);
        }
        let guild_changes: Vec<MarketBalanceChange> = guild_order
            .iter()
            .filter_map(|guild_id| {
                let (account, after, discarded) = running.get(guild_id)?;
                Some(MarketBalanceChange {
                    guild_id: *guild_id,
                    materials_before: account.materials,
                    materials_after: *after,
                    money_before: account.money,
                    money_after: account.money,
                    discarded: *discarded,
                })
            })
            .collect();
        let removed_ids: Vec<usize> = expired_indices.clone();
        let terms = ExpireTerms {
            now_ms,
            cap: config.materials_max,
            expired_stall_ids,
            removed_stalls,
            recovery_stalls: recovery_stalls.clone(),
            guild_changes,
            discarded: discarded_total,
        };
        if !commit(&terms) {
            return ExpireOutcome {
                result: ERROR_GUILD_MISSING,
                committed: false,
                terms: Some(terms),
            };
        }
        let mut next = self.market.clone();
        let mut keep = Vec::with_capacity(next.stalls.len());
        for (index, stall) in next.stalls.into_iter().enumerate() {
            if !removed_ids.contains(&index) {
                keep.push(stall);
            }
        }
        next.stalls = keep;
        next.recovery_stalls.extend(recovery_stalls);
        self.market = next;
        ExpireOutcome {
            result: 0,
            committed: true,
            terms: Some(terms),
        }
    }
}

struct OwnedMarketCallerGuild {
    id: i64,
    status: i32,
    materials: i64,
    money: i64,
    members: BTreeMap<i64, i64>,
    rights: Vec<(i64, Vec<i64>)>,
}

struct OwnedMarketCaller {
    role_id: i64,
    function_open: bool,
    guild: Option<OwnedMarketCallerGuild>,
}

impl OwnedMarketCaller {
    fn caller(&self) -> MarketCaller<'_> {
        MarketCaller {
            role_id: self.role_id,
            function_open: self.function_open,
            guild: self.guild.as_ref().map(|guild| MarketCallerGuild {
                id: guild.id,
                status: guild.status,
                materials: guild.materials,
                money: guild.money,
                members: &guild.members,
                rights: &guild.rights,
            }),
        }
    }
}

enum MarketRequest {
    Booth,
    List(ListOnBlackMarketReq),
    Unlist(UnlistFromBlackMarketReq),
    Items,
    Buy(BuyBlackMarketItemReq),
    SellRecords,
    BuyRecords,
    Update(UpdateBlackMarketBoothReq),
}

fn decode_market_request(msg_id: u32, body: &[u8]) -> Result<Option<MarketRequest>, String> {
    let request = match msg_id {
        MSG_MARKET_BOOTH => {
            GetBlackMarketBoothReq::decode(body).map_err(|_| "bad GetBlackMarketBoothReq")?;
            MarketRequest::Booth
        }
        MSG_MARKET_LIST => MarketRequest::List(
            ListOnBlackMarketReq::decode(body).map_err(|_| "bad ListOnBlackMarketReq")?,
        ),
        MSG_MARKET_UNLIST => MarketRequest::Unlist(
            UnlistFromBlackMarketReq::decode(body).map_err(|_| "bad UnlistFromBlackMarketReq")?,
        ),
        MSG_MARKET_ITEMS => {
            GetBlackMarketItemsReq::decode(body).map_err(|_| "bad GetBlackMarketItemsReq")?;
            MarketRequest::Items
        }
        MSG_MARKET_BUY => MarketRequest::Buy(
            BuyBlackMarketItemReq::decode(body).map_err(|_| "bad BuyBlackMarketItemReq")?,
        ),
        MSG_MARKET_SELL_RECORDS => {
            GetBlackMarketSellRecordsReq::decode(body)
                .map_err(|_| "bad GetBlackMarketSellRecordsReq")?;
            MarketRequest::SellRecords
        }
        MSG_MARKET_BUY_RECORDS => {
            GetBlackMarketBuyRecordsReq::decode(body)
                .map_err(|_| "bad GetBlackMarketBuyRecordsReq")?;
            MarketRequest::BuyRecords
        }
        MSG_MARKET_UPDATE => MarketRequest::Update(
            UpdateBlackMarketBoothReq::decode(body).map_err(|_| "bad UpdateBlackMarketBoothReq")?,
        ),
        // 83907 is a server notification (`BlackMarketSellRecordNtf`), not a request.
        MSG_MARKET_SELL_RECORD_NTF => return Ok(None),
        _ => return Ok(None),
    };
    Ok(Some(request))
}

pub(crate) fn is_market_message(msg_id: u32) -> bool {
    matches!(
        msg_id,
        MSG_MARKET_BOOTH
            | MSG_MARKET_LIST
            | MSG_MARKET_UNLIST
            | MSG_MARKET_ITEMS
            | MSG_MARKET_BUY
            | MSG_MARKET_SELL_RECORDS
            | MSG_MARKET_BUY_RECORDS
            | MSG_MARKET_SELL_RECORD_NTF
            | MSG_MARKET_UPDATE
    )
}

fn change_to_update(change: &MarketBalanceChange) -> GuildMarketBalanceUpdate {
    GuildMarketBalanceUpdate {
        guild_id: change.guild_id,
        materials_before: change.materials_before,
        materials_after: change.materials_after,
        money_before: change.money_before,
        money_after: change.money_after,
    }
}

fn market_revision(market: &MarketState) -> Value {
    serde_json::json!({
        "NextId": market.next_id,
        "RecentAvgPrice": market.recent_avg_price,
        "RecentPrices": market.recent_prices.len(),
        "PriceHistory": market.price_history.len(),
        "Stalls": market.stalls.len(),
        "RecoveryStalls": market.recovery_stalls.len(),
        "Trades": market.trades.len(),
    })
}

static NEXT_MARKET_OPERATION: AtomicU64 = AtomicU64::new(1);

#[allow(clippy::too_many_arguments)]
fn build_market_receipt(
    kind: &str,
    account: &str,
    role_id: i64,
    now_ms: i64,
    request_body: &[u8],
    outcome: Value,
    updates: &[GuildMarketBalanceUpdate],
    before_market: &MarketState,
    after_market: &MarketState,
) -> EconomyCommit {
    let sequence = NEXT_MARKET_OPERATION.fetch_add(1, Ordering::Relaxed);
    let operation_id = format!(
        "guild-market:{kind}:{role_id}:{now_ms}:{}:{sequence}",
        std::process::id()
    );
    let request_fingerprint = format!("guild-market:{kind}:{role_id}:{now_ms}");
    let guild_before: Vec<Value> = updates
        .iter()
        .map(|update| {
            serde_json::json!({
                "GuildId": update.guild_id,
                "Materials": update.materials_before,
                "Money": update.money_before,
            })
        })
        .collect();
    let guild_after: Vec<Value> = updates
        .iter()
        .map(|update| {
            serde_json::json!({
                "GuildId": update.guild_id,
                "Materials": update.materials_after,
                "Money": update.money_after,
            })
        })
        .collect();
    let before_revisions = serde_json::json!({
        "Guilds": guild_before,
        "Market": market_revision(before_market),
    })
    .to_string();
    let after_revisions = serde_json::json!({
        "Guilds": guild_after,
        "Market": market_revision(after_market),
    })
    .to_string();
    let actor_account = if account.is_empty() {
        format!("role:{role_id}")
    } else {
        account.to_string()
    };
    EconomyCommit {
        operation_id: operation_id.clone(),
        actor_account,
        actor_role: role_id,
        command_kind: format!("guild-market/{kind}"),
        request_fingerprint: request_fingerprint.clone(),
        source_key: operation_id,
        intent_hash: request_fingerprint,
        intent_payload: request_body.to_vec(),
        outcome: serde_json::to_vec(&outcome).unwrap_or_default(),
        child_receipts: Vec::new(),
        before_revisions,
        after_revisions,
        leg_count: updates.len() as i64,
        effective_utc_ms: now_ms.max(0),
    }
}

impl LoopState {
    fn guild_market_store(&self) -> GuildMarketStore {
        GuildMarketStore::new(std::sync::Arc::clone(self.roles.db()))
    }

    fn send_market_result(&self, session_id: u64, msg_id: u32, result: i32) {
        let _ = match msg_id {
            MSG_MARKET_BOOTH => self.send_game(
                session_id,
                msg_id,
                &GetBlackMarketBoothRsp {
                    result,
                    ..Default::default()
                },
            ),
            MSG_MARKET_LIST => self.send_game(session_id, msg_id, &ListOnBlackMarketRsp { result }),
            MSG_MARKET_UNLIST => {
                self.send_game(session_id, msg_id, &UnlistFromBlackMarketRsp { result })
            }
            MSG_MARKET_ITEMS => self.send_game(
                session_id,
                msg_id,
                &GetBlackMarketItemsRsp {
                    result,
                    ..Default::default()
                },
            ),
            MSG_MARKET_BUY => self.send_game(session_id, msg_id, &BuyBlackMarketItemRsp { result }),
            MSG_MARKET_SELL_RECORDS => self.send_game(
                session_id,
                msg_id,
                &GetBlackMarketSellRecordsRsp {
                    result,
                    ..Default::default()
                },
            ),
            MSG_MARKET_BUY_RECORDS => self.send_game(
                session_id,
                msg_id,
                &GetBlackMarketBuyRecordsRsp {
                    result,
                    ..Default::default()
                },
            ),
            MSG_MARKET_UPDATE => {
                self.send_game(session_id, msg_id, &UpdateBlackMarketBoothRsp { result })
            }
            _ => false,
        };
    }

    async fn load_market_caller(&self, role: &RoleInWorld) -> Result<OwnedMarketCaller, ()> {
        let function_open = self.role_function_open(role, MARKET_FUNCTION_ID);
        let guild = match self.guild_store.for_role(role.row.id).await {
            Ok(Some((guild, member))) => {
                let members = match self.guild_store.members(guild.id).await {
                    Ok(members) => {
                        let mut map: BTreeMap<i64, i64> = members
                            .into_iter()
                            .map(|member| (member.role_id, member.official))
                            .collect();
                        map.entry(member.role_id).or_insert(member.official);
                        map
                    }
                    Err(error) => {
                        warn!(guild = guild.id, %error, "guild market roster load failed");
                        return Err(());
                    }
                };
                let rights = match self.guild_store.rights(guild.id).await {
                    Ok(raw_rights) => {
                        let mut by_right: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
                        for (official, right_ids) in raw_rights {
                            for right_id in right_ids {
                                by_right.entry(right_id).or_default().push(official);
                            }
                        }
                        by_right
                            .into_iter()
                            .map(|(right_id, mut officials)| {
                                officials.sort_unstable();
                                (right_id, officials)
                            })
                            .collect()
                    }
                    Err(error) => {
                        warn!(guild = guild.id, %error, "guild market rights load failed");
                        return Err(());
                    }
                };
                let balance = match self.guild_market_store().load_guild_balance(guild.id).await {
                    Ok(Some(balance)) => balance,
                    Ok(None) => {
                        warn!(guild = guild.id, "guild market balance missing");
                        return Err(());
                    }
                    Err(error) => {
                        warn!(guild = guild.id, %error, "guild market balance load failed");
                        return Err(());
                    }
                };
                Some(OwnedMarketCallerGuild {
                    id: guild.id,
                    status: guild.status,
                    materials: balance.0,
                    money: balance.1,
                    members,
                    rights,
                })
            }
            Ok(None) => None,
            Err(error) => {
                warn!(role = role.row.id, %error, "guild market membership load failed");
                return Err(());
            }
        };
        Ok(OwnedMarketCaller {
            role_id: role.row.id,
            function_open,
            guild,
        })
    }

    async fn commit_market_working(
        &self,
        store: &GuildMarketStore,
        working: &MarketRuntime,
        updates: Vec<GuildMarketBalanceUpdate>,
        receipt: Option<EconomyCommit>,
    ) -> Result<(), ()> {
        let bytes = match serde_json::to_vec(working.market()) {
            Ok(bytes) => bytes,
            Err(error) => {
                warn!(%error, "guild market state encode failed");
                return Err(());
            }
        };
        match store.commit(bytes, updates, receipt).await {
            Ok(()) => Ok(()),
            Err(error) => {
                warn!(%error, "guild market commit failed");
                Err(())
            }
        }
    }

    async fn push_market_resources(&self, guild_ids: &[i64]) {
        let store = self.guild_market_store();
        let mut seen = HashSet::new();
        for guild_id in guild_ids {
            if !seen.insert(*guild_id) {
                continue;
            }
            let Ok(Some(resources)) = store.load_guild_resources(*guild_id).await else {
                continue;
            };
            let notify = GuildBaseInfoChangeNtf {
                tp: ro3_proto::romsg::guild_base_info_change_ntf::ChangeType::ChangeResource as i32,
                resource: Some(GuildResource {
                    money: resources.money,
                    contribute: resources.contribution,
                    materials: resources.materials,
                    reputation: resources.reputation,
                    auction_materials: resources.auction_materials,
                }),
                ..Default::default()
            };
            let Ok(members) = self.guild_store.members(*guild_id).await else {
                continue;
            };
            for member in members {
                if let Some(session) = self.role_owner.get(&member.role_id) {
                    self.send_game(*session, crate::msg_id::GUILD_BASE_CHANGE, &notify);
                }
            }
        }
    }

    async fn send_market_sell_record_notice(&self, guild_ids: &[i64]) {
        let notify = BlackMarketSellRecordNtf {};
        let mut seen = HashSet::new();
        for guild_id in guild_ids {
            if !seen.insert(*guild_id) {
                continue;
            }
            let Ok(members) = self.guild_store.members(*guild_id).await else {
                continue;
            };
            for member in members {
                if let Some(session) = self.role_owner.get(&member.role_id) {
                    self.send_game(*session, MSG_MARKET_SELL_RECORD_NTF, &notify);
                }
            }
        }
    }

    async fn expire_market_due(
        &mut self,
        runtime: &mut MarketRuntime,
        config: &MarketConfig,
        now_ms: i64,
        account: &str,
        role_id: i64,
        request_body: &[u8],
    ) -> Result<(), i32> {
        if !config.valid {
            return Ok(());
        }
        let store = self.guild_market_store();
        let guild_ids: BTreeSet<i64> = runtime
            .market()
            .stalls
            .iter()
            .map(|stall| stall.guild_id)
            .collect();
        let mut accounts: BTreeMap<i64, Option<MarketGuildAccount>> = BTreeMap::new();
        for guild_id in guild_ids {
            match store.load_guild_balance(guild_id).await {
                Ok(Some((materials, money))) => {
                    accounts.insert(
                        guild_id,
                        Some(MarketGuildAccount {
                            guild_id,
                            materials,
                            money,
                        }),
                    );
                }
                Ok(None) => {
                    accounts.insert(guild_id, None);
                }
                Err(error) => {
                    warn!(guild = guild_id, %error, "guild market expiry balance load failed");
                    return Err(ERROR_GUILD_MISSING);
                }
            }
        }
        let mut working = runtime.clone();
        let mut staged: Option<ExpireTerms> = None;
        let outcome = working.expire_due(
            config,
            now_ms,
            &|guild_id| accounts.get(&guild_id).copied().flatten(),
            &mut |terms| {
                staged = Some(terms.clone());
                true
            },
        );
        if outcome.result != 0 {
            return Err(outcome.result);
        }
        if !outcome.committed {
            return Ok(());
        }
        let Some(terms) = staged else {
            return Err(ERROR_GUILD_MISSING);
        };
        let updates: Vec<GuildMarketBalanceUpdate> =
            terms.guild_changes.iter().map(change_to_update).collect();
        let receipt = build_market_receipt(
            "expire",
            account,
            role_id,
            now_ms,
            request_body,
            serde_json::json!({
                "ExpiredStallIds": terms.expired_stall_ids,
                "Discarded": terms.discarded,
                "GuildChanges": terms.guild_changes.len(),
            }),
            &updates,
            runtime.market(),
            working.market(),
        );
        if self
            .commit_market_working(&store, &working, updates, Some(receipt))
            .await
            .is_err()
        {
            return Err(ERROR_GUILD_MISSING);
        }
        *runtime = working;
        let changed: Vec<i64> = terms
            .guild_changes
            .iter()
            .map(|change| change.guild_id)
            .collect();
        self.push_market_resources(&changed).await;
        Ok(())
    }

    /// 83900-83908 request adaptation using the `LoopState` market cache.
    pub(crate) async fn guild_market_request(
        &mut self,
        session_id: u64,
        msg_id: u32,
        body: &[u8],
    ) -> Result<(), String> {
        self.guild_market_request_at(session_id, msg_id, body, crate::now_ms() as i64)
            .await
    }

    /// Clock-injected form of [`Self::guild_market_request`] for tests.
    pub(crate) async fn guild_market_request_at(
        &mut self,
        session_id: u64,
        msg_id: u32,
        body: &[u8],
        now_ms: i64,
    ) -> Result<(), String> {
        let mut runtime = std::mem::take(&mut self.guild_market);
        let result = self
            .guild_market_request_with_runtime_at(&mut runtime, session_id, msg_id, body, now_ms)
            .await;
        self.guild_market = runtime;
        result
    }

    /// Optional periodic expiry pass for the world tick. Request handlers already run
    /// `expire_due` before every request; this lets the ticker reconcile early as well.
    pub(crate) async fn guild_market_tick(&mut self, now_ms: i64) {
        let now = now_ms.max(0) as u64;
        if now < self.next_guild_market_tick_ms {
            return;
        }
        self.next_guild_market_tick_ms = now.saturating_add(5_000);
        if let Err(error) = self.guild_market_tick_at(now_ms).await {
            warn!(error, "guild market tick expiry failed");
        }
    }

    /// Clock-injected expiry-only pass; corrupt state fails closed without rewriting it.
    pub(crate) async fn guild_market_tick_at(&mut self, now_ms: i64) -> Result<(), i32> {
        let config = MarketConfig::from_data(self.world_data.data().as_ref());
        if !config.valid {
            return Ok(());
        }
        let store = self.guild_market_store();
        let blob = match store.load().await {
            Ok(blob) => blob,
            Err(_) => return Err(ERROR_GUILD_MISSING),
        };
        let state = match blob {
            Some(bytes) => match serde_json::from_slice::<MarketState>(&bytes) {
                Ok(state) => state,
                Err(_) => return Err(ERROR_GUILD_MISSING),
            },
            None => return Ok(()),
        };
        let mut runtime = MarketRuntime::new(state);
        self.expire_market_due(&mut runtime, &config, now_ms, "system", 0, &[])
            .await?;
        self.guild_market = runtime;
        Ok(())
    }

    async fn guild_market_request_with_runtime_at(
        &mut self,
        runtime: &mut MarketRuntime,
        session_id: u64,
        msg_id: u32,
        body: &[u8],
        now_ms: i64,
    ) -> Result<(), String> {
        let Some(request) = decode_market_request(msg_id, body)? else {
            return Ok(());
        };
        let Some(role) = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.role.as_ref())
            .cloned()
        else {
            self.send_market_result(session_id, msg_id, ERROR_NOT_IN_GUILD);
            return Ok(());
        };
        let account = self
            .sessions
            .get(&session_id)
            .map(|session| session.account.clone())
            .unwrap_or_default();
        let role_id = role.row.id;
        let config = MarketConfig::from_data(self.world_data.data().as_ref());
        let store = self.guild_market_store();
        let blob = match store.load().await {
            Ok(blob) => blob,
            Err(error) => {
                warn!(%error, "guild market state load failed");
                self.send_market_result(session_id, msg_id, ERROR_GUILD_MISSING);
                return Ok(());
            }
        };
        let state = match blob {
            Some(bytes) => match serde_json::from_slice::<MarketState>(&bytes) {
                Ok(state) => state,
                Err(error) => {
                    warn!(%error, "guild market state is corrupt");
                    self.send_market_result(session_id, msg_id, ERROR_GUILD_MISSING);
                    return Ok(());
                }
            },
            None => MarketState::default(),
        };
        runtime.load_market(state);
        if let Err(code) = self
            .expire_market_due(runtime, &config, now_ms, &account, role_id, body)
            .await
        {
            self.send_market_result(session_id, msg_id, code);
            return Ok(());
        }
        let caller_data = match self.load_market_caller(&role).await {
            Ok(caller_data) => caller_data,
            Err(()) => {
                self.send_market_result(session_id, msg_id, ERROR_GUILD_MISSING);
                return Ok(());
            }
        };
        let caller = caller_data.caller();
        match request {
            MarketRequest::Booth => {
                let response = runtime.booth(&config, &caller);
                self.send_game(session_id, msg_id, &response);
            }
            MarketRequest::Items => {
                let response = runtime.items(&config, &caller, now_ms);
                self.send_game(session_id, msg_id, &response);
            }
            MarketRequest::BuyRecords => {
                let response = runtime.buy_records(&config, &caller);
                self.send_game(session_id, msg_id, &response);
            }
            MarketRequest::SellRecords => {
                let mut working = runtime.clone();
                let outcome = working.sell_records(&config, &caller, &mut |_| true);
                if outcome.marked_read
                    && self
                        .commit_market_working(&store, &working, Vec::new(), None)
                        .await
                        .is_ok()
                {
                    *runtime = working;
                }
                self.send_game(session_id, msg_id, &outcome.response);
            }
            MarketRequest::List(req) => {
                let before_market = runtime.market().clone();
                let mut working = runtime.clone();
                let mut staged: Option<ListTerms> = None;
                let outcome = working.list(&config, &caller, &req, now_ms, &mut |terms| {
                    staged = Some(terms.clone());
                    true
                });
                if outcome.response.result != 0 {
                    self.send_game(session_id, msg_id, &outcome.response);
                    return Ok(());
                }
                let Some(terms) = staged else {
                    self.send_market_result(session_id, msg_id, ERROR_GUILD_MISSING);
                    return Ok(());
                };
                let money = caller_data
                    .guild
                    .as_ref()
                    .map(|guild| guild.money)
                    .unwrap_or(0);
                let updates = vec![GuildMarketBalanceUpdate {
                    guild_id: terms.guild_id,
                    materials_before: terms.materials_before,
                    materials_after: terms.materials_after,
                    money_before: money,
                    money_after: money,
                }];
                let receipt = build_market_receipt(
                    "list",
                    &account,
                    role_id,
                    now_ms,
                    body,
                    serde_json::json!({
                        "StallId": terms.stall_id,
                        "UnitPrice": terms.unit_price,
                        "Count": terms.count,
                        "ListedAtMs": terms.listed_at_ms,
                        "MaterialsBefore": terms.materials_before,
                        "MaterialsAfter": terms.materials_after,
                    }),
                    &updates,
                    &before_market,
                    working.market(),
                );
                if self
                    .commit_market_working(&store, &working, updates, Some(receipt))
                    .await
                    .is_err()
                {
                    self.send_market_result(session_id, msg_id, ERROR_GUILD_MISSING);
                    return Ok(());
                }
                *runtime = working;
                self.send_game(session_id, msg_id, &outcome.response);
                self.push_market_resources(&[terms.guild_id]).await;
            }
            MarketRequest::Unlist(req) => {
                let before_market = runtime.market().clone();
                let mut working = runtime.clone();
                let mut staged: Option<UnlistTerms> = None;
                let outcome = working.unlist(&config, &caller, &req, &mut |terms| {
                    staged = Some(terms.clone());
                    true
                });
                if outcome.response.result != 0 {
                    self.send_game(session_id, msg_id, &outcome.response);
                    return Ok(());
                }
                let Some(terms) = staged else {
                    self.send_market_result(session_id, msg_id, ERROR_GUILD_MISSING);
                    return Ok(());
                };
                let money = caller_data
                    .guild
                    .as_ref()
                    .map(|guild| guild.money)
                    .unwrap_or(0);
                let updates = vec![GuildMarketBalanceUpdate {
                    guild_id: terms.guild_id,
                    materials_before: terms.materials_before,
                    materials_after: terms.materials_after,
                    money_before: money,
                    money_after: money,
                }];
                let receipt = build_market_receipt(
                    "unlist",
                    &account,
                    role_id,
                    now_ms,
                    body,
                    serde_json::json!({
                        "StallId": terms.stall_id,
                        "RemainCount": terms.remain_count,
                        "MaterialsBefore": terms.materials_before,
                        "MaterialsAfter": terms.materials_after,
                        "Discarded": terms.discarded,
                    }),
                    &updates,
                    &before_market,
                    working.market(),
                );
                if self
                    .commit_market_working(&store, &working, updates, Some(receipt))
                    .await
                    .is_err()
                {
                    self.send_market_result(session_id, msg_id, ERROR_GUILD_MISSING);
                    return Ok(());
                }
                *runtime = working;
                self.send_game(session_id, msg_id, &outcome.response);
                self.push_market_resources(&[terms.guild_id]).await;
            }
            MarketRequest::Update(req) => {
                let before_market = runtime.market().clone();
                let mut working = runtime.clone();
                let mut staged: Option<UpdateTerms> = None;
                let outcome = working.update(&config, &caller, &req, &mut |terms| {
                    staged = Some(terms.clone());
                    true
                });
                if outcome.response.result != 0 {
                    self.send_game(session_id, msg_id, &outcome.response);
                    return Ok(());
                }
                let Some(terms) = staged else {
                    self.send_market_result(session_id, msg_id, ERROR_GUILD_MISSING);
                    return Ok(());
                };
                let money = caller_data
                    .guild
                    .as_ref()
                    .map(|guild| guild.money)
                    .unwrap_or(0);
                let updates = vec![GuildMarketBalanceUpdate {
                    guild_id: terms.guild_id,
                    materials_before: terms.materials_before,
                    materials_after: terms.materials_after,
                    money_before: money,
                    money_after: money,
                }];
                let receipt = build_market_receipt(
                    "update",
                    &account,
                    role_id,
                    now_ms,
                    body,
                    serde_json::json!({
                        "StallId": terms.stall_id,
                        "UnitPrice": terms.unit_price,
                        "Count": terms.count,
                        "Difference": terms.difference,
                        "MaterialsBefore": terms.materials_before,
                        "MaterialsAfter": terms.materials_after,
                        "Discarded": terms.discarded,
                    }),
                    &updates,
                    &before_market,
                    working.market(),
                );
                if self
                    .commit_market_working(&store, &working, updates, Some(receipt))
                    .await
                    .is_err()
                {
                    self.send_market_result(session_id, msg_id, ERROR_GUILD_MISSING);
                    return Ok(());
                }
                *runtime = working;
                self.send_game(session_id, msg_id, &outcome.response);
                self.push_market_resources(&[terms.guild_id]).await;
            }
            MarketRequest::Buy(req) => {
                let stall_guilds: BTreeSet<i64> = runtime
                    .market()
                    .stalls
                    .iter()
                    .map(|stall| stall.guild_id)
                    .collect();
                let mut accounts: BTreeMap<i64, Option<MarketGuildAccount>> = BTreeMap::new();
                for guild_id in stall_guilds {
                    match store.load_guild_balance(guild_id).await {
                        Ok(Some((materials, money))) => {
                            accounts.insert(
                                guild_id,
                                Some(MarketGuildAccount {
                                    guild_id,
                                    materials,
                                    money,
                                }),
                            );
                        }
                        Ok(None) => {
                            accounts.insert(guild_id, None);
                        }
                        Err(error) => {
                            warn!(guild = guild_id, %error, "guild market seller balance load failed");
                            self.send_market_result(session_id, msg_id, ERROR_GUILD_MISSING);
                            return Ok(());
                        }
                    }
                }
                let before_market = runtime.market().clone();
                let mut working = runtime.clone();
                let mut staged: Option<BuyTerms> = None;
                let outcome = working.buy(
                    &config,
                    &caller,
                    &req,
                    now_ms,
                    &|guild_id| accounts.get(&guild_id).copied().flatten(),
                    &mut |terms| {
                        staged = Some(terms.clone());
                        true
                    },
                );
                if outcome.response.result != 0 {
                    self.send_game(session_id, msg_id, &outcome.response);
                    return Ok(());
                }
                let Some(terms) = staged else {
                    self.send_market_result(session_id, msg_id, ERROR_GUILD_MISSING);
                    return Ok(());
                };
                let mut updates = Vec::with_capacity(1 + terms.seller_changes.len());
                updates.push(change_to_update(&terms.buyer_change));
                updates.extend(terms.seller_changes.iter().map(change_to_update));
                let receipt = build_market_receipt(
                    "buy",
                    &account,
                    role_id,
                    now_ms,
                    body,
                    serde_json::json!({
                        "UnitPrice": terms.unit_price,
                        "BuyCount": terms.buy_count,
                        "Total": terms.total,
                        "TotalFees": terms.total_fees,
                        "Discarded": terms.discarded,
                        "Fills": terms.fills.iter().map(|fill| serde_json::json!({
                            "StallId": fill.stall_id,
                            "SellerGuildId": fill.seller_guild_id,
                            "Count": fill.count,
                            "Amount": fill.amount,
                            "Fee": fill.fee,
                        })).collect::<Vec<_>>(),
                        "Trades": terms.trades.iter().map(|trade| trade.id.clone()).collect::<Vec<_>>(),
                    }),
                    &updates,
                    &before_market,
                    working.market(),
                );
                if self
                    .commit_market_working(&store, &working, updates, Some(receipt))
                    .await
                    .is_err()
                {
                    self.send_market_result(session_id, msg_id, ERROR_GUILD_MISSING);
                    return Ok(());
                }
                *runtime = working;
                self.send_game(session_id, msg_id, &outcome.response);
                self.push_market_resources(&terms.resource_changed_guilds)
                    .await;
                self.send_market_sell_record_notice(&terms.notify_sell_record_guilds)
                    .await;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    use ro3_data::WorldData;
    use ro3_db::{Db, DbConfig, NewRole, RoleRow, RoleStore, Spawn};
    use ro3_micro::GateAuthRegistry;
    use ro3_proto::phonest::EntityMessage;
    use ro3_proto::romsg::{
        AutoDecomposeSetting, BaseAttrInfo, DbDailyActivityInfo, DbGrowthClassInfo,
        DbNewActivityInfo, DbSeasonTalent, DbSkillData, DbStageRewardInfo, DbStorageHoleInfo,
    };
    use tokio::sync::mpsc;

    use crate::{
        power_unit, reconnect, Checkpoint, DeferredGame, PowerSnapshot, Session, Stage,
        WorldConfig, WorldMetrics,
    };

    struct TestRoot(PathBuf);

    impl Drop for TestRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn temp_root(prefix: &str) -> PathBuf {
        static NEXT_ROOT: AtomicU64 = AtomicU64::new(0);
        loop {
            let path = std::env::temp_dir().join(format!(
                "{prefix}-{}-{}",
                std::process::id(),
                NEXT_ROOT.fetch_add(1, Ordering::Relaxed)
            ));
            match std::fs::create_dir(&path) {
                Ok(()) => return path,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("failed to create temp root: {error}"),
            }
        }
    }

    fn base_tables() -> Value {
        json!({
            "PublicParamConfig": {
                "BlackMarketPriceAdjust": [500, 4, 4],
                "BlackMarketSellStep": 10,
                "BlackMarketStallCount": 6,
                "BlackMarketListCooldownSec": 1,
                "BlackMarketDelayRangeSec": [300, 600],
                "BlackMarketItemValidSec": 86400,
                "BlackMarketFeeRate": 250,
                "BlackMarketRecentAvgSample": 10
            },
            "GuildSettingConfig": {
                "GuildMaterialsMax": {"_kValue": 1000000}
            }
        })
    }

    fn load_tables(tables: Value) -> (TestRoot, GameData) {
        let root = temp_root("ro3-guild-market");
        let config_dir = root.join("data/config");
        std::fs::create_dir_all(&config_dir).unwrap();
        for (name, value) in tables.as_object().expect("tables object") {
            std::fs::write(
                config_dir.join(format!("{name}.json")),
                serde_json::to_vec(value).unwrap(),
            )
            .unwrap();
        }
        let data = GameData::load(root.join("data"));
        (TestRoot(root), data)
    }

    fn config_from(tables: Value) -> (TestRoot, MarketConfig) {
        let (root, data) = load_tables(tables);
        let config = MarketConfig::from_data(&data);
        (root, config)
    }

    fn base_config() -> (TestRoot, MarketConfig) {
        config_from(base_tables())
    }

    #[allow(clippy::too_many_arguments)]
    fn stall(
        id: &str,
        guild_id: i64,
        unit_price: i64,
        total_count: i64,
        remain_count: i64,
        created_ms: i64,
        available_ms: i64,
        expires_ms: i64,
    ) -> MarketStall {
        MarketStall {
            id: id.to_string(),
            guild_id,
            unit_price,
            total_count,
            remain_count,
            created_ms,
            available_ms,
            expires_ms,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn caller<'a>(
        role_id: i64,
        function_open: bool,
        guild_id: i64,
        status: i32,
        materials: i64,
        money: i64,
        members: &'a BTreeMap<i64, i64>,
        rights: &'a [(i64, Vec<i64>)],
    ) -> MarketCaller<'a> {
        MarketCaller {
            role_id,
            function_open,
            guild: Some(MarketCallerGuild {
                id: guild_id,
                status,
                materials,
                money,
                members,
                rights,
            }),
        }
    }

    fn leader_members() -> BTreeMap<i64, i64> {
        BTreeMap::from([(1, 1), (2, 20)])
    }

    #[test]
    fn config_parses_upstream_defaults_and_fails_closed_on_missing_or_malformed_tables() {
        let (_root, defaults) = config_from(json!({
            "PublicParamConfig": {},
            "GuildSettingConfig": {}
        }));
        assert!(defaults.valid);
        assert_eq!(defaults.price_adjust, vec![500, 4, 4]);
        assert_eq!(defaults.sell_step, 10);
        assert_eq!(defaults.stall_count, 6);
        assert_eq!(defaults.list_cooldown_sec, 1);
        assert_eq!(defaults.delay_sec, 300);
        assert_eq!(defaults.item_valid_sec, 86_400);
        assert_eq!(defaults.fee_rate, 250);
        assert_eq!(defaults.recent_avg_sample, 10);
        assert_eq!(defaults.materials_max, 1_000_000);

        let (_root, explicit) = config_from(json!({
            "PublicParamConfig": {
                "BlackMarketPriceAdjust": [100, 2, 3],
                "BlackMarketSellStep": 5,
                "BlackMarketStallCount": 3,
                "BlackMarketListCooldownSec": 7,
                "BlackMarketDelayRangeSec": [10, 20],
                "BlackMarketItemValidSec": 50,
                "BlackMarketFeeRate": 500,
                "BlackMarketRecentAvgSample": 4
            },
            "GuildSettingConfig": {
                "GuildMaterialsMax": {"_kValue": 42}
            }
        }));
        assert!(explicit.valid);
        assert_eq!(explicit.price_adjust, vec![100, 2, 3]);
        assert_eq!(explicit.sell_step, 5);
        assert_eq!(explicit.stall_count, 3);
        assert_eq!(explicit.list_cooldown_sec, 7);
        assert_eq!(explicit.delay_sec, 10);
        assert_eq!(explicit.item_valid_sec, 50);
        assert_eq!(explicit.fee_rate, 500);
        assert_eq!(explicit.recent_avg_sample, 4);
        assert_eq!(explicit.materials_max, 42);

        // Empty delay array falls back to 300, as upstream's delay.Length == 0 arm.
        let (_root, empty_delay) = config_from(json!({
            "PublicParamConfig": {"BlackMarketDelayRangeSec": []},
            "GuildSettingConfig": {}
        }));
        assert_eq!(empty_delay.delay_sec, 300);

        // Missing required table fails closed for every request.
        let (_root, missing) = config_from(json!({
            "GuildSettingConfig": {}
        }));
        assert!(!missing.valid);
        let members = leader_members();
        let rights: Vec<(i64, Vec<i64>)> = Vec::new();
        let caller_ok = caller(1, true, 10, GUILD_STATUS_NORMAL, 100, 0, &members, &rights);
        let mut runtime = MarketRuntime::default();
        let mut called = false;
        let list = runtime.list(
            &missing,
            &caller_ok,
            &ListOnBlackMarketReq {
                unit_price: 500,
                count: 10,
            },
            1_000,
            &mut |_| {
                called = true;
                true
            },
        );
        assert_eq!(list.response.result, ERROR_FEATURE_UNAVAILABLE);
        assert!(!called);
        assert_eq!(
            runtime.booth(&missing, &caller_ok).result,
            ERROR_FEATURE_UNAVAILABLE
        );
        assert_eq!(
            runtime.items(&missing, &caller_ok, 1_000).result,
            ERROR_FEATURE_UNAVAILABLE
        );

        // Malformed present values fail closed too.
        let (_root, malformed) = config_from(json!({
            "PublicParamConfig": {
                "BlackMarketSellStep": "ten",
                "BlackMarketPriceAdjust": "bad"
            },
            "GuildSettingConfig": {}
        }));
        assert!(!malformed.valid);
        let (_root, bad_cap) = config_from(json!({
            "PublicParamConfig": {},
            "GuildSettingConfig": {"GuildMaterialsMax": {"_kValue": -1}}
        }));
        assert!(!bad_cap.valid);

        // Upstream CheckMarketPrice rejects malformed adjustment shapes with Parameter.
        let (_root, bad_adjust) = config_from(json!({
            "PublicParamConfig": {"BlackMarketPriceAdjust": [0, 4, 4]},
            "GuildSettingConfig": {}
        }));
        assert!(bad_adjust.valid);
        let mut runtime = MarketRuntime::default();
        let list = runtime.list(
            &bad_adjust,
            &caller_ok,
            &ListOnBlackMarketReq {
                unit_price: 500,
                count: 10,
            },
            1_000,
            &mut |_| true,
        );
        assert_eq!(list.response.result, ERROR_PARAMETER);
        assert!(runtime.market().stalls.is_empty());
    }

    #[test]
    fn gate_checks_membership_status_function_and_black_market_right() {
        assert_eq!(MARKET_FUNCTION_ID, 78);
        assert_eq!(MARKET_RIGHT_BLACK_MARKET, 25);
        assert_eq!(GUILD_MATERIAL_ITEM, 126);

        let (_root, config) = base_config();
        let members = leader_members();
        let rights: [(i64, Vec<i64>); 0] = [];
        let mut runtime = MarketRuntime::default();

        // Role 99 is not a member: Own(s) is null -> NotInGuild even for reads.
        let nonmember = caller(99, true, 10, GUILD_STATUS_NORMAL, 100, 0, &members, &rights);
        assert_eq!(
            runtime.items(&config, &nonmember, 1_000).result,
            ERROR_NOT_IN_GUILD
        );

        // PreCreate / non-normal guild.
        let pre = caller(1, true, 10, 1, 100, 0, &members, &rights);
        assert_eq!(
            runtime.items(&config, &pre, 1_000).result,
            ERROR_FEATURE_UNAVAILABLE
        );

        // Closed FunctionConfig 78.
        let closed = caller(1, false, 10, GUILD_STATUS_NORMAL, 100, 0, &members, &rights);
        assert_eq!(
            runtime.items(&config, &closed, 1_000).result,
            ERROR_FEATURE_UNAVAILABLE
        );

        // Read-only queries need no BlackMarket right; mutations do.
        let member = caller(2, true, 10, GUILD_STATUS_NORMAL, 100, 0, &members, &rights);
        assert_eq!(
            runtime.items(&config, &member, 1_000).result,
            ERROR_GUILD_MISSING
        );
        let request = ListOnBlackMarketReq {
            unit_price: 500,
            count: 10,
        };
        assert_eq!(
            runtime
                .list(&config, &member, &request, 1_000, &mut |_| true)
                .response
                .result,
            ERROR_GUILD_PERMISSION
        );
        assert!(runtime.market().stalls.is_empty());

        // Permission 25 granted to official 20 passes; the leader (official 1) always passes.
        let granted_rights = [(25, vec![20])];
        let member_with_right = caller(
            2,
            true,
            10,
            GUILD_STATUS_NORMAL,
            100,
            0,
            &members,
            &granted_rights,
        );
        let listed = runtime.list(&config, &member_with_right, &request, 1_000, &mut |_| true);
        assert_eq!(listed.response.result, 0);
        assert_eq!(runtime.market().stalls.len(), 1);

        let mut leader_runtime = MarketRuntime::default();
        let leader = caller(
            1,
            true,
            10,
            GUILD_STATUS_NORMAL,
            100,
            0,
            &members,
            &granted_rights,
        );
        let leader_list = leader_runtime.list(&config, &leader, &request, 2_000, &mut |_| true);
        assert_eq!(leader_list.response.result, 0);

        let leader_no_rights = caller(1, true, 10, GUILD_STATUS_NORMAL, 100, 0, &members, &rights);
        let mut third_runtime = MarketRuntime::default();
        assert_eq!(
            third_runtime
                .list(&config, &leader_no_rights, &request, 3_000, &mut |_| true)
                .response
                .result,
            0
        );
    }

    #[test]
    fn booth_and_items_queries_project_proto_and_availability() {
        let (_root, config) = base_config();
        let members = leader_members();
        let rights: [(i64, Vec<i64>); 0] = [];
        let caller10 = caller(1, true, 10, GUILD_STATUS_NORMAL, 0, 0, &members, &rights);
        let caller20 = caller(1, true, 20, GUILD_STATUS_NORMAL, 0, 0, &members, &rights);
        let caller30 = caller(1, true, 30, GUILD_STATUS_NORMAL, 0, 0, &members, &rights);
        let runtime = MarketRuntime::new(MarketState {
            next_id: 5,
            recent_avg_price: 250,
            price_history: vec![MarketPrice {
                average: 250,
                date_hour: 1_700_000,
            }],
            stalls: vec![
                stall("stall-1", 10, 500, 10, 10, 1, 0, 10_000),
                stall("stall-2", 10, 1000, 5, 5, 2, 5_000, 10_000),
                stall("stall-3", 20, 500, 7, 7, 3, 0, 10_000),
                stall("stall-4", 20, 500, 4, 0, 4, 0, 10_000),
                stall("stall-5", 20, 1000, 6, 6, 5, 0, 500),
            ],
            ..Default::default()
        });

        let booth = runtime.booth(&config, &caller10);
        assert_eq!(booth.result, 0);
        assert_eq!(booth.recent_avg_price, 250);
        assert_eq!(booth.price_history.len(), 1);
        assert_eq!(booth.price_history[0].avg_price, 250);
        assert_eq!(booth.booths.len(), 2);
        assert_eq!(booth.booths[0].stall_unique_id, "stall-1");
        assert_eq!(booth.booths[0].unit_price, 500);
        assert_eq!(booth.booths[0].total_count, 10);
        assert_eq!(booth.booths[0].remain_count, 10);
        assert_eq!(booth.booths[0].display_available_time_ms, 0);
        assert_eq!(booth.booths[0].expire_time_ms, 10_000);
        assert_eq!(booth.booths[1].stall_unique_id, "stall-2");

        let empty_booth = runtime.booth(&config, &caller30);
        assert_eq!(empty_booth.result, ERROR_GUILD_MISSING);
        assert!(empty_booth.booths.is_empty());
        assert_eq!(empty_booth.recent_avg_price, 250);

        let at_1000 = runtime.items(&config, &caller10, 1_000);
        assert_eq!(at_1000.result, 0);
        assert_eq!(at_1000.items.len(), 1);
        assert_eq!(at_1000.items[0].unit_price, 500);
        assert_eq!(at_1000.items[0].total_remain_count, 17);
        assert_eq!(at_1000.recent_avg_price, 250);
        assert_eq!(at_1000.price_history[0].date_hour, 1_700_000);

        let at_6000 = runtime.items(&config, &caller10, 6_000);
        assert_eq!(at_6000.result, 0);
        assert_eq!(
            at_6000
                .items
                .iter()
                .map(|item| (item.unit_price, item.total_remain_count))
                .collect::<Vec<_>>(),
            vec![(500, 17), (1000, 5)]
        );

        let none = runtime.items(&config, &caller20, 20_000);
        assert_eq!(none.result, ERROR_GUILD_MISSING);
        assert!(none.items.is_empty());
    }

    #[test]
    fn trade_history_load_keeps_only_the_recent_window() {
        let trades = (0..MAX_TRADE_HISTORY + 2)
            .map(|index| MarketTrade {
                id: format!("order-{index}"),
                seller_guild_id: 10,
                buyer_guild_id: 20,
                unit_price: 500,
                count: 1,
                fee: 0,
                time_ms: index as i64,
                read: index % 2 == 0,
            })
            .collect();
        let mut runtime = MarketRuntime::default();
        runtime.load_market(MarketState {
            trades,
            ..MarketState::default()
        });
        let retained = &runtime.market().trades;
        assert_eq!(retained.len(), MAX_TRADE_HISTORY);
        assert_eq!(retained[0].id, "order-2");
        assert_eq!(
            retained.last().unwrap().id,
            format!("order-{}", MAX_TRADE_HISTORY + 1)
        );
        assert!(retained[0].read);
        assert!(!retained[1].read);
    }

    #[test]
    fn sell_and_buy_records_order_descending_and_sell_marks_read_only_on_persist() {
        let (_root, config) = base_config();
        let members = leader_members();
        let rights: [(i64, Vec<i64>); 0] = [];
        let caller10 = caller(1, true, 10, GUILD_STATUS_NORMAL, 0, 0, &members, &rights);
        let caller30 = caller(1, true, 30, GUILD_STATUS_NORMAL, 0, 0, &members, &rights);
        let mut runtime = MarketRuntime::new(MarketState {
            trades: vec![
                MarketTrade {
                    id: "order-1".into(),
                    seller_guild_id: 10,
                    buyer_guild_id: 20,
                    unit_price: 500,
                    count: 5,
                    fee: 62,
                    time_ms: 100,
                    read: false,
                },
                MarketTrade {
                    id: "order-2".into(),
                    seller_guild_id: 10,
                    buyer_guild_id: 21,
                    unit_price: 1000,
                    count: 2,
                    fee: 50,
                    time_ms: 300,
                    read: true,
                },
                MarketTrade {
                    id: "order-3".into(),
                    seller_guild_id: 10,
                    buyer_guild_id: 20,
                    unit_price: 500,
                    count: 3,
                    fee: 37,
                    time_ms: 200,
                    read: false,
                },
                MarketTrade {
                    id: "order-4".into(),
                    seller_guild_id: 20,
                    buyer_guild_id: 10,
                    unit_price: 500,
                    count: 4,
                    fee: 50,
                    time_ms: 400,
                    read: false,
                },
            ],
            ..Default::default()
        });

        let mut failed_terms = None;
        let failed = runtime.sell_records(&config, &caller10, &mut |terms| {
            failed_terms = Some(terms.clone());
            false
        });
        assert_eq!(failed.response.result, 0);
        assert!(!failed.marked_read);
        assert_eq!(
            failed
                .response
                .records
                .iter()
                .map(|record| record.order_id.as_str())
                .collect::<Vec<_>>(),
            vec!["order-2", "order-3", "order-1"]
        );
        assert!(failed.response.records[0].is_read);
        assert!(!failed.response.records[1].is_read);
        assert_eq!(failed.response.records[1].counterpart_guild_id, 20);
        assert_eq!(failed.response.records[1].fee, 37);
        assert_eq!(
            failed_terms.unwrap().order_ids,
            vec!["order-2", "order-3", "order-1"]
        );
        assert!(!runtime.market().trades[0].read);
        assert!(!runtime.market().trades[2].read);

        let persisted = runtime.sell_records(&config, &caller10, &mut |_| true);
        assert_eq!(persisted.response.result, 0);
        assert!(persisted.marked_read);
        // Upstream builds the response before marking records read.
        assert!(!persisted.response.records[1].is_read);
        assert!(runtime.market().trades[0].read);
        assert!(runtime.market().trades[2].read);
        let second = runtime.sell_records(&config, &caller10, &mut |_| true);
        assert!(second.response.records.iter().all(|record| record.is_read));

        let buys = runtime.buy_records(&config, &caller10);
        assert_eq!(buys.result, 0);
        assert_eq!(buys.records.len(), 1);
        assert_eq!(buys.records[0].order_id, "order-4");
        assert_eq!(buys.records[0].count, 4);
        let none = runtime.buy_records(&config, &caller30);
        assert_eq!(none.result, ERROR_GUILD_MISSING);
        assert!(none.records.is_empty());
    }

    #[test]
    fn list_enforces_price_step_limits_cooldown_and_duplicates() {
        let (_root, config) = base_config();
        let members = leader_members();
        let rights: [(i64, Vec<i64>); 0] = [];
        let caller_ok = caller(1, true, 10, GUILD_STATUS_NORMAL, 100, 0, &members, &rights);
        let mut runtime = MarketRuntime::default();
        let now = 1_000_000;
        let mut committed = Vec::new();
        let listed = runtime.list(
            &config,
            &caller_ok,
            &ListOnBlackMarketReq {
                unit_price: 500,
                count: 10,
            },
            now,
            &mut |terms| {
                committed.push(terms.clone());
                true
            },
        );
        assert_eq!(listed.response.result, 0);
        let terms = listed.terms.unwrap();
        assert_eq!(terms.stall_id, "stall-1");
        assert_eq!(terms.materials_before, 100);
        assert_eq!(terms.materials_after, 90);
        assert_eq!(terms.listed_at_ms, now);
        assert_eq!(terms.available_ms, now + 300_000);
        assert_eq!(terms.expires_ms, now + 86_400_000);
        assert_eq!(committed.len(), 1);
        assert_eq!(runtime.market().next_id, 1);
        assert_eq!(runtime.market().stalls.len(), 1);
        assert_eq!(runtime.market().last_listed_ms[&10], now);

        // Duplicate listing inside the configured cooldown is refused without mutation.
        let caller_after = caller(1, true, 10, GUILD_STATUS_NORMAL, 90, 0, &members, &rights);
        let mut duplicate_called = false;
        let duplicate = runtime.list(
            &config,
            &caller_after,
            &ListOnBlackMarketReq {
                unit_price: 500,
                count: 10,
            },
            now + 500,
            &mut |_| {
                duplicate_called = true;
                true
            },
        );
        assert_eq!(duplicate.response.result, ERROR_COOLDOWN);
        assert!(!duplicate_called);
        assert_eq!(runtime.market().stalls.len(), 1);
        assert_eq!(runtime.market().next_id, 1);

        // At exactly the cooldown boundary the next listing succeeds with a new id.
        let next = runtime.list(
            &config,
            &caller_after,
            &ListOnBlackMarketReq {
                unit_price: 500,
                count: 10,
            },
            now + 1_000,
            &mut |_| true,
        );
        assert_eq!(next.response.result, 0);
        assert_eq!(next.terms.unwrap().stall_id, "stall-2");
        assert_eq!(runtime.market().stalls.len(), 2);

        // Parameter/price/step/inventory boundaries.
        let mut untouched = MarketRuntime::default();
        let bad_price = untouched.list(
            &config,
            &caller_ok,
            &ListOnBlackMarketReq {
                unit_price: 501,
                count: 10,
            },
            now,
            &mut |_| true,
        );
        assert_eq!(bad_price.response.result, ERROR_PARAMETER);
        let bad_step = untouched.list(
            &config,
            &caller_ok,
            &ListOnBlackMarketReq {
                unit_price: 500,
                count: 15,
            },
            now,
            &mut |_| true,
        );
        assert_eq!(bad_step.response.result, ERROR_PARAMETER);
        let bad_count = untouched.list(
            &config,
            &caller_ok,
            &ListOnBlackMarketReq {
                unit_price: 500,
                count: 0,
            },
            now,
            &mut |_| true,
        );
        assert_eq!(bad_count.response.result, ERROR_PARAMETER);
        let poor = caller(1, true, 10, GUILD_STATUS_NORMAL, 5, 0, &members, &rights);
        let short = untouched.list(
            &config,
            &poor,
            &ListOnBlackMarketReq {
                unit_price: 500,
                count: 10,
            },
            now,
            &mut |_| true,
        );
        assert_eq!(short.response.result, ERROR_ITEMS_SHORT);
        assert!(untouched.market().stalls.is_empty());

        // Stall cap: six existing own stalls make listing GuildFull.
        let mut full = MarketRuntime::new(MarketState {
            stalls: (1..=6)
                .map(|index| stall(&format!("stall-{index}"), 10, 500, 10, 10, index, 0, 10_000))
                .collect(),
            ..Default::default()
        });
        let full_result = full.list(
            &config,
            &caller_ok,
            &ListOnBlackMarketReq {
                unit_price: 500,
                count: 10,
            },
            now,
            &mut |_| true,
        );
        assert_eq!(full_result.response.result, ERROR_GUILD_FULL);
        assert_eq!(full.market().stalls.len(), 6);

        // Callback failure leaves the market book untouched.
        let mut failed = MarketRuntime::default();
        let failure = failed.list(
            &config,
            &caller_ok,
            &ListOnBlackMarketReq {
                unit_price: 500,
                count: 10,
            },
            now,
            &mut |_| false,
        );
        assert_eq!(failure.response.result, ERROR_GUILD_MISSING);
        assert!(failure.terms.is_some());
        assert!(failed.market().stalls.is_empty());
        assert_eq!(failed.market().next_id, 0);
        assert!(failed.market().last_listed_ms.is_empty());
    }

    #[test]
    fn unlist_refunds_capped_with_confirm_and_rejects_unknown_stalls() {
        let (_root, config) = base_config();
        let members = leader_members();
        let rights: [(i64, Vec<i64>); 0] = [];
        let caller_ok = caller(
            1,
            true,
            10,
            GUILD_STATUS_NORMAL,
            999_995,
            0,
            &members,
            &rights,
        );
        let raw = MarketState {
            stalls: vec![stall("stall-1", 10, 500, 10, 10, 1, 0, 10_000)],
            ..Default::default()
        };
        let mut runtime = MarketRuntime::new(raw.clone());

        // Refund would exceed the materials cap without confirm.
        let mut called = false;
        let refused = runtime.unlist(
            &config,
            &caller_ok,
            &UnlistFromBlackMarketReq {
                stall_unique_id: "stall-1".into(),
                confirm: false,
            },
            &mut |_| {
                called = true;
                true
            },
        );
        assert_eq!(refused.response.result, ERROR_PARAMETER);
        assert!(!called);
        assert_eq!(runtime.market(), &raw);

        let confirmed = runtime.unlist(
            &config,
            &caller_ok,
            &UnlistFromBlackMarketReq {
                stall_unique_id: "stall-1".into(),
                confirm: true,
            },
            &mut |_| true,
        );
        assert_eq!(confirmed.response.result, 0);
        let terms = confirmed.terms.unwrap();
        assert_eq!(terms.remain_count, 10);
        assert_eq!(terms.materials_before, 999_995);
        assert_eq!(terms.materials_after, 1_000_000);
        assert_eq!(terms.discarded, 5);
        assert!(runtime.market().stalls.is_empty());

        // Another guild's stall or an unknown id is Parameter.
        let other = caller(1, true, 20, GUILD_STATUS_NORMAL, 0, 0, &members, &rights);
        let mut other_runtime = MarketRuntime::new(raw.clone());
        let wrong_owner = other_runtime.unlist(
            &config,
            &other,
            &UnlistFromBlackMarketReq {
                stall_unique_id: "stall-1".into(),
                confirm: true,
            },
            &mut |_| true,
        );
        assert_eq!(wrong_owner.response.result, ERROR_PARAMETER);
        let unknown = other_runtime.unlist(
            &config,
            &caller_ok,
            &UnlistFromBlackMarketReq {
                stall_unique_id: "stall-x".into(),
                confirm: true,
            },
            &mut |_| true,
        );
        assert_eq!(unknown.response.result, ERROR_PARAMETER);
        assert_eq!(other_runtime.market(), &raw);

        // Callback failure does not remove the stall.
        let mut failed_runtime = MarketRuntime::new(raw);
        let failed_again = failed_runtime.unlist(
            &config,
            &caller_ok,
            &UnlistFromBlackMarketReq {
                stall_unique_id: "stall-1".into(),
                confirm: true,
            },
            &mut |_| false,
        );
        assert_eq!(failed_again.response.result, ERROR_GUILD_MISSING);
        assert_eq!(failed_runtime.market().stalls.len(), 1);
    }

    #[test]
    fn update_checks_price_step_balances_and_callback_failure() {
        let (_root, config) = base_config();
        let members = leader_members();
        let rights: [(i64, Vec<i64>); 0] = [];
        let caller_ok = caller(1, true, 10, GUILD_STATUS_NORMAL, 20, 0, &members, &rights);
        let raw = MarketState {
            stalls: vec![stall("stall-1", 10, 500, 20, 20, 1, 0, 10_000)],
            ..Default::default()
        };
        let mut runtime = MarketRuntime::new(raw.clone());

        let bad_price = runtime.update(
            &config,
            &caller_ok,
            &UpdateBlackMarketBoothReq {
                stall_unique_id: "stall-1".into(),
                unit_price: 2500,
                count: 30,
                confirm: false,
            },
            &mut |_| true,
        );
        assert_eq!(bad_price.response.result, ERROR_PARAMETER);
        let bad_step = runtime.update(
            &config,
            &caller_ok,
            &UpdateBlackMarketBoothReq {
                stall_unique_id: "stall-1".into(),
                unit_price: 1000,
                count: 15,
                confirm: false,
            },
            &mut |_| true,
        );
        assert_eq!(bad_step.response.result, ERROR_PARAMETER);
        let unknown = runtime.update(
            &config,
            &caller_ok,
            &UpdateBlackMarketBoothReq {
                stall_unique_id: "stall-x".into(),
                unit_price: 1000,
                count: 10,
                confirm: false,
            },
            &mut |_| true,
        );
        assert_eq!(unknown.response.result, ERROR_PARAMETER);
        let poor = caller(1, true, 10, GUILD_STATUS_NORMAL, 5, 0, &members, &rights);
        let short = runtime.update(
            &config,
            &poor,
            &UpdateBlackMarketBoothReq {
                stall_unique_id: "stall-1".into(),
                unit_price: 1000,
                count: 30,
                confirm: false,
            },
            &mut |_| true,
        );
        assert_eq!(short.response.result, ERROR_ITEMS_SHORT);
        assert_eq!(runtime.market(), &raw);

        let updated = runtime.update(
            &config,
            &caller_ok,
            &UpdateBlackMarketBoothReq {
                stall_unique_id: "stall-1".into(),
                unit_price: 1000,
                count: 30,
                confirm: false,
            },
            &mut |_| true,
        );
        assert_eq!(updated.response.result, 0);
        let terms = updated.terms.unwrap();
        assert_eq!(terms.difference, 10);
        assert_eq!(terms.materials_before, 20);
        assert_eq!(terms.materials_after, 10);
        assert_eq!(terms.discarded, 0);
        let booth = &runtime.market().stalls[0];
        assert_eq!(booth.unit_price, 1000);
        assert_eq!(booth.total_count, 30);
        assert_eq!(booth.remain_count, 30);

        // Decreasing count refunds but refuses an over-cap refund without confirm.
        let rich = caller(
            1,
            true,
            10,
            GUILD_STATUS_NORMAL,
            999_995,
            0,
            &members,
            &rights,
        );
        let mut cap_runtime = MarketRuntime::new(MarketState {
            stalls: vec![stall("stall-1", 10, 500, 30, 30, 1, 0, 10_000)],
            ..Default::default()
        });
        let cap_refused = cap_runtime.update(
            &config,
            &rich,
            &UpdateBlackMarketBoothReq {
                stall_unique_id: "stall-1".into(),
                unit_price: 1000,
                count: 10,
                confirm: false,
            },
            &mut |_| true,
        );
        assert_eq!(cap_refused.response.result, ERROR_PARAMETER);
        let cap_confirmed = cap_runtime.update(
            &config,
            &rich,
            &UpdateBlackMarketBoothReq {
                stall_unique_id: "stall-1".into(),
                unit_price: 1000,
                count: 10,
                confirm: true,
            },
            &mut |_| true,
        );
        assert_eq!(cap_confirmed.response.result, 0);
        let terms = cap_confirmed.terms.unwrap();
        assert_eq!(terms.difference, -20);
        assert_eq!(terms.materials_after, 1_000_000);
        assert_eq!(terms.discarded, 15);
        let booth = &cap_runtime.market().stalls[0];
        assert_eq!(booth.total_count, 10);
        assert_eq!(booth.remain_count, 10);

        let mut failed = MarketRuntime::new(raw);
        let failure = failed.update(
            &config,
            &caller_ok,
            &UpdateBlackMarketBoothReq {
                stall_unique_id: "stall-1".into(),
                unit_price: 1000,
                count: 30,
                confirm: false,
            },
            &mut |_| false,
        );
        assert_eq!(failure.response.result, ERROR_GUILD_MISSING);
        assert!(failure.terms.is_some());
        assert_eq!(failed.market().stalls[0].unit_price, 500);
        assert_eq!(failed.market().stalls[0].remain_count, 20);
        assert_eq!(failed.market().stalls[0].total_count, 20);
    }

    #[test]
    fn buy_fills_fifo_charges_fees_caps_materials_and_records_history() {
        let (_root, config) = base_config();
        let members = leader_members();
        let rights: [(i64, Vec<i64>); 0] = [];
        let buyer = caller(
            1,
            true,
            10,
            GUILD_STATUS_NORMAL,
            0,
            10_000,
            &members,
            &rights,
        );
        let raw = MarketState {
            stalls: vec![
                stall("stall-0", 10, 500, 100, 100, 50, 0, 10_000),
                stall("stall-1", 21, 500, 5, 5, 100, 0, 10_000),
                stall("stall-2", 22, 500, 10, 10, 200, 0, 10_000),
            ],
            ..Default::default()
        };
        let sellers = BTreeMap::from([
            (
                21,
                MarketGuildAccount {
                    guild_id: 21,
                    materials: 0,
                    money: 0,
                },
            ),
            (
                22,
                MarketGuildAccount {
                    guild_id: 22,
                    materials: 0,
                    money: 0,
                },
            ),
        ]);
        let lookup = |guild_id: i64| sellers.get(&guild_id).copied();
        let mut runtime = MarketRuntime::new(raw.clone());

        let buy = runtime.buy(
            &config,
            &buyer,
            &BuyBlackMarketItemReq {
                unit_price: 500,
                buy_count: 10,
                confirm: false,
            },
            1_000,
            &lookup,
            &mut |_| true,
        );
        assert_eq!(buy.response.result, 0);
        let terms = buy.terms.unwrap();
        assert_eq!(terms.total, 5_000);
        assert_eq!(terms.total_fees, 124);
        assert_eq!(terms.fills.len(), 2);
        assert_eq!(
            (
                terms.fills[0].stall_id.as_str(),
                terms.fills[0].count,
                terms.fills[0].fee
            ),
            ("stall-1", 5, 62)
        );
        assert_eq!(
            (
                terms.fills[1].stall_id.as_str(),
                terms.fills[1].count,
                terms.fills[1].fee
            ),
            ("stall-2", 5, 62)
        );
        assert_eq!(terms.buyer_change.materials_before, 0);
        assert_eq!(terms.buyer_change.materials_after, 10);
        assert_eq!(terms.buyer_change.money_after, 5_000);
        assert_eq!(terms.buyer_change.discarded, 0);
        assert_eq!(
            terms
                .seller_changes
                .iter()
                .map(|change| (change.guild_id, change.money_after))
                .collect::<Vec<_>>(),
            vec![(21, 2438), (22, 2438)]
        );
        assert_eq!(terms.notify_sell_record_guilds, vec![21, 22]);
        assert_eq!(terms.resource_changed_guilds, vec![10, 21, 22]);
        assert_eq!(
            terms
                .trades
                .iter()
                .map(|trade| (trade.id.as_str(), trade.count, trade.fee))
                .collect::<Vec<_>>(),
            vec![("order-1", 5, 62), ("order-2", 5, 62)]
        );

        assert_eq!(runtime.market().next_id, 2);
        assert_eq!(runtime.market().trades.len(), 2);
        assert_eq!(
            runtime
                .market()
                .stalls
                .iter()
                .map(|stall| (stall.id.as_str(), stall.remain_count))
                .collect::<Vec<_>>(),
            vec![("stall-0", 100), ("stall-2", 5)]
        );
        assert_eq!(runtime.market().recent_avg_price, 500);
        assert_eq!(runtime.market().recent_prices, vec![500]);
        assert_eq!(runtime.market().price_history.len(), 1);
        assert_eq!(runtime.market().price_history[0].average, 500);

        // Duplicate purchase beyond remaining stock is refused and changes nothing.
        let mut duplicate_called = false;
        let exhausted = runtime.buy(
            &config,
            &buyer,
            &BuyBlackMarketItemReq {
                unit_price: 500,
                buy_count: 10,
                confirm: false,
            },
            1_500,
            &lookup,
            &mut |_| {
                duplicate_called = true;
                true
            },
        );
        assert_eq!(exhausted.response.result, ERROR_ITEMS_SHORT);
        assert!(!duplicate_called);
        assert_eq!(runtime.market().trades.len(), 2);
        assert_eq!(runtime.market().next_id, 2);
        assert_eq!(runtime.market().price_history.len(), 1);
    }

    #[test]
    fn buy_enforces_cap_confirm_funds_overflow_and_callback_failure() {
        let (_root, config) = base_config();
        let members = leader_members();
        let rights: [(i64, Vec<i64>); 0] = [];
        let sellers = BTreeMap::from([(
            21,
            MarketGuildAccount {
                guild_id: 21,
                materials: 0,
                money: 0,
            },
        )]);
        let lookup = |guild_id: i64| sellers.get(&guild_id).copied();
        let raw = MarketState {
            stalls: vec![stall("stall-1", 21, 500, 10, 10, 1, 0, 10_000)],
            ..Default::default()
        };

        // Cap overflow needs confirm, then caps and discards the excess.
        let rich = caller(
            1,
            true,
            10,
            GUILD_STATUS_NORMAL,
            999_995,
            5_000,
            &members,
            &rights,
        );
        let mut runtime = MarketRuntime::new(raw.clone());
        let refused = runtime.buy(
            &config,
            &rich,
            &BuyBlackMarketItemReq {
                unit_price: 500,
                buy_count: 10,
                confirm: false,
            },
            1_000,
            &lookup,
            &mut |_| true,
        );
        assert_eq!(refused.response.result, ERROR_PARAMETER);
        assert_eq!(runtime.market(), &raw);
        let confirmed = runtime.buy(
            &config,
            &rich,
            &BuyBlackMarketItemReq {
                unit_price: 500,
                buy_count: 10,
                confirm: true,
            },
            1_000,
            &lookup,
            &mut |_| true,
        );
        assert_eq!(confirmed.response.result, 0);
        let terms = confirmed.terms.unwrap();
        assert_eq!(terms.buyer_change.materials_after, 1_000_000);
        assert_eq!(terms.buyer_change.discarded, 5);
        assert_eq!(terms.buyer_change.money_after, 0);
        assert_eq!(terms.total_fees, 125);
        assert_eq!(terms.seller_changes[0].money_after, 4_875);

        // Insufficient guild funds.
        let poor = caller(
            1,
            true,
            10,
            GUILD_STATUS_NORMAL,
            0,
            4_999,
            &members,
            &rights,
        );
        let mut poor_runtime = MarketRuntime::new(raw.clone());
        let mut called = false;
        let short = poor_runtime.buy(
            &config,
            &poor,
            &BuyBlackMarketItemReq {
                unit_price: 500,
                buy_count: 10,
                confirm: false,
            },
            1_000,
            &lookup,
            &mut |_| {
                called = true;
                true
            },
        );
        assert_eq!(short.response.result, ERROR_GUILD_FUNDS_SHORT);
        assert!(!called);
        assert_eq!(poor_runtime.market(), &raw);

        // Multiplication overflow is Parameter before funds are considered.
        let huge_price = 5_000_000_000_000_000_000_i64;
        let huge_raw = MarketState {
            stalls: vec![stall("stall-1", 21, huge_price, 3, 3, 1, 0, 10_000)],
            ..Default::default()
        };
        let leader = caller(1, true, 10, GUILD_STATUS_NORMAL, 0, 0, &members, &rights);
        let mut huge_runtime = MarketRuntime::new(huge_raw.clone());
        let overflow = huge_runtime.buy(
            &config,
            &leader,
            &BuyBlackMarketItemReq {
                unit_price: huge_price,
                buy_count: 3,
                confirm: false,
            },
            1_000,
            &lookup,
            &mut |_| true,
        );
        assert_eq!(overflow.response.result, ERROR_PARAMETER);
        assert_eq!(huge_runtime.market(), &huge_raw);

        // Own stalls are not eligible.
        let own_raw = MarketState {
            stalls: vec![stall("stall-1", 10, 500, 10, 10, 1, 0, 10_000)],
            ..Default::default()
        };
        let mut own_runtime = MarketRuntime::new(own_raw.clone());
        let own = own_runtime.buy(
            &config,
            &rich,
            &BuyBlackMarketItemReq {
                unit_price: 500,
                buy_count: 10,
                confirm: false,
            },
            1_000,
            &lookup,
            &mut |_| true,
        );
        assert_eq!(own.response.result, ERROR_ITEMS_SHORT);
        assert_eq!(own_runtime.market(), &own_raw);

        // Missing seller fails closed without mutation.
        let missing_lookup = |_guild_id: i64| None;
        let mut missing_runtime = MarketRuntime::new(raw.clone());
        let missing = missing_runtime.buy(
            &config,
            &rich,
            &BuyBlackMarketItemReq {
                unit_price: 500,
                buy_count: 10,
                confirm: true,
            },
            1_000,
            &missing_lookup,
            &mut |_| true,
        );
        assert_eq!(missing.response.result, ERROR_GUILD_MISSING);
        assert_eq!(missing_runtime.market(), &raw);

        // Seller credit overflow is Parameter.
        let overflowing_sellers = BTreeMap::from([(
            21,
            MarketGuildAccount {
                guild_id: 21,
                materials: 0,
                money: i64::MAX - 100,
            },
        )]);
        let overflowing_lookup = |guild_id: i64| overflowing_sellers.get(&guild_id).copied();
        let mut overflow_runtime = MarketRuntime::new(raw.clone());
        let overflow_seller = overflow_runtime.buy(
            &config,
            &rich,
            &BuyBlackMarketItemReq {
                unit_price: 500,
                buy_count: 10,
                confirm: true,
            },
            1_000,
            &overflowing_lookup,
            &mut |_| true,
        );
        assert_eq!(overflow_seller.response.result, ERROR_PARAMETER);
        assert_eq!(overflow_runtime.market(), &raw);

        // Callback failure leaves stalls, trades, NextId and prices untouched.
        let mut failed_runtime = MarketRuntime::new(raw.clone());
        let failed = failed_runtime.buy(
            &config,
            &rich,
            &BuyBlackMarketItemReq {
                unit_price: 500,
                buy_count: 10,
                confirm: true,
            },
            1_000,
            &lookup,
            &mut |_| false,
        );
        assert_eq!(failed.response.result, ERROR_GUILD_MISSING);
        assert!(failed.terms.is_some());
        assert_eq!(failed_runtime.market(), &raw);
        assert_eq!(failed_runtime.market().recent_avg_price, 100);
        assert_eq!(failed_runtime.market().price_history.len(), 0);
    }

    #[test]
    fn expire_due_refunds_capped_recovers_orphans_and_honors_callback() {
        let (_root, config) = base_config();
        let raw = MarketState {
            stalls: vec![
                stall("stall-1", 10, 500, 10, 10, 1, 0, 1_000),
                stall("stall-2", 99, 500, 8, 8, 2, 0, 50_000),
                stall("stall-3", 20, 500, 4, 4, 3, 0, 50_000),
            ],
            ..Default::default()
        };
        let accounts = BTreeMap::from([
            (
                10,
                MarketGuildAccount {
                    guild_id: 10,
                    materials: 999_995,
                    money: 7,
                },
            ),
            (
                20,
                MarketGuildAccount {
                    guild_id: 20,
                    materials: 0,
                    money: 0,
                },
            ),
        ]);
        let lookup = |guild_id: i64| accounts.get(&guild_id).copied();
        let mut runtime = MarketRuntime::new(raw.clone());

        let failed = runtime.expire_due(&config, 2_000, &lookup, &mut |_| false);
        assert_eq!(failed.result, ERROR_GUILD_MISSING);
        assert!(!failed.committed);
        assert!(failed.terms.is_some());
        assert_eq!(runtime.market(), &raw);

        let mut observed = None;
        let expired = runtime.expire_due(&config, 2_000, &lookup, &mut |terms| {
            observed = Some(terms.clone());
            true
        });
        assert_eq!(expired.result, 0);
        assert!(expired.committed);
        let terms = observed.unwrap();
        assert_eq!(terms.expired_stall_ids, vec!["stall-1", "stall-2"]);
        assert_eq!(terms.removed_stalls.len(), 2);
        assert_eq!(terms.recovery_stalls.len(), 1);
        assert_eq!(terms.recovery_stalls[0].id, "stall-2");
        assert_eq!(terms.discarded, 5);
        assert_eq!(terms.guild_changes.len(), 1);
        let change = &terms.guild_changes[0];
        assert_eq!(change.guild_id, 10);
        assert_eq!(change.materials_before, 999_995);
        assert_eq!(change.materials_after, 1_000_000);
        assert_eq!(change.discarded, 5);
        assert_eq!(change.money_before, 7);
        assert_eq!(change.money_after, 7);
        assert_eq!(
            runtime
                .market()
                .stalls
                .iter()
                .map(|stall| stall.id.as_str())
                .collect::<Vec<_>>(),
            vec!["stall-3"]
        );
        assert_eq!(runtime.market().recovery_stalls.len(), 1);
        assert_eq!(runtime.market().recovery_stalls[0].guild_id, 99);

        // Nothing due: no callback, no mutation.
        let mut quiet_called = false;
        let quiet = runtime.expire_due(&config, 3_000, &lookup, &mut |_| {
            quiet_called = true;
            true
        });
        assert_eq!(quiet.result, 0);
        assert!(!quiet.committed);
        assert!(!quiet_called);
    }

    #[test]
    fn market_state_uses_upstream_pascal_case_and_recent_avg_default() {
        let default_state = MarketState::default();
        assert_eq!(default_state.recent_avg_price, 100);
        let value = serde_json::to_value(&default_state).unwrap();
        assert_eq!(value["RecentAvgPrice"], 100);
        assert_eq!(value["NextId"], 0);
        let decoded: MarketState = serde_json::from_value(json!({"NextId": 3})).unwrap();
        assert_eq!(decoded.next_id, 3);
        assert_eq!(decoded.recent_avg_price, 100);
    }

    const MARKET_SCENE: i64 = 10111;
    const LOOP_NOW: i64 = 1_000_000;

    struct MarketRoles {
        a_leader: RoleRow,
        a_member: RoleRow,
        a_offline: RoleRow,
        b_leader: RoleRow,
        b_member: RoleRow,
        b_offline: RoleRow,
        c_leader: RoleRow,
        outsider: RoleRow,
    }

    struct MarketHarness {
        state: LoopState,
        _root: TestRoot,
        guild_a: i64,
        guild_b: i64,
        guild_c: i64,
        roles: MarketRoles,
        receivers: HashMap<u64, mpsc::Receiver<ro3_net::Outbound>>,
    }

    impl MarketHarness {
        async fn request(&mut self, session_id: u64, msg_id: u32, body: &[u8], now_ms: i64) {
            self.state
                .guild_market_request_at(session_id, msg_id, body, now_ms)
                .await
                .unwrap();
        }

        fn take_frames(&mut self, session_id: u64) -> Vec<(u32, Vec<u8>)> {
            let rx = self
                .receivers
                .get_mut(&session_id)
                .expect("online test session");
            drain_market_frames(rx)
        }

        fn store(&self) -> GuildMarketStore {
            self.state.guild_market_store()
        }

        async fn balances(&self, guild_id: i64) -> (i64, i64) {
            self.store()
                .load_guild_balance(guild_id)
                .await
                .unwrap()
                .expect("guild row")
        }
    }

    fn loop_market_tables(function_closed: bool) -> Value {
        let function_config = if function_closed {
            json!({"78": {"_iID": 78, "_kOpenCondition": 999}})
        } else {
            json!({})
        };
        json!({
            "PublicParamConfig": {
                "BlackMarketPriceAdjust": [500, 4, 4],
                "BlackMarketSellStep": 10,
                "BlackMarketStallCount": 6,
                "BlackMarketListCooldownSec": 1,
                "BlackMarketDelayRangeSec": [300, 600],
                "BlackMarketItemValidSec": 86400,
                "BlackMarketFeeRate": 250,
                "BlackMarketRecentAvgSample": 10
            },
            "GuildSettingConfig": {
                "GuildMaterialsMax": {"_kValue": 1000000}
            },
            "FunctionConfig": function_config
        })
    }

    async fn create_market_role(
        roles: &RoleStore,
        account: &str,
        name: &str,
        spawn: Spawn,
    ) -> RoleRow {
        roles
            .create(NewRole {
                account,
                area: 1,
                name,
                sex: 1,
                career: 1000,
                hair: 0,
                spawn,
            })
            .await
            .unwrap()
    }

    async fn market_harness(function_closed: bool) -> MarketHarness {
        let root = TestRoot(temp_root("ro3-guild-market-loop"));
        let config_dir = root.0.join("data/config");
        std::fs::create_dir_all(&config_dir).unwrap();
        for (name, value) in loop_market_tables(function_closed)
            .as_object()
            .expect("loop tables")
        {
            std::fs::write(
                config_dir.join(format!("{name}.json")),
                serde_json::to_vec(value).unwrap(),
            )
            .unwrap();
        }
        let db = Arc::new(Db::open(DbConfig::new(root.0.join("prontera.db"))).unwrap());
        let roles = Arc::new(RoleStore::new(db, 6));
        let spawn = Spawn {
            scene_entry: MARKET_SCENE,
            x: 1.0,
            y: 2.0,
            z: 3.0,
            face: 0.0,
        };
        let a_leader = create_market_role(&roles, "market-a-leader", "ALeader", spawn).await;
        let a_member = create_market_role(&roles, "market-a-member", "AMember", spawn).await;
        let a_offline = create_market_role(&roles, "market-a-offline", "AOffline", spawn).await;
        let b_leader = create_market_role(&roles, "market-b-leader", "BLeader", spawn).await;
        let b_member = create_market_role(&roles, "market-b-member", "BMember", spawn).await;
        let b_offline = create_market_role(&roles, "market-b-offline", "BOffline", spawn).await;
        let c_leader = create_market_role(&roles, "market-c-leader", "CLeader", spawn).await;
        let outsider = create_market_role(&roles, "market-outsider", "Outsider", spawn).await;
        let data = Arc::new(WorldData::new(Arc::new(GameData::load(
            root.0.join("data"),
        ))));
        let mut state = LoopState::new(
            WorldConfig::default(),
            roles.clone(),
            data,
            Arc::new(WorldMetrics::default()),
            GateAuthRegistry::new(),
            Arc::new(parking_lot::Mutex::new(reconnect::RefusalLimiter::default())),
        );
        let guild_a = state
            .guild_store
            .create(
                a_leader.id,
                "Alpha".into(),
                1000,
                1,
                0,
                String::new(),
                Vec::new(),
                1_000,
            )
            .await
            .unwrap();
        state
            .guild_store
            .add_member(guild_a, a_member.id, "AMember".into(), 1000, 1, 0, 1_000)
            .await
            .unwrap();
        state
            .guild_store
            .add_member(guild_a, a_offline.id, "AOffline".into(), 1000, 1, 0, 1_000)
            .await
            .unwrap();
        let guild_b = state
            .guild_store
            .create(
                b_leader.id,
                "Beta".into(),
                1000,
                1,
                0,
                String::new(),
                Vec::new(),
                1_000,
            )
            .await
            .unwrap();
        state
            .guild_store
            .add_member(guild_b, b_member.id, "BMember".into(), 1000, 1, 0, 1_000)
            .await
            .unwrap();
        state
            .guild_store
            .add_member(guild_b, b_offline.id, "BOffline".into(), 1000, 1, 0, 1_000)
            .await
            .unwrap();
        let guild_c = state
            .guild_store
            .create(
                c_leader.id,
                "Gamma".into(),
                1000,
                1,
                0,
                String::new(),
                Vec::new(),
                1_000,
            )
            .await
            .unwrap();
        state
            .roles
            .db()
            .write(move |conn| {
                for (guild_id, materials, funds) in [
                    (guild_a, 100_i64, 10_000_i64),
                    (guild_b, 100_i64, 0_i64),
                    (guild_c, 100_i64, 0_i64),
                ] {
                    conn.execute(
                        "UPDATE guild SET materials = ?1, funds = ?2 WHERE id = ?3",
                        (materials, funds, guild_id),
                    )?;
                }
                Ok(())
            })
            .await
            .unwrap();
        let mut receivers = HashMap::new();
        for (session_id, account, stored) in [
            (1_u64, "market-a-leader", &a_leader),
            (2, "market-a-member", &a_member),
            (3, "market-b-leader", &b_leader),
            (4, "market-b-member", &b_member),
            (5, "market-outsider", &outsider),
            (6, "market-c-leader", &c_leader),
        ] {
            let rx = insert_market_session(&mut state, session_id, account, stored);
            receivers.insert(session_id, rx);
        }
        MarketHarness {
            state,
            _root: root,
            guild_a,
            guild_b,
            guild_c,
            roles: MarketRoles {
                a_leader,
                a_member,
                a_offline,
                b_leader,
                b_member,
                b_offline,
                c_leader,
                outsider,
            },
            receivers,
        }
    }

    fn insert_market_session(
        state: &mut LoopState,
        session_id: u64,
        account: &str,
        stored: &RoleRow,
    ) -> mpsc::Receiver<ro3_net::Outbound> {
        let (tx, rx) = mpsc::channel(256);
        let channel = ro3_net::ChannelHandle::test_channel(tx);
        let channel_id = channel.id();
        let mut row = stored.clone();
        row.scene_entry = MARKET_SCENE;
        let role = RoleInWorld {
            row,
            scene: MARKET_SCENE,
            scene_generation: 1,
            instance_id: 0,
            pos: [1.0, 2.0, 3.0],
            face: 0.0,
            scene_loading: false,
            scene_loading_deadline_ms: 0,
            scene_recovery_required: false,
            checkpoint: Checkpoint {
                id: stored.id,
                revision: 0,
                scene: MARKET_SCENE,
                pos: [1.0, 2.0, 3.0],
                face: 0.0,
            },
            dirty: false,
            last_save: std::time::Instant::now(),
            retry_after: None,
            properties: Vec::new(),
            speed_cm: 0,
            allowance: Default::default(),
            walk_hold_until_ms: 0,
            walk_hold_cast_id: 0,
            hp: 0,
            sp: 0,
            dead: false,
            revive_deadline_ms: 0,
            next_swing_ms: 0,
            skill_cds: HashMap::new(),
            skill_cd_starts: HashMap::new(),
            skill_mode_cds: HashMap::new(),
            skill_mode_cd_starts: HashMap::new(),
            skills: DbSkillData::default(),
            skills_raw: None,
            stat_plans: BaseAttrInfo::default(),
            auto_decompose: AutoDecomposeSetting::default(),
            mvp_info: Default::default(),
            power: PowerSnapshot {
                current: power_unit(0),
                history: power_unit(0),
                package: Default::default(),
            },
            equip_levels: Default::default(),
            card_plans: DbStorageHoleInfo::default(),
            talents: DbSeasonTalent::default(),
            talent_attributes: Vec::new(),
            new_activity: DbNewActivityInfo::default(),
            new_activity_raw: None,
            daily_activity: DbDailyActivityInfo::default(),
            daily_epoch: 0,
            weekly_epoch: 0,
            stage_rewards: DbStageRewardInfo::default(),
            growth_class: DbGrowthClassInfo::default(),
            items: Vec::new(),
            currency: Vec::new(),
            item_use_times: Default::default(),
            shop: Default::default(),
            task_book: None,
            item_cds: HashMap::new(),
            item_group_cds: HashMap::new(),
            buffs: Vec::new(),
            control: Default::default(),
        };
        state.sessions.insert(
            session_id,
            Session {
                id: session_id,
                account: account.into(),
                channel,
                self_pending: false,
                reload_generation: None,
                deferred: RefCell::new(DeferredGame::default()),
                stage: Stage::InWorld,
                role: Some(role),
                settings: None,
                sync_versions: HashMap::new(),
                view_limit: crate::aoi::MAX_VIEW,
                name_board_limit: 1000,
                name_board_snapshot: RefCell::new(Vec::new()),
                initial_ready: false,
                interrupted_casts: Vec::new(),
                unit_team_id: 0,
            },
        );
        state.role_owner.insert(stored.id, session_id);
        state.live_channels.insert(channel_id);
        state.live_transports.insert(session_id);
        rx
    }

    fn drain_market_frames(rx: &mut mpsc::Receiver<ro3_net::Outbound>) -> Vec<(u32, Vec<u8>)> {
        let mut outputs = Vec::new();
        while let Ok(frame) = rx.try_recv() {
            let ro3_net::Outbound::Frame { body, .. } = frame else {
                continue;
            };
            let envelope = EntityMessage::decode(body.as_ref()).unwrap();
            let msg_id = u32::from_le_bytes(envelope.parameters[..4].try_into().unwrap());
            outputs.push((msg_id, envelope.parameters[4..].to_vec()));
        }
        outputs
    }

    fn decode_market_msg<M: Message + Default>(frames: &[(u32, Vec<u8>)], msg_id: u32) -> Vec<M> {
        frames
            .iter()
            .filter(|(id, _)| *id == msg_id)
            .map(|(_, bytes)| M::decode(bytes.as_slice()).unwrap())
            .collect()
    }

    fn list_body(unit_price: i64, count: i64) -> Vec<u8> {
        ListOnBlackMarketReq { unit_price, count }.encode_to_vec()
    }

    fn buy_body(unit_price: i64, buy_count: i64, confirm: bool) -> Vec<u8> {
        BuyBlackMarketItemReq {
            unit_price,
            buy_count,
            confirm,
        }
        .encode_to_vec()
    }

    #[tokio::test]
    async fn loop_persists_state_and_fails_closed_on_corrupt_blob() {
        let mut h = market_harness(false).await;
        let offline_id = h.roles.a_offline.id;
        h.request(1, MSG_MARKET_LIST, &list_body(500, 10), LOOP_NOW)
            .await;
        let frames = h.take_frames(1);
        let rsp: ListOnBlackMarketRsp = decode_market_msg(&frames, MSG_MARKET_LIST).pop().unwrap();
        assert_eq!(rsp.result, 0);
        let pushes: Vec<GuildBaseInfoChangeNtf> =
            decode_market_msg(&frames, crate::msg_id::GUILD_BASE_CHANGE);
        assert_eq!(pushes.len(), 1);
        let resource = pushes[0].resource.as_ref().unwrap();
        assert_eq!((resource.materials, resource.money), (90, 10_000));

        let member_frames = h.take_frames(2);
        assert_eq!(
            decode_market_msg::<GuildBaseInfoChangeNtf>(
                &member_frames,
                crate::msg_id::GUILD_BASE_CHANGE
            )
            .len(),
            1
        );
        assert!(h.state.role_owner.get(&offline_id).is_none());
        assert_eq!(h.balances(h.guild_a).await, (90, 10_000));

        let blob = h.store().load().await.unwrap().unwrap();
        let persisted: MarketState = serde_json::from_slice(&blob).unwrap();
        assert_eq!(persisted.next_id, 1);
        assert_eq!(persisted.stalls.len(), 1);
        assert_eq!(persisted.stalls[0].id, "stall-1");

        // A process-local runtime reset reloads the persisted stall.
        h.state.guild_market = MarketRuntime::default();
        h.request(1, MSG_MARKET_BOOTH, &[], LOOP_NOW + 100).await;
        let booth: GetBlackMarketBoothRsp = decode_market_msg(&h.take_frames(1), MSG_MARKET_BOOTH)
            .pop()
            .unwrap();
        assert_eq!(booth.result, 0);
        assert_eq!(booth.booths.len(), 1);
        assert_eq!(booth.booths[0].stall_unique_id, "stall-1");
        assert_eq!(booth.booths[0].remain_count, 10);

        // Corrupt bytes fail closed and are never reset or overwritten.
        h.store().save(b"{broken".to_vec()).await.unwrap();
        h.state.guild_market = MarketRuntime::default();
        h.request(1, MSG_MARKET_LIST, &list_body(500, 10), LOOP_NOW + 2_000)
            .await;
        let failed: ListOnBlackMarketRsp = decode_market_msg(&h.take_frames(1), MSG_MARKET_LIST)
            .pop()
            .unwrap();
        assert_eq!(failed.result, ERROR_GUILD_MISSING);
        assert_eq!(
            h.store().load().await.unwrap().unwrap(),
            b"{broken".to_vec()
        );
        assert_eq!(h.balances(h.guild_a).await, (90, 10_000));
    }

    #[tokio::test]
    async fn loop_gates_membership_function_permission_and_guild_status() {
        let mut h = market_harness(false).await;
        h.request(5, MSG_MARKET_LIST, &list_body(500, 10), LOOP_NOW)
            .await;
        let outsider: ListOnBlackMarketRsp = decode_market_msg(&h.take_frames(5), MSG_MARKET_LIST)
            .pop()
            .unwrap();
        assert_eq!(outsider.result, ERROR_NOT_IN_GUILD);

        h.request(2, MSG_MARKET_LIST, &list_body(500, 10), LOOP_NOW)
            .await;
        let member: ListOnBlackMarketRsp = decode_market_msg(&h.take_frames(2), MSG_MARKET_LIST)
            .pop()
            .unwrap();
        assert_eq!(member.result, ERROR_GUILD_PERMISSION);

        let leader_id = h.roles.a_leader.id;
        let guild_a = h.guild_a;
        h.state
            .guild_store
            .set_rights(guild_a, leader_id, vec![(20, vec![25])])
            .await
            .unwrap();
        h.request(2, MSG_MARKET_LIST, &list_body(500, 10), LOOP_NOW)
            .await;
        let allowed: ListOnBlackMarketRsp = decode_market_msg(&h.take_frames(2), MSG_MARKET_LIST)
            .pop()
            .unwrap();
        assert_eq!(allowed.result, 0);
        assert_eq!(h.balances(guild_a).await, (90, 10_000));

        let mut closed = market_harness(true).await;
        closed
            .request(1, MSG_MARKET_LIST, &list_body(500, 10), LOOP_NOW)
            .await;
        let closed_rsp: ListOnBlackMarketRsp =
            decode_market_msg(&closed.take_frames(1), MSG_MARKET_LIST)
                .pop()
                .unwrap();
        assert_eq!(closed_rsp.result, ERROR_FEATURE_UNAVAILABLE);

        let mut non_normal = market_harness(false).await;
        let guild_a = non_normal.guild_a;
        non_normal
            .state
            .roles
            .db()
            .write(move |conn| {
                conn.execute("UPDATE guild SET status = 1 WHERE id = ?1", [guild_a])?;
                Ok(())
            })
            .await
            .unwrap();
        non_normal
            .request(1, MSG_MARKET_LIST, &list_body(500, 10), LOOP_NOW)
            .await;
        let status_rsp: ListOnBlackMarketRsp =
            decode_market_msg(&non_normal.take_frames(1), MSG_MARKET_LIST)
                .pop()
                .unwrap();
        assert_eq!(status_rsp.result, ERROR_FEATURE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn loop_buy_fills_fifo_persists_balances_and_limits_pushes() {
        let mut h = market_harness(false).await;
        let guild_a = h.guild_a;
        let guild_b = h.guild_b;
        let guild_c = h.guild_c;
        let b_offline = h.roles.b_offline.id;

        // Gamma lists first (earlier CreatedMs), Beta lists second.
        h.request(6, MSG_MARKET_LIST, &list_body(500, 10), 999_000)
            .await;
        let c_list: ListOnBlackMarketRsp = decode_market_msg(&h.take_frames(6), MSG_MARKET_LIST)
            .pop()
            .unwrap();
        assert_eq!(c_list.result, 0);
        h.request(3, MSG_MARKET_LIST, &list_body(500, 10), 1_000_000)
            .await;
        let b_list: ListOnBlackMarketRsp = decode_market_msg(&h.take_frames(3), MSG_MARKET_LIST)
            .pop()
            .unwrap();
        assert_eq!(b_list.result, 0);
        for session_id in 1..=6 {
            let _ = h.take_frames(session_id);
        }

        h.request(1, MSG_MARKET_BUY, &buy_body(500, 15, false), 1_500_000)
            .await;
        let a_leader_frames = h.take_frames(1);
        let buy_rsp: BuyBlackMarketItemRsp = decode_market_msg(&a_leader_frames, MSG_MARKET_BUY)
            .pop()
            .unwrap();
        assert_eq!(buy_rsp.result, 0);
        assert!(a_leader_frames.iter().all(|(id, _)| *id != 32214));
        let a_pushes: Vec<GuildBaseInfoChangeNtf> =
            decode_market_msg(&a_leader_frames, crate::msg_id::GUILD_BASE_CHANGE);
        assert_eq!(a_pushes.len(), 1);
        let a_resource = a_pushes[0].resource.as_ref().unwrap();
        assert_eq!((a_resource.materials, a_resource.money), (115, 2_500));
        assert!(decode_market_msg::<BlackMarketSellRecordNtf>(
            &a_leader_frames,
            MSG_MARKET_SELL_RECORD_NTF
        )
        .is_empty());

        let a_member_frames = h.take_frames(2);
        assert_eq!(
            decode_market_msg::<GuildBaseInfoChangeNtf>(
                &a_member_frames,
                crate::msg_id::GUILD_BASE_CHANGE
            )
            .len(),
            1
        );
        assert!(decode_market_msg::<BlackMarketSellRecordNtf>(
            &a_member_frames,
            MSG_MARKET_SELL_RECORD_NTF
        )
        .is_empty());

        for (session_id, expected_money) in [(3, 2_438), (4, 2_438), (6, 4_875)] {
            let frames = h.take_frames(session_id);
            let pushes: Vec<GuildBaseInfoChangeNtf> =
                decode_market_msg(&frames, crate::msg_id::GUILD_BASE_CHANGE);
            assert_eq!(pushes.len(), 1, "session {session_id}");
            let resource = pushes[0].resource.as_ref().unwrap();
            assert_eq!(
                (resource.materials, resource.money),
                (90, expected_money),
                "session {session_id}"
            );
            assert_eq!(
                decode_market_msg::<BlackMarketSellRecordNtf>(&frames, MSG_MARKET_SELL_RECORD_NTF)
                    .len(),
                1,
                "session {session_id}"
            );
        }
        assert!(h.take_frames(5).is_empty());
        assert!(h.state.role_owner.get(&b_offline).is_none());

        assert_eq!(h.balances(guild_a).await, (115, 2_500));
        assert_eq!(h.balances(guild_b).await, (90, 2_438));
        assert_eq!(h.balances(guild_c).await, (90, 4_875));
        let state = h.state.guild_market.market().clone();
        assert_eq!(state.stalls.len(), 1);
        assert_eq!(state.stalls[0].id, "stall-2");
        assert_eq!(state.stalls[0].remain_count, 5);
        assert_eq!(state.trades.len(), 2);
        assert_eq!(
            (
                state.trades[0].seller_guild_id,
                state.trades[0].count,
                state.trades[0].fee
            ),
            (guild_c, 10, 125)
        );
        assert_eq!(
            (
                state.trades[1].seller_guild_id,
                state.trades[1].count,
                state.trades[1].fee
            ),
            (guild_b, 5, 62)
        );
        let receipts: i64 = h
            .state
            .roles
            .db()
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM operation_receipt
                     WHERE command_kind = 'guild-market/buy'",
                    [],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(receipts, 1);

        // 83905 marks sell records read only after the state save succeeds.
        h.request(3, MSG_MARKET_SELL_RECORDS, &[], 1_500_100).await;
        let first: GetBlackMarketSellRecordsRsp =
            decode_market_msg(&h.take_frames(3), MSG_MARKET_SELL_RECORDS)
                .pop()
                .unwrap();
        assert_eq!(first.result, 0);
        assert_eq!(first.records.len(), 1);
        assert!(!first.records[0].is_read);
        h.state.guild_market = MarketRuntime::default();
        h.request(3, MSG_MARKET_SELL_RECORDS, &[], 1_500_200).await;
        let second: GetBlackMarketSellRecordsRsp =
            decode_market_msg(&h.take_frames(3), MSG_MARKET_SELL_RECORDS)
                .pop()
                .unwrap();
        assert!(second.records[0].is_read);
        let stored: MarketState =
            serde_json::from_slice(&h.store().load().await.unwrap().unwrap()).unwrap();
        assert!(stored.trades[1].read);
    }

    #[tokio::test]
    async fn loop_commit_failure_rolls_back_balances_state_and_receipts() {
        let mut h = market_harness(false).await;
        let guild_a = h.guild_a;
        let guild_b = h.guild_b;
        h.request(3, MSG_MARKET_LIST, &list_body(500, 10), 1_000_000)
            .await;
        let listed: ListOnBlackMarketRsp = decode_market_msg(&h.take_frames(3), MSG_MARKET_LIST)
            .pop()
            .unwrap();
        assert_eq!(listed.result, 0);
        for session_id in 1..=6 {
            let _ = h.take_frames(session_id);
        }
        let blob_before = h.store().load().await.unwrap().unwrap();
        let receipts_before: i64 = h
            .state
            .roles
            .db()
            .read(|conn| {
                Ok(
                    conn.query_row("SELECT COUNT(*) FROM operation_receipt", [], |row| {
                        row.get(0)
                    })?,
                )
            })
            .await
            .unwrap();

        h.state
            .roles
            .db()
            .write(|conn| {
                conn.execute_batch(
                    "CREATE TRIGGER fail_market_state BEFORE UPDATE ON guild_market
                     BEGIN SELECT RAISE(FAIL, 'blocked market'); END;
                     CREATE TRIGGER fail_market_state_insert BEFORE INSERT ON guild_market
                     BEGIN SELECT RAISE(FAIL, 'blocked market'); END;",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        h.request(1, MSG_MARKET_BUY, &buy_body(500, 10, false), 1_500_000)
            .await;
        let frames = h.take_frames(1);
        let rsp: BuyBlackMarketItemRsp = decode_market_msg(&frames, MSG_MARKET_BUY).pop().unwrap();
        assert_eq!(rsp.result, ERROR_GUILD_MISSING);
        assert!(decode_market_msg::<GuildBaseInfoChangeNtf>(
            &frames,
            crate::msg_id::GUILD_BASE_CHANGE
        )
        .is_empty());
        assert!(
            decode_market_msg::<BlackMarketSellRecordNtf>(&frames, MSG_MARKET_SELL_RECORD_NTF)
                .is_empty()
        );
        for session_id in 2..=6 {
            assert!(h.take_frames(session_id).is_empty());
        }
        assert_eq!(h.balances(guild_a).await, (100, 10_000));
        assert_eq!(h.balances(guild_b).await, (90, 0));
        assert_eq!(h.store().load().await.unwrap().unwrap(), blob_before);
        assert_eq!(h.state.guild_market.market().stalls.len(), 1);
        assert_eq!(h.state.guild_market.market().stalls[0].remain_count, 10);
        assert!(h.state.guild_market.market().trades.is_empty());
        let receipts_after: i64 = h
            .state
            .roles
            .db()
            .read(|conn| {
                Ok(
                    conn.query_row("SELECT COUNT(*) FROM operation_receipt", [], |row| {
                        row.get(0)
                    })?,
                )
            })
            .await
            .unwrap();
        assert_eq!(receipts_after, receipts_before);
    }

    #[tokio::test]
    async fn loop_expires_due_before_request_and_refunds_materials() {
        let mut h = market_harness(false).await;
        let guild_b = h.guild_b;
        let raw = MarketState {
            next_id: 1,
            stalls: vec![stall("stall-1", guild_b, 500, 10, 10, 1, 0, 1_000)],
            ..Default::default()
        };
        h.store()
            .save(serde_json::to_vec(&raw).unwrap())
            .await
            .unwrap();
        h.request(1, MSG_MARKET_BOOTH, &[], 2_000).await;
        let a_frames = h.take_frames(1);
        let booth: GetBlackMarketBoothRsp = decode_market_msg(&a_frames, MSG_MARKET_BOOTH)
            .pop()
            .unwrap();
        assert_eq!(booth.result, ERROR_GUILD_MISSING);
        assert!(decode_market_msg::<GuildBaseInfoChangeNtf>(
            &a_frames,
            crate::msg_id::GUILD_BASE_CHANGE
        )
        .is_empty());
        for session_id in [3, 4] {
            let frames = h.take_frames(session_id);
            let pushes: Vec<GuildBaseInfoChangeNtf> =
                decode_market_msg(&frames, crate::msg_id::GUILD_BASE_CHANGE);
            assert_eq!(pushes.len(), 1);
            assert_eq!(pushes[0].resource.as_ref().unwrap().materials, 110);
        }
        assert!(h.take_frames(5).is_empty());
        assert_eq!(h.balances(guild_b).await, (110, 0));
        assert!(h.state.guild_market.market().stalls.is_empty());
        let stored: MarketState =
            serde_json::from_slice(&h.store().load().await.unwrap().unwrap()).unwrap();
        assert!(stored.stalls.is_empty());
        let receipts: i64 = h
            .state
            .roles
            .db()
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM operation_receipt
                     WHERE command_kind = 'guild-market/expire'",
                    [],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(receipts, 1);
    }
}

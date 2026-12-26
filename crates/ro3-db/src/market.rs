//! Durable player trade-house listings and stalls.
//!
//! Upstream: `Game/Market/TradeService*.cs`, `StallsService*.cs` and
//! `MarketStore`. Escrow, currency, listing/stall state and mail commit in one
//! SQLite writer transaction. The world layer supplies the live config rules.

use std::sync::Arc;

use prost::Message as _;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};

use crate::guild_challenge_auction::{load_bag_in, save_mail_in, save_mail_with_items_in};
use crate::roles::{ItemRow, ItemSnapshot};
use crate::{Db, DbError};

pub const MARKET_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS market_sequence(
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    value INTEGER NOT NULL CHECK(value >= 0)
);
INSERT OR IGNORE INTO market_sequence(singleton, value) VALUES(1, 0);
CREATE TABLE IF NOT EXISTS trade_listing(
    sku TEXT PRIMARY KEY,
    seller_id INTEGER NOT NULL,
    entry INTEGER NOT NULL,
    price INTEGER NOT NULL CHECK(price > 0),
    currency INTEGER NOT NULL CHECK(currency > 0),
    quantity INTEGER NOT NULL CHECK(quantity > 0),
    created_ms INTEGER NOT NULL,
    expires_ms INTEGER NOT NULL,
    public_until_ms INTEGER NOT NULL DEFAULT 0,
    special_type INTEGER NOT NULL DEFAULT 0,
    payload BLOB NOT NULL
);
CREATE INDEX IF NOT EXISTS trade_listing_market ON trade_listing(entry, price, created_ms);
CREATE INDEX IF NOT EXISTS trade_listing_seller ON trade_listing(seller_id, created_ms);
CREATE INDEX IF NOT EXISTS trade_listing_expiry ON trade_listing(expires_ms);
CREATE TABLE IF NOT EXISTS trade_history(
    id TEXT PRIMARY KEY,
    seller_id INTEGER NOT NULL,
    buyer_id INTEGER NOT NULL,
    entry INTEGER NOT NULL,
    created_ms INTEGER NOT NULL,
    payload BLOB NOT NULL
);
CREATE INDEX IF NOT EXISTS trade_history_buyer ON trade_history(buyer_id, created_ms);
CREATE INDEX IF NOT EXISTS trade_history_seller ON trade_history(seller_id, created_ms);
CREATE TABLE IF NOT EXISTS role_trade_info(
    role_id INTEGER PRIMARY KEY,
    payload BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS player_stall(
    owner_id INTEGER PRIMARY KEY,
    scene_entry INTEGER NOT NULL,
    ended INTEGER NOT NULL DEFAULT 0 CHECK(ended IN (0,1)),
    expires INTEGER NOT NULL,
    payload BLOB NOT NULL
);
CREATE INDEX IF NOT EXISTS player_stall_scene ON player_stall(scene_entry, ended);
CREATE TABLE IF NOT EXISTS player_stall_history(
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    owner_id INTEGER NOT NULL,
    payload BLOB NOT NULL
);
"#;

pub const PREORDER_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS trade_preorder(
    id TEXT PRIMARY KEY,
    sequence INTEGER NOT NULL UNIQUE,
    buyer_id INTEGER NOT NULL,
    sku TEXT NOT NULL,
    status INTEGER NOT NULL CHECK(status IN (0,1,2,3,4,5)),
    hidden INTEGER NOT NULL DEFAULT 0 CHECK(hidden IN (0,1)),
    payload BLOB NOT NULL
);
CREATE INDEX IF NOT EXISTS trade_preorder_buyer ON trade_preorder(buyer_id, status, sequence);
CREATE INDEX IF NOT EXISTS trade_preorder_due ON trade_preorder(sku, status, sequence);
"#;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MarketError {
    #[error("invalid market request")]
    Parameter,
    #[error("item missing")]
    ItemMissing,
    #[error("item locked")]
    ItemLocked,
    #[error("item bound")]
    ItemBound,
    #[error("item not tradeable")]
    NotTradeable,
    #[error("invalid quantity")]
    Quantity,
    #[error("invalid price")]
    Price,
    #[error("currency short")]
    CurrencyShort,
    #[error("listing slots full")]
    Space,
    #[error("own listing")]
    OwnListing,
    #[error("listing gone")]
    Gone,
    #[error("listing still public")]
    Publicity,
    #[error("stall closed")]
    StallClosed,
}

impl MarketError {
    pub fn code(self) -> i32 {
        match self {
            Self::Parameter => 82,
            Self::ItemMissing => 150,
            Self::ItemLocked => 3357,
            Self::ItemBound => 3404,
            Self::NotTradeable => 3401,
            Self::Quantity => 3402,
            Self::Price => 3403,
            Self::CurrencyShort => 192,
            Self::Space => 3405,
            Self::OwnListing => 3406,
            Self::Gone => 3407,
            Self::Publicity => 3408,
            Self::StallClosed => 3410,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct TradePreferences {
    pub last_refresh_ms: i64,
    pub last_client_refresh_ms: i64,
    pub credit: i32,
    pub stalls_num: i32,
    #[serde(default)]
    pub trade_times: std::collections::BTreeMap<i32, i32>,
    #[serde(default)]
    pub attention_items: std::collections::BTreeMap<i32, std::collections::BTreeMap<String, i64>>,
    #[serde(default)]
    pub attention_skus: std::collections::BTreeMap<String, i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct TradeListing {
    pub sku: String,
    pub seller_id: i64,
    pub entry: i32,
    pub price: i32,
    pub currency: i32,
    pub quantity: i32,
    pub created_ms: i64,
    pub expires_ms: i64,
    pub public_until_ms: i64,
    pub special_type: i32,
    pub item: ItemRow,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct TradeHistory {
    pub id: String,
    pub seller_id: i64,
    pub buyer_id: i64,
    pub entry: i32,
    pub quantity: i32,
    pub unit_price: i32,
    pub created_ms: i64,
    pub item: ItemRow,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct StallItem {
    pub id: i64,
    pub item: ItemRow,
    pub price: i32,
    pub currency: i32,
    pub bought: std::collections::BTreeMap<i64, i32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct StallRecord {
    pub item_entry: i32,
    pub quantity: i32,
    pub bought_at: i64,
    pub tax: i64,
    pub gain: i64,
    pub buyer_id: i64,
    pub buyer_name: String,
    pub currency: i32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct StallRow {
    pub owner_id: i64,
    pub owner_name: String,
    pub scene_entry: i64,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub face: f32,
    pub title: String,
    pub open_time: i64,
    pub expires: i64,
    pub max_grid: i32,
    pub next_item_id: i64,
    pub line_number: i32,
    pub career: i32,
    pub sex: i32,
    pub level: i32,
    pub area: i32,
    pub appearances: std::collections::BTreeMap<i32, i32>,
    pub week_start: i64,
    pub week_money: i64,
    pub tax_basis_points: i64,
    pub ended: bool,
    pub stock: Vec<StallItem>,
    pub records: Vec<StallRecord>,
    pub gains: std::collections::BTreeMap<i32, i64>,
}

#[derive(Debug, Clone)]
pub struct TradeListRequest {
    pub role_id: i64,
    pub item_guid: i64,
    pub price: i32,
    pub currency: i32,
    pub quantity: i32,
    pub min_price: i32,
    pub max_price: i32,
    pub quantity_limit: i32,
    pub slots: i32,
    pub fee: i64,
    pub now_ms: i64,
    pub expires_ms: i64,
    pub public_until_ms: i64,
    pub special_type: i32,
}

#[derive(Debug, Clone)]
pub struct TradeListResult {
    pub listing: TradeListing,
    pub preferences: TradePreferences,
    pub items: Vec<ItemRow>,
    pub currency: Vec<(i32, i64)>,
}

#[derive(Debug, Clone)]
pub struct TradeBuyRequest {
    pub buyer_id: i64,
    pub entry: i32,
    pub quantity: i32,
    pub quote: i32,
    pub total: i64,
    pub currency: i32,
    pub sku: Option<String>,
    pub premium: bool,
    pub fee_basis_points: i64,
    pub now_ms: i64,
}

#[derive(Debug, Clone)]
pub struct TradeBuyResult {
    pub history: Vec<TradeHistory>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct TradePreorder {
    pub id: String,
    pub sequence: i64,
    pub buyer_id: i64,
    pub sku: String,
    pub entry: i32,
    pub quantity: i32,
    pub price: i32,
    pub currency: i32,
    pub created_ms: i64,
    #[serde(default)]
    pub sale_begin_ms: i64,
    pub status: i32,
    pub hidden: bool,
    pub item: ItemRow,
}

#[derive(Debug, Clone)]
pub struct TradePreorderRequest {
    pub buyer_id: i64,
    pub entry: i32,
    pub sku: String,
    pub quantity: i32,
    pub price: i32,
    pub currency: i32,
    pub now_ms: i64,
    pub limit: i32,
    pub buy_limit: i32,
}

#[derive(Debug, Clone)]
pub struct TradeDelistRequest {
    pub role_id: i64,
    pub entry: i32,
    pub sku: String,
    pub quantity: i32,
}

#[derive(Debug, Clone)]
pub struct StallStartRequest {
    pub role_id: i64,
    pub owner_name: String,
    pub scene_entry: i64,
    pub line_number: i32,
    pub career: i32,
    pub sex: i32,
    pub level: i32,
    pub area: i32,
    pub appearances: std::collections::BTreeMap<i32, i32>,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub face: f32,
    pub title: String,
    pub items: Vec<(i64, i32, i32, i32)>,
    pub max_grid: i32,
    pub fee: i64,
    pub fee_currency: i32,
    pub now: i64,
    pub expires: i64,
}

#[derive(Debug, Clone)]
pub struct StallBuyRequest {
    pub buyer_id: i64,
    pub buyer_name: String,
    pub owner_id: i64,
    pub item_id: i64,
    pub quantity: i32,
    pub price: i32,
    pub now: i64,
    pub tax_basis_points: Option<i64>,
}

#[derive(Clone)]
pub struct MarketStore {
    db: Arc<Db>,
}

impl MarketStore {
    pub fn new(db: Arc<Db>) -> Self {
        Self { db }
    }

    pub fn db(&self) -> &Arc<Db> {
        &self.db
    }

    pub async fn preferences(&self, role_id: i64) -> Result<TradePreferences, DbError> {
        self.db
            .read(move |conn| load_preferences_in(conn, role_id))
            .await
    }

    pub async fn unlock_slot(&self, role_id: i64, place: i32) -> Result<TradePreferences, DbError> {
        self.db
            .write(move |conn| {
                if place <= 0 {
                    return Err(MarketError::Parameter.into());
                }
                let mut preferences = load_preferences_in(conn, role_id)?;
                if place != preferences.stalls_num.saturating_add(1) {
                    return Err(MarketError::Space.into());
                }
                preferences.stalls_num = place;
                save_preferences_in(conn, role_id, &preferences)?;
                Ok(preferences)
            })
            .await
    }

    pub async fn save_preferences_and_debit(
        &self,
        role_id: i64,
        preferences: TradePreferences,
        currency: i32,
        amount: i64,
    ) -> Result<Vec<(i32, i64)>, DbError> {
        self.db
            .write(move |conn| {
                if currency <= 0 || amount < 0 {
                    return Err(MarketError::Parameter.into());
                }
                if amount > 0 {
                    change_currency(conn, role_id, currency, -amount)?;
                }
                save_preferences_in(conn, role_id, &preferences)?;
                Ok(load_bag_in(conn, role_id)?.1)
            })
            .await
    }

    pub async fn save_preferences(
        &self,
        role_id: i64,
        preferences: TradePreferences,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                save_preferences_in(conn, role_id, &preferences)?;
                Ok(())
            })
            .await
    }

    pub async fn listings(&self, entry: Option<i32>) -> Result<Vec<TradeListing>, DbError> {
        self.db.read(move |conn| {
            let mut statement = conn.prepare(
                "SELECT payload FROM trade_listing WHERE (?1 IS NULL OR entry = ?1) ORDER BY created_ms, sku",
            )?;
            let rows = statement.query_map([entry], |row| row.get::<_, Vec<u8>>(0))?;
            rows.map(|row| decode(&row?)).collect()
        }).await
    }

    pub async fn seller_listings(&self, role_id: i64) -> Result<Vec<TradeListing>, DbError> {
        self.db.read(move |conn| {
            let mut statement = conn.prepare("SELECT payload FROM trade_listing WHERE seller_id = ?1 ORDER BY created_ms, sku")?;
            let rows = statement.query_map([role_id], |row| row.get::<_, Vec<u8>>(0))?;
            rows.map(|row| decode(&row?)).collect()
        }).await
    }

    pub async fn history(&self, role_id: i64, buyer: bool) -> Result<Vec<TradeHistory>, DbError> {
        self.db.read(move |conn| {
            let sql = if buyer {
                "SELECT payload FROM trade_history WHERE buyer_id = ?1 ORDER BY created_ms DESC, id DESC"
            } else {
                "SELECT payload FROM trade_history WHERE seller_id = ?1 ORDER BY created_ms DESC, id DESC"
            };
            let mut statement = conn.prepare(sql)?;
            let rows = statement.query_map([role_id], |row| row.get::<_, Vec<u8>>(0))?;
            rows.map(|row| decode(&row?)).collect()
        }).await
    }

    pub async fn history_for_entry(&self, entry: i32) -> Result<Vec<TradeHistory>, DbError> {
        self.db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT payload FROM trade_history WHERE entry = ?1 ORDER BY created_ms DESC, id DESC LIMIT 20",
                )?;
                let rows = statement.query_map([entry], |row| row.get::<_, Vec<u8>>(0))?;
                rows.map(|row| decode(&row?)).collect()
            })
            .await
    }

    pub async fn list(&self, request: TradeListRequest) -> Result<TradeListResult, DbError> {
        self.db
            .write(move |conn| {
                if request.role_id <= 0
                    || request.price <= 0
                    || request.currency <= 0
                    || request.quantity <= 0
                    || request.quantity_limit <= 0
                    || request.slots <= 0
                    || request.fee < 0
                    || request.now_ms < 0
                    || request.expires_ms <= request.now_ms
                    || request.public_until_ms < 0
                {
                    return Err(MarketError::Parameter.into());
                }
                let (mut items, mut currency) = load_bag_in(conn, request.role_id)?;
                let item = items
                    .iter_mut()
                    .find(|item| item.guid == request.item_guid)
                    .ok_or(MarketError::ItemMissing)?;
                transaction_item_error(item)?;
                if request.quantity > item.stack
                    || request.quantity > request.quantity_limit
                    || request.price < request.min_price
                    || request.price > request.max_price
                {
                    return Err(MarketError::Quantity.into());
                }
                let mut preferences = load_preferences_in(conn, request.role_id)?;
                let count: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM trade_listing WHERE seller_id = ?1",
                    [request.role_id],
                    |row| row.get(0),
                )?;
                if count >= i64::from(request.slots) {
                    return Err(MarketError::Space.into());
                }
                if request.fee > 0 {
                    change_currency(conn, request.role_id, 2, -request.fee)?;
                    currency = load_bag_in(conn, request.role_id)?.1;
                }
                let mut escrow = item.clone();
                escrow.stack = request.quantity;
                item.stack -= request.quantity;
                if item.stack == 0 {
                    items.retain(|item| item.guid != request.item_guid);
                }
                let listing = TradeListing {
                    sku: next_id(conn, "trade")?,
                    seller_id: request.role_id,
                    entry: escrow.entry,
                    price: request.price,
                    currency: request.currency,
                    quantity: request.quantity,
                    created_ms: request.now_ms,
                    expires_ms: request.expires_ms,
                    public_until_ms: request.public_until_ms,
                    special_type: request.special_type,
                    item: escrow,
                };
                insert_listing(conn, &listing)?;
                *preferences.trade_times.entry(listing.entry).or_default() += request.quantity;
                save_preferences_in(conn, request.role_id, &preferences)?;
                crate::roles::replace_bag(conn, request.role_id, &items, &currency)?;
                Ok(TradeListResult {
                    listing,
                    preferences,
                    items,
                    currency,
                })
            })
            .await
    }

    pub async fn buy(&self, request: TradeBuyRequest) -> Result<TradeBuyResult, DbError> {
        self.db.write(move |conn| {
            if request.buyer_id <= 0 || request.entry <= 0 || request.quantity <= 0
                || request.quote <= 0 || request.total != i64::from(request.quantity) * i64::from(request.quote)
                || request.currency <= 0 || request.fee_basis_points < 0 || request.now_ms < 0
            {
                return Err(MarketError::Parameter.into());
            }
            let candidates = if request.premium {
                let sku = request.sku.as_deref().ok_or(MarketError::Parameter)?;
                load_listing(conn, sku)?.into_iter().collect::<Vec<_>>()
            } else {
                let mut statement = conn.prepare(
                        "SELECT payload FROM trade_listing WHERE entry = ?1 AND price = ?2
                         AND special_type NOT IN (2,4) AND expires_ms > ?3 ORDER BY created_ms, sku",
                )?;
                let rows = statement.query_map(
                    rusqlite::params![request.entry, request.quote, request.now_ms],
                    |row| row.get::<_, Vec<u8>>(0),
                )?;
                rows.map(|row| decode(&row?)).collect::<Result<Vec<_>, _>>()?
            };
            let candidates = candidates.into_iter().filter(|listing| {
                listing.seller_id != request.buyer_id && listing.entry == request.entry
                    && listing.price == request.quote && listing.currency == request.currency
                    && listing.expires_ms > request.now_ms
                    && (request.premium || listing.special_type != 2 && listing.special_type != 4)
            }).collect::<Vec<_>>();
            if candidates.is_empty() {
                return Err(MarketError::Gone.into());
            }
            if candidates.iter().map(|listing| listing.quantity).sum::<i32>() < request.quantity {
                return Err(MarketError::Quantity.into());
            }
            if candidates.iter().all(|listing| listing.public_until_ms > request.now_ms) {
                return Err(MarketError::Publicity.into());
            }
            change_currency(conn, request.buyer_id, request.currency, -request.total)?;
            let mut remaining = request.quantity;
            let mut history = Vec::new();
            for listing in candidates {
                if remaining == 0 { break; }
                if listing.public_until_ms > request.now_ms {
                    continue;
                }
                let take = remaining.min(listing.quantity);
                let gross = i64::from(take) * i64::from(listing.price);
                let fee = gross.saturating_mul(request.fee_basis_points.clamp(0, 10_000)) / 10_000;
                let net = gross - fee;
                let mut item = listing.item.clone();
                item.guid = 0;
                item.grid = 0;
                item.stack = take;
                let sale = TradeHistory {
                    id: next_id(conn, "sale")?,
                    seller_id: listing.seller_id,
                    buyer_id: request.buyer_id,
                    entry: listing.entry,
                    quantity: take,
                    unit_price: listing.price,
                    created_ms: request.now_ms,
                    item: item.clone(),
                };
                save_mail_with_items_in(conn, request.buyer_id, format!("trade:{}:buyer", sale.id), 1064,
                    vec![i64::from(item.entry), gross, i64::from(request.currency)],
                    vec![(item.entry, i64::from(take))], vec![0], vec![Some(ItemSnapshot::from(&item))], Vec::new())?;
                save_mail_in(conn, listing.seller_id, format!("trade:{}:seller", sale.id), 1063,
                    vec![i64::from(item.entry), gross, net], Vec::new(), Vec::new())?;
                change_currency(conn, listing.seller_id, listing.currency, net)?;
                conn.execute(
                    "INSERT INTO trade_history(id, seller_id, buyer_id, entry, created_ms, payload)
                     VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
                    rusqlite::params![sale.id, sale.seller_id, sale.buyer_id, sale.entry, sale.created_ms, encode(&sale)?],
                )?;
                let left = listing.quantity - take;
                if left == 0 {
                    conn.execute("DELETE FROM trade_listing WHERE sku = ?1", [&listing.sku])?;
                } else {
                    let mut next = listing.clone();
                    next.quantity = left;
                    next.item.stack = left;
                    update_listing(conn, &next)?;
                }
                history.push(sale);
                remaining -= take;
            }
            Ok(TradeBuyResult { history })
        }).await
    }

    pub async fn reserve_preorder(
        &self,
        request: TradePreorderRequest,
    ) -> Result<TradePreorder, DbError> {
        self.db
            .write(move |conn| {
                if request.buyer_id <= 0
                    || request.entry <= 0
                    || request.sku.is_empty()
                    || request.quantity <= 0
                    || request.price <= 0
                    || request.currency <= 0
                    || request.limit <= 0
                    || request.buy_limit <= 0
                    || request.now_ms < 0
                {
                    return Err(MarketError::Parameter.into());
                }
                let listing = load_listing(conn, &request.sku)?
                    .filter(|listing| {
                        listing.entry == request.entry
                            && listing.price == request.price
                            && listing.currency == request.currency
                            && listing.public_until_ms > request.now_ms
                            && listing.expires_ms > request.now_ms
                            && listing.seller_id != request.buyer_id
                    })
                    .ok_or(MarketError::Publicity)?;
                if request.quantity > listing.quantity || request.quantity > request.buy_limit {
                    return Err(MarketError::Quantity.into());
                }
                let open: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM trade_preorder WHERE buyer_id = ?1 AND status = 0 AND hidden = 0",
                    [request.buyer_id],
                    |row| row.get(0),
                )?;
                if open >= i64::from(request.limit) {
                    return Err(MarketError::Space.into());
                }
                let total = i64::from(request.quantity) * i64::from(request.price);
                change_currency(conn, request.buyer_id, request.currency, -total)?;
                let sequence: i64 = conn.query_row(
                    "SELECT COALESCE(MAX(sequence), 0) + 1 FROM trade_preorder",
                    [],
                    |row| row.get(0),
                )?;
                let mut item = listing.item.clone();
                item.stack = request.quantity;
                let order = TradePreorder {
                    id: next_id(conn, "preorder")?,
                    sequence,
                    buyer_id: request.buyer_id,
                    sku: listing.sku,
                    entry: listing.entry,
                    quantity: request.quantity,
                    price: request.price,
                    currency: request.currency,
                    created_ms: request.now_ms,
                    sale_begin_ms: listing.public_until_ms,
                    status: 0,
                    hidden: false,
                    item,
                };
                conn.execute(
                    "INSERT INTO trade_preorder(id, sequence, buyer_id, sku, status, hidden, payload)
                     VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    rusqlite::params![order.id, order.sequence, order.buyer_id, order.sku,
                        order.status, order.hidden, encode(&order)?],
                )?;
                Ok(order)
            })
            .await
    }

    pub async fn preorders(&self, buyer_id: i64) -> Result<Vec<TradePreorder>, DbError> {
        self.db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT payload FROM trade_preorder WHERE buyer_id = ?1 AND hidden = 0
                     ORDER BY sequence DESC",
                )?;
                let rows = statement.query_map([buyer_id], |row| row.get::<_, Vec<u8>>(0))?;
                rows.map(|row| decode(&row?)).collect()
            })
            .await
    }

    pub async fn settle_preorders(&self, now_ms: i64) -> Result<Vec<TradePreorder>, DbError> {
        self.db
            .write(move |conn| {
                let mut listing_statement = conn.prepare(
                    "SELECT payload FROM trade_listing
                     WHERE (public_until_ms > 0 AND public_until_ms <= ?1) OR expires_ms <= ?1
                     ORDER BY public_until_ms, expires_ms, sku",
                )?;
                let listing_rows = listing_statement
                    .query_map([now_ms], |row| row.get::<_, Vec<u8>>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                drop(listing_statement);
                for bytes in listing_rows {
                    let mut listing: TradeListing = decode(&bytes)?;
                    if listing.public_until_ms > 0 && listing.public_until_ms <= now_ms {
                        listing.public_until_ms = 0;
                        update_listing(conn, &listing)?;
                    }
                }
                let mut statement = conn.prepare(
                    "SELECT payload FROM trade_preorder WHERE status = 0 ORDER BY sequence",
                )?;
                let rows = statement
                    .query_map([], |row| row.get::<_, Vec<u8>>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                drop(statement);
                let mut changed = Vec::new();
                for bytes in rows {
                    let mut order: TradePreorder = decode(&bytes)?;
                    let listing = load_listing(conn, &order.sku)?;
                    if listing.as_ref().is_some_and(|listing| {
                        listing.public_until_ms > now_ms && listing.expires_ms > now_ms
                    }) {
                        continue;
                    }
                    let refundable = listing.is_none()
                        || listing.as_ref().is_some_and(|listing| {
                            listing.expires_ms <= now_ms || listing.public_until_ms <= now_ms
                        });
                    let mut delivered = 0;
                    if refundable {
                        if let Some(mut listing) = listing.filter(|listing| {
                            listing.public_until_ms <= now_ms
                                && listing.expires_ms > now_ms
                                && listing.price == order.price
                                && listing.currency == order.currency
                        }) {
                        let quantity = order.quantity.min(listing.quantity);
                        if quantity > 0 {
                            let gross = i64::from(quantity) * i64::from(order.price);
                            let fee = gross.saturating_mul(TRADE_PREORDER_FEE_BASIS_POINTS) / 10_000;
                            let mut item = listing.item.clone();
                            item.stack = quantity;
                            let sale_id = next_id(conn, "sale")?;
                            save_mail_with_items_in(
                                conn,
                                order.buyer_id,
                                format!("preorder:{sale_id}:buyer"),
                                1064,
                                vec![i64::from(item.entry), gross, i64::from(order.currency)],
                                vec![(item.entry, i64::from(quantity))],
                                vec![0],
                                vec![Some(ItemSnapshot::from(&item))],
                                Vec::new(),
                            )?;
                            save_mail_in(
                                conn,
                                listing.seller_id,
                                format!("preorder:{sale_id}:seller"),
                                1063,
                                vec![i64::from(item.entry), gross, gross - fee],
                                Vec::new(),
                                Vec::new(),
                            )?;
                            change_currency(conn, listing.seller_id, listing.currency, gross - fee)?;
                            let history = TradeHistory {
                                id: sale_id.clone(),
                                seller_id: listing.seller_id,
                                buyer_id: order.buyer_id,
                                entry: listing.entry,
                                quantity,
                                unit_price: order.price,
                                created_ms: now_ms,
                                item,
                            };
                            conn.execute(
                                "INSERT INTO trade_history(id, seller_id, buyer_id, entry, created_ms, payload)
                                 VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
                                rusqlite::params![sale_id, listing.seller_id, order.buyer_id,
                                    listing.entry, now_ms, encode(&history)?],
                            )?;
                            listing.quantity -= quantity;
                            listing.item.stack = listing.quantity;
                            if listing.quantity == 0 {
                                conn.execute("DELETE FROM trade_listing WHERE sku = ?1", [&listing.sku])?;
                            } else {
                                update_listing(conn, &listing)?;
                            }
                            delivered = quantity;
                        }
                        }
                    }
                    let refund = order.quantity - delivered;
                    if refund > 0 {
                        save_mail_in(
                            conn,
                            order.buyer_id,
                            format!("preorder:{}:refund", order.id),
                            1065,
                            vec![i64::from(order.entry)],
                            vec![(order.currency, i64::from(refund) * i64::from(order.price))],
                            vec![0],
                        )?;
                    }
                    if delivered > 0 || refund > 0 {
                        order.status = if delivered > 0 { 2 } else { 5 };
                    }
                    conn.execute(
                        "UPDATE trade_preorder SET status = ?2, payload = ?3 WHERE id = ?1",
                        rusqlite::params![order.id, order.status, encode(&order)?],
                    )?;
                    changed.push(order);
                }
                Ok(changed)
            })
            .await
    }

    pub async fn acknowledge_preorders(
        &self,
        buyer_id: i64,
        ids: &[String],
        reward: bool,
    ) -> Result<Vec<TradePreorder>, DbError> {
        if ids.is_empty()
            || ids.iter().any(|id| id.is_empty())
            || ids.iter().collect::<std::collections::BTreeSet<_>>().len() != ids.len()
        {
            return Err(MarketError::Parameter.into());
        }
        let ids = ids.to_vec();
        self.db
            .write(move |conn| {
                let mut orders = Vec::with_capacity(ids.len());
                for id in ids {
                    let bytes: Vec<u8> = conn.query_row(
                        "SELECT payload FROM trade_preorder WHERE id = ?1 AND buyer_id = ?2 AND hidden = 0",
                        rusqlite::params![id, buyer_id],
                        |row| row.get(0),
                    )?;
                    let order: TradePreorder = decode(&bytes)?;
                    let valid = if reward {
                        matches!(order.status, 1 | 5)
                    } else {
                        order.status == 0
                    };
                    if !valid {
                        return Err(MarketError::Parameter.into());
                    }
                    orders.push(order);
                }
                for order in &mut orders {
                    if !reward {
                        save_mail_in(
                            conn,
                            order.buyer_id,
                            format!("preorder:{}:refund", order.id),
                            1065,
                            vec![i64::from(order.entry)],
                            vec![(order.currency, i64::from(order.quantity) * i64::from(order.price))],
                            vec![0],
                        )?;
                        order.status = 3;
                    }
                    order.hidden = true;
                    conn.execute(
                        "UPDATE trade_preorder SET status = ?2, hidden = 1, payload = ?3 WHERE id = ?1",
                        rusqlite::params![order.id, order.status, encode(order)?],
                    )?;
                }
                Ok(orders)
            })
            .await
    }

    pub async fn delist(
        &self,
        request: TradeDelistRequest,
    ) -> Result<Vec<(ItemRow, Vec<(i32, i64)>)>, DbError> {
        self.db
            .write(move |conn| {
                let listing = load_listing(conn, &request.sku)?
                    .filter(|listing| {
                        listing.seller_id == request.role_id && listing.entry == request.entry
                    })
                    .ok_or(MarketError::Gone)?;
                if request.quantity > 0 && request.quantity != listing.quantity {
                    return Err(MarketError::Quantity.into());
                }
                let mut item = listing.item.clone();
                item.guid = 0;
                item.grid = 0;
                item.stack = listing.quantity;
                save_mail_with_items_in(
                    conn,
                    request.role_id,
                    format!("trade:{}:delist", listing.sku),
                    1066,
                    vec![i64::from(item.entry)],
                    vec![(item.entry, i64::from(item.stack))],
                    vec![0],
                    vec![Some(ItemSnapshot::from(&item))],
                    Vec::new(),
                )?;
                let mut statement = conn.prepare(
                    "SELECT payload FROM trade_preorder WHERE sku = ?1 AND status = 0 AND hidden = 0 ORDER BY sequence",
                )?;
                let rows = statement
                    .query_map([&listing.sku], |row| row.get::<_, Vec<u8>>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                drop(statement);
                for bytes in rows {
                    let mut order: TradePreorder = decode(&bytes)?;
                    save_mail_in(
                        conn,
                        order.buyer_id,
                        format!("preorder:{}:refund", order.id),
                        1065,
                        vec![i64::from(order.entry)],
                        vec![(order.currency, i64::from(order.quantity) * i64::from(order.price))],
                        vec![0],
                    )?;
                    order.status = 1;
                    conn.execute(
                        "UPDATE trade_preorder SET status = ?2, payload = ?3 WHERE id = ?1",
                        rusqlite::params![order.id, order.status, encode(&order)?],
                    )?;
                }
                conn.execute("DELETE FROM trade_listing WHERE sku = ?1", [&listing.sku])?;
                Ok(vec![(item, Vec::new())])
            })
            .await
    }

    pub async fn reprice(
        &self,
        role_id: i64,
        sku: &str,
        price: i32,
        min_price: i32,
        max_price: i32,
    ) -> Result<TradeListing, DbError> {
        let sku = sku.to_owned();
        self.db
            .write(move |conn| {
                if price < min_price || price > max_price || price <= 0 {
                    return Err(MarketError::Price.into());
                }
                let mut listing = load_listing(conn, &sku)?
                    .filter(|listing| listing.seller_id == role_id)
                    .ok_or(MarketError::Gone)?;
                let reserved: bool = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM trade_preorder WHERE sku = ?1 AND status = 0 AND hidden = 0)",
                    [&sku],
                    |row| row.get(0),
                )?;
                if reserved {
                    return Err(MarketError::Publicity.into());
                }
                listing.price = price;
                update_listing(conn, &listing)?;
                Ok(listing)
            })
            .await
    }

    pub async fn expire(&self, now_ms: i64) -> Result<Vec<(i64, i32, i64)>, DbError> {
        self.db.write(move |conn| {
            let mut statement = conn.prepare("SELECT payload FROM trade_listing WHERE expires_ms <= ?1 ORDER BY expires_ms, sku")?;
            let rows = statement.query_map([now_ms], |row| row.get::<_, Vec<u8>>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            drop(statement);
            let mut expired = Vec::new();
            for bytes in rows {
                let listing: TradeListing = decode(&bytes)?;
                let mut item = listing.item.clone();
                item.guid = 0;
                item.grid = 0;
                item.stack = listing.quantity;
                save_mail_with_items_in(conn, listing.seller_id, format!("trade:{}:expired", listing.sku), 1066,
                    vec![i64::from(item.entry)], vec![(item.entry, i64::from(item.stack))], vec![0], vec![Some(ItemSnapshot::from(&item))], Vec::new())?;
                conn.execute("DELETE FROM trade_listing WHERE sku = ?1", [&listing.sku])?;
                expired.push((listing.seller_id, listing.entry, i64::from(listing.quantity)));
            }
            Ok(expired)
        }).await
    }

    pub async fn stall(&self, owner_id: i64) -> Result<Option<StallRow>, DbError> {
        self.db
            .read(move |conn| load_stall_in(conn, owner_id))
            .await
    }

    pub async fn stalls_in_scene(&self, scene_entry: i64) -> Result<Vec<StallRow>, DbError> {
        self.db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT payload FROM player_stall WHERE scene_entry = ?1 AND ended = 0",
                )?;
                let rows = statement.query_map([scene_entry], |row| row.get::<_, Vec<u8>>(0))?;
                rows.map(|row| decode(&row?)).collect()
            })
            .await
    }

    pub async fn active_stalls(&self) -> Result<Vec<StallRow>, DbError> {
        self.db
            .read(move |conn| {
                let mut statement =
                    conn.prepare("SELECT payload FROM player_stall WHERE ended = 0")?;
                let rows = statement.query_map([], |row| row.get::<_, Vec<u8>>(0))?;
                rows.map(|row| decode(&row?)).collect()
            })
            .await
    }

    pub async fn start_stall(
        &self,
        request: StallStartRequest,
    ) -> Result<(StallRow, Vec<ItemRow>, Vec<(i32, i64)>), DbError> {
        self.db
            .write(move |conn| {
                if request.role_id <= 0
                    || request.owner_name.is_empty()
                    || request.scene_entry <= 0
                    || request.title.trim().is_empty()
                    || request.title.chars().count() > 24
                    || request.title.chars().any(char::is_control)
                    || !request.x.is_finite()
                    || !request.y.is_finite()
                    || !request.z.is_finite()
                    || !request.face.is_finite()
                    || request.max_grid <= 0
                    || request.items.is_empty()
                    || request.items.len() > request.max_grid as usize
                    || request.fee < 0
                    || request.fee_currency <= 0
                    || request.now < 0
                    || request.expires <= request.now
                {
                    return Err(MarketError::Parameter.into());
                }
                if load_stall_in(conn, request.role_id)?.is_some_and(|stall| !stall.ended) {
                    return Err(MarketError::StallClosed.into());
                }
                let (mut items, mut currency) = load_bag_in(conn, request.role_id)?;
                let mut row = StallRow {
                    owner_id: request.role_id,
                    owner_name: request.owner_name,
                    scene_entry: request.scene_entry,
                    line_number: request.line_number.max(1),
                    career: request.career,
                    sex: request.sex,
                    level: request.level,
                    area: request.area,
                    appearances: request.appearances,
                    week_start: week_start(request.now),
                    week_money: 0,
                    tax_basis_points: 0,
                    x: request.x,
                    y: request.y,
                    z: request.z,
                    face: request.face,
                    title: request.title,
                    open_time: request.now,
                    expires: request.expires,
                    max_grid: request.max_grid,
                    next_item_id: 1,
                    ended: false,
                    stock: Vec::new(),
                    records: Vec::new(),
                    gains: std::collections::BTreeMap::new(),
                };
                for (guid, quantity, price, currency_id) in request.items {
                    let item = items
                        .iter_mut()
                        .find(|item| item.guid == guid)
                        .ok_or(MarketError::ItemMissing)?;
                    transaction_item_error(item)?;
                    if quantity <= 0 || quantity > item.stack || price <= 0 || currency_id <= 0 {
                        return Err(MarketError::Quantity.into());
                    }
                    let mut escrow = item.clone();
                    escrow.stack = quantity;
                    item.stack -= quantity;
                    if item.stack == 0 {
                        items.retain(|item| item.guid != guid);
                    }
                    row.stock.push(StallItem {
                        id: row.next_item_id,
                        item: escrow,
                        price,
                        currency: currency_id,
                        bought: std::collections::BTreeMap::new(),
                    });
                    row.next_item_id += 1;
                }
                if request.fee > 0 {
                    change_currency(conn, request.role_id, request.fee_currency, -request.fee)?;
                    currency = load_bag_in(conn, request.role_id)?.1;
                }
                save_stall_in(conn, &row)?;
                crate::roles::replace_bag(conn, request.role_id, &items, &currency)?;
                Ok((row, items, currency))
            })
            .await
    }

    pub async fn stall_put(
        &self,
        role_id: i64,
        guid: i64,
        quantity: i32,
        price: i32,
        currency: i32,
    ) -> Result<(StallRow, Vec<ItemRow>, Vec<(i32, i64)>), DbError> {
        self.db
            .write(move |conn| {
                let mut row = active_stall(conn, role_id)?;
                if row.stock.len() >= row.max_grid as usize
                    || quantity <= 0
                    || price <= 0
                    || currency <= 0
                {
                    return Err(MarketError::Quantity.into());
                }
                let (mut items, currency_balances) = load_bag_in(conn, role_id)?;
                let item = items
                    .iter_mut()
                    .find(|item| item.guid == guid)
                    .ok_or(MarketError::ItemMissing)?;
                transaction_item_error(item)?;
                if quantity > item.stack {
                    return Err(MarketError::Quantity.into());
                }
                let mut escrow = item.clone();
                escrow.stack = quantity;
                item.stack -= quantity;
                if item.stack == 0 {
                    items.retain(|item| item.guid != guid);
                }
                row.stock.push(StallItem {
                    id: row.next_item_id,
                    item: escrow,
                    price,
                    currency,
                    bought: std::collections::BTreeMap::new(),
                });
                row.next_item_id += 1;
                save_stall_in(conn, &row)?;
                crate::roles::replace_bag(conn, role_id, &items, &currency_balances)?;
                Ok((row, items, currency_balances))
            })
            .await
    }

    pub async fn stall_remove(&self, role_id: i64, item_id: i64) -> Result<StallRow, DbError> {
        self.db
            .write(move |conn| {
                let mut row = active_stall(conn, role_id)?;
                let index = row
                    .stock
                    .iter()
                    .position(|item| item.id == item_id)
                    .ok_or(MarketError::ItemMissing)?;
                let item = row.stock.remove(index).item;
                save_mail_with_items_in(
                    conn,
                    role_id,
                    format!("stall:{}:{item_id}:remove", row.owner_id),
                    1027,
                    Vec::new(),
                    vec![(item.entry, i64::from(item.stack))],
                    vec![0],
                    vec![Some(ItemSnapshot::from(&item))],
                    Vec::new(),
                )?;
                save_stall_in(conn, &row)?;
                Ok(row)
            })
            .await
    }

    pub async fn stall_update(
        &self,
        role_id: i64,
        item_id: i64,
        price: i32,
    ) -> Result<StallRow, DbError> {
        self.db
            .write(move |conn| {
                let mut row = active_stall(conn, role_id)?;
                if price <= 0 {
                    return Err(MarketError::Price.into());
                }
                let item = row
                    .stock
                    .iter_mut()
                    .find(|item| item.id == item_id)
                    .ok_or(MarketError::ItemMissing)?;
                item.price = price;
                save_stall_in(conn, &row)?;
                Ok(row)
            })
            .await
    }

    pub async fn stall_top(&self, role_id: i64, item_id: i64) -> Result<StallRow, DbError> {
        self.db
            .write(move |conn| {
                let mut row = active_stall(conn, role_id)?;
                let index = row
                    .stock
                    .iter()
                    .position(|item| item.id == item_id)
                    .ok_or(MarketError::ItemMissing)?;
                let item = row.stock.remove(index);
                row.stock.insert(0, item);
                save_stall_in(conn, &row)?;
                Ok(row)
            })
            .await
    }

    pub async fn stall_rename(&self, role_id: i64, title: String) -> Result<StallRow, DbError> {
        self.db
            .write(move |conn| {
                if title.trim().is_empty()
                    || title.chars().count() > 24
                    || title.chars().any(char::is_control)
                {
                    return Err(MarketError::Parameter.into());
                }
                let mut row = active_stall(conn, role_id)?;
                row.title = title;
                save_stall_in(conn, &row)?;
                Ok(row)
            })
            .await
    }

    pub async fn stall_end(&self, role_id: i64) -> Result<StallRow, DbError> {
        self.db
            .write(move |conn| {
                let mut row = active_stall(conn, role_id)?;
                close_stall(conn, &mut row)?;
                Ok(row)
            })
            .await
    }

    pub async fn stall_buy(
        &self,
        request: StallBuyRequest,
    ) -> Result<(StallRow, Vec<ItemRow>, Vec<(i32, i64)>), DbError> {
        self.db
            .write(move |conn| {
                if request.buyer_id <= 0
                    || request.buyer_id == request.owner_id
                    || request.item_id <= 0
                    || request.quantity <= 0
                    || request.price <= 0
                    || request.tax_basis_points.is_some_and(|rate| rate < 0)
                {
                    return Err(MarketError::Parameter.into());
                }
                let mut row = load_stall_in(conn, request.owner_id)?
                    .filter(|stall| !stall.ended)
                    .ok_or(MarketError::StallClosed)?;
                let item = row
                    .stock
                    .iter_mut()
                    .find(|item| item.id == request.item_id)
                    .ok_or(MarketError::ItemMissing)?;
                if item.price != request.price {
                    return Err(MarketError::Price.into());
                }
                if request.quantity > item.item.stack {
                    return Err(MarketError::Quantity.into());
                }
                let gross = i64::from(request.price) * i64::from(request.quantity);
                if row.week_start != week_start(request.now) {
                    row.week_start = week_start(request.now);
                    row.week_money = 0;
                }
                let rate = request.tax_basis_points.unwrap_or(row.tax_basis_points);
                let tax = gross.saturating_mul(rate.clamp(0, 10_000)) / 10_000;
                let net = gross - tax;
                change_currency(conn, request.buyer_id, item.currency, -gross)?;
                let mut bought = item.item.clone();
                bought.stack = request.quantity;
                let sale_id = next_id(conn, "stall-sale")?;
                save_mail_with_items_in(
                    conn,
                    request.buyer_id,
                    format!("stall:{sale_id}:buy"),
                    1028,
                    Vec::new(),
                    vec![(bought.entry, i64::from(request.quantity))],
                    vec![0],
                    vec![Some(ItemSnapshot::from(&bought))],
                    Vec::new(),
                )?;
                if net > 0 {
                    let record = ro3_proto::romsg::StallsRecord {
                        item_entry_id: i64::from(bought.entry),
                        item_num: i64::from(request.quantity),
                        buytime: request.now,
                        tradetax: tax,
                        gainmoney: net,
                        buyerid: request.buyer_id,
                        buyername: request.buyer_name.clone(),
                        coin_entry_id: i64::from(item.currency),
                        ..Default::default()
                    };
                    save_mail_with_items_in(
                        conn,
                        row.owner_id,
                        format!("stall:{sale_id}:sell"),
                        1029,
                        Vec::new(),
                        vec![(item.currency, net)],
                        vec![0],
                        Vec::new(),
                        record.encode_to_vec(),
                    )?;
                }
                let sale_currency = item.currency;
                *item.bought.entry(request.buyer_id).or_default() += request.quantity;
                item.item.stack -= request.quantity;
                if item.item.stack == 0 {
                    row.stock.retain(|item| item.id != request.item_id);
                }
                *row.gains.entry(sale_currency).or_default() += net;
                row.week_money = row.week_money.saturating_add(gross);
                row.records.insert(
                    0,
                    StallRecord {
                        item_entry: bought.entry,
                        quantity: request.quantity,
                        bought_at: request.now,
                        tax,
                        gain: net,
                        buyer_id: request.buyer_id,
                        buyer_name: request.buyer_name,
                        currency: sale_currency,
                    },
                );
                row.records.truncate(100);
                save_stall_in(conn, &row)?;
                let (items, currency) = load_bag_in(conn, request.buyer_id)?;
                Ok((row, items, currency))
            })
            .await
    }

    pub async fn expire_stalls(&self, now: i64) -> Result<Vec<i64>, DbError> {
        self.db
            .write(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT owner_id FROM player_stall WHERE ended = 0 AND expires <= ?1",
                )?;
                let owners = statement
                    .query_map([now], |row| row.get::<_, i64>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                drop(statement);
                for owner in &owners {
                    if let Some(mut row) = load_stall_in(conn, *owner)? {
                        close_stall(conn, &mut row)?;
                    }
                }
                Ok(owners)
            })
            .await
    }
}

fn transaction_item_error(item: &ItemRow) -> Result<(), MarketError> {
    if item.grid != 0 {
        return Err(MarketError::NotTradeable);
    }
    if item.is_locked {
        return Err(MarketError::ItemLocked);
    }
    if item.bind_type == 1 || item.bind_type == 2 && item.bind_expire > 0 {
        return Err(MarketError::ItemBound);
    }
    if item.attrs.get(&10001).copied().unwrap_or(0) > 0 {
        return Err(MarketError::NotTradeable);
    }
    Ok(())
}

fn week_start(now: i64) -> i64 {
    let day = now.div_euclid(86_400);
    let weekday = (day + 3).rem_euclid(7);
    (day - weekday) * 86_400
}

fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>, DbError> {
    serde_json::to_vec(value).map_err(|error| DbError::Commit(error.to_string()))
}

fn decode<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, DbError> {
    serde_json::from_slice(bytes).map_err(|error| DbError::Commit(error.to_string()))
}

fn load_preferences_in(
    conn: &rusqlite::Connection,
    role_id: i64,
) -> Result<TradePreferences, DbError> {
    let bytes: Option<Vec<u8>> = conn
        .query_row(
            "SELECT payload FROM role_trade_info WHERE role_id = ?1",
            [role_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(bytes
        .map(|bytes| decode(&bytes))
        .transpose()?
        .unwrap_or_default())
}

fn save_preferences_in(
    conn: &rusqlite::Connection,
    role_id: i64,
    preferences: &TradePreferences,
) -> Result<(), DbError> {
    conn.execute(
        "INSERT INTO role_trade_info(role_id, payload) VALUES(?1, ?2)
         ON CONFLICT(role_id) DO UPDATE SET payload = excluded.payload",
        rusqlite::params![role_id, encode(preferences)?],
    )?;
    Ok(())
}

fn next_id(conn: &rusqlite::Connection, prefix: &str) -> Result<String, DbError> {
    conn.execute(
        "UPDATE market_sequence SET value = value + 1 WHERE singleton = 1",
        [],
    )?;
    let value: i64 = conn.query_row(
        "SELECT value FROM market_sequence WHERE singleton = 1",
        [],
        |row| row.get(0),
    )?;
    Ok(format!("{prefix}:{value}"))
}

fn change_currency(
    conn: &rusqlite::Connection,
    role_id: i64,
    entry: i32,
    delta: i64,
) -> Result<(), MarketError> {
    if delta >= 0 {
        conn.execute(
            "INSERT INTO currency(role_id, entry, amount) VALUES(?1, ?2, ?3)
             ON CONFLICT(role_id, entry) DO UPDATE SET amount = amount + excluded.amount",
            rusqlite::params![role_id, entry, delta],
        )
        .map_err(|_| MarketError::CurrencyShort)?;
        return Ok(());
    }
    let changed = conn.execute(
        "UPDATE currency SET amount = amount + ?3 WHERE role_id = ?1 AND entry = ?2 AND amount + ?3 >= 0",
        rusqlite::params![role_id, entry, delta],
    ).map_err(|_| MarketError::CurrencyShort)?;
    if changed != 1 {
        return Err(MarketError::CurrencyShort);
    }
    Ok(())
}

const TRADE_PREORDER_FEE_BASIS_POINTS: i64 = 900;

fn insert_listing(conn: &rusqlite::Connection, listing: &TradeListing) -> Result<(), DbError> {
    conn.execute(
        "INSERT INTO trade_listing(sku, seller_id, entry, price, currency, quantity, created_ms,
         expires_ms, public_until_ms, special_type, payload) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        rusqlite::params![listing.sku, listing.seller_id, listing.entry, listing.price, listing.currency,
            listing.quantity, listing.created_ms, listing.expires_ms, listing.public_until_ms,
            listing.special_type, encode(listing)?],
    )?;
    Ok(())
}

fn load_listing(conn: &rusqlite::Connection, sku: &str) -> Result<Option<TradeListing>, DbError> {
    let bytes: Option<Vec<u8>> = conn
        .query_row(
            "SELECT payload FROM trade_listing WHERE sku = ?1",
            [sku],
            |row| row.get(0),
        )
        .optional()?;
    bytes.map(|bytes| decode(&bytes)).transpose()
}

fn update_listing(conn: &rusqlite::Connection, listing: &TradeListing) -> Result<(), DbError> {
    conn.execute(
        "UPDATE trade_listing SET price = ?2, quantity = ?3, payload = ?4 WHERE sku = ?1",
        rusqlite::params![
            listing.sku,
            listing.price,
            listing.quantity,
            encode(listing)?
        ],
    )?;
    Ok(())
}

fn load_stall_in(conn: &rusqlite::Connection, owner_id: i64) -> Result<Option<StallRow>, DbError> {
    let bytes: Option<Vec<u8>> = conn
        .query_row(
            "SELECT payload FROM player_stall WHERE owner_id = ?1",
            [owner_id],
            |row| row.get(0),
        )
        .optional()?;
    bytes.map(|bytes| decode(&bytes)).transpose()
}

fn save_stall_in(conn: &rusqlite::Connection, row: &StallRow) -> Result<(), DbError> {
    conn.execute(
        "INSERT INTO player_stall(owner_id, scene_entry, ended, expires, payload) VALUES(?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(owner_id) DO UPDATE SET scene_entry = excluded.scene_entry, ended = excluded.ended,
         expires = excluded.expires, payload = excluded.payload",
        rusqlite::params![row.owner_id, row.scene_entry, row.ended, row.expires, encode(row)?],
    )?;
    Ok(())
}

fn active_stall(conn: &rusqlite::Connection, owner_id: i64) -> Result<StallRow, MarketError> {
    load_stall_in(conn, owner_id)
        .map_err(|_| MarketError::StallClosed)?
        .filter(|row| !row.ended)
        .ok_or(MarketError::StallClosed)
}

fn close_stall(conn: &rusqlite::Connection, row: &mut StallRow) -> Result<(), DbError> {
    row.ended = true;
    let stock = std::mem::take(&mut row.stock);
    if !stock.is_empty() {
        save_mail_with_items_in(
            conn,
            row.owner_id,
            format!("stall:{}:close", row.owner_id),
            1030,
            Vec::new(),
            stock
                .iter()
                .map(|item| (item.item.entry, i64::from(item.item.stack)))
                .collect(),
            vec![0; stock.len()],
            stock
                .iter()
                .map(|item| Some(ItemSnapshot::from(&item.item)))
                .collect(),
            Vec::new(),
        )?;
    }
    save_stall_in(conn, row)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::roles::{ItemEnchantment, NewRole, RoleStore, Spawn};
    use crate::{DbConfig, SCHEMA_VERSION};
    use std::collections::BTreeMap;

    struct Fixture {
        _root: std::path::PathBuf,
        db: Arc<Db>,
        roles: RoleStore,
        store: MarketStore,
        seller: crate::RoleRow,
        buyer: crate::RoleRow,
    }

    impl Fixture {
        async fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "ro3-market-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let db = Arc::new(Db::open(DbConfig::new(root.join("db.sqlite"))).unwrap());
            let roles = RoleStore::new(db.clone(), 6);
            let seller = roles
                .create(NewRole {
                    account: "seller",
                    area: 1,
                    name: "Seller",
                    sex: 1,
                    career: 1000,
                    hair: 1,
                    spawn: Spawn::default(),
                })
                .await
                .unwrap();
            let buyer = roles
                .create(NewRole {
                    account: "buyer",
                    area: 1,
                    name: "Buyer",
                    sex: 2,
                    career: 1000,
                    hair: 1,
                    spawn: Spawn::default(),
                })
                .await
                .unwrap();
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
                attrs: BTreeMap::from([(80, 7)]),
                enchantments: [(
                    9,
                    ItemEnchantment {
                        attr: std::collections::HashMap::new(),
                        get_time: 1,
                    },
                )]
                .into_iter()
                .collect(),
            };
            roles
                .save_bag(seller.id, vec![item], vec![(1, 100), (2, 100)])
                .await
                .unwrap();
            roles
                .save_bag(buyer.id, Vec::new(), vec![(1, 1000), (2, 1000)])
                .await
                .unwrap();
            let store = MarketStore::new(db.clone());
            Self {
                _root: root,
                db,
                roles,
                store,
                seller,
                buyer,
            }
        }

        fn list(&self, quantity: i32) -> TradeListRequest {
            TradeListRequest {
                role_id: self.seller.id,
                item_guid: 1,
                price: 100,
                currency: 1,
                quantity,
                min_price: 10,
                max_price: 1000,
                quantity_limit: 5,
                slots: 6,
                fee: 8,
                now_ms: 1_000,
                expires_ms: 100_000,
                public_until_ms: 0,
                special_type: 0,
            }
        }
    }

    #[tokio::test]
    async fn listing_escrows_items_and_purchase_pays_tax_and_mails_exact_items() {
        let fixture = Fixture::new().await;
        let listed = fixture.store.list(fixture.list(2)).await.unwrap();
        assert_eq!(listed.items[0].stack, 3);
        assert_eq!(listed.listing.item.stack, 2);
        assert_eq!(listed.listing.item.attrs[&80], 7);
        assert_eq!(listed.listing.item.enchantments.len(), 1);
        assert_eq!(
            fixture
                .roles
                .load_currency(fixture.seller.id)
                .await
                .unwrap(),
            vec![(1, 100), (2, 92)]
        );

        let bought = fixture
            .store
            .buy(TradeBuyRequest {
                buyer_id: fixture.buyer.id,
                entry: 501,
                quantity: 2,
                quote: 100,
                total: 200,
                currency: 1,
                sku: Some(listed.listing.sku.clone()),
                premium: true,
                fee_basis_points: 900,
                now_ms: 2_000,
            })
            .await
            .unwrap();
        assert_eq!(bought.history.len(), 1);
        assert_eq!(bought.history[0].item.enchantments.len(), 1);
        assert!(fixture
            .store
            .seller_listings(fixture.seller.id)
            .await
            .unwrap()
            .is_empty());
        assert_eq!(
            fixture.roles.load_currency(fixture.buyer.id).await.unwrap(),
            vec![(1, 800), (2, 1000)]
        );
        assert_eq!(
            fixture
                .roles
                .load_currency(fixture.seller.id)
                .await
                .unwrap(),
            vec![(1, 282), (2, 92)]
        );
        let mail = fixture
            .db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT payload FROM mailbox WHERE role_id = ?1",
                    [fixture.buyer.id],
                    |row| row.get::<_, Vec<u8>>(0),
                )?)
            })
            .await
            .unwrap();
        let mailbox: crate::mailbox::Mailbox = crate::mailbox::decode(Some(mail)).unwrap();
        assert_eq!(mailbox.letters[0].template_id, 1064);
        assert_eq!(mailbox.letters[0].attachments[0].count, 2);
        assert_eq!(
            fixture
                .store
                .history(fixture.buyer.id, true)
                .await
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            fixture
                .store
                .history(fixture.seller.id, false)
                .await
                .unwrap()
                .len(),
            1
        );
        let _ = std::fs::remove_dir_all(fixture._root);
    }

    #[tokio::test]
    async fn concurrent_purchases_cannot_oversell_an_item() {
        let fixture = Fixture::new().await;
        let listed = fixture.store.list(fixture.list(1)).await.unwrap();
        let buyer = fixture.buyer.id;
        let second = fixture
            .roles
            .create(NewRole {
                account: "buyer2",
                area: 1,
                name: "BuyerTwo",
                sex: 1,
                career: 1000,
                hair: 1,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();
        fixture
            .roles
            .save_bag(second.id, Vec::new(), vec![(1, 1000)])
            .await
            .unwrap();
        let request = |buyer_id| TradeBuyRequest {
            buyer_id,
            entry: 501,
            quantity: 1,
            quote: 100,
            total: 100,
            currency: 1,
            sku: Some(listed.listing.sku.clone()),
            premium: true,
            fee_basis_points: 900,
            now_ms: 2_000,
        };
        let left_store = fixture.store.clone();
        let right_store = fixture.store.clone();
        let (left, right) = tokio::join!(
            left_store.buy(request(buyer)),
            right_store.buy(request(second.id))
        );
        assert_eq!(usize::from(left.is_ok()) + usize::from(right.is_ok()), 1);
        assert_eq!(
            fixture.store.history(buyer, true).await.unwrap().len()
                + fixture.store.history(second.id, true).await.unwrap().len(),
            1
        );
        let _ = std::fs::remove_dir_all(fixture._root);
    }

    #[tokio::test]
    async fn delist_and_expiry_return_complete_escrow_once() {
        let fixture = Fixture::new().await;
        let first = fixture.store.list(fixture.list(2)).await.unwrap().listing;
        fixture
            .store
            .delist(TradeDelistRequest {
                role_id: fixture.seller.id,
                entry: 501,
                sku: first.sku.clone(),
                quantity: 2,
            })
            .await
            .unwrap();
        let _second = fixture.store.list(fixture.list(1)).await.unwrap().listing;
        fixture.store.expire(100_000).await.unwrap();
        fixture.store.expire(200_000).await.unwrap();
        let mail = fixture
            .db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT payload FROM mailbox WHERE role_id = ?1",
                    [fixture.seller.id],
                    |row| row.get::<_, Vec<u8>>(0),
                )?)
            })
            .await
            .unwrap();
        let mailbox: crate::mailbox::Mailbox = crate::mailbox::decode(Some(mail)).unwrap();
        assert_eq!(mailbox.letters.len(), 2);
        assert_eq!(
            mailbox
                .letters
                .iter()
                .map(|letter| letter.attachments[0].count)
                .sum::<i64>(),
            3
        );
        assert_eq!(mailbox.source_keys.len(), 2);
        let _ = std::fs::remove_dir_all(fixture._root);
    }

    #[tokio::test]
    async fn failed_listing_or_purchase_keeps_all_assets() {
        let fixture = Fixture::new().await;
        let mut invalid = fixture.list(2);
        invalid.price = 1;
        assert!(fixture.store.list(invalid).await.is_err());
        assert_eq!(
            fixture.roles.load_items(fixture.seller.id).await.unwrap()[0].stack,
            5
        );
        assert_eq!(
            fixture
                .roles
                .load_currency(fixture.seller.id)
                .await
                .unwrap(),
            vec![(1, 100), (2, 100)]
        );
        let listed = fixture.store.list(fixture.list(2)).await.unwrap().listing;
        let failed = fixture
            .store
            .buy(TradeBuyRequest {
                buyer_id: fixture.buyer.id,
                entry: 501,
                quantity: 2,
                quote: 100,
                total: 201,
                currency: 1,
                sku: Some(listed.sku),
                premium: true,
                fee_basis_points: 900,
                now_ms: 2_000,
            })
            .await;
        assert!(failed.is_err());
        assert_eq!(fixture.store.listings(Some(501)).await.unwrap().len(), 1);
        assert_eq!(
            fixture.roles.load_currency(fixture.buyer.id).await.unwrap(),
            vec![(1, 1000), (2, 1000)]
        );
        let _ = std::fs::remove_dir_all(fixture._root);
    }

    impl Fixture {
        fn preorder(&self, listing: &TradeListing, quantity: i32) -> TradePreorderRequest {
            TradePreorderRequest {
                buyer_id: self.buyer.id,
                entry: listing.entry,
                sku: listing.sku.clone(),
                quantity,
                price: listing.price,
                currency: listing.currency,
                now_ms: 2_000,
                limit: 30,
                buy_limit: 10,
            }
        }

        async fn buyer(&self, name: &str) -> crate::RoleRow {
            let role = self
                .roles
                .create(NewRole {
                    account: name,
                    area: 1,
                    name,
                    sex: 1,
                    career: 1000,
                    hair: 1,
                    spawn: Spawn::default(),
                })
                .await
                .unwrap();
            self.roles
                .save_bag(role.id, Vec::new(), vec![(1, 1000)])
                .await
                .unwrap();
            role
        }

        async fn mail(&self, role_id: i64) -> crate::mailbox::Mailbox {
            let bytes = self
                .db
                .read(move |conn| {
                    Ok(conn.query_row(
                        "SELECT payload FROM mailbox WHERE role_id = ?1",
                        [role_id],
                        |row| row.get::<_, Option<Vec<u8>>>(0),
                    )?)
                })
                .await
                .unwrap();
            crate::mailbox::decode(bytes).unwrap()
        }

        async fn letters(&self, role_id: i64) -> Vec<crate::mailbox::Letter> {
            self.db
                .read(move |conn| {
                    let mut statement =
                        conn.prepare("SELECT payload FROM mailbox WHERE role_id = ?1")?;
                    let rows = statement
                        .query_map([role_id], |row| row.get::<_, Option<Vec<u8>>>(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    Ok(rows
                        .into_iter()
                        .flatten()
                        .map(|bytes| crate::mailbox::decode(Some(bytes)))
                        .collect::<Result<Vec<_>, _>>()?
                        .into_iter()
                        .flat_map(|mailbox| mailbox.letters)
                        .collect::<Vec<_>>())
                })
                .await
                .unwrap()
        }
    }

    #[tokio::test]
    async fn preorders_settle_fifo_once_and_refund_unselected_orders() {
        let fixture = Fixture::new().await;
        let mut listed = fixture.list(4);
        listed.public_until_ms = 10_000;
        let listing = fixture.store.list(listed).await.unwrap().listing;
        let first = fixture
            .store
            .reserve_preorder(fixture.preorder(&listing, 3))
            .await
            .unwrap();
        let second_buyer = fixture.buyer("preorder-second").await;
        let mut second_request = fixture.preorder(&listing, 1);
        second_request.buyer_id = second_buyer.id;
        let _second = fixture
            .store
            .reserve_preorder(second_request)
            .await
            .unwrap();
        let third_buyer = fixture.buyer("preorder-third").await;
        let mut third_request = fixture.preorder(&listing, 2);
        third_request.buyer_id = third_buyer.id;
        let third = fixture.store.reserve_preorder(third_request).await.unwrap();
        assert_eq!(first.sale_begin_ms, 10_000);
        assert_eq!(
            fixture.roles.load_currency(fixture.buyer.id).await.unwrap(),
            vec![(1, 700), (2, 1000)]
        );
        let settled = fixture.store.settle_preorders(9_999).await.unwrap();
        assert!(settled.is_empty());
        let settled = fixture.store.settle_preorders(10_000).await.unwrap();
        assert_eq!(settled.len(), 3);
        assert_eq!(settled[0].status, 2);
        assert_eq!(settled[1].status, 2);
        assert_eq!(settled[2].status, 5);
        assert!(fixture.store.listings(Some(501)).await.unwrap().is_empty());
        assert!(fixture
            .store
            .settle_preorders(20_000)
            .await
            .unwrap()
            .is_empty());
        assert_eq!(
            fixture.roles.load_currency(fixture.buyer.id).await.unwrap(),
            vec![(1, 700), (2, 1000)]
        );
        assert_eq!(
            fixture
                .roles
                .load_currency(fixture.seller.id)
                .await
                .unwrap(),
            vec![(1, 464), (2, 92)]
        );
        assert_eq!(
            fixture.store.history(fixture.buyer.id, true).await.unwrap()[0].quantity,
            3
        );
        let mail = fixture.mail(fixture.buyer.id).await;
        assert_eq!(mail.letters.len(), 1);
        assert_eq!(mail.letters[0].item_snapshots[0].as_ref().unwrap().stack, 3);
        let loser = fixture.mail(third_buyer.id).await;
        assert_eq!(loser.letters[0].template_id, 1065);
        assert_eq!(
            loser.letters[0].attachments,
            vec![crate::mailbox::MailAttachment {
                entry: 1,
                count: 200
            }]
        );
        let acknowledged = fixture
            .store
            .acknowledge_preorders(third_buyer.id, &[third.id], true)
            .await
            .unwrap();
        assert_eq!(acknowledged[0].status, 5);
        assert!(fixture
            .store
            .preorders(third_buyer.id)
            .await
            .unwrap()
            .is_empty());
        assert_eq!(fixture.mail(third_buyer.id).await.letters.len(), 1);
        let _ = std::fs::remove_dir_all(fixture._root);
    }

    #[tokio::test]
    async fn partial_preorder_delivery_refunds_only_the_remainder() {
        let fixture = Fixture::new().await;
        let mut listed = fixture.list(2);
        listed.public_until_ms = 10_000;
        let mut listing = fixture.store.list(listed).await.unwrap().listing;
        let order = fixture
            .store
            .reserve_preorder(fixture.preorder(&listing, 2))
            .await
            .unwrap();
        listing.quantity = 1;
        listing.item.stack = 1;
        fixture
            .db
            .write(move |conn| {
                update_listing(conn, &listing)?;
                Ok(())
            })
            .await
            .unwrap();
        fixture.store.settle_preorders(10_000).await.unwrap();
        let mail = fixture.letters(fixture.buyer.id).await;
        assert_eq!(mail.len(), 2);
        let delivered = mail
            .iter()
            .find(|letter| letter.template_id == 1064)
            .unwrap();
        assert_eq!(delivered.item_snapshots[0].as_ref().unwrap().stack, 1);
        let refund = mail
            .iter()
            .find(|letter| letter.template_id == 1065)
            .unwrap();
        assert_eq!(
            refund.attachments,
            vec![crate::mailbox::MailAttachment {
                entry: 1,
                count: 100
            }]
        );
        assert_eq!(
            fixture.store.preorders(fixture.buyer.id).await.unwrap()[0].status,
            2
        );
        assert_eq!(order.quantity, 2);
        let _ = std::fs::remove_dir_all(fixture._root);
    }

    #[tokio::test]
    async fn preorder_batch_confirmation_is_atomic_and_delist_marks_offline() {
        let fixture = Fixture::new().await;
        let mut listed = fixture.list(3);
        listed.public_until_ms = 10_000;
        let listing = fixture.store.list(listed).await.unwrap().listing;
        let first = fixture
            .store
            .reserve_preorder(fixture.preorder(&listing, 1))
            .await
            .unwrap();
        let second = fixture
            .store
            .reserve_preorder(fixture.preorder(&listing, 1))
            .await
            .unwrap();
        fixture.store.settle_preorders(10_000).await.unwrap();
        let mut delisted = fixture.list(1);
        delisted.public_until_ms = 20_000;
        let listing = fixture.store.list(delisted).await.unwrap().listing;
        let offline = fixture
            .store
            .reserve_preorder(fixture.preorder(&listing, 1))
            .await
            .unwrap();
        assert!(fixture
            .store
            .acknowledge_preorders(
                fixture.buyer.id,
                &[first.id.clone(), second.id.clone()],
                false,
            )
            .await
            .is_err());
        assert_eq!(
            fixture
                .store
                .preorders(fixture.buyer.id)
                .await
                .unwrap()
                .len(),
            3
        );
        assert!(fixture
            .store
            .acknowledge_preorders(
                fixture.buyer.id,
                &[first.id.clone(), second.id.clone(), first.id],
                false,
            )
            .await
            .is_err());
        fixture
            .store
            .delist(TradeDelistRequest {
                role_id: fixture.seller.id,
                entry: listing.entry,
                sku: listing.sku,
                quantity: 1,
            })
            .await
            .unwrap();
        let orders = fixture.store.preorders(fixture.buyer.id).await.unwrap();
        assert_eq!(
            orders
                .iter()
                .find(|order| order.id == offline.id)
                .unwrap()
                .status,
            1
        );
        fixture
            .store
            .acknowledge_preorders(fixture.buyer.id, &[offline.id], true)
            .await
            .unwrap();
        assert!(fixture
            .mail(fixture.buyer.id)
            .await
            .letters
            .iter()
            .all(|letter| { letter.template_id != 1065 || letter.attachments[0].count == 100 }));
        let _ = std::fs::remove_dir_all(fixture._root);
    }

    #[tokio::test]
    async fn stall_escrow_sale_close_and_restart_are_durable() {
        let fixture = Fixture::new().await;
        let (row, items, _) = fixture
            .store
            .start_stall(StallStartRequest {
                role_id: fixture.seller.id,
                owner_name: "Seller".into(),
                scene_entry: 10111,
                line_number: 1,
                career: 1000,
                sex: 1,
                level: 1,
                area: 1,
                appearances: BTreeMap::new(),
                x: 0.0,
                y: 0.0,
                z: 0.0,
                face: 0.0,
                title: "Market".into(),
                items: vec![(1, 2, 50, 1)],
                max_grid: 10,
                fee: 10,
                fee_currency: 1,
                now: 100,
                expires: 10_000,
            })
            .await
            .unwrap();
        assert_eq!(items[0].stack, 3);
        assert_eq!(row.stock.len(), 1);
        let (sold, _, _) = fixture
            .store
            .stall_buy(StallBuyRequest {
                buyer_id: fixture.buyer.id,
                buyer_name: "Buyer".into(),
                owner_id: fixture.seller.id,
                item_id: row.stock[0].id,
                quantity: 1,
                price: 50,
                now: 200,
                tax_basis_points: Some(1000),
            })
            .await
            .unwrap();
        assert_eq!(sold.stock[0].item.stack, 1);
        assert_eq!(sold.records[0].gain, 45);
        assert_eq!(
            fixture.roles.load_currency(fixture.buyer.id).await.unwrap(),
            vec![(1, 950), (2, 1000)]
        );
        assert_eq!(
            fixture
                .roles
                .load_currency(fixture.seller.id)
                .await
                .unwrap(),
            vec![(1, 90), (2, 100)]
        );
        let reopened = MarketStore::new(fixture.db.clone());
        assert_eq!(
            reopened.stall(fixture.seller.id).await.unwrap().unwrap(),
            sold
        );
        let closed = reopened.stall_end(fixture.seller.id).await.unwrap();
        assert!(closed.ended);
        assert!(closed.stock.is_empty());
        let mail = fixture
            .db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT payload FROM mailbox WHERE role_id = ?1",
                    [fixture.seller.id],
                    |row| row.get::<_, Vec<u8>>(0),
                )?)
            })
            .await
            .unwrap();
        let mailbox: crate::mailbox::Mailbox = crate::mailbox::decode(Some(mail)).unwrap();
        assert!(mailbox
            .letters
            .iter()
            .any(|letter| letter.template_id == 1030 && letter.attachments[0].count == 1));
        let _ = std::fs::remove_dir_all(fixture._root);
    }

    #[tokio::test]
    async fn schema_67_preorder_migration_is_idempotent() {
        let root = std::env::temp_dir().join(format!("ro3-market-schema-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let db = Db::open(DbConfig::new(root.join("db.sqlite"))).unwrap();
        assert_eq!(
            db.read(|conn| Ok(
                conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i32>(0))?
            ))
            .await
            .unwrap(),
            SCHEMA_VERSION
        );
        drop(db);
        let _ = Db::open(DbConfig::new(root.join("db.sqlite"))).unwrap();
        let db = Db::open(DbConfig::new(root.join("db.sqlite"))).unwrap();
        assert_eq!(
            db.read(|conn| Ok(conn.query_row(
                "SELECT COUNT(*) FROM trade_preorder",
                [],
                |row| row.get::<_, i64>(0)
            )?))
            .await
            .unwrap(),
            0
        );
        let _ = std::fs::remove_dir_all(root);
    }
}

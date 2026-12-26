//! Durable Guild Challenge auction sources, lots, bids and dividend claims.

//! Currency movements use conditional SQL updates inside the single writer
//! transaction, so a bid cannot spend a balance read by an older world tick.

use crate::roles::{ItemRow, ItemSnapshot};
use crate::{DbError, RoleStore};
use prost::Message as _;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct GuildChallengeAuctionLot {
    pub id: i64,
    #[serde(default = "default_revision")]
    pub revision: i64,
    #[serde(default = "default_auction_type")]
    pub auction_type: i32,
    pub key: String,
    pub source_key: String,
    pub guild_id: i64,
    pub src_type: i32,
    pub entry: i32,
    pub bind: i32,
    pub start: i64,
    pub end: i64,
    pub state: i32,
    pub price: i64,
    pub raise: i64,
    pub fixed_price: i64,
    pub max_price: i64,
    pub currency: i32,
    pub type_attr: i32,
    pub owner: i64,
    pub reserve: i64,
    pub winner: i64,
    pub eligible: Vec<i64>,
    pub joined: Vec<i64>,
    #[serde(default)]
    pub auto: bool,
    #[serde(default)]
    pub auto_paused: bool,
    #[serde(default)]
    pub prebuy_id: i64,
    #[serde(default)]
    pub last_bidding_time: i64,
    #[serde(default)]
    pub give_up: Vec<i64>,
    #[serde(default)]
    pub random_award: bool,
    #[serde(default)]
    pub run_id: i64,
}

fn default_revision() -> i64 {
    1
}

fn default_auction_type() -> i32 {
    1
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct GuildChallengeAuctionPrebuy {
    pub id: i64,
    pub role_id: i64,
    pub auction_type: i32,
    pub src_type: i32,
    pub entry: i32,
    pub requested_id: i64,
    pub unit_price: i64,
    pub currency: i32,
    pub processed: bool,
    pub paused: bool,
}

impl Default for GuildChallengeAuctionPrebuy {
    fn default() -> Self {
        Self {
            id: 0,
            role_id: 0,
            auction_type: 1,
            src_type: 0,
            entry: 0,
            requested_id: 0,
            unit_price: 0,
            currency: 1,
            processed: false,
            paused: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuildChallengeAuctionMail {
    pub source_key: String,
    pub role_id: i64,
    pub template_id: i32,
    pub params: Vec<i64>,
    pub attachments: Vec<(i32, i64)>,
}

impl GuildChallengeAuctionLot {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        key: String,
        source_key: String,
        guild_id: i64,
        src_type: i32,
        entry: i32,
        bind: i32,
        start: i64,
        end: i64,
        price: i64,
        raise: i64,
        fixed_price: i64,
        currency: i32,
        type_attr: i32,
        eligible: Vec<i64>,
    ) -> Self {
        Self {
            id: 0,
            revision: 1,
            auction_type: 1,
            key,
            source_key,
            guild_id,
            src_type,
            entry,
            bind,
            start,
            end,
            state: 1,
            price,
            raise,
            fixed_price,
            max_price: fixed_price,
            currency,
            type_attr,
            owner: 0,
            reserve: 0,
            winner: 0,
            eligible,
            joined: Vec::new(),
            auto: false,
            auto_paused: false,
            prebuy_id: 0,
            last_bidding_time: 0,
            give_up: Vec::new(),
            random_award: false,
            run_id: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuildChallengeAuctionBid {
    pub lot: GuildChallengeAuctionLot,
    pub debit: i64,
    pub refund_role: i64,
    pub refund: i64,
}

#[derive(Debug, Clone)]
pub struct GuildChallengeAuctionSource {
    pub source_key: String,
    pub entries: Vec<i32>,
}

#[derive(Debug, Clone)]
pub struct GuildChallengeAuctionSettlement {
    pub expected: GuildChallengeAuctionLot,
    pub lot: GuildChallengeAuctionLot,
    pub dividends: Vec<(i64, String, i64)>,
    pub award: bool,
}

fn decode(bytes: &[u8]) -> Result<GuildChallengeAuctionLot, DbError> {
    serde_json::from_slice(bytes)
        .map_err(|error| DbError::Commit(format!("invalid Guild Challenge auction lot: {error}")))
}

fn encode(lot: &GuildChallengeAuctionLot) -> Result<Vec<u8>, DbError> {
    serde_json::to_vec(lot)
        .map_err(|error| DbError::Commit(format!("invalid Guild Challenge auction lot: {error}")))
}

fn encode_value<T: serde::Serialize>(value: &T) -> Result<Vec<u8>, DbError> {
    serde_json::to_vec(value).map_err(|error| DbError::Commit(error.to_string()))
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

pub(crate) fn save_mail_in(
    conn: &rusqlite::Connection,
    role_id: i64,
    source_key: String,
    template_id: i32,
    params: Vec<i64>,
    attachments: Vec<(i32, i64)>,
    bind: Vec<i32>,
) -> Result<(), DbError> {
    save_mail_with_items_in(
        conn,
        role_id,
        source_key,
        template_id,
        params,
        attachments,
        bind,
        Vec::new(),
        Vec::new(),
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn save_mail_with_items_in(
    conn: &rusqlite::Connection,
    role_id: i64,
    source_key: String,
    template_id: i32,
    params: Vec<i64>,
    attachments: Vec<(i32, i64)>,
    bind: Vec<i32>,
    item_snapshots: Vec<Option<ItemSnapshot>>,
    raw_content_params: Vec<u8>,
) -> Result<(), DbError> {
    let now = now_secs();
    let previous = conn
        .query_row(
            "SELECT payload FROM mailbox WHERE role_id = ?1",
            [role_id],
            |row| row.get::<_, Vec<u8>>(0),
        )
        .optional()?;
    let mut mailbox = crate::mailbox::decode(previous.clone())?;
    crate::mailbox::purge_expired(&mut mailbox, now);
    if mailbox.source_keys.contains_key(&source_key) {
        return Ok(());
    }
    let id = crate::mailbox::next_id(&mailbox, now);
    mailbox.next_id = id.parse().unwrap_or(mailbox.next_id);
    if !source_key.is_empty() {
        mailbox.source_keys.insert(source_key.clone(), id.clone());
    }
    let mut letter = crate::mailbox::Letter::new(
        id.clone(),
        if template_id > 0 { 1 } else { 3 },
        now,
        i64::MAX,
        String::new(),
        String::new(),
        "RO3".into(),
        "0".into(),
    );
    letter.source_key = source_key.clone();
    letter.template_id = template_id;
    letter.content_params = params
        .into_iter()
        .map(crate::mailbox::MailContentParam::Number)
        .collect();
    letter.attachments = attachments
        .into_iter()
        .map(|(entry, count)| crate::mailbox::MailAttachment { entry, count })
        .collect();
    letter.claimed = letter.attachments.is_empty();
    letter.retain_until_claimed = !letter.attachments.is_empty();
    letter.bind = bind;
    letter.item_snapshots = item_snapshots;
    letter.raw_content_params = raw_content_params;
    if letter.bind.is_empty() {
        letter.bind = vec![0; letter.attachments.len()];
    }
    if letter
        .attachments
        .iter()
        .all(|attachment| attachment.count <= 0)
    {
        letter.retain_until_claimed = false;
        letter.claimed = true;
        letter.attachments.clear();
    }
    mailbox.letters.push(letter);
    let payload = crate::mailbox::encode(&mailbox)?;
    crate::mailbox::validate(&mut mailbox)?;
    conn.execute(
        "INSERT INTO mailbox(role_id, payload) VALUES(?1, ?2)
         ON CONFLICT(role_id) DO UPDATE SET payload = excluded.payload",
        rusqlite::params![role_id, payload],
    )?;
    Ok(())
}

fn save_personal_in(
    conn: &rusqlite::Connection,
    role_id: i64,
    auction_id: i64,
    item: ro3_proto::romsg::HistoryAuctionItem,
    limit: usize,
) -> Result<(), DbError> {
    let previous: Option<Vec<u8>> = conn
        .query_row(
            "SELECT payload FROM guild_challenge_auction_personal WHERE role_id = ?1",
            [role_id],
            |row| row.get(0),
        )
        .optional()?;
    let mut personal = previous
        .map(|bytes| {
            ro3_proto::romsg::DbAuction::decode(bytes.as_slice())
                .map_err(|error| DbError::Commit(error.to_string()))
        })
        .transpose()?
        .unwrap_or_default();
    personal
        .guild_history_join_auction_items
        .insert(auction_id, item);
    while personal.guild_history_join_auction_items.len() > limit {
        let oldest = personal
            .guild_history_join_auction_items
            .keys()
            .min()
            .copied();
        if let Some(oldest) = oldest {
            personal.guild_history_join_auction_items.remove(&oldest);
        }
    }
    personal.guild_history_oldest_id = personal
        .guild_history_join_auction_items
        .keys()
        .min()
        .copied()
        .unwrap_or(0);
    let payload = personal.encode_to_vec();
    conn.execute(
        "INSERT INTO guild_challenge_auction_personal(role_id, payload) VALUES(?1, ?2)
         ON CONFLICT(role_id) DO UPDATE SET payload = excluded.payload",
        rusqlite::params![role_id, payload],
    )?;
    Ok(())
}

type BagSnapshot = (Vec<ItemRow>, Vec<(i32, i64)>);

pub(crate) fn load_bag_in(
    conn: &rusqlite::Connection,
    role_id: i64,
) -> rusqlite::Result<BagSnapshot> {
    let mut statement = conn.prepare(
        "SELECT guid, entry, stack, pack, sort, expire_tm, is_locked, grid, attrs, enchantments,
                bind_type, bind_expire
         FROM item WHERE role_id = ?1 ORDER BY pack, sort, guid",
    )?;
    let items = statement
        .query_map([role_id], |row| {
            Ok(ItemRow {
                guid: row.get(0)?,
                entry: row.get(1)?,
                stack: row.get(2)?,
                pack: row.get(3)?,
                sort: row.get(4)?,
                expire_tm: row.get(5)?,
                is_locked: row.get(6)?,
                grid: row.get(7)?,
                bind_type: row.get(10)?,
                bind_expire: row.get(11)?,
                attrs: row
                    .get::<_, Option<String>>(8)?
                    .and_then(|text| serde_json::from_str(&text).ok())
                    .unwrap_or_default(),
                enchantments: row
                    .get::<_, Option<String>>(9)?
                    .and_then(|text| serde_json::from_str(&text).ok())
                    .unwrap_or_default(),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut statement =
        conn.prepare("SELECT entry, amount FROM currency WHERE role_id = ?1 ORDER BY entry")?;
    let currency = statement
        .query_map([role_id], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok((items, currency))
}

fn write_lot_in(
    conn: &rusqlite::Connection,
    expected: &GuildChallengeAuctionLot,
    next: &GuildChallengeAuctionLot,
) -> Result<(), DbError> {
    let raw: Vec<u8> = conn.query_row(
        "SELECT payload FROM guild_challenge_auction_lot WHERE lot_key = ?1",
        [&expected.key],
        |row| row.get(0),
    )?;
    let stored = decode(&raw)?;
    if stored != *expected {
        return Err(DbError::EconomyConflict(
            "Guild Challenge auction revision conflict".into(),
        ));
    }
    let payload = encode(next)?;
    conn.execute(
        "UPDATE guild_challenge_auction_lot SET state = ?2, start = ?3, end = ?4, payload = ?5 WHERE id = ?1",
        rusqlite::params![next.id, next.state, next.start, next.end, payload],
    )?;
    Ok(())
}

fn write_dividends_in(
    conn: &rusqlite::Connection,
    lot: &GuildChallengeAuctionLot,
    dividends: &[(i64, String, i64)],
) -> rusqlite::Result<()> {
    for (role, key, amount) in dividends {
        if *amount <= 0 {
            continue;
        }
        conn.execute(
            "INSERT OR IGNORE INTO guild_challenge_auction_dividend(role_id, source_key, guild_id, currency, amount, claimed)
             VALUES(?1, ?2, ?3, ?4, ?5, 0)",
            rusqlite::params![role, key, lot.guild_id, lot.currency, amount],
        )?;
    }
    Ok(())
}

fn sync_prebuy_count_in(
    conn: &rusqlite::Connection,
    role_id: i64,
    auction_type: i32,
    src_type: i32,
    entry: i32,
) -> Result<(), DbError> {
    let actual: i64 = conn.query_row(
        "SELECT COUNT(*) FROM guild_challenge_auction_prebuy
         WHERE role_id = ?1 AND auction_type = ?2 AND src_type = ?3 AND entry = ?4 AND processed = 0",
        rusqlite::params![role_id, auction_type, src_type, entry],
        |row| row.get(0),
    )?;
    let previous: Option<Vec<u8>> = conn
        .query_row(
            "SELECT payload FROM guild_challenge_auction_personal WHERE role_id = ?1",
            [role_id],
            |row| row.get(0),
        )
        .optional()?;
    let mut personal = previous
        .map(|bytes| {
            ro3_proto::romsg::DbAuction::decode(bytes.as_slice())
                .map_err(|error| DbError::Commit(error.to_string()))
        })
        .transpose()?
        .unwrap_or_default();
    personal
        .pre_buy_num
        .insert(format!("{auction_type}:{src_type}:{entry}"), actual);
    conn.execute(
        "INSERT INTO guild_challenge_auction_personal(role_id, payload) VALUES(?1, ?2)
         ON CONFLICT(role_id) DO UPDATE SET payload = excluded.payload",
        rusqlite::params![role_id, personal.encode_to_vec()],
    )?;
    Ok(())
}

fn change_currency(
    conn: &rusqlite::Connection,
    role: i64,
    entry: i32,
    delta: i64,
    require_balance: bool,
) -> rusqlite::Result<()> {
    if delta == 0 {
        return Ok(());
    }
    if delta > 0 {
        conn.execute(
            "INSERT INTO currency(role_id, entry, amount) VALUES(?1, ?2, ?3)
             ON CONFLICT(role_id, entry) DO UPDATE SET amount = amount + excluded.amount",
            rusqlite::params![role, entry, delta],
        )?;
        return Ok(());
    }
    let amount = delta.checked_neg().ok_or(rusqlite::Error::InvalidQuery)?;
    let changed = conn.execute(
        "UPDATE currency SET amount = amount - ?3 WHERE role_id = ?1 AND entry = ?2 AND amount >= ?3",
        rusqlite::params![role, entry, amount],
    )?;
    if changed != 1 && (require_balance || changed != 0) {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    Ok(())
}

impl RoleStore {
    pub async fn sync_dungeon_auction_personal(&self) -> Result<(), DbError> {
        Ok(())
    }

    pub async fn guild_challenge_auction_open(
        &self,
        auction_type: i32,
    ) -> Result<Vec<GuildChallengeAuctionLot>, DbError> {
        self.db()
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT payload FROM guild_challenge_auction_lot
                     WHERE json_extract(payload, '$.AuctionType') = ?1 AND state != 3 ORDER BY rowid",
                )?;
                let rows = statement.query_map([auction_type], |row| row.get::<_, Vec<u8>>(0))?;
                rows.map(|bytes| decode(&bytes?)).collect()
            })
            .await
    }

    pub async fn guild_challenge_auction_history(
        &self,
        auction_type: i32,
        limit: usize,
    ) -> Result<Vec<GuildChallengeAuctionLot>, DbError> {
        self.db()
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT payload FROM guild_challenge_auction_lot
                     WHERE json_extract(payload, '$.AuctionType') = ?1 AND state = 3
                     ORDER BY rowid DESC LIMIT ?2",
                )?;
                let rows = statement.query_map(
                    rusqlite::params![auction_type, limit.max(1) as i64],
                    |row| row.get::<_, Vec<u8>>(0),
                )?;
                rows.map(|bytes| decode(&bytes?)).collect()
            })
            .await
    }

    pub async fn guild_challenge_auction_personal(
        &self,
        role_id: i64,
    ) -> Result<ro3_proto::romsg::DbAuction, DbError> {
        self.db()
            .read(move |conn| {
                let previous: Option<Vec<u8>> = conn
                    .query_row(
                        "SELECT payload FROM guild_challenge_auction_personal WHERE role_id = ?1",
                        [role_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                previous
                    .map(|bytes| {
                        ro3_proto::romsg::DbAuction::decode(bytes.as_slice())
                            .map_err(|error| DbError::Commit(error.to_string()))
                    })
                    .transpose()
                    .map(|personal| personal.unwrap_or_default())
            })
            .await
    }

    pub async fn guild_challenge_auction_prebuys(
        &self,
        role_id: i64,
    ) -> Result<Vec<GuildChallengeAuctionPrebuy>, DbError> {
        self.db()
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT payload FROM guild_challenge_auction_prebuy
                     WHERE role_id = ?1 AND processed = 0 ORDER BY id",
                )?;
                let rows = statement.query_map([role_id], |row| row.get::<_, Vec<u8>>(0))?;
                rows.map(|bytes| {
                    serde_json::from_slice(&bytes?).map_err(|error| {
                        DbError::Commit(format!("invalid auction prebuy: {error}"))
                    })
                })
                .collect()
            })
            .await
    }

    pub async fn guild_challenge_auction_pending_prebuys(
        &self,
    ) -> Result<Vec<GuildChallengeAuctionPrebuy>, DbError> {
        self.db()
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT payload FROM guild_challenge_auction_prebuy
                     WHERE processed = 0 ORDER BY id",
                )?;
                let rows = statement.query_map([], |row| row.get::<_, Vec<u8>>(0))?;
                rows.map(|bytes| {
                    serde_json::from_slice(&bytes?).map_err(|error| {
                        DbError::Commit(format!("invalid auction prebuy: {error}"))
                    })
                })
                .collect()
            })
            .await
    }

    pub async fn guild_challenge_auction_pending_mail(
        &self,
    ) -> Result<Vec<GuildChallengeAuctionMail>, DbError> {
        self.db()
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT source_key, role_id, template_id, params, attachments
                     FROM guild_challenge_auction_mail ORDER BY rowid",
                )?;
                let rows = statement.query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i32>(2)?,
                        row.get::<_, Vec<u8>>(3)?,
                        row.get::<_, Vec<u8>>(4)?,
                    ))
                })?;
                rows.map(|row| {
                    let (source_key, role_id, template_id, params, attachments) = row?;
                    Ok(GuildChallengeAuctionMail {
                        source_key,
                        role_id,
                        template_id,
                        params: serde_json::from_slice(&params)
                            .map_err(|error| DbError::Commit(error.to_string()))?,
                        attachments: serde_json::from_slice(&attachments)
                            .map_err(|error| DbError::Commit(error.to_string()))?,
                    })
                })
                .collect()
            })
            .await
    }

    pub async fn cancel_guild_challenge_auction_mail(
        &self,
        source_key: String,
    ) -> Result<(), DbError> {
        self.db()
            .write(move |conn| {
                conn.execute(
                    "DELETE FROM guild_challenge_auction_mail WHERE source_key = ?1",
                    [source_key],
                )?;
                Ok(())
            })
            .await
    }

    pub async fn pause_guild_challenge_auction_prebuys(
        &self,
        role_id: i64,
        paused: bool,
    ) -> Result<Vec<GuildChallengeAuctionPrebuy>, DbError> {
        self.db()
            .write(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT id, payload FROM guild_challenge_auction_prebuy
                     WHERE role_id = ?1 AND processed = 0 ORDER BY id",
                )?;
                let rows = statement
                    .query_map([role_id], |row| {
                        Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                drop(statement);
                let mut changed = Vec::new();
                for (id, bytes) in rows {
                    let mut prebuy: GuildChallengeAuctionPrebuy = serde_json::from_slice(&bytes)
                        .map_err(|error| DbError::Commit(error.to_string()))?;
                    if prebuy.paused == paused {
                        continue;
                    }
                    prebuy.paused = paused;
                    conn.execute(
                        "UPDATE guild_challenge_auction_prebuy SET paused = ?2, payload = ?3 WHERE id = ?1",
                        rusqlite::params![id, paused, encode_value(&prebuy)?],
                    )?;
                    changed.push(prebuy);
                }
                Ok(changed)
            })
            .await
    }

    pub async fn pause_guild_challenge_auction_prebuys_for_all(&self) -> Result<(), DbError> {
        self.db()
            .write(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT id, payload FROM guild_challenge_auction_prebuy
                     WHERE processed = 0 AND paused = 0 ORDER BY id",
                )?;
                let rows = statement
                    .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                drop(statement);
                for (id, bytes) in rows {
                    let mut prebuy: GuildChallengeAuctionPrebuy = serde_json::from_slice(&bytes)
                        .map_err(|error| DbError::Commit(error.to_string()))?;
                    prebuy.paused = true;
                    conn.execute(
                        "UPDATE guild_challenge_auction_prebuy SET paused = 1, payload = ?2 WHERE id = ?1",
                        rusqlite::params![id, encode_value(&prebuy)?],
                    )?;
                }
                Ok(())
            })
            .await
    }

    pub async fn deliver_guild_challenge_auction_mail(
        &self,
        mail: GuildChallengeAuctionMail,
    ) -> Result<bool, DbError> {
        self.db()
            .write(move |conn| {
                let exists: bool = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM guild_challenge_auction_mail WHERE source_key = ?1)",
                    [&mail.source_key],
                    |row| row.get(0),
                )?;
                if !exists {
                    return Ok(false);
                }
                let bind = mail
                    .source_key
                    .strip_prefix("auction:")
                    .and_then(|key| {
                        key.strip_suffix(":award")
                            .or_else(|| key.strip_suffix(":unsold"))
                    })
                    .and_then(|key| key.parse::<i64>().ok())
                    .and_then(|id| {
                        conn.query_row(
                            "SELECT json_extract(payload, '$.Bind') FROM guild_challenge_auction_lot WHERE id = ?1",
                            [id],
                            |row| row.get::<_, i32>(0),
                        )
                        .ok()
                    })
                    .unwrap_or(0);
                let bind = if mail.attachments.is_empty() {
                    Vec::new()
                } else {
                    std::iter::once(bind)
                        .chain(std::iter::repeat_n(0, mail.attachments.len() - 1))
                        .collect::<Vec<_>>()
                };
                save_mail_in(
                    conn,
                    mail.role_id,
                    mail.source_key.clone(),
                    mail.template_id,
                    mail.params,
                    mail.attachments,
            bind,
                )?;
                conn.execute(
                    "DELETE FROM guild_challenge_auction_mail WHERE source_key = ?1",
                    [mail.source_key],
                )?;
                Ok(true)
            })
            .await
    }

    pub async fn enqueue_guild_challenge_auction_mail(
        &self,
        mail: GuildChallengeAuctionMail,
    ) -> Result<(), DbError> {
        self.db()
            .write(move |conn| {
                conn.execute(
                    "INSERT OR IGNORE INTO guild_challenge_auction_mail
                     (source_key, role_id, template_id, params, attachments)
                     VALUES(?1, ?2, ?3, ?4, ?5)",
                    rusqlite::params![
                        mail.source_key,
                        mail.role_id,
                        mail.template_id,
                        encode_value(&mail.params)?,
                        encode_value(&mail.attachments)?
                    ],
                )?;
                Ok(())
            })
            .await
    }

    pub async fn update_guild_challenge_auction_personal(
        &self,
        role_id: i64,
        action: Box<dyn FnOnce(&mut ro3_proto::romsg::DbAuction) + Send + 'static>,
    ) -> Result<(), DbError> {
        self.db()
            .write(move |conn| {
                let previous: Option<Vec<u8>> = conn
                    .query_row(
                        "SELECT payload FROM guild_challenge_auction_personal WHERE role_id = ?1",
                        [role_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                let mut personal = previous
                    .map(|bytes| {
                        ro3_proto::romsg::DbAuction::decode(bytes.as_slice())
                            .map_err(|error| DbError::Commit(error.to_string()))
                    })
                    .transpose()?
                    .unwrap_or_default();
                action(&mut personal);
                conn.execute(
                    "INSERT INTO guild_challenge_auction_personal(role_id, payload) VALUES(?1, ?2)
                     ON CONFLICT(role_id) DO UPDATE SET payload = excluded.payload",
                    rusqlite::params![role_id, personal.encode_to_vec()],
                )?;
                Ok(())
            })
            .await
    }

    pub async fn guild_challenge_auction_lots(
        &self,
        guild_id: i64,
    ) -> Result<Vec<GuildChallengeAuctionLot>, DbError> {
        self.db()
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT payload FROM guild_challenge_auction_lot WHERE guild_id = ?1 ORDER BY rowid",
                )?;
                let rows = statement.query_map([guild_id], |row| row.get::<_, Vec<u8>>(0))?;
                rows.map(|bytes| decode(&bytes?)).collect()
            })
            .await
    }

    pub async fn guild_challenge_auction_lot(
        &self,
        id: i64,
    ) -> Result<Option<GuildChallengeAuctionLot>, DbError> {
        self.db()
            .read(move |conn| {
                let raw = conn
                    .query_row(
                        "SELECT payload FROM guild_challenge_auction_lot WHERE id = ?1",
                        [id],
                        |row| row.get::<_, Vec<u8>>(0),
                    )
                    .optional()?;
                raw.map(|bytes| decode(&bytes)).transpose()
            })
            .await
    }

    pub async fn guild_challenge_auction_prebuys_for_lot(
        &self,
        requested_id: i64,
    ) -> Result<Vec<GuildChallengeAuctionPrebuy>, DbError> {
        self.db()
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT payload FROM guild_challenge_auction_prebuy
                     WHERE requested_id = ?1 AND processed = 0 ORDER BY id",
                )?;
                let rows = statement.query_map([requested_id], |row| row.get::<_, Vec<u8>>(0))?;
                rows.map(|bytes| {
                    serde_json::from_slice(&bytes?).map_err(|error| {
                        DbError::Commit(format!("invalid auction prebuy: {error}"))
                    })
                })
                .collect()
            })
            .await
    }

    pub async fn guild_challenge_auction_due(
        &self,
        now: i64,
    ) -> Result<Vec<GuildChallengeAuctionLot>, DbError> {
        self.db()
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT payload FROM guild_challenge_auction_lot
                     WHERE state != 3 AND (end <= ?1 OR (state = 1 AND start <= ?1)) ORDER BY rowid",
                )?;
                let rows = statement.query_map([now], |row| row.get::<_, Vec<u8>>(0))?;
                rows.map(|bytes| decode(&bytes?)).collect()
            })
            .await
    }

    pub async fn publish_guild_challenge_auction(
        &self,
        source_key: String,
        guild_id: i64,
        lots: Vec<GuildChallengeAuctionLot>,
    ) -> Result<Vec<i32>, DbError> {
        self.db()
            .write(move |conn| {
                let existing: Option<Vec<u8>> = conn
                    .query_row(
                        "SELECT entries FROM guild_challenge_auction_source WHERE source_key = ?1",
                        [&source_key],
                        |row| row.get(0),
                    )
                    .optional()?;
                if let Some(existing) = existing {
                    let entries = serde_json::from_slice::<Vec<i32>>(&existing)
                        .map_err(|error| DbError::Commit(error.to_string()))?;
                    return Ok(entries);
                }
                let entries = serde_json::to_vec(
                    &lots.iter().map(|lot| lot.entry).collect::<Vec<_>>(),
                )
                .map_err(|error| DbError::Commit(error.to_string()))?;
                let published = lots.iter().map(|lot| lot.entry).collect::<Vec<_>>();
                conn.execute(
                    "INSERT INTO guild_challenge_auction_source(source_key, guild_id, entries) VALUES(?1, ?2, ?3)",
                    rusqlite::params![source_key, guild_id, entries],
                )?;
                for lot in &lots {
                    if lot.source_key != source_key || lot.guild_id != guild_id {
                        return Err(DbError::Rejected);
                    }
                    let payload = encode(lot)?;
                    conn.execute(
                        "INSERT INTO guild_challenge_auction_lot(lot_key, guild_id, source_key, state, start, end, payload)
                         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        rusqlite::params![lot.key, guild_id, source_key, lot.state, lot.start, lot.end, payload],
                    )?;
                    let id = conn.last_insert_rowid();
                    let mut saved = lot.clone();
                    saved.id = id;
                    let payload = encode(&saved)?;
                    conn.execute(
                        "UPDATE guild_challenge_auction_lot SET payload = ?2 WHERE id = ?1",
                        rusqlite::params![id, payload],
                    )?;
                }
                Ok(published)
            })
            .await
    }

    pub async fn bid_guild_challenge_auction(
        &self,
        expected: GuildChallengeAuctionLot,
        bid: GuildChallengeAuctionBid,
    ) -> Result<(), DbError> {
        self.db()
            .write(move |conn| {
                write_lot_in(conn, &expected, &bid.lot)?;
                change_currency(conn, bid.lot.owner, bid.lot.currency, -bid.debit, true).map_err(
                    |_| DbError::EconomyConflict("auction currency balance conflict".into()),
                )?;
                if bid.refund_role > 0 && bid.refund > 0 {
                    change_currency(conn, bid.refund_role, bid.lot.currency, bid.refund, false)?;
                }
                Ok(())
            })
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn commit_guild_challenge_auction_bid(
        &self,
        expected: GuildChallengeAuctionLot,
        next: GuildChallengeAuctionLot,
        bidder: i64,
        debit: i64,
        refund_role: i64,
        refund: i64,
        dividends: Vec<(i64, String, i64)>,
        history_limit: usize,
        letters: Vec<GuildChallengeAuctionMail>,
    ) -> Result<(), DbError> {
        self.db()
            .write(move |conn| {
                write_lot_in(conn, &expected, &next)?;
                change_currency(conn, bidder, next.currency, -debit, true).map_err(|_| {
                    DbError::EconomyConflict("auction currency balance conflict".into())
                })?;
                if expected.state == 2 && expected.owner > 0 && expected.owner != bidder {
                    let letter = GuildChallengeAuctionMail {
                        source_key: format!(
                            "auction:{}:outbid:{}:{}",
                            next.id, next.revision, refund_role
                        ),
                        role_id: refund_role,
                        template_id: if next.auction_type == 4 { 1055 } else { 1041 },
                        params: if next.auction_type == 4 {
                            vec![401, i64::from(next.entry)]
                        } else {
                            vec![i64::from(next.entry), i64::from(next.auction_type)]
                        },
                        attachments: if refund > 0 {
                            vec![(next.currency, refund)]
                        } else {
                            Vec::new()
                        },
                    };
                    conn.execute(
                        "INSERT OR IGNORE INTO guild_challenge_auction_mail
                         (source_key, role_id, template_id, params, attachments)
                         VALUES(?1, ?2, ?3, ?4, ?5)",
                        rusqlite::params![
                            letter.source_key,
                            letter.role_id,
                            letter.template_id,
                            encode_value(&letter.params)?,
                            encode_value(&letter.attachments)?
                        ],
                    )?;
                }
                write_dividends_in(conn, &next, &dividends)?;
                if next.state == 3 {
                    let item = ro3_proto::romsg::HistoryAuctionItem {
                        item_id: next.entry,
                        item_price: next.price as i32,
                        end_time: next.end,
                        src_type: next.src_type,
                        user_id: next.winner,
                        auction_id: next.id,
                        auction_type: next.auction_type as i64,
                    };
                    for role in next
                        .joined
                        .iter()
                        .copied()
                        .chain(std::iter::once(next.winner))
                        .filter(|role| *role > 0)
                        .collect::<std::collections::HashSet<_>>()
                    {
                        save_personal_in(conn, role, next.id, item, history_limit)?;
                    }
                }
                for letter in letters {
                    if letter.attachments.iter().any(|(_, count)| *count <= 0) {
                        continue;
                    }
                    conn.execute(
                        "INSERT OR IGNORE INTO guild_challenge_auction_mail
                         (source_key, role_id, template_id, params, attachments)
                         VALUES(?1, ?2, ?3, ?4, ?5)",
                        rusqlite::params![
                            letter.source_key,
                            letter.role_id,
                            letter.template_id,
                            encode_value(&letter.params)?,
                            encode_value(&letter.attachments)?
                        ],
                    )?;
                }
                Ok(())
            })
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn commit_guild_challenge_auction_proxy(
        &self,
        expected: GuildChallengeAuctionLot,
        next: GuildChallengeAuctionLot,
        bidder: i64,
        offered: i64,
        debit: i64,
        outbid_letter: Option<GuildChallengeAuctionMail>,
        history_limit: usize,
        letters: Vec<GuildChallengeAuctionMail>,
    ) -> Result<(), DbError> {
        self.db()
            .write(move |conn| {
                let prior_auto_wins = expected.owner != 0
                    && expected.owner != bidder
                    && expected.auto
                    && !expected.auto_paused
                    && expected.reserve >= offered;
                if prior_auto_wins {
                    if next.price
                        != expected
                            .reserve
                            .min(offered.saturating_add(expected.raise.max(1)))
                    {
                        return Err(DbError::Rejected);
                    }
                } else {
                    let expected_price = if expected.owner == bidder {
                        expected.price
                    } else {
                        offered.min(
                            (if expected.auto {
                                expected.reserve
                            } else {
                                expected.price
                            })
                            .saturating_add(expected.raise.max(1)),
                        )
                    };
                    if next.price != expected_price {
                        return Err(DbError::Rejected);
                    }
                    change_currency(conn, bidder, next.currency, -debit, true).map_err(|_| {
                        DbError::EconomyConflict("auction currency balance conflict".into())
                    })?;
                }
                write_lot_in(conn, &expected, &next)?;
                if next.state == 3 {
                    let item = ro3_proto::romsg::HistoryAuctionItem {
                        item_id: next.entry,
                        item_price: next.price as i32,
                        end_time: next.end,
                        src_type: next.src_type,
                        user_id: next.winner,
                        auction_id: next.id,
                        auction_type: next.auction_type as i64,
                    };
                    for role in next
                        .joined
                        .iter()
                        .copied()
                        .chain(std::iter::once(next.winner))
                        .filter(|role| *role > 0)
                        .collect::<std::collections::HashSet<_>>()
                    {
                        save_personal_in(conn, role, next.id, item, history_limit)?;
                    }
                }
                if let Some(letter) = outbid_letter {
                    conn.execute(
                        "INSERT OR IGNORE INTO guild_challenge_auction_mail
                         (source_key, role_id, template_id, params, attachments)
                         VALUES(?1, ?2, ?3, ?4, ?5)",
                        rusqlite::params![
                            letter.source_key,
                            letter.role_id,
                            letter.template_id,
                            encode_value(&letter.params)?,
                            encode_value(&letter.attachments)?
                        ],
                    )?;
                }
                for letter in letters {
                    conn.execute(
                        "INSERT OR IGNORE INTO guild_challenge_auction_mail
                         (source_key, role_id, template_id, params, attachments)
                         VALUES(?1, ?2, ?3, ?4, ?5)",
                        rusqlite::params![
                            letter.source_key,
                            letter.role_id,
                            letter.template_id,
                            encode_value(&letter.params)?,
                            encode_value(&letter.attachments)?
                        ],
                    )?;
                }
                Ok(())
            })
            .await
    }

    pub async fn cancel_guild_challenge_auction(
        &self,
        expected: GuildChallengeAuctionLot,
        next: GuildChallengeAuctionLot,
        letter: GuildChallengeAuctionMail,
    ) -> Result<(), DbError> {
        self.db()
            .write(move |conn| {
                write_lot_in(conn, &expected, &next)?;
                conn.execute(
                    "INSERT OR IGNORE INTO guild_challenge_auction_mail
                     (source_key, role_id, template_id, params, attachments)
                     VALUES(?1, ?2, ?3, ?4, ?5)",
                    rusqlite::params![
                        letter.source_key,
                        letter.role_id,
                        letter.template_id,
                        encode_value(&letter.params)?,
                        encode_value(&letter.attachments)?
                    ],
                )?;
                Ok(())
            })
            .await
    }

    pub async fn advance_guild_challenge_auction(
        &self,
        expected: GuildChallengeAuctionLot,
        next: GuildChallengeAuctionLot,
    ) -> Result<(), DbError> {
        self.db()
            .write(move |conn| {
                write_lot_in(conn, &expected, &next)?;
                Ok(())
            })
            .await
    }

    pub async fn settle_guild_challenge_auction(
        &self,
        settlement: GuildChallengeAuctionSettlement,
        history_limit: usize,
        mail: Vec<GuildChallengeAuctionMail>,
    ) -> Result<(), DbError> {
        self.db()
            .write(move |conn| {
                write_lot_in(conn, &settlement.expected, &settlement.lot)?;
                write_dividends_in(conn, &settlement.lot, &settlement.dividends)?;
                if settlement.award && settlement.lot.owner != 0 {
                    conn.execute(
                        "INSERT OR IGNORE INTO guild_challenge_auction_award(role_id, lot_key, entry, bind)
                         VALUES(?1, ?2, ?3, ?4)",
                        rusqlite::params![
                            settlement.lot.owner,
                            settlement.lot.key,
                            settlement.lot.entry,
                            settlement.lot.bind
                        ],
                    )?;
                }
                if settlement.lot.state == 3 {
                    let item = ro3_proto::romsg::HistoryAuctionItem {
                        item_id: settlement.lot.entry,
                        item_price: settlement.lot.price as i32,
                        end_time: settlement.lot.end,
                        src_type: settlement.lot.src_type,
                        user_id: settlement.lot.winner,
                        auction_id: settlement.lot.id,
                        auction_type: settlement.lot.auction_type as i64,
                    };
                    let roles = settlement
                        .lot
                        .joined
                        .iter()
                        .copied()
                        .chain(std::iter::once(settlement.lot.winner))
                        .filter(|role| *role > 0)
                        .collect::<std::collections::HashSet<_>>();
                    for role in roles {
                        if role > 0 {
                    save_personal_in(conn, role, settlement.lot.id, item, history_limit)?;
                        }
                    }
                }
                for mail in mail {
                    if mail.attachments.iter().any(|(_, count)| *count <= 0) {
                        continue;
                    }
                    conn.execute(
                        "INSERT OR IGNORE INTO guild_challenge_auction_mail
                         (source_key, role_id, template_id, params, attachments)
                         VALUES(?1, ?2, ?3, ?4, ?5)",
                        rusqlite::params![
                            mail.source_key,
                            mail.role_id,
                            mail.template_id,
                            encode_value(&mail.params)?,
                            encode_value(&mail.attachments)?
                        ],
                    )?;
                }
                Ok(())
            })
            .await
    }

    pub async fn cancel_guild_challenge_auction_prebuy(
        &self,
        expected: GuildChallengeAuctionPrebuy,
        next: GuildChallengeAuctionPrebuy,
        letter: GuildChallengeAuctionMail,
    ) -> Result<(), DbError> {
        self.cancel_guild_challenge_auction_bid(Some(expected), next, None, None, vec![letter])
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn cancel_guild_challenge_auction_bid(
        &self,
        expected_prebuy: Option<GuildChallengeAuctionPrebuy>,
        mut next_prebuy: GuildChallengeAuctionPrebuy,
        expected_lot: Option<GuildChallengeAuctionLot>,
        next_lot: Option<GuildChallengeAuctionLot>,
        letters: Vec<GuildChallengeAuctionMail>,
    ) -> Result<(), DbError> {
        self.db()
            .write(move |conn| {
                let matches_expected = match &expected_prebuy {
                    Some(expected) => {
                        let raw: Vec<u8> = conn.query_row(
                            "SELECT payload FROM guild_challenge_auction_prebuy WHERE id = ?1",
                            [expected.id],
                            |row| row.get(0),
                        )?;
                        !expected.processed && raw == encode_value(expected)?
                    }
                    None => false,
                };
                if matches_expected {
                    next_prebuy.processed = true;
                    conn.execute(
                        "UPDATE guild_challenge_auction_prebuy SET processed = 1, payload = ?2 WHERE id = ?1",
                        rusqlite::params![next_prebuy.id, encode_value(&next_prebuy)?],
                    )?;
                    sync_prebuy_count_in(
                        conn,
                        next_prebuy.role_id,
                        next_prebuy.auction_type,
                        next_prebuy.src_type,
                        next_prebuy.entry,
                    )?;
                } else if expected_prebuy.is_some() {
                    return Err(DbError::EconomyConflict(
                        "Guild Challenge prebuy revision conflict".into(),
                    ));
                }
                if let (Some(expected), Some(next)) = (expected_lot, next_lot.as_ref()) {
                    write_lot_in(conn, &expected, next)?;
                }
                for letter in letters {
                    conn.execute(
                        "INSERT OR IGNORE INTO guild_challenge_auction_mail
                         (source_key, role_id, template_id, params, attachments)
                         VALUES(?1, ?2, ?3, ?4, ?5)",
                        rusqlite::params![
                            letter.source_key,
                            letter.role_id,
                            letter.template_id,
                            encode_value(&letter.params)?,
                            encode_value(&letter.attachments)?
                        ],
                    )?;
                }
                Ok(())
            })
            .await
    }

    pub async fn set_guild_challenge_auction_prebuy_count(
        &self,
        role_id: i64,
        auction_type: i32,
        src_type: i32,
        entry: i32,
    ) -> Result<i64, DbError> {
        self.db()
            .write(move |conn| {
                sync_prebuy_count_in(conn, role_id, auction_type, src_type, entry)?;
                let bytes: Vec<u8> = conn.query_row(
                    "SELECT payload FROM guild_challenge_auction_personal WHERE role_id = ?1",
                    [role_id],
                    |row| row.get(0),
                )?;
                let personal = ro3_proto::romsg::DbAuction::decode(bytes.as_slice())
                    .map_err(|error| DbError::Commit(error.to_string()))?;
                Ok(personal
                    .pre_buy_num
                    .get(&format!("{auction_type}:{src_type}:{entry}"))
                    .copied()
                    .unwrap_or(0))
            })
            .await
    }

    pub async fn guild_challenge_auction_dividends(
        &self,
        role_id: i64,
    ) -> Result<Vec<(String, i64, i32, i64, bool)>, DbError> {
        self.db()
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT source_key, guild_id, currency, amount, claimed FROM guild_challenge_auction_dividend
                     WHERE role_id = ?1 ORDER BY rowid",
                )?;
                let rows = statement.query_map([role_id], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
            })
            .await
    }

    pub async fn claim_guild_challenge_auction_dividend(
        &self,
        role_id: i64,
        source_key: String,
    ) -> Result<i64, DbError> {
        self.db()
            .write(move |conn| {
                let (currency, amount, claimed): (i32, i64, bool) = conn.query_row(
                    "SELECT currency, amount, claimed FROM guild_challenge_auction_dividend
                     WHERE role_id = ?1 AND source_key = ?2",
                    rusqlite::params![role_id, source_key],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )?;
                if claimed {
                    return Ok(0);
                }
                let (template_id, source) = match source_key.split_once(':') {
                    Some(("world", _)) => (1054, 402),
                    Some(("dungeon", _)) => (1054, 401),
                    Some(("act", _)) => (1054, 4),
                    _ => (1100, 0),
                };
                save_mail_in(
                    conn,
                    role_id,
                    format!("auction:bonus:{source_key}:{role_id}"),
                    template_id,
                    vec![source],
                    vec![(currency, amount)],
                    vec![0],
                )?;
                conn.execute(
                    "UPDATE guild_challenge_auction_dividend SET claimed = 1 WHERE role_id = ?1 AND source_key = ?2",
                    rusqlite::params![role_id, source_key],
                )?;
                Ok(amount)
            })
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn buy_guild_challenge_auction(
        &self,
        role_id: i64,
        expected: GuildChallengeAuctionLot,
        next: GuildChallengeAuctionLot,
        dividends: Vec<(i64, String, i64)>,
        refund_role: i64,
        refund: i64,
        history_limit: usize,
        mail: Vec<GuildChallengeAuctionMail>,
    ) -> Result<Vec<(i32, i64)>, DbError> {
        self.db()
            .write(move |conn| {
                write_lot_in(conn, &expected, &next)?;
                change_currency(
                    conn,
                    role_id,
                    next.currency,
                    -(next.price
                        - if expected.owner == role_id {
                            expected.reserve
                        } else {
                            0
                        }),
                    true,
                )
                .map_err(|_| DbError::EconomyConflict("auction currency balance conflict".into()))?;
                if refund_role > 0 && refund > 0 {
                    change_currency(conn, refund_role, next.currency, refund, false)?;
                }
                write_dividends_in(conn, &next, &dividends)?;
                conn.execute(
                    "INSERT OR IGNORE INTO guild_challenge_auction_award(role_id, lot_key, entry, bind)
                     VALUES(?1, ?2, ?3, ?4)",
                    rusqlite::params![
                        role_id,
                        next.key,
                        next.entry,
                        next.bind
                    ],
                )?;
                let item = ro3_proto::romsg::HistoryAuctionItem {
                    item_id: next.entry,
                    item_price: next.price as i32,
                    end_time: next.end,
                    src_type: next.src_type,
                    user_id: next.winner,
                    auction_id: next.id,
                    auction_type: next.auction_type as i64,
                };
                for role in next
                    .joined
                    .iter()
                    .copied()
                    .chain(std::iter::once(next.winner))
                    .filter(|role| *role > 0)
                    .collect::<std::collections::HashSet<_>>()
                {
                    save_personal_in(conn, role, next.id, item, history_limit)?;
                }
                for mail in mail {
                    if mail.attachments.iter().any(|(_, count)| *count <= 0) {
                        continue;
                    }
                    conn.execute(
                        "INSERT OR IGNORE INTO guild_challenge_auction_mail
                         (source_key, role_id, template_id, params, attachments)
                         VALUES(?1, ?2, ?3, ?4, ?5)",
                        rusqlite::params![
                            mail.source_key,
                            mail.role_id,
                            mail.template_id,
                            encode_value(&mail.params)?,
                            encode_value(&mail.attachments)?
                        ],
                    )?;
                }
                Ok(load_bag_in(conn, role_id)?.1)
            })
            .await
    }

    pub async fn deliver_guild_challenge_auction_items<F>(
        &self,
        role_id: i64,
        grant: F,
    ) -> Result<Option<(Vec<ItemRow>, Vec<(i32, i64)>)>, DbError>
    where
        F: FnOnce(&mut Vec<ItemRow>, &mut Vec<(i32, i64)>, &[i32]) -> Result<(), DbError>
            + Send
            + 'static,
    {
        self.db()
            .write(move |conn| {
                let pending: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM guild_challenge_auction_award WHERE role_id = ?1",
                    [role_id],
                    |row| row.get(0),
                )?;
                if pending == 0 {
                    return Ok(None);
                }
                let mut statement = conn.prepare(
                    "SELECT entry FROM guild_challenge_auction_award WHERE role_id = ?1 ORDER BY lot_key",
                )?;
                let entries = statement
                    .query_map([role_id], |row| row.get::<_, i32>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let (mut items, mut currency) = load_bag_in(conn, role_id)?;
                grant(&mut items, &mut currency, &entries)?;
                crate::roles::replace_bag(conn, role_id, &items, &currency)?;
                conn.execute(
                    "DELETE FROM guild_challenge_auction_award WHERE role_id = ?1",
                    [role_id],
                )?;
                Ok(Some((items, currency)))
            })
            .await
    }

    pub async fn insert_guild_challenge_auction_award(
        &self,
        role_id: i64,
        lot_key: String,
        entry: i32,
        bind: i32,
    ) -> Result<(), DbError> {
        self.db()
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO guild_challenge_auction_award(role_id, lot_key, entry, bind) VALUES(?1, ?2, ?3, ?4)",
                    rusqlite::params![role_id, lot_key, entry, bind],
                )?;
                Ok(())
            })
            .await
    }

    pub async fn publish_guild_challenge_auction_prebuy(
        &self,
        expected: Option<GuildChallengeAuctionPrebuy>,
        mut next: GuildChallengeAuctionPrebuy,
    ) -> Result<i64, DbError> {
        self.db()
            .write(move |conn| {
                if let Some(expected) = expected {
                    let raw: Vec<u8> = conn.query_row(
                        "SELECT payload FROM guild_challenge_auction_prebuy WHERE id = ?1",
                        [expected.id],
                        |row| row.get(0),
                    )?;
                    if raw != encode_value(&expected)? {
                        return Err(DbError::EconomyConflict(
                            "Guild Challenge prebuy revision conflict".into(),
                        ));
                    }
                } else {
                    next.id = 0;
                }
                let inserted = if next.id == 0 {
                    let count = conn.execute(
                        "INSERT INTO guild_challenge_auction_prebuy
                         (role_id, auction_type, src_type, entry, requested_id, unit_price,
                          currency, processed, paused, payload)
                         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                        rusqlite::params![
                            next.role_id, next.auction_type, next.src_type, next.entry,
                            next.requested_id, next.unit_price, next.currency, next.processed,
                            next.paused, encode_value(&next)?
                        ],
                    )?;
                    next.id = conn.last_insert_rowid();
                    conn.execute(
                        "UPDATE guild_challenge_auction_prebuy SET payload = ?2 WHERE id = ?1",
                        rusqlite::params![next.id, encode_value(&next)?],
                    )?;
                    count
                } else {
                    conn.execute(
                        "INSERT INTO guild_challenge_auction_prebuy
                         (id, role_id, auction_type, src_type, entry, requested_id, unit_price,
                          currency, processed, paused, payload)
                         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                         ON CONFLICT(id) DO UPDATE SET
                          requested_id = excluded.requested_id, unit_price = excluded.unit_price,
                          processed = excluded.processed, paused = excluded.paused, payload = excluded.payload",
                        rusqlite::params![
                            next.id, next.role_id, next.auction_type, next.src_type, next.entry,
                            next.requested_id, next.unit_price, next.currency, next.processed,
                            next.paused, encode_value(&next)?
                        ],
                    )?;
                    conn.last_insert_rowid() as usize
                };
                debug_assert!(inserted > 0);
                Ok(next.id)
            })
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn commit_guild_challenge_auction_prebuy(
        &self,
        expected: Option<GuildChallengeAuctionPrebuy>,
        mut next: GuildChallengeAuctionPrebuy,
        expected_lot: Option<GuildChallengeAuctionLot>,
        mut next_lot: Option<GuildChallengeAuctionLot>,
        debit: i64,
        outbid_mail: Vec<GuildChallengeAuctionMail>,
        unused_mail: Vec<GuildChallengeAuctionMail>,
    ) -> Result<(), DbError> {
        self.db()
            .write(move |conn| {
                if next.unit_price <= 0 || next.currency <= 0 || next.entry <= 0 || debit < 0 {
                    return Err(DbError::Rejected);
                }
                if let Some(expected) = expected {
                    let raw: Vec<u8> = conn.query_row(
                        "SELECT payload FROM guild_challenge_auction_prebuy WHERE id = ?1",
                        [expected.id],
                        |row| row.get(0),
                    )?;
                    if raw != encode_value(&expected)? {
                        return Err(DbError::EconomyConflict(
                            "Guild Challenge prebuy revision conflict".into(),
                        ));
                    }
                } else {
                    next.id = 0;
                }
                change_currency(conn, next.role_id, next.currency, -debit, true).map_err(|_| {
                    DbError::EconomyConflict("auction currency balance conflict".into())
                })?;
                if next.id == 0 {
                    conn.execute(
                        "INSERT INTO guild_challenge_auction_prebuy
                         (role_id, auction_type, src_type, entry, requested_id, unit_price,
                          currency, processed, paused, payload)
                         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                        rusqlite::params![
                            next.role_id, next.auction_type, next.src_type, next.entry,
                            next.requested_id, next.unit_price, next.currency, next.processed,
                            next.paused, encode_value(&next)?
                        ],
                    )?;
                    next.id = conn.last_insert_rowid();
                    conn.execute(
                        "UPDATE guild_challenge_auction_prebuy SET payload = ?2 WHERE id = ?1",
                        rusqlite::params![next.id, encode_value(&next)?],
                    )?;
                } else {
                    conn.execute(
                    "INSERT INTO guild_challenge_auction_prebuy
                     (id, role_id, auction_type, src_type, entry, requested_id, unit_price,
                      currency, processed, paused, payload)
                     VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                     ON CONFLICT(id) DO UPDATE SET
                      requested_id = excluded.requested_id, unit_price = excluded.unit_price,
                      processed = excluded.processed, paused = excluded.paused, payload = excluded.payload",
                    rusqlite::params![
                        next.id, next.role_id, next.auction_type, next.src_type, next.entry,
                        next.requested_id, next.unit_price, next.currency, next.processed,
                        next.paused, encode_value(&next)?
                    ],
                    )?;
                }
                if let Some(lot) = next_lot.as_mut() {
                    if lot.prebuy_id == 0 {
                        lot.prebuy_id = next.id;
                    }
                }
                if let (Some(expected), Some(next)) = (expected_lot, next_lot.as_ref()) {
                    write_lot_in(conn, &expected, next)?;
                }
                sync_prebuy_count_in(
                    conn,
                    next.role_id,
                    next.auction_type,
                    next.src_type,
                    next.entry,
                )?;
                for mail in outbid_mail.into_iter().chain(unused_mail) {
                    conn.execute(
                        "INSERT OR IGNORE INTO guild_challenge_auction_mail
                         (source_key, role_id, template_id, params, attachments)
                         VALUES(?1, ?2, ?3, ?4, ?5)",
                        rusqlite::params![
                            mail.source_key,
                            mail.role_id,
                            mail.template_id,
                            encode_value(&mail.params)?,
                            encode_value(&mail.attachments)?
                        ],
                    )?;
                }
                Ok(())
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Db, DbConfig, GuildStore, NewRole, Spawn, SCHEMA_VERSION};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    static NEXT: AtomicU64 = AtomicU64::new(0);

    async fn fixture() -> (std::path::PathBuf, Arc<Db>, RoleStore, i64, i64, i64) {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "ro3-challenge-auction-{}-{nanos}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let db = Arc::new(Db::open(DbConfig::new(dir.join("prontera.db"))).unwrap());
        let roles = RoleStore::new(db.clone(), 6);
        let mut ids = Vec::new();
        for index in 0..3 {
            ids.push(
                roles
                    .create(NewRole {
                        account: "auction",
                        area: 1,
                        name: &format!("AuctionHero{index}"),
                        sex: 1,
                        career: 1000,
                        hair: 0,
                        spawn: Spawn::default(),
                    })
                    .await
                    .unwrap()
                    .id,
            );
        }
        let guilds = GuildStore::new(db.clone());
        let guild_id = guilds
            .create(
                ids[0],
                "AuctionGuild".into(),
                1000,
                50,
                100,
                String::new(),
                vec![],
                1,
            )
            .await
            .unwrap();
        for role in &ids[1..] {
            guilds
                .add_member(guild_id, *role, format!("Hero{role}"), 1000, 50, 100, 1)
                .await
                .unwrap();
        }
        (dir, db, roles, guild_id, ids[0], ids[1])
    }

    fn lot(source: &str, guild: i64, eligible: Vec<i64>) -> GuildChallengeAuctionLot {
        GuildChallengeAuctionLot::new(
            format!("{source}:0"),
            source.into(),
            guild,
            1003,
            1200000,
            0,
            10,
            100,
            500,
            100,
            2000,
            1,
            2,
            eligible,
        )
    }

    #[tokio::test]
    async fn publication_is_idempotent_and_bids_are_atomic_and_recoverable() {
        let (dir, _db, roles, guild, first, second) = fixture().await;
        roles
            .save_bag(first, vec![], vec![(1, 10_000)])
            .await
            .unwrap();
        roles
            .save_bag(second, vec![], vec![(1, 10_000)])
            .await
            .unwrap();
        let source = "guild:challenge:1:1001:1:1:1:1:1".to_string();
        let original = lot(&source, guild, vec![first, second]);
        assert_eq!(
            roles
                .publish_guild_challenge_auction(source.clone(), guild, vec![original.clone()])
                .await
                .unwrap(),
            vec![1200000]
        );
        assert_eq!(
            roles
                .publish_guild_challenge_auction(source, guild, vec![original.clone()])
                .await
                .unwrap(),
            vec![1200000]
        );
        drop(roles);
        let db = Arc::new(Db::open(DbConfig::new(dir.join("prontera.db"))).unwrap());
        assert_eq!(
            db.read(move |conn| Ok(
                conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i32>(0))?
            ))
            .await
            .unwrap(),
            SCHEMA_VERSION
        );
        let roles = RoleStore::new(db, 6);
        let saved = roles
            .guild_challenge_auction_lots(guild)
            .await
            .unwrap()
            .remove(0);
        assert!(saved.id > 0);
        assert_eq!(saved.entry, 1200000);
        let mut next = saved.clone();
        next.owner = first;
        next.reserve = 500;
        next.price = 500;
        next.joined.push(first);
        roles
            .bid_guild_challenge_auction(
                saved.clone(),
                GuildChallengeAuctionBid {
                    lot: next.clone(),
                    debit: 500,
                    refund_role: 0,
                    refund: 0,
                },
            )
            .await
            .unwrap();
        assert!(roles
            .bid_guild_challenge_auction(
                next.clone(),
                GuildChallengeAuctionBid {
                    lot: saved.clone(),
                    debit: 500,
                    refund_role: 0,
                    refund: 0,
                }
            )
            .await
            .is_err());
        assert_eq!(roles.load_currency(first).await.unwrap(), vec![(1, 9_500)]);
        let mut final_bid = next.clone();
        final_bid.owner = second;
        final_bid.reserve = 600;
        final_bid.price = 600;
        final_bid.joined.push(second);
        roles
            .bid_guild_challenge_auction(
                next.clone(),
                GuildChallengeAuctionBid {
                    lot: final_bid,
                    debit: 600,
                    refund_role: first,
                    refund: 500,
                },
            )
            .await
            .unwrap();
        assert_eq!(roles.load_currency(first).await.unwrap(), vec![(1, 10_000)]);
        assert_eq!(roles.load_currency(second).await.unwrap(), vec![(1, 9_400)]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn fixed_purchase_settles_refunds_dividends_and_delivers_once() {
        let (dir, _db, roles, guild, first, second) = fixture().await;
        roles
            .save_bag(first, vec![], vec![(1, 10_000)])
            .await
            .unwrap();
        roles
            .save_bag(second, vec![], vec![(1, 10_000)])
            .await
            .unwrap();
        let source = "fixed".to_string();
        let original = lot(&source, guild, vec![first, second]);
        roles
            .publish_guild_challenge_auction(source, guild, vec![original.clone()])
            .await
            .unwrap();
        let saved = roles
            .guild_challenge_auction_lots(guild)
            .await
            .unwrap()
            .remove(0);
        let mut owner_bid = saved.clone();
        owner_bid.owner = first;
        owner_bid.reserve = 500;
        owner_bid.price = 500;
        roles
            .bid_guild_challenge_auction(
                saved.clone(),
                GuildChallengeAuctionBid {
                    lot: owner_bid.clone(),
                    debit: 500,
                    refund_role: 0,
                    refund: 0,
                },
            )
            .await
            .unwrap();
        let mut bought = owner_bid.clone();
        bought.owner = second;
        bought.reserve = 2000;
        bought.price = 2000;
        bought.state = 3;
        bought.winner = second;
        roles
            .buy_guild_challenge_auction(
                second,
                owner_bid,
                bought,
                vec![(first, "fixed:dividend:first".into(), 2000)],
                first,
                500,
                50,
                Vec::new(),
            )
            .await
            .unwrap();
        assert_eq!(roles.load_currency(first).await.unwrap(), vec![(1, 10_000)]);
        assert_eq!(roles.load_currency(second).await.unwrap(), vec![(1, 8_000)]);
        assert!(roles
            .deliver_guild_challenge_auction_items(second, |_, currency, entries| {
                assert_eq!(entries, vec![1200000]);
                currency.push((1200000, 1));
                Ok(())
            })
            .await
            .unwrap()
            .is_some());
        assert_eq!(
            roles.load_currency(second).await.unwrap(),
            vec![(1, 8_000), (1200000, 1)]
        );
        assert_eq!(
            roles
                .claim_guild_challenge_auction_dividend(first, "fixed:dividend:first".into())
                .await
                .unwrap(),
            2000
        );
        assert_eq!(
            roles
                .claim_guild_challenge_auction_dividend(first, "fixed:dividend:first".into())
                .await
                .unwrap(),
            0
        );
        assert_eq!(roles.load_currency(first).await.unwrap(), vec![(1, 10_000)]);
        assert!(roles
            .deliver_guild_challenge_auction_items(second, |_, _, _| Ok(()))
            .await
            .unwrap()
            .is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn fixed_purchase_by_the_auto_leader_charges_only_the_buyout_difference() {
        let (dir, _db, roles, guild, first, _second) = fixture().await;
        roles
            .save_bag(first, vec![], vec![(1, 10_000)])
            .await
            .unwrap();
        roles
            .publish_guild_challenge_auction(
                "self-buyout".into(),
                guild,
                vec![lot("self-buyout", guild, vec![first])],
            )
            .await
            .unwrap();
        let mut saved = roles
            .guild_challenge_auction_lots(guild)
            .await
            .unwrap()
            .remove(0);
        saved.start = now_secs() - 1;
        saved.state = 2;
        saved.owner = first;
        saved.reserve = 800;
        saved.price = 500;
        saved.auto = true;
        saved.joined.push(first);
        saved.revision += 1;
        roles
            .bid_guild_challenge_auction(
                roles
                    .guild_challenge_auction_lots(guild)
                    .await
                    .unwrap()
                    .remove(0),
                GuildChallengeAuctionBid {
                    lot: saved.clone(),
                    debit: 800,
                    refund_role: 0,
                    refund: 0,
                },
            )
            .await
            .unwrap();
        let mut bought = saved.clone();
        bought.price = 2_000;
        bought.reserve = 2_000;
        bought.state = 3;
        bought.winner = first;
        bought.revision += 1;
        roles
            .buy_guild_challenge_auction(first, saved, bought, Vec::new(), 0, 0, 50, Vec::new())
            .await
            .unwrap();
        assert_eq!(roles.load_currency(first).await.unwrap(), vec![(1, 8_000)]);
        assert_eq!(
            roles
                .guild_challenge_auction_history(1, 50)
                .await
                .unwrap()
                .len(),
            1
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn insufficient_funds_roll_back_lot_and_refund() {
        let (dir, _db, roles, guild, first, second) = fixture().await;
        roles
            .save_bag(second, vec![], vec![(1, 100)])
            .await
            .unwrap();
        let original = lot("poor", guild, vec![first, second]);
        roles
            .publish_guild_challenge_auction("poor".into(), guild, vec![original.clone()])
            .await
            .unwrap();
        let saved = roles
            .guild_challenge_auction_lots(guild)
            .await
            .unwrap()
            .remove(0);
        let mut next = saved.clone();
        next.owner = second;
        next.reserve = 500;
        next.price = 500;
        assert!(roles
            .bid_guild_challenge_auction(
                saved.clone(),
                GuildChallengeAuctionBid {
                    lot: next,
                    debit: 500,
                    refund_role: first,
                    refund: 300,
                }
            )
            .await
            .is_err());
        assert_eq!(roles.load_currency(second).await.unwrap(), vec![(1, 100)]);
        assert!(roles.load_currency(first).await.unwrap().is_empty());
        assert_eq!(
            roles.guild_challenge_auction_lots(guild).await.unwrap(),
            vec![saved]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn schema_58_upgrade_creates_auction_tables_and_rejects_damage() {
        let (dir, db, roles, _guild, _first, _second) = fixture().await;
        drop(roles);
        db.write(move |conn| {
            conn.execute_batch(
                "DROP TABLE guild_challenge_auction_award;
                 DROP TABLE guild_challenge_auction_dividend;
                 DROP TABLE guild_challenge_auction_lot;
                 DROP TABLE guild_challenge_auction_source;
                 ALTER TABLE item DROP COLUMN bind_type;
                 ALTER TABLE item DROP COLUMN bind_expire;
                 PRAGMA user_version = 58;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
        drop(db);
        let db = Arc::new(Db::open(DbConfig::new(dir.join("prontera.db"))).unwrap());
        assert_eq!(
            db.read(move |conn| Ok(
                conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i32>(0))?
            ))
            .await
            .unwrap(),
            SCHEMA_VERSION
        );
        db.write(move |conn| {
            conn.execute_batch("DROP TABLE guild_challenge_auction_lot;")?;
            Ok(())
        })
        .await
        .unwrap();
        drop(db);
        assert!(Db::open(DbConfig::new(dir.join("prontera.db"))).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn schema_60_upgrade_preserves_items_and_adds_binding_columns() {
        let (dir, db, roles, _guild, first, _second) = fixture().await;
        drop(roles);
        db.write(move |conn| {
            conn.execute_batch(
                "ALTER TABLE item DROP COLUMN bind_type;
                 ALTER TABLE item DROP COLUMN bind_expire;
                 PRAGMA user_version = 60;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
        drop(db);
        let db = Arc::new(Db::open(DbConfig::new(dir.join("prontera.db"))).unwrap());
        let roles = RoleStore::new(db.clone(), 6);
        roles
            .save_bag(
                first,
                vec![ItemRow {
                    guid: 1,
                    entry: 1200000,
                    stack: 1,
                    pack: 1,
                    sort: 1,
                    expire_tm: 0,
                    is_locked: false,
                    bind_type: 1,
                    bind_expire: 123,
                    grid: 0,
                    attrs: Default::default(),
                    enchantments: Default::default(),
                }],
                vec![(1, 10)],
            )
            .await
            .unwrap();
        let item = roles.load_items(first).await.unwrap().remove(0);
        assert_eq!(item.bind_type, 1);
        assert_eq!(item.bind_expire, 123);
        assert_eq!(
            db.read(move |conn| Ok(
                conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i32>(0))?
            ))
            .await
            .unwrap(),
            SCHEMA_VERSION
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    fn mail(
        role: i64,
        source_key: &str,
        attachments: Vec<(i32, i64)>,
    ) -> GuildChallengeAuctionMail {
        GuildChallengeAuctionMail {
            source_key: source_key.into(),
            role_id: role,
            template_id: 1040,
            params: vec![1200000],
            attachments,
        }
    }

    #[tokio::test]
    async fn proxy_retains_prior_auto_and_mails_only_the_outbid_refund() {
        let (dir, _db, roles, guild, first, second) = fixture().await;
        let third = roles
            .create(NewRole {
                account: "auction",
                area: 1,
                name: "AuctionThird",
                sex: 1,
                career: 1000,
                hair: 0,
                spawn: Spawn::default(),
            })
            .await
            .unwrap()
            .id;
        for role in [first, second, third] {
            roles
                .save_bag(role, vec![], vec![(1, 10_000)])
                .await
                .unwrap();
        }
        roles
            .publish_guild_challenge_auction(
                "proxy".into(),
                guild,
                vec![lot("proxy", guild, vec![first, second, third])],
            )
            .await
            .unwrap();
        let saved = roles
            .guild_challenge_auction_lots(guild)
            .await
            .unwrap()
            .remove(0);
        let mut leading = saved.clone();
        leading.owner = first;
        leading.reserve = 800;
        leading.price = 500;
        leading.auto = true;
        leading.joined.push(first);
        roles
            .bid_guild_challenge_auction(
                saved,
                GuildChallengeAuctionBid {
                    lot: leading.clone(),
                    debit: 800,
                    refund_role: 0,
                    refund: 0,
                },
            )
            .await
            .unwrap();
        let mut retained = leading.clone();
        retained.revision += 1;
        retained.price = 600;
        retained.joined.push(second);
        roles
            .commit_guild_challenge_auction_proxy(
                leading.clone(),
                retained.clone(),
                second,
                500,
                500,
                None,
                50,
                Vec::new(),
            )
            .await
            .unwrap();
        assert_eq!(roles.load_currency(first).await.unwrap(), vec![(1, 9_200)]);
        assert_eq!(
            roles.load_currency(second).await.unwrap(),
            vec![(1, 10_000)]
        );
        assert!(roles
            .guild_challenge_auction_pending_mail()
            .await
            .unwrap()
            .is_empty());

        let mut raised = retained.clone();
        raised.revision += 1;
        raised.price = 900;
        raised.reserve = 900;
        raised.joined.push(third);
        roles
            .commit_guild_challenge_auction_proxy(
                retained,
                raised,
                third,
                900,
                900,
                Some(mail(first, "proxy:outbid:first", vec![(1, 800)])),
                50,
                Vec::new(),
            )
            .await
            .unwrap();
        assert_eq!(roles.load_currency(first).await.unwrap(), vec![(1, 9_200)]);
        assert_eq!(
            roles.load_currency(second).await.unwrap(),
            vec![(1, 10_000)]
        );
        assert_eq!(roles.load_currency(third).await.unwrap(), vec![(1, 9_100)]);
        let pending = roles.guild_challenge_auction_pending_mail().await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].role_id, first);
        assert_eq!(pending[0].attachments, vec![(1, 800)]);
        assert!(roles
            .deliver_guild_challenge_auction_mail(pending[0].clone())
            .await
            .unwrap());
        assert!(!roles
            .deliver_guild_challenge_auction_mail(pending[0].clone())
            .await
            .unwrap());
        let bytes = crate::social::MailboxStore::new(roles.db().clone())
            .load(first)
            .await
            .unwrap()
            .unwrap();
        let stored: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(stored["Letters"].as_array().unwrap().len(), 1);
        assert_eq!(stored["Letters"][0]["SourceKey"], "proxy:outbid:first");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn prebuy_activation_and_cancel_keep_counts_and_refunds_atomic() {
        let (dir, _db, roles, guild, first, second) = fixture().await;
        for role in [first, second] {
            roles
                .save_bag(role, vec![], vec![(1, 10_000)])
                .await
                .unwrap();
        }
        roles
            .publish_guild_challenge_auction(
                "prebuy".into(),
                guild,
                vec![lot("prebuy", guild, vec![first, second])],
            )
            .await
            .unwrap();
        let saved = roles
            .guild_challenge_auction_lots(guild)
            .await
            .unwrap()
            .remove(0);
        let order = GuildChallengeAuctionPrebuy {
            id: 0,
            role_id: first,
            auction_type: saved.auction_type,
            src_type: saved.src_type,
            entry: saved.entry,
            requested_id: saved.id,
            unit_price: 600,
            currency: saved.currency,
            processed: false,
            paused: false,
        };
        roles
            .commit_guild_challenge_auction_prebuy(
                None,
                order.clone(),
                None,
                None,
                600,
                Vec::new(),
                Vec::new(),
            )
            .await
            .unwrap();
        let order = roles
            .guild_challenge_auction_prebuys(first)
            .await
            .unwrap()
            .remove(0);
        assert_eq!(
            roles
                .guild_challenge_auction_personal(first)
                .await
                .unwrap()
                .pre_buy_num["1:1003:1200000"],
            1
        );
        let mut activated = saved.clone();
        activated.state = 2;
        activated.owner = first;
        activated.reserve = 600;
        activated.price = 500;
        activated.auto = true;
        activated.joined.push(first);
        activated.prebuy_id = order.id;
        roles
            .commit_guild_challenge_auction_prebuy(
                Some(order.clone()),
                GuildChallengeAuctionPrebuy {
                    processed: true,
                    ..order.clone()
                },
                Some(saved),
                Some(activated.clone()),
                0,
                Vec::new(),
                Vec::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            roles
                .guild_challenge_auction_personal(first)
                .await
                .unwrap()
                .pre_buy_num["1:1003:1200000"],
            0
        );
        assert_eq!(roles.load_currency(first).await.unwrap(), vec![(1, 9_400)]);

        let pending = GuildChallengeAuctionPrebuy {
            id: 0,
            role_id: second,
            auction_type: activated.auction_type,
            src_type: activated.src_type,
            entry: activated.entry,
            requested_id: activated.id,
            unit_price: 700,
            currency: activated.currency,
            processed: false,
            paused: false,
        };
        roles
            .commit_guild_challenge_auction_prebuy(
                None,
                pending.clone(),
                None,
                None,
                700,
                Vec::new(),
                Vec::new(),
            )
            .await
            .unwrap();
        let pending = roles
            .guild_challenge_auction_prebuys(second)
            .await
            .unwrap()
            .remove(0);
        roles
            .cancel_guild_challenge_auction_prebuy(
                pending.clone(),
                GuildChallengeAuctionPrebuy {
                    processed: true,
                    ..pending
                },
                mail(second, "prebuy:cancel", vec![(1, 700)]),
            )
            .await
            .unwrap();
        assert_eq!(
            roles
                .guild_challenge_auction_personal(second)
                .await
                .unwrap()
                .pre_buy_num["1:1003:1200000"],
            0
        );
        assert!(roles
            .guild_challenge_auction_prebuys(second)
            .await
            .unwrap()
            .is_empty());
        assert_eq!(roles.load_currency(second).await.unwrap(), vec![(1, 9_300)]);
        let pending = roles.guild_challenge_auction_pending_mail().await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].attachments, vec![(1, 700)]);
        let _ = std::fs::remove_dir_all(dir);
    }
}

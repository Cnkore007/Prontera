//! Durable territory ownership and auction escrow. Gameplay decides winners and
//! minimum bids; this store commits ownership, escrow and refunds atomically and
//! serves the read-only projections.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use rusqlite::OptionalExtension;

use crate::{Db, DbError};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerritoryOwnerRow {
    pub zone_id: i32,
    pub guild_id: i64,
    pub changed: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerritoryAuctionRoundRow {
    pub round_id: i64,
    pub final_end: i64,
    pub settled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerritoryAuctionBidRow {
    pub round_id: i64,
    pub zone_id: i32,
    pub guild_id: i64,
    pub amount: i64,
    pub bid_time: i64,
    pub legacy: bool,
    pub occupier: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerritoryAutoBidRow {
    pub round_id: i64,
    pub guild_id: i64,
    pub zone_id: i32,
    pub initial_bid: i64,
    pub max_bid: i64,
    pub style: i32,
    pub state: i32,
    pub next_bid: i64,
    pub creator: i64,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TerritoryRewardPayload {
    /// Version 1 stores replayable deltas; legacy zero values retain the old snapshot fields.
    #[serde(default)]
    pub delta_version: u32,
    #[serde(default)]
    pub rewards: HashMap<i32, i64>,
    #[serde(default)]
    pub granted_exp: i64,
    #[serde(default)]
    pub granted_job_exp: i64,
    pub level: i32,
    pub exp: i64,
    pub job_level: i32,
    pub job_exp: i64,
    pub items: Vec<crate::roles::ItemRow>,
    pub currency: Vec<(i32, i64)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerritoryRewardRow {
    pub zone_id: i32,
    pub instance_id: i64,
    pub role_id: i64,
    pub payload: Vec<u8>,
    pub created: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TerritoryQueueRow {
    pub role_id: i64,
    pub zone_id: i32,
    pub scene_entry: i64,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub joined: i64,
    pub enter_at: i64,
    pub away_since: i64,
}

fn territory_queue_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<TerritoryQueueRow> {
    Ok(TerritoryQueueRow {
        role_id: row.get(0)?,
        zone_id: row.get(1)?,
        scene_entry: row.get(2)?,
        x: row.get(3)?,
        y: row.get(4)?,
        z: row.get(5)?,
        joined: row.get(6)?,
        enter_at: row.get(7)?,
        away_since: row.get(8)?,
    })
}

#[derive(Clone)]
pub struct TerritoryStore {
    db: Arc<Db>,
}

impl TerritoryStore {
    pub fn new(db: Arc<Db>) -> Self {
        Self { db }
    }

    /// Replace all supplied owners in one transaction. A zero guild clears a row.
    pub async fn set_owners(&self, owners: Vec<(i32, i64)>, now: i64) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                for (zone_id, guild_id) in owners {
                    if zone_id <= 0 || guild_id < 0 {
                        return Err(DbError::Rejected);
                    }
                    if guild_id == 0 {
                        conn.execute(
                            "DELETE FROM territory_ownership WHERE zone_id = ?1",
                            [zone_id],
                        )?;
                    } else {
                        conn.execute(
                            "INSERT INTO territory_ownership(zone_id, guild_id, changed)
                             VALUES(?1, ?2, ?3)
                             ON CONFLICT(zone_id) DO UPDATE SET
                                guild_id = excluded.guild_id, changed = excluded.changed",
                            (zone_id, guild_id, now),
                        )?;
                    }
                }
                Ok(())
            })
            .await
    }

    pub async fn capture_with_rewards(
        &self,
        zone_id: i32,
        instance_id: i64,
        guild_id: i64,
        rewards: Vec<(i64, TerritoryRewardPayload)>,
        now: i64,
    ) -> Result<(), DbError> {
        self.settle_with_rewards(zone_id, instance_id, Some(guild_id), rewards, now)
            .await
    }

    /// Atomically stores a battle result and its durable reward outbox. `None` keeps
    /// the incumbent. Instance and zone IDs are distinct: a later instance in the
    /// same zone cannot overwrite an earlier unclaimed reward, and a replay of an
    /// already-claimed instance cannot grant it again.
    #[allow(clippy::too_many_arguments)]
    pub async fn settle_with_rewards(
        &self,
        zone_id: i32,
        instance_id: i64,
        winner: Option<i64>,
        rewards: Vec<(i64, TerritoryRewardPayload)>,
        now: i64,
    ) -> Result<(), DbError> {
        if zone_id <= 0 || instance_id <= 0 {
            return Err(DbError::Rejected);
        }
        self.db
            .write(move |conn| {
                let bound_zone: Option<i32> = conn
                    .query_row(
                        "SELECT zone_id FROM territory_reward WHERE instance_id = ?1 LIMIT 1",
                        [instance_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                if bound_zone.is_some_and(|bound| bound != zone_id) {
                    return Err(DbError::Rejected);
                }
                if let Some(guild_id) = winner {
                    if guild_id < 0 {
                        return Err(DbError::Rejected);
                    }
                    conn.execute(
                        "INSERT INTO territory_ownership(zone_id, guild_id, changed)
                         VALUES(?1, ?2, ?3)
                         ON CONFLICT(zone_id) DO UPDATE SET
                            guild_id = excluded.guild_id, changed = excluded.changed",
                        (zone_id, guild_id, now),
                    )?;
                }
                for (role_id, payload) in rewards {
                    if role_id <= 0 {
                        return Err(DbError::Rejected);
                    }
                    let encoded = serde_json::to_vec(&payload)
                        .map_err(|error| DbError::Mailbox(error.to_string()))?;
                    conn.execute(
                        "INSERT OR IGNORE INTO territory_reward(
                            zone_id, instance_id, role_id, payload, created, claimed
                         ) VALUES(?1, ?2, ?3, ?4, ?5, 0)",
                        (zone_id, instance_id, role_id, encoded, now),
                    )?;
                }
                Ok(())
            })
            .await
    }

    pub async fn pending_territory_rewards(
        &self,
        role_id: i64,
    ) -> Result<Vec<TerritoryRewardRow>, DbError> {
        self.db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT zone_id, instance_id, role_id, payload, created FROM territory_reward
                     WHERE role_id = ?1 AND claimed = 0 ORDER BY zone_id, instance_id",
                )?;
                let rows = statement.query_map([role_id], |row| {
                    Ok(TerritoryRewardRow {
                        zone_id: row.get(0)?,
                        instance_id: row.get(1)?,
                        role_id: row.get(2)?,
                        payload: row.get(3)?,
                        created: row.get(4)?,
                    })
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(Into::into)
            })
            .await
    }

    pub async fn owners(&self) -> Result<Vec<TerritoryOwnerRow>, DbError> {
        self.db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT zone_id, guild_id, changed FROM territory_ownership ORDER BY zone_id",
                )?;
                let rows = statement.query_map([], |row| {
                    Ok(TerritoryOwnerRow {
                        zone_id: row.get(0)?,
                        guild_id: row.get(1)?,
                        changed: row.get(2)?,
                    })
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(Into::into)
            })
            .await
    }

    pub async fn guild_owners(&self, guild_id: i64) -> Result<Vec<TerritoryOwnerRow>, DbError> {
        self.db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT zone_id, guild_id, changed FROM territory_ownership
                     WHERE guild_id = ?1 ORDER BY zone_id",
                )?;
                let rows = statement.query_map([guild_id], |row| {
                    Ok(TerritoryOwnerRow {
                        zone_id: row.get(0)?,
                        guild_id: row.get(1)?,
                        changed: row.get(2)?,
                    })
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(Into::into)
            })
            .await
    }

    pub async fn enqueue_territory(
        &self,
        role_id: i64,
        zone_id: i32,
        scene_entry: i64,
        position: [f32; 3],
        now: i64,
    ) -> Result<TerritoryQueueRow, DbError> {
        if role_id <= 0
            || zone_id <= 0
            || scene_entry <= 0
            || position.iter().any(|value| !value.is_finite())
        {
            return Err(DbError::Rejected);
        }
        self.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO territory_queue(
                        role_id, zone_id, scene_entry, x, y, z, joined, enter_at, away_since
                     ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, 0)
                     ON CONFLICT(role_id) DO UPDATE SET
                        zone_id = excluded.zone_id, scene_entry = excluded.scene_entry,
                        x = excluded.x, y = excluded.y, z = excluded.z,
                        joined = excluded.joined, enter_at = 0, away_since = 0",
                    (
                        role_id,
                        zone_id,
                        scene_entry,
                        position[0],
                        position[1],
                        position[2],
                        now,
                    ),
                )?;
                Ok(TerritoryQueueRow {
                    role_id,
                    zone_id,
                    scene_entry,
                    x: position[0],
                    y: position[1],
                    z: position[2],
                    joined: now,
                    enter_at: 0,
                    away_since: 0,
                })
            })
            .await
    }

    pub async fn territory_queue(
        &self,
        role_id: i64,
    ) -> Result<Option<TerritoryQueueRow>, DbError> {
        self.db
            .read(move |conn| {
                Ok(conn
                    .query_row(
                        "SELECT role_id, zone_id, scene_entry, x, y, z, joined, enter_at, away_since
                         FROM territory_queue WHERE role_id = ?1",
                        [role_id],
                        territory_queue_from_row,
                    )
                    .optional()?)
            })
            .await
    }

    pub async fn territory_queue_zone(
        &self,
        zone_id: i32,
    ) -> Result<Vec<TerritoryQueueRow>, DbError> {
        self.db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT role_id, zone_id, scene_entry, x, y, z, joined, enter_at, away_since
                     FROM territory_queue WHERE zone_id = ?1 ORDER BY joined, role_id",
                )?;
                let rows = statement.query_map([zone_id], territory_queue_from_row)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(Into::into)
            })
            .await
    }

    pub async fn update_territory_queue_times(
        &self,
        role_id: i64,
        enter_at: i64,
        away_since: i64,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE territory_queue SET enter_at = ?1, away_since = ?2 WHERE role_id = ?3",
                    (enter_at, away_since, role_id),
                )?;
                Ok(())
            })
            .await
    }

    pub async fn remove_territory_queue(&self, role_id: i64) -> Result<bool, DbError> {
        self.db
            .write(move |conn| {
                Ok(conn.execute("DELETE FROM territory_queue WHERE role_id = ?1", [role_id])? > 0)
            })
            .await
    }

    /// `(materials, auction_materials)` for a guild. A missing guild is rejected.
    pub async fn guild_treasury(&self, guild_id: i64) -> Result<(i64, i64), DbError> {
        self.db
            .read(move |conn| {
                conn.query_row(
                    "SELECT materials, auction_materials FROM guild WHERE id = ?1",
                    [guild_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?
                .ok_or(DbError::Rejected)
            })
            .await
    }

    /// Creates an auction round and its zones plus zero-amount occupant bids.
    /// If `round_id` already exists the call is a no-op. Zone tuples are
    /// `(zone_id, seat_count, occupier_guild_id)`; an occupant of `0` seeds no bid.
    pub async fn open_auction_round(
        &self,
        round_id: i64,
        final_end: i64,
        zones: Vec<(i32, i32, i64)>,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                let exists: i32 = conn.query_row(
                    "SELECT COUNT(*) FROM territory_auction_round WHERE round_id = ?1",
                    [round_id],
                    |row| row.get(0),
                )?;
                if exists > 0 {
                    return Ok(());
                }
                if round_id <= 0 {
                    return Err(DbError::Rejected);
                }
                for &(zone_id, seat_count, occupier) in &zones {
                    if zone_id <= 0 || seat_count <= 0 || occupier < 0 {
                        return Err(DbError::Rejected);
                    }
                }
                conn.execute(
                    "INSERT INTO territory_auction_round(round_id, final_end, settled)
                     VALUES(?1, ?2, 0)",
                    (round_id, final_end),
                )?;
                for (zone_id, seat_count, occupier) in zones {
                    conn.execute(
                        "INSERT INTO territory_auction_zone(round_id, zone_id, seat_count)
                         VALUES(?1, ?2, ?3)",
                        (round_id, zone_id, seat_count),
                    )?;
                    if occupier > 0 {
                        // Qualified owners occupy reserved seats for free, exactly like
                        // `NewRound`'s `BidEntry { Occupier = true }`.
                        conn.execute(
                            "INSERT INTO territory_auction_bid(
                                round_id, zone_id, guild_id, amount, bid_time, legacy, occupier
                             ) VALUES(?1, ?2, ?3, 0, 0, 0, 1)",
                            (round_id, zone_id, occupier),
                        )?;
                    }
                }
                Ok(())
            })
            .await
    }

    /// Changes one guild's incremental escrow and settles the affected seat pool in
    /// a single write transaction. Returns the changed guilds, bidder first and then
    /// evicted/refunded guilds in rank order without duplicates.
    ///
    /// `observed` is the caller's view of the guild's current bid amount in the zone
    /// (0 when absent), so concurrent rebids fail instead of overwriting. The caller
    /// owns the minimum-bid rule and passes the resulting floor in `minimum`.
    #[allow(clippy::too_many_arguments)]
    pub async fn place_auction_bid(
        &self,
        round_id: i64,
        zone_id: i32,
        guild_id: i64,
        amount: i64,
        observed: i64,
        now: i64,
        minimum: i64,
        legacy: bool,
    ) -> Result<Vec<i64>, DbError> {
        self.db
            .write(move |conn| {
                let round: Option<(i64, i64)> = conn
                    .query_row(
                        "SELECT final_end, settled FROM territory_auction_round
                         WHERE round_id = ?1",
                        [round_id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?;
                let Some((final_end, settled)) = round else {
                    return Err(DbError::Rejected);
                };
                if settled != 0 || now >= final_end {
                    return Err(DbError::Rejected);
                }
                let seat_count: Option<i64> = conn
                    .query_row(
                        "SELECT seat_count FROM territory_auction_zone
                         WHERE round_id = ?1 AND zone_id = ?2",
                        (round_id, zone_id),
                        |row| row.get(0),
                    )
                    .optional()?;
                let Some(seat_count) = seat_count else {
                    return Err(DbError::Rejected);
                };
                let retain = usize::try_from(seat_count).map_err(|_| DbError::Rejected)?;

                if amount <= 0 || amount < minimum {
                    return Err(DbError::Rejected);
                }

                let existing: Option<(i64, i64, i64)> = conn
                    .query_row(
                        "SELECT amount, legacy, occupier FROM territory_auction_bid
                         WHERE round_id = ?1 AND zone_id = ?2 AND guild_id = ?3",
                        (round_id, zone_id, guild_id),
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                    )
                    .optional()?;
                let (current, current_legacy, occupier) = existing.unwrap_or((0, 0, 0));
                if observed != current {
                    return Err(DbError::Rejected);
                }
                if existing.is_some() && (current_legacy != 0) != legacy {
                    return Err(DbError::Rejected);
                }
                if occupier != 0 {
                    return Err(DbError::Rejected);
                }
                if amount < current {
                    return Err(DbError::Rejected);
                }

                // Both protocols share one seat pool; a guild may only contest one zone.
                let other_zone: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM territory_auction_bid
                     WHERE round_id = ?1 AND guild_id = ?2 AND zone_id <> ?3",
                    (round_id, guild_id, zone_id),
                    |row| row.get(0),
                )?;
                if other_zone > 0 {
                    return Err(DbError::Rejected);
                }

                let funds: Option<(i64, i64)> = conn
                    .query_row(
                        "SELECT materials, auction_materials FROM guild WHERE id = ?1",
                        [guild_id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?;
                let Some((materials, auction_materials)) = funds else {
                    return Err(DbError::Rejected);
                };
                let available = if legacy { materials } else { auction_materials };
                let delta = amount - current;
                if delta < 0 || available < delta {
                    return Err(DbError::Rejected);
                }
                if delta > 0 {
                    if legacy {
                        conn.execute(
                            "UPDATE guild SET materials = materials - ?1 WHERE id = ?2",
                            (delta, guild_id),
                        )?;
                    } else {
                        conn.execute(
                            "UPDATE guild SET auction_materials = auction_materials - ?1
                             WHERE id = ?2",
                            (delta, guild_id),
                        )?;
                    }
                }

                conn.execute(
                    "INSERT INTO territory_auction_bid(
                        round_id, zone_id, guild_id, amount, bid_time, legacy, occupier
                     ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, 0)
                     ON CONFLICT(round_id, zone_id, guild_id) DO UPDATE SET
                        amount = excluded.amount,
                        bid_time = excluded.bid_time,
                        legacy = excluded.legacy",
                    (round_id, zone_id, guild_id, amount, now, legacy),
                )?;

                let ranked: Vec<(i64, i64, i64, i64)> = {
                    let mut statement = conn.prepare(
                        "SELECT guild_id, amount, legacy, occupier
                         FROM territory_auction_bid
                         WHERE round_id = ?1 AND zone_id = ?2
                         ORDER BY occupier DESC, amount DESC, bid_time ASC, guild_id ASC",
                    )?;
                    let rows = statement.query_map((round_id, zone_id), |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                    })?;
                    rows.collect::<rusqlite::Result<Vec<_>>>()?
                };

                let mut changed = vec![guild_id];
                for (evicted_guild, evicted_amount, evicted_legacy, evicted_occupier) in
                    ranked.into_iter().skip(retain)
                {
                    if evicted_occupier != 0 {
                        continue;
                    }
                    if evicted_legacy != 0 {
                        conn.execute(
                            "UPDATE guild SET materials = materials + ?1 WHERE id = ?2",
                            (evicted_amount, evicted_guild),
                        )?;
                    } else {
                        conn.execute(
                            "UPDATE guild SET auction_materials = auction_materials + ?1
                             WHERE id = ?2",
                            (evicted_amount, evicted_guild),
                        )?;
                    }
                    conn.execute(
                        "DELETE FROM territory_auction_bid
                         WHERE round_id = ?1 AND zone_id = ?2 AND guild_id = ?3",
                        (round_id, zone_id, evicted_guild),
                    )?;
                    if !changed.contains(&evicted_guild) {
                        changed.push(evicted_guild);
                    }
                }
                Ok(changed)
            })
            .await
    }

    pub async fn auction_round(
        &self,
        round_id: i64,
    ) -> Result<Option<TerritoryAuctionRoundRow>, DbError> {
        self.db
            .read(move |conn| {
                Ok(conn
                    .query_row(
                        "SELECT round_id, final_end, settled FROM territory_auction_round
                         WHERE round_id = ?1",
                        [round_id],
                        |row| {
                            Ok(TerritoryAuctionRoundRow {
                                round_id: row.get(0)?,
                                final_end: row.get(1)?,
                                settled: row.get::<_, i64>(2)? != 0,
                            })
                        },
                    )
                    .optional()?)
            })
            .await
    }

    pub async fn auction_bids(
        &self,
        round_id: i64,
    ) -> Result<Vec<TerritoryAuctionBidRow>, DbError> {
        self.db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT round_id, zone_id, guild_id, amount, bid_time, legacy, occupier
                     FROM territory_auction_bid WHERE round_id = ?1
                     ORDER BY zone_id, occupier DESC, amount DESC, bid_time, guild_id",
                )?;
                let rows = statement.query_map([round_id], |row| {
                    Ok(TerritoryAuctionBidRow {
                        round_id: row.get(0)?,
                        zone_id: row.get(1)?,
                        guild_id: row.get(2)?,
                        amount: row.get(3)?,
                        bid_time: row.get(4)?,
                        legacy: row.get::<_, i64>(5)? != 0,
                        occupier: row.get::<_, i64>(6)? != 0,
                    })
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(Into::into)
            })
            .await
    }

    /// Marks the round settled. With `Some(selected)`, every non-occupant bid from a
    /// guild outside the selection is refunded to its original treasury and deleted.
    /// Occupant escrow and selected bids are kept. A settled or missing round yields
    /// no refunds (settled rounds are idempotent; missing rounds are rejected).
    pub async fn settle_auction_round(
        &self,
        round_id: i64,
        selected: Option<Vec<i64>>,
        now: i64,
    ) -> Result<Vec<i64>, DbError> {
        self.db
            .write(move |conn| {
                let _ = now;
                let settled: Option<i64> = conn
                    .query_row(
                        "SELECT settled FROM territory_auction_round WHERE round_id = ?1",
                        [round_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                let Some(settled) = settled else {
                    return Err(DbError::Rejected);
                };
                if settled != 0 {
                    return Ok(Vec::new());
                }
                conn.execute(
                    "UPDATE territory_auction_round SET settled = 1 WHERE round_id = ?1",
                    [round_id],
                )?;

                let Some(selected) = selected else {
                    return Ok(Vec::new());
                };
                let keep: HashSet<i64> = selected.into_iter().collect();
                let refunds: Vec<(i32, i64, i64, i64)> = {
                    let mut statement = conn.prepare(
                        "SELECT zone_id, guild_id, amount, legacy FROM territory_auction_bid
                         WHERE round_id = ?1 AND occupier = 0 ORDER BY zone_id, guild_id",
                    )?;
                    let rows = statement.query_map([round_id], |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                    })?;
                    rows.collect::<rusqlite::Result<Vec<_>>>()?
                };
                let mut changed = Vec::new();
                for (zone_id, guild_id, amount, legacy) in refunds {
                    if keep.contains(&guild_id) {
                        continue;
                    }
                    if legacy != 0 {
                        conn.execute(
                            "UPDATE guild SET materials = materials + ?1 WHERE id = ?2",
                            (amount, guild_id),
                        )?;
                    } else {
                        conn.execute(
                            "UPDATE guild SET auction_materials = auction_materials + ?1
                             WHERE id = ?2",
                            (amount, guild_id),
                        )?;
                    }
                    conn.execute(
                        "DELETE FROM territory_auction_bid
                         WHERE round_id = ?1 AND zone_id = ?2 AND guild_id = ?3",
                        (round_id, zone_id, guild_id),
                    )?;
                    if !changed.contains(&guild_id) {
                        changed.push(guild_id);
                    }
                }
                Ok(changed)
            })
            .await
    }

    /// Unsettled rounds whose bidding window has closed, for the world tick.
    #[allow(clippy::too_many_arguments)]
    pub async fn set_auto_bid(
        &self,
        round_id: i64,
        guild_id: i64,
        zone_id: i32,
        initial_bid: i64,
        max_bid: i64,
        style: i32,
        state: i32,
        next_bid: i64,
        creator: i64,
    ) -> Result<(), DbError> {
        if round_id <= 0
            || guild_id <= 0
            || zone_id <= 0
            || initial_bid <= 0
            || max_bid < initial_bid
            || !(1..=3).contains(&style)
            || !(0..=2).contains(&state)
            || creator <= 0
        {
            return Err(DbError::Rejected);
        }
        self.db
            .write(move |conn| {
                let round: Option<(i64, i64)> = conn
                    .query_row(
                        "SELECT final_end, settled FROM territory_auction_round WHERE round_id = ?1",
                        [round_id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?;
                if round.is_none_or(|(_, settled)| settled != 0) {
                    return Err(DbError::Rejected);
                }
                conn.execute(
                    "INSERT INTO territory_auction_auto(
                        round_id, guild_id, zone_id, initial_bid, max_bid, style, state, next_bid, creator
                     ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                     ON CONFLICT(round_id, guild_id) DO UPDATE SET
                        zone_id = excluded.zone_id, initial_bid = excluded.initial_bid,
                        max_bid = excluded.max_bid, style = excluded.style,
                        state = excluded.state, next_bid = excluded.next_bid, creator = excluded.creator",
                    (round_id, guild_id, zone_id, initial_bid, max_bid, style, state, next_bid, creator),
                )?;
                Ok(())
            })
            .await
    }

    pub async fn auto_bid(
        &self,
        round_id: i64,
        guild_id: i64,
    ) -> Result<Option<TerritoryAutoBidRow>, DbError> {
        self.db
            .read(move |conn| {
                Ok(conn
                    .query_row(
                        "SELECT round_id, guild_id, zone_id, initial_bid, max_bid, style, state, next_bid, creator
                         FROM territory_auction_auto WHERE round_id = ?1 AND guild_id = ?2",
                        (round_id, guild_id),
                        |row| Ok(TerritoryAutoBidRow {
                            round_id: row.get(0)?,
                            guild_id: row.get(1)?,
                            zone_id: row.get(2)?,
                            initial_bid: row.get(3)?,
                            max_bid: row.get(4)?,
                            style: row.get(5)?,
                            state: row.get(6)?,
                            next_bid: row.get(7)?,
                            creator: row.get(8)?,
                        }),
                    )
                    .optional()?)
            })
            .await
    }

    pub async fn due_auto_bids(&self, now: i64) -> Result<Vec<TerritoryAutoBidRow>, DbError> {
        self.db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT a.round_id, a.guild_id, a.zone_id, a.initial_bid, a.max_bid,
                            a.style, a.state, a.next_bid, a.creator
                     FROM territory_auction_auto a
                     JOIN territory_auction_round r ON r.round_id = a.round_id
                     WHERE a.state = 1 AND a.next_bid <= ?1 AND r.settled = 0 AND r.final_end > ?1
                     ORDER BY a.next_bid, a.round_id, a.guild_id",
                )?;
                let rows = statement.query_map([now], |row| {
                    Ok(TerritoryAutoBidRow {
                        round_id: row.get(0)?,
                        guild_id: row.get(1)?,
                        zone_id: row.get(2)?,
                        initial_bid: row.get(3)?,
                        max_bid: row.get(4)?,
                        style: row.get(5)?,
                        state: row.get(6)?,
                        next_bid: row.get(7)?,
                        creator: row.get(8)?,
                    })
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(Into::into)
            })
            .await
    }

    pub async fn active_auction_rounds(
        &self,
        now: i64,
    ) -> Result<Vec<TerritoryAuctionRoundRow>, DbError> {
        self.db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT round_id, final_end, settled FROM territory_auction_round
                     WHERE settled = 0 AND final_end <= ?1 ORDER BY round_id",
                )?;
                let rows = statement.query_map([now], |row| {
                    Ok(TerritoryAuctionRoundRow {
                        round_id: row.get(0)?,
                        final_end: row.get(1)?,
                        settled: row.get::<_, i64>(2)? != 0,
                    })
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(Into::into)
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DbConfig, GuildStore, NewRole, RoleStore, Spawn};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static NEXT: AtomicU64 = AtomicU64::new(1);

    async fn fixture(guild_count: usize) -> (PathBuf, Arc<Db>, Vec<i64>) {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "ro3-territory-auction-{}-{nanos}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let db = Arc::new(Db::open(DbConfig::new(dir.join("territory.db"))).unwrap());
        let roles = RoleStore::new(db.clone(), 8);
        let guilds = GuildStore::new(db.clone());
        let mut ids = Vec::new();
        for index in 0..guild_count {
            let role_name = format!("TerritoryHero{index}");
            let role = roles
                .create(NewRole {
                    account: "territory",
                    area: 1,
                    name: &role_name,
                    sex: 1,
                    career: 1000,
                    hair: 0,
                    spawn: Spawn::default(),
                })
                .await
                .unwrap();
            let guild_id = guilds
                .create(
                    role.id,
                    format!("AuctionGuild{index}"),
                    1000,
                    10,
                    100,
                    String::new(),
                    vec![index as u8 + 1],
                    100,
                )
                .await
                .unwrap();
            ids.push(guild_id);
        }
        (dir, db, ids)
    }

    async fn fund(db: &Db, guild_id: i64, materials: i64, auction_materials: i64) {
        db.write(move |conn| {
            conn.execute(
                "UPDATE guild SET materials = ?1, auction_materials = ?2 WHERE id = ?3",
                (materials, auction_materials, guild_id),
            )?;
            Ok(())
        })
        .await
        .unwrap();
    }

    fn reward_payload(exp: i64) -> TerritoryRewardPayload {
        TerritoryRewardPayload {
            level: 1,
            exp,
            job_level: 1,
            job_exp: 0,
            items: Vec::new(),
            currency: Vec::new(),
            delta_version: 1,
            rewards: HashMap::new(),
            granted_exp: exp,
            granted_job_exp: 0,
        }
    }

    #[tokio::test]
    async fn ownership_updates_are_atomic_and_survive_reopen() {
        let dir = std::env::temp_dir().join(format!(
            "ro3-territory-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let db = Arc::new(Db::open(DbConfig::new(dir.join("territory.db"))).unwrap());
        let store = TerritoryStore::new(db.clone());
        store
            .set_owners(vec![(1, 10), (2, 10), (3, 20)], 100)
            .await
            .unwrap();
        store.set_owners(vec![(2, 30), (3, 0)], 200).await.unwrap();
        assert_eq!(
            store.owners().await.unwrap(),
            vec![
                TerritoryOwnerRow {
                    zone_id: 1,
                    guild_id: 10,
                    changed: 100
                },
                TerritoryOwnerRow {
                    zone_id: 2,
                    guild_id: 30,
                    changed: 200
                },
            ]
        );
        assert_eq!(store.guild_owners(10).await.unwrap()[0].zone_id, 1);
        assert!(store
            .set_owners(vec![(4, 40), (-1, 50)], 300)
            .await
            .is_err());
        assert!(store.guild_owners(40).await.unwrap().is_empty());
        drop(store);
        drop(db);
        let db = Arc::new(Db::open(DbConfig::new(dir.join("territory.db"))).unwrap());
        assert_eq!(TerritoryStore::new(db).owners().await.unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn open_round_is_idempotent_and_seeds_occupant_bids() {
        let (dir, db, guilds) = fixture(2).await;
        let store = TerritoryStore::new(db.clone());
        let occupant = guilds[0];
        store
            .open_auction_round(1, 1_000, vec![(10, 2, occupant), (20, 2, 0)])
            .await
            .unwrap();
        // Reopening must not replace the committed round or its zone seat pools.
        store
            .open_auction_round(1, 1, vec![(30, 9, guilds[1])])
            .await
            .unwrap();

        assert_eq!(
            store.auction_round(1).await.unwrap(),
            Some(TerritoryAuctionRoundRow {
                round_id: 1,
                final_end: 1_000,
                settled: false,
            })
        );
        assert_eq!(
            store.auction_bids(1).await.unwrap(),
            vec![TerritoryAuctionBidRow {
                round_id: 1,
                zone_id: 10,
                guild_id: occupant,
                amount: 0,
                bid_time: 0,
                legacy: false,
                occupier: true,
            }]
        );

        assert!(store
            .open_auction_round(2, 1_000, vec![(10, 0, 0)])
            .await
            .is_err());
        assert!(store.auction_round(2).await.unwrap().is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn bid_escrows_the_delta_and_checks_the_observed_amount() {
        let (dir, db, guilds) = fixture(2).await;
        let store = TerritoryStore::new(db.clone());
        let first = guilds[0];
        let second = guilds[1];
        fund(&db, first, 1_000, 500).await;
        fund(&db, second, 1_000, 0).await;
        store
            .open_auction_round(1, 1_000, vec![(10, 2, 0)])
            .await
            .unwrap();

        let changed = store
            .place_auction_bid(1, 10, first, 100, 0, 10, 100, false)
            .await
            .unwrap();
        assert_eq!(changed, vec![first]);
        assert_eq!(store.guild_treasury(first).await.unwrap(), (1_000, 400));

        let changed = store
            .place_auction_bid(1, 10, first, 150, 100, 11, 150, false)
            .await
            .unwrap();
        assert_eq!(changed, vec![first]);
        assert_eq!(store.guild_treasury(first).await.unwrap(), (1_000, 350));

        // Stale observed amount: the rebid is rejected without touching escrow.
        assert!(store
            .place_auction_bid(1, 10, first, 200, 100, 12, 150, false)
            .await
            .is_err());
        assert_eq!(store.guild_treasury(first).await.unwrap(), (1_000, 350));

        // Minimum bid and amount-below-current are rejected.
        assert!(store
            .place_auction_bid(1, 10, first, 160, 150, 12, 200, false)
            .await
            .is_err());
        assert!(store
            .place_auction_bid(1, 10, first, 100, 150, 12, 100, false)
            .await
            .is_err());

        let changed = store
            .place_auction_bid(1, 10, second, 200, 0, 13, 100, true)
            .await
            .unwrap();
        assert_eq!(changed, vec![second]);
        assert_eq!(store.guild_treasury(second).await.unwrap(), (800, 0));

        // A legacy bid may not mutate an auction-materials bid for the same seat.
        assert!(store
            .place_auction_bid(1, 10, second, 300, 200, 14, 100, false)
            .await
            .is_err());

        let bids = store.auction_bids(1).await.unwrap();
        assert_eq!(bids.len(), 2);
        assert_eq!(
            (bids[0].guild_id, bids[0].amount, bids[0].legacy),
            (second, 200, true)
        );
        assert_eq!(
            (bids[1].guild_id, bids[1].amount, bids[1].legacy),
            (first, 150, false)
        );

        // Missing guilds are rejected.
        assert!(store
            .place_auction_bid(1, 10, 999_999, 100, 0, 14, 100, false)
            .await
            .is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn insufficient_funds_rejects_without_partial_commit() {
        let (dir, db, guilds) = fixture(1).await;
        let store = TerritoryStore::new(db.clone());
        let guild = guilds[0];
        fund(&db, guild, 0, 150).await;
        store
            .open_auction_round(1, 1_000, vec![(10, 2, 0)])
            .await
            .unwrap();

        store
            .place_auction_bid(1, 10, guild, 100, 0, 10, 100, false)
            .await
            .unwrap();
        assert_eq!(store.guild_treasury(guild).await.unwrap(), (0, 50));

        // The 100 delta is unaffordable; neither the old bid nor its escrow changes.
        assert!(store
            .place_auction_bid(1, 10, guild, 200, 100, 11, 100, false)
            .await
            .is_err());
        assert_eq!(store.guild_treasury(guild).await.unwrap(), (0, 50));
        let bids = store.auction_bids(1).await.unwrap();
        assert_eq!(bids.len(), 1);
        assert_eq!(bids[0].amount, 100);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_guild_may_bid_in_only_one_zone_per_round() {
        let (dir, db, guilds) = fixture(1).await;
        let store = TerritoryStore::new(db.clone());
        let guild = guilds[0];
        fund(&db, guild, 0, 1_000).await;
        store
            .open_auction_round(1, 1_000, vec![(10, 2, 0), (20, 2, 0)])
            .await
            .unwrap();

        store
            .place_auction_bid(1, 10, guild, 100, 0, 10, 100, false)
            .await
            .unwrap();
        assert!(store
            .place_auction_bid(1, 20, guild, 100, 0, 11, 100, false)
            .await
            .is_err());

        let bids = store.auction_bids(1).await.unwrap();
        assert_eq!(bids.len(), 1);
        assert_eq!((bids[0].zone_id, bids[0].amount), (10, 100));
        assert_eq!(store.guild_treasury(guild).await.unwrap(), (0, 900));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn seat_eviction_refunds_each_bid_to_its_original_treasury() {
        let (dir, db, guilds) = fixture(4).await;
        let store = TerritoryStore::new(db.clone());
        let (zero, one, two, three) = (guilds[0], guilds[1], guilds[2], guilds[3]);
        fund(&db, zero, 1_000, 0).await;
        fund(&db, one, 0, 1_000).await;
        fund(&db, two, 0, 1_000).await;
        fund(&db, three, 0, 1_000).await;
        store
            .open_auction_round(1, 1_000, vec![(10, 2, 0)])
            .await
            .unwrap();

        store
            .place_auction_bid(1, 10, zero, 100, 0, 10, 100, true)
            .await
            .unwrap();
        store
            .place_auction_bid(1, 10, one, 200, 0, 11, 100, false)
            .await
            .unwrap();
        let changed = store
            .place_auction_bid(1, 10, two, 300, 0, 12, 100, false)
            .await
            .unwrap();
        assert_eq!(changed, vec![two, zero]);
        assert_eq!(store.guild_treasury(zero).await.unwrap(), (1_000, 0));
        assert_eq!(store.guild_treasury(one).await.unwrap(), (0, 800));
        assert_eq!(store.guild_treasury(two).await.unwrap(), (0, 700));

        let changed = store
            .place_auction_bid(1, 10, three, 400, 0, 13, 100, false)
            .await
            .unwrap();
        assert_eq!(changed, vec![three, one]);
        assert_eq!(store.guild_treasury(zero).await.unwrap(), (1_000, 0));
        assert_eq!(store.guild_treasury(one).await.unwrap(), (0, 1_000));
        assert_eq!(store.guild_treasury(two).await.unwrap(), (0, 700));
        assert_eq!(store.guild_treasury(three).await.unwrap(), (0, 600));

        let bids = store.auction_bids(1).await.unwrap();
        assert_eq!(
            bids.iter()
                .map(|bid| (bid.guild_id, bid.amount))
                .collect::<Vec<_>>(),
            vec![(three, 400), (two, 300)]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn settlement_refunds_only_unselected_non_occupant_bids() {
        let (dir, db, guilds) = fixture(5).await;
        let store = TerritoryStore::new(db.clone());
        let occupant = guilds[0];
        let (first, second, third, fourth) = (guilds[1], guilds[2], guilds[3], guilds[4]);
        for guild in [first, second, third, fourth] {
            fund(&db, guild, 0, 1_000).await;
        }
        store
            .open_auction_round(1, 1_000, vec![(10, 5, occupant)])
            .await
            .unwrap();
        for (guild, amount, at) in [
            (first, 100, 10),
            (second, 200, 11),
            (third, 300, 12),
            (fourth, 400, 13),
        ] {
            store
                .place_auction_bid(1, 10, guild, amount, 0, at, 100, false)
                .await
                .unwrap();
        }
        assert_eq!(store.guild_treasury(third).await.unwrap(), (0, 700));
        assert_eq!(store.guild_treasury(fourth).await.unwrap(), (0, 600));

        let refunded = store
            .settle_auction_round(1, Some(vec![first, second]), 2_000)
            .await
            .unwrap();
        assert_eq!(refunded, vec![third, fourth]);
        assert_eq!(store.guild_treasury(first).await.unwrap(), (0, 900));
        assert_eq!(store.guild_treasury(second).await.unwrap(), (0, 800));
        assert_eq!(store.guild_treasury(third).await.unwrap(), (0, 1_000));
        assert_eq!(store.guild_treasury(fourth).await.unwrap(), (0, 1_000));
        assert!(store.auction_round(1).await.unwrap().unwrap().settled);
        let remaining = store.auction_bids(1).await.unwrap();
        assert_eq!(
            remaining.iter().map(|bid| bid.guild_id).collect::<Vec<_>>(),
            vec![occupant, second, first]
        );

        // A settled round never refunds twice.
        assert!(store
            .settle_auction_round(1, Some(vec![first]), 3_000)
            .await
            .unwrap()
            .is_empty());
        assert_eq!(store.guild_treasury(third).await.unwrap(), (0, 1_000));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn settlement_without_selection_only_marks_the_round() {
        let (dir, db, guilds) = fixture(1).await;
        let store = TerritoryStore::new(db.clone());
        let guild = guilds[0];
        fund(&db, guild, 0, 1_000).await;
        store
            .open_auction_round(1, 1_000, vec![(10, 2, 0)])
            .await
            .unwrap();
        store
            .place_auction_bid(1, 10, guild, 100, 0, 10, 100, false)
            .await
            .unwrap();

        assert!(store
            .settle_auction_round(1, None, 2_000)
            .await
            .unwrap()
            .is_empty());
        assert!(store.auction_round(1).await.unwrap().unwrap().settled);
        assert_eq!(store.guild_treasury(guild).await.unwrap(), (0, 900));
        assert_eq!(store.auction_bids(1).await.unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn active_rounds_lists_due_unsettled_rounds() {
        let (dir, db, _) = fixture(0).await;
        let store = TerritoryStore::new(db.clone());
        store.open_auction_round(1, 100, Vec::new()).await.unwrap();
        store.open_auction_round(2, 200, Vec::new()).await.unwrap();
        store.open_auction_round(3, 50, Vec::new()).await.unwrap();

        assert_eq!(
            store
                .active_auction_rounds(100)
                .await
                .unwrap()
                .into_iter()
                .map(|round| round.round_id)
                .collect::<Vec<_>>(),
            vec![1, 3]
        );
        assert!(store.active_auction_rounds(49).await.unwrap().is_empty());

        store.settle_auction_round(3, None, 100).await.unwrap();
        assert_eq!(
            store
                .active_auction_rounds(100)
                .await
                .unwrap()
                .into_iter()
                .map(|round| round.round_id)
                .collect::<Vec<_>>(),
            vec![1]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn auto_bid_plans_are_persistent_and_only_due_active_plans_run() {
        let (dir, db, guilds) = fixture(2).await;
        let store = TerritoryStore::new(db.clone());
        store
            .open_auction_round(1, 1_000, vec![(10, 1, 0)])
            .await
            .unwrap();
        store
            .set_auto_bid(1, guilds[0], 10, 100, 500, 2, 1, 50, guilds[0])
            .await
            .unwrap();
        assert!(store.due_auto_bids(49).await.unwrap().is_empty());
        let due = store.due_auto_bids(50).await.unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].max_bid, 500);
        assert_eq!(
            store.auto_bid(1, guilds[0]).await.unwrap().unwrap().style,
            2
        );
        store
            .set_auto_bid(1, guilds[0], 10, 100, 500, 2, 2, 60, guilds[0])
            .await
            .unwrap();
        assert!(store.due_auto_bids(100).await.unwrap().is_empty());
        assert!(store
            .set_auto_bid(1, guilds[1], 10, 100, 500, 9, 1, 50, guilds[1])
            .await
            .is_err());
        drop(store);
        drop(db);
        let db = Arc::new(Db::open(DbConfig::new(dir.join("territory.db"))).unwrap());
        assert_eq!(
            TerritoryStore::new(db)
                .auto_bid(1, guilds[0])
                .await
                .unwrap()
                .unwrap()
                .state,
            2
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn territory_queue_persists_positions_and_cancellation() {
        let (dir, db, _) = fixture(1).await;
        let store = TerritoryStore::new(db.clone());
        let row = store
            .enqueue_territory(10, 2, 20222, [1.0, 2.0, 3.0], 100)
            .await
            .unwrap();
        assert_eq!(row.zone_id, 2);
        assert_eq!(store.territory_queue_zone(2).await.unwrap()[0].role_id, 10);
        store
            .update_territory_queue_times(10, 103, 101)
            .await
            .unwrap();
        let row = store.territory_queue(10).await.unwrap().unwrap();
        assert_eq!((row.enter_at, row.away_since), (103, 101));
        assert!(store.remove_territory_queue(10).await.unwrap());
        assert!(!store.remove_territory_queue(10).await.unwrap());
        assert!(store.territory_queue_zone(2).await.unwrap().is_empty());
        drop(store);
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn timeout_settlement_without_winner_keeps_incumbent_and_stores_rewards() {
        let (dir, db, guilds) = fixture(1).await;
        let role = GuildStore::new(db.clone())
            .get(guilds[0])
            .await
            .unwrap()
            .unwrap()
            .leader_id;
        let store = TerritoryStore::new(db.clone());
        store.set_owners(vec![(2, 10)], 100).await.unwrap();
        let payload = TerritoryRewardPayload {
            level: 1,
            exp: 0,
            job_level: 1,
            job_exp: 0,
            items: Vec::new(),
            currency: vec![(7, 2)],
            delta_version: 1,
            rewards: [(7, 2)].into(),
            granted_exp: 0,
            granted_job_exp: 0,
        };
        store
            .settle_with_rewards(2, 9_002, None, vec![(role, payload)], 200)
            .await
            .unwrap();
        assert_eq!(store.owners().await.unwrap()[0].guild_id, 10);
        let pending = store.pending_territory_rewards(role).await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!((pending[0].zone_id, pending[0].instance_id), (2, 9_002));
        drop(store);
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn territory_reward_outbox_commits_once_with_progress_and_bag() {
        let (dir, db, guilds) = fixture(1).await;
        let role = GuildStore::new(db.clone())
            .get(guilds[0])
            .await
            .unwrap()
            .unwrap()
            .leader_id;
        let store = TerritoryStore::new(db.clone());
        let payload = TerritoryRewardPayload {
            level: 2,
            exp: 10,
            job_level: 3,
            job_exp: 20,
            items: vec![crate::roles::ItemRow {
                guid: 1,
                entry: 501,
                stack: 2,
                pack: 1,
                sort: 1,
                expire_tm: 0,
                is_locked: false,
                bind_type: 0,
                bind_expire: 0,
                grid: 0,
                attrs: Default::default(),
                enchantments: Default::default(),
            }],
            currency: vec![(7, 5)],
            delta_version: 1,
            rewards: [(7, 5)].into(),
            granted_exp: 0,
            granted_job_exp: 0,
        };
        store
            .capture_with_rewards(2, 9_002, 10, vec![(role, payload.clone())], 100)
            .await
            .unwrap();
        assert_eq!(
            store.pending_territory_rewards(role).await.unwrap().len(),
            1
        );
        let roles = RoleStore::new(db.clone(), 6);
        roles
            .save_territory_reward(2, 9_002, role, payload.clone())
            .await
            .unwrap();
        assert!(store
            .pending_territory_rewards(role)
            .await
            .unwrap()
            .is_empty());
        let stored = roles.get(role).await.unwrap().unwrap();
        assert_eq!(
            (stored.level, stored.exp, stored.job_level, stored.job_exp),
            (2, 10, 3, 20)
        );
        assert_eq!(roles.load_items(role).await.unwrap(), payload.items);
        assert_eq!(roles.load_currency(role).await.unwrap(), payload.currency);
        assert!(roles
            .save_territory_reward(2, 9_002, role, payload.clone())
            .await
            .is_err());
        assert_eq!(roles.load_items(role).await.unwrap(), payload.items);
        drop(store);
        drop(roles);
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn reward_settlement_preserves_instances_and_blocks_claim_replays() {
        let (dir, db, guilds) = fixture(1).await;
        let role = GuildStore::new(db.clone())
            .get(guilds[0])
            .await
            .unwrap()
            .unwrap()
            .leader_id;
        let store = TerritoryStore::new(db.clone());
        store
            .settle_with_rewards(2, 100, None, vec![(role, reward_payload(10))], 100)
            .await
            .unwrap();
        // Replaying before a claim keeps the original roll and creation time.
        store
            .settle_with_rewards(2, 100, None, vec![(role, reward_payload(999))], 200)
            .await
            .unwrap();
        // A later instance in the same zone adds an entitlement instead of replacing it.
        store
            .settle_with_rewards(2, 101, None, vec![(role, reward_payload(20))], 300)
            .await
            .unwrap();
        let pending = store.pending_territory_rewards(role).await.unwrap();
        assert_eq!(
            pending
                .iter()
                .map(|row| (row.zone_id, row.instance_id, row.created))
                .collect::<Vec<_>>(),
            vec![(2, 100, 100), (2, 101, 300)]
        );
        assert_eq!(
            serde_json::from_slice::<TerritoryRewardPayload>(&pending[0].payload)
                .unwrap()
                .exp,
            10
        );

        let roles = RoleStore::new(db.clone(), 6);
        roles
            .save_territory_reward(2, 100, role, reward_payload(10))
            .await
            .unwrap();
        store
            .settle_with_rewards(2, 100, None, vec![(role, reward_payload(999))], 400)
            .await
            .unwrap();
        let pending = store.pending_territory_rewards(role).await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].instance_id, 101);
        assert_eq!(roles.get(role).await.unwrap().unwrap().exp, 10);

        roles
            .save_territory_reward(2, 101, role, reward_payload(20))
            .await
            .unwrap();
        assert!(store
            .pending_territory_rewards(role)
            .await
            .unwrap()
            .is_empty());
        assert_eq!(roles.get(role).await.unwrap().unwrap().exp, 20);
        assert!(roles
            .save_territory_reward(2, 101, role, reward_payload(20))
            .await
            .is_err());
        assert!(store
            .settle_with_rewards(3, 100, None, vec![(role, reward_payload(30))], 500)
            .await
            .is_err());

        drop(store);
        drop(roles);
        drop(db);
        let db = Arc::new(Db::open(DbConfig::new(dir.join("territory.db"))).unwrap());
        let store = TerritoryStore::new(db.clone());
        store
            .settle_with_rewards(2, 100, None, vec![(role, reward_payload(999))], 600)
            .await
            .unwrap();
        assert!(store
            .pending_territory_rewards(role)
            .await
            .unwrap()
            .is_empty());
        let retained: i32 = db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM territory_reward
                     WHERE zone_id = 2 AND instance_id = 100 AND role_id = ?1 AND claimed = 1",
                    [role],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(retained, 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn v52_migration_preserves_legacy_unclaimed_rewards_with_distinct_ids() {
        let (dir, db, guilds) = fixture(1).await;
        let role = GuildStore::new(db.clone())
            .get(guilds[0])
            .await
            .unwrap()
            .unwrap()
            .leader_id;
        let payload = reward_payload(10);
        let bytes = serde_json::to_vec(&payload).unwrap();
        let expected_bytes = bytes.clone();
        db.write(move |conn| {
            conn.execute_batch(
                "DROP TABLE territory_reward;
                 CREATE TABLE territory_reward(
                     instance_id INTEGER NOT NULL,
                     role_id INTEGER NOT NULL,
                     payload BLOB NOT NULL,
                     created INTEGER NOT NULL,
                     PRIMARY KEY(instance_id, role_id)
                 );
                 PRAGMA user_version = 51;",
            )?;
            conn.execute(
                "INSERT INTO territory_reward(instance_id, role_id, payload, created)
                 VALUES(2, ?1, ?2, 123)",
                rusqlite::params![role, bytes],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        drop(db);

        let db = Arc::new(Db::open(DbConfig::new(dir.join("territory.db"))).unwrap());
        let store = TerritoryStore::new(db.clone());
        let pending = store.pending_territory_rewards(role).await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!((pending[0].zone_id, pending[0].instance_id), (2, -2));
        assert_eq!(pending[0].payload, expected_bytes);
        assert_eq!(pending[0].created, 123);
        // The migrated synthetic instance ID remains claimable.
        RoleStore::new(db.clone(), 6)
            .save_territory_reward(2, -2, role, payload)
            .await
            .unwrap();
        assert!(store
            .pending_territory_rewards(role)
            .await
            .unwrap()
            .is_empty());
        let retained: i32 = db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT claimed FROM territory_reward
                     WHERE zone_id = 2 AND instance_id = -2 AND role_id = ?1",
                    [role],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(retained, 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn treasury_survives_reopen() {
        let (dir, db, guilds) = fixture(1).await;
        let guild = guilds[0];
        fund(&db, guild, 123, 456).await;
        {
            let store = TerritoryStore::new(db.clone());
            assert_eq!(store.guild_treasury(guild).await.unwrap(), (123, 456));
            assert!(store.guild_treasury(999_999).await.is_err());
        }
        drop(db);

        let db = Arc::new(Db::open(DbConfig::new(dir.join("territory.db"))).unwrap());
        let store = TerritoryStore::new(db.clone());
        assert_eq!(store.guild_treasury(guild).await.unwrap(), (123, 456));
        drop(store);
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }
}

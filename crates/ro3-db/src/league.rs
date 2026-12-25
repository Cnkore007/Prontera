//! Durable guild league registration, brackets, results, standings and reward obligations.
//!
//! Schema v37-v39 remains owned by `crate::migrate`.  The tables below are an
//! additive league slice and are created lazily by this store because this change
//! is intentionally restricted to this file.  `LEAGUE_SCHEMA_SQL` is the canonical
//! definition for a future `db/lib.rs` migration.

use std::sync::Arc;

use rusqlite::OptionalExtension;
use sha2::Digest;

use crate::{Db, DbError};

pub const LEAGUE_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS guild_league_match_result(
    tournament_index INTEGER NOT NULL,
    round INTEGER NOT NULL,
    pair_order INTEGER NOT NULL,
    blue_guild_id INTEGER NOT NULL,
    red_guild_id INTEGER NOT NULL,
    blue_score INTEGER NOT NULL CHECK(blue_score >= 0),
    red_score INTEGER NOT NULL CHECK(red_score >= 0),
    outcome INTEGER NOT NULL CHECK(outcome IN (0, 1, 2)),
    ended INTEGER NOT NULL,
    PRIMARY KEY(tournament_index, round, pair_order)
);
CREATE INDEX IF NOT EXISTS guild_league_match_result_guild
    ON guild_league_match_result(tournament_index, blue_guild_id, red_guild_id);

CREATE TABLE IF NOT EXISTS guild_league_round(
    tournament_index INTEGER NOT NULL,
    tier INTEGER NOT NULL,
    group_order INTEGER NOT NULL,
    round INTEGER NOT NULL,
    status INTEGER NOT NULL CHECK(status IN (1, 2)),
    settled_at INTEGER NOT NULL,
    PRIMARY KEY(tournament_index, tier, group_order, round)
);

CREATE TABLE IF NOT EXISTS guild_league_standing(
    tournament_index INTEGER NOT NULL,
    guild_id INTEGER NOT NULL,
    wins INTEGER NOT NULL CHECK(wins >= 0),
    losses INTEGER NOT NULL CHECK(losses >= 0),
    draws INTEGER NOT NULL CHECK(draws >= 0),
    score_for INTEGER NOT NULL CHECK(score_for >= 0),
    score_against INTEGER NOT NULL CHECK(score_against >= 0),
    rank_points INTEGER NOT NULL CHECK(rank_points >= 0),
    rank INTEGER NOT NULL CHECK(rank > 0),
    PRIMARY KEY(tournament_index, guild_id),
    UNIQUE(tournament_index, rank)
);

CREATE TABLE IF NOT EXISTS guild_league_reward(
    tournament_index INTEGER NOT NULL,
    source_key TEXT NOT NULL,
    recipient_role_id INTEGER NOT NULL,
    award_group INTEGER NOT NULL,
    mail_template_id INTEGER NOT NULL,
    payload BLOB NOT NULL,
    status INTEGER NOT NULL CHECK(status IN (0, 1)),
    attempts INTEGER NOT NULL DEFAULT 0 CHECK(attempts >= 0),
    last_error TEXT,
    delivered_at INTEGER,
    mail_id TEXT,
    PRIMARY KEY(tournament_index, source_key)
);
CREATE INDEX IF NOT EXISTS guild_league_reward_pending
    ON guild_league_reward(tournament_index, status, source_key);
"#;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuildLeagueEntryRow {
    pub tournament_index: i64,
    pub guild_id: i64,
    pub strength: i64,
    pub rank: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuildLeaguePairRow {
    pub tournament_index: i64,
    pub tier: i64,
    pub group_order: i64,
    pub pair_order: i64,
    pub blue_guild_id: i64,
    pub red_guild_id: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuildLeagueOutcomeRow {
    pub tournament_index: i64,
    pub round: i64,
    pub pair_order: i64,
    pub winner_guild_id: i64,
    pub loser_guild_id: i64,
    pub ended: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuildLeagueMatchOutcome {
    Blue,
    Red,
    Draw,
}

impl GuildLeagueMatchOutcome {
    pub const fn as_i32(self) -> i32 {
        match self {
            Self::Blue => 0,
            Self::Red => 1,
            Self::Draw => 2,
        }
    }

    fn from_i32(value: i32) -> Result<Self, DbError> {
        match value {
            0 => Ok(Self::Blue),
            1 => Ok(Self::Red),
            2 => Ok(Self::Draw),
            _ => Err(DbError::Rejected),
        }
    }
}

/// The only score rule implemented here is comparison of the two supplied
/// scores.  `Timeout` preserves the already-shipped zero-score blue-winner
/// fallback; it is deliberately distinct from a scored 0:0 draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuildLeagueMatchFinish {
    Scored { blue_score: i64, red_score: i64 },
    Timeout,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuildLeagueResolvedMatch {
    pub tournament_index: i64,
    pub round: i64,
    pub pair_order: i64,
    pub blue_guild_id: i64,
    pub red_guild_id: i64,
    pub blue_score: i64,
    pub red_score: i64,
    pub outcome: GuildLeagueMatchOutcome,
    pub ended: i64,
}

pub fn resolve_league_match(
    tournament_index: i64,
    round: i64,
    pair_order: i64,
    blue_guild_id: i64,
    red_guild_id: i64,
    finish: GuildLeagueMatchFinish,
    ended: i64,
) -> Result<GuildLeagueResolvedMatch, DbError> {
    if tournament_index <= 0
        || round <= 0
        || pair_order <= 0
        || blue_guild_id <= 0
        || red_guild_id <= 0
        || blue_guild_id == red_guild_id
        || ended < 0
    {
        return Err(DbError::Rejected);
    }
    let (blue_score, red_score, outcome) = match finish {
        GuildLeagueMatchFinish::Scored {
            blue_score,
            red_score,
        } => {
            if blue_score < 0 || red_score < 0 {
                return Err(DbError::Rejected);
            }
            let outcome = if blue_score > red_score {
                GuildLeagueMatchOutcome::Blue
            } else if red_score > blue_score {
                GuildLeagueMatchOutcome::Red
            } else {
                GuildLeagueMatchOutcome::Draw
            };
            (blue_score, red_score, outcome)
        }
        GuildLeagueMatchFinish::Timeout => (0, 0, GuildLeagueMatchOutcome::Blue),
    };
    Ok(GuildLeagueResolvedMatch {
        tournament_index,
        round,
        pair_order,
        blue_guild_id,
        red_guild_id,
        blue_score,
        red_score,
        outcome,
        ended,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuildLeagueSettlement {
    Committed,
    Replay,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuildLeagueRoundStatus {
    Settled,
    BlockedDraw,
}

impl GuildLeagueRoundStatus {
    pub const fn as_i32(self) -> i32 {
        match self {
            Self::Settled => 1,
            Self::BlockedDraw => 2,
        }
    }

    fn from_i32(value: i32) -> Result<Self, DbError> {
        match value {
            1 => Ok(Self::Settled),
            2 => Ok(Self::BlockedDraw),
            _ => Err(DbError::Rejected),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuildLeagueRoundSettlement {
    Committed,
    Replay,
    Incomplete,
    BlockedDraw,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuildLeagueMatchResultRow {
    pub tournament_index: i64,
    pub round: i64,
    pub pair_order: i64,
    pub blue_guild_id: i64,
    pub red_guild_id: i64,
    pub blue_score: i64,
    pub red_score: i64,
    pub outcome: GuildLeagueMatchOutcome,
    pub ended: i64,
}

impl From<GuildLeagueResolvedMatch> for GuildLeagueMatchResultRow {
    fn from(value: GuildLeagueResolvedMatch) -> Self {
        Self {
            tournament_index: value.tournament_index,
            round: value.round,
            pair_order: value.pair_order,
            blue_guild_id: value.blue_guild_id,
            red_guild_id: value.red_guild_id,
            blue_score: value.blue_score,
            red_score: value.red_score,
            outcome: value.outcome,
            ended: value.ended,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuildLeagueStandingRow {
    pub tournament_index: i64,
    pub guild_id: i64,
    pub wins: i64,
    pub losses: i64,
    pub draws: i64,
    pub score_for: i64,
    pub score_against: i64,
    pub rank_points: i64,
    pub rank: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuildLeagueRewardStatus {
    Pending,
    Delivered,
}

impl GuildLeagueRewardStatus {
    pub const fn as_i32(self) -> i32 {
        match self {
            Self::Pending => 0,
            Self::Delivered => 1,
        }
    }

    fn from_i32(value: i32) -> Result<Self, DbError> {
        match value {
            0 => Ok(Self::Pending),
            1 => Ok(Self::Delivered),
            _ => Err(DbError::Rejected),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuildLeagueRewardRow {
    pub tournament_index: i64,
    pub source_key: String,
    pub recipient_role_id: i64,
    pub award_group: i64,
    pub mail_template_id: i64,
    pub payload: Vec<u8>,
    pub status: GuildLeagueRewardStatus,
    pub attempts: i64,
    pub last_error: Option<String>,
    pub delivered_at: Option<i64>,
    pub mail_id: Option<String>,
}

#[derive(Clone)]
pub struct GuildLeagueStore {
    db: Arc<Db>,
}

impl GuildLeagueStore {
    pub fn new(db: Arc<Db>) -> Self {
        Self { db }
    }

    pub async fn match_schedules(&self) -> Result<Vec<(i64, i64, i64, i64, i64, i64)>, DbError> {
        self.db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT tournament_index, round, pair_order, tier, group_order, end_time
                     FROM guild_league_match WHERE settled = 0
                     ORDER BY tournament_index, round, pair_order LIMIT 200",
                )?;
                let rows = statement.query_map([], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, i64>(4)?,
                        row.get::<_, i64>(5)?,
                    ))
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(Into::into)
            })
            .await
    }

    async fn ensure_schema(&self) -> Result<(), DbError> {
        self.db
            .write(|conn| {
                conn.execute_batch(LEAGUE_SCHEMA_SQL)?;
                Ok(())
            })
            .await
    }

    /// Registers a tournament once. Existing entries make the call a no-op.
    pub async fn register(
        &self,
        tournament_index: i64,
        mut guilds: Vec<(i64, i64)>,
    ) -> Result<(), DbError> {
        guilds.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        self.db
            .write(move |conn| {
                conn.execute_batch(LEAGUE_SCHEMA_SQL)?;
                let exists: bool = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM guild_league_entry WHERE tournament_index = ?1)",
                    [tournament_index],
                    |row| row.get(0),
                )?;
                if exists {
                    return Ok(());
                }
                for (index, (guild_id, strength)) in guilds.into_iter().enumerate() {
                    if guild_id <= 0 {
                        return Err(DbError::Rejected);
                    }
                    conn.execute(
                        "INSERT INTO guild_league_entry(tournament_index, guild_id, strength, rank)
                         VALUES(?1, ?2, ?3, ?4)",
                        (tournament_index, guild_id, strength, index as i64 + 1),
                    )?;
                }
                Ok(())
            })
            .await
    }

    pub async fn register_pairs(
        &self,
        tournament_index: i64,
        pairs: Vec<(i64, i64, i64, i64, i64)>,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                conn.execute_batch(LEAGUE_SCHEMA_SQL)?;
                let exists: bool = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM guild_league_pair WHERE tournament_index = ?1)",
                    [tournament_index],
                    |row| row.get(0),
                )?;
                if exists {
                    return Ok(());
                }
                for (tier, group_order, pair_order, blue, red) in pairs {
                    if blue <= 0 || red <= 0 || blue == red {
                        return Err(DbError::Rejected);
                    }
                    conn.execute(
                        "INSERT INTO guild_league_pair(
                            tournament_index, tier, group_order, pair_order, blue_guild_id, red_guild_id
                         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
                        (tournament_index, tier, group_order, pair_order, blue, red),
                    )?;
                }
                Ok(())
            })
            .await
    }

    pub async fn pairs(&self, tournament_index: i64) -> Result<Vec<GuildLeaguePairRow>, DbError> {
        self.ensure_schema().await?;
        self.db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT tournament_index, tier, group_order, pair_order, blue_guild_id, red_guild_id
                     FROM guild_league_pair WHERE tournament_index = ?1
                     ORDER BY tier, group_order, pair_order",
                )?;
                let rows = statement.query_map([tournament_index], |row| {
                    Ok(GuildLeaguePairRow {
                        tournament_index: row.get(0)?,
                        tier: row.get(1)?,
                        group_order: row.get(2)?,
                        pair_order: row.get(3)?,
                        blue_guild_id: row.get(4)?,
                        red_guild_id: row.get(5)?,
                    })
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
            })
            .await
    }

    /// Legacy decisive-only settlement retained for the currently wired runtime.
    pub async fn settle_match(
        &self,
        tournament_index: i64,
        round: i64,
        pair_order: i64,
        winner_guild_id: i64,
        loser_guild_id: i64,
        now: i64,
    ) -> Result<bool, DbError> {
        self.db
            .write(move |conn| {
                conn.execute_batch(LEAGUE_SCHEMA_SQL)?;
                let changed = conn.execute(
                    "INSERT OR IGNORE INTO guild_league_outcome(
                        tournament_index, round, pair_order, winner_guild_id, loser_guild_id, ended
                     ) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
                    (
                        tournament_index,
                        round,
                        pair_order,
                        winner_guild_id,
                        loser_guild_id,
                        now,
                    ),
                )?;
                Ok(changed == 1)
            })
            .await
    }

    /// Persists a scored result and, for decisive matches, the compatible v39
    /// outcome used by the existing bracket runtime. A draw is recorded only in
    /// the additive result table because v39 has no draw representation.
    #[allow(clippy::too_many_arguments)]
    pub async fn settle_scored_match(
        &self,
        tournament_index: i64,
        round: i64,
        pair_order: i64,
        blue_guild_id: i64,
        red_guild_id: i64,
        finish: GuildLeagueMatchFinish,
        now: i64,
    ) -> Result<GuildLeagueSettlement, DbError> {
        let resolved = resolve_league_match(
            tournament_index,
            round,
            pair_order,
            blue_guild_id,
            red_guild_id,
            finish,
            now,
        )?;
        self.db
            .write(move |conn| {
                conn.execute_batch(LEAGUE_SCHEMA_SQL)?;
                let registered: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM guild_league_entry
                     WHERE tournament_index = ?1 AND guild_id IN (?2, ?3)",
                    (tournament_index, blue_guild_id, red_guild_id),
                    |row| row.get(0),
                )?;
                if registered != 2 {
                    return Err(DbError::Rejected);
                }

                let existing = select_match_result(conn, tournament_index, round, pair_order)?;
                if let Some(existing) = existing {
                    if same_match_semantics(&existing, &resolved) {
                        return Ok(GuildLeagueSettlement::Replay);
                    }
                    return Err(DbError::Rejected);
                }

                let old = select_outcome(conn, tournament_index, round, pair_order)?;
                match (resolved.outcome, old) {
                    (GuildLeagueMatchOutcome::Draw, Some(_)) => return Err(DbError::Rejected),
                    (GuildLeagueMatchOutcome::Blue | GuildLeagueMatchOutcome::Red, Some(old))
                        if old.0 != resolved.winner_guild_id()
                            || old.1 != resolved.loser_guild_id() =>
                    {
                        return Err(DbError::Rejected);
                    }
                    _ => {}
                }

                if resolved.outcome != GuildLeagueMatchOutcome::Draw && old.is_none() {
                    conn.execute(
                        "INSERT INTO guild_league_outcome(
                            tournament_index, round, pair_order, winner_guild_id, loser_guild_id, ended
                         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
                        (
                            tournament_index,
                            round,
                            pair_order,
                            resolved.winner_guild_id(),
                            resolved.loser_guild_id(),
                            resolved.ended,
                        ),
                    )?;
                }
                conn.execute(
                    "INSERT INTO guild_league_match_result(
                        tournament_index, round, pair_order, blue_guild_id, red_guild_id,
                        blue_score, red_score, outcome, ended
                     ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    (
                        tournament_index,
                        round,
                        pair_order,
                        resolved.blue_guild_id,
                        resolved.red_guild_id,
                        resolved.blue_score,
                        resolved.red_score,
                        resolved.outcome.as_i32(),
                        resolved.ended,
                    ),
                )?;
                Ok(GuildLeagueSettlement::Committed)
            })
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn settle_scored_match_with_auction(
        &self,
        tournament_index: i64,
        round: i64,
        pair_order: i64,
        blue_guild_id: i64,
        red_guild_id: i64,
        finish: GuildLeagueMatchFinish,
        tier: i64,
        participants: Vec<crate::dungeon_auction::GuildLeagueParticipantInput>,
        now: i64,
    ) -> Result<GuildLeagueSettlement, DbError> {
        let resolved = resolve_league_match(
            tournament_index,
            round,
            pair_order,
            blue_guild_id,
            red_guild_id,
            finish,
            now,
        )?;
        self.db
            .write(move |conn| {
                conn.execute_batch(LEAGUE_SCHEMA_SQL)?;
                let registered: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM guild_league_entry
                     WHERE tournament_index = ?1 AND guild_id IN (?2, ?3)",
                    (tournament_index, blue_guild_id, red_guild_id),
                    |row| row.get(0),
                )?;
                if registered != 2 || tier <= 0 {
                    return Err(DbError::Rejected);
                }
                let registered_pair: Option<i64> = conn
                    .query_row(
                        "SELECT group_order FROM guild_league_pair
                         WHERE tournament_index = ?1 AND tier = ?2 AND pair_order = ?3
                           AND blue_guild_id = ?4 AND red_guild_id = ?5",
                        (tournament_index, tier, pair_order, blue_guild_id, red_guild_id),
                        |row| row.get(0),
                    )
                    .optional()?;
                let Some(group_order) = registered_pair else {
                    return Err(DbError::Rejected);
                };
                let existing = select_match_result(conn, tournament_index, round, pair_order)?;
                if let Some(existing) = existing {
                    if same_match_semantics(&existing, &resolved) {
                        return Ok(GuildLeagueSettlement::Replay);
                    }
                    return Err(DbError::Rejected);
                }
                let old = select_outcome(conn, tournament_index, round, pair_order)?;
                match (resolved.outcome, old) {
                    (GuildLeagueMatchOutcome::Draw, Some(_)) => return Err(DbError::Rejected),
                    (GuildLeagueMatchOutcome::Blue | GuildLeagueMatchOutcome::Red, Some(old))
                        if old.0 != resolved.winner_guild_id() || old.1 != resolved.loser_guild_id() =>
                    {
                        return Err(DbError::Rejected);
                    }
                    _ => {}
                }
                if resolved.outcome != GuildLeagueMatchOutcome::Draw && old.is_none() {
                    conn.execute(
                        "INSERT INTO guild_league_outcome(
                            tournament_index, round, pair_order, winner_guild_id, loser_guild_id, ended
                         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
                        (tournament_index, round, pair_order, resolved.winner_guild_id(),
                            resolved.loser_guild_id(), resolved.ended),
                    )?;
                }
                conn.execute(
                    "INSERT INTO guild_league_match_result(
                        tournament_index, round, pair_order, blue_guild_id, red_guild_id,
                        blue_score, red_score, outcome, ended
                     ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    (tournament_index, round, pair_order, resolved.blue_guild_id,
                        resolved.red_guild_id, resolved.blue_score, resolved.red_score,
                        resolved.outcome.as_i32(), resolved.ended),
                )?;
                conn.execute(
                    "INSERT OR IGNORE INTO guild_league_match(
                        tournament_index, round, pair_order, tier, group_order,
                        blue_guild_id, red_guild_id, end_time, settled
                     ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0)",
                    (tournament_index, round, pair_order, tier, group_order,
                        blue_guild_id, red_guild_id, now),
                )?;
                let stored: (i64, i64, i64, i64) = conn.query_row(
                    "SELECT tier, group_order, blue_guild_id, red_guild_id
                     FROM guild_league_match
                     WHERE tournament_index = ?1 AND round = ?2 AND pair_order = ?3",
                    (tournament_index, round, pair_order),
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )?;
                if stored != (tier, group_order, blue_guild_id, red_guild_id) {
                    return Err(DbError::Rejected);
                }
                crate::dungeon_auction::enqueue_guild_league_auction_in(
                    conn, tournament_index, round, pair_order, blue_guild_id, red_guild_id,
                    resolved.blue_score, resolved.red_score, tier, resolved.ended, &participants,
                )?;
                Ok(GuildLeagueSettlement::Committed)
            })
            .await
    }

    pub async fn due_guild_league_matches(
        &self,
        now: i64,
    ) -> Result<Vec<(i64, i64, i64)>, DbError> {
        self.db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT tournament_index, round, pair_order FROM guild_league_match
                     WHERE settled = 0 AND end_time <= ?1
                     ORDER BY tournament_index, round, pair_order LIMIT 100",
                )?;
                let rows = statement.query_map([now], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(Into::into)
            })
            .await
    }

    pub async fn outcomes(
        &self,
        tournament_index: i64,
    ) -> Result<Vec<GuildLeagueOutcomeRow>, DbError> {
        self.ensure_schema().await?;
        self.db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT tournament_index, round, pair_order, winner_guild_id, loser_guild_id, ended
                     FROM guild_league_outcome WHERE tournament_index = ?1
                     ORDER BY round, pair_order",
                )?;
                let rows = statement.query_map([tournament_index], |row| {
                    Ok(GuildLeagueOutcomeRow {
                        tournament_index: row.get(0)?,
                        round: row.get(1)?,
                        pair_order: row.get(2)?,
                        winner_guild_id: row.get(3)?,
                        loser_guild_id: row.get(4)?,
                        ended: row.get(5)?,
                    })
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
            })
            .await
    }

    pub async fn match_results(
        &self,
        tournament_index: i64,
    ) -> Result<Vec<GuildLeagueMatchResultRow>, DbError> {
        self.ensure_schema().await?;
        self.db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT tournament_index, round, pair_order, blue_guild_id, red_guild_id,
                            blue_score, red_score, outcome, ended
                     FROM guild_league_match_result WHERE tournament_index = ?1
                     ORDER BY round, pair_order",
                )?;
                let rows = statement.query_map([tournament_index], |row| {
                    Ok(GuildLeagueMatchResultRow {
                        tournament_index: row.get(0)?,
                        round: row.get(1)?,
                        pair_order: row.get(2)?,
                        blue_guild_id: row.get(3)?,
                        red_guild_id: row.get(4)?,
                        blue_score: row.get(5)?,
                        red_score: row.get(6)?,
                        outcome: GuildLeagueMatchOutcome::from_i32(row.get(7)?)
                            .map_err(|_| rusqlite::Error::InvalidQuery)?,
                        ended: row.get(8)?,
                    })
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(Into::into)
            })
            .await
    }

    pub async fn history_for_guild(
        &self,
        tournament_index: i64,
        guild_id: i64,
    ) -> Result<Vec<GuildLeagueMatchResultRow>, DbError> {
        self.ensure_schema().await?;
        self.db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT tournament_index, round, pair_order, blue_guild_id, red_guild_id,
                            blue_score, red_score, outcome, ended
                     FROM guild_league_match_result
                     WHERE tournament_index = ?1 AND (blue_guild_id = ?2 OR red_guild_id = ?2)
                     ORDER BY ended, round, pair_order",
                )?;
                let rows = statement.query_map((tournament_index, guild_id), |row| {
                    Ok(GuildLeagueMatchResultRow {
                        tournament_index: row.get(0)?,
                        round: row.get(1)?,
                        pair_order: row.get(2)?,
                        blue_guild_id: row.get(3)?,
                        red_guild_id: row.get(4)?,
                        blue_score: row.get(5)?,
                        red_score: row.get(6)?,
                        outcome: GuildLeagueMatchOutcome::from_i32(row.get(7)?)
                            .map_err(|_| rusqlite::Error::InvalidQuery)?,
                        ended: row.get(8)?,
                    })
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(Into::into)
            })
            .await
    }

    /// Settles a round only after every supplied pair has a persisted result.
    /// The caller supplies the round's pairs, so bracket derivation remains in
    /// the world layer and no new bracket rule is introduced here.
    pub async fn settle_round(
        &self,
        tournament_index: i64,
        tier: i64,
        group_order: i64,
        round: i64,
        pairs: Vec<(i64, i64, i64)>,
        now: i64,
    ) -> Result<GuildLeagueRoundSettlement, DbError> {
        if tournament_index <= 0
            || tier <= 0
            || group_order <= 0
            || round <= 0
            || pairs.is_empty()
            || now < 0
        {
            return Err(DbError::Rejected);
        }
        let mut seen = std::collections::HashSet::new();
        for (pair_order, blue, red) in &pairs {
            if *pair_order <= 0 || *blue <= 0 || *red <= 0 || *blue == *red {
                return Err(DbError::Rejected);
            }
            if !seen.insert(*pair_order) {
                return Err(DbError::Rejected);
            }
        }
        self.db
            .write(move |conn| {
                conn.execute_batch(LEAGUE_SCHEMA_SQL)?;
                let existing =
                    select_round_status(conn, tournament_index, tier, group_order, round)?;

                let mut blocked = false;
                for (pair_order, blue, red) in pairs {
                    let Some(result) =
                        select_match_result(conn, tournament_index, round, pair_order)?
                    else {
                        return Ok(GuildLeagueRoundSettlement::Incomplete);
                    };
                    if result.blue_guild_id != blue || result.red_guild_id != red {
                        return Err(DbError::Rejected);
                    }
                    blocked |= result.outcome == GuildLeagueMatchOutcome::Draw;
                }
                let status = if blocked {
                    GuildLeagueRoundStatus::BlockedDraw
                } else {
                    GuildLeagueRoundStatus::Settled
                };
                match existing {
                    Some(existing) if existing != status => return Err(DbError::Rejected),
                    Some(GuildLeagueRoundStatus::Settled) => {
                        return Ok(GuildLeagueRoundSettlement::Replay);
                    }
                    Some(GuildLeagueRoundStatus::BlockedDraw) => {
                        return Ok(GuildLeagueRoundSettlement::BlockedDraw);
                    }
                    None => {}
                }
                conn.execute(
                    "INSERT INTO guild_league_round(
                        tournament_index, tier, group_order, round, status, settled_at
                     ) VALUES(?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(tournament_index, tier, group_order, round) DO UPDATE SET
                        status=excluded.status, settled_at=excluded.settled_at",
                    (
                        tournament_index,
                        tier,
                        group_order,
                        round,
                        status.as_i32(),
                        now,
                    ),
                )?;
                if blocked {
                    Ok(GuildLeagueRoundSettlement::BlockedDraw)
                } else {
                    Ok(GuildLeagueRoundSettlement::Committed)
                }
            })
            .await
    }

    pub async fn round_status(
        &self,
        tournament_index: i64,
        tier: i64,
        group_order: i64,
        round: i64,
    ) -> Result<Option<GuildLeagueRoundStatus>, DbError> {
        self.ensure_schema().await?;
        self.db
            .read(move |conn| select_round_status(conn, tournament_index, tier, group_order, round))
            .await
    }

    /// Replaces a projected standing snapshot. Equal snapshots are a no-op,
    /// which makes re-running projection after a settlement replay idempotent.
    pub async fn replace_standings(
        &self,
        tournament_index: i64,
        mut rows: Vec<GuildLeagueStandingRow>,
    ) -> Result<bool, DbError> {
        if tournament_index <= 0 {
            return Err(DbError::Rejected);
        }
        rows.sort_by_key(|row| (row.rank, row.guild_id));
        let mut guilds = std::collections::HashSet::new();
        let mut ranks = std::collections::HashSet::new();
        for row in &rows {
            if row.tournament_index != tournament_index
                || row.guild_id <= 0
                || row.rank <= 0
                || row.wins < 0
                || row.losses < 0
                || row.draws < 0
                || row.score_for < 0
                || row.score_against < 0
                || row.rank_points < 0
                || !guilds.insert(row.guild_id)
                || !ranks.insert(row.rank)
            {
                return Err(DbError::Rejected);
            }
        }
        self.db
            .write(move |conn| {
                conn.execute_batch(LEAGUE_SCHEMA_SQL)?;
                let existing = select_standings(conn, tournament_index)?;
                if existing == rows {
                    return Ok(false);
                }
                conn.execute(
                    "DELETE FROM guild_league_standing WHERE tournament_index = ?1",
                    [tournament_index],
                )?;
                for row in rows {
                    conn.execute(
                        "INSERT INTO guild_league_standing(
                            tournament_index, guild_id, wins, losses, draws, score_for,
                            score_against, rank_points, rank
                         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                        (
                            row.tournament_index,
                            row.guild_id,
                            row.wins,
                            row.losses,
                            row.draws,
                            row.score_for,
                            row.score_against,
                            row.rank_points,
                            row.rank,
                        ),
                    )?;
                }
                Ok(true)
            })
            .await
    }

    pub async fn standings(
        &self,
        tournament_index: i64,
    ) -> Result<Vec<GuildLeagueStandingRow>, DbError> {
        self.ensure_schema().await?;
        self.db
            .read(move |conn| select_standings(conn, tournament_index))
            .await
    }

    /// Persists a reward obligation before any external mail/award callback.
    /// Repeating the same source key and semantics is a no-op; changing the
    /// semantics under an existing key is rejected.
    pub async fn enqueue_reward(&self, row: GuildLeagueRewardRow) -> Result<bool, DbError> {
        validate_reward(&row)?;
        self.db
            .write(move |conn| {
                conn.execute_batch(LEAGUE_SCHEMA_SQL)?;
                if let Some(existing) = select_reward(conn, row.tournament_index, &row.source_key)?
                {
                    if same_reward_semantics(&existing, &row) {
                        return Ok(false);
                    }
                    return Err(DbError::Rejected);
                }
                conn.execute(
                    "INSERT INTO guild_league_reward(
                        tournament_index, source_key, recipient_role_id, award_group,
                        mail_template_id, payload, status, attempts, last_error,
                        delivered_at, mail_id
                     ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, NULL, NULL, NULL)",
                    (
                        row.tournament_index,
                        row.source_key,
                        row.recipient_role_id,
                        row.award_group,
                        row.mail_template_id,
                        row.payload,
                        GuildLeagueRewardStatus::Pending.as_i32(),
                    ),
                )?;
                Ok(true)
            })
            .await
    }

    pub async fn pending_rewards(
        &self,
        tournament_index: i64,
    ) -> Result<Vec<GuildLeagueRewardRow>, DbError> {
        self.ensure_schema().await?;
        self.db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT tournament_index, source_key, recipient_role_id, award_group,
                            mail_template_id, payload, status, attempts, last_error,
                            delivered_at, mail_id
                     FROM guild_league_reward
                     WHERE tournament_index = ?1 AND status = 0
                     ORDER BY source_key",
                )?;
                let rows = statement.query_map([tournament_index], reward_from_row)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(Into::into)
            })
            .await
    }

    pub async fn reward(
        &self,
        tournament_index: i64,
        source_key: &str,
    ) -> Result<Option<GuildLeagueRewardRow>, DbError> {
        self.ensure_schema().await?;
        let source_key = source_key.to_owned();
        self.db
            .read(move |conn| select_reward(conn, tournament_index, &source_key))
            .await
    }

    pub async fn record_reward_failure(
        &self,
        tournament_index: i64,
        source_key: &str,
        error: &str,
    ) -> Result<bool, DbError> {
        let source_key = source_key.to_owned();
        let error = error.chars().take(1024).collect::<String>();
        self.db
            .write(move |conn| {
                conn.execute_batch(LEAGUE_SCHEMA_SQL)?;
                let changed = conn.execute(
                    "UPDATE guild_league_reward
                     SET attempts = attempts + 1, last_error = ?3
                     WHERE tournament_index = ?1 AND source_key = ?2 AND status = 0",
                    (tournament_index, source_key, error),
                )?;
                Ok(changed == 1)
            })
            .await
    }

    /// Marks a reward delivered and appends its economy receipt in the same
    /// writer transaction. A replay with the same mail id is a no-op.
    pub async fn mark_reward_delivered(
        &self,
        tournament_index: i64,
        source_key: &str,
        mail_id: &str,
        now: i64,
    ) -> Result<bool, DbError> {
        if tournament_index <= 0 || source_key.is_empty() || mail_id.is_empty() || now < 0 {
            return Err(DbError::Rejected);
        }
        let source_key = source_key.to_owned();
        let mail_id = mail_id.to_owned();
        self.db
            .write(move |conn| {
                conn.execute_batch(LEAGUE_SCHEMA_SQL)?;
                let Some(row) = select_reward(conn, tournament_index, &source_key)? else {
                    return Err(DbError::Rejected);
                };
                match row.status {
                    GuildLeagueRewardStatus::Delivered => {
                        if row.mail_id.as_deref() == Some(mail_id.as_str()) {
                            return Ok(false);
                        }
                        return Err(DbError::Rejected);
                    }
                    GuildLeagueRewardStatus::Pending => {}
                }
                conn.execute(
                    "UPDATE guild_league_reward
                     SET status = 1, delivered_at = ?3, mail_id = ?4, last_error = NULL
                     WHERE tournament_index = ?1 AND source_key = ?2",
                    (tournament_index, &source_key, now, &mail_id),
                )?;

                let operation_id = format!("guild-league-reward:{tournament_index}:{source_key}");
                let economy_source_key =
                    format!("guild-league-reward:{tournament_index}:{source_key}");
                let intent_hash = hex::encode(sha2::Sha256::digest(&row.payload));
                crate::economy::append_economy_receipt_in(
                    conn,
                    &crate::economy::EconomyCommit {
                        operation_id,
                        actor_account: "system".into(),
                        actor_role: row.recipient_role_id,
                        command_kind: "guild-league.reward-mail".into(),
                        request_fingerprint: source_key.clone(),
                        source_key: economy_source_key,
                        intent_hash,
                        intent_payload: row.payload,
                        outcome: mail_id.as_bytes().to_vec(),
                        child_receipts: Vec::new(),
                        before_revisions: String::new(),
                        after_revisions: String::new(),
                        leg_count: 1,
                        effective_utc_ms: now.saturating_mul(1000),
                    },
                )?;
                Ok(true)
            })
            .await
    }

    pub async fn entries(
        &self,
        tournament_index: i64,
    ) -> Result<Vec<GuildLeagueEntryRow>, DbError> {
        self.ensure_schema().await?;
        self.db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT tournament_index, guild_id, strength, rank FROM guild_league_entry
                     WHERE tournament_index = ?1 ORDER BY rank, guild_id",
                )?;
                let rows = statement.query_map([tournament_index], |row| {
                    Ok(GuildLeagueEntryRow {
                        tournament_index: row.get(0)?,
                        guild_id: row.get(1)?,
                        strength: row.get(2)?,
                        rank: row.get(3)?,
                    })
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(Into::into)
            })
            .await
    }
}

impl GuildLeagueResolvedMatch {
    pub fn winner_guild_id(&self) -> i64 {
        match self.outcome {
            GuildLeagueMatchOutcome::Blue => self.blue_guild_id,
            GuildLeagueMatchOutcome::Red => self.red_guild_id,
            GuildLeagueMatchOutcome::Draw => 0,
        }
    }

    pub fn loser_guild_id(&self) -> i64 {
        match self.outcome {
            GuildLeagueMatchOutcome::Blue => self.red_guild_id,
            GuildLeagueMatchOutcome::Red => self.blue_guild_id,
            GuildLeagueMatchOutcome::Draw => 0,
        }
    }
}

fn same_match_semantics(
    left: &GuildLeagueMatchResultRow,
    right: &GuildLeagueResolvedMatch,
) -> bool {
    left.tournament_index == right.tournament_index
        && left.round == right.round
        && left.pair_order == right.pair_order
        && left.blue_guild_id == right.blue_guild_id
        && left.red_guild_id == right.red_guild_id
        && left.blue_score == right.blue_score
        && left.red_score == right.red_score
        && left.outcome == right.outcome
}

fn select_outcome(
    conn: &rusqlite::Connection,
    tournament_index: i64,
    round: i64,
    pair_order: i64,
) -> Result<Option<(i64, i64, i64)>, DbError> {
    let result = conn.query_row(
        "SELECT winner_guild_id, loser_guild_id, ended FROM guild_league_outcome
             WHERE tournament_index = ?1 AND round = ?2 AND pair_order = ?3",
        (tournament_index, round, pair_order),
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    );
    match result {
        Ok(value) => Ok(Some(value)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(other) => Err(other.into()),
    }
}

fn select_match_result(
    conn: &rusqlite::Connection,
    tournament_index: i64,
    round: i64,
    pair_order: i64,
) -> Result<Option<GuildLeagueMatchResultRow>, DbError> {
    let result = conn.query_row(
        "SELECT tournament_index, round, pair_order, blue_guild_id, red_guild_id,
                blue_score, red_score, outcome, ended
         FROM guild_league_match_result
         WHERE tournament_index = ?1 AND round = ?2 AND pair_order = ?3",
        (tournament_index, round, pair_order),
        |row| {
            Ok(GuildLeagueMatchResultRow {
                tournament_index: row.get(0)?,
                round: row.get(1)?,
                pair_order: row.get(2)?,
                blue_guild_id: row.get(3)?,
                red_guild_id: row.get(4)?,
                blue_score: row.get(5)?,
                red_score: row.get(6)?,
                outcome: GuildLeagueMatchOutcome::from_i32(row.get(7)?)
                    .map_err(|_| rusqlite::Error::InvalidQuery)?,
                ended: row.get(8)?,
            })
        },
    );
    match result {
        Ok(value) => Ok(Some(value)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(other) => Err(other.into()),
    }
}

fn select_round_status(
    conn: &rusqlite::Connection,
    tournament_index: i64,
    tier: i64,
    group_order: i64,
    round: i64,
) -> Result<Option<GuildLeagueRoundStatus>, DbError> {
    let result = conn.query_row(
        "SELECT status FROM guild_league_round
         WHERE tournament_index = ?1 AND tier = ?2 AND group_order = ?3 AND round = ?4",
        (tournament_index, tier, group_order, round),
        |row| {
            GuildLeagueRoundStatus::from_i32(row.get(0)?).map_err(|_| rusqlite::Error::InvalidQuery)
        },
    );
    match result {
        Ok(value) => Ok(Some(value)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(other) => Err(other.into()),
    }
}

fn select_standings(
    conn: &rusqlite::Connection,
    tournament_index: i64,
) -> Result<Vec<GuildLeagueStandingRow>, DbError> {
    let mut statement = conn.prepare(
        "SELECT tournament_index, guild_id, wins, losses, draws, score_for,
                score_against, rank_points, rank
         FROM guild_league_standing WHERE tournament_index = ?1
         ORDER BY rank, guild_id",
    )?;
    let rows = statement.query_map([tournament_index], |row| {
        Ok(GuildLeagueStandingRow {
            tournament_index: row.get(0)?,
            guild_id: row.get(1)?,
            wins: row.get(2)?,
            losses: row.get(3)?,
            draws: row.get(4)?,
            score_for: row.get(5)?,
            score_against: row.get(6)?,
            rank_points: row.get(7)?,
            rank: row.get(8)?,
        })
    })?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
}

fn validate_reward(row: &GuildLeagueRewardRow) -> Result<(), DbError> {
    if row.tournament_index <= 0
        || row.source_key.is_empty()
        || row.source_key.len() > 256
        || row.recipient_role_id <= 0
        || row.award_group <= 0
        || row.mail_template_id <= 0
    {
        return Err(DbError::Rejected);
    }
    Ok(())
}

fn same_reward_semantics(existing: &GuildLeagueRewardRow, incoming: &GuildLeagueRewardRow) -> bool {
    existing.tournament_index == incoming.tournament_index
        && existing.source_key == incoming.source_key
        && existing.recipient_role_id == incoming.recipient_role_id
        && existing.award_group == incoming.award_group
        && existing.mail_template_id == incoming.mail_template_id
        && existing.payload == incoming.payload
}

fn reward_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<GuildLeagueRewardRow> {
    Ok(GuildLeagueRewardRow {
        tournament_index: row.get(0)?,
        source_key: row.get(1)?,
        recipient_role_id: row.get(2)?,
        award_group: row.get(3)?,
        mail_template_id: row.get(4)?,
        payload: row.get(5)?,
        status: GuildLeagueRewardStatus::from_i32(row.get(6)?)
            .map_err(|_| rusqlite::Error::InvalidQuery)?,
        attempts: row.get(7)?,
        last_error: row.get(8)?,
        delivered_at: row.get(9)?,
        mail_id: row.get(10)?,
    })
}

fn select_reward(
    conn: &rusqlite::Connection,
    tournament_index: i64,
    source_key: &str,
) -> Result<Option<GuildLeagueRewardRow>, DbError> {
    let result = conn.query_row(
        "SELECT tournament_index, source_key, recipient_role_id, award_group,
                mail_template_id, payload, status, attempts, last_error, delivered_at, mail_id
         FROM guild_league_reward WHERE tournament_index = ?1 AND source_key = ?2",
        (tournament_index, source_key),
        reward_from_row,
    );
    match result {
        Ok(value) => Ok(Some(value)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(other) => Err(other.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DbConfig;

    fn test_dir(label: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "ro3-league-db-{}-{}-{}",
            label,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    fn open(label: &str) -> (std::path::PathBuf, Arc<Db>, GuildLeagueStore) {
        let dir = test_dir(label);
        let db = Arc::new(Db::open(DbConfig::new(dir.join("league.db"))).unwrap());
        let store = GuildLeagueStore::new(db.clone());
        (dir, db, store)
    }

    fn reward(tournament: i64, source_key: &str) -> GuildLeagueRewardRow {
        GuildLeagueRewardRow {
            tournament_index: tournament,
            source_key: source_key.into(),
            recipient_role_id: 100,
            award_group: 9001,
            mail_template_id: 1001,
            payload: br#"{"rank":1}"#.to_vec(),
            status: GuildLeagueRewardStatus::Pending,
            attempts: 0,
            last_error: None,
            delivered_at: None,
            mail_id: None,
        }
    }

    #[tokio::test]
    async fn registration_is_ranked_and_idempotent() {
        let (dir, _db, store) = open("register");
        store
            .register(1, vec![(10, 100), (20, 300), (30, 200)])
            .await
            .unwrap();
        store.register(1, vec![(40, 400)]).await.unwrap();
        let entries = store.entries(1).await.unwrap();
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.guild_id)
                .collect::<Vec<_>>(),
            vec![20, 30, 10]
        );
        assert_eq!(
            entries.iter().map(|entry| entry.rank).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        store
            .register_pairs(1, vec![(1, 1, 1, 20, 30), (1, 1, 2, 10, 20)])
            .await
            .unwrap();
        store
            .register_pairs(1, vec![(1, 1, 1, 30, 10)])
            .await
            .unwrap();
        assert_eq!(store.pairs(1).await.unwrap().len(), 2);
        assert!(store.settle_match(1, 1, 1, 20, 30, 100).await.unwrap());
        assert!(!store.settle_match(1, 1, 1, 30, 20, 100).await.unwrap());
        assert_eq!(store.outcomes(1).await.unwrap()[0].winner_guild_id, 20);
        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn scored_results_cover_wins_draw_timeout_and_conflicting_replay() {
        let (dir, _db, store) = open("scores");
        store
            .register(1, (1..=8).map(|guild| (guild, 100)).collect())
            .await
            .unwrap();
        assert_eq!(
            store
                .settle_scored_match(
                    1,
                    1,
                    1,
                    1,
                    2,
                    GuildLeagueMatchFinish::Scored {
                        blue_score: 12,
                        red_score: 7,
                    },
                    100,
                )
                .await
                .unwrap(),
            GuildLeagueSettlement::Committed
        );
        assert_eq!(
            store
                .settle_scored_match(
                    1,
                    1,
                    2,
                    3,
                    4,
                    GuildLeagueMatchFinish::Scored {
                        blue_score: 2,
                        red_score: 5,
                    },
                    101,
                )
                .await
                .unwrap(),
            GuildLeagueSettlement::Committed
        );
        assert_eq!(
            store
                .settle_scored_match(
                    1,
                    1,
                    3,
                    5,
                    6,
                    GuildLeagueMatchFinish::Scored {
                        blue_score: 4,
                        red_score: 4,
                    },
                    102,
                )
                .await
                .unwrap(),
            GuildLeagueSettlement::Committed
        );
        assert_eq!(
            store
                .settle_scored_match(1, 1, 4, 7, 8, GuildLeagueMatchFinish::Timeout, 103)
                .await
                .unwrap(),
            GuildLeagueSettlement::Committed
        );
        let results = store.match_results(1).await.unwrap();
        assert_eq!(results[0].outcome, GuildLeagueMatchOutcome::Blue);
        assert_eq!(results[1].outcome, GuildLeagueMatchOutcome::Red);
        assert_eq!(results[2].outcome, GuildLeagueMatchOutcome::Draw);
        assert_eq!(results[3].outcome, GuildLeagueMatchOutcome::Blue);
        assert_eq!((results[3].blue_score, results[3].red_score), (0, 0));
        assert_eq!(store.outcomes(1).await.unwrap().len(), 3);
        assert_eq!(
            store
                .settle_scored_match(
                    1,
                    1,
                    1,
                    1,
                    2,
                    GuildLeagueMatchFinish::Scored {
                        blue_score: 12,
                        red_score: 7,
                    },
                    999,
                )
                .await
                .unwrap(),
            GuildLeagueSettlement::Replay
        );
        assert!(store
            .settle_scored_match(
                1,
                1,
                1,
                1,
                2,
                GuildLeagueMatchFinish::Scored {
                    blue_score: 13,
                    red_score: 7,
                },
                100,
            )
            .await
            .is_err());
        assert_eq!(store.match_results(1).await.unwrap()[0].blue_score, 12);
        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn round_settlement_waits_for_results_and_blocks_draws() {
        let (dir, _db, store) = open("rounds");
        store
            .register(1, (1..=8).map(|guild| (guild, 100)).collect())
            .await
            .unwrap();
        let pairs = vec![(1, 1, 2), (2, 3, 4)];
        store
            .settle_scored_match(
                1,
                1,
                1,
                1,
                2,
                GuildLeagueMatchFinish::Scored {
                    blue_score: 1,
                    red_score: 0,
                },
                100,
            )
            .await
            .unwrap();
        assert_eq!(
            store
                .settle_round(1, 1, 1, 1, pairs.clone(), 101)
                .await
                .unwrap(),
            GuildLeagueRoundSettlement::Incomplete
        );
        store
            .settle_scored_match(
                1,
                1,
                2,
                3,
                4,
                GuildLeagueMatchFinish::Scored {
                    blue_score: 0,
                    red_score: 1,
                },
                100,
            )
            .await
            .unwrap();
        assert_eq!(
            store
                .settle_round(1, 1, 1, 1, pairs.clone(), 101)
                .await
                .unwrap(),
            GuildLeagueRoundSettlement::Committed
        );
        assert_eq!(
            store.settle_round(1, 1, 1, 1, pairs, 101).await.unwrap(),
            GuildLeagueRoundSettlement::Replay
        );
        store
            .settle_scored_match(
                1,
                1,
                3,
                5,
                6,
                GuildLeagueMatchFinish::Scored {
                    blue_score: 2,
                    red_score: 2,
                },
                102,
            )
            .await
            .unwrap();
        store
            .settle_scored_match(
                1,
                1,
                4,
                7,
                8,
                GuildLeagueMatchFinish::Scored {
                    blue_score: 0,
                    red_score: 1,
                },
                102,
            )
            .await
            .unwrap();
        assert_eq!(
            store
                .settle_round(1, 1, 2, 1, vec![(3, 5, 6), (4, 7, 8)], 103)
                .await
                .unwrap(),
            GuildLeagueRoundSettlement::BlockedDraw
        );
        assert_eq!(
            store.round_status(1, 1, 2, 1).await.unwrap(),
            Some(GuildLeagueRoundStatus::BlockedDraw)
        );
        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn reward_failure_reopen_and_duplicate_delivery_are_idempotent() {
        let (dir, db, store) = open("rewards");
        assert!(store.enqueue_reward(reward(1, "match-1")).await.unwrap());
        assert!(!store.enqueue_reward(reward(1, "match-1")).await.unwrap());
        assert!(store
            .record_reward_failure(1, "match-1", "mail unavailable")
            .await
            .unwrap());
        let pending = store.pending_rewards(1).await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].attempts, 1);
        assert_eq!(pending[0].last_error.as_deref(), Some("mail unavailable"));
        assert!(store
            .mark_reward_delivered(1, "match-1", "mail-1", 200)
            .await
            .unwrap());
        assert!(!store
            .mark_reward_delivered(1, "match-1", "mail-1", 200)
            .await
            .unwrap());
        assert!(store.pending_rewards(1).await.unwrap().is_empty());
        let receipts = db
            .read(|conn| {
                let count: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM operation_receipt WHERE operation_id = ?1",
                    ["guild-league-reward:1:match-1"],
                    |row| row.get(0),
                )?;
                Ok(count)
            })
            .await
            .unwrap();
        assert_eq!(receipts, 1);
        drop(store);
        drop(db);

        let db = Arc::new(Db::open(DbConfig::new(dir.join("league.db"))).unwrap());
        let store = GuildLeagueStore::new(db);
        let stored = store.reward(1, "match-1").await.unwrap().unwrap();
        assert_eq!(stored.status, GuildLeagueRewardStatus::Delivered);
        assert_eq!(stored.attempts, 1);
        assert_eq!(stored.mail_id.as_deref(), Some("mail-1"));
        assert!(!store.enqueue_reward(reward(1, "match-1")).await.unwrap());
        assert!(!store
            .mark_reward_delivered(1, "match-1", "mail-1", 200)
            .await
            .unwrap());
        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn standings_results_and_round_state_survive_reopen_and_replay() {
        let (dir, db, store) = open("reopen");
        store
            .register(1, (1..=4).map(|guild| (guild, 100)).collect())
            .await
            .unwrap();
        store
            .settle_scored_match(
                1,
                1,
                1,
                1,
                2,
                GuildLeagueMatchFinish::Scored {
                    blue_score: 3,
                    red_score: 1,
                },
                100,
            )
            .await
            .unwrap();
        store
            .settle_scored_match(
                1,
                1,
                2,
                3,
                4,
                GuildLeagueMatchFinish::Scored {
                    blue_score: 0,
                    red_score: 2,
                },
                100,
            )
            .await
            .unwrap();
        assert!(store
            .replace_standings(
                1,
                vec![
                    GuildLeagueStandingRow {
                        tournament_index: 1,
                        guild_id: 1,
                        wins: 1,
                        losses: 0,
                        draws: 0,
                        score_for: 3,
                        score_against: 1,
                        rank_points: 3,
                        rank: 1,
                    },
                    GuildLeagueStandingRow {
                        tournament_index: 1,
                        guild_id: 4,
                        wins: 1,
                        losses: 0,
                        draws: 0,
                        score_for: 2,
                        score_against: 0,
                        rank_points: 3,
                        rank: 2,
                    },
                ],
            )
            .await
            .unwrap());
        assert!(!store
            .replace_standings(1, store.standings(1).await.unwrap())
            .await
            .unwrap());
        drop(store);
        drop(db);

        let db = Arc::new(Db::open(DbConfig::new(dir.join("league.db"))).unwrap());
        let store = GuildLeagueStore::new(db);
        assert_eq!(store.match_results(1).await.unwrap().len(), 2);
        assert_eq!(store.history_for_guild(1, 2).await.unwrap().len(), 1);
        assert_eq!(store.standings(1).await.unwrap().len(), 2);
        assert_eq!(
            store
                .settle_scored_match(
                    1,
                    1,
                    1,
                    1,
                    2,
                    GuildLeagueMatchFinish::Scored {
                        blue_score: 3,
                        red_score: 1,
                    },
                    100,
                )
                .await
                .unwrap(),
            GuildLeagueSettlement::Replay
        );
        assert_eq!(store.match_results(1).await.unwrap().len(), 2);
        assert_eq!(store.outcomes(1).await.unwrap().len(), 2);
        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }
}

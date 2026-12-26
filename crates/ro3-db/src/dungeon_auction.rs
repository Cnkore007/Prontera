//! Durable ordinary-dungeon auction eligibility and exactly-once publication.

use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};

use crate::guild_challenge_auction::{GuildChallengeAuctionLot, GuildChallengeAuctionMail};
use crate::{Db, DbError, RoleStore};

pub const DUNGEON_AUCTION_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS instance_sequence(
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    value INTEGER NOT NULL CHECK(value >= 0)
);
INSERT OR IGNORE INTO instance_sequence(singleton, value) VALUES(1, 0);
CREATE TABLE IF NOT EXISTS dungeon_auction_run(
    run_id INTEGER PRIMARY KEY,
    guild_id INTEGER NOT NULL,
    src_type INTEGER NOT NULL,
    play_book INTEGER NOT NULL,
    tiers BLOB NOT NULL,
    open_day INTEGER NOT NULL,
    difficulty INTEGER NOT NULL CHECK(difficulty >= 0),
    reward_role_id INTEGER NOT NULL,
    ready INTEGER NOT NULL DEFAULT 0 CHECK(ready IN (0,1)),
    finalized INTEGER NOT NULL DEFAULT 0 CHECK(finalized IN (0,1)),
    created INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS dungeon_auction_run_pending
    ON dungeon_auction_run(ready, finalized, run_id);
CREATE TABLE IF NOT EXISTS dungeon_auction_clear(
    run_id INTEGER NOT NULL REFERENCES dungeon_auction_run(run_id),
    role_id INTEGER NOT NULL,
    guild_id INTEGER NOT NULL,
    settled_at INTEGER NOT NULL,
    PRIMARY KEY(run_id, role_id)
);
CREATE INDEX IF NOT EXISTS dungeon_auction_clear_role
    ON dungeon_auction_clear(role_id, run_id);
"#;

pub const GUILD_LEAGUE_AUCTION_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS guild_league_participant(
    tournament_index INTEGER NOT NULL,
    round INTEGER NOT NULL,
    pair_order INTEGER NOT NULL,
    role_id INTEGER NOT NULL,
    guild_id INTEGER NOT NULL,
    score INTEGER NOT NULL CHECK(score >= 0),
    PRIMARY KEY(tournament_index, round, pair_order, role_id)
);
CREATE TABLE IF NOT EXISTS guild_league_match(
    tournament_index INTEGER NOT NULL,
    round INTEGER NOT NULL,
    pair_order INTEGER NOT NULL,
    tier INTEGER NOT NULL,
    group_order INTEGER NOT NULL,
    blue_guild_id INTEGER NOT NULL,
    red_guild_id INTEGER NOT NULL,
    end_time INTEGER NOT NULL,
    settled INTEGER NOT NULL DEFAULT 0 CHECK(settled IN (0,1)),
    PRIMARY KEY(tournament_index, round, pair_order)
);
CREATE INDEX IF NOT EXISTS guild_league_match_due
    ON guild_league_match(settled, end_time);
CREATE TABLE IF NOT EXISTS guild_league_auction(
    tournament_index INTEGER NOT NULL,
    round INTEGER NOT NULL,
    pair_order INTEGER NOT NULL,
    guild_id INTEGER NOT NULL,
    tier INTEGER NOT NULL,
    group_order INTEGER NOT NULL,
    won INTEGER NOT NULL CHECK(won IN (0,1)),
    ended_at INTEGER NOT NULL,
    completed INTEGER NOT NULL DEFAULT 0 CHECK(completed IN (0,1)),
    PRIMARY KEY(tournament_index, round, pair_order, guild_id, group_order)
);
CREATE INDEX IF NOT EXISTS guild_league_auction_pending
    ON guild_league_auction(completed, tournament_index, round, pair_order);
"#;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DungeonAuctionClear {
    pub run_id: i64,
    pub guild_id: i64,
    pub src_type: i32,
    pub play_book: i32,
    pub difficulty: i64,
    pub tiers: Vec<(i32, i64)>,
    pub open_day: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DungeonAuctionRun {
    pub run_id: i64,
    pub guild_id: i64,
    pub src_type: i32,
    pub play_book: i32,
    pub difficulty: i64,
    pub tiers: Vec<(i32, i64)>,
    pub open_day: i32,
    pub reward_role_id: i64,
    pub ready: bool,
    pub finalized: bool,
    pub eligible: Vec<i64>,
}

impl DungeonAuctionClear {
    fn validate(&self) -> Result<(), DbError> {
        if self.run_id <= 0
            || self.guild_id <= 0
            || self.src_type <= 0
            || self.play_book < 0
            || self.open_day < 0
            || self.tiers.is_empty()
            || self
                .tiers
                .iter()
                .any(|(minimum, group)| *minimum <= 0 || *group <= 0)
        {
            return Err(DbError::Rejected);
        }
        Ok(())
    }
}

fn encode<T: serde::Serialize>(value: &T) -> Result<Vec<u8>, DbError> {
    serde_json::to_vec(value).map_err(|error| DbError::Commit(error.to_string()))
}

fn decode<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, DbError> {
    serde_json::from_slice(bytes).map_err(|error| DbError::Commit(error.to_string()))
}

fn insert_auction_source_in(
    conn: &rusqlite::Connection,
    source_key: &str,
    guild_id: i64,
    lots: &[GuildChallengeAuctionLot],
) -> Result<(), DbError> {
    let existing: Option<Vec<u8>> = conn
        .query_row(
            "SELECT entries FROM guild_challenge_auction_source WHERE source_key = ?1",
            [source_key],
            |row| row.get(0),
        )
        .optional()?;
    if existing.is_some() {
        return Ok(());
    }
    let entries = encode(&lots.iter().map(|lot| lot.entry).collect::<Vec<_>>())?;
    conn.execute(
        "INSERT INTO guild_challenge_auction_source(source_key, guild_id, entries) VALUES(?1, ?2, ?3)",
        rusqlite::params![source_key, guild_id, entries],
    )?;
    for lot in lots {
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
        conn.execute(
            "UPDATE guild_challenge_auction_lot SET payload = ?2 WHERE id = ?1",
            rusqlite::params![id, encode(&saved)?],
        )?;
    }
    Ok(())
}

pub async fn insert_auction_source(
    db: &Db,
    source_key: String,
    guild_id: i64,
    lots: Vec<GuildChallengeAuctionLot>,
) -> Result<Vec<i32>, DbError> {
    db.write(move |conn| {
        insert_auction_source_in(conn, &source_key, guild_id, &lots)?;
        Ok(lots.iter().map(|lot| lot.entry).collect())
    })
    .await
}

impl RoleStore {
    pub async fn allocate_instance_id(&self) -> Result<i64, DbError> {
        self.db()
            .write(|conn| {
                conn.execute(
                    "UPDATE instance_sequence SET value = value + 1 WHERE singleton = 1",
                    [],
                )?;
                Ok(conn.query_row(
                    "SELECT value FROM instance_sequence WHERE singleton = 1",
                    [],
                    |row| row.get(0),
                )?)
            })
            .await
    }

    pub async fn mark_dungeon_auction_run_ready(&self, run_id: i64) -> Result<(), DbError> {
        self.db()
            .write(move |conn| {
                conn.execute(
                    "UPDATE dungeon_auction_run SET ready = 1 WHERE run_id = ?1 AND finalized = 0",
                    [run_id],
                )?;
                Ok(())
            })
            .await
    }

    pub async fn promote_orphan_dungeon_auction_runs(&self) -> Result<usize, DbError> {
        self.db()
            .write(|conn| {
                Ok(conn.execute(
                    "UPDATE dungeon_auction_run SET ready = 1 WHERE ready = 0 AND finalized = 0",
                    [],
                )?)
            })
            .await
    }

    pub async fn dungeon_auction_runs(
        &self,
        ready: bool,
    ) -> Result<Vec<DungeonAuctionRun>, DbError> {
        self.db()
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT run_id, guild_id, src_type, play_book, tiers, open_day, difficulty,
                            reward_role_id, ready, finalized
                     FROM dungeon_auction_run
                     WHERE ready = ?1 AND finalized = 0 ORDER BY run_id LIMIT 100",
                )?;
                let rows = statement.query_map([i32::from(ready)], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i32>(2)?,
                        row.get::<_, i32>(3)?,
                        row.get::<_, Vec<u8>>(4)?,
                        row.get::<_, i32>(5)?,
                        row.get::<_, i64>(6)?,
                        row.get::<_, i64>(7)?,
                        row.get::<_, bool>(8)?,
                        row.get::<_, bool>(9)?,
                    ))
                })?;
                let mut runs = Vec::new();
                for row in rows {
                    let (run_id, guild_id, src_type, play_book, tiers, open_day, difficulty,
                        reward_role_id, _, _) = row?;
                    let mut eligible = conn.prepare(
                        "SELECT role_id FROM dungeon_auction_clear WHERE run_id = ?1 ORDER BY role_id",
                    )?;
                    let eligible = eligible
                        .query_map([run_id], |row| row.get(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    runs.push(DungeonAuctionRun {
                        run_id,
                        guild_id,
                        src_type,
                        play_book,
                        tiers: decode(&tiers)?,
                        open_day,
                        difficulty,
                        reward_role_id,
                        ready: true,
                        finalized: false,
                        eligible,
                    });
                }
                Ok(runs)
            })
            .await
    }

    pub async fn finalize_dungeon_auction(
        &self,
        run_id: i64,
        source_key: String,
        guild_id: i64,
        lots: Vec<GuildChallengeAuctionLot>,
    ) -> Result<Vec<i32>, DbError> {
        self.db()
            .write(move |conn| {
                let (ready, finalized, stored_guild): (bool, bool, i64) = conn.query_row(
                    "SELECT ready, finalized, guild_id FROM dungeon_auction_run WHERE run_id = ?1",
                    [run_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )?;
                if !ready || stored_guild != guild_id {
                    return Err(DbError::Rejected);
                }
                if finalized {
                    let existing: Option<Vec<u8>> = conn.query_row(
                        "SELECT entries FROM guild_challenge_auction_source WHERE source_key = ?1",
                        [&source_key],
                        |row| row.get(0),
                    ).optional()?;
                    return existing.map(|bytes| decode(&bytes)).unwrap_or_else(|| Ok(Vec::new()));
                }
                insert_auction_source_in(conn, &source_key, guild_id, &lots)?;
                conn.execute(
                    "UPDATE dungeon_auction_run SET finalized = 1 WHERE run_id = ?1 AND finalized = 0",
                    [run_id],
                )?;
                Ok(lots.iter().map(|lot| lot.entry).collect())
            })
            .await
    }

    pub async fn has_pending_dungeon_settlement(&self, run_key: &str) -> Result<bool, DbError> {
        let run_key = run_key.to_owned();
        self.db()
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM dungeon_settlement_journal WHERE run_key = ?1)",
                    [run_key],
                    |row| row.get(0),
                )?)
            })
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn save_dungeon_settlement_with_auction(
        &self,
        id: i64,
        run_key: String,
        settled_at: i64,
        expected_state: Option<Vec<u8>>,
        state: Vec<u8>,
        level: i32,
        exp: i64,
        job_level: i32,
        job_exp: i64,
        items: Vec<crate::roles::ItemRow>,
        currency: Vec<(i32, i64)>,
        auction: Option<DungeonAuctionClear>,
        first_pass: Option<(String, Vec<u8>)>,
    ) -> Result<(), DbError> {
        if let Some(clear) = auction.as_ref() {
            clear.validate()?;
        }
        self.db()
            .write(move |conn| {
                let changed = conn.execute(
                    "UPDATE role SET dungeon_state = ?3, level = ?4, exp = ?5,
                        job_level = ?6, job_exp = ?7
                     WHERE id = ?1 AND dungeon_state IS ?8",
                    rusqlite::params![
                        id, run_key, state, level, exp, job_level, job_exp, expected_state
                    ],
                )?;
                if changed != 1 {
                    return Err(DbError::Commit(
                        "dungeon settlement revision conflict".into(),
                    ));
                }
                crate::roles::replace_bag(conn, id, &items, &currency)?;
                conn.execute(
                    "INSERT INTO dungeon_entitlement(run_key, role_id, settled_at) VALUES(?1, ?2, ?3)",
                    (run_key, id, settled_at),
                )?;
                if let Some(clear) = auction {
                    let tiers = encode(&clear.tiers)?;
                    conn.execute(
                        "INSERT OR IGNORE INTO dungeon_auction_run(
                            run_id, guild_id, src_type, play_book, tiers, open_day, difficulty,
                            reward_role_id, created
                         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?9, ?8)",
                        rusqlite::params![
                            clear.run_id, clear.guild_id, clear.src_type, clear.play_book,
                            tiers, clear.open_day, clear.difficulty, settled_at, id
                        ],
                    )?;
                    let (guild_id, src_type, play_book, stored_tiers, open_day, difficulty): (
                        i64, i32, i32, Vec<u8>, i32, i64,
                    ) = conn.query_row(
                        "SELECT guild_id, src_type, play_book, tiers, open_day, difficulty
                         FROM dungeon_auction_run WHERE run_id = ?1",
                        [clear.run_id],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
                    )?;
                    if guild_id != clear.guild_id
                        || src_type != clear.src_type
                        || play_book != clear.play_book
                        || open_day != clear.open_day
                        || difficulty != clear.difficulty
                        || decode::<Vec<(i32, i64)>>(&stored_tiers)? != clear.tiers
                    {
                        return Err(DbError::Commit(
                            "dungeon auction run identity conflict".into(),
                        ));
                    }
                    conn.execute(
                        "INSERT INTO dungeon_auction_clear(run_id, role_id, guild_id, settled_at)
                         VALUES(?1, ?2, ?3, ?4)",
                        (clear.run_id, id, clear.guild_id, settled_at),
                    )?;
                }
                if let Some((key, value)) = first_pass {
                    conn.execute(
                        "INSERT OR IGNORE INTO server_state(key, value) VALUES(?1, ?2)",
                        (key, value),
                    )?;
                }
                Ok(())
            })
            .await
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuildLeagueParticipantInput {
    pub role_id: i64,
    pub guild_id: i64,
    pub score: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuildLeagueAuctionRow {
    pub tournament_index: i64,
    pub round: i64,
    pub pair_order: i64,
    pub guild_id: i64,
    pub tier: i64,
    pub group_order: i64,
    pub won: bool,
    pub blue_score: i64,
    pub red_score: i64,
    pub blue_guild_id: i64,
    pub red_guild_id: i64,
    pub ended_at: i64,
    pub participants: Vec<GuildLeagueParticipantInput>,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn enqueue_guild_league_auction_in(
    conn: &rusqlite::Connection,
    tournament_index: i64,
    round: i64,
    pair_order: i64,
    blue_guild_id: i64,
    red_guild_id: i64,
    blue_score: i64,
    red_score: i64,
    tier: i64,
    ended_at: i64,
    participants: &[GuildLeagueParticipantInput],
) -> Result<(), DbError> {
    if tournament_index <= 0
        || round <= 0
        || pair_order <= 0
        || tier <= 0
        || blue_guild_id <= 0
        || red_guild_id <= 0
        || blue_guild_id == red_guild_id
        || blue_score < 0
        || red_score < 0
        || ended_at < 0
    {
        return Err(DbError::Rejected);
    }
    let mut seen = std::collections::HashSet::new();
    for participant in participants {
        if participant.role_id <= 0
            || participant.score < 0
            || participant.guild_id != blue_guild_id && participant.guild_id != red_guild_id
            || !seen.insert(participant.role_id)
        {
            return Err(DbError::Rejected);
        }
    }
    let result = conn
        .query_row(
            "SELECT blue_guild_id, red_guild_id, blue_score, red_score, outcome, ended
         FROM guild_league_match_result
         WHERE tournament_index = ?1 AND round = ?2 AND pair_order = ?3",
            (tournament_index, round, pair_order),
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i32>(4)?,
                    row.get::<_, i64>(5)?,
                ))
            },
        )
        .optional()?
        .ok_or(DbError::Rejected)?;
    if result.0 != blue_guild_id
        || result.1 != red_guild_id
        || result.2 != blue_score
        || result.3 != red_score
        || result.5 != ended_at
    {
        return Err(DbError::Rejected);
    }
    let existing: i64 = conn.query_row(
        "SELECT COUNT(*) FROM guild_league_auction
         WHERE tournament_index = ?1 AND round = ?2 AND pair_order = ?3",
        (tournament_index, round, pair_order),
        |row| row.get(0),
    )?;
    if existing != 0 {
        let stored: (i64, i64, i64, i64) = conn.query_row(
            "SELECT tier, group_order, blue_guild_id, red_guild_id
             FROM guild_league_match
             WHERE tournament_index = ?1 AND round = ?2 AND pair_order = ?3",
            (tournament_index, round, pair_order),
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
        let expected_group: i64 = conn.query_row(
            "SELECT group_order FROM guild_league_pair
             WHERE tournament_index = ?1 AND tier = ?2 AND pair_order = ?3
               AND blue_guild_id = ?4 AND red_guild_id = ?5",
            (
                tournament_index,
                tier,
                pair_order,
                blue_guild_id,
                red_guild_id,
            ),
            |row| row.get(0),
        )?;
        if stored != (tier, expected_group, blue_guild_id, red_guild_id) {
            return Err(DbError::Rejected);
        }
        return Ok(());
    }
    for participant in participants {
        conn.execute(
            "INSERT INTO guild_league_participant(
                tournament_index, round, pair_order, role_id, guild_id, score
             ) VALUES(?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(tournament_index, round, pair_order, role_id)
             DO UPDATE SET guild_id = excluded.guild_id,
                 score = MAX(guild_league_participant.score, excluded.score)",
            rusqlite::params![
                tournament_index,
                round,
                pair_order,
                participant.role_id,
                participant.guild_id,
                participant.score
            ],
        )?;
    }
    for (guild_id, won) in [
        (blue_guild_id, result.4 == 0),
        (red_guild_id, result.4 == 1),
    ] {
        let inserted = conn.execute(
            "INSERT INTO guild_league_auction(
                tournament_index, round, pair_order, guild_id, tier, group_order, won, ended_at
             ) SELECT ?1, ?2, ?3, ?4, ?5, group_order, ?6, ?7 FROM guild_league_pair
             WHERE tournament_index = ?1 AND tier = ?5 AND pair_order = ?3
               AND blue_guild_id = ?8 AND red_guild_id = ?9",
            rusqlite::params![
                tournament_index,
                round,
                pair_order,
                guild_id,
                tier,
                i32::from(won),
                ended_at,
                blue_guild_id,
                red_guild_id,
            ],
        )?;
        if inserted == 0 {
            return Err(DbError::Rejected);
        }
    }
    conn.execute(
        "UPDATE guild_league_match SET settled = 1
         WHERE tournament_index = ?1 AND round = ?2 AND pair_order = ?3",
        (tournament_index, round, pair_order),
    )?;
    Ok(())
}

impl RoleStore {
    #[allow(clippy::too_many_arguments)]
    pub async fn register_guild_league_match(
        &self,
        tournament_index: i64,
        round: i64,
        pair_order: i64,
        tier: i64,
        blue_guild_id: i64,
        red_guild_id: i64,
        end_time: i64,
    ) -> Result<(), DbError> {
        self.db()
            .write(move |conn| {
                conn.execute_batch(crate::league::LEAGUE_SCHEMA_SQL)?;
                let group_order: i64 = conn.query_row(
                    "SELECT group_order FROM guild_league_pair
                     WHERE tournament_index = ?1 AND tier = ?2 AND pair_order = ?3
                       AND blue_guild_id = ?4 AND red_guild_id = ?5",
                    (
                        tournament_index,
                        tier,
                        pair_order,
                        blue_guild_id,
                        red_guild_id,
                    ),
                    |row| row.get(0),
                )?;
                conn.execute(
                    "INSERT OR IGNORE INTO guild_league_match(
                        tournament_index, round, pair_order, tier, group_order,
                        blue_guild_id, red_guild_id, end_time, settled
                     ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0)",
                    (
                        tournament_index,
                        round,
                        pair_order,
                        tier,
                        group_order,
                        blue_guild_id,
                        red_guild_id,
                        end_time,
                    ),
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
                Ok(())
            })
            .await
    }

    pub async fn record_guild_league_participant(
        &self,
        tournament_index: i64,
        round: i64,
        pair_order: i64,
        role_id: i64,
        guild_id: i64,
        score: i64,
    ) -> Result<(), DbError> {
        if role_id <= 0 || guild_id <= 0 || score < 0 {
            return Err(DbError::Rejected);
        }
        self.db()
            .write(move |conn| {
                conn.execute_batch(crate::league::LEAGUE_SCHEMA_SQL)?;
                let matches: bool = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM guild_league_match
                     WHERE tournament_index = ?1 AND round = ?2 AND pair_order = ?3
                       AND (blue_guild_id = ?4 OR red_guild_id = ?4))",
                    (tournament_index, round, pair_order, guild_id),
                    |row| row.get(0),
                )?;
                if !matches {
                    return Err(DbError::Rejected);
                }
                conn.execute(
                    "INSERT INTO guild_league_participant(
                        tournament_index, round, pair_order, role_id, guild_id, score
                     ) VALUES(?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(tournament_index, round, pair_order, role_id)
                     DO UPDATE SET guild_id = excluded.guild_id,
                         score = MAX(guild_league_participant.score, excluded.score)",
                    (
                        tournament_index,
                        round,
                        pair_order,
                        role_id,
                        guild_id,
                        score,
                    ),
                )?;
                Ok(())
            })
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn save_guild_league_auction(
        &self,
        tournament_index: i64,
        round: i64,
        pair_order: i64,
        blue_guild_id: i64,
        red_guild_id: i64,
        blue_score: i64,
        red_score: i64,
        tier: i64,
        ended_at: i64,
        participants: Vec<GuildLeagueParticipantInput>,
    ) -> Result<(), DbError> {
        self.db()
            .write(move |conn| {
                conn.execute_batch(crate::league::LEAGUE_SCHEMA_SQL)?;
                enqueue_guild_league_auction_in(
                    conn,
                    tournament_index,
                    round,
                    pair_order,
                    blue_guild_id,
                    red_guild_id,
                    blue_score,
                    red_score,
                    tier,
                    ended_at,
                    &participants,
                )?;
                Ok(())
            })
            .await
    }

    pub async fn pending_guild_league_auctions(
        &self,
    ) -> Result<Vec<GuildLeagueAuctionRow>, DbError> {
        self.db()
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT a.tournament_index, a.round, a.pair_order, a.guild_id, a.tier, a.group_order, a.won,
                            r.blue_score, r.red_score, r.blue_guild_id, r.red_guild_id, r.ended
                     FROM guild_league_auction a
                     JOIN guild_league_match_result r
                       ON r.tournament_index = a.tournament_index
                      AND r.round = a.round AND r.pair_order = a.pair_order
                     WHERE a.completed = 0 ORDER BY a.rowid LIMIT 100",
                )?;
                let rows = statement
                    .query_map([], |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, i64>(2)?,
                            row.get::<_, i64>(3)?,
                            row.get::<_, i64>(4)?,
                            row.get::<_, i64>(5)?,
                            row.get::<_, bool>(6)?,
                            row.get::<_, i64>(7)?,
                            row.get::<_, i64>(8)?,
                            row.get::<_, i64>(9)?,
                            row.get::<_, i64>(10)?,
                            row.get::<_, i64>(11)?,
                        ))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let mut result = Vec::new();
                for (
                    tournament,
                    round,
                    pair,
                    guild,
                    tier,
                group_order,
                    won,
                    blue_score,
                    red_score,
                    blue_guild_id,
                    red_guild_id,
                    ended_at,
                ) in rows
                {
                    let mut statement = conn.prepare(
                        "SELECT role_id, guild_id, score FROM guild_league_participant
                         WHERE tournament_index = ?1 AND round = ?2 AND pair_order = ?3
                         ORDER BY role_id",
                    )?;
                    let participants = statement
                        .query_map((tournament, round, pair), |row| {
                            Ok(GuildLeagueParticipantInput {
                                role_id: row.get(0)?,
                                guild_id: row.get(1)?,
                                score: row.get(2)?,
                            })
                        })?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    result.push(GuildLeagueAuctionRow {
                        tournament_index: tournament,
                        round,
                        pair_order: pair,
                        guild_id: guild,
                        tier,
                        group_order,
                        won,
                        blue_score,
                        red_score,
                        blue_guild_id,
                        red_guild_id,
                        ended_at,
                        participants,
                    });
                }
                Ok(result)
            })
            .await
    }

    pub async fn enqueue_guild_league_auction_mail(
        &self,
        tournament_index: i64,
        round: i64,
        pair_order: i64,
        guild_id: i64,
        mail: GuildChallengeAuctionMail,
    ) -> Result<(), DbError> {
        self.db()
            .write(move |conn| {
                let completed: bool = conn.query_row(
                    "SELECT completed FROM guild_league_auction
                     WHERE tournament_index = ?1 AND round = ?2 AND pair_order = ?3 AND guild_id = ?4",
                    (tournament_index, round, pair_order, guild_id),
                    |row| row.get(0),
                )?;
                if completed {
                    return Ok(());
                }
                conn.execute(
                    "INSERT OR IGNORE INTO guild_challenge_auction_mail(
                        source_key, role_id, template_id, params, attachments
                     ) VALUES(?1, ?2, ?3, ?4, ?5)",
                    rusqlite::params![
                        mail.source_key, mail.role_id, mail.template_id,
                        encode(&mail.params)?, encode(&mail.attachments)?
                    ],
                )?;
                Ok(())
            })
            .await
    }

    pub async fn complete_guild_league_auction(
        &self,
        tournament_index: i64,
        round: i64,
        pair_order: i64,
        guild_id: i64,
        source_key: String,
        lots: Option<Vec<GuildChallengeAuctionLot>>,
    ) -> Result<(), DbError> {
        self.db()
            .write(move |conn| {
                let completed: bool = conn.query_row(
                    "SELECT completed FROM guild_league_auction
                     WHERE tournament_index = ?1 AND round = ?2 AND pair_order = ?3 AND guild_id = ?4",
                    (tournament_index, round, pair_order, guild_id),
                    |row| row.get(0),
                )?;
                if completed {
                    return Ok(());
                }
                if let Some(lots) = lots {
                    insert_auction_source_in(conn, &source_key, guild_id, &lots)?;
                }
                conn.execute(
                    "UPDATE guild_league_auction SET completed = 1
                     WHERE tournament_index = ?1 AND round = ?2 AND pair_order = ?3 AND guild_id = ?4",
                    (tournament_index, round, pair_order, guild_id),
                )?;
                Ok(())
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DbConfig, NewRole, Spawn};
    use std::sync::Arc;

    async fn fixture() -> (std::path::PathBuf, Arc<Db>, RoleStore, i64) {
        let root = std::env::temp_dir().join(format!(
            "ro3-dungeon-auction-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let db = Arc::new(Db::open(DbConfig::new(root.join("auction.db"))).unwrap());
        let roles = RoleStore::new(db.clone(), 2);
        let role = roles
            .create(NewRole {
                account: "auction",
                area: 1,
                name: "Auction",
                sex: 1,
                career: 1,
                hair: 0,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();
        (root, db, roles, role.id)
    }

    #[tokio::test]
    async fn clear_and_personal_settlement_commit_or_rollback_together() {
        let (root, db, roles, role) = fixture().await;
        let run_id = roles.allocate_instance_id().await.unwrap();
        assert_eq!(run_id, 1);
        let clear = DungeonAuctionClear {
            run_id,
            guild_id: 10,
            src_type: 4,
            play_book: 101,
            tiers: vec![(1, 900)],
            open_day: 3,
            difficulty: 1,
        };
        let payload = crate::roles::DungeonSettlementPayload {
            auction_clear: None,
            realm_first_pass: None,
            delta_version: 1,
            granted_exp: 0,
            granted_job_exp: 0,
            expected_state: Some(br#"{"PlayBook":100}"#.to_vec()),
            state: br#"{"PlayBook":101}"#.to_vec(),
            level: 1,
            exp: 0,
            job_level: 1,
            job_exp: 0,
            items: Vec::new(),
            currency: Vec::new(),
            rewards: Default::default(),
            scene: 1,
            dungeon_id: run_id,
        };
        assert!(roles
            .save_dungeon_settlement_with_auction(
                role,
                format!("{run_id}:1"),
                10,
                payload.expected_state.clone(),
                payload.state.clone(),
                1,
                0,
                1,
                0,
                Vec::new(),
                Vec::new(),
                Some(clear.clone()),
                None,
            )
            .await
            .is_err());
        assert!(roles.dungeon_auction_runs(true).await.unwrap().is_empty());
        let second = roles
            .create(NewRole {
                account: "auction",
                area: 1,
                name: "AuctionSecond",
                sex: 1,
                career: 1,
                hair: 0,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();
        roles
            .save_dungeon_settlement_with_auction(
                second.id,
                format!("{run_id}:2"),
                11,
                None,
                br#"{"PlayBook":101}"#.to_vec(),
                1,
                0,
                1,
                0,
                Vec::new(),
                Vec::new(),
                None,
                None,
            )
            .await
            .unwrap();
        assert!(roles.dungeon_auction_runs(false).await.unwrap().is_empty());
        roles
            .save_dungeon_state(role, None, br#"{"PlayBook":100}"#.to_vec())
            .await
            .unwrap();
        roles
            .save_dungeon_settlement_with_auction(
                role,
                format!("{run_id}:1"),
                10,
                Some(br#"{"PlayBook":100}"#.to_vec()),
                payload.state,
                1,
                0,
                1,
                0,
                Vec::new(),
                Vec::new(),
                Some(clear),
                None,
            )
            .await
            .unwrap();
        let runs = roles.dungeon_auction_runs(false).await.unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].eligible, vec![role]);
        assert!(roles.dungeon_auction_runs(true).await.unwrap().is_empty());
        drop(roles);
        drop(db);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn finalization_is_atomic_idempotent_and_marks_empty_runs() {
        let (root, db, roles, _) = fixture().await;
        let run_id = roles.allocate_instance_id().await.unwrap();
        db.write(move |conn| {
            conn.execute(
                "INSERT INTO dungeon_auction_run(run_id, guild_id, src_type, play_book, tiers, open_day, difficulty, reward_role_id, ready, created)
                 VALUES(?1, 10, 4, 101, ?2, 3, 1, 1, 1, 1)",
                (run_id, br#"[[1,900]]"#.to_vec()),
            )?;
            Ok(())
        }).await.unwrap();
        let source = format!("dungeon:{run_id}");
        let entries = roles
            .finalize_dungeon_auction(run_id, source.clone(), 10, Vec::new())
            .await
            .unwrap();
        assert!(entries.is_empty());
        assert_eq!(
            roles
                .finalize_dungeon_auction(run_id, source, 10, Vec::new())
                .await
                .unwrap(),
            Vec::<i32>::new()
        );
        assert!(roles.dungeon_auction_runs(true).await.unwrap().is_empty());
        assert_eq!(
            roles.guild_challenge_auction_open(4).await.unwrap().len(),
            0
        );
        drop(roles);
        drop(db);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn duplicate_instance_ids_survive_reopen() {
        let (root, db, _, _) = fixture().await;
        assert_eq!(
            db.write(|conn| {
                conn.execute_batch(DUNGEON_AUCTION_SCHEMA_SQL)?;
                Ok(conn.query_row(
                    "SELECT value + 1 FROM instance_sequence WHERE singleton = 1",
                    [],
                    |row| row.get::<_, i64>(0),
                )?)
            })
            .await
            .unwrap(),
            1
        );
        drop(db);
        let db = Arc::new(Db::open(DbConfig::new(root.join("auction.db"))).unwrap());
        let roles = RoleStore::new(db.clone(), 2);
        assert_eq!(roles.allocate_instance_id().await.unwrap(), 1);
        db.write(|conn| {
            conn.execute_batch("DROP TABLE guild_league_participant; DROP TABLE guild_league_auction; DROP TABLE guild_league_match;")?;
            Ok(())
        }).await.unwrap();
        drop(roles);
        drop(db);
        let db = Arc::new(Db::open(DbConfig::new(root.join("auction.db"))).unwrap());
        let roles = RoleStore::new(db.clone(), 2);
        assert_eq!(roles.allocate_instance_id().await.unwrap(), 2);
        assert!(roles
            .pending_guild_league_auctions()
            .await
            .unwrap()
            .is_empty());
        drop(roles);
        drop(db);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn league_result_participants_and_auction_outbox_commit_together() {
        let (root, db, roles, role) = fixture().await;
        let league = crate::league::GuildLeagueStore::new(db.clone());
        league.register(7, vec![(10, 100), (20, 90)]).await.unwrap();
        league
            .register_pairs(7, vec![(3, 2, 1, 10, 20)])
            .await
            .unwrap();
        let participants = vec![
            GuildLeagueParticipantInput {
                role_id: role,
                guild_id: 10,
                score: 25,
            },
            GuildLeagueParticipantInput {
                role_id: role + 1,
                guild_id: 20,
                score: 40,
            },
        ];
        assert_eq!(
            league
                .settle_scored_match_with_auction(
                    7,
                    1,
                    1,
                    10,
                    20,
                    crate::league::GuildLeagueMatchFinish::Scored {
                        blue_score: 1200,
                        red_score: 800
                    },
                    3,
                    participants.clone(),
                    1234,
                )
                .await
                .unwrap(),
            crate::league::GuildLeagueSettlement::Committed
        );
        let pending = roles.pending_guild_league_auctions().await.unwrap();
        assert_eq!(pending.len(), 2);
        assert!(pending.iter().find(|row| row.guild_id == 10).unwrap().won);
        assert!(!pending.iter().find(|row| row.guild_id == 20).unwrap().won);
        let blue = pending.iter().find(|row| row.guild_id == 10).unwrap();
        assert_eq!((blue.blue_guild_id, blue.red_guild_id), (10, 20));
        assert_eq!((blue.blue_score, blue.red_score), (1200, 800));
        assert_eq!(pending[0].participants.len(), 2);
        assert_eq!(pending[0].ended_at, 1234);
        roles
            .enqueue_guild_league_auction_mail(
                7,
                1,
                1,
                20,
                GuildChallengeAuctionMail {
                    source_key: "guild-league:7:1:1:1:1:1234:no-auction:20".into(),
                    role_id: role + 1,
                    template_id: 1124,
                    params: vec![1000, 20],
                    attachments: Vec::new(),
                },
            )
            .await
            .unwrap();
        let mail = roles.guild_challenge_auction_pending_mail().await.unwrap();
        assert_eq!(mail.len(), 1);
        assert_eq!(mail[0].template_id, 1124);
        assert_eq!(mail[0].role_id, role + 1);
        assert_eq!(
            league
                .settle_scored_match_with_auction(
                    7,
                    1,
                    1,
                    10,
                    20,
                    crate::league::GuildLeagueMatchFinish::Scored {
                        blue_score: 1200,
                        red_score: 800
                    },
                    3,
                    participants,
                    1234,
                )
                .await
                .unwrap(),
            crate::league::GuildLeagueSettlement::Replay
        );
        assert!(roles
            .save_guild_league_auction(8, 1, 1, 10, 20, 1, 0, 3, 1, Vec::new(),)
            .await
            .is_err());
        drop(roles);
        drop(league);
        drop(db);
        let db = Arc::new(Db::open(DbConfig::new(root.join("auction.db"))).unwrap());
        let roles = RoleStore::new(db.clone(), 2);
        assert_eq!(
            roles.pending_guild_league_auctions().await.unwrap().len(),
            2
        );
        let mail = roles.guild_challenge_auction_pending_mail().await.unwrap();
        assert_eq!(mail.len(), 1);
        assert_eq!(mail[0].template_id, 1124);
        drop(roles);
        drop(db);
        let _ = std::fs::remove_dir_all(root);
    }
}

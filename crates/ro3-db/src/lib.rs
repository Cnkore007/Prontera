//! SQLite persistence for Prontera.
//!
//! The design follows the guarantees the original server established:
//!
//! * one process owns `prontera.db` in WAL mode with `synchronous=FULL`;
//! * every runtime write goes through a single writer thread, grouped into one
//!   transaction per batch (savepoint per job, so one failure does not discard the batch);
//! * reads use bounded, read-only pools (`PRAGMA query_only=ON`), separate from writes.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior};
use tokio::sync::{mpsc, oneshot};

pub mod accounts;
pub mod appearance;
pub mod character_growth;
pub mod dungeon_auction;
pub mod economy;
#[cfg(test)]
mod economy_tests;
pub mod gift_codes;
pub mod guild;
pub mod guild_campfire;
pub mod guild_caravan;
pub mod guild_challenge_auction;
pub mod guild_market;
pub mod league;
pub mod mailbox;
pub mod market;
pub mod party;
#[cfg(test)]
mod reward_tests;
pub mod roles;
pub mod social;
pub mod social_growth;
pub mod territory;
pub mod territory_escort;
pub mod territory_season;
pub mod war_machines;

pub use accounts::{AccountStore, LoginOutcome};
pub use appearance::{AppearanceCommit, AppearanceState, AppearanceStore};
pub use character_growth::{CharacterGrowthCommit, CharacterGrowthState, CharacterGrowthStore};
pub use economy::{
    append_economy_receipt, append_economy_receipt_in, EconomyAppend, EconomyCommit, EconomyReceipt,
};
pub use gift_codes::{CreateGiftCodes, CreateGiftCodesResult, GiftCodeState, GiftCodeStore};
pub use guild::{
    ExpiredFounding, GuildApplicationRow, GuildBuildingRow, GuildChallengeUpdate, GuildFoundingRow,
    GuildLogParam, GuildLogRow, GuildMemberRow, GuildRow, GuildStore, HelperDecision,
};
pub use guild_campfire::GuildCampfireStore;
pub use guild_caravan::{GuildCaravanMemberRow, GuildCaravanStore, GuildCaravanVersionRow};
pub use guild_challenge_auction::{
    GuildChallengeAuctionBid, GuildChallengeAuctionLot, GuildChallengeAuctionMail,
    GuildChallengeAuctionPrebuy, GuildChallengeAuctionSettlement,
};
pub use guild_market::{
    GuildMarketBalanceUpdate, GuildMarketGuildResources, GuildMarketStore, GUILD_MARKET_ROW_ID,
};
pub use league::{
    GuildLeagueEntryRow, GuildLeagueOutcomeRow, GuildLeaguePairRow, GuildLeagueStore,
};
pub use market::{
    MarketError, MarketStore, StallBuyRequest, StallRow, StallStartRequest, TradeBuyRequest,
    TradeBuyResult, TradeDelistRequest, TradeHistory, TradeListRequest, TradeListResult,
    TradeListing, TradePreferences, TradePreorder, TradePreorderRequest,
};
pub use party::{PartyMember, PartyRow, PartyStore, PARTY_CAPACITY};
pub use roles::{
    DungeonJournalRow, DungeonSettlementPayload, EquipCraftInfo, EquipLevels, EquipPlan,
    GuildChallengeAttemptRecord, GuildChallengeGood, GuildChallengeRoleReward,
    GuildChallengeRoleUpdate, GuildChallengeSettlement, InstanceGrant, ItemEnchantment, ItemRow,
    ItemSnapshot, LifeJobUpdate, LifeStateUpdate, MvpInfo, MvpInfoUpdate, NewRole,
    OnePieceSettlement, RewardItems, RoleRow, RoleStore, Spawn, StackableGrant, TimedBattleAward,
    TimedBattleObligationRow, TimedBattleUpdate, WildAfkUpdate,
};
pub use social::{FriendStore, MailboxStore, PrivateChatStore, PRIVATE_CHAT_RETENTION_SECONDS};
pub use territory::{
    TerritoryAuctionBidRow, TerritoryAuctionRoundRow, TerritoryAutoBidRow, TerritoryOwnerRow,
    TerritoryQueueRow, TerritoryRewardPayload, TerritoryRewardRow, TerritoryStore,
};
pub use territory_escort::{EscortStore, TERRITORY_ESCORT_SCHEMA_SQL};
pub use territory_season::{
    TerritorySeasonArchiveRow, TerritorySeasonRoleRow, TerritorySeasonStore,
    TERRITORY_SEASON_SCHEMA_SQL,
};
pub use war_machines::WarMachineStore;

/// Schema version written to `PRAGMA user_version`.
pub const SCHEMA_VERSION: i32 = 70;

/// Minimum auto-assigned player role ID.
///
/// The client allocates local scene NPCs (`SetMatchMapClientNPC`, `m_bIsLocal = true`)
/// starting at small sequential integers (`1, 2, 3, ...`) inside the same `LC_UnitManager`
/// map that holds the local player. Starting player IDs at `100_000_001` avoids colliding
/// with client-local NPCs and config IDs while staying well inside signed 32-bit, exact
/// `f64`, and below server NPC (`1 << 40`) / monster (`1 << 41`) namespaces.
pub const ROLE_ID_SEQUENCE_FLOOR: i64 = 100_000_000;

/// Birth point of a new role (Prontera field 08), matching the client's `SpawnScenePos`.
pub const SPAWN_SCENE_ENTRY: i64 = 10111;
pub const SPAWN_X: f32 = 156.0;
pub const SPAWN_Z: f32 = 192.0;

#[derive(Debug, Clone)]
pub struct DbConfig {
    pub path: PathBuf,
    pub read_pool: usize,
    pub panel_pool: usize,
    pub busy_timeout: Duration,
    pub max_group_jobs: usize,
    pub max_group_wait: Duration,
}

impl DbConfig {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            read_pool: 4,
            panel_pool: 2,
            busy_timeout: Duration::from_secs(5),
            max_group_jobs: 64,
            max_group_wait: Duration::from_millis(25),
        }
    }
}

type JobValue = Box<dyn std::any::Any + Send + 'static>;
type JobRun = Box<dyn FnOnce(&Connection) -> Result<JobValue, DbError> + Send + 'static>;

struct Job {
    run: JobRun,
    done: oneshot::Sender<Result<JobValue, DbError>>,
}

/// Handle to the database. Cloneable; all clones share the writer and read pools.
#[derive(Clone)]
pub struct Db {
    inner: Arc<DbInner>,
}

struct DbInner {
    tx: mpsc::Sender<Job>,
    reads: Pool,
    panel_reads: Pool,
    metrics: DbMetrics,
}

#[derive(Default)]
pub struct DbMetrics {
    pub jobs_total: AtomicU64,
    pub groups_total: AtomicU64,
    pub group_jobs_max: AtomicU64,
    pub failures_total: AtomicU64,
    pub last_group_us: AtomicU64,
}

impl DbMetrics {
    pub fn snapshot(&self) -> MetricsSnapshot {
        MetricsSnapshot {
            jobs_total: self.jobs_total.load(Ordering::Relaxed),
            groups_total: self.groups_total.load(Ordering::Relaxed),
            group_jobs_max: self.group_jobs_max.load(Ordering::Relaxed),
            failures_total: self.failures_total.load(Ordering::Relaxed),
            last_group_us: self.last_group_us.load(Ordering::Relaxed),
        }
    }
}

#[derive(serde::Serialize)]
pub struct MetricsSnapshot {
    pub jobs_total: u64,
    pub groups_total: u64,
    pub group_jobs_max: u64,
    pub failures_total: u64,
    pub last_group_us: u64,
}

impl Db {
    /// Opens (or creates) the database, applies migrations, and starts the writer thread.
    pub fn open(config: DbConfig) -> Result<Self, DbError> {
        let in_memory = config.path == Path::new(":memory:");
        if !in_memory {
            if let Some(parent) = config
                .path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
            {
                ro3_private_files::ensure_private_dir(parent)?;
            }
            ro3_private_files::ensure_private_file(&config.path)?;
        }
        let mut conn = Connection::open(&config.path)?;
        configure(&conn, &config, false)?;
        if !in_memory {
            restrict_db_files(&config.path)?;
        }
        migrate(&mut conn)?;
        configure(&conn, &config, false)?;
        if !in_memory {
            restrict_db_files(&config.path)?;
        }

        let reads = Pool::new(&config.path, config.read_pool, config.busy_timeout)?;
        let panel_reads = Pool::new(&config.path, config.panel_pool, config.busy_timeout)?;
        if !in_memory {
            restrict_db_files(&config.path)?;
        }
        let (tx, rx) = mpsc::channel::<Job>(1024);

        std::thread::Builder::new()
            .name("ro3-db-writer".into())
            .spawn(move || writer_loop(conn, rx, config.max_group_jobs))
            .map_err(DbError::Io)?;

        Ok(Self {
            inner: Arc::new(DbInner {
                tx,
                reads,
                panel_reads,
                metrics: DbMetrics::default(),
            }),
        })
    }

    /// Runs `f` inside the writer's next transaction, after it commits. The returned
    /// future resolves only once the statement is durable.
    pub async fn write<T, F>(&self, f: F) -> Result<T, DbError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T, DbError> + Send + 'static,
    {
        let (done, wait) = oneshot::channel();
        let job = Job {
            run: Box::new(move |conn| {
                let value = f(conn)?;
                Ok(Box::new(value) as JobValue)
            }),
            done,
        };
        self.inner.tx.send(job).await.map_err(|_| DbError::Closed)?;
        self.inner
            .metrics
            .jobs_total
            .fetch_add(1, Ordering::Relaxed);
        let value = wait.await.map_err(|_| DbError::Closed)??;
        value
            .downcast::<T>()
            .map(|boxed| *boxed)
            .map_err(|_| DbError::Join("write result type mismatch".into()))
    }

    /// Returns the durable server opening time, initializing it on the first write.
    /// Later starts never move the day boundary; corrupt values fail closed.
    pub async fn get_or_set_server_open_time(&self, now_secs: u64) -> Result<u64, DbError> {
        const KEY: &str = "server_open_time_secs";
        self.write(move |conn| {
            conn.execute(
                "INSERT OR IGNORE INTO server_state(key, value) VALUES(?1, ?2)",
                (KEY, now_secs.to_string()),
            )?;
            let value: String = conn.query_row(
                "SELECT value FROM server_state WHERE key = ?1",
                [KEY],
                |row| row.get(0),
            )?;
            value
                .parse::<u64>()
                .map_err(|_| DbError::ServerState(format!("invalid {KEY}: {value:?}")))
        })
        .await
    }

    /// Reads through the gameplay read pool.
    pub async fn read<T, F>(&self, f: F) -> Result<T, DbError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T, DbError> + Send + 'static,
    {
        self.inner.reads.run(f).await
    }

    /// Reads through the isolated panel pool so admin queries cannot starve gameplay.
    pub async fn read_panel<T, F>(&self, f: F) -> Result<T, DbError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T, DbError> + Send + 'static,
    {
        self.inner.panel_reads.run(f).await
    }

    pub fn metrics(&self) -> MetricsSnapshot {
        self.inner.metrics.snapshot()
    }

    /// Waits for every queued write to commit. Used by tests and graceful shutdown.
    pub async fn flush(&self) -> Result<(), DbError> {
        self.write(|_| Ok(())).await
    }
}

fn configure(conn: &Connection, config: &DbConfig, read_only: bool) -> Result<(), DbError> {
    conn.busy_timeout(config.busy_timeout)?;
    conn.execute_batch(
        "PRAGMA journal_mode=WAL;
         PRAGMA synchronous=FULL;
         PRAGMA foreign_keys=ON;
         PRAGMA temp_store=MEMORY;",
    )?;
    if read_only {
        conn.execute_batch("PRAGMA query_only=ON;")?;
    }
    Ok(())
}

fn restrict_db_files(path: &std::path::Path) -> std::io::Result<()> {
    ro3_private_files::restrict_private_file_if_exists(path)?;
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut sidecar = path.as_os_str().to_os_string();
        sidecar.push(suffix);
        ro3_private_files::restrict_private_file_if_exists(std::path::Path::new(&sidecar))?;
    }
    Ok(())
}

fn validate_guild_challenge_schema(tx: &Transaction<'_>) -> Result<(), DbError> {
    let columns: Vec<(String, String, i32)> = tx
        .prepare("SELECT name, type, pk FROM pragma_table_info('guild_challenge') ORDER BY cid")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    if columns
        .iter()
        .map(|(name, kind, pk)| (name.as_str(), kind.to_ascii_uppercase(), *pk))
        .collect::<Vec<_>>()
        != vec![
            ("guild_id", "INTEGER".to_owned(), 1),
            ("payload", "BLOB".to_owned(), 0),
        ]
    {
        return Err(DbError::SchemaMigration(
            "guild_challenge has an unexpected schema".into(),
        ));
    }
    let foreign_keys: Vec<(String, String, String, String)> = tx
        .prepare(
            "SELECT \"table\", \"from\", \"to\", on_delete FROM pragma_foreign_key_list('guild_challenge')",
        )?
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let expected = vec![(
        "guild".to_owned(),
        "guild_id".to_owned(),
        "id".to_owned(),
        "CASCADE".to_owned(),
    )];
    if foreign_keys != expected {
        return Err(DbError::SchemaMigration(
            "guild_challenge must have only guild(guild_id) -> guild(id) ON DELETE CASCADE".into(),
        ));
    }
    Ok(())
}

fn validate_guild_challenge_reward_schema(
    tx: &Transaction<'_>,
    include_item_binding: bool,
) -> Result<(), DbError> {
    let mut item_columns = vec![
        ("role_id", "INTEGER", 1),
        ("guid", "INTEGER", 2),
        ("entry", "INTEGER", 0),
        ("stack", "INTEGER", 0),
        ("pack", "INTEGER", 0),
        ("sort", "INTEGER", 0),
        ("expire_tm", "INTEGER", 0),
        ("is_locked", "INTEGER", 0),
        ("grid", "INTEGER", 0),
        ("attrs", "TEXT", 0),
        ("enchantments", "TEXT", 0),
    ];
    if include_item_binding {
        item_columns.extend([("bind_type", "INTEGER", 0), ("bind_expire", "INTEGER", 0)]);
    }
    let expected = [
        ("item", item_columns),
        (
            "role_guild_challenge",
            vec![("role_id", "INTEGER", 1), ("payload", "BLOB", 0)],
        ),
        (
            "guild_challenge_attempt",
            vec![
                ("attempt_id", "TEXT", 1),
                ("guild_id", "INTEGER", 0),
                ("season", "INTEGER", 0),
                ("cycle", "INTEGER", 0),
                ("difficulty", "INTEGER", 0),
                ("stage", "INTEGER", 0),
                ("won", "INTEGER", 0),
                ("payload", "BLOB", 0),
            ],
        ),
    ];
    for (table, expected) in expected {
        let mut statement =
            tx.prepare("SELECT name, type, pk FROM pragma_table_info(?1) ORDER BY cid")?;
        let columns = statement
            .query_map([table], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i32>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let actual = columns
            .iter()
            .map(|(name, kind, pk)| (name.as_str(), kind.to_ascii_uppercase(), *pk))
            .collect::<Vec<_>>();
        let expected = expected
            .into_iter()
            .map(|(name, kind, pk)| (name, kind.to_string(), pk))
            .collect::<Vec<_>>();
        if actual != expected {
            return Err(DbError::SchemaMigration(format!(
                "{table} has an unexpected schema: actual={actual:?}, expected={expected:?}"
            )));
        }
    }
    let attempt_foreign_keys: i32 = tx.query_row(
        "SELECT COUNT(*) FROM pragma_foreign_key_list('guild_challenge_attempt')",
        [],
        |row| row.get(0),
    )?;
    if attempt_foreign_keys != 0 {
        return Err(DbError::SchemaMigration(
            "guild_challenge_attempt must not cascade with guild or role deletion".into(),
        ));
    }
    let foreign_keys: i32 = tx.query_row(
        "SELECT COUNT(*) FROM pragma_foreign_key_list('role_guild_challenge')",
        [],
        |row| row.get(0),
    )?;
    let foreign_key: Option<(String, String, String)> = tx
        .query_row(
            "SELECT \"table\", \"from\", \"to\" FROM pragma_foreign_key_list('role_guild_challenge')",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    if foreign_keys != 1
        || foreign_key
            .as_ref()
            .map(|(table, from, to)| (table.as_str(), from.as_str(), to.as_str()))
            != Some(("role", "role_id", "id"))
    {
        return Err(DbError::SchemaMigration(
            "role_guild_challenge must reference role(role_id) -> role(id)".into(),
        ));
    }
    Ok(())
}

fn validate_content_state_schema(
    tx: &Transaction<'_>,
    include_life_job: bool,
    include_timed_battle: bool,
    include_guild_challenge: bool,
    include_guild_challenge_rewards: bool,
    include_item_binding: bool,
) -> Result<(), DbError> {
    if include_guild_challenge_rewards {
        validate_guild_challenge_reward_schema(tx, include_item_binding)?;
    }
    if include_guild_challenge {
        validate_guild_challenge_schema(tx)?;
    }
    let mut tables = vec![
        (
            "role_wild_afk",
            vec![("role_id", "INTEGER", 1), ("payload", "BLOB", 0)],
        ),
        (
            "role_life",
            vec![
                ("role_id", "INTEGER", 1),
                ("restrict_payload", "BLOB", 0),
                ("runtime_payload", "BLOB", 0),
            ],
        ),
    ];
    if include_life_job {
        tables.push((
            "role_life_job",
            vec![("role_id", "INTEGER", 1), ("payload", "BLOB", 0)],
        ));
    }
    if include_timed_battle {
        tables.push((
            "role_timed_battle",
            vec![("role_id", "INTEGER", 1), ("payload", "BLOB", 0)],
        ));
        tables.push((
            "timed_battle_obligation",
            vec![
                ("source_key", "TEXT", 1),
                ("match_id", "INTEGER", 0),
                ("entry", "INTEGER", 0),
                ("role_id", "INTEGER", 0),
                ("grants", "BLOB", 0),
                ("costs", "BLOB", 0),
                ("next_state", "BLOB", 0),
                ("result", "BLOB", 0),
                ("delivered", "INTEGER", 0),
            ],
        ));
    }
    for (table, expected) in tables {
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
            [table],
            |row| row.get(0),
        )?;
        if !exists {
            return Err(DbError::SchemaMigration(format!(
                "{table} table is missing; cannot validate content state"
            )));
        }
        let mut statement =
            tx.prepare("SELECT name, type, pk FROM pragma_table_info(?1) ORDER BY cid")?;
        let columns = statement
            .query_map([table], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i32>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let actual = columns
            .iter()
            .map(|(name, kind, pk)| (name.as_str(), kind.to_ascii_uppercase(), *pk))
            .collect::<Vec<_>>();
        let expected = expected
            .into_iter()
            .map(|(name, kind, pk)| (name, kind.to_string(), pk))
            .collect::<Vec<_>>();
        if actual != expected {
            return Err(DbError::SchemaMigration(format!(
                "{table} has an unexpected content-state schema"
            )));
        }
        let foreign_key_count: i32 = tx.query_row(
            "SELECT COUNT(*) FROM pragma_foreign_key_list(?1)",
            [table],
            |row| row.get(0),
        )?;
        let foreign_key: Option<(String, String, String)> = tx
            .query_row(
                "SELECT \"table\", \"from\", \"to\" FROM pragma_foreign_key_list(?1)",
                [table],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        if foreign_key_count != 1
            || foreign_key
                .as_ref()
                .map(|(table, from, to)| (table.as_str(), from.as_str(), to.as_str()))
                != Some(("role", "role_id", "id"))
        {
            return Err(DbError::SchemaMigration(format!(
                "{table} must reference role(role_id) -> role(id)"
            )));
        }
        let duplicates: i32 = tx.query_row(
            &format!("SELECT COUNT(*) - COUNT(DISTINCT role_id) FROM {table}"),
            [],
            |row| row.get(0),
        )?;
        if duplicates != 0 {
            return Err(DbError::SchemaMigration(format!(
                "{table} contains duplicate role rows"
            )));
        }
    }
    Ok(())
}

fn table_has_column(tx: &Transaction<'_>, table: &str, column: &str) -> Result<bool, DbError> {
    Ok(tx.query_row(
        "SELECT COUNT(*) FROM pragma_table_info(?1) WHERE name = ?2",
        [table, column],
        |row| row.get::<_, i32>(0),
    )? > 0)
}

fn migrate(conn: &mut Connection) -> Result<(), DbError> {
    let version: i32 = conn.query_row("PRAGMA user_version;", [], |row| row.get(0))?;
    if version > SCHEMA_VERSION {
        return Err(DbError::SchemaTooNew(version));
    }
    if version >= 54 {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if version == SCHEMA_VERSION {
            validate_guild_challenge_auction_schema(&tx)?;
            tx.execute_batch(dungeon_auction::DUNGEON_AUCTION_SCHEMA_SQL)?;
            tx.execute_batch(dungeon_auction::GUILD_LEAGUE_AUCTION_SCHEMA_SQL)?;
            tx.execute_batch(market::PREORDER_SCHEMA_SQL)?;
            tx.execute_batch(appearance::APPEARANCE_SCHEMA_SQL)?;
            tx.execute_batch(character_growth::CHARACTER_GROWTH_SCHEMA_SQL)?;
            tx.execute_batch(social_growth::SOCIAL_SCHEMA_SQL)?;
            if !table_has_column(&tx, "role_appearance", "career_special")? {
                tx.execute_batch("ALTER TABLE role_appearance ADD COLUMN career_special BLOB NOT NULL DEFAULT X'';")?;
            }
            let has_pet_books = tx.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('role_character_growth') WHERE name = 'pet_books'",
                [],
                |row| row.get::<_, i32>(0),
            )? > 0;
            if !has_pet_books {
                tx.execute_batch("ALTER TABLE role_character_growth ADD COLUMN pet_books TEXT NOT NULL DEFAULT '{}';")?;
            }
            let has_paragon_progress = tx.query_row("SELECT COUNT(*) FROM pragma_table_info('role_character_growth') WHERE name = 'paragon_level'", [], |row| row.get::<_, i32>(0))? > 0;
            if !has_paragon_progress {
                tx.execute_batch("ALTER TABLE role_character_growth ADD COLUMN paragon_level INTEGER NOT NULL DEFAULT 1; ALTER TABLE role_character_growth ADD COLUMN paragon_exp INTEGER NOT NULL DEFAULT 0;")?;
            }
        }
        validate_content_state_schema(
            &tx,
            version >= 55,
            version >= 56,
            version >= 57,
            version >= 58,
            version >= 61,
        )?;
        if version == SCHEMA_VERSION {
            tx.commit()?;
            return Ok(());
        }
        tx.commit()?;
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if version < 1 {
        tx.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS account (
                name          TEXT PRIMARY KEY,
                password_hash BLOB NOT NULL,
                salt          BLOB NOT NULL,
                created_utc   TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS account_name_nocase ON account(name COLLATE NOCASE);

            CREATE TABLE IF NOT EXISTS auth_token (
                token       TEXT PRIMARY KEY,
                kind        TEXT NOT NULL,
                account     TEXT NOT NULL,
                expires_utc INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS auth_token_account ON auth_token(account);

            CREATE TABLE IF NOT EXISTS account_ban (
                account     TEXT PRIMARY KEY,
                reason      TEXT NOT NULL DEFAULT '',
                banned_utc  TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS role (
                id              INTEGER PRIMARY KEY AUTOINCREMENT,
                account         TEXT NOT NULL,
                area            INTEGER NOT NULL,
                name            TEXT NOT NULL UNIQUE COLLATE NOCASE,
                sex             INTEGER NOT NULL,
                career          INTEGER NOT NULL,
                level           INTEGER NOT NULL DEFAULT 1,
                hair            INTEGER NOT NULL DEFAULT 0,
                create_time     INTEGER NOT NULL,
                last_login_time INTEGER NOT NULL,
                scene_entry     INTEGER NOT NULL,
                pos_x           REAL NOT NULL,
                pos_y           REAL NOT NULL DEFAULT 0,
                pos_z           REAL NOT NULL,
                face            REAL NOT NULL DEFAULT 0,
                settings        BLOB
            );
            CREATE INDEX IF NOT EXISTS role_account ON role(account);

            CREATE TABLE IF NOT EXISTS server_state (
                key   TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS login_audit (
                id        INTEGER PRIMARY KEY AUTOINCREMENT,
                account   TEXT NOT NULL,
                source    TEXT NOT NULL,
                address   TEXT NOT NULL,
                ok        INTEGER NOT NULL,
                at_utc    INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS login_audit_account ON login_audit(account, at_utc);
            "#,
        )?;
    }
    if version < 2 {
        // Allocated base stats STR..LUK (`RoleProgress.Stats`, default 1 each).
        // A partially migrated or rewound v1 database may already contain one or
        // more of these columns; replaying v2 must remain idempotent.
        for column in [
            "stat_str", "stat_agi", "stat_vit", "stat_int", "stat_dex", "stat_luk",
        ] {
            let has_column = tx.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('role') WHERE name = ?1",
                [column],
                |row| row.get::<_, i32>(0),
            )? > 0;
            if !has_column {
                tx.execute_batch(&format!(
                    "ALTER TABLE role ADD COLUMN {column} INTEGER NOT NULL DEFAULT 1;"
                ))?;
            }
        }
    }
    if version < 3 {
        // Level progression (`RoleProgress.Exp`/`JobLevel`/`JobExp`/`BonusPoints`) and the
        // 5067 stat-plan blob (`StatPlanState.Info`; the active plan stays in stat_*).
        for (column, definition) in [
            ("exp", "INTEGER NOT NULL DEFAULT 0"),
            ("job_level", "INTEGER NOT NULL DEFAULT 1"),
            ("job_exp", "INTEGER NOT NULL DEFAULT 0"),
            ("bonus_points", "INTEGER NOT NULL DEFAULT 0"),
            ("stat_plans", "BLOB"),
        ] {
            let has_column = tx.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('role') WHERE name = ?1",
                [column],
                |row| row.get::<_, i32>(0),
            )? > 0;
            if !has_column {
                tx.execute_batch(&format!(
                    "ALTER TABLE role ADD COLUMN {column} {definition};"
                ))?;
            }
        }
    }
    if version < 4 {
        // The role's bag (`Accounts/ItemStore.cs`): one row per item instance. The pack and
        // sort columns are the 5009 DBPackInfo contents; `expire_tm` is 0 for a permanent item.
        tx.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS item (
                role_id   INTEGER NOT NULL,
                guid      INTEGER NOT NULL,
                entry     INTEGER NOT NULL,
                stack     INTEGER NOT NULL,
                pack      INTEGER NOT NULL,
                sort      INTEGER NOT NULL,
                expire_tm INTEGER NOT NULL DEFAULT 0,
                is_locked INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY(role_id, guid)
            );
            CREATE INDEX IF NOT EXISTS item_role ON item(role_id, pack, sort);
            "#,
        )?;
    }
    if version < 5 {
        // The currency map of `DBItemsInfo.currency`: one balance per item entry.
        tx.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS currency (
                role_id INTEGER NOT NULL,
                entry   INTEGER NOT NULL,
                amount  INTEGER NOT NULL,
                PRIMARY KEY(role_id, entry)
            );
            "#,
        )?;
    }
    if version < 6 {
        // The equipment grid (`InvItem.Grid`): 0 is the bag, 1..8 the worn slots of pack 2.
        tx.execute_batch(
            r#"
            ALTER TABLE item ADD COLUMN grid INTEGER NOT NULL DEFAULT 0;
            "#,
        )?;
    }
    if version < 7 {
        // Numeric ItemBaseInfo.itemInfos (`InvItem.Attrs`): rolled stats, entries and specials.
        tx.execute_batch(
            r#"
            ALTER TABLE item ADD COLUMN attrs TEXT;
            "#,
        )?;
    }
    if version < 8 {
        // Auto-decompose filters (`Profile.AutoDecompose`), published in 5009 field 80.
        tx.execute_batch(
            r#"
            ALTER TABLE role ADD COLUMN auto_decompose BLOB;
            "#,
        )?;
    }
    if version < 9 {
        // Current and historical player power (`PowerService.Record`), four big-endian int64s.
        tx.execute_batch(
            r#"
            ALTER TABLE role ADD COLUMN power_record BLOB;
            "#,
        )?;
    }
    if version < 10 {
        // Per-grid strength, refine and refine luck (`CharacterService.EquipLevels`).
        tx.execute_batch(
            r#"
            ALTER TABLE role ADD COLUMN equip_levels BLOB;
            "#,
        )?;
    }
    if version < 11 {
        // Per-instance equipment enchantments (`InvItem.Enchantments`), keyed by row id.
        tx.execute_batch(
            r#"
            ALTER TABLE item ADD COLUMN enchantments TEXT;
            "#,
        )?;
    }
    if version < 12 {
        // Saved equipment-card layouts (`CardService`'s DBStorageHoleInfo protobuf blob).
        tx.execute_batch(
            r#"
            ALTER TABLE role ADD COLUMN card_plans BLOB;
            "#,
        )?;
    }
    if version < 13 {
        tx.execute_batch("ALTER TABLE role ADD COLUMN shop BLOB;")?;
    }
    if version < 14 {
        tx.execute_batch(
            r#"
            CREATE TABLE party (
                team_id          INTEGER PRIMARY KEY,
                revision         INTEGER NOT NULL,
                leader           INTEGER NOT NULL,
                created          INTEGER NOT NULL,
                target_id        INTEGER NOT NULL,
                min_battle_point INTEGER NOT NULL,
                description      TEXT NOT NULL,
                area             TEXT NOT NULL,
                play_book_id     INTEGER NOT NULL
            );
            CREATE TABLE party_member (
                guid       INTEGER PRIMARY KEY REFERENCES role(id),
                team_id    INTEGER NOT NULL REFERENCES party(team_id) ON DELETE CASCADE,
                team_index INTEGER NOT NULL CHECK(team_index BETWEEN 0 AND 4),
                joined     INTEGER NOT NULL,
                card       TEXT NOT NULL,
                UNIQUE(team_id, team_index)
            );
            "#,
        )?;
    }
    if version < 15 {
        // A database may have been rewound by an older test/tool that only lowered
        // `user_version`; do not fail if the column is already present.
        let has_task_book = tx.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('role') WHERE name = 'task_book'",
            [],
            |row| row.get::<_, i32>(0),
        )? > 0;
        if !has_task_book {
            tx.execute_batch("ALTER TABLE role ADD COLUMN task_book BLOB;")?;
        }
    }
    if version < 16 {
        // Social storage is local to ro3-db: bidirectional friend links,
        // directional applications, and one opaque mailbox blob per role.
        tx.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS friend_link (
                owner    INTEGER NOT NULL,
                other    INTEGER NOT NULL,
                since    INTEGER NOT NULL,
                intimacy INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY(owner, other)
            );
            CREATE TABLE IF NOT EXISTS friend_application (
                target   INTEGER NOT NULL,
                applicant INTEGER NOT NULL,
                created  INTEGER NOT NULL,
                PRIMARY KEY(target, applicant)
            );
            CREATE TABLE IF NOT EXISTS mailbox (
                role_id INTEGER PRIMARY KEY,
                payload BLOB NOT NULL
            );
            "#,
        )?;
    }
    if version < 17 {
        // Core economy receipt storage. Asset legs and the upstream retention
        // extensions are deliberately outside this slice.
        tx.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS economy_meta (
                singleton INTEGER PRIMARY KEY CHECK(singleton=1),
                realm_id TEXT NOT NULL UNIQUE,
                next_sequence INTEGER NOT NULL CHECK(next_sequence>=0),
                retained_floor INTEGER NOT NULL DEFAULT 0 CHECK(retained_floor=0)
            );
            CREATE TABLE IF NOT EXISTS operation_receipt (
                operation_id TEXT PRIMARY KEY,
                realm_id TEXT NOT NULL,
                commit_seq INTEGER NOT NULL UNIQUE,
                actor_account TEXT NOT NULL,
                actor_role INTEGER NOT NULL,
                command_kind TEXT NOT NULL,
                request_fingerprint TEXT NOT NULL,
                intent_hash TEXT NOT NULL,
                intent_payload BLOB NOT NULL,
                source_key TEXT NOT NULL UNIQUE,
                recorded_utc_ms INTEGER NOT NULL,
                effective_utc_ms INTEGER NOT NULL,
                outcome BLOB NOT NULL,
                child_receipts BLOB NOT NULL,
                before_revisions TEXT NOT NULL,
                after_revisions TEXT NOT NULL,
                leg_count INTEGER NOT NULL CHECK(leg_count>=0 AND (command_kind<>'npc-shop-buy' OR leg_count>0))
            );
            CREATE TABLE IF NOT EXISTS operation_source (
                realm_id TEXT NOT NULL,
                source_key TEXT NOT NULL,
                operation_id TEXT NOT NULL,
                PRIMARY KEY(realm_id,source_key),
                FOREIGN KEY(operation_id) REFERENCES operation_receipt(operation_id)
            );
            CREATE INDEX IF NOT EXISTS operation_source_key ON operation_source(source_key);
            "#,
        )?;
        let mut realm_bytes = [0_u8; 16];
        rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut realm_bytes);
        let realm_id = hex::encode(realm_bytes);
        tx.execute(
            "INSERT OR IGNORE INTO economy_meta(singleton,realm_id,next_sequence,retained_floor)
             VALUES(1,?1,0,0)",
            [realm_id],
        )?;
    }
    if version < 18 {
        for column in ["season_talent", "new_activity_info"] {
            let has_column = tx.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('role') WHERE name = ?1",
                [column],
                |row| row.get::<_, i32>(0),
            )? > 0;
            if !has_column {
                tx.execute_batch(&format!("ALTER TABLE role ADD COLUMN {column} BLOB;"))?;
            }
        }
    }
    if version < 19 {
        for column in ["daily_activity", "stage_rewards", "growth_class"] {
            let has_column = tx.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('role') WHERE name = ?1",
                [column],
                |row| row.get::<_, i32>(0),
            )? > 0;
            if !has_column {
                tx.execute_batch(&format!("ALTER TABLE role ADD COLUMN {column} BLOB;"))?;
            }
        }
    }
    if version < 20 {
        let has_column = tx.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('role') WHERE name = 'skill_info'",
            [],
            |row| row.get::<_, i32>(0),
        )? > 0;
        if !has_column {
            tx.execute_batch("ALTER TABLE role ADD COLUMN skill_info BLOB;")?;
        }
    }
    if version < 21 {
        // Offline private-message outbox. Payloads stay opaque here; the world
        // layer owns the Tencent.IM protobuf contract.
        tx.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS private_chat (
                message_id TEXT PRIMARY KEY,
                sender_id INTEGER NOT NULL,
                recipient_id INTEGER NOT NULL,
                payload BLOB NOT NULL,
                send_time INTEGER NOT NULL,
                delivered INTEGER NOT NULL DEFAULT 0 CHECK(delivered IN (0, 1))
            );
            CREATE INDEX IF NOT EXISTS private_chat_recipient
                ON private_chat(recipient_id, sender_id, delivered, send_time);
            "#,
        )?;
    }
    if version < 22 {
        let has_column = tx.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('role') WHERE name = 'dungeon_state'",
            [],
            |row| row.get::<_, i32>(0),
        )? > 0;
        if !has_column {
            tx.execute_batch("ALTER TABLE role ADD COLUMN dungeon_state BLOB;")?;
        }
    }
    if version < 23 {
        let has_column = tx.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('role') WHERE name = 'guild_id'",
            [],
            |row| row.get::<_, i32>(0),
        )? > 0;
        if !has_column {
            tx.execute_batch("ALTER TABLE role ADD COLUMN guild_id INTEGER NOT NULL DEFAULT 0;")?;
        }
        tx.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS guild (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL UNIQUE COLLATE NOCASE,
                announce TEXT NOT NULL DEFAULT '',
                icon BLOB NOT NULL,
                leader_id INTEGER NOT NULL REFERENCES role(id),
                created INTEGER NOT NULL,
                status INTEGER NOT NULL DEFAULT 2
            );
            CREATE TABLE IF NOT EXISTS guild_member (
                guild_id INTEGER NOT NULL REFERENCES guild(id) ON DELETE CASCADE,
                role_id INTEGER PRIMARY KEY REFERENCES role(id),
                name TEXT NOT NULL,
                career INTEGER NOT NULL,
                level INTEGER NOT NULL,
                power INTEGER NOT NULL DEFAULT 0,
                joined INTEGER NOT NULL,
                official INTEGER NOT NULL,
                last_login INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS guild_member_guild ON guild_member(guild_id, joined);
            "#,
        )?;
    }
    if version < 24 {
        tx.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS guild_application (
                guild_id INTEGER NOT NULL REFERENCES guild(id) ON DELETE CASCADE,
                role_id INTEGER PRIMARY KEY REFERENCES role(id),
                name TEXT NOT NULL,
                career INTEGER NOT NULL,
                level INTEGER NOT NULL,
                power INTEGER NOT NULL DEFAULT 0,
                applied INTEGER NOT NULL,
                UNIQUE(guild_id, role_id)
            );
            CREATE INDEX IF NOT EXISTS guild_application_guild
                ON guild_application(guild_id, applied);
            "#,
        )?;
    }
    if version < 25 {
        tx.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS guild_permission (
                guild_id INTEGER NOT NULL REFERENCES guild(id) ON DELETE CASCADE,
                official INTEGER NOT NULL,
                right_id INTEGER NOT NULL,
                PRIMARY KEY(guild_id, official, right_id)
            );
            CREATE TABLE IF NOT EXISTS guild_log (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                guild_id INTEGER NOT NULL REFERENCES guild(id) ON DELETE CASCADE,
                kind INTEGER NOT NULL,
                cfg_id INTEGER NOT NULL,
                players TEXT NOT NULL,
                param TEXT NOT NULL,
                time INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS guild_log_guild ON guild_log(guild_id, kind, id);
            "#,
        )?;
    }
    if version < 26 {
        tx.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS dungeon_entitlement (
                run_key TEXT NOT NULL,
                role_id INTEGER NOT NULL REFERENCES role(id),
                settled_at INTEGER NOT NULL,
                PRIMARY KEY(run_key, role_id)
            );
            "#,
        )?;
    }
    if version < 27 {
        tx.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS dungeon_settlement_journal (
                run_key TEXT NOT NULL,
                role_id INTEGER NOT NULL REFERENCES role(id),
                payload BLOB NOT NULL,
                created INTEGER NOT NULL,
                PRIMARY KEY(run_key, role_id)
            );
            "#,
        )?;
    }
    if version < 28 {
        // Founding responders share `guild_application`: kind 0 is a normal enter application,
        // kind 1 a response to a guild being founded. A role may wait in several foundings at
        // once, so the v24 role-keyed table is rebuilt with a (guild_id, role_id) key. Normal
        // callers keep their one-application-per-role behavior in `GuildStore::apply`.
        let has_kind = tx.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('guild_application') WHERE name = 'kind'",
            [],
            |row| row.get::<_, i32>(0),
        )? > 0;
        if !has_kind {
            tx.execute_batch(
                r#"
                DROP INDEX IF EXISTS guild_application_guild;
                ALTER TABLE guild_application RENAME TO guild_application_v27;
                CREATE TABLE guild_application (
                    guild_id INTEGER NOT NULL REFERENCES guild(id) ON DELETE CASCADE,
                    role_id INTEGER NOT NULL REFERENCES role(id),
                    name TEXT NOT NULL,
                    career INTEGER NOT NULL,
                    level INTEGER NOT NULL,
                    power INTEGER NOT NULL DEFAULT 0,
                    applied INTEGER NOT NULL,
                    kind INTEGER NOT NULL DEFAULT 0 CHECK(kind IN (0, 1)),
                    PRIMARY KEY(guild_id, role_id)
                );
                INSERT INTO guild_application(
                    guild_id, role_id, name, career, level, power, applied, kind
                )
                SELECT guild_id, role_id, name, career, level, power, applied, 0
                FROM guild_application_v27;
                DROP TABLE guild_application_v27;
                "#,
            )?;
        }
        tx.execute_batch(
            r#"
            CREATE INDEX IF NOT EXISTS guild_application_guild
                ON guild_application(guild_id, kind, applied);
            CREATE INDEX IF NOT EXISTS guild_application_role
                ON guild_application(role_id, kind);
            "#,
        )?;
        for (column, definition) in [
            ("helper_deadline", "INTEGER NOT NULL DEFAULT 0"),
            ("auto_create_helper", "INTEGER NOT NULL DEFAULT 0"),
            ("founding_item", "INTEGER NOT NULL DEFAULT 0"),
            ("founding_count", "INTEGER NOT NULL DEFAULT 0"),
        ] {
            let has_column = tx.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('guild') WHERE name = ?1",
                [column],
                |row| row.get::<_, i32>(0),
            )? > 0;
            if !has_column {
                tx.execute_batch(&format!(
                    "ALTER TABLE guild ADD COLUMN {column} {definition};"
                ))?;
            }
        }
    }
    if version < 29 {
        tx.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS territory_ownership(
                zone_id INTEGER PRIMARY KEY,
                guild_id INTEGER NOT NULL,
                changed INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS territory_ownership_guild
                ON territory_ownership(guild_id, zone_id);
            "#,
        )?;
    }
    if version < 30 {
        // Territory auction escrow (`FactionWorldService.Auctions.cs`). Guilds keep two
        // treasuries so refunds return to the treasury a bid was originally escrowed from.
        for (column, definition) in [
            ("auction_materials", "INTEGER NOT NULL DEFAULT 0"),
            ("materials", "INTEGER NOT NULL DEFAULT 0"),
        ] {
            let has_column = tx.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('guild') WHERE name = ?1",
                [column],
                |row| row.get::<_, i32>(0),
            )? > 0;
            if !has_column {
                tx.execute_batch(&format!(
                    "ALTER TABLE guild ADD COLUMN {column} {definition};"
                ))?;
            }
        }
        tx.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS territory_auction_round(
                round_id  INTEGER PRIMARY KEY,
                final_end INTEGER NOT NULL,
                settled   INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE IF NOT EXISTS territory_auction_zone(
                round_id   INTEGER NOT NULL,
                zone_id    INTEGER NOT NULL,
                seat_count INTEGER NOT NULL,
                PRIMARY KEY(round_id, zone_id)
            );
            CREATE TABLE IF NOT EXISTS territory_auction_bid(
                round_id  INTEGER NOT NULL,
                zone_id   INTEGER NOT NULL,
                guild_id  INTEGER NOT NULL,
                amount    INTEGER NOT NULL,
                bid_time  INTEGER NOT NULL,
                legacy    INTEGER NOT NULL DEFAULT 0,
                occupier  INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY(round_id, zone_id, guild_id)
            );
            CREATE INDEX IF NOT EXISTS territory_auction_bid_guild
                ON territory_auction_bid(guild_id, round_id);
            CREATE INDEX IF NOT EXISTS territory_auction_bid_round
                ON territory_auction_bid(round_id, zone_id);
            "#,
        )?;
    }
    if version < 31 {
        tx.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS territory_auction_auto(
                round_id INTEGER NOT NULL,
                guild_id INTEGER NOT NULL,
                zone_id INTEGER NOT NULL,
                initial_bid INTEGER NOT NULL,
                max_bid INTEGER NOT NULL,
                style INTEGER NOT NULL,
                state INTEGER NOT NULL,
                next_bid INTEGER NOT NULL,
                creator INTEGER NOT NULL,
                PRIMARY KEY(round_id, guild_id)
            );
            CREATE INDEX IF NOT EXISTS territory_auction_auto_due
                ON territory_auction_auto(state, next_bid, round_id);
            "#,
        )?;
    }
    if version < 32 {
        tx.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS territory_queue(
                role_id INTEGER PRIMARY KEY,
                zone_id INTEGER NOT NULL,
                scene_entry INTEGER NOT NULL,
                x REAL NOT NULL,
                y REAL NOT NULL,
                z REAL NOT NULL,
                joined INTEGER NOT NULL,
                enter_at INTEGER NOT NULL DEFAULT 0,
                away_since INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS territory_queue_zone
                ON territory_queue(zone_id, joined);
            "#,
        )?;
    }
    if version < 33 {
        tx.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS territory_reward(
                instance_id INTEGER NOT NULL,
                role_id INTEGER NOT NULL,
                payload BLOB NOT NULL,
                created INTEGER NOT NULL,
                PRIMARY KEY(instance_id, role_id)
            );
            CREATE INDEX IF NOT EXISTS territory_reward_role
                ON territory_reward(role_id, instance_id);
            "#,
        )?;
    }
    if version < 34 {
        tx.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS guild_tech(
                guild_id INTEGER NOT NULL,
                season INTEGER NOT NULL,
                tech_id INTEGER NOT NULL,
                level INTEGER NOT NULL,
                PRIMARY KEY(guild_id, season, tech_id)
            );
            "#,
        )?;
    }
    if version < 35 {
        tx.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS guild_building(
                guild_id INTEGER NOT NULL,
                building_type INTEGER NOT NULL,
                level INTEGER NOT NULL,
                PRIMARY KEY(guild_id, building_type)
            );
            "#,
        )?;
    }
    if version < 36 {
        let has_column = tx.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('guild') WHERE name = 'contribution'",
            [],
            |row| row.get::<_, i32>(0),
        )? > 0;
        if !has_column {
            tx.execute_batch(
                "ALTER TABLE guild ADD COLUMN contribution INTEGER NOT NULL DEFAULT 0;",
            )?;
        }
        let has_column = tx.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('guild_building') WHERE name = 'end_time'",
            [],
            |row| row.get::<_, i32>(0),
        )? > 0;
        if !has_column {
            tx.execute_batch(
                "ALTER TABLE guild_building ADD COLUMN end_time INTEGER NOT NULL DEFAULT 0;",
            )?;
        }
    }
    if version < 37 {
        tx.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS guild_league_entry(
                tournament_index INTEGER NOT NULL,
                guild_id INTEGER NOT NULL,
                strength INTEGER NOT NULL,
                rank INTEGER NOT NULL,
                PRIMARY KEY(tournament_index, guild_id)
            );
            CREATE INDEX IF NOT EXISTS guild_league_entry_rank
                ON guild_league_entry(tournament_index, rank);
            "#,
        )?;
    }
    if version < 38 {
        tx.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS guild_league_pair(
                tournament_index INTEGER NOT NULL,
                tier INTEGER NOT NULL,
                group_order INTEGER NOT NULL,
                pair_order INTEGER NOT NULL,
                blue_guild_id INTEGER NOT NULL,
                red_guild_id INTEGER NOT NULL,
                PRIMARY KEY(tournament_index, tier, group_order, pair_order)
            );
            CREATE INDEX IF NOT EXISTS guild_league_pair_guild
                ON guild_league_pair(tournament_index, blue_guild_id, red_guild_id);
            "#,
        )?;
    }
    if version < 39 {
        tx.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS guild_league_outcome(
                tournament_index INTEGER NOT NULL,
                round INTEGER NOT NULL,
                pair_order INTEGER NOT NULL,
                winner_guild_id INTEGER NOT NULL,
                loser_guild_id INTEGER NOT NULL,
                ended INTEGER NOT NULL,
                PRIMARY KEY(tournament_index, round, pair_order)
            );
            "#,
        )?;
    }
    if version < 40 {
        for (column, definition) in [
            ("activity_week", "INTEGER NOT NULL DEFAULT 0"),
            ("cur_activity", "INTEGER NOT NULL DEFAULT 0"),
            ("last_activity", "INTEGER NOT NULL DEFAULT 0"),
            ("funds", "INTEGER NOT NULL DEFAULT 0"),
            ("prestige", "INTEGER NOT NULL DEFAULT 0"),
        ] {
            let has_column = tx.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('guild') WHERE name = ?1",
                [column],
                |row| row.get::<_, i32>(0),
            )? > 0;
            if !has_column {
                tx.execute_batch(&format!(
                    "ALTER TABLE guild ADD COLUMN {column} {definition};"
                ))?;
            }
        }
    }
    if version < 41 {
        for (column, definition) in [
            ("broad_email_day", "INTEGER NOT NULL DEFAULT 0"),
            ("broad_email_count", "INTEGER NOT NULL DEFAULT 0"),
            ("next_broad_email_ms", "INTEGER NOT NULL DEFAULT 0"),
        ] {
            let has_column = tx.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('guild') WHERE name = ?1",
                [column],
                |row| row.get::<_, i32>(0),
            )? > 0;
            if !has_column {
                tx.execute_batch(&format!(
                    "ALTER TABLE guild ADD COLUMN {column} {definition};"
                ))?;
            }
        }
    }
    if version < 42 {
        tx.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS guild_campfire(
                guild_id INTEGER PRIMARY KEY,
                state BLOB NOT NULL
            );
            "#,
        )?;
    }
    if version < 43 {
        tx.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS guild_caravan_member(
                role_id INTEGER PRIMARY KEY,
                state BLOB NOT NULL,
                revision INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS guild_caravan_version(
                guild_id INTEGER PRIMARY KEY,
                day INTEGER NOT NULL,
                revision INTEGER NOT NULL
            );
            "#,
        )?;
    }
    if version < 44 {
        tx.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS guild_market(
                id INTEGER PRIMARY KEY CHECK(id = 1),
                state BLOB NOT NULL
            );
            "#,
        )?;
    }
    if version < 45 {
        tx.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS war_machine_guild(
                guild_id INTEGER PRIMARY KEY,
                state BLOB NOT NULL
            );
            CREATE TABLE IF NOT EXISTS war_machine_room(
                room_id INTEGER PRIMARY KEY,
                state BLOB NOT NULL
            );
            "#,
        )?;
    }
    if version < 46 {
        tx.execute_batch(territory_escort::TERRITORY_ESCORT_SCHEMA_SQL)?;
    }
    if version < 47 {
        tx.execute_batch(territory_season::TERRITORY_SEASON_SCHEMA_SQL)?;
    }
    if version < 48 {
        tx.execute_batch(league::LEAGUE_SCHEMA_SQL)?;
    }
    if version < 49 {
        let has_column = tx.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('role') WHERE name = 'item_use_times'",
            [],
            |row| row.get::<_, i32>(0),
        )? > 0;
        if !has_column {
            tx.execute_batch("ALTER TABLE role ADD COLUMN item_use_times BLOB;")?;
        }
    }
    if version < 50 {
        tx.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS role_activity_epoch(
                role_id INTEGER PRIMARY KEY REFERENCES role(id) ON DELETE CASCADE,
                daily_epoch INTEGER NOT NULL DEFAULT 0,
                weekly_epoch INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE IF NOT EXISTS guild_right_template(
                right_id INTEGER NOT NULL,
                official INTEGER NOT NULL,
                PRIMARY KEY(right_id, official)
            );
            CREATE TABLE IF NOT EXISTS mvp_player(
                player_id INTEGER PRIMARY KEY REFERENCES role(id) ON DELETE CASCADE,
                first_num INTEGER NOT NULL DEFAULT 0,
                end_num INTEGER NOT NULL DEFAULT 0,
                join_num INTEGER NOT NULL DEFAULT 0,
                team_num INTEGER NOT NULL DEFAULT 0,
                last_time INTEGER NOT NULL DEFAULT 0
            );
            "#,
        )?;
        let has_column = tx.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('guild') WHERE name = 'permissions_initialized'",
            [],
            |row| row.get::<_, i32>(0),
        )? > 0;
        if !has_column {
            tx.execute_batch(
                "ALTER TABLE guild ADD COLUMN permissions_initialized INTEGER NOT NULL DEFAULT 0;",
            )?;
        }
        tx.execute_batch(
            "UPDATE guild SET permissions_initialized=1
             WHERE id IN (SELECT DISTINCT guild_id FROM guild_permission);",
        )?;
    }
    if version < 52 {
        let low_role_id: Option<i64> = tx
            .query_row(
                "SELECT id FROM role WHERE id < ?1 ORDER BY id LIMIT 1",
                [ROLE_ID_SEQUENCE_FLOOR],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(role_id) = low_role_id {
            return Err(DbError::SchemaMigration(format!(
                "legacy role id {role_id} is below the required player-id floor \
                 {ROLE_ID_SEQUENCE_FLOOR}; automatic relocation is unsafe because dependent \
                 rows and opaque role blobs must be preserved. Migrate legacy role IDs \
                 explicitly before upgrading"
            )));
        }
    }
    if version < 51 {
        tx.execute(
            "UPDATE sqlite_sequence SET seq = ?1 WHERE name = 'role' AND seq < ?1",
            [ROLE_ID_SEQUENCE_FLOOR],
        )?;
        tx.execute(
            "INSERT INTO sqlite_sequence(name, seq)
             SELECT 'role', ?1
             WHERE NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'role')",
            [ROLE_ID_SEQUENCE_FLOOR],
        )?;
    }
    if version < 52 {
        let reward_table_exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'territory_reward')",
            [],
            |row| row.get(0),
        )?;
        if !reward_table_exists {
            tx.execute_batch(
                "CREATE TABLE territory_reward(
                    zone_id INTEGER NOT NULL,
                    instance_id INTEGER NOT NULL,
                    role_id INTEGER NOT NULL,
                    payload BLOB NOT NULL,
                    created INTEGER NOT NULL,
                    claimed INTEGER NOT NULL DEFAULT 0 CHECK(claimed IN (0, 1)),
                    PRIMARY KEY(zone_id, instance_id, role_id)
                );",
            )?;
        } else {
            let reward_columns: i32 = tx.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('territory_reward')
                 WHERE name IN ('zone_id', 'claimed')",
                [],
                |row| row.get(0),
            )?;
            if reward_columns == 0 {
                let invalid_legacy_ids: i32 = tx.query_row(
                    "SELECT COUNT(*) FROM territory_reward
                     WHERE instance_id <= 0 OR instance_id > ?1",
                    [i32::MAX as i64],
                    |row| row.get(0),
                )?;
                if invalid_legacy_ids != 0 {
                    return Err(DbError::SchemaMigration(
                        "territory reward outbox contains invalid legacy zone IDs".into(),
                    ));
                }
                tx.execute_batch(
                    "ALTER TABLE territory_reward RENAME TO territory_reward_v51;
                     CREATE TABLE territory_reward(
                         zone_id INTEGER NOT NULL,
                         instance_id INTEGER NOT NULL,
                         role_id INTEGER NOT NULL,
                         payload BLOB NOT NULL,
                         created INTEGER NOT NULL,
                         claimed INTEGER NOT NULL DEFAULT 0 CHECK(claimed IN (0, 1)),
                         PRIMARY KEY(zone_id, instance_id, role_id)
                     );
                     INSERT INTO territory_reward(
                         zone_id, instance_id, role_id, payload, created, claimed
                     )
                     SELECT instance_id, -instance_id, role_id, payload, created, 0
                     FROM territory_reward_v51;
                     DROP TABLE territory_reward_v51;",
                )?;
            } else if reward_columns != 2 {
                return Err(DbError::SchemaMigration(
                    "territory reward outbox has a partial v52 schema".into(),
                ));
            }
        }
        tx.execute_batch(
            "CREATE INDEX IF NOT EXISTS territory_reward_role
             ON territory_reward(role_id, zone_id, instance_id) WHERE claimed = 0;
             CREATE UNIQUE INDEX IF NOT EXISTS territory_reward_instance_role
             ON territory_reward(instance_id, role_id);",
        )?;
    }
    if version < 53 {
        let mvp_table_exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'mvp_player')",
            [],
            |row| row.get(0),
        )?;
        if !mvp_table_exists {
            return Err(DbError::SchemaMigration(
                "mvp_player table is missing; cannot migrate MVP reward banks".into(),
            ));
        }
        for column in ["join_remain", "team_remain", "first_remain", "last_remain"] {
            let has_column = tx.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('mvp_player') WHERE name = ?1",
                [column],
                |row| row.get::<_, i32>(0),
            )? > 0;
            if !has_column {
                tx.execute_batch(&format!(
                    "ALTER TABLE mvp_player ADD COLUMN {column} INTEGER;"
                ))?;
            }
        }
    }
    if version < 54 {
        let role_table_exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'role')",
            [],
            |row| row.get(0),
        )?;
        if !role_table_exists {
            return Err(DbError::SchemaMigration(
                "role table is missing; cannot migrate WildAFK state".into(),
            ));
        }
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS role_wild_afk(
                role_id INTEGER PRIMARY KEY REFERENCES role(id) ON DELETE CASCADE,
                payload BLOB NOT NULL
            );
            CREATE TABLE IF NOT EXISTS role_life(
                role_id INTEGER PRIMARY KEY REFERENCES role(id) ON DELETE CASCADE,
                restrict_payload BLOB NOT NULL,
                runtime_payload BLOB NOT NULL
            );",
        )?;
        let columns: i32 = tx.query_row(
            "SELECT (SELECT COUNT(*) FROM pragma_table_info('role_wild_afk')
                     WHERE name IN ('role_id', 'payload'))
                  + (SELECT COUNT(*) FROM pragma_table_info('role_life')
                     WHERE name IN ('role_id', 'restrict_payload', 'runtime_payload'))",
            [],
            |row| row.get(0),
        )?;
        if columns != 5 {
            return Err(DbError::SchemaMigration(
                "WildAFK/life tables have a partial v54 schema".into(),
            ));
        }
    }
    if version < 55 {
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS role_life_job(
                role_id INTEGER PRIMARY KEY REFERENCES role(id) ON DELETE CASCADE,
                payload BLOB NOT NULL
            );",
        )?;
    }
    if version < 56 {
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS role_timed_battle(
                role_id INTEGER PRIMARY KEY REFERENCES role(id) ON DELETE CASCADE,
                payload BLOB NOT NULL
            );
            CREATE TABLE IF NOT EXISTS timed_battle_obligation (
                source_key TEXT PRIMARY KEY,
                match_id INTEGER NOT NULL,
                entry INTEGER NOT NULL,
                role_id INTEGER NOT NULL REFERENCES role(id) ON DELETE CASCADE,
                grants BLOB NOT NULL,
                costs BLOB NOT NULL,
                next_state BLOB NOT NULL,
                result BLOB NOT NULL,
                delivered INTEGER NOT NULL DEFAULT 0 CHECK(delivered IN (0,1))
            );
            CREATE INDEX IF NOT EXISTS timed_battle_pending_role
                ON timed_battle_obligation(role_id, delivered);",
        )?;
    }
    if version < 57 {
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS guild_challenge(
                guild_id INTEGER PRIMARY KEY REFERENCES guild(id) ON DELETE CASCADE,
                payload BLOB NOT NULL
            );",
        )?;
    }
    if version < 58 {
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS role_guild_challenge(
                role_id INTEGER PRIMARY KEY REFERENCES role(id) ON DELETE CASCADE,
                payload BLOB NOT NULL
            );
            CREATE TABLE IF NOT EXISTS guild_challenge_attempt(
                attempt_id TEXT PRIMARY KEY,
                guild_id INTEGER NOT NULL,
                season INTEGER NOT NULL,
                cycle INTEGER NOT NULL,
                difficulty INTEGER NOT NULL,
                stage INTEGER NOT NULL,
                won INTEGER NOT NULL CHECK(won IN (0,1)),
                payload BLOB NOT NULL
            );
            CREATE INDEX IF NOT EXISTS guild_challenge_attempt_guild
                ON guild_challenge_attempt(guild_id, season, cycle, difficulty, stage);",
        )?;
    }
    if version < 63 {
        let has_column = tx.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('role') WHERE name = 'pets'",
            [],
            |row| row.get::<_, i32>(0),
        )? > 0;
        if !has_column {
            tx.execute_batch("ALTER TABLE role ADD COLUMN pets BLOB;")?;
        }
    }
    if version < 64 {
        let has_column = tx.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('role') WHERE name = 'training_state'",
            [],
            |row| row.get::<_, i32>(0),
        )? > 0;
        if !has_column {
            tx.execute_batch("ALTER TABLE role ADD COLUMN training_state BLOB;")?;
        }
    }
    if version < 61 {
        for column in ["bind_type", "bind_expire"] {
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('item') WHERE name = ?1)",
                [column],
                |row| row.get(0),
            )?;
            if !exists {
                tx.execute_batch(&format!(
                    "ALTER TABLE item ADD COLUMN {column} INTEGER NOT NULL DEFAULT 0;"
                ))?;
            }
        }
    }
    if version < 60 {
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS guild_challenge_auction_source(
                source_key TEXT PRIMARY KEY,
                guild_id INTEGER NOT NULL,
                entries BLOB NOT NULL
            );
            CREATE TABLE IF NOT EXISTS guild_challenge_auction_lot(
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                lot_key TEXT NOT NULL UNIQUE,
                guild_id INTEGER NOT NULL,
                source_key TEXT NOT NULL,
                state INTEGER NOT NULL CHECK(state IN (1,2,3)),
                start INTEGER NOT NULL,
                end INTEGER NOT NULL,
                payload BLOB NOT NULL
            );
            CREATE UNIQUE INDEX IF NOT EXISTS guild_challenge_auction_key
                ON guild_challenge_auction_lot(lot_key);
            CREATE INDEX IF NOT EXISTS guild_challenge_auction_guild
                ON guild_challenge_auction_lot(guild_id, state);
            CREATE INDEX IF NOT EXISTS guild_challenge_auction_due
                ON guild_challenge_auction_lot(state, start, end);
            CREATE TABLE IF NOT EXISTS guild_challenge_auction_dividend(
                role_id INTEGER NOT NULL REFERENCES role(id) ON DELETE CASCADE,
                source_key TEXT NOT NULL,
                guild_id INTEGER NOT NULL,
                currency INTEGER NOT NULL,
                amount INTEGER NOT NULL CHECK(amount > 0),
                claimed INTEGER NOT NULL DEFAULT 0 CHECK(claimed IN (0,1)),
                PRIMARY KEY(role_id, source_key)
            );
            CREATE TABLE IF NOT EXISTS guild_challenge_auction_award(
                role_id INTEGER NOT NULL REFERENCES role(id) ON DELETE CASCADE,
                lot_key TEXT NOT NULL,
                entry INTEGER NOT NULL,
                bind INTEGER NOT NULL,
                PRIMARY KEY(role_id, lot_key)
            );
            CREATE TABLE IF NOT EXISTS guild_challenge_auction_prebuy(
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                role_id INTEGER NOT NULL,
                auction_type INTEGER NOT NULL,
                src_type INTEGER NOT NULL,
                entry INTEGER NOT NULL,
                requested_id INTEGER NOT NULL,
                unit_price INTEGER NOT NULL,
                currency INTEGER NOT NULL,
                processed INTEGER NOT NULL DEFAULT 0 CHECK(processed IN (0,1)),
                paused INTEGER NOT NULL DEFAULT 0 CHECK(paused IN (0,1)),
                payload BLOB NOT NULL
            );
            CREATE INDEX IF NOT EXISTS guild_challenge_auction_prebuy_due
                ON guild_challenge_auction_prebuy(role_id, processed, paused);
            CREATE TABLE IF NOT EXISTS guild_challenge_auction_mail(
                source_key TEXT PRIMARY KEY,
                role_id INTEGER NOT NULL,
                template_id INTEGER NOT NULL,
                params BLOB NOT NULL,
                attachments BLOB NOT NULL
            );
            CREATE TABLE IF NOT EXISTS guild_challenge_auction_personal(
                role_id INTEGER PRIMARY KEY,
                payload BLOB NOT NULL
            );",
        )?;
    }
    if version < 62 {
        tx.execute_batch(dungeon_auction::DUNGEON_AUCTION_SCHEMA_SQL)?;
        tx.execute_batch(dungeon_auction::GUILD_LEAGUE_AUCTION_SCHEMA_SQL)?;
    }
    if version < 65 {
        tx.execute_batch(gift_codes::GIFT_CODE_SCHEMA_SQL)?;
    }
    if version < 66 {
        tx.execute_batch(market::MARKET_SCHEMA_SQL)?;
    }
    if version < 67 {
        tx.execute_batch(market::PREORDER_SCHEMA_SQL)?;
    }
    if version < 68 {
        tx.execute_batch(appearance::APPEARANCE_SCHEMA_SQL)?;
    }
    if version < 69 {
        tx.execute_batch(character_growth::CHARACTER_GROWTH_SCHEMA_SQL)?;
    }
    if version < 70 {
        tx.execute_batch(social_growth::SOCIAL_SCHEMA_SQL)?;
    }
    if !table_has_column(&tx, "role_appearance", "career_special")? {
        tx.execute_batch(
            "ALTER TABLE role_appearance ADD COLUMN career_special BLOB NOT NULL DEFAULT X'';",
        )?;
    }
    let has_pet_books = tx.query_row(
        "SELECT COUNT(*) FROM pragma_table_info('role_character_growth') WHERE name = 'pet_books'",
        [],
        |row| row.get::<_, i32>(0),
    )? > 0;
    if !has_pet_books {
        tx.execute_batch(
            "ALTER TABLE role_character_growth ADD COLUMN pet_books TEXT NOT NULL DEFAULT '{}';",
        )?;
    }
    let has_paragon_progress = tx.query_row("SELECT COUNT(*) FROM pragma_table_info('role_character_growth') WHERE name = 'paragon_level'", [], |row| row.get::<_, i32>(0))? > 0;
    if !has_paragon_progress {
        tx.execute_batch("ALTER TABLE role_character_growth ADD COLUMN paragon_level INTEGER NOT NULL DEFAULT 1; ALTER TABLE role_character_growth ADD COLUMN paragon_exp INTEGER NOT NULL DEFAULT 0;")?;
    }
    validate_guild_challenge_auction_schema(&tx)?;
    validate_content_state_schema(
        &tx,
        version >= 55,
        version >= 56,
        version >= 57,
        version >= 58,
        true,
    )?;
    tx.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION};"))?;
    tx.commit()?;
    Ok(())
}

fn validate_guild_challenge_auction_schema(tx: &Transaction<'_>) -> Result<(), DbError> {
    let expected = [
        (
            "guild_challenge_auction_source",
            vec![
                ("source_key", "TEXT", 1),
                ("guild_id", "INTEGER", 0),
                ("entries", "BLOB", 0),
            ],
        ),
        (
            "guild_challenge_auction_lot",
            vec![
                ("id", "INTEGER", 1),
                ("lot_key", "TEXT", 0),
                ("guild_id", "INTEGER", 0),
                ("source_key", "TEXT", 0),
                ("state", "INTEGER", 0),
                ("start", "INTEGER", 0),
                ("end", "INTEGER", 0),
                ("payload", "BLOB", 0),
            ],
        ),
        (
            "guild_challenge_auction_dividend",
            vec![
                ("role_id", "INTEGER", 1),
                ("source_key", "TEXT", 2),
                ("guild_id", "INTEGER", 0),
                ("currency", "INTEGER", 0),
                ("amount", "INTEGER", 0),
                ("claimed", "INTEGER", 0),
            ],
        ),
        (
            "guild_challenge_auction_award",
            vec![
                ("role_id", "INTEGER", 1),
                ("lot_key", "TEXT", 2),
                ("entry", "INTEGER", 0),
                ("bind", "INTEGER", 0),
            ],
        ),
        (
            "guild_challenge_auction_prebuy",
            vec![
                ("id", "INTEGER", 1),
                ("role_id", "INTEGER", 0),
                ("auction_type", "INTEGER", 0),
                ("src_type", "INTEGER", 0),
                ("entry", "INTEGER", 0),
                ("requested_id", "INTEGER", 0),
                ("unit_price", "INTEGER", 0),
                ("currency", "INTEGER", 0),
                ("processed", "INTEGER", 0),
                ("paused", "INTEGER", 0),
                ("payload", "BLOB", 0),
            ],
        ),
        (
            "guild_challenge_auction_mail",
            vec![
                ("source_key", "TEXT", 1),
                ("role_id", "INTEGER", 0),
                ("template_id", "INTEGER", 0),
                ("params", "BLOB", 0),
                ("attachments", "BLOB", 0),
            ],
        ),
        (
            "guild_challenge_auction_personal",
            vec![("role_id", "INTEGER", 1), ("payload", "BLOB", 0)],
        ),
    ];
    for (table, expected) in expected {
        let mut statement =
            tx.prepare("SELECT name, type, pk FROM pragma_table_info(?1) ORDER BY cid")?;
        let actual = statement
            .query_map([table], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i32>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let expected = expected
            .into_iter()
            .map(|(name, kind, pk)| (name.to_string(), kind.to_string(), pk))
            .collect::<Vec<_>>();
        if actual != expected {
            return Err(DbError::SchemaMigration(format!(
                "{table} has an unexpected schema"
            )));
        }
    }
    Ok(())
}

fn writer_loop(mut conn: Connection, mut rx: mpsc::Receiver<Job>, max_jobs: usize) {
    loop {
        let Some(first) = rx.blocking_recv() else {
            return;
        };
        let mut jobs = vec![first];
        let started = Instant::now();
        while jobs.len() < max_jobs {
            match rx.try_recv() {
                Ok(job) => jobs.push(job),
                Err(_) => break,
            }
            if started.elapsed() >= Duration::from_millis(25) {
                break;
            }
        }
        let batch_len = jobs.len() as u64;
        let mut tx: Transaction =
            match conn.transaction_with_behavior(TransactionBehavior::Immediate) {
                Ok(tx) => tx,
                Err(error) => {
                    tracing::error!(%error, "could not begin a write transaction");
                    for job in jobs {
                        let _ = job.done.send(Err(DbError::Commit(error.to_string())));
                    }
                    continue;
                }
            };
        let mut results = Vec::with_capacity(jobs.len());
        for job in jobs.drain(..) {
            let Job { run, done } = job;
            let result = match tx.savepoint() {
                Ok(mut savepoint) => match run(&savepoint) {
                    Ok(value) => match savepoint.commit() {
                        Ok(()) => Ok(value),
                        Err(error) => Err(DbError::from(error)),
                    },
                    Err(error) => {
                        let _ = savepoint.rollback();
                        Err(error)
                    }
                },
                Err(error) => Err(DbError::from(error)),
            };
            results.push((done, result));
        }
        // Values are released to callers only after the group commit is durable, so a
        // reply can never describe a state that a crash would lose.
        match tx.commit() {
            Ok(()) => {
                for (done, result) in results {
                    let _ = done.send(result);
                }
            }
            Err(error) => {
                let message = error.to_string();
                tracing::error!(%error, jobs = batch_len, "group commit failed");
                for (done, _) in results {
                    let _ = done.send(Err(DbError::Commit(message.clone())));
                }
            }
        }
    }
}

/// A fixed set of read-only connections, handed out round-robin.
struct Pool {
    conns: Vec<Arc<Mutex<Connection>>>,
    next: AtomicUsize,
}

impl Pool {
    fn new(path: &Path, size: usize, busy_timeout: Duration) -> Result<Self, DbError> {
        let mut conns = Vec::with_capacity(size.max(1));
        for _ in 0..size.max(1) {
            let conn = Connection::open(path)?;
            conn.busy_timeout(busy_timeout)?;
            conn.execute_batch("PRAGMA query_only=ON; PRAGMA foreign_keys=ON;")?;
            conns.push(Arc::new(Mutex::new(conn)));
        }
        Ok(Self {
            conns,
            next: AtomicUsize::new(0),
        })
    }

    async fn run<T, F>(&self, f: F) -> Result<T, DbError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T, DbError> + Send + 'static,
    {
        let index = self.next.fetch_add(1, Ordering::Relaxed) % self.conns.len();
        // SAFETY-free indexing: the modulo above keeps the index in range.
        let conn = self.conns[index].clone();
        tokio::task::spawn_blocking(move || {
            let guard = conn.lock();
            f(&guard)
        })
        .await
        .map_err(|error| DbError::Join(error.to_string()))?
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("market refusal: {0:?}")]
    Market(#[from] market::MarketError),
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("database schema version {0} is newer than this binary")]
    SchemaTooNew(i32),
    #[error("schema migration failed: {0}")]
    SchemaMigration(String),
    #[error("database writer is closed")]
    Closed,
    #[error("write rejected")]
    Rejected,
    #[error("join: {0}")]
    Join(String),
    #[error("commit failed: {0}")]
    Commit(String),
    #[error("invalid credentials")]
    InvalidCredentials,
    #[error("account banned")]
    Banned,
    #[error("role name already exists")]
    NameTaken,
    #[error("too many roles on this account")]
    TooManyRoles,
    #[error("role not found")]
    RoleNotFound,
    #[error("party {0} changed concurrently")]
    PartyConflict(i64),
    #[error("invalid party: {0}")]
    InvalidParty(String),
    #[error("party json: {0}")]
    PartyJson(#[from] serde_json::Error),
    #[error("economy conflict or corrupt receipt: {0}")]
    EconomyConflict(String),
    #[error("mailbox: {0}")]
    Mailbox(String),
    #[error("server state: {0}")]
    ServerState(String),
}

#[cfg(test)]
mod tests {
    use super::*;
    use prost::Message;

    #[tokio::test]
    async fn training_state_migrates_from_v63_and_reopens() {
        use crate::roles::{NewRole, RoleStore, Spawn};
        let dir = std::env::temp_dir().join(format!(
            "ro3db-training-{}-{}",
            std::process::id(),
            rand_suffix()
        ));
        let path = dir.join("prontera.db");
        let db = Arc::new(Db::open(DbConfig::new(&path)).unwrap());
        let role = RoleStore::new(db.clone(), 6)
            .create(NewRole {
                account: "training-migration",
                area: 0,
                name: "TrainMig",
                sex: 1,
                career: 1000,
                hair: 0,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();
        db.write(|conn| {
            conn.execute_batch(
                "ALTER TABLE role DROP COLUMN training_state; PRAGMA user_version = 63;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
        drop(db);
        let db = Arc::new(Db::open(DbConfig::new(&path)).unwrap());
        let columns = db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM pragma_table_info('role') WHERE name = 'training_state'",
                    [],
                    |row| row.get::<_, i32>(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(columns, 1);
        let saved = ro3_proto::romsg::DbTrainingGroundInfo {
            max_dps: 4321,
            claimed_award_ids: vec![7, 9],
            ..Default::default()
        }
        .encode_to_vec();
        db.write(move |conn| {
            conn.execute(
                "UPDATE role SET training_state = ?1 WHERE id = ?2",
                rusqlite::params![saved, role.id],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        drop(db);
        let db = Db::open(DbConfig::new(&path)).unwrap();
        let loaded = db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT training_state FROM role WHERE id = ?1",
                    [role.id],
                    |row| row.get::<_, Option<Vec<u8>>>(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(
            loaded,
            Some(
                ro3_proto::romsg::DbTrainingGroundInfo {
                    max_dps: 4321,
                    claimed_award_ids: vec![7, 9],
                    ..Default::default()
                }
                .encode_to_vec()
            )
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn migrations_are_idempotent_and_writes_commit() {
        let dir =
            std::env::temp_dir().join(format!("ro3db-{}-{}", std::process::id(), rand_suffix()));
        let path = dir.join("prontera.db");
        let db = Db::open(DbConfig::new(&path)).unwrap();
        db.write(|conn| {
            conn.execute("INSERT INTO server_state(key, value) VALUES('a','1')", [])?;
            Ok(())
        })
        .await
        .unwrap();
        let value = db
            .read(|conn| {
                let v: String =
                    conn.query_row("SELECT value FROM server_state WHERE key='a'", [], |row| {
                        row.get(0)
                    })?;
                Ok(v)
            })
            .await
            .unwrap();
        assert_eq!(value, "1");
        let version = db
            .read(|conn| Ok(conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i32>(0))?))
            .await
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        drop(db);
        let db = Db::open(DbConfig::new(&path)).unwrap();
        db.flush().await.unwrap();
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn mvp_bank_v53_migration_is_nullable_and_idempotent() {
        let dir = std::env::temp_dir().join(format!(
            "ro3db-mvp-{}-{}",
            std::process::id(),
            rand_suffix()
        ));
        let path = dir.join("prontera.db");
        let db = Db::open(DbConfig::new(&path)).unwrap();
        db.write(|conn| {
            conn.execute(
                "INSERT INTO role(id, account, area, name, sex, career, create_time,
                                  last_login_time, scene_entry, pos_x, pos_y, pos_z)
                 VALUES(100000001, 'mvp', 1, 'Mvp', 1, 1000, 1, 1, 10111, 0, 0, 0)",
                [],
            )?;
            conn.execute(
                "INSERT INTO mvp_player(player_id, first_num, end_num, join_num, team_num, last_time,
                                        join_remain, team_remain, first_remain, last_remain)
                 VALUES(100000001, 1, 2, 3, 4, 5, 6, 7, 8, 9)",
                [],
            )?;
            conn.execute_batch(
                "ALTER TABLE mvp_player DROP COLUMN join_remain;
                 ALTER TABLE mvp_player DROP COLUMN team_remain;
                 ALTER TABLE mvp_player DROP COLUMN first_remain;
                 ALTER TABLE mvp_player DROP COLUMN last_remain;
                 PRAGMA user_version = 52;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
        drop(db);
        let db = Db::open(DbConfig::new(&path)).unwrap();
        let snapshot: (i32, i64, Option<i64>, Option<i64>, Option<i64>, Option<i64>) = db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT (SELECT COUNT(*) FROM pragma_table_info('mvp_player')
                             WHERE name IN ('join_remain','team_remain','first_remain','last_remain')),
                            end_num, join_remain, team_remain, first_remain, last_remain
                     FROM mvp_player WHERE player_id=100000001",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(snapshot, (4, 2, None, None, None, None));
        drop(db);
        let _ = Db::open(DbConfig::new(&path)).unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn content_state_v55_migration_is_idempotent() {
        let dir = std::env::temp_dir().join(format!(
            "ro3db-wild-afk-{}-{}",
            std::process::id(),
            rand_suffix()
        ));
        let path = dir.join("prontera.db");
        let db = Db::open(DbConfig::new(&path)).unwrap();
        db.write(|conn| {
            conn.execute(
                "INSERT INTO role(id, account, area, name, sex, career, create_time,
                                  last_login_time, scene_entry, pos_x, pos_y, pos_z)
                 VALUES(100000001, 'afk', 1, 'Afk', 1, 1000, 1, 1, 10111, 0, 0, 0)",
                [],
            )?;
            conn.execute_batch(
                "DROP TABLE role_wild_afk; DROP TABLE role_life; PRAGMA user_version = 53;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
        drop(db);
        let db = Db::open(DbConfig::new(&path)).unwrap();
        let snapshot: (i32, i32) = db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT (SELECT COUNT(*) FROM pragma_table_info('role_wild_afk')
                             WHERE name IN ('role_id','payload'))
                          + (SELECT COUNT(*) FROM pragma_table_info('role_life')
                             WHERE name IN ('role_id','restrict_payload','runtime_payload'))
                          + (SELECT COUNT(*) FROM pragma_table_info('role_life_job')
                             WHERE name IN ('role_id','payload')),
                            (SELECT COUNT(*) FROM role_wild_afk WHERE role_id=100000001)
                          + (SELECT COUNT(*) FROM role_life WHERE role_id=100000001)
                          + (SELECT COUNT(*) FROM role_life_job WHERE role_id=100000001)",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(snapshot, (7, 0));
        drop(db);
        let _ = Db::open(DbConfig::new(&path)).unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn life_job_v55_migration_preserves_v54_content() {
        let dir = std::env::temp_dir().join(format!(
            "ro3db-life-job-{}-{}",
            std::process::id(),
            rand_suffix()
        ));
        let path = dir.join("prontera.db");
        let db = Db::open(DbConfig::new(&path)).unwrap();
        db.write(|conn| {
            conn.execute(
                "INSERT INTO role(id, account, area, name, sex, career, create_time,
                                  last_login_time, scene_entry, pos_x, pos_y, pos_z)
                 VALUES(100000001, 'life', 1, 'Life', 1, 1000, 1, 1, 10111, 0, 0, 0)",
                [],
            )?;
            conn.execute(
                "INSERT INTO role_wild_afk(role_id, payload) VALUES(100000001, ?1)",
                [vec![1, 2]],
            )?;
            conn.execute(
                "INSERT INTO role_life(role_id, restrict_payload, runtime_payload)
                 VALUES(100000001, ?1, ?2)",
                rusqlite::params![vec![3u8, 4], vec![5u8, 6]],
            )?;
            conn.execute_batch("DROP TABLE role_life_job; PRAGMA user_version = 54;")?;
            Ok(())
        })
        .await
        .unwrap();
        drop(db);
        let db = Db::open(DbConfig::new(&path)).unwrap();
        let snapshot: (i32, Vec<u8>, Vec<u8>, Vec<u8>) = db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT (SELECT COUNT(*) FROM pragma_table_info('role_life_job')),
                            (SELECT payload FROM role_wild_afk WHERE role_id=100000001),
                            (SELECT restrict_payload FROM role_life WHERE role_id=100000001),
                            (SELECT runtime_payload FROM role_life WHERE role_id=100000001)",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(snapshot, (2, vec![1, 2], vec![3, 4], vec![5, 6]));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn malformed_existing_v54_content_table_fails_closed() {
        let dir = std::env::temp_dir().join(format!(
            "ro3db-malformed-content-{}-{}",
            std::process::id(),
            rand_suffix()
        ));
        let path = dir.join("prontera.db");
        let db = Db::open(DbConfig::new(&path)).unwrap();
        db.write(|conn| {
            conn.execute_batch(
                "DROP TABLE role_wild_afk;
                 CREATE TABLE role_wild_afk(role_id INTEGER, payload BLOB);
                 PRAGMA user_version = 54;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
        drop(db);
        assert!(Db::open(DbConfig::new(&path)).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn item_use_times_v49_migration_is_idempotent() {
        let dir = std::env::temp_dir().join(format!(
            "ro3db-use-times-{}-{}",
            std::process::id(),
            rand_suffix()
        ));
        let path = dir.join("prontera.db");
        let db = Db::open(DbConfig::new(&path)).unwrap();
        drop(db);
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "ALTER TABLE role DROP COLUMN item_use_times;
                 PRAGMA user_version = 48;",
            )
            .unwrap();
        }
        let db = Db::open(DbConfig::new(&path)).unwrap();
        let columns = db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM pragma_table_info('role') WHERE name = 'item_use_times'",
                    [],
                    |row| row.get::<_, i32>(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(columns, 1);
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn database_directory_and_sidecars_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!(
            "ro3db-modes-{}-{}",
            std::process::id(),
            rand_suffix()
        ));
        let path = dir.join("prontera.db");
        let db = Db::open(DbConfig::new(&path)).unwrap();
        db.write(|conn| {
            conn.execute(
                "INSERT INTO server_state(key, value) VALUES('mode','1')",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(
            std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        for suffix in ["-wal", "-shm"] {
            let sidecar = dir.join(format!("prontera.db{suffix}"));
            assert_eq!(
                std::fs::metadata(&sidecar).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn server_open_time_survives_restart() {
        let dir = std::env::temp_dir().join(format!(
            "ro3db-open-{}-{}",
            std::process::id(),
            rand_suffix()
        ));
        let path = dir.join("prontera.db");
        let db = Db::open(DbConfig::new(&path)).unwrap();
        assert_eq!(db.get_or_set_server_open_time(1_000).await.unwrap(), 1_000);
        assert_eq!(db.get_or_set_server_open_time(2_000).await.unwrap(), 1_000);
        drop(db);
        let db = Db::open(DbConfig::new(&path)).unwrap();
        assert_eq!(db.get_or_set_server_open_time(3_000).await.unwrap(), 1_000);
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn corrupt_server_open_time_fails_closed() {
        let dir = std::env::temp_dir().join(format!(
            "ro3db-open-corrupt-{}-{}",
            std::process::id(),
            rand_suffix()
        ));
        let path = dir.join("prontera.db");
        let db = Db::open(DbConfig::new(&path)).unwrap();
        db.write(|conn| {
            conn.execute(
                "INSERT INTO server_state(key, value) VALUES('server_open_time_secs', 'bad')",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        assert!(matches!(
            db.get_or_set_server_open_time(1_000).await,
            Err(DbError::ServerState(_))
        ));
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn migrates_v1_database_with_existing_stat_column_idempotently() {
        let dir = std::env::temp_dir().join(format!(
            "ro3db-v1-partial-{}-{}",
            std::process::id(),
            rand_suffix()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("prontera.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE role (id INTEGER PRIMARY KEY);
                 ALTER TABLE role ADD COLUMN stat_str INTEGER NOT NULL DEFAULT 1;
                 PRAGMA user_version = 1;",
            )
            .unwrap();
        }

        let db = Db::open(DbConfig::new(&path)).unwrap();
        let (version, stat_columns) = db
            .read(|conn| {
                let version: i32 =
                    conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
                let stat_columns: i32 = conn.query_row(
                    "SELECT COUNT(*) FROM pragma_table_info('role')
                     WHERE name IN ('stat_str','stat_agi','stat_vit','stat_int','stat_dex','stat_luk')",
                    [],
                    |row| row.get(0),
                )?;
                Ok((version, stat_columns))
            })
            .await
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        assert_eq!(stat_columns, 6);
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn migrates_v14_database_to_v15_idempotently() {
        let dir = std::env::temp_dir().join(format!(
            "ro3db-v14-{}-{}",
            std::process::id(),
            rand_suffix()
        ));
        let path = dir.join("prontera.db");
        let db = Db::open(DbConfig::new(&path)).unwrap();
        drop(db);

        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "ALTER TABLE role DROP COLUMN task_book;
                 INSERT INTO account(name, password_hash, salt, created_utc)
                 VALUES('v14-user', X'01', X'02', '2026-01-01T00:00:00Z');
                 INSERT INTO role(id, account, area, name, sex, career, hair, create_time, last_login_time, scene_entry, pos_x, pos_y, pos_z, face)
                 VALUES(100000042, 'v14-user', 1, 'LegacyHero', 1, 1000, 1, 100, 100, 10111, 0.0, 0.0, 0.0, 0.0);
                 PRAGMA user_version = 14;",
            )
            .unwrap();
        }

        let db = Db::open(DbConfig::new(&path)).unwrap();
        let (version, has_column, task_book_is_null, has_skill_info, role_name) = db
            .read(|conn| {
                let version: i32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
                let has_column: i32 = conn.query_row(
                    "SELECT COUNT(*) FROM pragma_table_info('role') WHERE name = 'task_book'",
                    [],
                    |row| row.get(0),
                )?;
                let has_skill_info: i32 = conn.query_row(
                    "SELECT COUNT(*) FROM pragma_table_info('role') WHERE name = 'skill_info'",
                    [],
                    |row| row.get(0),
                )?;
                let (name, task_book): (String, Option<Vec<u8>>) = conn.query_row(
                    "SELECT name, task_book FROM role WHERE id = 100000042",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                Ok((
                    version,
                    has_column,
                    task_book.is_none(),
                    has_skill_info,
                    name,
                ))
            })
            .await
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        assert_eq!(has_column, 1);
        assert!(task_book_is_null);
        assert_eq!(has_skill_info, 1);
        assert_eq!(role_name, "LegacyHero");
        drop(db);

        // Simulate a database whose user_version was rewound while task_book already exists.
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch("PRAGMA user_version = 14;").unwrap();
        }
        let db = Db::open(DbConfig::new(&path)).unwrap();
        let version = db
            .read(|conn| Ok(conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i32>(0))?))
            .await
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn migrates_v29_auction_treasury_schema_idempotently() {
        let dir = std::env::temp_dir().join(format!(
            "ro3db-v29-{}-{}",
            std::process::id(),
            rand_suffix()
        ));
        let path = dir.join("prontera.db");
        let db = Db::open(DbConfig::new(&path)).unwrap();
        drop(db);

        // Rewind to a v29 shape: no treasury columns, no auction tables.
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "ALTER TABLE guild DROP COLUMN materials;
                 ALTER TABLE guild DROP COLUMN auction_materials;
                 DROP TABLE territory_auction_bid;
                 DROP TABLE territory_auction_zone;
                 DROP TABLE territory_auction_round;
                 PRAGMA user_version = 29;",
            )
            .unwrap();
        }

        let db = Db::open(DbConfig::new(&path)).unwrap();
        let snapshot = db
            .read(|conn| {
                let version: i32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
                let columns: i32 = conn.query_row(
                    "SELECT COUNT(*) FROM pragma_table_info('guild')
                     WHERE name IN ('materials', 'auction_materials')",
                    [],
                    |row| row.get(0),
                )?;
                let tables: i32 = conn.query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table'
                     AND name IN ('territory_auction_round', 'territory_auction_zone',
                                  'territory_auction_bid')",
                    [],
                    |row| row.get(0),
                )?;
                Ok((version, columns, tables))
            })
            .await
            .unwrap();
        assert_eq!(snapshot, (SCHEMA_VERSION, 2, 3));
        drop(db);

        // Rewind with the columns already present: the ALTERs must stay idempotent.
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch("PRAGMA user_version = 29;").unwrap();
        }
        let db = Db::open(DbConfig::new(&path)).unwrap();
        db.flush().await.unwrap();
        let version = db
            .read(|conn| Ok(conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i32>(0))?))
            .await
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn migrates_v68_character_growth_and_appearance_without_losing_state() {
        use prost::Message;

        let dir = std::env::temp_dir().join(format!(
            "ro3db-v68-growth-{}-{}",
            std::process::id(),
            rand_suffix()
        ));
        let path = dir.join("prontera.db");
        let db = Arc::new(Db::open(DbConfig::new(&path)).unwrap());
        let roles = RoleStore::new(db.clone(), 1);
        let role = roles
            .create(NewRole {
                account: "v68-growth",
                area: 1,
                name: "LegacyGrowth",
                sex: 1,
                career: 1000,
                hair: 1,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();
        drop(db);
        drop(roles);

        let wardrobe = ro3_proto::romsg::DbWardRobeInfo {
            is_init: true,
            ..Default::default()
        };
        let mounts = ro3_proto::romsg::DbMountsInfo {
            mount_ids: [(5012, ro3_proto::romsg::MountInfo::default())].into(),
            ..Default::default()
        };
        let pets = ro3_proto::romsg::DbPetInfo {
            inited: true,
            current_plan: 2,
            ..Default::default()
        };
        let totems = ro3_proto::romsg::DbTotemInfo {
            inited: true,
            ..Default::default()
        };
        let emblems = ro3_proto::romsg::DbEmblemInfo {
            inited: true,
            ..Default::default()
        };
        let paragon = ro3_proto::romsg::DbParagonLevel {
            lv: 3,
            exp: 40,
            ..Default::default()
        };
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "DROP TABLE role_character_growth;
                 CREATE TABLE role_character_growth(
                    role_id INTEGER PRIMARY KEY,
                    revision INTEGER NOT NULL CHECK(revision >= 0),
                    pets BLOB NOT NULL,
                    totems BLOB NOT NULL,
                    emblems BLOB NOT NULL,
                    paragon BLOB NOT NULL
                 );
                 ALTER TABLE role_appearance DROP COLUMN career_special;
                 PRAGMA user_version = 68;",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO role_character_growth(role_id, revision, pets, totems, emblems, paragon)
                 VALUES(?1, 7, ?2, ?3, ?4, ?5)",
                rusqlite::params![
                    role.id,
                    pets.encode_to_vec(),
                    totems.encode_to_vec(),
                    emblems.encode_to_vec(),
                    paragon.encode_to_vec()
                ],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO role_appearance(role_id, revision, wardrobe, mounts)
                 VALUES(?3, 9, ?1, ?2)",
                rusqlite::params![wardrobe.encode_to_vec(), mounts.encode_to_vec(), role.id],
            )
            .unwrap();
        }

        let db = Arc::new(Db::open(DbConfig::new(&path)).unwrap());
        let growth = character_growth::CharacterGrowthStore::new(db.clone())
            .load(role.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(growth.revision, 7);
        assert_eq!(growth.pets, pets);
        assert_eq!(growth.totems, totems);
        assert_eq!(growth.emblems, emblems);
        assert_eq!(growth.paragon, paragon);
        assert_eq!(growth.pet_books, Default::default());
        assert_eq!(growth.paragon_level, 1);
        assert_eq!(growth.paragon_exp, 0);
        let appearance = appearance::AppearanceStore::new(db.clone())
            .load(role.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(appearance.revision, 9);
        assert_eq!(appearance.wardrobe, wardrobe);
        assert_eq!(appearance.mounts, mounts);
        assert_eq!(appearance.career_special, Default::default());
        assert_eq!(
            db.read(|conn| {
                Ok(conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i32>(0))?)
            })
            .await
            .unwrap(),
            SCHEMA_VERSION
        );
        drop(db);

        let reopened = Db::open(DbConfig::new(&path)).unwrap();
        assert_eq!(
            character_growth::CharacterGrowthStore::new(Arc::new(reopened))
                .load(role.id)
                .await
                .unwrap()
                .unwrap(),
            growth
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn v51_seeds_role_id_sequence_above_client_local_npcs() {
        let dir = std::env::temp_dir().join(format!(
            "ro3db-role-seq-{}-{}",
            std::process::id(),
            rand_suffix()
        ));
        let path = dir.join("test.db");
        let db = Db::open(DbConfig::new(&path)).unwrap();
        let next_id: i64 = db
            .write(|conn| {
                conn.execute(
                    "INSERT INTO role(account, area, name, sex, career, create_time, last_login_time, scene_entry, pos_x, pos_y, pos_z)
                     VALUES('acc', 1, 'HighIdHero', 1, 1000, 1, 1, 10111, 0.0, 0.0, 0.0)",
                    [],
                )?;
                Ok(conn.last_insert_rowid())
            })
            .await
            .unwrap();
        assert_eq!(next_id, ROLE_ID_SEQUENCE_FLOOR + 1);
        assert!(next_id < (1i64 << 40));
        assert!(i32::try_from(next_id).is_ok());
        drop(db);

        // Re-running migration on a higher sequence must never lower it.
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch("PRAGMA user_version = 50;").unwrap();
        }
        let db = Db::open(DbConfig::new(&path)).unwrap();
        let seq: i64 = db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT seq FROM sqlite_sequence WHERE name = 'role'",
                    [],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(seq, ROLE_ID_SEQUENCE_FLOOR + 1);
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn low_role_id_upgrade_fails_closed_without_touching_dependents() {
        let dir = std::env::temp_dir().join(format!(
            "ro3db-low-role-id-{}-{}",
            std::process::id(),
            rand_suffix()
        ));
        let path = dir.join("prontera.db");
        drop(Db::open(DbConfig::new(&path)).unwrap());
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "INSERT INTO role(id, account, area, name, sex, career, create_time,
                                  last_login_time, scene_entry, pos_x, pos_y, pos_z)
                 VALUES(42, 'legacy', 1, 'LegacyLowId', 1, 1000, 1, 1, 10111, 0, 0, 0);
                 INSERT INTO item(role_id, guid, entry, stack, pack, sort)
                 VALUES(42, 1, 501, 2, 1, 1);
                 INSERT INTO currency(role_id, entry, amount) VALUES(42, 7, 9);
                 INSERT INTO guild(id, name, icon, leader_id, created, status)
                 VALUES(7, 'LegacyLowIdGuild', X'01', 42, 1, 2);
                 INSERT INTO guild_member(guild_id, role_id, name, career, level, power, joined, official, last_login)
                 VALUES(7, 42, 'LegacyLowId', 1000, 1, 1, 1, 1, 1);
                 INSERT INTO role_activity_epoch(role_id, daily_epoch, weekly_epoch)
                 VALUES(42, 3, 4);
                 INSERT INTO mvp_player(player_id, first_num, end_num, join_num, team_num, last_time)
                 VALUES(42, 1, 2, 3, 4, 5);
                 INSERT INTO party(team_id, revision, leader, created, target_id,
                                   min_battle_point, description, area, play_book_id)
                 VALUES(99, 1, 42, 1, 1, 0, '', '1', 0);
                 INSERT INTO party_member(guid, team_id, team_index, joined, card)
                 VALUES(42, 99, 0, 1, '{}');
                 UPDATE sqlite_sequence SET seq = 42 WHERE name = 'role';
                 PRAGMA user_version = 50;",
            )
            .unwrap();
        }

        let error = match Db::open(DbConfig::new(&path)) {
            Ok(_) => panic!("expected low role IDs to fail migration closed"),
            Err(error) => error,
        };
        match error {
            DbError::SchemaMigration(message) => {
                assert!(message.contains("legacy role id 42"));
                assert!(message.contains(&ROLE_ID_SEQUENCE_FLOOR.to_string()));
                assert!(message.contains("dependent"));
            }
            other => panic!("expected fail-closed role-id migration, got {other:?}"),
        }
        {
            let conn = Connection::open(&path).unwrap();
            let version: i32 = conn
                .query_row("PRAGMA user_version", [], |row| row.get(0))
                .unwrap();
            assert_eq!(version, 50);
            let snapshot: (String, i32, i64, i64, i64, i64, i64) = conn
                .query_row(
                    "SELECT r.name,
                             (SELECT stack FROM item WHERE role_id = 42 AND guid = 1),
                             (SELECT amount FROM currency WHERE role_id = 42 AND entry = 7),
                             (SELECT id FROM guild WHERE leader_id = 42),
                             (SELECT daily_epoch FROM role_activity_epoch WHERE role_id = 42),
                             (SELECT first_num FROM mvp_player WHERE player_id = 42),
                             (SELECT team_id FROM party_member WHERE guid = 42)
                     FROM role r WHERE r.id = 42",
                    [],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                            row.get(5)?,
                            row.get(6)?,
                        ))
                    },
                )
                .unwrap();
            assert_eq!(snapshot, ("LegacyLowId".into(), 2, 9, 7, 3, 1, 99));
            let sequence: i64 = conn
                .query_row(
                    "SELECT seq FROM sqlite_sequence WHERE name = 'role'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(sequence, 42);
            conn.execute_batch("PRAGMA user_version = 51;").unwrap();
        }

        // A database already stamped v51 by the buggy migration is fail-closed too.
        assert!(matches!(
            Db::open(DbConfig::new(&path)),
            Err(DbError::SchemaMigration(_))
        ));
        let conn = Connection::open(&path).unwrap();
        let version: i32 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, 51);
        let role_count: i32 = conn
            .query_row("SELECT COUNT(*) FROM role WHERE id = 42", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(role_count, 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    fn rand_suffix() -> String {
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::time::{SystemTime, UNIX_EPOCH};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        format!("{nanos}-{seq}")
    }
}

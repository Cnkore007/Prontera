//! Durable guild black market state (`guild_market`).
//!
//! Mirrors upstream `GuildMarketPlans.cs`: one opaque singleton state blob
//! (`id = 1`) stored in `guild_market`. The JSON codec and corruption fail-closed
//! policy live in `ro3-world::guild_market`; this store never parses or rewrites
//! corrupt bytes. Commits that change guild funds/materials, the market blob and
//! an economy receipt run in one writer transaction so all of them commit or roll
//! back together.

use std::collections::HashSet;
use std::sync::Arc;

use rusqlite::{params, Connection, OptionalExtension};

use crate::{append_economy_receipt_in, Db, DbError, EconomyCommit};

/// The single row id used by upstream `GuildMarketPlans`.
pub const GUILD_MARKET_ROW_ID: i64 = 1;

/// One guild's guarded balance change written by a market commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuildMarketBalanceUpdate {
    pub guild_id: i64,
    pub materials_before: i64,
    pub materials_after: i64,
    pub money_before: i64,
    pub money_after: i64,
}

/// Resource snapshot used by the caller projection and the 32231 push.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GuildMarketGuildResources {
    pub money: i64,
    pub materials: i64,
    pub reputation: i64,
    pub contribution: i64,
    pub auction_materials: i64,
}

#[derive(Clone)]
pub struct GuildMarketStore {
    db: Arc<Db>,
}

fn load_state_in(conn: &Connection) -> Result<Option<Vec<u8>>, DbError> {
    conn.query_row(
        "SELECT state FROM guild_market WHERE id = ?1",
        [GUILD_MARKET_ROW_ID],
        |row| row.get(0),
    )
    .optional()
    .map_err(Into::into)
}

fn save_state_in(conn: &Connection, state: &[u8]) -> Result<(), DbError> {
    conn.execute(
        "INSERT INTO guild_market(id, state) VALUES(?1, ?2)
         ON CONFLICT(id) DO UPDATE SET state = excluded.state",
        params![GUILD_MARKET_ROW_ID, state],
    )?;
    Ok(())
}

impl GuildMarketStore {
    pub fn new(db: Arc<Db>) -> Self {
        Self { db }
    }

    /// Reads the opaque singleton state blob, or `None` when no row exists.
    pub async fn load(&self) -> Result<Option<Vec<u8>>, DbError> {
        self.db.read(load_state_in).await
    }

    /// Upserts the whole singleton state blob, matching upstream `SaveMarketAsync`.
    pub async fn save(&self, state: Vec<u8>) -> Result<(), DbError> {
        self.db.write(move |conn| save_state_in(conn, &state)).await
    }

    /// Removes the singleton row; returns whether a row existed.
    pub async fn delete(&self) -> Result<bool, DbError> {
        self.db
            .write(|conn| {
                Ok(conn.execute(
                    "DELETE FROM guild_market WHERE id = ?1",
                    [GUILD_MARKET_ROW_ID],
                )? > 0)
            })
            .await
    }

    /// Reads a guild's market balance `(materials, funds)` or `None` if missing.
    pub async fn load_guild_balance(&self, guild_id: i64) -> Result<Option<(i64, i64)>, DbError> {
        self.db
            .read(move |conn| {
                conn.query_row(
                    "SELECT materials, funds FROM guild WHERE id = ?1",
                    [guild_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_err(Into::into)
            })
            .await
    }

    /// Reads the guild resource projection used by `GuildBaseInfoChangeNtf`.
    pub async fn load_guild_resources(
        &self,
        guild_id: i64,
    ) -> Result<Option<GuildMarketGuildResources>, DbError> {
        self.db
            .read(move |conn| {
                conn.query_row(
                    "SELECT funds, materials, prestige, contribution, auction_materials
                     FROM guild WHERE id = ?1",
                    [guild_id],
                    |row| {
                        Ok(GuildMarketGuildResources {
                            money: row.get(0)?,
                            materials: row.get(1)?,
                            reputation: row.get(2)?,
                            contribution: row.get(3)?,
                            auction_materials: row.get(4)?,
                        })
                    },
                )
                .optional()
                .map_err(Into::into)
            })
            .await
    }

    /// Atomically applies guarded guild balance changes, saves the state blob and
    /// (when supplied) appends the economy receipt in one writer transaction.
    pub async fn commit(
        &self,
        state: Vec<u8>,
        updates: Vec<GuildMarketBalanceUpdate>,
        receipt: Option<EconomyCommit>,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                let mut seen = HashSet::new();
                for update in &updates {
                    if update.guild_id <= 0
                        || update.materials_before < 0
                        || update.materials_after < 0
                        || update.money_before < 0
                        || update.money_after < 0
                        || !seen.insert(update.guild_id)
                    {
                        return Err(DbError::Rejected);
                    }
                    let changed = conn.execute(
                        "UPDATE guild SET materials = ?1, funds = ?2
                         WHERE id = ?3 AND materials = ?4 AND funds = ?5",
                        params![
                            update.materials_after,
                            update.money_after,
                            update.guild_id,
                            update.materials_before,
                            update.money_before,
                        ],
                    )?;
                    if changed != 1 {
                        return Err(DbError::Rejected);
                    }
                }
                save_state_in(conn, &state)?;
                if let Some(receipt) = &receipt {
                    append_economy_receipt_in(conn, receipt)?;
                }
                Ok(())
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;
    use crate::{DbConfig, EconomyCommit, NewRole, RoleStore, Spawn};

    struct TestRoot(PathBuf);

    impl Drop for TestRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn temp_root(prefix: &str) -> TestRoot {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let path = std::env::temp_dir().join(format!(
                "{prefix}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match std::fs::create_dir(&path) {
                Ok(()) => return TestRoot(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("failed to create temp root: {error}"),
            }
        }
    }

    fn open(root: &TestRoot) -> (PathBuf, Arc<Db>) {
        let path = root.0.join("prontera.db");
        let db = Arc::new(Db::open(DbConfig::new(&path)).unwrap());
        (path, db)
    }

    async fn guild(db: &Arc<Db>, name: &str, materials: i64, funds: i64) -> (i64, i64) {
        let roles = RoleStore::new(db.clone(), 6);
        let role = roles
            .create(NewRole {
                account: name,
                area: 1,
                name,
                sex: 1,
                career: 1000,
                hair: 0,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();
        let guild_id = crate::GuildStore::new(db.clone())
            .create(
                role.id,
                name.into(),
                1000,
                10,
                0,
                String::new(),
                Vec::new(),
                1,
            )
            .await
            .unwrap();
        db.write(move |conn| {
            conn.execute(
                "UPDATE guild SET materials = ?1, funds = ?2 WHERE id = ?3",
                params![materials, funds, guild_id],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        (guild_id, role.id)
    }

    fn receipt(operation_id: &str) -> EconomyCommit {
        EconomyCommit {
            operation_id: operation_id.into(),
            actor_account: "actor".into(),
            actor_role: 7,
            command_kind: "guild-market/buy".into(),
            request_fingerprint: format!("fingerprint-{operation_id}"),
            source_key: operation_id.into(),
            intent_hash: format!("intent-{operation_id}"),
            intent_payload: b"{}".to_vec(),
            outcome: b"committed".to_vec(),
            child_receipts: Vec::new(),
            before_revisions: "[]".into(),
            after_revisions: "[]".into(),
            leg_count: 1,
            effective_utc_ms: 1_700_000_000_000,
        }
    }

    #[tokio::test]
    async fn round_trips_overwrites_deletes_preserves_corrupt_bytes_and_survives_reopen() {
        let root = temp_root("ro3db-market");
        let (path, db) = open(&root);
        let store = GuildMarketStore::new(db.clone());

        assert_eq!(store.load().await.unwrap(), None);

        let first = br#"{"NextId":2,"RecentAvgPrice":500}"#.to_vec();
        store.save(first.clone()).await.unwrap();
        assert_eq!(store.load().await.unwrap(), Some(first));

        // Corrupt bytes are preserved verbatim; the store never parses or rewrites them.
        let corrupt = b"{not-json".to_vec();
        store.save(corrupt.clone()).await.unwrap();
        assert_eq!(store.load().await.unwrap(), Some(corrupt.clone()));

        let singleton: i64 = db
            .read(|conn| {
                Ok(conn.query_row("SELECT COUNT(*) FROM guild_market", [], |row| row.get(0))?)
            })
            .await
            .unwrap();
        assert_eq!(singleton, 1);

        drop(store);
        drop(db);
        let db = Arc::new(Db::open(DbConfig::new(&path)).unwrap());
        let store = GuildMarketStore::new(db);
        assert_eq!(store.load().await.unwrap(), Some(corrupt));
        assert!(store.delete().await.unwrap());
        assert!(!store.delete().await.unwrap());
        assert_eq!(store.load().await.unwrap(), None);
    }

    #[tokio::test]
    async fn commit_updates_balances_state_and_receipt_atomically() {
        let root = temp_root("ro3db-market-commit");
        let (_, db) = open(&root);
        let store = GuildMarketStore::new(db.clone());
        let (buyer, _) = guild(&db, "Buyer", 0, 10_000).await;
        let (seller, _) = guild(&db, "Seller", 5, 0).await;

        let state = b"{\"NextId\":1}".to_vec();
        store
            .commit(
                state.clone(),
                vec![
                    GuildMarketBalanceUpdate {
                        guild_id: buyer,
                        materials_before: 0,
                        materials_after: 10,
                        money_before: 10_000,
                        money_after: 5_000,
                    },
                    GuildMarketBalanceUpdate {
                        guild_id: seller,
                        materials_before: 5,
                        materials_after: 5,
                        money_before: 0,
                        money_after: 2_438,
                    },
                ],
                Some(receipt("market-buy-1")),
            )
            .await
            .unwrap();

        assert_eq!(store.load().await.unwrap(), Some(state.clone()));
        assert_eq!(
            store.load_guild_balance(buyer).await.unwrap(),
            Some((10, 5_000))
        );
        assert_eq!(
            store.load_guild_balance(seller).await.unwrap(),
            Some((5, 2_438))
        );
        let resources = store.load_guild_resources(buyer).await.unwrap().unwrap();
        assert_eq!(resources.materials, 10);
        assert_eq!(resources.money, 5_000);
        let stored_receipts: i64 = db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM operation_receipt WHERE operation_id = ?1",
                    ["market-buy-1"],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(stored_receipts, 1);

        // A stale expected balance rejects the whole commit: balances and blob roll back.
        let failed = store
            .commit(
                b"{\"NextId\":2}".to_vec(),
                vec![GuildMarketBalanceUpdate {
                    guild_id: buyer,
                    materials_before: 0,
                    materials_after: 20,
                    money_before: 10_000,
                    money_after: 0,
                }],
                None,
            )
            .await;
        assert!(failed.is_err());
        assert_eq!(
            store.load_guild_balance(buyer).await.unwrap(),
            Some((10, 5_000))
        );
        assert_eq!(store.load().await.unwrap(), Some(state));

        // Duplicate guild updates and negative balances fail before writing anything.
        assert!(store
            .commit(
                b"dup".to_vec(),
                vec![
                    GuildMarketBalanceUpdate {
                        guild_id: buyer,
                        materials_before: 10,
                        materials_after: 9,
                        money_before: 5_000,
                        money_after: 5_000,
                    },
                    GuildMarketBalanceUpdate {
                        guild_id: buyer,
                        materials_before: 9,
                        materials_after: 8,
                        money_before: 5_000,
                        money_after: 5_000,
                    },
                ],
                None,
            )
            .await
            .is_err());
        assert!(store
            .commit(
                b"neg".to_vec(),
                vec![GuildMarketBalanceUpdate {
                    guild_id: buyer,
                    materials_before: 10,
                    materials_after: -1,
                    money_before: 5_000,
                    money_after: 5_000,
                }],
                None,
            )
            .await
            .is_err());
        assert_eq!(
            store.load_guild_balance(buyer).await.unwrap(),
            Some((10, 5_000))
        );

        // A failed economy receipt rolls back the guild balance and blob changes too.
        let bad = EconomyCommit {
            operation_id: "market-bad".into(),
            source_key: "market-bad".into(),
            ..receipt("market-bad")
        };
        db.write(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER fail_market_receipt BEFORE INSERT ON operation_receipt
                 BEGIN SELECT RAISE(FAIL, 'blocked receipt'); END;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
        assert!(store
            .commit(
                b"receipt-rollback".to_vec(),
                vec![GuildMarketBalanceUpdate {
                    guild_id: buyer,
                    materials_before: 10,
                    materials_after: 1,
                    money_before: 5_000,
                    money_after: 1,
                }],
                Some(bad),
            )
            .await
            .is_err());
        assert_eq!(
            store.load_guild_balance(buyer).await.unwrap(),
            Some((10, 5_000))
        );
        assert_eq!(
            store.load().await.unwrap(),
            Some(b"{\"NextId\":1}".to_vec())
        );
    }
}

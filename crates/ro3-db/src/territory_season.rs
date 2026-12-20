//! Durable territory-season/glory JSON blobs.
//!
//! The parent migration owns these tables (schema version is deliberately unchanged
//! here). Codecs and validation live in `ro3-world::territory_season`; this store never
//! parses or repairs bytes. Writes compare the previously observed bytes so a stale
//! runtime cannot overwrite a newer season transition or reward claim.
//!
//! ```sql
//! CREATE TABLE territory_season_world(
//!     id INTEGER PRIMARY KEY CHECK(id = 1),
//!     state BLOB NOT NULL
//! );
//! CREATE TABLE territory_season_role(
//!     role_id INTEGER PRIMARY KEY,
//!     state BLOB NOT NULL
//! );
//! CREATE TABLE territory_season_archive(
//!     epoch TEXT PRIMARY KEY,
//!     state BLOB NOT NULL
//! );
//! ```

use std::sync::Arc;

use rusqlite::{params, Connection, OptionalExtension};

use crate::{Db, DbError};

/// Parent-owned migration schema for territory season/glory state.
pub const TERRITORY_SEASON_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS territory_season_world(
    id INTEGER PRIMARY KEY CHECK(id = 1),
    state BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS territory_season_role(
    role_id INTEGER PRIMARY KEY,
    state BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS territory_season_archive(
    epoch TEXT PRIMARY KEY,
    state BLOB NOT NULL
);
"#;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerritorySeasonRoleRow {
    pub role_id: i64,
    pub state: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerritorySeasonArchiveRow {
    pub epoch: String,
    pub state: Vec<u8>,
}

#[derive(Clone)]
pub struct TerritorySeasonStore {
    db: Arc<Db>,
}

fn compare_and_write(
    conn: &Connection,
    table: &str,
    key_column: &str,
    key: impl rusqlite::ToSql,
    expected: Option<Vec<u8>>,
    state: &[u8],
) -> Result<(), DbError> {
    match expected {
        None => {
            let changed = conn.execute(
                &format!("INSERT INTO {table}({key_column}, state) VALUES(?1, ?2)"),
                params![key, state],
            )?;
            if changed != 1 {
                return Err(DbError::Commit(format!("{table} row already exists")));
            }
        }
        Some(expected) => {
            let changed = conn.execute(
                &format!("UPDATE {table} SET state = ?1 WHERE {key_column} = ?2 AND state = ?3"),
                params![state, key, expected],
            )?;
            if changed != 1 {
                return Err(DbError::Commit(format!(
                    "{table} compare-and-swap conflict"
                )));
            }
        }
    }
    Ok(())
}

impl TerritorySeasonStore {
    pub fn new(db: Arc<Db>) -> Self {
        Self { db }
    }

    pub async fn load_world(&self) -> Result<Option<Vec<u8>>, DbError> {
        self.db
            .read(|conn| {
                conn.query_row(
                    "SELECT state FROM territory_season_world WHERE id = 1",
                    [],
                    |row| row.get(0),
                )
                .optional()
                .map_err(Into::into)
            })
            .await
    }

    /// `expected = None` inserts; `Some(previous_bytes)` is an optimistic CAS.
    pub async fn save_world(
        &self,
        expected: Option<Vec<u8>>,
        state: Vec<u8>,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                compare_and_write(conn, "territory_season_world", "id", 1, expected, &state)
            })
            .await
    }

    /// Archives the exact previous world state and installs the next one atomically.
    /// `archived` is `(epoch, exact_previous_bytes)` when a rollover occurred.
    pub async fn save_world_with_archive(
        &self,
        expected: Option<Vec<u8>>,
        archived: Option<(String, Vec<u8>)>,
        state: Vec<u8>,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                compare_and_write(conn, "territory_season_world", "id", 1, expected, &state)?;
                if let Some((epoch, previous)) = archived {
                    conn.execute(
                        "INSERT OR IGNORE INTO territory_season_archive(epoch, state) VALUES(?1, ?2)",
                        params![epoch, previous],
                    )?;
                    let existing: Vec<u8> = conn.query_row(
                        "SELECT state FROM territory_season_archive WHERE epoch = ?1",
                        [epoch],
                        |row| row.get(0),
                    )?;
                    if existing != previous {
                        return Err(DbError::Commit(
                            "territory season archive differs from existing epoch".into(),
                        ));
                    }
                }
                Ok(())
            })
            .await
    }

    pub async fn load_role(&self, role_id: i64) -> Result<Option<Vec<u8>>, DbError> {
        self.db
            .read(move |conn| {
                conn.query_row(
                    "SELECT state FROM territory_season_role WHERE role_id = ?1",
                    [role_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(Into::into)
            })
            .await
    }

    pub async fn save_role(
        &self,
        role_id: i64,
        expected: Option<Vec<u8>>,
        state: Vec<u8>,
    ) -> Result<(), DbError> {
        if role_id <= 0 {
            return Err(DbError::Rejected);
        }
        self.db
            .write(move |conn| {
                compare_and_write(
                    conn,
                    "territory_season_role",
                    "role_id",
                    role_id,
                    expected,
                    &state,
                )
            })
            .await
    }

    /// Current world bytes and every role row from one committed read snapshot.
    /// RankService must not combine an old epoch with newer role points.
    pub async fn load_current_snapshot(
        &self,
    ) -> Result<(Option<Vec<u8>>, Vec<TerritorySeasonRoleRow>), DbError> {
        self.db
            .read(|conn| {
                let tx = conn.unchecked_transaction()?;
                let world = tx
                    .query_row(
                        "SELECT state FROM territory_season_world WHERE id = 1",
                        [],
                        |row| row.get(0),
                    )
                    .optional()?;
                let mut statement = tx
                    .prepare("SELECT role_id, state FROM territory_season_role ORDER BY role_id")?;
                let roles = statement
                    .query_map([], |row| {
                        Ok(TerritorySeasonRoleRow {
                            role_id: row.get(0)?,
                            state: row.get(1)?,
                        })
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                drop(statement);
                tx.commit()?;
                Ok((world, roles))
            })
            .await
    }

    /// Every role row in deterministic order; the world adapter decodes and skips
    /// nothing, so one corrupt row fails the complete standings scan closed.
    pub async fn all_roles(&self) -> Result<Vec<TerritorySeasonRoleRow>, DbError> {
        self.db
            .read(|conn| {
                let mut statement = conn
                    .prepare("SELECT role_id, state FROM territory_season_role ORDER BY role_id")?;
                let rows = statement.query_map([], |row| {
                    Ok(TerritorySeasonRoleRow {
                        role_id: row.get(0)?,
                        state: row.get(1)?,
                    })
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(Into::into)
            })
            .await
    }

    pub async fn load_archive(&self, epoch: &str) -> Result<Option<Vec<u8>>, DbError> {
        let epoch = epoch.to_string();
        self.db
            .read(move |conn| {
                conn.query_row(
                    "SELECT state FROM territory_season_archive WHERE epoch = ?1",
                    [epoch],
                    |row| row.get(0),
                )
                .optional()
                .map_err(Into::into)
            })
            .await
    }

    pub async fn save_archive(
        &self,
        epoch: String,
        expected: Option<Vec<u8>>,
        state: Vec<u8>,
    ) -> Result<(), DbError> {
        if epoch.is_empty() {
            return Err(DbError::Rejected);
        }
        self.db
            .write(move |conn| {
                compare_and_write(
                    conn,
                    "territory_season_archive",
                    "epoch",
                    epoch,
                    expected,
                    &state,
                )
            })
            .await
    }

    pub async fn all_archives(&self) -> Result<Vec<TerritorySeasonArchiveRow>, DbError> {
        self.db
            .read(|conn| {
                let mut statement = conn
                    .prepare("SELECT epoch, state FROM territory_season_archive ORDER BY epoch")?;
                let rows = statement.query_map([], |row| {
                    Ok(TerritorySeasonArchiveRow {
                        epoch: row.get(0)?,
                        state: row.get(1)?,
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
    use crate::DbConfig;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TestRoot(PathBuf);
    impl Drop for TestRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    async fn fixture() -> (TestRoot, Arc<Db>) {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = TestRoot(std::env::temp_dir().join(format!(
            "ro3db-territory-season-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )));
        let db = Arc::new(Db::open(DbConfig::new(root.0.join("prontera.db"))).unwrap());
        db.write(|conn| {
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS territory_season_world(id INTEGER PRIMARY KEY CHECK(id=1), state BLOB NOT NULL);
                 CREATE TABLE IF NOT EXISTS territory_season_role(role_id INTEGER PRIMARY KEY, state BLOB NOT NULL);
                 CREATE TABLE IF NOT EXISTS territory_season_archive(epoch TEXT PRIMARY KEY, state BLOB NOT NULL);",
            )?;
            Ok(())
        })
        .await
        .unwrap();
        (root, db)
    }

    #[tokio::test]
    async fn persistence_cas_reopen_and_corrupt_bytes_are_opaque() {
        let (root, db) = fixture().await;
        let store = TerritorySeasonStore::new(db.clone());
        assert_eq!(store.load_world().await.unwrap(), None);
        assert_eq!(store.load_role(7).await.unwrap(), None);
        assert!(store.all_roles().await.unwrap().is_empty());
        assert!(store.all_archives().await.unwrap().is_empty());

        let world = br#"{"Epoch":"s1","GlorySettle":[]}"#.to_vec();
        store.save_world(None, world.clone()).await.unwrap();
        assert!(store.save_world(None, b"{}".to_vec()).await.is_err());
        let next = br#"{"Epoch":"s2","GlorySettle":["s1"]}"#.to_vec();
        store
            .save_world(Some(world.clone()), next.clone())
            .await
            .unwrap();
        assert!(store
            .save_world(Some(world), b"stale".to_vec())
            .await
            .is_err());

        // A damaged blob is stored/returned byte-for-byte, never silently reset.
        let corrupt = b"{broken".to_vec();
        store.save_role(7, None, corrupt.clone()).await.unwrap();
        store.save_role(9, None, b"null".to_vec()).await.unwrap();
        assert_eq!(store.load_role(7).await.unwrap(), Some(corrupt));
        assert!(store.save_role(0, None, vec![]).await.is_err());
        let (snapshot_world, snapshot_roles) = store.load_current_snapshot().await.unwrap();
        assert_eq!(snapshot_world, Some(next.clone()));
        assert_eq!(snapshot_roles.len(), 2);
        assert_eq!(snapshot_roles[0].role_id, 7);
        assert_eq!(snapshot_roles[0].state, b"{broken".to_vec());
        assert_eq!(snapshot_roles[1].role_id, 9);
        store
            .save_archive("s1".into(), None, b"old".to_vec())
            .await
            .unwrap();
        assert_eq!(
            store.load_archive("s1").await.unwrap(),
            Some(b"old".to_vec())
        );

        drop(store);
        drop(db);
        let db = Arc::new(Db::open(DbConfig::new(root.0.join("prontera.db"))).unwrap());
        let store = TerritorySeasonStore::new(db);
        assert_eq!(store.load_world().await.unwrap(), Some(next));
        assert_eq!(store.load_role(7).await.unwrap(), Some(b"{broken".to_vec()));
        assert_eq!(store.all_roles().await.unwrap()[0].role_id, 7);
        assert_eq!(store.all_roles().await.unwrap()[1].role_id, 9);
        assert_eq!(store.all_archives().await.unwrap()[0].epoch, "s1");
    }

    #[tokio::test]
    async fn world_archive_commit_rolls_back_on_duplicate_or_stale_state() {
        let (_root, db) = fixture().await;
        let store = TerritorySeasonStore::new(db);
        let old = b"old-world".to_vec();
        store.save_world(None, old.clone()).await.unwrap();
        let new = b"new-world".to_vec();
        store
            .save_world_with_archive(Some(old.clone()), Some(("s1".into(), old)), new.clone())
            .await
            .unwrap();
        assert_eq!(store.load_world().await.unwrap(), Some(new.clone()));
        assert_eq!(
            store.load_archive("s1").await.unwrap(),
            Some(b"old-world".to_vec())
        );
        // Revisiting an already archived epoch is idempotent when bytes match.
        store
            .save_world_with_archive(
                Some(new.clone()),
                Some(("s1".into(), b"old-world".to_vec())),
                new.clone(),
            )
            .await
            .unwrap();

        let unchanged = store.load_world().await.unwrap();
        assert!(store
            .save_world_with_archive(
                Some(b"stale".to_vec()),
                Some(("s2".into(), b"previous".to_vec())),
                b"next".to_vec(),
            )
            .await
            .is_err());
        assert_eq!(store.load_world().await.unwrap(), unchanged);
        assert_eq!(store.load_archive("s2").await.unwrap(), None);

        assert!(store
            .save_world_with_archive(
                unchanged,
                Some(("s1".into(), b"duplicate".to_vec())),
                b"next".to_vec(),
            )
            .await
            .is_err());
        assert_eq!(
            store.load_world().await.unwrap(),
            Some(b"new-world".to_vec())
        );
        assert_eq!(
            store.load_archive("s1").await.unwrap(),
            Some(b"old-world".to_vec())
        );
    }
}

//! SQLite persistence for the territory escort aggregate.
//!
//! The world module owns the JSON codec and validation. This store deliberately
//! treats both payloads as opaque bytes so a corrupt blob is rejected by
//! `ro3_world::territory_escort` rather than silently reset here.
//!
//! Parent-owned migration (the next schema version; this module does not change
//! `SCHEMA_VERSION`):
//!
//! ```sql
//! CREATE TABLE IF NOT EXISTS territory_escort(
//!     id    INTEGER PRIMARY KEY CHECK(id = 1),
//!     state BLOB NOT NULL
//! );
//! CREATE TABLE IF NOT EXISTS territory_escort_role(
//!     role_id INTEGER PRIMARY KEY,
//!     state   BLOB NOT NULL
//! );
//! ```
//!
//! `save_snapshot` writes the realm ledger and all supplied role changes in one
//! writer transaction. A failure on any row therefore cannot expose a submitted
//! cart without its role score, or a claimed reward without its claim marker.

use std::sync::Arc;

use rusqlite::{params, Connection, OptionalExtension};

use super::{Db, DbError};

/// Schema expected by [`EscortStore`]. Kept next to the store so the parent
/// migration and tests use exactly the same table shape.
pub const TERRITORY_ESCORT_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS territory_escort(
    id    INTEGER PRIMARY KEY CHECK(id = 1),
    state BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS territory_escort_role(
    role_id INTEGER PRIMARY KEY,
    state   BLOB NOT NULL
);
"#;

#[derive(Clone)]
pub struct EscortStore {
    db: Arc<Db>,
}

impl EscortStore {
    pub fn new(db: Arc<Db>) -> Self {
        Self { db }
    }

    /// Reads the realm ledger. `None` means no escort state has been committed.
    pub async fn load_ledger(&self) -> Result<Option<Vec<u8>>, DbError> {
        self.db
            .read(|conn| {
                conn.query_row(
                    "SELECT state FROM territory_escort WHERE id = 1",
                    [],
                    |row| row.get(0),
                )
                .optional()
                .map_err(Into::into)
            })
            .await
    }

    /// Reads every persisted role state in deterministic role order.
    pub async fn load_roles(&self) -> Result<Vec<(i64, Vec<u8>)>, DbError> {
        self.db
            .read(|conn| {
                let mut statement = conn
                    .prepare("SELECT role_id, state FROM territory_escort_role ORDER BY role_id")?;
                let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(Into::into)
            })
            .await
    }

    /// Reads the ledger and role rows in one SQLite read transaction, avoiding a
    /// mixed snapshot when a writer commits between the two queries.
    pub async fn load_snapshot(&self) -> Result<(Option<Vec<u8>>, Vec<(i64, Vec<u8>)>), DbError> {
        self.load_snapshot_inner(None).await
    }

    #[cfg(test)]
    async fn load_snapshot_with_barrier(
        &self,
        barrier: fn(),
    ) -> Result<(Option<Vec<u8>>, Vec<(i64, Vec<u8>)>), DbError> {
        self.load_snapshot_inner(Some(barrier)).await
    }

    async fn load_snapshot_inner(
        &self,
        barrier: Option<fn()>,
    ) -> Result<(Option<Vec<u8>>, Vec<(i64, Vec<u8>)>), DbError> {
        self.db
            .read(move |conn| {
                let tx = conn.unchecked_transaction()?;
                let ledger = tx
                    .query_row(
                        "SELECT state FROM territory_escort WHERE id = 1",
                        [],
                        |row| row.get(0),
                    )
                    .optional()?;
                if let Some(barrier) = barrier {
                    barrier();
                }
                let mut statement = tx
                    .prepare("SELECT role_id, state FROM territory_escort_role ORDER BY role_id")?;
                let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
                let roles = rows.collect::<rusqlite::Result<Vec<_>>>()?;
                drop(statement);
                tx.commit()?;
                Ok((ledger, roles))
            })
            .await
    }

    /// Upserts the whole realm ledger.
    pub async fn save_ledger(&self, state: Vec<u8>) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                upsert_ledger(conn, &state)?;
                Ok(())
            })
            .await
    }

    /// Reads one role's opaque state, or `None` when no row exists.
    pub async fn load_role(&self, role_id: i64) -> Result<Option<Vec<u8>>, DbError> {
        self.db
            .read(move |conn| {
                conn.query_row(
                    "SELECT state FROM territory_escort_role WHERE role_id = ?1",
                    [role_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(Into::into)
            })
            .await
    }

    /// Upserts one role's opaque state.
    pub async fn save_role(&self, role_id: i64, state: Vec<u8>) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                upsert_role(conn, role_id, &state)?;
                Ok(())
            })
            .await
    }

    /// Removes one role row. Returns whether a row existed.
    pub async fn delete_role(&self, role_id: i64) -> Result<bool, DbError> {
        self.db
            .write(move |conn| {
                Ok(conn.execute(
                    "DELETE FROM territory_escort_role WHERE role_id = ?1",
                    [role_id],
                )? > 0)
            })
            .await
    }

    /// Atomically upserts the realm ledger, upserts `roles`, and removes
    /// `remove_roles`. The world adapter passes its staged role changes only
    /// after the corresponding pure transition has succeeded.
    pub async fn save_snapshot(
        &self,
        ledger: Vec<u8>,
        roles: Vec<(i64, Vec<u8>)>,
        remove_roles: Vec<i64>,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                upsert_ledger(conn, &ledger)?;
                for (role_id, state) in &roles {
                    upsert_role(conn, *role_id, state)?;
                }
                for role_id in &remove_roles {
                    conn.execute(
                        "DELETE FROM territory_escort_role WHERE role_id = ?1",
                        [role_id],
                    )?;
                }
                Ok(())
            })
            .await
    }
}

fn upsert_ledger(conn: &Connection, state: &[u8]) -> Result<(), DbError> {
    conn.execute(
        "INSERT INTO territory_escort(id, state) VALUES(1, ?1)
         ON CONFLICT(id) DO UPDATE SET state = excluded.state",
        params![state],
    )?;
    Ok(())
}

fn upsert_role(conn: &Connection, role_id: i64, state: &[u8]) -> Result<(), DbError> {
    if role_id <= 0 {
        return Err(DbError::Rejected);
    }
    conn.execute(
        "INSERT INTO territory_escort_role(role_id, state) VALUES(?1, ?2)
         ON CONFLICT(role_id) DO UPDATE SET state = excluded.state",
        params![role_id, state],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;
    use crate::DbConfig;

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

    async fn open(root: &TestRoot) -> (PathBuf, Arc<Db>) {
        let path = root.0.join("prontera.db");
        let db = Arc::new(Db::open(DbConfig::new(&path)).unwrap());
        db.write(|conn| {
            conn.execute_batch(TERRITORY_ESCORT_SCHEMA_SQL)?;
            Ok(())
        })
        .await
        .unwrap();
        (path, db)
    }

    #[tokio::test]
    async fn ledger_and_roles_round_trip_overwrite_delete_and_survive_reopen() {
        let root = temp_root("ro3db-territory-escort");
        let (path, db) = open(&root).await;
        let store = EscortStore::new(db.clone());

        assert_eq!(store.load_snapshot().await.unwrap(), (None, Vec::new()));
        let first_ledger = br#"{"NextCartId":2,"Carts":{"1":{}}}"#.to_vec();
        let first_role = br#"{"ScoreByRound":{"1":3000}}"#.to_vec();
        store
            .save_snapshot(
                first_ledger.clone(),
                vec![(11, first_role.clone())],
                Vec::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            store.load_snapshot().await.unwrap(),
            (Some(first_ledger.clone()), vec![(11, first_role.clone())])
        );

        let second_ledger = br#"{"NextCartId":3,"Carts":{}}"#.to_vec();
        let second_role = br#"{"ScoreByRound":{"1":3600},"ClaimedByRound":{"1":[0]}}"#.to_vec();
        store
            .save_snapshot(
                second_ledger.clone(),
                vec![(11, second_role.clone()), (12, b"{}".to_vec())],
                Vec::new(),
            )
            .await
            .unwrap();

        drop(store);
        drop(db);
        let db = Arc::new(Db::open(DbConfig::new(&path)).unwrap());
        let store = EscortStore::new(db);
        assert_eq!(
            store.load_snapshot().await.unwrap(),
            (
                Some(second_ledger),
                vec![(11, second_role.clone()), (12, b"{}".to_vec())]
            )
        );

        assert!(store.delete_role(12).await.unwrap());
        assert!(!store.delete_role(12).await.unwrap());
        assert_eq!(
            store.load_roles().await.unwrap(),
            vec![(11, second_role.clone())]
        );
        assert_eq!(store.load_role(11).await.unwrap(), Some(second_role));
        assert_eq!(store.load_role(12).await.unwrap(), None);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn load_snapshot_holds_one_read_snapshot_across_a_concurrent_commit() {
        use std::sync::mpsc;
        use std::time::Duration;

        let root = temp_root("ro3db-territory-escort-snapshot");
        let (_, db) = open(&root).await;
        let store = EscortStore::new(db.clone());
        store
            .save_snapshot(
                b"ledger-old".to_vec(),
                vec![(11, b"role-old".to_vec())],
                Vec::new(),
            )
            .await
            .unwrap();

        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        static BARRIER: std::sync::Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>> =
            std::sync::Mutex::new(None);
        *BARRIER.lock().unwrap() = Some((started_tx, release_rx));
        fn pause_between_reads() {
            let (started_tx, release_rx) = BARRIER
                .lock()
                .unwrap()
                .take()
                .expect("snapshot test barrier must be armed");
            let _ = started_tx.send(());
            let _ = release_rx.recv_timeout(Duration::from_secs(5));
        }

        let snapshot = tokio::spawn({
            let store = store.clone();
            async move { store.load_snapshot_with_barrier(pause_between_reads).await }
        });
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        store
            .save_snapshot(
                b"ledger-new".to_vec(),
                vec![(11, b"role-new".to_vec())],
                Vec::new(),
            )
            .await
            .unwrap();
        release_tx.send(()).unwrap();
        assert_eq!(
            snapshot.await.unwrap().unwrap(),
            (
                Some(b"ledger-old".to_vec()),
                vec![(11, b"role-old".to_vec())]
            )
        );
    }

    #[tokio::test]
    async fn snapshot_failure_rolls_back_ledger_and_every_role_row() {
        let root = temp_root("ro3db-territory-escort-atomic");
        let (_, db) = open(&root).await;
        let store = EscortStore::new(db.clone());
        store
            .save_snapshot(
                b"ledger-v1".to_vec(),
                vec![(11, b"role-v1".to_vec())],
                Vec::new(),
            )
            .await
            .unwrap();
        db.write(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER fail_escort_role BEFORE INSERT ON territory_escort_role
                 WHEN NEW.role_id = 12
                 BEGIN SELECT RAISE(FAIL, 'blocked escort role'); END;
                 CREATE TRIGGER fail_escort_role_delete BEFORE DELETE ON territory_escort_role
                 WHEN OLD.role_id = 11
                 BEGIN SELECT RAISE(FAIL, 'blocked escort role delete'); END;",
            )?;
            Ok(())
        })
        .await
        .unwrap();

        assert!(store
            .save_snapshot(
                b"ledger-v2".to_vec(),
                vec![(11, b"role-v2".to_vec()), (12, b"role-new".to_vec())],
                Vec::new(),
            )
            .await
            .is_err());
        assert_eq!(
            store.load_snapshot().await.unwrap(),
            (Some(b"ledger-v1".to_vec()), vec![(11, b"role-v1".to_vec())])
        );

        // Explicit removals participate in the same transaction.
        assert!(store
            .save_snapshot(b"ledger-v3".to_vec(), Vec::new(), vec![11, 12])
            .await
            .is_err());
        assert_eq!(
            store.load_snapshot().await.unwrap(),
            (Some(b"ledger-v1".to_vec()), vec![(11, b"role-v1".to_vec())])
        );
    }

    #[tokio::test]
    async fn invalid_role_ids_are_rejected_without_touching_the_ledger() {
        let root = temp_root("ro3db-territory-escort-invalid");
        let (_, db) = open(&root).await;
        let store = EscortStore::new(db);
        assert!(store.save_role(0, b"{}".to_vec()).await.is_err());
        assert!(store
            .save_snapshot(b"ledger".to_vec(), vec![(-1, b"{}".to_vec())], Vec::new())
            .await
            .is_err());
        assert_eq!(store.load_snapshot().await.unwrap(), (None, Vec::new()));
    }
}

//! Durable guild campfire state (`guild_campfire`).
//!
//! Mirrors upstream `GuildCampfirePlans.cs`: one opaque state blob per guild,
//! read by `CampfireReadPlan` and upserted by `CampfireWritePlan` /
//! `GuildCampfireStatePlan`. The JSON/protobuf codec lives in
//! `ro3-world::guild_campfire`; this store never parses or rewrites corrupt bytes.

use std::sync::Arc;

use rusqlite::OptionalExtension;

use crate::{Db, DbError};

#[derive(Clone)]
pub struct GuildCampfireStore {
    db: Arc<Db>,
}

impl GuildCampfireStore {
    pub fn new(db: Arc<Db>) -> Self {
        Self { db }
    }

    /// Reads the opaque state blob, or `None` when the guild has no row.
    pub async fn load(&self, guild_id: i64) -> Result<Option<Vec<u8>>, DbError> {
        self.db
            .read(move |conn| {
                conn.query_row(
                    "SELECT state FROM guild_campfire WHERE guild_id = ?1",
                    [guild_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(Into::into)
            })
            .await
    }

    /// Upserts the whole state blob, matching upstream `GuildCampfireStatePlan`.
    pub async fn save(&self, guild_id: i64, state: Vec<u8>) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO guild_campfire(guild_id, state) VALUES(?1, ?2)
                     ON CONFLICT(guild_id) DO UPDATE SET state = excluded.state",
                    (guild_id, state),
                )?;
                Ok(())
            })
            .await
    }

    /// Removes the guild's row; returns whether a row existed.
    pub async fn delete(&self, guild_id: i64) -> Result<bool, DbError> {
        self.db
            .write(move |conn| {
                Ok(conn.execute("DELETE FROM guild_campfire WHERE guild_id = ?1", [guild_id])? > 0)
            })
            .await
    }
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

    fn open(root: &TestRoot) -> (PathBuf, Arc<Db>) {
        let path = root.0.join("prontera.db");
        let db = Arc::new(Db::open(DbConfig::new(&path)).unwrap());
        (path, db)
    }

    #[tokio::test]
    async fn saves_loads_overwrites_deletes_and_survives_reopen() {
        let root = temp_root("ro3db-campfire");
        let (path, db) = open(&root);
        let store = GuildCampfireStore::new(db.clone());

        assert_eq!(store.load(7).await.unwrap(), None);

        let first = br#"{"Day":7,"Exp":10,"FuelCount":{"42":1},"BossDead":false}"#.to_vec();
        store.save(7, first.clone()).await.unwrap();
        assert_eq!(store.load(7).await.unwrap(), Some(first));

        // Upsert replaces the whole blob; an opaque corrupt blob is preserved untouched.
        let second = b"not-json-but-opaque".to_vec();
        store.save(7, second.clone()).await.unwrap();
        assert_eq!(store.load(7).await.unwrap(), Some(second.clone()));
        assert_eq!(store.load(8).await.unwrap(), None);

        let kept = b"persisted".to_vec();
        store.save(9, kept.clone()).await.unwrap();
        drop(store);
        drop(db);
        let db = Arc::new(Db::open(DbConfig::new(&path)).unwrap());
        let store = GuildCampfireStore::new(db);
        assert_eq!(store.load(7).await.unwrap(), Some(second));
        assert_eq!(store.load(9).await.unwrap(), Some(kept));

        assert!(store.delete(7).await.unwrap());
        assert!(!store.delete(7).await.unwrap());
        assert_eq!(store.load(7).await.unwrap(), None);
        assert_eq!(store.load(9).await.unwrap(), Some(b"persisted".to_vec()));
    }
}

//! Durable territory-war machine state (`war_machine_guild`, `war_machine_room`).
//!
//! Upstream `GuildWartimeService` / `WarMachineService` keeps the guild warehouse,
//! reservations, build jobs and standing battle machines in service-level collections;
//! no upstream SQLite table layout for this slice was available when this module was
//! written. The schema below is therefore **inferred local schema**: one opaque state
//! BLOB per guild and one opaque state BLOB per battle room, matching the existing
//! `guild_campfire` / `guild_caravan` persistence style. The JSON codec and corruption
//! policy live in `ro3-world::war_machines`; this store never parses or rewrites bytes.
//!
//! Required migration (parent-owned `ro3-db::lib.rs`, next schema version):
//!
//! ```sql
//! CREATE TABLE IF NOT EXISTS war_machine_guild(
//!     guild_id INTEGER PRIMARY KEY,
//!     state BLOB NOT NULL
//! );
//! CREATE TABLE IF NOT EXISTS war_machine_room(
//!     room_id INTEGER PRIMARY KEY,
//!     state BLOB NOT NULL
//! );
//! ```

use std::sync::Arc;

use rusqlite::{params, Connection, OptionalExtension};

use super::{Db, DbError};

#[derive(Clone)]
pub struct WarMachineStore {
    db: Arc<Db>,
}

fn upsert_guild(conn: &Connection, guild_id: i64, state: &[u8]) -> Result<(), DbError> {
    conn.execute(
        "INSERT INTO war_machine_guild(guild_id, state) VALUES(?1, ?2)
         ON CONFLICT(guild_id) DO UPDATE SET state = excluded.state",
        params![guild_id, state],
    )?;
    Ok(())
}

fn upsert_room(conn: &Connection, room_id: i64, state: &[u8]) -> Result<(), DbError> {
    conn.execute(
        "INSERT INTO war_machine_room(room_id, state) VALUES(?1, ?2)
         ON CONFLICT(room_id) DO UPDATE SET state = excluded.state",
        params![room_id, state],
    )?;
    Ok(())
}

impl WarMachineStore {
    pub fn new(db: Arc<Db>) -> Self {
        Self { db }
    }

    /// Reads the guild's opaque state blob, or `None` when it has no row.
    pub async fn load_guild(&self, guild_id: i64) -> Result<Option<Vec<u8>>, DbError> {
        self.db
            .read(move |conn| {
                conn.query_row(
                    "SELECT state FROM war_machine_guild WHERE guild_id = ?1",
                    [guild_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(Into::into)
            })
            .await
    }

    /// Upserts the whole guild state blob.
    pub async fn save_guild(&self, guild_id: i64, state: Vec<u8>) -> Result<(), DbError> {
        self.db
            .write(move |conn| upsert_guild(conn, guild_id, &state))
            .await
    }

    /// Removes the guild's row; returns whether a row existed.
    pub async fn delete_guild(&self, guild_id: i64) -> Result<bool, DbError> {
        self.db
            .write(move |conn| {
                Ok(conn.execute(
                    "DELETE FROM war_machine_guild WHERE guild_id = ?1",
                    [guild_id],
                )? > 0)
            })
            .await
    }

    /// All guild ids that currently have a persisted state row.
    pub async fn list_guild_ids(&self) -> Result<Vec<i64>, DbError> {
        self.db
            .read(|conn| {
                let mut stmt =
                    conn.prepare("SELECT guild_id FROM war_machine_guild ORDER BY guild_id")?;
                let rows = stmt
                    .query_map([], |row| row.get(0))?
                    .collect::<rusqlite::Result<Vec<i64>>>()?;
                Ok(rows)
            })
            .await
    }

    /// Reads a battle room's opaque state blob, or `None` when it has no row.
    pub async fn load_room(&self, room_id: i64) -> Result<Option<Vec<u8>>, DbError> {
        self.db
            .read(move |conn| {
                conn.query_row(
                    "SELECT state FROM war_machine_room WHERE room_id = ?1",
                    [room_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(Into::into)
            })
            .await
    }

    /// Upserts the whole room state blob.
    pub async fn save_room(&self, room_id: i64, state: Vec<u8>) -> Result<(), DbError> {
        self.db
            .write(move |conn| upsert_room(conn, room_id, &state))
            .await
    }

    /// Removes the room's row; returns whether a row existed.
    pub async fn delete_room(&self, room_id: i64) -> Result<bool, DbError> {
        self.db
            .write(move |conn| {
                Ok(conn.execute("DELETE FROM war_machine_room WHERE room_id = ?1", [room_id])? > 0)
            })
            .await
    }

    /// All room ids that currently have a persisted state row.
    pub async fn list_room_ids(&self) -> Result<Vec<i64>, DbError> {
        self.db
            .read(|conn| {
                let mut stmt =
                    conn.prepare("SELECT room_id FROM war_machine_room ORDER BY room_id")?;
                let rows = stmt
                    .query_map([], |row| row.get(0))?
                    .collect::<rusqlite::Result<Vec<i64>>>()?;
                Ok(rows)
            })
            .await
    }

    /// Upserts one guild blob and any changed room blobs in a single writer job so a build
    /// completion / roster revocation cannot persist the guild and its room out of sync.
    pub async fn save_guild_with_rooms(
        &self,
        guild_id: i64,
        guild_state: Vec<u8>,
        rooms: Vec<(i64, Vec<u8>)>,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                upsert_guild(conn, guild_id, &guild_state)?;
                for (room_id, state) in &rooms {
                    upsert_room(conn, *room_id, state)?;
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

    async fn ensure_schema(db: &Arc<Db>) {
        db.write(|conn| {
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS war_machine_guild(
                     guild_id INTEGER PRIMARY KEY,
                     state BLOB NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS war_machine_room(
                     room_id INTEGER PRIMARY KEY,
                     state BLOB NOT NULL
                 );",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    }

    async fn open(root: &TestRoot) -> (PathBuf, Arc<Db>) {
        let path = root.0.join("prontera.db");
        let db = Arc::new(Db::open(DbConfig::new(&path)).unwrap());
        ensure_schema(&db).await;
        (path, db)
    }

    #[tokio::test]
    async fn saves_loads_overwrites_deletes_and_survives_reopen() {
        let root = temp_root("ro3db-war-machines");
        let (path, db) = open(&root).await;
        let store = WarMachineStore::new(db.clone());

        assert_eq!(store.load_guild(7).await.unwrap(), None);
        assert_eq!(store.load_room(9001).await.unwrap(), None);
        assert!(store.list_guild_ids().await.unwrap().is_empty());
        assert!(store.list_room_ids().await.unwrap().is_empty());

        let guild_blob = br#"{"Members":[101]}"#.to_vec();
        store.save_guild(7, guild_blob.clone()).await.unwrap();
        let room_blob = b"opaque-room-state".to_vec();
        store.save_room(9001, room_blob.clone()).await.unwrap();
        assert_eq!(store.load_guild(7).await.unwrap(), Some(guild_blob.clone()));
        assert_eq!(
            store.load_room(9001).await.unwrap(),
            Some(room_blob.clone())
        );
        assert_eq!(store.list_guild_ids().await.unwrap(), vec![7]);
        assert_eq!(store.list_room_ids().await.unwrap(), vec![9001]);

        // Both tables commit together and overwrite whole blobs.
        let guild_next = b"guild-v2".to_vec();
        let room_next = b"room-v2".to_vec();
        store
            .save_guild_with_rooms(7, guild_next.clone(), vec![(9001, room_next.clone())])
            .await
            .unwrap();
        assert_eq!(store.load_guild(7).await.unwrap(), Some(guild_next.clone()));
        assert_eq!(
            store.load_room(9001).await.unwrap(),
            Some(room_next.clone())
        );

        drop(store);
        drop(db);
        let db = Arc::new(Db::open(DbConfig::new(&path)).unwrap());
        let store = WarMachineStore::new(db);
        assert_eq!(store.load_guild(7).await.unwrap(), Some(guild_next));
        assert_eq!(store.load_room(9001).await.unwrap(), Some(room_next));

        assert!(store.delete_guild(7).await.unwrap());
        assert!(!store.delete_guild(7).await.unwrap());
        assert!(store.delete_room(9001).await.unwrap());
        assert!(!store.delete_room(9001).await.unwrap());
        assert_eq!(store.load_guild(7).await.unwrap(), None);
        assert_eq!(store.load_room(9001).await.unwrap(), None);
    }
}

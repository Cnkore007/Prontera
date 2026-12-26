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
                upsert_state(conn, guild_id, &state)?;
                Ok(())
            })
            .await
    }

    /// Fuel path: campfire state and the paying role's bag/currency commit together.
    /// A failure on either side rolls back both.
    pub async fn save_with_bag(
        &self,
        guild_id: i64,
        state: Vec<u8>,
        role_id: i64,
        items: Vec<crate::roles::ItemRow>,
        currency: Vec<(i32, i64)>,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                if guild_id <= 0 || role_id <= 0 {
                    return Err(DbError::Rejected);
                }
                require_role(conn, role_id)?;
                upsert_state(conn, guild_id, &state)?;
                crate::roles::replace_bag(conn, role_id, &items, &currency)?;
                Ok(())
            })
            .await
    }

    /// Reward path: campfire state, role progression and bag/currency commit together.
    /// A missing role or any failed statement rolls back the entire commit.
    #[allow(clippy::too_many_arguments)]
    pub async fn save_with_reward(
        &self,
        guild_id: i64,
        state: Vec<u8>,
        role_id: i64,
        level: i32,
        exp: i64,
        job_level: i32,
        job_exp: i64,
        items: Vec<crate::roles::ItemRow>,
        currency: Vec<(i32, i64)>,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                if guild_id <= 0 || role_id <= 0 {
                    return Err(DbError::Rejected);
                }
                upsert_state(conn, guild_id, &state)?;
                let changed = conn.execute(
                    "UPDATE role SET level = ?1, exp = ?2, job_level = ?3, job_exp = ?4
                     WHERE id = ?5",
                    rusqlite::params![level, exp, job_level, job_exp, role_id],
                )?;
                if changed != 1 {
                    return Err(DbError::Rejected);
                }
                crate::roles::replace_bag(conn, role_id, &items, &currency)?;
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

fn upsert_state(conn: &rusqlite::Connection, guild_id: i64, state: &[u8]) -> Result<(), DbError> {
    if guild_id <= 0 {
        return Err(DbError::Rejected);
    }
    conn.execute(
        "INSERT INTO guild_campfire(guild_id, state) VALUES(?1, ?2)
         ON CONFLICT(guild_id) DO UPDATE SET state = excluded.state",
        (guild_id, state),
    )?;
    Ok(())
}

fn require_role(conn: &rusqlite::Connection, role_id: i64) -> Result<(), DbError> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM role WHERE id = ?1)",
        [role_id],
        |row| row.get(0),
    )?;
    if exists {
        Ok(())
    } else {
        Err(DbError::RoleNotFound)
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

    async fn create_role(db: &Arc<Db>, name: &str) -> i64 {
        crate::RoleStore::new(db.clone(), 4)
            .create(crate::NewRole {
                account: "campfire",
                area: 1,
                name,
                sex: 1,
                career: 1000,
                hair: 0,
                spawn: crate::Spawn::default(),
            })
            .await
            .unwrap()
            .id
    }

    fn item(entry: i32, stack: i32) -> crate::ItemRow {
        crate::ItemRow {
            guid: i64::from(entry),
            entry,
            stack,
            pack: 1,
            sort: i64::from(entry),
            expire_tm: 0,
            is_locked: false,
            bind_type: 0,
            bind_expire: 0,
            grid: 0,
            attrs: Default::default(),
            enchantments: Default::default(),
        }
    }

    #[tokio::test]
    async fn fuel_and_reward_commits_include_state_bag_and_progress() {
        let root = temp_root("ro3db-campfire-atomic");
        let (path, db) = open(&root);
        let role_id = create_role(&db, "Camper").await;
        let store = GuildCampfireStore::new(db.clone());
        let roles = crate::RoleStore::new(db.clone(), 4);

        store
            .save_with_bag(
                7,
                b"fuel-state".to_vec(),
                role_id,
                vec![item(501, 2)],
                vec![(7, 9)],
            )
            .await
            .unwrap();
        assert_eq!(store.load(7).await.unwrap(), Some(b"fuel-state".to_vec()));
        assert_eq!(roles.load_items(role_id).await.unwrap(), vec![item(501, 2)]);
        assert_eq!(roles.load_currency(role_id).await.unwrap(), vec![(7, 9)]);

        store
            .save_with_reward(
                7,
                b"reward-state".to_vec(),
                role_id,
                3,
                40,
                2,
                20,
                vec![item(501, 1), item(502, 1)],
                vec![(7, 8)],
            )
            .await
            .unwrap();
        let role = roles.get(role_id).await.unwrap().unwrap();
        assert_eq!(
            (role.level, role.exp, role.job_level, role.job_exp),
            (3, 40, 2, 20)
        );
        assert_eq!(
            roles.load_items(role_id).await.unwrap(),
            vec![item(501, 1), item(502, 1)]
        );
        assert_eq!(roles.load_currency(role_id).await.unwrap(), vec![(7, 8)]);

        drop(store);
        drop(roles);
        drop(db);
        let db = Arc::new(Db::open(DbConfig::new(&path)).unwrap());
        assert_eq!(
            GuildCampfireStore::new(db).load(7).await.unwrap(),
            Some(b"reward-state".to_vec())
        );
    }

    #[tokio::test]
    async fn failed_campfire_commits_roll_back_bag_and_progress() {
        let root = temp_root("ro3db-campfire-rollback");
        let (_, db) = open(&root);
        let role_id = create_role(&db, "Camper").await;
        let store = GuildCampfireStore::new(db.clone());
        let roles = crate::RoleStore::new(db.clone(), 4);
        roles
            .save_bag(role_id, vec![item(501, 2)], vec![(7, 5)])
            .await
            .unwrap();
        store.save(7, b"state-old".to_vec()).await.unwrap();
        db.write(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER fail_campfire_item BEFORE INSERT ON item
                 WHEN NEW.entry = 999
                 BEGIN SELECT RAISE(ABORT, 'blocked campfire item'); END;",
            )?;
            Ok(())
        })
        .await
        .unwrap();

        assert!(store
            .save_with_bag(
                7,
                b"fuel-new".to_vec(),
                role_id,
                vec![item(999, 1)],
                vec![(7, 4)],
            )
            .await
            .is_err());
        assert_eq!(store.load(7).await.unwrap(), Some(b"state-old".to_vec()));
        assert_eq!(roles.load_items(role_id).await.unwrap(), vec![item(501, 2)]);
        assert_eq!(roles.load_currency(role_id).await.unwrap(), vec![(7, 5)]);

        assert!(store
            .save_with_reward(
                7,
                b"reward-new".to_vec(),
                role_id,
                9,
                90,
                8,
                80,
                vec![item(999, 1)],
                vec![(7, 4)],
            )
            .await
            .is_err());
        assert_eq!(store.load(7).await.unwrap(), Some(b"state-old".to_vec()));
        let role = roles.get(role_id).await.unwrap().unwrap();
        assert_eq!(
            (role.level, role.exp, role.job_level, role.job_exp),
            (1, 0, 1, 0)
        );
        assert_eq!(roles.load_items(role_id).await.unwrap(), vec![item(501, 2)]);
        assert_eq!(roles.load_currency(role_id).await.unwrap(), vec![(7, 5)]);

        assert!(matches!(
            store
                .save_with_bag(7, b"missing-role".to_vec(), 999_999, Vec::new(), Vec::new())
                .await,
            Err(DbError::RoleNotFound)
        ));
        assert_eq!(store.load(7).await.unwrap(), Some(b"state-old".to_vec()));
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

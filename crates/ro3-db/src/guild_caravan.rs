//! Durable guild caravan state (`guild_caravan_member`, `guild_caravan_version`).
//!
//! Mirrors upstream `GuildCaravanPlans.cs`: one opaque member state JSON blob and its
//! monotonic revision per role, plus one current `(day, revision)` row per guild. The
//! JSON codec and corruption policy live in `ro3-world::guild_caravan`; this store never
//! parses or rewrites stored bytes.

use std::sync::Arc;

use rusqlite::{params, Connection, OptionalExtension};

use crate::{Db, DbError, ItemRow};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuildCaravanMemberRow {
    pub state: Vec<u8>,
    pub revision: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GuildCaravanVersionRow {
    pub day: i64,
    pub revision: i64,
}

#[derive(Clone)]
pub struct GuildCaravanStore {
    db: Arc<Db>,
}

fn write_member(
    conn: &Connection,
    role_id: i64,
    expected_revision: Option<i64>,
    state: &[u8],
    revision: i64,
) -> Result<(), DbError> {
    match expected_revision {
        Some(expected) => {
            let changed = conn.execute(
                "UPDATE guild_caravan_member SET state = ?1, revision = ?2
                 WHERE role_id = ?3 AND revision = ?4",
                params![state, revision, role_id, expected],
            )?;
            if changed != 1 {
                return Err(DbError::Commit(format!(
                    "guild caravan member {role_id} revision conflict"
                )));
            }
        }
        None => {
            conn.execute(
                "INSERT INTO guild_caravan_member(role_id, state, revision) VALUES(?1, ?2, ?3)",
                params![role_id, state, revision],
            )?;
        }
    }
    Ok(())
}

fn write_version(conn: &Connection, guild_id: i64, day: i64, revision: i64) -> Result<(), DbError> {
    conn.execute(
        "INSERT INTO guild_caravan_version(guild_id, day, revision) VALUES(?1, ?2, ?3)
         ON CONFLICT(guild_id) DO UPDATE SET day = excluded.day, revision = excluded.revision",
        params![guild_id, day, revision],
    )?;
    Ok(())
}

fn replace_bag(
    conn: &Connection,
    role_id: i64,
    items: &[ItemRow],
    currency: &[(i32, i64)],
) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM item WHERE role_id = ?1", [role_id])?;
    for item in items {
        conn.execute(
            "INSERT INTO item
             (role_id, guid, entry, stack, pack, sort, expire_tm, is_locked, grid, attrs, enchantments,
              bind_type, bind_expire)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                role_id,
                item.guid,
                item.entry,
                item.stack,
                item.pack,
                item.sort,
                item.expire_tm,
                item.is_locked,
                item.grid,
                serde_json::to_string(&item.attrs).expect("item attrs serialize"),
                serde_json::to_string(&item.enchantments).expect("item enchantments serialize"),
                item.bind_type,
                item.bind_expire,
            ],
        )?;
    }
    conn.execute("DELETE FROM currency WHERE role_id = ?1", [role_id])?;
    for (entry, amount) in currency {
        conn.execute(
            "INSERT INTO currency (role_id, entry, amount) VALUES (?1, ?2, ?3)",
            params![role_id, entry, amount],
        )?;
    }
    Ok(())
}

fn require_guild_member(conn: &Connection, role_id: i64, guild_id: i64) -> Result<(), DbError> {
    let current: Option<i64> = conn
        .query_row(
            "SELECT guild_id FROM guild_member WHERE role_id = ?1",
            [role_id],
            |row| row.get(0),
        )
        .optional()?;
    if current != Some(guild_id) {
        return Err(DbError::Commit(format!(
            "guild caravan member {role_id} left guild {guild_id}"
        )));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn update_role_progress(
    conn: &Connection,
    role_id: i64,
    level: i32,
    exp: i64,
    job_level: i32,
    job_exp: i64,
    items: &[ItemRow],
    currency: &[(i32, i64)],
) -> Result<(), DbError> {
    let changed = conn.execute(
        "UPDATE role SET level = ?1, exp = ?2, job_level = ?3, job_exp = ?4
         WHERE id = ?5",
        params![level, exp, job_level, job_exp, role_id],
    )?;
    if changed != 1 {
        return Err(DbError::Rejected);
    }
    replace_bag(conn, role_id, items, currency)?;
    Ok(())
}

impl GuildCaravanStore {
    pub fn new(db: Arc<Db>) -> Self {
        Self { db }
    }

    /// Reads one member's opaque state blob and its persisted revision.
    pub async fn load_member(
        &self,
        role_id: i64,
    ) -> Result<Option<GuildCaravanMemberRow>, DbError> {
        self.db
            .read(move |conn| {
                conn.query_row(
                    "SELECT state, revision FROM guild_caravan_member WHERE role_id = ?1",
                    [role_id],
                    |row| {
                        Ok(GuildCaravanMemberRow {
                            state: row.get(0)?,
                            revision: row.get(1)?,
                        })
                    },
                )
                .optional()
                .map_err(Into::into)
            })
            .await
    }

    /// Inserts (`expected_revision = None`) or compare-and-swap updates one member row.
    pub async fn save_member(
        &self,
        role_id: i64,
        expected_revision: Option<i64>,
        state: Vec<u8>,
        revision: i64,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                write_member(conn, role_id, expected_revision, &state, revision)?;
                Ok(())
            })
            .await
    }

    /// Removes one member row; returns whether a row existed.
    pub async fn delete_member(&self, role_id: i64) -> Result<bool, DbError> {
        self.db
            .write(move |conn| {
                Ok(conn.execute(
                    "DELETE FROM guild_caravan_member WHERE role_id = ?1",
                    [role_id],
                )? > 0)
            })
            .await
    }

    /// Reads one guild's current `(day, revision)` version row.
    pub async fn load_version(
        &self,
        guild_id: i64,
    ) -> Result<Option<GuildCaravanVersionRow>, DbError> {
        self.db
            .read(move |conn| {
                conn.query_row(
                    "SELECT day, revision FROM guild_caravan_version WHERE guild_id = ?1",
                    [guild_id],
                    |row| {
                        Ok(GuildCaravanVersionRow {
                            day: row.get(0)?,
                            revision: row.get(1)?,
                        })
                    },
                )
                .optional()
                .map_err(Into::into)
            })
            .await
    }

    /// Upserts one guild's `(day, revision)` version row.
    pub async fn save_version(
        &self,
        guild_id: i64,
        day: i64,
        revision: i64,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                write_version(conn, guild_id, day, revision)?;
                Ok(())
            })
            .await
    }

    /// Removes one guild version row; returns whether a row existed.
    pub async fn delete_version(&self, guild_id: i64) -> Result<bool, DbError> {
        self.db
            .write(move |conn| {
                Ok(conn.execute(
                    "DELETE FROM guild_caravan_version WHERE guild_id = ?1",
                    [guild_id],
                )? > 0)
            })
            .await
    }

    /// Persists a member state and its guild version in one transaction (Refresh bump).
    #[allow(clippy::too_many_arguments)]
    pub async fn save_member_and_version(
        &self,
        role_id: i64,
        expected_revision: Option<i64>,
        state: Vec<u8>,
        revision: i64,
        guild_id: i64,
        day: i64,
        version_revision: i64,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                write_member(conn, role_id, expected_revision, &state, revision)?;
                write_version(conn, guild_id, day, version_revision)?;
                Ok(())
            })
            .await
    }

    /// Commits a Submit: member state, role progression/EXP and bag/currency together.
    #[allow(clippy::too_many_arguments)]
    pub async fn save_member_with_role(
        &self,
        role_id: i64,
        expected_revision: Option<i64>,
        state: Vec<u8>,
        revision: i64,
        level: i32,
        exp: i64,
        job_level: i32,
        job_exp: i64,
        items: Vec<ItemRow>,
        currency: Vec<(i32, i64)>,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                write_member(conn, role_id, expected_revision, &state, revision)?;
                let changed = conn.execute(
                    "UPDATE role SET level = ?1, exp = ?2, job_level = ?3, job_exp = ?4
                     WHERE id = ?5",
                    params![level, exp, job_level, job_exp, role_id],
                )?;
                if changed != 1 {
                    return Err(DbError::Rejected);
                }
                replace_bag(conn, role_id, &items, &currency)?;
                Ok(())
            })
            .await
    }

    /// Reads every persisted member row in role order (05:00 sweep source).
    pub async fn all_members(&self) -> Result<Vec<(i64, GuildCaravanMemberRow)>, DbError> {
        self.db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT role_id, state, revision FROM guild_caravan_member ORDER BY role_id",
                )?;
                let rows = statement.query_map([], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        GuildCaravanMemberRow {
                            state: row.get(1)?,
                            revision: row.get(2)?,
                        },
                    ))
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(Into::into)
            })
            .await
    }

    /// Commits a Depart: member state CAS, guild version bump, role progression and bag together.
    #[allow(clippy::too_many_arguments)]
    pub async fn save_member_and_version_with_role(
        &self,
        role_id: i64,
        expected_revision: Option<i64>,
        state: Vec<u8>,
        revision: i64,
        guild_id: i64,
        version_day: i64,
        version_revision: i64,
        level: i32,
        exp: i64,
        job_level: i32,
        job_exp: i64,
        items: Vec<ItemRow>,
        currency: Vec<(i32, i64)>,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                require_guild_member(conn, role_id, guild_id)?;
                write_member(conn, role_id, expected_revision, &state, revision)?;
                write_version(conn, guild_id, version_day, version_revision)?;
                update_role_progress(
                    conn, role_id, level, exp, job_level, job_exp, &items, &currency,
                )?;
                Ok(())
            })
            .await
    }

    /// Commits a HelpOther: helper CAS, target CAS, helper progression/bag and current
    /// guild membership for both roles in one transaction.
    #[allow(clippy::too_many_arguments)]
    pub async fn save_help_other(
        &self,
        guild_id: i64,
        helper_id: i64,
        helper_expected_revision: Option<i64>,
        helper_state: Vec<u8>,
        helper_revision: i64,
        target_id: i64,
        target_expected_revision: Option<i64>,
        target_state: Vec<u8>,
        target_revision: i64,
        level: i32,
        exp: i64,
        job_level: i32,
        job_exp: i64,
        items: Vec<ItemRow>,
        currency: Vec<(i32, i64)>,
    ) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                require_guild_member(conn, helper_id, guild_id)?;
                require_guild_member(conn, target_id, guild_id)?;
                write_member(
                    conn,
                    helper_id,
                    helper_expected_revision,
                    &helper_state,
                    helper_revision,
                )?;
                write_member(
                    conn,
                    target_id,
                    target_expected_revision,
                    &target_state,
                    target_revision,
                )?;
                update_role_progress(
                    conn, helper_id, level, exp, job_level, job_exp, &items, &currency,
                )?;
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
    use crate::{DbConfig, NewRole, RoleStore, Spawn};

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
    async fn member_and_version_round_trip_cas_delete_and_survive_reopen() {
        let root = temp_root("ro3db-caravan");
        let (path, db) = open(&root);
        let store = GuildCaravanStore::new(db.clone());

        assert_eq!(store.load_member(7).await.unwrap(), None);
        assert_eq!(store.load_version(10).await.unwrap(), None);

        let first = br#"{"Revision":1,"GuildId":10,"Day":739897}"#.to_vec();
        store.save_member(7, None, first.clone(), 1).await.unwrap();
        assert_eq!(
            store.load_member(7).await.unwrap(),
            Some(GuildCaravanMemberRow {
                state: first,
                revision: 1,
            })
        );
        // Duplicate insert without an expected revision fails closed.
        assert!(store.save_member(7, None, b"{}".to_vec(), 1).await.is_err());

        let second = b"opaque-next-state".to_vec();
        store
            .save_member(7, Some(1), second.clone(), 2)
            .await
            .unwrap();
        // A stale compare-and-swap leaves the newer state untouched.
        assert!(store
            .save_member(7, Some(1), b"stale".to_vec(), 3)
            .await
            .is_err());
        assert_eq!(
            store.load_member(7).await.unwrap(),
            Some(GuildCaravanMemberRow {
                state: second.clone(),
                revision: 2,
            })
        );

        store.save_version(10, 739_897, 4).await.unwrap();
        assert_eq!(
            store.load_version(10).await.unwrap(),
            Some(GuildCaravanVersionRow {
                day: 739_897,
                revision: 4,
            })
        );
        store.save_version(10, 739_898, 1).await.unwrap();
        assert_eq!(
            store.load_version(10).await.unwrap(),
            Some(GuildCaravanVersionRow {
                day: 739_898,
                revision: 1,
            })
        );

        drop(store);
        drop(db);
        let db = Arc::new(Db::open(DbConfig::new(&path)).unwrap());
        let store = GuildCaravanStore::new(db);
        assert_eq!(
            store.load_member(7).await.unwrap(),
            Some(GuildCaravanMemberRow {
                state: second,
                revision: 2,
            })
        );
        assert_eq!(
            store.load_version(10).await.unwrap(),
            Some(GuildCaravanVersionRow {
                day: 739_898,
                revision: 1,
            })
        );
        assert!(store.delete_member(7).await.unwrap());
        assert!(!store.delete_member(7).await.unwrap());
        assert!(store.delete_version(10).await.unwrap());
        assert!(!store.delete_version(10).await.unwrap());
        assert_eq!(store.load_member(7).await.unwrap(), None);
        assert_eq!(store.load_version(10).await.unwrap(), None);
    }

    #[tokio::test]
    async fn combined_saves_roll_back_all_tables_on_version_or_role_failure() {
        let root = temp_root("ro3db-caravan-atomic");
        let (_, db) = open(&root);
        let store = GuildCaravanStore::new(db.clone());
        let roles = RoleStore::new(db.clone(), 6);
        let role = roles
            .create(NewRole {
                account: "caravan",
                area: 1,
                name: "Carrier",
                sex: 1,
                career: 1000,
                hair: 0,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();

        let first = b"member-v1".to_vec();
        store
            .save_member(role.id, None, first.clone(), 1)
            .await
            .unwrap();
        store.save_version(10, 739_897, 1).await.unwrap();

        // Fail the version upsert; the member CAS must roll back with it.
        db.write(move |conn| {
            conn.execute_batch(
                "CREATE TRIGGER fail_caravan_version BEFORE UPDATE ON guild_caravan_version
                 BEGIN SELECT RAISE(FAIL, 'blocked version'); END;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
        assert!(store
            .save_member_and_version(role.id, Some(1), b"member-v2".to_vec(), 2, 10, 739_897, 2,)
            .await
            .is_err());
        assert_eq!(
            store.load_member(role.id).await.unwrap(),
            Some(GuildCaravanMemberRow {
                state: first.clone(),
                revision: 1,
            })
        );
        assert_eq!(
            store.load_version(10).await.unwrap(),
            Some(GuildCaravanVersionRow {
                day: 739_897,
                revision: 1,
            })
        );
        db.write(move |conn| {
            conn.execute_batch("DROP TRIGGER fail_caravan_version;")?;
            Ok(())
        })
        .await
        .unwrap();

        // Submit commit updates member + role progression + bag atomically.
        let item = ItemRow {
            guid: 1,
            entry: 501,
            stack: 3,
            pack: 1,
            sort: 1,
            expire_tm: 0,
            is_locked: false,
            bind_type: 0,
            bind_expire: 0,
            grid: 0,
            attrs: Default::default(),
            enchantments: Default::default(),
        };
        store
            .save_member_with_role(
                role.id,
                Some(1),
                b"member-v2".to_vec(),
                2,
                31,
                55,
                12,
                77,
                vec![item.clone()],
                vec![(7, 9)],
            )
            .await
            .unwrap();
        let updated = roles.get(role.id).await.unwrap().unwrap();
        assert_eq!(
            (
                updated.level,
                updated.exp,
                updated.job_level,
                updated.job_exp
            ),
            (31, 55, 12, 77)
        );
        assert_eq!(roles.load_items(role.id).await.unwrap(), vec![item]);
        assert_eq!(roles.load_currency(role.id).await.unwrap(), vec![(7, 9)]);
        assert_eq!(
            store.load_member(role.id).await.unwrap(),
            Some(GuildCaravanMemberRow {
                state: b"member-v2".to_vec(),
                revision: 2,
            })
        );

        // A member CAS conflict rolls back the role/bag update too.
        assert!(store
            .save_member_with_role(
                role.id,
                Some(1),
                b"member-v3".to_vec(),
                3,
                40,
                0,
                1,
                0,
                Vec::new(),
                Vec::new(),
            )
            .await
            .is_err());
        let unchanged = roles.get(role.id).await.unwrap().unwrap();
        assert_eq!(unchanged.level, 31);
        assert_eq!(roles.load_items(role.id).await.unwrap()[0].stack, 3);
        assert_eq!(roles.load_currency(role.id).await.unwrap(), vec![(7, 9)]);
        assert_eq!(
            store.load_member(role.id).await.unwrap(),
            Some(GuildCaravanMemberRow {
                state: b"member-v2".to_vec(),
                revision: 2,
            })
        );
    }
}

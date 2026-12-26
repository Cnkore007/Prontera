//! Versioned wardrobe and mount state with atomic material payments.

use std::sync::Arc;

use prost::Message;
use rusqlite::OptionalExtension;

use crate::guild_challenge_auction::load_bag_in;
use crate::roles::replace_bag;
use crate::{Db, DbError, EconomyCommit};

pub const APPEARANCE_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS role_appearance(
    role_id INTEGER PRIMARY KEY,
    revision INTEGER NOT NULL CHECK(revision >= 0),
    wardrobe BLOB NOT NULL,
    mounts BLOB NOT NULL,
    career_special BLOB NOT NULL
);
"#;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AppearanceState {
    pub revision: i64,
    pub wardrobe: ro3_proto::romsg::DbWardRobeInfo,
    pub mounts: ro3_proto::romsg::DbMountsInfo,
    pub career_special: ro3_proto::romsg::DbCareerSpecial,
}

#[derive(Debug, Clone)]
pub struct AppearanceCommit {
    pub expected_revision: i64,
    pub state: AppearanceState,
    pub costs: Vec<(i32, i64)>,
    pub receipt: EconomyCommit,
}

#[derive(Clone)]
pub struct AppearanceStore {
    db: Arc<Db>,
}

impl AppearanceStore {
    pub fn new(db: Arc<Db>) -> Self {
        Self { db }
    }

    pub async fn load(&self, role_id: i64) -> Result<Option<AppearanceState>, DbError> {
        self.db
            .read(move |conn| {
                let row = conn
                    .query_row(
                        "SELECT revision, wardrobe, mounts, career_special FROM role_appearance WHERE role_id = ?1",
                        [role_id],
                        |row| {
                            Ok((
                                row.get::<_, i64>(0)?,
                                row.get::<_, Vec<u8>>(1)?,
                                row.get::<_, Vec<u8>>(2)?,
                                row.get::<_, Vec<u8>>(3)?,
                            ))
                        },
                    )
                    .optional()?;
                row.map(|(revision, wardrobe, mounts, career_special)| {
                    Ok(AppearanceState {
                        revision,
                        wardrobe: ro3_proto::romsg::DbWardRobeInfo::decode(wardrobe.as_slice())
                            .map_err(|error| DbError::Commit(error.to_string()))?,
                        mounts: ro3_proto::romsg::DbMountsInfo::decode(mounts.as_slice())
                            .map_err(|error| DbError::Commit(error.to_string()))?,
                        career_special: ro3_proto::romsg::DbCareerSpecial::decode(career_special.as_slice())
                            .map_err(|error| DbError::Commit(error.to_string()))?,
                    })
                })
                .transpose()
            })
            .await
    }

    pub async fn commit(
        &self,
        role_id: i64,
        commit: AppearanceCommit,
    ) -> Result<AppearanceState, DbError> {
        self.db
            .write(move |conn| {
                let (mut items, currency) = load_bag_in(conn, role_id)?;
                let mut needed = std::collections::BTreeMap::<i32, i64>::new();
                for (entry, count) in &commit.costs {
                    if *entry <= 0 || *count <= 0 {
                        return Err(DbError::Commit("invalid appearance cost".into()));
                    }
                    *needed.entry(*entry).or_default() += count;
                }
                for (entry, count) in needed {
                    let available = items
                        .iter()
                        .filter(|item| item.grid == 0 && item.entry == entry && !item.is_locked)
                        .map(|item| i64::from(item.stack))
                        .sum::<i64>();
                    if available < count {
                        return Err(DbError::Commit("appearance materials short".into()));
                    }
                    let mut left = count;
                    for item in &mut items {
                        if left == 0 {
                            break;
                        }
                        if item.grid != 0 || item.entry != entry || item.is_locked {
                            continue;
                        }
                        let take = left.min(i64::from(item.stack));
                        item.stack -= take as i32;
                        left -= take;
                    }
                    items.retain(|item| item.stack > 0);
                }
                let revision: i64 = conn
                    .query_row(
                        "SELECT revision FROM role_appearance WHERE role_id = ?1",
                        [role_id],
                        |row| row.get(0),
                    )
                    .optional()?
                    .unwrap_or(0);
                if revision != commit.expected_revision {
                    return Err(DbError::EconomyConflict("appearance revision conflict".into()));
                }
                if commit.state.revision != revision + 1 {
                    return Err(DbError::EconomyConflict("invalid next appearance revision".into()));
                }
                replace_bag(conn, role_id, &items, &currency)?;
                let wardrobe = commit.state.wardrobe.encode_to_vec();
                let mounts = commit.state.mounts.encode_to_vec();
                conn.execute(
                    "INSERT INTO role_appearance(role_id, revision, wardrobe, mounts, career_special) VALUES(?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(role_id) DO UPDATE SET revision = excluded.revision,
                     wardrobe = excluded.wardrobe, mounts = excluded.mounts, career_special = excluded.career_special",
                    rusqlite::params![role_id, commit.state.revision, wardrobe, mounts, commit.state.career_special.encode_to_vec()],
                )?;
                crate::append_economy_receipt_in(conn, &commit.receipt)?;
                Ok(commit.state)
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::roles::{NewRole, RoleStore, Spawn};
    use crate::DbConfig;

    #[tokio::test]
    async fn material_payment_revision_and_receipt_commit_together() {
        let root = std::env::temp_dir().join(format!("ro3-appearance-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let db = Arc::new(Db::open(DbConfig::new(root.join("db.sqlite"))).unwrap());
        let roles = RoleStore::new(db.clone(), 1);
        let role = roles
            .create(NewRole {
                account: "fashion",
                area: 1,
                name: "Fashion",
                sex: 2,
                career: 1000,
                hair: 1,
                spawn: Spawn::default(),
            })
            .await
            .unwrap();
        let item = crate::roles::ItemRow {
            guid: 1,
            entry: 501,
            stack: 2,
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
        roles
            .save_bag(role.id, vec![item], Vec::new())
            .await
            .unwrap();
        let store = AppearanceStore::new(db.clone());
        assert!(store.load(role.id).await.unwrap().is_none());
        let state = AppearanceState {
            revision: 1,
            wardrobe: ro3_proto::romsg::DbWardRobeInfo {
                is_init: true,
                all_light_up_appearances: Default::default(),
                ..Default::default()
            },
            mounts: Default::default(),
            career_special: Default::default(),
        };
        let receipt = |source: &str| EconomyCommit {
            operation_id: source.into(),
            actor_account: role.account.clone(),
            actor_role: role.id,
            command_kind: "wardrobe/redeem".into(),
            request_fingerprint: source.into(),
            source_key: source.into(),
            intent_hash: source.into(),
            intent_payload: Vec::new(),
            outcome: Vec::new(),
            child_receipts: Vec::new(),
            before_revisions: "0".into(),
            after_revisions: "1".into(),
            leg_count: 2,
            effective_utc_ms: 1,
        };
        let failed = store
            .commit(
                role.id,
                AppearanceCommit {
                    expected_revision: 1,
                    state: state.clone(),
                    costs: vec![(501, 1)],
                    receipt: receipt("appearance:failed"),
                },
            )
            .await;
        assert!(failed.is_err());
        assert_eq!(roles.load_items(role.id).await.unwrap()[0].stack, 2);
        let committed = store
            .commit(
                role.id,
                AppearanceCommit {
                    expected_revision: 0,
                    state: state.clone(),
                    costs: vec![(501, 2)],
                    receipt: receipt("appearance:paid"),
                },
            )
            .await
            .unwrap();
        assert_eq!(committed.revision, 1);
        assert!(roles.load_items(role.id).await.unwrap().is_empty());
        assert_eq!(
            db.read(move |conn| {
                Ok(
                    conn.query_row("SELECT COUNT(*) FROM operation_receipt", [], |row| {
                        row.get::<_, i64>(0)
                    })?,
                )
            })
            .await
            .unwrap(),
            1
        );
        assert!(store
            .commit(
                role.id,
                AppearanceCommit {
                    expected_revision: 0,
                    state,
                    costs: Vec::new(),
                    receipt: receipt("appearance:replay"),
                },
            )
            .await
            .is_err());
        let reopened = Db::open(DbConfig::new(root.join("db.sqlite"))).unwrap();
        assert_eq!(
            reopened
                .read(|conn| Ok(
                    conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i32>(0))?
                ))
                .await
                .unwrap(),
            crate::SCHEMA_VERSION
        );
        let _ = std::fs::remove_dir_all(root);
    }
}

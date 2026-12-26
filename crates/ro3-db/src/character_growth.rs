//! Durable pet, totem, emblem and Paragon state shared by character growth.

use std::sync::Arc;

use prost::Message;
use rusqlite::OptionalExtension;
use std::collections::BTreeMap;

use crate::guild_challenge_auction::load_bag_in;
use crate::roles::{replace_bag, StackableGrant};
use crate::{Db, DbError, EconomyCommit};

pub const CHARACTER_GROWTH_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS role_character_growth(
    role_id INTEGER PRIMARY KEY,
    revision INTEGER NOT NULL CHECK(revision >= 0),
    pets BLOB NOT NULL,
    totems BLOB NOT NULL,
    emblems BLOB NOT NULL,
    paragon BLOB NOT NULL,
    pet_books TEXT NOT NULL DEFAULT '{}',
    paragon_level INTEGER NOT NULL DEFAULT 1,
    paragon_exp INTEGER NOT NULL DEFAULT 0
);
"#;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CharacterGrowthState {
    pub revision: i64,
    pub pets: ro3_proto::romsg::DbPetInfo,
    pub totems: ro3_proto::romsg::DbTotemInfo,
    pub emblems: ro3_proto::romsg::DbEmblemInfo,
    pub paragon: ro3_proto::romsg::DbParagonLevel,
    pub pet_books: BTreeMap<i32, BTreeMap<i32, i64>>,
    pub paragon_level: i32,
    pub paragon_exp: i64,
}

#[derive(Debug, Clone, Default)]
pub struct CharacterGrowthCommit {
    pub expected_revision: i64,
    pub state: CharacterGrowthState,
    pub costs: Vec<(i32, i64)>,
    pub grants: Vec<(i32, i64)>,
    pub stackable_grants: Vec<StackableGrant>,
    pub reward_items: crate::roles::RewardItems,
    pub stack_limit: i32,
    pub item_updates: Vec<crate::roles::ItemRow>,
    pub grant_items: Vec<crate::roles::ItemRow>,
    pub receipt: Option<EconomyCommit>,
}

pub(crate) fn write_growth_in(
    conn: &rusqlite::Connection,
    role_id: i64,
    commit: &CharacterGrowthCommit,
) -> Result<(), DbError> {
    let revision: i64 = conn
        .query_row(
            "SELECT revision FROM role_character_growth WHERE role_id = ?1",
            [role_id],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(0);
    if revision != commit.expected_revision || commit.state.revision != revision + 1 {
        return Err(DbError::EconomyConflict(
            "character growth revision conflict".into(),
        ));
    }
    conn.execute(
        "INSERT INTO role_character_growth(role_id, revision, pets, totems, emblems, paragon, pet_books, paragon_level, paragon_exp) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(role_id) DO UPDATE SET revision = excluded.revision, pets = excluded.pets,
         totems = excluded.totems, emblems = excluded.emblems, paragon = excluded.paragon,
         pet_books = excluded.pet_books, paragon_level = excluded.paragon_level, paragon_exp = excluded.paragon_exp",
        rusqlite::params![role_id, commit.state.revision, commit.state.pets.encode_to_vec(), commit.state.totems.encode_to_vec(), commit.state.emblems.encode_to_vec(), commit.state.paragon.encode_to_vec(), serde_json::to_string(&commit.state.pet_books).map_err(|error| DbError::Commit(error.to_string()))?, commit.state.paragon_level, commit.state.paragon_exp],
    )?;
    Ok(())
}

#[derive(Clone)]
pub struct CharacterGrowthStore {
    db: Arc<Db>,
}

impl CharacterGrowthStore {
    pub fn new(db: Arc<Db>) -> Self {
        Self { db }
    }

    pub async fn load(&self, role_id: i64) -> Result<Option<CharacterGrowthState>, DbError> {
        self.db.read(move |conn| {
            let row = conn.query_row(
                "SELECT revision, pets, totems, emblems, paragon, pet_books, paragon_level, paragon_exp FROM role_character_growth WHERE role_id = ?1",
                [role_id],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?, row.get::<_, Vec<u8>>(2)?, row.get::<_, Vec<u8>>(3)?, row.get::<_, Vec<u8>>(4)?, row.get::<_, String>(5)?, row.get::<_, i32>(6)?, row.get::<_, i64>(7)?)),
            ).optional()?;
            row.map(|(revision, pets, totems, emblems, paragon, pet_books, paragon_level, paragon_exp)| {
                Ok(CharacterGrowthState {
                    revision,
                    pets: ro3_proto::romsg::DbPetInfo::decode(pets.as_slice()).map_err(|error| DbError::Commit(error.to_string()))?,
                    totems: ro3_proto::romsg::DbTotemInfo::decode(totems.as_slice()).map_err(|error| DbError::Commit(error.to_string()))?,
                    emblems: ro3_proto::romsg::DbEmblemInfo::decode(emblems.as_slice()).map_err(|error| DbError::Commit(error.to_string()))?,
                    paragon: ro3_proto::romsg::DbParagonLevel::decode(paragon.as_slice()).map_err(|error| DbError::Commit(error.to_string()))?,
                    pet_books: serde_json::from_str(&pet_books).map_err(|error| DbError::Commit(error.to_string()))?,
                    paragon_level,
                    paragon_exp,
                })
            }).transpose()
        }).await
    }

    pub async fn commit(
        &self,
        role_id: i64,
        commit: CharacterGrowthCommit,
    ) -> Result<CharacterGrowthState, DbError> {
        self.db.write(move |conn| {
            let revision: i64 = conn.query_row("SELECT revision FROM role_character_growth WHERE role_id = ?1", [role_id], |row| row.get(0)).optional()?.unwrap_or(0);
            if revision != commit.expected_revision || commit.state.revision != revision + 1 {
                return Err(DbError::EconomyConflict("character growth revision conflict".into()));
            }
            let (mut items, mut currency) = load_bag_in(conn, role_id)?;
            let mut next_guid = items.iter().map(|item| item.guid).max().unwrap_or(0).saturating_add(1);
            for update in &commit.item_updates {
                let Some(item) = items.iter_mut().find(|item| item.guid == update.guid && item.entry == update.entry) else {
                    return Err(DbError::Commit("character growth item missing".into()));
                };
                if update.stack < 0 || update.stack > item.stack || update.grid != 0 || update.pack != item.pack {
                    return Err(DbError::Commit("invalid character growth item update".into()));
                }
                *item = update.clone();
                next_guid = next_guid.max(update.guid.saturating_add(1));
            }
            items.retain(|item| item.stack > 0);
            let mut needed = std::collections::BTreeMap::<i32, i64>::new();
            for (entry, count) in commit.costs {
                if entry <= 0 || count <= 0 {
                    return Err(DbError::Commit("invalid character growth cost".into()));
                }
                *needed.entry(entry).or_default() += count;
            }
            for (entry, count) in needed {
                if entry == 3 {
                    let changed = conn.execute(
                        "UPDATE currency SET amount = amount - ?2 WHERE role_id = ?1 AND entry = 3 AND amount >= ?2",
                        rusqlite::params![role_id, count],
                    )?;
                    if changed != 1 {
                        return Err(DbError::Commit("character growth materials short".into()));
                    }
                    continue;
                }
                let available = items.iter().filter(|item| item.grid == 0 && item.entry == entry && !item.is_locked).map(|item| i64::from(item.stack)).sum::<i64>();
                if available < count {
                    return Err(DbError::Commit("character growth materials short".into()));
                }
                let mut left = count;
                for item in &mut items {
                    if left == 0 { break; }
                    if item.grid != 0 || item.entry != entry || item.is_locked { continue; }
                    let take = left.min(i64::from(item.stack));
                    item.stack -= take as i32;
                    left -= take;
                }
                items.retain(|item| item.stack > 0);
            }
            let mut rewards = commit.reward_items;
            rewards.stackable.extend(commit.stackable_grants);
            rewards.stackable.extend(commit.grants.into_iter().map(|(entry, count)| StackableGrant {
                entry,
                count,
                pack: 1,
                stack_limit: commit.stack_limit.max(1),
                capacity: 500,
            }));
            for granted in commit.grant_items {
                rewards.instances.push(crate::roles::InstanceGrant { item: granted, capacity: 500 });
            }
            crate::roles::apply_reward_items(
                conn,
                role_id,
                &mut items,
                &mut currency,
                &mut next_guid,
                &format!("character-growth:{role_id}:{revision}"),
                &rewards,
            )?;
            replace_bag(conn, role_id, &items, &currency)?;
            conn.execute(
                "INSERT INTO role_character_growth(role_id, revision, pets, totems, emblems, paragon, pet_books, paragon_level, paragon_exp) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(role_id) DO UPDATE SET revision = excluded.revision, pets = excluded.pets,
                 totems = excluded.totems, emblems = excluded.emblems, paragon = excluded.paragon,
                 pet_books = excluded.pet_books, paragon_level = excluded.paragon_level, paragon_exp = excluded.paragon_exp",
                rusqlite::params![role_id, commit.state.revision, commit.state.pets.encode_to_vec(), commit.state.totems.encode_to_vec(), commit.state.emblems.encode_to_vec(), commit.state.paragon.encode_to_vec(), serde_json::to_string(&commit.state.pet_books).map_err(|error| DbError::Commit(error.to_string()))?, commit.state.paragon_level, commit.state.paragon_exp],
            )?;
            if let Some(receipt) = &commit.receipt {
                crate::append_economy_receipt_in(conn, receipt)?;
            }
            Ok(commit.state)
        }).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::roles::{NewRole, RoleStore, Spawn};
    use crate::DbConfig;

    #[tokio::test]
    async fn growth_commit_is_atomic_and_reopen_preserves_every_dataset() {
        let root = std::env::temp_dir().join(format!("ro3-growth-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let db = Arc::new(Db::open(DbConfig::new(root.join("db.sqlite"))).unwrap());
        let roles = RoleStore::new(db.clone(), 1);
        let role = roles
            .create(NewRole {
                account: "growth",
                area: 1,
                name: "Growth",
                sex: 1,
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
        let store = CharacterGrowthStore::new(db.clone());
        let mut state = CharacterGrowthState {
            revision: 1,
            pets: ro3_proto::romsg::DbPetInfo {
                inited: true,
                current_plan: 0,
                incubation_lv: 1,
                on_open_ui_room_lv: 1,
                ..Default::default()
            },
            ..Default::default()
        };
        state.pets.list_pet.insert(
            42,
            ro3_proto::romsg::PetData {
                pet_id: 42,
                level: 2,
                star: 1,
                star_progress: 2,
                level_exp: 50,
                ..Default::default()
            },
        );
        assert!(store
            .commit(
                role.id,
                CharacterGrowthCommit {
                    expected_revision: 1,
                    state: state.clone(),
                    costs: vec![(501, 1)],
                    grants: Vec::new(),
                    stackable_grants: Vec::new(),
                    reward_items: Default::default(),
                    stack_limit: 99,
                    item_updates: Vec::new(),
                    grant_items: Vec::new(),
                    receipt: None
                }
            )
            .await
            .is_err());
        assert_eq!(roles.load_items(role.id).await.unwrap()[0].stack, 2);
        let committed = store
            .commit(
                role.id,
                CharacterGrowthCommit {
                    expected_revision: 0,
                    state: state.clone(),
                    costs: vec![(501, 2)],
                    grants: Vec::new(),
                    stackable_grants: Vec::new(),
                    reward_items: Default::default(),
                    stack_limit: 99,
                    item_updates: Vec::new(),
                    grant_items: Vec::new(),
                    receipt: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(committed.pets.list_pet[&42].level, 2);
        assert!(roles.load_items(role.id).await.unwrap().is_empty());
        let reopened = Db::open(DbConfig::new(root.join("db.sqlite"))).unwrap();
        assert_eq!(
            CharacterGrowthStore::new(Arc::new(reopened))
                .load(role.id)
                .await
                .unwrap()
                .unwrap(),
            state
        );
        assert!(store
            .commit(
                role.id,
                CharacterGrowthCommit {
                    expected_revision: 0,
                    state,
                    costs: Vec::new(),
                    grants: Vec::new(),
                    stackable_grants: Vec::new(),
                    reward_items: Default::default(),
                    stack_limit: 99,
                    item_updates: Vec::new(),
                    grant_items: Vec::new(),
                    receipt: None
                }
            )
            .await
            .is_err());
        let _ = std::fs::remove_dir_all(root);
    }
}

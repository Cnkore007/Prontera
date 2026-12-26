//! Durable Tavern counters, Adventure Group membership and room summaries.

use std::sync::Arc;

use prost::Message;
use rusqlite::OptionalExtension;

use crate::guild_challenge_auction::load_bag_in;
use crate::roles::{replace_bag, StackableGrant};
use crate::{Db, DbError, EconomyCommit};

pub const SOCIAL_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS role_social_state(
    role_id INTEGER PRIMARY KEY,
    revision INTEGER NOT NULL CHECK(revision >= 0),
    tavern BLOB NOT NULL,
    adventure_group BLOB NOT NULL
);
CREATE INDEX IF NOT EXISTS role_social_state_group ON role_social_state(adventure_group);
CREATE TABLE IF NOT EXISTS adventure_group(
    group_id INTEGER PRIMARY KEY,
    revision INTEGER NOT NULL CHECK(revision >= 0),
    payload BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS adventure_group_member(
    role_id INTEGER PRIMARY KEY,
    group_id INTEGER NOT NULL REFERENCES adventure_group(group_id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS social_directory(
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    payload BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS social_directory_room(
    room_id INTEGER PRIMARY KEY,
    sequence INTEGER NOT NULL,
    payload BLOB NOT NULL
);
"#;

pub struct SocialDirectorySnapshot {
    pub rooms: Vec<ro3_proto::romsg::BarRoomSummary>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SocialRoleState {
    pub revision: i64,
    pub tavern: Vec<u8>,
    pub adventure_group: Vec<u8>,
}

pub struct TavernCommit {
    pub role_id: i64,
    pub expected_revision: i64,
    pub state: Vec<u8>,
    pub costs: Vec<(i32, i64)>,
    pub grants: Vec<(i32, i64)>,
    pub stackable_grants: Vec<StackableGrant>,
    pub grant_items: Vec<crate::roles::ItemRow>,
    pub reward_items: crate::roles::RewardItems,
    pub stack_limit: i32,
    pub receipt: Option<EconomyCommit>,
}

pub struct GroupCommit {
    pub group_id: i64,
    pub expected_revision: Option<i64>,
    pub payload: Vec<u8>,
    pub role_updates: Vec<(i64, i64, Vec<u8>)>,
    pub costs: Vec<(i32, i64)>,
    pub grants: Vec<(i32, i64)>,
    pub stackable_grants: Vec<StackableGrant>,
    pub grant_items: Vec<crate::roles::ItemRow>,
    pub receipt: Option<EconomyCommit>,
    pub tavern_states: Vec<(i64, Vec<u8>)>,
}

pub struct TavernGiftCommit {
    pub sender: i64,
    pub sender_revision: i64,
    pub sender_state: Vec<u8>,
    pub receiver: i64,
    pub receiver_revision: i64,
    pub receiver_state: Vec<u8>,
    pub cost: (i32, i64),
    pub receipt: EconomyCommit,
}

#[derive(Clone)]
pub struct SocialStore {
    db: Arc<Db>,
}

impl SocialStore {
    pub fn new(db: Arc<Db>) -> Self {
        Self { db }
    }

    pub async fn load_role(&self, role_id: i64) -> Result<Option<SocialRoleState>, DbError> {
        self.db.read(move |conn| {
            Ok(conn.query_row(
                "SELECT revision, tavern, adventure_group FROM role_social_state WHERE role_id = ?1",
                [role_id],
                |row| Ok(SocialRoleState { revision: row.get(0)?, tavern: row.get(1)?, adventure_group: row.get(2)? }),
            ).optional()?)
        }).await
    }

    pub async fn commit_tavern(&self, commit: TavernCommit) -> Result<(), DbError> {
        let TavernCommit {
            role_id,
            expected_revision,
            state,
            costs,
            grants,
            stackable_grants,
            grant_items,
            reward_items,
            stack_limit,
            receipt,
        } = commit;
        self.db.write(move |conn| {
            let revision: i64 = conn.query_row("SELECT revision FROM role_social_state WHERE role_id = ?1", [role_id], |row| row.get(0)).optional()?.unwrap_or(0);
            if revision != expected_revision {
                return Err(DbError::EconomyConflict("social revision conflict".into()));
            }
            let (mut items, mut currency) = load_bag_in(conn, role_id)?;
            let mut needed = std::collections::BTreeMap::<i32, i64>::new();
            for (entry, count) in costs {
                if entry <= 0 || count <= 0 {
                    return Err(DbError::Commit("invalid social cost".into()));
                }
                *needed.entry(entry).or_default() += count;
            }
            for (entry, count) in needed {
                let available = items.iter().filter(|item| item.grid == 0 && item.entry == entry && !item.is_locked).map(|item| i64::from(item.stack)).sum::<i64>();
                if available < count {
                    return Err(DbError::Commit("social materials short".into()));
                }
                let mut left = count;
                for item in &mut items {
                    if left == 0 { break; }
                    if item.grid == 0 && item.entry == entry && !item.is_locked {
                        let take = left.min(i64::from(item.stack));
                        item.stack -= take as i32;
                        left -= take;
                    }
                }
            }
            items.retain(|item| item.stack > 0);
            let mut next_guid = items.iter().map(|item| item.guid).max().unwrap_or(0).saturating_add(1);
            for (entry, count) in grants.into_iter().chain(
                stackable_grants
                    .clone()
                    .into_iter()
                    .filter(|grant| grant.entry == 3)
                    .map(|grant| (grant.entry, grant.count)),
            ) {
                if entry <= 0 || count <= 0 {
                    return Err(DbError::Commit("invalid social grant".into()));
                }
                if entry == 3 {
                    conn.execute("INSERT INTO currency(role_id, entry, amount) VALUES(?1, 3, ?2) ON CONFLICT(role_id, entry) DO UPDATE SET amount = amount + excluded.amount", rusqlite::params![role_id, count])?;
                } else {
                    crate::roles::grant_stackable_items(
                        conn,
                        role_id,
                        &mut items,
                        &mut next_guid,
                        &format!("tavern-day:{role_id}:{revision}:{entry}"),
                        &[StackableGrant {
                            entry,
                            count,
                            pack: 1,
                            stack_limit: stack_limit.max(1),
                            capacity: 500,
                        }],
                    )?;
                }
            }
            for grant in stackable_grants.into_iter().filter(|grant| grant.entry != 3) {
                crate::roles::grant_stackable_items(
                    conn,
                    role_id,
                    &mut items,
                    &mut next_guid,
                    &format!("tavern-day:{}:{revision}:{}", role_id, grant.entry),
                    std::slice::from_ref(&grant),
                )?;
            }
            for mut granted in grant_items {
                if granted.entry <= 0 || granted.stack <= 0 || granted.grid != 0 {
                    return Err(DbError::Commit("invalid social grant item".into()));
                }
                granted.guid = next_guid;
                next_guid = next_guid.saturating_add(1);
                granted.sort = granted.guid;
                items.push(granted);
            }
            crate::roles::apply_reward_items(
                conn,
                role_id,
                &mut items,
                &mut currency,
                &mut next_guid,
                &format!("tavern-day:{role_id}:{revision}"),
                &reward_items,
            )?;
            replace_bag(conn, role_id, &items, &currency)?;
            conn.execute(
                "INSERT INTO role_social_state(role_id, revision, tavern, adventure_group) VALUES(?1, ?2, ?3, X'')
                 ON CONFLICT(role_id) DO UPDATE SET revision = excluded.revision, tavern = excluded.tavern",
                rusqlite::params![role_id, revision + 1, state],
            )?;
            if let Some(receipt) = receipt {
                crate::append_economy_receipt_in(conn, &receipt)?;
            }
            Ok(())
        }).await
    }

    pub async fn load_group(&self, group_id: i64) -> Result<Option<(i64, Vec<u8>)>, DbError> {
        self.db
            .read(move |conn| {
                Ok(conn
                    .query_row(
                        "SELECT revision, payload FROM adventure_group WHERE group_id = ?1",
                        [group_id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?)
            })
            .await
    }

    pub async fn commit_group(&self, commit: GroupCommit) -> Result<(), DbError> {
        let GroupCommit {
            group_id,
            expected_revision,
            payload,
            role_updates,
            costs,
            grants,
            stackable_grants,
            grant_items,
            receipt,
            tavern_states,
        } = commit;
        self.db.write(move |conn| {
            let revision: Option<i64> = conn.query_row("SELECT revision FROM adventure_group WHERE group_id = ?1", [group_id], |row| row.get(0)).optional()?;
            if revision != expected_revision {
                return Err(DbError::EconomyConflict("adventure group revision conflict".into()));
            }
            conn.execute(
                "INSERT INTO adventure_group(group_id, revision, payload) VALUES(?1, ?2, ?3)
                 ON CONFLICT(group_id) DO UPDATE SET revision = excluded.revision, payload = excluded.payload",
                rusqlite::params![group_id, revision.unwrap_or(0) + 1, payload],
            )?;
            let recipient = role_updates.first().map(|(role_id, _, _)| *role_id);
            let mut grants = grants;
            let mut stackable_grants = stackable_grants;
            let mut grant_items = grant_items;
            for (role_id, expected, relation) in role_updates {
                let current = conn.query_row("SELECT revision FROM role_social_state WHERE role_id = ?1", [role_id], |row| row.get(0)).optional()?.unwrap_or(0);
                if current != expected {
                    return Err(DbError::EconomyConflict("adventure relation revision conflict".into()));
                }
                let (mut items, currency) = load_bag_in(conn, role_id)?;
                let mut needed = std::collections::BTreeMap::<i32, i64>::new();
                if Some(role_id) == recipient {
                    for (entry, count) in &costs { *needed.entry(*entry).or_default() += count; }
                }
                for (entry, count) in needed {
                    let available = items.iter().filter(|item| item.grid == 0 && item.entry == entry && !item.is_locked).map(|item| i64::from(item.stack)).sum::<i64>();
                    if available < count { return Err(DbError::Commit("adventure materials short".into())); }
                    let mut left = count;
                    for item in &mut items {
                        if left == 0 { break; }
                        if item.grid == 0 && item.entry == entry && !item.is_locked {
                            let take = left.min(i64::from(item.stack));
                            item.stack -= take as i32;
                            left -= take;
                        }
                    }
                }
                items.retain(|item| item.stack > 0);
                if Some(role_id) == recipient {
                    let mut next_guid = items.iter().map(|item| item.guid).max().unwrap_or(0).saturating_add(1);
                    for (entry, count) in grants.drain(..) {
                        if entry == 3 {
                            conn.execute("INSERT INTO currency(role_id, entry, amount) VALUES(?1, 3, ?2) ON CONFLICT(role_id, entry) DO UPDATE SET amount = amount + excluded.amount", rusqlite::params![role_id, count])?;
                        } else {
                            crate::roles::grant_stackable_items(conn, role_id, &mut items, &mut next_guid, &format!("adventure-group:{group_id}:{revision:?}:{role_id}:{entry}"), &[StackableGrant { entry, count, pack: 1, stack_limit: 99, capacity: 500 }])?;
                        }
                    }
                    for grant in stackable_grants.drain(..) {
                        if grant.entry == 3 {
                            conn.execute("INSERT INTO currency(role_id, entry, amount) VALUES(?1, 3, ?2) ON CONFLICT(role_id, entry) DO UPDATE SET amount = amount + excluded.amount", rusqlite::params![role_id, grant.count])?;
                        } else {
                            crate::roles::grant_stackable_items(conn, role_id, &mut items, &mut next_guid, &format!("adventure-group:{group_id}:{revision:?}:{role_id}:{}", grant.entry), std::slice::from_ref(&grant))?;
                        }
                    }
                    for mut granted in grant_items.drain(..) {
                        if granted.entry <= 0 || granted.stack <= 0 || granted.grid != 0 {
                            return Err(DbError::Commit("invalid adventure group grant item".into()));
                        }
                        granted.guid = next_guid;
                        next_guid = next_guid.saturating_add(1);
                        granted.sort = granted.guid;
                        items.push(granted);
                    }
                }
                replace_bag(conn, role_id, &items, &currency)?;
                let tavern = tavern_states.iter().find(|(id, _)| *id == role_id).map(|(_, state)| state.clone()).unwrap_or_default();
                conn.execute(
                    "INSERT INTO role_social_state(role_id, revision, tavern, adventure_group) VALUES(?1, ?2, ?4, ?3)
                     ON CONFLICT(role_id) DO UPDATE SET revision = excluded.revision, adventure_group = excluded.adventure_group",
                    rusqlite::params![role_id, current + 1, relation, tavern],
                )?;
                let group_id = relation_field_one(&relation);
                if group_id == 0 {
                    conn.execute("DELETE FROM adventure_group_member WHERE role_id = ?1", [role_id])?;
                } else {
                    conn.execute("INSERT INTO adventure_group_member(role_id, group_id) VALUES(?1, ?2) ON CONFLICT(role_id) DO UPDATE SET group_id = excluded.group_id", rusqlite::params![role_id, group_id])?;
                }
            }
            if let Some(receipt) = receipt {
                crate::append_economy_receipt_in(conn, &receipt)?;
            }
            Ok(())
        }).await
    }

    pub async fn delete_group(
        &self,
        group_id: i64,
        expected_revision: i64,
        cleared: Vec<(i64, i64, Vec<u8>)>,
    ) -> Result<(), DbError> {
        self.db.write(move |conn| {
            let changed = conn.execute("DELETE FROM adventure_group WHERE group_id = ?1 AND revision = ?2", rusqlite::params![group_id, expected_revision])?;
            if changed != 1 { return Err(DbError::EconomyConflict("adventure group revision conflict".into())); }
            for (role_id, expected, relation) in cleared {
                let changed = conn.execute("UPDATE role_social_state SET revision = revision + 1, adventure_group = ?2 WHERE role_id = ?1 AND revision = ?3", rusqlite::params![role_id, relation, expected])?;
                if changed != 1 { return Err(DbError::EconomyConflict("adventure relation revision conflict".into())); }
            }
            Ok(())
        }).await
    }

    pub async fn save_directory(
        &self,
        summaries: &[ro3_proto::romsg::BarRoomSummary],
    ) -> Result<(), DbError> {
        let summaries = summaries.to_vec();
        self.db.write(move |conn| {
            conn.execute("DELETE FROM social_directory_room", [])?;
            for (index, summary) in summaries.iter().enumerate() {
                conn.execute("INSERT INTO social_directory_room(room_id, sequence, payload) VALUES(?1, ?2, ?3)", rusqlite::params![summary.bar_room_guid, index as i64, summary.encode_to_vec()])?;
            }
            Ok(())
        }).await
    }

    pub async fn load_directory(&self) -> Result<SocialDirectorySnapshot, DbError> {
        self.db
            .read(|conn| {
                let mut statement =
                    conn.prepare("SELECT payload FROM social_directory_room ORDER BY sequence")?;
                let rows = statement.query_map([], |row| row.get::<_, Vec<u8>>(0))?;
                let mut rooms = Vec::new();
                for row in rows {
                    rooms.push(
                        ro3_proto::romsg::BarRoomSummary::decode(row?.as_slice())
                            .map_err(|error| DbError::Commit(error.to_string()))?,
                    );
                }
                Ok(SocialDirectorySnapshot { rooms })
            })
            .await
    }

    pub async fn create_group(
        &self,
        group_id: i64,
        payload: Vec<u8>,
        role_updates: Vec<(i64, i64, Vec<u8>)>,
    ) -> Result<(), DbError> {
        self.commit_group(GroupCommit {
            group_id,
            expected_revision: None,
            payload,
            role_updates,
            costs: Vec::new(),
            grants: Vec::new(),
            stackable_grants: Vec::new(),
            grant_items: Vec::new(),
            receipt: None,
            tavern_states: Vec::new(),
        })
        .await
    }

    pub async fn next_group_id(&self) -> Result<i64, DbError> {
        self.db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT COALESCE(MAX(group_id), 0) + 1 FROM adventure_group",
                    [],
                    |row| row.get(0),
                )?)
            })
            .await
    }

    pub async fn add_group_exp(
        &self,
        group_id: i64,
        expected_revision: i64,
        payload: Vec<u8>,
        next_revision: i64,
    ) -> Result<(), DbError> {
        self.db.write(move |conn| {
            let changed = conn.execute(
                "UPDATE adventure_group SET revision = ?2, payload = ?3 WHERE group_id = ?1 AND revision = ?4",
                rusqlite::params![group_id, next_revision, payload, expected_revision],
            )?;
            if changed != 1 { return Err(DbError::EconomyConflict(format!("adventure group revision conflict: {group_id} expected {expected_revision} next {next_revision}"))); }
            Ok(())
        }).await
    }

    pub async fn claim_group_reward(
        &self,
        role_id: i64,
        expected_revision: i64,
        relation: Vec<u8>,
        rewards: crate::roles::RewardItems,
        receipt: EconomyCommit,
    ) -> Result<(), DbError> {
        self.db.write(move |conn| {
            let revision: i64 = conn.query_row("SELECT revision FROM role_social_state WHERE role_id = ?1", [role_id], |row| row.get(0)).optional()?.unwrap_or(0);
            if revision != expected_revision { return Err(DbError::EconomyConflict("adventure reward revision conflict".into())); }
            let (mut items, mut currency) = load_bag_in(conn, role_id)?;
            let mut next_guid = items.iter().map(|item| item.guid).max().unwrap_or(0).saturating_add(1);
            let changed = conn.execute(
                "UPDATE role_social_state SET revision = revision + 1, adventure_group = ?2 WHERE role_id = ?1 AND revision = ?3",
                rusqlite::params![role_id, relation, expected_revision],
            )?;
            if changed != 1 {
                return Err(DbError::EconomyConflict("adventure reward relation revision conflict".into()));
            }
            crate::roles::apply_reward_items(conn, role_id, &mut items, &mut currency, &mut next_guid, &format!("adventure-reward:{role_id}:{expected_revision}"), &rewards)?;
            crate::append_economy_receipt_in(conn, &receipt)?;
            replace_bag(conn, role_id, &items, &currency)?;
            Ok(())
        }).await
    }

    pub async fn commit_tavern_gift(&self, commit: TavernGiftCommit) -> Result<(), DbError> {
        let TavernGiftCommit {
            sender,
            sender_revision,
            sender_state,
            receiver,
            receiver_revision,
            receiver_state,
            cost,
            receipt,
        } = commit;
        self.db.write(move |conn| {
            for (role_id, expected, state) in [(sender, sender_revision, sender_state), (receiver, receiver_revision, receiver_state)] {
                let revision: i64 = conn.query_row("SELECT revision FROM role_social_state WHERE role_id = ?1", [role_id], |row| row.get(0)).optional()?.unwrap_or(0);
                if revision != expected { return Err(DbError::EconomyConflict("social revision conflict".into())); }
                let (mut items, currency) = load_bag_in(conn, role_id)?;
                if role_id == sender {
                    let available = items.iter().filter(|item| item.grid == 0 && item.entry == cost.0 && !item.is_locked).map(|item| i64::from(item.stack)).sum::<i64>();
                    if available < cost.1 { return Err(DbError::Commit("social materials short".into())); }
                    let mut left = cost.1;
                    for item in &mut items {
                        if left == 0 { break; }
                        if item.grid == 0 && item.entry == cost.0 && !item.is_locked {
                            let take = left.min(i64::from(item.stack));
                            item.stack -= take as i32;
                            left -= take;
                        }
                    }
                    items.retain(|item| item.stack > 0);
                }
                replace_bag(conn, role_id, &items, &currency)?;
                conn.execute(
                    "INSERT INTO role_social_state(role_id, revision, tavern, adventure_group) VALUES(?1, ?2, ?3, X'')
                     ON CONFLICT(role_id) DO UPDATE SET revision = excluded.revision, tavern = excluded.tavern",
                    rusqlite::params![role_id, revision + 1, state],
                )?;
            }
            crate::append_economy_receipt_in(conn, &receipt)?;
            Ok(())
        }).await
    }
}

fn relation_field_one(bytes: &[u8]) -> i64 {
    let mut bytes = bytes;
    while let Some(key) = read_varint(&mut bytes) {
        let field = key >> 3;
        match key & 7 {
            0 => {
                let Some(value) = read_varint(&mut bytes) else {
                    return 0;
                };
                if field == 1 {
                    return value as i64;
                }
            }
            1 => {
                if bytes.len() < 8 {
                    return 0;
                }
                bytes = &bytes[8..];
            }
            2 => {
                let Some(length) =
                    read_varint(&mut bytes).and_then(|length| usize::try_from(length).ok())
                else {
                    return 0;
                };
                if bytes.len() < length {
                    return 0;
                }
                bytes = &bytes[length..];
            }
            5 => {
                if bytes.len() < 4 {
                    return 0;
                }
                bytes = &bytes[4..];
            }
            _ => return 0,
        }
    }
    0
}

fn read_varint(bytes: &mut &[u8]) -> Option<u64> {
    let mut value = 0u64;
    for shift in (0..70).step_by(7) {
        let byte = *bytes.first()?;
        *bytes = &bytes[1..];
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    struct Cleanup(std::path::PathBuf);

    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn group_membership_preserves_tavern_state_and_revision() {
        let root = std::env::temp_dir().join(format!(
            "ro3-social-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let cleanup = Cleanup(root.clone());
        let path = root.join("social.db");
        let db = Arc::new(Db::open(crate::DbConfig::new(path)).unwrap());
        let roles = crate::roles::RoleStore::new(db.clone(), 6);
        let role = roles
            .create(crate::roles::NewRole {
                account: "social",
                area: 1,
                name: "Social",
                sex: 1,
                career: 1000,
                hair: 1,
                spawn: crate::roles::Spawn::default(),
            })
            .await
            .unwrap();
        let store = SocialStore::new(db);
        let tavern = br#"{"revision":0,"popularity":12}"#.to_vec();
        store
            .commit_tavern(TavernCommit {
                role_id: role.id,
                expected_revision: 0,
                state: tavern.clone(),
                costs: Vec::new(),
                grants: Vec::new(),
                stackable_grants: Vec::new(),
                grant_items: Vec::new(),
                reward_items: Default::default(),
                stack_limit: 99,
                receipt: None,
            })
            .await
            .unwrap();
        let relation = ro3_proto::romsg::DbAdventureGroupRelationData {
            adventure_group_id: 77,
            ..Default::default()
        }
        .encode_to_vec();
        store
            .commit_group(GroupCommit {
                group_id: 77,
                expected_revision: None,
                payload: b"{}".to_vec(),
                role_updates: vec![(role.id, 1, relation.clone())],
                costs: Vec::new(),
                grants: Vec::new(),
                stackable_grants: Vec::new(),
                grant_items: Vec::new(),
                receipt: None,
                tavern_states: vec![(role.id, tavern.clone())],
            })
            .await
            .unwrap();
        let saved = store.load_role(role.id).await.unwrap().unwrap();
        assert_eq!(saved.revision, 2);
        assert_eq!(saved.tavern, tavern);
        assert_eq!(saved.adventure_group, relation);
        store
            .commit_tavern(TavernCommit {
                role_id: role.id,
                expected_revision: 2,
                state: br#"{"revision":2,"popularity":13}"#.to_vec(),
                costs: Vec::new(),
                grants: Vec::new(),
                stackable_grants: Vec::new(),
                grant_items: Vec::new(),
                reward_items: Default::default(),
                stack_limit: 99,
                receipt: None,
            })
            .await
            .unwrap();
        let saved = store.load_role(role.id).await.unwrap().unwrap();
        assert_eq!(saved.revision, 3);
        assert_eq!(saved.adventure_group, relation);
        assert!(store
            .commit_group(GroupCommit {
                group_id: 77,
                expected_revision: Some(0),
                payload: b"{}".to_vec(),
                role_updates: Vec::new(),
                costs: Vec::new(),
                grants: Vec::new(),
                stackable_grants: Vec::new(),
                grant_items: Vec::new(),
                receipt: None,
                tavern_states: Vec::new()
            })
            .await
            .is_err());
        drop(cleanup);
    }
}

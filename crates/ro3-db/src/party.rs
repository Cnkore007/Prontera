//! Durable five-person party snapshots. Membership and leader changes commit in one
//! SQLite transaction before the game loop publishes them.

use std::sync::Arc;

use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};

use crate::{Db, DbError};

pub const PARTY_CAPACITY: usize = 5;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartyMember {
    pub guid: i64,
    pub joined: i64,
    pub name: String,
    pub career: i32,
    pub level: i32,
    pub sex: i32,
    pub head_image: i32,
    pub guild_id: i64,
    pub guild_name: String,
    pub map_id: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartyRow {
    pub team_id: i64,
    pub revision: i64,
    pub leader: i64,
    pub created: i64,
    pub target_id: i64,
    pub min_battle_point: i64,
    pub description: String,
    pub area: String,
    pub play_book_id: i64,
    pub members: Vec<PartyMember>,
}

#[derive(Clone)]
pub struct PartyStore {
    db: Arc<Db>,
}

impl PartyStore {
    pub fn new(db: Arc<Db>) -> Self {
        Self { db }
    }

    pub async fn load_all(&self) -> Result<Vec<PartyRow>, DbError> {
        self.db
            .read(|conn| {
                let mut statement = conn.prepare(
                    "SELECT team_id, revision, leader, created, target_id, min_battle_point, \
                     description, area, play_book_id FROM party ORDER BY team_id",
                )?;
                let rows = statement.query_map([], |row| {
                    Ok((
                        PartyRow {
                            team_id: row.get(0)?,
                            revision: row.get(1)?,
                            leader: row.get(2)?,
                            created: row.get(3)?,
                            target_id: row.get(4)?,
                            min_battle_point: row.get(5)?,
                            description: row.get(6)?,
                            area: row.get(7)?,
                            play_book_id: row.get(8)?,
                            members: Vec::new(),
                        },
                        row.get::<_, i64>(0)?,
                    ))
                })?;
                let mut parties = Vec::new();
                for row in rows {
                    let (mut party, team_id) = row?;
                    let mut members = conn.prepare(
                        "SELECT card FROM party_member WHERE team_id = ?1 ORDER BY team_index",
                    )?;
                    let cards = members.query_map([team_id], |row| row.get::<_, String>(0))?;
                    for card in cards {
                        party.members.push(serde_json::from_str(&card?)?);
                    }
                    parties.push(party);
                }
                Ok(parties)
            })
            .await
    }

    /// Creates, replaces or deletes one party. `expected_revision` is a compare-and-swap
    /// guard: None or Some(0) means the party must not exist, and a positive value must
    /// match. The unique member key rejects cross-party duplication.
    pub async fn commit(
        &self,
        team_id: i64,
        mut party: Option<PartyRow>,
        expected_revision: Option<i64>,
    ) -> Result<Option<PartyRow>, DbError> {
        self.db
            .write(move |conn| {
                let tx = conn;
                let current: Option<i64> = tx
                    .query_row(
                        "SELECT revision FROM party WHERE team_id = ?1",
                        [team_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                if let Some(row) = party.as_mut() {
                    if row.members.is_empty() || row.members.len() > PARTY_CAPACITY {
                        return Err(DbError::InvalidParty("capacity must be 1..=5".into()));
                    }
                    if !row.members.iter().any(|member| member.guid == row.leader) {
                        return Err(DbError::InvalidParty("leader is not a member".into()));
                    }
                    match current {
                        Some(revision) if revision > 0 && expected_revision == Some(revision) => {
                            row.revision = revision + 1;
                            tx.execute(
                                "UPDATE party SET revision = ?2, leader = ?3, created = ?4, target_id = ?5, \
                                 min_battle_point = ?6, description = ?7, area = ?8, play_book_id = ?9 \
                                 WHERE team_id = ?1",
                                (row.team_id, row.revision, row.leader, row.created, row.target_id,
                                 row.min_battle_point, &row.description, &row.area, row.play_book_id),
                            )?;
                            tx.execute("DELETE FROM party_member WHERE team_id = ?1", [row.team_id])?;
                        }
                        None if expected_revision.is_none_or(|revision| revision == 0) => {
                            let key = "party_next_id";
                            let next: i64 = tx.query_row(
                                "SELECT value FROM server_state WHERE key = ?1", [key],
                                |row| row.get::<_, String>(0).and_then(|value| value.parse().map_err(|_| rusqlite::Error::InvalidQuery)),
                            ).unwrap_or((1_i64 << 24) + 1);
                            if next <= 0 {
                                return Err(DbError::InvalidParty("invalid party id allocator".into()));
                            }
                            row.team_id = next;
                            row.revision = 1;
                            tx.execute("INSERT INTO server_state(key, value) VALUES(?1, ?2) \
                                        ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                                       (key, (next + 1).to_string()))?;
                            tx.execute(
                                "INSERT INTO party(team_id, revision, leader, created, target_id, \
                                 min_battle_point, description, area, play_book_id) \
                                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                                (row.team_id, row.revision, row.leader, row.created, row.target_id,
                                 row.min_battle_point, &row.description, &row.area, row.play_book_id),
                            )?;
                        }
                        _ => return Err(DbError::PartyConflict(team_id)),
                    }
                    for (index, member) in row.members.iter().enumerate() {
                        tx.execute(
                            "INSERT INTO party_member(team_id, guid, team_index, joined, card) \
                             VALUES(?1, ?2, ?3, ?4, ?5)",
                            (row.team_id, member.guid, index as i64, member.joined,
                             serde_json::to_string(member)?),
                        )?;
                    }
                } else {
                    match current {
                        Some(revision) if revision > 0 && expected_revision == Some(revision) => {
                            tx.execute("DELETE FROM party_member WHERE team_id = ?1", [team_id])?;
                            tx.execute("DELETE FROM party WHERE team_id = ?1", [team_id])?;
                        }
                        None if expected_revision.is_none_or(|revision| revision == 0) => {}
                        _ => return Err(DbError::PartyConflict(team_id)),
                    }
                }
                Ok(party)
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Db, DbConfig};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static NEXT_FIXTURE_ID: AtomicU64 = AtomicU64::new(0);

    fn member(guid: i64) -> PartyMember {
        PartyMember {
            guid,
            joined: 1,
            name: format!("Hero{guid}"),
            career: 1000,
            level: 1,
            sex: 1,
            head_image: 0,
            guild_id: 0,
            guild_name: String::new(),
            map_id: 10111,
        }
    }

    fn party(members: Vec<PartyMember>) -> PartyRow {
        PartyRow {
            team_id: 0,
            revision: 0,
            leader: members[0].guid,
            created: 1,
            target_id: 1001,
            min_battle_point: 0,
            description: String::new(),
            area: "1".into(),
            play_book_id: 0,
            members,
        }
    }

    async fn fixture() -> (std::path::PathBuf, Arc<Db>, PartyStore) {
        let suffix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let fixture_id = NEXT_FIXTURE_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir()
            .join(format!(
                "ro3-party-{}-{suffix}-{fixture_id}",
                std::process::id()
            ))
            .join("prontera.db");
        let db = Arc::new(Db::open(DbConfig::new(&path)).unwrap());
        for guid in 1..=7 {
            db.write(move |conn| {
                conn.execute(
                    "INSERT INTO role(id, account, area, name, sex, career, create_time, \
                     last_login_time, scene_entry, pos_x, pos_z) VALUES(?1, 'player', 1, ?2, 1, 1000, 0, 0, 10111, 0, 0)",
                    (guid, format!("Hero{guid}")),
                )?;
                Ok(())
            }).await.unwrap();
        }
        let store = PartyStore::new(Arc::clone(&db));
        (path, db, store)
    }

    #[tokio::test]
    async fn party_membership_is_atomic_revisioned_and_survives_reopen() {
        let (path, db, store) = fixture().await;
        let created = store
            .commit(0, Some(party(vec![member(1), member(2)])), None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(created.team_id, (1 << 24) + 1);
        assert_eq!(created.revision, 1);
        let stale = created.clone();
        let mut updated = created.clone();
        updated.leader = 2;
        let saved = store
            .commit(created.team_id, Some(updated), Some(1))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.revision, 2);
        assert!(matches!(
            store.commit(created.team_id, Some(stale), Some(1)).await,
            Err(DbError::PartyConflict(_))
        ));
        assert!(store
            .commit(0, Some(party(vec![member(2), member(3)])), None)
            .await
            .is_err());
        assert_eq!(
            store.load_all().await.unwrap()[0]
                .members
                .iter()
                .map(|m| m.guid)
                .collect::<Vec<_>>(),
            vec![1, 2]
        );
        drop(store);
        drop(db);
        let reopened = Arc::new(Db::open(DbConfig::new(&path)).unwrap());
        let store = PartyStore::new(Arc::clone(&reopened));
        let loaded = store.load_all().await.unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].leader, 2);
        assert_eq!(loaded[0].members[1].name, "Hero2");
        store
            .commit(loaded[0].team_id, None, Some(2))
            .await
            .unwrap();
        assert!(store.load_all().await.unwrap().is_empty());
        drop(store);
        drop(reopened);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[tokio::test]
    async fn none_and_zero_revisions_only_create_absent_parties() {
        let (path, _db, store) = fixture().await;
        assert!(matches!(
            store.commit(0, Some(party(vec![member(1)])), Some(1)).await,
            Err(DbError::PartyConflict(_))
        ));
        let created = store
            .commit(0, Some(party(vec![member(1), member(2)])), Some(0))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(created.revision, 1);
        for expected in [None, Some(0)] {
            assert!(matches!(
                store
                    .commit(created.team_id, Some(created.clone()), expected)
                    .await,
                Err(DbError::PartyConflict(_))
            ));
            assert!(matches!(
                store.commit(created.team_id, None, expected).await,
                Err(DbError::PartyConflict(_))
            ));
        }
        assert_eq!(store.load_all().await.unwrap(), vec![created.clone()]);
        store.commit(created.team_id, None, Some(1)).await.unwrap();
        assert!(store.load_all().await.unwrap().is_empty());
        assert!(store
            .commit(created.team_id, None, None)
            .await
            .unwrap()
            .is_none());
        assert!(store
            .commit(created.team_id, None, Some(0))
            .await
            .unwrap()
            .is_none());
        drop(store);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[tokio::test]
    async fn capacity_and_leader_validation_roll_back_without_a_party() {
        let (path, _db, store) = fixture().await;
        assert!(store
            .commit(0, Some(party((1..=6).map(member).collect())), None)
            .await
            .is_err());
        let mut invalid = party(vec![member(1)]);
        invalid.leader = 2;
        assert!(store.commit(0, Some(invalid), None).await.is_err());
        assert!(store.load_all().await.unwrap().is_empty());
        drop(store);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}

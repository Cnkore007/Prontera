use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::Connection;
use serde_json::{json, Value};

use crate::{
    Db, DbConfig, DbError, FriendStore, MailboxStore, PrivateChatStore,
    PRIVATE_CHAT_RETENTION_SECONDS,
};

static NEXT: AtomicU64 = AtomicU64::new(1);

fn temp_dir() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("ro3db-social-{}-{nanos}-{seq}", std::process::id()))
}

async fn open(path: &std::path::Path) -> Db {
    Db::open(DbConfig::new(path)).unwrap()
}

fn counter(payload: Option<Vec<u8>>) -> u64 {
    serde_json::from_slice::<Value>(&payload.unwrap()).unwrap()["counter"]
        .as_u64()
        .unwrap()
}

#[tokio::test]
async fn migrations_v15_to_v17_create_social_tables_and_are_idempotent() {
    let dir = temp_dir();
    let path = dir.join("prontera.db");
    let db = open(&path).await;
    let schema = db
        .read(|conn| {
            let version: i32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
            let mut tables = Vec::new();
            for table in ["friend_link", "friend_application", "mailbox"] {
                let mut statement = conn.prepare(&format!(
                    "SELECT name, type, \"notnull\", dflt_value, pk FROM pragma_table_info('{table}')"
                ))?;
                let rows = statement.query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i32>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, i32>(4)?,
                    ))
                })?;
                tables.push((table, rows.collect::<Result<Vec<_>, _>>()?));
            }
            Ok((version, tables))
        })
        .await
        .unwrap();
    assert_eq!(schema.0, crate::SCHEMA_VERSION);
    assert_eq!(
        schema.1,
        vec![
            (
                "friend_link",
                vec![
                    ("owner".into(), "INTEGER".into(), 1, None, 1),
                    ("other".into(), "INTEGER".into(), 1, None, 2),
                    ("since".into(), "INTEGER".into(), 1, None, 0),
                    ("intimacy".into(), "INTEGER".into(), 1, Some("0".into()), 0),
                ]
            ),
            (
                "friend_application",
                vec![
                    ("target".into(), "INTEGER".into(), 1, None, 1),
                    ("applicant".into(), "INTEGER".into(), 1, None, 2),
                    ("created".into(), "INTEGER".into(), 1, None, 0),
                ]
            ),
            (
                "mailbox",
                vec![
                    ("role_id".into(), "INTEGER".into(), 0, None, 1),
                    ("payload".into(), "BLOB".into(), 1, None, 0),
                ]
            ),
        ]
    );
    drop(db);

    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("PRAGMA user_version = 15;").unwrap();
    }
    let db = open(&path).await;
    drop(db);
    let conn = Connection::open(&path).unwrap();
    let version: i32 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, crate::SCHEMA_VERSION);
    drop(conn);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn v15_upgrade_preserves_existing_rows_and_creates_empty_social_tables() {
    let dir = temp_dir();
    let path = dir.join("prontera.db");
    let db = open(&path).await;
    drop(db);
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "INSERT INTO account(name, password_hash, salt, created_utc)
             VALUES('legacy', X'01', X'02', '2026-01-01');
             INSERT INTO role(id, account, area, name, sex, career, create_time,
                              last_login_time, scene_entry, pos_x, pos_y, pos_z)
             VALUES(100000007, 'legacy', 1, 'Legacy', 1, 1000, 1, 1, 10111, 1, 2, 3);
             INSERT INTO role(id, account, area, name, sex, career, create_time,
                              last_login_time, scene_entry, pos_x, pos_y, pos_z)
             VALUES(100000008, 'legacy', 1, 'Legacy2', 1, 1000, 1, 1, 10111, 4, 5, 6);
             INSERT INTO party(team_id, revision, leader, created, target_id,
                               min_battle_point, description, area, play_book_id)
             VALUES(55, 3, 100000007, 10, 2, 100, 'legacy party', 1, 9);
             INSERT INTO party_member(guid, team_id, team_index, joined, card)
             VALUES(100000007, 55, 0, 10, 'card-7'), (100000008, 55, 1, 11, 'card-8');
             UPDATE role SET task_book = X'010203' WHERE id = 100000007;
             PRAGMA user_version = 15;",
        )
        .unwrap();
    }
    let db = open(&path).await;
    let snapshot = db
        .read(|conn| {
            let version: i32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
            let roles: Vec<(i64, String)> = {
                let mut statement = conn.prepare("SELECT id, name FROM role ORDER BY id")?;
                let rows = statement
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<Result<_, _>>()?;
                rows
            };
            let task_book: Vec<u8> = conn.query_row(
                "SELECT task_book FROM role WHERE id = 100000007",
                [],
                |row| row.get(0),
            )?;
            let party: (i64, i64, i64) = conn.query_row(
                "SELECT revision, leader, created FROM party WHERE team_id = 55",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            let members: Vec<(i64, i64, String)> = {
                let mut statement =
                    conn.prepare("SELECT guid, team_index, card FROM party_member ORDER BY guid")?;
                let rows = statement
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                rows
            };
            let counts: (i64, i64, i64) = conn.query_row(
                "SELECT (SELECT COUNT(*) FROM friend_link),
                        (SELECT COUNT(*) FROM friend_application),
                        (SELECT COUNT(*) FROM mailbox)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            Ok((version, roles, task_book, party, members, counts))
        })
        .await
        .unwrap();
    assert_eq!(snapshot.0, crate::SCHEMA_VERSION);
    assert_eq!(
        snapshot.1,
        vec![(100000007, "Legacy".into()), (100000008, "Legacy2".into())]
    );
    assert_eq!(snapshot.2, vec![1, 2, 3]);
    assert_eq!(snapshot.3, (3, 100000007, 10));
    assert_eq!(
        snapshot.4,
        vec![
            (100000007, 0, "card-7".into()),
            (100000008, 1, "card-8".into())
        ]
    );
    assert_eq!(snapshot.5, (0, 0, 0));
    drop(db);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn friend_apply_upserts_and_lists_applicants_by_created_time() {
    let dir = temp_dir();
    let db = open(&dir.join("prontera.db")).await;
    let friends = FriendStore::new(Arc::new(db.clone()));
    friends.apply(2, 1, 100).await.unwrap();
    friends.apply(2, 3, 200).await.unwrap();
    friends.apply(2, 1, 300).await.unwrap();
    assert_eq!(friends.applicants(2).await.unwrap(), vec![3, 1]);
    assert!(friends.has_applied(2, 1).await.unwrap());
    assert!(!friends.has_applied(1, 2).await.unwrap());
    friends.remove_application(2, 1).await.unwrap();
    assert_eq!(friends.applicants(2).await.unwrap(), vec![3]);
    friends.remove_application(2, 3).await.unwrap();
    assert!(friends.applicants(2).await.unwrap().is_empty());
    friends.remove_application(2, 3).await.unwrap();
    drop(db);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn friend_link_is_bidirectional_idempotent_and_clears_both_applications() {
    let dir = temp_dir();
    let db = open(&dir.join("prontera.db")).await;
    let friends = FriendStore::new(Arc::new(db.clone()));
    friends.apply(2, 1, 10).await.unwrap();
    friends.apply(1, 2, 20).await.unwrap();
    friends.link(1, 2, 100).await.unwrap();
    assert!(friends.are_friends(1, 2).await.unwrap());
    assert!(friends.are_friends(2, 1).await.unwrap());
    assert_eq!(friends.friends(1).await.unwrap(), vec![2]);
    assert_eq!(friends.friends(2).await.unwrap(), vec![1]);
    assert!(!friends.has_applied(2, 1).await.unwrap());
    assert!(!friends.has_applied(1, 2).await.unwrap());
    let links = db
        .read(|conn| {
            let mut statement = conn
                .prepare("SELECT owner, other, since, intimacy FROM friend_link ORDER BY owner")?;
            let rows = statement
                .query_map([], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .await
        .unwrap();
    assert_eq!(links, vec![(1, 2, 100, 0), (2, 1, 100, 0)]);
    friends.link(1, 2, 999).await.unwrap();
    let since: Vec<i64> = db
        .read(|conn| {
            let mut statement = conn.prepare("SELECT since FROM friend_link ORDER BY owner")?;
            let rows = statement
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .await
        .unwrap();
    assert_eq!(since, vec![100, 100]);
    drop(db);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn friend_link_rolls_back_on_injected_second_insert_failure() {
    let dir = temp_dir();
    let path = dir.join("prontera.db");
    let db = open(&path).await;
    let friends = FriendStore::new(Arc::new(db.clone()));
    friends.apply(2, 1, 10).await.unwrap();
    friends.apply(1, 2, 20).await.unwrap();
    db.write(|conn| {
        conn.execute_batch(
            "CREATE TRIGGER fail_second_friend BEFORE INSERT ON friend_link
             WHEN NEW.owner = 2 AND NEW.other = 1
             BEGIN SELECT RAISE(ABORT, 'injected friend failure'); END;",
        )?;
        Ok(())
    })
    .await
    .unwrap();
    assert!(friends.link(1, 2, 100).await.is_err());
    let after = db
        .read(|conn| {
            let links: i64 =
                conn.query_row("SELECT COUNT(*) FROM friend_link", [], |row| row.get(0))?;
            let applications: i64 =
                conn.query_row("SELECT COUNT(*) FROM friend_application", [], |row| {
                    row.get(0)
                })?;
            Ok((links, applications))
        })
        .await
        .unwrap();
    assert_eq!(after, (0, 2));
    assert!(friends.has_applied(2, 1).await.unwrap());
    assert!(friends.has_applied(1, 2).await.unwrap());
    db.write(|conn| {
        conn.execute_batch("DROP TRIGGER fail_second_friend;")?;
        Ok(())
    })
    .await
    .unwrap();
    friends.link(1, 2, 100).await.unwrap();
    assert!(friends.are_friends(1, 2).await.unwrap());
    assert!(friends.are_friends(2, 1).await.unwrap());
    drop(db);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn friend_unlink_removes_both_directions_atomically_and_is_idempotent() {
    let dir = temp_dir();
    let path = dir.join("prontera.db");
    let db = open(&path).await;
    let friends = FriendStore::new(Arc::new(db.clone()));
    friends.link(1, 2, 100).await.unwrap();
    db.write(|conn| {
        conn.execute_batch(
            "CREATE TRIGGER fail_second_unlink BEFORE DELETE ON friend_link
             WHEN OLD.owner = 2 AND OLD.other = 1
             BEGIN SELECT RAISE(ABORT, 'injected unlink failure'); END;",
        )?;
        Ok(())
    })
    .await
    .unwrap();
    assert!(friends.unlink(1, 2).await.is_err());
    assert!(friends.are_friends(1, 2).await.unwrap());
    assert!(friends.are_friends(2, 1).await.unwrap());
    db.write(|conn| {
        conn.execute_batch("DROP TRIGGER fail_second_unlink;")?;
        Ok(())
    })
    .await
    .unwrap();
    friends.unlink(1, 2).await.unwrap();
    assert!(!friends.are_friends(1, 2).await.unwrap());
    assert!(!friends.are_friends(2, 1).await.unwrap());
    assert!(friends.friends(1).await.unwrap().is_empty());
    assert!(friends.friends(2).await.unwrap().is_empty());
    friends.unlink(1, 2).await.unwrap();
    drop(db);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn mailbox_load_mutate_persists_opaque_payload_across_reopen() {
    let dir = temp_dir();
    let path = dir.join("prontera.db");
    let db = open(&path).await;
    let mailbox = MailboxStore::new(Arc::new(db.clone()));
    assert_eq!(mailbox.load(1).await.unwrap(), None);
    let first = br#"{"NextId":1,"Letters":[]}"#.to_vec();
    let first_payload = first.clone();
    let returned = mailbox
        .mutate(1, move |previous| {
            assert_eq!(previous, None);
            Ok::<_, DbError>(first_payload.clone())
        })
        .await
        .unwrap();
    assert_eq!(returned, first);
    assert_eq!(mailbox.load(1).await.unwrap(), Some(first.clone()));
    drop(db);
    let db = open(&path).await;
    let mailbox = MailboxStore::new(Arc::new(db.clone()));
    assert_eq!(mailbox.load(1).await.unwrap(), Some(first.clone()));
    let expected = br#"{"NextId":2,"Letters":[]}"#.to_vec();
    let expected_payload = expected.clone();
    let previous_payload = first.clone();
    let returned = mailbox
        .mutate(1, move |previous| {
            assert_eq!(previous, Some(previous_payload));
            Ok::<_, DbError>(expected_payload.clone())
        })
        .await
        .unwrap();
    assert_eq!(returned, expected);
    assert_eq!(mailbox.load(1).await.unwrap(), Some(returned));
    drop(db);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn mailbox_mutate_serializes_concurrent_read_modify_write_and_rolls_back_on_trigger() {
    let dir = temp_dir();
    let path = dir.join("prontera.db");
    let db = open(&path).await;
    let mailbox = MailboxStore::new(Arc::new(db.clone()));
    let initial = json!({"counter": 0});
    mailbox
        .mutate(1, move |previous| {
            assert_eq!(previous, None);
            Ok::<_, DbError>(serde_json::to_vec(&initial).unwrap())
        })
        .await
        .unwrap();
    let mut tasks = Vec::new();
    for _ in 0..2 {
        let mailbox = mailbox.clone();
        tasks.push(tokio::spawn(async move {
            mailbox
                .mutate(1, |previous| {
                    let mut value: Value = serde_json::from_slice(&previous.unwrap()).unwrap();
                    value["counter"] = json!(value["counter"].as_u64().unwrap() + 1);
                    Ok::<_, DbError>(serde_json::to_vec(&value).unwrap())
                })
                .await
        }));
    }
    for task in tasks {
        task.await.unwrap().unwrap();
    }
    assert_eq!(counter(mailbox.load(1).await.unwrap()), 2);
    let committed = mailbox.load(1).await.unwrap().unwrap();
    db.write(|conn| {
        conn.execute_batch(
            "CREATE TRIGGER fail_mailbox_update BEFORE UPDATE ON mailbox
             BEGIN SELECT RAISE(ABORT, 'injected mailbox failure'); END;",
        )?;
        Ok(())
    })
    .await
    .unwrap();
    assert!(mailbox
        .mutate(1, |previous| {
            let mut value: Value = serde_json::from_slice(&previous.unwrap()).unwrap();
            value["counter"] = json!(value["counter"].as_u64().unwrap() + 1);
            Ok(serde_json::to_vec(&value).unwrap())
        })
        .await
        .is_err());
    assert_eq!(mailbox.load(1).await.unwrap(), Some(committed));
    drop(db);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn private_chat_outbox_persists_filters_and_marks_delivered_idempotently() {
    let dir = temp_dir();
    let path = dir.join("prontera.db");
    let db = open(&path).await;
    let chat = PrivateChatStore::new(Arc::new(db.clone()));
    let now = 1_800_000_000;
    chat.add("m2".into(), 1, 2, vec![4, 5], now - 1)
        .await
        .unwrap();
    chat.add("m1".into(), 1, 2, vec![2, 3], now - 2)
        .await
        .unwrap();
    chat.add("other".into(), 3, 2, vec![6], now - 1)
        .await
        .unwrap();
    chat.add("reverse".into(), 2, 1, vec![7], now - 1)
        .await
        .unwrap();
    chat.add("m1".into(), 1, 2, vec![2, 3], now - 2)
        .await
        .unwrap();
    assert!(matches!(
        chat.add("m1".into(), 1, 2, vec![99], now - 2).await,
        Err(DbError::Rejected)
    ));
    assert_eq!(
        chat.undelivered(2, 1, now).await.unwrap(),
        vec![("m1".into(), vec![2, 3]), ("m2".into(), vec![4, 5])]
    );
    assert_eq!(chat.undelivered_count(2, 1, now).await.unwrap(), 2);
    assert_eq!(
        chat.undelivered_page(2, 1, now, 1).await.unwrap(),
        vec![("m1".into(), vec![2, 3])]
    );
    chat.mark_delivered(2, "m1").await.unwrap();
    chat.mark_delivered(2, "m1").await.unwrap();
    chat.mark_delivered(99, "m2").await.unwrap();
    assert_eq!(
        chat.undelivered(2, 1, now).await.unwrap(),
        vec![("m2".into(), vec![4, 5])]
    );
    drop(db);

    let db = open(&path).await;
    let chat = PrivateChatStore::new(Arc::new(db.clone()));
    assert_eq!(
        chat.undelivered(2, 1, now).await.unwrap(),
        vec![("m2".into(), vec![4, 5])]
    );
    chat.delete_conversation(2, 1).await.unwrap();
    assert!(chat.undelivered(2, 1, now).await.unwrap().is_empty());
    assert!(chat.undelivered(1, 2, now).await.unwrap().is_empty());
    assert_eq!(chat.undelivered(2, 3, now).await.unwrap().len(), 1);
    drop(db);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn private_chat_expiry_boundary_and_invalid_inputs_fail_closed() {
    let dir = temp_dir();
    let db = open(&dir.join("prontera.db")).await;
    let chat = PrivateChatStore::new(Arc::new(db.clone()));
    let now = 1_800_000_000;
    let cutoff = now - PRIVATE_CHAT_RETENTION_SECONDS;
    chat.add("expired".into(), 1, 2, vec![1], cutoff - 1)
        .await
        .unwrap();
    chat.add("boundary".into(), 1, 2, vec![2], cutoff)
        .await
        .unwrap();
    assert_eq!(
        chat.undelivered(2, 1, now).await.unwrap(),
        vec![("boundary".into(), vec![2])]
    );
    chat.purge_expired(now).await.unwrap();
    chat.purge_expired(now).await.unwrap();
    assert_eq!(
        chat.undelivered(2, 1, now).await.unwrap(),
        vec![("boundary".into(), vec![2])]
    );
    for (id, sender, recipient, payload, sent) in [
        (String::new(), 1, 2, vec![1], now),
        ("x".into(), 0, 2, vec![1], now),
        ("x".into(), 1, 1, vec![1], now),
        ("x".into(), 1, 2, Vec::new(), now),
        ("x".into(), 1, 2, vec![1], -1),
        (
            "x".into(),
            1,
            2,
            vec![1; super::MAX_PRIVATE_CHAT_PAYLOAD + 1],
            now,
        ),
    ] {
        assert!(matches!(
            chat.add(id, sender, recipient, payload, sent).await,
            Err(DbError::Rejected)
        ));
    }
    drop(db);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn v20_upgrade_creates_private_chat_without_touching_existing_rows() {
    let dir = temp_dir();
    let path = dir.join("prontera.db");
    let db = open(&path).await;
    db.write(|conn| {
        conn.execute_batch(
            "INSERT INTO account(name, password_hash, salt, created_utc)
             VALUES('legacy', X'01', X'02', '2026-01-01');
             INSERT INTO role(id, account, area, name, sex, career, create_time,
                              last_login_time, scene_entry, pos_x, pos_y, pos_z)
             VALUES(100000007, 'legacy', 1, 'Legacy', 1, 1000, 1, 1, 10111, 1, 2, 3);
             DROP TABLE private_chat;
             PRAGMA user_version = 20;",
        )?;
        Ok(())
    })
    .await
    .unwrap();
    drop(db);

    let db = open(&path).await;
    let snapshot = db
        .read(|conn| {
            let version: i32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
            let role: String =
                conn.query_row("SELECT name FROM role WHERE id = 100000007", [], |row| {
                    row.get(0)
                })?;
            let columns: i32 = conn.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('private_chat')",
                [],
                |row| row.get(0),
            )?;
            Ok((version, role, columns))
        })
        .await
        .unwrap();
    assert_eq!(snapshot, (crate::SCHEMA_VERSION, "Legacy".into(), 6));
    drop(db);
    let _ = std::fs::remove_dir_all(dir);
}

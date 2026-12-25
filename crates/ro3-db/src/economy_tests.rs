use std::sync::Arc;

use rusqlite::Connection;

use crate::roles::{NewRole, RoleStore, Spawn};
use crate::{
    append_economy_receipt, append_economy_receipt_in, Db, DbConfig, DbError, EconomyAppend,
    EconomyCommit, SCHEMA_VERSION,
};

static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn temp_dir() -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let seq = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "ro3db-economy-{}-{nanos}-{seq}",
        std::process::id()
    ))
}

fn commit(operation_id: &str, source_key: &str) -> EconomyCommit {
    EconomyCommit {
        operation_id: operation_id.into(),
        actor_account: "actor".into(),
        actor_role: 42,
        command_kind: "cd13a/shop-currency-redemption".into(),
        request_fingerprint: format!("request-{operation_id}"),
        source_key: source_key.into(),
        intent_hash: format!("intent-{operation_id}"),
        intent_payload: b"{\"itemId\":1001,\"count\":1}".to_vec(),
        outcome: b"{\"result\":0}".to_vec(),
        child_receipts: Vec::new(),
        before_revisions: "[]".into(),
        after_revisions: "[\"currency:1:9\"]".into(),
        leg_count: 1,
        effective_utc_ms: 1_700_000_000_123,
    }
}

async fn counts(db: &Db) -> (i64, i64, i64) {
    db.read(|conn| {
        Ok(conn.query_row(
            "SELECT (SELECT COUNT(*) FROM operation_receipt),
                    (SELECT COUNT(*) FROM operation_source),
                    (SELECT next_sequence FROM economy_meta WHERE singleton=1)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?)
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn migrations_v16_to_v17_create_economy_core_tables_and_are_idempotent() {
    let dir = temp_dir();
    let path = dir.join("prontera.db");
    let db = Db::open(DbConfig::new(&path)).unwrap();
    let (version, realm, columns, indexes) = db
        .read(|conn| {
            let version: i32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
            let realm: (String, i64, i64) = conn.query_row(
                "SELECT realm_id,next_sequence,retained_floor FROM economy_meta",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            let mut columns = Vec::new();
            for table in ["economy_meta", "operation_receipt", "operation_source"] {
                let mut stmt = conn.prepare(&format!(
                    "SELECT name,\"notnull\",pk FROM pragma_table_info('{table}') ORDER BY cid"
                ))?;
                let rows = stmt
                    .query_map([], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, i32>(1)?, row.get::<_, i32>(2)?))
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                columns.push((table, rows));
            }
            let source_index: i32 = conn.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='operation_source_key'",
                [],
                |row| row.get(0),
            )?;
            let receipt_indexes: i32 = conn.query_row(
                "SELECT COUNT(*) FROM pragma_index_list('operation_receipt') WHERE \"unique\"=1",
                [],
                |row| row.get(0),
            )?;
            Ok((version, realm, columns, (source_index, receipt_indexes)))
        })
        .await
        .unwrap();
    assert_eq!(version, SCHEMA_VERSION);
    assert_eq!(realm.1, 0);
    assert_eq!(realm.2, 0);
    assert!(!realm.0.is_empty());
    assert_eq!(
        columns,
        vec![
            (
                "economy_meta",
                vec![
                    ("singleton".into(), 0, 1),
                    ("realm_id".into(), 1, 0),
                    ("next_sequence".into(), 1, 0),
                    ("retained_floor".into(), 1, 0),
                ],
            ),
            (
                "operation_receipt",
                vec![
                    ("operation_id".into(), 0, 1),
                    ("realm_id".into(), 1, 0),
                    ("commit_seq".into(), 1, 0),
                    ("actor_account".into(), 1, 0),
                    ("actor_role".into(), 1, 0),
                    ("command_kind".into(), 1, 0),
                    ("request_fingerprint".into(), 1, 0),
                    ("intent_hash".into(), 1, 0),
                    ("intent_payload".into(), 1, 0),
                    ("source_key".into(), 1, 0),
                    ("recorded_utc_ms".into(), 1, 0),
                    ("effective_utc_ms".into(), 1, 0),
                    ("outcome".into(), 1, 0),
                    ("child_receipts".into(), 1, 0),
                    ("before_revisions".into(), 1, 0),
                    ("after_revisions".into(), 1, 0),
                    ("leg_count".into(), 1, 0),
                ],
            ),
            (
                "operation_source",
                vec![
                    ("realm_id".into(), 1, 1),
                    ("source_key".into(), 1, 2),
                    ("operation_id".into(), 1, 0),
                ],
            ),
        ]
    );
    // SQLite reports the implicit PRIMARY KEY index plus the explicit UNIQUE
    // constraints on commit_seq and source_key.
    assert_eq!(indexes, (1, 3));
    let fk: i32 = db
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM pragma_foreign_key_list('operation_source')",
                [],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(fk, 1);
    drop(db);

    // Reopening a v17 database and replaying the v16 migration must preserve identity.
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("PRAGMA user_version=16").unwrap();
    }
    let db = Db::open(DbConfig::new(&path)).unwrap();
    let reopened: (String, i64) = db
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT realm_id,next_sequence FROM economy_meta WHERE singleton=1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(reopened, (realm.0, 0));
    drop(db);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn v16_upgrade_preserves_role_friend_and_mailbox_data() {
    let dir = temp_dir();
    let path = dir.join("prontera.db");
    let db = Db::open(DbConfig::new(&path)).unwrap();
    drop(db);
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "INSERT INTO account(name,password_hash,salt,created_utc)
             VALUES('legacy',X'01',X'02','2026-01-01');
             INSERT INTO role(id,account,area,name,sex,career,create_time,last_login_time,
                               scene_entry,pos_x,pos_y,pos_z)
             VALUES(100000007,'legacy',1,'Legacy',1,1000,1,1,10111,1,2,3);
             INSERT INTO friend_link(owner,other,since,intimacy) VALUES(100000007,100000008,10,20);
             INSERT INTO friend_application(target,applicant,created) VALUES(100000008,100000007,11);
             INSERT INTO mailbox(role_id,payload) VALUES(100000007,X'010203');
             PRAGMA user_version=16;",
        )
        .unwrap();
    }
    let db = Db::open(DbConfig::new(&path)).unwrap();
    let snapshot = db
        .read(|conn| {
            let version: i32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
            let role: (String, i32) =
                conn.query_row("SELECT name,area FROM role WHERE id=100000007", [], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })?;
            let friend: (i64, i64, i64) = conn.query_row(
                "SELECT other,since,intimacy FROM friend_link WHERE owner=100000007",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            let application: (i64, i64) = conn.query_row(
                "SELECT applicant,created FROM friend_application WHERE target=100000008",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            let mailbox: Vec<u8> = conn.query_row(
                "SELECT payload FROM mailbox WHERE role_id=100000007",
                [],
                |row| row.get(0),
            )?;
            let mut stmt = conn.prepare("PRAGMA foreign_key_check")?;
            let broken = stmt.query_map([], |_| Ok(()))?.count();
            Ok((version, role, friend, application, mailbox, broken))
        })
        .await
        .unwrap();
    assert_eq!(
        snapshot,
        (
            SCHEMA_VERSION,
            ("Legacy".into(), 1),
            (100000008, 10, 20),
            (100000007, 11),
            vec![1, 2, 3],
            0
        )
    );
    drop(db);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn economy_append_commits_receipt_source_and_advances_sequence() {
    let dir = temp_dir();
    let db = Db::open(DbConfig::new(dir.join("prontera.db"))).unwrap();
    let first = commit("op-1", "source-1");
    let appended = append_economy_receipt(&db, first.clone()).await.unwrap();
    let receipt = match appended {
        EconomyAppend::Committed(receipt) => receipt,
        other => panic!("expected commit, got {other:?}"),
    };
    assert_eq!(receipt.commit_seq, 1);
    assert_eq!(receipt.actor_account, first.actor_account);
    assert_eq!(receipt.intent_payload, first.intent_payload);
    assert!(receipt.recorded_utc_ms > 0);
    assert_eq!(receipt.effective_utc_ms, first.effective_utc_ms);
    let persisted = db
        .read(|conn| {
            let stored: crate::EconomyReceipt = conn.query_row(
                "SELECT operation_id,realm_id,commit_seq,actor_account,actor_role,command_kind,
                        request_fingerprint,intent_hash,intent_payload,source_key,recorded_utc_ms,
                        effective_utc_ms,outcome,child_receipts,before_revisions,after_revisions,leg_count
                 FROM operation_receipt WHERE operation_id='op-1'",
                [],
                |row| {
                    Ok(crate::EconomyReceipt {
                        operation_id: row.get(0)?,
                        realm_id: row.get(1)?,
                        commit_seq: row.get(2)?,
                        actor_account: row.get(3)?,
                        actor_role: row.get(4)?,
                        command_kind: row.get(5)?,
                        request_fingerprint: row.get(6)?,
                        intent_hash: row.get(7)?,
                        intent_payload: row.get(8)?,
                        source_key: row.get(9)?,
                        recorded_utc_ms: row.get(10)?,
                        effective_utc_ms: row.get(11)?,
                        outcome: row.get(12)?,
                        child_receipts: row.get(13)?,
                        before_revisions: row.get(14)?,
                        after_revisions: row.get(15)?,
                        leg_count: row.get(16)?,
                    })
                },
            )?;
            let source: (String, String, String) = conn.query_row(
                "SELECT realm_id,source_key,operation_id FROM operation_source WHERE operation_id='op-1'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            Ok((stored, source))
        })
        .await
        .unwrap();
    assert_eq!(persisted.0, receipt);
    assert_eq!(
        persisted.1,
        (receipt.realm_id, first.source_key, first.operation_id)
    );
    let second = append_economy_receipt(&db, commit("op-2", "source-2"))
        .await
        .unwrap();
    assert!(matches!(second, EconomyAppend::Committed(ref r) if r.commit_seq == 2));
    assert_eq!(counts(&db).await, (2, 2, 2));
    drop(db);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn economy_retry_same_operation_returns_stored_outcome_without_second_write() {
    let dir = temp_dir();
    let db = Db::open(DbConfig::new(dir.join("prontera.db"))).unwrap();
    let first = append_economy_receipt(&db, commit("same", "same-source"))
        .await
        .unwrap();
    let retry = append_economy_receipt(&db, commit("same", "same-source"))
        .await
        .unwrap();
    match (first, retry) {
        (EconomyAppend::Committed(a), EconomyAppend::Replay(b)) => assert_eq!(a, b),
        other => panic!("unexpected append results: {other:?}"),
    }
    assert_eq!(counts(&db).await, (1, 1, 1));
    drop(db);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn economy_concurrent_same_source_retries_commit_once() {
    let dir = temp_dir();
    let db = Arc::new(Db::open(DbConfig::new(dir.join("prontera.db"))).unwrap());
    let a = db.clone();
    let b = db.clone();
    let (left, right) = tokio::join!(
        async move { append_economy_receipt(&a, commit("concurrent", "shared-source")).await },
        async move { append_economy_receipt(&b, commit("concurrent", "shared-source")).await }
    );
    let left = left.unwrap();
    let right = right.unwrap();
    let receipt = match (left, right) {
        (EconomyAppend::Committed(a), EconomyAppend::Replay(b))
        | (EconomyAppend::Replay(a), EconomyAppend::Committed(b)) => {
            assert_eq!(a, b);
            b
        }
        other => panic!("unexpected concurrent results: {other:?}"),
    };
    assert_eq!(receipt.commit_seq, 1);
    assert_eq!(counts(&db).await, (1, 1, 1));
    drop(db);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn economy_conflicting_operation_id_or_source_key_rolls_back() {
    let dir = temp_dir();
    let db = Db::open(DbConfig::new(dir.join("prontera.db"))).unwrap();
    append_economy_receipt(&db, commit("original", "source-a"))
        .await
        .unwrap();
    let mut variants = Vec::new();
    let mut changed = commit("original", "source-a");
    changed.request_fingerprint = "different".into();
    variants.push(changed);
    let mut changed = commit("original", "source-a");
    changed.intent_payload.push(0);
    variants.push(changed);
    let mut changed = commit("original", "source-a");
    changed.outcome.push(0);
    variants.push(changed);
    variants.push(commit("original", "different-source"));
    variants.push(commit("different-operation", "source-a"));
    for variant in variants {
        let error = append_economy_receipt(&db, variant).await.unwrap_err();
        assert!(matches!(error, DbError::EconomyConflict(_)), "{error:?}");
        assert_eq!(counts(&db).await, (1, 1, 1));
    }
    drop(db);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn economy_append_rolls_back_with_bag_and_currency_on_trigger_failure() {
    let dir = temp_dir();
    let db = Arc::new(Db::open(DbConfig::new(dir.join("prontera.db"))).unwrap());
    let store = RoleStore::new(db.clone(), 6);
    let role = store
        .create(NewRole {
            account: "shopper",
            area: 1,
            name: "Shopper",
            sex: 1,
            career: 1000,
            hair: 0,
            spawn: Spawn::default(),
        })
        .await
        .unwrap();
    let item = crate::ItemRow {
        guid: 1,
        entry: 501,
        stack: 1,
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
        .save_purchase(role.id, vec![item.clone()], vec![(1, 50)], Vec::new())
        .await
        .unwrap();
    db.write(|conn| {
        conn.execute_batch(
            "CREATE TRIGGER fail_receipt BEFORE INSERT ON operation_receipt
             WHEN NEW.operation_id='rollback'
             BEGIN SELECT RAISE(ABORT, 'receipt rollback test'); END;",
        )?;
        Ok(())
    })
    .await
    .unwrap();

    let mut failed = commit("rollback", "rollback-source");
    failed.actor_account = role.account.clone();
    failed.actor_role = role.id;
    let failed_for_write = failed.clone();
    let error = db
        .write(move |conn| {
            conn.execute(
                "UPDATE item SET stack=stack+3 WHERE role_id=?1 AND guid=1",
                [role.id],
            )?;
            conn.execute(
                "UPDATE currency SET amount=amount-10 WHERE role_id=?1 AND entry=1",
                [role.id],
            )?;
            append_economy_receipt_in(conn, &failed_for_write)?;
            Ok(())
        })
        .await
        .unwrap_err();
    assert!(matches!(error, DbError::Sqlite(_)), "{error:?}");
    assert_eq!(store.load_items(role.id).await.unwrap(), vec![item]);
    assert_eq!(store.load_currency(role.id).await.unwrap(), vec![(1, 50)]);
    assert_eq!(counts(&db).await, (0, 0, 0));

    db.write(|conn| {
        conn.execute_batch("DROP TRIGGER fail_receipt;")?;
        Ok(())
    })
    .await
    .unwrap();
    let retried = db
        .write(move |conn| {
            conn.execute(
                "UPDATE item SET stack=stack+3 WHERE role_id=?1 AND guid=1",
                [role.id],
            )?;
            conn.execute(
                "UPDATE currency SET amount=amount-10 WHERE role_id=?1 AND entry=1",
                [role.id],
            )?;
            append_economy_receipt_in(conn, &failed)
        })
        .await
        .unwrap();
    assert!(matches!(retried, EconomyAppend::Committed(ref r) if r.commit_seq == 1));
    assert_eq!(store.load_items(role.id).await.unwrap()[0].stack, 4);
    assert_eq!(store.load_currency(role.id).await.unwrap(), vec![(1, 40)]);
    assert_eq!(counts(&db).await, (1, 1, 1));
    drop(db);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn economy_receipt_insert_failure_rolls_back_meta_and_source() {
    let dir = temp_dir();
    let db = Db::open(DbConfig::new(dir.join("prontera.db"))).unwrap();
    let mut invalid = commit("invalid", "invalid-source");
    invalid.command_kind = "npc-shop-buy".into();
    invalid.leg_count = 0;
    let error = append_economy_receipt(&db, invalid).await.unwrap_err();
    assert!(matches!(error, DbError::Sqlite(_)), "{error:?}");
    assert_eq!(counts(&db).await, (0, 0, 0));
    let valid = append_economy_receipt(&db, commit("valid", "valid-source"))
        .await
        .unwrap();
    assert!(matches!(valid, EconomyAppend::Committed(ref r) if r.commit_seq == 1));
    assert_eq!(counts(&db).await, (1, 1, 1));
    drop(db);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn economy_replay_rejects_corrupt_source_claim() {
    let dir = temp_dir();
    let db = Db::open(DbConfig::new(dir.join("prontera.db"))).unwrap();
    append_economy_receipt(&db, commit("corrupt", "corrupt-source"))
        .await
        .unwrap();
    db.write(|conn| {
        conn.execute(
            "DELETE FROM operation_source WHERE operation_id='corrupt'",
            [],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let error = append_economy_receipt(&db, commit("corrupt", "corrupt-source"))
        .await
        .unwrap_err();
    assert!(matches!(error, DbError::EconomyConflict(_)), "{error:?}");
    assert_eq!(counts(&db).await, (1, 0, 1));
    drop(db);
    let _ = std::fs::remove_dir_all(dir);
}

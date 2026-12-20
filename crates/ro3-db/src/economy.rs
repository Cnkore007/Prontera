//! Durable, idempotent economy receipt storage.
//!
//! This module implements only the upstream core receipt tables. Asset legs,
//! retention, expiry, and protocol handling are deliberately outside this slice.

use std::time::{SystemTime, UNIX_EPOCH};

use std::ops::Deref;

use rusqlite::Connection;

// `Db::write` exposes an immutable connection while the writer transaction is
// active. This guard provides the same rollback-on-drop semantics as rusqlite's
// savepoint without requiring a mutable reference.
struct Savepoint<'a> {
    conn: &'a Connection,
}

impl<'a> Savepoint<'a> {
    fn new(conn: &'a Connection) -> Result<Self, DbError> {
        conn.execute_batch("SAVEPOINT economy_append;")?;
        Ok(Self { conn })
    }

    fn release(self) -> Result<(), DbError> {
        self.conn
            .execute_batch("RELEASE SAVEPOINT economy_append;")?;
        std::mem::forget(self);
        Ok(())
    }
}

impl Deref for Savepoint<'_> {
    type Target = Connection;

    fn deref(&self) -> &Self::Target {
        self.conn
    }
}

impl Drop for Savepoint<'_> {
    fn drop(&mut self) {
        let _ = self.conn.execute_batch(
            "ROLLBACK TO SAVEPOINT economy_append; RELEASE SAVEPOINT economy_append;",
        );
    }
}

use crate::{Db, DbError};

/// Semantic outcome supplied by a future World caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EconomyCommit {
    pub operation_id: String,
    pub actor_account: String,
    pub actor_role: i64,
    pub command_kind: String,
    pub request_fingerprint: String,
    pub source_key: String,
    pub intent_hash: String,
    pub intent_payload: Vec<u8>,
    pub outcome: Vec<u8>,
    pub child_receipts: Vec<u8>,
    pub before_revisions: String,
    pub after_revisions: String,
    pub leg_count: i64,
    pub effective_utc_ms: i64,
}

/// A receipt exactly as persisted in `operation_receipt`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EconomyReceipt {
    pub operation_id: String,
    pub realm_id: String,
    pub commit_seq: i64,
    pub actor_account: String,
    pub actor_role: i64,
    pub command_kind: String,
    pub request_fingerprint: String,
    pub intent_hash: String,
    pub intent_payload: Vec<u8>,
    pub source_key: String,
    pub recorded_utc_ms: i64,
    pub effective_utc_ms: i64,
    pub outcome: Vec<u8>,
    pub child_receipts: Vec<u8>,
    pub before_revisions: String,
    pub after_revisions: String,
    pub leg_count: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EconomyAppend {
    Committed(EconomyReceipt),
    Replay(EconomyReceipt),
}

/// Appends a receipt in the caller's writer transaction.
///
/// `Db::write` resolves only after its group transaction commits. The savepoint
/// makes conflict checks, sequence allocation, receipt insertion, and source claim
/// atomic with any asset changes performed by the same caller closure.
pub async fn append_economy_receipt(
    db: &Db,
    commit: EconomyCommit,
) -> Result<EconomyAppend, DbError> {
    db.write(move |conn| append_economy_receipt_in(conn, &commit))
        .await
}

/// Appends a receipt inside an existing `Db::write` transaction.
///
/// Callers that also mutate assets must use this function from the same writer
/// closure so the asset changes, sequence allocation, receipt, and source claim
/// commit or roll back together.
pub fn append_economy_receipt_in(
    conn: &Connection,
    commit: &EconomyCommit,
) -> Result<EconomyAppend, DbError> {
    let savepoint = Savepoint::new(conn)?;

    let existing = select_receipt(&savepoint, &commit.operation_id)?;
    let source_operation: Option<String> = savepoint
        .query_row(
            "SELECT operation_id FROM operation_source WHERE source_key=?1",
            [&commit.source_key],
            |row| row.get(0),
        )
        .or_else(|error| match error {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(other),
        })?;

    match (existing, source_operation) {
        (Some(receipt), Some(source_operation)) if source_operation == receipt.operation_id => {
            if !same_semantics(&receipt, commit) {
                return Err(DbError::EconomyConflict(format!(
                    "operation {} is already bound to different semantics",
                    commit.operation_id
                )));
            }
            savepoint.release()?;
            return Ok(EconomyAppend::Replay(receipt));
        }
        (Some(_), None) => {
            return Err(DbError::EconomyConflict(format!(
                "receipt {} has no matching operation_source claim",
                commit.operation_id
            )));
        }
        (None, Some(source_operation)) => {
            return Err(DbError::EconomyConflict(format!(
                "source {} is already claimed by operation {}",
                commit.source_key, source_operation
            )));
        }
        (None, None) => {}
        (Some(receipt), Some(source_operation)) => {
            return Err(DbError::EconomyConflict(format!(
                "receipt {} conflicts with source claim {}",
                receipt.operation_id, source_operation
            )));
        }
    }

    let realm_id: String = savepoint
        .query_row(
            "SELECT realm_id FROM economy_meta WHERE singleton=1",
            [],
            |row| row.get(0),
        )
        .map_err(|error| match error {
            rusqlite::Error::QueryReturnedNoRows => {
                DbError::EconomyConflict("missing economy_meta singleton".into())
            }
            other => other.into(),
        })?;
    let commit_seq: i64 = savepoint
        .query_row(
            "UPDATE economy_meta SET next_sequence=next_sequence+1
         WHERE singleton=1 RETURNING next_sequence",
            [],
            |row| row.get(0),
        )
        .map_err(|error| match error {
            rusqlite::Error::QueryReturnedNoRows => {
                DbError::EconomyConflict("missing economy_meta singleton".into())
            }
            other => other.into(),
        })?;
    let recorded_utc_ms = now_utc_ms();

    savepoint.execute(
        "INSERT INTO operation_receipt(
            operation_id,realm_id,commit_seq,actor_account,actor_role,command_kind,
            request_fingerprint,intent_hash,intent_payload,source_key,recorded_utc_ms,
            effective_utc_ms,outcome,child_receipts,before_revisions,after_revisions,leg_count
         ) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)",
        rusqlite::params![
            commit.operation_id,
            realm_id,
            commit_seq,
            commit.actor_account,
            commit.actor_role,
            commit.command_kind,
            commit.request_fingerprint,
            commit.intent_hash,
            commit.intent_payload,
            commit.source_key,
            recorded_utc_ms,
            commit.effective_utc_ms,
            commit.outcome,
            commit.child_receipts,
            commit.before_revisions,
            commit.after_revisions,
            commit.leg_count,
        ],
    )?;
    savepoint.execute(
        "INSERT INTO operation_source(realm_id,source_key,operation_id) VALUES(?1,?2,?3)",
        rusqlite::params![realm_id, commit.source_key, commit.operation_id],
    )?;

    let receipt = EconomyReceipt {
        operation_id: commit.operation_id.clone(),
        realm_id,
        commit_seq,
        actor_account: commit.actor_account.clone(),
        actor_role: commit.actor_role,
        command_kind: commit.command_kind.clone(),
        request_fingerprint: commit.request_fingerprint.clone(),
        intent_hash: commit.intent_hash.clone(),
        intent_payload: commit.intent_payload.clone(),
        source_key: commit.source_key.clone(),
        recorded_utc_ms,
        effective_utc_ms: commit.effective_utc_ms,
        outcome: commit.outcome.clone(),
        child_receipts: commit.child_receipts.clone(),
        before_revisions: commit.before_revisions.clone(),
        after_revisions: commit.after_revisions.clone(),
        leg_count: commit.leg_count,
    };
    savepoint.release()?;
    Ok(EconomyAppend::Committed(receipt))
}

fn select_receipt(
    conn: &rusqlite::Connection,
    operation_id: &str,
) -> Result<Option<EconomyReceipt>, DbError> {
    let result = conn.query_row(
        "SELECT operation_id,realm_id,commit_seq,actor_account,actor_role,command_kind,
                request_fingerprint,intent_hash,intent_payload,source_key,recorded_utc_ms,
                effective_utc_ms,outcome,child_receipts,before_revisions,after_revisions,leg_count
         FROM operation_receipt WHERE operation_id=?1",
        [operation_id],
        |row| {
            Ok(EconomyReceipt {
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
    );
    match result {
        Ok(receipt) => Ok(Some(receipt)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn same_semantics(receipt: &EconomyReceipt, commit: &EconomyCommit) -> bool {
    receipt.actor_account == commit.actor_account
        && receipt.actor_role == commit.actor_role
        && receipt.command_kind == commit.command_kind
        && receipt.request_fingerprint == commit.request_fingerprint
        && receipt.source_key == commit.source_key
        && receipt.intent_hash == commit.intent_hash
        && receipt.intent_payload == commit.intent_payload
        && receipt.outcome == commit.outcome
        && receipt.child_receipts == commit.child_receipts
        && receipt.before_revisions == commit.before_revisions
        && receipt.after_revisions == commit.after_revisions
        && receipt.leg_count == commit.leg_count
        && receipt.effective_utc_ms == commit.effective_utc_ms
}

fn now_utc_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock before unix epoch")
        .as_millis() as i64
}

//! Durable friend relations and opaque per-role mailbox payloads.
//!
//! Friend writes keep both directions and pending applications in one SQLite
//! transaction. Mailbox mutations run their read-modify-write cycle through the
//! single database writer, so concurrent callers cannot lose updates.

use std::sync::Arc;

use crate::{Db, DbError};

/// Storage for bidirectional friend links and directional friend applications.
#[derive(Clone)]
pub struct FriendStore {
    db: Arc<Db>,
}

impl FriendStore {
    pub fn new(db: Arc<Db>) -> Self {
        Self { db }
    }

    /// Creates or refreshes the application from `applicant` to `target`.
    pub async fn apply(&self, target: i64, applicant: i64, created: i64) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO friend_application(target, applicant, created) VALUES(?1, ?2, ?3) \
                     ON CONFLICT(target, applicant) DO UPDATE SET created = excluded.created",
                    (target, applicant, created),
                )?;
                Ok(())
            })
            .await
    }

    /// Removes one directional application. Removing a missing row is a no-op.
    pub async fn remove_application(&self, target: i64, applicant: i64) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                conn.execute(
                    "DELETE FROM friend_application WHERE target = ?1 AND applicant = ?2",
                    (target, applicant),
                )?;
                Ok(())
            })
            .await
    }

    /// Lists applicants for `target` in ascending creation-time order.
    pub async fn applicants(&self, target: i64) -> Result<Vec<i64>, DbError> {
        self.db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT applicant FROM friend_application WHERE target = ?1 ORDER BY created",
                )?;
                let rows = statement.query_map([target], |row| row.get(0))?;
                let mut applicants = Vec::new();
                for applicant in rows {
                    applicants.push(applicant?);
                }
                Ok(applicants)
            })
            .await
    }

    pub async fn has_applied(&self, target: i64, applicant: i64) -> Result<bool, DbError> {
        self.db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM friend_application \
                     WHERE target = ?1 AND applicant = ?2)",
                    (target, applicant),
                    |row| row.get(0),
                )?)
            })
            .await
    }

    /// Links two roles in both directions and clears both pending applications.
    /// Existing links keep their original `since` value.
    pub async fn link(&self, a: i64, b: i64, since: i64) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                conn.execute(
                    "INSERT OR IGNORE INTO friend_link(owner, other, since) VALUES(?1, ?2, ?3)",
                    (a, b, since),
                )?;
                conn.execute(
                    "INSERT OR IGNORE INTO friend_link(owner, other, since) VALUES(?1, ?2, ?3)",
                    (b, a, since),
                )?;
                conn.execute(
                    "DELETE FROM friend_application WHERE target = ?1 AND applicant = ?2",
                    (a, b),
                )?;
                conn.execute(
                    "DELETE FROM friend_application WHERE target = ?1 AND applicant = ?2",
                    (b, a),
                )?;
                Ok(())
            })
            .await
    }

    /// Removes both directions of a friend link. Missing links are a no-op.
    pub async fn unlink(&self, a: i64, b: i64) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                conn.execute(
                    "DELETE FROM friend_link WHERE owner = ?1 AND other = ?2",
                    (a, b),
                )?;
                conn.execute(
                    "DELETE FROM friend_link WHERE owner = ?1 AND other = ?2",
                    (b, a),
                )?;
                Ok(())
            })
            .await
    }

    /// Lists a role's friends in ascending link-time order.
    pub async fn friends(&self, owner: i64) -> Result<Vec<i64>, DbError> {
        self.db
            .read(move |conn| {
                let mut statement =
                    conn.prepare("SELECT other FROM friend_link WHERE owner = ?1 ORDER BY since")?;
                let rows = statement.query_map([owner], |row| row.get(0))?;
                let mut friends = Vec::new();
                for friend in rows {
                    friends.push(friend?);
                }
                Ok(friends)
            })
            .await
    }

    pub async fn are_friends(&self, a: i64, b: i64) -> Result<bool, DbError> {
        self.db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM friend_link WHERE owner = ?1 AND other = ?2)",
                    (a, b),
                    |row| row.get(0),
                )?)
            })
            .await
    }
}

/// Storage for one opaque mailbox payload per role. The payload is intentionally
/// not parsed here; protocol types remain above `ro3-db`.
#[derive(Clone)]
pub struct MailboxStore {
    db: Arc<Db>,
}

impl MailboxStore {
    pub fn new(db: Arc<Db>) -> Self {
        Self { db }
    }

    pub async fn load(&self, role_id: i64) -> Result<Option<Vec<u8>>, DbError> {
        self.db
            .read(move |conn| {
                match conn.query_row(
                    "SELECT payload FROM mailbox WHERE role_id = ?1",
                    [role_id],
                    |row| row.get::<_, Vec<u8>>(0),
                ) {
                    Ok(payload) => Ok(Some(payload)),
                    Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
                    Err(error) => Err(error.into()),
                }
            })
            .await
    }

    /// Atomically loads, mutates and persists a role's mailbox payload.
    ///
    /// The closure receives the previously committed bytes, or `None` for a new
    /// mailbox. The returned bytes become the new committed payload. All work is
    /// performed in one writer transaction, serializing concurrent mutations.
    pub async fn mutate<F>(&self, role_id: i64, f: F) -> Result<Vec<u8>, DbError>
    where
        F: FnOnce(Option<Vec<u8>>) -> Result<Vec<u8>, DbError> + Send + 'static,
    {
        self.mutate_with(role_id, move |previous| {
            let next = f(previous)?;
            Ok((next, ()))
        })
        .await
        .map(|(payload, ())| payload)
    }

    /// Atomically loads, mutates and persists a role's mailbox payload, returning
    /// an operation result produced in the same writer transaction.
    pub async fn mutate_with<T, F>(&self, role_id: i64, f: F) -> Result<(Vec<u8>, T), DbError>
    where
        T: Send + 'static,
        F: FnOnce(Option<Vec<u8>>) -> Result<(Vec<u8>, T), DbError> + Send + 'static,
    {
        self.db
            .write(move |conn| {
                let previous = match conn.query_row(
                    "SELECT payload FROM mailbox WHERE role_id = ?1",
                    [role_id],
                    |row| row.get::<_, Vec<u8>>(0),
                ) {
                    Ok(payload) => Some(payload),
                    Err(rusqlite::Error::QueryReturnedNoRows) => None,
                    Err(error) => return Err(error.into()),
                };
                let (next, result) = f(previous)?;
                conn.execute(
                    "INSERT INTO mailbox(role_id, payload) VALUES(?1, ?2) \
                     ON CONFLICT(role_id) DO UPDATE SET payload = excluded.payload",
                    (role_id, next.as_slice()),
                )?;
                Ok((next, result))
            })
            .await
    }
}

/// Retention for undelivered private messages. Delivered rows remain until the
/// next expiry purge so reconnect/history handling stays idempotent.
pub const PRIVATE_CHAT_RETENTION_SECONDS: i64 = 7 * 24 * 60 * 60;
const MAX_PRIVATE_CHAT_PAYLOAD: usize = 64 * 1024;

/// Durable outbox for private messages whose recipient was offline.
#[derive(Clone)]
pub struct PrivateChatStore {
    db: Arc<Db>,
}

impl PrivateChatStore {
    pub fn new(db: Arc<Db>) -> Self {
        Self { db }
    }

    /// Persists one opaque protobuf before the sender receives an acknowledgement.
    /// Reusing a message id is idempotent and never resets a delivered row.
    pub async fn add(
        &self,
        message_id: String,
        sender_id: i64,
        recipient_id: i64,
        payload: Vec<u8>,
        send_time: i64,
    ) -> Result<(), DbError> {
        if message_id.is_empty()
            || message_id.len() > 128
            || sender_id <= 0
            || recipient_id <= 0
            || sender_id == recipient_id
            || payload.is_empty()
            || payload.len() > MAX_PRIVATE_CHAT_PAYLOAD
            || send_time < 0
        {
            return Err(DbError::Rejected);
        }
        self.db
            .write(move |conn| {
                let inserted = conn.execute(
                    "INSERT INTO private_chat(
                        message_id, sender_id, recipient_id, payload, send_time, delivered
                     ) VALUES(?1, ?2, ?3, ?4, ?5, 0)
                     ON CONFLICT(message_id) DO NOTHING",
                    (
                        &message_id,
                        sender_id,
                        recipient_id,
                        payload.as_slice(),
                        send_time,
                    ),
                )?;
                if inserted == 0 {
                    let existing: (i64, i64, Vec<u8>, i64) = conn.query_row(
                        "SELECT sender_id, recipient_id, payload, send_time
                         FROM private_chat WHERE message_id = ?1",
                        [&message_id],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                    )?;
                    if existing != (sender_id, recipient_id, payload, send_time) {
                        return Err(DbError::Rejected);
                    }
                }
                Ok(())
            })
            .await
    }

    /// Returns unexpired, undelivered messages from one sender in send order.
    pub async fn undelivered(
        &self,
        recipient_id: i64,
        sender_id: i64,
        now: i64,
    ) -> Result<Vec<(String, Vec<u8>)>, DbError> {
        self.undelivered_page(recipient_id, sender_id, now, i64::MAX)
            .await
    }

    /// Returns at most `limit` pending messages. A zero limit is normalized to one.
    pub async fn undelivered_page(
        &self,
        recipient_id: i64,
        sender_id: i64,
        now: i64,
        limit: i64,
    ) -> Result<Vec<(String, Vec<u8>)>, DbError> {
        let cutoff = now.saturating_sub(PRIVATE_CHAT_RETENTION_SECONDS);
        let limit = limit.clamp(1, 1000);
        self.db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT message_id, payload FROM private_chat
                     WHERE recipient_id = ?1 AND sender_id = ?2 AND delivered = 0
                       AND send_time >= ?3
                     ORDER BY send_time, rowid LIMIT ?4",
                )?;
                let rows = statement
                    .query_map((recipient_id, sender_id, cutoff, limit), |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
                    })?;
                let mut messages = Vec::new();
                for row in rows {
                    messages.push(row?);
                }
                Ok(messages)
            })
            .await
    }

    pub async fn undelivered_count(
        &self,
        recipient_id: i64,
        sender_id: i64,
        now: i64,
    ) -> Result<i64, DbError> {
        let cutoff = now.saturating_sub(PRIVATE_CHAT_RETENTION_SECONDS);
        self.db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM private_chat
                     WHERE recipient_id = ?1 AND sender_id = ?2 AND delivered = 0
                       AND send_time >= ?3",
                    (recipient_id, sender_id, cutoff),
                    |row| row.get(0),
                )?)
            })
            .await
    }

    /// Marks a message delivered only for its intended recipient. Missing rows
    /// and repeated calls are no-ops.
    pub async fn mark_delivered(&self, recipient_id: i64, message_id: &str) -> Result<(), DbError> {
        let message_id = message_id.to_owned();
        self.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE private_chat SET delivered = 1
                     WHERE recipient_id = ?1 AND message_id = ?2",
                    (recipient_id, message_id),
                )?;
                Ok(())
            })
            .await
    }

    /// Removes this role's pending outbox conversation with `target`.
    pub async fn delete_conversation(&self, role_id: i64, target: i64) -> Result<(), DbError> {
        self.db
            .write(move |conn| {
                conn.execute(
                    "DELETE FROM private_chat
                     WHERE delivered = 0
                       AND ((sender_id = ?1 AND recipient_id = ?2)
                         OR (sender_id = ?2 AND recipient_id = ?1))",
                    (role_id, target),
                )?;
                Ok(())
            })
            .await
    }

    /// Physically removes expired rows. The seven-day boundary is inclusive:
    /// a message sent exactly at `now - retention` remains readable.
    pub async fn purge_expired(&self, now: i64) -> Result<(), DbError> {
        let cutoff = now.saturating_sub(PRIVATE_CHAT_RETENTION_SECONDS);
        self.db
            .write(move |conn| {
                conn.execute("DELETE FROM private_chat WHERE send_time < ?1", [cutoff])?;
                Ok(())
            })
            .await
    }
}

#[cfg(test)]
#[path = "social_tests.rs"]
mod tests;

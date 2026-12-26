//! Accounts, credential hashing, tokens and bans.
//!
//! Passwords are PBKDF2-SHA256 with 100,000 iterations and a random 16-byte salt,
//! the same shape the original server and its web panel use. Tokens are opaque
//! 16-byte hex strings stored in the database so a restart keeps live sessions.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use pbkdf2::pbkdf2_hmac;
use rand::RngCore;
use rusqlite::OptionalExtension;
use sha2::Sha256;
use tokio::sync::oneshot;

use crate::{Db, DbError};

const ITERATIONS: u32 = 100_000;
const SALT_LEN: usize = 16;
const HASH_LEN: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginOutcome {
    Ok(String),
    BadPassword,
    Banned,
    Unknown,
    InvalidName,
}

pub struct AccountStore {
    db: Arc<Db>,
    allow_registration: bool,
    pub ban_checks: AtomicU64,
}

impl AccountStore {
    pub fn db(&self) -> &Arc<Db> {
        &self.db
    }

    pub fn new(db: Arc<Db>, allow_registration: bool) -> Self {
        Self {
            db,
            allow_registration,
            ban_checks: AtomicU64::new(0),
        }
    }

    /// Verifies a password, or registers an unknown name when registration is open.
    pub async fn login_or_register(
        &self,
        identity: &str,
        credential: &str,
        source: &str,
        address: &str,
    ) -> Result<LoginOutcome, DbError> {
        let identity = identity.trim();
        if identity.is_empty() || credential.is_empty() || credential.len() > 1024 {
            return Ok(LoginOutcome::Unknown);
        }
        if self.is_banned(identity).await? {
            return Ok(LoginOutcome::Banned);
        }
        let existing = self.credentials(identity).await?;
        let outcome = match existing {
            Some((salt, hash)) => {
                let candidate = hash_password(credential, salt.clone()).await?;
                if constant_time_eq(&candidate, &hash) {
                    LoginOutcome::Ok(identity.to_string())
                } else {
                    LoginOutcome::BadPassword
                }
            }
            None => {
                if !self.allow_registration || account_name_problem(identity).is_some() {
                    LoginOutcome::Unknown
                } else {
                    match self.register(identity, credential).await? {
                        true => LoginOutcome::Ok(identity.to_string()),
                        false => LoginOutcome::InvalidName,
                    }
                }
            }
        };
        // The audit row must not delay the login reply.
        let db = self.db.clone();
        let identity = identity.to_string();
        let source = source.to_string();
        let address = address.to_string();
        let ok = matches!(outcome, LoginOutcome::Ok(_));
        tokio::spawn(async move {
            let _ = write_audit(db, identity, source, address, ok).await;
        });
        Ok(outcome)
    }

    async fn credentials(&self, identity: &str) -> Result<Option<(Vec<u8>, Vec<u8>)>, DbError> {
        self.db
            .read({
                let identity = identity.to_string();
                move |conn| {
                    let row = conn
                        .query_row(
                            "SELECT salt, password_hash FROM account WHERE name = ?1 COLLATE NOCASE",
                            [identity],
                            |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?)),
                        )
                        .ok();
                    Ok(row)
                }
            })
            .await
    }

    async fn register(&self, identity: &str, credential: &str) -> Result<bool, DbError> {
        let salt = random_bytes(SALT_LEN);
        let hash = hash_password(credential, salt.clone()).await?;
        let identity_owned = identity.to_string();
        let now = created_utc();
        self.db
            .write(move |conn| {
                let result = conn.execute(
                    "INSERT INTO account(name, password_hash, salt, created_utc) VALUES(?1, ?2, ?3, ?4)",
                    rusqlite::params![identity_owned, hash, salt, now],
                );
                match result {
                    Ok(_) => Ok(true),
                    Err(rusqlite::Error::SqliteFailure(error, _))
                        if error.code == rusqlite::ErrorCode::ConstraintViolation =>
                    {
                        // Lost a registration race: the row now exists; refuse rather than overwrite.
                        Ok(false)
                    }
                    Err(error) => Err(error.into()),
                }
            })
            .await
    }

    pub async fn is_banned(&self, account: &str) -> Result<bool, DbError> {
        self.ban_checks.fetch_add(1, Ordering::Relaxed);
        self.db
            .read({
                let account = account.to_string();
                move |conn| {
                    let count: i64 = conn.query_row(
                        "SELECT COUNT(*) FROM account_ban WHERE account = ?1 COLLATE NOCASE",
                        [account],
                        |row| row.get(0),
                    )?;
                    Ok(count > 0)
                }
            })
            .await
    }

    pub async fn ban(&self, account: &str, reason: &str) -> Result<(), DbError> {
        let account = account.to_string();
        let reason = reason.to_string();
        let now = created_utc();
        self.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO account_ban(account, reason, banned_utc) VALUES(?1, ?2, ?3)
                     ON CONFLICT(account) DO UPDATE SET reason=excluded.reason, banned_utc=excluded.banned_utc",
                    rusqlite::params![account, reason, now],
                )?;
                Ok(())
            })
            .await
    }

    pub async fn unban(&self, account: &str) -> Result<(), DbError> {
        let account = account.to_string();
        self.db
            .write(move |conn| {
                conn.execute("DELETE FROM account_ban WHERE account = ?1", [account])?;
                Ok(())
            })
            .await
    }

    /// Issues an opaque token (`sdk` for `/sdk/login`, `engine` for the game gate).
    pub async fn issue_token(
        &self,
        kind: &str,
        account: &str,
        bytes: usize,
    ) -> Result<String, DbError> {
        let token = hex::encode(random_bytes(bytes));
        let kind = kind.to_string();
        let account = account.to_string();
        let now = now_secs();
        let expires = now + 86_400;
        let issued = token.clone();
        self.db
            .write(move |conn| {
                conn.execute("DELETE FROM auth_token WHERE expires_utc <= ?1", [now])?;
                conn.execute(
                    "INSERT INTO auth_token(token, kind, account, expires_utc) VALUES(?1, ?2, ?3, ?4)",
                    rusqlite::params![issued, kind, account, expires],
                )?;
                Ok(())
            })
            .await?;
        Ok(token)
    }

    /// Atomically resolves and consumes a one-time token. SDK login tickets use this
    /// path so replaying one ticket cannot mint an unbounded number of engine tokens.
    pub async fn consume_token(&self, kind: &str, token: &str) -> Result<Option<String>, DbError> {
        if token.is_empty() || token.len() > 128 {
            return Ok(None);
        }
        let kind = kind.to_string();
        let token = token.to_string();
        let now = now_secs();
        self.db
            .write(move |conn| {
                let account: Option<String> = conn
                    .query_row(
                        "SELECT account FROM auth_token
                         WHERE token = ?1 AND kind = ?2 AND expires_utc > ?3",
                        (&token, &kind, now),
                        |row| row.get(0),
                    )
                    .optional()?;
                let Some(account) = account else {
                    return Ok(None);
                };
                let banned: bool = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM account_ban WHERE account = ?1)",
                    [&account],
                    |row| row.get(0),
                )?;
                if banned {
                    return Ok(None);
                }
                let removed = conn.execute(
                    "DELETE FROM auth_token WHERE token = ?1 AND kind = ?2",
                    (&token, &kind),
                )?;
                if removed != 1 {
                    return Err(DbError::Commit("token consumption conflicted".into()));
                }
                Ok(Some(account))
            })
            .await
    }

    /// Resolves a token to its account, refusing unknown, expired and banned accounts.
    pub async fn resolve_token(&self, kind: &str, token: &str) -> Result<Option<String>, DbError> {
        if token.is_empty() || token.len() > 128 {
            return Ok(None);
        }
        let kind = kind.to_string();
        let token = token.to_string();
        let now = now_secs();
        let account = self
            .db
            .read(move |conn| {
                let row = conn
                    .query_row(
                        "SELECT account FROM auth_token WHERE token = ?1 AND kind = ?2 AND expires_utc > ?3",
                        rusqlite::params![token, kind, now],
                        |row| row.get::<_, String>(0),
                    )
                    .ok();
                Ok(row)
            })
            .await?;
        match account {
            Some(account) if !self.is_banned(&account).await? => Ok(Some(account)),
            _ => Ok(None),
        }
    }
}

async fn write_audit(
    db: Arc<Db>,
    identity: String,
    source: String,
    address: String,
    ok: bool,
) -> Result<(), DbError> {
    let now = now_secs();
    db.write(move |conn| {
        conn.execute(
            "INSERT INTO login_audit(account, source, address, ok, at_utc) VALUES(?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![identity, source, address, ok as i64, now],
        )?;
        Ok(())
    })
    .await
}

pub fn account_name_problem(name: &str) -> Option<&'static str> {
    if !(2..=32).contains(&name.len()) {
        return Some("name must be 2-32 characters");
    }
    if !name
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric())
    {
        return Some("name must start with a letter or digit");
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
    {
        return Some("name may contain letters, digits, '_', '-' and '.'");
    }
    None
}

async fn hash_password(password: &str, salt: Vec<u8>) -> Result<Vec<u8>, DbError> {
    let password = password.as_bytes().to_vec();
    tokio::task::spawn_blocking(move || {
        let mut hash = vec![0u8; HASH_LEN];
        pbkdf2_hmac::<Sha256>(&password, &salt, ITERATIONS, &mut hash);
        hash
    })
    .await
    .map_err(|error| DbError::Join(error.to_string()))
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

fn random_bytes(len: usize) -> Vec<u8> {
    let mut bytes = vec![0u8; len];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn created_utc() -> String {
    format!("unix:{}", now_secs())
}

/// A token-issuing helper shared by the SDK and micro services.
pub async fn issue_engine_sign(accounts: &AccountStore, account: &str) -> Result<String, DbError> {
    accounts.issue_token("engine", account, 16).await
}

/// A oneshot helper kept for future asynchronous token writes.
pub type TokenReply = oneshot::Sender<Result<String, DbError>>;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Db, DbConfig};

    #[tokio::test]
    async fn registers_then_accepts_the_same_password() {
        let dir =
            std::env::temp_dir().join(format!("ro3accounts-{}-{}", std::process::id(), now_secs()));
        let db = Arc::new(Db::open(DbConfig::new(dir.join("prontera.db"))).unwrap());
        let store = AccountStore::new(db, true);
        assert_eq!(
            store
                .login_or_register("player1", "secret", "test", "127.0.0.1")
                .await
                .unwrap(),
            LoginOutcome::Ok("player1".into())
        );
        assert_eq!(
            store
                .login_or_register("PLAYER1", "secret", "test", "127.0.0.1")
                .await
                .unwrap(),
            LoginOutcome::Ok("PLAYER1".into())
        );
        assert_eq!(
            store
                .login_or_register("player1", "wrong", "test", "127.0.0.1")
                .await
                .unwrap(),
            LoginOutcome::BadPassword
        );
        let token = store.issue_token("sdk", "player1", 16).await.unwrap();
        assert_eq!(
            store.resolve_token("sdk", &token).await.unwrap().as_deref(),
            Some("player1")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn sdk_tokens_are_single_use_but_engine_tokens_remain_resolvable() {
        let dir = std::env::temp_dir().join(format!(
            "ro3accounts-consume-{}-{}",
            std::process::id(),
            now_secs()
        ));
        let db = Arc::new(Db::open(DbConfig::new(dir.join("prontera.db"))).unwrap());
        let store = AccountStore::new(db, true);
        let sdk = store.issue_token("sdk", "player1", 16).await.unwrap();
        assert_eq!(
            store.consume_token("sdk", &sdk).await.unwrap().as_deref(),
            Some("player1")
        );
        assert_eq!(store.consume_token("sdk", &sdk).await.unwrap(), None);

        let engine = store.issue_token("engine", "player1", 16).await.unwrap();
        assert_eq!(
            store
                .resolve_token("engine", &engine)
                .await
                .unwrap()
                .as_deref(),
            Some("player1")
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}

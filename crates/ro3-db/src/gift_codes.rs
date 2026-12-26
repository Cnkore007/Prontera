//! Gift-code definitions, audited operator changes and atomic redemption/mail grants.

use std::sync::Arc;

use rusqlite::OptionalExtension;
use serde::Deserialize;

use crate::mailbox::{self, Letter, MailAttachment};
use crate::{Db, DbError};

pub const GIFT_CODE_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS gift_code (
    code TEXT NOT NULL PRIMARY KEY COLLATE NOCASE
        CHECK(length(code) BETWEEN 1 AND 64 AND code = trim(code)),
    items TEXT NOT NULL,
    max_uses INTEGER NOT NULL DEFAULT 0 CHECK(max_uses >= 0),
    per_account INTEGER NOT NULL DEFAULT 1 CHECK(per_account >= 1),
    starts_utc INTEGER,
    expires_utc INTEGER,
    disabled INTEGER NOT NULL DEFAULT 0 CHECK(disabled IN (0,1)),
    created_by TEXT,
    created_utc INTEGER NOT NULL,
    note TEXT
);
CREATE TABLE IF NOT EXISTS gift_code_redemption (
    redemption_key TEXT PRIMARY KEY,
    code TEXT NOT NULL,
    account TEXT NOT NULL,
    role_id INTEGER NOT NULL,
    redeemed_utc INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS gift_code_redemption_code ON gift_code_redemption(code, account);
CREATE TABLE IF NOT EXISTS gift_code_admin_audit (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    actor TEXT NOT NULL,
    action TEXT NOT NULL CHECK(action IN ('create', 'enable', 'disable')),
    codes TEXT NOT NULL,
    created_utc INTEGER NOT NULL
);
"#;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GiftCodeState {
    pub code: String,
    pub items: String,
    pub max_uses: i64,
    pub per_account: i64,
    pub starts_utc: Option<i64>,
    pub expires_utc: Option<i64>,
    pub disabled: bool,
    pub total_uses: i64,
    pub account_uses: i64,
    pub malformed: bool,
}

impl GiftCodeState {
    pub fn refusal(&self, now: i64) -> Option<i32> {
        if self.malformed {
            Some(1970)
        } else if self.disabled {
            Some(1965)
        } else if self.starts_utc.is_some_and(|start| now < start) {
            Some(1966)
        } else if self.expires_utc.is_some_and(|end| now >= end) {
            Some(1967)
        } else if self.max_uses > 0 && self.total_uses >= self.max_uses {
            Some(1968)
        } else if self.account_uses >= self.per_account {
            Some(1969)
        } else {
            None
        }
    }

    pub fn next_key(&self, account: &str) -> String {
        format!(
            "giftcode:{}:{}:{}:{account}",
            self.code.len(),
            self.code,
            self.account_uses + 1
        )
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateGiftCodes {
    pub codes: Vec<String>,
    pub items: String,
    #[serde(default)]
    pub max_uses: i64,
    #[serde(default = "default_per_account")]
    pub per_account: i64,
    pub starts_utc: Option<i64>,
    pub expires_utc: Option<i64>,
    #[serde(default)]
    pub note: Option<String>,
}

fn default_per_account() -> i64 {
    1
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreateGiftCodesResult {
    Created(Vec<String>),
    Invalid,
    Duplicate,
}

#[derive(Clone)]
pub struct GiftCodeStore {
    db: Arc<Db>,
}

impl GiftCodeStore {
    pub fn new(db: Arc<Db>) -> Self {
        Self { db }
    }

    pub async fn read(&self, code: &str, account: &str) -> Result<Option<GiftCodeState>, DbError> {
        let code = code.to_owned();
        let account = account.to_owned();
        self.db
            .read(move |conn| read_in(conn, &code, &account))
            .await
    }

    /// Re-reads the code and records the redemption in the mail's writer transaction.
    pub async fn redeem<F>(
        &self,
        code: &str,
        account: &str,
        role_id: i64,
        now: i64,
        deliver: F,
    ) -> Result<Result<String, i32>, DbError>
    where
        F: FnOnce(&rusqlite::Connection, &GiftCodeState, String) -> Result<String, String>
            + Send
            + 'static,
    {
        if code.is_empty() || code.len() > 64 || role_id <= 0 || now < 0 {
            return Ok(Err(if code.is_empty() || code.len() > 64 {
                1964
            } else {
                1963
            }));
        }
        let code = code.to_owned();
        let account = account.to_owned();
        self.db
            .write(move |conn| {
                let exists: bool = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM gift_code WHERE code = ?1)",
                    [&code],
                    |row| row.get(0),
                )?;
                if !exists {
                    return Ok(Err(1964));
                }
                let owned: bool = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM role WHERE id = ?1 AND account = ?2)",
                    rusqlite::params![role_id, account],
                    |row| row.get(0),
                )?;
                if !owned {
                    return Ok(Err(1963));
                }
                let Some(state) = read_in(conn, &code, &account)? else {
                    return Ok(Err(1964));
                };
                if let Some(refusal) = state.refusal(now) {
                    return Ok(Err(refusal));
                }
                let key = state.next_key(&account);
                let id = deliver(conn, &state, key.clone()).map_err(DbError::Commit)?;
                conn.execute(
                    "INSERT INTO gift_code_redemption(redemption_key, code, account, role_id, redeemed_utc)
                     VALUES(?1, ?2, ?3, ?4, ?5)",
                    rusqlite::params![key, state.code, account, role_id, now],
                )?;
                Ok(Ok(id))
            })
            .await
    }

    pub async fn create(
        &self,
        actor: &str,
        request: CreateGiftCodes,
        now: i64,
    ) -> Result<CreateGiftCodesResult, DbError> {
        if actor.is_empty()
            || actor.len() > 128
            || request.codes.is_empty()
            || request.codes.len() > 500
            || request.max_uses < 0
            || request.per_account < 1
            || now < 0
            || request.starts_utc.is_some_and(|start| start < 0)
            || request.expires_utc.is_some_and(|end| end < 0)
            || request
                .expires_utc
                .zip(request.starts_utc)
                .is_some_and(|(end, start)| end <= start)
            || request.note.as_ref().is_some_and(|note| note.len() > 1024)
        {
            return Ok(CreateGiftCodesResult::Invalid);
        }
        let mut codes = Vec::with_capacity(request.codes.len());
        let mut seen = std::collections::BTreeSet::new();
        for code in request.codes {
            let code = code.trim().to_owned();
            if code.is_empty()
                || code.len() > 64
                || code.chars().any(char::is_control)
                || !seen.insert(code.to_ascii_lowercase())
            {
                return Ok(CreateGiftCodesResult::Invalid);
            }
            codes.push(code);
        }
        let actor = actor.to_owned();
        self.db
            .write(move |conn| {
                for code in &codes {
                    let exists: bool = conn.query_row(
                        "SELECT EXISTS(SELECT 1 FROM gift_code WHERE code = ?1)",
                        [code],
                        |row| row.get(0),
                    )?;
                    if exists {
                        return Ok(CreateGiftCodesResult::Duplicate);
                    }
                }
                for code in &codes {
                    conn.execute(
                        "INSERT INTO gift_code(code, items, max_uses, per_account, starts_utc, expires_utc,
                         disabled, created_by, created_utc, note) VALUES(?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, ?8, ?9)",
                        rusqlite::params![
                            code,
                            request.items,
                            request.max_uses,
                            request.per_account,
                            request.starts_utc,
                            request.expires_utc,
                            actor,
                            now,
                            request.note
                        ],
                    )?;
                }
                conn.execute(
                    "INSERT INTO gift_code_admin_audit(actor, action, codes, created_utc) VALUES(?1, 'create', ?2, ?3)",
                    rusqlite::params![actor, serde_json::to_string(&codes).map_err(|error| DbError::Commit(error.to_string()))?, now],
                )?;
                Ok(CreateGiftCodesResult::Created(codes))
            })
            .await
    }

    pub async fn set_disabled(
        &self,
        actor: &str,
        code: &str,
        disabled: bool,
        now: i64,
    ) -> Result<Option<bool>, DbError> {
        if actor.is_empty() || actor.len() > 128 || code.is_empty() || now < 0 {
            return Ok(None);
        }
        let actor = actor.to_owned();
        let code = code.to_owned();
        self.db
            .write(move |conn| {
                let changed = conn.execute(
                    "UPDATE gift_code SET disabled = ?1 WHERE code = ?2",
                    rusqlite::params![disabled, code],
                )?;
                if changed == 0 {
                    return Ok(None);
                }
                conn.execute(
                    "INSERT INTO gift_code_admin_audit(actor, action, codes, created_utc)
                     VALUES(?1, ?2, ?3, ?4)",
                    rusqlite::params![
                        actor,
                        if disabled { "disable" } else { "enable" },
                        serde_json::to_string(&[code])
                            .map_err(|error| DbError::Commit(error.to_string()))?,
                        now
                    ],
                )?;
                Ok(Some(disabled))
            })
            .await
    }
}

fn read_in(
    conn: &rusqlite::Connection,
    code: &str,
    account: &str,
) -> Result<Option<GiftCodeState>, DbError> {
    let row = conn
        .query_row(
            "SELECT g.code, g.items, g.max_uses, g.per_account, g.starts_utc, g.expires_utc, g.disabled,
                (SELECT COUNT(*) FROM gift_code_redemption r WHERE r.code = g.code),
                (SELECT COUNT(*) FROM gift_code_redemption r WHERE r.code = g.code AND r.account = ?2),
                CASE WHEN typeof(g.max_uses) = 'integer'
                    AND typeof(g.per_account) = 'integer'
                    AND typeof(g.disabled) = 'integer'
                    AND typeof(g.starts_utc) IN ('integer','null')
                    AND typeof(g.expires_utc) IN ('integer','null')
                THEN 0 ELSE 1 END
             FROM gift_code g WHERE g.code = ?1",
            rusqlite::params![code, account],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, Option<i64>>(4)?,
                    row.get::<_, Option<i64>>(5)?,
                    row.get::<_, i64>(6)?,
                    row.get::<_, i64>(7)?,
                    row.get::<_, i64>(8)?,
                    row.get::<_, bool>(9)?,
                ))
            },
        )
        .optional()?;
    Ok(row.map(
        |(
            code,
            items,
            max_uses,
            per_account,
            starts_utc,
            expires_utc,
            disabled,
            total_uses,
            account_uses,
            malformed,
        )| GiftCodeState {
            code,
            items,
            max_uses,
            per_account,
            starts_utc,
            expires_utc,
            disabled: disabled != 0,
            total_uses,
            account_uses,
            malformed,
        },
    ))
}

/// Writes the gift mail without committing; the caller owns the redemption transaction.
pub fn write_gift_mail(
    conn: &rusqlite::Connection,
    role_id: i64,
    now: i64,
    code: &str,
    source_key: String,
    items: Vec<MailAttachment>,
) -> Result<String, DbError> {
    let previous = conn
        .query_row(
            "SELECT payload FROM mailbox WHERE role_id = ?1",
            [role_id],
            |row| row.get::<_, Vec<u8>>(0),
        )
        .optional()?;
    let mut mailbox = mailbox::decode(previous)?;
    mailbox::purge_expired(&mut mailbox, now);
    if let Some(id) = mailbox.source_keys.get(&source_key) {
        return Ok(id.clone());
    }
    let id = mailbox::next_id(&mailbox, now);
    mailbox.next_id = id
        .parse()
        .map_err(|_| DbError::Mailbox("invalid mail id".into()))?;
    let claimed = items.is_empty();
    let title = "Gift code reward".to_owned();
    let content = format!("Here are the rewards of gift code {code}.");
    let mut letter = Letter::new(
        id.clone(),
        1,
        now,
        now.saturating_add(30 * 86_400),
        title.clone(),
        content.clone(),
        "RO3".into(),
        "0".into(),
    );
    letter.abstract_text = content;
    letter.attachments = items;
    letter.claimed = claimed;
    letter.retain_until_claimed = true;
    letter.source_key.clone_from(&source_key);
    mailbox.source_keys.insert(source_key, id.clone());
    mailbox.letters.push(letter);
    conn.execute(
        "INSERT INTO mailbox(role_id, payload) VALUES(?1, ?2)
         ON CONFLICT(role_id) DO UPDATE SET payload = excluded.payload",
        rusqlite::params![role_id, mailbox::encode(&mailbox)?],
    )?;
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mailbox::Mailbox;
    use crate::{DbConfig, RoleStore};

    #[tokio::test]
    async fn redemption_and_mail_commit_together_and_replay_does_not_grant_twice() {
        let root = std::env::temp_dir().join(format!("ro3-gift-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let db = Arc::new(Db::open(DbConfig::new(root.join("db.sqlite"))).unwrap());
        let roles = RoleStore::new(db.clone(), 3);
        let role = roles
            .create(crate::roles::NewRole {
                account: "player",
                area: 1,
                name: "GiftRole",
                sex: 1,
                career: 1000,
                hair: 1,
                spawn: crate::roles::Spawn::default(),
            })
            .await
            .unwrap();
        let store = GiftCodeStore::new(db.clone());
        store
            .create(
                "operator",
                CreateGiftCodes {
                    codes: vec!["WELCOME".into()],
                    items: "[[501,2]]".into(),
                    max_uses: 1,
                    per_account: 1,
                    starts_utc: None,
                    expires_utc: None,
                    note: None,
                },
                100,
            )
            .await
            .unwrap();
        let grant = move |conn: &rusqlite::Connection, state: &GiftCodeState, key: String| {
            write_gift_mail(
                conn,
                role.id,
                100,
                &state.code,
                key,
                vec![MailAttachment {
                    entry: 501,
                    count: 2,
                }],
            )
            .map_err(|error| error.to_string())
        };
        assert_eq!(
            store
                .read("welcome", "player")
                .await
                .unwrap()
                .unwrap()
                .total_uses,
            0
        );
        let first = store
            .redeem("welcome", "player", role.id, 100, grant)
            .await
            .unwrap()
            .unwrap();
        let replay = store
            .redeem("WELCOME", "player", role.id, 100, |_, _, _| {
                panic!("refused redemption must not write mail")
            })
            .await
            .unwrap();
        assert_eq!(replay, Err(1968));
        let mailbox: Mailbox = mailbox::decode(Some(
            db.read(move |conn| {
                Ok(conn.query_row(
                    "SELECT payload FROM mailbox WHERE role_id = ?1",
                    [role.id],
                    |row| row.get::<_, Vec<u8>>(0),
                )?)
            })
            .await
            .unwrap(),
        ))
        .unwrap();
        assert_eq!(mailbox.letters.len(), 1);
        assert_eq!(mailbox.letters[0].id, first);
        assert_eq!(mailbox.letters[0].attachments[0].count, 2);
        assert!(mailbox.letters[0].retain_until_claimed);
        assert_eq!(
            store
                .read("welcome", "player")
                .await
                .unwrap()
                .unwrap()
                .total_uses,
            1
        );
        assert_eq!(
            store
                .set_disabled("operator", "WELCOME", true, 101)
                .await
                .unwrap(),
            Some(true)
        );
        let _ = std::fs::remove_dir_all(root);
    }

    async fn fixture() -> (
        std::path::PathBuf,
        Arc<Db>,
        GiftCodeStore,
        crate::RoleRow,
        crate::RoleRow,
    ) {
        let root = std::env::temp_dir().join(format!(
            "ro3-gift-multi-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let db = Arc::new(Db::open(DbConfig::new(root.join("db.sqlite"))).unwrap());
        let roles = RoleStore::new(db.clone(), 6);
        let create = |account: &'static str, name: &'static str| crate::roles::NewRole {
            account,
            area: 1,
            name,
            sex: 1,
            career: 1000,
            hair: 1,
            spawn: crate::roles::Spawn::default(),
        };
        let first = roles.create(create("alice", "Alice")).await.unwrap();
        let second = roles.create(create("bob", "Bob")).await.unwrap();
        let store = GiftCodeStore::new(db.clone());
        (root, db, store, first, second)
    }

    fn request(code: &str, max_uses: i64, per_account: i64) -> CreateGiftCodes {
        CreateGiftCodes {
            codes: vec![code.into()],
            items: "[[501,1]]".into(),
            max_uses,
            per_account,
            starts_utc: None,
            expires_utc: None,
            note: None,
        }
    }

    fn grant(
        role_id: i64,
    ) -> impl FnOnce(&rusqlite::Connection, &GiftCodeState, String) -> Result<String, String> {
        move |conn, state, key| {
            write_gift_mail(
                conn,
                role_id,
                100,
                &state.code,
                key,
                vec![MailAttachment {
                    entry: 501,
                    count: 1,
                }],
            )
            .map_err(|error| error.to_string())
        }
    }

    #[tokio::test]
    async fn concurrent_accounts_cannot_spend_the_last_use_twice() {
        let (root, db, store, first, second) = fixture().await;
        assert!(matches!(
            store
                .create("operator", request("RACE", 1, 1), 1)
                .await
                .unwrap(),
            CreateGiftCodesResult::Created(_)
        ));
        let (left, left_store) = (store.clone(), first.id);
        let (right, right_store) = (store.clone(), second.id);
        let (left, right) = tokio::join!(
            left.redeem("race", "alice", left_store, 100, grant(first.id)),
            right.redeem("RACE", "bob", right_store, 100, grant(second.id))
        );
        let successes = [left.unwrap(), right.unwrap()]
            .into_iter()
            .filter(|result| result.is_ok())
            .count();
        assert_eq!(successes, 1);
        let redemptions: i64 = db
            .read(|conn| {
                Ok(
                    conn.query_row("SELECT COUNT(*) FROM gift_code_redemption", [], |row| {
                        row.get(0)
                    })?,
                )
            })
            .await
            .unwrap();
        assert_eq!(redemptions, 1);
        assert_eq!(
            store
                .read("race", "alice")
                .await
                .unwrap()
                .unwrap()
                .total_uses,
            1
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn failed_mail_write_rolls_back_the_redemption() {
        let (root, db, store, first, _) = fixture().await;
        store
            .create("operator", request("RETRY", 1, 1), 1)
            .await
            .unwrap();
        let failed = store
            .redeem("retry", "alice", first.id, 100, |_, _, _| {
                Err("mail storage failed".into())
            })
            .await;
        assert!(failed.is_err());
        let uses: i64 = db
            .read(|conn| {
                Ok(
                    conn.query_row("SELECT COUNT(*) FROM gift_code_redemption", [], |row| {
                        row.get(0)
                    })?,
                )
            })
            .await
            .unwrap();
        assert_eq!(uses, 0);
        assert!(store
            .redeem("retry", "alice", first.id, 100, grant(first.id))
            .await
            .unwrap()
            .is_ok());
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn per_account_limit_is_shared_across_roles_and_can_be_disabled() {
        let (root, db, store, first, second) = fixture().await;
        let alice_second = RoleStore::new(db.clone(), 6)
            .create(crate::roles::NewRole {
                account: "alice",
                area: 1,
                name: "AliceTwo",
                sex: 2,
                career: 1000,
                hair: 1,
                spawn: crate::roles::Spawn::default(),
            })
            .await
            .unwrap();
        store
            .create("operator", request("ONCE", 0, 1), 1)
            .await
            .unwrap();
        assert!(store
            .redeem("once", "alice", first.id, 100, grant(first.id))
            .await
            .unwrap()
            .is_ok());
        assert_eq!(
            store
                .redeem(
                    "once",
                    "alice",
                    alice_second.id,
                    100,
                    grant(alice_second.id)
                )
                .await
                .unwrap(),
            Err(1969)
        );
        assert!(store
            .redeem("once", "bob", second.id, 100, grant(second.id))
            .await
            .unwrap()
            .is_ok());
        store
            .set_disabled("operator", "once", true, 101)
            .await
            .unwrap();
        let bob_second = RoleStore::new(db.clone(), 6)
            .create(crate::roles::NewRole {
                account: "bob",
                area: 1,
                name: "BobTwo",
                sex: 2,
                career: 1000,
                hair: 1,
                spawn: crate::roles::Spawn::default(),
            })
            .await
            .unwrap();
        assert_eq!(
            store
                .redeem("once", "bob", bob_second.id, 101, grant(bob_second.id))
                .await
                .unwrap(),
            Err(1965)
        );
        let _ = std::fs::remove_dir_all(root);
    }
}

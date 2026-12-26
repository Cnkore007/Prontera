//! System, template and guild mail Micro RPCs, durable mailbox semantics and attachment claims.
//! Player mail and broader template coverage remain deferred.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use prost::Message as _;
use rmpv::Value;
use ro3_db::social::MailboxStore;
use ro3_db::{Db, DbError, RoleStore};
use serde::{Deserialize, Serialize};

use crate::msgpack::{fail, key, map_get};
use crate::social::{ActiveRoles, PushHub};
use crate::MicroConnection;

pub const MAIL_SERVICE: &str = "MailService";
pub const SYSTEM_MAIL_CATEGORY: u8 = 1;
pub const GUILD_MAIL_CATEGORY: u8 = 3;
pub const MAIL_TTL_SECONDS: i64 = 7 * 86_400;
pub const MAX_TITLE_CHARS: usize = 256;
pub const MAX_CONTENT_CHARS: usize = 8_192;
pub const MAX_LIST_LIMIT: usize = 150;
const ABSTRACT_CHARS: usize = 120;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct Mailbox {
    next_id: u64,
    letters: Vec<Letter>,
    /// Durable SourceKey -> original mail id index. Tombstones intentionally
    /// outlive letters so deletion or expiry cannot make a reward replayable.
    #[serde(default)]
    source_keys: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct MailAttachment {
    pub entry: i32,
    pub count: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MailContentParam {
    Text(String),
    Number(i64),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct Letter {
    id: String,
    category: u8,
    created_time: i64,
    remove_time: i64,
    title: String,
    content: String,
    #[serde(rename = "Abstract")]
    abstract_text: String,
    sender: String,
    sender_id: String,
    important_type: u8,
    read: bool,
    #[serde(default)]
    attachments: Vec<MailAttachment>,
    #[serde(default = "default_claimed")]
    claimed: bool,
    #[serde(default)]
    template_id: i32,
    #[serde(default)]
    content_params: Vec<MailContentParam>,
    #[serde(default)]
    source_key: String,
    #[serde(default)]
    retain_until_claimed: bool,
    #[serde(default)]
    bind: Vec<i32>,
    #[serde(default)]
    item_snapshots: Vec<Option<ro3_db::ItemSnapshot>>,
    #[serde(default)]
    raw_content_params: Vec<u8>,
}

fn default_claimed() -> bool {
    true
}

/// The committed role changes returned to the game loop after a mail claim.
#[derive(Clone, Debug, PartialEq)]
pub struct ClaimResult {
    pub level: i32,
    pub exp: i64,
    pub job_level: i32,
    pub job_exp: i64,
    pub items: Vec<ro3_db::ItemRow>,
    pub currency: Vec<(i32, i64)>,
    pub levelled: bool,
}

/// Shared system-mail service. The durable mailbox is authoritative; push notices
/// are only an invalidation hint and may be reconstructed on login/sync.
#[derive(Clone)]
pub struct MailService {
    mailbox: MailboxStore,
    roles: Arc<RoleStore>,
    active: ActiveRoles,
    pushes: PushHub,
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
    data: Arc<std::sync::OnceLock<Arc<ro3_data::GameData>>>,
}

impl MailService {
    pub fn new(db: Arc<Db>, roles: Arc<RoleStore>, active: ActiveRoles, pushes: PushHub) -> Self {
        Self::with_clock(db, roles, active, pushes, Arc::new(now_secs))
    }

    pub fn with_clock(
        db: Arc<Db>,
        roles: Arc<RoleStore>,
        active: ActiveRoles,
        pushes: PushHub,
        now: Arc<dyn Fn() -> i64 + Send + Sync>,
    ) -> Self {
        Self {
            mailbox: MailboxStore::new(db),
            roles,
            active,
            pushes,
            now,
            data: Arc::new(std::sync::OnceLock::new()),
        }
    }

    /// Attach the client export used to validate and grant item/currency/EXP rewards.
    pub fn with_game_data(self, data: Arc<ro3_data::GameData>) -> Self {
        self.set_game_data(data);
        self
    }

    /// Installs content on the process-shared service without replacing its identity.
    pub fn set_game_data(&self, data: Arc<ro3_data::GameData>) {
        let _ = self.data.set(data);
    }

    fn game_data(&self) -> Option<&ro3_data::GameData> {
        self.data.get().map(|data| data.as_ref())
    }

    pub async fn deliver_system_mail(
        &self,
        role_id: i64,
        title: String,
        content: String,
    ) -> Result<String, String> {
        self.deliver_system_mail_with_attachments(role_id, title, content, Vec::new())
            .await
    }

    /// Deliver system mail with optional item, currency or virtual Base-EXP (entry 100)
    /// attachments. The mailbox commit happens before the notice.
    pub async fn deliver_system_mail_with_attachments(
        &self,
        role_id: i64,
        title: String,
        content: String,
        attachments: Vec<MailAttachment>,
    ) -> Result<String, String> {
        validate_text(&title, &content)?;
        validate_attachments(self.game_data(), &attachments)?;
        if role_id <= 0 {
            return Err("bad mail request".into());
        }
        let exists = self.roles.get(role_id).await.map_err(db_error)?.is_some();
        if !exists {
            return Err("recipient role does not exist".into());
        }
        let now = (self.now)().max(0);
        let abstract_text = abstract_of(&content);
        let claimed = attachments.is_empty();
        let (_, mail_id) = self
            .mailbox
            .mutate_with(role_id, move |previous| {
                let mut mailbox = decode_mailbox(previous)?;
                purge_expired(&mut mailbox, now);
                let next = mailbox.next_id.saturating_add(1).max(now as u64);
                mailbox.next_id = next;
                let id = next.to_string();
                mailbox.letters.push(Letter {
                    id: id.clone(),
                    category: SYSTEM_MAIL_CATEGORY,
                    created_time: now,
                    remove_time: now.saturating_add(MAIL_TTL_SECONDS),
                    title,
                    content,
                    abstract_text: abstract_text.clone(),
                    sender: "RO3".into(),
                    sender_id: "0".into(),
                    important_type: 0,
                    read: false,
                    attachments,
                    claimed,
                    template_id: 0,
                    content_params: Vec::new(),
                    source_key: String::new(),
                    retain_until_claimed: false,
                    bind: Vec::new(),
                    item_snapshots: Vec::new(),
                    raw_content_params: Vec::new(),
                });
                let payload = encode_mailbox(&mailbox)?;
                Ok((payload, id))
            })
            .await
            .map_err(db_error)?;
        self.push_notice(role_id);
        Ok(mail_id)
    }

    /// Deliver raw guild mail (category 3) from a role to every guild member.
    /// The mailbox commit happens before the notice.
    pub async fn deliver_guild_mail(
        &self,
        role_id: i64,
        title: String,
        content: String,
        sender: String,
        sender_id: i64,
    ) -> Result<String, String> {
        validate_text(&title, &content)?;
        if role_id <= 0 || sender_id <= 0 || sender.trim().is_empty() {
            return Err("bad guild mail request".into());
        }
        let exists = self.roles.get(role_id).await.map_err(db_error)?.is_some();
        if !exists {
            return Err("recipient role does not exist".into());
        }
        let now = (self.now)().max(0);
        let abstract_text = abstract_of(&content);
        let sender_id = sender_id.to_string();
        let (_, mail_id) = self
            .mailbox
            .mutate_with(role_id, move |previous| {
                let mut mailbox = decode_mailbox(previous)?;
                purge_expired(&mut mailbox, now);
                let next = mailbox.next_id.saturating_add(1).max(now as u64);
                mailbox.next_id = next;
                let id = next.to_string();
                mailbox.letters.push(Letter {
                    id: id.clone(),
                    category: GUILD_MAIL_CATEGORY,
                    created_time: now,
                    remove_time: now.saturating_add(MAIL_TTL_SECONDS),
                    title,
                    content,
                    abstract_text: abstract_text.clone(),
                    sender,
                    sender_id,
                    important_type: 0,
                    read: false,
                    attachments: Vec::new(),
                    claimed: true,
                    template_id: 0,
                    content_params: Vec::new(),
                    source_key: String::new(),
                    retain_until_claimed: false,
                    bind: Vec::new(),
                    item_snapshots: Vec::new(),
                    raw_content_params: Vec::new(),
                });
                let payload = encode_mailbox(&mailbox)?;
                Ok((payload, id))
            })
            .await
            .map_err(db_error)?;
        self.push_notice(role_id);
        Ok(mail_id)
    }

    /// Deliver a client-rendered MailConfig template. The client resolves title and
    /// content from `cfg_id`; ContentParams is the upstream LanguageData protobuf.
    pub async fn deliver_template_mail(
        &self,
        role_id: i64,
        template_id: i32,
        content_params: Vec<MailContentParam>,
        attachments: Vec<MailAttachment>,
    ) -> Result<String, String> {
        self.deliver_template_mail_with_source_key(
            role_id,
            template_id,
            content_params,
            attachments,
            String::new(),
        )
        .await
    }

    /// Template mail with an optional idempotency key. Repeating the same non-empty
    /// key returns the existing mail id instead of creating a duplicate letter.
    pub async fn deliver_template_mail_with_source_key(
        &self,
        role_id: i64,
        template_id: i32,
        content_params: Vec<MailContentParam>,
        attachments: Vec<MailAttachment>,
        source_key: String,
    ) -> Result<String, String> {
        if role_id <= 0 || template_id <= 0 || source_key.len() > 256 {
            return Err("bad mail request".into());
        }
        let data = self
            .game_data()
            .ok_or_else(|| "mail game data is not configured".to_string())?;
        let template = data
            .row("MailConfig", i64::from(template_id))
            .ok_or_else(|| "unknown mail template".to_string())?;
        let timer_method = template
            .get("_iTimerMethod")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0);
        if timer_method != 0 {
            return Err("mail template requires an explicit expiry".into());
        }
        let days = template
            .get("_kTimes")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(30);
        if !(1..=3650).contains(&days) {
            return Err("bad mail retention".into());
        }
        validate_attachments(Some(data), &attachments)?;
        let exists = self.roles.get(role_id).await.map_err(db_error)?.is_some();
        if !exists {
            return Err("recipient role does not exist".into());
        }
        let now = (self.now)().max(0);
        let remove_time = now.saturating_add(days.saturating_mul(86_400));
        let claimed = attachments.is_empty();
        let (_, (mail_id, created)) = self
            .mailbox
            .mutate_with(role_id, move |previous| {
                let mut mailbox = decode_mailbox(previous)?;
                purge_expired(&mut mailbox, now);
                if !source_key.is_empty() {
                    if let Some(existing) = mailbox.source_keys.get(&source_key) {
                        let payload = encode_mailbox(&mailbox)?;
                        return Ok((payload, (existing.clone(), false)));
                    }
                }
                let next = mailbox.next_id.saturating_add(1).max(now as u64);
                mailbox.next_id = next;
                let id = next.to_string();
                if !source_key.is_empty() {
                    mailbox.source_keys.insert(source_key.clone(), id.clone());
                }
                mailbox.letters.push(Letter {
                    id: id.clone(),
                    category: SYSTEM_MAIL_CATEGORY,
                    created_time: now,
                    remove_time,
                    title: String::new(),
                    content: String::new(),
                    abstract_text: String::new(),
                    sender: "RO3".into(),
                    sender_id: "0".into(),
                    important_type: 0,
                    read: false,
                    attachments,
                    claimed,
                    template_id,
                    content_params,
                    source_key,
                    retain_until_claimed: false,
                    bind: Vec::new(),
                    item_snapshots: Vec::new(),
                    raw_content_params: Vec::new(),
                });
                let payload = encode_mailbox(&mailbox)?;
                Ok((payload, (id, true)))
            })
            .await
            .map_err(db_error)?;
        if created {
            self.push_notice(role_id);
        }
        Ok(mail_id)
    }

    /// Reconcile unread mail after role selection or an explicit client sync.
    pub async fn notify_pending(&self, role_id: i64) -> Result<(), String> {
        if self
            .mailbox
            .load(role_id)
            .await
            .map_err(db_error)?
            .is_none()
        {
            return Ok(());
        }
        let now = (self.now)().max(0);
        let (_, has_unread) = self
            .mailbox
            .mutate_with(role_id, move |previous| {
                let mut mailbox = decode_mailbox(previous)?;
                purge_expired(&mut mailbox, now);
                let has_unread = mailbox.letters.iter().any(|letter| !letter.read);
                let payload = encode_mailbox(&mailbox)?;
                Ok((payload, has_unread))
            })
            .await
            .map_err(db_error)?;
        if has_unread {
            self.push_notice(role_id);
        }
        Ok(())
    }

    /// Atomically claims item/currency/Base-EXP attachments. A duplicate, expired or
    /// concurrent claim fails without consuming the mail or changing the role.
    pub async fn claim(
        &self,
        role_id: i64,
        mail_ids: Vec<String>,
        server_open_time_secs: u64,
    ) -> Result<ClaimResult, i32> {
        if mail_ids.is_empty() || mail_ids.len() > MAX_LIST_LIMIT {
            return Err(82);
        }
        let mut ids = mail_ids;
        ids.sort();
        ids.dedup();
        let now = (self.now)().max(0);
        let expected = self.mailbox.load(role_id).await.map_err(|_| 24)?;
        let mut mailbox = decode_mailbox(expected.clone()).map_err(|_| 24)?;
        purge_expired(&mut mailbox, now);
        let mut attachments = Vec::new();
        for id in &ids {
            let letter = mailbox
                .letters
                .iter_mut()
                .find(|letter| &letter.id == id)
                .ok_or(150)?;
            if letter.claimed {
                return Err(150);
            }
            for attachment in &letter.attachments {
                let _total = attachments
                    .iter()
                    .filter(|(entry, _)| *entry == attachment.entry)
                    .try_fold(attachment.count, |total, (_, count)| {
                        total.checked_add(*count)
                    })
                    .filter(|total| *total <= i64::from(i32::MAX))
                    .ok_or(82)?;
                attachments.push((attachment.entry, attachment.count));
            }
        }
        let data = self.game_data().ok_or(28)?;
        let role = self.roles.get(role_id).await.map_err(|_| 24)?.ok_or(150)?;
        let mut items = self.roles.load_items(role_id).await.map_err(|_| 24)?;
        let mut currency = self.roles.load_currency(role_id).await.map_err(|_| 24)?;
        let mut base_exp = 0_i64;
        let mut snapshots = Vec::new();
        for id in &ids {
            let letter = mailbox
                .letters
                .iter()
                .find(|letter| &letter.id == id)
                .ok_or(150)?;
            if (!letter.bind.is_empty() && letter.bind.len() != letter.attachments.len())
                || (!letter.item_snapshots.is_empty()
                    && letter.item_snapshots.len() != letter.attachments.len())
            {
                return Err(82);
            }
            for (index, attachment) in letter.attachments.iter().enumerate() {
                if attachment.entry == 100
                    || data
                        .row("ItemConfig", i64::from(attachment.entry))
                        .is_some_and(|row| ro3_data::int(row, "_iType") == 1)
                {
                    if letter
                        .item_snapshots
                        .get(index)
                        .is_some_and(Option::is_some)
                    {
                        return Err(82);
                    }
                    continue;
                }
                let bind = letter.bind.get(index).copied().unwrap_or(0);
                let snapshot = letter
                    .item_snapshots
                    .get(index)
                    .cloned()
                    .flatten()
                    .map(|mut item| {
                        if item.entry != attachment.entry
                            || i64::from(item.stack) != attachment.count
                        {
                            return Err(82);
                        }
                        if bind == 1 {
                            item.bind_type = 1;
                            item.bind_expire = 0;
                        }
                        Ok(item)
                    })
                    .transpose()?;
                snapshots.push((attachment.entry, attachment.count, bind == 1, snapshot));
            }
        }
        for (entry, count) in attachments {
            if entry == 100 {
                base_exp = base_exp.checked_add(count).ok_or(82)?;
                continue;
            }
            let row = data.row("ItemConfig", i64::from(entry)).ok_or(151)?;
            if ro3_data::int(row, "_iType") == 1 {
                if !currency.iter().any(|(id, _)| *id == entry) {
                    currency.push((entry, 0));
                }
                let amount = currency
                    .iter_mut()
                    .find(|(id, _)| *id == entry)
                    .map(|(_, amount)| amount)
                    .expect("currency inserted above");
                *amount = amount.checked_add(count).ok_or(82)?;
            } else {
                let matching = snapshots
                    .iter()
                    .position(|(candidate, amount, _, _)| *candidate == entry && *amount == count)
                    .ok_or(82)?;
                let (_, _, bound, snapshot) = snapshots.remove(matching);
                if let Some(item) = snapshot {
                    grant_snapshot_item(data, &mut items, &item)?;
                } else {
                    grant_mail_item(data, &mut items, entry, count, i64::from(bound))?;
                }
            }
        }
        let progress = data.apply_exp_on_day(
            role.career,
            ro3_data::progress::Progress {
                level: role.level,
                exp: role.exp,
                job_level: role.job_level,
                job_exp: role.job_exp,
            },
            base_exp,
            0,
            ro3_data::GameData::server_day(server_open_time_secs, now.max(0) as u64),
        );
        for letter in &mut mailbox.letters {
            if ids.contains(&letter.id) {
                letter.claimed = true;
                letter.item_snapshots.clear();
            }
        }
        let payload = encode_mailbox(&mailbox).map_err(|_| 24)?;
        self.roles
            .save_mail_claim(
                role_id,
                expected,
                payload,
                progress.level,
                progress.exp,
                progress.job_level,
                progress.job_exp,
                items.clone(),
                currency.clone(),
            )
            .await
            .map_err(|_| 24)?;
        Ok(ClaimResult {
            level: progress.level,
            exp: progress.exp,
            job_level: progress.job_level,
            job_exp: progress.job_exp,
            items,
            currency,
            levelled: progress.level > role.level,
        })
    }

    pub async fn invoke(
        &self,
        conn: &MicroConnection,
        method: &str,
        params: &Value,
    ) -> Result<Value, String> {
        let account = conn.account().ok_or_else(|| "not verified".to_string())?;
        let role = self
            .active
            .role_for_account(&account)
            .ok_or_else(|| "no selected role".to_string())?;
        if request_uid(params) != Some(role) {
            return Ok(fail("role mismatch"));
        }
        match method {
            "getUserMailList" => self.list_mail(role, params).await,
            "getMailContent" => self.mail_content(role, params).await,
            "setMailHaveRead" => self.mark_read(role, params).await,
            "deleteMail" => self.delete_mail(role, params).await,
            "syncGroupMail" => self.sync_mail(role).await,
            _ => Ok(fail("unknown method")),
        }
    }

    async fn list_mail(&self, role: i64, params: &Value) -> Result<Value, String> {
        let mail_type = match map_get(params, "MailType") {
            None => SYSTEM_MAIL_CATEGORY,
            Some(value) => value
                .as_u64()
                .and_then(|value| u8::try_from(value).ok())
                .ok_or_else(|| "bad list range".to_string())?,
        };
        if !matches!(mail_type, SYSTEM_MAIL_CATEGORY | GUILD_MAIL_CATEGORY) {
            return Err("bad list range".into());
        }
        let start = optional_u64(params, "Start")?
            .unwrap_or(0)
            .min(usize::MAX as u64) as usize;
        let limit = optional_u64(params, "Limit")?
            .unwrap_or(MAX_LIST_LIMIT as u64)
            .min(MAX_LIST_LIMIT as u64) as usize;
        let limit = if limit == 0 { MAX_LIST_LIMIT } else { limit };
        let now = (self.now)().max(0);
        let (_, rows) = self
            .mailbox
            .mutate_with(role, move |previous| {
                let mut mailbox = decode_mailbox(previous)?;
                purge_expired(&mut mailbox, now);
                mailbox.letters.sort_by(|left, right| {
                    right.created_time.cmp(&left.created_time).then_with(|| {
                        right
                            .id
                            .parse::<u64>()
                            .unwrap_or(0)
                            .cmp(&left.id.parse::<u64>().unwrap_or(0))
                    })
                });
                let rows = mailbox
                    .letters
                    .iter()
                    .filter(|letter| letter.category == mail_type)
                    .skip(start)
                    .take(limit)
                    .map(mail_row)
                    .collect::<Vec<_>>();
                let payload = encode_mailbox(&mailbox)?;
                Ok((payload, Value::Array(rows)))
            })
            .await
            .map_err(db_error)?;
        Ok(ok(vec![("MailList", rows)]))
    }

    async fn mail_content(&self, role: i64, params: &Value) -> Result<Value, String> {
        let mail_id = positional_mail_id(params)?;
        let now = (self.now)().max(0);
        let (_, content) = self
            .mailbox
            .mutate_with(role, move |previous| {
                let mut mailbox = decode_mailbox(previous)?;
                purge_expired(&mut mailbox, now);
                let content = mailbox
                    .letters
                    .iter()
                    .find(|letter| letter.id == mail_id)
                    .map(|letter| letter.content.clone())
                    .ok_or_else(|| DbError::Mailbox("mail missing or expired".into()))?;
                let payload = encode_mailbox(&mailbox)?;
                Ok((payload, content))
            })
            .await
            .map_err(db_error)?;
        Ok(ok(vec![("Content", Value::String(content.into()))]))
    }

    async fn mark_read(&self, role: i64, params: &Value) -> Result<Value, String> {
        let mail_id = positional_mail_id(params)?;
        let now = (self.now)().max(0);
        self.mailbox
            .mutate_with(role, move |previous| {
                let mut mailbox = decode_mailbox(previous)?;
                purge_expired(&mut mailbox, now);
                let letter = mailbox
                    .letters
                    .iter_mut()
                    .find(|letter| letter.id == mail_id)
                    .ok_or_else(|| DbError::Mailbox("mail missing or expired".into()))?;
                letter.read = true;
                let payload = encode_mailbox(&mailbox)?;
                Ok((payload, ()))
            })
            .await
            .map_err(db_error)?;
        Ok(ok(vec![]))
    }

    async fn delete_mail(&self, role: i64, params: &Value) -> Result<Value, String> {
        let mut ids = mail_ids(params)?;
        ids.sort();
        ids.dedup();
        let now = (self.now)().max(0);
        self.mailbox
            .mutate_with(role, move |previous| {
                let mut mailbox = decode_mailbox(previous)?;
                purge_expired(&mut mailbox, now);
                if ids
                    .iter()
                    .any(|id| !mailbox.letters.iter().any(|letter| &letter.id == id))
                {
                    return Err(DbError::Mailbox("mail missing or expired".into()));
                }
                if ids.iter().any(|id| {
                    mailbox
                        .letters
                        .iter()
                        .any(|letter| &letter.id == id && !letter.claimed)
                }) {
                    return Err(DbError::Mailbox("mail has unclaimed attachments".into()));
                }
                mailbox.letters.retain(|letter| !ids.contains(&letter.id));
                let payload = encode_mailbox(&mailbox)?;
                Ok((payload, ()))
            })
            .await
            .map_err(db_error)?;
        Ok(ok(vec![]))
    }

    async fn sync_mail(&self, role: i64) -> Result<Value, String> {
        self.notify_pending(role).await?;
        Ok(ok(vec![]))
    }

    fn push_notice(&self, role: i64) {
        if let Some(account) = self.active.account_for_role(role) {
            self.pushes.push(
                &account,
                MAIL_SERVICE,
                "newMailNotice",
                Value::Map(Vec::new()),
            );
        }
    }
}

fn validate_attachments(
    data: Option<&ro3_data::GameData>,
    attachments: &[MailAttachment],
) -> Result<(), String> {
    if attachments.is_empty() {
        return Ok(());
    }
    let data = data.ok_or_else(|| "game data is required for mail attachments".to_string())?;
    let mut seen = BTreeMap::<i32, i64>::new();
    for attachment in attachments {
        if attachment.entry <= 0
            || attachment.count <= 0
            || attachment.count > i64::from(i32::MAX)
            || (attachment.entry != 100
                && data
                    .row("ItemConfig", i64::from(attachment.entry))
                    .is_none())
        {
            return Err("bad mail attachment".into());
        }
        let total = seen.entry(attachment.entry).or_default();
        *total = total
            .checked_add(attachment.count)
            .filter(|total| *total <= i64::from(i32::MAX))
            .ok_or_else(|| "bad mail attachment".to_string())?;
    }
    Ok(())
}

fn grant_snapshot_item(
    data: &ro3_data::GameData,
    items: &mut Vec<ro3_db::ItemRow>,
    snapshot: &ro3_db::ItemSnapshot,
) -> Result<(), i32> {
    let row = data
        .row("ItemConfig", i64::from(snapshot.entry))
        .ok_or(151)?;
    let stack_limit = ro3_data::int(row, "_iStackLimit").max(1) as i32;
    let item_type = ro3_data::int(row, "_iType") as i32;
    let pack = data
        .table("BackpackConfig")
        .iter()
        .filter(|(key, row)| {
            key.parse::<i32>().is_ok()
                && ro3_data::numbers(row, "_iTabContent").contains(&(item_type as f64))
        })
        .min_by_key(|(key, _)| key.parse::<i32>().unwrap_or(i32::MAX))
        .and_then(|(key, _)| key.parse::<i32>().ok())
        .unwrap_or(1);
    let capacity = data
        .row("BackpackConfig", i64::from(pack))
        .map(|row| ro3_data::int(row, "_iTabCapacity"))
        .unwrap_or(0);
    if capacity <= 0
        || items
            .iter()
            .filter(|item| item.grid == 0 && item.pack == pack)
            .count() as i64
            >= capacity
    {
        return Err(154);
    }
    if snapshot.stack > stack_limit {
        return Err(82);
    }
    let guid = items.iter().map(|item| item.guid).max().unwrap_or(0) + 1;
    let sort = items
        .iter()
        .filter(|item| item.pack == pack)
        .map(|item| item.sort)
        .max()
        .unwrap_or(0)
        + 1;
    items.push(snapshot.clone().into_item(guid, pack, sort));
    Ok(())
}

fn grant_mail_item(
    data: &ro3_data::GameData,
    items: &mut Vec<ro3_db::ItemRow>,
    entry: i32,
    mut count: i64,
    mut bound: i64,
) -> Result<(), i32> {
    let row = data.row("ItemConfig", i64::from(entry)).ok_or(151)?;
    let stack_limit = ro3_data::int(row, "_iStackLimit").max(1) as i32;
    let item_type = ro3_data::int(row, "_iType") as i32;
    let pack = data
        .table("BackpackConfig")
        .iter()
        .filter(|(key, row)| {
            key.parse::<i32>().is_ok()
                && ro3_data::numbers(row, "_iTabContent").contains(&(item_type as f64))
        })
        .min_by_key(|(key, _)| key.parse::<i32>().unwrap_or(i32::MAX))
        .and_then(|(key, _)| key.parse::<i32>().ok())
        .unwrap_or(1);
    while count > 0 {
        let bind = bound > 0;
        if bind {
            bound -= 1;
        }
        if !bind {
            if let Some(stack) = items.iter_mut().find(|item| {
                item.grid == 0
                    && item.entry == entry
                    && item.stack < stack_limit
                    && item.attrs.is_empty()
                    && item.enchantments.is_empty()
                    && item.expire_tm == 0
                    && item.bind_type == 0
                    && !item.is_locked
            }) {
                let moved = i64::from(stack_limit - stack.stack).min(count);
                stack.stack += moved as i32;
                count -= moved;
                continue;
            }
        }
        let capacity = data
            .row("BackpackConfig", i64::from(pack))
            .map(|row| ro3_data::int(row, "_iTabCapacity"))
            .unwrap_or(0);
        if capacity <= 0
            || items
                .iter()
                .filter(|item| item.grid == 0 && item.pack == pack)
                .count() as i64
                >= capacity
        {
            return Err(154);
        }
        let moved = i64::from(stack_limit).min(count);
        let guid = items
            .iter()
            .map(|item| item.guid)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or(82)?;
        let sort = items
            .iter()
            .filter(|item| item.pack == pack)
            .map(|item| item.sort)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or(82)?;
        items.push(ro3_db::ItemRow {
            guid,
            entry,
            stack: moved as i32,
            pack,
            sort,
            expire_tm: 0,
            is_locked: false,
            bind_type: i32::from(bind),
            bind_expire: 0,
            attrs: Default::default(),
            enchantments: Default::default(),
            grid: 0,
        });
        count -= moved;
    }
    Ok(())
}

fn decode_mailbox(previous: Option<Vec<u8>>) -> Result<Mailbox, DbError> {
    let Some(payload) = previous.filter(|bytes| !bytes.is_empty()) else {
        return Ok(Mailbox::default());
    };
    let mut mailbox: Mailbox = serde_json::from_slice(&payload)
        .map_err(|error| DbError::Mailbox(format!("corrupt mailbox json: {error}")))?;
    validate_mailbox(&mut mailbox)?;
    Ok(mailbox)
}

fn validate_mailbox(mailbox: &mut Mailbox) -> Result<(), DbError> {
    let mut source_key_by_id = std::collections::HashMap::new();
    for (source_key, mail_id) in &mailbox.source_keys {
        if source_key.is_empty() || source_key.len() > 256 {
            return Err(DbError::Mailbox("invalid mail source key".into()));
        }
        let id = mail_id
            .parse::<u64>()
            .map_err(|_| DbError::Mailbox("invalid mail source key id".into()))?;
        if id == 0 || id > mailbox.next_id {
            return Err(DbError::Mailbox("invalid mail source key id".into()));
        }
        if source_key_by_id
            .insert(mail_id.clone(), source_key.clone())
            .is_some()
        {
            return Err(DbError::Mailbox("duplicate mail source key id".into()));
        }
    }
    let mut seen = std::collections::HashSet::new();
    let mut seen_source_keys = std::collections::HashSet::new();
    let mut max_id = 0_u64;
    for letter in &mailbox.letters {
        if letter.id.is_empty() || !seen.insert(letter.id.clone()) {
            return Err(DbError::Mailbox("duplicate or empty mail id".into()));
        }
        if let Some(source_key) = source_key_by_id.get(&letter.id) {
            if letter.source_key != *source_key {
                return Err(DbError::Mailbox("conflicting mail source key".into()));
            }
        }
        if !letter.source_key.is_empty() {
            if letter.source_key.len() > 256 || !seen_source_keys.insert(letter.source_key.clone())
            {
                return Err(DbError::Mailbox(
                    "duplicate or invalid mail source key".into(),
                ));
            }
            match mailbox.source_keys.entry(letter.source_key.clone()) {
                std::collections::btree_map::Entry::Vacant(entry) => {
                    // Mailboxes written before SourceKeys existed are migrated
                    // before expiry purges their keyed letters.
                    entry.insert(letter.id.clone());
                }
                std::collections::btree_map::Entry::Occupied(entry)
                    if entry.get() == &letter.id => {}
                std::collections::btree_map::Entry::Occupied(_) => {
                    return Err(DbError::Mailbox("conflicting mail source key".into()));
                }
            }
        }
        let id = letter
            .id
            .parse::<u64>()
            .map_err(|_| DbError::Mailbox("mail id is not numeric".into()))?;
        max_id = max_id.max(id);
        let supported_sender = match letter.category {
            SYSTEM_MAIL_CATEGORY => letter.sender == "RO3" && letter.sender_id == "0",
            GUILD_MAIL_CATEGORY => {
                !letter.sender.trim().is_empty()
                    && letter.sender_id.parse::<i64>().is_ok_and(|id| id > 0)
            }
            _ => false,
        };
        if !supported_sender || letter.important_type != 0 {
            return Err(DbError::Mailbox("unsupported mail fields".into()));
        }
        if letter.created_time < 0
            || letter.remove_time < 0
            || (letter.remove_time != 0 && letter.remove_time <= letter.created_time)
        {
            return Err(DbError::Mailbox("invalid mail times".into()));
        }
        if letter.template_id < 0
            || (letter.template_id == 0 && validate_text(&letter.title, &letter.content).is_err())
        {
            return Err(DbError::Mailbox("invalid mail text".into()));
        }
        if letter.attachments.iter().any(|attachment| {
            attachment.entry <= 0 || attachment.count <= 0 || attachment.count > i64::from(i32::MAX)
        }) {
            return Err(DbError::Mailbox("invalid mail attachments".into()));
        }
    }
    if mailbox.next_id < max_id {
        return Err(DbError::Mailbox(
            "NextId is below an existing mail id".into(),
        ));
    }
    Ok(())
}

fn encode_mailbox(mailbox: &Mailbox) -> Result<Vec<u8>, DbError> {
    serde_json::to_vec(mailbox)
        .map_err(|error| DbError::Mailbox(format!("cannot encode mailbox: {error}")))
}

fn purge_expired(mailbox: &mut Mailbox, now: i64) {
    mailbox.letters.retain(|letter| {
        letter.remove_time == 0
            || now < letter.remove_time
            || letter.retain_until_claimed && !letter.claimed
    });
}

fn validate_text(title: &str, content: &str) -> Result<(), String> {
    if title.trim().is_empty()
        || content.trim().is_empty()
        || title.chars().count() > MAX_TITLE_CHARS
        || content.chars().count() > MAX_CONTENT_CHARS
    {
        return Err("bad mail request".into());
    }
    Ok(())
}

fn abstract_of(content: &str) -> String {
    let mut result: String = content.chars().take(ABSTRACT_CHARS).collect();
    if content.chars().count() > ABSTRACT_CHARS {
        result.push('…');
    }
    result
}

fn mail_row(letter: &Letter) -> Value {
    let data = ro3_proto::romsg::MailItemList {
        items: letter
            .attachments
            .iter()
            .enumerate()
            .filter_map(|(index, _attachment)| {
                letter
                    .item_snapshots
                    .get(index)
                    .cloned()
                    .flatten()
                    .map(|item| mail_item_base_info(&item))
            })
            .collect(),
    };
    let language = ro3_proto::romsg::LanguageData {
        param: letter
            .content_params
            .iter()
            .map(|param| match param {
                MailContentParam::Text(text) => ro3_proto::romsg::LanguageParam {
                    tp: ro3_proto::romsg::LanguageParamType::Str as i32,
                    str_param: text.clone(),
                    ..Default::default()
                },
                MailContentParam::Number(number) => ro3_proto::romsg::LanguageParam {
                    tp: ro3_proto::romsg::LanguageParamType::Int as i32,
                    int_param: *number,
                    ..Default::default()
                },
            })
            .collect(),
    };
    let mut params = vec![
        (key("haveRead"), Value::Boolean(letter.read)),
        (key("giftReceived"), Value::Boolean(letter.claimed)),
        (key("important_type"), Value::Integer(0.into())),
    ];
    if letter.template_id > 0 {
        params.push((key("cfg_id"), Value::Integer(letter.template_id.into())));
    }
    if !letter.raw_content_params.is_empty() {
        params.push((
            key("content_params"),
            Value::Binary(letter.raw_content_params.clone()),
        ));
    } else if !letter.content_params.is_empty() {
        params.push((
            key("content_params"),
            Value::Binary(language.encode_to_vec()),
        ));
    }
    if !data.items.is_empty() {
        params.push((key("items"), Value::Binary(data.encode_to_vec())));
    }
    let row = vec![
        (key("MailId"), Value::String(letter.id.clone().into())),
        (
            key("CreatedTime"),
            Value::Integer(letter.created_time.into()),
        ),
        (key("RemoveTime"), Value::Integer(letter.remove_time.into())),
        (
            key("MailType"),
            Value::Integer(i64::from(letter.category).into()),
        ),
        (key("Title"), Value::String(letter.title.clone().into())),
        (key("SrcName"), Value::String(letter.sender.clone().into())),
        (key("SrcId"), Value::String(letter.sender_id.clone().into())),
        (
            key("Abstract"),
            Value::String(letter.abstract_text.clone().into()),
        ),
        (key("Content"), Value::String(letter.content.clone().into())),
        (key("Params"), Value::Map(params)),
    ];
    Value::Map(row)
}

fn mail_item_base_info(item: &ro3_db::ItemSnapshot) -> ro3_proto::romsg::ItemBaseInfo {
    ro3_proto::romsg::ItemBaseInfo {
        item_entry: item.entry,
        stack: item.stack,
        expire_tm: item.expire_tm,
        is_locked: item.is_locked,
        item_infos: item
            .attrs
            .iter()
            .map(|(&id, &value)| {
                (
                    id,
                    ro3_proto::romsg::ItemAttrValue {
                        val: Some(ro3_proto::romsg::item_attr_value::Val::LongVal(value)),
                    },
                )
            })
            .collect(),
        item_bind_info: (item.bind_type != 0 || item.bind_expire != 0).then_some(
            ro3_proto::romsg::ItemBindInfo {
                item_bind_type: item.bind_type,
                expire_time_stamp: item.bind_expire,
            },
        ),
        enchantment: item
            .enchantments
            .iter()
            .map(|(&id, installed)| {
                (
                    id,
                    ro3_proto::romsg::EnchantAttr {
                        attr: installed.attr.clone(),
                        get_time: installed.get_time,
                    },
                )
            })
            .collect(),
        ..Default::default()
    }
}

fn ok(entries: Vec<(&str, Value)>) -> Value {
    let mut entries: Vec<(Value, Value)> = entries
        .into_iter()
        .map(|(name, value)| (key(name), value))
        .collect();
    entries.insert(0, (key("Ret"), crate::msgpack::ret(true, "")));
    Value::Map(entries)
}

fn request_uid(params: &Value) -> Option<i64> {
    if let Some(value) = map_get(params, "Uid") {
        return parse_uid(value);
    }
    params
        .as_array()
        .and_then(|items| items.first())
        .and_then(parse_uid)
}

fn parse_uid(value: &Value) -> Option<i64> {
    match value {
        Value::String(text) => text.as_str()?.parse().ok(),
        Value::Integer(number) => number.as_i64(),
        _ => None,
    }
    .filter(|id| *id > 0)
}

fn optional_u64(params: &Value, name: &str) -> Result<Option<u64>, String> {
    match map_get(params, name) {
        None => Ok(None),
        Some(value) => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| "bad list range".to_string()),
    }
}

fn positional_mail_id(params: &Value) -> Result<String, String> {
    params
        .as_array()
        .and_then(|items| items.get(1))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .ok_or_else(|| "bad mail ids".into())
}

fn mail_ids(params: &Value) -> Result<Vec<String>, String> {
    let Some(value) = map_get(params, "MailIds") else {
        return Err("bad mail ids".into());
    };
    let Some(items) = value.as_array() else {
        return Err("bad mail ids".into());
    };
    if items.is_empty() {
        return Err("bad mail ids".into());
    }
    items
        .iter()
        .map(|item| {
            item.as_str()
                .filter(|id| !id.is_empty())
                .map(str::to_string)
                .ok_or_else(|| "bad mail ids".to_string())
        })
        .collect()
}

fn db_error(error: DbError) -> String {
    error.to_string()
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MicroSessionData;
    use parking_lot::Mutex;
    use prost::Message;
    use ro3_db::{DbConfig, NewRole, Spawn};
    use ro3_net::Outbound;
    use ro3_proto::phonest::MsPush;
    use rusqlite::OptionalExtension;
    use std::net::SocketAddr;
    use std::sync::atomic::{AtomicU64, Ordering};
    use tokio::sync::mpsc;

    static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(1);

    fn temp_root() -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("ro3-mail-{}-{nanos}-{seq}", std::process::id()))
    }

    struct Fixture {
        _root: std::path::PathBuf,
        roles: Arc<RoleStore>,
        active: ActiveRoles,
        pushes: PushHub,
        service: MailService,
        now: Arc<Mutex<i64>>,
    }

    impl Fixture {
        async fn new() -> Self {
            let root = temp_root();
            std::fs::create_dir_all(&root).unwrap();
            let db = Arc::new(Db::open(DbConfig::new(root.join("mail.db"))).unwrap());
            let roles = Arc::new(RoleStore::new(db.clone(), 6));
            let active = ActiveRoles::default();
            let pushes = PushHub::default();
            let now = Arc::new(Mutex::new(1_800_000_000));
            let service = MailService::with_clock(
                db.clone(),
                roles.clone(),
                active.clone(),
                pushes.clone(),
                {
                    let now = now.clone();
                    Arc::new(move || *now.lock())
                },
            );
            Self {
                _root: root,
                roles,
                active,
                pushes,
                service,
                now,
            }
        }

        fn with_attachment_data(mut self) -> Self {
            let config = self._root.join("config");
            std::fs::create_dir_all(&config).unwrap();
            for (name, value) in [
                (
                    "ItemConfig",
                    serde_json::json!({
                        "501": {"_iID": 501, "_iType": 2, "_iStackLimit": 10},
                        "7": {"_iID": 7, "_iType": 1}
                    }),
                ),
                (
                    "MailConfig",
                    serde_json::json!({
                        "1017": {"_iID": 1017, "_iTimerMethod": 0, "_kTimes": 30},
                        "1018": {"_iID": 1018, "_iTimerMethod": 0, "_kTimes": 30},
                        "2000": {"_iID": 2000, "_iTimerMethod": 1, "_kTimes": 30}
                    }),
                ),
                (
                    "BackpackConfig",
                    serde_json::json!({"1": {"_iID": 1, "_iTabCapacity": 10, "_iTabContent": [2]}}),
                ),
                (
                    "BaseLvConfig",
                    serde_json::json!({
                        "1": {"_iID": 1, "_iBaseExp": 100, "_iStatusPoint": 3},
                        "2": {"_iID": 2, "_iBaseExp": 1000, "_iStatusPoint": 3}
                    }),
                ),
                (
                    "BaseLvLimitConfig",
                    serde_json::json!({"10001": {"_iID": 10001, "_iBaseLimit": 99}}),
                ),
                (
                    "JobLvConfig",
                    serde_json::json!({"101": {"_iID": 101, "_iMaxJobLv": 10, "_iJobeExp": 100}}),
                ),
            ] {
                std::fs::write(
                    config.join(format!("{name}.json")),
                    serde_json::to_vec(&value).unwrap(),
                )
                .unwrap();
            }
            self.service = self
                .service
                .clone()
                .with_game_data(Arc::new(ro3_data::GameData::load(&self._root)));
            self
        }

        async fn role(&self, account: &str, name: &str) -> i64 {
            self.roles
                .create(NewRole {
                    account,
                    area: 1,
                    name,
                    sex: 1,
                    career: 1000,
                    hair: 0,
                    spawn: Spawn::default(),
                })
                .await
                .unwrap()
                .id
        }

        fn connection(&self, account: &str) -> MicroConnection {
            MicroConnection {
                id: 1,
                remote: "127.0.0.1:1234".parse::<SocketAddr>().unwrap(),
                session: Arc::new(Mutex::new(MicroSessionData {
                    handshake_token: 0,
                    account: Some(account.into()),
                    ..Default::default()
                })),
            }
        }

        fn restarted_service(&self) -> MailService {
            MailService::with_clock(
                self.roles.db().clone(),
                self.roles.clone(),
                self.active.clone(),
                self.pushes.clone(),
                {
                    let now = self.now.clone();
                    Arc::new(move || *now.lock())
                },
            )
            .with_game_data(Arc::new(ro3_data::GameData::load(&self._root)))
        }

        async fn call(&self, account: &str, method: &str, params: Value) -> Value {
            self.service
                .invoke(&self.connection(account), method, &params)
                .await
                .unwrap()
        }
    }

    fn params(uid: i64, extra: Vec<(&str, Value)>) -> Value {
        let mut values = vec![(key("Uid"), Value::String(uid.to_string().into()))];
        values.extend(extra.into_iter().map(|(name, value)| (key(name), value)));
        Value::Map(values)
    }

    fn list_count(value: &Value) -> usize {
        map_get(value, "MailList")
            .and_then(Value::as_array)
            .map(Vec::len)
            .unwrap_or_default()
    }

    #[tokio::test]
    async fn system_mail_list_read_delete_are_durable() {
        let fixture = Fixture::new().await;
        let role = fixture.role("mailer", "Mailer").await;
        fixture.active.bind(1, "mailer".into(), role);
        let conn = fixture.connection("mailer");

        assert_eq!(
            list_count(
                &fixture
                    .call("mailer", "getUserMailList", params(role, vec![]))
                    .await
            ),
            0
        );
        let id = fixture
            .service
            .deliver_system_mail(role, "维护".into(), "服务器将在一分钟后重启。".into())
            .await
            .unwrap();
        let persisted = fixture.service.mailbox.load(role).await.unwrap().unwrap();
        let persisted: serde_json::Value = serde_json::from_slice(&persisted).unwrap();
        assert!(persisted["Letters"][0].get("Abstract").is_some());
        assert!(persisted["Letters"][0].get("AbstractText").is_none());
        let listed = fixture
            .call("mailer", "getUserMailList", params(role, vec![]))
            .await;
        assert_eq!(list_count(&listed), 1);
        assert_eq!(
            map_get(
                map_get(&listed, "MailList")
                    .unwrap()
                    .as_array()
                    .unwrap()
                    .first()
                    .unwrap(),
                "MailId"
            ),
            Some(&Value::String(id.clone().into()))
        );

        let content = fixture
            .service
            .invoke(
                &conn,
                "getMailContent",
                &Value::Array(vec![
                    Value::String(role.to_string().into()),
                    Value::String(id.clone().into()),
                ]),
            )
            .await
            .unwrap();
        assert_eq!(
            map_get(&content, "Content").and_then(Value::as_str),
            Some("服务器将在一分钟后重启。")
        );

        fixture
            .service
            .invoke(
                &conn,
                "setMailHaveRead",
                &Value::Array(vec![
                    Value::String(role.to_string().into()),
                    Value::String(id.clone().into()),
                ]),
            )
            .await
            .unwrap();
        let listed = fixture
            .call("mailer", "getUserMailList", params(role, vec![]))
            .await;
        let row = map_get(&listed, "MailList")
            .unwrap()
            .as_array()
            .unwrap()
            .first()
            .unwrap();
        assert_eq!(
            map_get(map_get(row, "Params").unwrap(), "haveRead"),
            Some(&Value::Boolean(true))
        );

        fixture
            .call(
                "mailer",
                "deleteMail",
                params(
                    role,
                    vec![("MailIds", Value::Array(vec![Value::String(id.into())]))],
                ),
            )
            .await;
        assert_eq!(
            list_count(
                &fixture
                    .call("mailer", "getUserMailList", params(role, vec![]))
                    .await
            ),
            0
        );

        drop(fixture);
    }

    #[tokio::test]
    async fn ids_stay_monotonic_and_expiry_is_lazy() {
        let fixture = Fixture::new().await;
        let role = fixture.role("mailer", "Mailer").await;
        fixture.active.bind(1, "mailer".into(), role);
        let first = fixture
            .service
            .deliver_system_mail(role, "一".into(), "内容".into())
            .await
            .unwrap();
        let second = fixture
            .service
            .deliver_system_mail(role, "二".into(), "内容".into())
            .await
            .unwrap();
        assert!(second.parse::<u64>().unwrap() > first.parse::<u64>().unwrap());
        *fixture.now.lock() += MAIL_TTL_SECONDS;
        assert_eq!(
            list_count(
                &fixture
                    .call("mailer", "getUserMailList", params(role, vec![]))
                    .await
            ),
            0
        );
    }

    #[tokio::test]
    async fn list_pagination_and_delete_are_atomic() {
        let fixture = Fixture::new().await;
        let role = fixture.role("mailer", "Mailer").await;
        fixture.active.bind(1, "mailer".into(), role);
        let mut ids = Vec::new();
        for index in 0..3 {
            ids.push(
                fixture
                    .service
                    .deliver_system_mail(role, format!("邮件{index}"), "内容".into())
                    .await
                    .unwrap(),
            );
        }
        let page = fixture
            .call(
                "mailer",
                "getUserMailList",
                params(
                    role,
                    vec![
                        ("Start", Value::Integer(1.into())),
                        ("Limit", Value::Integer(1.into())),
                    ],
                ),
            )
            .await;
        assert_eq!(list_count(&page), 1);
        let row = map_get(&page, "MailList")
            .unwrap()
            .as_array()
            .unwrap()
            .first()
            .unwrap();
        assert_eq!(
            map_get(row, "MailId").and_then(Value::as_str),
            Some(ids[1].as_str())
        );

        let error = fixture
            .service
            .invoke(
                &fixture.connection("mailer"),
                "deleteMail",
                &params(
                    role,
                    vec![(
                        "MailIds",
                        Value::Array(vec![
                            Value::String(ids[0].clone().into()),
                            Value::String("missing".into()),
                        ]),
                    )],
                ),
            )
            .await
            .unwrap_err();
        assert!(error.contains("mail missing or expired"));
        assert_eq!(
            list_count(
                &fixture
                    .call("mailer", "getUserMailList", params(role, vec![]))
                    .await
            ),
            3
        );

        fixture
            .call(
                "mailer",
                "deleteMail",
                params(
                    role,
                    vec![(
                        "MailIds",
                        Value::Array(vec![
                            Value::String(ids[0].clone().into()),
                            Value::String(ids[0].clone().into()),
                        ]),
                    )],
                ),
            )
            .await;
        assert_eq!(
            list_count(
                &fixture
                    .call("mailer", "getUserMailList", params(role, vec![]))
                    .await
            ),
            2
        );
    }

    #[tokio::test]
    async fn guild_mail_uses_category_three_and_filters_lists_by_category() {
        let fixture = Fixture::new().await;
        let role = fixture.role("mailer", "Mailer").await;
        let sender = fixture.role("sender", "GuildLeader").await;
        fixture.active.bind(1, "mailer".into(), role);
        fixture
            .service
            .deliver_system_mail(role, "System".into(), "system body".into())
            .await
            .unwrap();
        let id = fixture
            .service
            .deliver_guild_mail(
                role,
                "Guild".into(),
                "guild body".into(),
                "GuildLeader".into(),
                sender,
            )
            .await
            .unwrap();
        assert!(fixture
            .service
            .deliver_guild_mail(role, "Guild".into(), "bad".into(), String::new(), sender)
            .await
            .is_err());
        let system = fixture
            .call("mailer", "getUserMailList", params(role, vec![]))
            .await;
        assert_eq!(list_count(&system), 1);
        let guild = fixture
            .call(
                "mailer",
                "getUserMailList",
                params(
                    role,
                    vec![("MailType", Value::Integer(GUILD_MAIL_CATEGORY.into()))],
                ),
            )
            .await;
        assert_eq!(list_count(&guild), 1);
        let row = map_get(&guild, "MailList")
            .unwrap()
            .as_array()
            .unwrap()
            .first()
            .unwrap();
        assert_eq!(
            map_get(row, "MailId"),
            Some(&Value::String(id.clone().into()))
        );
        assert_eq!(
            map_get(row, "MailType"),
            Some(&Value::Integer(GUILD_MAIL_CATEGORY.into()))
        );
        assert_eq!(
            map_get(row, "SrcName").and_then(Value::as_str),
            Some("GuildLeader")
        );
        assert_eq!(
            map_get(row, "SrcId").and_then(Value::as_str),
            Some(sender.to_string().as_str())
        );
        let persisted = fixture.service.mailbox.load(role).await.unwrap().unwrap();
        let persisted: serde_json::Value = serde_json::from_slice(&persisted).unwrap();
        let letter = persisted["Letters"]
            .as_array()
            .unwrap()
            .iter()
            .find(|letter| letter["Id"] == id.as_str())
            .unwrap();
        assert_eq!(letter["Category"], 3);
        assert_eq!(letter["Sender"], "GuildLeader");
        assert_eq!(letter["SenderId"], sender.to_string());
    }

    #[tokio::test]
    async fn concurrent_deliveries_do_not_lose_mail() {
        let fixture = Fixture::new().await;
        let role = fixture.role("mailer", "Mailer").await;
        fixture.active.bind(1, "mailer".into(), role);
        let mut tasks = Vec::new();
        for index in 0..20 {
            let service = fixture.service.clone();
            tasks.push(tokio::spawn(async move {
                service
                    .deliver_system_mail(role, format!("邮件{index}"), "内容".into())
                    .await
                    .unwrap()
            }));
        }
        let mut ids = std::collections::HashSet::new();
        for task in tasks {
            assert!(ids.insert(task.await.unwrap()));
        }
        assert_eq!(ids.len(), 20);
        assert_eq!(
            list_count(
                &fixture
                    .call("mailer", "getUserMailList", params(role, vec![]))
                    .await
            ),
            20
        );
    }

    #[tokio::test]
    async fn corrupt_mailbox_is_not_silently_replaced() {
        let fixture = Fixture::new().await;
        let role = fixture.role("mailer", "Mailer").await;
        fixture
            .service
            .mailbox
            .mutate(role, |_| Ok(b"not-json".to_vec()))
            .await
            .unwrap();
        let error = fixture
            .service
            .deliver_system_mail(role, "标题".into(), "内容".into())
            .await
            .unwrap_err();
        assert!(error.contains("corrupt mailbox json"));
    }

    #[tokio::test]
    async fn offline_notice_is_queued_and_flushed_on_register() {
        let fixture = Fixture::new().await;
        let role = fixture.role("mailer", "Mailer").await;
        fixture.active.bind(1, "mailer".into(), role);
        fixture
            .service
            .deliver_system_mail(role, "标题".into(), "内容".into())
            .await
            .unwrap();
        fixture
            .service
            .deliver_system_mail(role, "标题二".into(), "内容二".into())
            .await
            .unwrap();

        let (tx, mut rx) = mpsc::channel(8);
        let channel = ro3_net::ChannelHandle::test_channel(tx);
        channel.enable_encryption(vec![7; 16]);
        assert!(matches!(
            rx.recv().await,
            Some(Outbound::EnableEncryption(_))
        ));
        fixture.pushes.register("mailer".into(), 1, channel);
        let Outbound::Frame { index, body, .. } = rx.recv().await.unwrap() else {
            panic!("expected MsPush frame");
        };
        assert_eq!(index, 35);
        let push = MsPush::decode(body.as_ref()).unwrap();
        assert_eq!(push.service, MAIL_SERVICE);
        assert_eq!(push.method, "newMailNotice");
        let params = crate::msgpack::decode(push.params.as_deref().unwrap_or_default()).unwrap();
        assert!(matches!(params, Value::Map(items) if items.is_empty()));
        assert!(rx.try_recv().is_err(), "offline notices should coalesce");
    }

    #[tokio::test]
    async fn attachment_claim_is_atomic_idempotent_and_changes_progression() {
        let fixture = Fixture::new().await.with_attachment_data();
        let role = fixture.role("mailer", "Mailer").await;
        let id = fixture
            .service
            .deliver_system_mail_with_attachments(
                role,
                "奖励".into(),
                "领取奖励".into(),
                vec![
                    MailAttachment {
                        entry: 501,
                        count: 2,
                    },
                    MailAttachment { entry: 7, count: 5 },
                    MailAttachment {
                        entry: 100,
                        count: 100,
                    },
                ],
            )
            .await
            .unwrap();
        let delete = params(
            role,
            vec![(
                "MailIds",
                Value::Array(vec![Value::String(id.clone().into())]),
            )],
        );
        assert!(fixture.service.delete_mail(role, &delete).await.is_err());

        let claimed = fixture
            .service
            .claim(role, vec![id.clone()], 1_800_000_000)
            .await
            .unwrap();
        assert!(claimed.levelled);
        assert_eq!((claimed.level, claimed.exp), (2, 0));
        assert_eq!(claimed.items[0].entry, 501);
        assert_eq!(claimed.items[0].stack, 2);
        assert_eq!(claimed.currency, vec![(7, 5)]);
        assert_eq!(
            fixture
                .service
                .claim(role, vec![id.clone()], 1_800_000_000)
                .await,
            Err(150)
        );
        assert_eq!(fixture.roles.get(role).await.unwrap().unwrap().level, 2);
        fixture.service.delete_mail(role, &delete).await.unwrap();
    }

    #[tokio::test]
    async fn failed_attachment_grant_leaves_mail_and_role_unchanged() {
        let fixture = Fixture::new().await.with_attachment_data();
        std::fs::write(
            fixture._root.join("config/BackpackConfig.json"),
            br#"{"1":{"_iID":1,"_iTabCapacity":0,"_iTabContent":[2]}}"#,
        )
        .unwrap();
        let service = MailService::new(
            fixture.roles.db().clone(),
            fixture.roles.clone(),
            fixture.active.clone(),
            fixture.pushes.clone(),
        )
        .with_game_data(Arc::new(ro3_data::GameData::load(&fixture._root)));
        let role = fixture.role("mailer", "Mailer").await;
        let id = service
            .deliver_system_mail_with_attachments(
                role,
                "奖励".into(),
                "领取奖励".into(),
                vec![MailAttachment {
                    entry: 501,
                    count: 1,
                }],
            )
            .await
            .unwrap();
        assert_eq!(service.claim(role, vec![id], 1_800_000_000).await, Err(154));
        assert_eq!(fixture.roles.get(role).await.unwrap().unwrap().level, 1);
        assert!(fixture.roles.load_items(role).await.unwrap().is_empty());
        assert!(fixture.roles.load_currency(role).await.unwrap().is_empty());
        let persisted = fixture.service.mailbox.load(role).await.unwrap().unwrap();
        let persisted: serde_json::Value = serde_json::from_slice(&persisted).unwrap();
        assert_eq!(persisted["Letters"][0]["Claimed"], false);
    }

    #[tokio::test]
    async fn item_snapshot_mail_round_trips_instance_state_and_claims_once() {
        let fixture = Fixture::new().await.with_attachment_data();
        let role = fixture.role("buyer", "Buyer").await;
        fixture.active.bind(1, "buyer".into(), role);
        let role_id = role;
        let snapshot = ro3_db::ItemSnapshot {
            entry: 501,
            stack: 2,
            expire_tm: 2_000_000_000,
            is_locked: true,
            bind_type: 2,
            bind_expire: 2_000_000_001,
            attrs: [(80, 7), (30, 12)].into_iter().collect(),
            enchantments: [(
                9,
                ro3_db::ItemEnchantment {
                    attr: [(1, 4)].into_iter().collect(),
                    get_time: 123,
                },
            )]
            .into_iter()
            .collect(),
        };
        let id = fixture
            .roles
            .db()
            .write(move |conn| {
                let previous = conn
                    .query_row(
                        "SELECT payload FROM mailbox WHERE role_id = ?1",
                        [role_id],
                        |row| row.get::<_, Option<Vec<u8>>>(0),
                    )
                    .optional()?
                    .flatten();
                let mut mailbox = decode_mailbox(previous)?;
                let now = 1_800_000_000_i64;
                let next = mailbox.next_id.saturating_add(1).max(now as u64);
                mailbox.next_id = next;
                let id = next.to_string();
                let source_key = "market:snapshot:test".to_string();
                mailbox.source_keys.insert(source_key.clone(), id.clone());
                mailbox.letters.push(Letter {
                    id: id.clone(),
                    category: SYSTEM_MAIL_CATEGORY,
                    created_time: now,
                    remove_time: 0,
                    title: String::new(),
                    content: String::new(),
                    abstract_text: String::new(),
                    sender: "RO3".into(),
                    sender_id: "0".into(),
                    important_type: 0,
                    read: false,
                    attachments: vec![MailAttachment {
                        entry: 501,
                        count: 2,
                    }],
                    claimed: false,
                    template_id: 1064,
                    content_params: Vec::new(),
                    source_key,
                    retain_until_claimed: true,
                    bind: vec![0],
                    item_snapshots: vec![Some(snapshot.clone())],
                    raw_content_params: Vec::new(),
                });
                let payload = encode_mailbox(&mailbox)?;
                conn.execute(
                    "INSERT INTO mailbox(role_id, payload) VALUES(?1, ?2)
                 ON CONFLICT(role_id) DO UPDATE SET payload = excluded.payload",
                    rusqlite::params![role_id, payload],
                )?;
                Ok(id)
            })
            .await
            .unwrap();
        let listed = fixture
            .call("buyer", "getUserMailList", params(role, vec![]))
            .await;
        let row = map_get(&listed, "MailList")
            .unwrap()
            .as_array()
            .unwrap()
            .first()
            .unwrap();
        let encoded = match map_get(map_get(row, "Params").unwrap(), "items").unwrap() {
            Value::Binary(bytes) => bytes,
            other => panic!("expected binary items, got {other:?}"),
        };
        let goods = ro3_proto::romsg::MailItemList::decode(encoded.as_slice()).unwrap();
        assert_eq!(goods.items.len(), 1);
        assert_eq!(
            goods.items[0].item_infos[&80].val,
            Some(ro3_proto::romsg::item_attr_value::Val::LongVal(7))
        );
        assert_eq!(goods.items[0].enchantment[&9].get_time, 123);
        let claimed = fixture
            .service
            .claim(role, vec![id.clone()], 1_800_000_000)
            .await
            .unwrap();
        assert_eq!(claimed.items.len(), 1);
        assert_eq!(claimed.items[0].stack, 2);
        assert_eq!(claimed.items[0].attrs[&80], 7);
        assert_eq!(claimed.items[0].enchantments[&9].get_time, 123);
        assert!(claimed.items[0].is_locked);
        assert_eq!(fixture.roles.load_items(role).await.unwrap(), claimed.items);
        assert_eq!(
            fixture.service.claim(role, vec![id], 1_800_000_000).await,
            Err(150)
        );
    }

    #[tokio::test]
    async fn template_mail_persists_cfg_id_and_language_params() {
        let fixture = Fixture::new().await.with_attachment_data();
        let role = fixture.role("founder", "Founder").await;
        fixture
            .service
            .deliver_template_mail(
                role,
                1017,
                vec![
                    MailContentParam::Text("Helpers".into()),
                    MailContentParam::Number(3),
                ],
                Vec::new(),
            )
            .await
            .unwrap();
        let persisted = fixture.service.mailbox.load(role).await.unwrap().unwrap();
        let persisted: serde_json::Value = serde_json::from_slice(&persisted).unwrap();
        assert_eq!(persisted["Letters"][0]["TemplateId"], 1017);
        assert_eq!(persisted["Letters"][0]["Title"], "");
        assert_eq!(
            persisted["Letters"][0]["RemoveTime"],
            1_800_000_000 + 30 * 86_400
        );
        fixture.active.bind(1, "founder".into(), role);
        let conn = fixture.connection("founder");
        let list = fixture
            .service
            .invoke(&conn, "getUserMailList", &params(role, vec![]))
            .await
            .unwrap();
        let rows = crate::msgpack::map_get(&list, "MailList")
            .unwrap()
            .as_array()
            .unwrap();
        let row = &rows[0];
        let params = crate::msgpack::map_get(row, "Params").unwrap();
        assert_eq!(
            crate::msgpack::map_get(params, "cfg_id").unwrap().as_i64(),
            Some(1017)
        );
        let bytes = crate::msgpack::map_get(params, "content_params")
            .unwrap()
            .as_slice()
            .unwrap();
        let language = ro3_proto::romsg::LanguageData::decode(bytes).unwrap();
        assert_eq!(language.param.len(), 2);
        assert_eq!(language.param[0].str_param, "Helpers");
        assert_eq!(language.param[1].int_param, 3);
        assert!(fixture
            .service
            .deliver_template_mail(role, 9999, vec![], vec![])
            .await
            .is_err());
        assert!(fixture
            .service
            .deliver_template_mail(role, 2000, vec![], vec![])
            .await
            .is_err());
        assert_eq!(
            fixture
                .service
                .mailbox
                .load(role)
                .await
                .unwrap()
                .map(|bytes| {
                    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                    value["Letters"].as_array().unwrap().len()
                }),
            Some(1)
        );
    }

    #[tokio::test]
    async fn template_mail_source_key_is_idempotent() {
        let fixture = Fixture::new().await.with_attachment_data();
        let role = fixture.role("founder", "Founder").await;
        let first = fixture
            .service
            .deliver_template_mail_with_source_key(
                role,
                1017,
                vec![],
                vec![],
                "guild-caravan:rollover:1:100:0:900".into(),
            )
            .await
            .unwrap();
        let repeated = fixture
            .service
            .deliver_template_mail_with_source_key(
                role,
                1017,
                vec![],
                vec![],
                "guild-caravan:rollover:1:100:0:900".into(),
            )
            .await
            .unwrap();
        assert_eq!(first, repeated);
        let other = fixture
            .service
            .deliver_template_mail_with_source_key(
                role,
                1017,
                vec![],
                vec![],
                "guild-caravan:rollover:1:101:0:900".into(),
            )
            .await
            .unwrap();
        assert_ne!(first, other);
        let persisted = fixture.service.mailbox.load(role).await.unwrap().unwrap();
        let persisted: serde_json::Value = serde_json::from_slice(&persisted).unwrap();
        let letters = persisted["Letters"].as_array().unwrap();
        assert_eq!(letters.len(), 2);
        assert_eq!(
            letters[0]["SourceKey"],
            "guild-caravan:rollover:1:100:0:900"
        );
        assert_eq!(
            letters[1]["SourceKey"],
            "guild-caravan:rollover:1:101:0:900"
        );
        assert_eq!(
            persisted["SourceKeys"]["guild-caravan:rollover:1:100:0:900"],
            first
        );
        assert_eq!(
            persisted["SourceKeys"]["guild-caravan:rollover:1:101:0:900"],
            other
        );
    }

    #[tokio::test]
    async fn template_mail_source_key_survives_claim_deletion_and_restart() {
        let fixture = Fixture::new().await.with_attachment_data();
        let role = fixture.role("founder", "Founder").await;
        let source_key = "season:101:role:100:reward";
        let id = fixture
            .service
            .deliver_template_mail_with_source_key(
                role,
                1017,
                vec![],
                vec![MailAttachment {
                    entry: 501,
                    count: 2,
                }],
                source_key.into(),
            )
            .await
            .unwrap();
        fixture
            .service
            .claim(role, vec![id.clone()], 1_800_000_000)
            .await
            .unwrap();
        fixture
            .service
            .delete_mail(
                role,
                &params(
                    role,
                    vec![(
                        "MailIds",
                        Value::Array(vec![Value::String(id.clone().into())]),
                    )],
                ),
            )
            .await
            .unwrap();

        let restarted = fixture.restarted_service();
        let repeated = restarted
            .deliver_template_mail_with_source_key(
                role,
                1017,
                vec![],
                vec![MailAttachment {
                    entry: 501,
                    count: 2,
                }],
                source_key.into(),
            )
            .await
            .unwrap();
        assert_eq!(repeated, id);
        assert_eq!(
            restarted.claim(role, vec![id.clone()], 1_800_000_000).await,
            Err(150)
        );
        let items = fixture.roles.load_items(role).await.unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].stack, 2);
        let persisted = restarted.mailbox.load(role).await.unwrap().unwrap();
        let persisted: serde_json::Value = serde_json::from_slice(&persisted).unwrap();
        assert!(persisted["Letters"].as_array().unwrap().is_empty());
        assert_eq!(persisted["SourceKeys"][source_key], id);
    }

    #[tokio::test]
    async fn template_mail_source_key_survives_expiry_and_legacy_mailboxes() {
        let fixture = Fixture::new().await.with_attachment_data();
        let role = fixture.role("founder", "Founder").await;
        let source_key = "season:102:role:100:reward";
        let id = fixture
            .service
            .deliver_template_mail_with_source_key(
                role,
                1017,
                vec![],
                vec![MailAttachment {
                    entry: 501,
                    count: 1,
                }],
                source_key.into(),
            )
            .await
            .unwrap();
        // Simulate a mailbox from before the durable SourceKeys index existed.
        fixture
            .service
            .mailbox
            .mutate(role, |previous| {
                let mut value: serde_json::Value =
                    serde_json::from_slice(&previous.unwrap()).unwrap();
                let _ = value.as_object_mut().unwrap().remove("SourceKeys");
                Ok(serde_json::to_vec(&value).unwrap())
            })
            .await
            .unwrap();
        *fixture.now.lock() += 31 * 86_400;

        let restarted = fixture.restarted_service();
        let repeated = restarted
            .deliver_template_mail_with_source_key(
                role,
                1017,
                vec![],
                vec![MailAttachment {
                    entry: 501,
                    count: 1,
                }],
                source_key.into(),
            )
            .await
            .unwrap();
        assert_eq!(repeated, id);
        assert_eq!(
            restarted.claim(role, vec![id.clone()], 1_800_000_000).await,
            Err(150)
        );
        assert!(fixture.roles.load_items(role).await.unwrap().is_empty());
        let persisted = restarted.mailbox.load(role).await.unwrap().unwrap();
        let persisted: serde_json::Value = serde_json::from_slice(&persisted).unwrap();
        assert!(persisted["Letters"].as_array().unwrap().is_empty());
        assert_eq!(persisted["SourceKeys"][source_key], id);
    }

    #[tokio::test]
    async fn micro_methods_require_verified_selected_role() {
        let fixture = Fixture::new().await;
        let role = fixture.role("mailer", "Mailer").await;
        let conn = fixture.connection("mailer");
        conn.session.lock().account = None;
        assert!(fixture
            .service
            .invoke(&conn, "getUserMailList", &params(role, vec![]))
            .await
            .is_err());
        let conn = fixture.connection("mailer");
        assert!(fixture
            .service
            .invoke(&conn, "getUserMailList", &params(role, vec![]))
            .await
            .is_err());
    }
}

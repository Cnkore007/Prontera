//! Canonical protobuf-backed mailbox payload shared by mail and auction delivery.

use prost::Message as _;
use ro3_proto::romsg::{HistoryAuctionItem, LanguageData, LanguageParam, LanguageParamType};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct Mailbox {
    pub next_id: u64,
    pub letters: Vec<Letter>,
    #[serde(default)]
    pub source_keys: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailAttachment {
    #[serde(rename = "Entry")]
    pub entry: i32,
    #[serde(rename = "Count")]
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
pub struct Letter {
    pub id: String,
    pub category: u8,
    pub created_time: i64,
    pub remove_time: i64,
    pub title: String,
    pub content: String,
    #[serde(rename = "Abstract")]
    pub abstract_text: String,
    pub sender: String,
    pub sender_id: String,
    pub important_type: u8,
    pub read: bool,
    #[serde(default)]
    pub attachments: Vec<MailAttachment>,
    #[serde(default = "default_claimed")]
    pub claimed: bool,
    #[serde(default)]
    pub template_id: i32,
    #[serde(default)]
    pub content_params: Vec<MailContentParam>,
    #[serde(default)]
    pub source_key: String,
    #[serde(default)]
    pub retain_until_claimed: bool,
    #[serde(default)]
    pub bind: Vec<i32>,
    #[serde(default)]
    pub item_snapshots: Vec<Option<crate::roles::ItemSnapshot>>,
    #[serde(default)]
    pub raw_content_params: Vec<u8>,
}

fn default_claimed() -> bool {
    true
}

impl Letter {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: String,
        category: u8,
        now: i64,
        remove_time: i64,
        title: String,
        content: String,
        sender: String,
        sender_id: String,
    ) -> Self {
        Self {
            id,
            category,
            created_time: now,
            remove_time,
            title,
            content,
            abstract_text: String::new(),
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
        }
    }
}

pub fn decode(previous: Option<Vec<u8>>) -> Result<Mailbox, crate::DbError> {
    let Some(payload) = previous else {
        return Ok(Mailbox::default());
    };
    let mut mailbox: Mailbox = serde_json::from_slice(&payload)
        .map_err(|error| crate::DbError::Mailbox(format!("corrupt mailbox json: {error}")))?;
    validate(&mut mailbox)?;
    Ok(mailbox)
}

pub fn encode(mailbox: &Mailbox) -> Result<Vec<u8>, crate::DbError> {
    serde_json::to_vec(mailbox)
        .map_err(|error| crate::DbError::Mailbox(format!("cannot encode mailbox: {error}")))
}

pub fn validate(mailbox: &mut Mailbox) -> Result<(), crate::DbError> {
    let mut ids = std::collections::HashSet::new();
    for letter in &mut mailbox.letters {
        if letter
            .id
            .parse::<u64>()
            .map_or(true, |id| id == 0 || id > mailbox.next_id)
            || !ids.insert(letter.id.clone())
        {
            return Err(crate::DbError::Mailbox("invalid mail id".into()));
        }
        if letter.retain_until_claimed {
            if letter.remove_time <= letter.created_time {
                return Err(crate::DbError::Mailbox(
                    "invalid retained mail expiry".into(),
                ));
            }
        } else if letter.remove_time <= letter.created_time {
            return Err(crate::DbError::Mailbox("invalid mail expiry".into()));
        }
        if letter.attachments.iter().any(|attachment| {
            attachment.entry <= 0 || attachment.count <= 0 || attachment.count > i64::from(i32::MAX)
        }) {
            return Err(crate::DbError::Mailbox("invalid mail attachments".into()));
        }
        if letter.raw_content_params.len() > 64 * 1024
            || (!letter.raw_content_params.is_empty()
                && ro3_proto::romsg::StallsRecord::decode(letter.raw_content_params.as_slice())
                    .is_err())
        {
            return Err(crate::DbError::Mailbox(
                "invalid raw mail parameters".into(),
            ));
        }
        if !letter.item_snapshots.is_empty()
            && (letter.item_snapshots.len() != letter.attachments.len()
                || letter.attachments.iter().zip(&letter.item_snapshots).any(
                    |(attachment, snapshot)| {
                        snapshot.as_ref().is_some_and(|item| {
                            item.entry != attachment.entry
                                || i64::from(item.stack) != attachment.count
                                || item.stack <= 0
                        })
                    },
                ))
        {
            return Err(crate::DbError::Mailbox(
                "invalid mail item snapshots".into(),
            ));
        }
        let source_key = std::mem::take(&mut letter.source_key);
        if !source_key.is_empty() {
            if source_key.len() > 256 {
                return Err(crate::DbError::Mailbox("invalid mail source key".into()));
            }
            match mailbox.source_keys.entry(source_key.clone()) {
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(letter.id.clone());
                }
                std::collections::btree_map::Entry::Occupied(entry)
                    if entry.get() == &letter.id => {}
                std::collections::btree_map::Entry::Occupied(_) => {
                    return Err(crate::DbError::Mailbox("duplicate mail source key".into()));
                }
            }
            letter.source_key = source_key;
        }
        if letter.bind.len() != letter.attachments.len() {
            if letter.bind.is_empty() {
                letter.bind = vec![0; letter.attachments.len()];
            } else {
                return Err(crate::DbError::Mailbox("invalid mail binding".into()));
            }
        }
        if letter.attachments.is_empty() {
            letter.claimed = true;
        }
    }
    Ok(())
}

pub fn purge_expired(mailbox: &mut Mailbox, now: i64) {
    mailbox.letters.retain(|letter| {
        letter.remove_time > now || letter.retain_until_claimed && !letter.claimed
    });
}

pub fn next_id(mailbox: &Mailbox, now: i64) -> String {
    mailbox
        .next_id
        .saturating_add(1)
        .max(now.max(0) as u64)
        .to_string()
}

pub fn language(params: &[i64]) -> LanguageData {
    LanguageData {
        param: params
            .iter()
            .map(|value| LanguageParam {
                tp: LanguageParamType::Int as i32,
                int_param: *value,
                ..Default::default()
            })
            .collect(),
    }
}

pub fn history(item: HistoryAuctionItem) -> String {
    let encoded = item.encode_to_vec();
    let mut bytes = String::with_capacity(encoded.len() * 2);
    use std::fmt::Write as _;
    for byte in encoded {
        let _ = write!(bytes, "{byte:02x}");
    }
    bytes
}

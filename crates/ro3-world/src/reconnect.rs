//! Memory-only same-role reconnect tickets, admission and presentation timing.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use rmpv::Value;
use ro3_micro::secret::{constant_time_eq, random_secret};

/// Unique accepted transport identity; never a world, scene or reward key.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ConnectionContext {
    pub connection_id: u64,
    pub generation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResyncToken {
    pub session_id: u64,
    pub revision: u64,
    pub generation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReconnectBanStatus {
    Clear,
    Banned,
    Error,
}

pub struct ReconnectTicket {
    pub session_id: u64,
    pub entity_id: String,
    pub mailbox: Vec<Value>,
    auth: [u8; 16],
    pub revision: u64,
    pub client_ready: bool,
    pub grace_until: Option<Instant>,
    pub resync: Option<ResyncToken>,
}

impl ReconnectTicket {
    pub fn new(session_id: u64, entity_id: String, cluster_id: i32, auth: [u8; 16]) -> Self {
        Self {
            session_id,
            mailbox: vec![
                Value::String(entity_id.clone().into()),
                Value::String("game".into()),
                Value::Integer(cluster_id.into()),
                Value::Boolean(false),
            ],
            entity_id,
            auth,
            revision: 0,
            client_ready: false,
            grace_until: None,
            resync: None,
        }
    }

    pub fn wire_auth(&self) -> String {
        hex::encode(self.auth)
    }

    pub fn valid_auth(&self, candidate: [u8; 16]) -> bool {
        constant_time_eq(&self.auth, &candidate)
    }

    pub fn rotate(&mut self) {
        self.auth = random_secret();
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn valid_token(&self, token: ResyncToken) -> bool {
        self.resync == Some(token) && token.session_id == self.session_id
    }
}

#[derive(Default)]
pub struct ReconnectStore {
    by_entity: HashMap<String, ReconnectTicket>,
    by_session: HashMap<u64, String>,
}

impl ReconnectStore {
    pub fn issue(&mut self, ticket: ReconnectTicket) {
        self.revoke_session(ticket.session_id);
        if let Some(stale) = self.by_entity.remove(&ticket.entity_id) {
            self.by_session.remove(&stale.session_id);
        }
        self.by_session
            .insert(ticket.session_id, ticket.entity_id.clone());
        self.by_entity.insert(ticket.entity_id.clone(), ticket);
    }

    pub fn by_entity(&self, entity: &str) -> Option<&ReconnectTicket> {
        self.by_entity.get(entity)
    }

    pub fn by_entity_mut(&mut self, entity: &str) -> Option<&mut ReconnectTicket> {
        self.by_entity.get_mut(entity)
    }

    pub fn by_session(&self, session: u64) -> Option<&ReconnectTicket> {
        self.by_session
            .get(&session)
            .and_then(|entity| self.by_entity.get(entity))
    }

    pub fn by_session_mut(&mut self, session: u64) -> Option<&mut ReconnectTicket> {
        let entity = self.by_session.get(&session)?.clone();
        self.by_entity.get_mut(&entity)
    }

    pub fn revoke_session(&mut self, session: u64) {
        if let Some(entity) = self.by_session.remove(&session) {
            self.by_entity.remove(&entity);
        }
    }
}

pub fn parse_mailbox(bytes: &[u8]) -> Option<String> {
    if !ro3_micro::msgpack::depth_ok(bytes) {
        return None;
    }
    let mut cursor = bytes;
    let value = rmpv::decode::read_value(&mut cursor).ok()?;
    if !cursor.is_empty() {
        return None;
    }
    match value {
        Value::Array(items) => match items.first() {
            Some(Value::String(id)) if !id.as_str().is_some_and(str::is_empty) => {
                id.as_str().map(str::to_string)
            }
            _ => None,
        },
        Value::Map(items) => items.into_iter().find_map(|(key, value)| {
            let matches =
                key.as_str() == Some("Id") || key.as_u64() == Some(0) || key.as_i64() == Some(0);
            if matches {
                value
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .map(str::to_string)
            } else {
                None
            }
        }),
        _ => None,
    }
}

pub fn parse_auth(bytes: &[u8]) -> Option<[u8; 16]> {
    if !ro3_micro::msgpack::depth_ok(bytes) {
        return None;
    }
    let mut cursor = bytes;
    let value = rmpv::decode::read_value(&mut cursor).ok()?;
    if !cursor.is_empty() {
        return None;
    }
    match value {
        Value::String(text) => {
            if !text
                .as_str()
                .is_some_and(|text| text.len() == 32 && text.is_ascii())
            {
                return None;
            }
            let text = text.as_str()?;
            let decoded = hex::decode(text).ok()?;
            decoded.try_into().ok()
        }
        Value::Binary(raw) => raw.try_into().ok(),
        _ => None,
    }
}

pub fn parse_ready_flags(bytes: &[u8]) -> Option<[bool; 3]> {
    if !ro3_micro::msgpack::depth_ok_many(bytes) {
        return None;
    }
    let mut cursor = bytes;
    let mut flags = [false; 3];
    for flag in &mut flags {
        *flag = rmpv::decode::read_value(&mut cursor).ok()?.as_bool()?;
    }
    cursor.is_empty().then_some(flags)
}

const REFUSAL_LIMIT: usize = 5;

pub struct RefusalLimiter {
    epoch: Instant,
    buckets: HashMap<String, VecDeque<Instant>>,
}

impl Default for RefusalLimiter {
    fn default() -> Self {
        Self {
            epoch: Instant::now(),
            buckets: HashMap::new(),
        }
    }
}

impl RefusalLimiter {
    fn cutoff(&self, now: Instant) -> Option<Instant> {
        refusal_cutoff(now, self.epoch)
    }

    #[cfg(test)]
    pub fn bucket_len(&self, key: &str) -> usize {
        self.buckets.get(key).map_or(0, VecDeque::len)
    }

    #[cfg(test)]
    pub fn bucket_count(&self) -> usize {
        self.buckets.len()
    }

    #[cfg(test)]
    pub fn clear(&mut self) {
        self.buckets.clear();
    }

    #[cfg(test)]
    pub fn reset(&mut self) {
        self.epoch = Instant::now();
        self.buckets.clear();
    }

    pub fn limited(&mut self, ip: &str, entity: Option<&str>, now: Instant) -> bool {
        let cutoff = self.cutoff(now);
        let keys = ["ip:".to_string() + ip]
            .into_iter()
            .chain(entity.map(|entity| "entity:".to_string() + entity));
        self.limited_keys(&keys.collect::<Vec<_>>(), cutoff)
    }

    pub fn limited_entity(&mut self, entity: &str, now: Instant) -> bool {
        let keys = [format!("entity:{entity}")];
        self.limited_keys(&keys, self.cutoff(now))
    }

    fn limited_keys(&mut self, keys: &[String], cutoff: Option<Instant>) -> bool {
        for key in keys {
            if let Some(cutoff) = cutoff {
                self.prune(key, cutoff);
            }
        }
        if keys.iter().any(|key| {
            self.buckets
                .get(key)
                .is_some_and(|times| times.len() >= REFUSAL_LIMIT)
        }) {
            return true;
        }
        if self.buckets.len() >= 4096 {
            self.buckets.retain(|_, times| {
                cutoff.is_none_or(|cutoff| times.back().is_some_and(|time| *time > cutoff))
            });
        }
        false
    }

    pub fn record(&mut self, ip: &str, entity: Option<&str>, now: Instant) {
        let keys = ["ip:".to_string() + ip]
            .into_iter()
            .chain(entity.map(|entity| "entity:".to_string() + entity))
            .collect::<Vec<_>>();
        if let Some(cutoff) = self.cutoff(now) {
            for key in &keys {
                self.prune(key, cutoff);
            }
        }
        if let Some(entity) = entity {
            if self.limited_entity(entity, now) {
                return;
            }
        } else if self.limited(ip, None, now) {
            return;
        }
        while self
            .buckets
            .keys()
            .filter(|key| !keys.contains(key))
            .count()
            > 4096 - keys.len()
        {
            self.make_room(&keys);
        }
        for key in keys {
            let times = self.buckets.entry(key).or_default();
            if times.len() < REFUSAL_LIMIT {
                times.push_back(now);
            }
        }
    }

    fn make_room(&mut self, keys: &[String]) {
        if let Some(key) = self.buckets.keys().find(|key| !keys.contains(key)).cloned() {
            self.buckets.remove(&key);
        }
    }

    fn prune(&mut self, key: &str, cutoff: Instant) {
        if let Some(times) = self.buckets.get_mut(key) {
            while times.front().is_some_and(|time| *time <= cutoff) {
                times.pop_front();
            }
            if times.is_empty() {
                self.buckets.remove(key);
            }
        }
    }
}

fn refusal_cutoff(now: Instant, epoch: Instant) -> Option<Instant> {
    now.checked_duration_since(epoch)
        .and_then(|elapsed| elapsed.checked_sub(Duration::from_secs(10)))
        .map(|cutoff| epoch + cutoff)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn admit(limiter: &mut RefusalLimiter, ip: &str, entity: Option<&str>, now: Instant) -> bool {
        if limiter.limited(ip, entity, now) {
            return false;
        }
        limiter.record(ip, entity, now);
        true
    }

    fn packed(value: Value) -> Vec<u8> {
        let mut bytes = Vec::new();
        rmpv::encode::write_value(&mut bytes, &value).unwrap();
        bytes
    }

    #[test]
    fn mailbox_forms_and_auth_encodings() {
        for mailbox in [
            Value::Array(vec![Value::String("ava-1".into())]),
            Value::Map(vec![(
                Value::String("Id".into()),
                Value::String("ava-1".into()),
            )]),
            Value::Map(vec![(Value::from(0), Value::String("ava-1".into()))]),
        ] {
            assert_eq!(parse_mailbox(&packed(mailbox)).as_deref(), Some("ava-1"));
        }
        let secret = [7u8; 16];
        assert_eq!(
            parse_auth(&packed(Value::String(hex::encode(secret).into()))),
            Some(secret)
        );
        assert_eq!(
            parse_auth(&packed(Value::String(hex::encode_upper(secret).into()))),
            Some(secret)
        );
        assert_eq!(
            parse_auth(&packed(Value::Binary(secret.to_vec()))),
            Some(secret)
        );
    }

    #[test]
    fn parser_rejects_malformed_trailing_deep_and_wrong_types() {
        for mailbox in [
            Value::Array(vec![]),
            Value::Array(vec![Value::from(1)]),
            Value::Map(vec![(Value::from(1), Value::String("ava-1".into()))]),
            Value::Boolean(true),
        ] {
            assert!(parse_mailbox(&packed(mailbox)).is_none());
        }
        for auth in [
            Value::String("00".into()),
            Value::String("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz".into()),
            Value::Binary(vec![0; 15]),
            Value::Binary(vec![0; 17]),
            Value::from(0),
        ] {
            assert!(parse_auth(&packed(auth)).is_none());
        }
        let mut trailing = packed(Value::Binary([0; 16].to_vec()));
        trailing.push(0xc0);
        assert!(parse_auth(&trailing).is_none());
        let mut deep = vec![0x91; 80];
        deep.push(0xc0);
        assert!(parse_auth(&deep).is_none());
        assert!(parse_auth(&[0xc4, 0x10, 0x00]).is_none());
        assert!(parse_mailbox(&[0x91, 0xd9]).is_none());
        assert!(parse_mailbox(&[]).is_none());
    }

    #[test]
    fn comparison_checks_every_byte_and_rotation_invalidates_old_auth() {
        let mut ticket = ReconnectTicket::new(1, "ava-1".into(), 1, [3; 16]);
        for index in 0..16 {
            let mut wrong = [3; 16];
            wrong[index] ^= 1;
            assert!(!ticket.valid_auth(wrong));
        }
        let old = parse_auth(&packed(Value::String(ticket.wire_auth().into()))).unwrap();
        ticket.rotate();
        assert!(!ticket.valid_auth(old));
    }

    #[test]
    fn ready_is_three_positional_booleans_without_an_array() {
        let mut bytes = Vec::new();
        for flag in [true, false, false] {
            rmpv::encode::write_value(&mut bytes, &Value::Boolean(flag)).unwrap();
        }
        assert_eq!(parse_ready_flags(&bytes), Some([true, false, false]));
        bytes.push(0xc0);
        assert!(parse_ready_flags(&bytes).is_none());
        assert!(parse_ready_flags(&packed(Value::Array(vec![Value::Boolean(true)]))).is_none());
    }

    #[test]
    fn refusal_limit_boundaries_and_rejections_do_not_extend() {
        let mut limiter = RefusalLimiter::default();
        let start = limiter.epoch;
        for index in 0..5 {
            assert!(!limiter.limited(
                "127.0.0.1",
                Some("ava-1"),
                start + Duration::from_secs(index)
            ));
            limiter.record(
                "127.0.0.1",
                Some("ava-1"),
                start + Duration::from_secs(index),
            );
        }
        assert_eq!(limiter.buckets["ip:127.0.0.1"].len(), 5);
        assert_eq!(limiter.buckets["entity:ava-1"].len(), 5);
        assert!(limiter.limited("127.0.0.1", Some("ava-1"), start + Duration::from_secs(5)));
        limiter.record("127.0.0.1", Some("ava-1"), start + Duration::from_secs(5));
        assert!(limiter.limited("127.0.0.2", Some("ava-1"), start + Duration::from_secs(6)));
        limiter.record("127.0.0.2", Some("ava-1"), start + Duration::from_secs(6));
        assert!(!limiter.limited("127.0.0.2", Some("ava-2"), start + Duration::from_secs(7)));
        limiter.record("127.0.0.2", Some("ava-2"), start + Duration::from_secs(7));
        for second in 8..12 {
            assert!(!limiter.limited(
                "127.0.0.2",
                Some("ava-2"),
                start + Duration::from_secs(second)
            ));
            limiter.record(
                "127.0.0.2",
                Some("ava-2"),
                start + Duration::from_secs(second),
            );
        }
        assert_eq!(limiter.buckets["ip:127.0.0.2"].len(), 5);
        assert_eq!(limiter.buckets["entity:ava-2"].len(), 5);
        assert!(limiter.limited("127.0.0.2", Some("ava-2"), start + Duration::from_secs(12)));
        limiter.record("127.0.0.2", Some("ava-2"), start + Duration::from_secs(12));
        assert!(!limiter.limited("127.0.0.1", Some("ava-1"), start + Duration::from_secs(10)));
        limiter.record("127.0.0.1", Some("ava-1"), start + Duration::from_secs(10));
        assert!(limiter.limited("127.0.0.1", Some("ava-2"), start + Duration::from_secs(13)));
        limiter.record("127.0.0.1", Some("ava-2"), start + Duration::from_secs(13));
        assert_eq!(limiter.buckets["ip:127.0.0.1"].len(), 2);
        assert_eq!(limiter.buckets["entity:ava-1"].len(), 5);
        assert_eq!(limiter.buckets["entity:ava-2"].len(), 5);
        assert!(!limiter.limited("127.0.0.1", Some("ava-2"), start + Duration::from_secs(17)));
    }

    #[test]
    fn refusal_precheck_never_records_a_successful_reconnect() {
        let start = Instant::now();
        let mut limiter = RefusalLimiter::default();
        for second in 0..5 {
            assert!(!limiter.limited(
                "127.0.0.1",
                Some("ava-1"),
                start + Duration::from_secs(second)
            ));
            limiter.record(
                "127.0.0.1",
                Some("ava-1"),
                start + Duration::from_secs(second),
            );
        }
        assert!(limiter.limited("127.0.0.2", Some("ava-1"), start + Duration::from_secs(5)));
        assert_eq!(limiter.bucket_len("ip:127.0.0.2"), 0);
        assert_eq!(limiter.buckets["entity:ava-1"].len(), 5);
        assert!(!limiter.limited("127.0.0.3", Some("ava-2"), start + Duration::from_secs(6)));
        assert_eq!(limiter.bucket_len("ip:127.0.0.3"), 0);
        assert_eq!(limiter.bucket_len("entity:ava-2"), 0);
    }

    #[test]
    fn early_clock_has_no_cutoff_and_does_not_prune_entries() {
        let mut limiter = RefusalLimiter::default();
        let start = limiter.epoch;
        let early = start + Duration::from_secs(5);
        assert_eq!(refusal_cutoff(start, start), None);
        assert_eq!(refusal_cutoff(early, start), None);
        assert_eq!(
            refusal_cutoff(start + Duration::from_secs(10), start),
            Some(start)
        );
        assert!(!limiter.limited("127.0.0.1", Some("ava-1"), early));
        limiter.record("127.0.0.1", Some("ava-1"), early);
        assert_eq!(limiter.bucket_len("ip:127.0.0.1"), 1);
        assert_eq!(limiter.bucket_len("entity:ava-1"), 1);
        assert!(!limiter.limited_entity("ava-2", early));
        limiter.record("127.0.0.1", Some("ava-2"), early);
        assert_eq!(limiter.bucket_len("entity:ava-1"), 1);
        assert!(!limiter.limited("127.0.0.1", None, start + Duration::from_secs(11)));
    }

    #[test]
    fn authenticated_entity_limit_ignores_unrelated_ip_bucket() {
        let start = Instant::now();
        let mut limiter = RefusalLimiter::default();
        for second in 0..5 {
            limiter.record("203.0.113.7", None, start + Duration::from_secs(second));
        }
        assert!(limiter.limited("203.0.113.7", None, start));
        assert!(!limiter.limited_entity("ava-1", start));
        for second in 0..5 {
            assert!(!limiter.limited_entity("ava-1", start + Duration::from_secs(second)));
            limiter.record(
                "203.0.113.7",
                Some("ava-1"),
                start + Duration::from_secs(second),
            );
        }
        assert!(limiter.limited_entity("ava-1", start));
        assert!(!limiter.limited_entity("ava-2", start));
        assert_eq!(limiter.bucket_len("ip:203.0.113.7"), REFUSAL_LIMIT);
    }

    #[test]
    fn rotating_entities_cannot_grow_one_ip_history() {
        let start = Instant::now();
        let mut limiter = RefusalLimiter::default();
        for index in 0..4096 {
            let entity = format!("ava-{index}");
            limiter.record("203.0.113.9", Some(&entity), start);
            assert_eq!(
                limiter.bucket_len("ip:203.0.113.9"),
                (index + 1).min(REFUSAL_LIMIT)
            );
            assert!(!limiter.limited_entity(&entity, start));
        }
        assert_eq!(limiter.bucket_len("ip:203.0.113.9"), REFUSAL_LIMIT);
        assert!(!limiter.limited_entity("ava-fresh", start));
        limiter.record("203.0.113.9", Some("ava-limited"), start);
        assert_eq!(limiter.bucket_len("entity:ava-limited"), 1);
        assert_eq!(limiter.bucket_len("ip:203.0.113.9"), REFUSAL_LIMIT);
    }

    #[test]
    fn refusal_limit_buckets_are_hard_bounded() {
        let start = Instant::now();
        let mut limiter = RefusalLimiter::default();
        for index in 0..4096 {
            assert!(admit(&mut limiter, &format!("ip-{index}"), None, start));
        }
        assert_eq!(limiter.buckets.len(), 4096);
        assert!(admit(&mut limiter, "overflow", None, start));
        assert_eq!(limiter.bucket_len("ip:overflow"), 1);
        assert_eq!(limiter.buckets.len(), 4096);
    }

    #[test]
    fn stable_identity_and_provisional_ids_stay_out_of_indexes() {
        let mut store = ReconnectStore::default();
        store.issue(ReconnectTicket::new(1, "ava-1".into(), 1, [1; 16]));
        assert_eq!(store.by_entity("ava-1").unwrap().session_id, 1);
        assert_eq!(store.by_session(1).unwrap().entity_id, "ava-1");
        assert!(store.by_session(99).is_none());
        assert!(store.by_entity("provisional-99").is_none());
    }

    #[test]
    fn limiter_evicts_at_capacity_and_evaluates_new_ips_normally() {
        let start = Instant::now();
        let mut limiter = RefusalLimiter::default();
        for index in 0..4096 {
            let ip = format!("10.{}.{}.1", index / 256, index % 256);
            assert!(!limiter.limited(&ip, None, start));
            limiter.record(&ip, None, start);
        }
        assert_eq!(limiter.bucket_count(), 4096);
        assert!(!limiter.limited("192.0.2.1", None, start));
        limiter.record("192.0.2.1", None, start);
        assert_eq!(limiter.bucket_count(), 4096);
        assert_eq!(limiter.bucket_len("ip:192.0.2.1"), 1);
        assert_eq!(
            limiter
                .buckets
                .keys()
                .filter(|key| key.starts_with("ip:10."))
                .count(),
            4095
        );
        for _ in 0..4 {
            assert!(!limiter.limited("192.0.2.1", None, start));
            limiter.record("192.0.2.1", None, start);
        }
        assert!(limiter.limited("192.0.2.1", None, start));
        assert!(!limiter.limited("192.0.2.2", None, start));
        limiter.record("192.0.2.2", None, start);
        assert_eq!(limiter.bucket_len("ip:192.0.2.2"), 1);
        assert_eq!(limiter.bucket_count(), 4096);
    }

    #[test]
    fn capacity_record_preserves_every_key_in_the_attempt() {
        let start = Instant::now();
        let mut limiter = RefusalLimiter::default();
        for index in 0..4095 {
            limiter.record(&format!("ip-{index}"), None, start);
        }
        limiter.record("192.0.2.1", Some("ava-new"), start);
        assert_eq!(limiter.bucket_count(), 4096);
        assert_eq!(limiter.bucket_len("ip:192.0.2.1"), 1);
        assert_eq!(limiter.bucket_len("entity:ava-new"), 1);
        assert_eq!(
            limiter.buckets.values().map(VecDeque::len).sum::<usize>(),
            4096
        );
    }

    #[test]
    fn capacity_record_recomputes_missing_keys_and_preserves_attempt() {
        for existing in ["ip", "entity"] {
            let start = Instant::now();
            let mut limiter = RefusalLimiter::default();
            let ip = if existing == "ip" {
                "attempt-ip"
            } else {
                "attempt-entity-ip"
            };
            let entity = if existing == "entity" {
                "attempt-entity"
            } else {
                "attempt-ip-entity"
            };
            for index in 0..4095 {
                limiter.record(&format!("ip-{index}"), None, start);
            }
            if existing == "ip" {
                limiter.record(ip, None, start);
            } else {
                limiter.record("discarded-ip", Some(entity), start);
                limiter.buckets.remove("ip:discarded-ip");
                limiter.record("replacement-ip", None, start);
            }
            assert_eq!(limiter.bucket_count(), 4096);
            assert_eq!(
                limiter.bucket_len(&format!("ip:{ip}")),
                usize::from(existing == "ip")
            );
            assert_eq!(
                limiter.bucket_len(&format!("entity:{entity}")),
                usize::from(existing == "entity")
            );
            assert_eq!(
                limiter.buckets.values().map(VecDeque::len).sum::<usize>(),
                4096
            );
            limiter.record(ip, Some(entity), start);
            assert_eq!(limiter.bucket_count(), 4096);
            assert_eq!(
                limiter.bucket_len(&format!("ip:{ip}")),
                if existing == "ip" { 2 } else { 1 }
            );
            assert_eq!(
                limiter.bucket_len(&format!("entity:{entity}")),
                if existing == "entity" { 2 } else { 1 }
            );
            assert_eq!(
                limiter.buckets.values().map(VecDeque::len).sum::<usize>(),
                4097
            );
        }
    }
}

//! The shared, memory-only credentials issued by GameGate `OnGetAuth`.

use std::collections::HashMap;
use std::sync::Arc;

use crate::secret::{constant_time_eq, random_secret};
use parking_lot::Mutex;

struct Entry {
    account: String,
    auth: [u8; 16],
}

#[derive(Default)]
pub struct GateAuthRegistry {
    entries: Mutex<HashMap<String, Entry>>,
}

impl GateAuthRegistry {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn issue(&self, caller_id: &str, account: &str) -> [u8; 16] {
        let auth = random_secret();
        self.entries.lock().insert(
            caller_id.to_string(),
            Entry {
                account: account.to_string(),
                auth,
            },
        );
        auth
    }

    pub fn verify(&self, caller_id: &str, auth: &[u8]) -> Option<String> {
        let candidate: [u8; 16] = auth.try_into().ok()?;
        let entries = self.entries.lock();
        let entry = entries.get(caller_id)?;
        constant_time_eq(&entry.auth, &candidate).then(|| entry.account.clone())
    }

    pub fn refresh(&self, caller_id: &str, old_auth: &[u8], account: &str) -> Option<[u8; 16]> {
        let old_auth: [u8; 16] = old_auth.try_into().ok()?;
        let mut entries = self.entries.lock();
        let entry = entries.get_mut(caller_id)?;
        if entry.account != account || !constant_time_eq(&entry.auth, &old_auth) {
            return None;
        }
        entry.auth = random_secret();
        Some(entry.auth)
    }

    pub fn revoke(&self, caller_id: &str) {
        self.entries.lock().remove(caller_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issued_rotated_and_revoked_credentials() {
        let registry = GateAuthRegistry::new();
        let old = registry.issue("ava-1", "account");
        for length in [0, 15, 17, 32] {
            assert!(registry.verify("ava-1", &vec![0; length]).is_none());
            assert!(registry
                .refresh("ava-1", &vec![0; length], "account")
                .is_none());
        }
        for index in 0..16 {
            let mut wrong = old;
            wrong[index] ^= 1;
            assert!(registry.verify("ava-1", &wrong).is_none());
            assert!(registry.refresh("ava-1", &wrong, "account").is_none());
        }
        assert_eq!(registry.verify("ava-1", &old).as_deref(), Some("account"));
        let new = registry.refresh("ava-1", &old, "account").unwrap();
        assert!(registry.verify("ava-1", &old).is_none());
        assert_eq!(registry.verify("ava-1", &new).as_deref(), Some("account"));
        assert!(registry.refresh("ava-1", &new, "other").is_none());
        registry.revoke("ava-1");
        assert!(registry.verify("ava-1", &new).is_none());
    }
}

//! Optional client message catalog loaded from `msgtable.tsv`.
//!
//! The table is metadata for diagnostics and asset reconciliation. Its absence never fabricates
//! replies: unknown or unrouted requests remain unanswered, matching upstream behavior.

use std::collections::HashMap;
use std::path::Path;

use tracing::{info, warn};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MsgEntry {
    pub id: u32,
    pub name: String,
    pub request: String,
    pub response: String,
}

#[derive(Debug, Default)]
pub struct MsgCatalog {
    entries: HashMap<u32, MsgEntry>,
}

impl MsgCatalog {
    pub fn load(root: &Path) -> Self {
        let path = root.join("msgtable.tsv");
        let text = match crate::read_regular_file(&path, crate::MAX_DATA_FILE_BYTES).and_then(
            |bytes| {
                String::from_utf8(bytes)
                    .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
            },
        ) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                warn!(
                    path = %path.display(),
                    "message catalog missing; names unavailable and unrouted requests get no reply"
                );
                return Self::default();
            }
            Err(error) => {
                warn!(path = %path.display(), %error, "cannot read message catalog");
                return Self::default();
            }
        };
        let mut entries = HashMap::new();
        for line in text.lines() {
            let columns: Vec<&str> = line.split('\t').collect();
            if columns.len() < 4 {
                continue;
            }
            let Ok(id) = columns[0].trim().parse::<u32>() else {
                continue;
            };
            entries.insert(
                id,
                MsgEntry {
                    id,
                    name: columns[1].to_string(),
                    request: columns[2].to_string(),
                    response: columns[3].to_string(),
                },
            );
        }
        info!(count = entries.len(), path = %path.display(), "message catalog loaded");
        Self { entries }
    }

    pub fn get(&self, id: u32) -> Option<&MsgEntry> {
        self.entries.get(&id)
    }

    pub fn name(&self, id: u32) -> String {
        self.entries
            .get(&id)
            .map(|entry| entry.name.clone())
            .unwrap_or_else(|| id.to_string())
    }

    pub fn unknown_to_client(&self, id: u32) -> bool {
        !self.entries.is_empty() && !self.entries.contains_key(&id)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_tsv_and_distinguishes_unknown_ids() {
        let root = std::env::temp_dir().join(format!("ro3-msgcat-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("msgtable.tsv"),
            "1023\tPlayerAsset\tromsg.PlayerAssetReq\tromsg.PlayerAssetResp\nbad\tline\n",
        )
        .unwrap();
        let catalog = MsgCatalog::load(&root);
        assert_eq!(catalog.len(), 1);
        assert_eq!(catalog.name(1023), "PlayerAsset");
        assert_eq!(catalog.get(1023).unwrap().request, "romsg.PlayerAssetReq");
        assert!(!catalog.unknown_to_client(1023));
        assert!(catalog.unknown_to_client(99));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn missing_catalog_is_empty_and_does_not_claim_unknown_ids() {
        let root = std::env::temp_dir().join(format!("ro3-msgcat-missing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let catalog = MsgCatalog::load(&root);
        assert!(catalog.is_empty());
        assert!(!catalog.unknown_to_client(99));
    }
}

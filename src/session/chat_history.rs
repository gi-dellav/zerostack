use std::path::{Path, PathBuf};

use compact_str::CompactString;
use serde::{Deserialize, Serialize};

use crate::session::storage;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatHistoryEntry {
    pub content: String,
    pub timestamp: CompactString,
}

fn chat_history_path() -> PathBuf {
    storage::data_dir().join("chat_history.json")
}

/// Append `entry` to the global chat history (shared by every zerostack
/// process). The read-modify-write runs under an exclusive advisory lock on
/// `chat_history.json.lock`, so concurrent sessions cannot drop each other's
/// entries.
pub fn append_entry(entry: &ChatHistoryEntry) -> anyhow::Result<()> {
    append_entry_at(&chat_history_path(), entry)
}

/// [`append_entry`] against an explicit history file.
pub fn append_entry_at(path: &Path, entry: &ChatHistoryEntry) -> anyhow::Result<()> {
    crate::fs::with_file_lock(path, || {
        let mut entries: Vec<ChatHistoryEntry> = if path.exists() {
            let content = std::fs::read_to_string(path)?;
            match serde_json::from_str(&content) {
                Ok(v) => v,
                Err(_) => {
                    // File is corrupt — back it up rather than silently
                    // discarding all prior history. If the backup cannot be
                    // made, leave the corrupt file alone and fail: rewriting
                    // it would destroy the only copy.
                    let bak = path.with_extension("json.bak");
                    if let Err(e) = std::fs::rename(path, &bak) {
                        anyhow::bail!(
                            "chat history {} is corrupt and could not be backed up to {}: {e}",
                            path.display(),
                            bak.display()
                        );
                    }
                    tracing::warn!("chat history was corrupt, backed up to {:?}", bak);
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };
        entries.push(entry.clone());
        let json = serde_json::to_string_pretty(&entries)?;
        storage::atomic_write(path, &json)?;
        Ok(())
    })
}

pub fn load_history() -> anyhow::Result<Vec<ChatHistoryEntry>> {
    let path = chat_history_path();
    if !path.exists() {
        return Ok(Vec::new());
    }
    let content = std::fs::read_to_string(&path)?;
    Ok(serde_json::from_str(&content).unwrap_or_default())
}

//! Bound to one model adapter. Session history does not carry the originating provider,
//! so only replay text observed in a successful reply from this adapter in this scope.
//! Eviction, adapter replacement and restart all safely disable replay for older blocks.
use core_contracts::CallContext;
use model_access_contracts::inference::ContentBlock;
use sha2::{Digest, Sha256};
use std::{collections::VecDeque, sync::Mutex};

const MAX_ENTRIES: usize = 256;

#[derive(Default)]
pub(super) struct History(Mutex<VecDeque<[u8; 32]>>);

fn fingerprint(context: &CallContext, text: &str) -> Option<[u8; 32]> {
    let session = context.session_id.as_ref()?;
    let mut hash = Sha256::new();
    for part in [
        Some(context.subject_id.as_str()),
        context.workspace_id.as_ref().map(|v| v.as_str()),
        Some(session.as_str()),
        Some(text),
    ] {
        match part {
            Some(part) => {
                hash.update((part.len() as u64).to_be_bytes());
                hash.update(part.as_bytes());
            }
            None => hash.update(u64::MAX.to_be_bytes()),
        }
    }
    Some(hash.finalize().into())
}

impl History {
    pub(super) fn record(&self, context: &CallContext, blocks: &[ContentBlock]) {
        for block in blocks {
            if let ContentBlock::Thinking {
                thinking,
                signature: None,
            } = block
                && !thinking.is_empty()
                && let Some(key) = fingerprint(context, thinking)
                && let Ok(mut recent) = self.0.lock()
            {
                if recent.len() == MAX_ENTRIES {
                    recent.pop_front();
                }
                recent.push_back(key);
            }
        }
    }

    pub(super) fn contains(&self, context: &CallContext, text: &str) -> bool {
        fingerprint(context, text)
            .is_some_and(|key| self.0.lock().is_ok_and(|recent| recent.contains(&key)))
    }
}

#[cfg(test)]
#[path = "../../tests/unit/https/reasoning_history.rs"]
mod tests;

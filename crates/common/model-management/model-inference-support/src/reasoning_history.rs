//! Bound to one model adapter. Session history does not carry the originating provider,
//! so only replay text observed in a successful reply from this adapter in this scope.
//! Eviction, adapter replacement and restart all safely disable replay for older blocks.
use core_contracts::CallContext;
use model_access_contracts::inference::ContentBlock;
use sha2::{Digest, Sha256};
use std::{collections::VecDeque, sync::Mutex};

const MAX_ENTRIES: usize = 256;
const MODELS: &str = "CODEAGENT3_REASONING_CONTENT_MODELS";
pub const FEATURE: &str = "reasoning_content_models";

environment_management_contracts::declare!(
    "model_reasoning_history",
    environment_management_contracts::Field::new(MODELS)
);

/// 环境变量显式设为空时关闭名单，不再回退后台配置。
pub fn enabled(model: &str, backend: impl FnOnce() -> serde_json::Value) -> bool {
    matches_model(model, ENVIRONMENT.var_os(MODELS).as_deref(), backend)
}

fn matches_model(
    model: &str,
    env: Option<&std::ffi::OsStr>,
    backend: impl FnOnce() -> serde_json::Value,
) -> bool {
    let model = model.to_ascii_lowercase();
    let matches = |list: &str| {
        list.split(',')
            .map(str::trim)
            .any(|part| !part.is_empty() && model.contains(&part.to_ascii_lowercase()))
    };
    if let Some(value) = env {
        return value.to_str().is_some_and(matches);
    }
    match backend() {
        serde_json::Value::String(list) => matches(&list),
        serde_json::Value::Array(list) => list.iter().filter_map(|id| id.as_str()).any(matches),
        _ => false,
    }
}

/// 仅识别助手正文开头的思考块，不解释用户文本或正文中的标签示例。
pub fn leading_think(text: &str) -> Option<(&str, &str)> {
    let text = text.strip_prefix("<think>")?;
    Some(text.split_once("</think>").unwrap_or((text, "")))
}

#[derive(Default)]
pub struct History(Mutex<VecDeque<[u8; 32]>>);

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
    pub fn record(&self, context: &CallContext, blocks: &[ContentBlock]) {
        for block in blocks {
            let thinking = match block {
                ContentBlock::Thinking {
                    thinking,
                    signature: None,
                } => thinking.as_str(),
                ContentBlock::Text { text, .. } => match leading_think(text) {
                    Some((thinking, _)) => thinking,
                    None => continue,
                },
                _ => continue,
            };
            if !thinking.is_empty()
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

    pub fn contains(&self, context: &CallContext, text: &str) -> bool {
        fingerprint(context, text)
            .is_some_and(|key| self.0.lock().is_ok_and(|recent| recent.contains(&key)))
    }
}

#[cfg(test)]
#[path = "../tests/unit/reasoning_history.rs"]
mod tests;

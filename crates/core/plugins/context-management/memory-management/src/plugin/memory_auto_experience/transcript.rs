//! Trajectory collection from transcript JSONL or session messages.

use std::path::Path;

use context_management_contracts::SessionId;
use context_management_contracts::memory::{MemoryTranscriptMessage, MessageRole};
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{Message, MessageBlock, MessageExt};

fn text_from_content(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(text) => Some(text.clone()),
        serde_json::Value::Array(items) => {
            let parts: Vec<String> = items
                .iter()
                .filter_map(|item| {
                    item.get("text")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned)
                })
                .filter(|text| !text.trim().is_empty())
                .collect();
            (!parts.is_empty()).then(|| parts.join("\n"))
        }
        _ => None,
    }
}

fn entry_to_message(value: &serde_json::Value, index: usize) -> Option<MemoryTranscriptMessage> {
    let message = value.get("message").unwrap_or(value);
    let role_text = message
        .get("role")
        .and_then(serde_json::Value::as_str)
        .or_else(|| value.get("role").and_then(serde_json::Value::as_str))?;
    let role = match role_text.to_ascii_lowercase().as_str() {
        "user" => MessageRole::User,
        "assistant" => MessageRole::Assistant,
        "system" => MessageRole::System,
        "tool" => MessageRole::Tool,
        _ => return None,
    };
    let text = message
        .get("content")
        .and_then(text_from_content)
        .or_else(|| value.get("content").and_then(text_from_content))?;
    if text.trim().is_empty() {
        return None;
    }
    let id = value
        .get("uuid")
        .or_else(|| value.get("id"))
        .or_else(|| message.get("id"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("line-{index}"));
    Some(MemoryTranscriptMessage {
        id,
        role,
        text,
        timestamp_ms: 0_i64,
        subtype: None,
        tool_calls: Vec::new(),
    })
}

/// Parse JSONL transcript content into memory transcript messages (last 2000 lines).
pub fn parse_transcript_jsonl(content: &str) -> Vec<MemoryTranscriptMessage> {
    let lines: Vec<&str> = content.lines().collect();
    let start = lines.len().saturating_sub(2000_usize);
    let mut messages = Vec::new();
    for (offset, line) in lines[start..].iter().enumerate() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if let Some(message) = entry_to_message(&value, start + offset) {
            messages.push(message);
        }
    }
    messages
}

/// Read a transcript JSONL file into memory transcript messages.
pub fn read_transcript_file(path: &Path) -> Vec<MemoryTranscriptMessage> {
    std::fs::read_to_string(path)
        .map(|content| parse_transcript_jsonl(&content))
        .unwrap_or_default()
}

/// Convert session messages to memory transcript messages.
pub fn session_messages_to_transcript(messages: &[Message]) -> Vec<MemoryTranscriptMessage> {
    messages
        .iter()
        .map(|message| {
            let head = message.head();
            let id = if head.uuid.is_empty() {
                head.id.0.clone()
            } else {
                head.uuid.clone()
            };
            let role = match message {
                Message::User(_) => MessageRole::User,
                Message::Assistant(_) => MessageRole::Assistant,
                Message::System(_) => MessageRole::System,
                Message::Tool(_) => MessageRole::Tool,
                Message::Attachment(_) => MessageRole::Attachment,
                Message::Extension(_) => MessageRole::Extension,
                Message::CompactBoundary(_) => MessageRole::CompactBoundary,
                Message::RevertBoundary(_) => MessageRole::RevertBoundary,
            };
            let text = message
                .blocks()
                .iter()
                .filter_map(|block| match block {
                    MessageBlock::Text { text } => Some(text.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            MemoryTranscriptMessage {
                id,
                role,
                text,
                timestamp_ms: 0_i64,
                subtype: match message {
                    Message::System(body) => body.subtype.clone(),
                    _ => None,
                },
                tool_calls: Vec::new(),
            }
        })
        .collect()
}

fn kernel_messages(messages: &[core_contracts::KernelMessage]) -> Vec<MemoryTranscriptMessage> {
    messages
        .iter()
        .enumerate()
        .map(|(index, message)| {
            let (role, text) = match message {
                core_contracts::KernelMessage::User(text) => (MessageRole::User, text.clone()),
                core_contracts::KernelMessage::Assistant(text) => {
                    (MessageRole::Assistant, text.clone())
                }
                core_contracts::KernelMessage::System(text) => (MessageRole::System, text.clone()),
                _ => (MessageRole::Tool, String::new()),
            };
            MemoryTranscriptMessage {
                id: format!("turn-{index}"),
                role,
                text,
                timestamp_ms: 0_i64,
                subtype: None,
                tool_calls: Vec::new(),
            }
        })
        .collect()
}

/// Collect trajectory from session messages or the turn-end fallback.
pub(crate) fn session_or_turn_messages(
    sessions: Option<&SessionService>,
    session_id: &str,
    fallback: &[core_contracts::KernelMessage],
) -> Vec<MemoryTranscriptMessage> {
    let Some(sessions) = sessions else {
        return kernel_messages(fallback);
    };
    let target = SessionId::from(session_id.to_owned());
    match sessions.api.get_session_messages(&target, None) {
        Ok(view) if !view.messages.is_empty() => session_messages_to_transcript(&view.messages),
        _ => kernel_messages(fallback),
    }
}

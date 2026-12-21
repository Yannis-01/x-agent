//! Session message conversion for auto-workspace and experience extraction.

use context_management_contracts::SessionId;
use context_management_contracts::memory::{MemoryToolCall, MemoryTranscriptMessage, MessageRole};
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{Message, MessageBlock, MessageExt};

fn message_text(message: &Message) -> String {
    message
        .blocks()
        .iter()
        .filter_map(|block| match block {
            MessageBlock::Text { text } => Some(text.clone()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn message_tool_calls(message: &Message) -> Vec<MemoryToolCall> {
    message
        .blocks()
        .iter()
        .filter_map(|block| match block {
            MessageBlock::ToolUse { name, input, .. } => {
                let file_path = input
                    .get("file_path")
                    .or_else(|| input.get("path"))
                    .or_else(|| input.get("filePath"))
                    .and_then(|value| value.as_str())
                    .map(str::to_owned);
                Some(MemoryToolCall {
                    name: name.clone(),
                    file_path,
                })
            }
            _ => None,
        })
        .collect()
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
            let (role, subtype) = match message {
                Message::User(_) => (MessageRole::User, None),
                Message::Assistant(_) => (MessageRole::Assistant, None),
                Message::System(body) => (MessageRole::System, body.subtype.clone()),
                Message::Tool(_) => (MessageRole::Tool, None),
                Message::Attachment(body) => (MessageRole::Attachment, Some(body.subtype.clone())),
                Message::Extension(body) => (MessageRole::Extension, Some(body.subtype.clone())),
                Message::CompactBoundary(_) => (MessageRole::CompactBoundary, None),
                Message::RevertBoundary(_) => (MessageRole::RevertBoundary, None),
            };
            MemoryTranscriptMessage {
                id,
                role,
                text: message_text(message),
                timestamp_ms: 0_i64,
                subtype,
                tool_calls: message_tool_calls(message),
            }
        })
        .collect()
}

fn kernel_messages_to_transcript(
    session_id: &str,
    messages: &[core_contracts::KernelMessage],
) -> Vec<MemoryTranscriptMessage> {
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
                core_contracts::KernelMessage::RetrievedContext(text) => {
                    (MessageRole::Attachment, text.clone())
                }
                core_contracts::KernelMessage::ToolCall(call) => {
                    (MessageRole::Tool, format!("{}:{}", call.call_id, call.text))
                }
                core_contracts::KernelMessage::ToolResult { call_id, .. } => {
                    (MessageRole::Tool, call_id.clone())
                }
            };
            let subtype = (role == MessageRole::System
                && text.to_ascii_lowercase().contains("memory_saved"))
            .then(|| "memory_saved".to_owned());
            MemoryTranscriptMessage {
                id: format!("{session_id}:{index}"),
                role,
                text,
                timestamp_ms: 0_i64,
                subtype,
                tool_calls: Vec::new(),
            }
        })
        .collect()
}

/// Raw delta for a session from the session service, falling back to turn messages.
pub(crate) fn raw_delta_for_session(
    sessions: Option<&SessionService>,
    session_id: &str,
    fallback: &[core_contracts::KernelMessage],
) -> Vec<MemoryTranscriptMessage> {
    let Some(sessions) = sessions else {
        return kernel_messages_to_transcript(session_id, fallback);
    };
    let target = SessionId::from(session_id.to_owned());
    let Ok(view) = sessions.api.get_session_messages(&target, None) else {
        return kernel_messages_to_transcript(session_id, fallback);
    };
    session_messages_to_transcript(&view.messages)
}

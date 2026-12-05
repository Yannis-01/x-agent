//! Conversation message constructors shared by context and execution plugins.

use context_management_contracts::session::{
    Message, MessageBlock, MessageId, MessageKind, MessageRole,
};

/// Factory for the common conversation message shapes.
pub struct MessageUtil;

impl MessageUtil {
    pub fn create_user_message(text: impl Into<String>) -> Message {
        Self::create_message(MessageRole::User, vec![MessageBlock::Text(text.into())])
    }

    pub fn create_system_message(text: impl Into<String>) -> Message {
        Self::create_message(MessageRole::System, vec![MessageBlock::Text(text.into())])
    }

    pub fn create_assistant_message(text: impl Into<String>) -> Message {
        Self::create_message(
            MessageRole::Assistant,
            vec![MessageBlock::Text(text.into())],
        )
    }

    /// Build a message with explicit blocks, e.g. assistant text plus tool_use.
    pub fn create_message(role: MessageRole, content: Vec<MessageBlock>) -> Message {
        let id = uuid::Uuid::new_v4().to_string();
        Message {
            id: MessageId(id.clone()),
            uuid: id,
            role,
            kind: MessageKind::Conversation,
            content,
            timestamp: chrono::Utc::now().to_rfc3339(),
            model_response_id: None,
            usage: None,
            synthesized: false,
            is_api_error: false,
            stop_reason: None,
            is_persist: true,
            is_mute: false,
            meta: Default::default(),
        }
    }
}

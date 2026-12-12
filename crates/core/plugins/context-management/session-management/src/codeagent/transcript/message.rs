//! Conversation message constructors shared by context and execution plugins.

use context_management_contracts::session::ConversationMessageExt;
use context_management_contracts::session::MessageExt;
use context_management_contracts::session::{
    ConversationMessage, Message, MessageBlock, MessageId,
};

/// Factory for the common conversation message shapes.
pub struct MessageUtil;

impl MessageUtil {
    pub fn create_user_message(text: impl Into<String>) -> Message {
        Self::create_message(
            Message::User,
            vec![MessageBlock::Text { text: text.into() }],
        )
    }

    pub fn create_system_message(text: impl Into<String>) -> Message {
        Self::create_message(
            Message::System,
            vec![MessageBlock::Text { text: text.into() }],
        )
    }

    pub fn create_assistant_message(text: impl Into<String>) -> Message {
        Self::create_message(
            Message::Assistant,
            vec![MessageBlock::Text { text: text.into() }],
        )
    }

    /// Build a message with explicit blocks, e.g. assistant text plus tool_use.
    ///
    /// `wrap` is the `Message` variant constructor that selects the message type, such as
    /// `Message::User` or `Message::Tool`.
    pub fn create_message(
        wrap: fn(ConversationMessage) -> Message,
        content: Vec<MessageBlock>,
    ) -> Message {
        let mut message = wrap(ConversationMessage::new(content));
        let id = uuid::Uuid::new_v4().to_string();
        let head = message.head_mut();
        head.id = MessageId(id.clone());
        head.uuid = id;
        head.timestamp = chrono::Utc::now().to_rfc3339();
        message
    }
}

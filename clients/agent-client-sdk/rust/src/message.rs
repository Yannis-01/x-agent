pub use crate::generated::types::events::message::{
    AssistantMessage, AssistantMessageError, UserMessage,
};

/// 与 TS `MessageError` 对齐。
pub type MessageError = AssistantMessageError;

/// 与 TS `Message` 联合对齐。
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
#[allow(
    clippy::large_enum_variant,
    reason = "Preserve the public by-value message variants"
)]
pub enum Message {
    User(UserMessage),
    Assistant(AssistantMessage),
}

impl Message {
    pub fn is_user(&self) -> bool {
        matches!(self, Self::User(_))
    }
    pub fn is_assistant(&self) -> bool {
        matches!(self, Self::Assistant(_))
    }
    pub fn as_user(&self) -> Option<&UserMessage> {
        if let Self::User(m) = self {
            Some(m)
        } else {
            None
        }
    }
    pub fn as_assistant(&self) -> Option<&AssistantMessage> {
        if let Self::Assistant(m) = self {
            Some(m)
        } else {
            None
        }
    }
}

/// 与 TS `isUserMessage` 对齐。
pub fn is_user_message(msg: &Message) -> bool {
    msg.is_user()
}
/// 与 TS `isAssistantMessage` 对齐。
pub fn is_assistant_message(msg: &Message) -> bool {
    msg.is_assistant()
}

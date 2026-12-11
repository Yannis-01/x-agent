//! 消息构造：计量用的合成 system 消息。

use super::*;
use context_management_contracts::session::ConversationMessageExt;

/// 合成 system 消息：系统提示词没有消息载体时用于计量。
pub(super) fn synthetic_system_message(text: String) -> Message {
    let mut body = ConversationMessage::new(vec![MessageBlock::Text { text }]);
    body.synthesized = true;
    body.head.id = MessageId(uuid::Uuid::new_v4().to_string());
    body.head.uuid = body.head.id.0.clone();
    Message::System(body)
}

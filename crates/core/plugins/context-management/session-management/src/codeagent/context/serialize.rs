//! 消息构造：计量用的合成 system 消息。

use super::*;

/// 合成 system 消息：系统提示词没有消息载体时用于计量。
pub(super) fn synthetic_system_message(text: String) -> Message {
    let id = uuid::Uuid::new_v4().to_string();
    Message {
        id: MessageId(id.clone()),
        uuid: id,
        role: MessageRole::System,
        kind: MessageKind::Conversation,
        content: vec![MessageBlock::Text(text)],
        timestamp: String::new(),
        model_response_id: None,
        usage: None,
        synthesized: true,
        is_api_error: false,
        stop_reason: None,
        is_persist: true,
        is_mute: false,
        meta: Default::default(),
    }
}

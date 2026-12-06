//! 消息构造：合成 system 消息与字符串附件兜底。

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

/// 字符串附件兜底：用户侧附件消息，单个附件块；非字符串负载告警后跳过。
pub(super) fn string_attachment_message(
    attachment_type: AttachmentType,
    attachment: &Attachment,
) -> Option<Message> {
    let Some(text) = attachment.content.downcast_ref::<String>() else {
        tracing::warn!(
            target: LOG_TARGET,
            attachment_type = ?attachment_type,
            "attachment_skipped"
        );
        return None;
    };
    let kind = match serde_json::to_value(attachment_type) {
        Ok(kind) => kind,
        Err(error) => {
            tracing::warn!(
                target: LOG_TARGET,
                attachment_type = ?attachment_type,
                error = ?error,
                "attachment_skipped"
            );
            return None;
        }
    };
    let id = uuid::Uuid::new_v4().to_string();
    Some(Message {
        id: MessageId(id.clone()),
        uuid: id,
        role: MessageRole::User,
        kind: MessageKind::Attachment,
        content: vec![MessageBlock::Attachment(serde_json::json!({
            "type": kind,
            "content": text,
        }))],
        timestamp: chrono::Utc::now().to_rfc3339(),
        model_response_id: None,
        usage: None,
        synthesized: false,
        is_api_error: false,
        stop_reason: None,
        is_persist: true,
        is_mute: false,
        meta: Default::default(),
    })
}

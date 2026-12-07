//! `Steer` 附件的序列化：插队正文写成用户侧文本消息。

use super::*;
use context_management_contracts::session::{MessageBlock, MessageKind, MessageRole};
use std::sync::Arc;

fn steer(content: Arc<dyn std::any::Any + Send + Sync>) -> Attachment {
    Attachment {
        r#type: AttachmentType::Steer,
        content,
    }
}

/// 插队正文序列化成一条用户侧文本消息，类别仍是附件。
#[test]
fn steer_input_becomes_a_user_text_message() {
    let message = SteerSerializer
        .serialize_attachment(&steer(Arc::new("看看这个".to_owned())))
        .expect("string payload");

    assert_eq!(message.role, MessageRole::User);
    assert_eq!(message.kind, MessageKind::Attachment);
    assert_eq!(message.content.len(), 1);
    assert!(matches!(
        &message.content[0],
        MessageBlock::Text(text) if text == "看看这个"
    ));
    assert!(message.is_persist);
    assert!(
        message.id.0.is_empty(),
        "the session service fills the identifier"
    );
}

/// 非字符串负载按非法输入拒绝。
#[test]
fn non_string_payload_is_rejected() {
    let attachment = steer(Arc::new(1u8));

    assert!(matches!(
        SteerSerializer.serialize_attachment(&attachment),
        Err(SessionError::InvalidInput(_))
    ));
}

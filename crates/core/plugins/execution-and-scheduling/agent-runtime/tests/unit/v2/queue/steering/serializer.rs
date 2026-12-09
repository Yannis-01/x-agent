//! `Steer` 附件的序列化：插队正文写成用户侧文本消息，Runtime 自己产生的输入带 `is_mute`。

use super::*;
use crate::v2::queue::steering::SteerInput;
use context_management_contracts::session::{MessageBlock, MessageKind, MessageRole};
use std::sync::Arc;

fn steer(content: Arc<dyn std::any::Any + Send + Sync>) -> Attachment {
    Attachment {
        r#type: AttachmentType::Steer,
        content,
    }
}

fn input(text: &str, is_mute: bool) -> Arc<SteerInput> {
    Arc::new(SteerInput {
        text: text.to_owned(),
        is_mute,
    })
}

/// 用户插队正文序列化成一条用户侧文本消息，类别仍是附件，且不带旁路标注。
#[test]
fn steer_input_becomes_a_user_text_message() {
    let message = SteerSerializer
        .serialize_attachment(&steer(input("看看这个", false)))
        .expect("steer payload");

    assert_eq!(message.role, MessageRole::User);
    assert_eq!(message.kind, MessageKind::Attachment);
    assert_eq!(message.content.len(), 1);
    assert!(matches!(
        &message.content[0],
        MessageBlock::Text(text) if text == "看看这个"
    ));
    assert!(message.is_persist);
    assert!(
        !message.is_mute,
        "a user steer input carries no bypass marker"
    );
    assert!(
        message.id.0.is_empty(),
        "the session service fills the identifier"
    );
}

/// Runtime 自己产生的输入（任务通知）写成同一条用户侧消息，但放进 `is_mute` 旁路标注。
#[test]
fn muted_input_is_written_as_a_bypass_message() {
    let message = SteerSerializer
        .serialize_attachment(&steer(input("[task.notification] done", true)))
        .expect("steer payload");

    assert_eq!(message.role, MessageRole::User);
    assert_eq!(message.kind, MessageKind::Attachment);
    assert!(matches!(
        &message.content[0],
        MessageBlock::Text(text) if text == "[task.notification] done"
    ));
    assert!(message.is_mute);
    assert!(
        message.meta.is_empty(),
        "the bypass marker lives in is_mute, not in meta"
    );
}

/// 非插队负载按非法输入拒绝。
#[test]
fn foreign_payload_is_rejected() {
    let attachment = steer(Arc::new(1u8));

    assert!(matches!(
        SteerSerializer.serialize_attachment(&attachment),
        Err(SessionError::InvalidInput(_))
    ));
}

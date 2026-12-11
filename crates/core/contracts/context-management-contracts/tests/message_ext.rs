//! 构造和读取会话消息的便捷方法：默认写入转录，附件消息可以带静音标记和界面片段类型，
//! 按变体读取消息的公共部分。

use context_management_contracts::session::{
    AttachmentMessage, AttachmentMessageExt, BoundaryMessage, BoundaryMessageExt,
    ConversationMessage, ConversationMessageExt, Message, MessageBlock, MessageExt, MessageHead,
    MessageHeadExt, MessageId, PartKind,
};
use serde_json::{Value, json};

fn text(text: &str) -> MessageBlock {
    MessageBlock::Text {
        text: text.to_owned(),
    }
}

fn attachment(subtype: &str, content: Value) -> AttachmentMessage {
    AttachmentMessage::new(subtype, content)
}

#[test]
fn message_head_is_persisted_and_not_muted() {
    let head = MessageHead::new();
    assert!(
        head.is_persist,
        "messages are written to the transcript unless a producer opts out"
    );
    assert!(!head.is_mute);
    assert_eq!(head.id.0, "");
    assert!(head.meta.is_empty());
}

#[test]
fn conversation_and_boundary_messages_take_a_persisted_head() {
    assert!(ConversationMessage::new(Vec::new()).head.is_persist);
    assert!(BoundaryMessage::new().head.is_persist);
    assert!(
        AttachmentMessage::new("steer", json!("继续"))
            .head
            .is_persist
    );
}

#[test]
fn attachment_declares_the_part_it_shows_as() {
    let plain = AttachmentMessage::new("file", json!({"name": "a.txt"}));
    let text = AttachmentMessage::text("steer", "继续");
    let file =
        AttachmentMessage::new("file", json!({"name": "a.txt"})).with_part_kind(PartKind::File);

    assert_eq!(plain.part_kind, None, "元数据附件默认不出现在界面上");
    assert_eq!(text.subtype, "steer");
    assert_eq!(text.content, json!("继续"));
    assert_eq!(text.part_kind, Some(PartKind::Text));
    assert_eq!(file.part_kind, Some(PartKind::File));
}

#[test]
fn attachment_can_be_muted() {
    let spoken = AttachmentMessage::text("steer", "继续");
    let muted = AttachmentMessage::text("steer", "[task.notification] done").with_is_mute(true);

    assert!(!spoken.head.is_mute);
    assert!(muted.head.is_mute);
    assert!(muted.head.is_persist, "静音的附件照常落盘");
    assert_eq!(muted.part_kind, Some(PartKind::Text));
    assert_eq!(muted.content, json!("[task.notification] done"));
}

#[test]
fn message_head_keeps_extra_metadata() {
    let mut head = MessageHead::new();
    head.meta.insert("source".to_owned(), json!("test"));
    assert_eq!(head.meta.get("source"), Some(&json!("test")));
    assert_eq!(head.meta.len(), 1);
}

#[test]
fn message_exposes_its_head_and_body_by_variant() {
    let mut message = Message::User(ConversationMessage::new(vec![text("hi")]));
    message.head_mut().id = MessageId("msg-1".to_owned());
    assert_eq!(message.head().id, MessageId("msg-1".to_owned()));
    assert_eq!(message.blocks().len(), 1);
    assert!(message.conversation_mut().is_some());

    let message = Message::Attachment(attachment("steer", json!("继续")));
    assert!(message.blocks().is_empty());
    assert!(message.conversation().is_none());
    let provider = message
        .provider()
        .expect("attachment carries a provider body");
    assert_eq!(provider.subtype, "steer");
    assert_eq!(provider.content, json!("继续"));

    let boundary = Message::CompactBoundary(BoundaryMessage::new());
    assert!(boundary.blocks().is_empty());
    assert!(boundary.provider().is_none());
    assert!(boundary.head().is_persist);
}

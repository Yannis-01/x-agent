//! `inject` 的单元测试：guidance 附件的序列化与子类型约定。

use super::*;
use context_management_contracts::session::AttachmentMessageExt;
use serde_json::json;

/// 一条 guidance 附件。
fn guidance_attachment(text: &str) -> AttachmentMessage {
    AttachmentMessage::text(DTB_GUIDANCE_SUBTYPE, text).with_is_mute(true)
}

#[test]
fn serializes_guidance_as_user_text() {
    let attachment = guidance_attachment("budget guidance");
    let rendered = DtbGuidanceSerializer
        .serialize_attachment(&attachment)
        .expect("text guidance renders");
    assert_eq!(rendered.role, Role::User);
    assert_eq!(
        rendered.content,
        MessageContent::Text("budget guidance".to_owned())
    );
}

#[test]
fn rejects_non_text_guidance() {
    let mut attachment = AttachmentMessage::new(DTB_GUIDANCE_SUBTYPE, json!({"unexpected": 1}));
    attachment.head.is_mute = true;
    assert!(
        DtbGuidanceSerializer
            .serialize_attachment(&attachment)
            .is_err()
    );
    let blank = guidance_attachment("   ");
    assert!(DtbGuidanceSerializer.serialize_attachment(&blank).is_err());
}

#[test]
fn guidance_attachment_is_muted_and_typed() {
    let attachment = guidance_attachment("hello");
    assert_eq!(attachment.subtype, DTB_GUIDANCE_SUBTYPE);
    assert!(attachment.head.is_mute);
    assert_eq!(attachment.content.as_str(), Some("hello"));
}

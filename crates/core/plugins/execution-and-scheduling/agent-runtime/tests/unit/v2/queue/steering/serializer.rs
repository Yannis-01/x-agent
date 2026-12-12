//! `steer` 附件的序列化服务：插队正文作为一条用户侧文本发给模型。

use super::*;
use context_management_contracts::session::AttachmentMessageExt;
use serde_json::{Value, json};

/// 字符串正文给模型是一条用户侧文本。
#[test]
fn steer_text_is_sent_to_the_model_as_user_text() {
    let serializer = SteerSerializer;
    let content = json!("看看这个");
    let attachment = AttachmentMessage::new(attachment_subtype::STEER, content);

    let model = serializer
        .serialize_attachment(&attachment)
        .expect("string content is sent to the model");
    assert!(matches!(model.role, Role::User));
    assert!(matches!(
        model.content,
        MessageContent::Text(text) if text == "看看这个"
    ));
}

/// 空正文、非字符串内容和空值都不发给模型。
#[test]
fn content_without_text_is_not_sent_to_the_model() {
    let serializer = SteerSerializer;
    for content in [json!(""), json!({"prompt": "看看这个"}), Value::Null] {
        let attachment = AttachmentMessage::new(attachment_subtype::STEER, content.clone());
        assert!(
            serializer.serialize_attachment(&attachment).is_err(),
            "{content}"
        );
    }
}

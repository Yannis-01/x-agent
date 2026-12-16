use super::*;
use context_management_contracts::session::AttachmentMessageExt;

#[test]
fn context_records_become_typed_muted_attachments() {
    let queue = HookContextQueue::default();
    queue.record("session-1", "SessionStart", &["project rules".into()]);

    let attachments = queue.take_attachments("session-1");
    assert_eq!(attachments.len(), 1);
    let attachment = &attachments[0];
    assert_eq!(attachment.subtype, HOOK_ADDITIONAL_CONTEXT);
    assert!(attachment.head.is_mute);
    assert_eq!(
        attachment.content["hookName"].as_str().unwrap(),
        "SessionStart"
    );
    assert_eq!(
        attachment.content["content"][0].as_str().unwrap(),
        "project rules"
    );
    assert!(queue.take_attachments("session-1").is_empty());
}

#[test]
fn context_serializer_preserves_the_old_system_reminder_text() {
    let attachment = AttachmentMessage::new(
        HOOK_ADDITIONAL_CONTEXT,
        json!({
            "content": ["one", "two"],
            "hookName": "CwdChanged",
            "hookEvent": "CwdChanged",
        }),
    );
    let message = HookAdditionalContextSerializer
        .serialize_attachment(&attachment)
        .unwrap();
    let MessageContent::Text(text) = message.content else {
        panic!("expected text content");
    };
    assert_eq!(
        text,
        "<system-reminder>\nCwdChanged hook additional context: one\ntwo\n</system-reminder>"
    );
}

#[test]
fn context_serializer_rejects_empty_or_mistyped_attachments() {
    let empty = AttachmentMessage::new(
        HOOK_ADDITIONAL_CONTEXT,
        json!({
            "content": [],
            "hookName": "CwdChanged",
        }),
    );
    assert!(
        HookAdditionalContextSerializer
            .serialize_attachment(&empty)
            .is_err()
    );
    let opaque = AttachmentMessage::new(HOOK_ADDITIONAL_CONTEXT, json!("text"));
    assert!(
        HookAdditionalContextSerializer
            .serialize_attachment(&opaque)
            .is_err()
    );
}

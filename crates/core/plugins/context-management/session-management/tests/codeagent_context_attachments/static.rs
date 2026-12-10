// `AttachmentContext.collect_type` 是契约保留的兼容字段，测试沿用旧字段构造快照。
#![allow(deprecated)]

use super::*;

#[tokio::test]
async fn register_static_section_rejects_blank_and_duplicate_names() {
    let harness = harness(false).await;
    assert!(
        harness
            .attachments
            .register_static_section("  ", static_section("x"))
            .is_err()
    );
    let handle = harness
        .attachments
        .register_static_section("files", static_section("a"))
        .unwrap();
    assert!(
        harness
            .attachments
            .register_static_section("files", static_section("b"))
            .is_err()
    );
    harness
        .attachments
        .unregister_static_section(handle)
        .unwrap();
    assert!(
        harness
            .attachments
            .register_static_section("files", static_section("b"))
            .is_ok()
    );
}

#[tokio::test]
async fn static_sections_are_request_scoped_while_dynamic_is_persisted() {
    let harness = harness(false).await;
    let session = SessionId::from("s");
    harness.fake.register(&session);
    harness
        .attachments
        .register_static_section("files", static_section("static"))
        .unwrap();
    let _collector = collector(&harness.root, "test.collector", |_| {
        vec![text_attachment(FILE_SUBTYPE, "dynamic")]
    })
    .await;

    // 静态段只在请求组装时求值，不写入会话消息。
    let static_context = AttachmentContext {
        session_id: session.clone(),
        collect_type: CollectType::TurnStart,
        messages: Vec::new(),
        context_window: 0,
        model: crate::support::model_ref("test-model"),
    };
    assert_eq!(
        raw_attachment_texts(
            &harness
                .attachments
                .static_attachments(&static_context)
                .unwrap()
        ),
        vec!["static"]
    );

    let written = harness
        .attachments
        .on_collect_request(turn_start_request(&session))
        .await
        .unwrap();

    let messages = harness.fake.messages_snapshot();
    assert_eq!(written, messages.len());
    // 动态附件仍按会话消息落盘；静态段不出现在 transcript。
    assert_eq!(attachment_texts(&messages), vec!["dynamic"]);
}

#[tokio::test]
async fn static_sections_are_truncated_from_tail_when_over_limit() {
    let harness = harness_with_meter(
        false,
        FakeMeter {
            per_message_tokens: 30_000,
            window: Some(100_000),
            last_usage: None,
        },
    )
    .await;
    let session = SessionId::from("s");
    harness.fake.register(&session);
    harness
        .attachments
        .register_static_section("first", static_section("first"))
        .unwrap();
    harness
        .attachments
        .register_static_section("second", static_section("second"))
        .unwrap();

    let context = AttachmentContext {
        session_id: session,
        collect_type: CollectType::TurnStart,
        messages: Vec::new(),
        context_window: 100_000,
        model: crate::support::model_ref("test-model"),
    };
    let attachments = harness.attachments.static_attachments(&context).unwrap();

    // 两段共 60k > max(20k, 50k)，从尾部截掉第二段。
    assert_eq!(raw_attachment_texts(&attachments), vec!["first"]);
    assert!(harness.fake.messages_snapshot().is_empty());
}

#[tokio::test]
async fn static_sections_are_not_truncated_when_window_is_unknown() {
    let harness = harness(false).await;
    let session = SessionId::from("s");
    harness.fake.register(&session);
    let _meter = mount_meter(
        &harness.root,
        FakeMeter {
            per_message_tokens: 30_000,
            window: None,
            last_usage: None,
        },
    )
    .await;
    harness
        .attachments
        .register_static_section("first", static_section("first"))
        .unwrap();
    harness
        .attachments
        .register_static_section("second", static_section("second"))
        .unwrap();

    let context = AttachmentContext {
        session_id: session,
        collect_type: CollectType::TurnStart,
        messages: Vec::new(),
        context_window: 0,
        model: crate::support::model_ref("test-model"),
    };

    assert_eq!(
        raw_attachment_texts(&harness.attachments.static_attachments(&context).unwrap()),
        vec!["first", "second"]
    );
}

#[tokio::test]
async fn session_closed_does_not_affect_request_static_sections() {
    let harness = harness(false).await;
    let session = SessionId::from("s");
    harness.fake.register(&session);
    harness
        .attachments
        .register_static_section("files", static_section("static"))
        .unwrap();
    harness.attachments.on_session_closed(&session);
    let context = AttachmentContext {
        session_id: session,
        collect_type: CollectType::TurnStart,
        messages: Vec::new(),
        context_window: 0,
        model: crate::support::model_ref("test-model"),
    };
    assert_eq!(
        raw_attachment_texts(&harness.attachments.static_attachments(&context).unwrap()),
        vec!["static"]
    );
}

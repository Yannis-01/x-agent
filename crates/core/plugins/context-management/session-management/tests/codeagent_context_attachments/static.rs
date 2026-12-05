use super::*;
use codeagent_plugin_session_management::ContextServiceSnapshot;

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
        vec![text_attachment(AttachmentType::File, "dynamic")]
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
        raw_attachment_texts(&harness.attachments.static_attachments(&static_context)),
        vec!["static"]
    );

    let written = harness
        .attachments
        .on_turn_start(turn_start(&session, "hi", Vec::new()))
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
    let attachments = harness.attachments.static_attachments(&context);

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
        raw_attachment_texts(&harness.attachments.static_attachments(&context)),
        vec!["first", "second"]
    );
}

#[tokio::test]
async fn session_created_and_restored_do_not_persist_static_sections() {
    let harness = harness(false).await;
    let session = SessionId::from("s");
    harness.fake.register(&session);
    harness
        .attachments
        .register_static_section("files", static_section("static"))
        .unwrap();
    let _collector = collector(&harness.root, "test.collector", |_| {
        vec![text_attachment(AttachmentType::File, "dynamic")]
    })
    .await;

    let written = harness
        .attachments
        .on_session_create(SessionCreateEvent {
            session_id: session.clone(),
            messages: Vec::new(),
            collect_type: CollectType::SessionCreate,
        })
        .await
        .unwrap();

    assert_eq!(written, 0);
    assert!(harness.fake.messages_snapshot().is_empty());
    assert_eq!(harness.fake.append_attempts(), 0);
    // 静态段仍可经请求级接口取到。
    let context = AttachmentContext {
        session_id: session,
        collect_type: CollectType::SessionCreate,
        messages: Vec::new(),
        context_window: 0,
        model: crate::support::model_ref("test-model"),
    };
    assert_eq!(
        raw_attachment_texts(&harness.attachments.static_attachments(&context)),
        vec!["static"]
    );
}

#[tokio::test]
async fn restored_session_does_not_insert_static_sections_into_history() {
    let harness = harness(false).await;
    let session = SessionId::from("s");
    harness.fake.register(&session);
    harness
        .attachments
        .register_static_section("files", static_section("static"))
        .unwrap();

    let written = harness
        .attachments
        .on_session_restore(SessionRestoreEvent {
            session_id: session.clone(),
            messages: vec![user_message("old")],
            collect_type: CollectType::SessionRestore,
        })
        .await
        .unwrap();

    assert_eq!(written, 0);
    assert!(harness.fake.messages_snapshot().is_empty());
    assert_eq!(harness.fake.append_attempts(), 0);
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
        collect_type: CollectType::SessionCreate,
        messages: Vec::new(),
        context_window: 0,
        model: crate::support::model_ref("test-model"),
    };
    assert_eq!(
        raw_attachment_texts(&harness.attachments.static_attachments(&context)),
        vec!["static"]
    );
}

#[tokio::test]
async fn session_restored_event_does_not_write_static_sections() {
    let (runtime, root) = support::runtime();
    let fake = Arc::new(FakeSession::new());
    let session = SessionId::from("s");
    fake.register(&session);
    root.plugin(support::FakeSessionPlugin, fake.clone())
        .await
        .unwrap();
    root.plugin(ContextAttachmentsPlugin, ()).await.unwrap();
    let service = root
        .service_snapshot::<ContextAttachmentsService>()
        .unwrap();
    service
        .api
        .register_static_section("files", static_section("static"))
        .unwrap();

    let before = fake.messages_snapshot().len();
    root.parallel::<SessionStateRestoredEvent>(SessionStateRestoredPayload {
        session_id: session.clone(),
        source: SessionRestoreSource::Open,
        title: "(session)".into(),
        cwd: Default::default(),
        created_at: None,
    })
    .await
    .unwrap();

    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(fake.messages_snapshot().len(), before);
    drop(runtime);
}

use super::*;

#[tokio::test]
async fn serialize_attachment_dispatches_by_type_and_rejects_unregistered() {
    let harness = harness(false).await;
    harness
        .attachments
        .register_attachment_serialize_service(AttachmentType::File, Box::new(TextSerializer))
        .unwrap();

    let registered = harness
        .attachments
        .serialize_attachment(&text_attachment(AttachmentType::File, "hello"))
        .unwrap();
    assert_eq!(registered.kind, MessageKind::Attachment);

    assert!(matches!(
        harness
            .attachments
            .serialize_attachment(&text_attachment(AttachmentType::TodoReminder, "x")),
        Err(SessionError::InvalidInput(_))
    ));
}

#[tokio::test]
async fn provider_failure_is_caught_at_the_provider_boundary() {
    let harness = harness(false).await;
    let session = SessionId::from("s");
    harness.fake.register(&session);
    let _recovering = listen(
        &harness.root,
        "test.recovering",
        Listener::<AttachmentCollectEvent>::mapper(|_, payload| async move {
            // 提供者在自己的边界吞掉可恢复错误，返回原累加器继续后续收集。
            Ok(payload)
        }),
    )
    .await;
    let _later = collector(&harness.root, "test.later", |_| {
        vec![text_attachment(AttachmentType::File, "later")]
    })
    .await;

    harness
        .attachments
        .on_collect_request(turn_end_request(&session))
        .await
        .unwrap();

    assert_eq!(
        attachment_texts(&harness.fake.messages_snapshot()),
        vec!["later"]
    );
}

#[tokio::test]
async fn disabled_env_short_circuit_writes_nothing() {
    let harness = harness(true).await;
    let session = SessionId::from("s");
    harness.fake.register(&session);
    let _collector = collector(&harness.root, "test.collector", |_| {
        vec![text_attachment(AttachmentType::File, "x")]
    })
    .await;
    // SAFETY: 用例持有独占环境锁。
    unsafe { std::env::set_var("CODEAGENT3_DISABLE_ATTACHMENTS", "1") };

    let written = harness
        .attachments
        .on_collect_request(turn_end_request(&session))
        .await
        .unwrap();

    // SAFETY: 同上。
    unsafe { std::env::remove_var("CODEAGENT3_DISABLE_ATTACHMENTS") };
    assert_eq!(written, 0);
    assert!(harness.fake.messages_snapshot().is_empty());
}

#[tokio::test]
async fn write_failure_propagates() {
    let harness = harness(false).await;
    let session = SessionId::from("missing");
    let error = harness
        .attachments
        .write_attachment_messages(
            &session,
            &crate::support::model_ref("m"),
            &[text_attachment(AttachmentType::File, "x")],
        )
        .await
        .unwrap_err();
    assert!(matches!(error, SessionWriteError::SessionNotFound));
}

#[tokio::test]
async fn session_closed_drops_the_date_state() {
    let harness = harness(false).await;
    let session = SessionId::from("s");
    harness.fake.register(&session);
    harness.attachments.on_session_closed(&session);
    // 重新关闭不应 panic，也不应影响其他会话。
    harness
        .attachments
        .on_session_closed(&SessionId::from("other"));
}

#[tokio::test]
async fn unserialized_attachments_are_skipped_with_warning() {
    let harness = harness(false).await;
    let session = SessionId::from("s");
    harness.fake.register(&session);
    let _meter = mount_meter(
        &harness.root,
        FakeMeter {
            per_message_tokens: 1,
            window: Some(1_000),
            last_usage: None,
        },
    )
    .await;

    let written = harness
        .attachments
        .write_attachment_messages(
            &session,
            &crate::support::model_ref("m"),
            &[binary_attachment(AttachmentType::Document)],
        )
        .await
        .unwrap();

    assert_eq!(written, 0);
}

#[tokio::test]
async fn write_attachment_messages_uses_registered_serializer() {
    let harness = harness(false).await;
    let session = SessionId::from("s");
    harness.fake.register(&session);
    harness
        .attachments
        .register_attachment_serialize_service(AttachmentType::File, Box::new(TextSerializer))
        .unwrap();
    let _meter = mount_meter(
        &harness.root,
        FakeMeter {
            per_message_tokens: 1,
            window: Some(1_000),
            last_usage: None,
        },
    )
    .await;

    harness
        .attachments
        .write_attachment_messages(
            &session,
            &crate::support::model_ref("m"),
            &[text_attachment(AttachmentType::File, "hello")],
        )
        .await
        .unwrap();

    assert_eq!(
        attachment_texts(&harness.fake.messages_snapshot()),
        vec!["hello"]
    );
}

#[tokio::test]
async fn session_write_error_maps_message_write_errors() {
    let write = SessionWriteError::from(MessageWriteError::SessionNotFound);
    assert!(matches!(write, SessionWriteError::SessionNotFound));
    assert!(matches!(
        SessionWriteError::from(MessageWriteError::Internal("x".into())),
        SessionWriteError::Internal(_)
    ));
}

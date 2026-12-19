use super::*;
use context_management_contracts::session::MessageExt;

/// 正常批次也要经相同的 Cordis 回调路径，避免“拒绝所有输入”误通过乱序测试。
#[tokio::test]
async fn ordered_steers_pass_validation_before_append() {
    let harness = harness(false).await;
    let session = SessionId::from("ordered-valid");
    harness.fake.register(&session);
    let _collector = collector(&harness.root, "test.ordered", |_| ordered_steers()).await;
    harness
        .attachments
        .on_collect_request(turn_start_request(&session))
        .await
        .unwrap();
    assert_eq!(
        attachment_texts(&harness.fake.messages_snapshot()),
        vec!["first", "second"]
    );
}

/// 模拟 Runtime 在交给后续收集器之前登记初始顺序。
fn ordered_steers() -> Vec<AttachmentMessage> {
    let batch = vec![
        text_attachment(attachment_subtype::STEER, "first"),
        text_attachment(attachment_subtype::STEER, "second"),
    ];
    session_state_contracts::steering::record(batch.iter().map(|item| {
        (
            item.head.id.0.as_str(),
            item.content.as_str(),
            item.head.is_mute,
        )
    }));
    batch
}

/// 其他收集器不能颠倒 Runtime 已确认的输入次序。
#[tokio::test]
async fn reordered_steers_fail_before_the_first_write() {
    let harness = harness(false).await;
    let session = SessionId::from("ordered");
    harness.fake.register(&session);
    let _collector = collector(&harness.root, "test.reorder", |_| {
        let mut batch = ordered_steers();
        batch.reverse();
        batch
    })
    .await;
    assert!(
        harness
            .attachments
            .on_collect_request(turn_start_request(&session))
            .await
            .is_err()
    );
    assert!(harness.fake.messages_snapshot().is_empty());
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
        vec![text_attachment(FILE_SUBTYPE, "later")]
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
        vec![text_attachment(FILE_SUBTYPE, "x")]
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
            &[text_attachment(FILE_SUBTYPE, "x")],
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
async fn non_string_attachments_are_written_verbatim() {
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
            &[binary_attachment(DOCUMENT_SUBTYPE)],
        )
        .await
        .unwrap();

    // 没有序列化步骤：非字符串内容的附件不会被跳过，提供方类型与内容原样写入会话。
    assert_eq!(written, 1);
    let messages = harness.fake.messages_snapshot();
    let [message] = messages.as_slice() else {
        panic!("expected a single attachment message, got {messages:?}");
    };
    assert!(
        matches!(
            message,
            Message::Attachment(body)
                if body.subtype == DOCUMENT_SUBTYPE && body.content == json!(7_u32)
        ),
        "{message:?}"
    );
}

#[tokio::test]
async fn a_muted_attachment_is_written_as_a_mute_message() {
    let harness = harness(false).await;
    let session = SessionId::from("s");
    harness.fake.register(&session);

    let written = harness
        .attachments
        .write_attachment_messages(
            &session,
            &crate::support::model_ref("m"),
            &[
                AttachmentMessage::text(attachment_subtype::STEER, "[task.notification] done")
                    .with_is_mute(true),
            ],
        )
        .await
        .unwrap();

    // 运行时自己产生的附件（任务通知）照常写入会话；`is_mute` 进入消息头，会话服务不发布
    // 它的消息事件。
    assert_eq!(written, 1);
    let messages = harness.fake.messages_snapshot();
    let [message] = messages.as_slice() else {
        panic!("expected a single attachment message");
    };
    assert!(
        matches!(
            message,
            Message::Attachment(body)
                if body.subtype == attachment_subtype::STEER
                    && body.content == json!("[task.notification] done")
        ),
        "{message:?}"
    );
    assert!(message.head().is_mute, "{message:?}");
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

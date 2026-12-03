use super::*;

#[tokio::test]
async fn collection_budget_discards_only_the_slow_phase() {
    let harness = harness(false).await;
    let session = SessionId::from("s");
    harness.fake.register(&session);
    let _slow = listen(
        &harness.root,
        "test.slow",
        Listener::<AttachmentsCollectEvent>::mapper(|_, payload| async move {
            if payload.scope != AttachmentCollectScope::AllThread {
                return Ok(payload);
            }
            tokio::time::sleep(Duration::from_millis(1_500)).await;
            Ok(payload)
        }),
    )
    .await;
    let _main = collector(&harness.root, "test.main", |_| {
        vec![text_attachment(AttachmentType::File, "main")]
    })
    .await;

    harness
        .attachments
        .on_turn_end(turn_end(&session, None))
        .await
        .unwrap();

    // 全线程阶段超时被丢弃；主线程阶段独立完成并写入。
    assert_eq!(
        attachment_texts(&harness.fake.messages_snapshot()),
        vec!["main"]
    );
}

#[tokio::test]
async fn injection_decision_drops_empty_and_duplicate_attachments() {
    let harness = harness(false).await;
    let session = SessionId::from("s");
    harness.fake.register(&session);
    let _meter = mount_meter(
        &harness.root,
        FakeMeter {
            per_message_tokens: 10,
            window: Some(1_000),
            last_usage: None,
        },
    )
    .await;

    harness
        .attachments
        .write_attachment_messages(
            &session,
            &ModelId("m".into()),
            &[
                text_attachment(AttachmentType::File, ""),
                text_attachment(AttachmentType::File, "a"),
                text_attachment(AttachmentType::File, "a"),
            ],
        )
        .await
        .unwrap();

    assert_eq!(
        attachment_texts(&harness.fake.messages_snapshot()),
        vec!["a"]
    );
}

#[tokio::test]
async fn budget_drops_attachments_that_do_not_fit() {
    let harness = harness(false).await;
    let session = SessionId::from("s");
    harness.fake.register(&session);
    let _meter = mount_meter(
        &harness.root,
        FakeMeter {
            per_message_tokens: 40_000,
            window: Some(100_000),
            last_usage: None,
        },
    )
    .await;

    harness
        .attachments
        .write_attachment_messages(
            &session,
            &ModelId("m".into()),
            &[
                text_attachment(AttachmentType::File, "a"),
                text_attachment(AttachmentType::File, "b"),
            ],
        )
        .await
        .unwrap();

    // 预算 max(20k, 50k)=50k；每条 40k，只装得下第一条。
    assert_eq!(
        attachment_texts(&harness.fake.messages_snapshot()),
        vec!["a"]
    );
}

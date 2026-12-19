use super::*;

/// 空附件只过滤自身，后续同类型附件与其他类型附件按相同规则处理。
#[tokio::test]
async fn empty_attachment_does_not_block_later_items_of_the_same_type() {
    let harness = harness(false).await;
    let session = SessionId::from("s");
    harness.fake.register(&session);
    harness
        .attachments
        .write_attachment_messages(
            &session,
            &crate::support::model_ref("m"),
            &[
                text_attachment(attachment_subtype::STEER, ""),
                text_attachment(FILE_SUBTYPE, "file"),
                text_attachment(attachment_subtype::STEER, "later"),
            ],
        )
        .await
        .unwrap();
    assert_eq!(
        attachment_texts(&harness.fake.messages_snapshot()),
        vec!["file", "later"]
    );
}

#[tokio::test]
async fn collection_budget_drops_the_slow_dispatch() {
    let harness = harness(false).await;
    let session = SessionId::from("s");
    harness.fake.register(&session);
    let _slow = listen(
        &harness.root,
        "test.slow",
        Listener::<AttachmentCollectEvent>::mapper(|_, payload| async move {
            tokio::time::sleep(Duration::from_millis(1_500)).await;
            Ok(payload)
        }),
    )
    .await;
    let _collector = collector(&harness.root, "test.collector", |_| {
        vec![text_attachment(FILE_SUBTYPE, "late")]
    })
    .await;

    harness
        .attachments
        .on_collect_request(turn_end_request(&session))
        .await
        .unwrap();

    // 超过预算的收集整体丢弃，只留下主线程自留项。
    let messages = harness.fake.messages_snapshot();
    assert!(attachment_texts(&messages).is_empty(), "超时结果不得写入");
    assert!(messages.iter().all(is_self_retained));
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
            &crate::support::model_ref("m"),
            &[
                text_attachment(FILE_SUBTYPE, ""),
                text_attachment(FILE_SUBTYPE, "a"),
                text_attachment(FILE_SUBTYPE, "a"),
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
    let harness = harness_with_meter(
        false,
        FakeMeter {
            per_message_tokens: 40_000,
            window: Some(100_000),
            last_usage: None,
        },
    )
    .await;
    let session = SessionId::from("s");
    harness.fake.register(&session);

    harness
        .attachments
        .write_attachment_messages(
            &session,
            &crate::support::model_ref("m"),
            &[
                text_attachment(FILE_SUBTYPE, "a"),
                text_attachment(FILE_SUBTYPE, "b"),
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

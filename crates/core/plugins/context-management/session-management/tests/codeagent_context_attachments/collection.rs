use super::*;

#[tokio::test]
async fn waterfall_accumulates_across_scopes_in_order() {
    let harness = harness(false).await;
    let session = SessionId::from("s");
    harness.fake.register(&session);
    let _user = collector(&harness.root, "test.user", |payload| {
        if payload.scope == AttachmentCollectScope::UserInput {
            vec![text_attachment(AttachmentType::File, "user")]
        } else {
            Vec::new()
        }
    })
    .await;
    let _all = collector(&harness.root, "test.all", |payload| {
        if payload.scope == AttachmentCollectScope::AllThread {
            vec![text_attachment(AttachmentType::File, "all")]
        } else {
            Vec::new()
        }
    })
    .await;
    let _main = collector(&harness.root, "test.main", |payload| {
        if payload.scope == AttachmentCollectScope::MainThread {
            vec![text_attachment(AttachmentType::File, "main")]
        } else {
            Vec::new()
        }
    })
    .await;

    harness
        .attachments
        .on_turn_start(turn_start(&session, "hi", vec![user_message("hi")]))
        .await
        .unwrap();

    assert_eq!(
        attachment_texts(&harness.fake.messages_snapshot()),
        vec!["user", "all", "main"]
    );
}

#[tokio::test]
async fn subagent_turn_skips_main_thread_collection() {
    let harness = harness(false).await;
    let session = SessionId::from("s");
    harness.fake.register(&session);
    let _all = collector(&harness.root, "test.all", |payload| {
        if payload.scope == AttachmentCollectScope::AllThread {
            vec![text_attachment(AttachmentType::File, "all")]
        } else {
            Vec::new()
        }
    })
    .await;
    let _main = collector(&harness.root, "test.main", |payload| {
        if payload.scope == AttachmentCollectScope::MainThread {
            vec![text_attachment(AttachmentType::File, "main")]
        } else {
            Vec::new()
        }
    })
    .await;

    harness
        .attachments
        .on_turn_end(turn_end(&session, Some("sub")))
        .await
        .unwrap();

    assert_eq!(
        attachment_texts(&harness.fake.messages_snapshot()),
        vec!["all"]
    );
}

#[tokio::test]
async fn dispatch_error_propagates() {
    let harness = harness(false).await;
    let session = SessionId::from("s");
    harness.fake.register(&session);
    let _failing = listen(
        &harness.root,
        "test.failing",
        Listener::<AttachmentsCollectEvent>::mapper(|_, _payload| async move {
            Err(CallbackError::new("boom"))
        }),
    )
    .await;

    assert!(matches!(
        harness
            .attachments
            .on_turn_end(turn_end(&session, None))
            .await,
        Err(SessionWriteError::Internal(_))
    ));
}

#[tokio::test]
async fn cancelled_turn_skips_dynamic_collection() {
    let harness = harness(false).await;
    let session = SessionId::from("s");
    harness.fake.register(&session);
    let _collector = collector(&harness.root, "test.collector", |_| {
        vec![text_attachment(AttachmentType::File, "x")]
    })
    .await;
    let payload = turn_end(&session, None);
    payload.tool_use_context.cancellation.cancel();

    assert_eq!(harness.attachments.on_turn_end(payload).await.unwrap(), 0);
    assert!(harness.fake.messages_snapshot().is_empty());
}

#[tokio::test]
async fn date_change_and_token_usage_are_self_retained() {
    let harness = harness(false).await;
    let session = SessionId::from("s");
    harness.fake.register(&session);
    let usage = NormalizedTokenUsage {
        output_tokens: 7,
        ..NormalizedTokenUsage::default()
    };
    let _meter = mount_meter(
        &harness.root,
        FakeMeter {
            per_message_tokens: 10,
            window: Some(1_000),
            last_usage: Some(usage),
        },
    )
    .await;

    harness
        .attachments
        .on_turn_end(turn_end(&session, None))
        .await
        .unwrap();

    let messages = harness.fake.messages_snapshot();
    assert!(messages.iter().any(|message| message.content.iter().any(
        |block| matches!(block, MessageBlock::Attachment(value) if value["type"] == "date_change")
    )));
    assert!(messages.iter().any(|message| message.content.iter().any(
        |block| matches!(block, MessageBlock::Attachment(value) if value["type"] == "token_usage")
    )));
}

#[tokio::test]
async fn agentloop_turn_events_trigger_collection() {
    let (runtime, root) = support::runtime();
    let fake = Arc::new(FakeSession::new());
    let session = SessionId::from("s");
    fake.register(&session);
    root.plugin(support::FakeSessionPlugin, fake.clone())
        .await
        .unwrap();
    let attachments = Arc::new(Mutex::new(Some(Vec::<String>::new())));
    let _collector = collector(&root, "test.collector", {
        let attachments = Arc::clone(&attachments);
        move |_| {
            attachments
                .lock()
                .unwrap()
                .as_mut()
                .unwrap()
                .push("collected".into());
            vec![text_attachment(AttachmentType::File, "collected")]
        }
    })
    .await;
    root.plugin(ContextAttachmentsPlugin, ()).await.unwrap();

    let before = fake.messages_snapshot().len();
    root.parallel::<TurnEndEvent>(TurnEndPayload {
        session_id: session.clone(),
        turn_id: TurnId::new("turn"),
        model: ModelId("m".into()),
        tool_use_context: tool_ctx(None),
        messages: Vec::new(),
        query_source: QuerySource("test".into()),
    })
    .await
    .unwrap();

    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while fake.messages_snapshot().len() == before {
        assert!(std::time::Instant::now() < deadline, "timed out");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    drop(runtime);
}

#[tokio::test]
async fn subscription_count_is_observed_by_collector() {
    let harness = harness(false).await;
    let session = SessionId::from("s");
    harness.fake.register(&session);
    let calls = Arc::new(AtomicUsize::new(0));
    let _collector = collector(&harness.root, "test.collector", {
        let calls = Arc::clone(&calls);
        move |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            Vec::new()
        }
    })
    .await;

    harness
        .attachments
        .on_turn_end(turn_end(&session, None))
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2, "all_thread + main_thread");
}

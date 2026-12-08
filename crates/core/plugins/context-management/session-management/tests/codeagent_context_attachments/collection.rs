use super::*;

#[tokio::test]
async fn waterfall_accumulates_every_collector_in_registration_order() {
    let harness = harness(false).await;
    let session = SessionId::from("s");
    harness.fake.register(&session);
    let _first = collector(&harness.root, "test.first", |_| {
        vec![text_attachment(AttachmentType::File, "first")]
    })
    .await;
    let _second = collector(&harness.root, "test.second", |_| {
        vec![text_attachment(AttachmentType::File, "second")]
    })
    .await;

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

#[tokio::test]
async fn every_lifecycle_stage_dispatches_once_with_its_own_phase() {
    let harness = harness(false).await;
    let session = SessionId::from("s");
    harness.fake.register(&session);
    let phases = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let _collector = collector(&harness.root, "test.phases", {
        let phases = Arc::clone(&phases);
        move |payload| {
            phases.lock().unwrap().push(phase_label(&payload.phase));
            vec![text_attachment(AttachmentType::File, "once")]
        }
    })
    .await;

    harness
        .attachments
        .on_collect_request(user_prompt_request(&session))
        .await
        .unwrap();
    harness
        .attachments
        .on_collect_request(turn_start_request(&session))
        .await
        .unwrap();
    harness
        .attachments
        .on_collect_request(turn_end_request(&session))
        .await
        .unwrap();

    assert_eq!(
        *phases.lock().unwrap(),
        vec!["user_prompt_submit", "turn_start", "turn_end"]
    );
    assert_eq!(attachment_texts(&harness.fake.messages_snapshot()).len(), 3);
}

#[tokio::test]
async fn payload_carries_session_messages_source_and_prompt() {
    let harness = harness(false).await;
    let session = SessionId::from("s");
    harness.fake.register(&session);
    harness.fake.set_messages(vec![user_message("earlier")]);
    let seen = Arc::new(Mutex::new(Vec::<(usize, String, String)>::new()));
    let _collector = collector(&harness.root, "test.payload", {
        let seen = Arc::clone(&seen);
        move |payload| {
            let prompt = match &payload.phase {
                AttachmentCollectPhase::UserPromptSubmit { prompt } => prompt.text.clone(),
                _ => String::new(),
            };
            seen.lock().unwrap().push((
                payload.messages.len(),
                payload.query_source.0.clone(),
                prompt,
            ));
            Vec::new()
        }
    })
    .await;

    harness
        .attachments
        .on_collect_request(user_prompt_request(&session))
        .await
        .unwrap();

    // 消息取自会话，来源与输入由 loop 事件带入。
    assert_eq!(
        *seen.lock().unwrap(),
        vec![(1, "main".to_string(), "hi".to_string())]
    );
}

#[tokio::test]
async fn subagent_source_skips_self_retained_items() {
    let harness = harness_with_meter(
        false,
        FakeMeter {
            per_message_tokens: 10,
            window: Some(1_000),
            last_usage: None,
        },
    )
    .await;
    let session = SessionId::from("s");
    harness.fake.register(&session);
    let _collector = collector(&harness.root, "test.collector", |_| {
        vec![text_attachment(AttachmentType::File, "collected")]
    })
    .await;

    harness
        .attachments
        .on_collect_request(collect_request(
            &session,
            AttachmentCollectPhase::TurnEnd {
                turn_id: TurnId::new("turn-test"),
            },
            "subagent",
            CancellationToken::new(),
        ))
        .await
        .unwrap();

    let messages = harness.fake.messages_snapshot();
    assert_eq!(attachment_texts(&messages), vec!["collected"]);
    assert!(
        !messages.iter().any(is_self_retained),
        "子代理轮次不注入自留项"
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
        Listener::<AttachmentCollectEvent>::mapper(|_, _payload| async move {
            Err(CallbackError::new("boom"))
        }),
    )
    .await;

    assert!(matches!(
        harness
            .attachments
            .on_collect_request(turn_end_request(&session))
            .await,
        Err(SessionWriteError::Internal(_))
    ));
}

#[tokio::test]
async fn cancelled_run_skips_dynamic_collection() {
    let harness = harness(false).await;
    let session = SessionId::from("s");
    harness.fake.register(&session);
    let _collector = collector(&harness.root, "test.collector", |_| {
        vec![text_attachment(AttachmentType::File, "x")]
    })
    .await;
    let cancellation = CancellationToken::new();
    cancellation.cancel();

    assert_eq!(
        harness
            .attachments
            .on_collect_request(collect_request(
                &session,
                AttachmentCollectPhase::TurnEnd {
                    turn_id: TurnId::new("turn-test"),
                },
                "main",
                cancellation,
            ))
            .await
            .unwrap(),
        0
    );
    assert!(harness.fake.messages_snapshot().is_empty());
}

#[tokio::test]
async fn date_change_and_token_usage_are_self_retained() {
    let usage = NormalizedTokenUsage {
        output_tokens: 7,
        ..NormalizedTokenUsage::default()
    };
    let harness = harness_with_meter(
        false,
        FakeMeter {
            per_message_tokens: 10,
            window: Some(1_000),
            last_usage: Some(usage),
        },
    )
    .await;
    // 跨日通知状态挂在进程上，本用例用专属会话，避免与其他用例共享同一份日期状态。
    let session = SessionId::from("date-self-retained");
    harness.fake.register(&session);

    harness
        .attachments
        .on_collect_request(turn_end_request(&session))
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
async fn date_change_is_not_repeated_across_collection_phases() {
    let harness = harness(false).await;
    let session = SessionId::from("date-repeat-guard");
    harness.fake.register(&session);

    // 同一会话的两个时机各收集一次：跨日通知只落在会话里一次。
    harness
        .attachments
        .on_collect_request(user_prompt_request(&session))
        .await
        .unwrap();
    harness
        .attachments
        .on_collect_request(turn_start_request(&session))
        .await
        .unwrap();

    let count = harness
        .fake
        .messages_snapshot()
        .iter()
        .filter(|message| {
            message.content.iter().any(
                |block| matches!(block, MessageBlock::Attachment(value) if value["type"] == "date_change"),
            )
        })
        .count();
    assert_eq!(count, 1, "同一天的跨日通知不应重复写入会话");
}

#[tokio::test]
async fn collect_attachments_returns_results_without_writing_the_session() {
    let harness = harness(false).await;
    let session = SessionId::from("s");
    harness.fake.register(&session);
    let _collector = collector(&harness.root, "test.collector", |_| {
        vec![text_attachment(AttachmentType::File, "assembled")]
    })
    .await;

    let collected = harness
        .attachments
        .collect_attachments(assembly_payload(&session))
        .await;

    assert_eq!(raw_attachment_texts(&collected), vec!["assembled"]);
    assert!(
        harness.fake.messages_snapshot().is_empty(),
        "组装期收集只进请求，不写会话"
    );
}

#[tokio::test]
async fn loop_lifecycle_hook_collects_and_writes_attachments() {
    let (runtime, root) = support::runtime();
    let fake = Arc::new(FakeSession::new());
    let session = SessionId::from("s");
    fake.register(&session);
    root.plugin(support::FakeSessionPlugin, fake.clone())
        .await
        .unwrap();
    let _collector = collector(&root, "test.collector", |_| {
        vec![text_attachment(AttachmentType::File, "collected")]
    })
    .await;
    root.plugin(ContextAttachmentsPlugin, ()).await.unwrap();

    // 执行域只按既有约定发布 agent loop 生命周期；上下文插件订阅它完成收集、序列化与写入，
    // 执行域不需要认识任何附件事件。
    use agent_runtime_contracts::execution_and_scheduling::{LoopPayload, RunId};
    // 与插件订阅的是同一个类型，见 plugin/codeagent/context_attachments.rs 的说明。
    #[allow(deprecated)]
    use agent_runtime_contracts::services::execution_and_scheduling::LoopLifecycleWaterfall;
    use agent_runtime_contracts::services::execution_and_scheduling::{
        LoopLifecycleHook, LoopLifecycleStage,
    };
    let hook = LoopLifecycleHook {
        session_id: session.clone(),
        run_id: RunId::new("run-test"),
        turn_id: Some(TurnId::new("turn-test")),
        stage: LoopLifecycleStage::AfterTurnEnd,
        payload: LoopPayload::default(),
    };
    let payload = root
        .waterfall::<LoopLifecycleWaterfall, _, _>(hook, |hook| async move { Ok(hook.payload) })
        .await
        .unwrap();
    drop(payload);

    assert_eq!(
        attachment_texts(&fake.messages_snapshot()),
        vec!["collected"]
    );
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
        .on_collect_request(turn_end_request(&session))
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1, "一次生命周期事件分发一次");
}

use super::*;

#[tokio::test]
async fn waterfall_accumulates_every_collector_in_registration_order() {
    let harness = harness(false).await;
    let session = SessionId::from("s");
    harness.fake.register(&session);
    let _first = collector(&harness.root, "test.first", |_| {
        vec![text_attachment(FILE_SUBTYPE, "first")]
    })
    .await;
    let _second = collector(&harness.root, "test.second", |_| {
        vec![text_attachment(FILE_SUBTYPE, "second")]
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
            vec![text_attachment(FILE_SUBTYPE, "once")]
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
async fn subagent_source_only_skips_usage_attachments() {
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
        vec![text_attachment(FILE_SUBTYPE, "collected")]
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
    // 系统提示词不再注入日期，子代理会话同样需要"今天"：日期提醒照常注入。
    assert_eq!(
        attachment_count(&messages, attachment_subtype::DATE_CHANGE),
        1,
        "子代理会话同样收到日期提醒"
    );
    // 用量类自留项仍只属于主线程。
    assert_eq!(
        attachment_count(&messages, attachment_subtype::TOKEN_USAGE),
        0,
        "子代理轮次不注入用量类自留项"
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
        vec![text_attachment(FILE_SUBTYPE, "x")]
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
async fn usage_attachments_are_injected_once_per_turn_at_turn_start() {
    let usage = NormalizedTokenUsage {
        output_tokens: 7_u64,
        ..NormalizedTokenUsage::default()
    };
    let harness = harness_with_meter(
        false,
        FakeMeter {
            per_message_tokens: 10_u64,
            window: Some(1_000_u64),
            last_usage: Some(usage),
        },
    )
    .await;
    // 跨日通知状态挂在进程上，本用例用专属会话，避免与其他用例共享同一份日期状态。
    let session = SessionId::from("date-self-retained");
    harness.fake.register(&session);

    // 一轮的三个时机各收集一次。
    for request in [
        user_prompt_request(&session),
        turn_start_request(&session),
        turn_end_request(&session),
    ] {
        harness
            .attachments
            .on_collect_request(request)
            .await
            .unwrap();
    }

    let messages = harness.fake.messages_snapshot();
    let date_notices: Vec<&Message> = messages
        .iter()
        .filter(|message| is_attachment_of(message, attachment_subtype::DATE_CHANGE))
        .collect();
    assert_eq!(date_notices.len(), 1_usize, "跨日通知只注入一次");
    assert!(
        date_notices[0].head().is_mute,
        "跨日通知只给模型看，界面不渲染它"
    );
    assert_eq!(
        attachment_count(&messages, attachment_subtype::OUTPUT_TOKEN_USAGE),
        0_usize,
        "输出用量附件已移除"
    );
    assert_eq!(
        attachment_count(&messages, attachment_subtype::TOKEN_USAGE),
        0,
        "token_usage 默认关闭"
    );
}

/// 用例期间打开 `token_usage` 附件的开关；结束时（含 panic）恢复，避免影响其他用例。
struct EnableTokenUsage;

impl Drop for EnableTokenUsage {
    fn drop(&mut self) {
        unsafe { std::env::remove_var("CODEAGENT3_ENABLE_TOKEN_USAGE_ATTACHMENT") }
    }
}

/// 会话里指定提供方类型的附件消息条数。
fn attachment_count(messages: &[Message], subtype: &str) -> usize {
    messages
        .iter()
        .filter(|message| is_attachment_of(message, subtype))
        .count()
}

#[tokio::test]
async fn token_usage_is_injected_once_per_turn_only_when_enabled() {
    let usage = NormalizedTokenUsage {
        output_tokens: 7,
        ..NormalizedTokenUsage::default()
    };
    let harness = harness_with_meter_and_catalog(
        true,
        FakeMeter {
            per_message_tokens: 10,
            window: Some(1_000),
            last_usage: Some(usage),
        },
        vec![named_tool("Read")],
    )
    .await;
    let _switch = EnableTokenUsage;
    // SAFETY: harness 持有独占环境锁，开关守卫先于 harness 释放。
    unsafe { std::env::set_var("CODEAGENT3_ENABLE_TOKEN_USAGE_ATTACHMENT", "1") };
    let session = SessionId::from("token-usage-switch");
    harness.fake.register(&session);

    // 两轮，每轮依次经过用户输入提交 / 轮次开始 / 轮次结束。
    for _ in 0..2 {
        for request in [
            user_prompt_request(&session),
            turn_start_request(&session),
            turn_end_request(&session),
        ] {
            harness
                .attachments
                .on_collect_request(request)
                .await
                .unwrap();
        }
    }

    // 只在轮次开始注入：两轮共两条，用户输入提交与轮次结束不再重复注入。
    assert_eq!(
        attachment_count(
            &harness.fake.messages_snapshot(),
            attachment_subtype::TOKEN_USAGE
        ),
        2
    );
}

#[tokio::test]
async fn token_usage_counts_tool_definitions_when_the_catalog_is_present() {
    let harness = harness_with_meter_and_catalog(
        true,
        FakeMeter {
            per_message_tokens: 10,
            window: Some(1_000),
            last_usage: None,
        },
        vec![named_tool("Read"), named_tool("Bash")],
    )
    .await;
    let _switch = EnableTokenUsage;
    // SAFETY: harness 持有独占环境锁，开关守卫先于 harness 释放。
    unsafe { std::env::set_var("CODEAGENT3_ENABLE_TOKEN_USAGE_ATTACHMENT", "1") };
    let session = SessionId::from("token-usage-tools");
    harness.fake.register(&session);

    // 轮次开始此时会话里只有用户输入提交写入的跨日通知：1 条消息 + 2 个工具定义。
    for request in [
        user_prompt_request(&session),
        turn_start_request(&session),
        turn_end_request(&session),
    ] {
        harness
            .attachments
            .on_collect_request(request)
            .await
            .unwrap();
    }

    assert_eq!(
        token_usage_texts(&harness.fake.messages_snapshot()),
        vec!["Current context usage: 30 tokens.".to_string()]
    );
}

#[tokio::test]
async fn token_usage_is_skipped_without_the_tool_catalog() {
    let harness = harness_with_meter(
        true,
        FakeMeter {
            per_message_tokens: 10,
            window: Some(1_000),
            last_usage: None,
        },
    )
    .await;
    let _switch = EnableTokenUsage;
    // SAFETY: harness 持有独占环境锁，开关守卫先于 harness 释放。
    unsafe { std::env::set_var("CODEAGENT3_ENABLE_TOKEN_USAGE_ATTACHMENT", "1") };
    let session = SessionId::from("token-usage-no-catalog");
    harness.fake.register(&session);

    for request in [
        user_prompt_request(&session),
        turn_start_request(&session),
        turn_end_request(&session),
    ] {
        harness
            .attachments
            .on_collect_request(request)
            .await
            .unwrap();
    }

    // 工具目录缺席：只计消息会少报用量，本轮宁可不注入，只留 debug。
    assert!(token_usage_texts(&harness.fake.messages_snapshot()).is_empty());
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

    assert_eq!(
        attachment_count(
            &harness.fake.messages_snapshot(),
            attachment_subtype::DATE_CHANGE
        ),
        1,
        "同一天的跨日通知不应重复写入会话"
    );
}

/// 会话里日期附件的正文，按消息顺序。
fn date_change_texts(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .filter_map(|message| match message {
            Message::Attachment(body) if body.subtype == attachment_subtype::DATE_CHANGE => {
                body.content.as_str().map(ToString::to_string)
            }
            _ => None,
        })
        .collect()
}

/// 一条历史日期附件：模拟恢复/重启后会话日志里已有的日期，判定只看它的正文日期。
fn logged_date_message(date: chrono::NaiveDate) -> Message {
    Message::Attachment(
        AttachmentMessage::text(
            attachment_subtype::DATE_CHANGE,
            format!("Today's date is {date}."),
        )
        .with_is_mute(true),
    )
}

/// 会话里还没有日期附件：首次注入用首日口径，明确不说"日期已变"。
#[tokio::test]
async fn the_first_date_attachment_does_not_announce_a_change() {
    let harness = harness(false).await;
    let session = SessionId::from("date-first");
    harness.fake.register(&session);

    harness
        .attachments
        .on_collect_request(user_prompt_request(&session))
        .await
        .unwrap();

    let today = chrono::Local::now().date_naive();
    let notices = date_change_texts(&harness.fake.messages_snapshot());
    assert_eq!(notices, vec![format!("Today's date is {today}.")]);
    let written = harness
        .fake
        .messages_snapshot()
        .into_iter()
        .find(|message| is_attachment_of(message, attachment_subtype::DATE_CHANGE))
        .expect("the first date attachment is written");
    assert!(written.head().is_mute, "日期提醒是静音附件");
}

/// 会话日志里已经有一份今天的日期（插件代次重建/恢复后重新判定）：不再重复写入。
#[tokio::test]
async fn a_logged_date_for_today_suppresses_the_notice() {
    let harness = harness(false).await;
    let session = SessionId::from("date-logged-today");
    harness.fake.register(&session);
    harness
        .fake
        .set_messages(vec![logged_date_message(chrono::Local::now().date_naive())]);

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

    assert_eq!(
        date_change_texts(&harness.fake.messages_snapshot()).len(),
        1,
        "同一天的日期附件只保留恢复出来的那一条"
    );
}

/// 会话日志里的日期是更早一天：注入变化口径的通知。
#[tokio::test]
async fn a_logged_date_from_an_earlier_day_announces_the_change() {
    let harness = harness(false).await;
    let session = SessionId::from("date-logged-earlier");
    harness.fake.register(&session);
    let today = chrono::Local::now().date_naive();
    let yesterday = today - chrono::Duration::days(1);
    harness
        .fake
        .set_messages(vec![logged_date_message(yesterday)]);

    harness
        .attachments
        .on_collect_request(user_prompt_request(&session))
        .await
        .unwrap();

    let notices = date_change_texts(&harness.fake.messages_snapshot());
    let expected = format!("The date has changed. Today's date is now {today}.");
    assert_eq!(
        notices.last().map(String::as_str),
        Some(expected.as_str()),
        "跨日通知用变化口径：{notices:?}"
    );
}

/// 会话创建：没有日期附件时写首日正文，明确不说"日期已变"。
#[tokio::test]
async fn session_creation_writes_the_first_date_wording() {
    let harness = harness(false).await;
    let session = SessionId::from("create-date-first");
    harness.fake.register(&session);

    harness.attachments.on_session_created(&session).await;

    let today = chrono::Local::now().date_naive();
    let notices = date_change_texts(&harness.fake.messages_snapshot());
    assert_eq!(notices, vec![format!("Today's date is {today}.")]);
    let written = harness
        .fake
        .messages_snapshot()
        .into_iter()
        .find(|message| is_attachment_of(message, attachment_subtype::DATE_CHANGE))
        .expect("the creation date attachment is written");
    assert!(written.head().is_mute, "日期提醒是静音附件");
}

/// 会话创建：会话里已有今天的日期（例如 fork 复制的历史）时不重复注入。
#[tokio::test]
async fn session_creation_skips_a_logged_date_for_today() {
    let harness = harness(false).await;
    let session = SessionId::from("create-date-today");
    harness.fake.register(&session);
    harness
        .fake
        .set_messages(vec![logged_date_message(chrono::Local::now().date_naive())]);

    harness.attachments.on_session_created(&session).await;

    assert_eq!(
        date_change_texts(&harness.fake.messages_snapshot()).len(),
        1,
        "同一天不重复注入"
    );
}

/// 会话创建：会话里是更早一天时按变化口径补一条。
#[tokio::test]
async fn session_creation_announces_a_change_for_an_earlier_log() {
    let harness = harness(false).await;
    let session = SessionId::from("create-date-earlier");
    harness.fake.register(&session);
    let today = chrono::Local::now().date_naive();
    harness
        .fake
        .set_messages(vec![logged_date_message(today - chrono::Duration::days(1))]);

    harness.attachments.on_session_created(&session).await;

    let notices = date_change_texts(&harness.fake.messages_snapshot());
    let expected = format!("The date has changed. Today's date is now {today}.");
    assert_eq!(notices.last().map(String::as_str), Some(expected.as_str()));
}

#[tokio::test]
async fn collect_attachments_returns_results_without_writing_the_session() {
    let harness = harness(false).await;
    let session = SessionId::from("s");
    harness.fake.register(&session);
    let _collector = collector(&harness.root, "test.collector", |_| {
        vec![text_attachment(FILE_SUBTYPE, "assembled")]
    })
    .await;

    let collected = harness
        .attachments
        .collect_attachments(assembly_payload(&session))
        .await
        .expect("the collection finishes");

    assert_eq!(raw_attachment_texts(&collected), vec!["assembled"]);
    assert!(
        harness.fake.messages_snapshot().is_empty(),
        "收集接口只返回收集结果，不写会话；组装期收集到的附件由请求组装写入会话"
    );
}

#[tokio::test]
async fn loop_lifecycle_hook_collects_and_writes_attachments() {
    let _env = env_lock(false);
    let (runtime, root) = support::runtime();
    let fake = Arc::new(FakeSession::new());
    let session = SessionId::from("s");
    fake.register(&session);
    root.plugin(support::FakeSessionPlugin, fake.clone())
        .await
        .unwrap();
    let _collector = collector(&root, "test.collector", |_| {
        vec![text_attachment(FILE_SUBTYPE, "collected")]
    })
    .await;
    root.plugin(ContextAttachmentsPlugin, ()).await.unwrap();

    // 执行域只按既有约定发布 agent loop 生命周期；上下文插件订阅它完成收集与写入，
    // 执行域不需要认识任何附件事件。
    use agent_runtime_contracts::execution_and_scheduling::{LoopPayload, RunId, UsageSummary};
    use agent_runtime_contracts::services::execution_and_scheduling::events::LoopLifecycleWaterfall;
    use agent_runtime_contracts::services::execution_and_scheduling::{
        LoopLifecycleHook, LoopLifecycleStage,
    };
    let hook = LoopLifecycleHook {
        session_id: session.clone(),
        run_id: RunId::new("run-test"),
        turn_id: Some(TurnId::new("turn-test")),
        stage: LoopLifecycleStage::AfterTurnEnd,
        payload: LoopPayload::default(),
        // 用量字段不在本用例的关注点内，给中性值。
        run_usage: UsageSummary::default(),
        turn_usage: None,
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

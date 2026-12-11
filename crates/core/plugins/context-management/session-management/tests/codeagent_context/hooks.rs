use super::*;

#[tokio::test]
async fn pre_context_final_overrides_system_prompt_and_tools() {
    let (_runtime, root, context) = mounted(Arc::new(support::FakeSession::new())).await;
    let s = SessionId::from("s");
    let _hook = subscribe(
        &root,
        Listener::<ContextPreContextEvent>::sync(|_, _| {
            Ok(PreContextDecision {
                action: DecisionAction::Final,
                system_message_edits: vec![
                    SystemMessageEdit::Override(vec![system_block("X")]),
                    SystemMessageEdit::Append(vec![system_block("Y")]),
                ],
                additional_attachments: vec![],
                tools_override: Some(vec![tool_schema()]),
            })
        }),
    )
    .await;
    let handle = context.api.create_session_context(&s).await.unwrap();

    let request = handle
        .get_request_context(&s, None, model(), query_source())
        .await
        .unwrap();

    assert_eq!(system_texts(&request), ["X", "Y"]);
    assert_eq!(request.tools.len(), 1);
}

#[tokio::test]
async fn pre_context_abort_returns_empty_context() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", MessageRole::User)]);
    let (_runtime, root, context) = mounted(fake.clone()).await;
    // 挂载工具目录：Abort 后工具清单必须真的清空，而不是"本来就没工具"。
    let _catalog = root
        .plugin(
            FakeCatalogPlugin,
            FakeCatalogConfig::new(
                ToolsContext {
                    definitions: vec![tool()],
                },
                Arc::new(Mutex::new(Vec::new())),
            ),
        )
        .await
        .unwrap();
    let s = SessionId::from("s");
    let _hook = subscribe(
        &root,
        Listener::<ContextPreContextEvent>::sync(|_, _| {
            Ok(PreContextDecision {
                action: DecisionAction::Abort,
                system_message_edits: vec![],
                additional_attachments: vec![],
                tools_override: Some(vec![tool_schema(), tool_schema()]),
            })
        }),
    )
    .await;
    let handle = context.api.create_session_context(&s).await.unwrap();

    let request = handle
        .get_request_context(&s, None, model(), query_source())
        .await
        .unwrap();

    assert!(request.system.is_empty());
    assert!(request.messages.is_empty());
    // Abort 与 Final 互斥：工具清单清空，`tools_override` 不生效。
    assert!(request.tools.is_empty());
    assert_eq!(request.session_id, s);
    assert_eq!(request.revision.revision_id, fake.revision().to_string());
    assert_eq!(request.model, model());
}

#[tokio::test]
async fn pre_context_error_fails_open() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![
        msg("m1", MessageRole::User),
        msg("m2", MessageRole::Assistant),
    ]);
    let (_runtime, root, context) = mounted(fake.clone()).await;
    let s = SessionId::from("s");
    // 记录订阅方确实被轮询：fail-open 必须是"出错后放行"，而不是"从未调用"。
    let polls = Arc::new(Mutex::new(0_usize));
    let count = Arc::clone(&polls);
    let _hook = subscribe(
        &root,
        Listener::<ContextPreContextEvent>::sync(move |_, _| {
            *count.lock().unwrap() += 1;
            Err(CallbackError::new("boom"))
        }),
    )
    .await;
    let handle = context.api.create_session_context(&s).await.unwrap();

    let request = handle
        .get_request_context(&s, None, model(), query_source())
        .await
        .unwrap();

    assert_eq!(*polls.lock().unwrap(), 1);
    assert_default_assembly(&request, &fake, &s);
}

#[tokio::test]
async fn post_context_final_overrides_system_prompt_and_tools() {
    let (_runtime, root, context) = mounted(Arc::new(support::FakeSession::new())).await;
    let s = SessionId::from("s");
    let _hook = subscribe(
        &root,
        Listener::<ContextPostContextEvent>::sync(|_, _| {
            Ok(PostContextDecision {
                action: DecisionAction::Final,
                system_message_edits: vec![SystemMessageEdit::Override(vec![system_block("P")])],
                additional_attachments: vec![],
                tools_override: Some(vec![tool_schema()]),
            })
        }),
    )
    .await;
    let handle = context.api.create_session_context(&s).await.unwrap();

    let request = handle
        .get_request_context(&s, None, model(), query_source())
        .await
        .unwrap();

    assert_eq!(system_texts(&request), ["P"]);
    assert_eq!(request.tools.len(), 1);
}

#[tokio::test]
async fn post_context_abort_is_ignored() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![
        msg("m1", MessageRole::User),
        msg("m2", MessageRole::Assistant),
    ]);
    let (_runtime, root, context) = mounted(fake.clone()).await;
    let s = SessionId::from("s");
    let _hook = subscribe(
        &root,
        Listener::<ContextPostContextEvent>::sync(|_, _| {
            Ok(PostContextDecision {
                action: DecisionAction::Abort,
                system_message_edits: vec![SystemMessageEdit::Override(vec![system_block(
                    "dropped",
                )])],
                additional_attachments: vec![attachment("dropped.txt")],
                tools_override: Some(vec![tool_schema()]),
            })
        }),
    )
    .await;
    let handle = context.api.create_session_context(&s).await.unwrap();

    let request = handle
        .get_request_context(&s, None, model(), query_source())
        .await
        .unwrap();

    assert_default_assembly(&request, &fake, &s);
}

#[tokio::test]
async fn post_context_error_fails_open() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![
        msg("m1", MessageRole::User),
        msg("m2", MessageRole::Assistant),
    ]);
    let (_runtime, root, context) = mounted(fake.clone()).await;
    let s = SessionId::from("s");
    // 记录订阅方确实被轮询：fail-open 必须是"出错后放行"，而不是"从未调用"。
    let polls = Arc::new(Mutex::new(0_usize));
    let count = Arc::clone(&polls);
    let _hook = subscribe(
        &root,
        Listener::<ContextPostContextEvent>::sync(move |_, _| {
            *count.lock().unwrap() += 1;
            Err(CallbackError::new("boom"))
        }),
    )
    .await;
    let handle = context.api.create_session_context(&s).await.unwrap();

    let request = handle
        .get_request_context(&s, None, model(), query_source())
        .await
        .unwrap();

    assert_eq!(*polls.lock().unwrap(), 1);
    assert_default_assembly(&request, &fake, &s);
}

#[tokio::test]
async fn get_usage_returns_latest_nonzero_usage() {
    let fake = Arc::new(support::FakeSession::new());
    let usage = NormalizedTokenUsage {
        input_tokens: 10,
        ..NormalizedTokenUsage::default()
    };
    let mut recorded = msg("a1", MessageRole::Assistant);
    recorded.usage = Some(usage);
    let mut unfinished = msg("a2", MessageRole::Assistant);
    unfinished.usage = Some(NormalizedTokenUsage::default());
    let mut synthesized = msg("a3", MessageRole::Assistant);
    synthesized.usage = Some(NormalizedTokenUsage {
        input_tokens: 99,
        ..NormalizedTokenUsage::default()
    });
    synthesized.synthesized = true;
    fake.set_messages(vec![recorded, unfinished, synthesized]);
    let (_runtime, root, context) =
        mounted_with_setup(fake.clone(), FakePrompt::new("SYS"), |root| async move {
            root.plugin(
                FakeMeterPlugin,
                Arc::new(FakeMeter::working(0, 0, 0, 100_000).with_last_usage(usage)),
            )
            .await
            .unwrap();
        })
        .await;
    let s = SessionId::from("s");
    let handle = context.api.create_session_context(&s).await.unwrap();

    // 用量由 meter 提供：context 只转发。
    assert_eq!(handle.get_usage(&s, None).await.unwrap(), Some(usage));
}

#[tokio::test]
async fn get_usage_returns_none_without_usage() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![
        msg("m1", MessageRole::User),
        msg("a1", MessageRole::Assistant),
    ]);
    let (_runtime, root, context) =
        mounted_with_setup(fake.clone(), FakePrompt::new("SYS"), |root| async move {
            root.plugin(
                FakeMeterPlugin,
                Arc::new(FakeMeter::working(0, 0, 0, 100_000)),
            )
            .await
            .unwrap();
        })
        .await;
    let s = SessionId::from("s");
    let handle = context.api.create_session_context(&s).await.unwrap();

    assert_eq!(handle.get_usage(&s, None).await.unwrap(), None);
    assert!(matches!(
        handle.get_usage(&SessionId::from("ghost"), None).await,
        Err(ViewError::SessionNotFound)
    ));
}

#[tokio::test]
async fn pre_context_payload_carries_messages_tools_model_and_query_source() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![
        msg("m1", MessageRole::User),
        msg("m2", MessageRole::Assistant),
    ]);
    let (_runtime, root, context) =
        mounted_with_setup(fake, FakePrompt::new("SYS"), |root| async move {
            root.plugin(
                FakeCatalogPlugin,
                FakeCatalogConfig::new(
                    ToolsContext {
                        definitions: vec![tool()],
                    },
                    Arc::new(Mutex::new(Vec::new())),
                ),
            )
            .await
            .unwrap();
        })
        .await;
    let s = SessionId::from("s");
    let seen: Arc<Mutex<Option<PreContextPayload>>> = Arc::new(Mutex::new(None));
    let capture = Arc::clone(&seen);
    let _hook = subscribe(
        &root,
        Listener::<ContextPreContextEvent>::around(move |_, payload, next| {
            let capture = Arc::clone(&capture);
            Box::pin(async move {
                *capture.lock().unwrap() = Some(payload.clone());
                next.run(payload).await
            })
        }),
    )
    .await;
    let handle = context.api.create_session_context(&s).await.unwrap();

    let source = QuerySource("subagent".into());
    handle
        .get_request_context(
            &s,
            None,
            crate::support::model_ref("model-x"),
            source.clone(),
        )
        .await
        .unwrap();

    let payload = seen
        .lock()
        .unwrap()
        .take()
        .expect("pre_context subscriber was not invoked");
    assert_eq!(payload.model, crate::support::model_ref("model-x"));
    assert_eq!(payload.query_source, source);
    assert_eq!(payload.session_id, s);
    // 订阅方看到的是即将组装的输入：消息与工具清单都要在场。
    // payload 携带模型适配器格式，无法与快照的 Debug 投影直接比较，按条数与内容核对。
    assert_eq!(payload.messages.len(), 2);
    assert_eq!(payload.tools.len(), 1);
    assert_eq!(payload.tools[0].name, tool().name);
}

#[tokio::test]
async fn pre_context_pass_through_around_subscriber_keeps_the_default_request() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", MessageRole::User)]);
    let (_runtime, root, context) = mounted(fake.clone()).await;
    let s = SessionId::from("s");
    // 只放行、不决策的 around 订阅方：决策来自链尾，请求保持默认组装。
    let _hook = subscribe(
        &root,
        Listener::<ContextPreContextEvent>::around(|_, payload, next| {
            Box::pin(async move { next.run(payload).await })
        }),
    )
    .await;
    let handle = context.api.create_session_context(&s).await.unwrap();

    let request = handle
        .get_request_context(&s, None, model(), query_source())
        .await
        .unwrap();

    assert_default_assembly(&request, &fake, &s);
}

#[tokio::test]
async fn pre_context_subscriber_returning_no_decision_fails_open() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", MessageRole::User)]);
    let (_runtime, root, context) = mounted(fake.clone()).await;
    let s = SessionId::from("s");
    // responder 订阅方返回 `None` 在 waterfall 里不表示弃权，而是分发错误：按 fail-open 走默认请求。
    let _hook = subscribe(
        &root,
        Listener::<ContextPreContextEvent>::responder_sync(|_, _| Ok(None)),
    )
    .await;
    let handle = context.api.create_session_context(&s).await.unwrap();

    let request = handle
        .get_request_context(&s, None, model(), query_source())
        .await
        .unwrap();

    assert_default_assembly(&request, &fake, &s);
}

#[tokio::test]
async fn pre_context_around_subscriber_aborts_without_consulting_downstream() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", MessageRole::User)]);
    // 挂载工具目录：Abort 后工具清单必须真的是被清空的。
    let (_runtime, root, context) =
        mounted_with_setup(fake, FakePrompt::new("SYS"), |root| async move {
            root.plugin(
                FakeCatalogPlugin,
                FakeCatalogConfig::new(
                    ToolsContext {
                        definitions: vec![tool()],
                    },
                    Arc::new(Mutex::new(Vec::new())),
                ),
            )
            .await
            .unwrap();
        })
        .await;
    let s = SessionId::from("s");
    // around 订阅方不调用 `next` 即短路：后面的订阅方与链尾都不再执行。
    let _aborting = subscribe(
        &root,
        Listener::<ContextPreContextEvent>::around(|_, _, _| {
            Box::pin(async move {
                Ok(PreContextDecision {
                    action: DecisionAction::Abort,
                    system_message_edits: vec![],
                    additional_attachments: vec![],
                    tools_override: None,
                })
            })
        }),
    )
    .await;
    let polls = Arc::new(Mutex::new(0_usize));
    let counted = Arc::clone(&polls);
    let _downstream = subscribe(
        &root,
        Listener::<ContextPreContextEvent>::sync(move |_, _| {
            *counted.lock().unwrap() += 1;
            Ok(PreContextDecision {
                action: DecisionAction::Final,
                system_message_edits: vec![],
                additional_attachments: vec![],
                tools_override: None,
            })
        }),
    )
    .await;
    let handle = context.api.create_session_context(&s).await.unwrap();

    let request = handle
        .get_request_context(&s, None, model(), query_source())
        .await
        .unwrap();

    assert_eq!(*polls.lock().unwrap(), 0);
    assert!(request.system.is_empty());
    assert!(request.messages.is_empty());
    assert!(request.tools.is_empty());
}

#[tokio::test]
async fn pre_context_around_subscriber_wraps_a_downstream_decision() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", MessageRole::User)]);
    let (_runtime, root, context) = mounted(fake.clone()).await;
    let s = SessionId::from("s");
    // 外层订阅方先放行，再在下游决策之上追加自己的修改。
    let _wrapper = subscribe(
        &root,
        Listener::<ContextPreContextEvent>::around(|_, payload, next| {
            Box::pin(async move {
                let mut decision = next.run(payload).await?;
                decision
                    .system_message_edits
                    .push(SystemMessageEdit::Append(vec![system_block("wrapped")]));
                Ok(decision)
            })
        }),
    )
    .await;
    let _inner = subscribe(
        &root,
        Listener::<ContextPreContextEvent>::sync(|_, _| {
            Ok(PreContextDecision {
                action: DecisionAction::Final,
                system_message_edits: vec![SystemMessageEdit::Override(vec![system_block("X")])],
                additional_attachments: vec![],
                tools_override: None,
            })
        }),
    )
    .await;
    let handle = context.api.create_session_context(&s).await.unwrap();

    let request = handle
        .get_request_context(&s, None, model(), query_source())
        .await
        .unwrap();

    assert_eq!(system_texts(&request), ["X", "wrapped"]);
    // 外层只改了系统提示词：会话消息仍是默认组装。
    assert_eq!(request.messages.len(), fake.messages_snapshot().len());
}

#[tokio::test]
async fn pre_context_mapper_rewrite_reaches_downstream_subscribers_only() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", MessageRole::User)]);
    let (_runtime, root, context) = mounted(fake.clone()).await;
    let s = SessionId::from("s");
    let seen: Arc<Mutex<Option<usize>>> = Arc::new(Mutex::new(None));
    let capture = Arc::clone(&seen);
    // mapper 对载荷的改写只传给下游订阅方，不改变请求：要改变请求必须通过决策的覆盖项。
    let _mapper = subscribe(
        &root,
        Listener::<ContextPreContextEvent>::mapper(|_, mut payload| async move {
            payload.messages.clear();
            Ok(payload)
        }),
    )
    .await;
    let _downstream = subscribe(
        &root,
        Listener::<ContextPreContextEvent>::around(move |_, payload, next| {
            let capture = Arc::clone(&capture);
            Box::pin(async move {
                *capture.lock().unwrap() = Some(payload.messages.len());
                next.run(payload).await
            })
        }),
    )
    .await;
    let handle = context.api.create_session_context(&s).await.unwrap();

    let request = handle
        .get_request_context(&s, None, model(), query_source())
        .await
        .unwrap();

    assert_eq!(*seen.lock().unwrap(), Some(0));
    assert_default_assembly(&request, &fake, &s);
}

#[tokio::test]
async fn post_context_around_subscriber_finalizes_the_request() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", MessageRole::User)]);
    let (_runtime, root, context) = mounted(fake.clone()).await;
    let s = SessionId::from("s");
    // around 订阅方不调用 `next`：直接给出 Final 决策。
    let _hook = subscribe(
        &root,
        Listener::<ContextPostContextEvent>::around(|_, _, _| {
            Box::pin(async move {
                Ok(PostContextDecision {
                    action: DecisionAction::Final,
                    system_message_edits: vec![SystemMessageEdit::Append(vec![system_block("P")])],
                    additional_attachments: vec![],
                    tools_override: None,
                })
            })
        }),
    )
    .await;
    let handle = context.api.create_session_context(&s).await.unwrap();

    let request = handle
        .get_request_context(&s, None, model(), query_source())
        .await
        .unwrap();

    assert_eq!(system_texts(&request), ["SYS", "P"]);
}

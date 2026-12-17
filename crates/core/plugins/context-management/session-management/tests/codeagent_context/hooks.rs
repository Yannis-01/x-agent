use super::*;

#[tokio::test]
async fn pre_context_payload_carries_messages_tools_model_and_query_source() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![
        msg("m1", Message::User),
        msg("m2", Message::Assistant),
    ]);
    let (_runtime, root, context) =
        mounted_with_setup(fake, FakePrompt::new("SYS"), |root| async move {
            root.plugin(
                FakeCatalogPlugin,
                FakeCatalogConfig::new(vec![tool()], Arc::new(Mutex::new(Vec::new()))),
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
            None,
        )
        .await
        .unwrap();

    let payload = seen
        .lock()
        .unwrap()
        .take()
        .expect("pre_context subscriber was not invoked");
    assert_eq!(payload.session_id, s);
    assert_eq!(payload.revision, None);
    assert_eq!(payload.model, crate::support::model_ref("model-x"));
    assert_eq!(payload.query_source, source);
    // 订阅方看到的是即将装配的输入：原始会话消息与工具清单都要在场。
    assert_eq!(payload.messages.len(), 2);
    assert_eq!(payload.tools.len(), 1);
    assert_eq!(payload.tools[0].name, tool().name);
}

#[tokio::test]
async fn pre_context_mapper_rewrites_tools_and_messages_that_reach_assembly() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", Message::User)]);
    let prompt = FakePrompt::new("SYS");
    let (_runtime, root, context) = mounted_with_setup(fake, prompt.clone(), |root| async move {
        root.plugin(
            FakeCatalogPlugin,
            FakeCatalogConfig::new(vec![tool()], Arc::new(Mutex::new(Vec::new()))),
        )
        .await
        .unwrap();
    })
    .await;
    let s = SessionId::from("s");
    // mapper 改的是装配输入：删掉工具、追加一条用户消息。
    let _mapper = subscribe(
        &root,
        Listener::<ContextPreContextEvent>::mapper(|_, mut payload| async move {
            payload.tools.clear();
            payload.messages.push(msg("extra", Message::User));
            Ok(payload)
        }),
    )
    .await;
    let handle = context.api.create_session_context(&s).await.unwrap();

    let request = handle
        .get_request_context(&s, None, model(), query_source(), None)
        .await
        .unwrap();

    // 请求与系统提示生成都用 mapper 改写后的工具清单。
    assert!(request.tools.is_empty());
    // 提示词组装只接收会话与模型：工具清单不再经组装入参传递，段落自己取数。
    assert_eq!(
        prompt.seen().expect("prompt was assembled").session_id,
        SessionId::from("s")
    );
    // 消息在原始会话消息之后追加上去。
    assert_eq!(request.messages.len(), 2);
}

#[tokio::test]
async fn pre_context_mapper_added_tool_use_is_backfilled() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", Message::User)]);
    let (_runtime, root, context) = mounted(fake.clone()).await;
    let s = SessionId::from("s");
    // pre 改写后的消息是本次装配的权威输入：mapper 追加的未配对调用同样要补结果。
    let _mapper = subscribe(
        &root,
        Listener::<ContextPreContextEvent>::mapper(|_, mut payload| async move {
            payload.messages.push(block_message(
                "pre-tool",
                Message::Assistant,
                MessageBlock::ToolUse {
                    id: ToolCallId::new("call-pre"),
                    name: "echo".into(),
                    input: serde_json::json!({}),
                },
            ));
            Ok(payload)
        }),
    )
    .await;
    let handle = context.api.create_session_context(&s).await.unwrap();

    let request = handle
        .get_request_context(&s, None, model(), query_source(), None)
        .await
        .unwrap();

    assert_eq!(request.messages.len(), 3);
    assert!(matches!(
        &request.messages[2].content,
        MessageContent::Blocks(blocks) if matches!(
            blocks.as_slice(),
            [ContentBlock::ToolResult {
                tool_use_id,
                content: Some(MessageContent::Text(text)),
                is_error: Some(true),
                ..
            }] if tool_use_id == "call-pre" && text == "tool result lost"
        )
    ));
    // 回填只在本次请求里，不写会话。
    assert_eq!(fake.messages_snapshot().len(), 1);
}

#[tokio::test]
async fn pre_context_return_short_circuits_assembly_and_post() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", Message::User)]);
    let (_runtime, root, context) = mounted(fake.clone()).await;
    let s = SessionId::from("s");
    let fixed = RequestContext {
        session_id: s.clone(),
        revision: MessageRevision {
            revision_id: fake.revision().to_string(),
        },
        model: model(),
        query_source: query_source(),
        system: vec![system_block("RET")],
        messages: Vec::new(),
        tools: vec![tool_schema()],
    };
    let returned = fixed.clone();
    let _hook = subscribe(
        &root,
        Listener::<ContextPreContextEvent>::around(move |_, _, _| {
            let returned = returned.clone();
            Box::pin(async move { Ok(PreContextDecision::Return(returned)) })
        }),
    )
    .await;
    let post_polls = Arc::new(Mutex::new(0_usize));
    let counted = Arc::clone(&post_polls);
    let _post = subscribe(
        &root,
        Listener::<ContextPostContextEvent>::sync(move |_, _| {
            *counted.lock().unwrap() += 1;
            Ok(PostContextDecision {
                action: DecisionAction::Final,
                system_message_edits: Vec::new(),
                additional_attachments: Vec::new(),
                tools_override: None,
            })
        }),
    )
    .await;
    let handle = context.api.create_session_context(&s).await.unwrap();

    let request = handle
        .get_request_context(&s, None, model(), query_source(), None)
        .await
        .unwrap();

    assert_eq!(system_texts(&request), ["RET"]);
    assert!(request.messages.is_empty());
    assert_eq!(request.tools.len(), 1);
    // 短路后 post/context 不再发布。
    assert_eq!(*post_polls.lock().unwrap(), 0);
}

#[tokio::test]
async fn pre_context_error_fails_open() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![
        msg("m1", Message::User),
        msg("m2", Message::Assistant),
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
        .get_request_context(&s, None, model(), query_source(), None)
        .await
        .unwrap();

    assert_eq!(*polls.lock().unwrap(), 1);
    assert_default_assembly(&request, &fake, &s);
}

#[tokio::test]
async fn pre_context_pass_through_around_subscriber_keeps_the_default_request() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", Message::User)]);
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
        .get_request_context(&s, None, model(), query_source(), None)
        .await
        .unwrap();

    assert_default_assembly(&request, &fake, &s);
}

#[tokio::test]
async fn pre_context_subscriber_returning_no_decision_fails_open() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", Message::User)]);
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
        .get_request_context(&s, None, model(), query_source(), None)
        .await
        .unwrap();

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
        .get_request_context(&s, None, model(), query_source(), None)
        .await
        .unwrap();

    assert_eq!(system_texts(&request), ["X", "Y"]);
    assert_eq!(request.tools.len(), 1);
}

#[tokio::test]
async fn post_context_abort_is_ignored() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![
        msg("m1", Message::User),
        msg("m2", Message::Assistant),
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
        .get_request_context(&s, None, model(), query_source(), None)
        .await
        .unwrap();

    assert_default_assembly(&request, &fake, &s);
}

#[tokio::test]
async fn post_context_error_fails_open() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![
        msg("m1", Message::User),
        msg("m2", Message::Assistant),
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
        .get_request_context(&s, None, model(), query_source(), None)
        .await
        .unwrap();

    assert_eq!(*polls.lock().unwrap(), 1);
    assert_default_assembly(&request, &fake, &s);
}

#[tokio::test]
async fn post_context_around_subscriber_finalizes_the_request() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", Message::User)]);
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
        .get_request_context(&s, None, model(), query_source(), None)
        .await
        .unwrap();

    assert_eq!(system_texts(&request), ["SYS", "P"]);
}

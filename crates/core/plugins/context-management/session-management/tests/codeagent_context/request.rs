use super::*;

#[tokio::test]
async fn request_context_collects_the_assembly_phase_before_static_sections() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", MessageRole::User)]);
    let seen = Arc::new(Mutex::new(None));
    let setup_seen = Arc::clone(&seen);
    let (_runtime, _root, context) = mounted_with_setup(
        fake.clone(),
        FakePrompt::new("SYS"),
        move |root| async move {
            let _meter = root
                .plugin(
                    FakeMeterPlugin,
                    Arc::new(FakeMeter::working(1, 1, 1, 200_000)),
                )
                .await
                .unwrap();
            root.plugin(StaticAndAssembledPlugin, setup_seen)
                .await
                .unwrap();
        },
    )
    .await;
    let s = SessionId::from("s");
    let handle = context.api.create_session_context(&s).await.unwrap();

    let request = handle
        .get_request_context(&s, None, model(), query_source())
        .await
        .unwrap();

    // 顺序：组装期收集 → 静态段 → 会话消息；组装期收集同样不写会话。
    assert_eq!(request.messages.len(), 3);
    assert_adapter_attachment_message(&request.messages[0], "assembled");
    assert_adapter_attachment_message(&request.messages[1], "static");
    assert_adapter_text_message(&request.messages[2], MessageRole::User, "t");
    assert_eq!(fake.messages_snapshot().len(), 1);
    // 组装期载荷带上窗口、输入与输出上限。
    assert_eq!(*seen.lock().unwrap(), Some((200_000, 200_000, 0)));
}

#[tokio::test]
async fn assembly_phase_limits_come_from_the_model_service_not_the_meter() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", MessageRole::User)]);
    let seen = Arc::new(Mutex::new(None));
    let setup_seen = Arc::clone(&seen);
    let (_runtime, _root, context) = mounted_with_setup(
        fake.clone(),
        FakePrompt::new("SYS"),
        move |root| async move {
            // 计量服务给的窗口是兜底值，模型服务声明的窗口必须优先。
            let _meter = root
                .plugin(
                    FakeMeterPlugin,
                    Arc::new(FakeMeter::working(1, 1, 1, 200_000)),
                )
                .await
                .unwrap();
            support::window_model::mount_window_model_with_output(&root, 123_456, 4_096).await;
            root.plugin(StaticAndAssembledPlugin, setup_seen)
                .await
                .unwrap();
        },
    )
    .await;
    let s = SessionId::from("s");
    let handle = context.api.create_session_context(&s).await.unwrap();

    handle
        .get_request_context(&s, None, model(), query_source())
        .await
        .unwrap();

    // 窗口与输出上限取自模型服务的 `model_context_window`，输入上限未声明时跟随窗口。
    assert_eq!(*seen.lock().unwrap(), Some((123_456, 123_456, 4_096)));
}

#[tokio::test]
async fn get_request_context_on_unknown_session_returns_session_not_found() {
    let (_runtime, _root, context) = mounted(Arc::new(support::FakeSession::new())).await;
    let ghost = SessionId::from("ghost");

    assert!(matches!(
        context
            .api
            .get_request_context(&ghost, None, model(), query_source())
            .await,
        Err(ViewError::SessionNotFound)
    ));
    assert!(matches!(
        context.api.get_session_context(&ghost).await,
        Ok(None)
    ));
}

#[tokio::test]
async fn assembly_phase_limits_follow_the_session_model_when_the_caller_has_none() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", MessageRole::User)]);
    let seen = Arc::new(Mutex::new(None));
    let setup_seen = Arc::clone(&seen);
    let (_runtime, _root, context) = mounted_with_setup(
        fake.clone(),
        FakePrompt::new("SYS"),
        move |root| async move {
            let _meter = root
                .plugin(
                    FakeMeterPlugin,
                    Arc::new(FakeMeter::working(1, 1, 1, 200_000)),
                )
                .await
                .unwrap();
            support::window_model::mount_transcript_model(&root, support::window_model::model_a())
                .await;
            support::window_model::mount_window_model_by_target(&root, 123_456, 4_096).await;
            root.plugin(StaticAndAssembledPlugin, setup_seen)
                .await
                .unwrap();
        },
    )
    .await;
    let s = SessionId::from("s");
    let handle = context.api.create_session_context(&s).await.unwrap();

    // 调用方还没有解析出模型（省略接入与模型）：窗口按会话转录里的模型向模型服务查询。
    let unnamed = ModelRef {
        provider_id: None,
        model_id: String::new(),
    };
    handle
        .get_request_context(&s, None, unnamed, query_source())
        .await
        .unwrap();

    assert_eq!(*seen.lock().unwrap(), Some((123_456, 123_456, 4_096)));
}

#[tokio::test]
async fn get_request_context_assembles_prompt_messages_and_tools() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![
        msg("m1", MessageRole::User),
        msg("m2", MessageRole::Assistant),
    ]);
    let (_runtime, _root, context) = mounted(fake.clone()).await;
    let s = SessionId::from("s");
    let handle = context.api.create_session_context(&s).await.unwrap();

    let request = handle
        .get_request_context(&s, None, model(), query_source())
        .await
        .unwrap();

    assert_default_assembly(&request, &fake, &s);
}

#[tokio::test]
async fn request_context_prepends_static_attachments_without_persisting_them() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", MessageRole::User)]);
    let (_runtime, _root, context) =
        mounted_with_setup(fake.clone(), FakePrompt::new("SYS"), |root| async move {
            root.plugin(StaticAttachmentsPlugin, ()).await.unwrap();
        })
        .await;
    let s = SessionId::from("s");
    let handle = context.api.create_session_context(&s).await.unwrap();

    let first = handle
        .get_request_context(&s, None, model(), query_source())
        .await
        .unwrap();
    let second = handle
        .get_request_context(&s, None, model(), query_source())
        .await
        .unwrap();

    // 静态段只出现在请求消息头部，且每次请求重新前置，不随请求次数累积。
    assert_eq!(first.messages.len(), 2);
    assert_eq!(second.messages.len(), 2);
    assert!(format!("{:?}", first.messages[0].content).contains("static"));
    assert_adapter_text_message(&first.messages[1], MessageRole::User, "t");
    // 静态段没有写入会话历史。
    assert_eq!(fake.messages_snapshot().len(), 1);
}

#[tokio::test]
async fn get_request_context_with_stale_revision_returns_invalid_revision() {
    let (_runtime, _root, context) = mounted(Arc::new(support::FakeSession::new())).await;
    let s = SessionId::from("s");
    let handle = context.api.create_session_context(&s).await.unwrap();
    let stale = Some(MessageRevision {
        revision_id: "999999".into(),
    });

    assert!(matches!(
        handle
            .get_request_context(&s, stale, model(), query_source())
            .await,
        Err(ViewError::InvalidRevision)
    ));
}

#[tokio::test]
async fn pre_context_final_appends_additional_attachments() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", MessageRole::User)]);
    let session_messages = fake.messages_snapshot();
    // 请求级附件由附件服务序列化：挂一个只提供静态段的附件服务。
    let (_runtime, root, context) =
        mounted_with_setup(fake.clone(), FakePrompt::new("SYS"), |root| async move {
            root.plugin(StaticAttachmentsPlugin, ()).await.unwrap();
        })
        .await;
    let s = SessionId::from("s");
    let _hook = subscribe(
        &root,
        Listener::<ContextPreContextEvent>::sync(|_, _| {
            Ok(PreContextDecision {
                action: DecisionAction::Final,
                system_message_edits: vec![],
                additional_attachments: vec![attachment("pre.txt")],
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

    // 静态段排在最前，会话消息保持原样，hook 追加的附件以用户侧文本消息排在最后。
    let session_len = session_messages.len();
    assert_eq!(request.messages.len(), session_len + 2);
    assert_adapter_attachment_message(&request.messages[0], "static");
    for (message, original) in request.messages[1..=session_len]
        .iter()
        .zip(&session_messages)
    {
        assert_adapter_text_message(message, original.role, "t");
    }
    assert_adapter_attachment_message(&request.messages[session_len + 1], "pre.txt");
}

#[tokio::test]
async fn pre_context_attachments_are_dropped_without_an_attachments_service() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", MessageRole::User)]);
    let original_len = fake.messages_snapshot().len();
    let (_runtime, root, context) = mounted(fake.clone()).await;
    let s = SessionId::from("s");
    let _hook = subscribe(
        &root,
        Listener::<ContextPreContextEvent>::sync(|_, _| {
            Ok(PreContextDecision {
                action: DecisionAction::Final,
                system_message_edits: vec![],
                additional_attachments: vec![attachment("pre.txt")],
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

    // 没有附件服务就没有序列化方：hook 追加的附件直接丢弃，会话消息不受影响。
    assert_eq!(request.messages.len(), original_len);
    assert_adapter_text_message(&request.messages[0], MessageRole::User, "t");
}

#[tokio::test]
async fn pre_context_dispatch_error_falls_back_to_the_default_request() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", MessageRole::User)]);
    let (_runtime, root, context) = mounted(fake.clone()).await;
    let s = SessionId::from("s");
    // waterfall 分发：某个订阅方报错即终止链条，分发失败按 fail-open 走默认请求。
    let polls = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let failing_polls = Arc::clone(&polls);
    let _failing = subscribe(
        &root,
        Listener::<ContextPreContextEvent>::sync(move |_, _| {
            failing_polls.lock().unwrap().push("failing");
            Err(CallbackError::new("boom"))
        }),
    )
    .await;
    let later_polls = Arc::clone(&polls);
    let _final = subscribe(
        &root,
        Listener::<ContextPreContextEvent>::sync(move |_, _| {
            later_polls.lock().unwrap().push("final");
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

    assert_eq!(*polls.lock().unwrap(), ["failing"]);
    // 分发失败按 fail-open 保留默认系统提示词。
    assert_eq!(system_texts(&request), ["SYS"]);
}

#[tokio::test]
async fn post_context_subscriber_sees_assembled_request() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![
        msg("m1", MessageRole::User),
        msg("m2", MessageRole::Assistant),
    ]);
    let (_runtime, root, context) = mounted(fake.clone()).await;
    let s = SessionId::from("s");
    // 断言放在回调之外：回调内的失败会被 fail-open 吞掉。
    let seen: Arc<Mutex<Option<PostContextPayload>>> = Arc::new(Mutex::new(None));
    let capture = Arc::clone(&seen);
    let _hook = subscribe(
        &root,
        Listener::<ContextPostContextEvent>::around(move |_, payload, next| {
            let capture = Arc::clone(&capture);
            Box::pin(async move {
                *capture.lock().unwrap() = Some(payload.clone());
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

    let payload = seen
        .lock()
        .unwrap()
        .take()
        .expect("post_context subscriber was not invoked");
    assert_eq!(payload.session_id, s);
    assert_eq!(system_texts(&payload.context), ["SYS"]);
    assert_eq!(payload.messages.len(), fake.messages_snapshot().len());
    // 订阅方放行（把载荷交给 `next`）后保持默认流程。
    assert_default_assembly(&request, &fake, &s);
}

#[tokio::test]
async fn post_context_final_appends_attachment_message() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", MessageRole::User)]);
    let original_len = fake.messages_snapshot().len();
    // 请求级附件由附件服务序列化：挂一个只提供静态段的附件服务。
    let (_runtime, root, context) =
        mounted_with_setup(fake.clone(), FakePrompt::new("SYS"), |root| async move {
            root.plugin(StaticAttachmentsPlugin, ()).await.unwrap();
        })
        .await;
    let s = SessionId::from("s");
    let _hook = subscribe(
        &root,
        Listener::<ContextPostContextEvent>::sync(|_, _| {
            Ok(PostContextDecision {
                action: DecisionAction::Final,
                system_message_edits: vec![],
                additional_attachments: vec![attachment("a.txt")],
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

    // 静态段排在最前，会话消息保持原样，hook 追加的附件以用户侧文本消息排在最后。
    assert_eq!(request.messages.len(), original_len + 2);
    assert_adapter_attachment_message(&request.messages[0], "static");
    assert_adapter_text_message(&request.messages[1], MessageRole::User, "t");
    assert_adapter_attachment_message(&request.messages[original_len + 1], "a.txt");
}

#[tokio::test]
async fn attachment_with_non_string_content_is_skipped() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", MessageRole::User)]);
    let original_len = fake.messages_snapshot().len();
    let (_runtime, root, context) = mounted(fake.clone()).await;
    let s = SessionId::from("s");
    let _hook = subscribe(
        &root,
        Listener::<ContextPostContextEvent>::sync(|_, _| {
            Ok(PostContextDecision {
                action: DecisionAction::Final,
                system_message_edits: vec![],
                additional_attachments: vec![Attachment {
                    r#type: AttachmentType::ChangedFiles,
                    content: Arc::new(42_u32),
                }],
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

    // 没有附件服务就没有序列化方：非字符串附件直接丢弃。
    assert_eq!(request.messages.len(), original_len);
}

#[tokio::test]
async fn get_request_context_passes_session_cwd_and_options_to_prompt() {
    let fake = Arc::new(support::FakeSession::new());
    let prompt = FakePrompt::with_cwd("SYS");
    let (_runtime, _root, context) =
        mounted_with_setup(fake.clone(), prompt.clone(), |root| async move {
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
        })
        .await;
    let s = SessionId::from("s");
    let handle = context.api.create_session_context(&s).await.unwrap();

    let request = handle
        .get_request_context(&s, None, model(), query_source())
        .await
        .unwrap();

    let cwd = fake.cwd().to_string_lossy().into_owned();
    // cwd 由 session 提供并进入组装选项，提示词段落因此带上会话目录。
    assert_eq!(system_texts(&request), vec!["SYS", &format!("CWD:{cwd}")]);
    let opts = prompt.seen().expect("prompt opts were not captured");
    assert_eq!(opts.cwd, Some(cwd));
    assert_eq!(opts.model, model());
    assert_eq!(opts.tools.definitions, vec![tool()]);
}

#[tokio::test]
async fn get_request_context_without_tool_catalog_yields_empty_tools() {
    let (_runtime, _root, context) = mounted(Arc::new(support::FakeSession::new())).await;
    let s = SessionId::from("s");
    let handle = context.api.create_session_context(&s).await.unwrap();

    // 未挂载工具目录：请求照常组装，工具清单为空并记录一次 debug（TODO 标注见实现）。
    let request = handle
        .get_request_context(&s, None, model(), query_source())
        .await
        .unwrap();

    assert!(request.tools.is_empty());
}

#[tokio::test]
async fn get_request_context_uses_tool_catalog() {
    let (_runtime, _root, context) = mounted_with_setup(
        Arc::new(support::FakeSession::new()),
        FakePrompt::new("SYS"),
        |root| async move {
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
        },
    )
    .await;
    let s = SessionId::from("s");
    let handle = context.api.create_session_context(&s).await.unwrap();

    let request = handle
        .get_request_context(&s, None, model(), query_source())
        .await
        .unwrap();

    // 工具清单来自 tools 域的目录服务，而不是写死的空清单。
    assert_eq!(request.tools.len(), 1);
    assert_eq!(request.tools[0].name, tool().name);
}

#[tokio::test]
async fn sdv_catalog_receives_request_model() {
    let received = Arc::new(Mutex::new(Vec::new()));
    let setup_received = Arc::clone(&received);
    let another = support::model_ref("another-model");
    let (_runtime, _root, context) = mounted_with_setup(
        Arc::new(support::FakeSession::new()),
        FakePrompt::new("SYS"),
        move |root| async move {
            root.plugin(
                FakeCatalogPlugin,
                FakeCatalogConfig::new(ToolsContext::default(), setup_received),
            )
            .await
            .unwrap();
        },
    )
    .await;
    let s = SessionId::from("s");
    let handle = context.api.create_session_context(&s).await.unwrap();

    handle
        .get_request_context(&s, None, model(), query_source())
        .await
        .unwrap();
    handle
        .get_request_context(&s, None, another.clone(), query_source())
        .await
        .unwrap();

    let seen = received.lock().unwrap();
    assert_eq!(
        seen.len(),
        2,
        "the catalog must be queried once per request"
    );
    assert_eq!(seen[0].0, s);
    assert_eq!(seen[0].1, model());
    assert_eq!(seen[1].0, s);
    assert_eq!(seen[1].1, another);
}

#[tokio::test]
async fn attachment_serialized_without_text_is_dropped() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", MessageRole::User)]);
    let original_len = fake.messages_snapshot().len();
    let (_runtime, root, context) =
        mounted_with_setup(fake.clone(), FakePrompt::new("SYS"), |root| async move {
            let _attachments = root.plugin(FakeAttachmentsPlugin, ()).await.unwrap();
        })
        .await;
    let s = SessionId::from("s");
    let _hook = subscribe(
        &root,
        Listener::<ContextPostContextEvent>::sync(|_, _| {
            Ok(PostContextDecision {
                action: DecisionAction::Final,
                system_message_edits: vec![],
                additional_attachments: vec![Attachment {
                    r#type: AttachmentType::ChangedFiles,
                    content: Arc::new(42_u32),
                }],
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

    // 注册表把非字符串负载序列化成没有正文的附件块：没有可以发给模型的文本，不进入请求。
    assert_eq!(request.messages.len(), original_len);
}

#[tokio::test]
async fn string_attachment_is_dropped_when_the_registry_declines() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", MessageRole::User)]);
    let original_len = fake.messages_snapshot().len();
    let (_runtime, root, context) = mounted(fake.clone()).await;
    let _attachments = root.plugin(FakeAttachmentsPlugin, ()).await.unwrap();
    let s = SessionId::from("s");
    let _hook = subscribe(
        &root,
        Listener::<ContextPostContextEvent>::sync(|_, _| {
            Ok(PostContextDecision {
                action: DecisionAction::Final,
                system_message_edits: vec![],
                additional_attachments: vec![attachment("fallback.txt")],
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

    // 注册表回报无法序列化：直接丢弃该附件，本地不再退回字符串兜底。
    assert_eq!(request.messages.len(), original_len);
}

#[tokio::test]
async fn request_context_reassembles_blocks_of_one_model_reply() {
    let fake = Arc::new(support::FakeSession::new());
    let reply_block = |line, block| {
        let mut message = msg(line, MessageRole::Assistant);
        message.id = MessageId("model-reply".into());
        message.content = vec![block];
        message
    };
    let tool_call = |line, id: &str| {
        reply_block(
            line,
            MessageBlock::ToolUse {
                id: ToolUseId(id.into()),
                name: "echo".into(),
                input: serde_json::json!({}),
            },
        )
    };
    let tool_result = |line, id: &str| {
        let mut message = msg(line, MessageRole::Tool);
        message.content = vec![MessageBlock::ToolResult {
            tool_use_id: ToolUseId(id.into()),
            content: serde_json::json!("ok"),
            is_error: false,
        }];
        message
    };
    fake.set_messages(vec![
        msg("user", MessageRole::User),
        reply_block("thinking-line", MessageBlock::Thinking("check".into())),
        reply_block("text-line", MessageBlock::Text("checking".into())),
        tool_call("tool-line-0", "call-0"),
        tool_call("tool-line-1", "call-1"),
        tool_result("result-line-0", "call-0"),
        tool_result("result-line-1", "call-1"),
        msg("later-assistant", MessageRole::Assistant),
    ]);
    let (_runtime, _root, context) = mounted(fake.clone()).await;
    let session = SessionId::from("s");
    let handle = context.api.create_session_context(&session).await.unwrap();
    let request = handle
        .get_request_context(&session, None, model(), query_source())
        .await
        .unwrap();

    let [user, reply, result_zero, result_one, later] = request.messages.as_slice() else {
        panic!("expected one assembled reply and two tool results");
    };
    assert!(matches!(user.role, Role::User));
    assert!(matches!(reply.role, Role::Assistant));
    assert!(matches!(
        &reply.content,
        MessageContent::Blocks(blocks) if matches!(
            blocks.as_slice(),
            [
                ContentBlock::Thinking { .. },
                ContentBlock::Text { .. },
                ContentBlock::ToolUse { id: first, .. },
                ContentBlock::ToolUse { id: second, .. },
            ] if first == "call-0" && second == "call-1"
        )
    ));
    for (result, expected) in [(result_zero, "call-0"), (result_one, "call-1")] {
        assert!(matches!(result.role, Role::User));
        assert!(matches!(
            &result.content,
            MessageContent::Blocks(blocks) if matches!(
                blocks.as_slice(), [ContentBlock::ToolResult { tool_use_id, .. }]
                    if tool_use_id == expected
            )
        ));
    }
    assert!(matches!(later.role, Role::Assistant));
    assert_eq!(fake.messages_snapshot().len(), 8);
}

#[tokio::test]
async fn session_attachment_blocks_reach_the_request_as_user_text() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![
        attachment_block_message(
            "date",
            serde_json::json!({
                "type": "date_change",
                "content": "Today's date is now 2026-12-08.",
            }),
        ),
        msg_with_text("m1", MessageRole::User, "hello"),
    ]);
    let (_runtime, _root, context) = mounted(fake.clone()).await;
    let s = SessionId::from("s");
    let handle = context.api.create_session_context(&s).await.unwrap();

    let request = handle
        .get_request_context(&s, None, model(), query_source())
        .await
        .unwrap();

    // 附件正文作为用户侧文本进入请求；请求里没有模型接入层不接受的扩展块。
    assert_eq!(request.messages.len(), 2);
    assert_adapter_attachment_message(&request.messages[0], "Today's date is now 2026-12-08.");
    assert_adapter_text_message(&request.messages[1], MessageRole::User, "hello");
    assert!(request.messages.iter().all(|message| {
        !matches!(
            &message.content,
            MessageContent::Blocks(blocks) if blocks
                .iter()
                .any(|block| matches!(block, ContentBlock::Extension { .. }))
        )
    }));
}

#[tokio::test]
async fn session_attachment_block_without_text_is_dropped() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![
        attachment_block_message("file", serde_json::json!({"name": "a.bin"})),
        msg_with_text("m1", MessageRole::User, "hello"),
    ]);
    let (_runtime, _root, context) = mounted(fake.clone()).await;
    let s = SessionId::from("s");
    let handle = context.api.create_session_context(&s).await.unwrap();

    let request = handle
        .get_request_context(&s, None, model(), query_source())
        .await
        .unwrap();

    // 附件块没有正文：该块丢弃，只剩这条附件块的消息随之整条丢弃。
    assert_eq!(request.messages.len(), 1);
    assert_adapter_text_message(&request.messages[0], MessageRole::User, "hello");
}

#[tokio::test]
async fn session_attachment_block_with_empty_text_is_dropped() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![
        attachment_block_message("empty", serde_json::json!({"content": ""})),
        msg_with_text("m1", MessageRole::User, "hello"),
    ]);
    let (_runtime, _root, context) = mounted(fake.clone()).await;
    let s = SessionId::from("s");
    let handle = context.api.create_session_context(&s).await.unwrap();

    let request = handle
        .get_request_context(&s, None, model(), query_source())
        .await
        .unwrap();

    // 正文为空的附件对模型不可见，不生成空的文本消息。
    assert_eq!(request.messages.len(), 1);
    assert_adapter_text_message(&request.messages[0], MessageRole::User, "hello");
}

#[tokio::test]
async fn image_document_and_extension_blocks_are_dropped() {
    let fake = Arc::new(support::FakeSession::new());
    let mut mixed = msg_with_text("m1", MessageRole::User, "hello");
    mixed
        .content
        .push(MessageBlock::Image(serde_json::json!({"source": "a"})));
    fake.set_messages(vec![
        mixed,
        block_message(
            "doc",
            MessageRole::User,
            MessageBlock::Document(serde_json::json!({"title": "d"})),
        ),
        block_message(
            "ext",
            MessageRole::User,
            MessageBlock::Extension(serde_json::json!({"x": 1})),
        ),
    ]);
    let (_runtime, _root, context) = mounted(fake.clone()).await;
    let s = SessionId::from("s");
    let handle = context.api.create_session_context(&s).await.unwrap();

    let request = handle
        .get_request_context(&s, None, model(), query_source())
        .await
        .unwrap();

    // 图片、文档与扩展块没有可以发给模型的文本：只保留文本块，只含这些块的消息整条丢弃。
    assert_eq!(request.messages.len(), 1);
    assert_adapter_text_message(&request.messages[0], MessageRole::User, "hello");
}

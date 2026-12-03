use super::*;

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
    let (_runtime, root, context) =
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
    assert_eq!(first.messages[0].kind, MessageKind::Attachment);
    assert_eq!(first.messages[1].id, MessageId("m1".to_string()));
    assert!(format!("{:?}", first.messages[0].content).contains("static"));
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

    // 会话消息保持原样并排在前面，附件消息追加在其后。
    assert_eq!(request.messages.len(), session_messages.len() + 1);
    assert_eq!(
        format!("{:?}", &request.messages[..session_messages.len()]),
        format!("{session_messages:?}")
    );
    assert_attachment_message(&request.messages[session_messages.len()], "pre.txt");
}

#[tokio::test]
async fn pre_context_dispatch_error_falls_back_to_the_default_request() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", MessageRole::User)]);
    let (_runtime, root, context) = mounted(fake.clone()).await;
    let s = SessionId::from("s");
    // 单次 query_with 分发：某个订阅方报错即分发失败，按 fail-open 走默认请求。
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
                system_message_edits: vec![SystemMessageEdit::Override(vec!["X".into()])],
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
    assert_eq!(request.system_prompt, ["SYS"]);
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
        Listener::<ContextPostContextEvent>::responder_sync(move |_, payload| {
            *capture.lock().unwrap() = Some(payload);
            Ok(None)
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
    assert_eq!(payload.context.system_prompt, ["SYS"]);
    assert_eq!(payload.messages.len(), fake.messages_snapshot().len());
    // 订阅方放行（`Ok(None)`）后保持默认流程。
    assert_default_assembly(&request, &fake, &s);
}

#[tokio::test]
async fn post_context_final_appends_attachment_message() {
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

    assert_eq!(request.messages.len(), original_len + 1);
    assert_attachment_message(&request.messages[original_len], "a.txt");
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

    assert_eq!(request.messages.len(), original_len);
}

#[tokio::test]
async fn get_request_context_passes_session_cwd_and_options_to_prompt() {
    let fake = Arc::new(support::FakeSession::new());
    let prompt = FakePrompt::with_cwd("SYS");
    let (_runtime, root, context) =
        mounted_with_setup(fake.clone(), prompt.clone(), |root| async move {
            let _catalog = root
                .plugin(
                    FakeCatalogPlugin,
                    ToolsContext {
                        definitions: vec![tool()],
                    },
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
    assert_eq!(
        request.system_prompt,
        vec!["SYS".to_string(), format!("CWD:{cwd}")]
    );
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

    assert!(request.tools.definitions.is_empty());
}

#[tokio::test]
async fn get_request_context_uses_tool_catalog() {
    let (_runtime, root, context) = mounted_with_setup(
        Arc::new(support::FakeSession::new()),
        FakePrompt::new("SYS"),
        |root| async move {
            let _catalog = root
                .plugin(
                    FakeCatalogPlugin,
                    ToolsContext {
                        definitions: vec![tool()],
                    },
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
    assert_eq!(request.tools.definitions, vec![tool()]);
}

#[tokio::test]
async fn attachment_with_non_string_content_is_serialized_by_registry() {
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

    // 非字符串负载经注册表序列化，不再因为不是 String 被丢弃。
    assert_eq!(request.messages.len(), original_len + 1);
    let [MessageBlock::Attachment(value)] = &request.messages[original_len].content[..] else {
        panic!(
            "expected one attachment block, got {:?}",
            request.messages[original_len].content
        );
    };
    assert_eq!(value["serialized"], 42);
}

#[tokio::test]
async fn string_attachment_falls_back_when_registry_declines() {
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

    // 注册表回报 SerializationFailed 时退回字符串兜底。
    assert_eq!(request.messages.len(), original_len + 1);
    assert_attachment_message(&request.messages[original_len], "fallback.txt");
}

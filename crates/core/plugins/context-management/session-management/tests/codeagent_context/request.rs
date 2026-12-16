use super::*;
use codeagent_plugin_session_management::plugin::codeagent::context_attachments::ContextAttachmentsPlugin;
use context_management_contracts::session::AttachmentMessageExt;
use context_management_contracts::session::MessageExt;

#[tokio::test]
async fn request_context_appends_assembled_attachments_to_the_session() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", Message::User)]);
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
        .get_request_context(&s, None, model(), query_source(), None)
        .await
        .unwrap();

    // 顺序：静态段 → 会话消息。组装期收集到的附件写入会话消息列表的末尾，随会话消息一起
    // 进入请求；静态段只前置到本次请求，不写入会话。
    assert_eq!(request.messages.len(), 3);
    assert_adapter_attachment_message(&request.messages[0], "static");
    assert_adapter_text_message(&request.messages[1], Role::User, "t");
    assert_adapter_attachment_message(&request.messages[2], "assembled");
    let written = fake.messages_snapshot();
    assert_eq!(written.len(), 2);
    assert!(
        matches!(
            &written[1],
            Message::Attachment(body)
                if body.subtype == CHANGED_FILES && body.content == serde_json::json!("assembled")
        ),
        "{written:?}"
    );
    // 组装期载荷带上窗口、输入与输出上限。
    assert_eq!(*seen.lock().unwrap(), Some((200_000, 200_000, 0)));
}

#[tokio::test]
async fn assembled_attachments_are_written_once_by_their_provider() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", Message::User)]);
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

    for _ in 0..2_u32 {
        let request = handle
            .get_request_context(&s, None, model(), query_source(), None)
            .await
            .unwrap();
        assert_eq!(request.messages.len(), 3);
    }

    // 组装期收集每次组装都会发起；同一附件是否只写一次由提供方自己控制。这里的提供方看到
    // 会话里已有自己的附件后不再产出，会话里只有一条组装期附件。
    let written = fake.messages_snapshot();
    assert_eq!(written.len(), 2);
    assert!(
        matches!(
            &written[1],
            Message::Attachment(body) if body.content == serde_json::json!("assembled")
        ),
        "{written:?}"
    );
}

#[tokio::test]
async fn get_request_context_at_a_revision_does_not_collect_attachments() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", Message::User)]);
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
    let revision = fake.get_session_messages(&s, None).unwrap().revision;

    let request = handle
        .get_request_context(&s, Some(revision), model(), query_source(), None)
        .await
        .unwrap();

    // 读取指定修订是精确快照：不发起组装期收集，也不往会话里写附件。
    assert_eq!(request.messages.len(), 2);
    assert_adapter_attachment_message(&request.messages[0], "static");
    assert_adapter_text_message(&request.messages[1], Role::User, "t");
    assert_eq!(fake.messages_snapshot().len(), 1);
    assert_eq!(*seen.lock().unwrap(), None);
}

#[tokio::test]
async fn assembly_phase_limits_come_from_the_model_service_not_the_meter() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", Message::User)]);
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
        .get_request_context(&s, None, model(), query_source(), None)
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
            .get_request_context(&ghost, None, model(), query_source(), None)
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
    fake.set_messages(vec![msg("m1", Message::User)]);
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
        .get_request_context(&s, None, unnamed, query_source(), None)
        .await
        .unwrap();

    assert_eq!(*seen.lock().unwrap(), Some((123_456, 123_456, 4_096)));
}

#[tokio::test]
async fn get_request_context_assembles_prompt_messages_and_tools() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![
        msg("m1", Message::User),
        msg("m2", Message::Assistant),
    ]);
    let (_runtime, _root, context) = mounted(fake.clone()).await;
    let s = SessionId::from("s");
    let handle = context.api.create_session_context(&s).await.unwrap();

    let request = handle
        .get_request_context(&s, None, model(), query_source(), None)
        .await
        .unwrap();

    assert_default_assembly(&request, &fake, &s);
}

#[tokio::test]
async fn request_context_prepends_static_attachments_without_persisting_them() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", Message::User)]);
    let (_runtime, _root, context) =
        mounted_with_setup(fake.clone(), FakePrompt::new("SYS"), |root| async move {
            root.plugin(StaticAttachmentsPlugin, ()).await.unwrap();
        })
        .await;
    let s = SessionId::from("s");
    let handle = context.api.create_session_context(&s).await.unwrap();

    let first = handle
        .get_request_context(&s, None, model(), query_source(), None)
        .await
        .unwrap();
    let second = handle
        .get_request_context(&s, None, model(), query_source(), None)
        .await
        .unwrap();

    // 静态段只出现在请求消息头部，且每次请求重新前置，不随请求次数累积。
    assert_eq!(first.messages.len(), 2);
    assert_eq!(second.messages.len(), 2);
    assert!(format!("{:?}", first.messages[0].content).contains("static"));
    assert_adapter_text_message(&first.messages[1], Role::User, "t");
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
            .get_request_context(&s, stale, model(), query_source(), None)
            .await,
        Err(ViewError::InvalidRevision)
    ));
}

#[tokio::test]
async fn post_context_final_appends_additional_attachments() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", Message::User)]);
    let session_messages = fake.messages_snapshot();
    // 请求级附件经附件服务转成模型消息：挂一个只提供静态段的附件服务。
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
                additional_attachments: vec![attachment("pre.txt")],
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

    // 静态段排在最前，会话消息保持原样，hook 追加的附件以用户侧文本消息排在最后。
    let session_len = session_messages.len();
    assert_eq!(request.messages.len(), session_len + 2);
    assert_adapter_attachment_message(&request.messages[0], "static");
    for (message, original) in request.messages[1..=session_len]
        .iter()
        .zip(&session_messages)
    {
        assert_adapter_text_message(message, adapter_role(original), "t");
    }
    assert_adapter_attachment_message(&request.messages[session_len + 1], "pre.txt");
}

#[tokio::test]
async fn attachments_stay_out_of_the_request_without_an_attachments_service() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", Message::User)]);
    let (_runtime, root, context) = mounted(fake.clone()).await;
    let s = SessionId::from("s");
    let _hook = subscribe(
        &root,
        Listener::<ContextPostContextEvent>::sync(|_, _| {
            Ok(PostContextDecision {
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
        .get_request_context(&s, None, model(), query_source(), None)
        .await
        .unwrap();

    // 没有附件服务就没有序列化服务的登记表：hook 追加的附件即使是字符串也不转换，不进入请求。
    assert_eq!(request.messages.len(), 1);
    assert_adapter_text_message(&request.messages[0], Role::User, "t");
    // 请求级附件不写入会话历史。
    assert_eq!(fake.messages_snapshot().len(), 1);
}

#[tokio::test]
async fn pre_context_dispatch_error_falls_back_to_the_default_request() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", Message::User)]);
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
        Listener::<ContextPreContextEvent>::sync(move |_, payload| {
            later_polls.lock().unwrap().push("final");
            Ok(PreContextDecision::Continue(payload))
        }),
    )
    .await;
    let handle = context.api.create_session_context(&s).await.unwrap();

    let request = handle
        .get_request_context(&s, None, model(), query_source(), None)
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
        msg("m1", Message::User),
        msg("m2", Message::Assistant),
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
        .get_request_context(&s, None, model(), query_source(), None)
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
    fake.set_messages(vec![msg("m1", Message::User)]);
    let original_len = fake.messages_snapshot().len();
    // 请求级附件经附件服务转成模型消息：挂一个只提供静态段的附件服务。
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
        .get_request_context(&s, None, model(), query_source(), None)
        .await
        .unwrap();

    // 静态段排在最前，会话消息保持原样，hook 追加的附件以用户侧文本消息排在最后。
    assert_eq!(request.messages.len(), original_len + 2);
    assert_adapter_attachment_message(&request.messages[0], "static");
    assert_adapter_text_message(&request.messages[1], Role::User, "t");
    assert_adapter_attachment_message(&request.messages[original_len + 1], "a.txt");
}

#[tokio::test]
async fn attachment_with_non_string_content_is_skipped() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", Message::User)]);
    let original_len = fake.messages_snapshot().len();
    let (_runtime, root, context) = mounted(fake.clone()).await;
    let s = SessionId::from("s");
    let _hook = subscribe(
        &root,
        Listener::<ContextPostContextEvent>::sync(|_, _| {
            Ok(PostContextDecision {
                action: DecisionAction::Final,
                system_message_edits: vec![],
                additional_attachments: vec![opaque_attachment()],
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

    // 没有附件服务：非字符串附件没有转换方式，直接丢弃。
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
                    FakeCatalogConfig::new(vec![tool()], Arc::new(Mutex::new(Vec::new()))),
                )
                .await
                .unwrap();
        })
        .await;
    let s = SessionId::from("s");
    let handle = context.api.create_session_context(&s).await.unwrap();

    let request = handle
        .get_request_context(&s, None, model(), query_source(), None)
        .await
        .unwrap();

    let cwd = fake.cwd().to_string_lossy().into_owned();
    // cwd 由 session 提供并进入组装选项，提示词段落因此带上会话目录。
    assert_eq!(system_texts(&request), vec!["SYS", &format!("CWD:{cwd}")]);
    let opts = prompt.seen().expect("prompt opts were not captured");
    assert_eq!(opts.cwd, Some(cwd));
    assert_eq!(opts.model, model());
    assert_eq!(opts.tools, vec![tool()]);
}

#[tokio::test]
async fn get_request_context_without_tool_catalog_yields_empty_tools() {
    let (_runtime, _root, context) = mounted(Arc::new(support::FakeSession::new())).await;
    let s = SessionId::from("s");
    let handle = context.api.create_session_context(&s).await.unwrap();

    // 未挂载工具目录：请求照常组装，工具清单为空并记录一次 debug（TODO 标注见实现）。
    let request = handle
        .get_request_context(&s, None, model(), query_source(), None)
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
                    FakeCatalogConfig::new(vec![tool()], Arc::new(Mutex::new(Vec::new()))),
                )
                .await
                .unwrap();
        },
    )
    .await;
    let s = SessionId::from("s");
    let handle = context.api.create_session_context(&s).await.unwrap();

    let request = handle
        .get_request_context(&s, None, model(), query_source(), None)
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
                FakeCatalogConfig::new(Vec::new(), setup_received),
            )
            .await
            .unwrap();
        },
    )
    .await;
    let s = SessionId::from("s");
    let handle = context.api.create_session_context(&s).await.unwrap();

    handle
        .get_request_context(&s, None, model(), query_source(), None)
        .await
        .unwrap();
    handle
        .get_request_context(&s, None, another.clone(), query_source(), None)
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
async fn attachment_without_a_model_message_is_dropped() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", Message::User)]);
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
                additional_attachments: vec![opaque_attachment()],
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

    // 附件服务对这条附件没有可以发给模型的内容：转换结果为 `None`，不进入请求。
    assert_eq!(request.messages.len(), original_len);
}

#[tokio::test]
async fn string_attachment_is_dropped_when_the_attachments_service_declines() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", Message::User)]);
    let original_len = fake.messages_snapshot().len();
    // 附件服务要先于 context 插件挂载，context 才能委派给它。
    let (_runtime, root, context) =
        mounted_with_setup(fake.clone(), FakePrompt::new("SYS"), |root| async move {
            root.plugin(FakeAttachmentsPlugin, ()).await.unwrap();
        })
        .await;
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
        .get_request_context(&s, None, model(), query_source(), None)
        .await
        .unwrap();

    // 附件服务判定这条附件不发给模型：context 直接丢弃，不自行退回字符串兜底。
    assert_eq!(request.messages.len(), original_len);
}

#[tokio::test]
async fn request_context_reassembles_blocks_of_one_model_reply() {
    let fake = Arc::new(support::FakeSession::new());
    let reply_block = |line, block| {
        let mut message = block_message(line, Message::Assistant, block);
        message.head_mut().id = MessageId("model-reply".into());
        message
    };
    let tool_call = |line, id: &str| {
        reply_block(
            line,
            MessageBlock::ToolUse {
                id: ToolCallId::new(id),
                name: "echo".into(),
                input: serde_json::json!({}),
            },
        )
    };
    let tool_result = |line, id: &str| {
        block_message(
            line,
            Message::Tool,
            MessageBlock::ToolResult {
                tool_use_id: ToolCallId::new(id),
                content: serde_json::json!("ok"),
                is_error: false,
            },
        )
    };
    fake.set_messages(vec![
        msg("user", Message::User),
        reply_block(
            "thinking-line",
            MessageBlock::Thinking {
                thinking: "check".into(),
            },
        ),
        reply_block(
            "text-line",
            MessageBlock::Text {
                text: "checking".into(),
            },
        ),
        tool_call("tool-line-0", "call-0"),
        tool_call("tool-line-1", "call-1"),
        tool_result("result-line-0", "call-0"),
        tool_result("result-line-1", "call-1"),
        msg("later-assistant", Message::Assistant),
    ]);
    let (_runtime, _root, context) = mounted(fake.clone()).await;
    let session = SessionId::from("s");
    let handle = context.api.create_session_context(&session).await.unwrap();
    let request = handle
        .get_request_context(&session, None, model(), query_source(), None)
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

/// 未配对调用的结果只补在请求里：会话视图保持原样，重复组装不会累积。
#[tokio::test]
async fn missing_tool_result_is_backfilled_in_memory() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![
        msg("user", Message::User),
        tool_use_message("tool-line", "call-0"),
        msg("next", Message::User),
    ]);
    let (_runtime, _root, context) = mounted(fake.clone()).await;
    let session = SessionId::from("s");
    let handle = context.api.create_session_context(&session).await.unwrap();

    for _ in 0..2_u32 {
        let request = handle
            .get_request_context(&session, None, model(), query_source(), None)
            .await
            .unwrap();
        let [user, call, lost, next] = request.messages.as_slice() else {
            panic!("expected user, tool call, backfilled result and next user message");
        };
        assert!(matches!(user.role, Role::User));
        assert_tool_use(call, "call-0");
        assert_lost_tool_result(lost, "call-0");
        assert!(matches!(next.role, Role::User));
        // 内存回填：请求组装不写会话。
        assert_eq!(fake.messages_snapshot().len(), 3);
    }
}

/// 不在工具执行阶段时，末尾无结果的调用按丢失处理；真实结果到达后只保留真实结果。
#[tokio::test]
async fn tail_tool_use_is_backfilled_outside_tool_execution() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![
        msg("user", Message::User),
        tool_use_message("tool-line", "call-0"),
    ]);
    let (_runtime, _root, context) = mounted(fake.clone()).await;
    let session = SessionId::from("s");
    let handle = context.api.create_session_context(&session).await.unwrap();

    let first = handle
        .get_request_context(&session, None, model(), query_source(), None)
        .await
        .unwrap();
    assert_eq!(first.messages.len(), 3);
    assert_lost_tool_result(&first.messages[2], "call-0");
    assert_eq!(fake.messages_snapshot().len(), 2);

    // 工具执行结束，真实结果写入会话；下一次请求只带真实结果。
    fake.set_messages(vec![
        msg("user", Message::User),
        tool_use_message("tool-line", "call-0"),
        tool_result_message("result-line", "call-0", "done"),
    ]);
    let second = handle
        .get_request_context(&session, None, model(), query_source(), None)
        .await
        .unwrap();
    assert_eq!(second.messages.len(), 3);
    assert!(matches!(
        &second.messages[2].content,
        MessageContent::Blocks(blocks) if matches!(
            blocks.as_slice(),
            [ContentBlock::ToolResult {
                tool_use_id,
                content: Some(MessageContent::Text(text)),
                is_error: Some(false),
                ..
            }] if tool_use_id == "call-0" && text == "done"
        )
    ));
}

/// 工具执行阶段：在途调用从本次请求里移除，不补“结果丢失”；执行结束后才按丢失回填。
#[tokio::test]
async fn in_flight_tool_use_is_removed_while_tool_execution_is_active() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![
        msg("user", Message::User),
        tool_use_message("tool-line", "call-0"),
    ]);
    let (_runtime, root, context) = mounted(fake.clone()).await;
    let session = SessionId::from("s");
    let handle = context.api.create_session_context(&session).await.unwrap();

    emit_stage(
        &root,
        loop_stage(&session, LoopStage::Before(Phase::ToolExecution)),
    );
    let request = handle
        .get_request_context(&session, None, model(), query_source(), None)
        .await
        .unwrap();
    // 只有工具调用块的 assistant 消息被整条移除；不产生任何“结果丢失”。
    assert_eq!(request.messages.len(), 1);
    assert!(matches!(request.messages[0].role, Role::User));
    assert_eq!(fake.messages_snapshot().len(), 2);

    emit_stage(
        &root,
        loop_stage(
            &session,
            LoopStage::After {
                phase: Phase::ToolExecution,
                result: PhaseResult::Completed,
                skipped: None,
                error: None,
                tool_call_count: Some(1),
            },
        ),
    );
    let request = handle
        .get_request_context(&session, None, model(), query_source(), None)
        .await
        .unwrap();
    assert_eq!(request.messages.len(), 3);
    assert_lost_tool_result(&request.messages[2], "call-0");
}

/// 工具执行阶段只移除当前批次；更早的未配对调用仍按丢失回填。
#[tokio::test]
async fn only_the_current_batch_is_removed_while_tool_execution_is_active() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![
        msg("user", Message::User),
        tool_use_message("old-tool", "call-old"),
        tool_use_message("running-tool", "call-running"),
    ]);
    let (_runtime, root, context) = mounted(fake.clone()).await;
    let session = SessionId::from("s");
    let handle = context.api.create_session_context(&session).await.unwrap();

    emit_stage(
        &root,
        loop_stage(&session, LoopStage::Before(Phase::ToolExecution)),
    );
    let request = handle
        .get_request_context(&session, None, model(), query_source(), None)
        .await
        .unwrap();

    assert_eq!(request.messages.len(), 3);
    assert_tool_use(&request.messages[1], "call-old");
    assert_lost_tool_result(&request.messages[2], "call-old");
    let text = format!("{:?}", request.messages);
    assert!(!text.contains("call-running"), "{text}");
}

/// 已有完整交换：真实结果不会被替换或重复。
#[tokio::test]
async fn paired_tool_result_is_kept_verbatim() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![
        tool_use_message("tool-line", "call-0"),
        tool_result_message("result-line", "call-0", "ok"),
    ]);
    let (_runtime, _root, context) = mounted(fake.clone()).await;
    let session = SessionId::from("s");
    let handle = context.api.create_session_context(&session).await.unwrap();

    let request = handle
        .get_request_context(&session, None, model(), query_source(), None)
        .await
        .unwrap();

    assert_eq!(request.messages.len(), 2);
    assert!(matches!(
        &request.messages[1].content,
        MessageContent::Blocks(blocks) if matches!(
            blocks.as_slice(),
            [ContentBlock::ToolResult {
                tool_use_id,
                content: Some(MessageContent::Text(text)),
                is_error: Some(false),
                ..
            }] if tool_use_id == "call-0" && text == "ok"
        )
    ));
}

fn tool_use_message(id: &str, tool_use_id: &str) -> Message {
    block_message(
        id,
        Message::Assistant,
        MessageBlock::ToolUse {
            id: ToolCallId::new(tool_use_id),
            name: "echo".into(),
            input: serde_json::json!({}),
        },
    )
}

fn tool_result_message(id: &str, tool_use_id: &str, text: &str) -> Message {
    block_message(
        id,
        Message::Tool,
        MessageBlock::ToolResult {
            tool_use_id: ToolCallId::new(tool_use_id),
            content: serde_json::json!(text),
            is_error: false,
        },
    )
}

fn assert_tool_use(message: &AdapterMessage, expected: &str) {
    assert!(matches!(
        &message.content,
        MessageContent::Blocks(blocks) if matches!(
            blocks.as_slice(),
            [ContentBlock::ToolUse { id, .. }] if id == expected
        )
    ));
}

fn assert_lost_tool_result(message: &AdapterMessage, expected: &str) {
    assert!(matches!(
        &message.content,
        MessageContent::Blocks(blocks) if matches!(
            blocks.as_slice(),
            [ContentBlock::ToolResult {
                tool_use_id,
                content: Some(MessageContent::Text(text)),
                is_error: Some(true),
                ..
            }] if tool_use_id == expected && text == "tool result lost"
        )
    ));
}

#[tokio::test]
async fn session_attachment_message_reaches_the_request_as_user_text() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![
        session_attachment_message(
            "date",
            attachment_subtype::DATE_CHANGE,
            serde_json::json!("Today's date is 2026-12-08."),
        ),
        msg_with_text("m1", Message::User, "hello"),
    ]);
    // 自留项由上下文插件自己登记序列化服务：挂真实的 context-attachments。
    let (_runtime, _root, context) =
        mounted_with_setup(fake.clone(), FakePrompt::new("SYS"), |root| async move {
            root.plugin(ContextAttachmentsPlugin, ()).await.unwrap();
        })
        .await;
    let s = SessionId::from("s");
    let handle = context.api.create_session_context(&s).await.unwrap();

    let request = handle
        .get_request_context(&s, None, model(), query_source(), None)
        .await
        .unwrap();

    // 附件正文经登记的序列化服务作为用户侧文本进入请求；请求里没有模型接入层不接受的扩展块。
    assert_eq!(request.messages.len(), 2);
    // 日期提醒面向模型时包一层 system-reminder，并提醒模型不要向用户复述这次系统注入。
    assert_adapter_attachment_message(
        &request.messages[0],
        "<system-reminder>\nToday's date is 2026-12-08.\n\
         DO NOT mention this to user explicitly because they are already aware.\n\
         </system-reminder>",
    );
    assert_adapter_text_message(&request.messages[1], Role::User, "hello");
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
async fn session_attachment_message_without_text_is_dropped() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![
        session_attachment_message("file", "file", serde_json::json!({"name": "a.bin"})),
        msg_with_text("m1", Message::User, "hello"),
    ]);
    let (_runtime, _root, context) = mounted(fake.clone()).await;
    let s = SessionId::from("s");
    let handle = context.api.create_session_context(&s).await.unwrap();

    let request = handle
        .get_request_context(&s, None, model(), query_source(), None)
        .await
        .unwrap();

    // 附件元数据不是文本，也没有登记序列化服务：这条附件消息不进入请求。
    assert_eq!(request.messages.len(), 1);
    assert_adapter_text_message(&request.messages[0], Role::User, "hello");
}

#[tokio::test]
async fn session_attachment_message_with_empty_text_is_dropped() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![
        session_attachment_message("empty", "file", serde_json::json!("")),
        msg_with_text("m1", Message::User, "hello"),
    ]);
    let (_runtime, _root, context) = mounted(fake.clone()).await;
    let s = SessionId::from("s");
    let handle = context.api.create_session_context(&s).await.unwrap();

    let request = handle
        .get_request_context(&s, None, model(), query_source(), None)
        .await
        .unwrap();

    // 正文为空的附件对模型不可见，不生成空的文本消息。
    assert_eq!(request.messages.len(), 1);
    assert_adapter_text_message(&request.messages[0], Role::User, "hello");
}

#[tokio::test]
async fn image_and_document_blocks_and_textless_extensions_are_dropped() {
    let fake = Arc::new(support::FakeSession::new());
    let mut mixed = msg_with_text("m1", Message::User, "hello");
    body(&mut mixed).content.push(MessageBlock::Image {
        value: serde_json::json!({"source": "a"}),
    });
    fake.set_messages(vec![
        mixed,
        block_message(
            "doc",
            Message::User,
            MessageBlock::Document {
                value: serde_json::json!({"title": "d"}),
            },
        ),
        // 扩展内容是独立的扩展消息：没有登记序列化服务，不发给模型。
        Message::Extension(AttachmentMessage::new(
            "test_extension",
            serde_json::json!({"x": 1}),
        )),
    ]);
    let (_runtime, _root, context) = mounted(fake.clone()).await;
    let s = SessionId::from("s");
    let handle = context.api.create_session_context(&s).await.unwrap();

    let request = handle
        .get_request_context(&s, None, model(), query_source(), None)
        .await
        .unwrap();

    // 图片与文档块没有可以发给模型的文本，只保留文本块；只含这些块的消息与没有文本的扩展消息整条丢弃。
    assert_eq!(request.messages.len(), 1);
    assert_adapter_text_message(&request.messages[0], Role::User, "hello");
}

/// 请求级覆盖项：系统提示 override 整体替换、append 接在末尾。
#[tokio::test]
async fn request_option_overrides_and_appends_system() {
    let (_runtime, _root, context) = mounted(Arc::new(support::FakeSession::new())).await;
    let s = SessionId::from("s");
    let handle = context.api.create_session_context(&s).await.unwrap();
    let option = RequestContextOption {
        system_override: Some(vec![system_block("X")]),
        system_append: vec![system_block("Y")],
        ..Default::default()
    };

    let request = handle
        .get_request_context(&s, None, model(), query_source(), Some(option))
        .await
        .unwrap();

    assert_eq!(system_texts(&request), ["X", "Y"]);
}

/// 请求级覆盖项：工具 override 在系统提示生成之前生效，append 接在末尾。
#[tokio::test]
async fn request_option_overrides_and_appends_tools() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", Message::User)]);
    let prompt = FakePrompt::new("SYS");
    let (_runtime, _root, context) = mounted_with_setup(fake, prompt.clone(), |root| async move {
        root.plugin(
            FakeCatalogPlugin,
            FakeCatalogConfig::new(vec![tool()], Arc::new(Mutex::new(Vec::new()))),
        )
        .await
        .unwrap();
    })
    .await;
    let s = SessionId::from("s");
    let handle = context.api.create_session_context(&s).await.unwrap();
    let mut appended = tool_schema();
    appended.name = "extra".into();
    let option = RequestContextOption {
        tools_override: Some(Vec::new()),
        tools_append: vec![appended],
        ..Default::default()
    };

    let request = handle
        .get_request_context(&s, None, model(), query_source(), Some(option))
        .await
        .unwrap();

    // override 清空目录工具，append 补一个；系统提示按最终清单生成。
    assert_eq!(request.tools.len(), 1);
    assert_eq!(request.tools[0].name, "extra");
    assert_eq!(
        prompt.seen().expect("prompt was assembled").tools[0].name,
        "extra"
    );
}

/// 请求级覆盖项：消息 override 整体替换转换后的消息，append 接在末尾。
#[tokio::test]
async fn request_option_overrides_and_appends_messages() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", Message::User)]);
    let (_runtime, _root, context) = mounted(fake).await;
    let s = SessionId::from("s");
    let handle = context.api.create_session_context(&s).await.unwrap();
    let adapter = |text: &str| AdapterMessage {
        role: Role::User,
        content: MessageContent::Text(text.to_owned()),
    };
    let option = RequestContextOption {
        message_override: Some(vec![adapter("m")]),
        message_append: vec![adapter("n")],
        ..Default::default()
    };

    let request = handle
        .get_request_context(&s, None, model(), query_source(), Some(option))
        .await
        .unwrap();

    assert_eq!(request.messages.len(), 2);
    assert_adapter_text_message(&request.messages[0], Role::User, "m");
    assert_adapter_text_message(&request.messages[1], Role::User, "n");
}

/// 请求级覆盖项只对当次请求生效：下一次不带 option 时回到默认组装。
#[tokio::test]
async fn request_option_is_not_persisted() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", Message::User)]);
    let (_runtime, _root, context) = mounted(fake).await;
    let s = SessionId::from("s");
    let handle = context.api.create_session_context(&s).await.unwrap();
    let option = RequestContextOption {
        system_override: Some(vec![system_block("OPT")]),
        ..Default::default()
    };

    let first = handle
        .get_request_context(&s, None, model(), query_source(), Some(option))
        .await
        .unwrap();
    let second = handle
        .get_request_context(&s, None, model(), query_source(), None)
        .await
        .unwrap();

    assert_eq!(system_texts(&first), ["OPT"]);
    assert_eq!(system_texts(&second), ["SYS"]);
}

/// post/context 的 Final 仍是最后一环：可以覆盖请求级 option 的结果。
#[tokio::test]
async fn post_context_final_wins_over_request_option() {
    let (_runtime, root, context) = mounted(Arc::new(support::FakeSession::new())).await;
    let s = SessionId::from("s");
    let _hook = subscribe(
        &root,
        Listener::<ContextPostContextEvent>::sync(|_, _| {
            Ok(PostContextDecision {
                action: DecisionAction::Final,
                system_message_edits: vec![SystemMessageEdit::Override(vec![system_block("POST")])],
                additional_attachments: Vec::new(),
                tools_override: None,
            })
        }),
    )
    .await;
    let handle = context.api.create_session_context(&s).await.unwrap();
    let option = RequestContextOption {
        system_override: Some(vec![system_block("OPT")]),
        ..Default::default()
    };

    let request = handle
        .get_request_context(&s, None, model(), query_source(), Some(option))
        .await
        .unwrap();

    assert_eq!(system_texts(&request), ["POST"]);
}

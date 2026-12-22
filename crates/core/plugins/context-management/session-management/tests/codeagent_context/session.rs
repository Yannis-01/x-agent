use super::*;
use codeagent_plugin_session_management::ContextServiceSnapshot;
use codeagent_plugin_session_management::codeagent::event_envelope::envelope_for;
use codeagent_plugin_session_management::codeagent::session::Session;

#[tokio::test]
async fn second_submission_restores_closed_session_history() {
    let dir = tempfile::tempdir().unwrap();
    let config = support::test_config(dir.path());
    let (transcript, pending) =
        support::transcript_service_with_pending(&support::InMemoryBackend::new());
    let session = Session::new(
        transcript,
        support::meta_service().0,
        Arc::new(support::RecordingEventSink {
            events: Arc::default(),
            fail: Arc::default(),
            bindings: Arc::default(),
        }),
        config,
        pending,
    );
    let (_runtime, root) = support::runtime();
    let published_session = session.clone();
    root.plugin(
        FunctionPlugin::new(
            SessionService::NAME,
            move |run: PluginRunContext, _: Arc<()>| {
                let service = Arc::new(SessionService {
                    api: Box::new(published_session.clone()),
                });
                async move { run.provide(service).map(|_| ()) }
            },
        ),
        (),
    )
    .await
    .unwrap();
    root.plugin(FakePromptPlugin, FakePrompt::new("SYS"))
        .await
        .unwrap();
    root.plugin(ContextPlugin, ContextPluginConfig::default())
        .await
        .unwrap();
    let context = root.get::<ContextService>().unwrap();
    let id = SessionId::from("idle-session");

    let session_id = &id;
    context
        .call_async(
            |service, _| async move { service.api.create_session_context(session_id).await },
        )
        .await
        .unwrap()
        .unwrap();
    session
        .append_message(&id, support::user_message("first", "first question"), None)
        .await
        .unwrap();
    session
        .append_message(
            &id,
            support::assistant_message("answer", "first answer"),
            None,
        )
        .await
        .unwrap();

    // 会话离开内存（关闭），上下文插件的登记仍在：下一次读取必须先恢复历史。
    assert!(session.close_session(&id, None).await.unwrap().disposed);
    let handle = context
        .call_async(|service, _| async move { service.api.get_session_context(session_id).await })
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    session
        .append_message(
            &id,
            support::user_message("second", "second question"),
            None,
        )
        .await
        .unwrap();
    let request = handle
        .get_request_context(&id, None, model(), query_source(), None)
        .await
        .unwrap();

    assert_eq!(request.messages.len(), 3);
    assert_adapter_text_message(&request.messages[0], Role::User, "first question");
    assert_adapter_text_message(&request.messages[1], Role::Assistant, "first answer");
    assert_adapter_text_message(&request.messages[2], Role::User, "second question");
}

#[tokio::test]
async fn create_session_context_registers_handle_and_rejects_duplicate() {
    let (_runtime, _root, context) = mounted(Arc::new(support::FakeSession::new())).await;
    let s = SessionId::from("s");

    assert!(context.api.create_session_context(&s).await.is_ok());
    assert!(matches!(
        context.api.get_session_context(&s).await,
        Ok(Some(_))
    ));
    assert!(matches!(
        context.api.create_session_context(&s).await,
        Err(ViewError::SessionAlreadyExists)
    ));
}

#[tokio::test]
async fn get_session_context_reflects_create_and_delete() {
    let (_runtime, _root, context) = mounted(Arc::new(support::FakeSession::new())).await;
    let s = SessionId::from("s");

    assert!(matches!(
        context.api.get_session_context(&s).await,
        Ok(None)
    ));
    context.api.create_session_context(&s).await.unwrap();
    assert!(matches!(
        context.api.get_session_context(&s).await,
        Ok(Some(_))
    ));
    context.api.delete_session_context(&s).await.unwrap();
    assert!(matches!(
        context.api.get_session_context(&s).await,
        Ok(None)
    ));
    assert!(matches!(
        context.api.delete_session_context(&s).await,
        Ok(())
    ));
}

#[tokio::test]
async fn create_session_context_maps_session_failure_to_internal() {
    let fresh = SessionId::from("fresh");
    // 会话不存在、恢复不到，创建又失败：任何会话错误都映射为 `Internal`。
    let (_runtime, _root, context) =
        mounted(Arc::new(support::FakeSession::with_failing_create())).await;

    assert!(matches!(
        context.api.create_session_context(&fresh).await,
        Err(ViewError::Internal(_))
    ));
    assert!(matches!(
        context.api.get_session_context(&fresh).await,
        Ok(None)
    ));
}

#[tokio::test]
async fn create_session_context_adopts_a_live_session_it_does_not_know() {
    let fake = support::FakeSession::new();
    // 会话仍在会话服务里（例如本插件重启前创建的），只是本插件的登记表里没有它。
    let live = SessionId::from("live");
    fake.register(&live);
    let (_runtime, _root, context) = mounted(Arc::new(fake)).await;

    // 直接接管已有会话：不重复创建，也不把它当成内部错误。
    assert!(context.api.create_session_context(&live).await.is_ok());
    assert!(matches!(
        context.api.get_session_context(&live).await,
        Ok(Some(_))
    ));
}

#[tokio::test]
async fn session_closed_event_unregisters_the_context() {
    let fake = Arc::new(support::FakeSession::new());
    let (_runtime, root, context) = mounted(fake.clone()).await;
    let closed = SessionId::from("closed");
    fake.register(&closed);
    root.emit::<SessionCreatedEvent>(envelope_for::<SessionCreatedEvent, _>(
        &closed.clone(),
        SessionCreatedPayload {
            cwd: fake.cwd(),
            params: Default::default(),
            parent_session_id: None,
            parent_type: Default::default(),
        },
    ))
    .unwrap();
    wait_registered(&context, &closed).await;

    // 会话关闭后必须撤销登记：否则后续读取会撞上已不在内存里的会话，
    // 也不会再走恢复路径。
    root.emit::<SessionClosedEvent>(envelope_for::<SessionClosedEvent, _>(
        &closed.clone(),
        SessionClosedPayload {
            cwd: None,
            reason: SessionCloseReason::Other,
            parent_session_id: None,
            parent_type: None,
        },
    ))
    .unwrap();
    wait_unregistered(&context, &closed).await;
}

#[tokio::test]
async fn create_session_context_maps_already_exists() {
    let (_runtime, root) = support::runtime();
    let _session = root.plugin(AlreadyExistsSessionPlugin, ()).await.unwrap();
    let _prompt = root
        .plugin(FakePromptPlugin, FakePrompt::new("SYS"))
        .await
        .unwrap();
    let _context = root
        .plugin(ContextPlugin, ContextPluginConfig::default())
        .await
        .unwrap();
    let context = root.service_snapshot::<ContextService>().unwrap();
    let s = SessionId::from("already-exists");

    // 会话服务回报 `AlreadyExists`：契约的状态错误不得降级成内部错误。
    assert!(matches!(
        context.api.create_session_context(&s).await,
        Err(ViewError::SessionAlreadyExists)
    ));
    // 创建失败不写登记表：该会话仍不可读。
    assert!(matches!(
        context.api.get_session_context(&s).await,
        Ok(None)
    ));
}

#[tokio::test]
async fn session_events_register_sessions_for_recovery() {
    let fake = Arc::new(support::FakeSession::new());
    let (_runtime, root, context) = mounted(fake.clone()).await;
    let created = SessionId::from("created");
    let restored = SessionId::from("restored");
    assert!(matches!(
        context.api.get_session_context(&created).await,
        Ok(None)
    ));

    // 插件重启后存活会话不会重走 create_session_context：只能由会话事件补登记。
    fake.register(&created);
    root.emit::<SessionCreatedEvent>(envelope_for::<SessionCreatedEvent, _>(
        &created.clone(),
        SessionCreatedPayload {
            cwd: fake.cwd(),
            params: Default::default(),
            parent_session_id: None,
            parent_type: Default::default(),
        },
    ))
    .unwrap();
    wait_registered(&context, &created).await;

    fake.register(&restored);
    root.emit::<SessionStateRestoredEvent>(envelope_for::<SessionStateRestoredEvent, _>(
        &restored.clone(),
        SessionStateRestoredPayload {
            source: SessionRestoreSource::Open,
            cwd: Default::default(),
            created_at: None,
            parent_session_id: None,
            parent_type: None,
        },
    ))
    .unwrap();
    wait_registered(&context, &restored).await;
}

#[tokio::test]
async fn delete_session_context_invalidates_prompt_sections() {
    let prompt = FakePrompt::new("SYS");
    let (_runtime, _root, context) =
        mounted_with(Arc::new(support::FakeSession::new()), prompt.clone()).await;
    let s = SessionId::from("s");
    context.api.create_session_context(&s).await.unwrap();

    context.api.delete_session_context(&s).await.unwrap();

    // 上下文释放后提示词分段缓存必须失效，否则下一个同名会话会读到旧段落。
    assert_eq!(prompt.invalidated(), [s]);
}

#[tokio::test]
async fn delete_session_context_succeeds_when_invalidation_fails() {
    let prompt = FakePrompt::with_failing_invalidate("SYS");
    let (_runtime, _root, context) =
        mounted_with(Arc::new(support::FakeSession::new()), prompt.clone()).await;
    let s = SessionId::from("s");
    context.api.create_session_context(&s).await.unwrap();

    // 缓存清理失败只记日志：上下文删除本身必须成功。
    assert!(matches!(
        context.api.delete_session_context(&s).await,
        Ok(())
    ));
    assert!(matches!(
        context.api.get_session_context(&s).await,
        Ok(None)
    ));
    assert_eq!(prompt.invalidated(), [s]);
}

#[tokio::test]
async fn context_plugin_withdraws_service_on_dispose() {
    let (_runtime, root) = support::runtime();
    root.plugin(
        support::FakeSessionPlugin,
        Arc::new(support::FakeSession::new()),
    )
    .await
    .unwrap();
    root.plugin(FakePromptPlugin, FakePrompt::new("SYS"))
        .await
        .unwrap();
    assert!(root.service_snapshot::<ContextService>().is_err());

    let fiber = root
        .plugin(ContextPlugin, ContextPluginConfig::default())
        .await
        .unwrap();
    assert!(root.service_snapshot::<ContextService>().is_ok());

    fiber.dispose().await.unwrap();
    assert!(root.service_snapshot::<ContextService>().is_err());
}

use super::*;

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
    let fake = support::FakeSession::new();
    let ghost = SessionId::from("ghost");
    // 会话服务对已存在的 id 拒绝 `create_session`：任何会话错误都映射为 `Internal`。
    fake.register(&ghost);
    let (_runtime, _root, context) = mounted(Arc::new(fake)).await;

    assert!(matches!(
        context.api.create_session_context(&ghost).await,
        Err(ViewError::Internal(_))
    ));
    assert!(matches!(
        context.api.get_session_context(&ghost).await,
        Ok(None)
    ));
}

#[tokio::test]
async fn create_session_context_maps_already_exists() {
    let (_runtime, root) = support::runtime();
    let _session = root.plugin(AlreadyExistsSessionPlugin, ()).await.unwrap();
    let _prompt = root
        .plugin(FakePromptPlugin, FakePrompt::new("SYS"))
        .await
        .unwrap();
    let _context = root.plugin(ContextPlugin, ()).await.unwrap();
    let context = root.reflect().get::<ContextService>(ServiceVisibility::Published).ok().flatten().unwrap();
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
    root.emit::<SessionCreatedEvent>(SessionCreatedPayload {
        session_id: created.clone(),
        cwd: fake.cwd(),
    })
    .unwrap();
    wait_registered(&context, &created).await;

    root.emit::<SessionStateRestoredEvent>(SessionStateRestoredPayload {
        session_id: restored.clone(),
        source: SessionRestoreSource::Open,
    })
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
    assert!(root.reflect().get::<ContextService>(ServiceVisibility::Published).ok().flatten().is_err());

    let fiber = root.plugin(ContextPlugin, ()).await.unwrap();
    assert!(root.reflect().get::<ContextService>(ServiceVisibility::Published).ok().flatten().is_ok());

    fiber.dispose().await.unwrap();
    assert!(root.reflect().get::<ContextService>(ServiceVisibility::Published).ok().flatten().is_err());
}

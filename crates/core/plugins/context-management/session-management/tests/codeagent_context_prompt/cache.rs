use super::*;
use codeagent_plugin_session_management::ContextServiceSnapshot;
use codeagent_plugin_session_management::codeagent::event_envelope::envelope_for;

#[tokio::test]
async fn sections_are_cached_per_session_until_opts_change() {
    let (_runtime, prompt) = direct_prompt().await;
    let _guard = env_lock().await;
    let counter = Arc::new(AtomicUsize::new(0));
    prompt
        .register_section(counting_section(0, counter.clone()))
        .unwrap();
    let session = SessionId::from("session");

    prompt.get_system_prompt(&session, opts("m")).await.unwrap();
    prompt.get_system_prompt(&session, opts("m")).await.unwrap();
    assert_eq!(counter.load(Ordering::SeqCst), 1);

    prompt
        .get_system_prompt(&session, opts("other"))
        .await
        .unwrap();
    assert_eq!(counter.load(Ordering::SeqCst), 2);

    prompt
        .get_system_prompt(&SessionId::from("other-session"), opts("m"))
        .await
        .unwrap();
    assert_eq!(counter.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn unregister_section_removes_it_and_revalidates_cache() {
    let (_runtime, prompt) = direct_prompt().await;
    let _guard = env_lock().await;
    let counter = Arc::new(AtomicUsize::new(0));
    let handle = prompt
        .register_section(counting_section(0, counter.clone()))
        .unwrap();
    let session = SessionId::from("session");

    assert_eq!(
        prompt.get_system_prompt(&session, opts("m")).await.unwrap(),
        expected_prompt(None, &["s"])
    );
    assert_eq!(counter.load(Ordering::SeqCst), 1);

    prompt.unregister_section(handle).unwrap();
    assert_eq!(
        prompt.get_system_prompt(&session, opts("m")).await.unwrap(),
        expected_prompt(None, &[])
    );
    assert_eq!(counter.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn register_section_clears_volatile_sections_cache() {
    let (_runtime, prompt) = direct_prompt().await;
    let _guard = env_lock().await;
    let volatile = Arc::new(AtomicUsize::new(0));
    prompt
        .register_section(volatile_section(0, volatile.clone()))
        .unwrap();
    let session = SessionId::from("session");

    prompt.get_system_prompt(&session, opts("m")).await.unwrap();
    prompt.get_system_prompt(&session, opts("m")).await.unwrap();
    assert_eq!(volatile.load(Ordering::SeqCst), 1);

    // 登记表变更清空全部分段缓存，易失段快照一并失效。
    prompt.register_section(section(10, "late")).unwrap();
    prompt.get_system_prompt(&session, opts("m")).await.unwrap();
    assert_eq!(volatile.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn register_template_invalidates_cached_sections() {
    let (_runtime, prompt) = direct_prompt().await;
    let _guard = env_lock().await;
    let counter = Arc::new(AtomicUsize::new(0));
    prompt
        .register_section(counting_section(0, counter.clone()))
        .unwrap();
    let session = SessionId::from("session");

    prompt.get_system_prompt(&session, opts("m")).await.unwrap();
    assert_eq!(counter.load(Ordering::SeqCst), 1);

    prompt
        .register_system_prompt_template("T".to_string())
        .unwrap();
    let segments = prompt.get_system_prompt(&session, opts("m")).await.unwrap();
    assert_eq!(counter.load(Ordering::SeqCst), 2);
    assert_eq!(segments.first().map(String::as_str), Some("T"));
}

#[tokio::test]
async fn volatile_sections_recompute_per_turn_while_normal_sections_stay_cached() {
    let (_runtime, prompt) = direct_prompt().await;
    let _guard = env_lock().await;
    let normal = Arc::new(AtomicUsize::new(0));
    let volatile = Arc::new(AtomicUsize::new(0));
    prompt
        .register_section(counting_section(0, normal.clone()))
        .unwrap();
    prompt
        .register_section(volatile_section(10, volatile.clone()))
        .unwrap();
    let session = SessionId::from("session");

    prompt.get_system_prompt(&session, opts("m")).await.unwrap();
    prompt.get_system_prompt(&session, opts("m")).await.unwrap();
    // 同一轮内普通段与易失段都只求值一次。
    assert_eq!(normal.load(Ordering::SeqCst), 1);
    assert_eq!(volatile.load(Ordering::SeqCst), 1);

    prompt.on_turn_start(&session);
    prompt.get_system_prompt(&session, opts("m")).await.unwrap();
    // 新轮次只重算易失段，普通段继续命中会话缓存。
    assert_eq!(normal.load(Ordering::SeqCst), 1);
    assert_eq!(volatile.load(Ordering::SeqCst), 2);

    // 下一轮次同样只推进易失段。
    prompt.on_turn_start(&session);
    prompt.get_system_prompt(&session, opts("m")).await.unwrap();
    assert_eq!(normal.load(Ordering::SeqCst), 1);
    assert_eq!(volatile.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn session_start_clears_normal_and_volatile_caches() {
    let (_runtime, prompt) = direct_prompt().await;
    let _guard = env_lock().await;
    let normal = Arc::new(AtomicUsize::new(0));
    let volatile = Arc::new(AtomicUsize::new(0));
    prompt
        .register_section(counting_section(0, normal.clone()))
        .unwrap();
    prompt
        .register_section(volatile_section(10, volatile.clone()))
        .unwrap();
    let session = SessionId::from("session");

    prompt.get_system_prompt(&session, opts("m")).await.unwrap();
    assert_eq!(normal.load(Ordering::SeqCst), 1);
    assert_eq!(volatile.load(Ordering::SeqCst), 1);

    prompt.on_session_start(&session, SessionStartSource::New);
    prompt.get_system_prompt(&session, opts("m")).await.unwrap();
    // session.start 重建会话作用域：普通段与易失段都重新求值。
    assert_eq!(normal.load(Ordering::SeqCst), 2);
    assert_eq!(volatile.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn session_closed_event_drops_the_prompt_cache() {
    let (_runtime, root) = support::runtime();
    root.plugin(ContextPromptPlugin, ()).await.unwrap();
    let service = root.service_snapshot::<ContextPromptService>().unwrap();
    let _guard = env_lock().await;
    let counter = Arc::new(AtomicUsize::new(0));
    service
        .api
        .register_section(counting_section(0, counter.clone()))
        .unwrap();
    let session = SessionId::from("session");

    service
        .api
        .get_system_prompt(&session, opts("m"))
        .await
        .unwrap();
    service
        .api
        .get_system_prompt(&session, opts("m"))
        .await
        .unwrap();
    // 同一轮内命中会话缓存：只求值一次。
    assert_eq!(counter.load(Ordering::SeqCst), 1);

    // `session-management/session/next/closed` 丢弃该会话的分段缓存：下一次组装重新求值。
    root.emit::<SessionClosedEvent>(envelope_for::<SessionClosedEvent, _>(
        &session,
        SessionClosedPayload {
            cwd: None,
            reason: SessionCloseReason::Other,
            parent_session_id: None,
            parent_type: None,
        },
    ))
    .unwrap();
    service
        .api
        .get_system_prompt(&session, opts("m"))
        .await
        .unwrap();
    assert_eq!(counter.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn lifecycle_events_reset_and_advance_the_session_cache() {
    let (_runtime, root) = support::runtime();
    root.plugin(ContextPromptPlugin, ()).await.unwrap();
    let service = root.service_snapshot::<ContextPromptService>().unwrap();
    let _guard = env_lock().await;
    let normal = Arc::new(AtomicUsize::new(0));
    let volatile = Arc::new(AtomicUsize::new(0));
    service
        .api
        .register_section(counting_section(0, normal.clone()))
        .unwrap();
    service
        .api
        .register_section(volatile_section(10, volatile.clone()))
        .unwrap();
    let session = SessionId::from("session");

    service
        .api
        .get_system_prompt(&session, opts("m"))
        .await
        .unwrap();
    assert_eq!(normal.load(Ordering::SeqCst), 1);
    assert_eq!(volatile.load(Ordering::SeqCst), 1);

    // 插件订阅 loop-stage 的 TurnStart：推进轮次代次，只重算易失段。
    root.emit::<LoopStageEvent>(stage_event(turn_start(&session)))
        .unwrap();
    service
        .api
        .get_system_prompt(&session, opts("m"))
        .await
        .unwrap();
    assert_eq!(normal.load(Ordering::SeqCst), 1);
    assert_eq!(volatile.load(Ordering::SeqCst), 2);

    // 插件订阅 session.start：重建会话作用域，普通段与易失段都重算。
    root.emit::<SessionStartEvent>(SessionStartPayload {
        session_id: session.clone(),
        source: SessionStartSource::Resume,
        ..Default::default()
    })
    .unwrap();
    service
        .api
        .get_system_prompt(&session, opts("m"))
        .await
        .unwrap();
    assert_eq!(normal.load(Ordering::SeqCst), 2);
    assert_eq!(volatile.load(Ordering::SeqCst), 3);
}

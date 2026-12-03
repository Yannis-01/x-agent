use super::*;

#[tokio::test]
async fn sections_are_sorted_by_priority_and_empty_segments_are_filtered() {
    let (_runtime, prompt) = direct_prompt().await;
    let _guard = env_lock().await;
    let session = SessionId::from("session");

    prompt.register_section(section(30, "")).unwrap();
    prompt.register_section(section(10, "b")).unwrap();
    prompt.register_section(section(20, "a")).unwrap();

    assert_eq!(
        prompt.get_system_prompt(&session, opts("m")).await.unwrap(),
        expected_prompt(None, &["b", "a"])
    );
}

#[tokio::test]
async fn template_replaces_default_and_leads_the_prompt() {
    let (_runtime, prompt) = direct_prompt().await;
    let _guard = env_lock().await;
    prompt
        .register_system_prompt_template("T".to_string())
        .unwrap();
    prompt.register_section(section(0, "s")).unwrap();

    assert_eq!(
        prompt
            .get_system_prompt(&SessionId::from("session"), opts("m"))
            .await
            .unwrap(),
        expected_prompt(Some("T"), &["s"])
    );
}

#[tokio::test]
async fn invalidate_sections_forces_recompute_for_that_session_only() {
    let (_runtime, prompt) = direct_prompt().await;
    let _guard = env_lock().await;
    let counter = Arc::new(AtomicUsize::new(0));
    prompt
        .register_section(counting_section(0, counter.clone()))
        .unwrap();
    let first = SessionId::from("first");
    let second = SessionId::from("second");

    prompt.get_system_prompt(&first, opts("m")).await.unwrap();
    prompt.get_system_prompt(&second, opts("m")).await.unwrap();
    assert_eq!(counter.load(Ordering::SeqCst), 2);

    prompt.invalidate_sections(&first).unwrap();
    prompt.get_system_prompt(&first, opts("m")).await.unwrap();
    assert_eq!(counter.load(Ordering::SeqCst), 3);

    prompt.get_system_prompt(&second, opts("m")).await.unwrap();
    assert_eq!(counter.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn invalidate_sections_for_unknown_session_is_ok() {
    let (_runtime, prompt) = direct_prompt().await;
    let _guard = env_lock().await;

    assert!(prompt.invalidate_sections(&SessionId::from("nope")).is_ok());
}

#[tokio::test]
async fn invalidate_sections_recomputes_volatile_sections() {
    let (_runtime, prompt) = direct_prompt().await;
    let _guard = env_lock().await;
    let volatile = Arc::new(AtomicUsize::new(0));
    prompt
        .register_section(volatile_section(0, volatile.clone()))
        .unwrap();
    let session = SessionId::from("session");

    // 同一轮内两次组装只重算一次易失段。
    prompt.get_system_prompt(&session, opts("m")).await.unwrap();
    prompt.get_system_prompt(&session, opts("m")).await.unwrap();
    assert_eq!(volatile.load(Ordering::SeqCst), 1);

    // 失效同时清除易失段快照：下一次组装必须重算。
    prompt.invalidate_sections(&session).unwrap();
    prompt.get_system_prompt(&session, opts("m")).await.unwrap();
    assert_eq!(volatile.load(Ordering::SeqCst), 2);

    // 重算后的快照在同轮内继续复用。
    prompt.get_system_prompt(&session, opts("m")).await.unwrap();
    assert_eq!(volatile.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn invalidate_sections_during_an_in_flight_build_is_not_lost() {
    let (_runtime, prompt) = direct_prompt().await;
    let _guard = env_lock().await;
    let counter = Arc::new(AtomicUsize::new(0));
    let evaluations = counter.clone();
    let invalidator = prompt.clone();
    let session = SessionId::from("session");
    let target = session.clone();
    prompt
        .register_section(PromptSection {
            name: "inflight".to_string(),
            priority: 0,
            cache_break: false,
            get_prompt: Arc::new(move |_| {
                evaluations.fetch_add(1, Ordering::SeqCst);
                // 模拟本次组装求值期间另一线程使该会话的缓存失效。
                invalidator.invalidate_sections(&target).unwrap();
                "s".to_string()
            }),
        })
        .unwrap();

    prompt.get_system_prompt(&session, opts("m")).await.unwrap();
    // 失效发生在求值期间：本次结果不得回填缓存，下一次组装必须重算。
    prompt.get_system_prompt(&session, opts("m")).await.unwrap();
    assert_eq!(counter.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn section_closure_may_reenter_registration_during_evaluation() {
    let _guard = env_lock().await;
    let session = SessionId::from("session");
    let (send, receive) = std::sync::mpsc::channel();

    std::thread::spawn(move || {
        // 该回归测试需要让可能死锁的同步段落闭包运行在独立线程；线程拥有独立 Tokio
        // runtime 与 Cordis Runtime，主测试线程可以通过 recv_timeout 检出死锁并退出。
        let tokio = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let result = tokio.block_on(async move {
            let (_runtime, root) = support::runtime();
            let (run, _fiber) = support::plugin_run_context(&root).await;
            let prompt = ContextPrompt::new(run);
            let evaluations = Arc::new(AtomicUsize::new(0));
            let seen = evaluations.clone();
            let registrar = prompt.clone();
            prompt
                .register_section(PromptSection {
                    name: "reentrant".to_string(),
                    priority: 0,
                    cache_break: false,
                    get_prompt: Arc::new(move |_| {
                        if seen.fetch_add(1, Ordering::SeqCst) == 0 {
                            // 求值期间在同一实例上登记新段落：段落锁不得跨越闭包。
                            registrar.register_section(section(10, "late")).unwrap();
                        }
                        "first".to_string()
                    }),
                })
                .unwrap();

            let first = prompt
                .get_system_prompt(&session, opts("m"))
                .await
                .map_err(|error| format!("first build: {error:?}"))?;
            let second = prompt
                .get_system_prompt(&session, opts("m"))
                .await
                .map_err(|error| format!("second build: {error:?}"))?;
            Ok::<_, String>((first, second, evaluations.load(Ordering::SeqCst)))
        });
        let _ = send.send(result);
    });

    let (first, second, evaluations) = receive
        .recv_timeout(Duration::from_secs(5))
        .expect(
            "get_system_prompt deadlocked: the sections lock must not be held \
             while get_prompt closures run",
        )
        .unwrap();
    assert_eq!(first, expected_prompt(None, &["first"]));
    assert_eq!(second, expected_prompt(None, &["first", "late"]));
    assert_eq!(evaluations, 2);
}

#[tokio::test]
async fn simple_mode_returns_minimal_prompt_with_cwd_and_date() {
    let (_runtime, prompt) = direct_prompt().await;
    let _guard = env_lock().await;
    let counter = Arc::new(AtomicUsize::new(0));
    prompt
        .register_section(counting_section(0, counter.clone()))
        .unwrap();
    let mut options = opts("m");
    options.cwd = Some("/w".to_string());

    // SAFETY: 本文件的测试经 ENV_LOCK 串行化，且只有本测试触碰该变量。
    unsafe { std::env::set_var("CODEAGENT3_SIMPLE", "1") };
    let segments = prompt
        .get_system_prompt(&SessionId::from("session"), options)
        .await;
    // SAFETY: 同上。
    unsafe { std::env::remove_var("CODEAGENT3_SIMPLE") };

    let segments = segments.unwrap();
    assert_eq!(segments.len(), 1);
    let today = chrono::Local::now().date_naive().to_string();
    assert!(segments[0].contains("CodeAgent"));
    assert!(segments[0].contains("/w"));
    assert!(segments[0].contains(&today));
    assert_eq!(counter.load(Ordering::SeqCst), 0);
}

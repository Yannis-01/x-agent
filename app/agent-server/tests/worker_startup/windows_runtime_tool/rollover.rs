//! 签名 Worker 蓝绿切换夹具，由常规回归和容量测量复用。

use super::*;
use process_resources::{ObservedWorker, ResourcePhase};

pub(super) async fn exercise_online_upgrade(
    wait_for_previous_reap: bool,
) -> Option<capacity::Measurements> {
    let data = tempfile::tempdir().unwrap();
    let (old, trust) = install(data.path(), "1.0.0");
    let (new, _) = install(data.path(), "2.0.0");
    let profile = Profile::default();
    let (service, startup_ms) = open_worker(data.path(), &profile, &old, trust.clone()).await;
    let staging = data.path().join("worker-runtime");
    let startup_staging = staging_paths(&staging);
    assert_eq!(startup_staging.len(), 1);
    let old_worker = wait_for_previous_reap
        .then(|| ObservedWorker::discover("old", &startup_staging[0].join("worker.exe")));
    let mut process_resources = Vec::new();
    if let Some(worker) = &old_worker {
        process_resources.push(ResourcePhase::capture("startup_ready", &[worker]));
    }

    let (started, old_model_started) = oneshot::channel();
    let (resume, old_model_resume) = oneshot::channel();
    let gate = Arc::new(Mutex::new(Some((started, old_model_resume))));
    let model_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let model_address = model_listener.local_addr().unwrap();
    let router =
        Router::new().route(
            "/v1/chat/completions",
            post(move |Json(request): Json<Value>| {
                let gate = Arc::clone(&gate);
                async move {
                    let messages = request["messages"].as_array().unwrap();
                    let is_old = messages.iter().any(|message| {
                        message["role"] == "user" && message["content"] == "old-turn"
                    });
                    assert!(
                        is_old
                            || messages.iter().any(|message| message["role"] == "user"
                                && message["content"] == "new-turn")
                    );
                    assert_eq!(request["tools"][0]["function"]["name"], "uppercase");
                    let last = messages.last().unwrap();
                    let (reason, message) = if last["role"] == "tool" {
                        let expected = if is_old { "HELLO" } else { "v2:HELLO" };
                        assert_eq!(last["content"], expected);
                        ("stop", json!({"role":"assistant","content":expected}))
                    } else {
                        if is_old {
                            // 此时 Turn 已按旧路由派发，但模型尚未返回工具动作。
                            let (started, resume) = gate.lock().await.take().unwrap();
                            started.send(()).unwrap();
                            resume.await.unwrap();
                        }
                        (
                            "tool_calls",
                            json!({"role":"assistant","content":null,"tool_calls":[{
                                "id":"uppercase","type":"function","function":{
                                    "name":"uppercase","arguments":r#"{"text":"hello"}"#
                                }
                            }]}),
                        )
                    };
                    Json(
                        json!({"choices":[{"index":0,"finish_reason":reason,"message":message}],
                "usage":{"prompt_tokens":2,"completion_tokens":2,"total_tokens":4}}),
                    )
                }
            }),
        );
    let model = tokio::spawn(async move { axum::serve(model_listener, router).await.unwrap() });
    let provider = LoopbackModelProvider::new(model_address, "fixture", None).unwrap();
    let gateway = service.artifact_gateway();
    let address = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(
        service.serve_with_loopback_model(provider, gateway, None, async {
            let _ = stopped.await;
        }),
    );

    let revision = snapshot(address).await["revision"].as_u64().unwrap();
    submit(address, "old-turn").await;
    timeout(Duration::from_secs(8), old_model_started)
        .await
        .unwrap()
        .unwrap();
    let command = confirmed_body(
        address,
        LAUNCHER,
        "upgrade",
        "switch-tool",
        revision,
        "2.0.0",
        &new,
    )
    .await;
    let upgrade_started = Instant::now();
    assert_applied(
        manage(address, LAUNCHER, "upgrade", &command).await,
        revision + 1,
    );
    let upgrade_ms = elapsed_ms(upgrade_started);
    assert_eq!(snapshot(address).await["active_package_sha256"], new);
    let upgrade_staging = staging_paths(&staging);
    assert_eq!(upgrade_staging.len(), 2);
    assert!(upgrade_staging.contains(&startup_staging[0]));
    let new_worker = old_worker.as_ref().map(|old_worker| {
        let next = upgrade_staging
            .iter()
            .find(|path| *path != &startup_staging[0])
            .unwrap();
        let worker = ObservedWorker::discover("new", &next.join("worker.exe"));
        process_resources.push(ResourcePhase::capture(
            "upgrade_committed",
            &[old_worker, &worker],
        ));
        worker
    });
    let staged_image_bytes = wait_for_previous_reap.then(|| {
        upgrade_staging
            .iter()
            .map(|entry| std::fs::metadata(entry.join("worker.exe")).unwrap().len())
            .sum()
    });
    let released = Instant::now();
    resume.send(()).unwrap();
    let observe_old = async {
        verify_completion(address, "old-turn").await;
        elapsed_ms(released)
    };
    let observe_new = async {
        submit(address, "new-turn").await;
        verify_completion(address, "new-turn").await;
    };
    let (inflight_turn_drain_ms, ()) = tokio::join!(observe_old, observe_new);
    let upgraded_workers = old_worker.as_ref().zip(new_worker.as_ref());
    if let Some((old, new)) = upgraded_workers {
        process_resources.push(ResourcePhase::capture("turns_completed", &[old, new]));
    }

    let db = rusqlite::Connection::open(data.path().join("db/codeagent.sqlite")).unwrap();
    let response = |session| -> String {
        let encoded: String = db
            .query_row(
                "SELECT content_json FROM messages WHERE session_id=?1 AND role='assistant'",
                [session],
                |row| row.get(0),
            )
            .unwrap();
        serde_json::from_str(&encoded).unwrap()
    };
    assert_eq!(response("old-turn"), "HELLO");
    assert_eq!(response("new-turn"), "v2:HELLO");
    drop(db);
    let drained = if let Some((old, new)) = upgraded_workers {
        // 进程延迟回收以保留短时间回滚，单独测量旧 Turn 排空与进程回收。
        let interval = Duration::from_millis(20);
        timeout(Duration::from_secs(65), async {
            while startup_staging[0].try_exists().unwrap() {
                tokio::time::sleep(interval).await;
            }
        })
        .await
        .expect("60 秒回滚窗口结束后旧 Worker 应退出并清理暂存");
        let reap_ms = elapsed_ms(upgrade_started);
        let remaining = staging_paths(&staging).len();
        assert_eq!(remaining, 1);
        process_resources.push(ResourcePhase::capture("old_worker_reaped", &[old, new]));
        Some((reap_ms, remaining))
    } else {
        None
    };
    let shutdown_started = Instant::now();
    stop.send(()).unwrap();
    timeout(Duration::from_secs(8), server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let shutdown_ms = elapsed_ms(shutdown_started);
    assert!(staging_paths(&staging).is_empty());
    if let Some((old, new)) = upgraded_workers {
        process_resources.push(ResourcePhase::capture("shutdown_complete", &[old, new]));
    }
    model.abort();
    let (old_worker_reap_after_upgrade_ms, reaped_count) = drained?;
    let (restarted, restart_ms) = open_worker(data.path(), &profile, &old, trust).await;
    let staging_after_restart = staging_paths(&staging);
    assert_eq!(staging_after_restart.len(), 1);
    let restarted_worker =
        ObservedWorker::discover("restarted", &staging_after_restart[0].join("worker.exe"));
    process_resources.push(ResourcePhase::capture(
        "restart_ready",
        &[&restarted_worker],
    ));
    let restart_address = restarted.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let task = tokio::spawn(restarted.serve_until(async {
        let _ = stopped.await;
    }));
    assert_eq!(
        snapshot(restart_address).await["active_package_sha256"],
        new
    );
    stop.send(()).unwrap();
    timeout(Duration::from_secs(8), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(staging_paths(&staging).is_empty());
    process_resources.push(ResourcePhase::capture(
        "restart_shutdown_complete",
        &[&restarted_worker],
    ));
    Some(capacity::Measurements {
        startup_ms,
        upgrade_ms,
        inflight_turn_drain_ms,
        old_worker_reap_after_upgrade_ms,
        restart_ms,
        shutdown_ms,
        staged_workers: [startup_staging.len(), upgrade_staging.len(), reaped_count],
        staged_image_bytes: staged_image_bytes.expect("回收采样之前必须记录升级时的映像大小"),
        process_resources,
    })
}

pub(super) async fn open_worker(
    data: &Path,
    profile: &Profile,
    original: &str,
    trust: TrustedKeyRing,
) -> (LocalService, f64) {
    let binding =
        WorkerBinding::parse_text_tool(&format!("uppercase=fixture.worker@1.0.0#{original}"))
            .unwrap();
    let elapsed = std::cell::Cell::new(0.0);
    let service = LocalService::open_with_runtime(
        data,
        "127.0.0.1:0".parse().unwrap(),
        LAUNCHER,
        profile,
        trust,
        async |service| {
            let start = Instant::now();
            let result = service
                .attach_installed_online_worker(binding, profile)
                .await;
            elapsed.set(elapsed_ms(start));
            result
        },
        |_| Ok(()),
    )
    .await
    .unwrap();
    (service, elapsed.into_inner())
}

pub(super) fn staging_paths(root: &Path) -> Vec<std::path::PathBuf> {
    std::fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect()
}

fn elapsed_ms(started: Instant) -> f64 {
    started.elapsed().as_secs_f64() * 1000.0
}

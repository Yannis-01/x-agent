//! 真实 Worker 调用连接中断后，精确签名选版最多重新启动一次。

use super::*;
use codeagent_plugin_configuration_and_feature_flags::ProfileExt as _;
use codeagent_plugin_extension_management::{
    HostCompatibility, PluginInstallationStore, PluginPackagePin,
};
use codeagent_plugin_session_management::storage::SqliteStore;
use std::sync::atomic::AtomicUsize;

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn a_crashed_worker_restarts_the_exact_selection_once_without_replaying_a_turn() {
    let fixture = Fixture::start(1).await;
    let before = snapshot(fixture.address).await;
    fixture.disconnect("crash-first").await;
    let unavailable = wait_connection(fixture.address, "unavailable").await;
    assert_eq!(unavailable["active_package_sha256"], fixture.digest);
    let restarted = wait_connection(fixture.address, "ready").await;
    assert_eq!(restarted["revision"], before["revision"]);
    assert_eq!(restarted["active_package_sha256"], fixture.digest);
    assert_eq!(fixture.calls.load(Ordering::Acquire), 1);

    fixture.disconnect("crash-second").await;
    let withdrawn = wait_connection(fixture.address, "not_selected").await;
    assert!(withdrawn["active_package_sha256"].is_null());
    assert_eq!(fixture.calls.load(Ordering::Acquire), 2);
    fixture.shutdown().await;
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn confirmed_disable_cancels_a_pending_restart() {
    let fixture = Fixture::start(3).await;
    fixture.disconnect("disable-crash").await;
    let state = wait_connection(fixture.address, "unavailable").await;
    let revision = state["revision"].as_u64().unwrap();
    let disable = confirmed_body(
        fixture.address,
        LAUNCHER,
        "disable",
        "cancel-restart",
        revision,
        "1.0.0",
        &fixture.digest,
    )
    .await;
    assert_applied(
        manage(fixture.address, LAUNCHER, "disable", &disable).await,
        revision + 1,
    );
    tokio::time::sleep(Duration::from_millis(3400)).await;
    let state = snapshot(fixture.address).await;
    assert_eq!(state["worker_health"]["connection"], "not_selected");
    assert_eq!(state["revision"], revision + 1);
    fixture.shutdown().await;
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn live_retained_predecessor_has_priority_over_a_same_package_restart() {
    let fixture = Fixture::start(20).await;
    let replacement = &fixture.replacement;
    let promote = confirmed_body(
        fixture.address,
        LAUNCHER,
        "upgrade",
        "before-crash",
        0,
        "2.0.0",
        replacement,
    )
    .await;
    assert_applied(
        manage(fixture.address, LAUNCHER, "upgrade", &promote).await,
        1,
    );
    fixture.disconnect("rollback-crash").await;
    let restored = wait_connection(fixture.address, "ready").await;
    assert_eq!(restored["revision"], 2);
    assert_eq!(restored["active_package_sha256"], fixture.digest);
    assert_eq!(fixture.calls.load(Ordering::Acquire), 1);
    fixture.shutdown().await;
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn a_revoked_live_predecessor_cannot_be_published_on_disconnect() {
    let fixture = Fixture::start(1).await;
    let promote = confirmed_body(
        fixture.address,
        LAUNCHER,
        "upgrade",
        "next-before-revocation",
        0,
        "2.0.0",
        &fixture.replacement,
    )
    .await;
    assert_applied(
        manage(fixture.address, LAUNCHER, "upgrade", &promote).await,
        1,
    );
    let inventory = PluginInstallationStore::open(
        fixture.data.path().join("plugins"),
        HostCompatibility::default(),
    )
    .unwrap();
    // 隔离测试进程已经持有服务锁，直接写入撤销证明，模拟回退时发现的新证据。
    inventory
        .revoke_installed(
            "fixture.worker",
            &PluginPackagePin {
                version: "1.0.0".into(),
                package_sha256: fixture.digest.clone(),
            },
            "test rejects a revoked predecessor",
            &fixture.trust,
        )
        .unwrap();

    fixture.disconnect("revoked-rollback").await;
    let recovered = wait_connection(fixture.address, "ready").await;
    assert_eq!(recovered["revision"], 1);
    assert_eq!(recovered["active_package_sha256"], fixture.replacement);
    assert_eq!(fixture.calls.load(Ordering::Acquire), 1);
    fixture.shutdown().await;
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn drain_closes_rollback_while_the_durable_activation_lock_is_held() {
    let fixture = Fixture::start(20).await;
    fixture.upgrade().await;
    let root = fixture.data.path().join("plugins");
    let lock = fixture.lock_activation();
    fixture.disconnect("blocked-rollback").await;
    fixture.wait_for_blocked_rollback().await;
    let stopped = http(
        fixture.address,
        "POST",
        "/api/v1/status/stop",
        r#"{"confirm":true}"#,
    )
    .await;
    assert!(stopped.starts_with("HTTP/1.1 202"), "{stopped}");
    lock.unlock().unwrap();
    timeout(Duration::from_secs(10), fixture.task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    fixture.model.abort();
    let inventory = PluginInstallationStore::open(root, HostCompatibility::default()).unwrap();
    let selected = inventory.activation("fixture.worker").unwrap().unwrap();
    assert_eq!(selected.revision, 1);
    assert_eq!(selected.active.unwrap().package_sha256, fixture.replacement);
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn a_previous_worker_that_disconnects_while_waiting_for_publication_is_not_selected() {
    let fixture = Fixture::start(20).await;
    submit(fixture.address, "held-old-crash").await;
    timeout(Duration::from_secs(5), fixture.entered_old_model.notified())
        .await
        .unwrap();
    fixture.upgrade().await;
    let lock = fixture.lock_activation();
    fixture.disconnect("blocked-while-old-active").await;
    fixture.wait_for_blocked_rollback().await;

    // 在持久锁仍被占用时，释放已经固定上版的旧 Turn，它会关闭旧进程的调用连接。
    fixture.release_old_model.notify_one();
    retry::wait_for_state(&fixture.store, "held-old-crash-turn-1", 0, "Failed").await;
    lock.unlock().unwrap();
    let status = wait_connection(fixture.address, "unavailable").await;
    assert_eq!(status["revision"], 1);
    assert_eq!(status["active_package_sha256"], fixture.replacement);
    fixture.shutdown().await;
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn an_open_breaker_makes_a_live_predecessor_ineligible_for_rollback() {
    let fixture = Fixture::start_from(20, "3.0.0", "4.0.0").await;
    fixture.disconnect("breaker-first").await;
    let old = snapshot(fixture.address).await;
    assert_eq!(old["worker_health"]["connection"], "ready");
    assert_eq!(old["worker_health"]["window"]["breaker"], "open");
    fixture.upgrade().await;
    fixture.disconnect("crash-with-open-predecessor").await;
    let root = fixture.data.path().join("worker-runtime");
    timeout(Duration::from_secs(6), async {
        loop {
            let state = snapshot(fixture.address).await;
            assert_eq!(
                state["active_package_sha256"], fixture.replacement,
                "熔断的上版不得被重新发布"
            );
            if std::fs::read_dir(&root).unwrap().count() == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        wait_connection(fixture.address, "unavailable").await["revision"],
        1
    );
    fixture.shutdown().await;
}

struct Fixture {
    data: tempfile::TempDir,
    trust: TrustedKeyRing,
    address: SocketAddr,
    store: SqliteStore,
    digest: String,
    replacement: String,
    replacement_version: &'static str,
    entered_old_model: Arc<tokio::sync::Notify>,
    release_old_model: Arc<tokio::sync::Notify>,
    calls: Arc<AtomicUsize>,
    stop: oneshot::Sender<()>,
    task: tokio::task::JoinHandle<std::io::Result<()>>,
    model: tokio::task::JoinHandle<std::io::Result<()>>,
}

impl Fixture {
    async fn start(cooldown: u64) -> Self {
        Self::start_from(cooldown, "1.0.0", "2.0.0").await
    }

    async fn start_from(
        cooldown: u64,
        original_version: &str,
        replacement_version: &'static str,
    ) -> Self {
        let data = tempfile::tempdir().unwrap();
        let (digest, trust) = install(data.path(), original_version);
        let (replacement, _) = install(data.path(), replacement_version);
        let profile = Profile::from_yaml(
            "restart",
            &format!("runtime:\n  plugin_health:\n    cooldown_seconds: {cooldown}\n"),
        )
        .unwrap();
        let binding = WorkerBinding::parse_text_tool(&format!(
            "uppercase=fixture.worker@{original_version}#{digest}"
        ))
        .unwrap();
        let service = LocalService::open_with_runtime(
            data.path(),
            "127.0.0.1:0".parse().unwrap(),
            LAUNCHER,
            &profile,
            trust.clone(),
            async |service| {
                service
                    .attach_installed_online_worker(binding, &profile)
                    .await
            },
            |_| Ok(()),
        )
        .await
        .unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let entered_old_model = Arc::new(tokio::sync::Notify::new());
        let old_entered = entered_old_model.clone();
        let release_old_model = Arc::new(tokio::sync::Notify::new());
        let old_release = release_old_model.clone();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let provider =
            LoopbackModelProvider::new(listener.local_addr().unwrap(), "crash", None).unwrap();
        let model = tokio::spawn(axum::serve(listener, Router::new().route("/v1/chat/completions", post(move |Json(request): Json<Value>| {
        let counter = counter.clone();
        let old_entered = old_entered.clone();
        let old_release = old_release.clone();
        async move {
            counter.fetch_add(1, Ordering::AcqRel);
            let input = request["messages"].as_array().unwrap().iter().find(|message| message["role"] == "user").unwrap();
            if input["content"] == "held-old-crash" {
                old_entered.notify_one();
                old_release.notified().await;
            }
            let text = if input["content"] == "breaker-first" { "fail once" } else { "disconnect invocation" };
            let arguments = json!({"text":text}).to_string();
            Json(json!({"choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[{"id":"crash","type":"function","function":{"name":"uppercase","arguments":arguments}}]}}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}))
        }
    }))).into_future());
        let address = service.local_addr().unwrap();
        let gateway = service.artifact_gateway();
        let (stop, stopped) = oneshot::channel();
        let task =
            tokio::spawn(
                service.serve_with_loopback_model(provider, gateway, None, async {
                    let _ = stopped.await;
                }),
            );
        let store = SqliteStore::open(data.path().join("db/codeagent.sqlite")).unwrap();
        Self {
            data,
            trust,
            address,
            store,
            digest,
            replacement,
            replacement_version,
            entered_old_model,
            release_old_model,
            calls,
            stop,
            task,
            model,
        }
    }

    async fn disconnect(&self, session: &str) {
        submit(self.address, session).await;
        retry::wait_for_state(&self.store, &format!("{session}-turn-1"), 0, "Failed").await;
    }

    async fn upgrade(&self) {
        let command = confirmed_body(
            self.address,
            LAUNCHER,
            "upgrade",
            "candidate",
            0,
            self.replacement_version,
            &self.replacement,
        )
        .await;
        assert_applied(manage(self.address, LAUNCHER, "upgrade", &command).await, 1);
    }

    fn lock_activation(&self) -> std::fs::File {
        let lock = std::fs::File::options()
            .read(true)
            .write(true)
            .open(self.data.path().join("plugins/.activation.lock"))
            .unwrap();
        lock.lock().unwrap();
        lock
    }

    async fn wait_for_blocked_rollback(&self) {
        timeout(Duration::from_secs(4), async {
            loop {
                if timeout(Duration::from_millis(120), snapshot(self.address))
                    .await
                    .is_err()
                {
                    break;
                }
            }
        })
        .await
        .expect("监督器必须先进入正在等待持久锁的回退");
    }

    async fn shutdown(self) {
        self.stop.send(()).unwrap();
        timeout(Duration::from_secs(10), self.task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        self.model.abort();
    }
}

async fn wait_connection(address: SocketAddr, expected: &str) -> Value {
    timeout(Duration::from_secs(10), async {
        loop {
            let state = snapshot(address).await;
            if state["worker_health"]["connection"] == expected {
                return state;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect(expected)
}

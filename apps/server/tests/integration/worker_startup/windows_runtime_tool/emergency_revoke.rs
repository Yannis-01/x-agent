//! 紧急撤销精确终止正在执行的固定、活动和排空 Worker。

use super::*;
use codeagent_plugin_session_management::storage::SqliteStore;
use std::sync::atomic::AtomicUsize;

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn emergency_revocation_reaps_a_fixed_worker_with_an_inflight_call() {
    exercise(false, false).await;
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn emergency_revocation_reaps_the_active_managed_worker() {
    exercise(true, false).await;
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn emergency_revocation_reaps_only_the_inflight_previous_worker() {
    exercise(true, true).await;
}

async fn exercise(managed: bool, upgrade: bool) {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path();
    let (digest, trust) = install_slow(data, "1.0.0");
    let replacement = upgrade.then(|| install_slow(data, "2.0.0").0);
    let profile = Profile::default();
    let binding =
        WorkerBinding::parse_text_tool(&format!("uppercase=fixture.worker@1.0.0#{digest}"))
            .unwrap();
    let service = LocalService::open_with_runtime(
        data,
        "127.0.0.1:0".parse().unwrap(),
        LAUNCHER,
        &profile,
        trust,
        async |service| {
            if managed {
                service
                    .attach_installed_online_worker(binding, &profile)
                    .await
            } else {
                service.attach_installed_worker(binding, &profile).await
            }
        },
        |_| Ok(()),
    )
    .await
    .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider = LoopbackModelProvider::new(listener.local_addr().unwrap(), "hold", None)
        .unwrap()
        .with_text_tools(vec![TextOperation::Uppercase]);
    let model = tokio::spawn(axum::serve(listener, Router::new().route("/v1/chat/completions", post(move || {
        let counter = counter.clone();
        async move {
            counter.fetch_add(1, Ordering::AcqRel);
            Json(json!({"choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[{"id":"hold","type":"function","function":{"name":"uppercase","arguments":r#"{"text":"hold"}"#}}]}}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}))
        }
    }))).into_future());
    let fixed = service.verified_worker_text_tool();
    let gateway = WorkerTextGateway::new(service.artifact_gateway(), fixed);
    let address = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let task = tokio::spawn(
        service.serve_with_loopback_model(provider, gateway, None, async {
            let _ = stopped.await;
        }),
    );
    let store = SqliteStore::open(data.join("db/codeagent.sqlite")).unwrap();
    let staging = data.join("worker-runtime");
    let original = std::fs::read_dir(&staging)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();

    submit(address, "emergency-hold").await;
    timeout(Duration::from_secs(6), async {
        loop {
            if snapshot(address).await["worker_health"]["resources"]["active_calls"] == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("必须先观察到真实 Worker 在途调用");
    if let Some(replacement) = &replacement {
        let promote = confirmed_body(
            address,
            LAUNCHER,
            "upgrade",
            "before-emergency",
            0,
            "2.0.0",
            replacement,
        )
        .await;
        assert_applied(manage(address, LAUNCHER, "upgrade", &promote).await, 1);
        assert!(original.exists(), "旧 Turn 的进程应仍在排空窗口");
    }

    let command = json!({"version":"1.0.0","package_sha256":digest,"reason":"isolated test incident","confirm":true});
    for _ in 0..2 {
        let (status, result) = manage(address, LAUNCHER, "emergency-revoke", &command).await;
        assert_eq!(status, 200, "{result}");
        assert!(!original.exists(), "成功回执必须等待精确实例回收");
    }
    retry::wait_for_state(&store, "emergency-hold-turn-1", 0, "Failed").await;
    assert_eq!(calls.load(Ordering::Acquire), 1, "紧急停止不得重放 Turn");
    if let Some(replacement) = replacement {
        let state = snapshot(address).await;
        assert_eq!(state["active_package_sha256"], replacement);
        assert_eq!(state["worker_health"]["connection"], "ready");
    }
    stop.send(()).unwrap();
    timeout(Duration::from_secs(10), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    model.abort();
}

fn install_slow(root: &Path, version: &str) -> (String, TrustedKeyRing) {
    let (archive, trust) = signed_worker_archive_with_limits(
        root,
        version,
        "uppercase",
        WorkerFixtureOptions {
            exit_after_probe: false,
            streaming: false,
            omit_health: false,
            replace_policy: "allowlisted",
            state_schema: None,
        },
        "",
        30,
    );
    let zip = root.join(format!("emergency-worker-{version}.zip"));
    std::fs::write(&zip, &archive).unwrap();
    install_local_plugin(root, &zip, &trust).unwrap();
    (hex::encode(Sha256::digest(archive)), trust)
}

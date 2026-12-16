//! 在线切换签名 WASI 工具时，在途 Turn 使用已固定的组件。

use super::{
    admin_client::{confirm, headers, view},
    *,
};
use codeagent_plugin_session_management::storage::SqliteStore;
use std::path::Path;
use tokio::sync::Mutex;

#[path = "live_collision.rs"]
mod collision;
#[path = "live_emergency.rs"]
mod emergency;
#[path = "live_retry.rs"]
mod retry;

const ID: &str = "fixture.online";

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn online_wasi_cutover_preserves_inflight_version_and_persisted_disable() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path();
    let mut trust = TrustedKeyRing::default();
    trust
        .insert(
            "fixture",
            SigningKey::from_bytes(&[0x23; 32])
                .verifying_key()
                .to_bytes(),
        )
        .unwrap();
    let old = install(data, &trust, "1.0.0", "old component");
    let new = install(data, &trust, "2.0.0", "new component");
    let service = open(data, trust.clone()).await;
    let (started, old_started) = oneshot::channel();
    let (release, old_release) = oneshot::channel();
    let gate = Arc::new(Mutex::new(Some((started, old_release))));
    let model_gate = gate.clone();
    let forbidden_model_calls = Arc::new(AtomicUsize::new(0));
    let model_calls = forbidden_model_calls.clone();
    let model_listener = tokio::net::TcpListener::bind(loopback()).await.unwrap();
    let model_address = model_listener.local_addr().unwrap();
    let router = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(req): Json<Value>| {
            let gate = model_gate.clone();
            let model_calls = model_calls.clone();
            async move {
                let messages = req["messages"].as_array().unwrap();
                let input = messages.iter().rev().find(|m| m["role"] == "user").unwrap()["content"]
                    .as_str()
                    .unwrap();
                if input == "old-queued-before-disable" {
                    model_calls.fetch_add(1, Ordering::AcqRel);
                }
                let last = messages.last().unwrap();
                let (reason, message) = if input == "disabled" {
                    assert!(req.get("tools").is_none(), "{req}");
                    ("stop", json!({"role":"assistant","content":"disabled"}))
                } else if last["role"] == "tool" {
                    let expected = if input.starts_with("old") {
                        "old component"
                    } else {
                        "new component"
                    };
                    assert_eq!(last["content"], expected);
                    ("stop", json!({"role":"assistant","content":expected}))
                } else {
                    if matches!(input, "old" | "old-before-disable") {
                        let (started, release) = gate.lock().await.take().unwrap();
                        started.send(()).unwrap();
                        release.await.unwrap();
                    }
                    assert_eq!(req["tools"][0]["function"]["name"], "uppercase");
                    (
                        "tool_calls",
                        json!({"role":"assistant","content":null,"tool_calls":[{
                            "id":"wasi-call","type":"function","function":{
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
    let gateway = service.artifact_gateway();
    let addr = service.local_addr().unwrap();
    // 与启动命令一致，基础模型先声明可配置能力，由服务按每个 Turn 的活动快照改写。
    let provider = || {
        LoopbackModelProvider::new(model_address, "fixture", None)
            .unwrap()
            .with_text_tools(vec![TextOperation::Uppercase])
    };
    let (stop, stopped) = oneshot::channel();
    let server =
        tokio::spawn(
            service.serve_with_loopback_model(provider(), gateway, None, async {
                let _ = stopped.await;
            }),
        );
    let store = SqliteStore::open(data.join("db/codeagent.sqlite")).unwrap();
    submit(addr, "old").await;
    timeout(Duration::from_secs(8), old_started)
        .await
        .unwrap()
        .unwrap();
    submit_input(addr, "old", "old-queued").await;
    let queued = store.load_turn("old-turn-2").unwrap().unwrap();
    assert_eq!(queued.state, "Admitted");
    let revision = view(addr, ID).await["revision"].as_u64().unwrap();
    confirm(addr, ID, "upgrade", "promote", revision, "2.0.0", &new).await;
    submit(addr, "new").await;
    release.send(()).unwrap();
    for id in ["old", "new"] {
        wait_done(&store, id).await;
    }
    wait_turn_done(&store, "old-turn-2").await;
    confirm(
        addr,
        ID,
        "rollback",
        "rollback",
        revision + 1,
        "1.0.0",
        &old,
    )
    .await;
    let (started, old_started) = oneshot::channel();
    let (release, old_release) = oneshot::channel();
    *gate.lock().await = Some((started, old_release));
    submit(addr, "old-before-disable").await;
    timeout(Duration::from_secs(8), old_started)
        .await
        .unwrap()
        .unwrap();
    submit_input(addr, "old-before-disable", "old-queued-before-disable").await;
    confirm(addr, ID, "disable", "disable", revision + 2, "1.0.0", &old).await;
    release.send(()).unwrap();
    wait_done(&store, "old-before-disable").await;
    wait_turn_state(&store, "old-before-disable-turn-2", "Failed").await;
    assert_eq!(forbidden_model_calls.load(Ordering::Acquire), 0);
    stop.send(()).unwrap();
    server.await.unwrap().unwrap();

    let service = open(data, trust).await;
    let addr = service.local_addr().unwrap();
    let gateway = service.artifact_gateway();
    let (stop, stopped) = oneshot::channel();
    let server =
        tokio::spawn(
            service.serve_with_loopback_model(provider(), gateway, None, async {
                let _ = stopped.await;
            }),
        );
    submit(addr, "disabled").await;
    wait_done(&store, "disabled").await;
    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
    model.abort();
}

fn install(data: &Path, trust: &TrustedKeyRing, version: &str, result: &str) -> String {
    let bytes = signed_capability_fixture_with_policy(
        ID,
        version,
        "tool",
        &["uppercase"],
        result,
        "allowlisted",
    );
    let archive = data.join(format!("live-{version}.zip"));
    std::fs::write(&archive, &bytes).unwrap();
    install_local_plugin(data, &archive, trust).unwrap();
    hex::encode(Sha256::digest(bytes))
}

async fn open(data: &Path, trust: TrustedKeyRing) -> LocalService {
    let profile = Profile::default();
    LocalService::open_with_runtime(
        data,
        loopback(),
        TOKEN,
        &profile,
        trust,
        async |service| {
            let binding = WasiTextBinding::parse("uppercase=fixture.online@1.0.0").unwrap();
            service.configure_wasi(&[binding], None).await
        },
        |_| Ok(()),
    )
    .await
    .unwrap()
}

async fn submit(addr: std::net::SocketAddr, id: &str) {
    let auth = headers();
    assert!(
        request(
            addr,
            "POST",
            "/api/v1/sessions",
            &auth,
            &json!({"session_id":id}).to_string()
        )
        .await
        .starts_with("HTTP/1.1 201")
    );
    submit_input(addr, id, id).await;
}

async fn submit_input(addr: std::net::SocketAddr, session: &str, input: &str) {
    let response = request(
        addr,
        "POST",
        &format!("/api/v1/sessions/{session}/turns"),
        &headers(),
        &json!({"request_id":input,"idempotency_key":input,"input":input}).to_string(),
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 202"), "{response}");
}

async fn wait_done(store: &SqliteStore, id: &str) {
    wait_turn_done(store, &format!("{id}-turn-1")).await;
}

async fn wait_turn_done(store: &SqliteStore, id: &str) {
    wait_turn_state(store, id, "Completed").await;
}

async fn wait_turn_state(store: &SqliteStore, id: &str, expected: &str) {
    timeout(Duration::from_secs(8), async {
        loop {
            if let Some(turn) = store.load_turn(id).unwrap() {
                if turn.state == expected {
                    return;
                }
                assert!(
                    !matches!(turn.state.as_str(), "Failed" | "Completed"),
                    "{id} entered {}",
                    turn.state
                );
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}

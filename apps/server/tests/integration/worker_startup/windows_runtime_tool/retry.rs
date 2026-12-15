//! 重试只派发给原装配版本，旧租约不可取得时不调用代替版本。

use super::*;
use axum::http::StatusCode;
use codeagent_plugin_session_management::storage::SqliteStore;
use std::collections::HashMap;

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn retry_uses_exact_previous_worker_and_rejects_an_unavailable_older_binding() {
    let data = tempfile::tempdir().unwrap();
    let (old, trust) = install(data.path(), "1.0.0");
    let (new, _) = install(data.path(), "2.0.0");
    let (latest, _) = install(data.path(), "3.0.0");
    let binding =
        WorkerBinding::parse_text_tool(&format!("uppercase=fixture.worker@1.0.0#{old}")).unwrap();
    let profile = Profile::default();
    let service = LocalService::open_with_runtime(
        data.path(),
        "127.0.0.1:0".parse().unwrap(),
        LAUNCHER,
        &profile,
        trust,
        async |service| {
            service
                .attach_installed_online_worker(binding, &profile)
                .await
        },
        |_| Ok(()),
    )
    .await
    .unwrap();

    let calls = Arc::new(Mutex::new(HashMap::<String, usize>::new()));
    let model_calls = Arc::clone(&calls);
    let router = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(request): Json<Value>| {
            let calls = Arc::clone(&model_calls);
            async move {
                let messages = request["messages"].as_array().unwrap();
                let user = messages.iter().find(|msg| msg["role"] == "user").unwrap();
                let session = user["content"].as_str().unwrap();
                let step = {
                    let mut calls = calls.lock().await;
                    let counter = calls.entry(session.to_owned()).or_default();
                    *counter += 1;
                    *counter
                };
                if step == 1 {
                    return (StatusCode::SERVICE_UNAVAILABLE, Json(Value::Null));
                }
                assert_eq!(session, "retained", "已撤下的历史绑定不能到达模型");
                let (reason, message) = if step == 2 {
                    assert_eq!(request["tools"][0]["function"]["name"], "uppercase");
                    (
                        "tool_calls",
                        json!({"role":"assistant","content":null,"tool_calls":[{
                            "id":"upper","type":"function","function":{
                                "name":"uppercase","arguments":r#"{"text":"hello"}"#
                            }
                        }]}),
                    )
                } else {
                    assert_eq!(messages.last().unwrap()["content"], "HELLO");
                    (
                        "stop",
                        json!({"role":"assistant","content":"original worker completed"}),
                    )
                };
                (
                    StatusCode::OK,
                    Json(json!({
                        "choices":[{"index":0,"finish_reason":reason,"message":message}],
                        "usage":{"prompt_tokens":2,"completion_tokens":2,"total_tokens":4}
                    })),
                )
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider =
        LoopbackModelProvider::new(listener.local_addr().unwrap(), "retry", None).unwrap();
    let model = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let gateway = service.artifact_gateway();
    let address = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(
        service.serve_with_loopback_model(provider, gateway, None, async {
            let _ = stopped.await;
        }),
    );
    let store = SqliteStore::open(data.path().join("db/codeagent.sqlite")).unwrap();
    let revision = snapshot(address).await["revision"].as_u64().unwrap();
    submit(address, "retained").await;
    submit(address, "removed").await;
    let retained = wait_for_state(&store, "retained-turn-1", 0, "Failed").await;
    let removed = wait_for_state(&store, "removed-turn-1", 0, "Failed").await;

    let first = confirmed_body(
        address, LAUNCHER, "upgrade", "second", revision, "2.0.0", &new,
    )
    .await;
    assert_applied(
        manage(address, LAUNCHER, "upgrade", &first).await,
        revision + 1,
    );
    resume(address, "retained-turn-1", retained).await;
    wait_for_state(&store, "retained-turn-1", retained, "Completed").await;
    assert_eq!(calls.lock().await.get("retained"), Some(&3));

    let second = confirmed_body(
        address,
        LAUNCHER,
        "upgrade",
        "third",
        revision + 1,
        "3.0.0",
        &latest,
    )
    .await;
    assert_applied(
        manage(address, LAUNCHER, "upgrade", &second).await,
        revision + 2,
    );
    resume(address, "removed-turn-1", removed).await;
    wait_for_state(&store, "removed-turn-1", removed, "Failed").await;
    assert_eq!(calls.lock().await.get("removed"), Some(&1));
    stop.send(()).unwrap();
    timeout(Duration::from_secs(10), server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    model.abort();
}

async fn resume(addr: SocketAddr, turn: &str, version: i64) {
    let response = http(
        addr,
        "POST",
        &format!("/api/v1/turns/{turn}/resume"),
        &json!({
            "request_id": format!("resume-{turn}"),
            "idempotency_key": format!("resume-{turn}"),
            "state_version": version,
        })
        .to_string(),
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 202"), "{response}");
}

pub(super) async fn wait_for_state(
    store: &SqliteStore,
    id: &str,
    previous: i64,
    expected: &str,
) -> i64 {
    timeout(Duration::from_secs(10), async {
        loop {
            if let Some(turn) = store.load_turn(id).unwrap()
                && turn.state_version > previous
                && turn.state == expected
            {
                return turn.state_version;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("未观察到 {id} 进入 {expected}"))
}

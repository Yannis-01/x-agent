//! 已失败 Turn 的显式恢复仍使用原 WASI 软件版本。

use super::*;
use axum::http::StatusCode;

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn online_wasi_retry_uses_the_retained_exact_signed_release() {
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
    install(data, &trust, "1.0.0", "original release");
    let new = install(data, &trust, "2.0.0", "unexpected replacement");
    let service = open(data, trust).await;
    let count = Arc::new(AtomicUsize::new(0));
    let calls = count.clone();
    let router = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(req): Json<Value>| {
            let calls = calls.clone();
            async move {
                let (kind, message) = match calls.fetch_add(1, Ordering::AcqRel) {
                    0 => return (StatusCode::SERVICE_UNAVAILABLE, Json(Value::Null)),
                    1 => (
                        "tool_calls",
                        json!({"role":"assistant","content":null,"tool_calls":[{
                            "id":"retry-call","type":"function","function":{
                                "name":"uppercase","arguments":r#"{"text":"hello"}"#
                            }
                        }]}),
                    ),
                    2 => {
                        assert_eq!(
                            req["messages"].as_array().unwrap().last().unwrap()["content"],
                            "original release"
                        );
                        ("stop", json!({"role":"assistant","content":"restored"}))
                    }
                    _ => panic!("重试产生重复调用"),
                };
                (
                    StatusCode::OK,
                    Json(json!({
                        "choices":[{"index":0,"finish_reason":kind,"message":message}],
                        "usage":{"prompt_tokens":2,"completion_tokens":2,"total_tokens":4}
                    })),
                )
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind(loopback()).await.unwrap();
    let provider =
        LoopbackModelProvider::new(listener.local_addr().unwrap(), "retry", None).unwrap();
    let model = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let gateway = service.artifact_gateway();
    let addr = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(
        service.serve_with_loopback_model(provider, gateway, None, async {
            let _ = stopped.await;
        }),
    );
    let store = SqliteStore::open(data.join("db/codeagent.sqlite")).unwrap();
    submit(addr, "retry").await;
    let failure = timeout(Duration::from_secs(8), async {
        loop {
            if let Some(turn) = store.load_turn("retry-turn-1").unwrap()
                && turn.state == "Failed"
            {
                break turn.state_version;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let revision = view(addr, ID).await["revision"].as_u64().unwrap();
    confirm(
        addr,
        ID,
        "upgrade",
        "upgrade-before-retry",
        revision,
        "2.0.0",
        &new,
    )
    .await;
    let resume = request(addr, "POST", "/api/v1/turns/retry-turn-1/resume", &headers(),
        &json!({"request_id":"retry-command", "idempotency_key":"retry-command", "state_version":failure}).to_string())
        .await;
    assert!(resume.starts_with("HTTP/1.1 202"), "{resume}");
    wait_done(&store, "retry").await;
    assert_eq!(count.load(Ordering::Acquire), 3);
    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
    model.abort();
}

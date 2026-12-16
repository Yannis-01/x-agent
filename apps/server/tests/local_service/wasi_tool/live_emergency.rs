//! 紧急撤销覆盖切流后仍被活动 Turn 保留的旧租约。

use super::*;
use crate::wasi_tool::admin_client::manage;

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn emergency_revocation_blocks_the_retired_lease_without_affecting_replacement() {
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
    let replacement = install(data, &trust, "2.0.0", "new component");
    let service = open(data, trust).await;
    let store = SqliteStore::open(data.join("db/codeagent.sqlite")).unwrap();
    let address = service.local_addr().unwrap();
    let listener = tokio::net::TcpListener::bind(loopback()).await.unwrap();
    let provider = LoopbackModelProvider::new(listener.local_addr().unwrap(), "fixture", None)
        .unwrap()
        .with_text_tools(vec![TextOperation::Uppercase]);
    let (entered, model_entered) = oneshot::channel();
    let (release, model_released) = oneshot::channel();
    let gate = Arc::new(Mutex::new(Some((entered, model_released))));
    let router = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(input): Json<Value>| {
            let gate = gate.clone();
            async move {
                let messages = input["messages"].as_array().unwrap();
                let user = messages
                    .iter()
                    .rev()
                    .find(|message| message["role"] == "user")
                    .unwrap();
                let last = messages.last().unwrap();
                let (finish_reason, message) = if user["content"] == "without-tool" {
                    assert!(input.get("tools").is_none());
                    ("stop", json!({"role":"assistant","content":"ok"}))
                } else if last["role"] == "tool" {
                    assert_eq!(user["content"], "replacement");
                    assert_eq!(last["content"], "new component");
                    ("stop", json!({"role":"assistant","content":"ok"}))
                } else {
                    if user["content"] == "retired" {
                        // 模型尚未交付工具调用，旧 Turn 已经固定并持有原装配。
                        let (entered, release) = gate.lock().await.take().unwrap();
                        entered.send(()).unwrap();
                        release.await.unwrap();
                    }
                    assert_eq!(input["tools"][0]["function"]["name"], "uppercase");
                    (
                        "tool_calls",
                        json!({"role":"assistant","content":null,"tool_calls":[{
                            "id":"wasi-call","type":"function","function":{
                                "name":"uppercase","arguments":r#"{"text":"hello"}"#
                            }
                        }]}),
                    )
                };
                Json(json!({
                    "choices":[{"index":0,"finish_reason":finish_reason,"message":message}],
                    "usage":{"prompt_tokens":2,"completion_tokens":2,"total_tokens":4}
                }))
            }
        }),
    );
    let model = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let gateway = service.artifact_gateway();
    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(
        service.serve_with_loopback_model(provider, gateway, None, async {
            let _ = stopped.await;
        }),
    );

    submit(address, "retired").await;
    timeout(Duration::from_secs(8), model_entered)
        .await
        .unwrap()
        .unwrap();
    let revision = view(address, ID).await["revision"].as_u64().unwrap();
    confirm(
        address,
        ID,
        "upgrade",
        "upgrade-before-revocation",
        revision,
        "2.0.0",
        &replacement,
    )
    .await;
    let (status, receipt) = manage(
        address,
        ID,
        "emergency-revoke",
        &json!({
            "version":"1.0.0", "package_sha256":old, "reason":"fixture incident", "confirm":true
        }),
    )
    .await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(view(address, ID).await["active_version"], "2.0.0");
    release.send(()).unwrap();
    wait_turn_state(&store, "retired-turn-1", "Failed").await;
    submit(address, "replacement").await;
    wait_done(&store, "replacement").await;
    let (status, receipt) = manage(
        address,
        ID,
        "emergency-revoke",
        &json!({"version":"2.0.0", "package_sha256":replacement,
            "reason":"second fixture incident", "confirm":true}),
    )
    .await;
    assert_eq!(status, 200, "{receipt}");
    submit(address, "without-tool").await;
    wait_done(&store, "without-tool").await;
    stop.send(()).unwrap();
    running.await.unwrap().unwrap();
    model.abort();
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn managed_wasi_replaces_an_emergency_revoked_bootstrap_after_restart() {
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
    let original = install(data, &trust, "1.0.0", "original");
    let replacement = install(data, &trust, "2.0.0", "replacement");
    let command = json!({"version":"1.0.0", "package_sha256":original,
        "reason":"fixture incident", "confirm":true});
    for pass in 0..3 {
        let service = open(data, trust.clone()).await;
        let address = service.local_addr().unwrap();
        let provider = LoopbackModelProvider::new(address, "unused-fixture", None)
            .unwrap()
            .with_text_tools(vec![TextOperation::Uppercase]);
        let gateway = service.artifact_gateway();
        let (stop, stopped) = oneshot::channel();
        let server =
            tokio::spawn(
                service.serve_with_loopback_model(provider, gateway, None, async {
                    let _ = stopped.await;
                }),
            );
        let state = view(address, ID).await;
        if pass == 0 {
            assert_eq!(state["revision"], 0);
            assert_eq!(state["wasi_health"]["state"], "ready");
            let (status, receipt) = manage(address, ID, "emergency-revoke", &command).await;
            assert_eq!(status, 200, "{receipt}");
        }
        if pass < 2 {
            let revoked = view(address, ID).await;
            assert_eq!(revoked["active_version"], "1.0.0");
            assert_eq!(revoked["wasi_health"]["state"], "unavailable");
        }
        if pass == 1 {
            confirm(
                address,
                ID,
                "upgrade",
                "replace-revoked",
                0,
                "2.0.0",
                &replacement,
            )
            .await;
        }
        if pass > 0 {
            let (status, receipt) = manage(address, ID, "emergency-revoke", &command).await;
            assert_eq!(status, 200, "{receipt}");
            assert_eq!(receipt["package_sha256"], original);
            let active = view(address, ID).await;
            assert_eq!(active["revision"], 1);
            assert_eq!(active["active_package_sha256"], replacement);
            assert_eq!(active["wasi_health"]["state"], "ready");
        }
        stop.send(()).unwrap();
        server.await.unwrap().unwrap();
    }
}

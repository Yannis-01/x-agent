//! HTTP Turn、已签名 Worker 和 SQLite 共同验证可持久状态文本调用。

use super::*;

const SCHEMA: &[u8] = br#"{"type":"object","properties":{"counter":{"type":"integer"}},"required":["counter"],"additionalProperties":false}"#;

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn stateful_tool_commits_before_reporting_and_restores_after_server_restart() {
    let data = tempfile::tempdir().unwrap();
    let (binding, trust, _) = install_stateful(data.path(), 1);

    let model_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let model_address = model_listener.local_addr().unwrap();
    let routes = Router::new().route("/v1/chat/completions", post(model_reply));
    let model = tokio::spawn(async move { axum::serve(model_listener, routes).await.unwrap() });
    for (phase, expected_state) in [
        ("before-restart", br#"{"counter":8}"#.as_slice()),
        ("after-restart", br#"{"counter":9}"#.as_slice()),
    ] {
        let profile = Profile::default();
        let tool = binding.clone();
        let service = LocalService::open_with_runtime(
            data.path(),
            "127.0.0.1:0".parse().unwrap(),
            LAUNCHER,
            &profile,
            trust.clone(),
            async |service| service.attach_installed_online_worker(tool, &profile).await,
            |_| Ok(()),
        )
        .await
        .unwrap();
        let address = service.local_addr().unwrap();
        let provider = LoopbackModelProvider::new(model_address, "fixture", None).unwrap();
        let gateway = service.artifact_gateway();
        let (stop, stopped) = oneshot::channel();
        let server =
            tokio::spawn(
                service.serve_with_loopback_model(provider, gateway, None, async {
                    let _ = stopped.await;
                }),
            );
        submit(address, phase).await;
        verify_completion(address, phase).await;
        assert_state(data.path(), expected_state);
        if phase == "after-restart" {
            submit(address, "bad-proposal").await;
            timeout(Duration::from_secs(8), async {
                loop {
                    let events =
                        http(address, "GET", "/api/v1/sessions/bad-proposal/events", "").await;
                    assert!(!events.contains("TurnCompleted"), "{events}");
                    if events.contains("TurnFailed") {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .unwrap();
            assert_state(data.path(), expected_state);
        }
        stop.send(()).unwrap();
        timeout(Duration::from_secs(8), server)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
    model.abort();
}

pub(super) fn install_stateful(
    data: &Path,
    deadline_seconds: u64,
) -> (WorkerBinding, TrustedKeyRing, String) {
    let (zip, trust) = signed_worker_archive_with_limits(
        data,
        "1.0.0",
        "uppercase",
        WorkerFixtureOptions {
            exit_after_probe: false,
            streaming: false,
            omit_health: false,
            replace_policy: "allowlisted",
            state_schema: Some(SCHEMA),
        },
        "",
        deadline_seconds,
    );
    let package = data.join("stateful-tool.zip");
    std::fs::write(&package, &zip).unwrap();
    install_local_plugin(data, &package, &trust).unwrap();
    let digest = hex::encode(Sha256::digest(&zip));
    let pin = format!("fixture.worker@1.0.0#{digest}");
    let seed = data.join("initial.json");
    std::fs::write(&seed, br#"{"counter":7}"#).unwrap();
    core_bootstrap::initialize_local_worker_state(
        data,
        &WorkerBinding::parse(&pin).unwrap(),
        &seed,
        trust.clone(),
    )
    .unwrap();
    let binding = WorkerBinding::parse_stateful_text_tool(&format!("uppercase={pin}")).unwrap();
    (binding, trust, digest)
}

pub(super) async fn model_reply(Json(request): Json<Value>) -> Json<Value> {
    let messages = request["messages"].as_array().unwrap();
    let last = messages.last().unwrap();
    let bad = messages
        .iter()
        .any(|item| item["role"] == "user" && item["content"] == "bad-proposal");
    let (reason, message) = if last["role"] == "tool" {
        assert!(!bad, "Schema 拒绝的提议不能把结果交给模型");
        assert_eq!(last["content"], "HELLO");
        ("stop", json!({"role":"assistant","content":"HELLO"}))
    } else {
        assert_eq!(request["tools"][0]["function"]["name"], "uppercase");
        let arguments = json!({"text": if bad { "invalid" } else { "hello" }}).to_string();
        (
            "tool_calls",
            json!({"role":"assistant","content":null,"tool_calls":[{
                "id":"stateful-call","type":"function","function":{"name":"uppercase","arguments":arguments}
            }]}),
        )
    };
    Json(
        json!({"choices":[{"index":0,"finish_reason":reason,"message":message}],
        "usage":{"prompt_tokens":2,"completion_tokens":2,"total_tokens":4}}),
    )
}

fn assert_state(data: &Path, expected: &[u8]) {
    let db = rusqlite::Connection::open(data.join("db/codeagent.sqlite")).unwrap();
    let (saved, revision): (Vec<u8>, i64) = db.query_row(
        "SELECT state_json,revision FROM plugin_private_state_heads WHERE plugin_id='fixture.worker'",
        [], |row| Ok((row.get(0)?, row.get(1)?)),
    ).unwrap();
    let receipts: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM plugin_state_call_receipts",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(saved, expected);
    assert_eq!(receipts, revision);
}

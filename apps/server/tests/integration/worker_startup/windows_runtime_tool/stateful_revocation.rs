//! 有状态 Worker 返回提议后，P0 的持久证据仍可抢在状态事务之前生效。

use super::*;

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn emergency_revocation_rejects_state_proposal_waiting_for_sqlite() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path();
    let (binding, trust, digest) = stateful::install_stateful(data, 30);
    let profile = Profile::default();
    let service = LocalService::open_with_runtime(
        data,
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
    let model_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider =
        LoopbackModelProvider::new(model_listener.local_addr().unwrap(), "fixture", None).unwrap();
    let model = tokio::spawn(async move {
        let routes = Router::new().route("/v1/chat/completions", post(model_reply));
        axum::serve(model_listener, routes).await.unwrap();
    });
    let address = service.local_addr().unwrap();
    let gateway = service.artifact_gateway();
    let (stop, stopped) = oneshot::channel();
    let task = tokio::spawn(
        service.serve_with_loopback_model(provider, gateway, None, async {
            let _ = stopped.await;
        }),
    );

    submit(address, "revoked-proposal").await;
    wait_for_active_calls(address, 1).await;
    let db = rusqlite::Connection::open(data.join("db/codeagent.sqlite")).unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    wait_for_active_calls(address, 0).await;

    let command = json!({"version":"1.0.0","package_sha256":digest,"reason":"isolated state proposal","confirm":true});
    let revoke =
        tokio::spawn(async move { manage(address, LAUNCHER, "emergency-revoke", &command).await });
    // HTTP 回执还要写 SQLite 审计。先观察独立撤销证据，再让状态事务重新竞争数据库。
    timeout(Duration::from_secs(3), async {
        loop {
            if std::fs::read_dir(data.join("plugins"))
                .unwrap()
                .flatten()
                .any(|entry| entry.file_name().to_string_lossy().starts_with(".revoked-"))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("P0 持久化不能等待 SQLite");
    db.execute_batch("ROLLBACK").unwrap();
    let (status, result) = timeout(Duration::from_secs(10), revoke)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status, 200, "{result}");
    let store = codeagent_plugin_session_management::storage::SqliteStore::open(
        data.join("db/codeagent.sqlite"),
    )
    .unwrap();
    retry::wait_for_state(&store, "revoked-proposal-turn-1", 0, "Failed").await;
    for table in ["plugin_private_state_heads", "plugin_state_call_receipts"] {
        let count: i64 = db
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(count, 0, "{table}");
    }
    stop.send(()).unwrap();
    timeout(Duration::from_secs(10), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    model.abort();
}

async fn wait_for_active_calls(address: SocketAddr, count: u64) {
    timeout(Duration::from_secs(6), async {
        loop {
            if snapshot(address).await["worker_health"]["resources"]["active_calls"] == count {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("未观察到 {count} 个真实 Worker 在途调用"));
}

async fn model_reply(Json(request): Json<Value>) -> Json<Value> {
    let is_result = request["messages"].as_array().unwrap().last().unwrap()["role"] == "tool";
    let (reason, message) = if is_result {
        (
            "stop",
            json!({"role":"assistant","content":"unexpected returned proposal"}),
        )
    } else {
        (
            "tool_calls",
            json!({"role":"assistant","content":null,"tool_calls":[{
                "id":"stateful-revocation","type":"function","function":{
                    "name":"uppercase","arguments":r#"{"text":"hold-state-proposal"}"#
                }
            }]}),
        )
    };
    Json(
        json!({"choices":[{"index":0,"finish_reason":reason,"message":message}],
        "usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}),
    )
}

//! 可信启动器在稳定维护中确认治理，恢复因不可用 WASI 而关闭的服务。

use super::{
    admin_client::{confirm, headers, manage, view},
    *,
};
use codeagent_plugin_session_management::storage::SqliteStore;
use core_bootstrap::device_credentials::TokenScope;

const PLUGIN: &str = "fixture.wasi-maintenance";
const ENTER: &str = "/api/v1/admin/maintenance/enter";
const EXIT: &str = "/api/v1/admin/maintenance/exit";

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_native_launcher_can_repair_wasi_routing_while_in_operator_maintenance() {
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
    let mut pins = Vec::new();
    for (version, program) in [
        (
            "1.0.0",
            "local.get 1 i32.const 1024 i32.gt_u if i32.const 1 memory.grow drop end",
        ),
        ("2.0.0", ""),
    ] {
        let file = data.join(format!("fixture-{version}.zip"));
        std::fs::write(
            &file,
            signed_capability_fixture_with_program(
                PLUGIN,
                version,
                "tool",
                &["uppercase"],
                "fixture response",
                "allowlisted",
                (program, &[]),
            ),
        )
        .unwrap();
        pins.push(
            install_local_plugin(data, &file, &trust)
                .unwrap()
                .receipt
                .package_sha256,
        );
    }
    let mut profile = Profile::default();
    profile.rate_limit.token_bucket_capacity = 40;
    let mut service =
        LocalService::open_with_installed_plugins(data, loopback(), TOKEN, &profile, trust)
            .await
            .unwrap();
    service
        .configure_wasi(
            &[WasiTextBinding::parse(&format!("uppercase={PLUGIN}@1.0.0")).unwrap()],
            None,
        )
        .await
        .unwrap();
    let devices = service.device_credentials().unwrap();
    devices
        .register_device("fixture-manager", "local-user", "fixture")
        .unwrap();
    let managed = devices
        .issue_token(
            "fixture-manager",
            &[TokenScope::PluginManage],
            Duration::from_secs(90),
        )
        .unwrap();
    let managed = format!(
        "Authorization: Bearer {}\r\nContent-Type: application/json\r\n",
        managed.expose_secret()
    );
    let address = service.local_addr().unwrap();
    let listener = tokio::net::TcpListener::bind(loopback()).await.unwrap();
    let provider = LoopbackModelProvider::new(listener.local_addr().unwrap(), "fixture", None)
        .unwrap()
        .with_text_tools(vec![TextOperation::Uppercase]);
    let (model_started, first_request) = oneshot::channel();
    let (allow_response, model_response) = oneshot::channel();
    let first_call = Arc::new(tokio::sync::Mutex::new(Some((
        model_started,
        model_response,
    ))));
    let router = Router::new().route("/v1/chat/completions", post(move || {
        let first_call = first_call.clone();
        async move {
            let first_call = first_call.lock().await.take();
            if let Some((started, respond)) = first_call {
                started.send(()).unwrap();
                respond.await.unwrap();
            }
            Json(json!({"choices":[{"index":0,"finish_reason":"tool_calls","message":{
                "role":"assistant","content":null,"tool_calls":[{"id":"fault","type":"function","function":{
                   "name":"uppercase","arguments":json!({"text":"x".repeat(1500)}).to_string()
                }}]
            }}],"usage":{"prompt_tokens":2,"completion_tokens":2,"total_tokens":4}}))
        }
    }));
    let model = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let gateway = service.artifact_gateway();
    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(
        service.serve_with_loopback_model(provider, gateway, None, async {
            let _ = stopped.await;
        }),
    );

    let enter = maintenance_preview(address, ENTER, "enter-one", 0).await;
    maintenance_confirm(address, ENTER, &enter, 200).await;
    let draft = json!({"request_id":"denied", "idempotency_key":"denied", "expected_revision":0,
        "target_version":"2.0.0", "package_sha256":pins[1]});
    let browser = format!(
        "{}Origin: http://{address}\r\nSec-Fetch-Site: same-origin\r\n",
        headers()
    );
    let path = format!("/api/v1/plugins/{PLUGIN}/upgrade");
    for auth in [&managed, &browser] {
        let response = request(address, "POST", &path, auth, &draft.to_string()).await;
        assert!(response.starts_with("HTTP/1.1 403"), "{response}");
    }
    confirm(
        address,
        PLUGIN,
        "upgrade",
        "upgrade-during-maintenance",
        0,
        "2.0.0",
        &pins[1],
    )
    .await;
    confirm(
        address,
        PLUGIN,
        "rollback",
        "rollback-during-maintenance",
        1,
        "1.0.0",
        &pins[0],
    )
    .await;
    let stale_command =
        json!({"request_id":"stale", "idempotency_key":"stale", "expected_revision":2,
        "target_version":"2.0.0", "package_sha256":pins[1]})
        .to_string();
    let mut stale = open_pending(address, &path, &stale_command).await;
    let old_preview = plugin_preview(address, "upgrade", "old-preview", 2, "2.0.0", &pins[1]).await;
    let exit = maintenance_preview(address, EXIT, "exit-one", 1).await;
    maintenance_confirm(address, EXIT, &exit, 200).await;

    trip_budget(address, data, first_request, allow_response).await;
    let enter = maintenance_preview(address, ENTER, "enter-two", 2).await;
    maintenance_confirm(address, ENTER, &enter, 200).await;
    stale.write_all(stale_command.as_bytes()).await.unwrap();
    let mut response = String::new();
    timeout(Duration::from_secs(5), stale.read_to_string(&mut response))
        .await
        .unwrap()
        .unwrap();
    assert!(response.starts_with("HTTP/1.1 503"), "{response}");
    let (status, reply) = manage(address, PLUGIN, "upgrade", &old_preview).await;
    assert_eq!(status, 409, "{reply}");
    let exit = maintenance_preview(address, EXIT, "exit-two", 3).await;
    maintenance_confirm(address, EXIT, &exit, 503).await;
    let disable = plugin_preview(
        address,
        "disable",
        "disable-unhealthy",
        2,
        "1.0.0",
        &pins[0],
    )
    .await;
    let (status, applied) = manage(address, PLUGIN, "disable", &disable).await;
    assert_eq!(status, 202, "{applied}");
    assert_eq!(
        view(address, PLUGIN).await["wasi_health"]["state"],
        "not_selected"
    );
    maintenance_confirm(address, EXIT, &exit, 200).await;
    // 已持久化的精确确认仍可跨代次重放，不再触发一次停用。
    assert_eq!(
        manage(address, PLUGIN, "disable", &disable).await,
        (202, applied)
    );

    stop.send(()).unwrap();
    running.await.unwrap().unwrap();
    model.abort();
}

async fn plugin_preview(
    address: SocketAddr,
    action: &str,
    id: &str,
    revision: u64,
    version: &str,
    digest: &str,
) -> Value {
    let mut command = json!({"request_id":id, "idempotency_key":id, "expected_revision":revision,
        "target_version":version, "package_sha256":digest});
    let (status, preview) = manage(address, PLUGIN, action, &command).await;
    assert_eq!(status, 202, "{preview}");
    command["confirmation_token"] = preview["confirmation_token"].clone();
    assert!(command["confirmation_token"].is_string());
    command
}

async fn open_pending(address: SocketAddr, path: &str, body: &str) -> TcpStream {
    let mut stream = TcpStream::connect(address).await.unwrap();
    stream.write_all(format!(
        "POST {path} HTTP/1.1\r\nHost: {address}\r\n{}Content-Length: {}\r\nExpect: 100-continue\r\nConnection: close\r\n\r\n",
        headers(), body.len(),
    ).as_bytes()).await.unwrap();
    let mut interim = [0; b"HTTP/1.1 100 Continue\r\n\r\n".len()];
    // Hyper 开始请求正文前才返回 100，保证这一请求已经携带旧维护代次。
    timeout(Duration::from_secs(3), stream.read_exact(&mut interim))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&interim, b"HTTP/1.1 100 Continue\r\n\r\n");
    stream
}

async fn maintenance_preview(address: SocketAddr, path: &str, id: &str, revision: u64) -> Value {
    let mut command = json!({"request_id":id, "idempotency_key":id, "expected_revision":revision});
    let response = request(address, "POST", path, &headers(), &command.to_string()).await;
    assert!(response.starts_with("HTTP/1.1 202"), "{response}");
    let preview: Value = serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap();
    command["confirmation_token"] = preview["confirmation_token"].clone();
    assert!(command["confirmation_token"].is_string(), "{response}");
    command
}

async fn maintenance_confirm(address: SocketAddr, path: &str, command: &Value, status: u16) {
    let response = request(address, "POST", path, &headers(), &command.to_string()).await;
    assert!(
        response.starts_with(&format!("HTTP/1.1 {status}")),
        "{response}"
    );
}

async fn trip_budget(
    address: SocketAddr,
    data: &std::path::Path,
    first_request: oneshot::Receiver<()>,
    allow_response: oneshot::Sender<()>,
) {
    let created = request(
        address,
        "POST",
        "/api/v1/sessions",
        &headers(),
        r#"{"session_id":"fixture"}"#,
    )
    .await;
    assert!(created.starts_with("HTTP/1.1 201"), "{created}");
    // 观察端打开数据库时会检查存储布局，先完成该步骤再接纳待执行 Turn。
    let store = SqliteStore::open(data.join("db/codeagent.sqlite")).unwrap();
    let submitted = request(
        address,
        "POST",
        "/api/v1/sessions/fixture/turns",
        &headers(),
        r#"{"request_id":"fixture","idempotency_key":"fixture","input":"trip"}"#,
    )
    .await;
    assert!(submitted.starts_with("HTTP/1.1 202"), "{submitted}");
    let mut model_received_turn = false;
    let terminal = timeout(Duration::from_secs(20), async {
        // 在旧管理请求仍持有连接时，确认恢复的调度器已调用模型，再放行 WASI 工具。
        first_request.await.unwrap();
        model_received_turn = true;
        let running = store.load_turn("fixture-turn-1").unwrap().unwrap();
        assert_eq!(running.state, "Running");
        assert_eq!(running.state_version, 2);
        allow_response.send(()).unwrap();
        loop {
            if let Some(turn) = store.load_turn("fixture-turn-1").unwrap()
                && matches!(
                    turn.state.as_str(),
                    "Failed" | "Cancelled" | "Completed" | "RecoveryError"
                )
            {
                return turn.state;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "WASI 耗尽资源的 Turn 未结束。模型已收到请求：{model_received_turn}。最后状态：{:?}。事件：{:?}",
            store.load_turn("fixture-turn-1"),
            store.read_verified_events("fixture", 0, 32),
        )
    });
    assert_eq!(terminal, "Failed");
    let health = view(address, PLUGIN).await["wasi_health"].clone();
    assert_eq!(
        health["exhausted_resource"],
        "memory",
        "WASI 运行状态：{health}。事件：{:?}",
        store.read_verified_events("fixture", 0, 32),
    );
}

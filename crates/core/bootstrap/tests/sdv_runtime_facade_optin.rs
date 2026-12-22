//! PR-9 opt-in 端到端验证（sdv_）：默认 v2 仍发布；facade 启用时替代 v2
//! 提供同一 AgentRuntimeService 槽，真实 session-controller 经同槽消费 kernel，
//! 公开 HTTP 协议形状不变（受理回执/状态映射/中止布尔）。
//!
//! 服务端装配与 PR-7 公开载荷回归同构（LoopbackModelProvider＋真实启动链路）。
//! v2 的 run_id 形如 `runtime-<n>-i<gen>-r<seq>`；内核 run_id 形如 `run-<hex16>`，
//! 据此判别同槽提供方。动态标识值由实现分配（公开协议把标识当不透明字符串）。

use std::net::SocketAddr;
use std::time::Duration;

use codeagent_plugin_cac_llm::{CatalogConfig, ProviderRegistration};
use codeagent_plugin_configuration_and_feature_flags::Profile;
use codeagent_plugin_model_providers::LoopbackModelProvider;
use core_bootstrap::{AgentKernelStartup, LocalService};
use core_contracts::ModelRef;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::time::timeout;

const AUTH: &str = "pr9-optin-test";

async fn start_server(
    directory: &std::path::Path,
    startup: AgentKernelStartup,
) -> (
    SocketAddr,
    oneshot::Sender<()>,
    tokio::task::JoinHandle<std::io::Result<()>>,
) {
    let service = LocalService::open_with_agent_kernel(
        directory,
        "127.0.0.1:0".parse().expect("addr"),
        AUTH,
        &Profile::default(),
        startup,
    )
    .await
    .expect("open service");
    let address = service.local_addr().expect("local addr");
    let gateway = service.artifact_gateway();
    let route = LoopbackModelProvider::new(
        "127.0.0.1:9".parse().expect("addr"),
        "model-a",
        Some("key-a"),
    )
    .expect("loopback provider")
    .with_dispatch_fingerprint(None);
    let config = CatalogConfig {
        default: ModelRef {
            provider_id: Some("first".into()),
            model_id: "model-a".into(),
        },
        providers: [ProviderRegistration {
            id: "first".into(),
            name: "first".into(),
            models: [("model-a".into(), route)].into(),
        }]
        .into(),
    };
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(service.serve_with_model_catalog(config, gateway, async {
        let _ = stopped.await;
    }));
    (address, stop, server)
}

async fn http_raw(address: SocketAddr, request: String) -> Result<(u16, Vec<u8>), String> {
    timeout(Duration::from_secs(10), async {
        let mut socket = TcpStream::connect(address)
            .await
            .map_err(|error| format!("connect: {error}"))?;
        socket
            .write_all(request.as_bytes())
            .await
            .map_err(|error| format!("write: {error}"))?;
        let mut response = Vec::new();
        socket
            .read_to_end(&mut response)
            .await
            .map_err(|error| format!("read: {error}"))?;
        let split = response
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .ok_or_else(|| {
                format!(
                    "header terminator missing in {} bytes: {:?}",
                    response.len(),
                    String::from_utf8_lossy(&response[..response.len().min(200)])
                )
            })?;
        let headers = String::from_utf8_lossy(&response[..split]).into_owned();
        let status: u16 = headers
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|code| code.parse().ok())
            .ok_or_else(|| format!("status line missing: {headers:?}"))?;
        Ok((status, response[split + 4..].to_vec()))
    })
    .await
    .map_err(|_| "http timeout".to_owned())?
}

fn get(address: SocketAddr, path: &str) -> String {
    format!(
        "GET {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {AUTH}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
    )
}

fn post(address: SocketAddr, path: &str, body: &str) -> String {
    format!(
        "POST {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {AUTH}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

async fn wait_ready(
    address: SocketAddr,
    server: &mut tokio::task::JoinHandle<std::io::Result<()>>,
) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let probe = http_raw(address, get(address, "/api/v2/session/status")).await;
        if matches!(probe, Ok((200, _))) {
            return;
        }
        if server.is_finished() {
            let outcome = server.await;
            panic!("server task exited early: {outcome:?}, probe: {probe:?}");
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "server did not become ready: {probe:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// 预创建会话（真实客户端流程）：v2 受理时会打开/创建会话上下文。
async fn create_session(address: SocketAddr, session: &str, directory: &std::path::Path) {
    let encoded: String =
        form_urlencoded::byte_serialize(directory.to_string_lossy().as_bytes()).collect();
    let body = serde_json::json!({ "sessionId": session }).to_string();
    let request = format!(
        "POST /api/v2/session?directory={encoded} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {AUTH}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let (status, body) = http_raw(address, request).await.expect("create session");
    assert!(
        status == 200 || status == 201,
        "create session failed: {status} {}",
        String::from_utf8_lossy(&body)
    );
}

fn prompt_body(text: &str) -> String {
    serde_json::json!({ "parts": [{ "type": "text", "text": text }] }).to_string()
}

async fn stop_server(
    stop: oneshot::Sender<()>,
    server: tokio::task::JoinHandle<std::io::Result<()>>,
) {
    stop.send(()).expect("stop");
    timeout(Duration::from_secs(15), server)
        .await
        .expect("server timeout")
        .expect("join")
        .expect("serve");
}

/// 默认配置（enabled=false，facade=false）：v2 仍发布并受理。
#[tokio::test]
async fn sdv_optin_default_publishes_v2() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (address, stop, mut server) = start_server(dir.path(), AgentKernelStartup::default()).await;
    wait_ready(address, &mut server).await;
    create_session(address, "11111111-2222-3333-4444-555555555555", dir.path()).await;
    let (status, body) = http_raw(
        address,
        post(
            address,
            "/api/v2/session/11111111-2222-3333-4444-555555555555/prompt_async",
            &prompt_body("hello"),
        ),
    )
    .await
    .expect("prompt response");
    assert_eq!(status, 202, "body: {}", String::from_utf8_lossy(&body));
    let receipt: serde_json::Value = serde_json::from_slice(&body).expect("receipt json");
    let prompt_id = receipt["prompt_id"].as_str().expect("prompt id");
    assert!(
        prompt_id.contains("-i1-r1"),
        "default slot must be v2: {prompt_id}"
    );
    assert_eq!(receipt["status"], "started");
    stop_server(stop, server).await;
}

/// PR-6 并行装配（enabled=true，facade=false）：v2 仍是同槽权威，不切流。
#[tokio::test]
async fn sdv_optin_parallel_kernel_keeps_v2_slot() {
    let dir = tempfile::tempdir().expect("tempdir");
    let startup = AgentKernelStartup {
        enabled: true,
        facade: false,
    };
    let (address, stop, mut server) = start_server(dir.path(), startup).await;
    wait_ready(address, &mut server).await;
    create_session(address, "22222222-3333-4444-5555-666666666666", dir.path()).await;
    let (status, body) = http_raw(
        address,
        post(
            address,
            "/api/v2/session/22222222-3333-4444-5555-666666666666/prompt_async",
            &prompt_body("hello"),
        ),
    )
    .await
    .expect("prompt response");
    assert_eq!(status, 202, "body: {}", String::from_utf8_lossy(&body));
    let receipt: serde_json::Value = serde_json::from_slice(&body).expect("receipt json");
    let prompt_id = receipt["prompt_id"].as_str().expect("prompt id");
    assert!(
        prompt_id.contains("-i1-r1"),
        "parallel kernel must not take the slot: {prompt_id}"
    );
    stop_server(stop, server).await;
}

/// opt-in facade（enabled=true，facade=true）：同槽替代 v2，消费方无改码；
/// 公开协议形状不变（回执字段集、状态映射、中止裸布尔）。
#[tokio::test]
async fn sdv_optin_facade_replaces_same_slot() {
    let dir = tempfile::tempdir().expect("tempdir");
    let startup = AgentKernelStartup {
        enabled: true,
        facade: true,
    };
    let (address, stop, mut server) = start_server(dir.path(), startup).await;
    wait_ready(address, &mut server).await;
    let (status, body) = http_raw(
        address,
        post(
            address,
            "/api/v2/session/33333333-4444-5555-6666-777777777777/prompt_async",
            &prompt_body("hello"),
        ),
    )
    .await
    .expect("prompt response");
    assert_eq!(status, 202);
    let receipt: serde_json::Value = serde_json::from_slice(&body).expect("receipt json");
    let prompt_id = receipt["prompt_id"].as_str().expect("prompt id");
    assert!(
        prompt_id.starts_with("run-"),
        "facade must serve the slot with kernel run ids: {prompt_id}"
    );
    assert_eq!(receipt["status"], "started");
    assert_eq!(
        receipt["session_id"],
        "33333333-4444-5555-6666-777777777777"
    );
    assert_eq!(receipt["workspace_id"], "workspace-local");
    let mut keys: Vec<&str> = receipt
        .as_object()
        .expect("object")
        .keys()
        .map(|k| k.as_str())
        .collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "message_id",
            "prompt_id",
            "session_id",
            "status",
            "workspace_id"
        ]
    );

    // 状态映射：同一公开形状（会话→{type}）。
    let (status, body) = http_raw(address, get(address, "/api/v2/session/status"))
        .await
        .expect("status");
    assert_eq!(status, 200);
    let map: serde_json::Value = serde_json::from_slice(&body).expect("status json");
    let entry = &map["33333333-4444-5555-6666-777777777777"];
    assert!(
        entry["type"] == "busy" || entry["type"] == "idle" || entry["type"] == "requires_action",
        "public status shape unchanged: {entry}"
    );
    // 中止：返回会话标识、状态和是否命中活动 Run。
    let (status, body) = http_raw(
        address,
        post(
            address,
            "/api/v2/session/33333333-4444-5555-6666-777777777777/abort",
            "",
        ),
    )
    .await
    .expect("abort");
    assert_eq!(status, 200);
    let body: serde_json::Value = serde_json::from_slice(&body).expect("abort response");
    assert_eq!(body["id"], "33333333-4444-5555-6666-777777777777");
    assert!(body["status"] == "busy" || body["status"] == "idle");
    assert!(body["aborted"].is_boolean());
    stop_server(stop, server).await;
}

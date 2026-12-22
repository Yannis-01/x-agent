//! PR-7 公开载荷回归：现有 HTTP 公开载荷逐字节不变（v2 仍权威）。
//!
//! 两层证据：
//! 1. 公开 DTO 的规范 JSON 字节黄金值（session-controller 的受理回执、状态映射、
//!    中止布尔与错误响应按现有构造方式序列化，逐字节钉死）。
//! 2. 真实服务端到端：AgentKernel 并行装配开启／关闭两种代次下，同一批公开请求
//!    的状态码与响应体字节完全一致（kernel 代次不改变公开协议）。
//!
//! SSE 公开载荷由 PR-5 发布协调器回归覆盖（本 PR 未改动发布链路）。

use std::net::SocketAddr;
use std::time::Duration;

use codeagent_plugin_cac_llm::{CatalogConfig, ProviderRegistration};
use codeagent_plugin_configuration_and_feature_flags::Profile;
use codeagent_plugin_model_providers::LoopbackModelProvider;
use core_bootstrap::{AgentKernelStartup, LocalService};
use core_contracts::ModelRef;
use core_wire::ErrorResponse;
use core_wire::responses::prompt::{AcceptedPromptResponse, AcceptedPromptResponseStatus};
use core_wire::responses::session::{
    SessionStatusMap, SessionStatusMapValueValue, SessionStatusMapValueValueBusy,
    SessionStatusMapValueValueBusyType, SessionStatusMapValueValueIdle,
    SessionStatusMapValueValueIdleType, SessionStatusMapValueValueRequiresAction,
    SessionStatusMapValueValueRequiresActionType,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::time::timeout;

const AUTH: &str = "pr7-payload-test";

// ---- 黄金字节：公开 DTO 的规范 JSON 逐字节钉死 ----

#[test]
fn accepted_prompt_response_started_bytes_are_pinned() {
    // 与 session-controller api::prompt_async::accepted_prompt_response 的 Started 分支同构。
    let response = AcceptedPromptResponse {
        session_id: "session-1".to_owned(),
        prompt_id: "run-1".to_owned(),
        message_id: "message-1".to_owned(),
        status: AcceptedPromptResponseStatus::Started,
        workspace_id: "workspace-local".to_owned(),
        command_uuid: None,
    };
    let bytes = serde_json::to_vec(&response).expect("serialize");
    assert_eq!(
        bytes,
        br#"{"session_id":"session-1","prompt_id":"run-1","message_id":"message-1","status":"started","workspace_id":"workspace-local"}"#
    );
}

#[test]
fn accepted_prompt_response_queued_bytes_are_pinned() {
    let response = AcceptedPromptResponse {
        session_id: "session-1".to_owned(),
        prompt_id: String::new(),
        message_id: String::new(),
        status: AcceptedPromptResponseStatus::Queued,
        workspace_id: "workspace-local".to_owned(),
        command_uuid: Some("sub-1".to_owned()),
    };
    let bytes = serde_json::to_vec(&response).expect("serialize");
    assert_eq!(
        bytes,
        br#"{"session_id":"session-1","prompt_id":"","message_id":"","status":"queued","workspace_id":"workspace-local","commandUuid":"sub-1"}"#
    );
}

#[test]
fn session_status_map_bytes_are_pinned() {
    // 与 session-controller api::status 的三个投影分支同构。
    let mut map = SessionStatusMap::new();
    map.insert(
        "session-b".to_owned(),
        SessionStatusMapValueValue::Idle(SessionStatusMapValueValueIdle {
            field_type: SessionStatusMapValueValueIdleType::Idle,
        }),
    );
    map.insert(
        "session-a".to_owned(),
        SessionStatusMapValueValue::Busy(SessionStatusMapValueValueBusy {
            field_type: SessionStatusMapValueValueBusyType::Busy,
        }),
    );
    map.insert(
        "session-c".to_owned(),
        SessionStatusMapValueValue::RequiresAction(SessionStatusMapValueValueRequiresAction {
            field_type: SessionStatusMapValueValueRequiresActionType::RequiresAction,
            details: None,
        }),
    );
    let bytes = serde_json::to_vec(&map).expect("serialize");
    assert_eq!(
        bytes,
        br#"{"session-a":{"type":"busy"},"session-b":{"type":"idle"},"session-c":{"type":"requires_action"}}"#
    );
}

#[test]
fn abort_and_error_payload_bytes_are_pinned() {
    // abort 成功响应是带会话标识和状态的对象。
    assert_eq!(
        serde_json::to_vec(&serde_json::json!({
            "id": "session",
            "status": "idle",
            "aborted": false
        }))
        .expect("serialize"),
        br#"{"id":"session","status":"idle","aborted":false}"#
    );

    // validation 错误（invalid session id 分支）。
    let validation = ErrorResponse::new("validation", "invalid session id", false);
    assert_eq!(
        serde_json::to_vec(&validation).expect("serialize"),
        br#"{"type":"https://codeagent/errors/validation","title":"validation","status":400,"code":"validation","detail":"invalid session id","instance":null,"request_id":null,"retryable":false,"retry_after":null,"details":{}}"#
    );

    // 未鉴别错误（unauthenticated 分支，401 覆盖）。
    let unauthenticated =
        ErrorResponse::new("permission_denied", "Bearer token required", false).with_status(401u16);
    assert_eq!(
        serde_json::to_vec(&unauthenticated).expect("serialize"),
        br#"{"type":"https://codeagent/errors/permission_denied","title":"permission denied","status":401,"code":"permission_denied","detail":"Bearer token required","instance":null,"request_id":null,"retryable":false,"retry_after":null,"details":{}}"#
    );

    // 空 parts 与非法 JSON 的固定文案。
    let empty_parts = ErrorResponse::new("validation", "prompt parts must not be empty", false);
    assert_eq!(
        serde_json::to_vec(&empty_parts).expect("serialize"),
        br#"{"type":"https://codeagent/errors/validation","title":"validation","status":400,"code":"validation","detail":"prompt parts must not be empty","instance":null,"request_id":null,"retryable":false,"retry_after":null,"details":{}}"#
    );
    let invalid_json = ErrorResponse::new("validation", "invalid JSON request body", false);
    assert_eq!(
        serde_json::to_vec(&invalid_json).expect("serialize"),
        br#"{"type":"https://codeagent/errors/validation","title":"validation","status":400,"code":"validation","detail":"invalid JSON request body","instance":null,"request_id":null,"retryable":false,"retry_after":null,"details":{}}"#
    );
}

// ---- 端到端：kernel 开启／关闭的公开响应字节一致 ----

async fn start_server(
    directory: &std::path::Path,
    enabled: bool,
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
        AgentKernelStartup {
            enabled,
            facade: false,
        },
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

/// 发送一条原始 HTTP 请求，返回状态码与响应体字节（不做任何解析归一）。
/// 连接未就绪或响应不完整时返回 Err，由就绪轮询重试。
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

fn get(address: SocketAddr, path: &str, auth: bool) -> String {
    let authorization = if auth {
        format!(
            "Authorization: Bearer {AUTH}
"
        )
    } else {
        String::new()
    };
    format!(
        "GET {path} HTTP/1.1
Host: {address}
{authorization}Connection: close
Content-Length: 0

"
    )
}

fn post(address: SocketAddr, path: &str, auth: bool, body: &str) -> String {
    let authorization = if auth {
        format!(
            "Authorization: Bearer {AUTH}
"
        )
    } else {
        String::new()
    };
    format!(
        "POST {path} HTTP/1.1
Host: {address}
{authorization}Content-Type: application/json
Connection: close
Content-Length: {}

{body}",
        body.len()
    )
}

#[tokio::test]
async fn public_http_payloads_are_byte_identical_with_kernel_enabled_and_disabled() {
    let enabled_dir = tempfile::tempdir().expect("tempdir");
    let (enabled_addr, enabled_stop, enabled_server) = start_server(enabled_dir.path(), true).await;
    let disabled_dir = tempfile::tempdir().expect("tempdir");
    let (disabled_addr, disabled_stop, disabled_server) =
        start_server(disabled_dir.path(), false).await;

    // 等待两个服务端就绪（status 路由可应答）。
    for address in [enabled_addr, disabled_addr] {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let probe = http_raw(address, get(address, "/api/v2/session/status", true)).await;
            if matches!(probe, Ok((200, _))) {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "server did not become ready: {probe:?}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    let cases: Vec<(String, u16, Option<Vec<u8>>)> = vec![
        // (请求, 期望状态码, 期望黄金字节；None 表示只比较两侧一致)
        (
            get(enabled_addr, "/api/v2/session/status", true),
            200,
            Some(b"{}".to_vec()),
        ),
        (
            post(enabled_addr, "/api/v2/session/s-parity/abort", true, ""),
            200,
            Some(br#"{"id":"s-parity","status":"idle","aborted":false}"#.to_vec()),
        ),
        (
            post(
                enabled_addr,
                "/api/v2/session/s-parity/prompt_async",
                true,
                "{",
            ),
            400,
            None,
        ),
        (
            post(
                enabled_addr,
                "/api/v2/session/s-parity/prompt_async",
                true,
                r#"{"parts":[]}"#,
            ),
            400,
            None,
        ),
        (
            post(
                enabled_addr,
                "/api/v2/session/s-parity/prompt_async",
                false,
                r#"{"parts":[{"type":"text","text":"hi"}]}"#,
            ),
            401,
            None,
        ),
        (
            post(
                enabled_addr,
                "/api/v2/session/%20bad%20/prompt_async",
                true,
                r#"{"parts":[{"type":"text","text":"hi"}]}"#,
            ),
            400,
            None,
        ),
    ];
    for (request, expected_status, golden) in cases {
        // 同一请求分别打到开启／关闭 kernel 装配的服务端（只替换目标地址）。
        let enabled_request = request.clone();
        let disabled_request =
            request.replace(&enabled_addr.to_string(), &disabled_addr.to_string());
        let (enabled_status, enabled_body) = http_raw(enabled_addr, enabled_request)
            .await
            .expect("enabled response");
        let (disabled_status, disabled_body) = http_raw(disabled_addr, disabled_request)
            .await
            .expect("disabled response");
        assert_eq!(enabled_status, expected_status);
        assert_eq!(disabled_status, expected_status);
        assert_eq!(
            enabled_body, disabled_body,
            "public payload must be byte-identical with kernel enabled/disabled"
        );
        if let Some(golden) = golden {
            assert_eq!(enabled_body, golden);
        }
    }

    enabled_stop.send(()).expect("stop");
    timeout(Duration::from_secs(15), enabled_server)
        .await
        .expect("server timeout")
        .expect("join")
        .expect("serve");
    disabled_stop.send(()).expect("stop");
    timeout(Duration::from_secs(15), disabled_server)
        .await
        .expect("server timeout")
        .expect("join")
        .expect("serve");
}

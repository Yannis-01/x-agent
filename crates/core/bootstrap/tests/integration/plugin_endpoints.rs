//! 插件经 `HttpServerService` 注册的会话与上下文端点：启动真实服务并发送带鉴权的请求。
//!
//! # Brief
//! 启动 Core，按对外 API 设计调用 session 插件与 context 插件的端点：创建、列举、查询会话，读取消息，
//! 查询上下文统计，再删除会话。参数非法返回 400，会话不存在返回 404，错误使用统一的错误信封。
//! 未带 token 的请求被宿主拒绝。

use core_bootstrap::LocalService;
use core_wire::responses::session::{
    MessageWithPartsArrayWithCursor, Session, SessionContextResponse,
};
use serde_json::{Value, json};
use std::{io, net::SocketAddr, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    task::JoinHandle,
    time::timeout,
};

const AUTH: &str = "plugin-endpoint-token";
const DEADLINE: Duration = Duration::from_secs(10);
/// 转录存储只接受 UUID 形状或系统生成的会话 ID。
const SESSION_ID: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
const MISSING_ID: &str = "00000000-0000-4000-8000-000000000000";

/// 启动 Core 并在后台开始服务，返回监听地址与停止句柄。
async fn start(
    directory: &std::path::Path,
) -> (
    SocketAddr,
    tokio::sync::oneshot::Sender<()>,
    JoinHandle<io::Result<()>>,
) {
    let service = LocalService::open(directory, "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        service
            .serve_until(async {
                let _ = stopped.await;
            })
            .await
    });
    (address, stop, server)
}

/// 发送一条 HTTP 请求，返回状态码与 JSON 响应体；`token` 为 `None` 时不带 Authorization。
async fn request(
    address: SocketAddr,
    method: &str,
    path: &str,
    body: Option<Value>,
    token: Option<&str>,
) -> (u16, Value) {
    timeout(DEADLINE, async {
        let mut socket = TcpStream::connect(address).await.unwrap();
        let body = body.map_or_else(String::new, |value| value.to_string());
        let authorization = token.map_or_else(String::new, |token| format!("Authorization: Bearer {token}\r\n"));
        let message = format!(
            "{method} {path} HTTP/1.1\r\nHost: {address}\r\n{authorization}Content-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(message.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        socket.read_to_end(&mut response).await.unwrap();
        let text = String::from_utf8_lossy(&response);
        let (headers, body) = text.split_once("\r\n\r\n").unwrap();
        let status = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
        (status, serde_json::from_str(body).unwrap_or(Value::Null))
    })
    .await
    .unwrap()
}

async fn stop_server(stop: tokio::sync::oneshot::Sender<()>, server: JoinHandle<io::Result<()>>) {
    let _ = stop.send(());
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
}

/// 断言响应体符合错误信封 `{ "error": { "code", "error_code", "message" } }`。
fn assert_error(body: &Value, code: &str, error_code: &str) {
    assert_eq!(body["error"]["code"], code, "{body}");
    assert_eq!(body["error"]["error_code"], error_code, "{body}");
    assert!(body["error"]["message"].is_string(), "{body}");
}

#[tokio::test]
async fn session_and_context_endpoints_follow_the_api_design() {
    let directory = tempfile::tempdir().unwrap();
    let (address, stop, server) = start(directory.path()).await;
    let session = format!("/api/v1/session/{SESSION_ID}");

    let (status, created) = request(
        address,
        "POST",
        "/api/v1/session",
        Some(json!({ "sessionId": SESSION_ID })),
        Some(AUTH),
    )
    .await;
    assert_eq!(status, 200, "{created}");
    assert_eq!(created["id"], SESSION_ID, "{created}");

    let (status, fetched) = request(address, "GET", &session, None, Some(AUTH)).await;
    assert_eq!(status, 200, "{fetched}");
    assert_eq!(fetched["id"], SESSION_ID, "{fetched}");

    let (status, listed) = request(address, "GET", "/api/v1/session", None, Some(AUTH)).await;
    assert_eq!(status, 200, "{listed}");
    assert!(
        listed
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["id"] == SESSION_ID)),
        "{listed}"
    );

    let (status, messages) = request(
        address,
        "GET",
        &format!("{session}/message"),
        None,
        Some(AUTH),
    )
    .await;
    assert_eq!(status, 200, "{messages}");
    assert!(messages.get("data").is_some(), "{messages}");
    assert!(messages.get("cursor").is_some(), "{messages}");

    let (status, context) = request(
        address,
        "GET",
        &format!("{session}/context"),
        None,
        Some(AUTH),
    )
    .await;
    assert_eq!(status, 200, "{context}");
    assert_eq!(context["session_id"], SESSION_ID, "{context}");
    for field in [
        "token_budget",
        "totalTokens",
        "maxTokens",
        "rawMaxTokens",
        "model",
        "percentage",
        "categories",
        "messageBreakdown",
        "apiUsage",
    ] {
        assert!(
            context.get(field).is_some(),
            "context response lacks `{field}`: {context}"
        );
    }

    let (status, deleted) = request(address, "DELETE", &session, None, Some(AUTH)).await;
    assert_eq!(status, 200, "{deleted}");
    assert_eq!(deleted, Value::Bool(true), "{deleted}");

    let (status, gone) = request(address, "GET", &session, None, Some(AUTH)).await;
    assert_eq!(status, 404, "deleted session should be gone: {gone}");
    assert_error(&gone, "not_found", "session.not_found");

    stop_server(stop, server).await;
}

/// `session.status` 的 v1 与 v2 都按 `core-openapi` 契约提供服务，且不能被参数化的会话详情路由遮蔽。
#[tokio::test]
async fn session_status_is_served_on_both_versions() {
    let directory = tempfile::tempdir().unwrap();
    let (address, stop, server) = start(directory.path()).await;

    for prefix in ["/api/v1", "/api/v2"] {
        let path = format!("{prefix}/session/status");
        let (status, body) = request(address, "GET", &path, None, Some(AUTH)).await;
        assert_eq!(status, 200, "{path}: {body}");
        assert!(body.is_object(), "{path}: {body}");
    }

    stop_server(stop, server).await;
}

/// `/context` 的响应必须能按 `core-openapi` 的 `SessionContextResponse` 解码：该结构启用了
/// `deny_unknown_fields`，字段名或嵌套结构有偏差都会解码失败。V1 与 V2 返回同样的结构。
#[tokio::test]
async fn the_context_response_matches_the_core_wire_contract() {
    let directory = tempfile::tempdir().unwrap();
    let (address, stop, server) = start(directory.path()).await;
    let (status, created) = request(
        address,
        "POST",
        "/api/v1/session",
        Some(json!({ "sessionId": SESSION_ID })),
        Some(AUTH),
    )
    .await;
    assert_eq!(status, 200, "{created}");

    for prefix in ["/api/v1", "/api/v2"] {
        let path = format!("{prefix}/session/{SESSION_ID}/context");
        let (status, body) = request(address, "GET", &path, None, Some(AUTH)).await;
        assert_eq!(status, 200, "{path}: {body}");
        let decoded: SessionContextResponse = serde_json::from_value(body.clone())
            .unwrap_or_else(|error| panic!("{path}: {error}\n{body}"));
        assert_eq!(decoded.session_id.as_deref(), Some(SESSION_ID), "{body}");
        assert!(decoded.token_budget.is_some(), "{body}");
        assert!(decoded.total_tokens.is_some(), "{body}");
        assert!(decoded.max_tokens.is_some(), "{body}");
        assert!(decoded.raw_max_tokens.is_some(), "{body}");
        assert!(decoded.model.is_some(), "{body}");
        assert!(decoded.percentage.is_some(), "{body}");
        assert!(decoded.categories.is_some(), "{body}");
        assert!(decoded.memory_files.is_some(), "{body}");
        assert!(decoded.mcp_tools.is_some(), "{body}");
        assert!(decoded.agents.is_some(), "{body}");
        assert!(decoded.skills.is_some(), "{body}");
        assert!(decoded.message_breakdown.is_some(), "{body}");
        assert!(decoded.api_usage.is_some(), "{body}");
    }

    stop_server(stop, server).await;
}

/// 会话端点的响应必须能按 `core-openapi` 的结构解码：创建、列出、查询都是 `Session`，读取消息
/// 是 `MessageWithPartsArrayWithCursor`。这些结构启用了 `deny_unknown_fields`，字段名或嵌套结构
/// 有偏差都会解码失败。
#[tokio::test]
async fn the_session_responses_match_the_core_wire_contract() {
    let directory = tempfile::tempdir().unwrap();
    let (address, stop, server) = start(directory.path()).await;
    let ids = [
        "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0",
        "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f2",
    ];

    for (index, prefix) in ["/api/v1", "/api/v2"].iter().enumerate() {
        let id = ids[index];
        let (status, created) = request(
            address,
            "POST",
            &format!("{prefix}/session"),
            Some(json!({ "sessionId": id })),
            Some(AUTH),
        )
        .await;
        assert_eq!(status, 200, "{prefix} create: {created}");
        let created: Session = serde_json::from_value(created.clone())
            .unwrap_or_else(|error| panic!("{prefix} create: {error}\n{created}"));
        assert_eq!(created.id, id);

        let (status, listed) = request(
            address,
            "GET",
            &format!("{prefix}/session"),
            None,
            Some(AUTH),
        )
        .await;
        assert_eq!(status, 200, "{prefix} list: {listed}");
        let sessions: Vec<Session> = serde_json::from_value(listed.clone())
            .unwrap_or_else(|error| panic!("{prefix} list: {error}\n{listed}"));
        assert!(sessions.iter().any(|session| session.id == id), "{listed}");

        let session_path = format!("{prefix}/session/{id}");
        let (status, fetched) = request(address, "GET", &session_path, None, Some(AUTH)).await;
        assert_eq!(status, 200, "{prefix} get: {fetched}");
        let fetched: Session = serde_json::from_value(fetched.clone())
            .unwrap_or_else(|error| panic!("{prefix} get: {error}\n{fetched}"));
        assert_eq!(fetched.id, id);

        let (status, messages) = request(
            address,
            "GET",
            &format!("{session_path}/message"),
            None,
            Some(AUTH),
        )
        .await;
        assert_eq!(status, 200, "{prefix} messages: {messages}");
        let messages: MessageWithPartsArrayWithCursor = serde_json::from_value(messages.clone())
            .unwrap_or_else(|error| panic!("{prefix} messages: {error}\n{messages}"));
        assert!(messages.data.is_empty(), "{messages:?}");

        let (status, deleted) = request(address, "DELETE", &session_path, None, Some(AUTH)).await;
        assert_eq!(status, 200, "{prefix} delete: {deleted}");
        assert_eq!(deleted, Value::Bool(true), "{deleted}");
    }

    stop_server(stop, server).await;
}

/// 创建会话的请求可以带 `title`：响应里的标题就是它，V1 与 V2 两个路径的处理相同。标题随后
/// 由标题插件写入会话元数据，之后查询到的标题就是它。
#[tokio::test]
async fn creating_a_session_with_a_title_stores_the_title() {
    let directory = tempfile::tempdir().unwrap();
    let (address, stop, server) = start(directory.path()).await;
    let first = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f1";
    let second = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f2";

    for (path, id) in [("/api/v1/session", first), ("/api/v2/session", second)] {
        let (status, created) = request(
            address,
            "POST",
            path,
            Some(json!({ "sessionId": id, "title": "Fix login" })),
            Some(AUTH),
        )
        .await;
        assert_eq!(status, 200, "{created}");
        assert_eq!(created["id"], id, "{created}");
        assert_eq!(created["title"], "Fix login", "{created}");
    }

    let session = format!("/api/v1/session/{first}");
    let mut title = Value::Null;
    for _ in 0..100 {
        let (status, fetched) = request(address, "GET", &session, None, Some(AUTH)).await;
        assert_eq!(status, 200, "{fetched}");
        if fetched["title"] == "Fix login" {
            title = fetched["title"].clone();
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        title, "Fix login",
        "the title is written to the session metadata"
    );

    stop_server(stop, server).await;
}

/// V2 与 V1 提供同一组会话端点：列出、查询、删除会话与读取消息，参数与响应格式相同。
#[tokio::test]
async fn the_v2_paths_serve_the_same_session_endpoints() {
    let directory = tempfile::tempdir().unwrap();
    let (address, stop, server) = start(directory.path()).await;
    let (status, created) = request(
        address,
        "POST",
        "/api/v2/session",
        Some(json!({ "sessionId": SESSION_ID })),
        Some(AUTH),
    )
    .await;
    assert_eq!(status, 200, "{created}");

    // 列出会话：V2 返回刚建立的会话。
    let (status, listed) = request(address, "GET", "/api/v2/session", None, Some(AUTH)).await;
    assert_eq!(status, 200, "{listed}");
    assert!(
        listed
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["id"] == SESSION_ID)),
        "{listed}"
    );

    // 查询单个会话。
    let session = format!("/api/v2/session/{SESSION_ID}");
    let (status, fetched) = request(address, "GET", &session, None, Some(AUTH)).await;
    assert_eq!(status, 200, "{fetched}");
    assert_eq!(fetched["id"], SESSION_ID, "{fetched}");

    // 读取消息：新建会话还没有消息。
    let (status, messages) = request(
        address,
        "GET",
        &format!("/api/v2/session/{SESSION_ID}/message"),
        None,
        Some(AUTH),
    )
    .await;
    assert_eq!(status, 200, "{messages}");
    assert!(
        messages["data"]
            .as_array()
            .is_some_and(|items| items.is_empty()),
        "{messages}"
    );

    // 删除会话，之后不再能查到。
    let (status, deleted) = request(address, "DELETE", &session, None, Some(AUTH)).await;
    assert_eq!(status, 200, "{deleted}");
    assert_eq!(deleted, Value::Bool(true), "{deleted}");
    let (status, gone) = request(address, "GET", &session, None, Some(AUTH)).await;
    assert_eq!(status, 404, "{gone}");
    assert_error(&gone, "not_found", "session.not_found");

    stop_server(stop, server).await;
}

/// 服务重启后，之前建立的会话只存在于磁盘：`/context` 先恢复会话再统计，不能报会话不存在。
#[tokio::test]
async fn context_of_a_session_created_before_a_restart_is_reported() {
    let directory = tempfile::tempdir().unwrap();

    // 第一次运行：建立会话，然后正常停止服务。
    let (address, stop, server) = start(directory.path()).await;
    let (status, created) = request(
        address,
        "POST",
        "/api/v1/session",
        Some(json!({ "sessionId": SESSION_ID })),
        Some(AUTH),
    )
    .await;
    assert_eq!(status, 200, "{created}");
    stop_server(stop, server).await;

    // 重启后：会话只存在于磁盘，`/context` 先恢复它再统计，不能报会话不存在。
    let (address, stop, server) = start(directory.path()).await;
    let (status, context) = request(
        address,
        "GET",
        &format!("/api/v2/session/{SESSION_ID}/context"),
        None,
        Some(AUTH),
    )
    .await;
    assert_eq!(status, 200, "{context}");
    assert_eq!(context["session_id"], SESSION_ID, "{context}");

    stop_server(stop, server).await;
}

/// 服务重启后，之前建立的会话没有加载进当前进程：它仍在会话列表里，也必须能通过接口删除。
#[tokio::test]
async fn session_created_before_a_restart_can_be_deleted() {
    let directory = tempfile::tempdir().unwrap();
    let session = format!("/api/v1/session/{SESSION_ID}");

    // 第一次运行：建立会话，然后正常停止服务。
    let (address, stop, server) = start(directory.path()).await;
    let (status, created) = request(
        address,
        "POST",
        "/api/v1/session",
        Some(json!({ "sessionId": SESSION_ID })),
        Some(AUTH),
    )
    .await;
    assert_eq!(status, 200, "{created}");
    stop_server(stop, server).await;

    // 重启后：会话仍在列表里。
    let (address, stop, server) = start(directory.path()).await;
    let (status, listed) = request(address, "GET", "/api/v1/session", None, Some(AUTH)).await;
    assert_eq!(status, 200, "{listed}");
    assert!(
        listed
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["id"] == SESSION_ID)),
        "{listed}"
    );

    // 删除成功，之后不再能查到，也不再出现在列表里。
    let (status, deleted) = request(address, "DELETE", &session, None, Some(AUTH)).await;
    assert_eq!(status, 200, "{deleted}");
    assert_eq!(deleted, Value::Bool(true), "{deleted}");
    let (status, gone) = request(address, "GET", &session, None, Some(AUTH)).await;
    assert_eq!(status, 404, "{gone}");
    assert_error(&gone, "not_found", "session.not_found");
    let (status, listed) = request(address, "GET", "/api/v1/session", None, Some(AUTH)).await;
    assert_eq!(status, 200, "{listed}");
    assert!(
        listed
            .as_array()
            .is_some_and(|items| items.iter().all(|item| item["id"] != SESSION_ID)),
        "{listed}"
    );

    stop_server(stop, server).await;
}

#[tokio::test]
async fn plugin_endpoints_report_invalid_input_and_missing_sessions() {
    let directory = tempfile::tempdir().unwrap();
    let (address, stop, server) = start(directory.path()).await;

    let (status, body) = request(
        address,
        "GET",
        "/api/v1/session/not-a-session-id",
        None,
        Some(AUTH),
    )
    .await;
    assert_eq!(status, 400, "{body}");
    assert_error(&body, "invalid_request", "session.invalid_request");

    let (status, body) = request(
        address,
        "GET",
        &format!("/api/v1/session/{MISSING_ID}/context"),
        None,
        Some(AUTH),
    )
    .await;
    assert_eq!(status, 404, "{body}");
    assert_error(&body, "not_found", "session.not_found");

    // 会话 ID 格式不对是参数错误，与会话端点一致。
    for prefix in ["/api/v1", "/api/v2"] {
        let (status, body) = request(
            address,
            "GET",
            &format!("{prefix}/session/not-a-session-id/context"),
            None,
            Some(AUTH),
        )
        .await;
        assert_eq!(status, 400, "{prefix}: {body}");
        assert_error(&body, "invalid_request", "session.invalid_request");
    }

    stop_server(stop, server).await;
}

#[tokio::test]
async fn plugin_endpoints_reject_requests_without_a_token() {
    let directory = tempfile::tempdir().unwrap();
    let (address, stop, server) = start(directory.path()).await;

    let (status, _) = request(address, "GET", "/api/v1/session", None, None).await;
    assert_eq!(status, 401);

    stop_server(stop, server).await;
}

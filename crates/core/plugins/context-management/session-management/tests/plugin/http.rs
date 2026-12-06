//! `session` 插件经 `HttpServerService` 注册的 HTTP 端点，按对外 API 设计验证：
//! 有 HTTP 服务时注册，路径、响应字段、状态码与错误信封符合设计；没有 HTTP 服务时插件照常发布服务。
//!
//! 假 HTTP 服务不监听端口，只保存插件注册的 Router；测试直接向 Router 发请求。
//! 挂载的是真实插件栈与真实转录存储，会话 ID 必须是转录存储接受的 UUID 形状。

use super::codeagent_session::mount_all_with_http;
use super::support;
use codeagent_plugin_session_management::ContextServiceSnapshot;
use agent_plugin_http::Method;
use axum::{body::Body, extract::Request};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;

/// 转录存储只接受 UUID 形状或系统生成的会话 ID。
const SESSION_ID: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";

const LIST: (Method, &str) = (Method::GET, "/api/v1/session");
const CREATE: (Method, &str) = (Method::POST, "/api/v1/session");
const GET: (Method, &str) = (Method::GET, "/api/v1/session/{session_id}");
const DELETE: (Method, &str) = (Method::DELETE, "/api/v1/session/{session_id}");
const MESSAGES: (Method, &str) = (Method::GET, "/api/v1/session/{session_id}/message");
const UPDATE: (Method, &str) = (Method::PATCH, "/api/v1/session/{session_id}");

/// session 插件按设计注册的端点数。
const SESSION_ROUTES: usize = 6;

/// 向某个已注册的 Router 发请求，返回状态码与 JSON 响应体。
async fn call(
    routes: &support::http::RecordedRoutes,
    route: (Method, &str),
    path: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let router = routes
        .router(route.0.clone(), route.1)
        .unwrap_or_else(|| panic!("route {route:?} was not registered"));
    let mut request = Request::builder().method(route.0).uri(path);
    let request = match body {
        Some(json) => request
            .header("content-type", "application/json")
            .body(Body::from(json.to_string()))
            .unwrap(),
        None => request.body(Body::empty()).unwrap(),
    };
    let response = router.oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    // 非法的 JSON 响应体（例如提取器的拒绝文本）原样带出，便于定位失败原因。
    let value = serde_json::from_slice(&bytes).unwrap_or_else(|_| {
        Value::String(format!("<non-JSON body: {}>", String::from_utf8_lossy(&bytes)))
    });
    (status, value)
}

/// 挂载真实插件栈和记录路由的假 HTTP 服务；返回的临时目录须由调用方持有到测试结束。
async fn mount() -> (tempfile::TempDir, support::http::RecordedRoutes) {
    let dir = tempfile::tempdir().unwrap();
    let routes = support::http::RecordedRoutes::default();
    let (_runtime, _fibers, _seen) =
        mount_all_with_http(dir.path(), support::test_config(dir.path()), Some(routes.clone())).await;
    assert!(
        support::http::wait_for_routes(&routes, SESSION_ROUTES).await,
        "session plugin did not register its {SESSION_ROUTES} endpoints"
    );
    (dir, routes)
}

#[tokio::test]
async fn session_plugin_registers_exactly_the_designed_endpoints() {
    let (_dir, routes) = mount().await;
    for route in [LIST, CREATE, GET, DELETE, MESSAGES, UPDATE] {
        assert!(
            routes.router(route.0.clone(), route.1).is_some(),
            "{route:?} was not registered"
        );
    }
    assert_eq!(routes.len(), SESSION_ROUTES, "unexpected extra endpoints");
}

#[tokio::test]
async fn create_and_get_return_the_session_response_shape() {
    let (_dir, routes) = mount().await;
    let (status, created) = call(
        &routes,
        CREATE,
        "/api/v1/session",
        Some(serde_json::json!({ "sessionId": SESSION_ID })),
    )
    .await;
    assert_eq!(status, 200, "create was rejected: {created}");
    for field in ["id", "directory", "projectID", "time", "title", "tag", "metadata"] {
        assert!(created.get(field).is_some(), "created session lacks `{field}`: {created}");
    }
    assert_eq!(created["id"], SESSION_ID, "{created}");

    let (status, fetched) = call(&routes, GET, &format!("/api/v1/session/{SESSION_ID}"), None).await;
    assert_eq!(status, 200, "{fetched}");
    assert_eq!(fetched["id"], SESSION_ID, "{fetched}");

    let (status, listed) = call(&routes, LIST, "/api/v1/session", None).await;
    assert_eq!(status, 200, "{listed}");
    assert!(
        listed.as_array().is_some_and(|items| items.iter().any(|item| item["id"] == SESSION_ID)),
        "{listed}"
    );
}

#[tokio::test]
async fn list_rejects_an_unknown_scope_as_invalid_request() {
    let (_dir, routes) = mount().await;
    let (status, body) = call(&routes, LIST, "/api/v1/session?scope=everywhere", None).await;
    assert_eq!(status, 400, "{body}");
    assert_error(&body, "invalid_request", "session.invalid_request");
}

#[tokio::test]
async fn messages_of_a_new_session_is_an_empty_list() {
    let (_dir, routes) = mount().await;
    call(&routes, CREATE, "/api/v1/session", Some(serde_json::json!({ "sessionId": SESSION_ID })))
        .await;
    let (status, messages) = call(&routes, MESSAGES, &format!("/api/v1/session/{SESSION_ID}/message"), None).await;
    assert_eq!(status, 200, "{messages}");
    assert_eq!(messages, Value::Array(Vec::new()), "{messages}");
}

#[tokio::test]
async fn unknown_session_is_404_with_the_error_envelope() {
    let (_dir, routes) = mount().await;
    let missing = "00000000-0000-4000-8000-000000000000";
    for (route, suffix) in [
        (GET, ""),
        (MESSAGES, "/message"),
        (DELETE, ""),
    ] {
        let (status, body) = call(&routes, route.clone(), &format!("/api/v1/session/{missing}{suffix}"), None).await;
        assert_eq!(status, 404, "{route:?}: {body}");
        assert_error(&body, "not_found", "session.not_found");
    }
}

#[tokio::test]
async fn malformed_session_id_is_400_not_500() {
    let (_dir, routes) = mount().await;
    let (status, body) = call(&routes, GET, "/api/v1/session/not-a-session-id", None).await;
    assert_eq!(status, 400, "{body}");
    assert_error(&body, "invalid_request", "session.invalid_request");
}

#[tokio::test]
async fn delete_removes_the_session() {
    let (_dir, routes) = mount().await;
    call(&routes, CREATE, "/api/v1/session", Some(serde_json::json!({ "sessionId": SESSION_ID })))
        .await;
    let path = format!("/api/v1/session/{SESSION_ID}");
    let (status, body) = call(&routes, DELETE, &path, None).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body, Value::Bool(true), "delete should confirm with `true`: {body}");

    let (status, body) = call(&routes, GET, &path, None).await;
    assert_eq!(status, 404, "deleted session should be gone: {body}");

    let (status, body) = call(&routes, DELETE, &path, None).await;
    assert_eq!(status, 404, "deleting twice should report not found: {body}");
}

#[tokio::test]
async fn update_without_fields_returns_the_current_session() {
    let (_dir, routes) = mount().await;
    call(
        &routes,
        CREATE,
        "/api/v1/session",
        Some(serde_json::json!({ "sessionId": SESSION_ID })),
    )
    .await;
    let (status, body) = call(
        &routes,
        UPDATE,
        &format!("/api/v1/session/{SESSION_ID}"),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["id"], SESSION_ID, "{body}");
}

#[tokio::test]
async fn update_of_an_unknown_session_is_404() {
    let (_dir, routes) = mount().await;
    let missing = "00000000-0000-4000-8000-000000000000";
    let (status, body) = call(
        &routes,
        UPDATE,
        &format!("/api/v1/session/{missing}"),
        Some(serde_json::json!({ "permission_mode": "default" })),
    )
    .await;
    assert_eq!(status, 404, "{body}");
    assert_error(&body, "not_found", "session.not_found");
}

#[tokio::test]
async fn update_rejects_fields_the_session_module_does_not_write() {
    let (_dir, routes) = mount().await;
    call(
        &routes,
        CREATE,
        "/api/v1/session",
        Some(serde_json::json!({ "sessionId": SESSION_ID })),
    )
    .await;
    for body in [
        serde_json::json!({ "title": "renamed" }),
        serde_json::json!({ "unknownField": 1 }),
        serde_json::json!({ "permission_mode": 1 }),
    ] {
        let (status, response) = call(
            &routes,
            UPDATE,
            &format!("/api/v1/session/{SESSION_ID}"),
            Some(body.clone()),
        )
        .await;
        assert_eq!(status, 400, "{body}: {response}");
        assert_error(&response, "invalid_request", "session.invalid_request");
    }
}

/// 没有订阅方处理权限模式时不能返回成功：调用方会把空的模式当成已切换。
#[tokio::test]
async fn update_fails_when_no_plugin_handles_the_permission_mode() {
    let (_dir, routes) = mount().await;
    call(
        &routes,
        CREATE,
        "/api/v1/session",
        Some(serde_json::json!({ "sessionId": SESSION_ID })),
    )
    .await;
    let (status, body) = call(
        &routes,
        UPDATE,
        &format!("/api/v1/session/{SESSION_ID}"),
        Some(serde_json::json!({ "permission_mode": "acceptEdits" })),
    )
    .await;
    assert_eq!(status, 400, "{body}");
    assert_error(&body, "invalid_request", "session.invalid_request");
}

/// 断言响应体符合错误信封 `{ "error": { "code", "error_code", "message" } }`。
fn assert_error(body: &Value, code: &str, error_code: &str) {
    assert_eq!(body["error"]["code"], code, "{body}");
    assert_eq!(body["error"]["error_code"], error_code, "{body}");
    assert!(body["error"]["message"].is_string(), "{body}");
}

#[tokio::test]
async fn session_plugin_publishes_its_service_without_http() {
    let dir = tempfile::tempdir().unwrap();
    let (runtime, _fibers, _seen) =
        mount_all_with_http(dir.path(), support::test_config(dir.path()), None).await;
    runtime
        .context()
        .service_snapshot::<context_management_contracts::session::service::SessionService>()
        .expect("SessionService should be published without an HTTP service");
}

/// 断言响应体符合错误信封 `{ "error": { "code", "error_code", "message" } }`。
fn assert_error(body: &Value, code: &str, error_code: &str) {
    assert_eq!(body["error"]["code"], code, "{body}");
    assert_eq!(body["error"]["error_code"], error_code, "{body}");
    assert!(body["error"]["message"].is_string(), "{body}");
}

#[tokio::test]
async fn session_plugin_publishes_its_service_without_http() {
    let dir = tempfile::tempdir().unwrap();
    let (runtime, _fibers, _seen) =
        mount_all_with_http(dir.path(), support::test_config(dir.path()), None).await;
    runtime
        .context()
        .service_snapshot::<context_management_contracts::session::service::SessionService>()
        .expect("SessionService should be published without an HTTP service");
}

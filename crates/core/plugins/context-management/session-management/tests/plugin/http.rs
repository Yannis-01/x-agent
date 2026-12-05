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
use context_management_contracts::session::service::SessionDeletedEvent;
use context_management_contracts::session::session::SessionDeletedPayload;
use cordis_plugin_sdk::{
    FiberState, Listener, ListenerOptions, Plugin, PluginRunContext, PreparedPlugin,
};
use core_contracts::SessionId;
use http_body_util::BodyExt;
use serde_json::Value;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

/// 转录存储只接受 UUID 形状的会话 ID。
const SESSION_ID: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";

const LIST: (Method, &str) = (Method::GET, "/api/v1/session");
const CREATE: (Method, &str) = (Method::POST, "/api/v1/session");
const GET: (Method, &str) = (Method::GET, "/api/v1/session/{session_id}");
const DELETE: (Method, &str) = (Method::DELETE, "/api/v1/session/{session_id}");
const MESSAGES: (Method, &str) = (Method::GET, "/api/v1/session/{session_id}/message");

/// session 插件按设计注册的端点数。
const SESSION_ROUTES: usize = 5;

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
    for route in [LIST, CREATE, GET, DELETE, MESSAGES] {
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
async fn messages_of_a_reclaimed_session_are_restored_from_the_transcript() {
    let dir = tempfile::tempdir().unwrap();
    let routes = support::http::RecordedRoutes::default();
    // 保留运行时：用例要经会话服务写入消息，再让会话离开内存。
    let (runtime, _fibers, _seen) = mount_all_with_http(
        dir.path(),
        support::test_config(dir.path()),
        Some(routes.clone()),
    )
    .await;
    assert!(
        support::http::wait_for_routes(&routes, SESSION_ROUTES).await,
        "session plugin did not register its {SESSION_ROUTES} endpoints"
    );
    let sessions = runtime
        .context()
        .service_snapshot::<context_management_contracts::session::service::SessionService>()
        .unwrap();
    let id = core_contracts::SessionId::from(SESSION_ID);
    call(
        &routes,
        CREATE,
        "/api/v1/session",
        Some(serde_json::json!({ "sessionId": SESSION_ID })),
    )
    .await;
    sessions
        .api
        .append_message(&id, support::user_message("m1", "earlier"), None)
        .await
        .unwrap();
    // 会话关闭后离开内存，转录保留。
    sessions.api.close_session(&id).await.unwrap();

    let (status, messages) = call(
        &routes,
        MESSAGES,
        &format!("/api/v1/session/{SESSION_ID}/message"),
        None,
    )
    .await;
    assert_eq!(status, 200, "{messages}");
    assert_eq!(messages.as_array().map(Vec::len), Some(1), "{messages}");
    assert_eq!(messages[0]["id"], "m1", "{messages}");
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

/// 删除成功后发布 `session/next/deleted`，并在删除返回前等到订阅方执行完成：删除接口返回时，
/// 订阅方已经见过这个会话被删除。
#[tokio::test]
async fn delete_publishes_session_deleted_and_waits_for_its_subscribers() {
    let dir = tempfile::tempdir().unwrap();
    let routes = support::http::RecordedRoutes::default();
    let (runtime, _fibers, _seen) = mount_all_with_http(
        dir.path(),
        support::test_config(dir.path()),
        Some(routes.clone()),
    )
    .await;
    assert!(
        support::http::wait_for_routes(&routes, SESSION_ROUTES).await,
        "session plugin did not register its {SESSION_ROUTES} endpoints"
    );
    call(
        &routes,
        CREATE,
        "/api/v1/session",
        Some(serde_json::json!({ "sessionId": SESSION_ID })),
    )
    .await;

    // 订阅方记录下来删除事件；它在删除请求返回之前必须已经执行完成。
    let deleted = Arc::new(Mutex::new(Vec::new()));
    let recorder = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                DeleteRecorder {
                    seen: Arc::clone(&deleted),
                },
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        recorder.settle().await.unwrap().state,
        FiberState::Active,
        "the delete recorder did not start"
    );

    let (status, body) = call(
        &routes,
        DELETE,
        &format!("/api/v1/session/{SESSION_ID}"),
        None,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        deleted.lock().unwrap().as_slice(),
        [SessionId::from(SESSION_ID)],
        "delete must not return before its subscribers ran"
    );
}

/// 订阅 `session/next/deleted` 的探针插件：记下被删除的会话。
struct DeleteRecorder {
    seen: Arc<Mutex<Vec<SessionId>>>,
}

impl Plugin for DeleteRecorder {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        "test.session-delete-recorder"
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        _input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let seen = Arc::clone(&self.seen);
        ctx.on(
            Listener::<SessionDeletedEvent>::new(
                move |_ctx, payload: SessionDeletedPayload| {
                    let seen = Arc::clone(&seen);
                    async move {
                        seen.lock().unwrap().push(payload.session_id);
                        Ok(())
                    }
                },
            )
            .options(ListenerOptions::global()),
        )
        .map_err(std::io::Error::other)?;
        Ok(())
    }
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

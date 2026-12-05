//! `session` 插件经 `HttpServerService` 注册的 HTTP 端点，按对外 API 设计验证：
//! 有 HTTP 服务时注册，路径、响应字段、状态码与错误信封符合设计；没有 HTTP 服务时插件照常发布服务。
//!
//! 假 HTTP 服务不监听端口，只保存插件注册的 Router；测试直接向 Router 发请求。
//! 挂载的是真实插件栈与真实转录存储，会话由会话服务直接创建（创建端点已移到
//! `session-controller`）。

use super::codeagent_session::mount_all_with_http;
use super::support;
use agent_plugin_http::Method;
use axum::{body::Body, extract::Request};
use codeagent_plugin_session_management::ContextServiceSnapshot;
use context_management_contracts::session::service::{SessionDeletedEvent, SessionService};
use context_management_contracts::session::session::{CreateSessionParams, SessionDeletedPayload};
use cordis_plugin_sdk::{
    FiberState, Listener, ListenerOptions, Plugin, PluginRunContext, PreparedPlugin, Runtime,
};
use core_contracts::SessionId;
use http_body_util::BodyExt;
use serde_json::Value;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

/// 转录存储只接受 UUID 形状的会话 ID。
const SESSION_ID: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";

const GET: (Method, &str) = (Method::GET, "/api/v1/session/{session_id}");

/// session 插件按设计注册的端点数：列出、查询、删除、读取消息，各一份 v1 与 v2。
const SESSION_ROUTES: usize = 4;
const ROUTES: [(Method, &str); 4] = [
    (Method::GET, "/api/v1/session"),
    GET,
    (Method::DELETE, "/api/v1/session/{session_id}"),
    (Method::GET, "/api/v1/session/{session_id}/message"),
];

const LIST: (Method, &str) = (Method::GET, "/api/v1/session");
const DELETE: (Method, &str) = (Method::DELETE, "/api/v1/session/{session_id}");
const MESSAGES: (Method, &str) = (Method::GET, "/api/v1/session/{session_id}/message");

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
        Value::String(format!(
            "<non-JSON body: {}>",
            String::from_utf8_lossy(&bytes)
        ))
    });
    (status, value)
}

/// 挂载真实插件栈和记录路由的假 HTTP 服务；返回的临时目录须由调用方持有到测试结束。
async fn mount() -> (tempfile::TempDir, support::http::RecordedRoutes, Runtime) {
    let dir = tempfile::tempdir().unwrap();
    let routes = support::http::RecordedRoutes::default();
    let (runtime, _fibers, _seen) = mount_all_with_http(
        dir.path(),
        support::test_config(dir.path()),
        Some(routes.clone()),
    )
    .await;
    assert!(
        support::http::wait_for_routes(&routes, SESSION_ROUTES * 2).await,
        "session plugin did not register its {SESSION_ROUTES} endpoints twice"
    );
    (dir, routes, runtime)
}

/// 直接用会话服务建一个会话：创建端点已移到 `session-controller`，不再由这个插件注册。
async fn create_session(runtime: &Runtime) -> SessionId {
    runtime
        .context()
        .service_snapshot::<SessionService>()
        .expect("SessionService should be published")
        .api
        .create_session(CreateSessionParams::default())
        .await
        .expect("the session should be created")
        .context
        .session_id
}

#[tokio::test]
async fn session_plugin_registers_exactly_the_designed_endpoints() {
    let (_dir, routes, _runtime) = mount().await;
    for route in ROUTES {
        assert!(
            routes.router(route.0.clone(), route.1).is_some(),
            "{route:?} was not registered"
        );
    }
    assert_eq!(
        routes.len(),
        SESSION_ROUTES * 2,
        "unexpected extra endpoints (v1 and v2 each register {SESSION_ROUTES})"
    );
}

#[tokio::test]
async fn get_and_list_return_the_session_response_shape() {
    let (_dir, routes, runtime) = mount().await;
    let id = create_session(&runtime).await;

    let (status, fetched) = call(&routes, GET, &format!("/api/v1/session/{id}"), None).await;
    assert_eq!(status, 200, "{fetched}");
    for field in [
        "id",
        "slug",
        "directory",
        "projectID",
        "version",
        "time",
        "title",
    ] {
        assert!(
            fetched.get(field).is_some(),
            "fetched session lacks `{field}`: {fetched}"
        );
    }
    assert_eq!(fetched["id"], id.as_str(), "{fetched}");

    let (status, listed) = call(&routes, LIST, "/api/v1/session", None).await;
    assert_eq!(status, 200, "{listed}");
    assert!(
        listed
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["id"] == id.as_str())),
        "{listed}"
    );
}

#[tokio::test]
async fn list_rejects_an_unknown_scope_as_invalid_request() {
    let (_dir, routes, _runtime) = mount().await;
    let (status, body) = call(&routes, LIST, "/api/v1/session?scope=everywhere", None).await;
    assert_eq!(status, 400, "{body}");
    assert_error(&body, "invalid_request", "session.invalid_request");
}

#[tokio::test]
async fn messages_of_a_new_session_is_an_empty_list() {
    let (_dir, routes, runtime) = mount().await;
    let id = create_session(&runtime).await;
    let (status, messages) = call(
        &routes,
        MESSAGES,
        &format!("/api/v1/session/{id}/message"),
        None,
    )
    .await;
    assert_eq!(status, 200, "{messages}");
    assert_eq!(messages["data"], Value::Array(Vec::new()), "{messages}");
    assert!(messages.get("cursor").is_some(), "{messages}");
}

#[tokio::test]
async fn unknown_session_is_404_with_the_error_envelope() {
    let (_dir, routes, _runtime) = mount().await;
    let missing = "00000000-0000-4000-8000-000000000000";
    for (route, suffix) in [(GET, ""), (MESSAGES, "/message"), (DELETE, "")] {
        let (status, body) = call(
            &routes,
            route.clone(),
            &format!("/api/v1/session/{missing}{suffix}"),
            None,
        )
        .await;
        assert_eq!(status, 404, "{route:?}: {body}");
        assert_error(&body, "not_found", "session.not_found");
    }
}

#[tokio::test]
async fn messages_of_a_reclaimed_session_are_restored_from_the_transcript() {
    let (_dir, routes, runtime) = mount().await;
    let sessions = runtime
        .context()
        .service_snapshot::<SessionService>()
        .unwrap();
    let id = create_session(&runtime).await;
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
        &format!("/api/v1/session/{id}/message"),
        None,
    )
    .await;
    assert_eq!(status, 200, "{messages}");
    assert_eq!(
        messages["data"].as_array().map(Vec::len),
        Some(1),
        "{messages}"
    );
    assert_eq!(messages["data"][0]["info"]["id"], "m1", "{messages}");
}

#[tokio::test]
async fn malformed_session_id_is_400_not_500() {
    let (_dir, routes, _runtime) = mount().await;
    let (status, body) = call(&routes, GET, "/api/v1/session/not-a-session-id", None).await;
    assert_eq!(status, 400, "{body}");
    assert_error(&body, "invalid_request", "session.invalid_request");
}

#[tokio::test]
async fn delete_removes_the_session() {
    let (_dir, routes, runtime) = mount().await;
    let id = create_session(&runtime).await;
    let path = format!("/api/v1/session/{id}");
    let (status, body) = call(&routes, DELETE, &path, None).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body,
        Value::Bool(true),
        "delete should confirm with `true`: {body}"
    );

    let (status, body) = call(&routes, GET, &path, None).await;
    assert_eq!(status, 404, "deleted session should be gone: {body}");

    let (status, body) = call(&routes, DELETE, &path, None).await;
    assert_eq!(
        status, 404,
        "deleting twice should report not found: {body}"
    );
}

/// 删除成功后发布 `session/next/deleted`，并在删除返回前等到订阅方执行完成：删除接口返回时，
/// 订阅方已经见过这个会话被删除。
#[tokio::test]
async fn delete_publishes_session_deleted_and_waits_for_its_subscribers() {
    let (_dir, routes, runtime) = mount().await;
    let id = create_session(&runtime).await;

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

    let (status, body) = call(&routes, DELETE, &format!("/api/v1/session/{id}"), None).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        deleted.lock().unwrap().as_slice(),
        [id],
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
        ctx.on(Listener::<SessionDeletedEvent>::new(
            move |_ctx, payload: SessionDeletedPayload| {
                let seen = Arc::clone(&seen);
                async move {
                    seen.lock().unwrap().push(payload.session_id);
                    Ok(())
                }
            },
        )
        .options(ListenerOptions::global()))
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
        .service_snapshot::<SessionService>()
        .expect("SessionService should be published without an HTTP service");
}

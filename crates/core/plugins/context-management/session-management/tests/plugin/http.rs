//! `session` 插件经 `HttpServerService` 注册的 HTTP 端点，按对外 API 设计验证：
//! 有 HTTP 服务时注册，路径、响应字段、状态码与错误信封符合设计；没有 HTTP 服务时插件照常发布服务。
//! 删除会话的端点同样由 `session` 插件注册；删除前的编排（等待在途的标题生成）由
//! `session-archive` 提供，同栈挂载时一并验证。
//!
//! 假 HTTP 服务不监听端口，只保存插件注册的 Router；测试直接向 Router 发请求。
//! 挂载的是真实插件栈与真实转录存储，会话由会话服务直接创建（创建端点已移到
//! `session-controller`）。

use super::codeagent_session::mount_all_with_http;
use super::support;
use super::support::http::call;
use agent_plugin_http::Method;
use codeagent_plugin_session_management::ContextServiceSnapshot;
use context_management_contracts::session::service::{
    SessionDeletedEvent, SessionInfoGetEvent, SessionService, SessionStateRestoredEvent,
};
use context_management_contracts::session::session::{
    CreateSessionParams, SessionDeletedPayload, SessionStateRestoredPayload,
};
use context_management_contracts::{EventEnvelope, SessionEventEnvelope};
use cordis_plugin_sdk::{
    FiberState, Listener, ListenerOptions, Plugin, PluginRunContext, PreparedPlugin, Runtime,
};
use core_contracts::SessionId;
use serde_json::Value;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};

const GET: (Method, &str) = (Method::GET, "/api/v1/session/{session_id}");

/// session 插件按设计注册的端点数：列出、查询、读取消息、删除，各一份 v1 与 v2。
const SESSION_ROUTES: usize = 5_usize;
const ROUTES: [(Method, &str); 5_usize] = [
    (Method::GET, "/api/v1/session"),
    GET,
    (Method::GET, "/api/v1/session/{session_id}/message"),
    (Method::DELETE, "/api/v1/session/{session_id}"),
    (Method::POST, "/api/v1/session/{session_id}/activate"),
];

const LIST: (Method, &str) = (Method::GET, "/api/v1/session");
const DELETE: (Method, &str) = (Method::DELETE, "/api/v1/session/{session_id}");
const MESSAGES: (Method, &str) = (Method::GET, "/api/v1/session/{session_id}/message");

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
        support::http::wait_for_routes(&routes, SESSION_ROUTES * 2_usize).await,
        "the session plugin did not register its endpoints twice"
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
        SESSION_ROUTES * 2_usize,
        "unexpected extra endpoints (v1 and v2 each register {SESSION_ROUTES} session routes)"
    );
}

/// 删除会话的端点由 `session` 插件注册：v1 与 v2 都已注册，并且返回会话已删除。
#[tokio::test]
async fn the_delete_endpoint_is_served_on_both_versions() {
    let (_dir, routes, runtime) = mount().await;
    let id = create_session(&runtime).await;
    for (method, path) in [
        (Method::DELETE, "/api/v1/session/{session_id}"),
        (Method::DELETE, "/api/v2/session/{session_id}"),
    ] {
        assert!(
            routes.router(method, path).is_some(),
            "{path} was not registered by the session plugin"
        );
    }
    let (status, body) = call(
        &routes,
        (Method::DELETE, "/api/v2/session/{session_id}"),
        &format!("/api/v2/session/{id}"),
        None,
    )
    .await;
    assert_eq!(status, 200_u16, "{body}");
    assert_eq!(body, Value::Bool(true), "{body}");
}

#[tokio::test]
async fn list_takes_numeric_params_as_numbers_and_rejects_negative_ones() {
    let (_dir, routes, _runtime) = mount().await;
    // 契约把这些参数声明成 JSON number：小数被接受，并按整数毫秒 / 条数处理。
    let (status, listed) = call(
        &routes,
        LIST,
        "/api/v1/session?start=1.5&end=2.5&limit=1.5",
        None,
    )
    .await;
    assert_eq!(status, 200_u16, "{listed}");
    for query in ["offset=-1", "start=-1", "limit=-2.5", "end=-0.5"] {
        let (status, body) = call(&routes, LIST, &format!("/api/v1/session?{query}"), None).await;
        assert_eq!(status, 400_u16, "{query}: {body}");
        assert_error(&body, "invalid_request", "session.invalid_request");
    }
}

/// `excludeCurrentSession` 剔除当前会话，但不缩短本页：`limit` 之外多取一条，剔除后再截断。
#[tokio::test]
async fn list_excludes_the_current_session_without_shortening_the_page() {
    let (_dir, routes, runtime) = mount().await;
    let mut created = Vec::new();
    for _ in 0..2_usize {
        let id = create_session(&runtime).await;
        // 打开一次详情，让会话的 init 落盘：列表只扫描已落盘的转录。
        let (status, body) = call(&routes, GET, &format!("/api/v1/session/{id}"), None).await;
        assert_eq!(status, 200_u16, "{body}");
        created.push(id);
    }
    // 先看不剔除的列表，确定排序里的第一条，再把它设成当前会话。
    let (status, listed) = call(&routes, LIST, "/api/v1/session", None).await;
    assert_eq!(status, 200_u16, "{listed}");
    let items = listed.as_array().cloned().unwrap_or_default();
    assert_eq!(items.len(), 2_usize, "{listed}");
    let current = items[0]["id"].as_str().unwrap().to_owned();
    let (status, body) = call(
        &routes,
        (Method::POST, "/api/v1/session/{session_id}/activate"),
        &format!("/api/v1/session/{current}/activate"),
        None,
    )
    .await;
    assert_eq!(status, 200_u16, "{body}");

    let (status, listed) = call(
        &routes,
        LIST,
        "/api/v1/session?excludeCurrentSession=true&limit=1",
        None,
    )
    .await;
    assert_eq!(status, 200_u16, "{listed}");
    let items = listed.as_array().cloned().unwrap_or_default();
    assert_eq!(
        items.len(),
        1_usize,
        "the page must stay full after dropping the current session: {listed}"
    );
    assert_ne!(
        items[0]["id"].as_str(),
        Some(current.as_str()),
        "the current session must be dropped: {listed}"
    );
}

#[tokio::test]
async fn get_and_list_return_the_session_response_shape() {
    let (_dir, routes, runtime) = mount().await;
    let id = create_session(&runtime).await;

    let (status, fetched) = call(&routes, GET, &format!("/api/v1/session/{id}"), None).await;
    assert_eq!(status, 200_u16, "{fetched}");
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
    assert_eq!(status, 200_u16, "{listed}");
    assert!(
        listed
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["id"] == id.as_str())),
        "{listed}"
    );
}

/// `session.get` 返回前派发 `post/session/get`：订阅方写入的字段出现在响应里。
#[tokio::test]
async fn get_dispatches_the_session_info_get_waterfall() {
    let (_dir, routes, runtime) = mount().await;
    let id = create_session(&runtime).await;
    let _recorder = runtime
        .context()
        .spawn(PreparedPlugin::prepare(SessionInfoGetRecorder, ()).unwrap())
        .await
        .unwrap();

    let (status, fetched) = call(&routes, GET, &format!("/api/v1/session/{id}"), None).await;
    assert_eq!(status, 200_u16, "{fetched}");
    assert_eq!(
        fetched["waterfallProbe"],
        Value::Bool(true),
        "the waterfall subscriber's field should reach the response: {fetched}"
    );
    // 原有字段不受影响。
    assert_eq!(fetched["id"], id.as_str(), "{fetched}");
}

/// 订阅 `post/session/get` 的探针插件：往响应体里写一个只有订阅方才知道的字段。
struct SessionInfoGetRecorder;

impl Plugin for SessionInfoGetRecorder {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        "test.session-info-get-recorder"
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        _input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        ctx.on(
            Listener::<SessionInfoGetEvent>::around(|_, body: Value, next| {
                Box::pin(async move {
                    let mut body = body;
                    body["waterfallProbe"] = Value::Bool(true);
                    next.run(body).await
                })
            })
            .options(ListenerOptions::global()),
        )
        .map_err(std::io::Error::other)?;
        Ok(())
    }
}

#[tokio::test]
async fn list_rejects_an_unknown_scope_as_invalid_request() {
    let (_dir, routes, _runtime) = mount().await;
    let (status, body) = call(&routes, LIST, "/api/v1/session?scope=everywhere", None).await;
    assert_eq!(status, 400_u16, "{body}");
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
    assert_eq!(status, 200_u16, "{messages}");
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
    sessions.api.close_session(&id, None).await.unwrap();

    let (status, messages) = call(
        &routes,
        MESSAGES,
        &format!("/api/v1/session/{id}/message"),
        None,
    )
    .await;
    assert_eq!(status, 200_u16, "{messages}");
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
    for route in [GET, DELETE] {
        let (status, body) = call(
            &routes,
            route.clone(),
            "/api/v1/session/not-a-session-id",
            None,
        )
        .await;
        assert_eq!(status, 400_u16, "{route:?}: {body}");
        assert_error(&body, "invalid_request", "session.invalid_request");
    }
}

#[tokio::test]
async fn delete_removes_the_session() {
    let (_dir, routes, runtime) = mount().await;
    let id = create_session(&runtime).await;
    let path = format!("/api/v1/session/{id}");
    let (status, body) = call(&routes, DELETE, &path, None).await;
    assert_eq!(status, 200_u16, "{body}");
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

/// 删除成功后发布 `session-management/session/next/deleted`，并在删除返回前等到订阅方执行完成：删除接口返回时，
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
    assert_eq!(status, 200_u16, "{body}");
    assert_eq!(
        deleted.lock().unwrap().as_slice(),
        [id],
        "delete must not return before its subscribers ran"
    );
}

/// 订阅 `session-management/session/next/deleted` 的探针插件：记下被删除的会话。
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
            move |_ctx, envelope: EventEnvelope<SessionDeletedPayload>| {
                let seen = Arc::clone(&seen);
                async move {
                    seen.lock().unwrap().push(envelope.session_id());
                    Ok(())
                }
            },
        )
        .options(ListenerOptions::global()))
            .map_err(std::io::Error::other)?;
        Ok(())
    }
}

/// 恢复已有会话（关闭后重新打开）时发布 `session/state-restored`，并在恢复返回前等到订阅方
/// 执行完成：`open_session` 返回时，订阅方已经见过这次恢复。
#[tokio::test]
async fn restoring_a_session_publishes_state_restored_and_waits_for_its_subscribers() {
    let (_dir, _routes, runtime) = mount().await;
    let sessions = runtime
        .context()
        .service_snapshot::<SessionService>()
        .unwrap();
    let id = create_session(&runtime).await;
    sessions.api.close_session(&id, None).await.unwrap();

    // 订阅方先让出执行权再记录：发布方若不等待，`open_session` 会在它记录之前返回。
    let seen = Arc::new(Mutex::new(Vec::new()));
    let recorder = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                RestoredRecorder {
                    seen: Arc::clone(&seen),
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
        "the restore recorder did not start"
    );

    sessions.api.open_session(&id, None, None).await.unwrap();
    assert_eq!(
        seen.lock().unwrap().as_slice(),
        [id],
        "open_session must not return before its subscribers ran"
    );
}

/// 订阅 `session/state-restored` 的探针插件：让出一次执行权后记下被恢复的会话。
struct RestoredRecorder {
    seen: Arc<Mutex<Vec<SessionId>>>,
}

impl Plugin for RestoredRecorder {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        "test.session-restore-recorder"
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
        ctx.on(Listener::<SessionStateRestoredEvent>::observer(
            move |_ctx, envelope: EventEnvelope<SessionStateRestoredPayload>| {
                let seen = Arc::clone(&seen);
                async move {
                    tokio::task::yield_now().await;
                    seen.lock().unwrap().push(envelope.session_id());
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

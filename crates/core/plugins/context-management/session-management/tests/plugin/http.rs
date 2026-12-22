//! `session` 插件经 `HttpServerService` 注册的 HTTP 端点，按对外 API 设计验证：
//! 有 HTTP 服务时注册，路径、响应字段、状态码与错误信封符合设计；没有 HTTP 服务时插件照常发布服务。
//! 删除会话的端点同样由 `session` 插件注册；删除前的编排（等待在途的标题生成）由
//! `session-archive` 提供，同栈挂载时一并验证。
//!
//! 假 HTTP 服务不监听端口，只保存插件注册的 Router；测试直接向 Router 发请求。
//! 挂载的是真实插件栈与真实转录存储，会话由会话服务直接创建（创建端点已移到
//! `session-controller`）。

use super::codeagent_session::{mount_all_with_http, mount_all_with_http_and_backend};
use super::support;
use super::support::http::call;
use agent_plugin_http::Method;
use codeagent_plugin_session_management::ContextServiceSnapshot;
use context_management_contracts::session::Message;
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
use core_contracts::{SessionId, WorkspaceId};
use serde_json::Value;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};

const GET: (Method, &str) = (Method::GET, "/api/v1/session/{sessionID}");

/// session 插件注册的端点数：v1 四个（列表/查询/消息/删除）+ v2 五个（多一个 activate）。
const SESSION_ROUTES: usize = 9_usize;
const ROUTES: [(Method, &str); 5_usize] = [
    (Method::GET, "/api/v1/session"),
    GET,
    (Method::GET, "/api/v1/session/{sessionID}/message"),
    (Method::DELETE, "/api/v1/session/{sessionID}"),
    (Method::POST, "/api/v2/session/{sessionID}/activate"),
];

const LIST: (Method, &str) = (Method::GET, "/api/v1/session");
const DELETE: (Method, &str) = (Method::DELETE, "/api/v1/session/{sessionID}");
const MESSAGES: (Method, &str) = (Method::GET, "/api/v1/session/{sessionID}/message");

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
        support::http::wait_for_routes(&routes, SESSION_ROUTES).await,
        "the session plugin did not register its endpoints"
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
    assert_eq!(routes.len(), SESSION_ROUTES, "unexpected extra endpoints");
    assert!(
        routes
            .router(Method::POST, "/api/v1/session/{sessionID}/activate")
            .is_none(),
        "v1 activate is not declared by the v1 contract"
    );
}

/// 删除会话的端点由 `session` 插件注册：v1 与 v2 都已注册，并且返回会话已删除。
#[tokio::test]
async fn the_delete_endpoint_is_served_on_both_versions() {
    let (_dir, routes, runtime) = mount().await;
    let id = create_session(&runtime).await;
    for (method, path) in [
        (Method::DELETE, "/api/v1/session/{sessionID}"),
        (Method::DELETE, "/api/v2/session/{sessionID}"),
    ] {
        assert!(
            routes.router(method, path).is_some(),
            "{path} was not registered by the session plugin"
        );
    }
    let (status, body) = call(
        &routes,
        (Method::DELETE, "/api/v2/session/{sessionID}"),
        &format!("/api/v2/session/{id}"),
        None,
    )
    .await;
    assert_eq!(status, 200_u16, "{body}");
    assert_eq!(body, Value::Bool(true), "{body}");
}

#[tokio::test]
async fn list_treats_negative_limit_as_unbounded_and_rejects_other_negative_bounds() {
    let (_dir, routes, runtime) = mount().await;
    // 契约把这些参数声明成 JSON number：小数被接受，并按整数毫秒 / 条数处理。
    let (status, listed) = call(
        &routes,
        LIST,
        "/api/v1/session?start=1.5&end=2.5&limit=1.5",
        None,
    )
    .await;
    assert_eq!(status, 200_u16, "{listed}");
    for index in 0_usize..3_usize {
        let id = create_session(&runtime).await;
        append_messages(
            &runtime,
            &id,
            vec![support::user_message(
                &format!("m{index}"),
                &format!("hello {index}"),
            )],
        )
        .await;
    }
    let (status, all) = call(
        &routes,
        LIST,
        "/api/v1/session?scope=all&limit=999999",
        None,
    )
    .await;
    assert_eq!(status, 200_u16, "{all}");
    assert!(
        all.as_array().is_some_and(|items| items.len() >= 3_usize),
        "{all}"
    );
    let (status, one) = call(&routes, LIST, "/api/v1/session?scope=all&limit=1", None).await;
    assert_eq!(status, 200_u16, "{one}");
    assert_eq!(one.as_array().map(Vec::len), Some(1_usize), "{one}");
    // 负 limit 按未传处理：不限制条数，与超大 limit 返回同一集合。
    for query in ["scope=all&limit=-1", "scope=all&limit=-2.5"] {
        let (status, body) = call(&routes, LIST, &format!("/api/v1/session?{query}"), None).await;
        assert_eq!(status, 200_u16, "{query}: {body}");
        assert_eq!(body, all, "{query}: {body}");
    }
    for query in ["offset=-1", "start=-1", "end=-0.5"] {
        let (status, body) = call(&routes, LIST, &format!("/api/v1/session?{query}"), None).await;
        assert_eq!(status, 400_u16, "{query}: {body}");
        assert_error(&body, "invalid_request", "session.invalid_request");
    }
}

#[tokio::test]
async fn session_queries_keep_explicit_false_and_support_both_versions() {
    let (_dir, routes, runtime) = mount().await;
    let id = create_session(&runtime).await;
    append_messages(&runtime, &id, vec![support::user_message("m1", "hello")]).await;
    for version in ["v1", "v2"] {
        let list = format!("/api/{version}/session");
        let query = "scope=all&roots=true&includeWorktrees=false&excludeCurrentSession=false&excludeTeam=false&includeArchived=false&withSubSession=false&limit=1&offset=0";
        let (status, items) = call(
            &routes,
            (Method::GET, &list),
            &format!("{list}?{query}"),
            None,
        )
        .await;
        assert_eq!(status, 200, "{version}: {items}");
        assert_eq!(items[0]["id"], id.as_str(), "{items}");
        for key in ["fileSize", "messageCount"] {
            if let Some(number) = items[0].get(key) {
                assert!(number.is_u64(), "{key}: {number}");
            }
        }
        serde_json::from_value::<core_wire::responses::session::SessionListResponse200>(items)
            .unwrap();

        let route = format!("{list}/{{sessionID}}/message");
        let path = format!("{list}/{id}/message");
        let (status, baseline) = call(&routes, (Method::GET, &route), &path, None).await;
        assert_eq!(status, 200, "{baseline}");
        let (status, filtered) = call(
            &routes,
            (Method::GET, &route),
            &format!("{path}?role=all&skipGlobalScan=false&expandSubagent=false"),
            None,
        )
        .await;
        assert_eq!(status, 200, "{filtered}");
        assert_eq!(filtered, baseline, "{version}");
    }
}

/// `excludeCurrentSession` 剔除当前会话，但不缩短本页：`limit` 之外多取一条，剔除后再截断。
#[tokio::test]
async fn list_excludes_the_current_session_without_shortening_the_page() {
    let (_dir, routes, runtime) = mount().await;
    let mut created = Vec::new();
    for _ in 0..2_usize {
        let id = create_session(&runtime).await;
        // 写入首条 user 消息让会话落盘：列表只扫描已落盘的转录。
        runtime
            .context()
            .service_snapshot::<SessionService>()
            .unwrap()
            .api
            .append_message(&id, support::user_message("m1", "hello"), None)
            .await
            .unwrap();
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
        (Method::POST, "/api/v2/session/{sessionID}/activate"),
        &format!("/api/v2/session/{current}/activate"),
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

    // 只有元数据、还没有首条 user 消息的会话未落盘：GET 仍可查到，但列表不列出。
    let (status, listed) = call(&routes, LIST, "/api/v1/session", None).await;
    assert_eq!(status, 200_u16, "{listed}");
    assert!(
        !listed
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["id"] == id.as_str())),
        "pending session should not be listed: {listed}"
    );
    runtime
        .context()
        .service_snapshot::<SessionService>()
        .unwrap()
        .api
        .append_message(&id, support::user_message("m1", "hello"), None)
        .await
        .unwrap();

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
async fn get_accepts_sdk_location_parameters_without_changing_session_lookup() {
    let (_dir, routes, runtime) = mount().await;
    let id = create_session(&runtime).await;
    for version in ["v1", "v2"] {
        let route = format!("/api/{version}/session/{{sessionID}}");
        let path = format!("/api/{version}/session/{id}?directory=%2Ftmp&workspace=demo");
        let (status, body) = call(&routes, (Method::GET, &route), &path, None).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["id"], id.as_str());
    }
}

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
async fn invalid_utf8_in_session_path_reports_the_sdk_parameter_name() {
    let (_dir, routes, _runtime) = mount().await;
    for version in ["v1", "v2"] {
        let template = format!("/api/{version}/session/{{sessionID}}");
        let uri = format!("/api/{version}/session/%FF");
        let (status, body) = call(&routes, (Method::GET, &template), &uri, None).await;
        assert_eq!(status, 400, "{body}");
        assert_eq!(
            body["error"]["details"]["validation_errors"][0]["path"],
            serde_json::json!(["sessionID"]),
            "{body}"
        );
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
    sessions
        .api
        .append_message(&id, support::user_message("m1", "hello"), None)
        .await
        .unwrap();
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

/// 挂载真实插件栈并同时拿到内存转录后端，供需要布置子代理转录的用例使用。
async fn mount_with_backend() -> (
    tempfile::TempDir,
    support::http::RecordedRoutes,
    Runtime,
    support::InMemoryBackend,
) {
    let dir = tempfile::tempdir().unwrap();
    let routes = support::http::RecordedRoutes::default();
    let (runtime, _fibers, _seen, backend) = mount_all_with_http_and_backend(
        dir.path(),
        support::test_config(dir.path()),
        Some(routes.clone()),
    )
    .await;
    assert!(
        support::http::wait_for_routes(&routes, SESSION_ROUTES).await,
        "the session plugin did not register its endpoints"
    );
    (dir, routes, runtime, backend)
}

fn percent_encode(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(char::from(byte));
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

async fn append_messages(runtime: &Runtime, id: &SessionId, messages: Vec<Message>) {
    let sessions = runtime
        .context()
        .service_snapshot::<SessionService>()
        .unwrap();
    for message in messages {
        sessions
            .api
            .append_message(id, message, None)
            .await
            .unwrap();
    }
}

fn message_ids(body: &Value) -> Vec<String> {
    body["data"]
        .as_array()
        .unwrap_or_else(|| panic!("data is an array: {body}"))
        .iter()
        .map(|entry| entry["info"]["id"].as_str().unwrap_or_default().to_owned())
        .collect()
}

#[tokio::test]
async fn messages_apply_role_filter_and_cursor_pagination() {
    let (_dir, routes, runtime) = mount().await;
    let id = create_session(&runtime).await;
    append_messages(
        &runtime,
        &id,
        vec![
            support::user_message("m1", "u1"),
            support::assistant_message("m2", "a1"),
            support::user_message("m3", "u2"),
            support::assistant_message("m4", "a2"),
            support::user_message("m5", "u3"),
            support::assistant_message("m6", "a3"),
        ],
    )
    .await;
    let path = format!("/api/v1/session/{id}/message");

    let (status, all) = call(&routes, MESSAGES, &path, None).await;
    assert_eq!(status, 200_u16, "{all}");
    assert_eq!(message_ids(&all), vec!["m1", "m2", "m3", "m4", "m5", "m6"]);
    assert!(all["cursor"]["previous"].is_null(), "{all}");
    assert!(all["cursor"]["next"].is_null(), "{all}");

    let (status, users) = call(&routes, MESSAGES, &format!("{path}?role=user"), None).await;
    assert_eq!(status, 200_u16, "{users}");
    assert_eq!(message_ids(&users), vec!["m1", "m3", "m5"]);
    assert!(
        users["data"]
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| entry["info"]["role"] == "user"),
        "{users}"
    );

    let (status, latest) = call(&routes, MESSAGES, &format!("{path}?limit=2"), None).await;
    assert_eq!(status, 200_u16, "{latest}");
    assert_eq!(message_ids(&latest), vec!["m5", "m6"]);
    assert_eq!(latest["cursor"]["previous"], "m5", "{latest}");
    assert!(latest["cursor"]["next"].is_null(), "{latest}");

    let (status, earlier) = call(
        &routes,
        MESSAGES,
        &format!("{path}?before=m5&limit=2"),
        None,
    )
    .await;
    assert_eq!(status, 200_u16, "{earlier}");
    assert_eq!(message_ids(&earlier), vec!["m3", "m4"]);
    assert_eq!(earlier["cursor"]["previous"], "m3", "{earlier}");
    assert_eq!(earlier["cursor"]["next"], "m4", "{earlier}");

    let (status, later) = call(&routes, MESSAGES, &format!("{path}?after=m3&limit=2"), None).await;
    assert_eq!(status, 200_u16, "{later}");
    assert_eq!(message_ids(&later), vec!["m4", "m5"]);
    assert_eq!(later["cursor"]["previous"], "m4", "{later}");
    assert_eq!(later["cursor"]["next"], "m5", "{later}");

    let (status, around) = call(
        &routes,
        MESSAGES,
        &format!("{path}?around=m3&limit=3"),
        None,
    )
    .await;
    assert_eq!(status, 200_u16, "{around}");
    assert_eq!(message_ids(&around), vec!["m2", "m3", "m4"]);

    let (status, empty) = call(&routes, MESSAGES, &format!("{path}?limit=0"), None).await;
    assert_eq!(status, 200_u16, "{empty}");
    assert_eq!(message_ids(&empty), Vec::<String>::new());
    assert!(empty["cursor"]["previous"].is_null(), "{empty}");
    assert!(empty["cursor"]["next"].is_null(), "{empty}");

    for query in [
        "before=m2&after=m4",
        "before=ghost",
        "after=ghost",
        "around=ghost",
        "limit=-1",
        "limit=9007199254740992",
        "limit=abc",
        "limit=1.5",
        "role=assistant",
    ] {
        let (status, body) = call(&routes, MESSAGES, &format!("{path}?{query}"), None).await;
        assert_eq!(status, 400_u16, "{query}: {body}");
        assert_error(&body, "invalid_request", "session.invalid_request");
    }
}

#[tokio::test]
async fn messages_ignore_directory_and_workspace_bindings() {
    let (dir, routes, runtime) = mount().await;
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let sessions = runtime
        .context()
        .service_snapshot::<SessionService>()
        .unwrap();
    let id = sessions
        .api
        .create_session(CreateSessionParams {
            cwd: Some(work.clone()),
            workspace_id: Some(WorkspaceId::from("ws-1")),
            ..Default::default()
        })
        .await
        .unwrap()
        .context
        .session_id;
    let path = format!("/api/v1/session/{id}/message");
    let directory = percent_encode(&work.to_string_lossy());
    let other = percent_encode(&dir.path().join("other").to_string_lossy());
    let (_, baseline) = call(&routes, MESSAGES, &path, None).await;
    let queries = [
        format!("directory={directory}"),
        format!("directory={other}"),
        "directory=relative/path".to_owned(),
        format!("directory={directory}&workspace=ws-1"),
        "workspace=ws-1".to_owned(),
        "workspace=ws-other".to_owned(),
        "workspace=+".to_owned(),
    ];
    for query in queries {
        let (status, body) = call(&routes, MESSAGES, &format!("{path}?{query}"), None).await;
        assert_eq!(status, 200_u16, "{query}: {body}");
        assert_eq!(body, baseline, "{query}: {body}");
    }
}

#[tokio::test]
async fn skip_global_scan_does_not_recover_an_unregistered_session() {
    let (_dir, routes, runtime) = mount().await;
    let id = create_session(&runtime).await;
    append_messages(&runtime, &id, vec![support::user_message("m1", "earlier")]).await;
    let sessions = runtime
        .context()
        .service_snapshot::<SessionService>()
        .unwrap();
    sessions.api.close_session(&id, None).await.unwrap();
    let path = format!("/api/v1/session/{id}/message");

    let (status, body) = call(
        &routes,
        MESSAGES,
        &format!("{path}?skipGlobalScan=true"),
        None,
    )
    .await;
    assert_eq!(status, 404_u16, "{body}");
    assert_error(&body, "not_found", "session.not_found");

    let (status, body) = call(
        &routes,
        MESSAGES,
        &format!("{path}?skipGlobalScan=false"),
        None,
    )
    .await;
    assert_eq!(status, 200_u16, "{body}");
    assert_eq!(message_ids(&body), vec!["m1"]);
}

#[tokio::test]
async fn expand_subagent_includes_child_session_messages() {
    let (_dir, routes, runtime, backend) = mount_with_backend().await;
    let sessions = runtime
        .context()
        .service_snapshot::<SessionService>()
        .unwrap();
    let parent = create_session(&runtime).await;
    let child = sessions
        .api
        .create_session(CreateSessionParams {
            parent_session_id: Some(parent.clone()),
            ..Default::default()
        })
        .await
        .unwrap()
        .context
        .session_id;
    backend.set_parent(&child, &parent);
    append_messages(
        &runtime,
        &parent,
        vec![
            support::user_message("p1", "parent prompt"),
            support::assistant_message("p2", "parent reply"),
        ],
    )
    .await;
    append_messages(
        &runtime,
        &child,
        vec![
            support::user_message("c1", "child prompt"),
            support::assistant_message("c2", "child reply"),
        ],
    )
    .await;
    let path = format!("/api/v1/session/{parent}/message");

    let (status, body) = call(
        &routes,
        MESSAGES,
        &format!("{path}?expandSubagent=false"),
        None,
    )
    .await;
    assert_eq!(status, 200_u16, "{body}");
    assert_eq!(message_ids(&body), vec!["p1", "p2"]);

    let (status, body) = call(
        &routes,
        MESSAGES,
        &format!("{path}?expandSubagent=true"),
        None,
    )
    .await;
    assert_eq!(status, 200_u16, "{body}");
    assert_eq!(message_ids(&body), vec!["p1", "p2", "c1", "c2"]);
    let entries = body["data"].as_array().unwrap();
    assert_eq!(entries[0]["info"]["sessionID"], parent.as_str(), "{body}");
    assert_eq!(entries[2]["info"]["sessionID"], child.as_str(), "{body}");
    assert_eq!(entries[3]["info"]["sessionID"], child.as_str(), "{body}");
    assert_eq!(entries[3]["info"]["parentID"], "c1", "{body}");

    let (status, body) = call(
        &routes,
        MESSAGES,
        &format!("{path}?expandSubagent=true&role=user&limit=2"),
        None,
    )
    .await;
    assert_eq!(status, 200_u16, "{body}");
    assert_eq!(message_ids(&body), vec!["p1", "c1"]);
    assert!(body["cursor"]["previous"].is_null(), "{body}");
    assert!(body["cursor"]["next"].is_null(), "{body}");
}

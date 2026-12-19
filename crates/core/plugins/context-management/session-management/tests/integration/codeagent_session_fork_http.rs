//! `session-fork` 的 HTTP 端点黑盒测试：真实运行时里挂载真实插件（transcript + JSONL 后端 +
//! session-meta + session + session-fork）与记录路由的假 HTTP 服务，只经路由发请求。
//!
//! 覆盖端点注册（v1/v2）、请求体到 `ForkOptions` 的映射、响应投影（分叉出的会话对象），
//! 以及错误映射（源会话不存在 404、非法会话 ID / 未知字段 4xx）。

use crate::support;

use context_management_contracts::session::MessageExt;
use context_management_contracts::session::service::SessionInfoGetEvent;
use std::convert::Infallible;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use agent_plugin_http::Method;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use codeagent_plugin_session_management::ContextServiceSnapshot;
use codeagent_plugin_session_management::codeagent::session_meta::SessionMetaConfig;
use codeagent_plugin_session_management::codeagent::transcript::Transcript;
use codeagent_plugin_session_management::codeagent::transcript_jsonl::{
    JsonlStore, JsonlStoreConfig, SharedJsonlStore,
};
use codeagent_plugin_session_management::plugin::codeagent::session::SessionPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_fork::SessionForkPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_meta::SessionMetaPlugin;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::session::CreateSessionParams;
use context_management_contracts::transcript::service::TranscriptService;
use cordis_plugin_sdk::{
    Context, FiberHandle, Listener, ListenerOptions, Plugin, PluginRunContext, Runtime,
};
use core_contracts::SessionId;
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;

/// 已挂载的插件栈；运行时与插件 fiber 必须活到测试结束，否则插件会被卸载。
struct Stack {
    _runtime: Runtime,
    _fibers: Vec<FiberHandle>,
    root: Context,
}

/// 挂载真实插件栈，返回栈与记录下来的路由表。
async fn mount(root_dir: &Path) -> (Stack, support::http::RecordedRoutes) {
    let (runtime, root) = support::runtime();
    let routes = support::http::RecordedRoutes::default();
    let mut fibers = Vec::new();
    fibers.push(
        root.plugin(
            support::http::FakeHttpPlugin {
                routes: routes.clone(),
            },
            (),
        )
        .await
        .unwrap(),
    );
    fibers.push(root.plugin(Transcript::new(), ()).await.unwrap());
    let store = Arc::new(JsonlStore::with_test_write_settings(
        JsonlStoreConfig::new(root_dir),
        Duration::ZERO,
        100 * 1024 * 1024,
    ));
    let shared = SharedJsonlStore::new(Arc::clone(&store));
    let transcript = root.service_snapshot::<TranscriptService>().unwrap();
    transcript
        .api
        .register_store(Box::new(shared.clone()))
        .expect("a fresh transcript accepts its first backend");
    fibers.push(
        root.plugin(
            SessionMetaPlugin,
            SessionMetaConfig {
                db_path: Some(root_dir.join("session_meta.db")),
                ..Default::default()
            },
        )
        .await
        .unwrap(),
    );
    fibers.push(
        root.plugin(SessionPlugin::default(), support::test_config(root_dir))
            .await
            .unwrap(),
    );
    fibers.push(root.plugin(SessionForkPlugin, ()).await.unwrap());
    assert!(
        support::http::wait_for_routes(&routes, 10_usize).await,
        "会话端点 8 个与分叉端点 2 个都应注册完"
    );
    (
        Stack {
            _runtime: runtime,
            _fibers: fibers,
            root,
        },
        routes,
    )
}

/// 在已挂载的插件栈上补一个 `post/session/get` 探针订阅方：它往会话对象里写一个只有订阅方
/// 才知道的字段，用来证明响应确实经过了 waterfall。
async fn mount_waterfall_probe(mut stack: Stack) -> Stack {
    let fiber = stack.root.plugin(SessionInfoGetRecorder, ()).await.unwrap();
    stack._fibers.push(fiber);
    stack
}

/// 订阅 `post/session/get` 的探针插件。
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
            Listener::<SessionInfoGetEvent>::around(|_, mut body: Value, next| {
                Box::pin(async move {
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

/// 创建源会话并追加一条 user 消息（消息 ID 与文本相同）。
async fn seed_session(stack: &Stack, session_id: &str, message_ids: &[&str]) -> SessionId {
    let sessions = stack.root.service_snapshot::<SessionService>().unwrap();
    let sid = SessionId::from(session_id.to_owned());
    sessions
        .api
        .create_session(CreateSessionParams {
            session_id: Some(sid.clone()),
            ..CreateSessionParams::default()
        })
        .await
        .unwrap();
    for id in message_ids {
        sessions
            .api
            .append_message(&sid, support::user_message(id, id), None)
            .await
            .unwrap();
    }
    sid
}

/// 发一次分叉请求，返回状态码与 JSON 响应体。
async fn post_fork(
    routes: &support::http::RecordedRoutes,
    version: &str,
    session_id: &str,
    body: &str,
) -> (StatusCode, serde_json::Value) {
    let router = routes
        .router(
            Method::POST,
            &format!("/{version}/session/{{session_id}}/fork"),
        )
        .expect("分叉路由必须按契约路径注册");
    let request = Request::builder()
        .method(axum::http::Method::POST)
        .uri(format!("/{version}/session/{session_id}/fork"))
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, value)
}

/// 读一次会话详情，返回状态码与 JSON 响应体。
async fn get_session(
    routes: &support::http::RecordedRoutes,
    version: &str,
    session_id: &str,
) -> (StatusCode, serde_json::Value) {
    let router = routes
        .router(Method::GET, &format!("/{version}/session/{{session_id}}"))
        .expect("会话详情路由必须注册");
    let request = Request::builder()
        .method(axum::http::Method::GET)
        .uri(format!("/{version}/session/{session_id}"))
        .body(Body::empty())
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, value)
}

/// 读取会话的消息 ID 序列，用于核对分叉实际拷过去的上下文。
fn message_ids(stack: &Stack, session_id: &str) -> Vec<String> {
    let sessions = stack.root.service_snapshot::<SessionService>().unwrap();
    let view = sessions
        .api
        .get_session_messages(&SessionId::from(session_id.to_owned()), None)
        .expect("session messages");
    view.messages
        .iter()
        .map(|message| message.head().id.0.clone())
        .collect()
}

#[tokio::test]
async fn fork_route_copies_the_source_session_and_returns_it() {
    let dir = tempfile::tempdir().unwrap();
    let (stack, routes) = mount(dir.path()).await;
    // v1 与 v2 各注册一次分叉端点。
    assert!(
        routes
            .router(Method::POST, "/api/v1/session/{session_id}/fork")
            .is_some()
    );
    assert!(
        routes
            .router(Method::POST, "/api/v2/session/{session_id}/fork")
            .is_some()
    );
    let source = "11111111-1111-4111-8111-111111111111";
    seed_session(&stack, source, &["msg-1"]).await;

    let (status, body) = post_fork(&routes, "api/v1", source, "{}").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_ne!(body["id"], source, "分叉出来的会话必须是新会话");
    assert_eq!(body["parentID"], source, "新会话以源会话为父会话");
    assert!(body["title"].is_string(), "{body}");
    assert!(
        body.get("waterfallProbe").is_none(),
        "没有 post/session/get 订阅方时不新增补齐字段: {body}"
    );
    let child = body["id"].as_str().expect("新会话 ID");
    assert_eq!(message_ids(&stack, child), ["msg-1"], "{body}");
}

#[tokio::test]
async fn fork_route_projects_domain_fields_like_the_session_endpoint() {
    let dir = tempfile::tempdir().unwrap();
    let (stack, routes) = mount(dir.path()).await;
    let stack = mount_waterfall_probe(stack).await;
    let source = "55555555-5555-4555-8555-555555555555";
    seed_session(&stack, source, &["msg-1"]).await;
    for version in ["api/v1", "api/v2"] {
        let (status, body) = post_fork(&routes, version, source, "{}").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["waterfallProbe"],
            serde_json::Value::Bool(true),
            "{version} 的分叉响应必须派发 post/session/get waterfall: {body}"
        );
        let child = body["id"].as_str().expect("新会话 ID");
        let (status, fetched) = get_session(&routes, version, child).await;
        assert_eq!(status, StatusCode::OK, "{fetched}");
        assert_eq!(
            fetched["waterfallProbe"], body["waterfallProbe"],
            "分叉响应与会话详情的投影一致: {body} / {fetched}"
        );
    }
}

#[tokio::test]
async fn fork_route_maps_custom_title_and_message_anchor() {
    let dir = tempfile::tempdir().unwrap();
    let (stack, routes) = mount(dir.path()).await;
    let source = "22222222-2222-4222-8222-222222222222";
    seed_session(&stack, source, &["msg-1", "msg-2"]).await;

    let (status, body) = post_fork(
        &routes,
        "api/v2",
        source,
        r#"{"customTitle":"分支 A","messageID":"msg-1"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["title"], "分支 A", "自定义标题透传到 session-meta");
    let child = body["id"].as_str().expect("新会话 ID");
    assert_eq!(
        message_ids(&stack, child),
        ["msg-1"],
        "锚点只保留到该消息为止：{body}"
    );
}

#[tokio::test]
async fn fork_route_reports_unknown_session_as_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let (_stack, routes) = mount(dir.path()).await;
    let (status, body) = post_fork(
        &routes,
        "api/v1",
        "33333333-3333-4333-8333-333333333333",
        "{}",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["error_code"], "session.not_found", "{body}");
}

#[tokio::test]
async fn fork_route_rejects_bad_ids_and_unknown_fields() {
    let dir = tempfile::tempdir().unwrap();
    let (_stack, routes) = mount(dir.path()).await;
    // 不能当文件名的会话 ID：400。
    let (status, body) = post_fork(&routes, "api/v1", "trailing.", "{}").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    // 不是 UUID 形状但能当文件名的会话 ID：只是会话不存在，404。
    let (status, body) = post_fork(&routes, "api/v1", "custom-session", "{}").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    let source = "44444444-4444-4444-8444-444444444444";
    let (status, body) = post_fork(&routes, "api/v1", source, r#"{"mode":"branch"}"#).await;
    assert!(
        status.is_client_error(),
        "契约的请求体拒绝未知字段：{status} {body}"
    );
}

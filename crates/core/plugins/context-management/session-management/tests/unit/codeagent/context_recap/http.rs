//! `context-recap` 的 HTTP 处理层测试：经真实路由（假 HTTP 服务记录 Router）验证状态码与
//! `RecapResponse.result` 判别。
//!
//! 装配与会话视图用 `support::FakeSession`，模型用 `support::fake_model` 的假适配器：请求体、
//! 路径与响应都按 `core_wire` 契约来，不另造 DTO。

use std::sync::Arc;
use std::time::Duration;

use agent_plugin_http::Method;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use context_management_contracts::context::context_recap::RecapError;
use context_management_contracts::session::Message;
use cordis_plugin_sdk::{
    FiberHandle, InjectSpec, PluginRunContext, PreparedPlugin, Runtime, sdk::FunctionPlugin,
};
use core_contracts::ModelRole;
use http_body_util::BodyExt;
use model_access_contracts::services::LlmRuntime;
use tokio::runtime::Handle;
use tower::ServiceExt;

use super::super::ContextRecapPlugin;
use super::*;
use crate::codeagent::context_recap::NO_ENOUGH_MESSAGE;
use crate::support::fake_model::{ModelCallLog, Reply, fake_catalog, fake_model, recorded_calls};
use crate::support::http::{FakeHttpPlugin, RecordedRoutes, wait_for_routes};
use crate::support::{FakeSession, FakeSessionPlugin, assistant_message, user_message};

/// 合法会话 ID：`validate_session_id` 只接受 UUID 形状。
const SESSION_ID: &str = "11111111-1111-4111-8111-111111111111";

/// 装配好的运行时：真实插件 + 内存会话视图 + 假模型目录 + 记录的 HTTP 路由。
struct Mounted {
    /// 运行时要活到测试结束：上下文随它一起退役。
    _runtime: Runtime,
    fibers: Vec<FiberHandle>,
    routes: RecordedRoutes,
    calls: ModelCallLog,
}

impl Mounted {
    /// 挂载真实插件；`turns` 个完整轮次写进会话消息视图。
    async fn start(reply: Reply, turns: usize) -> Self {
        let session = Arc::new(FakeSession::new());
        let session_id = SessionId::from(SESSION_ID);
        session.register(&session_id);
        session.set_messages(conversation(turns));
        Self::start_with_session(reply, session).await
    }

    /// 用调用方给定的会话假件挂载插件。
    async fn start_with_session(reply: Reply, session: Arc<FakeSession>) -> Self {
        let calls = ModelCallLog::default();
        let catalog = Arc::new(fake_catalog(&[fake_model(
            "main",
            ModelRole::Main,
            reply,
            &calls,
        )]));
        let runtime = Runtime::new(Handle::current());
        let ctx = runtime.context();
        let mut fibers = Vec::new();
        fibers.push(
            ctx.spawn(PreparedPlugin::prepare(FakeSessionPlugin, session).unwrap())
                .await
                .unwrap(),
        );
        fibers.push(
            ctx.plugin(
                FunctionPlugin::new(
                    "test.model-catalog",
                    |ctx: PluginRunContext, catalog: Arc<Arc<LlmRuntime>>| async move {
                        ctx.provide((*catalog).clone()).unwrap();
                        Ok::<_, std::convert::Infallible>(())
                    },
                )
                .inject(InjectSpec::none()),
                catalog,
            )
            .await
            .unwrap(),
        );
        let routes = RecordedRoutes::default();
        fibers.push(
            ctx.plugin(
                FakeHttpPlugin {
                    routes: routes.clone(),
                },
                (),
            )
            .await
            .unwrap(),
        );
        fibers.push(
            ctx.spawn(PreparedPlugin::prepare(ContextRecapPlugin, ()).unwrap())
                .await
                .unwrap(),
        );
        assert!(
            wait_for_routes(&routes, 1).await,
            "回顾插件必须注册 v2 端点"
        );
        Self {
            _runtime: runtime,
            fibers,
            routes,
            calls,
        }
    }

    fn router(&self) -> Router {
        self.routes
            .router(Method::POST, "/api/v2/session/{sessionID}/recap")
            .expect("v2 recap 路由")
    }

    async fn dispose(self) {
        for fiber in self.fibers.into_iter().rev() {
            fiber.dispose().await.unwrap();
        }
    }
}

/// 两个完整轮次 × `count`。
fn conversation(count: usize) -> Vec<Message> {
    let mut messages = Vec::new();
    for index in 1..=count {
        messages.push(user_message(&format!("u{index}"), "继续"));
        messages.push(assistant_message(&format!("a{index}"), "已处理"));
    }
    messages
}

/// 一次 `POST /api/v2/session/{id}/recap` 请求；`body` 是原始 JSON。
fn request(session_id: &str, body: &str) -> Request<Body> {
    Request::builder()
        .method(axum::http::Method::POST)
        .uri(format!("/api/v2/session/{session_id}/recap"))
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap()
}

/// 发一次请求并解出状态码与 JSON 体。
async fn send(router: &Router, request: Request<Body>) -> (StatusCode, serde_json::Value) {
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let body = serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
    (status, body)
}

/// 等到假模型被调用 `count` 次；超时返回目前已记录的调用数。
async fn calls_settled_at(calls: &ModelCallLog, count: usize) -> usize {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if recorded_calls(calls).len() >= count {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .ok();
    recorded_calls(calls).len()
}

#[tokio::test]
async fn post_returns_ok_with_the_recap_text() {
    let mounted = Mounted::start(Reply::Text("在修登录，下一步跑测试。"), 5).await;

    let (status, body) = send(&mounted.router(), request(SESSION_ID, "{}")).await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["result"], "ok");
    assert_eq!(body["text"], "在修登录，下一步跑测试。");
    assert_eq!(body["sessionId"], SESSION_ID);
    assert!(
        body["operationId"]
            .as_str()
            .is_some_and(|operation_id| operation_id.starts_with("recap-")),
        "operationId 必须是本次生成的 ID：{body}"
    );
    assert_eq!(body["language"], "zh", "缺省语言是中文");
    assert!(
        body["durationMs"]
            .as_f64()
            .is_some_and(|duration| duration >= 0.0),
        "耗时必须是实测值：{body}"
    );
    assert!(body.get("model").is_none_or(serde_json::Value::is_null));
    assert_eq!(recorded_calls(&mounted.calls).len(), 1);
    mounted.dispose().await;
}

#[tokio::test]
async fn post_maps_insufficient_turns_to_no_turn() {
    let mounted = Mounted::start(Reply::Text("unused"), 2).await;

    let (status, body) = send(
        &mounted.router(),
        request(SESSION_ID, r#"{"language":"en"}"#),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "业务失败仍是 200：{body}");
    assert_eq!(body["result"], "no-turn");
    assert_eq!(body["text"], NO_ENOUGH_MESSAGE);
    assert_eq!(body["language"], "en", "响应报实际使用的语言");
    assert!(
        recorded_calls(&mounted.calls).is_empty(),
        "轮次不足不得调用模型"
    );
    mounted.dispose().await;
}

#[tokio::test]
async fn post_rejects_a_malformed_session_id() {
    let mounted = Mounted::start(Reply::Text("unused"), 5).await;

    let (status, body) = send(&mounted.router(), request("trailing.", "{}")).await;

    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "invalid_request");
    assert_eq!(body["error"]["error_code"], "session.invalid_request");
    mounted.dispose().await;
}

#[tokio::test]
async fn post_reports_unknown_session_and_existence_failure() {
    let unknown = Arc::new(FakeSession::new());
    let mounted = Mounted::start_with_session(Reply::Text("unused"), Arc::clone(&unknown)).await;
    let (status, body) = send(&mounted.router(), request(SESSION_ID, "{}")).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["error_code"], "session.not_found");
    mounted.dispose().await;

    let failing = Arc::new(FakeSession::new());
    failing.fail_session_exists();
    let mounted = Mounted::start_with_session(Reply::Text("unused"), failing).await;
    let (status, body) = send(&mounted.router(), request(SESSION_ID, "{}")).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    mounted.dispose().await;
}

#[tokio::test]
async fn post_rejects_a_second_recap_while_one_is_in_flight() {
    let mounted = Mounted::start(Reply::After(Duration::from_millis(500), "回顾"), 5).await;
    let router = mounted.router();

    let first = {
        let router = router.clone();
        tokio::spawn(async move { send(&router, request(SESSION_ID, "{}")).await })
    };
    assert_eq!(
        calls_settled_at(&mounted.calls, 1).await,
        1,
        "第一次生成应已进行到模型调用"
    );

    let (status, body) = send(&router, request(SESSION_ID, "{}")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "conflict");
    assert_eq!(body["error"]["error_code"], "session.recap.conflict");

    let (first_status, first_body) = first.await.unwrap();
    assert_eq!(first_status, StatusCode::OK, "{first_body}");
    assert_eq!(first_body["result"], "ok");
    assert_eq!(recorded_calls(&mounted.calls).len(), 1, "只生成一次");
    mounted.dispose().await;
}

#[test]
fn every_business_failure_maps_to_a_result_value() {
    let session_id = SessionId::from(SESSION_ID);

    let api_error = response(
        &session_id,
        "op".into(),
        PromptLanguage::Chinese,
        1.0,
        Err(RecapError::Api("upstream down".into())),
    );
    assert_eq!(api_error.result, RecapResponseResult::ApiError);
    assert_eq!(api_error.text, Some(Some("upstream down".to_owned())));

    let aborted = response(
        &session_id,
        "op".into(),
        PromptLanguage::Chinese,
        1.0,
        Err(RecapError::Aborted),
    );
    assert_eq!(aborted.result, RecapResponseResult::Aborted);
    assert_eq!(aborted.text, None, "中止没有文案");

    let failed = response(
        &session_id,
        "op".into(),
        PromptLanguage::English,
        1.0,
        Err(RecapError::Failed),
    );
    assert_eq!(failed.result, RecapResponseResult::Failed);
    assert_eq!(failed.text, None);
    assert_eq!(
        failed.language,
        Some(Some(RecapResponseLanguage::En)),
        "响应报实际使用的语言"
    );
}

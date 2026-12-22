//! `context-btw` 的 HTTP 处理层测试：经真实路由（假 HTTP 服务记录 Router）验证状态码与
//! `SideQuestionResponse.result` 判别。
//!
//! 装配用真实的 `ContextBtwPlugin`，请求快照用 `support::btw_context` 的假上下文服务，模型用
//! `support::btw_model` 的可配置假件：请求体、路径与响应都按 `core_wire` 契约来，不另造 DTO。

use std::sync::Arc;

use agent_plugin_http::Method;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use context_management_contracts::QuerySource;
use context_management_contracts::SessionId;
use context_management_contracts::context::RequestContext;
use context_management_contracts::session::MessageRevision;
use cordis_plugin_sdk::{FiberHandle, PreparedPlugin, Runtime};
use core_contracts::{ModelRef, ModelUsage};
use http_body_util::BodyExt;
use model_access_contracts::inference::{AdapterMessage, MessageContent, Role, SystemBlock};
use tokio::runtime::Handle;
use tower::ServiceExt;

use super::super::ContextBtwPlugin;
use crate::support::btw_context::{FakeContext, RequestQueryLog, mount_fake_context};
use crate::support::btw_model::{BtwModel, BtwRecorder, BtwScript, mount_btw_model};
use crate::support::http::{FakeHttpPlugin, RecordedRoutes, wait_for_routes};
use crate::support::window_model::mount_transcript_model;
use crate::support::{FakeSession, FakeSessionPlugin};

/// 合法会话 ID：`validate_session_id` 只接受 UUID 形状。
const SESSION_ID: &str = "11111111-1111-4111-8111-111111111111";

/// 端点路径（与会话端点同前缀）。
const PATH: &str = "/api/v2/session/{sessionID}/side-question";

/// 上下文句柄与会话服务的装配形态。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Setup {
    /// 会话跑过一轮：上下文句柄已登记。
    Open,
    /// 会话存在但还没跑过一轮：句柄缺失，需经 `create_session_context` 恢复。
    Restorable,
    /// 上下文查不到，且没有会话服务可确认会话是否存在。
    Unconfirmable,
    /// 会话服务在场，但不认识该会话。
    UnknownSession,
}

/// 装配好的运行时：真实插件 + 假 HTTP 服务 + 假上下文服务 + 假模型。
struct Mounted {
    /// 运行时要活到测试结束：上下文随它一起退役。
    runtime: Runtime,
    fibers: Vec<FiberHandle>,
    routes: RecordedRoutes,
    recorder: BtwRecorder,
    queries: RequestQueryLog,
}

impl Mounted {
    /// 挂载真实插件；`setup` 决定上下文句柄与会话服务的形态。
    async fn start(script: BtwScript, setup: Setup) -> Self {
        let recorder = BtwRecorder::default();
        let queries = RequestQueryLog::default();
        let runtime = Runtime::new(Handle::current());
        let ctx = runtime.context();
        let routes = RecordedRoutes::default();
        let mut fibers = Vec::new();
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
        mount_btw_model(&ctx, BtwModel::new(script, &recorder)).await;
        mount_transcript_model(
            &ctx,
            ModelRef {
                provider_id: Some("test".to_owned()),
                model_id: "test-model".to_owned(),
            },
        )
        .await;
        // 需要确认会话是否存在的形态挂一个会话服务：`UnknownSession` 不登记会话。
        if !matches!(setup, Setup::Unconfirmable) {
            let session = Arc::new(FakeSession::new());
            if matches!(setup, Setup::Open | Setup::Restorable) {
                session.register(&SessionId::from(SESSION_ID));
            }
            fibers.push(
                ctx.spawn(PreparedPlugin::prepare(FakeSessionPlugin, session).unwrap())
                    .await
                    .unwrap(),
            );
        }
        let context = match setup {
            Setup::Open => FakeContext::registered(request_context(), &queries),
            Setup::Restorable => FakeContext::restorable(request_context(), &queries),
            Setup::Unconfirmable | Setup::UnknownSession => FakeContext::unregistered(&queries),
        };
        mount_fake_context(&ctx, context).await;
        fibers.push(
            ctx.spawn(PreparedPlugin::prepare(ContextBtwPlugin, ()).unwrap())
                .await
                .unwrap(),
        );
        assert!(
            wait_for_routes(&routes, 1).await,
            "旁路插件必须注册 v2 端点"
        );
        Self {
            runtime,
            fibers,
            routes,
            recorder,
            queries,
        }
    }

    fn router(&self) -> Router {
        self.routes
            .router(Method::POST, PATH)
            .expect("v2 side-question 路由")
    }

    /// 假上下文服务收到的查询来源列表：断言旁路用自己的来源标签。
    fn query_sources(&self) -> Vec<String> {
        self.queries
            .lock()
            .unwrap()
            .iter()
            .map(|(_, _, source)| source.clone())
            .collect()
    }

    async fn dispose(self) {
        for fiber in self.fibers.into_iter().rev() {
            fiber.dispose().await.unwrap();
        }
        drop(self.runtime);
    }
}

/// 一份与主循环同形的请求快照。
fn request_context() -> RequestContext {
    RequestContext {
        session_id: SessionId::from(SESSION_ID),
        revision: MessageRevision {
            revision_id: "rev-1".to_owned(),
        },
        model: ModelRef {
            provider_id: Some("test".to_owned()),
            model_id: "test-model".to_owned(),
        },
        query_source: QuerySource("main".to_owned()),
        system: vec![SystemBlock {
            text: "系统提示".to_owned(),
            cache_control: None,
        }],
        messages: vec![AdapterMessage {
            role: Role::User,
            content: MessageContent::Text("主对话的问题".to_owned()),
        }],
        tools: Vec::new(),
    }
}

/// 一次 `POST /api/v2/session/{id}/side-question` 请求；`body` 是原始 JSON。
fn request(session_id: &str, body: &str) -> Request<Body> {
    Request::builder()
        .method(axum::http::Method::POST)
        .uri(format!("/api/v2/session/{session_id}/side-question"))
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

#[tokio::test]
async fn post_returns_ok_with_the_answer_and_usage() {
    let usage = ModelUsage {
        input_tokens: 11,
        output_tokens: 7,
        cached_input_tokens: 5,
        cost_micros: 0,
    };
    let mounted = Mounted::start(
        BtwScript::text_with_usage("这是旁路回答", usage),
        Setup::Open,
    )
    .await;

    let (status, body) = send(
        &mounted.router(),
        request(SESSION_ID, r#"{"question":"这个数是多少"}"#),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["result"], "ok");
    assert_eq!(body["response"], "这是旁路回答");
    assert_eq!(body["sessionId"], SESSION_ID);
    // 契约用浮点数承载 token 用量，逐字段按 f64 断言。
    assert_eq!(body["usage"]["inputTokens"].as_f64(), Some(11.0_f64));
    assert_eq!(body["usage"]["outputTokens"].as_f64(), Some(7.0_f64));
    assert_eq!(
        body["usage"]["cacheReadInputTokens"].as_f64(),
        Some(5.0_f64)
    );
    assert_eq!(
        body["usage"]["cacheCreationInputTokens"].as_f64(),
        Some(0.0_f64)
    );
    assert_eq!(mounted.recorder.calls().len(), 1, "一次提问一次模型调用");
    assert_eq!(
        mounted.query_sources(),
        vec!["side_question".to_owned()],
        "组装请求快照时必须用旁路自己的来源标签"
    );
    mounted.dispose().await;
}

#[tokio::test]
async fn post_maps_a_textless_reply_to_no_response() {
    let mounted = Mounted::start(BtwScript::thinking_only(), Setup::Open).await;

    let (status, body) = send(
        &mounted.router(),
        request(SESSION_ID, r#"{"question":"这个数是多少"}"#),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "业务失败仍是 200：{body}");
    assert_eq!(body["result"], "no-response");
    assert!(body.get("response").is_none(), "无回复不给文案：{body}");
    assert!(body.get("usage").is_none(), "无回复不给用量：{body}");
    mounted.dispose().await;
}

#[tokio::test]
async fn post_maps_a_dispatch_failure_to_api_error() {
    let mounted = Mounted::start(
        BtwScript::Failure(core_contracts::ErrorCategory::Unavailable),
        Setup::Open,
    )
    .await;

    let (status, body) = send(
        &mounted.router(),
        request(SESSION_ID, r#"{"question":"这个数是多少"}"#),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "业务失败仍是 200：{body}");
    assert_eq!(body["result"], "api-error");
    assert!(
        body["response"]
            .as_str()
            .is_some_and(|text| text.starts_with("(API error: ")),
        "API 失败要透出错误文案：{body}"
    );
    mounted.dispose().await;
}

#[tokio::test]
async fn post_rejects_a_malformed_session_id() {
    let mounted = Mounted::start(BtwScript::text("unused"), Setup::Open).await;

    let (status, body) = send(
        &mounted.router(),
        request("trailing.", r#"{"question":"问题"}"#),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["error_code"], "session.invalid_request");
    assert!(
        mounted.recorder.calls().is_empty(),
        "参数非法不得消耗模型调用"
    );
    mounted.dispose().await;
}

#[tokio::test]
async fn post_rejects_a_blank_question() {
    let mounted = Mounted::start(BtwScript::text("unused"), Setup::Open).await;

    let (status, body) = send(
        &mounted.router(),
        request(SESSION_ID, r#"{"question":"   "}"#),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        body["error"]["details"]["validation_errors"][0]["path"][0],
        "question"
    );
    assert!(
        mounted.recorder.calls().is_empty(),
        "空问题不得消耗模型调用"
    );
    mounted.dispose().await;
}

#[tokio::test]
async fn repeated_post_is_not_served_from_the_cache() {
    let mounted = Mounted::start(BtwScript::text("42"), Setup::Open).await;

    for _ in 0..2_usize {
        let (status, body) = send(
            &mounted.router(),
            request(SESSION_ID, r#"{"question":"这个数是多少"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    assert_eq!(
        mounted.recorder.calls().len(),
        2_usize,
        "AR-BTW-06：每次 /btw 预处理清空 sideQuestionCache，只在同一次调用内生效"
    );
    mounted.dispose().await;
}

#[tokio::test]
async fn post_restores_the_context_for_a_session_without_a_handle() {
    let mounted = Mounted::start(BtwScript::text("恢复后作答"), Setup::Restorable).await;

    let (status, body) = send(
        &mounted.router(),
        request(SESSION_ID, r#"{"question":"这个数是多少"}"#),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["result"], "ok", "句柄缺失时应恢复上下文后作答：{body}");
    assert_eq!(body["response"], "恢复后作答");
    assert_eq!(mounted.recorder.calls().len(), 1);
    mounted.dispose().await;
}

#[tokio::test]
async fn post_returns_not_found_when_the_session_is_unknown() {
    let mounted = Mounted::start(BtwScript::text("unused"), Setup::UnknownSession).await;

    let (status, body) = send(
        &mounted.router(),
        request(SESSION_ID, r#"{"question":"这个数是多少"}"#),
    )
    .await;

    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["error_code"], "session.not_found");
    assert!(
        mounted.recorder.calls().is_empty(),
        "会话不存在时不得调用模型"
    );
    mounted.dispose().await;
}

#[tokio::test]
async fn post_returns_not_found_without_a_session_service_to_confirm() {
    let mounted = Mounted::start(BtwScript::text("unused"), Setup::Unconfirmable).await;

    let (status, body) = send(
        &mounted.router(),
        request(SESSION_ID, r#"{"question":"这个数是多少"}"#),
    )
    .await;

    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(
        mounted.recorder.calls().is_empty(),
        "无法确认会话是否存在时不得代建上下文、不得调用模型"
    );
    mounted.dispose().await;
}

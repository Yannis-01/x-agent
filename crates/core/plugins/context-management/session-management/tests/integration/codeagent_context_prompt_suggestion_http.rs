//! `context-prompt-suggestion` 的 HTTP 端点：`POST /api/v2/session/{sessionID}/suggestion`。
//!
//! 经真实路由验证映射表：通过 → 三字段；门控未过 → 200 全 null；过滤命中 → 200 全 null；
//! 会话读取失败 → 200 全 null（设计稿：除参数非法与会话不存在外一律 200）；
//! 会话不存在 → 404；会话 ID 非法 → 400。
//! 装配用真实 Cordis 运行时：内存版 `SessionService`
//! （`support::FakeSession`）、假 `ModelAdapter` 目录（`support::fake_model`）与记录路由的假
//! HTTP 服务（`support::http`）。

use crate::support;

use std::sync::Arc;

use agent_plugin_http::Method;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use codeagent_plugin_session_management::plugin::codeagent::context_prompt_suggestion::ContextPromptSuggestionPlugin;
use context_management_contracts::session::{Message, MessageBlock};
use cordis_plugin_sdk::{Context, InjectSpec, PluginRunContext, Runtime, sdk::FunctionPlugin};
use core_contracts::ModelRole;
use core_wire::responses::session::SuggestionResponse;
use http_body_util::BodyExt;
use model_access_contracts::services::LlmRuntime;
use tokio::runtime::Handle;
use tower::ServiceExt;

use self::support::fake_model::{Reply, fake_catalog, fake_model};
use self::support::{FakeSession, FakeSessionPlugin};

/// HTTP 路径校验要求 UUID 形状的会话 ID。
const SESSION: &str = "11111111-2222-3333-4444-555555555555";

/// 唯一注册的 v2 路径。
const SUGGESTION_PATH: &str = "/api/v2/session/{sessionID}/suggestion";

/// 一条能通过三重门控的对话（两条 assistant 响应、无 API 错误、用量为空）。
fn passing_conversation() -> Vec<Message> {
    vec![
        support::user_message("u1", "why does login fail"),
        support::assistant_message("a1", "Because the token expired."),
        support::user_message("u2", "fix it"),
        support::assistant_message("a2", "Fixed the token refresh."),
    ]
}

/// 一次装配：运行时、录下的路由与会话假件。
struct Mounted {
    /// 运行时要活到用例结束，插件代次都挂在它下面。
    _runtime: Runtime,
    routes: support::http::RecordedRoutes,
}

impl Mounted {
    /// 装配会话、模型目录、假 HTTP 服务与建议插件。
    async fn start(session: Arc<FakeSession>, reply: Reply) -> Self {
        let runtime = Runtime::new(Handle::current());
        let root: Context = runtime.context();
        root.plugin(FakeSessionPlugin, session).await.unwrap();
        let calls = Arc::default();
        let catalog = Arc::new(fake_catalog(&[fake_model(
            "main",
            ModelRole::Main,
            reply,
            &calls,
        )]));
        root.plugin(
            FunctionPlugin::new(
                "test.model-catalog",
                |run: PluginRunContext, catalog: Arc<Arc<LlmRuntime>>| async move {
                    run.provide((*catalog).clone()).unwrap();
                    Ok::<_, std::convert::Infallible>(())
                },
            )
            .inject(InjectSpec::none()),
            catalog,
        )
        .await
        .unwrap();
        let routes = support::http::RecordedRoutes::default();
        root.plugin(
            support::http::FakeHttpPlugin {
                routes: routes.clone(),
            },
            (),
        )
        .await
        .unwrap();
        root.plugin(ContextPromptSuggestionPlugin, ())
            .await
            .unwrap();
        assert!(
            support::http::wait_for_routes(&routes, 1).await,
            "建议端点应完成注册"
        );
        Self {
            _runtime: runtime,
            routes,
        }
    }

    /// 向建议端点发一次 POST（无 body）。
    async fn post(&self, path: &str) -> (StatusCode, Vec<u8>) {
        let router = self
            .routes
            .router(Method::POST, SUGGESTION_PATH)
            .expect("v2 suggestion route");
        let request = Request::builder()
            .method(axum::http::Method::POST)
            .uri(format!("/api/v2/session/{path}/suggestion"))
            .body(Body::empty())
            .unwrap();
        let response = router.oneshot(request).await.unwrap();
        let status = response.status();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        (status, body.to_vec())
    }
}

/// 注册会话并写入一组「用户问 / 助手答」。
fn register_session(session: &FakeSession, conversation: Vec<Message>) {
    session.register(&core_contracts::SessionId::from(SESSION));
    session.set_messages(conversation);
}

#[tokio::test]
async fn a_passing_conversation_returns_the_three_response_fields() {
    let session = Arc::new(FakeSession::new());
    register_session(&session, passing_conversation());
    let mounted = Mounted::start(Arc::clone(&session), Reply::Text("continue")).await;
    assert_eq!(mounted.routes.len(), 1, "端点只在 v2 注册");

    let (status, body) = mounted.post(SESSION).await;
    assert_eq!(status, StatusCode::OK);
    let response: SuggestionResponse =
        serde_json::from_slice(&body).unwrap_or_else(|error| panic!("{error}: {body:?}"));
    assert_eq!(response.suggestion.as_deref(), Some("continue"));
    assert_eq!(response.prompt_id.as_deref(), Some("user_intent"));
    assert!(
        response
            .generation_request_id
            .as_deref()
            .is_some_and(|id| !id.is_empty()),
        "生成请求 ID 用于遥测关联"
    );
}

#[tokio::test]
async fn a_gate_that_does_not_pass_returns_two_hundred_with_all_null() {
    let session = Arc::new(FakeSession::new());
    // 只有一条 assistant 响应：`early_conversation`。
    register_session(
        &session,
        vec![
            support::user_message("u1", "why does login fail"),
            support::assistant_message("a1", "Because the token expired."),
        ],
    );
    let mounted = Mounted::start(Arc::clone(&session), Reply::Text("continue")).await;

    let (status, body) = mounted.post(SESSION).await;
    assert_eq!(status, StatusCode::OK, "门控未过是 200 而不是 404");
    let response: SuggestionResponse =
        serde_json::from_slice(&body).unwrap_or_else(|error| panic!("{error}: {body:?}"));
    assert_eq!(response.suggestion, None);
    assert_eq!(response.prompt_id, None);
    assert_eq!(response.generation_request_id, None);
}

#[tokio::test]
async fn an_invalid_session_id_is_rejected_as_a_bad_request() {
    let session = Arc::new(FakeSession::new());
    register_session(&session, passing_conversation());
    let mounted = Mounted::start(Arc::clone(&session), Reply::Text("continue")).await;

    let (status, body) = mounted.post("trailing.").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(!body.is_empty(), "参数错误带 ApiError 信封，实际：{body:?}");
}

#[tokio::test]
async fn an_unregistered_session_is_not_found() {
    let session = Arc::new(FakeSession::new());
    // 不注册：会话不存在。此前被吞成 200 全 null，客户端无法区分「会话 ID 写错」与
    // 「这轮没有建议」，还会白跑一次门控与模型调用。
    let mounted = Mounted::start(Arc::clone(&session), Reply::Text("continue")).await;

    let (status, body) = mounted.post(SESSION).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let text = String::from_utf8(body).unwrap_or_default();
    assert!(
        text.contains("session.not_found"),
        "响应正文给出会话不存在，实际：{text}"
    );
}

#[tokio::test]
async fn a_session_existence_failure_is_an_internal_error() {
    let session = Arc::new(FakeSession::new());
    session.fail_session_exists();
    let mounted = Mounted::start(Arc::clone(&session), Reply::Text("continue")).await;

    let (status, body) = mounted.post(SESSION).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    let text = String::from_utf8(body).unwrap_or_default();
    assert!(
        text.contains("\"error\""),
        "存在性查询失败不得伪装成 200 空建议，实际：{text}"
    );
}

/// 直接构造一个只有系统提示与用户消息的会话，确认过滤/空结果也走 200。
#[tokio::test]
async fn a_filtered_candidate_returns_two_hundred_with_all_null() {
    let session = Arc::new(FakeSession::new());
    register_session(
        &session,
        vec![
            support::message(
                "s1",
                Message::System,
                vec![MessageBlock::Text {
                    text: "system prompt".to_owned(),
                }],
            ),
            support::user_message("u1", "why does login fail"),
            support::assistant_message("a1", "Because the token expired."),
            support::user_message("u2", "fix it"),
            support::assistant_message("a2", "Fixed the token refresh."),
        ],
    );
    // "All done" 命中 done 过滤项。
    let mounted = Mounted::start(Arc::clone(&session), Reply::Text("All done")).await;

    let (status, body) = mounted.post(SESSION).await;
    assert_eq!(status, StatusCode::OK);
    let response: SuggestionResponse =
        serde_json::from_slice(&body).unwrap_or_else(|error| panic!("{error}: {body:?}"));
    assert_eq!(response.suggestion, None);
    assert_eq!(response.prompt_id, None);
    assert_eq!(response.generation_request_id, None);
}

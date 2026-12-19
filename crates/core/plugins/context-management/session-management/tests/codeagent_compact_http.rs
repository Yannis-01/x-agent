//! compact HTTP 端点归属：summarize 由 compact 插件注册，而不是 session-controller。

mod support;

use context_management_contracts::session::MessageExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use codeagent_plugin_session_management::plugin::codeagent::compact::CompactPlugin;
use codeagent_plugin_session_management::plugin::codeagent::compact_prepare::CompactPreparePlugin;
use codeagent_plugin_session_management::plugin::codeagent::compact_reactive::CompactReactivePlugin;
use context_management_contracts::BoxFuture;
use context_management_contracts::QuerySource;
use context_management_contracts::context::ContextTokenMeterApi;
use context_management_contracts::context::context_token_meter::{
    AttachmentEstimator, CategoryOpts, ContextWindowLimits, CountTokensError, MeterError,
    NormalizedTokenUsage, TokenCategory, TokenDetails, TokenEstimate,
};
use context_management_contracts::context::service::{ContextService, ContextTokenMeterService};
use context_management_contracts::context::{
    ContextApi, ContextCommandArgs, ContextContext, ContextContextApi, ContextData, RequestContext,
    RequestContextOption, ViewError,
};
use context_management_contracts::session::Message;
use context_management_contracts::session::{MessageBlock, MessageId, MessageRevision};
use context_management_contracts::session_management::compact::{
    CompactDirection, CompactEngine, CompactError,
};
use context_management_contracts::session_management::service::compact::CompactService;
use context_management_contracts::{EventEnvelope, SessionEventEnvelope};
use cordis_plugin_sdk::sdk::FunctionPlugin;
use cordis_plugin_sdk::{PluginRunContext, ResourceError};
use core_contracts::{ModelRef, SessionId};
use core_runtime_services::http_server::RequestPrincipal;
use http_body_util::BodyExt;
use model_access_contracts::inference::ToolSchema;
use session_state_contracts::{
    EnqueueRequest, SessionStateService, WorkDisplay, WorkKind, WorkPayload, WorkSource,
    compact::compact_intent,
};
use tower::ServiceExt;

struct FakeContext;

impl ContextContextApi for FakeContext {
    fn get_request_context<'a>(
        &'a self,
        session_id: &'a SessionId,
        _revision: Option<MessageRevision>,
        model: ModelRef,
        query_source: QuerySource,
        _option: Option<RequestContextOption>,
    ) -> BoxFuture<'a, Result<RequestContext, ViewError>> {
        Box::pin(async move {
            Ok(RequestContext {
                session_id: session_id.clone(),
                revision: MessageRevision {
                    revision_id: "1".to_owned(),
                },
                model,
                query_source,
                system: Vec::new(),
                messages: Vec::new(),
                tools: Vec::new(),
            })
        })
    }

    fn get_usage<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<Option<NormalizedTokenUsage>, ViewError>> {
        Box::pin(async { Ok(None) })
    }

    fn analyze_context<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _revision: Option<MessageRevision>,
        _model: ModelRef,
    ) -> BoxFuture<'a, Result<ContextData, ViewError>> {
        Box::pin(async { unimplemented!("not used by compaction") })
    }

    fn run_context_command<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _args: ContextCommandArgs,
        _model: ModelRef,
    ) -> BoxFuture<'a, Result<ContextData, ViewError>> {
        Box::pin(async { unimplemented!("not used by compaction") })
    }

    fn set_system_prompt<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _system_prompt: Option<String>,
    ) -> BoxFuture<'a, Result<(), ViewError>> {
        Box::pin(async { unimplemented!("not used by compaction") })
    }

    fn append_system_prompt<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _append_system_prompt: Option<String>,
    ) -> BoxFuture<'a, Result<(), ViewError>> {
        Box::pin(async { unimplemented!("not used by compaction") })
    }
}

impl ContextApi for FakeContext {
    fn create_session_context<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<ContextContext, ViewError>> {
        Box::pin(async { unimplemented!("not used by compaction") })
    }

    fn get_session_context<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<ContextContext>, ViewError>> {
        Box::pin(async { unimplemented!("not used by compaction") })
    }

    fn delete_session_context<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), ViewError>> {
        Box::pin(async { unimplemented!("not used by compaction") })
    }
}

struct FakeEngine;

impl CompactEngine for FakeEngine {
    fn compact<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _request: &'a RequestContext,
        _instructions: Option<String>,
        _direction: Option<CompactDirection>,
        _message_id: Option<MessageId>,
    ) -> BoxFuture<
        'a,
        Result<
            context_management_contracts::session_management::compact::CompactSummary,
            CompactError,
        >,
    > {
        Box::pin(async { Ok("summary text".to_owned().into()) })
    }
}

async fn mount_context(root: &cordis_plugin_sdk::Context) {
    root.plugin(
        FunctionPlugin::new(
            "test.context",
            move |run: PluginRunContext, _: Arc<()>| async move {
                run.provide(Arc::new(ContextService {
                    api: Box::new(FakeContext),
                }))?;
                Ok::<_, ResourceError>(())
            },
        ),
        (),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn compact_plugin_registers_summarize_routes() {
    use agent_plugin_http::Method;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};

    let (_runtime, root) = support::runtime();
    let session = Arc::new(support::FakeSession::new());
    let session_state = Arc::clone(&session);
    let session_id = SessionId::from("session");
    session.register(&session_id);
    session.set_messages(vec![
        support::message(
            "m1",
            Message::User,
            vec![MessageBlock::Text {
                text: "hello".to_owned(),
            }],
        ),
        support::message(
            "m2",
            Message::Assistant,
            vec![MessageBlock::Text {
                text: "hi".to_owned(),
            }],
        ),
    ]);
    root.plugin(support::FakeSessionPlugin, session)
        .await
        .unwrap();
    mount_context(&root).await;

    let routes = support::http::RecordedRoutes::default();
    root.plugin(
        support::http::FakeHttpPlugin {
            routes: routes.clone(),
        },
        (),
    )
    .await
    .unwrap();
    root.plugin(codeagent_plugin_session_state::SessionStatePlugin, ())
        .await
        .unwrap();
    root.plugin(CompactPlugin, ()).await.unwrap();
    assert!(support::http::wait_for_routes(&routes, 2).await);

    let service = root.get::<CompactService>().unwrap();
    service
        .call(|service, _| service.api.register_engine(Box::new(FakeEngine)))
        .unwrap()
        .unwrap();

    let router = routes
        .router(Method::POST, "/api/v2/session/{session_id}/summarize")
        .expect("v2 summarize route");
    enqueue_command(&root, r#"{"providerID":"provider","modelID":"model"}"#);
    let request = Request::builder()
        .method(axum::http::Method::POST)
        .uri("/api/v2/session/session/summarize")
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .extension(RequestPrincipal::Launcher)
        .body(Body::from(r#"{"providerID":"provider","modelID":"model"}"#))
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["summaryText"], "summary text", "{body}");
    let messages = session_state.messages_snapshot();
    assert_eq!(messages.len(), 2, "summarize must commit");
    assert!(matches!(messages[0], Message::CompactBoundary(_)));
    assert!(messages[1].conversation().is_some());
    assert!(
        matches!(&messages[1].blocks()[0], MessageBlock::Text { text } if text == "Compact summary\nsummary text")
    );

    let router = routes
        .router(Method::POST, "/api/v1/session/{session_id}/summarize")
        .expect("v1 summarize route");
    enqueue_command(&root, r#"{"providerID":"provider","modelID":"model"}"#);
    let request = Request::builder()
        .method(axum::http::Method::POST)
        .uri("/api/v1/session/session/summarize")
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .extension(RequestPrincipal::Launcher)
        .body(Body::from(r#"{"providerID":"provider","modelID":"model"}"#))
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(body.as_ref(), b"true");
}

/// 永不返回的引擎：用来证明 v1 只受理、不等模型。
struct HangingEngine {
    /// 确认压缩已真正进入引擎后才能发出中断。
    entered: Arc<tokio::sync::Notify>,
}

impl CompactEngine for HangingEngine {
    fn compact<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _request: &'a RequestContext,
        _instructions: Option<String>,
        _direction: Option<CompactDirection>,
        _message_id: Option<MessageId>,
    ) -> BoxFuture<
        'a,
        Result<
            context_management_contracts::session_management::compact::CompactSummary,
            CompactError,
        >,
    > {
        self.entered.notify_one();
        Box::pin(std::future::pending())
    }
}

/// 摘要正文带固定标记并记录调用次数的引擎。
struct MarkedEngine {
    marker: &'static str,
    calls: Arc<AtomicUsize>,
}

impl CompactEngine for MarkedEngine {
    fn compact<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _request: &'a RequestContext,
        _instructions: Option<String>,
        _direction: Option<CompactDirection>,
        _message_id: Option<MessageId>,
    ) -> BoxFuture<
        'a,
        Result<
            context_management_contracts::session_management::compact::CompactSummary,
            CompactError,
        >,
    > {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let marker = self.marker;
        Box::pin(async move { Ok(marker.to_owned().into()) })
    }
}

/// 只报告固定 token 数的计量服务：预备插件按它判断是否达到预备档位。
#[derive(Clone, Copy)]
struct FixedMeter(u64);

impl ContextTokenMeterApi for FixedMeter {
    fn get_token(
        &self,
        _session_id: &SessionId,
        messages: &[Message],
        _tools: &[ToolSchema],
        _model: &ModelRef,
        _input_only: bool,
    ) -> Result<u64, MeterError> {
        // 不含压缩边界的列表报告配置的固定 token 数；含压缩边界的列表是预备插件收益性校验的
        // 「压缩后」消息列表（边界、摘要、锚点之后的消息），按正文字符数估算，使它的 token 数
        // 小于当前上下文。
        if !messages
            .iter()
            .any(|message| matches!(message, Message::CompactBoundary(_)))
        {
            return Ok(self.0);
        }
        let chars: usize = messages
            .iter()
            .filter_map(|message| match message.blocks().first() {
                Some(MessageBlock::Text { text }) => Some(text.chars().count()),
                _ => None,
            })
            .sum();
        Ok((chars as u64).div_ceil(4))
    }

    fn get_effective_context_window_size(
        &self,
        _session_id: &SessionId,
        _model: &ModelRef,
    ) -> Result<ContextWindowLimits, MeterError> {
        Ok(ContextWindowLimits {
            context_window: 200_000,
            max_input: 200_000,
            max_output: 0,
        })
    }

    fn estimate_text(&self, _text: &str, _model: &ModelRef) -> Result<u64, MeterError> {
        Err(MeterError::EstimateFailed("test".to_owned()))
    }

    fn estimate_messages(
        &self,
        _messages: &[Message],
        _model: &ModelRef,
    ) -> Result<u64, MeterError> {
        Err(MeterError::EstimateFailed("test".to_owned()))
    }

    fn estimate_tools(&self, _tools: &[ToolSchema], _model: &ModelRef) -> Result<u64, MeterError> {
        Err(MeterError::EstimateFailed("test".to_owned()))
    }

    fn estimate_attachment(
        &self,
        _attachment: &context_management_contracts::session::AttachmentMessage,
        _model: &ModelRef,
    ) -> Result<TokenEstimate, MeterError> {
        Err(MeterError::EstimateFailed("test".to_owned()))
    }

    fn get_last_api_usage(
        &self,
        _session_id: &SessionId,
        _messages: &[Message],
    ) -> Result<Option<NormalizedTokenUsage>, MeterError> {
        Ok(None)
    }

    fn register_attachment_estimate(
        &self,
        _attachment_type: &str,
        _estimator: Box<dyn AttachmentEstimator>,
    ) -> Result<(), MeterError> {
        Err(MeterError::AlreadyRegistered)
    }

    fn get_token_category(
        &self,
        _session_id: &SessionId,
        _category: TokenCategory,
        _opts: &CategoryOpts,
    ) -> Result<u64, MeterError> {
        Err(MeterError::EstimateFailed("test".to_owned()))
    }

    fn get_token_details(
        &self,
        _session_id: &SessionId,
        _model: &ModelRef,
    ) -> Result<TokenDetails, MeterError> {
        Ok(TokenDetails::default())
    }

    fn count_tokens_via_api(
        &self,
        _session_id: &SessionId,
        _messages: &[Message],
        _tools: Option<&[ToolSchema]>,
    ) -> Result<u64, CountTokensError> {
        Err(CountTokensError::ApiUnavailable)
    }
}

const PREPARED_MARKER: &str = "prepared summary marker 5d1e";
const REACTIVE_MARKER: &str = "reactive summary marker 9c27";

/// 挂载两条新用例共用的部分：会话、上下文视图、HTTP 路由记录与压缩主流程。
async fn mount_summarize_harness() -> (
    cordis_plugin_sdk::Runtime,
    cordis_plugin_sdk::Context,
    support::FakeSession,
    support::http::RecordedRoutes,
) {
    let (runtime, root) = support::runtime();
    let session = support::FakeSession::new();
    let session_id = SessionId::from("session");
    session.register(&session_id);
    session.set_messages(vec![
        support::user_message("m1", "hello"),
        support::assistant_message("m2", "hi"),
    ]);
    root.plugin(support::FakeSessionPlugin, Arc::new(session.clone()))
        .await
        .unwrap();
    mount_context(&root).await;
    let routes = support::http::RecordedRoutes::default();
    root.plugin(
        support::http::FakeHttpPlugin {
            routes: routes.clone(),
        },
        (),
    )
    .await
    .unwrap();
    root.plugin(codeagent_plugin_session_state::SessionStatePlugin, ())
        .await
        .unwrap();
    root.plugin(CompactPlugin, ()).await.unwrap();
    assert!(support::http::wait_for_routes(&routes, 2).await);
    (runtime, root, session, routes)
}

/// 模拟 Controller 登记命令，执行和断言均走原 HTTP 路由。
fn enqueue_command(root: &cordis_plugin_sdk::Context, body: &str) {
    let request = EnqueueRequest {
        session_id: SessionId::from("session"),
        id: format!("command-{}", uuid::Uuid::new_v4()),
        owner: "compact".into(),
        principal: "launcher".into(),
        kind: WorkKind::Command("compact".into()),
        source: WorkSource::Client,
        payload: WorkPayload::Command {
            intent: compact_intent(&serde_json::from_str(body).unwrap()),
        },
        display: Some(WorkDisplay {
            text: "/compact".into(),
        }),
    };
    root.get::<SessionStateService>()
        .unwrap()
        .call(|service, _| service.api.enqueue(request))
        .unwrap()
        .unwrap();
}

/// 使用窗口模型构造与执行请求一致的意图。
fn queue_v2(root: &cordis_plugin_sdk::Context, auto: bool) {
    let model = support::window_model::model_a();
    enqueue_command(
        root,
        &serde_json::json!({
            "providerID": model.provider_id, "modelID": model.model_id, "auto": auto,
        })
        .to_string(),
    );
}

/// 未排队的外部压缩请求即使指定 auto 也不能执行。
#[tokio::test]
async fn summarize_requires_a_matching_ready_command() {
    let (_runtime, root, _session, routes) = mount_summarize_harness().await;
    let (status, _) = summarize_v2(&routes, true).await;
    assert_eq!(status, axum::http::StatusCode::CONFLICT);
    queue_v2(&root, false);
    let (status, _) = summarize_v2(&routes, true).await;
    assert_eq!(status, axum::http::StatusCode::CONFLICT);
    let view = root
        .get::<SessionStateService>()
        .unwrap()
        .call(|service, _| service.api.list(&SessionId::from("session")))
        .unwrap()
        .unwrap();
    assert!(view.ready_command.is_some());
}

/// 身份和前序输入都应在领取前核实；拒绝请求不能让队列变化。
#[tokio::test]
async fn summarize_requires_owner_and_idle_session() {
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use session_state_contracts::{AcquireRequest, AcquireTarget, PromptMode, SessionStatus};
    let (_runtime, root, _session, routes) = mount_summarize_harness().await;
    let sid = SessionId::from("session");
    let state = root.get::<SessionStateService>().unwrap();
    state
        .call(|svc, _| {
            svc.api
                .enqueue(EnqueueRequest {
                    session_id: sid.clone(),
                    id: "first".into(),
                    owner: "agent_runtime".into(),
                    principal: "launcher".into(),
                    kind: WorkKind::Prompt,
                    source: WorkSource::Client,
                    payload: WorkPayload::Prompt {
                        mode: PromptMode::NextRun,
                        key: "model".into(),
                        data: Arc::new(()),
                    },
                    display: Some(WorkDisplay {
                        text: "hello".into(),
                    }),
                })
                .unwrap();
            let item = svc
                .api
                .acquire(AcquireRequest {
                    session_id: sid.clone(),
                    owner: "agent_runtime".into(),
                    principal: "launcher".into(),
                    target: AcquireTarget::StartPrompt {
                        head: "first".into(),
                        cancel: core_contracts::CancellationToken::new(),
                    },
                })
                .unwrap()
                .pop()
                .unwrap();
            svc.api.consume(&[&item.work_token]).unwrap();
            svc.api.release(item.work_token).unwrap();
        })
        .unwrap();
    let body = r#"{"providerID":"provider","modelID":"model"}"#;
    enqueue_command(&root, body);
    let router = routes
        .router(
            agent_plugin_http::Method::POST,
            "/api/v2/session/{session_id}/summarize",
        )
        .unwrap();
    let send = |principal: Option<RequestPrincipal>| {
        let mut request = Request::builder()
            .method("POST")
            .uri("/api/v2/session/session/summarize")
            .header("content-type", "application/json")
            .body(Body::from(body))
            .unwrap();
        if let Some(principal) = principal {
            request.extensions_mut().insert(principal);
        }
        router.clone().oneshot(request)
    };
    assert_eq!(send(None).await.unwrap().status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        send(Some(RequestPrincipal::Launcher))
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    state
        .call(|svc, _| {
            svc.api
                .transition_status(&sid, SessionStatus::Busy, SessionStatus::Idle)
        })
        .unwrap()
        .unwrap();
    let device = RequestPrincipal::Device {
        owner_id: "other".into(),
    };
    assert_eq!(
        send(Some(device)).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    let view = state.call(|svc, _| svc.api.list(&sid)).unwrap().unwrap();
    assert!(view.ready_command.is_some());
}

/// 调一次 v2 摘要接口，返回响应状态与 `summaryText`。
///
/// 请求体里的模型与窗口模型替身解析出的会话模型一致：预备摘要按该模型生成，校验链比对
/// 模型后才会交付。`auto` 为真时以自动触发调用；预备摘要只在自动触发时交付（D1-6）。
async fn summarize_v2(
    routes: &support::http::RecordedRoutes,
    auto: bool,
) -> (axum::http::StatusCode, String) {
    use agent_plugin_http::Method;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    let router = routes
        .router(Method::POST, "/api/v2/session/{session_id}/summarize")
        .expect("v2 summarize route");
    let model = support::window_model::model_a();
    let body = format!(
        r#"{{"providerID":"{}","modelID":"{}","auto":{auto}}}"#,
        model
            .provider_id
            .as_deref()
            .expect("window model has a provider"),
        model.model_id
    );
    let request = Request::builder()
        .method(axum::http::Method::POST)
        .uri("/api/v2/session/session/summarize")
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .extension(RequestPrincipal::Launcher)
        .body(Body::from(body))
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    (
        status,
        body["summaryText"].as_str().unwrap_or_default().to_owned(),
    )
}

#[tokio::test]
async fn v1_summarize_accepts_without_waiting_for_the_engine() {
    use agent_plugin_http::Method;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};

    let (_runtime, root) = support::runtime();
    let session = Arc::new(support::FakeSession::new());
    let session_state = Arc::clone(&session);
    let session_id = SessionId::from("session");
    session.register(&session_id);
    session.set_messages(vec![
        support::message(
            "m1",
            Message::User,
            vec![MessageBlock::Text {
                text: "hello".to_owned(),
            }],
        ),
        support::message(
            "m2",
            Message::Assistant,
            vec![MessageBlock::Text {
                text: "hi".to_owned(),
            }],
        ),
    ]);
    root.plugin(support::FakeSessionPlugin, session)
        .await
        .unwrap();
    mount_context(&root).await;

    let routes = support::http::RecordedRoutes::default();
    root.plugin(
        support::http::FakeHttpPlugin {
            routes: routes.clone(),
        },
        (),
    )
    .await
    .unwrap();
    root.plugin(codeagent_plugin_session_state::SessionStatePlugin, ())
        .await
        .unwrap();
    root.plugin(CompactPlugin, ()).await.unwrap();
    assert!(support::http::wait_for_routes(&routes, 2).await);

    root.get::<CompactService>()
        .unwrap()
        .call(|service, _| {
            service.api.register_engine(Box::new(HangingEngine {
                entered: Arc::default(),
            }))
        })
        .unwrap()
        .unwrap();

    let router = routes
        .router(Method::POST, "/api/v1/session/{session_id}/summarize")
        .expect("v1 summarize route");
    enqueue_command(&root, r#"{"providerID":"provider","modelID":"model"}"#);
    let request = Request::builder()
        .method(axum::http::Method::POST)
        .uri("/api/v1/session/session/summarize")
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .extension(RequestPrincipal::Launcher)
        .body(Body::from(r#"{"providerID":"provider","modelID":"model"}"#))
        .unwrap();
    let response = tokio::time::timeout(Duration::from_secs(2), router.clone().oneshot(request))
        .await
        .expect("v1 必须当场返回受理结果，不能等引擎")
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(body.as_ref(), b"true");
    // 引擎还挂着，会话里没有压缩结果：v1 的 true 只代表受理。
    assert_eq!(session_state.messages_snapshot().len(), 2);
    let duplicate = Request::builder()
        .method(axum::http::Method::POST)
        .uri("/api/v1/session/session/summarize")
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .extension(RequestPrincipal::Launcher)
        .body(Body::from(r#"{"providerID":"provider","modelID":"model"}"#))
        .unwrap();
    assert_eq!(
        router.oneshot(duplicate).await.unwrap().status(),
        StatusCode::CONFLICT
    );
    root.get::<SessionStateService>()
        .unwrap()
        .call(|svc, _| svc.api.abort(&session_id))
        .unwrap()
        .unwrap();
}

/// 手动压缩被响应式路径接管后，网络断开保持占用，取消必须能唤醒引擎并释放命令。
#[tokio::test]
async fn abort_reaches_reactive_takeover_after_disconnect() {
    let _env = support::env_lock::env_lock();
    let (_runtime, root, session, routes) = mount_summarize_harness().await;
    support::window_model::mount_window_model(&root, 200_000).await;
    let entered = Arc::new(tokio::sync::Notify::new());
    let engine = HangingEngine {
        entered: entered.clone(),
    };
    root.get::<CompactService>()
        .unwrap()
        .call(|service, _| service.api.register_engine(Box::new(engine)))
        .unwrap()
        .unwrap();
    root.plugin(CompactReactivePlugin, ()).await.unwrap();
    queue_v2(&root, false);
    // SAFETY: 由本测试进程的环境锁保护，检查结果前恢复。
    unsafe { std::env::set_var("CODEAGENT_FORCE_REACTIVE_ONLY", "1") };
    let http = tokio::spawn(async move { summarize_v2(&routes, false).await });
    let running = tokio::time::timeout(Duration::from_secs(2), entered.notified()).await;
    // SAFETY: 仍持有同一环境锁。
    unsafe { std::env::remove_var("CODEAGENT_FORCE_REACTIVE_ONLY") };
    running.expect("reactive engine started");
    http.abort();
    assert!(http.await.unwrap_err().is_cancelled());
    let state = root.get::<SessionStateService>().unwrap();
    let sid = SessionId::from("session");
    let queue = || state.call(|svc, _| svc.api.list(&sid)).unwrap().unwrap();
    assert_eq!(
        queue().items[0].status,
        session_state_contracts::WorkStatus::Running
    );
    state.call(|svc, _| svc.api.abort(&sid)).unwrap().unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while !queue().items.is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("reactive takeover released its command");
    assert_eq!(session.messages_snapshot().len(), 2);
}

/// 挂载只报告固定 token 数的计量服务；`tokens` 为 140000 时达到预备档位。
async fn mount_meter(root: &cordis_plugin_sdk::Context, tokens: u64) {
    root.plugin(
        FunctionPlugin::new(
            "test.meter",
            move |run: PluginRunContext, _: Arc<()>| async move {
                run.provide(Arc::new(ContextTokenMeterService {
                    api: Box::new(FixedMeter(tokens)),
                }))?;
                Ok::<_, ResourceError>(())
            },
        ),
        (),
    )
    .await
    .unwrap();
}

/// 发布一次轮次开始阶段事件，让预备插件在后台生成摘要。
fn turn_start(root: &cordis_plugin_sdk::Context) {
    use agent_runtime_contracts::execution_and_scheduling::RunId;
    use agent_runtime_contracts::services::execution_and_scheduling::events::LoopStageEvent;
    use agent_runtime_contracts::services::execution_and_scheduling::{
        LoopStage, LoopStageNotification,
    };
    use core_contracts::TurnId;

    let notification = LoopStageNotification {
        session_id: SessionId::from("session"),
        run_id: RunId::new("r"),
        turn_id: Some(TurnId::new("t1")),
        stage: LoopStage::TurnStart,
    };
    root.emit::<LoopStageEvent>(support::agent_runtime_events::stage_event(notification))
        .unwrap();
}

/// SDV for v2 摘要接口：预备摘要经自动触发的压缩提交后，v2 摘要接口能读到预备摘要。
///
/// # Brief
/// 预备开关开启，上下文达到预备档位，轮次开始后预备摘要就绪；以自动触发调 v2 摘要接口，
/// 断言状态为 200、返回的 `summaryText` 是预备摘要正文，摘要消息存在于会话中，且引擎只在
/// 后台生成时被调用 1 次。
#[tokio::test]
async fn v2_summary_is_found_after_prepared_summary_commit() {
    let _env = support::env_lock::env_lock();
    // SAFETY: 本用例持有环境变量锁，串行改动进程级开关。
    unsafe {
        std::env::set_var("CODEAGENT3_PREPARED_COMPACTION", "1");
        std::env::remove_var("DISABLE_PREPARED_COMPACTION");
    }
    let (_runtime, root, session, routes) = mount_summarize_harness().await;
    mount_meter(&root, 140_000).await;
    support::window_model::mount_window_model(&root, 200_000).await;
    let calls = Arc::new(AtomicUsize::new(0));
    root.get::<CompactService>()
        .unwrap()
        .call({
            let calls = Arc::clone(&calls);
            move |service: &CompactService, _| {
                service.api.register_engine(Box::new(MarkedEngine {
                    marker: PREPARED_MARKER,
                    calls,
                }))
            }
        })
        .unwrap()
        .unwrap();
    root.plugin(CompactPreparePlugin, ()).await.unwrap();

    turn_start(&root);
    tokio::time::sleep(Duration::from_millis(60)).await;
    queue_v2(&root, true);
    let (status, summary_text) = summarize_v2(&routes, true).await;
    // SAFETY: 本用例持有环境变量锁；断言前恢复，避免影响后续用例。
    unsafe { std::env::remove_var("CODEAGENT3_PREPARED_COMPACTION") };

    assert_eq!(status, axum::http::StatusCode::OK);
    // `summaryText` 是不带摘要前缀的正文；会话里的摘要消息带前缀。
    assert_eq!(summary_text, PREPARED_MARKER);
    // 命中预备摘要：v2 摘要接口没有再调用引擎，只有后台预生成的那 1 次。
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let messages = session.messages_snapshot();
    assert_eq!(messages.len(), 2);
    assert!(matches!(messages[0], Message::CompactBoundary(_)));
    assert!(
        matches!(&messages[1].blocks()[0], MessageBlock::Text { text } if *text == format!("Compact summary\n{summary_text}"))
    );
}

/// 手动压缩提交后发布 `session/compacted`，并在压缩返回前等到订阅方执行完成：v2 摘要接口返回时，
/// 订阅方（例如重放 SessionStart hook 的订阅方）已经处理完这次压缩。
#[tokio::test]
async fn manual_summarize_waits_for_session_compacted_subscribers() {
    use context_management_contracts::session_management::compact::{
        CompactTrigger, SessionCompacted,
    };
    use context_management_contracts::session_management::service::compact::SessionCompactedEvent;
    use cordis_plugin_sdk::{Listener, ListenerOptions, Plugin};
    use std::convert::Infallible;
    use std::sync::Mutex;

    const MANUAL_MARKER: &str = "manual summary marker 3f0a";

    /// 订阅 `session/compacted` 的探针插件：停留一会儿再记录，发布方若不等待就赶不上断言。
    struct CompactedRecorder {
        seen: Arc<Mutex<Vec<(SessionId, CompactTrigger)>>>,
    }

    impl Plugin for CompactedRecorder {
        type Config = ();
        type Input = ();
        type PrepareError = Infallible;
        type ApplyError = ResourceError;

        fn name(&self) -> &str {
            "test.session-compacted-recorder"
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
            ctx.on(Listener::<SessionCompactedEvent>::observer(
                move |_ctx, envelope: EventEnvelope<SessionCompacted>| {
                    let seen = Arc::clone(&seen);
                    async move {
                        tokio::time::sleep(Duration::from_millis(30_u64)).await;
                        let session_id = envelope.session_id();
                        seen.lock()
                            .unwrap()
                            .push((session_id, envelope.properties.trigger));
                        Ok(())
                    }
                },
            )
            .options(ListenerOptions::global()))?;
            Ok(())
        }
    }

    let (_runtime, root, _session, routes) = mount_summarize_harness().await;
    support::window_model::mount_window_model(&root, 200_000).await;
    root.get::<CompactService>()
        .unwrap()
        .call(|service: &CompactService, _| {
            service.api.register_engine(Box::new(MarkedEngine {
                marker: MANUAL_MARKER,
                calls: Arc::new(AtomicUsize::new(0_usize)),
            }))
        })
        .unwrap()
        .unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    root.plugin(
        CompactedRecorder {
            seen: Arc::clone(&seen),
        },
        (),
    )
    .await
    .unwrap();

    queue_v2(&root, false);
    let (status, summary_text) = summarize_v2(&routes, false).await;

    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(summary_text, MANUAL_MARKER);
    assert_eq!(
        seen.lock().unwrap().as_slice(),
        [(SessionId::from("session"), CompactTrigger::Manual)],
        "summarize must not return before the session/compacted subscribers ran"
    );
}

/// SDV for 仅响应式模式：手动压缩被接管并提交后，v2 摘要接口能读到接管生成的摘要。
///
/// # Brief
/// 仅响应式模式开启，调 v2 摘要接口，断言状态为 200、返回的 `summaryText` 是响应式路径生成的
/// 摘要正文，引擎被调用 1 次，会话里写入的是同一段摘要。
#[tokio::test]
async fn v2_summary_is_found_after_taken_over_manual_compaction() {
    let _env = support::env_lock::env_lock();
    let (_runtime, root, session, routes) = mount_summarize_harness().await;
    support::window_model::mount_window_model(&root, 200_000).await;
    let calls = Arc::new(AtomicUsize::new(0));
    root.get::<CompactService>()
        .unwrap()
        .call({
            let calls = Arc::clone(&calls);
            move |service: &CompactService, _| {
                service.api.register_engine(Box::new(MarkedEngine {
                    marker: REACTIVE_MARKER,
                    calls,
                }))
            }
        })
        .unwrap()
        .unwrap();
    root.plugin(CompactReactivePlugin, ()).await.unwrap();
    // SAFETY: 本用例持有环境变量锁，串行改动进程级开关。
    unsafe { std::env::set_var("CODEAGENT_FORCE_REACTIVE_ONLY", "1") };

    queue_v2(&root, false);
    let (status, summary_text) = summarize_v2(&routes, false).await;
    // SAFETY: 本用例持有环境变量锁；断言前恢复，避免影响后续用例。
    unsafe { std::env::remove_var("CODEAGENT_FORCE_REACTIVE_ONLY") };

    assert_eq!(status, axum::http::StatusCode::OK);
    // `summaryText` 是不带摘要前缀的正文；会话里的摘要消息带前缀。
    assert_eq!(summary_text, REACTIVE_MARKER);
    // 摘要由响应式路径经引擎生成 1 次，主流程只负责提交。
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let messages = session.messages_snapshot();
    assert_eq!(messages.len(), 2);
    assert!(matches!(messages[0], Message::CompactBoundary(_)));
    assert!(
        matches!(&messages[1].blocks()[0], MessageBlock::Text { text } if *text == format!("Compact summary\n{summary_text}"))
    );
}

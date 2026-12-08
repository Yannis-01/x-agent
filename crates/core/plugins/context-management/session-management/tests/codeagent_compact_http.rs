//! compact HTTP 端点归属：summarize 由 compact 插件注册，而不是 session-controller。

mod support;

use std::sync::Arc;
use std::time::Duration;

use codeagent_plugin_session_management::plugin::codeagent::compact::CompactPlugin;
use context_management_contracts::BoxFuture;
use context_management_contracts::context::context_token_meter::NormalizedTokenUsage;
use context_management_contracts::context::service::ContextService;
use context_management_contracts::context::{
    ContextApi, ContextCommandArgs, ContextContext, ContextContextApi, ContextData, RequestContext,
    ViewError,
};
use context_management_contracts::pending_deps::QuerySource;
use context_management_contracts::session::{
    MessageBlock, MessageId, MessageKind, MessageRevision, MessageRole,
};
use context_management_contracts::session_management::compact::{
    CompactDirection, CompactEngine, CompactError,
};
use context_management_contracts::session_management::service::compact::CompactService;
use cordis_plugin_sdk::sdk::FunctionPlugin;
use cordis_plugin_sdk::{PluginRunContext, ResourceError};
use core_contracts::{ModelRef, SessionId};
use http_body_util::BodyExt;
use tower::ServiceExt;

struct FakeContext;

impl ContextContextApi for FakeContext {
    fn get_request_context<'a>(
        &'a self,
        session_id: &'a SessionId,
        _revision: Option<MessageRevision>,
        model: ModelRef,
        query_source: QuerySource,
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
    ) -> BoxFuture<'a, Result<String, CompactError>> {
        Box::pin(async { Ok("summary text".to_owned()) })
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
            MessageRole::User,
            MessageKind::Conversation,
            vec![MessageBlock::Text("hello".to_owned())],
        ),
        support::message(
            "m2",
            MessageRole::Assistant,
            MessageKind::Conversation,
            vec![MessageBlock::Text("hi".to_owned())],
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
    let request = Request::builder()
        .method(axum::http::Method::POST)
        .uri("/api/v2/session/session/summarize")
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"providerID":"provider","modelID":"model"}"#))
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["summaryText"], "summary text", "{body}");
    let messages = session_state.messages_snapshot();
    assert_eq!(messages.len(), 2, "summarize must commit");
    assert_eq!(messages[0].kind, MessageKind::CompactBoundary);
    assert_eq!(messages[1].kind, MessageKind::Conversation);
    assert!(
        matches!(&messages[1].content[0], MessageBlock::Text(text) if text == "Compact summary\nsummary text")
    );

    let router = routes
        .router(Method::POST, "/api/v1/session/{session_id}/summarize")
        .expect("v1 summarize route");
    let request = Request::builder()
        .method(axum::http::Method::POST)
        .uri("/api/v1/session/session/summarize")
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"providerID":"provider","modelID":"model"}"#))
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(body.as_ref(), b"true");
}

/// 永不返回的引擎：用来证明 v1 只受理、不等模型。
struct HangingEngine;

impl CompactEngine for HangingEngine {
    fn compact<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _request: &'a RequestContext,
        _instructions: Option<String>,
        _direction: Option<CompactDirection>,
        _message_id: Option<MessageId>,
    ) -> BoxFuture<'a, Result<String, CompactError>> {
        Box::pin(std::future::pending())
    }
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
            MessageRole::User,
            MessageKind::Conversation,
            vec![MessageBlock::Text("hello".to_owned())],
        ),
        support::message(
            "m2",
            MessageRole::Assistant,
            MessageKind::Conversation,
            vec![MessageBlock::Text("hi".to_owned())],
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
    root.plugin(CompactPlugin, ()).await.unwrap();
    assert!(support::http::wait_for_routes(&routes, 2).await);

    root.get::<CompactService>()
        .unwrap()
        .call(|service, _| service.api.register_engine(Box::new(HangingEngine)))
        .unwrap()
        .unwrap();

    let router = routes
        .router(Method::POST, "/api/v1/session/{session_id}/summarize")
        .expect("v1 summarize route");
    let request = Request::builder()
        .method(axum::http::Method::POST)
        .uri("/api/v1/session/session/summarize")
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"providerID":"provider","modelID":"model"}"#))
        .unwrap();
    let response = tokio::time::timeout(Duration::from_secs(2), router.oneshot(request))
        .await
        .expect("v1 必须当场返回受理结果，不能等引擎")
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(body.as_ref(), b"true");
    // 引擎还挂着，会话里没有压缩结果：v1 的 true 只代表受理。
    assert_eq!(session_state.messages_snapshot().len(), 2);
}

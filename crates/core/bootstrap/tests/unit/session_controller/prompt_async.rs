//! `/api/v2/session/{id}/prompt_async` 的认证、会话可见性、parts 校验与回执测试。

use super::*;
use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::*;
use codeagent_plugin_agent_runtime::{
    AgentRuntimeService, DefaultLoopFactory, InMemorySessionDelegate, SharedModel,
};
use core_contracts::{CancellationToken, KernelMessage};
use core_wire::responses::prompt::{AcceptedPromptResponse, AcceptedPromptResponseStatus};
use std::sync::Arc;

const TOKEN: &str = "secret";

fn prompt_body(prompt: &str) -> String {
    format!(r#"{{"parts":[{{"type":"text","text":"{prompt}"}}]}}"#)
}

fn post(path: &str) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(path)
        .header("authorization", format!("Bearer {TOKEN}"))
        .header("content-type", "application/json")
        .body(Body::from(prompt_body("hello")))
        .unwrap()
}

fn post_body(path: &str, body: String) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(path)
        .header("authorization", format!("Bearer {TOKEN}"))
        .header("content-type", "application/json")
        .body(Body::from(body))
        .unwrap()
}

async fn create_session(app: &axum::Router, session: &str) {
    let request = Request::builder()
        .method("POST")
        .uri("/api/v1/sessions")
        .header("authorization", format!("Bearer {TOKEN}"))
        .header("content-type", "application/json")
        .body(Body::from(format!(r#"{{"session_id":"{session}"}}"#)))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(request).await.unwrap().status(),
        StatusCode::CREATED
    );
}

#[tokio::test]
async fn prompt_async_requires_write_auth_and_a_visible_session() {
    let (_host, controller) = detached_agent_controller(default_agent_service).await;
    let mut state = ServerState::with_auth_token(TOKEN);
    state.agent_controller = Some(controller);
    let app = router(state);
    let unauthorized = Request::builder()
        .method("POST")
        .uri("/api/v2/session/s/prompt_async")
        .header("content-type", "application/json")
        .body(Body::from(prompt_body("hello")))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(unauthorized).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );

    assert_eq!(
        app.clone()
            .oneshot(post("/api/v2/session/missing/prompt_async"))
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );

    create_session(&app, "s").await;
    assert_eq!(
        app.oneshot(post("/api/v2/session/s/prompt_async"))
            .await
            .unwrap()
            .status(),
        StatusCode::ACCEPTED
    );
}

#[tokio::test]
async fn prompt_async_rejects_blank_parts_and_unknown_fields() {
    let app = router(ServerState::with_auth_token(TOKEN));
    create_session(&app, "s").await;

    for body in [
        r#"{"parts":[]}"#.to_owned(),
        prompt_body("   "),
        r#"{"parts":[{"type":"text","text":"hello"}],"unknown":true}"#.to_owned(),
    ] {
        assert_eq!(
            app.clone()
                .oneshot(post_body("/api/v2/session/s/prompt_async", body))
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        app.oneshot(post("/api/v2/session/%20s%20/prompt_async"))
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
}

struct EchoModel;
impl ModelRequestDelegate for EchoModel {
    async fn execute_model_request(
        &self,
        input: ModelRequestInput,
        _: CancellationToken,
    ) -> Result<ModelRequestOutput, ModelRequestFailure> {
        let text = input
            .messages
            .iter()
            .rev()
            .find_map(|message| match message {
                KernelMessage::User(text) => Some(text.clone()),
                _ => None,
            })
            .unwrap_or_default();
        Ok(ModelRequestOutput {
            submitted: true,
            response: format!("echo: {text}"),
            ..Default::default()
        })
    }
}

#[tokio::test]
async fn prompt_async_starts_a_loop_and_returns_a_v2_receipt() {
    let (_host, controller) = detached_agent_controller(|ctx| {
        AgentRuntimeService::with_model(ctx, RuntimeConfig::default(), SharedModel::new(EchoModel))
            .expect("valid agent service")
    })
    .await;
    let mut state = ServerState::with_auth_token(TOKEN);
    state.agent_controller = Some(controller);
    let app = router(state.clone());
    create_session(&app, "s").await;

    let response = app
        .oneshot(post("/api/v2/session/s/prompt_async"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    let receipt: AcceptedPromptResponse = serde_json::from_slice(&body).unwrap();
    assert_eq!(receipt.session_id, "s");
    assert_eq!(receipt.status, AcceptedPromptResponseStatus::Started);
    assert!(!receipt.prompt_id.is_empty());
    assert!(!receipt.message_id.is_empty());
    assert_eq!(receipt.workspace_id, "workspace-local");
    assert_eq!(receipt.command_uuid, None);

    let report = state
        .agent_controller
        .as_ref()
        .unwrap()
        .get(&"s".into())
        .unwrap()
        .wait_run(receipt.prompt_id.into())
        .await
        .unwrap();
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(report.reply.as_deref(), Some("echo: hello"));
}

#[tokio::test]
async fn prompt_async_rejects_recovery_isolated_sessions() {
    struct RecoveryProjection;
    impl context_management_contracts::SessionProjectionReader for RecoveryProjection {
        fn session_visible(
            &self,
            _: &str,
            _: Option<&str>,
        ) -> Result<bool, context_management_contracts::SessionProjectionError> {
            Ok(true)
        }
        fn turn_owned(
            &self,
            _: &str,
            _: &str,
        ) -> Result<bool, context_management_contracts::SessionProjectionError> {
            Ok(true)
        }
        fn read_session_projection(
            &self,
            session_id: &str,
            _: Option<&str>,
            _: &str,
        ) -> Result<
            Option<context_management_contracts::SessionProjection>,
            context_management_contracts::SessionProjectionError,
        > {
            Ok(Some(context_management_contracts::SessionProjection {
                session_id: session_id.to_owned(),
                owner_id: "local-user".to_owned(),
                state: "RecoveryError".to_owned(),
                state_version: 1,
                retention_until: String::new(),
                snapshot: None,
                branch_catalog: None,
                recovery: None,
            }))
        }
    }

    let mut state = ServerState::with_auth_token(TOKEN);
    state.bind_session_projection(Arc::new(
        context_management_contracts::services::SessionProjectionService::new(Arc::new(
            RecoveryProjection,
        )),
    ));
    let response = router(state)
        .oneshot(post("/api/v2/session/isolated/prompt_async"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    let problem: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(problem["code"], "session_recovery_required");
}

#[tokio::test]
async fn prompt_async_maps_capacity_exhaustion_to_resource_exhausted() {
    let (_host, controller) = detached_agent_controller(|ctx| {
        AgentRuntimeService::with_delegates(
            ctx,
            RuntimeConfig {
                max_instances: 1,
                ..Default::default()
            },
            DefaultLoopFactory::default(),
            InMemorySessionDelegate::default(),
        )
        .expect("valid agent service")
    })
    .await;
    let mut state = ServerState::with_auth_token(TOKEN);
    state.agent_controller = Some(controller);
    let app = router(state);
    create_session(&app, "first").await;
    create_session(&app, "second").await;

    assert_eq!(
        app.clone()
            .oneshot(post("/api/v2/session/first/prompt_async"))
            .await
            .unwrap()
            .status(),
        StatusCode::ACCEPTED
    );
    let response = app
        .oneshot(post("/api/v2/session/second/prompt_async"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    let problem: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(problem["code"], "resource_exhausted");
}

#[tokio::test]
async fn legacy_v1_prompt_route_is_gone() {
    let app = router(ServerState::with_auth_token(TOKEN));
    create_session(&app, "s").await;
    assert_eq!(
        app.oneshot(post("/api/v1/sessions/s/promptAsync"))
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
}

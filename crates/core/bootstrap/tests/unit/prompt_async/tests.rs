//! `promptAsync` 路由的认证、会话可见性、回执与容量映射测试。

use super::*;
use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::*;
use codeagent_plugin_agent_runtime::{AgentRuntime, SharedModel};
use core_contracts::{CancellationToken, KernelMessage};
use std::sync::Arc;

const TOKEN: &str = "secret";

fn post(path: &str) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(path)
        .header("authorization", format!("Bearer {TOKEN}"))
        .header("content-type", "application/json")
        .body(Body::from(r#"{"prompt":"hello"}"#))
        .unwrap()
}

fn post_body(path: &str, body: &'static str) -> Request<Body> {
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
    let app = router(ServerState::with_auth_token(TOKEN));
    let unauthorized = Request::builder()
        .method("POST")
        .uri("/api/v1/sessions/s/promptAsync")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"prompt":"hello"}"#))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(unauthorized).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );

    assert_eq!(
        app.clone()
            .oneshot(post("/api/v1/sessions/missing/promptAsync"))
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );

    create_session(&app, "s").await;
    assert_eq!(
        app.oneshot(post("/api/v1/sessions/s/promptAsync"))
            .await
            .unwrap()
            .status(),
        StatusCode::ACCEPTED
    );
}

#[tokio::test]
async fn prompt_async_rejects_blank_prompts_and_padded_session_ids() {
    let app = router(ServerState::with_auth_token(TOKEN));
    create_session(&app, "s").await;

    assert_eq!(
        app.clone()
            .oneshot(post_body(
                "/api/v1/sessions/s/promptAsync",
                r#"{"prompt":"  "}"#
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        app.clone()
            .oneshot(post_body(
                "/api/v1/sessions/s/promptAsync",
                r#"{"prompt":"hello","unknown":true}"#
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        app.oneshot(post("/api/v1/sessions/%20s%20/promptAsync"))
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
async fn prompt_async_starts_a_loop_and_returns_a_receipt() {
    let mut state = ServerState::with_auth_token(TOKEN);
    state.agent_runtime = Arc::new(
        AgentRuntime::with_model(RuntimeConfig::default(), SharedModel::new(EchoModel)).unwrap(),
    );
    let app = router(state.clone());
    create_session(&app, "s").await;

    let response = app
        .oneshot(post("/api/v1/sessions/s/promptAsync"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    let receipt: core_wire::PromptAsyncReceipt = serde_json::from_slice(&body).unwrap();
    assert_eq!(receipt.session_id, "s");
    assert_eq!(receipt.state, "started");
    assert!(receipt.run_id.is_some());
    assert_eq!(receipt.queue_position, None);

    let report = state
        .agent_runtime
        .get(&"s".into())
        .unwrap()
        .wait(receipt.submission_id.into())
        .await
        .unwrap();
    let SubmissionOutcome::Executed(run) = report.outcome else {
        panic!("promptAsync did not execute a run");
    };
    assert_eq!(run.outcome, LoopOutcome::Completed);
    assert_eq!(run.reply.as_deref(), Some("echo: hello"));
}

#[tokio::test]
async fn prompt_async_rejects_recovery_isolated_sessions() {
    struct RecoveryProjection;
    impl session_management_contracts::SessionProjectionReader for RecoveryProjection {
        fn session_visible(
            &self,
            _: &str,
            _: Option<&str>,
        ) -> Result<bool, session_management_contracts::SessionProjectionError> {
            Ok(true)
        }
        fn turn_owned(
            &self,
            _: &str,
            _: &str,
        ) -> Result<bool, session_management_contracts::SessionProjectionError> {
            Ok(true)
        }
        fn read_session_projection(
            &self,
            session_id: &str,
            _: Option<&str>,
            _: &str,
        ) -> Result<
            Option<session_management_contracts::SessionProjection>,
            session_management_contracts::SessionProjectionError,
        > {
            Ok(Some(session_management_contracts::SessionProjection {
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
        session_management_contracts::services::SessionProjectionService::new(Arc::new(
            RecoveryProjection,
        )),
    ));
    let response = router(state)
        .oneshot(post("/api/v1/sessions/isolated/promptAsync"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    let problem: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(problem["code"], "session_recovery_required");
}

#[tokio::test]
async fn prompt_async_maps_capacity_exhaustion_to_resource_exhausted() {
    let mut state = ServerState::with_auth_token(TOKEN);
    state.agent_runtime = Arc::new(
        AgentRuntime::new(
            RuntimeConfig {
                max_instances: 1,
                ..Default::default()
            },
            codeagent_plugin_agent_runtime::DefaultLoopFactory::default(),
            codeagent_plugin_agent_runtime::InMemorySessionDelegate::default(),
        )
        .unwrap(),
    );
    let app = router(state);
    create_session(&app, "first").await;
    create_session(&app, "second").await;

    assert_eq!(
        app.clone()
            .oneshot(post("/api/v1/sessions/first/promptAsync"))
            .await
            .unwrap()
            .status(),
        StatusCode::ACCEPTED
    );
    let response = app
        .oneshot(post("/api/v1/sessions/second/promptAsync"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    let problem: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(problem["code"], "resource_exhausted");
}

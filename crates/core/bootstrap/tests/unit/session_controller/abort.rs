//! `/api/v2/session/{id}/abort` 的鉴权、会话级中止、幂等与排队继续测试。

use super::*;
use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::*;
use codeagent_plugin_agent_runtime::{AgentRuntimeService, SharedModel};
use core_contracts::CancellationToken;
use core_wire::responses::prompt::AcceptedPromptResponse;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::sync::Notify;

const TOKEN: &str = "secret";

fn post_prompt(path: &str, prompt: &str) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(path)
        .header("authorization", format!("Bearer {TOKEN}"))
        .header("content-type", "application/json")
        .body(Body::from(format!(
            r#"{{"parts":[{{"type":"text","text":"{prompt}"}}]}}"#
        )))
        .unwrap()
}

fn post_abort(path: &str) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(path)
        .header("authorization", format!("Bearer {TOKEN}"))
        .body(Body::empty())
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

async fn accepted_prompt(response: axum::response::Response) -> AcceptedPromptResponse {
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    serde_json::from_slice(&body).unwrap()
}

async fn abort_result(response: axum::response::Response) -> bool {
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    serde_json::from_slice(&body).unwrap()
}

#[derive(Clone)]
struct BlockingModel {
    calls: Arc<AtomicUsize>,
    entered: Arc<Notify>,
    release: Arc<Notify>,
}

impl ModelRequestDelegate for BlockingModel {
    async fn execute_model_request(
        &self,
        _: ModelRequestInput,
        _: CancellationToken,
    ) -> Result<ModelRequestOutput, ModelRequestFailure> {
        if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            self.entered.notify_one();
            // 故意不响应取消令牌，让第一个 Run 停在模型阶段，便于观察中止与排队。
            self.release.notified().await;
        }
        Ok(ModelRequestOutput {
            submitted: true,
            response: "released".into(),
            ..Default::default()
        })
    }
}

async fn blocking_state() -> (cordis_rs::Runtime, ServerState, Arc<Notify>, Arc<Notify>) {
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let model = BlockingModel {
        calls: Arc::new(AtomicUsize::new(0)),
        entered: entered.clone(),
        release: release.clone(),
    };
    let (host, controller) = detached_agent_controller(|ctx| {
        AgentRuntimeService::with_model(ctx, RuntimeConfig::default(), SharedModel::new(model))
            .expect("valid agent service")
    })
    .await;
    let mut state = ServerState::with_auth_token(TOKEN);
    state.agent_controller = Some(controller);
    (host, state, entered, release)
}

#[tokio::test]
async fn abort_requires_write_auth_and_a_visible_session() {
    let app = router(ServerState::with_auth_token(TOKEN));
    let unauthorized = Request::builder()
        .method("POST")
        .uri("/api/v2/session/s/abort")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(unauthorized).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        app.oneshot(post_abort("/api/v2/session/missing/abort"))
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn abort_without_active_run_returns_false() {
    let (_host, controller) = detached_agent_controller(default_agent_service).await;
    let mut state = ServerState::with_auth_token(TOKEN);
    state.agent_controller = Some(controller);
    let app = router(state);
    create_session(&app, "s").await;
    let response = app
        .oneshot(post_abort("/api/v2/session/s/abort"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(!abort_result(response).await);
}

#[tokio::test]
async fn abort_interrupts_the_active_run() {
    let (_host, state, entered, release) = blocking_state().await;
    let app = router(state.clone());
    create_session(&app, "s").await;
    let receipt = accepted_prompt(
        app.clone()
            .oneshot(post_prompt("/api/v2/session/s/prompt_async", "first"))
            .await
            .unwrap(),
    )
    .await;
    tokio::time::timeout(std::time::Duration::from_secs(3), entered.notified())
        .await
        .expect("model request must start");

    let response = app
        .clone()
        .oneshot(post_abort("/api/v2/session/s/abort"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(abort_result(response).await);
    release.notify_one();

    let report = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        state
            .agent_controller
            .as_ref()
            .unwrap()
            .get(&"s".into())
            .unwrap()
            .wait_run(receipt.prompt_id.into()),
    )
    .await
    .expect("run must settle after abort")
    .unwrap();
    assert_eq!(report.outcome, LoopOutcome::Interrupted);
}

#[tokio::test]
async fn abort_interrupts_only_the_active_run_and_queue_continues() {
    let (_host, state, entered, release) = blocking_state().await;
    let app = router(state.clone());
    create_session(&app, "s").await;
    let first = accepted_prompt(
        app.clone()
            .oneshot(post_prompt("/api/v2/session/s/prompt_async", "first"))
            .await
            .unwrap(),
    )
    .await;
    tokio::time::timeout(std::time::Duration::from_secs(3), entered.notified())
        .await
        .expect("first model request must start");
    let second = accepted_prompt(
        app.clone()
            .oneshot(post_prompt("/api/v2/session/s/prompt_async", "second"))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        second.status,
        core_wire::responses::prompt::AcceptedPromptResponseStatus::Queued
    );
    let queued_submission: SubmissionId = second.command_uuid.unwrap().into();

    let response = app
        .clone()
        .oneshot(post_abort("/api/v2/session/s/abort"))
        .await
        .unwrap();
    assert!(abort_result(response).await);
    release.notify_one();

    let handle = state
        .agent_controller
        .as_ref()
        .unwrap()
        .get(&"s".into())
        .unwrap();
    let first_report = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        handle.wait_run(first.prompt_id.into()),
    )
    .await
    .expect("first run must settle")
    .unwrap();
    assert_eq!(first_report.outcome, LoopOutcome::Interrupted);
    let second_report = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        handle.wait(queued_submission),
    )
    .await
    .expect("queued input must run after the active run stops")
    .unwrap();
    let SubmissionOutcome::Executed(run) = second_report.outcome else {
        panic!("queued input must execute after abort");
    };
    assert_eq!(run.outcome, LoopOutcome::Completed);
}

#[tokio::test]
async fn abort_is_idempotent_while_interrupting() {
    let (_host, state, entered, release) = blocking_state().await;
    let app = router(state.clone());
    create_session(&app, "s").await;
    let receipt = accepted_prompt(
        app.clone()
            .oneshot(post_prompt("/api/v2/session/s/prompt_async", "first"))
            .await
            .unwrap(),
    )
    .await;
    tokio::time::timeout(std::time::Duration::from_secs(3), entered.notified())
        .await
        .expect("model request must start");

    for _ in 0..2 {
        let response = app
            .clone()
            .oneshot(post_abort("/api/v2/session/s/abort"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(abort_result(response).await);
    }
    release.notify_one();
    let report = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        state
            .agent_controller
            .as_ref()
            .unwrap()
            .get(&"s".into())
            .unwrap()
            .wait_run(receipt.prompt_id.into()),
    )
    .await
    .expect("run must settle after abort")
    .unwrap();
    assert_eq!(report.outcome, LoopOutcome::Interrupted);
}

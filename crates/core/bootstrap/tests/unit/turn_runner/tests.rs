//! 持久输入、独占执行、审批续跑和终态提交的集成用例。

use super::*;
use crate::{ServerState, router};
use axum::body::Body;
use codeagent_plugin_agent_runtime::v1::agent_loop::{
    KernelContext, KernelLimits, KernelMessage, KernelModelProvider, KernelModelRequest,
    KernelTextGateway, ModelAction, ModelReply, ModelUsage, TextOperation, TextToolCall,
    TextToolOutcome,
};
use codeagent_plugin_session_management::storage::SqliteStore;
use core_contracts::{ApprovalId, CallContext, ErrorCategory, TurnState};
use http::{Request, StatusCode};
use std::{
    collections::VecDeque,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::Notify;
use tower::ServiceExt;

const SESSION: &str = "run-session";
const FIRST: &str = "run-session-turn-1";
const SECOND: &str = "run-session-turn-2";

#[path = "tests/checkpoint.rs"]
mod checkpoint;
#[path = "tests/history.rs"]
mod history;
#[path = "tests/model_failure.rs"]
mod model_failure;
#[path = "tests/provider_pin.rs"]
mod provider_pin;

fn context() -> KernelContext {
    let mut call = CallContext::new(
        "req-exec".into(),
        "trace-exec".into(),
        Instant::now() + Duration::from_secs(3),
        "local-user".into(),
    );
    call.session_id = Some(SESSION.into());
    call.turn_id = Some(FIRST.into());
    KernelContext {
        call,
        limits: KernelLimits::new(1024, 100, 100),
    }
}

async fn setup(inputs: &[&str]) -> ServerState {
    setup_with_store(SqliteStore::open_in_memory().unwrap(), inputs).await
}

async fn setup_with_store(store: SqliteStore, inputs: &[&str]) -> ServerState {
    let state = ServerState::try_with_storage(store).unwrap();
    let app = router(state.clone());
    let create = Request::builder()
        .method("POST")
        .uri("/api/v1/sessions")
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::json!({"session_id": SESSION}).to_string(),
        ))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(create).await.unwrap().status(),
        StatusCode::CREATED
    );
    for (index, input) in inputs.iter().enumerate() {
        let submit = Request::builder()
            .method("POST")
            .uri(format!("/api/v1/sessions/{SESSION}/turns"))
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::json!({
                    "request_id": format!("submit-{index}"),
                    "idempotency_key": format!("submit-key-{index}"),
                    "input": input,
                })
                .to_string(),
            ))
            .unwrap();
        assert_eq!(
            app.clone().oneshot(submit).await.unwrap().status(),
            StatusCode::ACCEPTED
        );
    }
    state
}

struct Provider {
    requests: Mutex<Vec<Vec<KernelMessage>>>,
    results: Mutex<VecDeque<Result<ModelAction, ErrorCategory>>>,
}

impl Provider {
    fn new(results: impl IntoIterator<Item = Result<ModelAction, ErrorCategory>>) -> Self {
        Self {
            requests: Mutex::default(),
            results: Mutex::new(results.into_iter().collect()),
        }
    }
}

impl KernelModelProvider for Provider {
    async fn complete(
        &self,
        request: KernelModelRequest<'_>,
        _: CallContext,
    ) -> Result<ModelReply, core_contracts::ModelFailure> {
        self.requests
            .lock()
            .unwrap()
            .push(request.messages.to_vec());
        Ok(ModelReply {
            action: self.results.lock().unwrap().pop_front().unwrap()?,
            usage: ModelUsage {
                output_tokens: 1,
                ..ModelUsage::default()
            },
        })
    }
}

#[derive(Default)]
struct TextGate {
    approved: AtomicBool,
    evaluations: Mutex<Vec<Option<ApprovalId>>>,
}

impl KernelTextGateway for TextGate {
    async fn invoke(
        &self,
        call: &TextToolCall,
        approval: Option<&ApprovalId>,
        _: CallContext,
    ) -> Result<TextToolOutcome, ErrorCategory> {
        self.evaluations.lock().unwrap().push(approval.cloned());
        if self.approved.load(Ordering::Acquire) && approval.is_some() {
            return Ok(TextToolOutcome::Completed(call.text.to_uppercase()));
        }
        Ok(TextToolOutcome::ApprovalRequired("approval-1".into()))
    }
}

#[tokio::test]
async fn reads_exact_durable_input_and_completes_before_activating_next() {
    let state = setup(&["persist this\nwith exact text", "queued"]).await;
    let provider = Provider::new([Ok(ModelAction::Final("final answer".into()))]);
    let gate = TextGate::default();
    let runner = TurnRunner::new(&provider, &gate);
    let outcome = runner
        .run_active(&state, &FIRST.into(), context())
        .await
        .unwrap();
    assert!(
        matches!(outcome, TurnRunOutcome::Completed { ref turn, ref text, .. } if turn.state == TurnState::Completed && text == "final answer")
    );
    assert_eq!(
        *provider.requests.lock().unwrap(),
        [[KernelMessage::User("persist this\nwith exact text".into())]]
    );
    assert_eq!(
        state
            .app
            .lock()
            .unwrap()
            .turn(&SECOND.into())
            .unwrap()
            .state,
        TurnState::Running
    );
    let duplicate = runner
        .run_active(&state, &FIRST.into(), context())
        .await
        .unwrap_err();
    assert!(matches!(duplicate, TurnRunnerError::NotActive));
    let storage = state.storage.as_ref().unwrap();
    assert_eq!(
        storage
            .read_events(SESSION, 0, 100)
            .unwrap()
            .iter()
            .filter(|event| event.event_type == "TurnCompleted")
            .count(),
        1
    );
}

struct PausedProvider {
    started: Notify,
    proceed: Notify,
}

impl KernelModelProvider for PausedProvider {
    async fn complete(
        &self,
        _: KernelModelRequest<'_>,
        _: CallContext,
    ) -> Result<ModelReply, core_contracts::ModelFailure> {
        self.started.notify_one();
        self.proceed.notified().await;
        Ok(ModelReply {
            action: ModelAction::Final("done".into()),
            usage: ModelUsage::default(),
        })
    }
}

#[tokio::test]
async fn independently_created_runners_share_the_turn_execution_claim() {
    let state = setup(&["concurrent"]).await;
    let provider = PausedProvider {
        started: Notify::new(),
        proceed: Notify::new(),
    };
    let gate = TextGate::default();
    let first = TurnRunner::new(&provider, &gate);
    let second = TurnRunner::new(&provider, &gate);
    let turn_id = FIRST.into();
    let (result, ()) = tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(first.run_active(&state, &turn_id, context()), async {
            provider.started.notified().await;
            let duplicate = second
                .run_active(&state, &turn_id, context())
                .await
                .unwrap_err();
            assert!(matches!(duplicate, TurnRunnerError::AlreadyClaimed));
            provider.proceed.notify_one();
        })
    })
    .await
    .unwrap();
    assert!(matches!(result.unwrap(), TurnRunOutcome::Completed { .. }));
}

#[tokio::test]
async fn durable_user_cancel_stops_the_claimed_provider_and_promotes_next() {
    let state = setup(&["cancel this", "run after cancelled"]).await;
    let provider = PausedProvider {
        started: Notify::new(),
        proceed: Notify::new(),
    };
    let gate = TextGate::default();
    let runner = TurnRunner::new(&provider, &gate);
    let turn_id = FIRST.into();
    let (result, ()) = tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(runner.run_active(&state, &turn_id, context()), async {
            provider.started.notified().await;
            let cancel = Request::builder()
                .method("POST")
                .uri(format!("/api/v1/turns/{FIRST}/cancel"))
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{
                    "request_id":"cancel-runner",
                    "idempotency_key":"cancel-runner-key",
                    "reason":"user-requested",
                    "state_version":2
                }"#,
                ))
                .unwrap();
            assert_eq!(
                router(state.clone())
                    .oneshot(cancel)
                    .await
                    .unwrap()
                    .status(),
                StatusCode::ACCEPTED
            );
        })
    })
    .await
    .unwrap();
    let error = result.unwrap_err();
    assert!(
        matches!(error, TurnRunnerError::Kernel(error) if error.category == ErrorCategory::Cancelled)
    );
    let app = state.app.lock().unwrap();
    assert_eq!(app.turn(&turn_id).unwrap().state, TurnState::Cancelled);
    assert_eq!(app.turn(&SECOND.into()).unwrap().state, TurnState::Running);
    let events = state
        .storage
        .as_ref()
        .unwrap()
        .read_events(SESSION, 0, 100)
        .unwrap();
    assert!(
        !events
            .iter()
            .any(|event| matches!(event.event_type.as_str(), "TurnCompleted" | "TurnFailed"))
    );
}

#[tokio::test]
async fn approval_wait_persists_and_resume_rechecks_gate_without_repeating_model() {
    let state = setup(&["approval"]).await;
    let provider = Provider::new([
        Ok(ModelAction::TextTool(TextToolCall {
            call_id: "pure-text-1".into(),
            operation: TextOperation::Uppercase,
            text: "hello".into(),
        })),
        Ok(ModelAction::Final("done".into())),
    ]);
    let gate = TextGate::default();
    let runner = TurnRunner::new(&provider, &gate);
    let result = runner
        .run_active(&state, &FIRST.into(), context())
        .await
        .unwrap();
    let TurnRunOutcome::WaitingApproval(wait) = result else {
        panic!("expected pending approval");
    };
    let snapshot = state.app.lock().unwrap().turn(&FIRST.into()).unwrap();
    assert_eq!(snapshot.state, TurnState::WaitingApproval);
    assert_eq!(wait.approval_id().as_str(), "approval-1");
    assert!(matches!(
        runner
            .run_active(&state, &FIRST.into(), context())
            .await
            .unwrap_err(),
        TurnRunnerError::NotActive
    ));
    gate.approved.store(true, Ordering::Release);
    assert!(matches!(
        runner.resume_approval(&state, wait).await.unwrap(),
        TurnRunOutcome::Completed { .. }
    ));
    assert_eq!(provider.requests.lock().unwrap().len(), 2);
    assert_eq!(
        *gate.evaluations.lock().unwrap(),
        [None, Some("approval-1".into())]
    );
}

#[tokio::test]
async fn provider_error_persists_failure_and_releases_the_queue_slot() {
    let state = setup(&["fail", "queued"]).await;
    let provider = Provider::new([Err(ErrorCategory::Unavailable)]);
    let gate = TextGate::default();
    let runner = TurnRunner::new(&provider, &gate);
    let result = runner
        .run_active(&state, &FIRST.into(), context())
        .await
        .unwrap_err();
    assert!(
        matches!(result, TurnRunnerError::Kernel(error) if error.category == ErrorCategory::Unavailable)
    );
    let app = state.app.lock().unwrap();
    assert_eq!(app.turn(&FIRST.into()).unwrap().state, TurnState::Failed);
    assert_eq!(app.turn(&SECOND.into()).unwrap().state, TurnState::Running);
}

#[tokio::test]
async fn failed_completion_preserves_the_original_execution_claim() {
    let temp_dir = tempfile::tempdir().unwrap();
    let path = temp_dir.path().join("runner.sqlite");
    let store = SqliteStore::open(&path).unwrap();
    let state = setup_with_store(store, &["retain the claim"]).await;
    let connection = rusqlite::Connection::open(path).unwrap();
    connection
        .execute_batch(
            "CREATE TRIGGER reject_runner_completion BEFORE INSERT ON events
         WHEN NEW.event_type = 'TurnCompleted'
         BEGIN SELECT RAISE(ABORT, 'injected test failure'); END;",
        )
        .unwrap();
    let provider = Provider::new([Ok(ModelAction::Final("should not appear".into()))]);
    let gate = TextGate::default();
    let runner = TurnRunner::new(&provider, &gate);
    let result = runner
        .run_active(&state, &FIRST.into(), context())
        .await
        .unwrap_err();
    assert!(matches!(result, TurnRunnerError::Persistence(_)));
    assert!(matches!(
        runner
            .run_active(&state, &FIRST.into(), context())
            .await
            .unwrap_err(),
        TurnRunnerError::AlreadyClaimed
    ));
    let output_rows: i64 = connection
        .query_row(
            "SELECT count(*) FROM messages WHERE role = 'assistant'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(output_rows, 0);
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    assert_eq!(
        state.app.lock().unwrap().turn(&FIRST.into()).unwrap().state,
        TurnState::Running
    );
}

#[tokio::test]
async fn a_different_runner_cannot_resume_a_held_approval() {
    let state = setup(&["approval owner"]).await;
    let provider = Provider::new([
        Ok(ModelAction::TextTool(TextToolCall {
            call_id: "owner-call".into(),
            operation: TextOperation::Uppercase,
            text: "hello".into(),
        })),
        Ok(ModelAction::Final("wrong runner".into())),
    ]);
    let gate = TextGate::default();
    let original = TurnRunner::new(&provider, &gate);
    let substitute_gate = TextGate::default();
    substitute_gate.approved.store(true, Ordering::Release);
    let substitute = TurnRunner::new(&provider, &substitute_gate);
    let TurnRunOutcome::WaitingApproval(waiting) = original
        .run_active(&state, &FIRST.into(), context())
        .await
        .unwrap()
    else {
        panic!("expected approval")
    };
    let error = substitute
        .resume_approval(&state, waiting)
        .await
        .unwrap_err();
    assert!(matches!(error, TurnRunnerError::ContextMismatch));
    assert!(substitute_gate.evaluations.lock().unwrap().is_empty());
    assert_eq!(
        state.app.lock().unwrap().turn(&FIRST.into()).unwrap().state,
        TurnState::WaitingApproval
    );
}

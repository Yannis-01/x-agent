//! 使用本机 Provider 验证 Profile、生效时限和停机边界。

use super::*;
use crate::{ServerState, router};
use axum::body::Body;
use codeagent_plugin_agent_runtime::v1::agent_loop::{
    KernelMessage, KernelModelProvider, KernelModelRequest, KernelTextGateway, ModelAction,
    ModelReply, ModelUsage, TextOperation, TextToolCall, TextToolOutcome,
};
use codeagent_plugin_configuration_and_feature_flags::Profile;
use codeagent_plugin_session_management::storage::SqliteStore;
use core_contracts::{ApprovalId, CallContext, CancellationToken, ErrorCategory, TurnState};
use http::{Request, StatusCode};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::time::{sleep, timeout};
use tower::ServiceExt;

const FIRST: &str = "scheduled-turn-1";
const SECOND: &str = "scheduled-turn-2";

#[path = "tests/checkpoint.rs"]
mod checkpoint;
#[path = "tests/http_approval.rs"]
mod http_approval;
#[path = "tests/kernel_lifecycle.rs"]
mod kernel_lifecycle;
#[path = "tests/maintenance.rs"]
mod maintenance;
#[path = "tests/memory.rs"]
mod memory;
#[path = "tests/retry_budget.rs"]
mod retry_budget;

async fn setup(inputs: &[&str]) -> ServerState {
    setup_with_workspace(inputs, None).await
}

async fn setup_with_workspace(inputs: &[&str], workspace: Option<&str>) -> ServerState {
    let store = SqliteStore::open_in_memory().unwrap();
    setup_in_store(store, inputs, workspace).await
}

async fn setup_in_store(
    store: SqliteStore,
    inputs: &[&str],
    workspace: Option<&str>,
) -> ServerState {
    let session = if let Some(workspace) = workspace {
        store
            .create_workspace(
                workspace,
                "local-user",
                "other-project",
                "policy",
                "2026-11-22T00:00:00Z",
            )
            .unwrap();
        serde_json::json!({
            "request_id":"create-workspace-session",
            "idempotency_key":"create-workspace-session-key",
            "workspace_id":workspace,
            "session_id":"scheduled",
            "title":"Workspace test",
            "config_profile":"default"
        })
    } else {
        serde_json::json!({"session_id":"scheduled"})
    };
    let mut state = ServerState::try_with_storage(store).unwrap();
    state.agent_controller = Some(crate::tests::default_test_agent_controller().await);
    let app = router(state.clone());
    let create = Request::builder()
        .method("POST")
        .uri("/api/v1/sessions")
        .header("content-type", "application/json")
        .body(Body::from(session.to_string()))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(create).await.unwrap().status(),
        StatusCode::CREATED
    );
    for (index, input) in inputs.iter().enumerate() {
        let submit = Request::builder()
            .method("POST")
            .uri("/api/v1/sessions/scheduled/turns")
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::json!({
                    "request_id": format!("submit-{index}"),
                    "idempotency_key": format!("key-{index}"),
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

async fn wait_state(state: &ServerState, turn_id: &str, expected: TurnState) {
    timeout(Duration::from_secs(3), async {
        loop {
            let snapshot = state.app.lock().unwrap().turn(&turn_id.into()).unwrap();
            if snapshot.state == expected {
                return;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("terminal state was not observed");
}

#[derive(Clone, Default)]
struct Provider {
    calls: Arc<AtomicUsize>,
    observed: Arc<Mutex<Vec<(Instant, CancellationToken)>>>,
    workspaces: Arc<Mutex<Vec<Option<core_contracts::WorkspaceId>>>>,
    requests: Arc<Mutex<Vec<Vec<KernelMessage>>>>,
    pending: bool,
    ask_tool: bool,
}

impl KernelModelProvider for Provider {
    async fn complete(
        &self,
        request: KernelModelRequest<'_>,
        ctx: CallContext,
    ) -> Result<ModelReply, core_contracts::ModelFailure> {
        self.workspaces.lock().unwrap().push(ctx.workspace_id);
        self.requests
            .lock()
            .unwrap()
            .push(request.messages.to_vec());
        self.observed
            .lock()
            .unwrap()
            .push((ctx.deadline, ctx.cancellation_token));
        self.calls.fetch_add(1, Ordering::Release);
        if self.pending {
            return std::future::pending().await;
        }
        let action = if self.ask_tool {
            ModelAction::TextTool(TextToolCall {
                call_id: "count-1".into(),
                operation: TextOperation::CountCharacters,
                text: "pure text".into(),
            })
        } else {
            ModelAction::Final("model output".into())
        };
        Ok(ModelReply {
            action,
            usage: ModelUsage::default(),
        })
    }
}

#[tokio::test]
async fn a_failed_primary_never_dispatches_an_already_admitted_turn() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("primary.sqlite");
    let store = SqliteStore::open(&database).unwrap().with_runtime_health();
    let state = setup_in_store(store.clone(), &["admitted"], None).await;
    let initial = store.load_turn(FIRST).unwrap().unwrap();
    let writer = rusqlite::Connection::open(database).unwrap();
    writer
        .execute_batch("DROP INDEX idx_turns_session_state")
        .unwrap();
    assert_eq!(store.runtime_fault(), None);
    let provider = Provider::default();
    let scheduler = TurnScheduler::new(provider.clone(), TextGate);
    let (_stop, signal) = tokio::sync::watch::channel(false);
    timeout(
        Duration::from_secs(2),
        scheduler.run(
            state,
            SchedulerSettings::from(&Profile::default().runtime),
            signal,
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(provider.calls.load(Ordering::Acquire), 0);
    assert_eq!(
        store.runtime_fault(),
        Some(codeagent_plugin_session_management::storage::RuntimeStorageFault::CriticalSchemaMissing)
    );
    assert_eq!(store.load_turn(FIRST).unwrap().unwrap(), initial);
}

#[tokio::test]
async fn model_context_uses_the_persisted_workspace_binding() {
    let workspace = "workspace-other";
    let state = setup_with_workspace(&["scope"], Some(workspace)).await;
    let provider = Provider::default();
    let scheduler = TurnScheduler::new(provider.clone(), TextGate);
    let (stop, signal) = tokio::sync::watch::channel(false);
    let service_state = state.clone();
    let task = tokio::spawn(async move {
        scheduler
            .run(
                service_state,
                SchedulerSettings::from(&Profile::default().runtime),
                signal,
            )
            .await
            .unwrap();
    });
    wait_state(&state, FIRST, TurnState::Completed).await;
    assert_eq!(
        *provider.workspaces.lock().unwrap(),
        [Some(workspace.into())]
    );
    stop.send(true).unwrap();
    task.await.unwrap();
}

struct TextGate;
impl KernelTextGateway for TextGate {
    async fn invoke(
        &self,
        _: &TextToolCall,
        _: Option<&ApprovalId>,
        _: CallContext,
    ) -> Result<TextToolOutcome, ErrorCategory> {
        Ok(TextToolOutcome::ApprovalRequired("requires-user".into()))
    }
}

#[tokio::test]
async fn discovers_persisted_session_work_and_completes_on_its_own() {
    let state = setup(&["first", "second"]).await;
    let provider = Provider::default();
    let scheduler = TurnScheduler::new(provider.clone(), TextGate);
    let (stop, signal) = tokio::sync::watch::channel(false);
    let service_state = state.clone();
    let task = tokio::spawn(async move {
        scheduler
            .run(
                service_state,
                SchedulerSettings::from(&Profile::default().runtime),
                signal,
            )
            .await
            .unwrap();
    });
    wait_state(&state, SECOND, TurnState::Completed).await;
    assert_eq!(provider.calls.load(Ordering::Acquire), 2);
    let events = state
        .storage
        .as_ref()
        .unwrap()
        .read_events("scheduled", 0, 100)
        .unwrap();
    let event_order = events
        .iter()
        .filter_map(|event| {
            matches!(event.event_type.as_str(), "TurnStarted" | "TurnCompleted")
                .then_some((event.event_type.as_str(), event.turn_id.as_deref()))
        })
        .collect::<Vec<_>>();
    assert_eq!(
        event_order,
        [
            ("TurnCompleted", Some(FIRST)),
            ("TurnStarted", Some(SECOND)),
            ("TurnCompleted", Some(SECOND)),
        ]
    );
    stop.send(true).unwrap();
    task.await.unwrap();
}

#[tokio::test]
async fn profile_deadlines_reach_a_real_mock_provider_and_stop_pending_call() {
    let profile = Profile::from_yaml(
        "scheduler-test",
        r#"
runtime:
  turn_deadline_seconds: 2
  provider_call_deadline_seconds: 1
"#,
    )
    .unwrap();
    let state = setup(&["takes too long"]).await;
    let provider = Provider {
        pending: true,
        ..Provider::default()
    };
    let scheduler = TurnScheduler::new(provider.clone(), TextGate);
    let (stop, signal) = tokio::sync::watch::channel(false);
    let start = Instant::now();
    let service_state = state.clone();
    let task = tokio::spawn(async move {
        scheduler
            .run(
                service_state,
                SchedulerSettings::from(&profile.runtime),
                signal,
            )
            .await
            .unwrap();
    });
    wait_state(&state, FIRST, TurnState::Failed).await;
    {
        let observed = provider.observed.lock().unwrap();
        assert_eq!(observed.len(), 1);
        assert!(observed[0].0 < start + Duration::from_secs(2));
        assert!(observed[0].1.is_cancelled());
    }
    stop.send(true).unwrap();
    task.await.unwrap();
}

#[tokio::test]
async fn shutdown_suspends_the_running_turn_and_does_not_start_its_successor() {
    let state = setup(&["still running", "do not start"]).await;
    let provider = Provider {
        pending: true,
        ..Provider::default()
    };
    let scheduler = TurnScheduler::new(provider.clone(), TextGate);
    let (stop, signal) = tokio::sync::watch::channel(false);
    let mut settings = SchedulerSettings::from(&Profile::default().runtime);
    settings.drain_timeout = Duration::from_millis(25);
    let service_state = state.clone();
    let task = tokio::spawn(async move {
        scheduler
            .run(service_state, settings, signal)
            .await
            .unwrap()
    });
    timeout(Duration::from_secs(2), async {
        while provider.calls.load(Ordering::Acquire) == 0 {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    stop.send(true).unwrap();
    timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(provider.calls.load(Ordering::Acquire), 1);
    assert!(provider.observed.lock().unwrap()[0].1.is_cancelled());
    let store = state.storage.as_ref().unwrap();
    assert_eq!(store.load_turn(FIRST).unwrap().unwrap().state, "Suspended");
    assert_eq!(store.load_turn(SECOND).unwrap().unwrap().state, "Admitted");
}

#[tokio::test]
async fn waiting_approval_is_not_replayed_or_auto_approved() {
    let state = setup(&["tool request", "waiting in queue"]).await;
    let provider = Provider {
        ask_tool: true,
        ..Provider::default()
    };
    let scheduler = TurnScheduler::new(provider.clone(), TextGate);
    let (stop, signal) = tokio::sync::watch::channel(false);
    let service_state = state.clone();
    let task = tokio::spawn(async move {
        scheduler
            .run(
                service_state,
                SchedulerSettings::from(&Profile::default().runtime),
                signal,
            )
            .await
            .unwrap();
    });
    wait_state(&state, FIRST, TurnState::WaitingApproval).await;
    sleep(Duration::from_millis(150)).await;
    stop.send(true).unwrap();
    task.await.unwrap();
    assert_eq!(provider.calls.load(Ordering::Acquire), 1);
    let store = state.storage.as_ref().unwrap();
    assert_eq!(
        store.load_turn(FIRST).unwrap().unwrap().state,
        "WaitingApproval"
    );
    assert_eq!(store.load_turn(SECOND).unwrap().unwrap().state, "Admitted");
}

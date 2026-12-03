//! 通过生产 HTTP 路由验证持久审批的调度行为。

use super::*;
use codeagent_plugin_agent_runtime::v1::agent_loop::{
    ApprovalCapability, ApprovalRisk, TextProviderIdentity,
};
use serde_json::json;

#[path = "http_approval/checkpoint_generation.rs"]
mod checkpoint_generation;
#[path = "http_approval/policy_generation.rs"]
mod policy_generation;
#[path = "http_approval/renewal.rs"]
mod renewal;
#[path = "http_approval/write_contention.rs"]
mod write_contention;

const APPROVAL_ID: &str = "approval-turn-9f06091f6ec4427e992d99056add6cd0";

#[derive(Clone, Default)]
struct ApprovalProvider {
    calls: Arc<AtomicUsize>,
    identity_checks: Arc<AtomicUsize>,
    config: u8,
}

impl KernelModelProvider for ApprovalProvider {
    fn approval_provider_identity(&self) -> Option<TextProviderIdentity> {
        self.identity_checks.fetch_add(1, Ordering::Release);
        Some(TextProviderIdentity {
            plugin_id: "test.model".into(),
            plugin_version: "1".into(),
            config_digest: [self.config; 32],
        })
    }

    async fn complete(
        &self,
        request: KernelModelRequest<'_>,
        _: CallContext,
    ) -> Result<ModelReply, core_contracts::ModelFailure> {
        self.calls.fetch_add(1, Ordering::AcqRel);
        let action = if matches!(
            request.messages.last(),
            Some(KernelMessage::ToolResult { .. })
        ) {
            ModelAction::Final("审批后的回答".into())
        } else {
            ModelAction::TextTool(TextToolCall {
                call_id: "tool-call-1".into(),
                operation: TextOperation::CountCharacters,
                text: "需要审批的参数".into(),
            })
        };
        Ok(ModelReply {
            action,
            usage: ModelUsage::default(),
        })
    }
}

#[derive(Clone, Default)]
struct ApprovalGate(Arc<AtomicUsize>, Arc<std::sync::atomic::AtomicBool>);

impl KernelTextGateway for ApprovalGate {
    fn approval_capability(&self, _: &TextToolCall, _: &CallContext) -> Option<ApprovalCapability> {
        if self.1.load(Ordering::Acquire) {
            return None;
        }
        Some(ApprovalCapability {
            plugin_id: "test.tool".into(),
            plugin_version: "1".into(),
            capability: "text".into(),
            action: "count".into(),
            parameter_digest: "a".repeat(64),
            permissions: ["text:count".into()].into_iter().collect(),
            risk: ApprovalRisk::High,
            policy_version: "test.v1".into(),
        })
    }

    async fn invoke(
        &self,
        _: &TextToolCall,
        approval: Option<&ApprovalId>,
        _: CallContext,
    ) -> Result<TextToolOutcome, ErrorCategory> {
        if approval.is_some_and(|id| crate::approval::is_runtime_approval_id(id.as_str())) {
            self.0.fetch_add(1, Ordering::AcqRel);
            return Ok(TextToolOutcome::Completed("counted".into()));
        }
        Ok(TextToolOutcome::ApprovalRequired(APPROVAL_ID.into()))
    }
}

fn launch(
    state: &ServerState,
    provider: ApprovalProvider,
    gate: ApprovalGate,
) -> (watch::Sender<bool>, tokio::task::JoinHandle<()>) {
    launch_with_settings(
        state,
        provider,
        gate,
        SchedulerSettings::from(&Profile::default().runtime),
    )
}

fn launch_with_settings(
    state: &ServerState,
    provider: ApprovalProvider,
    gate: ApprovalGate,
    settings: SchedulerSettings,
) -> (watch::Sender<bool>, tokio::task::JoinHandle<()>) {
    let state = state.clone();
    let (send, signal) = watch::channel(false);
    let task = tokio::spawn(async move {
        TurnScheduler::new(provider, gate)
            .with_checkpoint_key(&CheckpointSealKey::new([0x81; 32]))
            .run(state, settings, signal)
            .await
            .unwrap();
    });
    (send, task)
}

#[tokio::test]
async fn closed_kernel_does_not_consume_a_durable_approved_checkpoint() {
    let mut state = setup(&["count"]).await;
    state.auth_token = Some("trusted-approval".into());
    let provider = ApprovalProvider::default();
    let gate = ApprovalGate::default();
    let (stop, running) = launch(&state, provider.clone(), gate.clone());
    wait_state(&state, FIRST, TurnState::WaitingApproval).await;
    stop.send(true).unwrap();
    running.await.unwrap();

    let turn = state.app.lock().unwrap().turn(&FIRST.into()).unwrap();
    assert_eq!(
        respond(&state, turn.state_version, "trusted-approval", "approved").await,
        StatusCode::ACCEPTED
    );
    state.managed_kernel = Some(crate::service::critical_kernel::closed_fixture().await);
    let key = CheckpointSealKey::new([0x81; 32]);
    let dispatch = StaticDispatch {
        provider: &provider,
        provider_ready: None,
        gateway: &gate,
        observer: None,
        checkpoint_key: Some(&key),
        memory_retrieval_enabled: false,
        memory_ranker: None,
    };
    let store = state.storage.as_ref().unwrap();
    let before = store.load_turn(FIRST).unwrap().unwrap();
    let (_stop, shutdown) = watch::channel(false);
    let completion = execute_turn(
        &dispatch,
        &state,
        turn,
        SchedulerSettings::from(&Profile::default().runtime),
        shutdown,
        CancellationToken::new(),
        Some(LinkedApprovalState::Approved),
    )
    .await;
    assert!(matches!(
        completion.result,
        Err(TurnRunnerError::KernelUnavailable)
    ));
    assert_eq!(store.load_turn(FIRST).unwrap().unwrap(), before);
    assert_eq!(provider.calls.load(Ordering::Acquire), 1);
    assert_eq!(gate.0.load(Ordering::Acquire), 0);
}

#[tokio::test]
async fn persisted_denial_is_applied_even_if_scheduler_wakes_after_deadline() {
    let mut state = setup(&["count"]).await;
    state.auth_token = Some("trusted-approval".into());
    let provider = ApprovalProvider::default();
    let gate = ApprovalGate::default();
    let mut profile = Profile::default();
    profile.runtime.turn_deadline_seconds = 2;
    let settings = SchedulerSettings::from(&profile.runtime);
    let (stop, running) = launch_with_settings(&state, provider.clone(), gate.clone(), settings);
    wait_state(&state, FIRST, TurnState::WaitingApproval).await;
    stop.send(true).unwrap();
    running.await.unwrap();
    let store = state.storage.as_ref().unwrap();
    let waiting_version = store.load_turn(FIRST).unwrap().unwrap().state_version;
    assert_eq!(
        respond(&state, waiting_version, "trusted-approval", "denied").await,
        StatusCode::ACCEPTED
    );
    sleep(Duration::from_millis(2100)).await;
    let (stop, running) = launch_with_settings(&state, provider.clone(), gate.clone(), settings);
    wait_state(&state, FIRST, TurnState::Cancelled).await;
    stop.send(true).unwrap();
    running.await.unwrap();
    assert_eq!(provider.calls.load(Ordering::Acquire), 1);
    assert_eq!(gate.0.load(Ordering::Acquire), 0);
}

async fn respond(state: &ServerState, version: i64, token: &str, decision: &str) -> StatusCode {
    respond_to(state, APPROVAL_ID, version, token, decision).await
}

async fn respond_to(
    state: &ServerState,
    approval_id: &str,
    version: i64,
    token: &str,
    decision: &str,
) -> StatusCode {
    respond_result(state, approval_id, version, token, decision)
        .await
        .status()
}

async fn respond_result(
    state: &ServerState,
    approval_id: &str,
    version: i64,
    token: &str,
    decision: &str,
) -> axum::response::Response {
    let request = Request::post(format!("/api/v1/approvals/{approval_id}/respond"))
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "request_id":"approve-r",
                "idempotency_key":"approve-key",
                "approval_id":approval_id,
                "turn_state_version":version,
                "decision":decision,
            })
            .to_string(),
        ))
        .unwrap();
    router(state.clone()).oneshot(request).await.unwrap()
}

#[tokio::test]
async fn http_approval_after_restart_resumes_exactly_once() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("approval-resume.sqlite");
    let state = setup_in_store(SqliteStore::open(&path).unwrap(), &["count"], None).await;
    let provider = ApprovalProvider::default();
    let gate = ApprovalGate::default();
    let (stop, running) = launch(&state, provider.clone(), gate.clone());
    wait_state(&state, FIRST, TurnState::WaitingApproval).await;
    let waiting_version = state
        .storage
        .as_ref()
        .unwrap()
        .load_turn(FIRST)
        .unwrap()
        .unwrap()
        .state_version;
    stop.send(true).unwrap();
    running.await.unwrap();
    drop(state);

    let mut state = ServerState::try_with_storage(SqliteStore::open(&path).unwrap()).unwrap();
    state.auth_token = Some("trusted-approval".into());
    state.agent_controller = Some(crate::tests::default_test_agent_controller().await);
    assert_eq!(
        respond(&state, waiting_version, "wrong", "approved").await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        respond(&state, waiting_version + 1, "trusted-approval", "approved").await,
        StatusCode::CONFLICT
    );
    assert_eq!(
        respond(&state, waiting_version, "trusted-approval", "approved").await,
        StatusCode::ACCEPTED
    );

    let (stop, running) = launch(&state, provider.clone(), gate.clone());
    wait_state(&state, FIRST, TurnState::Completed).await;
    assert_eq!(
        respond(&state, waiting_version, "trusted-approval", "approved").await,
        StatusCode::ACCEPTED
    );
    stop.send(true).unwrap();
    running.await.unwrap();
    assert_eq!(provider.calls.load(Ordering::Acquire), 2);
    assert_eq!(gate.0.load(Ordering::Acquire), 1);
}

#[tokio::test]
async fn concurrent_http_approval_consumes_one_live_checkpoint() {
    let mut state = setup(&["count"]).await;
    state.auth_token = Some("trusted-approval".into());
    let provider = ApprovalProvider::default();
    let gate = ApprovalGate::default();
    let (stop, running) = launch(&state, provider.clone(), gate.clone());
    wait_state(&state, FIRST, TurnState::WaitingApproval).await;
    let store = state.storage.as_ref().unwrap();
    let waiting_version = store.load_turn(FIRST).unwrap().unwrap().state_version;
    let statuses = tokio::join!(
        respond(&state, waiting_version, "trusted-approval", "approved"),
        respond(&state, waiting_version, "trusted-approval", "approved"),
    );
    assert_eq!(statuses, (StatusCode::ACCEPTED, StatusCode::ACCEPTED));
    wait_state(&state, FIRST, TurnState::Completed).await;
    stop.send(true).unwrap();
    running.await.unwrap();
    assert_eq!(provider.calls.load(Ordering::Acquire), 2);
    assert_eq!(gate.0.load(Ordering::Acquire), 1);
    let events = store.read_events("scheduled", 0, 100).unwrap();
    let requested = events
        .iter()
        .find(|event| event.event_type == "ApprovalRequested")
        .unwrap();
    let raw = requested.payload_json.as_deref().unwrap();
    let overview: serde_json::Value = serde_json::from_str(raw).unwrap();
    assert_eq!(overview["plugin_id"], "test.tool");
    assert_eq!(overview["plugin_version"], "1");
    assert_eq!(overview["capability"], "text");
    assert_eq!(overview["action"], "count");
    assert_eq!(overview["risk"], "high");
    assert_eq!(overview["permissions"], json!(["text:count"]));
    assert!(!raw.contains("需要审批的参数"));
    for kind in [
        "ApprovalRequested",
        "ApprovalResolved",
        "TurnApprovalResumed",
    ] {
        assert_eq!(
            events
                .iter()
                .filter(|event| event.event_type == kind)
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn approval_resumes_after_a_temporary_checkpoint_write_failure() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("approval-retry.sqlite");
    let mut state = setup_in_store(SqliteStore::open(&path).unwrap(), &["count"], None).await;
    state.auth_token = Some("trusted-approval".into());
    let provider = ApprovalProvider::default();
    let gate = ApprovalGate::default();
    let (stop, running) = launch(&state, provider.clone(), gate.clone());
    wait_state(&state, FIRST, TurnState::WaitingApproval).await;
    let store = state.storage.as_ref().unwrap();
    let waiting_version = store.load_turn(FIRST).unwrap().unwrap().state_version;
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection
        .execute_batch(
            "CREATE TRIGGER reject_approval_resume BEFORE INSERT ON events
         WHEN NEW.event_type = 'TurnApprovalResumed' BEGIN SELECT RAISE(ABORT, 'injected'); END;",
        )
        .unwrap();
    assert_eq!(
        respond(&state, waiting_version, "trusted-approval", "approved").await,
        StatusCode::ACCEPTED
    );
    timeout(Duration::from_secs(3), async {
        while provider.identity_checks.load(Ordering::Acquire) < 2 {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    sleep(Duration::from_millis(100)).await;
    assert_eq!(gate.0.load(Ordering::Acquire), 0);
    connection
        .execute_batch("DROP TRIGGER reject_approval_resume")
        .unwrap();
    wait_state(&state, FIRST, TurnState::Completed).await;
    stop.send(true).unwrap();
    running.await.unwrap();
    assert_eq!(gate.0.load(Ordering::Acquire), 1);
}

#[tokio::test]
async fn denied_http_approval_ends_the_turn_without_dispatch() {
    let mut state = setup(&["count"]).await;
    state.auth_token = Some("trusted-approval".into());
    let provider = ApprovalProvider::default();
    let gate = ApprovalGate::default();
    let (stop, running) = launch(&state, provider.clone(), gate.clone());
    wait_state(&state, FIRST, TurnState::WaitingApproval).await;
    let store = state.storage.as_ref().unwrap();
    let waiting_version = store.load_turn(FIRST).unwrap().unwrap().state_version;
    assert_eq!(
        respond(&state, waiting_version, "trusted-approval", "denied").await,
        StatusCode::ACCEPTED
    );
    wait_state(&state, FIRST, TurnState::Cancelled).await;
    assert_eq!(
        respond(&state, waiting_version, "trusted-approval", "approved").await,
        StatusCode::CONFLICT
    );
    let events = store.read_events("scheduled", 0, 100).unwrap();
    assert!(
        events
            .iter()
            .any(|event| event.event_type == "TurnApprovalDenied")
    );
    stop.send(true).unwrap();
    running.await.unwrap();
    assert_eq!(provider.calls.load(Ordering::Acquire), 1);
    assert_eq!(gate.0.load(Ordering::Acquire), 0);
}

#[tokio::test]
async fn approved_http_checkpoint_rejects_a_different_provider_configuration() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("approval-owner.sqlite");
    let state = setup_in_store(SqliteStore::open(&path).unwrap(), &["count"], None).await;
    let gate = ApprovalGate::default();
    let (stop, running) = launch(&state, ApprovalProvider::default(), gate.clone());
    wait_state(&state, FIRST, TurnState::WaitingApproval).await;
    let waiting_version = state
        .storage
        .as_ref()
        .unwrap()
        .load_turn(FIRST)
        .unwrap()
        .unwrap()
        .state_version;
    stop.send(true).unwrap();
    running.await.unwrap();
    drop(state);

    let mut state = ServerState::try_with_storage(SqliteStore::open(&path).unwrap()).unwrap();
    state.auth_token = Some("trusted-approval".into());
    state.agent_controller = Some(crate::tests::default_test_agent_controller().await);
    assert_eq!(
        respond(&state, waiting_version, "trusted-approval", "approved").await,
        StatusCode::ACCEPTED
    );
    let mismatched = ApprovalProvider {
        config: 1,
        ..ApprovalProvider::default()
    };
    let turn = state.app.lock().unwrap().turn(&FIRST.into()).unwrap();
    let key = CheckpointSealKey::new([0x81; 32]);
    let dispatch = StaticDispatch {
        provider: &mismatched,
        provider_ready: None,
        gateway: &gate,
        observer: None,
        checkpoint_key: Some(&key),
        memory_retrieval_enabled: false,
        memory_ranker: None,
    };
    let (_stop, shutdown) = watch::channel(false);
    let completion = execute_turn(
        &dispatch,
        &state,
        turn,
        SchedulerSettings::from(&Profile::default().runtime),
        shutdown,
        CancellationToken::new(),
        Some(LinkedApprovalState::Approved),
    )
    .await;
    assert!(matches!(
        completion.result,
        Err(TurnRunnerError::PinnedRouteUnavailable)
    ));
    assert!(WorkSet::default().complete(completion).is_none());

    let prior_checks = mismatched.identity_checks.load(Ordering::Acquire);
    let (stop, running) = launch(&state, mismatched.clone(), gate.clone());
    timeout(Duration::from_secs(3), async {
        while mismatched.identity_checks.load(Ordering::Acquire) == prior_checks {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    stop.send(true).unwrap();
    running.await.unwrap();
    wait_state(&state, FIRST, TurnState::WaitingApproval).await;
    assert_eq!(mismatched.calls.load(Ordering::Acquire), 0);
    assert_eq!(gate.0.load(Ordering::Acquire), 0);

    let (stop, running) = launch(&state, ApprovalProvider::default(), gate.clone());
    wait_state(&state, FIRST, TurnState::Completed).await;
    stop.send(true).unwrap();
    running.await.unwrap();
    assert_eq!(gate.0.load(Ordering::Acquire), 1);
}

#[tokio::test]
async fn expired_http_approval_suspends_and_rejects_a_late_decision() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("approval-expired.sqlite");
    let mut state = setup_in_store(SqliteStore::open(&path).unwrap(), &["count"], None).await;
    state.auth_token = Some("trusted-approval".into());
    let provider = ApprovalProvider::default();
    let gate = ApprovalGate::default();
    let (stop, running) = launch(&state, provider.clone(), gate.clone());
    wait_state(&state, FIRST, TurnState::WaitingApproval).await;
    let store = state.storage.as_ref().unwrap();
    let waiting_version = store.load_turn(FIRST).unwrap().unwrap().state_version;
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection
        .execute(
            "UPDATE approval_requests SET expires_at='2000-01-01T00:00:00Z' WHERE approval_id=?1",
            [APPROVAL_ID],
        )
        .unwrap();
    assert_eq!(
        respond(&state, waiting_version, "trusted-approval", "approved").await,
        StatusCode::CONFLICT
    );
    wait_state(&state, FIRST, TurnState::Suspended).await;
    assert!(
        store
            .load_approval_checkpoint(FIRST, waiting_version)
            .unwrap()
            .is_none()
    );
    let events = store.read_events("scheduled", 0, 100).unwrap();
    assert!(
        events
            .iter()
            .any(|event| event.event_type == "TurnApprovalExpired")
    );
    stop.send(true).unwrap();
    running.await.unwrap();
    assert_eq!(provider.calls.load(Ordering::Acquire), 1);
    assert_eq!(gate.0.load(Ordering::Acquire), 0);
}

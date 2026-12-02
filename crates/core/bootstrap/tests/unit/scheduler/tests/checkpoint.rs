//! 验证后台调度器通过注入密钥封存等待审批的纯文本步。

use super::*;
use codeagent_plugin_agent_runtime_v2::v1::agent_loop::{
    CheckpointError, CheckpointSealKey, TurnCheckpoint, WaitingCheckpointBinding,
};

#[derive(Clone, Default)]
struct CountingGate(Arc<AtomicUsize>);

impl KernelTextGateway for CountingGate {
    async fn invoke(
        &self,
        _: &TextToolCall,
        _: Option<&ApprovalId>,
        _: CallContext,
    ) -> Result<TextToolOutcome, ErrorCategory> {
        self.0.fetch_add(1, Ordering::Release);
        Ok(TextToolOutcome::ApprovalRequired("requires-user".into()))
    }
}

#[tokio::test]
async fn waiting_checkpoint_is_verifiable_with_the_same_launcher_key_after_restart() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("checkpoint.sqlite");
    let state = setup_in_store(
        SqliteStore::open(&path).unwrap(),
        &["wait before counting text"],
        None,
    )
    .await;
    let provider = Provider {
        ask_tool: true,
        ..Provider::default()
    };
    let key = CheckpointSealKey::new([0x51; 32]);
    let scheduler = TurnScheduler::new(provider.clone(), TextGate).with_checkpoint_key(&key);
    let (stop, signal) = watch::channel(false);
    let running_state = state.clone();
    let task = tokio::spawn(async move {
        scheduler
            .run(
                running_state,
                SchedulerSettings::from(&Profile::default().runtime),
                signal,
            )
            .await
            .unwrap();
    });
    wait_state(&state, FIRST, TurnState::WaitingApproval).await;
    stop.send(true).unwrap();
    task.await.unwrap();

    drop(state);
    let restarted = ServerState::try_with_storage(SqliteStore::open(path).unwrap()).unwrap();
    let store = restarted.storage.as_ref().unwrap();
    let turn = store.load_turn(FIRST).unwrap().unwrap();
    assert_eq!(turn.state, "WaitingApproval");
    let saved = store
        .load_approval_checkpoint(FIRST, turn.state_version)
        .unwrap()
        .unwrap();
    let original_key = CheckpointSealKey::new([0x51; 32]);
    let verified = TurnCheckpoint::decode(&original_key, &saved.sealed_json).unwrap();
    assert_eq!(verified.approval_id().as_str(), "requires-user");
    let binding = WaitingCheckpointBinding {
        turn_id: &saved.turn_id,
        session_id: &saved.session_id,
        workspace_id: &saved.workspace_id,
        subject_id: &saved.owner_id,
        waiting_version: saved.waiting_version,
    };
    assert!(
        TurnCheckpoint::waiting_deadline(&original_key, &saved.sealed_json, binding)
            .unwrap()
            .is_some()
    );
    assert_eq!(
        TurnCheckpoint::waiting_deadline(
            &original_key,
            &saved.sealed_json,
            WaitingCheckpointBinding {
                subject_id: "other-owner",
                ..binding
            },
        ),
        Err(CheckpointError::Conflict)
    );
    assert!(matches!(
        TurnCheckpoint::decode(&CheckpointSealKey::new([0x52; 32]), &saved.sealed_json),
        Err(CheckpointError::Integrity)
    ));
    assert_eq!(provider.calls.load(Ordering::Acquire), 1);
}

#[tokio::test]
async fn reopened_expired_checkpoint_suspends_without_running_provider_or_tool_again() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("checkpoint.sqlite");
    let state = setup_in_store(
        SqliteStore::open(&path).unwrap(),
        &["wait before counting text"],
        None,
    )
    .await;
    let provider = Provider {
        ask_tool: true,
        ..Provider::default()
    };
    let mut profile = Profile::default();
    profile.runtime.turn_deadline_seconds = 1;
    let settings = SchedulerSettings::from(&profile.runtime);
    let key = CheckpointSealKey::new([0x66; 32]);
    let gate = CountingGate::default();
    let scheduler = TurnScheduler::new(provider.clone(), gate.clone()).with_checkpoint_key(&key);
    let (stop, signal) = watch::channel(false);
    let running_state = state.clone();
    let task = tokio::spawn(async move {
        scheduler
            .run(running_state, settings, signal)
            .await
            .unwrap()
    });
    wait_state(&state, FIRST, TurnState::WaitingApproval).await;
    stop.send(true).unwrap();
    task.await.unwrap();
    drop(state);

    let reopened = ServerState::try_with_storage(SqliteStore::open(&path).unwrap()).unwrap();
    let (stop, signal) = watch::channel(false);
    let running_state = reopened.clone();
    let wrong_key = CheckpointSealKey::new([0x67; 32]);
    let scheduler =
        TurnScheduler::new(provider.clone(), gate.clone()).with_checkpoint_key(&wrong_key);
    let task = tokio::spawn(async move {
        scheduler
            .run(running_state, settings, signal)
            .await
            .unwrap()
    });
    sleep(Duration::from_millis(1150)).await;
    stop.send(true).unwrap();
    task.await.unwrap();
    assert_eq!(
        reopened
            .storage
            .as_ref()
            .unwrap()
            .load_turn(FIRST)
            .unwrap()
            .unwrap()
            .state,
        "WaitingApproval"
    );

    let (stop, signal) = watch::channel(false);
    let running_state = reopened.clone();
    let scheduler = TurnScheduler::new(provider.clone(), gate.clone()).with_checkpoint_key(&key);
    let task = tokio::spawn(async move {
        scheduler
            .run(running_state, settings, signal)
            .await
            .unwrap()
    });
    wait_state(&reopened, FIRST, TurnState::Suspended).await;
    stop.send(true).unwrap();
    task.await.unwrap();

    let store = reopened.storage.as_ref().unwrap();
    let turn = store.load_turn(FIRST).unwrap().unwrap();
    let facts = store.read_events("scheduled", 0, 20).unwrap();
    assert_eq!(
        facts
            .iter()
            .filter(|fact| fact.event_type == "TurnApprovalExpired")
            .count(),
        1
    );
    assert_eq!(provider.calls.load(Ordering::Acquire), 1);
    assert_eq!(gate.0.load(Ordering::Acquire), 1);
    let resume = Request::post(format!("/api/v1/turns/{FIRST}/resume"))
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::json!({
                "request_id": "retry-expired", "idempotency_key": "retry-expired",
                "state_version": turn.state_version,
            })
            .to_string(),
        ))
        .unwrap();
    assert_eq!(
        router(reopened).oneshot(resume).await.unwrap().status(),
        StatusCode::CONFLICT
    );
}

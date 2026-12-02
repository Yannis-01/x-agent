//! 用实际数据库验证审批检查点事务与重启续跑。

use super::*;
use codeagent_plugin_agent_runtime_v2::v1::agent_loop::CheckpointSealKey;

fn requires_approval() -> ModelAction {
    ModelAction::TextTool(TextToolCall {
        call_id: "durable-text".into(),
        operation: TextOperation::Uppercase,
        text: "hello".into(),
    })
}

#[tokio::test]
async fn stored_approval_survives_restart_and_is_consumed_once_through_the_gate() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("checkpoint.sqlite");
    let key = CheckpointSealKey::new([21; 32]);
    let turn_id = FIRST.into();
    let approval_id = "approval-1".into();
    {
        let state = setup_with_store(SqliteStore::open(&path).unwrap(), &["before restart"]).await;
        let provider = Provider::new([Ok(requires_approval())]);
        let gate = TextGate::default();
        let runner = TurnRunner::new(&provider, &gate).with_checkpoint_key(&key);
        assert!(matches!(
            runner
                .run_active(&state, &turn_id, context())
                .await
                .unwrap(),
            TurnRunOutcome::WaitingApproval(_)
        ));
    }
    let state = ServerState::try_with_storage(SqliteStore::open(path).unwrap()).unwrap();
    let provider = Provider::new([Ok(ModelAction::Final("after restart".into()))]);
    let gate = TextGate::default();
    gate.approved.store(true, Ordering::Release);
    let runner = TurnRunner::new(&provider, &gate).with_checkpoint_key(&key);
    let forward = || runner.resume_stored_approval(&state, &turn_id, &approval_id, 3, context());
    let (first, second) = tokio::join!(forward(), forward());
    let (recovered, duplicate) = match (first, second) {
        (Ok(result), Err(error)) | (Err(error), Ok(result)) => (result, error),
        otherwise => panic!("one restored execution expected: {otherwise:?}"),
    };
    assert!(matches!(duplicate, TurnRunnerError::NotActive));
    assert!(
        matches!(recovered, TurnRunOutcome::Completed { ref turn, ref usage, .. }
        if turn.state == TurnState::Completed && usage.output_tokens == 2)
    );
    assert_eq!(
        *gate.evaluations.lock().unwrap(),
        [Some(approval_id.clone())]
    );
    assert!(matches!(
        runner
            .resume_stored_approval(&state, &turn_id, &approval_id, 3, context())
            .await,
        Err(TurnRunnerError::NotActive)
    ));
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    assert!(matches!(provider.requests.lock().unwrap()[0].last(),
        Some(KernelMessage::ToolResult { call_id, .. }) if call_id == "durable-text"));
}

#[tokio::test]
async fn corrupted_checkpoint_and_failed_resume_transaction_leave_the_turn_waiting() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("checkpoint.sqlite");
    let key = CheckpointSealKey::new([22; 32]);
    let turn_id = FIRST.into();
    let approval_id = "approval-1".into();
    {
        let state = setup_with_store(SqliteStore::open(&path).unwrap(), &["sensitive input"]).await;
        let provider = Provider::new([Ok(requires_approval())]);
        let gate = TextGate::default();
        let runner = TurnRunner::new(&provider, &gate).with_checkpoint_key(&key);
        runner
            .run_active(&state, &turn_id, context())
            .await
            .unwrap();
    }
    let db = rusqlite::Connection::open(&path).unwrap();
    let original: String = db
        .query_row("SELECT checkpoint_json FROM checkpoints", [], |row| {
            row.get(0)
        })
        .unwrap();
    db.execute("UPDATE checkpoints SET checkpoint_json = replace(checkpoint_json, 'sensitive input', 'modified')", []).unwrap();
    let state = ServerState::try_with_storage(SqliteStore::open(path).unwrap()).unwrap();
    let provider = Provider::new([]);
    let gate = TextGate::default();
    let runner = TurnRunner::new(&provider, &gate).with_checkpoint_key(&key);
    assert!(
        runner
            .resume_stored_approval(&state, &turn_id, &approval_id, 3, context())
            .await
            .is_err()
    );

    db.execute("UPDATE checkpoints SET checkpoint_json = ?1", [&original])
        .unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_approval_resume BEFORE INSERT ON events
        WHEN NEW.event_type='TurnApprovalResumed'
        BEGIN SELECT RAISE(ABORT, 'injected test failure'); END;",
    )
    .unwrap();
    assert!(
        runner
            .resume_stored_approval(&state, &turn_id, &approval_id, 3, context())
            .await
            .is_err()
    );
    let turn = state.app.lock().unwrap().turn(&turn_id).unwrap();
    assert_eq!(
        (turn.state, turn.state_version),
        (TurnState::WaitingApproval, 3)
    );
    assert!(gate.evaluations.lock().unwrap().is_empty());
    let pointer: String = db
        .query_row(
            "SELECT checkpoint_id FROM turns WHERE turn_id = ?1",
            [FIRST],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!pointer.is_empty());
}

#[tokio::test]
async fn waiting_event_and_checkpoint_are_rolled_back_together() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("checkpoint.sqlite");
    let state = setup_with_store(SqliteStore::open(&path).unwrap(), &["rollback"]).await;
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_approval_wait BEFORE INSERT ON events
        WHEN NEW.event_type='TurnWaitingApproval'
        BEGIN SELECT RAISE(ABORT, 'injected test failure'); END;",
    )
    .unwrap();
    let provider = Provider::new([Ok(requires_approval())]);
    let gate = TextGate::default();
    let key = CheckpointSealKey::new([23; 32]);
    let runner = TurnRunner::new(&provider, &gate).with_checkpoint_key(&key);
    assert!(
        runner
            .run_active(&state, &FIRST.into(), context())
            .await
            .is_err()
    );
    let current = state.app.lock().unwrap().turn(&FIRST.into()).unwrap();
    assert_eq!(
        (current.state, current.state_version),
        (TurnState::Running, 2)
    );
    let checkpoints: i64 = db
        .query_row("SELECT count(*) FROM checkpoints", [], |row| row.get(0))
        .unwrap();
    assert_eq!(checkpoints, 0);
}

#[tokio::test]
async fn live_durable_handle_checks_gate_and_storage_refuses_unbound_resume() {
    let state = setup(&["approval must remain pending"]).await;
    let key = CheckpointSealKey::new([24; 32]);
    let provider = Provider::new([Ok(requires_approval())]);
    let gate = TextGate::default();
    let runner = TurnRunner::new(&provider, &gate).with_checkpoint_key(&key);
    let turn_id = FIRST.into();
    let TurnRunOutcome::WaitingApproval(wait) = runner
        .run_active(&state, &turn_id, context())
        .await
        .unwrap()
    else {
        panic!("expected waiting approval");
    };
    assert!(
        state
            .persist_turn_state(&turn_id, 3, TurnState::Running)
            .is_err()
    );

    let replacement = runner.resume_approval(&state, wait).await.unwrap();
    assert!(matches!(replacement, TurnRunOutcome::WaitingApproval(_)));
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    assert_eq!(
        *gate.evaluations.lock().unwrap(),
        [None, Some("approval-1".into())]
    );

    let store = state.storage.as_ref().unwrap();
    assert!(store.load_approval_checkpoint(FIRST, 3).unwrap().is_none());
    assert!(store.load_approval_checkpoint(FIRST, 5).unwrap().is_some());
    let still_waiting = state.app.lock().unwrap().turn(&turn_id).unwrap();
    assert_eq!(
        (still_waiting.state, still_waiting.state_version),
        (TurnState::WaitingApproval, 5)
    );
}

#[tokio::test]
async fn wrong_approval_identity_is_rejected_before_the_gate_or_transition() {
    let state = setup(&["approval identity"]).await;
    let key = CheckpointSealKey::new([25; 32]);
    let provider = Provider::new([Ok(requires_approval())]);
    let gate = TextGate::default();
    let runner = TurnRunner::new(&provider, &gate).with_checkpoint_key(&key);
    let turn_id = FIRST.into();
    assert!(matches!(
        runner
            .run_active(&state, &turn_id, context())
            .await
            .unwrap(),
        TurnRunOutcome::WaitingApproval(_)
    ));
    assert!(matches!(
        runner
            .resume_stored_approval(&state, &turn_id, &"different approval".into(), 3, context())
            .await,
        Err(TurnRunnerError::ContextMismatch)
    ));
    let mut wrong_workspace = context();
    wrong_workspace.call.workspace_id = Some("different workspace".into());
    assert!(matches!(
        runner
            .resume_stored_approval(&state, &turn_id, &"approval-1".into(), 3, wrong_workspace)
            .await,
        Err(TurnRunnerError::ContextMismatch)
    ));
    assert_eq!(*gate.evaluations.lock().unwrap(), [None]);
    let waiting = state.app.lock().unwrap().turn(&turn_id).unwrap();
    assert_eq!(
        (waiting.state, waiting.state_version),
        (TurnState::WaitingApproval, 3)
    );
}

#[tokio::test]
async fn interruption_after_consumption_cannot_restart_the_turn_from_its_input() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("checkpoint.sqlite");
    let key = CheckpointSealKey::new([26; 32]);
    let turn_id = FIRST.into();
    {
        let state = setup_with_store(SqliteStore::open(&path).unwrap(), &["never repeat"]).await;
        let provider = Provider::new([Ok(requires_approval())]);
        let gate = TextGate::default();
        let runner = TurnRunner::new(&provider, &gate).with_checkpoint_key(&key);
        let TurnRunOutcome::WaitingApproval(wait) = runner
            .run_active(&state, &turn_id, context())
            .await
            .unwrap()
        else {
            panic!("expected approval");
        };
        let WaitingTurn {
            machine,
            checkpoint,
            context,
            approval_id,
            ..
        } = *wait.0;
        // 模拟事务已提交，但进程在重新进入能力门禁前中断。
        let _ = consume_checked(ResumeRequest {
            state: state.clone(),
            turn_id: turn_id.clone(),
            approval_id,
            waiting_version: 3,
            context,
            key: key.clone(),
            original: Some((machine, checkpoint)),
            authorization: None,
            shutdown: None,
        })
        .unwrap();
    }
    let state = ServerState::try_with_storage(SqliteStore::open(path).unwrap()).unwrap();
    let waiting = state.app.lock().unwrap().turn(&turn_id).unwrap();
    assert_eq!(
        (waiting.state, waiting.state_version),
        (TurnState::Suspended, 5)
    );
    let resume = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/turns/{FIRST}/resume"))
        .header("content-type", "application/json")
        .body(Body::from(r#"{"request_id":"ordinary-resume","idempotency_key":"ordinary-key","state_version":5}"#))
        .unwrap();
    assert_eq!(
        router(state.clone())
            .oneshot(resume)
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        state.app.lock().unwrap().turn(&turn_id).unwrap().state,
        TurnState::Suspended
    );
}

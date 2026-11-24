use super::*;
use agent_contracts::{IdempotencyKey, RequestId, SessionId, SubmitTurn, TurnId, TurnState};

fn request(n: u32) -> SubmitTurn {
    SubmitTurn::new(
        RequestId::from(format!("r-{n}")),
        IdempotencyKey::from(format!("i-{n}")),
        SessionId::from("s-1"),
        format!("input-{n}"),
    )
}

#[test]
fn queue_is_serial_and_has_eight_entry_limit() {
    let mut coordinator = SessionCoordinator::new(SessionId::from("s-1"));
    for n in 0..8 {
        assert!(coordinator.submit(request(n)).is_ok());
    }
    assert_eq!(coordinator.queued_len(), 7);
    assert_eq!(coordinator.submit(request(8)), Err(AppError::QueueFull));
    assert!(coordinator.active_turn().is_some());
    coordinator.finish_active().unwrap();
    assert!(coordinator.active_turn().is_some());
}

#[test]
fn idempotency_returns_original_turn() {
    let mut coordinator = SessionCoordinator::new(SessionId::from("s-1"));
    let first = request(1);
    let turn = coordinator.submit(first.clone()).unwrap();
    assert_eq!(coordinator.submit(first).unwrap(), turn);
    assert_eq!(coordinator.queued_len(), 0);
}

#[test]
fn idempotency_rejects_same_key_with_different_request() {
    let mut coordinator = SessionCoordinator::new(SessionId::from("s-1"));
    coordinator.submit(request(1)).unwrap();
    let mut conflicting = request(2);
    conflicting.idempotency_key = IdempotencyKey::from("i-1");
    assert_eq!(
        coordinator.submit(conflicting),
        Err(AppError::IdempotencyConflict)
    );
}

#[test]
fn cancel_rejects_stale_state_version() {
    let mut coordinator = SessionCoordinator::new(SessionId::from("s-1"));
    let turn_id = coordinator.submit(request(1)).unwrap();
    assert_eq!(
        coordinator.cancel_turn(&turn_id, 1),
        Err(AppError::VersionConflict {
            expected: 1,
            actual: 2
        })
    );
}

#[test]
fn restore_turn_rebuilds_running_state_idempotently() {
    let mut state = AppState::default();
    state.restore_session(SessionId::from("s-1"));
    state
        .restore_turn(
            SessionId::from("s-1"),
            TurnId::from("t-1"),
            TurnState::Running,
            7,
        )
        .unwrap();
    state
        .restore_turn(
            SessionId::from("s-1"),
            TurnId::from("t-1"),
            TurnState::Running,
            7,
        )
        .unwrap();
    assert_eq!(state.turn(&TurnId::from("t-1")).unwrap().state_version, 7);
}

#[test]
fn restored_turn_keeps_its_persisted_version() {
    let mut coordinator = SessionCoordinator::new("s-1".into());
    let turn_id = TurnId::from("t-1");
    coordinator
        .restore_turn(turn_id.clone(), TurnState::Reconcile, 3)
        .unwrap();
    assert_eq!(coordinator.turn(&turn_id).unwrap().state_version, 3);
}

#[test]
fn restored_queue_keeps_versions_and_starts_in_restore_order() {
    let mut coordinator = SessionCoordinator::new("s-1".into());
    let first_queued = TurnId::from("t-2");
    let second_queued = TurnId::from("t-3");
    coordinator
        .restore_turn(first_queued.clone(), TurnState::Admitted, 3)
        .unwrap();
    coordinator
        .restore_turn(second_queued.clone(), TurnState::Admitted, 4)
        .unwrap();
    assert!(coordinator.active_turn().is_none());

    let running = TurnId::from("t-1");
    coordinator
        .restore_turn(running.clone(), TurnState::Running, 2)
        .unwrap();
    assert_eq!(coordinator.turn(&first_queued).unwrap().state_version, 3);
    assert_eq!(coordinator.finish_active().unwrap(), Some(running));
    assert_eq!(coordinator.active_turn().unwrap().turn_id, first_queued);
    assert_eq!(coordinator.active_turn().unwrap().state_version, 4);
    assert_eq!(coordinator.turn(&second_queued).unwrap().state_version, 4);
}

#[test]
fn failed_restored_turn_does_not_hold_active_slot_or_reuse_its_id() {
    let mut coordinator = SessionCoordinator::new("s-1".into());
    let existing_id = TurnId::from("s-1-turn-2");
    coordinator
        .restore_turn(existing_id.clone(), TurnState::Failed, 9)
        .unwrap();
    assert!(coordinator.active_turn().is_none());
    let fresh_id = coordinator.submit(request(1)).unwrap();
    assert_eq!(fresh_id.as_str(), "s-1-turn-3");
    assert_eq!(coordinator.turn(&existing_id).unwrap().state_version, 9);
}

#[test]
fn restoring_multiple_active_turns_returns_conflict() {
    let mut coordinator = SessionCoordinator::new("s-1".into());
    coordinator
        .restore_turn("t-1".into(), TurnState::Running, 2)
        .unwrap();
    assert_eq!(
        coordinator.restore_turn("t-2".into(), TurnState::WaitingApproval, 4),
        Err(AppError::InvalidState(TurnState::WaitingApproval))
    );
    assert!(coordinator.turn(&"t-2".into()).is_none());
}

#[test]
fn illegal_completion_and_cancellation_keep_the_active_turn() {
    let mut coordinator = SessionCoordinator::new("s-1".into());
    let turn_id = TurnId::from("t-1");
    coordinator
        .restore_turn(turn_id.clone(), TurnState::Reconcile, 8)
        .unwrap();
    assert!(coordinator.finish_active().is_err());
    assert!(coordinator.cancel_active().is_err());
    let turn = coordinator.active_turn().unwrap();
    assert_eq!(turn.turn_id, turn_id);
    assert_eq!(turn.state, TurnState::Reconcile);
    assert!(!turn.is_cancelled());
}

#[test]
fn version_exhaustion_does_not_partially_finish_a_turn() {
    let mut coordinator = SessionCoordinator::new("s-1".into());
    let turn_id = TurnId::from("t-1");
    coordinator
        .restore_turn(turn_id.clone(), TurnState::Running, i64::MAX - 1)
        .unwrap();
    assert!(coordinator.finish_active().is_err());
    let turn = coordinator.turn(&turn_id).unwrap();
    assert_eq!(turn.state, TurnState::Running);
    assert_eq!(turn.state_version, i64::MAX - 1);
}

#[test]
fn failed_turn_can_be_resumed_only_if_its_session_is_idle() {
    let mut coordinator = SessionCoordinator::new("s-1".into());
    let failed_id = TurnId::from("t-failed");
    coordinator
        .restore_turn(failed_id.clone(), TurnState::Failed, 9)
        .unwrap();
    let running_id = coordinator.submit(request(1)).unwrap();
    assert_eq!(
        coordinator.resume_turn(&failed_id, 9),
        Err(AppError::InvalidState(TurnState::Failed))
    );
    assert_eq!(coordinator.finish_active().unwrap(), Some(running_id));
    let resumed = coordinator.resume_turn(&failed_id, 9).unwrap();
    assert_eq!(resumed.state, TurnState::Running);
    assert_eq!(resumed.state_version, 11);
}

#[test]
fn suspended_turn_gets_one_new_execution_claim_after_persisted_resume() {
    let mut coordinator = SessionCoordinator::new("s-1".into());
    let turn_id = TurnId::from("t-paused");
    coordinator
        .restore_turn(turn_id.clone(), TurnState::Running, 2)
        .unwrap();
    let previous = coordinator
        .active_turn()
        .unwrap()
        .claim_execution()
        .unwrap();
    let paused = coordinator
        .transition_turn_with::<AppError>(&turn_id, 2, TurnState::Suspended, |_, _| Ok(()))
        .unwrap();
    assert_eq!(
        coordinator.resume_with(&turn_id, paused.state_version, |_| Err(
            AppError::InvalidRequest
        )),
        Err(AppError::InvalidRequest)
    );
    assert_eq!(coordinator.turn(&turn_id).unwrap(), paused);
    assert!(coordinator.active_turn().unwrap().has_execution_claim());

    let resumed = coordinator
        .resume_turn(&turn_id, paused.state_version)
        .unwrap();
    let active = coordinator.active_turn().unwrap();
    let execution = active.claim_execution().unwrap();
    assert_eq!(execution.state_version, resumed.state_version);
    assert!(execution.state_version > previous.state_version);
    assert!(active.claim_execution().is_none());
}

use super::*;
use crate::recovery::plan::build_actions;
use codeagent_plugin_agent_runtime::application::AppState;
use codeagent_plugin_session_management::storage::{RecoverableTurn, RecoveryState, SqliteStore};
use core_contracts::{SessionId, TurnId, TurnState};

fn store_with_session() -> SqliteStore {
    let store = SqliteStore::open_in_memory().unwrap();
    initialize_session(&store);
    store
}

fn initialize_session(store: &SqliteStore) {
    store
        .create_workspace("w", "u", "/workspace", "p", "2026-11-22T00:00:00Z")
        .unwrap();
    store
        .create_session(
            "s",
            "w",
            "c",
            "2027-02-20T00:00:00Z",
            "2026-11-22T00:00:00Z",
        )
        .unwrap();
    store
        .create_branch("b", "s", None, "fork", "c", "{}", "2026-11-22T00:00:00Z")
        .unwrap();
}

#[test]
fn consistent_scan_produces_ready_plan_and_is_idempotent() {
    let store = store_with_session();
    let mut coordinator = RecoveryCoordinator::new("v1");
    let first = coordinator.scan(&store).unwrap();
    let second = coordinator.scan(&store).unwrap();
    assert_eq!(first, second);
    assert_eq!(first.state, StartupState::Ready);
    assert!(first.actions.is_empty());
    assert_eq!(coordinator.last_plan(), Some(&second));
}

#[test]
fn recovery_error_enters_maintenance_and_suspends_turns() {
    let store = store_with_session();
    store
        .create_turn(
            "t-1",
            "s",
            "b",
            "message",
            "c",
            "{}",
            "{}",
            "{}",
            "2026-11-22T00:00:00Z",
        )
        .unwrap();
    store
        .save_snapshot(
            "snapshot-1",
            "s",
            0,
            "{}",
            "digest",
            "old-schema",
            "2026-11-22T00:00:00Z",
        )
        .unwrap();
    let mut coordinator = RecoveryCoordinator::new("v1");
    let plan = coordinator.scan(&store).unwrap();
    assert_eq!(plan.state, StartupState::Maintenance);
    assert!(
        plan.issues
            .iter()
            .any(|issue| issue.code == "snapshot_schema_incompatible")
    );
}

#[test]
fn waiting_approval_turn_is_not_resumed_automatically() {
    let actions = build_actions(
        RecoveryState::Ready,
        &[RecoverableTurn {
            turn_id: "t-approval".into(),
            session_id: "s".into(),
            state: "WaitingApproval".into(),
            state_version: 3,
            active_invocation_id: None,
        }],
    );
    assert_eq!(
        actions,
        vec![RecoveryAction::AwaitApproval {
            turn_id: "t-approval".into(),
            session_id: "s".into(),
            state_version: 3,
        }]
    );
}

#[test]
fn applying_plan_rebuilds_app_sessions_and_is_idempotent() {
    let store = store_with_session();
    let mut coordinator = RecoveryCoordinator::new("v1");
    let plan = coordinator.scan(&store).unwrap();
    let mut app = AppState::default();
    assert_eq!(coordinator.apply_plan(&store, &plan, &mut app).unwrap(), 0);
    assert_eq!(app.session_count(), 1);
    assert_eq!(coordinator.apply_plan(&store, &plan, &mut app).unwrap(), 0);
    assert_eq!(app.session_count(), 1);
}

#[test]
fn suspended_turn_stays_suspended_and_unknown_invocation_requires_reconciliation() {
    let suspended = RecoverableTurn {
        turn_id: "suspended".into(),
        session_id: "s".into(),
        state: "Suspended".into(),
        state_version: 6,
        active_invocation_id: None,
    };
    let unknown_invocation = RecoverableTurn {
        turn_id: "awaiting".into(),
        state: "WaitingApproval".into(),
        active_invocation_id: Some("inv-1".into()),
        ..suspended.clone()
    };
    for state in [RecoveryState::Ready, RecoveryState::RecoveryError] {
        assert_eq!(
            build_actions(state, &[suspended.clone(), unknown_invocation.clone()]),
            vec![
                RecoveryAction::Suspend {
                    turn_id: "suspended".into(),
                    session_id: "s".into(),
                    state_version: 6,
                },
                RecoveryAction::Reconcile {
                    turn_id: "awaiting".into(),
                    session_id: "s".into(),
                    state_version: 6,
                },
            ]
        );
    }
}

fn plan_with(actions: Vec<RecoveryAction>) -> RecoveryPlan {
    RecoveryPlan {
        state: StartupState::Ready,
        sessions_checked: 1,
        actions,
        issues: Vec::new(),
    }
}

fn resume_action(turn_id: &str, state_version: i64) -> RecoveryAction {
    RecoveryAction::Resume {
        turn_id: turn_id.into(),
        session_id: "s".into(),
        state_version,
    }
}

#[test]
fn conflicting_or_invalid_versions_leave_all_sessions_untouched() {
    let (_directory, store, connection) = store_with_recovering_turn();
    add_recovering_turn(&store, &connection, "t-2", 4);
    let mut coordinator = RecoveryCoordinator::new("v1");
    for version in [4, -1] {
        connection
            .execute(
                "UPDATE turns SET state_version = ?1 WHERE turn_id = 't-2'",
                [version],
            )
            .unwrap();
        let plan = coordinator.scan(&store).unwrap();
        assert_eq!(
            plan.actions,
            vec![resume_action("t-1", 3), resume_action("t-2", version)]
        );
        let mut app = AppState::default();
        app.restore_session(SessionId::from("already-in-memory"));
        assert!(matches!(
            coordinator.apply_plan(&store, &plan, &mut app),
            Err(RecoveryError::Application(_))
        ));
        assert_eq!(app.session_count(), 1);
        assert!(app.turn(&TurnId::from("t-1")).is_none());
    }
}

#[test]
fn maintenance_plan_rejects_resume_even_if_constructed_by_caller() {
    let store = store_with_session();
    let coordinator = RecoveryCoordinator::new("v1");
    let plan = RecoveryPlan {
        state: StartupState::Maintenance,
        ..plan_with(vec![resume_action("t-1", 3)])
    };
    let mut app = AppState::default();
    assert!(coordinator.apply_plan(&store, &plan, &mut app).is_err());
    assert_eq!(app.session_count(), 0);
}

#[test]
fn repeated_valid_plan_preserves_live_turn_progress() {
    let (_directory, store, _connection) = store_with_recovering_turn();
    let mut coordinator = RecoveryCoordinator::new("v1");
    let plan = coordinator.scan(&store).unwrap();
    assert_eq!(plan.actions, vec![resume_action("t-1", 3)]);
    let mut app = AppState::default();
    assert_eq!(coordinator.apply_plan(&store, &plan, &mut app).unwrap(), 1);
    app.cancel_turn(&TurnId::from("t-1"), 3).unwrap();
    assert_eq!(coordinator.apply_plan(&store, &plan, &mut app).unwrap(), 1);
    let turn = app.turn(&TurnId::from("t-1")).unwrap();
    assert_eq!(turn.state, TurnState::Cancelled);
    assert_eq!(turn.state_version, 4);
}

fn store_with_recovering_turn() -> (tempfile::TempDir, SqliteStore, rusqlite::Connection) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("recovery.sqlite");
    let store = SqliteStore::open(&path).unwrap();
    initialize_session(&store);
    // 用独立连接模拟重启前已提交的真实持久状态。
    let connection = rusqlite::Connection::open(&path).unwrap();
    add_recovering_turn(&store, &connection, "t-1", 3);
    (directory, store, connection)
}

fn add_recovering_turn(
    store: &SqliteStore,
    connection: &rusqlite::Connection,
    turn_id: &str,
    version: i64,
) {
    store
        .create_turn(
            turn_id,
            "s",
            "b",
            "m",
            "c",
            "{}",
            "{}",
            "{}",
            "2026-11-22T00:00:00Z",
        )
        .unwrap();
    connection
        .execute(
            "UPDATE turns SET state = 'Recovering', state_version = ?1 WHERE turn_id = ?2",
            rusqlite::params![version, turn_id],
        )
        .unwrap();
}

#[test]
fn applying_fabricated_or_modified_turn_rejects_the_entire_plan() {
    let (_directory, store, _connection) = store_with_recovering_turn();
    let mut coordinator = RecoveryCoordinator::new("v1");
    let original = coordinator.scan(&store).unwrap();
    for modified in [resume_action("not-persisted", 3), resume_action("t-1", 4)] {
        let mut app = AppState::default();
        let plan = RecoveryPlan {
            actions: vec![modified],
            ..original.clone()
        };
        assert!(coordinator.apply_plan(&store, &plan, &mut app).is_err());
        assert_eq!(app.session_count(), 0);
        assert_eq!(coordinator.last_plan(), Some(&original));
    }
}

#[test]
fn previously_scanned_turn_cannot_be_resumed_after_its_persisted_completion() {
    let (_directory, store, connection) = store_with_recovering_turn();
    let mut coordinator = RecoveryCoordinator::new("v1");
    let original = coordinator.scan(&store).unwrap();
    connection
        .execute(
            "UPDATE turns SET state = 'Completed', state_version = 4 WHERE turn_id = 't-1'",
            [],
        )
        .unwrap();
    let mut app = AppState::default();
    assert!(coordinator.apply_plan(&store, &original, &mut app).is_err());
    assert_eq!(app.session_count(), 0);
    assert_eq!(coordinator.last_plan(), Some(&original));
}

#[test]
fn newly_entered_maintenance_invalidates_ready_plan() {
    let (_directory, store, _connection) = store_with_recovering_turn();
    let mut coordinator = RecoveryCoordinator::new("v1");
    let ready = coordinator.scan(&store).unwrap();
    store
        .save_snapshot(
            "snapshot-1",
            "s",
            0,
            "{}",
            "digest",
            "old-schema",
            "2026-11-22T00:00:00Z",
        )
        .unwrap();
    let mut app = AppState::default();
    assert!(coordinator.apply_plan(&store, &ready, &mut app).is_err());
    assert_eq!(app.session_count(), 0);
    let maintenance = coordinator.scan(&store).unwrap();
    assert_eq!(maintenance.state, StartupState::Maintenance);
    assert_eq!(
        coordinator
            .apply_plan(&store, &maintenance, &mut app)
            .unwrap(),
        1
    );
    assert_eq!(
        app.turn(&TurnId::from("t-1")).unwrap().state,
        TurnState::Suspended
    );
    assert_eq!(
        coordinator
            .apply_plan(&store, &maintenance, &mut app)
            .unwrap(),
        1
    );
}

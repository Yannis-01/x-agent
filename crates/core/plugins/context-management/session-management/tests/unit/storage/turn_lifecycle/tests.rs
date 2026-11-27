//! 确认业务契约保留回执、事实和队列接替的同一事务。

use crate::storage::SqliteStore;
use core_contracts::{
    DurableTurnTransition, DurableTurnVersion, TurnControlCommand, TurnControlKind,
    TurnLifecycleErrorKind, TurnLifecycleStore, TurnState,
};

const NOW: &str = "2026-11-22T00:00:00Z";

#[test]
fn control_contract_preserves_idempotent_receipt_and_queue_promotion() {
    let store = fixture();
    let backend: &dyn TurnLifecycleStore = &store;
    let command = TurnControlCommand {
        turn_id: "first",
        request_id: "cancel-request",
        idempotency_key: "cancel-key",
        expected_version: 2,
        kind: TurnControlKind::Cancel {
            reason: "用户取消"
        },
    };
    assert!(backend.find_control(command).unwrap().is_none());
    backend
        .commit_control(
            command,
            transition("first", TurnState::Running, 2, TurnState::Cancelled, 3),
            Some(transition(
                "next",
                TurnState::Admitted,
                1,
                TurnState::Running,
                2,
            )),
        )
        .unwrap();

    let receipt = backend.find_control(command).unwrap().unwrap();
    assert_eq!(receipt.state, TurnState::Cancelled);
    assert_eq!(receipt.state_version, 3);
    assert_eq!(store.load_turn("next").unwrap().unwrap().state, "Running");
    let mismatch = TurnControlCommand {
        turn_id: "first",
        request_id: "cancel-request",
        idempotency_key: "cancel-key",
        expected_version: 2,
        kind: TurnControlKind::Cancel {
            reason: "不同的取消原因",
        },
    };
    assert_eq!(
        backend.find_control(mismatch).unwrap_err().kind(),
        TurnLifecycleErrorKind::IdempotencyConflict
    );
}

#[test]
fn completion_contract_rolls_back_assistant_message_and_queue_on_fact_failure() {
    let store = fixture();
    store
        .with_connection(|connection| {
            connection.execute_batch(
                "CREATE TRIGGER reject_promotion_fact BEFORE INSERT ON events
                WHEN NEW.event_type = 'TurnStarted'
                BEGIN SELECT RAISE(ABORT, 'promotion fixture'); END;",
            )?;
            Ok(())
        })
        .unwrap();
    let backend: &dyn TurnLifecycleStore = &store;
    let complete = || {
        backend.commit_completion(
            transition("first", TurnState::Running, 2, TurnState::Completed, 4),
            Some(transition(
                "next",
                TurnState::Admitted,
                1,
                TurnState::Running,
                2,
            )),
            Some(r#""答复""#),
        )
    };
    assert!(complete().is_err());
    assert_eq!(store.load_turn("first").unwrap().unwrap().state, "Running");
    assert_eq!(store.load_turn("next").unwrap().unwrap().state, "Admitted");
    assert_eq!(assistant_message_count(&store), 0);
    assert!(
        store
            .read_events("session", 0, 20)
            .unwrap()
            .iter()
            .all(|event| event.event_type != "TurnCompleted")
    );
    store
        .with_connection(|connection| {
            connection.execute_batch("DROP TRIGGER reject_promotion_fact")?;
            Ok(())
        })
        .unwrap();
    complete().unwrap();
    assert_eq!(assistant_message_count(&store), 1);
    assert_eq!(store.load_turn("next").unwrap().unwrap().state, "Running");
}

#[test]
fn pending_invocation_is_version_bound_and_rechecked_inside_reconcile_transaction() {
    let store = fixture();
    store
        .with_connection(|connection| {
            connection.execute_batch(
                "INSERT INTO invocations(invocation_id, turn_id, kind, plugin_id, plugin_version,
                    request_digest, phase, side_effect_state)
                 VALUES ('pending', 'first', 'Tool', 'tool', '1', 'digest', 'Started', 'IntentRecorded');
                 UPDATE turns SET active_invocation_id = 'pending' WHERE turn_id = 'first';",
            )?;
            Ok(())
        })
        .unwrap();
    let backend: &dyn TurnLifecycleStore = &store;

    assert!(backend.pending_external_invocation("first", 2).unwrap());
    assert!(!backend.pending_external_invocation("first", 1).unwrap());

    store
        .with_connection(|connection| {
            connection.execute_batch(
                "UPDATE invocations SET phase = 'Completed', side_effect_state = 'Completed'
                    WHERE invocation_id = 'pending';",
            )?;
            Ok(())
        })
        .unwrap();
    let attempted = backend.commit_runtime_transition(
        transition("first", TurnState::Running, 2, TurnState::Reconcile, 3),
        None,
    );
    assert_eq!(
        attempted.unwrap_err().kind(),
        TurnLifecycleErrorKind::StateConflict
    );
    assert_eq!(store.load_turn("first").unwrap().unwrap().state, "Running");
    assert!(
        store
            .read_events("session", 0, 20)
            .unwrap()
            .iter()
            .all(|event| event.event_type != "TurnNeedsReconciliation")
    );
}

fn fixture() -> SqliteStore {
    let store = SqliteStore::open_in_memory().unwrap();
    store
        .create_workspace("workspace", "owner", "resources/storage", "profile", NOW)
        .unwrap();
    store
        .create_session("session", "workspace", "config", NOW, NOW)
        .unwrap();
    store
        .create_branch("branch", "session", None, "root", "config", "{}", NOW)
        .unwrap();
    for turn in ["first", "next"] {
        store
            .create_turn(
                turn, "session", "branch", "input", "config", "{}", "{}", "{}", NOW,
            )
            .unwrap();
    }
    store
        .with_connection(|connection| {
            connection.execute_batch(
                "UPDATE turns SET state = 'Running', state_version = 2 WHERE turn_id = 'first';
             UPDATE turns SET state = 'Admitted', state_version = 1 WHERE turn_id = 'next';",
            )?;
            Ok(())
        })
        .unwrap();
    store
}

fn transition<'a>(
    turn_id: &'a str,
    before: TurnState,
    previous: i64,
    after: TurnState,
    next: i64,
) -> DurableTurnTransition<'a> {
    DurableTurnTransition {
        turn_id,
        session_id: "session",
        before: DurableTurnVersion {
            state: before,
            version: previous,
        },
        after: DurableTurnVersion {
            state: after,
            version: next,
        },
    }
}

fn assistant_message_count(store: &SqliteStore) -> i64 {
    store
        .with_connection(|connection| {
            Ok(connection.query_row(
                "SELECT COUNT(*) FROM messages WHERE role = 'assistant'",
                [],
                |row| row.get(0),
            )?)
        })
        .unwrap()
}

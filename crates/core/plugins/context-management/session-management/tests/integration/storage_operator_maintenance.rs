//! 验证人工维护的重启、重放和审计事务边界。

use codeagent_plugin_session_management::storage::{
    OperatorMaintenanceAction::{Enter, Exit},
    OperatorMaintenanceCommand,
    OperatorMaintenancePhase::{Draining, Maintenance, Ready},
    OperatorMaintenanceState, SqliteStore, StorageError,
};
use rusqlite::Connection;

#[path = "storage_operator_maintenance/proof.rs"]
mod proof;

const TOKEN_DIGEST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const OTHER_DIGEST: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn entry() -> OperatorMaintenanceCommand<'static> {
    OperatorMaintenanceCommand {
        request_id: "request-1",
        idempotency_key: "command-1",
        expected_revision: 0,
        action: Enter,
        token_digest: TOKEN_DIGEST,
    }
}

#[test]
fn restart_replays_the_bound_command_and_rejects_stale_completion() {
    let data = tempfile::tempdir().unwrap();
    let path = data.path().join("main.sqlite");
    let store = SqliteStore::open(&path).unwrap();
    assert_eq!(
        store.operator_maintenance_state().unwrap(),
        OperatorMaintenanceState {
            revision: 0,
            phase: Ready
        }
    );
    let first = entry();
    let original = store.begin_operator_maintenance(first).unwrap();
    assert_eq!(
        original,
        OperatorMaintenanceState {
            revision: 1,
            phase: Draining
        }
    );
    drop(store);
    let store = SqliteStore::open(&path).unwrap();
    assert_eq!(store.operator_maintenance_state().unwrap(), original);
    assert_eq!(store.begin_operator_maintenance(first).unwrap(), original);
    for changed in [
        OperatorMaintenanceCommand {
            request_id: "changed",
            ..first
        },
        OperatorMaintenanceCommand {
            expected_revision: 1,
            ..first
        },
        OperatorMaintenanceCommand {
            action: Exit,
            ..first
        },
        OperatorMaintenanceCommand {
            token_digest: OTHER_DIGEST,
            ..first
        },
    ] {
        assert!(matches!(
            store.begin_operator_maintenance(changed),
            Err(StorageError::DuplicateIdempotency)
        ));
    }
    let replacement = OperatorMaintenanceCommand {
        idempotency_key: "command-2",
        request_id: "request-2",
        expected_revision: 1,
        token_digest: OTHER_DIGEST,
        ..first
    };
    assert_eq!(
        store.begin_operator_maintenance(replacement).unwrap(),
        OperatorMaintenanceState {
            revision: 2,
            phase: Draining
        }
    );
    assert!(store.complete_operator_maintenance(1).is_err());
    let done = store.complete_operator_maintenance(2).unwrap();
    assert_eq!(
        done,
        OperatorMaintenanceState {
            revision: 2,
            phase: Maintenance
        }
    );
    assert_eq!(store.complete_operator_maintenance(2).unwrap(), done);
    assert_eq!(store.begin_operator_maintenance(replacement).unwrap(), done);
    let receipt = store
        .operator_maintenance_receipt(replacement.idempotency_key)
        .unwrap()
        .unwrap();
    assert_eq!(receipt.request_id, replacement.request_id);
    assert_eq!(receipt.idempotency_key, replacement.idempotency_key);
    assert_eq!(receipt.expected_revision, replacement.expected_revision);
    assert_eq!(receipt.action, replacement.action);
    assert_eq!(receipt.token_digest, replacement.token_digest);
    assert_eq!(receipt.state, done);

    let exit = OperatorMaintenanceCommand {
        request_id: "request-3",
        idempotency_key: "command-3",
        expected_revision: 2,
        action: Exit,
        token_digest: TOKEN_DIGEST,
    };
    let ready = store.begin_operator_maintenance(exit).unwrap();
    assert_eq!(
        ready,
        OperatorMaintenanceState {
            revision: 3,
            phase: Ready
        }
    );
    assert_eq!(store.begin_operator_maintenance(exit).unwrap(), ready);
    assert!(store.complete_operator_maintenance(2).is_err());
}

#[test]
fn failed_audit_rolls_back_the_state_and_receipt_together() {
    let data = tempfile::tempdir().unwrap();
    let path = data.path().join("main.sqlite");
    let store = SqliteStore::open(&path).unwrap();
    let observer = Connection::open(path).unwrap();
    let first = entry();
    observer.execute_batch("CREATE TRIGGER fault BEFORE INSERT ON audit_records BEGIN SELECT RAISE(ABORT, 'injected audit failure'); END;").unwrap();
    assert!(store.begin_operator_maintenance(first).is_err());
    assert!(
        store
            .operator_maintenance_receipt(first.idempotency_key)
            .unwrap()
            .is_none()
    );
    assert_eq!(store.operator_maintenance_state().unwrap().phase, Ready);
    observer.execute_batch("DROP TRIGGER fault;").unwrap();
    let draining = store.begin_operator_maintenance(first).unwrap();
    observer.execute_batch("CREATE TRIGGER fault BEFORE INSERT ON audit_records BEGIN SELECT RAISE(ABORT, 'injected audit failure'); END;").unwrap();
    assert!(
        store
            .complete_operator_maintenance(draining.revision)
            .is_err()
    );
    assert_eq!(store.operator_maintenance_state().unwrap(), draining);
    assert_eq!(
        store
            .operator_maintenance_receipt(first.idempotency_key)
            .unwrap()
            .unwrap()
            .state,
        draining
    );
    observer.execute_batch("DROP TRIGGER fault;").unwrap();
    assert_eq!(
        store
            .complete_operator_maintenance(draining.revision)
            .unwrap()
            .phase,
        Maintenance
    );
    let decisions: Vec<String> = observer
        .prepare(
            "SELECT decision FROM audit_records WHERE action='maintenance.enter' ORDER BY decision",
        )
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(decisions, ["completed", "confirmed"]);
}

#[test]
fn a_rewound_singleton_never_restores_ready() {
    let data = tempfile::tempdir().unwrap();
    let path = data.path().join("main.sqlite");
    let store = SqliteStore::open(&path).unwrap();
    let entered = store.begin_operator_maintenance(entry()).unwrap();
    store
        .complete_operator_maintenance(entered.revision)
        .unwrap();
    let db = Connection::open(path).unwrap();
    db.execute(
        "UPDATE operator_maintenance_state SET revision=0, phase='ready'",
        [],
    )
    .unwrap();
    assert!(matches!(
        store.operator_maintenance_state(),
        Err(StorageError::Recovery(_))
    ));
}

#[test]
fn a_request_id_is_bound_to_its_first_successful_command_key() {
    let store = SqliteStore::open_in_memory().unwrap();
    let first = entry();
    assert!(
        !store
            .operator_maintenance_request_id_used(first.request_id)
            .unwrap()
    );
    let draining = store.begin_operator_maintenance(first).unwrap();
    assert!(
        store
            .operator_maintenance_request_id_used(first.request_id)
            .unwrap()
    );
    let new_key = OperatorMaintenanceCommand {
        idempotency_key: "different-command-key",
        expected_revision: draining.revision,
        token_digest: OTHER_DIGEST,
        ..first
    };
    assert!(matches!(
        store.begin_operator_maintenance(new_key),
        Err(StorageError::Conflict(_))
    ));
    assert_eq!(store.operator_maintenance_state().unwrap(), draining);
    assert_eq!(store.begin_operator_maintenance(first).unwrap(), draining);
    assert!(
        store
            .operator_maintenance_receipt(new_key.idempotency_key)
            .unwrap()
            .is_none()
    );
}

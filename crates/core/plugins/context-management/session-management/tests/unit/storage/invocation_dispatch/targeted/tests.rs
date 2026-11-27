//! 精确绑定、重启恢复及原子落盘的回归用例。

use super::*;
use crate::storage::{TurnVersion, TurnWrite};

const INVOCATION: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const REQUEST: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const PACKAGE: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const OTHER_PACKAGE: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
const NOW: &str = "2026-11-22T00:00:00Z";

const TARGET: ExternalInvocationTarget<'static> = ExternalInvocationTarget {
    package_digest: PACKAGE,
    capability: "executor.save_note",
    action: "save_note",
};
const INTENT: ExternalInvocationIntent<'static> = ExternalInvocationIntent {
    invocation_id: INVOCATION,
    turn_id: "t",
    session_id: "s",
    turn_state_version: 2,
    kind: ExternalInvocationKind::Executor,
    plugin_id: "worker.notes",
    plugin_version: "1.0.0",
    idempotency_key: "approval-turn-example",
    request_digest: REQUEST,
    budget_snapshot_json: r#"{"used_steps":1,"used_tool_calls":1}"#,
};

fn seed(store: &SqliteStore) {
    store
        .create_workspace("w", "user", "resources/storage", "p", NOW)
        .unwrap();
    store.create_session("s", "w", "c", NOW, NOW).unwrap();
    store
        .create_branch("b", "s", None, "genesis", "c", "{}", NOW)
        .unwrap();
    store
        .create_turn("t", "s", "b", "input", "c", "{}", "{}", "{}", NOW)
        .unwrap();
    store
        .with_connection(|db| {
            db.execute(
                "UPDATE turns SET state='Running', state_version=2 WHERE turn_id='t'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
}

#[test]
fn target_admission_is_atomic_and_replays_only_the_exact_package() {
    let store = SqliteStore::open_in_memory().unwrap();
    seed(&store);
    let record = |target| store.record_external_with(INTENT, Some(target), |_| Ok(()));
    assert!(
        record(ExternalInvocationTarget {
            package_digest: "invalid",
            ..TARGET
        })
        .is_err()
    );
    assert!(!store.pending_external_invocation("t", 2).unwrap());
    assert!(store.read_events("s", 0, 16).unwrap().is_empty());
    assert_eq!(record(TARGET).unwrap(), InvocationAdmission::Committed);
    assert_eq!(record(TARGET).unwrap(), InvocationAdmission::Existing);
    assert!(
        record(ExternalInvocationTarget {
            package_digest: OTHER_PACKAGE,
            ..TARGET
        })
        .is_err()
    );
    assert!(
        record(ExternalInvocationTarget {
            action: "other",
            ..TARGET
        })
        .is_err()
    );
    assert!(store.record_external_invocation(INTENT).is_err());
    let proof = format!("artifact:{INVOCATION}:{REQUEST}");
    assert!(store.record_confirmed_invocation(INTENT, &proof).is_err());
    assert!(store.record_unpublished_invocation(INTENT).is_err());
    assert!(
        store
            .record_confirmed_targeted_invocation(INTENT, TARGET, "worker.receipt")
            .is_err()
    );
    assert!(store.pending_external_invocation("t", 2).unwrap());
    assert_eq!(
        store
            .record_confirmed_targeted_invocation(INTENT, TARGET, &proof)
            .unwrap(),
        InvocationAdmission::Committed,
    );
    assert_eq!(
        store
            .confirmed_targeted_external_result(INTENT, TARGET)
            .unwrap()
            .as_deref(),
        Some(proof.as_str()),
    );
    assert!(store.confirmed_external_result(INTENT).is_err());
}

#[test]
fn restart_discovers_only_exactly_pinned_outcome_unknown_and_never_resends_it() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("test.sqlite");
    let store = SqliteStore::open(&path).unwrap();
    seed(&store);
    assert_eq!(
        store
            .record_external_with(INTENT, Some(TARGET), |_| Ok(()))
            .unwrap(),
        InvocationAdmission::Committed,
    );
    drop(store);

    let store = SqliteStore::open(&path).unwrap();
    store.restore_turn_queue().unwrap();
    assert_eq!(store.load_turn("t").unwrap().unwrap().state, "Reconcile");
    assert!(
        store
            .reconcilable_external_invocations(INTENT.kind, INTENT.plugin_id, INTENT.plugin_version)
            .unwrap()
            .is_empty()
    );
    let scan = |target| {
        store
            .reconcilable_targeted_external_invocations(
                INTENT.kind,
                INTENT.plugin_id,
                INTENT.plugin_version,
                target,
            )
            .unwrap()
    };
    let other = ExternalInvocationTarget {
        package_digest: OTHER_PACKAGE,
        ..TARGET
    };
    assert!(scan(other).is_empty());
    let mut candidate = scan(TARGET).pop().unwrap();
    assert_eq!(candidate.idempotency_key, INTENT.idempotency_key);
    let change = TurnWrite {
        turn_id: "t",
        session_id: "s",
        before: TurnVersion {
            state: "Reconcile",
            version: candidate.state_version,
        },
        after: TurnVersion {
            state: "Failed",
            version: candidate.state_version + 1,
        },
    };
    let proof = format!("artifact:{INVOCATION}:{REQUEST}");
    assert!(
        store
            .commit_reconciled_external_invocation(change, None, &candidate, &proof)
            .is_err()
    );
    assert!(
        store
            .commit_reconciled_targeted_invocation(change, None, &candidate, other, &proof)
            .is_err()
    );
    assert!(
        store
            .commit_reconciled_targeted_invocation(change, None, &candidate, TARGET, "UNKNOWN")
            .is_err()
    );
    assert!(
        store
            .record_targeted_unpublished_invocation(INTENT, TARGET)
            .is_err()
    );
    assert_eq!(
        store
            .record_external_with(INTENT, Some(TARGET), |_| Ok(()))
            .unwrap(),
        InvocationAdmission::Existing
    );
    candidate.idempotency_key = "other".into();
    assert!(
        store
            .commit_reconciled_targeted_invocation(change, None, &candidate, TARGET, &proof)
            .is_err()
    );
    assert_eq!(store.load_turn("t").unwrap().unwrap().state, "Reconcile");
    candidate.idempotency_key = INTENT.idempotency_key.into();
    store
        .commit_reconciled_targeted_invocation(change, None, &candidate, TARGET, &proof)
        .unwrap();
    assert!(scan(TARGET).is_empty());
    assert_eq!(store.load_turn("t").unwrap().unwrap().state, "Failed");
}

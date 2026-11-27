//! 验证派发前记账与结果提交的事务边界。

use super::*;

#[test]
fn dispatch_transaction_flushes_intent_without_changing_other_writes() {
    let store = SqliteStore::open_in_memory().unwrap();
    let sync_level = |connection: &rusqlite::Connection| {
        connection.pragma_query_value(None, "synchronous", |row| row.get::<_, i64>(0))
    };
    let original = store
        .with_connection(|connection| Ok(sync_level(connection)?))
        .unwrap();
    assert_eq!(original, 1);
    let committed = store
        .with_durable_transaction(|transaction| Ok(sync_level(transaction)?))
        .unwrap();
    assert_eq!(committed, 2);
    let error = store
        .with_durable_transaction::<()>(|transaction| {
            assert_eq!(sync_level(transaction)?, 2);
            Err(StorageError::TurnConflict)
        })
        .unwrap_err();
    assert!(matches!(error, StorageError::TurnConflict));
    assert_eq!(
        store
            .with_connection(|connection| Ok(sync_level(connection)?))
            .unwrap(),
        original
    );
}

#[test]
fn only_a_new_intent_allows_dispatch_and_only_a_bound_result_releases_it() {
    let store = SqliteStore::open_in_memory().unwrap();
    let now = "2026-11-22T00:00:00Z";
    store
        .create_workspace("w", "user", "resources/storage", "p", now)
        .unwrap();
    store.create_session("s", "w", "c", now, now).unwrap();
    store
        .create_branch("b", "s", None, "genesis", "c", "{}", now)
        .unwrap();
    store
        .create_turn("t", "s", "b", "input", "c", "{}", "{}", "{}", now)
        .unwrap();
    store
        .with_connection(|connection| {
            connection.execute(
                "UPDATE turns SET state = 'Running', state_version = 2, budget_snapshot_json = ?1
                 WHERE turn_id = 't'",
                [r#"{"budget":{"used_steps":1,"used_tool_calls":0,"max_steps":10,"max_tool_calls":4},
                    "usage":{"input_tokens":17},"timing":{"absolute_deadline":"stable"},
                    "max_tokens":100,"max_cost_micros":7,"awaiting_usage":false}"#],
            )?;
            Ok(())
        })
        .unwrap();
    let digest = "a".repeat(64);
    let intent = ExternalInvocationIntent {
        invocation_id: "call",
        turn_id: "t",
        session_id: "s",
        turn_state_version: 2,
        kind: ExternalInvocationKind::Tool,
        plugin_id: "example.text",
        plugin_version: "1.0.0",
        idempotency_key: "operation-key",
        request_digest: &digest,
        budget_snapshot_json: r#"{"used_steps":2,"used_tool_calls":1,"max_steps":100,"max_tool_calls":32}"#,
    };
    let wrong = ExternalInvocationIntent {
        turn_state_version: 3,
        ..intent
    };
    assert!(matches!(
        store.record_external_invocation(wrong),
        Err(StorageError::TurnConflict)
    ));
    assert_eq!(
        store.record_external_invocation(intent).unwrap(),
        InvocationAdmission::Committed
    );
    let waiting = TurnWrite {
        turn_id: "t",
        session_id: "s",
        before: TurnVersion {
            state: "Running",
            version: 2,
        },
        after: TurnVersion {
            state: "WaitingApproval",
            version: 3,
        },
    };
    assert!(matches!(
        store.commit_runtime_turn_state(waiting, None),
        Err(StorageError::TurnConflict)
    ));
    store
        .with_connection(|connection| {
            let budget: String = connection.query_row(
                "SELECT budget_snapshot_json FROM turns WHERE turn_id = 't'",
                [],
                |row| row.get(0),
            )?;
            let budget: serde_json::Value = serde_json::from_str(&budget).unwrap();
            assert_eq!(budget["budget"]["used_steps"], 2);
            assert_eq!(budget["budget"]["used_tool_calls"], 1);
            assert_eq!(budget["budget"]["max_steps"], 10);
            assert_eq!(budget["budget"]["max_tool_calls"], 4);
            assert_eq!(budget["usage"]["input_tokens"], 17);
            assert_eq!(budget["timing"]["absolute_deadline"], "stable");
            assert_eq!(budget["max_tokens"], 100);
            assert_eq!(budget["max_cost_micros"], 7);
            assert_eq!(budget["awaiting_usage"], false);
            connection.execute_batch(
                "CREATE TRIGGER fail_invocation_result BEFORE INSERT ON events
             WHEN NEW.event_type = 'InvocationCompleted'
             BEGIN SELECT RAISE(ABORT, 'injected failure'); END;",
            )?;
            Ok(())
        })
        .unwrap();
    assert_eq!(
        store.record_external_invocation(intent).unwrap(),
        InvocationAdmission::Existing
    );
    let conflicting = ExternalInvocationIntent {
        plugin_version: "2.0.0",
        ..intent
    };
    assert!(store.record_external_invocation(conflicting).is_err());
    let second = ExternalInvocationIntent {
        invocation_id: "second",
        idempotency_key: "second",
        budget_snapshot_json: r#"{"used_steps":3,"used_tool_calls":2,"max_steps":100,"max_tool_calls":32}"#,
        ..intent
    };
    assert!(matches!(
        store.record_external_invocation(second),
        Err(StorageError::TurnConflict)
    ));
    assert!(
        store
            .record_confirmed_invocation(wrong, "result:1")
            .is_err()
    );
    assert!(
        store
            .record_confirmed_invocation(intent, "result:1")
            .is_err()
    );
    assert!(matches!(
        store.record_external_invocation(second),
        Err(StorageError::TurnConflict)
    ));
    store
        .with_connection(|connection| {
            connection.execute_batch("DROP TRIGGER fail_invocation_result")?;
            Ok(())
        })
        .unwrap();
    assert_eq!(
        store
            .record_confirmed_invocation(intent, "result:1")
            .unwrap(),
        InvocationAdmission::Committed
    );
    assert_eq!(
        store
            .record_confirmed_invocation(intent, "result:1")
            .unwrap(),
        InvocationAdmission::Existing
    );
    assert!(
        store
            .record_confirmed_invocation(intent, "result:2")
            .is_err()
    );
    assert_eq!(
        store.record_external_invocation(second).unwrap(),
        InvocationAdmission::Committed
    );
    let facts = store.read_events("s", 0, 20).unwrap();
    assert_eq!(
        facts
            .iter()
            .map(|fact| fact.event_type.as_str())
            .collect::<Vec<_>>(),
        [
            "InvocationStarted",
            "InvocationCompleted",
            "InvocationStarted"
        ]
    );
}

#[test]
fn live_ambiguous_dispatch_records_reconcile_without_releasing_the_slot() {
    let store = SqliteStore::open_in_memory().unwrap();
    let now = "2026-11-22T00:00:00Z";
    store
        .create_workspace("w", "user", "resources/storage", "p", now)
        .unwrap();
    store.create_session("s", "w", "c", now, now).unwrap();
    store
        .create_branch("b", "s", None, "genesis", "c", "{}", now)
        .unwrap();
    store
        .create_turn("t", "s", "b", "input", "c", "{}", "{}", "{}", now)
        .unwrap();
    store
        .with_connection(|connection| {
            connection.execute(
                "UPDATE turns SET state = 'Running', state_version = 2 WHERE turn_id = 't'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    let intent = ExternalInvocationIntent {
        invocation_id: "call",
        turn_id: "t",
        session_id: "s",
        turn_state_version: 2,
        kind: ExternalInvocationKind::Tool,
        plugin_id: "example.artifact",
        plugin_version: "1.0.0",
        idempotency_key: "operation-key",
        request_digest: &"a".repeat(64),
        budget_snapshot_json: r#"{"used_steps":1}"#,
    };
    assert_eq!(
        store.record_external_invocation(intent).unwrap(),
        InvocationAdmission::Committed
    );
    let running = TurnVersion {
        state: "Running",
        version: 2,
    };
    let reconcile = TurnVersion {
        state: "Reconcile",
        version: 3,
    };
    let transition = TurnWrite {
        turn_id: "t",
        session_id: "s",
        before: running,
        after: reconcile,
    };
    store.with_connection(|connection| {
        connection.execute_batch(
            "CREATE TRIGGER fail_reconcile BEFORE INSERT ON events
             WHEN NEW.event_type = 'TurnNeedsReconciliation' BEGIN SELECT RAISE(ABORT, 'test'); END;",
        )?;
        Ok(())
    }).unwrap();
    assert!(store.commit_invocation_reconcile(transition).is_err());
    assert_eq!(store.load_turn("t").unwrap().unwrap().state, "Running");
    assert_eq!(store.read_events("s", 0, 16).unwrap().len(), 1);
    store
        .with_connection(|connection| {
            connection.execute_batch("DROP TRIGGER fail_reconcile")?;
            Ok(())
        })
        .unwrap();
    store.commit_invocation_reconcile(transition).unwrap();
    assert_eq!(store.load_turn("t").unwrap().unwrap().state, "Reconcile");
    assert!(
        store
            .record_confirmed_invocation(intent, "unverified-late-result")
            .is_err()
    );
    store.restore_turn_queue().unwrap();
    let facts = store.read_events("s", 0, 16).unwrap();
    assert_eq!(
        facts
            .iter()
            .map(|fact| fact.event_type.as_str())
            .collect::<Vec<_>>(),
        [
            "InvocationStarted",
            "InvocationOutcomeUnknown",
            "TurnNeedsReconciliation"
        ]
    );
    assert!(
        store
            .reconcilable_external_invocations(
                ExternalInvocationKind::Tool,
                "example.artifact",
                "2.0.0"
            )
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .reconcilable_external_invocations(
                ExternalInvocationKind::Provider,
                "example.artifact",
                "1.0.0"
            )
            .unwrap()
            .is_empty()
    );
    let mut candidates = store
        .reconcilable_external_invocations(
            ExternalInvocationKind::Tool,
            "example.artifact",
            "1.0.0",
        )
        .unwrap();
    assert_eq!(candidates.len(), 1);
    let mut candidate = candidates.pop().unwrap();
    let confirmed_digest = std::mem::replace(&mut candidate.request_digest, "b".repeat(64));
    let finish = TurnWrite {
        before: reconcile,
        after: TurnVersion {
            state: "Failed",
            version: 4,
        },
        ..transition
    };
    candidate.kind = ExternalInvocationKind::Executor;
    assert!(
        store
            .commit_reconciled_external_invocation(finish, None, &candidate, "verified")
            .is_err()
    );
    candidate.kind = ExternalInvocationKind::Tool;
    candidate.plugin_version = "2.0.0".into();
    assert!(
        store
            .commit_reconciled_external_invocation(finish, None, &candidate, "verified")
            .is_err()
    );
    candidate.plugin_version = "1.0.0".into();
    assert!(
        store
            .commit_reconciled_external_invocation(finish, None, &candidate, "verified")
            .is_err()
    );
    assert_eq!(store.load_turn("t").unwrap().unwrap().state, "Reconcile");
    candidate.request_digest = confirmed_digest;
    store
        .commit_reconciled_external_invocation(finish, None, &candidate, "verified")
        .unwrap();
    assert_eq!(store.load_turn("t").unwrap().unwrap().state, "Failed");
    assert_eq!(
        store.confirmed_external_result(intent).unwrap().as_deref(),
        Some("verified")
    );
}

//! 恢复时将已发起且无法确认的副作用与 Turn 对账状态一起提交。

use super::*;
use core_contracts::{
    TurnContextReadError, TurnContextReader, TurnDispatchRequest, TurnProviderVerificationError,
    TurnProviderVerifier,
};

fn fixture() -> SqliteStore {
    let store = SqliteStore::open_in_memory().unwrap();
    let now = "2026-11-22T00:00:00Z";
    store
        .create_workspace("w", "local-user", "resources/storage", "p", now)
        .unwrap();
    store.create_session("s", "w", "c", now, now).unwrap();
    store
        .create_branch("b", "s", None, "genesis", "c", "{}", now)
        .unwrap();
    store
        .create_turn("t", "s", "b", "input", "c", "{}", "{}", "{}", now)
        .unwrap();
    store.with_connection(|connection| {
        connection.execute_batch(
            "UPDATE turns SET state = 'Running', state_version = 2 WHERE turn_id = 't';
             INSERT INTO invocations(invocation_id, turn_id, kind, plugin_id, plugin_version,
                request_digest, phase, side_effect_state)
             VALUES ('pending', 't', 'Tool', 'plugin', '1.0.0', 'digest', 'Started', 'IntentRecorded'),
                    ('done', 't', 'Tool', 'plugin', '1.0.0', 'digest', 'Completed', 'Completed'),
                    ('read', 't', 'Tool', 'plugin', '1.0.0', 'digest', 'Started', 'None');",
        )?;
        Ok(())
    }).unwrap();
    store
}

fn side_effect(store: &SqliteStore, id: &str) -> String {
    store
        .with_connection(|connection| {
            Ok(connection.query_row(
                "SELECT side_effect_state FROM invocations WHERE invocation_id = ?1",
                [id],
                |row| row.get(0),
            )?)
        })
        .unwrap()
}

#[test]
fn text_provider_observation_preserves_the_turn_cancellation_and_closes_on_restart() {
    let store = fixture();
    store.with_connection(|connection| {
        connection.execute("DELETE FROM invocations", [])?;
        connection.execute_batch(
            "CREATE TRIGGER reject_model_fact BEFORE INSERT ON events
             WHEN NEW.event_type = 'ProviderCallStarted' BEGIN SELECT RAISE(ABORT, 'injected'); END;",
        )?;
        Ok(())
    }).unwrap();
    let start = || {
        store.record_text_provider_start(ProviderCallStart {
            invocation_id: "model-2",
            session_id: "s",
            turn_id: "t",
            turn_version: 2,
            owner_id: "local-user",
            workspace_id: "w",
            plugin_id: "agent.model",
            plugin_version: "1",
            config_digest: &"b".repeat(64),
            request_digest: &"a".repeat(64),
            budget_snapshot: r#"{"used_steps":1}"#,
        })
    };
    assert!(start().is_err());
    store
        .with_connection(|connection| {
            let count: i64 =
                connection.query_row("SELECT count(*) FROM invocations", [], |row| row.get(0))?;
            assert_eq!(count, 0);
            connection.execute_batch("DROP TRIGGER reject_model_fact")?;
            Ok(())
        })
        .unwrap();
    start().unwrap();
    store
        .commit_turn_control(
            &TurnControl {
                turn_id: "t",
                request_id: "cancel-r",
                idempotency_key: "cancel-k",
                command: "cancel",
                reason: Some("test"),
                expected_version: 2,
            },
            TurnWrite {
                turn_id: "t",
                session_id: "s",
                before: TurnVersion {
                    state: "Running",
                    version: 2,
                },
                after: TurnVersion {
                    state: "Cancelled",
                    version: 3,
                },
            },
            None,
        )
        .unwrap();
    store.restore_turn_queue().unwrap();
    store.restore_turn_queue().unwrap();
    assert_eq!(store.load_turn("t").unwrap().unwrap().state, "Cancelled");
    assert_eq!(side_effect(&store, "model-2"), "None");
    let events = store.read_events("s", 0, 32).unwrap();
    let finished = events
        .iter()
        .filter(|event| event.event_type == "ProviderCallFinished")
        .collect::<Vec<_>>();
    assert_eq!(finished.len(), 1);
    assert!(
        finished[0]
            .payload_json
            .as_ref()
            .unwrap()
            .contains(r#""phase":"Cancelled""#)
    );
}

#[test]
fn provider_pin_load_requires_the_current_turn_and_session() {
    let store = fixture();
    let read = |session_id, expected_state_version| {
        store.read_dispatch_binding(TurnDispatchRequest {
            turn_id: "t",
            session_id,
            expected_state_version,
        })
    };
    store
        .with_connection(|db| {
            db.execute("DELETE FROM invocations", [])?;
            Ok(())
        })
        .unwrap();
    assert!(read("s", 2).unwrap().is_none());
    assert!(matches!(
        read("elsewhere", 2),
        Err(TurnContextReadError::NotActive)
    ));
    let digest = "b".repeat(64);
    store
        .record_text_provider_start(ProviderCallStart {
            invocation_id: "text-pinned",
            session_id: "s",
            turn_id: "t",
            turn_version: 2,
            owner_id: "local-user",
            workspace_id: "w",
            plugin_id: "worker.text",
            plugin_version: "1.0.0",
            config_digest: &digest,
            request_digest: &"a".repeat(64),
            budget_snapshot: "{}",
        })
        .unwrap();
    store
        .record_text_provider_finish("text-pinned", "s", "t", ProviderCallResult::Completed)
        .unwrap();
    let registered = read("s", 2).unwrap().unwrap();
    assert_eq!(registered.plugin_id, "worker.text");
    assert_eq!(registered.plugin_version, "1.0.0");
    assert_eq!(registered.config_digest, digest);
    store
        .with_connection(|db| {
            db.execute(
                "UPDATE turns SET state='WaitingApproval', state_version=3 WHERE turn_id='t'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    assert_eq!(read("s", 3).unwrap(), Some(registered));
    assert!(matches!(read("s", 2), Err(TurnContextReadError::NotActive)));
    store
        .with_connection(|db| {
            db.execute(
                "UPDATE turns SET state='Suspended', state_version=4 WHERE turn_id='t'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    assert_eq!(read("s", 4).unwrap().unwrap().config_digest, digest);
}

#[test]
fn provider_guard_pins_legacy_binding_only_for_the_exact_active_scope() {
    let store = fixture();
    let valid_scope = ProviderTurnScope {
        turn_id: "t",
        session_id: "s",
        turn_version: 2,
        owner_id: "local-user",
        workspace_id: "w",
    };
    let binding = ProviderConfigBinding {
        plugin_id: "worker.text",
        plugin_version: "1.0.0",
        config_digest: &"a".repeat(64),
    };
    let wrong_owner = ProviderTurnScope {
        owner_id: "different-owner",
        ..valid_scope
    };
    assert!(matches!(
        store.verify_provider_binding(&wrong_owner, Some(binding), true),
        Err(TurnProviderVerificationError::Conflict)
    ));
    assert!(
        store
            .load_turn_provider_config("t", "s", 2)
            .unwrap()
            .is_none()
    );
    store
        .verify_provider_binding(&valid_scope, Some(binding), true)
        .unwrap();
    store
        .verify_provider_binding(&valid_scope, Some(binding), true)
        .unwrap();
    let different = ProviderConfigBinding {
        plugin_version: "1.0.1",
        ..binding
    };
    assert!(matches!(
        store.verify_provider_binding(&valid_scope, Some(different), true),
        Err(TurnProviderVerificationError::Conflict)
    ));
    let stored = store
        .load_turn_provider_config("t", "s", 2)
        .unwrap()
        .unwrap();
    assert_eq!(stored.plugin_version, binding.plugin_version);
    assert_eq!(stored.config_digest, binding.config_digest);
}

#[test]
fn text_provider_cannot_switch_configuration_after_first_dispatch() {
    let store = fixture();
    store
        .with_connection(|connection| {
            connection.execute("DELETE FROM invocations", [])?;
            Ok(())
        })
        .unwrap();
    let start = |id, plugin_version, config: &str| {
        store.record_text_provider_start(ProviderCallStart {
            invocation_id: id,
            session_id: "s",
            turn_id: "t",
            turn_version: 2,
            owner_id: "local-user",
            workspace_id: "w",
            plugin_id: "agent.model",
            plugin_version,
            config_digest: config,
            request_digest: &"c".repeat(64),
            budget_snapshot: r#"{"used_steps":1}"#,
        })
    };
    start("model-1", "1", &"a".repeat(64)).unwrap();
    store
        .record_text_provider_finish("model-1", "s", "t", ProviderCallResult::Completed)
        .unwrap();
    assert!(matches!(
        start("model-2", "2", &"a".repeat(64)),
        Err(StorageError::TurnConflict)
    ));
    assert!(matches!(
        start("model-2", "1", &"b".repeat(64)),
        Err(StorageError::TurnConflict)
    ));
}

#[test]
fn text_provider_retry_closes_a_failed_completion_without_restarting() {
    let store = fixture();
    store
        .with_connection(|connection| {
            connection.execute("DELETE FROM invocations", [])?;
            Ok(())
        })
        .unwrap();
    store
        .record_text_provider_start(ProviderCallStart {
            invocation_id: "model-1",
            session_id: "s",
            turn_id: "t",
            turn_version: 2,
            owner_id: "local-user",
            workspace_id: "w",
            plugin_id: "agent.model",
            plugin_version: "1",
            config_digest: &"b".repeat(64),
            request_digest: &"c".repeat(64),
            budget_snapshot: r#"{"used_steps":1}"#,
        })
        .unwrap();
    let failure_trigger = "CREATE TRIGGER reject_model_result BEFORE INSERT ON events
        WHEN NEW.event_type = 'ProviderCallFinished' BEGIN SELECT RAISE(ABORT, 'injected'); END;";
    store
        .with_connection(|connection| {
            connection.execute_batch(failure_trigger)?;
            Ok(())
        })
        .unwrap();
    assert!(
        store
            .record_text_provider_finish("model-1", "s", "t", ProviderCallResult::Completed)
            .is_err()
    );
    store
        .commit_runtime_turn_state(
            TurnWrite {
                turn_id: "t",
                session_id: "s",
                before: TurnVersion {
                    state: "Running",
                    version: 2,
                },
                after: TurnVersion {
                    state: "Failed",
                    version: 3,
                },
            },
            None,
        )
        .unwrap();
    let resume = || {
        store.commit_turn_control(
            &TurnControl {
                turn_id: "t",
                request_id: "resume-r",
                idempotency_key: "resume-k",
                command: "resume",
                reason: None,
                expected_version: 3,
            },
            TurnWrite {
                turn_id: "t",
                session_id: "s",
                before: TurnVersion {
                    state: "Failed",
                    version: 3,
                },
                after: TurnVersion {
                    state: "Running",
                    version: 4,
                },
            },
            None,
        )
    };
    assert!(resume().is_err());
    assert_eq!(store.load_turn("t").unwrap().unwrap().state, "Failed");
    store
        .with_connection(|connection| {
            connection.execute_batch("DROP TRIGGER reject_model_result")?;
            Ok(())
        })
        .unwrap();
    resume().unwrap();
    let events = store.read_events("s", 0, 32).unwrap();
    assert!(
        events
            .iter()
            .any(|event| event.event_type == "ProviderCallFinished")
    );
    assert_eq!(store.load_turn("t").unwrap().unwrap().state, "Running");
}

#[test]
fn restart_marks_unconfirmed_side_effect_and_emits_its_fact_once() {
    let store = fixture();
    store.validate_turn_queue().unwrap();
    assert_eq!(side_effect(&store, "pending"), "IntentRecorded");
    assert!(store.read_events("s", 0, 16).unwrap().is_empty());
    store.restore_turn_queue().unwrap();
    store.restore_turn_queue().unwrap();
    assert_eq!(side_effect(&store, "pending"), "OutcomeUnknown");
    assert_eq!(side_effect(&store, "done"), "Completed");
    assert_eq!(side_effect(&store, "read"), "None");
    assert_eq!(store.load_turn("t").unwrap().unwrap().state, "Reconcile");
    let events = store.read_events("s", 0, 16).unwrap();
    assert_eq!(
        events
            .iter()
            .map(|event| event.event_type.as_str())
            .collect::<Vec<_>>(),
        ["InvocationOutcomeUnknown", "TurnNeedsReconciliation"]
    );
    assert_eq!(events[0].turn_id.as_deref(), Some("t"));
}

#[test]
fn failed_recovery_fact_rolls_back_the_invocation_and_turn() {
    let store = fixture();
    store
        .with_connection(|connection| {
            connection.execute_batch(
                "CREATE TRIGGER fail_outcome_fact BEFORE INSERT ON events
             WHEN NEW.event_type = 'InvocationOutcomeUnknown'
             BEGIN SELECT RAISE(ABORT, 'injected failure'); END;",
            )?;
            Ok(())
        })
        .unwrap();
    assert!(store.restore_turn_queue().is_err());
    assert_eq!(side_effect(&store, "pending"), "IntentRecorded");
    assert_eq!(store.load_turn("t").unwrap().unwrap().state, "Running");
    assert!(store.read_events("s", 0, 16).unwrap().is_empty());
}

#[test]
fn archived_session_with_active_turn_is_rejected_by_the_read_only_plan() {
    let store = fixture();
    store
        .with_connection(|connection| {
            connection.execute(
                "UPDATE sessions SET state = 'Archived' WHERE session_id = 's'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    assert!(matches!(
        store.validate_turn_queue(),
        Err(StorageError::Recovery(_))
    ));
    assert!(matches!(
        store.restore_turn_queue(),
        Err(StorageError::Recovery(_))
    ));
    assert_eq!(side_effect(&store, "pending"), "IntentRecorded");
    assert!(store.read_events("s", 0, 16).unwrap().is_empty());
}

//! 验证队列位置和完成事实的持久绑定。

use crate::storage::{MessageTurnAdmission, SqliteStore, TurnVersion, TurnWrite};
use agent_runtime_contracts::{TurnContextReadError, TurnContextReader, TurnContextRequest};
use codeagent_plugin_configuration_and_feature_flags::ProfileExt as _;

const NOW: &str = "2026-11-22T00:00:00Z";

fn add_turn(store: &SqliteStore, turn: &str, branch: &str, input: &str, state: TurnVersion<'_>) {
    let message = format!("{turn}-input");
    store
        .admit_local_turn(
            MessageTurnAdmission {
                turn_id: turn,
                session_id: "session",
                branch_id: branch,
                input_message_id: &message,
                config_snapshot_id: "default",
                plugin_versions_json: "{}",
                secret_reference_versions_json: "{}",
                budget_snapshot_json: "{}",
                queue_entry_id: &format!("queue-{turn}"),
                request_id: &format!("request-{turn}"),
                idempotency_key: turn,
                input_reference: &message,
                role: "user",
                content_json: Some(input),
                content_digest: "digest",
                now: NOW,
            },
            state,
            "[]",
            None,
        )
        .expect("admission succeeds");
}

fn conversation_store() -> SqliteStore {
    let store = SqliteStore::open_in_memory().unwrap();
    store
        .create_workspace("workspace", "user", ".", "local", NOW)
        .unwrap();
    store
        .create_session(
            "session",
            "workspace",
            "default",
            "2027-02-20T00:00:00Z",
            NOW,
        )
        .unwrap();
    store
        .create_branch("branch", "session", None, "root", "default", "{}", NOW)
        .unwrap();
    let running = TurnVersion {
        state: "Running",
        version: 2,
    };
    let queued = TurnVersion {
        state: "Admitted",
        version: 1,
    };
    add_turn(&store, "previous", "branch", "第一问", running);
    add_turn(&store, "current", "branch", "接着", queued);
    store
        .commit_turn_completion(
            TurnWrite {
                turn_id: "previous",
                session_id: "session",
                before: running,
                after: TurnVersion {
                    state: "Completed",
                    version: 4,
                },
            },
            Some(TurnWrite {
                turn_id: "current",
                session_id: "session",
                before: queued,
                after: running,
            }),
            Some(r#""原答复\n下一行""#),
        )
        .unwrap();
    store
}

#[test]
fn completed_reply_uses_versioned_event_output_and_legacy_queue_position() {
    let store = conversation_store();
    store
        .create_message(
            "different-output",
            "session",
            "branch",
            Some("previous"),
            "assistant",
            Some(r#""不是最终输出""#),
            "digest",
            "2026-11-23T00:00:00Z",
        )
        .unwrap();
    store
        .with_connection(|connection| {
            connection.execute("DELETE FROM turn_admission_receipts", [])?;
            Ok(())
        })
        .unwrap();
    let conversation = store
        .load_turn_conversation("current", 100)
        .unwrap()
        .unwrap();
    assert_eq!(conversation.execution.input, "接着");
    assert_eq!(conversation.history, [["第一问", "原答复\n下一行"]]);

    store
        .with_connection(|connection| {
            connection.execute(
                "UPDATE messages SET content_json = ' ' WHERE message_id = 'current-input'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    let blank = store
        .load_turn_conversation("current", 100)
        .unwrap()
        .unwrap();
    assert_eq!(blank.execution.input, " ");
    assert!(blank.history.is_empty(), "历史不能使空白的当前输入通过内核");
}

#[test]
fn unknown_completion_event_version_cannot_supply_model_history() {
    let store = conversation_store();
    store
        .with_connection(|connection| {
            connection.execute(
                "UPDATE events SET event_version = 2 WHERE event_id = 'previous:state:4'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    let conversation = store
        .load_turn_conversation("current", 100)
        .unwrap()
        .unwrap();
    assert_eq!(conversation.execution.input, "接着");
    assert!(conversation.history.is_empty());
}

#[test]
fn scoped_context_checks_binding_and_preserves_history_byte_budget() {
    let store = conversation_store();
    let turn = "current".into();
    let session = "session".into();
    let owner = "user".into();
    let workspace = "workspace".into();
    let request = TurnContextRequest {
        turn_id: &turn,
        session_id: Some(&session),
        subject_id: &owner,
        workspace_id: Some(&workspace),
        expected_state_version: Some(2),
        max_context_bytes: 100,
    };
    let complete = store.read_context(request).unwrap().unwrap();
    assert_eq!(complete.input, "接着");
    assert_eq!(complete.history, [["第一问", "原答复\n下一行"]]);
    let bounded = store
        .read_context(TurnContextRequest {
            max_context_bytes: 7,
            ..request
        })
        .unwrap()
        .unwrap();
    assert!(bounded.history.is_empty());
    for request in [
        TurnContextRequest {
            session_id: None,
            ..request
        },
        TurnContextRequest {
            subject_id: &"other-owner".into(),
            ..request
        },
        TurnContextRequest {
            workspace_id: Some(&"other-workspace".into()),
            ..request
        },
    ] {
        assert!(matches!(
            store.read_context(request),
            Err(TurnContextReadError::ContextMismatch)
        ));
    }
    assert!(matches!(
        store.read_context(TurnContextRequest {
            expected_state_version: Some(1),
            ..request
        }),
        Err(TurnContextReadError::NotActive)
    ));
    assert!(
        store
            .read_context(TurnContextRequest {
                turn_id: &"missing".into(),
                ..request
            })
            .unwrap()
            .is_none()
    );
}

#[test]
fn context_keeps_the_exact_profile_binding_and_rejects_missing_snapshots() {
    let store = conversation_store();
    let turn = "current".into();
    let session = "session".into();
    let owner = "user".into();
    let request = TurnContextRequest {
        turn_id: &turn,
        session_id: Some(&session),
        subject_id: &owner,
        workspace_id: None,
        expected_state_version: Some(2),
        max_context_bytes: 100,
    };
    let initial = store.read_context(request).unwrap().unwrap();
    assert!(initial.effective_profile_json.is_none());

    let profile =
        codeagent_plugin_configuration_and_feature_flags::Profile::from_yaml("test", "{}").unwrap();
    let persisted = store
        .commit_profile_snapshot(crate::storage::ProfileSnapshotWrite {
            operation: crate::storage::ProfileSnapshotOperation::Initialize,
            expected_revision: 0,
            profile: &profile,
            source_digest: &"a".repeat(64),
            command_digest: &"b".repeat(64),
            request_id: "startup",
            idempotency_key: "profile",
            subject_id: "local-service",
            device_id: None,
            fields: &[],
        })
        .unwrap()
        .snapshot;
    store
        .with_connection(|connection| {
            connection.execute(
                "UPDATE turns SET config_snapshot_id = ?1 WHERE turn_id = 'current'",
                [&persisted.snapshot_id],
            )?;
            Ok(())
        })
        .unwrap();
    let pinned = store.read_context(request).unwrap().unwrap();
    assert_eq!(
        pinned.effective_profile_json,
        Some(persisted.effective_json)
    );

    let missing = store.with_connection(|connection| {
        connection.execute(
            "UPDATE turns SET config_snapshot_id = 'profile:missing' WHERE turn_id = 'current'",
            [],
        )?;
        Ok(())
    });
    missing.unwrap();
    assert!(matches!(
        store.read_context(request),
        Err(TurnContextReadError::Backend(_))
    ));
}

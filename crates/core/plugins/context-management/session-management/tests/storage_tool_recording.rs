//! Durable tool recording on the real SQLite store: admission, result pairing,
//! idempotent replay and conflict rejection.
use codeagent_plugin_session_management::storage::{
    MessageTurnAdmission, SqliteStore, TurnVersion,
};
use codeagent_plugin_session_management::tool_recording::*;

const AT: &str = "2026-12-02T00:00:00Z";

fn store_with_running_turn() -> SqliteStore {
    let store = SqliteStore::open_in_memory().unwrap();
    store.create_workspace("w", "owner", ".", "p", AT).unwrap();
    store
        .create_session("s", "w", "c", "2028-01-01T00:00:00Z", AT)
        .unwrap();
    store
        .create_branch("b", "s", None, "genesis", "c", "{}", AT)
        .unwrap();
    store
        .admit_local_turn(
            MessageTurnAdmission {
                turn_id: "t",
                session_id: "s",
                branch_id: "b",
                input_message_id: "t-input",
                config_snapshot_id: "c",
                plugin_versions_json: "{}",
                secret_reference_versions_json: "{}",
                budget_snapshot_json: "{}",
                queue_entry_id: "queue-t",
                request_id: "t",
                idempotency_key: "t",
                input_reference: "t-input",
                role: "user",
                content_json: Some("input"),
                content_digest: "input",
                now: AT,
            },
            TurnVersion {
                state: "Running",
                version: 2,
            },
            "{}",
            None,
        )
        .unwrap();
    store
}

fn call(slot: u64, arguments: serde_json::Value) -> ToolCallRecord {
    ToolCallRecord {
        position: ToolRecordPosition {
            owner_id: "owner".into(),
            workspace_id: "w".into(),
            session_id: "s".into(),
            turn_id: "t".into(),
            slot,
        },
        turn_version: 2,
        agent_id: "agent".into(),
        call_id: "call-1".into(),
        tool_name: "recorded.tool".into(),
        arguments,
    }
}

fn result(execution: RecordedToolExecution) -> ToolResultRecord {
    ToolResultRecord {
        execution,
        effective_arguments: None,
        outcome: RecordedToolOutcome::Completed {
            content: "done".into(),
            structured: None,
            truncated: false,
            is_error: false,
        },
    }
}

#[test]
fn first_admission_is_new_and_replay_returns_the_same_entry() {
    let store = store_with_running_turn();
    let call = call(1, serde_json::json!({"n": 1}));
    assert_eq!(
        store.record_tool_call(&call).unwrap(),
        ToolRecordAdmission::New
    );
    match store.record_tool_call(&call).unwrap() {
        ToolRecordAdmission::Existing(entry) => {
            assert_eq!(entry.call, call);
            assert!(entry.result.is_none());
        }
        ToolRecordAdmission::New => panic!("replay must not admit a second execution"),
    }
    let stored = store.read_tool_record(&call.position).unwrap().unwrap();
    assert_eq!(stored.call, call);
    assert!(stored.result.is_none());
}

#[test]
fn a_different_call_at_the_same_position_is_rejected() {
    let store = store_with_running_turn();
    assert_eq!(
        store
            .record_tool_call(&call(1, serde_json::json!({"n": 1})))
            .unwrap(),
        ToolRecordAdmission::New
    );
    let conflict = store.record_tool_call(&call(1, serde_json::json!({"n": 2})));
    assert_eq!(conflict, Err(ToolRecordingError::Conflict));
}

#[test]
fn result_is_paired_once_and_identical_replay_is_idempotent() {
    let store = store_with_running_turn();
    let call = call(1, serde_json::json!({"n": 1}));
    store.record_tool_call(&call).unwrap();
    store
        .record_tool_result(&call, &result(RecordedToolExecution::Returned))
        .unwrap();
    store
        .record_tool_result(&call, &result(RecordedToolExecution::Returned))
        .unwrap();
    let mut different = result(RecordedToolExecution::Returned);
    different.outcome = RecordedToolOutcome::Denied {
        reason: "changed".into(),
        code: None,
    };
    assert_eq!(
        store.record_tool_result(&call, &different),
        Err(ToolRecordingError::Conflict)
    );
    let stored = store.read_tool_record(&call.position).unwrap().unwrap();
    assert_eq!(stored.result, Some(result(RecordedToolExecution::Returned)));
}

#[test]
fn result_before_admission_is_rejected() {
    let store = store_with_running_turn();
    let call = call(7, serde_json::json!({"n": 1}));
    assert_eq!(
        store.record_tool_result(&call, &result(RecordedToolExecution::Returned)),
        Err(ToolRecordingError::Conflict)
    );
}

#[test]
fn invalid_position_is_rejected_before_any_write() {
    let store = store_with_running_turn();
    let mut call = call(1, serde_json::json!({"n": 1}));
    call.position.session_id = " ".into();
    assert_eq!(
        store.record_tool_call(&call),
        Err(ToolRecordingError::Invalid)
    );
}
#[test]
fn blank_denial_reason_is_rejected_before_any_write() {
    let store = store_with_running_turn();
    let call = call(3, serde_json::json!({"n": 1}));
    store.record_tool_call(&call).unwrap();
    let mut blank = result(RecordedToolExecution::Returned);
    blank.outcome = RecordedToolOutcome::Denied {
        reason: "  ".into(),
        code: None,
    };
    assert_eq!(
        store.record_tool_result(&call, &blank),
        Err(ToolRecordingError::Invalid)
    );
    assert_eq!(
        store
            .read_tool_record(&call.position)
            .unwrap()
            .unwrap()
            .result,
        None
    );
}

#[test]
fn blank_error_code_is_rejected_before_any_write() {
    let store = store_with_running_turn();
    let call = call(4, serde_json::json!({"n": 1}));
    store.record_tool_call(&call).unwrap();
    let mut blank = result(RecordedToolExecution::Returned);
    blank.outcome = RecordedToolOutcome::Error {
        code: String::new(),
        detail: "boom".into(),
    };
    assert_eq!(
        store.record_tool_result(&call, &blank),
        Err(ToolRecordingError::Invalid)
    );
}

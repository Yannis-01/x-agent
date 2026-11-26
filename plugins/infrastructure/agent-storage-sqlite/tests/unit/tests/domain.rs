//! Workspace、Session、Turn、队列、附件和审计测试。

use super::*;

#[test]
fn message_admission_retries_an_opaque_input_reference_and_binds_the_content() {
    let store = SqliteStore::open_in_memory().unwrap();
    let now = "2026-11-22T00:00:00Z";
    store
        .create_workspace("w", "u", "/workspace", "p", now)
        .unwrap();
    store
        .create_session("s", "w", "c", "2027-02-20T00:00:00Z", now)
        .unwrap();
    store
        .create_branch("b", "s", None, "fork", "c", "{}", now)
        .unwrap();
    let submit = |content| {
        store.admit_message_turn(MessageTurnAdmission {
            turn_id: "t",
            session_id: "s",
            branch_id: "b",
            input_message_id: "m",
            config_snapshot_id: "c",
            plugin_versions_json: "{}",
            secret_reference_versions_json: "{}",
            budget_snapshot_json: "{}",
            queue_entry_id: "q",
            request_id: "r",
            idempotency_key: "key",
            input_reference: "opaque-ref",
            role: "user",
            content_json: Some(content),
            content_digest: "digest",
            now,
        })
    };
    assert_eq!(submit("original").unwrap(), AdmissionOutcome::Committed(1));
    assert_eq!(submit("original").unwrap(), AdmissionOutcome::Existing(1));
    assert!(matches!(
        submit("changed"),
        Err(StorageError::DuplicateIdempotency)
    ));
    assert_eq!(store.event_head("s").unwrap(), Some(1));
}

#[test]
fn queue_is_bounded_and_idempotent() {
    let store = SqliteStore::open_in_memory().unwrap();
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
    for i in 0..8 {
        let id = format!("q{i}");
        let key = format!("k{i}");
        assert_eq!(
            store
                .admit_queue_entry("s", &id, &id, &key, "input", "2026-11-22T00:00:00Z")
                .unwrap(),
            i + 1
        );
    }
    assert!(matches!(
        store.admit_queue_entry("s", "q9", "q9", "k9", "input", "2026-11-22T00:00:00Z"),
        Err(StorageError::QueueFull)
    ));
    assert_eq!(
        store
            .admit_queue_entry(
                "s",
                "duplicate",
                "q0",
                "k0",
                "input",
                "2026-11-22T00:00:00Z"
            )
            .unwrap(),
        1
    );
    assert!(matches!(
        store.admit_queue_entry(
            "s",
            "different-entry",
            "different-request",
            "k0",
            "different-input",
            "2026-11-22T00:00:00Z"
        ),
        Err(StorageError::Conflict(_))
    ));
}

#[test]
fn turn_and_queue_admission_commit_atomically() {
    let store = SqliteStore::open_in_memory().unwrap();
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
    for i in 0..QUEUE_LIMIT {
        let id = format!("q{i}");
        store
            .admit_queue_entry(
                "s",
                &id,
                &id,
                &format!("key-{i}"),
                "input",
                "2026-11-22T00:00:00Z",
            )
            .unwrap();
    }
    let result = store.create_turn_and_admit_queue(
        "t-overflow",
        "s",
        "b",
        "message",
        "c",
        "{}",
        "{}",
        "{}",
        "q-overflow",
        "request-overflow",
        "key-overflow",
        "input",
        "2026-11-22T00:00:00Z",
    );
    assert!(matches!(result, Err(StorageError::QueueFull)));
    store
        .with_connection(|connection| {
            let turns: i64 = connection.query_row(
                "SELECT COUNT(*) FROM turns WHERE turn_id = 't-overflow'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(turns, 0);
            Ok(())
        })
        .unwrap();
}

#[test]
fn message_turn_and_queue_admission_rolls_back_together() {
    let store = SqliteStore::open_in_memory().unwrap();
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
    for i in 0..QUEUE_LIMIT {
        let id = format!("q{i}");
        store
            .admit_queue_entry(
                "s",
                &id,
                &id,
                &format!("key-{i}"),
                "input",
                "2026-11-22T00:00:00Z",
            )
            .unwrap();
    }
    let result = store.create_message_turn_and_admit_queue(
        "t-overflow",
        "s",
        "b",
        "message-overflow",
        "c",
        "{}",
        "{}",
        "{}",
        "q-overflow",
        "request-overflow",
        "key-overflow",
        "input",
        "user",
        Some("{}"),
        "digest",
        "2026-11-22T00:00:00Z",
    );
    assert!(matches!(result, Err(StorageError::QueueFull)));
    store
        .with_connection(|connection| {
            let messages: i64 = connection.query_row(
                "SELECT COUNT(*) FROM messages WHERE message_id = 'message-overflow'",
                [],
                |row| row.get(0),
            )?;
            let turns: i64 = connection.query_row(
                "SELECT COUNT(*) FROM turns WHERE turn_id = 't-overflow'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(messages, 0);
            assert_eq!(turns, 0);
            Ok(())
        })
        .unwrap();
}

#[test]
fn attachment_reference_updates_count_and_creates_gc_job() {
    let store = SqliteStore::open_in_memory().unwrap();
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
    let digest = "a".repeat(64);
    store
        .create_attachment(
            "a",
            "u",
            &format!("attachments/{digest}"),
            &digest,
            10,
            "text/plain",
            "2026-11-22T00:00:00Z",
        )
        .unwrap();
    store
        .add_attachment_reference("a", "s", None, None, "message", "2026-11-22T00:00:00Z")
        .unwrap();
    store
        .remove_attachment_reference("a", "s", "message", "2026-11-23T00:00:00Z")
        .unwrap();
    store
        .with_connection(|connection| {
            let count: i64 = connection.query_row(
                "SELECT COUNT(*) FROM attachment_gc_jobs WHERE attachment_id='a'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(count, 1);
            let state: String = connection.query_row(
                "SELECT state FROM attachments WHERE attachment_id='a'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(state, "PendingDelete");
            Ok(())
        })
        .unwrap();
}

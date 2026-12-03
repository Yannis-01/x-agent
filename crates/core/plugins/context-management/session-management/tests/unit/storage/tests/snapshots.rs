//! 验证快照阈值、捕获范围和事务失败后的行为。

use super::*;
use context_management_contracts::{SnapshotCapture, SnapshotCaptureError, SnapshotCaptureRequest};
use sha2::{Digest, Sha256};

const NOW: &str = "2026-11-22T00:00:00Z";

fn snapshot_store() -> SqliteStore {
    let store = SqliteStore::open_in_memory().unwrap();
    store
        .create_workspace("w", "u", "/workspace", "p", NOW)
        .unwrap();
    for session in ["s", "other"] {
        store
            .create_session(session, "w", "cfg", "2027-02-20T00:00:00Z", NOW)
            .unwrap();
    }
    store
}

fn append(store: &SqliteStore, id: &str, session: &str, payload: Option<&str>) {
    store
        .append_event(
            id,
            session,
            None,
            "TurnAccepted",
            1,
            payload,
            "digest",
            None,
            NOW,
        )
        .unwrap();
}

#[test]
fn snapshot_capture_port_projects_committed_history_without_accepting_body_or_cursor() {
    let store = snapshot_store();
    let backend: &dyn SnapshotCapture = &store;
    append(&store, "cursor", "s", Some("{}"));
    let request = SnapshotCaptureRequest {
        session_id: "s",
        snapshot_id: "final:s:1",
        schema_version: "v1",
        trigger: SnapshotTrigger::Shutdown,
        created_at: NOW,
    };

    assert_eq!(backend.pending_sessions("").unwrap(), ["s"]);
    let receipt = backend.capture(request).unwrap().unwrap();
    let saved = store
        .latest_compatible_snapshot("s", "v1")
        .unwrap()
        .unwrap();

    assert_eq!(receipt.last_sequence, 1);
    assert_eq!(receipt.snapshot_id, saved.snapshot_id);
    assert_eq!(receipt.schema_version, saved.schema_version);
    assert!(backend.capture(request).unwrap().is_none());
    assert!(backend.pending_sessions("").unwrap().is_empty());
    assert_eq!(
        backend.capture(SnapshotCaptureRequest {
            session_id: "missing",
            ..request
        }),
        Err(SnapshotCaptureError::SessionNotFound)
    );
}

#[test]
fn threshold_counts_committed_events_per_session_since_last_snapshot() {
    let store = snapshot_store();
    for index in 1..100 {
        append(&store, &format!("e-{index}"), "s", Some("{}"));
    }
    append(&store, "other-event", "other", None);
    assert!(
        store
            .append_event(
                "e-1",
                "s",
                None,
                "TurnAccepted",
                1,
                None,
                "digest",
                None,
                NOW
            )
            .is_err()
    );
    assert!(
        store
            .capture_snapshot("s", "snap", "v1", SnapshotTrigger::Threshold, NOW)
            .unwrap()
            .is_none()
    );

    append(&store, "e-100", "s", Some("{}"));
    let snapshot = store
        .capture_snapshot("s", "snap", "v1", SnapshotTrigger::Threshold, NOW)
        .unwrap()
        .unwrap();
    assert_eq!(snapshot.last_sequence, 100);
    assert_eq!(store.latest_snapshot("s").unwrap(), Some(snapshot));
    append(&store, "e-101", "s", Some("{}"));
    assert!(
        store
            .capture_snapshot("s", "snap-next", "v1", SnapshotTrigger::Threshold, NOW)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        store
            .capture_snapshot("s", "snap-next", "v1", SnapshotTrigger::Shutdown, NOW)
            .unwrap()
            .unwrap()
            .last_sequence,
        101
    );
}

#[test]
fn threshold_measures_utf8_payload_bytes_instead_of_characters() {
    let store = snapshot_store();
    let payload = format!("\"{}\"", "界".repeat(3_495_252));
    assert_eq!(payload.len(), 10_485_758);
    append(&store, "large", "s", Some(&payload));
    append(&store, "reference-only", "s", None);
    assert!(
        store
            .capture_snapshot("s", "large-snap", "v1", SnapshotTrigger::Threshold, NOW)
            .unwrap()
            .is_none()
    );
    append(&store, "small", "s", Some("{}"));
    assert_eq!(
        store
            .capture_snapshot("s", "large-snap", "v1", SnapshotTrigger::Threshold, NOW)
            .unwrap()
            .unwrap()
            .last_sequence,
        3
    );
}

#[test]
fn forced_capture_projects_metadata_and_keeps_message_content_in_storage() {
    let store = snapshot_store();
    store
        .create_branch(
            "b",
            "s",
            None,
            "genesis",
            "branch-cfg",
            r#"{"provider":"1.0"}"#,
            NOW,
        )
        .unwrap();
    store
        .create_message(
            "m",
            "s",
            "b",
            None,
            "user",
            Some(r#""body-only""#),
            "message-digest",
            NOW,
        )
        .unwrap();
    store
        .create_turn(
            "t",
            "s",
            "b",
            "m",
            "turn-cfg",
            r#"{"provider":"2.0"}"#,
            r#"{"primary":"key-reference-only"}"#,
            "{}",
            NOW,
        )
        .unwrap();
    append(&store, "cursor-event", "s", Some("{}"));

    let result = store
        .capture_snapshot("s", "projected", "v1", SnapshotTrigger::Maintenance, NOW)
        .unwrap()
        .unwrap();
    let document: serde_json::Value = serde_json::from_str(&result.snapshot_json).unwrap();
    assert_eq!(document["schema_version"], "v1");
    assert_eq!(document["last_sequence"], result.last_sequence);
    assert_eq!(document["last_event_id"], "cursor-event");
    assert_eq!(document["session"]["config_snapshot_id"], "cfg");
    assert_eq!(
        document["branches"][0]["plugin_versions"]["provider"],
        "1.0"
    );
    assert_eq!(document["messages"][0]["message_id"], "m");
    assert_eq!(
        document["active_turns"][0]["plugin_versions"]["provider"],
        "2.0"
    );
    assert!(!result.snapshot_json.contains("body-only"));
    assert!(!result.snapshot_json.contains("key-reference-only"));
    assert_eq!(
        result.snapshot_digest,
        format!(
            "codeagent.sqlite.session.v1:sha256:{:x}",
            Sha256::digest(result.snapshot_json.as_bytes())
        )
    );
    assert!(
        store
            .capture_snapshot("s", "new-id", "v1", SnapshotTrigger::Backup, NOW)
            .unwrap()
            .is_none()
    );
}

#[test]
fn capture_failure_does_not_change_already_committed_facts() {
    let store = snapshot_store();
    store
        .capture_snapshot("other", "occupied", "v1", SnapshotTrigger::Backup, NOW)
        .unwrap()
        .unwrap();
    append(&store, "existing", "s", Some("{}"));

    assert!(matches!(
        store.capture_snapshot("s", "occupied", "v1", SnapshotTrigger::Backup, NOW),
        Err(StorageError::Conflict(_))
    ));
    assert_eq!(store.read_events("s", 0, 10).unwrap().len(), 1);
    assert!(store.latest_snapshot("s").unwrap().is_none());
    assert_eq!(
        store
            .capture_snapshot("s", "available", "v1", SnapshotTrigger::Backup, NOW)
            .unwrap()
            .unwrap()
            .last_sequence,
        1
    );
}

#[test]
fn forced_capture_rejects_missing_session_and_future_snapshot_cursor() {
    let store = snapshot_store();
    assert!(matches!(
        store.capture_snapshot(
            "missing",
            "missing-snap",
            "v1",
            SnapshotTrigger::Backup,
            NOW
        ),
        Err(StorageError::NotFound(_))
    ));
    append(&store, "first", "s", Some("{}"));
    store
        .save_snapshot("future", "s", 2, "{}", "legacy", "v1", NOW)
        .unwrap();
    assert!(matches!(
        store.capture_snapshot("s", "invalid", "v1", SnapshotTrigger::Backup, NOW),
        Err(StorageError::Recovery(_))
    ));
    assert_eq!(
        store.latest_snapshot("s").unwrap().unwrap().snapshot_id,
        "future"
    );
}

#[test]
fn capture_does_not_cover_an_event_sequence_gap() {
    let store = snapshot_store();
    append(&store, "first", "s", Some("{}"));
    append(&store, "second", "s", Some("{}"));
    store
        .with_connection(|connection| {
            connection.execute("DELETE FROM events WHERE event_id = 'first'", [])?;
            Ok(())
        })
        .unwrap();
    assert!(matches!(
        store.capture_snapshot("s", "invalid", "v1", SnapshotTrigger::Backup, NOW),
        Err(StorageError::Recovery(_))
    ));
    assert!(store.latest_snapshot("s").unwrap().is_none());
}

#[test]
fn recovery_rejects_the_only_snapshot_when_its_payload_changes() {
    let store = snapshot_store();
    append(&store, "first", "s", Some("{}"));
    store
        .capture_snapshot("s", "only", "v1", SnapshotTrigger::Backup, NOW)
        .unwrap()
        .unwrap();
    store
        .with_connection(|connection| {
            connection.execute(
                "UPDATE snapshots SET snapshot_json = '{}' WHERE snapshot_id = 'only'",
                [],
            )?;
            Ok(())
        })
        .unwrap();

    let report = store.scan_recovery("v1").unwrap();
    assert_eq!(report.state, RecoveryState::RecoveryError);
    assert_eq!(report.issues[0].code, "snapshot_digest_mismatch");
}

#[test]
fn recovery_uses_older_snapshot_if_latest_is_corrupt_and_still_validates_events() {
    let store = snapshot_store();
    append(&store, "first", "s", Some("{}"));
    store
        .capture_snapshot("s", "older", "v1", SnapshotTrigger::Backup, NOW)
        .unwrap()
        .unwrap();
    append(&store, "second", "s", Some("{}"));
    store
        .capture_snapshot("s", "newer", "v1", SnapshotTrigger::Backup, NOW)
        .unwrap()
        .unwrap();
    store
        .with_connection(|connection| {
            connection.execute(
                "UPDATE snapshots SET snapshot_digest = 'damaged' WHERE snapshot_id = 'newer'",
                [],
            )?;
            Ok(())
        })
        .unwrap();

    assert_eq!(
        store.latest_snapshot("s").unwrap().unwrap().snapshot_id,
        "newer"
    );
    assert_eq!(
        store
            .latest_compatible_snapshot("s", "v1")
            .unwrap()
            .unwrap()
            .snapshot_id,
        "older"
    );
    let report = store.scan_recovery("v1").unwrap();
    assert_eq!(report.state, RecoveryState::Ready);
    assert!(
        report
            .last_sequence_by_session
            .contains(&("s".to_owned(), 2))
    );

    append(&store, "third", "s", Some("{}"));
    store
        .with_connection(|connection| {
            connection.execute("DELETE FROM events WHERE event_id = 'second'", [])?;
            Ok(())
        })
        .unwrap();
    let report = store.scan_recovery("v1").unwrap();
    assert_eq!(report.state, RecoveryState::RecoveryError);
    assert!(
        report
            .issues
            .iter()
            .any(|issue| issue.code == "event_sequence_gap")
    );
}

#[test]
fn recovery_rejects_future_cursors_and_accepts_legacy_opaque_digests() {
    let store = snapshot_store();
    store
        .save_snapshot("legacy", "s", 0, "{}", "sha256:legacy-digest", "v1", NOW)
        .unwrap();
    store
        .save_snapshot("future", "s", 2, "{}", "legacy-digest", "v1", NOW)
        .unwrap();
    assert_eq!(
        store
            .latest_compatible_snapshot("s", "v1")
            .unwrap()
            .unwrap()
            .snapshot_id,
        "legacy"
    );
    assert_eq!(
        store.scan_recovery("v1").unwrap().state,
        RecoveryState::Ready
    );
    store
        .with_connection(|connection| {
            connection.execute("DELETE FROM snapshots WHERE snapshot_id = 'legacy'", [])?;
            Ok(())
        })
        .unwrap();
    assert!(matches!(
        store.latest_compatible_snapshot("s", "v1"),
        Err(StorageError::Recovery(_))
    ));
    let report = store.scan_recovery("v1").unwrap();
    assert_eq!(report.state, RecoveryState::RecoveryError);
    assert_eq!(report.issues[0].code, "snapshot_invalid");
}

#[test]
fn recovery_rejects_snapshot_when_the_event_at_its_cursor_was_replaced() {
    let store = snapshot_store();
    append(&store, "original", "s", Some("{}"));
    store
        .capture_snapshot("s", "snapshot", "v1", SnapshotTrigger::Backup, NOW)
        .unwrap()
        .unwrap();
    store
        .with_connection(|connection| {
            connection.execute(
                "UPDATE events SET event_id = 'replacement' WHERE event_id = 'original'",
                [],
            )?;
            Ok(())
        })
        .unwrap();

    let report = store.scan_recovery("v1").unwrap();
    assert_eq!(report.state, RecoveryState::RecoveryError);
    assert_eq!(report.issues[0].code, "snapshot_invalid");
}

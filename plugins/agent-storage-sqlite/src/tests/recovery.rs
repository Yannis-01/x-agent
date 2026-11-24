//! 恢复扫描和完整性校验测试。

use super::*;
use sha2::{Digest, Sha256};

const EVENT_TIME: &str = "2026-11-22T00:00:00Z";

fn event_test_store() -> SqliteStore {
    let store = SqliteStore::open_in_memory().unwrap();
    store
        .create_workspace("w", "u", "/workspace", "p", EVENT_TIME)
        .unwrap();
    for id in ["s", "other"] {
        store
            .create_session(id, "w", "c", "2027-02-20T00:00:00Z", EVENT_TIME)
            .unwrap();
    }
    store
}

#[test]
fn recovery_scan_reports_unknown_event_version_for_the_affected_session() {
    let store = event_test_store();
    store
        .append_event(
            "first",
            "s",
            None,
            "TurnAccepted",
            1,
            Some("{}"),
            "legacy",
            None,
            EVENT_TIME,
        )
        .unwrap();
    store
        .append_event(
            "future",
            "s",
            None,
            "TurnCompleted",
            2,
            Some("{}"),
            "legacy",
            None,
            EVENT_TIME,
        )
        .unwrap();
    store
        .append_event(
            "other",
            "other",
            None,
            "TurnAccepted",
            1,
            Some("{}"),
            "legacy",
            None,
            EVENT_TIME,
        )
        .unwrap();
    let report = store.scan_recovery("v1").unwrap();
    assert_eq!(report.state, RecoveryState::RecoveryError);
    assert_eq!(
        report.last_sequence_by_session,
        vec![("other".to_owned(), 1), ("s".to_owned(), 2)]
    );
    assert_eq!(report.issues.len(), 1);
    let issue = &report.issues[0];
    assert_eq!(issue.code, "event_version_incompatible");
    assert_eq!(issue.session_id.as_deref(), Some("s"));
    assert_eq!(issue.sequence, Some(2));
}

#[test]
fn recovery_scan_reports_mutated_payload_without_disclosing_content() {
    let store = event_test_store();
    let payload = r#"{"text":"原始"}"#;
    let digest = format!("{:x}", Sha256::digest(payload.as_bytes()));
    store
        .append_event(
            "original",
            "s",
            None,
            "TurnCompleted",
            1,
            Some(payload),
            &digest,
            None,
            EVENT_TIME,
        )
        .unwrap();
    assert_eq!(
        store.scan_recovery("v1").unwrap().state,
        RecoveryState::Ready
    );
    store
        .with_connection(|connection| {
            connection.execute(
                "UPDATE events SET payload_json = ?1 WHERE event_id = 'original'",
                [r#"{"text":"private altered payload"}"#],
            )?;
            Ok(())
        })
        .unwrap();
    let report = store.scan_recovery("v1").unwrap();
    assert_eq!(report.state, RecoveryState::RecoveryError);
    assert_eq!(report.issues.len(), 1);
    let issue = &report.issues[0];
    assert_eq!(issue.code, "event_payload_digest_mismatch");
    assert_eq!(issue.session_id.as_deref(), Some("s"));
    assert_eq!(issue.sequence, Some(1));
    assert!(!issue.detail.contains("private altered payload"));
    assert!(!issue.detail.contains(&digest));
}

#[test]
fn recovery_scan_accepts_legacy_references_and_valid_tagged_hashes() {
    let store = event_test_store();
    let payload = r#"{ "content": "必须包含原始空白" }"#;
    let expected = format!("{:X}", Sha256::digest(payload.as_bytes()));
    for (id, inline, digest, reference) in [
        ("old", Some("{}"), "legacy-digest".to_owned(), None),
        (
            "external",
            None,
            expected.clone(),
            Some("attachments/missing"),
        ),
        ("inline", Some(payload), format!("sha256:{expected}"), None),
    ] {
        store
            .append_event(
                id,
                "s",
                None,
                "TurnCompleted",
                1,
                inline,
                &digest,
                reference,
                EVENT_TIME,
            )
            .unwrap();
    }
    let report = store.scan_recovery("v1").unwrap();
    assert_eq!(report.state, RecoveryState::Ready);
    assert!(report.issues.is_empty());
}

#[test]
fn recovery_scan_reports_missing_hashed_payload_when_no_external_reference_exists() {
    let store = event_test_store();
    let empty = format!("{:x}", Sha256::digest(b""));
    let payload = "{}";
    let digest = format!("{:x}", Sha256::digest(payload.as_bytes()));
    store
        .append_event(
            "empty",
            "s",
            None,
            "TurnCompleted",
            1,
            None,
            &empty,
            None,
            EVENT_TIME,
        )
        .unwrap();
    store
        .append_event(
            "removed",
            "s",
            None,
            "TurnCompleted",
            1,
            Some(payload),
            &digest,
            None,
            EVENT_TIME,
        )
        .unwrap();
    store
        .with_connection(|connection| {
            connection.execute(
                "UPDATE events SET payload_json = NULL WHERE event_id = 'removed'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    let report = store.scan_recovery("v1").unwrap();
    assert_eq!(report.state, RecoveryState::RecoveryError);
    assert_eq!(report.issues.len(), 1);
    assert_eq!(report.issues[0].code, "event_payload_digest_mismatch");
    assert_eq!(report.issues[0].sequence, Some(2));
}

#[test]
fn recovery_scan_returns_ready_for_consistent_session() {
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
        .append_event(
            "e1",
            "s",
            None,
            "TurnAccepted",
            1,
            Some("{}"),
            "digest-1",
            None,
            "2026-11-22T00:00:01Z",
        )
        .unwrap();
    store
        .save_snapshot(
            "snap-1",
            "s",
            1,
            "{\"last_sequence\":1}",
            "snapshot-digest",
            "v1",
            "2026-11-22T00:00:02Z",
        )
        .unwrap();

    let report = store.scan_recovery("v1").unwrap();
    assert_eq!(report.state, RecoveryState::Ready);
    assert_eq!(report.sessions_checked, 1);
    assert_eq!(report.last_sequence_by_session, vec![("s".to_owned(), 1)]);
    assert!(report.issues.is_empty());
    assert!(report.recoverable_turns.is_empty());
}

#[test]
fn recovery_scan_detects_snapshot_schema_mismatch() {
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
        .save_snapshot(
            "snap-1",
            "s",
            0,
            "{}",
            "snapshot-digest",
            "v-old",
            "2026-11-22T00:00:00Z",
        )
        .unwrap();

    let report = store.scan_recovery("v-new").unwrap();
    assert_eq!(report.state, RecoveryState::RecoveryError);
    assert!(
        report
            .issues
            .iter()
            .any(|issue| issue.code == "snapshot_schema_incompatible")
    );
}

#[test]
fn recovery_scan_detects_event_sequence_gap() {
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
    for (event_id, event_type) in [("e1", "TurnAccepted"), ("e2", "TurnCompleted")] {
        store
            .append_event(
                event_id,
                "s",
                None,
                event_type,
                1,
                Some("{}"),
                event_id,
                None,
                "2026-11-22T00:00:00Z",
            )
            .unwrap();
    }
    store
        .with_connection(|connection| {
            connection.execute("DELETE FROM events WHERE event_id = 'e1'", [])?;
            Ok(())
        })
        .unwrap();

    let report = store.scan_recovery("v1").unwrap();
    assert_eq!(report.state, RecoveryState::RecoveryError);
    assert!(
        report
            .issues
            .iter()
            .any(|issue| issue.code == "event_sequence_gap" && issue.sequence == Some(2))
    );
}

#[test]
fn recovery_scan_detects_lost_committed_tail_without_reusing_its_sequence() {
    let store = SqliteStore::open_in_memory().unwrap();
    let now = "2026-11-22T00:00:00Z";
    store
        .create_workspace("w", "u", "/workspace", "p", now)
        .unwrap();
    store
        .create_session("s", "w", "c", "2027-02-20T00:00:00Z", now)
        .unwrap();
    for id in ["e1", "e2"] {
        store
            .append_event(id, "s", None, "Example", 1, Some("{}"), id, None, now)
            .unwrap();
    }
    store
        .with_connection(|db| {
            db.execute("DELETE FROM events WHERE event_id='e2'", [])?;
            Ok(())
        })
        .unwrap();
    let report = store.scan_recovery("v1").unwrap();
    assert_eq!(report.state, RecoveryState::RecoveryError);
    assert!(
        report
            .issues
            .iter()
            .any(|issue| issue.code == "event_sequence_gap" && issue.sequence == Some(2))
    );
    assert!(matches!(
        store.append_event(
            "replacement",
            "s",
            None,
            "Example",
            1,
            Some("{}"),
            "replacement",
            None,
            now
        ),
        Err(StorageError::Recovery(_))
    ));
}

#[test]
fn recovery_scan_lists_turns_requiring_application_decision() {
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
    store
        .create_message(
            "m",
            "s",
            "b",
            None,
            "user",
            Some("{}"),
            "message-digest",
            "2026-11-22T00:00:00Z",
        )
        .unwrap();
    store
        .create_turn(
            "t",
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
    store
            .with_connection(|connection| {
                connection.execute(
                    "UPDATE turns SET state = 'Reconcile', active_invocation_id = 'inv-1' WHERE turn_id = 't'",
                    [],
                )?;
                Ok(())
            })
            .unwrap();

    let report = store.scan_recovery("v1").unwrap();
    assert_eq!(report.state, RecoveryState::Ready);
    assert_eq!(report.recoverable_turns.len(), 1);
    assert_eq!(report.recoverable_turns[0].turn_id, "t");
    assert_eq!(report.recoverable_turns[0].state, "Reconcile");
}

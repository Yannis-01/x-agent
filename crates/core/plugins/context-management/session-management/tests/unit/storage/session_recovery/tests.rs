use super::*;

#[path = "tests/contract.rs"]
mod contract;

const TIME: &str = "2026-11-22T00:00:00Z";

fn fixture() -> SqliteStore {
    let store = SqliteStore::open_in_memory().unwrap();
    store.create_workspace("w", "u", ".", "p", TIME).unwrap();
    for session in ["damaged", "healthy"] {
        store
            .create_session(session, "w", "c", "2027-02-20T00:00:00Z", TIME)
            .unwrap();
        append(&store, session, session).unwrap();
    }
    store
}

fn append(store: &SqliteStore, session: &str, id: &str) -> StorageResult<i64> {
    store
        .append_event(
            id,
            session,
            None,
            "TurnCompleted",
            1,
            Some("{}"),
            &format!("{:x}", Sha256::digest(b"{}")),
            None,
            TIME,
        )
        .map(|position| position.sequence)
}

fn rewrite_payload(store: &SqliteStore, payload: &str) {
    store
        .with_connection(|db| {
            db.execute(
                "UPDATE events SET payload_json=?1 WHERE event_id='damaged'",
                [payload],
            )?;
            Ok(())
        })
        .unwrap();
}

fn observed_issue(store: &SqliteStore, after: i64) -> RecoveryIssue {
    match store.read_verified_events("damaged", after, 1).unwrap() {
        VerifiedEventPage::Invalid(issue) => issue,
        page => panic!("预期返回损坏证据，实际结果 {page:?}"),
    }
}

fn audit_count(store: &SqliteStore, action: &str) -> i64 {
    store
        .with_read_connection(|db| {
            Ok(db.query_row(
                "SELECT count(*) FROM audit_records WHERE action=?1 AND session_id='damaged'",
                [action],
                |row| row.get(0),
            )?)
        })
        .unwrap()
}

#[test]
fn startup_quarantine_keeps_healthy_sessions_runnable() {
    let store = fixture();
    rewrite_payload(&store, r#"{"changed":true}"#);
    let report = store.synchronize_session_recovery("v1").unwrap();
    assert_eq!(report.state, RecoveryState::Ready);
    assert_eq!(report.issues.len(), 1);
    assert_eq!(report.issues[0].session_id.as_deref(), Some("damaged"));
    assert_eq!(store.restore_turn_queue().unwrap().0, ["healthy"]);
    assert!(matches!(
        store.read_verified_events("damaged", 0, 1).unwrap(),
        VerifiedEventPage::Blocked(record) if record.state == "RecoveryError"
    ));
    assert!(matches!(
        append(&store, "damaged", "blocked"),
        Err(StorageError::SessionRecoveryRequired)
    ));
    assert_eq!(append(&store, "healthy", "allowed").unwrap(), 2);
    store.synchronize_session_recovery("v1").unwrap();
    assert_eq!(audit_count(&store, "session.recovery.quarantine"), 1);
}

#[test]
fn live_quarantine_revalidates_the_exact_evidence() {
    let store = fixture();
    rewrite_payload(&store, r#"{"changed":true}"#);
    let stale = observed_issue(&store, 0);
    rewrite_payload(&store, "{}");
    assert_eq!(store.quarantine_session(&stale).unwrap(), None);
    assert_eq!(store.session_recovery("damaged").unwrap(), None);

    append(&store, "damaged", "next").unwrap();
    store
        .with_connection(|db| {
            db.execute("DELETE FROM events WHERE event_id='damaged'", [])?;
            Ok(())
        })
        .unwrap();
    let interior = observed_issue(&store, 0);
    assert_eq!(interior.code, "event_sequence_gap");
    assert_eq!(interior.sequence, Some(2));
    assert!(store.quarantine_session(&interior).unwrap().is_some());
}

#[test]
fn interrupted_repair_resumes_and_replays_a_single_completion() {
    let store = fixture();
    store
        .with_connection(|db| {
            db.execute(
                "UPDATE sessions SET state='Archived' WHERE session_id='damaged'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    rewrite_payload(&store, r#"{"changed":true}"#);
    let initial = store
        .quarantine_session(&observed_issue(&store, 0))
        .unwrap()
        .unwrap();
    rewrite_payload(&store, "{}");
    // 模拟提交 Recovering 后、事务化核验和完成事件前进程退出。
    store
        .with_immediate_write_transaction(|db| {
            change_state(
                db,
                &initial,
                "Recovering",
                "Recovering",
                "Archived",
                Some(initial.revision),
                "session.recovery.begin",
            )
        })
        .unwrap();
    assert!(matches!(
        store.repair_session_recovery("damaged", initial.revision + 1, "v1"),
        Err(StorageError::TurnConflict)
    ));
    let complete = store
        .repair_session_recovery("damaged", initial.revision, "v1")
        .unwrap();
    assert_eq!(complete.state, "Active");
    assert_eq!(
        store
            .repair_session_recovery("damaged", initial.revision, "v1")
            .unwrap(),
        complete
    );
    assert_eq!(audit_count(&store, "session.recovery.begin"), 1);
    assert_eq!(audit_count(&store, "session.recovery.complete"), 1);
    let VerifiedEventPage::Page(events) = store.read_verified_events("damaged", 1, 10).unwrap()
    else {
        panic!("预期恢复后的事件可读");
    };
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event_type, "SessionRecoveryCompleted");
    let state = store
        .with_read_connection(|db| {
            Ok(db.query_row(
                "SELECT state FROM sessions WHERE session_id='damaged'",
                [],
                |row| row.get::<_, String>(0),
            )?)
        })
        .unwrap();
    assert_eq!(state, "Archived");
}

#[test]
fn failed_verification_is_audited_and_leaves_the_session_quarantined() {
    let store = fixture();
    rewrite_payload(&store, r#"{"changed":true}"#);
    let initial = store
        .quarantine_session(&observed_issue(&store, 0))
        .unwrap()
        .unwrap();
    for _ in 0..2 {
        assert!(matches!(
            store.repair_session_recovery("damaged", initial.revision, "v1"),
            Err(StorageError::Recovery(code)) if code == "event_payload_digest_mismatch"
        ));
    }
    assert_eq!(audit_count(&store, "session.recovery.rejected"), 1);
    assert_eq!(audit_count(&store, "session.recovery.complete"), 0);
    assert_eq!(store.event_head("damaged").unwrap(), Some(1));
    let rejected = store.session_recovery("damaged").unwrap().unwrap();
    assert_eq!(rejected.state, "RecoveryError");
    assert!(rejected.revision > initial.revision);
    rewrite_payload(&store, "{}");
    assert!(
        store
            .repair_session_recovery("damaged", rejected.revision, "v1")
            .is_ok()
    );
}

#[test]
fn repair_checks_the_queue_before_releasing_the_session() {
    let store = fixture();
    store
        .create_branch("b", "damaged", None, "genesis", "c", "{}", TIME)
        .unwrap();
    for id in ["first", "second"] {
        store
            .create_turn(id, "damaged", "b", "input", "c", "{}", "{}", "{}", TIME)
            .unwrap();
    }
    rewrite_payload(&store, r#"{"changed":true}"#);
    let initial = store
        .quarantine_session(&observed_issue(&store, 0))
        .unwrap()
        .unwrap();
    store
        .with_connection(|db| {
            db.execute(
                "UPDATE turns SET state='Running', state_version=1 WHERE session_id='damaged'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    rewrite_payload(&store, "{}");
    assert!(matches!(
        store.repair_session_recovery("damaged", initial.revision, "v1"),
        Err(StorageError::Recovery(code)) if code == "turn_queue_invalid"
    ));
    assert_eq!(store.restore_turn_queue().unwrap().0, ["healthy"]);
    assert_eq!(audit_count(&store, "session.recovery.rejected"), 1);
}

#[test]
fn startup_rejects_a_missing_recovery_record_instead_of_leaving_an_unrepairable_session() {
    let store = fixture();
    store
        .with_connection(|db| {
            db.execute(
                "UPDATE sessions SET state='RecoveryError' WHERE session_id='damaged'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    let report = store.synchronize_session_recovery("v1").unwrap();
    assert_eq!(report.state, RecoveryState::RecoveryError);
    assert_eq!(report.issues[0].code, "session_recovery_state_mismatch");
}

#[test]
fn quarantine_fences_a_later_direct_turn_admission() {
    let store = fixture();
    store
        .create_branch("b", "damaged", None, "genesis", "c", "{}", TIME)
        .unwrap();
    rewrite_payload(&store, r#"{"changed":true}"#);
    let issue = observed_issue(&store, 0);
    std::thread::scope(|scope| {
        let (isolated, wait) = std::sync::mpsc::sync_channel(0);
        let store = &store;
        scope.spawn(move || {
            assert!(store.quarantine_session(&issue).unwrap().is_some());
            isolated.send(()).unwrap();
        });
        scope
            .spawn(move || {
                wait.recv().unwrap();
                assert!(matches!(
                    store.create_turn_and_admit_queue(
                        "turn",
                        "damaged",
                        "b",
                        "input",
                        "c",
                        "{}",
                        "{}",
                        "{}",
                        "q",
                        "r",
                        "key",
                        "input-ref",
                        TIME,
                    ),
                    Err(StorageError::SessionRecoveryRequired)
                ));
            })
            .join()
            .unwrap();
    });
    let count = store
        .with_read_connection(|db| {
            Ok(db.query_row("SELECT count(*) FROM turns", [], |row| row.get::<_, i64>(0))?)
        })
        .unwrap();
    assert_eq!(count, 0);
}

#[test]
fn malformed_event_types_can_be_persistently_isolated() {
    let store = fixture();
    store
        .with_connection(|db| {
            db.execute(
                "UPDATE events SET event_type=X'FF' WHERE event_id='damaged'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    let issue = observed_issue(&store, 0);
    assert_eq!(issue.code, "event_payload_invalid");
    assert_eq!(issue.sequence, Some(1));
    assert!(store.quarantine_session(&issue).unwrap().is_some());
}

#[test]
fn nonpositive_event_positions_do_not_escape_the_recovery_contract() {
    let store = fixture();
    store
        .with_connection(|db| {
            db.execute("UPDATE events SET sequence=-3 WHERE event_id='damaged'", [])?;
            Ok(())
        })
        .unwrap();
    let report = store.synchronize_session_recovery("v1").unwrap();
    assert_eq!(report.state, RecoveryState::Ready);
    assert!(report.issues.iter().all(|issue| issue.sequence == Some(1)));
    let record = store.session_recovery("damaged").unwrap().unwrap();
    assert_eq!(record.sequence, Some(1));
}

#[test]
fn a_missing_event_anchor_does_not_mask_an_independent_snapshot_digest_failure() {
    let store = fixture();
    store
        .capture_snapshot(
            "damaged",
            "snapshot",
            "v1",
            crate::storage::SnapshotTrigger::Backup,
            TIME,
        )
        .unwrap()
        .unwrap();
    store
        .with_connection(|db| {
            db.execute("DELETE FROM events WHERE event_id='damaged'", [])?;
            Ok(())
        })
        .unwrap();
    let local = store.synchronize_session_recovery("v1").unwrap();
    assert_eq!(local.state, RecoveryState::Ready);
    assert_eq!(local.issues.len(), 1);
    store
        .with_connection(|db| {
            db.execute(
                "UPDATE snapshots SET snapshot_json='{}' WHERE session_id='damaged'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    let global = store.synchronize_session_recovery("v1").unwrap();
    assert_eq!(global.state, RecoveryState::RecoveryError);
    assert!(
        global
            .issues
            .iter()
            .any(|issue| issue.code == "snapshot_digest_mismatch")
    );
}

#[test]
fn repair_write_failure_survives_reopen_and_retries_once() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("recovery.sqlite");
    let store = SqliteStore::open(&path).unwrap();
    store.create_workspace("w", "u", ".", "p", TIME).unwrap();
    store
        .create_session("damaged", "w", "c", "2027-02-20T00:00:00Z", TIME)
        .unwrap();
    assert_eq!(append(&store, "damaged", "damaged").unwrap(), 1);
    rewrite_payload(&store, r#"{"changed":true}"#);
    let initial = store
        .quarantine_session(&observed_issue(&store, 0))
        .unwrap()
        .unwrap();
    rewrite_payload(&store, "{}");
    store
        .with_connection(|db| {
            db.execute_batch(
                "CREATE TEMP TRIGGER fail_recovery_completion BEFORE INSERT ON events
                 WHEN NEW.event_type = 'SessionRecoveryCompleted'
                 BEGIN SELECT RAISE(ABORT, 'injected completion failure'); END;",
            )?;
            Ok(())
        })
        .unwrap();
    let error = store
        .repair_session_recovery("damaged", initial.revision, "v1")
        .unwrap_err();
    assert!(
        error.to_string().contains("injected completion failure"),
        "{error}"
    );
    drop(store);

    let store = SqliteStore::open(&path).unwrap();
    let pending = store.session_recovery("damaged").unwrap().unwrap();
    assert_eq!(pending.state, "Recovering");
    assert!(store.restore_turn_queue().unwrap().0.is_empty());
    assert_eq!(audit_count(&store, "session.recovery.begin"), 1);
    assert_eq!(audit_count(&store, "session.recovery.complete"), 0);

    let complete = store
        .repair_session_recovery("damaged", initial.revision, "v1")
        .unwrap();
    assert_eq!(complete.state, "Active");
    drop(store);

    let store = SqliteStore::open(&path).unwrap();
    assert_eq!(
        store
            .repair_session_recovery("damaged", initial.revision, "v1")
            .unwrap(),
        complete
    );
    assert_eq!(store.restore_turn_queue().unwrap().0, ["damaged"]);
    assert_eq!(audit_count(&store, "session.recovery.begin"), 1);
    assert_eq!(audit_count(&store, "session.recovery.complete"), 1);
    let VerifiedEventPage::Page(events) = store.read_verified_events("damaged", 1, 10).unwrap()
    else {
        panic!("expected completed recovery event");
    };
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event_type, "SessionRecoveryCompleted");
}

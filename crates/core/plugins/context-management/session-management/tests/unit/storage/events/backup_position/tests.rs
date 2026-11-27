//! 只有同一快照中已知完整且可验证的事件尾部才能生成时间窗口。

use super::*;

const NOW: &str = "2026-11-22T00:00:00Z";

fn store() -> SqliteStore {
    let store = SqliteStore::open_in_memory().unwrap();
    store
        .create_workspace("w", "owner", "resources/storage", "policy", NOW)
        .unwrap();
    store
        .create_session("s", "w", "config", "2027-02-01T00:00:00Z", NOW)
        .unwrap();
    store
}

fn append(store: &SqliteStore, id: &str, at: &str) {
    store
        .append_event(
            id,
            "s",
            None,
            "message.saved",
            1,
            Some("{}"),
            "digest",
            None,
            at,
        )
        .unwrap();
}

#[test]
fn coverage_uses_all_durable_uncovered_events_and_rounds_outward() {
    let store = store();
    append(&store, "covered", "2026-11-21T00:00:00Z");
    append(&store, "second", "2026-11-22T00:00:00.005000001Z");
    append(&store, "third", "2026-11-22T00:00:00.001999999Z");
    assert_eq!(
        store.backup_event_position("s", Some(1)).unwrap(),
        Some(BackupEventPosition {
            head: Some(3),
            uncovered: Some(UncoveredEventTimes {
                earliest_unix_millis: 1795305600001,
                latest_unix_millis: 1795305600006,
            }),
        })
    );
    for unknown_or_covered in [None, Some(3), Some(4), Some(-1)] {
        assert_eq!(
            store
                .backup_event_position("s", unknown_or_covered)
                .unwrap(),
            Some(BackupEventPosition {
                head: Some(3),
                uncovered: None
            })
        );
    }
    assert!(
        store
            .backup_event_position("missing", Some(0))
            .unwrap()
            .is_none()
    );
}

#[test]
fn an_isolated_session_exists_but_has_no_primary_position() {
    let store = store();
    append(&store, "committed", NOW);
    for state in ["RecoveryError", "Recovering"] {
        store
            .with_connection(|db| {
                db.execute("UPDATE sessions SET state=?1 WHERE session_id='s'", [state])?;
                Ok(())
            })
            .unwrap();
        assert_eq!(
            store.backup_event_position("s", Some(0)).unwrap(),
            Some(BackupEventPosition {
                head: None,
                uncovered: None
            })
        );
    }
}

#[test]
fn a_malformed_clock_or_missing_event_never_invents_time_evidence() {
    let store = store();
    append(&store, "one", NOW);
    append(&store, "two", "2026-02-30T00:00:00Z");
    append(&store, "three", "2026-11-22T00:00:00.005Z");
    assert_eq!(
        store
            .backup_event_position("s", Some(1))
            .unwrap()
            .unwrap()
            .uncovered,
        None
    );
    store
        .with_connection(|db| {
            db.execute("DELETE FROM events WHERE event_id = 'two'", [])?;
            Ok(())
        })
        .unwrap();
    assert_eq!(
        store
            .backup_event_position("s", Some(1))
            .unwrap()
            .unwrap()
            .uncovered,
        None
    );
    assert_eq!(
        store
            .backup_event_position("s", Some(2))
            .unwrap()
            .unwrap()
            .uncovered,
        Some(UncoveredEventTimes {
            earliest_unix_millis: 1795305600005,
            latest_unix_millis: 1795305600005,
        })
    );
}

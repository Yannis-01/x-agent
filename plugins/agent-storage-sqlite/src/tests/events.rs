//! 事件序号、游标和快照相关测试。

use super::*;

#[test]
fn event_sequence_is_session_scoped() {
    let store = SqliteStore::open_in_memory().unwrap();
    store
        .create_workspace("w", "u", "/workspace", "p", "2026-11-22T00:00:00Z")
        .unwrap();
    store
        .create_session(
            "s1",
            "w",
            "c",
            "2027-02-20T00:00:00Z",
            "2026-11-22T00:00:00Z",
        )
        .unwrap();
    store
        .create_session(
            "s2",
            "w",
            "c",
            "2027-02-20T00:00:00Z",
            "2026-11-22T00:00:00Z",
        )
        .unwrap();
    let one = store
        .append_event(
            "e1",
            "s1",
            None,
            "TurnAccepted",
            1,
            Some("{}"),
            "d1",
            None,
            "2026-11-22T00:00:01Z",
        )
        .unwrap();
    let two = store
        .append_event(
            "e2",
            "s1",
            None,
            "TurnCompleted",
            1,
            Some("{}"),
            "d2",
            None,
            "2026-11-22T00:00:02Z",
        )
        .unwrap();
    let other = store
        .append_event(
            "e3",
            "s2",
            None,
            "TurnAccepted",
            1,
            Some("{}"),
            "d3",
            None,
            "2026-11-22T00:00:03Z",
        )
        .unwrap();
    assert_eq!(one.sequence, 1);
    assert_eq!(two.sequence, 2);
    assert_eq!(other.sequence, 1);
    assert_eq!(store.read_events("s1", 0, 10).unwrap().len(), 2);
}

#[test]
fn event_append_waits_for_the_write_lock_before_reading_the_next_sequence() {
    use std::{sync::mpsc, thread, time::Duration};
    const NOW: &str = "2026-11-22T00:00:00Z";
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("state.sqlite");
    let store = SqliteStore::open(&database).unwrap();
    store
        .create_workspace("w", "u", "/workspace", "p", NOW)
        .unwrap();
    store.create_session("s", "w", "c", NOW, NOW).unwrap();
    let concurrent = rusqlite::Connection::open(database).unwrap();
    concurrent.execute_batch("BEGIN IMMEDIATE").unwrap();
    let (completed, result) = mpsc::channel();
    let append = thread::spawn(move || {
        completed
            .send(store.append_event(
                "fixture-event",
                "s",
                None,
                "TurnAccepted",
                1,
                Some("{}"),
                "fixture",
                None,
                NOW,
            ))
            .unwrap();
    });
    let while_locked = result.recv_timeout(Duration::from_millis(150));
    concurrent.execute_batch("ROLLBACK").unwrap();
    append.join().unwrap();
    assert!(
        matches!(while_locked, Err(mpsc::RecvTimeoutError::Timeout)),
        "{while_locked:?}"
    );
    assert_eq!(result.recv().unwrap().unwrap().sequence, 1);
}

#[test]
fn cursor_round_trip_returns_latest_position() {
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
        .save_cursor("c1", "s", 4, None, "2026-11-22T00:00:00Z")
        .unwrap();
    assert_eq!(
        store.latest_cursor("s").unwrap().unwrap().durable_sequence,
        4
    );
    assert!(store.session_exists("s").unwrap());
    assert!(!store.session_exists("missing").unwrap());
}

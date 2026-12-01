//! 业务状态提交与同一调用回执必须原子持久化。

use codeagent_plugin_session_management::storage::{
    PluginStateCall, PluginStateCallPlan, PluginStatePin, SqliteStore,
};
use std::{sync::mpsc, time::Duration};

const PIN: PluginStatePin<'_> = PluginStatePin {
    plugin_id: "fixture.private",
    plugin_version: "1.0.0",
    package_sha256: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    schema_sha256: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
};
const INPUT: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

fn fixture() -> (tempfile::TempDir, SqliteStore, rusqlite::Connection) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("sqlite");
    let store = SqliteStore::open(&path).unwrap();
    let now = "2026-11-23T00:00:00Z";
    store
        .create_workspace("workspace", "local-user", "/fixture", "policy", now)
        .unwrap();
    store
        .create_session("session", "workspace", "config", now, now)
        .unwrap();
    store
        .create_branch("branch", "session", None, "fork", "config", "{}", now)
        .unwrap();
    store
        .create_turn(
            "turn", "session", "branch", "input", "config", "{}", "{}", "{}", now,
        )
        .unwrap();
    let sql = rusqlite::Connection::open(path).unwrap();
    sql.execute(
        "UPDATE turns SET state='Running', state_version=7 WHERE turn_id='turn'",
        [],
    )
    .unwrap();
    (directory, store, sql)
}

#[test]
fn plugin_state_commit_waits_for_an_independent_sqlite_writer() {
    let (_directory, store, sql) = fixture();
    store
        .initialize_plugin_state(PIN, br#"{"count":0}"#)
        .unwrap();
    let call = PluginStateCall {
        pin: PIN,
        activation_revision: 2,
        turn_id: "turn",
        session_id: "session",
        turn_version: 7,
        key: "contended",
        input_sha256: INPUT,
    };
    let PluginStateCallPlan::Run(before) = store.plan_plugin_state_call(call).unwrap() else {
        panic!("expected dispatch")
    };
    sql.execute_batch("BEGIN IMMEDIATE").unwrap();
    let (entered, waiting) = mpsc::channel();
    let (send, receive) = mpsc::channel();
    let writer = std::thread::spawn(move || {
        let result = store.commit_plugin_state_call(
            call,
            &before,
            "committed",
            Some(br#"{"count":1}"#),
            || {
                let _ = entered.send(());
                true
            },
        );
        send.send(result).unwrap();
    });
    waiting.recv_timeout(Duration::from_secs(2)).unwrap();
    let blocked = receive.recv_timeout(Duration::from_millis(150));
    sql.execute_batch("ROLLBACK").unwrap();
    assert!(
        matches!(blocked, Err(mpsc::RecvTimeoutError::Timeout)),
        "{blocked:?}"
    );
    assert_eq!(
        receive
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap(),
        "committed"
    );
    writer.join().unwrap();
}

#[test]
fn plugin_state_publication_permit_lives_through_sqlite_commit() {
    struct ObserveAtRelease<'a>(&'a rusqlite::Connection);

    impl Drop for ObserveAtRelease<'_> {
        fn drop(&mut self) {
            // 独立连接只能看见已提交数据，许可释放不能早于 COMMIT。
            let count: i64 = self
                .0
                .query_row(
                    "SELECT COUNT(*) FROM plugin_state_call_receipts",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(count, 1);
        }
    }

    let (_directory, store, sql) = fixture();
    store
        .initialize_plugin_state(PIN, br#"{"count":0}"#)
        .unwrap();
    let call = PluginStateCall {
        pin: PIN,
        activation_revision: 2,
        turn_id: "turn",
        session_id: "session",
        turn_version: 7,
        key: "guarded",
        input_sha256: INPUT,
    };
    let PluginStateCallPlan::Run(before) = store.plan_plugin_state_call(call).unwrap() else {
        panic!("expected dispatch")
    };
    assert_eq!(
        store
            .commit_plugin_state_call_with_permit(
                call,
                &before,
                "committed",
                Some(br#"{"count":1}"#),
                || true,
                || Ok(ObserveAtRelease(&sql)),
            )
            .unwrap(),
        "committed"
    );
}

#[test]
fn plugin_state_call_checks_cas_and_replays_atomically() {
    let (_directory, store, sql) = fixture();
    let initial = store
        .initialize_plugin_state(PIN, br#"{"count":0}"#)
        .unwrap();
    let call = PluginStateCall {
        pin: PIN,
        activation_revision: 2,
        turn_id: "turn",
        session_id: "session",
        turn_version: 7,
        key: "tool-1",
        input_sha256: INPUT,
    };
    let other = PluginStateCall {
        key: "concurrent",
        ..call
    };
    let PluginStateCallPlan::Run(before) = store.plan_plugin_state_call(call).unwrap() else {
        panic!("expected fresh call")
    };
    assert_eq!(before.revision, 0);
    assert_eq!(before.state, initial);
    let first = store
        .commit_plugin_state_call(
            call,
            &before,
            "worker output",
            Some(br#"{"count":1}"#),
            || true,
        )
        .unwrap();
    assert_eq!(first, "worker output");
    assert_eq!(
        store.plan_plugin_state_call(call).unwrap(),
        PluginStateCallPlan::Replay(first)
    );
    assert!(
        store
            .commit_plugin_state_call(other, &before, "stale", Some(br#"{"count":2}"#), || true)
            .is_err()
    );
    assert_eq!(
        store
            .load_plugin_business_state(PIN)
            .unwrap()
            .unwrap()
            .revision,
        1
    );
    assert_eq!(store.load_plugin_state(PIN).unwrap(), Some(initial));
    assert!(
        store
            .plan_plugin_state_call(PluginStateCall {
                input_sha256: PIN.schema_sha256,
                ..call
            })
            .is_err()
    );
    let PluginStateCallPlan::Run(after) = store.plan_plugin_state_call(other).unwrap() else {
        panic!("expected uncommitted receipt")
    };
    assert!(
        store
            .commit_plugin_state_call(other, &after, "cancelled", None, || false)
            .is_err()
    );
    sql.execute(
        "UPDATE turns SET state='Cancelled', state_version=8 WHERE turn_id='turn'",
        [],
    )
    .unwrap();
    assert!(
        store
            .commit_plugin_state_call(other, &after, "stale turn", None, || true)
            .is_err()
    );
}

#[test]
fn result_receipt_failure_rolls_back_state_and_turn_purge_removes_receipt_only() {
    let (_directory, store, sql) = fixture();
    store
        .initialize_plugin_state(PIN, br#"{"count":0}"#)
        .unwrap();
    let call = PluginStateCall {
        pin: PIN,
        activation_revision: 0,
        turn_id: "turn",
        session_id: "session",
        turn_version: 7,
        key: "rollback",
        input_sha256: INPUT,
    };
    let PluginStateCallPlan::Run(before) = store.plan_plugin_state_call(call).unwrap() else {
        panic!("expected dispatch")
    };
    sql.execute_batch(
        "CREATE TRIGGER reject_output BEFORE INSERT ON plugin_state_call_receipts
                       BEGIN SELECT RAISE(ABORT,'fixture'); END;",
    )
    .unwrap();
    assert!(
        store
            .commit_plugin_state_call(
                call,
                &before,
                "uncommitted",
                Some(br#"{"count":1}"#),
                || true
            )
            .is_err()
    );
    assert_eq!(
        store.load_plugin_business_state(PIN).unwrap().unwrap(),
        before
    );
    sql.execute_batch("DROP TRIGGER reject_output; PRAGMA foreign_keys=ON;")
        .unwrap();
    store
        .commit_plugin_state_call(call, &before, "committed", Some(br#"{"count":1}"#), || true)
        .unwrap();
    sql.execute("UPDATE plugin_state_call_receipts SET output='damaged'", [])
        .unwrap();
    assert!(store.plan_plugin_state_call(call).is_err());
    sql.execute("DELETE FROM turns WHERE turn_id='turn'", [])
        .unwrap();
    assert_eq!(
        sql.query_row(
            "SELECT COUNT(*) FROM plugin_state_call_receipts",
            [],
            |row| row.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    assert_eq!(
        store
            .load_plugin_business_state(PIN)
            .unwrap()
            .unwrap()
            .revision,
        1
    );
}

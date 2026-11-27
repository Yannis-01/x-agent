//! 验证文件库对外查询与写入协调器分离。

use super::*;
use std::{sync::mpsc, thread, time::Duration};

#[test]
fn file_backed_event_query_reads_committed_data_while_writer_is_held() {
    let temporary = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(temporary.path().join("primary.sqlite")).unwrap();
    store
        .create_workspace("w", "owner", "resources/storage", "p", "now")
        .unwrap();
    store.create_session("s", "w", "p", "now", "now").unwrap();

    let reader = store.clone();
    let (result_tx, result_rx) = mpsc::channel();
    let writer = store.connection.lock().unwrap();
    writer
        .execute_batch("BEGIN IMMEDIATE; DELETE FROM sessions")
        .unwrap();
    let task = thread::spawn(move || {
        result_tx.send(reader.event_head("s")).unwrap();
    });
    let result = result_rx.recv_timeout(Duration::from_secs(2));
    writer.execute_batch("ROLLBACK").unwrap();
    drop(writer);
    task.join().unwrap();

    assert_eq!(result.expect("读请求不应等待写连接").unwrap(), Some(0));
}

#[test]
fn read_transaction_keeps_one_snapshot_across_a_concurrent_write() {
    let temporary = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(temporary.path().join("primary.sqlite")).unwrap();
    store
        .create_workspace("w", "owner", "resources/storage", "p", "now")
        .unwrap();
    store.create_session("s", "w", "p", "now", "now").unwrap();
    let find_sequence = |connection: &Connection| {
        connection.query_row(
            "SELECT COALESCE(MAX(sequence), 0) FROM events WHERE session_id = 's'",
            [],
            |row| row.get::<_, i64>(0),
        )
    };
    store
        .with_read_transaction(|transaction| {
            assert_eq!(find_sequence(transaction)?, 0);
            store.append_event("e", "s", None, "TurnStarted", 1, None, "", None, "now")?;
            assert_eq!(find_sequence(transaction)?, 0);
            Ok(())
        })
        .unwrap();
    assert_eq!(store.event_head("s").unwrap(), Some(1));
}

#[test]
fn event_head_batch_preserves_order_missing_sessions_and_committed_watermarks() {
    let store = SqliteStore::open_in_memory().unwrap();
    store
        .create_workspace("w", "owner", "resources/storage", "p", "now")
        .unwrap();
    for id in ["empty", "damaged"] {
        store.create_session(id, "w", "p", "now", "now").unwrap();
    }
    store
        .append_event(
            "event",
            "damaged",
            None,
            "TurnStarted",
            1,
            None,
            "",
            None,
            "now",
        )
        .unwrap();
    // 模拟已提交日志的物理尾部缺失，保留独立高水。
    store
        .connection
        .lock()
        .unwrap()
        .execute("DELETE FROM events WHERE session_id='damaged'", [])
        .unwrap();
    let sessions = ["deleted", "damaged", "empty", "damaged"];
    assert_eq!(
        store.event_heads(&sessions).unwrap(),
        [None, Some(1), Some(0), Some(1)]
    );
    assert_eq!(store.event_head("damaged").unwrap(), Some(1));
    assert!(store.event_heads(&[] as &[&str]).unwrap().is_empty());
    assert!(
        store
            .event_heads(&["empty"; MAX_EVENT_HEAD_BATCH + 1])
            .is_err()
    );
}

#[test]
fn file_read_handles_reject_writes_and_invalid_capacity_is_rejected_before_open() {
    let temporary = tempfile::tempdir().unwrap();
    let path = temporary.path().join("primary.sqlite");
    for limit in [0, 9] {
        assert!(matches!(
            SqliteStore::open_with_read_connections(&path, limit),
            Err(StorageError::InvalidReadConnectionLimit)
        ));
    }
    assert!(!path.exists());
    let store = SqliteStore::open_with_read_connections(&path, 1).unwrap();
    let write = store.with_read_connection(|connection| {
        Ok(connection.execute("PRAGMA user_version = 100", [])?)
    });
    assert!(matches!(
        write,
        Err(StorageError::Sqlite(rusqlite::Error::SqliteFailure(error, _)))
            if error.code == rusqlite::ErrorCode::ReadOnly
    ));
    assert_eq!(store.list_session_ids().unwrap(), Vec::<String>::new());
}

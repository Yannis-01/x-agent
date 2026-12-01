use super::*;
use std::sync::atomic::AtomicUsize;

#[test]
fn only_committed_events_wake_once_and_pending_survives_snapshot_failure() {
    let store = SqliteStore::open_in_memory()
        .unwrap()
        .with_snapshot_thresholds(2, 4096)
        .unwrap();
    let writer = store.connection.clone();
    let wakes = Arc::new(AtomicUsize::new(0));
    let observed = wakes.clone();
    let store = store
        .with_snapshot_commit_notifier(move || {
            assert!(writer.try_lock().is_ok(), "唤醒时必须释放写入锁");
            observed.fetch_add(1, Ordering::SeqCst);
        })
        .unwrap();
    store.create_legacy_local_session("session").unwrap();
    let failed: StorageResult<()> = store.with_transaction(|tx| {
        event(tx, "rolled-back")?;
        Err(StorageError::Conflict("test rollback".into()))
    });
    assert!(failed.is_err());
    assert!(store.pending_snapshot_sessions("").unwrap().is_empty());
    assert_eq!(wakes.load(Ordering::SeqCst), 0);

    store
        .with_connection(|db| {
            db.execute_batch(
                "CREATE TABLE snapshot_fixture_parent(id INTEGER PRIMARY KEY);
                 CREATE TABLE snapshot_fixture_child(
                     parent INTEGER REFERENCES snapshot_fixture_parent(id)
                     DEFERRABLE INITIALLY DEFERRED
                 );
                 CREATE TRIGGER fail_event_commit AFTER INSERT ON events
                 WHEN NEW.event_id = 'failed-commit' BEGIN
                     INSERT INTO snapshot_fixture_child VALUES(1);
                 END;",
            )?;
            Ok(())
        })
        .unwrap();
    let failed = store.with_durable_immediate_write_transaction(|tx| event(tx, "failed-commit"));
    assert!(failed.is_err());
    assert!(store.pending_snapshot_sessions("").unwrap().is_empty());
    assert_eq!(wakes.load(Ordering::SeqCst), 0);

    store
        .with_durable_immediate_write_transaction(|tx| {
            event(tx, "first")?;
            event(tx, "second")
        })
        .unwrap();
    assert_eq!(store.pending_snapshot_sessions("").unwrap(), ["session"]);
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    store
        .with_read_transaction(|tx| {
            assert_eq!(pending_head(tx, "session")?, Some(2));
            Ok(())
        })
        .unwrap();

    store
        .with_connection(|db| {
            db.execute_batch(
                "CREATE TRIGGER fail_snapshot BEFORE INSERT ON snapshots
                  BEGIN SELECT RAISE(ABORT, 'fixture'); END;",
            )?;
            Ok(())
        })
        .unwrap();
    assert!(store.check_pending_snapshot("session", "v1").is_err());
    assert_eq!(store.pending_snapshot_sessions("").unwrap(), ["session"]);
    store
        .with_connection(|db| {
            db.execute_batch("DROP TRIGGER fail_snapshot")?;
            Ok(())
        })
        .unwrap();
    assert!(store.check_pending_snapshot("session", "v1").unwrap());
    assert!(!store.check_pending_snapshot("session", "v1").unwrap());
    assert!(store.pending_snapshot_sessions("").unwrap().is_empty());
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    let stored = store
        .read_session_snapshot("session", None, "v1")
        .unwrap()
        .unwrap();
    assert_eq!(stored.snapshot.unwrap().last_sequence, 2);
}

#[test]
fn upgrading_and_reopening_keeps_preexisting_unchecked_event_heads() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("snapshots.sqlite");
    let store = SqliteStore::open(&path).unwrap();
    store.create_legacy_local_session("session").unwrap();
    store
        .with_transaction(|tx| event(tx, "preexisting"))
        .unwrap();
    drop(store);

    let previous = Connection::open(&path).unwrap();
    previous
        .execute_batch(
            "DROP TRIGGER events_snapshot_pending;
             DROP TABLE snapshot_pending_sessions;
             DELETE FROM _sqlx_migrations WHERE version=26;",
        )
        .unwrap();
    drop(previous);
    {
        let upgraded = SqliteStore::open(&path).unwrap();
        assert_eq!(upgraded.pending_snapshot_sessions("").unwrap(), ["session"]);
    }
    let restarted = SqliteStore::open(&path)
        .unwrap()
        .with_snapshot_thresholds(1, 4096)
        .unwrap();
    restarted.check_pending_snapshot("session", "v1").unwrap();
    assert!(restarted.pending_snapshot_sessions("").unwrap().is_empty());
    let snapshot = restarted
        .read_session_snapshot("session", None, "v1")
        .unwrap()
        .unwrap()
        .snapshot
        .unwrap();
    assert_eq!(snapshot.last_sequence, 1);
}

#[test]
fn obsolete_pending_head_does_not_survive_a_verified_check() {
    let store = SqliteStore::open_in_memory()
        .unwrap()
        .with_snapshot_thresholds(1, 4096)
        .unwrap();
    store.create_legacy_local_session("session").unwrap();
    store.with_transaction(|tx| event(tx, "retained")).unwrap();
    // 模拟离线修复后遗留的待检查序号。事件和已验证的实际序号保持一致。
    store
        .with_connection(|db| {
            db.execute("UPDATE snapshot_pending_sessions SET last_sequence=2", [])?;
            Ok(())
        })
        .unwrap();
    store.check_pending_snapshot("session", "v1").unwrap();
    assert!(store.pending_snapshot_sessions("").unwrap().is_empty());

    store
        .with_transaction(|tx| event(tx, "replacement"))
        .unwrap();
    store.check_pending_snapshot("session", "v1").unwrap();
    let latest = store
        .read_session_snapshot("session", None, "v1")
        .unwrap()
        .unwrap()
        .snapshot
        .unwrap();
    assert_eq!(latest.last_sequence, 2);
    assert!(store.pending_snapshot_sessions("").unwrap().is_empty());
}

fn event(tx: &Transaction<'_>, id: &str) -> StorageResult<()> {
    crate::storage::events::append_event_to(
        tx,
        id,
        "session",
        None,
        "Fixture",
        1,
        Some("{}"),
        "44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a",
        None,
        "2026-11-23T00:00:00Z",
    )
    .map(|_| ())
}

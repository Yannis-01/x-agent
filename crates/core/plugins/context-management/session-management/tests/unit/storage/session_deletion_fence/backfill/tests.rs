use crate::storage::{SessionDeletionFence, SqliteStore};

#[test]
fn scans_multiple_pages_of_even_expired_receipts_without_fencing_a_live_session() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("fence.sqlite");
    let store = SqliteStore::open_in_memory().unwrap();
    let now = "2026-11-22T00:00:00Z";
    store
        .create_workspace("w", "owner", "resources/storage", "p", now)
        .unwrap();
    store.create_session("reused", "w", "c", now, now).unwrap();
    store.with_connection(|db| {
            db.execute_batch(
                "WITH RECURSIVE ids(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM ids WHERE n < 300)
                 INSERT INTO session_delete_receipts
                 SELECT printf('deleted-%04d', n), 'prior', zeroblob(32), 1, 1 FROM ids;
                 INSERT INTO session_delete_receipts VALUES('reused', 'prior', zeroblob(32), 1, 1);",
            )?;
            Ok(())
        }).unwrap();
    let fence = SessionDeletionFence::open(&path).unwrap();
    fence.backfill_from_primary(&store).unwrap();
    drop(fence);
    let fence = SessionDeletionFence::open(&path).unwrap();
    assert!(fence.allows_automatic_recovery().unwrap());
    assert!(fence.contains("deleted-0001").unwrap());
    assert!(fence.contains("deleted-0300").unwrap());
    assert!(!fence.contains("reused").unwrap());
    assert!(store.session_exists("reused").unwrap());
}

#[test]
fn a_failed_import_remains_incomplete_across_restart_until_a_healthy_primary_resumes_it() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("fence.sqlite");
    let broken = SqliteStore::open_in_memory().unwrap();
    broken
        .with_connection(|db| {
            db.execute_batch("DROP TABLE session_delete_receipts")?;
            Ok(())
        })
        .unwrap();
    let fence = SessionDeletionFence::open(&path).unwrap();
    assert!(fence.backfill_from_primary(&broken).is_err());
    drop(fence);

    let live = SqliteStore::open_in_memory().unwrap();
    let resumed = SessionDeletionFence::open(&path).unwrap();
    assert!(!resumed.allows_automatic_recovery().unwrap());
    resumed.backfill_from_primary(&live).unwrap();
    assert!(resumed.allows_automatic_recovery().unwrap());
}

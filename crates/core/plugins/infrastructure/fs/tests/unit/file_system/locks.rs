//! A cancelled caller leaves the lock queue without waiting for the holder.

use super::*;
use core_contracts::fs::FsErrorCode;

#[test]
fn the_last_reservation_removes_the_entry_before_its_arc_drops() {
    let locks = TargetLocks::default();
    let key = FsTargetKey::new("/tmp/note.txt");
    let first = locks.reserve(&key);
    let last = locks.reserve(&key);
    let retained_reference = first.lock.clone();

    drop(first);
    assert_eq!(locks.0.lock().unwrap().len(), 1);
    drop(last);
    assert!(locks.0.lock().unwrap().is_empty());
    assert!(!Arc::ptr_eq(&retained_reference, &locks.reserve(&key).lock));
}

#[tokio::test]
async fn a_cancelled_waiter_leaves_the_queue_and_keeps_the_table_clean() {
    let locks = TargetLocks::default();
    let key = FsTargetKey::new("/tmp/note.txt");
    let held = locks
        .acquire(&key, &CancellationToken::new())
        .await
        .unwrap();

    let signal = CancellationToken::new();
    signal.cancel();
    let error = tokio::time::timeout(Duration::from_secs(1), locks.acquire(&key, &signal))
        .await
        .expect("a cancelled waiter must not wait for the holder")
        .err()
        .expect("a cancelled waiter must not acquire the lock");
    assert_eq!(error.code, FsErrorCode::Aborted);
    drop(held);
    assert!(locks.0.lock().unwrap().is_empty());

    let _again = locks
        .acquire(&key, &CancellationToken::new())
        .await
        .unwrap();
}

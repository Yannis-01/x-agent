use super::*;
use codeagent_plugin_session_management::storage::{SessionDeletion, SqliteStore};

#[test]
fn deletion_invalidates_pre_delete_backup_positions_immediately() {
    let root = tempfile::tempdir().unwrap();
    let store = SqliteStore::open_in_memory().unwrap();
    let fence = SessionDeletionFence::open(&root.path().join("fences.sqlite")).unwrap();
    let status = BackupStatus::default().with_deletion_fence(fence.clone());
    let now = "2026-11-22T00:00:00Z";
    store.create_workspace("w", "owner", ".", "p", now).unwrap();
    store.create_session("deleted", "w", "c", now, now).unwrap();
    store.create_session("living", "w", "c", now, now).unwrap();
    let backup = store
        .create_backup(root.path().join("before.sqlite"))
        .unwrap();
    status.record(backup.clone());
    status.record_wal_base(backup.clone());
    assert!(status.completed_at().is_some());
    let mut before_deletion = status.position();
    assert_eq!(before_deletion.recoverable_sequence("living"), Some(0));

    let command = SessionDeletion {
        session_id: "deleted",
        owner_id: "owner",
        expected_version: 0,
        request_id: "confirm",
        idempotency_key: "confirm",
    };
    store.prepare_session_deletion(command, &[3; 32]).unwrap();
    store
        .confirm_session_deletion_with_fence(command, &[3; 32], now, &[], &fence)
        .unwrap();
    assert!(status.completed_at().is_none());
    assert!(status.position().wal_base.is_none());
    before_deletion.retain_eligible(&status);
    assert_eq!(before_deletion.recoverable_sequence("living"), None);

    let new = store
        .create_backup(root.path().join("after.sqlite"))
        .unwrap();
    status.record(new.clone());
    status.record_wal_base(new.clone());
    let (finish, delayed) = std::sync::mpsc::channel();
    let old_scan = status.clone();
    let publisher = std::thread::spawn(move || {
        delayed.recv().unwrap();
        old_scan.record(backup.clone());
        old_scan.record_wal_base(backup);
    });
    finish.send(()).unwrap();
    publisher.join().unwrap();
    assert_eq!(status.completed_at(), Some(new.completed_at_unix_seconds));
    assert_eq!(status.position().full.unwrap().sha256, new.sha256);
    assert_eq!(status.position().wal_base.unwrap().sha256, new.sha256);
}

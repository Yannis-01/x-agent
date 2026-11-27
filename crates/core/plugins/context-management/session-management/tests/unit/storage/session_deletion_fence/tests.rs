use super::*;
use crate::storage::{SessionDeletion, SqliteStore};

#[test]
fn retention_checks_and_removal_are_atomic_with_respect_to_a_new_fence() {
    let root = tempfile::tempdir().unwrap();
    let fence = SessionDeletionFence::open(&root.path().join("fences.sqlite")).unwrap();
    let store = SqliteStore::open_in_memory().unwrap();
    let now = "2026-11-22T00:00:00Z";
    store
        .create_workspace("w", "owner", "resources/storage", "p", now)
        .unwrap();
    store.create_session("session", "w", "c", now, now).unwrap();
    let manifest = store
        .create_backup(root.path().join("active.sqlite"))
        .unwrap();
    let pending_deletion = fence.clone();
    let completed = fence.with_verified_retention(&manifest, None, || {
        std::thread::spawn(move || {
            assert!(matches!(
                pending_deletion.0.try_lock(),
                Err(std::sync::TryLockError::WouldBlock)
            ));
        })
        .join()
        .unwrap();
        true
    });
    assert_eq!(completed, Some(true));
    fence.record("session").unwrap();
    assert!(
        fence
            .with_verified_retention(&manifest, None, || panic!(
                "fenced image cannot authorize retention"
            ))
            .is_none()
    );
}

#[test]
fn restart_keeps_the_fence_if_confirmed_primary_commit_fails() {
    let root = tempfile::tempdir().unwrap();
    let fence_path = root.path().join("fences.sqlite");
    let fence = SessionDeletionFence::open(&fence_path).unwrap();
    let store = SqliteStore::open_in_memory().unwrap();
    let now = "2026-11-22T00:00:00Z";
    store
        .create_workspace("w", "owner", "resources/storage", "p", now)
        .unwrap();
    store.create_session("session", "w", "c", now, now).unwrap();
    // 延迟外键使删除 SQL 成功，但在护栏提交后的主库 COMMIT 处失败。
    store
        .with_connection(|db| {
            db.execute_batch(
                "CREATE TABLE broken_commit (missing_session TEXT REFERENCES sessions(session_id)
             DEFERRABLE INITIALLY DEFERRED);
             CREATE TRIGGER fail_delete_commit AFTER DELETE ON sessions BEGIN
                 INSERT INTO broken_commit VALUES ('missing');
             END;",
            )?;
            Ok(())
        })
        .unwrap();
    let command = SessionDeletion {
        session_id: "session",
        owner_id: "owner",
        expected_version: 0,
        request_id: "request",
        idempotency_key: "key",
    };
    let expected = [7_u8; 32];
    store.prepare_session_deletion(command, &expected).unwrap();
    assert!(
        store
            .confirm_session_deletion_with_fence(command, &[0; 32], now, &[], &fence)
            .is_err()
    );
    assert!(!fence.contains("session").unwrap());
    assert!(
        store
            .confirm_session_deletion_with_fence(command, &expected, now, &[], &fence)
            .is_err()
    );
    assert!(store.session_exists("session").unwrap());

    drop(fence);
    let reopened = SessionDeletionFence::open(&fence_path).unwrap();
    let deleted = reopened.known_deletions().unwrap();
    assert!(reopened.contains("session").unwrap());
    assert!(
        !store
            .with_connection(|db| deleted.excludes_image(db))
            .unwrap()
    );
    store
        .with_connection(|db| {
            db.execute_batch("DROP TRIGGER fail_delete_commit")?;
            Ok(())
        })
        .unwrap();
    store
        .confirm_session_deletion_with_fence(command, &expected, now, &[], &reopened)
        .unwrap();
    assert!(
        store
            .with_connection(|db| deleted.excludes_image(db))
            .unwrap()
    );
}

#[test]
fn refuses_to_recreate_a_damaged_fence() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("fences.sqlite");
    let fence = SessionDeletionFence::open(&path).unwrap();
    fence.record("session").unwrap();
    drop(fence);
    fs::write(&path, []).unwrap();
    assert!(SessionDeletionFence::open(&path).is_err());
    assert_eq!(fs::metadata(path).unwrap().len(), 0);
}

#[test]
fn a_valid_receipt_can_backfill_only_an_absent_session() {
    let root = tempfile::tempdir().unwrap();
    let fence = SessionDeletionFence::open(&root.path().join("fences.sqlite")).unwrap();
    let store = SqliteStore::open_in_memory().unwrap();
    let now = "2026-11-22T00:00:00Z";
    store
        .create_workspace("w", "owner", "resources/storage", "p", now)
        .unwrap();
    let token = [1; 32];
    for id in ["absent", "reused"] {
        let command = SessionDeletion {
            session_id: id,
            owner_id: "owner",
            expected_version: 0,
            request_id: id,
            idempotency_key: id,
        };
        store.create_session(id, "w", "c", now, now).unwrap();
        store.prepare_session_deletion(command, &token).unwrap();
        store
            .confirm_session_deletion(command, &token, now)
            .unwrap();
        if id == "reused" {
            // 模拟人工导入缺少约束的旧库，旧回执不能掩盖同名会话。
            store
                .with_connection(|db| {
                    db.execute_batch("DROP TRIGGER prevent_deleted_session_identity_reuse")?;
                    Ok(())
                })
                .unwrap();
            store.create_session(id, "w", "c", now, now).unwrap();
        }
        let result = store.confirm_session_deletion_with_fence(command, &token, now, &[], &fence);
        if id == "absent" {
            assert!(result.unwrap().replayed);
            assert!(fence.contains(id).unwrap());
        } else {
            assert!(matches!(result, Err(StorageError::NotFound(_))));
            assert!(!fence.contains(id).unwrap());
            assert!(store.session_exists(id).unwrap());
        }
    }
}

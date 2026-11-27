//! 生产删除适配器的预览、暂存、持久提交及护栏重放。

use codeagent_plugin_session_management::storage::{
    SessionDeletionFence, SqliteSessionDeletionStore, SqliteStore,
};
use core_contracts::{SessionDeletion, SessionDeletionError, SessionDeletionStore};
use std::sync::Arc;

#[test]
fn staged_deletion_writes_fence_only_on_valid_confirmation_and_preserves_replay() {
    const NOW: &str = "2026-11-22T00:00:00Z";
    let data = tempfile::tempdir().unwrap();
    let store = Arc::new(SqliteStore::open_in_memory().unwrap());
    let fence = SessionDeletionFence::open(&data.path().join("fences.sqlite")).unwrap();
    let backend = SqliteSessionDeletionStore::new(
        store.clone(),
        data.path().to_owned(),
        fence.clone(),
        16 * 1024,
    );
    store
        .create_workspace("workspace", "owner", "resources/storage", "policy", NOW)
        .unwrap();
    store
        .create_session(
            "session",
            "workspace",
            "config",
            "2027-02-20T00:00:00Z",
            NOW,
        )
        .unwrap();
    let command = SessionDeletion {
        session_id: "session",
        owner_id: "owner",
        expected_version: 0,
        request_id: "delete-r",
        idempotency_key: "delete-k",
    };
    let unauthorized = SessionDeletion {
        owner_id: "other",
        ..command
    };
    assert!(matches!(
        backend.preview(unauthorized, [42; 32]),
        Err(SessionDeletionError::NotFound)
    ));
    assert_eq!(backend.preview(command, [42; 32]).unwrap().state_version, 0);
    let bad = backend.stage_confirmation(command, [5; 32]).unwrap();
    assert!(matches!(bad(), Err(SessionDeletionError::Conflict)));
    let commit = backend.stage_confirmation(command, [42; 32]).unwrap();
    assert!(store.owns_session("owner", "session").unwrap());
    assert!(!fence.contains("session").unwrap());
    let receipt = commit().unwrap();
    assert!(!receipt.replayed);
    assert_eq!(receipt.state_version, 1);
    assert!(!store.owns_session("owner", "session").unwrap());
    assert!(fence.contains("session").unwrap());
    assert!(matches!(
        backend.stage_confirmation(unauthorized, [42; 32]).unwrap()(),
        Err(SessionDeletionError::NotFound)
    ));
    let replay = backend.stage_confirmation(command, [42; 32]).unwrap()().unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.state_version, receipt.state_version);
}

//! 检查分支写事务在读取原命令证据前核对主体。

use codeagent_plugin_session_management::storage::SqliteStore;
use core_contracts::{BranchCreateError, SessionBranchCommand, SessionBranchWriter};

#[test]
fn branch_creation_binds_receipt_to_session_owner_and_preserves_recovery_gate() {
    const NOW: &str = "2026-11-22T00:00:00Z";
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("data.sqlite");
    let store = SqliteStore::open(&database).unwrap();
    store
        .create_workspace("workspace", "owner", "resources/storage", "local", NOW)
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
    let command = SessionBranchCommand {
        session_id: "session",
        owner_id: Some("owner"),
        branch_id: "new",
        parent_branch_id: None,
        fork_event_id: None,
    };
    let unauthorized = SessionBranchCommand {
        owner_id: Some("different-owner"),
        ..command
    };
    assert_eq!(
        store.create_checked_branch(unauthorized),
        Err(BranchCreateError::NotFound)
    );
    assert!(store.read_events("session", 0, 4).unwrap().is_empty());
    store.create_checked_branch(command).unwrap();
    assert_eq!(
        store.create_checked_branch(unauthorized),
        Err(BranchCreateError::NotFound)
    );
    store.create_checked_branch(command).unwrap();
    let events = store.read_events("session", 0, 4).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event_type, "BranchCreated");
    rusqlite::Connection::open(database)
        .unwrap()
        .execute(
            "UPDATE sessions SET state = 'RecoveryError' WHERE session_id = 'session'",
            [],
        )
        .unwrap();
    assert_eq!(
        store.create_checked_branch(SessionBranchCommand {
            branch_id: "later",
            ..command
        }),
        Err(BranchCreateError::RecoveryRequired)
    );
    store.create_checked_branch(command).unwrap();
}

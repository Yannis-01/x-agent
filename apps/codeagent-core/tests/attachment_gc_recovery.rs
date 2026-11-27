//! 主库启动在数据目录实例锁内恢复附件回收队列。

use codeagent_plugin_session_management::storage::SqliteStore;
use core_bootstrap::LocalService;
use std::fs;

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
#[path = "attachment_gc_recovery/scheduled.rs"]
mod scheduled;

#[tokio::test]
async fn startup_requeues_interrupted_gc_and_preserves_the_attachment_file() {
    const NOW: &str = "2026-11-22T00:00:00Z";
    const DIGEST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let directory = tempfile::tempdir().unwrap();
    let database_dir = directory.path().join("db");
    let attachment_dir = directory.path().join("attachments");
    fs::create_dir(&database_dir).unwrap();
    fs::create_dir(&attachment_dir).unwrap();
    let database = database_dir.join("codeagent.sqlite");
    let reference = format!("attachments/{DIGEST}");
    let file = directory.path().join(&reference);
    fs::write(&file, "local test fixture").unwrap();
    {
        let store = SqliteStore::open(&database).unwrap();
        store
            .create_workspace(
                "w",
                "owner",
                "../../crates/core/runtime/bootstrap",
                "p",
                NOW,
            )
            .unwrap();
        store.create_session("s", "w", "p", NOW, NOW).unwrap();
        store
            .create_attachment("a", "owner", &reference, DIGEST, 18, "text/plain", NOW)
            .unwrap();
        store
            .add_attachment_reference("a", "s", None, None, "message", NOW)
            .unwrap();
        store
            .remove_attachment_reference("a", "s", "message", NOW)
            .unwrap();
        assert!(store.claim_attachment_gc(NOW).unwrap().is_some());
    }

    let _service = LocalService::open(directory.path(), "127.0.0.1:0".parse().unwrap(), "launcher")
        .await
        .unwrap();
    let observed = rusqlite::Connection::open(database).unwrap();
    let state: String = observed
        .query_row("SELECT state FROM attachment_gc_jobs", [], |row| row.get(0))
        .unwrap();
    assert_eq!(state, "Pending");
    assert_eq!(fs::read_to_string(file).unwrap(), "local test fixture");
}

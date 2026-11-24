//! SQLite Schema、约束和初始化测试。

use super::*;
use rusqlite::params;

#[test]
fn initializes_sqlite_pragmas_and_core_tables() {
    let store = SqliteStore::open_in_memory().unwrap();
    store
        .with_connection(|connection| {
            let journal: String =
                connection.query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
            assert_eq!(journal.to_lowercase(), "memory");
            let foreign_keys: i64 =
                connection.query_row("PRAGMA foreign_keys", [], |row| row.get(0))?;
            assert_eq!(foreign_keys, 1);
            let count: i64 = connection.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='events'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(count, 1);
            for table in [
                "workspaces",
                "sessions",
                "session_branches",
                "messages",
                "turns",
                "queue_entries",
                "invocations",
                "events",
                "event_cursors",
                "snapshots",
                "checkpoints",
                "attachments",
                "attachment_references",
                "attachment_gc_jobs",
                "devices",
                "access_tokens",
                "config_snapshots",
                "plugin_versions",
                "plugin_packages",
                "plugin_revocations",
                "approval_requests",
                "notifications",
                "notification_acknowledgements",
                "audit_records",
                "memory_documents",
            ] {
                let exists: i64 = connection.query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1",
                    params![table],
                    |row| row.get(0),
                )?;
                assert_eq!(exists, 1, "missing table {table}");
            }
            let fts_exists: i64 = connection.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name='memory_documents_fts'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(fts_exists, 1);
            let plugin_package_fks: i64 = connection.query_row(
                "SELECT COUNT(*) FROM pragma_foreign_key_list('plugin_packages')",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(plugin_package_fks, 2);
            let revocation_fks: i64 = connection.query_row(
                "SELECT COUNT(*) FROM pragma_foreign_key_list('plugin_revocations')",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(revocation_fks, 2);
            Ok(())
        })
        .unwrap();
}

#[test]
fn foreign_key_violation_is_typed_as_conflict() {
    let store = SqliteStore::open_in_memory().unwrap();
    let result = store.create_session(
        "orphan-session",
        "missing-workspace",
        "config",
        "2027-02-20T00:00:00Z",
        "2026-11-22T00:00:00Z",
    );
    assert!(matches!(result, Err(StorageError::Conflict(_))));
}

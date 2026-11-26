//! FTS5 记忆文档测试。

use super::*;

#[test]
fn memory_documents_are_searchable_and_soft_deleted() {
    let store = SqliteStore::open_in_memory().unwrap();
    store
        .create_workspace("w", "u", "/workspace", "p", "2026-11-22T00:00:00Z")
        .unwrap();
    store
        .create_session(
            "s",
            "w",
            "c",
            "2027-02-20T00:00:00Z",
            "2026-11-22T00:00:00Z",
        )
        .unwrap();
    store
        .insert_memory_document(
            "doc-1",
            "u",
            "w",
            Some("s"),
            "session_summary",
            "Rust runtime recovery and plugin execution",
            "digest-1",
            "v1",
            "2026-11-22T00:00:00Z",
        )
        .unwrap();
    let results = store.search_memory("u", "recovery", 10).unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].document_id, "doc-1");
    store
        .delete_memory_document("doc-1", "2026-11-23T00:00:00Z")
        .unwrap();
    store
        .delete_memory_document("doc-1", "2026-11-23T00:00:00Z")
        .unwrap();
    assert!(store.search_memory("u", "recovery", 10).unwrap().is_empty());
    let indexed = store
        .with_connection(|connection| {
            Ok(connection.query_row(
                "SELECT COUNT(*) FROM memory_documents_fts WHERE memory_documents_fts MATCH 'recovery'",
                [],
                |row| row.get::<_, i64>(0),
            )?)
        })
        .unwrap();
    assert_eq!(indexed, 0);
}

#[test]
fn cancelled_memory_query_releases_the_connection_progress_handler() {
    verify_cancelled_memory_query(SqliteStore::open_in_memory().unwrap());
}

#[test]
fn cancelled_memory_query_returns_the_reader_to_the_pool() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("memory.sqlite");
    verify_cancelled_memory_query(SqliteStore::open_with_read_connections(path, 1).unwrap());
}

fn verify_cancelled_memory_query(store: SqliteStore) {
    let now = "2026-11-22T00:00:00Z";
    store
        .create_workspace("w", "u", "/workspace", "p", now)
        .unwrap();
    for number in 0..128 {
        let id = format!("doc-{number}");
        store
            .insert_memory_document(&id, "u", "w", None, "fact", "recovery", &id, "v1", now)
            .unwrap();
    }
    let scope = MemoryScope {
        owner_id: "u",
        workspace_id: "w",
        session_id: None,
    };
    let mut started = false;
    let interrupted = store.search_memory_in_scope(scope, "recovery", 4, 16, move || {
        // 允许进入查询，在 SQLite 首次报告进度时取消。
        std::mem::replace(&mut started, true)
    });
    assert!(matches!(
        interrupted,
        Err(StorageError::Sqlite(rusqlite::Error::SqliteFailure(error, _)))
            if error.code == rusqlite::ErrorCode::OperationInterrupted
    ));
    // 复用原连接后的普通读取应成功，上一轮的持续取消条件已经释放。
    assert_eq!(store.search_memory("u", "recovery", 4).unwrap().len(), 4);
}

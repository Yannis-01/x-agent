use super::*;
use crate::resource::{Medium, ResourceRegistry};
use storage_contracts::storage::DbFilter;

/// 直接检查实际受管理的连接，避免另开指向同一 inode 的文件描述符。
#[test]
fn ut_database_applies_all_durability_pragmas() {
    for (mode, expected) in [
        (SqliteJournalMode::Wal, "wal"),
        (SqliteJournalMode::Delete, "delete"),
        (SqliteJournalMode::Truncate, "truncate"),
        (SqliteJournalMode::Persist, "persist"),
    ] {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("pragmas.sqlite");
        let target = BoundTarget::open(path.clone()).unwrap();
        let config = StorageConfig {
            sqlite_journal_mode: mode,
            sqlite_busy_timeout_ms: 1234,
            ..StorageConfig::default()
        };
        let db = open(&target, path, &config).unwrap();
        let journal: String = db
            .pragma_query_value(None, "journal_mode", |row| row.get(0))
            .unwrap();
        let sync: u8 = db
            .pragma_query_value(None, "synchronous", |row| row.get(0))
            .unwrap();
        let keys: bool = db
            .pragma_query_value(None, "foreign_keys", |row| row.get(0))
            .unwrap();
        let trusted: bool = db
            .pragma_query_value(None, "trusted_schema", |row| row.get(0))
            .unwrap();
        let busy: u32 = db
            .pragma_query_value(None, "busy_timeout", |row| row.get(0))
            .unwrap();
        let cache: i64 = db
            .pragma_query_value(None, "cache_size", |row| row.get(0))
            .unwrap();
        assert_eq!(journal, expected);
        assert_eq!(sync, 2);
        assert!(keys);
        assert!(!trusted);
        assert_eq!(busy, 1234);
        assert_eq!(cache, -256);
        db.close().unwrap();
    }
}

/// 单元测试：页缓存上限按配置生效于受管理连接。
#[test]
fn ut_database_applies_configured_page_cache_cap() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("cache.sqlite");
    let target = BoundTarget::open(path.clone()).unwrap();
    let config = StorageConfig {
        sqlite_cache_size_kib: 256,
        ..StorageConfig::default()
    };
    let db = open(&target, path, &config).unwrap();
    let cache: i64 = db
        .pragma_query_value(None, "cache_size", |row| row.get(0))
        .unwrap();
    assert_eq!(cache, -256);
    db.close().unwrap();
}

/// 单元测试：原生 SQLite 提交失败后，全部受管理借用均进入故障隔离。
#[tokio::test]
async fn ut_database_unknown_result_quarantines_all_borrows() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("data.sqlite");
    let target = BoundTarget::open(path.clone()).unwrap();
    let config = StorageConfig::default();
    let registry = ResourceRegistry::new();
    let gate = OperationGate::new(&config);
    let entry = registry
        .acquire(target.key(Medium::Database).unwrap())
        .unwrap();
    let slot = gate.begin_open(&entry).unwrap();
    let (worker, ready) = Worker::start(target, path, config.clone(), slot, gate, entry).unwrap();
    ready.await.unwrap().unwrap();
    let first = worker.borrow(config.clone()).unwrap();
    let second = worker.borrow(config).unwrap();

    let activity = DetachedWrites::default();
    let response = worker
        .submit(0, activity.admit().unwrap(), |db| {
            db.execute_batch(
                "CREATE TABLE parent(id INTEGER PRIMARY KEY);
             CREATE TABLE child(id INTEGER REFERENCES parent(id) DEFERRABLE INITIALLY DEFERRED);",
            )
            .unwrap();
            super::super::transaction::run(db, |db| {
                db.execute("INSERT INTO child VALUES (7)", []).unwrap();
                Ok(())
            })
        })
        .unwrap();
    assert!(matches!(
        response.await.unwrap(),
        Err(StorageError::UnknownState {
            stage: StorageStage::Commit,
            ..
        })
    ));
    for handle in [&first, &second] {
        assert!(matches!(
            handle.db_count("parent".into(), DbFilter::default()).await,
            Err(StorageError::ResourceFaulted)
        ));
    }
    first.close().await.unwrap();
    second.close().await.unwrap();
    worker.drain().await.unwrap();
}

use codeagent_plugin_storage::{DESCRIPTOR, Factory, PLUGIN_ID};
use codeagent_plugin_storage::{SqliteJournalMode, StorageConfig};
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc};
use storage_contracts::services::StorageService;
use storage_contracts::storage::{
    DatabaseBackend, DatabaseHandle, DatabaseOpener, DbFilter, DbRecord, DbSchema, DbValue,
    DbWriteOperation, FileBackend, JsonlBackend, JsonlRepairReport, OrderDirection, RecordUpdater,
    StorageError, StorageFuture,
};

#[test]
fn storage_uses_its_independent_logical_descriptor() {
    assert_eq!(PLUGIN_ID, "storage");
    assert_eq!(DESCRIPTOR.domain, "infrastructure");
    assert_eq!(DESCRIPTOR.crate_name, Some("codeagent_plugin_storage"));
    assert!(DESCRIPTOR.delivered);
    assert_eq!(Factory.descriptor(), DESCRIPTOR);
}

/// 集成验收：技术配置默认值及无效限额的拒绝。
///
/// # 测试步骤
/// 核验默认超时及支持的日志模式，再确认配置为零、
/// 溢出或相互矛盾的限额时，会在运行时打开任何资源之前拒绝配置。
#[test]
fn sdv_storage_config_validation() {
    let defaults = StorageConfig::default();
    assert_eq!(defaults.jsonl_lock_timeout_ms, 5000);
    assert_eq!(defaults.sqlite_busy_timeout_ms, 5000);
    assert_eq!(defaults.jsonl_flush_interval_ms, 100);
    assert_eq!(defaults.sqlite_journal_mode, SqliteJournalMode::Wal);
    assert_eq!(defaults.sqlite_cache_size_kib, 256);
    for (serialized, sqlite_journal_mode) in [
        ("wal", SqliteJournalMode::Wal),
        ("delete", SqliteJournalMode::Delete),
        ("truncate", SqliteJournalMode::Truncate),
        ("persist", SqliteJournalMode::Persist),
    ] {
        let config: StorageConfig =
            serde_json::from_value(json!({"sqlite_journal_mode": serialized})).unwrap();
        assert_eq!(config.sqlite_journal_mode, sqlite_journal_mode);
        assert_eq!(config.jsonl_lock_timeout_ms, 5000);
        config.validate().unwrap();
    }
    for unsupported in ["off", "memory", "custom"] {
        assert!(
            serde_json::from_value::<StorageConfig>(json!({"sqlite_journal_mode": unsupported}))
                .is_err()
        );
    }
    let tuned: StorageConfig =
        serde_json::from_value(json!({"sqlite_cache_size_kib": 1024})).unwrap();
    assert_eq!(tuned.sqlite_cache_size_kib, 1024);
    tuned.validate().unwrap();
    for unsupported in [0, 63, 1_048_577] {
        let config: StorageConfig =
            serde_json::from_value(json!({"sqlite_cache_size_kib": unsupported})).unwrap();
        assert!(config.validate().is_err());
    }
    assert_eq!(
        serde_json::from_value::<OrderDirection>(json!("asc")).unwrap(),
        OrderDirection::Asc
    );
    assert_eq!(
        serde_json::from_value::<OrderDirection>(json!("desc")).unwrap(),
        OrderDirection::Desc
    );
    assert!(serde_json::from_value::<OrderDirection>(json!("sideways")).is_err());
    for invalid in [
        StorageConfig {
            jsonl_lock_timeout_ms: 0,
            ..defaults.clone()
        },
        StorageConfig {
            jsonl_lock_timeout_ms: u64::MAX,
            ..defaults.clone()
        },
        StorageConfig {
            sqlite_busy_timeout_ms: i32::MAX as u64 + 1,
            ..defaults.clone()
        },
        StorageConfig {
            max_queued_bytes_total: 1,
            ..defaults.clone()
        },
        StorageConfig {
            max_file_write_bytes: 67_108_865,
            ..defaults.clone()
        },
        StorageConfig {
            max_transaction_operations: 0,
            ..defaults
        },
    ] {
        assert!(invalid.validate().is_err(), "{invalid:?}");
    }
}

struct DatabaseProbe(bool);
struct DatabaseBorrow;
struct JsonlProbe(u64);
struct FileProbe(u8);

impl DatabaseOpener for DatabaseProbe {
    fn open_database(&self, path: PathBuf) -> StorageFuture<'_, DatabaseHandle> {
        assert_eq!(path, PathBuf::from("db"));
        let result = if self.0 {
            Err(StorageError::ResourceBusy)
        } else {
            Ok(DatabaseHandle::new(Arc::new(DatabaseBorrow)))
        };
        Box::pin(std::future::ready(result))
    }
}

impl DatabaseBackend for DatabaseBorrow {
    fn db_ensure_schema(&self, _: DbSchema) -> StorageFuture<'_, ()> {
        panic!("this probe does not initialize a schema")
    }

    fn db_insert(&self, _: String, _: DbRecord) -> StorageFuture<'_, ()> {
        panic!("this probe does not insert directly")
    }

    fn db_upsert(&self, table: String, record: DbRecord) -> StorageFuture<'_, u64> {
        assert_eq!(table, "sample");
        assert_eq!(record, DbRecord::from([("id".into(), DbValue::Integer(7))]));
        Box::pin(std::future::ready(Ok(1)))
    }

    fn db_query(&self, table: String, filter: DbFilter) -> StorageFuture<'_, Vec<DbRecord>> {
        assert_eq!(table, "sample");
        assert_eq!(filter.limit, Some(1));
        Box::pin(std::future::ready(Ok(vec![DbRecord::from([
            ("optional".into(), DbValue::Null),
            ("minimum".into(), DbValue::Integer(i64::MIN)),
            ("maximum".into(), DbValue::Integer(i64::MAX)),
            ("rate".into(), DbValue::Real(1.25)),
            ("text".into(), DbValue::Text("雪".into())),
            ("bytes".into(), DbValue::Blob(vec![0, 128, 255])),
        ])])))
    }

    fn db_count(&self, _: String, _: DbFilter) -> StorageFuture<'_, u64> {
        panic!("this probe does not count records")
    }

    fn db_update(&self, _: String, _: DbFilter, _: DbRecord) -> StorageFuture<'_, u64> {
        panic!("this probe does not update directly")
    }

    fn db_update_atomic(
        &self,
        _: String,
        _: DbFilter,
        _: RecordUpdater,
    ) -> StorageFuture<'_, DbRecord> {
        panic!("this probe does not update directly")
    }

    fn db_delete(&self, _: String, _: DbFilter) -> StorageFuture<'_, u64> {
        panic!("this probe does not delete directly")
    }

    fn db_transaction(&self, operations: Vec<DbWriteOperation>) -> StorageFuture<'_, Vec<u64>> {
        assert_eq!(
            operations,
            [
                DbWriteOperation::Insert {
                    table: "sample".into(),
                    record: DbRecord::from([("id".into(), DbValue::Integer(7))]),
                },
                DbWriteOperation::Delete {
                    table: "sample".into(),
                    filter: DbFilter {
                        eq: vec![("id".into(), DbValue::Integer(8))],
                        ..DbFilter::default()
                    },
                },
            ]
        );
        Box::pin(std::future::ready(Ok(vec![1, 0])))
    }

    fn close(&self) -> StorageFuture<'_, ()> {
        Box::pin(std::future::ready(Ok(())))
    }
}

impl JsonlBackend for JsonlProbe {
    fn append_jsonl(&self, path: PathBuf, entry: Value) -> StorageFuture<'_, ()> {
        assert_eq!(path, PathBuf::from("log"));
        assert_eq!(entry, json!({"n": 3}));
        Box::pin(std::future::ready(Ok(())))
    }
    fn read_jsonl(
        &self,
        path: PathBuf,
        offset: u64,
        limit: usize,
    ) -> StorageFuture<'_, Vec<Value>> {
        assert_eq!(path, PathBuf::from("log"));
        assert_eq!((offset, limit), (2, 1));
        Box::pin(std::future::ready(Ok(vec![json!(self.0)])))
    }
    fn flush_jsonl(&self, path: PathBuf) -> StorageFuture<'_, ()> {
        assert_eq!(path, PathBuf::from("log"));
        Box::pin(std::future::ready(Ok(())))
    }
    fn close_jsonl(&self, path: PathBuf) -> StorageFuture<'_, ()> {
        assert_eq!(path, PathBuf::from("log"));
        Box::pin(std::future::ready(Ok(())))
    }
    fn repair_jsonl_tail(&self, path: PathBuf) -> StorageFuture<'_, JsonlRepairReport> {
        assert_eq!(path, PathBuf::from("log"));
        Box::pin(std::future::ready(Ok(JsonlRepairReport {
            original_bytes: 3,
            retained_bytes: 2,
            removed_bytes: 1,
        })))
    }
}

impl FileBackend for FileProbe {
    fn save_file(&self, path: PathBuf, data: Vec<u8>) -> StorageFuture<'_, u64> {
        assert_eq!(path, PathBuf::from("file"));
        assert_eq!(data, b"abc");
        Box::pin(std::future::ready(Ok(3)))
    }
    fn read_file(&self, path: PathBuf, offset: u64, limit: usize) -> StorageFuture<'_, Vec<u8>> {
        assert_eq!(path, PathBuf::from("file"));
        assert_eq!((offset, limit), (2, 1));
        Box::pin(std::future::ready(Ok(vec![self.0])))
    }
    fn delete_file(&self, path: PathBuf) -> StorageFuture<'_, ()> {
        assert_eq!(path, PathBuf::from("file"));
        Box::pin(std::future::ready(Ok(())))
    }
    fn file_exists(&self, path: PathBuf) -> StorageFuture<'_, bool> {
        assert_eq!(path, PathBuf::from("file"));
        Box::pin(std::future::ready(Ok(true)))
    }
}

/// 集成验收：将请求路由到独立装配的三个后端。
///
/// # 测试步骤
/// 分别替换三种后端，确认只有被替换介质的响应发生变化。
#[tokio::test]
async fn sdv_storage_backends_are_independent() {
    for (db, log, file, busy, log_result, file_result) in [
        (false, 5, 8, false, 5, 8),
        (true, 5, 8, true, 5, 8),
        (false, 7, 8, false, 7, 8),
        (false, 5, 9, false, 5, 9),
    ] {
        let service = StorageService::new(
            Arc::new(DatabaseProbe(db)),
            Arc::new(JsonlProbe(log)),
            Arc::new(FileProbe(file)),
        );
        let result = service.open_database("db".into()).await;
        if busy {
            assert!(matches!(result, Err(StorageError::ResourceBusy)));
        } else {
            let borrow = result.expect("original DB role is still available");
            assert_eq!(
                borrow
                    .db_upsert(
                        "sample".into(),
                        DbRecord::from([("id".into(), DbValue::Integer(7))])
                    )
                    .await
                    .unwrap(),
                1
            );
            let rows = borrow
                .db_query(
                    "sample".into(),
                    DbFilter {
                        limit: Some(1),
                        ..DbFilter::default()
                    },
                )
                .await
                .unwrap();
            assert_eq!(rows.len(), 1);
            let row = rows.first().unwrap();
            assert_eq!(row.get("optional"), Some(&DbValue::Null));
            assert_eq!(
                row.get("minimum"),
                Some(&DbValue::Integer(-9_223_372_036_854_775_808))
            );
            assert_eq!(
                row.get("maximum"),
                Some(&DbValue::Integer(9_223_372_036_854_775_807))
            );
            assert_eq!(row.get("rate"), Some(&DbValue::Real(1.25)));
            assert_eq!(row.get("text"), Some(&DbValue::Text("雪".into())));
            assert_eq!(row.get("bytes"), Some(&DbValue::Blob(vec![0, 128, 255])));
            let affected = borrow
                .db_transaction(vec![
                    DbWriteOperation::Insert {
                        table: "sample".into(),
                        record: DbRecord::from([("id".into(), DbValue::Integer(7))]),
                    },
                    DbWriteOperation::Delete {
                        table: "sample".into(),
                        filter: DbFilter {
                            eq: vec![("id".into(), DbValue::Integer(8))],
                            ..DbFilter::default()
                        },
                    },
                ])
                .await
                .unwrap();
            assert_eq!(affected, [1, 0]);
            borrow.close().await.unwrap();
        }
        assert_eq!(
            service.read_jsonl("log".into(), 2, 1).await.unwrap(),
            [json!(log_result)]
        );
        assert_eq!(
            service.read_file("file".into(), 2, 1).await.unwrap(),
            [file_result]
        );
        service
            .append_jsonl("log".into(), json!({"n": 3}))
            .await
            .unwrap();
        service.flush_jsonl("log".into()).await.unwrap();
        assert_eq!(
            service
                .repair_jsonl_tail("log".into())
                .await
                .unwrap()
                .removed_bytes,
            1
        );
        service.close_jsonl("log".into()).await.unwrap();
        assert_eq!(
            service
                .save_file("file".into(), b"abc".to_vec())
                .await
                .unwrap(),
            3
        );
        assert!(service.file_exists("file".into()).await.unwrap());
        service.delete_file("file".into()).await.unwrap();
    }
}

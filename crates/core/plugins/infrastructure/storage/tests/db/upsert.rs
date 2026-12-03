use codeagent_plugin_storage::{LocalSqliteBackend, StorageConfig};
use storage_contracts::storage::*;

fn schema(composite: bool, unique: bool) -> DbSchema {
    let mut columns = vec![
        DbColumn {
            name: "sessionid".into(),
            value_type: DbColumnType::Text,
            nullable: false,
        },
        DbColumn {
            name: "value".into(),
            value_type: DbColumnType::Integer,
            nullable: false,
        },
        DbColumn {
            name: "note".into(),
            value_type: DbColumnType::Text,
            nullable: true,
        },
    ];
    let mut primary_key = vec!["sessionid".into()];
    if composite {
        columns.push(DbColumn {
            name: "userid".into(),
            value_type: DbColumnType::Text,
            nullable: false,
        });
        primary_key.push("userid".into());
    }
    DbSchema {
        tables: vec![DbTableSchema {
            name: "sessions".into(),
            columns,
            primary_key,
            indexes: if unique {
                vec![DbIndex {
                    name: "unique_value".into(),
                    columns: vec!["value".into()],
                    unique: true,
                }]
            } else {
                vec![]
            },
        }],
    }
}

fn row(key: &str, value: i64) -> DbRecord {
    DbRecord::from([
        ("sessionid".into(), DbValue::Text(key.into())),
        ("value".into(), DbValue::Integer(value)),
    ])
}

/// 集成验收：字符串主键首次新增、再次更新，未传可空字段保持原值。
#[tokio::test]
async fn sdv_upsert_insert_update() {
    let root = tempfile::tempdir().unwrap();
    let backend = LocalSqliteBackend::new(StorageConfig::default()).unwrap();
    let db = backend
        .open_database(root.path().join("data.sqlite"))
        .await
        .unwrap();
    db.db_ensure_schema(schema(false, false)).await.unwrap();
    let mut first = row("s'1", 10);
    first.insert("note".into(), DbValue::Text("保留".into()));
    assert_eq!(
        db.db_upsert("sessions".into(), first.clone())
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        db.db_upsert("sessions".into(), row("s'1", 20))
            .await
            .unwrap(),
        1
    );
    first.insert("value".into(), DbValue::Integer(20));
    assert_eq!(
        db.db_query("sessions".into(), DbFilter::default())
            .await
            .unwrap(),
        [first.clone()]
    );
    let mut clear = row("s'1", 30);
    clear.insert("note".into(), DbValue::Null);
    db.db_upsert("sessions".into(), clear.clone())
        .await
        .unwrap();
    assert_eq!(
        db.db_count("sessions".into(), DbFilter::default())
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        db.db_query("sessions".into(), DbFilter::default())
            .await
            .unwrap(),
        [clear]
    );
    backend.close_and_drain().await.unwrap();
}

/// 集成验收：联合主键的各列共同确定冲突目标。
#[tokio::test]
async fn sdv_upsert_composite_key() {
    let root = tempfile::tempdir().unwrap();
    let backend = LocalSqliteBackend::new(StorageConfig::default()).unwrap();
    let db = backend
        .open_database(root.path().join("data.sqlite"))
        .await
        .unwrap();
    db.db_ensure_schema(schema(true, false)).await.unwrap();
    for (user, value) in [("u1", 10), ("u2", 20), ("u1", 30)] {
        let mut record = row("s1", value);
        record.insert("userid".into(), DbValue::Text(user.into()));
        assert_eq!(db.db_upsert("sessions".into(), record).await.unwrap(), 1);
    }
    let actual = db
        .db_query("sessions".into(), DbFilter::default())
        .await
        .unwrap();
    assert_eq!(actual.len(), 2);
    assert_eq!(actual[0].get("value"), Some(&DbValue::Integer(30)));
    assert_eq!(actual[1].get("value"), Some(&DbValue::Integer(20)));
    assert_eq!(actual[0].get("note"), Some(&DbValue::Null));
    let mut incomplete = row("s1", 99);
    incomplete.insert("note".into(), DbValue::Null);
    assert!(matches!(
        db.db_upsert("sessions".into(), incomplete).await,
        Err(StorageError::InvalidQuery(_))
    ));
    assert_eq!(
        db.db_query("sessions".into(), DbFilter::default())
            .await
            .unwrap(),
        actual
    );
    backend.close_and_drain().await.unwrap();
}

/// 集成验收：非法输入和其他唯一索引冲突均不覆盖已有记录。
#[tokio::test]
async fn sdv_upsert_validation() {
    let root = tempfile::tempdir().unwrap();
    let backend = LocalSqliteBackend::new(StorageConfig::default()).unwrap();
    let db = backend
        .open_database(root.path().join("data.sqlite"))
        .await
        .unwrap();
    db.db_ensure_schema(schema(false, true)).await.unwrap();
    db.db_upsert("sessions".into(), row("s1", 10))
        .await
        .unwrap();
    db.db_upsert("sessions".into(), row("s2", 20))
        .await
        .unwrap();
    let original = db
        .db_query("sessions".into(), DbFilter::default())
        .await
        .unwrap();
    for changes in [
        DbRecord::new(),
        DbRecord::from([("value".into(), DbValue::Integer(30))]),
        DbRecord::from([("sessionid".into(), DbValue::Text("s1".into()))]),
        DbRecord::from([
            ("sessionid".into(), DbValue::Null),
            ("value".into(), DbValue::Integer(30)),
        ]),
        DbRecord::from([
            ("sessionid".into(), DbValue::Text("s1".into())),
            ("value".into(), DbValue::Real(f64::NAN)),
        ]),
        DbRecord::from([
            ("SESSIONID".into(), DbValue::Text("s1".into())),
            ("value".into(), DbValue::Integer(30)),
        ]),
        DbRecord::from([
            ("sessionid".into(), DbValue::Text("s1".into())),
            ("value".into(), DbValue::Integer(30)),
            ("unknown".into(), DbValue::Null),
        ]),
    ] {
        assert!(matches!(
            db.db_upsert("sessions".into(), changes).await,
            Err(StorageError::InvalidQuery(_))
        ));
    }
    for record in [row("s3", 10), row("s1", 20)] {
        assert!(matches!(
            db.db_upsert("sessions".into(), record).await,
            Err(StorageError::Conflict(_))
        ));
    }
    assert_eq!(
        db.db_query("sessions".into(), DbFilter::default())
            .await
            .unwrap(),
        original
    );
    backend.close_and_drain().await.unwrap();
}

/// 集成验收：只有主键的表在主键冲突时不执行额外修改。
#[tokio::test]
async fn sdv_upsert_key_only() {
    let root = tempfile::tempdir().unwrap();
    let backend = LocalSqliteBackend::new(StorageConfig::default()).unwrap();
    let db = backend
        .open_database(root.path().join("data.sqlite"))
        .await
        .unwrap();
    db.db_ensure_schema(DbSchema {
        tables: vec![DbTableSchema {
            name: "keys".into(),
            columns: vec![DbColumn {
                name: "id".into(),
                value_type: DbColumnType::Text,
                nullable: false,
            }],
            primary_key: vec!["id".into()],
            indexes: vec![],
        }],
    })
    .await
    .unwrap();
    let record = DbRecord::from([("id".into(), DbValue::Text("s1".into()))]);
    assert_eq!(
        db.db_upsert("keys".into(), record.clone()).await.unwrap(),
        1
    );
    assert_eq!(db.db_upsert("keys".into(), record).await.unwrap(), 0);
    assert_eq!(
        db.db_count("keys".into(), DbFilter::default())
            .await
            .unwrap(),
        1
    );
    backend.close_and_drain().await.unwrap();
}

/// 集成验收：组合事务中的新增和更新共同提交，后续失败时整组回滚。
#[tokio::test]
async fn sdv_upsert_transaction() {
    let root = tempfile::tempdir().unwrap();
    let backend = LocalSqliteBackend::new(StorageConfig::default()).unwrap();
    let db = backend
        .open_database(root.path().join("data.sqlite"))
        .await
        .unwrap();
    db.db_ensure_schema(schema(false, false)).await.unwrap();
    assert_eq!(
        db.db_transaction(vec![
            DbWriteOperation::Upsert {
                table: "sessions".into(),
                record: row("s1", 10)
            },
            DbWriteOperation::Upsert {
                table: "sessions".into(),
                record: row("s2", 20)
            },
            DbWriteOperation::Upsert {
                table: "sessions".into(),
                record: row("s1", 30)
            },
        ])
        .await
        .unwrap(),
        [1, 1, 1]
    );
    let before = db
        .db_query("sessions".into(), DbFilter::default())
        .await
        .unwrap();
    let error = db
        .db_transaction(vec![
            DbWriteOperation::Upsert {
                table: "sessions".into(),
                record: row("s1", 40),
            },
            DbWriteOperation::Upsert {
                table: "sessions".into(),
                record: row("s3", 50),
            },
            DbWriteOperation::Insert {
                table: "sessions".into(),
                record: row("s1", 60),
            },
        ])
        .await
        .unwrap_err();
    assert!(
        matches!(error, StorageError::TransactionOperation { index: 2, source } if matches!(*source, StorageError::Conflict(_)))
    );
    assert_eq!(
        db.db_query("sessions".into(), DbFilter::default())
            .await
            .unwrap(),
        before
    );
    backend.close_and_drain().await.unwrap();
}

/// 集成验收：两个独立执行器保存同一主键时，只保留一个完整版本。
#[tokio::test]
async fn sdv_upsert_concurrent() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("shared.sqlite");
    let a = LocalSqliteBackend::new(StorageConfig::default()).unwrap();
    let b = LocalSqliteBackend::new(StorageConfig::default()).unwrap();
    let first = a.open_database(path.clone()).await.unwrap();
    first.db_ensure_schema(schema(false, false)).await.unwrap();
    let second = b.open_database(path).await.unwrap();
    let mut left = row("s1", 10);
    left.insert("note".into(), DbValue::Text("A".into()));
    let mut right = row("s1", 20);
    right.insert("note".into(), DbValue::Text("B".into()));
    let (x, y) = tokio::join!(
        first.db_upsert("sessions".into(), left.clone()),
        second.db_upsert("sessions".into(), right.clone())
    );
    assert_eq!(x.unwrap(), 1);
    assert_eq!(y.unwrap(), 1);
    let rows = first
        .db_query("sessions".into(), DbFilter::default())
        .await
        .unwrap();
    assert!(rows == [left] || rows == [right]);
    assert_eq!(
        first
            .db_count("sessions".into(), DbFilter::default())
            .await
            .unwrap(),
        1
    );
    a.close_and_drain().await.unwrap();
    b.close_and_drain().await.unwrap();
}

/// 集成验收：单次及组合 Upsert 均受请求预算限制，拒绝后原数据保持不变。
#[tokio::test]
async fn sdv_upsert_request_budgets() {
    let root = tempfile::tempdir().unwrap();
    let backend = LocalSqliteBackend::new(StorageConfig {
        max_queued_bytes_per_resource: 256,
        max_queued_bytes_total: 1024,
        max_file_write_bytes: 256,
        max_jsonl_entry_bytes: 256,
        ..StorageConfig::default()
    })
    .unwrap();
    let db = backend
        .open_database(root.path().join("data.sqlite"))
        .await
        .unwrap();
    db.db_ensure_schema(schema(false, false)).await.unwrap();
    db.db_upsert("sessions".into(), row("s1", 10))
        .await
        .unwrap();
    let mut oversized = row("s1", 20);
    oversized.insert("note".into(), DbValue::Text("x".repeat(257)));
    assert!(matches!(
        db.db_upsert("sessions".into(), oversized).await,
        Err(StorageError::ResourceLimit(_))
    ));
    let make = |key| {
        let mut record = row(key, 30);
        record.insert("note".into(), DbValue::Text("x".repeat(110)));
        DbWriteOperation::Upsert {
            table: "sessions".into(),
            record,
        }
    };
    assert!(matches!(
        db.db_transaction(vec![make("s1"), make("s2")]).await,
        Err(StorageError::ResourceLimit(_))
    ));
    assert_eq!(
        db.db_count("sessions".into(), DbFilter::default())
            .await
            .unwrap(),
        1
    );
    let mut expected = row("s1", 10);
    expected.insert("note".into(), DbValue::Null);
    assert_eq!(
        db.db_query("sessions".into(), DbFilter::default())
            .await
            .unwrap(),
        [expected]
    );
    assert_eq!(
        db.db_upsert("sessions".into(), row("s1", 40))
            .await
            .unwrap(),
        1
    );
    backend.close_and_drain().await.unwrap();
}

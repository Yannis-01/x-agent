use codeagent_plugin_storage::{LocalSqliteBackend, StorageConfig};
use storage_contracts::storage::{
    DatabaseOpener, DbColumn, DbColumnType, DbFilter, DbRecord, DbSchema, DbTableSchema, DbValue,
    DbWriteOperation, StorageError,
};

#[path = "db/cases.rs"]
mod cases;
#[path = "db/concurrency.rs"]
mod concurrency;
#[path = "db/upsert.rs"]
mod upsert;

fn record(id: i64, value: i64) -> DbRecord {
    DbRecord::from([
        ("id".into(), DbValue::Integer(id)),
        ("value".into(), DbValue::Integer(value)),
    ])
}

fn table(name: &str) -> DbTableSchema {
    DbTableSchema {
        name: name.into(),
        columns: vec![
            DbColumn {
                name: "id".into(),
                value_type: DbColumnType::Integer,
                nullable: false,
            },
            DbColumn {
                name: "value".into(),
                value_type: DbColumnType::Integer,
                nullable: false,
            },
        ],
        primary_key: vec!["id".into()],
        indexes: Vec::new(),
    }
}

fn id(value: i64) -> DbFilter {
    DbFilter {
        eq: vec![("id".into(), DbValue::Integer(value))],
        ..DbFilter::default()
    }
}

#[tokio::test]
async fn sdv_database_transaction_rollback() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("data.sqlite");
    let db = LocalSqliteBackend::new(StorageConfig::default()).unwrap();
    let handle = db.open_database(path).await.unwrap();
    handle
        .db_ensure_schema(DbSchema {
            tables: vec![table("a"), table("b")],
        })
        .await
        .unwrap();
    handle.db_insert("b".into(), record(1, 20)).await.unwrap();
    let operations = vec![
        DbWriteOperation::Insert {
            table: "a".into(),
            record: record(1, 10),
        },
        DbWriteOperation::Insert {
            table: "b".into(),
            record: record(1, 30),
        },
    ];
    let error = handle.db_transaction(operations).await.unwrap_err();
    assert!(
        matches!(error, StorageError::TransactionOperation { index: 1, source } if matches!(*source, StorageError::Conflict(_)))
    );
    assert_eq!(
        handle
            .db_count("a".into(), DbFilter::default())
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        handle
            .db_query("b".into(), DbFilter::default())
            .await
            .unwrap(),
        [record(1, 20)]
    );
    let affected = handle
        .db_transaction(vec![
            DbWriteOperation::Insert {
                table: "a".into(),
                record: record(1, 10),
            },
            DbWriteOperation::Update {
                table: "b".into(),
                filter: id(1),
                changes: DbRecord::from([("value".into(), DbValue::Integer(25))]),
            },
            DbWriteOperation::Delete {
                table: "a".into(),
                filter: id(99),
            },
        ])
        .await
        .unwrap();
    assert_eq!(affected, [1, 1, 0]);
    assert_eq!(
        handle.db_query("b".into(), id(1)).await.unwrap(),
        [record(1, 25)]
    );
}

#[tokio::test]
async fn sdv_database_borrow_lifecycle() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("data.sqlite");
    let db = LocalSqliteBackend::new(StorageConfig {
        max_open_databases: 1,
        ..StorageConfig::default()
    })
    .unwrap();
    let first = db.open_database(path.clone()).await.unwrap();
    let first_clone = first.clone();
    let second = db.open_database(path.clone()).await.unwrap();
    first
        .db_ensure_schema(DbSchema {
            tables: vec![table("a")],
        })
        .await
        .unwrap();
    first.close().await.unwrap();
    assert!(matches!(
        first_clone.db_count("a".into(), DbFilter::default()).await,
        Err(StorageError::Closed)
    ));
    assert_eq!(
        second
            .db_count("a".into(), DbFilter::default())
            .await
            .unwrap(),
        0
    );
    second.close().await.unwrap();
    let next = db
        .open_database(directory.path().join("other.sqlite"))
        .await
        .unwrap();
    db.close_and_drain().await.unwrap();
    assert!(matches!(
        next.db_count("a".into(), DbFilter::default()).await,
        Err(StorageError::Closed)
    ));
}

/// 集成验收：并发完整读改写按顺序执行。
///
/// # 测试步骤
/// 通过独立数据库借用并发累加同一记录，确认每个回调恰好执行一次。
#[tokio::test]
async fn sdv_database_atomic_increment() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("data.sqlite");
    let db = LocalSqliteBackend::new(StorageConfig::default()).unwrap();
    let initial = db.open_database(path.clone()).await.unwrap();
    initial
        .db_ensure_schema(DbSchema {
            tables: vec![table("a")],
        })
        .await
        .unwrap();
    initial.db_insert("a".into(), record(1, 10)).await.unwrap();
    let invocations = Arc::new(AtomicUsize::new(0));
    let mut jobs = tokio::task::JoinSet::new();
    for _ in 0..100 {
        let handle = db.open_database(path.clone()).await.unwrap();
        let invocations = invocations.clone();
        jobs.spawn(async move {
            handle
                .db_update_atomic(
                    "a".into(),
                    id(1),
                    Box::new(move |row| {
                        invocations.fetch_add(1, Ordering::Relaxed);
                        let Some(DbValue::Integer(value)) = row.get("value") else {
                            panic!("invalid test row");
                        };
                        Ok(DbRecord::from([(
                            "value".into(),
                            DbValue::Integer(value + 1),
                        )]))
                    }),
                )
                .await
                .unwrap();
        });
    }
    while let Some(job) = jobs.join_next().await {
        job.unwrap();
    }
    assert_eq!(
        initial.db_query("a".into(), id(1)).await.unwrap(),
        [record(1, 110)]
    );
    assert_eq!(invocations.load(Ordering::Relaxed), 100);
    assert!(matches!(
        initial
            .db_update_atomic(
                "a".into(),
                id(1),
                Box::new(|_| panic!("intentional callback failure"))
            )
            .await,
        Err(StorageError::InvalidUpdate(_))
    ));
    assert_eq!(
        initial.db_query("a".into(), id(1)).await.unwrap(),
        [record(1, 110)]
    );
    db.close_and_drain().await.unwrap();
}

use super::*;
use codeagent_plugin_storage::SqliteJournalMode;
use storage_contracts::storage::{DbIndex, OrderDirection};

fn labeled_table() -> DbTableSchema {
    let mut schema = table("items");
    schema.columns[1] = DbColumn {
        name: "label".into(),
        value_type: DbColumnType::Text,
        nullable: true,
    };
    schema
}

fn labeled(id: i64, label: DbValue) -> DbRecord {
    DbRecord::from([("id".into(), DbValue::Integer(id)), ("label".into(), label)])
}

/// 集成验收：兼容结构声明、结构冲突及初始化事务回滚。
#[tokio::test]
async fn sdv_database_schema_initialization() {
    let directory = tempfile::tempdir().unwrap();
    let backend = LocalSqliteBackend::new(StorageConfig::default()).unwrap();
    let handle = backend
        .open_database(directory.path().join("data.sqlite"))
        .await
        .unwrap();
    let original = DbSchema {
        tables: vec![labeled_table()],
    };
    handle.db_ensure_schema(original.clone()).await.unwrap();
    handle
        .db_insert("items".into(), labeled(1, DbValue::Text("x".into())))
        .await
        .unwrap();
    handle.db_ensure_schema(original.clone()).await.unwrap();
    assert_eq!(
        handle.db_query("items".into(), id(1)).await.unwrap(),
        [labeled(1, DbValue::Text("x".into()))]
    );

    let mut incompatible = labeled_table();
    incompatible.columns[1].value_type = DbColumnType::Integer;
    assert!(matches!(
        handle
            .db_ensure_schema(DbSchema {
                tables: vec![incompatible]
            })
            .await,
        Err(StorageError::Conflict(_))
    ));
    handle
        .db_insert("items".into(), labeled(2, DbValue::Text("x".into())))
        .await
        .unwrap();

    let mut indexed = labeled_table();
    indexed.indexes.push(DbIndex {
        name: "unique_label".into(),
        columns: vec!["label".into()],
        unique: true,
    });
    assert!(matches!(
        handle
            .db_ensure_schema(DbSchema {
                tables: vec![table("fresh"), indexed]
            })
            .await,
        Err(StorageError::Conflict(_))
    ));
    assert!(matches!(
        handle.db_query("fresh".into(), DbFilter::default()).await,
        Err(StorageError::TableNotFound(_))
    ));
    assert_eq!(
        handle
            .db_count("items".into(), DbFilter::default())
            .await
            .unwrap(),
        2
    );

    for invalid in [
        DbSchema { tables: vec![] },
        DbSchema {
            tables: vec![table("dup"), table("dup")],
        },
        DbSchema {
            tables: vec![DbTableSchema {
                primary_key: vec![],
                ..table("bad")
            }],
        },
        DbSchema {
            tables: vec![DbTableSchema {
                indexes: vec![DbIndex {
                    name: "bad_index".into(),
                    columns: vec!["unknown".into()],
                    unique: false,
                }],
                ..table("bad")
            }],
        },
    ] {
        assert!(matches!(
            handle.db_ensure_schema(invalid).await,
            Err(StorageError::InvalidQuery(_))
        ));
    }
    backend.close_and_drain().await.unwrap();
}

/// 集成验收：值类型保持，以及全部受支持的持久化日志模式。
#[tokio::test]
async fn sdv_database_value_roundtrip() {
    for (mode, journal) in [
        (SqliteJournalMode::Wal, "wal"),
        (SqliteJournalMode::Delete, "delete"),
        (SqliteJournalMode::Truncate, "truncate"),
        (SqliteJournalMode::Persist, "persist"),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("values.sqlite");
        let backend = LocalSqliteBackend::new(StorageConfig {
            sqlite_journal_mode: mode,
            ..StorageConfig::default()
        })
        .unwrap();
        let handle = backend.open_database(path.clone()).await.unwrap();
        let columns = vec![
            DbColumn {
                name: "id".into(),
                value_type: DbColumnType::Integer,
                nullable: false,
            },
            DbColumn {
                name: "minimum".into(),
                value_type: DbColumnType::Integer,
                nullable: false,
            },
            DbColumn {
                name: "maximum".into(),
                value_type: DbColumnType::Integer,
                nullable: false,
            },
            DbColumn {
                name: "real".into(),
                value_type: DbColumnType::Real,
                nullable: false,
            },
            DbColumn {
                name: "text".into(),
                value_type: DbColumnType::Text,
                nullable: false,
            },
            DbColumn {
                name: "bytes".into(),
                value_type: DbColumnType::Blob,
                nullable: false,
            },
            DbColumn {
                name: "optional".into(),
                value_type: DbColumnType::Text,
                nullable: true,
            },
        ];
        handle
            .db_ensure_schema(DbSchema {
                tables: vec![DbTableSchema {
                    name: "values".into(),
                    columns,
                    primary_key: vec!["id".into()],
                    indexes: vec![],
                }],
            })
            .await
            .unwrap();
        let record = DbRecord::from([
            ("id".into(), DbValue::Integer(1)),
            (
                "minimum".into(),
                DbValue::Integer(-9_223_372_036_854_775_808),
            ),
            (
                "maximum".into(),
                DbValue::Integer(9_223_372_036_854_775_807),
            ),
            ("real".into(), DbValue::Real(1.25)),
            ("text".into(), DbValue::Text("雪🌲".into())),
            ("bytes".into(), DbValue::Blob(vec![0, 128, 255])),
            ("optional".into(), DbValue::Null),
        ]);
        handle
            .db_insert("values".into(), record.clone())
            .await
            .unwrap();
        assert_eq!(
            handle
                .db_query("values".into(), DbFilter::default())
                .await
                .unwrap(),
            [record]
        );
        for invalid in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(matches!(
                handle
                    .db_update(
                        "values".into(),
                        id(1),
                        DbRecord::from([("real".into(), DbValue::Real(invalid))])
                    )
                    .await,
                Err(StorageError::InvalidQuery(_))
            ));
        }
        // 只有受管理连接关闭后，才另外打开用于检查配置的连接，
        // 从而避免影响该连接持有的 Unix POSIX 锁。
        backend.close_and_drain().await.unwrap();
        let diagnostic = rusqlite::Connection::open(&path).unwrap();
        let actual: String = diagnostic
            .pragma_query_value(None, "journal_mode", |row| row.get(0))
            .unwrap();
        // DELETE、TRUNCATE、PERSIST 是连接级设置；WAL 模式会持久保留。
        assert_eq!(actual, if journal == "wal" { "wal" } else { "delete" });
    }
}

/// 集成验收：稳定分页、NULL 筛选、非法参数拒绝及完整匹配计数。
#[tokio::test]
async fn sdv_database_query_and_count_contract() {
    let directory = tempfile::tempdir().unwrap();
    let backend = LocalSqliteBackend::new(StorageConfig {
        max_query_rows: 2,
        ..StorageConfig::default()
    })
    .unwrap();
    let handle = backend
        .open_database(directory.path().join("data.sqlite"))
        .await
        .unwrap();
    handle
        .db_ensure_schema(DbSchema {
            tables: vec![labeled_table()],
        })
        .await
        .unwrap();
    for (id, label) in [
        (1, DbValue::Null),
        (2, DbValue::Text("x".into())),
        (3, DbValue::Text("x".into())),
        (4, DbValue::Text("x".into())),
    ] {
        handle
            .db_insert("items".into(), labeled(id, label))
            .await
            .unwrap();
    }
    let all = DbFilter::default();
    assert_eq!(
        handle.db_count("items".into(), all.clone()).await.unwrap(),
        4
    );
    assert_eq!(handle.db_query("items".into(), all).await.unwrap().len(), 2);
    let matching = DbFilter {
        eq: vec![("label".into(), DbValue::Text("x".into()))],
        ..DbFilter::default()
    };
    assert_eq!(
        handle
            .db_count("items".into(), matching.clone())
            .await
            .unwrap(),
        3
    );
    let page = DbFilter {
        offset: Some(1),
        limit: Some(1),
        order_by: Some(("label".into(), OrderDirection::Asc)),
        ..matching.clone()
    };
    assert_eq!(
        handle.db_query("items".into(), page).await.unwrap(),
        [labeled(3, DbValue::Text("x".into()))]
    );
    assert_eq!(
        handle
            .db_query(
                "items".into(),
                DbFilter {
                    eq: vec![("label".into(), DbValue::Null)],
                    ..DbFilter::default()
                }
            )
            .await
            .unwrap(),
        [labeled(1, DbValue::Null)]
    );
    assert!(
        handle
            .db_query(
                "items".into(),
                DbFilter {
                    limit: Some(0),
                    ..DbFilter::default()
                }
            )
            .await
            .unwrap()
            .is_empty()
    );
    assert!(matches!(
        handle
            .db_query(
                "items".into(),
                DbFilter {
                    limit: Some(3),
                    ..DbFilter::default()
                }
            )
            .await,
        Err(StorageError::ResourceLimit(_))
    ));
    for invalid in [
        DbFilter {
            eq: vec![("unknown".into(), DbValue::Integer(1))],
            ..DbFilter::default()
        },
        DbFilter {
            eq: vec![("id".into(), DbValue::Text("1".into()))],
            ..DbFilter::default()
        },
        DbFilter {
            eq: vec![
                ("id".into(), DbValue::Integer(1)),
                ("ID".into(), DbValue::Integer(1)),
            ],
            ..DbFilter::default()
        },
    ] {
        assert!(matches!(
            handle.db_query("items".into(), invalid).await,
            Err(StorageError::InvalidQuery(_))
        ));
    }
    for invalid in [
        DbFilter {
            limit: Some(1),
            ..DbFilter::default()
        },
        DbFilter {
            offset: Some(0),
            ..DbFilter::default()
        },
        DbFilter {
            order_by: Some(("id".into(), OrderDirection::Desc)),
            ..DbFilter::default()
        },
    ] {
        assert!(matches!(
            handle.db_count("items".into(), invalid.clone()).await,
            Err(StorageError::InvalidQuery(_))
        ));
        assert!(matches!(
            handle.db_delete("items".into(), invalid).await,
            Err(StorageError::InvalidQuery(_))
        ));
    }
    assert_eq!(
        handle
            .db_count("items".into(), DbFilter::default())
            .await
            .unwrap(),
        4
    );
    backend.close_and_drain().await.unwrap();
}

/// 集成验收：回调校验和事务接纳失败时不产生部分写入。
#[tokio::test]
async fn sdv_database_atomic_validation() {
    let directory = tempfile::tempdir().unwrap();
    let backend = LocalSqliteBackend::new(StorageConfig {
        max_transaction_operations: 2,
        ..StorageConfig::default()
    })
    .unwrap();
    let handle = backend
        .open_database(directory.path().join("data.sqlite"))
        .await
        .unwrap();
    handle
        .db_ensure_schema(DbSchema {
            tables: vec![table("a")],
        })
        .await
        .unwrap();
    handle.db_insert("a".into(), record(1, 10)).await.unwrap();
    for key in [
        DbFilter::default(),
        DbFilter {
            eq: vec![("id".into(), DbValue::Null)],
            ..DbFilter::default()
        },
        DbFilter {
            limit: Some(1),
            ..id(1)
        },
    ] {
        assert!(matches!(
            handle
                .db_update_atomic(
                    "a".into(),
                    key,
                    Box::new(|_| panic!("invalid key must not invoke callback"))
                )
                .await,
            Err(StorageError::InvalidUpdate(_))
        ));
    }
    for changes in [
        DbRecord::from([("id".into(), DbValue::Integer(2))]),
        DbRecord::from([("unknown".into(), DbValue::Integer(2))]),
        DbRecord::from([("value".into(), DbValue::Null)]),
    ] {
        assert!(matches!(
            handle
                .db_update_atomic("a".into(), id(1), Box::new(move |_| Ok(changes)))
                .await,
            Err(StorageError::InvalidUpdate(_))
        ));
    }
    assert!(matches!(
        handle
            .db_update_atomic(
                "a".into(),
                id(99),
                Box::new(|_| panic!("missing record must not invoke callback"))
            )
            .await,
        Err(StorageError::RecordNotFound)
    ));
    assert!(matches!(
        handle.db_transaction(vec![]).await,
        Err(StorageError::InvalidQuery(_))
    ));
    let delete = || DbWriteOperation::Delete {
        table: "a".into(),
        filter: id(99),
    };
    assert_eq!(
        handle
            .db_transaction(vec![delete(), delete()])
            .await
            .unwrap(),
        [0, 0]
    );
    assert!(matches!(
        handle
            .db_transaction(vec![delete(), delete(), delete()])
            .await,
        Err(StorageError::ResourceLimit(_))
    ));
    assert_eq!(
        handle.db_query("a".into(), id(1)).await.unwrap(),
        [record(1, 10)]
    );
    backend.close_and_drain().await.unwrap();
}

/// 字节预算超限时拒绝整个查询结果或操作组，拒绝后预算仍可正常复用。
#[tokio::test]
async fn sdv_database_result_and_request_budgets() {
    let root = tempfile::tempdir().unwrap();
    let backend = LocalSqliteBackend::new(StorageConfig {
        max_queued_bytes_per_resource: 512,
        max_queued_bytes_total: 1024,
        max_file_write_bytes: 512,
        max_jsonl_entry_bytes: 512,
        max_read_bytes: 23,
        ..StorageConfig::default()
    })
    .unwrap();
    let handle = backend
        .open_database(root.path().join("data.sqlite"))
        .await
        .unwrap();
    handle
        .db_ensure_schema(DbSchema {
            tables: vec![table("a")],
        })
        .await
        .unwrap();
    handle.db_insert("a".into(), record(1, 10)).await.unwrap();
    handle.db_insert("a".into(), record(2, 20)).await.unwrap();
    // 一行的预算为：id 字段名及整数占 2+8 字节，value 字段名及整数占 5+8 字节。
    assert_eq!(
        handle.db_query("a".into(), id(1)).await.unwrap(),
        [record(1, 10)]
    );
    assert!(matches!(
        handle.db_query("a".into(), DbFilter::default()).await,
        Err(StorageError::ResourceLimit("SQLite query result bytes"))
    ));
    assert!(matches!(
        handle
            .db_insert(
                "a".into(),
                DbRecord::from([("value".into(), DbValue::Text("x".repeat(513)))])
            )
            .await,
        Err(StorageError::ResourceLimit(_))
    ));
    let delete = || DbWriteOperation::Delete {
        table: "a".into(),
        filter: id(1),
    };
    assert!(matches!(
        handle
            .db_transaction(vec![delete(), delete(), delete()])
            .await,
        Err(StorageError::ResourceLimit("SQLite transaction results"))
    ));
    assert_eq!(
        handle
            .db_count("a".into(), DbFilter::default())
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        handle.db_query("a".into(), id(1)).await.unwrap(),
        [record(1, 10)]
    );
    backend.close_and_drain().await.unwrap();
}

/// 集成验收：已有主键的排序规则必须与建表路径一致，否则拒绝核验。
///
/// # 测试步骤
/// 先建一张 `COLLATE NOCASE` 文本主键表，再声明默认排序规则的结构。
#[tokio::test]
async fn sdv_database_rejects_primary_key_collation() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("data.sqlite");
    let raw = rusqlite::Connection::open(&path).unwrap();
    raw.execute_batch(
        "CREATE TABLE items(id TEXT PRIMARY KEY COLLATE NOCASE, value TEXT NOT NULL);
         CREATE TABLE plain(id TEXT PRIMARY KEY NOT NULL, value TEXT NOT NULL);",
    )
    .unwrap();
    drop(raw);
    let backend = LocalSqliteBackend::new(StorageConfig::default()).unwrap();
    let handle = backend.open_database(path).await.unwrap();
    let text_table = |name: &str| DbTableSchema {
        name: name.into(),
        columns: vec![
            DbColumn {
                name: "id".into(),
                value_type: DbColumnType::Text,
                nullable: false,
            },
            DbColumn {
                name: "value".into(),
                value_type: DbColumnType::Text,
                nullable: false,
            },
        ],
        primary_key: vec!["id".into()],
        indexes: Vec::new(),
    };
    assert!(matches!(
        handle
            .db_ensure_schema(DbSchema {
                tables: vec![text_table("items")]
            })
            .await,
        Err(StorageError::Conflict(_))
    ));
    handle
        .db_ensure_schema(DbSchema {
            tables: vec![text_table("plain")],
        })
        .await
        .unwrap();
    let row = |id: &str| {
        DbRecord::from([
            ("id".into(), DbValue::Text(id.into())),
            ("value".into(), DbValue::Text("v".into())),
        ])
    };
    handle.db_upsert("plain".into(), row("a")).await.unwrap();
    assert_eq!(handle.db_upsert("plain".into(), row("A")).await.unwrap(), 1);
}

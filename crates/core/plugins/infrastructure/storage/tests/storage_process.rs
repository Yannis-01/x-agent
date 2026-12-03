use codeagent_plugin_storage::{
    LocalFileBackend, LocalJsonlBackend, LocalSqliteBackend, StorageConfig,
};
use serde_json::json;
use std::time::Duration;
use storage_contracts::storage::{
    DatabaseOpener, DbColumn, DbColumnType, DbFilter, DbRecord, DbSchema, DbTableSchema, DbValue,
    FileBackend, JsonlBackend, StorageError,
};

mod support;
use support::{child_channel, receive, send, start_worker};

#[path = "support/io_faults.rs"]
mod io_faults;

/// 通过受管理的公开数据库接口验证真实 VFS 同步失败的处理。
#[tokio::test]
async fn sdv_database_unknown_quarantine() {
    let root = tempfile::tempdir().unwrap();
    let (mut worker, mut socket) = start_worker(
        "storage_database_fault_child",
        &root.path().join("fault.sqlite"),
    )
    .await;
    receive(&mut socket, "fault verified");
    assert!(worker.0.wait().unwrap().success());
}

#[tokio::test]
async fn storage_database_fault_child() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use storage_contracts::storage::StorageStage;
    let Some((mut socket, path)) = child_channel() else {
        return;
    };
    let faults = io_faults::SyncFaultVfs::install();
    let backend = LocalSqliteBackend::new(StorageConfig::default()).unwrap();
    let first = backend.open_database(path.clone()).await.unwrap();
    let second = backend.open_database(path.clone()).await.unwrap();
    first
        .db_ensure_schema(DbSchema {
            tables: vec![DbTableSchema {
                name: "items".into(),
                columns: ["id", "value"]
                    .into_iter()
                    .map(|name| DbColumn {
                        name: name.into(),
                        value_type: DbColumnType::Integer,
                        nullable: false,
                    })
                    .collect(),
                primary_key: vec!["id".into()],
                indexes: vec![],
            }],
        })
        .await
        .unwrap();
    let original = DbRecord::from([
        ("id".into(), DbValue::Integer(1)),
        ("value".into(), DbValue::Integer(10)),
    ]);
    first
        .db_insert("items".into(), original.clone())
        .await
        .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let invoked = calls.clone();
    faults.arm();
    let error = first
        .db_update_atomic(
            "items".into(),
            DbFilter {
                eq: vec![("id".into(), DbValue::Integer(1))],
                ..DbFilter::default()
            },
            Box::new(move |_| {
                invoked.fetch_add(1, Ordering::SeqCst);
                Ok(DbRecord::from([("value".into(), DbValue::Integer(11))]))
            }),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            StorageError::UnknownState {
                stage: StorageStage::Commit,
                ..
            }
        ),
        "{error:?}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(faults.failures(), 1);
    for handle in [&first, &second] {
        assert!(matches!(
            handle.db_count("items".into(), DbFilter::default()).await,
            Err(StorageError::ResourceFaulted)
        ));
    }
    backend.close_and_drain().await.unwrap();
    drop((first, second, backend));
    let recovered = LocalSqliteBackend::new(StorageConfig::default()).unwrap();
    let db = recovered.open_database(path.clone()).await.unwrap();
    assert_eq!(
        db.db_query("items".into(), DbFilter::default())
            .await
            .unwrap(),
        std::slice::from_ref(&original)
    );
    let other = recovered.open_database(path.clone()).await.unwrap();
    faults.arm();
    let error = db
        .db_transaction(vec![
            storage_contracts::storage::DbWriteOperation::Upsert {
                table: "items".into(),
                record: DbRecord::from([
                    ("id".into(), DbValue::Integer(2)),
                    ("value".into(), DbValue::Integer(20)),
                ]),
            },
            storage_contracts::storage::DbWriteOperation::Delete {
                table: "items".into(),
                filter: DbFilter {
                    eq: vec![("id".into(), DbValue::Integer(1))],
                    ..DbFilter::default()
                },
            },
        ])
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            StorageError::UnknownState {
                stage: StorageStage::Commit,
                ..
            }
        ),
        "{error:?}"
    );
    assert_eq!(faults.failures(), 2);
    for handle in [&db, &other] {
        assert!(matches!(
            handle.db_count("items".into(), DbFilter::default()).await,
            Err(StorageError::ResourceFaulted)
        ));
    }
    recovered.close_and_drain().await.unwrap();
    drop((db, other, recovered));
    drop(faults);
    let final_backend = LocalSqliteBackend::new(StorageConfig::default()).unwrap();
    let final_db = final_backend.open_database(path).await.unwrap();
    assert_eq!(
        final_db
            .db_query("items".into(), DbFilter::default())
            .await
            .unwrap(),
        [original]
    );
    final_backend.close_and_drain().await.unwrap();
    send(socket.get_mut(), "fault verified");
}

/// 集成验收：等待期间另一进程释放写入器，竞争请求取得租约。
#[tokio::test]
async fn sdv_process_writer_wait_then_acquire() {
    use std::{future::Future, task::Poll};
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("events.jsonl");
    let (mut worker, mut socket) = start_worker("storage_jsonl_child", &target).await;
    receive(&mut socket, "persisted");
    let backend = logs(5_000);
    let mut append = Box::pin(backend.append_jsonl(target.clone(), json!(2)));
    std::future::poll_fn(|cx| {
        assert!(append.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    })
    .await;
    // 已确认另一进程仍持有租约时，继续轮询竞争请求，
    // 检查请求确实保持等待；写入完成状态仍通过 IPC 明确确认。
    assert!(
        tokio::time::timeout(Duration::from_millis(50), &mut append)
            .await
            .is_err()
    );
    assert_eq!(std::fs::read(&target).unwrap(), b"1\n");
    send(socket.get_mut(), "close");
    receive(&mut socket, "closed");
    assert!(worker.0.wait().unwrap().success());
    tokio::time::timeout(Duration::from_secs(5), append)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), b"1\n2\n");
    backend.close_and_drain().await.unwrap();
}

/// 集成验收：独立进程对同一文件进行完整替换。
///
/// # 测试步骤
/// 通过 IPC 协调两次文件发布，并检查每次已确认的完整版本。
#[tokio::test]
async fn sdv_process_file_atomic_replace() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("payload.bin");
    let files = LocalFileBackend::new(StorageConfig::default()).unwrap();
    let (mut worker, mut socket) = start_worker("storage_file_child", &path).await;
    receive(&mut socket, "ready");

    files
        .save_file(path.clone(), vec![b'A'; 262_144])
        .await
        .unwrap();
    assert_eq!(
        files.read_file(path.clone(), 0, 262_144).await.unwrap(),
        vec![b'A'; 262_144]
    );
    send(socket.get_mut(), "publish");
    receive(&mut socket, "published");
    assert_eq!(
        files.read_file(path, 0, 262_144).await.unwrap(),
        vec![b'B'; 262_144]
    );
    assert!(worker.0.wait().unwrap().success());
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
}

#[tokio::test]
async fn storage_file_child() {
    let Some((mut socket, target)) = child_channel() else {
        return;
    };
    send(socket.get_mut(), "ready");
    receive(&mut socket, "publish");
    let files = LocalFileBackend::new(StorageConfig::default()).unwrap();
    assert_eq!(
        files.read_file(target.clone(), 0, 262_144).await.unwrap(),
        vec![b'A'; 262_144]
    );
    assert_eq!(
        files.save_file(target, vec![b'B'; 262_144]).await.unwrap(),
        262_144
    );
    send(socket.get_mut(), "published");
}

/// 集成验收：另一进程持续持有 JSONL 写入器时，竞争请求等待超时。
///
/// # 测试步骤
/// 先等待持锁进程确认数据持久化，再竞争它持有的写入租约。
#[tokio::test]
async fn sdv_process_writer_ownership() {
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("events.jsonl");
    let (mut worker, mut socket) = start_worker("storage_jsonl_child", &target).await;
    receive(&mut socket, "persisted");
    let logs = logs(100);
    let start = std::time::Instant::now();
    assert!(matches!(
        logs.append_jsonl(target.clone(), json!(2)).await,
        Err(StorageError::ResourceBusy)
    ));
    assert!(start.elapsed() >= Duration::from_millis(100));
    assert_eq!(std::fs::read(&target).unwrap(), b"1\n");
    send(socket.get_mut(), "close");
    receive(&mut socket, "closed");
    assert!(worker.0.wait().unwrap().success());
    logs.append_jsonl(target.clone(), json!(2)).await.unwrap();
    assert_eq!(std::fs::read(target).unwrap(), b"1\n2\n");
    logs.close_and_drain().await.unwrap();
}

/// 集成验收：JSONL 持久化回执，以及进程异常退出后操作系统释放租约。
///
/// # 测试步骤
/// 收到持久化成功确认后终止持锁进程，确认另一个进程能够接管并追加。
#[tokio::test]
async fn sdv_process_death_releases_writer() {
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("events.jsonl");
    let (mut worker, mut socket) = start_worker("storage_jsonl_child", &target).await;
    receive(&mut socket, "persisted");
    worker.0.kill().unwrap();
    assert!(!worker.0.wait().unwrap().success());
    let logs = logs(500);
    logs.append_jsonl(target.clone(), json!(2)).await.unwrap();
    assert_eq!(
        logs.read_jsonl(target, 0, 5).await.unwrap(),
        [json!(1), json!(2)]
    );
    logs.close_and_drain().await.unwrap();
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 2);
}

fn logs(wait: u64) -> LocalJsonlBackend {
    LocalJsonlBackend::new(StorageConfig {
        jsonl_lock_timeout_ms: wait,
        jsonl_flush_interval_ms: 5,
        ..StorageConfig::default()
    })
    .unwrap()
}

#[tokio::test]
async fn storage_jsonl_child() {
    let Some((mut socket, target)) = child_channel() else {
        return;
    };
    let logs = logs(500);
    logs.append_jsonl(target.clone(), json!(1)).await.unwrap();
    send(socket.get_mut(), "persisted");
    receive(&mut socket, "close");
    logs.close_jsonl(target).await.unwrap();
    send(socket.get_mut(), "closed");
}

/// 集成验收：两个服务进程同时持有并操作同一个数据库。
///
/// # 测试步骤
/// 两次插入期间保持父进程的数据库连接打开，最后确认两条记录均存在。
#[tokio::test]
async fn sdv_process_database_shared_access() {
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("records.sqlite");
    let parent = LocalSqliteBackend::new(StorageConfig::default()).unwrap();
    let database = parent.open_database(target.clone()).await.unwrap();
    database
        .db_ensure_schema(DbSchema {
            tables: vec![DbTableSchema {
                name: "records".into(),
                columns: vec![DbColumn {
                    name: "id".into(),
                    value_type: DbColumnType::Integer,
                    nullable: false,
                }],
                primary_key: vec!["id".into()],
                indexes: Vec::new(),
            }],
        })
        .await
        .unwrap();
    let (mut worker, mut socket) = start_worker("storage_database_child", &target).await;
    receive(&mut socket, "opened");
    database.db_insert("records".into(), row(1)).await.unwrap();
    send(socket.get_mut(), "insert");
    receive(&mut socket, "committed");
    assert_eq!(
        database
            .db_query("records".into(), DbFilter::default())
            .await
            .unwrap(),
        [row(1), row(2)]
    );
    assert!(worker.0.wait().unwrap().success());
    parent.close_and_drain().await.unwrap();
}

fn row(id: i64) -> DbRecord {
    DbRecord::from([("id".into(), DbValue::Integer(id))])
}

#[tokio::test]
async fn storage_database_child() {
    let Some((mut socket, target)) = child_channel() else {
        return;
    };
    let backend = LocalSqliteBackend::new(StorageConfig::default()).unwrap();
    let database = backend.open_database(target).await.unwrap();
    send(socket.get_mut(), "opened");
    receive(&mut socket, "insert");
    database.db_insert("records".into(), row(2)).await.unwrap();
    assert_eq!(
        database
            .db_count("records".into(), DbFilter::default())
            .await
            .unwrap(),
        2
    );
    send(socket.get_mut(), "committed");
    backend.close_and_drain().await.unwrap();
}

use super::{id, record, table};
use codeagent_plugin_storage::{LocalSqliteBackend, StorageConfig};
use std::{
    future::Future,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    task::Poll,
    time::Duration,
};
use storage_contracts::storage::*;

/// 回调返回错误或发生 panic 时，不重放回调，也不保存其候选修改。
#[tokio::test]
async fn sdv_database_callback_failure() {
    let root = tempfile::tempdir().unwrap();
    let backend = LocalSqliteBackend::new(StorageConfig::default()).unwrap();
    let first = backend
        .open_database(root.path().join("first.sqlite"))
        .await
        .unwrap();
    let independent = backend
        .open_database(root.path().join("other.sqlite"))
        .await
        .unwrap();
    for handle in [&first, &independent] {
        handle
            .db_ensure_schema(DbSchema {
                tables: vec![table("items")],
            })
            .await
            .unwrap();
        handle
            .db_insert("items".into(), record(1, 10))
            .await
            .unwrap();
    }
    let calls = Arc::new(AtomicUsize::new(0));
    for panic in [false, true] {
        let calls = calls.clone();
        let error = first
            .db_update_atomic(
                "items".into(),
                id(1),
                Box::new(move |mut row| {
                    calls.fetch_add(1, Ordering::SeqCst);
                    row.insert("value".into(), DbValue::Integer(999));
                    assert!(!panic, "intentional callback panic");
                    Err(StorageError::InvalidUpdate("caller rejected change".into()))
                }),
            )
            .await
            .unwrap_err();
        assert!(matches!(error, StorageError::InvalidUpdate(_)));
        assert_eq!(
            first.db_query("items".into(), id(1)).await.unwrap(),
            [record(1, 10)]
        );
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    independent
        .db_update(
            "items".into(),
            id(1),
            DbRecord::from([("value".into(), DbValue::Integer(20))]),
        )
        .await
        .unwrap();
    assert_eq!(
        independent.db_query("items".into(), id(1)).await.unwrap(),
        [record(1, 20)]
    );
    backend.close_and_drain().await.unwrap();
}

/// 完整读改写在阻塞期间始终持有事务，后续写入按接纳顺序执行。
#[tokio::test]
async fn sdv_database_mixed_writes_and_transaction_serialization() {
    let root = tempfile::tempdir().unwrap();
    let backend = LocalSqliteBackend::new(StorageConfig {
        max_pending_operations_per_resource: 4,
        ..StorageConfig::default()
    })
    .unwrap();
    let handle = backend
        .open_database(root.path().join("data.sqlite"))
        .await
        .unwrap();
    handle
        .db_ensure_schema(DbSchema {
            tables: vec![table("items")],
        })
        .await
        .unwrap();
    handle
        .db_insert("items".into(), record(1, 10))
        .await
        .unwrap();
    let (entered, started) = tokio::sync::oneshot::channel();
    let (release, paused) = std::sync::mpsc::channel();
    let atomic = handle.db_update_atomic(
        "items".into(),
        id(1),
        Box::new(move |row| {
            assert_eq!(row, record(1, 10));
            entered.send(()).unwrap();
            paused.recv_timeout(Duration::from_secs(5)).unwrap();
            Ok(DbRecord::from([("value".into(), DbValue::Integer(11))]))
        }),
    );
    let mut atomic = Box::pin(atomic);
    std::future::poll_fn(|cx| {
        assert!(atomic.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    })
    .await;
    tokio::time::timeout(Duration::from_secs(2), started)
        .await
        .unwrap()
        .unwrap();

    let mut ordinary = Box::pin(handle.db_update(
        "items".into(),
        id(1),
        DbRecord::from([("value".into(), DbValue::Integer(20))]),
    ));
    let mut group = Box::pin(handle.db_transaction(vec![
        DbWriteOperation::Update {
            table: "items".into(),
            filter: id(1),
            changes: DbRecord::from([("value".into(), DbValue::Integer(30))]),
        },
        DbWriteOperation::Insert {
            table: "items".into(),
            record: record(2, 40),
        },
    ]));
    let mut deletion = Box::pin(handle.db_delete("items".into(), id(2)));
    std::future::poll_fn(|cx| {
        assert!(ordinary.as_mut().poll(cx).is_pending());
        assert!(group.as_mut().poll(cx).is_pending());
        assert!(deletion.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    })
    .await;
    assert!(matches!(
        handle.db_count("items".into(), DbFilter::default()).await,
        Err(StorageError::ResourceLimit(_))
    ));
    // 关闭在这些命令之后发起，必须等待它们全部执行完毕。
    let mut close = Box::pin(handle.close());
    std::future::poll_fn(|cx| {
        assert!(close.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    })
    .await;
    release.send(()).unwrap();
    assert_eq!(atomic.await.unwrap(), record(1, 11));
    assert_eq!(ordinary.await.unwrap(), 1);
    assert_eq!(group.await.unwrap(), [1, 1]);
    assert_eq!(deletion.await.unwrap(), 1);
    close.await.unwrap();
    let reopened = backend
        .open_database(root.path().join("data.sqlite"))
        .await
        .unwrap();
    assert_eq!(
        reopened
            .db_query("items".into(), DbFilter::default())
            .await
            .unwrap(),
        [record(1, 30)]
    );
    backend.close_and_drain().await.unwrap();
}

use super::{BoundTarget, File, StorageError, StorageStage, WriterIo};
use std::{
    io::{self, Write},
    sync::Arc,
};

/// 单元测试：真实文件写入失败，以及写入器故障隔离状态的保留。
#[tokio::test]
async fn ut_jsonl_unknown_fault_rejects_every_following_operation() {
    use super::{Writer, WriterIo};
    use crate::{
        StorageConfig,
        resource::{Medium, OperationGate, ResourceRegistry},
    };
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("records.jsonl");
    std::fs::write(&path, b"0\n").unwrap();
    let target = Arc::new(BoundTarget::open(path.clone()).unwrap());
    let config = StorageConfig::default();
    let registry = ResourceRegistry::new();
    let gate = OperationGate::new(&config);
    let entry = registry
        .acquire(target.key(Medium::Jsonl).unwrap())
        .unwrap();
    let slot = gate.begin_open(&entry).unwrap().opened().unwrap();
    let lease = target.try_writer_lock().unwrap().unwrap();
    let io = WriterIo {
        target,
        file: Some(File::open(&path).unwrap()),
        max_line: 100,
        write_hook: None,
    };
    let writer = Writer::start_with_io(io, lease, slot, entry, config);
    let append = writer
        .append(&gate, b"1\n".to_vec(), gate.reserve_payload(2).unwrap())
        .unwrap();
    let barrier = writer.barrier(&gate).unwrap();

    assert!(matches!(
        append.await.unwrap(),
        Err(StorageError::UnknownState {
            recovery: Some(_),
            ..
        })
    ));
    assert!(matches!(
        barrier.await.unwrap(),
        Err(StorageError::UnknownState { .. })
    ));
    assert!(matches!(
        writer.append(&gate, b"2\n".to_vec(), gate.reserve_payload(2).unwrap()),
        Err(StorageError::ResourceFaulted)
    ));
    assert!(matches!(
        writer.read(&gate, 0, 8),
        Err(StorageError::ResourceFaulted)
    ));
    assert!(matches!(
        writer.barrier(&gate),
        Err(StorageError::ResourceFaulted)
    ));
    assert!(matches!(
        writer.close().await,
        Err(StorageError::UnknownState { .. })
    ));
    assert_eq!(std::fs::read(path).unwrap(), b"0\n");
}

#[test]
fn ut_jsonl_rollback_stages() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("data.jsonl");
    std::fs::write(&path, b"0\n").unwrap();
    let target = Arc::new(BoundTarget::open(path.clone()).unwrap());
    let mut writer = WriterIo {
        target,
        file: None,
        max_line: 100,
        write_hook: None,
    };
    let error = writer
        .append_with(|file| {
            file.write_all(b"1\n2").unwrap();
            Err((
                StorageStage::Sync,
                io::Error::other("injected append sync error"),
            ))
        })
        .unwrap_err();
    assert!(matches!(
        error,
        StorageError::Io {
            stage: StorageStage::Sync,
            rolled_back: true,
            ..
        }
    ));
    assert_eq!(std::fs::read(&path).unwrap(), b"0\n");

    writer
        .append_with(|file| {
            file.write_all(b"3\n").unwrap();
            file.sync_all().map_err(|error| (StorageStage::Sync, error))
        })
        .unwrap();
    assert_eq!(std::fs::read(path).unwrap(), b"0\n3\n");
}

#[test]
fn ut_jsonl_failed_truncation_is_unknown() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("data.jsonl");
    std::fs::write(&path, b"0\n").unwrap();
    let target = Arc::new(BoundTarget::open(path.clone()).unwrap());
    let mut writer = WriterIo {
        target,
        file: Some(File::open(&path).unwrap()),
        max_line: 100,
        write_hook: None,
    };
    let error = writer
        .append_with(|_| {
            Err((
                StorageStage::Sync,
                io::Error::other("injected append sync error"),
            ))
        })
        .unwrap_err();

    let StorageError::UnknownState {
        stage: StorageStage::Sync,
        source,
        recovery: Some(recovery),
    } = error
    else {
        panic!("unexpected failure: {error}");
    };
    assert_eq!(source.to_string(), "injected append sync error");
    let rollback = recovery.downcast_ref::<StorageError>().unwrap();
    assert!(matches!(
        rollback,
        StorageError::Io {
            stage: StorageStage::Rollback,
            ..
        }
    ));
    assert_eq!(std::fs::read(path).unwrap(), b"0\n");
}

/// 调用方放弃等待后，其他关闭等待者仍能取得同一个关闭失败结果。
#[tokio::test]
async fn ut_cancelled_close_preserves_failure_for_the_next_waiter() {
    use super::Writer;
    use crate::{
        StorageConfig,
        resource::{Medium, OperationGate, ResourceRegistry},
    };

    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("invalid.jsonl");
    std::fs::write(&path, b"{broken}\n").unwrap();
    let target = Arc::new(BoundTarget::open(path.clone()).unwrap());
    let config = StorageConfig {
        jsonl_flush_interval_ms: 1_000,
        ..StorageConfig::default()
    };
    let registry = ResourceRegistry::new();
    let gate = OperationGate::new(&config);
    let resource = registry
        .acquire(target.key(Medium::Jsonl).unwrap())
        .unwrap();
    let slot = gate.begin_open(&resource).unwrap().opened().unwrap();
    let lease = target.try_writer_lock().unwrap().unwrap();
    let writer = Writer::start(target, lease, slot, resource, config);
    let payload = gate.reserve_payload(2).unwrap();
    let append = writer.append(&gate, b"1\n".to_vec(), payload).unwrap();

    let mut cancelled = Box::pin(writer.close());
    std::future::poll_fn(|cx| {
        use std::{future::Future, task::Poll};
        assert!(cancelled.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    })
    .await;
    drop(cancelled);

    assert!(matches!(
        append.await.unwrap(),
        Err(StorageError::Json { offset: 0, .. })
    ));
    assert!(matches!(
        writer.close().await,
        Err(StorageError::Json { offset: 0, .. })
    ));
    assert_eq!(std::fs::read(path).unwrap(), b"{broken}\n");
}

/// 单元测试：追加失败且已确认回滚时，覆盖该追加的屏障仍报错，后续独立屏障不受影响。
#[tokio::test]
async fn ut_jsonl_barrier_failure_scope() {
    use super::Writer;
    use crate::{
        StorageConfig,
        resource::{Medium, OperationGate, ResourceRegistry},
    };
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("records.jsonl");
    std::fs::write(&path, b"0\n").unwrap();
    let target = Arc::new(BoundTarget::open(path.clone()).unwrap());
    let config = StorageConfig::default();
    let gate = OperationGate::new(&config);
    let registry = ResourceRegistry::new();
    let entry = registry
        .acquire(target.key(Medium::Jsonl).unwrap())
        .unwrap();
    let slot = gate.begin_open(&entry).unwrap().opened().unwrap();
    let lease = target.try_writer_lock().unwrap().unwrap();
    let io = WriterIo {
        target,
        file: None,
        max_line: 100,
        write_hook: Some(Box::new(|file| {
            file.write_all(b"1\n2").unwrap();
            Err((
                StorageStage::Sync,
                io::Error::other("injected batch sync error"),
            ))
        })),
    };
    let writer = Writer::start_with_io(io, lease, slot, entry, config);
    let first = writer
        .append(&gate, b"1\n".to_vec(), gate.reserve_payload(2).unwrap())
        .unwrap();
    let second = writer
        .append(&gate, b"2\n".to_vec(), gate.reserve_payload(2).unwrap())
        .unwrap();
    let barrier = writer.barrier(&gate).unwrap();
    for reply in [first, second, barrier] {
        assert!(matches!(
            reply.await.unwrap(),
            Err(StorageError::Io {
                rolled_back: true,
                ..
            })
        ));
    }
    assert_eq!(std::fs::read(&path).unwrap(), b"0\n");
    let next = writer
        .append(&gate, b"3\n".to_vec(), gate.reserve_payload(2).unwrap())
        .unwrap();
    let barrier = writer.barrier(&gate).unwrap();
    next.await.unwrap().unwrap();
    barrier.await.unwrap().unwrap();
    writer.close().await.unwrap();
    assert_eq!(std::fs::read(path).unwrap(), b"0\n3\n");
}

/// 单元测试：指定批次完成同步前，不得向其中任何追加请求返回成功。
#[tokio::test]
async fn ut_jsonl_sync_before_ack() {
    use super::Writer;
    use crate::{
        StorageConfig,
        resource::{Medium, OperationGate, ResourceRegistry},
    };
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("records.jsonl");
    let target = Arc::new(BoundTarget::open(path.clone()).unwrap());
    let config = StorageConfig::default();
    let gate = OperationGate::new(&config);
    let registry = ResourceRegistry::new();
    let entry = registry
        .acquire(target.key(Medium::Jsonl).unwrap())
        .unwrap();
    let slot = gate.begin_open(&entry).unwrap().opened().unwrap();
    let lease = target.try_writer_lock().unwrap().unwrap();
    let (entered, started) = tokio::sync::oneshot::channel();
    let (release, paused) = std::sync::mpsc::channel();
    let io = WriterIo {
        target,
        file: None,
        max_line: 100,
        write_hook: Some(Box::new(move |file| {
            file.write_all(b"1\n2\n").unwrap();
            entered.send(()).unwrap();
            paused
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
            file.sync_all().map_err(|error| (StorageStage::Sync, error))
        })),
    };
    let writer = Writer::start_with_io(io, lease, slot, entry, config);
    let mut first = writer
        .append(&gate, b"1\n".to_vec(), gate.reserve_payload(2).unwrap())
        .unwrap();
    let mut second = writer
        .append(&gate, b"2\n".to_vec(), gate.reserve_payload(2).unwrap())
        .unwrap();
    let barrier = writer.barrier(&gate).unwrap();
    started.await.unwrap();
    assert!(matches!(
        first.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));
    assert!(matches!(
        second.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));
    release.send(()).unwrap();
    first.await.unwrap().unwrap();
    second.await.unwrap().unwrap();
    barrier.await.unwrap().unwrap();
    writer.close().await.unwrap();
    assert_eq!(std::fs::read(path).unwrap(), b"1\n2\n");
}

/// 后接纳的批次仍在等待时，已满足前序条件的屏障应当能够返回。
#[tokio::test]
async fn ut_jsonl_barrier_order() {
    use super::Writer;
    use crate::{
        StorageConfig,
        resource::{Medium, OperationGate, ResourceRegistry},
    };
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("prefix.jsonl");
    let target = Arc::new(BoundTarget::open(path.clone()).unwrap());
    let config = StorageConfig {
        jsonl_flush_interval_ms: 60_000,
        ..StorageConfig::default()
    };
    let gate = OperationGate::new(&config);
    let registry = ResourceRegistry::new();
    let entry = registry
        .acquire(target.key(Medium::Jsonl).unwrap())
        .unwrap();
    let slot = gate.begin_open(&entry).unwrap().opened().unwrap();
    let lease = target.try_writer_lock().unwrap().unwrap();
    let writer = Writer::start(target, lease, slot, entry, config);
    // 接纳这些请求期间不让出执行权，确保队列顺序严格为“追加、屏障、追加”。
    let first = writer
        .append(&gate, b"1\n".to_vec(), gate.reserve_payload(2).unwrap())
        .unwrap();
    let barrier = writer.barrier(&gate).unwrap();
    let mut later = writer
        .append(&gate, b"2\n".to_vec(), gate.reserve_payload(2).unwrap())
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(2), barrier)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    first.await.unwrap().unwrap();
    assert!(matches!(
        later.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));
    assert_eq!(std::fs::read(&path).unwrap(), b"1\n");
    writer.close().await.unwrap();
    later.await.unwrap().unwrap();
    assert_eq!(std::fs::read(path).unwrap(), b"1\n2\n");
}

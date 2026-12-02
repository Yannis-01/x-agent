use super::{BoundTarget, StorageError, StorageStage, failure, prepare, save_file_with};
use std::io::{self, Write};

/// 调用方取消等待，不能提前释放已接纳文件操作的在途许可。
#[tokio::test]
async fn ut_file_cancelled_caller_drains_actual_write() {
    use super::{LocalFileBackend, StorageConfig, save_file};
    use std::{future::Future, sync::Arc, task::Poll, time::Duration};
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("drained");
    std::fs::write(&path, b"old").unwrap();
    let backend = Arc::new(LocalFileBackend::new(StorageConfig::default()).unwrap());
    let worker = backend.clone();
    let target = path.clone();
    let (entered, started) = tokio::sync::oneshot::channel();
    let (release, paused) = std::sync::mpsc::channel();
    let caller = tokio::spawn(async move {
        worker
            .run(target, 3, move |target| {
                entered.send(()).unwrap();
                paused.recv_timeout(Duration::from_secs(5)).unwrap();
                save_file(target, b"new".to_vec())
            })
            .await
    });
    started.await.unwrap();
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    let mut close = Box::pin(backend.close_and_drain());
    std::future::poll_fn(|cx| {
        assert!(close.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    })
    .await;
    assert_eq!(std::fs::read(&path).unwrap(), b"old");
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(2), close)
        .await
        .unwrap();
    assert_eq!(std::fs::read(path).unwrap(), b"new");
}

#[test]
fn ut_file_write_stage_failure() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("data");
    std::fs::write(&path, b"old").unwrap();
    let target = BoundTarget::open(path.clone()).unwrap();

    let error = save_file_with(
        target,
        b"new",
        |file, _| {
            file.write_all(b"partial").unwrap();
            Err(failure(
                StorageStage::Write,
                io::Error::other("injected write error"),
            ))
        },
        |_| panic!("publication sync cannot run after a staging write failure"),
    )
    .unwrap_err();

    assert!(matches!(
        error,
        StorageError::Io {
            stage: StorageStage::Write,
            ..
        }
    ));
    assert_eq!(std::fs::read(path).unwrap(), b"old");
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 1);
}

#[test]
fn ut_file_sync_after_rename() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("data");
    std::fs::write(&path, b"old").unwrap();
    let target = BoundTarget::open(path.clone()).unwrap();
    let mut sync_calls = 0;

    let error = save_file_with(target, b"new", prepare, |_| {
        sync_calls += 1;
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        Err(io::Error::other("injected namespace sync error"))
    })
    .unwrap_err();

    assert!(matches!(
        error,
        StorageError::UnknownState {
            stage: StorageStage::DirectorySync,
            ..
        }
    ));
    assert_eq!(sync_calls, 1);
    assert_eq!(std::fs::read(path).unwrap(), b"new");
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 1);
}

/// 临时文件同步失败时，不得发布新版本或遗留本次临时文件。
#[test]
fn ut_file_staging_sync_failure() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("data");
    std::fs::write(&path, b"old").unwrap();
    let target = BoundTarget::open(path.clone()).unwrap();
    let error = save_file_with(
        target,
        b"new",
        |file, data| {
            file.write_all(data).unwrap();
            Err(failure(
                StorageStage::Sync,
                io::Error::other("injected staging sync error"),
            ))
        },
        |_| panic!("publication must not follow a staging sync failure"),
    )
    .unwrap_err();
    assert!(matches!(
        error,
        StorageError::Io {
            stage: StorageStage::Sync,
            ..
        }
    ));
    assert_eq!(std::fs::read(path).unwrap(), b"old");
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 1);
}

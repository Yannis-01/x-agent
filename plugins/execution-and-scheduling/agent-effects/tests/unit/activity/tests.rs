//! 模拟等待方被取消时阻塞任务仍持有写入租约。

use super::*;

#[tokio::test]
async fn drain_rejects_new_work_and_waits_for_detached_writer_exit() {
    let tasks = Arc::new(DispatchActivity::default());
    let lease = tasks.admit().unwrap();
    let (ready, started) = tokio::sync::oneshot::channel();
    let (release, finish) = std::sync::mpsc::channel();
    let writer = tokio::task::spawn_blocking(move || {
        let _lease = lease;
        ready.send(()).unwrap();
        finish.recv().unwrap();
    });
    started.await.unwrap();
    drop(writer);
    assert_eq!(
        tasks
            .close_and_drain(Duration::ZERO)
            .await
            .unwrap_err()
            .kind(),
        io::ErrorKind::TimedOut
    );
    assert!(matches!(tasks.admit(), Err(ErrorCategory::Cancelled)));
    release.send(()).unwrap();
    tasks.close_and_drain(Duration::from_secs(1)).await.unwrap();
}

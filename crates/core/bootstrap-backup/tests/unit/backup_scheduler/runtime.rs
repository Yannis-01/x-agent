//! 验证维护期间自动备份的接纳、恢复和停机行为。

use super::*;
use crate::backup_catalog::continuous::candidates;

#[tokio::test(start_paused = true)]
async fn maintenance_defers_daily_and_continuous_backups_until_resumed() {
    let (temp, scheduler) = fixture();
    let directory = scheduler.directory.clone();
    let (stop, signal) = watch::channel(false);
    let writes = DetachedWrites::default();
    writes.pause();
    let lock = Arc::new(lock_data_dir(temp.path()).unwrap());
    let run = codeagent_plugin_updates_and_operations::backup::scheduler::run(
        scheduler, signal, lock, writes.clone(),
    );
    tokio::pin!(run);

    // 让两个首次 tick 都就绪，再验证调度没有派发任一批次。
    assert!(futures_util::poll!(&mut run).is_pending());
    tokio::time::advance(Duration::from_millis(1)).await;
    assert!(futures_util::poll!(&mut run).is_pending());
    writes.wait_for_idle().await;
    assert!(!directory.exists());

    // 从此处起涉及阻塞线程和实盘 I/O，按实际时间等待两个恢复点。
    tokio::time::resume();
    writes.resume();
    let expected = async {
        loop {
            let has_daily = fs::read_dir(&directory).is_ok_and(|entries| {
                entries
                    .filter_map(Result::ok)
                    .any(|entry| entry.file_name().to_str().and_then(date_suffix).is_some())
            });
            let has_wal = candidates(&directory).is_ok_and(|entries| !entries.is_empty());
            if has_daily && has_wal {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::select! {
        result = tokio::time::timeout(Duration::from_secs(5), expected) => result.unwrap(),
        () = &mut run => panic!("backup scheduler stopped during maintenance recovery"),
    }
    stop.send(true).unwrap();
    run.await;
}

#[tokio::test(start_paused = true)]
async fn stopping_while_paused_does_not_wait_for_operator_resume() {
    let (temp, scheduler) = fixture();
    let (stop, signal) = watch::channel(false);
    let writes = DetachedWrites::default();
    writes.pause();
    let lock = Arc::new(lock_data_dir(temp.path()).unwrap());
    let run = codeagent_plugin_updates_and_operations::backup::scheduler::run(
        scheduler, signal, lock, writes,
    );
    tokio::pin!(run);
    assert!(futures_util::poll!(&mut run).is_pending());
    tokio::time::advance(Duration::from_millis(1)).await;
    assert!(futures_util::poll!(&mut run).is_pending());
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(1), run)
        .await
        .unwrap();
}

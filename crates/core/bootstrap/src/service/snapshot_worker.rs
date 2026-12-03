//! 处理主库已经提交的 Session 快照检查。

use super::access::detached_writes::DetachedWrites;
use crate::persistence::SNAPSHOT_SCHEMA_VERSION;
use session_management_contracts::SnapshotCapture;
use std::{
    fs::File,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    sync::{Notify, watch},
    task::JoinHandle,
    time::MissedTickBehavior,
};

mod backend;
pub(super) use backend::{SnapshotCapturePlugin, SnapshotCaptureService};

pub(super) fn start(
    store: Arc<SnapshotCaptureService>,
    wake: Arc<Notify>,
    mut stop: watch::Receiver<bool>,
    instance_lock: Arc<File>,
    writes: DetachedWrites,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut retry = tokio::time::interval(Duration::from_secs(2));
        retry.set_missed_tick_behavior(MissedTickBehavior::Skip);
        while !*stop.borrow() {
            tokio::select! {
                biased;
                _ = stop.changed() => break,
                _ = wake.notified() => {},
                _ = retry.tick() => {},
            }
            // 唤醒已收到时等待闸门，退出维护后立即检查持久待办。
            let Some(permit) = writes.wait_admit(&mut stop).await else {
                break;
            };
            let (store, stop, lease) = (store.clone(), stop.clone(), instance_lock.clone());
            if let Err(error) = tokio::task::spawn_blocking(move || {
                // 异步任务被撤回后仍保留许可和实例锁，维护排空会等待实际写入结束。
                let (_permit, _guard) = (permit, lease);
                check_pending(store.as_ref(), &stop);
            })
            .await
            {
                tracing::warn!(%error, "snapshot background task interrupted");
            }
        }
    })
}

fn check_pending(store: &dyn SnapshotCapture, stop: &watch::Receiver<bool>) {
    let mut after = String::new();
    while !*stop.borrow() {
        let sessions = match store.pending_sessions(&after) {
            Ok(sessions) if sessions.is_empty() => return,
            Ok(sessions) => sessions,
            Err(error) => {
                tracing::warn!(%error, "could not read pending snapshot checks");
                return;
            }
        };
        for session in sessions {
            if *stop.borrow() {
                return;
            }
            let began = Instant::now();
            match store.check_pending(&session, SNAPSHOT_SCHEMA_VERSION) {
                Ok(published) => report_completion(published, began.elapsed()),
                Err(error) => {
                    // 失败保留同一任务。继续当前批次，避免单个会话挡住后续工作。
                    tracing::warn!(%error, "pending snapshot check deferred");
                }
            }
            after = session;
        }
    }
}

fn report_completion(published: bool, elapsed: Duration) {
    // 单纯检查不计入新快照耗时，失败已在事务调用处独立记录。
    if !published {
        return;
    }
    crate::observability::storage_metrics::record_snapshot_duration(elapsed);
    if elapsed > Duration::from_secs(2) {
        tracing::warn!(target: "codeagent_observability",
            elapsed_ms = elapsed.as_secs_f64() * 1000.0, "session_snapshot_slow");
    }
}

#[cfg(test)]
#[path = "../../tests/unit/service/snapshot_worker/tests.rs"]
mod tests;

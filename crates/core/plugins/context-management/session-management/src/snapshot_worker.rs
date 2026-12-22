//! Background processing of committed session snapshot checks.

use agent_runtime_activity::DetachedWrites;
use context_management_contracts::SnapshotCapture;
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

/// Runs pending checks with the host's write gate and instance lease.
pub fn spawn_snapshot_worker(
    store: Arc<dyn SnapshotCapture>,
    wake: Arc<Notify>,
    mut stop: watch::Receiver<bool>,
    instance_lock: Arc<File>,
    writes: DetachedWrites,
    report_completion: fn(bool, Duration),
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut retry = tokio::time::interval(Duration::from_secs(2));
        retry.set_missed_tick_behavior(MissedTickBehavior::Skip);
        while !stopped(&stop) {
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
                check_pending(store.as_ref(), &stop, report_completion);
            })
            .await
            {
                agent_telemetry::event!(Warn, "snapshot background task interrupted");
                tracing::warn!(
                    { "error.type" = crate::diagnostics::join_error_type(&error) },
                    "snapshot background task interrupted"
                );
            }
        }
    })
}

fn stopped(stop: &watch::Receiver<bool>) -> bool {
    *stop.borrow() || stop.has_changed().is_err()
}

fn check_pending(
    store: &dyn SnapshotCapture,
    stop: &watch::Receiver<bool>,
    report_completion: fn(bool, Duration),
) {
    let mut after = String::new();
    while !stopped(stop) {
        let sessions = match store.pending_sessions(&after) {
            Ok(sessions) if sessions.is_empty() => return,
            Ok(sessions) => sessions,
            Err(error) => {
                agent_telemetry::event!(Warn, "could not read pending snapshot checks");
                tracing::warn!(
                    { "error.type" = crate::diagnostics::snapshot_error_type(error) },
                    "could not read pending snapshot checks"
                );
                return;
            }
        };
        for session in sessions {
            if stopped(stop) {
                return;
            }
            let began = Instant::now();
            match store.check_pending(&session, crate::turn_storage::SNAPSHOT_SCHEMA_VERSION) {
                Ok(published) => report_completion(published, began.elapsed()),
                Err(error) => {
                    // 失败保留同一任务。继续当前批次，避免单个会话挡住后续工作。
                    agent_telemetry::event!(Warn, "pending snapshot check deferred");
                    tracing::warn!(
                        session_id = session.as_str(),
                        "error.type" = crate::diagnostics::snapshot_error_type(error),
                        "pending snapshot check deferred"
                    );
                }
            }
            after = session;
        }
    }
}

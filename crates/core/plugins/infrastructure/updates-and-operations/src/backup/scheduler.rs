//! Recurring daily and WAL backup work and its blocking write lifetime.

use agent_runtime_activity::DetachedWrites;
use std::{fs::File, io, sync::Arc, time::Duration};
use tokio::{sync::watch, task::JoinHandle, time::MissedTickBehavior};

const CHECK_INTERVAL: Duration = Duration::from_secs(60);
const WAL_INTERVAL: Duration = Duration::from_secs(5);

pub trait BackupTaskBackend: Clone + Send + 'static {
    fn daily(
        &self,
        already_verified: Option<&str>,
        stop: watch::Receiver<bool>,
        check_prior_backups: bool,
    ) -> io::Result<String>;

    fn wal(&self, stop: watch::Receiver<bool>) -> io::Result<()>;
}

/// Start the recurring task. Joining it drains the current batch. A blocking batch retains its
/// write permit and instance lease even when the asynchronous task is aborted.
pub fn spawn(
    backend: impl BackupTaskBackend,
    stop: watch::Receiver<bool>,
    instance_lock: Arc<File>,
    writes: DetachedWrites,
) -> JoinHandle<()> {
    tokio::spawn(run(backend, stop, instance_lock, writes))
}

pub async fn run(
    backend: impl BackupTaskBackend,
    mut stop: watch::Receiver<bool>,
    instance_lock: Arc<File>,
    writes: DetachedWrites,
) {
    let mut checks = tokio::time::interval(CHECK_INTERVAL);
    checks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut wal_checks = tokio::time::interval(WAL_INTERVAL);
    wal_checks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut already_verified: Option<String> = None;
    let mut first_check = true;
    while !*stop.borrow() {
        tokio::select! {
            biased;
            changed = stop.changed() => {
                if changed.is_err() || *stop.borrow() {
                    break;
                }
            }
            _ = checks.tick() => {
                let Some(permit) = writes.wait_admit(&mut stop).await else {
                    break;
                };
                let scheduler = backend.clone();
                let previous = already_verified.clone();
                let signal = stop.clone();
                let backup_lock = instance_lock.clone();
                let check_prior_backups = std::mem::take(&mut first_check);
                match tokio::task::spawn_blocking(move || {
                    // 阻塞批次可能在调度任务取消后继续写盘，实例锁和维护许可随批次释放。
                    let _guard = backup_lock;
                    let _permit = permit;
                    scheduler.daily(previous.as_deref(), signal, check_prior_backups)
                }).await {
                    Ok(Ok(date)) => already_verified = Some(date),
                    Ok(Err(error)) if error.kind() == io::ErrorKind::Interrupted && stopped(&stop) => break,
                    Ok(Err(error)) => tracing::warn!(%error, "daily SQLite backup check failed"),
                    Err(error) => tracing::warn!(%error, "daily SQLite backup task failed"),
                }
            }
            _ = wal_checks.tick() => {
                let Some(permit) = writes.wait_admit(&mut stop).await else {
                    break;
                };
                let scheduler = backend.clone();
                let signal = stop.clone();
                let backup_lock = instance_lock.clone();
                match tokio::task::spawn_blocking(move || {
                    let _guard = backup_lock;
                    let _permit = permit;
                    scheduler.wal(signal)
                }).await {
                    Ok(Ok(())) => (),
                    Ok(Err(error)) if matches!(error.kind(), io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock) => (),
                    Ok(Err(error)) => tracing::warn!(kind = ?error.kind(), "continuous WAL capture failed; previous archive retained"),
                    Err(error) => tracing::warn!(%error, "continuous WAL capture task failed"),
                }
            }
        }
    }
}

fn stopped(signal: &watch::Receiver<bool>) -> bool {
    *signal.borrow() || signal.has_changed().is_err()
}

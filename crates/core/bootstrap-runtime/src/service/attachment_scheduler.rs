//! 单实例定时运行有界附件回收批次。

use super::access::detached_writes::DetachedWrites;
use codeagent_plugin_session_management::storage::SqliteStore;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use codeagent_plugin_session_management::storage::UnixAttachmentFiles as ManagedAttachmentFiles;
#[cfg(windows)]
use codeagent_plugin_session_management::storage::WindowsAttachmentFiles as ManagedAttachmentFiles;
use std::{fs::File, path::PathBuf, sync::Arc, time::Duration};
use tokio::{sync::watch, time::MissedTickBehavior};

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod artifacts;

const CHECK_INTERVAL: Duration = Duration::from_secs(60);

pub(super) struct AttachmentScheduler {
    store: SqliteStore,
    data_dir: PathBuf,
}

impl AttachmentScheduler {
    pub(super) fn new(store: SqliteStore, data_dir: PathBuf) -> Self {
        Self { store, data_dir }
    }

    pub(super) async fn run(
        self,
        mut stop: watch::Receiver<bool>,
        instance_lock: Arc<File>,
        background: DetachedWrites,
    ) {
        let mut ticks = tokio::time::interval(CHECK_INTERVAL);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        // 首个批次补偿启动阶段失败的重排，后续仅在上一轮异常时重排。
        let mut recover_claims = true;
        while !stopped(&stop) {
            tokio::select! {
                biased;
                _ = stop.changed() => {}
                _ = ticks.tick() => {
                    let Some(permit) = background.wait_admit(&mut stop).await else {
                        return;
                    };
                    let store = self.store.clone();
                    let data_dir = self.data_dir.clone();
                    let stop = stop.clone();
                    let batch_lock = instance_lock.clone();
                    // 排空等待真正的阻塞批次结束，包括最后的 SQLite 收尾。
                    let result = tokio::task::spawn_blocking(move || {
                        let (_instance, _permit) = (batch_lock, permit);
                        if stopped(&stop) {
                            return Ok(());
                        }
                        if recover_claims {
                            // 上一轮已经退出。若提交完成状态失败，下一轮可安全重排遗留认领。
                            store.recover_attachment_gc_claims()?;
                            store.recover_session_artifact_gc()?;
                        }
                        // 从恢复接纳后的当前时间重新判断到期，避免沿用暂停前的窗口。
                        run_batch(&store, data_dir, &stop)
                    }).await;
                    recover_claims = !matches!(result, Ok(Ok(())));
                    match result {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => tracing::warn!(
                            {"error.type" = crate::persistence::storage_error_type(&error)},
                            "attachment GC batch failed"
                        ),
                        Err(error) => tracing::warn!(
                            {"error.type" = super::task_error_type(&error)},
                            "attachment GC task failed"
                        ),
                    }
                }
            }
        }
    }
}

fn stopped(stop: &watch::Receiver<bool>) -> bool {
    *stop.borrow() || stop.has_changed().is_err()
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
fn run_batch(
    store: &SqliteStore,
    data_dir: PathBuf,
    stop: &watch::Receiver<bool>,
) -> codeagent_plugin_session_management::storage::StorageResult<()> {
    use codeagent_plugin_session_management::storage::AttachmentCleanupOutcome;

    let (now, retry_at) = store.attachment_gc_window()?;
    // 首次认领再打开附件目录，空库和维护视图均无需初始化文件适配器。
    let mut files = None;
    let report = store.sweep_attachment_gc(
        &now,
        &retry_at,
        || stopped(stop),
        |name| {
            let directory = files.get_or_insert_with(|| ManagedAttachmentFiles::open(&data_dir));
            let result = match directory {
                Ok(directory) => directory
                    .remove_verified_until(name, || stopped(stop))
                    .map_err(|error| error.kind()),
                Err(error) => Err(error.kind()),
            };
            match result {
                Ok(()) => AttachmentCleanupOutcome::Removed,
                Err(std::io::ErrorKind::Interrupted) if stopped(stop) => {
                    AttachmentCleanupOutcome::Retry
                }
                Err(category) => {
                    // 只记录稳定错误分类，日志不暴露用户目录和附件名。
                    tracing::warn!(?category, "attachment file cleanup deferred");
                    AttachmentCleanupOutcome::Retry
                }
            }
        },
    )?;
    tracing::debug!(
        removed = report.removed,
        deferred = report.deferred,
        "attachment GC check completed"
    );
    artifacts::run_batch(store, &data_dir, stop, &now, &retry_at)
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn run_batch(
    _store: &SqliteStore,
    _data_dir: PathBuf,
    _stop: &watch::Receiver<bool>,
) -> codeagent_plugin_session_management::storage::StorageResult<()> {
    Ok(())
}

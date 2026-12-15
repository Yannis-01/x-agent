//! 服务退出协调和最终快照。

use super::backup_scheduler::BackupScheduler;
use codeagent_plugin_session_management::capture_shutdown_snapshots;
use codeagent_plugin_session_management::storage::SqliteStore;
use context_management_contracts::SnapshotCapture;
use std::{fs::File, future::pending, io, sync::Arc};
use tokio::sync::watch;

#[derive(Clone)]
pub(crate) struct ShutdownSignal(pub(super) watch::Receiver<bool>);

/// 外部宿主撤回服务 Future 时，也要通知已接收的连接与后台任务退出。
pub(super) struct StopOnDrop(pub(super) watch::Sender<bool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        let _ = self.0.send(true);
    }
}

pub(crate) async fn wait_for_shutdown(signal: Option<ShutdownSignal>) {
    if let Some(ShutdownSignal(mut receiver)) = signal {
        let _ = receiver.wait_for(|stopped| *stopped).await;
    } else {
        pending::<()>().await;
    }
}

/// 调用方先排空写请求和后台任务，再封存最后的持久状态。
pub(super) async fn finalize_storage(
    store: SqliteStore,
    capture: Arc<dyn SnapshotCapture>,
    instance_lock: Arc<File>,
    backup: Option<BackupScheduler>,
) -> io::Result<()> {
    tokio::task::spawn_blocking(move || {
        // 等待者取消时，阻塞写入仍持有实例锁。最后归档的 WAL 必须覆盖停机快照。
        let _guard = instance_lock;
        let snapshots = capture_shutdown_snapshots(&store, capture.as_ref());
        let wal = backup.map_or(Ok(()), |scheduler| scheduler.finish_wal_capture());
        if let Err(error) = &wal {
            tracing::warn!(kind = ?error.kind(), "final WAL capture failed");
        }
        snapshots.and(wal)
    })
    .await
    .map_err(io::Error::other)?
}

use core_runtime_services::shutdown::{LifecyclePhase, ShutdownError};

#[derive(Debug, thiserror::Error)]
#[error("{outcome}: {source}")]
struct PhaseError {
    outcome: ShutdownError,
    #[source]
    source: io::Error,
}

pub(super) fn phase_error(phase: LifecyclePhase, source: io::Error) -> io::Error {
    let kind = source.kind();
    let outcome = if phase == LifecyclePhase::Drain && kind == io::ErrorKind::TimedOut {
        ShutdownError::DrainTimedOut
    } else {
        ShutdownError::Failed(phase)
    };
    io::Error::new(kind, PhaseError { outcome, source })
}

pub(super) fn outcome(error: &io::Error) -> ShutdownError {
    error
        .get_ref()
        .and_then(|source| source.downcast_ref::<PhaseError>())
        .map_or(
            ShutdownError::Failed(LifecyclePhase::StopAdmission),
            |error| error.outcome,
        )
}

#[cfg(test)]
#[path = "../../tests/unit/service/shutdown/tests.rs"]
mod tests;

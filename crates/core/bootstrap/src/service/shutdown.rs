//! 服务退出协调和最终快照。

use super::backup_scheduler::BackupScheduler;
use crate::persistence::SNAPSHOT_SCHEMA_VERSION;
use codeagent_plugin_session_management::storage::SqliteStore;
use session_management_contracts::{SnapshotCapture, SnapshotCaptureRequest, SnapshotTrigger};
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
        let snapshots = capture_snapshots(
            &store,
            capture.as_ref(),
            "shutdown",
            SnapshotTrigger::Shutdown,
        );
        let wal = backup.map_or(Ok(()), |scheduler| scheduler.finish_wal_capture());
        if let Err(error) = &wal {
            tracing::warn!(kind = ?error.kind(), "final WAL capture failed");
        }
        snapshots.and(wal)
    })
    .await
    .map_err(io::Error::other)?
}

pub(super) fn capture_snapshots(
    store: &SqliteStore,
    capture: &dyn SnapshotCapture,
    prefix: &str,
    trigger: SnapshotTrigger,
) -> io::Result<()> {
    let now = store.current_utc_timestamp().map_err(io::Error::other)?;
    let mut first_error = None;
    for session in store.list_session_ids().map_err(io::Error::other)? {
        let result = (|| {
            let head = store
                .event_head(&session)
                .map_err(io::Error::other)?
                .unwrap_or_default();
            let snapshot_id = format!("{prefix}:{session}:{head}");
            capture
                .capture(SnapshotCaptureRequest {
                    session_id: &session,
                    snapshot_id: &snapshot_id,
                    schema_version: SNAPSHOT_SCHEMA_VERSION,
                    trigger,
                    created_at: &now,
                })
                .map_err(io::Error::other)?;
            Ok::<_, io::Error>(())
        })();
        if let Err(error) = result {
            tracing::warn!(%error, "final session snapshot failed");
            first_error.get_or_insert(error);
        }
    }
    first_error.map_or(Ok(()), Err)
}

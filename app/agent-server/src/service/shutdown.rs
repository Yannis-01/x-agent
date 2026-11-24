//! 服务退出协调和最终快照。

use crate::persistence::SNAPSHOT_SCHEMA_VERSION;
use agent_contracts::{SnapshotCapture, SnapshotCaptureRequest, SnapshotTrigger};
use agent_storage_sqlite::SqliteStore;
use std::{future::pending, io};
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

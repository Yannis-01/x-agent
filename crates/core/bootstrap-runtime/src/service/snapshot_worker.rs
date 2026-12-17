//! 处理主库已经提交的 Session 快照检查。

use super::access::detached_writes::DetachedWrites;
#[cfg(test)]
use context_management_contracts::SnapshotCapture;
use std::{fs::File, sync::Arc, time::Duration};
use tokio::{
    sync::{Notify, watch},
    task::JoinHandle,
};

mod backend;
pub(super) use backend::{SnapshotCapturePlugin, SnapshotCaptureService};

pub(super) fn start(
    store: Arc<SnapshotCaptureService>,
    wake: Arc<Notify>,
    stop: watch::Receiver<bool>,
    instance_lock: Arc<File>,
    writes: DetachedWrites,
) -> JoinHandle<()> {
    codeagent_plugin_session_management::spawn_snapshot_worker(
        store,
        wake,
        stop,
        instance_lock,
        writes,
        report_completion,
    )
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

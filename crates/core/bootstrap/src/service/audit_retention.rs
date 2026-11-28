//! 单实例的审计过期维护任务，由可写服务装配并等待退出。

use super::{
    access::detached_writes::DetachedWrites,
    shutdown::{ShutdownSignal, wait_for_shutdown},
};
use codeagent_plugin_session_management::storage::SqliteStore;
use std::{fs::File, sync::Arc, time::Duration};
use tokio::{sync::watch, task::JoinHandle, time::MissedTickBehavior};

const CHECK_INTERVAL: Duration = Duration::from_secs(60);

pub(super) fn spawn(
    store: SqliteStore,
    mut stop: watch::Receiver<bool>,
    instance_lock: Arc<File>,
    writes: DetachedWrites,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticks = tokio::time::interval(CHECK_INTERVAL);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                () = wait_for_shutdown(Some(ShutdownSignal(stop.clone()))) => return,
                _ = ticks.tick() => {}
            }
            let Some(permit) = writes.wait_admit(&mut stop).await else {
                return;
            };
            let store = store.clone();
            let stop = stop.clone();
            let lock = instance_lock.clone();
            // 阻塞事务完成前保留许可及实例锁，供维护与停机可靠排空。
            match tokio::task::spawn_blocking(move || {
                let (_permit, _guard) = (permit, lock);
                if *stop.borrow() || stop.has_changed().is_err() {
                    return Ok(0);
                }
                store.prune_expired_audit_records()
            })
            .await
            {
                Ok(Ok(0)) => {}
                Ok(Ok(pruned)) => tracing::debug!(pruned, "expired audit batch pruned"),
                Ok(Err(_)) => tracing::warn!("audit retention transaction failed"),
                Err(_) => tracing::warn!("audit retention worker failed"),
            }
        }
    })
}

#[cfg(test)]
#[path = "../../tests/unit/service/audit_retention/tests.rs"]
mod tests;

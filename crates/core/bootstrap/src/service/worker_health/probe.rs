//! 主动 Worker 健康 RPC 使用确切管理代次和签名包的只读许可。

use super::{CheckSource, CheckStatus};
use crate::plugin_inventory::PluginDispatchFence;
use codeagent_plugin_extension_management::PluginManagerService;
use codeagent_plugin_sandbox_isolation::worker_host::remote::{RemoteError, WorkerProbeState};
use std::{fs::File, future::Future, sync::Arc, time::Duration};
use tokio::time::{Instant, timeout_at};

#[derive(Clone)]
pub(in crate::service) struct WorkerProbeFence {
    manager: Arc<PluginManagerService>,
    package: PluginDispatchFence,
    lease: Arc<File>,
}

impl WorkerProbeFence {
    pub(in crate::service) fn new(
        manager: Arc<PluginManagerService>,
        package: PluginDispatchFence,
        lease: Arc<File>,
    ) -> Self {
        Self {
            manager,
            package,
            lease,
        }
    }

    pub(super) async fn run<F>(
        &self,
        budget: Duration,
        ready: impl Fn() -> bool,
        probe: impl FnOnce(Duration) -> F,
    ) -> (CheckSource, CheckStatus)
    where
        F: Future<Output = Result<WorkerProbeState, RemoteError>>,
    {
        if !ready() || !self.manager.is_available() {
            return (CheckSource::Observation, CheckStatus::Unavailable);
        }
        if budget.is_zero() {
            return (CheckSource::Observation, CheckStatus::TimedOut);
        }
        let deadline = Instant::now() + budget;
        // 与只读业务调用共享撤销锁。撤销写入等待时，新探测不占用它的发布窗口。
        let fence = self.clone();
        let permit = tokio::task::spawn_blocking(move || {
            // HTTP 超时不取消同步锁查询。实例租约跟随真实查询直至退出。
            let _lease = &fence.lease;
            fence
                .manager
                .select_route(|| fence.package.try_read_dispatch_permit())
                .ok()?
                .ok()
        });
        let permit = match timeout_at(deadline, permit).await {
            Ok(Ok(Some(permit))) => permit,
            Ok(_) => return (CheckSource::Observation, CheckStatus::Unavailable),
            Err(_) => return (CheckSource::Observation, CheckStatus::TimedOut),
        };
        if !ready() || !self.manager.is_available() {
            return (CheckSource::Observation, CheckStatus::Unavailable);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return (CheckSource::Observation, CheckStatus::TimedOut);
        }
        let reply = timeout_at(deadline, probe(remaining)).await;
        let status = match reply {
            _ if !ready() || !self.manager.is_available() => CheckStatus::Unavailable,
            Ok(Ok(WorkerProbeState::Healthy)) => CheckStatus::Healthy,
            Ok(Ok(WorkerProbeState::Degraded)) => CheckStatus::Degraded,
            Err(_) | Ok(Err(RemoteError::Timeout)) => CheckStatus::TimedOut,
            _ => CheckStatus::Unavailable,
        };
        // 在持有精确包的许可时完成结果判定，不向之后的撤销争用新读锁。
        drop(permit);
        (CheckSource::Probe, status)
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/service/worker_health/probe/tests.rs"]
mod tests;

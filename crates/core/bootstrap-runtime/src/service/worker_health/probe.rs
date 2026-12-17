//! 主动 Worker 健康 RPC 使用确切管理代次和签名包的只读许可。

use super::{CheckSource, CheckStatus};
use crate::plugin_inventory::PluginDispatchFence;
use codeagent_plugin_extension_management::PluginManagerService;
use codeagent_plugin_runtime_diagnostics::worker_probe::{self, ProbeOutcome};
use codeagent_plugin_sandbox_isolation::worker_host::remote::{RemoteError, WorkerProbeState};
use std::{fs::File, future::Future, sync::Arc, time::Duration};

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
        worker_probe::run(
            budget,
            || ready() && self.manager.is_available(),
            {
                let fence = self.clone();
                move || {
                    // 同步许可查询可能晚于 HTTP 超时，实例租约须持有到查询退出。
                    let _lease = &fence.lease;
                    // 复用派发许可，让等待中的撤销写入优先于新探测。
                    fence
                        .manager
                        .select_route(|| fence.package.try_read_dispatch_permit())
                        .ok()?
                        .ok()
                }
            },
            |remaining| {
                let reply = probe(remaining);
                async move {
                    match reply.await {
                        Ok(WorkerProbeState::Healthy) => ProbeOutcome::Healthy,
                        Ok(WorkerProbeState::Degraded) => ProbeOutcome::Degraded,
                        Err(RemoteError::Timeout) => ProbeOutcome::TimedOut,
                        _ => ProbeOutcome::Unavailable,
                    }
                }
            },
        )
        .await
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/service/worker_health/probe/tests.rs"]
mod tests;

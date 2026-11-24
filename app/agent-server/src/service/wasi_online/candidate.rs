//! 在线选版前验证候选的真实回执，并遵守同一精确包的冷却与恢复状态。

use super::WasiSnapshot;
use crate::{
    service::plugin_admin_runtime::PluginAdminError, wasi_tool::invocation::WasiProbeOutcome,
};
use std::time::Duration;

const RECOVERY_BUDGET: Duration = Duration::from_secs(4);

impl WasiSnapshot {
    pub(super) async fn check_candidate_readiness(&self) -> Result<(), PluginAdminError> {
        if self.is_stopped() || self.exhausted_resource().is_some() {
            return Err(PluginAdminError::Denied);
        }
        if self.breaker_closed() {
            return closed_probe_result(self.probe().await, || self.ready_for_dispatch());
        }

        // 尚未发布的候选也须取得同一断路器的探测租约。冷却未结束立即拒绝，
        // 已冷却但不在监督列表的包可以在有限时间内完成原有三次复探。
        tokio::time::timeout(RECOVERY_BUDGET, async {
            loop {
                match self.recover_health().await {
                    WasiProbeOutcome::Healthy if self.ready_for_dispatch() => return Ok(()),
                    WasiProbeOutcome::Healthy => {}
                    WasiProbeOutcome::GuestFailed => return Err(PluginAdminError::Denied),
                    WasiProbeOutcome::Deferred => return Err(PluginAdminError::Unavailable),
                }
            }
        })
        .await
        .map_err(|_| PluginAdminError::Unavailable)?
    }
}

fn closed_probe_result(
    outcome: WasiProbeOutcome,
    ready: impl FnOnce() -> bool,
) -> Result<(), PluginAdminError> {
    match outcome {
        WasiProbeOutcome::Healthy if ready() => Ok(()),
        WasiProbeOutcome::Healthy | WasiProbeOutcome::Deferred => {
            Err(PluginAdminError::Unavailable)
        }
        WasiProbeOutcome::GuestFailed => Err(PluginAdminError::Denied),
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/service/wasi_online/candidate/tests.rs"]
mod tests;

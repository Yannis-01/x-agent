//! 原生 Provider 的接纳身份查询与审批续期回执重放。

use super::{
    super::{SchedulerSettings, supervise},
    DispatchRuntime,
};
use crate::mock_runtime::agent_loop::{
    CheckpointSealKey, KernelLimits, KernelModelProvider, KernelTextGateway, TextProviderIdentity,
};
use crate::{
    ServerState,
    approval::renewal::Renewal,
    service::plugin_admin_runtime::PluginAdminRuntime,
    turn_runner::{TurnRunnerError, selected_store},
};
use codeagent_plugin_session_management::storage::ApprovalRenewalReceipt;
use std::io;
use tokio::{sync::watch, task::spawn_blocking};

// 签名 Manifest 要求有效 SemVer，停用或失联快照无法与任何 Worker 匹配。
const NO_NATIVE_PROVIDER_VERSION: &str = "unavailable";

pub(crate) struct NativeDispatch<G> {
    /// 保持网关与宿主服务的生命周期一致。
    pub(crate) _gateway: G,
    pub(crate) runtime: PluginAdminRuntime,
    pub(crate) checkpoint_key: Option<CheckpointSealKey>,
    pub(crate) settings: SchedulerSettings,
}

impl<G: KernelTextGateway> NativeDispatch<G> {
    pub(crate) fn admission_identity(&self) -> TextProviderIdentity {
        self.runtime
            .provider_candidates()
            .0
            .and_then(|provider| provider.approval_provider_identity())
            .unwrap_or_else(|| TextProviderIdentity {
                plugin_id: self.runtime.configured_identity().0.to_owned().into(),
                plugin_version: NO_NATIVE_PROVIDER_VERSION.into(),
                config_digest: [0; 32],
            })
    }

    pub(crate) async fn run(
        &self,
        state: ServerState,
        maintenance_dispatch: Option<crate::scheduler::MaintenanceDispatch>,
        shutdown: watch::Receiver<bool>,
    ) -> io::Result<()> {
        supervise(
            state,
            maintenance_dispatch.as_ref(),
            self.settings,
            self.checkpoint_key.as_ref(),
            shutdown,
            self,
        )
        .await
    }
}

impl<G: KernelTextGateway> DispatchRuntime for NativeDispatch<G> {
    async fn renew(
        &self,
        state: &ServerState,
        command: Renewal,
        _limits: KernelLimits,
        _shutdown: watch::Receiver<bool>,
    ) -> Result<ApprovalRenewalReceipt, TurnRunnerError> {
        let state = state.clone();
        // 保留已有幂等回执，但不允许用 Provider 路由换发旧工具审批。
        spawn_blocking(move || {
            selected_store(&state)?
                .replay_renewal(&command.as_record())
                .map_err(TurnRunnerError::CheckpointStorage)
        })
        .await
        .map_err(TurnRunnerError::Background)??
        .ok_or(TurnRunnerError::ContextMismatch)
    }
}

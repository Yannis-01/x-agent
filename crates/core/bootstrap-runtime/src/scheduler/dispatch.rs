//! 审批续期按持久化绑定选择 Provider，重复请求重放已有回执。

use crate::mock_runtime::agent_loop::{KernelLimits, KernelModelProvider, KernelTextGateway};
use crate::{
    ServerState,
    approval::renewal::Renewal,
    turn_runner::{TurnRunner, TurnRunnerError, read_context_error, selected_store},
};
use agent_runtime_contracts::{TurnContextReadError, TurnDispatchRequest, TurnProviderBinding};
use codeagent_plugin_session_management::storage::ApprovalRenewalReceipt;
use std::future::Future;
use tokio::{sync::watch, task::spawn_blocking};

mod online;
pub(crate) use online::OnlineDispatch;
mod native;
pub(crate) use native::NativeDispatch;
mod static_model;
pub(super) use static_model::StaticDispatch;
mod catalog;
pub(super) use catalog::CatalogDispatch;
use codeagent_plugin_cac_llm::matches_provider_binding as matches_binding;

fn read_dispatch_binding(
    state: &ServerState,
    request: TurnDispatchRequest<'_>,
) -> Result<Option<TurnProviderBinding>, TurnRunnerError> {
    state
        .turn_context()
        .ok_or(TurnRunnerError::KernelUnavailable)?
        .read_dispatch_binding(request)
        .map_err(|error| match error {
            // 无法读取原绑定时拒绝续期，避免回退到默认模型。
            TurnContextReadError::Unavailable => TurnRunnerError::KernelUnavailable,
            other => read_context_error(other),
        })
}

enum RenewalBinding {
    Replay(ApprovalRenewalReceipt),
    Fresh(Renewal, Option<TurnProviderBinding>, String),
}

async fn renewal_binding(
    state: &ServerState,
    command: Renewal,
) -> Result<RenewalBinding, TurnRunnerError> {
    let owner = state.clone();
    spawn_blocking(move || {
        let request = command.as_record();
        let approval = selected_store(&owner)?;
        if let Some(receipt) = approval
            .replay_renewal(&request)
            .map_err(TurnRunnerError::CheckpointStorage)?
        {
            return Ok(RenewalBinding::Replay(receipt));
        }
        let checkpoint = approval
            .renewable_checkpoint(&request)
            .map_err(TurnRunnerError::CheckpointStorage)?
            .ok_or(TurnRunnerError::NotActive)?;
        let pinned = read_dispatch_binding(
            &owner,
            TurnDispatchRequest {
                turn_id: &checkpoint.turn_id,
                session_id: &checkpoint.session_id,
                expected_state_version: request.suspended_version,
            },
        )?;
        Ok(RenewalBinding::Fresh(
            command,
            pinned,
            checkpoint.session_id,
        ))
    })
    .await
    .map_err(TurnRunnerError::Background)?
}

pub(super) trait DispatchRuntime: Sync {
    /// 校验原始绑定并处理一次审批续期。
    fn renew(
        &self,
        state: &ServerState,
        command: Renewal,
        limits: KernelLimits,
        shutdown: watch::Receiver<bool>,
    ) -> impl Future<Output = Result<ApprovalRenewalReceipt, TurnRunnerError>> + Send;
}

impl<P: KernelModelProvider, G: KernelTextGateway> DispatchRuntime for TurnRunner<'_, P, G> {
    async fn renew(
        &self,
        state: &ServerState,
        command: Renewal,
        limits: KernelLimits,
        shutdown: watch::Receiver<bool>,
    ) -> Result<ApprovalRenewalReceipt, TurnRunnerError> {
        self.renew_expired_approval(state, command, limits, shutdown)
            .await
    }
}

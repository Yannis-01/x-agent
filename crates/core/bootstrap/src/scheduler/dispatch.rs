//! 调度周期共用同一上限、排空和审批状态机，具体运行时由每个作业选定。

use crate::{
    ServerState,
    approval::renewal::Renewal,
    turn_runner::{
        TurnRunOutcome, TurnRunner, TurnRunnerError, read_context_error, selected_store,
    },
};
use agent_runtime_contracts::{TurnContextReadError, TurnDispatchRequest, TurnProviderBinding};
use codeagent_plugin_agent_runtime::v1::agent_loop::{
    KernelContext, KernelLimits, KernelModelProvider, KernelTextGateway,
};
use codeagent_plugin_agent_runtime::v1::application::TurnSnapshot;
use codeagent_plugin_session_management::storage::{ApprovalRenewalReceipt, LinkedApprovalState};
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
#[cfg(test)]
#[path = "../../tests/unit/scheduler/dispatch/tests.rs"]
mod tests;

fn matches_binding(provider: &impl KernelModelProvider, pin: &TurnProviderBinding) -> bool {
    provider
        .approval_provider_identity()
        .is_some_and(|identity| {
            identity.plugin_id == pin.plugin_id
                && identity.plugin_version == pin.plugin_version
                && hex::encode(identity.config_digest) == pin.config_digest
        })
}

async fn load_pin(
    state: &ServerState,
    turn: &TurnSnapshot,
) -> Result<Option<TurnProviderBinding>, TurnRunnerError> {
    let state = state.clone();
    let turn = turn.clone();
    spawn_blocking(move || {
        read_dispatch_binding(
            &state,
            TurnDispatchRequest {
                turn_id: turn.turn_id.as_str(),
                session_id: turn.session_id.as_str(),
                expected_state_version: turn.state_version,
            },
        )
    })
    .await
    .map_err(TurnRunnerError::Background)?
}

fn read_dispatch_binding(
    state: &ServerState,
    request: TurnDispatchRequest<'_>,
) -> Result<Option<TurnProviderBinding>, TurnRunnerError> {
    state
        .turn_context()
        .ok_or(TurnRunnerError::KernelUnavailable)?
        .read_dispatch_binding(request)
        .map_err(|error| match error {
            // 派发尚未领取执行权。保持原版本等待可用端口，避免回退到默认模型。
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
    fn execute(
        &self,
        state: &ServerState,
        turn: &TurnSnapshot,
        context: KernelContext,
        approval: Option<LinkedApprovalState>,
        shutdown: watch::Receiver<bool>,
    ) -> impl Future<Output = Result<Option<TurnRunOutcome>, TurnRunnerError>> + Send;

    fn renew(
        &self,
        state: &ServerState,
        command: Renewal,
        limits: KernelLimits,
        shutdown: watch::Receiver<bool>,
    ) -> impl Future<Output = Result<ApprovalRenewalReceipt, TurnRunnerError>> + Send;
}

impl<P: KernelModelProvider, G: KernelTextGateway> DispatchRuntime for TurnRunner<'_, P, G> {
    async fn execute(
        &self,
        state: &ServerState,
        turn: &TurnSnapshot,
        context: KernelContext,
        approval: Option<LinkedApprovalState>,
        shutdown: watch::Receiver<bool>,
    ) -> Result<Option<TurnRunOutcome>, TurnRunnerError> {
        match approval {
            Some(outcome) => {
                self.run_scheduled_approval(state, turn, context, outcome, shutdown)
                    .await
            }
            None => self
                .run_scheduled(state, turn, context, &shutdown)
                .await
                .map(Some),
        }
    }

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

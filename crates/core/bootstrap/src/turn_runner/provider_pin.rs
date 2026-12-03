//! 模型调用前确认当前 Turn 的持久装配身份。

use crate::{
    ServerState,
    turn_runner::{TurnRunnerError, read_context_error},
};
use agent_runtime_contracts::{
    ProviderConfigBinding, ProviderTurnScope, TurnContextReadError, TurnProviderVerificationError,
};
use codeagent_plugin_agent_runtime::v1::agent_loop::{
    KernelModelProvider, KernelRunError, KernelUsage, TextProviderIdentity, TurnMachine,
};
use core_contracts::{CallContext, ErrorCategory, TurnId};

#[cfg(test)]
#[path = "../../tests/unit/turn_runner/provider_pin/tests.rs"]
mod tests;

pub(super) struct ProviderDispatchPin {
    identity: Option<TextProviderIdentity>,
    pin_if_missing: bool,
}

impl ProviderDispatchPin {
    pub(super) fn new(provider: &impl KernelModelProvider) -> Self {
        Self {
            identity: provider.approval_provider_identity(),
            pin_if_missing: provider.pins_dispatch_configuration(),
        }
    }

    pub(super) async fn verify(
        &self,
        state: &ServerState,
        machine: &TurnMachine,
        call: &CallContext,
    ) -> Result<(), KernelRunError> {
        if call.is_cancelled() || machine.is_cancelled() {
            return Err(kernel_error(ErrorCategory::Cancelled));
        }
        let (Some(session), Some(workspace)) = (&call.session_id, &call.workspace_id) else {
            return Err(kernel_error(ErrorCategory::Validation));
        };
        let state = state.clone();
        let turn = machine.turn_id.to_string();
        let version = machine.state_version;
        let session = session.to_string();
        let workspace = workspace.to_string();
        let owner = call.subject_id.to_string();
        let identity = self.identity.clone();
        let pin_if_missing = self.pin_if_missing;
        let model_scope = model_scope(&state);
        tokio::task::spawn_blocking(move || {
            let store = state
                .turn_context()
                .ok_or_else(|| kernel_error(ErrorCategory::Unavailable))?;
            store
                .verify_credential_scope(&turn, model_scope.as_deref())
                .map_err(verification_error)?;
            let digest = identity.as_ref().map(|id| hex::encode(id.config_digest));
            let candidate = identity
                .as_ref()
                .zip(digest.as_deref())
                .map(|(id, config_digest)| ProviderConfigBinding {
                    plugin_id: id.plugin_id.as_ref(),
                    plugin_version: id.plugin_version.as_ref(),
                    config_digest,
                });
            store
                .verify_provider_binding(
                    &ProviderTurnScope {
                        turn_id: &turn,
                        session_id: &session,
                        turn_version: version,
                        owner_id: &owner,
                        workspace_id: &workspace,
                    },
                    candidate,
                    pin_if_missing,
                )
                .map_err(verification_error)
        })
        .await
        .map_err(|_| kernel_error(ErrorCategory::Unavailable))?
    }
}

pub(super) async fn verify_approval_credential_route(
    state: &ServerState,
    turn: &TurnId,
) -> Result<(), TurnRunnerError> {
    let scope = model_scope(state);
    let state = state.clone();
    let turn = turn.to_string();
    tokio::task::spawn_blocking(move || {
        state
            .turn_context()
            .ok_or(TurnRunnerError::KernelUnavailable)?
            .verify_credential_scope(&turn, scope.as_deref())
            .map_err(|error| match error {
                TurnProviderVerificationError::Conflict => TurnRunnerError::PinnedRouteUnavailable,
                TurnProviderVerificationError::Unavailable => TurnRunnerError::KernelUnavailable,
                TurnProviderVerificationError::Backend(error) => {
                    read_context_error(TurnContextReadError::Backend(error))
                }
            })
    })
    .await
    .map_err(TurnRunnerError::Background)?
}

fn model_scope(state: &ServerState) -> Option<String> {
    state
        .model_credentials
        .as_ref()
        .map(|credentials| credentials.scope().to_owned())
}

fn kernel_error(category: ErrorCategory) -> KernelRunError {
    KernelRunError {
        category,
        usage: KernelUsage::default(),
    }
}

fn verification_error(error: TurnProviderVerificationError) -> KernelRunError {
    match error {
        TurnProviderVerificationError::Conflict => kernel_error(ErrorCategory::Conflict),
        _ => kernel_error(ErrorCategory::Unavailable),
    }
}

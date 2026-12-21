//! 按 Turn 接纳时保存的引用和配置身份选择 Provider。

use super::{DispatchRuntime, StaticDispatch};
use crate::mock_runtime::agent_loop::{
    CheckpointSealKey, KernelLimits, KernelModelProvider, KernelTextGateway,
};
use crate::{ServerState, approval::renewal::Renewal, turn_runner::TurnRunnerError};
use agent_runtime_contracts::{TurnAdmissionScope, TurnProviderBinding};
use codeagent_plugin_session_management::storage::ApprovalRenewalReceipt;
use core_contracts::ModelRouteScope;
use model_access_contracts::services::{LlmRuntime, ModelProviderService};
use tokio::sync::watch;

pub(in crate::scheduler) struct CatalogDispatch<'a, G> {
    pub catalog: &'a LlmRuntime,
    pub gateway: &'a G,
    pub checkpoint_key: Option<&'a CheckpointSealKey>,
}

impl<G: KernelTextGateway> CatalogDispatch<'_, G> {
    fn provider(
        &self,
        scope: Option<&ModelRouteScope>,
        pin: Option<&TurnProviderBinding>,
    ) -> Option<ModelProviderService> {
        codeagent_plugin_cac_llm::resolve_bound_provider(self.catalog, scope, pin?)
    }

    fn dispatch<'a, P: KernelModelProvider>(&'a self, provider: &'a P) -> StaticDispatch<'a, P, G> {
        StaticDispatch {
            provider,
            provider_ready: None,
            gateway: self.gateway,
            observer: None,
            checkpoint_key: self.checkpoint_key,
            model_runtime: None,
        }
    }
}

impl<G: KernelTextGateway> DispatchRuntime for CatalogDispatch<'_, G> {
    async fn renew(
        &self,
        state: &ServerState,
        command: Renewal,
        limits: KernelLimits,
        shutdown: watch::Receiver<bool>,
    ) -> Result<ApprovalRenewalReceipt, TurnRunnerError> {
        match super::renewal_binding(state, command).await? {
            super::RenewalBinding::Replay(receipt) => Ok(receipt),
            super::RenewalBinding::Fresh(command, pin, session_id) => {
                let scope = load_route_scope(state, &session_id).await?;
                let provider = self
                    .provider(scope.as_ref(), pin.as_ref())
                    .ok_or(TurnRunnerError::PinnedRouteUnavailable)?;
                self.dispatch(&provider)
                    .renew(state, command, limits, shutdown)
                    .await
            }
        }
    }
}

async fn load_route_scope(
    state: &ServerState,
    session_id: &str,
) -> Result<Option<ModelRouteScope>, TurnRunnerError> {
    let state = state.clone();
    let session_id = session_id.to_owned();
    tokio::task::spawn_blocking(move || {
        crate::model_scope::load_session_model_scope(
            &state,
            &session_id,
            TurnAdmissionScope::Launcher,
        )
        .map_err(|_| TurnRunnerError::PinnedRouteUnavailable)
    })
    .await
    .map_err(TurnRunnerError::Background)?
}

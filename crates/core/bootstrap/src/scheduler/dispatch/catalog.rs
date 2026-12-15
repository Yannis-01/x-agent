//! 按 Turn 接纳时保存的引用和配置身份选择 Provider。

use super::{DispatchRuntime, StaticDispatch, load_pin};
use crate::mock_runtime::{
    agent_loop::{
        CheckpointSealKey, KernelContext, KernelLimits, KernelModelProvider, KernelTextGateway,
    },
    application::TurnSnapshot,
};
use crate::{
    ServerState,
    approval::renewal::Renewal,
    model_inference::BoundTurnRuntime,
    scheduler::model_observation::TextObservation,
    turn_runner::{TurnRunOutcome, TurnRunnerError, close_scheduled_approval, reject_scheduled},
};
use agent_runtime_contracts::{TurnAdmissionScope, TurnProviderBinding};
use codeagent_plugin_session_management::storage::{ApprovalRenewalReceipt, LinkedApprovalState};
use core_contracts::{ErrorCategory, ModelRouteScope};
use model_access_contracts::services::{LlmRuntime, ModelProviderService};
use tokio::sync::watch;

pub(in crate::scheduler) struct CatalogDispatch<'a, G> {
    pub catalog: &'a LlmRuntime,
    pub gateway: &'a G,
    pub checkpoint_key: Option<&'a CheckpointSealKey>,
    pub memory_retrieval_enabled: bool,
}

impl<G: KernelTextGateway> CatalogDispatch<'_, G> {
    fn provider(
        &self,
        scope: Option<&ModelRouteScope>,
        pin: Option<&TurnProviderBinding>,
    ) -> Option<ModelProviderService> {
        codeagent_plugin_cac_llm::resolve_bound_provider(self.catalog, scope, pin?)
    }

    fn dispatch<'a, P: KernelModelProvider>(
        &'a self,
        provider: &'a P,
        observer: Option<&'a TextObservation>,
        model_runtime: Option<&'a BoundTurnRuntime<'a>>,
    ) -> StaticDispatch<'a, P, G> {
        StaticDispatch {
            provider,
            provider_ready: None,
            gateway: self.gateway,
            observer,
            checkpoint_key: self.checkpoint_key,
            memory_retrieval_enabled: self.memory_retrieval_enabled,
            memory_ranker: None,
            model_runtime,
        }
    }
}

impl<G: KernelTextGateway> DispatchRuntime for CatalogDispatch<'_, G> {
    async fn execute(
        &self,
        state: &ServerState,
        turn: &TurnSnapshot,
        mut context: KernelContext,
        approval: Option<LinkedApprovalState>,
        shutdown: watch::Receiver<bool>,
    ) -> Result<Option<TurnRunOutcome>, TurnRunnerError> {
        if let Some(disposition) =
            approval.filter(|outcome| *outcome != LinkedApprovalState::Approved)
        {
            let key = self
                .checkpoint_key
                .ok_or(TurnRunnerError::CheckpointKeyRequired)?;
            return close_scheduled_approval(state, turn, context, disposition, key).await;
        }
        let pin = load_pin(state, turn).await?;
        let scope = load_route_scope(state, turn.session_id.as_str()).await?;
        if let Some(scope) = &scope {
            context.call.subject_id = scope.owner_id.as_str().into();
            context.call.workspace_id = scope.workspace_id.as_deref().map(Into::into);
        }
        let Some(provider) = self.provider(scope.as_ref(), pin.as_ref()) else {
            if approval.is_none() {
                return reject_scheduled(state, turn, &context, shutdown, ErrorCategory::Conflict)
                    .await;
            }
            return Err(TurnRunnerError::PinnedRouteUnavailable);
        };
        let store = state.storage.as_ref().ok_or(TurnRunnerError::NoStorage)?;
        let observer = provider
            .text_provider_identity()
            .map(|identity| TextObservation::new(store.clone(), identity));
        let runtime = BoundTurnRuntime::new(&provider, state);
        self.dispatch(&provider, observer.as_ref(), Some(&runtime))
            .runner(state)?
            .execute(state, turn, context, approval, shutdown)
            .await
    }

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
                self.dispatch(&provider, None, None)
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

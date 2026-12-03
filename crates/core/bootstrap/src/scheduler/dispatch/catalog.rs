//! 按 Turn 接纳时保存的引用和配置身份选择 Provider。

use super::{DispatchRuntime, StaticDispatch, load_pin, matches_binding};
use crate::{
    ServerState,
    approval::renewal::Renewal,
    observability::component::ObservedProvider,
    scheduler::model_observation::TextObservation,
    turn_runner::{TurnRunOutcome, TurnRunnerError, close_scheduled_approval, reject_scheduled},
};
use agent_runtime_contracts::TurnProviderBinding;
use codeagent_plugin_agent_runtime::v1::{
    agent_loop::{
        CheckpointSealKey, KernelContext, KernelLimits, KernelModelProvider, KernelTextGateway,
    },
    application::TurnSnapshot,
};
use codeagent_plugin_session_management::storage::{ApprovalRenewalReceipt, LinkedApprovalState};
use core_contracts::{ErrorCategory, TextProviderIdentity};
use model_access_contracts::services::{LlmRuntime, ModelProviderService};
use tokio::sync::watch;

#[cfg(test)]
#[path = "../../../tests/unit/scheduler/dispatch/catalog.rs"]
mod tests;

pub(in crate::scheduler) struct CatalogDispatch<'a, G> {
    pub catalog: &'a LlmRuntime,
    pub gateway: &'a G,
    pub checkpoint_key: Option<&'a CheckpointSealKey>,
    pub memory_retrieval_enabled: bool,
}

impl<G: KernelTextGateway> CatalogDispatch<'_, G> {
    fn provider(&self, pin: Option<&TurnProviderBinding>) -> Option<ModelProviderService> {
        let pin = pin?;
        if let Some(model) = &pin.model {
            let provider = self.catalog.resolve(model)?;
            return matches_binding(&provider, pin).then_some(provider);
        }
        let mut config_digest = [0; 32];
        hex::decode_to_slice(&pin.config_digest, &mut config_digest).ok()?;
        self.catalog
            .resolve_unique_approval_identity(&TextProviderIdentity {
                plugin_id: pin.plugin_id.clone().into(),
                plugin_version: pin.plugin_version.clone().into(),
                config_digest,
            })
    }

    fn dispatch<'a, P: KernelModelProvider>(
        &'a self,
        provider: &'a P,
        observer: Option<&'a TextObservation>,
    ) -> StaticDispatch<'a, P, G> {
        StaticDispatch {
            provider,
            provider_ready: None,
            gateway: self.gateway,
            observer,
            checkpoint_key: self.checkpoint_key,
            memory_retrieval_enabled: self.memory_retrieval_enabled,
            memory_ranker: None,
        }
    }
}

impl<G: KernelTextGateway> DispatchRuntime for CatalogDispatch<'_, G> {
    async fn execute(
        &self,
        state: &ServerState,
        turn: &TurnSnapshot,
        context: KernelContext,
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
        let Some(provider) = self.provider(pin.as_ref()) else {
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
        self.dispatch(&ObservedProvider(&provider), observer.as_ref())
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
            super::RenewalBinding::Fresh(command, pin) => {
                let provider = self
                    .provider(pin.as_ref())
                    .ok_or(TurnRunnerError::PinnedRouteUnavailable)?;
                self.dispatch(&provider, None)
                    .renew(state, command, limits, shutdown)
                    .await
            }
        }
    }
}

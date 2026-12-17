//! Native Provider 每轮保留已验证进程租约，缺失或不匹配时直接收束。

use super::{
    super::{SchedulerSettings, model_observation::TextObservation, supervise},
    DispatchRuntime, load_pin, matches_binding,
};
use crate::mock_runtime::agent_loop::{
    CheckpointSealKey, KernelContext, KernelLimits, KernelModelProvider, KernelTextGateway,
    TextProviderIdentity,
};
use crate::mock_runtime::application::TurnSnapshot;
use crate::{
    ServerState,
    approval::renewal::Renewal,
    model_inference::BoundTurnRuntime,
    service::plugin_admin_runtime::PluginAdminRuntime,
    turn_runner::{
        TurnRunOutcome, TurnRunnerError, close_scheduled_approval, reject_scheduled, selected_store,
    },
};
use codeagent_plugin_cac_llm::provider_for_turn;
use codeagent_plugin_session_management::storage::{ApprovalRenewalReceipt, LinkedApprovalState};
use core_contracts::ErrorCategory;
use std::{io, sync::Arc};
use tokio::{sync::watch, task::spawn_blocking};

// 签名 Manifest 要求有效 SemVer，停用或失联快照无法与任何 Worker 匹配。
const NO_NATIVE_PROVIDER_VERSION: &str = "unavailable";

pub(crate) struct NativeDispatch<G> {
    pub(crate) gateway: G,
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
    async fn execute(
        &self,
        state: &ServerState,
        turn: &TurnSnapshot,
        context: KernelContext,
        approval: Option<LinkedApprovalState>,
        shutdown: watch::Receiver<bool>,
    ) -> Result<Option<TurnRunOutcome>, TurnRunnerError> {
        if let Some(disposition) = approval {
            // 已签名 Worker Provider 只提供模型文本，不拥有任何需审批的工具。
            if disposition == LinkedApprovalState::Approved {
                return Err(TurnRunnerError::ContextMismatch);
            }
            let key = self
                .checkpoint_key
                .as_ref()
                .ok_or(TurnRunnerError::CheckpointKeyRequired)?;
            return close_scheduled_approval(state, turn, context, disposition, key).await;
        }
        let store = state.storage.as_ref().ok_or(TurnRunnerError::NoStorage)?;
        let pin = load_pin(state, turn).await?;
        let (active, previous) = self.runtime.provider_candidates();
        let selected = match &pin {
            Some(pin) => active
                .into_iter()
                .chain(previous)
                .find(|provider| matches_binding(provider, pin)),
            None => active,
        };
        let Some(selected) = selected else {
            let category = if self.runtime.manager_available()
                && pin
                    .as_ref()
                    .is_some_and(|pin| pin.plugin_version != NO_NATIVE_PROVIDER_VERSION)
            {
                ErrorCategory::Conflict
            } else {
                ErrorCategory::Unavailable
            };
            return reject_scheduled(state, turn, &context, shutdown, category).await;
        };
        let observer = selected
            .text_provider_identity()
            .map(|identity| TextObservation::new(store.clone(), identity));
        let provider = provider_for_turn(selected.model_ref(), Arc::new(selected.clone()));
        let runtime = BoundTurnRuntime::new(&provider, state);
        let mut runner = state
            .turn_runner(&selected, &self.gateway)?
            .with_model_runtime(&runtime);
        if let Some(observer) = &observer {
            runner = runner.with_model_observer(observer);
        }
        if self.settings.memory_retrieval_enabled {
            runner = runner.with_memory_retrieval();
        }
        runner
            .run_scheduled(state, turn, context, &shutdown)
            .await
            .map(Some)
    }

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

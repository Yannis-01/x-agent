//! 固定 Provider 的作业通过绑定的 Kernel 工厂创建执行器。

use super::{DispatchRuntime, Renewal, TurnRunner, TurnRunnerError};
use crate::mock_runtime::agent_loop::{
    CheckpointSealKey, KernelLimits, KernelModelProvider, KernelTextGateway,
};
use crate::{
    ServerState, model_inference::BoundTurnRuntime, scheduler::model_observation::TextObservation,
    turn_runner::selected_store,
};
use codeagent_plugin_session_management::storage::ApprovalRenewalReceipt;
use tokio::{sync::watch, task::spawn_blocking};

pub(in crate::scheduler) struct StaticDispatch<'a, P, G> {
    pub(in crate::scheduler) provider: &'a P,
    pub(in crate::scheduler) provider_ready: Option<&'a (dyn Fn() -> bool + Sync)>,
    pub(in crate::scheduler) gateway: &'a G,
    pub(in crate::scheduler) observer: Option<&'a TextObservation>,
    pub(in crate::scheduler) checkpoint_key: Option<&'a CheckpointSealKey>,
    pub(in crate::scheduler) model_runtime: Option<&'a BoundTurnRuntime<'a>>,
}

impl<P: KernelModelProvider, G: KernelTextGateway> StaticDispatch<'_, P, G> {
    fn provider_is_ready(&self) -> bool {
        self.provider_ready.is_none_or(|ready| ready())
    }

    pub(in crate::scheduler) fn runner(
        &self,
        state: &ServerState,
    ) -> Result<TurnRunner<'_, P, G>, TurnRunnerError> {
        // 续期前核对绑定的内核代次。
        let mut runner = state.turn_runner(self.provider, self.gateway)?;
        if let Some(observer) = self.observer {
            runner = runner.with_model_observer(observer);
        }
        if let Some(runtime) = self.model_runtime {
            runner = runner.with_model_runtime(runtime);
        }
        if let Some(key) = self.checkpoint_key {
            runner = runner.with_checkpoint_key(key);
        }
        Ok(runner)
    }
}

impl<P: KernelModelProvider, G: KernelTextGateway> DispatchRuntime for StaticDispatch<'_, P, G> {
    async fn renew(
        &self,
        state: &ServerState,
        command: Renewal,
        limits: KernelLimits,
        shutdown: watch::Receiver<bool>,
    ) -> Result<ApprovalRenewalReceipt, TurnRunnerError> {
        if !self.provider_is_ready() {
            let state = state.clone();
            // 命令进入调度队列后，另一个相同请求可能已经写入原续签回执。
            return spawn_blocking(move || {
                selected_store(&state)?
                    .replay_renewal(&command.as_record())
                    .map_err(TurnRunnerError::CheckpointStorage)
            })
            .await
            .map_err(TurnRunnerError::Background)??
            .ok_or(TurnRunnerError::KernelUnavailable);
        }
        self.runner(state)?
            .renew(state, command, limits, shutdown)
            .await
    }
}

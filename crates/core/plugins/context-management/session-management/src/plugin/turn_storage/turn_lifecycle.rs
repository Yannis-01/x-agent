use core_contracts::{
    DurableTurnTransition, PublicModelError, TurnControlCommand, TurnControlReceipt,
    TurnLifecycleError, TurnLifecycleErrorKind, TurnLifecycleStore,
};

use agent_runtime_contracts::services::TurnLifecycleService;

use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
};

use std::{convert::Infallible, sync::Arc};

struct ManagedTurnLifecycle {
    backend: Arc<dyn TurnLifecycleStore>,
    cancellation: GenerationCancellation,
}

impl ManagedTurnLifecycle {
    fn backend(&self) -> Result<&dyn TurnLifecycleStore, TurnLifecycleError> {
        if self.cancellation.is_cancelled() {
            return Err(TurnLifecycleError::new(TurnLifecycleErrorKind::Unavailable));
        }
        // 已进入事务的同步操作自行提交或回滚。代次关闭只拒绝新的调用。
        Ok(self.backend.as_ref())
    }
}

impl TurnLifecycleStore for ManagedTurnLifecycle {
    fn pending_external_invocation(
        &self,
        turn_id: &str,
        version: i64,
    ) -> Result<bool, TurnLifecycleError> {
        self.backend()?
            .pending_external_invocation(turn_id, version)
    }

    fn find_control(
        &self,
        command: TurnControlCommand<'_>,
    ) -> Result<Option<TurnControlReceipt>, TurnLifecycleError> {
        self.backend()?.find_control(command)
    }

    fn commit_control(
        &self,
        command: TurnControlCommand<'_>,
        transition: DurableTurnTransition<'_>,
        promotion: Option<DurableTurnTransition<'_>>,
    ) -> Result<(), TurnLifecycleError> {
        self.backend()?
            .commit_control(command, transition, promotion)
    }

    fn commit_completion(
        &self,
        transition: DurableTurnTransition<'_>,
        promotion: Option<DurableTurnTransition<'_>>,
        output_json: Option<&str>,
    ) -> Result<(), TurnLifecycleError> {
        self.backend()?
            .commit_completion(transition, promotion, output_json)
    }

    fn commit_runtime_transition(
        &self,
        transition: DurableTurnTransition<'_>,
        promotion: Option<DurableTurnTransition<'_>>,
    ) -> Result<(), TurnLifecycleError> {
        self.backend()?
            .commit_runtime_transition(transition, promotion)
    }

    fn commit_model_failure(
        &self,
        transition: DurableTurnTransition<'_>,
        promotion: Option<DurableTurnTransition<'_>>,
        error: PublicModelError,
    ) -> Result<(), TurnLifecycleError> {
        self.backend()?
            .commit_model_failure(transition, promotion, error)
    }
}

pub struct TurnLifecyclePlugin;

impl Plugin for TurnLifecyclePlugin {
    type Config = Arc<dyn TurnLifecycleStore>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        TurnLifecycleService::NAME
    }

    fn prepare(&self, backend: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(backend)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        backend: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context.provide(Arc::new(TurnLifecycleService::new(Arc::new(
            ManagedTurnLifecycle {
                backend: backend.clone(),
                cancellation: context.cancellation(),
            },
        ))))?;
        Ok(())
    }
}

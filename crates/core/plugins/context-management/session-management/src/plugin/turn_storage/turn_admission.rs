use agent_runtime_contracts::{
    TurnAdmissionError, TurnAdmissionPlan, TurnAdmissionReceipt, TurnAdmissionRequest,
    TurnAdmissionStore, TurnAdmissionWrite,
};

use agent_runtime_contracts::services::TurnAdmissionService;

use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
};

use std::{convert::Infallible, sync::Arc};

struct ManagedTurnAdmission {
    backend: Arc<dyn TurnAdmissionStore>,
    generation: GenerationCancellation,
}

impl ManagedTurnAdmission {
    fn backend(&self) -> Result<&dyn TurnAdmissionStore, TurnAdmissionError> {
        if self.generation.is_cancelled() {
            return Err(TurnAdmissionError::Unavailable(None));
        }
        Ok(self.backend.as_ref())
    }
}

impl TurnAdmissionStore for ManagedTurnAdmission {
    fn queue_capacity(&self) -> usize {
        self.backend.queue_capacity()
    }

    fn check_admission_health(&self) -> Result<(), TurnAdmissionError> {
        self.backend()?.check_admission_health()
    }

    fn inspect_admission(
        &self,
        request: TurnAdmissionRequest<'_>,
    ) -> Result<Option<TurnAdmissionReceipt>, TurnAdmissionError> {
        self.backend()?.inspect_admission(request)
    }

    fn commit_admission(
        &self,
        plan: TurnAdmissionPlan<'_>,
    ) -> Result<TurnAdmissionWrite, TurnAdmissionError> {
        self.backend()?.commit_admission(plan)
    }
}

pub struct TurnAdmissionPlugin;

impl Plugin for TurnAdmissionPlugin {
    type Config = Arc<dyn TurnAdmissionStore>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        TurnAdmissionService::NAME
    }

    fn prepare(&self, backend: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(backend)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        backend: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        ctx.provide(Arc::new(TurnAdmissionService::new(Arc::new(
            ManagedTurnAdmission {
                backend: Arc::clone(backend),
                generation: ctx.cancellation(),
            },
        ))))?;
        Ok(())
    }
}

//! 绑定启动时装配的可信接纳存储，拒绝已退出代次的新写入。

use agent_contracts::{
    TurnAdmissionError, TurnAdmissionPlan, TurnAdmissionReceipt, TurnAdmissionRequest,
    TurnAdmissionStore, TurnAdmissionWrite,
};
use cordis_kernel::{
    ApplyContext, GenerationCancellation, InjectSpec, Plugin, ResourceError, Service,
};
use std::{convert::Infallible, sync::Arc};

pub(crate) struct TurnAdmissionPlugin;

pub(crate) struct TurnAdmissionService {
    backend: Arc<dyn TurnAdmissionStore>,
    generation: GenerationCancellation,
}

impl Service for TurnAdmissionService {
    const NAME: &'static str = "codeagent.turn.admission";
}

impl TurnAdmissionService {
    fn backend(&self) -> Result<&dyn TurnAdmissionStore, TurnAdmissionError> {
        if self.generation.is_cancelled() {
            return Err(TurnAdmissionError::Unavailable(None));
        }
        Ok(self.backend.as_ref())
    }
}

impl TurnAdmissionStore for TurnAdmissionService {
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
        ctx: ApplyContext,
        backend: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        ctx.provide(Arc::new(TurnAdmissionService {
            backend: Arc::clone(backend),
            generation: ctx.cancellation(),
        }))?;
        Ok(())
    }
}

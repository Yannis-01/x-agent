use agent_runtime_contracts::{
    TurnAdmissionError, TurnAdmissionPlan, TurnAdmissionReceipt, TurnAdmissionRequest,
    TurnAdmissionStore, TurnAdmissionWrite,
};

use agent_runtime_contracts::services::TurnAdmissionService;

use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
};

use std::{convert::Infallible, sync::Arc};

use crate::storage::SqliteStore;

/// 受插件生命周期约束的 SQLite Turn 受理服务。
pub struct SqliteTurnAdmissionService {
    backend: Arc<SqliteStore>,
    generation: GenerationCancellation,
}

impl Service for SqliteTurnAdmissionService {
    const NAME: &'static str = "codeagent.turn.admission.sqlite";
}

impl SqliteTurnAdmissionService {
    fn backend(&self) -> Result<&SqliteStore, TurnAdmissionError> {
        if self.generation.is_cancelled() {
            return Err(TurnAdmissionError::Unavailable(None));
        }
        Ok(self.backend.as_ref())
    }

    /// 提交 Turn 受理计划，并在同一事务中记录所绑定模型的可选显示名。
    pub fn commit_admission_with_model_name(
        &self,
        plan: TurnAdmissionPlan<'_>,
        model_name: Option<&str>,
    ) -> Result<TurnAdmissionWrite, TurnAdmissionError> {
        self.backend()?
            .commit_admission_with_model_name(plan, model_name)
    }
}

impl TurnAdmissionStore for SqliteTurnAdmissionService {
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
        self.commit_admission_with_model_name(plan, None)
    }
}

pub struct TurnAdmissionPlugin;

impl Plugin for TurnAdmissionPlugin {
    type Config = Arc<SqliteStore>;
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
        let admission = Arc::new(SqliteTurnAdmissionService {
            backend: Arc::clone(backend),
            generation: ctx.cancellation(),
        });
        ctx.provide(Arc::new(TurnAdmissionService::new(admission.clone())))?;
        ctx.provide(admission)?;
        Ok(())
    }
}

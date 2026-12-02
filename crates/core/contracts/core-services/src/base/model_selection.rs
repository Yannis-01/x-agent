use super::LlmRuntime;
use cordis_rs::Service;
use core_contracts::{
    ModelRef, ModelSelectionBackend, ModelSelectionCatalog, ModelSelectionError,
    SessionModelChoice, TurnAdmissionScope,
};

/// 供宿主选模、会话创建和 Turn 接纳共同消费的服务。
pub struct ModelSelector(Box<dyn ModelSelectionBackend>);

impl ModelSelector {
    pub fn new(backend: impl ModelSelectionBackend + 'static) -> Self {
        Self(Box::new(backend))
    }
}

impl Service for ModelSelector {
    const NAME: &'static str = "codeagent.model.selection";
}

impl ModelSelectionBackend for ModelSelector {
    fn current(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
    ) -> Result<SessionModelChoice, ModelSelectionError> {
        self.0.current(session_id, scope)
    }

    fn select_for_session(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
        model: &ModelRef,
    ) -> Result<(), ModelSelectionError> {
        self.0.select_for_session(session_id, scope, model)
    }

    fn default_preference(
        &self,
        scope: TurnAdmissionScope<'_>,
    ) -> Result<Option<ModelRef>, ModelSelectionError> {
        self.0.default_preference(scope)
    }

    fn set_default(
        &self,
        scope: TurnAdmissionScope<'_>,
        model: Option<&ModelRef>,
    ) -> Result<(), ModelSelectionError> {
        self.0.set_default(scope, model)
    }

    fn initial_model(
        &self,
        scope: TurnAdmissionScope<'_>,
    ) -> Result<ModelRef, ModelSelectionError> {
        self.0.initial_model(scope)
    }
}

impl ModelSelectionCatalog for LlmRuntime {
    fn deployment_default(&self) -> &ModelRef {
        self.default_model()
    }

    fn is_available(&self, model: &ModelRef) -> bool {
        self.resolve(model).is_some()
    }
}

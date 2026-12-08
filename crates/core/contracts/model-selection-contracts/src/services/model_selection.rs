use agent_runtime_contracts::TurnAdmissionScope;
use cordis_rs::Service;
use core_contracts::{ModelRef, ModelRole, ModelRouteScope};
use model_access_contracts::{ModelSelectionBackend, ModelSelectionError, SessionModelChoice};

/// 供宿主选模、会话创建和 Turn 接纳共同消费的服务。
pub struct ModelSelector(Box<dyn ModelSelectionBackend>);

impl ModelSelector {
    pub fn new(backend: impl ModelSelectionBackend + 'static) -> Self {
        Self(Box::new(backend))
    }

    /// 按已获准访问的会话解析角色模型，供可信的进程内调用者使用。
    ///
    /// 处理外部请求时，宿主通过 [`ModelSelectionBackend::resolve_role`] 传入已核验的授权范围。
    pub fn resolve_role_for_session(
        &self,
        session_id: &str,
        role: ModelRole,
    ) -> Result<ModelRef, ModelSelectionError> {
        self.0
            .resolve_role(role, Some(session_id), Some(TurnAdmissionScope::Launcher))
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

    fn restore_default(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
    ) -> Result<ModelRef, ModelSelectionError> {
        self.0.restore_default(session_id, scope)
    }

    fn resolve_role(
        &self,
        role: ModelRole,
        session_id: Option<&str>,
        scope: Option<TurnAdmissionScope<'_>>,
    ) -> Result<ModelRef, ModelSelectionError> {
        self.0.resolve_role(role, session_id, scope)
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

    fn initial_model_for(
        &self,
        scope: TurnAdmissionScope<'_>,
        routes: &ModelRouteScope,
    ) -> Result<ModelRef, ModelSelectionError> {
        self.0.initial_model_for(scope, routes)
    }
}

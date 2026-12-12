use agent_runtime_contracts::TurnAdmissionScope;
use cordis_rs::Service;
use core_contracts::{ModelRef, ModelRole, ModelRouteScope};
use model_access_contracts::{ModelSelectionBackend, ModelSelectionError, SessionModelChoice};

type DefaultUpdate = dyn Fn(TurnAdmissionScope<'_>, Option<&ModelRef>) -> Result<Option<ModelRef>, ModelSelectionError>
    + Send
    + Sync;

type CatalogFallback = dyn Fn(Option<&ModelRouteScope>) -> Option<ModelRef> + Send + Sync;

/// 供宿主选模、会话创建和 Turn 接纳共同消费的服务。
pub struct ModelSelector {
    backend: Box<dyn ModelSelectionBackend>,
    default_update: Option<Box<DefaultUpdate>>,
    catalog_fallback: Option<Box<CatalogFallback>>,
}

impl ModelSelector {
    pub fn new(backend: impl ModelSelectionBackend + 'static) -> Self {
        Self {
            backend: Box::new(backend),
            default_update: None,
            catalog_fallback: None,
        }
    }

    pub fn with_default_update(mut self, update: Box<DefaultUpdate>) -> Self {
        self.default_update = Some(update);
        self
    }

    pub fn with_catalog_fallback(mut self, fallback: Box<CatalogFallback>) -> Self {
        self.catalog_fallback = Some(fallback);
        self
    }

    pub fn initial_model_with_fallback(
        &self,
        scope: TurnAdmissionScope<'_>,
        routes: Option<&ModelRouteScope>,
    ) -> Result<ModelRef, ModelSelectionError> {
        let configured = match routes {
            Some(routes) => self.initial_model_for(scope, routes),
            None => self.initial_model(scope),
        };
        match configured {
            Err(ModelSelectionError::ModelUnavailable) => self
                .catalog_fallback
                .as_ref()
                .and_then(|fallback| fallback(routes))
                .ok_or(ModelSelectionError::ModelUnavailable),
            result => result,
        }
    }

    /// Saves a personal default and returns the model committed by the same operation.
    pub fn update_default(
        &self,
        scope: TurnAdmissionScope<'_>,
        model: Option<&ModelRef>,
    ) -> Result<Option<ModelRef>, ModelSelectionError> {
        let update = self
            .default_update
            .as_ref()
            .ok_or(ModelSelectionError::Unavailable)?;
        update(scope, model)
    }

    /// 按已获准访问的会话解析角色模型，供可信的进程内调用者使用。
    ///
    /// 处理外部请求时，宿主通过 [`ModelSelectionBackend::resolve_role`] 传入已核验的授权范围。
    pub fn resolve_role_for_session(
        &self,
        session_id: &str,
        role: ModelRole,
    ) -> Result<ModelRef, ModelSelectionError> {
        self.backend.resolve_role(role, Some(session_id), None)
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
        self.backend.current(session_id, scope)
    }

    fn select_for_session(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
        model: &ModelRef,
    ) -> Result<(), ModelSelectionError> {
        self.backend.select_for_session(session_id, scope, model)
    }

    fn restore_default(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
    ) -> Result<ModelRef, ModelSelectionError> {
        self.backend.restore_default(session_id, scope)
    }

    fn resolve_role(
        &self,
        role: ModelRole,
        session_id: Option<&str>,
        scope: Option<TurnAdmissionScope<'_>>,
    ) -> Result<ModelRef, ModelSelectionError> {
        self.backend.resolve_role(role, session_id, scope)
    }

    fn default_preference(
        &self,
        scope: TurnAdmissionScope<'_>,
    ) -> Result<Option<ModelRef>, ModelSelectionError> {
        self.backend.default_preference(scope)
    }

    fn set_default(
        &self,
        scope: TurnAdmissionScope<'_>,
        model: Option<&ModelRef>,
    ) -> Result<(), ModelSelectionError> {
        self.backend.set_default(scope, model)
    }

    fn initial_model(
        &self,
        scope: TurnAdmissionScope<'_>,
    ) -> Result<ModelRef, ModelSelectionError> {
        self.backend.initial_model(scope)
    }

    fn initial_model_for(
        &self,
        scope: TurnAdmissionScope<'_>,
        routes: &ModelRouteScope,
    ) -> Result<ModelRef, ModelSelectionError> {
        self.backend.initial_model_for(scope, routes)
    }
}

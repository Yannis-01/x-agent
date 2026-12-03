use agent_runtime_activity::{DetachedWritePermit, DetachedWrites};
use agent_runtime_contracts::TurnAdmissionScope;
use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
};
use core_contracts::{ModelRef, ModelRole, ModelRouteScope};
use model_access_contracts::{
    ModelSelectionBackend, ModelSelectionCatalog, ModelSelectionError, ModelSelectionStore,
    SessionModelChoice, SessionSelectionSource,
};
use model_selection_contracts::services::ModelSelector;
use std::{convert::Infallible, sync::Arc};

mod factory;
pub use factory::Factory;

#[derive(Clone)]
pub struct SelectionConfig {
    store: Arc<dyn ModelSelectionStore>,
    catalog: Arc<dyn ModelSelectionCatalog>,
}

impl SelectionConfig {
    pub fn new(
        store: Arc<dyn ModelSelectionStore>,
        catalog: Arc<dyn ModelSelectionCatalog>,
    ) -> Self {
        Self { store, catalog }
    }
}

pub struct ModelSelectionPlugin;

impl Plugin for ModelSelectionPlugin {
    type Config = SelectionConfig;
    type Input = SelectionConfig;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        ModelSelector::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _config: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let writes = DetachedWrites::default();
        let retiring = writes.clone();
        context.defer("drain model selection writes", move || async move {
            retiring.close_and_drain().await;
            Ok::<_, Infallible>(())
        })?;
        context.provide(Arc::new(ModelSelector::new(Selection {
            config: config.clone(),
            generation: context.cancellation(),
            writes,
        })))?;
        Ok(())
    }
}

struct Selection {
    config: SelectionConfig,
    generation: GenerationCancellation,
    writes: DetachedWrites,
}

impl Selection {
    fn admit_write(&self) -> Result<DetachedWritePermit, ModelSelectionError> {
        let permit = self
            .writes
            .admit()
            .ok_or(ModelSelectionError::Unavailable)?;
        self.require_active()?;
        Ok(permit)
    }

    fn require_active(&self) -> Result<(), ModelSelectionError> {
        if self.generation.is_cancelled() {
            return Err(ModelSelectionError::Unavailable);
        }
        Ok(())
    }

    fn commit_session_choice(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
        routes: &ModelRouteScope,
        model: &ModelRef,
        previous_default: Option<&ModelRef>,
        source: SessionSelectionSource<'_>,
    ) -> Result<(), ModelSelectionError> {
        self.config.catalog.commit_if_available_for(
            routes,
            model,
            Box::new(|| {
                let _permit = self.admit_write()?;
                self.config
                    .store
                    .write_session(session_id, scope, model, previous_default, source)
            }),
        )
    }
}

impl ModelSelectionBackend for Selection {
    fn current(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
    ) -> Result<SessionModelChoice, ModelSelectionError> {
        self.require_active()?;
        let stored = self.config.store.read_session(session_id, scope)?;
        let revision = stored.as_ref().map(|selection| selection.revision);
        let stored = stored.map(|selection| selection.model);
        // 旧会话的缺省读值仍取部署默认，个人偏好只在创建时读取。
        let model = match &stored {
            Some(model) => model.clone(),
            None => {
                let routes = self.config.store.session_scope(session_id, scope)?;
                self.config
                    .catalog
                    .deployment_default_for(&routes)
                    .ok_or(ModelSelectionError::ModelUnavailable)?
            }
        };
        Ok(SessionModelChoice {
            model,
            stored,
            revision,
        })
    }

    fn select_for_session(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
        model: &ModelRef,
    ) -> Result<(), ModelSelectionError> {
        self.require_active()?;
        // 先查会话归属，目录失败时也不会向其他主体泄露模型信息。
        let routes = self.config.store.session_scope(session_id, scope)?;
        let deployment_default = self.config.catalog.deployment_default_for(&routes);
        self.commit_session_choice(
            session_id,
            scope,
            &routes,
            model,
            deployment_default.as_ref(),
            SessionSelectionSource::Manual,
        )
    }

    fn restore_default(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
    ) -> Result<ModelRef, ModelSelectionError> {
        self.require_active()?;
        let routes = self.config.store.session_scope(session_id, scope)?;
        let personal = self.config.store.read_default(scope)?;
        let deployment = self.config.catalog.deployment_default_for(&routes);
        let model = personal
            .as_ref()
            .or(deployment.as_ref())
            .ok_or(ModelSelectionError::ModelUnavailable)?;
        self.commit_session_choice(
            session_id,
            scope,
            &routes,
            model,
            deployment.as_ref(),
            SessionSelectionSource::RestoreDefault {
                expected_personal: personal.as_ref(),
            },
        )?;
        Ok(model.clone())
    }

    fn resolve_role(
        &self,
        role: ModelRole,
        session_id: Option<&str>,
        scope: TurnAdmissionScope<'_>,
    ) -> Result<ModelRef, ModelSelectionError> {
        self.require_active()?;
        let (routes, stored) = match (session_id, scope) {
            (Some(session), _) => (
                Some(self.config.store.session_scope(session, scope)?),
                self.config.store.read_session(session, scope)?,
            ),
            (None, TurnAdmissionScope::Owner(owner)) => {
                (Some(ModelRouteScope::new(owner, None)), None)
            }
            (None, TurnAdmissionScope::Launcher) => (None, None),
        };
        let preferred_provider = stored
            .as_ref()
            .map(|stored| stored.model.provider_id.as_str());
        self.config
            .catalog
            .role_model(routes.as_ref(), preferred_provider, role)
            .ok_or(ModelSelectionError::ModelUnavailable)
    }

    fn default_preference(
        &self,
        scope: TurnAdmissionScope<'_>,
    ) -> Result<Option<ModelRef>, ModelSelectionError> {
        self.require_active()?;
        self.config.store.read_default(scope)
    }

    fn set_default(
        &self,
        scope: TurnAdmissionScope<'_>,
        model: Option<&ModelRef>,
    ) -> Result<(), ModelSelectionError> {
        self.require_active()?;
        let commit = || {
            let _permit = self.admit_write()?;
            self.config.store.write_default(scope, model)
        };
        match (model, scope) {
            (Some(model), TurnAdmissionScope::Owner(owner)) => {
                self.config.catalog.commit_if_available_for(
                    &ModelRouteScope::new(owner, None),
                    model,
                    Box::new(commit),
                )
            }
            (Some(model), TurnAdmissionScope::Launcher) => self
                .config
                .catalog
                .commit_if_available(model, Box::new(commit)),
            (None, _) => commit(),
        }
    }

    fn initial_model(
        &self,
        scope: TurnAdmissionScope<'_>,
    ) -> Result<ModelRef, ModelSelectionError> {
        self.require_active()?;
        if let Some(model) = self.config.store.read_default(scope)?
            && self.config.catalog.is_available(&model)
        {
            return Ok(model);
        }
        self.config
            .catalog
            .deployment_default_snapshot()
            .filter(|model| self.config.catalog.is_available(model))
            .ok_or(ModelSelectionError::ModelUnavailable)
    }

    fn initial_model_for(
        &self,
        scope: TurnAdmissionScope<'_>,
        routes: &ModelRouteScope,
    ) -> Result<ModelRef, ModelSelectionError> {
        self.require_active()?;
        if let Some(model) = self.config.store.read_default(scope)?
            && self.config.catalog.is_available_for(routes, &model)
        {
            return Ok(model);
        }
        self.config
            .catalog
            .deployment_default_for(routes)
            .filter(|model| self.config.catalog.is_available_for(routes, model))
            .ok_or(ModelSelectionError::ModelUnavailable)
    }
}

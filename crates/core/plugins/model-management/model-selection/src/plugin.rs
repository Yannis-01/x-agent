use agent_runtime_activity::{DetachedWritePermit, DetachedWrites};
use agent_runtime_contracts::TurnAdmissionScope;
use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
};
use core_contracts::ModelRef;
use model_access_contracts::{
    ModelSelectionBackend, ModelSelectionCatalog, ModelSelectionError, ModelSelectionStore,
    SessionModelChoice,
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
}

impl ModelSelectionBackend for Selection {
    fn current(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
    ) -> Result<SessionModelChoice, ModelSelectionError> {
        self.require_active()?;
        let stored = self.config.store.read_session(session_id, scope)?;
        // 旧会话的缺省读值仍取部署默认，个人偏好只在创建时读取。
        let model = stored
            .as_ref()
            .unwrap_or_else(|| self.config.catalog.deployment_default())
            .clone();
        Ok(SessionModelChoice { model, stored })
    }

    fn select_for_session(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
        model: &ModelRef,
    ) -> Result<(), ModelSelectionError> {
        self.require_active()?;
        let result = self.config.catalog.commit_if_available(
            model,
            Box::new(|| {
                let _permit = self.admit_write()?;
                self.config.store.write_session(session_id, scope, model)
            }),
        );
        if result == Err(ModelSelectionError::ModelUnavailable) {
            // 只有会话调用方获准访问时才返回目录校验详情。
            self.config.store.read_session(session_id, scope)?;
        }
        result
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
        match model {
            Some(model) => self
                .config
                .catalog
                .commit_if_available(model, Box::new(commit)),
            None => commit(),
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
        let model = self.config.catalog.deployment_default();
        if self.config.catalog.is_available(model) {
            Ok(model.clone())
        } else {
            Err(ModelSelectionError::ModelUnavailable)
        }
    }
}

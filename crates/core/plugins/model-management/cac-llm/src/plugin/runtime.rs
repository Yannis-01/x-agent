use crate::{CodecRegistry, ScopedModelRuntime};
use cac_llm_contracts::services::RequestLog;
use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, Service, ServiceRef,
};
use core_contracts::{CallContext, ModelRouteScope};
use core_runtime_services::llm::{LlmRuntimeBinder, LlmRuntimeService};
use model_access_contracts::{
    ModelSelectionBackend,
    inference::{CoreError, LlmRuntimeApi},
    services::LlmRuntime,
};
use model_providers_contracts::model_defaults::ModelCallDefaults;
use model_selection_contracts::TranscriptModelSelection;
use model_selection_contracts::services::ModelSelector;
use std::{convert::Infallible, io, sync::Arc};

/// Publishes the inference API over the catalog of the active model runtime.
pub struct LlmRuntimePlugin;

impl LlmRuntimePlugin {
    /// Publish inference for a host-owned catalog without publishing the catalog itself.
    pub fn for_fixed_catalog(catalog: LlmRuntime) -> impl Plugin<Config = ()> {
        FixedCatalogRuntimePlugin(Arc::new(catalog))
    }
}

struct FixedCatalogRuntimePlugin(Arc<LlmRuntime>);

impl Plugin for FixedCatalogRuntimePlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        LlmRuntimeService::NAME
    }

    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }

    fn inject(&self, (): &()) -> InjectSpec {
        InjectSpec::none().optional::<RequestLog>()
    }

    async fn apply(&self, context: PluginRunContext, (): &()) -> io::Result<()> {
        install_hooks(&context)?;
        context
            .provide(Arc::new(LlmRuntimeService::new(CatalogBinder {
                catalog: self.0.clone(),
                request_log: context.get::<RequestLog>().ok(),
                selector: None,
                session_models: None,
                call_defaults: None,
                generation: context.cancellation(),
            })))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

impl Plugin for LlmRuntimePlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        LlmRuntimeService::NAME
    }

    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }

    fn inject(&self, (): &()) -> InjectSpec {
        InjectSpec::none()
            .require::<LlmRuntime>()
            .optional::<ModelSelector>()
            .optional::<TranscriptModelSelection>()
            .optional::<ModelCallDefaults>()
            .optional::<RequestLog>()
    }

    async fn apply(&self, context: PluginRunContext, (): &()) -> io::Result<()> {
        install_hooks(&context)?;
        let catalog = context.service_snapshot().map_err(io::Error::other)?;
        let selector = context.service_snapshot().ok();
        let session_models = context.get::<TranscriptModelSelection>().ok();
        let call_defaults = context.get::<ModelCallDefaults>().ok();
        context
            .provide(Arc::new(LlmRuntimeService::new(CatalogBinder {
                catalog,
                request_log: context.get::<RequestLog>().ok(),
                selector,
                session_models,
                call_defaults,
                generation: context.cancellation(),
            })))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

/// 把本代次的 Cordis 根上下文登记为模型 hook 入口，退役时清除。
fn install_hooks(context: &PluginRunContext) -> io::Result<()> {
    let bus = crate::hooks::install(context.context().clone());
    context
        .defer_sync("release model hooks", move || {
            crate::hooks::uninstall(&bus);
            Ok::<_, Infallible>(())
        })
        .map_err(io::Error::other)?;
    Ok(())
}

struct CatalogBinder {
    request_log: Option<ServiceRef<RequestLog>>,
    catalog: Arc<LlmRuntime>,
    selector: Option<Arc<ModelSelector>>,
    session_models: Option<ServiceRef<TranscriptModelSelection>>,
    call_defaults: Option<ServiceRef<ModelCallDefaults>>,
    generation: GenerationCancellation,
}

impl LlmRuntimeBinder for CatalogBinder {
    fn bind<'a>(
        &'a self,
        context: CallContext,
        routes: Option<&'a ModelRouteScope>,
    ) -> Result<Box<dyn LlmRuntimeApi + 'a>, CoreError> {
        let workspace = context.workspace_id.as_ref().map(|id| id.as_str());
        if context.turn_id.is_some()
            || routes.map_or(workspace.is_some(), |scope| {
                scope.owner_id != context.subject_id.as_str()
                    || scope.workspace_id.as_deref() != workspace
            })
        {
            return Err(CoreError::PermissionDenied);
        }
        if self.generation.is_cancelled() {
            return Err(CoreError::Unavailable {
                code: "MODEL_UNAVAILABLE",
            });
        }
        Ok(Box::new(
            ScopedModelRuntime::for_catalog_with_session_models(
                &self.catalog,
                self.selector
                    .as_deref()
                    .map(|selector| selector as &dyn ModelSelectionBackend),
                routes,
                context,
                CodecRegistry::https_builtins(),
                self.session_models.as_ref(),
            )
            .with_call_defaults(self.call_defaults.clone())
            .with_request_log(self.request_log.clone()),
        ))
    }
}

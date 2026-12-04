use crate::{CodecRegistry, HttpsCodecRegistry, ScopedModelRuntime};
use cordis_plugin_sdk::{GenerationCancellation, InjectSpec, Plugin, PluginRunContext, Service};
use core_contracts::{CallContext, ModelRouteScope};
use core_runtime_services::llm::{LlmRuntimeBinder, LlmRuntimeService};
use model_access_contracts::{
    ModelSelectionBackend,
    inference::{CoreError, LlmRuntimeApi},
    services::LlmRuntime,
};
use model_selection_contracts::services::ModelSelector;
use std::{convert::Infallible, io, sync::Arc};

/// Publishes the inference API over the catalog of the active model runtime.
pub struct LlmRuntimePlugin;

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
    }

    async fn apply(&self, context: PluginRunContext, (): &()) -> io::Result<()> {
        let catalog = context.service_snapshot().map_err(io::Error::other)?;
        let selector = context.service_snapshot().ok();
        context
            .provide(Arc::new(LlmRuntimeService::new(CatalogBinder {
                catalog,
                selector,
                generation: context.cancellation(),
            })))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

struct CatalogBinder {
    catalog: Arc<LlmRuntime>,
    selector: Option<Arc<ModelSelector>>,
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
        Ok(Box::new(ScopedModelRuntime::for_catalog(
            &self.catalog,
            self.selector
                .as_deref()
                .map(|selector| selector as &dyn ModelSelectionBackend),
            routes,
            context,
            CodecRegistry {
                contains: |profile| HttpsCodecRegistry::builtins().contains(profile),
                register: |profile, codec| {
                    HttpsCodecRegistry::builtins().register_native(profile, codec)
                },
            },
        )))
    }
}

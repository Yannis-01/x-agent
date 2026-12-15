use crate::{CodecRegistry, ScopedModelRuntime, inference::SessionDefault};
use cac_llm_contracts::services::RequestLog;
use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, Service, ServiceRef,
};
use core_contracts::{CallContext, ModelRouteScope};
use core_runtime_services::llm::{LlmRuntimeBinder, LlmRuntimeService, profiles::SessionProfiles};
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
    /// Build and publish the trusted profile set for one plugin generation.
    pub fn session_profiles(
        factory: impl Fn(GenerationCancellation) -> io::Result<SessionProfiles> + Send + Sync + 'static,
    ) -> impl Plugin<Config = ()> {
        ProfileCatalog(factory)
    }

    /// Publish inference for a host-owned catalog without publishing the catalog itself.
    pub fn for_fixed_catalog(catalog: LlmRuntime) -> impl Plugin<Config = ()> {
        FixedCatalogRuntimePlugin(Some(Arc::new(catalog)))
    }

    /// Publish only per-session models when no global catalog was configured.
    pub fn for_session_profiles() -> impl Plugin<Config = ()> {
        FixedCatalogRuntimePlugin(None)
    }
}

struct ProfileCatalog<F>(F);

impl<F> Plugin for ProfileCatalog<F>
where
    F: Fn(GenerationCancellation) -> io::Result<SessionProfiles> + Send + Sync + 'static,
{
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        SessionProfiles::NAME
    }

    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }

    async fn apply(&self, context: PluginRunContext, (): &()) -> io::Result<()> {
        let profiles = (self.0)(context.cancellation())?;
        context
            .provide(Arc::new(profiles))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

struct FixedCatalogRuntimePlugin(Option<Arc<LlmRuntime>>);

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
        InjectSpec::none()
            .optional::<SessionProfiles>()
            .optional::<RequestLog>()
    }

    async fn apply(&self, context: PluginRunContext, (): &()) -> io::Result<()> {
        install_hooks(&context)?;
        context
            .provide(Arc::new(LlmRuntimeService::new(CatalogBinder {
                catalog: self.0.clone(),
                session_default: SessionDefault::FixedCatalog,
                profiles: context.service_snapshot().ok(),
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
            .optional::<SessionProfiles>()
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
                catalog: Some(catalog),
                session_default: SessionDefault::RequireSelection,
                profiles: context.service_snapshot().ok(),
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
    session_default: SessionDefault,
    catalog: Option<Arc<LlmRuntime>>,
    profiles: Option<Arc<SessionProfiles>>,
    request_log: Option<ServiceRef<RequestLog>>,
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
        let unavailable = CoreError::Unavailable {
            code: "MODEL_UNAVAILABLE",
        };
        if let Some(profiles) = &self.profiles
            && let Some(session) = context.session_id.as_ref()
            && let Some(catalog) = profiles.catalog_for(session.as_str())?
        {
            return Ok(Box::new(
                ScopedModelRuntime::for_catalog(
                    catalog,
                    None,
                    routes,
                    context,
                    CodecRegistry::https_builtins(),
                )
                .with_request_log(self.request_log.clone()),
            ));
        }
        Ok(Box::new(
            ScopedModelRuntime::for_catalog_with_session_models(
                self.catalog.as_deref().ok_or(unavailable)?,
                self.selector
                    .as_deref()
                    .map(|selector| selector as &dyn ModelSelectionBackend),
                routes,
                context,
                CodecRegistry::https_builtins(),
                self.session_models.as_ref(),
                self.session_default,
            )
            .with_call_defaults(self.call_defaults.clone())
            .with_request_log(self.request_log.clone()),
        ))
    }
}

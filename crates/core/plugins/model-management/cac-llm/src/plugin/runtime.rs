use crate::{
    CodecRegistry, ScopedModelRuntime, agent_model_config::AgentModelConfigs,
    inference::SessionDefault, model_events::ModelNotifications,
};
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use cac_llm_contracts::services::RequestLog;
use configuration_and_feature_flags_contracts::FeatureFlagSdk;
use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext,
    Service, ServiceRef,
};
use core_contracts::{CallContext, ModelRouteScope};
use core_runtime_services::llm::{LlmRuntimeBinder, LlmRuntimeService, profiles::SessionProfiles};
use model_access_contracts::{
    ModelSelectionBackend,
    inference::{CoreError, LlmRuntimeApi},
    services::LlmRuntime,
};
use model_providers_contracts::model_defaults::ModelCallDefaults;
use model_selection_contracts::TranscriptModelSelector;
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
            .optional::<FeatureFlagSdk>()
            .optional::<RequestLog>()
            .optional::<core_runtime_services::public_events::PublicEventMappingService>()
    }

    async fn apply(&self, context: PluginRunContext, (): &()) -> io::Result<()> {
        install_hooks(&context)?;
        let events = install_notifications(&context).await?;
        context
            .provide(Arc::new(LlmRuntimeService::new(CatalogBinder {
                catalog: self.0.clone(),
                session_default: SessionDefault::FixedCatalog,
                profiles: context.service_snapshot().ok(),
                agent_models: listen_for_agent_models(&context)?,
                request_log: context.get::<RequestLog>().ok(),
                selector: None,
                session_models: None,
                call_defaults: None,
                generation: context.cancellation(),
                events,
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
            .optional::<TranscriptModelSelector>()
            .optional::<ModelCallDefaults>()
            .optional::<FeatureFlagSdk>()
            .optional::<RequestLog>()
            .optional::<core_runtime_services::public_events::PublicEventMappingService>()
    }

    async fn apply(&self, context: PluginRunContext, (): &()) -> io::Result<()> {
        install_hooks(&context)?;
        let events = install_notifications(&context).await?;
        let catalog = context.service_snapshot().map_err(io::Error::other)?;
        let selector = context.service_snapshot().ok();
        let session_models = context.get::<TranscriptModelSelector>().ok();
        let call_defaults = context.get::<ModelCallDefaults>().ok();
        context
            .provide(Arc::new(LlmRuntimeService::new(CatalogBinder {
                catalog: Some(catalog),
                session_default: SessionDefault::RequireSelection,
                profiles: context.service_snapshot().ok(),
                agent_models: listen_for_agent_models(&context)?,
                request_log: context.get::<RequestLog>().ok(),
                selector,
                session_models,
                call_defaults,
                generation: context.cancellation(),
                events,
            })))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

async fn install_notifications(context: &PluginRunContext) -> io::Result<ModelNotifications> {
    super::public_events::register(context).await?;
    ModelNotifications::new(context.clone())
}

/// 把本代次的 Cordis 根上下文登记为模型 hook 入口，退役时清除。
fn install_hooks(context: &PluginRunContext) -> io::Result<()> {
    let bus = crate::hooks::install(
        context.context().clone(),
        context.get::<FeatureFlagSdk>().ok(),
    );
    context
        .defer_sync("release model hooks", move || {
            crate::hooks::uninstall(&bus);
            Ok::<_, Infallible>(())
        })
        .map_err(io::Error::other)?;
    Ok(())
}

/// 两种目录入口共用同一套监听逻辑。每个插件代次独立持有配置，监听器不改写用户输入。
fn listen_for_agent_models(context: &PluginRunContext) -> io::Result<Arc<AgentModelConfigs>> {
    let configs = Arc::new(AgentModelConfigs::default());
    listen_for_output_recovery(context, &configs)?;
    let pending = configs.clone();
    context
        .on(Listener::<ev::AgentLoopStartEvent>::sync(move |_, event| {
            pending.start(&event.properties);
            Ok(())
        })
        .options(ListenerOptions::global()))
        .map_err(io::Error::other)?;
    let prompt = configs.clone();
    context
        .on(
            Listener::<ev::LoopPromptWaterfall>::around(move |_, args, next| {
                prompt.activate(&args.session_id, &args.submission_id, &args.run_id);
                Box::pin(async move { next.run(args).await })
            })
            .options(ListenerOptions::global()),
        )
        .map_err(io::Error::other)?;
    let completed = configs.clone();
    context
        .on(Listener::<ev::AgentCompletedEvent>::sync(move |_, event| {
            completed.complete(&event.properties.identity, &event.properties.run_id);
            Ok(())
        })
        .options(ListenerOptions::global()))
        .map_err(io::Error::other)?;
    let disposed = configs.clone();
    context
        .on(Listener::<ev::AgentDisposedEvent>::sync(move |_, event| {
            disposed.dispose(&event.properties.identity);
            Ok(())
        })
        .options(ListenerOptions::global()))
        .map_err(io::Error::other)?;
    let retired = configs.clone();
    context
        .defer_sync("clear agent model configurations", move || {
            retired.clear();
            Ok::<_, Infallible>(())
        })
        .map_err(io::Error::other)?;
    Ok(configs)
}

fn listen_for_output_recovery(
    context: &PluginRunContext,
    configs: &Arc<AgentModelConfigs>,
) -> io::Result<()> {
    let requests = configs.clone();
    context
        .on(
            Listener::<ev::LoopLlmRequestPreWaterfall>::around(move |_, args, next| {
                let recovery = requests
                    .active(&args.session_id, &args.run_id)
                    .and_then(|c| c.recovery);
                let turn = args.turn_id.clone();
                Box::pin(async move {
                    let mut output = next.run(args).await?;
                    if !output.abort
                        && output.error.is_none()
                        && let (Some(recovery), Some(request)) = (recovery, &mut output.request)
                    {
                        recovery.begin(turn, request);
                    }
                    Ok(output)
                })
            })
            .options(ListenerOptions::global()),
        )
        .map_err(io::Error::other)?;
    let continuations = configs.clone();
    context
        .on(
            Listener::<ev::LoopContinuationWaterfall>::around(move |_, input, next| {
                let continuations = continuations.clone();
                Box::pin(async move {
                    let downstream = next.run(input.clone()).await?;
                    if !downstream.is_continue
                        && input.turn.succeeded
                        && input.error.is_none()
                        && input.tool_call_count == 0
                        && input.turn.tools_submitted == 0
                        && let Some(recovery) = continuations
                            .active(&input.session_id, &input.run_id)
                            .and_then(|c| c.recovery)
                        && let Some(decision) = recovery.continuation(&input.turn.turn_id)
                    {
                        return Ok(decision);
                    }
                    Ok(downstream)
                })
            })
            .options(ListenerOptions::global()),
        )
        .map_err(io::Error::other)?;
    Ok(())
}

struct CatalogBinder {
    session_default: SessionDefault,
    catalog: Option<Arc<LlmRuntime>>,
    profiles: Option<Arc<SessionProfiles>>,
    agent_models: Arc<AgentModelConfigs>,
    request_log: Option<ServiceRef<RequestLog>>,
    selector: Option<Arc<ModelSelector>>,
    session_models: Option<ServiceRef<TranscriptModelSelector>>,
    call_defaults: Option<ServiceRef<ModelCallDefaults>>,
    generation: GenerationCancellation,
    events: crate::model_events::ModelNotifications,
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
                .with_agent_models(&self.agent_models)
                .with_request_log(self.request_log.clone())
                .with_events(self.events.clone()),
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
            .with_agent_models(&self.agent_models)
            .with_call_defaults(self.call_defaults.clone())
            .with_request_log(self.request_log.clone())
            .with_events(self.events.clone()),
        ))
    }
}

//! 发布 LlmRuntime，并在插件退役时收回模型注册表。

use crate::model_registry::ModelRegistry;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError};
use core_contracts::ModelRef;
use core_contracts::{KernelModelProvider, ModelAdapter, ModelProviderInfo};
use model_access_contracts::services::LlmRuntime;
use std::{collections::BTreeMap, convert::Infallible, io, marker::PhantomData, sync::Arc};

const PLUGIN_NAME: &str = "cac-llm";

pub struct ProviderRegistration<P> {
    pub id: String,
    pub name: String,
    pub models: BTreeMap<String, P>,
}

pub struct CatalogConfig<P> {
    pub default: ModelRef,
    pub providers: Vec<ProviderRegistration<P>>,
}

pub struct PreparedCatalog<P> {
    default: ModelRef,
    providers: Vec<ModelProviderInfo>,
    routes: BTreeMap<ModelRef, Arc<P>>,
}

pub struct CatalogPlugin<P>(PhantomData<fn() -> P>);

/// 发布空注册表，由各接入插件在装配阶段注册适配器。
pub struct CacLlmPlugin;

impl Plugin for CacLlmPlugin {
    type Config = ModelRef;
    type Input = ModelRef;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn prepare(&self, default: ModelRef) -> Result<ModelRef, Infallible> {
        Ok(default)
    }

    fn inject(&self, _input: &ModelRef) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        default: &ModelRef,
    ) -> Result<(), ResourceError> {
        publish_runtime(
            &context,
            ModelRegistry::new(default.clone(), Vec::new(), BTreeMap::new()),
        )
    }
}

impl<P> Default for CatalogPlugin<P> {
    fn default() -> Self {
        Self(PhantomData)
    }
}

impl<P: KernelModelProvider + 'static> Plugin for CatalogPlugin<P> {
    type Config = CatalogConfig<P>;
    type Input = PreparedCatalog<P>;
    type PrepareError = io::Error;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn prepare(&self, config: CatalogConfig<P>) -> io::Result<PreparedCatalog<P>> {
        let mut providers = BTreeMap::new();
        let mut routes = BTreeMap::new();
        for provider in config.providers {
            if provider.id.trim().is_empty()
                || provider.name.trim().is_empty()
                || providers.contains_key(&provider.id)
            {
                return Err(invalid_catalog("invalid or duplicate provider ID"));
            }
            let models: Vec<_> = provider.models.keys().cloned().collect();
            let default_model =
                if Some(provider.id.as_str()) == config.default.provider_id.as_deref() {
                    Some(&config.default.model_id)
                } else {
                    models.first()
                };
            let Some(default_model) =
                default_model.filter(|model| provider.models.contains_key(*model))
            else {
                return Err(invalid_catalog(
                    "provider requires a registered default model",
                ));
            };
            let default_model = default_model.clone();
            for (model, route) in provider.models {
                if model.trim().is_empty() || route.approval_provider_identity().is_none() {
                    return Err(invalid_catalog("model route requires a stable identity"));
                }
                routes.insert(
                    ModelRef {
                        provider_id: Some(provider.id.clone()),
                        model_id: model,
                    },
                    Arc::new(route),
                );
            }
            providers.insert(
                provider.id.clone(),
                ModelProviderInfo {
                    id: provider.id,
                    name: provider.name,
                    models,
                    default_model,
                },
            );
        }
        if !routes.contains_key(&config.default) {
            return Err(invalid_catalog("default model is not registered"));
        }
        Ok(PreparedCatalog {
            default: config.default,
            providers: providers.into_values().collect(),
            routes,
        })
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), ResourceError> {
        let generation = context.cancellation();
        let routes = input
            .routes
            .iter()
            .map(|(model, provider)| {
                (
                    model.clone(),
                    Arc::new(agent_model_inference_support::managed_model_provider(
                        provider.clone(),
                        generation.clone(),
                    )) as Arc<dyn ModelAdapter>,
                )
            })
            .collect();
        publish_runtime(
            &context,
            ModelRegistry::new(input.default.clone(), input.providers.clone(), routes),
        )
    }
}

fn publish_runtime(
    context: &PluginRunContext,
    runtime: ModelRegistry,
) -> Result<(), ResourceError> {
    let runtime = Arc::new(runtime.with_events(context.clone()));
    let retired = runtime.clone();
    context.defer_sync("retire model runtime", move || {
        retired.retire();
        Ok::<_, Infallible>(())
    })?;
    let publisher = context.clone();
    context.provide(Arc::new(
        model_access_contracts::services::ThinkingNotifications(Arc::new(
            move |session, previous, enabled| {
                crate::model_events::thinking_saved(&publisher, session, previous, enabled)
            },
        )),
    ))?;
    context.provide(Arc::new(LlmRuntime::new(runtime)))?;
    Ok(())
}

fn invalid_catalog(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

mod factory;
pub use factory::Factory;
mod model_port;
pub use model_port::ModelPortPlugin;
mod public_events;
mod request_log;
mod runtime;
pub use request_log::LlmRequestPlugin;
pub use runtime::LlmRuntimePlugin;

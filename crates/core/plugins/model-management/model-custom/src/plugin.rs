use crate::{
    config::{CustomModelConfig, ProviderRegistration},
    discovery::{ActiveModelDiscovery, RemoteModelsFetcher},
};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service};
use core_contracts::{CustomModelCache, CustomModelGateway};
use model_access_contracts::services::{AdapterHandle, LlmRuntime};
use std::{
    convert::Infallible,
    io,
    sync::{Arc, Mutex},
};

mod factory;
pub use factory::Factory;

pub struct CustomModels {
    handle: Mutex<Option<AdapterHandle>>,
    discovery: Option<ActiveModelDiscovery>,
}

impl CustomModels {
    pub async fn refresh_if_expired(&self) {
        if let Some(discovery) = &self.discovery
            && self.handle.lock().is_ok_and(|handle| handle.is_some())
        {
            discovery.refresh_if_expired(self).await;
        }
    }

    pub(super) fn update_catalog(&self, registration: ProviderRegistration) -> io::Result<()> {
        let handle = self
            .handle
            .lock()
            .map_err(|_| io::Error::other("custom model registration lock poisoned"))?;
        handle
            .as_ref()
            .ok_or_else(|| io::Error::other("custom model registration has retired"))?
            .update_catalog(registration.info, registration.adapters)
            .map_err(registration_error)
    }
}

fn registration_error(category: core_contracts::ErrorCategory) -> io::Error {
    io::Error::other(format!(
        "could not register custom models: {}",
        category.code()
    ))
}

impl Service for CustomModels {
    const NAME: &'static str = "codeagent.model.custom";
}

pub struct CustomModelPlugin;

pub struct CustomModelPluginConfig(RegistrationSource);

enum RegistrationSource {
    Static(ProviderRegistration),
    Gateway(Arc<RemoteModelsFetcher>),
}

impl From<ProviderRegistration> for CustomModelPluginConfig {
    fn from(registration: ProviderRegistration) -> Self {
        Self(RegistrationSource::Static(registration))
    }
}

impl CustomModelPluginConfig {
    pub fn with_discovery(
        config: CustomModelConfig,
        cache: Arc<dyn CustomModelCache>,
        connect: impl FnOnce(&str, &str) -> io::Result<Arc<dyn CustomModelGateway>>,
    ) -> io::Result<Self> {
        let fetcher = RemoteModelsFetcher::new(config, cache, connect)?;
        Ok(Self(RegistrationSource::Gateway(Arc::new(fetcher))))
    }
}

impl Plugin for CustomModelPlugin {
    type Config = CustomModelPluginConfig;
    type Input = CustomModelPluginConfig;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        CustomModels::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none().require::<LlmRuntime>()
    }

    async fn apply(&self, context: PluginRunContext, input: &Self::Input) -> io::Result<()> {
        let runtime = context.get::<LlmRuntime>().map_err(io::Error::other)?;
        let (registration, discovery) = match &input.0 {
            RegistrationSource::Static(registration) => (registration.clone(), None),
            RegistrationSource::Gateway(fetcher) => {
                let (snapshot, registration) = fetcher.prepare().await?;
                let discovery = ActiveModelDiscovery::new(fetcher.clone(), snapshot);
                (registration, Some(discovery))
            }
        };
        let handle = runtime
            .call(|runtime, _| runtime.register_adapter(registration.info, registration.adapters))
            .map_err(io::Error::other)?
            .map_err(registration_error)?;
        let service = Arc::new(CustomModels {
            handle: Mutex::new(Some(handle)),
            discovery,
        });
        let retired = service.clone();
        context
            .defer_sync("unregister custom model adapters", move || {
                retired
                    .handle
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .take();
                Ok::<_, Infallible>(())
            })
            .map_err(io::Error::other)?;
        context.provide(service).map_err(io::Error::other)?;
        Ok(())
    }
}

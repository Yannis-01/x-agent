use crate::{
    ProviderSnapshot,
    config::{CustomModelConfig, ProviderRegistration},
    discovery::{ActiveModelDiscovery, RemoteModelsFetcher},
    replace_provider_snapshots,
};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service};
use core_contracts::{CustomModelCache, CustomModelGateway};
use model_access_contracts::services::{AdapterHandle, AdapterRegistration, LlmRuntime};
use std::{
    collections::BTreeMap,
    convert::Infallible,
    io,
    sync::{Arc, Mutex},
};

mod factory;
pub use factory::Factory;

pub struct CustomModels {
    published: Mutex<PublishedModels>,
    probe: tokio::sync::Mutex<()>,
}

struct PublishedModels {
    active: bool,
    epoch: u64,
    handles: Vec<AdapterHandle>,
    providers: BTreeMap<String, ProviderSnapshot>,
}

impl CustomModels {
    pub fn try_probe(&self) -> Option<tokio::sync::MutexGuard<'_, ()>> {
        self.probe.try_lock().ok()
    }

    pub async fn refresh_if_expired(&self) {
        let Some((epoch, discoveries)) = self.published.lock().ok().and_then(|published| {
            published.active.then(|| {
                (
                    published.epoch,
                    published
                        .providers
                        .values()
                        .filter_map(|provider| provider.discovery.clone())
                        .collect::<Vec<_>>(),
                )
            })
        }) else {
            return;
        };
        futures_util::future::join_all(discoveries.iter().map(|discovery| {
            discovery.refresh_if_expired(|registration| self.update_catalog(registration, epoch))
        }))
        .await;
    }

    /// Publish the entire new deployment snapshot after the Settings write commits.
    pub fn replace_deployment(
        &self,
        runtime: &LlmRuntime,
        default: Option<core_contracts::ModelRef>,
        registrations: Vec<ProviderRegistration>,
    ) -> io::Result<()> {
        let mut published = self
            .published
            .lock()
            .map_err(|_| io::Error::other("custom model publication lock poisoned"))?;
        if !published.active {
            return Err(io::Error::other("custom model publication has retired"));
        }
        let providers = replace_provider_snapshots(registrations, &published.providers)?;
        let (registrations, unlisted) = registry_entries(&providers);
        runtime
            .replace_registered_adapters_with_default(
                &mut published.handles,
                registrations,
                &unlisted,
                default,
            )
            .map_err(registration_error)?;
        published.providers = providers;
        published.epoch += 1;
        Ok(())
    }

    pub(super) fn update_catalog(
        &self,
        registration: ProviderRegistration,
        epoch: u64,
    ) -> io::Result<()> {
        let mut published = self
            .published
            .lock()
            .map_err(|_| io::Error::other("custom model registration lock poisoned"))?;
        if !published.active || published.epoch != epoch {
            return Err(io::Error::other("custom model registration has retired"));
        }
        let id = registration.provider_id().to_owned();
        let (info, adapters) = registration.clone().into_parts();
        published
            .handles
            .iter()
            .find(|handle| handle.provider_id() == id)
            .ok_or_else(|| io::Error::other("custom model registration has retired"))?
            .update_catalog(info, adapters)
            .map_err(registration_error)?;
        if let Some(provider) = published.providers.get_mut(&id) {
            provider.registration = registration;
        }
        Ok(())
    }
}

fn registry_entries(
    providers: &BTreeMap<String, ProviderSnapshot>,
) -> (Vec<AdapterRegistration>, Vec<String>) {
    let mut registrations = Vec::new();
    let mut unlisted = Vec::new();
    for (id, provider) in providers {
        if !provider.registration.is_listed() {
            unlisted.push(id.clone());
        }
        registrations.push(provider.registration.clone().into_parts());
    }
    (registrations, unlisted)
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
    Static(Vec<ProviderRegistration>),
    Gateway(Arc<RemoteModelsFetcher>),
}

impl From<ProviderRegistration> for CustomModelPluginConfig {
    fn from(registration: ProviderRegistration) -> Self {
        Self::from_registrations(vec![registration])
    }
}

impl CustomModelPluginConfig {
    pub fn from_registrations(registrations: Vec<ProviderRegistration>) -> Self {
        Self(RegistrationSource::Static(registrations))
    }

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
        let providers = match &input.0 {
            RegistrationSource::Static(registrations) => {
                let mut prepared = BTreeMap::new();
                let results = futures_util::future::join_all(registrations.iter().cloned().map(
                    |mut registration| async move {
                        let Some(fetcher) = registration.discovery.take() else {
                            return Ok::<_, io::Error>(ProviderSnapshot::new(
                                registration.clone(),
                                registration,
                                None,
                            ));
                        };
                        let (snapshot, effective) = fetcher.prepare().await?;
                        Ok(ProviderSnapshot::new(
                            registration,
                            effective,
                            Some(Arc::new(ActiveModelDiscovery::new(fetcher, snapshot))),
                        ))
                    },
                ))
                .await;
                for result in results {
                    let provider = result?;
                    if prepared
                        .insert(provider.registration.provider_id().to_owned(), provider)
                        .is_some()
                    {
                        return Err(io::Error::other("duplicate custom model provider"));
                    }
                }
                prepared
            }
            RegistrationSource::Gateway(fetcher) => {
                let (snapshot, registration) = fetcher.prepare().await?;
                let discovery = Arc::new(ActiveModelDiscovery::new(fetcher.clone(), snapshot));
                [(
                    registration.provider_id().to_owned(),
                    ProviderSnapshot::new(registration.clone(), registration, Some(discovery)),
                )]
                .into()
            }
        };
        let (registrations, unlisted) = registry_entries(&providers);
        let handles = runtime
            .call(|runtime, _| runtime.register_adapters(registrations, &unlisted))
            .map_err(io::Error::other)?
            .map_err(registration_error)?;
        let service = Arc::new(CustomModels {
            published: Mutex::new(PublishedModels {
                active: true,
                epoch: 0,
                handles,
                providers,
            }),
            probe: tokio::sync::Mutex::new(()),
        });
        let retired = service.clone();
        context
            .defer_sync("unregister custom model adapters", move || {
                let mut published = retired
                    .published
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                published.active = false;
                published.handles.clear();
                published.providers.clear();
                Ok::<_, Infallible>(())
            })
            .map_err(io::Error::other)?;
        context.provide(service).map_err(io::Error::other)?;
        Ok(())
    }
}

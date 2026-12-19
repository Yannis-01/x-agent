//! Project settings snapshots and discovery publication for custom model providers.

use crate::{
    CatalogDatabase, CustomSettings, GatewayRequestOptions, ModelProtocol, ProviderRegistration,
    ProviderSnapshot, replace_provider_snapshots, retire_replaced_discoveries,
};
use configuration_and_feature_flags_contracts::settings::Document;
use core_contracts::{ErrorCategory, ModelRef, ModelRouteScope};
use model_access_contracts::services::{LlmRuntime, ScopedAdapterHandle};
use model_providers_contracts::model_defaults::SettingsModelGateway;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    sync::{Arc, Mutex},
};
use zeroize::Zeroizing;

type ConnectGateway = fn(
    ModelProtocol<'_>,
    &str,
    &str,
    GatewayRequestOptions<'_>,
) -> io::Result<Arc<dyn SettingsModelGateway>>;
type DecryptCredential = fn(&str) -> io::Result<Zeroizing<String>>;
type PublishRoutes<'a> = Box<dyn FnOnce() -> io::Result<()> + 'a>;

/// Host-provided capabilities for opening model gateways from Settings.
#[derive(Clone, Copy)]
pub struct SettingsModelConnections {
    pub connect: ConnectGateway,
    pub decrypt: DecryptCredential,
    pub profile_available: fn(&str) -> bool,
}

impl SettingsModelConnections {
    pub fn prepare_user(
        self,
        input: Option<&Document>,
    ) -> io::Result<Option<(core_contracts::ModelRef, Vec<ProviderRegistration>)>> {
        CustomSettings::from_documents(input, None)?.prepare_models_with_request_options(
            self.connect,
            self.decrypt,
            true,
            true,
            self.profile_available,
        )
    }
}

pub struct ProjectModelSnapshots {
    catalog_database: Option<Arc<CatalogDatabase>>,
    connect: ConnectGateway,
    decrypt: DecryptCredential,
    profile_available: fn(&str) -> bool,
    entries: Mutex<BTreeMap<(String, String), ProjectModelSnapshot>>,
}

struct ProjectModelSnapshot {
    revision: Option<[u8; 32]>,
    selected: Option<(ModelRef, Option<String>)>,
    generation: Arc<()>,
    handle: ScopedAdapterHandle,
    providers: BTreeMap<String, ProviderSnapshot>,
}

impl ProjectModelSnapshots {
    pub fn new(
        catalog_database: Option<Arc<CatalogDatabase>>,
        connect: ConnectGateway,
        decrypt: DecryptCredential,
        profile_available: fn(&str) -> bool,
    ) -> Self {
        Self {
            catalog_database,
            connect,
            decrypt,
            profile_available,
            entries: Mutex::new(BTreeMap::new()),
        }
    }

    pub(super) fn has_snapshot(&self, scope: &ModelRouteScope) -> bool {
        let Some(workspace) = &scope.workspace_id else {
            return false;
        };
        self.entries.lock().is_ok_and(|entries| {
            entries
                .get(&(scope.owner_id.clone(), workspace.clone()))
                .is_some_and(|entry| entry.revision.is_some())
        })
    }

    pub(super) fn selected_model(
        &self,
        scope: &ModelRouteScope,
    ) -> Result<Option<(ModelRef, Option<String>)>, ErrorCategory> {
        let Some(workspace) = &scope.workspace_id else {
            return Ok(None);
        };
        let entries = self
            .entries
            .lock()
            .map_err(|_| ErrorCategory::Unavailable)?;
        Ok(entries
            .get(&(scope.owner_id.clone(), workspace.clone()))
            .and_then(|entry| entry.selected.clone()))
    }

    pub(super) fn output_provider(
        &self,
        scope: &ModelRouteScope,
        provider_id: &str,
    ) -> Result<Option<ProviderSnapshot>, ErrorCategory> {
        let Some(workspace) = &scope.workspace_id else {
            return Ok(None);
        };
        let entries = self
            .entries
            .lock()
            .map_err(|_| ErrorCategory::Unavailable)?;
        Ok(entries
            .get(&(scope.owner_id.clone(), workspace.clone()))
            .and_then(|entry| entry.providers.get(provider_id))
            .cloned())
    }

    pub(super) fn with_catalog_provider_ids<T>(
        &self,
        scope: &ModelRouteScope,
        read: impl FnOnce(BTreeSet<String>) -> T,
    ) -> io::Result<T> {
        let Some(workspace) = &scope.workspace_id else {
            return Ok(read(BTreeSet::new()));
        };
        let entries = self
            .entries
            .lock()
            .map_err(|_| io::Error::other("model settings snapshot is unavailable"))?;
        let ids = entries
            .get(&(scope.owner_id.clone(), workspace.clone()))
            .map(|entry| entry.providers.keys().cloned().collect())
            .unwrap_or_default();
        let result = read(ids);
        drop(entries);
        Ok(result)
    }

    /// Load a trusted workspace's Settings when its revision changes.
    /// The publisher synchronously applies the route update while it holds the declaration lock.
    pub fn load(
        &self,
        catalog: &LlmRuntime,
        scope: &ModelRouteScope,
        read_settings: impl FnOnce() -> io::Result<Option<Document>>,
        publish: impl FnOnce(Option<&Document>, PublishRoutes<'_>) -> io::Result<()>,
    ) -> io::Result<()> {
        let Some(workspace) = &scope.workspace_id else {
            return Ok(());
        };
        let key = (scope.owner_id.clone(), workspace.clone());
        let mut entries = self
            .entries
            .lock()
            .map_err(|_| io::Error::other("model settings snapshot is unavailable"))?;
        let document = read_settings()?;
        // Hash the projection directly so credential bytes never need a second buffer.
        let revision = if let Some(document) = &document {
            let mut digest = Sha256::new();
            serde_json::to_writer(&mut digest, document)?;
            Some(digest.finalize().into())
        } else {
            None
        };
        if entries
            .get(&key)
            .is_some_and(|current| current.revision == revision)
        {
            return Ok(());
        }
        if document.is_none() && !entries.contains_key(&key) {
            return Ok(());
        }
        let settings = CustomSettings::from_documents(None, document.as_ref())?;
        // Effective selectors may reference an existing deployment route.
        let selected = settings
            .selected
            .clone()
            .map(|model| (model, settings.active_provider.clone()));
        let masks = settings
            .providers
            .keys()
            .cloned()
            .chain(settings.legacy_providers.keys().cloned())
            .collect();
        let registrations = settings
            .prepare_models_with_request_options(
                self.connect,
                self.decrypt,
                false,
                true,
                self.profile_available,
            )?
            .map_or_else(Vec::new, |(_, providers)| providers);
        let empty = BTreeMap::new();
        let previous = entries.get(&key).map_or(&empty, |scope| &scope.providers);
        let providers = replace_provider_snapshots(
            registrations,
            previous,
            self.catalog_database.clone(),
            Some(scope),
        )?;
        let unlisted = providers
            .values()
            .filter(|provider| !provider.registration.is_listed())
            .map(|provider| provider.registration.provider_id().to_owned())
            .collect::<Vec<_>>();
        let registrations = providers
            .values()
            .map(|provider| provider.registration.clone().into_parts())
            .collect();
        let registration_error = |error: ErrorCategory| io::Error::other(error.code());
        publish(
            document.as_ref(),
            Box::new(|| {
                let generation = Arc::new(());
                if let Some(current) = entries.get_mut(&key) {
                    current
                        .handle
                        .replace_with_visibility(registrations, masks, &unlisted)
                        .map_err(registration_error)?;
                    current.revision = revision;
                    current.selected = selected;
                    current.generation = generation;
                    retire_replaced_discoveries(&current.providers, &providers);
                    current.providers = providers;
                } else {
                    let handle = catalog
                        .register_scoped_adapters_with_visibility(
                            scope,
                            registrations,
                            masks,
                            &unlisted,
                        )
                        .map_err(registration_error)?;
                    entries.insert(
                        key,
                        ProjectModelSnapshot {
                            revision,
                            selected,
                            generation,
                            handle,
                            providers,
                        },
                    );
                }
                Ok(())
            }),
        )
    }

    pub(super) async fn refresh(
        &self,
        scope: ModelRouteScope,
        mode: crate::RefreshMode,
    ) -> io::Result<crate::discovery::RefreshReport> {
        let Some(workspace) = scope.workspace_id else {
            return Ok(Default::default());
        };
        let key = (scope.owner_id, workspace);
        let Some((generation, discovery)) = self.entries.lock().ok().and_then(|entries| {
            entries.get(&key).map(|source| {
                (
                    source.generation.clone(),
                    source
                        .providers
                        .values()
                        .filter_map(|provider| provider.discovery.clone())
                        .collect::<Vec<_>>(),
                )
            })
        }) else {
            return Ok(Default::default());
        };
        let mut results = crate::discovery::RefreshReport::default();
        for chunk in discovery.chunks(4) {
            results.add(
                futures_util::future::join_all(chunk.iter().map(|directory| {
                    directory.refresh(mode, |registration| {
                        let mut entries = self.entries.lock().map_err(|_| {
                            io::Error::other("model settings snapshot is unavailable")
                        })?;
                        let entry = entries
                            .get_mut(&key)
                            .filter(|entry| Arc::ptr_eq(&entry.generation, &generation))
                            .ok_or_else(|| {
                                io::Error::other("model settings snapshot has retired")
                            })?;
                        let (provider, adapters) = registration.clone().into_parts();
                        entry
                            .handle
                            .update_catalog(provider, adapters)
                            .map_err(|error| io::Error::other(error.code()))?;
                        if let Some(provider) = entry.providers.get_mut(registration.provider_id())
                        {
                            provider.registration = registration;
                        }
                        Ok(())
                    })
                }))
                .await,
            );
        }
        Ok(results)
    }
}

use crate::{ActiveModelDiscovery, CatalogDatabase, ProviderRegistration};
use core_contracts::ModelRouteScope;
use std::{
    collections::{BTreeMap, btree_map::Entry},
    io,
    sync::Arc,
};

/// Keep the declared configuration separate from models added by discovery.
#[derive(Clone)]
pub struct ProviderSnapshot {
    declaration: ProviderRegistration,
    pub registration: ProviderRegistration,
    pub discovery: Option<Arc<ActiveModelDiscovery>>,
}

impl ProviderSnapshot {
    pub(super) fn new(
        declaration: ProviderRegistration,
        registration: ProviderRegistration,
        discovery: Option<Arc<ActiveModelDiscovery>>,
    ) -> Self {
        Self {
            declaration,
            registration,
            discovery,
        }
    }

    fn matches(&self, registration: &ProviderRegistration) -> bool {
        let declared = &self.declaration;
        let same_discovery = match (&self.discovery, &registration.discovery) {
            (None, None) => true,
            (Some(current), Some(proposed)) => current.matches_settings(proposed),
            _ => false,
        };
        declared.info.id == registration.info.id
            && declared.info.name == registration.info.name
            && declared.info.default_model == registration.info.default_model
            && declared.info.models == registration.info.models
            && declared.listed == registration.listed
            && same_discovery
            && declared.adapters.len() == registration.adapters.len()
            && declared.adapters.iter().all(|(id, old)| {
                registration.adapters.get(id).is_some_and(|new| {
                    Arc::ptr_eq(old, new)
                        || (old
                            .publication_revision()
                            .is_some_and(|revision| new.publication_revision() == Some(revision))
                            && old.identity() == new.identity()
                            && old.model_roles() == new.model_roles()
                            && old.model_capabilities() == new.model_capabilities()
                            && old.protocol_profile() == new.protocol_profile()
                            && old.retry_max_attempts() == new.retry_max_attempts())
                })
            })
    }
}

pub fn replace_provider_snapshots(
    registrations: Vec<ProviderRegistration>,
    previous: &BTreeMap<String, ProviderSnapshot>,
    database: Option<Arc<CatalogDatabase>>,
    scope: Option<&ModelRouteScope>,
) -> io::Result<BTreeMap<String, ProviderSnapshot>> {
    let mut providers = BTreeMap::new();
    for mut registration in registrations {
        let id = registration.provider_id().to_owned();
        let snapshot = match previous.get(&id) {
            Some(previous) if previous.matches(&registration) => previous.clone(),
            _ => {
                let discovery = registration.discovery.take().map(|fetcher| {
                    Arc::new(ActiveModelDiscovery::new(fetcher, database.clone(), scope))
                });
                ProviderSnapshot::new(registration.clone(), registration, discovery)
            }
        };
        match providers.entry(id) {
            Entry::Vacant(entry) => {
                entry.insert(snapshot);
            }
            Entry::Occupied(_) => return Err(io::Error::other("duplicate custom model provider")),
        }
    }
    Ok(providers)
}

/// Retire discovery only after the replacement routes have been published.
pub fn retire_replaced_discoveries(
    previous: &BTreeMap<String, ProviderSnapshot>,
    current: &BTreeMap<String, ProviderSnapshot>,
) {
    for (id, provider) in previous {
        if let Some(discovery) = &provider.discovery
            && !current
                .get(id)
                .and_then(|provider| provider.discovery.as_ref())
                .is_some_and(|replacement| Arc::ptr_eq(replacement, discovery))
        {
            discovery.retire();
        }
    }
}

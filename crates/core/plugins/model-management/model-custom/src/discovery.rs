use crate::{CustomModelConfig, ProviderRegistration, settings::SettingsModelPolicy};
use core_contracts::{CachedCustomModelList, CustomModelCache, CustomModelGateway};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, fs, io, path::Path, sync::Arc};
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::sync::Mutex;

#[cfg(test)]
#[path = "../tests/unit/discovery.rs"]
mod tests;

const CACHE_TTL: Duration = Duration::hours(24);
const REFRESH_BACKOFF: std::time::Duration = std::time::Duration::from_secs(30);

pub(super) struct RemoteModelsFetcher {
    source: ModelSource,
    gateway: Arc<dyn CustomModelGateway>,
    cache: Arc<dyn CustomModelCache>,
    cache_key: String,
}

enum ModelSource {
    Explicit(CustomModelConfig),
    Settings {
        manual: ProviderRegistration,
        policy: SettingsModelPolicy,
    },
}

pub struct ActiveModelDiscovery {
    fetcher: Arc<RemoteModelsFetcher>,
    current: Mutex<RefreshState>,
}

struct RefreshState {
    snapshot: Option<CatalogSnapshot>,
    retry_at: Option<tokio::time::Instant>,
}

pub(super) struct CatalogSnapshot {
    models: Vec<String>,
    fetched_at: OffsetDateTime,
}

impl CatalogSnapshot {
    fn is_fresh(&self, now: OffsetDateTime) -> bool {
        let age = now - self.fetched_at;
        age >= Duration::ZERO && age < CACHE_TTL
    }
}

impl RemoteModelsFetcher {
    pub(super) fn new(
        config: CustomModelConfig,
        cache: Arc<dyn CustomModelCache>,
        connect: impl FnOnce(&str, &str) -> io::Result<Arc<dyn CustomModelGateway>>,
    ) -> io::Result<Self> {
        let connection = config.connection()?;
        let gateway = connect(connection.base_url, connection.bearer())?;
        let cache_key = cache_key(
            connection.base_url,
            connection.bearer(),
            &config.default_model().provider_id,
        );
        Ok(Self {
            source: ModelSource::Explicit(config),
            gateway,
            cache,
            cache_key,
        })
    }

    pub(super) fn for_settings(
        registration: &ProviderRegistration,
        gateway: Arc<dyn CustomModelGateway>,
        cache: Arc<dyn CustomModelCache>,
        url: &str,
        key: &str,
        policy: SettingsModelPolicy,
    ) -> Self {
        Self {
            source: ModelSource::Settings {
                manual: registration.clone(),
                policy,
            },
            gateway,
            cache,
            cache_key: cache_key(url, key, registration.provider_id()),
        }
    }

    pub(super) async fn prepare(
        &self,
    ) -> io::Result<(Option<CatalogSnapshot>, ProviderRegistration)> {
        if let Some((snapshot, legacy)) = self.read_cache().await
            && let Ok(registration) = self.registration(&snapshot.models)
        {
            if legacy {
                self.save_cache(&snapshot).await;
            }
            tracing::debug!(
                source = if legacy { "legacy" } else { "sqlite" },
                "custom model catalog cache hit"
            );
            return Ok((Some(snapshot), registration));
        }
        let snapshot = match self.fetch().await {
            Ok(snapshot) => snapshot,
            Err(error) => {
                tracing::warn!(kind = ?error.kind(), "could not discover remote custom models; using configured models");
                return Ok((None, self.registration(&[])?));
            }
        };
        let registration = match self.registration(&snapshot.models) {
            Ok(registration) => registration,
            Err(_) => return Ok((None, self.registration(&[])?)),
        };
        self.save_cache(&snapshot).await;
        Ok((Some(snapshot), registration))
    }

    async fn fetch(&self) -> io::Result<CatalogSnapshot> {
        tracing::debug!("fetching the custom model catalog from the gateway");
        let models = self.gateway.list_models().await?;
        Ok(CatalogSnapshot {
            models,
            fetched_at: OffsetDateTime::now_utc(),
        })
    }

    fn registration(&self, models: &[String]) -> io::Result<ProviderRegistration> {
        let config = match &self.source {
            ModelSource::Explicit(config) => config,
            ModelSource::Settings { manual, policy } => {
                let mut registration = manual.clone();
                for id in models {
                    if !registration.adapters.contains_key(id) {
                        let adapter = self.gateway.model_adapter(id)?;
                        registration.adapters.insert(
                            id.clone(),
                            policy.configure_adapter(id, adapter, Vec::new()),
                        );
                        registration.info.models.push(id.clone());
                    }
                }
                return Ok(registration);
            }
        };
        let model_ids: BTreeSet<_> = config
            .declared_models()
            .chain(models.iter().map(String::as_str))
            .collect();
        let adapters = model_ids
            .into_iter()
            .map(|id| Ok((id.to_owned(), self.gateway.model_adapter(id)?)))
            .collect::<io::Result<_>>()?;
        config.prepare(adapters)
    }

    async fn read_cache(&self) -> Option<(CatalogSnapshot, bool)> {
        let cache = self.cache.clone();
        let cache_key = self.cache_key.clone();
        let result = tokio::task::spawn_blocking(move || {
            let now = OffsetDateTime::now_utc();
            let persisted = match cache.load(&cache_key) {
                Ok(record) => record,
                Err(_) => {
                    tracing::warn!("could not read the custom model catalog cache");
                    None
                }
            };
            if let Some(CachedCustomModelList { models, fetched_at }) = persisted
                && let (Ok(models), Ok(fetched_at)) = (
                    serde_json::from_str(&models),
                    OffsetDateTime::parse(&fetched_at, &Rfc3339),
                )
            {
                let snapshot = CatalogSnapshot { models, fetched_at };
                if snapshot.is_fresh(now) {
                    return Some((snapshot, false));
                }
            }
            // Import only the configured endpoint's record and preserve the original TTL.
            let path = std::env::home_dir()?.join(".cac.json");
            let snapshot = read_legacy_cache(&path, &cache_key)?;
            snapshot.is_fresh(now).then_some((snapshot, true))
        })
        .await;
        match result {
            Ok(snapshot) => snapshot,
            Err(_) => {
                tracing::warn!("custom model catalog cache reader stopped");
                None
            }
        }
    }

    async fn save_cache(&self, snapshot: &CatalogSnapshot) {
        let cache = self.cache.clone();
        let cache_key = self.cache_key.clone();
        let models = snapshot.models.clone();
        let fetched_at = snapshot.fetched_at;
        let result = tokio::task::spawn_blocking(move || -> io::Result<()> {
            let models = serde_json::to_string(&models)?;
            let oldest = (OffsetDateTime::now_utc() - CACHE_TTL)
                .format(&Rfc3339)
                .map_err(io::Error::other)?;
            let fetched_at = fetched_at.format(&Rfc3339).map_err(io::Error::other)?;
            cache.save(
                &cache_key,
                &CachedCustomModelList { models, fetched_at },
                &oldest,
            )
        })
        .await;
        if !matches!(result, Ok(Ok(()))) {
            tracing::warn!("could not persist the custom model catalog cache");
        }
    }
}

impl ActiveModelDiscovery {
    pub(super) fn matches_settings(&self, proposed: &RemoteModelsFetcher) -> bool {
        self.fetcher.cache_key == proposed.cache_key
            && matches!(
                (&self.fetcher.source, &proposed.source),
                (ModelSource::Settings { policy: current, .. }, ModelSource::Settings { policy: next, .. })
                    if current == next
            )
    }

    pub(super) fn pending(fetcher: Arc<RemoteModelsFetcher>) -> Self {
        Self {
            fetcher,
            current: Mutex::new(RefreshState {
                snapshot: None,
                retry_at: None,
            }),
        }
    }

    pub(super) fn new(
        fetcher: Arc<RemoteModelsFetcher>,
        snapshot: Option<CatalogSnapshot>,
    ) -> Self {
        Self {
            fetcher,
            current: Mutex::new(RefreshState {
                retry_at: snapshot
                    .is_none()
                    .then(|| tokio::time::Instant::now() + REFRESH_BACKOFF),
                snapshot,
            }),
        }
    }

    pub async fn refresh_if_expired(
        &self,
        publish: impl FnOnce(ProviderRegistration) -> io::Result<()>,
    ) {
        // Concurrent readers use the registered directory while one reader refreshes it.
        let Ok(mut current) = self.current.try_lock() else {
            return;
        };
        if current
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.is_fresh(OffsetDateTime::now_utc()))
            || current
                .retry_at
                .is_some_and(|retry_at| tokio::time::Instant::now() < retry_at)
        {
            return;
        }
        match self.refresh(current.snapshot.as_ref(), publish).await {
            Ok(snapshot) => {
                current.retry_at = None;
                let snapshot = current.snapshot.insert(snapshot);
                self.fetcher.save_cache(snapshot).await;
            }
            Err(_) => {
                current.retry_at = Some(tokio::time::Instant::now() + REFRESH_BACKOFF);
                tracing::warn!("could not refresh the custom model catalog");
            }
        }
    }

    async fn refresh(
        &self,
        current: Option<&CatalogSnapshot>,
        publish: impl FnOnce(ProviderRegistration) -> io::Result<()>,
    ) -> io::Result<CatalogSnapshot> {
        if current.is_none()
            && let Some((snapshot, _)) = self.fetcher.read_cache().await
        {
            publish(self.fetcher.registration(&snapshot.models)?)?;
            return Ok(snapshot);
        }
        let snapshot = self.fetcher.fetch().await?;
        if current.is_none_or(|current| snapshot.models != current.models) {
            publish(self.fetcher.registration(&snapshot.models)?)?;
        }
        Ok(snapshot)
    }
}

fn cache_key(base_url: &str, api_key: &str, provider_id: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(base_url);
    digest.update([0]);
    digest.update(api_key);
    digest.update([0]);
    digest.update(provider_id);
    hex::encode(digest.finalize())
}

fn read_legacy_cache(path: &Path, key: &str) -> Option<CatalogSnapshot> {
    #[derive(Deserialize)]
    struct LegacySnapshot {
        models: Vec<String>,
        timestamp: i64,
    }
    let mut document: serde_json::Value = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    let LegacySnapshot { models, timestamp } = serde_json::from_value(
        document
            .get_mut("providerModelsCache")?
            .get_mut(key)?
            .take(),
    )
    .ok()?;
    let fetched_at =
        OffsetDateTime::from_unix_timestamp_nanos(i128::from(timestamp) * 1_000_000).ok()?;
    Some(CatalogSnapshot { models, fetched_at })
}

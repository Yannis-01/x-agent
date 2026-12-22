use crate::{
    CustomModelConfig, ProviderRegistration,
    catalog_storage::{CatalogDatabase, CatalogKey, CatalogRow},
    settings::SettingsModelPolicy,
};
use core_contracts::{
    CustomModelGateway, ErrorCategory, Modality, ModelAdapterIdentity, ModelRef, ModelRouteScope,
};
use model_access_contracts::inference::{EffortValue, ThinkingConfig};
use model_providers_contracts::model_defaults::{
    ModelDefaults, ReasoningEffort, ResolvedCallDefaults, SettingsModelGateway, ThinkingFormat,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::sync::Mutex;

#[cfg(test)]
#[path = "../tests/unit/discovery.rs"]
mod tests;

const CACHE_TTL: Duration = Duration::hours(24);
const REFRESH_BACKOFF: std::time::Duration = std::time::Duration::from_secs(30);
const SCHEMA_VERSION: u8 = 1;

pub(super) struct RemoteModelsFetcher {
    source: ModelSource,
    gateway: Arc<dyn CustomModelGateway>,
    cache_key: String,
}

enum ModelSource {
    Explicit(CustomModelConfig),
    Settings {
        manual: ProviderRegistration,
        policy: SettingsModelPolicy,
        gateway: Arc<dyn SettingsModelGateway>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RefreshMode {
    Cold,
    Periodic,
    /// Requests queued before the same fetch completed share its result.
    Force(tokio::time::Instant),
}

#[derive(Default)]
pub(super) struct RefreshReport {
    succeeded: usize,
    failed: usize,
}

impl RefreshReport {
    pub(super) fn add(&mut self, results: impl IntoIterator<Item = io::Result<()>>) {
        for result in results {
            if result.is_ok() {
                self.succeeded += 1;
            } else {
                self.failed += 1;
            }
        }
    }

    pub(super) fn finish(self, project: Self) -> io::Result<()> {
        let succeeded = self.succeeded + project.succeeded;
        let failed = self.failed + project.failed;
        if failed > 0 {
            agent_telemetry::event!(Warn, "Some model catalogs could not be refreshed");
            tracing::warn!(
                succeeded,
                failed,
                "Some model catalogs could not be refreshed"
            );
            if succeeded == 0 {
                return Err(io::Error::other("no model catalog refresh succeeded"));
            }
        }
        Ok(())
    }
}

pub struct ActiveModelDiscovery {
    fetcher: Arc<RemoteModelsFetcher>,
    cache: Option<Arc<CatalogDatabase>>,
    key: CatalogKey,
    active: AtomicBool,
    current: Mutex<RefreshState>,
}

#[derive(Default)]
struct RefreshState {
    initialized: bool,
    snapshot: CatalogSnapshot,
    retry_at: Option<tokio::time::Instant>,
    // Scoped to this exact registration. Replacing credentials or settings
    // creates a new discovery and cannot reuse another provider's result.
    completed: Option<(tokio::time::Instant, bool)>,
    persisted: Option<CatalogRow>,
    cache_read_succeeded: bool,
}

#[derive(Default)]
pub(super) struct CatalogSnapshot {
    models: Vec<String>,
    thinking_formats: BTreeMap<String, ThinkingFormat>,
    fetched_at: Option<OffsetDateTime>,
    discovery_profile: Option<String>,
}

impl CatalogSnapshot {
    fn is_fresh(&self, now: OffsetDateTime) -> bool {
        self.fetched_at.is_some_and(|fetched_at| {
            let age = now - fetched_at;
            age >= Duration::ZERO && age < CACHE_TTL
        })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CatalogPayload {
    schema_version: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    discovery_profile: Option<String>,
    profile_digest: String,
    #[serde(rename = "providerId", skip_serializing_if = "Option::is_none")]
    provider_id: Option<String>,
    models: Vec<CatalogModel>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CatalogModel {
    model_id: String,
    discovered: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    config_digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    context: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    input: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    modalities: Option<Modalities>,
    #[serde(skip_serializing_if = "Option::is_none")]
    capabilities: Option<CatalogCapabilities>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model_param: Option<ModelDefaults>,
    #[serde(skip_serializing_if = "Option::is_none")]
    discovered_thinking_format: Option<ThinkingFormat>,
    #[serde(skip_serializing_if = "Option::is_none")]
    custom_config: Option<CustomConfig>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Modalities {
    #[serde(skip_serializing_if = "Option::is_none")]
    input: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output: Option<Vec<String>>,
}

#[derive(Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CatalogCapabilities {
    #[serde(skip_serializing_if = "Option::is_none")]
    streaming: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_calling: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parallel_tool_calls: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    structured_outputs: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    prompt_caching: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_thinking_tokens: Option<u32>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CustomConfig {
    reasoning_effort: ReasoningEffort,
}

impl RemoteModelsFetcher {
    pub(super) fn new(
        config: CustomModelConfig,
        connect: impl FnOnce(&str, &str) -> io::Result<Arc<dyn CustomModelGateway>>,
    ) -> io::Result<Self> {
        let connection = config.connection()?;
        let gateway = connect(connection.base_url, connection.bearer())?;
        // 配置省略接入标识时按它唯一的接入取键，保持已有缓存行可用。
        let cache_key = cache_key(
            connection.base_url,
            connection.bearer(),
            config.provider_id(),
        );
        Ok(Self {
            source: ModelSource::Explicit(config),
            gateway,
            cache_key,
        })
    }

    pub(super) fn for_settings(
        registration: &ProviderRegistration,
        gateway: Arc<dyn SettingsModelGateway>,
        url: &str,
        key: &str,
        policy: SettingsModelPolicy,
    ) -> Self {
        let mut cache_key = cache_key(url, key, registration.provider_id());
        if let Some(headers) = policy.header_revision {
            // Custom headers can select a different upstream catalog.
            let mut digest = Sha256::new();
            digest.update(cache_key.as_bytes());
            digest.update(headers);
            cache_key = hex::encode(digest.finalize());
        }
        Self {
            source: ModelSource::Settings {
                manual: registration.clone(),
                policy,
                gateway: gateway.clone(),
            },
            gateway,
            cache_key,
        }
    }

    async fn fetch(&self) -> io::Result<CatalogSnapshot> {
        agent_telemetry::event!(Debug, "fetching the custom model catalog from the gateway");
        tracing::debug!("fetching the custom model catalog from the gateway");
        let mut snapshot = CatalogSnapshot {
            fetched_at: Some(OffsetDateTime::now_utc()),
            ..CatalogSnapshot::default()
        };
        match &self.source {
            ModelSource::Explicit(_) => snapshot.models = self.gateway.list_models().await?,
            ModelSource::Settings {
                gateway,
                manual,
                policy,
            } => {
                snapshot.discovery_profile = Some(policy.profile.clone());
                for entry in gateway.discover_models_for(&manual.info.models).await? {
                    if let Some(format) = entry.thinking_format {
                        snapshot.thinking_formats.insert(entry.id.clone(), format);
                    }
                    snapshot.models.push(entry.id);
                }
            }
        }
        Ok(snapshot)
    }

    fn is_fresh(&self, snapshot: &CatalogSnapshot) -> bool {
        // Legacy SQLite and CLI lists are useful offline, but were not checked
        // against a protocol. Refresh them even when their timestamp is recent.
        if matches!(&self.source, ModelSource::Settings { .. })
            && snapshot.discovery_profile.is_none()
        {
            return false;
        }
        snapshot.is_fresh(OffsetDateTime::now_utc())
    }

    fn restore(&self, row: &CatalogRow) -> Option<CatalogSnapshot> {
        let snapshot = decode_row(row)?;
        if let Some(profile) = &snapshot.discovery_profile {
            if !matches!(&self.source, ModelSource::Settings { policy, .. } if &policy.profile == profile)
            {
                return Some(CatalogSnapshot::default());
            }
        }
        Some(snapshot)
    }

    fn registration(&self, snapshot: &CatalogSnapshot) -> io::Result<ProviderRegistration> {
        let config = match &self.source {
            ModelSource::Explicit(config) => config,
            ModelSource::Settings {
                manual,
                policy,
                gateway,
            } => {
                let mut registration = manual.clone();
                for id in &snapshot.models {
                    if policy.excluded_models.contains(id) {
                        continue;
                    }
                    let existing = registration.adapters.get(id);
                    let format = snapshot.thinking_formats.get(id).copied();
                    if existing.is_none() || format.is_some() {
                        let roles = existing
                            .map_or_else(Vec::new, |adapter| adapter.model_roles().to_vec());
                        let adapter = policy.model_adapter(gateway.as_ref(), id, roles, format)?;
                        if registration.adapters.insert(id.clone(), adapter).is_none() {
                            registration.info.models.push(id.clone());
                        }
                    }
                }
                return Ok(registration);
            }
        };
        let model_ids: BTreeSet<_> = config
            .declared_models()
            .chain(snapshot.models.iter().map(String::as_str))
            .collect();
        let adapters = model_ids
            .into_iter()
            .map(|id| Ok((id.to_owned(), self.gateway.model_adapter(id)?)))
            .collect::<io::Result<_>>()?;
        config.prepare(adapters)
    }

    fn row(
        &self,
        snapshot: &CatalogSnapshot,
        registration: &ProviderRegistration,
    ) -> io::Result<CatalogRow> {
        let discovered: BTreeSet<_> = snapshot.models.iter().collect();
        let mut models = Vec::with_capacity(registration.adapters.len());
        let mut digest = Sha256::new();
        digest.update(b"codeagent.custom-model-catalog.profile.v1\0");
        for (id, adapter) in &registration.adapters {
            let capabilities = adapter.model_capabilities();
            let mut defaults = match &self.source {
                ModelSource::Settings { policy, .. } => policy.catalog_defaults_for(id),
                ModelSource::Explicit(_) => ModelDefaults::default(),
            };
            defaults.max_output_tokens = defaults
                .max_output_tokens
                .or(capabilities.max_output_tokens);
            let protocol = &capabilities.protocol;
            // Only persist confirmed capabilities under the shared directory field names.
            let features = CatalogCapabilities {
                streaming: protocol.usage_in_stream.then_some(true),
                tool_calling: (protocol.tool_choice || protocol.parallel_tool_calls)
                    .then_some(true),
                parallel_tool_calls: protocol.parallel_tool_calls.then_some(true),
                structured_outputs: protocol.structured_outputs.then_some(true),
                prompt_caching: protocol.prompt_caching.then_some(true),
                max_thinking_tokens: capabilities.max_thinking_tokens,
            };
            let modal_names = |values: Option<Vec<Modality>>| {
                values.map(|values| {
                    values
                        .into_iter()
                        .filter_map(|item| {
                            Some(match item {
                                Modality::Text => "text".into(),
                                Modality::Image => "image".into(),
                                Modality::Audio => "audio".into(),
                                Modality::Video => "video".into(),
                                Modality::Other(name) => name,
                                _ => return None,
                            })
                        })
                        .collect()
                })
            };
            let input = modal_names(capabilities.input_modalities);
            let output = modal_names(capabilities.output_modalities);
            let model = CatalogModel {
                model_id: id.clone(),
                discovered: discovered.contains(id),
                config_digest: adapter_config_digest(&adapter.identity()),
                context: capabilities.context_window,
                input: capabilities.max_input_tokens,
                output: capabilities.max_output_tokens,
                modalities: (input.is_some() || output.is_some())
                    .then_some(Modalities { input, output }),
                capabilities: (features != CatalogCapabilities::default()).then_some(features),
                model_param: (defaults != ModelDefaults::default()).then_some(defaults),
                discovered_thinking_format: snapshot.thinking_formats.get(id).copied(),
                custom_config: None,
            };
            digest.update(adapter.protocol_profile().unwrap_or_default().as_bytes());
            digest.update([0]);
            digest.update(serde_json::to_vec(&model)?);
            models.push(model);
        }
        let payload = CatalogPayload {
            schema_version: SCHEMA_VERSION,
            discovery_profile: snapshot.discovery_profile.clone(),
            profile_digest: hex::encode(digest.finalize()),
            provider_id: Some(registration.provider_id().to_owned()),
            models,
        };
        let fetched_at = snapshot
            .fetched_at
            .map(|timestamp| timestamp.to_offset(time::UtcOffset::UTC).format(&Rfc3339))
            .transpose()
            .map_err(io::Error::other)?;
        Ok(CatalogRow {
            payload: serde_json::to_string(&payload)?,
            fetched_at,
        })
    }

    async fn read_cli_cache(&self) -> Option<CatalogSnapshot> {
        let cache_key = self.cache_key.clone();
        tokio::task::spawn_blocking(move || {
            let path = std::env::home_dir()?.join(".cac.json");
            read_cli_cache(&path, &cache_key).filter(|snapshot| {
                snapshot
                    .fetched_at
                    .is_some_and(|timestamp| timestamp <= OffsetDateTime::now_utc())
            })
        })
        .await
        .ok()
        .flatten()
    }
}

impl ActiveModelDiscovery {
    pub(super) fn new(
        fetcher: Arc<RemoteModelsFetcher>,
        cache: Option<Arc<CatalogDatabase>>,
        scope: Option<&ModelRouteScope>,
    ) -> Self {
        Self {
            key: CatalogKey::new(&fetcher.cache_key, scope),
            fetcher,
            cache,
            active: AtomicBool::new(true),
            current: Mutex::new(RefreshState::default()),
        }
    }

    pub(super) fn matches_settings(&self, proposed: &RemoteModelsFetcher) -> bool {
        self.fetcher.cache_key == proposed.cache_key
            && matches!(
                (&self.fetcher.source, &proposed.source),
                (ModelSource::Settings { policy: current, .. }, ModelSource::Settings { policy: next, .. }) if current == next
            )
    }

    pub(super) async fn call_defaults(
        &self,
        model: &ModelRef,
        identity: &ModelAdapterIdentity,
    ) -> Result<ResolvedCallDefaults, ErrorCategory> {
        let (Some(cache), ModelSource::Settings { .. }) = (&self.cache, &self.fetcher.source)
        else {
            return Ok(ResolvedCallDefaults::default());
        };
        let Some(digest) = adapter_config_digest(identity) else {
            return Ok(ResolvedCallDefaults::default());
        };
        if !self.is_active() {
            return Err(ErrorCategory::Unavailable);
        }

        let row = cache
            .read(&self.key)
            .await
            .map_err(|_| ErrorCategory::Unavailable)?;
        if let Some(controls) = cached_call_defaults(row.as_ref(), model, &digest) {
            return self.check_cached_controls(controls);
        }

        // A cold project provider or an older cache row may need the current profile written first.
        let mut current = self.current.lock().await;
        let row = cache
            .read(&self.key)
            .await
            .map_err(|_| ErrorCategory::Unavailable)?;
        if let Some(controls) = cached_call_defaults(row.as_ref(), model, &digest) {
            return self.check_cached_controls(controls);
        }
        let restored;
        let snapshot = if current.initialized {
            &current.snapshot
        } else {
            restored = row
                .as_ref()
                .and_then(|row| self.fetcher.restore(row))
                .unwrap_or_default();
            &restored
        };
        let registration = self
            .fetcher
            .registration(snapshot)
            .map_err(|_| ErrorCategory::Unavailable)?;
        let row = self
            .fetcher
            .row(snapshot, &registration)
            .map_err(|_| ErrorCategory::Unavailable)?;
        if cached_call_defaults(Some(&row), model, &digest).is_none() {
            return Err(ErrorCategory::Unavailable);
        }
        if !cache
            .write(&self.key, &row, || self.is_active())
            .await
            .map_err(|_| ErrorCategory::Unavailable)?
        {
            return Err(ErrorCategory::Unavailable);
        }
        current.persisted = Some(row);

        let stored = cache
            .read(&self.key)
            .await
            .map_err(|_| ErrorCategory::Unavailable)?;
        let controls = cached_call_defaults(stored.as_ref(), model, &digest)
            .ok_or(ErrorCategory::Unavailable)?;
        self.check_cached_controls(controls)
    }

    fn check_cached_controls(
        &self,
        defaults: ResolvedCallDefaults,
    ) -> Result<ResolvedCallDefaults, ErrorCategory> {
        if !self.is_active() || defaults.controls.max_output_tokens_override == Some(0) {
            return Err(ErrorCategory::Unavailable);
        }
        Ok(defaults)
    }

    pub fn retire(&self) {
        self.active.store(false, Ordering::Release);
    }

    fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    async fn read(&self) -> Option<(CatalogSnapshot, Option<CatalogRow>)> {
        if let Some(cache) = &self.cache {
            match cache.read(&self.key).await {
                Ok(Some(row)) => {
                    if let Some(snapshot) = self.fetcher.restore(&row) {
                        return Some((snapshot, Some(row)));
                    }
                }
                Ok(None) => {}
                Err(_) => {
                    agent_telemetry::event!(Warn, "could not read the custom model catalog");
                    tracing::warn!("could not read the custom model catalog");
                    return None;
                }
            }
        }
        Some((
            self.fetcher.read_cli_cache().await.unwrap_or_default(),
            None,
        ))
    }

    async fn persist(&self, current: &mut RefreshState, registration: &ProviderRegistration) {
        let Some(cache) = &self.cache else { return };
        let Ok(row) = self.fetcher.row(&current.snapshot, registration) else {
            agent_telemetry::event!(Warn, "could not encode the custom model catalog");
            tracing::warn!("could not encode the custom model catalog");
            return;
        };
        if (current.cache_read_succeeded || current.snapshot.fetched_at.is_some())
            && current.persisted.as_ref() != Some(&row)
        {
            match cache.write(&self.key, &row, || self.is_active()).await {
                Ok(true) => current.persisted = Some(row),
                Ok(false) if !self.is_active() => {}
                _ => {
                    agent_telemetry::event!(
                        Warn,
                        "could not confirm the custom model catalog write",
                    );
                    tracing::warn!("could not confirm the custom model catalog write")
                }
            }
        }
    }

    pub(super) async fn prepare(&self) -> io::Result<ProviderRegistration> {
        let mut current = self.current.lock().await;
        let restored = self.initialize(&mut current).await?;
        if self.fetcher.is_fresh(&current.snapshot) {
            return Ok(restored);
        }
        match self.fetcher.fetch().await.and_then(|snapshot| {
            let registration = self.fetcher.registration(&snapshot)?;
            Ok((snapshot, registration))
        }) {
            Ok((snapshot, registration)) => {
                current.snapshot = snapshot;
                Ok(registration)
            }
            Err(error) => {
                current.retry_at = Some(tokio::time::Instant::now() + REFRESH_BACKOFF);
                agent_telemetry::event!(Warn, "could not discover remote custom models");
                tracing::warn!({ "error.type" = ?error.kind() }, "could not discover remote custom models");
                Ok(restored)
            }
        }
    }

    pub(super) async fn persist_initial(&self, registration: &ProviderRegistration) {
        let mut current = self.current.lock().await;
        self.persist(&mut current, registration).await;
    }

    async fn initialize(&self, current: &mut RefreshState) -> io::Result<ProviderRegistration> {
        let read = self.read().await;
        current.cache_read_succeeded = read.is_some();
        let (mut snapshot, row) = read.unwrap_or_default();
        let registration = match self.fetcher.registration(&snapshot) {
            Ok(registration) => registration,
            Err(_) => {
                snapshot = CatalogSnapshot::default();
                self.fetcher.registration(&snapshot)?
            }
        };
        current.snapshot = snapshot;
        current.initialized = true;
        current.persisted = row;
        Ok(registration)
    }

    pub async fn restore_if_pending(
        &self,
        publish: impl FnOnce(ProviderRegistration) -> io::Result<()>,
    ) {
        let mut current = self.current.lock().await;
        if !self.is_active() || current.initialized {
            return;
        }
        if let Ok(registration) = self.initialize(&mut current).await {
            if publish(registration.clone()).is_ok() {
                self.persist(&mut current, &registration).await;
            } else {
                current.initialized = false;
            }
        }
    }

    pub async fn refresh_if_expired(
        &self,
        publish: impl FnOnce(ProviderRegistration) -> io::Result<()>,
    ) {
        let _ = self.refresh(RefreshMode::Cold, publish).await;
    }

    pub(crate) async fn refresh(
        &self,
        mode: RefreshMode,
        publish: impl FnOnce(ProviderRegistration) -> io::Result<()>,
    ) -> io::Result<()> {
        // A query must not wait behind an in-flight remote fetch. Explicit
        // refreshes serialize with a cold load so their completion is truthful.
        let mut current = match self.current.try_lock() {
            Ok(current) => current,
            Err(_) if matches!(mode, RefreshMode::Force(_)) => self.current.lock().await,
            Err(_) => return Ok(()),
        };
        if !self.is_active() {
            return Err(io::Error::other("model registration retired"));
        }
        if let RefreshMode::Force(requested) = mode
            && let Some((completed, success)) = current.completed
            && completed >= requested
        {
            return if success {
                Ok(())
            } else {
                Err(io::Error::other("shared catalog refresh failed"))
            };
        }
        let recovered = if current.initialized {
            None
        } else {
            self.initialize(&mut current).await.ok()
        };
        let mut failed = false;
        let refresh_due = matches!(mode, RefreshMode::Force(_))
            || (mode == RefreshMode::Periodic || !self.fetcher.is_fresh(&current.snapshot))
                && current
                    .retry_at
                    .is_none_or(|deadline| tokio::time::Instant::now() >= deadline);
        let fetched = if refresh_due {
            match self.fetcher.fetch().await.and_then(|snapshot| {
                let registration = self.fetcher.registration(&snapshot)?;
                Ok((snapshot, registration))
            }) {
                Ok(result) => Some(result),
                Err(_) => {
                    failed = true;
                    current.retry_at = Some(tokio::time::Instant::now() + REFRESH_BACKOFF);
                    agent_telemetry::event!(Warn, "could not refresh the custom model catalog");
                    tracing::warn!("could not refresh the custom model catalog");
                    None
                }
            }
        } else {
            None
        };
        if !self.is_active() {
            return Err(io::Error::other("model registration retired"));
        }
        let result = async {
            if let Some((snapshot, registration)) = fetched {
                // Preserve adapter handles when only the fetch time changed.
                if recovered.is_some()
                    || current.snapshot.models != snapshot.models
                    || current.snapshot.thinking_formats != snapshot.thinking_formats
                {
                    publish(registration.clone())?;
                }
                current.snapshot = snapshot;
                current.retry_at = None;
                self.persist(&mut current, &registration).await;
            } else if let Some(registration) = recovered {
                publish(registration.clone())?;
                self.persist(&mut current, &registration).await;
            }
            Ok::<_, io::Error>(())
        }
        .await;
        if result.is_err() {
            current.initialized = false;
            current.retry_at = Some(tokio::time::Instant::now() + REFRESH_BACKOFF);
            agent_telemetry::event!(Warn, "could not refresh the custom model catalog");
            tracing::warn!("could not refresh the custom model catalog");
        }
        if refresh_due {
            current.completed = Some((tokio::time::Instant::now(), !failed && result.is_ok()));
        }
        result?;
        if failed {
            return Err(io::Error::other("catalog fetch failed"));
        }
        Ok(())
    }
}

fn adapter_config_digest(identity: &ModelAdapterIdentity) -> Option<String> {
    identity
        .approval
        .as_ref()
        .or(identity.text.as_ref())
        .map(|identity| hex::encode(identity.config_digest))
}

fn cached_call_defaults(
    row: Option<&CatalogRow>,
    model: &ModelRef,
    digest: &str,
) -> Option<ResolvedCallDefaults> {
    let payload = decode_payload(row?)?;
    if payload.provider_id.as_deref() != model.provider_id.as_deref() {
        return None;
    }
    let entry = payload.models.into_iter().find(|entry| {
        entry.model_id == model.model_id && entry.config_digest.as_deref() == Some(digest)
    })?;
    let defaults = entry.model_param.unwrap_or_default();
    let mut controls = defaults.call_controls.unwrap_or_default();
    controls.temperature = controls.temperature.or(defaults.temperature);
    controls.top_p = controls.top_p.or(defaults.top_p);
    controls.stop = controls.stop.or(defaults.stop);
    controls.max_output_tokens_override = controls
        .max_output_tokens_override
        .or(defaults.max_output_tokens)
        .or(entry.output);
    controls.thinking = controls
        .thinking
        .or(defaults.enable_thinking.map(|enabled| {
            if enabled {
                ThinkingConfig::Adaptive
            } else {
                ThinkingConfig::Disabled
            }
        }));
    controls.effort_value = controls.effort_value.or_else(|| {
        defaults
            .reasoning_effort
            .or(entry.custom_config.map(|config| config.reasoning_effort))
            .map(|effort| EffortValue(effort.as_str().into()))
    });
    Some(ResolvedCallDefaults { controls })
}

fn decode_payload(row: &CatalogRow) -> Option<CatalogPayload> {
    let payload: CatalogPayload = serde_json::from_str(&row.payload).ok()?;
    if payload.schema_version != SCHEMA_VERSION
        || payload.profile_digest.len() != 64
        || !payload
            .profile_digest
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return None;
    }
    Some(payload)
}

fn decode_row(row: &CatalogRow) -> Option<CatalogSnapshot> {
    let payload = decode_payload(row)?;
    let fetched_at = match row.fetched_at.as_deref() {
        Some(value) => Some(OffsetDateTime::parse(value, &Rfc3339).ok()?),
        None if payload.models.iter().any(|model| model.discovered) => return None,
        None => None,
    };
    if fetched_at.is_some_and(|timestamp| timestamp > OffsetDateTime::now_utc()) {
        return None;
    }
    // Only the discovery results survive a profile change. Parameters are always resolved from
    // this generation's authorized settings and adapters, and written only if the row differs.
    let mut snapshot = CatalogSnapshot {
        fetched_at,
        discovery_profile: payload.discovery_profile,
        ..CatalogSnapshot::default()
    };
    for model in payload.models.into_iter().filter(|model| model.discovered) {
        if let Some(format) = model.discovered_thinking_format {
            snapshot
                .thinking_formats
                .insert(model.model_id.clone(), format);
        }
        snapshot.models.push(model.model_id);
    }
    Some(snapshot)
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

fn read_cli_cache(path: &Path, key: &str) -> Option<CatalogSnapshot> {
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
    Some(CatalogSnapshot {
        models,
        fetched_at: Some(fetched_at),
        ..CatalogSnapshot::default()
    })
}

impl ActiveModelDiscovery {
    pub(crate) fn fetch_failed(&self) -> bool {
        self.is_active()
            && self
                .current
                .try_lock()
                .is_ok_and(|state| state.retry_at.is_some())
    }
}

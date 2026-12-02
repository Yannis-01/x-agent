//! Process SDK, typed evaluation, overrides and refresh subscriptions.

use crate::{
    ConfigRefresher, EvalResult, EvalSource, FeatureCache, FeatureFlagApiClient,
    FeatureFlagApiClientOptions, InitError, LOG_TARGET, RefreshCallback, RefreshOutcome,
    RefresherOptions,
    attribute_registry::USER_ID,
    attribute_store::{Store, process_store},
    refresher::invoke_callback,
};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::sync::PoisonError;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, LazyLock, Mutex, RwLock},
};
use tokio::runtime::Handle;

#[derive(Default)]
/// Options for [`FeatureFlagSDK::init`] (detailed design §3.4).
pub struct SdkInitOptions {
    /// FlagHub backend base URL.
    pub base_url: String,
    /// Account token sent as `X-Auth-Token`.
    pub auth_token: Option<String>,
    /// Project credential sent as `Authorization: Bearer`.
    pub sdk_key: Option<String>,
    /// User identifier used as the default hash attribute.
    pub user_id: Option<String>,
    /// Polling interval; `None` selects `DEFAULT_INTERVAL_MS`.
    pub refresh_interval_ms: Option<u64>,
    /// Enable polling; defaults to `false` (detailed design §13).
    pub enable_auto_refresh: Option<bool>,
}

/// Process level SDK facade over the cache, attribute store and refresher (§10).
pub struct FeatureFlagSDK {
    cache: Arc<FeatureCache>,
    attributes: Arc<Store>,
    lifecycle: Mutex<Lifecycle>,
    overrides: RwLock<HashMap<String, String>>,
    callbacks: Arc<Mutex<Vec<RefreshCallback>>>,
}

#[derive(Default)]
struct Lifecycle {
    active: Option<Active>,
    user_id: Option<String>,
    initialized_once: bool,
}

struct Active {
    refresher: ConfigRefresher,
    executor: Handle,
}

impl FeatureFlagSDK {
    /// Create the SDK bound to the process-wide attribute store and default cache path (§10.1).
    pub fn new() -> Self {
        Self::with_cache(FeatureCache::new(), process_store())
    }

    /// Use caller-owned attributes and an explicit cache path. None is memory-only.
    pub fn with_cache_path(path: Option<PathBuf>) -> Self {
        Self::with_cache(FeatureCache::with_path(path), Arc::new(Store::default()))
    }

    fn with_cache(cache: FeatureCache, attributes: Arc<Store>) -> Self {
        Self {
            cache: Arc::new(cache),
            attributes,
            lifecycle: Mutex::default(),
            overrides: RwLock::default(),
            callbacks: Arc::default(),
        }
    }

    /// Initialize once; repeated calls are no-ops and never block on the first fetch (§10.1).
    pub async fn init(&self, options: SdkInitOptions) -> Result<(), InitError> {
        let executor = Handle::try_current().map_err(|_| InitError::NoRuntime)?;
        let api = Arc::new(FeatureFlagApiClient::new(FeatureFlagApiClientOptions {
            base_url: options.base_url,
            auth_token: options.auth_token,
            sdk_key: options.sdk_key,
            ..Default::default()
        })?);
        let callbacks = self.callbacks.clone();
        let refresher = ConfigRefresher::new(
            self.cache.clone(),
            api,
            Some(RefresherOptions {
                interval_ms: options.refresh_interval_ms,
                on_refresh_success: Some(Arc::new(move || {
                    let registered = callbacks
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .clone();
                    for callback in &registered {
                        invoke_callback(callback);
                    }
                })),
            }),
        );
        let mut state = self
            .lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        drop(state.active.take());
        self.cache.reload();
        state.user_id = options.user_id.filter(|id| !id.is_empty());
        if let Some(id) = &state.user_id {
            self.attributes.set(USER_ID, Value::from(id.as_str()));
        }
        if state.initialized_once {
            refresher.driver().require_full_refresh();
        }
        if options.enable_auto_refresh == Some(true) {
            refresher.start_on(&executor);
        }
        state.active = Some(Active {
            refresher,
            executor,
        });
        state.initialized_once = true;
        drop(state);
        let version = self.get_version();
        let feature_count = self.get_feature_count();
        tracing::debug!(
            target: LOG_TARGET,
            version,
            feature_count,
            "[FeatureFlagSDK] initialized, version={version}, featureCount={feature_count}"
        );
        Ok(())
    }

    /// Stop refreshing and drop the loaded snapshot; overrides and callbacks are kept (§10.5).
    pub fn destroy(&self) {
        let destroyed = self
            .lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .active
            .take()
            .is_some();
        if destroyed {
            tracing::debug!(target: LOG_TARGET, "[FeatureFlagSDK] destroyed");
        }
    }

    /// Whether `init` completed successfully.
    pub fn is_initialized(&self) -> bool {
        self.lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .active
            .is_some()
    }

    /// Loaded configuration version; 0 before the first load (§10.6).
    pub fn get_version(&self) -> i64 {
        self.cache.get_version()
    }

    /// Number of loaded features (§10.6).
    pub fn get_feature_count(&self) -> usize {
        self.cache.get_feature_count()
    }

    /// The attribute store evaluations read from (§9).
    pub fn attributes(&self) -> &Store {
        &self.attributes
    }

    /// Force a feature value in this process; overrides beat every rule (§7.1).
    pub fn set_override(&self, key: &str, value: &str) {
        self.overrides
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key.into(), value.into());
    }

    /// Remove every override set with `set_override` (§7.1).
    pub fn clear_overrides(&self) {
        self.overrides
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }

    /// Evaluate a feature against the collected attributes (§10.2).
    pub fn eval_feature(&self, key: &str) -> EvalResult {
        if let Some(value) = self
            .overrides
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(key)
        {
            return EvalResult::found(value, "unknown", EvalSource::Force);
        }
        if self.cache.has_feature(key) {
            let mut values = self.attributes.collect();
            if let Some(user_id) = self
                .lifecycle
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .user_id
                .as_deref()
            {
                values.insert(USER_ID.into(), Value::from(user_id));
            }
            if let Some(result) = self.cache.evaluate(key, &values) {
                return result;
            }
        }
        EvalResult::found("", "unknown", EvalSource::NotFound)
    }

    /// Whether the feature evaluates to the canonical `true` (§10.4).
    pub fn is_on(&self, key: &str) -> bool {
        self.eval_feature(key).value == "true"
    }

    /// Evaluate and decode, falling back to `default` on any failure (§10.4).
    pub fn get_feature_value<T: DeserializeOwned>(&self, key: &str, default: T) -> T {
        self.eval_feature(key)
            .decoded_value()
            .and_then(|value| serde_json::from_value(value).ok())
            .unwrap_or(default)
    }

    /// Refresh outside the polling schedule (§10.6).
    pub async fn check_and_refresh(&self) -> RefreshOutcome {
        let driver = self
            .lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .active
            .as_ref()
            .map(|active| active.refresher.driver());
        match driver {
            Some(driver) => driver.refresh(None, false).await,
            None => RefreshOutcome::Unchanged,
        }
    }

    /// Subscribe to snapshot publications. The returned closure removes the callback.
    pub fn on_refresh(&self, callback: RefreshCallback) -> impl FnOnce() + Send + 'static {
        {
            let mut registered = self
                .callbacks
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if !registered.iter().any(|old| Arc::ptr_eq(old, &callback)) {
                registered.push(callback.clone());
            }
        }
        let executor = self
            .lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .active
            .as_ref()
            .filter(|_| self.cache.get_feature_count() > 0)
            .map(|active| active.executor.clone());
        let callbacks = self.callbacks.clone();
        if let Some(executor) = executor {
            let callbacks = callbacks.clone();
            let callback = callback.clone();
            executor.spawn(async move {
                let subscribed = callbacks
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .iter()
                    .any(|item| Arc::ptr_eq(item, &callback));
                if subscribed {
                    invoke_callback(&callback);
                }
            });
        }
        move || {
            callbacks
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .retain(|item| !Arc::ptr_eq(item, &callback))
        }
    }
}

impl Default for FeatureFlagSDK {
    fn default() -> Self {
        Self::new()
    }
}

/// The process singleton (detailed design §10.6).
pub fn get_feature_flag_sdk() -> Arc<FeatureFlagSDK> {
    static SDK: LazyLock<Arc<FeatureFlagSDK>> = LazyLock::new(|| Arc::new(FeatureFlagSDK::new()));
    SDK.clone()
}

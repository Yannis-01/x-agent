//! Version checks, snapshot publication and optional background polling.

use crate::{FeatureCache, FeatureFlagApiClient, InitError, LOG_TARGET, RefreshOutcome};
use std::sync::PoisonError;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{runtime::Handle, sync::Mutex as AsyncMutex, task::JoinHandle};

/// Polling interval when `RefresherOptions::interval_ms` is `None` (§3.5).
pub const DEFAULT_INTERVAL_MS: u64 = 300_000;
/// Callback run after a successful refresh.
pub type RefreshCallback = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
/// Options for [`ConfigRefresher`] (detailed design §3.4).
pub struct RefresherOptions {
    /// Polling interval in milliseconds; `None` or 0 selects `DEFAULT_INTERVAL_MS`.
    pub interval_ms: Option<u64>,
    /// Callback run after each successful refresh.
    pub on_refresh_success: Option<RefreshCallback>,
}

/// Owned refresh loop for a cache and API client (detailed design §8).
pub struct ConfigRefresher {
    driver: Arc<RefreshDriver>,
    interval: Duration,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl ConfigRefresher {
    /// Bind the refresher to a cache and API client; no task is started yet (§8.7).
    pub fn new(
        cache: Arc<FeatureCache>,
        api: Arc<FeatureFlagApiClient>,
        options: Option<RefresherOptions>,
    ) -> Self {
        let options = options.unwrap_or_default();
        let interval = options
            .interval_ms
            .filter(|interval| *interval > 0)
            .unwrap_or(DEFAULT_INTERVAL_MS);
        Self {
            driver: Arc::new(RefreshDriver::new(cache, api, options.on_refresh_success)),
            interval: Duration::from_millis(interval),
            task: Mutex::default(),
        }
    }

    /// Start one immediate refresh and schedule subsequent refreshes on the current runtime.
    pub fn start(&self) -> Result<(), InitError> {
        let executor = Handle::try_current().map_err(|_| InitError::NoRuntime)?;
        self.start_on(&executor);
        Ok(())
    }

    pub(crate) fn start_on(&self, executor: &Handle) {
        let mut task = self.task.lock().unwrap_or_else(PoisonError::into_inner);
        if task.as_ref().is_some_and(|task| !task.is_finished()) {
            return;
        }
        let driver = self.driver.clone();
        let interval = self.interval.mul_f64(0.9 + rand::random::<f64>() * 0.2);
        *task = Some(executor.spawn(async move {
            loop {
                driver.refresh(None, false).await;
                tokio::time::sleep(interval).await;
            }
        }));
    }

    /// Abort the polling task; pending I/O is dropped at the next await (§8.2).
    pub fn stop(&self) {
        if let Some(task) = self
            .task
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            task.abort();
        }
    }

    /// Compare versions and reload when the server version differs (§8.4).
    pub async fn check_and_refresh(&self) -> RefreshOutcome {
        self.driver.refresh(None, false).await
    }

    pub(crate) fn driver(&self) -> Arc<RefreshDriver> {
        self.driver.clone()
    }
}

impl Drop for ConfigRefresher {
    fn drop(&mut self) {
        self.driver.retire();
        self.stop();
    }
}

pub(crate) struct RefreshDriver {
    cache: Arc<FeatureCache>,
    api: Arc<FeatureFlagApiClient>,
    refresh: AsyncMutex<()>,
    active: Mutex<bool>,
    full_refresh: AtomicBool,
    warned_unavailable: AtomicBool,
    warned_empty: AtomicBool,
    notify: Option<RefreshCallback>,
}

impl RefreshDriver {
    pub(crate) fn new(
        cache: Arc<FeatureCache>,
        api: Arc<FeatureFlagApiClient>,
        notify: Option<RefreshCallback>,
    ) -> Self {
        Self {
            cache,
            api,
            refresh: AsyncMutex::new(()),
            active: Mutex::new(true),
            full_refresh: AtomicBool::new(false),
            warned_unavailable: AtomicBool::new(false),
            warned_empty: AtomicBool::new(false),
            notify,
        }
    }

    pub(crate) fn require_full_refresh(&self) {
        self.full_refresh.store(true, Ordering::Relaxed);
    }

    pub(crate) fn reload_cache(&self) -> bool {
        let Ok(_refresh) = self.refresh.try_lock() else {
            return false;
        };
        self.cache.reload()
    }

    fn retire(&self) {
        *self.active.lock().unwrap_or_else(PoisonError::into_inner) = false;
    }

    pub(crate) async fn refresh(&self, auth_token: Option<&str>, force: bool) -> RefreshOutcome {
        self.refresh_with_guard(auth_token, force, || Some(()))
            .await
    }

    pub(crate) async fn refresh_with_guard<G>(
        &self,
        auth_token: Option<&str>,
        force: bool,
        permit: impl FnOnce() -> Option<G> + Send,
    ) -> RefreshOutcome {
        let Ok(_refresh) = self.refresh.try_lock() else {
            return RefreshOutcome::Unchanged;
        };
        if !*self.active.lock().unwrap_or_else(PoisonError::into_inner) {
            return RefreshOutcome::Unchanged;
        }
        let outcome = match self.fetch_and_publish(auth_token, force, permit).await {
            Ok(()) => RefreshOutcome::Updated,
            Err(outcome) => outcome,
        };
        match outcome {
            RefreshOutcome::Updated => {
                let version = self.cache.get_version();
                let feature_count = self.cache.get_feature_count();
                tracing::debug!(
                    target: LOG_TARGET,
                    version,
                    feature_count,
                    "[FeatureFlagSDK] refreshed, version={version}, featureCount={feature_count}"
                );
                if let Some(callback) = &self.notify {
                    invoke_callback(callback);
                }
            }
            RefreshOutcome::Unavailable
                if !self.warned_unavailable.swap(true, Ordering::Relaxed) =>
            {
                tracing::warn!(
                    target: LOG_TARGET,
                    "[FeatureFlagSDK] refresh failed, using cache: backend unreachable"
                );
            }
            RefreshOutcome::Empty if !self.warned_empty.swap(true, Ordering::Relaxed) => {
                tracing::warn!(
                    target: LOG_TARGET,
                    "[FeatureFlagSDK] refresh skipped: received empty features payload, keeping existing cache"
                );
            }
            _ => {}
        }
        outcome
    }

    async fn fetch_and_publish<G>(
        &self,
        token: Option<&str>,
        force: bool,
        permit: impl FnOnce() -> Option<G> + Send,
    ) -> Result<(), RefreshOutcome> {
        let auth = self.api.authorization(token)?;
        let remote_version = self.api.version(&auth).await?;
        let force = force || self.full_refresh.load(Ordering::Relaxed);
        let local_version = self
            .cache
            .version()
            .filter(|_| self.cache.get_feature_count() > 0);
        if local_version == Some(remote_version) && !force {
            return Err(RefreshOutcome::Unchanged);
        }
        let conditional = if force { None } else { local_version };
        let config = self.api.config(&auth, conditional).await?;
        if config.features.is_empty() {
            return Err(RefreshOutcome::Empty);
        }
        // Retiring an SDK binding fences publication even if a manual refresh is still awaiting HTTP.
        let active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        if !*active {
            return Err(RefreshOutcome::Unchanged);
        }
        let Some(_publication_guard) = permit() else {
            return Err(RefreshOutcome::Unchanged);
        };
        self.cache.publish(config);
        self.full_refresh.store(false, Ordering::Relaxed);
        Ok(())
    }
}

pub(crate) fn invoke_callback(callback: &RefreshCallback) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| callback())).is_err() {
        tracing::warn!(target: LOG_TARGET, "FlagHub refresh callback panicked");
    }
}

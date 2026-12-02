//! Core's feature evaluation and FlagHub integration.

mod process;
mod refresh;
mod state;

pub use codeagent_flaghub_sdk::{LOG_TARGET, RefreshOutcome};
pub use process::{ProcessOptions, config_from_process, process_overrides};
pub(crate) use state::FeatureFlags;

#[cfg(test)]
#[path = "../tests/unit/feature_flags/tests.rs"]
mod tests;

use core_contracts::{
    feature_flags::{FeatureAttributes, FeatureEvaluation},
    identity::AccountIdentity,
};
use serde_json::Value;
use std::{collections::HashMap, future::Future, pin::Pin, sync::Arc, time::Duration};
use tokio::sync::watch;

/// boxed refresh future returned by [`FlagHubSdk::refresh`].
pub type RefreshFuture<'a> = Pin<Box<dyn Future<Output = RefreshOutcome> + Send + 'a>>;

/// The plugin's evaluation and refresh backend.
pub trait FlagHubSdk: Send + Sync + 'static {
    /// evaluate one feature; `None` when the backend has no answer.
    fn evaluate(&self, key: &str, attributes: &FeatureAttributes) -> Option<FeatureEvaluation>;
    /// whether a configuration is loaded, which decides the initial revision.
    fn has_snapshot(&self) -> bool;
    /// Reload a shared disk snapshot on identity change. Return true if evaluation state changes.
    fn reload_cache(&self) -> bool {
        false
    }
    /// run one refresh for the current credentials.
    fn refresh<'a>(
        &'a self,
        auth_token: Option<&'a str>,
        account_changed: bool,
    ) -> RefreshFuture<'a>;

    /// Run a hosted refresh using a receiver marked at the request's starting identity.
    ///
    /// Backends with their own publication step can use the receiver to fence stale responses.
    fn refresh_for_account<'a>(
        &'a self,
        auth_token: Option<&'a str>,
        account_changed: bool,
        _account: Option<&'a watch::Receiver<AccountIdentity>>,
    ) -> RefreshFuture<'a> {
        self.refresh(auth_token, account_changed)
    }
}

#[derive(Clone, Default)]
/// Settings used to initialize Core's feature-flag plugin.
pub struct FeatureFlagsConfig {
    /// evaluation backend; `None` leaves only overrides and defaults.
    pub provider: Option<Arc<dyn FlagHubSdk>>,
    /// process level overrides parsed by the integration layer.
    pub process_overrides: HashMap<String, Value>,
    /// process attributes seeded at startup.
    pub attributes: FeatureAttributes,
    /// Enable periodic polling with this interval. The initial refresh is independent of polling.
    pub refresh_interval: Option<Duration>,
}

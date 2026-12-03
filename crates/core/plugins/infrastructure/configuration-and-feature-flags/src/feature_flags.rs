//! Core's feature evaluation and hosted configuration refresh.

mod attributes;
mod process;
mod refresh;
mod state;

pub use process::config_from_process;
pub(crate) use refresh::run as run_refresh;
pub(crate) use state::FeatureFlags;

use configuration_and_feature_flags_contracts::services::feature_flags::{
    FeatureAttributes, FeatureFlagProvider,
};
use serde_json::Value;
use std::{collections::HashMap, sync::Arc, time::Duration};

/// Structured logging target for feature flag providers.
pub const LOG_TARGET: &str = "codeagent_feature_flags";

#[derive(Clone, Default)]
/// Settings used to initialize Core's feature-flag plugin.
pub struct FeatureFlagsConfig {
    /// Evaluation backend. With no provider, evaluation uses overrides and defaults.
    pub provider: Option<Arc<dyn FeatureFlagProvider>>,
    /// process level overrides parsed by the integration layer.
    pub process_overrides: HashMap<String, Value>,
    /// process attributes seeded at startup.
    pub attributes: FeatureAttributes,
    /// Enable periodic polling with this interval. The initial refresh is independent of polling.
    pub refresh_interval: Option<Duration>,
}

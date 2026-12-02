#![doc = include_str!("../README.md")]

mod api;
pub mod attribute_registry;
pub mod attribute_store;
mod cache;
mod error;
mod evaluator;
mod hash_bucket;
mod model;
mod refresher;
mod sdk;

pub use api::{
    DEFAULT_TIMEOUT_MS, FeatureFlagApiClient, FeatureFlagApiClientOptions, MAX_RESPONSE_BYTES,
};
pub use attribute_registry::{ATTRIBUTE_REGISTRY, AttributeRegistryEntry, get_attribute_key, key};
pub use attribute_store::{
    Collector, Values, clear_all_for_tests, collect_all_attributes, delete_attribute,
    get_attribute, register_attribute_collector, set_attribute, unregister_attribute_collector,
};
pub use cache::{FeatureCache, default_cache_path};
pub use error::InitError;
pub use evaluator::{EvalResult as Evaluation, EvalSource as EvaluationSource};
pub use evaluator::{
    EvalResult, EvalSource, evaluate_feature, match_condition, match_conditions, match_saved_group,
    match_saved_group_targeting, targeting_matches,
};
pub use hash_bucket::{DEFAULT_HASH_VERSION, hash_bucket, hash_bucket as hash};
pub use model::{
    Attributes, ConditionsMatchType, ConfigPayload, EvalContext, ExperimentEntity,
    ExperimentPayload, ExperimentVariation, ExperimentVariationPayload, FeatureDefinition,
    FeatureDefinitionPayload, FeatureFlagCacheData, FeatureRule, MatchType, RuleKind,
    RuleTargetingPayload, SavedGroupCache, SavedGroupEntry, SavedGroupPayload, SavedGroupTargeting,
    SimpleCondition, SimpleConditionPayload, TargetingRuleRef, ValueMatchType, Variation,
};
pub use refresher::{ConfigRefresher, DEFAULT_INTERVAL_MS, RefreshCallback, RefresherOptions};
pub use sdk::{FeatureFlagSDK, SdkInitOptions, get_feature_flag_sdk};

use refresher::RefreshDriver;
use std::{path::PathBuf, sync::Arc};

/// `tracing` target used for every SDK log line (detailed design §10.7).
pub const LOG_TARGET: &str = "codeagent_feature_flags";

/// Result of one refresh attempt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RefreshOutcome {
    /// A new configuration was published.
    Updated,
    /// No publication was needed or the refresh skipped publication.
    Unchanged,
    /// The server could not be reached or returned an unusable body.
    Unavailable,
    /// The server rejected the credentials.
    Unauthorized,
    /// The server returned an empty feature table; the snapshot is kept.
    Empty,
}

/// A client with a host-managed lifecycle and request-scoped attributes.
///
/// Interactive applications can use the process singleton instead. Hosts such as Cordis
/// can run the refresh future as a managed task and cancel it with their own resources.
pub struct Client {
    snapshot: Arc<FeatureCache>,
    driver: Option<RefreshDriver>,
}

impl Client {
    /// Bind a client to a backend and shared cache; the refresh future is host-driven.
    pub fn new(
        base_url: Option<&str>,
        sdk_key: Option<&str>,
        cache_path: Option<PathBuf>,
    ) -> Result<Self, InitError> {
        let api = base_url
            .map(|base_url| {
                FeatureFlagApiClient::new(FeatureFlagApiClientOptions {
                    base_url: base_url.into(),
                    sdk_key: sdk_key.map(str::to_owned),
                    ..Default::default()
                })
            })
            .transpose()?;
        let mut client = Self::offline(cache_path);
        client.driver =
            api.map(|api| RefreshDriver::new(client.snapshot.clone(), Arc::new(api), None));
        Ok(client)
    }

    /// Create a client that only reads the given cache file and never refreshes.
    pub fn offline(cache_path: Option<PathBuf>) -> Self {
        Self {
            snapshot: Arc::new(FeatureCache::with_path(cache_path)),
            driver: None,
        }
    }

    /// Reload the shared disk file; returns true when the evaluation state changed.
    pub fn reload_cache(&self) -> bool {
        match &self.driver {
            Some(driver) => driver.reload_cache(),
            None => self.snapshot.reload(),
        }
    }

    /// Whether a configuration is loaded.
    pub fn has_snapshot(&self) -> bool {
        self.snapshot.get_feature_count() > 0
    }

    /// Evaluate a feature against the supplied attributes; `None` when it is unknown.
    pub fn evaluate(&self, key: &str, attributes: &Attributes) -> Option<EvalResult> {
        self.snapshot.evaluate(key, attributes)
    }

    /// Compare versions first. A new account can see different data at the same version.
    pub async fn refresh(&self, auth_token: Option<&str>, account_changed: bool) -> RefreshOutcome {
        self.refresh_with_guard(auth_token, account_changed, || Some(()))
            .await
    }

    /// Refresh and request permission immediately before publishing to memory and disk.
    ///
    /// The callback runs only after a nonempty configuration has been fetched and is
    /// ready to publish. Returning `None` keeps the current snapshot and reports
    /// [`RefreshOutcome::Unchanged`]. A returned guard is held through publication.
    pub async fn refresh_with_guard<G>(
        &self,
        auth_token: Option<&str>,
        account_changed: bool,
        permit: impl FnOnce() -> Option<G> + Send,
    ) -> RefreshOutcome {
        match &self.driver {
            Some(driver) => {
                driver
                    .refresh_with_guard(auth_token, account_changed, permit)
                    .await
            }
            None => RefreshOutcome::Unchanged,
        }
    }
}

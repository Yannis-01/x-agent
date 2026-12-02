//! Cordis slots for feature evaluation, overrides, and runtime attributes.

pub use core_contracts::feature_flags::*;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::{future::Future, pin::Pin, sync::Arc};
use tokio::sync::watch;

/// Whether a refresh published a replacement snapshot.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RefreshOutcome {
    Updated,
    Retained,
}

/// A refresh performed by the Core generation that hosts the provider.
pub type RefreshFuture<'a> = Pin<Box<dyn Future<Output = RefreshOutcome> + Send + 'a>>;

/// Local evaluation and hosted refresh supplied by a trusted product entry point.
pub trait FeatureFlagProvider: Send + Sync + 'static {
    /// Evaluate the current local snapshot. Return `None` for an unknown flag.
    fn evaluate(&self, key: &str, attributes: &FeatureAttributes) -> Option<FeatureEvaluation>;

    /// Report whether a usable snapshot is already loaded.
    fn has_snapshot(&self) -> bool;

    /// Refresh the snapshot, checking `can_publish` immediately before committing it.
    ///
    /// A denied publication retains the current snapshot in memory and on disk.
    fn refresh<'a>(&'a self, can_publish: &'a (dyn Fn() -> bool + Sync)) -> RefreshFuture<'a>;
}

pub trait FeatureFlagBackend: Send + Sync + 'static {
    /// Return no evaluation once the service generation has retired.
    fn evaluate(&self, key: &str, attributes: &FeatureAttributes) -> Option<FeatureEvaluation>;
    /// Receivers see the current revision as well as subsequent publications.
    fn subscribe(&self) -> watch::Receiver<u64>;
}

pub struct FeatureFlagSdk(Arc<dyn FeatureFlagBackend>);

impl FeatureFlagSdk {
    pub fn new(backend: Arc<dyn FeatureFlagBackend>) -> Self {
        Self(backend)
    }

    pub fn is_on(&self, key: &str) -> bool {
        self.eval_feature(key).is_on()
    }

    pub fn get_feature_value<T: DeserializeOwned>(&self, key: &str, default: T) -> T {
        self.eval_feature(key).into_value_or(default)
    }

    /// Supply request-specific attributes without mutating process-wide values.
    pub fn get_feature_value_with<T: DeserializeOwned>(
        &self,
        key: &str,
        default: T,
        attributes: &FeatureAttributes,
    ) -> T {
        self.eval_feature_with(key, attributes)
            .into_value_or(default)
    }

    pub fn eval_feature(&self, key: &str) -> FeatureEvaluation {
        self.try_eval_feature(key).unwrap_or_default()
    }

    /// Distinguish a retired service from a default result in a live generation.
    pub fn try_eval_feature(&self, key: &str) -> Option<FeatureEvaluation> {
        self.0.evaluate(key, &FeatureAttributes::new())
    }

    pub fn eval_feature_with(
        &self,
        key: &str,
        attributes: &FeatureAttributes,
    ) -> FeatureEvaluation {
        self.0.evaluate(key, attributes).unwrap_or_default()
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.0.subscribe()
    }
}

impl cordis_rs::Service for FeatureFlagSdk {
    const NAME: &'static str = "codeagent.feature-flags";
}

pub trait FeatureRegistryBackend: Send + Sync + 'static {
    fn register_feature(&self, key: &str, default_value: Value);
    fn unregister_feature(&self, key: &str);
}

/// Declare the fallback used by evaluations that omit an explicit default.
pub struct FeatureRegistry(Arc<dyn FeatureRegistryBackend>);

impl FeatureRegistry {
    pub fn new(backend: Arc<dyn FeatureRegistryBackend>) -> Self {
        Self(backend)
    }

    pub fn register_feature(&self, key: &str, default_value: Value) {
        self.0.register_feature(key, default_value);
    }

    pub fn unregister_feature(&self, key: &str) {
        self.0.unregister_feature(key);
    }
}

impl cordis_rs::Service for FeatureRegistry {
    const NAME: &'static str = "codeagent.feature-registry";
}

pub trait OverrideBackend: Send + Sync + 'static {
    fn set(&self, key: &str, value: Value, level: OverrideLevel);
    fn clear(&self, key: &str, level: OverrideLevel);
    fn get_override(&self, key: &str) -> Option<(Value, OverrideLevel)>;
}

pub struct OverrideStore(Arc<dyn OverrideBackend>);

impl OverrideStore {
    pub fn new(backend: Arc<dyn OverrideBackend>) -> Self {
        Self(backend)
    }

    pub fn set(&self, key: &str, value: Value, level: OverrideLevel) {
        self.0.set(key, value, level);
    }

    pub fn clear(&self, key: &str, level: OverrideLevel) {
        self.0.clear(key, level);
    }

    pub fn get_override(&self, key: &str) -> Option<(Value, OverrideLevel)> {
        self.0.get_override(key)
    }
}

impl cordis_rs::Service for OverrideStore {
    const NAME: &'static str = "codeagent.feature-overrides";
}

pub type AttributeCollector = Arc<dyn Fn() -> Option<Value> + Send + Sync>;

pub trait AttributeBackend: Send + Sync + 'static {
    fn set_attribute(&self, key: &str, value: Value);
    fn get_attribute(&self, key: &str) -> Option<Value>;
    fn delete_attribute(&self, key: &str);
    fn register_attribute_collector(&self, key: &str, collector: AttributeCollector);
    fn unregister_attribute_collector(&self, key: &str);
    fn collect_all_attributes(&self) -> FeatureAttributes;
    fn get_attribute_key(&self, name: &str) -> Result<&'static str, UnknownFeatureAttribute>;
}

pub struct AttributeStore(Arc<dyn AttributeBackend>);

impl AttributeStore {
    pub fn new(backend: Arc<dyn AttributeBackend>) -> Self {
        Self(backend)
    }

    pub fn set_attribute(&self, key: &str, value: Value) {
        self.0.set_attribute(key, value);
    }

    pub fn get_attribute(&self, key: &str) -> Option<Value> {
        self.0.get_attribute(key)
    }

    pub fn delete_attribute(&self, key: &str) {
        self.0.delete_attribute(key);
    }

    pub fn register_attribute_collector(
        &self,
        key: &str,
        collect: impl Fn() -> Option<Value> + Send + Sync + 'static,
    ) {
        self.0.register_attribute_collector(key, Arc::new(collect));
    }

    pub fn unregister_attribute_collector(&self, key: &str) {
        self.0.unregister_attribute_collector(key);
    }

    pub fn collect_all_attributes(&self) -> FeatureAttributes {
        self.0.collect_all_attributes()
    }

    pub fn get_attribute_key(&self, name: &str) -> Result<&'static str, UnknownFeatureAttribute> {
        self.0.get_attribute_key(name)
    }
}

impl cordis_rs::Service for AttributeStore {
    const NAME: &'static str = "codeagent.feature-attributes";
}

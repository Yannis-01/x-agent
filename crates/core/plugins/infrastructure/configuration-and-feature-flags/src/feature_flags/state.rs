use super::{FeatureFlagsConfig, FlagHubSdk};
use codeagent_flaghub_sdk::{
    attribute_registry,
    attribute_store::{Collector, Store},
};
use core_contracts::feature_flags::{
    FeatureAttributes, FeatureEvaluation, FeatureSource, OverrideLevel, UnknownFeatureAttribute,
};
use serde_json::Value;
use std::{
    collections::HashMap,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, PoisonError, RwLock},
};
use tokio::sync::watch;

/// Overrides injected by the host, kept per level so precedence is explicit.
#[derive(Default)]
struct OverrideStores {
    session: HashMap<String, Value>,
    process: HashMap<String, Value>,
    remote: HashMap<String, Value>,
}

impl OverrideStores {
    fn at(&self, level: OverrideLevel) -> &HashMap<String, Value> {
        match level {
            OverrideLevel::Session => &self.session,
            OverrideLevel::Process => &self.process,
            OverrideLevel::Remote => &self.remote,
        }
    }

    fn at_mut(&mut self, level: OverrideLevel) -> &mut HashMap<String, Value> {
        match level {
            OverrideLevel::Session => &mut self.session,
            OverrideLevel::Process => &mut self.process,
            OverrideLevel::Remote => &mut self.remote,
        }
    }
}

/// The local snapshot and overrides for one host.
pub struct FeatureFlags {
    overrides: RwLock<OverrideStores>,
    defaults: RwLock<HashMap<String, Value>>,
    attributes: Store,
    provider: Option<Arc<dyn FlagHubSdk>>,
    revision: watch::Receiver<u64>,
}

impl FeatureFlags {
    /// Build the state and return the sender for refresh publications.
    pub fn prepare(config: &FeatureFlagsConfig) -> (Self, watch::Sender<u64>) {
        let cached = config
            .provider
            .as_ref()
            .is_some_and(|sdk| sdk.has_snapshot());
        let (publish, revision) = watch::channel(u64::from(cached));
        let state = Self {
            overrides: RwLock::new(OverrideStores {
                process: config.process_overrides.clone(),
                ..OverrideStores::default()
            }),
            defaults: RwLock::default(),
            attributes: Store::new(config.attributes.clone()),
            provider: config.provider.clone(),
            revision,
        };
        (state, publish)
    }

    /// Evaluate with precedence Session > Process > Remote (Profile) > rules > default.
    pub fn evaluate(
        &self,
        key: &str,
        context: &FeatureAttributes,
        profile_override: impl FnOnce() -> Option<Value>,
    ) -> FeatureEvaluation {
        if let Some((value, level)) = self.get_override(key, profile_override) {
            return FeatureEvaluation::new(value, FeatureSource::Override(level));
        }
        self.provider
            .as_ref()
            .and_then(|sdk| {
                let mut values = self.collect_all_attributes();
                values.extend(
                    context
                        .iter()
                        .map(|(key, value)| (key.clone(), value.clone())),
                );
                sdk.evaluate(key, &values)
            })
            .unwrap_or_else(|| {
                let value = self
                    .defaults
                    .read()
                    .unwrap_or_else(PoisonError::into_inner)
                    .get(key)
                    .cloned()
                    .unwrap_or_default();
                FeatureEvaluation::new(value, FeatureSource::Default)
            })
    }

    /// Register the fallback value returned when no rule answers.
    pub fn register_feature(&self, key: &str, default_value: Value) {
        self.defaults
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key.into(), default_value);
    }

    /// Remove the registered fallback.
    pub fn unregister_feature(&self, key: &str) {
        self.defaults
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(key);
    }

    /// Observe FlagHub snapshot publications, including any snapshot already loaded.
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        let mut revision = self.revision.clone();
        if *revision.borrow_and_update() > 0 {
            revision.mark_changed();
        }
        revision
    }

    /// Inject an override at one level.
    pub fn set_override(&self, key: &str, value: Value, level: OverrideLevel) {
        self.overrides
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .at_mut(level)
            .insert(key.into(), value);
    }

    /// Remove the override at one level.
    pub fn clear_override(&self, key: &str, level: OverrideLevel) {
        self.overrides
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .at_mut(level)
            .remove(key);
    }

    /// Read the effective override, including the Profile mapping supplied by the caller.
    pub fn get_override(
        &self,
        key: &str,
        profile_override: impl FnOnce() -> Option<Value>,
    ) -> Option<(Value, OverrideLevel)> {
        let levels = [
            OverrideLevel::Session,
            OverrideLevel::Process,
            OverrideLevel::Remote,
        ];
        let injected = {
            let stores = self
                .overrides
                .read()
                .unwrap_or_else(PoisonError::into_inner);
            levels.into_iter().find_map(|level| {
                stores
                    .at(level)
                    .get(key)
                    .map(|value| (value.clone(), level))
            })
        };
        injected.or_else(|| profile_override().map(|value| (value, OverrideLevel::Remote)))
    }

    /// Set a process attribute.
    pub fn set_attribute(&self, key: &str, value: Value) {
        self.attributes.set(key, value);
    }

    /// Read a process attribute without running collectors.
    pub fn get_attribute(&self, key: &str) -> Option<Value> {
        self.attributes.get(key)
    }

    /// Remove a process attribute.
    pub fn delete_attribute(&self, key: &str) {
        self.attributes.delete(key);
    }

    /// Register a collector refreshed before FlagHub rules are evaluated.
    pub fn register_attribute_collector(&self, key: &str, collector: Collector) {
        // A native collector that unwinds should keep its last sample, just like a missing sample.
        self.attributes.register(
            key,
            Arc::new(move || {
                catch_unwind(AssertUnwindSafe(collector.as_ref()))
                    .ok()
                    .flatten()
            }),
        );
    }

    /// Remove a collector; the last collected value stays until deleted.
    pub fn unregister_attribute_collector(&self, key: &str) {
        self.attributes.unregister(key);
    }

    /// Refresh collectors and return the current process attributes.
    pub fn collect_all_attributes(&self) -> FeatureAttributes {
        self.attributes.collect()
    }

    /// Resolve a registered attribute name, or report it as unknown.
    pub fn get_attribute_key(name: &str) -> Result<&'static str, UnknownFeatureAttribute> {
        attribute_registry::key(name).ok_or_else(|| UnknownFeatureAttribute(name.into()))
    }
}

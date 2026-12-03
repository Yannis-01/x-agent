use configuration_and_feature_flags_contracts::services::feature_flags::{
    AttributeCollector, FeatureAttributes,
};
use serde_json::Value;
use std::{
    collections::HashMap,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, PoisonError, RwLock},
};

#[cfg(test)]
#[path = "../../tests/unit/feature_flags/attributes.rs"]
mod tests;

pub(super) const PLATFORM_ARCH: &str = "platform_arch";
pub(super) const PACKAGE_TYPE: &str = "package_type";
pub(super) const CLI_VERSION: &str = "cli_version";
pub(super) const ENTRY_POINT: &str = "entry_point";
pub(super) const W3_ACCOUNT: &str = "w3Account";
pub(super) const DEPARTMENT: &str = "department";
pub(super) const OS_VERSION: &str = "os_version";
pub(super) const CLIENT_TYPE: &str = "client_type";

const ATTRIBUTE_KEYS: &[&str] = &[
    PLATFORM_ARCH,
    PACKAGE_TYPE,
    CLI_VERSION,
    ENTRY_POINT,
    W3_ACCOUNT,
    DEPARTMENT,
    OS_VERSION,
    "userId",
    "session_id",
    CLIENT_TYPE,
    "model_id",
];

pub(super) fn key(name: &str) -> Option<&'static str> {
    ATTRIBUTE_KEYS.iter().copied().find(|&key| key == name)
}

/// One value table for both explicit attributes and the latest collector samples.
pub(super) struct Attributes(RwLock<AttributeState>);

struct AttributeState {
    values: FeatureAttributes,
    collectors: HashMap<String, RegisteredCollector>,
    last_sample: u64,
}

struct RegisteredCollector {
    callback: AttributeCollector,
    updated_at: u64,
}

impl AttributeState {
    fn discard_pending_samples(&mut self, key: &str) {
        if let Some(collector) = self.collectors.get_mut(key) {
            collector.updated_at = self.last_sample;
        }
    }
}

impl Attributes {
    pub(super) fn new(values: FeatureAttributes) -> Self {
        Self(RwLock::new(AttributeState {
            values,
            collectors: HashMap::new(),
            last_sample: 0,
        }))
    }

    #[cfg(test)]
    fn get(&self, key: &str) -> Option<Value> {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .values
            .get(key)
            .cloned()
    }

    pub(super) fn set(&self, key: &str, value: Value) {
        let mut state = self.0.write().unwrap_or_else(PoisonError::into_inner);
        state.discard_pending_samples(key);
        state.values.insert(key.into(), value);
    }

    pub(super) fn delete(&self, key: &str) {
        let mut state = self.0.write().unwrap_or_else(PoisonError::into_inner);
        state.discard_pending_samples(key);
        state.values.remove(key);
    }

    pub(super) fn register(&self, key: &str, callback: AttributeCollector) {
        let previous = {
            let mut state = self.0.write().unwrap_or_else(PoisonError::into_inner);
            let updated_at = state.last_sample;
            state.collectors.insert(
                key.into(),
                RegisteredCollector {
                    callback,
                    updated_at,
                },
            )
        };
        drop(previous);
    }

    pub(super) fn unregister(&self, key: &str) {
        let previous = self
            .0
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .collectors
            .remove(key);
        drop(previous);
    }

    pub(super) fn collect(&self) -> FeatureAttributes {
        let (sample, collectors) = {
            let mut state = self.0.write().unwrap_or_else(PoisonError::into_inner);
            if state.collectors.is_empty() {
                return state.values.clone();
            }
            // Order collection rounds before any callback can block or reenter.
            state.last_sample = state.last_sample.saturating_add(1);
            let collectors: Vec<_> = state
                .collectors
                .iter()
                .map(|(key, collector)| (key.clone(), collector.callback.clone()))
                .collect();
            (state.last_sample, collectors)
        };
        // Run callbacks unlocked and keep their owners alive until after writeback.
        let samples: Vec<_> = collectors
            .iter()
            .filter_map(|(key, collector)| {
                let value = catch_unwind(AssertUnwindSafe(collector.as_ref()))
                    .ok()
                    .flatten()?;
                Some((key, collector, value))
            })
            .collect();
        let mut state = self.0.write().unwrap_or_else(PoisonError::into_inner);
        for (key, collector, value) in samples {
            if let Some(registered) = state.collectors.get_mut(key)
                && sample > registered.updated_at
                && Arc::ptr_eq(&registered.callback, collector)
            {
                registered.updated_at = sample;
                state.values.insert(key.clone(), value);
            }
        }
        state.values.clone()
    }
}

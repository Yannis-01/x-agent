use core_services::base::feature_flags::{AttributeCollector, FeatureAttributes};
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
    collectors: HashMap<String, AttributeCollector>,
}

impl Attributes {
    pub(super) fn new(values: FeatureAttributes) -> Self {
        Self(RwLock::new(AttributeState {
            values,
            collectors: HashMap::new(),
        }))
    }

    pub(super) fn get(&self, key: &str) -> Option<Value> {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .values
            .get(key)
            .cloned()
    }

    pub(super) fn set(&self, key: &str, value: Value) {
        self.0
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .values
            .insert(key.into(), value);
    }

    pub(super) fn delete(&self, key: &str) {
        self.0
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .values
            .remove(key);
    }

    pub(super) fn register(&self, key: &str, collector: AttributeCollector) {
        self.0
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .collectors
            .insert(key.into(), collector);
    }

    pub(super) fn unregister(&self, key: &str) {
        self.0
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .collectors
            .remove(key);
    }

    pub(super) fn collect(&self) -> FeatureAttributes {
        let collectors = {
            let state = self.0.read().unwrap_or_else(PoisonError::into_inner);
            if state.collectors.is_empty() {
                return state.values.clone();
            }
            state.collectors.clone()
        };
        // A collector may read or change the table. Run it without either lock.
        let samples: Vec<_> = collectors
            .into_iter()
            .filter_map(|(key, collector)| {
                let value = catch_unwind(AssertUnwindSafe(collector.as_ref()))
                    .ok()
                    .flatten()?;
                Some((key, collector, value))
            })
            .collect();
        let mut state = self.0.write().unwrap_or_else(PoisonError::into_inner);
        for (key, collector, value) in samples {
            if state
                .collectors
                .get(&key)
                .is_some_and(|registered| Arc::ptr_eq(registered, &collector))
            {
                state.values.insert(key, value);
            }
        }
        state.values.clone()
    }
}

//! One value table per process for setter-held attributes and refreshed collectors (§9.1).

use serde_json::Value;
use std::sync::PoisonError;
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, RwLock},
};

/// Attribute values keyed by attribute name.
pub type Values = HashMap<String, Value>;
/// Function that refreshes one attribute; `None` keeps the previous value (§9.2).
pub type Collector = Arc<dyn Fn() -> Option<Value> + Send + Sync>;

/// One value table with its registered collectors.
#[derive(Default)]
pub struct Store(RwLock<State>);

#[derive(Default)]
struct State {
    values: Values,
    collectors: HashMap<String, Collector>,
}

impl Store {
    /// Create a store seeded with setter-held values and no collectors.
    pub fn new(values: Values) -> Self {
        Self(RwLock::new(State {
            values,
            collectors: HashMap::new(),
        }))
    }

    /// Read a value without running collectors.
    pub fn get(&self, key: &str) -> Option<Value> {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .values
            .get(key)
            .cloned()
    }

    /// Set a value; it survives until deleted or replaced.
    pub fn set(&self, key: &str, value: Value) {
        self.0
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .values
            .insert(key.into(), value);
    }

    /// Insert or remove the specified values in one write. Collectors are unchanged.
    ///
    /// A `Some` value replaces the existing value for that key. `None` removes it.
    pub fn update_values(&self, values: impl IntoIterator<Item = (&'static str, Option<Value>)>) {
        // Finish consuming the caller's iterator before acquiring the lock.
        let values: Vec<_> = values.into_iter().collect();
        let mut state = self.0.write().unwrap_or_else(PoisonError::into_inner);
        for (key, value) in values {
            if let Some(value) = value {
                state.values.insert(key.into(), value);
            } else {
                state.values.remove(key);
            }
        }
    }

    /// Remove a value. The collector for the key, if any, is kept.
    pub fn delete(&self, key: &str) {
        self.0
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .values
            .remove(key);
    }

    /// Register or replace the collector for a key.
    pub fn register(&self, key: &str, collector: Collector) {
        self.0
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .collectors
            .insert(key.into(), collector);
    }

    /// Remove the collector for a key.
    pub fn unregister(&self, key: &str) {
        self.0
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .collectors
            .remove(key);
    }

    /// Refresh every collector. A collector returning `None` keeps the previous value (§9.2).
    pub fn collect(&self) -> Values {
        let collectors = {
            let state = self.0.read().unwrap_or_else(PoisonError::into_inner);
            if state.collectors.is_empty() {
                return state.values.clone();
            }
            state.collectors.clone()
        };
        let updated: Vec<_> = collectors
            .into_iter()
            .filter_map(|(key, collector)| Some((key, collector.clone(), collector()?)))
            .collect();
        let mut state = self.0.write().unwrap_or_else(PoisonError::into_inner);
        for (key, collector, value) in updated {
            if state
                .collectors
                .get(&key)
                .is_some_and(|current| Arc::ptr_eq(current, &collector))
            {
                state.values.insert(key, value);
            }
        }
        state.values.clone()
    }
}

pub(crate) fn process_store() -> Arc<Store> {
    static ATTRIBUTES: LazyLock<Arc<Store>> = LazyLock::new(Arc::default);
    ATTRIBUTES.clone()
}

/// Set a value in the process-wide store (detailed design §9.6).
pub fn set_attribute(key: &str, value: Value) {
    process_store().set(key, value);
}

/// Read a value from the process-wide store without running collectors (detailed design §9.6).
pub fn get_attribute(key: &str) -> Option<Value> {
    process_store().get(key)
}

/// Remove a value from the process-wide store (detailed design §9.6).
pub fn delete_attribute(key: &str) {
    process_store().delete(key);
}

/// Register a collector in the process-wide store (detailed design §9.6).
pub fn register_attribute_collector(
    key: &str,
    collector: Box<dyn Fn() -> Option<Value> + Send + Sync>,
) {
    process_store().register(key, Arc::from(collector));
}

/// Remove a collector from the process-wide store (detailed design §9.6).
pub fn unregister_attribute_collector(key: &str) {
    process_store().unregister(key);
}

/// Refresh every collector and return the process-wide values (detailed design §9.6).
pub fn collect_all_attributes() -> Values {
    process_store().collect()
}

#[doc(hidden)]
pub fn clear_all_for_tests() {
    *process_store()
        .0
        .write()
        .unwrap_or_else(PoisonError::into_inner) = State::default();
}

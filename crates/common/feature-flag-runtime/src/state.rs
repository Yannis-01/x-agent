use crate::{FeatureFlagsConfig, FlagHubSdk, refresh};
use codeagent_flaghub_sdk::{
    attribute_registry::{self, DEPARTMENT, USER_ID, W3_ACCOUNT},
    attribute_store::{Collector, Store},
};
use core_contracts::{
    feature_flags::{
        FeatureAttributes, FeatureEvaluation, FeatureSource, OverrideLevel, UnknownFeatureAttribute,
    },
    identity::AccountIdentity,
};
use serde_json::Value;
use std::{
    collections::HashMap,
    future::Future,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, Mutex, PoisonError, RwLock},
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

/// The local snapshot and overrides for one host. Its owner decides how to run and cancel refresh.
pub struct FeatureFlags {
    overrides: RwLock<OverrideStores>,
    defaults: RwLock<HashMap<String, Value>>,
    attributes: Store,
    provider: Option<Arc<dyn FlagHubSdk>>,
    account: Option<Mutex<watch::Receiver<AccountIdentity>>>,
    revision: watch::Receiver<u64>,
}

impl FeatureFlags {
    /// Build the state and its refresh future; the owner spawns and cancels the future.
    pub fn prepare(
        config: &FeatureFlagsConfig,
        mut account: Option<watch::Receiver<AccountIdentity>>,
    ) -> (
        Self,
        Option<impl Future<Output = ()> + Send + 'static + use<>>,
    ) {
        let cached = config
            .provider
            .as_ref()
            .is_some_and(|sdk| sdk.has_snapshot());
        let (publish, revision) = watch::channel(u64::from(cached));
        let interval = config
            .refresh_interval
            .filter(|interval| !interval.is_zero());
        let attributes = Store::new(config.attributes.clone());
        let initial_account = account.as_mut().map(|source| {
            let current = source.borrow_and_update();
            attributes.update_values(account_values(&current, true));
            current.clone()
        });
        let refresh = config
            .provider
            .clone()
            .map(|sdk| refresh::run(sdk, account.clone(), initial_account, interval, publish));
        let state = Self {
            overrides: RwLock::new(OverrideStores {
                process: config.process_overrides.clone(),
                ..OverrideStores::default()
            }),
            defaults: RwLock::default(),
            attributes,
            provider: config.provider.clone(),
            account: account.map(Mutex::new),
            revision,
        };
        (state, refresh)
    }

    ///     /// evaluate with precedence Session > Process > Remote(profile) > rules > default.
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

    ///     /// register the fallback value returned when no rule answers.
    pub fn register_feature(&self, key: &str, default_value: Value) {
        self.defaults
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key.into(), default_value);
    }

    ///     /// drop the registered fallback.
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

    ///     /// inject an override at one level.
    pub fn set_override(&self, key: &str, value: Value, level: OverrideLevel) {
        self.overrides
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .at_mut(level)
            .insert(key.into(), value);
    }

    ///     /// remove the override at one level.
    pub fn clear_override(&self, key: &str, level: OverrideLevel) {
        self.overrides
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .at_mut(level)
            .remove(key);
    }

    ///     /// the effective injected override, including the profile mapping supplied by the caller.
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
        self.sync_account_attributes();
        self.attributes.set(key, value);
    }

    /// Read a process attribute without running collectors.
    pub fn get_attribute(&self, key: &str) -> Option<Value> {
        self.sync_account_attributes();
        self.attributes.get(key)
    }

    /// Remove a process attribute.
    pub fn delete_attribute(&self, key: &str) {
        self.sync_account_attributes();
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
        self.sync_account_attributes();
        self.attributes.collect()
    }

    /// Resolve a registered attribute name, or report it as unknown.
    pub fn get_attribute_key(name: &str) -> Result<&'static str, UnknownFeatureAttribute> {
        attribute_registry::key(name).ok_or_else(|| UnknownFeatureAttribute(name.into()))
    }

    fn sync_account_attributes(&self) {
        let Some(account) = &self.account else {
            return;
        };
        // One caller takes each watch revision and writes the entire identity before releasing it.
        let mut source = account.lock().unwrap_or_else(PoisonError::into_inner);
        let current = source.borrow_and_update();
        if current.has_changed() {
            self.attributes
                .update_values(account_values(&current, false));
        }
    }
}

fn account_values(account: &AccountIdentity, initial: bool) -> [(&'static str, Option<Value>); 3] {
    let account_id = account.account_id.as_str();
    let user_id = (!account_id.is_empty()).then(|| Value::from(account_id));
    let include_profile = initial || user_id.is_some() || !account.department_path.is_empty();
    let department = include_profile.then(|| {
        let mut path = account.department_path.clone();
        if !path.is_empty() && !path.ends_with('/') {
            path.push('/');
        }
        Value::from(path)
    });
    [
        (W3_ACCOUNT, include_profile.then(|| Value::from(account_id))),
        (USER_ID, user_id),
        (DEPARTMENT, department),
    ]
}

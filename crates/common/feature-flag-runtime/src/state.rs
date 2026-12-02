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

/// The local snapshot and overrides for one host. Its owner decides how to run and cancel refresh.
pub struct FeatureFlags {
    overrides: RwLock<OverrideStores>,
    defaults: RwLock<HashMap<String, Value>>,
    attributes: Store,
    provider: Option<Arc<dyn FlagHubSdk>>,
    account: Option<watch::Receiver<AccountIdentity>>,
    revision: watch::Receiver<u64>,
}

impl FeatureFlags {
    ///     /// build the state and its refresh future; the owner spawns and cancels the future.
    pub fn prepare(
        config: &FeatureFlagsConfig,
        account: Option<watch::Receiver<AccountIdentity>>,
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
        let refresh = config.provider.clone().map(|sdk| {
            let initial_account = account.as_ref().map(|source| source.borrow().clone());
            refresh::run(sdk, account.clone(), initial_account, interval, publish)
        });
        let state = Self {
            overrides: RwLock::new(OverrideStores {
                process: config.process_overrides.clone(),
                ..OverrideStores::default()
            }),
            defaults: RwLock::default(),
            attributes: Store::new(config.attributes.clone()),
            provider: config.provider.clone(),
            account,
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

    ///     /// observe evaluation state changes; the first observation sees the current revision.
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

    ///     /// set a process attribute.
    pub fn set_attribute(&self, key: &str, value: Value) {
        self.attributes.set(key, value);
    }

    ///     /// read an attribute; account identity attributes take precedence.
    pub fn get_attribute(&self, key: &str) -> Option<Value> {
        self.account
            .as_ref()
            .and_then(|source| {
                account_values(&source.borrow())
                    .into_iter()
                    .find_map(|(name, value)| (key == name).then_some(value))
            })
            .or_else(|| self.attributes.get(key))
    }

    /// Remove a process attribute.
    pub fn delete_attribute(&self, key: &str) {
        self.attributes.delete(key);
    }

    /// Register a collector refreshed before every evaluation.
    pub fn register_attribute_collector(&self, key: &str, collector: Collector) {
        self.attributes.register(key, collector);
    }

    /// Remove a collector; the last collected value stays until deleted.
    pub fn unregister_attribute_collector(&self, key: &str) {
        self.attributes.unregister(key);
    }

    /// Collect process attributes overlaid with the account identity attributes.
    pub fn collect_all_attributes(&self) -> FeatureAttributes {
        let mut values = self.attributes.collect();
        if let Some(source) = &self.account {
            for (key, value) in account_values(&source.borrow()) {
                values.insert(key.into(), value);
            }
        }
        values
    }

    /// Resolve a registered attribute name, or report it as unknown.
    pub fn get_attribute_key(name: &str) -> Result<&'static str, UnknownFeatureAttribute> {
        attribute_registry::key(name).ok_or_else(|| UnknownFeatureAttribute(name.into()))
    }
}

fn account_values(account: &AccountIdentity) -> [(&'static str, Value); 3] {
    let department = &account.department_path;
    let department = if department.is_empty() || department.ends_with('/') {
        Value::from(department.as_str())
    } else {
        Value::from(format!("{department}/"))
    };
    [
        (W3_ACCOUNT, Value::from(account.account_id.as_str())),
        (USER_ID, Value::from(account.account_id.as_str())),
        (DEPARTMENT, department),
    ]
}

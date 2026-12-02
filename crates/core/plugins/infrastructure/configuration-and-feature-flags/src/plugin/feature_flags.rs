//! Cordis publication and generation-owned FlagHub refresh.

use crate::feature_flags::FeatureFlagsConfig;
use codeagent_feature_flag_runtime::FeatureFlags;
use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
};
use core_services::base::{
    AccountIdentityService, ProfileService,
    feature_flags::{
        AttributeBackend, AttributeCollector, AttributeStore, FeatureAttributes, FeatureEvaluation,
        FeatureFlagBackend, FeatureFlagSdk, FeatureRegistry, FeatureRegistryBackend,
        OverrideBackend, OverrideLevel, OverrideStore, UnknownFeatureAttribute,
    },
};
use serde_json::Value;
use std::{convert::Infallible, sync::Arc};
use tokio::sync::watch;

#[derive(Default)]
pub struct FeatureFlagsPlugin;

impl Plugin for FeatureFlagsPlugin {
    type Config = FeatureFlagsConfig;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        FeatureFlagSdk::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .optional::<AccountIdentityService>()
            .optional::<ProfileService>()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let account = ctx
            .service_snapshot::<AccountIdentityService>()
            .ok()
            .map(|source| source.subscribe());
        let (flags, refresh) = FeatureFlags::prepare(config, account);
        let runtime = Arc::new(FeatureRuntime {
            cancellation: ctx.cancellation(),
            flags,
            profile: ctx.service_snapshot::<ProfileService>().ok(),
        });

        ctx.provide(Arc::new(FeatureFlagSdk::new(runtime.clone())))?;
        ctx.provide(Arc::new(OverrideStore::new(runtime.clone())))?;
        ctx.provide(Arc::new(AttributeStore::new(runtime.clone())))?;
        ctx.provide(Arc::new(FeatureRegistry::new(runtime)))?;
        if let Some(refresh) = refresh {
            ctx.spawn_task(refresh)?;
        }
        Ok(())
    }
}

struct FeatureRuntime {
    cancellation: GenerationCancellation,
    flags: FeatureFlags,
    profile: Option<Arc<ProfileService>>,
}

impl FeatureRuntime {
    fn active(&self) -> bool {
        !self.cancellation.is_cancelled()
    }

    fn profile_override(&self, key: &str) -> Option<Value> {
        let profile = self.profile.as_ref()?.current()?;
        profile
            .profile
            .feature_flags
            .get(key)
            .copied()
            .map(Value::from)
    }
}

impl FeatureFlagBackend for FeatureRuntime {
    fn is_active(&self) -> bool {
        self.active()
    }

    fn evaluate(&self, key: &str, context: &FeatureAttributes) -> FeatureEvaluation {
        if !self.active() {
            return FeatureEvaluation::default();
        }
        let result = self
            .flags
            .evaluate(key, context, || self.profile_override(key));
        if self.active() {
            result
        } else {
            FeatureEvaluation::default()
        }
    }

    fn subscribe(&self) -> watch::Receiver<u64> {
        let mut revision = self.flags.subscribe();
        if !self.active() {
            revision.mark_unchanged();
        }
        revision
    }
}

impl FeatureRegistryBackend for FeatureRuntime {
    fn register_feature(&self, key: &str, default_value: Value) {
        if self.active() {
            self.flags.register_feature(key, default_value);
        }
    }

    fn unregister_feature(&self, key: &str) {
        if self.active() {
            self.flags.unregister_feature(key);
        }
    }
}

impl OverrideBackend for FeatureRuntime {
    fn set(&self, key: &str, value: Value, level: OverrideLevel) {
        if self.active() {
            self.flags.set_override(key, value, level);
        }
    }

    fn clear(&self, key: &str, level: OverrideLevel) {
        if self.active() {
            self.flags.clear_override(key, level);
        }
    }

    fn get_override(&self, key: &str) -> Option<(Value, OverrideLevel)> {
        self.active()
            .then(|| self.flags.get_override(key, || self.profile_override(key)))
            .flatten()
    }
}

impl AttributeBackend for FeatureRuntime {
    fn set_attribute(&self, key: &str, value: Value) {
        if self.active() {
            self.flags.set_attribute(key, value);
        }
    }

    fn get_attribute(&self, key: &str) -> Option<Value> {
        self.active()
            .then(|| self.flags.get_attribute(key))
            .flatten()
    }

    fn delete_attribute(&self, key: &str) {
        if self.active() {
            self.flags.delete_attribute(key);
        }
    }

    fn register_attribute_collector(&self, key: &str, collector: AttributeCollector) {
        if self.active() {
            self.flags.register_attribute_collector(key, collector);
        }
    }

    fn unregister_attribute_collector(&self, key: &str) {
        if self.active() {
            self.flags.unregister_attribute_collector(key);
        }
    }

    fn collect_all_attributes(&self) -> FeatureAttributes {
        if self.active() {
            self.flags.collect_all_attributes()
        } else {
            FeatureAttributes::new()
        }
    }

    fn get_attribute_key(&self, name: &str) -> Result<&'static str, UnknownFeatureAttribute> {
        FeatureFlags::get_attribute_key(name)
    }
}

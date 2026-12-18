//! 发布与配置写入方共享的 Profile 快照源。

use crate::{ConfigSnapshot, PublishedProfile, PublishedRateLimits};
use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
};
use std::{convert::Infallible, sync::Arc};

pub use configuration_and_feature_flags_contracts::services::ProfileService;

struct ManagedProfile {
    publication: PublishedProfile,
    cancellation: GenerationCancellation,
}

impl ManagedProfile {
    pub fn is_active(&self) -> bool {
        !self.cancellation.is_cancelled()
    }

    /// 读取当前共享快照。已经取得的快照继续供在途 Turn 使用。
    pub fn current(&self) -> Option<Arc<ConfigSnapshot>> {
        if !self.is_active() {
            return None;
        }
        let snapshot = self.publication.current();
        self.is_active().then_some(snapshot)
    }

    /// 限流器读取原发布通道中的变更历史，写入权仍归持久化提交方。
    pub fn rate_limits_since(&self, revision: u64) -> Option<PublishedRateLimits> {
        if !self.is_active() {
            return None;
        }
        let rates = self.publication.rate_limits_since(revision);
        self.is_active().then_some(rates)
    }
}

impl configuration_and_feature_flags_contracts::services::ProfileBackend for ManagedProfile {
    fn source_id(&self) -> configuration_and_feature_flags_contracts::services::ProfileSourceId {
        configuration_and_feature_flags_contracts::services::ProfileView::from(&self.publication)
            .source_id()
    }
    fn is_active(&self) -> bool {
        ManagedProfile::is_active(self)
    }
    fn current(&self) -> Option<Arc<ConfigSnapshot>> {
        ManagedProfile::current(self)
    }
    fn rate_limits_since(&self, revision: u64) -> Option<PublishedRateLimits> {
        ManagedProfile::rate_limits_since(self, revision)
    }
}

#[derive(Default)]
pub struct ProfilePlugin;

impl ProfilePlugin {
    pub const fn new() -> Self {
        Self
    }
}

impl Plugin for ProfilePlugin {
    type Config = PublishedProfile;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        ProfileService::NAME
    }

    fn prepare(&self, publication: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(publication)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        publication: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        ctx.provide(Arc::new(ProfileService::new(ManagedProfile {
            publication: publication.clone(),
            cancellation: ctx.cancellation(),
        })))?;
        Ok(())
    }
}

mod factory;
mod feature_flags;
mod public_events;
mod remote_settings;
mod settings;
mod config_envelope;
pub use factory::{Activation, Factory};
pub use feature_flags::FeatureFlagsPlugin;
pub use settings::{ModelProviderSettings, SettingsPlugin, UserGlobalSettings};

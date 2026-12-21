//! Cordis adapter for memory-rules.

use std::{convert::Infallible, io, sync::Arc};

use configuration_and_feature_flags_contracts::services::SettingsProvider;
use configuration_and_feature_flags_contracts::settings::LayerStatus;
use context_management_contracts::memory::MemoryRulesService;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service};
use fs_contracts::services::FileSystemService;

use crate::memory_rules::{MemoryRules, MemoryRulesConfig};

/// Cordis component publishing rule memory.
pub struct MemoryRulesPlugin;

impl Plugin for MemoryRulesPlugin {
    type Config = MemoryRulesConfig;
    type Input = MemoryRulesConfig;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        MemoryRulesService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<FileSystemService>()
            .optional::<SettingsProvider>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let _fs = context
            .service_snapshot::<FileSystemService>()
            .map_err(io::Error::other)?;
        let mut resolved = config.clone();
        if resolved.user_settings_enabled
            && let Ok(provider) = context.service_snapshot::<SettingsProvider>()
        {
            resolved.user_settings_enabled = match provider.read_user().await {
                Ok(layer) => layer.status != LayerStatus::Disabled,
                Err(_) => true,
            };
        }
        let rules = MemoryRules::new(resolved);
        context
            .provide(Arc::new(MemoryRulesService::new(Box::new(rules))))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

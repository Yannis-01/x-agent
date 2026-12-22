//! Cordis adapter for memory-global.

use std::{convert::Infallible, io, sync::Arc};

use configuration_and_feature_flags_contracts::services::SettingsProvider;
use context_management_contracts::context::context_prompt::PromptSection;
use context_management_contracts::context::service::ContextPromptService;
use context_management_contracts::memory::MemoryGlobalService;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service};
use fs_contracts::services::FileSystemService;
use tracing::warn;

use crate::memory_global::{
    AGENTS_MD_SECTION_NAME, AGENTS_MD_SECTION_PRIORITY, MemoryGlobal, MemoryGlobalConfig,
    settings::read_user_settings,
};

/// Cordis component publishing global memory.
pub struct MemoryGlobalPlugin;

impl Plugin for MemoryGlobalPlugin {
    type Config = MemoryGlobalConfig;
    type Input = MemoryGlobalConfig;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        MemoryGlobalService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<FileSystemService>()
            .optional::<ContextPromptService>()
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
            resolved.user_settings_enabled = read_user_settings(&provider).await;
        }
        let global = Arc::new(MemoryGlobal::new(resolved));
        if let Ok(prompt) = context.service_snapshot::<ContextPromptService>() {
            let render_global = Arc::clone(&global);
            let section = PromptSection::from_fn(
                AGENTS_MD_SECTION_NAME,
                AGENTS_MD_SECTION_PRIORITY,
                true,
                move |_opts| {
                    let render_global = Arc::clone(&render_global);
                    Box::pin(async move { render_global.build_agents_md_section(None) })
                },
            );
            match prompt.api.register_section(section) {
                Ok(handle) => {
                    context
                        .defer("memory-global agents_md section", move || async move {
                            if let Err(error) = prompt.api.unregister_section(handle) {
                                agent_telemetry::event!(
                                    Warn,
                                    "memory_global_section_unregister_failed",
                                );
                                warn!(error = ?error, "memory_global_section_unregister_failed");
                            }
                            Ok::<_, Infallible>(())
                        })
                        .map_err(io::Error::other)?;
                }
                Err(error) => {
                    agent_telemetry::event!(Warn, "memory_global_section_register_failed");
                    warn!(error = ?error, "memory_global_section_register_failed");
                }
            }
        }
        context
            .provide(Arc::new(MemoryGlobalService::new(Box::new(
                (*global).clone(),
            ))))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

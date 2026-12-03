//! Cordis adapter for the file-backed skill catalogue.

use crate::{SkillCatalog, SkillConfig};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service};
use skill_command_contracts::ExtensionError;
use std::{convert::Infallible, sync::Arc, time::Duration};

/// How often the slash-command synchroniser re-reads the catalogue.
const SLASH_SYNC_INTERVAL: Duration = Duration::from_secs(1);

pub struct SkillPlugin;

impl Plugin for SkillPlugin {
    type Config = SkillConfig;
    type Input = SkillConfig;
    type PrepareError = Infallible;
    type ApplyError = ExtensionError;

    fn name(&self) -> &str {
        skill_command_contracts::SkillCatalogService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        // The slash-command registry is optional: when it is mounted this
        // plugin contributes `/<skillname>` commands; when it is not, the
        // catalogue still works and nothing is blocked.
        InjectSpec::none().optional::<skill_command_contracts::SlashCommandRegistryService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let catalog = Arc::new(skill_command_contracts::SkillCatalogService::new(
            SkillCatalog::load(config)?,
        ));
        context
            .provide(catalog.clone())
            .map_err(|error| ExtensionError::Unavailable(error.to_string()))?;

        // Contribute `/<skillname>` only when the registry is already
        // published. The poll task owns the synchroniser and therefore every
        // registration handle: disposing the plugin cancels the task, which
        // drops the handles and unregisters all of this plugin's commands.
        if let Ok(registry) =
            context.service_snapshot::<skill_command_contracts::SlashCommandRegistryService>()
        {
            let sync = Arc::new(crate::slash::SkillSlashSync::new());
            sync.sync(&registry, &catalog);
            let cancellation = context.cancellation();
            context
                .spawn_task(async move {
                    loop {
                        tokio::select! {
                            biased;
                            () = cancellation.cancelled() => break,
                            _ = tokio::time::sleep(SLASH_SYNC_INTERVAL) => {
                                sync.sync(&registry, &catalog);
                            }
                        }
                    }
                })
                .map_err(|error| ExtensionError::Unavailable(error.to_string()))?;
        }
        Ok(())
    }
}

mod factory;
pub use factory::{Activation, Factory};

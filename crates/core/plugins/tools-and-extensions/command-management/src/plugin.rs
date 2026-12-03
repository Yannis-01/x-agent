//! Cordis adapter for the file-backed command catalogue.

use crate::{CommandCatalog, CommandConfig};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service};
use skill_command_contracts::ExtensionError;
use std::{convert::Infallible, sync::Arc, time::Duration};

/// How often the slash-command synchroniser re-reads the catalogue.
const SLASH_SYNC_INTERVAL: Duration = Duration::from_secs(1);

pub struct CommandPlugin;

impl Plugin for CommandPlugin {
    type Config = CommandConfig;
    type Input = CommandConfig;
    type PrepareError = Infallible;
    type ApplyError = ExtensionError;

    fn name(&self) -> &str {
        skill_command_contracts::CommandCatalogService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        // Optional: contribute `/<commandname>` when the registry is mounted.
        InjectSpec::none().optional::<skill_command_contracts::SlashCommandRegistryService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let catalog = Arc::new(skill_command_contracts::CommandCatalogService::new(
            CommandCatalog::load(config)?,
        ));
        context
            .provide(catalog.clone())
            .map_err(|error| ExtensionError::Unavailable(error.to_string()))?;

        if let Ok(registry) =
            context.service_snapshot::<skill_command_contracts::SlashCommandRegistryService>()
        {
            let sync = Arc::new(crate::slash::CommandSlashSync::new());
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

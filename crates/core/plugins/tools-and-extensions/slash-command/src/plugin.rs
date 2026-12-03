//! Cordis adapter for the slash-command registry.

use crate::SlashCommandRegistry;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service};
use std::{convert::Infallible, sync::Arc};

pub struct SlashCommandPlugin;

impl Plugin for SlashCommandPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = cordis_plugin_sdk::ResourceError;

    fn name(&self) -> &str {
        skill_command_contracts::SlashCommandRegistryService::NAME
    }

    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }

    fn inject(&self, (): &()) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, context: PluginRunContext, (): &()) -> Result<(), Self::ApplyError> {
        context.provide(Arc::new(
            skill_command_contracts::SlashCommandRegistryService::new(SlashCommandRegistry::new()),
        ))?;
        Ok(())
    }
}

mod factory;
pub use factory::{Activation, Factory};

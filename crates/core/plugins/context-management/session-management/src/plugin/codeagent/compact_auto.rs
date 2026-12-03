use std::{convert::Infallible, sync::Arc};

use context_management_contracts::session_management::service::compact::CompactAutoService;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError, Service};

pub struct CompactAutoPlugin;

impl Plugin for CompactAutoPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        CompactAutoService::NAME
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, (): &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        (): &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context.provide(Arc::new(CompactAutoService))?;
        Ok(())
    }
}

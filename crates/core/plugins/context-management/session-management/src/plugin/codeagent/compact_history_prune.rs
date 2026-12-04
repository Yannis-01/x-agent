use std::{convert::Infallible, sync::Arc};

use context_management_contracts::session_management::service::compact::CompactHistoryPruneService;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError, Service};

pub struct CompactHistoryPrunePlugin;

impl Plugin for CompactHistoryPrunePlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        CompactHistoryPruneService::NAME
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
        context.provide(Arc::new(CompactHistoryPruneService))?;
        Ok(())
    }
}

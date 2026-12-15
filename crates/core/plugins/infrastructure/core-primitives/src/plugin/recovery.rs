//! Publishes the host-owned recovery service for the current generation.
use agent_runtime_contracts::services::execution_and_scheduling::AgentRecoveryService;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError, Service};
use std::{convert::Infallible, sync::Arc};

pub struct RecoveryPlugin;

impl Plugin for RecoveryPlugin {
    type Config = Arc<AgentRecoveryService>;
    type Input = Arc<AgentRecoveryService>;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        AgentRecoveryService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        service: &Self::Input,
    ) -> Result<(), ResourceError> {
        ctx.provide(Arc::clone(service))?;
        Ok(())
    }
}

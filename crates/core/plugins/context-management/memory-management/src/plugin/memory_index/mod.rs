//! Cordis lifecycle adapter for the memory index contract plugin.

use std::{convert::Infallible, sync::Arc};

use context_management_contracts::memory::MemoryIndexService;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError, Service};

use crate::memory_index::MemoryIndexRegistry;

/// Cordis component that publishes the empty memory index registry.
pub struct MemoryIndexPlugin;

impl Plugin for MemoryIndexPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        MemoryIndexService::NAME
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
        _: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context.provide(Arc::new(MemoryIndexService::new(Box::new(
            MemoryIndexRegistry::new(),
        ))))?;
        Ok(())
    }
}

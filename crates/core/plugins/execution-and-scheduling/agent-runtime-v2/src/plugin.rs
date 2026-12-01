//! A Cordis generation owns one runtime and joins its workers on withdrawal.
mod factory;
pub use factory::{Activation, Factory};

use crate::runtime::AgentRuntime;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service};
use core_contracts::execution_and_scheduling::ShutdownMode;
use std::{convert::Infallible, io, sync::Arc};

impl Service for AgentRuntime {
    const NAME: &'static str = crate::PLUGIN_ID;
}

impl Plugin for Factory {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        crate::PLUGIN_ID
    }

    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }

    fn inject(&self, (): &()) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, (): &()) -> io::Result<()> {
        let runtime = Arc::new(AgentRuntime::default());
        let retiring = Arc::clone(&runtime);
        ctx.defer("join agent runtime workers", move || async move {
            retiring.shutdown(ShutdownMode::AbortActive).await
        })
        .map_err(io::Error::other)?;
        ctx.provide(runtime).map_err(io::Error::other)?;
        Ok(())
    }
}

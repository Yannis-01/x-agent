//! Publishes the current application's CLI host services.

use std::{convert::Infallible, ffi::OsString, sync::Arc};

use cmdline_contracts::{AppExit, AppReady, CmdlineArgs};
use cordis_plugin_sdk::{Plugin, PluginRunContext, ResourceError};

/// Arguments and control channels created by the application host.
#[derive(Clone)]
pub struct CmdlineHostConfig {
    args: Vec<OsString>,
    exit: Arc<AppExit>,
    ready: Arc<AppReady>,
}

impl CmdlineHostConfig {
    /// Supply the original arguments and the two caller-facing services.
    pub fn new(args: Vec<OsString>, exit: Arc<AppExit>, ready: Arc<AppReady>) -> Self {
        Self { args, exit, ready }
    }
}

/// Publish the command line, readiness, and exit services.
pub struct CmdlineHostPlugin;

impl Plugin for CmdlineHostPlugin {
    type Config = CmdlineHostConfig;
    type Input = (Arc<CmdlineArgs>, Arc<AppExit>, Arc<AppReady>);
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        "cmdline-host"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Infallible> {
        Ok((
            Arc::new(CmdlineArgs::new(config.args)),
            config.exit,
            config.ready,
        ))
    }

    async fn apply(&self, ctx: PluginRunContext, input: &Self::Input) -> Result<(), ResourceError> {
        ctx.provide(input.0.clone())?;
        ctx.provide(input.1.clone())?;
        ctx.provide(input.2.clone())?;
        Ok(())
    }
}

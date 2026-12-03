//! One command table for direct startup and injected CLI consumers.
use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
};
use core_contracts::runtime_diagnostics::CoreCliCommand;
use core_runtime_services::{CliCommandsBackend, CliCommandsService};
use std::{convert::Infallible, ffi::OsStr, sync::Arc};
mod platform_login;
pub use platform_login::{
    AUTH_LOGIN, AUTH_LOGOUT, AUTH_STATUS, PLATFORM_LOGIN_GROUP_ID, PLATFORM_LOGIN_LOGIN,
    PLATFORM_LOGIN_LOGOUT, PLATFORM_LOGIN_STATUS, PlatformLoginCommandGroupPlugin,
};
pub fn classify(first: Option<&OsStr>) -> CoreCliCommand {
    match first.and_then(OsStr::to_str) {
        Some("builtin-persistence") => CoreCliCommand::BuiltinPersistence,
        Some("builtin-plugin") => CoreCliCommand::BuiltinPlugin,
        Some("install-plugin") => CoreCliCommand::InstallPlugin,
        Some("revoke-plugin") => CoreCliCommand::RevokePlugin,
        Some("confirm-session-recovery") => CoreCliCommand::ConfirmSessionRecovery,
        Some("plugin-state-init") => CoreCliCommand::PluginStateInit,
        Some("service-definition") => CoreCliCommand::ServiceDefinition,
        Some(
            "service-install" | "service-start" | "service-status" | "service-stop"
            | "service-uninstall",
        ) => CoreCliCommand::Service,
        _ => CoreCliCommand::Serve,
    }
}
pub struct CliIntegrationPlugin;
struct Commands(GenerationCancellation);
impl CliCommandsBackend for Commands {
    fn classify(&self, first: Option<&OsStr>) -> Option<CoreCliCommand> {
        (!self.0.is_cancelled()).then(|| classify(first))
    }
}
impl Plugin for CliIntegrationPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ResourceError;
    fn name(&self) -> &str {
        CliCommandsService::NAME
    }
    fn prepare(&self, _: ()) -> Result<(), Infallible> {
        Ok(())
    }
    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, ctx: PluginRunContext, _: &()) -> Result<(), ResourceError> {
        ctx.provide(Arc::new(CliCommandsService::new(Commands(
            ctx.cancellation(),
        ))))?;
        Ok(())
    }
}

mod factory;
pub use factory::{Activation, Factory};

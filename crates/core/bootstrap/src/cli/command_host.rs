//! Connect Core's process arguments and shutdown to the configured CLI plugins.

use std::{
    ffi::OsString,
    io::{self, Write},
    sync::Arc,
    time::Duration,
};

use cli_framework::{CliConfig, CliPlugin, Output};
use cmdline_contracts::{
    AppExit, CmdlineArgs, CommandGroupService, CommandRegistry, ReadyController,
};
use cmdline_host::{CmdlineHostConfig, CmdlineHostPlugin};
use codeagent_plugin_cli_flag_commands::{
    FlagCommandGroupPlugin, FlagGroupConfig, PLUGIN_ID, PUBLIC_COMMAND_IDS,
};
use codeagent_plugin_cli_integration::{PLATFORM_LOGIN_GROUP_ID, PlatformLoginCommandGroupPlugin};
use cordis_rs::FiberState;
use core_contracts::PluginId;

use super::platform_login::PlatformLoginCommands;
use crate::{TrustedCoreComposition, service::builtin_runtime::BuiltinRuntime};
use tokio::sync::watch;

const INTERRUPT_GRACE: Duration = Duration::from_secs(1);

#[cfg(test)]
#[path = "../../tests/unit/cli/tests/command_host.rs"]
mod tests;

pub(super) async fn run(
    args: Vec<OsString>,
    version: &str,
    composition: TrustedCoreComposition,
) -> io::Result<u8> {
    let mut runtime = BuiltinRuntime::new();
    let (exit, requests) = AppExit::channel();
    let (ready, state) = ReadyController::channel();
    let (interrupted, interruption) = watch::channel(false);
    let host = CmdlineHostConfig::new(args, exit, state);
    let result = async {
        Box::pin(assemble(
            &mut runtime,
            host,
            version,
            composition,
            interruption,
        ))
        .await?;
        let completion = async {
            ready.commit();
            requests.await
        };
        tokio::pin!(completion);
        tokio::select! {
            biased;
            signal = tokio::signal::ctrl_c() => {
                signal?;
                interrupted.send_replace(true);
                // Let the command finish explicit cancellation before disposing its Fiber.
                match tokio::time::timeout(INTERRUPT_GRACE, &mut completion).await {
                    Ok(Ok(code)) => Ok(code),
                    Ok(Err(_)) | Err(_) => Ok(2),
                }
            }
            result = &mut completion => result.map_err(io::Error::other),
        }
    }
    .await;
    if result.is_err() {
        ready.fail();
    }
    ready.close();
    if let Err(error) = runtime.shutdown().await {
        if matches!(result, Ok(0)) {
            return Err(error);
        }
        let _ = writeln!(
            io::stderr().lock(),
            "CodeAgent command cleanup error: {error}"
        );
    }
    result
}

async fn assemble(
    runtime: &mut BuiltinRuntime,
    host: CmdlineHostConfig,
    version: &str,
    composition: TrustedCoreComposition,
    interruption: watch::Receiver<bool>,
) -> io::Result<()> {
    runtime
        .mount_service::<_, CmdlineArgs>(CmdlineHostPlugin, host)
        .await?;
    runtime
        .mount_service::<_, CommandRegistry>(
            CliPlugin,
            CliConfig::new(Output::new(io::stdout(), io::stderr()))
                .with_before_execute_exemptions(PUBLIC_COMMAND_IDS),
        )
        .await?;
    let id = PluginId::from(PLUGIN_ID);
    runtime
        .mount(
            id.clone(),
            FlagCommandGroupPlugin,
            FlagGroupConfig::new("CodeAgent", version),
        )
        .await?;
    if runtime.settled_state(&id).await? != Some(FiberState::Active) {
        return Err(io::Error::other("CLI flag command group did not activate"));
    }
    let id = PluginId::from(PLATFORM_LOGIN_GROUP_ID);
    runtime
        .mount(
            id.clone(),
            PlatformLoginCommandGroupPlugin,
            Arc::new(CommandGroupService::new(PlatformLoginCommands::new(
                composition,
                interruption,
            ))),
        )
        .await?;
    if runtime.settled_state(&id).await? != Some(FiberState::Active) {
        return Err(io::Error::other(
            "platform login command group did not activate",
        ));
    }
    Ok(())
}

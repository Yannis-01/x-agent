//! Connect Core's process arguments and shutdown to the configured CLI plugins.

use std::{
    ffi::OsString,
    io::{self, Write},
    sync::Arc,
};

use cli_framework::{CliConfig, CliPlugin, Output};
use cmdline_contracts::{AppExit, CmdlineArgs, CommandRegistry, ReadyController};
use cmdline_host::{CmdlineHostConfig, CmdlineHostPlugin};
use codeagent_plugin_cli_flag_commands::{
    FlagCommandGroupPlugin, FlagGroupConfig, PLUGIN_ID, PUBLIC_COMMAND_IDS,
};
use codeagent_plugin_cli_serve_commands::{
    PLUGIN_ID as SERVE_PLUGIN_ID, ServeCommandGroupPlugin, ServerLaunch, ServerLaunchBackend,
    ServerLaunchPlugin, ServerLaunchService, ServerRun,
};
use cordis_rs::FiberState;
use core_contracts::PluginId;

use super::sdk_serve;
use crate::service::builtin_runtime::BuiltinRuntime;

#[cfg(test)]
#[path = "../../tests/unit/cli/tests/command_host.rs"]
mod tests;

pub(super) async fn run(args: Vec<OsString>, version: &str) -> io::Result<u8> {
    let mut runtime = BuiltinRuntime::new();
    let (exit, mut requests) = AppExit::channel();
    let (ready, state) = ReadyController::channel();
    let host = CmdlineHostConfig::new(args, exit, state);
    let result = async {
        Box::pin(assemble(&mut runtime, host, version)).await?;
        ready.commit();
        // 第一次 Ctrl+C 交给正在运行的命令（服务借此排空），再次按下才强制退出。
        let mut interrupted = false;
        loop {
            tokio::select! {
                result = &mut requests => break result.map_err(io::Error::other),
                signal = tokio::signal::ctrl_c() => {
                    signal.map_err(io::Error::other)?;
                    if interrupted {
                        break Ok(2);
                    }
                    interrupted = true;
                }
            }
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
    runtime
        .mount_service::<_, ServerLaunchService>(
            ServerLaunchPlugin,
            Arc::new(Launcher) as Arc<dyn ServerLaunchBackend>,
        )
        .await?;
    let serve = PluginId::from(SERVE_PLUGIN_ID);
    runtime
        .mount(serve.clone(), ServeCommandGroupPlugin, ())
        .await?;
    if runtime.settled_state(&serve).await? != Some(FiberState::Active) {
        return Err(io::Error::other("CLI serve command group did not activate"));
    }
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
    Ok(())
}

/// Starts the same server as the legacy `serve` entry, in this process.
struct Launcher;

impl ServerLaunchBackend for Launcher {
    fn launch(&self, request: ServerLaunch) -> ServerRun {
        Box::pin(async move {
            let options = sdk_serve::launch_options(request)?;
            // 与旧 `serve` 入口相同：启动新服务，并在监听后写出就绪行。
            super::run_service(options, true, false).await
        })
    }
}

//! Connect Core's process arguments and shutdown to the configured CLI plugins.

use std::{
    ffi::OsString,
    io::{self, Write},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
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
    let draining = Arc::new(AtomicBool::new(false));
    let (exit, mut requests) = AppExit::channel();
    let (ready, state) = ReadyController::channel();
    let host = CmdlineHostConfig::new(args, exit, state);
    let result = async {
        Box::pin(assemble(&mut runtime, host, version, draining.clone())).await?;
        ready.commit();
        // 普通命令沿用原行为：第一次 Ctrl+C 就以 2 退出。
        // 服务运行中（draining）时，第一次 Ctrl+C 交给服务排空，再次按下才强制退出。
        let mut interrupted = false;
        loop {
            tokio::select! {
                result = &mut requests => break result.map_err(io::Error::other),
                signal = tokio::signal::ctrl_c() => {
                    let forced = signal.map(|()| !draining.load(Ordering::SeqCst) || interrupted);
                    match forced {
                        Ok(true) => break Ok(2),
                        Ok(false) => interrupted = true,
                        Err(error) => break Err(error),
                    }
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
    draining: Arc<AtomicBool>,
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
            Arc::new(Launcher(draining)) as Arc<dyn ServerLaunchBackend>,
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
struct Launcher(Arc<AtomicBool>);

impl ServerLaunchBackend for Launcher {
    fn launch(&self, request: ServerLaunch) -> ServerRun {
        let draining = self.0.clone();
        Box::pin(async move {
            let options = sdk_serve::launch_options(request)?;
            // 与旧 `serve` 入口相同：启动新服务，并在监听后写出就绪行。
            draining.store(true, Ordering::SeqCst);
            // 命令框架入口不装配特性开关提供者，与 main_with_commands 的行为一致。
            let served = super::run_service(options, true, false, None).await;
            draining.store(false, Ordering::SeqCst);
            served
        })
    }
}

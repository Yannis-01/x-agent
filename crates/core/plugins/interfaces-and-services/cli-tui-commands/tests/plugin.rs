//! Registration for the lifetime of the TUI command group.

use std::io;

use cli_framework::{CliConfig, CliPlugin, Output};
use cmdline_contracts::{AppExit, CommandRegistry, CommandRoute, ReadyController};
use cmdline_host::{CmdlineHostConfig, CmdlineHostPlugin};
use codeagent_plugin_cli_tui_commands::{COMMAND_ID, Factory};
use cordis_plugin_sdk::Runtime;

#[tokio::test]
async fn tui_registers_and_withdraws_its_command() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (exit, _requests) = AppExit::channel();
    let (_controller, ready) = ReadyController::channel();
    root.plugin(
        CmdlineHostPlugin,
        CmdlineHostConfig::new(Vec::new(), exit, ready),
    )
    .await
    .unwrap();
    root.plugin(
        CliPlugin,
        CliConfig::new(Output::new(io::sink(), io::sink())),
    )
    .await
    .unwrap();
    let group = Factory.activate(&root).await.unwrap();
    let registry = root.get::<CommandRegistry>().unwrap();
    let registered = || {
        registry
            .call(|registry, _| registry.find(COMMAND_ID))
            .unwrap()
    };
    assert!(matches!(
        registered().unwrap().spec().route,
        CommandRoute::Subcommand { ref path, .. } if path == &[COMMAND_ID]
    ));
    group.dispose().await.unwrap();
    assert!(registered().is_none());
}

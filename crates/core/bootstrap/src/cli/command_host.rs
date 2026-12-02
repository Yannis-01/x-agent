//! Connect Core's process arguments and shutdown to the configured CLI plugins.

use std::{
    ffi::OsString,
    io::{self, Write},
    path::PathBuf,
};

use cli_framework::{CliConfig, CliPlugin, Output};
use cmdline_contracts::{AppExit, ReadyController};
use cmdline_host::{CmdlineHostConfig, CmdlineHostPlugin};
use codeagent_plugin_cli_flag_commands::{FlagCommandGroupPlugin, FlagGroupConfig, PLUGIN_ID};
use cordis_loader::{LoaderConfig, LoaderPlugin};
use cordis_rs::{
    FiberState, Plugin, PreparedPlugin,
    loader::{ModuleCatalog, ModuleError, ModuleExports, PluginModule, PreparedModule},
};
use core_contracts::PluginId;

use crate::service::builtin_runtime::BuiltinRuntime;

const PLUGIN_CONFIG: &str = include_str!("../../../../../profiles/product-cli.json");

#[cfg(test)]
#[path = "../../tests/unit/cli/tests/command_host.rs"]
mod tests;

pub(super) async fn run(args: Vec<OsString>, version: &str) -> io::Result<u8> {
    let mut runtime = BuiltinRuntime::new();
    let (exit, requests) = AppExit::channel();
    let (ready, state) = ReadyController::channel();
    let host = CmdlineHostConfig::new(args, exit, state);
    let result = async {
        Box::pin(assemble(&mut runtime, host, version)).await?;
        ready.commit();
        tokio::select! {
            result = requests => result.map_err(io::Error::other),
            signal = tokio::signal::ctrl_c() => signal.map(|()| 2),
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
    let modules = ModuleCatalog::default();
    let cli = CliConfig::new(Output::new(io::stdout(), io::stderr()));
    let flags = FlagGroupConfig::new("CodeAgent", version);
    register_module(&modules, "cmdline-host", move || {
        (CmdlineHostPlugin, host.clone())
    })?;
    register_module(&modules, "cli-framework", move || (CliPlugin, cli.clone()))?;
    register_module(&modules, PLUGIN_ID, move || {
        (FlagCommandGroupPlugin, flags.clone())
    })?;
    let loader = LoaderPlugin::with_prelinked_config(PLUGIN_CONFIG, modules);
    let id = PluginId::from(loader.name());
    runtime
        .mount(id.clone(), loader, LoaderConfig::new(PathBuf::from(".")))
        .await?;
    if runtime.settled_state(&id).await? != Some(FiberState::Active) {
        return Err(io::Error::other(
            "CLI configuration loader did not activate",
        ));
    }
    Ok(())
}

fn register_module<P, F>(modules: &ModuleCatalog, name: &str, factory: F) -> io::Result<()>
where
    P: Plugin,
    F: Fn() -> (P, P::Config) + Send + Sync + 'static,
{
    let plugin = PluginModule::from_factory(move |config| {
        if !config.is_null() {
            return Err(ModuleError::Configuration(
                "this module uses process configuration".into(),
            ));
        }
        let (plugin, config) = factory();
        let prepared = PreparedPlugin::prepare(plugin, config)
            .map_err(|error| ModuleError::Configuration(error.to_string()))?;
        Ok(PreparedModule::new(move |live, location, id, enabled| {
            Box::pin(async move {
                live.insert_at(location, id, prepared, enabled)
                    .await
                    .map_err(Into::into)
            })
        }))
    });
    modules
        .register(
            name,
            ModuleExports {
                default: Some(plugin),
                ..ModuleExports::default()
            },
            true,
        )
        .map_err(io::Error::other)
}

//! Publish the default CLI command and keep its terminal child scoped to execution.

use std::{convert::Infallible, env, io, path::PathBuf, sync::Arc};

use cmdline_contracts::{
    ArgumentError, CommandError, CommandFuture, CommandGroupBackend, CommandGroupService,
    CommandIntent, CommandRegistry, CommandResult, CommandSpec,
};
use cordis_plugin_sdk::{Context, GenerationCancellation, InjectSpec, Plugin, PluginRunContext};
use tokio::process::Command;

mod factory;
pub use factory::Factory;

/// Identity of the default terminal command.
pub const COMMAND_ID: &str = "tui";

/// Registers the command that opens the terminal client for a bare invocation.
pub struct TuiCommandGroupPlugin;

impl Plugin for TuiCommandGroupPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        crate::PLUGIN_ID
    }

    fn prepare(&self, _: ()) -> Result<(), Infallible> {
        Ok(())
    }

    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none().require::<CommandRegistry>()
    }

    async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
        let realm = ctx.context().new_realm::<CommandGroupService>();
        ctx.with_realm::<CommandGroupService>(realm)
            .map_err(io::Error::other)?
            .provide(Arc::new(CommandGroupService::new(TuiCommand(
                ctx.cancellation(),
            ))))
            .map_err(io::Error::other)?;
        let scope = ctx
            .new_resource_group("tui-command")
            .map_err(io::Error::other)?;
        let command = CommandSpec::default_command(COMMAND_ID, "Open the terminal UI");
        ctx.get::<CommandRegistry>()
            .map_err(io::Error::other)?
            .call(|registry, _| registry.register_group(&scope, vec![command], realm))
            .map_err(io::Error::other)?
            .map_err(io::Error::other)
    }
}

struct TuiCommand(GenerationCancellation);

impl CommandGroupBackend for TuiCommand {
    fn validate(&self, intent: &CommandIntent) -> Result<(), ArgumentError> {
        if intent.id != COMMAND_ID || !intent.raw_args.is_empty() {
            return Err(ArgumentError(
                "run codeagent without arguments to open the TUI".into(),
            ));
        }
        Ok(())
    }

    fn execute<'a>(&'a self, _: &'a Context, _: &'a CommandIntent) -> CommandFuture<'a> {
        Box::pin(async move {
            let executable = tui_executable().map_err(|error| {
                CommandError(format!("could not locate codeagent-tui: {error}"))
            })?;
            // Inherit the terminal streams so the child owns input and rendering.
            let mut child = Command::new(executable)
                .kill_on_drop(true)
                .spawn()
                .map_err(|error| CommandError(format!("could not start codeagent-tui: {error}")))?;
            let status = tokio::select! {
                status = child.wait() => status.map_err(|error| {
                    CommandError(format!("could not wait for codeagent-tui: {error}"))
                })?,
                () = self.0.cancelled() => {
                    child.kill().await.map_err(|error| {
                        CommandError(format!("could not stop codeagent-tui: {error}"))
                    })?;
                    return Err(CommandError("the terminal command was cancelled".into()));
                }
            };
            if !status.success() {
                return Err(CommandError(format!("codeagent-tui exited with {status}")));
            }
            Ok(CommandResult::new(serde_json::Value::Null, ""))
        })
    }
}

fn tui_executable() -> io::Result<PathBuf> {
    let current = env::current_exe()?;
    if let Some(path) = env::var_os("CODEAGENT_TUI_EXECUTABLE").filter(|path| !path.is_empty()) {
        let path = std::path::absolute(path)?;
        if path == current {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "CODEAGENT_TUI_EXECUTABLE points to the CodeAgent launcher",
            ));
        }
        return Ok(path);
    }
    let name = format!("codeagent-tui{}", env::consts::EXE_SUFFIX);
    Ok(current.with_file_name(name))
}

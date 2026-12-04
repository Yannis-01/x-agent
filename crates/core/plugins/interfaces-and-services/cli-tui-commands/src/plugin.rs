//! Publish the default CLI command and keep its terminal child scoped to execution.

use std::{
    convert::Infallible,
    env,
    ffi::OsString,
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

use cmdline_contracts::{
    ArgumentError, CommandError, CommandFuture, CommandGroupBackend, CommandGroupService,
    CommandIntent, CommandRegistry, CommandResult, CommandSpec,
};
use cordis_plugin_sdk::{Context, GenerationCancellation, InjectSpec, Plugin, PluginRunContext};
use tokio::process::{Child, Command};
#[cfg(unix)]
use tokio::signal::unix::{SignalKind, signal};

mod factory;
pub use factory::Factory;

#[cfg(test)]
#[path = "../tests/unit/plugin.rs"]
mod tests;

/// Identity of the default terminal command.
pub const COMMAND_ID: &str = "tui";

/// Registers the fallback that opens the terminal client.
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
        let command = CommandSpec::fallback(COMMAND_ID, "Open the terminal UI");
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
        if intent.id != COMMAND_ID {
            return Err(ArgumentError("invalid TUI command".into()));
        }
        Ok(())
    }

    fn execute<'a>(&'a self, _: &'a Context, intent: &'a CommandIntent) -> CommandFuture<'a> {
        Box::pin(async move {
            let current = env::current_exe().map_err(|error| {
                CommandError(format!("could not locate codeagent-tui: {error}"))
            })?;
            let executable = tui_executable(&current, env::var_os("CODEAGENT_TUI_EXECUTABLE"))
                .map_err(|error| CommandError(format!("could not start codeagent-tui: {error}")))?;
            // Register before spawning so SIGTERM cannot bypass cleanup once the child exists.
            #[cfg(unix)]
            let mut sigterm = signal(SignalKind::terminate())
                .map_err(|error| CommandError(format!("could not listen for SIGTERM: {error}")))?;
            #[cfg(unix)]
            let terminate = sigterm.recv();
            #[cfg(not(unix))]
            let terminate = std::future::pending::<Option<()>>();

            // Inherit the terminal streams so the child owns input and rendering.
            let mut child = Command::new(executable)
                .args(intent.raw_args.iter())
                .kill_on_drop(true)
                .spawn()
                .map_err(|error| CommandError(format!("could not start codeagent-tui: {error}")))?;
            let status = tokio::select! {
                status = child.wait() => Some(status),
                () = self.0.cancelled() => None,
                _ = terminate => None,
            };
            let Some(status) = status else {
                stop_child(&mut child).await.map_err(|error| {
                    CommandError(format!("could not stop codeagent-tui: {error}"))
                })?;
                return Err(CommandError("the terminal command was cancelled".into()));
            };
            let status = status.map_err(|error| {
                CommandError(format!("could not wait for codeagent-tui: {error}"))
            })?;
            if !status.success() {
                return Err(CommandError(format!("codeagent-tui exited with {status}")));
            }
            Ok(CommandResult::new(serde_json::Value::Null, ""))
        })
    }
}

async fn stop_child(child: &mut Child) -> io::Result<()> {
    #[cfg(unix)]
    {
        use rustix::{
            io::Errno,
            process::{Pid, Signal, kill_process},
        };
        use std::time::Duration;

        const TERMINAL_RESTORE_GRACE: Duration = Duration::from_secs(2);
        if let Some(pid) = child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .and_then(Pid::from_raw)
        {
            // Give the TUI a chance to restore the inherited terminal before escalating.
            if matches!(kill_process(pid, Signal::TERM), Ok(()) | Err(Errno::SRCH))
                && let Ok(status) = tokio::time::timeout(TERMINAL_RESTORE_GRACE, child.wait()).await
            {
                return status.map(|_| ());
            }
        }
    }
    child.kill().await
}

fn tui_executable(current: &Path, configured: Option<OsString>) -> io::Result<PathBuf> {
    let executable = match configured.filter(|path| !path.is_empty()) {
        Some(path) => std::path::absolute(path)?,
        None => {
            let name = format!("codeagent-tui{}", env::consts::EXE_SUFFIX);
            current.with_file_name("tui").join(name)
        }
    };
    #[cfg(windows)]
    let executable = resolve_windows_executable(executable)?;
    if same_executable(current, &executable)? {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "TUI executable points to the CodeAgent launcher",
        ));
    }
    Ok(executable)
}

#[cfg(unix)]
fn same_executable(launcher: &Path, candidate: &Path) -> io::Result<bool> {
    use std::{fs, os::unix::fs::MetadataExt};

    // Metadata follows symlinks and works for files with execute-only permissions.
    let launcher = fs::metadata(launcher)?;
    let candidate = fs::metadata(candidate)?;
    Ok(launcher.dev() == candidate.dev() && launcher.ino() == candidate.ino())
}

#[cfg(not(unix))]
fn same_executable(launcher: &Path, candidate: &Path) -> io::Result<bool> {
    same_file::is_same_file(launcher, candidate)
}

#[cfg(windows)]
fn resolve_windows_executable(path: PathBuf) -> io::Result<PathBuf> {
    let suffix = path.as_os_str().as_encoded_bytes().last_chunk::<4>();
    if suffix.is_some_and(|suffix| suffix.eq_ignore_ascii_case(b".exe")) {
        return Ok(path);
    }
    // Match Command's preference for an appended .exe before checking file identity.
    let mut with_suffix = path.as_os_str().to_os_string();
    with_suffix.push(env::consts::EXE_SUFFIX);
    let with_suffix = PathBuf::from(with_suffix);
    if with_suffix.try_exists()? {
        return Ok(with_suffix);
    }
    Ok(path)
}

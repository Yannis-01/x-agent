//! Publish the default CLI command and keep its terminal child scoped to execution.

use std::{
    convert::Infallible,
    env,
    ffi::OsString,
    future::Future,
    io,
    path::{Path, PathBuf},
    pin::Pin,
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
#[cfg(windows)]
mod windows_console;
pub use factory::Factory;

#[cfg(test)]
#[path = "../tests/unit/plugin.rs"]
mod tests;

/// Identity of the default terminal command.
pub const COMMAND_ID: &str = "tui";

/// Registers the fallback that opens the terminal client.
pub struct TuiCommandGroupPlugin;

impl Plugin for TuiCommandGroupPlugin {
    type Config = Option<Arc<dyn LocalTuiHost>>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        crate::PLUGIN_ID
    }

    fn prepare(&self, host: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(host)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none().require::<CommandRegistry>()
    }

    async fn apply(&self, ctx: PluginRunContext, host: &Self::Input) -> io::Result<()> {
        let realm = ctx.context().new_realm::<CommandGroupService>();
        ctx.with_realm::<CommandGroupService>(realm)
            .map_err(io::Error::other)?
            .provide(Arc::new(CommandGroupService::new(TuiCommand(
                ctx.cancellation(),
                host.clone(),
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

/// Runs the local SDK service in the current Core process for the terminal client.
pub trait LocalTuiHost: Send + Sync {
    /// Start the terminal after service readiness and drain the service when the terminal closes.
    fn run(
        &self,
        terminal: TerminalClient,
    ) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + '_>>;
}

/// Prepared terminal child. Its terminal streams and arguments are inherited unchanged.
pub struct TerminalClient {
    command: Command,
    cancellation: GenerationCancellation,
}

struct TuiCommand(GenerationCancellation, Option<Arc<dyn LocalTuiHost>>);

fn skips_local_service(args: &[OsString]) -> bool {
    env::var_os("CODEAGENT_SERVER_URL").is_some()
        || env::var_os("CODEAGENT_BINARY_PATH").is_some()
        || args
            .iter()
            .take_while(|arg| *arg != "--")
            .filter_map(|arg| arg.to_str())
            .any(|arg| {
                let name = arg.split('=').next().unwrap_or(arg);
                matches!(
                    name,
                    "--server-url"
                        | "--server-token"
                        | "--auth-token"
                        | "--binary"
                        | "--replay"
                        | "--terminal-check"
                )
            })
}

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
            let mut command = Command::new(executable);
            command.args(intent.raw_args.iter()).kill_on_drop(true);
            let terminal = TerminalClient {
                command,
                cancellation: self.0.clone(),
            };
            let result = match &self.1 {
                Some(host) if !skips_local_service(&intent.raw_args) => host.run(terminal).await,
                _ => terminal.run(std::future::pending()).await,
            };
            result.map_err(|error| CommandError(error.to_string()))?;
            Ok(CommandResult::new(serde_json::Value::Null, ""))
        })
    }
}

impl TerminalClient {
    /// Pass the authenticated listener to this child alone. The token never enters argv.
    pub fn connect(&mut self, address: std::net::SocketAddr, token: &str) -> io::Result<()> {
        self.command
            .env("CODEAGENT_SERVER_URL", format!("http://{address}"))
            .env("CODEAGENT_AUTH_TOKEN", token);
        if env::var_os("CODEAGENT_SERVER_WORKSPACE").is_none() {
            self.command
                .env("CODEAGENT_SERVER_WORKSPACE", env::current_dir()?);
        }
        Ok(())
    }

    /// Wait for the terminal, giving it time to restore the screen on cancellation.
    pub async fn run(mut self, shutdown: impl Future<Output = ()> + Send) -> io::Result<()> {
        // Register before spawning so SIGTERM cannot bypass cleanup once the child exists.
        #[cfg(unix)]
        let mut sigterm = signal(SignalKind::terminate())?;
        #[cfg(unix)]
        let terminate = sigterm.recv();
        #[cfg(not(unix))]
        let terminate = std::future::pending::<Option<()>>();

        #[cfg(windows)]
        let console = windows_console::prepare(&mut self.command);

        let mut child = self
            .command
            .spawn()
            .map_err(|error| io::Error::other(format!("could not start codeagent-tui: {error}")))?;
        let status = tokio::select! {
            status = child.wait() => Some(status?),
            () = self.cancellation.cancelled() => None,
            _ = terminate => None,
            () = shutdown => None,
        };
        let cancelled = status.is_none();
        let status = match status {
            Some(status) => status,
            None => stop_child(&mut child).await?,
        };
        #[cfg(windows)]
        if !status.success() {
            console.restore_after_interrupt();
        }
        if cancelled {
            return Err(io::Error::other("the terminal command was cancelled"));
        }
        if !status.success() {
            return Err(io::Error::other(format!(
                "codeagent-tui exited with {status}"
            )));
        }
        Ok(())
    }
}

async fn stop_child(child: &mut Child) -> io::Result<std::process::ExitStatus> {
    #[cfg(unix)]
    request_child_stop(child);

    #[cfg(windows)]
    windows_console::request_stop(child);

    // Give the child time to restore the inherited terminal before escalating.
    const TERMINAL_RESTORE_GRACE: std::time::Duration = std::time::Duration::from_secs(2);
    if let Ok(status) = tokio::time::timeout(TERMINAL_RESTORE_GRACE, child.wait()).await {
        return status;
    }
    child.start_kill()?;
    child.wait().await
}

#[cfg(unix)]
fn request_child_stop(child: &Child) {
    use rustix::process::{Pid, Signal, kill_process};

    if let Some(pid) = child
        .id()
        .and_then(|id| i32::try_from(id).ok())
        .and_then(Pid::from_raw)
    {
        let _ = kill_process(pid, Signal::TERM);
    }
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

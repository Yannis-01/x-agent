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
        let command = CommandSpec::fallback(
            COMMAND_ID,
            "Open the terminal UI (--standalone uses a private Core)",
        );
        ctx.get::<CommandRegistry>()
            .map_err(io::Error::other)?
            .call(|registry, _| registry.register_group(&scope, vec![command], realm))
            .map_err(io::Error::other)?
            .map_err(io::Error::other)
    }
}

/// Selects how an interactive command obtains its local Core.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalCoreMode {
    /// Start or reuse the independently running, per-user host.
    Shared,
    /// Start a private service whose lifetime follows the terminal.
    Standalone,
}

/// Connects the terminal to a shared or private local service.
pub trait LocalTuiHost: Send + Sync {
    /// A remote target was selected before the local service graph exists.
    fn external_server_configured(&self) -> bool {
        false
    }

    /// Start the terminal after the selected service becomes ready.
    fn run(
        &self,
        terminal: TerminalClient,
        mode: LocalCoreMode,
    ) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + '_>>;
}

/// Prepared terminal child. Its terminal streams and arguments are inherited unchanged.
pub struct TerminalClient {
    worktree: Option<String>,
    command: Command,
    cancellation: GenerationCancellation,
}

struct TuiCommand(GenerationCancellation, Option<Arc<dyn LocalTuiHost>>);

fn local_mode(args: &[OsString]) -> (LocalCoreMode, Vec<OsString>) {
    // Only consume the leading launcher option; the TUI owns every remaining value.
    if args.first().is_some_and(|arg| arg == "--standalone") {
        (LocalCoreMode::Standalone, args[1..].to_vec())
    } else {
        (LocalCoreMode::Shared, args.to_vec())
    }
}

fn launcher_args(
    args: &[OsString],
) -> Result<(LocalCoreMode, Option<String>, Vec<OsString>), ArgumentError> {
    let (mut mode, mut args) = local_mode(args);
    let name = match args.first().and_then(|s| s.to_str()) {
        Some("--worktree" | "-w") => {
            let name = args
                .get(1)
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty() && !s.starts_with('-'))
                .ok_or_else(|| ArgumentError("--worktree requires an explicit name".into()))?
                .to_owned();
            args.drain(..2);
            Some(name)
        }
        Some(value) if value.starts_with("--worktree=") => {
            let name = value["--worktree=".len()..].to_owned();
            args.remove(0);
            Some(name)
        }
        _ => None,
    };
    if name.is_some() && mode == LocalCoreMode::Shared {
        (mode, args) = local_mode(&args);
    }
    for arg in args
        .iter()
        .take_while(|arg| *arg != "--")
        .filter_map(|s| s.to_str())
    {
        let option = arg.split('=').next().unwrap_or(arg);
        if matches!(option, "-w" | "--worktree") {
            return Err(ArgumentError(
                "--worktree must be supplied once before terminal arguments".into(),
            ));
        }
        if name.is_some()
            && (option.starts_with("-C")
                || option.starts_with("-r")
                || matches!(
                    option,
                    "-c" | "--continue"
                        | "--resume"
                        | "--resume-session-id"
                        | "--session-id"
                        | "--open-session-list"
                        | "--fork-session"
                        | "--server-dir"
                        | "--directory"
                        | "--cwd"
                        | "--dir"
                        | "--workspace"
                        | "--project"
                        | "--standalone"
                ))
        {
            return Err(ArgumentError(
                "--worktree requires a new local session".into(),
            ));
        }
    }
    Ok((mode, name, args))
}

fn skips_local_service(args: &[OsString]) -> bool {
    args.iter()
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
        launcher_args(&intent.raw_args)?;
        Ok(())
    }

    fn execute<'a>(&'a self, _: &'a Context, intent: &'a CommandIntent) -> CommandFuture<'a> {
        Box::pin(async move {
            let current = env::current_exe().map_err(|error| {
                CommandError(format!("could not locate codeagent-tui: {error}"))
            })?;
            let executable = tui_executable(&current, env::var_os("CODEAGENT_TUI_EXECUTABLE"))
                .map_err(|error| CommandError(format!("could not start codeagent-tui: {error}")))?;
            let (mode, worktree, args) =
                launcher_args(&intent.raw_args).map_err(|e| CommandError(e.0))?;
            let external = skips_local_service(&args)
                || self
                    .1
                    .as_ref()
                    .is_some_and(|host| host.external_server_configured());
            if worktree.is_some() && (external || self.1.is_none()) {
                return Err(CommandError(
                    "--worktree requires a local Core connection".into(),
                ));
            }
            if mode == LocalCoreMode::Standalone && external {
                return Err(CommandError(
                    "--standalone cannot be combined with an external Core connection".into(),
                ));
            }
            let mut command = Command::new(executable);
            command.args(&args).kill_on_drop(true);
            let terminal = TerminalClient {
                worktree,
                command,
                cancellation: self.0.clone(),
            };
            let result = match &self.1 {
                Some(host) if !external => host.run(terminal, mode).await,
                _ => terminal.run(std::future::pending()).await,
            };
            result.map_err(|error| CommandError(error.to_string()))?;
            Ok(CommandResult::new(serde_json::Value::Null, ""))
        })
    }
}

impl TerminalClient {
    /// Requested checkout name, before the local launcher resolves it through Git.
    pub fn worktree(&self) -> Option<&str> {
        self.worktree.as_deref()
    }

    /// Set only the child process directory and its workspace selectors.
    pub fn bind_workspace(&mut self, workspace: &Path) {
        self.command
            .current_dir(workspace)
            .env_remove("CODEAGENT_DEV_RESUME_SESSION_ID")
            .env_remove("CODEAGENT_DEV_SESSION_ID")
            .env_remove("CODEAGENT_DEV_FORK_SESSION")
            .env_remove("CODEAGENT_DEV_OPEN_SESSION_LIST");
    }

    /// Only validated user entry points can lift a durable stop. Unknown
    /// options are passed through for the TUI to diagnose without waking it.
    pub fn opens_interactively(&self) -> bool {
        self.command.as_std().get_args().next().is_none_or(|arg| {
            arg.to_str().is_some_and(|s| {
                !s.starts_with('-') || matches!(s, "-c" | "--continue" | "--shared")
            })
        })
    }

    /// Inherit only the selected file path, including an explicit empty selection.
    pub fn set_flag_settings_path(&mut self, path: Option<&Path>) {
        self.command.env(
            "CODEAGENT3_FLAG_SETTINGS_PATH",
            path.map(Path::as_os_str).unwrap_or_default(),
        );
    }

    /// Pass the authenticated listener to this child alone. The token never enters argv.
    pub fn connect(&mut self, address: std::net::SocketAddr, token: &str) -> io::Result<()> {
        let checkout = self.command.as_std().get_current_dir().map(Path::to_owned);
        let workspace = match &checkout {
            Some(path) => path.clone(),
            None => env::current_dir()?,
        };
        self.command
            .env_remove("CODEAGENT_RESIDENT_DATA_DIR")
            .env_remove("CODEAGENT_RESIDENT_BINARY_PATH")
            .env("CODEAGENT_SERVER_URL", format!("http://{address}"))
            .env("CODEAGENT_AUTH_TOKEN", token)
            .env("CODEAGENT_DEV_SERVER_URL", format!("http://{address}"))
            .env("CODEAGENT_DEV_SERVER_TOKEN", token)
            .env("CODEAGENT_DEV_SERVER_DIR", &workspace);
        if checkout.is_some() || env::var_os("CODEAGENT_SERVER_WORKSPACE").is_none() {
            self.command.env("CODEAGENT_SERVER_WORKSPACE", &workspace);
        }
        Ok(())
    }

    /// Give a local client enough trusted context to refresh its own device grant.
    pub fn connect_resident(
        &mut self,
        address: std::net::SocketAddr,
        token: &str,
        data_dir: &Path,
        binary: &Path,
    ) -> io::Result<()> {
        self.connect(address, token)?;
        self.command
            .env_remove("CODEAGENT_DEV_SERVER_URL")
            .env_remove("CODEAGENT_DEV_SERVER_TOKEN")
            .env_remove("CODEAGENT_DEV_SERVER_DIR")
            .env("CODEAGENT_BINARY_PATH", binary)
            // Older bundled SDKs discover the resident via CONFIG_DIR and
            // otherwise start a second host in the platform data directory.
            .env("CODEAGENT3_CONFIG_DIR", data_dir)
            .env("CODEAGENT_RESIDENT_DATA_DIR", data_dir)
            .env("CODEAGENT_RESIDENT_BINARY_PATH", binary);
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

/// Reports that bare startup has no bundled terminal and no explicit terminal override.
pub fn implicit_tui_is_missing() -> bool {
    if env::var_os("CODEAGENT_TUI_EXECUTABLE").is_some_and(|path| !path.is_empty()) {
        return false;
    }
    env::current_exe().is_ok_and(|current| {
        tui_executable(&current, None).is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
    })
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

//! 管理当前用户的本机服务注册。

use codeagent_plugin_updates_and_operations::service_manager::{
    self as plugin, Action, Deployment, Host, InstallOptions, NativePaths, ResidentHost,
    resident::Handoff,
};
use std::{
    env,
    ffi::{OsStr, OsString},
    io::{self, Write},
    net::SocketAddr,
    path::{Path, PathBuf},
};

#[path = "service_manager/deployment.rs"]
pub(super) mod deployment;
#[path = "service_manager/launch.rs"]
pub(super) mod launch;
#[path = "service_manager/resident.rs"]
pub(in super::super) mod resident;

pub(super) const USAGE: &str = "codeagent <service-install|service-start|service-status|service-stop|service-uninstall> --data-dir <absolute-path>";
const INSTALL_OPTIONS: &str = "service-install options: [--release-root <absolute-path>] [--bind <loopback:port>] [--profile <yaml>] [--model-address <loopback:port> --model <id> [--model-streaming true]] [--worker <plugin@version#sha256> | --worker-stateful <plugin@version#sha256> | --worker-stateful-text-tool <operation=plugin@version#sha256> | --worker-provider <plugin@version#sha256> | --worker-memory <plugin@version#sha256> | --worker-text-tool <operation=plugin@version#sha256> | --worker-stream-text-tool <operation=plugin@version#sha256> | --worker-executor <plugin@version#sha256>] [--wasm-text-tool <operation=plugin@version>]... [--wasm-memory <plugin@version>]";

struct CliHost;

impl Host for CliHost {
    fn invalid(&self) -> io::Error {
        invalid()
    }

    fn native_paths(&self) -> NativePaths {
        NativePaths {
            home: env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute()),
            xdg_config_home: env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute()),
        }
    }

    fn provision_launch(&self, id: &str) -> io::Result<()> {
        launch::provision(id)
    }

    fn stop_event_name(&self, id: &str) -> io::Result<String> {
        #[cfg(windows)]
        {
            Ok(launch::load(id)?.stop_name(id))
        }
        #[cfg(not(windows))]
        {
            let _ = id;
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "stop events require Windows",
            ))
        }
    }
}

impl Handoff for crate::cli::resident::Handoff {
    fn committed_or_withdraw(&self, dir: &Path) -> io::Result<bool> {
        self.committed_or_withdraw(dir)
    }
}

impl ResidentHost for CliHost {
    fn request_handoff(&self, dir: &Path, explicit: bool) -> io::Result<Option<Box<dyn Handoff>>> {
        Ok(crate::cli::resident::request_handoff(dir, explicit)?
            .map(|ticket| Box::new(ticket) as Box<dyn Handoff>))
    }

    fn drain_timeout(&self, dir: &Path) -> io::Result<std::time::Duration> {
        core_bootstrap_runtime::host::drain_timeout(dir)
    }

    fn confirmed_stop_target(
        &self,
        dir: &Path,
        managed: bool,
        expected: &str,
    ) -> io::Result<PathBuf> {
        crate::cli::resident::confirmed_stop_target(dir, managed, expected)
    }

    fn signal_stop(&self, target: &Path) -> io::Result<()> {
        crate::cli::resident::signal_stop(target)
    }

    fn validate_private_directory(&self, dir: &Path) -> io::Result<()> {
        #[cfg(unix)]
        {
            crate::cli::resident::validate_private_directory(dir)
        }
        #[cfg(not(unix))]
        {
            let _ = dir;
            Ok(())
        }
    }

    fn provision(&self, dir: &Path) -> io::Result<()> {
        crate::cli::resident::provision(dir)
    }

    fn reply_to(
        &self,
        dir: &Path,
        managed: bool,
        stop: bool,
        budget: std::time::Duration,
        output: &mut dyn Write,
    ) -> io::Result<bool> {
        crate::cli::resident::reply_to(dir, managed, stop, budget, output)
    }
}

pub(super) fn parse_action(value: &OsStr) -> Option<Action> {
    match value.to_str()? {
        "service-install" => Some(Action::Install),
        "service-start" => Some(Action::Start),
        "service-status" => Some(Action::Status),
        "service-stop" => Some(Action::Stop),
        "service-uninstall" => Some(Action::Uninstall),
        _ => None,
    }
}

pub(super) fn run(action: Action, mut args: impl Iterator<Item = OsString>) -> io::Result<()> {
    let mut data_dir = None;
    let mut bind = None;
    let mut release_root = None;
    let mut deployment = deployment::DeploymentArguments::default();
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--help" | "-h") => {
                println!("{USAGE}");
                if action == Action::Install {
                    println!("{INSTALL_OPTIONS}");
                }
                return Ok(());
            }
            Some("--data-dir") if data_dir.is_none() => {
                data_dir = args.next().map(PathBuf::from);
            }
            Some("--bind") if bind.is_none() && action == Action::Install => {
                bind = Some(
                    args.next()
                        .and_then(|arg| arg.to_str()?.parse::<SocketAddr>().ok())
                        .ok_or_else(invalid)?,
                );
            }
            Some("--release-root")
                if release_root.is_none()
                    && matches!(action, Action::Install | Action::Uninstall) =>
            {
                release_root = Some(PathBuf::from(args.next().ok_or_else(invalid)?));
            }
            Some(flag)
                if action == Action::Install && deployment::DeploymentArguments::accepts(flag) =>
            {
                deployment.push(flag, args.next().ok_or_else(invalid)?)?;
            }
            _ => return Err(invalid()),
        }
    }
    let directory = data_dir.ok_or_else(invalid)?;
    if !directory.is_absolute() {
        return Err(invalid());
    }
    match action {
        Action::Install => {
            let validate = move |directory: &str, bind: SocketAddr| {
                let (arguments, transport) = deployment.validate(directory, bind)?;
                Ok(Deployment {
                    arguments,
                    allowed_bind: transport.bind,
                })
            };
            plugin::install(
                InstallOptions {
                    data_dir: &directory,
                    release_root: release_root.as_deref(),
                    bind,
                    default_bind: super::DEFAULT_BIND.parse().expect("valid default address"),
                    deployment: &validate,
                },
                &CliHost,
            )
        }
        Action::Start => plugin::start(&directory, release_root.as_deref(), &CliHost),
        Action::Status => {
            let directory = plugin::status(&directory, release_root.as_deref(), &CliHost)?;
            print_status(&directory)
        }
        Action::Stop => plugin::stop(&directory, release_root.as_deref(), &CliHost),
        Action::Uninstall => plugin::uninstall(&directory, release_root.as_deref(), &CliHost),
    }
}

fn print_status(directory: &Path) -> io::Result<()> {
    let status = core_bootstrap_runtime::StatusFile::new(directory).read()?;
    let payload = serde_json::json!({
        "registered": true,
        "instance_lock_held": plugin::instance_lock_held(directory)?,
        "last_state": status,
        "desktop_notification_delivery": core_bootstrap_runtime::desktop_notifications::read_status(directory).ok().flatten(),
    });
    serde_json::to_writer(io::stdout().lock(), &payload).map_err(io::Error::other)?;
    println!();
    Ok(())
}

pub(super) fn identity(directory: &str) -> String {
    plugin::identity(directory)
}

pub(super) fn normalized_path(path: &Path) -> io::Result<String> {
    plugin::normalized_path(path)
}

#[cfg(windows)]
pub(super) mod stop_event {
    pub use codeagent_plugin_updates_and_operations::service_manager::stop_event::DrainEvent;
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, USAGE)
}

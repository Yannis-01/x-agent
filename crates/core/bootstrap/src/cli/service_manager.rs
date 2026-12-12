//! 管理当前用户的本机服务注册。

use codeagent_plugin_updates_and_operations::release_install::ReleaseInstall;
use sha2::{Digest, Sha256};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs,
    io::{self, Write},
    net::SocketAddr,
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
};

#[path = "service_manager/deployment.rs"]
pub(super) mod deployment;
#[path = "service_manager/launch.rs"]
pub(super) mod launch;
#[path = "service_manager/manager.rs"]
mod manager;
#[path = "service_manager/ownership.rs"]
pub(super) mod ownership;
#[path = "service_manager/receipt.rs"]
mod receipt;
#[cfg(windows)]
#[path = "service_manager/stop_event.rs"]
pub(super) mod stop_event;
#[cfg(any(windows, test))]
#[path = "service_manager/windows_uninstall.rs"]
mod windows_uninstall;

#[path = "service_manager/resident.rs"]
pub(super) mod resident;
use manager::Manager;
use receipt::{Receipt, Registration};

pub(super) const USAGE: &str = "codeagent <service-install|service-start|service-status|service-stop|service-uninstall> --data-dir <absolute-path>";
const INSTALL_OPTIONS: &str = "service-install options: [--release-root <absolute-path>] [--bind <loopback:port>] [--profile <yaml>] [--model-address <loopback:port> --model <id> [--model-streaming true]] [--worker <plugin@version#sha256> | --worker-stateful <plugin@version#sha256> | --worker-stateful-text-tool <operation=plugin@version#sha256> | --worker-provider <plugin@version#sha256> | --worker-memory <plugin@version#sha256> | --worker-text-tool <operation=plugin@version#sha256> | --worker-stream-text-tool <operation=plugin@version#sha256> | --worker-executor <plugin@version#sha256>] [--wasm-text-tool <operation=plugin@version>]... [--wasm-memory <plugin@version>]";

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Action {
    Install,
    Start,
    Status,
    Stop,
    Uninstall,
}

impl Action {
    pub(super) fn parse(value: &OsStr) -> Option<Self> {
        match value.to_str()? {
            "service-install" => Some(Self::Install),
            "service-start" => Some(Self::Start),
            "service-status" => Some(Self::Status),
            "service-stop" => Some(Self::Stop),
            "service-uninstall" => Some(Self::Uninstall),
            _ => None,
        }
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
    let mut directory = data_dir.ok_or_else(invalid)?;
    if !directory.is_absolute() {
        return Err(invalid());
    }
    if action == Action::Install {
        if let Some(root) = release_root.as_deref() {
            ReleaseInstall::open_managed(root)?;
            directory = prospective_path(&directory)?;
            require_separate_directories(&path_string(&directory)?, &normalized_path(root)?)?;
        }
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&directory)?;
    }
    let directory = normalized_path(&directory)?;
    let id = identity(&directory);
    let manager = Manager::native(&id)?;
    // 同一目录的安装、启动与卸载请求串行处理。锁文件不参与运行时存储。
    let mut lifecycle = (action != Action::Status)
        .then(|| {
            codeagent_plugin_updates_and_operations::shared_host::HostOperation::acquire(
                Path::new(&directory),
                std::time::Duration::from_secs(30),
            )
        })
        .transpose()?;
    if action == Action::Install {
        if Receipt::new(Path::new(&directory)).load()?.is_none()
            && instance_lock_held(Path::new(&directory))?
        {
            return Err(io::Error::other(
                "stop the running instance before registering this data directory",
            ));
        }
        // PANIC-SAFETY: Install acquires the lifecycle operation above.
        let operation = lifecycle
            .as_mut()
            .expect("installation holds the lifecycle lock");
        let mut endpoint = match (operation.control().endpoint, bind) {
            (Some(expected), Some(requested)) if expected != requested => {
                return Err(io::Error::new(
                    io::ErrorKind::AddrNotAvailable,
                    "shared host endpoint conflicts with durable control",
                ));
            }
            (Some(expected), _) => expected,
            // PANIC-SAFETY: DEFAULT_BIND is a static socket address literal.
            (None, requested) => requested
                .unwrap_or_else(|| super::DEFAULT_BIND.parse().expect("valid default address")),
        };
        if !endpoint.ip().is_loopback() {
            return Err(invalid());
        }
        if endpoint.port() == 0 {
            endpoint = std::net::TcpListener::bind(endpoint)?.local_addr()?;
        }
        return install(
            &manager,
            &directory,
            &id,
            release_root.as_deref(),
            Some(endpoint),
            deployment,
            operation,
        );
    }
    let directory = Path::new(&directory);
    let receipt = Receipt::new(directory);
    let registration = receipt.load()?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "managed service receipt is missing; reinstall the same definition",
        )
    })?;
    if let Some(expected_root) = release_root
        && (!expected_root.is_absolute()
            || !release_root_matches(&expected_root, registration.release_root.as_deref())?)
    {
        return Err(ownership::mismatch());
    }
    let release = match registration.release_root.as_deref() {
        None => None,
        Some(root) => match ReleaseInstall::open_managed(root) {
            Ok(install) => Some(install),
            Err(error)
                if action == Action::Uninstall && error.kind() == io::ErrorKind::NotFound =>
            {
                // A previous uninstall may have unregistered the job and removed the release.
                None
            }
            Err(error) => return Err(error),
        },
    };
    let changing = matches!(action, Action::Stop | Action::Uninstall);
    if let Some(operation) = &mut lifecycle {
        if action == Action::Start {
            operation.set_running(true, None)?;
        }
        if changing {
            operation.set_running(false, None)?;
        }
    }
    let binding = release
        .as_ref()
        .filter(|_| action != Action::Status)
        .map(ReleaseInstall::lock_service_binding)
        .transpose()?;
    if let Some(binding) = &binding {
        binding.verify(directory)?;
    }
    let stop = release
        .as_ref()
        .filter(|_| changing)
        .map(ReleaseInstall::begin_service_stop)
        .transpose()?;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let removed = action == Action::Uninstall
            && registration.release_root.is_some()
            && manager.unix_registration_absent(&native_query)?;
        if !removed {
            manager.verify_execution(&registration.digest, &native_query)?;
            manager.apply(action, None, &native_command, &native_query)?;
        }
        if let Some(stop) = &stop {
            stop.wait(|| Ok(()))?;
        }
    }
    #[cfg(windows)]
    match action {
        Action::Uninstall => {
            windows_uninstall::uninstall(
                &manager,
                directory,
                &registration.digest,
                &native_command,
                &native_query,
                || stop_windows(&id, stop.as_ref()),
            )?;
            if stop.is_some() {
                stop_windows(&id, stop.as_ref())?;
            }
        }
        Action::Stop => {
            manager.verify_execution(&registration.digest, &native_query)?;
            manager.require_windows_task(&native_query)?;
            stop_windows(&id, stop.as_ref())?;
        }
        _ => {
            manager.verify_execution(&registration.digest, &native_query)?;
            manager.apply(action, None, &native_command, &native_query)?;
        }
    }
    if action == Action::Uninstall {
        if let Some(binding) = &binding {
            binding.unbind(directory)?;
        }
        receipt.remove(&registration)?;
    }
    if action == Action::Status {
        let status = core_bootstrap::StatusFile::new(directory).read()?;
        let payload = serde_json::json!({
            "registered": true,
            "instance_lock_held": instance_lock_held(directory)?,
            "last_state": status,
            "desktop_notification_delivery": core_bootstrap::desktop_notifications::read_status(directory).ok().flatten(),
        });
        serde_json::to_writer(io::stdout().lock(), &payload).map_err(io::Error::other)?;
        println!();
    }
    Ok(())
}

fn install(
    manager: &Manager,
    directory: &str,
    id: &str,
    release_root: Option<&Path>,
    bind: Option<SocketAddr>,
    deployment: deployment::DeploymentArguments,
    operation: &mut codeagent_plugin_updates_and_operations::shared_host::HostOperation,
) -> io::Result<()> {
    let release = release_root.map(ReleaseInstall::open_managed).transpose()?;
    let release_root = release_root.map(normalized_path).transpose()?;
    let binding = release
        .as_ref()
        .map(ReleaseInstall::lock_service_binding)
        .transpose()?;
    let data = Path::new(directory);
    let executable = if let Some(release) = &release {
        let root = release_root.as_deref().expect("managed release root");
        require_separate_directories(directory, root)?;
        normalized_path(&release.stable_launcher()?)?
    } else {
        normalized_path(&env::current_exe()?)?
    };
    let bind = bind.unwrap_or_else(|| super::DEFAULT_BIND.parse().expect("valid default address"));
    let (arguments, transport) = deployment.validate(directory, bind)?;
    let definition = super::service_definition::render_managed(
        &executable,
        directory,
        bind,
        id,
        &arguments,
        &transport,
        release_root.as_deref(),
    )?;
    let registration = Registration {
        digest: manager.definition_digest(&definition)?,
        release_root: release_root.map(PathBuf::from),
    };
    let receipt = Receipt::new(data);
    receipt.verify_existing(&registration)?;
    if let Some(binding) = &binding {
        binding.verify(data)?;
    }
    launch::provision(id)?;
    let receipt_existed = receipt.load()?.is_some();
    let binding_existed = binding
        .as_ref()
        .map(|binding| binding.data_directory())
        .transpose()?
        .flatten()
        .is_some();
    let mut platform_attempted = false;
    let staged = (|| {
        if let Some(binding) = &binding {
            binding.bind(data)?;
            // A retry can locate both receipts before the manager starts any process.
            receipt.publish(&registration)?;
        }
        platform_attempted = true;
        manager.install(
            &definition,
            &registration.digest,
            &native_command,
            &native_query,
        )
    })();
    if let Err(error) = staged {
        let adopted = if platform_attempted {
            manager.registration_adopted(&registration.digest, &native_query)?
        } else {
            false
        };
        if adopted {
            operation.bind_endpoint(bind)?;
            receipt.publish(&registration)?;
        } else {
            if !binding_existed
                && let Some(binding) = &binding
                && let Err(cleanup) = binding.unbind(data)
            {
                eprintln!("failed to release new service binding: {cleanup}");
            }
            if !receipt_existed
                && receipt.load().is_ok_and(|receipt| receipt.is_some())
                && let Err(cleanup) = receipt.remove(&registration)
            {
                eprintln!("failed to remove new service receipt: {cleanup}");
            }
        }
        return Err(error);
    }
    // An unadopted registration must leave a previously unbound directory reusable.
    operation.bind_endpoint(bind)?;
    receipt.publish(&registration)
}

fn release_root_matches(expected: &Path, registered: Option<&Path>) -> io::Result<bool> {
    match normalized_path(expected) {
        Ok(actual) => Ok(registered == Some(Path::new(&actual))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(registered == Some(expected)),
        Err(error) => Err(error),
    }
}

fn require_separate_directories(left: &str, right: &str) -> io::Result<()> {
    #[cfg(windows)]
    let (left, right) = (&left.to_lowercase(), &right.to_lowercase());
    let left = Path::new(left);
    let right = Path::new(right);
    if left.starts_with(right) || right.starts_with(left) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "service data and release directories must be separate",
        ));
    }
    Ok(())
}

fn prospective_path(path: &Path) -> io::Result<PathBuf> {
    let mut resolved = PathBuf::new();
    for part in path.components() {
        if part == Component::ParentDir {
            match fs::metadata(&resolved) {
                Ok(metadata) if metadata.is_dir() => {}
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::NotADirectory,
                        "a parent component of the service data path is not a directory",
                    ));
                }
                Err(error) => return Err(error),
            }
            resolved.pop();
            continue;
        }
        resolved.push(part.as_os_str());
        if matches!(part, Component::Normal(_)) {
            match fs::canonicalize(&resolved) {
                Ok(path) => resolved = path,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
    }
    Ok(resolved)
}

#[cfg(windows)]
fn stop_windows(
    id: &str,
    stop: Option<&codeagent_plugin_updates_and_operations::release_install::ServiceStop<'_>>,
) -> io::Result<()> {
    match stop {
        Some(stop) => {
            let mut name = None;
            stop.wait(|| {
                if name.is_none() {
                    name = Some(launch::load(id)?.stop_name(id));
                }
                stop_event::notify(name.as_deref().expect("loaded stop event name"))
            })
        }
        None => stop_event::stop(&launch::load(id)?.stop_name(id)),
    }
}

fn instance_lock_held(directory: &Path) -> io::Result<bool> {
    let file = match fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(directory.join("service.lock"))
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    match file.try_lock() {
        Ok(()) => Ok(false),
        Err(std::fs::TryLockError::WouldBlock) => Ok(true),
        Err(error) => Err(io::Error::from(error)),
    }
}

pub(super) fn identity(directory: &str) -> String {
    // 使用固定长度的摘要命名单元，在命令参数中不会引入路径语法。
    let canonical = if cfg!(windows) {
        directory.to_ascii_lowercase()
    } else {
        directory.to_owned()
    };
    hex::encode(&Sha256::digest(canonical.as_bytes())[..16])
}

pub(super) fn normalized_path(path: &Path) -> io::Result<String> {
    path_string(&fs::canonicalize(path)?)
}

fn path_string(path: &Path) -> io::Result<String> {
    let path = path.to_str().ok_or_else(invalid)?;
    #[cfg(windows)]
    let path = path.strip_prefix(r"\\?\").unwrap_or(path);
    Ok(path.to_owned())
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, USAGE)
}

fn native_command(program: &Path, args: &[&OsStr]) -> io::Result<bool> {
    // 不调用 shell，不把本机凭据或原生命令诊断写入普通输出。
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
}

fn native_query(program: &Path, args: &[&OsStr]) -> io::Result<Option<Vec<u8>>> {
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()?;
    Ok(output.status.success().then_some(output.stdout))
}

#[cfg(any(unix, test))]
fn install_definition(path: &Path, definition: &str) -> io::Result<bool> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = tempfile::NamedTempFile::new_in(path.parent().ok_or_else(invalid)?)?;
    file.write_all(definition.as_bytes())?;
    file.as_file().sync_all()?;
    match file.persist_noclobber(path) {
        Ok(_) => Ok(true),
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
            let metadata = fs::symlink_metadata(path)?;
            if metadata.is_file()
                && metadata.len() == definition.len() as u64
                && fs::read(path)? == definition.as_bytes()
            {
                Ok(false)
            } else {
                Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "service definition differs from the installed definition",
                ))
            }
        }
        Err(error) => Err(error.error),
    }
}

#[cfg(test)]
#[path = "../../tests/unit/cli/service_manager/tests.rs"]
mod tests;

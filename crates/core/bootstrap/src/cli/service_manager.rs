//! 管理当前用户的本机服务注册。

use sha2::{Digest, Sha256};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs,
    io::{self, Write},
    net::SocketAddr,
    path::{Path, PathBuf},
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

pub(super) const USAGE: &str = "codeagent-server <service-install|service-start|service-status|service-stop|service-uninstall> --data-dir <absolute-path>";
const INSTALL_OPTIONS: &str = "service-install options: [--bind <loopback:port>] [--profile <yaml>] [--model-address <loopback:port> --model <id> [--model-streaming true]] [--worker <plugin@version#sha256> | --worker-stateful <plugin@version#sha256> | --worker-stateful-text-tool <operation=plugin@version#sha256> | --worker-provider <plugin@version#sha256> | --worker-memory <plugin@version#sha256> | --worker-text-tool <operation=plugin@version#sha256> | --worker-stream-text-tool <operation=plugin@version#sha256> | --worker-executor <plugin@version#sha256>] [--wasm-text-tool <operation=plugin@version>]... [--wasm-memory <plugin@version>]";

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
    if action == Action::Install {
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
    let _lifecycle_lock = (action != Action::Status)
        .then(|| {
            let file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(Path::new(&directory).join("service-lifecycle.lock"))?;
            file.try_lock()?;
            Ok::<_, io::Error>(file)
        })
        .transpose()?;
    let receipt = receipt::Receipt::new(Path::new(&directory));
    if action == Action::Install {
        if receipt.load()?.is_none() && instance_lock_held(Path::new(&directory))? {
            return Err(io::Error::other(
                "stop the running instance before registering this data directory",
            ));
        }
        let executable = normalized_path(&env::current_exe()?)?;
        let bind =
            bind.unwrap_or_else(|| super::DEFAULT_BIND.parse().expect("valid default address"));
        let (arguments, transport) = deployment.validate(&directory, bind)?;
        let definition = super::service_definition::render_managed(
            &executable,
            &directory,
            bind,
            &id,
            &arguments,
            &transport,
        )?;
        let expected = manager.definition_digest(&definition)?;
        receipt.verify_existing(&expected)?;
        launch::provision(&id)?;
        manager.install(&definition, &expected, &native_command, &native_query)?;
        return receipt.publish(&expected);
    }
    let expected = receipt.load()?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "managed service receipt is missing; reinstall the same definition",
        )
    })?;
    #[cfg(windows)]
    if action == Action::Uninstall {
        return windows_uninstall::uninstall(
            &manager,
            Path::new(&directory),
            &expected,
            &native_command,
            &native_query,
            || stop_event::stop(&launch::load(&id)?.stop_name(&id)),
        );
    }
    manager.verify_execution(&expected, &native_query)?;
    #[cfg(windows)]
    if action == Action::Stop {
        manager.require_windows_task(&native_query)?;
        stop_event::stop(&launch::load(&id)?.stop_name(&id))?;
        return Ok(());
    }
    manager.apply(action, None, &native_command, &native_query)?;
    if action == Action::Uninstall {
        receipt.remove(&expected)?;
    }
    if action == Action::Status {
        let directory = Path::new(&directory);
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
    let path = fs::canonicalize(path)?;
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

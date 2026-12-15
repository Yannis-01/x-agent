//! 本机用户服务管理的业务实现。
//!
//! 负责平台注册、收据、归属核验与生命周期编排；命令行解析、控制台输出和
//! 宿主凭据由调用方注入。

use crate::{
    release_install::{ReleaseInstall, ServiceStop},
    service_definition,
    shared_host::HostOperation,
};
use sha2::{Digest, Sha256};
#[cfg(any(unix, test))]
use std::io::Write;
use std::{
    env,
    ffi::OsStr,
    fs, io,
    net::{IpAddr, SocketAddr},
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
};

mod manager;
mod ownership;
mod receipt;
pub mod resident;
#[cfg(windows)]
pub mod stop_event;
#[cfg(any(windows, test))]
mod windows_uninstall;

use manager::Manager;
use receipt::{Receipt, Registration};
pub use resident::{ResidentHost, ResidentRequest};

/// 本机服务的生命周期动作。
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Action {
    Install,
    Start,
    Status,
    Stop,
    Uninstall,
}

/// 宿主解析后的用户目录，用于定位平台注册文件。
#[derive(Clone, Default)]
pub struct NativePaths {
    pub home: Option<PathBuf>,
    pub xdg_config_home: Option<PathBuf>,
}

/// 宿主必须提供的能力；实现不得依赖命令行类型。
pub trait Host {
    /// 返回与命令行用法一致的参数错误。
    fn invalid(&self) -> io::Error;
    /// 返回当前用户的平台目录。
    fn native_paths(&self) -> NativePaths;
    /// 为托管服务准备启动凭据。
    fn provision_launch(&self, id: &str) -> io::Result<()>;
    /// 返回 Windows 排空事件名，仅在 Windows 上调用。
    fn stop_event_name(&self, id: &str) -> io::Result<String>;
}

/// 已通过宿主 Profile 校验的启动参数。
pub struct Deployment {
    pub arguments: Vec<String>,
    pub allowed_bind: Vec<IpAddr>,
}

/// 安装请求；数据目录由业务实现创建并规范化。
pub struct InstallOptions<'a> {
    pub data_dir: &'a Path,
    pub release_root: Option<&'a Path>,
    pub bind: Option<SocketAddr>,
    pub default_bind: SocketAddr,
    pub deployment: &'a dyn Fn(&str, SocketAddr) -> io::Result<Deployment>,
}

/// 安装或修复当前用户的服务注册。
pub fn install(options: InstallOptions<'_>, host: &dyn Host) -> io::Result<()> {
    let InstallOptions {
        data_dir,
        release_root,
        bind,
        default_bind,
        deployment,
    } = options;
    let mut directory = data_dir.to_path_buf();
    if let Some(root) = release_root {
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
    let directory = normalized_path(&directory)?;
    // 同一目录的安装、启动与卸载请求串行处理。锁文件不参与运行时存储。
    let mut operation = lock(&directory)?;
    let data = Path::new(&directory);
    if Receipt::new(data).load()?.is_none() && instance_lock_held(data)? {
        return Err(io::Error::other(
            "stop the running instance before registering this data directory",
        ));
    }
    // 省略 --bind 时沿用持久端点。仅新目录允许动态选端口。
    let mut endpoint = match (operation.control().endpoint, bind) {
        (Some(expected), Some(requested)) if expected != requested => {
            return Err(io::Error::new(
                io::ErrorKind::AddrNotAvailable,
                "shared host endpoint conflicts with durable control",
            ));
        }
        (Some(expected), _) => expected,
        (None, requested) => requested.unwrap_or(default_bind),
    };
    if !endpoint.ip().is_loopback() {
        return Err(host.invalid());
    }
    if endpoint.port() == 0 {
        endpoint = std::net::TcpListener::bind(endpoint)?.local_addr()?;
    }
    install_registration(
        &directory,
        release_root,
        endpoint,
        deployment,
        host,
        &mut operation,
    )
}

/// 启动已注册的服务。
pub fn start(data_dir: &Path, release_root: Option<&Path>, host: &dyn Host) -> io::Result<()> {
    lifecycle(Action::Start, data_dir, release_root, host).map(drop)
}

/// 查询已注册的服务，返回规范化后的数据目录。
pub fn status(
    data_dir: &Path,
    release_root: Option<&Path>,
    host: &dyn Host,
) -> io::Result<PathBuf> {
    lifecycle(Action::Status, data_dir, release_root, host)
}

/// 停止已注册的服务。
pub fn stop(data_dir: &Path, release_root: Option<&Path>, host: &dyn Host) -> io::Result<()> {
    lifecycle(Action::Stop, data_dir, release_root, host).map(drop)
}

/// 卸载已注册的服务。
pub fn uninstall(data_dir: &Path, release_root: Option<&Path>, host: &dyn Host) -> io::Result<()> {
    lifecycle(Action::Uninstall, data_dir, release_root, host).map(drop)
}

fn install_registration(
    directory: &str,
    release_root: Option<&Path>,
    bind: SocketAddr,
    deployment: &dyn Fn(&str, SocketAddr) -> io::Result<Deployment>,
    host: &dyn Host,
    operation: &mut HostOperation,
) -> io::Result<()> {
    let id = identity(directory);
    let manager = Manager::native(&id, &host.native_paths())?;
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
    let deployment = deployment(directory, bind)?;
    let definition = service_definition::render_managed(
        &executable,
        directory,
        bind,
        &deployment.allowed_bind,
        &id,
        &deployment.arguments,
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
    host.provision_launch(&id)?;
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
    // 平台未接管的失败安装不得占用原本空闲的端点。
    operation.bind_endpoint(bind)?;
    receipt.publish(&registration)
}

fn lifecycle(
    action: Action,
    data_dir: &Path,
    release_root: Option<&Path>,
    host: &dyn Host,
) -> io::Result<PathBuf> {
    let directory = normalized_path(data_dir)?;
    let id = identity(&directory);
    let manager = Manager::native(&id, &host.native_paths())?;
    // 同一目录的安装、启动与卸载请求串行处理。锁文件不参与运行时存储。
    let mut operation = (action != Action::Status)
        .then(|| lock(&directory))
        .transpose()?;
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
    let binding = release
        .as_ref()
        .filter(|_| action != Action::Status)
        .map(ReleaseInstall::lock_service_binding)
        .transpose()?;
    if let Some(binding) = &binding {
        binding.verify(directory)?;
    }
    if let Some(operation) = &mut operation {
        operation.set_running(action == Action::Start, None)?;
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
                || stop_windows(host, &id, stop.as_ref()),
            )?;
            if stop.is_some() {
                stop_windows(host, &id, stop.as_ref())?;
            }
        }
        Action::Stop => {
            manager.verify_execution(&registration.digest, &native_query)?;
            manager.require_windows_task(&native_query)?;
            stop_windows(host, &id, stop.as_ref())?;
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
    Ok(directory.to_path_buf())
}

#[cfg(windows)]
fn stop_windows(host: &dyn Host, id: &str, stop: Option<&ServiceStop<'_>>) -> io::Result<()> {
    match stop {
        Some(stop) => {
            let mut name = None;
            stop.wait(|| {
                if name.is_none() {
                    name = Some(host.stop_event_name(id)?);
                }
                stop_event::notify(name.as_deref().expect("loaded stop event name"))
            })
        }
        None => stop_event::stop(&host.stop_event_name(id)?),
    }
}

fn lock(directory: &str) -> io::Result<HostOperation> {
    HostOperation::acquire(Path::new(directory), std::time::Duration::from_secs(30))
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

/// 判断数据目录中的实例锁是否被持有。
pub fn instance_lock_held(directory: &Path) -> io::Result<bool> {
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

/// 由数据目录生成稳定的服务单元标识。
pub fn identity(directory: &str) -> String {
    // 使用固定长度的摘要命名单元，在命令参数中不会引入路径语法。
    let canonical = if cfg!(windows) {
        directory.to_ascii_lowercase()
    } else {
        directory.to_owned()
    };
    hex::encode(&Sha256::digest(canonical.as_bytes())[..16])
}

/// 规范化本地路径，返回可用于平台定义的字符串。
pub fn normalized_path(path: &Path) -> io::Result<String> {
    path_string(&fs::canonicalize(path)?)
}

fn path_string(path: &Path) -> io::Result<String> {
    let path = path.to_str().ok_or_else(invalid)?;
    #[cfg(windows)]
    let path = path.strip_prefix(r"\\?\").unwrap_or(path);
    Ok(path.to_owned())
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "invalid service manager request",
    )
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
#[path = "../../tests/unit/service_manager/tests.rs"]
mod tests;

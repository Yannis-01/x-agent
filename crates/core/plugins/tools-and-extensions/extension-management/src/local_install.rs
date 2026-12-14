//! 可信本机启动器在服务停止时安装或撤销已签名的 ZIP。
//!
//! 数据目录实例锁与 bootstrap 的 `service.lock` 协议一致：离线命令在服务停止后
//! 独占数据目录，避免与运行中的服务并发写入插件库。

use crate::{
    HostCompatibility, InstallReport, InstallationError, PluginInstallationStore, PluginPackagePin,
    RevokedPluginVersion, TrustedKeyRing, VerificationError, ZipPackageError,
};
use std::{fs, io, path::Path};

/// 供可信本机启动器在服务停止时安装已签名的 ZIP。
pub fn install_local_plugin(
    data_dir: &Path,
    package: &Path,
    trust: &TrustedKeyRing,
) -> io::Result<InstallReport> {
    let _lock = lock_data_dir(data_dir)
        .map_err(|error| io::Error::new(error.kind(), "data directory is in use or unavailable"))?;
    let store = open_local_plugin_store(data_dir).map_err(|error| {
        io::Error::new(error.kind(), "could not open plugin installation store")
    })?;
    store
        .install_signed_file(package, trust)
        .map_err(install_error)
}

/// 服务停止后由本机操作者撤销精确签名包。离线入口只更新插件库，不打开或迁移主数据库。
pub fn revoke_local_plugin(
    data_dir: &Path,
    plugin_id: &str,
    pin: &PluginPackagePin,
    reason: &str,
    trust: &TrustedKeyRing,
) -> io::Result<RevokedPluginVersion> {
    let _lock = lock_data_dir(data_dir)
        .map_err(|error| io::Error::new(error.kind(), "data directory is in use or unavailable"))?;
    let store = open_local_plugin_store(data_dir).map_err(|error| {
        io::Error::new(error.kind(), "could not open plugin installation store")
    })?;
    store
        .revoke_installed(plugin_id, pin, reason, trust)
        .map_err(install_error)
}

/// 打开数据目录下的插件安装库。调用方须持有服务实例锁；Windows 安装目录继承
/// 用户专用数据目录的 ACL。
pub fn open_local_plugin_store(data_dir: &Path) -> io::Result<PluginInstallationStore> {
    let root = data_dir.join("plugins");
    #[cfg(unix)]
    let directory = {
        use std::os::unix::fs::DirBuilderExt;
        let mut directory = fs::DirBuilder::new();
        directory.mode(0o700);
        directory
    };
    #[cfg(not(unix))]
    let directory = fs::DirBuilder::new();
    match directory.create(&root) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    PluginInstallationStore::open(root, HostCompatibility::default()).map_err(io::Error::other)
}

fn lock_data_dir(data_dir: &Path) -> io::Result<fs::File> {
    create_data_dir(data_dir)?;
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(data_dir.join("service.lock"))?;
    // 进程退出时操作系统释放实例锁，锁文件可以留作下一次启动使用。
    file.try_lock().map_err(io::Error::from)?;
    Ok(file)
}

fn create_data_dir(data_dir: &Path) -> io::Result<()> {
    let mut directory = fs::DirBuilder::new();
    directory.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        directory.mode(0o700);
    }
    directory.create(data_dir)
}

fn install_error(error: InstallationError) -> io::Error {
    use io::ErrorKind::{AlreadyExists, InvalidData, Other};

    // 不在离线入口回显未验证的 Manifest、ZIP 条目名称或文件系统路径。
    let (kind, message) = match error {
        InstallationError::Package(ZipPackageError::Archive(_)) => {
            (InvalidData, "invalid ZIP archive")
        }
        InstallationError::Package(ZipPackageError::LimitExceeded) => {
            (InvalidData, "plugin ZIP exceeds its byte or entry limit")
        }
        InstallationError::Package(ZipPackageError::Verification(
            VerificationError::UnknownKey(_) | VerificationError::InvalidSignature,
        )) => (InvalidData, "plugin ZIP signature is untrusted"),
        InstallationError::Package(_) => (InvalidData, "plugin ZIP failed validation"),
        InstallationError::IncompatibleHost(_) => {
            (InvalidData, "plugin ZIP is incompatible with this host")
        }
        InstallationError::DestinationConflict => (
            AlreadyExists,
            "a different package already occupies this plugin version",
        ),
        InstallationError::InvalidInstallation => {
            (InvalidData, "existing plugin installation is corrupt")
        }
        InstallationError::Revoked => (
            InvalidData,
            "this plugin version has been permanently revoked",
        ),
        InstallationError::InvalidRevocation => {
            (InvalidData, "plugin revocation ledger is corrupt")
        }
        InstallationError::RevocationConflict => (
            InvalidData,
            "revocation does not match the installed plugin package or original reason",
        ),
        InstallationError::Io(error) => (error.kind(), "could not read or store the plugin ZIP"),
        InstallationError::InvalidRoot | InstallationError::Receipt(_) => {
            (Other, "could not publish the plugin installation")
        }
    };
    io::Error::new(kind, message)
}

#[cfg(test)]
#[path = "../tests/unit/local_install/tests.rs"]
mod tests;

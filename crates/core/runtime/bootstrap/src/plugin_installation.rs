//! 本机清单与离线安装共用的插件安装库。

use crate::service::lock_data_dir;
use codeagent_plugin_extension_management::{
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
    let store = open_store(data_dir).map_err(|error| {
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
    let store = open_store(data_dir).map_err(|error| {
        io::Error::new(error.kind(), "could not open plugin installation store")
    })?;
    store
        .revoke_installed(plugin_id, pin, reason, trust)
        .map_err(install_error)
}

/// 调用方须持有服务实例锁。Windows 安装目录继承用户专用数据目录的 ACL。
pub(crate) fn open_store(data_dir: &Path) -> io::Result<PluginInstallationStore> {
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

fn install_error(error: InstallationError) -> io::Error {
    use io::ErrorKind::{AlreadyExists, InvalidData, Other};

    // 不在 CLI 中回显未验证的 Manifest、ZIP 条目名称或文件系统路径。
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

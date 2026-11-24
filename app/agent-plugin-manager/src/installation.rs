//! 本地签名插件包的独立持久安装边界。授权与路由由应用层处理。

use crate::{
    HostCompatibility, HostCompatibilityError, RuntimeKind, TrustedKeyRing, VerifiedPluginPackage,
    ZipPackageError, package::MAX_ZIP_PACKAGE_BYTES, verify_zip_package,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicUsize;
use thiserror::Error;

mod activation;
mod filesystem;
mod inventory;
mod revocation;

pub use activation::{
    ActivationError, PluginActivation, PluginActivationMigration, PluginActivationProof,
    PluginPackagePin,
};
use filesystem::{
    PackageLayout, ensure_directory, open_published_file, publish_no_replace, sync_directory,
};
pub use inventory::{
    InstallDiagnostic, InstallDiagnosticKind, InstallRevocationInfo, InstalledPluginEntry,
    InstalledPluginList,
};
pub use revocation::{PluginRevocationMode, RevokedPluginVersion};

const ARCHIVE_NAME: &str = "package.zip";
const VERSION_DIRECTORY_PREFIX: &str = "plugin-";

#[derive(Debug, Error)]
pub enum InstallationError {
    #[error(transparent)]
    Package(#[from] ZipPackageError),
    #[error(transparent)]
    IncompatibleHost(#[from] HostCompatibilityError),
    #[error("installation root must be an existing private directory")]
    InvalidRoot,
    #[error("another package or directory already occupies this plugin version")]
    DestinationConflict,
    #[error("installed package, receipt or extracted files are inconsistent")]
    InvalidInstallation,
    #[error("the installed plugin version has been permanently revoked")]
    Revoked,
    #[error("persisted plugin revocation is not valid")]
    InvalidRevocation,
    #[error("plugin revocation must match the exact installed package and original reason")]
    RevocationConflict,
    #[error("plugin installation storage failed: {0}")]
    Io(#[from] io::Error),
    #[error("unable to encode the installation receipt: {0}")]
    Receipt(#[from] serde_json::Error),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InstallDisposition {
    Installed,
    AlreadyInstalled,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallSource {
    LocalSignedZip,
}

/// 签名登记的可审计数据，宿主可将它写入管理操作审计。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct InstallReceipt {
    pub receipt_version: u32,
    pub source: InstallSource,
    pub plugin_id: String,
    pub version: String,
    pub publisher_id: String,
    pub key_id: String,
    pub runtime_kind: RuntimeKind,
    pub target_platforms: Vec<String>,
    pub manifest_sha256: String,
    pub package_sha256: String,
    pub signature_sha256: String,
    pub artifact_sha256: String,
}

impl From<&VerifiedPluginPackage> for InstallReceipt {
    fn from(package: &VerifiedPluginPackage) -> Self {
        let plugin = package.plugin();
        let manifest = &plugin.manifest;
        Self {
            receipt_version: 1,
            source: InstallSource::LocalSignedZip,
            plugin_id: manifest.plugin_id.clone(),
            version: manifest.plugin_version.clone(),
            publisher_id: manifest.publisher_id.clone(),
            key_id: manifest.key_id.clone(),
            runtime_kind: manifest.runtime_kind.clone(),
            target_platforms: manifest.target_platforms.clone(),
            manifest_sha256: package.manifest_sha256().to_owned(),
            package_sha256: package.package_sha256().to_owned(),
            signature_sha256: package.signature_sha256().to_owned(),
            artifact_sha256: plugin.artifact_sha256.clone(),
        }
    }
}

#[derive(Debug)]
pub struct InstallReport {
    pub disposition: InstallDisposition,
    pub path: PathBuf,
    pub receipt: InstallReceipt,
}

/// 版本目录只在文件和收据准备完成后发布。调用方应使用服务账号独占的安装根。
#[derive(Debug)]
pub struct PluginInstallationStore {
    root: PathBuf,
    host: HostCompatibility,
    observed_revocations: revocation::ObservedRevocations,
    revocation_write_intents: AtomicUsize,
}

impl PluginInstallationStore {
    pub fn open(
        root: impl AsRef<Path>,
        host: HostCompatibility,
    ) -> Result<Self, InstallationError> {
        // 去除末尾分隔符，避免文件系统将链接加分隔符解释为目标目录。
        let root: PathBuf = root.as_ref().components().collect();
        match ensure_directory(&root) {
            Ok(()) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::InvalidData | io::ErrorKind::NotFound
                ) =>
            {
                return Err(InstallationError::InvalidRoot);
            }
            Err(error) => return Err(error.into()),
        }
        let root = root.canonicalize()?;
        Ok(Self {
            root,
            host,
            observed_revocations: Default::default(),
            revocation_write_intents: AtomicUsize::new(0),
        })
    }

    /// 校验签名与宿主兼容性，再原子安装已验证的数据。
    pub fn install_signed_package(
        &self,
        bytes: &[u8],
        trust_root: &TrustedKeyRing,
    ) -> Result<InstallReport, InstallationError> {
        let package = self.verify_for_host(bytes, trust_root)?;
        let receipt = InstallReceipt::from(&package);
        self.require_not_revoked(&receipt.plugin_id, &receipt.version)?;
        let path = self.version_path(&receipt.plugin_id, &receipt.version);
        let receipt_bytes = encode_receipt(&receipt)?;
        let layout = PackageLayout::new(bytes, &receipt_bytes, &package)?;
        ensure_directory(&self.root)?;
        let disposition = if path_exists(&path)? {
            compare_installation(&path, &layout)?
        } else {
            self.stage_and_publish(&path, &layout)?
        };
        Ok(InstallReport {
            disposition,
            path,
            receipt,
        })
    }

    /// 从普通文件读取有大小上限的包，按与内存安装相同的规则验证和发布。
    pub fn install_signed_file(
        &self,
        path: &Path,
        trust_root: &TrustedKeyRing,
    ) -> Result<InstallReport, InstallationError> {
        let bytes = read_signed_archive(path)?;
        self.install_signed_package(&bytes, trust_root)
    }

    /// 重启后用当前信任根重验原始 ZIP，同时检查解包内容和签名收据。
    pub fn load_verified(
        &self,
        plugin_id: &str,
        version: &str,
        trust_root: &TrustedKeyRing,
    ) -> Result<VerifiedPluginPackage, InstallationError> {
        self.require_not_revoked(plugin_id, version)?;
        self.inspect_verified(plugin_id, version, trust_root)
    }

    fn inspect_verified(
        &self,
        plugin_id: &str,
        version: &str,
        trust_root: &TrustedKeyRing,
    ) -> Result<VerifiedPluginPackage, InstallationError> {
        ensure_directory(&self.root)?;
        let path = self.version_path(plugin_id, version);
        let (package, receipt) = self.verify_published_package(&path, trust_root)?;
        if receipt.plugin_id != plugin_id || receipt.version != version {
            return Err(InstallationError::InvalidInstallation);
        }
        Ok(package)
    }

    fn verify_published_package(
        &self,
        path: &Path,
        trust_root: &TrustedKeyRing,
    ) -> Result<(VerifiedPluginPackage, InstallReceipt), InstallationError> {
        let installed = self.inspect_signed_installation(path, trust_root)?;
        self.host.check(&installed.0.plugin().manifest)?;
        Ok(installed)
    }

    fn inspect_signed_installation(
        &self,
        path: &Path,
        trust_root: &TrustedKeyRing,
    ) -> Result<(VerifiedPluginPackage, InstallReceipt), InstallationError> {
        ensure_directory(path)?;
        let bytes = read_signed_archive(&path.join(ARCHIVE_NAME))?;
        let package = verify_zip_package(&bytes, trust_root)?;
        let receipt = InstallReceipt::from(&package);
        if self.version_path(&receipt.plugin_id, &receipt.version) != path {
            return Err(InstallationError::InvalidInstallation);
        }
        let receipt_bytes = encode_receipt(&receipt)?;
        PackageLayout::new(&bytes, &receipt_bytes, &package)?.check(path)?;
        Ok((package, receipt))
    }

    fn verify_for_host(
        &self,
        bytes: &[u8],
        trust_root: &TrustedKeyRing,
    ) -> Result<VerifiedPluginPackage, InstallationError> {
        let package = verify_zip_package(bytes, trust_root)?;
        self.host.check(&package.plugin().manifest)?;
        Ok(package)
    }

    fn version_path(&self, plugin_id: &str, version: &str) -> PathBuf {
        self.root.join(self.version_key(plugin_id, version))
    }

    fn version_key(&self, plugin_id: &str, version: &str) -> String {
        // Manifest 标识参与目录键计算，永远不作为文件路径解释。
        let mut digest = Sha256::new();
        digest.update(b"codeagent-plugin-install-v1");
        digest.update((plugin_id.len() as u64).to_be_bytes());
        digest.update(plugin_id.as_bytes());
        digest.update(version.as_bytes());
        format!(
            "{VERSION_DIRECTORY_PREFIX}{}",
            hex::encode(digest.finalize())
        )
    }

    fn stage_and_publish(
        &self,
        path: &Path,
        layout: &PackageLayout<'_>,
    ) -> Result<InstallDisposition, InstallationError> {
        let mut builder = tempfile::Builder::new();
        builder.prefix(".install-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let staging = builder.tempdir_in(&self.root)?;
        layout.write(staging.path())?;
        match publish_no_replace(staging.path(), path) {
            Ok(()) => {
                // 路径已移动，暂存对象不再拥有该路径的清理责任。
                let _previous_path = staging.keep();
                sync_directory(&self.root)?;
                Ok(InstallDisposition::Installed)
            }
            Err(_) if path_exists(path)? => compare_installation(path, layout),
            Err(error) => Err(error.into()),
        }
    }
}

fn read_signed_archive(path: &Path) -> Result<Vec<u8>, InstallationError> {
    let archive = open_published_file(path)?;
    if archive.metadata()?.len() > MAX_ZIP_PACKAGE_BYTES {
        return Err(ZipPackageError::LimitExceeded.into());
    }
    let mut bytes = Vec::new();
    // 文件在读取期间可能增长，仍需限制读取量并拒绝超限包。
    archive
        .take(MAX_ZIP_PACKAGE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_ZIP_PACKAGE_BYTES {
        return Err(ZipPackageError::LimitExceeded.into());
    }
    Ok(bytes)
}

fn path_exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn encode_receipt(receipt: &InstallReceipt) -> Result<Vec<u8>, serde_json::Error> {
    let mut bytes = serde_json::to_vec_pretty(receipt)?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn compare_installation(
    path: &Path,
    layout: &PackageLayout<'_>,
) -> Result<InstallDisposition, InstallationError> {
    // 独立校验原包，区分同版本的其他包和同一个包的解包损坏。
    ensure_directory(path).map_err(if_invalid_as_conflict)?;
    if !layout
        .archive_matches(path)
        .map_err(if_invalid_as_conflict)?
    {
        return Err(InstallationError::DestinationConflict);
    }
    layout.check(path)?;
    Ok(InstallDisposition::AlreadyInstalled)
}

fn if_invalid_as_conflict(error: io::Error) -> InstallationError {
    if matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::InvalidData
    ) {
        InstallationError::DestinationConflict
    } else {
        error.into()
    }
}

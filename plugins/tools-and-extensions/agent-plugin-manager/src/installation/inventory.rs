//! 已发布插件版本的只读清单与脱敏诊断。

use super::filesystem::ensure_directory;
use super::{InstallReceipt, InstallationError, PluginInstallationStore, VERSION_DIRECTORY_PREFIX};
use crate::{PluginManifest, TrustedKeyRing, VerificationError, ZipPackageError};
use serde::Serialize;
use std::{fs, io};

#[derive(Debug, Default, Eq, PartialEq, Serialize)]
pub struct InstalledPluginList {
    pub verified: Vec<InstalledPluginEntry>,
    pub rejected: Vec<InstallDiagnostic>,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct InstalledPluginEntry {
    pub receipt: InstallReceipt,
    pub manifest: PluginManifest,
}

/// 目录键不含本地路径，失败原因使用稳定编码。
#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct InstallDiagnostic {
    pub directory_key: String,
    pub kind: InstallDiagnosticKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revocation: Option<InstallRevocationInfo>,
}

/// 已验签后发布的撤销身份，可公开查询。原原因和本地路径保留在审计域。
#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct InstallRevocationInfo {
    pub plugin_id: String,
    pub version: String,
    pub package_sha256: String,
    pub revoked_at_unix_seconds: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallDiagnosticKind {
    UntrustedSignature,
    InvalidPackage,
    IncompatibleHost,
    CorruptInstallation,
    Unavailable,
    Revoked,
}

impl PluginInstallationStore {
    /// 使用当前信任根重验已发布版本。未完成的暂存目录不会进入清单。
    ///
    /// 每次仅持有一个包的内容，返回主体只有清单与收据。校验失败的目录保留原状，
    /// 只从有效清单排除并生成诊断。
    pub fn list_verified(
        &self,
        trust_root: &TrustedKeyRing,
    ) -> Result<InstalledPluginList, InstallationError> {
        self.list_verified_bounded(trust_root, usize::MAX)
            .map(|(list, _)| list)
    }

    /// 诊断构包只允许校验有限数量的候选版本，截断时明确报告。
    pub fn list_verified_bounded(
        &self,
        trust_root: &TrustedKeyRing,
        limit: usize,
    ) -> Result<(InstalledPluginList, bool), InstallationError> {
        self.list_published(trust_root, limit, true)
    }

    /// 只有完整验签的已发布包进入历史安装审计。宿主不兼容只影响后续装载。
    pub fn list_signed_install_receipts(
        &self,
        trust_root: &TrustedKeyRing,
    ) -> Result<Vec<InstallReceipt>, InstallationError> {
        let (list, _) = self.list_published(trust_root, usize::MAX, false)?;
        Ok(list
            .verified
            .into_iter()
            .map(|entry| entry.receipt)
            .collect())
    }

    fn list_published(
        &self,
        trust_root: &TrustedKeyRing,
        limit: usize,
        check_host: bool,
    ) -> Result<(InstalledPluginList, bool), InstallationError> {
        ensure_directory(&self.root)?;
        let mut list = InstalledPluginList::default();
        let mut truncated = false;
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let Ok(directory_key) = entry.file_name().into_string() else {
                continue;
            };
            if !is_version_directory(&directory_key) {
                continue;
            }
            if list.verified.len() + list.rejected.len() == limit {
                truncated = true;
                break;
            }
            let result = match self.revocation_for_key(&directory_key) {
                Ok(Some(record)) => {
                    list.rejected.push(InstallDiagnostic {
                        directory_key,
                        kind: InstallDiagnosticKind::Revoked,
                        revocation: Some(InstallRevocationInfo {
                            plugin_id: record.receipt.plugin_id,
                            version: record.receipt.version,
                            package_sha256: record.receipt.package_sha256,
                            revoked_at_unix_seconds: record.revoked_at_unix_seconds,
                        }),
                    });
                    continue;
                }
                Ok(None) if check_host => self.verify_published_package(&entry.path(), trust_root),
                Ok(None) => self.inspect_signed_installation(&entry.path(), trust_root),
                Err(error) => Err(error),
            };
            match result {
                Ok((package, receipt)) => list.verified.push(InstalledPluginEntry {
                    receipt,
                    manifest: package.plugin().manifest.clone(),
                }),
                Err(error) => list.rejected.push(InstallDiagnostic {
                    directory_key,
                    kind: InstallDiagnosticKind::from(&error),
                    revocation: None,
                }),
            }
        }
        list.verified.sort_by(|left, right| {
            (&left.receipt.plugin_id, &left.receipt.version)
                .cmp(&(&right.receipt.plugin_id, &right.receipt.version))
        });
        list.rejected
            .sort_by(|left, right| left.directory_key.cmp(&right.directory_key));
        Ok((list, truncated))
    }
}

fn is_version_directory(directory_key: &str) -> bool {
    directory_key
        .strip_prefix(VERSION_DIRECTORY_PREFIX)
        .is_some_and(|hash| {
            hash.len() == 64
                && hash
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        })
}

impl From<&InstallationError> for InstallDiagnosticKind {
    fn from(error: &InstallationError) -> Self {
        match error {
            InstallationError::Revoked => Self::Revoked,
            InstallationError::Package(ZipPackageError::Verification(
                VerificationError::UnknownKey(_) | VerificationError::InvalidSignature,
            )) => Self::UntrustedSignature,
            InstallationError::Package(_) => Self::InvalidPackage,
            InstallationError::IncompatibleHost(_) => Self::IncompatibleHost,
            InstallationError::Io(error)
                if !matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::InvalidData
                ) =>
            {
                Self::Unavailable
            }
            _ => Self::CorruptInstallation,
        }
    }
}

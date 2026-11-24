//! 认证证据固定已验签工件和当前评审环境，原始锁定文件不进入回执。

use super::{CertificationError, RecertificationReason, checksum, valid_digest};
use crate::{
    HostCompatibility, InstallReceipt, PluginManifest, RuntimeKind, VerifiedPluginPackage,
};
use semver::Version;
use serde::{Deserialize, Serialize};

const MAX_LOCK_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CertificationRisk {
    Low,
    Medium,
    High,
    Critical,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CertificationSubject {
    artifact: ArtifactIdentity,
    environment: Environment,
    permissions_sha256: String,
    risk: CertificationRisk,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct ArtifactIdentity {
    plugin_id: String,
    plugin_version: String,
    plugin_key_id: String,
    manifest_sha256: String,
    package_sha256: String,
    signature_sha256: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Environment {
    dependency_lock_sha256: String,
    runtime_lock_sha256: String,
    host_api: String,
    protocol: String,
    target: String,
    runtime: RuntimeKind,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CertificationReport {
    pub format_version: u8,
    pub report_id: String,
    pub subject: CertificationSubject,
    pub checks: CertificationChecks,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CertificationChecks {
    pub manifest_signature_and_protocol: bool,
    pub permission_isolation: bool,
    pub locked_dependency_review: bool,
    pub runtime_invocation: bool,
    pub fault_recovery: bool,
}

impl CertificationChecks {
    pub(super) fn passed(&self) -> bool {
        self.manifest_signature_and_protocol
            && self.permission_isolation
            && self.locked_dependency_review
            && self.runtime_invocation
            && self.fault_recovery
    }
}

impl CertificationSubject {
    pub fn from_verified_package(
        package: &VerifiedPluginPackage,
        host: &HostCompatibility,
        dependency_lock: &[u8],
        runtime_lock: &[u8],
        risk: CertificationRisk,
    ) -> Result<Self, CertificationError> {
        let manifest = &package.plugin().manifest;
        host.check(manifest)
            .map_err(|_| CertificationError::IncompatibleHost)?;
        if risk < minimum_risk(manifest) {
            return Err(CertificationError::RiskTooLow);
        }
        let receipt = InstallReceipt::from(package);
        let subject = Self {
            artifact: ArtifactIdentity {
                plugin_id: receipt.plugin_id,
                plugin_version: receipt.version,
                plugin_key_id: receipt.key_id,
                manifest_sha256: receipt.manifest_sha256,
                package_sha256: receipt.package_sha256,
                signature_sha256: receipt.signature_sha256,
            },
            environment: Environment {
                dependency_lock_sha256: lock_digest(dependency_lock)?,
                runtime_lock_sha256: lock_digest(runtime_lock)?,
                host_api: host.api_version().to_string(),
                protocol: host.protocol_version().to_owned(),
                target: host.platform().to_owned(),
                runtime: receipt.runtime_kind,
            },
            permissions_sha256: checksum(&serde_json::to_vec(&manifest.permissions)?),
            risk,
        };
        subject.validate()?;
        Ok(subject)
    }

    pub(super) fn validate(&self) -> Result<(), CertificationError> {
        let names = [
            self.artifact.plugin_id.as_str(),
            &self.artifact.plugin_key_id,
            &self.environment.protocol,
            &self.environment.target,
        ];
        let digests = [
            self.artifact.manifest_sha256.as_str(),
            &self.artifact.package_sha256,
            &self.artifact.signature_sha256,
            &self.environment.dependency_lock_sha256,
            &self.environment.runtime_lock_sha256,
            &self.permissions_sha256,
        ];
        if names.iter().any(|name| {
            name.trim().is_empty() || name.len() > 256 || name.chars().any(char::is_control)
        }) || self.artifact.plugin_version.len() > 128
            || Version::parse(&self.artifact.plugin_version).is_err()
            || self.environment.host_api.len() > 128
            || Version::parse(&self.environment.host_api).is_err()
            || self.environment.runtime == RuntimeKind::Builtin
            || !digests.iter().all(|field| valid_digest(field))
        {
            Err(CertificationError::InvalidEvidence)
        } else {
            Ok(())
        }
    }

    pub(super) fn changes(&self, current: &Self) -> Vec<RecertificationReason> {
        use RecertificationReason::*;
        [
            (self.artifact != current.artifact, PluginReleaseChanged),
            (
                self.environment.dependency_lock_sha256
                    != current.environment.dependency_lock_sha256,
                DependencyLockChanged,
            ),
            (
                self.environment.runtime_lock_sha256 != current.environment.runtime_lock_sha256,
                RuntimeLockChanged,
            ),
            (
                self.environment.host_api != current.environment.host_api
                    || self.environment.protocol != current.environment.protocol
                    || self.environment.target != current.environment.target
                    || self.environment.runtime != current.environment.runtime,
                HostContractChanged,
            ),
            (
                self.permissions_sha256 != current.permissions_sha256,
                PermissionSetChanged,
            ),
            (self.risk != current.risk, RiskChanged),
        ]
        .into_iter()
        .filter_map(|(changed, reason)| changed.then_some(reason))
        .collect()
    }
}

fn lock_digest(bytes: &[u8]) -> Result<String, CertificationError> {
    if bytes.is_empty() || bytes.len() > MAX_LOCK_BYTES {
        return Err(CertificationError::InvalidEvidence);
    }
    Ok(checksum(bytes))
}

fn minimum_risk(manifest: &PluginManifest) -> CertificationRisk {
    use CertificationRisk::*;
    let permission = &manifest.permissions;
    // 评审人可以提升风险。执行类能力和外部副作用能力不能被认证为低风险。
    if permission.process_spawn
        || !permission.filesystem_write.is_empty()
        || !permission.network_allow.is_empty()
        || !permission.secrets.is_empty()
        || manifest
            .capabilities
            .iter()
            .any(|capability| capability.capability_type == "executor")
    {
        High
    } else if !permission.filesystem_read.is_empty()
        || manifest
            .capabilities
            .iter()
            .any(|capability| matches!(capability.capability_type.as_str(), "provider" | "memory"))
    {
        Medium
    } else {
        Low
    }
}

//! Manifest、签名信任根和隔离配置。

use crate::version_range::parse_range;
use ed25519_dalek::{Signature, VerifyingKey};
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use thiserror::Error;

mod permissions;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
/// 插件的执行形态。Builtin 由服务端静态注册，Wasm 和 Worker 通过隔离边界运行。
pub enum RuntimeKind {
    Builtin,
    Wasm,
    Worker,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilityDecl {
    #[serde(alias = "type")]
    pub capability_type: String,
    pub name: String,
    pub service_version: u32,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceRequirement {
    pub name: String,
    pub version_range: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct PermissionSet {
    pub filesystem_read: Vec<String>,
    pub filesystem_write: Vec<String>,
    pub network_allow: Vec<String>,
    pub process_spawn: bool,
    pub secrets: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
/// 插件版本的替换策略，由安装包 Manifest 固化。
pub enum ReplacePolicy {
    Fixed,
    Allowlisted,
    Disabled,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
/// 插件状态迁移能力，升级时由应用层据此决定是否需要迁移。
pub enum StateMigration {
    None,
    Supported,
    Required,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
/// 插件健康窗口和熔断阈值。
pub struct HealthPolicy {
    pub window_seconds: u64,
    pub error_rate_percent: u8,
    pub p95_baseline_multiplier: u8,
    pub cooldown_seconds: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
/// Wasm 或 Worker 的资源隔离上限。
pub struct ResourceLimits {
    pub memory_bytes: u64,
    pub fuel: u64,
    pub concurrency: u32,
    pub deadline_seconds: u64,
}

/// 动态插件包的严格 Manifest。Builtin 只能由服务端内建代码注册。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PluginManifest {
    pub manifest_version: u32,
    pub plugin_id: String,
    pub plugin_version: String,
    pub publisher_id: String,
    pub key_id: String,
    pub runtime_kind: RuntimeKind,
    pub target_platforms: Vec<String>,
    pub host_api_range: String,
    pub protocol_version: String,
    pub capabilities: Vec<CapabilityDecl>,
    #[serde(default)]
    pub required_services: Vec<ServiceRequirement>,
    #[serde(default)]
    pub optional_services: Vec<ServiceRequirement>,
    #[serde(default)]
    pub conflicts: Vec<String>,
    #[serde(default)]
    pub permissions: PermissionSet,
    pub config_schema: String,
    pub state_schema: String,
    pub replace_policy: ReplacePolicy,
    pub state_migration: StateMigration,
    pub health_policy: HealthPolicy,
    pub resources: ResourceLimits,
    pub artifact_sha256: String,
}

impl PluginManifest {
    /// 严格解析 YAML，并生成签名使用的稳定 JSON 表示。
    pub fn from_yaml(input: &str) -> Result<Self, ManifestError> {
        let manifest: Self = serde_yaml::from_str(input)
            .map_err(|source| ManifestError::InvalidYaml(source.to_string()))?;
        manifest.validate()?;
        Ok(manifest)
    }

    pub fn canonical_bytes(&self) -> Result<Vec<u8>, ManifestError> {
        // 签名只覆盖固定字段顺序的 JSON 和工件摘要，避免 YAML 排版差异
        // 造成同一 Manifest 的签名结果不一致。
        serde_json::to_vec(self)
            .map_err(|source| ManifestError::Canonicalization(source.to_string()))
    }

    /// Worker 握手的能力摘要。对固定域前缀和清单签名所用的规范 JSON 做 SHA-256，
    /// 以小写十六进制发送。摘要绑定完整的能力、权限、工件和协议声明。
    pub fn worker_capability_digest(&self) -> Result<String, ManifestError> {
        let mut digest = Sha256::new();
        digest.update(b"codeagent.worker.capabilities.v1\0");
        digest.update(self.canonical_bytes()?);
        Ok(hex::encode(digest.finalize()))
    }

    pub fn validate(&self) -> Result<(), ManifestError> {
        // 未知字段由 serde 拒绝，这里继续校验语义范围和资源下限。
        if self.manifest_version != 1 {
            return Err(ManifestError::UnsupportedManifestVersion(
                self.manifest_version,
            ));
        }
        for (name, value) in [
            ("plugin_id", self.plugin_id.as_str()),
            ("plugin_version", self.plugin_version.as_str()),
            ("publisher_id", self.publisher_id.as_str()),
            ("key_id", self.key_id.as_str()),
            ("host_api_range", self.host_api_range.as_str()),
            ("protocol_version", self.protocol_version.as_str()),
            ("config_schema", self.config_schema.as_str()),
            ("state_schema", self.state_schema.as_str()),
        ] {
            if value.trim().is_empty() {
                return Err(ManifestError::MissingField(name));
            }
        }
        Version::parse(&self.plugin_version)
            .map_err(|_| ManifestError::InvalidPluginVersion(self.plugin_version.clone()))?;
        parse_range(&self.host_api_range).map_err(|_| ManifestError::InvalidVersionRange {
            field: "host_api_range".into(),
            range: self.host_api_range.clone(),
        })?;
        if self.target_platforms.is_empty() {
            return Err(ManifestError::MissingField("target_platforms"));
        }
        if self
            .target_platforms
            .iter()
            .any(|platform| platform.trim().is_empty())
        {
            return Err(ManifestError::MissingField("target_platforms"));
        }
        if self.capabilities.is_empty() {
            return Err(ManifestError::MissingField("capabilities"));
        }
        if self.capabilities.iter().any(|capability| {
            capability.capability_type.trim().is_empty()
                || capability.name.trim().is_empty()
                || capability.service_version == 0
        }) {
            return Err(ManifestError::MissingField("capabilities"));
        }
        let mut provided = BTreeSet::new();
        for capability in &self.capabilities {
            if !matches!(
                capability.capability_type.as_str(),
                "provider" | "tool" | "memory" | "executor"
            ) {
                return Err(ManifestError::UnsupportedDynamicCapability(
                    capability.capability_type.clone(),
                ));
            }
            // 首版的关键状态与安全服务由可信内建实现提供。
            if [
                "Policy",
                "PolicyEngine",
                "SessionStore",
                "TaskStateStore",
                "EventStore",
                "SignatureVerifier",
                "AgentKernel",
            ]
            .into_iter()
            .any(|name| name.eq_ignore_ascii_case(&capability.name))
            {
                return Err(ManifestError::ReservedService(capability.name.clone()));
            }
            if !provided.insert(&capability.name) {
                return Err(ManifestError::DuplicateProvidedService(
                    capability.name.clone(),
                ));
            }
        }
        let mut requested = BTreeSet::new();
        for requirement in self.required_services.iter().chain(&self.optional_services) {
            if requirement.name.trim().is_empty() {
                return Err(ManifestError::MissingField("service name"));
            }
            if !requested.insert(&requirement.name) {
                return Err(ManifestError::DuplicateServiceRequirement(
                    requirement.name.clone(),
                ));
            }
            parse_range(&requirement.version_range).map_err(|_| {
                ManifestError::InvalidVersionRange {
                    field: requirement.name.clone(),
                    range: requirement.version_range.clone(),
                }
            })?;
        }
        let mut conflicts = BTreeSet::new();
        for conflict in &self.conflicts {
            if conflict.trim().is_empty()
                || conflict == &self.plugin_id
                || !conflicts.insert(conflict)
            {
                return Err(ManifestError::InvalidConflict(conflict.clone()));
            }
        }
        if self.runtime_kind == RuntimeKind::Builtin {
            return Err(ManifestError::BuiltinPackageForbidden);
        }
        if self.resources.memory_bytes == 0
            || self.resources.concurrency == 0
            || self.resources.deadline_seconds == 0
        {
            return Err(ManifestError::InvalidResourceLimits);
        }
        if self.health_policy.window_seconds == 0
            || self.health_policy.cooldown_seconds == 0
            || self.health_policy.error_rate_percent > 100
            || self.health_policy.p95_baseline_multiplier == 0
        {
            return Err(ManifestError::InvalidHealthPolicy);
        }
        if self.artifact_sha256.len() != 64 || hex::decode(&self.artifact_sha256).is_err() {
            return Err(ManifestError::InvalidArtifactDigest);
        }
        Ok(())
    }
}

#[derive(Debug, Error, Eq, PartialEq)]
pub enum ManifestError {
    #[error("invalid YAML: {0}")]
    InvalidYaml(String),
    #[error("manifest canonicalization failed: {0}")]
    Canonicalization(String),
    #[error("unsupported manifest version: {0}")]
    UnsupportedManifestVersion(u32),
    #[error("required manifest field is missing: {0}")]
    MissingField(&'static str),
    #[error("builtin runtime cannot be installed from an external package")]
    BuiltinPackageForbidden,
    #[error("resource limits must be positive")]
    InvalidResourceLimits,
    #[error("health policy limits are invalid")]
    InvalidHealthPolicy,
    #[error("artifact_sha256 must be a 64-character hexadecimal digest")]
    InvalidArtifactDigest,
    #[error("plugin_version is not a semantic version: {0}")]
    InvalidPluginVersion(String),
    #[error("invalid version range for {field}: {range}")]
    InvalidVersionRange { field: String, range: String },
    #[error("service is declared more than once in capabilities: {0}")]
    DuplicateProvidedService(String),
    #[error("service appears more than once across required and optional dependencies: {0}")]
    DuplicateServiceRequirement(String),
    #[error("invalid conflicting plugin declaration: {0}")]
    InvalidConflict(String),
    #[error("dynamic plugin capability type is unsupported: {0}")]
    UnsupportedDynamicCapability(String),
    #[error("service is reserved for a trusted builtin implementation: {0}")]
    ReservedService(String),
}

#[derive(Debug, Error, Eq, PartialEq)]
pub enum VerificationError {
    #[error(transparent)]
    Manifest(#[from] ManifestError),
    #[error("trusted key is not registered: {0}")]
    UnknownKey(String),
    #[error("artifact digest does not match the Manifest")]
    ArtifactDigestMismatch,
    #[error("Ed25519 signature is invalid")]
    InvalidSignature,
}

/// 服务端安装包内置的 Ed25519 公钥集合。
#[derive(Clone, Debug, Default)]
pub struct TrustedKeyRing {
    keys: BTreeMap<String, VerifyingKey>,
}

impl TrustedKeyRing {
    /// 将安装包内置的受信任公钥加入信任根。
    pub fn insert(
        &mut self,
        key_id: impl Into<String>,
        key_bytes: [u8; 32],
    ) -> Result<(), VerificationError> {
        let key = VerifyingKey::from_bytes(&key_bytes)
            .map_err(|_| VerificationError::InvalidSignature)?;
        self.keys.insert(key_id.into(), key);
        Ok(())
    }
    pub fn contains(&self, key_id: &str) -> bool {
        self.keys.contains_key(key_id)
    }
    pub(crate) fn verify(
        &self,
        key_id: &str,
        payload: &[u8],
        signature: &[u8],
    ) -> Result<(), VerificationError> {
        let signature =
            Signature::from_slice(signature).map_err(|_| VerificationError::InvalidSignature)?;
        let key = self
            .keys
            .get(key_id)
            .ok_or_else(|| VerificationError::UnknownKey(key_id.to_owned()))?;
        key.verify_strict(payload, &signature)
            .map_err(|_| VerificationError::InvalidSignature)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerifiedPlugin {
    pub manifest: PluginManifest,
    pub artifact_sha256: String,
}

/// 校验 Manifest、内容 SHA-256 和 Ed25519 签名。
pub fn verify_package(
    manifest_yaml: &str,
    artifact: &[u8],
    signature_bytes: &[u8],
    trust_root: &TrustedKeyRing,
) -> Result<VerifiedPlugin, VerificationError> {
    // 校验顺序固定为 Manifest、工件摘要、签名和信任根，任何一步失败都拒绝安装。
    let manifest = PluginManifest::from_yaml(manifest_yaml)?;
    let digest = hex::encode(Sha256::digest(artifact));
    if digest != manifest.artifact_sha256.to_ascii_lowercase() {
        return Err(VerificationError::ArtifactDigestMismatch);
    }
    let mut signing_payload = manifest.canonical_bytes()?;
    signing_payload.extend_from_slice(b"\n");
    signing_payload.extend_from_slice(digest.as_bytes());
    trust_root.verify(&manifest.key_id, &signing_payload, signature_bytes)?;
    Ok(VerifiedPlugin {
        manifest,
        artifact_sha256: digest,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IsolationKind {
    Wasm,
    Worker,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IsolationProfile {
    pub kind: IsolationKind,
    pub memory_bytes: u64,
    pub fuel: u64,
    pub concurrency: u32,
    pub deadline_seconds: u64,
}

impl IsolationProfile {
    /// 把 Manifest 的资源限制转换为 Host 可执行的隔离配置。
    pub fn from_manifest(manifest: &PluginManifest) -> Result<Self, ManifestError> {
        let kind = match manifest.runtime_kind {
            RuntimeKind::Wasm => IsolationKind::Wasm,
            RuntimeKind::Worker => IsolationKind::Worker,
            RuntimeKind::Builtin => return Err(ManifestError::BuiltinPackageForbidden),
        };
        Ok(Self {
            kind,
            memory_bytes: manifest.resources.memory_bytes,
            fuel: manifest.resources.fuel,
            concurrency: manifest.resources.concurrency,
            deadline_seconds: manifest.resources.deadline_seconds,
        })
    }
}

//! 有界签名包验证基础设施；受信任密钥的选择由安装管理插件负责。
use ed25519_dalek::{Signature, VerifyingKey};
use crate::version_range::parse_range;
pub use plugin_framework_contracts::plugin_management::{
    CapabilityDecl, HealthPolicy, ManifestError, PermissionSet,
    PluginManifest, ReplacePolicy, ResourceLimits, RuntimeKind, ServiceRequirement, StateMigration,
    VerifiedPlugin,
};
use semver::Version;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use thiserror::Error;
/// Parsing, validation and stable signing representation for external manifests.
pub trait PluginManifestExt: Sized {
    /// Strictly parse YAML and validate the external package declaration.
    fn from_yaml(input: &str) -> Result<Self, ManifestError>;
    /// Return the fixed JSON representation used in the signature.
    fn canonical_bytes(&self) -> Result<Vec<u8>, ManifestError>;
    /// Return the worker handshake digest over the declared capabilities and artifact.
    fn worker_capability_digest(&self) -> Result<String, ManifestError>;
    fn validate(&self) -> Result<(), ManifestError>;
}

impl PluginManifestExt for PluginManifest {
    fn from_yaml(input: &str) -> Result<Self, ManifestError> {
        let manifest: Self = serde_yaml::from_str(input)
            .map_err(|source| ManifestError::InvalidYaml(source.to_string()))?;
        manifest.validate()?;
        Ok(manifest)
    }

    fn canonical_bytes(&self) -> Result<Vec<u8>, ManifestError> {
        // 签名只覆盖固定字段顺序的 JSON 和工件摘要，避免 YAML 排版差异
        // 造成同一 Manifest 的签名结果不一致。
        serde_json::to_vec(self)
            .map_err(|source| ManifestError::Canonicalization(source.to_string()))
    }

    fn worker_capability_digest(&self) -> Result<String, ManifestError> {
        let mut digest = Sha256::new();
        digest.update(b"codeagent.worker.capabilities.v1\0");
        digest.update(self.canonical_bytes()?);
        Ok(hex::encode(digest.finalize()))
    }

    fn validate(&self) -> Result<(), ManifestError> {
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
    pub fn verify(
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

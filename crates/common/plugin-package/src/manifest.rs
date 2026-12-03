//! 有界签名包验证基础设施；受信任密钥的选择由安装管理插件负责。
use ed25519_dalek::{Signature, VerifyingKey};
pub use plugin_framework_contracts::plugin_management::{
    CapabilityDecl, HealthPolicy, IsolationKind, IsolationProfile, ManifestError, PermissionSet,
    PluginManifest, ReplacePolicy, ResourceLimits, RuntimeKind, ServiceRequirement, StateMigration,
    VerifiedPlugin,
};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use thiserror::Error;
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

//! 签名 ZIP 包校验。完整校验结束后才向管理器提供可安装内容。

use crate::{
    ManifestError, PluginManifest, PluginRouter, RouteError, RuntimeKind, TrustedKeyRing,
    VerificationError, VerifiedPlugin,
};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use thiserror::Error;

mod archive;
mod checksums;

use archive::PackageArchive;
use checksums::Checksums;

const MANIFEST: &str = "manifest.yaml";
const CHECKSUMS: &str = "checksums.json";
const SIGNATURE: &str = "signature.sig";
pub(crate) const MAX_ZIP_PACKAGE_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum ZipPackageError {
    #[error("invalid ZIP archive: {0}")]
    Archive(#[from] zip::result::ZipError),
    #[error("unable to read ZIP entry: {0}")]
    Read(#[from] std::io::Error),
    #[error("ZIP package exceeds its entry or byte budget")]
    LimitExceeded,
    #[error("unsafe or duplicate ZIP entry: {0}")]
    UnsafeEntry(String),
    #[error("ZIP package is missing {0}")]
    MissingEntry(String),
    #[error("ZIP package contains undeclared content: {0}")]
    UndeclaredEntry(String),
    #[error("invalid checksums.json: {0}")]
    InvalidChecksums(String),
    #[error("manifest must be UTF-8: {0}")]
    InvalidManifestEncoding(#[from] std::str::Utf8Error),
    #[error("ZIP package needs exactly one artifact for the declared runtime")]
    ArtifactSelection,
    #[error("ZIP entry does not match its SHA-256: {0}")]
    ContentDigestMismatch(String),
    #[error(transparent)]
    Verification(#[from] VerificationError),
}

impl From<ManifestError> for ZipPackageError {
    fn from(error: ManifestError) -> Self {
        VerificationError::from(error).into()
    }
}

#[derive(Debug, Error)]
pub enum PackageRegistrationError {
    #[error(transparent)]
    Package(#[from] ZipPackageError),
    #[error(transparent)]
    Catalog(#[from] RouteError),
}

impl PluginRouter {
    /// 校验本地包及宿主兼容性后登记内存目录，持久化包目录和审计由安装流程负责。
    pub fn register_signed_package(
        &mut self,
        bytes: &[u8],
        trust_root: &TrustedKeyRing,
    ) -> Result<VerifiedPluginPackage, PackageRegistrationError> {
        let package = verify_zip_package(bytes, trust_root)?;
        self.register_verified_package(&package)?;
        Ok(package)
    }
}

#[derive(Debug)]
pub struct VerifiedPluginPackage {
    plugin: VerifiedPlugin,
    artifact_name: String,
    payloads: BTreeMap<String, Vec<u8>>,
    manifest_sha256: String,
    package_sha256: String,
    signature_sha256: String,
}

impl VerifiedPluginPackage {
    pub fn plugin(&self) -> &VerifiedPlugin {
        &self.plugin
    }

    pub fn artifact(&self) -> (&str, &[u8]) {
        (
            &self.artifact_name,
            self.payloads
                .get(&self.artifact_name)
                .expect("verified runtime artifact"),
        )
    }

    /// 提供已校验的解包内容，调用者只应使用这里的路径和字节。
    pub fn files(&self) -> impl Iterator<Item = (&str, &[u8])> {
        self.payloads
            .iter()
            .map(|(name, bytes)| (name.as_str(), bytes.as_slice()))
    }

    pub fn manifest_sha256(&self) -> &str {
        &self.manifest_sha256
    }

    pub fn package_sha256(&self) -> &str {
        &self.package_sha256
    }

    pub fn signature_sha256(&self) -> &str {
        &self.signature_sha256
    }
}

/// 校验压缩包头、条目路径、清单、签名和已声明的负载。
pub fn verify_zip_package(
    bytes: &[u8],
    trust_root: &TrustedKeyRing,
) -> Result<VerifiedPluginPackage, ZipPackageError> {
    let mut archive = PackageArchive::open(bytes)?;
    let manifest_yaml = archive.read(MANIFEST)?;
    let checksums_bytes = archive.read(CHECKSUMS)?;
    let signature = archive.read(SIGNATURE)?;
    let manifest = PluginManifest::from_yaml(std::str::from_utf8(&manifest_yaml)?)?;
    let checksums = Checksums::parse(&checksums_bytes)?;
    let artifact_name = artifact_name(&manifest, &checksums)?;

    for name in archive.names() {
        if !is_metadata(name) && !checksums.contains(name) {
            return Err(ZipPackageError::UndeclaredEntry(name.to_owned()));
        }
    }
    for name in checksums.names() {
        if name != artifact_name && name != manifest.config_schema && name != manifest.state_schema
        {
            return Err(ZipPackageError::UndeclaredEntry(name.to_owned()));
        }
    }

    let canonical_manifest = manifest.canonical_bytes()?;
    let signing_payload = checksums.signing_payload(&canonical_manifest, &checksums_bytes);
    trust_root.verify(&manifest.key_id, &signing_payload, &signature)?;

    let mut payloads = BTreeMap::new();
    for (name, expected_digest) in checksums.iter() {
        let content = archive.read(name)?;
        if <[u8; 32]>::from(Sha256::digest(&content)) != *expected_digest {
            return Err(ZipPackageError::ContentDigestMismatch(name.to_owned()));
        }
        payloads.insert(name.to_owned(), content);
    }
    let actual_digest = hex::encode(
        checksums
            .digest(artifact_name)
            .expect("declared runtime artifact"),
    );
    if !actual_digest.eq_ignore_ascii_case(&manifest.artifact_sha256) {
        return Err(VerificationError::ArtifactDigestMismatch.into());
    }
    Ok(VerifiedPluginPackage {
        plugin: VerifiedPlugin {
            artifact_sha256: actual_digest,
            manifest,
        },
        artifact_name: artifact_name.to_owned(),
        payloads,
        manifest_sha256: sha256_hex(canonical_manifest),
        package_sha256: sha256_hex(bytes),
        signature_sha256: sha256_hex(signature),
    })
}

/// 供发布工具签名。输入是固定 Manifest、checksums 原文及按路径排序的摘要。
/// 每段带二进制长度，ZIP v1 使用独立签名域。
pub fn zip_signing_payload(
    manifest: &PluginManifest,
    checksums: &[u8],
) -> Result<Vec<u8>, ZipPackageError> {
    manifest.validate()?;
    Ok(Checksums::parse(checksums)?.signing_payload(&manifest.canonical_bytes()?, checksums))
}

fn artifact_name(
    manifest: &PluginManifest,
    checksums: &Checksums,
) -> Result<&'static str, ZipPackageError> {
    let candidates = match manifest.runtime_kind {
        RuntimeKind::Wasm => &["plugin.wasm"][..],
        RuntimeKind::Worker => &["worker", "worker.exe"][..],
        RuntimeKind::Builtin => return Err(ZipPackageError::ArtifactSelection),
    };
    let mut included = candidates
        .iter()
        .copied()
        .filter(|name| checksums.contains(name));
    let artifact = included.next().ok_or(ZipPackageError::ArtifactSelection)?;
    if included.next().is_some() {
        return Err(ZipPackageError::ArtifactSelection);
    }
    Ok(artifact)
}

fn is_metadata(name: &str) -> bool {
    matches!(name, MANIFEST | CHECKSUMS | SIGNATURE)
}

fn sha256_hex(bytes: impl AsRef<[u8]>) -> String {
    hex::encode(Sha256::digest(bytes))
}

impl agent_contracts::plugin_management::PackageView for VerifiedPluginPackage {
    fn plugin(&self) -> &VerifiedPlugin {
        VerifiedPluginPackage::plugin(self)
    }
    fn artifact(&self) -> (&str, &[u8]) {
        VerifiedPluginPackage::artifact(self)
    }
    fn files(&self) -> Box<dyn Iterator<Item = (&str, &[u8])> + '_> {
        Box::new(VerifiedPluginPackage::files(self))
    }
    fn manifest_sha256(&self) -> &str {
        VerifiedPluginPackage::manifest_sha256(self)
    }
    fn package_sha256(&self) -> &str {
        VerifiedPluginPackage::package_sha256(self)
    }
    fn signature_sha256(&self) -> &str {
        VerifiedPluginPackage::signature_sha256(self)
    }
}

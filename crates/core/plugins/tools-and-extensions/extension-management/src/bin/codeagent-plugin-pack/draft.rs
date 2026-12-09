//! 收集签名输入并复用 Worker/WASI 宿主的规范化和完整验签。

use super::{Result, bounded_read, trust};
use codeagent_plugin_extension_management::PluginManifestExt as _;
use codeagent_plugin_extension_management::{
    PluginManifest, RuntimeKind, StateMigration, VerifiedStateSchema, verify_zip_package,
    zip_signing_payload,
};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{Cursor, Write},
    path::{Path, PathBuf},
};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

const MAX_CONTENT: u64 = 64 * 1024 * 1024;
const MAX_TOTAL: usize = 128 * 1024 * 1024;

pub(super) struct PluginDraft {
    manifest: PluginManifest,
    yaml: Vec<u8>,
    payloads: BTreeMap<String, Vec<u8>>,
    checksums: Vec<u8>,
}

impl PluginDraft {
    pub(super) fn read(input: &Path) -> Result<Self> {
        let root = input.canonicalize()?;
        let yaml = bounded_read(&asset(&root, "manifest.yaml")?, 1024 * 1024)?;
        let manifest = PluginManifest::from_yaml(std::str::from_utf8(&yaml)?)?;
        let runtime_assets = match manifest.runtime_kind {
            RuntimeKind::Worker => &["worker", "worker.exe"][..],
            RuntimeKind::Wasm => &["plugin.wasm"][..],
            RuntimeKind::Builtin => {
                return Err("built-in plugins ship with the server binary".into());
            }
        };
        let candidates: Vec<_> = runtime_assets
            .iter()
            .copied()
            .filter(|name| root.join(name).exists())
            .collect();
        let [artifact] = candidates.as_slice() else {
            return Err("expected one runtime artifact in the source directory".into());
        };
        let bytes = bounded_read(&asset(&root, artifact)?, MAX_CONTENT)?;
        if !hex::encode(Sha256::digest(&bytes)).eq_ignore_ascii_case(&manifest.artifact_sha256) {
            return Err("artifact SHA-256 differs from the manifest".into());
        }
        let mut payloads = BTreeMap::from([(artifact.to_string(), bytes)]);
        for name in [&manifest.config_schema, &manifest.state_schema] {
            validate_relative(name)?;
            if matches!(
                name.as_str(),
                "manifest.yaml" | "checksums.json" | "signature.sig"
            ) || name == artifact
            {
                return Err("schema paths cannot refer to a reserved package entry".into());
            }
            if root.join(name).exists() && !payloads.contains_key(name) {
                let bytes = bounded_read(&asset(&root, name)?, MAX_CONTENT)?;
                if payloads.values().map(Vec::len).sum::<usize>() + bytes.len() + yaml.len()
                    >= MAX_TOTAL
                {
                    return Err("plugin content exceeds the archive byte budget".into());
                }
                payloads.insert(name.clone(), bytes);
            }
        }
        if manifest.state_migration != StateMigration::None
            && !payloads.contains_key(&manifest.state_schema)
        {
            return Err("state migration requires its declared signed schema".into());
        }
        let checksums = serde_json::to_vec(
            &payloads
                .iter()
                .map(|(name, bytes)| (name, hex::encode(Sha256::digest(bytes))))
                .collect::<BTreeMap<_, _>>(),
        )?;
        Ok(Self {
            manifest,
            yaml,
            payloads,
            checksums,
        })
    }

    pub(super) fn signing_message(&self) -> Result<Vec<u8>> {
        Ok(zip_signing_payload(&self.manifest, &self.checksums)?)
    }

    pub(super) fn assemble(&self, signature: &[u8], public_key: [u8; 32]) -> Result<Vec<u8>> {
        if signature.len() != 64 {
            return Err("Ed25519 signature must be 64 raw bytes".into());
        }
        let mut entries: BTreeMap<&str, &[u8]> = self
            .payloads
            .iter()
            .map(|(name, bytes)| (name.as_str(), bytes.as_slice()))
            .collect();
        entries.insert("manifest.yaml", &self.yaml);
        entries.insert("checksums.json", &self.checksums);
        entries.insert("signature.sig", signature);
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, bytes) in entries {
            // 固定顺序、时间和编码，使同一签名输入可生成逐字节一致的 ZIP。
            writer.start_file(
                name,
                SimpleFileOptions::default()
                    .compression_method(CompressionMethod::Stored)
                    .unix_permissions(0o644),
            )?;
            writer.write_all(bytes)?;
        }
        let archive = writer.finish()?.into_inner();
        let verified = verify_zip_package(&archive, &trust(&self.manifest.key_id, public_key)?)?;
        if self.manifest.state_migration != StateMigration::None {
            VerifiedStateSchema::from_package(&verified)?;
        }
        Ok(archive)
    }
}

fn validate_relative(name: &str) -> Result<()> {
    if name.len() > 512
        || name.contains(['\\', ':'])
        || name
            .split('/')
            .any(|part| part.is_empty() || matches!(part, "." | ".."))
    {
        return Err("invalid relative plugin asset path".into());
    }
    Ok(())
}

fn asset(root: &Path, name: &str) -> Result<PathBuf> {
    validate_relative(name)?;
    let path = root.join(name);
    let canonical = path.canonicalize()?;
    if !canonical.starts_with(root) || fs::symlink_metadata(&path)?.file_type().is_symlink() {
        return Err("plugin asset leaves its input directory".into());
    }
    Ok(canonical)
}

//! 用不可执行夹具和签名证明验证真实本机插件管理路径。

use codeagent_plugin_extension_management::PluginManifestExt as _;
use codeagent_plugin_extension_management::{PluginManifest, zip_signing_payload};
use ed25519_dalek::{Signer, SigningKey};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{fs, io::Write, path::Path};
use zip::{ZipWriter, write::SimpleFileOptions};

pub(super) const KEY_ID: &str = "sdk-integration-key";

pub(super) fn write_signed_fixture(path: &Path, key: &SigningKey) {
    let artifact = b"SDK inventory fixture";
    let digest = format!("{:x}", Sha256::digest(artifact));
    let manifest_digest = digest.to_ascii_uppercase();
    let platform = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    let yaml = format!(
        r#"
manifest_version: 1
plugin_id: example.sdk-fixture
plugin_version: 1.2.3
publisher_id: test.publisher
key_id: {KEY_ID}
runtime_kind: worker
target_platforms: [{platform}]
host_api_range: ">=1.0.0 <2.0.0"
protocol_version: codeagent.v1.worker
capabilities:
  - capability_type: tool
    name: fixture.read
    service_version: 1
config_schema: config.schema.json
state_schema: state.schema.json
replace_policy: disabled
state_migration: none
health_policy:
  window_seconds: 300
  error_rate_percent: 5
  p95_baseline_multiplier: 2
  cooldown_seconds: 60
resources:
  memory_bytes: 1048576
  fuel: 100000
  concurrency: 1
  deadline_seconds: 60
artifact_sha256: {manifest_digest}
"#
    );
    let manifest = PluginManifest::from_yaml(&yaml).unwrap();
    let checksums = serde_json::to_vec(&json!({"worker.exe": digest})).unwrap();
    let signature = key.sign(&zip_signing_payload(&manifest, &checksums).unwrap());
    let mut archive = ZipWriter::new(fs::File::create(path).unwrap());
    for (name, bytes) in [
        ("manifest.yaml", yaml.as_bytes()),
        ("checksums.json", &checksums),
        ("signature.sig", &signature.to_bytes()),
        ("worker.exe", artifact),
    ] {
        archive
            .start_file(name, SimpleFileOptions::default())
            .unwrap();
        archive.write_all(bytes).unwrap();
    }
    archive.finish().unwrap();
}

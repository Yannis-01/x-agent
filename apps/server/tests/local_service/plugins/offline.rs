//! 离线安装命令与下一次服务启动共用目录及签名校验。

use codeagent_plugin_extension_management::PluginManifestExt as _;
use super::*;
use codeagent_plugin_extension_management::{
    InstallDisposition, PluginManifest, TrustedKeyRing, zip_signing_payload,
};
use core_bootstrap::{StatusFile, install_local_plugin};
use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};
use std::{fs, io::Write};
use zip::{ZipWriter, write::SimpleFileOptions};

const KEY_ID: &str = "offline-integration-test-key";
const STATE_SCHEMA: &[u8] = br#"{"type":"object","required":["value"],"additionalProperties":false,"properties":{"value":{"type":"integer"}}}"#;
#[path = "offline/admin_migration_recovery.rs"]
mod admin_migration_recovery;
#[path = "offline/admin_recovery.rs"]
mod admin_recovery;
#[path = "offline/audit.rs"]
mod audit;

#[test]
fn offline_cli_validates_a_local_package_without_launching_the_service() {
    let directory = tempfile::tempdir().unwrap();
    let package = directory.path().join("invalid.zip");
    fs::write(&package, b"invalid ZIP").unwrap();
    let output = install_command(directory.path(), &package)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("invalid ZIP archive"));
    assert!(output.stdout.is_empty());
    assert!(!directory.path().join("service-status.json").exists());
    assert!(!directory.path().join("db").exists());
    assert_eq!(
        fs::read_dir(directory.path().join("plugins"))
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn offline_cli_ignores_runtime_trust_for_a_well_formed_signed_package() {
    let directory = tempfile::tempdir().unwrap();
    let package = directory.path().join("signed.zip");
    let mut seed = [0; 32];
    getrandom::fill(&mut seed).unwrap();
    let key = SigningKey::from_bytes(&seed);
    write_signed_zip(&package, b"inert fixture", &key);
    let runtime_key = serde_json::json!([{
        "key_id": KEY_ID,
        "public_key_hex": hex::encode(key.verifying_key().to_bytes())
    }]);
    let output = install_command(directory.path(), &package)
        .env("CODEAGENT_PLUGIN_TRUSTED_KEYS", runtime_key.to_string())
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("signature is untrusted"));
    assert_eq!(
        fs::read_dir(directory.path().join("plugins"))
            .unwrap()
            .count(),
        0
    );
}

#[tokio::test]
async fn offline_cli_respects_the_running_service_lock() {
    let directory = tempfile::tempdir().unwrap();
    let service = LocalService::open(directory.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let status = StatusFile::new(directory.path());
    let before = status.read().unwrap();
    let output = install_command(directory.path(), &directory.path().join("missing.zip"))
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("data directory is in use"));
    assert_eq!(status.read().unwrap(), before);
    assert!(!directory.path().join("plugins").exists());
    service.serve_until(async {}).await.unwrap();
}

#[tokio::test]
async fn offline_signed_install_is_idempotent_and_visible_after_startup() {
    let directory = tempfile::tempdir().unwrap();
    let package = directory.path().join("signed.zip");
    let key = SigningKey::from_bytes(&[42; 32]);
    write_signed_zip(&package, b"inert fixture", &key);
    let mut trust = TrustedKeyRing::default();
    trust
        .insert(KEY_ID, key.verifying_key().to_bytes())
        .unwrap();
    let installed = install_local_plugin(directory.path(), &package, &trust).unwrap();
    assert_eq!(installed.disposition, InstallDisposition::Installed);
    let retried = install_local_plugin(directory.path(), &package, &trust).unwrap();
    assert_eq!(retried.disposition, InstallDisposition::AlreadyInstalled);
    assert_eq!(retried.receipt, installed.receipt);

    write_signed_zip(&package, b"different inert fixture", &key);
    let error = install_local_plugin(directory.path(), &package, &trust).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
    assert!(!directory.path().join("service-status.json").exists());
    assert!(!directory.path().join("db").exists());

    let service = LocalService::open_with_installed_plugins(
        directory.path(),
        loopback(),
        TOKEN,
        &codeagent_plugin_configuration_and_feature_flags::Profile::default(),
        trust,
    )
    .await
    .unwrap();
    let addr = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let auth = format!("Authorization: Bearer {TOKEN}\r\n");
    let response = get(addr, "/api/v1/plugins", &auth).await;
    assert!(response.starts_with("HTTP/1.1 200"));
    let (_, body) = response.split_once("\r\n\r\n").unwrap();
    let body: serde_json::Value = serde_json::from_str(body).unwrap();
    assert_eq!(body["configured"], true);
    assert_eq!(body["verified"].as_array().unwrap().len(), 1);
    assert_eq!(
        body["verified"][0]["receipt"],
        serde_json::to_value(installed.receipt).unwrap()
    );
    assert_eq!(body["rejected"], serde_json::json!([]));
    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), running)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

fn install_command(data_dir: &Path, package: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeagent-server"));
    command
        .args(["install-plugin", "--data-dir"])
        .arg(data_dir)
        .arg("--package")
        .arg(package)
        .env_remove("CODEAGENT_BEARER_TOKEN");
    command
}

fn write_signed_zip(path: &Path, artifact: &[u8], key: &SigningKey) {
    write_signed_version(path, artifact, key, "1.2.3", "disabled");
}

fn write_signed_version(
    path: &Path,
    artifact: &[u8],
    key: &SigningKey,
    version: &str,
    replace_policy: &str,
) {
    write_signed_version_with_migration(path, artifact, key, version, replace_policy, "none");
}

fn write_signed_version_with_migration(
    path: &Path,
    artifact: &[u8],
    key: &SigningKey,
    version: &str,
    replace_policy: &str,
    migration: &str,
) {
    let platform = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    let digest = hex::encode(Sha256::digest(artifact));
    let manifest = format!(
        r#"
manifest_version: 1
plugin_id: example.offline
plugin_version: {version}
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
replace_policy: {replace_policy}
state_migration: {migration}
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
artifact_sha256: {digest}
"#
    );
    let parsed = PluginManifest::from_yaml(&manifest).unwrap();
    let checksums = serde_json::to_vec(&serde_json::json!({
        "worker.exe": digest,
        "state.schema.json": hex::encode(Sha256::digest(STATE_SCHEMA)),
    }))
    .unwrap();
    let signature = key.sign(&zip_signing_payload(&parsed, &checksums).unwrap());
    let mut archive = ZipWriter::new(fs::File::create(path).unwrap());
    for (name, bytes) in [
        ("manifest.yaml", manifest.as_bytes()),
        ("checksums.json", &checksums),
        ("signature.sig", &signature.to_bytes()),
        ("worker.exe", artifact),
        ("state.schema.json", STATE_SCHEMA),
    ] {
        archive
            .start_file(name, SimpleFileOptions::default())
            .unwrap();
        archive.write_all(bytes).unwrap();
    }
    archive.finish().unwrap();
}

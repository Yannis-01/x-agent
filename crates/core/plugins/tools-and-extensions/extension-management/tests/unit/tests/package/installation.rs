//! 使用签名包验证发布、重启重验与原子安装失败路径。

use super::*;
use crate::PluginManifestExt as _;
use crate::package::MAX_ZIP_PACKAGE_BYTES;
use std::fs;
use std::sync::Barrier;

#[path = "installation/activation.rs"]
mod activation;
#[path = "installation/inventory.rs"]
mod inventory;
#[path = "installation/revocation.rs"]
mod revocation;

#[test]
fn rejects_an_oversized_archive_before_publishing_any_version() {
    let dir = tempfile::tempdir().unwrap();
    let store = PluginInstallationStore::open(dir.path(), HostCompatibility::default()).unwrap();
    let oversized = tempfile::NamedTempFile::new().unwrap();
    oversized
        .as_file()
        .set_len(MAX_ZIP_PACKAGE_BYTES + 1)
        .unwrap();
    assert!(matches!(
        store.install_signed_file(oversized.path(), &TrustedKeyRing::default()),
        Err(InstallationError::Package(ZipPackageError::LimitExceeded))
    ));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

fn installable(worker: &[u8]) -> (Vec<u8>, TrustedKeyRing) {
    signed_installable(worker, "schemas/config.schema.json")
}

fn signed_installable(worker: &[u8], schema_path: &str) -> (Vec<u8>, TrustedKeyRing) {
    signed_installable_version(worker, schema_path, "1.2.3")
}

fn signed_installable_version(
    worker: &[u8],
    schema_path: &str,
    version: &str,
) -> (Vec<u8>, TrustedKeyRing) {
    signed_installable_version_with(worker, schema_path, version, |yaml| yaml)
}

fn signed_installable_version_with(
    worker: &[u8],
    schema_path: &str,
    version: &str,
    customize: impl FnOnce(String) -> String,
) -> (Vec<u8>, TrustedKeyRing) {
    let config = b"{}";
    let state = br#"{"type":"object"}"#;
    let digest = hex::encode(Sha256::digest(worker));
    let manifest_yaml = manifest_yaml(&digest)
        .replace("schemas/config.schema.json", schema_path)
        .replace(
            "plugin_version: 1.2.3",
            &format!("plugin_version: {version}"),
        );
    let manifest_yaml = customize(manifest_yaml);
    let manifest = PluginManifest::from_yaml(&manifest_yaml).unwrap();
    let checksums = serde_json::to_vec(&serde_json::json!({
        "worker.exe": digest,
        schema_path: hex::encode(Sha256::digest(config)),
        (manifest.state_schema.as_str()): hex::encode(Sha256::digest(state)),
    }))
    .unwrap();
    let key = SigningKey::from_bytes(&[7; 32]);
    let signature = key.sign(&zip_signing_payload(&manifest, &checksums).unwrap());
    let mut trust = TrustedKeyRing::default();
    trust
        .insert("test-key", key.verifying_key().to_bytes())
        .unwrap();
    let bytes = archive(&[
        ("worker.exe", worker),
        (schema_path, config),
        (&manifest.state_schema, state),
        ("signature.sig", &signature.to_bytes()),
        ("manifest.yaml", manifest_yaml.as_bytes()),
        ("checksums.json", &checksums),
    ]);
    (bytes, trust)
}

#[test]
fn published_version_can_be_verified_after_restart_and_retried() {
    let dir = tempfile::tempdir().unwrap();
    let (bytes, trust) = installable(b"test artifact");
    let store = PluginInstallationStore::open(dir.path(), HostCompatibility::default()).unwrap();
    let result = store.install_signed_package(&bytes, &trust).unwrap();
    assert_eq!(result.disposition, InstallDisposition::Installed);
    assert_eq!(result.receipt.plugin_id, "example.tool");
    assert_eq!(result.receipt.key_id, "test-key");
    assert_eq!(
        result.receipt.package_sha256,
        hex::encode(Sha256::digest(&bytes))
    );
    let saved_receipt: InstallReceipt =
        serde_json::from_slice(&fs::read(result.path.join("receipt.json")).unwrap()).unwrap();
    assert_eq!(saved_receipt, result.receipt);
    assert_eq!(fs::read(result.path.join("package.zip")).unwrap(), bytes);
    assert_eq!(
        fs::read(result.path.join("payload/schemas/config.schema.json")).unwrap(),
        b"{}"
    );
    drop(store);
    let reopened = PluginInstallationStore::open(dir.path(), HostCompatibility::default()).unwrap();
    let installed = reopened
        .load_verified("example.tool", "1.2.3", &trust)
        .unwrap();
    assert_eq!(
        installed.artifact(),
        ("worker.exe", b"test artifact".as_slice())
    );
    assert!(matches!(
        reopened.load_verified("example.tool", "1.2.3", &TrustedKeyRing::default()),
        Err(InstallationError::Package(_))
    ));
    let retried = reopened.install_signed_package(&bytes, &trust).unwrap();
    assert_eq!(retried.disposition, InstallDisposition::AlreadyInstalled);
    assert_eq!(retried.path, result.path);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn signed_install_receipts_still_identify_packages_incompatible_with_the_current_host() {
    let directory = tempfile::tempdir().unwrap();
    let (bytes, trust) = installable(b"historical signed package");
    let initial =
        PluginInstallationStore::open(directory.path(), HostCompatibility::default()).unwrap();
    let receipt = initial
        .install_signed_package(&bytes, &trust)
        .unwrap()
        .receipt;
    let incompatible = HostCompatibility::new("3.0.0", "no-such-platform", "test").unwrap();
    let store = PluginInstallationStore::open(directory.path(), incompatible).unwrap();
    assert!(store.list_verified(&trust).unwrap().verified.is_empty());
    assert_eq!(
        store.list_signed_install_receipts(&trust).unwrap(),
        vec![receipt]
    );
    assert!(
        store
            .list_signed_install_receipts(&TrustedKeyRing::default())
            .unwrap()
            .is_empty()
    );
}

#[test]
fn verification_failure_leaves_no_footprint() {
    let dir = tempfile::tempdir().unwrap();
    let (bytes, trust) = installable(b"test artifact");
    let incompatible = HostCompatibility::new("3.0.0", "no-such-platform", "test").unwrap();
    let store = PluginInstallationStore::open(dir.path(), incompatible).unwrap();
    assert!(matches!(
        store.install_signed_package(&bytes, &trust),
        Err(InstallationError::IncompatibleHost(_))
    ));
    let store = PluginInstallationStore::open(dir.path(), HostCompatibility::default()).unwrap();
    assert!(matches!(
        store.install_signed_package(&bytes, &TrustedKeyRing::default()),
        Err(InstallationError::Package(_))
    ));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn conflicting_and_tampered_versions_preserve_the_installed_directory() {
    let dir = tempfile::tempdir().unwrap();
    let (bytes, trust) = installable(b"first artifact");
    let (conflicting, _) = installable(b"new artifact");
    let store = PluginInstallationStore::open(dir.path(), HostCompatibility::default()).unwrap();
    let clean = store.install_signed_package(&bytes, &trust).unwrap();
    assert!(matches!(
        store.install_signed_package(&conflicting, &trust),
        Err(InstallationError::DestinationConflict)
    ));
    let worker = clean.path.join("payload/worker.exe");
    assert_eq!(fs::read(&worker).unwrap(), b"first artifact");
    fs::write(&worker, b"changed").unwrap();
    assert!(matches!(
        store.install_signed_package(&bytes, &trust),
        Err(InstallationError::InvalidInstallation)
    ));
    assert!(matches!(
        store.load_verified("example.tool", "1.2.3", &trust),
        Err(InstallationError::InvalidInstallation)
    ));
    assert_eq!(fs::read(worker).unwrap(), b"changed");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn racing_installs_publish_only_one_complete_version() {
    let dir = tempfile::tempdir().unwrap();
    let (bytes, trust) = installable(b"test artifact");
    let store = PluginInstallationStore::open(dir.path(), HostCompatibility::default()).unwrap();
    let at_once = Barrier::new(2);
    let (first, second) = std::thread::scope(|threads| {
        let install = || {
            at_once.wait();
            store.install_signed_package(&bytes, &trust).unwrap()
        };
        let first = threads.spawn(install);
        let second = threads.spawn(install);
        (first.join().unwrap(), second.join().unwrap())
    });
    assert_ne!(first.disposition, second.disposition);
    assert_eq!(first.path, second.path);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn empty_destinations_and_unexpected_payloads_are_never_adopted() {
    let original = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let (bytes, trust) = installable(b"test artifact");
    let source =
        PluginInstallationStore::open(original.path(), HostCompatibility::default()).unwrap();
    let initial = source.install_signed_package(&bytes, &trust).unwrap();
    let occupied = other.path().join(initial.path.file_name().unwrap());
    fs::create_dir(&occupied).unwrap();
    let store = PluginInstallationStore::open(other.path(), HostCompatibility::default()).unwrap();
    assert!(matches!(
        store.install_signed_package(&bytes, &trust),
        Err(InstallationError::DestinationConflict)
    ));
    assert_eq!(fs::read_dir(occupied).unwrap().count(), 0);
    fs::write(initial.path.join("payload/unverified.txt"), b"unlisted").unwrap();
    assert!(matches!(
        source.load_verified("example.tool", "1.2.3", &trust),
        Err(InstallationError::InvalidInstallation)
    ));
}

#[test]
fn conflicting_file_and_directory_layout_never_publishes_a_version() {
    let dir = tempfile::tempdir().unwrap();
    let (bytes, trust) = signed_installable(b"test artifact", "worker.exe/nested.json");
    assert!(verify_zip_package(&bytes, &trust).is_ok());
    let store = PluginInstallationStore::open(dir.path(), HostCompatibility::default()).unwrap();
    assert!(matches!(
        store.install_signed_package(&bytes, &trust),
        Err(InstallationError::InvalidInstallation)
    ));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn rejects_a_redirected_installation_root_and_payload_directory() {
    use std::os::unix::fs::symlink;

    let source = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let redirected_root = source.path().join("redirect");
    symlink(outside.path(), &redirected_root).unwrap();
    assert!(matches!(
        PluginInstallationStore::open(&redirected_root, HostCompatibility::default()),
        Err(InstallationError::InvalidRoot)
    ));
    assert!(matches!(
        PluginInstallationStore::open(redirected_root.join(""), HostCompatibility::default()),
        Err(InstallationError::InvalidRoot)
    ));
    let (bytes, trust) = installable(b"test artifact");
    let store =
        PluginInstallationStore::open(outside.path(), HostCompatibility::default()).unwrap();
    let result = store.install_signed_package(&bytes, &trust).unwrap();
    let real_payload = source.path().join("payload");
    fs::rename(result.path.join("payload"), &real_payload).unwrap();
    symlink(real_payload, result.path.join("payload")).unwrap();
    assert!(matches!(
        store.load_verified("example.tool", "1.2.3", &trust),
        Err(InstallationError::InvalidInstallation)
    ));
}

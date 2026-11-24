//! 清单只返回经当前配置重验的版本，损坏包单独报告。

use super::*;

#[test]
fn inventory_isolates_a_damaged_version_without_changing_disk() {
    let dir = tempfile::tempdir().unwrap();
    let store = PluginInstallationStore::open(dir.path(), HostCompatibility::default()).unwrap();
    let (valid, trust) = installable(b"first artifact");
    let (other, _) = signed_installable_version(b"second artifact", "schema.json", "2.1.0");
    let first = store.install_signed_package(&valid, &trust).unwrap();
    let second = store.install_signed_package(&other, &trust).unwrap();
    fs::write(second.path.join("payload/worker.exe"), b"damaged").unwrap();

    let inventory = store.list_verified(&trust).unwrap();
    assert_eq!(inventory.verified.len(), 1);
    assert_eq!(inventory.verified[0].receipt, first.receipt);
    assert_eq!(inventory.verified[0].manifest.plugin_version, "1.2.3");
    assert_eq!(inventory.rejected.len(), 1);
    assert_eq!(
        inventory.rejected[0].kind,
        InstallDiagnosticKind::CorruptInstallation
    );
    assert_eq!(
        std::ffi::OsStr::new(&inventory.rejected[0].directory_key),
        second.path.file_name().unwrap()
    );
    assert_eq!(
        fs::read(second.path.join("payload/worker.exe")).unwrap(),
        b"damaged"
    );
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
}

#[test]
fn inventory_checks_current_trust_and_host_and_ignores_staging() {
    let dir = tempfile::tempdir().unwrap();
    let store = PluginInstallationStore::open(dir.path(), HostCompatibility::default()).unwrap();
    let (bytes, trust) = installable(b"artifact");
    store.install_signed_package(&bytes, &trust).unwrap();
    let staging = dir.path().join(".install-in-progress");
    fs::create_dir(&staging).unwrap();
    fs::write(staging.join("package.zip"), bytes).unwrap();
    fs::write(dir.path().join("ignored.txt"), b"unrelated").unwrap();

    let untrusted = store.list_verified(&TrustedKeyRing::default()).unwrap();
    assert!(untrusted.verified.is_empty());
    assert_eq!(untrusted.rejected.len(), 1);
    assert_eq!(
        untrusted.rejected[0].kind,
        InstallDiagnosticKind::UntrustedSignature
    );
    let wrong_host = HostCompatibility::new("3.0.0", "other-platform", "other-protocol").unwrap();
    let reopened = PluginInstallationStore::open(dir.path(), wrong_host).unwrap();
    let unsupported = reopened.list_verified(&trust).unwrap();
    assert!(unsupported.verified.is_empty());
    assert_eq!(unsupported.rejected.len(), 1);
    assert_eq!(
        unsupported.rejected[0].kind,
        InstallDiagnosticKind::IncompatibleHost
    );
    assert!(staging.is_dir());
}

#[test]
fn inventory_rejects_valid_zip_under_an_inconsistent_directory_key() {
    let dir = tempfile::tempdir().unwrap();
    let store = PluginInstallationStore::open(dir.path(), HostCompatibility::default()).unwrap();
    let (bytes, trust) = installable(b"artifact");
    let installed = store.install_signed_package(&bytes, &trust).unwrap();
    let alias = format!("plugin-{}", "0".repeat(64));
    fs::rename(installed.path, dir.path().join(&alias)).unwrap();
    let inventory = store.list_verified(&trust).unwrap();
    assert!(inventory.verified.is_empty());
    assert_eq!(
        inventory.rejected,
        vec![InstallDiagnostic {
            directory_key: alias,
            kind: InstallDiagnosticKind::CorruptInstallation,
            revocation: None
        }]
    );
}

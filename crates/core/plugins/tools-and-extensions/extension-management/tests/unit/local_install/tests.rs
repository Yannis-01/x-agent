use super::*;
use std::fs;

#[test]
fn missing_package_is_reported_without_leaking_its_path() {
    let data = tempfile::tempdir().unwrap();
    let package = data.path().join("secret-package.zip");

    let error = install_local_plugin(data.path(), &package, &TrustedKeyRing::default())
        .expect_err("missing package must fail");

    assert_eq!(error.kind(), io::ErrorKind::NotFound);
    assert_eq!(error.to_string(), "could not read or store the plugin ZIP");
    assert!(!error.to_string().contains("secret-package"));
}

#[test]
fn revoking_an_unknown_version_fails_without_writing_a_record() {
    let data = tempfile::tempdir().unwrap();
    let pin = PluginPackagePin {
        version: "1.0.0".to_owned(),
        package_sha256: "0".repeat(64),
    };

    let error = revoke_local_plugin(
        data.path(),
        "example.plugin",
        &pin,
        "withdrawn",
        &TrustedKeyRing::default(),
    )
    .expect_err("unknown installation must fail");

    assert_eq!(error.kind(), io::ErrorKind::NotFound);
    assert_eq!(error.to_string(), "could not read or store the plugin ZIP");
    assert!(data.path().join("plugins").is_dir());
    let store = open_local_plugin_store(data.path()).unwrap();
    assert!(!store.is_revoked("example.plugin", "1.0.0").unwrap());
}

#[test]
fn instance_lock_is_required_for_local_installation() {
    let data = tempfile::tempdir().unwrap();
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(data.path().join("service.lock"))
        .unwrap();
    lock.try_lock().unwrap();

    let error = install_local_plugin(
        data.path(),
        &data.path().join("missing.zip"),
        &TrustedKeyRing::default(),
    )
    .expect_err("a held instance lock must fail");

    assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
    assert_eq!(error.to_string(), "data directory is in use or unavailable");
}

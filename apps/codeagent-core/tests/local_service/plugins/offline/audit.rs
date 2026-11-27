//! 以真实 Ed25519 ZIP 复现磁盘发布和 SQLite 审计之间的重启边界。

use super::*;
use codeagent_plugin_extension_management::PluginPackagePin;
use codeagent_plugin_session_management::storage::SqliteStore;
use core_bootstrap::revoke_local_plugin;
use rusqlite::Connection;
use std::path::PathBuf;

fn package(data: &Path) -> (PathBuf, TrustedKeyRing) {
    let path = data.join("private-package-input.zip");
    let key = SigningKey::from_bytes(&[27; 32]);
    write_signed_zip(&path, b"private binary payload", &key);
    let mut trust = TrustedKeyRing::default();
    trust
        .insert(KEY_ID, key.verifying_key().to_bytes())
        .unwrap();
    (path, trust)
}

async fn boot(data: &Path, trust: &TrustedKeyRing) -> std::io::Result<()> {
    let service = LocalService::open_with_installed_plugins(
        data,
        loopback(),
        TOKEN,
        &codeagent_plugin_configuration_and_feature_flags::Profile::default(),
        trust.clone(),
    )
    .await?;
    service.serve_until(async {}).await
}

fn audit_count(db: &Connection) -> u32 {
    db.query_row(
        "SELECT COUNT(*) FROM audit_records WHERE action='plugin.install'",
        [],
        |row| row.get(0),
    )
    .unwrap()
}

#[tokio::test]
async fn a_signed_offline_package_is_audited_once_across_install_replay_and_restart() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path();
    let (path, trust) = package(data);
    let installed = install_local_plugin(data, &path, &trust).unwrap();
    assert_eq!(
        install_local_plugin(data, &path, &trust)
            .unwrap()
            .disposition,
        InstallDisposition::AlreadyInstalled
    );
    assert!(!data.join("service-status.json").exists());
    assert!(!data.join("db").exists());

    boot(data, &trust).await.unwrap();
    let db = Connection::open(data.join("db/codeagent.sqlite")).unwrap();
    assert_eq!(audit_count(&db), 1);
    let audit: Vec<String> = db
        .query_row(
            "SELECT subject_id,plugin_id,plugin_version,resource,decision,details_digest
         FROM audit_records WHERE action='plugin.install'",
            [],
            |row| (0..6).map(|index| row.get(index)).collect(),
        )
        .unwrap();
    assert_eq!(audit[0], "local-launcher");
    assert_eq!(audit[1], installed.receipt.plugin_id);
    assert_eq!(audit[2], installed.receipt.version);
    assert_eq!(audit[3], installed.receipt.package_sha256);
    assert_eq!(audit[4], "installed");
    assert_eq!(audit[5].len(), 64);
    assert!(
        !audit
            .join("../../crates/core/runtime/bootstrap")
            .contains("private")
    );

    boot(data, &trust).await.unwrap();
    assert_eq!(audit_count(&db), 1);
    db.execute(
        "UPDATE audit_records SET retention_until='2020-01-01T00:00:00Z' WHERE action='plugin.install'",
        [],
    )
    .unwrap();
    SqliteStore::open(data.join("db/codeagent.sqlite"))
        .unwrap()
        .prune_expired_audit_records()
        .unwrap();
    assert_eq!(audit_count(&db), 0);
    boot(data, &trust).await.unwrap();
    assert_eq!(audit_count(&db), 0);
}

#[tokio::test]
async fn failed_audit_keeps_the_published_package_and_recovers_at_the_next_start() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path();
    let (path, trust) = package(data);
    fs::create_dir(data.join("db")).unwrap();
    let database = data.join("db/codeagent.sqlite");
    drop(SqliteStore::open(&database).unwrap());
    let db = Connection::open(database).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_install_audit BEFORE INSERT ON audit_records
         WHEN NEW.action='plugin.install' BEGIN SELECT RAISE(ABORT,'test outage'); END;",
    )
    .unwrap();
    let installed = install_local_plugin(data, &path, &trust).unwrap();
    assert_eq!(installed.disposition, InstallDisposition::Installed);
    assert!(boot(data, &trust).await.is_err());
    assert_eq!(audit_count(&db), 0);
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM plugin_install_audit_receipts",
            [],
            |row| row.get::<_, u32>(0)
        )
        .unwrap(),
        0
    );
    assert_eq!(
        install_local_plugin(data, &path, &trust).unwrap().receipt,
        installed.receipt
    );
    db.execute_batch("DROP TRIGGER reject_install_audit")
        .unwrap();
    boot(data, &trust).await.unwrap();
    assert_eq!(audit_count(&db), 1);
}

#[tokio::test]
async fn revocation_before_first_start_does_not_erase_the_verified_installation() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path();
    let (path, trust) = package(data);
    let receipt = install_local_plugin(data, &path, &trust).unwrap().receipt;
    revoke_local_plugin(
        data,
        &receipt.plugin_id,
        &PluginPackagePin {
            version: receipt.version,
            package_sha256: receipt.package_sha256,
        },
        "fixture withdrawal",
        &trust,
    )
    .unwrap();
    boot(data, &trust).await.unwrap();
    let db = Connection::open(data.join("db/codeagent.sqlite")).unwrap();
    assert_eq!(audit_count(&db), 1);
    assert_eq!(
        db.query_row(
            "SELECT COUNT(*) FROM audit_records WHERE action='plugin.revoke'",
            [],
            |row| row.get::<_, u32>(0),
        )
        .unwrap(),
        1
    );
}

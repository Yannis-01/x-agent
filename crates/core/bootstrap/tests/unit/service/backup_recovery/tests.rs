//! 使用临时数据库验证日备份选择和主库保全。

use super::*;
use codeagent_plugin_session_management::storage::{SqliteStore, StorageError};
use std::{fs, path::Path};

const NOW: &str = "2026-11-22T00:00:00Z";

#[path = "../../../../../../../apps/server/tests/support/recovery_http.rs"]
mod http;

#[tokio::test]
async fn maintenance_recovery_serves_without_permission_business_dependencies() {
    use codeagent_plugin_permission_approval::contracts::services::permission_approval::PermissionApprovalService;
    use configuration_and_feature_flags_contracts::services::SettingsProvider;

    let temp = tempfile::tempdir().unwrap();
    let data = temp.path();
    publish_backup(data, "2026-11-22", "maintenance-session", "v1");
    fs::create_dir_all(data.join("db")).unwrap();
    let primary = data.join("db/codeagent.sqlite");
    fs::write(&primary, "unreadable database").unwrap();
    let mut service =
        crate::service::LocalService::open(data, "127.0.0.1:0".parse().unwrap(), http::TOKEN)
            .await
            .unwrap();
    assert!(service.maintenance);
    assert!(
        service
            .state
            .storage
            .as_ref()
            .unwrap()
            .session_exists("maintenance-session")
            .unwrap()
    );
    service.bind_resident_sdk_device("maintenance-test-device".into(), |_| Ok(()));
    let context = service.runtime.context();
    let address = service.local_addr().unwrap();
    let (stop, stopping) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(service.serve_until(async {
        let _ = stopping.await;
    }));

    let status = http::request(address, "GET", "/api/v1/status", "").await;
    assert_eq!(http::json_body(&status)["status"], "maintenance");

    let health = http::request(address, "GET", "/api/v2/global/health", "").await;
    assert!(health.starts_with("HTTP/1.1 503"), "{health}");
    let body: serde_json::Value =
        serde_json::from_str(health.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(body["healthy"], false);
    assert!(context.get::<SettingsProvider>().is_err());
    assert!(context.get::<PermissionApprovalService>().is_err());
    let create = http::request(address, "POST", "/api/v2/session", "{}").await;
    assert!(create.starts_with("HTTP/1.1 503"), "{create}");

    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(15), server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(fs::read_to_string(primary).unwrap(), "unreadable database");
}

#[path = "tests/schema_migration.rs"]
mod schema_migration;
#[path = "tests/wal_archive.rs"]
mod wal_archive;

fn publish_backup(data: &Path, day: &str, session: &str, schema: &str) {
    let directory = data.join("backups").join(format!("daily-{day}"));
    fs::create_dir_all(&directory).unwrap();
    let store = SqliteStore::open_in_memory().unwrap();
    store
        .create_workspace("w", "u", ".", "policy", NOW)
        .unwrap();
    store
        .create_session(session, "w", "c", "2027-02-20T00:00:00Z", NOW)
        .unwrap();
    store
        .save_snapshot("s", session, 0, "{}", "digest", schema, NOW)
        .unwrap();
    store
        .create_backup(directory.join("database.sqlite"))
        .unwrap()
        .write_json(directory.join("manifest.json"))
        .unwrap();
}

#[test]
fn chooses_latest_compatible_backup_and_reuses_copy_without_touching_primary() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path();
    let db = data.join("db");
    fs::create_dir_all(&db).unwrap();
    for (file_name, bytes) in [
        ("codeagent.sqlite", "unreadable database"),
        ("codeagent.sqlite-wal", "original WAL"),
        ("codeagent.sqlite-shm", "original shared memory"),
    ] {
        fs::write(db.join(file_name), bytes).unwrap();
    }
    publish_backup(data, "2026-11-19", "oldest", "v1");
    publish_backup(data, "2026-11-20", "compatible", "v1");
    publish_backup(data, "2026-11-21", "future-schema", "future");
    publish_backup(data, "2026-11-22", "corrupt", "v1");
    let bad_file = data.join("backups/daily-2026-11-22/database.sqlite");
    let original = fs::read(&bad_file).unwrap();
    fs::write(&bad_file, vec![0; original.len()]).unwrap();

    let recovered = recover_latest_backup(data).unwrap().unwrap();
    assert!(recovered.store.session_exists("compatible").unwrap());
    assert!(!recovered.store.session_exists("oldest").unwrap());
    assert!(!recovered.store.session_exists("corrupt").unwrap());
    assert_eq!(
        fs::read_to_string(db.join("codeagent.sqlite")).unwrap(),
        "unreadable database"
    );
    assert_eq!(
        fs::read_to_string(db.join("codeagent.sqlite-wal")).unwrap(),
        "original WAL"
    );
    assert_eq!(
        fs::read_to_string(db.join("codeagent.sqlite-shm")).unwrap(),
        "original shared memory"
    );
    assert_eq!(fs::read_dir(db.join("maintenance")).unwrap().count(), 1);
    let reopened = recover_latest_backup(data).unwrap().unwrap();
    assert_eq!(reopened.path, recovered.path);
    assert_eq!(fs::read_dir(db.join("maintenance")).unwrap().count(), 1);
}

#[test]
fn ignores_unpublished_and_unusable_backups_without_creating_a_database() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path();
    fs::create_dir(data.join("db")).unwrap();
    assert!(recover_latest_backup(data).unwrap().is_none());
    publish_backup(data, "2026-11-32", "out-of-calendar", "v1");
    publish_backup(data, "2026-11-22", "wrong-schema", "future");
    fs::create_dir(data.join("backups/.tmp-prepublication")).unwrap();
    assert!(recover_latest_backup(data).unwrap().is_none());
    assert!(!data.join("db/codeagent.sqlite").exists());
    assert_eq!(
        fs::read_dir(data.join("db/maintenance")).unwrap().count(),
        0
    );
}

#[test]
fn only_corruption_and_recovery_errors_enable_an_automatic_fallback() {
    for code in [
        rusqlite::ffi::SQLITE_CORRUPT,
        rusqlite::ffi::SQLITE_NOTADB,
        rusqlite::ffi::SQLITE_BUSY,
        rusqlite::ffi::SQLITE_PERM,
        rusqlite::ffi::SQLITE_IOERR,
        rusqlite::ffi::SQLITE_READONLY,
    ] {
        let error = StorageError::Sqlite(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(code),
            None,
        ));
        assert_eq!(
            is_recoverable_open_failure(&io::Error::other(error)),
            matches!(
                code,
                rusqlite::ffi::SQLITE_CORRUPT | rusqlite::ffi::SQLITE_NOTADB
            )
        );
    }
    assert!(is_recoverable_open_failure(&io::Error::other(
        StorageError::Recovery("declared".into())
    )));
    assert!(!is_recoverable_open_failure(&io::Error::from(
        io::ErrorKind::PermissionDenied
    )));
}

#[test]
fn probe_preserves_unreadable_primary_and_original_sidecars() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("codeagent.sqlite");
    let artifacts = [
        (path.clone(), "invalid database"),
        (append_suffix(&path, "-wal"), "original WAL"),
        (append_suffix(&path, "-shm"), "original SHM"),
        (
            append_suffix(&path, "-journal"),
            "original rollback journal",
        ),
    ];
    for (file, text) in &artifacts {
        fs::write(file, text).unwrap();
    }
    let failure = match open_primary(&path, 8, &temp.path().join("backups")) {
        Ok(_) => panic!("invalid database opened"),
        Err(error) => error,
    };
    assert!(is_recoverable_open_failure(&failure));
    for (file, text) in artifacts {
        assert_eq!(fs::read_to_string(file).unwrap(), text);
    }
    assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 4);
}

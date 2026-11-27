//! 验证维护恢复对原备份、目标位置和 SQLite 连接权限的约束。

use super::*;

const NOW: &str = "2026-11-22T00:00:00Z";

fn backup_with_session(path: &Path, schema: &str) -> BackupManifest {
    let store = SqliteStore::open_in_memory().unwrap();
    store
        .create_workspace("w", "u", "resources/storage", "policy", NOW)
        .unwrap();
    store
        .create_session("s", "w", "c", "2027-02-20T00:00:00Z", NOW)
        .unwrap();
    store
        .save_snapshot("snap", "s", 0, "{}", "digest", schema, NOW)
        .unwrap();
    store.create_backup(path).unwrap()
}

#[test]
fn maintenance_recovery_reuses_exact_image_and_enforces_sqlite_read_only() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("backup.sqlite");
    let destination = temp.path().join("maintenance.sqlite");
    let manifest = backup_with_session(&source, "v1");
    let original = fs::read(&source).unwrap();
    for _ in 0..2 {
        let reader =
            SqliteStore::open_maintenance_backup(&source, &manifest, &destination, "v1").unwrap();
        assert!(reader.session_exists("s").unwrap());
        assert!(matches!(
            reader.create_workspace("cannot-write", "u", "elsewhere", "policy", NOW),
            Err(StorageError::Sqlite(rusqlite::Error::SqliteFailure(error, _)))
                if error.code == rusqlite::ErrorCode::ReadOnly
        ));
    }
    assert_eq!(fs::read(&destination).unwrap(), original);
    assert_eq!(fs::read(&source).unwrap(), original);
    assert!(sidecars(&destination).all(|path| !path.exists()));
}

#[test]
fn maintenance_recovery_rejects_incompatible_schema_and_occupied_target() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("backup.sqlite");
    let destination = temp.path().join("maintenance.sqlite");
    let manifest = backup_with_session(&source, "future");
    assert!(matches!(
        SqliteStore::open_maintenance_backup(&source, &manifest, &destination, "v1"),
        Err(BackupError::Invalid(_))
    ));
    assert!(!destination.exists());
    fs::write(&destination, b"unrelated bytes").unwrap();
    assert!(matches!(
        SqliteStore::open_maintenance_backup(&source, &manifest, &destination, "future"),
        Err(BackupError::DestinationOccupied(_))
    ));
    assert_eq!(fs::read(&destination).unwrap(), b"unrelated bytes");
}

#[test]
fn maintenance_recovery_refuses_existing_sidecar_and_tampered_backup() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("backup.sqlite");
    let destination = temp.path().join("maintenance.sqlite");
    let manifest = backup_with_session(&source, "v1");
    let spare = sidecars(&destination).next().unwrap();
    fs::write(&spare, b"not part of recovery").unwrap();
    assert!(matches!(
        SqliteStore::open_maintenance_backup(&source, &manifest, &destination, "v1"),
        Err(BackupError::DestinationOccupied(_))
    ));
    assert_eq!(fs::read(&spare).unwrap(), b"not part of recovery");
    assert!(!destination.exists());
    fs::remove_file(spare).unwrap();
    fs::write(&source, vec![0; manifest.file_size_bytes as usize]).unwrap();
    assert!(matches!(
        SqliteStore::open_maintenance_backup(&source, &manifest, &destination, "v1"),
        Err(BackupError::Invalid(_))
    ));
    assert!(!destination.exists());
}

#[test]
fn concurrent_duplicate_recovery_converges_to_one_verified_copy() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("backup.sqlite");
    let destination = temp.path().join("maintenance.sqlite");
    let manifest = backup_with_session(&source, "v1");
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let recover = || {
            barrier.wait();
            assert!(
                SqliteStore::open_maintenance_backup(&source, &manifest, &destination, "v1")
                    .unwrap()
                    .session_exists("s")
                    .unwrap()
            );
        };
        let other = scope.spawn(recover);
        recover();
        other.join().unwrap();
    });
    assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 2);
}

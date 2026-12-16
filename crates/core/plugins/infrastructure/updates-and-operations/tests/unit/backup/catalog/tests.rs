use super::*;
use std::fs;

#[test]
fn names_daily_manual_and_migration_bundles() {
    assert_eq!(date_suffix("daily-2024-02-29"), Some("2024-02-29"));
    assert_eq!(date_suffix("daily-2023-02-29"), None);
    assert_eq!(date_suffix("daily-2024-13-01"), None);
    assert_eq!(date_suffix("daily-2024-00-10"), None);
    assert_eq!(date_suffix("daily-2024-01-00"), None);
    assert_eq!(date_suffix("daily-2024-1-01"), None);
    assert_eq!(date_suffix("manual-2024-01-01"), None);

    assert!(is_manual_name(&format!("manual-{}", "a".repeat(64))));
    assert!(!is_manual_name(&format!("manual-{}", "A".repeat(64))));
    assert!(!is_manual_name(&format!("manual-{}", "a".repeat(63))));
    assert!(is_migration_name(&format!("migration-{}", "0".repeat(64))));
    assert!(!is_migration_name(&format!("migration-{}", "g".repeat(64))));
    assert!(is_backup_name("daily-2024-02-29"));
    assert!(!is_backup_name("daily-2023-02-29"));
    assert!(is_backup_name(&format!("manual-{}", "b".repeat(64))));
}

#[test]
fn directory_and_file_checks_reject_unusable_entries() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("file");
    fs::write(&file, b"contents").unwrap();
    assert!(plain_directory(root.path()).unwrap());
    assert!(!plain_directory(&file).unwrap());
    assert!(require_regular(&fs::symlink_metadata(&file).unwrap()).is_ok());
    assert!(require_regular(&fs::symlink_metadata(root.path()).unwrap()).is_err());
    assert_eq!(
        plain_directory(&root.path().join("missing"))
            .unwrap_err()
            .kind(),
        io::ErrorKind::NotFound
    );
}

#[test]
fn removes_daily_bundle_with_optional_legacy_attachments() {
    let root = tempfile::tempdir().unwrap();
    let bundle = root.path().join("daily-2024-01-01");
    fs::create_dir(&bundle).unwrap();
    fs::write(bundle.join(DATABASE_FILE), b"database").unwrap();
    fs::write(bundle.join(MANIFEST_FILE), b"{}").unwrap();
    remove_daily_backup(&bundle).unwrap();
    assert!(!bundle.exists());

    let legacy = root.path().join("daily-2024-01-02");
    fs::create_dir(&legacy).unwrap();
    fs::write(legacy.join(DATABASE_FILE), b"database").unwrap();
    fs::write(legacy.join(MANIFEST_FILE), b"{}").unwrap();
    fs::write(legacy.join(LEGACY_WAL_FILE), b"wal").unwrap();
    fs::write(legacy.join(LEGACY_WAL_MANIFEST_FILE), b"manifest").unwrap();
    remove_daily_backup(&legacy).unwrap();
    assert!(!legacy.exists());
}

#[test]
fn validates_manifest_size_and_restricts_migration_attachments() {
    let root = tempfile::tempdir().unwrap();
    let daily = root.path().join("daily-2024-01-01");
    fs::create_dir(&daily).unwrap();
    fs::write(daily.join(DATABASE_FILE), b"database").unwrap();
    fs::write(daily.join(MANIFEST_FILE), b"{}").unwrap();
    fs::write(daily.join(LEGACY_WAL_FILE), b"wal").unwrap();
    validate_bundle_layout(&daily).unwrap();
    validate_bundle_size(&daily, 8).unwrap();
    assert_eq!(
        validate_bundle_size(&daily, 7).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );

    fs::write(daily.join(MIGRATION_BASE_FILE), b"original").unwrap();
    assert_eq!(
        validate_bundle_layout(&daily).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    let migration = root.path().join(format!("migration-{}", "a".repeat(64)));
    fs::rename(daily, &migration).unwrap();
    validate_bundle_layout(&migration).unwrap();
}

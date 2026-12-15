//! 核验启动升级先发布快照和 WAL，并在迁移损坏时保留主库。

use super::*;
use crate::service::backup_catalog::{MIGRATION_PREFIX, MIGRATION_WAL_FILE};
use rusqlite::Connection;

#[test]
fn startup_publishes_committed_snapshot_and_raw_wal_before_migrating() {
    let temp = tempfile::tempdir().unwrap();
    let db = previous_database(temp.path());
    // 连接保持打开以保证升级前仍有已提交但未 checkpoint 的 WAL。
    let old = Connection::open(&db).unwrap();
    old.execute(
        "UPDATE sessions SET retention_until = '2027-01-01T00:00:00Z'",
        [],
    )
    .unwrap();
    let previous_wal = fs::read(append_suffix(&db, "-wal")).unwrap();
    let backups = temp.path().join("backups");

    drop(open_primary(&db, 1, &backups).unwrap());
    let mut packages = fs::read_dir(&backups).unwrap();
    let archive = packages.next().unwrap().unwrap().path();
    assert!(packages.next().is_none());
    assert!(
        archive
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with(MIGRATION_PREFIX)
    );
    assert_eq!(
        fs::read(archive.join(MIGRATION_WAL_FILE)).unwrap(),
        previous_wal
    );
    let saved = Connection::open(archive.join(DATABASE_FILE)).unwrap();
    let row: (String, bool) = saved
        .query_row(
            "SELECT retention_until, EXISTS(SELECT 1 FROM _sqlx_migrations WHERE version = 13)
             FROM sessions WHERE session_id = 'existing'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(row, ("2027-01-01T00:00:00Z".to_owned(), false));
    drop(saved);

    let audit: i64 = old
        .query_row(
            "SELECT count(*) FROM audit_records WHERE action = 'schema_migration'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(audit, 1);
    old.execute(
        "UPDATE _sqlx_migrations SET checksum = X'A1' WHERE version = 13",
        [],
    )
    .unwrap();
    drop(old);

    let before_failed_open = fs::read(&db).unwrap();
    let error = open_primary(&db, 1, &backups).err().unwrap();
    assert!(is_recoverable_open_failure(&error));
    assert_eq!(fs::read(&db).unwrap(), before_failed_open);
    let recovered = recover_latest_backup(temp.path()).unwrap().unwrap();
    assert!(recovered.store.session_exists("existing").unwrap());
}

#[test]
fn cannot_apply_pending_migrations_without_publishing_the_backup() {
    let temp = tempfile::tempdir().unwrap();
    let db = previous_database(temp.path());
    let backups = temp.path().join("backups");
    fs::write(&backups, b"occupied").unwrap();
    assert!(open_primary(&db, 1, &backups).is_err());
    let unchanged: bool = Connection::open(&db)
        .unwrap()
        .query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM _sqlx_migrations WHERE version = 13)",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(unchanged);
}

#[test]
fn a_rusqlite_only_primary_keeps_its_content_when_history_is_adopted() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("db");
    fs::create_dir(&dir).unwrap();
    let db = dir.join(DATABASE_FILE);
    let legacy = Connection::open(&db).unwrap();
    // 使用切换到 SQLx 前发布的 001 至 012 脚本，保留备份校验所需的读取视图。
    for script in [
        include_str!("../../../../../../../../migrations/001_workspaces_devices.sql"),
        include_str!("../../../../../../../../migrations/002_sessions_branches_config.sql"),
        include_str!("../../../../../../../../migrations/003_turns_queue_invocations.sql"),
        include_str!("../../../../../../../../migrations/004_events_snapshots_checkpoints.sql"),
        include_str!("../../../../../../../../migrations/005_plugins_tokens.sql"),
        include_str!("../../../../../../../../migrations/006_attachments_audit_notifications.sql"),
        include_str!("../../../../../../../../migrations/007_memory_fts.sql"),
        include_str!("../../../../../../../../migrations/008_turn_command_receipts.sql"),
        include_str!("../../../../../../../../migrations/009_session_create_receipts.sql"),
        include_str!("../../../../../../../../migrations/010_http_approval_bindings.sql"),
        include_str!("../../../../../../../../migrations/011_checkpoint_approval_links.sql"),
        include_str!("../../../../../../../../migrations/012_text_provider_bindings.sql"),
    ] {
        legacy.execute_batch(script).unwrap();
    }
    legacy
        .execute(
            "INSERT INTO workspaces VALUES ('work', 'local-user', '.', 'policy', ?1, ?1)",
            [NOW],
        )
        .unwrap();
    legacy
        .execute(
            "INSERT INTO sessions VALUES
             ('existing', 'work', 'Idle', 1, 'config', '2027-02-20T00:00:00Z', ?1, ?1, NULL)",
            [NOW],
        )
        .unwrap();
    legacy
        .execute(
            "INSERT INTO notifications VALUES ('legacy', 'event', 'local-user', 'security', 'Pending', ?1)",
            [NOW],
        )
        .unwrap();
    drop(legacy);
    let backups = temp.path().join("backups");
    let store = open_primary(&db, 1, &backups).unwrap();
    assert!(store.session_exists("existing").unwrap());
    let raw_connection = Connection::open(&db).unwrap();
    let adopted: bool = raw_connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM _sqlx_migrations WHERE version = 1 AND success)
                 AND EXISTS(SELECT 1 FROM _sqlx_migrations WHERE version = 21 AND success)
                 AND EXISTS(SELECT 1 FROM notifications
                            WHERE notification_id = 'legacy' AND resource_version IS NULL)",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(adopted);
    assert_eq!(fs::read_dir(&backups).unwrap().count(), 1);
    let reverted = recover_latest_backup(temp.path()).unwrap().unwrap();
    assert!(reverted.store.session_exists("existing").unwrap());
    assert!(reverted.manifest.migrations.is_empty());
}

#[test]
fn reuse_rejects_a_verified_image_swapped_into_another_raw_archive() {
    let temp = tempfile::tempdir().unwrap();
    let db = previous_database(temp.path());
    let backup_root = temp.path().join("backups");
    let copied = temp.path().join("preflight.sqlite");
    fs::copy(&db, &copied).unwrap();
    migration_backup::prepare(&db, &copied, &backup_root).unwrap();
    migration_backup::prepare(&db, &copied, &backup_root).unwrap();
    let mut archives = fs::read_dir(&backup_root).unwrap();
    let archive = archives.next().unwrap().unwrap().path();
    assert!(archives.next().is_none());
    let replacement = SqliteStore::open_in_memory().unwrap();
    replacement
        .create_workspace("elsewhere", "local-user", ".", "policy", NOW)
        .unwrap();
    let unrelated = temp.path().join("unrelated.sqlite");
    let unrelated_manifest = replacement.create_backup(&unrelated).unwrap();
    fs::copy(unrelated, archive.join(DATABASE_FILE)).unwrap();
    let replacement_manifest = temp.path().join("replacement.json");
    unrelated_manifest
        .write_json(&replacement_manifest)
        .unwrap();
    fs::copy(replacement_manifest, archive.join("manifest.json")).unwrap();
    let primary = fs::read(&db).unwrap();
    assert!(migration_backup::prepare(&db, &copied, &backup_root).is_err());
    assert_eq!(fs::read(&db).unwrap(), primary);
    assert!(recover_latest_backup(temp.path()).unwrap().is_none());
}

fn previous_database(data: &Path) -> PathBuf {
    let dir = data.join("db");
    fs::create_dir(&dir).unwrap();
    let db = dir.join(DATABASE_FILE);
    let store = SqliteStore::open(&db).unwrap();
    store
        .create_workspace("work", "local-user", ".", "policy", NOW)
        .unwrap();
    store
        .create_session("existing", "work", "config", "2027-02-20T00:00:00Z", NOW)
        .unwrap();
    drop(store);
    let previous = Connection::open(&db).unwrap();
    previous
        .execute_batch(
            "DELETE FROM _sqlx_migrations WHERE version = 13;
             DELETE FROM schema_migrations WHERE version = '013';",
        )
        .unwrap();
    db
}

#[test]
fn interrupted_migration_pins_one_verified_image_until_successful_readiness() {
    let temp = tempfile::tempdir().unwrap();
    let path = previous_database(temp.path());
    let backups = temp.path().join("backups");
    let fence = open_deletion_fence(path.parent().unwrap()).unwrap();
    let store = open_startup_primary(&path, 1, &backups, &fence).unwrap();
    fence.backfill_from_primary(&store).unwrap();
    drop(store);
    let before = fs::read(&path).unwrap();
    let name = pending_backup(&backups).unwrap().unwrap();
    assert!(open_startup_primary(&path, 1, &backups, &fence).is_err());
    assert!(open_present_primary(&path, 1, &backups).is_err());
    let recovered = recover_pending(temp.path(), &fence, &name).unwrap();
    assert!(recovered.store.session_exists("existing").unwrap());
    assert!(
        recovered
            .store
            .create_workspace("blocked", "local-user", ".", "policy", NOW)
            .is_err()
    );
    assert_eq!(fs::read(&path).unwrap(), before);
    assert!(recover_pending(temp.path(), &fence, "../db").is_err());
    assert_eq!(
        pending_backup(&backups).unwrap().as_deref(),
        Some(name.as_str())
    );
}

#[test]
fn ready_after_migration_allows_another_normal_boot_and_preserves_the_archive() {
    let temp = tempfile::tempdir().unwrap();
    let path = previous_database(temp.path());
    let backups = temp.path().join("backups");
    let fence = open_deletion_fence(path.parent().unwrap()).unwrap();
    drop(open_startup_primary(&path, 1, &backups, &fence).unwrap());
    let name = pending_backup(&backups).unwrap().unwrap();
    confirm_startup(&backups).unwrap();
    assert!(pending_backup(&backups).unwrap().is_none());
    assert!(backups.join(name).join(DATABASE_FILE).exists());
    let store = open_startup_primary(&path, 1, &backups, &fence).unwrap();
    assert!(store.session_exists("existing").unwrap());
    assert!(pending_backup(&backups).unwrap().is_none());
}

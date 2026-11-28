//! 使用独立 SQLite 写入产生原生 WAL，演练启动选择和同基线回退。

use super::*;
use codeagent_plugin_session_management::storage::{BackupManifest, WalArchive, WalSegment};
use rusqlite::Connection;
use sha2::{Digest, Sha256};

struct Fixture {
    archive: tempfile::TempDir,
    manifest_path: PathBuf,
    segment_path: PathBuf,
    base: BackupManifest,
    archive_manifest: WalArchive,
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn verified_archive() -> Fixture {
    let archive = tempfile::tempdir().unwrap();
    let root = archive.path();
    publish_backup(root, "2026-11-22", "session", "v1");
    let bundle = root.join("backups/daily-2026-11-22");
    let base = BackupManifest::read_json(bundle.join("manifest.json")).unwrap();
    let writer = root.join("writer.sqlite");
    fs::copy(bundle.join(DATABASE_FILE), &writer).unwrap();
    let db = Connection::open(&writer).unwrap();
    let mode: String = db
        .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    db.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
    let wal_mode_base_sha256 = digest(&fs::read(&writer).unwrap());
    db.execute(
        "INSERT INTO events(event_id, session_id, sequence, event_type, event_version, payload_json,
           payload_digest, occurred_at) VALUES ('added', 'session', 1, 'message.saved', 1, '{}', 'legacy', ?1)",
        [NOW],
    ).unwrap();
    let wal = fs::read(append_suffix(&writer, "-wal")).unwrap();
    let page_size = u32::from_be_bytes(wal[8..12].try_into().unwrap()) as u64;
    let expected = SqliteStore::create_recoverable_file_backup(
        &writer,
        root.join("expected.sqlite"),
        "v1",
        || false,
    )
    .unwrap();
    let directory = root.join("backups/trusted-wal-v1").join(&base.sha256);
    fs::create_dir_all(&directory).unwrap();
    let manifest_path = directory.join("archive.json");
    let segment_path = directory.join("segment-0001.wal");
    let archive_manifest = WalArchive {
        format_version: 1,
        base_sha256: base.sha256.clone(),
        wal_mode_base_sha256,
        final_image_sha256: expected.sha256,
        segments: vec![WalSegment {
            first_frame: 1,
            last_frame: (wal.len() as u64 - 32) / (page_size + 24),
            sha256: digest(&wal),
        }],
    };
    fs::write(&segment_path, wal).unwrap();
    fs::write(
        &manifest_path,
        serde_json::to_vec(&archive_manifest).unwrap(),
    )
    .unwrap();
    drop(db);
    Fixture {
        archive,
        manifest_path,
        segment_path,
        base,
        archive_manifest,
    }
}

#[test]
fn startup_recovers_an_exact_trusted_wal_extension_into_read_only_maintenance() {
    let fixture = verified_archive();
    let root = fixture.archive.path();
    let recovered = recover_latest_backup(root).unwrap().unwrap();
    assert_eq!(
        recovered.manifest.sha256,
        fixture.archive_manifest.final_image_sha256
    );
    assert_eq!(
        recovered.manifest.completed_at_unix_seconds,
        fixture.base.completed_at_unix_seconds
    );
    assert_eq!(recovered.store.event_head("session").unwrap(), Some(1));
    assert!(
        recovered
            .store
            .create_workspace("blocked", "u", ".", "p", NOW)
            .is_err()
    );
    assert_eq!(
        fs::read_dir(root.join("db/maintenance")).unwrap().count(),
        1
    );
    let repeat = recover_latest_backup(root).unwrap().unwrap();
    assert_eq!(repeat.path, recovered.path);
    assert!(!root.join("db/codeagent.sqlite").exists());
}

#[test]
fn rejected_wal_bytes_leave_the_same_verified_full_backup_recoverable() {
    let fixture = verified_archive();
    let root = fixture.archive.path();
    let mut segment = fs::read(&fixture.segment_path).unwrap();
    *segment.last_mut().unwrap() ^= 1;
    fs::write(&fixture.segment_path, segment).unwrap();
    let recovered = recover_latest_backup(root).unwrap().unwrap();
    assert_eq!(recovered.manifest.sha256, fixture.base.sha256);
    assert_eq!(recovered.store.event_head("session").unwrap(), Some(0));
    assert_eq!(
        fs::read_dir(root.join("db/maintenance")).unwrap().count(),
        1
    );
}

#[test]
fn startup_rejects_an_oversized_archive_manifest_even_when_its_prefix_is_valid() {
    let fixture = verified_archive();
    let mut manifest = fs::read(&fixture.manifest_path).unwrap();
    manifest.resize(128 * 1024, b' ');
    fs::write(&fixture.manifest_path, manifest).unwrap();
    let recovered = recover_latest_backup(fixture.archive.path())
        .unwrap()
        .unwrap();
    assert_eq!(recovered.manifest.sha256, fixture.base.sha256);
    assert_eq!(recovered.store.event_head("session").unwrap(), Some(0));
}

#[tokio::test]
async fn a_damaged_primary_uses_the_replayed_image_without_modifying_the_original_files() {
    let fixture = verified_archive();
    let root = fixture.archive.path();
    let database = root.join("db");
    fs::create_dir(&database).unwrap();
    let primary = database.join("codeagent.sqlite");
    let damaged = vec![b'x'; 4096];
    let wal_path = append_suffix(&primary, "-wal");
    fs::write(&primary, &damaged).unwrap();
    fs::write(&wal_path, b"damaged WAL").unwrap();
    let _local = crate::service::LocalService::open(root, "127.0.0.1:0".parse().unwrap(), "token")
        .await
        .unwrap();
    let status = crate::service::StatusFile::new(root)
        .read()
        .unwrap()
        .unwrap();
    assert_eq!(status.state, crate::service::ServiceState::Maintenance);
    let restored = database.join("maintenance").join(format!(
        "{}.sqlite",
        fixture.archive_manifest.final_image_sha256
    ));
    let copy =
        Connection::open_with_flags(restored, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let head: i64 = copy
        .query_row(
            "SELECT MAX(sequence) FROM events WHERE session_id = 'session'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(head, 1);
    assert_eq!(fs::read(primary).unwrap(), damaged);
    assert_eq!(fs::read(wal_path).unwrap(), b"damaged WAL");
}

#[tokio::test]
async fn a_primary_with_an_inconsistent_index_still_tries_the_trusted_wal() {
    for malformed_page in [false, true] {
        let fixture = verified_archive();
        let root = fixture.archive.path();
        let database = root.join("db");
        fs::create_dir(&database).unwrap();
        let primary = database.join("codeagent.sqlite");
        create_primary_with_probe_index(&primary, malformed_page);
        let damaged = fs::read(&primary).unwrap();

        let service = crate::service::LocalService::open_with_launcher(
            root,
            "127.0.0.1:0".parse().unwrap(),
            "token",
            &codeagent_plugin_configuration_and_feature_flags::Profile::default(),
            codeagent_plugin_extension_management::TrustedKeyRing::default(),
            |service| {
                assert_ne!(service.local_addr()?.port(), 0);
                assert!(service.device_credentials().is_none());
                Ok(())
            },
        )
        .await
        .unwrap();
        let status = crate::service::StatusFile::new(root)
            .read()
            .unwrap()
            .unwrap();
        assert_eq!(status.state, crate::service::ServiceState::Maintenance);
        assert!(
            database
                .join("maintenance")
                .join(format!(
                    "{}.sqlite",
                    fixture.archive_manifest.final_image_sha256
                ))
                .is_file()
        );
        assert_eq!(fs::read(&primary).unwrap(), damaged);
        drop(service);
    }
}

#[tokio::test]
async fn a_valid_primary_with_an_invalid_snapshot_remains_the_diagnostic_source() {
    let fixture = verified_archive();
    let root = fixture.archive.path();
    let database = root.join("db");
    fs::create_dir(&database).unwrap();
    let primary = database.join("codeagent.sqlite");
    let store = SqliteStore::open(&primary).unwrap();
    store
        .create_workspace("w", "u", ".", "policy", NOW)
        .unwrap();
    store
        .create_session("primary-only", "w", "c", "2027-02-20T00:00:00Z", NOW)
        .unwrap();
    store
        .save_snapshot("s", "primary-only", 0, "{}", "digest", "future", NOW)
        .unwrap();
    drop(store);

    let service = crate::service::LocalService::open_with_launcher(
        root,
        "127.0.0.1:0".parse().unwrap(),
        "token",
        &codeagent_plugin_configuration_and_feature_flags::Profile::default(),
        codeagent_plugin_extension_management::TrustedKeyRing::default(),
        |service| {
            assert!(service.device_credentials().is_none());
            assert!(
                service
                    .state
                    .storage
                    .as_ref()
                    .unwrap()
                    .session_exists("primary-only")
                    .unwrap()
            );
            Ok(())
        },
    )
    .await
    .unwrap();
    let status = crate::service::StatusFile::new(root)
        .read()
        .unwrap()
        .unwrap();
    assert_eq!(status.state, crate::service::ServiceState::Maintenance);
    assert!(!database.join("maintenance").exists());
    drop(service);
}

fn create_primary_with_probe_index(primary: &Path, malformed_page: bool) {
    drop(SqliteStore::open(primary).unwrap());
    let writer = Connection::open(primary).unwrap();
    writer
        .execute_batch(
            "CREATE TABLE recovery_probe(id INTEGER PRIMARY KEY, value TEXT);
             CREATE INDEX recovery_probe_value ON recovery_probe(value);
             INSERT INTO recovery_probe(value) VALUES ('index-probe-value');",
        )
        .unwrap();
    let page_size: usize = writer
        .query_row("PRAGMA page_size", [], |row| row.get(0))
        .unwrap();
    let page: usize = writer
        .query_row(
            "SELECT rootpage FROM sqlite_schema WHERE name = 'recovery_probe_value'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    writer.close().unwrap();
    let mut bytes = fs::read(primary).unwrap();
    let page_start = (page - 1) * page_size;
    if malformed_page {
        bytes[page_start] = 0;
    } else {
        let marker = b"index-probe-value";
        let position = bytes[page_start..page_start + page_size]
            .windows(marker.len())
            .position(|value| value == marker)
            .unwrap();
        bytes[page_start + position] = b'z';
    }
    fs::write(primary, bytes).unwrap();

    // 此类损坏仍可打开数据库并读 schema，必须执行完整性检查才能发现。
    let reader =
        Connection::open_with_flags(primary, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    assert_eq!(
        reader
            .query_row("SELECT id FROM recovery_probe NOT INDEXED", [], |row| row
                .get::<_, i64>(
                0
            ))
            .unwrap(),
        1
    );
}

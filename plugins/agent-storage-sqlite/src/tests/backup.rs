//! 验证在线备份、摘要校验和无覆盖恢复。

use super::*;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

const NOW: &str = "2026-11-22T00:00:00Z";

fn populate(path: &Path) -> SqliteStore {
    let store = SqliteStore::open(path).unwrap();
    store
        .create_workspace("w", "u", "/workspace", "p", NOW)
        .unwrap();
    store
        .create_session("s", "w", "c", "2027-02-20T00:00:00Z", NOW)
        .unwrap();
    append_event(&store, "event-1");
    store
}

fn append_event(store: &SqliteStore, event_id: &str) {
    store
        .append_event(
            event_id,
            "s",
            None,
            "message.saved",
            1,
            Some("{}"),
            "digest",
            None,
            NOW,
        )
        .unwrap();
}

#[test]
fn online_backup_restores_the_committed_wal_without_later_events() {
    let dir = tempfile::tempdir().unwrap();
    let live = dir.path().join("live.sqlite");
    let store = populate(&live);
    assert!(
        fs::metadata(dir.path().join("live.sqlite-wal"))
            .unwrap()
            .len()
            > 32
    );
    let backup = dir.path().join("backup.sqlite");
    let manifest = store.create_backup(&backup).unwrap();

    assert_eq!(
        manifest.file_size_bytes,
        fs::metadata(&backup).unwrap().len()
    );
    assert_eq!(manifest.sha256.len(), 64);
    assert_eq!(manifest.sessions[0].session_id, "s");
    assert_eq!(manifest.sessions[0].first_event_sequence, Some(1));
    assert_eq!(manifest.sessions[0].last_event_sequence, Some(1));
    assert!(!dir.path().join("backup.sqlite-wal").exists());
    append_event(&store, "event-2");
    SqliteStore::verify_backup(&backup, &manifest).unwrap();

    let recovered = dir.path().join("recovered.sqlite");
    SqliteStore::restore_backup(&backup, &manifest, &recovered).unwrap();
    assert_eq!(
        SqliteStore::open(recovered)
            .unwrap()
            .event_head("s")
            .unwrap(),
        Some(1)
    );
    assert_eq!(store.event_head("s").unwrap(), Some(2));
}

#[test]
fn altered_backup_or_manifest_is_rejected_without_publishing_a_file() {
    let dir = tempfile::tempdir().unwrap();
    let store = populate(&dir.path().join("live.sqlite"));
    let backup = dir.path().join("backup.sqlite");
    let manifest = store.create_backup(&backup).unwrap();
    let recovered = dir.path().join("recovered.sqlite");

    let mut altered_manifest = manifest.clone();
    altered_manifest.sessions[0].last_event_sequence = Some(2);
    assert!(matches!(
        SqliteStore::restore_backup(&backup, &altered_manifest, &recovered),
        Err(BackupError::Invalid(_))
    ));
    assert!(!recovered.exists());

    OpenOptions::new()
        .append(true)
        .open(&backup)
        .unwrap()
        .write_all(b"altered")
        .unwrap();
    assert!(matches!(
        SqliteStore::restore_backup(&backup, &manifest, &recovered),
        Err(BackupError::Invalid(_))
    ));
    assert!(!recovered.exists());
}

#[test]
fn backup_and_restore_never_replace_existing_databases_or_use_stale_sidecars() {
    let dir = tempfile::tempdir().unwrap();
    let live = dir.path().join("live.sqlite");
    let store = populate(&live);
    let before = fs::read(&live).unwrap();
    assert!(matches!(
        store.create_backup(&live),
        Err(BackupError::DestinationOccupied(_))
    ));

    let backup = dir.path().join("backup.sqlite");
    let manifest = store.create_backup(&backup).unwrap();
    assert!(matches!(
        SqliteStore::restore_backup(&backup, &manifest, &live),
        Err(BackupError::DestinationOccupied(_))
    ));
    assert_eq!(fs::read(&live).unwrap(), before);
    let stale_wal = dir.path().join("old.sqlite-wal");
    fs::write(&stale_wal, b"keep").unwrap();
    let stale = dir.path().join("old.sqlite");
    assert!(matches!(
        SqliteStore::restore_backup(&backup, &manifest, &stale),
        Err(BackupError::DestinationOccupied(_))
    ));
    assert!(!stale.exists());
    assert_eq!(fs::read(stale_wal).unwrap(), b"keep");
}

#[test]
fn inconsistent_event_sequence_cannot_be_published_as_a_backup() {
    let dir = tempfile::tempdir().unwrap();
    let store = populate(&dir.path().join("live.sqlite"));
    store
        .with_connection(|connection| {
            connection.execute("UPDATE events SET sequence = 3", [])?;
            Ok(())
        })
        .unwrap();
    let backup = dir.path().join("backup.sqlite");
    assert!(matches!(
        store.create_backup(&backup),
        Err(BackupError::Invalid(_))
    ));
    assert!(!backup.exists());
}

#[test]
fn versioned_manifest_can_be_reopened_without_replacing_an_existing_file() {
    let dir = tempfile::tempdir().unwrap();
    let store = populate(&dir.path().join("live.sqlite"));
    let backup = dir.path().join("backup.sqlite");
    let manifest = store.create_backup(&backup).unwrap();
    let manifest_path = dir.path().join("backup.json");

    manifest.write_json(&manifest_path).unwrap();
    assert!(matches!(
        manifest.write_json(&manifest_path),
        Err(BackupError::DestinationOccupied(_))
    ));
    let read = BackupManifest::read_json(&manifest_path).unwrap();
    assert_eq!(read, manifest);
    SqliteStore::verify_backup(&backup, &read).unwrap();

    let mut incompatible: serde_json::Value =
        serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    incompatible["format_version"] = 2.into();
    fs::write(&manifest_path, serde_json::to_vec(&incompatible).unwrap()).unwrap();
    assert!(matches!(
        BackupManifest::read_json(&manifest_path),
        Err(BackupError::Invalid(_))
    ));
}

#[test]
fn cooperative_cancellation_abandons_a_multi_step_copy_without_publishing_it() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("live.sqlite");
    let store = populate(&source);
    store
        .with_connection(|connection| {
            connection.execute(
                "UPDATE events SET payload_json = CAST(zeroblob(2097152) AS TEXT)",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    let destination = dir.path().join("cancelled.sqlite");
    let polls = Arc::new(AtomicUsize::new(0));
    let counter = polls.clone();
    let result =
        SqliteStore::create_recoverable_file_backup(&source, &destination, "v1", move || {
            counter.fetch_add(1, Ordering::Relaxed) >= 2
        });
    assert!(matches!(result, Err(BackupError::Cancelled)));
    assert!(polls.load(Ordering::Relaxed) >= 3);
    assert!(!destination.exists());
    assert_eq!(store.event_head("s").unwrap(), Some(1));
}

#[test]
fn recoverable_backup_rejects_multiple_active_turns_in_one_session() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("live.sqlite");
    let store = populate(&source);
    store
        .create_branch("b", "s", None, "fork", "c", "{}", NOW)
        .unwrap();
    for turn in ["t1", "t2"] {
        store
            .create_turn(turn, "s", "b", "input", "c", "{}", "{}", "{}", NOW)
            .unwrap();
    }
    store
        .with_connection(|connection| {
            connection.execute("UPDATE turns SET state = 'Running', state_version = 2", [])?;
            Ok(())
        })
        .unwrap();
    assert_eq!(
        store.scan_recovery("v1").unwrap().state,
        RecoveryState::Ready
    );
    assert!(matches!(
        store.restore_turn_queue(),
        Err(StorageError::Recovery(_))
    ));

    let destination = dir.path().join("unrecoverable.sqlite");
    assert!(matches!(
        SqliteStore::create_recoverable_file_backup(&source, &destination, "v1", || false),
        Err(BackupError::Invalid(detail)) if detail.contains("multiple active Turns")
    ));
    assert!(!destination.exists());
    assert_eq!(store.load_turn("t1").unwrap().unwrap().state, "Running");
}

#[test]
fn recoverable_verification_rejects_an_unbound_legacy_queue_without_modifying_the_source() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("live.sqlite");
    let store = populate(&source);
    store
        .admit_queue_entry("s", "q", "r", "key", "opaque-ref", NOW)
        .unwrap();
    assert_eq!(
        store.scan_recovery("v1").unwrap().state,
        RecoveryState::Ready
    );

    let destination = dir.path().join("legacy.sqlite");
    let manifest = SqliteStore::create_file_backup(&source, &destination).unwrap();
    SqliteStore::verify_backup(&destination, &manifest).unwrap();
    assert!(matches!(
        SqliteStore::verify_recoverable_backup(&destination, &manifest, "v1", || false),
        Err(BackupError::Invalid(detail)) if detail.contains("unbound or ambiguous")
    ));
    assert_eq!(store.event_head("s").unwrap(), Some(1));
    assert!(matches!(
        store.restore_turn_queue(),
        Err(StorageError::Recovery(_))
    ));
}

#[test]
fn recoverable_backup_plans_a_suspension_but_leaves_it_to_startup() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("live.sqlite");
    let store = populate(&source);
    store
        .create_branch("b", "s", None, "fork", "c", "{}", NOW)
        .unwrap();
    store
        .create_turn("t", "s", "b", "input", "c", "{}", "{}", "{}", NOW)
        .unwrap();
    store
        .with_connection(|connection| {
            connection.execute("UPDATE turns SET state = 'Running', state_version = 2", [])?;
            Ok(())
        })
        .unwrap();

    let destination = dir.path().join("backup.sqlite");
    let manifest =
        SqliteStore::create_recoverable_file_backup(&source, &destination, "v1", || false).unwrap();
    SqliteStore::verify_recoverable_backup(&destination, &manifest, "v1", || false).unwrap();
    assert_eq!(manifest.sessions[0].last_event_sequence, Some(1));
    let restored_path = dir.path().join("usable.sqlite");
    SqliteStore::restore_backup(&destination, &manifest, &restored_path).unwrap();
    let restored = SqliteStore::open(restored_path).unwrap();
    assert_eq!(restored.load_turn("t").unwrap().unwrap().state, "Running");
    assert_eq!(restored.event_head("s").unwrap(), Some(1));
    let (_, turns) = restored.restore_turn_queue().unwrap();
    assert_eq!(turns[0].state, "Suspended");
    assert_eq!(restored.event_head("s").unwrap(), Some(2));
}

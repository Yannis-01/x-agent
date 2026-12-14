//! 验证每日备份跨日、重启和文件故障处理。

use super::*;
use crate::service::backup_catalog::read_completed_bundle;

#[path = "tests/retention.rs"]
mod retention;
#[path = "tests/runtime.rs"]
mod runtime;

#[tokio::test]
async fn idle_wal_base_updates_the_session_backup_position_without_an_incremental_segment() {
    use crate::{ServerState, ServiceState};
    use axum::{
        Extension,
        body::to_bytes,
        extract::{Path, State},
    };

    let (_directory, scheduler) = fixture();
    scheduler
        .run_once(Some("2026-11-22 03:00:00"), None)
        .unwrap();
    scheduler
        .store
        .append_event(
            "e2",
            "s",
            None,
            "message.saved",
            1,
            Some("{}"),
            "digest",
            None,
            "2026-11-22T00:01:00Z",
        )
        .unwrap();
    scheduler.finish_wal_capture().unwrap();
    scheduler.finish_wal_capture().unwrap();
    let candidate = super::super::backup_catalog::continuous::candidates(&scheduler.directory)
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(candidate.base.sessions[0].last_event_sequence, Some(2));
    assert!(candidate.record.is_none());
    let response = super::super::backup_status::get_session_backup(
        State(ServerState::with_storage(scheduler.store.clone())),
        Path("s".into()),
        Extension(scheduler.status.clone()),
        Extension(ServiceState::Ready),
    )
    .await;
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    let view: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(view["recoverable_cursor"], "s:2");
    assert_eq!(view["current_cursor"], "s:2");
    assert!(view["possible_event_loss_window"].is_null());
}

#[test]
fn shutdown_wal_capture_is_recoverable_without_a_daily_bundle() {
    let (directory, scheduler) = fixture();
    scheduler.finish_wal_capture().unwrap();
    scheduler
        .store
        .create_workspace(
            "wal-only",
            "local-user",
            "wal-only",
            "policy",
            "2026-11-22T00:00:00Z",
        )
        .unwrap();
    scheduler.finish_wal_capture().unwrap();
    let recovered = super::super::backup_recovery::recover_latest_backup(directory.path())
        .unwrap()
        .unwrap();
    recovered
        .store
        .create_workspace(
            "unwritable",
            "local-user",
            "unwritable",
            "policy",
            "2026-11-22T00:00:00Z",
        )
        .expect_err("maintenance recovery must be read-only");
    let opened = rusqlite::Connection::open(&recovered.path).unwrap();
    let id: String = opened
        .query_row(
            "SELECT workspace_id FROM workspaces WHERE workspace_id = 'wal-only'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(id, "wal-only");
}

#[test]
fn a_corrupt_managed_wal_segment_leaves_the_verified_generation_base_available() {
    let (directory, scheduler) = fixture();
    scheduler.finish_wal_capture().unwrap();
    scheduler
        .store
        .create_workspace("wal-only", "local-user", "wal-only", "policy", UTC_NOW)
        .unwrap();
    scheduler.finish_wal_capture().unwrap();
    let mut generations =
        super::super::backup_catalog::continuous::candidates(&scheduler.directory).unwrap();
    let generation = generations.pop().unwrap();
    let record = generation.record.unwrap();
    let segment = generation
        .path
        .join(format!("{}.wal", record.archive.segments[0].sha256));
    fs::write(segment, b"invalid native WAL").unwrap();

    let recovered = super::super::backup_recovery::recover_latest_backup(directory.path())
        .unwrap()
        .unwrap();
    assert_eq!(recovered.manifest, generation.base);
    assert_eq!(recovered.store.event_head("s").unwrap(), Some(1));
}

#[test]
fn a_later_full_image_wins_over_a_wal_point_from_the_same_second() {
    use std::time::{SystemTime, UNIX_EPOCH};

    let (directory, scheduler) = fixture();
    scheduler.finish_wal_capture().unwrap();
    scheduler
        .store
        .create_workspace("wal-only", "local-user", "wal-only", "policy", UTC_NOW)
        .unwrap();
    scheduler.finish_wal_capture().unwrap();
    let generation = super::super::backup_catalog::continuous::candidates(&scheduler.directory)
        .unwrap()
        .pop()
        .unwrap();
    let mut wal = generation.record.unwrap();
    let second = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    wal.replayed.completed_at_unix_seconds = second;
    wal.captured_at_unix_millis = second * 1_000 + 100;
    fs::write(
        generation.path.join("archive.json"),
        serde_json::to_vec(&wal).unwrap(),
    )
    .unwrap();

    scheduler
        .store
        .create_workspace(
            "later-image",
            "local-user",
            "later-image",
            "policy",
            UTC_NOW,
        )
        .unwrap();
    let daily = scheduler.directory.join("daily-2026-11-22");
    fs::create_dir(&daily).unwrap();
    let mut full = scheduler
        .store
        .create_backup(daily.join(DATABASE_FILE))
        .unwrap();
    full.completed_at_unix_seconds = second;
    let manifest_path = daily.join(MANIFEST_FILE);
    full.write_json(&manifest_path).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&manifest_path)
        .unwrap()
        .set_times(
            fs::FileTimes::new()
                .set_modified(UNIX_EPOCH + Duration::from_millis(second * 1_000 + 900)),
        )
        .unwrap();

    let recovered = super::super::backup_recovery::recover_latest_backup(directory.path())
        .unwrap()
        .unwrap();
    assert_eq!(recovered.manifest.sha256, full.sha256);
}

#[test]
fn an_over_limit_generation_can_reseed_and_failed_candidates_are_removed() {
    verify_reseed_after_boundary_loss(
        || BackupError::WalLimitExceeded,
        "wal_capture_limit_exceeded",
    );
}

#[test]
fn a_writer_boundary_change_preserves_the_old_archive_and_marks_the_new_base() {
    verify_reseed_after_boundary_loss(
        || BackupError::WalSourceChanged,
        "wal_source_generation_changed",
    );
}

fn verify_reseed_after_boundary_loss(error: impl Fn() -> BackupError, expected_reason: &str) {
    let (directory, scheduler) = fixture();
    scheduler.finish_wal_capture().unwrap();
    scheduler
        .store
        .create_workspace("archived", "local-user", "archived", "policy", UTC_NOW)
        .unwrap();
    scheduler.finish_wal_capture().unwrap();
    let prior = super::super::backup_catalog::continuous::candidates(&scheduler.directory)
        .unwrap()
        .pop()
        .unwrap();
    let marker = prior.path.join("archive.json");
    let committed = fs::read(&marker).unwrap();
    let root = prior.path.parent().unwrap();
    scheduler
        .store
        .create_workspace("between", "local-user", "between", "policy", UTC_NOW)
        .unwrap();

    {
        let mut wal = scheduler.wal.lock().unwrap();
        assert!(
            scheduler
                .apply_extension(&mut wal.generation, Err(error()), || true)
                .is_err()
        );
        assert_eq!(fs::read_dir(root).unwrap().count(), 1);
        scheduler
            .apply_extension(&mut wal.generation, Err(error()), || false)
            .unwrap();
    }
    assert_eq!(fs::read(&marker).unwrap(), committed);
    assert_eq!(fs::read_dir(root).unwrap().count(), 2);
    let replacement = fs::read_dir(root)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path != &prior.path)
        .unwrap();
    let gap: serde_json::Value =
        serde_json::from_slice(&fs::read(replacement.join("coverage-gap.json")).unwrap()).unwrap();
    assert_eq!(gap, serde_json::json!({"reason": expected_reason}));
    assert!(!replacement.join("archive.json").exists());
    scheduler
        .store
        .create_workspace("after", "local-user", "after", "policy", UTC_NOW)
        .unwrap();
    scheduler.finish_wal_capture().unwrap();
    let recovered = super::super::backup_recovery::recover_latest_backup(directory.path())
        .unwrap()
        .unwrap();
    let opened = rusqlite::Connection::open(&recovered.path).unwrap();
    let count: usize = opened.query_row(
        "SELECT count(*) FROM workspaces WHERE workspace_id IN ('archived', 'between', 'after')",
        [], |row| row.get(0),
    ).unwrap();
    assert_eq!(count, 3);
}
use tempfile::TempDir;

const UTC_NOW: &str = "2026-11-22T00:00:00Z";

fn fixture() -> (TempDir, BackupScheduler) {
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("live.sqlite");
    let store = SqliteStore::open(&database).unwrap();
    store
        .create_workspace("w", "u", "/workspace", "p", UTC_NOW)
        .unwrap();
    store
        .create_session("s", "w", "c", "2027-02-20T00:00:00Z", UTC_NOW)
        .unwrap();
    store
        .append_event(
            "e1",
            "s",
            None,
            "message.saved",
            1,
            Some("{}"),
            "digest",
            None,
            UTC_NOW,
        )
        .unwrap();
    let scheduler = BackupScheduler::new(
        store.clone(),
        Arc::new(store),
        database,
        temp.path().join("backups"),
        Default::default(),
        Default::default(),
    );
    (temp, scheduler)
}

#[test]
fn backup_does_not_publish_an_image_when_selected_snapshot_backend_fails() {
    use context_management_contracts::{SnapshotCaptureError, SnapshotCaptureReceipt};

    struct Unavailable;
    impl SnapshotCapture for Unavailable {
        fn capture(
            &self,
            request: SnapshotCaptureRequest<'_>,
        ) -> Result<Option<SnapshotCaptureReceipt>, SnapshotCaptureError> {
            assert_eq!(request.session_id, "s");
            assert_eq!(request.trigger, SnapshotTrigger::Backup);
            Err(SnapshotCaptureError::Unavailable)
        }

        fn pending_sessions(&self, _: &str) -> Result<Vec<String>, SnapshotCaptureError> {
            unreachable!()
        }

        fn check_pending(&self, _: &str, _: &str) -> Result<bool, SnapshotCaptureError> {
            unreachable!()
        }
    }

    let (_temp, mut scheduler) = fixture();
    scheduler.snapshots = Arc::new(Unavailable);
    assert!(
        scheduler
            .run_once(Some("2026-11-22 03:00:00"), None)
            .is_err()
    );
    assert!(!scheduler.directory.join("daily-2026-11-22").exists());
}

#[test]
fn only_the_latest_due_day_is_filled_and_restart_does_not_duplicate_it() {
    let (_temp, scheduler) = fixture();

    scheduler
        .run_once(Some("2026-11-22 02:59:59"), None)
        .unwrap();
    assert!(scheduler.directory.join("daily-2026-11-21").is_dir());
    assert_eq!(fs::read_dir(&scheduler.directory).unwrap().count(), 1);

    scheduler
        .clone()
        .run_once(Some("2026-11-22 02:59:59"), None)
        .unwrap();
    assert_eq!(fs::read_dir(&scheduler.directory).unwrap().count(), 1);
    scheduler
        .run_once(Some("2026-11-22 03:00:00"), None)
        .unwrap();
    let bundle = scheduler.directory.join("daily-2026-11-22");
    let manifest = BackupManifest::read_json(bundle.join(MANIFEST_FILE)).unwrap();
    assert_eq!(manifest.sessions[0].last_snapshot_sequence, Some(1));
    SqliteStore::verify_backup(bundle.join(DATABASE_FILE), &manifest).unwrap();
    assert_eq!(fs::read_dir(&scheduler.directory).unwrap().count(), 2);
}

#[test]
fn daily_image_includes_live_wal_commits_without_archiving_the_sidecar() {
    let (_temp, scheduler) = fixture();
    assert!(
        fs::metadata(scheduler.database_path.with_extension("sqlite-wal"))
            .unwrap()
            .len()
            > 0
    );

    scheduler
        .run_once(Some("2026-11-22 03:00:00"), None)
        .unwrap();

    let bundle = scheduler.directory.join("daily-2026-11-22");
    assert_eq!(fs::read_dir(&bundle).unwrap().count(), 2);
    let manifest = read_completed_bundle(&bundle).unwrap();
    assert_eq!(manifest.sessions[0].last_event_sequence, Some(1));
    assert_eq!(
        scheduler.status.completed_at(),
        Some(manifest.completed_at_unix_seconds)
    );
    SqliteStore::verify_backup(bundle.join(DATABASE_FILE), &manifest).unwrap();
}

#[test]
fn restart_accepts_a_full_image_with_an_incomplete_legacy_wal_archive() {
    let (_temp, scheduler) = fixture();
    scheduler
        .run_once(Some("2026-11-22 03:00:00"), None)
        .unwrap();
    let bundle = scheduler.directory.join("daily-2026-11-22");
    let archive = bundle.join(crate::service::backup_catalog::LEGACY_WAL_FILE);
    fs::write(&archive, "legacy archive bytes").unwrap();

    scheduler
        .run_once(Some("2026-11-22 03:01:00"), None)
        .unwrap();

    assert_eq!(fs::read_to_string(archive).unwrap(), "legacy archive bytes");
}

#[test]
fn retention_uses_local_calendar_boundaries_and_leaves_unrelated_files() {
    let (_temp, mut scheduler) = fixture();
    scheduler.profile.local_time = "04:15".into();
    scheduler
        .run_once(Some("2024-03-01 04:14:59"), None)
        .unwrap();
    let expired = scheduler.directory.join("daily-2024-02-29");
    assert!(expired.is_dir());
    fs::write(
        expired.join(crate::service::backup_catalog::LEGACY_WAL_MANIFEST_FILE),
        "orphaned legacy WAL manifest",
    )
    .unwrap();
    scheduler
        .run_once(Some("2024-03-01 04:15:00"), None)
        .unwrap();
    let unrelated = scheduler.directory.join("daily-2024-02-28");
    fs::create_dir(&unrelated).unwrap();
    fs::write(unrelated.join("notes.txt"), "keep").unwrap();

    scheduler.profile.retention_days = 2;
    scheduler
        .run_once(Some("2024-03-02 04:15:00"), None)
        .unwrap();
    assert!(!expired.exists());
    assert!(scheduler.directory.join("daily-2024-03-01").is_dir());
    assert!(scheduler.directory.join("daily-2024-03-02").is_dir());
    assert_eq!(
        fs::read_to_string(unrelated.join("notes.txt")).unwrap(),
        "keep"
    );
}

#[test]
fn a_failed_capture_does_not_publish_an_incomplete_daily_bundle() {
    let (temp, mut scheduler) = fixture();
    scheduler.database_path = temp.path().join("missing.sqlite");
    assert!(
        scheduler
            .run_once(Some("2026-11-22 03:00:00"), None)
            .is_err()
    );
    assert_eq!(fs::read_dir(&scheduler.directory).unwrap().count(), 0);
    assert_eq!(scheduler.status.completed_at(), None);

    scheduler.database_path = temp.path().join("live.sqlite");
    scheduler
        .run_once(Some("2026-11-22 03:01:00"), None)
        .unwrap();
    assert_eq!(fs::read_dir(&scheduler.directory).unwrap().count(), 1);
}

#[test]
fn an_existing_incomplete_destination_is_preserved_for_diagnosis() {
    let (_temp, scheduler) = fixture();
    let bundle = scheduler.directory.join("daily-2026-11-22");
    fs::create_dir_all(&bundle).unwrap();
    fs::write(bundle.join(DATABASE_FILE), "unknown").unwrap();
    assert!(
        scheduler
            .run_once(Some("2026-11-22 03:00:00"), None)
            .is_err()
    );
    assert_eq!(
        fs::read_to_string(bundle.join(DATABASE_FILE)).unwrap(),
        "unknown"
    );
    assert!(!bundle.join(MANIFEST_FILE).exists());
}

#[tokio::test]
async fn runtime_checks_immediately_and_stops_after_the_signal() {
    let (temp, scheduler) = fixture();
    let directory = scheduler.directory.clone();
    let (stop, signal) = watch::channel(false);
    let lock = Arc::new(crate::service::lock_data_dir(temp.path()).unwrap());
    let task = tokio::spawn(scheduler.run(signal, lock, DetachedWrites::default()));
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if fs::read_dir(&directory).is_ok_and(|entries| {
                entries
                    .filter_map(Result::ok)
                    .any(|entry| entry.file_name().to_str().and_then(date_suffix).is_some())
            }) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn aborting_the_scheduler_keeps_the_instance_locked_until_blocking_backup_returns() {
    let (temp, scheduler) = fixture();
    let mut competing_writer = rusqlite::Connection::open(&scheduler.database_path).unwrap();
    let transaction = competing_writer
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    let owner = Arc::new(crate::service::lock_data_dir(temp.path()).unwrap());
    let operation = Arc::clone(&scheduler.operation);
    let (_stop, signal) = watch::channel(false);
    let writes = DetachedWrites::default();
    let task = tokio::spawn(scheduler.run(signal, owner, writes.clone()));
    tokio::time::timeout(Duration::from_secs(3), async {
        while operation.try_lock().is_ok() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();

    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    let contender = crate::service::lock_data_dir(temp.path());
    writes.pause();
    let exhausted = writes.wait_for_idle();
    tokio::pin!(exhausted);
    let backup_still_admitted = futures_util::poll!(&mut exhausted).is_pending();
    transaction.rollback().unwrap();
    assert_eq!(contender.unwrap_err().kind(), io::ErrorKind::WouldBlock);
    assert!(backup_still_admitted);
    tokio::time::timeout(Duration::from_secs(5), exhausted)
        .await
        .unwrap();

    let _discard = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(lock) = crate::service::lock_data_dir(temp.path()) {
                break lock;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

#[test]
fn a_corrupt_current_bundle_cannot_trigger_pruning_the_last_valid_backup() {
    let (_temp, mut scheduler) = fixture();
    scheduler
        .run_once(Some("2026-11-21 03:00:00"), None)
        .unwrap();
    scheduler
        .run_once(Some("2026-11-22 03:00:00"), None)
        .unwrap();
    let database = scheduler
        .directory
        .join("daily-2026-11-22")
        .join(DATABASE_FILE);
    let mut corrupted = fs::read(&database).unwrap();
    corrupted[0] ^= 1;
    fs::write(database, corrupted).unwrap();
    scheduler.profile.retention_days = 1;

    assert!(
        scheduler
            .run_once(Some("2026-11-22 03:01:00"), None)
            .is_err()
    );
    assert!(scheduler.directory.join("daily-2026-11-21").is_dir());
}

#[test]
fn a_daily_backup_fenced_after_deletion_cannot_prune_a_safe_older_image() {
    use codeagent_plugin_session_management::storage::{SessionDeletion, SessionDeletionFence};

    let (temp, mut scheduler) = fixture();
    let fence = SessionDeletionFence::open(&temp.path().join("fences.sqlite")).unwrap();
    scheduler.status = BackupStatus::default().with_deletion_fence(fence.clone());
    scheduler
        .run_once(Some("2026-11-21 03:00:00"), None)
        .unwrap();
    scheduler
        .store
        .create_session("deleted", "w", "c", UTC_NOW, UTC_NOW)
        .unwrap();
    scheduler
        .run_once(Some("2026-11-22 03:00:00"), None)
        .unwrap();
    // 清理先取得验证结果，随后用户可能确认删除。必须先保留独立的旧恢复点。
    scheduler.profile.retention_days = 1;
    scheduler
        .run_once(Some("2026-11-22 03:01:00"), None)
        .unwrap();
    assert!(scheduler.directory.join("daily-2026-11-21").is_dir());
    let command = SessionDeletion {
        session_id: "deleted",
        owner_id: "u",
        expected_version: 0,
        request_id: "delete",
        idempotency_key: "delete",
    };
    scheduler
        .store
        .prepare_session_deletion(command, &[7; 32])
        .unwrap();
    scheduler
        .store
        .confirm_session_deletion_with_fence(command, &[7; 32], UTC_NOW, &[], &fence)
        .unwrap();
    scheduler.profile.retention_days = 1;
    scheduler
        .run_once(Some("2026-11-22 03:01:00"), None)
        .unwrap();
    assert!(scheduler.directory.join("daily-2026-11-21").is_dir());
    assert!(scheduler.directory.join("daily-2026-11-22").is_dir());
}

#[test]
fn a_new_backup_with_no_usable_session_snapshot_is_not_published() {
    let (_temp, mut scheduler) = fixture();
    scheduler
        .run_once(Some("2026-11-21 03:00:00"), None)
        .unwrap();
    rusqlite::Connection::open(&scheduler.database_path)
        .unwrap()
        .execute(
            "UPDATE snapshots SET snapshot_digest = 'codeagent.sqlite.session.v1:sha256:wrong'",
            [],
        )
        .unwrap();
    scheduler.profile.retention_days = 1;

    assert!(
        scheduler
            .run_once(Some("2026-11-22 03:00:00"), None)
            .is_err()
    );
    assert!(!scheduler.directory.join("daily-2026-11-22").exists());
    assert!(scheduler.directory.join("daily-2026-11-21").is_dir());
}

#[test]
fn a_structurally_valid_existing_backup_with_incompatible_snapshot_cannot_trigger_pruning() {
    let (_temp, mut scheduler) = fixture();
    scheduler
        .run_once(Some("2026-11-21 03:00:00"), None)
        .unwrap();
    rusqlite::Connection::open(&scheduler.database_path)
        .unwrap()
        .execute("UPDATE snapshots SET schema_version = 'unknown'", [])
        .unwrap();
    let today = scheduler.directory.join("daily-2026-11-22");
    fs::create_dir(&today).unwrap();
    let database = today.join(DATABASE_FILE);
    let manifest = SqliteStore::create_file_backup(&scheduler.database_path, &database).unwrap();
    manifest.write_json(today.join(MANIFEST_FILE)).unwrap();
    SqliteStore::verify_backup(&database, &manifest).unwrap();
    scheduler.profile.retention_days = 1;

    assert!(
        scheduler
            .run_once(Some("2026-11-22 03:01:00"), None)
            .is_err()
    );
    assert!(today.is_dir());
    assert!(scheduler.directory.join("daily-2026-11-21").is_dir());
}

#[test]
fn a_closed_shutdown_channel_cancels_a_pending_job() {
    let (_temp, scheduler) = fixture();
    let (stop, signal) = watch::channel(false);
    drop(stop);

    let error = scheduler
        .run_once_until(Some("2026-11-22 03:00:00"), None, Some(signal))
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    assert!(!scheduler.directory.exists());
}

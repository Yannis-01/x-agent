use super::*;
use crate::service::lock_data_dir;
use sha2::{Digest, Sha256};
use std::sync::{Arc, mpsc};
use tokio::sync::{Semaphore, oneshot};

#[tokio::test(start_paused = true)]
async fn timed_out_check_retains_the_directory_lock_and_probe_slot_until_io_returns() {
    let data = tempfile::tempdir().unwrap();
    let lock = Arc::new(lock_data_dir(data.path()).unwrap());
    let permits = Arc::new(Semaphore::new(1));
    let lease = ExitCheckLease::new(lock, permits.clone().try_acquire_owned().unwrap());
    let (started, running) = oneshot::channel();
    let (release, blocked) = mpsc::channel();
    let budget = Duration::from_secs(1);
    let task = tokio::spawn(run_check(lease, budget, move || {
        started.send(()).unwrap();
        blocked.recv().unwrap();
        Ok(())
    }));
    running.await.unwrap();
    tokio::time::advance(budget).await;
    assert!(matches!(task.await.unwrap(), Err(Failure::Unavailable)));
    let directory_still_locked =
        lock_data_dir(data.path()).is_err_and(|error| error.kind() == io::ErrorKind::WouldBlock);
    let probe_still_reserved = permits.try_acquire().is_err();
    release.send(()).unwrap();

    assert!(directory_still_locked);
    assert!(probe_still_reserved);
    let _permit = permits.acquire().await.unwrap();
    assert!(lock_data_dir(data.path()).is_ok());
}

#[test]
fn exit_checks_backup_layout_and_rejects_an_unverifiable_published_bundle() {
    let data = tempfile::tempdir().unwrap();
    let backups = data.path().join("backups");
    let store = SqliteStore::open_in_memory().unwrap();
    let deadline = Instant::now() + BUDGET;
    let status = BackupStatus::default();
    let check = || verify_store_and_backups(&store, &backups, &status, deadline);
    assert!(check().is_ok());
    fs::write(&backups, "not a backup directory").unwrap();
    assert!(check().is_err());
    fs::remove_file(&backups).unwrap();
    let bundle = backups.join("daily-2026-11-23");
    fs::create_dir_all(&bundle).unwrap();
    fs::write(bundle.join("manifest.json"), "{}").unwrap();
    assert!(check().is_err());
    assert_eq!(
        verify_store_and_backups(&store, &backups, &status, Instant::now())
            .unwrap_err()
            .kind(),
        io::ErrorKind::TimedOut
    );
}

#[test]
fn shared_check_rejects_unverified_events_but_accepts_explicit_isolation() {
    const NOW: &str = "2026-11-23T00:00:00Z";
    let data = tempfile::tempdir().unwrap();
    let database = data.path().join("live.sqlite");
    let store = SqliteStore::open(&database).unwrap();
    store.create_workspace("w", "u", ".", "p", NOW).unwrap();
    store.create_session("s", "w", "c", NOW, NOW).unwrap();
    store
        .append_event(
            "event",
            "s",
            None,
            "TurnCompleted",
            1,
            Some("{}"),
            &hex::encode(Sha256::digest(b"{}")),
            None,
            NOW,
        )
        .unwrap();
    let backups = data.path().join("backups");
    let status = BackupStatus::default();
    let check = || verify_store_and_backups(&store, &backups, &status, Instant::now() + BUDGET);
    assert!(check().is_ok());

    rusqlite::Connection::open(database)
        .unwrap()
        .execute(
            "UPDATE events SET payload_json = ?1 WHERE event_id = 'event'",
            [r#"{"changed":true}"#],
        )
        .unwrap();
    assert_eq!(check().unwrap_err().kind(), io::ErrorKind::InvalidData);
    let VerifiedEventPage::Invalid(issue) = store.read_verified_events("s", 0, 1).unwrap() else {
        panic!("应检测出事件尾部的摘要不匹配");
    };
    assert_eq!(issue.code, "event_payload_digest_mismatch");
    assert!(store.quarantine_session(&issue).unwrap().is_some());
    assert!(check().is_ok());
}

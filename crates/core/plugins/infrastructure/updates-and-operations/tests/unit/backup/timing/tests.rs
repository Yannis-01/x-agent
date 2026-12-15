use super::*;

#[test]
fn reports_only_complete_valid_records() {
    let root = tempfile::tempdir().unwrap();
    assert_eq!(
        load_or_publish(root.path(), None, |_, _| Ok(())).unwrap(),
        None
    );
    for bytes in [
        b"{\"version\":1".as_slice(),
        br#"{"version":1,"timing":{"duration_millis":0,"completed_at_unix_seconds":1700000000,"reached":"ready"}}"#,
        br#"{"version":2,"timing":{"duration_millis":0,"completed_at_unix_seconds":1700000000,"reached":"read_only_maintenance"}}"#,
        br#"{"version":1,"timing":{"duration_millis":9007199254740992,"completed_at_unix_seconds":1700000000,"reached":"read_only_maintenance"}}"#,
        br#"{"version":1,"timing":{"duration_millis":0,"completed_at_unix_seconds":0,"reached":"read_only_maintenance"}}"#,
    ] {
        fs::write(root.path().join(NAME), bytes).unwrap();
        assert_eq!(
            load_or_publish(root.path(), None, |_, _| Ok(()))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }

    let timing = BackupRecoveryTiming {
        duration_millis: 0,
        completed_at_unix_seconds: 1_700_000_000,
        reached: BackupRecoveryReadiness::ReadOnlyMaintenance,
    };
    assert_eq!(
        load_or_publish(root.path(), Some(timing), |path, bytes| {
            fs::write(path, bytes)
        })
        .unwrap(),
        Some(timing)
    );
    assert_eq!(
        load_or_publish(root.path(), None, |_, _| Ok(())).unwrap(),
        Some(timing)
    );
}

#[test]
fn completed_reports_the_maintenance_recovery_point() {
    let timing = completed(Instant::now()).unwrap();
    assert_eq!(timing.reached, BackupRecoveryReadiness::ReadOnlyMaintenance);
    assert!(timing.duration_millis < 5_000);
    assert!(timing.completed_at_unix_seconds > 0);
}

#[tokio::test]
async fn observe_publishes_the_current_recovery_and_preserves_it_on_write_failure() {
    let root = tempfile::tempdir().unwrap();
    let lock = Arc::new(tempfile::tempfile().unwrap());
    assert_eq!(observe(root.path(), None, lock.clone()).await, None);
    let record = observe(root.path(), Some(Instant::now()), lock.clone())
        .await
        .unwrap();
    assert_eq!(record.reached, BackupRecoveryReadiness::ReadOnlyMaintenance);
    assert_eq!(observe(root.path(), None, lock.clone()).await, Some(record));

    let later = BackupRecoveryTiming {
        duration_millis: record.duration_millis + 1,
        ..record
    };
    assert!(
        load_or_publish(root.path(), Some(later), |_, _| {
            Err(io::Error::other("injected publication failure"))
        })
        .is_err()
    );
    assert_eq!(observe(root.path(), None, lock).await, Some(record));
}

use super::*;

#[test]
fn reports_only_complete_valid_records() {
    let root = tempfile::tempdir().unwrap();
    assert_eq!(load_or_publish(root.path(), None).unwrap(), None);
    for bytes in [
            b"{\"version\":1".as_slice(),
            br#"{"version":1,"timing":{"duration_millis":0,"completed_at_unix_seconds":1700000000,"reached":"ready"}}"#,
            br#"{"version":2,"timing":{"duration_millis":0,"completed_at_unix_seconds":1700000000,"reached":"read_only_maintenance"}}"#,
        ] {
            write_private_file(&root.path().join(NAME), ".test-timing-", bytes).unwrap();
            assert_eq!(load_or_publish(root.path(), None).unwrap_err().kind(), io::ErrorKind::InvalidData);
        }

    let timing = BackupRecoveryTiming {
        duration_millis: 0,
        completed_at_unix_seconds: 1_700_000_000,
        reached: BackupRecoveryReadiness::ReadOnlyMaintenance,
    };
    assert_eq!(
        load_or_publish(root.path(), Some(timing)).unwrap(),
        Some(timing)
    );
    assert_eq!(load_or_publish(root.path(), None).unwrap(), Some(timing));
}

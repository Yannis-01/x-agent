use super::*;

#[test]
fn manual_backup_checks_new_confirmation_inside_the_writer_lock() {
    let store = SqliteStore::open_in_memory().unwrap();
    let id = "manual-test";
    let check = || {
        assert!(store.connection.try_lock().is_err());
        false
    };
    assert!(
        !store
            .record_manual_backup_confirmation(id, "request", "digest", check)
            .unwrap()
    );
    assert!(
        store
            .record_manual_backup_confirmation(id, "request", "digest", || true)
            .unwrap()
    );

    let unexpectedly_new = || panic!("confirmed backup already has a durable receipt");
    assert!(
        store
            .record_manual_backup_confirmation(id, "request", "digest", unexpectedly_new)
            .unwrap()
    );
    assert!(matches!(
        store.record_manual_backup_confirmation(id, "request", "other", unexpectedly_new),
        Err(StorageError::Conflict(_))
    ));
}

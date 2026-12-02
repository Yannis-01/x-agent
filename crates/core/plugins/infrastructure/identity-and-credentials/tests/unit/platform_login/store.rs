use super::*;

#[test]
fn ut_pre_replacement_error_retains_authenticated_snapshot() {
    let data = tempfile::tempdir().unwrap();
    let key = Arc::new(PlatformLoginStorageKey::new([3; 32]).unwrap());
    let (store, mut index) = Store::open(data.path(), Some(key.clone())).unwrap();
    index.operation = [1; 16];
    store.commit(&index).unwrap();

    // Force the pre-replacement write to fail with a missing parent directory;
    // keep the last committed bytes available for the subsequent reopen.
    let unavailable = data.path().join("unavailable");
    let detached = Store {
        path: unavailable.join(FILE_NAME),
        key_id: store.key_id.clone(),
        key: Mutex::new(Some(key.clone())),
        write_base: Mutex::new(WriteBase::Confirmed(None)),
    };
    index.operation = [2; 16];
    assert_eq!(detached.commit(&index), Err(LoginError::Storage));
    let (_, recovered) = Store::open(data.path(), Some(key)).unwrap();
    assert_eq!(recovered.operation, [1; 16]);
}

#[test]
fn ut_store_rejects_encrypted_state_with_the_wrong_key() {
    let data = tempfile::tempdir().unwrap();
    let key = Arc::new(PlatformLoginStorageKey::new([4; 32]).unwrap());
    let (store, index) = Store::open(data.path(), Some(key)).unwrap();
    store.commit(&index).unwrap();
    let wrong = Arc::new(PlatformLoginStorageKey::new([5; 32]).unwrap());
    assert!(matches!(
        Store::open(data.path(), Some(wrong)),
        Err(LoginError::Storage)
    ));
}

#[test]
fn ut_directory_sync_failure_fences_writes_until_reopen() {
    let data = tempfile::tempdir().unwrap();
    let key = Arc::new(PlatformLoginStorageKey::new([3; 32]).unwrap());
    let (store, mut index) = Store::open(data.path(), Some(key.clone())).unwrap();
    index.operation = [1; 16];
    store.commit(&index).unwrap();
    assert_eq!(store.require_confirmed(), Ok(()));

    index.operation = [2; 16];
    assert_eq!(
        store.commit_with(
            &index,
            replace_staged,
            Some(|_| Err(io::Error::other("directory sync failed")))
        ),
        Err(LoginError::Storage)
    );
    assert_eq!(store.require_confirmed(), Err(LoginError::Storage));
    assert_eq!(store.read().unwrap().unwrap().operation, [2; 16]);
    index.operation = [3; 16];
    assert_eq!(store.commit(&index), Err(LoginError::Storage));
    assert_eq!(store.read().unwrap().unwrap().operation, [2; 16]);

    drop(store);
    let (reopened, recovered) = Store::open(data.path(), Some(key.clone())).unwrap();
    assert_eq!(reopened.require_confirmed(), Ok(()));
    assert_eq!(recovered.operation, [2; 16]);
    reopened.commit(&index).unwrap();
    assert_eq!(
        Store::open(data.path(), Some(key)).unwrap().1.operation,
        [3; 16]
    );
}

#[test]
fn ut_replacement_error_with_matching_readback_still_requires_directory_sync() {
    let data = tempfile::tempdir().unwrap();
    let key = Arc::new(PlatformLoginStorageKey::new([3; 32]).unwrap());
    let (store, mut index) = Store::open(data.path(), Some(key)).unwrap();
    index.operation = [1; 16];
    store
        .commit_with(
            &index,
            replace_then_report_error,
            Some(|directory| {
                #[cfg(unix)]
                sync_directory(directory)?;
                #[cfg(not(unix))]
                let _ = directory;
                Ok(())
            }),
        )
        .unwrap();
    assert_eq!(store.read().unwrap().unwrap().operation, [1; 16]);

    index.operation = [2; 16];
    assert_eq!(
        store.commit_with(
            &index,
            replace_then_report_error,
            Some(|_| { Err(io::Error::other("directory sync failed")) })
        ),
        Err(LoginError::Storage)
    );
    assert_eq!(store.read().unwrap().unwrap().operation, [2; 16]);
}

#[test]
fn ut_uncertain_write_through_rejects_matching_readback() {
    let data = tempfile::tempdir().unwrap();
    let key = Arc::new(PlatformLoginStorageKey::new([3; 32]).unwrap());
    let (store, mut index) = Store::open(data.path(), Some(key)).unwrap();
    index.operation = [1; 16];
    store.commit(&index).unwrap();

    index.operation = [2; 16];
    assert_eq!(
        store.commit_with(&index, replace_then_report_error, None),
        Err(LoginError::Storage)
    );
    assert_eq!(store.require_confirmed(), Err(LoginError::Storage));
    assert_eq!(store.read().unwrap().unwrap().operation, [2; 16]);

    index.operation = [3; 16];
    assert_eq!(store.commit(&index), Err(LoginError::Storage));
    assert_eq!(store.read().unwrap().unwrap().operation, [2; 16]);
}

#[test]
fn ut_replacement_error_before_rename_keeps_store_writable() {
    let data = tempfile::tempdir().unwrap();
    let key = Arc::new(PlatformLoginStorageKey::new([3; 32]).unwrap());
    let (store, mut index) = Store::open(data.path(), Some(key)).unwrap();
    index.operation = [1; 16];
    store.commit(&index).unwrap();

    index.operation = [2; 16];
    assert_eq!(
        store.commit_with(
            &index,
            |_, _| Err(io::Error::other("replacement failed")),
            Some(|_| { panic!("no new file to synchronize") })
        ),
        Err(LoginError::Storage)
    );
    assert_eq!(store.read().unwrap().unwrap().operation, [1; 16]);
    assert_eq!(store.require_confirmed(), Ok(()));
    store.commit(&index).unwrap();
    assert_eq!(store.read().unwrap().unwrap().operation, [2; 16]);
}

fn replace_then_report_error(file: tempfile::NamedTempFile, path: &Path) -> io::Result<()> {
    replace_staged(file, path)?;
    Err(io::Error::other("uncertain replacement"))
}

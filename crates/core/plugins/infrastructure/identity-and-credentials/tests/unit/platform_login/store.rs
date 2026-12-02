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

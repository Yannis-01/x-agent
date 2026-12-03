use super::*;
use identity_and_credentials_contracts::platform_login::{PlatformAccount, PlatformAccountKey};
use std::{
    sync::{
        TryLockError,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    thread,
    time::Duration,
};

#[test]
fn ut_pre_replacement_error_retains_authenticated_snapshot() {
    let data = tempfile::tempdir().unwrap();
    let key = Arc::new(PlatformLoginStorageKey::new([3; 32]).unwrap());
    let (store, mut index) = Store::open(data.path(), Some(key.clone())).unwrap();
    index.operation = [1; 16];
    store.commit(&index, || Ok(())).unwrap();

    // Force the pre-replacement write to fail with a missing parent directory;
    // keep the last committed bytes available for the subsequent reopen.
    let unavailable = data.path().join("unavailable");
    let detached = Store {
        path: unavailable.join(FILE_NAME),
        key_id: store.key_id.clone(),
        key: Mutex::new(Some(key.clone())),
        write_base: Mutex::new(WriteBase::Confirmed(None)),
        directory_gate: Arc::new(Mutex::new(())),
    };
    index.operation = [2; 16];
    assert_eq!(detached.commit(&index, || Ok(())), Err(LoginError::Storage));
    let (_, recovered) = Store::open(data.path(), Some(key)).unwrap();
    assert_eq!(recovered.operation, [1; 16]);
}

#[test]
fn ut_store_rejects_encrypted_state_with_the_wrong_key() {
    let data = tempfile::tempdir().unwrap();
    let key = Arc::new(PlatformLoginStorageKey::new([4; 32]).unwrap());
    let (store, index) = Store::open(data.path(), Some(key)).unwrap();
    store.commit(&index, || Ok(())).unwrap();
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
    store.commit(&index, || Ok(())).unwrap();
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
    assert_eq!(store.commit(&index, || Ok(())), Err(LoginError::Storage));
    assert_eq!(store.read().unwrap().unwrap().operation, [2; 16]);

    drop(store);
    let (reopened, recovered) = Store::open(data.path(), Some(key.clone())).unwrap();
    assert_eq!(reopened.require_confirmed(), Ok(()));
    assert_eq!(recovered.operation, [2; 16]);
    reopened.commit(&index, || Ok(())).unwrap();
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
    store.commit(&index, || Ok(())).unwrap();

    index.operation = [2; 16];
    assert_eq!(
        store.commit_with(&index, replace_then_report_error, None),
        Err(LoginError::Storage)
    );
    assert_eq!(store.require_confirmed(), Err(LoginError::Storage));
    assert_eq!(store.read().unwrap().unwrap().operation, [2; 16]);

    index.operation = [3; 16];
    assert_eq!(store.commit(&index, || Ok(())), Err(LoginError::Storage));
    assert_eq!(store.read().unwrap().unwrap().operation, [2; 16]);
}

#[test]
fn ut_replacement_error_before_rename_keeps_store_writable() {
    let data = tempfile::tempdir().unwrap();
    let key = Arc::new(PlatformLoginStorageKey::new([3; 32]).unwrap());
    let (store, mut index) = Store::open(data.path(), Some(key)).unwrap();
    index.operation = [1; 16];
    store.commit(&index, || Ok(())).unwrap();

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
    store.commit(&index, || Ok(())).unwrap();
    assert_eq!(store.read().unwrap().unwrap().operation, [2; 16]);
}

/// UT for a new login generation opening the store while an admitted old write drains.
#[test]
fn ut_open_waits_for_an_admitted_write_and_late_cancelled_writes_cannot_restore_sessions() {
    let timeout = Duration::from_secs(5);
    let data = tempfile::tempdir().unwrap();
    let key = Arc::new(PlatformLoginStorageKey::new([7; 32]).unwrap());
    let (old, mut signed_in) = Store::open(data.path(), Some(key.clone())).unwrap();
    let old = Arc::new(old);
    let scope = LoginScope::global();
    signed_in.operation = [1; 16];
    signed_in.scopes.insert(
        scope.clone(),
        ScopeEntry {
            epoch: 1,
            login_version: 1,
            credential_version: 1,
            session: Some(StoredSession {
                snapshot: LoginSession {
                    account: PlatformAccount {
                        key: PlatformAccountKey {
                            provider_id: "fixture".into(),
                            authority: "https://fixture.example.test".into(),
                            domain: "fixture-domain".into(),
                            subject: "fixture-user".into(),
                        },
                        display_name: None,
                        avatar_url: None,
                        email: None,
                    },
                    expires_at: 4_000_000_000,
                    login_version: 1,
                    credential_version: 1,
                },
                credential: LoginSecret::new("fixture-credential".into()).unwrap(),
            }),
        },
    );
    old.commit(&signed_in, || Ok(())).unwrap();

    let mut refreshed = signed_in.clone();
    refreshed.operation = [2; 16];
    let entry = refreshed.scopes.get_mut(&scope).unwrap();
    entry.credential_version = 2;
    entry.session.as_mut().unwrap().snapshot.credential_version = 2;
    let active = Arc::new(AtomicBool::new(true));
    let (admitted, admission) = mpsc::channel();
    let (resume, suspended) = mpsc::channel();
    let (finished, completion) = mpsc::channel();
    let writer = old.clone();
    let generation_active = active.clone();
    // Dropping the join handle models a caller abandoning its blocking write waiter.
    drop(thread::spawn(move || {
        let result = writer.commit(&refreshed, || {
            assert!(generation_active.load(Ordering::Acquire));
            admitted.send(()).unwrap();
            suspended
                .recv_timeout(timeout)
                .map_err(|_| LoginError::Storage)?;
            Ok(())
        });
        let _ = finished.send(result);
    }));
    admission.recv_timeout(timeout).unwrap();
    assert!(matches!(
        old.directory_gate.try_lock(),
        Err(TryLockError::WouldBlock)
    ));
    active.store(false, Ordering::Release);

    let (opening, open_started) = mpsc::channel();
    let (opened, opening_result) = mpsc::channel();
    let directory = data.path().join(".");
    let open_key = key.clone();
    let opener = thread::spawn(move || {
        opening.send(()).unwrap();
        opened
            .send(Store::open(&directory, Some(open_key)))
            .unwrap();
    });
    open_started.recv_timeout(timeout).unwrap();
    assert!(matches!(
        opening_result.recv_timeout(Duration::from_millis(100)),
        Err(RecvTimeoutError::Timeout)
    ));
    resume.send(()).unwrap();
    assert_eq!(completion.recv_timeout(timeout).unwrap(), Ok(()));
    let (new, mut recovered) = opening_result.recv_timeout(timeout).unwrap().unwrap();
    opener.join().unwrap();
    assert!(Arc::ptr_eq(&new.directory_gate, &old.directory_gate));
    assert_eq!(recovered.operation, [2; 16]);
    assert_eq!(
        recovered.public_snapshot(|_| true)[&scope].credential_version,
        2
    );

    recovered.operation = [3; 16];
    let entry = recovered.scopes.get_mut(&scope).unwrap();
    entry.epoch = 2;
    entry.session = None;
    new.commit(&recovered, || Ok(())).unwrap();

    signed_in.operation = [4; 16];
    assert_eq!(
        old.commit(&signed_in, || {
            assert!(matches!(
                old.directory_gate.try_lock(),
                Err(TryLockError::WouldBlock)
            ));
            if active.load(Ordering::Acquire) {
                Ok(())
            } else {
                Err(LoginError::ProviderUnavailable)
            }
        }),
        Err(LoginError::ProviderUnavailable)
    );
    let (_, reopened) = Store::open(data.path(), Some(key)).unwrap();
    assert_eq!(reopened.operation, [3; 16]);
    assert_eq!(reopened.scopes[&scope].epoch, 2);
    assert!(reopened.public_snapshot(|_| true).is_empty());
}

fn replace_then_report_error(file: tempfile::NamedTempFile, path: &Path) -> io::Result<()> {
    replace_staged(file, path)?;
    Err(io::Error::other("uncertain replacement"))
}

use super::*;
use std::{cell::RefCell, collections::BTreeMap};

const DEVICE_TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[derive(Default)]
pub(super) struct MemoryBackend(RefCell<BTreeMap<String, StoredBlob>>);

impl Backend for MemoryBackend {
    fn read(&self, target: &str) -> Result<Option<StoredBlob>, CredentialError> {
        Ok(self.0.borrow().get(target).cloned())
    }

    fn write(&self, target: &str, blob: &mut StoredBlob) -> Result<(), CredentialError> {
        self.0.borrow_mut().insert(target.into(), blob.clone());
        Ok(())
    }

    fn delete(&self, target: &str) -> Result<(), CredentialError> {
        self.0.borrow_mut().remove(target);
        Ok(())
    }
}

#[test]
fn isolates_credentials_by_endpoint_and_drops_expired_entries_from_resolution() {
    let store = MemoryBackend::default();
    let local = endpoint("127.0.0.1:8765".parse().unwrap()).unwrap();
    let other = endpoint("127.0.0.1:8766".parse().unwrap()).unwrap();
    write_at(&store, &local, DEVICE_TOKEN, 101, 100).unwrap();

    let token = read_at(&store, &local, 100).unwrap().unwrap();
    assert_eq!(token.as_str(), DEVICE_TOKEN);
    assert!(!format!("{token:?}").contains(DEVICE_TOKEN));
    assert!(read_at(&store, &other, 100).unwrap().is_none());
    assert!(read_at(&store, &local, 101).unwrap().is_none());
    // 读取到期记录时保留并发写入新令牌的机会，不删除同一名称的凭据。
    assert_eq!(store.0.borrow().len(), 1);
    store.delete(&local).unwrap();
    assert!(read_at(&store, &local, 100).unwrap().is_none());
}

#[test]
fn rejects_non_loopback_and_non_device_values() {
    assert!(matches!(
        endpoint("192.0.2.1:8765".parse().unwrap()),
        Err(CredentialError::InvalidEndpoint)
    ));
    assert!(matches!(
        endpoint("127.0.0.1:0".parse().unwrap()),
        Err(CredentialError::InvalidEndpoint)
    ));
    let store = MemoryBackend::default();
    let local = endpoint("[::1]:8765".parse().unwrap()).unwrap();
    for (value, expiry) in [
        ("launcher-token", 101),
        (
            "0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF",
            101,
        ),
        (DEVICE_TOKEN, 100),
        (DEVICE_TOKEN, 1001),
    ] {
        assert!(matches!(
            write_at(&store, &local, value, expiry, 100),
            Err(CredentialError::InvalidCredential)
        ));
    }
    assert!(store.0.borrow().is_empty());
}

#[test]
fn an_inherited_token_takes_precedence_and_invalid_values_fail_closed() {
    let must_not_lookup = || panic!("explicit launch token should never read the OS store");
    let token = resolve_token(Ok("existing-launch-token".into()), must_not_lookup)
        .unwrap()
        .unwrap();
    assert_eq!(token.as_str(), "existing-launch-token");
    assert!(matches!(
        resolve_token(Ok("".into()), must_not_lookup),
        Err(CredentialError::InvalidCredential)
    ));
    let store = MemoryBackend::default();
    let local = endpoint("127.0.0.1:8765".parse().unwrap()).unwrap();
    write_at(&store, &local, DEVICE_TOKEN, 101, 100).unwrap();
    let stored_token = resolve_token(Err(std::env::VarError::NotPresent), || {
        read_at(&store, &local, 100)
    })
    .unwrap()
    .unwrap();
    assert_eq!(stored_token.as_str(), DEVICE_TOKEN);

    // 时钟回拨时拒绝剩余期限超过签发上限的记录。
    write_at(&store, &local, DEVICE_TOKEN, 1100, 200).unwrap();
    assert!(matches!(
        read_at(&store, &local, 199),
        Err(CredentialError::InvalidCredential)
    ));
}

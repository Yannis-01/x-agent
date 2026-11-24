use super::*;
use std::{cell::RefCell, collections::BTreeMap};

#[derive(Default)]
struct MemoryKeychain(RefCell<BTreeMap<String, SecretBlob>>);

impl VaultBackend for MemoryKeychain {
    fn read_secret(&self, target: &str) -> Result<Option<SecretBlob>, CredentialError> {
        Ok(self.0.borrow().get(target).cloned())
    }

    fn write_secret(&self, target: &str, value: &mut [u8]) -> Result<(), CredentialError> {
        self.0
            .borrow_mut()
            .insert(target.into(), SecretBlob::new(value.to_owned()));
        Ok(())
    }

    fn delete_secret(&self, target: &str) -> Result<(), CredentialError> {
        self.0.borrow_mut().remove(target);
        Ok(())
    }
}

#[test]
fn versions_hold_distinct_secrets_and_only_the_selected_value_is_removed() {
    let memory = MemoryKeychain::default();
    let first = "b3e7b69b77ee4670ac6cc0d615eea397";
    let next = "62fd4a96a5e04eb1a1cf5eb6bf57fbde";
    let long = "b".repeat(200);
    save(&memory, first, "first-model-token").unwrap();
    save(&memory, next, &long).unwrap();
    assert_eq!(
        load(&memory, first).unwrap().unwrap().as_str(),
        "first-model-token"
    );
    assert_eq!(load(&memory, next).unwrap().unwrap().as_str(), long);
    assert!(save(&memory, first, "different").is_err());
    remove(&memory, first).unwrap();
    assert!(load(&memory, first).unwrap().is_none());
    assert!(load(&memory, next).unwrap().is_some());
    assert!(load(&memory, "bad-reference").is_err());
    assert!(save(&memory, first, "token\r\n").is_err());
}

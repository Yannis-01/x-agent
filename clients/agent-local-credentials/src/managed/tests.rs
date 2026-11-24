use super::*;
use std::cell::RefCell;

#[derive(Default)]
struct Stub(RefCell<Option<StoredBlob>>);

impl Backend for Stub {
    fn read(&self, _: &str) -> Result<Option<StoredBlob>, CredentialError> {
        Ok(self.0.borrow().clone())
    }
    fn write(&self, _: &str, blob: &mut StoredBlob) -> Result<(), CredentialError> {
        self.0.replace(Some(blob.clone()));
        Ok(())
    }
    fn delete(&self, _: &str) -> Result<(), CredentialError> {
        self.0.replace(None);
        Ok(())
    }
}

#[test]
fn service_keys_have_separate_storage_namespace_and_checked_blob() {
    let store = Stub::default();
    let id = "1234567890abcdef1234567890abcdef";
    assert!(target(id).unwrap().starts_with(PREFIX));
    assert!(target("../../wrong").is_err());
    assert!(load(&store, id).unwrap().is_none());
    assert!(save(&store, id, &[0; 32]).is_err());
    save(&store, id, &[3; 32]).unwrap();
    assert_eq!(*load(&store, id).unwrap().unwrap(), [3; 32]);
    store.0.borrow_mut().as_mut().unwrap()[0] = 0;
    assert!(load(&store, id).is_err());
}

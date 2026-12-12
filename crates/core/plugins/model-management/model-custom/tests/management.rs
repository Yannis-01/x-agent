use codeagent_plugin_model_custom::{
    LockedProviderSettings, ProviderManagement, ProviderManagementError, ProviderManagementPolicy,
    provider_store::ProviderMutation,
};
use configuration_and_feature_flags_contracts::settings::{Document, SettingsError};
use core_contracts::ModelRef;
use std::{
    cell::{Cell, RefCell},
    io,
};

struct SettingsFile {
    committed: RefCell<Document>,
    locked: Cell<bool>,
    operations: RefCell<Vec<&'static str>>,
}

struct LockedSettings<'a> {
    initial: Document,
    file: &'a SettingsFile,
}

impl SettingsFile {
    fn record(&self, operation: &'static str) {
        assert!(self.locked.get());
        self.operations.borrow_mut().push(operation);
    }

    fn lock(&self) -> Result<LockedSettings<'_>, SettingsError> {
        assert!(!self.locked.replace(true));
        self.record("lock");
        Ok(LockedSettings {
            initial: self.committed.borrow().clone(),
            file: self,
        })
    }
}

impl LockedProviderSettings for LockedSettings<'_> {
    fn document(&self) -> Option<&Document> {
        self.file.record("document");
        Some(&self.initial)
    }

    fn commit(&mut self, draft: Document) -> Result<(), SettingsError> {
        self.file.record("commit");
        self.file.committed.replace(draft);
        Ok(())
    }

    fn read_committed(&self) -> Result<Option<Document>, SettingsError> {
        self.file.record("read");
        Ok(Some(self.file.committed.borrow().clone()))
    }
}

impl Drop for LockedSettings<'_> {
    fn drop(&mut self) {
        self.file.record("unlock");
        self.file.locked.set(false);
    }
}

#[test]
fn failed_publication_reconciles_under_the_file_lock_and_keeps_the_original_error() {
    let initial: Document = serde_json::from_value(serde_json::json!({
        "enterprise": {"providers": {"fixture": {
            "apiBaseUrl": "https://example.test/v1",
            "mainModel": "previous-model",
        }}}
    }))
    .unwrap();
    let file = SettingsFile {
        committed: RefCell::new(initial.clone()),
        locked: Cell::new(false),
        operations: RefCell::new(Vec::new()),
    };
    let management = ProviderManagement::new(
        initial,
        ProviderManagementPolicy {
            valid_base_url: |_| true,
            has_environment_credential: |_| false,
            profile_available: |_| true,
            protect_credential: |_| unreachable!("selecting a model does not change credentials"),
        },
    )
    .unwrap();
    let attempts = Cell::new(0);
    let result = management.apply(
        || file.lock(),
        || Ok(None),
        ("fixture", ProviderMutation::SetModel("new-model".into())),
        None,
        |document| {
            file.record("prepare");
            let value = serde_json::to_value(document).unwrap();
            let model = value["enterprise"]["providers"]["fixture"]["mainModel"]
                .as_str()
                .unwrap();
            Ok((
                Some(ModelRef {
                    provider_id: Some("fixture".into()),
                    model_id: model.into(),
                }),
                Vec::new(),
            ))
        },
        |model, _| {
            file.record("publish");
            assert_eq!(model.unwrap().model_id, "new-model");
            attempts.set(attempts.get() + 1);
            if attempts.get() == 1 {
                Err(io::Error::other("first publication fails"))
            } else {
                Ok(())
            }
        },
    );

    assert!(matches!(
        result,
        Err(ProviderManagementError::PublishFailed)
    ));
    assert!(!file.locked.get());
    assert_eq!(
        *file.operations.borrow(),
        [
            "lock", "document", "prepare", "commit", "publish", "read", "prepare", "publish",
            "unlock"
        ],
    );
    let providers = management.list(|| Ok(None)).unwrap();
    let public = serde_json::to_value(providers).unwrap();
    assert_eq!(public[0]["main_model"], "new-model");
}

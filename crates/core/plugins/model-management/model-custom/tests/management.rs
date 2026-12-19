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

#[test]
fn empty_deployment_needs_no_gateway_and_keeps_the_initial_choice_unset() {
    let management = ProviderManagement::new(
        Document::new(),
        ProviderManagementPolicy {
            valid_base_url: |_| true,
            has_environment_credential: |_| false,
            profile_available: |_| true,
        },
    )
    .unwrap();
    let (model, registrations) = management
        .startup_routes(codeagent_plugin_model_custom::SettingsModelConnections {
            connect: |_, _, _, _| unreachable!(),
            decrypt: |_| unreachable!(),
            profile_available: |_| true,
        })
        .unwrap();
    assert!(model.provider_id.is_none());
    assert!(model.model_id.is_empty());
    assert!(registrations.is_empty());
}

#[test]
fn only_syntax_errors_are_eligible_for_the_last_good_project_snapshot() {
    use codeagent_plugin_model_custom::model_settings_document;
    for (error, syntax) in [
        (SettingsError::SourceSyntax("sensitive detail".into()), true),
        (SettingsError::Unavailable("sensitive detail".into()), false),
    ] {
        let error = model_settings_document(Err(error)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(!format!("{error:?}").contains("sensitive detail"));
        assert_eq!(
            matches!(
                error
                    .get_ref()
                    .and_then(|e| e.downcast_ref::<SettingsError>()),
                Some(SettingsError::SourceSyntax(_))
            ),
            syntax
        );
    }
}

struct SettingsFile {
    committed: RefCell<Document>,
    locked: Cell<bool>,
    operations: RefCell<Vec<&'static str>>,
}

struct LockedSettings<'a> {
    initial: Document,
    file: &'a SettingsFile,
}

#[test]
fn rename_commits_and_publishes_the_migrated_settings_once() {
    let initial: Document = serde_json::from_value(serde_json::json!({
        "provider":"fixture","model":"old",
        "enterprise":{"providers":{"fixture":{
            "apiBaseUrl":"https://example.test/v1","mainModel":"old",
            "configuredModels":["old","other"],"modelCapabilities":{"old":{"name":"old"}}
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
        },
    )
    .unwrap();
    management
        .apply(
            || file.lock(),
            || Ok(None),
            (
                "fixture",
                ProviderMutation::RenameModel {
                    previous: "old".into(),
                    id: "new".into(),
                    fields: Document::new(),
                },
            ),
            None,
            |document| {
                file.record("prepare");
                let value = serde_json::to_value(document).unwrap();
                let provider = &value["enterprise"]["providers"]["fixture"];
                assert_eq!(value["model"], "new");
                assert_eq!(provider["mainModel"], "new");
                assert_eq!(
                    provider["configuredModels"],
                    serde_json::json!(["new", "other"])
                );
                assert_eq!(provider["modelCapabilities"]["new"]["name"], "new");
                assert!(provider["modelCapabilities"].get("old").is_none());
                Ok((None, Vec::new()))
            },
            |_, _| {
                file.record("publish");
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(
        *file.operations.borrow(),
        ["lock", "document", "prepare", "commit", "publish", "unlock"]
    );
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

#[test]
fn startup_overrides_shadow_whole_providers_without_leaking_into_user_writes() {
    use serde_json::json;
    let doc = |v| serde_json::from_value::<Document>(v).unwrap();
    let initial = doc(json!({
        "provider":"shared","model":"disk",
        "enterprise":{"providers":{
            "shared":{"mainModel":"disk","apiKey":"disk-only"},
            "editable":{"mainModel":"previous","apiBaseUrl":"https://example.test/v1"}
        }}
    }));
    let file = SettingsFile {
        committed: RefCell::new(initial.clone()),
        locked: Cell::new(false),
        operations: RefCell::new(Vec::new()),
    };
    let management = ProviderManagement::with_startup_layers(
        initial,
        ProviderManagementPolicy {
            valid_base_url: |_| true,
            has_environment_credential: |_| false,
            profile_available: |_| true,
        },
        doc(json!({"model":"additional"})),
        doc(
            json!({"provider":"shared","enterprise":{"providers":{"shared":{"mainModel":"flag"}}}}),
        ),
    )
    .unwrap();
    let local = doc(
        json!({"provider":"other","model":"local","enterprise":{"providers":{
            "shared":{"apiKey":"local-only"},"project":{"mainModel":"project"}
        }}}),
    );
    let inputs = management
        .project_inputs(doc(json!({"model":"project"})), Some(local.clone()))
        .unwrap()
        .unwrap();
    assert_eq!(inputs["provider"], "shared");
    assert_eq!(inputs["model"], "local");
    let serialized = serde_json::to_value(inputs).unwrap();
    assert!(
        serialized["enterprise"]["providers"]
            .get("shared")
            .is_none()
    );
    assert_eq!(
        serialized["enterprise"]["providers"]["project"]["mainModel"],
        "project"
    );
    let summaries = serde_json::to_value(management.list(|| Ok(Some(local))).unwrap()).unwrap();
    let row = summaries
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["provider_id"] == "shared")
        .unwrap();
    assert_eq!(row["readonly"], true);
    assert_eq!(row["credential_configured"], false);
    assert!(matches!(
        management.apply(
            || file.lock(),
            || Ok(None),
            ("shared", ProviderMutation::SetModel("change".into())),
            None,
            |_| unreachable!(),
            |_, _| unreachable!()
        ),
        Err(ProviderManagementError::Mutation(
            codeagent_plugin_model_custom::provider_store::StoreError::FlagOverride
        ))
    ));
    management
        .apply(
            || file.lock(),
            || Ok(None),
            ("editable", ProviderMutation::SetModel("next".into())),
            None,
            |effective| {
                assert_eq!(effective["model"], "additional");
                let value = serde_json::to_value(effective).unwrap();
                assert_eq!(
                    value["enterprise"]["providers"]["shared"],
                    json!({"mainModel":"flag"})
                );
                Ok((None, Vec::new()))
            },
            |_, _| Ok(()),
        )
        .unwrap();
    let saved = serde_json::to_value(&*file.committed.borrow()).unwrap();
    assert_eq!(saved["model"], "disk");
    assert_eq!(
        saved["enterprise"]["providers"]["shared"],
        json!({"mainModel":"disk","apiKey":"disk-only"})
    );
    assert_eq!(
        saved["enterprise"]["providers"]["editable"]["mainModel"],
        "next"
    );
}

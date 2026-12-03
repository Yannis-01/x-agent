use agent_runtime_contracts::TurnAdmissionScope;
use codeagent_plugin_session_management::storage::SqliteStore;
use core_contracts::CreateSession;
use core_contracts::ModelRef;
use session_management_contracts::{SessionCreateCommand, SessionCreateError, SessionCreator};

fn input(workspace: &str) -> CreateSession {
    CreateSession {
        request_id: format!("request-{workspace}").into(),
        idempotency_key: format!("key-{workspace}").into(),
        workspace_id: workspace.into(),
        title: "title".into(),
        config_profile: "default".into(),
    }
}

#[test]
fn typed_session_commands_preserve_workspace_owner_branch_and_exact_replay() {
    let store = SqliteStore::open_in_memory().unwrap();
    let creator: &dyn SessionCreator = &store;
    let selected = "server-selected".into();
    let other = "replacement-id".into();
    let request = input("workspace-local");
    creator
        .create_session(SessionCreateCommand::new(&selected, Some(&request)).unwrap())
        .unwrap();
    creator
        .create_session(SessionCreateCommand::new(&selected, Some(&request)).unwrap())
        .unwrap();
    assert_eq!(
        creator.create_session(SessionCreateCommand::new(&other, Some(&request)).unwrap()),
        Err(SessionCreateError::Conflict),
    );
    assert!(!store.session_exists("replacement-id").unwrap());
    let snapshot = store
        .read_session_snapshot("server-selected", Some("local-user"), "v1")
        .unwrap()
        .unwrap();
    let branches = snapshot.branch_catalog.unwrap().branches;
    assert_eq!(branches.len(), 1);
    assert_eq!(branches[0].branch_id, "branch-server-selected");

    let stamp = "2026-11-24T00:00:00Z";
    store
        .create_workspace("foreign", "someone-else", "/work", "policy", stamp)
        .unwrap();
    let foreign = input("foreign");
    assert_eq!(
        creator.create_session(SessionCreateCommand::new(&other, Some(&foreign)).unwrap()),
        Err(SessionCreateError::WorkspaceNotFound),
    );
    assert!(!store.session_exists("replacement-id").unwrap());
}

#[test]
fn legacy_session_command_preserves_duplicate_conflicts() {
    let store = SqliteStore::open_in_memory().unwrap();
    let creator: &dyn SessionCreator = &store;
    let session = "legacy".into();
    let command = SessionCreateCommand::new(&session, None).unwrap();
    creator.create_session(command).unwrap();
    assert_eq!(
        creator.create_session(command),
        Err(SessionCreateError::Conflict)
    );
}

#[test]
fn initial_model_is_atomic_and_replayed_creation_keeps_original_selection() {
    let store = SqliteStore::open_in_memory().unwrap();
    let session_id = "new-session".into();
    let request = input("workspace-local");
    let original = ModelRef {
        provider_id: "original".into(),
        model_id: "model-a".into(),
    };
    let replacement = ModelRef {
        provider_id: "replacement".into(),
        model_id: "model-b".into(),
    };
    for model in [&original, &replacement] {
        let command = SessionCreateCommand::new(&session_id, Some(&request))
            .unwrap()
            .with_initial_model(model);
        SessionCreator::create_session(&store, command).unwrap();
    }
    assert_eq!(
        store
            .read_session_model_selection("new-session", TurnAdmissionScope::Launcher)
            .unwrap(),
        Some(original)
    );

    let invalid_session = "invalid-initial-model".into();
    let invalid = ModelRef {
        provider_id: String::new(),
        model_id: "model-b".into(),
    };
    let command = SessionCreateCommand::new(&invalid_session, None)
        .unwrap()
        .with_initial_model(&invalid);
    assert!(SessionCreator::create_session(&store, command).is_err());
    assert!(!store.session_exists("invalid-initial-model").unwrap());
}

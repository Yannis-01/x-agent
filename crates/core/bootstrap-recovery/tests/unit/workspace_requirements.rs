use super::*;
use serde_json::json;

fn workspace(temp: &tempfile::TempDir) -> String {
    core_runtime_services::event_scopes::normalize_workspace(&temp.path().to_string_lossy())
        .unwrap()
}

#[test]
fn invalid_paths_and_empty_extensions_are_rejected() {
    let relative = json!({"required_workspace_extensions": {"relative/workspace": ["one"]}});
    assert!(WorkspaceRequirements::from_config(&relative).is_err());

    let temp = tempfile::tempdir().unwrap();
    let empty = json!({"required_workspace_extensions": {workspace(&temp): ["one", "  "]}});
    assert!(WorkspaceRequirements::from_config(&empty).is_err());
}

#[test]
fn normalized_duplicate_keys_are_rejected() {
    let temp = tempfile::tempdir().unwrap();
    let key = workspace(&temp);
    let duplicate = json!({
        "required_workspace_extensions": {
            key.clone(): ["one"],
            format!("{key}/."): ["two"]
        }
    });
    assert!(WorkspaceRequirements::from_config(&duplicate).is_err());
}

#[test]
fn publish_and_ready_follow_the_latest_registry() {
    let temp = tempfile::tempdir().unwrap();
    let key = workspace(&temp);
    let config = json!({"required_workspace_extensions": {key.clone(): ["one", "two"]}});
    let requirements = WorkspaceRequirements::from_config(&config).unwrap();
    assert!(!requirements.ready(&key));
    requirements.publish(["one".to_owned()].into()).unwrap();
    assert!(!requirements.ready(&key));
    requirements
        .publish(["one".to_owned(), "two".to_owned()].into())
        .unwrap();
    assert!(requirements.ready(&key));
    assert!(requirements.ready_for(&key, "session"));
}

#[test]
fn session_grants_only_narrow_until_the_next_trusted_startup() {
    let temp = tempfile::tempdir().unwrap();
    let key = workspace(&temp);
    let config = json!({"required_workspace_extensions": {key.clone(): ["one", "two"]}});
    let requirements = WorkspaceRequirements::from_config(&config).unwrap();
    requirements.publish(["one".to_owned(), "two".to_owned()].into()).unwrap();
    let grants = [("session".to_owned(), ["one".to_owned(), "two".to_owned()].into())]
        .into_iter()
        .collect();
    requirements.restrict_sessions(grants).unwrap();
    let policy = requirements.session_extensions().unwrap();
    assert_eq!(policy.sessions_for("one"), vec!["session"]);
    assert!(policy.allows("two", "session"));

    assert!(requirements.select_extensions("session", &["one".to_owned()]));
    assert!(policy.allows("one", "session"));
    assert!(!policy.allows("two", "session"));
    assert!(!requirements.select_extensions("session", &["one".to_owned(), "two".to_owned()]));
    assert!(!policy.allows("two", "session"));
}

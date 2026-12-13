use agent_model_selection_storage::sqlite::{ModelWorkspaceMatch, model_workspace_scope};
use agent_runtime_contracts::TurnAdmissionScope;
use rusqlite::{Connection, params};

#[test]
fn exact_workspace_directory_precedes_canonical_fallback() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(include_str!(
        "../../../../../migrations/001_workspaces_devices.sql"
    ))
    .unwrap();
    let original = "/desktop/bin-link";
    let canonical = "/desktop/bin";
    for (id, owner, root) in [
        ("alias", "alice", original),
        ("canonical", "alice", canonical),
        ("other", "bob", canonical),
    ] {
        db.execute(
            "INSERT INTO workspaces (workspace_id, owner_id, root_path, policy_snapshot_id,
                                     created_at, updated_at)
             VALUES (?1, ?2, ?3, 'policy', 'now', 'now')",
            params![id, owner, root],
        )
        .unwrap();
    }

    let lookup = |scope, directory| {
        model_workspace_scope(&db, scope, None, Some(directory), Some(canonical)).unwrap()
    };
    assert!(matches!(
        lookup(TurnAdmissionScope::Launcher, original),
        ModelWorkspaceMatch::Unique(scope, root)
            if scope.workspace_id.as_deref() == Some("alias") && root == original
    ));
    assert!(matches!(
        lookup(TurnAdmissionScope::Owner("bob"), original),
        ModelWorkspaceMatch::Unique(scope, root)
            if scope.workspace_id.as_deref() == Some("other") && root == canonical
    ));
    assert!(matches!(
        lookup(TurnAdmissionScope::Launcher, "/unregistered"),
        ModelWorkspaceMatch::Ambiguous
    ));
    assert!(matches!(
        lookup(TurnAdmissionScope::Launcher, canonical),
        ModelWorkspaceMatch::Ambiguous
    ));
}

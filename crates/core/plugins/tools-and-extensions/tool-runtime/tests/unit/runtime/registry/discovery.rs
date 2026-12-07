use super::*;
use crate::runtime::registry::LocalToolRegistry;
use serde_json::json;
use std::sync::Arc;
use tool_execution_contracts::*;

fn registry(authority: &ToolAuthority) -> LocalToolRegistry {
    LocalToolRegistry::new(
        authority.verifier(),
        crate::runtime_unit_support::test_recorder(),
    )
}

fn definition(name: &str) -> ToolDefinition {
    ToolDefinition::new(
        ToolName::new(name).unwrap(),
        format!("{name} description"),
        json!({"type":"object"}),
        vec![],
        None,
        Arc::new(|_| Box::pin(async { unreachable!("queries never execute") })),
        Arc::new(|_| unreachable!("queries never materialize")),
    )
    .unwrap()
}

fn options() -> ToolRegistrationOptions {
    ToolRegistrationOptions::new(
        ToolRegistrationOwner::new(),
        ToolSourceId::new("test").unwrap(),
    )
}

fn policy(authority: &ToolAuthority, session: &str) -> ToolAccessPolicy {
    ToolAccessPolicy::new(
        authority
            .caller("agent".into(), session.into(), vec![])
            .unwrap(),
        authority.root_scope(),
        None,
        Default::default(),
    )
    .unwrap()
}

fn register(
    registry: &LocalToolRegistry,
    authority: &ToolAuthority,
    name: &str,
    defer_loading: bool,
) -> ToolRegistration {
    let observation =
        registry
            .diagnostics
            .root(observability_service_contracts::OperationKind::Registry(
                observability_service_contracts::RegistryOperation::Register,
            ));
    registry
        .register_with_presentation(
            &authority.root_scope(),
            definition(name),
            options(),
            ToolPresentation {
                search_hint: (!defer_loading).then(|| format!("hint for {name}")),
                defer_loading,
            },
            None,
            &observation,
        )
        .unwrap()
}

fn names(values: &[&str]) -> std::collections::BTreeSet<ToolName> {
    values
        .iter()
        .map(|value| ToolName::new(*value).unwrap())
        .collect()
}

fn visible_names(registry: &LocalToolRegistry, query: &ToolSchemaQuery) -> Vec<String> {
    registry
        .schemas(query)
        .unwrap()
        .into_infos()
        .into_iter()
        .map(|info| info.schema.name.to_string())
        .collect()
}

#[test]
fn deferred_tools_are_hidden_until_the_session_discovers_them() {
    let authority = ToolAuthority::new();
    let registry = registry(&authority);
    register(&registry, &authority, "Core", false);
    register(&registry, &authority, "Hidden", true);
    let session = core_contracts::SessionId::new("session-a");
    let access = policy(&authority, "session-a");
    let query = ToolSchemaQuery::new(access.clone());
    assert_eq!(visible_names(&registry, &query), ["Core"]);

    let receipt = registry
        .discover_for_session(&session, &names(&["Hidden"]), &access)
        .unwrap();
    assert_eq!(
        receipt.discovered,
        names(&["Hidden"]),
        "the receipt reports the whole session set"
    );
    assert_eq!(receipt.selection_version, 1);
    assert_eq!(visible_names(&registry, &query), ["Core", "Hidden"]);
}

#[test]
fn discovery_is_scoped_to_the_session_and_never_expands_access() {
    let authority = ToolAuthority::new();
    let registry = registry(&authority);
    register(&registry, &authority, "Core", false);
    register(&registry, &authority, "Hidden", true);
    let a = policy(&authority, "session-a");
    let b = policy(&authority, "session-b");
    registry
        .discover_for_session(
            &core_contracts::SessionId::new("session-a"),
            &names(&["Hidden"]),
            &a,
        )
        .unwrap();
    assert_eq!(
        visible_names(&registry, &ToolSchemaQuery::new(a.clone())),
        ["Core", "Hidden"]
    );
    assert_eq!(
        visible_names(&registry, &ToolSchemaQuery::new(b.clone())),
        ["Core"],
        "another session does not inherit discovery"
    );

    let mut denied = ToolSchemaQuery::new(b);
    denied.access = ToolAccessPolicy::new(
        authority
            .caller("agent".into(), "session-b".into(), vec![])
            .unwrap(),
        authority.root_scope(),
        None,
        names(&["Hidden"]),
    )
    .unwrap();
    assert_eq!(
        visible_names(&registry, &denied),
        ["Core"],
        "a deny rule wins over any discovery state"
    );
}

#[test]
fn discover_rejects_unknown_undeferred_and_invisible_names_atomically() {
    let authority = ToolAuthority::new();
    let registry = registry(&authority);
    register(&registry, &authority, "Core", false);
    register(&registry, &authority, "Hidden", true);
    let session = core_contracts::SessionId::new("session-a");
    let access = policy(&authority, "session-a");

    let error = registry
        .discover_for_session(&session, &names(&["Missing"]), &access)
        .unwrap_err();
    assert!(matches!(error, ToolRuntimeError::NotFound { .. }));
    let error = registry
        .discover_for_session(&session, &names(&["Core"]), &access)
        .unwrap_err();
    assert!(matches!(error, ToolRuntimeError::InvalidInput { .. }));

    let denied = ToolAccessPolicy::new(
        authority
            .caller("agent".into(), "session-a".into(), vec![])
            .unwrap(),
        authority.root_scope(),
        None,
        names(&["Hidden"]),
    )
    .unwrap();
    let error = registry
        .discover_for_session(&session, &names(&["Hidden"]), &denied)
        .unwrap_err();
    assert!(matches!(error, ToolRuntimeError::NotVisible { .. }));
    assert!(
        registry
            .discover_for_session(&session, &names(&[]), &access)
            .unwrap()
            .discovered
            .is_empty(),
        "rejected updates leave no partial state"
    );
}

#[test]
fn repeated_discovery_keeps_the_set_and_version_stable_and_unregister_clears_it() {
    let authority = ToolAuthority::new();
    let registry = registry(&authority);
    register(&registry, &authority, "Core", false);
    let hidden = register(&registry, &authority, "Hidden", true);
    let session = core_contracts::SessionId::new("session-a");
    let access = policy(&authority, "session-a");
    let first = registry
        .discover_for_session(&session, &names(&["Hidden"]), &access)
        .unwrap();
    let again = registry
        .discover_for_session(&session, &names(&["Hidden"]), &access)
        .unwrap();
    assert_eq!(again.selection_version, first.selection_version);
    assert_eq!(again.discovered, first.discovered);

    registry.unregister(&hidden).unwrap();
    assert_eq!(
        registry
            .discover_for_session(&session, &names(&["Hidden"]), &access)
            .unwrap_err(),
        ToolRuntimeError::NotFound {
            name: ToolName::new("Hidden").unwrap()
        },
        "a retired registration is no longer discoverable"
    );
}

#[test]
fn deferred_enumeration_only_reports_deferred_registrations_with_their_hints() {
    let authority = ToolAuthority::new();
    let registry = registry(&authority);
    register(&registry, &authority, "Core", false);
    register(&registry, &authority, "Beta", true);
    register(&registry, &authority, "Alpha", true);
    let access = policy(&authority, "session-a");
    let deferred = registry.deferred_presented(&access).unwrap();
    assert_eq!(
        deferred
            .iter()
            .map(|(info, _)| info.schema.name.to_string())
            .collect::<Vec<_>>(),
        ["Alpha", "Beta"]
    );
    assert_eq!(
        deferred[1].1,
        ToolPresentation {
            search_hint: None,
            defer_loading: true,
        }
    );
}

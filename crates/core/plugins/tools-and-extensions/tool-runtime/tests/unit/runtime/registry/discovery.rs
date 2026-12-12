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

/// A query that asks the registry to hide undiscovered deferrable tools.
fn deferred_query(access: ToolAccessPolicy) -> ToolSchemaQuery {
    let mut query = ToolSchemaQuery::new(access);
    query.defer_loading = true;
    query
}

/// A deferrable tool named `n` with the two-character description `dd`.
///
/// Its schema is `{"type":"object"}`, which serializes to 17 characters, so
/// the tool's volume is exactly 1 + 2 + 17 = 20 characters.
fn sized_definition(name: &str, description: &str) -> ToolDefinition {
    ToolDefinition::new(
        ToolName::new(name).unwrap(),
        description.to_owned(),
        json!({"type":"object"}),
        vec![],
        None,
        Arc::new(|_| Box::pin(async { unreachable!("queries never execute") })),
        Arc::new(|_| unreachable!("queries never materialize")),
    )
    .unwrap()
}

fn register_sized(registry: &LocalToolRegistry, authority: &ToolAuthority) -> ToolRegistration {
    let observation =
        registry
            .diagnostics
            .root(observability_service_contracts::OperationKind::Registry(
                observability_service_contracts::RegistryOperation::Register,
            ));
    registry
        .register_with_presentation(
            &authority.root_scope(),
            sized_definition("n", "dd"),
            options(),
            ToolPresentation {
                search_hint: None,
                defer_loading: true,
            },
            None,
            &observation,
        )
        .unwrap()
}

#[test]
fn deferred_tools_are_hidden_until_the_session_discovers_them() {
    let authority = ToolAuthority::new();
    let registry = registry(&authority);
    register(&registry, &authority, "Core", false);
    register(&registry, &authority, "Hidden", true);
    let session = core_contracts::SessionId::new("session-a");
    let access = policy(&authority, "session-a");
    let query = deferred_query(access.clone());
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
        visible_names(&registry, &deferred_query(a.clone())),
        ["Core", "Hidden"]
    );
    assert_eq!(
        visible_names(&registry, &deferred_query(b.clone())),
        ["Core"],
        "another session does not inherit discovery"
    );

    let mut denied = deferred_query(b);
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

/// UT for the deferrable volume being the name, description and schema lengths.
///
/// # Brief
///
/// The volume of one deferrable tool is the sum of three character counts.
#[test]
fn deferrable_chars_sums_name_description_and_schema() {
    let authority = ToolAuthority::new();
    let registry = registry(&authority);
    register_sized(&registry, &authority);
    let access = policy(&authority, "session-a");
    assert_eq!(registry.deferrable_chars(&access).unwrap(), 20);
}

/// UT for the deferrable volume ignoring ordinary registrations.
///
/// # Brief
///
/// Only registrations that declared `defer_loading` contribute.
#[test]
fn deferrable_chars_excludes_non_deferrable() {
    let authority = ToolAuthority::new();
    let registry = registry(&authority);
    register_sized(&registry, &authority);
    registry
        .register(
            &authority.root_scope(),
            sized_definition("large", "a much longer description"),
            options(),
        )
        .unwrap();
    let access = policy(&authority, "session-a");
    assert_eq!(registry.deferrable_chars(&access).unwrap(), 20);
}

/// UT for the deferrable volume never overflowing.
///
/// # Brief
///
/// The sum saturates instead of wrapping. The bound is checked on the pure
/// accumulation rule the registry applies, because a single description long
/// enough to overflow cannot be allocated.
#[test]
fn deferrable_chars_saturates_instead_of_overflowing() {
    assert_eq!(accumulated(&[u64::MAX, 1, 1]), u64::MAX);
    assert_eq!(accumulated(&[u64::MAX / 2 + 1, u64::MAX / 2 + 1]), u64::MAX);
}

/// UT for the deferrable volume following an unregister.
///
/// # Brief
///
/// Unregistering the only deferrable tool leaves a volume of zero.
#[test]
fn deferrable_chars_recomputed_after_unregister() {
    let authority = ToolAuthority::new();
    let registry = registry(&authority);
    let registration = register_sized(&registry, &authority);
    let access = policy(&authority, "session-a");
    assert_eq!(registry.deferrable_chars(&access).unwrap(), 20);

    registry.unregister(&registration).unwrap();
    assert_eq!(registry.deferrable_chars(&access).unwrap(), 0);
}

/// UT for the deferral flag off listing deferrable tools.
///
/// # Brief
///
/// A request that does not defer sees every authorized tool.
#[test]
fn sdv_deferral_off_lists_deferrable_tools() {
    let authority = ToolAuthority::new();
    let registry = registry(&authority);
    register(&registry, &authority, "Hidden", true);
    let access = policy(&authority, "session-a");
    assert_eq!(
        visible_names(&registry, &ToolSchemaQuery::new(access)),
        ["Hidden"]
    );
}

/// UT for the deferral flag on hiding undiscovered tools.
///
/// # Brief
///
/// A deferred registration stays out of the listing until discovered.
#[test]
fn sdv_deferral_on_hides_undiscovered_tools() {
    let authority = ToolAuthority::new();
    let registry = registry(&authority);
    register(&registry, &authority, "Hidden", true);
    let access = policy(&authority, "session-a");
    assert!(visible_names(&registry, &deferred_query(access)).is_empty());
}

/// UT for discovered tools staying listed under deferral.
///
/// # Brief
///
/// Discovery makes a deferred registration visible to that session only.
#[test]
fn sdv_deferral_on_keeps_discovered_tools() {
    let authority = ToolAuthority::new();
    let registry = registry(&authority);
    register(&registry, &authority, "Hidden", true);
    let access = policy(&authority, "session-a");
    registry
        .discover_for_session(
            &core_contracts::SessionId::new("session-a"),
            &names(&["Hidden"]),
            &access,
        )
        .unwrap();
    assert_eq!(
        visible_names(&registry, &deferred_query(access)),
        ["Hidden"]
    );
}

/// UT for non-deferrable tools being unaffected by the flag.
///
/// # Brief
///
/// The flag only filters registrations that declared `defer_loading`.
#[test]
fn sdv_deferral_on_keeps_non_deferrable_tools() {
    let authority = ToolAuthority::new();
    let registry = registry(&authority);
    register(&registry, &authority, "builtin", false);
    let access = policy(&authority, "session-a");
    assert_eq!(
        visible_names(&registry, &deferred_query(access)),
        ["builtin"]
    );
}

/// UT for the flag leaving callability unchanged.
///
/// # Brief
///
/// Hiding is a presentation filter; the tool stays callable under the same
/// access policy.
#[test]
fn sdv_deferral_does_not_change_callability() {
    let authority = ToolAuthority::new();
    let registry = registry(&authority);
    register(&registry, &authority, "Hidden", true);
    let access = policy(&authority, "session-a");
    assert!(visible_names(&registry, &deferred_query(access.clone())).is_empty());
    let (entry, _info) = registry
        .bind_info(&ToolName::new("Hidden").unwrap(), &access)
        .unwrap();
    assert_eq!(entry.registration.name().as_str(), "Hidden");
}

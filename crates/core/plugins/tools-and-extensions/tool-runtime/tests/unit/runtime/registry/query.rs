use super::*;
use serde_json::json;
use std::{collections::BTreeSet, sync::Arc};
use tool_execution_contracts::*;

fn registry(authority: &ToolAuthority, entries: usize, bytes: usize) -> LocalToolRegistry {
    LocalToolRegistry::new(
        authority.verifier(),
        crate::runtime_unit_support::test_recorder(),
    )
    .with_schema_cache(
        std::num::NonZeroUsize::new(entries).unwrap(),
        std::num::NonZeroUsize::new(bytes).unwrap(),
    )
}
fn definition(value: &str) -> ToolDefinition {
    ToolDefinition::new(
        ToolName::new(value).unwrap(),
        "cache projection",
        json!({"type":"object"}),
        vec![],
        None,
        Arc::new(|_| Box::pin(async { unreachable!("query never executes") })),
        Arc::new(|_| unreachable!("query never materializes an outcome")),
    )
    .unwrap()
}
fn options() -> ToolRegistrationOptions {
    ToolRegistrationOptions::new(
        ToolRegistrationOwner::new(),
        ToolSourceId::new("opaque").unwrap(),
    )
}
fn query(authority: &ToolAuthority, scope: ScopeKey, caps: Vec<ToolCapability>) -> ToolSchemaQuery {
    ToolSchemaQuery::new(
        ToolAccessPolicy::new(
            authority
                .caller("same-label".into(), "session".into(), caps)
                .unwrap(),
            scope,
            None,
            BTreeSet::new(),
        )
        .unwrap(),
    )
}
fn same_bytes(left: &ToolSchemaSnapshot, right: &ToolSchemaSnapshot) -> bool {
    std::ptr::eq(left.bytes().as_ptr(), right.bytes().as_ptr())
}

/// UT for the deferral flag being part of the projection cache key.
///
/// # Brief
///
/// Two queries that differ only in the flag are cached as two entries, and
/// repeating either one reuses its own projection.
#[test]
fn sdv_deferral_flag_does_not_reuse_projection() {
    let authority = ToolAuthority::new();
    let registry = registry(&authority, 16, 64 * 1024);
    let scope = authority.root_scope();
    let registration = registry
        .register_with_presentation(
            &scope,
            definition("Hidden"),
            options(),
            crate::ToolPresentation {
                search_hint: None,
                defer_loading: true,
            },
            None,
            &registry
                .diagnostics
                .root(observability_service_contracts::OperationKind::Registry(
                    observability_service_contracts::RegistryOperation::Register,
                )),
        )
        .unwrap();
    let mut off = query(&authority, scope, vec![]);
    assert_eq!(registry.schemas(&off).unwrap().schemas().len(), 1);
    off.defer_loading = true;
    assert!(registry.schemas(&off).unwrap().schemas().is_empty());

    {
        let cache = registry.schema_cache.lock().unwrap();
        assert_eq!(cache.entries.len(), 2);
        let mut flags: Vec<bool> = cache
            .entries
            .iter()
            .map(|entry| entry.key.defer_loading)
            .collect();
        flags.sort();
        assert_eq!(flags, [false, true]);
    }
    let mut again = off.clone();
    again.defer_loading = false;
    let first = registry.schemas(&again).unwrap();
    assert_eq!(first.schemas().len(), 1);
    assert!(same_bytes(&first, &registry.schemas(&again).unwrap()));
    assert!(registry.schemas(&off).unwrap().schemas().is_empty());
    registry.unregister(&registration).unwrap();
}

#[test]
fn bounded_lru_reuses_actual_projection_and_eviction_recomputes() {
    let authority = ToolAuthority::new();
    let registry = registry(&authority, 2, 64 * 1024);
    let scope = authority.root_scope();
    registry
        .register(&scope, definition("one"), options())
        .unwrap();
    let mut query = query(&authority, scope, vec![]);
    let first = registry.schemas(&query).unwrap();
    assert!(same_bytes(&first, &registry.schemas(&query).unwrap()));
    query.plan_version = 1;
    let second = registry.schemas(&query).unwrap();
    query.plan_version = 0;
    assert!(same_bytes(&first, &registry.schemas(&query).unwrap())); // refresh LRU
    query.plan_version = 2;
    let third = registry.schemas(&query).unwrap();
    assert!(!same_bytes(&first, &third));
    let cache = registry.schema_cache.lock().unwrap();
    assert_eq!(cache.entries.len(), 2);
    assert!(cache.bytes <= cache.byte_limit);
    assert_eq!(
        cache.bytes,
        cache.entries.iter().map(|entry| entry.bytes).sum::<usize>()
    );
    drop(cache);
    query.plan_version = 1;
    assert!(!same_bytes(&second, &registry.schemas(&query).unwrap()));
}

#[test]
fn byte_budget_charges_schema_heap_and_keys_and_oversize_is_a_normal_miss() {
    let authority = ToolAuthority::new();
    let scope = authority.root_scope();
    let generous = registry(&authority, 20, 1024 * 1024);
    generous
        .register(&scope, definition("one"), options())
        .unwrap();
    let mut query = query(&authority, scope.clone(), vec![]);
    let first = generous.schemas(&query).unwrap();
    let charge = generous.schema_cache.lock().unwrap().bytes;
    assert!(charge > first.bytes().len() + std::mem::size_of::<ToolSchema>());
    let limited = registry(&authority, 20, charge * 2 - 1);
    limited
        .register(&scope, definition("one"), options())
        .unwrap();
    for plan in 0..100 {
        query.plan_version = plan;
        limited.schemas(&query).unwrap();
        let cache = limited.schema_cache.lock().unwrap();
        assert_eq!(cache.entries.len(), 1, "bytes, not the entry limit, evict");
        assert!(cache.bytes <= cache.byte_limit);
    }
    let tiny = registry(&authority, 1, 1);
    tiny.register(&scope, definition("one"), options()).unwrap();
    let a = tiny.schemas(&query).unwrap();
    let b = tiny.schemas(&query).unwrap();
    assert_eq!(a.bytes(), b.bytes());
    assert!(!same_bytes(&a, &b));
    assert!(tiny.schema_cache.lock().unwrap().entries.is_empty());
    assert_eq!(tiny.schema_cache.lock().unwrap().bytes, 0);
}

#[test]
fn every_hit_reauthorizes_winners_and_effective_selection_without_permission_keys() {
    let authority = ToolAuthority::new();
    let registry = registry(&authority, 16, 64 * 1024);
    let root = authority.root_scope();
    let cap = authority.capability();
    registry
        .register(&root, definition("secret"), options())
        .unwrap();
    let formerly_visible = registry
        .schemas(&query(&authority, root.clone(), vec![]))
        .unwrap();
    assert_eq!(formerly_visible.schemas().len(), 1);
    let mut restricted = definition("secret");
    restricted.required_capabilities.push(cap.clone());
    let mut shadow = options();
    shadow.conflict = ToolConflictPolicy::Shadow;
    shadow.priority = 1;
    registry.register(&root, restricted, shadow).unwrap();
    let allowed = query(&authority, root.clone(), vec![cap.clone()]);
    let warm = registry.schemas(&allowed).unwrap();
    assert_eq!(warm.schemas().len(), 1);
    // Same labels do not copy a capability; a new opaque caller is checked.
    let denied = query(&authority, root.clone(), vec![]);
    assert!(registry.schemas(&denied).unwrap().schemas().is_empty());
    let mut filtered = allowed.clone();
    filtered.access = ToolAccessPolicy::new(
        allowed.access.caller().clone(),
        root.clone(),
        None,
        BTreeSet::from([ToolName::new("secret").unwrap()]),
    )
    .unwrap();
    assert!(registry.schemas(&filtered).unwrap().schemas().is_empty());
    filtered = allowed.clone();
    filtered.selection = Some(BTreeSet::new());
    assert!(registry.schemas(&filtered).unwrap().schemas().is_empty());
    let another_allowed = query(&authority, root, vec![cap]);
    assert!(same_bytes(
        &warm,
        &registry.schemas(&another_allowed).unwrap()
    ));
    let foreign = ToolAuthority::new();
    assert!(matches!(
        registry.schemas(&query(&foreign, foreign.root_scope(), vec![])),
        Err(ToolRuntimeError::Access(ToolAccessError::ForeignAuthority))
    ));
}

#[test]
fn ordering_selection_and_scope_choose_actual_instances_before_reusing_data() {
    let authority = ToolAuthority::new();
    let registry = registry(&authority, 16, 64 * 1024);
    let root = authority.root_scope();
    let child = authority.child_scope(&root).unwrap();
    let sibling = authority.child_scope(&root).unwrap();
    let mut order = options();
    order.display_order = -1;
    registry.register(&root, definition("z"), order).unwrap();
    registry
        .register(&root, definition("a"), options())
        .unwrap();
    let mut root_query = query(&authority, root, vec![]);
    let original = registry.schemas(&root_query).unwrap();
    assert_eq!(original.schemas()[0].name.as_str(), "z");
    root_query.order = ToolSchemaOrder::Name;
    let ordered = registry.schemas(&root_query).unwrap();
    assert_eq!(ordered.schemas()[0].name.as_str(), "a");
    assert!(!same_bytes(&original, &ordered));
    let mut local = options();
    local.conflict = ToolConflictPolicy::Shadow;
    let mut replacement = definition("a");
    replacement.description = "child data".into();
    registry.register(&child, replacement, local).unwrap();
    let local = registry.schemas(&query(&authority, child, vec![])).unwrap();
    let sibling = registry
        .schemas(&query(&authority, sibling, vec![]))
        .unwrap();
    assert!(
        local
            .schemas()
            .iter()
            .any(|schema| schema.description == "child data")
    );
    assert!(
        !sibling
            .schemas()
            .iter()
            .any(|schema| schema.description == "child data")
    );
    root_query.selection = Some(BTreeSet::from([ToolName::new("a").unwrap()]));
    assert_eq!(registry.schemas(&root_query).unwrap().schemas().len(), 1);
}

#[test]
fn registration_changes_and_retirement_clear_data_even_when_bytes_match() {
    let authority = ToolAuthority::new();
    let registry = registry(&authority, 16, 64 * 1024);
    let scope = authority.root_scope();
    let first = registry
        .register(&scope, definition("same"), options())
        .unwrap();
    let query = query(&authority, scope.clone(), vec![]);
    let old = registry.schemas(&query).unwrap();
    registry.unregister(&first).unwrap();
    assert!(registry.schema_cache.lock().unwrap().entries.is_empty());
    registry
        .register(&scope, definition("same"), options())
        .unwrap();
    let current = registry.schemas(&query).unwrap();
    assert_eq!(current.bytes(), old.bytes());
    assert!(!same_bytes(&current, &old));
    assert!(current.infos()[0].generation > old.infos()[0].generation);
    registry.retire().unwrap();
    assert!(registry.schema_cache.lock().unwrap().entries.is_empty());
    assert_eq!(registry.schema_cache.lock().unwrap().bytes, 0);
    assert!(matches!(
        registry.schemas(&query),
        Err(ToolRuntimeError::Unavailable)
    ));
}

#[test]
fn overlapping_query_and_unregister_cannot_insert_an_old_view_after_invalidation() {
    let authority = ToolAuthority::new();
    let registry = Arc::new(registry(&authority, 16, 64 * 1024));
    let scope = authority.root_scope();
    let handle = registry
        .register(&scope, definition("old"), options())
        .unwrap();
    let query = query(&authority, scope, vec![]);
    let cache_guard = registry.schema_cache.lock().unwrap();
    let querying = registry.clone();
    let querying_input = query.clone();
    let reader = std::thread::spawn(move || querying.schemas(&querying_input).unwrap());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        if matches!(
            registry.state.try_lock(),
            Err(std::sync::TryLockError::WouldBlock)
        ) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "query reaches its linearization lock"
        );
        std::thread::yield_now();
    }
    let withdrawing = registry.clone();
    let writer = std::thread::spawn(move || withdrawing.unregister(&handle).unwrap());
    drop(cache_guard);
    let old = reader.join().unwrap();
    assert!(writer.join().unwrap());
    assert_eq!(old.schemas().len(), 1);
    assert!(registry.schema_cache.lock().unwrap().entries.is_empty());
    assert!(registry.schemas(&query).unwrap().schemas().is_empty());
}

#[test]
fn poisoned_data_cache_never_changes_authorization_or_prevents_retirement_cleanup() {
    let authority = ToolAuthority::new();
    let registry = Arc::new(registry(&authority, 16, 64 * 1024));
    let scope = authority.root_scope();
    registry
        .register(&scope, definition("one"), options())
        .unwrap();
    let query = query(&authority, scope, vec![]);
    let original = registry.schemas(&query).unwrap();
    let poison = registry.clone();
    assert!(
        std::thread::spawn(move || {
            let _cache = poison.schema_cache.lock().unwrap();
            panic!("controlled data-cache lock failure");
        })
        .join()
        .is_err()
    );
    let recomputed = registry.schemas(&query).unwrap();
    assert_eq!(recomputed.bytes(), original.bytes());
    assert!(!same_bytes(&recomputed, &original));
    registry.retire().unwrap();
    assert!(matches!(
        registry.schemas(&query),
        Err(ToolRuntimeError::Unavailable)
    ));
    let cache = registry
        .schema_cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    assert!(cache.entries.is_empty());
    assert_eq!(cache.bytes, 0);
}

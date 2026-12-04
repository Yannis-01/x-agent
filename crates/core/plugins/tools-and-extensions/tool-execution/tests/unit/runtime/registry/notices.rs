use super::*;
use tool_execution_contracts::{ToolAuthority, ToolRegistrationOwner, ToolSourceId};
#[test]
fn max_revision_retirement_is_once_terminal_and_still_closes_the_actual_registry() {
    let authority = ToolAuthority::new();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let saved = seen.clone();
    let registry = LocalToolRegistry::new(
        authority.verifier(),
        NonZeroUsize::new(1).unwrap(),
        NonZeroUsize::new(32).unwrap(),
        NonZeroUsize::new(262144).unwrap(),
        crate::runtime_unit_support::test_recorder(),
    )
    .with_notifications(
        Arc::new(()),
        Arc::new(move |notice, _| saved.lock().unwrap().push(notice)),
    );
    registry.state.lock().unwrap().version = u64::MAX;
    registry.retire().unwrap();
    registry.retire().unwrap();
    let notices = seen.lock().unwrap();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].revision, u64::MAX);
    assert!(matches!(notices[0].change, ToolRegistryViewChange::Retired));
    assert!(registry.state.lock().unwrap().retired);
    assert!(matches!(
        registry.state(),
        Err(ToolRuntimeError::Unavailable)
    ));
}

fn definition() -> ToolDefinition {
    ToolDefinition::new(
        ToolName::new("bounded.counter").unwrap(),
        "counter boundary",
        serde_json::json!({"type":"object"}),
        vec![],
        None,
        Arc::new(|_| Box::pin(async { unreachable!("catalog-only callback") })),
        Arc::new(|_| unreachable!("catalog-only descriptor")),
    )
    .unwrap()
}
#[test]
fn exhausted_registration_and_view_counters_never_partially_mutate_or_publish() {
    let authority = ToolAuthority::new();
    let registry = LocalToolRegistry::new(
        authority.verifier(),
        NonZeroUsize::new(1).unwrap(),
        NonZeroUsize::new(32).unwrap(),
        NonZeroUsize::new(262144).unwrap(),
        crate::runtime_unit_support::test_recorder(),
    );
    let options = || {
        ToolRegistrationOptions::new(
            ToolRegistrationOwner::new(),
            ToolSourceId::new("opaque").unwrap(),
        )
    };
    registry.state.lock().unwrap().registration_generation = u64::MAX;
    assert!(matches!(
        registry.register(&authority.root_scope(), definition(), options()),
        Err(ToolRuntimeError::Unavailable)
    ));
    let state = registry.state.lock().unwrap();
    assert!(state.entries.is_empty());
    assert_eq!(state.version, 0);
    drop(state);
    registry.state.lock().unwrap().registration_generation = 0;
    registry.state.lock().unwrap().version = u64::MAX;
    assert!(matches!(
        registry.register(&authority.root_scope(), definition(), options()),
        Err(ToolRuntimeError::Unavailable)
    ));
    let state = registry.state.lock().unwrap();
    assert!(state.entries.is_empty());
    assert_eq!(state.registration_generation, 0);
    drop(state);
    let mut disabled = options();
    disabled.enabled = false;
    let hidden = registry
        .register(&authority.root_scope(), definition(), disabled)
        .unwrap();
    assert_eq!(hidden.generation(), 1);
    assert!(registry.unregister(&hidden).unwrap());
    assert_eq!(registry.state.lock().unwrap().version, u64::MAX);
}

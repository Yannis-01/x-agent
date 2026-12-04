use super::super::LocalToolRegistry;
use core_contracts::*;
use std::{
    num::NonZeroUsize,
    sync::{Arc, Weak, mpsc},
};
use tool_execution_contracts::*;

struct Captured {
    registry: Weak<LocalToolRegistry>,
    dropped_unlocked: mpsc::Sender<bool>,
}
impl Drop for Captured {
    fn drop(&mut self) {
        let registry = self.registry.upgrade().unwrap();
        let unlocked = registry.state.try_lock().is_ok();
        self.dropped_unlocked.send(unlocked).unwrap();
    }
}
#[test]
fn revision_overflow_releases_the_uncommitted_aliased_candidate_outside_the_registry_lock() {
    let authority = ToolAuthority::new();
    let registry = Arc::new(LocalToolRegistry::new(
        authority.verifier(),
        NonZeroUsize::new(4).unwrap(),
        NonZeroUsize::new(16).unwrap(),
        NonZeroUsize::new(65_536).unwrap(),
        crate::runtime_unit_support::test_recorder(),
    ));
    registry.state.lock().unwrap().version = u64::MAX;
    let (dropped, received) = mpsc::channel();
    let capture = Captured {
        registry: Arc::downgrade(&registry),
        dropped_unlocked: dropped,
    };
    let definition = ToolDefinition::new(
        ToolName::new("canonical").unwrap(),
        "candidate",
        serde_json::json!({"type":"object"}),
        vec![],
        None,
        Arc::new(move |_| {
            let _owned = &capture;
            Box::pin(async { unreachable!() })
        }),
        Arc::new(|_| unreachable!()),
    )
    .unwrap()
    .with_aliases(vec![ToolName::new("alternate").unwrap()])
    .unwrap();
    let options = ToolRegistrationOptions::new(
        ToolRegistrationOwner::new(),
        ToolSourceId::new("opaque").unwrap(),
    );
    assert!(matches!(
        registry.register(&authority.root_scope(), definition, options),
        Err(ToolRuntimeError::Unavailable)
    ));
    assert!(
        received
            .recv_timeout(std::time::Duration::from_secs(1))
            .unwrap()
    );
    let state = registry.state.lock().unwrap();
    assert!(state.entries.is_empty());
    assert_eq!(state.registration_generation, 0);
    assert_eq!(state.version, u64::MAX);
}

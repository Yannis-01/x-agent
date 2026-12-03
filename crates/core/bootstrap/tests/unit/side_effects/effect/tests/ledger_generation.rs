//! Cordis 退役后，新派发不能绕过已绑定的账本。

use super::*;
use crate::side_effects::{EffectLedgerPlugin, EffectLedgerService};
use cordis_rs::sdk::PropertyContextExt as _;
use cordis_rs::{FiberHandle, PreparedPlugin, Runtime};
use std::sync::Arc;

#[tokio::test]
async fn retired_ledger_never_publishes_an_approved_effect() {
    let (mut state, context, approval) = prepare::<1>();
    let store = state.storage.as_ref().unwrap().clone();
    let (_runtime, fiber) = mount(&mut state, store.clone()).await;
    fiber.dispose().await.unwrap();

    let result = dispatch(
        &state,
        attempt::<1>(&context, &approval),
        &Driver::<1>(Cell::new(false)),
        |_| panic!("已退役的账本不能授权新的副作用"),
    );
    assert!(matches!(result, Err(ErrorCategory::Unavailable)));
    assert!(!store.pending_external_invocation("t", 4).unwrap());
}

#[tokio::test]
async fn retiring_after_publication_leaves_an_unknown_outcome_without_republication() {
    let (mut state, context, approval) = prepare::<1>();
    let store = state.storage.as_ref().unwrap().clone();
    let (_runtime, fiber) = mount(&mut state, store.clone()).await;
    let handle = tokio::runtime::Handle::current();
    let (mut state, context, approval) = tokio::task::spawn_blocking(move || {
        let driver = Driver::<1>(Cell::new(false));
        let result = dispatch(&state, attempt::<1>(&context, &approval), &driver, |_| {
            driver.0.set(true);
            handle.block_on(fiber.dispose()).unwrap();
            Ok(())
        });
        assert!(matches!(result, Err(ErrorCategory::SideEffectUnknown)));
        (state, context, approval)
    })
    .await
    .unwrap();
    assert!(store.pending_external_invocation("t", 4).unwrap());
    let (_replacement, _fiber) = mount(&mut state, store.clone()).await;
    let replay = dispatch(
        &state,
        attempt::<1>(&context, &approval),
        &Driver::<1>(Cell::new(true)),
        |_| panic!("重新挂载后不能派发结果未知的原意图"),
    );
    assert!(matches!(replay, Err(ErrorCategory::SideEffectUnknown)));
    assert!(store.pending_external_invocation("t", 4).unwrap());
}

#[tokio::test]
async fn startup_reconciliation_does_not_read_evidence_with_a_retired_ledger() {
    let (mut state, context, approval) = prepare::<1>();
    let store = state.storage.as_ref().unwrap().clone();
    let (_runtime, fiber) = mount(&mut state, store.clone()).await;
    let result = dispatch(
        &state,
        attempt::<1>(&context, &approval),
        &Driver::<1>(Cell::new(false)),
        |_| Err(PublicationFailure::Uncertain),
    );
    assert!(matches!(result, Err(ErrorCategory::SideEffectUnknown)));
    store
        .commit_invocation_reconcile(TurnWrite {
            turn_id: "t",
            session_id: "s",
            before: TurnVersion {
                state: "Running",
                version: 4,
            },
            after: TurnVersion {
                state: "Reconcile",
                version: 5,
            },
        })
        .unwrap();
    let probe = VerificationProbe(Cell::new(0));
    crate::side_effects::recovery::settle_confirmed_effects(&state, &probe);
    assert_eq!(probe.0.get(), 1);

    fiber.dispose().await.unwrap();
    crate::side_effects::recovery::settle_confirmed_effects(&state, &probe);
    assert_eq!(probe.0.get(), 1);
}

struct VerificationProbe(Cell<usize>);

impl EffectEvidence for VerificationProbe {
    fn descriptor(&self) -> EffectDescriptor<'_> {
        EffectDescriptor {
            kind: Driver::<1>::KIND,
            plugin_id: Driver::<1>::PLUGIN_ID,
            plugin_version: Driver::<1>::PLUGIN_VERSION,
            capability: Driver::<1>::CAPABILITY,
            action: Driver::<1>::ACTION,
            required_permissions: Driver::<1>::REQUIRED_PERMISSIONS,
            policy_version: Driver::<1>::POLICY_VERSION,
            package_digest: None,
        }
    }

    fn verify_effect(&self, _: EffectKey<'_>) -> io::Result<Option<ConfirmedReference>> {
        self.0.set(self.0.get() + 1);
        Ok(None)
    }
}

async fn mount(state: &mut ServerState, store: SqliteStore) -> (Runtime, FiberHandle) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let prepared = PreparedPlugin::prepare(EffectLedgerPlugin, Arc::new(store)).unwrap();
    let fiber = context.spawn(prepared).await.unwrap();
    state.bind_effect_ledger(
        context
            .reflect()
            .get::<EffectLedgerService>(cordis_rs::ServiceVisibility::Published)
            .unwrap()
            .unwrap(),
    );
    (runtime, fiber)
}

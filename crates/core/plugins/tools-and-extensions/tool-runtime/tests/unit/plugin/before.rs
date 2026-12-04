//! Every installed before policy must run; the around chain may not stop at
//! the first listener when a definition requires several policies.
use super::*;
use tool_execution_contracts::{PreToolDecision, ToolPolicyId};

use crate::runtime_unit_support as support;
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use support::*;

fn allowing(scope: ScopeKey, id: ToolPolicyId, runs: Arc<AtomicUsize>) -> ToolBeforePolicyConfig {
    let counter = runs.clone();
    ToolBeforePolicyConfig {
        id,
        scope,
        priority: 0,
        middleware: vec![],
        evaluator: Arc::new(move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(PreToolDecision::Allow) })
        }),
    }
}
async fn mount(f: &Fixture, id: ToolPolicyId, runs: Arc<AtomicUsize>) -> FiberHandle {
    let counter = runs.clone();
    f.context
        .plugin(
            ToolBeforePolicyCapturePlugin,
            (
                f.authority.root_scope(),
                id,
                Arc::new(move |_| {
                    counter.fetch_add(1, Ordering::SeqCst);
                    Arc::new(move |_| {
                        Box::pin(async { Ok(PreToolDecision::Allow) }) as ToolBeforeFuture
                    }) as ToolBeforeEvaluator
                }),
            ),
        )
        .await
        .unwrap()
}
#[tokio::test]
async fn every_required_before_policy_runs_before_the_call_is_admitted() {
    let f = Fixture::new(1).await;
    let first = ToolPolicyId::new();
    let second = ToolPolicyId::new();
    let first_runs = Arc::new(AtomicUsize::new(0));
    let second_runs = Arc::new(AtomicUsize::new(0));
    mount(&f, first.clone(), first_runs.clone()).await;
    mount(&f, second.clone(), second_runs.clone()).await;
    f.register(
        tool("before.chain", echo()).with_required_before(vec![first.clone(), second.clone()]),
    );
    let result = f
        .invoke(call("before.chain", json!({})), f.call_context())
        .await;
    assert!(matches!(result.outcome(), Ok(ToolOutcome::Completed(_))));
    assert_eq!(first_runs.load(Ordering::SeqCst), 1);
    assert_eq!(second_runs.load(Ordering::SeqCst), 1);
    f.fiber.dispose().await.unwrap();
}
#[tokio::test]
async fn a_missing_required_before_policy_keeps_the_call_unavailable() {
    let f = Fixture::new(1).await;
    let present = ToolPolicyId::new();
    let absent = ToolPolicyId::new();
    mount(&f, present.clone(), Arc::new(AtomicUsize::new(0))).await;
    f.register(
        tool("before.missing", echo()).with_required_before(vec![present.clone(), absent.clone()]),
    );
    let result = f
        .invoke(call("before.missing", json!({})), f.call_context())
        .await;
    assert!(matches!(
        result.outcome(),
        Err(ToolRuntimeError::Unavailable)
    ));
    f.fiber.dispose().await.unwrap();
}

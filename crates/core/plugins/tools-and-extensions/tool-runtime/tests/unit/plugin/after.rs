//! Exercise the production installer receipt with real SDK/Runtime ownership.
use super::*;
use crate::{ToolExecutionExtensionConfig, ToolExecutionExtensionPlugin};
use tool_execution_contracts::*;

use crate::runtime_unit_support as support;
use cordis_plugin_sdk::ServiceVisibility;
use cordis_plugin_sdk::sdk::PropertyContextExt;
use serde_json::json;
use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};
use support::*;
use tokio::sync::Semaphore;
use tool_execution_contracts::ToolEnvironmentEvent;

struct Capture;
struct Config {
    policy: ToolAfterPolicyConfig,
    receipt: Arc<Mutex<Option<ToolAfterRegistration>>>,
}
impl Plugin for Capture {
    type Config = Config;
    type Input = Config;
    type PrepareError = Infallible;
    type ApplyError = super::super::runtime::ToolRuntimeProviderError;
    fn name(&self) -> &str {
        "test.capture-after-installer"
    }
    fn prepare(&self, c: Config) -> Result<Config, Infallible> {
        Ok(c)
    }
    fn inject(&self, _: &Config) -> InjectSpec {
        InjectSpec::none().require::<ToolRuntimeService>()
    }
    async fn apply(&self, context: PluginRunContext, c: &Config) -> Result<(), Self::ApplyError> {
        let installed = install(context, &c.policy).await?;
        *c.receipt.lock().unwrap() = Some(installed);
        Ok(())
    }
}
fn policy_id() -> ToolPolicyId {
    ToolPolicyId::new()
}
async fn mount(
    f: &Fixture,
    id: ToolPolicyId,
    handler: ToolAfterHandler,
) -> (FiberHandle, ToolAfterRegistration) {
    let receipt = Arc::new(Mutex::new(None));
    let owner = f
        .context
        .plugin(
            Capture,
            Config {
                policy: ToolAfterPolicyConfig {
                    id,
                    scope: f.authority.root_scope(),
                    priority: 0,
                    handler,
                },
                receipt: receipt.clone(),
            },
        )
        .await
        .unwrap();
    let registration = receipt.lock().unwrap().take().unwrap();
    (owner, registration)
}
fn text(value: &'static str) -> ToolAfterHandler {
    Arc::new(move |_, _| Box::pin(async move { Ok(ToolOutputDraft::new(ToolResult::text(value))) }))
}
fn append(suffix: &'static str) -> ToolAfterHandler {
    Arc::new(move |_, downstream| {
        Box::pin(async move {
            let mut draft = downstream;
            draft.result = ToolResult::text(format!("{}{suffix}", draft.result.content.clone()));
            Ok(draft)
        })
    })
}

#[tokio::test]
async fn after_input_reports_the_actual_body_duration() {
    let f = Fixture::new(1).await;
    struct DelayedEnvironment;
    struct Config;
    impl Plugin for DelayedEnvironment {
        type Config = Config;
        type Input = Config;
        type PrepareError = Infallible;
        type ApplyError = std::io::Error;
        fn name(&self) -> &str {
            "test.delayed-environment"
        }
        fn prepare(&self, config: Config) -> Result<Config, Infallible> {
            Ok(config)
        }
        fn inject(&self, _: &Config) -> InjectSpec {
            InjectSpec::none()
        }
        async fn apply(
            &self,
            context: PluginRunContext,
            _: &Config,
        ) -> Result<(), Self::ApplyError> {
            context
                .on(Listener::<ToolEnvironmentEvent>::around(
                    |_, request, next| {
                        Box::pin(async move {
                            tokio::time::sleep(Duration::from_millis(200)).await;
                            next.run(request).await
                        })
                    },
                ))
                .map_err(std::io::Error::other)?;
            Ok(())
        }
    }
    f.context.plugin(DelayedEnvironment, Config).await.unwrap();
    let id = ToolPolicyId::new();
    let durations = Arc::new(std::sync::Mutex::new(Vec::<Option<u64>>::new()));
    let recorded = durations.clone();
    let handler: ToolAfterHandler = Arc::new(move |input, downstream| {
        recorded.lock().unwrap().push(input.duration_ms());
        Box::pin(async move { Ok(downstream) })
    });
    let (owner, _receipt) = mount(&f, id.clone(), handler).await;
    f.register(
        tool(
            "after.duration",
            Arc::new(|_| {
                Box::pin(async move {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                    Ok(raw_text("done"))
                })
            }),
        )
        .with_required_after(vec![id]),
    );
    let result = f
        .invoke(call("after.duration", json!({})), f.call_context())
        .await;
    assert!(matches!(
        result.outcome(),
        Ok(ToolOutcome::Completed(output)) if output.content == "done"
    ));
    let durations = durations.lock().unwrap();
    assert_eq!(durations.len(), 1);
    assert!(
        durations[0].is_some_and(|duration| duration >= 20),
        "actual body duration must reach the after policy: {durations:?}"
    );
    assert!(
        durations[0].is_some_and(|duration| duration < 200),
        "environment waterfall time is not tool body duration: {durations:?}"
    );
    owner.dispose().await.unwrap();
    f.fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn delegated_body_execution_state_is_returned() {
    let f = Fixture::new(1).await;
    let delegate = Arc::new(|_: Arc<ToolExecutionInput>| {
        Ok(ToolDelegateRoute::Handled(Box::pin(async {
            Ok(raw_text("delegated"))
        })))
    });
    let extension = f
        .context
        .plugin(
            ToolExecutionExtensionPlugin,
            ToolExecutionExtensionConfig {
                scope: f.authority.root_scope(),
                priority: 0,
                around: None,
                delegate: Some(delegate),
            },
        )
        .await
        .unwrap();
    f.register(tool("after.delegate", echo()));
    let result = f
        .invoke(call("after.delegate", json!({})), f.call_context())
        .await;
    assert!(matches!(
        result.outcome(),
        Ok(ToolOutcome::Completed(output)) if output.content == "delegated"
    ));
    assert_eq!(result.execution(), ToolExecutionState::Returned);
    extension.dispose().await.unwrap();
    f.fiber.dispose().await.unwrap();
}
#[tokio::test]
async fn unregister_orders_admission_and_old_or_forged_receipts_do_not_remove_replacements() {
    let f = Fixture::new(1).await;
    let id = ToolPolicyId::new();
    f.register(tool("after.control", echo()).with_required_after(vec![id.clone()]));
    let (old, old_receipt) = mount(&f, id.clone(), text("old")).await;
    assert!(f.service.unregister_after(&old_receipt).unwrap());
    let missing = f
        .invoke(call("after.control", json!({})), f.call_context())
        .await;
    assert!(matches!(
        missing.outcome(),
        Err(ToolRuntimeError::Unavailable)
    ));
    assert_eq!(missing.execution(), ToolExecutionState::NotStarted);
    assert!(old.dispose().await.unwrap().cleanup_failures.is_empty());
    let (new, new_receipt) = mount(&f, id.clone(), text("new")).await;
    assert!(new_receipt.generation() > old_receipt.generation());
    assert!(!f.service.unregister_after(&old_receipt).unwrap());
    assert!(
        !f.service
            .unregister_after(&ToolAfterRegistration::new(
                id,
                f.authority.root_scope(),
                new_receipt.generation()
            ))
            .unwrap()
    );
    let result = f
        .invoke(call("after.control", json!({})), f.call_context())
        .await;
    assert!(matches!(result.outcome(),Ok(ToolOutcome::Completed(r)) if r.content=="new"));
    assert!(new.dispose().await.unwrap().cleanup_failures.is_empty());
    f.fiber.dispose().await.unwrap();
}
#[tokio::test]
async fn unregister_after_admission_keeps_the_exact_old_live_producer() {
    let f = Fixture::new(1).await;
    let id = ToolPolicyId::new();
    let entered = Arc::new(Semaphore::new(0));
    let release = Arc::new(Semaphore::new(0));
    let (e, r) = (entered.clone(), release.clone());
    f.register(
        tool(
            "after.lease",
            Arc::new(move |_| {
                let (e, r) = (e.clone(), r.clone());
                Box::pin(async move {
                    e.add_permits(1);
                    r.acquire().await.unwrap().forget();
                    Ok(raw_text("raw"))
                })
            }),
        )
        .with_required_after(vec![id.clone()]),
    );
    let (_old, registration) = mount(&f, id.clone(), text("old")).await;
    let prepared = f
        .ready(call("after.lease", json!({})), f.call_context())
        .await;
    let runtime = f.service.clone();
    let waiting = tokio::spawn(async move { runtime.invoke(prepared).await.unwrap() });
    entered.acquire().await.unwrap().forget();
    assert!(f.service.unregister_after(&registration).unwrap());
    let (new, _) = mount(&f, id, text("new")).await;
    release.add_permits(1);
    let result = waiting.await.unwrap();
    slots(&f.host, 0).await;
    assert!(matches!(result.outcome(),Ok(ToolOutcome::Completed(r)) if r.content=="old"));
    assert!(new.dispose().await.unwrap().cleanup_failures.is_empty());
    f.fiber.dispose().await.unwrap();
}
struct DropMark(Arc<AtomicUsize>);
impl Drop for DropMark {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}
#[tokio::test]
async fn wait_drop_and_runtime_remount_keep_actual_after_owner_and_old_service_can_observe_drain() {
    let mut config = limits(1);
    config.governance_timeout = Some(Duration::from_secs(5));
    let f = Fixture::with_limits(config).await;
    let id = ToolPolicyId::new();
    let entered = Arc::new(Semaphore::new(0));
    let release = Arc::new(Semaphore::new(0));
    let dropped = Arc::new(AtomicUsize::new(0));
    let (e, r, d) = (entered.clone(), release.clone(), dropped.clone());
    let handler_calls = Arc::new(AtomicUsize::new(0));
    let invocation = handler_calls.clone();
    let (owner, _receipt) = mount(
        &f,
        id.clone(),
        Arc::new(move |_, _| {
            let (e, r, d) = (e.clone(), r.clone(), d.clone());
            let first = invocation.fetch_add(1, Ordering::SeqCst) == 0;
            Box::pin(async move {
                let _drop = DropMark(d);
                if first {
                    e.add_permits(1);
                    r.acquire().await.unwrap().forget();
                }
                Ok(ToolOutputDraft::new(ToolResult::text("late")))
            })
        }),
    )
    .await;
    f.register(tool("after.retire", echo()).with_required_after(vec![id]));
    let prepared = f
        .ready(call("after.retire", json!({})), f.call_context())
        .await;
    let runtime = f.service.clone();
    let waiting = tokio::spawn(async move { runtime.invoke(prepared).await });
    entered.acquire().await.unwrap().forget();
    waiting.abort();
    assert!(waiting.await.unwrap_err().is_cancelled());
    assert_eq!(f.host.active_execution_tasks(), 1);
    let mut retiring = {
        let fiber = f.fiber.clone();
        tokio::spawn(async move { fiber.dispose().await })
    };
    let still_waiting = tokio::select! {
        biased;
        _ = &mut retiring => false,
        () = tokio::time::sleep(Duration::from_millis(100)) => true,
    };
    assert!(
        still_waiting,
        "retirement must wait for the actual governance effect"
    );
    assert_eq!(f.host.active_calls(), 1);
    assert_eq!(dropped.load(Ordering::SeqCst), 0);
    let next = f
        .context
        .plugin(crate::ToolRuntimeProviderPlugin, f.host.clone())
        .await
        .unwrap();
    let service = f
        .context
        .reflect()
        .get::<ToolRuntimeService>(ServiceVisibility::Published)
        .ok()
        .flatten()
        .unwrap();
    service
        .register(&f.authority.root_scope(), tool("fresh", echo()), options())
        .unwrap();
    // Capacity no longer refuses a fresh call; the drain itself is what keeps
    // the retiring host busy, and the effect is still owned below.
    assert_eq!(f.host.active_execution_tasks(), 1);
    release.add_permits(1);
    let _report = retiring.await.unwrap().unwrap();
    slots(&f.host, 0).await;
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
    assert_eq!(f.host.active_execution_tasks(), 0);
    let ToolPreparation::Ready(prepared) = service
        .prepare(call("fresh", json!({})), f.call_context())
        .await
        .unwrap()
    else {
        panic!("fresh call did not recover")
    };
    assert!(service.invoke(prepared).await.unwrap().outcome().is_ok());
    slots(&f.host, 0).await;
    assert_eq!(handler_calls.load(Ordering::SeqCst), 2);
    let _ = owner.dispose().await.unwrap();
    assert!(next.dispose().await.unwrap().cleanup_failures.is_empty());
}

#[tokio::test]
async fn after_policies_compose_downstream_first_and_outermost_last() {
    let f = Fixture::new(1).await;
    f.register(tool("after.compose", echo()).with_required_after(vec![]));
    let (outer, _) = mount(&f, ToolPolicyId::new(), append("-outer")).await;
    let (inner, _) = mount(&f, ToolPolicyId::new(), append("-inner")).await;
    let result = f
        .invoke(call("after.compose", json!({})), f.call_context())
        .await;
    let outcome = result.outcome();
    assert!(
        matches!(&outcome, Ok(ToolOutcome::Completed(r)) if r.content=="{}-inner-outer"),
        "unexpected outcome: {outcome:?}"
    );
    inner.dispose().await.unwrap();
    outer.dispose().await.unwrap();
    f.fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn after_policy_pass_through_keeps_the_downstream_value() {
    let f = Fixture::new(1).await;
    f.register(tool("after.pass", echo()).with_required_after(vec![]));
    let (passthrough, _) = mount(
        &f,
        ToolPolicyId::new(),
        Arc::new(|_, downstream| Box::pin(async move { Ok(downstream) })),
    )
    .await;
    let (inner, _) = mount(&f, ToolPolicyId::new(), text("inner")).await;
    let result = f
        .invoke(call("after.pass", json!({})), f.call_context())
        .await;
    assert!(matches!(result.outcome(),Ok(ToolOutcome::Completed(r)) if r.content=="inner"));
    passthrough.dispose().await.unwrap();
    inner.dispose().await.unwrap();
    f.fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn optional_failure_reverts_every_rewrite_when_other_policies_are_required() {
    let f = Fixture::new(1).await;
    let required = ToolPolicyId::new();
    f.register(tool("after.revert", echo()).with_required_after(vec![required.clone()]));
    let (inner, _) = mount(&f, required, append("-inner")).await;
    let (_outer, _) = mount(
        &f,
        policy_id(),
        Arc::new(|_, _| {
            Box::pin(async { Err::<ToolOutputDraft, _>(ToolRuntimeError::Unavailable) })
        }),
    )
    .await;
    let result = f
        .invoke(call("after.revert", json!({})), f.call_context())
        .await;
    assert!(
        matches!(result.outcome(), Ok(ToolOutcome::Completed(r)) if r.content == "{}"),
        "an optional failure must revert to the original result"
    );
    inner.dispose().await.unwrap();
    f.fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn required_failure_fails_the_call_even_when_other_policies_succeed() {
    let f = Fixture::new(1).await;
    let required = ToolPolicyId::new();
    f.register(tool("after.required-fail", echo()).with_required_after(vec![required.clone()]));
    let (_outer, _) = mount(&f, policy_id(), append("-outer")).await;
    let (failing, _) = mount(
        &f,
        required,
        Arc::new(|_, _| {
            Box::pin(async { Err::<ToolOutputDraft, _>(ToolRuntimeError::Unavailable) })
        }),
    )
    .await;
    let result = f
        .invoke(call("after.required-fail", json!({})), f.call_context())
        .await;
    assert!(
        matches!(result.outcome(), Err(ToolRuntimeError::Execution { .. })),
        "a required policy failure must fail the call: {:?}",
        result.outcome()
    );
    failing.dispose().await.unwrap();
    f.fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn optional_after_policy_failure_falls_back_to_the_original_result() {
    let f = Fixture::new(1).await;
    f.register(tool("after.optional", echo()).with_required_after(vec![]));
    let (passthrough, _) = mount(&f, ToolPolicyId::new(), append("-kept")).await;
    let (failing, _) = mount(
        &f,
        policy_id(),
        Arc::new(|_, _| {
            Box::pin(async { Err::<ToolOutputDraft, _>(ToolRuntimeError::Unavailable) })
        }),
    )
    .await;
    let result = f
        .invoke(call("after.optional", json!({})), f.call_context())
        .await;
    assert!(matches!(result.outcome(),Ok(ToolOutcome::Completed(r)) if r.content=="{}"));
    failing.dispose().await.unwrap();
    passthrough.dispose().await.unwrap();
    f.fiber.dispose().await.unwrap();
}

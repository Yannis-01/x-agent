//! Exercise the production installer receipt with real SDK/Runtime ownership.
use super::*;
use tool_execution_contracts::*;

use crate::runtime_unit_support as support;
use cordis_plugin_sdk::ServiceVisibility;
use cordis_plugin_sdk::sdk::PropertyContextExt;
use serde_json::json;
use std::{
    num::NonZeroUsize,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};
use support::*;
use tokio::sync::Semaphore;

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
                    middleware: vec![],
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
    Arc::new(move |_| Box::pin(async move { Ok(ToolOutputDraft::new(ToolResult::text(value))) }))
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
    config.max_execution_tasks = NonZeroUsize::new(1).unwrap();
    config.governance_timeout = Duration::from_secs(5);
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
        Arc::new(move |_| {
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
    let before = service
        .prepare(call("fresh", json!({})), f.call_context())
        .await
        .unwrap();
    assert!(
        matches!(before,ToolPreparation::Finished(r) if matches!(r.outcome(),Err(ToolRuntimeError::Unavailable))),
        "fresh call must stay refused while the old effect holds the only slot"
    );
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

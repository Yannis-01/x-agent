use cordis_rs::{self as core, sdk::FunctionPlugin};
use std::{
    convert::Infallible,
    io,
    sync::{
        Arc, Barrier, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::Notify;
struct Gate;
impl core::Service for Gate {
    const NAME: &'static str = "fiber-effect-gate";
}
async fn provider(runtime: &core::Runtime) -> core::FiberHandle {
    let p = FunctionPlugin::new(
        "source",
        |ctx: core::PluginRunContext, _: Arc<()>| async move {
            ctx.provide(Arc::new(Gate)).unwrap();
            Ok::<_, Infallible>(())
        },
    );
    let fiber = runtime
        .context()
        .spawn(core::PreparedPlugin::prepare(p, ()).unwrap())
        .await
        .unwrap();
    fiber.settle().await.unwrap();
    fiber
}
async fn consumer(
    runtime: &core::Runtime,
) -> (core::FiberHandle, Arc<Mutex<Vec<core::PluginRunContext>>>) {
    let scopes = Arc::new(Mutex::new(vec![]));
    let captured = scopes.clone();
    let p = FunctionPlugin::new(
        "consumer",
        move |ctx: core::PluginRunContext, _: Arc<()>| {
            let captured = captured.clone();
            async move {
                captured.lock().unwrap().push(ctx);
                Ok::<_, Infallible>(())
            }
        },
    )
    .inject(core::InjectSpec::none().require::<Gate>());
    let fiber = runtime
        .context()
        .spawn(core::PreparedPlugin::prepare(p, ()).unwrap())
        .await
        .unwrap();
    fiber.settle().await.unwrap();
    (fiber, scopes)
}
async fn reapplied(fiber: &core::FiberHandle, scopes: &Arc<Mutex<Vec<core::PluginRunContext>>>) {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if scopes.lock().unwrap().len() > 1 {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        fiber.settle().await.unwrap().state,
        core::FiberState::Active
    );
}
#[tokio::test]
async fn pending_effects_and_nested_groups_survive_reapply_until_next_unload() {
    let runtime = core::Runtime::new(tokio::runtime::Handle::current());
    let source = provider(&runtime).await;
    let (fiber, contexts) = consumer(&runtime).await;
    let old = contexts.lock().unwrap()[0].clone();
    let scope = old.effect_scope();
    source.dispose().await.unwrap();
    assert_eq!(
        fiber.settle().await.unwrap().state,
        core::FiberState::Pending
    );
    let trace = Arc::new(Mutex::new(vec![]));
    let group = scope.new_resource_group("pending-outer").unwrap();
    let nested = group.new_child_group("pending-inner").unwrap();
    for label in ["a", "b"] {
        let trace = trace.clone();
        nested
            .defer(label, move || async move {
                trace.lock().unwrap().push(label);
                Ok::<_, Infallible>(())
            })
            .unwrap();
    }
    let t = trace.clone();
    let closing_scope = scope.clone();
    scope
        .defer("tail", move || async move {
            assert!(
                closing_scope
                    .defer("reentrant-registration", || async {
                        Ok::<_, Infallible>(())
                    })
                    .is_err()
            );
            assert!(closing_scope.new_resource_group("reentrant-group").is_err());
            t.lock().unwrap().push("tail");
            Ok::<_, Infallible>(())
        })
        .unwrap();
    let meta = scope.get_effects();
    assert_eq!(meta[0].label.as_ref(), "pending-outer");
    assert_eq!(meta[0].children[0].label.as_ref(), "pending-inner");
    assert_eq!(fiber.get_effects().len(), 2);
    assert!(
        old.defer("old", || async { Ok::<_, Infallible>(()) })
            .is_err()
    );
    assert!(old.provide(Arc::new(Gate)).is_err());
    assert!(old.spawn_task(async {}).is_err());
    let again = provider(&runtime).await;
    reapplied(&fiber, &contexts).await;
    assert!(trace.lock().unwrap().is_empty());
    assert!(
        scope
            .defer("after-reapply", || async { Ok::<_, Infallible>(()) })
            .is_ok()
    );
    again.dispose().await.unwrap();
    assert_eq!(
        fiber.settle().await.unwrap().state,
        core::FiberState::Pending
    );
    assert_eq!(*trace.lock().unwrap(), vec!["tail", "b", "a"]);
    assert!(scope.get_effects().is_empty());
    assert!(
        nested
            .defer("closed-child", || async { Ok::<_, Infallible>(()) })
            .is_err()
    );
    let count = Arc::new(AtomicUsize::new(0));
    let c = count.clone();
    scope
        .defer("pending-final", move || async move {
            c.fetch_add(1, Ordering::SeqCst);
            Ok::<_, Infallible>(())
        })
        .unwrap();
    assert_eq!(fiber.dispose().await.unwrap().cleanup_failures.len(), 0);
    assert_eq!(count.load(Ordering::SeqCst), 1);
    assert!(
        scope
            .defer("disposed", || async { Ok::<_, Infallible>(()) })
            .is_err()
    );
    assert!(scope.new_resource_group("disposed").is_err());
}
#[tokio::test]
async fn explicit_group_disposal_is_idempotent_and_terminal_reports_include_stable_failures() {
    let runtime = core::Runtime::new(tokio::runtime::Handle::current());
    let source = provider(&runtime).await;
    let (fiber, _) = consumer(&runtime).await;
    let scope = fiber.effect_scope();
    let count = Arc::new(AtomicUsize::new(0));
    let group = scope.new_resource_group("explicit").unwrap();
    let c = count.clone();
    group
        .defer("once", move || async move {
            c.fetch_add(1, Ordering::SeqCst);
            Ok::<_, Infallible>(())
        })
        .unwrap();
    group.close().await.unwrap();
    group.close().await.unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 1);
    scope
        .defer("stable-failure", || async {
            Err::<(), _>(io::Error::other("stable failure"))
        })
        .unwrap();
    let nested = scope.new_resource_group("stable-panic-group").unwrap();
    nested
        .defer("panic", || async {
            panic!("fixture panic");
            #[allow(unreachable_code)]
            Ok::<_, Infallible>(())
        })
        .unwrap();
    let report = fiber.dispose().await.unwrap();
    assert_eq!(report.cleanup_failures.len(), 2);
    assert!(
        report
            .cleanup_failures
            .iter()
            .any(|f| f.label() == "stable-failure")
    );
    assert!(
        report
            .cleanup_failures
            .iter()
            .any(|f| f.label() == "stable-panic-group")
    );
    assert_eq!(count.load(Ordering::SeqCst), 1);
    source.dispose().await.unwrap();
}
#[tokio::test]
async fn registration_racing_stop_runs_every_accepted_cleanup_once() {
    let runtime = core::Runtime::new(tokio::runtime::Handle::current());
    let source = provider(&runtime).await;
    let (fiber, _) = consumer(&runtime).await;
    let scope = fiber.effect_scope();
    let count = Arc::new(AtomicUsize::new(0));
    let barrier = Arc::new(Barrier::new(9));
    let accepted = std::thread::scope(|threads| {
        let mut joins = vec![];
        for _ in 0..8 {
            let scope = scope.clone();
            let count = count.clone();
            let barrier = barrier.clone();
            joins.push(threads.spawn(move || {
                barrier.wait();
                let mut accepted = 0;
                for _ in 0..50 {
                    let c = count.clone();
                    if scope
                        .defer("race", move || async move {
                            c.fetch_add(1, Ordering::SeqCst);
                            Ok::<_, Infallible>(())
                        })
                        .is_ok()
                    {
                        accepted += 1;
                    }
                }
                accepted
            }));
        }
        barrier.wait();
        fiber.request_dispose();
        joins.into_iter().map(|t| t.join().unwrap()).sum::<usize>()
    });
    fiber.dispose().await.unwrap();
    assert_eq!(count.load(Ordering::SeqCst), accepted);
    assert!(
        scope
            .defer("late", || async { Ok::<_, Infallible>(()) })
            .is_err()
    );
    source.dispose().await.unwrap();
}
#[tokio::test]
async fn explicit_close_and_owner_close_join_async_cleanup_even_if_a_waiter_is_cancelled() {
    let runtime = core::Runtime::new(tokio::runtime::Handle::current());
    let source = provider(&runtime).await;
    let (fiber, _) = consumer(&runtime).await;
    let scope = fiber.effect_scope();
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let (start, finish) = (entered.clone(), release.clone());
    let count = Arc::new(AtomicUsize::new(0));
    let c = count.clone();
    let effect = scope
        .defer("async", move || async move {
            start.notify_one();
            finish.notified().await;
            c.fetch_add(1, Ordering::SeqCst);
            Ok::<_, Infallible>(())
        })
        .unwrap();
    let held = effect.clone();
    let waiter = tokio::spawn(async move { held.dispose().await });
    entered.notified().await;
    waiter.abort();
    fiber.request_dispose();
    let closed = fiber.clone();
    let disposal = tokio::spawn(async move { closed.dispose().await });
    tokio::task::yield_now().await;
    assert!(!disposal.is_finished());
    assert!(
        scope
            .defer("closing", || async { Ok::<_, Infallible>(()) })
            .is_err()
    );
    release.notify_one();
    disposal.await.unwrap().unwrap();
    effect.dispose().await.unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 1);
    source.dispose().await.unwrap();
}
#[tokio::test]
async fn liveness_is_revoked_before_blocked_root_or_group_cleanup_completes() {
    let runtime = core::Runtime::new(tokio::runtime::Handle::current());
    let source = provider(&runtime).await;
    let (fiber, _) = consumer(&runtime).await;
    let scope = fiber.effect_scope();
    let group = scope.new_resource_group("nested").unwrap();
    let leaf = group
        .defer("leaf", || async { Ok::<_, Infallible>(()) })
        .unwrap();
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let (start, finish) = (entered.clone(), release.clone());
    let blocker = scope
        .defer("block-before-group", move || async move {
            start.notify_one();
            finish.notified().await;
            Ok::<_, Infallible>(())
        })
        .unwrap();
    assert!(leaf.is_active());
    assert!(blocker.is_active());
    fiber.request_dispose();
    assert!(!leaf.is_active());
    assert!(!leaf.is_disposed());
    assert!(!blocker.is_active());
    entered.notified().await;
    assert!(!leaf.is_disposed());
    release.notify_one();
    fiber.dispose().await.unwrap();
    assert!(leaf.is_disposed());
    let (fiber, _) = consumer(&runtime).await;
    let scope = fiber.effect_scope();
    let group = scope.new_resource_group("explicit-group").unwrap();
    let leaf = group
        .defer("leaf", || async { Ok::<_, Infallible>(()) })
        .unwrap();
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let (start, finish) = (entered.clone(), release.clone());
    group
        .defer("group-blocker", move || async move {
            start.notify_one();
            finish.notified().await;
            Ok::<_, Infallible>(())
        })
        .unwrap();
    group.request_close();
    assert!(!leaf.is_active());
    assert!(!leaf.is_disposed());
    entered.notified().await;
    release.notify_one();
    group.close().await.unwrap();
    assert!(leaf.is_disposed());
    fiber.dispose().await.unwrap();
    source.dispose().await.unwrap();
}

struct Bomb(bool);
impl Drop for Bomb {
    fn drop(&mut self) {
        assert!(!self.0, "driver drop fixture");
    }
}
struct DriverDrop(Arc<Notify>);
impl core::Plugin for DriverDrop {
    type Config = bool;
    type Input = Bomb;
    type PrepareError = Infallible;
    type ApplyError = Infallible;
    fn name(&self) -> &str {
        "stable-driver-drop"
    }
    fn prepare(&self, v: bool) -> Result<Bomb, Infallible> {
        Ok(Bomb(v))
    }
    fn inject(&self, _: &Bomb) -> core::InjectSpec {
        core::InjectSpec::none()
    }
    async fn apply(&self, ctx: core::PluginRunContext, _: &Bomb) -> Result<(), Infallible> {
        let cleaned = self.0.clone();
        ctx.effect_scope()
            .defer("stable-drop", move || async move {
                cleaned.notify_one();
                Ok::<_, Infallible>(())
            })
            .unwrap();
        Ok(())
    }
}
#[tokio::test]
async fn driver_drop_hands_stable_effect_cleanup_to_the_executor() {
    let runtime = core::Runtime::new(tokio::runtime::Handle::current());
    let cleaned = Arc::new(Notify::new());
    let fiber = runtime
        .context()
        .spawn(core::PreparedPlugin::prepare(DriverDrop(cleaned.clone()), true).unwrap())
        .await
        .unwrap();
    let scope = fiber.effect_scope();
    let change = fiber.prepare_update::<DriverDrop>(false).unwrap();
    assert!(matches!(
        fiber.update_prepared(change).await,
        Err(core::UpdateError::OutcomeUnknown(
            core::LifecycleError::DriverStopped
        ))
    ));
    tokio::time::timeout(Duration::from_secs(3), cleaned.notified())
        .await
        .unwrap();
    assert!(
        scope
            .defer("after-driver-drop", || async { Ok::<_, Infallible>(()) })
            .is_err()
    );
    assert!(runtime.snapshot().fibers.is_empty());
}

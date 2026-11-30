use cordis_rs::{
    CleanupOwnershipError, Context, Event, EventRouting, FiberHandle, FiberState, InjectSpec,
    Listener, ListenerOptions, OwnedPlugin, PluginRunContext, PreparedPlugin, Runtime, Service,
    sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::Notify;
struct Backend;
impl Service for Backend {
    const NAME: &'static str = "plugin-ownership.backend";
}
struct Ping;
impl Event for Ping {
    const NAME: &'static str = "plugin-ownership.ping";
    type Args = ();
    type Output = ();
}
async fn scope(context: Context) -> (FiberHandle, PluginRunContext) {
    let saved = Arc::new(Mutex::new(None));
    let output = saved.clone();
    let owner = context
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("scope", move |scope: PluginRunContext, _: Arc<()>| {
                    *output.lock().unwrap() = Some(scope);
                    async { Ok::<_, Infallible>(()) }
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let scope = saved.lock().unwrap().take().unwrap();
    (owner, scope)
}
fn empty() -> PreparedPlugin<FunctionPlugin<()>> {
    PreparedPlugin::prepare(
        FunctionPlugin::new("child", |_: PluginRunContext, _: Arc<()>| async {
            Ok::<_, Infallible>(())
        }),
        (),
    )
    .unwrap()
}
async fn disposed(child: &FiberHandle) {
    tokio::time::timeout(Duration::from_secs(2), async {
        while child.state().state != FiberState::Disposed {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn transferring_a_running_child_preserves_services_listeners_tasks_and_its_definition_context()
 {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (origin, source) = scope(root.clone()).await;
    let (destination, target) = scope(root.clone()).await;
    let cleaned = Arc::new(AtomicBool::new(false));
    let count = Arc::new(AtomicUsize::new(0));
    let task = Arc::new(Mutex::new(None));
    let (flag, observed, exported) = (cleaned.clone(), count.clone(), task.clone());
    let child = source
        .extend(String::from("defined-at-origin"))
        .mount_transferable(
            PreparedPlugin::prepare(
                FunctionPlugin::new("backend", move |scope: PluginRunContext, _: Arc<()>| {
                    let (flag, observed, exported) =
                        (flag.clone(), observed.clone(), exported.clone());
                    async move {
                        scope.provide(Arc::new(Backend)).unwrap();
                        scope
                            .on::<Ping>(
                                Listener::observer_sync(move |_, ()| {
                                    observed.fetch_add(1, Ordering::SeqCst);
                                    Ok(())
                                })
                                .options(ListenerOptions::global()),
                            )
                            .unwrap();
                        let task = scope.spawn_task(std::future::pending::<()>()).unwrap();
                        *exported.lock().unwrap() = Some(task);
                        scope
                            .defer("child cleanup", move || async move {
                                flag.store(true, Ordering::SeqCst);
                                Ok::<_, Infallible>(())
                            })
                            .unwrap();
                        Ok::<_, Infallible>(())
                    }
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let generation = child.child().state().generation_id;
    let id = child.child().id();
    let reference = root.get::<Backend>().unwrap();
    root.notify_serial::<Ping>(EventRouting::Broadcast, ())
        .await
        .unwrap();
    let child = target
        .extend(String::from("destination"))
        .adopt_plugin(child.detach().unwrap())
        .unwrap();
    origin.dispose().await.unwrap();
    assert_eq!(child.child().id(), id);
    assert_eq!(child.child().state().generation_id, generation);
    assert_eq!(
        *child.child().context().extension::<String>().unwrap(),
        "defined-at-origin"
    );
    assert!(!cleaned.load(Ordering::SeqCst));
    assert!(!task.lock().unwrap().as_ref().unwrap().is_finished());
    reference.call(|_, _| ()).unwrap();
    root.notify_serial::<Ping>(EventRouting::Broadcast, ())
        .await
        .unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 2);
    destination.dispose().await.unwrap();
    assert!(cleaned.load(Ordering::SeqCst));
    assert!(reference.call(|_, _| ()).is_err());
    assert!(task.lock().unwrap().as_ref().unwrap().is_finished());
    assert_eq!(child.child().state().state, FiberState::Disposed);
}

#[tokio::test]
async fn dropping_a_detached_plugin_requests_cleanup_but_dropping_an_owned_handle_does_not() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (owner, target) = scope(runtime.context()).await;
    let owned = target.mount_transferable(empty()).await.unwrap();
    let child = owned.child().clone();
    drop(owned);
    assert_eq!(child.state().state, FiberState::Active);
    child.dispose().await.unwrap();
    let owned = target.mount_transferable(empty()).await.unwrap();
    let child = owned.child().clone();
    drop(owned.detach().unwrap());
    disposed(&child).await;
    owner.dispose().await.unwrap();
}

#[tokio::test]
async fn failed_adoption_returns_the_running_plugin_for_retry() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (origin, source) = scope(root.clone()).await;
    let (closed, stale) = scope(root.clone()).await;
    let (destination, target) = scope(root).await;
    closed.dispose().await.unwrap();
    let foreign = Runtime::new(tokio::runtime::Handle::current());
    let (foreign_owner, foreign_scope) = scope(foreign.context()).await;
    let detached = source
        .mount_transferable(empty())
        .await
        .unwrap()
        .detach()
        .unwrap();
    let error = foreign_scope.adopt_plugin(detached).unwrap_err();
    assert_eq!(error.reason, CleanupOwnershipError::WrongRuntime);
    let error = stale.adopt_plugin(error.plugin).unwrap_err();
    assert_eq!(error.reason, CleanupOwnershipError::Closing);
    assert_eq!(error.plugin.child().state().state, FiberState::Active);
    let adopted = target.adopt_plugin(error.plugin).unwrap();
    origin.dispose().await.unwrap();
    assert_eq!(adopted.child().state().state, FiberState::Active);
    destination.dispose().await.unwrap();
    foreign_owner.dispose().await.unwrap();
}

#[tokio::test]
async fn self_ownership_and_adoption_by_a_descendant_are_rejected_even_for_ordinary_mounts() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (origin, source) = scope(root.clone()).await;
    let (destination, target) = scope(root).await;
    let saved = Arc::new(Mutex::new(None));
    let output = saved.clone();
    let owned = source
        .mount_transferable(
            PreparedPlugin::prepare(
                FunctionPlugin::new("ancestor", move |scope: PluginRunContext, _: Arc<()>| {
                    *output.lock().unwrap() = Some(scope);
                    async { Ok::<_, Infallible>(()) }
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let with_child_event_scope = saved.lock().unwrap().take().unwrap();
    let (saved, output) = {
        let x = Arc::new(Mutex::new(None));
        (x.clone(), x)
    };
    with_child_event_scope
        .mount(
            PreparedPlugin::prepare(
                FunctionPlugin::new("descendant", move |scope: PluginRunContext, _: Arc<()>| {
                    *output.lock().unwrap() = Some(scope);
                    async { Ok::<_, Infallible>(()) }
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let descendant = saved.lock().unwrap().take().unwrap();
    let error = with_child_event_scope
        .adopt_plugin(owned.detach().unwrap())
        .unwrap_err();
    assert_eq!(error.reason, CleanupOwnershipError::OwnershipCycle);
    let error = descendant.adopt_plugin(error.plugin).unwrap_err();
    assert_eq!(error.reason, CleanupOwnershipError::OwnershipCycle);
    let _ = target.adopt_plugin(error.plugin).unwrap();
    origin.dispose().await.unwrap();
    destination.dispose().await.unwrap();
}

#[tokio::test]
async fn the_new_parent_stops_its_adopted_child_before_waiting_for_a_lease_held_by_that_child() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (origin, source) = scope(root.clone()).await;
    let (destination, target) = scope(root.clone()).await;
    target.provide(Arc::new(Backend)).unwrap();
    let lease = Arc::new(Mutex::new(Some(root.lease::<Backend>().unwrap())));
    let child = source
        .mount_transferable(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "lease-holder",
                    move |scope: PluginRunContext, _: Arc<()>| {
                        let lease = lease.lock().unwrap().take().unwrap();
                        async move {
                            scope
                                .defer("held lease", move || async move {
                                    drop(lease);
                                    Ok::<_, Infallible>(())
                                })
                                .unwrap();
                            Ok::<_, Infallible>(())
                        }
                    },
                )
                .inject(InjectSpec::none()),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let child = target.adopt_plugin(child.detach().unwrap()).unwrap();
    origin.dispose().await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), destination.dispose())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(child.child().state().state, FiberState::Disposed);
}

#[tokio::test]
async fn repeated_moves_keep_one_cleanup_and_remove_old_parent_barriers() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (first, a) = scope(root.clone()).await;
    let (second, b) = scope(root).await;
    let mut owned: OwnedPlugin = a.mount_transferable(empty()).await.unwrap();
    for index in 0..1000 {
        owned = (if index % 2 == 0 { &b } else { &a })
            .adopt_plugin(owned.detach().unwrap())
            .unwrap();
    }
    assert_eq!(
        a.get_effects()
            .iter()
            .filter(|effect| effect.label.as_ref() == "child plugin")
            .count(),
        1
    );
    assert_eq!(
        b.get_effects()
            .iter()
            .filter(|effect| effect.label.as_ref() == "child plugin")
            .count(),
        0
    );
    second.dispose().await.unwrap();
    assert_eq!(owned.child().state().state, FiberState::Active);
    first.dispose().await.unwrap();
}

#[tokio::test]
async fn already_started_cleanup_cannot_be_transferred() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (owner, target) = scope(runtime.context()).await;
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let (start, gate) = (entered.clone(), release.clone());
    let owned = target
        .mount_transferable(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "blocked-cleanup",
                    move |scope: PluginRunContext, _: Arc<()>| {
                        let (start, gate) = (start.clone(), gate.clone());
                        async move {
                            scope
                                .defer("wait", move || async move {
                                    start.notify_one();
                                    gate.notified().await;
                                    Ok::<_, Infallible>(())
                                })
                                .unwrap();
                            Ok::<_, Infallible>(())
                        }
                    },
                ),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let mut cleanup = Box::pin(owned.dispose());
    tokio::select! { _ = entered.notified() => {}, _ = &mut cleanup => panic!("cleanup must block") }
    drop(cleanup);
    let error = owned.detach().unwrap_err();
    assert_eq!(error.reason, CleanupOwnershipError::Disposing);
    release.notify_one();
    error.plugin.dispose().await.unwrap();
    owner.dispose().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_adoption_and_parent_shutdown_never_strands_a_child() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    for _ in 0..32 {
        let (origin, source) = scope(runtime.context()).await;
        let (destination, target) = scope(runtime.context()).await;
        let detached = source
            .mount_transferable(empty())
            .await
            .unwrap()
            .detach()
            .unwrap();
        let child = detached.child().clone();
        let adopt = tokio::spawn(async move { target.adopt_plugin(detached) });
        let stop = tokio::spawn(async move { destination.dispose().await });
        match adopt.await.unwrap() {
            Ok(owned) => {
                drop(owned);
            }
            Err(error) => {
                error.plugin.dispose().await.unwrap();
            }
        }
        tokio::time::timeout(Duration::from_secs(2), stop)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        disposed(&child).await;
        origin.dispose().await.unwrap();
    }
    assert!(runtime.context().registry().is_empty());
}

#[derive(Debug)]
struct Hostile;
impl std::fmt::Display for Hostile {
    fn fmt(&self, _: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        panic!("framework must not format a plugin cleanup error")
    }
}
impl std::error::Error for Hostile {}
#[tokio::test]
async fn cleanup_failures_belong_to_the_new_parent_and_do_not_format_the_plugin_error() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (origin, source) = scope(runtime.context()).await;
    let (destination, target) = scope(runtime.context()).await;
    let child = source
        .mount_transferable(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "cleanup-fails",
                    |scope: PluginRunContext, _: Arc<()>| async move {
                        scope
                            .defer("fails", || async { Err::<(), _>(Hostile) })
                            .unwrap();
                        Ok::<_, Infallible>(())
                    },
                ),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let child = target.adopt_plugin(child.detach().unwrap()).unwrap();
    assert!(origin.dispose().await.unwrap().cleanup_failures.is_empty());
    assert_eq!(
        destination.dispose().await.unwrap().cleanup_failures.len(),
        1
    );
    assert_eq!(
        child
            .child()
            .dispose_report()
            .unwrap()
            .cleanup_failures
            .len(),
        1
    );
}

#[tokio::test]
async fn replacing_a_transferred_child_keeps_its_current_owner_and_original_definition_context() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (first, a) = scope(runtime.context()).await;
    let (second, b) = scope(runtime.context()).await;
    let child = a.mount_transferable(empty()).await.unwrap();
    let transferred = b.adopt_plugin(child.detach().unwrap()).unwrap();
    let replacement = tokio::time::timeout(
        Duration::from_secs(3),
        transferred.child().replace_instance(empty()),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(replacement.state().state, FiberState::Active);
    first.dispose().await.unwrap();
    assert_eq!(replacement.state().state, FiberState::Active);
    second.dispose().await.unwrap();
    assert_eq!(replacement.state().state, FiberState::Disposed);
}

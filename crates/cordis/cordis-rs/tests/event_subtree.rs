use cordis_rs::{
    Context, DispatchError, Event, EventRouting, FiberHandle, Listener, ListenerOptions,
    PluginRunContext, PreparedPlugin, Runtime, sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
struct Signal;
impl Event for Signal {
    const NAME: &'static str = "subtree.signal";
    type Args = ();
    type Output = ();
}
async fn owner(context: Context) -> (FiberHandle, PluginRunContext) {
    let shared = Arc::new(Mutex::new(None));
    let output = shared.clone();
    let fiber = context
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "subtree-owner",
                    move |scope: PluginRunContext, _: Arc<()>| {
                        *output.lock().unwrap() = Some(scope);
                        async { Ok::<_, Infallible>(()) }
                    },
                ),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let scope = shared.lock().unwrap().take().unwrap();
    (fiber, scope)
}

#[tokio::test]
async fn subtree_and_ancestor_routing_are_distinct_and_keep_global_listeners() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (fiber, scope) = owner(root.clone()).await;
    let branch = root.with_child_event_scope();
    let leaf = branch.with_child_event_scope();
    let sibling = root.with_child_event_scope();
    let seen = Arc::new(Mutex::new(Vec::new()));
    for (label, context) in [
        ("root", root.clone()),
        ("branch", branch.clone()),
        ("leaf", leaf.clone()),
        ("sibling", sibling),
    ] {
        let seen = seen.clone();
        scope
            .with_event_scope(context.event_scope().clone())
            .unwrap()
            .on::<Signal>(
                Listener::observer_sync(move |_, ()| {
                    seen.lock().unwrap().push(label);
                    Ok(())
                })
                .options(ListenerOptions::scoped()),
            )
            .unwrap();
    }
    let output = seen.clone();
    scope
        .on::<Signal>(
            Listener::observer_sync(move |_, ()| {
                output.lock().unwrap().push("global");
                Ok(())
            })
            .options(ListenerOptions::global()),
        )
        .unwrap();
    root.notify_serial::<Signal>(EventRouting::Subtree(branch.event_scope().clone()), ())
        .await
        .unwrap();
    assert_eq!(*seen.lock().unwrap(), vec!["branch", "leaf", "global"]);
    seen.lock().unwrap().clear();
    root.notify_serial::<Signal>(
        EventRouting::TargetAndAncestors(leaf.event_scope().clone()),
        (),
    )
    .await
    .unwrap();
    assert_eq!(
        *seen.lock().unwrap(),
        vec!["root", "branch", "leaf", "global"]
    );
    seen.lock().unwrap().clear();
    root.notify_serial::<Signal>(EventRouting::GlobalOnly, ())
        .await
        .unwrap();
    assert_eq!(*seen.lock().unwrap(), vec!["global"]);
    seen.lock().unwrap().clear();
    root.notify_serial::<Signal>(EventRouting::Broadcast, ())
        .await
        .unwrap();
    assert_eq!(
        *seen.lock().unwrap(),
        vec!["root", "branch", "leaf", "sibling", "global"]
    );
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn a_subtree_scope_from_another_runtime_is_rejected_before_selection() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let other = Runtime::new(tokio::runtime::Handle::current());
    let foreign = other.context().event_scope().clone();
    assert!(matches!(
        runtime
            .context()
            .select::<Signal>(EventRouting::Subtree(foreign.clone())),
        Err(DispatchError::ForeignRuntime)
    ));
    assert!(matches!(
        runtime
            .context()
            .notify_serial::<Signal>(EventRouting::Subtree(foreign), ())
            .await,
        Err(DispatchError::ForeignRuntime)
    ));
}

#[tokio::test]
async fn subtree_dispatch_checks_follow_the_same_range_and_expire_with_the_owner() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (fiber, scope) = owner(root.clone()).await;
    let branch = root.with_child_event_scope();
    let leaf = branch.with_child_event_scope();
    let sibling = root.with_child_event_scope();
    let seen = Arc::new(Mutex::new(Vec::new()));
    for (label, context) in [
        ("root", root.clone()),
        ("branch", branch.clone()),
        ("leaf", leaf),
        ("sibling", sibling),
    ] {
        let seen = seen.clone();
        scope
            .with_event_scope(context.event_scope().clone())
            .unwrap()
            .on_dispatch::<Signal, _>(ListenerOptions::scoped(), move |request| {
                assert!(matches!(request.routing(), EventRouting::Subtree(_)));
                seen.lock().unwrap().push(label);
                Ok(request)
            })
            .unwrap();
    }
    let output = seen.clone();
    scope
        .on_dispatch::<Signal, _>(ListenerOptions::global(), move |request| {
            output.lock().unwrap().push("global");
            Ok(request)
        })
        .unwrap();
    let snapshot = root
        .select::<Signal>(EventRouting::Subtree(branch.event_scope().clone()))
        .unwrap();
    snapshot.clone().notify_serial(()).await.unwrap();
    assert_eq!(*seen.lock().unwrap(), vec!["branch", "leaf", "global"]);
    fiber.dispose().await.unwrap();
    seen.lock().unwrap().clear();
    snapshot.notify_serial(()).await.unwrap();
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_private_once_listener_is_consumed_only_once_by_subtree_dispatch() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let branch = root.with_child_event_scope();
    let leaf = branch.with_child_event_scope();
    let count = Arc::new(AtomicUsize::new(0));
    let output = count.clone();
    let outside = root.clone();
    let plugin = FunctionPlugin::new(
        "private-subtree",
        move |scope: PluginRunContext, _: Arc<()>| {
            let (branch, leaf, count, outside) = (
                branch.clone(),
                leaf.clone(),
                output.clone(),
                outside.clone(),
            );
            async move {
                scope
                    .with_event_scope(leaf.event_scope().clone())
                    .unwrap()
                    .on::<Signal>(
                        Listener::observer_sync(move |_, ()| {
                            count.fetch_add(1, Ordering::SeqCst);
                            Ok(())
                        })
                        .options(ListenerOptions::scoped().once()),
                    )
                    .unwrap();
                assert!(
                    outside
                        .select::<Signal>(EventRouting::Subtree(branch.event_scope().clone()))
                        .unwrap()
                        .is_empty()
                );
                scope
                    .context()
                    .notify_serial::<Signal>(
                        EventRouting::Subtree(branch.event_scope().clone()),
                        (),
                    )
                    .await
                    .unwrap();
                scope
                    .context()
                    .notify_serial::<Signal>(
                        EventRouting::Subtree(branch.event_scope().clone()),
                        (),
                    )
                    .await
                    .unwrap();
                Ok::<_, Infallible>(())
            }
        },
    );
    let fiber = root
        .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 1);
    root.notify_serial::<Signal>(EventRouting::Broadcast, ())
        .await
        .unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 1);
    fiber.dispose().await.unwrap();
}

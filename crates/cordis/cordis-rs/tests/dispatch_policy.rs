use cordis_rs::{
    CallbackError, Context, DispatchCheckError, DispatchError, DispatchMode, Event, EventRouting,
    FiberHandle, FiberState, Listener, ListenerOptions, PluginRunContext, PreparedPlugin, Runtime,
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

struct Ping;
impl Event for Ping {
    const NAME: &'static str = "dispatch-policy.ping";
    type Args = u32;
    type Output = u32;
}
async fn scope(context: Context) -> (FiberHandle, PluginRunContext) {
    let result = Arc::new(Mutex::new(None));
    let export = result.clone();
    let owner = context
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("scope", move |scope: PluginRunContext, _: Arc<()>| {
                    *export.lock().unwrap() = Some(scope);
                    async { Ok::<_, Infallible>(()) }
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let scope = result.lock().unwrap().take().unwrap();
    (owner, scope)
}

#[tokio::test]
async fn every_dispatch_mode_checks_arguments_once_before_running_the_right_listener_role() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, target) = scope(root.clone()).await;
    let modes = Arc::new(Mutex::new(Vec::new()));
    let seen = modes.clone();
    target
        .on_dispatch::<Ping, _>(ListenerOptions::global(), move |request| {
            assert!(request.context().fiber().is_none());
            assert_eq!(request.routing(), &EventRouting::Broadcast);
            seen.lock().unwrap().push(request.mode());
            let value = *request.args() + 1;
            Ok(request.with_args(value))
        })
        .unwrap();
    let values = Arc::new(Mutex::new(Vec::new()));
    let observed = values.clone();
    target
        .on::<Ping>(
            Listener::observer_sync(move |_, value| {
                observed.lock().unwrap().push(value);
                Ok(())
            })
            .options(ListenerOptions::global()),
        )
        .unwrap();
    target
        .on::<Ping>(
            Listener::responder_sync(|_, value| Ok(Some(value))).options(ListenerOptions::global()),
        )
        .unwrap();
    target
        .on::<Ping>(
            Listener::mapper(|_, value| async move { Ok(value * 2) })
                .options(ListenerOptions::global()),
        )
        .unwrap();
    // Role-partitioned dispatch is a retained low-level extension. The ordinary
    // five primitives share one callback contract, covered by ts_primitives.rs.
    root.select::<Ping>(EventRouting::Broadcast)
        .unwrap()
        .emit_now(1, |_| {})
        .unwrap();
    root.notify_serial::<Ping>(EventRouting::Broadcast, 1)
        .await
        .unwrap();
    root.select::<Ping>(EventRouting::Broadcast)
        .unwrap()
        .emit_parallel(1)
        .await
        .unwrap();
    assert_eq!(
        root.query::<Ping>(EventRouting::Broadcast, 1)
            .await
            .unwrap(),
        Some(2)
    );
    assert_eq!(
        root.query_sync_with::<Ping>(EventRouting::Broadcast, 1, |_| true)
            .unwrap(),
        Some(2)
    );
    assert_eq!(
        root.select::<Ping>(EventRouting::Broadcast)
            .unwrap()
            .waterfall(1, |value| async move { Ok(value) })
            .await
            .unwrap(),
        4
    );
    assert_eq!(*values.lock().unwrap(), [2, 2, 2]);
    assert_eq!(
        *modes.lock().unwrap(),
        [
            DispatchMode::Emit,
            DispatchMode::NotifySerial,
            DispatchMode::Parallel,
            DispatchMode::Serial,
            DispatchMode::Bail,
            DispatchMode::Waterfall
        ]
    );
    owner.dispose().await.unwrap();
}

#[tokio::test]
async fn context_selects_after_checks_while_an_explicit_snapshot_keeps_its_original_selection() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, target) = scope(root.clone()).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let captured = calls.clone();
    let registering = target.clone();
    let first = AtomicBool::new(true);
    target
        .on_dispatch::<Ping, _>(ListenerOptions::global(), move |request| {
            if first.swap(false, Ordering::AcqRel) {
                let count = captured.clone();
                registering
                    .on::<Ping>(
                        Listener::observer_sync(move |_, _| {
                            count.fetch_add(1, Ordering::Relaxed);
                            Ok(())
                        })
                        .options(ListenerOptions::global()),
                    )
                    .unwrap();
            }
            Ok(request)
        })
        .unwrap();
    let snapshot = root.select::<Ping>(EventRouting::Broadcast).unwrap();
    assert_eq!(snapshot.len(), 0);
    root.notify_serial::<Ping>(EventRouting::Broadcast, 0)
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    snapshot
        .filter(|_| true)
        .unwrap()
        .notify_serial(0)
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    root.notify_serial::<Ping>(EventRouting::Broadcast, 0)
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), 2);
    owner.dispose().await.unwrap();
}

#[tokio::test]
async fn checks_reject_panics_and_recursion_without_running_regular_listeners() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, target) = scope(root.clone()).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    target
        .on::<Ping>(
            Listener::observer_sync(move |_, _| {
                count.fetch_add(1, Ordering::Relaxed);
                Ok(())
            })
            .options(ListenerOptions::global()),
        )
        .unwrap();
    let reject = target
        .on_dispatch::<Ping, _>(ListenerOptions::global(), |_| {
            Err(CallbackError::new("fixture rejected"))
        })
        .unwrap();
    assert!(matches!(
        root.notify_serial::<Ping>(EventRouting::Broadcast, 0).await,
        Err(DispatchError::Check {
            reason: DispatchCheckError::Rejected(_),
            ..
        })
    ));
    reject.dispose().await.unwrap();
    let panicking = target
        .on_dispatch::<Ping, _>(ListenerOptions::global(), |_| panic!("fixture panic"))
        .unwrap();
    assert!(matches!(
        root.emit::<Ping>(0),
        Err(DispatchError::Check {
            reason: DispatchCheckError::Panicked,
            ..
        })
    ));
    panicking.dispose().await.unwrap();
    let verified = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let recursive_verified = verified.clone();
    let recursive_root = root.clone();
    let recursive = target
        .on_dispatch::<Ping, _>(ListenerOptions::global(), move |request| {
            assert!(matches!(
                recursive_root.emit::<Ping>(0),
                Err(DispatchError::Check {
                    reason: DispatchCheckError::Recursive,
                    ..
                })
            ));
            recursive_verified.store(true, Ordering::SeqCst);
            Err(CallbackError::new(format!(
                "recursion rejected in {:?}",
                request.mode()
            )))
        })
        .unwrap();
    assert!(matches!(
        root.notify_serial::<Ping>(EventRouting::Broadcast, 0).await,
        Err(DispatchError::Check {
            reason: DispatchCheckError::Rejected(_),
            ..
        })
    ));
    assert!(verified.load(Ordering::SeqCst));
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    recursive.dispose().await.unwrap();
    root.notify_serial::<Ping>(EventRouting::Broadcast, 0)
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    owner.dispose().await.unwrap();
}

#[tokio::test]
async fn a_retained_snapshot_preserves_checks_but_cannot_restart_a_retired_check() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (guardian, guard) = scope(root.clone()).await;
    let (owner, target) = scope(root.clone()).await;
    let checks = Arc::new(AtomicUsize::new(0));
    let count = checks.clone();
    guard
        .on_dispatch::<Ping, _>(ListenerOptions::global().once(), move |request| {
            count.fetch_add(1, Ordering::Relaxed);
            Ok(request.with_args(9))
        })
        .unwrap();
    let values = Arc::new(Mutex::new(Vec::new()));
    let observed = values.clone();
    target
        .on::<Ping>(
            Listener::observer_sync(move |_, value| {
                observed.lock().unwrap().push(value);
                Ok(())
            })
            .options(ListenerOptions::global()),
        )
        .unwrap();
    let snapshot = root
        .select::<Ping>(EventRouting::Broadcast)
        .unwrap()
        .filter(|_| true)
        .unwrap();
    snapshot.clone().notify_serial(1).await.unwrap();
    snapshot.clone().notify_serial(2).await.unwrap();
    guardian.retire().await.unwrap();
    snapshot.notify_serial(3).await.unwrap();
    assert_eq!(*values.lock().unwrap(), [9, 2, 3]);
    assert_eq!(checks.load(Ordering::Relaxed), 1);
    owner.dispose().await.unwrap();
}

#[tokio::test]
async fn scoped_checks_use_the_dispatch_route_and_see_the_actual_caller() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (guardian, guard) = scope(root.clone()).await;
    let (inside, child) = scope(guard.context().clone()).await;
    let (outside, sibling) = scope(root.clone()).await;
    let scoped = Arc::new(AtomicUsize::new(0));
    let scoped_count = scoped.clone();
    let inside_id = inside.id();
    guard
        .on_dispatch::<Ping, _>(ListenerOptions::scoped(), move |request| {
            assert_eq!(request.context().fiber().unwrap().id(), inside_id);
            scoped_count.fetch_add(1, Ordering::Relaxed);
            Ok(request)
        })
        .unwrap();
    child
        .notify_serial::<Ping>(
            EventRouting::TargetAndAncestors(child.event_scope().clone()),
            0,
        )
        .await
        .unwrap();
    sibling
        .notify_serial::<Ping>(
            EventRouting::TargetAndAncestors(sibling.event_scope().clone()),
            0,
        )
        .await
        .unwrap();
    sibling
        .notify_serial::<Ping>(EventRouting::GlobalOnly, 0)
        .await
        .unwrap();
    assert_eq!(scoped.load(Ordering::Relaxed), 1);
    inside.dispose().await.unwrap();
    outside.dispose().await.unwrap();
    guardian.dispose().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retiring_a_check_waits_for_an_inflight_call_and_rejects_new_admission() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (guardian, guard) = scope(root.clone()).await;
    let (entered, entering) = tokio::sync::oneshot::channel();
    let entered = Mutex::new(Some(entered));
    let (released, release) = std::sync::mpsc::channel();
    let release = Mutex::new(release);
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    guard
        .on_dispatch::<Ping, _>(ListenerOptions::global(), move |request| {
            count.fetch_add(1, Ordering::Relaxed);
            entered.lock().unwrap().take().unwrap().send(()).unwrap();
            release.lock().unwrap().recv().unwrap();
            Ok(request)
        })
        .unwrap();
    let dispatching = root.clone();
    let active = tokio::task::spawn_blocking(move || dispatching.emit::<Ping>(0));
    entering.await.unwrap();
    guardian.request_retire();
    tokio::time::timeout(Duration::from_secs(2), async {
        while guardian.state().state != FiberState::Unloading {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(guardian.dispose_report().is_none());
    root.notify_serial::<Ping>(EventRouting::Broadcast, 0)
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    released.send(()).unwrap();
    active.await.unwrap().unwrap();
    guardian.retire().await.unwrap();
}

#[tokio::test]
async fn priority_and_prepend_order_are_shared_with_listener_registration_checks() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, target) = scope(root.clone()).await;
    let order = Arc::new(Mutex::new(Vec::new()));
    for (id, options) in [
        (1, ListenerOptions::global()),
        (2, ListenerOptions::global().prepend()),
        (3, ListenerOptions::global().priority(10)),
        (4, ListenerOptions::global().prepend()),
    ] {
        let seen = order.clone();
        target
            .on_dispatch::<Ping, _>(options, move |request| {
                seen.lock().unwrap().push(id);
                Ok(request)
            })
            .unwrap();
    }
    root.notify_serial::<Ping>(EventRouting::Broadcast, 0)
        .await
        .unwrap();
    assert_eq!(*order.lock().unwrap(), [3, 4, 2, 1]);
    owner.dispose().await.unwrap();
}

#[tokio::test]
async fn a_loading_or_failed_plugin_never_publishes_its_dispatch_check() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let entered = Arc::new(tokio::sync::Notify::new());
    let resume = Arc::new(tokio::sync::Notify::new());
    let (start, finish) = (entered.clone(), resume.clone());
    let plugin = FunctionPlugin::new(
        "failed-check",
        move |scope: PluginRunContext, _: Arc<()>| {
            let (start, finish) = (start.clone(), finish.clone());
            async move {
                scope
                    .on_dispatch::<Ping, _>(ListenerOptions::global(), |_| {
                        Err(CallbackError::new("uncommitted check"))
                    })
                    .unwrap();
                start.notify_one();
                finish.notified().await;
                Err::<(), _>(CallbackError::new("fixture startup failure"))
            }
        },
    );
    let mounting_root = root.clone();
    let mounting = tokio::spawn(async move {
        mounting_root
            .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
            .await
            .unwrap()
    });
    entered.notified().await;
    root.notify_serial::<Ping>(EventRouting::Broadcast, 0)
        .await
        .unwrap();
    resume.notify_one();
    let failed = mounting.await.unwrap();
    assert_eq!(failed.state().state, FiberState::Failed);
    root.notify_serial::<Ping>(EventRouting::Broadcast, 0)
        .await
        .unwrap();
    failed.dispose().await.unwrap();
}

struct ReentrantDrop {
    context: Context,
    dropped: Arc<AtomicUsize>,
}
impl ReentrantDrop {
    fn touch(&self) {}
}
impl Drop for ReentrantDrop {
    fn drop(&mut self) {
        self.context
            .select::<Ping>(EventRouting::Broadcast)
            .unwrap();
        self.dropped.fetch_add(1, Ordering::Relaxed);
    }
}
struct Invalid;
impl Event for Invalid {
    const NAME: &'static str = "";
    type Args = ();
    type Output = ();
}

#[tokio::test]
async fn invalid_setup_and_once_completion_drop_captures_outside_locks_even_with_an_old_snapshot() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, target) = scope(root.clone()).await;
    let dropped = Arc::new(AtomicUsize::new(0));
    let capture = ReentrantDrop {
        context: root.clone(),
        dropped: dropped.clone(),
    };
    assert!(
        target
            .on_dispatch::<Invalid, _>(ListenerOptions::global(), move |request| {
                capture.touch();
                Ok(request)
            })
            .is_err()
    );
    assert_eq!(dropped.load(Ordering::Relaxed), 1);
    let capture = ReentrantDrop {
        context: root.clone(),
        dropped: dropped.clone(),
    };
    target
        .on_dispatch::<Ping, _>(ListenerOptions::global().once(), move |request| {
            capture.touch();
            Ok(request)
        })
        .unwrap();
    let snapshot = root.select::<Ping>(EventRouting::Broadcast).unwrap();
    snapshot.clone().notify_serial(0).await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while dropped.load(Ordering::Relaxed) != 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(owner.get_effects().is_empty());
    snapshot.notify_serial(0).await.unwrap();
    owner.dispose().await.unwrap();
}

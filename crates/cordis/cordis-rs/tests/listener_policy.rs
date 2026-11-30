use cordis_rs::{
    CallbackError, Context, Event, EventRouting, FiberHandle, FiberState, Listener, ListenerKind,
    ListenerOptions, ListenerRegistrationError, PluginRunContext, PreparedPlugin, ResourceError,
    Runtime, sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::oneshot;

struct Ping;
impl Event for Ping {
    const NAME: &'static str = "registration-policy.ping";
    type Args = usize;
    type Output = usize;
}

async fn scope(context: Context) -> (FiberHandle, PluginRunContext) {
    let (sent, received) = oneshot::channel();
    let sent = Mutex::new(Some(sent));
    let plugin = FunctionPlugin::new(
        "policy-fixture",
        move |scope: PluginRunContext, _: Arc<()>| {
            let sent = sent.lock().unwrap().take().unwrap();
            async move {
                sent.send(scope).ok().unwrap();
                Ok::<_, Infallible>(())
            }
        },
    );
    let fiber = context
        .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    (fiber, received.await.unwrap())
}

#[tokio::test]
async fn policy_can_inspect_the_caller_and_replace_callback_options_before_registration() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (guardian, guard_scope) = scope(root.clone()).await;
    let (target, target_scope) = scope(root.clone()).await;
    let owner = target.id();
    let count = Arc::new(AtomicUsize::new(0));
    let edited = count.clone();
    guard_scope
        .on_listen::<Ping, _>(ListenerOptions::global(), move |request| {
            assert_eq!(request.context().fiber().unwrap().id(), owner);
            assert_eq!(request.kind(), ListenerKind::SyncObserver);
            assert!(!request.options().is_once());
            assert!(!request.options().is_global());
            assert_eq!(request.options().priority_value(), 0);
            assert!(!request.options().is_prepend());
            let edited = edited.clone();
            Ok(request
                .with_listener(Listener::observer_sync(move |_, value| {
                    edited.fetch_add(value + 100, Ordering::Relaxed);
                    Ok(())
                }))
                .with_options(ListenerOptions::global().once().priority(42).prepend()))
        })
        .unwrap();
    target_scope
        .on::<Ping>(
            Listener::observer_sync(|_, _| panic!("original callback was replaced"))
                .options(ListenerOptions::scoped()),
        )
        .unwrap();
    let selected = root.select::<Ping>(EventRouting::GlobalOnly).unwrap();
    assert_eq!(selected.listeners().next().unwrap().priority(), 42);
    selected.notify_serial(1).await.unwrap();
    root.notify_serial::<Ping>(EventRouting::GlobalOnly, 1)
        .await
        .unwrap();
    assert_eq!(count.load(Ordering::Relaxed), 101);
    target.dispose().await.unwrap();
    guardian.dispose().await.unwrap();
}

#[derive(Clone, Copy)]
enum Mode {
    Reject,
    Panic,
    Allow,
}

#[tokio::test]
async fn rejection_and_panic_leave_no_registration_and_closed_scopes_do_not_run_checks() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (guardian, guard_scope) = scope(root.clone()).await;
    let (target, target_scope) = scope(root.clone()).await;
    let checked = Arc::new(AtomicUsize::new(0));
    let calls = checked.clone();
    let registry = root.registry();
    guard_scope
        .on_listen::<Ping, _>(ListenerOptions::global(), move |request| {
            assert_eq!(registry.len(), 2); // Reentrancy proves no catalog lock is held.
            calls.fetch_add(1, Ordering::Relaxed);
            match *request.context().extension::<Mode>().unwrap() {
                Mode::Reject => Err(CallbackError::new("fixture rejects registration")),
                Mode::Panic => panic!("fixture registration panic"),
                Mode::Allow => Ok(request),
            }
        })
        .unwrap();
    let rejected = target_scope
        .extend(Mode::Reject)
        .on::<Ping>(Listener::observer_sync(|_, _| Ok(())).options(ListenerOptions::global()));
    assert!(matches!(
        rejected,
        Err(ResourceError::ListenerPolicy(
            ListenerRegistrationError::Rejected(_)
        ))
    ));
    let panicked = target_scope
        .extend(Mode::Panic)
        .on::<Ping>(Listener::observer_sync(|_, _| Ok(())).options(ListenerOptions::global()));
    assert!(matches!(
        panicked,
        Err(ResourceError::ListenerPolicy(
            ListenerRegistrationError::Panicked
        ))
    ));
    assert!(target_scope.get_effects().is_empty());
    target_scope
        .extend(Mode::Allow)
        .on::<Ping>(Listener::observer_sync(|_, _| Ok(())).options(ListenerOptions::global()))
        .unwrap();
    assert_eq!(
        root.select::<Ping>(EventRouting::GlobalOnly).unwrap().len(),
        1
    );
    target.dispose().await.unwrap();
    assert!(matches!(
        target_scope
            .extend(Mode::Panic)
            .on::<Ping>(Listener::observer_sync(|_, _| Ok(())).options(ListenerOptions::global())),
        Err(ResourceError::Closed(_))
    ));
    assert_eq!(checked.load(Ordering::Relaxed), 3);
    guardian.dispose().await.unwrap();
}

#[tokio::test]
async fn scoped_policy_does_not_affect_siblings_and_once_policy_removes_itself() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let area = root.with_child_event_scope();
    let (guardian, guard_scope) = scope(area.clone()).await;
    let (first, first_scope) = scope(guard_scope.context().clone()).await;
    let (sibling, sibling_scope) = scope(root.with_child_event_scope()).await;
    let checks = Arc::new(AtomicUsize::new(0));
    let calls = checks.clone();
    guard_scope
        .on_listen::<Ping, _>(ListenerOptions::scoped().once(), move |_| {
            calls.fetch_add(1, Ordering::Relaxed);
            Err(CallbackError::new("one registration denied"))
        })
        .unwrap();
    sibling_scope
        .on::<Ping>(Listener::observer_sync(|_, _| Ok(())).options(ListenerOptions::scoped()))
        .unwrap();
    assert_eq!(checks.load(Ordering::Relaxed), 0);
    assert!(
        first_scope
            .on::<Ping>(Listener::observer_sync(|_, _| Ok(())).options(ListenerOptions::scoped()))
            .is_err()
    );
    first_scope
        .on::<Ping>(Listener::observer_sync(|_, _| Ok(())).options(ListenerOptions::scoped()))
        .unwrap();
    assert_eq!(checks.load(Ordering::Relaxed), 1);
    tokio::time::timeout(Duration::from_secs(1), async {
        while !guard_scope.get_effects().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    first.dispose().await.unwrap();
    sibling.dispose().await.unwrap();
    guardian.dispose().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retirement_waits_for_an_inflight_check_and_stops_admitting_new_checks() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (guardian, guard_scope) = scope(root.clone()).await;
    let (target, target_scope) = scope(root.clone()).await;
    let (entered, entering) = oneshot::channel();
    let entered = Mutex::new(Some(entered));
    let (released, release) = std::sync::mpsc::channel();
    let release = Mutex::new(release);
    let checks = Arc::new(AtomicUsize::new(0));
    let count = checks.clone();
    guard_scope
        .on_listen::<Ping, _>(ListenerOptions::global(), move |request| {
            count.fetch_add(1, Ordering::Relaxed);
            entered.lock().unwrap().take().unwrap().send(()).unwrap();
            release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(3))
                .unwrap();
            Ok(request)
        })
        .unwrap();
    let first_scope = target_scope.clone();
    let registration = tokio::task::spawn_blocking(move || {
        first_scope
            .on::<Ping>(Listener::observer_sync(|_, _| Ok(())).options(ListenerOptions::global()))
    });
    entering.await.unwrap();
    guardian.request_retire();
    tokio::time::timeout(Duration::from_secs(2), async {
        while guardian.state().state != FiberState::Unloading {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    target_scope
        .on::<Ping>(Listener::observer_sync(|_, _| Ok(())).options(ListenerOptions::global()))
        .unwrap();
    assert_eq!(checks.load(Ordering::Relaxed), 1);
    let mut retiring = Box::pin(guardian.retire());
    let premature = tokio::time::timeout(Duration::from_millis(25), &mut retiring).await;
    released.send(()).unwrap();
    assert!(
        premature.is_err(),
        "retire returned before the admitted check completed"
    );
    tokio::time::timeout(Duration::from_secs(2), retiring)
        .await
        .unwrap()
        .unwrap();
    registration.await.unwrap().unwrap();
    tokio::time::timeout(Duration::from_secs(2), guardian.retire())
        .await
        .unwrap()
        .unwrap();
    target.dispose().await.unwrap();
}

#[tokio::test]
async fn recursive_registration_check_reports_an_error_instead_of_recursing_forever() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (guardian, guard_scope) = scope(root.clone()).await;
    let (target, target_scope) = scope(root).await;
    let recursive = guard_scope.clone();
    guard_scope
        .on_listen::<Ping, _>(ListenerOptions::global(), move |request| {
            let error = recursive
                .on::<Ping>(
                    Listener::observer_sync(|_, _| Ok(())).options(ListenerOptions::global()),
                )
                .unwrap_err();
            assert!(matches!(
                error,
                ResourceError::ListenerPolicy(ListenerRegistrationError::Recursive)
            ));
            Ok(request)
        })
        .unwrap();
    target_scope
        .on::<Ping>(Listener::observer_sync(|_, _| Ok(())).options(ListenerOptions::global()))
        .unwrap();
    target.dispose().await.unwrap();
    guardian.dispose().await.unwrap();
}

#[tokio::test]
async fn a_policy_from_a_loading_or_failed_plugin_is_never_published() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (target, target_scope) = scope(root.clone()).await;
    let entered = Arc::new(tokio::sync::Notify::new());
    let fail = Arc::new(tokio::sync::Notify::new());
    let checks = Arc::new(AtomicUsize::new(0));
    let (start, finish, count) = (entered.clone(), fail.clone(), checks.clone());
    let plugin = FunctionPlugin::new(
        "failed-policy-candidate",
        move |scope: PluginRunContext, _: Arc<()>| {
            let (start, finish, count) = (start.clone(), finish.clone(), count.clone());
            async move {
                scope
                    .on_listen::<Ping, _>(ListenerOptions::global(), move |_| {
                        count.fetch_add(1, Ordering::Relaxed);
                        Err(CallbackError::new("uncommitted policy must not run"))
                    })
                    .unwrap();
                start.notify_one();
                finish.notified().await;
                Err::<(), _>(CallbackError::new("fixture startup failure"))
            }
        },
    );
    let loading = tokio::spawn(async move {
        root.spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
            .await
    });
    entered.notified().await;
    target_scope
        .on::<Ping>(Listener::observer_sync(|_, _| Ok(())).options(ListenerOptions::global()))
        .unwrap();
    fail.notify_one();
    let failed = loading.await.unwrap().unwrap();
    assert_eq!(failed.state().state, FiberState::Failed);
    target_scope
        .on::<Ping>(Listener::observer_sync(|_, _| Ok(())).options(ListenerOptions::global()))
        .unwrap();
    assert_eq!(checks.load(Ordering::Relaxed), 0);
    failed.dispose().await.unwrap();
    target.dispose().await.unwrap();
}

struct Invalid;
impl Event for Invalid {
    const NAME: &'static str = "";
    type Args = ();
    type Output = ();
}
struct ReentrantDrop {
    context: Context,
    dropped: Arc<AtomicUsize>,
}
impl Drop for ReentrantDrop {
    fn drop(&mut self) {
        self.context
            .select::<Ping>(EventRouting::Broadcast)
            .unwrap();
        self.dropped.fetch_add(1, Ordering::Relaxed);
    }
}

#[tokio::test]
async fn rejected_policy_setup_drops_user_captures_after_releasing_internal_locks() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (guardian, guard_scope) = scope(root.clone()).await;
    let dropped = Arc::new(AtomicUsize::new(0));
    let retained = ReentrantDrop {
        context: root,
        dropped: dropped.clone(),
    };
    let (sent, received) = oneshot::channel();
    let worker = std::thread::spawn(move || {
        let result =
            guard_scope.on_listen::<Invalid, _>(ListenerOptions::global(), move |request| {
                std::hint::black_box(&retained);
                Ok(request)
            });
        sent.send(result.is_err()).unwrap();
    });
    assert!(
        tokio::time::timeout(Duration::from_secs(2), received)
            .await
            .unwrap()
            .unwrap()
    );
    worker.join().unwrap();
    assert_eq!(dropped.load(Ordering::Relaxed), 1);
    guardian.dispose().await.unwrap();
}

#[tokio::test]
async fn policies_follow_priority_and_prepend_order_before_storing_the_listener() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (guardian, guard_scope) = scope(root.clone()).await;
    let (target, target_scope) = scope(root).await;
    let order = Arc::new(Mutex::new(Vec::new()));
    for (label, options) in [
        (1, ListenerOptions::global()),
        (2, ListenerOptions::global().prepend()),
        (3, ListenerOptions::global().prepend()),
        (4, ListenerOptions::global().priority(9)),
    ] {
        let order = order.clone();
        guard_scope
            .on_listen::<Ping, _>(options, move |request| {
                order.lock().unwrap().push(label);
                Ok(request)
            })
            .unwrap();
    }
    target_scope
        .on::<Ping>(Listener::observer_sync(|_, _| Ok(())).options(ListenerOptions::global()))
        .unwrap();
    assert_eq!(*order.lock().unwrap(), [4, 3, 2, 1]);
    target.dispose().await.unwrap();
    guardian.dispose().await.unwrap();
}

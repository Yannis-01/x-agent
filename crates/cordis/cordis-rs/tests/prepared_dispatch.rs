use cordis_rs::{
    CallbackError, Context, DispatchError, DispatchMode, Event, EventRouting, FiberHandle,
    Listener, ListenerOptions, PluginRunContext, PreparedPlugin, Runtime, sdk::FunctionPlugin,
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

struct Notice;
impl Event for Notice {
    const NAME: &'static str = "prepared.notice";
    type Args = u32;
    type Output = ();
}

async fn scope(root: &Context) -> (FiberHandle, PluginRunContext) {
    let saved = Arc::new(Mutex::new(None));
    let output = saved.clone();
    let fiber = root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("prepared", move |scope: PluginRunContext, _: Arc<()>| {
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
    (fiber, scope)
}

#[tokio::test]
async fn preparation_checks_before_commit_and_freezes_the_post_check_selection() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, scope) = scope(&root).await;
    let committed = Arc::new(AtomicBool::new(false));
    let calls = Arc::new(Mutex::new(Vec::new()));
    let checks = Arc::new(AtomicUsize::new(0));
    let (target, state, checked, values) = (
        scope.clone(),
        committed.clone(),
        checks.clone(),
        calls.clone(),
    );
    scope
        .on_dispatch::<Notice, _>(ListenerOptions::global(), move |request| {
            assert!(!state.load(Ordering::SeqCst));
            assert_eq!(request.mode(), DispatchMode::Emit);
            checked.fetch_add(1, Ordering::SeqCst);
            let (state, values) = (state.clone(), values.clone());
            target
                .on::<Notice>(
                    Listener::observer_sync(move |context, value| {
                        assert!(state.load(Ordering::SeqCst));
                        assert_eq!(
                            context
                                .caller_context()
                                .unwrap()
                                .extension::<u32>()
                                .as_deref(),
                            Some(&7)
                        );
                        values.lock().unwrap().push(value);
                        Ok(())
                    })
                    .options(ListenerOptions::global()),
                )
                .unwrap();
            let value = request.args() * 2;
            Ok(request.with_args(value))
        })
        .unwrap();
    let snapshot = root
        .extend(7_u32)
        .with_event_routing(EventRouting::GlobalOnly)
        .dispatch::<Notice>(EventRouting::GlobalOnly, 3, DispatchMode::Emit)
        .unwrap();
    assert_eq!(snapshot.len(), 1);
    assert_eq!(*snapshot.args(), 6);
    assert!(calls.lock().unwrap().is_empty());
    let late = Arc::new(AtomicUsize::new(0));
    let late_calls = late.clone();
    scope
        .on::<Notice>(
            Listener::observer_sync(move |_, _| {
                late_calls.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
            .options(ListenerOptions::global()),
        )
        .unwrap();
    committed.store(true, Ordering::SeqCst);
    snapshot
        .emit_contained(|_| panic!("no failure expected"))
        .unwrap();
    assert_eq!(*calls.lock().unwrap(), [6]);
    assert_eq!(late.load(Ordering::SeqCst), 0);
    assert_eq!(checks.load(Ordering::SeqCst), 1);
    owner.dispose().await.unwrap();
}

#[tokio::test]
async fn rejected_preparation_cannot_publish_or_invoke_a_listener() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, scope) = scope(&root).await;
    scope
        .on_dispatch::<Notice, _>(ListenerOptions::global(), |_| {
            Err(CallbackError::new("veto"))
        })
        .unwrap();
    scope
        .on::<Notice>(
            Listener::observer_sync(|_, _| panic!("must not run"))
                .options(ListenerOptions::global()),
        )
        .unwrap();
    assert!(matches!(
        root.prepare_dispatch::<Notice>(EventRouting::Broadcast, 1, DispatchMode::Emit),
        Err(DispatchError::Check { .. })
    ));
    owner.dispose().await.unwrap();
}

#[tokio::test]
async fn contained_front_runs_all_prefixes_and_reports_sync_and_late_async_failures() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, scope) = scope(&root).await;
    let trace = Arc::new(Mutex::new(Vec::new()));
    let failures = Arc::new(Mutex::new(Vec::new()));
    let release = Arc::new(Notify::new());
    let reported = Arc::new(Notify::new());
    let out = trace.clone();
    scope
        .on::<Notice>(
            Listener::observer_sync(move |_, _| {
                out.lock().unwrap().push("sync");
                Err(CallbackError::new("sync failure"))
            })
            .options(ListenerOptions::global()),
        )
        .unwrap();
    let (out, gate) = (trace.clone(), release.clone());
    scope
        .on::<Notice>(
            Listener::observer(move |_, _| {
                let (out, gate) = (out.clone(), gate.clone());
                async move {
                    out.lock().unwrap().push("prefix");
                    gate.notified().await;
                    out.lock().unwrap().push("resumed");
                    Err(CallbackError::new("async failure"))
                }
            })
            .options(ListenerOptions::global()),
        )
        .unwrap();
    let out = trace.clone();
    scope
        .on::<Notice>(
            Listener::observer_sync(move |_, _| {
                out.lock().unwrap().push("last");
                Ok(())
            })
            .options(ListenerOptions::global()),
        )
        .unwrap();
    let snapshot = root.select::<Notice>(EventRouting::Broadcast).unwrap();
    let ids: Vec<_> = snapshot
        .listeners()
        .map(|info| info.registration())
        .collect();
    let (errors, done) = (failures.clone(), reported.clone());
    snapshot
        .emit_now_contained(1, move |failure| {
            errors
                .lock()
                .unwrap()
                .push((failure.registration, failure.error.to_string()));
            done.notify_one();
        })
        .unwrap();
    assert_eq!(*trace.lock().unwrap(), ["sync", "prefix", "last"]);
    assert_eq!(*failures.lock().unwrap(), [(ids[0], "sync failure".into())]);
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(2), async {
        while failures.lock().unwrap().len() < 2 {
            reported.notified().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        *failures.lock().unwrap(),
        [
            (ids[0], "sync failure".into()),
            (ids[1], "async failure".into())
        ]
    );
    owner.dispose().await.unwrap();
}

#[tokio::test]
async fn reporter_panics_and_callback_creation_panics_do_not_starve_later_observers() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, scope) = scope(&root).await;
    scope
        .on::<Notice>(
            Listener::observer(|_, _| {
                panic!("construct future");
                #[allow(unreachable_code)]
                async {
                    Ok(())
                }
            })
            .options(ListenerOptions::global()),
        )
        .unwrap();
    scope
        .on::<Notice>(
            Listener::observer(|_, _| async { panic!("poll future") })
                .options(ListenerOptions::global()),
        )
        .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let out = calls.clone();
    scope
        .on::<Notice>(
            Listener::observer_sync(move |_, _| {
                out.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
            .options(ListenerOptions::global()),
        )
        .unwrap();
    root.select::<Notice>(EventRouting::Broadcast)
        .unwrap()
        .emit_now_contained(1, |_| panic!("reporter"))
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    owner.dispose().await.unwrap();
}

#[tokio::test]
async fn prepared_veto_front_returns_sync_error_and_all_settled_mode_attempts_the_rest() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, scope) = scope(&root).await;
    scope
        .on::<Notice>(
            Listener::observer_sync(|_, _| Err(CallbackError::new("veto")))
                .options(ListenerOptions::global()),
        )
        .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let out = calls.clone();
    scope
        .on::<Notice>(
            Listener::observer(move |_, _| {
                let out = out.clone();
                async move {
                    out.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
            })
            .options(ListenerOptions::global()),
        )
        .unwrap();
    let (snapshot, args) = root
        .prepare_dispatch::<Notice>(EventRouting::Broadcast, 1, DispatchMode::Emit)
        .unwrap();
    assert!(matches!(
        snapshot.emit_now(args, |_| panic!("sync error must be returned")),
        Err(DispatchError::Callbacks(_))
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let (snapshot, args) = root
        .prepare_dispatch::<Notice>(EventRouting::Broadcast, 1, DispatchMode::Parallel)
        .unwrap();
    assert!(matches!(
        snapshot.emit_parallel(args).await,
        Err(DispatchError::Callbacks(_))
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    owner.dispose().await.unwrap();
}

#[tokio::test]
async fn prepared_once_claims_survive_suspension_and_retirement_waits_for_them() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, scope) = scope(&root).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let release = Arc::new(Notify::new());
    let (out, gate) = (calls.clone(), release.clone());
    scope
        .on::<Notice>(
            Listener::observer(move |_, _| {
                let (out, gate) = (out.clone(), gate.clone());
                async move {
                    out.fetch_add(1, Ordering::SeqCst);
                    gate.notified().await;
                    Ok(())
                }
            })
            .options(ListenerOptions::global().once()),
        )
        .unwrap();
    let regular = Arc::new(AtomicUsize::new(0));
    let out = regular.clone();
    scope
        .on::<Notice>(
            Listener::observer_sync(move |_, _| {
                out.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
            .options(ListenerOptions::global()),
        )
        .unwrap();
    let (snapshot, args) = root
        .prepare_dispatch::<Notice>(EventRouting::Broadcast, 1, DispatchMode::Emit)
        .unwrap();
    let stale = snapshot.clone();
    snapshot
        .emit_now_contained(args, |_| panic!("no errors"))
        .unwrap();
    stale
        .clone()
        .emit_now_contained(args, |_| panic!("no errors"))
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(regular.load(Ordering::SeqCst), 2);
    let retirement = owner.retire();
    tokio::pin!(retirement);
    assert!(
        tokio::time::timeout(Duration::from_millis(20), &mut retirement)
            .await
            .is_err()
    );
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(2), &mut retirement)
        .await
        .unwrap()
        .unwrap();
    stale
        .emit_now_contained(args, |_| panic!("retired must be skipped"))
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(regular.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn prepared_startup_listeners_and_checks_share_the_published_once_state() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let values = Arc::new(Mutex::new(Vec::new()));
    let out = values.clone();
    let external = root.clone();
    let owner = root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("startup", move |scope: PluginRunContext, _: Arc<()>| {
                    let (out, external) = (out.clone(), external.clone());
                    async move {
                        scope
                            .on_dispatch::<Notice, _>(ListenerOptions::global().once(), |request| {
                                let value = request.args() * 2;
                                Ok(request.with_args(value))
                            })
                            .unwrap();
                        scope
                            .on::<Notice>(
                                Listener::observer_sync(move |_, value| {
                                    out.lock().unwrap().push(value);
                                    Ok(())
                                })
                                .options(ListenerOptions::global().once()),
                            )
                            .unwrap();
                        assert!(
                            external
                                .select::<Notice>(EventRouting::Broadcast)
                                .unwrap()
                                .is_empty()
                        );
                        let (snapshot, args) = scope
                            .prepare_dispatch::<Notice>(
                                EventRouting::Broadcast,
                                3,
                                DispatchMode::Emit,
                            )
                            .unwrap();
                        snapshot
                            .emit_now_contained(args, |_| panic!("no failure expected"))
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
    let (snapshot, args) = root
        .prepare_dispatch::<Notice>(EventRouting::Broadcast, 4, DispatchMode::Emit)
        .unwrap();
    assert_eq!(args, 4);
    snapshot
        .emit_now_contained(args, |_| panic!("once must remain consumed"))
        .unwrap();
    assert_eq!(*values.lock().unwrap(), [6]);
    owner.dispose().await.unwrap();
}

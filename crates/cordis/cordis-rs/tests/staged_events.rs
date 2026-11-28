use cordis_rs::{
    Event, EventRouting, Listener, ListenerOptions, PluginRunContext, PreparedPlugin, Runtime,
    sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::{Notify, oneshot};

struct Signal;
impl Event for Signal {
    const NAME: &'static str = "staged-events.signal";
    type Args = ();
    type Output = ();
}

struct DropFlag(Arc<AtomicUsize>);
impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn a_once_candidate_is_consumed_and_released_before_commit_without_resurrection() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let calls = Arc::new(AtomicUsize::new(0));
    let dropped = Arc::new(AtomicUsize::new(0));
    let release = Arc::new(Notify::new());
    let (send, recv) = oneshot::channel();
    let send = Mutex::new(Some(send));
    let plugin = FunctionPlugin::new("candidate-once", {
        let (calls, dropped, release) = (calls.clone(), dropped.clone(), release.clone());
        move |scope: PluginRunContext, _: Arc<()>| {
            let (calls, dropped, release) = (calls.clone(), dropped.clone(), release.clone());
            let send = send.lock().unwrap().take().unwrap();
            async move {
                let flag = DropFlag(dropped);
                scope
                    .listen::<Signal>(
                        ListenerOptions::global().once(),
                        Listener::observer_sync(move |_, ()| {
                            let _ = &flag;
                            calls.fetch_add(1, Ordering::SeqCst);
                            Ok(())
                        }),
                    )
                    .unwrap();
                let snapshot = scope.select::<Signal>(EventRouting::Broadcast).unwrap();
                scope
                    .emit_now::<Signal>(EventRouting::Broadcast, ())
                    .unwrap();
                scope
                    .emit_now::<Signal>(EventRouting::Broadcast, ())
                    .unwrap();
                send.send(snapshot).ok();
                release.notified().await;
                Ok::<_, Infallible>(())
            }
        }
    });
    let root = runtime.context();
    let starting = root.clone();
    let task = tokio::spawn(async move {
        starting
            .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
            .await
            .unwrap()
    });
    let snapshot = recv.await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while dropped.load(Ordering::SeqCst) != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    release.notify_one();
    let handle = task.await.unwrap();
    snapshot.notify_serial(()).await.unwrap();
    root.emit_now::<Signal>(EventRouting::Broadcast, ())
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    handle.dispose().await.unwrap();
}

#[tokio::test]
async fn removing_a_candidate_releases_its_capture_even_with_a_retained_snapshot() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let dropped = Arc::new(AtomicUsize::new(0));
    let (send, recv) = oneshot::channel();
    let send = Mutex::new(Some(send));
    let plugin = FunctionPlugin::new("removed-candidate", {
        let dropped = dropped.clone();
        move |scope: PluginRunContext, _: Arc<()>| {
            let flag = DropFlag(dropped.clone());
            let send = send.lock().unwrap().take().unwrap();
            async move {
                let effect = scope
                    .listen::<Signal>(
                        ListenerOptions::global(),
                        Listener::observer_sync(move |_, ()| {
                            let _ = &flag;
                            panic!("removed candidate must not run")
                        }),
                    )
                    .unwrap();
                let snapshot = scope.select::<Signal>(EventRouting::Broadcast).unwrap();
                effect.dispose().await.unwrap();
                send.send(snapshot).ok();
                Ok::<_, Infallible>(())
            }
        }
    });
    let handle = runtime
        .context()
        .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    let snapshot = recv.await.unwrap();
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
    snapshot.notify_serial(()).await.unwrap();
    handle.dispose().await.unwrap();
}

#[tokio::test]
async fn failed_apply_cancels_a_private_async_callback_and_invalidates_its_snapshot() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let started = Arc::new(AtomicUsize::new(0));
    let dropped = Arc::new(AtomicUsize::new(0));
    let (send, recv) = oneshot::channel();
    let send = Mutex::new(Some(send));
    let plugin = FunctionPlugin::new("failed-candidate", {
        let (started, dropped) = (started.clone(), dropped.clone());
        move |scope: PluginRunContext, _: Arc<()>| {
            let (started, dropped) = (started.clone(), dropped.clone());
            let send = send.lock().unwrap().take().unwrap();
            async move {
                scope
                    .listen::<Signal>(
                        ListenerOptions::global(),
                        Listener::observer(move |context, ()| {
                            let flag = DropFlag(dropped.clone());
                            let started = started.clone();
                            async move {
                                let _flag = flag;
                                started.fetch_add(1, Ordering::SeqCst);
                                context.cancelled().await;
                                Ok(())
                            }
                        }),
                    )
                    .unwrap();
                let snapshot = scope.select::<Signal>(EventRouting::Broadcast).unwrap();
                scope
                    .emit_now::<Signal>(EventRouting::Broadcast, ())
                    .unwrap();
                send.send(snapshot).ok();
                Err::<(), _>(io::Error::other("apply fails after private dispatch"))
            }
        }
    });
    let handle = tokio::time::timeout(
        Duration::from_secs(3),
        runtime
            .context()
            .spawn(PreparedPlugin::prepare(plugin, ()).unwrap()),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(handle.state().state, cordis_rs::FiberState::Failed);
    assert_eq!(started.load(Ordering::SeqCst), 1);
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
    recv.await.unwrap().notify_serial(()).await.unwrap();
    assert_eq!(started.load(Ordering::SeqCst), 1);
    handle.dispose().await.unwrap();
}

struct Compute;
impl Event for Compute {
    const NAME: &'static str = "staged-events.compute";
    type Args = u32;
    type Output = u32;
}
#[tokio::test]
async fn a_candidate_query_mapper_and_next_chain_work_before_and_after_commit() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let plugin = FunctionPlugin::new(
        "candidate-roles",
        |scope: PluginRunContext, _: Arc<()>| async move {
            scope
                .listen::<Compute>(
                    ListenerOptions::global(),
                    Listener::responder(|_, _| std::future::ready(Ok(Some(5)))),
                )
                .unwrap();
            scope
                .listen::<Compute>(
                    ListenerOptions::global(),
                    Listener::mapper(|_, value| std::future::ready(Ok(value + 2))),
                )
                .unwrap();
            scope
                .listen::<Compute>(
                    ListenerOptions::global(),
                    Listener::around(|_, value, next| {
                        Box::pin(async move { Ok(next.run(value * 3).await? + 1) })
                    }),
                )
                .unwrap();
            assert_eq!(
                scope
                    .query::<Compute>(EventRouting::Broadcast, 1)
                    .await
                    .unwrap(),
                Some(5)
            );
            assert_eq!(
                scope
                    .select::<Compute>(EventRouting::Broadcast)
                    .unwrap()
                    .waterfall(1, |value| async move { Ok(value) })
                    .await
                    .unwrap(),
                10
            );
            Ok::<_, Infallible>(())
        },
    );
    let root = runtime.context();
    let handle = root
        .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    assert_eq!(handle.state().state, cordis_rs::FiberState::Active);
    assert_eq!(
        root.query::<Compute>(EventRouting::Broadcast, 1)
            .await
            .unwrap(),
        Some(5)
    );
    assert_eq!(
        root.select::<Compute>(EventRouting::Broadcast)
            .unwrap()
            .waterfall(1, |value| async move { Ok(value) })
            .await
            .unwrap(),
        10
    );
    handle.dispose().await.unwrap();
}

#[tokio::test]
async fn private_candidates_keep_scope_routing_and_registration_metadata() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    let plugin = FunctionPlugin::new(
        "candidate-scope",
        move |scope: PluginRunContext, _: Arc<()>| {
            let calls = observed.clone();
            async move {
                let child = scope
                    .with_child_event_scope()
                    .with_extension(String::from("registration"));
                child
                    .listen::<Signal>(
                        ListenerOptions::default(),
                        Listener::observer_sync(move |context, ()| {
                            assert_eq!(
                                context
                                    .registration_context()
                                    .unwrap()
                                    .extension::<String>()
                                    .unwrap()
                                    .as_str(),
                                "registration"
                            );
                            assert_eq!(
                                context
                                    .caller_context()
                                    .unwrap()
                                    .extension::<u32>()
                                    .as_deref(),
                                Some(&7)
                            );
                            calls.fetch_add(1, Ordering::SeqCst);
                            Ok(())
                        }),
                    )
                    .unwrap();
                let sender = scope.with_extension(7_u32);
                sender
                    .emit_now::<Signal>(EventRouting::GlobalOnly, ())
                    .unwrap();
                sender
                    .emit_now::<Signal>(
                        EventRouting::TargetAndAncestors(scope.event_scope().clone()),
                        (),
                    )
                    .unwrap();
                sender
                    .emit_now::<Signal>(
                        EventRouting::TargetAndAncestors(
                            scope.with_child_event_scope().event_scope().clone(),
                        ),
                        (),
                    )
                    .unwrap();
                sender
                    .emit_now::<Signal>(
                        EventRouting::TargetAndAncestors(child.event_scope().clone()),
                        (),
                    )
                    .unwrap();
                sender
                    .emit_now::<Signal>(EventRouting::Broadcast, ())
                    .unwrap();
                Ok::<_, Infallible>(())
            }
        },
    );
    let handle = runtime
        .context()
        .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    assert_eq!(handle.state().state, cordis_rs::FiberState::Active);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    handle.dispose().await.unwrap();
}

#[tokio::test]
async fn typed_once_dispatch_checks_do_not_restart_when_candidates_are_published() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let checks = Arc::new(AtomicUsize::new(0));
    let observed = checks.clone();
    let plugin = FunctionPlugin::new(
        "candidate-once-check",
        move |scope: PluginRunContext, _: Arc<()>| {
            let checks = observed.clone();
            async move {
                scope
                    .on_dispatch::<Signal, _>(ListenerOptions::global().once(), move |request| {
                        checks.fetch_add(1, Ordering::SeqCst);
                        Ok(request)
                    })
                    .unwrap();
                scope
                    .emit_now::<Signal>(EventRouting::Broadcast, ())
                    .unwrap();
                scope
                    .emit_now::<Signal>(EventRouting::Broadcast, ())
                    .unwrap();
                Ok::<_, Infallible>(())
            }
        },
    );
    let handle = runtime
        .context()
        .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    runtime
        .context()
        .emit_now::<Signal>(EventRouting::Broadcast, ())
        .unwrap();
    assert_eq!(checks.load(Ordering::SeqCst), 1);
    handle.dispose().await.unwrap();
}

#[tokio::test]
async fn a_plugin_uses_its_own_candidate_listeners_and_checks_without_publishing_to_the_host() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let calls = Arc::new(AtomicUsize::new(0));
    let dispatches = Arc::new(AtomicUsize::new(0));
    let registrations = Arc::new(AtomicUsize::new(0));
    let (during, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let plugin = FunctionPlugin::new("candidate-events", {
        let (calls, dispatches, registrations, during, release) = (
            calls.clone(),
            dispatches.clone(),
            registrations.clone(),
            during.clone(),
            release.clone(),
        );
        move |scope: PluginRunContext, _: Arc<()>| {
            let (calls, dispatches, registrations, during, release) = (
                calls.clone(),
                dispatches.clone(),
                registrations.clone(),
                during.clone(),
                release.clone(),
            );
            async move {
                scope
                    .on_any_dispatch(ListenerOptions::global(), move |request| {
                        if request.is_event::<Signal>() {
                            dispatches.fetch_add(1, Ordering::SeqCst);
                        }
                        Ok(request)
                    })
                    .unwrap();
                scope
                    .on_any_listen(ListenerOptions::global(), move |request| {
                        if request.is_event::<Signal>() {
                            registrations.fetch_add(1, Ordering::SeqCst);
                        }
                        Ok(request)
                    })
                    .unwrap();
                scope
                    .listen::<Signal>(
                        ListenerOptions::global(),
                        Listener::observer_sync(move |_, ()| {
                            calls.fetch_add(1, Ordering::SeqCst);
                            Ok(())
                        }),
                    )
                    .unwrap();
                scope
                    .emit_now::<Signal>(EventRouting::Broadcast, ())
                    .unwrap();
                during.notify_one();
                release.notified().await;
                Ok::<_, Infallible>(())
            }
        }
    });
    let starting = root.clone();
    let task = tokio::spawn(async move {
        starting
            .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
            .await
            .unwrap()
    });
    during.notified().await;
    assert_eq!(
        [
            calls.load(Ordering::SeqCst),
            dispatches.load(Ordering::SeqCst),
            registrations.load(Ordering::SeqCst)
        ],
        [1, 1, 1]
    );
    root.emit_now::<Signal>(EventRouting::Broadcast, ())
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(dispatches.load(Ordering::SeqCst), 1);
    release.notify_one();
    let handle = task.await.unwrap();
    root.emit_now::<Signal>(EventRouting::Broadcast, ())
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(dispatches.load(Ordering::SeqCst), 2);
    assert_eq!(registrations.load(Ordering::SeqCst), 1);
    handle.dispose().await.unwrap();
}

use cordis_rs::{
    Context, FiberHandle, InternalPlugin, Listener, ListenerOptions, PluginChange,
    PluginChangeKind, PluginRunContext, PreparedPlugin, Runtime, sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
};

async fn recorder(root: &Context, seen: Arc<Mutex<Vec<PluginChange>>>) -> FiberHandle {
    let root2 = root.clone();
    root.spawn(
        PreparedPlugin::prepare(
            FunctionPlugin::new(
                "plugin-recorder",
                move |ctx: PluginRunContext, _: Arc<()>| {
                    let seen = seen.clone();
                    let root = root2.clone();
                    ctx.on::<InternalPlugin>(
                        Listener::observer_sync(move |_, change: PluginChange| {
                            let _ = root.event_listeners();
                            let _ = change.fiber.state(); // Must be outside framework locks.
                            match change.kind {
                                PluginChangeKind::Added => {
                                    assert!(change.fiber.context().fiber().is_some())
                                }
                                PluginChangeKind::Stopping => {
                                    change.fiber.request_dispose();
                                } // Reentrant duplicate request is harmless.
                                PluginChangeKind::Removed => {
                                    assert!(change.fiber.context().fiber().is_none())
                                }
                            }
                            seen.lock().unwrap().push(change);
                            Ok(())
                        })
                        .options(ListenerOptions::global()),
                    )
                    .unwrap();
                    async { Ok::<_, Infallible>(()) }
                },
            ),
            (),
        )
        .unwrap(),
    )
    .await
    .unwrap()
}
async fn empty(root: &Context) -> FiberHandle {
    root.spawn(
        PreparedPlugin::prepare(
            FunctionPlugin::new("announced", |_, _: Arc<()>| async {
                Ok::<_, Infallible>(())
            }),
            (),
        )
        .unwrap(),
    )
    .await
    .unwrap()
}
#[tokio::test]
async fn membership_notifications_are_synchronous_reentrant_and_retired_with_the_observer() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let observer = recorder(&root, seen.clone()).await;
    let child = empty(&root).await;
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .filter(|c| c.fiber.id() == child.id())
            .map(|c| c.kind)
            .collect::<Vec<_>>(),
        vec![PluginChangeKind::Added]
    );
    child.request_dispose();
    child.request_dispose();
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .filter(|c| c.fiber.id() == child.id() && c.kind == PluginChangeKind::Stopping)
            .count(),
        1
    );
    child.dispose().await.unwrap();
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .filter(|c| c.fiber.id() == child.id())
            .map(|c| c.kind)
            .collect::<Vec<_>>(),
        vec![
            PluginChangeKind::Added,
            PluginChangeKind::Stopping,
            PluginChangeKind::Removed
        ]
    );
    observer.dispose().await.unwrap();
    let count = seen.lock().unwrap().len();
    let late = empty(&root).await;
    late.dispose().await.unwrap();
    assert_eq!(seen.lock().unwrap().len(), count);
}
#[tokio::test]
async fn loading_plugin_is_cancelled_before_cleanup_waits_and_before_registry_removal() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let observer = recorder(&root, seen.clone()).await;
    let (send, ready) = tokio::sync::oneshot::channel();
    let send = Arc::new(Mutex::new(Some(send)));
    let (start, started) = tokio::sync::oneshot::channel();
    let start = Arc::new(Mutex::new(Some(start)));
    let (release, finish) = tokio::sync::oneshot::channel();
    let finish = Arc::new(Mutex::new(Some(finish)));
    let target = root.clone();
    let mounting = tokio::spawn(async move {
        target
            .spawn(
                PreparedPlugin::prepare(
                    FunctionPlugin::new(
                        "slow-startup",
                        move |ctx: PluginRunContext, _: Arc<()>| {
                            let signal = ctx.cancellation();
                            let cleanup_signal = signal.clone();
                            let start = start.clone();
                            let finish = finish.clone();
                            ctx.defer("external-startup-cleanup", move || async move {
                                assert!(cleanup_signal.is_cancelled());
                                let receive = finish.lock().unwrap().take().unwrap();
                                start.lock().unwrap().take().unwrap().send(()).unwrap();
                                let _ = receive.await;
                                Ok::<_, Infallible>(())
                            })
                            .unwrap();
                            send.lock()
                                .unwrap()
                                .take()
                                .unwrap()
                                .send((ctx.fiber().unwrap(), signal))
                                .unwrap();
                            async {
                                futures_util::future::pending::<()>().await;
                                Ok::<_, Infallible>(())
                            }
                        },
                    ),
                    (),
                )
                .unwrap(),
            )
            .await
    });
    let (child, signal) = ready.await.unwrap();
    child.request_dispose();
    assert!(signal.is_cancelled());
    started.await.unwrap();
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .any(|c| c.fiber.id() == child.id() && c.kind == PluginChangeKind::Stopping)
    );
    assert!(
        !seen
            .lock()
            .unwrap()
            .iter()
            .any(|c| c.fiber.id() == child.id() && c.kind == PluginChangeKind::Removed)
    );
    release.send(()).unwrap();
    child.dispose().await.unwrap();
    let _ = mounting.await;
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .any(|c| c.fiber.id() == child.id() && c.kind == PluginChangeKind::Removed)
    );
    observer.dispose().await.unwrap();
}
#[tokio::test]
async fn namespace_and_listener_failures_cannot_leak_or_veto_membership() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let observer = recorder(&root, seen.clone()).await;
    let saved = Arc::new(Mutex::new(None));
    let out = saved.clone();
    let failing = root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "failing-observer",
                    move |ctx: PluginRunContext, _: Arc<()>| {
                        ctx.on::<InternalPlugin>(
                            Listener::observer_sync(|_, _| {
                                Err(cordis_rs::CallbackError::new("observer failed"))
                            })
                            .options(ListenerOptions::global().priority(100)),
                        )
                        .unwrap();
                        *out.lock().unwrap() = Some(ctx);
                        async { Ok::<_, Infallible>(()) }
                    },
                ),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let private = root
        .with_event_namespace(root.new_event_namespace())
        .unwrap();
    let hidden = empty(&private).await;
    hidden.dispose().await.unwrap();
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .all(|c| c.fiber.id() != hidden.id())
    );
    let visible = empty(&root).await;
    visible.dispose().await.unwrap();
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .filter(|c| c.fiber.id() == visible.id())
            .count(),
        3
    );
    failing.dispose().await.unwrap();
    observer.dispose().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cleanup_waits_for_the_stop_notifications_synchronous_front_on_another_worker() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let tracked = Arc::new(Mutex::new(None));
    let target = tracked.clone();
    let (start, started) = tokio::sync::oneshot::channel();
    let start = Arc::new(Mutex::new(Some(start)));
    let (release, receive) = std::sync::mpsc::channel();
    let receive = Arc::new(Mutex::new(receive));
    let observer = root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "blocking-stop-observer",
                    move |ctx: PluginRunContext, _: Arc<()>| {
                        let target = target.clone();
                        let start = start.clone();
                        let receive = receive.clone();
                        ctx.on::<InternalPlugin>(
                            Listener::observer_sync(move |_, change: PluginChange| {
                                if change.kind == PluginChangeKind::Stopping
                                    && Some(change.fiber.id()) == *target.lock().unwrap()
                                {
                                    start.lock().unwrap().take().unwrap().send(()).unwrap();
                                    receive.lock().unwrap().recv().unwrap();
                                }
                                Ok(())
                            })
                            .options(ListenerOptions::global()),
                        )
                        .unwrap();
                        async { Ok::<_, Infallible>(()) }
                    },
                ),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let (clean, mut cleaning) = tokio::sync::oneshot::channel();
    let clean = Arc::new(Mutex::new(Some(clean)));
    let child = root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "stop-barrier-target",
                    move |ctx: PluginRunContext, _: Arc<()>| {
                        let clean = clean.clone();
                        ctx.defer("cleanup-start", move || async move {
                            clean.lock().unwrap().take().unwrap().send(()).unwrap();
                            Ok::<_, Infallible>(())
                        })
                        .unwrap();
                        async { Ok::<_, Infallible>(()) }
                    },
                ),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    *tracked.lock().unwrap() = Some(child.id());
    let stopping = child.clone();
    let request = tokio::task::spawn_blocking(move || stopping.request_dispose());
    started.await.unwrap();
    let premature =
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut cleaning).await;
    release.send(()).unwrap(); // Release even when the assertion would fail.
    request.await.unwrap();
    assert!(
        premature.is_err(),
        "cleanup ran before the synchronous notification returned"
    );
    cleaning.await.unwrap();
    child.dispose().await.unwrap();
    observer.dispose().await.unwrap();
}

#[cfg(feature = "loader")]
#[tokio::test]
async fn added_notification_has_the_same_loader_entry_identity_used_by_module_watchers() {
    use cordis_rs::loader::LiveLoader;
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let observed = seen.clone();
    let observer = root
        .plugin(
            FunctionPlugin::new(
                "entry-observer",
                move |ctx: PluginRunContext, _: Arc<()>| {
                    let observed = observed.clone();
                    ctx.on(Listener::<InternalPlugin>::observer_sync(move |_, change| {
                        let entry = change.fiber.entry(); // Sample inside the synchronous Added callback.
                        observed.lock().unwrap().push((change, entry));
                        Ok(())
                    })
                    .options(ListenerOptions::global()))
                        .unwrap();
                    async { Ok::<_, Infallible>(()) }
                },
            ),
            (),
        )
        .await
        .unwrap();
    let saved = Arc::new(Mutex::new(None));
    let out = saved.clone();
    let owner = root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("loader-owner", move |ctx: PluginRunContext, _: Arc<()>| {
                    *out.lock().unwrap() = Some(LiveLoader::owned(&ctx).unwrap());
                    async { Ok::<_, Infallible>(()) }
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let live = saved.lock().unwrap().take().unwrap();
    live.insert(
        "module-row",
        PreparedPlugin::prepare(
            FunctionPlugin::new("contributor", |_, _: Arc<()>| async {
                Ok::<_, Infallible>(())
            }),
            (),
        )
        .unwrap(),
        true,
    )
    .await
    .unwrap();
    let entry = live.entry("module-row").unwrap();
    let fiber = live.fiber("module-row").unwrap();
    let notified = seen
        .lock()
        .unwrap()
        .iter()
        .find(|(c, _)| c.fiber.id() == fiber.id() && c.kind == PluginChangeKind::Added)
        .cloned()
        .unwrap();
    assert_eq!(notified.1, Some(entry));
    owner.dispose().await.unwrap();
    observer.dispose().await.unwrap();
}

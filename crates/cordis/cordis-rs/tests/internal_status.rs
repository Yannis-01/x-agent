use cordis_rs::{
    FiberState, InjectSpec, InternalStatus, Listener, ListenerOptions, PluginRunContext,
    PreparedPlugin, Runtime, Service, StatusChange, UpdateDecision, sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
};

async fn recorder(
    runtime: &Runtime,
    seen: Arc<Mutex<Vec<StatusChange>>>,
) -> cordis_rs::FiberHandle {
    runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "status-recorder",
                    move |ctx: PluginRunContext, _: Arc<()>| {
                        let seen = seen.clone();
                        async move {
                            ctx.on::<InternalStatus>(
                                Listener::observer_sync(move |_, change: StatusChange| {
                                    // Re-enter the runtime while notified: the state/catalog locks must be free.
                                    assert_eq!(
                                        change.fiber.state().revision,
                                        change.current.revision
                                    );
                                    seen.lock().unwrap().push(change);
                                    Ok(())
                                })
                                .options(ListenerOptions::global()),
                            )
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
        .unwrap()
}

#[tokio::test]
async fn committed_transitions_include_old_state_and_terminal_handle_without_duplicate_states() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let listener = recorder(&runtime, seen.clone()).await;
    let fiber = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "keep-config",
                    |ctx: PluginRunContext, _: Arc<u32>| async move {
                        ctx.on_update_decision(|_| async {
                            Ok::<_, Infallible>(UpdateDecision::Keep)
                        })
                        .unwrap();
                        Ok::<_, Infallible>(())
                    },
                ),
                1,
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let initial = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|c| c.current.fiber_id == fiber.id())
        .count();
    let change = fiber.prepare_update::<FunctionPlugin<u32>>(2).unwrap();
    fiber
        .update_prepared(change)
        .await
        .unwrap()
        .into_committed()
        .unwrap();
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .filter(|c| c.current.fiber_id == fiber.id())
            .count(),
        initial
    );
    fiber.dispose().await.unwrap();
    let changes: Vec<_> = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|c| c.current.fiber_id == fiber.id())
        .cloned()
        .collect();
    assert!(initial > 0);
    assert_eq!(changes.last().unwrap().current.state, FiberState::Disposed);
    assert!(changes.last().unwrap().fiber.context().fiber().is_none());
    assert!(changes.iter().all(|c| c.previous != c.current.state));
    for pair in changes.windows(2) {
        assert_eq!(pair[0].current.state, pair[1].previous);
        assert!(pair[0].current.revision < pair[1].current.revision);
    }
    listener.dispose().await.unwrap();
    let count = seen.lock().unwrap().len();
    let other = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("after-listener", |_, _: Arc<()>| async {
                    Ok::<_, Infallible>(())
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    other.dispose().await.unwrap();
    assert_eq!(seen.lock().unwrap().len(), count);
}

struct Dependency;
impl Service for Dependency {
    const NAME: &'static str = "status.dependency";
}

#[tokio::test]
async fn pending_activation_dependency_loss_and_apply_failure_are_notified() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let listener = recorder(&runtime, seen.clone()).await;
    let consumer = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("needs-dependency", |_, _: Arc<()>| async {
                    Ok::<_, Infallible>(())
                })
                .inject(InjectSpec::none().require::<Dependency>()),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(consumer.state().state, FiberState::Pending);
    let provider = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "dependency",
                    |ctx: PluginRunContext, _: Arc<()>| async move {
                        ctx.provide(Arc::new(Dependency)).unwrap();
                        Ok::<_, Infallible>(())
                    },
                ),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(consumer.settle().await.unwrap().state, FiberState::Active);
    provider.dispose().await.unwrap();
    assert_eq!(consumer.settle().await.unwrap().state, FiberState::Pending);
    consumer.dispose().await.unwrap();
    let failed = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("fails-apply", |_, _: Arc<()>| async {
                    Err::<(), _>(std::io::Error::other("failed"))
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    failed.dispose().await.unwrap();
    {
        let changes = seen.lock().unwrap();
        assert!(
            changes
                .iter()
                .any(|c| c.current.fiber_id == consumer.id()
                    && c.current.state == FiberState::Active)
        );
        assert!(changes.iter().any(|c| c.current.fiber_id == consumer.id()
            && c.previous == FiberState::Unloading
            && c.current.state == FiberState::Pending));
        assert!(changes.iter().any(|c| c.current.fiber_id == failed.id()
            && c.current.state == FiberState::Failed
            && c.current.failure.is_some()));
    }
    listener.dispose().await.unwrap();
}

#[tokio::test]
async fn listener_errors_and_panics_do_not_break_lifecycle_or_later_listeners() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let bad = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "bad-status-listener",
                    |ctx: PluginRunContext, _: Arc<()>| async move {
                        ctx.on::<InternalStatus>(
                            Listener::observer_sync(|_, _| {
                                Err(cordis_rs::CallbackError::new("listener failed"))
                            })
                            .options(ListenerOptions::global()),
                        )
                        .unwrap();
                        ctx.on::<InternalStatus>(
                            Listener::observer_sync(|_, _| panic!("listener panic"))
                                .options(ListenerOptions::global()),
                        )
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
    let seen = Arc::new(Mutex::new(Vec::new()));
    let listener = recorder(&runtime, seen.clone()).await;
    let fiber = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("healthy", |_, _: Arc<()>| async { Ok::<_, Infallible>(()) }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(fiber.state().state, FiberState::Active);
    fiber.dispose().await.unwrap();
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .any(|c| c.current.fiber_id == fiber.id() && c.current.state == FiberState::Disposed)
    );
    bad.dispose().await.unwrap();
    listener.dispose().await.unwrap();
}

#[tokio::test]
async fn async_listeners_keep_the_notified_snapshot_after_the_instance_moves_on() {
    use tokio::sync::Notify;
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let gate = Arc::new(Notify::new());
    let done = Arc::new(Notify::new());
    let observed = Arc::new(Mutex::new(None));
    let (release, complete, output) = (gate.clone(), done.clone(), observed.clone());
    let listener = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "async-status-listener",
                    move |ctx: PluginRunContext, _: Arc<()>| {
                        let (release, complete, output) =
                            (release.clone(), complete.clone(), output.clone());
                        async move {
                            ctx.on::<InternalStatus>(
                                Listener::observer(move |_, change: StatusChange| {
                                    let (release, complete, output) =
                                        (release.clone(), complete.clone(), output.clone());
                                    async move {
                                        if change.current.plugin_name.as_ref() == "async-target"
                                            && change.current.state == FiberState::Active
                                        {
                                            release.notified().await;
                                            *output.lock().unwrap() = Some((
                                                change.current.state,
                                                change.fiber.state().state,
                                            ));
                                            complete.notify_one();
                                        }
                                        Ok(())
                                    }
                                })
                                .options(ListenerOptions::global()),
                            )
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
    let fiber = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("async-target", |_, _: Arc<()>| async {
                    Ok::<_, Infallible>(())
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    fiber.dispose().await.unwrap();
    gate.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(4), done.notified())
        .await
        .unwrap();
    assert_eq!(
        *observed.lock().unwrap(),
        Some((FiberState::Active, FiberState::Disposed))
    );
    listener.dispose().await.unwrap();
}

#[tokio::test]
async fn status_notifications_follow_the_originating_event_namespace_and_runtime() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root_seen = Arc::new(Mutex::new(Vec::new()));
    let listener = recorder(&runtime, root_seen.clone()).await;
    let namespaced = runtime
        .context()
        .with_event_namespace(runtime.context().new_event_namespace())
        .unwrap();
    let fiber = namespaced
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("private-target", |_, _: Arc<()>| async {
                    Ok::<_, Infallible>(())
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    fiber.dispose().await.unwrap();
    let other = Runtime::new(tokio::runtime::Handle::current());
    let foreign = other
        .context()
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("foreign-target", |_, _: Arc<()>| async {
                    Ok::<_, Infallible>(())
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    foreign.dispose().await.unwrap();
    assert!(
        root_seen
            .lock()
            .unwrap()
            .iter()
            .all(|c| c.current.fiber_id != fiber.id() && c.current.fiber_id != foreign.id())
    );
    listener.dispose().await.unwrap();
}

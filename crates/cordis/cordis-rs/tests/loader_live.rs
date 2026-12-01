#![cfg(feature = "loader")]
use cordis_rs::{
    FiberState, InjectSpec, LifecycleError, Plugin, PluginRunContext, PreparedPlugin, Runtime,
    UpdateOutcome,
    loader::{LiveLoader, LiveLoaderError, LivePrepareError},
    sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    io,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::{Notify, oneshot};

const LIMIT: Duration = Duration::from_secs(4);
async fn owner(runtime: &Runtime) -> (cordis_rs::FiberHandle, PluginRunContext, LiveLoader) {
    let (send, receive) = oneshot::channel();
    let send = Mutex::new(Some(send));
    let parent = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("live-owner", move |scope: PluginRunContext, _: Arc<()>| {
                    send.lock().unwrap().take().unwrap().send(scope).ok();
                    async { Ok::<_, Infallible>(()) }
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let scope = receive.await.unwrap();
    let loader = LiveLoader::owned(&scope).unwrap();
    (parent, scope, loader)
}
struct Fixture {
    applied: Arc<Mutex<Vec<u32>>>,
    cleaned: Arc<AtomicUsize>,
    veto: bool,
}
impl Plugin for Fixture {
    type Config = u32;
    type Input = u32;
    type PrepareError = io::Error;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "live-fixture"
    }
    fn prepare(&self, value: u32) -> Result<u32, io::Error> {
        if value == 13 {
            Err(io::Error::other("bad configuration"))
        } else {
            Ok(value)
        }
    }
    fn inject(&self, _: &u32) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, scope: PluginRunContext, value: &u32) -> Result<(), io::Error> {
        let cleaned = self.cleaned.clone();
        scope
            .defer_sync("fixture", move || {
                cleaned.fetch_add(1, Ordering::SeqCst);
                Ok::<_, Infallible>(())
            })
            .unwrap();
        if self.veto {
            scope
                .on_update(|_| async { Err::<(), _>(io::Error::other("keep old")) })
                .unwrap();
        }
        self.applied.lock().unwrap().push(*value);
        if *value == 42 {
            Err(io::Error::other("apply failure"))
        } else {
            Ok(())
        }
    }
}
fn fixture(
    applied: &Arc<Mutex<Vec<u32>>>,
    cleaned: &Arc<AtomicUsize>,
    value: u32,
) -> PreparedPlugin<Fixture> {
    PreparedPlugin::prepare(
        Fixture {
            applied: applied.clone(),
            cleaned: cleaned.clone(),
            veto: false,
        },
        value,
    )
    .unwrap()
}

struct ReloadFromCallback;
#[derive(Clone, Copy)]
enum CallbackAction {
    Update,
    Restart,
    Disable,
}
impl cordis_rs::Event for ReloadFromCallback {
    const NAME: &'static str = "live-loader.reload-from-callback";
    type Args = CallbackAction;
    type Output = ();
}

struct UpdatingListener {
    loader: LiveLoader,
    applied: Arc<Mutex<Vec<u32>>>,
}
impl Plugin for UpdatingListener {
    type Config = u32;
    type Input = u32;
    type PrepareError = Infallible;
    type ApplyError = Infallible;
    fn name(&self) -> &str {
        "live-updating-listener"
    }
    fn prepare(&self, config: u32) -> Result<u32, Infallible> {
        Ok(config)
    }
    fn inject(&self, _: &u32) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, scope: PluginRunContext, value: &u32) -> Result<(), Infallible> {
        self.applied.lock().unwrap().push(*value);
        let loader = self.loader.clone();
        scope
            .on::<ReloadFromCallback>(
                cordis_rs::Listener::observer(move |_, action| {
                    let loader = loader.clone();
                    async move {
                        let entry = loader.get("self").unwrap();
                        match action {
                            CallbackAction::Update => {
                                let update = loader
                                    .prepare_update::<UpdatingListener>("self", entry.revision, 2)
                                    .unwrap();
                                assert!(matches!(
                                    loader.update_prepared(update).await,
                                    Err(LiveLoaderError::Update(
                                        cordis_rs::UpdateError::OutcomeUnknown(
                                            LifecycleError::RecursiveWait
                                        )
                                    ))
                                ));
                            }
                            CallbackAction::Restart => assert!(matches!(
                                loader.restart("self", entry.revision).await,
                                Err(LiveLoaderError::OutcomeUnknown(
                                    LifecycleError::RecursiveWait
                                ))
                            )),
                            CallbackAction::Disable => assert!(matches!(
                                loader.disable("self", entry.revision).await,
                                Err(LiveLoaderError::OutcomeUnknown(
                                    LifecycleError::RecursiveWait
                                ))
                            )),
                        }
                        Ok(())
                    }
                })
                .options(cordis_rs::ListenerOptions::global()),
            )
            .unwrap();
        Ok(())
    }
}

#[tokio::test]
async fn unknown_native_update_is_refreshed_before_reusing_the_committed_saved_configuration() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, _, loader) = owner(&runtime).await;
    let applied = Arc::new(Mutex::new(Vec::new()));
    loader
        .insert(
            "self",
            PreparedPlugin::prepare(
                UpdatingListener {
                    loader: loader.clone(),
                    applied: applied.clone(),
                },
                1,
            )
            .unwrap(),
            true,
        )
        .await
        .unwrap();
    tokio::time::timeout(
        LIMIT,
        runtime.context().notify_serial::<ReloadFromCallback>(
            cordis_rs::EventRouting::GlobalOnly,
            CallbackAction::Update,
        ),
    )
    .await
    .unwrap()
    .unwrap();
    let uncertain = loader.get("self").unwrap();
    assert!(uncertain.needs_refresh);
    assert!(matches!(
        loader.prepare_update::<UpdatingListener>("self", uncertain.revision, 3),
        Err(LivePrepareError::Control(LiveLoaderError::Uncertain))
    ));
    let refreshed = tokio::time::timeout(LIMIT, loader.refresh("self"))
        .await
        .unwrap()
        .unwrap();
    assert!(!refreshed.needs_refresh);
    assert_eq!(refreshed.fiber.unwrap().state, FiberState::Active);
    let disabled = loader
        .disable("self", refreshed.revision)
        .await
        .unwrap()
        .entry;
    loader.enable("self", disabled.revision).await.unwrap();
    assert_eq!(*applied.lock().unwrap(), vec![1, 2, 2]);
    parent.dispose().await.unwrap();
    assert!(runtime.context().registry().is_empty());
}

#[tokio::test]
async fn interrupted_restart_advances_revision_and_refresh_waits_for_the_new_generation() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, _, loader) = owner(&runtime).await;
    let applied = Arc::new(Mutex::new(Vec::new()));
    let first = loader
        .insert(
            "self",
            PreparedPlugin::prepare(
                UpdatingListener {
                    loader: loader.clone(),
                    applied: applied.clone(),
                },
                1,
            )
            .unwrap(),
            true,
        )
        .await
        .unwrap();
    tokio::time::timeout(
        LIMIT,
        runtime.context().notify_serial::<ReloadFromCallback>(
            cordis_rs::EventRouting::GlobalOnly,
            CallbackAction::Restart,
        ),
    )
    .await
    .unwrap()
    .unwrap();
    let uncertain = loader.get("self").unwrap();
    assert!(uncertain.revision > first.revision);
    assert!(uncertain.needs_refresh);
    let refreshed = tokio::time::timeout(LIMIT, loader.refresh("self"))
        .await
        .unwrap()
        .unwrap();
    assert!(!refreshed.needs_refresh);
    let current = refreshed.fiber.unwrap();
    assert_eq!(current.state, FiberState::Active);
    assert_ne!(current.generation_id, first.fiber.unwrap().generation_id);
    assert_eq!(*applied.lock().unwrap(), vec![1, 1]);
    parent.dispose().await.unwrap();
}

#[tokio::test]
async fn interrupted_disable_can_be_confirmed_and_finished_without_losing_the_saved_entry() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, _, loader) = owner(&runtime).await;
    let applied = Arc::new(Mutex::new(Vec::new()));
    let first = loader
        .insert(
            "self",
            PreparedPlugin::prepare(
                UpdatingListener {
                    loader: loader.clone(),
                    applied: applied.clone(),
                },
                1,
            )
            .unwrap(),
            true,
        )
        .await
        .unwrap();
    tokio::time::timeout(
        LIMIT,
        runtime.context().notify_serial::<ReloadFromCallback>(
            cordis_rs::EventRouting::GlobalOnly,
            CallbackAction::Disable,
        ),
    )
    .await
    .unwrap()
    .unwrap();
    let uncertain = loader.get("self").unwrap();
    assert!(uncertain.revision > first.revision);
    assert!(uncertain.needs_refresh);
    let refreshed = tokio::time::timeout(LIMIT, loader.refresh("self"))
        .await
        .unwrap()
        .unwrap();
    assert!(!refreshed.needs_refresh);
    assert_eq!(refreshed.fiber.unwrap().state, FiberState::Disposed);
    let disabled = loader.disable("self", refreshed.revision).await.unwrap();
    assert!(!disabled.entry.enabled);
    assert!(disabled.cleanup.unwrap().cleanup_failures.is_empty());
    loader
        .enable("self", disabled.entry.revision)
        .await
        .unwrap();
    assert_eq!(*applied.lock().unwrap(), vec![1, 1]);
    parent.dispose().await.unwrap();
}

#[tokio::test]
async fn live_entries_keep_configuration_and_identity_across_update_disable_and_enable() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, _, loader) = owner(&runtime).await;
    let applied = Arc::new(Mutex::new(Vec::new()));
    let cleaned = Arc::new(AtomicUsize::new(0));
    let entry = loader
        .insert("tool", fixture(&applied, &cleaned, 1), true)
        .await
        .unwrap();
    let first = entry.fiber.unwrap().fiber_id;
    let identity = runtime
        .context()
        .registry()
        .get(first)
        .unwrap()
        .plugin_identity();
    let updated = loader
        .update::<Fixture>("tool", entry.revision, 2)
        .await
        .unwrap();
    assert!(matches!(updated.update, Some(UpdateOutcome::Committed(_))));
    assert_eq!(updated.entry.fiber.as_ref().unwrap().fiber_id, first);
    let disabled = loader
        .disable("tool", updated.entry.revision)
        .await
        .unwrap();
    assert!(!disabled.entry.enabled);
    assert!(disabled.cleanup.unwrap().cleanup_failures.is_empty());
    let updated = loader
        .update::<Fixture>("tool", disabled.entry.revision, 3)
        .await
        .unwrap();
    assert!(updated.update.is_none());
    let enabled = loader.enable("tool", updated.entry.revision).await.unwrap();
    let second = enabled.fiber.as_ref().unwrap().fiber_id;
    assert_ne!(first, second);
    assert_eq!(
        runtime
            .context()
            .registry()
            .get(second)
            .unwrap()
            .plugin_identity(),
        identity
    );
    let restarted = loader.restart("tool", enabled.revision).await.unwrap();
    assert_eq!(restarted.fiber.unwrap().fiber_id, second);
    assert_eq!(*applied.lock().unwrap(), [1, 2, 3, 3]);
    let report = loader
        .remove("tool", restarted.revision)
        .await
        .unwrap()
        .unwrap();
    assert!(report.cleanup_failures.is_empty());
    assert!(loader.entries().is_empty());
    assert_eq!(cleaned.load(Ordering::SeqCst), 4);
    parent.dispose().await.unwrap();
    assert!(runtime.context().registry().is_empty());
}

#[tokio::test]
async fn stale_requests_cannot_target_a_recreated_disabled_entry_with_the_same_key() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, _, loader) = owner(&runtime).await;
    let applied = Arc::new(Mutex::new(Vec::new()));
    let cleaned = Arc::new(AtomicUsize::new(0));
    let old = loader
        .insert("key", fixture(&applied, &cleaned, 1), false)
        .await
        .unwrap();
    let candidate = loader
        .prepare_update::<Fixture>("key", old.revision, 8)
        .unwrap();
    loader.remove("key", old.revision).await.unwrap();
    let new = loader
        .insert("key", fixture(&applied, &cleaned, 2), false)
        .await
        .unwrap();
    assert!(new.revision > old.revision);
    assert!(matches!(
        loader.update_prepared(candidate).await,
        Err(LiveLoaderError::Conflict { .. })
    ));
    assert!(matches!(
        loader.remove("key", old.revision).await,
        Err(LiveLoaderError::Conflict { .. })
    ));
    loader.enable("key", new.revision).await.unwrap();
    assert_eq!(*applied.lock().unwrap(), [2]);
    parent.dispose().await.unwrap();
}

#[tokio::test]
async fn preparation_failure_and_native_veto_preserve_saved_configuration() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, _, loader) = owner(&runtime).await;
    let applied = Arc::new(Mutex::new(Vec::new()));
    let cleaned = Arc::new(AtomicUsize::new(0));
    let plugin = Fixture {
        applied: applied.clone(),
        cleaned: cleaned.clone(),
        veto: true,
    };
    let entry = loader
        .insert("key", PreparedPlugin::prepare(plugin, 1).unwrap(), true)
        .await
        .unwrap();
    assert!(matches!(
        loader.prepare_update::<Fixture>("key", entry.revision, 13),
        Err(LivePrepareError::Configuration(_))
    ));
    let result = loader
        .update_prepared(
            loader
                .prepare_update::<Fixture>("key", entry.revision, 2)
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(matches!(result.update, Some(UpdateOutcome::Vetoed(_))));
    assert_eq!(result.entry.revision, entry.revision);
    let stopped = loader.disable("key", entry.revision).await.unwrap();
    loader.enable("key", stopped.entry.revision).await.unwrap();
    assert_eq!(*applied.lock().unwrap(), [1, 1]);
    parent.dispose().await.unwrap();
}

#[tokio::test]
async fn failed_apply_is_visible_and_can_be_reconfigured_without_changing_definition() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, _, loader) = owner(&runtime).await;
    let applied = Arc::new(Mutex::new(Vec::new()));
    let cleaned = Arc::new(AtomicUsize::new(0));
    let failed = loader
        .insert("key", fixture(&applied, &cleaned, 42), true)
        .await
        .unwrap();
    assert_eq!(failed.fiber.as_ref().unwrap().state, FiberState::Failed);
    assert_eq!(cleaned.load(Ordering::SeqCst), 1);
    let update = loader
        .prepare_update::<Fixture>("key", failed.revision, 7)
        .unwrap();
    let active = loader.update_prepared(update).await.unwrap().entry;
    assert_eq!(active.fiber.unwrap().state, FiberState::Active);
    parent.dispose().await.unwrap();
    assert_eq!(cleaned.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn competing_candidates_commit_once_and_cannot_cross_loaders() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, scope, loader) = owner(&runtime).await;
    let other = LiveLoader::owned(&scope).unwrap();
    let applied = Arc::new(Mutex::new(Vec::new()));
    let cleaned = Arc::new(AtomicUsize::new(0));
    let entry = loader
        .insert("key", fixture(&applied, &cleaned, 1), true)
        .await
        .unwrap();
    let wrong = loader
        .prepare_update::<Fixture>("key", entry.revision, 4)
        .unwrap();
    assert!(matches!(
        other.update_prepared(wrong).await,
        Err(LiveLoaderError::WrongLoader)
    ));
    let first = loader
        .prepare_update::<Fixture>("key", entry.revision, 2)
        .unwrap();
    let second = loader
        .prepare_update::<Fixture>("key", entry.revision, 3)
        .unwrap();
    let (a, b) = tokio::join!(
        loader.update_prepared(first),
        loader.update_prepared(second)
    );
    assert!(a.is_ok());
    assert!(matches!(b, Err(LiveLoaderError::Conflict { .. })));
    assert_eq!(*applied.lock().unwrap(), [1, 2]);
    parent.dispose().await.unwrap();
}

#[tokio::test]
async fn accepted_insert_survives_cancelled_wait_and_remains_owned_by_the_parent() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, _, loader) = owner(&runtime).await;
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let cleaned = Arc::new(AtomicUsize::new(0));
    let (start, resume, count) = (entered.clone(), release.clone(), cleaned.clone());
    let plugin = FunctionPlugin::new("slow-start", move |scope: PluginRunContext, _: Arc<()>| {
        let (start, resume, count) = (start.clone(), resume.clone(), count.clone());
        async move {
            scope
                .defer_sync("owned", move || {
                    count.fetch_add(1, Ordering::SeqCst);
                    Ok::<_, Infallible>(())
                })
                .unwrap();
            start.notify_one();
            resume.notified().await;
            Ok::<_, Infallible>(())
        }
    });
    let control = loader.clone();
    let task = tokio::spawn(async move {
        control
            .insert("slow", PreparedPlugin::prepare(plugin, ()).unwrap(), true)
            .await
    });
    tokio::time::timeout(LIMIT, entered.notified())
        .await
        .unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    release.notify_one();
    tokio::time::timeout(LIMIT, async {
        while loader.get("slow").is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    tokio::time::timeout(LIMIT, parent.dispose())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cleaned.load(Ordering::SeqCst), 1);
    assert!(runtime.context().registry().is_empty());
    assert!(loader.entries().is_empty());
    assert!(loader.close().await.unwrap().is_empty());
}

#[tokio::test]
async fn recursive_loader_mutation_from_apply_returns_an_error_instead_of_waiting_forever() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, _, loader) = owner(&runtime).await;
    let nested = loader.clone();
    let called = Arc::new(AtomicUsize::new(0));
    let count = called.clone();
    let plugin = FunctionPlugin::new("recursive", move |_: PluginRunContext, _: Arc<()>| {
        let nested = nested.clone();
        let count = count.clone();
        async move {
            assert!(matches!(
                nested.close().await,
                Err(LiveLoaderError::RequestRejected(
                    LifecycleError::RecursiveWait
                ))
            ));
            count.fetch_add(1, Ordering::SeqCst);
            Ok::<_, Infallible>(())
        }
    });
    let result = tokio::time::timeout(
        LIMIT,
        loader.insert(
            "recursive",
            PreparedPlugin::prepare(plugin, ()).unwrap(),
            true,
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(result.fiber.unwrap().state, FiberState::Active);
    assert_eq!(called.load(Ordering::SeqCst), 1);
    parent.dispose().await.unwrap();
}

struct LocalConfig;
impl Plugin for LocalConfig {
    type Config = Rc<u32>;
    type Input = u32;
    type PrepareError = Infallible;
    type ApplyError = Infallible;
    fn name(&self) -> &str {
        "local-config"
    }
    fn prepare(&self, c: Rc<u32>) -> Result<u32, Infallible> {
        Ok(*c)
    }
    fn inject(&self, _: &u32) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, _: PluginRunContext, _: &u32) -> Result<(), Infallible> {
        Ok(())
    }
}
#[tokio::test]
async fn non_send_raw_configuration_is_prepared_before_crossing_the_worker_boundary() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, _, loader) = owner(&runtime).await;
    let entry = loader
        .insert(
            "local",
            PreparedPlugin::prepare(LocalConfig, Rc::new(1)).unwrap(),
            false,
        )
        .await
        .unwrap();
    let change = loader
        .prepare_update::<LocalConfig>("local", entry.revision, Rc::new(2))
        .unwrap();
    fn require_send<T: Send>(_: &T) {}
    require_send(&change);
    let control = loader.clone();
    let outcome = tokio::spawn(async move { control.update_prepared(change).await })
        .await
        .unwrap()
        .unwrap();
    loader
        .enable("local", outcome.entry.revision)
        .await
        .unwrap();
    parent.dispose().await.unwrap();
}

#[tokio::test]
async fn close_requests_every_entry_before_waiting_for_a_provider() {
    struct Store;
    impl cordis_rs::Service for Store {
        const NAME: &'static str = "live.close.store";
    }
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, _, loader) = owner(&runtime).await;
    let held = Arc::new(Mutex::new(None::<cordis_rs::ServiceLease<Store>>));
    let count = Arc::new(AtomicUsize::new(0));
    let provider_count = count.clone();
    let provider = FunctionPlugin::new("provider", move |scope: PluginRunContext, _: Arc<()>| {
        let count = provider_count.clone();
        async move {
            scope.provide(Arc::new(Store)).unwrap();
            scope
                .defer_sync("provider", move || {
                    count.fetch_add(1, Ordering::SeqCst);
                    Ok::<_, Infallible>(())
                })
                .unwrap();
            Ok::<_, Infallible>(())
        }
    });
    loader
        .insert(
            "a-provider",
            PreparedPlugin::prepare(provider, ()).unwrap(),
            true,
        )
        .await
        .unwrap();
    *held.lock().unwrap() = Some(runtime.context().lease::<Store>().unwrap());
    let consumer = FunctionPlugin::new("consumer", move |scope: PluginRunContext, _: Arc<()>| {
        let held = held.clone();
        async move {
            scope
                .defer_sync("consumer", move || {
                    drop(held.lock().unwrap().take());
                    Ok::<_, Infallible>(())
                })
                .unwrap();
            Ok::<_, Infallible>(())
        }
    });
    loader
        .insert(
            "z-consumer",
            PreparedPlugin::prepare(consumer, ()).unwrap(),
            true,
        )
        .await
        .unwrap();
    let reports = tokio::time::timeout(LIMIT, loader.close())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reports.len(), 2);
    assert!(
        reports
            .iter()
            .all(|r| r.as_ref().unwrap().cleanup_failures.is_empty())
    );
    assert_eq!(count.load(Ordering::SeqCst), 1);
    parent.dispose().await.unwrap();
}

#[tokio::test]
async fn parent_shutdown_cancels_an_apply_that_is_still_in_progress() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, _, loader) = owner(&runtime).await;
    let entered = Arc::new(Notify::new());
    let started = entered.clone();
    let cleaned = Arc::new(AtomicUsize::new(0));
    let count = cleaned.clone();
    let plugin = FunctionPlugin::new(
        "blocked-apply",
        move |scope: PluginRunContext, _: Arc<()>| {
            let started = started.clone();
            let count = count.clone();
            async move {
                scope
                    .defer_sync("blocked", move || {
                        count.fetch_add(1, Ordering::SeqCst);
                        Ok::<_, Infallible>(())
                    })
                    .unwrap();
                started.notify_one();
                std::future::pending::<()>().await;
                Ok::<_, Infallible>(())
            }
        },
    );
    let control = loader.clone();
    let inserting = tokio::spawn(async move {
        control
            .insert(
                "blocked",
                PreparedPlugin::prepare(plugin, ()).unwrap(),
                true,
            )
            .await
    });
    tokio::time::timeout(LIMIT, entered.notified())
        .await
        .unwrap();
    tokio::time::timeout(LIMIT, parent.dispose())
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(LIMIT, inserting)
        .await
        .unwrap()
        .unwrap()
        .ok();
    assert_eq!(cleaned.load(Ordering::SeqCst), 1);
    assert!(runtime.context().registry().is_empty());
    assert!(loader.entries().is_empty());
}

#[tokio::test]
async fn cancelling_update_wait_does_not_lose_the_committed_configuration() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, _, loader) = owner(&runtime).await;
    let entered = Arc::new(Notify::new());
    let released = Arc::new(Notify::new());
    let values = Arc::new(Mutex::new(Vec::new()));
    let (start, resume, seen) = (entered.clone(), released.clone(), values.clone());
    let plugin = FunctionPlugin::new(
        "update-cancel",
        move |scope: PluginRunContext, value: Arc<u32>| {
            let (start, resume, seen) = (start.clone(), resume.clone(), seen.clone());
            async move {
                scope
                    .on_update(move |_| {
                        let (start, resume) = (start.clone(), resume.clone());
                        async move {
                            start.notify_one();
                            resume.notified().await;
                            Ok::<_, Infallible>(())
                        }
                    })
                    .unwrap();
                seen.lock().unwrap().push(*value);
                Ok::<_, Infallible>(())
            }
        },
    );
    let entry = loader
        .insert("key", PreparedPlugin::prepare(plugin, 1).unwrap(), true)
        .await
        .unwrap();
    let change = loader
        .prepare_update::<FunctionPlugin<u32>>("key", entry.revision, 2)
        .unwrap();
    let control = loader.clone();
    let updating = tokio::spawn(async move { control.update_prepared(change).await });
    tokio::time::timeout(LIMIT, entered.notified())
        .await
        .unwrap();
    updating.abort();
    assert!(updating.await.unwrap_err().is_cancelled());
    released.notify_one();
    let updated = tokio::time::timeout(LIMIT, async {
        loop {
            let current = loader.get("key").unwrap();
            if current.revision > entry.revision {
                break current;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let stopped = loader.disable("key", updated.revision).await.unwrap();
    loader.enable("key", stopped.entry.revision).await.unwrap();
    assert_eq!(*values.lock().unwrap(), [1, 2, 2]);
    parent.dispose().await.unwrap();
}

#[tokio::test]
async fn cleanup_failure_is_reported_without_skipping_the_other_entries() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, _, loader) = owner(&runtime).await;
    let count = Arc::new(AtomicUsize::new(0));
    for (key, fails) in [("a", true), ("b", false)] {
        let count = count.clone();
        let plugin = FunctionPlugin::new(key, move |scope: PluginRunContext, _: Arc<()>| {
            let count = count.clone();
            async move {
                scope
                    .defer_sync("cleanup", move || {
                        count.fetch_add(1, Ordering::SeqCst);
                        if fails {
                            Err(io::Error::other("expected cleanup failure"))
                        } else {
                            Ok(())
                        }
                    })
                    .unwrap();
                Ok::<_, Infallible>(())
            }
        });
        loader
            .insert(key, PreparedPlugin::prepare(plugin, ()).unwrap(), true)
            .await
            .unwrap();
    }
    let reports = loader.close().await.unwrap();
    assert_eq!(reports.len(), 2);
    assert_eq!(
        reports
            .iter()
            .map(|r| r.as_ref().unwrap().cleanup_failures.len())
            .sum::<usize>(),
        1
    );
    assert_eq!(count.load(Ordering::SeqCst), 2);
    assert!(loader.entries().is_empty());
    parent.dispose().await.unwrap();
}

#[tokio::test]
async fn a_configuration_for_another_plugin_type_is_rejected_for_running_and_disabled_entries() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, _, loader) = owner(&runtime).await;
    let applied = Arc::new(Mutex::new(Vec::new()));
    let cleaned = Arc::new(AtomicUsize::new(0));
    for enabled in [false, true] {
        let key = if enabled { "running" } else { "disabled" };
        let entry = loader
            .insert(key, fixture(&applied, &cleaned, 1), enabled)
            .await
            .unwrap();
        assert!(matches!(
            loader.prepare_update::<LocalConfig>(key, entry.revision, Rc::new(2)),
            Err(LivePrepareError::Configuration(
                cordis_rs::UpdatePreparationError::WrongPluginType
            ))
        ));
    }
    parent.dispose().await.unwrap();
}

#[tokio::test]
async fn a_rejected_prepared_value_with_a_panicking_destructor_does_not_stop_the_loader() {
    struct Input(bool);
    impl Drop for Input {
        fn drop(&mut self) {
            if self.0 {
                panic!("expected rejected input destructor panic");
            }
        }
    }
    struct Definition;
    impl Plugin for Definition {
        type Config = bool;
        type Input = Input;
        type PrepareError = Infallible;
        type ApplyError = Infallible;
        fn name(&self) -> &str {
            "drop-check"
        }
        fn prepare(&self, c: bool) -> Result<Input, Infallible> {
            Ok(Input(c))
        }
        fn inject(&self, _: &Input) -> InjectSpec {
            InjectSpec::none()
        }
        async fn apply(&self, _: PluginRunContext, _: &Input) -> Result<(), Infallible> {
            Ok(())
        }
    }
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, _, loader) = owner(&runtime).await;
    loader
        .insert(
            "same",
            PreparedPlugin::prepare(Definition, false).unwrap(),
            false,
        )
        .await
        .unwrap();
    assert!(matches!(
        loader
            .insert(
                "same",
                PreparedPlugin::prepare(Definition, true).unwrap(),
                false
            )
            .await,
        Err(LiveLoaderError::Duplicate(_))
    ));
    loader
        .insert(
            "other",
            PreparedPlugin::prepare(Definition, false).unwrap(),
            false,
        )
        .await
        .unwrap();
    assert_eq!(loader.entries().len(), 2);
    parent.dispose().await.unwrap();
}

#[tokio::test]
async fn pending_entries_resume_when_the_dependency_returns_and_keep_their_updated_configuration() {
    struct Store;
    impl cordis_rs::Service for Store {
        const NAME: &'static str = "live.pending.store";
    }
    struct Dependent(Arc<Mutex<Vec<u32>>>);
    impl Plugin for Dependent {
        type Config = u32;
        type Input = u32;
        type PrepareError = Infallible;
        type ApplyError = Infallible;
        fn name(&self) -> &str {
            "live-dependent"
        }
        fn prepare(&self, c: u32) -> Result<u32, Infallible> {
            Ok(c)
        }
        fn inject(&self, _: &u32) -> InjectSpec {
            InjectSpec::none().require::<Store>()
        }
        async fn apply(&self, _: PluginRunContext, input: &u32) -> Result<(), Infallible> {
            self.0.lock().unwrap().push(*input);
            Ok(())
        }
    }
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, _, loader) = owner(&runtime).await;
    let values = Arc::new(Mutex::new(Vec::new()));
    let pending = loader
        .insert(
            "dependent",
            PreparedPlugin::prepare(Dependent(values.clone()), 1).unwrap(),
            true,
        )
        .await
        .unwrap();
    assert_eq!(pending.fiber.as_ref().unwrap().state, FiberState::Pending);
    let changed = loader
        .update_prepared(
            loader
                .prepare_update::<Dependent>("dependent", pending.revision, 2)
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(changed.entry.fiber.unwrap().state, FiberState::Pending);
    let provider = FunctionPlugin::new("store", |scope: PluginRunContext, _: Arc<()>| async move {
        scope.provide(Arc::new(Store)).unwrap();
        Ok::<_, Infallible>(())
    });
    let provider = runtime
        .context()
        .spawn(PreparedPlugin::prepare(provider, ()).unwrap())
        .await
        .unwrap();
    tokio::time::timeout(LIMIT, async {
        while loader.get("dependent").unwrap().fiber.unwrap().state != FiberState::Active {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(*values.lock().unwrap(), [2]);
    provider.dispose().await.unwrap();
    parent.dispose().await.unwrap();
}

#[tokio::test]
async fn a_vetoed_configuration_with_a_panicking_destructor_does_not_kill_the_worker() {
    struct Input {
        fails: bool,
        dropped: Arc<AtomicUsize>,
    }
    impl Drop for Input {
        fn drop(&mut self) {
            if self.fails {
                self.dropped.fetch_add(1, Ordering::SeqCst);
                panic!("expected vetoed input destructor panic");
            }
        }
    }
    struct Definition(Arc<AtomicUsize>);
    impl Plugin for Definition {
        type Config = bool;
        type Input = Input;
        type PrepareError = Infallible;
        type ApplyError = Infallible;
        fn name(&self) -> &str {
            "veto-drop"
        }
        fn prepare(&self, fails: bool) -> Result<Input, Infallible> {
            Ok(Input {
                fails,
                dropped: self.0.clone(),
            })
        }
        fn inject(&self, _: &Input) -> InjectSpec {
            InjectSpec::none()
        }
        async fn apply(&self, scope: PluginRunContext, _: &Input) -> Result<(), Infallible> {
            scope
                .on_update(|_| async { Err::<(), _>(io::Error::other("veto")) })
                .unwrap();
            Ok(())
        }
    }
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, _, loader) = owner(&runtime).await;
    let dropped = Arc::new(AtomicUsize::new(0));
    let entry = loader
        .insert(
            "first",
            PreparedPlugin::prepare(Definition(dropped.clone()), false).unwrap(),
            true,
        )
        .await
        .unwrap();
    let change = loader
        .prepare_update::<Definition>("first", entry.revision, true)
        .unwrap();
    let outcome = loader.update_prepared(change).await.unwrap();
    assert!(matches!(outcome.update, Some(UpdateOutcome::Vetoed(_))));
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
    loader
        .insert(
            "next",
            PreparedPlugin::prepare(Definition(dropped), false).unwrap(),
            false,
        )
        .await
        .unwrap();
    assert_eq!(loader.entries().len(), 2);
    parent.dispose().await.unwrap();
}

#[test]
fn clearing_multiple_saved_inputs_with_panicking_destructors_does_not_abort_the_process() {
    const CHILD: &str = "CORDIS_LIVE_LOADER_MULTI_DROP_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let mut child=std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact","clearing_multiple_saved_inputs_with_panicking_destructors_does_not_abort_the_process","--nocapture"])
            .env(CHILD,"1").stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
        let limit = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while child.try_wait().unwrap().is_none() {
            if std::time::Instant::now() >= limit {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("loader child timed out");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "isolated process failed: {}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    struct Input(Arc<AtomicUsize>);
    impl Drop for Input {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
            panic!("expected stored input destructor panic");
        }
    }
    struct Definition;
    impl Plugin for Definition {
        type Config = Arc<AtomicUsize>;
        type Input = Input;
        type PrepareError = Infallible;
        type ApplyError = Infallible;
        fn name(&self) -> &str {
            "multi-drop"
        }
        fn prepare(&self, c: Arc<AtomicUsize>) -> Result<Input, Infallible> {
            Ok(Input(c))
        }
        fn inject(&self, _: &Input) -> InjectSpec {
            InjectSpec::none()
        }
        async fn apply(&self, _: PluginRunContext, _: &Input) -> Result<(), Infallible> {
            Ok(())
        }
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let runtime = Runtime::new(tokio::runtime::Handle::current());
            let (parent, _, loader) = owner(&runtime).await;
            let dropped = Arc::new(AtomicUsize::new(0));
            for key in ["a", "b", "c"] {
                loader
                    .insert(
                        key,
                        PreparedPlugin::prepare(Definition, dropped.clone()).unwrap(),
                        false,
                    )
                    .await
                    .unwrap();
            }
            assert!(loader.close().await.unwrap().is_empty());
            assert_eq!(dropped.load(Ordering::SeqCst), 3);
            parent.dispose().await.unwrap();
        });
}

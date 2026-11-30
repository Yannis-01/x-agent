#![cfg(feature = "loader")]
use cordis_rs::{
    Context, Event, EventRouting, FiberHandle, FiberState, InjectSpec, Listener, ListenerOptions,
    PluginRunContext, PreparedPlugin, Runtime, Service,
    loader::{
        EntrySpec, GroupSpec, LoadError, LoadOutcome, LoadPlanBuilder, PreparedLoad,
        ServicePlacement,
    },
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

const LIMIT: Duration = Duration::from_secs(3);

async fn parent(runtime: &Runtime) -> (FiberHandle, PluginRunContext) {
    let (send, recv) = oneshot::channel();
    let send = Mutex::new(Some(send));
    let plugin = FunctionPlugin::new(
        "loader-owner",
        move |scope: PluginRunContext, _: Arc<()>| {
            send.lock().unwrap().take().unwrap().send(scope).ok();
            async { Ok::<_, Infallible>(()) }
        },
    );
    let handle = runtime
        .context()
        .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    (handle, recv.await.unwrap())
}

struct Notice;
impl Event for Notice {
    const NAME: &'static str = "owned-loader.notice";
    type Args = ();
    type Output = ();
}
struct Store(u32);
impl Service for Store {
    const NAME: &'static str = "owned-loader.store";
}

fn child(cleaned: Arc<AtomicUsize>, calls: Arc<AtomicUsize>) -> PreparedLoad {
    let plugin = FunctionPlugin::new(
        "loaded-child",
        move |scope: PluginRunContext, _: Arc<()>| {
            let (cleaned, calls) = (cleaned.clone(), calls.clone());
            async move {
                scope
                    .defer_sync("child cleanup", move || {
                        cleaned.fetch_add(1, Ordering::SeqCst);
                        Ok::<_, Infallible>(())
                    })
                    .unwrap();
                scope
                    .on::<Notice>(
                        Listener::observer_sync(move |_, ()| {
                            calls.fetch_add(1, Ordering::SeqCst);
                            Ok(())
                        })
                        .options(ListenerOptions::default()),
                    )
                    .unwrap();
                Ok::<_, Infallible>(())
            }
        },
    );
    PreparedLoad::new(PreparedPlugin::prepare(plugin, ()).unwrap())
}

#[tokio::test]
async fn dropping_the_results_keeps_children_owned_until_the_parent_finishes() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (handle, scope) = parent(&runtime).await;
    let cleaned = Arc::new(AtomicUsize::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let mut builder = LoadPlanBuilder::new();
    for key in ["one", "two", "three"] {
        builder
            .add_entry(builder.root(), EntrySpec::new(key, ()))
            .unwrap();
    }
    let outcomes = builder
        .build()
        .execute_owned(&scope, |_| Ok(child(cleaned.clone(), calls.clone())))
        .await;
    assert!(outcomes.iter().all(|item| matches!(&item.outcome, LoadOutcome::Mounted(fiber) if fiber.state().state == FiberState::Active)));
    drop(outcomes);
    runtime
        .context()
        .notify_serial::<Notice>(EventRouting::Broadcast, ())
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert_eq!(cleaned.load(Ordering::SeqCst), 0);
    tokio::time::timeout(LIMIT, handle.dispose())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cleaned.load(Ordering::SeqCst), 3);
    runtime
        .context()
        .notify_serial::<Notice>(EventRouting::Broadcast, ())
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert!(runtime.context().registry().is_empty());
}

#[tokio::test]
async fn independent_execution_still_survives_the_calling_parent() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (handle, scope) = parent(&runtime).await;
    let cleaned = Arc::new(AtomicUsize::new(0));
    let mut builder = LoadPlanBuilder::new();
    builder
        .add_entry(builder.root(), EntrySpec::new("independent", ()))
        .unwrap();
    let outcomes = builder
        .build()
        .execute(&scope, tokio::runtime::Handle::current(), |_| {
            Ok(child(cleaned.clone(), Arc::default()))
        })
        .await;
    handle.dispose().await.unwrap();
    assert_eq!(cleaned.load(Ordering::SeqCst), 0);
    let LoadOutcome::Mounted(child) = &outcomes[0].outcome else {
        panic!("child missing")
    };
    assert_eq!(child.state().state, FiberState::Active);
    child.dispose().await.unwrap();
    assert_eq!(cleaned.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn group_configuration_and_service_placement_apply_to_owned_children() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (handle, scope) = parent(&runtime).await;
    let mut builder = LoadPlanBuilder::new();
    let group = builder
        .add_group_with(
            builder.root(),
            GroupSpec::new()
                .scoped()
                .place(ServicePlacement::isolated::<Store>())
                .map_config(|_, value: &u32| Ok::<_, Infallible>(value + 10)),
        )
        .unwrap();
    builder
        .add_entry(group, EntrySpec::new("provider", 2))
        .unwrap();
    builder
        .add_entry(group, EntrySpec::new("consumer", 3))
        .unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let outcomes = builder
        .build()
        .execute_owned(&scope, |entry| {
            let config = *entry.config();
            let provider = entry.plugin_key() == "provider";
            let seen = seen.clone();
            let plugin =
                FunctionPlugin::new("group-child", move |child: PluginRunContext, _: Arc<()>| {
                    let seen = seen.clone();
                    async move {
                        if provider {
                            child.provide(Arc::new(Store(config))).unwrap();
                        } else {
                            seen.lock()
                                .unwrap()
                                .push((config, child.service_snapshot::<Store>().unwrap().0));
                        }
                        Ok::<_, Infallible>(())
                    }
                })
                .inject(if provider {
                    InjectSpec::none()
                } else {
                    InjectSpec::none().require::<Store>()
                });
            Ok(PreparedLoad::new(
                PreparedPlugin::prepare(plugin, ()).unwrap(),
            ))
        })
        .await;
    assert!(
        outcomes
            .iter()
            .all(|entry| matches!(entry.outcome, LoadOutcome::Mounted(_)))
    );
    assert_eq!(*seen.lock().unwrap(), [(13, 12)]);
    assert!(runtime.context().lookup_service::<Store>().is_err());
    handle.dispose().await.unwrap();
    assert!(runtime.context().registry().is_empty());
}

#[tokio::test]
async fn an_owner_apply_failure_cleans_already_delivered_children() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let cleaned = Arc::new(AtomicUsize::new(0));
    let observed = cleaned.clone();
    let plugin = FunctionPlugin::new(
        "failing-owner",
        move |scope: PluginRunContext, _: Arc<()>| {
            let cleaned = observed.clone();
            async move {
                let mut builder = LoadPlanBuilder::new();
                builder
                    .add_entry(builder.root(), EntrySpec::new("child", ()))
                    .unwrap();
                let outcomes = builder
                    .build()
                    .execute_owned(&scope, |_| Ok(child(cleaned.clone(), Arc::default())))
                    .await;
                assert!(matches!(outcomes[0].outcome, LoadOutcome::Mounted(_)));
                Err::<(), _>(io::Error::other("owner apply failed after loading"))
            }
        },
    );
    let handle = runtime
        .context()
        .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    assert_eq!(handle.state().state, FiberState::Failed);
    assert_eq!(cleaned.load(Ordering::SeqCst), 1);
    assert_eq!(runtime.context().registry().len(), 1);
    handle.dispose().await.unwrap();
}

#[tokio::test]
async fn resolver_failure_does_not_detach_other_entries_from_the_parent() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (handle, scope) = parent(&runtime).await;
    let cleaned = Arc::new(AtomicUsize::new(0));
    let mut builder = LoadPlanBuilder::new();
    for key in ["one", "bad", "two"] {
        builder
            .add_entry(builder.root(), EntrySpec::new(key, ()))
            .unwrap();
    }
    let outcomes = builder
        .build()
        .execute_owned(&scope, |entry| {
            if entry.plugin_key() == "bad" {
                Err(io::Error::other("unknown plugin").into())
            } else {
                Ok(child(cleaned.clone(), Arc::default()))
            }
        })
        .await;
    assert!(matches!(
        outcomes[1].outcome,
        LoadOutcome::Failed(LoadError::Resolve(_))
    ));
    assert_eq!(cleaned.load(Ordering::SeqCst), 0);
    handle.dispose().await.unwrap();
    assert_eq!(cleaned.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn closed_parents_reject_enabled_entries_without_resolving_them() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (handle, scope) = parent(&runtime).await;
    handle.dispose().await.unwrap();
    let mut builder = LoadPlanBuilder::new();
    builder
        .add_entry(builder.root(), EntrySpec::new("enabled", ()))
        .unwrap();
    let disabled = builder
        .add_group_with(builder.root(), GroupSpec::new().disabled(true))
        .unwrap();
    builder
        .add_entry(disabled, EntrySpec::new("disabled", ()))
        .unwrap();
    let outcomes = builder
        .build()
        .execute_owned(&scope, |_| panic!("closed owner must not resolve"))
        .await;
    assert!(matches!(
        outcomes[0].outcome,
        LoadOutcome::Failed(LoadError::Mount(_))
    ));
    assert!(matches!(outcomes[1].outcome, LoadOutcome::Disabled));
    assert!(runtime.context().registry().is_empty());
}

async fn wait_for_only_parent(context: &Context) {
    tokio::time::timeout(LIMIT, async {
        while context.registry().len() != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn cancelling_a_partial_owned_load_cleans_its_children_but_keeps_the_parent() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (handle, scope) = parent(&runtime).await;
    let cleaned = Arc::new(AtomicUsize::new(0));
    let count = cleaned.clone();
    let entered = Arc::new(Notify::new());
    let ready = entered.clone();
    let mut builder = LoadPlanBuilder::new();
    for key in ["ready", "blocked"] {
        builder
            .add_entry(builder.root(), EntrySpec::new(key, ()))
            .unwrap();
    }
    let load = tokio::spawn(async move {
        builder
            .build()
            .execute_owned(&scope, |entry| {
                if entry.plugin_key() == "ready" {
                    return Ok(child(count.clone(), Arc::default()));
                }
                let entered = ready.clone();
                let plugin =
                    FunctionPlugin::new("blocked-child", move |_: PluginRunContext, _: Arc<()>| {
                        let entered = entered.clone();
                        async move {
                            entered.notify_one();
                            std::future::pending::<()>().await;
                            Ok::<_, Infallible>(())
                        }
                    });
                Ok(PreparedLoad::new(
                    PreparedPlugin::prepare(plugin, ()).unwrap(),
                ))
            })
            .await
    });
    tokio::time::timeout(LIMIT, entered.notified())
        .await
        .unwrap();
    load.abort();
    assert!(load.await.unwrap_err().is_cancelled());
    wait_for_only_parent(&runtime.context()).await;
    assert_eq!(cleaned.load(Ordering::SeqCst), 1);
    assert_eq!(handle.state().state, FiberState::Active);
    handle.dispose().await.unwrap();
}

#[tokio::test]
async fn stopping_the_parent_during_child_startup_does_not_resolve_later_entries() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (handle, scope) = parent(&runtime).await;
    let entered = Arc::new(Notify::new());
    let ready = entered.clone();
    let cleaned = Arc::new(AtomicUsize::new(0));
    let count = cleaned.clone();
    let mut builder = LoadPlanBuilder::new();
    for key in ["blocked", "must-not-start"] {
        builder
            .add_entry(builder.root(), EntrySpec::new(key, ()))
            .unwrap();
    }
    let load = tokio::spawn(async move {
        builder
            .build()
            .execute_owned(&scope, |entry| {
                assert_eq!(entry.plugin_key(), "blocked");
                let (entered, cleaned) = (ready.clone(), count.clone());
                let plugin = FunctionPlugin::new(
                    "stopping-child",
                    move |child: PluginRunContext, _: Arc<()>| {
                        let (entered, cleaned) = (entered.clone(), cleaned.clone());
                        async move {
                            child
                                .defer_sync("interrupted startup", move || {
                                    cleaned.fetch_add(1, Ordering::SeqCst);
                                    Ok::<_, Infallible>(())
                                })
                                .unwrap();
                            entered.notify_one();
                            std::future::pending::<()>().await;
                            Ok::<_, Infallible>(())
                        }
                    },
                );
                Ok(PreparedLoad::new(
                    PreparedPlugin::prepare(plugin, ()).unwrap(),
                ))
            })
            .await
    });
    tokio::time::timeout(LIMIT, entered.notified())
        .await
        .unwrap();
    tokio::time::timeout(LIMIT, handle.dispose())
        .await
        .unwrap()
        .unwrap();
    let outcomes = tokio::time::timeout(LIMIT, load).await.unwrap().unwrap();
    assert_eq!(cleaned.load(Ordering::SeqCst), 1);
    assert!(matches!(
        outcomes[1].outcome,
        LoadOutcome::Failed(LoadError::Mount(_))
    ));
    assert!(runtime.context().registry().is_empty());
}

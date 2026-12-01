//! Lifecycle outcomes shared with the pinned TS oracle. Error channels remain native.
use cordis_rs::{
    Context, Event, EventRouting, FiberHandle, FiberState, InjectSpec, Listener, ListenerOptions,
    PluginRunContext, PreparedPlugin, Runtime, Service, sdk::FunctionPlugin,
};
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::Notify;

struct Signal;
impl Event for Signal {
    const NAME: &'static str = "oracle.lifecycle.signal";
    type Args = ();
    type Output = ();
}
struct Store(u64);
impl Service for Store {
    const NAME: &'static str = "oracleLifecycleStore";
}
fn host() -> Context {
    Runtime::new(tokio::runtime::Handle::current()).context()
}
fn count() -> Arc<AtomicUsize> {
    Arc::new(AtomicUsize::new(0))
}
fn value(counter: &AtomicUsize) -> usize {
    counter.load(Ordering::SeqCst)
}
async fn launch<C: Send + Sync + 'static>(
    root: &Context,
    plugin: FunctionPlugin<C>,
    config: C,
) -> FiberHandle {
    root.plugin(plugin, config).await.unwrap()
}

async fn owned_cleanup() -> Value {
    let root = host();
    let (parent_cleaned, child_cleaned, calls) = (count(), count(), count());
    let child = Arc::new(Mutex::new(None));
    let parent = launch(
        &root,
        FunctionPlugin::new("lifecycle-parent", {
            let (parent_cleaned, child_cleaned, calls, child) = (
                parent_cleaned.clone(),
                child_cleaned.clone(),
                calls.clone(),
                child.clone(),
            );
            move |scope: PluginRunContext, _: Arc<()>| {
                let (parent_cleaned, child_cleaned, calls, child) = (
                    parent_cleaned.clone(),
                    child_cleaned.clone(),
                    calls.clone(),
                    child.clone(),
                );
                async move {
                    scope
                        .defer_sync("parent", move || {
                            parent_cleaned.fetch_add(1, Ordering::SeqCst);
                            Ok::<_, Infallible>(())
                        })
                        .unwrap();
                    let plugin = FunctionPlugin::new(
                        "lifecycle-child",
                        move |inner: PluginRunContext, _: Arc<()>| {
                            let (child_cleaned, calls) = (child_cleaned.clone(), calls.clone());
                            async move {
                                inner
                                    .defer_sync("child", move || {
                                        child_cleaned.fetch_add(1, Ordering::SeqCst);
                                        Ok::<_, Infallible>(())
                                    })
                                    .unwrap();
                                inner
                                    .on::<Signal>(
                                        Listener::observer_sync(move |_, ()| {
                                            calls.fetch_add(1, Ordering::SeqCst);
                                            Ok(())
                                        })
                                        .options(ListenerOptions::global()),
                                    )
                                    .unwrap();
                                Ok::<_, Infallible>(())
                            }
                        },
                    );
                    let mounted = scope.plugin(plugin, ()).await.unwrap();
                    *child.lock().unwrap() = Some(mounted);
                    Ok::<_, Infallible>(())
                }
            }
        }),
        (),
    )
    .await;
    root.with_event_routing(EventRouting::GlobalOnly)
        .emit::<Signal>(())
        .unwrap();
    parent.dispose().await.unwrap();
    root.with_event_routing(EventRouting::GlobalOnly)
        .emit::<Signal>(())
        .unwrap();
    assert!(root.registry().is_empty());
    json!([
        value(&parent_cleaned),
        value(&child_cleaned),
        value(&calls),
        child.lock().unwrap().as_ref().unwrap().state().state == FiberState::Disposed
    ])
}

async fn failed_apply() -> Value {
    let root = host();
    let (cleaned, calls) = (count(), count());
    // Retain a Failed handle deliberately to inspect rollback and dispose it.
    let fiber = root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("lifecycle-failure", {
                    let (cleaned, calls) = (cleaned.clone(), calls.clone());
                    move |scope: PluginRunContext, _: Arc<()>| {
                        let (cleaned, calls) = (cleaned.clone(), calls.clone());
                        async move {
                            scope
                                .defer_sync("failed startup", move || {
                                    cleaned.fetch_add(1, Ordering::SeqCst);
                                    Ok::<_, Infallible>(())
                                })
                                .unwrap();
                            scope
                                .on::<Signal>(
                                    Listener::observer_sync(move |_, ()| {
                                        calls.fetch_add(1, Ordering::SeqCst);
                                        Ok(())
                                    })
                                    .options(ListenerOptions::global()),
                                )
                                .unwrap();
                            Err::<(), _>(io::Error::other("expected startup failure"))
                        }
                    }
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    root.with_event_routing(EventRouting::GlobalOnly)
        .emit::<Signal>(())
        .unwrap();
    let output = json!([
        fiber.state().state == FiberState::Failed,
        value(&cleaned),
        value(&calls)
    ]);
    fiber.dispose().await.unwrap();
    assert!(root.registry().is_empty());
    output
}

async fn cleanup_failure() -> Value {
    let root = host();
    let calls = Arc::new([
        AtomicUsize::new(0),
        AtomicUsize::new(0),
        AtomicUsize::new(0),
    ]);
    let fiber = launch(
        &root,
        FunctionPlugin::new("lifecycle-cleanup-error", {
            let calls = calls.clone();
            move |scope: PluginRunContext, _: Arc<()>| {
                let calls = calls.clone();
                async move {
                    for index in 0..calls.len() {
                        let calls = calls.clone();
                        scope
                            .defer_sync("cleanup", move || {
                                calls[index].fetch_add(1, Ordering::SeqCst);
                                if index == 1 {
                                    Err(io::Error::other("expected cleanup failure"))
                                } else {
                                    Ok(())
                                }
                            })
                            .unwrap();
                    }
                    Ok::<_, Infallible>(())
                }
            }
        }),
        (),
    )
    .await;
    let report = fiber.dispose().await.unwrap();
    assert_eq!(report.cleanup_failures.len(), 1);
    assert!(root.registry().is_empty());
    json!(calls.iter().map(value).collect::<Vec<_>>())
}

async fn repeated_dispose() -> Value {
    let root = host();
    let cleaned = count();
    let fiber = launch(
        &root,
        FunctionPlugin::new("lifecycle-repeated", {
            let cleaned = cleaned.clone();
            move |scope: PluginRunContext, _: Arc<()>| {
                let cleaned = cleaned.clone();
                async move {
                    scope
                        .defer_sync("single shot", move || {
                            cleaned.fetch_add(1, Ordering::SeqCst);
                            Ok::<_, Infallible>(())
                        })
                        .unwrap();
                    Ok::<_, Infallible>(())
                }
            }
        }),
        (),
    )
    .await;
    fiber.dispose().await.unwrap();
    fiber.dispose().await.unwrap();
    json!([value(&cleaned), fiber.state().state == FiberState::Disposed])
}

async fn async_cleanup() -> Value {
    let root = host();
    let (entered, release, cleaned) = (Arc::new(Notify::new()), Arc::new(Notify::new()), count());
    let fiber = launch(
        &root,
        FunctionPlugin::new("lifecycle-async-cleanup", {
            let (entered, release, cleaned) = (entered.clone(), release.clone(), cleaned.clone());
            move |scope: PluginRunContext, _: Arc<()>| {
                let (entered, release, cleaned) =
                    (entered.clone(), release.clone(), cleaned.clone());
                async move {
                    scope
                        .defer("wait for cleanup", move || async move {
                            entered.notify_one();
                            release.notified().await;
                            cleaned.fetch_add(1, Ordering::SeqCst);
                            Ok::<_, Infallible>(())
                        })
                        .unwrap();
                    Ok::<_, Infallible>(())
                }
            }
        }),
        (),
    )
    .await;
    let disposal = tokio::spawn(async move { fiber.dispose().await.unwrap() });
    entered.notified().await;
    let before = (value(&cleaned), disposal.is_finished());
    release.notify_one();
    disposal.await.unwrap();
    assert!(root.registry().is_empty());
    json!([before.0, before.1, value(&cleaned)])
}

async fn dependency_resume() -> Value {
    let root = host();
    let values = Arc::new(Mutex::new(Vec::new()));
    let cleaned = count();
    let consumer = launch(
        &root,
        FunctionPlugin::new("lifecycle-consumer", {
            let (values, cleaned) = (values.clone(), cleaned.clone());
            move |scope: PluginRunContext, _: Arc<()>| {
                let (values, cleaned) = (values.clone(), cleaned.clone());
                async move {
                    values
                        .lock()
                        .unwrap()
                        .push(scope.service_snapshot::<Store>().unwrap().0);
                    scope
                        .defer_sync("consumer", move || {
                            cleaned.fetch_add(1, Ordering::SeqCst);
                            Ok::<_, Infallible>(())
                        })
                        .unwrap();
                    Ok::<_, Infallible>(())
                }
            }
        })
        .inject(InjectSpec::none().require::<Store>()),
        (),
    )
    .await;
    let pending = consumer.state().state == FiberState::Pending;
    let provider = FunctionPlugin::new(
        "lifecycle-store",
        |scope: PluginRunContext, input: Arc<u64>| async move {
            scope.provide(Arc::new(Store(*input))).unwrap();
            Ok::<_, Infallible>(())
        },
    );
    let first = launch(&root, provider.clone(), 1).await;
    assert_eq!(consumer.settle().await.unwrap().state, FiberState::Active);
    first.dispose().await.unwrap();
    let paused = consumer.settle().await.unwrap().state == FiberState::Pending;
    let second = launch(&root, provider, 2).await;
    assert_eq!(consumer.settle().await.unwrap().state, FiberState::Active);
    let before = value(&cleaned);
    consumer.dispose().await.unwrap();
    second.dispose().await.unwrap();
    assert!(root.registry().is_empty());
    json!({"pending":pending,"paused":paused,"values":values.lock().unwrap().clone(),"cleanedBeforeDispose":before,"cleanedAfterDispose":value(&cleaned)})
}

async fn config_restart() -> Value {
    let root = host();
    let (started, cleaned) = (
        Arc::new(Mutex::new(Vec::new())),
        Arc::new(Mutex::new(Vec::new())),
    );
    let fiber = launch(
        &root,
        FunctionPlugin::new("lifecycle-config", {
            let (started, cleaned) = (started.clone(), cleaned.clone());
            move |scope: PluginRunContext, input: Arc<u64>| {
                let (started, cleaned) = (started.clone(), cleaned.clone());
                async move {
                    let input = *input;
                    started.lock().unwrap().push(input);
                    scope
                        .defer_sync("config", move || {
                            cleaned.lock().unwrap().push(input);
                            Ok::<_, Infallible>(())
                        })
                        .unwrap();
                    Ok::<_, Infallible>(())
                }
            }
        }),
        1,
    )
    .await;
    let identity = fiber.id();
    fiber
        .update::<FunctionPlugin<u64>>(2)
        .await
        .unwrap()
        .into_committed()
        .unwrap();
    fiber.restart().await.unwrap();
    let same_identity = fiber.id() == identity;
    fiber.dispose().await.unwrap();
    assert!(root.registry().is_empty());
    json!({"started":started.lock().unwrap().clone(),"cleaned":cleaned.lock().unwrap().clone(),"sameIdentity":same_identity})
}

async fn registry_groups() -> Value {
    let root = host();
    let first = FunctionPlugin::new(
        "first-definition",
        |_: PluginRunContext, _: Arc<()>| async { Ok::<_, Infallible>(()) },
    );
    let second = FunctionPlugin::new(
        "second-definition",
        |_: PluginRunContext, _: Arc<()>| async { Ok::<_, Infallible>(()) },
    );
    let a = launch(&root, first.clone(), ()).await;
    let b = launch(&root, second, ()).await;
    let c = launch(&root, first, ()).await;
    let sizes = || {
        let mut sizes: Vec<_> = root
            .registry()
            .plugin_groups()
            .iter()
            .map(|group| group.fibers.len())
            .collect();
        sizes.sort_unstable();
        sizes
    };
    let definitions = root.registry().plugin_groups().len();
    let instances = root.registry().len();
    let initial = sizes();
    a.dispose().await.unwrap();
    let after_one = sizes();
    b.dispose().await.unwrap();
    c.dispose().await.unwrap();
    json!({"definitions":definitions,"instances":instances,"sizes":initial,"afterOne":after_one,"afterAll":root.registry().plugin_groups().len()})
}

async fn scenarios() -> Value {
    json!({
        "lifecycle_owned_cleanup":owned_cleanup().await,
        "lifecycle_failed_apply_cleanup":failed_apply().await,
        "lifecycle_cleanup_failure_runs_all":cleanup_failure().await,
        "lifecycle_dispose_is_single_shot":repeated_dispose().await,
        "lifecycle_dispose_waits_async_cleanup":async_cleanup().await,
        "lifecycle_dependency_pause_resume":dependency_resume().await,
        "lifecycle_update_and_restart":config_restart().await,
        "lifecycle_registry_groups":registry_groups().await,
    })
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let output = tokio::time::timeout(Duration::from_secs(10), scenarios())
        .await
        .expect("lifecycle scenarios timed out");
    println!("{output}");
}

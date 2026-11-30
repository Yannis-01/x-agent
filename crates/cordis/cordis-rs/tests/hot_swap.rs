use cordis_rs::{
    InjectSpec, PluginRunContext, PreparedPlugin, Runtime, Service,
    sdk::{FunctionPlugin, ServiceSlot, SwapError},
};
use std::{
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
struct Tool(u32);
impl Service for Tool {
    const NAME: &'static str = "hotplug.tool";
}
fn version(number: u32, cleaned: Arc<AtomicUsize>) -> PreparedPlugin<FunctionPlugin<()>> {
    PreparedPlugin::prepare(
        FunctionPlugin::new(
            format!("tool-v{number}"),
            move |scope: PluginRunContext, _: Arc<()>| {
                let cleaned = cleaned.clone();
                async move {
                    scope.provide(Arc::new(Tool(number))).unwrap();
                    scope
                        .defer("tool cleanup", move || async move {
                            cleaned.fetch_add(1, Ordering::SeqCst);
                            Ok::<_, Infallible>(())
                        })
                        .unwrap();
                    Ok::<_, Infallible>(())
                }
            },
        ),
        (),
    )
    .unwrap()
}

#[tokio::test]
async fn users_hot_enable_replace_disable_and_reenable_without_restarting_the_runtime() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let slot = ServiceSlot::<Tool>::new(runtime.context());
    let cleaned = Arc::new(AtomicUsize::new(0));
    assert!(slot.lease().is_err());
    slot.replace(0, version(1, cleaned.clone())).await.unwrap();
    let old = slot.lease().unwrap();
    let old_id = old.provider();
    slot.replace(1, version(2, cleaned.clone())).await.unwrap();
    assert_eq!(old.0, 1);
    assert_eq!(slot.lease().unwrap().0, 2);
    assert_ne!(slot.lease().unwrap().provider(), old_id);
    assert_eq!(
        cleaned.load(Ordering::SeqCst),
        0,
        "old resources were freed while pinned"
    );
    drop(old);
    for _ in 0..100 {
        if cleaned.load(Ordering::SeqCst) == 1 {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(cleaned.load(Ordering::SeqCst), 1);
    slot.disable(2).unwrap();
    assert!(slot.lease().is_err());
    slot.replace(3, version(3, cleaned.clone())).await.unwrap();
    assert_eq!(slot.lease().unwrap().0, 3);
    assert!(
        slot.close()
            .await
            .into_iter()
            .all(|report| report.unwrap().cleanup_failures.is_empty())
    );
    assert_eq!(cleaned.load(Ordering::SeqCst), 3);
    assert!(runtime.context().registry().is_empty());
}

#[tokio::test]
async fn failed_candidates_and_revision_conflicts_preserve_the_current_route() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let slot = ServiceSlot::<Tool>::new(runtime.context());
    let cleaned = Arc::new(AtomicUsize::new(0));
    slot.replace(0, version(1, cleaned.clone())).await.unwrap();
    let bad = PreparedPlugin::prepare(
        FunctionPlugin::new("bad", |_: PluginRunContext, _: Arc<()>| async {
            Err::<(), _>(std::io::Error::other("init failed"))
        }),
        (),
    )
    .unwrap();
    assert!(matches!(
        slot.replace(1, bad).await,
        Err(SwapError::Candidate { .. })
    ));
    assert_eq!(slot.status().revision(), 1);
    assert_eq!(slot.lease().unwrap().0, 1);
    assert!(matches!(
        slot.replace(0, version(2, cleaned.clone())).await,
        Err(SwapError::Conflict { .. })
    ));
    assert_eq!(slot.lease().unwrap().0, 1);
    slot.close().await;
    for _ in 0..100 {
        if runtime.context().registry().is_empty() {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert!(runtime.context().registry().is_empty());
}

struct Host;
impl Service for Host {
    const NAME: &'static str = "hotplug.host";
}

#[tokio::test]
async fn concurrent_candidates_commit_once_and_reclaim_the_loser() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let slot = ServiceSlot::<Tool>::new(runtime.context());
    let barrier = Arc::new(tokio::sync::Barrier::new(3));
    let cleaned = Arc::new(AtomicUsize::new(0));
    let mut candidates = Vec::new();
    for number in [1, 2] {
        let (gate, cleaned) = (barrier.clone(), cleaned.clone());
        let candidate =
            FunctionPlugin::new("racing", move |scope: PluginRunContext, _: Arc<()>| {
                let (gate, cleaned) = (gate.clone(), cleaned.clone());
                async move {
                    scope.provide(Arc::new(Tool(number))).unwrap();
                    scope
                        .defer("candidate", move || async move {
                            cleaned.fetch_add(1, Ordering::SeqCst);
                            Ok::<_, Infallible>(())
                        })
                        .unwrap();
                    gate.wait().await;
                    Ok::<_, Infallible>(())
                }
            });
        let slot = slot.clone();
        candidates.push(tokio::spawn(async move {
            slot.replace(0, PreparedPlugin::prepare(candidate, ()).unwrap())
                .await
        }));
    }
    tokio::time::timeout(std::time::Duration::from_secs(2), barrier.wait())
        .await
        .unwrap();
    let mut committed = 0;
    for candidate in candidates {
        match candidate.await.unwrap() {
            Ok(_) => committed += 1,
            Err(SwapError::Conflict { .. }) => {}
            Err(other) => panic!("unexpected result: {other:?}"),
        }
    }
    assert_eq!(committed, 1);
    assert_eq!(slot.status().revision(), 1);
    assert!([1, 2].contains(&slot.lease().unwrap().0));
    slot.close().await;
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while !runtime.context().registry().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(cleaned.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn cancelling_a_candidate_reclaims_its_resources_without_publishing_a_route() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let slot = ServiceSlot::<Tool>::new(runtime.context());
    let entered = Arc::new(tokio::sync::Semaphore::new(0));
    let cleaned = Arc::new(AtomicUsize::new(0));
    let (started, closed) = (entered.clone(), cleaned.clone());
    let plugin = FunctionPlugin::new("abandoned", move |scope: PluginRunContext, _: Arc<()>| {
        let (started, closed) = (started.clone(), closed.clone());
        async move {
            scope.provide(Arc::new(Tool(1))).unwrap();
            scope
                .defer("candidate", move || async move {
                    closed.fetch_add(1, Ordering::SeqCst);
                    Ok::<_, Infallible>(())
                })
                .unwrap();
            started.add_permits(1);
            std::future::pending::<()>().await;
            Ok::<_, Infallible>(())
        }
    });
    let candidate_slot = slot.clone();
    let candidate = tokio::spawn(async move {
        candidate_slot
            .replace(0, PreparedPlugin::prepare(plugin, ()).unwrap())
            .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(2), entered.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    candidate.abort();
    assert!(candidate.await.unwrap_err().is_cancelled());
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while !runtime.context().registry().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(cleaned.load(Ordering::SeqCst), 1);
    assert_eq!(slot.status().revision(), 0);
    assert!(slot.lease().is_err());
    slot.close().await;
}
#[tokio::test]
async fn an_owned_slot_stops_children_before_their_parent_dependency_is_retired() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let saved = Arc::new(Mutex::new(None));
    let output = saved.clone();
    let parent = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("parent", move |scope: PluginRunContext, _: Arc<()>| {
                    let output = output.clone();
                    async move {
                        scope.provide(Arc::new(Host)).unwrap();
                        *output.lock().unwrap() = Some(ServiceSlot::<Tool>::owned(&scope).unwrap());
                        Ok::<_, Infallible>(())
                    }
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let slot = saved.lock().unwrap().take().unwrap();
    let plugin = FunctionPlugin::new(
        "dependent",
        |scope: PluginRunContext, _: Arc<()>| async move {
            scope.service_snapshot::<Host>().unwrap();
            scope.provide(Arc::new(Tool(5))).unwrap();
            Ok::<_, Infallible>(())
        },
    )
    .inject(InjectSpec::none().require::<Host>());
    slot.replace(0, PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    let report = tokio::time::timeout(std::time::Duration::from_secs(2), parent.dispose())
        .await
        .unwrap()
        .unwrap();
    assert!(report.cleanup_failures.is_empty());
    assert!(slot.lease().is_err());
    assert!(runtime.context().registry().is_empty());
}

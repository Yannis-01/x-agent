use cordis_rs::{
    FiberHandle, FiberState, InjectSpec, LifecycleError, PluginRunContext, PreparedPlugin, Runtime,
    Service, ServiceLookupError, sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::Notify;

struct Model(u32);
impl Service for Model {
    const NAME: &'static str = "owned.model";
}

#[tokio::test]
async fn owned_child_declares_its_dependency_and_finishes_cleanup_first() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let provider = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "provider",
                    |scope: PluginRunContext, _: Arc<()>| async move {
                        scope.provide(Arc::new(Model(81))).unwrap();
                        Ok::<_, Infallible>(())
                    },
                ),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let parent_cleaned = Arc::new(AtomicBool::new(false));
    let child_cleaned = Arc::new(AtomicBool::new(false));
    let independent = Arc::new(Mutex::new(None::<FiberHandle>));
    let (parent_flag, child_flag, delivered) = (
        parent_cleaned.clone(),
        child_cleaned.clone(),
        independent.clone(),
    );
    let parent = FunctionPlugin::new("parent", move |ctx: PluginRunContext, _: Arc<()>| {
        let (parent_flag, child_flag, delivered) =
            (parent_flag.clone(), child_flag.clone(), delivered.clone());
        async move {
            let flag = parent_flag.clone();
            ctx.defer("effect", move || async move {
                flag.store(true, Ordering::SeqCst);
                Ok::<_, Infallible>(())
            })
            .unwrap();
            let parent = ctx.fiber().unwrap();
            let child = FunctionPlugin::new("owned", move |ctx: PluginRunContext, _: Arc<()>| {
                let (parent_flag, child_flag, parent) =
                    (parent_flag.clone(), child_flag.clone(), parent.clone());
                async move {
                    assert_eq!(ctx.service_snapshot::<Model>().unwrap().0, 81);
                    assert_eq!(ctx.root().lookup_service::<Model>().unwrap().0, 81);
                    let view = ctx.with_realm::<Model>(ctx.new_realm::<Model>()).unwrap();
                    assert!(matches!(
                        view.service_snapshot::<Model>(),
                        Err(ServiceLookupError::Undeclared { .. })
                    ));
                    let owned = ctx.clone();
                    ctx.defer("effect", move || async move {
                        assert!(matches!(
                            parent.settle().await,
                            Err(LifecycleError::RecursiveWait)
                        ));
                        assert!(!parent_flag.load(Ordering::SeqCst));
                        assert_eq!(owned.service_snapshot::<Model>().unwrap().0, 81);
                        child_flag.store(true, Ordering::SeqCst);
                        Ok::<_, Infallible>(())
                    })
                    .unwrap();
                    Ok::<_, Infallible>(())
                }
            });
            let child = child.inject(InjectSpec::none().require::<Model>());
            let child = ctx
                .mount(PreparedPlugin::prepare(child, ()).unwrap())
                .await
                .unwrap();
            assert_eq!(child.state().state, FiberState::Active);
            let child = FunctionPlugin::new(
                "independent",
                |ctx: PluginRunContext, _: Arc<()>| async move {
                    assert!(matches!(
                        ctx.service_snapshot::<Model>(),
                        Err(ServiceLookupError::Undeclared { .. })
                    ));
                    Ok::<_, Infallible>(())
                },
            );
            *delivered.lock().unwrap() = Some(
                ctx.spawn(PreparedPlugin::prepare(child, ()).unwrap())
                    .await
                    .unwrap(),
            );
            Ok::<_, Infallible>(())
        }
    });
    let parent = runtime
        .context()
        .spawn(PreparedPlugin::prepare(parent, ()).unwrap())
        .await
        .unwrap();
    assert_eq!(parent.state().state, FiberState::Active);
    assert!(parent.dispose().await.unwrap().cleanup_failures.is_empty());
    assert!(child_cleaned.load(Ordering::SeqCst));
    assert!(parent_cleaned.load(Ordering::SeqCst));
    let independent = independent.lock().unwrap().take().unwrap();
    assert_eq!(independent.state().state, FiberState::Active);
    independent.dispose().await.unwrap();
    provider.dispose().await.unwrap();
}

#[tokio::test]
async fn cancelling_parent_during_child_apply_waits_for_unhanded_child_cleanup() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let parent_handle = Arc::new(Mutex::new(None::<FiberHandle>));
    let child_started = Arc::new(Notify::new());
    let cleanup_started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let parent_cleaned = Arc::new(AtomicBool::new(false));
    let (handle, enter, cleanup, resume, closed) = (
        parent_handle.clone(),
        child_started.clone(),
        cleanup_started.clone(),
        release.clone(),
        parent_cleaned.clone(),
    );
    let parent = FunctionPlugin::new(
        "pending-parent",
        move |ctx: PluginRunContext, _: Arc<()>| {
            let (handle, enter, cleanup, resume, closed) = (
                handle.clone(),
                enter.clone(),
                cleanup.clone(),
                resume.clone(),
                closed.clone(),
            );
            async move {
                *handle.lock().unwrap() = ctx.fiber();
                let flag = closed.clone();
                ctx.defer("effect", move || async move {
                    flag.store(true, Ordering::SeqCst);
                    Ok::<_, Infallible>(())
                })
                .unwrap();
                let child = FunctionPlugin::new(
                    "pending-child",
                    move |ctx: PluginRunContext, _: Arc<()>| {
                        let (enter, cleanup, resume, closed) = (
                            enter.clone(),
                            cleanup.clone(),
                            resume.clone(),
                            closed.clone(),
                        );
                        async move {
                            ctx.provide(Arc::new(Model(7))).unwrap();
                            let owned = ctx.clone();
                            ctx.defer("effect", move || async move {
                                cleanup.notify_one();
                                resume.notified().await;
                                assert!(!closed.load(Ordering::SeqCst));
                                assert_eq!(owned.service_snapshot::<Model>().unwrap().0, 7);
                                Ok::<_, Infallible>(())
                            })
                            .unwrap();
                            enter.notify_one();
                            std::future::pending::<()>().await;
                            Ok::<_, Infallible>(())
                        }
                    },
                );
                let _ = ctx.mount(PreparedPlugin::prepare(child, ()).unwrap()).await;
                Ok::<_, Infallible>(())
            }
        },
    );
    let root = runtime.context();
    let mount = tokio::spawn(async move {
        root.spawn(PreparedPlugin::prepare(parent, ()).unwrap())
            .await
    });
    tokio::time::timeout(Duration::from_secs(2), child_started.notified())
        .await
        .unwrap();
    let parent = parent_handle.lock().unwrap().take().unwrap();
    let stop = tokio::spawn(async move { parent.dispose().await });
    tokio::time::timeout(Duration::from_secs(2), cleanup_started.notified())
        .await
        .unwrap();
    assert!(!parent_cleaned.load(Ordering::SeqCst));
    assert!(!stop.is_finished());
    release.notify_one();
    assert!(
        tokio::time::timeout(Duration::from_secs(2), stop)
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .cleanup_failures
            .is_empty()
    );
    assert!(matches!(mount.await.unwrap(), Err(LifecycleError::Closing)));
    assert!(runtime.snapshot().fibers.is_empty());
}

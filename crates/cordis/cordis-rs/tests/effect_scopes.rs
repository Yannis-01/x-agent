use cordis_rs::sdk::{PluginRunContextExt, ResourceGroupExt};
use cordis_rs::{
    CleanupFailureKind, PluginRunContext, PreparedPlugin, ResourceGroup, Runtime,
    sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

#[tokio::test]
async fn setup_runs_now_and_nested_effects_are_diagnosable_and_cleaned_in_reverse_order() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let order = Arc::new(Mutex::new(Vec::new()));
    let export = order.clone();
    let plugin = FunctionPlugin::new("nested", move |ctx: PluginRunContext, _: Arc<()>| {
        let order = export.clone();
        async move {
            let outer = ctx.new_resource_group("outer").unwrap();
            let output = order.clone();
            outer
                .acquire("setup", move || {
                    output.lock().unwrap().push(0);
                    Ok::<_, Infallible>(move || async move {
                        output.lock().unwrap().push(1);
                        Ok::<_, Infallible>(())
                    })
                })
                .unwrap();
            assert_eq!(*order.lock().unwrap(), vec![0]);
            let nested = outer.new_child_group("inner").unwrap();
            for value in [2, 3] {
                let output = order.clone();
                nested
                    .defer(format!("resource {value}"), move || async move {
                        output.lock().unwrap().push(value);
                        Ok::<_, Infallible>(())
                    })
                    .unwrap();
            }
            assert_eq!(outer.get_effects().len(), 2);
            let tree = ctx.get_effects();
            assert_eq!(&*tree[0].label, "outer");
            assert_eq!(tree[0].children.len(), 2);
            assert_eq!(tree[0].children[1].children.len(), 2);
            Ok::<_, Infallible>(())
        }
    });
    let fiber = runtime
        .context()
        .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    assert_eq!(*order.lock().unwrap(), vec![0]);
    fiber.dispose().await.unwrap();
    assert_eq!(*order.lock().unwrap(), vec![0, 3, 2, 1]);
}

#[tokio::test]
async fn nested_cleanup_cannot_wait_for_its_own_enclosing_scope_and_closed_setup_is_not_run() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let export = Arc::new(Mutex::new(None::<ResourceGroup>));
    let output = export.clone();
    let rejected = Arc::new(AtomicBool::new(false));
    let recorded = rejected.clone();
    let plugin = FunctionPlugin::new("nested-wait", move |ctx: PluginRunContext, _: Arc<()>| {
        let (output, recorded) = (output.clone(), recorded.clone());
        async move {
            let scope = ctx.new_resource_group("outer").unwrap();
            let enclosing = scope.clone();
            scope
                .defer("recursive", move || async move {
                    let error = enclosing.close().await.unwrap_err();
                    recorded.store(
                        matches!(error.kind(), CleanupFailureKind::RecursiveWait),
                        Ordering::SeqCst,
                    );
                    Ok::<_, Infallible>(())
                })
                .unwrap();
            *output.lock().unwrap() = Some(scope);
            Ok::<_, Infallible>(())
        }
    });
    let fiber = runtime
        .context()
        .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), fiber.dispose())
        .await
        .unwrap()
        .unwrap();
    assert!(rejected.load(Ordering::SeqCst));
    let scope = export.lock().unwrap().take().unwrap();
    assert!(scope.cancellation().is_cancelled());
    let called = Arc::new(AtomicBool::new(false));
    let observed = called.clone();
    let result = scope.acquire("closed", move || {
        observed.store(true, Ordering::SeqCst);
        Ok::<_, Infallible>(|| async { Ok::<_, Infallible>(()) })
    });
    assert!(result.is_err());
    assert!(!called.load(Ordering::SeqCst));
    scope.close().await.unwrap();
}

#[tokio::test]
async fn asynchronous_setup_failure_and_abandoned_setup_roll_back_collected_effects() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let captured = Arc::new(Mutex::new(None::<PluginRunContext>));
    let export = captured.clone();
    let plugin = FunctionPlugin::new("async-setup", move |ctx: PluginRunContext, _: Arc<()>| {
        *export.lock().unwrap() = Some(ctx);
        async { Ok::<_, Infallible>(()) }
    });
    let fiber = runtime
        .context()
        .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    let ctx = captured.lock().unwrap().take().unwrap();
    let cleaned = Arc::new(tokio::sync::Notify::new());
    let output = cleaned.clone();
    let result = ctx
        .acquire_async("failure", move |scope| async move {
            scope
                .defer("acquired", move || async move {
                    output.notify_one();
                    Ok::<_, Infallible>(())
                })
                .unwrap();
            Err::<(), _>(std::io::Error::other("setup failed"))
        })
        .await;
    assert!(result.is_err());
    tokio::time::timeout(Duration::from_secs(2), cleaned.notified())
        .await
        .unwrap();
    let entered = Arc::new(tokio::sync::Notify::new());
    let signal = entered.clone();
    let output = cleaned.clone();
    let pending_context = ctx.clone();
    let task = tokio::spawn(async move {
        pending_context
            .acquire_async("abandoned", move |scope| async move {
                scope
                    .defer("acquired", move || async move {
                        output.notify_one();
                        Ok::<_, Infallible>(())
                    })
                    .unwrap();
                signal.notify_one();
                std::future::pending::<Result<(), Infallible>>().await
            })
            .await
    });
    entered.notified().await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    tokio::time::timeout(Duration::from_secs(2), cleaned.notified())
        .await
        .unwrap();
    assert!(!ctx.is_cancelled());
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn synchronous_and_stream_collections_preserve_nested_reverse_order() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let order = Arc::new(Mutex::new(Vec::new()));
    let export = order.clone();
    let plugin = FunctionPlugin::new("collect", move |ctx: PluginRunContext, _: Arc<()>| {
        let order = export.clone();
        async move {
            let scope = ctx.new_resource_group("collection").unwrap();
            let setup = |value| {
                let order = order.clone();
                move || {
                    Ok::<_, Infallible>(move || async move {
                        order.lock().unwrap().push(value);
                        Ok::<_, Infallible>(())
                    })
                }
            };
            scope.collect("sync", (0..2).map(setup)).unwrap();
            scope
                .collect_async("stream", futures_util::stream::iter((2..4).map(setup)))
                .await
                .unwrap();
            assert_eq!(scope.get_effects().len(), 4);
            Ok::<_, Infallible>(())
        }
    });
    let fiber = runtime
        .context()
        .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    fiber.dispose().await.unwrap();
    assert_eq!(*order.lock().unwrap(), vec![3, 2, 1, 0]);
}

#[tokio::test]
async fn closing_outer_scope_cancels_descendants_before_blocked_cleanup_can_finish() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let captured = Arc::new(Mutex::new(None));
    let export = captured.clone();
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let (started, resume) = (entered.clone(), release.clone());
    let plugin = FunctionPlugin::new(
        "ancestor-close",
        move |ctx: PluginRunContext, _: Arc<()>| {
            let (export, started, resume) = (export.clone(), started.clone(), resume.clone());
            async move {
                let outer = ctx.new_resource_group("outer").unwrap();
                let inner = outer.new_child_group("inner").unwrap();
                outer
                    .defer("block", move || async move {
                        started.notify_one();
                        resume.notified().await;
                        Ok::<_, Infallible>(())
                    })
                    .unwrap();
                *export.lock().unwrap() = Some((outer, inner));
                Ok::<_, Infallible>(())
            }
        },
    );
    let fiber = runtime
        .context()
        .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    let (outer, inner) = captured.lock().unwrap().take().unwrap();
    let stopping = tokio::spawn(async move { outer.close().await });
    entered.notified().await;
    assert!(inner.cancellation().is_cancelled());
    tokio::time::timeout(Duration::from_secs(2), inner.cancellation().cancelled())
        .await
        .unwrap();
    assert!(
        inner
            .defer("late", || async { Ok::<_, Infallible>(()) })
            .is_err()
    );
    assert!(inner.new_child_group("late").is_err());
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(2), stopping)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    fiber.dispose().await.unwrap();
}

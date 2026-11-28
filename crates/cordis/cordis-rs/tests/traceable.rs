use cordis_rs::{
    PluginRunContext, PreparedPlugin, Runtime, ServiceLookupError, Traceable, get_traceable,
    sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
};

#[tokio::test]
async fn service_tracking_keeps_inflight_resources_and_rejects_retired_publications() {
    struct Factory;
    impl cordis_rs::Service for Factory {
        const NAME: &'static str = "trace.factory";
    }
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let provider = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("factory", |ctx: PluginRunContext, _: Arc<()>| async move {
                    ctx.publish(Arc::new(Factory)).unwrap();
                    Ok::<_, Infallible>(())
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let captured = Arc::new(Mutex::new(None));
    let export = captured.clone();
    let consumer = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "bound-consumer",
                    move |ctx: PluginRunContext, _: Arc<()>| {
                        let export = export.clone();
                        async move {
                            *export.lock().unwrap() = Some(
                                ctx.service_ref::<Factory>()
                                    .unwrap()
                                    .trace(ctx.context().clone()),
                            );
                            Ok::<_, Infallible>(())
                        }
                    },
                )
                .inject(cordis_rs::InjectSpec::none().require::<Factory>()),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let from_consumer = captured.lock().unwrap().take().unwrap();
    consumer.dispose().await.unwrap();
    let rebound = get_traceable(&runtime.context(), &from_consumer);
    assert!(matches!(
        rebound.call(|_, _| ()),
        Err(ServiceLookupError::InactiveContext)
    ));
    let tracked = runtime
        .context()
        .service_ref::<Factory>()
        .unwrap()
        .trace(provider.context());
    let saved = tracked.clone();
    let (started, entered) = tokio::sync::oneshot::channel();
    let (release, wait) = tokio::sync::oneshot::channel();
    let call = tokio::spawn(async move {
        tracked
            .call_async(|_, _| async move {
                started.send(()).unwrap();
                wait.await.unwrap();
            })
            .await
            .unwrap();
    });
    entered.await.unwrap();
    let stopped = tokio::spawn(async move { provider.dispose().await.unwrap() });
    tokio::task::yield_now().await;
    assert!(!stopped.is_finished());
    release.send(()).unwrap();
    call.await.unwrap();
    stopped.await.unwrap();
    assert!(saved.call(|_, _| ()).is_err());
}

#[tokio::test]
async fn nested_calls_and_async_results_keep_caller_and_definition_separate() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let definition = runtime
        .context()
        .with_extension(String::from("factory-origin"));
    let original = Arc::new(Arc::new(Mutex::new(3)));
    let object = Traceable::new(original.clone(), definition);
    let a = runtime.context().with_extension(String::from("owner-a"));
    let b = runtime.context().with_extension(String::from("owner-b"));
    let first = get_traceable(&a, &object);
    let second = get_traceable(&b, &first);
    assert!(Arc::ptr_eq(first.original(), second.original()));
    let nested = first.map(|target, _| target.clone()).unwrap();
    nested
        .call(|target, trace| {
            *target.lock().unwrap() = 4;
            assert_eq!(&**trace.caller().extension::<String>().unwrap(), "owner-a");
            assert_eq!(
                &**trace.definition().extension::<String>().unwrap(),
                "factory-origin"
            );
        })
        .unwrap();
    let read = |target: Arc<Arc<Mutex<i32>>>, trace: cordis_rs::TraceContext| async move {
        tokio::task::yield_now().await;
        (
            trace.caller().extension::<String>().unwrap().to_string(),
            *target.lock().unwrap(),
        )
    };
    let (a, b) = tokio::join!(first.call_async(read), second.call_async(read));
    assert_eq!(a.unwrap(), ("owner-a".into(), 4));
    assert_eq!(b.unwrap(), ("owner-b".into(), 4));
}

#[tokio::test]
async fn rebinding_never_revives_a_finished_caller() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let saved = Arc::new(Mutex::new(None));
    let export = saved.clone();
    let fiber = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("caller", move |ctx: PluginRunContext, _: Arc<()>| {
                    let export = export.clone();
                    async move {
                        *export.lock().unwrap() = Some(ctx.context().clone());
                        Ok::<_, Infallible>(())
                    }
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let caller = saved.lock().unwrap().take().unwrap();
    let tracked = get_traceable(&caller, &Traceable::new(Arc::new(1), runtime.context()));
    fiber.dispose().await.unwrap();
    assert!(matches!(
        tracked.call(|_, _| ()),
        Err(ServiceLookupError::InactiveContext)
    ));
    assert!(matches!(
        tracked.map(|_, _| Arc::new(2)),
        Err(ServiceLookupError::InactiveContext)
    ));
}

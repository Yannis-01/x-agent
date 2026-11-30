use cordis_rs::{
    InternalService, Listener, ListenerOptions, PluginRunContext, PreparedPlugin, Runtime, Service,
    ServiceChange, ServicePublication, sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
};

struct Counter(u32);
impl Service for Counter {
    const NAME: &'static str = "notifications.counter";
}

#[tokio::test]
async fn notifications_are_committed_reentrant_realm_filtered_value_snapshots() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let realm = runtime.context().new_realm::<Counter>();
    let isolated = runtime.context().with_realm::<Counter>(realm).unwrap();
    let default_seen = Arc::new(Mutex::new(Vec::<ServiceChange>::new()));
    let isolated_seen = Arc::new(Mutex::new(Vec::<ServiceChange>::new()));
    let mut listeners = Vec::new();
    for (context, seen) in [
        (runtime.context(), default_seen.clone()),
        (isolated.clone(), isolated_seen.clone()),
    ] {
        listeners.push(
            context
                .spawn(
                    PreparedPlugin::prepare(
                        FunctionPlugin::new(
                            "service-listener",
                            move |ctx: PluginRunContext, _: Arc<()>| {
                                let seen = seen.clone();
                                async move {
                                    let inspection = ctx.root();
                                    ctx.on::<InternalService>(
                                        Listener::observer_sync(move |_, change: ServiceChange| {
                                            // Runtime lookup re-enters the catalog: notification must be outside locks.
                                            let _ = inspection.lookup_service::<Counter>();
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
                .unwrap(),
        );
    }
    let control = Arc::new(Mutex::new(None::<ServicePublication<Counter>>));
    let exported = control.clone();
    let provider = isolated
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("counter", move |ctx: PluginRunContext, _: Arc<()>| {
                    let exported = exported.clone();
                    async move {
                        let publication = ctx.provide(Arc::new(Counter(1))).unwrap();
                        // Staged values never escape in InternalService.
                        *exported.lock().unwrap() = Some(publication);
                        Ok::<_, Infallible>(())
                    }
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    assert!(default_seen.lock().unwrap().is_empty());
    let initial = isolated_seen.lock().unwrap()[0].clone();
    assert_eq!(initial.value::<Counter>().unwrap().0, 1);
    assert_eq!(initial.realm, Some(realm));
    assert_eq!(initial.provider, Some(provider.id()));
    let mut publication = control.lock().unwrap().take().unwrap();
    publication.set(Some(Arc::new(Counter(2)))).unwrap();
    publication.refresh().unwrap();
    assert_eq!(initial.value::<Counter>().unwrap().0, 1);
    assert_eq!(
        isolated_seen.lock().unwrap()[1]
            .value::<Counter>()
            .unwrap()
            .0,
        2
    );
    publication.set(None).unwrap();
    assert!(!isolated_seen.lock().unwrap().last().unwrap().available);
    assert!(
        isolated_seen
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .value::<Counter>()
            .is_none()
    );
    provider.dispose().await.unwrap();
    {
        let seen = isolated_seen.lock().unwrap();
        assert_eq!(seen.iter().filter(|event| !event.visible).count(), 1);
        assert!(!seen.last().unwrap().available);
    }
    for listener in listeners {
        listener.dispose().await.unwrap();
    }
}

#[tokio::test]
async fn failed_startup_does_not_publish_service_notifications() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let seen = Arc::new(Mutex::new(0));
    let export = seen.clone();
    let listener = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("recorder", move |ctx: PluginRunContext, _: Arc<()>| {
                    let export = export.clone();
                    async move {
                        ctx.on::<InternalService>(
                            Listener::observer_sync(move |_, _: ServiceChange| {
                                *export.lock().unwrap() += 1;
                                Ok(())
                            })
                            .options(ListenerOptions::global()),
                        )
                        .unwrap();
                        Ok::<_, Infallible>(())
                    }
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let failed = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("failed", |ctx: PluginRunContext, _: Arc<()>| async move {
                    ctx.provide(Arc::new(Counter(7))).unwrap();
                    Err::<(), _>(std::io::Error::other("startup rejected"))
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(*seen.lock().unwrap(), 0);
    failed.dispose().await.unwrap();
    listener.dispose().await.unwrap();
}

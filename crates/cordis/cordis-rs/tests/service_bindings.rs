use cordis_rs::{
    InjectSpec, PluginRunContext, PreparedPlugin, Runtime, Service, ServiceLookupError,
    sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::sync::Notify;

struct Model(u32);
impl Service for Model {
    const NAME: &'static str = "bindings.model";
}

#[tokio::test]
async fn own_staged_service_is_readable_but_undeclared_external_service_is_rejected() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let provider =
        FunctionPlugin::new("provider", |ctx: PluginRunContext, _: Arc<()>| async move {
            ctx.provide(Arc::new(Model(42))).map_err(io::Error::other)?;
            assert_eq!(ctx.service_snapshot::<Model>().unwrap().0, 42);
            assert!(ctx.root().lookup_service::<Model>().is_err());
            Ok::<_, io::Error>(())
        });
    let provider = runtime
        .context()
        .spawn(PreparedPlugin::prepare(provider, ()).unwrap())
        .await
        .unwrap();
    let consumer = FunctionPlugin::new(
        "undeclared",
        |ctx: PluginRunContext, _: Arc<()>| async move {
            assert!(matches!(
                ctx.service_snapshot::<Model>(),
                Err(ServiceLookupError::Undeclared { .. })
            ));
            Ok::<_, Infallible>(())
        },
    );
    let consumer = runtime
        .context()
        .spawn(PreparedPlugin::prepare(consumer, ()).unwrap())
        .await
        .unwrap();
    assert_eq!(
        consumer.state().state,
        cordis_rs::FiberState::Active,
        "{:?}",
        consumer.state()
    );
    assert_eq!(
        provider.state().state,
        cordis_rs::FiberState::Active,
        "{:?}",
        provider.state()
    );
    consumer.dispose().await.unwrap();
    provider.dispose().await.unwrap();
}

#[tokio::test]
async fn provider_retirement_waits_for_consumer_cleanup_and_preserves_committed_value() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let provider_closed = Arc::new(AtomicBool::new(false));
    let closed = provider_closed.clone();
    let provider = FunctionPlugin::new("provider", move |ctx: PluginRunContext, _: Arc<()>| {
        let closed = closed.clone();
        async move {
            ctx.provide(Arc::new(Model(7))).map_err(io::Error::other)?;
            ctx.defer("effect", move || async move {
                closed.store(true, Ordering::SeqCst);
                Ok::<_, Infallible>(())
            })
            .unwrap();
            Ok::<_, io::Error>(())
        }
    });
    let provider = runtime
        .context()
        .spawn(PreparedPlugin::prepare(provider, ()).unwrap())
        .await
        .unwrap();
    let entered = Arc::new(Notify::new());
    let proceed = Arc::new(Notify::new());
    let retained = Arc::new(Mutex::new(None));
    let (enter, allow, keep) = (entered.clone(), proceed.clone(), retained.clone());
    let consumer = FunctionPlugin::new("consumer", move |ctx: PluginRunContext, _: Arc<()>| {
        let (enter, allow, keep, closed) = (
            enter.clone(),
            allow.clone(),
            keep.clone(),
            provider_closed.clone(),
        );
        async move {
            assert_eq!(ctx.service_snapshot::<Model>().unwrap().0, 7);
            *keep.lock().unwrap() = Some(ctx.clone());
            let cleanup_context = ctx.clone();
            ctx.defer("effect", move || async move {
                enter.notify_one();
                allow.notified().await;
                assert!(!closed.load(Ordering::SeqCst));
                assert_eq!(cleanup_context.service_snapshot::<Model>().unwrap().0, 7);
                Ok::<_, Infallible>(())
            })
            .unwrap();
            Ok::<_, Infallible>(())
        }
    })
    .inject(InjectSpec::none().require::<Model>());
    let consumer = runtime
        .context()
        .spawn(PreparedPlugin::prepare(consumer, ()).unwrap())
        .await
        .unwrap();
    let stopping = tokio::spawn(async move { provider.dispose().await });
    entered.notified().await;
    assert!(!stopping.is_finished());
    assert!(runtime.context().lookup_service::<Model>().is_err());
    proceed.notify_one();
    stopping.await.unwrap().unwrap();
    let retired = retained.lock().unwrap().take().unwrap();
    assert!(matches!(
        retired.service_snapshot::<Model>(),
        Err(ServiceLookupError::InactiveContext)
    ));
    consumer.dispose().await.unwrap();
}

#[tokio::test]
async fn ownership_does_not_grant_parent_dependency_access() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let provider =
        FunctionPlugin::new("provider", |ctx: PluginRunContext, _: Arc<()>| async move {
            ctx.provide(Arc::new(Model(81))).unwrap();
            Ok::<_, Infallible>(())
        });
    let provider = runtime
        .context()
        .spawn(PreparedPlugin::prepare(provider, ()).unwrap())
        .await
        .unwrap();
    let parent = FunctionPlugin::new("parent", |ctx: PluginRunContext, _: Arc<()>| async move {
        let child = FunctionPlugin::new("child", |ctx: PluginRunContext, _: Arc<()>| async move {
            assert!(matches!(
                ctx.service_snapshot::<Model>(),
                Err(ServiceLookupError::Undeclared { .. })
            ));
            Ok::<_, Infallible>(())
        });
        let child = ctx
            .mount(PreparedPlugin::prepare(child, ()).unwrap())
            .await
            .unwrap();
        assert_eq!(child.state().state, cordis_rs::FiberState::Active);
        Ok::<_, Infallible>(())
    })
    .inject(InjectSpec::none().require::<Model>());
    let parent = runtime
        .context()
        .spawn(PreparedPlugin::prepare(parent, ()).unwrap())
        .await
        .unwrap();
    assert_eq!(parent.state().state, cordis_rs::FiberState::Active);
    parent.dispose().await.unwrap();
    provider.dispose().await.unwrap();
}

#[tokio::test]
async fn owner_sets_values_and_notifies_checked_availability_without_changing_identity() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let captured = Arc::new(Mutex::new(None));
    let export = captured.clone();
    let ready = Arc::new(AtomicBool::new(false));
    let check = ready.clone();
    let provider = FunctionPlugin::new("slot", move |ctx: PluginRunContext, _: Arc<()>| {
        let (export, check) = (export.clone(), check.clone());
        async move {
            let publication = ctx
                .provide_checked::<Model, _>(None, move |value| {
                    check.load(Ordering::SeqCst) && value.is_some()
                })
                .unwrap();
            *export.lock().unwrap() = Some((ctx, publication));
            Ok::<_, Infallible>(())
        }
    });
    let provider = runtime
        .context()
        .spawn(PreparedPlugin::prepare(provider, ()).unwrap())
        .await
        .unwrap();
    let (ctx, mut publication) = captured.lock().unwrap().take().unwrap();
    let consumer_context = Arc::new(Mutex::new(None));
    let export = consumer_context.clone();
    let consumer = FunctionPlugin::new(
        "checked-consumer",
        move |ctx: PluginRunContext, _: Arc<()>| {
            *export.lock().unwrap() = Some(ctx);
            async { Ok::<_, Infallible>(()) }
        },
    )
    .inject(InjectSpec::none().require::<Model>());
    let consumer = runtime
        .context()
        .spawn(PreparedPlugin::prepare(consumer, ()).unwrap())
        .await
        .unwrap();
    assert_eq!(consumer.state().state, cordis_rs::FiberState::Pending);
    publication.set(Some(Arc::new(Model(1)))).unwrap();
    assert_eq!(
        consumer.settle().await.unwrap().state,
        cordis_rs::FiberState::Pending
    );
    ready.store(true, Ordering::SeqCst);
    publication.refresh().unwrap();
    assert_eq!(
        consumer.settle().await.unwrap().state,
        cordis_rs::FiberState::Active
    );
    let consuming = consumer_context.lock().unwrap().take().unwrap();
    let generation = consumer.state().generation_id;
    assert_eq!(consuming.service_snapshot::<Model>().unwrap().0, 1);
    publication.set(Some(Arc::new(Model(2)))).unwrap();
    publication.refresh().unwrap();
    assert_eq!(consumer.settle().await.unwrap().generation_id, generation);
    assert_eq!(consuming.service_snapshot::<Model>().unwrap().0, 2);
    // Consumers receive read access, never publication mutation authority.
    assert_eq!(ctx.service_snapshot::<Model>().unwrap().0, 2);
    ready.store(false, Ordering::SeqCst);
    publication.refresh().unwrap();
    assert_eq!(
        consumer.settle().await.unwrap().state,
        cordis_rs::FiberState::Pending
    );
    consumer.dispose().await.unwrap();
    provider.dispose().await.unwrap();
    assert!(publication.set(Some(Arc::new(Model(3)))).is_err());
}

#[tokio::test]
async fn empty_slot_satisfies_inject_and_panicking_check_never_admits_consumer() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let provider = FunctionPlugin::new("empty", |ctx: PluginRunContext, _: Arc<()>| async move {
        ctx.provide_optional::<Model>(None).unwrap();
        Ok::<_, Infallible>(())
    });
    let provider = runtime
        .context()
        .spawn(PreparedPlugin::prepare(provider, ()).unwrap())
        .await
        .unwrap();
    let consumer = FunctionPlugin::new(
        "empty-consumer",
        |ctx: PluginRunContext, _: Arc<()>| async move {
            assert!(matches!(
                ctx.service_snapshot::<Model>(),
                Err(ServiceLookupError::Missing { .. })
            ));
            Ok::<_, Infallible>(())
        },
    )
    .inject(InjectSpec::none().require::<Model>());
    let consumer = runtime
        .context()
        .spawn(PreparedPlugin::prepare(consumer, ()).unwrap())
        .await
        .unwrap();
    assert_eq!(consumer.state().state, cordis_rs::FiberState::Active);
    consumer.dispose().await.unwrap();
    provider.dispose().await.unwrap();
    let provider = FunctionPlugin::new(
        "panicking",
        |ctx: PluginRunContext, _: Arc<()>| async move {
            ctx.provide_checked(Some(Arc::new(Model(5))), |_| panic!("availability"))
                .unwrap();
            Ok::<_, Infallible>(())
        },
    );
    let provider = runtime
        .context()
        .spawn(PreparedPlugin::prepare(provider, ()).unwrap())
        .await
        .unwrap();
    assert_eq!(provider.state().state, cordis_rs::FiberState::Active);
    let consumer = FunctionPlugin::new("rejected", |_: PluginRunContext, _: Arc<()>| async {
        Ok::<_, Infallible>(())
    })
    .inject(InjectSpec::none().require::<Model>());
    let consumer = runtime
        .context()
        .spawn(PreparedPlugin::prepare(consumer, ()).unwrap())
        .await
        .unwrap();
    assert_eq!(consumer.state().state, cordis_rs::FiberState::Pending);
    consumer.dispose().await.unwrap();
    provider.dispose().await.unwrap();
}

struct Peer;
impl Service for Peer {
    const NAME: &'static str = "bindings.peer";
}

#[tokio::test]
async fn publishing_a_dependency_cycle_fails_before_it_can_deadlock_retirement() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let first = FunctionPlugin::new("first", |ctx: PluginRunContext, _: Arc<()>| async move {
        ctx.provide(Arc::new(Model(1))).map_err(io::Error::other)?;
        Ok::<_, io::Error>(())
    })
    .inject(InjectSpec::none().optional::<Peer>());
    let first = runtime
        .context()
        .spawn(PreparedPlugin::prepare(first, ()).unwrap())
        .await
        .unwrap();
    let second = FunctionPlugin::new("second", |ctx: PluginRunContext, _: Arc<()>| async move {
        ctx.provide(Arc::new(Peer)).map_err(io::Error::other)?;
        Ok::<_, io::Error>(())
    })
    .inject(InjectSpec::none().require::<Model>());
    let second = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        runtime
            .context()
            .spawn(PreparedPlugin::prepare(second, ()).unwrap()),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(second.state().state, cordis_rs::FiberState::Failed);
    assert!(
        second
            .state()
            .failure
            .unwrap()
            .cause
            .to_string()
            .contains("dependency cycle")
    );
    assert_eq!(first.state().state, cordis_rs::FiberState::Active);
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        second.dispose().await.unwrap();
        first.dispose().await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn owner_may_update_its_existing_value_during_cleanup_before_provision_disposal() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let cleaned = Arc::new(AtomicBool::new(false));
    let observed = cleaned.clone();
    let provider =
        FunctionPlugin::new("cleanup-write", move |ctx: PluginRunContext, _: Arc<()>| {
            let observed = observed.clone();
            async move {
                let mut publication = ctx.provide(Arc::new(Model(1))).unwrap();
                let owned = ctx.clone();
                ctx.defer("effect", move || async move {
                    assert!(owned.is_cancelled());
                    publication.set(Some(Arc::new(Model(2)))).unwrap();
                    assert_eq!(owned.service_snapshot::<Model>().unwrap().0, 2);
                    observed.store(true, Ordering::SeqCst);
                    Ok::<_, Infallible>(())
                })
                .unwrap();
                Ok::<_, Infallible>(())
            }
        });
    let fiber = runtime
        .context()
        .spawn(PreparedPlugin::prepare(provider, ()).unwrap())
        .await
        .unwrap();
    assert!(fiber.dispose().await.unwrap().cleanup_failures.is_empty());
    assert!(cleaned.load(Ordering::SeqCst));
}

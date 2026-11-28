use cordis_rs::{
    FiberHandle, FiberState, InjectSpec, PluginRunContext, PreparedPlugin, Runtime, Service,
    ServiceLookupError, sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;

struct Model(u32);
impl Service for Model {
    const NAME: &'static str = "reflect.model";
}
struct WrongModel;
impl Service for WrongModel {
    const NAME: &'static str = Model::NAME;
}

#[tokio::test]
async fn non_strict_get_can_inspect_loading_provision_without_enabling_inject() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let entered = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let (signal, proceed) = (entered.clone(), resume.clone());
    let provider = FunctionPlugin::new("loading", move |ctx: PluginRunContext, _: Arc<()>| {
        let (signal, proceed) = (signal.clone(), proceed.clone());
        async move {
            ctx.publish(Arc::new(Model(42))).unwrap();
            signal.notify_one();
            proceed.notified().await;
            Ok::<_, Infallible>(())
        }
    });
    let root = runtime.context();
    let mount = tokio::spawn(async move {
        root.spawn(PreparedPlugin::prepare(provider, ()).unwrap())
            .await
            .unwrap()
    });
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .unwrap();
    let root = runtime.context();
    assert_eq!(
        root.peek_service::<Model>(cordis_rs::ServiceVisibility::IncludingStaged)
            .unwrap()
            .unwrap()
            .0,
        42
    );
    assert!(
        root.peek_service::<Model>(cordis_rs::ServiceVisibility::Published)
            .unwrap()
            .is_none()
    );
    assert!(root.lookup_service::<Model>().is_err());
    assert!(matches!(
        root.peek_service::<WrongModel>(cordis_rs::ServiceVisibility::IncludingStaged),
        Err(ServiceLookupError::TypeConflict { .. })
    ));
    let consumer =
        FunctionPlugin::new("consumer", |ctx: PluginRunContext, _: Arc<()>| async move {
            assert_eq!(ctx.service::<Model>().unwrap().0, 42);
            Ok::<_, Infallible>(())
        })
        .inject(InjectSpec::none().require::<Model>());
    let consumer = root
        .spawn(PreparedPlugin::prepare(consumer, ()).unwrap())
        .await
        .unwrap();
    assert_eq!(consumer.state().state, FiberState::Pending);
    resume.notify_one();
    let provider = mount.await.unwrap();
    assert_eq!(provider.state().state, FiberState::Active);
    assert_eq!(consumer.settle().await.unwrap().state, FiberState::Active);
    assert_eq!(
        root.peek_service::<Model>(cordis_rs::ServiceVisibility::Published)
            .unwrap()
            .unwrap()
            .0,
        42
    );
    provider.dispose().await.unwrap();
    assert!(
        root.peek_service::<Model>(cordis_rs::ServiceVisibility::IncludingStaged)
            .unwrap()
            .is_none()
    );
    consumer.dispose().await.unwrap();
}

#[tokio::test]
async fn cancelled_application_withdraws_non_strict_provision_and_allows_successor() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let entered = Arc::new(Notify::new());
    let captured = Arc::new(Mutex::new(None::<FiberHandle>));
    let (signal, export) = (entered.clone(), captured.clone());
    let provider = FunctionPlugin::new("cancelled", move |ctx: PluginRunContext, _: Arc<()>| {
        let (signal, export) = (signal.clone(), export.clone());
        async move {
            *export.lock().unwrap() = ctx.fiber();
            ctx.publish(Arc::new(Model(7))).unwrap();
            signal.notify_one();
            std::future::pending::<()>().await;
            Ok::<_, Infallible>(())
        }
    });
    let root = runtime.context();
    let mount = tokio::spawn(async move {
        root.spawn(PreparedPlugin::prepare(provider, ()).unwrap())
            .await
    });
    entered.notified().await;
    assert_eq!(
        runtime
            .context()
            .peek_service::<Model>(cordis_rs::ServiceVisibility::IncludingStaged)
            .unwrap()
            .unwrap()
            .0,
        7
    );
    mount.abort();
    assert!(mount.await.unwrap_err().is_cancelled());
    let provider = captured.lock().unwrap().take().unwrap();
    provider.dispose().await.unwrap();
    assert!(
        runtime
            .context()
            .peek_service::<Model>(cordis_rs::ServiceVisibility::IncludingStaged)
            .unwrap()
            .is_none()
    );
    let successor = FunctionPlugin::new(
        "successor",
        |ctx: PluginRunContext, _: Arc<()>| async move {
            ctx.publish(Arc::new(Model(9))).unwrap();
            Ok::<_, Infallible>(())
        },
    );
    let successor = runtime
        .context()
        .spawn(PreparedPlugin::prepare(successor, ()).unwrap())
        .await
        .unwrap();
    assert_eq!(successor.state().state, FiberState::Active);
    assert_eq!(
        runtime
            .context()
            .peek_service::<Model>(cordis_rs::ServiceVisibility::Published)
            .unwrap()
            .unwrap()
            .0,
        9
    );
    successor.dispose().await.unwrap();
}

#[tokio::test]
async fn reflection_is_separate_from_declared_and_expired_plugin_access() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let provider = root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "visible-provider",
                    |scope: PluginRunContext, _: Arc<()>| async move {
                        scope.publish(Arc::new(Model(12))).unwrap();
                        Ok::<_, Infallible>(())
                    },
                ),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let undeclared = root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "no-dependency",
                    |scope: PluginRunContext, _: Arc<()>| async move {
                        assert!(matches!(
                            scope.service::<Model>(),
                            Err(ServiceLookupError::Undeclared { .. })
                        ));
                        assert!(matches!(
                            scope.context().service_ref::<Model>(),
                            Err(ServiceLookupError::Undeclared { .. })
                        ));
                        // Reflection deliberately reads the catalog. It grants no
                        // publication control and is not a security boundary.
                        assert_eq!(scope.context().lookup_service::<Model>().unwrap().0, 12);
                        Ok::<_, Infallible>(())
                    },
                ),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let saved = Arc::new(Mutex::new(None));
    let consumer = root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("declared-consumer", {
                    let saved = saved.clone();
                    move |scope: PluginRunContext, _: Arc<()>| {
                        let saved = saved.clone();
                        async move {
                            let reference = scope.service_ref::<Model>().unwrap();
                            assert_eq!(reference.call(|value, _| value.0).unwrap(), 12);
                            *saved.lock().unwrap() = Some((scope.context().clone(), reference));
                            Ok::<_, Infallible>(())
                        }
                    }
                })
                .inject(InjectSpec::none().require::<Model>()),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    consumer.dispose().await.unwrap();
    let (expired, reference) = saved.lock().unwrap().take().unwrap();
    assert!(matches!(
        reference.call(|value, _| value.0),
        Err(ServiceLookupError::InactiveContext)
    ));
    assert!(matches!(
        expired.service_ref::<Model>(),
        Err(ServiceLookupError::InactiveContext)
    ));
    assert!(matches!(
        expired.lease::<Model>(),
        Err(ServiceLookupError::InactiveContext)
    ));
    assert_eq!(expired.lookup_service::<Model>().unwrap().0, 12);
    assert_eq!(
        expired
            .peek_service::<Model>(cordis_rs::ServiceVisibility::Published)
            .unwrap()
            .unwrap()
            .0,
        12
    );
    let visible = expired.lease_visible::<Model>().unwrap();
    assert_eq!(visible.0, 12);
    drop(visible);
    undeclared.dispose().await.unwrap();
    provider.dispose().await.unwrap();
    assert!(
        expired
            .peek_service::<Model>(cordis_rs::ServiceVisibility::Published)
            .unwrap()
            .is_none()
    );
}

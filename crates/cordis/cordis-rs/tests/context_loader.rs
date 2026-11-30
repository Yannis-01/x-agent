#![cfg(feature = "loader")]

use cordis_rs::{
    FiberState, InjectSpec, PluginRunContext, PreparedPlugin, Runtime, ServiceLookupError,
    loader::{LiveLoader, LiveLoaderError},
    sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
};

async fn owner(context: &cordis_rs::Context) -> (cordis_rs::FiberHandle, Arc<LiveLoader>) {
    let fiber = context
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "loader-owner",
                    |ctx: PluginRunContext, _: Arc<()>| async move {
                        let loader = LiveLoader::owned(&ctx).unwrap();
                        ctx.provide(Arc::new(loader)).unwrap();
                        Ok::<_, Infallible>(())
                    },
                ),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    (fiber, context.loader().unwrap())
}

fn child() -> PreparedPlugin<FunctionPlugin<u32>> {
    PreparedPlugin::prepare(
        FunctionPlugin::new("loader-child", |_, _: Arc<u32>| async {
            Ok::<_, Infallible>(())
        }),
        1,
    )
    .unwrap()
}

#[tokio::test]
async fn context_discovers_the_same_controller_and_manages_real_owned_entries() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    assert!(matches!(
        root.loader(),
        Err(ServiceLookupError::Missing { .. })
    ));
    let (parent, loader) = owner(&root).await;
    assert!(Arc::ptr_eq(
        &loader,
        &root.with_child_event_scope().loader().unwrap()
    ));
    let entry = loader.insert("child", child(), true).await.unwrap();
    let original = loader.fiber("child").unwrap();
    assert_eq!(original.id(), entry.fiber.unwrap().fiber_id);
    let settled = root.loader().unwrap().settle().await.unwrap();
    assert_eq!(settled.len(), 1);
    assert_eq!(settled[0].fiber.as_ref().unwrap().state, FiberState::Active);
    let update = loader
        .prepare_update::<FunctionPlugin<u32>>("child", settled[0].revision, 2)
        .unwrap();
    let entry = loader.update_prepared(update).await.unwrap().entry;
    let disabled = loader.disable("child", entry.revision).await.unwrap().entry;
    assert_eq!(disabled.plugin_name.as_ref(), "loader-child");
    assert_eq!(**loader.config::<FunctionPlugin<u32>>("child").unwrap(), 2);
    assert!(matches!(
        loader.config::<FunctionPlugin<()>>("child"),
        Err(LiveLoaderError::WrongPluginType)
    ));
    assert!(matches!(
        loader.config::<FunctionPlugin<u32>>("absent"),
        Err(LiveLoaderError::Missing(_))
    ));
    assert!(loader.fiber("child").is_none());
    assert_eq!(original.state().state, FiberState::Disposed);
    let enabled = loader.enable("child", disabled.revision).await.unwrap();
    assert_ne!(enabled.fiber.unwrap().fiber_id, original.id());
    parent.dispose().await.unwrap();
    assert!(matches!(
        root.loader(),
        Err(ServiceLookupError::Missing { .. })
    ));
    assert!(matches!(
        loader.settle().await,
        Err(LiveLoaderError::Closing)
    ));
    assert!(loader.entries().is_empty());
}

#[tokio::test]
async fn loader_respects_declared_dependencies_realms_and_expired_views() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let isolated = root
        .with_realm::<LiveLoader>(root.new_realm::<LiveLoader>())
        .unwrap();
    let (parent, loader) = owner(&isolated).await;
    assert!(matches!(
        root.loader(),
        Err(ServiceLookupError::Missing { .. })
    ));
    let captured = Arc::new(Mutex::new(None));
    let save = captured.clone();
    let expected = loader.clone();
    let consumer = isolated
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "loader-consumer",
                    move |ctx: PluginRunContext, _: Arc<()>| {
                        let (save, expected) = (save.clone(), expected.clone());
                        async move {
                            assert!(Arc::ptr_eq(&ctx.loader().unwrap(), &expected));
                            *save.lock().unwrap() = Some(ctx.context().clone());
                            Ok::<_, Infallible>(())
                        }
                    },
                )
                .inject(InjectSpec::none().require::<LiveLoader>()),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let undeclared = isolated
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "undeclared-loader",
                    |ctx: PluginRunContext, _: Arc<()>| async move {
                        assert!(matches!(
                            ctx.loader(),
                            Err(ServiceLookupError::Undeclared { .. })
                        ));
                        Ok::<_, Infallible>(())
                    },
                ),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(undeclared.state().state, FiberState::Active);
    consumer.dispose().await.unwrap();
    assert!(matches!(
        captured.lock().unwrap().as_ref().unwrap().loader(),
        Err(ServiceLookupError::InactiveContext)
    ));
    undeclared.dispose().await.unwrap();
    parent.dispose().await.unwrap();
}

#[tokio::test]
async fn settle_reports_pending_failed_and_disabled_entries_and_runtime_isolation() {
    struct Missing;
    impl cordis_rs::Service for Missing {
        const NAME: &'static str = "loader.missing";
    }
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, loader) = owner(&runtime.context()).await;
    let pending = PreparedPlugin::prepare(
        FunctionPlugin::new("pending", |_, _: Arc<()>| async { Ok::<_, Infallible>(()) })
            .inject(InjectSpec::none().require::<Missing>()),
        (),
    )
    .unwrap();
    loader.insert("pending", pending, true).await.unwrap();
    let failed = PreparedPlugin::prepare(
        FunctionPlugin::new("failed", |_, _: Arc<()>| async {
            Err::<(), _>(std::io::Error::other("failed"))
        }),
        (),
    )
    .unwrap();
    loader.insert("failed", failed, true).await.unwrap();
    loader.insert("disabled", child(), false).await.unwrap();
    let rows = loader.settle().await.unwrap();
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().any(|r| {
        r.fiber
            .as_ref()
            .is_some_and(|f| f.state == FiberState::Pending)
    }));
    assert!(rows.iter().any(|r| {
        r.fiber
            .as_ref()
            .is_some_and(|f| f.state == FiberState::Failed)
    }));
    assert!(
        rows.iter()
            .any(|r| r.key.as_ref() == "disabled" && r.fiber.is_none())
    );
    let other = Runtime::new(tokio::runtime::Handle::current());
    assert!(matches!(
        other.context().loader(),
        Err(ServiceLookupError::Missing { .. })
    ));
    parent.dispose().await.unwrap();
}

#[tokio::test]
async fn a_child_cannot_wait_for_its_loaders_queue_while_that_queue_is_starting_it() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, loader) = owner(&runtime.context()).await;
    let child = PreparedPlugin::prepare(
        FunctionPlugin::new(
            "recursive-settle",
            |ctx: PluginRunContext, _: Arc<()>| async move {
                assert!(matches!(
                    ctx.loader().unwrap().settle().await,
                    Err(LiveLoaderError::RequestRejected(
                        cordis_rs::LifecycleError::RecursiveWait
                    ))
                ));
                Ok::<_, Infallible>(())
            },
        )
        .inject(InjectSpec::none().require::<LiveLoader>()),
        (),
    )
    .unwrap();
    let entry = tokio::time::timeout(
        std::time::Duration::from_secs(4),
        loader.insert("recursive", child, true),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(entry.fiber.unwrap().state, FiberState::Active);
    assert_eq!(loader.settle().await.unwrap().len(), 1);
    parent.dispose().await.unwrap();
}

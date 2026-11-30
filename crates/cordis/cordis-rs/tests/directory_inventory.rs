use cordis_rs::{
    Context, InjectSpec, PluginRunContext, PreparedPlugin, Runtime, Service, ServiceKind,
    ServiceVisibility,
    sdk::{Accessor, FunctionPlugin, Property, PropertyContextExt, ReflectionExt},
};
use std::{
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

struct Catalog(u32);
impl Service for Catalog {
    const NAME: &'static str = "directory.catalog";
}
struct Caption;
impl Property for Caption {
    const NAME: &'static str = "directory.caption";
    type Value = String;
}
async fn scope(root: &Context) -> (cordis_rs::FiberHandle, PluginRunContext) {
    let saved = Arc::new(Mutex::new(None));
    let out = saved.clone();
    let owner = root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "directory-owner",
                    move |ctx: PluginRunContext, _: Arc<()>| {
                        *out.lock().unwrap() = Some(ctx);
                        async { Ok::<_, Infallible>(()) }
                    },
                ),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let context = saved.lock().unwrap().take().unwrap();
    (owner, context)
}

#[tokio::test]
async fn props_select_positions_store_includes_all_realms_without_invoking_accessors() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let realm = root.new_realm::<Catalog>();
    let local = root.with_realm::<Catalog>(realm).unwrap();
    let (a, ca) = scope(&root).await;
    let (b, cb) = scope(&local).await;
    let mut pa = ca.provide(Arc::new(Catalog(1))).unwrap();
    cb.provide(Arc::new(Catalog(2))).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let hits = calls.clone();
    ca.accessor(Accessor::<Caption>::readonly(move |_| {
        hits.fetch_add(1, Ordering::SeqCst);
        Ok(Arc::new("caption".into()))
    }))
    .unwrap();
    let props = root.reflect().props();
    let selected = props.iter().find(|r| r.name == Catalog::NAME).unwrap();
    assert_eq!(selected.kind, ServiceKind::Service);
    assert!(selected.realm.is_none());
    assert_eq!(selected.value::<Catalog>().unwrap().0, 1);
    assert!(selected.value::<Accessor<Caption>>().is_none());
    let property = props.iter().find(|r| r.name == Caption::NAME).unwrap();
    assert_eq!(property.kind, ServiceKind::Accessor);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let all = root.reflect().store(ServiceVisibility::Published);
    let rows: Vec<_> = all.iter().filter(|r| r.name == Catalog::NAME).collect();
    assert_eq!(rows.len(), 2);
    let private = rows.iter().find(|r| r.realm == Some(realm)).unwrap();
    assert!(!private.same_position(&root));
    assert!(private.same_position(&local));
    assert_eq!(private.provider_fiber(&root).unwrap().id(), b.id());
    let foreign = Runtime::new(tokio::runtime::Handle::current());
    assert!(!private.same_position(&foreign.context()));
    assert!(private.provider_fiber(&foreign.context()).is_none());
    assert_eq!(
        local
            .reflect()
            .props()
            .iter()
            .find(|r| r.name == Catalog::NAME)
            .unwrap()
            .value::<Catalog>()
            .unwrap()
            .0,
        2
    );
    pa.set(Some(Arc::new(Catalog(3)))).unwrap();
    assert_eq!(selected.value::<Catalog>().unwrap().0, 1); // Independent historical data.
    assert_eq!(
        root.reflect()
            .props()
            .iter()
            .find(|r| r.name == Catalog::NAME)
            .unwrap()
            .value::<Catalog>()
            .unwrap()
            .0,
        3
    );
    b.dispose().await.unwrap();
    assert!(
        root.reflect()
            .store(ServiceVisibility::Published)
            .iter()
            .all(|r| r.realm != Some(realm))
    );
    assert!(private.provider_fiber(&root).is_none());
    a.dispose().await.unwrap(); // The old snapshot is no resource lease.
    assert!(
        root.reflect()
            .props()
            .iter()
            .all(|r| r.name != Catalog::NAME && r.name != Caption::NAME)
    );
}

#[tokio::test]
async fn staged_snapshots_are_explicit_and_failed_startup_never_becomes_published() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (send, ready) = tokio::sync::oneshot::channel();
    let sender = Arc::new(Mutex::new(Some(send)));
    let root2 = root.clone();
    let mount = tokio::spawn(async move {
        root2
            .spawn(
                PreparedPlugin::prepare(
                    FunctionPlugin::new(
                        "staged-directory",
                        move |ctx: PluginRunContext, _: Arc<()>| {
                            ctx.provide(Arc::new(Catalog(8))).unwrap();
                            sender
                                .lock()
                                .unwrap()
                                .take()
                                .unwrap()
                                .send(ctx.fiber().unwrap())
                                .unwrap();
                            async {
                                futures_util::future::pending::<()>().await;
                                Ok::<_, Infallible>(())
                            }
                        },
                    ),
                    (),
                )
                .unwrap(),
            )
            .await
    });
    let child = ready.await.unwrap();
    assert!(
        root.reflect()
            .props()
            .iter()
            .all(|r| r.name != Catalog::NAME)
    );
    let rows = root.reflect().store(ServiceVisibility::IncludingStaged);
    let row = rows.iter().find(|r| r.name == Catalog::NAME).unwrap();
    assert!(!row.published);
    assert_eq!(row.value::<Catalog>().unwrap().0, 8);
    child.dispose().await.unwrap();
    let _ = mount.await;
    assert!(
        root.reflect()
            .store(ServiceVisibility::IncludingStaged)
            .iter()
            .all(|r| r.name != Catalog::NAME)
    );
    let failed = root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "failed-directory",
                    |ctx: PluginRunContext, _: Arc<()>| async move {
                        ctx.provide(Arc::new(Catalog(9))).unwrap();
                        Err::<(), _>(std::io::Error::other("fail"))
                    },
                ),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    assert!(
        root.service_inventory(ServiceVisibility::IncludingStaged)
            .iter()
            .all(|r| r.name != Catalog::NAME)
    );
    failed.dispose().await.unwrap();
}

#[tokio::test]
async fn metadata_does_not_add_dependency_permissions() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, provider) = scope(&root).await;
    provider.provide(Arc::new(Catalog(1))).unwrap();
    let checked = root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "inspect-consumer",
                    |ctx: PluginRunContext, _: Arc<()>| async move {
                        assert!(
                            ctx.reflect()
                                .props()
                                .iter()
                                .any(|r| r.name == Catalog::NAME)
                        );
                        assert!(matches!(
                            ctx.service_snapshot::<Catalog>(),
                            Err(cordis_rs::ServiceLookupError::Undeclared { .. })
                        ));
                        Ok::<_, Infallible>(())
                    },
                )
                .inject(InjectSpec::none()),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        checked.state().state,
        cordis_rs::FiberState::Active,
        "{:?}",
        checked.state()
    );
    checked.dispose().await.unwrap();
    owner.dispose().await.unwrap();
}

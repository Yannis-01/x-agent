use cordis_rs::{
    Context, EffectHandle, PluginRunContext, PreparedPlugin, Runtime, TraceContext, Traceable,
    get_traceable,
    sdk::{FunctionPlugin, ResourceGroupExt},
};
use std::{
    collections::BTreeMap,
    convert::Infallible,
    sync::{Arc, Mutex},
};

struct Definitions(Arc<Mutex<BTreeMap<String, u32>>>);
impl Definitions {
    fn register(&self, trace: &TraceContext, key: &str, value: u32) -> EffectHandle {
        let group = trace.new_resource_group("definition-contribution").unwrap();
        let rows = self.0.clone();
        let key = key.to_owned();
        group
            .acquire("definition", move || {
                assert!(rows.lock().unwrap().insert(key.clone(), value).is_none());
                Ok::<_, std::io::Error>(move || async move {
                    rows.lock().unwrap().remove(&key);
                    Ok::<_, Infallible>(())
                })
            })
            .unwrap()
    }
}
async fn scope(root: &Context) -> (cordis_rs::FiberHandle, Arc<Mutex<Option<PluginRunContext>>>) {
    let saved = Arc::new(Mutex::new(None));
    let out = saved.clone();
    let owner = root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "tracker-caller",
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
    (owner, saved)
}
#[tokio::test]
async fn shared_registry_contributions_belong_to_each_callers_generation() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (definition, ds) = scope(&root).await;
    let (a, ascope) = scope(&root).await;
    let (b, bscope) = scope(&root).await;
    let rows = Arc::new(Mutex::new(BTreeMap::new()));
    let original = Traceable::new(
        Arc::new(Definitions(rows.clone())),
        ds.lock().unwrap().as_ref().unwrap().context().clone(),
    );
    let av = get_traceable(
        ascope.lock().unwrap().as_ref().unwrap().context(),
        &original,
    );
    let bv = get_traceable(
        bscope.lock().unwrap().as_ref().unwrap().context(),
        &original,
    );
    av.call(|registry, trace| {
        assert_eq!(trace.definition().fiber().unwrap().id(), definition.id());
        registry.register(trace, "a", 1)
    })
    .unwrap();
    let disposer = bv
        .call(|registry, trace| registry.register(trace, "b", 2))
        .unwrap();
    assert!(Arc::ptr_eq(av.original(), bv.original()));
    assert_eq!(rows.lock().unwrap().len(), 2);
    a.dispose().await.unwrap();
    assert_eq!(*rows.lock().unwrap(), BTreeMap::from([("b".into(), 2)]));
    assert!(
        av.call(|_, trace| trace.new_resource_group("late"))
            .is_err()
    );
    disposer.dispose().await.unwrap();
    assert!(rows.lock().unwrap().is_empty());
    b.dispose().await.unwrap();
    definition.dispose().await.unwrap();
}
#[tokio::test]
async fn restart_cannot_rebind_effects_into_an_old_caller_and_host_metadata_grants_no_scope() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, saved) = scope(&root).await;
    let rows = Arc::new(Mutex::new(BTreeMap::new()));
    let base = Traceable::new(Arc::new(Definitions(rows.clone())), root.clone());
    assert!(base.context().new_resource_group("host").is_err());
    let old = get_traceable(saved.lock().unwrap().as_ref().unwrap().context(), &base);
    old.call(|registry, trace| registry.register(trace, "old", 1))
        .unwrap();
    owner.restart().await.unwrap();
    assert!(rows.lock().unwrap().is_empty());
    assert!(old.context().new_resource_group("stale").is_err());
    let next = get_traceable(saved.lock().unwrap().as_ref().unwrap().context(), &base);
    next.call(|registry, trace| registry.register(trace, "new", 2))
        .unwrap();
    assert_eq!(rows.lock().unwrap().len(), 1);
    owner.dispose().await.unwrap();
    assert!(rows.lock().unwrap().is_empty());
}

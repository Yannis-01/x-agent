use cordis_rs::sdk::{PropertyContextExt, ReflectionExt};
use cordis_rs::{
    Context, InjectSpec, PluginRunContext, PreparedPlugin, Runtime, Service, sdk::Accessor,
    sdk::FunctionPlugin, sdk::Property, sdk::ReflectionError,
};
use std::{
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

struct Counter;
impl Property for Counter {
    const NAME: &'static str = "property.counter";
    type Value = usize;
}
struct Tenant;
impl Property for Tenant {
    const NAME: &'static str = "property.tenant";
    type Value = String;
}
struct Store(usize);
impl Service for Store {
    const NAME: &'static str = "property.store";
}
struct Forwarded;
impl Property for Forwarded {
    const NAME: &'static str = "property.forwarded";
    type Value = usize;
}

#[tokio::test]
async fn computed_properties_bind_the_caller_reject_writes_and_retire_exactly() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let value = Arc::new(AtomicUsize::new(7));
    let saved = Arc::new(Mutex::new(None::<Context>));
    let output = saved.clone();
    let plugin = FunctionPlugin::new("accessor", move |ctx: PluginRunContext, _: Arc<()>| {
        let value = value.clone();
        let output = output.clone();
        async move {
            let get = value.clone();
            ctx.accessor(
                Accessor::<Counter>::readonly(move |_| Ok(Arc::new(get.load(Ordering::SeqCst))))
                    .with_setter(move |_, new| {
                        if *new == 0 {
                            return Ok(false);
                        }
                        value.store(*new, Ordering::SeqCst);
                        Ok(true)
                    }),
            )
            .unwrap();
            ctx.accessor(Accessor::<Tenant>::readonly(|caller| {
                Ok(caller.extension::<String>().unwrap())
            }))
            .unwrap();
            // Owner reads its own staged definition before atomic publication.
            assert_eq!(*ctx.read_property::<Counter>().unwrap(), 7);
            *output.lock().unwrap() = Some((*ctx).clone());
            Ok::<_, Infallible>(())
        }
    });
    let fiber = runtime
        .context()
        .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    let caller = runtime.context().extend(String::from("caller-a"));
    assert_eq!(
        &*caller.reflect().get_property::<Tenant>().unwrap(),
        "caller-a"
    );
    assert!(
        !caller
            .reflect()
            .set_property::<Tenant>(Arc::new(String::from("no")))
            .unwrap()
    );
    assert!(!caller.write_property::<Counter>(Arc::new(0)).unwrap());
    assert_eq!(*caller.read_property::<Counter>().unwrap(), 7);
    assert!(caller.write_property::<Counter>(Arc::new(9)).unwrap());
    assert_eq!(*caller.read_property::<Counter>().unwrap(), 9);
    let stale = saved.lock().unwrap().take().unwrap();
    fiber.dispose().await.unwrap();
    assert!(caller.read_property::<Counter>().is_err());
    assert!(stale.read_property::<Counter>().is_err());
}

#[tokio::test]
async fn mixins_resolve_the_callers_inject_view_and_panics_do_not_poison_the_catalog() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let provider = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("source", |ctx: PluginRunContext, _: Arc<()>| async move {
                    ctx.provide(Arc::new(Store(23))).unwrap();
                    ctx.mixin_service::<Forwarded, Store>(|store, _| Ok(Arc::new(store.0)))
                        .unwrap();
                    ctx.accessor(Accessor::<Counter>::readonly(|_| panic!("getter")))
                        .unwrap();
                    Ok::<_, Infallible>(())
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(*runtime.context().read_property::<Forwarded>().unwrap(), 23);
    assert!(matches!(
        runtime.context().read_property::<Counter>(),
        Err(ReflectionError::Panicked)
    ));
    let consumer = FunctionPlugin::new("reader", |ctx: PluginRunContext, _: Arc<()>| async move {
        assert_eq!(*ctx.read_property::<Forwarded>().unwrap(), 23);
        Ok::<_, Infallible>(())
    })
    .inject(InjectSpec::none().require::<Store>());
    let consumer = runtime
        .context()
        .spawn(PreparedPlugin::prepare(consumer, ()).unwrap())
        .await
        .unwrap();
    consumer.dispose().await.unwrap();
    provider.dispose().await.unwrap();
    assert!(runtime.context().read_property::<Forwarded>().is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn provider_cleanup_waits_for_a_getter_already_running_on_another_thread() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (entered, mut entrance) = tokio::sync::mpsc::unbounded_channel();
    let (release, resume) = std::sync::mpsc::channel::<()>();
    let resume = Arc::new(Mutex::new(resume));
    let cleaned = Arc::new(AtomicUsize::new(0));
    let cleanup = cleaned.clone();
    let plugin = FunctionPlugin::new(
        "blocking-getter",
        move |ctx: PluginRunContext, _: Arc<()>| {
            let entered = entered.clone();
            let resume = resume.clone();
            let cleanup = cleanup.clone();
            async move {
                let calls = AtomicUsize::new(0);
                ctx.accessor(Accessor::<Counter>::readonly(move |_| {
                    if calls.fetch_add(1, Ordering::SeqCst) != 0 {
                        return Ok(Arc::new(42));
                    }
                    entered.send(()).unwrap();
                    resume
                        .lock()
                        .unwrap()
                        .recv_timeout(std::time::Duration::from_secs(3))
                        .unwrap();
                    Ok(Arc::new(41))
                }))
                .unwrap();
                ctx.defer("effect", move || async move {
                    cleanup.fetch_add(1, Ordering::SeqCst);
                    Ok::<_, Infallible>(())
                })
                .unwrap();
                Ok::<_, Infallible>(())
            }
        },
    );
    let fiber = runtime
        .context()
        .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    let caller = runtime.context();
    let read = tokio::task::spawn_blocking(move || caller.read_property::<Counter>().unwrap());
    entrance.recv().await.unwrap();
    let stop = fiber.clone();
    let closing = tokio::spawn(async move { stop.dispose().await.unwrap() });
    let mut state = fiber.state();
    while state.state != cordis_rs::FiberState::Unloading {
        state = fiber.wait_state(state.revision).await.unwrap();
    }
    assert!(runtime.context().read_property::<Counter>().is_err());
    assert_eq!(cleaned.load(Ordering::SeqCst), 0);
    assert!(!closing.is_finished());
    release.send(()).unwrap();
    assert_eq!(*read.await.unwrap(), 41);
    assert!(closing.await.unwrap().cleanup_failures.is_empty());
    assert_eq!(cleaned.load(Ordering::SeqCst), 1);
}

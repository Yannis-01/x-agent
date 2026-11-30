use cordis_rs::{
    Event, EventRouting, FiberState, InjectSpec, Listener, ListenerOptions, PreparedPlugin,
    Runtime, Service, sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

struct Endpoint(u32);
impl Service for Endpoint {
    const NAME: &'static str = "runtime.endpoint";
}
struct Message;
impl Event for Message {
    const NAME: &'static str = "runtime.message";
    type Args = ();
    type Output = ();
}

#[tokio::test]
async fn one_rust_type_can_bind_multiple_exact_positions_without_cross_runtime_aliases() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let a = root.new_realm::<Endpoint>();
    let b = root.new_realm::<Endpoint>();
    let provider = root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "positions",
                    move |scope: cordis_rs::PluginRunContext, _: Arc<()>| async move {
                        scope
                            .with_realm::<Endpoint>(a)
                            .unwrap()
                            .provide(Arc::new(Endpoint(3)))
                            .unwrap();
                        scope
                            .with_realm::<Endpoint>(b)
                            .unwrap()
                            .provide(Arc::new(Endpoint(7)))
                            .unwrap();
                        Ok::<_, Infallible>(())
                    },
                ),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let inject = InjectSpec::none()
        .require_in::<Endpoint>(a)
        .unwrap()
        .require_in::<Endpoint>(b)
        .unwrap();
    let total = Arc::new(AtomicUsize::new(0));
    let read = total.clone();
    let consumer = root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "consumer",
                    move |scope: cordis_rs::PluginRunContext, _: Arc<()>| {
                        let total = total.clone();
                        async move {
                            let a = scope
                                .with_realm::<Endpoint>(a)
                                .unwrap()
                                .service_snapshot::<Endpoint>()
                                .unwrap();
                            let b = scope
                                .with_realm::<Endpoint>(b)
                                .unwrap()
                                .service_snapshot::<Endpoint>()
                                .unwrap();
                            total.store((a.0 + b.0) as usize, Ordering::SeqCst);
                            Ok::<_, Infallible>(())
                        }
                    },
                )
                .inject(inject),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(consumer.settle().await.unwrap().state, FiberState::Active);
    assert_eq!(read.load(Ordering::SeqCst), 10);
    let other = Runtime::new(tokio::runtime::Handle::current());
    let foreign = other.context().new_realm::<Endpoint>();
    let pending = root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("foreign", |_, _: Arc<()>| async { Ok::<_, Infallible>(()) })
                    .inject(InjectSpec::none().require_in::<Endpoint>(foreign).unwrap()),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(pending.settle().await.unwrap().state, FiberState::Pending);
    assert!(root.with_realm::<Endpoint>(foreign).is_err());
    pending.dispose().await.unwrap();
    consumer.dispose().await.unwrap();
    provider.dispose().await.unwrap();
}

#[tokio::test]
async fn event_namespaces_isolate_once_broadcast_and_registration_context() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let a = root.new_event_namespace();
    let b = root.new_event_namespace();
    let seen = Arc::new(AtomicUsize::new(0));
    let observed = seen.clone();
    let owner = root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "listener",
                    move |scope: cordis_rs::PluginRunContext, _: Arc<()>| {
                        let seen = seen.clone();
                        async move {
                            scope
                                .with_event_namespace(a)
                                .unwrap()
                                .on::<Message>(
                                    Listener::observer(move |_, ()| {
                                        let seen = seen.clone();
                                        async move {
                                            seen.fetch_add(1, Ordering::SeqCst);
                                            Ok(())
                                        }
                                    })
                                    .options(ListenerOptions::global().once()),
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
        .unwrap();
    root.with_event_namespace(b)
        .unwrap()
        .notify_serial::<Message>(EventRouting::Broadcast, ())
        .await
        .unwrap();
    assert_eq!(observed.load(Ordering::SeqCst), 0);
    let registered = root
        .with_event_namespace(a)
        .unwrap()
        .select::<Message>(EventRouting::Broadcast)
        .unwrap()
        .listeners()
        .next()
        .unwrap()
        .context()
        .unwrap();
    assert_eq!(
        registered
            .select::<Message>(EventRouting::Broadcast)
            .unwrap()
            .len(),
        1
    );
    root.with_event_namespace(a)
        .unwrap()
        .notify_serial::<Message>(EventRouting::Broadcast, ())
        .await
        .unwrap();
    root.with_event_namespace(a)
        .unwrap()
        .notify_serial::<Message>(EventRouting::Broadcast, ())
        .await
        .unwrap();
    assert_eq!(observed.load(Ordering::SeqCst), 1);
    let other = Runtime::new(tokio::runtime::Handle::current());
    assert!(other.context().with_event_namespace(a).is_err());
    owner.dispose().await.unwrap();
    assert!(
        root.with_event_namespace(a)
            .unwrap()
            .select::<Message>(EventRouting::Broadcast)
            .unwrap()
            .is_empty()
    );
}

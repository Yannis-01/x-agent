use cordis_rs::{
    Event, EventRouting, Listener, ListenerOptions, PluginRunContext, PreparedPlugin, Runtime,
    Service, sdk::FunctionPlugin,
};
use criterion::{Criterion, criterion_group, criterion_main};
use std::{convert::Infallible, hint::black_box, sync::Arc, time::Duration};
struct Store;
impl Service for Store {
    const NAME: &'static str = "bench.store";
}
struct Ping;
impl Event for Ping {
    const NAME: &'static str = "bench.ping";
    type Args = ();
    type Output = ();
}
fn paths(c: &mut Criterion) {
    let executor = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let runtime = Runtime::new(executor.handle().clone());
    let context = runtime.context();
    let provider = executor
        .block_on(
            context.spawn(
                PreparedPlugin::prepare(
                    FunctionPlugin::new(
                        "bench-provider",
                        |scope: PluginRunContext, _: Arc<()>| async move {
                            scope.provide(Arc::new(Store)).unwrap();
                            Ok::<_, Infallible>(())
                        },
                    ),
                    (),
                )
                .unwrap(),
            ),
        )
        .unwrap();
    c.bench_function("service/value_snapshot", |b| {
        b.iter(|| black_box(context.lookup_service::<Store>().unwrap()))
    });
    c.bench_function("service/lifetime_lease", |b| {
        b.iter(|| black_box(context.lease::<Store>().unwrap()))
    });
    c.bench_function("event/notify_0", |b| {
        b.iter(|| {
            executor
                .block_on(context.notify_serial::<Ping>(EventRouting::Broadcast, ()))
                .unwrap()
        })
    });
    let listeners = executor
        .block_on(
            context.spawn(
                PreparedPlugin::prepare(
                    FunctionPlugin::new(
                        "bench-listeners",
                        |scope: PluginRunContext, _: Arc<()>| async move {
                            for _ in 0..8 {
                                scope
                                    .on::<Ping>(
                                        Listener::observer_sync(|_, _| Ok(()))
                                            .options(ListenerOptions::scoped()),
                                    )
                                    .unwrap();
                            }
                            Ok::<_, Infallible>(())
                        },
                    ),
                    (),
                )
                .unwrap(),
            ),
        )
        .unwrap();
    c.bench_function("event/notify_8", |b| {
        b.iter(|| {
            executor
                .block_on(context.notify_serial::<Ping>(EventRouting::Broadcast, ()))
                .unwrap()
        })
    });
    executor.block_on(listeners.dispose()).unwrap();
    executor.block_on(provider.dispose()).unwrap();
}
criterion_group! { name = benches; config = Criterion::default().sample_size(20).warm_up_time(Duration::from_millis(300)).measurement_time(Duration::from_secs(1)); targets = paths }
criterion_main!(benches);

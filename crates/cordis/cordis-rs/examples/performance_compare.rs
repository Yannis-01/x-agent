//! Paired benchmark worker. The parent measures both implementations the same way.
use cordis_rs::{
    Context, Event, EventRouting, FiberHandle, Listener, ListenerOptions, PluginRunContext,
    PreparedPlugin, Runtime, Service, sdk::FunctionPlugin,
};
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    hint::black_box,
    io::{self, Write},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

struct Store {
    value: u64,
}
impl Store {
    fn call(&self, input: u64) -> u64 {
        self.value + input
    }
}
impl Service for Store {
    const NAME: &'static str = "comparison.store";
}
struct Ping;
impl Event for Ping {
    const NAME: &'static str = "comparison.ping";
    type Args = u64;
    type Output = u64;
}

fn publish(value: Value) {
    println!("{value}");
    io::stdout().flush().unwrap();
}
fn gate() {
    let mut line = String::new();
    assert_ne!(
        io::stdin().read_line(&mut line).unwrap(),
        0,
        "benchmark driver disconnected"
    );
    assert_eq!(line.trim(), "go");
}

struct Fixture {
    context: Context,
    fibers: Vec<FiberHandle>,
    callbacks: Arc<AtomicU64>,
    cleaned: Arc<AtomicU64>,
    case: String,
    listeners: usize,
    empty_definition: Option<FunctionPlugin<()>>,
    checks: Arc<AtomicU64>,
    registration_scope: Option<PluginRunContext>,
    owning_scope: Option<PluginRunContext>,
}
impl Fixture {
    async fn create(context: Context, case: String, listeners: usize) -> Self {
        let callbacks = Arc::new(AtomicU64::new(0));
        let cleaned = Arc::new(AtomicU64::new(0));
        let checks = Arc::new(AtomicU64::new(0));
        let registration = Arc::new(std::sync::Mutex::new(None));
        let mut fibers = Vec::new();
        let empty_definition = matches!(
            case.as_str(),
            "memory_plugins" | "plugin_cycle" | "plugin_owned_cycle"
        )
        .then(|| empty_definition(cleaned.clone()));
        let mut owning_scope = None;
        if matches!(case.as_str(), "memory_plugins" | "plugin_owned_cycle") {
            let saved = Arc::new(std::sync::Mutex::new(None));
            let output = saved.clone();
            let parent = context
                .spawn(
                    PreparedPlugin::prepare(
                        FunctionPlugin::new(
                            "comparison-owner",
                            move |scope: PluginRunContext, _: Arc<()>| {
                                *output.lock().unwrap() = Some(scope);
                                async { Ok::<_, Infallible>(()) }
                            },
                        ),
                        (),
                    )
                    .unwrap(),
                )
                .await
                .unwrap();
            let scope = saved.lock().unwrap().take().unwrap();
            if case == "memory_plugins" {
                for _ in 0..listeners {
                    fibers
                        .push(empty_owned_plugin(&scope, empty_definition.as_ref().unwrap()).await);
                }
            }
            fibers.push(parent);
            owning_scope = Some(scope);
        } else if case.starts_with("service_") {
            fibers.push(
                context
                    .spawn(
                        PreparedPlugin::prepare(
                            FunctionPlugin::new(
                                "comparison-service",
                                |scope: PluginRunContext, _: Arc<()>| async move {
                                    scope.publish(Arc::new(Store { value: 7 })).unwrap();
                                    Ok::<_, Infallible>(())
                                },
                            ),
                            (),
                        )
                        .unwrap(),
                    )
                    .await
                    .unwrap(),
            );
        } else if !matches!(case.as_str(), "clock_only" | "plugin_cycle") {
            let count = callbacks.clone();
            let kind = case.clone();
            let checked = checks.clone();
            let export = registration.clone();
            fibers.push(
                context
                    .spawn(
                        PreparedPlugin::prepare(
                            FunctionPlugin::new(
                                "comparison-listeners",
                                move |scope: PluginRunContext, _: Arc<()>| {
                                    let (count, kind) = (count.clone(), kind.clone());
                                    let (checked, export) = (checked.clone(), export.clone());
                                    async move {
                                        if kind == "event_checked" {
                                            scope
                                                .on_any_dispatch(
                                                    ListenerOptions::global(),
                                                    move |request| {
                                                        if request.is_event::<Ping>() {
                                                            checked.fetch_add(1, Ordering::Relaxed);
                                                        }
                                                        Ok(request)
                                                    },
                                                )
                                                .unwrap();
                                        } else if kind == "registration_checked" {
                                            *export.lock().unwrap() = Some(scope.clone());
                                            scope
                                                .on_any_listen(
                                                    ListenerOptions::global(),
                                                    move |request| {
                                                        if request.is_event::<Ping>() {
                                                            checked.fetch_add(1, Ordering::Relaxed);
                                                        }
                                                        Ok(request)
                                                    },
                                                )
                                                .unwrap();
                                        }
                                        for index in 0..listeners {
                                            let count = count.clone();
                                            let callback = match kind.as_str() {
                                                "event_sync" | "event_checked" => {
                                                    Listener::observer_sync(move |_, value| {
                                                        count.fetch_add(
                                                            black_box(value),
                                                            Ordering::Relaxed,
                                                        );
                                                        Ok(())
                                                    })
                                                }
                                                "event_async" => {
                                                    Listener::observer(move |_, value| {
                                                        let count = count.clone();
                                                        async move {
                                                            count.fetch_add(
                                                                black_box(value),
                                                                Ordering::Relaxed,
                                                            );
                                                            Ok(())
                                                        }
                                                    })
                                                }
                                                "query_last" => {
                                                    Listener::responder(move |_, value| {
                                                        count.fetch_add(
                                                            black_box(value),
                                                            Ordering::Relaxed,
                                                        );
                                                        std::future::ready(Ok((index + 1
                                                            == listeners)
                                                            .then_some(7)))
                                                    })
                                                }
                                                "waterfall" => {
                                                    Listener::around(move |_, value, next| {
                                                        count.fetch_add(
                                                            black_box(value),
                                                            Ordering::Relaxed,
                                                        );
                                                        Box::pin(async move {
                                                            Ok(next.run(value).await? + 1)
                                                        })
                                                    })
                                                }
                                                _ => panic!("unknown case {kind}"),
                                            };
                                            scope
                                                .listen::<Ping>(ListenerOptions::global(), callback)
                                                .unwrap();
                                        }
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
        let registration_scope = registration.lock().unwrap().take();
        Self {
            context,
            fibers,
            callbacks,
            cleaned,
            case,
            listeners,
            empty_definition,
            checks,
            registration_scope,
            owning_scope,
        }
    }

    fn synchronous(&self) -> bool {
        matches!(
            self.case.as_str(),
            "clock_only"
                | "service_read"
                | "service_call"
                | "service_lease"
                | "service_guarded_call"
                | "event_sync"
                | "event_checked"
        )
    }
    fn sync_call(&self) -> u64 {
        match self.case.as_str() {
            "clock_only" => black_box(1),
            "service_read" => {
                black_box(
                    self.context
                        .peek_service::<Store>(cordis_rs::ServiceVisibility::Published)
                        .unwrap()
                        .unwrap(),
                )
                .value
            }
            "service_call" => black_box(
                self.context
                    .peek_service::<Store>(cordis_rs::ServiceVisibility::Published)
                    .unwrap()
                    .unwrap(),
            )
            .call(black_box(2)),
            "service_lease" => black_box(self.context.lease::<Store>().unwrap()).value,
            "service_guarded_call" => self
                .context
                .service_ref::<Store>()
                .unwrap()
                .call(|service, _| service.call(black_box(2)))
                .unwrap(),
            "event_sync" | "event_checked" => {
                self.context
                    .emit_now::<Ping>(EventRouting::Broadcast, 1)
                    .unwrap();
                1
            }
            _ => unreachable!(),
        }
    }
    async fn async_call(&self) -> u64 {
        match self.case.as_str() {
            "service_guarded_async_call" => self
                .context
                .service_ref::<Store>()
                .unwrap()
                .call_async(|service, _| async move { Store::call(&service, black_box(2)) })
                .await
                .unwrap(),
            "plugin_owned_cycle" => {
                let fiber = empty_owned_plugin(
                    self.owning_scope.as_ref().unwrap(),
                    self.empty_definition.as_ref().unwrap(),
                )
                .await;
                fiber.dispose().await.unwrap();
                1
            }
            "registration_checked" => {
                self.registration_scope
                    .as_ref()
                    .unwrap()
                    .listen::<Ping>(
                        ListenerOptions::global(),
                        Listener::observer_sync(|_, _| Ok(())),
                    )
                    .unwrap()
                    .dispose()
                    .await
                    .unwrap();
                1
            }
            "event_async" => {
                self.context
                    .emit_parallel::<Ping>(EventRouting::Broadcast, 1)
                    .await
                    .unwrap();
                1
            }
            "query_last" => self
                .context
                .query::<Ping>(EventRouting::Broadcast, 1)
                .await
                .unwrap()
                .unwrap(),
            "waterfall" => {
                self.context
                    .waterfall::<Ping, _, _>(EventRouting::Broadcast, 1, |value| async move {
                        Ok(value)
                    })
                    .await
                    .unwrap()
            }
            "plugin_cycle" => {
                let fiber =
                    empty_plugin(&self.context, self.empty_definition.as_ref().unwrap()).await;
                fiber.dispose().await.unwrap();
                1
            }
            _ => unreachable!(),
        }
    }
    fn expected_value(&self) -> u64 {
        match self.case.as_str() {
            "service_read" | "service_lease" | "query_last" => 7,
            "service_call" | "service_guarded_call" | "service_guarded_async_call" => 9,
            "waterfall" => self.listeners as u64 + 1,
            _ => 1,
        }
    }
    fn event_case(&self) -> bool {
        matches!(
            self.case.as_str(),
            "event_sync" | "event_async" | "event_checked" | "query_last" | "waterfall"
        )
    }
    async fn cleanup(&mut self) {
        for fiber in self.fibers.drain(..) {
            fiber.dispose().await.unwrap();
        }
    }
}

fn empty_definition(cleaned: Arc<AtomicU64>) -> FunctionPlugin<()> {
    FunctionPlugin::new(
        "comparison-empty",
        move |scope: PluginRunContext, _: Arc<()>| {
            let cleaned = cleaned.clone();
            async move {
                scope
                    .defer_sync("comparison-resource", move || {
                        cleaned.fetch_add(1, Ordering::Relaxed);
                        Ok::<_, Infallible>(())
                    })
                    .unwrap();
                Ok::<_, Infallible>(())
            }
        },
    )
}
async fn empty_plugin(context: &Context, definition: &FunctionPlugin<()>) -> FiberHandle {
    context
        .spawn(PreparedPlugin::prepare(definition.clone(), ()).unwrap())
        .await
        .unwrap()
}
async fn empty_owned_plugin(
    scope: &PluginRunContext,
    definition: &FunctionPlugin<()>,
) -> FiberHandle {
    scope
        .mount(PreparedPlugin::prepare(definition.clone(), ()).unwrap())
        .await
        .unwrap()
}

fn main() {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    assert_eq!(
        arguments.len(),
        6,
        "case listeners batches batch_size warmup_ms single_samples"
    );
    let case = arguments[0].clone();
    let count: usize = arguments[1].parse().unwrap();
    let batches: usize = arguments[2].parse().unwrap();
    let batch_size: usize = arguments[3].parse().unwrap();
    let warmup = Duration::from_millis(arguments[4].parse().unwrap());
    let singles: usize = arguments[5].parse().unwrap();
    let executor = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let runtime = Runtime::new(executor.handle().clone());
    publish(json!({"phase":"baseline","implementation":"rust","gc":"not_applicable"}));
    gate();
    let started = Instant::now();
    let mut fixture = executor.block_on(Fixture::create(runtime.context(), case, count));
    publish(
        json!({"phase":"loaded","setup_ns":started.elapsed().as_nanos(),"plugins":runtime.snapshot().fibers.len()}),
    );
    gate();
    executor.block_on(async {
        let mut warmup_calls = 0_u64;
        let started = Instant::now();
        if fixture.case != "memory_plugins" {
            while started.elapsed() < warmup {
                if fixture.synchronous() { black_box(fixture.sync_call()); }
                else { black_box(fixture.async_call().await); }
                warmup_calls += 1;
            }
        }
        fixture.callbacks.store(0, Ordering::Relaxed);
        fixture.cleaned.store(0, Ordering::Relaxed);
        fixture.checks.store(0, Ordering::Relaxed);
        publish(json!({"phase":"warmed","warmup_calls":warmup_calls}));
        gate();
        let mut samples = Vec::with_capacity(batches);
        let mut single_samples = Vec::with_capacity(singles);
        let mut checksum = 0_u64;
        if fixture.case != "memory_plugins" {
            for _ in 0..batches {
                let started = Instant::now();
                if fixture.synchronous() {
                    for _ in 0..batch_size { checksum += black_box(fixture.sync_call()); }
                } else {
                    for _ in 0..batch_size { checksum += black_box(fixture.async_call().await); }
                }
                samples.push(started.elapsed().as_nanos() as f64 / batch_size as f64);
            }
            for _ in 0..singles {
                let started = Instant::now();
                let value = if fixture.synchronous() { fixture.sync_call() } else { fixture.async_call().await };
                let elapsed = started.elapsed().as_nanos();
                checksum += black_box(value);
                single_samples.push(elapsed);
            }
        }
        let operations = if fixture.case == "memory_plugins" { 0 } else { batches * batch_size + singles };
        assert_eq!(checksum, operations as u64 * fixture.expected_value());
        let callback_count = fixture.callbacks.load(Ordering::Relaxed);
        if fixture.event_case() { assert_eq!(callback_count, operations as u64 * count as u64); }
        if matches!(fixture.case.as_str(), "plugin_cycle" | "plugin_owned_cycle") { assert_eq!(fixture.cleaned.load(Ordering::Relaxed), operations as u64); }
        let checks = fixture.checks.load(Ordering::Relaxed);
        assert_eq!(checks, if matches!(fixture.case.as_str(), "event_checked" | "registration_checked") { operations as u64 } else { 0 });
        publish(json!({"phase":"result","samples_ns_per_op":samples,"single_call_ns":single_samples,
            "operations":operations,"checksum":checksum,"callbacks":callback_count,"checks":checks,
            "expected_value":fixture.expected_value(),"warmup_calls":warmup_calls}));
        gate();
        let started = Instant::now();
        fixture.cleanup().await;
        publish(json!({"phase":"cleaned","cleanup_ns":started.elapsed().as_nanos(),
            "plugins":runtime.snapshot().fibers.len(),"resource_cleanups":fixture.cleaned.load(Ordering::Relaxed)}));
        gate();
    });
}

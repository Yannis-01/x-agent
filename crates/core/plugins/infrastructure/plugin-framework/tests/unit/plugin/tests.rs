use super::{BuiltinLoadError, BuiltinRuntime, BuiltinRuntimeHealth};
use cordis_plugin_sdk::{
    Event, EventRouting, FiberState, InjectSpec, Listener, ListenerOptions, Plugin,
    PluginRunContext, Service,
};
use core_contracts::PluginId;
use std::{
    convert::Infallible,
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
};

struct Counter(AtomicU32);

impl Counter {
    fn new(value: u32) -> Self {
        Self(AtomicU32::new(value))
    }
    fn value(&self) -> u32 {
        self.0.load(Ordering::Relaxed)
    }
}

impl Service for Counter {
    const NAME: &'static str = "test.codeagent.counter";
}

struct Increment;

impl Event for Increment {
    const NAME: &'static str = "test.codeagent.counter.increment";
    type Args = u32;
    type Output = ();
}

struct PublishCounter;

impl Plugin for PublishCounter {
    type Config = (Arc<Counter>, bool);
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        Counter::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        ctx.provide(input.0.clone()).map_err(io::Error::other)?;
        if input.1 {
            return Err(io::Error::other("测试发布后 apply 失败"));
        }
        Ok(())
    }
}

struct RequireCounter;

impl Plugin for RequireCounter {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.codeagent.counter.consumer"
    }

    fn prepare(&self, _: ()) -> Result<(), Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none().require::<Counter>()
    }

    async fn apply(&self, ctx: PluginRunContext, _: &()) -> Result<(), Self::ApplyError> {
        let counter = ctx
            .service_snapshot::<Counter>()
            .map_err(io::Error::other)?;
        ctx.on(Listener::<Increment>::observer(move |_, step| {
            let counter = counter.clone();
            async move {
                counter.0.fetch_add(step, Ordering::Relaxed);
                Ok(())
            }
        })
        .options(ListenerOptions::global()))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

struct CleanupProbe;

impl Plugin for CleanupProbe {
    type Config = (Arc<Mutex<Vec<&'static str>>>, &'static str);
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.codeagent.cleanup-probe"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let (log, name) = input.clone();
        ctx.defer("effect", move || async move {
            log.lock().unwrap().push(name);
            Ok::<(), Infallible>(())
        })
        .map_err(io::Error::other)?;
        Ok(())
    }
}

#[tokio::test]
async fn health_observer_tracks_pending_active_and_retired_fibers_by_mount() {
    let mut runtime = BuiltinRuntime::new();
    let provider = PluginId::from("counter");
    let consumer = PluginId::from("consumer");
    assert_eq!(
        runtime
            .mount(consumer.clone(), RequireCounter, ())
            .await
            .unwrap(),
        FiberState::Pending
    );
    assert_eq!(
        runtime
            .mount(
                provider.clone(),
                PublishCounter,
                (Arc::new(Counter::new(0)), false)
            )
            .await
            .unwrap(),
        FiberState::Active
    );
    assert_eq!(
        runtime.settled_state(&consumer).await.unwrap(),
        Some(FiberState::Active)
    );
    let observer = runtime.health_observer();
    assert_eq!(
        observer.snapshot(),
        BuiltinRuntimeHealth {
            active_fibers: 2,
            ..BuiltinRuntimeHealth::default()
        }
    );
    let counter = runtime.service::<Counter>().unwrap();
    let context = runtime.runtime.context();
    context
        .notify_serial::<Increment>(EventRouting::GlobalOnly, 3)
        .await
        .unwrap();
    assert_eq!(counter.value(), 3);

    assert!(runtime.unmount(&provider).await.unwrap());
    assert_eq!(runtime.settled_state(&provider).await.unwrap(), None);
    assert_eq!(
        runtime.settled_state(&consumer).await.unwrap(),
        Some(FiberState::Pending)
    );
    assert_eq!(
        observer.snapshot(),
        BuiltinRuntimeHealth {
            pending_fibers: 1,
            unavailable_fibers: 1,
            ..BuiltinRuntimeHealth::default()
        }
    );
    assert!(runtime.service::<Counter>().is_err());
    context
        .notify_serial::<Increment>(EventRouting::GlobalOnly, 5)
        .await
        .unwrap();
    assert_eq!(counter.value(), 3);
    runtime.shutdown().await.unwrap();
}

fn load_error(error: &io::Error) -> &BuiltinLoadError {
    error.get_ref().unwrap().downcast_ref().unwrap()
}

#[tokio::test]
async fn activation_diagnostics_keep_typed_causes_and_do_not_render_plugin_text() {
    use cordis_plugin_sdk::sdk::FunctionPlugin;
    let mut runtime = BuiltinRuntime::new();
    let plugin = FunctionPlugin::new("other", |_: PluginRunContext, _: Arc<()>| async {
        Err::<(), _>("private-plugin-value".parse::<u32>().unwrap_err())
    });
    let error = runtime
        .mount(PluginId::from("other"), plugin, ())
        .await
        .unwrap_err();
    let detail = load_error(&error);
    assert_eq!(detail.code(), "cordis.activate");
    let cause = std::error::Error::source(detail).unwrap();
    assert!(cause.source().unwrap().is::<std::num::ParseIntError>());
    assert!(!format!("{error} {error:?}").contains(&cause.to_string()));

    let empty = FunctionPlugin::new("", |_: PluginRunContext, _: Arc<()>| async {
        Ok::<_, Infallible>(())
    });
    let error = runtime
        .mount(PluginId::from("empty"), empty, ())
        .await
        .unwrap_err();
    assert_eq!(load_error(&error).code(), "cordis.prepare");
    assert!(
        std::error::Error::source(load_error(&error))
            .unwrap()
            .is::<cordis_plugin_sdk::PreparationError<cordis_plugin_sdk::CallbackError>>()
    );
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn failed_initial_mount_is_reported_and_rolled_back_before_retry() {
    let mut runtime = BuiltinRuntime::new();
    let id = PluginId::from("counter");
    let error = runtime
        .mount(
            id.clone(),
            PublishCounter,
            (Arc::new(Counter::new(0)), true),
        )
        .await
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Other);
    let detail = load_error(&error);
    assert_eq!(detail.code(), "cordis.activate");
    assert!(matches!(detail, BuiltinLoadError::Activation { .. }));
    let cause = std::error::Error::source(detail).unwrap();
    assert_eq!(
        cause.downcast_ref::<io::Error>().unwrap().to_string(),
        "测试发布后 apply 失败"
    );
    assert!(!format!("{error} {error:?}").contains("测试发布后 apply 失败"));
    assert!(runtime.service::<Counter>().is_err());
    assert_eq!(runtime.settled_state(&id).await.unwrap(), None);
    let tree = runtime
        .context()
        .get::<cordis_plugin_sdk::loader::TreeLoader>()
        .unwrap()
        .call(|tree, _| tree.clone())
        .unwrap();
    assert!(tree.store("counter").is_none());
    assert!(tree.snapshot().last_error.is_some());
    assert!(!runtime.unmount(&id).await.unwrap());
    assert_eq!(
        runtime
            .mount(id, PublishCounter, (Arc::new(Counter::new(1)), false))
            .await
            .unwrap(),
        FiberState::Active
    );
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn service_mount_reports_the_pending_state_and_missing_dependencies() {
    let mut runtime = BuiltinRuntime::new();
    let error = runtime
        .mount_service::<_, Counter>(RequireCounter, ())
        .await
        .err()
        .expect("the required counter service is absent");
    let message = error.to_string();
    assert!(message.contains("state: Pending"), "{message}");
    assert!(
        message.contains("missing dependencies: [\"test.codeagent.counter\"]"),
        "{message}"
    );
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn duplicate_mount_does_not_disturb_the_active_plugin_and_shutdown_cleans_reverse_order() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = BuiltinRuntime::new();
    let first = PluginId::from("first");
    runtime
        .mount(first.clone(), CleanupProbe, (log.clone(), "first"))
        .await
        .unwrap();

    assert!(
        runtime
            .mount(first, CleanupProbe, (log.clone(), "duplicate"))
            .await
            .is_err()
    );

    runtime
        .mount("second".into(), CleanupProbe, (log.clone(), "second"))
        .await
        .unwrap();
    assert!(log.lock().unwrap().is_empty());
    runtime.shutdown().await.unwrap();
    runtime.shutdown().await.unwrap();
    assert_eq!(*log.lock().unwrap(), ["second", "first"]);
}

#[tokio::test]
async fn service_mount_reuses_the_same_instance_only_within_its_own_runtime() {
    let counter = Arc::new(Counter::new(7));
    let mut runtime = BuiltinRuntime::new();
    let other_runtime = BuiltinRuntime::new();
    let id = PluginId::from("counter");
    runtime
        .mount(id.clone(), PublishCounter, (counter.clone(), false))
        .await
        .unwrap();

    assert!(Arc::ptr_eq(
        &counter,
        &runtime.service::<Counter>().unwrap()
    ));
    assert!(other_runtime.service::<Counter>().is_err());
    assert!(runtime.unmount(&id).await.unwrap());
    assert!(!runtime.unmount(&id).await.unwrap());
    assert!(runtime.service::<Counter>().is_err());
    assert_eq!(counter.value(), 7);
}

#[tokio::test]
async fn abandoning_product_assembly_retires_its_fibers_in_reverse_order() {
    let mut runtime = BuiltinRuntime::new();
    let cleanup = Arc::new(Mutex::new(Vec::new()));
    for name in ["provider", "consumer"] {
        runtime
            .mount(PluginId::from(name), CleanupProbe, (cleanup.clone(), name))
            .await
            .unwrap();
    }
    let handles = runtime
        .mounted
        .iter()
        .map(|(_, fiber)| fiber.clone())
        .collect::<Vec<_>>();
    drop(runtime);

    tokio::time::timeout(std::time::Duration::from_millis(250), async {
        for handle in handles {
            let mut snapshot = handle.state();
            while snapshot.state != FiberState::Disposed {
                snapshot = handle.wait_state(snapshot.revision).await.unwrap();
            }
        }
    })
    .await
    .expect("try-open/boot cancellation must not leak product Fibers");
    assert_eq!(*cleanup.lock().unwrap(), ["consumer", "provider"]);
}

#[tokio::test]
async fn all_builtins_are_owned_by_one_tree_and_can_be_replaced_without_a_new_runtime() {
    use cordis_plugin_sdk::{
        PreparedPlugin,
        loader::{ConfigNode, PluginModule, PreparedModule, TreeLoader},
    };
    let mut runtime = BuiltinRuntime::new();
    let first = Arc::new(Counter::new(1));
    runtime
        .mount(
            PluginId::from("counter"),
            PublishCounter,
            (first.clone(), false),
        )
        .await
        .unwrap();
    let context = runtime.context();
    let tree = context
        .get::<TreeLoader>()
        .unwrap()
        .call(|tree, _| tree.clone())
        .unwrap();
    assert_eq!(tree.snapshot().tree.root().len(), 1);
    assert!(tree.store("counter").unwrap().runtime.is_some());
    let observer = runtime.health_observer();
    let old = context.get::<Counter>().unwrap();
    let replacement = Arc::new(Counter::new(2));
    let next = replacement.clone();
    let prepared = PreparedPlugin::prepare(PublishCounter, (next, false)).unwrap();
    // The native provider uses the same PreparedModule boundary for a DLL.
    let module = PluginModule::from_factory(move |_| {
        let prepared = prepared.clone();
        Ok(PreparedModule::new(move |live, location, id, enabled| {
            Box::pin(async move { Ok(live.insert_at(location, id, prepared, enabled).await?) })
        }))
    });
    let loader = runtime.loader.as_ref().unwrap();
    loader.register_for_test("counter@2", module).unwrap();
    tree.replace(
        tree.snapshot().revision,
        "counter".into(),
        ConfigNode::Plugin {
            id: "counter".into(),
            module: "counter@2".into(),
            config: serde_json::Value::Null,
            disabled: false,
        },
    )
    .await
    .unwrap();
    assert!(old.call(|counter, _| counter.value()).is_err());
    assert_eq!(
        context
            .get::<Counter>()
            .unwrap()
            .call(|counter, _| counter.value())
            .unwrap(),
        2
    );
    assert_eq!(observer.snapshot().active_fibers, 1);
    assert_eq!(observer.snapshot().unavailable_fibers, 0);
    assert!(
        runtime
            .mount(
                PluginId::from("counter"),
                PublishCounter,
                (Arc::new(Counter::new(3)), false)
            )
            .await
            .is_err()
    );
    assert_eq!(
        runtime.service::<Counter>().unwrap().value(),
        2,
        "a stale original handle must not permit duplicate mounting over the current version"
    );
    runtime.shutdown().await.unwrap();
    assert!(context.get::<Counter>().is_err());
    assert!(context.get::<TreeLoader>().is_err());
}

#[tokio::test]
async fn retiring_a_builtin_releases_its_host_inputs_and_remount_uses_fresh_inputs() {
    let mut runtime = BuiltinRuntime::new();
    let old = Arc::new(Counter::new(1));
    let weak = Arc::downgrade(&old);
    runtime
        .mount(PluginId::from("counter"), PublishCounter, (old, false))
        .await
        .unwrap();
    runtime.unmount(&PluginId::from("counter")).await.unwrap();
    assert!(
        weak.upgrade().is_none(),
        "module catalog must not pin retired host inputs"
    );
    runtime
        .mount(
            PluginId::from("counter"),
            PublishCounter,
            (Arc::new(Counter::new(9)), false),
        )
        .await
        .unwrap();
    assert_eq!(runtime.service::<Counter>().unwrap().value(), 9);
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn auxiliary_host_shares_the_tree_and_cannot_outlive_runtime_shutdown() {
    use cordis_plugin_sdk::{PreparedPlugin, loader::TreeLoader};
    let mut runtime = BuiltinRuntime::new();
    let host = runtime.plugin_host().await.unwrap();
    let inputs = Arc::new(Counter::new(5));
    let weak = Arc::downgrade(&inputs);
    host.install(
        "auxiliary",
        PreparedPlugin::prepare(PublishCounter, (inputs, false)).unwrap(),
    )
    .await
    .unwrap();
    let context = runtime.context();
    let tree = context
        .get::<TreeLoader>()
        .unwrap()
        .call(|tree, _| tree.clone())
        .unwrap();
    assert!(tree.store("auxiliary").is_some());
    assert_eq!(runtime.service::<Counter>().unwrap().value(), 5);
    runtime.shutdown().await.unwrap();
    assert!(weak.upgrade().is_none());
    assert!(context.get::<Counter>().is_err());
    assert!(
        host.install(
            "late",
            PreparedPlugin::prepare(PublishCounter, (Arc::new(Counter::new(6)), false),).unwrap()
        )
        .await
        .is_err()
    );
    host.remove("auxiliary").await.unwrap();
}

struct PendingStartup;
impl Plugin for PendingStartup {
    type Config = Arc<tokio::sync::Notify>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = Infallible;
    fn name(&self) -> &str {
        "test.pending-startup"
    }
    fn prepare(&self, input: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(input)
    }
    async fn apply(&self, _: PluginRunContext, entered: &Self::Input) -> Result<(), Infallible> {
        entered.notify_one();
        std::future::pending().await
    }
}

#[tokio::test]
async fn shutdown_interrupts_an_abandoned_auxiliary_install_before_waiting_for_the_lock() {
    use cordis_plugin_sdk::PreparedPlugin;
    let mut runtime = BuiltinRuntime::new();
    let log = Arc::new(Mutex::new(Vec::new()));
    runtime
        .mount("ordinary".into(), CleanupProbe, (log.clone(), "ordinary"))
        .await
        .unwrap();
    let host = runtime.plugin_host().await.unwrap();
    let entered = Arc::new(tokio::sync::Notify::new());
    let weak = Arc::downgrade(&entered);
    let installer = tokio::spawn({
        let host = host.clone();
        let prepared = PreparedPlugin::prepare(PendingStartup, entered.clone()).unwrap();
        async move { host.install("pending", prepared).await }
    });
    tokio::time::timeout(std::time::Duration::from_secs(2), entered.notified())
        .await
        .unwrap();
    installer.abort();
    assert!(installer.await.unwrap_err().is_cancelled());
    drop(entered);
    tokio::time::timeout(std::time::Duration::from_secs(2), runtime.shutdown())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(*log.lock().unwrap(), ["ordinary"]);
    assert!(
        weak.upgrade().is_none(),
        "cancelled install inputs must not outlive the host"
    );
}

#[tokio::test]
async fn retiring_an_old_fiber_preserves_a_same_id_replacement() {
    use cordis_plugin_sdk::PreparedPlugin;
    let mut runtime = BuiltinRuntime::new();
    let host = runtime.plugin_host().await.unwrap();
    let old = host
        .install(
            "counter",
            PreparedPlugin::prepare(PublishCounter, (Arc::new(Counter::new(1)), false)).unwrap(),
        )
        .await
        .unwrap();
    old.dispose().await.unwrap();

    // On the current-thread executor, install acquires the mutation lock and
    // submits its task before retire captures the still-current old Fiber.
    let (new, retired) = tokio::join!(
        biased;
        host.install(
            "counter",
            PreparedPlugin::prepare(PublishCounter, (Arc::new(Counter::new(2)), false)).unwrap(),
        ),
        host.retire("counter"),
    );
    let new = new.unwrap();
    retired.unwrap();
    assert_ne!(old.id(), new.id());
    assert_eq!(host.fiber("counter").unwrap().id(), new.id());
    assert_eq!(runtime.service::<Counter>().unwrap().value(), 2);
    runtime.shutdown().await.unwrap();
}

use super::{BuiltinRuntime, BuiltinRuntimeHealth};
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
    assert!(matches!(
        runtime.service::<Counter>(),
        Err(cordis_plugin_sdk::ServiceLookupError::Missing { name }) if name == Counter::NAME
    ));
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
    assert!(matches!(
        runtime.service::<Counter>(),
        Err(cordis_plugin_sdk::ServiceLookupError::Missing { name }) if name == Counter::NAME
    ));
    context
        .notify_serial::<Increment>(EventRouting::GlobalOnly, 5)
        .await
        .unwrap();
    assert_eq!(counter.value(), 3);
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn failed_mount_stays_visible_to_health_without_publishing_and_can_be_replaced() {
    let mut runtime = BuiltinRuntime::new();
    let id = PluginId::from("counter");

    assert_eq!(
        runtime
            .mount(
                id.clone(),
                PublishCounter,
                (Arc::new(Counter::new(0)), true)
            )
            .await
            .unwrap(),
        FiberState::Failed
    );

    assert!(runtime.service::<Counter>().is_err());
    assert_eq!(
        runtime.settled_state(&id).await.unwrap(),
        Some(FiberState::Failed)
    );
    assert_eq!(runtime.health_observer().snapshot().unavailable_fibers, 1);
    assert!(runtime.unmount(&id).await.unwrap());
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

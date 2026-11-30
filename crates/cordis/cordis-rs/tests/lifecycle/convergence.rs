use cordis_rs::{
    FiberState, InjectSpec, Plugin, PluginRunContext, PreparedPlugin, Runtime, Service,
};
use std::{
    convert::Infallible,
    io,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{runtime::Handle, sync::Notify, time::timeout};

struct Model(&'static str);

impl Service for Model {
    const NAME: &'static str = "test.model";
}

struct Provider;

impl Plugin for Provider {
    type Config = &'static str;
    type Input = &'static str;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "provider"
    }

    fn prepare(&self, value: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(value)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::default()
    }

    async fn apply(&self, ctx: PluginRunContext, input: &Self::Input) -> Result<(), io::Error> {
        ctx.provide(Arc::new(Model(input)))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

struct Consumer(Arc<AtomicUsize>);

impl Plugin for Consumer {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = Infallible;

    fn name(&self) -> &str {
        "consumer"
    }

    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }

    fn inject(&self, (): &()) -> InjectSpec {
        InjectSpec::default().require::<Model>()
    }

    async fn apply(&self, _ctx: PluginRunContext, (): &()) -> Result<(), Infallible> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[tokio::test]
async fn service_realm_occurrence_reconciles_only_the_matching_consumer() {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let realm = context.new_realm::<Model>();
    let isolated = context.with_realm::<Model>(realm).unwrap();
    let applications = Arc::new(AtomicUsize::new(0));
    let consumer = isolated
        .spawn(PreparedPlugin::prepare(Consumer(applications.clone()), ()).unwrap())
        .await
        .unwrap();
    assert_eq!(consumer.state().state, FiberState::Pending);

    let unrelated = context
        .spawn(PreparedPlugin::prepare(Provider, "unrelated").unwrap())
        .await
        .unwrap();
    assert_eq!(consumer.settle().await.unwrap().state, FiberState::Pending);
    assert_eq!(applications.load(Ordering::SeqCst), 0);

    let matched = isolated
        .spawn(PreparedPlugin::prepare(Provider, "first").unwrap())
        .await
        .unwrap();
    let active = consumer.settle().await.unwrap();
    assert_eq!(active.state, FiberState::Active);
    assert_eq!(applications.load(Ordering::SeqCst), 1);
    assert_eq!(isolated.lookup_service::<Model>().unwrap().0, "first");

    matched.dispose().await.unwrap();
    assert_eq!(consumer.settle().await.unwrap().state, FiberState::Pending);

    let next = isolated
        .spawn(PreparedPlugin::prepare(Provider, "next").unwrap())
        .await
        .unwrap();
    let new_active = consumer.settle().await.unwrap();
    assert_eq!(new_active.state, FiberState::Active);
    assert_ne!(new_active.generation_id, active.generation_id);
    assert_eq!(applications.load(Ordering::SeqCst), 2);
    next.dispose().await.unwrap();
    unrelated.dispose().await.unwrap();
    consumer.dispose().await.unwrap();
}

struct BlockedCandidate {
    entered: Arc<Notify>,
    cleaned: Arc<Notify>,
}

impl Plugin for BlockedCandidate {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "blocked"
    }

    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }

    fn inject(&self, (): &()) -> InjectSpec {
        InjectSpec::default()
    }

    async fn apply(&self, ctx: PluginRunContext, (): &()) -> Result<(), io::Error> {
        ctx.provide(Arc::new(Model("candidate")))
            .map_err(io::Error::other)?;
        let cleaned = self.cleaned.clone();
        ctx.defer("effect", move || async move {
            cleaned.notify_one();
            Ok::<(), io::Error>(())
        })
        .map_err(io::Error::other)?;
        self.entered.notify_one();
        std::future::pending::<()>().await;
        Ok(())
    }
}

#[tokio::test]
async fn cancelled_spawn_reclaims_hidden_published_candidates() {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let entered = Arc::new(Notify::new());
    let cleaned = Arc::new(Notify::new());
    let plugin = BlockedCandidate {
        entered: entered.clone(),
        cleaned: cleaned.clone(),
    };
    let prepared = PreparedPlugin::prepare(plugin, ()).unwrap();
    let startup = tokio::spawn(async move { context.spawn(prepared).await });
    timeout(Duration::from_secs(2), entered.notified())
        .await
        .unwrap();
    assert!(runtime.context().lookup_service::<Model>().is_err());
    startup.abort();
    assert!(startup.await.unwrap_err().is_cancelled());
    timeout(Duration::from_secs(2), cleaned.notified())
        .await
        .unwrap();
}

#[tokio::test]
async fn cancelled_replace_instance_reclaims_unadopted_successor_even_while_apply_is_blocked() {
    let runtime = Runtime::new(Handle::current());
    let old = runtime
        .context()
        .spawn(PreparedPlugin::prepare(Provider, "old").unwrap())
        .await
        .unwrap();
    let entered = Arc::new(Notify::new());
    let cleaned = Arc::new(Notify::new());
    let plugin = BlockedCandidate {
        entered: entered.clone(),
        cleaned: cleaned.clone(),
    };
    let replacement = PreparedPlugin::prepare(plugin, ()).unwrap();
    let operation = old.clone();
    let swap = tokio::spawn(async move { operation.replace_instance(replacement).await });
    timeout(Duration::from_secs(2), entered.notified())
        .await
        .unwrap();
    assert_eq!(old.state().state, FiberState::Disposed);
    assert!(runtime.context().lookup_service::<Model>().is_err());
    swap.abort();
    assert!(swap.await.unwrap_err().is_cancelled());
    timeout(Duration::from_secs(2), cleaned.notified())
        .await
        .unwrap();
}

#[tokio::test]
async fn an_executor_that_stops_reports_lifecycle_failure_without_stranding_waiters() {
    let (discovery, wait) = tokio::sync::oneshot::channel();
    let (stop, terminate) = std::sync::mpsc::channel();
    let host = std::thread::spawn(move || {
        let executor = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let cordis = Runtime::new(executor.handle().clone());
        let application = executor
            .block_on(
                cordis
                    .context()
                    .spawn(PreparedPlugin::prepare(Provider, "model").unwrap()),
            )
            .unwrap();
        discovery.send((cordis, application)).ok().unwrap();
        terminate.recv().unwrap();
        drop(executor);
    });

    let (runtime, application) = wait.await.unwrap();
    stop.send(()).unwrap();
    host.join().unwrap();

    let result = timeout(Duration::from_secs(2), application.dispose())
        .await
        .unwrap();
    assert!(matches!(
        result,
        Err(cordis_rs::LifecycleError::DriverStopped)
    ));
    assert!(runtime.snapshot().fibers.is_empty());
    assert!(runtime.context().lookup_service::<Model>().is_err());
}

struct OptionalModel {
    started_without_model: Arc<Notify>,
    cleaned_without_model: Arc<Notify>,
    applications: Arc<AtomicUsize>,
}

impl Plugin for OptionalModel {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "optional-model"
    }

    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }

    fn inject(&self, (): &()) -> InjectSpec {
        InjectSpec::default().optional::<Model>()
    }

    async fn apply(&self, ctx: PluginRunContext, (): &()) -> Result<(), io::Error> {
        let attempt = self.applications.fetch_add(1, Ordering::SeqCst);
        if attempt == 0 && ctx.service_snapshot::<Model>().is_err() {
            let cleaned = self.cleaned_without_model.clone();
            ctx.defer("effect", move || async move {
                cleaned.notify_one();
                Ok::<(), io::Error>(())
            })
            .map_err(io::Error::other)?;
            self.started_without_model.notify_one();
            std::future::pending::<()>().await;
        }
        Ok(())
    }
}

#[tokio::test]
async fn optional_service_drift_replaces_an_incomplete_generation() {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let started = Arc::new(Notify::new());
    let cleaned = Arc::new(Notify::new());
    let applications = Arc::new(AtomicUsize::new(0));
    let consumer = PreparedPlugin::prepare(
        OptionalModel {
            started_without_model: started.clone(),
            cleaned_without_model: cleaned.clone(),
            applications: applications.clone(),
        },
        (),
    )
    .unwrap();
    let waiting = tokio::spawn({
        let context = context.clone();
        async move { context.spawn(consumer).await.unwrap() }
    });
    timeout(Duration::from_secs(2), started.notified())
        .await
        .unwrap();

    let provider = context
        .spawn(PreparedPlugin::prepare(Provider, "available").unwrap())
        .await
        .unwrap();
    timeout(Duration::from_secs(2), cleaned.notified())
        .await
        .unwrap();
    let consumer = timeout(Duration::from_secs(2), waiting)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(consumer.state().state, FiberState::Active);
    assert_eq!(applications.load(Ordering::SeqCst), 2);

    provider.dispose().await.unwrap();
    assert_eq!(consumer.settle().await.unwrap().state, FiberState::Active);
    assert_eq!(applications.load(Ordering::SeqCst), 3);
    consumer.dispose().await.unwrap();
}

struct RequiresFreshReview(Arc<Notify>);

impl Plugin for RequiresFreshReview {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "fresh-review"
    }
    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }
    fn inject(&self, (): &()) -> InjectSpec {
        InjectSpec::default().optional::<Model>()
    }

    async fn apply(&self, ctx: PluginRunContext, (): &()) -> Result<(), io::Error> {
        let has_model = ctx.service_snapshot::<Model>().is_ok();
        let reviewing = self.0.clone();
        ctx.on_update(move |_| {
            let reviewing = reviewing.clone();
            async move {
                if has_model {
                    return Err(io::Error::other("新代次拒绝配置"));
                }
                reviewing.notify_one();
                std::future::pending::<Result<(), io::Error>>().await
            }
        })
        .map_err(io::Error::other)?;
        Ok(())
    }
}

#[tokio::test]
async fn dependency_drift_restarts_precommit_review_in_the_new_generation() {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let reviewing = Arc::new(Notify::new());
    let consumer = context
        .spawn(PreparedPlugin::prepare(RequiresFreshReview(reviewing.clone()), ()).unwrap())
        .await
        .unwrap();
    let old = consumer.state();
    let approval = consumer.prepare_update::<RequiresFreshReview>(()).unwrap();
    let pending = tokio::spawn({
        let consumer = consumer.clone();
        async move { consumer.update_prepared(approval).await }
    });
    timeout(Duration::from_secs(2), reviewing.notified())
        .await
        .unwrap();

    let provider = context
        .spawn(PreparedPlugin::prepare(Provider, "available").unwrap())
        .await
        .unwrap();
    let resolved = timeout(Duration::from_secs(2), pending)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(resolved, Ok(cordis_rs::UpdateOutcome::Vetoed(_))));
    let current = consumer.settle().await.unwrap();
    assert_eq!(current.config_revision, old.config_revision);
    assert_ne!(current.generation_id, old.generation_id);
    consumer.dispose().await.unwrap();
    provider.dispose().await.unwrap();
}

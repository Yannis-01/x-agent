use cordis_rs::{
    Context, FiberHandle, FiberState, InjectSpec, InterceptedService, LifecycleError,
    PluginRunContext, PreparedPlugin, Runtime, Service, ServicePublication, sdk::FunctionPlugin,
};
use futures_util::FutureExt;
use std::{
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

struct Model(u32);
impl Service for Model {
    const NAME: &'static str = "consumer-check.model";
}
impl InterceptedService for Model {
    type Config = bool;
    type Intercept = bool;
    fn merge(config: &mut bool, layer: &bool) {
        *config = *layer;
    }
}

async fn provider<F>(root: &Context, check: F) -> (FiberHandle, ServicePublication<Model>)
where
    F: Fn(Option<&Model>, &Context) -> bool + Send + Sync + 'static,
{
    let check = Arc::new(check);
    let publication = Arc::new(Mutex::new(None));
    let export = publication.clone();
    let plugin = FunctionPlugin::new("provider", move |scope: PluginRunContext, _: Arc<()>| {
        let (check, export) = (check.clone(), export.clone());
        async move {
            *export.lock().unwrap() = Some(
                scope
                    .provide_for(Some(Arc::new(Model(7))), move |value, caller| {
                        check(value, caller)
                    })
                    .unwrap(),
            );
            Ok::<_, Infallible>(())
        }
    });
    let owner = root
        .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    let control = publication.lock().unwrap().take().unwrap();
    (owner, control)
}

async fn consumer(
    root: &Context,
    dependencies: InjectSpec,
    seen: Arc<Mutex<Vec<bool>>>,
) -> FiberHandle {
    let plugin = FunctionPlugin::new("consumer", move |scope: PluginRunContext, _: Arc<()>| {
        seen.lock()
            .unwrap()
            .push(scope.service_snapshot::<Model>().is_ok());
        async { Ok::<_, Infallible>(()) }
    })
    .inject(dependencies);
    root.spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap()
}

#[tokio::test]
async fn check_uses_each_consumers_identity_and_declared_configuration_without_locking_the_catalog()
{
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let observed = Arc::new(Mutex::new(Vec::new()));
    let identities = observed.clone();
    let (owner, _) = provider(&root, move |value, caller| {
        assert_eq!(value.unwrap().0, 7);
        // These calls take catalog / fiber locks. A check must run outside them.
        assert_eq!(
            caller
                .peek_service::<Model>(cordis_rs::ServiceVisibility::Published)
                .unwrap()
                .unwrap()
                .0,
            7
        );
        let fiber = caller.fiber().unwrap();
        let _ = fiber.context();
        identities.lock().unwrap().push(fiber.id());
        caller.resolve_intercept::<Model>(false, []).unwrap()
    })
    .await;
    let allowed_seen = Arc::default();
    let allowed = consumer(
        &root,
        InjectSpec::none().require_configured::<Model>(true),
        allowed_seen,
    )
    .await;
    let denied_seen = Arc::new(Mutex::new(Vec::new()));
    let denied = consumer(
        &root,
        InjectSpec::none().require_configured::<Model>(false),
        denied_seen.clone(),
    )
    .await;
    assert_eq!(allowed.state().state, FiberState::Active);
    assert_eq!(denied.state().state, FiberState::Pending);
    assert!(denied_seen.lock().unwrap().is_empty());
    assert!(observed.lock().unwrap().contains(&allowed.id()));
    assert!(observed.lock().unwrap().contains(&denied.id()));
    // Host reflection is deliberately independent of inject admission.
    assert_eq!(root.lookup_service::<Model>().unwrap().0, 7);
    denied.dispose().await.unwrap();
    allowed.dispose().await.unwrap();
    owner.dispose().await.unwrap();
}

#[tokio::test]
async fn refresh_rechecks_required_and_optional_consumers_without_restarting_unchanged_bindings() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let enabled = Arc::new(AtomicBool::new(false));
    let flag = enabled.clone();
    let (owner, mut publication) = provider(&root, move |value, _| {
        flag.load(Ordering::Acquire) && value.is_some()
    })
    .await;
    let required_seen = Arc::new(Mutex::new(Vec::new()));
    let required = consumer(
        &root,
        InjectSpec::none().require::<Model>(),
        required_seen.clone(),
    )
    .await;
    let optional_seen = Arc::new(Mutex::new(Vec::new()));
    let optional = consumer(
        &root,
        InjectSpec::none().optional::<Model>(),
        optional_seen.clone(),
    )
    .await;
    assert_eq!(required.state().state, FiberState::Pending);
    assert_eq!(*optional_seen.lock().unwrap(), [false]);
    enabled.store(true, Ordering::Release);
    publication.refresh().unwrap();
    assert_eq!(required.settle().await.unwrap().state, FiberState::Active);
    assert_eq!(optional.settle().await.unwrap().state, FiberState::Active);
    assert_eq!(*optional_seen.lock().unwrap(), [false, true]);
    let generation = required.state().generation_id;
    publication.set(Some(Arc::new(Model(9)))).unwrap();
    publication.refresh().unwrap();
    assert_eq!(required.settle().await.unwrap().generation_id, generation);
    assert_eq!(optional.settle().await.unwrap().state, FiberState::Active);
    assert_eq!(*required_seen.lock().unwrap(), [true]);
    enabled.store(false, Ordering::Release);
    publication.refresh().unwrap();
    assert_eq!(required.settle().await.unwrap().state, FiberState::Pending);
    assert_eq!(optional.settle().await.unwrap().state, FiberState::Active);
    assert_eq!(*optional_seen.lock().unwrap(), [false, true, false]);
    required.dispose().await.unwrap();
    optional.dispose().await.unwrap();
    owner.dispose().await.unwrap();
}

#[tokio::test]
async fn a_panicking_check_rejects_inject_and_can_recover_after_refresh() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let panic_now = Arc::new(AtomicBool::new(true));
    let flag = panic_now.clone();
    let (owner, publication) = provider(&root, move |_, _| {
        assert!(!flag.load(Ordering::Acquire), "fixture check failure");
        true
    })
    .await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let using = consumer(&root, InjectSpec::none().require::<Model>(), seen.clone()).await;
    assert_eq!(using.state().state, FiberState::Pending);
    assert!(seen.lock().unwrap().is_empty());
    panic_now.store(false, Ordering::Release);
    publication.refresh().unwrap();
    assert_eq!(using.settle().await.unwrap().state, FiberState::Active);
    using.dispose().await.unwrap();
    owner.dispose().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn provider_retirement_waits_for_a_check_already_using_its_value() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (entered, entering) = tokio::sync::oneshot::channel();
    let entered = Mutex::new(Some(entered));
    let (released, release) = std::sync::mpsc::channel();
    let release = Mutex::new(release);
    let first = AtomicBool::new(true);
    let (owner, _) = provider(&root, move |value, _| {
        if first.swap(false, Ordering::AcqRel) {
            entered.lock().unwrap().take().unwrap().send(()).unwrap();
            release.lock().unwrap().recv().unwrap();
            assert_eq!(value.unwrap().0, 7);
        }
        true
    })
    .await;
    let using_root = root.clone();
    let mounting = tokio::spawn(async move {
        consumer(
            &using_root,
            InjectSpec::none().require::<Model>(),
            Arc::default(),
        )
        .await
    });
    entering.await.unwrap();
    owner.request_retire();
    tokio::time::timeout(Duration::from_secs(2), async {
        while owner.state().state != FiberState::Unloading {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(owner.dispose_report().is_none());
    released.send(()).unwrap();
    let using = mounting.await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), owner.retire())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(using.settle().await.unwrap().state, FiberState::Pending);
    using.dispose().await.unwrap();
}

#[tokio::test]
async fn a_check_cannot_wait_for_its_own_consumer_lifecycle() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, _) = provider(&root, |_, caller| {
        let fiber = caller.fiber().unwrap();
        let error = fiber
            .settle()
            .now_or_never()
            .expect("recursive wait is rejected immediately")
            .unwrap_err();
        assert!(matches!(error, LifecycleError::RecursiveWait));
        true
    })
    .await;
    let using = consumer(&root, InjectSpec::none().require::<Model>(), Arc::default()).await;
    assert_eq!(using.state().state, FiberState::Active);
    using.dispose().await.unwrap();
    owner.dispose().await.unwrap();
}

#[tokio::test]
async fn apply_cannot_commit_a_check_result_from_before_the_value_changed() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, mut publication) =
        provider(&root, |value, _| value.is_some_and(|value| value.0 == 7)).await;
    let entered = Arc::new(tokio::sync::Notify::new());
    let resume = Arc::new(tokio::sync::Notify::new());
    let applications = Arc::new(AtomicUsize::new(0));
    let (start, finish, count) = (entered.clone(), resume.clone(), applications.clone());
    let plugin = FunctionPlugin::new("slow-consumer", move |_: PluginRunContext, _: Arc<()>| {
        let (start, finish, count) = (start.clone(), finish.clone(), count.clone());
        async move {
            count.fetch_add(1, Ordering::Relaxed);
            start.notify_one();
            finish.notified().await;
            Ok::<_, Infallible>(())
        }
    })
    .inject(InjectSpec::none().require::<Model>());
    let mounting = tokio::spawn(async move {
        root.spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
            .await
            .unwrap()
    });
    entered.notified().await;
    publication.set(Some(Arc::new(Model(8)))).unwrap();
    // No refresh: even an unannounced write invalidates an in-flight check proof.
    resume.notify_one();
    let using = mounting.await.unwrap();
    assert_eq!(using.state().state, FiberState::Pending);
    assert_eq!(applications.load(Ordering::Relaxed), 1);
    using.dispose().await.unwrap();
    owner.dispose().await.unwrap();
}

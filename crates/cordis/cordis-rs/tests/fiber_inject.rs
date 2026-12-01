use cordis_rs::{
    DependencyInfo, FiberState, InjectSpec, InterceptedService, Plugin, PluginRunContext,
    PreparedPlugin, Runtime, Service, ServiceLookupError, UpdateDecision, sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

struct A;
impl Service for A {
    const NAME: &'static str = "inject-info.a";
}
struct B;
impl Service for B {
    const NAME: &'static str = "inject-info.b";
}
impl InterceptedService for B {
    type Config = ();
    type Intercept = u8;
    fn merge(_: &mut (), _: &u8) {}
}

#[tokio::test]
async fn metadata_preserves_positions_flags_and_layers_without_granting_service_access() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let left = root.new_realm::<B>();
    let right = root.new_realm::<B>();
    let spec = InjectSpec::none()
        .optional::<A>()
        .require::<A>()
        .require_configured::<B>(1)
        .optional_configured::<B>(2)
        .require_in::<B>(left)
        .unwrap()
        .optional_in::<B>(right)
        .unwrap();
    let rows = spec.entries();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0].name, A::NAME);
    assert!(rows[0].required);
    assert!(rows[0].realm.is_none());
    assert_eq!(rows[1].rust_type, std::any::type_name::<B>());
    assert_eq!(rows[1].intercept_layers, 2);
    assert_eq!(rows[2].realm, Some(left));
    assert!(rows[2].required);
    assert_eq!(rows[3].realm, Some(right));
    assert!(!rows[3].required);
    let saved = Arc::new(Mutex::new(None));
    let out = saved.clone();
    let fiber = root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("inspect-only", move |ctx: PluginRunContext, _: Arc<()>| {
                    *out.lock().unwrap() = Some(ctx);
                    async { Ok::<_, Infallible>(()) }
                })
                .inject(InjectSpec::none().optional::<A>()),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let mut snapshot = fiber.inject().unwrap();
    snapshot[0].name = B::NAME;
    snapshot[0].required = true;
    assert_eq!(fiber.inject().unwrap()[0].name, A::NAME);
    let scope = saved.lock().unwrap().take().unwrap();
    assert!(matches!(
        scope.service_snapshot::<B>(),
        Err(ServiceLookupError::Undeclared { .. })
    ));
    assert!(matches!(
        scope.service_snapshot::<A>(),
        Err(ServiceLookupError::Missing { .. })
    ));
    fiber.dispose().await.unwrap();
    assert!(fiber.inject().is_none());
    assert_eq!(snapshot[0].name, B::NAME); // An owned historical copy remains data.
}

struct Changing {
    calls: Arc<AtomicUsize>,
    reject: Arc<AtomicBool>,
    observed: Arc<Mutex<Vec<Vec<DependencyInfo>>>>,
}
impl Plugin for Changing {
    type Config = u8;
    type Input = u8;
    type PrepareError = io::Error;
    type ApplyError = Infallible;
    fn name(&self) -> &str {
        "changing-inject-info"
    }
    fn prepare(&self, value: u8) -> Result<u8, io::Error> {
        if value == 99 {
            Err(io::Error::other("invalid input"))
        } else {
            Ok(value)
        }
    }
    fn inject(&self, input: &u8) -> InjectSpec {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if *input == 0 {
            InjectSpec::none().optional::<A>()
        } else {
            InjectSpec::none().optional::<B>()
        }
    }
    async fn apply(&self, ctx: PluginRunContext, _: &u8) -> Result<(), Infallible> {
        self.observed
            .lock()
            .unwrap()
            .push(ctx.fiber().unwrap().inject().unwrap());
        let reject = self.reject.clone();
        ctx.on_update_decision(move |_| {
            let reject = reject.clone();
            async move {
                if reject.load(Ordering::SeqCst) {
                    Err(io::Error::other("veto"))
                } else {
                    Ok(UpdateDecision::Keep)
                }
            }
        })
        .unwrap();
        Ok(())
    }
}
#[tokio::test]
async fn snapshot_reads_committed_inject_without_rerunning_business_code_or_exposing_candidates() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let calls = Arc::new(AtomicUsize::new(0));
    let reject = Arc::new(AtomicBool::new(true));
    let observed = Arc::new(Mutex::new(Vec::new()));
    let fiber = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                Changing {
                    calls: calls.clone(),
                    reject: reject.clone(),
                    observed: observed.clone(),
                },
                0,
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let original = fiber.inject().unwrap();
    assert_eq!(original[0].name, A::NAME);
    for _ in 0..3 {
        assert_eq!(fiber.inject().unwrap(), original);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(fiber.prepare_update::<Changing>(99).is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let candidate = fiber.prepare_update::<Changing>(1).unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(fiber.inject().unwrap(), original);
    assert!(
        fiber
            .update_prepared(candidate)
            .await
            .unwrap()
            .into_committed()
            .is_err()
    );
    assert_eq!(fiber.inject().unwrap(), original);
    reject.store(false, Ordering::SeqCst);
    let candidate = fiber.prepare_update::<Changing>(1).unwrap();
    fiber
        .update_prepared(candidate)
        .await
        .unwrap()
        .into_committed()
        .unwrap();
    assert_eq!(fiber.inject().unwrap()[0].name, B::NAME);
    assert_eq!(original[0].name, A::NAME);
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert_eq!(observed.lock().unwrap().last().unwrap()[0].name, B::NAME);
    fiber.dispose().await.unwrap();
    assert!(fiber.inject().is_none());
}

#[tokio::test]
async fn pending_and_failed_plugins_retain_their_declarations_until_final_disposal() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let pending = root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("waiting", |_, _: Arc<()>| async { Ok::<_, Infallible>(()) })
                    .inject(InjectSpec::none().require::<A>()),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(pending.state().state, FiberState::Pending);
    assert!(pending.inject().unwrap()[0].required);
    let failed = root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("failed", |_, _: Arc<()>| async {
                    Err::<(), _>(io::Error::other("apply failed"))
                })
                .inject(InjectSpec::none().optional::<A>()),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(failed.state().state, FiberState::Failed);
    assert!(!failed.inject().unwrap()[0].required);
    pending.dispose().await.unwrap();
    failed.dispose().await.unwrap();
    assert!(pending.inject().is_none());
    assert!(failed.inject().is_none());
}

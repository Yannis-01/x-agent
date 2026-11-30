use cordis_rs::{
    ConfigRef, FiberState, InjectSpec, LifecycleError, Plugin, PluginRunContext, PreparedPlugin,
    Runtime, UpdateDecision,
};
use std::{
    convert::Infallible,
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

struct Live {
    attempts: Arc<AtomicUsize>,
    reject: Arc<AtomicBool>,
    reference: Arc<Mutex<Option<ConfigRef<Live>>>>,
}
impl Plugin for Live {
    type Config = u32;
    type Input = u32;
    type PrepareError = io::Error;
    type ApplyError = Infallible;
    fn name(&self) -> &str {
        "live-config"
    }
    fn prepare(&self, value: u32) -> Result<u32, io::Error> {
        if value == 0 {
            Err(io::Error::other("zero"))
        } else {
            Ok(value)
        }
    }
    fn inject(&self, _: &u32) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, ctx: PluginRunContext, _: &u32) -> Result<(), Infallible> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        let reference = ctx.config_ref::<Self>().unwrap();
        *self.reference.lock().unwrap() = Some(reference.clone());
        let reject = self.reject.clone();
        ctx.on_update_decision(move |preview| {
            let (reference, reject) = (reference.clone(), reject.clone());
            async move {
                assert_eq!(
                    *preview.previous::<Live>().unwrap(),
                    *reference.snapshot().unwrap().input
                );
                assert!(preview.candidate::<Live>().is_some());
                if reject.load(Ordering::SeqCst) {
                    Err(io::Error::other("rejected"))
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
async fn keep_commits_input_through_stable_reference_without_reapplying() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let attempts = Arc::new(AtomicUsize::new(0));
    let reject = Arc::new(AtomicBool::new(false));
    let reference = Arc::new(Mutex::new(None));
    let plugin = Live {
        attempts: attempts.clone(),
        reject: reject.clone(),
        reference: reference.clone(),
    };
    let fiber = runtime
        .context()
        .spawn(PreparedPlugin::prepare(plugin, 1).unwrap())
        .await
        .unwrap();
    let before = fiber.state();
    let stable = reference.lock().unwrap().take().unwrap();
    let old = stable.snapshot().unwrap();
    assert_eq!(*old.input, 1);
    let stale = fiber.prepare_update::<Live>(9).unwrap();
    let update = fiber.prepare_update::<Live>(2).unwrap();
    let after = fiber
        .update_prepared(update)
        .await
        .unwrap()
        .into_committed()
        .unwrap();
    assert_eq!(after.state, FiberState::Active);
    assert_eq!(after.generation_id, before.generation_id);
    assert_eq!(after.config_revision, before.config_revision + 1);
    assert!(after.revision > before.revision);
    assert_eq!(*stable.snapshot().unwrap().input, 2);
    assert_eq!(*old.input, 1);
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert!(matches!(
        fiber.update_prepared(stale).await,
        Err(cordis_rs::UpdateError::NotCommitted(
            LifecycleError::StaleChange
        ))
    ));
    reject.store(true, Ordering::SeqCst);
    let denied = fiber.prepare_update::<Live>(3).unwrap();
    assert!(matches!(
        fiber.update_prepared(denied).await,
        Ok(cordis_rs::UpdateOutcome::Vetoed(_))
    ));
    assert_eq!(*stable.snapshot().unwrap().input, 2);
    assert_eq!(fiber.state().config_revision, after.config_revision);
    assert!(fiber.prepare_update::<Live>(0).is_err());
    fiber.restart().await.unwrap();
    assert!(stable.snapshot().is_err());
    let current = reference.lock().unwrap().take().unwrap();
    assert_eq!(*current.snapshot().unwrap().input, 2);
    fiber.dispose().await.unwrap();
    assert!(current.snapshot().is_err());
}

struct First;
impl cordis_rs::Service for First {
    const NAME: &'static str = "keep.first";
}
struct Second;
impl cordis_rs::Service for Second {
    const NAME: &'static str = "keep.second";
}
struct Reorder(Arc<AtomicUsize>);
impl Plugin for Reorder {
    type Config = bool;
    type Input = bool;
    type PrepareError = Infallible;
    type ApplyError = Infallible;
    fn name(&self) -> &str {
        "reorder"
    }
    fn prepare(&self, config: bool) -> Result<bool, Infallible> {
        Ok(config)
    }
    fn inject(&self, reversed: &bool) -> InjectSpec {
        if *reversed {
            InjectSpec::none().require::<Second>().require::<First>()
        } else {
            InjectSpec::none().require::<First>().require::<Second>()
        }
    }
    async fn apply(&self, ctx: PluginRunContext, _: &bool) -> Result<(), Infallible> {
        self.0.fetch_add(1, Ordering::SeqCst);
        ctx.on_update_decision(|_| async { Ok::<_, Infallible>(UpdateDecision::Keep) })
            .unwrap();
        Ok(())
    }
}

#[tokio::test]
async fn keep_preserves_generation_when_only_dependency_order_changes_and_still_detects_loss() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let provider = cordis_rs::sdk::FunctionPlugin::new(
        "services",
        |ctx: PluginRunContext, _: Arc<()>| async move {
            ctx.provide(Arc::new(First)).unwrap();
            ctx.provide(Arc::new(Second)).unwrap();
            Ok::<_, Infallible>(())
        },
    );
    let provider = runtime
        .context()
        .spawn(PreparedPlugin::prepare(provider, ()).unwrap())
        .await
        .unwrap();
    let attempts = Arc::new(AtomicUsize::new(0));
    let fiber = runtime
        .context()
        .spawn(PreparedPlugin::prepare(Reorder(attempts.clone()), false).unwrap())
        .await
        .unwrap();
    let generation = fiber.state().generation_id;
    let update = fiber.prepare_update::<Reorder>(true).unwrap();
    assert_eq!(
        fiber
            .update_prepared(update)
            .await
            .unwrap()
            .into_committed()
            .unwrap()
            .generation_id,
        generation
    );
    assert_eq!(fiber.settle().await.unwrap().generation_id, generation);
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    provider.dispose().await.unwrap();
    assert_eq!(fiber.settle().await.unwrap().state, FiberState::Pending);
    fiber.dispose().await.unwrap();
}

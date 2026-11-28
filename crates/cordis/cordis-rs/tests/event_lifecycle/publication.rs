use super::{Probe, Signal, TestPlugin};
use cordis_rs::{
    DispatchError, Event, EventRouting, FiberState, InjectSpec, Listener, ListenerOptions, Plugin,
    PluginRunContext, PreparedPlugin, ResourceError, Runtime, Service, ServiceLookupError,
};
use std::{
    convert::Infallible,
    future::ready,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio::runtime::Handle;

struct CandidateService;

impl Service for CandidateService {
    const NAME: &'static str = "event-lifecycle.candidate-service";
}

struct AlternativeService;

impl Service for AlternativeService {
    const NAME: &'static str = CandidateService::NAME;
}

struct CandidateSignal;

impl Event for CandidateSignal {
    const NAME: &'static str = "event-lifecycle.candidate-event";
    type Args = ();
    type Output = ();
}

struct AlternativeSignal;

impl Event for AlternativeSignal {
    const NAME: &'static str = CandidateSignal::NAME;
    type Args = bool;
    type Output = ();
}

struct ConflictingSignal;

impl Event for ConflictingSignal {
    const NAME: &'static str = CandidateSignal::NAME;
    type Args = usize;
    type Output = ();
}

struct ConflictingBatch {
    staged: Arc<AtomicUsize>,
    cleaned: Arc<AtomicUsize>,
}

impl Plugin for ConflictingBatch {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        "event-lifecycle.conflicting-batch"
    }

    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }

    fn inject(&self, (): &()) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, (): &()) -> Result<(), ResourceError> {
        let cleaned = self.cleaned.clone();
        ctx.defer("effect", move || async move {
            cleaned.fetch_add(1, Ordering::SeqCst);
            Ok::<(), Infallible>(())
        })?;
        ctx.publish(Arc::new(CandidateService))?;
        ctx.listen(
            ListenerOptions::global(),
            Listener::<CandidateSignal>::observer(|_, ()| async {
                panic!("失败候选不得被调用")
            }),
        )?;
        ctx.listen(
            ListenerOptions::global(),
            Listener::<ConflictingSignal>::observer(|_, _| ready(Ok(()))),
        )?;
        self.staged.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[tokio::test]
async fn event_type_conflict_rolls_back_service_and_listener_candidates_together() {
    let runtime = Runtime::new(Handle::current());
    let root = runtime.context();
    let existing = Arc::new(TestPlugin::default());
    existing.commit.notify_one();
    let retained = root
        .spawn(PreparedPlugin::prepare(Probe(existing.clone()), ()).unwrap())
        .await
        .unwrap();
    let staged = Arc::new(AtomicUsize::new(0));
    let cleaned = Arc::new(AtomicUsize::new(0));
    let failed = root
        .spawn(
            PreparedPlugin::prepare(
                ConflictingBatch {
                    staged: staged.clone(),
                    cleaned: cleaned.clone(),
                },
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();

    let snapshot = failed.state();
    assert_eq!(snapshot.state, FiberState::Failed);
    let failure = snapshot.failure.unwrap();
    assert!(matches!(
        failure.cause.downcast_ref::<ResourceError>(),
        Some(ResourceError::Event(DispatchError::EventTypeConflict(name))) if *name == CandidateSignal::NAME
    ));
    assert_eq!(staged.load(Ordering::SeqCst), 1);
    assert_eq!(cleaned.load(Ordering::SeqCst), 1);

    // 同名其他类型仍可查询或派发，证明回滚没有留下任何候选类型绑定。
    assert!(matches!(
        root.lookup_service::<AlternativeService>(),
        Err(ServiceLookupError::Missing { .. })
    ));
    root.notify_serial::<AlternativeSignal>(EventRouting::GlobalOnly, false)
        .await
        .unwrap();
    root.notify_serial::<CandidateSignal>(EventRouting::GlobalOnly, ())
        .await
        .unwrap();
    root.notify_serial::<Signal>(EventRouting::GlobalOnly, 1)
        .await
        .unwrap();
    assert_eq!(existing.observed.load(Ordering::SeqCst), 1);
    assert_eq!(retained.state().state, FiberState::Active);
    failed.dispose().await.unwrap();
    assert_eq!(cleaned.load(Ordering::SeqCst), 1);
    retained.dispose().await.unwrap();
}

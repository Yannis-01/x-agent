use super::*;
use cordis_rs::{CallbackError, Context, FiberHandle, LifecycleError};
use std::future::{Future, poll_fn};

#[derive(Default)]
struct CrossWait {
    listener: Mutex<Option<EffectHandle>>,
    target: Mutex<Option<FiberHandle>>,
    observer_waiting: Notify,
    observer_rejected: AtomicBool,
    cleanup_rejected: AtomicBool,
    wait_after_withdrawal: bool,
}

struct WaitingListener(Arc<CrossWait>);

impl Plugin for WaitingListener {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        "listener-wait-cycle"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::default()
    }

    async fn apply(&self, ctx: PluginRunContext, _: &Self::Input) -> Result<(), Self::ApplyError> {
        let state = self.0.clone();
        let listener = ctx.listen(
            ListenerOptions::global(),
            Listener::<Signal>::observer(move |listener, _| {
                let state = state.clone();
                async move {
                    if state.wait_after_withdrawal {
                        state.observer_waiting.notify_one();
                        listener.cancelled().await;
                    }
                    let target = state.target.lock().unwrap().clone().unwrap();
                    let mut wait = std::pin::pin!(target.wait_state(u64::MAX));
                    let result = poll_fn(|cx| {
                        let result = wait.as_mut().poll(cx);
                        if result.is_pending() {
                            state.observer_waiting.notify_one();
                        }
                        result
                    })
                    .await;
                    match result {
                        Err(LifecycleError::RecursiveWait) => {
                            state.observer_rejected.store(true, Ordering::Release);
                        }
                        Ok(snapshot) => assert_eq!(snapshot.state, FiberState::Disposed),
                        Err(error) => panic!("{error:?}"),
                    }
                    Ok(())
                }
            }),
        )?;
        *self.0.listener.lock().unwrap() = Some(listener);
        Ok(())
    }
}

struct DisposingOnClose(Arc<CrossWait>);

impl Plugin for DisposingOnClose {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        "listener-wait-cycle.cleanup"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::default()
    }

    async fn apply(&self, ctx: PluginRunContext, _: &Self::Input) -> Result<(), Self::ApplyError> {
        let state = self.0.clone();
        let listener = state.listener.lock().unwrap().clone().unwrap();
        ctx.defer("effect", move || async move {
            if let Err(error) = listener.dispose().await {
                assert!(matches!(error.kind(), CleanupFailureKind::RecursiveWait));
                state.cleanup_rejected.store(true, Ordering::Release);
            }
            Ok::<_, Infallible>(())
        })?;
        Ok(())
    }
}

#[tokio::test(start_paused = true)]
async fn listener_drain_breaks_cross_fiber_lifecycle_wait_cycle() {
    assert_listener_wait_cycle(false).await;
}

#[tokio::test(start_paused = true)]
async fn callback_rejects_lifecycle_wait_after_drain_registers_its_edge() {
    assert_listener_wait_cycle(true).await;
}

async fn assert_listener_wait_cycle(wait_after_withdrawal: bool) {
    let runtime = Runtime::new(Handle::current());
    let root = runtime.context();
    let state = Arc::new(CrossWait {
        wait_after_withdrawal,
        ..CrossWait::default()
    });
    let listener = root
        .spawn(PreparedPlugin::prepare(WaitingListener(state.clone()), ()).unwrap())
        .await
        .unwrap();
    let target = root
        .spawn(PreparedPlugin::prepare(DisposingOnClose(state.clone()), ()).unwrap())
        .await
        .unwrap();
    *state.target.lock().unwrap() = Some(target.clone());

    let emit = tokio::spawn(async move {
        root.notify_serial::<Signal>(EventRouting::GlobalOnly, 0)
            .await
    });
    timeout(Duration::from_secs(1), state.observer_waiting.notified())
        .await
        .unwrap();
    timeout(Duration::from_secs(1), target.dispose())
        .await
        .expect("关闭等待必须从可解除的边退出")
        .unwrap();
    timeout(Duration::from_secs(1), emit)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let cleanup_rejected = state.cleanup_rejected.load(Ordering::Acquire);
    let observer_rejected = state.observer_rejected.load(Ordering::Acquire);
    assert!(cleanup_rejected ^ observer_rejected);
    if wait_after_withdrawal {
        assert!(observer_rejected);
    }
    let listener_effect = state.listener.lock().unwrap().take().unwrap();
    listener_effect.dispose().await.unwrap();
    listener.dispose().await.unwrap();
}

struct RecursiveListener {
    emitter: Context,
    observed: Arc<AtomicUsize>,
}

impl Plugin for RecursiveListener {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        "listener-reentrant"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::default()
    }

    async fn apply(&self, ctx: PluginRunContext, _: &Self::Input) -> Result<(), Self::ApplyError> {
        let emitter = self.emitter.clone();
        let observed = self.observed.clone();
        ctx.listen(
            ListenerOptions::global(),
            Listener::<Signal>::observer(move |_, remaining| {
                let emitter = emitter.clone();
                let observed = observed.clone();
                async move {
                    observed.fetch_add(1, Ordering::AcqRel);
                    if remaining != 0 {
                        emitter
                            .notify_serial::<Signal>(EventRouting::GlobalOnly, remaining - 1)
                            .await
                            .map_err(CallbackError::with_source)?;
                    }
                    Ok(())
                }
            }),
        )?;
        Ok(())
    }
}

#[tokio::test(start_paused = true)]
async fn recursive_dispatch_to_same_occurrence_still_runs_distinct_callbacks() {
    let runtime = Runtime::new(Handle::current());
    let root = runtime.context();
    let observed = Arc::new(AtomicUsize::new(0));
    let fiber = root
        .spawn(
            PreparedPlugin::prepare(
                RecursiveListener {
                    emitter: root.clone(),
                    observed: observed.clone(),
                },
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    timeout(
        Duration::from_secs(1),
        root.notify_serial::<Signal>(EventRouting::GlobalOnly, 3),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(observed.load(Ordering::Acquire), 4);
    fiber.dispose().await.unwrap();
}

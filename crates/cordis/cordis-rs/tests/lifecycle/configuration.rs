use cordis_rs::{
    FiberHandle, FiberState, InjectSpec, LifecycleError, Plugin, PluginRunContext, PreparedPlugin,
    Runtime,
};
use std::{
    convert::Infallible,
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    runtime::Handle,
    sync::{Barrier, Notify},
    time::timeout,
};

struct Configurable {
    attempts: Arc<AtomicUsize>,
    rejected: Arc<AtomicBool>,
}

impl Plugin for Configurable {
    type Config = bool;
    type Input = bool;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "configurable"
    }

    fn prepare(&self, valid: bool) -> Result<bool, Infallible> {
        Ok(valid)
    }

    fn inject(&self, _: &bool) -> InjectSpec {
        InjectSpec::default()
    }

    async fn apply(&self, ctx: PluginRunContext, valid: &bool) -> Result<(), io::Error> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        if !valid {
            return Err(io::Error::other("测试配置的 apply 失败"));
        }
        let reject = self.rejected.clone();
        ctx.on_update(move |_| {
            let reject = reject.clone();
            async move {
                if reject.load(Ordering::SeqCst) {
                    return Err(io::Error::other("测试控制器拒绝"));
                }
                Ok(())
            }
        })
        .map_err(io::Error::other)?;
        Ok(())
    }
}

#[tokio::test]
async fn config_veto_preserves_state_and_committed_failed_input_is_not_retried_implicitly() {
    let runtime = Runtime::new(Handle::current());
    let attempts = Arc::new(AtomicUsize::new(0));
    let rejected = Arc::new(AtomicBool::new(true));
    let handle = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                Configurable {
                    attempts: attempts.clone(),
                    rejected: rejected.clone(),
                },
                true,
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let initial = handle.state();

    let denied = handle.prepare_update::<Configurable>(false).unwrap();
    assert!(matches!(
        handle.update_prepared(denied).await,
        Ok(cordis_rs::UpdateOutcome::Vetoed(_))
    ));
    assert_eq!(handle.state().generation_id, initial.generation_id);
    assert_eq!(handle.state().config_revision, initial.config_revision);

    rejected.store(false, Ordering::SeqCst);
    let stale = handle.prepare_update::<Configurable>(true).unwrap();
    let failing = handle.prepare_update::<Configurable>(false).unwrap();
    let failed = handle
        .update_prepared(failing)
        .await
        .unwrap()
        .into_committed()
        .unwrap();
    assert_eq!(failed.fiber_id, initial.fiber_id);
    assert_eq!(failed.state, FiberState::Failed);
    assert_eq!(failed.config_revision, initial.config_revision + 1);
    assert!(matches!(
        handle.update_prepared(stale).await,
        Err(cordis_rs::UpdateError::NotCommitted(
            LifecycleError::StaleChange
        ))
    ));
    assert_eq!(handle.settle().await.unwrap().state, FiberState::Failed);
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert_eq!(handle.restart().await.unwrap().state, FiberState::Failed);
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
    handle.dispose().await.unwrap();
}

struct AwaitPeer {
    peer: Arc<Mutex<Option<FiberHandle>>>,
    barrier: Arc<Barrier>,
    rejected: Arc<AtomicUsize>,
}

impl Plugin for AwaitPeer {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = Infallible;

    fn name(&self) -> &str {
        "await-peer"
    }
    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }
    fn inject(&self, (): &()) -> InjectSpec {
        InjectSpec::default()
    }

    async fn apply(&self, _ctx: PluginRunContext, (): &()) -> Result<(), Infallible> {
        let peer = self.peer.lock().unwrap().clone();
        if let Some(peer) = peer {
            self.barrier.wait().await;
            if matches!(peer.settle().await, Err(LifecycleError::RecursiveWait)) {
                self.rejected.fetch_add(1, Ordering::SeqCst);
            }
        }
        Ok(())
    }
}

#[tokio::test]
async fn rejecting_the_second_wait_breaks_the_two_fiber_cycle() {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let first_peer = Arc::new(Mutex::new(None));
    let second_peer = Arc::new(Mutex::new(None));
    let barrier = Arc::new(Barrier::new(2));
    let rejected = Arc::new(AtomicUsize::new(0));

    let first = context
        .spawn(
            PreparedPlugin::prepare(
                AwaitPeer {
                    peer: first_peer.clone(),
                    barrier: barrier.clone(),
                    rejected: rejected.clone(),
                },
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let second = context
        .spawn(
            PreparedPlugin::prepare(
                AwaitPeer {
                    peer: second_peer.clone(),
                    barrier,
                    rejected: rejected.clone(),
                },
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    *first_peer.lock().unwrap() = Some(second.clone());
    *second_peer.lock().unwrap() = Some(first.clone());

    let (one, two) = timeout(Duration::from_secs(2), async {
        tokio::join!(first.restart(), second.restart())
    })
    .await
    .expect("等待图应拒绝第二条形成环的边");
    assert_eq!(one.unwrap().state, FiberState::Active);
    assert_eq!(two.unwrap().state, FiberState::Active);
    assert_eq!(rejected.load(Ordering::SeqCst), 1);
    first.dispose().await.unwrap();
    second.dispose().await.unwrap();
}

struct WaitForVeto(Arc<Notify>);

impl Plugin for WaitForVeto {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "wait-for-veto"
    }
    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }
    fn inject(&self, (): &()) -> InjectSpec {
        InjectSpec::default()
    }

    async fn apply(&self, ctx: PluginRunContext, (): &()) -> Result<(), io::Error> {
        let entered = self.0.clone();
        ctx.on_update(move |_| {
            let entered = entered.clone();
            async move {
                entered.notify_one();
                std::future::pending::<Result<(), io::Error>>().await
            }
        })
        .map_err(io::Error::other)?;
        Ok(())
    }
}

#[tokio::test]
async fn dropping_a_veto_waiter_before_commit_preserves_the_configuration() {
    let runtime = Runtime::new(Handle::current());
    let entered = Arc::new(Notify::new());
    let handle = runtime
        .context()
        .spawn(PreparedPlugin::prepare(WaitForVeto(entered.clone()), ()).unwrap())
        .await
        .unwrap();
    let original = handle.state();
    let prepared = handle.prepare_update::<WaitForVeto>(()).unwrap();
    let operation = handle.clone();
    let update = tokio::spawn(async move { operation.update_prepared(prepared).await });

    timeout(Duration::from_secs(2), entered.notified())
        .await
        .unwrap();
    update.abort();
    assert!(update.await.unwrap_err().is_cancelled());

    let state = timeout(Duration::from_secs(2), handle.settle())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(state.config_revision, original.config_revision);
    assert_eq!(state.generation_id, original.generation_id);
    handle.dispose().await.unwrap();
}

#[derive(Clone, Copy)]
enum PreparationAction {
    Return,
    PanicInPrepare,
    PanicInInject,
}

struct PanicInPreparation {
    panic_in_name: bool,
}

impl Plugin for PanicInPreparation {
    type Config = PreparationAction;
    type Input = PreparationAction;
    type PrepareError = Infallible;
    type ApplyError = Infallible;

    fn name(&self) -> &str {
        assert!(!self.panic_in_name, "故意触发名称 panic");
        "prepare-panic"
    }

    fn prepare(&self, action: PreparationAction) -> Result<PreparationAction, Infallible> {
        assert!(
            !matches!(action, PreparationAction::PanicInPrepare),
            "故意触发配置准备 panic"
        );
        Ok(action)
    }

    fn inject(&self, input: &PreparationAction) -> InjectSpec {
        assert!(
            !matches!(input, PreparationAction::PanicInInject),
            "故意触发依赖声明 panic"
        );
        InjectSpec::default()
    }

    async fn apply(&self, _ctx: PluginRunContext, _: &PreparationAction) -> Result<(), Infallible> {
        Ok(())
    }
}

#[tokio::test]
async fn preparation_panics_never_admit_a_fiber_or_change_a_committed_configuration() {
    use cordis_rs::{PreparationError, UpdatePreparationError};

    let runtime = Runtime::new(Handle::current());
    let name = PreparedPlugin::prepare(
        PanicInPreparation {
            panic_in_name: true,
        },
        PreparationAction::Return,
    );
    assert!(matches!(name, Err(PreparationError::Panicked)));
    for action in [
        PreparationAction::PanicInPrepare,
        PreparationAction::PanicInInject,
    ] {
        assert!(matches!(
            PreparedPlugin::prepare(
                PanicInPreparation {
                    panic_in_name: false
                },
                action
            ),
            Err(PreparationError::Panicked),
        ));
    }
    assert!(runtime.snapshot().fibers.is_empty());

    let prepared = PreparedPlugin::prepare(
        PanicInPreparation {
            panic_in_name: false,
        },
        PreparationAction::Return,
    )
    .unwrap();
    let fiber = runtime.context().spawn(prepared).await.unwrap();
    let original = fiber.state();
    for action in [
        PreparationAction::PanicInPrepare,
        PreparationAction::PanicInInject,
    ] {
        assert!(matches!(
            fiber.prepare_update::<PanicInPreparation>(action),
            Err(UpdatePreparationError::Preparation(
                PreparationError::Panicked
            )),
        ));
    }
    let kept = fiber.settle().await.unwrap();
    assert_eq!(kept.config_revision, original.config_revision);
    assert_eq!(kept.generation_id, original.generation_id);
    fiber.dispose().await.unwrap();
}

struct DropBomb(bool);

impl Drop for DropBomb {
    fn drop(&mut self) {
        assert!(!self.0, "故意在更新交接时停止仲裁任务");
    }
}

struct AbortDuringUpdate(Arc<Notify>);

impl Plugin for AbortDuringUpdate {
    type Config = bool;
    type Input = DropBomb;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "abort-during-update"
    }
    fn prepare(&self, bomb: bool) -> Result<DropBomb, Infallible> {
        Ok(DropBomb(bomb))
    }
    fn inject(&self, _: &DropBomb) -> InjectSpec {
        InjectSpec::default()
    }

    async fn apply(&self, ctx: PluginRunContext, _: &DropBomb) -> Result<(), io::Error> {
        let cleaned = self.0.clone();
        ctx.defer("effect", move || async move {
            cleaned.notify_one();
            Ok::<(), io::Error>(())
        })
        .map_err(io::Error::other)?;
        Ok(())
    }
}

#[tokio::test]
async fn an_aborted_lifecycle_driver_hands_active_generation_cleanup_to_the_executor() {
    let runtime = Runtime::new(Handle::current());
    let cleaned = Arc::new(Notify::new());
    let fiber = runtime
        .context()
        .spawn(PreparedPlugin::prepare(AbortDuringUpdate(cleaned.clone()), true).unwrap())
        .await
        .unwrap();
    let replacement = fiber.prepare_update::<AbortDuringUpdate>(false).unwrap();

    assert!(matches!(
        fiber.update_prepared(replacement).await,
        Err(cordis_rs::UpdateError::OutcomeUnknown(
            LifecycleError::DriverStopped
        ))
    ));
    timeout(Duration::from_secs(2), cleaned.notified())
        .await
        .unwrap();
    assert!(runtime.snapshot().fibers.is_empty());
}

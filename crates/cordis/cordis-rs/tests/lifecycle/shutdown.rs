use super::Counter;
use cordis_rs::{
    CleanupFailureKind, FiberState, GenerationClosed, InjectSpec, LogLevel, ObservationFilter,
    ObservationKind, ObservationTopic, Plugin, PluginRunContext, PreparedPlugin, Runtime,
};
use std::{
    convert::Infallible,
    fmt,
    future::ready,
    io,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{runtime::Handle, sync::Notify, time::timeout};

#[derive(Debug)]
struct UnformattableCleanupError;

impl fmt::Display for UnformattableCleanupError {
    fn fmt(&self, _: &mut fmt::Formatter<'_>) -> fmt::Result {
        panic!("运行时日志不能触发插件错误的 Display")
    }
}

impl std::error::Error for UnformattableCleanupError {}

struct FailedCleanup;

impl Plugin for FailedCleanup {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = GenerationClosed;

    fn name(&self) -> &str {
        "unformattable-cleanup-error"
    }

    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }

    fn inject(&self, (): &()) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, (): &()) -> Result<(), GenerationClosed> {
        ctx.defer("effect", || ready(Err(UnformattableCleanupError)))?;
        Ok(())
    }
}

#[tokio::test]
async fn cleanup_error_formatting_does_not_change_disposal_result() {
    let runtime = Runtime::new(Handle::current());
    let logged = Arc::new(Notify::new());
    let _subscription = runtime.observations().subscribe(ObservationFilter::All, {
        let logged = logged.clone();
        move |record| {
            if let ObservationKind::Log {
                channel,
                level: LogLevel::Warn,
                message,
            } = &record.kind
                && &**channel == "cordis.lifecycle"
                && message.contains("清理 effect 失败：清理动作返回错误")
            {
                logged.notify_one();
            }
            ready(Ok(()))
        }
    });
    let fiber = runtime
        .context()
        .spawn(PreparedPlugin::prepare(FailedCleanup, ()).unwrap())
        .await
        .unwrap();

    let report = timeout(Duration::from_secs(1), fiber.dispose())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(report.final_snapshot.state, FiberState::Disposed);
    assert!(matches!(
        report.cleanup_failures.as_ref(),
        [failure] if matches!(failure.kind(), CleanupFailureKind::Action(source)
            if source.is::<UnformattableCleanupError>())
    ));
    timeout(Duration::from_secs(1), logged.notified())
        .await
        .unwrap();
}

struct BlockingCleanup {
    entered: Arc<Notify>,
    release: Arc<Notify>,
}

impl Plugin for BlockingCleanup {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "blocking-cleanup"
    }

    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }

    fn inject(&self, (): &()) -> InjectSpec {
        InjectSpec::default()
    }

    async fn apply(&self, ctx: PluginRunContext, (): &()) -> Result<(), io::Error> {
        let entered = self.entered.clone();
        let release = self.release.clone();
        ctx.defer("effect", move || async move {
            entered.notify_one();
            release.notified().await;
            Ok::<(), io::Error>(())
        })
        .map_err(io::Error::other)?;
        Ok(())
    }
}

#[tokio::test(start_paused = true)]
async fn replace_instance_admits_successor_only_after_old_cleanup_and_unlink() {
    let runtime = Runtime::new(Handle::current());
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let first = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                BlockingCleanup {
                    entered: entered.clone(),
                    release: release.clone(),
                },
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let applications = Arc::new(AtomicUsize::new(0));
    let candidate = PreparedPlugin::prepare(Counter(applications.clone()), ()).unwrap();
    let replacing = tokio::spawn({
        let first = first.clone();
        async move { first.replace_instance(candidate).await }
    });
    timeout(Duration::from_secs(1), entered.notified())
        .await
        .unwrap();

    // 让已就绪的替换任务推进到等待屏障，再观察真实 Registry 和 apply 次数。
    tokio::time::sleep(Duration::from_millis(1)).await;
    let residents = runtime.snapshot().fibers;
    assert_eq!(residents.len(), 1);
    assert_eq!(residents[0].fiber_id, first.id());
    assert_eq!(residents[0].state, FiberState::Unloading);
    assert_eq!(applications.load(Ordering::SeqCst), 0);
    assert!(!replacing.is_finished());

    release.notify_one();
    let successor = timeout(Duration::from_secs(1), replacing)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_ne!(successor.id(), first.id());
    assert_eq!(first.state().state, FiberState::Disposed);
    assert_eq!(successor.state().state, FiberState::Active);
    assert_eq!(applications.load(Ordering::SeqCst), 1);
    let residents = runtime.snapshot().fibers;
    assert_eq!(residents.len(), 1);
    assert_eq!(residents[0].fiber_id, successor.id());
    successor.dispose().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observation_callbacks_see_termination_after_cleanup_and_registry_unlink() {
    let runtime = Runtime::new(Handle::current());
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let unloading_observed = Arc::new(Notify::new());
    let removed_observed = Arc::new(Notify::new());
    let fiber = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                BlockingCleanup {
                    entered: entered.clone(),
                    release: release.clone(),
                },
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let fiber_id = fiber.id();

    let _subscription =
        runtime
            .observations()
            .subscribe(ObservationFilter::Topic(ObservationTopic::Fiber), {
                let runtime = runtime.clone();
                let handle = fiber.clone();
                let unloading_observed = unloading_observed.clone();
                let removed_observed = removed_observed.clone();
                move |record| {
                    match &record.kind {
                        ObservationKind::FiberStateChanged(state)
                            if state.fiber_id == fiber_id
                                && state.state == FiberState::Unloading =>
                        {
                            let residents = runtime.snapshot().fibers;
                            assert!(residents.iter().any(|entry| entry.fiber_id == fiber_id));
                            assert_eq!(handle.state().state, FiberState::Unloading);
                            unloading_observed.notify_one();
                        }
                        ObservationKind::FiberRemoved {
                            fiber_id: removed_id,
                        } if *removed_id == fiber_id => {
                            assert!(
                                !runtime
                                    .snapshot()
                                    .fibers
                                    .iter()
                                    .any(|entry| entry.fiber_id == fiber_id)
                            );
                            assert_eq!(handle.state().state, FiberState::Disposed);
                            removed_observed.notify_one();
                        }
                        _ => {}
                    }
                    ready(Ok(()))
                }
            });

    let disposing = tokio::spawn(async move { fiber.dispose().await.unwrap() });
    timeout(Duration::from_secs(2), entered.notified())
        .await
        .unwrap();
    timeout(Duration::from_secs(2), unloading_observed.notified())
        .await
        .unwrap();
    assert!(!disposing.is_finished());
    release.notify_one();
    assert_eq!(
        timeout(Duration::from_secs(2), disposing)
            .await
            .unwrap()
            .unwrap()
            .final_snapshot
            .state,
        FiberState::Disposed
    );
    timeout(Duration::from_secs(2), removed_observed.notified())
        .await
        .unwrap();
}

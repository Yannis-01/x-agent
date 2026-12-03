use background_jobs_contracts::services::{
    DrainError, LaunchScheduler, SchedulerBackend, SchedulerService,
};
// 调度器由 Cordis 代次收束，持久化尾部继续由实际任务持有实例锁。

use super::shutdown::{ShutdownSignal, wait_for_shutdown};
use cordis_plugin_sdk::{GenerationCancellation, InjectSpec, Plugin, PluginRunContext, Service};
use futures_util::{
    FutureExt,
    future::{BoxFuture, Shared},
};
use std::{
    convert::Infallible,
    fs::File,
    io,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::watch;

#[derive(Clone)]
struct Running {
    stop: watch::Sender<bool>,
    completion: Shared<BoxFuture<'static, Result<(), DrainError>>>,
}

struct ManagedScheduler<S> {
    cancellation: GenerationCancellation,
    budget: Duration,
    state: Mutex<SchedulerState<S>>,
}

struct SchedulerState<S> {
    launch: Option<LaunchScheduler<S>>,
    running: Option<Running>,
}

impl<S: Send + Sync + 'static> ManagedScheduler<S> {
    pub(super) fn start(
        &self,
        state: S,
        parent: watch::Receiver<bool>,
        instance_lock: Arc<File>,
    ) -> io::Result<()> {
        let mut owned = self
            .state
            .lock()
            .map_err(|_| io::Error::other("scheduler state lock is poisoned"))?;
        if self.cancellation.is_cancelled() {
            return Err(io::Error::other("scheduler generation closed"));
        }
        let launch = owned
            .launch
            .take()
            .ok_or_else(|| io::Error::other("scheduler already started"))?;
        let (stop, signal) = watch::channel(*parent.borrow() || parent.has_changed().is_err());
        let parent_stop = stop.clone();
        let task = tokio::spawn(async move {
            let _guard = instance_lock;
            let mut work = launch(state, signal);
            tokio::select! {
                biased;
                () = wait_for_shutdown(Some(ShutdownSignal(parent))) => {
                    parent_stop.send_replace(true);
                    work.await
                }
                result = &mut work => result,
            }
        });
        let budget = self.budget;
        let completion = async move {
            // 超时只停止观测，不中断持有实例锁的实际任务。显式停机和卸载共用这次排空。
            tokio::time::timeout(budget, task)
                .await
                .map_err(|_| DrainError::TimedOut)?
                .map_err(io::Error::other)
                .and_then(|result| result)
                .map_err(|error| DrainError::Task(Arc::new(error)))
        }
        .boxed()
        .shared();
        owned.running = Some(Running { stop, completion });
        Ok(())
    }

    pub(super) async fn drain(&self) -> Result<(), DrainError> {
        let running = {
            let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            // 未启动的配置在锁外释放。先封闭接纳，再观测同一个收束结果。
            (state.launch.take(), state.running.clone())
        };
        drop(running.0);
        if let Some(running) = running.1 {
            running.stop.send_replace(true);
            running.completion.await?;
        }
        Ok(())
    }
}

pub struct SchedulerPlugin<S>(std::marker::PhantomData<fn() -> S>);
impl<S> SchedulerPlugin<S> {
    pub const fn new() -> Self {
        Self(std::marker::PhantomData)
    }
}

impl<S> Default for SchedulerPlugin<S> {
    fn default() -> Self {
        Self::new()
    }
}

impl<S: Send + Sync + 'static> Plugin for SchedulerPlugin<S> {
    type Config = (LaunchScheduler<S>, Duration);
    type Input = (Mutex<Option<LaunchScheduler<S>>>, Duration);
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        SchedulerService::<S>::NAME
    }

    fn prepare(&self, (launch, budget): Self::Config) -> Result<Self::Input, Infallible> {
        Ok((Mutex::new(Some(launch)), budget))
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        (launch, budget): &Self::Input,
    ) -> Result<(), io::Error> {
        let launch = launch
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
            .ok_or_else(|| io::Error::other("scheduler requires a new launch configuration"))?;
        let scheduler = Arc::new(ManagedScheduler {
            cancellation: ctx.cancellation(),
            budget: *budget,
            state: Mutex::new(SchedulerState {
                launch: Some(launch),
                running: None,
            }),
        });
        let retired = scheduler.clone();
        ctx.defer("effect", move || async move { retired.drain().await })
            .map_err(io::Error::other)?;
        ctx.provide(Arc::new(SchedulerService::new(ManagedBackend(scheduler))))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

struct ManagedBackend<S>(Arc<ManagedScheduler<S>>);
impl<S: Send + Sync + 'static> SchedulerBackend<S> for ManagedBackend<S> {
    fn start(&self, state: S, parent: watch::Receiver<bool>, lease: Arc<File>) -> io::Result<()> {
        self.0.start(state, parent, lease)
    }
    fn drain(&self) -> BoxFuture<'_, Result<(), DrainError>> {
        self.0.drain().boxed()
    }
}

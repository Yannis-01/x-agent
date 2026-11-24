//! 调度器由 Cordis 代次收束，持久化尾部继续由实际任务持有实例锁。

use super::{ShutdownSignal, wait_for_shutdown};
use crate::ServerState;
use cordis_kernel::{ApplyContext, GenerationCancellation, InjectSpec, Plugin, Service};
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

pub(super) type SchedulerFuture = BoxFuture<'static, io::Result<()>>;
pub(super) type LaunchScheduler =
    Box<dyn FnOnce(ServerState, watch::Receiver<bool>) -> SchedulerFuture + Send + Sync>;

#[derive(Clone, Debug, thiserror::Error)]
pub(super) enum DrainError {
    #[error("Turn drain did not finish")]
    TimedOut,
    #[error(transparent)]
    Task(Arc<io::Error>),
}

impl From<DrainError> for io::Error {
    fn from(error: DrainError) -> Self {
        let kind = match &error {
            DrainError::TimedOut => io::ErrorKind::TimedOut,
            DrainError::Task(source) => source.kind(),
        };
        Self::new(kind, error)
    }
}

#[derive(Clone)]
struct Running {
    stop: watch::Sender<bool>,
    completion: Shared<BoxFuture<'static, Result<(), DrainError>>>,
}

pub(super) struct SchedulerService {
    cancellation: GenerationCancellation,
    budget: Duration,
    state: Mutex<SchedulerState>,
}

struct SchedulerState {
    launch: Option<LaunchScheduler>,
    running: Option<Running>,
}

impl Service for SchedulerService {
    const NAME: &'static str = "codeagent.turns.scheduler";
}

impl SchedulerService {
    pub(super) fn start(
        &self,
        state: ServerState,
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

pub(super) struct SchedulerPlugin;

impl Plugin for SchedulerPlugin {
    type Config = (LaunchScheduler, Duration);
    type Input = (Mutex<Option<LaunchScheduler>>, Duration);
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        SchedulerService::NAME
    }

    fn prepare(&self, (launch, budget): Self::Config) -> Result<Self::Input, Infallible> {
        Ok((Mutex::new(Some(launch)), budget))
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: ApplyContext,
        (launch, budget): &Self::Input,
    ) -> Result<(), io::Error> {
        let launch = launch
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
            .ok_or_else(|| io::Error::other("scheduler requires a new launch configuration"))?;
        let scheduler = Arc::new(SchedulerService {
            cancellation: ctx.cancellation(),
            budget: *budget,
            state: Mutex::new(SchedulerState {
                launch: Some(launch),
                running: None,
            }),
        });
        let retired = scheduler.clone();
        ctx.effect(move || async move { retired.drain().await })
            .map_err(io::Error::other)?;
        ctx.provide(scheduler).map_err(io::Error::other)?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "../../tests/unit/service/scheduler_plugin/tests.rs"]
mod tests;

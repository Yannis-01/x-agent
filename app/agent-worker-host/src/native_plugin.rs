//! Worker Host 插件负责通过当前代次提供实际的本机协议会话。

use crate::{
    InterruptedInvocation,
    rpc::{LocalWorkerHost, ReadOnlyWorker, WorkerReadError, WorkerRpcConfig},
};
use agent_config::ConfigSnapshot;
use cordis_kernel::{ApplyContext, GenerationCancellation, InjectSpec, Plugin, Service};
use std::{
    convert::Infallible,
    future::Future,
    io,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};
use tokio::sync::Notify;
use tonic::Status;

pub struct WorkerHostPlugin;

/// 提供当前宿主代次的会话入口。已接纳会话计入退役时的排空屏障。
pub struct WorkerHostService {
    generation: Arc<WorkerHostGeneration>,
}

impl Service for WorkerHostService {
    const NAME: &'static str = "codeagent.worker-host";
}

impl WorkerHostService {
    pub fn is_available(&self) -> bool {
        !self.generation.cancellation.is_cancelled()
    }

    pub fn active_connections(&self) -> usize {
        self.generation.active_count()
    }

    /// 候选连接继续执行原来的握手和探测，代次结束时一并停止接纳。
    pub fn open_candidate(
        &self,
        config: WorkerRpcConfig,
        worker: impl ReadOnlyWorker,
        report_interruption: impl Fn(InterruptedInvocation) + Send + Sync + 'static,
        snapshot: &ConfigSnapshot,
        p95_baseline: Option<Duration>,
        probe: impl Future<Output = Result<(), WorkerReadError>> + Send + 'static,
    ) -> Result<LocalWorkerHost, Status> {
        if !self.is_available() {
            return Err(Status::unavailable("worker host generation is unavailable"));
        }
        LocalWorkerHost::with_published_profile(
            config,
            worker,
            report_interruption,
            snapshot,
            p95_baseline,
            probe,
        )
        .map(|host| host.with_generation(Arc::clone(&self.generation)))
    }
}

impl Plugin for WorkerHostPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        WorkerHostService::NAME
    }

    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }

    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: ApplyContext, _: &()) -> Result<(), io::Error> {
        let generation = Arc::new(WorkerHostGeneration {
            cancellation: ctx.cancellation(),
            active: Mutex::new(0),
            idle: Notify::new(),
        });
        // 先登记排空责任，再发布入口，保证任何可用实例都拥有对应的清理动作。
        let owned = Arc::clone(&generation);
        ctx.effect(move || async move {
            owned.drain().await;
            Ok::<_, Infallible>(())
        })
        .map_err(io::Error::other)?;
        ctx.provide(Arc::new(WorkerHostService { generation }))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

pub(crate) struct WorkerHostGeneration {
    cancellation: GenerationCancellation,
    active: Mutex<usize>,
    idle: Notify,
}

impl WorkerHostGeneration {
    fn active_count(&self) -> usize {
        *self.active.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn enter(&self) -> Option<ActiveSession<'_>> {
        let mut active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        if self.cancellation.is_cancelled() {
            return None;
        }
        *active += 1;
        Some(ActiveSession(self))
    }

    pub(crate) async fn cancelled(&self) {
        self.cancellation.cancelled().await;
    }

    async fn drain(&self) {
        while self.active_count() != 0 {
            // 单一清理等待者使用 notify_one 的存储许可来覆盖检查与等待之间的空窗。
            self.idle.notified().await;
        }
    }
}

pub(crate) struct ActiveSession<'a>(&'a WorkerHostGeneration);

impl Drop for ActiveSession<'_> {
    fn drop(&mut self) {
        let mut active = self.0.active.lock().unwrap_or_else(PoisonError::into_inner);
        *active -= 1;
        if *active == 0 {
            self.0.idle.notify_one();
        }
    }
}

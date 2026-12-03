//! 本机执行器的 Cordis 服务将候选启动与同一 Worker Host 代次绑定。

use crate::executor::{
    RunningWorker, WorkerInvocationMode, WorkerProcessError, WorkerStateStartup, WorkerTermination,
};
use configuration_and_feature_flags_contracts::services::ProfileView;
use cordis_plugin_sdk::{GenerationCancellation, InjectSpec, Plugin, PluginRunContext, Service};
use core_runtime_services::worker_host::{
    InterruptedInvocation, WorkerHostService,
    rpc::{ReadOnlyWorker, WorkerReadError},
};
use plugin_framework_contracts::plugin_management::{PackageView, PluginRouting};
use std::{
    convert::Infallible,
    future::Future,
    io,
    path::Path,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};
use tokio::sync::Notify;

pub struct ExecutorPlugin;

pub struct ExecutorService {
    worker_host: Arc<WorkerHostService>,
    cancellation: GenerationCancellation,
    launches: Mutex<LaunchState>,
    idle: Notify,
}

#[derive(Default)]
struct LaunchState {
    in_progress: usize,
    workers: Vec<WorkerTermination>,
}

impl Service for ExecutorService {
    const NAME: &'static str = "codeagent.executor";
}

impl ExecutorService {
    pub fn is_available(&self) -> bool {
        !self.cancellation.is_cancelled() && self.worker_host.is_available()
    }

    /// 启动许可覆盖候选创建和清理登记，关停等待已接纳的启动完成。
    #[allow(clippy::too_many_arguments)]
    pub fn launch_verified_with_live_profile_guarded<Permit>(
        &self,
        router: &mut dyn PluginRouting,
        package: &dyn PackageView,
        worker_data_dir: &Path,
        host_adapter: impl ReadOnlyWorker,
        report_interruption: impl Fn(InterruptedInvocation) + Send + Sync + 'static,
        profile: impl Into<ProfileView>,
        p95_baseline: Option<Duration>,
        probe: impl Future<Output = Result<(), WorkerReadError>> + Send + 'static,
        lifetime_guard: impl Send + 'static,
        invocation_mode: Option<WorkerInvocationMode>,
        startup_state: WorkerStateStartup,
        acquire_creation_permit: impl FnOnce() -> io::Result<Permit>,
    ) -> Result<RunningWorker, WorkerProcessError> {
        let profile = profile.into();
        let launch = self.begin_launch()?;
        let worker = RunningWorker::launch_with_worker_host(
            self.worker_host.as_ref(),
            router,
            package,
            worker_data_dir,
            host_adapter,
            report_interruption,
            profile,
            p95_baseline,
            probe,
            lifetime_guard,
            invocation_mode,
            startup_state,
            || {
                if !self.is_available() {
                    return Err(io::Error::other("executor generation is unavailable"));
                }
                acquire_creation_permit()
            },
        )?;
        launch.register(worker.termination());
        Ok(worker)
    }

    fn begin_launch(&self) -> Result<LaunchLease<'_>, WorkerProcessError> {
        let mut state = self.launches.lock().unwrap_or_else(PoisonError::into_inner);
        if !self.is_available() {
            return Err(WorkerProcessError::ServiceUnavailable);
        }
        state.in_progress += 1;
        Ok(LaunchLease(self))
    }

    async fn stop_workers(&self) -> io::Result<()> {
        let workers = loop {
            {
                let mut state = self.launches.lock().unwrap_or_else(PoisonError::into_inner);
                if state.in_progress == 0 {
                    break std::mem::take(&mut state.workers);
                }
            }
            self.idle.notified().await;
        };
        for worker in &workers {
            worker.request();
        }
        // 某个监督器失败仍等待其余进程回收。
        let mut result = Ok(());
        for worker in workers {
            if let Err(error) = worker.wait().await
                && result.is_ok()
            {
                result = Err(error);
            }
        }
        result
    }
}

struct LaunchLease<'a>(&'a ExecutorService);

impl LaunchLease<'_> {
    fn register(&self, worker: WorkerTermination) {
        let mut state = self
            .0
            .launches
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        state.workers.retain(|existing| !existing.stopped_cleanly());
        state.workers.push(worker);
    }
}

impl Drop for LaunchLease<'_> {
    fn drop(&mut self) {
        let mut state = self
            .0
            .launches
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        state.in_progress -= 1;
        if state.in_progress == 0 {
            self.0.idle.notify_one();
        }
    }
}

impl Plugin for ExecutorPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        ExecutorService::NAME
    }

    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }

    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none().require::<WorkerHostService>()
    }

    async fn apply(&self, ctx: PluginRunContext, _: &()) -> Result<(), io::Error> {
        let service = Arc::new(ExecutorService {
            worker_host: ctx
                .service_snapshot::<WorkerHostService>()
                .map_err(io::Error::other)?,
            cancellation: ctx.cancellation(),
            launches: Mutex::default(),
            idle: Notify::new(),
        });
        let owned = Arc::clone(&service);
        ctx.defer("effect", move || async move { owned.stop_workers().await })
            .map_err(io::Error::other)?;
        ctx.provide(service).map_err(io::Error::other)?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "../../tests/unit/plugin/executor/tests.rs"]
mod tests;

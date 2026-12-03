use super::shutdown::{ShutdownSignal, wait_for_shutdown};
use background_jobs_contracts::services::{
    SupervisedLaunch, SupervisionBackend, WasiHealthConfig, WasiHealthService,
    WorkerSupervisionConfig, WorkerSupervisionService,
};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service};
use futures_util::{
    FutureExt,
    future::{BoxFuture, Shared},
};
use std::{
    convert::Infallible,
    fs::File,
    io,
    sync::{Arc, Mutex},
};
use tokio::{
    sync::{oneshot, watch},
    task::JoinHandle,
};
struct ManagedSupervisionBackend<T>(Arc<T>);
type Task = JoinHandle<io::Result<()>>;
type Launch = SupervisedLaunch;

struct SupervisedRun {
    stop: watch::Sender<bool>,
    completion: Shared<BoxFuture<'static, Result<(), Arc<io::Error>>>>,
}

impl SupervisedRun {
    fn new() -> (Self, oneshot::Sender<Task>) {
        let (register, job) = oneshot::channel::<Task>();
        let completion = async move {
            match job.await {
                Ok(job) => job
                    .await
                    .map_err(io::Error::other)
                    .and_then(|result| result),
                // 装配取消时可能尚未启动任务。
                Err(_) => Ok(()),
            }
            .map_err(Arc::new)
        }
        .boxed()
        .shared();
        (
            Self {
                stop: watch::channel(false).0,
                completion,
            },
            register,
        )
    }

    async fn stop_and_join(&self) -> io::Result<()> {
        self.stop.send_replace(true);
        self.completion
            .clone()
            .await
            .map_err(|cause| io::Error::new(cause.kind(), cause))
    }
}

pub(super) struct ManagedWorkerSupervisionService(SupervisedRun);

impl ManagedWorkerSupervisionService {
    pub(super) async fn stop_and_join(&self) -> io::Result<()> {
        self.0.stop_and_join().await
    }
}

pub struct WorkerSupervisionPlugin;

impl Plugin for WorkerSupervisionPlugin {
    type Config = WorkerSupervisionConfig;
    type Input = Mutex<Option<WorkerSupervisionConfig>>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        WorkerSupervisionService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(Mutex::new(Some(config)))
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, input: &Self::Input) -> io::Result<()> {
        let config = input
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
            .ok_or_else(|| io::Error::other("Worker supervision requires a new configuration"))?;
        let (work, register) = SupervisedRun::new();
        let stop = work.stop.clone();
        let service = Arc::new(ManagedWorkerSupervisionService(work));
        let retired = service.clone();
        ctx.defer(
            "effect",
            move || async move { retired.stop_and_join().await },
        )
        .map_err(io::Error::other)?;
        ctx.provide(Arc::new(WorkerSupervisionService::new(
            ManagedSupervisionBackend(service),
        )))
        .map_err(io::Error::other)?;
        let installed = config
            .installed
            .map(|launch| spawn_worker(launch, stop.subscribe(), config.lease.clone()));
        let managed = config
            .managed
            .map(|launch| spawn_worker(launch, stop.subscribe(), config.lease));
        let _ = register.send(tokio::spawn(async move {
            // 其中一项失败也等待另一项清理管道和进程，最后按原顺序返回错误。
            let (installed, managed) = tokio::join!(join_worker(installed), join_worker(managed));
            installed.and(managed)
        }));
        Ok(())
    }
}

fn spawn_worker(launch: Launch, stop: watch::Receiver<bool>, lease: Arc<File>) -> Task {
    tokio::spawn(async move {
        let _lease = lease;
        launch(stop).await
    })
}

async fn join_worker(task: Option<Task>) -> io::Result<()> {
    match task {
        Some(task) => task.await.map_err(io::Error::other)?,
        None => Ok(()),
    }
}

pub(super) struct ManagedWasiHealthService(SupervisedRun);

impl ManagedWasiHealthService {
    pub(super) async fn stop_and_join(&self) -> io::Result<()> {
        self.0.stop_and_join().await
    }
}

pub struct WasiHealthPlugin;

impl Plugin for WasiHealthPlugin {
    type Config = WasiHealthConfig;
    type Input = Mutex<Option<WasiHealthConfig>>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        WasiHealthService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(Mutex::new(Some(config)))
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, input: &Self::Input) -> io::Result<()> {
        let WasiHealthConfig {
            job,
            primary,
            lease,
        } = input
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
            .ok_or_else(|| io::Error::other("WASI health requires a new configuration"))?;
        let (work, register) = SupervisedRun::new();
        let stop = work.stop.clone();
        let service = Arc::new(ManagedWasiHealthService(work));
        let retired = service.clone();
        ctx.defer(
            "effect",
            move || async move { retired.stop_and_join().await },
        )
        .map_err(io::Error::other)?;
        ctx.provide(Arc::new(WasiHealthService::new(ManagedSupervisionBackend(
            service,
        ))))
        .map_err(io::Error::other)?;
        let _ = register.send(tokio::spawn(async move {
            let _lease = lease;
            let mut run = job(stop.subscribe());
            tokio::select! {
                biased;
                () = wait_for_shutdown(Some(ShutdownSignal(primary))) => {
                    // 已开始的探测必须归还租约，停写信号只停止后续探测。
                    stop.send_replace(true);
                    run.await
                }
                result = &mut run => result,
            }
        }));
        Ok(())
    }
}

impl SupervisionBackend for ManagedSupervisionBackend<ManagedWorkerSupervisionService> {
    fn stop_and_join(&self) -> BoxFuture<'_, io::Result<()>> {
        self.0.0.stop_and_join().boxed()
    }
}

impl SupervisionBackend for ManagedSupervisionBackend<ManagedWasiHealthService> {
    fn stop_and_join(&self) -> BoxFuture<'_, io::Result<()>> {
        self.0.0.stop_and_join().boxed()
    }
}

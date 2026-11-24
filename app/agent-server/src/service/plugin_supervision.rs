//! Worker 运行监督与 WASI 探测的 Cordis 生命周期。

use super::{
    ShutdownSignal, access::detached_writes::DetachedWrites,
    plugin_admin_runtime::PluginAdminRuntime, wait_for_shutdown, wasi_online::WasiOnline,
    worker_startup::InstalledWorkerRuntime,
};
use agent_config::PublishedProfile;
use cordis_kernel::{ApplyContext, InjectSpec, Plugin, Service};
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

type Task = JoinHandle<io::Result<()>>;
type Launch =
    Box<dyn FnOnce(watch::Receiver<bool>) -> BoxFuture<'static, io::Result<()>> + Send + Sync>;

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

pub(super) struct WorkerSupervisionConfig {
    installed: Option<Launch>,
    managed: Option<Launch>,
    lease: Arc<File>,
}

impl WorkerSupervisionConfig {
    pub(super) fn new(
        installed: Option<InstalledWorkerRuntime>,
        managed: Option<PluginAdminRuntime>,
        drain: watch::Receiver<bool>,
        primary: watch::Receiver<bool>,
        writes: DetachedWrites,
        lease: Arc<File>,
    ) -> Self {
        let installed =
            installed.map(|worker| Box::new(move |stop| worker.run(stop).boxed()) as Launch);
        let managed = managed.map(|admin| {
            // 主库停写和监听排空只约束管理重启与发布，不收回在途 Turn 的 Worker。
            Box::new(move |stop| {
                async move { admin.run(stop, drain, primary, writes).await }.boxed()
            }) as Launch
        });
        Self {
            installed,
            managed,
            lease,
        }
    }
}

pub(super) struct WorkerSupervisionService(SupervisedRun);

impl Service for WorkerSupervisionService {
    const NAME: &'static str = "codeagent.plugins.worker-supervision";
}

impl WorkerSupervisionService {
    pub(super) async fn stop_and_join(&self) -> io::Result<()> {
        self.0.stop_and_join().await
    }
}

pub(super) struct WorkerSupervisionPlugin;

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

    async fn apply(&self, ctx: ApplyContext, input: &Self::Input) -> io::Result<()> {
        let config = input
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
            .ok_or_else(|| io::Error::other("Worker supervision requires a new configuration"))?;
        let (work, register) = SupervisedRun::new();
        let stop = work.stop.clone();
        let service = Arc::new(WorkerSupervisionService(work));
        let retired = service.clone();
        ctx.effect(move || async move { retired.stop_and_join().await })
            .map_err(io::Error::other)?;
        ctx.provide(service).map_err(io::Error::other)?;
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

pub(super) struct WasiHealthConfig {
    job: Launch,
    primary: watch::Receiver<bool>,
    lease: Arc<File>,
}

impl WasiHealthConfig {
    pub(super) fn new(
        wasi: WasiOnline,
        profile: Option<PublishedProfile>,
        primary: watch::Receiver<bool>,
        lease: Arc<File>,
    ) -> Self {
        let job = Box::new(move |stop| {
            async move {
                wasi.supervise_health(stop, profile).await;
                Ok(())
            }
            .boxed()
        });
        Self {
            job,
            primary,
            lease,
        }
    }
}

pub(super) struct WasiHealthService(SupervisedRun);

impl Service for WasiHealthService {
    const NAME: &'static str = "codeagent.plugins.wasi-health";
}

impl WasiHealthService {
    pub(super) async fn stop_and_join(&self) {
        // 探测任务的故障不阻止 Turn 和主库的正常关闭。
        let _ = self.0.stop_and_join().await;
    }
}

pub(super) struct WasiHealthPlugin;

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

    async fn apply(&self, ctx: ApplyContext, input: &Self::Input) -> io::Result<()> {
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
        let service = Arc::new(WasiHealthService(work));
        let retired = service.clone();
        ctx.effect(move || async move {
            retired.stop_and_join().await;
            Ok::<_, Infallible>(())
        })
        .map_err(io::Error::other)?;
        ctx.provide(service).map_err(io::Error::other)?;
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

#[cfg(test)]
#[path = "../../tests/unit/service/plugin_supervision/tests.rs"]
mod tests;

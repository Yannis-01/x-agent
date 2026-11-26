//! 后台工作端口。宿主提供已绑定业务端口的任务，插件拥有停止、接纳和排空。
use futures_util::future::{BoxFuture, Shared};
use std::{fs::File, io, sync::Arc};
use tokio::{
    sync::watch,
    task::{JoinError, JoinHandle},
};
pub type Completion = Shared<BoxFuture<'static, Result<(), Arc<JoinError>>>>;
pub type BackgroundLaunch<'a> = Box<dyn FnOnce(watch::Receiver<bool>) -> JoinHandle<()> + 'a>;
pub type SupervisedLaunch =
    Box<dyn FnOnce(watch::Receiver<bool>) -> BoxFuture<'static, io::Result<()>> + Send + Sync>;
pub trait JobSpawner: Send + Sync + 'static {
    fn start(&self, launch: BackgroundLaunch<'_>) -> io::Result<Completion>;
}
pub struct FileMaintenanceService(Arc<dyn JobSpawner>);
impl FileMaintenanceService {
    pub fn new(backend: impl JobSpawner) -> Self {
        Self(Arc::new(backend))
    }
    pub fn start(
        &self,
        launch: impl FnOnce(watch::Receiver<bool>) -> JoinHandle<()>,
    ) -> io::Result<Completion> {
        self.0.start(Box::new(launch))
    }
}
impl cordis_kernel::Service for FileMaintenanceService {
    const NAME: &'static str = "codeagent.storage.file-maintenance";
}
pub trait CredentialJobsBackend: Send + Sync + 'static {
    fn primary_signal(&self) -> watch::Receiver<bool>;
    fn start_primary(&self, launch: BackgroundLaunch<'_>) -> io::Result<Completion>;
    fn start_process(&self, launch: BackgroundLaunch<'_>) -> io::Result<Completion>;
}
pub struct CredentialJobsService(Arc<dyn CredentialJobsBackend>);
impl CredentialJobsService {
    pub fn new(backend: impl CredentialJobsBackend) -> Self {
        Self(Arc::new(backend))
    }
    pub fn primary_signal(&self) -> watch::Receiver<bool> {
        self.0.primary_signal()
    }
    pub fn start_primary(
        &self,
        launch: impl FnOnce(watch::Receiver<bool>) -> JoinHandle<()>,
    ) -> io::Result<Completion> {
        self.0.start_primary(Box::new(launch))
    }
    pub fn start_process(
        &self,
        launch: impl FnOnce(watch::Receiver<bool>) -> JoinHandle<()>,
    ) -> io::Result<Completion> {
        self.0.start_process(Box::new(launch))
    }
}
impl cordis_kernel::Service for CredentialJobsService {
    const NAME: &'static str = "codeagent.credentials.jobs";
}
pub struct DesktopDeliveryService(Arc<dyn JobSpawner>);
impl DesktopDeliveryService {
    pub fn new(backend: impl JobSpawner) -> Self {
        Self(Arc::new(backend))
    }
    pub fn start_job(
        &self,
        launch: impl FnOnce(watch::Receiver<bool>) -> JoinHandle<()>,
    ) -> io::Result<Completion> {
        self.0.start(Box::new(launch))
    }
}
impl cordis_kernel::Service for DesktopDeliveryService {
    const NAME: &'static str = "codeagent.notifications.desktop-delivery";
}
pub struct WorkerSupervisionConfig {
    pub installed: Option<SupervisedLaunch>,
    pub managed: Option<SupervisedLaunch>,
    pub lease: Arc<File>,
}
pub struct WasiHealthConfig {
    pub job: SupervisedLaunch,
    pub primary: watch::Receiver<bool>,
    pub lease: Arc<File>,
}
pub trait SupervisionBackend: Send + Sync + 'static {
    fn stop_and_join(&self) -> BoxFuture<'_, io::Result<()>>;
}
pub struct WorkerSupervisionService(Arc<dyn SupervisionBackend>);
impl WorkerSupervisionService {
    pub fn new(backend: impl SupervisionBackend) -> Self {
        Self(Arc::new(backend))
    }
    pub async fn stop_and_join(&self) -> io::Result<()> {
        self.0.stop_and_join().await
    }
}
impl cordis_kernel::Service for WorkerSupervisionService {
    const NAME: &'static str = "codeagent.plugins.worker-supervision";
}
pub struct WasiHealthService(Arc<dyn SupervisionBackend>);
impl WasiHealthService {
    pub fn new(backend: impl SupervisionBackend) -> Self {
        Self(Arc::new(backend))
    }
    pub async fn stop_and_join(&self) -> io::Result<()> {
        self.0.stop_and_join().await
    }
}
impl cordis_kernel::Service for WasiHealthService {
    const NAME: &'static str = "codeagent.plugins.wasi-health";
}

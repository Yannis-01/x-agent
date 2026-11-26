//! 主库存活检测与故障上报端口。
use agent_contracts::recovery::RuntimeStorageFault;
use cordis_kernel::GenerationCancellation;
use futures_util::future::{BoxFuture, Shared};
use std::{fs::File, sync::Arc};
use tokio::sync::watch;
pub trait PrimaryStorageHealth: Send + Sync + 'static {
    fn runtime_fault(&self) -> Option<RuntimeStorageFault>;
    fn probe_runtime_schema(&self);
}
pub struct PrimaryStorageService(pub Arc<dyn PrimaryStorageHealth>);
impl PrimaryStorageService {
    pub fn runtime_fault(&self) -> Option<RuntimeStorageFault> {
        self.0.runtime_fault()
    }
    pub fn probe_runtime_schema(&self) {
        self.0.probe_runtime_schema()
    }
}
impl cordis_kernel::Service for PrimaryStorageService {
    const NAME: &'static str = "codeagent.storage.primary-health";
}
pub type IncidentReporter =
    Arc<dyn Fn(GenerationCancellation) -> BoxFuture<'static, ()> + Send + Sync>;
#[derive(Clone)]
pub struct PrimaryWatchSettings {
    pub lease: Arc<File>,
    pub shutdown: watch::Receiver<bool>,
    pub stop_primary: watch::Sender<bool>,
    pub report: IncidentReporter,
}
pub struct PrimaryWatchService(Shared<BoxFuture<'static, ()>>);
impl PrimaryWatchService {
    pub fn new(completion: Shared<BoxFuture<'static, ()>>) -> Self {
        Self(completion)
    }
    pub async fn wait_for_exit(&self) {
        self.0.clone().await
    }
}
impl cordis_kernel::Service for PrimaryWatchService {
    const NAME: &'static str = "codeagent.storage.watch-primary";
}

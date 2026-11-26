//! 调度器生命周期端口；执行上下文由宿主确定，不依赖任何插件实现。
use cordis_kernel::Service;
use futures_util::future::BoxFuture;
use std::{fs::File, io, sync::Arc};
use tokio::sync::watch;
pub type SchedulerFuture = BoxFuture<'static, io::Result<()>>;
pub type LaunchScheduler<S> =
    Box<dyn FnOnce(S, watch::Receiver<bool>) -> SchedulerFuture + Send + Sync>;
#[derive(Clone, Debug, thiserror::Error)]
pub enum DrainError {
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
pub trait SchedulerBackend<S>: Send + Sync + 'static {
    fn start(&self, state: S, parent: watch::Receiver<bool>, lease: Arc<File>) -> io::Result<()>;
    fn drain(&self) -> BoxFuture<'_, Result<(), DrainError>>;
}
pub struct SchedulerService<S>(Arc<dyn SchedulerBackend<S>>);
impl<S: 'static> SchedulerService<S> {
    pub fn new(backend: impl SchedulerBackend<S>) -> Self {
        Self(Arc::new(backend))
    }
    pub fn start(
        &self,
        state: S,
        parent: watch::Receiver<bool>,
        lease: Arc<File>,
    ) -> io::Result<()> {
        self.0.start(state, parent, lease)
    }
    pub async fn drain(&self) -> Result<(), DrainError> {
        self.0.drain().await
    }
}
impl<S: Send + Sync + 'static> Service for SchedulerService<S> {
    const NAME: &'static str = "codeagent.turns.scheduler";
}

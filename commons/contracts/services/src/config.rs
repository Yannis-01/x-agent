//! 配置消费者持有只读端口，写入和历史管理归配置插件。
use agent_contracts::config::ConfigSnapshot;
use std::sync::Arc;
use tokio::sync::watch;

pub trait ProfileReader: Send + Sync + 'static {
    fn source_id(&self) -> ProfileSourceId;
    fn current(&self) -> Arc<ConfigSnapshot>;
    fn subscribe(&self) -> watch::Receiver<Arc<ConfigSnapshot>>;
}

#[derive(Clone)]
pub struct ProfileView(Arc<dyn ProfileReader>);

impl ProfileView {
    pub fn new(reader: impl ProfileReader) -> Self {
        Self(Arc::new(reader))
    }

    pub fn current(&self) -> Arc<ConfigSnapshot> {
        self.0.current()
    }

    pub fn source_id(&self) -> ProfileSourceId {
        self.0.source_id()
    }

    pub fn subscribe(&self) -> watch::Receiver<Arc<ConfigSnapshot>> {
        self.0.subscribe()
    }
}

#[derive(Clone, Default)]
pub struct ProfileSourceId(Arc<()>);
impl ProfileSourceId {
    pub fn same_source(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

pub trait ProfileBackend: Send + Sync + 'static {
    fn source_id(&self) -> ProfileSourceId;
    fn is_active(&self) -> bool;
    fn current(&self) -> Option<Arc<ConfigSnapshot>>;
    fn rate_limits_since(
        &self,
        revision: u64,
    ) -> Option<agent_contracts::config::PublishedRateLimits>;
}
pub struct ProfileService(Arc<dyn ProfileBackend>);
impl ProfileService {
    pub fn new(backend: impl ProfileBackend) -> Self {
        Self(Arc::new(backend))
    }
    pub fn owns_publication(&self, source: impl Into<ProfileView>) -> bool {
        self.0.source_id().same_source(&source.into().source_id())
    }
    pub fn is_active(&self) -> bool {
        self.0.is_active()
    }
    pub fn current(&self) -> Option<Arc<ConfigSnapshot>> {
        self.0.current()
    }
    pub fn rate_limits_since(
        &self,
        revision: u64,
    ) -> Option<agent_contracts::config::PublishedRateLimits> {
        self.0.rate_limits_since(revision)
    }
}
impl cordis_kernel::Service for ProfileService {
    const NAME: &'static str = "codeagent.profile";
}

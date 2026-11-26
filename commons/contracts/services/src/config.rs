//! 配置消费者持有只读端口，写入和历史管理归配置插件。
use agent_contracts::config::ConfigSnapshot;
use std::sync::Arc;
use tokio::sync::watch;

/// A read-only view of one actual publication channel.
#[derive(Clone)]
pub struct ProfileView(watch::Receiver<Arc<ConfigSnapshot>>);

impl ProfileView {
    pub fn new(receiver: watch::Receiver<Arc<ConfigSnapshot>>) -> Self {
        Self(receiver)
    }
    pub fn current(&self) -> Arc<ConfigSnapshot> {
        self.0.borrow().clone()
    }
    pub fn source_id(&self) -> ProfileSourceId {
        ProfileSourceId(self.0.clone())
    }
    pub fn subscribe(&self) -> watch::Receiver<Arc<ConfigSnapshot>> {
        let mut receiver = self.0.clone();
        drop(receiver.borrow_and_update());
        receiver
    }
}

#[derive(Clone)]
pub struct ProfileSourceId(watch::Receiver<Arc<ConfigSnapshot>>);
impl ProfileSourceId {
    pub fn same_source(&self, other: &Self) -> bool {
        self.0.same_channel(&other.0)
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

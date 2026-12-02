use crate::ModelAdapter;
use std::{future::Future, io, pin::Pin, sync::Arc};

pub type ModelListFuture<'a> = Pin<Box<dyn Future<Output = io::Result<Vec<String>>> + Send + 'a>>;

/// 由宿主装配的模型网关，供 Custom 插件发现目录和建立出站路由。
pub trait CustomModelGateway: Send + Sync {
    fn list_models(&self) -> ModelListFuture<'_>;
    fn model_adapter(&self, id: &str) -> io::Result<Arc<dyn ModelAdapter>>;
}

pub struct CachedCustomModelList {
    pub models: String,
    pub fetched_at: String,
}

/// 由宿主提供的持久缓存。目录的有效期与刷新策略由 Custom 插件管理。
pub trait CustomModelCache: Send + Sync {
    fn load(&self, cache_key: &str) -> io::Result<Option<CachedCustomModelList>>;
    fn save(
        &self,
        cache_key: &str,
        entry: &CachedCustomModelList,
        oldest_fetched_at: &str,
    ) -> io::Result<()>;
}

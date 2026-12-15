//! 本机传输服务接口；路由由应用组合根提供。
use axum::Router;
use futures_util::future::BoxFuture;
use std::{future::Future, io, sync::Arc};
use tokio::net::TcpListener;
pub trait EdgeBackend: Send + Sync + 'static {
    fn protect(&self, router: Router) -> Router;
    fn serve(
        &self,
        listener: TcpListener,
        router: Router,
        stop: BoxFuture<'static, ()>,
    ) -> BoxFuture<'_, io::Result<()>>;
}
#[derive(Clone)]
pub struct EdgeService(Arc<dyn EdgeBackend>);
impl EdgeService {
    pub fn new(backend: impl EdgeBackend) -> Self {
        Self(Arc::new(backend))
    }
    pub fn protect(&self, router: Router) -> Router {
        self.0.protect(router)
    }
    pub async fn serve(
        &self,
        listener: TcpListener,
        router: Router,
        stop: impl Future<Output = ()> + Send + 'static,
    ) -> io::Result<()> {
        self.0.serve(listener, router, Box::pin(stop)).await
    }
}
impl cordis_rs::Service for EdgeService {
    const NAME: &'static str = "codeagent.edge";
}

pub struct UpdateRoutesService(pub agent_plugin_http::HostRoutes);

impl cordis_rs::Service for UpdateRoutesService {
    const NAME: &'static str = "codeagent.edge.product_updates";
}

/// 受保护请求携带代次取消；处理器停止接纳新操作，在途操作持有 EdgeOperations 许可。
pub use cordis_rs::GenerationCancellation as EdgeCancellation;

/// Request extension used to retain accepted application work during transport retirement.
pub use agent_runtime_activity::DetachedWrites as EdgeOperations;

mod upgrade;
pub use upgrade::{ManagedUpgrade, ManagedWebSocketUpgrade, UpgradeLifecycle, UpgradeOwner};

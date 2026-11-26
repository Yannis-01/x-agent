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
impl cordis_kernel::Service for EdgeService {
    const NAME: &'static str = "codeagent.edge";
}

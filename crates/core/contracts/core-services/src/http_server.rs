use axum::Router;
use futures_util::future::BoxFuture;
use std::{io, sync::Arc};

/// HTTP endpoint published by the built-in plugin for its active generation.
pub struct HttpServerService(pub Arc<dyn HttpServer>);

impl cordis_rs::Service for HttpServerService {
    const NAME: &'static str = "codeagent.http_server";
}

impl HttpServerService {
    /// Register routes against this service generation, visible once the consumer is active.
    pub fn registrar_for(
        &self,
        ctx: &cordis_rs::PluginRunContext,
    ) -> io::Result<agent_plugin_http::HttpRegistrar> {
        let fiber = Arc::new(
            ctx.context()
                .fiber()
                .ok_or_else(|| io::Error::other("HTTP route owner is unavailable"))?,
        );
        let (registrar, mount) = self.0.registrar()?;
        mount.bind(&fiber);
        // HttpMount holds a weak handle. Keep its owner alive for this activation.
        ctx.defer("HTTP route owner", move || async move {
            drop(fiber);
            Ok::<_, std::convert::Infallible>(())
        })
        .map_err(io::Error::other)?;
        Ok(registrar)
    }
}

pub trait HttpServer: Send + Sync + 'static {
    fn local_addr(&self) -> io::Result<std::net::SocketAddr>;
    /// Pins the listening address while an outstanding credential publication finishes.
    fn listener_lease(&self) -> io::Result<Arc<std::net::TcpListener>>;
    fn registrar(
        &self,
    ) -> io::Result<(
        agent_plugin_http::HttpRegistrar,
        agent_plugin_http::HttpMount,
    )>;
    /// Install dynamic route dispatch before the host applies its access middleware.
    fn with_plugin_routes(self: Arc<Self>, router: Router) -> Router;
    fn serve(&self, router: Router, stop: BoxFuture<'static, ()>) -> BoxFuture<'_, io::Result<()>>;
}

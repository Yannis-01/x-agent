use axum::Router;
use futures_util::future::BoxFuture;
use std::{io, sync::Arc};

/// Host shutdown notification for in-flight HTTP handlers and plugin routes.
#[derive(Clone)]
pub struct ShutdownSignal(pub tokio::sync::watch::Receiver<bool>);

impl ShutdownSignal {
    /// Completes when the host stops, including when its sender is dropped.
    pub async fn cancelled(&self) {
        let mut receiver = self.0.clone();
        let _ = receiver.wait_for(|stopped| *stopped).await;
    }
}

/// 已由宿主访问中间件鉴别的请求调用者，随请求传给插件路由的处理函数。
///
/// 令牌校验和浏览器 CSRF 检查都由宿主在中间件内完成；插件只读取鉴别结果，
/// 不再接触令牌。未配置任何鉴权的服务把所有请求鉴别为启动器。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RequestPrincipal {
    /// 本机启动器，或未配置鉴权的服务收到的请求；可以访问全部会话。
    Launcher,
    /// 已校验的设备请求；`owner_id` 是设备所属的用户，只能访问该用户的会话。
    Device { owner_id: String },
}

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
    /// Finalize the host's authoritative routes and check staged plugin contracts.
    fn with_host_routes(self: Arc<Self>, router: Router) -> io::Result<Router> {
        Ok(self.with_plugin_routes(router))
    }
    fn serve(&self, router: Router, stop: BoxFuture<'static, ()>) -> BoxFuture<'_, io::Result<()>>;
}

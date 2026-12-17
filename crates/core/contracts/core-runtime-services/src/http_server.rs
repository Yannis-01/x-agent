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

/// 宿主访问中间件确认的设备身份。
///
/// 仅当设备令牌具备写作用域时与 [`RequestPrincipal::Device`] 一起写入；审批接口据此
/// 记录实际操作设备并校验归属。审批专用的操作员令牌不携带该标记，按可信操作者处理。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeviceIdentity {
    pub owner_id: String,
    pub device_id: String,
}

/// 宿主访问中间件已确认该请求来自本机常驻客户端的原生连接。
///
/// 该标记与 [`RequestPrincipal`] 一起由宿主写入；插件只读取鉴别结果，
/// 不重复校验令牌或浏览器来源。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NativeResidentClient;

/// 跨任务传递宿主鉴别的调用者和来源。相同用户的不同来源不能合并执行。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RequestContext {
    pub(crate) principal: RequestPrincipal,
    native_resident: Option<NativeResidentClient>,
}

tokio::task_local! {
    static REQUEST_CONTEXT: Option<RequestContext>;
}

impl From<RequestPrincipal> for RequestContext {
    fn from(principal: RequestPrincipal) -> Self {
        Self {
            principal,
            native_resident: None,
        }
    }
}

impl RequestContext {
    /// 只读取鉴权中间件写入的扩展，不携带凭据或原始请求。
    pub fn from_extensions(extensions: &axum::http::Extensions) -> Option<Self> {
        Some(Self {
            principal: extensions.get::<RequestPrincipal>()?.clone(),
            native_resident: extensions.get::<NativeResidentClient>().copied(),
        })
    }

    pub fn principal(&self) -> &RequestPrincipal {
        &self.principal
    }

    pub fn is_native_resident(&self) -> bool {
        self.native_resident.is_some()
    }

    pub fn current() -> Option<Self> {
        REQUEST_CONTEXT.try_with(Clone::clone).ok().flatten()
    }

    /// 在接收任务中恢复捕获的上下文。显式传入 None 时屏蔽外层身份。
    pub async fn scope<F: Future>(context: Option<Self>, future: F) -> F::Output {
        REQUEST_CONTEXT.scope(context, future).await
    }

    /// 用于 spawn_blocking 等同步执行边界。
    pub fn sync_scope<T>(context: Option<Self>, run: impl FnOnce() -> T) -> T {
        REQUEST_CONTEXT.sync_scope(context, run)
    }
}

/// Active plugin registration observed in one HTTP server generation.
#[derive(Clone, Debug)]
pub struct RegisteredRoute {
    pub method: axum::http::Method,
    pub path: Arc<str>,
    pub plugin_name: Arc<str>,
    pub operation_id: Option<&'static str>,
    pub auth: Option<agent_plugin_http::Auth>,
}

/// HTTP endpoint published by the built-in plugin for its active generation.
pub struct HttpServerService(pub Arc<dyn HttpServer>);

impl cordis_rs::Service for HttpServerService {
    const NAME: &'static str = "codeagent.http_server";
}

impl HttpServerService {
    /// Active plugin routes, sorted by method and template. Host routes and 503
    /// declarations are outside this inventory.
    pub fn route_inventory(&self) -> io::Result<Vec<RegisteredRoute>> {
        self.0.route_inventory()
    }

    /// Declares routes that answer 503 while their plugin has no active
    /// registration. The host calls this before assembling its router.
    pub fn declare_routes(
        &self,
        routes: &'static [agent_plugin_http::DeclaredRoute],
    ) -> io::Result<()> {
        self.0.declare_routes(routes)
    }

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
    fn route_inventory(&self) -> io::Result<Vec<RegisteredRoute>> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "HTTP route inventory unavailable",
        ))
    }

    fn local_addr(&self) -> io::Result<std::net::SocketAddr>;
    /// Pins the listening address while an outstanding credential publication finishes.
    fn listener_lease(&self) -> io::Result<Arc<std::net::TcpListener>>;
    fn registrar(
        &self,
    ) -> io::Result<(
        agent_plugin_http::HttpRegistrar,
        agent_plugin_http::HttpMount,
    )>;
    /// Set the routes that answer 503 when their plugin is not mounted.
    fn declare_routes(
        &self,
        routes: &'static [agent_plugin_http::DeclaredRoute],
    ) -> io::Result<()> {
        let _ = routes;
        Ok(())
    }
    /// Install dynamic route dispatch before the host applies its access middleware.
    fn with_plugin_routes(self: Arc<Self>, router: Router) -> Router;
    /// Finalize the host's authoritative routes and check staged plugin contracts.
    fn with_host_routes(self: Arc<Self>, router: Router) -> io::Result<Router> {
        Ok(self.with_plugin_routes(router))
    }
    fn serve(&self, router: Router, stop: BoxFuture<'static, ()>) -> BoxFuture<'_, io::Result<()>>;
}

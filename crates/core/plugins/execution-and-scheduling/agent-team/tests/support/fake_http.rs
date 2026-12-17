//! `HttpServerService` 的替身：记录一次装配注册了哪些路由，并把注册时的 `Router` 留给定用。
//!
//! 真实的 HTTP 服务器插件（`http-server`）在 `registrar()` 里做三件事：把路由按方法塞进
//! matchit 表、把代次退役时的撤销登记成 defer、在监听器上真的服务。用例只关心两件事——
//! **注册了什么**与**处理器怎么回答**——因此替身只做记账：`registrar()` 交回的
//! [`HttpRegistrar`] 把 `(method, path, router)` 记下来，[`FakeHttpServer::router_for`] 按
//! "模板与具体路径逐段匹配"把对应 `Router` 交出来，用例再 `oneshot` 真的打一次请求。
//!
//! `local_addr`/`listener_lease`/`with_plugin_routes`/`serve` 都是惰性桩：协同插件的装配只调用
//! `HttpServerService::registrar_for`，从不绑定地址、也从不监听端口。

use std::net::{SocketAddr, TcpListener};
use std::sync::{Arc, Mutex};

use agent_plugin_http::{HttpMount, HttpRegistrar};
use axum::Router;
use core_runtime_services::http_server::{HttpServer, HttpServerService};
use futures_util::future::BoxFuture;

/// 一次注册：方法、路径模板与处理器所在的路由器。
#[derive(Clone)]
struct RegisteredRoute {
    /// 注册时给出的方法。
    method: agent_plugin_http::Method,
    /// 注册时给出的路径模板（含 `{name}` 占位段）。
    path: String,
    /// 只含这一条路由的处理器集合。
    router: Router,
}

/// 记录注册项、并能按 `(method, path)` 取回路由器的 HTTP 服务器替身。
#[derive(Clone, Default)]
pub struct FakeHttpServer {
    /// 按注册顺序记录的注册项。
    routes: Arc<Mutex<Vec<RegisteredRoute>>>,
}

impl FakeHttpServer {
    /// 构造一个还没记录任何注册项的替身。
    pub fn new() -> Self {
        Self::default()
    }

    /// 按注册顺序返回 `(method, path)`。
    pub fn routes(&self) -> Vec<(agent_plugin_http::Method, String)> {
        self.lock()
            .iter()
            .map(|route| (route.method.clone(), route.path.clone()))
            .collect()
    }

    /// 取回注册在 `method` + `path` 模板上的路由器；没有注册时 `None`。
    pub fn router(&self, method: &agent_plugin_http::Method, path: &str) -> Option<Router> {
        self.lock()
            .iter()
            .find(|route| route.method == *method && route.path == path)
            .map(|route| route.router.clone())
    }

    /// 找到**模板匹配**这条具体路径的那个路由器；没有注册时 `None`。
    ///
    /// 这是 matchit 的最小替身：先丢掉查询串（真实路由按路径匹配，查询串交给提取器），再按
    /// `/` 分段——占位段（`{name}`）匹配任意非空段，其余段必须逐字相等。用它而不是要求用例
    /// 自己写模板，是为了让"处理器真的挂在这条路径上"也成为被测事实。
    pub fn router_for(&self, method: &agent_plugin_http::Method, path: &str) -> Option<Router> {
        let path = path.split('?').next().unwrap_or(path);
        self.lock()
            .iter()
            .find(|route| route.method == *method && matches_template(&route.path, path))
            .map(|route| route.router.clone())
    }

    /// 加锁读取注册项；毒化的锁按"内容仍然有效"处理（替身不持有跨步骤的不变量）。
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<RegisteredRoute>> {
        self.routes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl HttpServer for FakeHttpServer {
    /// 替身不监听：地址查询按不可用回答。
    fn local_addr(&self) -> std::io::Result<SocketAddr> {
        Err(not_listening())
    }

    /// 替身不监听：没有可租约的监听器。
    fn listener_lease(&self) -> std::io::Result<Arc<TcpListener>> {
        Err(not_listening())
    }

    /// 交回记录注册项的 `HttpRegistrar`；`HttpMount` 用缺省值（本替身不做代次可达性判定）。
    fn registrar(&self) -> std::io::Result<(HttpRegistrar, HttpMount)> {
        let routes = Arc::clone(&self.routes);
        let registrar = HttpRegistrar::new(
            move |_ctx: &cordis_plugin_sdk::PluginRunContext,
                  method: agent_plugin_http::Method,
                  path: &str,
                  router: Router| {
                routes
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(RegisteredRoute {
                        method,
                        path: path.to_owned(),
                        router,
                    });
                Ok(())
            },
        );
        Ok((registrar, HttpMount::default()))
    }

    /// 替身没有"宿主路由"：原样返回，插件的处理器由用例直接 `oneshot`。
    fn with_plugin_routes(self: Arc<Self>, router: Router) -> Router {
        router
    }

    /// 替身不服务：立刻结束，不碰监听器。
    fn serve(
        &self,
        _router: Router,
        _stop: BoxFuture<'static, ()>,
    ) -> BoxFuture<'_, std::io::Result<()>> {
        Box::pin(async { Ok(()) })
    }
}

/// 把替身发布成宿主服务槽；协同插件的装配经它取 `registrar_for`。
pub fn http_service(server: &FakeHttpServer) -> Arc<HttpServerService> {
    Arc::new(HttpServerService(Arc::new(server.clone())))
}

/// 路径模板与具体路径是否逐段匹配；占位段匹配任意非空段。
fn matches_template(template: &str, path: &str) -> bool {
    let template: Vec<&str> = template.split('/').collect();
    let path: Vec<&str> = path.split('/').collect();
    template.len() == path.len()
        && template.iter().zip(path.iter()).all(|(expected, actual)| {
            if expected.starts_with('{') && expected.ends_with('}') {
                !actual.is_empty()
            } else {
                expected == actual
            }
        })
}

/// 替身不监听时统一返回的错误。
fn not_listening() -> std::io::Error {
    std::io::Error::other("the fake HTTP server does not listen")
}

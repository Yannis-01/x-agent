//! 记录路由注册的假 HTTP 服务：不监听端口，把插件注册的 Router 按方法和路径保存下来，
//! 供测试直接发请求。

use agent_plugin_http::{HttpMount, HttpRegistrar, Method};
use axum::{body::Body, extract::Request};
use cordis_plugin_sdk::Service;
use core_runtime_services::http_server::{HttpServer, HttpServerService};
use futures_util::future::BoxFuture;
use http_body_util::BodyExt;
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// 向某个已注册的 Router 发请求，返回状态码与 JSON 响应体。
///
/// `body` 为 `Some` 时带 JSON 请求体；响应体不是 JSON 时（例如提取器的拒绝文本）作为字符串
/// 原样带出，便于定位失败原因。
pub async fn call(
    routes: &RecordedRoutes,
    route: (Method, &str),
    path: &str,
    body: Option<serde_json::Value>,
) -> (u16, serde_json::Value) {
    let router = routes
        .router(route.0.clone(), route.1)
        .unwrap_or_else(|| panic!("route {route:?} was not registered"));
    let request = Request::builder().method(route.0).uri(path);
    let request = match body {
        Some(json) => request
            .header("content-type", "application/json")
            .body(Body::from(json.to_string()))
            .unwrap(),
        None => request.body(Body::empty()).unwrap(),
    };
    let response = tower::ServiceExt::oneshot(router, request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or_else(|_| {
        serde_json::Value::String(format!(
            "<non-JSON body: {}>",
            String::from_utf8_lossy(&bytes)
        ))
    });
    (status, value)
}

/// 把插件注册的路由保存为 `(方法, 路径) -> Router`。
#[derive(Clone, Default)]
pub struct RecordedRoutes {
    routes: Arc<Mutex<BTreeMap<(Method, String), axum::Router>>>,
}

impl RecordedRoutes {
    /// 取出某个方法与路径上的 Router；未注册时返回 `None`。
    pub fn router(&self, method: Method, path: &str) -> Option<axum::Router> {
        self.routes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&(method, path.to_owned()))
            .cloned()
    }

    /// 已注册的路径数量。
    pub fn len(&self) -> usize {
        self.routes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// 发布 `HttpServerService` 的假插件，注册结果写入 [`RecordedRoutes`]。
pub struct FakeHttpPlugin {
    pub routes: RecordedRoutes,
}

impl cordis_plugin_sdk::Plugin for FakeHttpPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = cordis_plugin_sdk::ResourceError;

    fn name(&self) -> &str {
        HttpServerService::NAME
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, _: &Self::Input) -> cordis_plugin_sdk::InjectSpec {
        cordis_plugin_sdk::InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: cordis_plugin_sdk::PluginRunContext,
        (): &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        ctx.provide(Arc::new(HttpServerService(Arc::new(FakeHttpServer {
            routes: self.routes.clone(),
        }))))?;
        Ok(())
    }
}

struct FakeHttpServer {
    routes: RecordedRoutes,
}

impl HttpServer for FakeHttpServer {
    fn local_addr(&self) -> io::Result<SocketAddr> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "fake http server",
        ))
    }

    fn listener_lease(&self) -> io::Result<Arc<std::net::TcpListener>> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "fake http server",
        ))
    }

    fn registrar(&self) -> io::Result<(HttpRegistrar, HttpMount)> {
        let routes = self.routes.clone();
        let registrar = HttpRegistrar::new(
            move |_ctx: &cordis_plugin_sdk::PluginRunContext,
                  method: Method,
                  path: &str,
                  router: axum::Router| {
                routes
                    .routes
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert((method, path.to_owned()), router);
                Ok(())
            },
        );
        Ok((registrar, HttpMount::default()))
    }

    fn with_plugin_routes(self: Arc<Self>, router: axum::Router) -> axum::Router {
        router
    }

    fn serve(
        &self,
        _router: axum::Router,
        _stop: BoxFuture<'static, ()>,
    ) -> BoxFuture<'_, io::Result<()>> {
        Box::pin(async {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "fake http server",
            ))
        })
    }
}

/// 等待插件在假 HTTP 服务上完成注册。
pub async fn wait_for_routes(routes: &RecordedRoutes, expected: usize) -> bool {
    for _ in 0..100 {
        if routes.len() >= expected {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    false
}

/// 等到某个方法与路径上的路由注册完成；装配里挂载了其他插件时用它代替路由总数断言。
pub async fn wait_for_route(routes: &RecordedRoutes, method: Method, path: &str) -> bool {
    for _ in 0..100 {
        if routes.router(method.clone(), path).is_some() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    false
}

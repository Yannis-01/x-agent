//! Listener and dynamic routes belonging to a single HTTP server generation.
mod factory;
use crate::routes::PluginHttpRoutes;
use agent_plugin_http::{ApiError, DeclaredRoute, HttpMount, HttpRegistrar};
use agent_runtime_activity::DetachedWrites;
use axum::{
    Router,
    extract::Request,
    response::{IntoResponse, Response},
};
use cordis_plugin_sdk::{GenerationCancellation, Plugin, PluginRunContext, Service};
use core_runtime_services::http_server::{HttpServer, HttpServerService, RegisteredRoute};
pub use factory::{Activation, Factory};
use futures_util::future::BoxFuture;
use std::{
    convert::Infallible,
    io,
    net::{SocketAddr, TcpListener},
    sync::{Arc, Mutex},
};

/// Reserve the port before the host opens or migrates its database.
pub struct HttpServerPlugin {
    address: SocketAddr,
    reserved: Mutex<Option<TcpListener>>,
}

impl HttpServerPlugin {
    pub fn bind(address: SocketAddr) -> io::Result<Self> {
        let socket = bind_listener(address)?;
        Ok(Self {
            address: socket.local_addr()?,
            reserved: Mutex::new(Some(socket)),
        })
    }
}

fn bind_listener(address: SocketAddr) -> io::Result<TcpListener> {
    let socket = TcpListener::bind(address)?;
    socket.set_nonblocking(true)?;
    Ok(socket)
}

impl Plugin for HttpServerPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        HttpServerService::NAME
    }
    fn prepare(&self, _: ()) -> Result<(), Infallible> {
        Ok(())
    }

    async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
        let socket = match self.reserved.lock().unwrap().take() {
            Some(socket) => socket,
            None => bind_listener(self.address)?,
        };
        let listener = tokio::net::TcpListener::from_std(socket)?;
        let server = Arc::new(Server {
            address: self.address,
            generation: ctx.cancellation(),
            serving: DetachedWrites::default(),
            resources: Mutex::new(Some(Resources {
                listener: Some(listener),
                routes: PluginHttpRoutes::default(),
            })),
        });
        let retiring = server.clone();
        ctx.defer("HTTP listener and routes", move || async move {
            let resources = retiring.resources.lock().unwrap().take();
            drop(resources);
            retiring.serving.close_and_drain().await;
            Ok::<_, Infallible>(())
        })
        .map_err(io::Error::other)?;
        ctx.provide(Arc::new(HttpServerService(server)))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

struct Resources {
    listener: Option<tokio::net::TcpListener>,
    routes: PluginHttpRoutes,
}

struct Server {
    address: SocketAddr,
    generation: GenerationCancellation,
    serving: DetachedWrites,
    resources: Mutex<Option<Resources>>,
}

fn closed() -> io::Error {
    io::Error::new(io::ErrorKind::NotConnected, "HTTP server generation closed")
}

impl Server {
    async fn dispatch(&self, request: Request) -> Option<Response> {
        let routes = self.routes().ok()?;
        tokio::select! {
            biased;
            _ = self.generation.cancelled() => None,
            response = routes.dispatch_if_matched(request) => response,
        }
    }

    fn routes(&self) -> io::Result<PluginHttpRoutes> {
        self.resources
            .lock()
            .unwrap()
            .as_ref()
            .map(|r| r.routes.clone())
            .ok_or_else(closed)
    }
}

impl HttpServer for Server {
    fn route_inventory(&self) -> io::Result<Vec<RegisteredRoute>> {
        Ok(self.routes()?.inventory())
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        if self.generation.is_cancelled() {
            return Err(closed());
        }
        Ok(self.address)
    }

    fn listener_lease(&self) -> io::Result<Arc<TcpListener>> {
        let resources = self.resources.lock().unwrap();
        let listener = resources
            .as_ref()
            .and_then(|r| r.listener.as_ref())
            .ok_or_else(closed)?;
        Ok(Arc::new(
            socket2::SockRef::from(listener).try_clone()?.into(),
        ))
    }

    fn registrar(&self) -> io::Result<(HttpRegistrar, HttpMount)> {
        Ok(self.routes()?.registrar())
    }

    fn declare_routes(&self, routes: &'static [DeclaredRoute]) -> io::Result<()> {
        self.routes()?.declare_routes(routes)
    }

    fn with_plugin_routes(self: Arc<Self>, router: Router) -> Router {
        let methods = self.clone();
        router
            .method_not_allowed_fallback(move |request: Request| {
                let server = methods.clone();
                async move {
                    server
                        .dispatch(request)
                        .await
                        .unwrap_or_else(|| ApiError::method_not_allowed().into_response())
                }
            })
            .fallback(move |request: Request| {
                let server = self.clone();
                async move {
                    server.dispatch(request).await.unwrap_or_else(|| {
                        ApiError::not_found("server.route_not_found", "Route not found")
                            .into_response()
                    })
                }
            })
    }

    fn with_host_routes(self: Arc<Self>, router: Router) -> io::Result<Router> {
        self.routes()?.install_host(&router)?;
        Ok(self
            .with_plugin_routes(router.layer(axum::middleware::from_fn(crate::routes::guard_host))))
    }

    fn serve(&self, router: Router, stop: BoxFuture<'static, ()>) -> BoxFuture<'_, io::Result<()>> {
        Box::pin(async move {
            let _serving = self.serving.admit().ok_or_else(closed)?;
            let listener = self
                .resources
                .lock()
                .unwrap()
                .as_mut()
                .ok_or_else(closed)?
                .listener
                .take()
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::AlreadyExists, "HTTP server already started")
                })?;
            crate::transport::serve(
                listener,
                router,
                stop,
                self.generation.clone(),
                self.serving.clone(),
            )
            .await
        })
    }
}

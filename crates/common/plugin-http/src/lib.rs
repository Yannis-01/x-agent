//! HTTP routes contributed by trusted, in-process Cordis plugins.

mod api_error;
mod request_directory;
pub use api_error::{ApiError, ApiErrorCode, InvalidApiError};
pub use request_directory::RequestDirectory;

use axum::{
    Router,
    extract::Request,
    handler::Handler,
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
};
use cordis_rs::{FiberHandle, FiberState, GenerationCancellation, PluginRunContext};
use std::{
    collections::HashMap,
    convert::Infallible,
    io,
    sync::{Arc, Mutex, OnceLock, Weak},
};
use tower::ServiceExt;

type Routes = Mutex<HashMap<Method, matchit::Router<Route>>>;

/// Host-owned table used as the fallback of the built-in router.
#[derive(Clone, Default)]
pub struct PluginHttpRoutes(Arc<Routes>);

/// Given to a plugin as part of its mount configuration.
#[derive(Clone)]
pub struct HttpRegistrar {
    routes: Weak<Routes>,
    fiber: Arc<OnceLock<Weak<FiberHandle>>>,
}

/// Host-side attachment for a single registrar.
pub struct HttpMount(Arc<OnceLock<Weak<FiberHandle>>>);

impl HttpMount {
    /// Routes become callable when this mounted fiber is active.
    pub fn bind(self, fiber: &Arc<FiberHandle>) {
        self.0.get_or_init(|| Arc::downgrade(fiber));
    }
}

#[derive(Clone)]
struct Route {
    path: Arc<str>,
    router: Router,
    generation: GenerationCancellation,
    fiber: Arc<OnceLock<Weak<FiberHandle>>>,
}

impl Route {
    fn is_active(&self) -> bool {
        self.fiber
            .get()
            .and_then(Weak::upgrade)
            .is_some_and(|fiber| fiber.state().state == FiberState::Active)
            && !self.generation.is_cancelled()
    }
}

impl PluginHttpRoutes {
    /// Creates a registration handle for one plugin mount.
    pub fn registrar(&self) -> (HttpRegistrar, HttpMount) {
        let fiber = Arc::new(OnceLock::new());
        let registrar = HttpRegistrar {
            routes: Arc::downgrade(&self.0),
            fiber: fiber.clone(),
        };
        (registrar, HttpMount(fiber))
    }

    pub async fn dispatch(&self, request: Request) -> Response {
        self.dispatch_if_matched(request)
            .await
            .unwrap_or_else(|| StatusCode::NOT_FOUND.into_response())
    }

    /// Distinguishes a missing route from an HTTP response returned by a plugin.
    pub async fn dispatch_if_matched(&self, request: Request) -> Option<Response> {
        let route = self
            .0
            .lock()
            .unwrap()
            .get(request.method())
            .and_then(|routes| active_router(routes, request.uri().path()));

        let route = route?;
        let result = tokio::select! {
            biased;
            _ = route.generation.cancelled() => return None,
            result = route.router.oneshot(request) => result,
        };
        match result {
            Ok(response) => Some(response),
            Err(never) => match never {},
        }
    }
}

fn active_router(routes: &matchit::Router<Route>, path: &str) -> Option<Route> {
    let first = routes.at(path).ok()?.value;
    if first.is_active() {
        return Some(first.clone());
    }

    // A staged or retiring route must not hide an active, less specific match.
    let mut candidates = routes.clone();
    while let Ok(matched) = candidates.at(path) {
        if matched.value.is_active() {
            return Some(matched.value.clone());
        }
        let path = matched.value.path.to_string();
        candidates.remove(path)?;
    }
    None
}

impl HttpRegistrar {
    /// Registers a route for this apply generation. Axum-style path captures are supported.
    /// The host's built-in router has priority for methods it implements.
    /// Plugins enforce any resource-specific authorization in their handlers.
    pub fn register<H, T>(
        &self,
        ctx: &PluginRunContext,
        method: Method,
        path: &str,
        handler: H,
    ) -> io::Result<()>
    where
        H: Handler<T, ()>,
        T: 'static,
    {
        // Use only methods classified by the host's existing access middleware.
        if !matches!(
            method,
            Method::GET
                | Method::HEAD
                | Method::POST
                | Method::PUT
                | Method::PATCH
                | Method::DELETE
        ) || !path.starts_with('/')
            || path.contains(['?', '#'])
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unsupported plugin HTTP method or path",
            ));
        }

        // Validate the template before passing it to Axum's infallible builder.
        matchit::Router::new()
            .insert(path, ())
            .map_err(io::Error::other)?;
        let router = Router::new()
            .without_v07_checks()
            .route_service(path, handler.with_state(()));
        let Some(routes) = self.routes.upgrade() else {
            return Err(io::Error::other("plugin HTTP routes are closed"));
        };

        let path: Arc<str> = path.into();
        let cleanup = (self.routes.clone(), method.clone(), path.clone());
        let mut table = routes.lock().unwrap();
        let matched = table.entry(method).or_default();
        matched
            .insert(
                path.to_string(),
                Route {
                    path: path.clone(),
                    router,
                    generation: ctx.cancellation(),
                    fiber: self.fiber.clone(),
                },
            )
            .map_err(io::Error::other)?;
        let effect = ctx.defer("HTTP route", move || async move {
            let (routes, method, path) = cleanup;
            if let Some(routes) = routes.upgrade() {
                let removed = routes
                    .lock()
                    .unwrap()
                    .get_mut(&method)
                    .and_then(|router| router.remove(path.to_string()));
                drop(removed);
            }
            Ok::<(), Infallible>(())
        });
        if let Err(error) = effect {
            let removed = matched.remove(path.to_string());
            drop(table);
            drop(removed);
            return Err(io::Error::other(error));
        }
        Ok(())
    }
}

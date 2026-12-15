//! HTTP routes contributed by trusted, in-process Cordis plugins.

mod api_error;
mod extractors;
mod request_directory;
pub use api_error::{ApiError, ApiErrorCode, InvalidApiError};
pub use core_openapi::{
    Auth, Body, Capability, Contract, OperationBuilder, RequestType, Response, RouteDeclaration,
    Schema, SdkContract, Version, sdk_route,
};
pub use extractors::{Json, Path, Query};
pub use request_directory::RequestDirectory;

use axum::{Router, handler::Handler};
pub use axum::{
    extract::OriginalUri,
    http::{Method, StatusCode, header},
    response::IntoResponse,
};
use cordis_rs::{FiberHandle, FiberState, PluginRunContext};
use std::{
    io,
    sync::{Arc, OnceLock, Weak},
};

type RegisterRoute = dyn Fn(&PluginRunContext, Method, &str, Router, Option<&'static RouteDeclaration>) -> io::Result<()>
    + Send
    + Sync;

/// A route advertised by a plugin even while that plugin is not mounted.
///
/// The host installs a 503 fallback for declared routes that have no active
/// registration, so an unmounted plugin keeps the route's pre-migration
/// semantics instead of leaking the host's generic 404.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeclaredRoute {
    pub method: Method,
    /// Uses the same Axum-style path syntax as [`HttpRegistrar::register`].
    pub path: &'static str,
    pub plugin_id: &'static str,
    pub unavailable_message: &'static str,
}

impl DeclaredRoute {
    /// The problem-details response served while the declaring plugin is not mounted.
    pub fn unavailable_response(&self) -> axum::response::Response {
        let body = serde_json::json!({
            "type": "https://codeagent/errors/unavailable",
            "title": "unavailable",
            "status": StatusCode::SERVICE_UNAVAILABLE.as_u16(),
            "code": "unavailable",
            "detail": self.unavailable_message,
            "instance": serde_json::Value::Null,
            "request_id": serde_json::Value::Null,
            "retryable": true,
            "retry_after": serde_json::Value::Null,
            "details": serde_json::Map::new(),
        });
        (StatusCode::SERVICE_UNAVAILABLE, axum::Json(body)).into_response()
    }
}

/// Capability given to one plugin to register handlers during activation.
#[derive(Clone)]
pub struct HttpRegistrar(Arc<RegisterRoute>);

/// Associates staged routes with the mounted business plugin's lifecycle.
#[derive(Clone, Default)]
pub struct HttpMount(Arc<OnceLock<Weak<FiberHandle>>>);

impl HttpMount {
    pub fn bind(self, fiber: &Arc<FiberHandle>) {
        self.0.get_or_init(|| Arc::downgrade(fiber));
    }

    pub fn is_active(&self) -> bool {
        self.0
            .get()
            .and_then(Weak::upgrade)
            .is_some_and(|fiber| fiber.state().state == FiberState::Active)
    }
}

impl HttpRegistrar {
    /// Construct a registrar backed by the HTTP server's routing table.
    pub fn new(
        register: impl Fn(&PluginRunContext, Method, &str, Router) -> io::Result<()>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        Self::with_contracts(move |ctx, method, path, router, _| {
            register(ctx, method, path, router)
        })
    }

    /// Construct a registrar that also records operation identifiers.
    pub fn with_contracts(
        register: impl Fn(
            &PluginRunContext,
            Method,
            &str,
            Router,
            Option<&'static RouteDeclaration>,
        ) -> io::Result<()>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        Self(Arc::new(register))
    }

    /// Mount an ordinary HTTP handler at the version, method and path advertised to the SDK.
    pub fn register_contract<H, T>(
        &self,
        ctx: &PluginRunContext,
        route: &'static RouteDeclaration,
        handler: H,
    ) -> io::Result<()>
    where
        H: Handler<T, ()>,
        T: 'static,
    {
        route.validate()?;
        let method = Method::from_bytes(route.1.method.as_bytes()).map_err(io::Error::other)?;
        let path = format!("{}{}", route.0.prefix(), route.1.path);
        self.mount(ctx, method, &path, handler, Some(route))
    }

    /// Registers a route for this apply generation. Axum-style path captures are supported.
    /// Use this crate's [`Path`], [`Query`], and [`Json`] for SDK input errors. Handlers
    /// that handle Axum rejection types explicitly can import the extractors from Axum.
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
        core_openapi::validate_http_route(method.as_str(), path)?;
        self.mount(ctx, method, path, handler, None)
    }

    fn mount<H, T>(
        &self,
        ctx: &PluginRunContext,
        method: Method,
        path: &str,
        handler: H,
        contract: Option<&'static RouteDeclaration>,
    ) -> io::Result<()>
    where
        H: Handler<T, ()>,
        T: 'static,
    {
        let router = Router::new()
            .without_v07_checks()
            .route_service(path, handler.with_state(()));
        (self.0)(ctx, method, path, router, contract)
    }
}

mod host_routes;
pub use host_routes::{HostMethod, HostRoutes};

//! HTTP routes contributed by trusted, in-process Cordis plugins.

mod api_error;
mod extractors;
mod request_directory;
pub use api_error::{ApiError, ApiErrorCode, InvalidApiError};
pub use extractors::{Json, Path, Query};
pub use request_directory::RequestDirectory;

use axum::{Router, handler::Handler};
pub use axum::{
    extract::OriginalUri,
    http::{Method, StatusCode, header},
};
use cordis_rs::{FiberHandle, FiberState, PluginRunContext};
use std::{
    io,
    sync::{Arc, OnceLock, Weak},
};

type RegisterRoute =
    dyn Fn(&PluginRunContext, Method, &str, Router) -> io::Result<()> + Send + Sync;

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
        Self(Arc::new(register))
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
        (self.0)(ctx, method, path, router)
    }
}

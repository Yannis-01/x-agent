//! Shared middleware for builtin and dynamically registered HTTP routes.
mod charset;
mod directory;
mod panic;

use axum::{
    Router,
    extract::Request,
    http::StatusCode,
    middleware::{self, Next},
    response::Response,
};
pub use directory::SkipRequestDirectory;
use std::{
    future::Future,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};
use tracing::Instrument;

/// Wrap the complete route table with host access policy and HTTP observation.
/// Access runs before directory extraction. Only status and elapsed time reach the recorder.
pub fn apply<F>(
    routes: Router,
    startup_directory: Option<Arc<Path>>,
    access: impl Fn(Request, Next) -> F + Clone + Send + Sync + 'static,
    record: impl Fn(StatusCode, Duration) + Clone + Send + Sync + 'static,
) -> Router
where
    F: Future<Output = Response> + Send + 'static,
{
    let routes = routes.layer(middleware::from_fn_with_state(
        startup_directory,
        directory::resolve,
    ));
    routes.layer(middleware::from_fn(access))
        .layer(middleware::from_fn(panic::catch_panic))
        .layer(middleware::from_fn(charset::ensure_utf8))
        .layer(middleware::from_fn(move |request: Request, next: Next| {
            let record = record.clone();
            let span = tracing::info_span!(target: "codeagent_observability", "http.request", status_code = tracing::field::Empty);
            async move {
                let started = Instant::now();
                let response = next.run(request).await;
                let status = response.status();
                tracing::Span::current().record("status_code", status.as_u16());
                if status.is_server_error() {
                    tracing::warn!(target: "codeagent_observability", status_code = status.as_u16(), "http_request_failed");
                }
                record(status, started.elapsed());
                response
            }.instrument(span)
        }))
}

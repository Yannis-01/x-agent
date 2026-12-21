//! Shared middleware for builtin and dynamically registered HTTP routes.
mod charset;
mod directory;
mod panic;
mod trace;

pub(crate) use trace::record_owner;

use axum::{
    Router,
    extract::Request,
    http::StatusCode,
    middleware::{self, Next},
    response::Response,
};
pub use directory::SkipRequestDirectory;
use std::{future::Future, path::Path, sync::Arc, time::Duration};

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
    routes
        .layer(middleware::from_fn(trace::dispatch))
        .layer(middleware::from_fn(access))
        .layer(middleware::from_fn(panic::catch_panic))
        .layer(middleware::from_fn(charset::ensure_utf8))
        .layer(middleware::from_fn(move |request: Request, next: Next| {
            trace::observe(request, next, record.clone())
        }))
}

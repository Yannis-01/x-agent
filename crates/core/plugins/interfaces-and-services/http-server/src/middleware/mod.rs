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
    cell::OnceCell,
    future::Future,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};
use tracing::Instrument;

// Keep the first matched plugin across unwinding, even when INFO spans are disabled.
// A nested adapter dispatch must not overwrite the owner of the incoming operation.
tokio::task_local! {
    static OWNER: OnceCell<(Arc<str>, Option<&'static str>)>;
}

pub(crate) fn record_owner(plugin: &Arc<str>, operation: Option<&'static str>) {
    let _ = OWNER.try_with(|owner| {
        owner.get_or_init(|| (plugin.clone(), operation));
    });
}

fn log_failure(response: &Response) {
    OWNER.with(|owner| {
        let plugin = owner.get().map(|(name, _)| name.as_ref());
        let operation_id = owner.get().and_then(|(_, id)| *id);
        let status_code = response.status().as_u16();
        if response.extensions().get::<panic::CaughtPanic>().is_some() {
            tracing::error!(target: crate::LOG_TARGET, status_code, plugin, operation_id,
                "error.type" = "panic", "HTTP request panicked");
        } else {
            tracing::warn!(target: crate::LOG_TARGET, status_code, plugin, operation_id,
                "http_request_failed");
        }
    });
}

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
        .layer(middleware::from_fn(access))
        .layer(middleware::from_fn(panic::catch_panic))
        .layer(middleware::from_fn(charset::ensure_utf8))
        .layer(middleware::from_fn(move |request: Request, next: Next| {
            let record = record.clone();
            let span = tracing::info_span!(target: "codeagent_observability", "http.request",
                status_code = tracing::field::Empty);
            OWNER
                .scope(OnceCell::new(), async move {
                    let started = Instant::now();
                    let response = next.run(request).await;
                    let status = response.status();
                    tracing::Span::current().record("status_code", status.as_u16());
                    if status.is_server_error() {
                        log_failure(&response);
                    }
                    record(status, started.elapsed());
                    response
                })
                .instrument(span)
        }))
}

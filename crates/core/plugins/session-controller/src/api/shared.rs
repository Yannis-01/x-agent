//! Shared session endpoints. The controller owns the route shapes, while the
//! host supplies boot-scoped progress, media and work-item handlers.
use axum::{Router, extract::DefaultBodyLimit, routing::MethodRouter};

/// Raw session key for admission before the plugin router decodes path parameters.
pub fn session_segment(path: &str) -> Option<&str> {
    let tail = path
        .strip_prefix("/api/v2/session/")
        .or_else(|| path.strip_prefix("/api/v1/session/"))?;
    tail.split('/').next().filter(|id| !id.is_empty())
}

pub fn observation_routes<S>(progress: MethodRouter<S>, media: MethodRouter<S>) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/api/v2/session/{session_id}/progress", progress)
        .route(
            "/api/v2/session/{session_id}/media/{media_type}/{media_id}/content",
            media,
        )
}

pub fn work_item_routes<S>(
    create: MethodRouter<S>,
    read: MethodRouter<S>,
    takeover: MethodRouter<S>,
) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/api/v2/work-items", create)
        .route("/api/v2/work-items/{id}", read)
        .route("/api/v2/work-items/{id}/takeover", takeover)
        .layer(DefaultBodyLimit::max(8192))
}

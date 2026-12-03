//! 固定的同源 Web 资源。页面资源公开，状态和命令由 API 凭据保护。

use axum::{
    Router,
    extract::Path,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};

const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'";

pub(super) fn router() -> Router {
    Router::new()
        .route("/ui", get(index))
        .route("/ui/{asset}", get(file))
}

pub(super) fn is_public_asset(path: &str) -> bool {
    path == "/ui"
        || path
            .strip_prefix("/ui/")
            .is_some_and(|name| asset(name).is_some())
}

async fn index() -> Response {
    static_asset(
        "text/html; charset=utf-8",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../clients/web/index.html"
        )),
    )
}

async fn file(Path(name): Path<String>) -> Response {
    match asset(&name) {
        Some((content_type, data)) => static_asset(content_type, data),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

fn asset(name: &str) -> Option<(&'static str, &'static str)> {
    let javascript = "text/javascript; charset=utf-8";
    Some(match name {
        "styles.css" => (
            "text/css; charset=utf-8",
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../clients/web/styles.css"
            )),
        ),
        "main.mjs" => (
            javascript,
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../clients/web/main.mjs"
            )),
        ),
        "api.mjs" => (
            javascript,
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../clients/web/api.mjs"
            )),
        ),
        "events.mjs" => (
            javascript,
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../clients/web/events.mjs"
            )),
        ),
        "websocket-events.mjs" => (
            javascript,
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../clients/web/websocket-events.mjs"
            )),
        ),
        "bus-events.mjs" => (
            javascript,
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../clients/web/bus-events.mjs"
            )),
        ),
        "live-preview.mjs" => (
            javascript,
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../clients/web/live-preview.mjs"
            )),
        ),
        "artifacts.mjs" => (
            javascript,
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../clients/web/artifacts.mjs"
            )),
        ),
        "plugins.mjs" => (
            javascript,
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../clients/web/plugins.mjs"
            )),
        ),
        "plugin-inventory.mjs" => (
            javascript,
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../clients/web/plugin-inventory.mjs"
            )),
        ),
        "approvals.mjs" => (
            javascript,
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../clients/web/approvals.mjs"
            )),
        ),
        "notifications.mjs" => (
            javascript,
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../clients/web/notifications.mjs"
            )),
        ),
        "maintenance-view.mjs" => (
            javascript,
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../clients/web/maintenance-view.mjs"
            )),
        ),
        "diagnostics.mjs" => (
            javascript,
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../clients/web/diagnostics.mjs"
            )),
        ),
        "backup.mjs" => (
            javascript,
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../clients/web/backup.mjs"
            )),
        ),
        "session-catalog.mjs" => (
            javascript,
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../clients/web/session-catalog.mjs"
            )),
        ),
        "branches.mjs" => (
            javascript,
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../clients/web/branches.mjs"
            )),
        ),
        "commands.mjs" => (
            javascript,
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../clients/web/commands.mjs"
            )),
        ),
        "prompt-activity.mjs" => (
            javascript,
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../clients/web/prompt-activity.mjs"
            )),
        ),
        "status-observation.mjs" => (
            javascript,
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../clients/web/status-observation.mjs"
            )),
        ),
        "health-check.mjs" => (
            javascript,
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../clients/web/health-check.mjs"
            )),
        ),
        _ => return None,
    })
}

fn static_asset(content_type: &'static str, data: &'static str) -> Response {
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CONTENT_SECURITY_POLICY, CSP),
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::REFERRER_POLICY, "no-referrer"),
        ],
        data,
    )
        .into_response()
}

#[cfg(test)]
#[path = "../../tests/unit/service/ui/tests.rs"]
mod tests;

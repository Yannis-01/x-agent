//! The page is a client of this exact loopback origin. It has no authority
//! until the user redeems a native one-time code via the browser auth API.
use super::LocalAccess;
use axum::{
    Extension, Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use std::net::SocketAddr;

pub(super) const PAGE: &str = "/web";
pub(super) const SCRIPT: &str = "/web/client.js";

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Start {
    host: Option<String>,
    display_url: Option<String>,
}

pub(super) async fn start(
    Extension(access): Extension<LocalAccess>,
    Json(request): Json<Start>,
) -> Response {
    if request.host.is_some() || request.display_url.is_some() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let (origin, _) = access.browser_issuance();
    let Some(addr) = origin
        .strip_prefix("http://")
        .and_then(|s| s.parse::<SocketAddr>().ok())
        .filter(|s| s.ip().is_loopback())
    else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    Json(serde_json::json!({
        "host":addr.ip().to_string(), "port":addr.port(), "displayUrl":format!("{origin}{PAGE}"), "ready":true
    })).into_response()
}

fn asset(content_type: &'static str, bytes: &'static str) -> Response {
    ([
        ("content-type", content_type),
        ("cache-control", "no-store"),
        ("referrer-policy", "no-referrer"),
        ("x-content-type-options", "nosniff"),
        ("cross-origin-resource-policy", "same-origin"),
        ("content-security-policy", "default-src 'none'; script-src 'self'; style-src 'unsafe-inline'; connect-src 'self'; img-src blob:; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"),
    ],bytes).into_response()
}

pub(super) async fn page() -> Response {
    asset(
        "text/html; charset=utf-8",
        include_str!("web_client/index.html"),
    )
}
pub(super) async fn script() -> Response {
    asset(
        "text/javascript; charset=utf-8",
        include_str!("web_client/client.js"),
    )
}

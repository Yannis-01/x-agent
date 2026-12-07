//! 设备身份的路由级资源约束。

use crate::{ErrorResponse, ServerState};
use axum::{
    Json,
    extract::MatchedPath,
    http::{StatusCode, request::Parts},
    response::{IntoResponse, Response},
};

pub(super) async fn check_device_route(
    _state: &ServerState,
    parts: &mut Parts,
    _owner: String,
) -> Option<Response> {
    let pattern = parts.extensions.get::<MatchedPath>()?.as_str();
    if (pattern.starts_with("/api/v1/approvals/")
        && !(pattern == crate::approval::owner::RESPOND_PATH
            && parts.method == axum::http::Method::POST))
        || pattern == "/api/v1/capabilities/evaluate"
    {
        return Some(
            (
                StatusCode::FORBIDDEN,
                Json(ErrorResponse::new(
                    "permission_denied",
                    "a trusted launcher is required for this command",
                    false,
                )),
            )
                .into_response(),
        );
    }
    None
}

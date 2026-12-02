//! 设备身份的路由级资源约束。

use crate::{ErrorResponse, ServerState};
use axum::{
    Json,
    extract::{FromRequestParts, MatchedPath, RawPathParams},
    http::{Method, StatusCode, request::Parts},
    response::{IntoResponse, Response},
};

pub(super) async fn check_device_route(
    state: &ServerState,
    parts: &mut Parts,
    owner: String,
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
    if pattern == crate::session_deletion::PATH {
        // 删除重试时 Session 已不存在，删除端点在同一事务中核对归属与原回执。
        return None;
    }
    if (pattern == crate::model_http::SELECTION_PATH && parts.method == Method::PUT)
        || (matches!(
            pattern,
            crate::session_branches::PATH
                | crate::session_lifecycle::ARCHIVE_PATH
                | crate::session_lifecycle::RESTORE_PATH
                | crate::session_export::PATH
        ) && parts.method == Method::POST)
        || (matches!(
            pattern,
            crate::session_messages::PATH
                | crate::session_projection::SESSION_PATH
                | crate::session_projection::SNAPSHOT_PATH
                | crate::session_export::DOWNLOAD_PATH
        ) && matches!(parts.method, Method::GET | Method::HEAD))
    {
        // 这些端口在同一个读写视图中核对资源归属，再访问业务数据。
        return None;
    }
    let binding = if pattern.contains("{session_id}") {
        "session_id"
    } else if pattern.contains("{turn_id}") {
        "turn_id"
    } else {
        return None;
    };
    let target = RawPathParams::from_request_parts(parts, &())
        .await
        .ok()
        .and_then(|params| {
            params
                .iter()
                .find(|(name, _)| *name == binding)
                .map(|(_, value)| value.to_owned())
        });
    let owns_resource = match (state.session_projection_reader(), target) {
        (Some(store), Some(resource)) => {
            // 路由参数由 Axum 解码，不能通过不同的编码形式改变资源身份。
            tokio::task::spawn_blocking(move || {
                if binding == "session_id" {
                    store.session_visible(&resource, Some(&owner))
                } else {
                    store.turn_owned(&resource, &owner)
                }
            })
            .await
            .is_ok_and(|result| result.unwrap_or(false))
        }
        _ => false,
    };
    (!owns_resource).then(|| {
        (
            StatusCode::NOT_FOUND,
            Json(ErrorResponse::new("not_found", "resource not found", false)),
        )
            .into_response()
    })
}

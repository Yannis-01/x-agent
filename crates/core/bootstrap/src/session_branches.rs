//! Session 内分支创建，可信事务核对主体、幂等证据和分支切点。

use crate::{ErrorResponse, ServerState, device_credentials::TokenScope, write_json::WriteJson};
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use session_management_contracts::{BranchCreateError, SessionBranchCommand};

mod backend;
pub(crate) use backend::{SessionBranchPlugin, SessionBranchService};

#[cfg(test)]
#[path = "../tests/unit/session_branches/tests.rs"]
mod tests;

pub(crate) const PATH: &str = "/api/v1/sessions/{session_id}/branches";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateBranchRequest {
    pub branch_id: String,
    pub parent_branch_id: Option<String>,
    pub fork_event_id: Option<String>,
}

pub(crate) fn valid_branch_id(value: &str) -> bool {
    !value.trim().is_empty() && !value.contains(':') && !value.chars().any(char::is_control)
}

pub(crate) async fn create_branch(
    State(state): State<ServerState>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    WriteJson(input): WriteJson<CreateBranchRequest>,
) -> Response {
    let Some(identity) = state.identify(&headers, TokenScope::Write) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(ErrorResponse::new(
                "permission_denied",
                "Bearer token required",
                false,
            )),
        )
            .into_response();
    };
    let Some(writer) = state.session_branch_writer() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(ErrorResponse::new(
                "unavailable",
                "branch storage is not configured",
                true,
            )),
        )
            .into_response();
    };
    if !valid_branch_id(&input.branch_id)
        || input
            .parent_branch_id
            .as_deref()
            .is_some_and(|parent| !valid_branch_id(parent))
        || input
            .fork_event_id
            .as_deref()
            .is_some_and(|event| event.trim().is_empty() || event.chars().any(char::is_control))
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse::new(
                "validation",
                "branch identity or fork event is invalid",
                false,
            )),
        )
            .into_response();
    }
    let response_branch_id = input.branch_id.clone();
    let response_session_id = session_id.clone();
    let result = tokio::task::spawn_blocking(move || {
        writer.create_checked_branch(SessionBranchCommand {
            session_id: &session_id,
            owner_id: identity.session_owner(),
            branch_id: &input.branch_id,
            parent_branch_id: input.parent_branch_id.as_deref(),
            fork_event_id: input.fork_event_id.as_deref(),
        })
    })
    .await;
    match result {
        Ok(Ok(())) => (
            StatusCode::CREATED,
            Json(serde_json::json!({
                "branch_id": response_branch_id, "session_id": response_session_id,
            })),
        )
            .into_response(),
        Ok(Err(BranchCreateError::Conflict)) => (
            StatusCode::CONFLICT,
            Json(ErrorResponse::new(
                "conflict",
                "branch or session state conflicts",
                false,
            )),
        )
            .into_response(),
        Ok(Err(BranchCreateError::Busy)) => (
            StatusCode::CONFLICT,
            Json(ErrorResponse::new(
                "conflict",
                "session write is temporarily busy",
                true,
            )),
        )
            .into_response(),
        Ok(Err(BranchCreateError::NotFound)) => (
            StatusCode::NOT_FOUND,
            Json(ErrorResponse::new(
                "not_found",
                "session, parent branch, or fork event not found",
                false,
            )),
        )
            .into_response(),
        _ => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(ErrorResponse::new(
                "unavailable",
                "branch persistence failed",
                true,
            )),
        )
            .into_response(),
    }
}

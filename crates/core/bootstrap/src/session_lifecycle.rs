//! 手动归档与恢复入口。事务、版本和命令回执统一由持久层提交。

use crate::{
    ErrorResponse, RequestIdentity, ServerState, device_credentials::TokenScope,
    events::EventReadError, validation_response, write_json::WriteJson,
};
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use core_contracts::{SessionChange, SessionCommand, SessionId, SessionLifecycleError};
use serde::Deserialize;

mod backend;
pub(crate) use backend::{Backend, SessionLifecyclePlugin, SessionLifecycleService};

pub(crate) const ARCHIVE_PATH: &str = "/api/v1/sessions/{session_id}/archive";
pub(crate) const RESTORE_PATH: &str = "/api/v1/sessions/{session_id}/restore";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    request_id: String,
    idempotency_key: String,
    state_version: i64,
}

pub(crate) async fn archive(
    State(state): State<ServerState>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    WriteJson(input): WriteJson<Request>,
) -> Response {
    change(state, session_id, headers, input, SessionChange::Archive).await
}

pub(crate) async fn restore(
    State(state): State<ServerState>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    WriteJson(input): WriteJson<Request>,
) -> Response {
    change(state, session_id, headers, input, SessionChange::Restore).await
}

async fn change(
    state: ServerState,
    session_id: String,
    headers: HeaderMap,
    input: Request,
    change: SessionChange,
) -> Response {
    let Some(identity) = state.identify(&headers, TokenScope::Write) else {
        return EventReadError::Unauthorized.into_response();
    };
    if input.request_id.trim().is_empty()
        || input.idempotency_key.trim().is_empty()
        || input.state_version < 0
    {
        return validation_response("invalid session lifecycle command", None);
    }
    let Some(backend) = state.session_lifecycle_backend() else {
        return problem(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "session storage is not configured",
            input.request_id,
        );
    };
    let request_id = input.request_id.clone();
    let response_id = session_id.clone();
    let result = tokio::task::spawn_blocking(move || {
        let owner = match &identity {
            RequestIdentity::Launcher => None,
            RequestIdentity::Device { owner_id, .. } => Some(owner_id.as_str()),
        };
        let transition = backend.change(SessionCommand {
            session_id: &session_id,
            owner_id: owner,
            request_id: &input.request_id,
            idempotency_key: &input.idempotency_key,
            expected_version: input.state_version,
            change,
        });
        // The cleanup belongs to the committed archive: it must still run when the
        // request future is dropped after the blocking task has started.
        if matches!(change, SessionChange::Archive) && transition.is_ok() {
            state.clear_file_observations(SessionId::from(session_id.as_str()));
        }
        transition
    })
    .await;
    match result {
        Ok(Ok(transition)) => Json(serde_json::json!({
            "session_id": response_id,
            "state": transition.state,
            "state_version": transition.state_version,
        }))
        .into_response(),
        Ok(Err(SessionLifecycleError::NotFound)) => problem(
            StatusCode::NOT_FOUND,
            "not_found",
            "session not found",
            request_id,
        ),
        Ok(Err(SessionLifecycleError::Conflict)) => problem(
            StatusCode::CONFLICT,
            "conflict",
            "session state, version, command or execution slot conflicts",
            request_id,
        ),
        Ok(Err(SessionLifecycleError::Busy)) => (
            StatusCode::CONFLICT,
            Json(
                ErrorResponse::new("conflict", "session write is temporarily busy", true)
                    .with_request_id(request_id),
            ),
        )
            .into_response(),
        _ => problem(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "session state could not be saved",
            request_id,
        ),
    }
}

fn problem(status: StatusCode, code: &str, detail: &str, request_id: String) -> Response {
    (
        status,
        Json(
            ErrorResponse::new(code, detail, status.is_server_error()).with_request_id(request_id),
        ),
    )
        .into_response()
}

#[cfg(test)]
#[path = "../tests/unit/session_lifecycle/tests.rs"]
mod tests;

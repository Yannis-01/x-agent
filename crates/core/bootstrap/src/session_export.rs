//! 本机 HTTP Session 导出与短期下载。写入口沿用 Host、Origin、CSRF 和限流。

use crate::{
    ErrorResponse, RequestIdentity, ServerState, device_credentials::TokenScope,
    events::EventReadError, service::LocalAccess, validation_response, write_json::WriteJson,
};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use context_management_contracts::{SessionExportError, SessionExportStore};
use serde::Deserialize;

mod archive;
mod backend;
mod registry;
pub(crate) use backend::{SessionExportPlugin, SessionExportService};
pub(crate) use registry::SessionExports;

pub(crate) const PATH: &str = "/api/v1/sessions/{session_id}/export";
pub(crate) const DOWNLOAD_PATH: &str = "/api/v1/sessions/{session_id}/exports/{export_id}";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    request_id: String,
    idempotency_key: String,
    state_version: i64,
    confirmation_token: Option<String>,
}

pub(crate) async fn export(
    State(state): State<ServerState>,
    access: Option<Extension<LocalAccess>>,
    exports: Option<Extension<SessionExports>>,
    Path(session): Path<String>,
    headers: HeaderMap,
    WriteJson(input): WriteJson<Request>,
) -> Response {
    let Some(owner) = owner(&state, &headers, TokenScope::Write) else {
        return EventReadError::Unauthorized.into_response();
    };
    if !valid_id(&input.request_id)
        || !valid_id(&input.idempotency_key)
        || !valid_id(&session)
        || input.state_version < 0
    {
        return validation_response("invalid session export command", None);
    }
    let request_id = input.request_id.clone();
    let (Some(Extension(access)), Some(Extension(exports)), Some(store)) =
        (access, exports, state.session_export_store())
    else {
        return unavailable(Some(&request_id));
    };
    let lease = access.instance_lease();
    let response = tokio::task::spawn_blocking(move || {
        let _lease = lease;
        exports.apply(store.as_ref(), &session, &owner, input)
    })
    .await;
    match response {
        Ok(Ok(value)) => json_response(StatusCode::ACCEPTED, value),
        Ok(Err(error)) => storage_problem(error, Some(&request_id)),
        Err(_) => unavailable(Some(&request_id)),
    }
}

pub(crate) async fn download(
    State(state): State<ServerState>,
    access: Option<Extension<LocalAccess>>,
    exports: Option<Extension<SessionExports>>,
    Path((session, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let Some(owner) = owner(&state, &headers, TokenScope::Read) else {
        return EventReadError::Unauthorized.into_response();
    };
    let (Some(Extension(access)), Some(Extension(exports)), Some(store)) =
        (access, exports, state.session_export_store())
    else {
        return unavailable(None);
    };
    let lease = access.instance_lease();
    let bytes = tokio::task::spawn_blocking(move || {
        let _lease = lease;
        store.authorize_export(&session, &owner)?;
        exports.download(&session, &owner, &id)
    })
    .await;
    match bytes {
        Ok(Ok(body)) => (
            [
                (header::CACHE_CONTROL, "no-store"),
                (header::CONTENT_TYPE, "application/zip"),
                (
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"codeagent-session.zip\"",
                ),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            body,
        )
            .into_response(),
        Ok(Err(error)) => storage_problem(error, None),
        Err(_) => unavailable(None),
    }
}

fn owner(state: &ServerState, headers: &HeaderMap, scope: TokenScope) -> Option<String> {
    state
        .identify(headers, scope)
        .map(|identity| match identity {
            RequestIdentity::Launcher => "local-user".into(),
            RequestIdentity::Device { owner_id, .. } => owner_id,
        })
}

fn valid_id(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
}

fn storage_problem(error: SessionExportError, request_id: Option<&str>) -> Response {
    match error {
        SessionExportError::NotFound => problem(
            StatusCode::NOT_FOUND,
            "not_found",
            "session or export not found",
            request_id,
        ),
        SessionExportError::Conflict => problem(
            StatusCode::CONFLICT,
            "conflict",
            "version, export confirmation, contents or size conflicts",
            request_id,
        ),
        SessionExportError::Unavailable => unavailable(request_id),
    }
}

fn unavailable(request_id: Option<&str>) -> Response {
    problem(
        StatusCode::SERVICE_UNAVAILABLE,
        "unavailable",
        "session export unavailable",
        request_id,
    )
}

fn problem(status: StatusCode, code: &str, detail: &str, request_id: Option<&str>) -> Response {
    let mut error = ErrorResponse::new(code, detail, status.is_server_error()).with_status(status);
    if let Some(request_id) = request_id {
        error = error.with_request_id(request_id);
    }
    json_response(status, error)
}

fn json_response(status: StatusCode, value: impl serde::Serialize) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(value)).into_response()
}

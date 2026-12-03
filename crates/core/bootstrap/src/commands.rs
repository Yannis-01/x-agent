//! HTTP boundary for prompt-command assets, following the detailed design.
//!
//! Endpoints (install is intentionally out of scope in this delivery):
//!   GET    /api/v1/commands
//!   GET    /api/v1/commands/{name}
//!   DELETE /api/v1/commands/{name}
//!   GET    /api/v1/commands/all
//!
//! Handlers only translate between wire DTOs and the catalogue service.

use crate::models::{ErrorResponse, RequestIdentity, ServerState};
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use skill_command_contracts::ExtensionError;
use skill_command_contracts::wire::{
    CommandAllResponse, CommandListResponse, CommandView, DeleteReceipt,
};

fn unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(ErrorResponse::new(
            "unavailable",
            "command catalogue is not mounted",
            false,
        )),
    )
        .into_response()
}

fn extension_error(error: ExtensionError) -> Response {
    let (status, code) = match &error {
        ExtensionError::NotFound(_) => (StatusCode::NOT_FOUND, "not_found"),
        ExtensionError::Disabled(_) => (StatusCode::FORBIDDEN, "permission_denied"),
        ExtensionError::Locked(_) => (StatusCode::CONFLICT, "conflict"),
        ExtensionError::Invalid(_, _) => (StatusCode::BAD_REQUEST, "validation"),
        ExtensionError::Unavailable(_) => (StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
    };
    (
        status,
        Json(ErrorResponse::new(code, error.to_string(), false).with_status(status.as_u16())),
    )
        .into_response()
}

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(ErrorResponse::new(
            "permission_denied",
            "Bearer token required",
            false,
        )),
    )
        .into_response()
}

fn require_read(state: &ServerState, headers: &HeaderMap) -> Option<RequestIdentity> {
    state.identify(headers, crate::device_credentials::TokenScope::Read)
}

fn view(command: skill_command_contracts::CommandSummary) -> CommandView {
    CommandView {
        name: command.name,
        description: command.description,
        scope: match command.scope {
            skill_command_contracts::ExtensionScope::User => {
                skill_command_contracts::wire::ExtensionScopeView::User
            }
            skill_command_contracts::ExtensionScope::Project => {
                skill_command_contracts::wire::ExtensionScopeView::Project
            }
        },
        path: command.path,
    }
}

pub(crate) async fn list(State(state): State<ServerState>, headers: HeaderMap) -> Response {
    if require_read(&state, &headers).is_none() {
        return unauthorized();
    }
    let Some(service) = state.managed_commands.clone() else {
        return unavailable();
    };
    let commands = match service.list() {
        Ok(value) => value,
        Err(error) => return extension_error(error),
    };
    Json(CommandListResponse {
        commands: commands.into_iter().map(view).collect(),
    })
    .into_response()
}

pub(crate) async fn list_all(State(state): State<ServerState>, headers: HeaderMap) -> Response {
    if require_read(&state, &headers).is_none() {
        return unauthorized();
    }
    let Some(service) = state.managed_commands.clone() else {
        return unavailable();
    };
    let commands = match service.list() {
        Ok(value) => value,
        Err(error) => return extension_error(error),
    };
    Json(CommandAllResponse {
        commands: commands.into_iter().map(view).collect(),
        market_commands: Vec::new(),
    })
    .into_response()
}

pub(crate) async fn detail(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    if require_read(&state, &headers).is_none() {
        return unauthorized();
    }
    let Some(service) = state.managed_commands.clone() else {
        return unavailable();
    };
    // The design returns CommandSpec (metadata); the body is available through
    // `load` and is not part of the public detail view.
    let command = match service.get(&name) {
        Ok(value) => value,
        Err(error) => return extension_error(error),
    };
    Json(view(command.summary)).into_response()
}

pub(crate) async fn delete(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    // Deleting is a write: require a write-scoped token.
    if state
        .identify(&headers, crate::device_credentials::TokenScope::Write)
        .is_none()
    {
        return unauthorized();
    }
    let Some(service) = state.managed_commands.clone() else {
        return unavailable();
    };
    let command = match service.get(&name) {
        Ok(value) => value,
        Err(error) => return extension_error(error),
    };
    let path = std::path::Path::new(&command.summary.path);
    match std::fs::remove_file(path) {
        Ok(()) => Json(DeleteReceipt { success: true }).into_response(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Json(DeleteReceipt { success: true }).into_response()
        }
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse::new("internal", error.to_string(), false)),
        )
            .into_response(),
    }
}

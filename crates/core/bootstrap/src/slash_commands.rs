//! HTTP boundary for the slash-command registry, aligned with the OpenAPI
//! contracts in `core-openapi/src/v1/skill`:
//!
//!   GET  /api/v1/slash-command          list every registered `/<name>`
//!   POST /api/v1/slash-command/execute  body { line, session_id? }
//!
//! The handler only translates between wire DTOs and the registry service;
//! commands are contributed by feature plugins. A `Submit` result is admitted
//! through the regular turn path, so `/team:fix 42` behaves exactly like
//! typing the rendered prompt.

use crate::models::{ErrorResponse, RequestIdentity, ServerState, SubmitTurnRequest};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use core_contracts::CancellationToken;
use extension_management_contracts::extensions::{
    SlashCommandExecuteBody, SlashCommandExecuteResponse, SlashCommandInfo,
};
use skill_command_contracts::{
    SlashCommandContext, SlashCommandError, SlashCommandRegistryService, SlashCommandResult,
};

fn unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(ErrorResponse::new(
            "unavailable",
            "slash command registry is not mounted",
            false,
        )),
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

/// Read endpoints accept a read-scoped token.
fn require_read(state: &ServerState, headers: &HeaderMap) -> Option<RequestIdentity> {
    state.identify(headers, crate::device_credentials::TokenScope::Read)
}

fn command_error(error: SlashCommandError) -> Response {
    let (status, code) = match &error {
        SlashCommandError::Unknown(_) => (StatusCode::NOT_FOUND, "not_found"),
        SlashCommandError::Conflict(_) => (StatusCode::CONFLICT, "conflict"),
        SlashCommandError::InvalidName(_) | SlashCommandError::InvalidArgument(_, _) => {
            (StatusCode::BAD_REQUEST, "validation")
        }
        SlashCommandError::Failed(_, _) => (StatusCode::INTERNAL_SERVER_ERROR, "internal"),
    };
    (
        status,
        Json(ErrorResponse::new(code, error.to_string(), false).with_status(status.as_u16())),
    )
        .into_response()
}

fn context(session_id: Option<&str>) -> SlashCommandContext<'_> {
    SlashCommandContext {
        session_id,
        cancellation: CancellationToken::default(),
    }
}

pub(crate) async fn list_commands(
    State(state): State<ServerState>,
    headers: HeaderMap,
) -> Response {
    if require_read(&state, &headers).is_none() {
        return unauthorized();
    }
    let Some(registry) = state.managed_slash_commands.clone() else {
        return unavailable();
    };
    let commands: Vec<SlashCommandInfo> = registry
        .list()
        .into_iter()
        .map(|entry| SlashCommandInfo {
            name: entry.name,
            description: entry.description,
            aliases: entry.aliases,
        })
        .collect();
    Json(commands).into_response()
}

pub(crate) async fn execute_command(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(request): Json<SlashCommandExecuteBody>,
) -> Response {
    let Some(registry) = state.managed_slash_commands.clone() else {
        return unavailable();
    };
    let Some(identity) = state.identify(&headers, crate::device_credentials::TokenScope::Write)
    else {
        return unauthorized();
    };
    let session_id = request.session_id.clone();
    let result = match registry
        .dispatch_line(&request.line, &context(session_id.as_deref()))
        .await
    {
        Ok(result) => result,
        Err(error) => return command_error(error),
    };
    match result {
        SlashCommandResult::Text(content) => Json(SlashCommandExecuteResponse {
            kind: "text".into(),
            content,
            turn_id: None,
        })
        .into_response(),
        SlashCommandResult::Submit(content) => {
            // Submit through the regular admission path. A missing session is
            // a usage error because prompt assets must run inside a session.
            let Some(session_id) = session_id else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(ErrorResponse::new(
                        "validation",
                        "session_id is required to submit a slash command",
                        false,
                    )),
                )
                    .into_response();
            };
            let Ok(id) = request_id() else {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(ErrorResponse::new(
                        "unavailable",
                        "cannot allocate request id",
                        true,
                    )),
                )
                    .into_response();
            };
            let admission = crate::turns::execute_submit(
                &state,
                &identity,
                session_id,
                SubmitTurnRequest {
                    request_id: id.clone(),
                    idempotency_key: id,
                    input: content.clone(),
                    branch_id: None,
                    model: None,
                    client_capabilities: Vec::new(),
                },
            );
            // Normalise the admission response into the slash-command envelope
            // so clients handle one DTO. Errors pass through unchanged.
            let (parts, body) = admission.into_parts();
            if !parts.status.is_success() {
                return Response::from_parts(parts, body);
            }
            let turn_id = serde_json::from_slice::<serde_json::Value>(
                &axum::body::to_bytes(body, 64 * 1024)
                    .await
                    .unwrap_or_default(),
            )
            .ok()
            .and_then(|value| {
                value
                    .get("turn_id")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            });
            (
                // Admission is asynchronous: the turn is accepted, not completed.
                StatusCode::ACCEPTED,
                Json(SlashCommandExecuteResponse {
                    kind: "submit".into(),
                    content,
                    turn_id,
                }),
            )
                .into_response()
        }
    }
}

/// Random request identifier in the same hex form the rest of the server uses.
fn request_id() -> Result<String, ()> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| ())?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

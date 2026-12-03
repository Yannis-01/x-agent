//! Session 创建入口和本机幂等回执。

use crate::{
    CreateSessionRequest, ErrorResponse, ServerState, SessionResponse,
    device_credentials::TokenScope, model_http, model_scope::load_workspace_settings,
    validation_response, write_json::WriteJson,
};
use axum::{
    Extension, Json,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use codeagent_plugin_session_management::storage::SessionDeletionFence;
use context_management_contracts::{SessionCreateCommand, SessionCreateError};
use core_contracts::{CreateSession, SessionId};
use model_access_contracts::{ModelSelectionBackend, ModelSelectionError};

mod backend;
#[cfg(test)]
#[path = "../tests/unit/sessions/tests.rs"]
mod tests;
pub(crate) use backend::{SessionCreatePlugin, SessionCreateService};

pub(crate) async fn create_session(
    State(state): State<ServerState>,
    fence: Option<Extension<SessionDeletionFence>>,
    headers: HeaderMap,
    WriteJson(input): WriteJson<CreateSessionRequest>,
) -> Response {
    let Some(identity) = state.identify(&headers, TokenScope::Write) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(
                ErrorResponse::new("permission_denied", "Bearer token required", false)
                    .with_status(StatusCode::UNAUTHORIZED),
            ),
        )
            .into_response();
    };
    let session = input.session_id.clone().unwrap_or_else(|| {
        input
            .request_id
            .as_ref()
            .map_or_else(String::new, |id| format!("session-{id}"))
    });
    let request = match complete_request(&input) {
        Ok(request) => request,
        Err(detail) => return validation_response(detail, input.request_id.as_deref()),
    };
    let id = SessionId::from(session.clone());
    let request_id = input.request_id.as_deref().unwrap_or("");
    let command = match SessionCreateCommand::new(&id, request.as_ref()) {
        Ok(command) => command,
        Err(error) => return validation_response(&error.to_string(), input.request_id.as_deref()),
    };
    let Ok(mut app) = state.lock_app() else {
        return creation_error_response(SessionCreateError::Unavailable, request_id);
    };
    // Session ID 用于历史镜像中的身份匹配，删除确认后不把它分配给另一会话。
    let session_exists = app.session(&id).is_some();
    if let Some(Extension(fence)) = fence
        && !session_exists
    {
        match fence.contains(&session) {
            Ok(true) => return conflict(input.request_id.as_deref()),
            Ok(false) => (),
            Err(error) => {
                return creation_error_response(error.into(), request_id);
            }
        }
    }
    // 旧客户端仅提交 Session ID，这个兼容入口沿用重复 ID 冲突语义。
    if request.is_none() && session_exists {
        return conflict(None);
    }
    if let Some(creator) = state.session_creator() {
        // 只对实际新建读取当前偏好。完整创建请求重放保留原先的会话选择。
        let initial = if session_exists {
            None
        } else if let Some(selector) = state.model_selector() {
            let admission = identity.admission_scope();
            let workspace = request
                .as_ref()
                .map_or("workspace-local", |request| request.workspace_id.as_str());
            let scope = match state.storage.as_ref() {
                Some(store) => {
                    match store.model_workspace_scope(admission, Some(workspace), None) {
                        Ok(Some((scope, root))) => {
                            if load_workspace_settings(&state, &scope, &root).is_err() {
                                return creation_error_response(
                                    SessionCreateError::Unavailable,
                                    request_id,
                                );
                            }
                            Some(scope)
                        }
                        Ok(None) if workspace == "workspace-local" => None,
                        Ok(None) => {
                            return creation_error_response(
                                SessionCreateError::WorkspaceNotFound,
                                request_id,
                            );
                        }
                        Err(_) => {
                            return creation_error_response(
                                SessionCreateError::Unavailable,
                                request_id,
                            );
                        }
                    }
                }
                _ => None,
            };
            let initial = match &scope {
                Some(scope) => selector.initial_model_for(admission, scope),
                None => selector.initial_model(admission),
            };
            match initial {
                Ok(model) => Some(model),
                Err(ModelSelectionError::ModelUnavailable)
                    if state.model_settings_loader.is_some()
                        && state.model_catalog().is_some_and(|catalog| {
                            match scope.as_ref() {
                                Some(scope) => catalog.providers_for(scope),
                                None => catalog.providers(),
                            }
                            .is_empty()
                        }) =>
                {
                    None
                }
                Err(_) => {
                    return creation_error_response(SessionCreateError::Unavailable, request_id);
                }
            }
        } else {
            None
        };
        let command = match initial.as_ref() {
            Some(model) => command.with_initial_model(model),
            None => command,
        };
        if let Err(error) = creator.create_session(command) {
            return creation_error_response(error, request_id);
        }
        app.restore_session(id);
    } else if let Some(request) = request {
        if let Err(error) = app.create_session_request(id, request) {
            return crate::app_error_response(error, Some(request_id.to_owned()));
        }
    } else {
        app.create_session(id);
    }
    drop(app);
    let model_selection = state
        .identify(&headers, TokenScope::ProvidersRead)
        .and_then(|_| {
            model_http::session_selection(&state, &session, identity.session_owner())
                .unwrap_or_else(|_| {
                    // 创建回执已提交。暂时无法读取选择时，客户端仍可重读 Session。
                    tracing::warn!("created session model selection unavailable");
                    None
                })
        });
    (
        StatusCode::CREATED,
        Json(SessionResponse {
            session_id: session,
            state: "Active",
            model_selection,
        }),
    )
        .into_response()
}

fn complete_request(input: &CreateSessionRequest) -> Result<Option<CreateSession>, &'static str> {
    if input.request_id.is_none()
        && input.idempotency_key.is_none()
        && input.workspace_id.is_none()
        && input.title.is_none()
        && input.config_profile.is_none()
    {
        return Ok(None);
    }
    Ok(Some(CreateSession {
        request_id: input
            .request_id
            .as_deref()
            .ok_or("request_id is required")?
            .into(),
        idempotency_key: input
            .idempotency_key
            .as_deref()
            .ok_or("idempotency_key is required")?
            .into(),
        workspace_id: input
            .workspace_id
            .as_deref()
            .ok_or("workspace_id is required")?
            .into(),
        title: input.title.clone().ok_or("title is required")?,
        config_profile: input
            .config_profile
            .clone()
            .ok_or("config_profile is required")?,
    }))
}

fn creation_error_response(error: SessionCreateError, request_id: &str) -> Response {
    match error {
        SessionCreateError::InvalidIdentifier | SessionCreateError::InvalidRequest => {
            validation_response(&error.to_string(), Some(request_id))
        }
        SessionCreateError::Conflict => conflict(Some(request_id)),
        SessionCreateError::Busy => (
            StatusCode::CONFLICT,
            Json(
                ErrorResponse::new("conflict", "session write is temporarily busy", true)
                    .with_request_id(request_id),
            ),
        )
            .into_response(),
        SessionCreateError::WorkspaceNotFound => (
            StatusCode::NOT_FOUND,
            Json(
                ErrorResponse::new("not_found", "workspace not found", false)
                    .with_request_id(request_id),
            ),
        )
            .into_response(),
        SessionCreateError::Unavailable => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(
                ErrorResponse::new("unavailable", "session persistence failed", true)
                    .with_request_id(request_id),
            ),
        )
            .into_response(),
    }
}

fn conflict(request_id: Option<&str>) -> Response {
    let mut error = ErrorResponse::new(
        "conflict",
        "session already exists or the request differs",
        false,
    );
    if let Some(request_id) = request_id {
        error = error.with_request_id(request_id);
    }
    (StatusCode::CONFLICT, Json(error)).into_response()
}

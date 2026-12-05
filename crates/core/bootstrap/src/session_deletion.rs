//! Session 删除的二次确认 HTTP 入口。

use crate::{
    ErrorResponse, RequestIdentity, ServerState, device_credentials::TokenScope,
    service::LocalAccess, validation_response, write_json::WriteJson,
};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use context_management_contracts::{SessionDeletion, SessionDeletionError, SessionDeletionStore};
use core_contracts::SessionId;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::PathBuf;

mod backend;
pub(crate) use backend::{SessionDeletionPlugin, SessionDeletionService};

#[cfg(test)]
#[path = "../tests/unit/session_deletion/tests.rs"]
mod tests;

#[derive(Clone)]
pub(crate) struct ManagedData(pub PathBuf);

pub(crate) const PATH: &str = "/api/v1/sessions/{session_id}/delete";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    request_id: String,
    idempotency_key: String,
    state_version: i64,
    confirmation_token: Option<String>,
}

pub(crate) async fn delete(
    State(state): State<ServerState>,
    access: Option<Extension<LocalAccess>>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    WriteJson(input): WriteJson<Request>,
) -> Response {
    let Some(identity) = state.identify(&headers, TokenScope::Write) else {
        return crate::events::EventReadError::Unauthorized.into_response();
    };
    if !valid_id(&input.request_id)
        || !valid_id(&input.idempotency_key)
        || !valid_id(&session_id)
        || input.state_version < 0
    {
        return validation_response("invalid session deletion command", None);
    }
    // 仅真实本机监听入口能提供实例锁以及 Host、Origin 和 CSRF 校验。
    let (Some(Extension(access)), Some(store)) = (access, state.session_deletion()) else {
        return problem(StatusCode::SERVICE_UNAVAILABLE, &input.request_id);
    };
    let owner = match identity {
        RequestIdentity::Launcher => "local-user".to_owned(),
        RequestIdentity::Device { owner_id, .. } => owner_id,
    };
    let lease = access.instance_lease();
    let request_id = input.request_id.clone();
    let mut bytes = [0_u8; 32];
    if input.confirmation_token.is_none() && getrandom::fill(&mut bytes).is_err() {
        return problem(StatusCode::SERVICE_UNAVAILABLE, &request_id);
    }
    let result = tokio::task::spawn_blocking(move || {
        let _lease = lease;
        let command = SessionDeletion {
            session_id: &session_id,
            owner_id: &owner,
            request_id: &input.request_id,
            idempotency_key: &input.idempotency_key,
            expected_version: input.state_version,
        };
        if let Some(token) = input.confirmation_token {
            let digest = token_hash(&token)?;
            // 文件核验在应用锁外完成，持久提交与 AppState 更新由同一把锁串行。
            let commit = store.stage_confirmation(command, digest)?;
            let mut app = state
                .lock_app()
                .map_err(|_| SessionDeletionError::Unavailable)?;
            let receipt = commit()?;
            let id = SessionId::from(session_id.as_str());
            app.forget_deleted_session(&id);
            drop(app);
            // 存储层已在删除事务里为该会话的提问写下拒绝事实；这里只唤醒仍在等待
            // 答复的调用方并把它们移出挂起表，客户端不会再看到已删除会话的提问。
            if let Some(questions) = state.ask_user_question() {
                questions.tool().forget_session(&session_id);
            }
            return Ok(json!({
                "session_id": session_id, "state": "Deleted",
                "state_version": receipt.state_version,
            }));
        }
        let digest = Sha256::digest(bytes).into();
        let preview = store.preview(command, digest)?;
        Ok(json!({
            "session_id": session_id, "state": "confirmation_required",
            "state_version": preview.state_version,
            "confirmation_token": hex::encode(bytes),
            "expires_at_unix_seconds": preview.expires_at_unix_seconds,
        }))
    })
    .await;
    match result {
        Ok(Ok(response)) => accepted(response),
        Ok(Err(SessionDeletionError::NotFound)) => problem(StatusCode::NOT_FOUND, &request_id),
        Ok(Err(SessionDeletionError::Conflict)) => problem(StatusCode::CONFLICT, &request_id),
        _ => problem(StatusCode::SERVICE_UNAVAILABLE, &request_id),
    }
}

fn valid_id(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
}

fn token_hash(token: &str) -> Result<[u8; 32], SessionDeletionError> {
    let mut bytes = [0_u8; 32];
    if token.len() != 64 || hex::decode_to_slice(token, &mut bytes).is_err() {
        return Err(SessionDeletionError::Conflict);
    }
    Ok(Sha256::digest(bytes).into())
}

fn accepted(value: Value) -> Response {
    (
        StatusCode::ACCEPTED,
        [(header::CACHE_CONTROL, "no-store")],
        Json(value),
    )
        .into_response()
}

fn problem(status: StatusCode, request_id: &str) -> Response {
    let (code, detail) = match status {
        StatusCode::NOT_FOUND => ("not_found", "session not found"),
        StatusCode::CONFLICT => (
            "conflict",
            "session, deletion confirmation or managed content conflicts",
        ),
        _ => ("unavailable", "session deletion is unavailable"),
    };
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        Json(
            ErrorResponse::new(code, detail, status.is_server_error())
                .with_status(status)
                .with_request_id(request_id),
        ),
    )
        .into_response()
}

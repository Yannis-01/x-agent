//! Turn 接纳与控制命令的 HTTP 适配。
use super::*;
use crate::persistence::{persist_control, retry_control};
use crate::write_json::WriteJson;
use codeagent_plugin_agent_runtime_v2::v1::application::TurnSnapshot;
use codeagent_plugin_session_management::storage::StorageError;
use core_contracts::{
    CancelTurn, IdempotencyKey, RequestId, ResumeTurn, TurnControlCommand, TurnControlKind,
    TurnControlReceipt,
};

mod admission;
pub(crate) use admission::{
    TurnAdmissionPlugin, TurnAdmissionService, execute_submit, submit_turn,
};

pub(crate) async fn cancel_turn(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Path(turn_id): Path<String>,
    WriteJson(input): WriteJson<CancelTurnRequest>,
) -> impl IntoResponse {
    // 取消属于带版本的写操作，因此与 Turn 提交使用相同的认证和校验路径。
    if !state.allows_write(&headers) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(
                ErrorResponse::new("permission_denied", "Bearer token required", false)
                    .with_status(StatusCode::UNAUTHORIZED),
            ),
        )
            .into_response();
    }
    execute_cancel(&state, turn_id, input, None)
}

/// WebSocket 命令携带握手绑定的会话，在读取回执和修改 Turn 前校验归属。
pub(crate) fn execute_cancel(
    state: &ServerState,
    turn_id: String,
    input: CancelTurnRequest,
    bound_session: Option<&str>,
) -> axum::response::Response {
    let request_id = input.request_id.clone();
    let cancel = CancelTurn {
        request_id: RequestId::from(input.request_id),
        idempotency_key: IdempotencyKey::from(input.idempotency_key),
        turn_id: turn_id.clone().into(),
        reason: input.reason,
        state_version: input.state_version,
    };
    if cancel.validate().is_err() {
        return (
            StatusCode::BAD_REQUEST,
            Json(
                ErrorResponse::new("validation", "invalid cancel request", false)
                    .with_request_id(request_id),
            ),
        )
            .into_response();
    }
    let control = TurnControlCommand {
        turn_id: cancel.turn_id.as_str(),
        request_id: cancel.request_id.as_str(),
        idempotency_key: cancel.idempotency_key.as_str(),
        kind: TurnControlKind::Cancel {
            reason: &cancel.reason,
        },
        expected_version: cancel.state_version,
    };
    let Ok(mut app) = state.lock_app() else {
        return persistence_response(
            StorageError::Recovery("application coordinator unavailable".into()).into(),
            request_id,
        );
    };
    if let Some(session_id) = bound_session
        && !app
            .turn(&cancel.turn_id)
            .is_some_and(|turn| turn.session_id.as_str() == session_id)
    {
        return app_error_response(AppError::UnknownTurn, Some(request_id));
    }
    match retry_control(state, control) {
        Ok(Some(receipt)) => return control_receipt_response(receipt),
        Ok(None) => {}
        Err(error) => return persistence_response(error, request_id),
    }
    match app.cancel_turn_with(
        &cancel.turn_id,
        cancel.state_version,
        |transition, promotion| persist_control(state, control, transition, promotion),
    ) {
        Ok(snapshot) => accepted(snapshot),
        Err(error) => persistence_response(error, request_id),
    }
}

pub(crate) async fn resume_turn(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Path(turn_id): Path<String>,
    WriteJson(input): WriteJson<ResumeTurnRequest>,
) -> impl IntoResponse {
    // 恢复必须显式请求，客户端不能根据旧快照推断恢复，也不能静默重启副作用。
    if !state.allows_write(&headers) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(
                ErrorResponse::new("permission_denied", "Bearer token required", false)
                    .with_status(StatusCode::UNAUTHORIZED),
            ),
        )
            .into_response();
    }
    let request_id = input.request_id.clone();
    let resume = ResumeTurn {
        request_id: RequestId::from(input.request_id),
        idempotency_key: IdempotencyKey::from(input.idempotency_key),
        turn_id: turn_id.into(),
        state_version: input.state_version,
    };
    if resume.validate().is_err() {
        return (
            StatusCode::BAD_REQUEST,
            Json(
                ErrorResponse::new("validation", "invalid resume request", false)
                    .with_request_id(request_id),
            ),
        )
            .into_response();
    }
    let control = TurnControlCommand {
        turn_id: resume.turn_id.as_str(),
        request_id: resume.request_id.as_str(),
        idempotency_key: resume.idempotency_key.as_str(),
        kind: TurnControlKind::Resume,
        expected_version: resume.state_version,
    };
    let Ok(mut app) = state.lock_app() else {
        return persistence_response(
            StorageError::Recovery("application coordinator unavailable".into()).into(),
            request_id,
        );
    };
    match retry_control(&state, control) {
        Ok(Some(receipt)) => return control_receipt_response(receipt),
        Ok(None) => {}
        Err(error) => return persistence_response(error, request_id),
    }
    match app.resume_turn_with(&resume.turn_id, resume.state_version, |transition| {
        persist_control(&state, control, transition, None)
    }) {
        Ok(snapshot) => accepted(snapshot),
        Err(error) => persistence_response(error, request_id),
    }
}

fn control_receipt_response(receipt: TurnControlReceipt) -> axum::response::Response {
    (
        StatusCode::ACCEPTED,
        Json(TurnResponse {
            turn_id: receipt.turn_id,
            state: receipt.state.as_persisted_name().to_owned(),
            state_version: receipt.state_version,
        }),
    )
        .into_response()
}

fn accepted(snapshot: TurnSnapshot) -> axum::response::Response {
    (
        StatusCode::ACCEPTED,
        Json(TurnResponse {
            turn_id: snapshot.turn_id.to_string(),
            state: format!("{:?}", snapshot.state),
            state_version: snapshot.state_version,
        }),
    )
        .into_response()
}

fn persistence_response(
    error: TurnPersistenceError,
    request_id: String,
) -> axum::response::Response {
    match error {
        TurnPersistenceError::Storage(error) if error.runtime_fault_kind().is_some() => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(
                ErrorResponse::new("unavailable", "primary storage requires maintenance", false)
                    .with_status(StatusCode::SERVICE_UNAVAILABLE)
                    .with_request_id(request_id),
            ),
        )
            .into_response(),
        TurnPersistenceError::Application(error) => app_error_response(error, Some(request_id)),
        TurnPersistenceError::Storage(StorageError::NotFound(_)) => (
            StatusCode::NOT_FOUND,
            Json(
                ErrorResponse::new("not_found", "branch not found", false)
                    .with_request_id(request_id),
            ),
        )
            .into_response(),
        TurnPersistenceError::Storage(StorageError::TurnConflict) => (
            StatusCode::CONFLICT,
            Json(
                ErrorResponse::new(
                    "conflict",
                    "persisted Turn or its execution slot changed",
                    true,
                )
                .with_request_id(request_id),
            ),
        )
            .into_response(),
        TurnPersistenceError::Storage(StorageError::SessionRecoveryRequired) => (
            StatusCode::CONFLICT,
            Json(
                ErrorResponse::new(
                    "session_recovery_required",
                    "Session requires operator recovery",
                    false,
                )
                .with_request_id(request_id),
            ),
        )
            .into_response(),
        TurnPersistenceError::Storage(StorageError::WriteContention) => (
            StatusCode::CONFLICT,
            Json(
                ErrorResponse::new("conflict", "turn write is temporarily busy", true)
                    .with_request_id(request_id),
            ),
        )
            .into_response(),
        TurnPersistenceError::Storage(error) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(
                ErrorResponse::new(
                    "unavailable",
                    format!("turn persistence failed: {error}"),
                    true,
                )
                .with_request_id(request_id),
            ),
        )
            .into_response(),
    }
}

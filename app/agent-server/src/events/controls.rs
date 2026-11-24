//! 会话 WebSocket 的写命令与结构化回执。

use crate::{
    CancelTurnRequest, ErrorResponse, ServerState, SubmitTurnRequest,
    approval::linked_decision::{self, RuntimeDecision},
    service::LocalAccess,
    turns::{execute_cancel, execute_submit},
};
use axum::{
    Json,
    body::to_bytes,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{future::pending, sync::Arc, time::Duration};

pub(super) const MAX_CONTROL_RESPONSE_BYTES: usize = 128 * 1024;
const READ_RECHECK_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Deserialize)]
#[serde(
    tag = "type",
    content = "payload",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub(super) enum Command {
    Subscribe(Subscribe),
    ApprovalDecision(RuntimeDecision),
    SubmitTurn {
        session_id: String,
        #[serde(flatten)]
        input: SubmitTurnRequest,
    },
    CancelTurn {
        turn_id: String,
        #[serde(flatten)]
        input: CancelTurnRequest,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Subscribe {
    pub(super) session_id: String,
    pub(super) cursor: Option<String>,
    pub(super) request_id: Option<String>,
}

impl Command {
    fn request_id(&self) -> Option<&str> {
        match self {
            Self::Subscribe(input) => input.request_id.as_deref(),
            Self::ApprovalDecision(input) => Some(input.request_id()),
            Self::SubmitTurn { input, .. } => Some(&input.request_id),
            Self::CancelTurn { input, .. } => Some(&input.request_id),
        }
    }
}

pub(super) struct ControlSession {
    pub(super) state: ServerState,
    pub(super) session_id: String,
    pub(super) headers: HeaderMap,
    pub(super) access: Option<LocalAccess>,
}

impl ControlSession {
    pub(super) async fn dispatch(self: &Arc<Self>, command: serde_json::Result<Command>) -> Value {
        let success = if matches!(&command, Ok(Command::ApprovalDecision(_))) {
            "approval_resolved"
        } else {
            "turn_accepted"
        };
        let request_id = command
            .as_ref()
            .ok()
            .and_then(Command::request_id)
            .map(str::to_owned);
        let context = self.clone();
        let result_id = request_id.clone();
        let response =
            tokio::task::spawn_blocking(move || context.execute(command, result_id.as_deref()))
                .await;
        let Ok(response) = response else {
            return internal_error(request_id.as_deref());
        };
        response_frame(response, success, request_id.as_deref()).await
    }

    fn execute(&self, command: serde_json::Result<Command>, id: Option<&str>) -> Response {
        // 只有本机监听器注入的权限边界能启用写命令，不依赖升级时的旧授权结论。
        let access = match &self.access {
            Some(access) => access,
            None => {
                return problem(
                    ErrorResponse::new(
                        "permission_denied",
                        "WebSocket writes are not enabled",
                        false,
                    ),
                    id,
                );
            }
        };
        let _permit = match access.authorize_ws_write(&self.headers, &self.session_id) {
            Ok(permit) => permit,
            Err((status, error)) => return problem((*error).with_status(status), id),
        };
        match command {
            Ok(Command::SubmitTurn { session_id, input }) if session_id == self.session_id => {
                match self
                    .state
                    .identify(&self.headers, crate::device_credentials::TokenScope::Write)
                {
                    Some(identity) => execute_submit(&self.state, &identity, session_id, input),
                    None => problem(
                        ErrorResponse::new("permission_denied", "Bearer token required", false)
                            .with_status(StatusCode::UNAUTHORIZED),
                        id,
                    ),
                }
            }
            Ok(Command::SubmitTurn { .. }) => problem(
                ErrorResponse::new(
                    "permission_denied",
                    "command belongs to another session",
                    false,
                ),
                id,
            ),
            Ok(Command::CancelTurn { turn_id, input }) => {
                execute_cancel(&self.state, turn_id, input, Some(&self.session_id))
            }
            Ok(Command::ApprovalDecision(input)) => linked_decision::execute(
                &self.state,
                &self.headers,
                &input,
                None,
                Some(&self.session_id),
                true,
            ),
            Ok(Command::Subscribe(_)) | Err(_) => problem(
                ErrorResponse::new("validation", "invalid WebSocket command", false),
                id,
            ),
        }
    }
}

pub(super) async fn response_frame(
    response: Response,
    success: &str,
    request_id: Option<&str>,
) -> Value {
    let kind = if response.status().is_success() {
        success
    } else {
        "error"
    };
    // 保持 HTTP 的错误码、版本字段和幂等回执结构。只解码服务端自产的有界 JSON。
    let value = to_bytes(response.into_body(), MAX_CONTROL_RESPONSE_BYTES)
        .await
        .ok()
        .and_then(|body| serde_json::from_slice::<Value>(&body).ok());
    match value {
        Some(payload) => json!({ "type": kind, "request_id": request_id, "payload": payload }),
        None => internal_error(request_id),
    }
}

/// 周期复验长连接的设备令牌和 Session 归属，复用 HTTP 的持久鉴权数据。
pub(super) async fn wait_for_read_revocation(
    access: Option<LocalAccess>,
    headers: HeaderMap,
    session_id: String,
) {
    let Some(access) = access else {
        pending::<()>().await;
        return;
    };
    // 在首轮读取前订阅，避免订阅打开与撤销提交之间错过唤醒。
    let mut changes = access.credential_revocations();
    let authorization = Arc::new((access, headers, session_id));
    loop {
        let check = authorization.clone();
        let valid = tokio::task::spawn_blocking(move || {
            let (access, headers, session_id) = check.as_ref();
            access.can_read(headers, session_id)
        })
        .await;
        if !matches!(valid, Ok(true)) {
            return;
        }
        if let Some(changes) = &mut changes {
            tokio::select! {
                _ = changes.changed() => {}
                () = tokio::time::sleep(READ_RECHECK_INTERVAL) => {}
            }
        } else {
            tokio::time::sleep(READ_RECHECK_INTERVAL).await;
        }
    }
}

fn set_request_id(mut error: ErrorResponse, request_id: Option<&str>) -> ErrorResponse {
    error.request_id = request_id.map(str::to_owned);
    error
}

pub(super) fn problem(error: ErrorResponse, request_id: Option<&str>) -> Response {
    let status = StatusCode::from_u16(error.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, Json(set_request_id(error, request_id))).into_response()
}

pub(super) fn internal_error(request_id: Option<&str>) -> Value {
    let error = ErrorResponse::new("internal", "WebSocket command processing failed", false);
    json!({ "type": "error", "request_id": request_id, "payload": set_request_id(error, request_id) })
}

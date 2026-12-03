//! 按会话读取完成事件引用的助手正文。

use crate::{ErrorResponse, ServerState, device_credentials::TokenScope, events::EventReadError};
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Serialize;
use session_management_contracts::SessionMessageQuery;

mod backend;
pub(crate) use backend::{SessionMessagePlugin, SessionMessageService};

#[cfg(test)]
#[path = "../tests/unit/session_messages/tests.rs"]
mod tests;

pub(crate) const PATH: &str = "/api/v1/sessions/{session_id}/messages/{message_id}";

#[derive(Serialize)]
struct MessageResponse {
    session_id: String,
    turn_id: String,
    message_id: String,
    text: String,
}

pub(crate) async fn get_message(
    State(state): State<ServerState>,
    Path((session_id, message_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let Some(identity) = state.identify(&headers, TokenScope::Read) else {
        return no_store(EventReadError::Unauthorized.into_response());
    };
    let Some(reader) = state.session_message_reader() else {
        return unavailable();
    };
    // 正文只在读取成功时发送，不纳入错误详情。
    let read = tokio::task::spawn_blocking(move || {
        let output = reader.completed_message(SessionMessageQuery {
            session_id: &session_id,
            message_id: &message_id,
            owner_id: identity.session_owner(),
        })?;
        Ok::<_, std::io::Error>(output.map(|output| MessageResponse {
            session_id,
            turn_id: output.turn_id,
            message_id,
            text: output.text,
        }))
    })
    .await;
    match read {
        Ok(Ok(Some(message))) => no_store(Json(message).into_response()),
        Ok(Ok(None)) => no_store(
            (
                StatusCode::NOT_FOUND,
                Json(ErrorResponse::new("not_found", "message not found", false)),
            )
                .into_response(),
        ),
        _ => unavailable(),
    }
}

fn unavailable() -> Response {
    no_store(
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(ErrorResponse::new(
                "unavailable",
                "message storage read failed",
                true,
            )),
        )
            .into_response(),
    )
}

fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

//! 为确需重订的游标错误附上当前 Session 的授权快照。

use super::EventReadError;
use crate::{
    ErrorResponse, ServerState, SessionSnapshotResponse, device_credentials::TokenScope,
    session_projection,
};
use axum::{
    Json,
    http::{HeaderMap, header},
    response::{IntoResponse, Response},
};
use serde::Serialize;

#[cfg(test)]
#[path = "../../tests/unit/events/cursor_problem/tests.rs"]
mod tests;

#[derive(Serialize)]
struct CursorProblem<'a> {
    #[serde(flatten)]
    error: &'a ErrorResponse,
    snapshot: SessionSnapshotResponse,
    cursor: String,
}

impl EventReadError {
    pub(super) fn is_cursor_error(&self) -> bool {
        matches!(self, Self::InvalidCursor(_) | Self::MissingCursor)
    }

    pub(super) async fn response_for_headers(
        self,
        state: &ServerState,
        session_id: &str,
        headers: &HeaderMap,
        max_bytes: Option<usize>,
    ) -> Response {
        if !self.is_cursor_error() {
            return self.into_response();
        }
        let Some(identity) = state.identify(headers, TokenScope::Read) else {
            return Self::Unauthorized.into_response();
        };
        self.response_for_owner(state, session_id, identity.session_owner(), max_bytes)
            .await
    }

    pub(super) async fn response_for_owner(
        self,
        state: &ServerState,
        session_id: &str,
        owner: Option<&str>,
        max_bytes: Option<usize>,
    ) -> Response {
        if !self.is_cursor_error() {
            return self.into_response();
        }
        match session_projection::read_snapshot(state, session_id, owner).await {
            Ok(snapshot) => self.response_with_snapshot(snapshot, max_bytes),
            Err(error @ session_projection::SessionSnapshotError::NotFound) => {
                error.into_response()
            }
            Err(session_projection::SessionSnapshotError::Storage) => self.into_response(),
        }
    }

    fn response_with_snapshot(
        self,
        snapshot: SessionSnapshotResponse,
        max_bytes: Option<usize>,
    ) -> Response {
        if !self.is_cursor_error()
            || matches!(snapshot.state.as_str(), "RecoveryError" | "Recovering")
        {
            return self.into_response();
        }
        let (status, error) = self.into_problem();
        // 快照和续订位置必须来自同一投影。事件头可能包含尚未投影的事实。
        let problem = CursorProblem {
            error: &error,
            cursor: format!("{}:{}", snapshot.session_id, snapshot.last_sequence),
            snapshot,
        };
        if let Ok(body) = serde_json::to_vec(&problem)
            && max_bytes.is_none_or(|limit| body.len() <= limit)
        {
            return (
                status,
                [
                    (header::CONTENT_TYPE, "application/json"),
                    (header::CACHE_CONTROL, "no-store"),
                ],
                body,
            )
                .into_response();
        }
        // 控制回执有大小上限。保留原错误，供客户端另行读取快照。
        (status, Json(error)).into_response()
    }
}

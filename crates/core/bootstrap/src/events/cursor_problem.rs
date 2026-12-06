//! 游标错误的响应边界。

use super::EventReadError;
use crate::ServerState;
use axum::{
    http::HeaderMap,
    response::{IntoResponse, Response},
};

impl EventReadError {
    pub(super) fn is_cursor_error(&self) -> bool {
        matches!(self, Self::InvalidCursor(_) | Self::MissingCursor)
    }

    pub(super) async fn response_for_headers(
        self,
        _state: &ServerState,
        _session_id: &str,
        _headers: &HeaderMap,
        _max_bytes: Option<usize>,
    ) -> Response {
        self.into_response()
    }

    pub(super) async fn response_for_owner(
        self,
        _state: &ServerState,
        _session_id: &str,
        _owner: Option<&str>,
        _max_bytes: Option<usize>,
    ) -> Response {
        self.into_response()
    }
}

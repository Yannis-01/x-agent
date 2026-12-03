//! `POST /api/v2/session/{session_id}/abort` 的 HTTP 边界。

use super::*;
use crate::session_controller::{SessionController, require_write_identity};
use axum::response::Response;

pub(crate) const PATH: &str = "/api/v2/session/{session_id}/abort";

pub(crate) async fn abort_active_run(
    State(state): State<ServerState>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    tracing::info!(
        target: "codeagent_observability",
        session_id = %session_id,
        "abort request received"
    );
    let request_identity = match require_write_identity(&state, &headers) {
        Ok(identity) => identity,
        Err(response) => {
            tracing::info!(
                target: "codeagent_observability",
                session_id = %session_id,
                "abort request identity rejected"
            );
            return *response;
        }
    };
    match SessionController::new(&state)
        .abort_active_run(&request_identity, &session_id)
        .await
    {
        Ok(accepted) => {
            tracing::info!(
                target: "codeagent_observability",
                session_id = %session_id,
                accepted,
                "abort request completed"
            );
            (StatusCode::OK, Json(accepted)).into_response()
        }
        Err(response) => {
            tracing::info!(
                target: "codeagent_observability",
                session_id = %session_id,
                "abort request controller rejected"
            );
            *response
        }
    }
}

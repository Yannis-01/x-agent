//! `POST /api/v2/session/{session_id}/prompt_async` 的 HTTP 边界。

use super::*;
use crate::{
    session_controller::{SessionController, require_write_identity},
    write_json::WriteJson,
};
use axum::{extract::Query, response::Response};
use core_wire::requests::prompt::{PromptAsyncRequest, SessionPromptAsyncQuery};

pub(crate) const PATH: &str = "/api/v2/session/{session_id}/prompt_async";

pub(crate) async fn submit(
    State(state): State<ServerState>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    Query(request_query): Query<SessionPromptAsyncQuery>,
    WriteJson(prompt_request): WriteJson<PromptAsyncRequest>,
) -> Response {
    let request_identity = match require_write_identity(&state, &headers) {
        Ok(identity) => identity,
        Err(response) => return *response,
    };
    match SessionController::new(&state)
        .submit_prompt(
            &request_identity,
            &session_id,
            request_query,
            prompt_request,
        )
        .await
    {
        Ok(receipt) => (StatusCode::ACCEPTED, Json(receipt)).into_response(),
        Err(response) => *response,
    }
}

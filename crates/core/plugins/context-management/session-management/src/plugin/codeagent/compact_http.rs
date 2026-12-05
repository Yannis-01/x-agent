//! compact 自己的 HTTP 入口：`POST /api/v1|v2/session/{session_id}/summarize`。

use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_plugin_http::{Json, Method, Path};
use axum::response::IntoResponse;
use context_management_contracts::CancellationToken;
use context_management_contracts::session::MessageId;
use context_management_contracts::session_management::compact::{
    CompactApi, CompactDirection, CompactError, CompactRequest, CompactTrigger,
};
use context_management_contracts::session_management::service::compact::CompactService;
use core_contracts::{ModelRef, SessionId};
use core_wire::ErrorResponse;
use core_wire::requests::session::{SessionSummarizeBody, SessionSummarizeRequestDirection};
use core_wire::responses::session::{
    SessionSummarizeResponse, SessionSummarizeResponseDirection, SessionSummarizeResponseResult,
    SessionSummarizeResponseTrigger,
};

const SUMMARIZE_V1_PATH: &str = "/api/v1/session/{session_id}/summarize";
const SUMMARIZE_V2_PATH: &str = "/api/v2/session/{session_id}/summarize";
const SUMMARY_TIMEOUT: Duration = Duration::from_secs(300);

pub(super) fn register(
    ctx: &cordis_plugin_sdk::PluginRunContext,
    http: &agent_plugin_http::HttpRegistrar,
    compact: Arc<CompactService>,
) -> io::Result<()> {
    http.register(ctx, Method::POST, SUMMARIZE_V1_PATH, {
        let compact = compact.clone();
        move |Path(session_id): Path<String>, Json(body): Json<SessionSummarizeBody>| {
            let compact = compact.clone();
            async move {
                summarize(compact, session_id, body)
                    .await
                    .map(|_| Json(true))
                    .map_err(error_response)
            }
        }
    })?;
    http.register(ctx, Method::POST, SUMMARIZE_V2_PATH, {
        move |Path(session_id): Path<String>, Json(body): Json<SessionSummarizeBody>| {
            let compact = compact.clone();
            async move {
                summarize(compact, session_id, body)
                    .await
                    .map(Json)
                    .map_err(error_response)
            }
        }
    })?;
    Ok(())
}

async fn summarize(
    compact: Arc<CompactService>,
    session_id: String,
    body: SessionSummarizeBody,
) -> Result<SessionSummarizeResponse, Box<ErrorResponse>> {
    let trigger = if body.auto == Some(true) {
        CompactTrigger::Auto
    } else {
        CompactTrigger::Manual
    };
    let direction = body.direction.map(direction_from_request);
    let request = CompactRequest {
        trigger,
        custom_instructions: body.custom_instructions,
        message_id: body.message_id.map(MessageId),
        direction,
        model: ModelRef {
            provider_id: body.provider_id,
            model_id: body.model_id,
        },
        deadline: Instant::now() + SUMMARY_TIMEOUT,
        cancellation: CancellationToken::new(),
    };
    let session_id = SessionId::from(session_id);
    let summary = compact
        .api
        .generate_summary(&session_id, request)
        .await
        .map_err(compact_error)?;
    Ok(SessionSummarizeResponse {
        result: SessionSummarizeResponseResult::Ok,
        reason: None,
        summary_text: Some(Some(summary)),
        pre_tokens: None,
        post_tokens: None,
        auto_compact_threshold: None,
        trigger: Some(Some(response_trigger(trigger))),
        messages_summarized: None,
        user_context: None,
        direction: direction.map(|value| Some(response_direction(value))),
        compression_count: None,
    })
}

fn direction_from_request(value: SessionSummarizeRequestDirection) -> CompactDirection {
    match value {
        SessionSummarizeRequestDirection::UpTo => CompactDirection::UpTo,
        SessionSummarizeRequestDirection::From => CompactDirection::From,
    }
}

fn response_trigger(value: CompactTrigger) -> SessionSummarizeResponseTrigger {
    match value {
        CompactTrigger::Auto => SessionSummarizeResponseTrigger::Auto,
        CompactTrigger::Manual | CompactTrigger::Reactive => {
            SessionSummarizeResponseTrigger::Manual
        }
    }
}

fn response_direction(value: CompactDirection) -> SessionSummarizeResponseDirection {
    match value {
        CompactDirection::UpTo => SessionSummarizeResponseDirection::UpTo,
        CompactDirection::From => SessionSummarizeResponseDirection::From,
    }
}

fn problem(code: &str, detail: &str, retryable: bool) -> ErrorResponse {
    ErrorResponse::new(code, detail, retryable)
}

fn error_response(error: Box<ErrorResponse>) -> axum::response::Response {
    let status = axum::http::StatusCode::from_u16(error.status)
        .expect("ErrorResponse carries a valid HTTP status");
    (status, Json(error)).into_response()
}

fn compact_error(error: CompactError) -> Box<ErrorResponse> {
    let (code, detail, retryable, status): (&str, String, bool, u16) = match error {
        CompactError::NotEnoughMessages => (
            "validation",
            "not enough messages to compact".to_owned(),
            false,
            400,
        ),
        CompactError::PromptTooLong => (
            "validation",
            "conversation is too large to summarize".to_owned(),
            false,
            413,
        ),
        CompactError::Aborted => (
            "conflict",
            "compaction was cancelled".to_owned(),
            false,
            409,
        ),
        CompactError::DeadlineExceeded => ("timeout", "compaction timed out".to_owned(), true, 504),
        CompactError::RevisionConflict => (
            "conflict",
            "session changed while compacting".to_owned(),
            true,
            409,
        ),
        CompactError::ValidationFailed(detail) => ("validation", detail, false, 400),
        CompactError::Engine(detail) if detail.contains("SessionNotFound") => {
            ("not_found", "session not found".to_owned(), false, 404)
        }
        CompactError::Engine(detail) => (
            "internal",
            format!("compaction failed: {detail}"),
            false,
            500,
        ),
        CompactError::EngineAlreadyRegistered => {
            ("internal", "compaction engine unavailable".to_owned(), false, 500)
        }
    };
    Box::new(problem(code, &detail, retryable).with_status(status))
}

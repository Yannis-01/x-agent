//! `POST /api/v1|v2/session/{session_id}/summarize`：生成一次压缩摘要。
//!
//! HTTP 路径是同步摘要入口：请求体带 provider/model，会话不存在时
//! 由 compact 上报；v1 返回 Boolean，v2 返回摘要文本与触发信息。

use super::{ApiResult, SUMMARIZE_V1_PATH, SUMMARIZE_V2_PATH, error_response, problem};
use agent_plugin_http::{Json, Method, Path};
use context_management_contracts::CancellationToken;
use context_management_contracts::session::MessageId;
use context_management_contracts::session_management::compact::{
    CompactDirection, CompactError, CompactRequest, CompactTrigger,
};
use context_management_contracts::session_management::service::compact::CompactService;
use cordis_plugin_sdk::ServiceRef;
use core_contracts::ModelRef;
use core_contracts::SessionId;
use core_wire::ErrorResponse;
use core_wire::requests::session::{SessionSummarizeBody, SessionSummarizeRequestDirection};
use core_wire::responses::session::{
    SessionSummarizeResponse, SessionSummarizeResponseDirection, SessionSummarizeResponseResult,
    SessionSummarizeResponseTrigger,
};
use std::time::{Duration, Instant};

const SUMMARY_TIMEOUT: Duration = Duration::from_secs(300);

/// 把 v1/v2 summarize 路由挂到当前 HTTP 代次。
pub fn register(
    ctx: &cordis_plugin_sdk::PluginRunContext,
    http: &agent_plugin_http::HttpRegistrar,
    compact: ServiceRef<CompactService>,
) -> std::io::Result<()> {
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
        let compact = compact;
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

/// 调用 compact 生成摘要，并把内部错误映射为 HTTP 语义。
async fn summarize(
    compact: ServiceRef<CompactService>,
    session_id: String,
    body: SessionSummarizeBody,
) -> ApiResult<SessionSummarizeResponse> {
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
        .call_async(
            |service, _| async move { service.api.generate_summary(&session_id, request).await },
        )
        .await
        .map_err(|_| Box::new(problem("unavailable", "compact service unavailable", true)))?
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

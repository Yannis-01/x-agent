//! compact 自己的 HTTP 入口：`POST /api/v1|v2/session/{session_id}/summarize`。

use context_management_contracts::session::MessageExt;
use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_plugin_http::{Json, Method, Path};
use axum::response::IntoResponse;
use context_management_contracts::CancellationToken;
use context_management_contracts::session::MessageId;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session_management::compact::{
    CompactDirection, CompactRequest, CompactTrigger, CompactionFailure,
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
const LOG_TARGET: &str = "codeagent_compact_http";

pub(super) fn register(
    ctx: &cordis_plugin_sdk::PluginRunContext,
    http: &agent_plugin_http::HttpRegistrar,
    compact: Arc<CompactService>,
    sessions: cordis_plugin_sdk::ServiceRef<SessionService>,
) -> io::Result<()> {
    http.register(ctx, Method::POST, SUMMARIZE_V1_PATH, {
        let compact = compact.clone();
        let sessions = sessions.clone();
        move |Path(session_id): Path<String>, Json(body): Json<SessionSummarizeBody>| {
            let compact = compact.clone();
            let sessions = sessions.clone();
            async move {
                // 会话不存在时先失败：v1 只受理，此前对任意合法形状的 ID 都当场回 200 `true`，
                // 失败只留在日志里，客户端无法得知这个会话根本不存在。
                let session_id = ensure_session(&sessions, session_id)
                    .await
                    .map_err(error_response)?;
                // v1 只受理：压缩在后台跑，结果与失败都经 SSE（session.next.compaction.*）推送，
                // 请求当场返回 true，不阻塞等模型。
                let request = summarize_request(body);
                tokio::spawn(async move {
                    if let Err(failure) = compact.api.request_compaction(&session_id, request).await
                    {
                        tracing::warn!(
                            target: LOG_TARGET,
                            error = ?failure,
                            "summarize_v1_failed"
                        );
                    }
                });
                Ok::<_, axum::response::Response>(Json(true))
            }
        }
    })?;
    http.register(ctx, Method::POST, SUMMARIZE_V2_PATH, {
        let sessions = sessions;
        move |Path(session_id): Path<String>, Json(body): Json<SessionSummarizeBody>| {
            let compact = compact.clone();
            let sessions = sessions.clone();
            async move {
                summarize(compact, sessions, session_id, body)
                    .await
                    .map(Json)
                    .map_err(error_response)
            }
        }
    })?;
    Ok(())
}

/// 会话存在性：压缩入口不为不存在的会话受理请求。
///
/// 判定失败（转录后端故障）按内部错误返回，不当作「会话不存在」。
async fn ensure_session(
    sessions: &cordis_plugin_sdk::ServiceRef<SessionService>,
    session_id: String,
) -> Result<SessionId, Box<ErrorResponse>> {
    let id = SessionId::from(session_id);
    let sid = id.clone();
    let exists = sessions
        .call_async(move |service, _| async move { service.api.session_exists(&sid).await })
        .await
        .map_err(|error| {
            Box::new(problem(
                "internal",
                &format!("session read failed: {error}"),
                false,
            ))
        })?
        .map_err(|error| {
            Box::new(problem(
                "internal",
                &format!("session read failed: {error:?}"),
                false,
            ))
        })?;
    if !exists {
        return Err(Box::new(
            problem("not_found", "session not found", false).with_status(404u16),
        ));
    }
    Ok(id)
}

async fn summarize(
    compact: Arc<CompactService>,
    sessions: cordis_plugin_sdk::ServiceRef<SessionService>,
    session_id: String,
    body: SessionSummarizeBody,
) -> Result<SessionSummarizeResponse, Box<ErrorResponse>> {
    let request = summarize_request(body);
    let trigger = request.trigger;
    let direction = request.direction;
    let session_id = SessionId::from(session_id);
    let committed = compact
        .api
        .request_compaction(&session_id, request)
        .await
        .map_err(compaction_failure)?;
    let summary_id = format!("compact-summary-{}", committed.operation_id);
    let sid = session_id.clone();
    let view = sessions
        .call(move |service, _| service.api.get_session_messages(&sid, None))
        .map_err(|error| {
            Box::new(problem(
                "internal",
                &format!("session read failed: {error}"),
                false,
            ))
        })?
        .map_err(|error| {
            Box::new(problem(
                "internal",
                &format!("session read failed: {error:?}"),
                false,
            ))
        })?;
    let summary = view
        .messages
        .into_iter()
        .find(|message| message.head().id.0 == summary_id)
        .and_then(|message| {
            message.conversation().and_then(|body| {
                body.content.iter().find_map(|block| match block {
                    context_management_contracts::session::MessageBlock::Text { text } => {
                        Some(text.clone())
                    }
                    _ => None,
                })
            })
        })
        .map(|text| {
            text.strip_prefix("Compact summary\n")
                .unwrap_or(text.as_str())
                .to_owned()
        })
        .ok_or_else(|| {
            Box::new(problem(
                "internal",
                "compaction summary was not persisted",
                false,
            ))
        })?;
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

/// 由请求体构造压缩请求；v1/v2 共用同一份参数解释。
fn summarize_request(body: SessionSummarizeBody) -> CompactRequest {
    let trigger = if body.auto == Some(true) {
        CompactTrigger::Auto
    } else {
        CompactTrigger::Manual
    };
    let direction = body.direction.map(direction_from_request);
    CompactRequest {
        operation_id: uuid::Uuid::new_v4().to_string(),
        trigger,
        custom_instructions: body.custom_instructions,
        message_id: body.message_id.map(MessageId),
        direction,
        model: ModelRef {
            provider_id: Some(body.provider_id),
            model_id: body.model_id,
        },
        deadline: Instant::now() + SUMMARY_TIMEOUT,
        cancellation: CancellationToken::new(),
    }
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

fn compaction_failure(failure: CompactionFailure) -> Box<ErrorResponse> {
    match failure {
        CompactionFailure::Aborted { .. } => {
            Box::new(problem("conflict", "compaction was cancelled", false).with_status(409u16))
        }
        // 分类走类型化标识，不再对 `Debug` 全文做子串匹配。
        CompactionFailure::Failed {
            kind: "session_not_found",
            ..
        } => {
            Box::new(problem("not_found", "session not found", false).with_status(404u16))
        }
        CompactionFailure::Failed {
            kind: "not_enough_messages" | "validation_failed",
            error,
            ..
        } => {
            Box::new(problem("validation", &error, false).with_status(400u16))
        }
        CompactionFailure::Failed {
            kind: "revision_conflict",
            ..
        } => Box::new(
            problem("conflict", "session changed while compacting", true).with_status(409u16),
        ),
        CompactionFailure::Failed { error, .. } => Box::new(
            problem("internal", &format!("compaction failed: {error}"), false).with_status(500u16),
        ),
    }
}

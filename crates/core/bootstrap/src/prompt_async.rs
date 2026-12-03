//! `promptAsync` 的 HTTP 边界：校验会话可见性与输入，构造确定性 Agent 配置，
//! 交给 V2 Runtime 受理一轮普通对话，并立即返回 202 回执。

use super::*;
use crate::{RequestIdentity, device_credentials::TokenScope, write_json::WriteJson};
use agent_runtime_contracts::execution_and_scheduling::{
    AgentError, AgentId, AgentOptions, Prompt, RunAgentReceipt, RunAgentRequest, RunDisposition,
};
use axum::response::Response;
use core_contracts::SessionId;
use core_wire::{PromptAsyncReceipt, PromptAsyncRequest};

/// 路径大小写按用户指定保留，作为稳定的公开协议表面。
pub(crate) const PATH: &str = "/api/v1/sessions/{session_id}/promptAsync";

pub(crate) async fn submit(
    State(state): State<ServerState>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    WriteJson(input): WriteJson<PromptAsyncRequest>,
) -> Response {
    let Some(identity) = state.identify(&headers, TokenScope::Write) else {
        return problem(
            StatusCode::UNAUTHORIZED,
            "permission_denied",
            "Bearer token required",
            false,
            None,
        );
    };
    let request_id = input.request_id.clone();
    if session_id.is_empty() || session_id.trim() != session_id {
        return validation_response("invalid session id", request_id.as_deref());
    }
    if input.prompt.trim().is_empty() {
        return validation_response("prompt must not be empty", request_id.as_deref());
    }
    match check_session(&state, &identity, &session_id).await {
        SessionAccess::Visible => {}
        SessionAccess::NotFound => return not_found(request_id.as_deref()),
        SessionAccess::RecoveryRequired => {
            return problem(
                StatusCode::CONFLICT,
                "session_recovery_required",
                "Session requires operator recovery",
                false,
                request_id.as_deref(),
            );
        }
        SessionAccess::Unavailable => return unavailable(request_id.as_deref()),
    }
    // 复用同一会话实例时配置必须一致。这里只给确定性默认值，不覆盖模型与工具策略。
    let options = AgentOptions::new(AgentId::new(session_id.clone()), "assistant");
    let request = RunAgentRequest::new(
        SessionId::from(session_id.clone()),
        Prompt::text(input.prompt),
        options,
    );
    match state.agent_runtime.run_agent(request).await {
        Ok(receipt) => {
            (StatusCode::ACCEPTED, Json(receipt_for(session_id, receipt))).into_response()
        }
        Err(error) => agent_error_response(error, request_id),
    }
}

/// 会话可见性判定：读取投影或以本机内存协调器兜底，不向调用方泄露内部原因。
enum SessionAccess {
    Visible,
    NotFound,
    RecoveryRequired,
    Unavailable,
}

async fn check_session(
    state: &ServerState,
    identity: &RequestIdentity,
    session_id: &str,
) -> SessionAccess {
    let Some(reader) = state.session_projection_reader() else {
        // 无投影存储的独立入口只接受本机启动器，设备请求看不到任何会话。
        if !matches!(identity, RequestIdentity::Launcher) {
            return SessionAccess::NotFound;
        }
        return match state.lock_app() {
            Ok(app) => app
                .session(&SessionId::from(session_id))
                .map_or(SessionAccess::NotFound, |_| SessionAccess::Visible),
            Err(_) => SessionAccess::Unavailable,
        };
    };
    let subject = identity.session_owner().map(str::to_owned);
    let id = session_id.to_owned();
    let read = tokio::task::spawn_blocking(move || {
        reader.read_session_projection(&id, subject.as_deref(), SNAPSHOT_SCHEMA_VERSION)
    })
    .await;
    let projection = match read {
        Ok(Ok(Some(projection))) => projection,
        Ok(Ok(None)) => return SessionAccess::NotFound,
        Ok(Err(_)) | Err(_) => return SessionAccess::Unavailable,
    };
    // 读取器在权威存储内检查授权，响应再次核对返回值和请求的范围。
    if projection.session_id != session_id
        || identity
            .session_owner()
            .is_some_and(|owner| owner != projection.owner_id)
    {
        return SessionAccess::NotFound;
    }
    if matches!(projection.state.as_str(), "RecoveryError" | "Recovering") {
        SessionAccess::RecoveryRequired
    } else {
        SessionAccess::Visible
    }
}

fn receipt_for(session_id: String, receipt: RunAgentReceipt) -> PromptAsyncReceipt {
    let (state, run_id, queue_position) = match receipt.disposition {
        RunDisposition::Started { run_id } => {
            ("started".to_owned(), Some(run_id.to_string()), None)
        }
        RunDisposition::Queued { position } => ("queued".to_owned(), None, Some(position)),
    };
    PromptAsyncReceipt {
        session_id,
        submission_id: receipt.submission_id.to_string(),
        instance_id: receipt.instance_id.to_string(),
        state,
        run_id,
        queue_position,
    }
}

/// 受理错误统一映射到稳定错误码，交由客户端按状态与 code 分流。
fn agent_error_response(error: AgentError, request_id: Option<String>) -> Response {
    let (status, code, detail, retryable) = match error {
        AgentError::InvalidInput => (
            StatusCode::BAD_REQUEST,
            "validation",
            "invalid prompt submission",
            false,
        ),
        AgentError::SessionNotFound | AgentError::NotFound => (
            StatusCode::NOT_FOUND,
            "not_found",
            "session not found",
            false,
        ),
        AgentError::Closing
        | AgentError::ClosingDuringCreation
        | AgentError::Disposed
        | AgentError::AgentOptionsConflict
        | AgentError::StaleInstance
        | AgentError::CancelledBeforeStart => (
            StatusCode::CONFLICT,
            "conflict",
            "agent instance is not accepting this input",
            false,
        ),
        AgentError::QueueFull => (
            StatusCode::TOO_MANY_REQUESTS,
            "queue_full",
            "session queue is full",
            true,
        ),
        AgentError::InstanceLimit => (
            StatusCode::TOO_MANY_REQUESTS,
            "resource_exhausted",
            "agent instance limit reached",
            true,
        ),
        AgentError::CreationTimeout | AgentError::CreationInterrupted => (
            StatusCode::GATEWAY_TIMEOUT,
            "timeout",
            "session preparation timed out",
            true,
        ),
        AgentError::RuntimeClosed
        | AgentError::WorkerFaulted
        | AgentError::InstanceFaulted
        | AgentError::CleanupTimeout
        | AgentError::SessionUnavailable
        | AgentError::SessionLoadFailed
        | AgentError::SessionCreateFailed
        | AgentError::LoopCreateFailed
        | AgentError::StaleReport
        | AgentError::ReportExpired
        | AgentError::UnknownId
        | AgentError::ConfigError => (
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "agent runtime is unavailable",
            false,
        ),
    };
    problem(status, code, detail, retryable, request_id.as_deref())
}

fn not_found(request_id: Option<&str>) -> Response {
    problem(
        StatusCode::NOT_FOUND,
        "not_found",
        "session not found",
        false,
        request_id,
    )
}

fn unavailable(request_id: Option<&str>) -> Response {
    problem(
        StatusCode::SERVICE_UNAVAILABLE,
        "unavailable",
        "session projection is unavailable",
        false,
        request_id,
    )
}

fn problem(
    status: StatusCode,
    code: &str,
    detail: &str,
    retryable: bool,
    request_id: Option<&str>,
) -> Response {
    let mut error = ErrorResponse::new(code, detail, retryable).with_status(status);
    if let Some(request_id) = request_id {
        error = error.with_request_id(request_id);
    }
    (status, Json(error)).into_response()
}

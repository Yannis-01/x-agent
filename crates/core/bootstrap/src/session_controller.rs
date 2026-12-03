//! V2 会话协议与 Runtime 之间的应用层：维护会话可见性、输入映射和错误码。

use crate::{
    ErrorResponse, RequestIdentity, ServerState, device_credentials::TokenScope,
    persistence::SNAPSHOT_SCHEMA_VERSION,
};
use axum::{
    Json,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use agent_runtime_contracts::execution_and_scheduling::{
    AbortDisposition, AgentError, AgentId, AgentOptions, Prompt, PromptPart, RunAgentReceipt,
    RunAgentRequest, RunDisposition,
};
use core_contracts::SessionId;
use core_wire::{
    requests::prompt::{PromptAsyncRequest, PromptAsyncRequestPartsItem, SessionPromptAsyncQuery},
    responses::prompt::{AcceptedPromptResponse, AcceptedPromptResponseStatus},
};

pub(crate) type ControllerResult<T> = Result<T, Box<Response>>;

/// v2 输入片段无法构成一次模型输入时的错误分类。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PromptInputError {
    EmptyParts,
    EmptyText,
}

/// 会话协议层。只持有服务状态引用，按请求构造；Runtime 保持协议无关。
pub(crate) struct SessionController<'a> {
    server_state: &'a ServerState,
}

impl<'a> SessionController<'a> {
    pub(crate) fn new(server_state: &'a ServerState) -> Self {
        Self { server_state }
    }

    /// 校验会话可见性、输入与实例配置，把 v2 parts 交给 Runtime 受理。
    pub(crate) async fn submit_prompt(
        &self,
        request_identity: &RequestIdentity,
        session_id: &str,
        request_query: SessionPromptAsyncQuery,
        prompt_request: PromptAsyncRequest,
    ) -> ControllerResult<AcceptedPromptResponse> {
        if session_id.is_empty() || session_id.trim() != session_id {
            return Err(problem(
                StatusCode::BAD_REQUEST,
                "validation",
                "invalid session id",
                false,
            ));
        }
        match check_session(self.server_state, request_identity, session_id).await {
            SessionAccess::Visible => {}
            SessionAccess::NotFound => return Err(not_found()),
            SessionAccess::RecoveryRequired => {
                return Err(problem(
                    StatusCode::CONFLICT,
                    "session_recovery_required",
                    "Session requires operator recovery",
                    false,
                ));
            }
            SessionAccess::Unavailable => return Err(unavailable()),
        }
        let prompt = prompt_from_parts(prompt_request.parts).map_err(prompt_input_problem)?;
        // 同一会话复用实例时配置必须一致；这里只给确定性默认值，不覆盖模型与工具策略。
        let options = AgentOptions::new(AgentId::new(session_id.to_owned()), "assistant");
        let request = RunAgentRequest::new(SessionId::from(session_id.to_owned()), prompt, options);
        let receipt = self
            .server_state
            .agent_runtime
            .run_agent(request)
            .await
            .map_err(agent_error_response)?;
        Ok(accepted_prompt_response(
            session_id,
            request_query.workspace.as_deref(),
            prompt_request.message_id.as_deref(),
            receipt,
        ))
    }

    /// 按会话停止当前活动 Run；排队输入不动，返回是否受理了中止请求。
    pub(crate) async fn abort_active_run(
        &self,
        request_identity: &RequestIdentity,
        session_id: &str,
    ) -> ControllerResult<bool> {
        tracing::info!(
            target: "codeagent_observability",
            session_id = %session_id,
            "abort controller started"
        );
        if session_id.is_empty() || session_id.trim() != session_id {
            tracing::info!(
                target: "codeagent_observability",
                session_id = %session_id,
                "abort controller rejected invalid session id"
            );
            return Err(problem(
                StatusCode::BAD_REQUEST,
                "validation",
                "invalid session id",
                false,
            ));
        }
        let session_access = check_session(self.server_state, request_identity, session_id).await;
        let session_access_label = match &session_access {
            SessionAccess::Visible => "visible",
            SessionAccess::NotFound => "not_found",
            SessionAccess::RecoveryRequired => "recovery_required",
            SessionAccess::Unavailable => "unavailable",
        };
        tracing::info!(
            target: "codeagent_observability",
            session_id = %session_id,
            access = session_access_label,
            "abort controller session access evaluated"
        );
        match session_access {
            SessionAccess::Visible => {}
            SessionAccess::NotFound => return Err(not_found()),
            SessionAccess::RecoveryRequired => {
                return Err(problem(
                    StatusCode::CONFLICT,
                    "session_recovery_required",
                    "Session requires operator recovery",
                    false,
                ));
            }
            SessionAccess::Unavailable => return Err(unavailable()),
        }
        let accepted = match self
            .server_state
            .agent_runtime
            .abort(&SessionId::from(session_id.to_owned()))
            .await
        {
            Ok(receipt) => {
                tracing::info!(
                    target: "codeagent_observability",
                    session_id = %session_id,
                    disposition = ?receipt.disposition,
                    run_id = ?receipt.run_id,
                    "abort controller runtime receipt"
                );
                matches!(
                    receipt.disposition,
                    AbortDisposition::Accepted | AbortDisposition::AlreadyInterrupting
                )
            }
            Err(AgentError::NotFound | AgentError::Disposed | AgentError::Closing) => {
                tracing::info!(
                    target: "codeagent_observability",
                    session_id = %session_id,
                    "abort controller runtime has no active run"
                );
                false
            }
            Err(error) => {
                tracing::info!(
                    target: "codeagent_observability",
                    session_id = %session_id,
                    error = ?error,
                    "abort controller runtime error"
                );
                return Err(agent_error_response(error));
            }
        };
        tracing::info!(
            target: "codeagent_observability",
            session_id = %session_id,
            accepted,
            "abort controller completed"
        );
        Ok(accepted)
    }
}

/// 写请求的统一鉴权入口，避免两个 v2 handler 重复状态码与错误码。
pub(crate) fn require_write_identity(
    server_state: &ServerState,
    headers: &HeaderMap,
) -> Result<RequestIdentity, Box<Response>> {
    server_state
        .identify(headers, TokenScope::Write)
        .ok_or_else(|| {
            problem(
                StatusCode::UNAUTHORIZED,
                "permission_denied",
                "Bearer token required",
                false,
            )
        })
}

/// 把 v2 parts 映射成 Runtime 的输入：文本用于本轮消息，其余片段原样透传。
pub(crate) fn prompt_from_parts(
    parts: Vec<PromptAsyncRequestPartsItem>,
) -> Result<Prompt, PromptInputError> {
    if parts.is_empty() {
        return Err(PromptInputError::EmptyParts);
    }
    let mut text_fragments = Vec::new();
    let mut prompt_parts = Vec::with_capacity(parts.len());
    for part in parts {
        match part {
            PromptAsyncRequestPartsItem::Text(part) => {
                if !part.text.trim().is_empty() {
                    text_fragments.push(part.text.clone());
                }
                prompt_parts.push(PromptPart::Text { text: part.text });
            }
            PromptAsyncRequestPartsItem::File(part) => prompt_parts.push(PromptPart::File {
                id: part.id,
                media_type: part.mime,
                filename: part.filename,
                url: part.url,
                source: part.source,
            }),
            PromptAsyncRequestPartsItem::Agent(part) => prompt_parts.push(PromptPart::Agent {
                name: part.name,
                prompt: part.prompt,
                extras: part.additional_properties,
            }),
            PromptAsyncRequestPartsItem::Subtask(part) => prompt_parts.push(PromptPart::Subtask {
                description: part.description,
                extras: part.additional_properties,
            }),
        }
    }
    if text_fragments.is_empty() {
        return Err(PromptInputError::EmptyText);
    }
    Ok(Prompt {
        text: text_fragments.join("\n"),
        attachments: Vec::new(),
        parts: prompt_parts,
    })
}

/// 把 Runtime 受理事实投影成 v2 回执；缺失字段按契约留空。
pub(crate) fn accepted_prompt_response(
    session_id: &str,
    workspace: Option<&str>,
    requested_message_id: Option<&str>,
    receipt: RunAgentReceipt,
) -> AcceptedPromptResponse {
    let submission_id = receipt.submission_id.to_string();
    let (status, prompt_id, message_id, command_uuid) = match receipt.disposition {
        RunDisposition::Started { run_id } => (
            AcceptedPromptResponseStatus::Started,
            run_id.to_string(),
            requested_message_id
                .map(str::to_owned)
                .unwrap_or_else(|| submission_id.clone()),
            None,
        ),
        RunDisposition::Queued { .. } => (
            AcceptedPromptResponseStatus::Queued,
            String::new(),
            String::new(),
            Some(submission_id),
        ),
    };
    AcceptedPromptResponse {
        session_id: session_id.to_owned(),
        prompt_id,
        message_id,
        status,
        workspace_id: workspace.unwrap_or("workspace-local").to_owned(),
        command_uuid,
    }
}

fn prompt_input_problem(error: PromptInputError) -> Box<Response> {
    let detail = match error {
        PromptInputError::EmptyParts => "prompt parts must not be empty",
        PromptInputError::EmptyText => "prompt text must not be empty",
    };
    problem(StatusCode::BAD_REQUEST, "validation", detail, false)
}

/// 会话可见性判定：读取投影或以本机内存协调器兜底，不向调用方泄露内部原因。
enum SessionAccess {
    Visible,
    NotFound,
    RecoveryRequired,
    Unavailable,
}

async fn check_session(
    server_state: &ServerState,
    request_identity: &RequestIdentity,
    session_id: &str,
) -> SessionAccess {
    let Some(reader) = server_state.session_projection_reader() else {
        // 无投影存储的独立入口只接受本机启动器，设备请求看不到任何会话。
        if !matches!(request_identity, RequestIdentity::Launcher) {
            return SessionAccess::NotFound;
        }
        return match server_state.lock_app() {
            Ok(app) => app
                .session(&SessionId::from(session_id))
                .map_or(SessionAccess::NotFound, |_| SessionAccess::Visible),
            Err(_) => SessionAccess::Unavailable,
        };
    };
    let subject = request_identity.session_owner().map(str::to_owned);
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
        || request_identity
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

/// 受理错误统一映射到稳定错误码，交由客户端按状态与 code 分流。
fn agent_error_response(error: AgentError) -> Box<Response> {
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
    problem(status, code, detail, retryable)
}

fn not_found() -> Box<Response> {
    problem(
        StatusCode::NOT_FOUND,
        "not_found",
        "session not found",
        false,
    )
}

fn unavailable() -> Box<Response> {
    problem(
        StatusCode::SERVICE_UNAVAILABLE,
        "unavailable",
        "session projection is unavailable",
        false,
    )
}

fn problem(status: StatusCode, code: &str, detail: &str, retryable: bool) -> Box<Response> {
    let error = ErrorResponse::new(code, detail, retryable).with_status(status);
    Box::new((status, Json(error)).into_response())
}

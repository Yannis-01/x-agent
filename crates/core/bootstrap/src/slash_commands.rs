//! 斜杠命令执行的 HTTP 边界。查询接口与 v2 会话命令入口已归
//! `codeagent-plugin-slash-command`；这里只保留 v1/v2 的 `execute`：
//!
//!   POST /api/v1/slash-command/execute  body { line, session_id?, idempotency_key? }
//!   POST /api/v2/slash-command/execute  同一处理器，供只使用 v2 前缀的客户端
//!
//! handler 只负责在线协议 DTO 与注册表 Service 之间转换；
//! 命令由各功能插件贡献。`Submit` 结果走常规的 Turn 接纳路径，
//! 因此 `/team:fix 42` 的行为与手动输入渲染后的提示词完全一致。
//!
//! 这条路径仍然留在组合根：`Submit` 分支先经过 `turns::execute_submit` 的
//! Turn 接纳协调（幂等回放、队列与模型裁决），该能力尚未发布为契约服务。
//! 注册表与技能、命令目录在请求时经 Cordis 上下文解析，不再由组合根缓存。

use crate::models::{ErrorResponse, ServerState, SubmitTurnRequest};
use agent_plugin_http::RequestDirectory;
use agent_runtime_contracts::execution_and_scheduling::{
    AgentError, AgentId, AgentOptions, Prompt, RunAgentRequest, RunDisposition,
};
use agent_runtime_contracts::services::AgentRuntimeService;
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use core_contracts::SessionId;
use extension_management_contracts::extensions::{
    SlashCommandExecuteBody, SlashCommandExecuteResponse,
};
use skill_command_contracts::{SlashCommandContext, SlashCommandError, SlashCommandResult};
use std::sync::Arc;

fn unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(ErrorResponse::new(
            "unavailable",
            "slash command registry is not mounted",
            false,
        )),
    )
        .into_response()
}

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(ErrorResponse::new(
            "permission_denied",
            "Bearer token required",
            false,
        )),
    )
        .into_response()
}

fn command_error(error: SlashCommandError) -> Response {
    let (status, code) = match &error {
        SlashCommandError::Unknown(_) => (StatusCode::NOT_FOUND, "not_found"),
        SlashCommandError::Conflict(_) => (StatusCode::CONFLICT, "conflict"),
        SlashCommandError::InvalidName(_) | SlashCommandError::InvalidArgument(_, _) => {
            (StatusCode::BAD_REQUEST, "validation")
        }
        // 调用方不能使用这个技能或命令：例如状态为 `off`，或者文件头关闭了这一方的调用。
        SlashCommandError::NotInvocable(_) => (StatusCode::FORBIDDEN, "command_not_invocable"),
        SlashCommandError::Failed(_, _) => (StatusCode::INTERNAL_SERVER_ERROR, "internal"),
    };
    (
        status,
        Json(ErrorResponse::new(code, error.to_string(), false).with_status(status.as_u16())),
    )
        .into_response()
}

/// 请求时从运行内核解析当前代次的服务；组合根不缓存业务句柄。
fn service<S: cordis_rs::Service>(state: &ServerState) -> Option<Arc<S>> {
    let context = state.lifecycle_context()?;
    let reference = context.get::<S>().ok()?;
    Some(reference.trace(context).original().clone())
}

pub(crate) async fn execute_command(
    State(state): State<ServerState>,
    headers: HeaderMap,
    request_dir: RequestDirectory,
    Json(request): Json<SlashCommandExecuteBody>,
) -> Response {
    let Some(registry) = service::<skill_command_contracts::SlashCommandRegistryService>(&state)
    else {
        return unavailable();
    };
    let Some(identity) = state.identify(&headers, crate::device_credentials::TokenScope::Write)
    else {
        return unauthorized();
    };
    let session_id = request.session_id.clone();
    let result = match registry
        .dispatch_line(
            &request.line,
            &SlashCommandContext {
                session_id: session_id.as_deref(),
                directory: Some(request_dir.as_path()),
                cancellation: core_contracts::CancellationToken::default(),
            },
        )
        .await
    {
        Ok(result) => result,
        Err(error) => return command_error(error),
    };
    match result {
        SlashCommandResult::Text(content) => Json(SlashCommandExecuteResponse {
            kind: "text".into(),
            content,
            turn_id: None,
        })
        .into_response(),
        SlashCommandResult::Submit(content) => {
            // 通过常规的接纳路径提交。缺少会话属于用法错误，
            // 因为提示词资产必须在会话内运行。
            let Some(session_id) = session_id else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(ErrorResponse::new(
                        "validation",
                        "session_id is required to submit a slash command",
                        false,
                    )),
                )
                    .into_response();
            };
            // 幂等键优先取调用方提供的值：响应丢失后用同一个键重试，接纳层会
            // 识别为首次提交，不会重复提交 Turn。只有调用方没有提供时才生成。
            let (request_id, idempotency_key) =
                match submission_ids(request.idempotency_key.clone()) {
                    Ok(ids) => ids,
                    Err(()) => {
                        return (
                            StatusCode::SERVICE_UNAVAILABLE,
                            Json(ErrorResponse::new(
                                "unavailable",
                                "cannot allocate request id",
                                true,
                            )),
                        )
                            .into_response();
                    }
                };
            let (parts, body) = crate::turns::execute_submit(
                &state,
                &identity,
                session_id.clone(),
                SubmitTurnRequest {
                    request_id,
                    idempotency_key,
                    input: content.clone(),
                    branch_id: None,
                    model: None,
                    client_capabilities: Vec::new(),
                },
            )
            .into_parts();
            // 接纳路径只认识它自己记录的会话。客户端通过 `POST /api/v1/session`
            // 创建的会话不在其中，它会回答“资源不存在”。这类会话由对话运行时
            // 持有，所以改为提交给对话运行时，与 `prompt_async` 是同一条通道。
            // 这条通道不识别幂等键，用同一个键重试会再提交一次。
            if parts.status == StatusCode::NOT_FOUND {
                let runtime =
                    submit_to_runtime(&state, &session_id, Prompt::text(content.clone()), None)
                        .await;
                return match runtime {
                    Ok(prompt_id) => {
                        submitted(content, (!prompt_id.is_empty()).then_some(prompt_id))
                    }
                    // 对话运行时也加载不了这个会话，说明它确实不存在：把接纳
                    // 路径的回答原样返回。
                    Err(AgentError::SessionLoadFailed) => Response::from_parts(parts, body),
                    Err(error) => runtime_error(error),
                };
            }
            submit_result(Response::from_parts(parts, body), content).await
        }
    }
}

/// 把一次 Turn 接纳的结果整理成斜杠命令的响应。
///
/// 接纳成功时统一返回 200：OpenAPI 契约为这个端点只声明了一个成功状态，
/// 而 `text` 与 `submit` 两种结果共用同一个响应 DTO。Turn 的接纳是异步的，
/// 调用方通过响应里的 `turn_id` 跟进后续结果。错误原样透传。
async fn submit_result(admission: Response, content: String) -> Response {
    let (parts, body) = admission.into_parts();
    if !parts.status.is_success() {
        return Response::from_parts(parts, body);
    }
    let turn_id = serde_json::from_slice::<serde_json::Value>(
        &axum::body::to_bytes(body, 64 * 1024)
            .await
            .unwrap_or_default(),
    )
    .ok()
    .and_then(|value| {
        value
            .get("turn_id")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    });
    submitted(content, turn_id)
}

/// 正文已提交时的响应：`type` 为 `submit`，`turn_id` 用于跟进结果。
fn submitted(content: String, turn_id: Option<String>) -> Response {
    (
        StatusCode::OK,
        Json(SlashCommandExecuteResponse {
            kind: "submit".into(),
            content,
            turn_id,
        }),
    )
        .into_response()
}

/// 调用方提供幂等键时，用它生成提交请求；没有提供时生成一个新的标识。
fn submission_ids(idempotency_key: Option<String>) -> Result<(String, String), ()> {
    match idempotency_key {
        Some(key) if !key.trim().is_empty() => Ok((key.clone(), key)),
        _ => {
            let id = request_id()?;
            Ok((id.clone(), id))
        }
    }
}

/// 随机请求标识，采用与服务端其余部分相同的十六进制形式。
fn request_id() -> Result<String, ()> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| ())?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// 把一条输入提交给该会话的对话运行时，也就是 `prompt_async` 使用的通道。
///
/// 这条通道不依赖任务接纳路径自己的会话记录，所以接纳路径不认识的会话
/// （例如客户端通过 `POST /api/v1/session` 创建的会话）也能在这里提交。会话
/// 本身必须已经存在：不存在时运行时回答 [`AgentError::SessionLoadFailed`]。
/// 这条通道不识别幂等键，所以同一条输入重试会提交两次。
async fn submit_to_runtime(
    state: &ServerState,
    session_id: &str,
    prompt: Prompt,
    agent: Option<String>,
) -> Result<String, AgentError> {
    let runtime = service::<AgentRuntimeService>(&state).ok_or(AgentError::RuntimeClosed)?;
    let mut options = AgentOptions::new(AgentId::new(session_id.to_owned()), "main");
    options.agent_type = agent
        .map(|agent| agent.trim().to_owned())
        .unwrap_or_default();
    let submission = RunAgentRequest::new(SessionId::from(session_id), prompt, options);
    let receipt = runtime.api.run_agent(submission).await?;
    Ok(match receipt.disposition {
        RunDisposition::Started { run_id } => run_id.to_string(),
        RunDisposition::Queued { .. } => String::new(),
    })
}

/// 对话运行时拒绝受理时的错误，状态码与 `prompt_async` 的约定一致。
fn runtime_error(error: AgentError) -> Response {
    use AgentError::*;
    let (status, code, detail) = match error {
        InvalidInput => (
            StatusCode::BAD_REQUEST,
            "validation",
            "invalid prompt submission",
        ),
        SessionNotFound | NotFound => (StatusCode::NOT_FOUND, "not_found", "session not found"),
        QueueFull => (
            StatusCode::TOO_MANY_REQUESTS,
            "queue_full",
            "session queue is full",
        ),
        InstanceLimit => (
            StatusCode::TOO_MANY_REQUESTS,
            "resource_exhausted",
            "agent instance limit reached",
        ),
        CreationTimeout | CreationInterrupted => (
            StatusCode::GATEWAY_TIMEOUT,
            "timeout",
            "session preparation timed out",
        ),
        _ => (
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "agent runtime is unavailable",
        ),
    };
    (
        status,
        Json(ErrorResponse::new(code, detail, false).with_status(status.as_u16())),
    )
        .into_response()
}

#[cfg(test)]
#[path = "../tests/unit/slash_commands/tests.rs"]
mod tests;

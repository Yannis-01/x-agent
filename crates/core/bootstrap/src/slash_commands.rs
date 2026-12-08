//! 斜杠命令注册表的 HTTP 边界，与 `core-openapi/src/v1/skill` 中的
//!
//!   GET  /api/v1/slash-command          列出所有已注册的 `/<name>`
//!   POST /api/v1/slash-command/execute  body { line, session_id?, idempotency_key? }
//!   POST /api/v2/session/{id}/command   body { command, arguments?, messageID?, parts? }
//!
//! handler 只负责在线协议 DTO 与注册表 Service 之间转换；
//! 命令由各功能插件贡献。`Submit` 结果走常规的 Turn 接纳路径，
//! 因此 `/team:fix 42` 的行为与手动输入渲染后的提示词完全一致。

use crate::models::{ErrorResponse, RequestIdentity, ServerState, SubmitTurnRequest};
use agent_plugin_http::RequestDirectory;
use agent_runtime_contracts::execution_and_scheduling::{
    AgentError, AgentId, AgentOptions, Prompt, PromptPart, RunAgentRequest, RunDisposition,
};
use axum::{
    Json,
    extract::{Path, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use core_contracts::{CancellationToken, SessionId};
use core_wire::requests::session::SessionCommandRequest;
use core_wire::responses::prompt::{AcceptedPromptResponse, AcceptedPromptResponseStatus};
use core_wire::responses::session::{
    SessionCommandResponse, SessionCommandResponseInfo, SessionCommandResponseInfoRole,
    SessionCommandResponseInfoTime, SessionCommandResponsePartsItem,
};
use extension_management_contracts::extensions::{
    SlashCommandExecuteBody, SlashCommandExecuteResponse, SlashCommandInfo,
};
use skill_command_contracts::{SlashCommandContext, SlashCommandError, SlashCommandResult};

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

/// 读端点接受 read 作用域的 token。
fn require_read(state: &ServerState, headers: &HeaderMap) -> Option<RequestIdentity> {
    state.identify(headers, crate::device_credentials::TokenScope::Read)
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

/// 一次调用的上下文。工作目录来自请求，项目级的技能和命令随它变化。
fn context<'a>(
    session_id: Option<&'a str>,
    directory: Option<&'a std::path::Path>,
) -> SlashCommandContext<'a> {
    SlashCommandContext {
        session_id,
        directory,
        cancellation: CancellationToken::default(),
    }
}

/// 这个名称是否对应一个用户不能调用的技能或命令。
fn refuses_user(state: &ServerState, name: &str, directory: &std::path::Path) -> bool {
    let skill = state
        .managed_skills
        .as_ref()
        .and_then(|skills| skills.get_at(name, Some(directory)).ok());
    if let Some(skill) = skill {
        return !skill.summary.invocable_by_user();
    }
    state
        .managed_commands
        .as_ref()
        .and_then(|commands| commands.get_at(name, Some(directory)).ok())
        .is_some_and(|command| !command.summary.invocable_by_user())
}

/// `403 command_not_invocable`：名称存在，但调用方不能使用它。
fn not_invocable(name: &str) -> Response {
    let status = StatusCode::FORBIDDEN;
    (
        status,
        Json(
            ErrorResponse::new(
                "command_not_invocable",
                format!("command /{name} is not available to the caller"),
                false,
            )
            .with_status(status.as_u16()),
        ),
    )
        .into_response()
}

pub(crate) async fn list_commands(
    State(state): State<ServerState>,
    headers: HeaderMap,
) -> Response {
    if require_read(&state, &headers).is_none() {
        return unauthorized();
    }
    let Some(registry) = state.managed_slash_commands.clone() else {
        return unavailable();
    };
    let commands: Vec<SlashCommandInfo> = registry
        .list()
        .into_iter()
        .map(|entry| SlashCommandInfo {
            name: entry.name,
            description: entry.description,
            aliases: entry.aliases,
        })
        .collect();
    Json(commands).into_response()
}

pub(crate) async fn execute_command(
    State(state): State<ServerState>,
    headers: HeaderMap,
    request_dir: RequestDirectory,
    Json(request): Json<SlashCommandExecuteBody>,
) -> Response {
    let Some(registry) = state.managed_slash_commands.clone() else {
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
            &context(session_id.as_deref(), Some(request_dir.as_path())),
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
                let runtime = submit_to_runtime(
                    &state,
                    &session_id,
                    Prompt::text(content.clone()),
                    None,
                    None,
                )
                .await;
                return match runtime {
                    Ok(receipt) => submitted(
                        content,
                        (!receipt.prompt_id.is_empty()).then_some(receipt.prompt_id),
                    ),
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

fn invalid(detail: &str) -> Response {
    let status = StatusCode::BAD_REQUEST;
    (
        status,
        Json(ErrorResponse::new("validation", detail, false).with_status(status.as_u16())),
    )
        .into_response()
}

/// `POST /api/v2/session/{session_id}/command`：客户端发送 `/名称 参数` 的入口。
///
/// 客户端（例如 TUI）把用户输入的 `/名称 参数` 拆成命令名和参数后发到这里，
/// 由服务端载入对应的技能或命令并执行：
///
/// - 结果是提示词正文时（技能和命令都是如此），把正文连同请求附带的文件
///   作为一条输入提交给该会话的对话运行时，返回与 `prompt_async` 相同的受理回执；
/// - 结果是直接展示的文本时，作为一条消息返回。
///
/// 这样模型不需要通过工具加载技能：用户输入 `/名称` 时，正文已经展开在输入里。
pub(crate) async fn session_command(
    State(state): State<ServerState>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    request_dir: RequestDirectory,
    body: Result<Json<SessionCommandRequest>, JsonRejection>,
) -> Response {
    let Ok(Json(request)) = body else {
        return invalid("invalid JSON request body");
    };
    if state
        .identify(&headers, crate::device_credentials::TokenScope::Write)
        .is_none()
    {
        return unauthorized();
    }
    let Some(registry) = state.managed_slash_commands.clone() else {
        return unavailable();
    };
    let session_id = session_id.trim();
    if session_id.is_empty() {
        return invalid("session id must not be empty");
    }
    let Some(command) = request
        .command
        .as_deref()
        .map(str::trim)
        .filter(|command| !command.is_empty())
    else {
        return invalid("command is required");
    };
    let line = match request
        .arguments
        .as_deref()
        .map(str::trim)
        .filter(|arguments| !arguments.is_empty())
    {
        Some(arguments) => format!("/{command} {arguments}"),
        None => format!("/{command}"),
    };
    let directory = request_dir.as_path();
    let result = match registry
        .dispatch_line(&line, &context(Some(session_id), Some(directory)))
        .await
    {
        Ok(result) => result,
        // 没有登记为斜杠命令的技能或命令，可能是因为它对用户关闭了调用：
        // 文件头的 `user-invocable: false`、`hide-from-slash-command-tool: true`，
        // 或者状态被改成了 `off` 之后注册表已经注销了它。设计要求这种情况回答
        // “调用方不可用”，而不是“命令不存在”。
        Err(SlashCommandError::Unknown(name)) if refuses_user(&state, &name, directory) => {
            return not_invocable(&name);
        }
        Err(error) => return command_error(error),
    };
    match result {
        SlashCommandResult::Text(content) => {
            text_message(session_id, request.message_id.as_deref(), content)
        }
        SlashCommandResult::Submit(content) => {
            // 正文是本轮的输入；请求附带的文件原样随输入一起提交。
            let mut parts = vec![PromptPart::Text {
                text: content.clone(),
            }];
            for part in request.parts.unwrap_or_default() {
                parts.push(PromptPart::File {
                    id: part.id,
                    media_type: part.mime,
                    filename: part.filename,
                    url: part.url,
                    source: part.source,
                });
            }
            let receipt = submit_to_runtime(
                &state,
                session_id,
                Prompt {
                    text: content,
                    parts,
                },
                request.agent,
                request.message_id.as_deref(),
            )
            .await;
            match receipt {
                Ok(RuntimeReceipt {
                    status,
                    prompt_id,
                    message_id,
                    command_uuid,
                }) => (
                    StatusCode::ACCEPTED,
                    Json(AcceptedPromptResponse {
                        session_id: session_id.to_owned(),
                        prompt_id,
                        message_id,
                        status,
                        workspace_id: "workspace-local".into(),
                        command_uuid,
                    }),
                )
                    .into_response(),
                Err(error) => runtime_error(error),
            }
        }
    }
}

/// 一条直接展示给用户的消息，形状按接口规范中的会话命令响应。
fn text_message(session_id: &str, message_id: Option<&str>, content: String) -> Response {
    let id = request_id().unwrap_or_else(|_| "message".to_owned());
    let created = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as f64)
        .unwrap_or_default();
    Json(SessionCommandResponse {
        info: SessionCommandResponseInfo {
            id: id.clone(),
            session_id: session_id.to_owned(),
            role: SessionCommandResponseInfoRole::Assistant,
            time: SessionCommandResponseInfoTime {
                created,
                completed: Some(created),
            },
            error: None,
            parent_id: None,
            model_id: None,
            provider_id: None,
            mode: None,
            agent: None,
            path: None,
            summary: None,
            cost: None,
            tokens: None,
            structured: None,
            variant: None,
            finish: None,
            background_query: None,
            additional_properties: Default::default(),
        },
        parts: vec![SessionCommandResponsePartsItem {
            id,
            session_id: Some(session_id.to_owned()),
            message_id: message_id.map(str::to_owned),
            field_type: "text".into(),
            additional_properties: std::iter::once((
                "text".to_owned(),
                serde_json::Value::String(content),
            ))
            .collect(),
        }],
    })
    .into_response()
}

/// 对话运行时对一条输入的受理结果，字段与 `prompt_async` 的回执对应。
struct RuntimeReceipt {
    status: AcceptedPromptResponseStatus,
    prompt_id: String,
    message_id: String,
    command_uuid: Option<String>,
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
    message_id: Option<&str>,
) -> Result<RuntimeReceipt, AgentError> {
    let runtime = state.agent_runtime().ok_or(AgentError::RuntimeClosed)?;
    let mut options = AgentOptions::new(AgentId::new(session_id.to_owned()), "main");
    options.agent_type = agent
        .map(|agent| agent.trim().to_owned())
        .unwrap_or_default();
    let submission = RunAgentRequest::new(SessionId::from(session_id), prompt, options);
    let receipt = runtime.api.run_agent(submission).await?;
    let submission_id = receipt.submission_id.to_string();
    Ok(match receipt.disposition {
        RunDisposition::Started { run_id } => RuntimeReceipt {
            status: AcceptedPromptResponseStatus::Started,
            prompt_id: run_id.to_string(),
            message_id: message_id.map(str::to_owned).unwrap_or(submission_id),
            command_uuid: None,
        },
        RunDisposition::Queued { .. } => RuntimeReceipt {
            status: AcceptedPromptResponseStatus::Queued,
            prompt_id: String::new(),
            message_id: String::new(),
            command_uuid: Some(submission_id),
        },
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

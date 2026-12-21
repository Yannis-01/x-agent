//! 斜杠命令注册表的 HTTP 边界：
//!
//!   GET  /api/v1/slash-command          列出所有已注册的 `/<name>`
//!   GET  /api/v2/slash-command          同上，供只使用 v2 前缀的客户端
//!   POST /api/v1/slash-command/execute  body { line, session_id?, idempotency_key? }
//!   POST /api/v2/slash-command/execute  同一处理器，供只使用 v2 前缀的客户端
//!   POST /api/v{1,2}/session/{id}/command   body { command, arguments?, messageID?, parts? }
//!
//! handler 只负责在线协议 DTO 与注册表 Service 之间转换；命令由各功能插件贡献。
//! `execute` 的 `Submit` 结果经 `UserTurnSubmissionService` 走常规的 Turn 接纳
//! 路径，因此 `/team:fix 42` 的行为与手动输入渲染后的提示词一致；接纳层不认识
//! 的会话再回退到 `AgentRuntimeService`，与 `prompt_async` 使用同一条通道。
//! 技能、命令目录与提交端口都在请求时经契约服务解析，不依赖它们的实现 crate。

use agent_plugin_http::{
    ApiError, ApiErrorCode, DeclaredRoute, HttpRegistrar, Json, Method, Path, RequestDirectory,
};
use agent_runtime_contracts::execution_and_scheduling::{
    AgentError, AgentId, AgentOptions, Prompt, PromptPart, RunAgentReceipt, RunAgentRequest,
    RunDisposition,
};
use agent_runtime_contracts::services::AgentRuntimeService;
use axum::{
    extract::Extension,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use cordis_plugin_sdk::Context;
use core_contracts::{CancellationToken, SessionId};
use core_runtime_services::http_server::RequestPrincipal;
use core_wire::requests::session::{SessionCommandPath, SessionCommandRequest};
use core_wire::responses::prompt::{AcceptedPromptResponse, AcceptedPromptResponseStatus};
use core_wire::responses::session::{
    SessionCommandResponse, SessionCommandResponseInfo, SessionCommandResponseInfoRole,
    SessionCommandResponseInfoTime, SessionCommandResponsePartsItem,
};
use extension_management_contracts::extensions::{
    SlashCommandExecuteBody, SlashCommandExecuteResponse, SlashCommandInfo,
};
use skill_command_contracts::{
    CommandCatalogService, SkillCatalogService, SlashCommandContext, SlashCommandError,
    SlashCommandRegistryService, SlashCommandResult, UserTurnReceipt, UserTurnRequest,
    UserTurnSubject, UserTurnSubmissionService,
};
use std::{io, sync::Arc};

/// 斜杠命令接口在插件未挂载时仍然对外声明，返回与迁移前一致的 503。
pub const HTTP_ROUTES: &[DeclaredRoute] = &[
    DeclaredRoute {
        method: Method::GET,
        path: "/api/v1/slash-command",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "slash command registry is not mounted",
    },
    DeclaredRoute {
        method: Method::GET,
        path: "/api/v2/slash-command",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "slash command registry is not mounted",
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v1/slash-command/execute",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "slash command registry is not mounted",
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v2/slash-command/execute",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "slash command registry is not mounted",
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v1/session/{sessionID}/command",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "slash command registry is not mounted",
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v2/session/{sessionID}/command",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "slash command registry is not mounted",
    },
];

/// 未经授权的响应。`ApiError` 转换为响应时自带 `WWW-Authenticate` 头。
fn unauthorized() -> Response {
    api_error(
        StatusCode::UNAUTHORIZED,
        ApiErrorCode::Unauthorized,
        "Bearer token required",
    )
}

/// 由类别和说明文字组成一个错误响应。`ApiError::new` 只在类别与状态码
/// 不匹配时返回错误，这里给出的组合都在允许的范围之内。
fn api_error(status: StatusCode, code: ApiErrorCode, message: impl Into<String>) -> Response {
    ApiError::new(status, code, message)
        .unwrap_or_else(|invalid| ApiError::internal(invalid.to_string()))
        .into_response()
}

fn command_error(error: SlashCommandError) -> Response {
    // 先取出说明文字，再按错误的种类选择状态码和类别。
    let message = error.to_string();
    match error {
        SlashCommandError::Unknown(_) => ApiError::not_found("not_found", message).into_response(),
        SlashCommandError::Conflict(_) => {
            api_error(StatusCode::CONFLICT, ApiErrorCode::Conflict, message)
        }
        SlashCommandError::InvalidName(_) | SlashCommandError::InvalidArgument(_, _) => {
            ApiError::invalid_request("validation", message).into_response()
        }
        // 调用方不能使用这个技能或命令：例如状态为 `off`，或者文件头关闭了这一方的调用。
        SlashCommandError::NotInvocable(name) => not_invocable(&name),
        SlashCommandError::Failed(_, _) => ApiError::internal(message).into_response(),
    }
}

/// 一次调用的上下文。工作目录来自请求，项目级的技能和命令随它变化。
fn invocation<'a>(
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
///
/// 技能与命令目录通过契约服务在请求时解析；两个目录都缺席时按“未登记”处理。
fn refuses_user(context: &Context, name: &str, directory: &std::path::Path) -> bool {
    if let Ok(skills) = context.get::<SkillCatalogService>()
        && let Some(skill) = skills
            .call(|service, _| service.get_at(name, Some(directory)))
            .ok()
            .and_then(|skill| skill.ok())
    {
        return !skill.summary.invocable_by_user();
    }
    context
        .get::<CommandCatalogService>()
        .ok()
        .and_then(|commands| {
            commands
                .call(|service, _| service.get_at(name, Some(directory)))
                .ok()
                .and_then(|command| command.ok())
        })
        .is_some_and(|command| !command.summary.invocable_by_user())
}

/// `403`，原因为 `command_not_invocable`：名称存在，但调用方不能使用它。
fn not_invocable(name: &str) -> Response {
    ApiError::new(
        StatusCode::FORBIDDEN,
        ApiErrorCode::Forbidden,
        format!("command /{name} is not available to the caller"),
    )
    .expect("forbidden is a valid status and code")
    // 具体的原因放在 `error_code` 里，客户端按它区分“不存在”和“不能调用”。
    .with_error_code("command_not_invocable")
    .into_response()
}

/// 为当前代次登记斜杠命令的查询接口和会话命令入口。
pub(crate) fn register(
    ctx: &cordis_plugin_sdk::PluginRunContext,
    registrar: &HttpRegistrar,
    registry: Arc<SlashCommandRegistryService>,
    context: Context,
) -> io::Result<()> {
    for prefix in ["/api/v1", "/api/v2"] {
        let listing = Arc::clone(&registry);
        registrar.register(
            ctx,
            Method::GET,
            &format!("{prefix}/slash-command"),
            move |principal: Option<Extension<RequestPrincipal>>| {
                let listing = Arc::clone(&listing);
                async move {
                    if principal.is_none() {
                        return unauthorized();
                    }
                    list_commands(&listing)
                }
            },
        )?;
    }

    for prefix in ["/api/v1", "/api/v2"] {
        let dispatching = context.clone();
        registrar.register(
            ctx,
            Method::POST,
            &format!("{prefix}/slash-command/execute"),
            move |principal: Option<Extension<RequestPrincipal>>,
                  request_dir: RequestDirectory,
                  Json(request): Json<SlashCommandExecuteBody>| {
                let dispatching = dispatching.clone();
                let principal = principal.map(|Extension(principal)| principal);
                async move { execute_command(&dispatching, principal, &request_dir, request).await }
            },
        )?;

        let dispatching = context.clone();
        registrar.register(
            ctx,
            Method::POST,
            &format!("{prefix}/session/{{sessionID}}/command"),
            move |principal: Option<Extension<RequestPrincipal>>,
                  Path(SessionCommandPath { session_id }): Path<SessionCommandPath>,
                  headers: HeaderMap,
                  request_dir: RequestDirectory,
                  body: Json<SessionCommandRequest>| {
                let dispatching = dispatching.clone();
                async move {
                    session_command(
                        &dispatching,
                        principal,
                        &session_id,
                        &headers,
                        &request_dir,
                        body,
                    )
                    .await
                }
            },
        )?;
    }
    Ok(())
}

fn list_commands(registry: &SlashCommandRegistryService) -> Response {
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

/// `POST /api/v1|v2/slash-command/execute`：执行一行 `/名称 参数`。
///
/// 结果是提示词正文时，经 [`UserTurnSubmissionService`] 走常规的 Turn 接纳路径；
/// 接纳层不认识的会话（例如客户端通过 `POST /api/v1/session` 创建的会话）再
/// 回退到对话运行时。结果是直接展示的文本时原样返回。
async fn execute_command(
    context: &Context,
    principal: Option<RequestPrincipal>,
    request_dir: &RequestDirectory,
    request: SlashCommandExecuteBody,
) -> Response {
    let Ok(registry) = context.get::<SlashCommandRegistryService>() else {
        return unavailable("slash command registry is not mounted");
    };
    let Some(principal) = principal else {
        return execute_unauthorized();
    };
    let session_id = request.session_id.clone();
    let line = request.line.clone();
    let dispatch_session = session_id.clone();
    let result = match registry
        .call_async(move |service, _| async move {
            service
                .dispatch_line(
                    &line,
                    &SlashCommandContext {
                        session_id: dispatch_session.as_deref(),
                        directory: Some(request_dir.as_path()),
                        cancellation: CancellationToken::default(),
                    },
                )
                .await
        })
        .await
    {
        Ok(Ok(result)) => result,
        Ok(Err(error)) => return command_error(error),
        Err(_) => return unavailable("slash command registry is not mounted"),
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
                return ApiError::invalid_request(
                    "validation",
                    "session_id is required to submit a slash command",
                )
                .into_response();
            };
            let Ok(submitter) = context.get::<UserTurnSubmissionService>() else {
                return unavailable("turn submission is unavailable");
            };
            // 幂等键优先取调用方提供的值：响应丢失后用同一个键重试，接纳层会
            // 识别为首次提交，不会重复提交 Turn。只有调用方没有提供时才生成。
            let Ok(idempotency_key) = submission_id(request.idempotency_key) else {
                return unavailable("cannot allocate request id");
            };
            let submit_session = session_id.clone();
            let input = content.clone();
            let receipt = submitter
                .call_async(move |service, _| async move {
                    service
                        .submit(UserTurnRequest {
                            subject: match principal {
                                RequestPrincipal::Launcher => UserTurnSubject::Launcher,
                                RequestPrincipal::Device { owner_id } => {
                                    UserTurnSubject::Device { owner_id }
                                }
                            },
                            session_id: submit_session,
                            idempotency_key,
                            input,
                        })
                        .await
                })
                .await;
            match receipt {
                Ok(UserTurnReceipt::Accepted { turn_id }) => submitted(content, turn_id),
                Ok(UserTurnReceipt::Rejected { status, body }) => {
                    let status =
                        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
                    if status != StatusCode::NOT_FOUND {
                        return (status, Json(body)).into_response();
                    }
                    // 接纳路径只认识它自己记录的会话。客户端通过
                    // `POST /api/v1/session` 创建的会话不在其中，它会回答
                    // “资源不存在”。这类会话由对话运行时持有，所以改为提交给对话
                    // 运行时，与 `prompt_async` 是同一条通道。这条通道不识别幂等键，
                    // 用同一个键重试会再提交一次。
                    match submit_prompt_to_runtime(
                        context,
                        &session_id,
                        Prompt::text(content.clone()),
                    )
                    .await
                    {
                        Ok(prompt_id) => {
                            submitted(content, (!prompt_id.is_empty()).then_some(prompt_id))
                        }
                        // 对话运行时也加载不了这个会话，说明它确实不存在：把接纳
                        // 路径的回答原样返回。
                        Err(AgentError::SessionLoadFailed) => (status, Json(body)).into_response(),
                        Err(error) => runtime_error(error),
                    }
                }
                Err(_) => unavailable("turn submission is unavailable"),
            }
        }
    }
}

/// `401`：没有携带访问令牌。错误按 SDK 契约的 `ApiError` 格式返回，
/// 转换为响应时自带 `WWW-Authenticate` 头。
fn execute_unauthorized() -> Response {
    api_error(
        StatusCode::UNAUTHORIZED,
        ApiErrorCode::Unauthorized,
        "Bearer token required",
    )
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

/// 调用方提供幂等键时直接使用；没有提供时生成一个新的标识。
fn submission_id(idempotency_key: Option<String>) -> Result<String, ()> {
    match idempotency_key {
        Some(key) if !key.trim().is_empty() => Ok(key),
        _ => request_id(),
    }
}

/// `POST /api/v{1,2}/session/{sessionID}/command`：客户端发送 `/名称 参数` 的入口。
///
/// 客户端（例如 TUI）把用户输入的 `/名称 参数` 拆成命令名和参数后发到这里，
/// 由服务端载入对应的技能或命令并执行：
///
/// - 结果是提示词正文时（技能和命令都是如此），把正文连同请求附带的文件
///   作为一条输入提交给该会话的对话运行时，返回与 `prompt_async` 相同的受理回执；
/// - 结果是直接展示的文本时，作为一条消息返回。
///
/// 这样模型不需要通过工具加载技能：用户输入 `/名称` 时，正文已经展开在输入里。
async fn session_command(
    context: &Context,
    principal: Option<Extension<RequestPrincipal>>,
    session_id: &str,
    _headers: &HeaderMap,
    request_dir: &RequestDirectory,
    Json(request): Json<SessionCommandRequest>,
) -> Response {
    if principal.is_none() {
        return unauthorized();
    }
    let Ok(registry) = context.get::<SlashCommandRegistryService>() else {
        return unavailable("slash command registry is not mounted");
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
        return ApiError::validation_error("validation", "command", "Command is required", &[])
            .into_response();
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
        .call_async(|service, _| async move {
            service
                .dispatch_line(&line, &invocation(Some(session_id), Some(directory)))
                .await
        })
        .await
    {
        Ok(Ok(result)) => result,
        // 没有登记为斜杠命令的技能或命令，可能是因为它对用户关闭了调用：
        // 文件头的 `user-invocable: false`、`hide-from-slash-command-tool: true`，
        // 或者状态被改成了 `off` 之后注册表已经注销了它。设计要求这种情况回答
        // “调用方不可用”，而不是“命令不存在”。
        Ok(Err(SlashCommandError::Unknown(name))) if refuses_user(context, &name, directory) => {
            return not_invocable(&name);
        }
        Ok(Err(error)) => return command_error(error),
        Err(_) => return unavailable("slash command registry is not mounted"),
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
                context,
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
                Err(response) => response,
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
    context: &Context,
    session_id: &str,
    prompt: Prompt,
    agent: Option<String>,
    message_id: Option<&str>,
) -> Result<RuntimeReceipt, Response> {
    let receipt = run_agent(context, session_id, prompt, agent)
        .await
        .map_err(|error| match error {
            AgentError::RuntimeClosed => unavailable("agent runtime is unavailable"),
            other => runtime_error(other),
        })?;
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

/// 向该会话的对话运行时提交一条输入，返回它的受理回执。
async fn run_agent(
    context: &Context,
    session_id: &str,
    prompt: Prompt,
    agent: Option<String>,
) -> Result<RunAgentReceipt, AgentError> {
    let runtime = context
        .get::<AgentRuntimeService>()
        .map_err(|_| AgentError::RuntimeClosed)?;
    let mut options = AgentOptions::new(AgentId::new(session_id.to_owned()), "main");
    options.agent_type = agent
        .map(|agent| agent.trim().to_owned())
        .unwrap_or_default();
    let submission = RunAgentRequest::new(SessionId::from(session_id), prompt, options);
    runtime
        .call_async(|service, _| async move { service.api.run_agent(submission).await })
        .await
        .map_err(|_| AgentError::RuntimeClosed)?
}

/// `execute` 回退到对话运行时时只需要受理标识；排队时返回空串，与迁移前一致。
async fn submit_prompt_to_runtime(
    context: &Context,
    session_id: &str,
    prompt: Prompt,
) -> Result<String, AgentError> {
    let receipt = run_agent(context, session_id, prompt, None).await?;
    Ok(match receipt.disposition {
        RunDisposition::Started { run_id } => run_id.to_string(),
        RunDisposition::Queued { .. } => String::new(),
    })
}

/// 对话运行时拒绝受理时的错误，状态码与 `prompt_async` 的约定一致。
fn runtime_error(error: AgentError) -> Response {
    use AgentError::*;
    // 先确定状态码、类别和说明文字，再组成错误响应。原来的错误码（例如
    // `queue_full`）作为具体原因保存在 `error_code` 里。
    let (status, code, reason, detail) = match error {
        InvalidInput => (
            StatusCode::BAD_REQUEST,
            ApiErrorCode::InvalidRequest,
            "validation",
            "invalid prompt submission",
        ),
        SessionNotFound | NotFound => (
            StatusCode::NOT_FOUND,
            ApiErrorCode::NotFound,
            "not_found",
            "session not found",
        ),
        QueueFull => (
            StatusCode::TOO_MANY_REQUESTS,
            ApiErrorCode::RuntimeCapacityExceeded,
            "queue_full",
            "session queue is full",
        ),
        InstanceLimit => (
            StatusCode::TOO_MANY_REQUESTS,
            ApiErrorCode::RuntimeCapacityExceeded,
            "resource_exhausted",
            "agent instance limit reached",
        ),
        CreationTimeout | CreationInterrupted => (
            StatusCode::GATEWAY_TIMEOUT,
            ApiErrorCode::GatewayTimeout,
            "timeout",
            "session preparation timed out",
        ),
        _ => (
            StatusCode::SERVICE_UNAVAILABLE,
            ApiErrorCode::ServiceUnavailable,
            "unavailable",
            "agent runtime is unavailable",
        ),
    };
    ApiError::new(status, code, detail)
        .unwrap_or_else(|invalid| ApiError::internal(invalid.to_string()))
        .with_error_code(reason)
        .into_response()
}

fn unavailable(detail: &str) -> Response {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        ApiErrorCode::ServiceUnavailable,
        detail,
    )
    .expect("service unavailable is a valid status and code")
    .with_error_code("unavailable")
    .into_response()
}

fn invalid(detail: &str) -> Response {
    ApiError::invalid_request("validation", detail).into_response()
}

/// 随机请求标识，采用与服务端其余部分相同的十六进制形式。
fn request_id() -> Result<String, ()> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| ())?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

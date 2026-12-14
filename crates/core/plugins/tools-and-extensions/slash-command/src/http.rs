//! 斜杠命令注册表的 HTTP 边界：
//!
//!   GET  /api/v1/slash-command          列出所有已注册的 `/<name>`
//!   GET  /api/v2/slash-command          同上，供只使用 v2 前缀的客户端
//!   POST /api/v2/session/{id}/command   body { command, arguments?, messageID?, parts? }
//!
//! handler 只负责在线协议 DTO 与注册表 Service 之间转换；命令由各功能插件贡献。
//! `Submit` 结果通过 `AgentRuntimeService` 提交给对话运行时，也就是 `prompt_async`
//! 使用的同一条通道。技能与命令目录在请求时经契约服务解析，不依赖它们的实现 crate。

use agent_plugin_http::{DeclaredRoute, HttpRegistrar, Method, RequestDirectory};
use agent_runtime_contracts::execution_and_scheduling::{
    AgentError, AgentId, AgentOptions, Prompt, PromptPart, RunAgentRequest, RunDisposition,
};
use agent_runtime_contracts::services::AgentRuntimeService;
use axum::{
    Json,
    extract::{Extension, Path, rejection::JsonRejection},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use cordis_plugin_sdk::Context;
use core_contracts::{CancellationToken, SessionId};
use core_runtime_services::http_server::RequestPrincipal;
use core_wire::ErrorResponse;
use core_wire::requests::session::SessionCommandRequest;
use core_wire::responses::prompt::{AcceptedPromptResponse, AcceptedPromptResponseStatus};
use core_wire::responses::session::{
    SessionCommandResponse, SessionCommandResponseInfo, SessionCommandResponseInfoRole,
    SessionCommandResponseInfoTime, SessionCommandResponsePartsItem,
};
use extension_management_contracts::extensions::SlashCommandInfo;
use skill_command_contracts::{
    CommandCatalogService, SkillCatalogService, SlashCommandContext, SlashCommandError,
    SlashCommandRegistryService, SlashCommandResult,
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
        path: "/api/v2/session/{session_id}/command",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "slash command registry is not mounted",
    },
];

fn unauthorized() -> Response {
    let status = StatusCode::UNAUTHORIZED;
    let mut response = (
        status,
        Json(
            ErrorResponse::new("permission_denied", "Bearer token required", false)
                .with_status(status),
        ),
    )
        .into_response();
    response
        .headers_mut()
        .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    response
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

/// 为当前代次登记斜杠命令的查询接口和 v2 会话命令入口。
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

    let dispatching = context.clone();
    registrar.register(
        ctx,
        Method::POST,
        "/api/v2/session/{session_id}/command",
        move |principal: Option<Extension<RequestPrincipal>>,
              Path(session_id): Path<String>,
              headers: HeaderMap,
              request_dir: RequestDirectory,
              body: Result<Json<SessionCommandRequest>, JsonRejection>| {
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
async fn session_command(
    context: &Context,
    principal: Option<Extension<RequestPrincipal>>,
    session_id: &str,
    _headers: &HeaderMap,
    request_dir: &RequestDirectory,
    body: Result<Json<SessionCommandRequest>, JsonRejection>,
) -> Response {
    let Ok(Json(request)) = body else {
        return invalid("invalid JSON request body");
    };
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
    let runtime = context
        .get::<AgentRuntimeService>()
        .map_err(|_| unavailable("agent runtime is unavailable"))?;
    let mut options = AgentOptions::new(AgentId::new(session_id.to_owned()), "main");
    options.agent_type = agent
        .map(|agent| agent.trim().to_owned())
        .unwrap_or_default();
    let submission = RunAgentRequest::new(SessionId::from(session_id), prompt, options);
    let receipt = runtime
        .call_async(|service, _| async move { service.api.run_agent(submission).await })
        .await
        .map_err(|_| unavailable("agent runtime is unavailable"))?
        .map_err(runtime_error)?;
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

fn unavailable(detail: &str) -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(ErrorResponse::new("unavailable", detail, false)),
    )
        .into_response()
}

fn invalid(detail: &str) -> Response {
    let status = StatusCode::BAD_REQUEST;
    (
        status,
        Json(ErrorResponse::new("validation", detail, false).with_status(status.as_u16())),
    )
        .into_response()
}

/// 随机请求标识，采用与服务端其余部分相同的十六进制形式。
fn request_id() -> Result<String, ()> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| ())?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

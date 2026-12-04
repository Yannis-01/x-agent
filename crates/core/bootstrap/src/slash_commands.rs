//! 斜杠命令注册表的 HTTP 边界，与 `core-openapi/src/v1/skill` 中的
//!
//!   GET  /api/v1/slash-command          列出所有已注册的 `/<name>`
//!   POST /api/v1/slash-command/execute  body { line, session_id?, idempotency_key? }
//!
//! handler 只负责在线协议 DTO 与注册表 Service 之间转换；
//! 命令由各功能插件贡献。`Submit` 结果走常规的 Turn 接纳路径，
//! 因此 `/team:fix 42` 的行为与手动输入渲染后的提示词完全一致。

use crate::models::{ErrorResponse, RequestIdentity, ServerState, SubmitTurnRequest};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use core_contracts::CancellationToken;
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
        SlashCommandError::Failed(_, _) => (StatusCode::INTERNAL_SERVER_ERROR, "internal"),
    };
    (
        status,
        Json(ErrorResponse::new(code, error.to_string(), false).with_status(status.as_u16())),
    )
        .into_response()
}

fn context(session_id: Option<&str>) -> SlashCommandContext<'_> {
    SlashCommandContext {
        session_id,
        cancellation: CancellationToken::default(),
    }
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
        .dispatch_line(&request.line, &context(session_id.as_deref()))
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
            let admission = crate::turns::execute_submit(
                &state,
                &identity,
                session_id,
                SubmitTurnRequest {
                    request_id,
                    idempotency_key,
                    input: content.clone(),
                    branch_id: None,
                    model: None,
                    client_capabilities: Vec::new(),
                },
            );
            submit_result(admission, content).await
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

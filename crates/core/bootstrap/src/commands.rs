//! 提示词命令资产的 HTTP 边界，与 `core-openapi/src/v1/command` 和 `v2/command`
//! 中的 OpenAPI 契约对齐：
//!
//! GET    /api/v{1,2}/command                  列出已安装命令
//! GET    /api/v1/commands                     已安装 + 市场（市场暂为空）
//! GET    /api/v1/command/{name}               单个命令的元数据
//! DELETE /api/v1/command/{name}               删除底层文件
//! GET    /api/v2/command/all                  v2 的全部命令，直接返回数组
//! GET    /api/v2/command/{commandId}/detail   v2 的命令详情
//! DELETE /api/v2/command/{commandId}          v2 的删除，回执带文件位置
//!
//! 嵌套资产的 `name` 可以使用 `namespace:command` 形式。

use crate::models::{ErrorResponse, RequestIdentity, ServerState};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use core_wire::requests::command::{
    CommandDeletePath, CommandDeleteQuery, CommandDeleteQueryScope, CommandDetailPath,
    CommandDetailQuery, CommandDetailQueryScope, CommandListAllQuery, CommandListQuery,
};
use core_wire::responses::command::{
    CommandDeleteResponse, CommandDetailData, CommandDetailResponse, CommandInfo, CommandInfoScope,
    CommandInfoSource, CommandInfoType,
};
use extension_management_contracts::extensions::{CommandAllResponse, CommandRemoveResponse};
use skill_command_contracts::{ExtensionError, ExtensionScope};

fn unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(ErrorResponse::new(
            "unavailable",
            "command catalogue is not mounted",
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

fn extension_error(error: ExtensionError) -> Response {
    let (status, code) = match &error {
        ExtensionError::NotFound(_) => (StatusCode::NOT_FOUND, "not_found"),
        ExtensionError::Disabled(_) => (StatusCode::FORBIDDEN, "permission_denied"),
        ExtensionError::Locked(_) => (StatusCode::CONFLICT, "conflict"),
        ExtensionError::Invalid(_, _) => (StatusCode::BAD_REQUEST, "validation"),
        ExtensionError::Unavailable(_) => (StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
        // 这个来源不提供该操作（例如插件或 MCP 提供的资产不能被删除）。
        ExtensionError::Unsupported(_) => (StatusCode::METHOD_NOT_ALLOWED, "unsupported"),
    };
    (
        status,
        Json(ErrorResponse::new(code, error.to_string(), false).with_status(status.as_u16())),
    )
        .into_response()
}

fn scope_of(scope: ExtensionScope) -> CommandInfoScope {
    match scope {
        ExtensionScope::User => CommandInfoScope::Global,
        ExtensionScope::Project => CommandInfoScope::Project,
    }
}

/// 文件型 `.md` 资产即为提示词命令。
fn info(name: &str, description: &str, scope: ExtensionScope, path: &str) -> CommandInfo {
    CommandInfo {
        name: name.to_owned(),
        id: Some(name.to_owned()),
        description: Some(description.to_owned()),
        agent: None,
        model: None,
        source: Some(CommandInfoSource::Command),
        field_type: Some(CommandInfoType::Prompt),
        template: None,
        scope: Some(scope_of(scope)),
        subtask: None,
        location: Some(path.to_owned()),
        version: None,
        hints: Vec::new(),
    }
}

pub(crate) async fn list(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Query(_query): Query<CommandListQuery>,
) -> Response {
    if require_read(&state, &headers).is_none() {
        return unauthorized();
    }
    let Some(service) = state.managed_commands.clone() else {
        return unavailable();
    };
    let commands = match service.list() {
        Ok(value) => value,
        Err(error) => return extension_error(error),
    };
    let items: Vec<CommandInfo> = commands
        .iter()
        .map(|c| info(&c.name, &c.description, c.scope, &c.path))
        .collect();
    Json(items).into_response()
}

pub(crate) async fn list_all(State(state): State<ServerState>, headers: HeaderMap) -> Response {
    if require_read(&state, &headers).is_none() {
        return unauthorized();
    }
    let Some(service) = state.managed_commands.clone() else {
        return unavailable();
    };
    let commands = match service.list() {
        Ok(value) => value,
        Err(error) => return extension_error(error),
    };
    let items: Vec<CommandInfo> = commands
        .iter()
        .map(|c| info(&c.name, &c.description, c.scope, &c.path))
        .collect();
    Json(CommandAllResponse {
        commands: items,
        market_commands: Vec::new(),
    })
    .into_response()
}

pub(crate) async fn detail(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    if require_read(&state, &headers).is_none() {
        return unauthorized();
    }
    let Some(service) = state.managed_commands.clone() else {
        return unavailable();
    };
    // 设计只返回元数据；正文在命令运行时才加载。
    let command = match service.get(&name) {
        Ok(value) => value,
        Err(error) => return extension_error(error),
    };
    Json(info(
        &command.summary.name,
        &command.summary.description,
        command.summary.scope,
        &command.summary.path,
    ))
    .into_response()
}

pub(crate) async fn delete(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    // 删除属于写操作：要求 write 作用域的 token。
    if state
        .identify(&headers, crate::device_credentials::TokenScope::Write)
        .is_none()
    {
        return unauthorized();
    }
    let Some(service) = state.managed_commands.clone() else {
        return unavailable();
    };
    // 删除交给目录完成：由它使用资产在磁盘上的原生路径。这里不再把摘要里的
    // `path` 当作文件路径，它是展示字符串，分隔符已被统一成正斜杠，在 Unix 上
    // 拿它当路径用可能指向别处，出现“报告删除成功、原文件仍在”。
    match service.remove(&name) {
        Ok(true) => Json(CommandRemoveResponse {
            success: true,
            message: format!("command {name} removed"),
        })
        .into_response(),
        // 目录里已经没有这个命令：如实报告未删除，不回执成功。
        Ok(false) => extension_error(ExtensionError::NotFound(name)),
        Err(error) => extension_error(error),
    }
}

/// `GET /api/v2/command/all`：v2 的全部命令。契约的回执是数组本身，没有
/// v1 那层 `{ commands, market_commands }` 包装。
pub(crate) async fn list_all_v2(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Query(_query): Query<CommandListAllQuery>,
) -> Response {
    if require_read(&state, &headers).is_none() {
        return unauthorized();
    }
    let Some(service) = state.managed_commands.clone() else {
        return unavailable();
    };
    let commands = match service.list() {
        Ok(value) => value,
        Err(error) => return extension_error(error),
    };
    let items: Vec<CommandInfo> = commands
        .iter()
        .map(|c| info(&c.name, &c.description, c.scope, &c.path))
        .collect();
    Json(items).into_response()
}

/// `GET /api/v2/command/{commandId}/detail`：v2 的命令详情，只返回元数据。
/// 契约把回执定义为可空：命令不存在时返回 `null`。
pub(crate) async fn detail_v2(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Path(path): Path<CommandDetailPath>,
    Query(query): Query<CommandDetailQuery>,
) -> Response {
    if require_read(&state, &headers).is_none() {
        return unauthorized();
    }
    let Some(service) = state.managed_commands.clone() else {
        return unavailable();
    };
    let wanted = query.scope.map(|scope| match scope {
        CommandDetailQueryScope::User => ExtensionScope::User,
        CommandDetailQueryScope::Project => ExtensionScope::Project,
    });
    let command = match service.get(&path.command_id) {
        Ok(value) => value,
        Err(ExtensionError::NotFound(_)) => {
            return Json(CommandDetailResponse::None).into_response();
        }
        Err(error) => return extension_error(error),
    };
    if wanted.is_some_and(|scope| scope != command.summary.scope) {
        return Json(CommandDetailResponse::None).into_response();
    }
    Json(CommandDetailResponse::Some(CommandDetailData {
        command_id: command.summary.name.clone(),
        location: command.summary.path.clone(),
        description: Some(command.summary.description.clone()),
        version: None,
    }))
    .into_response()
}

/// `DELETE /api/v2/command/{commandId}`：v2 的删除。与 v1 一样由目录使用
/// 磁盘上的原生路径删除；回执里带上被删除文件的位置。
pub(crate) async fn delete_v2(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Path(path): Path<CommandDeletePath>,
    Query(query): Query<CommandDeleteQuery>,
) -> Response {
    // 删除属于写操作：要求 write 作用域的 token。
    if state
        .identify(&headers, crate::device_credentials::TokenScope::Write)
        .is_none()
    {
        return unauthorized();
    }
    let Some(service) = state.managed_commands.clone() else {
        return unavailable();
    };
    let wanted = query.scope.map(|scope| match scope {
        CommandDeleteQueryScope::User => ExtensionScope::User,
        CommandDeleteQueryScope::Project => ExtensionScope::Project,
    });
    let command = match service.get(&path.command_id) {
        Ok(value) => value,
        Err(error) => return extension_error(error),
    };
    if wanted.is_some_and(|scope| scope != command.summary.scope) {
        return extension_error(ExtensionError::NotFound(path.command_id));
    }
    match service.remove(&path.command_id) {
        Ok(true) => Json(CommandDeleteResponse {
            path: command.summary.path.clone(),
        })
        .into_response(),
        // 目录里已经没有这个命令：如实报告未删除，不回执成功。
        Ok(false) => extension_error(ExtensionError::NotFound(path.command_id)),
        Err(error) => extension_error(error),
    }
}

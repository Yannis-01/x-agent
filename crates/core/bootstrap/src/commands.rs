//! //! 提示词命令资产的 HTTP 边界，与 `core-openapi/src/v1/command` 中的
//! //! OpenAPI 契约对齐：
//!
//! //!   GET    /api/v1/command          列出已安装命令
//! //!   GET    /api/v1/command/all      已安装 + 市场（市场暂为空）
//! //!   GET    /api/v1/command/{name}   单个命令的元数据
//! //!   DELETE /api/v1/command/{name}   删除底层文件
//!
//! //! 嵌套资产的 `name` 可以使用 `namespace:command` 形式。

use crate::models::{ErrorResponse, RequestIdentity, ServerState};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use core_wire::requests::command::CommandListQuery;
use core_wire::responses::command::{
    CommandInfo, CommandInfoScope, CommandInfoSource, CommandInfoType,
};
use extension_management_contracts::extensions::{CommandAllResponse, CommandRemoveResponse};
use skill_command_contracts::{CommandCatalogService, ExtensionError, ExtensionScope};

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

/// /// 读端点接受 read 作用域的 token。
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

/// /// 文件型 `.md` 资产即为提示词命令。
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
    // // 设计只返回元数据；正文在命令运行时才加载。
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
    // // 删除属于写操作：要求 write 作用域的 token。
    if state
        .identify(&headers, crate::device_credentials::TokenScope::Write)
        .is_none()
    {
        return unauthorized();
    }
    let Some(service) = state.managed_commands.clone() else {
        return unavailable();
    };
    let command = match service.get(&name) {
        Ok(value) => value,
        Err(error) => return extension_error(error),
    };
    let path = std::path::Path::new(&command.summary.path);
    match std::fs::remove_file(path) {
        Ok(()) => Json(CommandRemoveResponse {
            success: true,
            message: format!("command {name} removed"),
        })
        .into_response(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Json(CommandRemoveResponse {
            success: true,
            message: format!("command {name} removed"),
        })
        .into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse::new("internal", error.to_string(), false)),
        )
            .into_response(),
    }
}

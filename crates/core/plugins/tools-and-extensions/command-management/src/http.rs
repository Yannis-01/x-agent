//! 提示词命令资产的 HTTP 边界，与 `core-openapi/src/v1/command` 和 `v2/command`
//! 中的 OpenAPI 契约对齐：
//!
//! GET    /api/v{1,2}/command                  列出已安装的本地命令（listAll=true 时列出全部）
//! GET    /api/v1/commands                     已安装 + 市场（市场暂为空）
//! GET    /api/v1/command/{name}               单个命令的元数据
//! DELETE /api/v1/command/{name}               删除底层文件
//! GET    /api/v2/command/all                  v2 的全部命令，直接返回数组
//! GET    /api/v2/command/{commandId}/detail   v2 的命令详情
//! DELETE /api/v2/command/{commandId}          v2 的删除，回执带文件位置
//!
//! 嵌套资产的 `name` 可以使用 `namespace:command` 形式。
//!
//! 项目级的命令随工作目录变化。处理函数从请求的 `directory` 参数或请求头
//! 取得工作目录（见 `RequestDirectory`），并把它交给命令目录；没有给出时
//! 使用进程的当前工作目录。

use agent_plugin_http::{
    ApiError, ApiErrorCode, DeclaredRoute, HttpRegistrar, Json, Method, Path, Query,
    RequestDirectory,
};
use axum::{
    extract::Extension,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use core_runtime_services::http_server::RequestPrincipal;
use core_wire::requests::command::{
    CommandDeletePath, CommandDeleteQuery, CommandDeleteQueryScope, CommandDetailPath,
    CommandDetailQuery, CommandDetailQueryScope, CommandListAllQuery, CommandListQuery,
};
use core_wire::responses::command::{
    CommandDeleteResponse, CommandDetailData, CommandDetailResponse, CommandInfo, CommandInfoScope,
    CommandInfoSource, CommandInfoType,
};
use extension_management_contracts::extensions::{CommandAllResponse, CommandRemoveResponse};
use skill_command_contracts::{
    CommandCatalogService, CommandDefinition, CompatSource, ExtensionError, ExtensionScope,
    PluginScope, RunContext,
};
use std::{io, path::PathBuf, sync::Arc};

/// 命令接口在插件未挂载时仍然对外声明，返回与迁移前一致的 503。
pub const HTTP_ROUTES: &[DeclaredRoute] = &[
    DeclaredRoute {
        method: Method::GET,
        path: "/api/v1/command",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "command catalogue is not mounted",
    },
    DeclaredRoute {
        method: Method::GET,
        path: "/api/v2/command",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "command catalogue is not mounted",
    },
    DeclaredRoute {
        method: Method::GET,
        path: "/api/v1/commands",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "command catalogue is not mounted",
    },
    DeclaredRoute {
        method: Method::GET,
        path: "/api/v1/command/{name}",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "command catalogue is not mounted",
    },
    DeclaredRoute {
        method: Method::DELETE,
        path: "/api/v1/command/{name}",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "command catalogue is not mounted",
    },
    DeclaredRoute {
        method: Method::GET,
        path: "/api/v2/command/all",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "command catalogue is not mounted",
    },
    DeclaredRoute {
        method: Method::GET,
        path: "/api/v2/command/{commandId}/detail",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "command catalogue is not mounted",
    },
    DeclaredRoute {
        method: Method::DELETE,
        path: "/api/v2/command/{commandId}",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "command catalogue is not mounted",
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

fn extension_error(error: ExtensionError) -> Response {
    // 先取出说明文字，再按错误的种类选择状态码和类别。
    let message = error.to_string();
    match error {
        ExtensionError::NotFound(_) => ApiError::not_found("not_found", message).into_response(),
        ExtensionError::Disabled(_) | ExtensionError::NotInvocable(_, _) => {
            api_error(StatusCode::FORBIDDEN, ApiErrorCode::Forbidden, message)
        }
        ExtensionError::Locked(_) => {
            api_error(StatusCode::CONFLICT, ApiErrorCode::Conflict, message)
        }
        ExtensionError::Invalid(_, _) => {
            ApiError::invalid_request("validation", message).into_response()
        }
        ExtensionError::Unavailable(_) => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            ApiErrorCode::ServiceUnavailable,
            message,
        ),
        // 这个来源不提供该操作（例如插件提供的资产不能被删除）。`ApiError`
        // 对 405 没有固定的类别，与 `method_not_allowed()` 保持一致。
        ExtensionError::Unsupported(_) => api_error(
            StatusCode::METHOD_NOT_ALLOWED,
            ApiErrorCode::InvalidRequest,
            message,
        ),
    }
}

/// 这次请求对应的工作目录：查询参数中的 `directory` 优先，其次是中间件从
/// 请求头或查询参数中解析出的目录。
fn directory(explicit: Option<&str>, request: &RequestDirectory) -> PathBuf {
    match explicit.map(str::trim) {
        Some(directory) if !directory.is_empty() => PathBuf::from(directory),
        _ => request.as_path().to_path_buf(),
    }
}

fn scope_of(scope: ExtensionScope) -> CommandInfoScope {
    match scope {
        ExtensionScope::Project => CommandInfoScope::Project,
        ExtensionScope::Plugin(PluginScope::User) => CommandInfoScope::UserPlugin,
        ExtensionScope::Plugin(PluginScope::Project) => CommandInfoScope::ProjectPlugin,
        ExtensionScope::Plugin(PluginScope::Local) => CommandInfoScope::LocalPlugin,
        // 规范没有为扩展配置目录和项目本地目录定义取值，它们与用户级一样
        // 不属于某一个项目。
        ExtensionScope::User
        | ExtensionScope::Additional
        | ExtensionScope::Local
        | ExtensionScope::Builtin
        | ExtensionScope::Compat(_) => CommandInfoScope::Global,
    }
}

fn source_of(scope: ExtensionScope) -> CommandInfoSource {
    match scope {
        ExtensionScope::Plugin(_) => CommandInfoSource::Plugin,
        ExtensionScope::Builtin => CommandInfoSource::Bundled,
        ExtensionScope::Compat(CompatSource::Claude) => CommandInfoSource::Claude,
        ExtensionScope::Compat(CompatSource::Agents) => CommandInfoSource::Agents,
        // 规范没有为 OpenCode 兼容来源定义取值。
        ExtensionScope::User
        | ExtensionScope::Project
        | ExtensionScope::Additional
        | ExtensionScope::Local
        | ExtensionScope::Compat(CompatSource::OpenCode) => CommandInfoSource::Command,
    }
}

/// 把一条命令投影为线协议形状。文件型的 `.md` 资产是提示词类命令，它的
/// 正文放在 `template` 里，与契约和重构前的清单一致。
fn info(definition: &CommandDefinition) -> CommandInfo {
    let summary = &definition.summary;
    let policy = &summary.fields.policy;
    CommandInfo {
        name: summary.name.clone(),
        id: Some(summary.name.clone()),
        description: Some(summary.description.clone()),
        agent: policy.agent.clone(),
        model: policy.model.clone(),
        source: Some(source_of(summary.scope)),
        field_type: Some(CommandInfoType::Prompt),
        template: Some(definition.content.clone()),
        scope: Some(scope_of(summary.scope)),
        // 在分叉的子代理中执行的命令就是作为子任务执行的命令。
        subtask: Some(policy.context == RunContext::Fork),
        location: Some(summary.path.clone()),
        version: summary.fields.version.clone(),
        hints: summary.fields.hints.clone(),
    }
}

/// 只列出本地的命令：来自用户目录、项目目录、扩展配置目录和项目本地目录。
fn is_local(scope: ExtensionScope) -> bool {
    matches!(
        scope,
        ExtensionScope::User
            | ExtensionScope::Project
            | ExtensionScope::Additional
            | ExtensionScope::Local
    )
}

/// 在阻塞线程池上读取工作目录下的命令列表：目录扫描是文件系统操作。
/// 返回完整内容，每一条都带有正文，清单接口要把正文放进 `template`。
async fn list_at(
    service: &CommandCatalogService,
    directory: &std::path::Path,
) -> Result<Vec<CommandDefinition>, ExtensionError> {
    let service = service.clone();
    let directory = directory.to_path_buf();
    tokio::task::spawn_blocking(move || service.definitions_at(Some(&directory)))
        .await
        .unwrap_or_else(|error| Err(ExtensionError::Unavailable(error.to_string())))
}

/// 为当前代次登记命令的两个版本接口。
pub(crate) fn register(
    ctx: &cordis_plugin_sdk::PluginRunContext,
    registrar: &HttpRegistrar,
    catalog: Arc<CommandCatalogService>,
) -> io::Result<()> {
    for prefix in ["/api/v1", "/api/v2"] {
        let listing = Arc::clone(&catalog);
        registrar.register(
            ctx,
            Method::GET,
            &format!("{prefix}/command"),
            move |principal: Option<Extension<RequestPrincipal>>,
                  headers: HeaderMap,
                  request: RequestDirectory,
                  query: Query<CommandListQuery>| {
                let listing = Arc::clone(&listing);
                async move {
                    if let Err(response) = authorize(principal) {
                        return response;
                    }
                    list(&listing, &headers, &request, &query.0).await
                }
            },
        )?;
    }

    let listing_all = Arc::clone(&catalog);
    registrar.register(
        ctx,
        Method::GET,
        "/api/v1/commands",
        move |principal: Option<Extension<RequestPrincipal>>,
              headers: HeaderMap,
              request: RequestDirectory| {
            let listing_all = Arc::clone(&listing_all);
            async move {
                if let Err(response) = authorize(principal) {
                    return response;
                }
                list_all(&listing_all, &headers, &request).await
            }
        },
    )?;

    let detailing = Arc::clone(&catalog);
    registrar.register(
        ctx,
        Method::GET,
        "/api/v1/command/{name}",
        move |principal: Option<Extension<RequestPrincipal>>,
              headers: HeaderMap,
              request: RequestDirectory,
              path: Path<String>| {
            let detailing = Arc::clone(&detailing);
            async move {
                if let Err(response) = authorize(principal) {
                    return response;
                }
                detail(&detailing, &headers, &request, &path.0)
            }
        },
    )?;

    let deleting = Arc::clone(&catalog);
    registrar.register(
        ctx,
        Method::DELETE,
        "/api/v1/command/{name}",
        move |principal: Option<Extension<RequestPrincipal>>,
              headers: HeaderMap,
              request: RequestDirectory,
              path: Path<String>| {
            let deleting = Arc::clone(&deleting);
            async move {
                if let Err(response) = authorize(principal) {
                    return response;
                }
                delete(&deleting, &headers, &request, &path.0)
            }
        },
    )?;

    let listing_all_v2 = Arc::clone(&catalog);
    registrar.register(
        ctx,
        Method::GET,
        "/api/v2/command/all",
        move |principal: Option<Extension<RequestPrincipal>>,
              headers: HeaderMap,
              request: RequestDirectory,
              query: Query<CommandListAllQuery>| {
            let listing_all_v2 = Arc::clone(&listing_all_v2);
            async move {
                if let Err(response) = authorize(principal) {
                    return response;
                }
                list_all_v2(&listing_all_v2, &headers, &request, &query.0).await
            }
        },
    )?;

    let detailing_v2 = Arc::clone(&catalog);
    registrar.register(
        ctx,
        Method::GET,
        "/api/v2/command/{commandId}/detail",
        move |principal: Option<Extension<RequestPrincipal>>,
              headers: HeaderMap,
              request: RequestDirectory,
              path: Path<CommandDetailPath>,
              query: Query<CommandDetailQuery>| {
            let detailing_v2 = Arc::clone(&detailing_v2);
            async move {
                if let Err(response) = authorize(principal) {
                    return response;
                }
                detail_v2(&detailing_v2, &headers, &request, &path.0, &query.0)
            }
        },
    )?;

    let deleting_v2 = Arc::clone(&catalog);
    registrar.register(
        ctx,
        Method::DELETE,
        "/api/v2/command/{commandId}",
        move |principal: Option<Extension<RequestPrincipal>>,
              headers: HeaderMap,
              request: RequestDirectory,
              path: Path<CommandDeletePath>,
              query: Query<CommandDeleteQuery>| {
            let deleting_v2 = Arc::clone(&deleting_v2);
            async move {
                if let Err(response) = authorize(principal) {
                    return response;
                }
                delete_v2(&deleting_v2, &headers, &request, &path.0, &query.0)
            }
        },
    )?;
    Ok(())
}

fn authorize(principal: Option<Extension<RequestPrincipal>>) -> Result<(), Response> {
    principal.map(|Extension(_)| ()).ok_or_else(unauthorized)
}

async fn list(
    service: &CommandCatalogService,
    _headers: &HeaderMap,
    request: &RequestDirectory,
    query: &CommandListQuery,
) -> Response {
    let directory = directory(query.directory.as_deref(), request);
    let commands = match list_at(service, &directory).await {
        Ok(value) => value,
        Err(error) => return extension_error(error),
    };
    // 默认只列本地的命令；`listAll=true` 时包含插件、内置和兼容来源的命令。
    let list_all = query.list_all.unwrap_or(false);
    let items: Vec<CommandInfo> = commands
        .iter()
        .filter(|command| list_all || is_local(command.summary.scope))
        .map(info)
        .collect();
    Json(items).into_response()
}

async fn list_all(
    service: &CommandCatalogService,
    _headers: &HeaderMap,
    request: &RequestDirectory,
) -> Response {
    // v1 的“全部命令”指已安装的本地命令和市场上的命令；市场功能交付之前
    // 市场列表为空。
    let directory = request.as_path().to_path_buf();
    let commands = match list_at(service, &directory).await {
        Ok(value) => value,
        Err(error) => return extension_error(error),
    };
    let items: Vec<CommandInfo> = commands
        .iter()
        .filter(|command| is_local(command.summary.scope))
        .map(info)
        .collect();
    Json(CommandAllResponse {
        commands: items,
        market_commands: Vec::new(),
    })
    .into_response()
}

fn detail(
    service: &CommandCatalogService,
    _headers: &HeaderMap,
    request: &RequestDirectory,
    name: &str,
) -> Response {
    // `get_at` 已经带回正文，随摘要一起放在 `template` 里返回。
    let directory = request.as_path();
    let command = match service.get_at(name, Some(directory)) {
        Ok(value) => value,
        Err(error) => return extension_error(error),
    };
    Json(info(&command)).into_response()
}

fn delete(
    service: &CommandCatalogService,
    _headers: &HeaderMap,
    request: &RequestDirectory,
    name: &str,
) -> Response {
    let directory = request.as_path();
    // 删除交给目录完成：由它使用资产在磁盘上的原生路径。这里不再把摘要里的
    // `path` 当作文件路径，它是展示字符串，分隔符已被统一成正斜杠，在 Unix 上
    // 拿它当路径用可能指向别处，出现“报告删除成功、原文件仍在”。
    match service.remove_at(name, None, Some(directory)) {
        Ok(true) => Json(CommandRemoveResponse {
            success: true,
            message: format!("command {name} removed"),
        })
        .into_response(),
        // 目录里已经没有这个命令：如实报告未删除，不回执成功。
        Ok(false) => extension_error(ExtensionError::NotFound(name.to_owned())),
        Err(error) => extension_error(error),
    }
}

/// `GET /api/v2/command/all`：v2 的全部命令，包含本地、插件和兼容来源的
/// 命令。契约的回执是数组本身，没有 v1 那层 `{ commands, market_commands }`
/// 包装。
async fn list_all_v2(
    service: &CommandCatalogService,
    _headers: &HeaderMap,
    request: &RequestDirectory,
    query: &CommandListAllQuery,
) -> Response {
    let directory = directory(query.directory.as_deref(), request);
    let commands = match list_at(service, &directory).await {
        Ok(value) => value,
        Err(error) => return extension_error(error),
    };
    let items: Vec<CommandInfo> = commands.iter().map(info).collect();
    Json(items).into_response()
}

/// `GET /api/v2/command/{commandId}/detail`：v2 的命令详情，只返回元数据。
/// 契约把回执定义为可空：命令不存在时返回 `null`。
fn detail_v2(
    service: &CommandCatalogService,
    _headers: &HeaderMap,
    request: &RequestDirectory,
    path: &CommandDetailPath,
    query: &CommandDetailQuery,
) -> Response {
    let directory = directory(query.directory.as_deref(), request);
    let wanted = query.scope.clone().map(|scope| match scope {
        CommandDetailQueryScope::User => ExtensionScope::User,
        CommandDetailQueryScope::Project => ExtensionScope::Project,
    });
    let command = match service.get_at(&path.command_id, Some(&directory)) {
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
        version: command.summary.fields.version.clone(),
    }))
    .into_response()
}

/// `DELETE /api/v2/command/{commandId}`：v2 的删除。与 v1 一样由目录使用
/// 磁盘上的原生路径删除；回执里带上被删除文件的位置。
fn delete_v2(
    service: &CommandCatalogService,
    _headers: &HeaderMap,
    request: &RequestDirectory,
    path: &CommandDeletePath,
    query: &CommandDeleteQuery,
) -> Response {
    let directory = directory(query.directory.as_deref(), request);
    let wanted = query.scope.clone().map(|scope| match scope {
        CommandDeleteQueryScope::User => ExtensionScope::User,
        CommandDeleteQueryScope::Project => ExtensionScope::Project,
    });
    let command = match service.get_at(&path.command_id, Some(&directory)) {
        Ok(value) => value,
        Err(error) => return extension_error(error),
    };
    if wanted.is_some_and(|scope| scope != command.summary.scope) {
        return extension_error(ExtensionError::NotFound(path.command_id.clone()));
    }
    // 给出作用域时只删除该作用域里的那一份，不回退到另一个作用域的副本。
    match service.remove_at(
        &path.command_id,
        wanted.or(Some(command.summary.scope)),
        Some(&directory),
    ) {
        Ok(true) => Json(CommandDeleteResponse {
            path: command.summary.path.clone(),
        })
        .into_response(),
        // 目录里已经没有这个命令：如实报告未删除，不回执成功。
        Ok(false) => extension_error(ExtensionError::NotFound(path.command_id.clone())),
        Err(error) => extension_error(error),
    }
}

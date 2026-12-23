//! 技能的 HTTP 边界，与 `core-openapi/src/v1/skill` 和 `v2/skill` 中的 OpenAPI
//! 契约对齐；两个版本声明的是同一组操作，这里由同一批处理函数提供服务：
//!
//! GET    /api/v{1,2}/skill              列表（query: directory, workspace, includeBundled）
//! GET    /api/v{1,2}/skill/exists?id=   是否存在（isProject 指定只查项目级或用户级）
//! POST   /api/v{1,2}/skill/enable       body { id, state? }
//! POST   /api/v{1,2}/skill/disable      body { id }
//! DELETE /api/v{1,2}/skill              body { id, scope? }
//! POST   /api/v{1,2}/skill/validate     body { filePath }
//! GET    /api/v1/skill/detail?id=       详情（正文超过 80 行 / 5000 字符时截断）
//! GET    /api/v2/skill/{name}           详情，形状按 v2 契约的 `SkillDetailResponse`
//!
//! 资产通过 query 或 body 中的 `id` 定位；v2 的详情是例外，名称在路径里。
//!
//! 项目级的技能随工作目录变化。处理函数从请求的 `directory` 参数或请求头
//! 取得工作目录（见 `RequestDirectory`），并把它交给技能目录；没有给出时
//! 使用进程的当前工作目录。
//!
//! 命令的接口由 `command` 模块实现，它们在未挂载时的路由声明与技能的声明
//! 合在下面同一份 [`HTTP_ROUTES`] 里。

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
use core_wire::requests::skill::{SkillGetPath, SkillGetQuery, SkillGetQueryScope};
use core_wire::responses::skill::{SkillDetailData, SkillDetailDataScope, SkillDetailResponse};
use extension_management_contracts::extensions::{SkillDetail, SkillDetailQuery};
use extension_management_contracts::requests::skill::{
    SkillDisableRequest, SkillEnableRequest, SkillEnableRequestState, SkillExistsQuery,
    SkillListQuery, SkillRemoveRequest, SkillRemoveRequestScope, SkillValidateRequest,
};
use extension_management_contracts::responses::skill::{
    SkillDisableResponse, SkillEnableResponse, SkillExistsResponse, SkillExistsResponseData,
    SkillInfo, SkillInfoSkillState, SkillInfoSource, SkillRemoveResponse, SkillValidateResponse,
    SkillValidationError,
};
use skill_command_contracts::{ExtensionScope, SkillCatalogService, SkillState};
use std::{io, path::PathBuf, sync::Arc};

/// 设计规定的详情截断阈值。
const DETAIL_LINE_LIMIT: usize = 80;
const DETAIL_CHAR_LIMIT: usize = 5000;

/// 技能接口和命令接口在未挂载时仍然对外声明，返回与迁移前一致的 503。
///
/// 命令接口的声明排在技能接口之后，与合并前宿主路由表里“技能插件、命令
/// 插件”的先后顺序一致；提示文字也保持不变。
pub const HTTP_ROUTES: &[DeclaredRoute] = &[
    DeclaredRoute {
        method: Method::GET,
        path: "/api/v1/skill",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "skill catalogue is not mounted",
    },
    DeclaredRoute {
        method: Method::GET,
        path: "/api/v2/skill",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "skill catalogue is not mounted",
    },
    DeclaredRoute {
        method: Method::GET,
        path: "/api/v1/skill/exists",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "skill catalogue is not mounted",
    },
    DeclaredRoute {
        method: Method::GET,
        path: "/api/v2/skill/exists",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "skill catalogue is not mounted",
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v1/skill/enable",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "skill catalogue is not mounted",
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v2/skill/enable",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "skill catalogue is not mounted",
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v1/skill/disable",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "skill catalogue is not mounted",
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v2/skill/disable",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "skill catalogue is not mounted",
    },
    DeclaredRoute {
        method: Method::DELETE,
        path: "/api/v1/skill",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "skill catalogue is not mounted",
    },
    DeclaredRoute {
        method: Method::DELETE,
        path: "/api/v2/skill",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "skill catalogue is not mounted",
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v1/skill/validate",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "skill catalogue is not mounted",
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v2/skill/validate",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "skill catalogue is not mounted",
    },
    DeclaredRoute {
        method: Method::GET,
        path: "/api/v1/skill/detail",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "skill catalogue is not mounted",
    },
    DeclaredRoute {
        method: Method::GET,
        path: "/api/v2/skill/{name}",
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "skill catalogue is not mounted",
    },
    // 以下是命令接口，处理函数在 `command::http`。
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

fn extension_error(error: skill_command_contracts::ExtensionError) -> Response {
    use skill_command_contracts::ExtensionError;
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

/// 这次请求对应的工作目录：请求体或查询参数中的 `directory` 优先，其次是
/// 中间件从请求头或查询参数中解析出的目录。
fn directory(explicit: Option<&str>, request: &RequestDirectory) -> PathBuf {
    match explicit.map(str::trim) {
        Some(directory) if !directory.is_empty() => PathBuf::from(directory),
        _ => request.as_path().to_path_buf(),
    }
}

fn state_of(state: SkillState) -> SkillInfoSkillState {
    match state {
        SkillState::On => SkillInfoSkillState::On,
        SkillState::NameOnly => SkillInfoSkillState::NameOnly,
        SkillState::UserOnly => SkillInfoSkillState::UserOnly,
        SkillState::Off => SkillInfoSkillState::Off,
    }
}

fn source_of(scope: ExtensionScope) -> SkillInfoSource {
    use skill_command_contracts::CompatSource;
    match scope {
        ExtensionScope::Compat(CompatSource::Claude) => SkillInfoSource::Claude,
        ExtensionScope::Compat(CompatSource::Agents) => SkillInfoSource::Agents,
        // 规范没有为 OpenCode、插件和内置来源定义单独的取值，它们都作为技能返回。
        _ => SkillInfoSource::Skill,
    }
}

/// 把目录摘要投影为线协议形状。`content` 只在详情视图中填充；
/// 列表视图中省略。
fn info(summary: &skill_command_contracts::SkillSummary, content: Option<String>) -> SkillInfo {
    SkillInfo {
        name: summary.name.clone(),
        description: Some(summary.description.clone()),
        location: summary.path.clone(),
        content: content.unwrap_or_default(),
        user_invocable: Some(summary.fields.policy.user_invocable),
        source: Some(source_of(summary.scope)),
        scope: Some(summary.scope.as_str().to_owned()),
        enabled: Some(summary.enabled()),
        skill_state: Some(state_of(summary.state)),
        plugin_name: None,
    }
}

/// 为当前代次登记技能的两个版本接口。
pub(crate) fn register(
    ctx: &cordis_plugin_sdk::PluginRunContext,
    registrar: &HttpRegistrar,
    catalog: Arc<SkillCatalogService>,
) -> io::Result<()> {
    for prefix in ["/api/v1", "/api/v2"] {
        let listing = Arc::clone(&catalog);
        registrar.register(
            ctx,
            Method::GET,
            &format!("{prefix}/skill"),
            move |principal: Option<Extension<RequestPrincipal>>,
                  headers: HeaderMap,
                  request: RequestDirectory,
                  query: Query<SkillListQuery>| {
                let listing = Arc::clone(&listing);
                async move {
                    if let Err(response) = authorize(principal) {
                        return response;
                    }
                    list(&listing, &headers, &request, &query.0).await
                }
            },
        )?;

        let checking = Arc::clone(&catalog);
        registrar.register(
            ctx,
            Method::GET,
            &format!("{prefix}/skill/exists"),
            move |principal: Option<Extension<RequestPrincipal>>,
                  headers: HeaderMap,
                  request: RequestDirectory,
                  uri: axum::http::Uri,
                  query: Result<Query<SkillExistsQuery>, Response>| {
                let checking = Arc::clone(&checking);
                async move {
                    if let Err(response) = authorize(principal) {
                        return response;
                    }
                    match query {
                        Ok(Query(query)) => exists(&checking, &headers, &request, &query),
                        // SDK 要求 id 必填，缺失时仍返回原有的技能字段错误。
                        Err(_) if missing_id(&uri) => required("id"),
                        Err(response) => response,
                    }
                }
            },
        )?;

        let enabling = Arc::clone(&catalog);
        registrar.register(
            ctx,
            Method::POST,
            &format!("{prefix}/skill/enable"),
            move |principal: Option<Extension<RequestPrincipal>>,
                  headers: HeaderMap,
                  request_dir: RequestDirectory,
                  body: Option<Json<SkillEnableRequest>>| {
                let enabling = Arc::clone(&enabling);
                async move {
                    if let Err(response) = authorize(principal) {
                        return response;
                    }
                    enable(&enabling, &headers, &request_dir, body).await
                }
            },
        )?;

        let disabling = Arc::clone(&catalog);
        registrar.register(
            ctx,
            Method::POST,
            &format!("{prefix}/skill/disable"),
            move |principal: Option<Extension<RequestPrincipal>>,
                  headers: HeaderMap,
                  request_dir: RequestDirectory,
                  body: Option<Json<SkillDisableRequest>>| {
                let disabling = Arc::clone(&disabling);
                async move {
                    if let Err(response) = authorize(principal) {
                        return response;
                    }
                    disable(&disabling, &headers, &request_dir, body).await
                }
            },
        )?;

        let deleting = Arc::clone(&catalog);
        registrar.register(
            ctx,
            Method::DELETE,
            &format!("{prefix}/skill"),
            move |principal: Option<Extension<RequestPrincipal>>,
                  headers: HeaderMap,
                  request_dir: RequestDirectory,
                  body: Option<Json<SkillRemoveRequest>>| {
                let deleting = Arc::clone(&deleting);
                async move {
                    if let Err(response) = authorize(principal) {
                        return response;
                    }
                    delete(&deleting, &headers, &request_dir, body).await
                }
            },
        )?;

        let validating = Arc::clone(&catalog);
        registrar.register(
            ctx,
            Method::POST,
            &format!("{prefix}/skill/validate"),
            move |principal: Option<Extension<RequestPrincipal>>,
                  headers: HeaderMap,
                  body: Option<Json<SkillValidateRequest>>| {
                let validating = Arc::clone(&validating);
                async move {
                    if let Err(response) = authorize(principal) {
                        return response;
                    }
                    validate(&validating, &headers, body).await
                }
            },
        )?;
    }

    let detail_v1 = Arc::clone(&catalog);
    registrar.register(
        ctx,
        Method::GET,
        "/api/v1/skill/detail",
        move |principal: Option<Extension<RequestPrincipal>>,
              request: RequestDirectory,
              Query(location): Query<DetailDirectory>,
              uri: axum::http::Uri,
              query: Result<Query<SkillDetailQuery>, Response>| {
            let detail_v1 = Arc::clone(&detail_v1);
            async move {
                // 旧入口缺少 id 时仍以空字符串查询，保留目录服务的错误响应。
                let query = match query {
                    Ok(Query(query)) => query,
                    Err(_) if missing_id(&uri) => SkillDetailQuery { id: String::new() },
                    Err(response) => return response,
                };
                if let Err(response) = authorize(principal) {
                    return response;
                }
                let directory = directory(location.directory.as_deref(), &request);
                detail(&detail_v1, &query, &directory).await
            }
        },
    )?;

    let detailing_v2 = Arc::clone(&catalog);
    registrar.register(
        ctx,
        Method::GET,
        "/api/v2/skill/{name}",
        move |principal: Option<Extension<RequestPrincipal>>,
              headers: HeaderMap,
              request: RequestDirectory,
              path: Path<SkillGetPath>,
              query: Query<SkillGetQuery>| {
            let detailing_v2 = Arc::clone(&detailing_v2);
            async move {
                if let Err(response) = authorize(principal) {
                    return response;
                }
                detail_v2(&detailing_v2, &headers, &request, &path.0, &query.0).await
            }
        },
    )?;
    Ok(())
}

fn authorize(principal: Option<Extension<RequestPrincipal>>) -> Result<(), Response> {
    principal.map(|Extension(_)| ()).ok_or_else(unauthorized)
}

async fn list(
    service: &SkillCatalogService,
    _headers: &HeaderMap,
    request: &RequestDirectory,
    query: &SkillListQuery,
) -> Response {
    let directory = directory(query.directory.as_deref(), request);
    let skills = match service.list_at(Some(&directory)) {
        Ok(value) => value,
        Err(error) => return extension_error(error),
    };
    // 内置技能默认不列出；调用方用 `includeBundled` 明确要求时才包含。
    let include_bundled = query.include_bundled.unwrap_or(false);
    let items: Vec<SkillInfo> = skills
        .iter()
        .filter(|skill| include_bundled || skill.scope != ExtensionScope::Builtin)
        .map(|skill| info(skill, None))
        .collect();
    Json(items).into_response()
}

fn required(field: &str) -> Response {
    ApiError::validation_error(
        "skill.invalid_request",
        field,
        &format!("{field} is required"),
        &[],
    )
    .into_response()
}

fn exists(
    service: &SkillCatalogService,
    _headers: &HeaderMap,
    request: &RequestDirectory,
    query: &SkillExistsQuery,
) -> Response {
    if query.id.trim().is_empty() {
        return required("id");
    }
    let directory = directory(query.directory.as_deref(), request);
    // 调用方指明作用域时只查该作用域：项目级和用户级可以各有一份同名技能，
    // “用户级有没有”不能用它“项目级有没有”来回答。
    let is_exist = match query.is_project {
        Some(project) => service
            .get_in_scope_at(
                &query.id,
                if project {
                    ExtensionScope::Project
                } else {
                    ExtensionScope::User
                },
                Some(&directory),
            )
            .is_ok(),
        None => service.get_at(&query.id, Some(&directory)).is_ok(),
    };
    Json(SkillExistsResponse {
        success: true,
        message: None,
        data: SkillExistsResponseData { is_exist },
    })
    .into_response()
}

fn scope_from_wire(scope: SkillGetQueryScope) -> ExtensionScope {
    use skill_command_contracts::PluginScope;
    match scope {
        SkillGetQueryScope::User => ExtensionScope::User,
        SkillGetQueryScope::Additional => ExtensionScope::Additional,
        SkillGetQueryScope::Project => ExtensionScope::Project,
        SkillGetQueryScope::UserPlugin => ExtensionScope::Plugin(PluginScope::User),
        SkillGetQueryScope::ProjectPlugin => ExtensionScope::Plugin(PluginScope::Project),
        SkillGetQueryScope::LocalPlugin => ExtensionScope::Plugin(PluginScope::Local),
    }
}

fn scope_to_wire(scope: ExtensionScope) -> SkillDetailDataScope {
    use skill_command_contracts::{CompatSource, PluginScope};
    match scope {
        ExtensionScope::Additional => SkillDetailDataScope::Additional,
        ExtensionScope::Project => SkillDetailDataScope::Project,
        ExtensionScope::Plugin(PluginScope::User) => SkillDetailDataScope::UserPlugin,
        ExtensionScope::Plugin(PluginScope::Project) => SkillDetailDataScope::ProjectPlugin,
        ExtensionScope::Plugin(PluginScope::Local) | ExtensionScope::Local => {
            SkillDetailDataScope::LocalPlugin
        }
        // 规范没有为内置来源和 OpenCode 兼容来源定义取值，按用户级返回。
        ExtensionScope::User
        | ExtensionScope::Builtin
        | ExtensionScope::Compat(CompatSource::OpenCode)
        | ExtensionScope::Compat(CompatSource::Claude)
        | ExtensionScope::Compat(CompatSource::Agents) => SkillDetailDataScope::User,
    }
}

/// `GET /api/v2/skill/{name}`：v2 的详情。与 v1 的详情读取同一份数据，
/// 回执的形状按 v2 契约：`{ success, message, data }`。技能不存在时返回 404。
/// 给出 `scope` 时只在该作用域中查找，不做同名裁决。
async fn detail_v2(
    service: &SkillCatalogService,
    _headers: &HeaderMap,
    request: &RequestDirectory,
    path: &SkillGetPath,
    query: &SkillGetQuery,
) -> Response {
    let directory = directory(None, request);
    let skill = match query.scope.clone() {
        Some(scope) => {
            service.get_in_scope_at(&path.name, scope_from_wire(scope), Some(&directory))
        }
        None => service.get_at(&path.name, Some(&directory)),
    };
    let skill = match skill {
        Ok(value) => value,
        Err(error) => return extension_error(error),
    };
    // `pluginName` 和 `location` 用来在插件技能之间精确定位；文件型技能没有
    // 插件名，给出插件名时不会匹配。
    if query
        .plugin_name
        .as_deref()
        .is_some_and(|plugin| !plugin.is_empty())
    {
        return extension_error(skill_command_contracts::ExtensionError::NotFound(
            path.name.clone(),
        ));
    }
    if let Some(location) = query.location.as_deref()
        && !location.is_empty()
        && location != skill.summary.path
    {
        return extension_error(skill_command_contracts::ExtensionError::NotFound(
            path.name.clone(),
        ));
    }
    let (content, truncated) = truncate(&skill.content);
    Json(SkillDetailResponse {
        success: true,
        message: format!("skill {} detail", path.name),
        data: SkillDetailData {
            id: skill.summary.name.clone(),
            description: skill.summary.description.clone(),
            scope: scope_to_wire(skill.summary.scope),
            // 文件型技能不属于任何插件。
            plugin_name: String::new(),
            location: skill.summary.path.clone(),
            content,
            truncated,
            original_lines: skill.content.lines().count() as f64,
            original_chars: skill.content.chars().count() as f64,
        },
    })
    .into_response()
}

#[derive(serde::Deserialize)]
struct DetailDirectory {
    directory: Option<String>,
}

fn missing_id(uri: &axum::http::Uri) -> bool {
    Query::<std::collections::HashMap<String, String>>::try_from_uri(uri)
        .is_ok_and(|params| !params.contains_key("id"))
}

async fn detail(
    service: &SkillCatalogService,
    query: &SkillDetailQuery,
    directory: &std::path::Path,
) -> Response {
    let skill = match service.get_at(&query.id, Some(directory)) {
        Ok(value) => value,
        Err(error) => return extension_error(error),
    };
    let original_lines = skill.content.lines().count() as u64;
    let original_chars = skill.content.chars().count() as u64;
    let (content, truncated) = truncate(&skill.content);
    Json(SkillDetail {
        info: info(&skill.summary, Some(content.clone())),
        content,
        truncated,
        original_lines,
        original_chars,
    })
    .into_response()
}

/// 按设计先按行、再按字符截断，并报告是否发生了截断。
///
/// 返回的始终是原文或原文的前缀，不重新拼接各行。用 `lines()` 拆开再用 LF
/// 拼回去会改写正文：其中的 CRLF 变成 LF，末尾的换行也会丢失，而响应仍然
/// 报告 `truncated: false`，调用方拿到的内容与磁盘上的并不一致。这里只在
/// 原文上推进偏移量，到达上限时在原文上截断。
fn truncate(content: &str) -> (String, bool) {
    // `offset` 是已经接受的字节长度；`chars` 是这部分包含的字符数。
    let mut offset = 0;
    let mut chars = 0;
    for (lines, line) in content.split_inclusive('\n').enumerate() {
        // 行数上限：第 81 行起不再接受。
        if lines >= DETAIL_LINE_LIMIT {
            return (content[..offset].to_owned(), true);
        }
        // 这一行连同它的换行符。
        let line_chars = line.chars().count();
        if chars + line_chars > DETAIL_CHAR_LIMIT {
            // 这一行放不下：在它内部按字符边界截取还能放下的部分。
            // 直接返回到上一行末尾为止的内容是不够的，第一行就超长时
            // 那样会返回空正文，整份内容都丢失。
            let room = DETAIL_CHAR_LIMIT - chars;
            let cut = line
                .char_indices()
                .nth(room)
                .map_or(line.len(), |(index, _)| index);
            return (content[..offset + cut].to_owned(), true);
        }
        offset += line.len();
        chars += line_chars;
    }
    (content.to_owned(), false)
}

async fn enable(
    service: &SkillCatalogService,
    _headers: &HeaderMap,
    request_dir: &RequestDirectory,
    body: Option<Json<SkillEnableRequest>>,
) -> Response {
    let Some(Json(request)) = body else {
        return required("id");
    };
    if request.id.trim().is_empty() {
        return required("id");
    }
    // `state` 省略时恢复为完全启用；给出时使用设计的中间状态。
    let skill_state = match request.state {
        None => SkillState::On,
        Some(SkillEnableRequestState::NameOnly) => SkillState::NameOnly,
        Some(SkillEnableRequestState::UserOnly) => SkillState::UserOnly,
    };
    let directory = directory(request.directory.as_deref(), request_dir);
    set_state(service, &request.id, skill_state, &directory)
}

async fn disable(
    service: &SkillCatalogService,
    _headers: &HeaderMap,
    request_dir: &RequestDirectory,
    body: Option<Json<SkillDisableRequest>>,
) -> Response {
    let Some(Json(request)) = body else {
        return required("id");
    };
    if request.id.trim().is_empty() {
        return required("id");
    }
    let directory = directory(request.directory.as_deref(), request_dir);
    set_state(service, &request.id, SkillState::Off, &directory)
}

fn set_state(
    service: &SkillCatalogService,
    id: &str,
    state: SkillState,
    directory: &std::path::Path,
) -> Response {
    match service.set_state_at(id, state, Some(directory)) {
        Ok(_) => state_receipt(id, state, true),
        // 技能不存在（包括没有安装）时回答 200 和 `success: false`，不用 404：启用、
        // 禁用和删除这三个接口的响应类型用 `success` 表达“目标不存在”，契约只
        // 登记了 200（问题 #85）。对同一个技能重复操作时也是 200。
        Err(skill_command_contracts::ExtensionError::NotFound(_)) => {
            state_receipt(id, state, false)
        }
        Err(error) => extension_error(error),
    }
}

/// 启用和禁用的回执。`success` 为 `false` 表示技能不存在，这时说明文字里带有
/// `not found`。
fn state_receipt(id: &str, state: SkillState, success: bool) -> Response {
    let message = if success {
        if state == SkillState::Off {
            format!("skill {id} disabled")
        } else {
            format!("skill {} set to {}", id, state.as_str())
        }
    } else {
        format!("skill {id} not found")
    };
    if state == SkillState::Off {
        Json(SkillDisableResponse { success, message }).into_response()
    } else {
        Json(SkillEnableResponse { success, message }).into_response()
    }
}

async fn delete(
    service: &SkillCatalogService,
    _headers: &HeaderMap,
    request_dir: &RequestDirectory,
    body: Option<Json<SkillRemoveRequest>>,
) -> Response {
    let Some(Json(request)) = body else {
        return required("id");
    };
    if request.id.trim().is_empty() {
        return required("id");
    }
    let directory = directory(request.directory.as_deref(), request_dir);
    // 请求指定了作用域时，必须删除该作用域里的那一份。按名称查询得到的是
    // 同名裁决后的胜出者（项目级覆盖用户级），用它来删除会让“删除用户级技能”
    // 实际删掉项目级的副本。该作用域里没有同名资产时拒绝删除，不回退到别的作用域。
    //
    // 删除交给目录完成：由它使用资产在磁盘上的原生路径。这里不再把摘要里的
    // `path` 当作文件路径，它是展示字符串，分隔符已被统一成正斜杠，在 Unix 上
    // 拿它当路径用可能指向别处，出现“报告删除成功、原文件仍在”。
    let scope = match request.scope {
        Some(SkillRemoveRequestScope::User) => Some(ExtensionScope::User),
        Some(SkillRemoveRequestScope::Project) => Some(ExtensionScope::Project),
        Some(SkillRemoveRequestScope::Additional) => Some(ExtensionScope::Additional),
        None => None,
    };
    let removed = match scope {
        Some(scope) => service.remove_in_scope_at(&request.id, scope, Some(&directory)),
        // 未指定作用域：删除同名裁决后的胜出者，所以要先确定它在哪个作用域。
        None => match service.get_at(&request.id, Some(&directory)) {
            Ok(skill) => {
                service.remove_in_scope_at(&request.id, skill.summary.scope, Some(&directory))
            }
            Err(error) => Err(error),
        },
    };
    match removed {
        Ok(true) => Json(SkillRemoveResponse {
            success: true,
            message: format!("skill {} removed", request.id),
        })
        .into_response(),
        // 目录里没有这个技能（包括已经删除过，或者指定的作用域里没有这一份）：
        // 按契约回答 200 和 `success: false`，说明文字里带有 `not found`，不回执
        // 成功（问题 #85）。所以重复删除也是 200。
        Ok(false) | Err(skill_command_contracts::ExtensionError::NotFound(_)) => {
            Json(SkillRemoveResponse {
                success: false,
                message: format!("skill {} not found", request.id),
            })
            .into_response()
        }
        Err(error) => extension_error(error),
    }
}

async fn validate(
    _service: &SkillCatalogService,
    _headers: &HeaderMap,
    body: Option<Json<SkillValidateRequest>>,
) -> Response {
    let Some(Json(request)) = body else {
        return required("filePath");
    };
    if request.file_path.trim().is_empty() {
        return required("filePath");
    }
    // 读取和解析放到阻塞线程池：`filePath` 指向的是用户选择的任意文件，
    // 同步读会占住处理请求的执行线程。读取本身由校验器限制在 64 KiB 以内，
    // 所以不会按文件大小分配内存。
    let file_path = request.file_path;
    let loaded = tokio::task::spawn_blocking(move || {
        codeagent_extension_assets::validate_skill_file(std::path::Path::new(&file_path))
    })
    .await;
    let errors = match loaded {
        // 阻塞任务 panic 或被取消：按内部错误处理，不把请求挂死。
        Err(error) => return ApiError::internal(error.to_string()).into_response(),
        Ok(Err(codeagent_extension_assets::AssetError::Io(error)))
            if error.kind() == std::io::ErrorKind::NotFound =>
        {
            return ApiError::not_found("skill.not_found", "Skill file not found").into_response();
        }
        Ok(Err(error)) => vec![SkillValidationError {
            field: "path".into(),
            line: None,
            message: format!("cannot read skill file: {error}"),
            suggestion: Some(error.reason().to_owned()),
        }],
        Ok(Ok(report)) => report
            .issues
            .into_iter()
            .map(|issue| SkillValidationError {
                field: issue.field,
                line: issue.line.map(|line| line as f64),
                message: issue.message,
                suggestion: issue.suggestion.map(str::to_owned),
            })
            .collect(),
    };
    Json(SkillValidateResponse {
        valid: errors.is_empty(),
        errors,
    })
    .into_response()
}

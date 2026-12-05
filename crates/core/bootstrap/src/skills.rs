//! 技能的 HTTP 边界，与 `core-openapi/src/v1/skill` 和 `v2/skill` 中的 OpenAPI
//! 契约对齐；两个版本声明的是同一组操作，这里由同一批处理函数提供服务：
//!
//! GET    /api/v{1,2}/skill              列表（query: directory, workspace, include_bundled）
//! GET    /api/v{1,2}/skill/exists?id=   是否存在（isProject 指定只查项目级或用户级）
//! POST   /api/v{1,2}/skill/add          新建一个空技能
//! POST   /api/v{1,2}/skill/enable       body { id, state? }
//! POST   /api/v{1,2}/skill/disable      body { id }
//! DELETE /api/v{1,2}/skill              body { id }
//! POST   /api/v{1,2}/skill/validate     body { file_path }
//! GET    /api/v1/skill/detail?id=       详情（正文超过 80 行 / 5000 字符时截断）
//!
//! 资产通过 query 或 body 中的 `id` 定位，从不出现在路径里。

use crate::models::{ErrorResponse, RequestIdentity, ServerState};
use axum::{
    Json,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use codeagent_extension_assets::{DEFAULT_MAX_FILE_BYTES, read_frontmatter_file};
use extension_management_contracts::extensions::{SkillDetail, SkillDetailResponse200};
use extension_management_contracts::requests::skill::{
    SkillAddRequest, SkillAddRequestScope, SkillDisableRequest, SkillEnableRequest,
    SkillEnableRequestState, SkillListQuery, SkillRemoveRequest, SkillRemoveRequestScope,
    SkillValidateRequest,
};
use extension_management_contracts::responses::skill::{
    SkillAddResponse, SkillExistsResponse, SkillExistsResponseData, SkillInfo, SkillInfoSkillState,
    SkillInfoSource, SkillValidateResponse, SkillValidationError,
};
use skill_command_contracts::{ExtensionError, ExtensionScope, SkillSummary};

/// 设计规定的详情截断阈值。
const DETAIL_LINE_LIMIT: usize = 80;
const DETAIL_CHAR_LIMIT: usize = 5000;

fn unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(ErrorResponse::new(
            "unavailable",
            "skill catalogue is not mounted",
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

/// enable / disable / remove 共用的回执形状：`{ success, message }`。
fn receipt(success: bool, message: impl Into<String>) -> Response {
    let message = message.into();
    let body = serde_json::json!({ "success": success, "message": message });
    (StatusCode::OK, Json(body)).into_response()
}

fn skill_state(enabled: bool) -> SkillInfoSkillState {
    if enabled {
        SkillInfoSkillState::On
    } else {
        SkillInfoSkillState::Off
    }
}

fn source_of(scope: ExtensionScope) -> SkillInfoSource {
    match scope {
        // 用户根或项目根下的文件型技能即为原生技能。
        ExtensionScope::User | ExtensionScope::Project => SkillInfoSource::Skill,
    }
}

/// 把目录摘要投影为线协议形状。`content` 只在详情视图中填充；
/// 列表视图中省略。
fn info(summary: &SkillSummary, content: Option<String>) -> SkillInfo {
    SkillInfo {
        name: summary.name.clone(),
        description: Some(summary.description.clone()),
        location: summary.path.clone(),
        content: content.unwrap_or_default(),
        user_invocable: Some(true),
        source: Some(source_of(summary.scope)),
        scope: Some(summary.scope.to_string()),
        enabled: Some(summary.enabled),
        skill_state: Some(skill_state(summary.enabled)),
        plugin_name: None,
    }
}

pub(crate) async fn list(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Query(_query): Query<SkillListQuery>,
) -> Response {
    if require_read(&state, &headers).is_none() {
        return unauthorized();
    }
    let Some(service) = state.managed_skills.clone() else {
        return unavailable();
    };
    let skills = match service.list() {
        Ok(value) => value,
        Err(error) => return extension_error(error),
    };
    let items: Vec<SkillInfo> = skills.iter().map(|s| info(s, None)).collect();
    Json(items).into_response()
}

pub(crate) async fn exists(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Query(query): Query<SkillExistsQueryParams>,
) -> Response {
    if require_read(&state, &headers).is_none() {
        return unauthorized();
    }
    let Some(service) = state.managed_skills.clone() else {
        return unavailable();
    };
    // 调用方指明作用域时只查该作用域：项目级和用户级可以各有一份同名技能，
    // “用户级有没有”不能用它“项目级有没有”来回答。
    let is_exist = match query.is_project {
        Some(project) => service
            .get_in_scope(
                &query.id,
                if project {
                    ExtensionScope::Project
                } else {
                    ExtensionScope::User
                },
            )
            .is_ok(),
        None => service.get(&query.id).is_ok(),
    };
    Json(SkillExistsResponse {
        success: true,
        message: None,
        data: SkillExistsResponseData { is_exist },
    })
    .into_response()
}

#[derive(serde::Deserialize)]
pub(crate) struct SkillExistsQueryParams {
    #[serde(default)]
    pub id: String,
    /// 只检查项目级（`true`）或用户级（`false`）；缺省时两个作用域都算。
    #[serde(default, rename = "isProject")]
    pub is_project: Option<bool>,
}

/// `POST /skill/add`：在指定的作用域里新建一个空技能。
///
/// 请求里只有名称、版本和作用域，没有正文，所以新建的是一份带最小
/// frontmatter 的 `SKILL.md`，正文留待补充。同名技能已经存在而不允许覆盖时
/// 不改动任何文件，回执 `success: false` 并说明原因。
pub(crate) async fn add(
    State(state): State<ServerState>,
    headers: HeaderMap,
    body: Option<Json<SkillAddRequest>>,
) -> Response {
    // 新建技能会写入磁盘，与删除一样属于写操作：要求 write 作用域的 token。
    if state
        .identify(&headers, crate::device_credentials::TokenScope::Write)
        .is_none()
    {
        return unauthorized();
    }
    let Some(Json(request)) = body else {
        return refused("id is required");
    };
    let Some(service) = state.managed_skills.clone() else {
        return unavailable();
    };
    // 没有指定作用域时新建到用户级：它对所有项目都可用，也不会改动项目目录。
    let scope = match request.scope {
        Some(SkillAddRequestScope::Project) => ExtensionScope::Project,
        _ => ExtensionScope::User,
    };
    let overwrite = request.is_over_write.unwrap_or(false);
    let added = service.add_in_scope(&request.id, scope, overwrite);
    match added {
        Ok(true) => Json(SkillAddResponse {
            success: true,
            message: Some(format!("skill {} added", request.id)),
            version: request.version.clone(),
        })
        .into_response(),
        Ok(false) => refused(&format!(
            "skill {} already exists; set isOverWrite to replace it",
            request.id
        )),
        Err(error) => extension_error(error),
    }
}

/// 没有做任何改动的回执：`success: false` 加原因。
fn refused(message: &str) -> Response {
    Json(SkillAddResponse {
        success: false,
        message: Some(message.to_owned()),
        version: None,
    })
    .into_response()
}

pub(crate) async fn detail(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Query(query): Query<SkillDetailQueryParams>,
) -> Response {
    if require_read(&state, &headers).is_none() {
        return unauthorized();
    }
    let Some(service) = state.managed_skills.clone() else {
        return unavailable();
    };
    let skill = match service.get(&query.id) {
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

#[derive(serde::Deserialize)]
pub(crate) struct SkillDetailQueryParams {
    #[serde(default)]
    pub id: String,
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

pub(crate) async fn enable(
    State(state): State<ServerState>,
    headers: HeaderMap,
    body: Option<Json<SkillEnableRequest>>,
) -> Response {
    // 启用和禁用会修改持久化状态，与删除一样属于写操作：要求 write 作用域的 token。
    if state
        .identify(&headers, crate::device_credentials::TokenScope::Write)
        .is_none()
    {
        return unauthorized();
    }
    let Some(Json(request)) = body else {
        return receipt(false, "id is required");
    };
    // 本次交付只建模开/关两种状态。规范里定义的受限状态（`name-only`、
    // `user-only`）尚未实现：收到这类请求必须明确拒绝。把它们当作完全启用并
    // 回执成功，会让调用方以为限制已经生效，而技能实际上被完整启用了。
    if let Some(state) = &request.state {
        let (name, hint) = match state {
            SkillEnableRequestState::NameOnly => ("name-only", "the skill will be fully enabled"),
            SkillEnableRequestState::UserOnly => ("user-only", "project-level skills stay enabled"),
        };
        return (
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse::new(
                "validation",
                format!(
                    "skill state \"{name}\" is not supported yet; omit \"state\" to enable ({hint})"
                ),
                false,
            )),
        )
            .into_response();
    }
    set_enabled(state, request.id, true).await
}

pub(crate) async fn disable(
    State(state): State<ServerState>,
    headers: HeaderMap,
    body: Option<Json<SkillDisableRequest>>,
) -> Response {
    // 同上：禁用也是写操作。
    if state
        .identify(&headers, crate::device_credentials::TokenScope::Write)
        .is_none()
    {
        return unauthorized();
    }
    let Some(Json(request)) = body else {
        return receipt(false, "id is required");
    };
    set_enabled(state, request.id, false).await
}

async fn set_enabled(state: ServerState, id: String, enabled: bool) -> Response {
    let Some(service) = state.managed_skills.clone() else {
        return unavailable();
    };
    match service.set_enabled(&id, enabled) {
        Ok(_) => receipt(
            true,
            format!(
                "skill {id} {}",
                if enabled { "enabled" } else { "disabled" }
            ),
        ),
        Err(error) => extension_error(error),
    }
}

pub(crate) async fn delete(
    State(state): State<ServerState>,
    headers: HeaderMap,
    body: Option<Json<SkillRemoveRequest>>,
) -> Response {
    // 删除属于写操作：要求 write 作用域的 token。
    if state
        .identify(&headers, crate::device_credentials::TokenScope::Write)
        .is_none()
    {
        return unauthorized();
    }
    let Some(Json(request)) = body else {
        return receipt(false, "id is required");
    };
    let Some(service) = state.managed_skills.clone() else {
        return unavailable();
    };
    // 请求指定了作用域时，必须删除该作用域里的那一份。按名称查询得到的是
    // 同名裁决后的胜出者（项目级覆盖用户级），用它来删除会让“删除用户级技能”
    // 实际删掉项目级的副本。该作用域里没有同名资产时拒绝删除，不回退到别的作用域。
    //
    // 删除交给目录完成：由它使用资产在磁盘上的原生路径。这里不再把摘要里的
    // `path` 当作文件路径，它是展示字符串，分隔符已被统一成正斜杠，在 Unix 上
    // 拿它当路径用可能指向别处，出现“报告删除成功、原文件仍在”。
    let removed = match request.scope {
        Some(SkillRemoveRequestScope::User) => {
            service.remove_in_scope(&request.id, ExtensionScope::User)
        }
        Some(SkillRemoveRequestScope::Project) => {
            service.remove_in_scope(&request.id, ExtensionScope::Project)
        }
        // 额外目录的作用域不在本次交付范围内；明确拒绝，不猜测删除目标。
        Some(SkillRemoveRequestScope::Additional) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(ErrorResponse::new(
                    "validation",
                    "scope \"additional\" is not supported; use \"user\" or \"project\"",
                    false,
                )),
            )
                .into_response();
        }
        // 未指定作用域：删除同名裁决后的胜出者，所以要先确定它在哪个作用域。
        None => match service.get(&request.id) {
            Ok(skill) => service.remove_in_scope(&request.id, skill.summary.scope),
            Err(error) => Err(error),
        },
    };
    match removed {
        Ok(true) => receipt(true, format!("skill {} removed", request.id)),
        // 目录里已经没有这个技能：如实报告未删除，不回执成功。
        Ok(false) => extension_error(ExtensionError::NotFound(request.id)),
        Err(error) => extension_error(error),
    }
}

pub(crate) async fn validate(
    State(state): State<ServerState>,
    headers: HeaderMap,
    body: Option<Json<SkillValidateRequest>>,
) -> Response {
    if require_read(&state, &headers).is_none() {
        return unauthorized();
    }
    let Some(Json(request)) = body else {
        return receipt(false, "file_path is required");
    };
    // 读取和解析放到阻塞线程池：`file_path` 指向的是用户选择的任意文件，
    // 同步读会占住处理请求的执行线程。读取本身由 `read_frontmatter_file`
    // 限制在 64 KiB 以内，所以不会按文件大小分配内存。
    let file_path = request.file_path;
    let loaded = tokio::task::spawn_blocking(move || {
        read_frontmatter_file(std::path::Path::new(&file_path), DEFAULT_MAX_FILE_BYTES)
    })
    .await;
    let mut errors = Vec::new();
    let frontmatter = match loaded {
        // 阻塞任务 panic 或被取消：按内部错误处理，不把请求挂死。
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse::new("internal", error.to_string(), true)),
            )
                .into_response();
        }
        Ok(Err(error)) => {
            errors.push(SkillValidationError {
                field: "path".into(),
                line: None,
                message: format!("cannot read skill file: {error}"),
                suggestion: Some(error.reason().to_owned()),
            });
            return Json(SkillValidateResponse {
                valid: false,
                errors,
            })
            .into_response();
        }
        Ok(Ok(frontmatter)) => frontmatter,
    };
    match frontmatter.text("name") {
        None => errors.push(SkillValidationError {
            field: "name".into(),
            line: None,
            message: "frontmatter is missing a name".into(),
            suggestion: Some("add `name: <kebab-case-id>`".into()),
        }),
        // 校验接口必须使用与技能目录相同的名称规则。只检查字段是否存在，
        // 会把含空格、斜杠或控制字符的名称报告为有效，而目录在加载时会拒绝
        // 这些名称，用户拿到的结论与实际能否使用不一致。
        Some(name) => {
            if let Err(error) = codeagent_extension_assets::validate_skill_name(name) {
                errors.push(SkillValidationError {
                    field: "name".into(),
                    line: None,
                    message: format!("skill name {name:?} is not a valid asset name: {error}"),
                    suggestion: Some(format!(
                        "use 1 to 128 ASCII letters, digits, `-`, `_` or `:` ({})",
                        error.reason()
                    )),
                });
            }
        }
    }
    if frontmatter.body.trim().is_empty() {
        errors.push(SkillValidationError {
            field: "body".into(),
            line: None,
            message: "skill body is empty".into(),
            suggestion: Some("add the instructions below the frontmatter".into()),
        });
    }
    Json(SkillValidateResponse {
        valid: errors.is_empty(),
        errors,
    })
    .into_response()
}

#[allow(dead_code)]
fn _assert_response_alias(_: SkillDetailResponse200) {}

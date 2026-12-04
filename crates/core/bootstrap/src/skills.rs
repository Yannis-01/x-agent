//! 技能的 HTTP 边界，与 `core-openapi/src/v1/skill` 中的 OpenAPI 契约对齐：
//!
//! GET    /api/v1/skill              列表（query: directory, workspace, include_bundled）
//! GET    /api/v1/skill/exists?id=   是否存在
//! GET    /api/v1/skill/detail?id=   详情（正文超过 80 行 / 5000 字符时截断）
//! POST   /api/v1/skill/enable       body { id, state? }
//! POST   /api/v1/skill/disable      body { id }
//! DELETE /api/v1/skill              body { id }
//! POST   /api/v1/skill/validate     body { file_path }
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
    SkillDisableRequest, SkillEnableRequest, SkillEnableRequestState, SkillListQuery,
    SkillRemoveRequest, SkillRemoveRequestScope, SkillValidateRequest,
};
use extension_management_contracts::responses::skill::{
    SkillExistsResponse, SkillExistsResponseData, SkillInfo, SkillInfoSkillState, SkillInfoSource,
    SkillValidateResponse, SkillValidationError,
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
    let is_exist = service.get(&query.id).is_ok();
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
fn truncate(content: &str) -> (String, bool) {
    let mut out = String::new();
    for (lines, line) in content.lines().enumerate() {
        if lines >= DETAIL_LINE_LIMIT {
            return (out, true);
        }
        let candidate = if out.is_empty() {
            line.to_owned()
        } else {
            format!("{out}\n{line}")
        };
        if candidate.chars().count() > DETAIL_CHAR_LIMIT {
            let room = DETAIL_CHAR_LIMIT.saturating_sub(out.chars().count());
            // 已经没有剩余空间时直接返回：再追加一个换行会让结果超出上限一个字符。
            if room == 0 {
                return (out, true);
            }
            let prefix: String = line.chars().take(room.saturating_sub(1)).collect();
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&prefix);
            return (out, true);
        }
        out = candidate;
    }
    (out, false)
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
    let skill = match request.scope {
        Some(SkillRemoveRequestScope::User) => {
            service.get_in_scope(&request.id, ExtensionScope::User)
        }
        Some(SkillRemoveRequestScope::Project) => {
            service.get_in_scope(&request.id, ExtensionScope::Project)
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
        // 未指定作用域：删除同名裁决后的胜出者。
        None => service.get(&request.id),
    };
    let skill = match skill {
        Ok(value) => value,
        Err(error) => return extension_error(error),
    };
    let path = std::path::Path::new(&skill.summary.path);
    // 资产形态以发现阶段的判定为准，不从文件名推断。目录形式的技能
    // （`<name>/SKILL.md`）连目录一起删除，否则会留下一个空目录；单文件
    // 形式的技能只删除这一个文件。按文件名推断会把根目录下直接放置的
    // `SKILL.md` 当成目录形式，进而递归删除整个技能根目录。
    let target = if skill.summary.is_bundle {
        path.parent()
            .map(std::path::Path::to_path_buf)
            .unwrap_or_else(|| path.to_path_buf())
    } else {
        path.to_path_buf()
    };
    let removed = if target.is_dir() {
        std::fs::remove_dir_all(&target)
    } else {
        std::fs::remove_file(&target)
    };
    match removed {
        Ok(()) => receipt(true, format!("skill {} removed", request.id)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            receipt(true, format!("skill {} removed", request.id))
        }
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse::new("internal", error.to_string(), false)),
        )
            .into_response(),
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

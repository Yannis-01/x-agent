//! HTTP boundary for skills, aligned with the OpenAPI contracts in
//! `core-openapi/src/v1/skill`:
//!
//!   GET    /api/v1/skill              list            (query: directory, workspace, include_bundled)
//!   GET    /api/v1/skill/exists?id=   exists
//!   GET    /api/v1/skill/detail?id=   detail (content truncated past 80 lines / 5000 chars)
//!   POST   /api/v1/skill/enable       body { id, state? }
//!   POST   /api/v1/skill/disable      body { id }
//!   DELETE /api/v1/skill              body { id }
//!   POST   /api/v1/skill/validate     body { file_path }
//!
//! The asset is addressed by `id` in the query or body, never in the path.

use crate::models::{ErrorResponse, RequestIdentity, ServerState};
use axum::{
    Json,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use extension_management_contracts::extensions::{SkillDetail, SkillDetailResponse200};
use extension_management_contracts::requests::skill::{
    SkillDisableRequest, SkillEnableRequest, SkillListQuery, SkillRemoveRequest,
    SkillValidateRequest,
};
use extension_management_contracts::responses::skill::{
    SkillDisableResponse, SkillEnableResponse, SkillExistsResponse, SkillExistsResponseData,
    SkillInfo, SkillInfoSkillState, SkillInfoSource, SkillRemoveResponse, SkillValidateResponse,
    SkillValidationError,
};
use skill_command_contracts::{ExtensionError, ExtensionScope, SkillCatalogService, SkillSummary};

/// Detail truncation thresholds from the design.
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

/// Read endpoints accept a read-scoped token.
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

/// Receipt shape shared by enable / disable / remove: `{ success, message }`.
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
        // File-backed skills under the user or project root are native skills.
        ExtensionScope::User | ExtensionScope::Project => SkillInfoSource::Skill,
    }
}

/// Project a catalogue summary onto the wire shape. `content` is only
/// populated for the detail view; the listing omits it.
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

/// Apply the design's line-then-char truncation and report whether it applied.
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
    if require_read(&state, &headers).is_none() {
        return unauthorized();
    }
    let Some(Json(request)) = body else {
        return receipt(false, "id is required");
    };
    // `name-only` and `user-only` are accepted syntactically; this delivery
    // only models on/off so they collapse to enabled.
    set_enabled(state, request.id, true).await
}

pub(crate) async fn disable(
    State(state): State<ServerState>,
    headers: HeaderMap,
    body: Option<Json<SkillDisableRequest>>,
) -> Response {
    if require_read(&state, &headers).is_none() {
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
    // Deleting is a write: require a write-scoped token.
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
    let skill = match service.get(&request.id) {
        Ok(value) => value,
        Err(error) => return extension_error(error),
    };
    let path = std::path::Path::new(&skill.summary.path);
    // A bundled skill lives at `<name>/SKILL.md`; removing just the file
    // would leave an empty directory behind, so take the directory with it.
    let target = if path.file_name().is_some_and(|name| name == "SKILL.md") {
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
    let mut errors = Vec::new();
    let path = std::path::Path::new(&request.file_path);
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(error) => {
            errors.push(SkillValidationError {
                field: "path".into(),
                line: None,
                message: format!("cannot read skill file: {error}"),
                suggestion: Some("check that the path exists and is readable".into()),
            });
            return Json(SkillValidateResponse {
                valid: false,
                errors,
            })
            .into_response();
        }
    };
    match codeagent_extension_assets::parse_frontmatter(&raw) {
        Ok(frontmatter) => {
            if frontmatter.text("name").is_none() {
                errors.push(SkillValidationError {
                    field: "name".into(),
                    line: None,
                    message: "frontmatter is missing a name".into(),
                    suggestion: Some("add `name: <kebab-case-id>`".into()),
                });
            }
            if frontmatter.body.trim().is_empty() {
                errors.push(SkillValidationError {
                    field: "body".into(),
                    line: None,
                    message: "skill body is empty".into(),
                    suggestion: Some("add the instructions below the frontmatter".into()),
                });
            }
        }
        Err(error) => errors.push(SkillValidationError {
            field: "frontmatter".into(),
            line: None,
            message: error.to_string(),
            suggestion: Some(error.reason().to_owned()),
        }),
    }
    Json(SkillValidateResponse {
        valid: errors.is_empty(),
        errors,
    })
    .into_response()
}

#[allow(dead_code)]
fn _assert_response_alias(_: SkillDetailResponse200) {}

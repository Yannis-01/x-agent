//! HTTP boundary for skills, following the Agent-extension detailed design.
//!
//! Endpoints (install is intentionally out of scope in this delivery):
//!   GET    /api/v1/skills
//!   DELETE /api/v1/skills/{name}
//!   GET    /api/v1/skills/{name}/exists
//!   POST   /api/v1/skills/{name}/enable
//!   POST   /api/v1/skills/{name}/disable
//!   POST   /api/v1/skills/validate
//!   GET    /api/v1/skills/{name}/detail
//!
//! Handlers only translate between wire DTOs and the catalogue service.

use crate::models::{ErrorResponse, RequestIdentity, ServerState};
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use skill_command_contracts::wire::{
    DeleteReceipt, SkillDetailResponse, SkillEnableRequest, SkillExistsResponse, SkillListResponse,
    SkillStateResponse, SkillValidateRequest, SkillValidateResponse, SkillView, ValidationIssue,
    ValidationReport,
};
use skill_command_contracts::{ExtensionError, SkillSummary};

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

fn view(summary: SkillSummary) -> SkillView {
    SkillView {
        name: summary.name,
        description: summary.description,
        when_to_use: summary.when_to_use,
        version: summary.version,
        scope: match summary.scope {
            skill_command_contracts::ExtensionScope::User => {
                skill_command_contracts::wire::ExtensionScopeView::User
            }
            skill_command_contracts::ExtensionScope::Project => {
                skill_command_contracts::wire::ExtensionScopeView::Project
            }
        },
        enabled: summary.enabled,
        path: summary.path,
    }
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

fn require_read(state: &ServerState, headers: &HeaderMap) -> Option<RequestIdentity> {
    state.identify(headers, crate::device_credentials::TokenScope::Read)
}

pub(crate) async fn list(State(state): State<ServerState>, headers: HeaderMap) -> Response {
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
    Json(SkillListResponse {
        skills: skills.into_iter().map(view).collect(),
    })
    .into_response()
}

pub(crate) async fn exists(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    if require_read(&state, &headers).is_none() {
        return unauthorized();
    }
    let Some(service) = state.managed_skills.clone() else {
        return unavailable();
    };
    Json(match service.get(&name) {
        Ok(skill) => SkillExistsResponse {
            exists: true,
            skill: Some(view(skill.summary)),
        },
        Err(ExtensionError::NotFound(_)) => SkillExistsResponse {
            exists: false,
            skill: None,
        },
        Err(error) => return extension_error(error),
    })
    .into_response()
}

pub(crate) async fn enable(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Path(name): Path<String>,
    body: Option<Json<SkillEnableRequest>>,
) -> Response {
    if require_read(&state, &headers).is_none() {
        return unauthorized();
    }
    // `name-only` and `user-only` are accepted syntactically; this delivery
    // only models on/off so they collapse to enabled.
    if let Some(Json(request)) = &body
        && let Some(state) = request.state.as_deref()
        && !matches!(state, "on" | "name-only" | "user-only")
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse::new(
                "validation",
                "state must be on, name-only or user-only",
                false,
            )),
        )
            .into_response();
    }
    set_enabled(state, name, true).await
}

pub(crate) async fn disable(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    if require_read(&state, &headers).is_none() {
        return unauthorized();
    }
    set_enabled(state, name, false).await
}

async fn set_enabled(state: ServerState, name: String, enabled: bool) -> Response {
    let Some(service) = state.managed_skills.clone() else {
        return unavailable();
    };
    let skill = match service.set_enabled(&name, enabled) {
        Ok(value) => value,
        Err(error) => return extension_error(error),
    };
    Json(SkillStateResponse { skill: view(skill) }).into_response()
}

pub(crate) async fn detail(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    if require_read(&state, &headers).is_none() {
        return unauthorized();
    }
    let Some(service) = state.managed_skills.clone() else {
        return unavailable();
    };
    let skill = match service.get(&name) {
        Ok(value) => value,
        Err(error) => return extension_error(error),
    };
    let original_lines = skill.content.lines().count();
    let original_chars = skill.content.chars().count();
    let (content, truncated) = truncate(&skill.content);
    Json(SkillDetailResponse {
        skill: view(skill.summary),
        content,
        truncated,
        original_lines,
        original_chars,
    })
    .into_response()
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

pub(crate) async fn delete(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    // Deleting is a write: require a write-scoped token.
    if state
        .identify(&headers, crate::device_credentials::TokenScope::Write)
        .is_none()
    {
        return unauthorized();
    }
    let Some(service) = state.managed_skills.clone() else {
        return unavailable();
    };
    let skill = match service.get(&name) {
        Ok(value) => value,
        Err(error) => return extension_error(error),
    };
    // Only file-backed user/project skills can be deleted. The catalogue
    // rescans on each query, so removing the file is the deletion.
    if !skill.summary.path.starts_with('/') && !skill.summary.path.contains(":/") {
        return (
            StatusCode::CONFLICT,
            Json(ErrorResponse::new(
                "conflict",
                "skill is not backed by a deletable file",
                false,
            )),
        )
            .into_response();
    }
    let path = std::path::Path::new(&skill.summary.path);
    // A bundled skill lives at `<name>/SKILL.md`; removing just the file
    // would leave an empty directory behind, so take the directory with it.
    // A flat `<name>.md` skill is removed on its own.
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
        Ok(()) => Json(DeleteReceipt { success: true }).into_response(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Json(DeleteReceipt { success: true }).into_response()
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
    Json(request): Json<SkillValidateRequest>,
) -> Response {
    if require_read(&state, &headers).is_none() {
        return unauthorized();
    }
    let mut issues = Vec::new();
    let path = std::path::Path::new(&request.path);
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(error) => {
            issues.push(ValidationIssue {
                field: "path".into(),
                line: None,
                message: format!("cannot read skill file: {error}"),
                suggestion: Some("check that the path exists and is readable".into()),
            });
            return Json(SkillValidateResponse {
                report: ValidationReport {
                    valid: false,
                    issues,
                },
            })
            .into_response();
        }
    };
    match codeagent_extension_assets::parse_frontmatter(&raw) {
        Ok(frontmatter) => {
            if frontmatter.text("name").is_none() {
                issues.push(ValidationIssue {
                    field: "name".into(),
                    line: None,
                    message: "frontmatter is missing a name".into(),
                    suggestion: Some("add `name: <kebab-case-id>`".into()),
                });
            }
            if frontmatter.body.trim().is_empty() {
                issues.push(ValidationIssue {
                    field: "body".into(),
                    line: None,
                    message: "skill body is empty".into(),
                    suggestion: Some("add the instructions below the frontmatter".into()),
                });
            }
        }
        Err(error) => issues.push(ValidationIssue {
            field: "frontmatter".into(),
            line: None,
            message: error.to_string(),
            suggestion: Some(error.reason().to_owned()),
        }),
    }
    Json(SkillValidateResponse {
        report: ValidationReport {
            valid: issues.is_empty(),
            issues,
        },
    })
    .into_response()
}

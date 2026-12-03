//! 供本机消费端发现已有会话。只返回当前主体的摘要和续页键。

use crate::{
    ErrorResponse, RequestIdentity, ServerState, device_credentials::TokenScope,
    validation_response,
};
use axum::{
    Json,
    extract::{Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use context_management_contracts::SessionCatalogEntry;
use serde::{Deserialize, Serialize};
use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};

mod backend;
pub(crate) use backend::{SessionCatalogPlugin, SessionCatalogService};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PageQuery {
    after: Option<String>,
    limit: Option<u32>,
}

#[derive(Serialize)]
struct Page {
    sessions: Vec<SessionCatalogEntry>,
    next_after: Option<String>,
}

pub(crate) async fn list(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Query(query): Query<PageQuery>,
) -> Response {
    let owner = match state.identify(&headers, TokenScope::Read) {
        Some(RequestIdentity::Launcher) => "local-user".to_owned(),
        Some(RequestIdentity::Device { owner_id, .. }) => owner_id,
        None => {
            return problem(
                StatusCode::UNAUTHORIZED,
                "permission_denied",
                "Bearer token required",
            );
        }
    };
    let limit = query.limit.unwrap_or(50);
    if !(1..=100).contains(&limit)
        || query
            .after
            .as_ref()
            .is_some_and(|after| after.trim().is_empty() || after.chars().any(char::is_control))
    {
        return validation_response("invalid session page boundary", None);
    }
    let Some(catalog) = state.session_catalog_reader() else {
        return problem(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "session catalog unavailable",
        );
    };
    let result = tokio::task::spawn_blocking(move || {
        catalog.read_session_catalog(&owner, query.after.as_deref(), limit + 1)
    })
    .await;
    let Ok(Ok(mut sessions)) = result else {
        return problem(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "session catalog unavailable",
        );
    };
    let next_after = if sessions.len() > limit as usize {
        sessions.truncate(limit as usize);
        sessions.last().map(|entry| entry.session_id.clone())
    } else {
        None
    };
    for session in &mut sessions {
        // 历史记录可能没有有效截止时间。只公布可以转换为 UTC 的日期。
        session.retention_until = session
            .retention_until
            .as_deref()
            .and_then(|value| OffsetDateTime::parse(value, &Rfc3339).ok())
            .and_then(|date| date.checked_to_offset(UtcOffset::UTC))
            .and_then(|date| date.format(&Rfc3339).ok());
    }
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(Page {
            sessions,
            next_after,
        }),
    )
        .into_response()
}

fn problem(status: StatusCode, code: &str, detail: &str) -> Response {
    (
        status,
        Json(ErrorResponse::new(code, detail, status.is_server_error()).with_status(status)),
    )
        .into_response()
}

#[cfg(test)]
#[path = "../tests/unit/session_catalog/tests.rs"]
mod tests;

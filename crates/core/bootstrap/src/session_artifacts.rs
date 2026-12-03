//! 当前会话的托管产物目录与有界纯文本读入口。

use crate::{
    ErrorResponse, RequestIdentity, ServerState, device_credentials::TokenScope,
    events::EventReadError, service::LocalAccess, session_deletion::ManagedData,
    validation_response,
};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use session_management_contracts::{
    ArtifactReadError, SessionArtifactEvidence, SessionArtifactReader, SessionArtifactScope,
};

mod backend;
pub(crate) use backend::{SessionArtifactPlugin, SessionArtifactService};

#[cfg(test)]
#[path = "../tests/unit/session_artifacts/tests.rs"]
mod tests;

pub(crate) const LIST_PATH: &str = "/api/v1/sessions/{session_id}/artifacts";
pub(crate) const CONTENT_PATH: &str = "/api/v1/sessions/{session_id}/artifacts/{artifact_id}";
const PAGE_SIZE: u32 = 50;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PageQuery {
    after: Option<String>,
}

#[derive(Serialize)]
struct Page {
    artifacts: Vec<SessionArtifactEvidence>,
    next_after: Option<String>,
}

pub(crate) fn available(access: &LocalAccess) -> bool {
    !access.is_maintenance() && cfg!(any(windows, target_os = "linux", target_os = "macos"))
}

pub(crate) async fn list(
    State(state): State<ServerState>,
    access: Option<Extension<LocalAccess>>,
    Path(session): Path<String>,
    headers: HeaderMap,
    Query(query): Query<PageQuery>,
) -> Response {
    let Some(owner) = read_owner(&state, &headers) else {
        return EventReadError::Unauthorized.into_response();
    };
    if query.after.as_deref().is_some_and(|id| !valid_digest(id)) {
        return validation_response("invalid artifact page boundary", None);
    }
    let (Some(Extension(access)), Some(reader)) = (access, state.session_artifact_reader()) else {
        return unavailable();
    };
    if !available(&access) {
        return unavailable();
    }
    let lease = access.instance_lease();
    let result = tokio::task::spawn_blocking(move || {
        let _lease = lease;
        reader.list_artifacts(
            SessionArtifactScope {
                session_id: &session,
                owner_id: &owner,
            },
            query.after.as_deref(),
            PAGE_SIZE + 1,
        )
    })
    .await;
    match result {
        Ok(Ok(mut artifacts)) => {
            let next_after = (artifacts.len() > PAGE_SIZE as usize).then(|| {
                artifacts.truncate(PAGE_SIZE as usize);
                artifacts[PAGE_SIZE as usize - 1].artifact_id.clone()
            });
            (
                [(header::CACHE_CONTROL, "no-store")],
                Json(Page {
                    artifacts,
                    next_after,
                }),
            )
                .into_response()
        }
        Ok(Err(error)) => read_problem(error),
        Err(_) => unavailable(),
    }
}

pub(crate) async fn content(
    State(state): State<ServerState>,
    access: Option<Extension<LocalAccess>>,
    root: Option<Extension<ManagedData>>,
    Path((session, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let Some(owner) = read_owner(&state, &headers) else {
        return EventReadError::Unauthorized.into_response();
    };
    if !valid_digest(&id) {
        return validation_response("invalid artifact identifier", None);
    }
    let (Some(Extension(access)), Some(Extension(root)), Some(reader)) =
        (access, root, state.session_artifact_reader())
    else {
        return unavailable();
    };
    if !available(&access) {
        return unavailable();
    }
    let filename = format!("attachment; filename=\"{id}.txt\"");
    let lease = access.instance_lease();
    let result = tokio::task::spawn_blocking(move || {
        let _lease = lease;
        read_text(
            &root,
            reader.as_ref(),
            SessionArtifactScope {
                session_id: &session,
                owner_id: &owner,
            },
            &id,
        )
    })
    .await;
    match result {
        Ok(Ok(body)) => (
            [
                (header::CACHE_CONTROL, "no-store"),
                (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
                (header::CONTENT_DISPOSITION, &filename),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            body,
        )
            .into_response(),
        Ok(Err(error)) => read_problem(error),
        Err(_) => unavailable(),
    }
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
fn read_text(
    root: &ManagedData,
    reader: &dyn SessionArtifactReader,
    scope: SessionArtifactScope<'_>,
    id: &str,
) -> Result<String, ArtifactReadError> {
    read_verified_text(reader, scope, id, |artifact| {
        codeagent_plugin_session_management::storage::ArtifactDirectory::open_existing(&root.0)
            .and_then(|files| {
                files.read_verified(
                    &artifact.artifact_id,
                    &artifact.content_digest,
                    crate::side_effects::MAX_ARTIFACT_BYTES,
                )
            })
    })
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn read_text(
    _root: &ManagedData,
    _reader: &dyn SessionArtifactReader,
    _scope: SessionArtifactScope<'_>,
    _id: &str,
) -> Result<String, ArtifactReadError> {
    Err(ArtifactReadError::Unavailable)
}

#[cfg(any(test, windows, target_os = "linux", target_os = "macos"))]
fn read_verified_text(
    reader: &dyn SessionArtifactReader,
    scope: SessionArtifactScope<'_>,
    id: &str,
    read: impl FnOnce(&SessionArtifactEvidence) -> std::io::Result<Vec<u8>>,
) -> Result<String, ArtifactReadError> {
    let artifact = reader.read_artifact(scope, id)?;
    if artifact.artifact_id != id || !valid_digest(&artifact.content_digest) {
        return Err(ArtifactReadError::Conflict);
    }
    let bytes = read(&artifact).map_err(|_| ArtifactReadError::Conflict)?;
    // 文件 IO 不占用元数据读事务。返回内容前再次核对原主体、产物和摘要。
    if reader.read_artifact(scope, id)? != artifact {
        return Err(ArtifactReadError::Conflict);
    }
    String::from_utf8(bytes).map_err(|_| ArtifactReadError::Conflict)
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn read_owner(state: &ServerState, headers: &HeaderMap) -> Option<String> {
    state
        .identify(headers, TokenScope::Read)
        .map(|identity| match identity {
            RequestIdentity::Launcher => "local-user".into(),
            RequestIdentity::Device { owner_id, .. } => owner_id,
        })
}

fn read_problem(error: ArtifactReadError) -> Response {
    match error {
        ArtifactReadError::NotFound => problem(
            StatusCode::NOT_FOUND,
            "not_found",
            "session or artifact not found",
        ),
        ArtifactReadError::Conflict => problem(
            StatusCode::CONFLICT,
            "conflict",
            "artifact content or publication evidence could not be verified",
        ),
        ArtifactReadError::Unavailable => unavailable(),
    }
}

fn unavailable() -> Response {
    problem(
        StatusCode::SERVICE_UNAVAILABLE,
        "unavailable",
        "session artifacts unavailable",
    )
}

fn problem(status: StatusCode, code: &str, detail: &str) -> Response {
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        Json(ErrorResponse::new(code, detail, status.is_server_error()).with_status(status)),
    )
        .into_response()
}

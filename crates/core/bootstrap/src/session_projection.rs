//! Session 查询和快照查询使用同一公开投影。

use crate::{
    ErrorResponse, SNAPSHOT_SCHEMA_VERSION, ServerState, SessionRecoveryView,
    SessionSnapshotResponse, device_credentials::TokenScope, events::EventReadError,
};
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

mod backend;
pub(crate) use backend::{SessionProjectionPlugin, SessionProjectionService};

pub(crate) const SESSION_PATH: &str = "/api/v1/sessions/{session_id}";
pub(crate) const SNAPSHOT_PATH: &str = "/api/v1/sessions/{session_id}/snapshot";

pub(crate) async fn get_snapshot(
    State(state): State<ServerState>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Some(identity) = state.identify(&headers, TokenScope::Read) else {
        return EventReadError::Unauthorized.into_response();
    };
    let mut response = match read_snapshot(&state, &session_id, identity.session_owner()).await {
        Ok(snapshot) => Json(snapshot).into_response(),
        Err(error) => error.into_response(),
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

pub(crate) async fn read_snapshot(
    state: &ServerState,
    session_id: &str,
    owner: Option<&str>,
) -> Result<SessionSnapshotResponse, SessionSnapshotError> {
    let mut response = SessionSnapshotResponse {
        session_id: session_id.to_owned(),
        state: "Active".to_owned(),
        state_version: 0,
        snapshot_id: None,
        last_sequence: 0,
        snapshot_json: None,
        schema_version: None,
        retention_until_unix_seconds: None,
        branch_catalog: None,
        model_selection: None,
        recovery: None,
    };
    if let Some(reader) = state.session_projection_reader() {
        let id = response.session_id.clone();
        let subject = owner.map(str::to_owned);
        let read = tokio::task::spawn_blocking(move || {
            reader.read_session_projection(&id, subject.as_deref(), SNAPSHOT_SCHEMA_VERSION)
        })
        .await
        .map_err(|_| SessionSnapshotError::Storage)?
        .map_err(|_| SessionSnapshotError::Storage)?
        .ok_or(SessionSnapshotError::NotFound)?;
        // 读取器在权威存储内检查授权。响应再次核对返回值和请求的范围。
        if read.session_id != session_id || owner.is_some_and(|owner| owner != read.owner_id) {
            return Err(SessionSnapshotError::NotFound);
        }
        if read
            .recovery
            .as_ref()
            .is_some_and(|recovery| recovery.session_id != session_id)
            || read.snapshot.as_ref().is_some_and(|snapshot| {
                snapshot.session_id != session_id
                    || snapshot.schema_version != SNAPSHOT_SCHEMA_VERSION
            })
        {
            return Err(SessionSnapshotError::Storage);
        }
        let isolated = matches!(read.state.as_str(), "RecoveryError" | "Recovering");
        if read
            .recovery
            .as_ref()
            .is_some_and(|record| record.is_isolated() && record.state != read.state)
        {
            return Err(SessionSnapshotError::Storage);
        }
        response.state = read.state;
        response.state_version = read.state_version;
        response.recovery = read.recovery.map(|record| SessionRecoveryView {
            state: record.state,
            revision: record.revision,
            issue_code: record.issue_code,
            sequence: record.sequence,
        });
        // 历史记录可能没有可解释的日期。只投影能确认的绝对时间。
        response.retention_until_unix_seconds =
            OffsetDateTime::parse(&read.retention_until, &Rfc3339)
                .ok()
                .map(OffsetDateTime::unix_timestamp);
        if !isolated {
            response.branch_catalog = read.branch_catalog;
            if let Some(snapshot) = read.snapshot {
                // 客户端从快照序号续订，不能用当前事件头跳过尚未投影的事实。
                response.last_sequence = snapshot.last_sequence;
                response.snapshot_id = Some(snapshot.snapshot_id);
                response.snapshot_json = Some(snapshot.snapshot_json);
                response.schema_version = Some(snapshot.schema_version);
            }
        }
    } else if owner.is_some()
        || state
            .lock_app()
            .map_err(|_| SessionSnapshotError::Storage)?
            .session(&response.session_id.as_str().into())
            .is_none()
    {
        return Err(SessionSnapshotError::NotFound);
    }
    if state.model_selector().is_some() {
        let state = state.clone();
        let id = session_id.to_owned();
        let owner = owner.map(str::to_owned);
        let selection = tokio::task::spawn_blocking(move || {
            crate::model_http::session_selection(&state, &id, owner.as_deref())
        })
        .await
        .map_err(|_| SessionSnapshotError::Storage)?;
        match selection {
            Ok(model) => response.model_selection = model,
            Err(model_access_contracts::ModelSelectionError::Unavailable) => {}
            Err(model_access_contracts::ModelSelectionError::SessionNotFound) => {
                return Err(SessionSnapshotError::NotFound);
            }
            Err(_) => return Err(SessionSnapshotError::Storage),
        }
    }
    Ok(response)
}

pub(crate) enum SessionSnapshotError {
    NotFound,
    Storage,
}

impl IntoResponse for SessionSnapshotError {
    fn into_response(self) -> Response {
        match self {
            Self::NotFound => EventReadError::NotFound.into_response(),
            Self::Storage => (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(ErrorResponse::new(
                    "unavailable",
                    "snapshot read failed",
                    true,
                )),
            )
                .into_response(),
        }
    }
}

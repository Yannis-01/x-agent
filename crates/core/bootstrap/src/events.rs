//! 持久事件分页以及 HTTP、SSE 和 WebSocket 共用的游标校验。

use crate::{
    ErrorResponse, EventBatchResponse, EventQuery, EventView, ServerState, service::LocalAccess,
};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use codeagent_plugin_session_management::storage::SqliteStore;
use core_contracts::{
    DEFAULT_EVENT_PAGE_SIZE, EventCursor, EventPageRequest, EventRecord, SessionId,
    VerifiedEventPage, VerifiedEventReader,
};
use std::sync::Arc;

pub(crate) mod agent_kernel_sink;
mod backend;
mod controls;
mod cursor_problem;
pub(crate) mod http_plugin;
mod sse_bus;
mod subscriptions;
mod transient;

#[cfg(test)]
#[path = "../tests/unit/events/tests.rs"]
mod tests;

pub(crate) use backend::{EventReadPlugin, EventReadService};
pub(crate) use subscriptions::{stream_events_browser_websocket, stream_events_websocket};
pub(crate) use transient::TransientHub;

pub(crate) use sse_bus::{stream_global_events, stream_instance_events};

pub(crate) async fn get_events(
    State(state): State<ServerState>,
    Path(session_id): Path<String>,
    Query(query): Query<EventQuery>,
    headers: HeaderMap,
    access: Option<Extension<LocalAccess>>,
) -> Response {
    if let Err(error) = authorize_reader(&state, &headers) {
        return error.into_response();
    }
    let can_quarantine = access.is_none_or(|Extension(access)| !access.is_maintenance());
    let reader = match EventReader::open(&state, &session_id, query, None, can_quarantine).await {
        Ok(reader) => reader,
        Err(error) => {
            return error
                .response_for_headers(&state, &session_id, &headers, None)
                .await;
        }
    };
    // 多读取一条来决定客户端是否需要下一页。
    let mut events = match reader
        .read_after(reader.after_sequence, reader.limit + 1)
        .await
    {
        Ok(events) => events,
        Err(error) => return error.into_response(),
    };
    let has_more = events.len() > reader.limit;
    events.truncate(reader.limit);
    let next_cursor = events.last().map(|event| event.cursor.clone());

    Json(EventBatchResponse {
        session_id: reader.session_id,
        events,
        next_cursor,
        has_more,
    })
    .into_response()
}

struct EventReader {
    store: SqliteStore,
    source: Arc<dyn VerifiedEventReader>,
    session_id: String,
    after_sequence: i64,
    limit: usize,
    can_quarantine: bool,
}

impl EventReader {
    async fn open(
        state: &ServerState,
        session_id: &str,
        query: EventQuery,
        last_event_id: Option<&HeaderValue>,
        can_quarantine: bool,
    ) -> Result<Self, EventReadError> {
        let store = state
            .storage
            .clone()
            .ok_or(EventReadError::MissingStorage)?;
        let source = state.verified_event_reader(&store);
        let check_source = source.clone();
        let check_session_id = session_id.to_owned();
        let head = tokio::task::spawn_blocking(move || check_source.event_head(&check_session_id))
            .await
            .map_err(|_| EventReadError::Storage)?
            .map_err(|_| EventReadError::Storage)?
            .ok_or(EventReadError::NotFound)?;

        let request = EventPageRequest::new(
            SessionId::from(session_id),
            None,
            query.limit.unwrap_or(DEFAULT_EVENT_PAGE_SIZE),
        )
        .map_err(|error| EventReadError::Invalid(error.to_string()))?;
        let last_event_id = last_event_id
            .map(HeaderValue::to_str)
            .transpose()
            .map_err(|_| EventReadError::InvalidCursor("event cursor header is invalid"))?;
        // 浏览器自动重连会沿用旧 URL，并在头部带上更新的接收位置。
        // 两个位置都必须属于当前 Session，取较新的位置避免回放重复事实。
        let cursor = [query.cursor.as_deref(), last_event_id]
            .into_iter()
            .flatten()
            .try_fold(None::<EventCursor>, |latest, value| {
                let cursor = EventCursor::parse(value)
                    .map_err(|_| EventReadError::InvalidCursor("event cursor is invalid"))?;
                if cursor.session_id().as_str() != session_id {
                    return Err(EventReadError::InvalidCursor(
                        "event cursor belongs to another session",
                    ));
                }
                if cursor.sequence() > head {
                    return Err(EventReadError::InvalidCursor(
                        "event cursor is ahead of the latest durable event",
                    ));
                }
                match latest {
                    Some(latest) if latest.sequence() >= cursor.sequence() => Ok(Some(latest)),
                    _ => Ok(Some(cursor)),
                }
            })?;
        let after_sequence = cursor.map_or(0, |cursor| cursor.sequence());
        let reader = Self {
            store,
            source,
            session_id: session_id.to_owned(),
            after_sequence,
            limit: request.limit(),
            can_quarantine,
        };
        if after_sequence != 0 {
            let check_source = reader.source.clone();
            let check_session_id = reader.session_id.clone();
            let exists = tokio::task::spawn_blocking(move || {
                check_source.event_position_exists(&check_session_id, after_sequence)
            })
            .await
            .map_err(|_| EventReadError::Storage)?
            .map_err(|_| EventReadError::Storage)?;
            if !exists {
                // 请求只能指向已知持久范围，必须从存储取得缺口证据才可隔离 Session。
                reader.read_after(after_sequence - 1, 1).await?;
                return Err(EventReadError::MissingCursor);
            }
        }

        Ok(reader)
    }

    async fn read_after(
        &self,
        sequence: i64,
        limit: usize,
    ) -> Result<Vec<EventView>, EventReadError> {
        // 持久存储端口是同步的。读取与隔离复核都在线程池执行。
        let store = self.store.clone();
        let source = self.source.clone();
        let session_id = self.session_id.clone();
        let can_quarantine = self.can_quarantine;
        tokio::task::spawn_blocking(move || {
            match source
                .read_verified_events(&session_id, sequence, limit)
                .map_err(|_| EventReadError::Storage)?
            {
                VerifiedEventPage::Page(rows) => {
                    let mut expected = sequence;
                    if rows.len() > limit
                        || rows.iter().any(|row| {
                            if row.session_id != session_id
                                || expected.checked_add(1) != Some(row.sequence)
                            {
                                return true;
                            }
                            expected = row.sequence;
                            false
                        })
                    {
                        return Err(EventReadError::Storage);
                    }
                    Ok(rows.into_iter().map(event_view).collect())
                }
                VerifiedEventPage::Blocked(record) if record.session_id == session_id => {
                    Err(EventReadError::RecoveryRequired)
                }
                VerifiedEventPage::Blocked(_) => Err(EventReadError::Storage),
                VerifiedEventPage::Invalid(issue) => {
                    if issue.session_id.as_deref() != Some(session_id.as_str()) {
                        return Err(EventReadError::Storage);
                    }
                    // 恢复副本和全局维护模式保持只读。普通服务重新核对证据再落盘。
                    if can_quarantine
                        && store
                            .quarantine_session(&issue)
                            .map_err(|_| EventReadError::Storage)?
                            .is_none()
                    {
                        return Err(EventReadError::Storage);
                    }
                    Err(EventReadError::RecoveryRequired)
                }
            }
        })
        .await
        .map_err(|_| EventReadError::Storage)?
    }
}

fn event_view(row: EventRecord) -> EventView {
    EventView {
        cursor: format!("{}:{}", row.session_id, row.sequence),
        event_id: row.event_id,
        event_type: row.event_type,
        event_version: row.event_version,
        session_id: row.session_id,
        turn_id: row.turn_id,
        sequence: row.sequence,
        durability: "durable",
        payload_json: row.payload_json,
        payload_digest: row.payload_digest,
        occurred_at: row.occurred_at,
    }
}

#[derive(Debug)]
pub(crate) enum EventReadError {
    Unauthorized,
    MissingStorage,
    MissingCursor,
    NotFound,
    Invalid(String),
    InvalidCursor(&'static str),
    RecoveryRequired,
    Storage,
}

pub(crate) fn authorize_reader(
    state: &ServerState,
    headers: &HeaderMap,
) -> Result<(), EventReadError> {
    if state.allows_read(headers) {
        return Ok(());
    }
    Err(EventReadError::Unauthorized)
}

impl IntoResponse for EventReadError {
    fn into_response(self) -> Response {
        let (status, problem) = self.into_problem();
        let mut response = (status, Json(problem)).into_response();
        if status == StatusCode::UNAUTHORIZED {
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        }
        response
    }
}

impl EventReadError {
    fn into_problem(self) -> (StatusCode, ErrorResponse) {
        let (status, code, detail, retryable) = match self {
            Self::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                "permission_denied",
                "Bearer token required".into(),
                false,
            ),
            Self::MissingStorage => (
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "event storage is not configured".into(),
                true,
            ),
            Self::NotFound => (
                StatusCode::NOT_FOUND,
                "not_found",
                "session not found".into(),
                false,
            ),
            Self::Invalid(detail) => (StatusCode::BAD_REQUEST, "validation", detail, false),
            Self::InvalidCursor(detail) => {
                (StatusCode::BAD_REQUEST, "validation", detail.into(), false)
            }
            Self::MissingCursor => (
                StatusCode::CONFLICT,
                "conflict",
                "durable event cursor no longer exists; reload the session state through its read APIs".into(),
                false,
            ),
            Self::RecoveryRequired => (
                StatusCode::CONFLICT,
                "session_recovery_required",
                "durable events failed verification; Session requires recovery".into(),
                false,
            ),
            Self::Storage => (
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "event storage read failed".into(),
                true,
            ),
        };
        (
            status,
            ErrorResponse::new(code, detail, retryable).with_status(status),
        )
    }
}

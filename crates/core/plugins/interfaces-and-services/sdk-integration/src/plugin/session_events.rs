//! 会话持久事件分页的 HTTP 协议边界。
//!
//! 宿主访问中间件在请求到达这里之前完成令牌、作用域与 Host/Origin 检查，并写入
//! [`RequestPrincipal`]；处理器只读取身份，不重复校验令牌。持久事实经插件发布的
//! [`EventReadService`] 读取。会话隔离需要写存储，由宿主注入的回调按请求的访问
//! 状态决定是否执行，维护模式因此保持只读。

use agent_plugin_http::{DeclaredRoute, HttpRegistrar, Method};
use axum::{
    Extension, Json,
    extract::{Path, Query},
    http::{Extensions, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use context_management_contracts::services::EventReadService;
use cordis_plugin_sdk::{Context, PluginRunContext};
use core_contracts::{
    DEFAULT_EVENT_PAGE_SIZE, EventCursor, EventPageRequest, EventRecord, RecoveryIssue, SessionId,
    VerifiedEventPage, VerifiedEventReader,
};
use core_runtime_services::http_server::RequestPrincipal;
use core_wire::{ErrorResponse, EventBatchResponse, EventQuery, EventView};
use std::sync::Arc;
use tokio::task::spawn_blocking;

/// 会话持久事件分页路径。
pub const EVENTS_PATH: &str = "/api/v1/sessions/{session_id}/events";

/// 会话事件分页接口在插件未挂载时仍然对外声明，返回与迁移前一致的 503。
pub const HTTP_ROUTES: &[DeclaredRoute] = &[DeclaredRoute {
    method: Method::GET,
    path: EVENTS_PATH,
    plugin_id: crate::PLUGIN_ID,
    unavailable_message: "session events unavailable",
}];

/// 一次会话隔离尝试的结果。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QuarantineOutcome {
    /// 证据仍然成立，Session 已被隔离。
    Isolated,
    /// 证据已经过期，没有执行隔离。
    Stale,
    /// 存储不可用或隔离写入失败。
    Unavailable,
    /// 当前请求处于只读维护，不允许写存储。
    NotAllowed,
}

/// 宿主提供的会话隔离能力。请求扩展中带有宿主的访问状态，回调据此保持维护模式只读。
pub type QuarantineHandler =
    Arc<dyn Fn(&Extensions, &RecoveryIssue) -> QuarantineOutcome + Send + Sync>;

/// 会话事件路由的宿主配置。
#[derive(Clone)]
pub struct SessionEventsConfig {
    pub quarantine: QuarantineHandler,
    /// 按调用时刻查找会话服务；会话存在但尚无持久事件时允许空历史订阅。
    pub context: Option<Context>,
}

#[derive(Clone)]
struct SessionEventsState {
    reader: Arc<EventReadService>,
    quarantine: QuarantineHandler,
    context: Option<Context>,
}

/// 为当前代次登记会话事件分页路由。任何登记失败都会阻止插件激活。
pub(crate) fn register(
    ctx: &PluginRunContext,
    registrar: &HttpRegistrar,
    reader: Arc<EventReadService>,
    config: SessionEventsConfig,
) -> std::io::Result<()> {
    let state = SessionEventsState {
        reader,
        quarantine: config.quarantine,
        context: config.context,
    };
    registrar.register(
        ctx,
        Method::GET,
        EVENTS_PATH,
        move |Path(session_id): Path<String>,
              Query(query): Query<EventQuery>,
              principal: Option<Extension<RequestPrincipal>>,
              extensions: Extensions| {
            let state = state.clone();
            async move {
                get_events(
                    state,
                    session_id,
                    query,
                    principal.map(|Extension(principal)| principal),
                    extensions,
                )
                .await
            }
        },
    )
}

async fn get_events(
    state: SessionEventsState,
    session_id: String,
    query: EventQuery,
    principal: Option<RequestPrincipal>,
    extensions: Extensions,
) -> Response {
    // 中间件已经拒绝无凭据和作用域不足的请求；缺少身份时保持同样的 401。
    if principal.is_none() {
        return EventReadError::Unauthorized.into_response();
    }
    let reader = match EventReader::open(
        state.reader,
        state.context.as_ref(),
        &session_id,
        query,
        None,
        &extensions,
        state.quarantine,
    )
    .await
    {
        Ok(reader) => reader,
        Err(error) => return error.into_response(),
    };
    // 多读取一条来决定客户端是否需要下一页。
    let mut events = match reader
        .read_after(reader.after_sequence, reader.limit + 1, &extensions)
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

/// 持久事件分页与订阅共用的游标校验和页面读取。
pub struct EventReader {
    pub source: Arc<EventReadService>,
    pub session_id: String,
    pub after_sequence: i64,
    pub limit: usize,
    pub quarantine: QuarantineHandler,
}

impl EventReader {
    /// 校验游标并定位到持久事实的读取起点。会话不存在时返回 `NotFound`。
    pub async fn open(
        source: Arc<EventReadService>,
        context: Option<&Context>,
        session_id: &str,
        query: EventQuery,
        last_event_id: Option<&HeaderValue>,
        extensions: &Extensions,
        quarantine: QuarantineHandler,
    ) -> Result<Self, EventReadError> {
        let check_source = source.clone();
        let check_session_id = session_id.to_owned();
        let head = spawn_blocking(move || check_source.event_head(&check_session_id))
            .await
            .map_err(|_| EventReadError::Storage)?
            .map_err(|_| EventReadError::Storage)?;
        // 会话可能由 V2 入口创建并只写转录；持久事件为空时按会话服务判断存在性。
        let head = match head {
            Some(head) => head,
            None => {
                let exists = context.and_then(|context| {
                    context
                        .get::<context_management_contracts::session::service::SessionService>()
                        .ok()
                });
                let Some(sessions) = exists else {
                    return Err(EventReadError::NotFound);
                };
                let session = SessionId::from(session_id.to_owned());
                match sessions.call(move |service, _| service.api.get_workspace_id(&session)) {
                    Ok(Ok(_)) => 0,
                    _ => return Err(EventReadError::NotFound),
                }
            }
        };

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
            source,
            session_id: session_id.to_owned(),
            after_sequence,
            limit: request.limit(),
            quarantine,
        };
        if after_sequence != 0 {
            let check_source = reader.source.clone();
            let check_session_id = reader.session_id.clone();
            let exists = spawn_blocking(move || {
                check_source.event_position_exists(&check_session_id, after_sequence)
            })
            .await
            .map_err(|_| EventReadError::Storage)?
            .map_err(|_| EventReadError::Storage)?;
            if !exists {
                // 请求只能指向已知持久范围，必须从存储取得缺口证据才可隔离 Session。
                reader.read_after(after_sequence - 1, 1, extensions).await?;
                return Err(EventReadError::MissingCursor);
            }
        }

        Ok(reader)
    }

    /// 读取并复核一页持久事实。`extensions` 提供宿主访问状态，供隔离回调判断只读模式。
    pub async fn read_after(
        &self,
        sequence: i64,
        limit: usize,
        extensions: &Extensions,
    ) -> Result<Vec<EventView>, EventReadError> {
        // 持久存储端口是同步的。读取与隔离复核都在线程池执行。
        let source = self.source.clone();
        let session_id = self.session_id.clone();
        let quarantine = self.quarantine.clone();
        let extensions = extensions.clone();
        spawn_blocking(move || {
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
                    match quarantine(&extensions, &issue) {
                        QuarantineOutcome::Isolated => {}
                        QuarantineOutcome::Stale | QuarantineOutcome::Unavailable => {
                            return Err(EventReadError::Storage);
                        }
                        QuarantineOutcome::NotAllowed => {
                            return Err(EventReadError::RecoveryRequired);
                        }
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

/// 持久事件读取错误及其 HTTP 映射。
#[derive(Debug)]
pub enum EventReadError {
    Unauthorized,
    MissingStorage,
    MissingCursor,
    NotFound,
    Invalid(String),
    InvalidCursor(&'static str),
    RecoveryRequired,
    Storage,
}

impl EventReadError {
    /// 是否为可由客户端更换游标恢复的错误。
    pub fn is_cursor_error(&self) -> bool {
        matches!(self, Self::InvalidCursor(_) | Self::MissingCursor)
    }

    /// 供宿主的 HTTP 与 WebSocket 边界使用；当前协议不再附带状态快照。
    pub async fn response_for_headers(self) -> Response {
        self.into_response()
    }

    /// 供已验证所有者的浏览器连接使用；当前协议不再附带状态快照。
    pub async fn response_for_owner(self) -> Response {
        self.into_response()
    }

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

//! 会话的 HTTP 端点，按对外 API 设计实现：列出、查询、删除会话与读取消息。
//!
//! 创建会话由 `session-controller` 负责；其余会话端点留在会话插件里，由 [`super::SessionPlugin`]
//! 在 `apply` 中经 `HttpServerService` 注册，随插件的运行代次一起生效和退役。
//!
//! 删除会话的端点同样在这里注册。删除前的编排（等待在途的标题生成）属于
//! `session-archive`：它反过来依赖会话服务，所以会话插件不把它声明成依赖，而是在请求时
//! 解析——它在场时经它删除，不在场时直接走会话服务自己的删除管线。
//!
//! 契约里的会话与消息类型是进程内结构，不是传输类型；这里按对外 API 的字段名投影为 JSON。
//! 查询单个会话在返回前派发 `post/session/get` waterfall，其他领域可以就地补齐自己负责的字段。
//! 错误统一使用 `ApiError` 信封：参数非法 400，会话不存在 404，其余 500。

#[path = "session_http/messages.rs"]
mod messages;

use super::super::session_view::{
    check_session_id, dispatch_info_get_waterfall, ensure_session_exists, session_error,
    session_json,
};
use crate::codeagent::session::Session;
use crate::codeagent::session_archive::DELETE_TIMEOUT;
use agent_plugin_http::{ApiError, HttpRegistrar, Json, Method, Path, Query};
use configuration_and_feature_flags_contracts::services::SettingsProvider;
use context_management_contracts::session::ListSessionsParams;
use context_management_contracts::session::service::{
    ActiveSession, ActiveSessionChanged, ActiveSessionChangedEvent, ActiveSessionService,
};
use context_management_contracts::session::service::{SessionArchiveService, SessionService};
use context_management_contracts::session::session::SessionScope;
use context_management_contracts::session::session_archive::ArchiveError;
use core_wire::requests::session::{
    SessionDeletePath, SessionGetPath, SessionMessagesPath, SessionSetActivePath,
};

use context_management_contracts::transcript::service::TranscriptService;
use cordis_plugin_sdk::Context;
use core_contracts::SessionId;
use core_wire::responses::session::{SessionDeleteResponse200, SessionSetActiveResponse200};
use serde::Deserialize;
use std::{io, sync::Arc};

/// 注册的 API 版本前缀。两个版本的会话端点参数与响应格式相同（见 `core-openapi` 的 v1/v2
/// 定义），这里为同一组处理各注册一次。
const VERSIONS: [&str; 2] = ["/api/v1", "/api/v2"];
const LOG_TARGET: &str = "codeagent_session";

/// `GET /session` 的 query param；字段名与对外 API 一致。
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionQuery {
    directory: Option<String>,
    workspace: Option<String>,
}

/// `GET /session/{sessionID}` 的 query param：`parentSessionId` 给出时按「该父会话下的子代理会话」
/// 精确定位（父子关系由目录结构给出，见 `SubSession` 目标）。
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetQuery {
    /// 父会话 ID：给出即表示这条会话挂在它的 `subagents/` 下。
    parent_session_id: Option<String>,
}

/// `GET /session` 的其余筛选与分页参数，全部可选。
///
/// 数值参数按契约的 JSON number 形状收：`start`/`end`/`limit` 可以是小数，`offset` 是契约的
/// `i64`（`minimum: 0`）。转换集中在 [`list`] 里的三个函数，非法值一律 400，不把 serde 的原文
/// 转发给调用方。
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListQuery {
    #[serde(flatten)]
    common: SessionQuery,
    scope: Option<String>,
    path: Option<String>,
    roots: Option<bool>,
    start: Option<f64>,
    end: Option<f64>,
    search: Option<String>,
    limit: Option<f64>,
    #[serde(default)]
    offset: Option<i64>,
    include_worktrees: Option<bool>,
    exclude_current_session: Option<bool>,
    exclude_team: Option<bool>,
    include_archived: Option<bool>,
    /// 是否把子代理会话（转录落在父会话目录 `subagents/` 下）一并列出；缺省只列主转录。
    with_sub_session: Option<bool>,
}

/// 把会话端点注册到当前运行代次的 HTTP 路由上：列出、查询、删除会话与读取消息，V1 与 V2
/// 各注册一次，处理相同；activate 只存在于 v2 契约，因此只注册 v2。
///
/// `root` 是根访问视图：删除时用它解析 `session-archive` 是否在场。
#[allow(clippy::too_many_arguments)]
pub(crate) fn register(
    ctx: &cordis_plugin_sdk::PluginRunContext,
    http: &HttpRegistrar,
    sessions: Arc<SessionService>,
    local_sessions: Session,
    active: Arc<ActiveSessionService>,
    transcripts: Arc<TranscriptService>,
    settings: Option<SettingsProvider>,
    root: Context,
) -> io::Result<()> {
    for prefix in VERSIONS {
        let collection = format!("{prefix}/session");
        let by_id = format!("{prefix}/session/{{sessionID}}");
        let message_path = format!("{prefix}/session/{{sessionID}}/message");
        http.register(ctx, Method::GET, &collection, {
            let sessions = Arc::clone(&sessions);
            let active = Arc::clone(&active);
            move |Query(query): Query<ListQuery>| {
                let sessions = Arc::clone(&sessions);
                let active = Arc::clone(&active);
                async move { list(&sessions, &active, query).await }
            }
        })?;
        http.register(ctx, Method::GET, &by_id, {
            let sessions = Arc::clone(&sessions);
            let root = root.clone();
            move |Path(SessionGetPath { session_id }): Path<SessionGetPath>,
                  Query(query): Query<GetQuery>| {
                let sessions = Arc::clone(&sessions);
                let root = root.clone();
                async move { get(&sessions, &root, session_id, query.parent_session_id).await }
            }
        })?;
        http.register(ctx, Method::GET, &message_path, {
            let sessions = Arc::clone(&sessions);
            let local_sessions = local_sessions.clone();
            let transcripts = Arc::clone(&transcripts);
            let settings = settings.clone();
            move |Path(SessionMessagesPath { session_id }): Path<SessionMessagesPath>,
                  Query(query): Query<messages::MessagesQuery>| {
                let sessions = Arc::clone(&sessions);
                let local_sessions = local_sessions.clone();
                let transcripts = Arc::clone(&transcripts);
                let settings = settings.clone();
                async move {
                    messages::handle_messages(
                        &sessions,
                        &local_sessions,
                        &transcripts,
                        settings.as_ref(),
                        session_id,
                        query,
                    )
                    .await
                }
            }
        })?;
        http.register(ctx, Method::DELETE, &by_id, {
            let sessions = Arc::clone(&sessions);
            let active = Arc::clone(&active);
            let root = root.clone();
            move |Path(SessionDeletePath { session_id }): Path<SessionDeletePath>| {
                let sessions = Arc::clone(&sessions);
                let active = Arc::clone(&active);
                let root = root.clone();
                async move { delete(&sessions, &active, &root, session_id).await }
            }
        })?;
    }
    let activate_path = "/api/v2/session/{sessionID}/activate";
    http.register(ctx, Method::POST, activate_path, {
        let sessions = Arc::clone(&sessions);
        let active = Arc::clone(&active);
        let root = root.clone();
        move |Path(SessionSetActivePath { session_id }): Path<SessionSetActivePath>| {
            let sessions = Arc::clone(&sessions);
            let active = Arc::clone(&active);
            let root = root.clone();
            async move { activate(&sessions, &active, &root, session_id).await }
        }
    })?;
    Ok(())
}

async fn list(
    sessions: &SessionService,
    active: &ActiveSessionService,
    query: ListQuery,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    let scope = match query.scope.as_deref() {
        None | Some("") => None,
        Some("project") => Some(SessionScope::Project),
        Some("all") => Some(SessionScope::All),
        Some(_) => return Err(invalid_request("scope must be one of: project, all")),
    };
    let limit = count_param("limit", query.limit)?;
    // 剔除当前会话发生在分页之后：多取一条，剔除后再截断，页大小与偏移都不变。
    let current = match query.exclude_current_session {
        Some(true) => active.current().map(|session| session.session_id),
        _ => None,
    };
    let request_limit = match (&current, limit) {
        (Some(_), Some(limit)) => limit.checked_add(1),
        _ => limit,
    };
    let items = sessions
        .api
        .list_sessions(ListSessionsParams {
            directory: query.common.directory.map(Into::into),
            workspace_id: query.common.workspace.map(Into::into),
            scope,
            path: query.path.map(Into::into),
            roots: query.roots,
            start: millis_param("start", query.start)?,
            end: millis_param("end", query.end)?,
            search: query.search,
            limit: request_limit,
            offset: offset_param(query.offset)?,
            include_worktrees: query.include_worktrees,
            // 会话服务不持有活跃会话：当前会话由这里剔除，服务层不看这个字段。
            exclude_current_session: None,
            exclude_team: query.exclude_team,
            include_archived: query.include_archived,
            with_sub_session: query.with_sub_session,
        })
        .await
        .map_err(session_error)?;
    let mut items: Vec<_> = items.iter().map(session_json).collect();
    if let Some(current) = current {
        let current = current.as_str();
        items.retain(|item| item.get("id").and_then(serde_json::Value::as_str) != Some(current));
    }
    if let Some(limit) = limit {
        items.truncate(limit);
    }
    Ok(Json(items))
}

/// 毫秒时间戳参数：契约给的是 JSON number，小数向下取整；负数、非有限值与超出 `u64` 的值 400。
fn millis_param(name: &str, value: Option<f64>) -> Result<Option<u64>, ApiError> {
    let Some(value) = value else {
        return Ok(None);
    };
    let valid = value.is_finite() && (0.0..=u64::MAX as f64).contains(&value);
    valid
        .then_some(value as u64)
        .map(Some)
        .ok_or_else(|| invalid_request(format!("{name} must be a non-negative number of millis")))
}

/// 条数参数（`limit`）：契约给的是 JSON number，小数向下取整；负数、非有限值与超出 `usize` 的
/// 值 400。
fn count_param(name: &str, value: Option<f64>) -> Result<Option<usize>, ApiError> {
    let Some(value) = value else {
        return Ok(None);
    };
    let valid = value.is_finite() && (0.0..=usize::MAX as f64).contains(&value);
    valid
        .then_some(value as usize)
        .map(Some)
        .ok_or_else(|| invalid_request(format!("{name} must be a non-negative count")))
}

/// 偏移参数（`offset`）：契约是 `i64` 且 `minimum: 0`；负数按参数非法拒绝，而不是交给反序列化
/// 报一条与错误信封无关的错。
fn offset_param(value: Option<i64>) -> Result<Option<usize>, ApiError> {
    match value {
        None => Ok(None),
        Some(value) if value < 0 => Err(invalid_request("offset must be a non-negative count")),
        Some(value) => Ok(Some(value as usize)),
    }
}

async fn get(
    sessions: &SessionService,
    root: &Context,
    session_id: String,
    parent_session_id: Option<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    check_session_id(&session_id)?;
    let session_id = SessionId::from(session_id);
    ensure_session_exists(sessions, &session_id).await?;
    // 给出 `parentSessionId` 时按「该父会话目录下的子代理会话」精确定位：找不到就是 404。
    let response = match parent_session_id {
        None => sessions.api.get_session(&session_id).await,
        Some(parent) => {
            check_session_id(&parent)?;
            sessions
                .api
                .get_sub_session(&session_id, &SessionId::from(parent))
                .await
        }
    }
    .map_err(session_error)?;
    Ok(Json(
        dispatch_info_get_waterfall(root, session_json(&response)).await,
    ))
}

/// 设置当前活跃会话，并通知扩展子系统按实例下发新的 `active`。
async fn activate(
    sessions: &SessionService,
    active: &ActiveSessionService,
    root: &Context,
    session_id: String,
) -> Result<Json<SessionSetActiveResponse200>, ApiError> {
    check_session_id(&session_id)?;
    let session_id = SessionId::from(session_id);
    ensure_session_exists(sessions, &session_id).await?;
    let response = sessions
        .api
        .get_session(&session_id)
        .await
        .map_err(session_error)?;
    let next = ActiveSession {
        session_id: response.info.id,
        cwd: response.info.directory,
    };
    active.set(Some(next.clone()));
    if let Err(error) =
        root.emit::<ActiveSessionChangedEvent>(ActiveSessionChanged { active: Some(next) })
    {
        tracing::warn!(
            target: LOG_TARGET,
            error = %error,
            "active_session_changed_publish_failed"
        );
    }
    Ok(Json(true))
}

/// 删除会话：关闭它，再删除它的元数据与转录文件。
///
/// `session-archive` 在场时经它删除：删除前先尽力等待在途的标题生成（AR-SA-04），再走会话
/// 服务的删除管线。它不在场时直接调用会话服务的删除管线，两个路径返回相同的结果。
async fn delete(
    sessions: &SessionService,
    active: &ActiveSessionService,
    root: &Context,
    session_id: String,
) -> Result<Json<SessionDeleteResponse200>, ApiError> {
    check_session_id(&session_id)?;
    let session_id = SessionId::from(session_id);
    ensure_session_exists(sessions, &session_id).await?;
    if let Ok(archive) = root.get::<SessionArchiveService>() {
        let deleted_id = session_id.clone();
        archive
            .call_async(|archive, _| async move {
                archive
                    .api
                    .delete_session(&deleted_id, DELETE_TIMEOUT)
                    .await
            })
            .await
            .map_err(|_| ApiError::internal("session deletion failed"))?
            .map_err(archive_error)?;
        clear_active_if_current(active, root, &session_id);
        return Ok(Json(true));
    }
    sessions
        .api
        .delete_session(&session_id)
        .await
        .map_err(session_error)?;
    clear_active_if_current(active, root, &session_id);
    Ok(Json(true))
}

fn clear_active_if_current(active: &ActiveSessionService, root: &Context, session_id: &SessionId) {
    if !active
        .current()
        .is_some_and(|current| current.session_id == *session_id)
    {
        return;
    }
    active.set(None);
    if let Err(error) =
        root.emit::<ActiveSessionChangedEvent>(ActiveSessionChanged { active: None })
    {
        tracing::warn!(
            target: LOG_TARGET,
            error = %error,
            "active_session_changed_publish_failed"
        );
    }
}

/// 经 `session-archive` 删除失败时按语义映射状态码。
fn archive_error(error: ArchiveError) -> ApiError {
    match error {
        ArchiveError::InvalidSessionId => {
            ApiError::invalid_request("session.invalid_request", "invalid session id")
        }
        ArchiveError::NotFound => ApiError::not_found("session.not_found", "session not found"),
        ArchiveError::Persistence(_) => ApiError::internal("session deletion failed"),
    }
}

fn invalid_request(message: impl Into<String>) -> ApiError {
    ApiError::invalid_request("session.invalid_request", message)
}

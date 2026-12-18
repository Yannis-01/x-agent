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

use super::super::session_view::{
    check_session_id, dispatch_info_get_waterfall, session_error, session_json,
};
use crate::codeagent::compact::COMPACT_SUMMARY_PREFIX;
use crate::codeagent::session::view;
use crate::codeagent::session::{display, pre_compact};
use crate::codeagent::session_archive::DELETE_TIMEOUT;
use agent_plugin_http::{ApiError, HttpRegistrar, Json, Method, Path, Query};
use configuration_and_feature_flags_contracts::services::SettingsProvider;
use context_management_contracts::session::MessageExt;
use context_management_contracts::session::service::{
    ActiveSession, ActiveSessionChanged, ActiveSessionChangedEvent, ActiveSessionService,
};
use context_management_contracts::session::service::{SessionArchiveService, SessionService};
use context_management_contracts::session::session::SessionScope;
use context_management_contracts::session::session_archive::ArchiveError;
use context_management_contracts::session::{
    ConversationMessage, ListSessionsParams, Message, MessageBlock, SessionError,
};
use context_management_contracts::transcript::service::TranscriptService;
use cordis_plugin_sdk::Context;
use core_contracts::SessionId;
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

/// `GET /session/{session_id}` 的 query param：`parentSessionId` 给出时按「该父会话下的子代理会话」
/// 精确定位（父子关系由目录结构给出，见 `SubSession` 目标）。
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetQuery {
    /// 父会话 ID：给出即表示这条会话挂在它的 `subagents/` 下。
    parent_session_id: Option<String>,
}

/// `GET /session/{session_id}/message` 的 query param：`parentSessionId` 给出时按「该父会话下的
/// 子代理会话」精确打开，会话未登记时据此定位转录（见 `SubSession` 目标）。
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MessagesQuery {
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
/// 各注册一次，处理相同。
///
/// `root` 是根访问视图：删除时用它解析 `session-archive` 是否在场。
pub(crate) fn register(
    ctx: &cordis_plugin_sdk::PluginRunContext,
    http: &HttpRegistrar,
    sessions: Arc<SessionService>,
    active: Arc<ActiveSessionService>,
    transcripts: Arc<TranscriptService>,
    settings: Option<SettingsProvider>,
    root: Context,
) -> io::Result<()> {
    for prefix in VERSIONS {
        let collection = format!("{prefix}/session");
        let by_id = format!("{prefix}/session/{{session_id}}");
        let message_path = format!("{prefix}/session/{{session_id}}/message");
        let activate_path = format!("{prefix}/session/{{session_id}}/activate");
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
            move |Path(session_id): Path<String>, Query(query): Query<GetQuery>| {
                let sessions = Arc::clone(&sessions);
                let root = root.clone();
                async move { get(&sessions, &root, session_id, query.parent_session_id).await }
            }
        })?;
        http.register(ctx, Method::GET, &message_path, {
            let sessions = Arc::clone(&sessions);
            let transcripts = Arc::clone(&transcripts);
            let settings = settings.clone();
            move |Path(session_id): Path<String>, Query(query): Query<MessagesQuery>| {
                let sessions = Arc::clone(&sessions);
                let transcripts = Arc::clone(&transcripts);
                let settings = settings.clone();
                async move {
                    messages(
                        &sessions,
                        &transcripts,
                        settings.as_ref(),
                        session_id,
                        query.parent_session_id,
                    )
                    .await
                }
            }
        })?;
        http.register(ctx, Method::DELETE, &by_id, {
            let sessions = Arc::clone(&sessions);
            let active = Arc::clone(&active);
            let root = root.clone();
            move |Path(session_id): Path<String>| {
                let sessions = Arc::clone(&sessions);
                let active = Arc::clone(&active);
                let root = root.clone();
                async move { delete(&sessions, &active, &root, session_id).await }
            }
        })?;
        http.register(ctx, Method::POST, &activate_path, {
            let sessions = Arc::clone(&sessions);
            let active = Arc::clone(&active);
            let root = root.clone();
            move |Path(session_id): Path<String>| {
                let sessions = Arc::clone(&sessions);
                let active = Arc::clone(&active);
                let root = root.clone();
                async move { activate(&sessions, &active, &root, session_id).await }
            }
        })?;
    }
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
) -> Result<Json<bool>, ApiError> {
    check_session_id(&session_id)?;
    let session_id = SessionId::from(session_id);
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
) -> Result<Json<bool>, ApiError> {
    check_session_id(&session_id)?;
    let session_id = SessionId::from(session_id);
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

/// 读取会话消息。会话未登记（例如进程重启后尚未加载，或已被关闭）时先从转录恢复：
/// 它仍出现在会话列表与详情里，消息不应因此读不到。没有可恢复的转录时仍是 404。
///
/// `parentSessionId` 给出时按「该父会话目录下的子代理会话」精确打开：父会话不对应或转录不存在
/// 就是 404；缺省时与变更前完全一致（按会话 ID 定位，含全局扫描兜底）。
///
/// `showPreCompactMessages`（默认 `true`）决定展示消息从哪来：打开时按展示视角读转录全量
/// （压缩不执行消息替换，压缩前的消息也在），关闭时直接用会话的模型视图（压缩后的列表）；
/// 环境变量 `CODEAGENT3_DISABLE_PRECOMPACT_SKIP` 为真值时强制按前者。
async fn messages(
    sessions: &SessionService,
    transcripts: &TranscriptService,
    settings: Option<&SettingsProvider>,
    session_id: String,
    parent_session_id: Option<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    check_session_id(&session_id)?;
    let session_id = SessionId::from(session_id);
    // 父会话断言同样是会话 ID：形状非法按 400，不拿它去拼路径。
    let parent_session_id = match parent_session_id {
        Some(parent) => {
            check_session_id(&parent)?;
            Some(SessionId::from(parent))
        }
        None => None,
    };
    // 模型视图：压缩后的消息列表。会话未登记时先按断言打开，顺带拿到工作目录。
    let mut view = match sessions.api.get_session_messages(&session_id, None) {
        Ok(view) => view,
        Err(SessionError::NotFound) => {
            sessions
                .api
                .open_session(&session_id, None, parent_session_id.as_ref())
                .await
                .map_err(session_error)?;
            sessions
                .api
                .get_session_messages(&session_id, None)
                .map_err(session_error)?
        }
        Err(error) => return Err(session_error(error)),
    };
    // 展示视角与模型视图不是同一份数据：压缩过且要求展示压缩前消息时，按展示视角重读转录。
    let messages = display_messages(
        sessions,
        transcripts,
        settings,
        &session_id,
        parent_session_id.as_ref(),
        std::mem::take(&mut view.messages),
    )
    .await;
    // 工具结果在后续消息里，先按调用 ID 建索引，供工具 part 合并成完成或失败状态。
    let mut results: std::collections::HashMap<&str, (&Message, &MessageBlock)> =
        std::collections::HashMap::new();
    for message in &messages {
        for block in message.blocks() {
            if let MessageBlock::ToolResult { tool_use_id, .. } = block {
                results.insert(tool_use_id.as_str(), (message, block));
            }
        }
    }
    let parents = assistant_parents(&messages);
    // 契约是 `MessageWithPartsArrayWithCursor`：`data` 加前后页游标。本端点不分页，游标恒为
    // null（契约里两端的 null 表示没有更多数据）。`is_mute` 的消息（例如运行时自己产生的任务通知）
    // 不让上层感知：它的创建与移除不发消息事件，这里也不返回它。
    // 运行时按内容块分别写入一次回复：思考、正文和每个工具调用各是一个转录条目，`info.id`
    // 相同。线上结构用 `id` 唯一标识一条消息，客户端按它索引片段，所以合并后再返回。
    let data: Vec<serde_json::Value> = merge_message_entries(
        messages
            .iter()
            .filter(|message| !message.head().is_mute)
            .filter_map(|message| {
                let parent = parents.get(message.head().id.0.as_str()).copied();
                message_with_parts(session_id.as_str(), message, &results, parent)
            })
            .collect(),
    );
    Ok(Json(serde_json::json!({
        "data": data,
        "cursor": { "previous": serde_json::Value::Null, "next": serde_json::Value::Null },
    })))
}

/// 每条助手消息回复的消息：取它前面最近的一条用户输入或工具结果。
///
/// 只有用户输入和工具结果开始一轮回复。请求组装期写进会话的附件和扩展消息（日期、上一轮用量、
/// 技能清单等）是同一次请求的输入，不改变这一轮的归属——把它们当父消息会让客户端把回复归到
/// 附件上，那一轮就被判成没有回答。静音消息既不出现也不发消息事件，不参与归属。
///
/// 客户端先靠 `message.created` 认定一轮，再按父消息把正文挂上去；只走查询接口的客户端
/// （例如历史刷新）只有这里的 `parentID` 可用。
fn assistant_parents<'a>(messages: &'a [Message]) -> std::collections::HashMap<&'a str, &'a str> {
    let mut parents: std::collections::HashMap<&str, &str> = std::collections::HashMap::new();
    let mut last_user_side: Option<&str> = None;
    for message in messages {
        if message.head().is_mute {
            continue;
        }
        match message {
            Message::Assistant(_) => {
                if let Some(parent) = last_user_side {
                    parents.insert(message.head().id.0.as_str(), parent);
                }
            }
            Message::User(_) | Message::Tool(_) => {
                last_user_side = Some(message.head().id.0.as_str());
            }
            Message::Attachment(_)
            | Message::Extension(_)
            | Message::System(_)
            | Message::CompactBoundary(_)
            | Message::RevertBoundary(_) => {}
        }
    }
    parents
}

/// 合并同一条消息的多个转录条目。
///
/// 一次模型回复的思考、正文和每个工具调用是分开写入的转录条目，`info.id` 都是这次回复的
/// 标识。线上结构里 `id` 唯一标识一条消息、`parts` 是它的全部片段：重复的 `id` 会让按 `id`
/// 建索引的客户端只认第一条（正文随之丢失），所以这里合并成一个元素——`parts` 按写入顺序
/// 串接并重新编号，`info` 取后写入的那条（用量与结束原因在最后一个块上），`time.created`
/// 保留最早的一条。
fn merge_message_entries(entries: Vec<serde_json::Value>) -> Vec<serde_json::Value> {
    let mut positions: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut merged: Vec<serde_json::Value> = Vec::with_capacity(entries.len());
    for entry in entries {
        let id = entry["info"]["id"].as_str().unwrap_or_default().to_owned();
        match positions.get(&id).copied() {
            Some(position) => {
                let created = merged[position]["info"]["time"]["created"].clone();
                let mut parts = merged[position]["parts"].take();
                if let (Some(target), Some(extra)) =
                    (parts.as_array_mut(), entry["parts"].as_array())
                {
                    target.extend(extra.iter().cloned());
                }
                merged[position]["parts"] = parts;
                merged[position]["info"] = entry["info"].clone();
                merged[position]["info"]["time"]["created"] = created;
            }
            None => {
                positions.insert(id, merged.len());
                merged.push(entry);
            }
        }
    }
    // 片段的 `id` 是「消息 ID + 序号」：合并后按合并结果重新编号，避免不同条目里的同号片段
    // 撞名。
    for entry in &mut merged {
        let Some(id) = entry["info"]["id"].as_str().map(str::to_owned) else {
            continue;
        };
        let Some(parts) = entry["parts"].as_array_mut() else {
            continue;
        };
        for (index, part) in parts.iter_mut().enumerate() {
            part["id"] = serde_json::json!(format!("{id}-{index}"));
        }
    }
    merged
}

/// `/message` 要展示的消息列表。
///
/// 会话没压缩过时展示与模型视图完全一致，省掉一次转录读；压缩过且 `showPreCompactMessages`
/// 打开时按展示视角重读转录（压缩不执行消息替换），压缩前的消息因此也在。读失败按模型视图
/// 降级——展示少一段，但不会凭空多出模型上下文里没有的消息。
async fn display_messages(
    sessions: &SessionService,
    transcripts: &TranscriptService,
    settings: Option<&SettingsProvider>,
    session_id: &SessionId,
    parent_session_id: Option<&SessionId>,
    model_view: Vec<Message>,
) -> Vec<Message> {
    let has_boundary = model_view
        .iter()
        .any(|message| matches!(message, Message::CompactBoundary(_)));
    if !has_boundary {
        return model_view;
    }
    let directory = sessions.api.get_cwd(session_id).ok();
    if !pre_compact::show_pre_compact_messages(settings, directory.as_deref()).await {
        return model_view;
    }
    match display::pre_compact_messages(transcripts, session_id, parent_session_id).await {
        Ok(messages) if !messages.is_empty() => messages,
        Ok(_) => model_view,
        Err(error) => {
            tracing::warn!(
                target: "codeagent_session",
                session_id = session_id.as_str(),
                error = ?error,
                "session_display_messages_read_failed"
            );
            model_view
        }
    }
}

fn invalid_request(message: impl Into<String>) -> ApiError {
    ApiError::invalid_request("session.invalid_request", message)
}

/// `/session/{id}/message` 的元素，`core-wire` 的 `MessageWithParts`：`info` 加 `parts`。
///
/// `core-wire` 只有 user 与 assistant 两种消息：工具结果在转录里按 user 消息保存，同样归入
/// user；附件和扩展消息显示为 user 消息。system 消息和两个边界没有对应的线上结构，整条跳过。
fn message_with_parts(
    session_id: &str,
    message: &Message,
    results: &std::collections::HashMap<&str, (&Message, &MessageBlock)>,
    parent_id: Option<&str>,
) -> Option<serde_json::Value> {
    let info = message_info(session_id, message, parent_id)?;
    let parts: Vec<serde_json::Value> = match message {
        // 附件和扩展消息的片段由消息上的片段类型和元数据按固定规则得到；没有片段类型、或者
        // 得到的片段不合法时整条不输出，消息里保存的元数据不对外暴露。
        Message::Attachment(body) | Message::Extension(body) => {
            view::attachment_parts(session_id, body)?
        }
        message => message
            .blocks()
            .iter()
            .enumerate()
            .filter_map(|(index, block)| {
                part_json(
                    session_id,
                    &message.head().id.0,
                    message,
                    index,
                    block,
                    results,
                )
            })
            .collect(),
    };
    Some(serde_json::json!({ "info": info, "parts": parts }))
}

/// `UserMessage` / `AssistantMessage`：两者的 `time` 都带必填的 `created`。助手消息带
/// `parentID`——它回复的那条用户侧消息；`core-wire` 的 `UserMessage` 没有这个字段。
fn message_info(
    session_id: &str,
    message: &Message,
    parent_id: Option<&str>,
) -> Option<serde_json::Value> {
    let head = message.head();
    let created = created_millis(&head.timestamp);
    match message {
        Message::User(_) | Message::Tool(_) | Message::Attachment(_) | Message::Extension(_) => {
            let mut info = serde_json::json!({
                "id": head.id.0,
                "sessionID": session_id,
                "role": "user",
                "time": { "created": created },
                // user 消息必填的模型、接入方与代理标识没有数据来源，留空。
                "modelID": "",
                "providerID": "",
                "agent": "",
            });
            if is_compact_summary(message) {
                info["isCompactSummary"] = serde_json::json!(true);
            }
            Some(info)
        }
        Message::Assistant(body) => {
            let mut info = serde_json::json!({
                "id": head.id.0,
                "sessionID": session_id,
                "role": "assistant",
                "time": { "created": created },
            });
            if let Some(parent_id) = parent_id {
                info["parentID"] = serde_json::json!(parent_id);
            }
            if let Some(usage) = body.usage {
                info["tokens"] = serde_json::json!({
                    "input": usage.input_tokens,
                    "output": usage.output_tokens,
                    "cacheWrite": usage.cache_creation_input_tokens,
                    "cacheRead": usage.cache_read_input_tokens,
                });
            }
            if body.is_api_error {
                info["error"] = serde_json::json!({ "message": text_of(message) });
            }
            if let Some(finish) = finish_of(body) {
                info["finish"] = serde_json::json!(finish);
            }
            Some(info)
        }
        Message::System(_) | Message::CompactBoundary(_) | Message::RevertBoundary(_) => None,
    }
}

/// 消息里各文本块的内容，用换行连接。
fn text_of(message: &Message) -> String {
    message
        .blocks()
        .iter()
        .filter_map(|block| match block {
            MessageBlock::Text { text } | MessageBlock::Thinking { thinking: text } => {
                Some(text.as_str())
            }
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// 结束原因。API 出错按契约记 `error`，正常结束记 `completed`。
fn finish_of(body: &ConversationMessage) -> Option<&'static str> {
    if body.is_api_error {
        Some("error")
    } else if body.stop_reason.is_some() {
        Some("completed")
    } else {
        None
    }
}

/// 时间戳转毫秒（`core-wire` 用 `f64` 秒级 Unix 毫秒）。解析失败时用 0。
fn created_millis(timestamp: &str) -> f64 {
    chrono::DateTime::parse_from_rfc3339(timestamp)
        .map(|time| time.timestamp_millis() as f64)
        .unwrap_or_default()
}

/// 摘要消息：压缩把整段历史替换成一条带 `isCompactSummary` 标记的用户消息。
fn is_compact_summary(message: &Message) -> bool {
    message
        .head()
        .meta
        .get("isCompactSummary")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
}

/// 内容块对应的 `core-wire` part：文本、推理与工具调用；其余块没有对应的线上结构（图片、
/// 文档缺 `mime`/`url` 来源），不输出。
fn part_json(
    session_id: &str,
    message_id: &str,
    message: &Message,
    index: usize,
    block: &MessageBlock,
    results: &std::collections::HashMap<&str, (&Message, &MessageBlock)>,
) -> Option<serde_json::Value> {
    let id = format!("{message_id}-{index}");
    let created = created_millis(&message.head().timestamp);
    match block {
        MessageBlock::Text { text } => {
            // 压缩摘要在会话里带内部前缀；线上正文与 SSE/v2 响应保持逐字一致。
            let text = if is_compact_summary(message) {
                text.strip_prefix(COMPACT_SUMMARY_PREFIX).unwrap_or(text)
            } else {
                text.as_str()
            };
            Some(view::text_part(session_id, message_id, index, text))
        }
        MessageBlock::Thinking { thinking: text } => Some(serde_json::json!({
            "id": id,
            "sessionID": session_id,
            "messageID": message_id,
            "type": "reasoning",
            "text": text,
            "time": { "start": created },
        })),
        MessageBlock::ToolUse {
            id: call_id,
            name,
            input,
        } => {
            let input_map = input.as_object().cloned().unwrap_or_default();
            let start = created;
            // 工具结果为 `completed` 或 `error`；调用还没有结果时是 `pending`。
            let state = match results.get(call_id.as_str()) {
                Some((
                    result_message,
                    MessageBlock::ToolResult {
                        content, is_error, ..
                    },
                )) => {
                    let end = created_millis(&result_message.head().timestamp);
                    let text = content
                        .as_str()
                        .map_or_else(|| content.to_string(), str::to_owned);
                    if *is_error {
                        serde_json::json!({
                            "status": "error",
                            "input": input_map,
                            "error": text,
                            "time": { "start": start, "end": end },
                        })
                    } else {
                        serde_json::json!({
                            "status": "completed",
                            "input": input_map,
                            "output": text,
                            "title": name,
                            "metadata": {},
                            "time": { "start": start, "end": end },
                        })
                    }
                }
                _ => serde_json::json!({
                    "status": "pending",
                    "input": input_map,
                    "raw": input.to_string(),
                }),
            };
            Some(serde_json::json!({
                "id": id,
                "sessionID": session_id,
                "messageID": message_id,
                "type": "tool",
                "callID": call_id.as_str(),
                "tool": name,
                "state": state,
            }))
        }
        // 工具结果已经并入对应的 tool part，不再单独出 part。
        MessageBlock::ToolResult { .. } => None,
        MessageBlock::Image { value: _ } | MessageBlock::Document { value: _ } => None,
    }
}

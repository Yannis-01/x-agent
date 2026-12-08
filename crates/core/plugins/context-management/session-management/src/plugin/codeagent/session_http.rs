//! 会话的 HTTP 端点，按对外 API 设计实现：列出、查询、删除会话与读取消息。
//!
//! 创建会话由 `session-controller` 负责；其余会话端点留在会话插件里，由 [`super::SessionPlugin`]
//! 在 `apply` 中经 `HttpServerService` 注册，随插件的运行代次一起生效和退役。
//!
//! 契约里的会话与消息类型是进程内结构，不是传输类型；这里按对外 API 的字段名投影为 JSON。
//! 错误统一使用 `ApiError` 信封：参数非法 400，会话不存在 404，其余 500。

use crate::codeagent::compact::COMPACT_SUMMARY_PREFIX;
use crate::codeagent::session::pre_compact;
use agent_plugin_http::{ApiError, HttpRegistrar, Json, Method, Path, Query};
use axum::Extension;
use configuration_and_feature_flags_contracts::services::SettingsProvider;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::session::SessionScope;
use context_management_contracts::session::{
    ListSessionsParams, Message, MessageBlock, MessageKind, MessageRole, SessionError,
    SessionResponse,
};
use context_management_contracts::transcript::TranscriptError;
use context_management_contracts::validate_session_id;
use cordis_plugin_sdk::ServiceRef;
use core_contracts::SessionId;
use core_wire::responses::session::SessionModel;
use model_selection_contracts::{TranscriptModelError, TranscriptModelSelection};
use serde::Deserialize;
use std::{io, sync::Arc};

/// 注册的 API 版本前缀。两个版本的会话端点参数与响应格式相同（见 `core-openapi` 的 v1/v2
/// 定义），这里为同一组处理各注册一次。
const VERSIONS: [&str; 2] = ["/api/v1", "/api/v2"];

/// `GET /session` 的 query param；字段名与对外 API 一致。
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionQuery {
    directory: Option<String>,
    workspace: Option<String>,
}

/// `GET /session` 的其余筛选与分页参数，全部可选。
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListQuery {
    #[serde(flatten)]
    common: SessionQuery,
    scope: Option<String>,
    path: Option<String>,
    roots: Option<bool>,
    start: Option<u64>,
    end: Option<u64>,
    search: Option<String>,
    limit: Option<usize>,
    #[serde(default)]
    offset: Option<usize>,
    include_worktrees: Option<bool>,
    exclude_current_session: Option<bool>,
    exclude_team: Option<bool>,
    include_archived: Option<bool>,
}

/// 把会话端点注册到当前运行代次。V2 会话详情可附带宿主授权读取的模型选择。
pub(crate) fn register(
    ctx: &cordis_plugin_sdk::PluginRunContext,
    http: &HttpRegistrar,
    sessions: Arc<SessionService>,
    settings: Option<SettingsProvider>,
) -> io::Result<()> {
    for prefix in VERSIONS {
        let collection = format!("{prefix}/session");
        let by_id = format!("{prefix}/session/{{session_id}}");
        let message_path = format!("{prefix}/session/{{session_id}}/message");
        http.register(ctx, Method::GET, &collection, {
            let sessions = Arc::clone(&sessions);
            move |Query(query): Query<ListQuery>| {
                let sessions = Arc::clone(&sessions);
                async move { list(&sessions, query).await }
            }
        })?;
        http.register(ctx, Method::GET, &by_id, {
            let sessions = Arc::clone(&sessions);
            move |Path(session_id): Path<String>,
                  model_reader: Option<Extension<ServiceRef<TranscriptModelSelection>>>| {
                let sessions = Arc::clone(&sessions);
                let model_reader = model_reader
                    .filter(|_| prefix == "/api/v2")
                    .map(|Extension(reader)| reader);
                async move { get(&sessions, session_id, model_reader).await }
            }
        })?;
        http.register(ctx, Method::DELETE, &by_id, {
            let sessions = Arc::clone(&sessions);
            move |Path(session_id): Path<String>| {
                let sessions = Arc::clone(&sessions);
                async move { delete(&sessions, session_id).await }
            }
        })?;
        http.register(ctx, Method::GET, &message_path, {
            let sessions = Arc::clone(&sessions);
            let settings = settings.clone();
            move |Path(session_id): Path<String>| {
                let sessions = Arc::clone(&sessions);
                let settings = settings.clone();
                async move { messages(&sessions, settings.as_ref(), session_id).await }
            }
        })?;
    }
    Ok(())
}

async fn list(
    sessions: &SessionService,
    query: ListQuery,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    let scope = match query.scope.as_deref() {
        None | Some("") => None,
        Some("project") => Some(SessionScope::Project),
        Some("all") => Some(SessionScope::All),
        Some(_) => return Err(invalid_request("scope must be one of: project, all")),
    };
    let items = sessions
        .api
        .list_sessions(ListSessionsParams {
            directory: query.common.directory.map(Into::into),
            workspace_id: query.common.workspace.map(Into::into),
            scope,
            path: query.path.map(Into::into),
            roots: query.roots,
            start: query.start,
            end: query.end,
            search: query.search,
            limit: query.limit,
            offset: query.offset,
            include_worktrees: query.include_worktrees,
            exclude_current_session: query.exclude_current_session,
            exclude_team: query.exclude_team,
            include_archived: query.include_archived,
        })
        .await
        .map_err(session_error)?;
    Ok(Json(items.iter().map(session_json).collect()))
}

async fn get(
    sessions: &SessionService,
    session_id: String,
    model_reader: Option<ServiceRef<TranscriptModelSelection>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    check_session_id(&session_id)?;
    let session_id = SessionId::from(session_id);
    let response = sessions
        .api
        .get_session(&session_id)
        .await
        .map_err(session_error)?;
    let mut value = session_json(&response);
    if let Some(reader) = model_reader {
        match reader
            .call_async(|reader, _| async move { reader.0.get(&session_id).await })
            .await
        {
            Ok(Ok(Some(model))) => {
                value["model"] = serde_json::json!(SessionModel {
                    provider_id: model.provider_id,
                    id: model.model_id,
                    variant: None,
                });
            }
            Ok(Ok(None) | Err(TranscriptModelError::SessionNotFound)) => {}
            Ok(Err(TranscriptModelError::Unavailable)) | Err(_) => {
                tracing::warn!("session detail could not read the saved model");
            }
        }
    }
    Ok(Json(value))
}

/// 删除会话：关闭它，再删除它的元数据与转录文件。
async fn delete(sessions: &SessionService, session_id: String) -> Result<Json<bool>, ApiError> {
    check_session_id(&session_id)?;
    let session_id = SessionId::from(session_id);
    sessions
        .api
        .delete_session(&session_id)
        .await
        .map_err(session_error)?;
    Ok(Json(true))
}

/// 读取会话消息。会话未登记（例如进程重启后尚未加载，或已被关闭）时先从转录恢复：
/// 它仍出现在会话列表与详情里，消息不应因此读不到。没有可恢复的转录时仍是 404。
///
/// `showPreCompactMessages`（默认 `true`）决定展示范围：关闭时丢弃最后一个压缩边界之前的消息，
/// 只留下压缩摘要与之后的消息；环境变量 `CODEAGENT3_DISABLE_PRECOMPACT_SKIP` 为真值时强制保留。
async fn messages(
    sessions: &SessionService,
    settings: Option<&SettingsProvider>,
    session_id: String,
) -> Result<Json<serde_json::Value>, ApiError> {
    check_session_id(&session_id)?;
    let session_id = SessionId::from(session_id);
    let mut view = match sessions.api.get_session_messages(&session_id, None) {
        Ok(view) => view,
        Err(SessionError::NotFound) => {
            sessions
                .api
                .open_session(&session_id, None)
                .await
                .map_err(session_error)?;
            sessions
                .api
                .get_session_messages(&session_id, None)
                .map_err(session_error)?
        }
        Err(error) => return Err(session_error(error)),
    };
    // 没有压缩边界的会话不必读设置：两个分支的结果完全相同。
    let has_boundary = view
        .messages
        .iter()
        .any(|message| message.kind == MessageKind::CompactBoundary);
    let directory = sessions.api.get_cwd(&session_id).ok();
    if has_boundary && !pre_compact::show_pre_compact_messages(settings, directory.as_deref()).await
    {
        pre_compact::drop_pre_compact_messages(&mut view.messages);
    }
    // 工具结果在后续消息里，先按调用 ID 建索引，供工具 part 合并成完成或失败状态。
    let mut results: std::collections::HashMap<&str, (&Message, &MessageBlock)> =
        std::collections::HashMap::new();
    for message in &view.messages {
        for block in &message.content {
            if let MessageBlock::ToolResult { tool_use_id, .. } = block {
                results.insert(tool_use_id.0.as_str(), (message, block));
            }
        }
    }
    // 契约是 `MessageWithPartsArrayWithCursor`：`data` 加前后页游标。本端点不分页，游标恒为
    // null（契约里两端的 null 表示没有更多数据）。
    let data: Vec<serde_json::Value> = view
        .messages
        .iter()
        .filter_map(|message| message_with_parts(session_id.as_str(), message, &results))
        .collect();
    Ok(Json(serde_json::json!({
        "data": data,
        "cursor": { "previous": serde_json::Value::Null, "next": serde_json::Value::Null },
    })))
}

/// 转录存储只接受 UUID 形状的会话 ID；其它 ID 在触碰存储前按参数非法拒绝，
/// 以免被存储层报成“后端不可用”。
fn check_session_id(session_id: &str) -> Result<(), ApiError> {
    if validate_session_id(&SessionId::from(session_id.to_owned())).is_ok() {
        Ok(())
    } else {
        Err(invalid_request("invalid session id"))
    }
}

fn invalid_request(message: &str) -> ApiError {
    ApiError::invalid_request("session.invalid_request", message)
}

fn session_error(error: SessionError) -> ApiError {
    match error {
        SessionError::InvalidInput(detail) => {
            ApiError::invalid_request("session.invalid_request", detail)
        }
        SessionError::NotFound => ApiError::not_found("session.not_found", "session not found"),
        SessionError::Transcript(TranscriptError::BackendUnavailable { session_id }) => {
            // 存储层用 `BackendUnavailable` 同时表示“ID 非法”和“后端未注册”；ID 非法属于入参问题。
            if session_id.is_empty()
                || validate_session_id(&SessionId::from(session_id.clone())).is_err()
            {
                ApiError::invalid_request("session.invalid_request", "invalid session id")
            } else {
                ApiError::internal("transcript backend unavailable")
            }
        }
        SessionError::Transcript(error) => ApiError::internal(format!("{error:?}")),
        SessionError::PersistenceDisabled => {
            ApiError::invalid_request("session.invalid_request", "session persistence is disabled")
        }
        other => ApiError::internal(format!("{other:?}")),
    }
}

fn session_json(item: &SessionResponse) -> serde_json::Value {
    let time = &item.info.time;
    // 契约的 time 只有 created/updated/compacting/archived，且都是数字；内部 archived 是时间
    // 字符串，类型对不上，不输出。
    let mut time_json = serde_json::json!({
        "created": time.created.map(|millis| millis as f64).unwrap_or_default(),
    });
    if let Some(updated) = time.updated {
        time_json["updated"] = serde_json::json!(updated as f64);
    }
    let mut value = serde_json::json!({
        "id": item.info.id.to_string(),
        // `slug` 在契约里是必填字符串；会话没有单独的短名来源，用 ID 代替。
        "slug": item.info.id.to_string(),
        "directory": item.info.directory.to_string_lossy(),
        "projectID": item.info.project_id,
        "version": item.info.version.clone().unwrap_or_default(),
        "time": time_json,
        // 契约的 title 是必填字符串。
        "title": item.title.clone().unwrap_or_default(),
        "tag": item.tag,
        "metadata": item.metadata,
        "fileSize": item.file_size,
        "messageCount": item.message_count,
    });
    // 契约用 `present` 解析可选字段，null 会被当成类型错误；没有父会话时省略这个键。
    if let Some(parent) = item.info.parent_id.as_ref() {
        value["parentID"] = serde_json::json!(parent.to_string());
    }
    value
}

/// `/session/{id}/message` 的元素，`core-wire` 的 `MessageWithParts`：`info` 加 `parts`。
///
/// `core-wire` 只有 user 与 assistant 两种消息：工具结果在转录里按 user 消息保存，同样归入
/// user；system 角色没有对应的线上结构，整条跳过。
fn message_with_parts(
    session_id: &str,
    message: &Message,
    results: &std::collections::HashMap<&str, (&Message, &MessageBlock)>,
) -> Option<serde_json::Value> {
    let info = message_info(session_id, message)?;
    let parts: Vec<serde_json::Value> = message
        .content
        .iter()
        .enumerate()
        .filter_map(|(index, block)| {
            part_json(session_id, &message.id.0, message, index, block, results)
        })
        .collect();
    Some(serde_json::json!({ "info": info, "parts": parts }))
}

/// `UserMessage` / `AssistantMessage`：两者的 `time` 都带必填的 `created`。
fn message_info(session_id: &str, message: &Message) -> Option<serde_json::Value> {
    let created = created_millis(&message.timestamp);
    match message.role {
        MessageRole::System => None,
        MessageRole::User | MessageRole::Tool => {
            let mut info = serde_json::json!({
                "id": message.id.0,
                "sessionID": session_id,
                "role": "user",
                "time": { "created": created },
                // user 消息必填的模型、接入方与代理标识没有数据来源，留空。
                "modelID": "",
                "providerID": "",
                "agent": "",
            });
            if message
                .meta
                .get("isCompactSummary")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
            {
                info["isCompactSummary"] = serde_json::json!(true);
            }
            Some(info)
        }
        MessageRole::Assistant => {
            let mut info = serde_json::json!({
                "id": message.id.0,
                "sessionID": session_id,
                "role": "assistant",
                "time": { "created": created },
            });
            if let Some(usage) = message.usage {
                info["tokens"] = serde_json::json!({
                    "input": usage.input_tokens,
                    "output": usage.output_tokens,
                    "cacheWrite": usage.cache_creation_input_tokens,
                    "cacheRead": usage.cache_read_input_tokens,
                });
            }
            if message.is_api_error {
                info["error"] = serde_json::json!({ "message": text_of(message) });
            }
            if let Some(finish) = finish_of(message) {
                info["finish"] = serde_json::json!(finish);
            }
            Some(info)
        }
    }
}

/// 消息里各文本块的内容，用换行连接。
fn text_of(message: &Message) -> String {
    message
        .content
        .iter()
        .filter_map(|block| match block {
            MessageBlock::Text(text) | MessageBlock::Thinking(text) => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// 结束原因。API 出错按契约记 `error`，正常结束记 `completed`。
fn finish_of(message: &Message) -> Option<&'static str> {
    if message.is_api_error {
        Some("error")
    } else if message.stop_reason.is_some() {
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

/// 内容块对应的 `core-wire` part：文本、推理与工具调用；其余块没有对应的线上结构（图片、
/// 文档、附件缺 `mime`/`url` 来源，扩展块没有线上类型），不输出。
/// 摘要消息：压缩把整段历史替换成一条带 `isCompactSummary` 标记的用户消息。
fn is_compact_summary(message: &Message) -> bool {
    message
        .meta
        .get("isCompactSummary")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
}
fn part_json(
    session_id: &str,
    message_id: &str,
    message: &Message,
    index: usize,
    block: &MessageBlock,
    results: &std::collections::HashMap<&str, (&Message, &MessageBlock)>,
) -> Option<serde_json::Value> {
    let id = format!("{message_id}-{index}");
    let created = created_millis(&message.timestamp);
    match block {
        MessageBlock::Text(text) => {
            // 压缩摘要在会话里带内部前缀；线上正文与 SSE/v2 响应保持逐字一致。
            let text = if is_compact_summary(message) {
                text.strip_prefix(COMPACT_SUMMARY_PREFIX).unwrap_or(text)
            } else {
                text.as_str()
            };
            Some(serde_json::json!({
                "id": id,
                "sessionID": session_id,
                "messageID": message_id,
                "type": "text",
                "text": text,
            }))
        }
        MessageBlock::Thinking(text) => Some(serde_json::json!({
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
            let state = match results.get(call_id.0.as_str()) {
                Some((
                    result_message,
                    MessageBlock::ToolResult {
                        content, is_error, ..
                    },
                )) => {
                    let end = created_millis(&result_message.timestamp);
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
                "callID": call_id.0,
                "tool": name,
                "state": state,
            }))
        }
        // 工具结果已经并入对应的 tool part，不再单独出 part。
        MessageBlock::ToolResult { .. } => None,
        MessageBlock::Image(_)
        | MessageBlock::Document(_)
        | MessageBlock::Attachment(_)
        | MessageBlock::Extension(_) => None,
    }
}

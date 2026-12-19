//! `GET /session/{session_id}/message` 的处理：参数解析、会话归属断言、子代理展开、
//! 角色过滤、消息 ID 游标分页，以及既有的消息投影与合并。
//!
//! 契约是 `core-wire` 的 `SessionMessagesQuery` 与 `MessageWithPartsArrayWithCursor`；
//! 缺省参数下的响应与分页前保持逐字段一致。

#[path = "messages_stream.rs"]
mod stream;

use super::super::super::session_view::{check_session_id, session_error};
use super::invalid_request;
use crate::codeagent::compact::COMPACT_SUMMARY_PREFIX;
use crate::codeagent::session::Session;
use crate::codeagent::session::view;
use crate::codeagent::session::{display, pre_compact};
use agent_plugin_http::{ApiError, Json};
use axum::response::{IntoResponse, Response};
use configuration_and_feature_flags_contracts::services::SettingsProvider;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{
    ConversationMessage, Message, MessageBlock, MessageExt, MessageView, SessionError,
};
use context_management_contracts::transcript::SubSessionSummary;
use context_management_contracts::transcript::service::TranscriptService;
use core_contracts::SessionId;
use serde::Deserialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;

/// `limit` 契约上限（OpenAPI 的 `9007199254740991`）。
const LIMIT_MAX: i64 = 9_007_199_254_740_991_i64;

/// `GET /session/{session_id}/message` 的 query param；字段名与对外 API 一致。
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct MessagesQuery {
    /// 会话目录断言：给出时必须是会话当前工作目录（或其规范路径）。
    directory: Option<String>,
    /// 工作区断言：给出时必须是会话记录的工作区标识。
    workspace: Option<String>,
    /// 页大小；缺省返回全量。
    limit: Option<i64>,
    /// 取该消息之前的消息（开区间）。
    before: Option<String>,
    /// 取该消息之后的消息（开区间）。
    after: Option<String>,
    /// 以该消息为锚点取窗口（包含锚点）。
    around: Option<String>,
    /// `user` 只返回投影后的用户侧消息，`all` 返回全部。
    role: Option<String>,
    /// 为真时不通过全局转录扫描恢复未登记会话。
    skip_global_scan: Option<bool>,
    /// 为真时把下级子代理会话的消息并入结果。
    expand_subagent: Option<bool>,
    /// 父会话 ID：给出即表示这条会话挂在它的 `subagents/` 下。
    parent_session_id: Option<String>,
}

impl MessagesQuery {
    /// 缺省参数且不展开子代理：走槽位快照流式渲染，保持原默认响应逐字段一致。
    fn is_streaming_default(&self) -> bool {
        self.directory.is_none()
            && self.workspace.is_none()
            && self.limit.is_none()
            && self.before.is_none()
            && self.after.is_none()
            && self.around.is_none()
            && self.role.is_none()
            && self.skip_global_scan.is_none()
            && self.expand_subagent.is_none()
            && self.parent_session_id.is_none()
    }
}

/// 读取会话消息并投影为线上结构：缺省查询走流式快路径，带参数查询沿用完整查询实现。
pub(super) async fn handle_messages(
    sessions: &SessionService,
    local_sessions: &Session,
    transcripts: &TranscriptService,
    settings: Option<&SettingsProvider>,
    session_id: String,
    query: MessagesQuery,
) -> Result<Response, ApiError> {
    if query.is_streaming_default() {
        return stream::messages(
            sessions,
            local_sessions,
            transcripts,
            settings,
            session_id,
            None,
        )
        .await;
    }
    let Json(value) = messages(sessions, transcripts, settings, session_id, query).await?;
    Ok(Json(value).into_response())
}

/// 消息游标：在最终列表上定位窗口。
enum Cursor {
    Before(String),
    After(String),
    Around(String),
}

/// 角色过滤。
#[derive(Clone, Copy, PartialEq, Eq)]
enum RoleFilter {
    All,
    User,
}

/// 读取会话消息并投影为线上结构。
pub(super) async fn messages(
    sessions: &SessionService,
    transcripts: &TranscriptService,
    settings: Option<&SettingsProvider>,
    session_id: String,
    query: MessagesQuery,
) -> Result<Json<Value>, ApiError> {
    check_session_id(&session_id)?;
    let session_id = SessionId::from(session_id);
    let parent_session_id = parse_parent(query.parent_session_id)?;
    let limit = limit_param(query.limit)?;
    let role = parse_role(query.role)?;
    let cursor = parse_cursor(query.before, query.after, query.around)?;
    reject_conflicting_bindings(query.directory.as_deref(), query.workspace.as_deref())?;
    let mut view = load_view(
        sessions,
        &session_id,
        parent_session_id.as_ref(),
        query.skip_global_scan == Some(true),
    )
    .await?;
    validate_binding(
        sessions,
        &session_id,
        query.directory.as_deref(),
        query.workspace.as_deref(),
    )
    .await?;
    let messages = display_messages(
        sessions,
        transcripts,
        settings,
        &session_id,
        parent_session_id.as_ref(),
        std::mem::take(&mut view.messages),
    )
    .await;
    let mut data = render_session(session_id.as_str(), &messages);
    if query.expand_subagent == Some(true) {
        let mut expanded = expand_subagents(sessions, transcripts, settings, &session_id).await?;
        for (child_id, child_messages) in expanded.drain(..) {
            data.extend(render_session(child_id.as_str(), &child_messages));
        }
        sort_by_created(&mut data);
    }
    if role == RoleFilter::User {
        data.retain(|entry| entry["info"]["role"] == "user");
    }
    let (data, previous, next) = paginate(data, limit, cursor)?;
    Ok(Json(serde_json::json!({
        "data": data,
        "cursor": { "previous": previous, "next": next },
    })))
}

/// 父会话断言就是会话 ID：形状非法按 400，不拿它去拼路径。
fn parse_parent(parent: Option<String>) -> Result<Option<SessionId>, ApiError> {
    match parent {
        Some(parent) => {
            check_session_id(&parent)?;
            Ok(Some(SessionId::from(parent)))
        }
        None => Ok(None),
    }
}

/// 条数参数：契约是 `i64`，最小 0、最大 `9007199254740991`。
fn limit_param(value: Option<i64>) -> Result<Option<usize>, ApiError> {
    let Some(value) = value else {
        return Ok(None);
    };
    if !(0_i64..=LIMIT_MAX).contains(&value) {
        return Err(invalid_request(
            "limit must be a non-negative integer within the contract maximum",
        ));
    }
    usize::try_from(value)
        .map(Some)
        .map_err(|_| invalid_request("limit is out of range"))
}

fn parse_role(role: Option<String>) -> Result<RoleFilter, ApiError> {
    match role.as_deref() {
        None | Some("all") => Ok(RoleFilter::All),
        Some("user") => Ok(RoleFilter::User),
        Some(_) => Err(invalid_request("role must be one of: user, all")),
    }
}

/// `before` / `after` / `around` 至多给出一个。
fn parse_cursor(
    before: Option<String>,
    after: Option<String>,
    around: Option<String>,
) -> Result<Option<Cursor>, ApiError> {
    let given = usize::from(before.is_some())
        + usize::from(after.is_some())
        + usize::from(around.is_some());
    if given > 1_usize {
        return Err(invalid_request(
            "before, after, and around are mutually exclusive",
        ));
    }
    Ok(before
        .map(Cursor::Before)
        .or_else(|| after.map(Cursor::After))
        .or_else(|| around.map(Cursor::Around)))
}

fn reject_conflicting_bindings(
    directory: Option<&str>,
    workspace: Option<&str>,
) -> Result<(), ApiError> {
    if directory.is_some() && workspace.is_some() {
        return Err(invalid_request(
            "directory and workspace are mutually exclusive",
        ));
    }
    Ok(())
}

/// 读取模型视图：会话未登记时按 `skipGlobalScan` 与父会话断言决定是否从光盘恢复。
async fn load_view(
    sessions: &SessionService,
    session_id: &SessionId,
    parent_session_id: Option<&SessionId>,
    skip_global_scan: bool,
) -> Result<MessageView, ApiError> {
    match sessions.api.get_session_messages(session_id, None) {
        Ok(view) => Ok(view),
        Err(SessionError::NotFound) if skip_global_scan && parent_session_id.is_none() => {
            Err(session_error(SessionError::NotFound))
        }
        Err(SessionError::NotFound) => {
            sessions
                .api
                .open_session(session_id, None, parent_session_id)
                .await
                .map_err(session_error)?;
            sessions
                .api
                .get_session_messages(session_id, None)
                .map_err(session_error)
        }
        Err(error) => Err(session_error(error)),
    }
}

/// 校验 `directory` / `workspace` 与会话记录一致；查询目录不参与定位。
async fn validate_binding(
    sessions: &SessionService,
    session_id: &SessionId,
    directory: Option<&str>,
    workspace: Option<&str>,
) -> Result<(), ApiError> {
    if let Some(workspace) = workspace {
        if workspace.trim().is_empty() {
            return Err(invalid_request("workspace does not match session"));
        }
        let bound = sessions
            .api
            .get_workspace_id(session_id)
            .map_err(session_error)?;
        if bound.as_ref().map(|id| id.as_str()) != Some(workspace) {
            return Err(invalid_request("workspace does not match session"));
        }
    }
    if let Some(directory) = directory {
        let requested = PathBuf::from(directory);
        let cwd = sessions.api.get_cwd(session_id).map_err(session_error)?;
        let matches = requested.is_absolute()
            && (requested == cwd
                || canonical_path(&cwd)
                    .await
                    .is_some_and(|path| path == requested));
        if !matches {
            return Err(invalid_request("directory does not match session"));
        }
    }
    Ok(())
}

async fn canonical_path(path: &std::path::Path) -> Option<PathBuf> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || path.canonicalize().ok())
        .await
        .ok()
        .flatten()
}

/// 展开目标会话的全部下级子代理会话（含嵌套）。返回 `(子会话 ID, 消息列表)`。
async fn expand_subagents(
    sessions: &SessionService,
    transcripts: &TranscriptService,
    settings: Option<&SettingsProvider>,
    session_id: &SessionId,
) -> Result<Vec<(SessionId, Vec<Message>)>, ApiError> {
    let listed = transcripts
        .api
        .list_sub_transcripts(None)
        .await
        .map_err(|error| session_error(SessionError::Transcript(error)))?;
    let descendants = descendants_of(session_id, listed);
    let mut expanded = Vec::with_capacity(descendants.len());
    for (child, parent) in descendants {
        let messages = child_messages(sessions, transcripts, settings, &child, &parent).await?;
        expanded.push((child, messages));
    }
    Ok(expanded)
}

/// 按父子关系从 `session_id` 出发广度优先收集全部下级会话（父会话在前的确定性顺序）。
fn descendants_of(
    session_id: &SessionId,
    listed: Vec<SubSessionSummary>,
) -> Vec<(SessionId, SessionId)> {
    let mut children: HashMap<SessionId, Vec<SessionId>> = HashMap::new();
    for entry in listed {
        children
            .entry(entry.parent_session_id)
            .or_default()
            .push(entry.summary.session_id);
    }
    for ids in children.values_mut() {
        ids.sort();
    }
    let mut queue = VecDeque::from([session_id.clone()]);
    let mut visited = HashSet::from([session_id.clone()]);
    let mut descendants = Vec::new();
    while let Some(parent) = queue.pop_front() {
        let Some(ids) = children.get(&parent) else {
            continue;
        };
        for child in ids {
            if visited.insert(child.clone()) {
                queue.push_back(child.clone());
                descendants.push((child.clone(), parent.clone()));
            }
        }
    }
    descendants
}

/// 读取一个子代理会话的展示消息：未登记时先按父会话精确打开，失败再按会话 ID 兜底。
async fn child_messages(
    sessions: &SessionService,
    transcripts: &TranscriptService,
    settings: Option<&SettingsProvider>,
    child: &SessionId,
    parent: &SessionId,
) -> Result<Vec<Message>, ApiError> {
    let mut view = match sessions.api.get_session_messages(child, None) {
        Ok(view) => view,
        Err(SessionError::NotFound) => {
            open_child(sessions, child, parent).await?;
            sessions
                .api
                .get_session_messages(child, None)
                .map_err(session_error)?
        }
        Err(error) => return Err(session_error(error)),
    };
    Ok(display_messages(
        sessions,
        transcripts,
        settings,
        child,
        Some(parent),
        std::mem::take(&mut view.messages),
    )
    .await)
}

async fn open_child(
    sessions: &SessionService,
    child: &SessionId,
    parent: &SessionId,
) -> Result<(), ApiError> {
    match sessions.api.open_session(child, None, Some(parent)).await {
        Ok(_) => Ok(()),
        Err(SessionError::NotFound) => sessions
            .api
            .open_session(child, None, None)
            .await
            .map(|_| ())
            .map_err(session_error),
        Err(error) => Err(session_error(error)),
    }
}

/// 把一条消息渲染成一个 `MessageWithParts` JSON 值：工具结果先建索引，再合并同 id 条目。
fn render_session(session_id: &str, messages: &[Message]) -> Vec<Value> {
    let results = tool_results(messages);
    let parents = assistant_parents(messages);
    merge_message_entries(
        messages
            .iter()
            .filter(|message| !message.head().is_mute)
            .filter_map(|message| {
                let parent = parents.get(message.head().id.0.as_str()).copied();
                message_with_parts(session_id, message, &results, parent)
            })
            .collect(),
    )
}

fn tool_results<'a>(messages: &'a [Message]) -> HashMap<&'a str, (&'a Message, &'a MessageBlock)> {
    let mut results = HashMap::new();
    for message in messages {
        for block in message.blocks() {
            if let MessageBlock::ToolResult { tool_use_id, .. } = block {
                results.insert(tool_use_id.as_str(), (message, block));
            }
        }
    }
    results
}

/// 合并列表按消息创建时间稳定排序；时间戳相同或缺失时保持原顺序。
fn sort_by_created(entries: &mut [Value]) {
    entries.sort_by(|left, right| {
        let left = left["info"]["time"]["created"].as_f64().unwrap_or_default();
        let right = right["info"]["time"]["created"]
            .as_f64()
            .unwrap_or_default();
        left.total_cmp(&right)
    });
}

/// 在最终列表上应用游标与页大小，返回 `(窗口, previous, next)`。
fn paginate(
    data: Vec<Value>,
    limit: Option<usize>,
    cursor: Option<Cursor>,
) -> Result<(Vec<Value>, Value, Value), ApiError> {
    let len = data.len();
    let (start, end) = window_bounds(&data, limit, cursor)?;
    let previous = if start > 0_usize && end > start {
        data[start]["info"]["id"].clone()
    } else {
        Value::Null
    };
    let next = if end < len && end > start {
        data[end - 1_usize]["info"]["id"].clone()
    } else {
        Value::Null
    };
    Ok((data[start..end].to_vec(), previous, next))
}

fn window_bounds(
    data: &[Value],
    limit: Option<usize>,
    cursor: Option<Cursor>,
) -> Result<(usize, usize), ApiError> {
    let len = data.len();
    Ok(match cursor {
        None => match limit {
            Some(limit) => (len.saturating_sub(limit), len),
            None => (0_usize, len),
        },
        Some(Cursor::Before(id)) => {
            let end = cursor_index(data, &id)?;
            let start = limit.map_or(0_usize, |limit| end.saturating_sub(limit));
            (start, end)
        }
        Some(Cursor::After(id)) => {
            let start = cursor_index(data, &id)? + 1_usize;
            let end = limit.map_or(len, |limit| start.saturating_add(limit).min(len));
            (start, end)
        }
        Some(Cursor::Around(id)) => {
            let index = cursor_index(data, &id)?;
            match limit {
                None => (0_usize, len),
                Some(limit) => centered_bounds(index, limit, len),
            }
        }
    })
}

fn centered_bounds(index: usize, limit: usize, len: usize) -> (usize, usize) {
    if limit == 0_usize {
        return (index, index);
    }
    let mut start = index.saturating_sub(limit / 2_usize);
    let mut end = start.saturating_add(limit).min(len);
    if end - start < limit {
        start = end.saturating_sub(limit);
        end = (start + limit).min(len);
    }
    (start, end)
}

fn cursor_index(data: &[Value], id: &str) -> Result<usize, ApiError> {
    data.iter()
        .position(|entry| entry["info"]["id"].as_str() == Some(id))
        .ok_or_else(|| invalid_request("unknown message cursor"))
}

/// 每条助手消息回复的消息：取它前面最近的一条用户输入或工具结果。
///
/// 只有用户输入和工具结果开始一轮回复。请求组装期写进会话的附件和扩展消息（日期、上一轮用量、
/// 技能清单等）是同一次请求的输入，不改变这一轮的归属——把它们当父消息会让客户端把回复归到
/// 附件上，那一轮就被判成没有回答。静音消息既不出现也不发消息事件，不参与归属。
///
/// 客户端先靠 `message.created` 认定一轮，再按父消息把正文挂上去；只走查询接口的客户端
/// （例如历史刷新）只有这里的 `parentID` 可用。
fn assistant_parents<'a>(messages: &'a [Message]) -> HashMap<&'a str, &'a str> {
    let mut parents: HashMap<&str, &str> = HashMap::new();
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
fn merge_message_entries(entries: Vec<Value>) -> Vec<Value> {
    let mut positions: HashMap<String, usize> = HashMap::new();
    let mut merged: Vec<Value> = Vec::with_capacity(entries.len());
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

/// `/session/{id}/message` 的元素，`core-wire` 的 `MessageWithParts`：`info` 加 `parts`。
///
/// `core-wire` 只有 user 与 assistant 两种消息：工具结果在转录里按 user 消息保存，同样归入
/// user；附件和扩展消息显示为 user 消息。system 消息和两个边界没有对应的线上结构，整条跳过。
fn message_with_parts(
    session_id: &str,
    message: &Message,
    results: &HashMap<&str, (&Message, &MessageBlock)>,
    parent_id: Option<&str>,
) -> Option<Value> {
    let info = message_info(session_id, message, parent_id)?;
    let parts: Vec<Value> = match message {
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
fn message_info(session_id: &str, message: &Message, parent_id: Option<&str>) -> Option<Value> {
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
    results: &HashMap<&str, (&Message, &MessageBlock)>,
) -> Option<Value> {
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

//! `session` 插件发布的 HTTP 端点，按对外 API 设计实现：
//! 列出、创建、查询、更新、删除会话与读取消息。
//!
//! 端点由 [`crate::plugin::codeagent::session::SessionPlugin`] 在 `apply` 中经
//! `HttpServerService` 注册，随该插件的运行代次一起生效和退役。
//!
//! 契约里的会话与消息类型是进程内结构，不是传输类型；这里按对外 API 的字段名投影为 JSON。
//! 错误统一使用 `ApiError` 信封：参数非法 400，会话不存在 404，其余 500。

use crate::codeagent::session::Session;
use crate::codeagent::session::codec::parse_permission_mode;
use crate::codeagent::transcript_jsonl::validate_session_id;
use agent_plugin_http::{ApiError, HttpRegistrar, Json, Method, Path, Query};
use context_management_contracts::session::service::{
    SessionService, session_update::SessionUpdatePreEvent,
};
use context_management_contracts::session::session::SessionScope;
use context_management_contracts::session::session_update::{
    SessionUpdateDecision, SessionUpdateField, SessionUpdatePayload,
};
use context_management_contracts::session::{
    CreateSessionParams, ListSessionsParams, Message, MessageBlock, MessageRole, SessionError,
    SessionResponse,
};
use context_management_contracts::transcript::TranscriptError;
use cordis_plugin_sdk::Context;
use core_contracts::SessionId;
use serde::Deserialize;
use std::{io, sync::Arc};

const SESSION: &str = "/api/v1/session";
const SESSION_BY_ID: &str = "/api/v1/session/{session_id}";
const MESSAGES: &str = "/api/v1/session/{session_id}/message";

/// `GET /session` 与 `POST /session` 的 query param；字段名与对外 API 一致。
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

/// `POST /session` 的 body；字段名与对外 API 一致，全部可选。
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateBody {
    #[serde(default)]
    session_id: Option<String>,
    parent_id: Option<String>,
    agent: Option<String>,
    model: Option<String>,
    #[serde(default)]
    permission: Option<serde_json::Value>,
    permission_mode: Option<String>,
    workspace_id: Option<String>,
    #[serde(default)]
    set_current_as_parent: bool,
    dispose_session_id: Option<String>,
}

/// 把会话端点注册到当前运行代次的 HTTP 路由上。
pub(crate) fn register(
    ctx: &cordis_plugin_sdk::PluginRunContext,
    context: &Context,
    http: &HttpRegistrar,
    sessions: Arc<SessionService>,
    session: Session,
) -> io::Result<()> {
    http.register(
        ctx,
        Method::GET,
        SESSION,
        {
            let sessions = Arc::clone(&sessions);
            move |Query(query): Query<ListQuery>| {
                let sessions = Arc::clone(&sessions);
                async move { list(&sessions, query).await }
            }
        },
    )?;
    http.register(
        ctx,
        Method::POST,
        SESSION,
        {
            let sessions = Arc::clone(&sessions);
            move |Query(query): Query<SessionQuery>, Json(body): Json<CreateBody>| {
                let sessions = Arc::clone(&sessions);
                async move { create(&sessions, query, body).await }
            }
        },
    )?;
    http.register(
        ctx,
        Method::GET,
        SESSION_BY_ID,
        {
            let sessions = Arc::clone(&sessions);
            move |Path(session_id): Path<String>| {
                let sessions = Arc::clone(&sessions);
                async move { get(&sessions, session_id).await }
            }
        },
    )?;
    let update_context = context.clone();
    http.register(
        ctx,
        Method::PATCH,
        SESSION_BY_ID,
        {
            let sessions = Arc::clone(&sessions);
            move |Path(session_id): Path<String>, Json(body): Json<serde_json::Map<String, serde_json::Value>>| {
                let sessions = Arc::clone(&sessions);
                let context = update_context.clone();
                async move { update(&context, &sessions, session_id, body).await }
            }
        },
    )?;
    http.register(
        ctx,
        Method::DELETE,
        SESSION_BY_ID,
        {
            let session = session.clone();
            move |Path(session_id): Path<String>| {
                let session = session.clone();
                async move { delete(&session, session_id).await }
            }
        },
    )?;
    http.register(
        ctx,
        Method::GET,
        MESSAGES,
        {
            let sessions = Arc::clone(&sessions);
            move |Path(session_id): Path<String>| {
                let sessions = Arc::clone(&sessions);
                async move { messages(&sessions, session_id).await }
            }
        },
    )?;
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
        Some(_) => {
            return Err(invalid_request(
                "scope must be one of: project, all",
            ))
        }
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

async fn create(
    sessions: &SessionService,
    query: SessionQuery,
    body: CreateBody,
) -> Result<Json<serde_json::Value>, ApiError> {
    let id = |value: Option<String>| value.map(SessionId::from);
    let permission_mode = match body.permission_mode.as_deref() {
        None | Some("") => None,
        Some(name) => Some(parse_permission_mode(name).ok_or_else(|| {
            invalid_request("permission_mode is not a known permission mode")
        })?),
    };
    let session_id = match body.session_id {
        Some(value) => Some(SessionId::from(value)),
        None => None,
    };
    let created = sessions
        .api
        .create_session(CreateSessionParams {
            session_id,
            cwd: query.directory.map(Into::into),
            workspace_id: query.workspace.or(body.workspace_id).map(Into::into),
            parent_session_id: id(body.parent_id),
            agent: body.agent,
            model: body.model,
            permission: body.permission,
            permission_mode,
            set_current_as_parent: body.set_current_as_parent,
            dispose_session_id: id(body.dispose_session_id),
            additional_directories: Vec::new(),
            disable_persistence: false,
        })
        .await
        .map_err(session_error)?;
    let response = sessions
        .api
        .get_session(&created.context.session_id)
        .await
        .map_err(session_error)?;
    Ok(Json(session_json(&response)))
}

async fn get(
    sessions: &SessionService,
    session_id: String,
) -> Result<Json<serde_json::Value>, ApiError> {
    if let Err(error) = check_session_id(&session_id) {
        return Err(error);
    }
    let response = sessions
        .api
        .get_session(&SessionId::from(session_id))
        .await
        .map_err(session_error)?;
    Ok(Json(session_json(&response)))
}

/// `session.update`：会话不拥有的字段先经 `session.update.pre` waterfall 交给订阅方处理，
/// 订阅方登记实际生效值后才成功；没有订阅方处理的字段按无效请求拒绝，不返回未生效的成功响应。
async fn update(
    context: &Context,
    sessions: &SessionService,
    session_id: String,
    body: serde_json::Map<String, serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    check_session_id(&session_id)?;
    sessions
        .api
        .get_session(&SessionId::from(session_id.clone()))
        .await
        .map_err(session_error)?;
    let mut fields = Vec::new();
    for (name, value) in body {
        match name.as_str() {
            "permission_mode" if value.is_string() => {
                fields.push(SessionUpdateField { name, value })
            }
            "permission_mode" => {
                return Err(invalid_request("permission_mode must be a mode name"));
            }
            // 其余契约字段尚无写入路径：明确拒绝，避免调用方把未生效当作成功。
            _ => return Err(invalid_request("session update field is not supported")),
        }
    }
    let payload = SessionUpdatePayload {
        session_id: SessionId::from(session_id.clone()),
        subject: String::new(),
        workspace: None,
        fields,
        applied: Default::default(),
    };
    let decision = context
        .waterfall::<SessionUpdatePreEvent, _, _>(payload.clone(), |_| async move {
            Ok(SessionUpdateDecision::Allow)
        })
        .await;
    match decision {
        Ok(SessionUpdateDecision::Allow) => {}
        Ok(SessionUpdateDecision::Reject { reason }) => return Err(invalid_request(&reason)),
        Err(_) => return Err(invalid_request("session update was rejected")),
    }
    for field in &payload.fields {
        if payload.applied.get(&field.name).is_none() {
            return Err(invalid_request("session update field has no handler"));
        }
    }
    let response = sessions
        .api
        .get_session(&SessionId::from(session_id))
        .await
        .map_err(session_error)?;
    let mut json = session_json(&response);
    for (name, value) in payload.applied.iter() {
        json[name.as_str()] = value;
    }
    Ok(Json(json))
}
/// 删除是 session 插件自身的行为，不在 `SessionApi` 契约里；这里直接调用插件内部实现。
async fn delete(session: &Session, session_id: String) -> Result<Json<bool>, ApiError> {
    if let Err(error) = check_session_id(&session_id) {
        return Err(error);
    }
    session
        .delete(&SessionId::from(session_id))
        .await
        .map_err(session_error)?;
    Ok(Json(true))
}

async fn messages(
    sessions: &SessionService,
    session_id: String,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    if let Err(error) = check_session_id(&session_id) {
        return Err(error);
    }
    let view = sessions
        .api
        .get_session_messages(&SessionId::from(session_id), None)
        .map_err(session_error)?;
    Ok(Json(view.messages.iter().map(message_json).collect()))
}

/// 转录存储只接受 UUID 形状或系统生成的会话 ID；其它 ID 在触碰存储前按参数非法拒绝，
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
    serde_json::json!({
        "id": item.info.id.to_string(),
        "directory": item.info.directory,
        "projectID": item.info.project_id,
        "version": item.info.version,
        "parentID": item.info.parent_id.as_ref().map(|id| id.to_string()),
        "time": {
            "created": time.created,
            "updated": time.updated,
            "archived": time.archived,
        },
        "title": item.title,
        "tag": item.tag,
        "metadata": item.metadata,
        "fileSize": item.file_size,
        "messageCount": item.message_count,
    })
}

fn message_json(message: &Message) -> serde_json::Value {
    serde_json::json!({
        "id": message.id.0,
        "uuid": message.uuid,
        "role": role_name(message.role),
        "kind": format!("{:?}", message.kind),
        "content": message.content.iter().map(block_json).collect::<Vec<_>>(),
        "timestamp": message.timestamp,
        "modelResponseID": message.model_response_id,
        "usage": message.usage,
        "synthesized": message.synthesized,
        "isApiError": message.is_api_error,
        "stopReason": message.stop_reason,
    })
}

fn role_name(role: MessageRole) -> &'static str {
    match role {
        MessageRole::System => "system",
        MessageRole::User => "user",
        MessageRole::Assistant => "assistant",
        MessageRole::Tool => "tool",
    }
}

fn block_json(block: &MessageBlock) -> serde_json::Value {
    match block {
        MessageBlock::Text(text) => serde_json::json!({ "type": "text", "text": text }),
        MessageBlock::Thinking(text) => serde_json::json!({ "type": "thinking", "text": text }),
        MessageBlock::ToolUse { id, name, input } => {
            serde_json::json!({ "type": "tool_use", "id": id.0, "name": name, "input": input })
        }
        MessageBlock::ToolResult {
            tool_use_id,
            content,
            is_error,
        } => serde_json::json!({
            "type": "tool_result",
            "toolUseID": tool_use_id.0,
            "content": content,
            "isError": is_error,
        }),
        MessageBlock::Image(value) => serde_json::json!({ "type": "image", "data": value }),
        MessageBlock::Document(value) => serde_json::json!({ "type": "document", "data": value }),
        MessageBlock::Attachment(value) => {
            serde_json::json!({ "type": "attachment", "data": value })
        }
        MessageBlock::Extension(value) => serde_json::json!({ "type": "extension", "data": value }),
    }
}

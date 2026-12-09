//! 会话的创建端点，按对外 API 设计实现。
//!
//! 会话本身由会话插件提供（`SessionService`），这里只负责接口。创建请求里的参数（例如
//! `title`）属于接口层的约定：会话插件不解释它们，只把它们原样放进 `session/created` 事件，
//! 由订阅方（例如 session-meta）取用。会话的其余端点留在会话插件里。
//!
//! 错误统一使用 `ApiError` 信封：参数非法 400，会话不存在 404，其余 500。

use agent_plugin_http::{ApiError, HttpRegistrar, Json, Method, Query};
use context_management_contracts::parse_permission_mode;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{CreateSessionParams, SessionError, SessionResponse};
use context_management_contracts::transcript::TranscriptError;
use core_contracts::SessionId;
use serde::Deserialize;
use std::{collections::BTreeMap, io, sync::Arc};

/// 创建会话的 V1 与 V2 路径，处理相同。
const VERSIONS: [&str; 2] = ["/api/v1", "/api/v2"];

/// `POST /session` 的 query param；字段名与对外 API 一致。
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionQuery {
    directory: Option<String>,
    workspace: Option<String>,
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

/// 把创建会话的端点注册到当前运行代次的 HTTP 路由上，V1 与 V2 各注册一次。
pub fn register(
    ctx: &cordis_plugin_sdk::PluginRunContext,
    http: &HttpRegistrar,
    sessions: Arc<SessionService>,
) -> io::Result<()> {
    for prefix in VERSIONS {
        let collection = format!("{prefix}/session");
        // 请求体先按原始 JSON 接收：其中的参数要原样转交给 `session/created` 的订阅方，然后再
        // 按接口约定解析。
        http.register(ctx, Method::POST, &collection, {
            let sessions = Arc::clone(&sessions);
            move |Query(query): Query<SessionQuery>, Json(body): Json<serde_json::Value>| {
                let sessions = Arc::clone(&sessions);
                async move { create(&sessions, query, body).await }
            }
        })?;
    }
    Ok(())
}

/// 创建会话。请求体里的全部参数原样转交给 `session/created` 的订阅方（键是请求里的字段
/// 名），例如 `title`。标题由订阅方异步写入，响应里直接给出请求中的 `title`。
async fn create(
    sessions: &SessionService,
    query: SessionQuery,
    body: serde_json::Value,
) -> Result<Json<serde_json::Value>, ApiError> {
    let params: BTreeMap<String, serde_json::Value> = body
        .as_object()
        .map(|fields| {
            fields
                .iter()
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect()
        })
        .unwrap_or_default();
    let body: CreateBody =
        serde_json::from_value(body).map_err(|_| invalid_request("invalid request body"))?;
    let id = |value: Option<String>| value.map(SessionId::from);
    let permission_mode = match body.permission_mode.as_deref() {
        None | Some("") => None,
        Some(name) => Some(
            parse_permission_mode(name)
                .ok_or_else(|| invalid_request("permission_mode is not a known permission mode"))?,
        ),
    };
    let session_id = match body.session_id {
        Some(value) => Some(SessionId::from(value)),
        None => None,
    };
    let title = params.get("title").cloned();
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
            // 额外工作目录由权限插件管理：它从 `session/created` 事件的请求参数里读取，会话模块不保存。
            additional_directories: Vec::new(),
            disable_persistence: false,
            params,
        })
        .await
        .map_err(session_error)?;
    let response = sessions
        .api
        .get_session(&created.context.session_id)
        .await
        .map_err(session_error)?;
    let mut response = session_json(&response);
    if let Some(serde_json::Value::String(title)) = title
        && !title.trim().is_empty()
    {
        response["title"] = serde_json::json!(title);
    }
    Ok(Json(response))
}

pub(super) fn invalid_request(message: &str) -> ApiError {
    ApiError::invalid_request("session.invalid_request", message)
}

pub(super) fn session_error(error: SessionError) -> ApiError {
    match error {
        SessionError::InvalidInput(detail) => {
            ApiError::invalid_request("session.invalid_request", detail)
        }
        SessionError::NotFound => ApiError::not_found("session.not_found", "session not found"),
        SessionError::Transcript(TranscriptError::BackendUnavailable { session_id }) => {
            // 存储层用 `BackendUnavailable` 同时表示“ID 非法”和“后端未注册”；ID 非法属于入参问题。
            if session_id.is_empty()
                || context_management_contracts::validate_session_id(&SessionId::from(
                    session_id.clone(),
                ))
                .is_err()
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

pub(super) fn session_json(item: &SessionResponse) -> serde_json::Value {
    let time = &item.info.time;
    let mut time_json = serde_json::json!({
        "created": time.created.map(|millis| millis as f64).unwrap_or_default(),
    });
    if let Some(updated) = time.updated {
        time_json["updated"] = serde_json::json!(updated as f64);
    }
    // 归档时间是转录的修改时间（epoch 毫秒）；未归档或无法解析时省略，不输出 null。
    if let Some(archived) = time
        .archived
        .as_deref()
        .and_then(|millis| millis.parse::<f64>().ok())
    {
        time_json["archived"] = serde_json::json!(archived);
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

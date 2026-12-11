//! 会话端点的共用投影：会话 ID 校验、`SessionError` → `ApiError` 映射、会话对象 JSON 投影。
//!
//! `session` 与 `session-fork` 两个插件各注册自己的端点，但会话对象的线上形状只有一份，
//! 因此投影放在这里共享，避免两处各写一套。

use agent_plugin_http::ApiError;
use context_management_contracts::session::{ParentType, SessionError, SessionResponse};
use context_management_contracts::transcript::TranscriptError;
use context_management_contracts::{session_slug, validate_session_id};
use core_contracts::SessionId;

/// 转录存储只接受 UUID 形状的会话 ID；其它 ID 在触碰存储前按参数非法拒绝，
/// 以免被存储层报成“后端不可用”。
pub(super) fn check_session_id(session_id: &str) -> Result<(), ApiError> {
    if validate_session_id(&SessionId::from(session_id.to_owned())).is_ok() {
        Ok(())
    } else {
        Err(ApiError::invalid_request(
            "session.invalid_request",
            "invalid session id",
        ))
    }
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

pub(super) fn session_json(item: &SessionResponse) -> serde_json::Value {
    let time = &item.info.time;
    let mut time_json = serde_json::json!({
        "created": time.created.map(|millis| millis as f64).unwrap_or_default(),
    });
    if let Some(updated) = time.updated {
        time_json["updated"] = serde_json::json!(updated as f64);
    }
    // 归档时间是转录的修改时间（epoch 毫秒）；未归档时省略，契约不输出 null。
    if let Some(archived) = time
        .archived
        .as_deref()
        .and_then(|millis| millis.parse::<f64>().ok())
    {
        time_json["archived"] = serde_json::json!(archived);
    }
    let mut value = serde_json::json!({
        "id": item.info.id.to_string(),
        // `slug` 在契约里是必填字符串；用会话 ID 派生的短标识填充。
        "slug": session_slug(item.info.id.as_str()),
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
    // 形态：只有「转录在父会话目录的 `subagents/` 下」才断言 `parent`。没有记录时省略这个键
    // （契约的可选字段用 `present` 解析，`null` 会被当成类型错误）。
    if let Some(parent_type) = item.info.parent_type {
        value["parentType"] = serde_json::json!(parent_type_name(parent_type));
    }
    value
}

/// 父子关系形态的线上取值。
fn parent_type_name(parent_type: ParentType) -> &'static str {
    match parent_type {
        ParentType::Root => "root",
        ParentType::ForkRoot => "fork_root",
        ParentType::Parent => "parent",
    }
}

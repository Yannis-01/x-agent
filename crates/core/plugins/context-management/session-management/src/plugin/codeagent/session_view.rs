//! 会话端点的共用投影：会话 ID 校验、`SessionError` → `ApiError` 映射、会话对象 JSON 投影。
//!
//! `session` 与 `session-fork` 两个插件各注册自己的端点，但会话对象的线上形状只有一份，
//! 因此投影放在这里共享，避免两处各写一套。领域字段的补齐（`post/session/get` waterfall）
//! 也在这里：会话查询与分叉响应返回的是同一个会话对象，必须走同一条投影链路。

use agent_plugin_http::ApiError;
use context_management_contracts::session::service::SessionInfoGetEvent;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{ParentType, SessionError, SessionResponse};
use context_management_contracts::transcript::TranscriptError;
use context_management_contracts::{session_slug, validate_session_id};
use cordis_plugin_sdk::Context;
use core_contracts::SessionId;
use core_wire::requests::prompt::PermissionModeInput;
use permission_contracts::PERMISSION_MODE_META_NAME;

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

/// 会话相关操作的前置存在性检查：不存在返回 404，查询失败返回内部错误。
pub(super) async fn ensure_session_exists(
    sessions: &SessionService,
    session_id: &SessionId,
) -> Result<(), ApiError> {
    match sessions.api.session_exists(session_id).await {
        Ok(true) => Ok(()),
        Ok(false) => Err(ApiError::not_found(
            "session.not_found",
            "session not found",
        )),
        Err(error) => Err(session_error(error)),
    }
}

/// 会话相关操作的前置检查：先确认存在，再确保持久化会话已打开并恢复登记。
pub(super) async fn ensure_session_open(
    sessions: &SessionService,
    session_id: &SessionId,
) -> Result<(), ApiError> {
    ensure_session_exists(sessions, session_id).await?;
    sessions
        .api
        .open_session(session_id, None, None)
        .await
        .map_err(session_error)?;
    Ok(())
}

/// 会话当前生效的权限模式，取自会话元数据。
///
/// 模式由权限插件保存：它在首次建立会话的权限记录和每次切换时，把生效的模式写进会话元数据的
/// [`PERMISSION_MODE_META_NAME`]。会话条目里记录的模式只在创建时写入，切换后不更新，不能作为
/// 来源。这里不向权限插件查询：那需要会话插件依赖权限插件，权限插件就绪时会话路由会被重启。
/// 元数据里还没有记录（会话刚建立且尚未做过权限判定），或模式不是契约里的已知模式时为 `None`。
fn metadata_permission_mode(item: &SessionResponse) -> Option<&str> {
    item.metadata
        .get(PERMISSION_MODE_META_NAME)?
        .as_str()
        .filter(|mode| is_known_permission_mode(mode))
}

/// 契约的 `permission_mode` 是固定的枚举；插件里的自定义模式不在其中，输出它会让按契约
/// 解析的调用方整条响应失败。
fn is_known_permission_mode(mode: &str) -> bool {
    serde_json::from_value::<PermissionModeInput>(serde_json::json!(mode)).is_ok()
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
        "metadata": item.metadata,
    });
    // 可选字段没有值时省略：契约用 `present` 解析，显式 null 会被当成类型错误。
    if let Some(tag) = item.tag.as_ref() {
        value["tag"] = serde_json::json!(tag);
    }
    if let Some(file_size) = item.file_size {
        value["fileSize"] = serde_json::json!(file_size);
    }
    if let Some(message_count) = item.message_count {
        value["messageCount"] = serde_json::json!(message_count);
    }
    // 契约用 `present` 解析可选字段，null 会被当成类型错误；没有父会话时省略这个键。
    if let Some(parent) = item.info.parent_id.as_ref() {
        value["parentID"] = serde_json::json!(parent.to_string());
    }
    // 形态：只有「转录在父会话目录的 `subagents/` 下」才断言 `parent`。没有记录时省略这个键
    // （契约的可选字段用 `present` 解析，`null` 会被当成类型错误）。
    if let Some(parent_type) = item.info.parent_type {
        value["parentType"] = serde_json::json!(parent_type_name(parent_type));
    }
    // 契约的可选字段 `permission_mode`：取不到生效的模式时省略这个键。
    if let Some(mode) = metadata_permission_mode(item) {
        value["permission_mode"] = serde_json::json!(mode);
    }
    value
}

/// 派发 `post/session/get` waterfall：订阅方（会话元数据、用量、选模、生态兼容等领域）在会话对象上
/// 就地补齐自己负责的字段。
///
/// 会话查询与分叉端点共用这一条链路：两者返回的都是同一个会话对象，只有经过 waterfall，客户端
/// 才能读到顶层 `model` 等由领域补齐的字段。没有订阅方时原样返回；分发失败只留痕，不影响这次
/// 只读查询的结果。
pub(super) async fn dispatch_info_get_waterfall(
    root: &Context,
    body: serde_json::Value,
) -> serde_json::Value {
    let terminal_body = body.clone();
    match root
        .waterfall::<SessionInfoGetEvent, _, _>(body, move |body| async move { Ok(body) })
        .await
    {
        Ok(body) => body,
        Err(error) => {
            tracing::warn!(
                target: "codeagent_session",
                error = ?error,
                "session_info_get_waterfall_failed"
            );
            terminal_body
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session_view/tests.rs"]
mod tests;

/// 父子关系形态的线上取值。
fn parent_type_name(parent_type: ParentType) -> &'static str {
    match parent_type {
        ParentType::Root => "root",
        ParentType::ForkRoot => "fork_root",
        ParentType::Parent => "parent",
    }
}

//! 会话端点的共用投影：会话 ID 校验、`SessionError` → `ApiError` 映射、会话对象 JSON 投影。
//!
//! `session` 与 `session-fork` 两个插件各注册自己的端点，但会话对象的线上形状只有一份，
//! 因此投影放在这里共享，避免两处各写一套。领域字段的补齐（`post/session/get` waterfall）
//! 也在这里：会话查询与分叉响应返回的是同一个会话对象，必须走同一条投影链路。

use agent_plugin_http::ApiError;
use context_management_contracts::session::service::SessionInfoGetEvent;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::session_meta::SESSION_METADATA_FIELD;
use context_management_contracts::session::{ParentType, SessionError, SessionResponse};
use context_management_contracts::transcript::TranscriptError;
use context_management_contracts::{session_slug, validate_session_id};
use cordis_plugin_sdk::{Context, ServiceRef};
use core_contracts::SessionId;
use core_wire::requests::prompt::PermissionModeInput;
use core_wire::responses::session::{
    Session as WireSession, SessionParentType, SessionRevert, SessionTime,
};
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

/// 经可选服务引用确认会话存在，并在存在时尝试恢复登记（忽略恢复失败）。
///
/// 会话不存在返回 404；存在性查询本身失败按内部错误返回，不能当作“存在”放行。
pub(super) async fn ensure_session_present(
    sessions: &ServiceRef<SessionService>,
    session_id: &SessionId,
) -> Result<(), ApiError> {
    let sid = session_id.clone();
    let exists = sessions
        .call_async(move |service, _| async move {
            if !service.api.session_exists(&sid).await? {
                return Ok::<bool, SessionError>(false);
            }
            let _ = service.api.open_session(&sid, None, None).await;
            Ok(true)
        })
        .await
        .map_err(|_| ApiError::internal("session read failed"))?
        .map_err(session_error)?;
    if exists {
        Ok(())
    } else {
        Err(ApiError::not_found(
            "session.not_found",
            "session not found",
        ))
    }
}

/// SDK 将两个计数声明为 f64。沿用整数输出，避免小数后缀及大整数精度损失。
#[derive(serde::Serialize)]
pub(super) struct SessionProjection {
    #[serde(flatten)]
    session: WireSession,
    #[serde(rename = "fileSize", skip_serializing_if = "Option::is_none")]
    file_size: Option<u64>,
    #[serde(rename = "messageCount", skip_serializing_if = "Option::is_none")]
    message_count: Option<u64>,
}

pub(super) fn session_projection(item: &SessionResponse) -> SessionProjection {
    let time = &item.info.time;
    // 权限切换后以元数据为准。自定义模式只保留在 metadata，避免 SDK 枚举解析失败。
    let permission_mode = item
        .metadata
        .get(PERMISSION_MODE_META_NAME)
        .and_then(|v| v.as_str())
        .and_then(|mode| {
            serde_json::from_value::<PermissionModeInput>(serde_json::json!(mode)).ok()
        });
    let session = WireSession {
        id: item.info.id.to_string(),
        slug: session_slug(item.info.id.as_str()),
        directory: item.info.directory.to_string_lossy().into_owned(),
        project_id: item.info.project_id.clone(),
        version: item.info.version.clone().unwrap_or_default(),
        title: item.title.clone().unwrap_or_default(),
        metadata: Some(response_metadata(item)),
        time: SessionTime {
            created: time.created.unwrap_or_default() as f64,
            updated: time.updated.map(|ms| ms as f64),
            archived: time.archived.as_deref().and_then(|ms| ms.parse().ok()),
            compacting: None,
        },
        tag: item.tag.clone().map(Some),
        parent_id: item.info.parent_id.as_ref().map(ToString::to_string),
        parent_type: item.info.parent_type.map(|kind| match kind {
            ParentType::Root => SessionParentType::Root,
            ParentType::ForkRoot => SessionParentType::ForkRoot,
            ParentType::Parent => SessionParentType::Parent,
        }),
        permission_mode,
        workspace_id: None,
        path: None,
        summary: None,
        cost: None,
        tokens: None,
        share: None,
        agent: None,
        model: None,
        permission: None,
        revert: None,
        first_prompt: None,
        custom_title: None,
        git_branch: None,
        status: None,
        active_prompt_id: None,
        active_message_id: None,
        file_size: None,
        message_count: None,
    };
    SessionProjection {
        session,
        file_size: item.file_size,
        message_count: item.message_count,
    }
}

/// HTTP Session 对象的 `metadata`：只输出用户 metadata 的 JSON 对象，内部插件字段不从这里输出。
fn response_metadata(item: &SessionResponse) -> std::collections::BTreeMap<String, serde_json::Value> {
    match item.metadata.get(SESSION_METADATA_FIELD) {
        Some(serde_json::Value::Object(fields)) => {
            fields.iter().map(|(key, value)| (key.clone(), value.clone())).collect()
        }
        _ => Default::default(),
    }
}

impl SessionProjection {
    pub(super) fn with_revert(mut self, revert: SessionRevert) -> Self {
        self.session.revert = Some(revert);
        self
    }
}

/// 详情与分叉共用 Session 投影。插件补充的字段直接平铺，避免把整数用量转为 f64。
#[derive(serde::Serialize)]
#[serde(untagged)]
pub(super) enum SessionInfoResponse {
    Projected {
        #[serde(flatten)]
        session: Box<SessionProjection>,
        #[serde(flatten)]
        additions: serde_json::Map<String, serde_json::Value>,
    },
    // 订阅方也可以修改、删除原字段或替换整个响应，此时以插件的最终结果为准。
    Replaced(serde_json::Value),
}

impl SessionInfoResponse {
    fn from_waterfall(
        session: SessionProjection,
        original: &serde_json::Value,
        result: serde_json::Value,
    ) -> Self {
        match (original.as_object(), result) {
            (Some(base), serde_json::Value::Object(mut fields))
                if base
                    .iter()
                    .all(|(key, value)| fields.get(key) == Some(value)) =>
            {
                fields.retain(|key, _| !base.contains_key(key));
                Self::Projected {
                    session: Box::new(session),
                    additions: fields,
                }
            }
            (_, result) => Self::Replaced(result),
        }
    }
}

/// 派发 post/session/get。订阅失败时仍返回基础会话。
pub(super) async fn session_info(root: &Context, item: &SessionResponse) -> SessionInfoResponse {
    let session = session_projection(item);
    let original = serde_json::json!(&session);
    match root
        .waterfall::<SessionInfoGetEvent, _, _>(
            original.clone(),
            move |body| async move { Ok(body) },
        )
        .await
    {
        Ok(body) => SessionInfoResponse::from_waterfall(session, &original, body),
        Err(_) => {
            agent_telemetry::event!(Warn, "session_info_get_waterfall_failed");
            tracing::warn!(
                target: "codeagent_session",
                { "error.type" = "waterfall" },
                "session_info_get_waterfall_failed"
            );
            SessionInfoResponse::Projected {
                session: Box::new(session),
                additions: Default::default(),
            }
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session_view/tests.rs"]
mod tests;

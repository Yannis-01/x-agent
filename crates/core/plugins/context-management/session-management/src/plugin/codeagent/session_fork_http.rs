//! session-fork 的 HTTP 端点：`POST /api/v1|v2/session/{sessionID}/fork`。
//!
//! 端点由 `session-fork` 插件在自己的运行代次里注册，业务实现来自 `session` 插件的
//! `SessionApi::fork_session`：本模块只做传输映射，代次退役时随插件一起撤销。
//!
//! 请求体按 `session.fork` 契约（`core-wire` 的 `SessionForkBody`）有 `messageID` / `customTitle` /
//! `full` / `disablePersistence` 四个字段；内容形态（clone / 子代理）暂不经 HTTP 暴露，缺省为 clone。
//! `disablePersistence` 为真时分叉出来的会话只存在于内存、不写转录。响应是分叉出来的会话对象，
//! 投影规则与会话端点一致：先 `session_json`，再派发 `post/session/get` waterfall，由各领域补齐
//! 自己负责的字段（例如从继承元数据解析出的顶层 `model`）。

use std::io;
use std::sync::Arc;

use agent_plugin_http::{ApiError, HttpRegistrar, Json, Method, Path};
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::session::{ForkError, ForkOptions};
use context_management_contracts::session::{MessageAnchor, MessageId};
use cordis_plugin_sdk::{Context, PluginRunContext};
use core_contracts::SessionId;
use core_wire::requests::session::{SessionForkBody, SessionForkPath};

use super::super::session_view::{
    check_session_id, dispatch_info_get_waterfall, session_error, session_json,
};

/// 注册的 API 版本前缀；两个版本的会话端点参数与响应相同。
const VERSIONS: [&str; 2] = ["/api/v1", "/api/v2"];

/// 把分叉端点注册到当前运行代次的 HTTP 路由上，V1 与 V2 各注册一次，处理相同。
///
/// `root` 是根访问视图：响应投影与会话查询端点一样要派发 `post/session/get` waterfall。
pub(super) fn register(
    ctx: &PluginRunContext,
    http: &HttpRegistrar,
    sessions: Arc<SessionService>,
    root: Context,
) -> io::Result<()> {
    for prefix in VERSIONS {
        let path = format!("{prefix}/session/{{sessionID}}/fork");
        http.register(ctx, Method::POST, &path, {
            let sessions = sessions.clone();
            let root = root.clone();
            move |Path(SessionForkPath { session_id }): Path<SessionForkPath>,
                  Json(body): Json<SessionForkBody>| {
                let sessions = sessions.clone();
                let root = root.clone();
                async move { fork_session(sessions, root, session_id, body).await }
            }
        })?;
    }
    Ok(())
}

async fn fork_session(
    sessions: Arc<SessionService>,
    root: Context,
    session_id: String,
    body: SessionForkBody,
) -> Result<Json<serde_json::Value>, ApiError> {
    check_session_id(&session_id)?;
    let options = ForkOptions {
        at_anchor: body
            .message_id
            .map(|id| MessageAnchor::MessageId(MessageId(id))),
        custom_title: body.custom_title,
        full: body.full,
        disable_persistence: body.disable_persistence.unwrap_or(false),
        ..ForkOptions::default()
    };
    let outcome = sessions
        .api
        .fork_session(&SessionId::from(session_id), options)
        .await
        .map_err(fork_error)?;
    // 新会话已登记，按会话端点同一套投影返回。
    let session = sessions
        .api
        .get_session(&outcome.session_id)
        .await
        .map_err(session_error)?;
    // 与会话查询端点同一条链路：领域补齐的字段（顶层 `model`、`tokens` 等）在分叉响应里同样可见。
    let value = dispatch_info_get_waterfall(&root, session_json(&session)).await;
    Ok(Json(value))
}

/// fork 的业务错误按语义映射状态码：源会话不存在 404，锚点/入参问题 400，落盘失败 500。
fn fork_error(error: ForkError) -> ApiError {
    match error {
        ForkError::Unsupported => ApiError::internal("session forking is not available"),
        ForkError::SessionNotFound => ApiError::not_found("session.not_found", "session not found"),
        ForkError::AnchorNotFound => {
            ApiError::invalid_request("session.invalid_request", "fork anchor not found")
        }
        ForkError::InvalidInput(detail) => {
            ApiError::invalid_request("session.invalid_request", detail)
        }
        ForkError::Persistence(detail) => ApiError::internal(format!("fork failed: {detail}")),
    }
}

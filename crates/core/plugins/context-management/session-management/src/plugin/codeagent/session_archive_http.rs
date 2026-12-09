//! session-archive 的 HTTP 端点：`DELETE /api/v{1,2}/session/{session_id}`。
//!
//! 端点由 `session-archive` 插件在自己的运行代次里注册：会话插件依赖归档服务会形成循环
//! 依赖，所以删除端点放在提供归档服务的这一侧。本模块只做传输映射：删除经
//! [`SessionArchive::delete_session`]，成功返回 `true`。错误信封为：ID 形状非法 400，会话不存在
//! 或重复删除 404，其余 500。

use std::io;
use std::sync::Arc;

use agent_plugin_http::{ApiError, HttpRegistrar, Json, Method, Path};
use context_management_contracts::session::session_archive::{ArchiveError, SessionArchiveApi};
use cordis_plugin_sdk::PluginRunContext;
use core_contracts::SessionId;

use super::super::session_view::check_session_id;
use crate::codeagent::session_archive::{DELETE_TIMEOUT, SessionArchive};

/// 注册的 API 版本前缀：两个版本的删除端点行为相同，各注册一次。
const VERSIONS: [&str; 2_usize] = ["/api/v1", "/api/v2"];

/// 把删除会话的端点注册到当前运行代次的 HTTP 路由上，V1 与 V2 各注册一次，处理相同。
pub(super) fn register(
    ctx: &PluginRunContext,
    http: &HttpRegistrar,
    archive: Arc<SessionArchive>,
) -> io::Result<()> {
    for prefix in VERSIONS {
        http.register(
            ctx,
            Method::DELETE,
            &format!("{prefix}/session/{{session_id}}"),
            {
                let archive = Arc::clone(&archive);
                move |Path(session_id): Path<String>| {
                    let archive = Arc::clone(&archive);
                    async move { delete(&archive, session_id).await }
                }
            },
        )?;
    }
    Ok(())
}

/// 删除会话：等待在途的标题生成，再关闭会话并删除它的元数据与转录文件。
async fn delete(archive: &SessionArchive, session_id: String) -> Result<Json<bool>, ApiError> {
    check_session_id(&session_id)?;
    archive
        .delete_session(&SessionId::from(session_id), DELETE_TIMEOUT)
        .await
        .map_err(archive_error)?;
    Ok(Json(true))
}

/// 归档与删除的错误按语义映射状态码。
fn archive_error(error: ArchiveError) -> ApiError {
    match error {
        ArchiveError::InvalidSessionId => {
            ApiError::invalid_request("session.invalid_request", "invalid session id")
        }
        ArchiveError::NotFound => ApiError::not_found("session.not_found", "session not found"),
        ArchiveError::Persistence(_) => ApiError::internal("session deletion failed"),
    }
}

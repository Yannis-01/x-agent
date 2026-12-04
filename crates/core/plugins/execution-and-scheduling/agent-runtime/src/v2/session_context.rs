//! 取得会话的上下文访问句柄；会话尚未创建时经上下文插件创建。

use context_management_contracts::context::{ContextApi, ContextContext, ViewError};
use core_contracts::SessionId;

/// 先读取已创建的上下文；未创建时创建一个。并发创建同一会话时，落败的一方改为读取
/// 已有的上下文，因此调用方不需要区分首次创建与复用。
pub(super) async fn session_context(
    api: &dyn ContextApi,
    session_id: &SessionId,
) -> Result<ContextContext, ViewError> {
    if let Some(context) = api.get_session_context(session_id).await? {
        return Ok(context);
    }
    match api.create_session_context(session_id).await {
        Err(ViewError::SessionAlreadyExists) => api
            .get_session_context(session_id)
            .await?
            .ok_or(ViewError::SessionNotFound),
        result => result,
    }
}

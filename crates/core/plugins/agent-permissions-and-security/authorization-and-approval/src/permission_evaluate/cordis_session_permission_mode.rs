//! 权限判断通过 Cordis 调用插件自己发布的会话权限模式服务，保证判断和对外接口使用同一份会话状态。
use cordis_plugin_sdk::ServiceRef;
use permission_approval_contracts::permission::{
    EvaluationScope, ManageSessionPermissionMode, ModeSelectionReceipt, PermissionError,
    PermissionFuture, SessionSnapshot,
};
use permission_approval_contracts::services::permission::SessionPermissionModeService;

/// 通过 Cordis 服务引用调用会话权限模式服务。
pub struct CordisManageSessionPermissionMode(pub ServiceRef<SessionPermissionModeService>);

fn session_error(error: impl ToString) -> PermissionError {
    PermissionError::StoreFailure(error.to_string())
}

impl ManageSessionPermissionMode for CordisManageSessionPermissionMode {
    fn set_session_permission_mode(
        &self,
        scope: EvaluationScope,
        mode: Option<String>,
    ) -> PermissionFuture<'_, SessionSnapshot> {
        Box::pin(async move {
            self.0
                .call_async(|s, _| async move { s.set_session_permission_mode(scope, mode).await })
                .await
                .map_err(session_error)?
        })
    }
    fn get_session_permission_mode(
        &self,
        scope: EvaluationScope,
    ) -> PermissionFuture<'_, SessionSnapshot> {
        Box::pin(async move {
            self.0
                .call_async(|s, _| async move { s.get_session_permission_mode(scope).await })
                .await
                .map_err(session_error)?
        })
    }
    fn restore_session_permission_mode(
        &self,
        scope: EvaluationScope,
    ) -> PermissionFuture<'_, SessionSnapshot> {
        Box::pin(async move {
            self.0
                .call_async(|s, _| async move { s.restore_session_permission_mode(scope).await })
                .await
                .map_err(session_error)?
        })
    }
    fn remove_session_permission_mode(&self, scope: EvaluationScope) -> PermissionFuture<'_, ()> {
        Box::pin(async move {
            self.0
                .call_async(|s, _| async move { s.remove_session_permission_mode(scope).await })
                .await
                .map_err(session_error)?
        })
    }
    fn compare_and_set_session_permission_mode(
        &self,
        scope: EvaluationScope,
        revision: u64,
        mode: String,
        key: String,
    ) -> PermissionFuture<'_, ModeSelectionReceipt> {
        Box::pin(async move {
            self.0
                .call_async(|s, _| async move {
                    s.compare_and_set_session_permission_mode(scope, revision, mode, key)
                        .await
                })
                .await
                .map_err(session_error)?
        })
    }
}

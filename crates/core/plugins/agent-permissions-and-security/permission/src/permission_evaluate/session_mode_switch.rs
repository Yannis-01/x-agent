//! 把权限插件自己的会话权限模式管理接到共享契约的切换和查询端口上。

use crate::contracts::permission::{ManageSessionPermissionMode, ModeSelection};
use crate::permission_evaluate::SessionPermissionMode;
use permission_contracts::{
    BoxFuture, QuerySessionPermissionMode, SessionModeQueryError, SessionModeSwitch,
    SessionModeSwitchError, SwitchSessionPermissionMode,
};
use std::sync::Arc;

/// 经共享契约暴露的会话权限模式切换：转交插件内部的状态管理，并返回实际生效的模式。
pub(crate) struct SessionModeSwitcher(pub(crate) Arc<SessionPermissionMode>);

impl SwitchSessionPermissionMode for SessionModeSwitcher {
    fn switch_session_permission_mode<'a>(
        &'a self,
        switch: SessionModeSwitch,
    ) -> BoxFuture<'a, Result<String, SessionModeSwitchError>> {
        Box::pin(async move {
            self.0
                .set_session_permission_mode(ModeSelection::new(switch.session, switch.mode))
                .await
                .map(|snapshot| snapshot.binding.mode_id)
                .map_err(|error| SessionModeSwitchError::Rejected(error.to_string()))
        })
    }
}

/// 经共享契约暴露的会话权限模式查询：按 sessionId 转交插件内部的状态管理。
pub(crate) struct SessionModeQuerier(pub(crate) Arc<SessionPermissionMode>);

impl QuerySessionPermissionMode for SessionModeQuerier {
    fn get_session_permission_mode<'a>(
        &'a self,
        session_id: String,
    ) -> BoxFuture<'a, Result<String, SessionModeQueryError>> {
        Box::pin(async move {
            self.0
                .get_session_permission_mode(session_id)
                .await
                .map(|snapshot| snapshot.binding.mode_id)
                .map_err(|error| SessionModeQueryError::Unavailable(error.to_string()))
        })
    }
}

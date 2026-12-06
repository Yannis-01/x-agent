//! 把权限插件自己的会话权限模式管理接到共享契约的切换端口上。

use crate::contracts::permission::{EvaluationScope, ManageSessionPermissionMode, ModeSelection};
use crate::permission_evaluate::SessionPermissionMode;
use permission_contracts::{
    BoxFuture, SessionModeSwitch, SessionModeSwitchError, SwitchSessionPermissionMode,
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
            let scope = EvaluationScope {
                subject: switch.subject,
                workspace: switch.workspace,
                session: switch.session,
            };
            self.0
                .set_session_permission_mode(ModeSelection::new(scope, switch.mode))
                .await
                .map(|snapshot| snapshot.binding.mode_id)
                .map_err(|error| SessionModeSwitchError::Rejected(error.to_string()))
        })
    }
}

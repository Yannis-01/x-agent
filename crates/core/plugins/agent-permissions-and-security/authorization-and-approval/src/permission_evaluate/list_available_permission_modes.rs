//! SDK HTTP 接口 permission.modes：按会话和工作目录列出当前可用的权限模式。
use crate::permission_evaluate::SessionPermissionMode;
use permission_approval_contracts::permission::{
    AvailablePermissionModes, EvaluationScope, GetPermissionMode, ModeBinding, PermissionFuture,
    SessionPaths, SessionSnapshot,
};
use permission_approval_contracts::permission::{
    ListAvailablePermissionModes, ListAvailablePermissionModesQuery, PermissionModeInfo,
    builtin_mode_label,
};
use std::sync::Arc;

/// 内置模式在列表里的顺序；不在其中的模式排在最后。
const MODE_ORDER: [&str; 6] = [
    "default",
    "acceptEdits",
    "plan",
    "auto",
    "bypassPermissions",
    "dontAsk",
];

/// 列出当前可用的权限模式。
pub struct ListAvailablePermissionModesImpl {
    sessions: Arc<SessionPermissionMode>,
    modes: Arc<dyn GetPermissionMode>,
}

impl ListAvailablePermissionModesImpl {
    /// 使用会话权限记录和模式注册表创建。
    pub fn new(sessions: Arc<SessionPermissionMode>, modes: Arc<dyn GetPermissionMode>) -> Self {
        Self { sessions, modes }
    }
}

impl ListAvailablePermissionModes for ListAvailablePermissionModesImpl {
    fn list_available_permission_modes(
        &self,
        query: ListAvailablePermissionModesQuery,
    ) -> PermissionFuture<'_, AvailablePermissionModes> {
        Box::pin(async move {
            let default_only = || AvailablePermissionModes {
                modes: vec![PermissionModeInfo {
                    mode: "default".into(),
                    label: builtin_mode_label("default").unwrap_or_default().into(),
                }],
            };
            // 三个参数都没有传时，只返回 default，避免在没有上下文的情况下放开其他模式。
            if query.session_id.is_none() && query.directory.is_none() && query.workspace.is_none()
            {
                return Ok(default_only());
            }
            // 会话已有权限记录时用它的状态判断；没有记录时用一个只带会话和工作目录的临时状态，
            // 查询可用模式不会为会话建立权限记录。
            let session = match &query.session_id {
                Some(session_id) => self.sessions.find_session_permission_mode(session_id),
                None => None,
            };
            let session = session.unwrap_or_else(|| SessionSnapshot {
                scope: EvaluationScope {
                    subject: "*".into(),
                    workspace: query.workspace.clone(),
                    session: query.session_id.clone().unwrap_or_default(),
                },
                revision: 0,
                binding: ModeBinding {
                    mode_id: "default".into(),
                    state_schema: String::new(),
                },
                state: serde_json::Value::Null,
                pre_plan_mode: None,
                session_paths: SessionPaths {
                    working_directory: query.directory.map(std::path::PathBuf::from),
                    original_working_directory: None,
                },
            });
            let descriptors = self.modes.get_permission_modes().await?;
            let mut modes = Vec::new();
            for id in MODE_ORDER {
                if descriptors.iter().any(|d| d.mode_id == id) {
                    modes.push(id.to_owned());
                }
            }
            for descriptor in &descriptors {
                if !modes.iter().any(|known| known == &descriptor.mode_id) {
                    modes.push(descriptor.mode_id.clone());
                }
            }
            let mut available = Vec::new();
            for id in modes {
                let mode = self.modes.get_permission_mode(&id).await?;
                if !mode.is_available(&session).await? {
                    continue;
                }
                available.push(PermissionModeInfo {
                    label: builtin_mode_label(&id).unwrap_or(&id).to_owned(),
                    mode: id,
                });
            }
            Ok(AvailablePermissionModes { modes: available })
        })
    }
}

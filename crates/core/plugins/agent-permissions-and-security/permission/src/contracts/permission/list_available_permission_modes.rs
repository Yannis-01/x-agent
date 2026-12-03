//! SDK HTTP 接口 permission.modes：按会话和工作目录列出当前可用的权限模式。
use crate::contracts::permission::PermissionFuture;

/// SDK HTTP 接口 permission.modes 的入参。三个参数都可以不传，此时只返回 default 模式。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ListAvailablePermissionModesQuery {
    /// 会话 ID，用来反映会话级的状态。
    pub session_id: Option<String>,
    /// 工作目录，用来反映工作空间级的配置。
    pub directory: Option<String>,
    /// 工作空间 ID，与 directory 二选一。
    pub workspace: Option<String>,
}

/// 一种可用权限模式及其显示名。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PermissionModeInfo {
    /// 模式标识。
    pub mode: String,
    /// 显示名。
    pub label: String,
}

/// SDK HTTP 接口 permission.modes 的出参。
#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AvailablePermissionModes {
    /// 当前可用的模式，default 总在最前。
    pub modes: Vec<PermissionModeInfo>,
}

/// 内置模式的显示名。
pub fn builtin_mode_label(mode_id: &str) -> Option<&'static str> {
    match mode_id {
        "default" => Some("Default"),
        "acceptEdits" => Some("Accept edits"),
        "plan" => Some("Plan Mode"),
        "auto" => Some("Auto mode"),
        "bypassPermissions" => Some("Bypass Permissions"),
        "dontAsk" => Some("Don't ask"),
        _ => None,
    }
}

/// 列出当前可用的权限模式。
pub trait ListAvailablePermissionModes: Send + Sync {
    /// 会话 ID 反映会话级状态，工作目录反映工作空间级配置；两者都没有时只返回 default。
    fn list_available_permission_modes(
        &self,
        query: ListAvailablePermissionModesQuery,
    ) -> PermissionFuture<'_, AvailablePermissionModes>;
}

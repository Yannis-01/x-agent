//! `workspace_management` 插件：以会话的主工作目录为身份依据登记 Workspace，并维护
//! Workspace 与会话的关联。
//!
//! 契约与实现同处本 crate。插件可有可无：未被挂载时宿主和其余插件照常运行，只是不提供
//! Workspace 的登记与查询。`find_files` 在指定目录下按文件名检索，对应契约 `find.files`。

#![warn(missing_docs)]

mod clock;
mod descriptor;
mod find;
mod http;
mod path;
mod plugin;
mod repository;
mod trust;
mod workspace;

/// 工作区插件诊断日志的统一 target；由宿主的本机诊断白名单接收。
pub const LOG_TARGET: &str = "codeagent_workspace_management";

/// 错误的稳定类别，供日志的 `error_type` 属性使用；错误原文可能带出路径，不写进日志。
pub(crate) fn error_type(error: &workspace::WorkspaceError) -> &'static str {
    use workspace::WorkspaceError;
    match error {
        WorkspaceError::NotDirectory => "not_directory",
        WorkspaceError::UnresolvablePath => "unresolvable_path",
        WorkspaceError::InvalidId => "invalid_id",
        WorkspaceError::InvalidQuery => "invalid_query",
        WorkspaceError::InvalidCursor => "invalid_cursor",
        WorkspaceError::LimitTooLarge => "limit_too_large",
        WorkspaceError::NotFound => "not_found",
        WorkspaceError::Rejected => "rejected",
        WorkspaceError::Unavailable => "unavailable",
    }
}

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use find::{FindCancellation, FindError, FindGuard, FindRequest};
pub use plugin::{Activation, Factory, WorkspaceConfig, WorkspacePlugin};
pub use workspace::{
    SessionDirectory, SessionDirectorySource, WorkspaceError, WorkspaceId, WorkspaceService,
};

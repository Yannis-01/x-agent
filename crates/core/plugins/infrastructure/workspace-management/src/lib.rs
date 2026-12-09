//! `workspace_management` 插件：以会话的主工作目录为身份依据登记 Workspace，并维护
//! Workspace 与会话的关联。
//!
//! 契约与实现同处本 crate。插件可有可无：未被挂载时宿主和其余插件照常运行，只是不提供
//! Workspace 的登记与查询。

#![warn(missing_docs)]

mod clock;
mod descriptor;
mod http;
mod path;
mod plugin;
mod repository;
mod workspace;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory, WorkspaceConfig, WorkspacePlugin};
pub use workspace::{
    SessionDirectory, SessionDirectorySource, WorkspaceError, WorkspaceId, WorkspaceService,
};

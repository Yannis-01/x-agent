//! 文件型提示词命令目录插件。
//!
//! 本次交付范围：发现、列表/详情和提示词渲染、`server.reload` 的重载，以及
//! 命令定义的钩子（`skill_command_contracts::command_hooks`）。命名空间映射、
//! 启用/禁用、市场安装、命令文件头里的 hooks 和文件监控均为后续工作。

mod catalog;
mod hook_definitions;
mod http;
mod plugin;
mod reload;
mod slash;

pub use catalog::{CommandCatalog, CommandConfig, FileSystemCommandProvider};
pub use http::HTTP_ROUTES;
pub use plugin::CommandPlugin;
pub use slash::CommandSlashSync;

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};

mod env_access;

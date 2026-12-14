//! 文件型提示词命令目录插件。
//!
//! 本次交付范围：发现、列表/详情和提示词渲染、`server.reload` 的重载，以及
//! 命令定义的钩子（`skill_command_contracts::command_hooks`）。命令文件头里的
//! 钩子和内联命令在加载时生效，见 `skill_command_contracts` 的
//! `frontmatter_hooks` 和 `inline_shell`。命名空间映射、启用/禁用、市场安装
//! 和文件监控均为后续工作。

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

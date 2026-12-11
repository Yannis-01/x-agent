//! 文件型提示词命令目录插件。
//!
//! 本次交付范围：发现、列表/详情和提示词渲染，以及 `server.reload` 的重载。
//! 命名空间映射、启用/禁用、市场安装、hooks 和文件监控均为
//! 后续工作；在首个版本中命令始终处于启用状态。

mod catalog;
mod plugin;
mod reload;
mod slash;

pub use catalog::{CommandCatalog, CommandConfig, FileSystemCommandProvider};
pub use plugin::CommandPlugin;
pub use slash::CommandSlashSync;

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};

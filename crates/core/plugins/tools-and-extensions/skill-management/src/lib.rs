//! //! 文件型技能目录插件。
//!
//! //! 本次交付覆盖发现、列表/详情、启用/禁用和
//! //! 提示词渲染。搜索、文件监控、市场安装和模型工具
//! //! 刻意留作后续独立工作。

mod catalog;
mod plugin;
mod slash;

pub use catalog::{FileSystemSkillProvider, SkillCatalog, SkillConfig};
pub use plugin::SkillPlugin;
pub use slash::SkillSlashSync;

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};

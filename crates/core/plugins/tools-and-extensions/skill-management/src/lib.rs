//! 文件型技能目录插件。
//!
//! 覆盖发现、列表/详情、四种可见性状态、按工作目录扫描、与配置模块的对接
//! 和斜杠命令的注册，以及 `server.reload` 的重载。技能搜索工具见
//! `skill-search` 插件。文件监控、市场安装留作后续独立工作。

mod analyze_details;
mod builtin;
mod catalog;
mod conditional;
mod http;
mod plugin;
mod reload;
mod settings;
mod slash;
mod tool_policy;
mod usage_store;

pub use builtin::{
    BUILTIN_SKILLS_SERVICE, BUNDLED_SKILL_NAMES, BuiltinField, BuiltinRegistry, BuiltinSkill,
    BuiltinSkillProvider, BuiltinSkills, Condition, CronReader, ExtractError, McpReader,
    POLICY_REMOTE_SESSIONS, PolicyReader, Probes, ReferenceFile, register_all,
};
pub use catalog::{FileSystemSkillProvider, SkillCatalog, SkillConfig};
pub use http::HTTP_ROUTES;
pub use plugin::SkillPlugin;
pub use settings::settings_from_effective;
pub use slash::SkillSlashSync;

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};

mod env_access;

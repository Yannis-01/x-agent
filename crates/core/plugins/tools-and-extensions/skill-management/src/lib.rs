//! 文件型技能目录插件。
//!
//! 覆盖发现、列表/详情、四种可见性状态、按工作目录扫描、与配置模块的对接
//! 和斜杠命令的注册，以及 `server.reload` 的重载。模型加载技能和命令所用的
//! `Skill` 工具和 `skill_search` 工具也由本插件登记到工具运行时，见
//! [`SkillConfig::with_tool`]。文件监控、市场安装留作后续独立工作。

mod analyze_details;
mod builtin;
mod catalog;
mod conditional;
mod http;
mod plugin;
mod reload;
mod search;
mod settings;
mod skill_tool;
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
pub use search::{Document, Hit, Outcome, SKILL_SEARCH_TOOL_NAME, search};
pub use settings::settings_from_effective;
pub use skill_tool::{
    SKILL_TOOL_NAME, SkillSearchTool, SkillTool, SkillToolConfig, Sources, build_definition,
    build_search_definition, describe, output_descriptor, register, register_with_inline,
};
pub use slash::SkillSlashSync;

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};

mod env_access;

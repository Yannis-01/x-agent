//! 文件型技能目录插件。
//!
//! 覆盖发现、列表/详情、四种可见性状态、按工作目录扫描、与配置模块的对接
//! 和斜杠命令的注册，以及 `server.reload` 的重载。模型加载技能和命令所用的
//! `Skill` 工具和 `skill_search` 工具也由本插件登记到工具运行时，见
//! [`SkillConfig::with_tool`]。
//!
//! 文件型提示词命令的目录（`command` 模块）同样由本插件提供：配置带有命令
//! 配置时（见 [`SkillConfig::with_commands`]），插件在发布技能目录之外再
//! 创建并发布命令目录 `CommandCatalogService`，命令的接口、斜杠命令同步、
//! `commands` 类型的重载和命令定义的钩子都由本插件完成。两个目录各自保持
//! 自己的规则，不共用数据模型。
//!
//! 文件监控、市场安装留作后续独立工作。

macro_rules! warn_skill {
    ($kind:literal, $message:literal $(, $key:ident = $value:expr)* $(,)?) => {{
        agent_telemetry::event!(Warn, $message);
        tracing::warn!({ "error.type" = $kind $(, $key = $value)* }, $message);
    }};
}

macro_rules! warn_skill_task {
    ($error:ident, $message:literal $(,)?) => {{
        let kind = if $error.is_panic() {
            "task_panicked"
        } else {
            "task_cancelled"
        };
        agent_telemetry::event!(Warn, $message);
        tracing::warn!({ "error.type" = kind }, $message);
    }};
}

mod analyze_details;
mod builtin;
mod catalog;
mod command;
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
pub use command::{CommandCatalog, CommandConfig, CommandSlashSync, FileSystemCommandProvider};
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

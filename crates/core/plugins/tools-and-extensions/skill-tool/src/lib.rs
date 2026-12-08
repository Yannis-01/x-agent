//! Skill 工具插件。
//!
//! 向 Tool Runtime 注册 `Skill` 工具，模型按名称加载技能和提示词命令；技能
//! 搜索启用时，再注册 `skill_search` 工具，模型按任务关键词发现技能和命令。
//! Tool Runtime 由另一个插件拥有；本 crate 只依赖它的契约并向它注册。技能和
//! 命令来自各自的目录服务，挂载了哪个就服务哪个。

mod plugin;
mod search;
mod skill_tool;

pub use search::{Document, Hit, Outcome, SKILL_SEARCH_TOOL_NAME, search};
pub use skill_tool::{SKILL_TOOL_NAME, SkillSearchTool, SkillTool, Sources, describe};

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{
    Activation, Factory, SkillToolConfig, SkillToolPlugin, build_definition,
    build_search_definition, output_descriptor, register,
};

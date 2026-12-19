//! 扩展上下文插件：把模型可以调用的技能与命令、已连接的 MCP 服务器和可以
//! 派发的子代理作为静态附件注入每次请求；带定义的代理另外注入它的系统提示和
//! 定义要求预先载入的技能；用户在输入里用 `@` 指定子代理时，直接为它派发，并把
//! 处理情况告诉模型。
//!
//! 它只依赖契约（附件服务、斜杠注册表、技能目录、命令目录、MCP 服务、子代理
//! 目录、子代理派发服务），除了按会话记住的代理定义和派发记录外不拥有状态。
//! 四个附件段每次组装请求时各自重新求值，因此目录、连接和插件启停的变化无需
//! 重新注册。技能搜索开启时只注入常驻的扩展，见 `plugin` 模块的说明。四段依次是
//! 代理定义（系统提示与预先载入的技能）、技能与命令清单、已连接的 MCP 服务器和
//! 各自的工具数、可以派发的子代理。

pub mod agent_definition;
pub mod agent_mention;
mod plugin;

pub use agent_definition::render as render_agent_definition;
pub use agent_definition::{
    AgentDefinition, AgentDefinitions, DEFINITION_SECTION_NAME, MAX_SKILL_CHARS, MAX_SKILLS_CHARS,
    MAX_SYSTEM_PROMPT_CHARS, PreloadedSkill,
};
pub use plugin::{
    AGENT_SECTION_NAME, Activation, Entry, ExtensionContextPlugin, Factory,
    MAX_AGENT_LISTING_CHARS, MAX_LISTING_CHARS, MAX_LISTING_DESC_CHARS, MCP_SECTION_NAME,
    SECTION_NAME, apply_budget, collect, collect_agents, describe, listing_budget, render,
    render_agents, render_mcp,
};

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};

mod env_access;

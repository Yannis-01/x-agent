//! 扩展上下文插件：把模型可以调用的技能与命令、已连接的 MCP 服务器和可以
//! 派发的子代理作为静态附件注入每次请求。
//!
//! 它只依赖契约（附件服务、斜杠注册表、技能目录、命令目录、MCP 服务、子代理
//! 目录），自身不拥有任何状态。三个附件段每次组装请求时各自重新求值，因此目录、
//! 连接和插件启停的变化无需重新注册。技能搜索开启时只注入常驻的扩展，见 `plugin`
//! 模块的说明。三段依次是技能与命令清单、已连接的 MCP 服务器和各自的工具数、
//! 可以派发的子代理。

mod plugin;

pub use plugin::{
    AGENT_SECTION_NAME, Activation, Entry, ExtensionContextPlugin, Factory,
    MAX_AGENT_LISTING_CHARS, MAX_LISTING_CHARS, MAX_LISTING_DESC_CHARS, MCP_SECTION_NAME,
    SECTION_NAME, apply_budget, collect, collect_agents, describe, listing_budget, render,
    render_agents, render_mcp,
};

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};

mod env_access;

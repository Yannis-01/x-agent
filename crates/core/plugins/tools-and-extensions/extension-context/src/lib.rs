//! 扩展上下文插件：把模型可以调用的技能与命令作为静态附件注入每次请求。
//!
//! 它只依赖契约（附件服务、斜杠注册表、技能目录、命令目录、MCP 服务），自身不
//! 拥有任何状态。附件段每次组装请求时重新求值，因此目录和连接变化无需重新
//! 注册。技能搜索开启时只注入常驻的扩展，见 `plugin` 模块的说明。清单之后
//! 列出已连接的 MCP 服务器和各自的工具数。

mod plugin;

pub use plugin::{
    Activation, Entry, ExtensionContextPlugin, Factory, MAX_LISTING_CHARS, MAX_LISTING_DESC_CHARS,
    SECTION_NAME, apply_budget, collect, describe, listing_budget, render, render_mcp,
};

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};

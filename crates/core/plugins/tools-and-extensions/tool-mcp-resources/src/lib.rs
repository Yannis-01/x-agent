//! MCP 资源工具插件。
//!
//! 把 ListMcpResourcesTool、ReadMcpResourceTool 和 RefreshMcpTools
//! 三个模型工具注册进 Tool Runtime。连接、能力协商、重连和缓存都归
//! MCP 插件；本插件只通过 [mcp_contracts::McpService] 读取连接视图和
//! 资源内容。

mod list;
mod plugin;
mod read;
mod refresh;

pub use list::{
    LIST_MCP_RESOURCES_TOOL_NAME, ListMcpResources, ListMcpResourcesError,
    input_schema as list_input_schema, list_definition,
};
pub use plugin::{
    Activation, Factory, McpResourcesConfig, McpResourcesPlugin, ToolOwned, register,
};
pub use read::{
    READ_MCP_RESOURCE_TOOL_NAME, ReadMcpResource, ReadMcpResourceError,
    input_schema as read_input_schema, read_definition,
};
pub use refresh::{
    REFRESH_MCP_TOOLS_TOOL_NAME, RefreshMcpTools, RefreshMcpToolsError,
    input_schema as refresh_input_schema, refresh_definition,
};

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};

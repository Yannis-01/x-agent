//! MCP 客户端插件。
//!
//! 本插件让模型可以使用 MCP 服务器提供的工具：读取各个作用域里的服务器配置，
//! 连接启用的服务器，把它们的工具登记到工具运行时，并在服务器之间转发调用。
//! 它发布 `codeagent.mcp`，回答“有哪些 MCP 服务器、连接了没有、提供了哪些
//! 工具”，并提供添加、移除、连接和断开的管理入口。
//!
//! 工具是否进入模型的上下文、按需加载与搜索，由消费工具运行时的一方决定；
//! 本插件只负责登记与转发。依赖方向是单向的：本插件不依赖对话运行时或会话。

mod config;
mod connection;
mod decision;
mod descriptor;
mod elicitation;
mod plugin;
mod registry;
mod store;
mod tools;

use mcp_contracts::McpStdioLauncher;
use std::path::Path;
use std::sync::Arc;
use tool_execution_contracts::{ScopeKey, ToolAuthority};

/// 插件的启动参数。
#[derive(Clone)]
pub struct McpConfig {
    /// 服务的工作目录：项目级的 `.mcp.json` 从这里读取，子进程也在这里启动。
    pub directory: Arc<Path>,
    /// 启动 stdio 服务器的端口。工具与扩展域的插件不直接创建进程，由宿主提供实现。
    pub launcher: Arc<dyn McpStdioLauncher>,
    /// 工具登记所在的权限作用域，由宿主签发。
    pub tool_scope: ScopeKey,
}

impl McpConfig {
    /// 以服务工作目录和启动 stdio 服务器的端口创建启动参数；工具登记在根作用域。
    #[must_use]
    pub fn new(directory: impl AsRef<Path>, launcher: Arc<dyn McpStdioLauncher>) -> Self {
        Self {
            directory: Arc::from(directory.as_ref()),
            launcher,
            tool_scope: ToolAuthority::new().root_scope(),
        }
    }

    /// 改用宿主签发的工具作用域。
    #[must_use]
    pub fn with_tool_scope(mut self, scope: ScopeKey) -> Self {
        self.tool_scope = scope;
        self
    }
}

pub use plugin::{Activation, Factory, McpPlugin};

pub use crate::descriptor::{DESCRIPTOR, PLUGIN_ID};

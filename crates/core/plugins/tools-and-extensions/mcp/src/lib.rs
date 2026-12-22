//! MCP 客户端插件。
//!
//! 本插件让模型可以使用 MCP 服务器提供的工具：读取各个作用域里的服务器配置，
//! 连接启用的服务器，把它们的工具登记到工具运行时，并在服务器之间转发调用。
//! 它发布 `codeagent.mcp`，回答“有哪些 MCP 服务器、连接了没有、提供了哪些
//! 工具”，并提供添加、移除、连接和断开的管理入口。
//!
//! 工具是否进入模型的上下文、按需加载与搜索，由消费工具运行时的一方决定；
//! 本插件只负责登记与转发。依赖方向是单向的：本插件不依赖对话运行时或会话。
//!
//! 带定义的代理可以在定义里内联声明 MCP 服务器。本插件订阅运行时的
//! `agent.loop_start` 通知，在代理开始时为它登记这些服务器，在代理关闭时移除，
//! 见 `agent_servers` 模块。

// 同一条固定正文交给两个诊断接口；结构化分类只用于 tracing。
macro_rules! mcp_log {
    (@level Warn) => { tracing::Level::WARN };
    (@level Debug) => { tracing::Level::DEBUG };
    (@level Info) => { tracing::Level::INFO };
    (@level Error) => { tracing::Level::ERROR };
    ($level:ident, $message:literal $(, $($fields:tt)+)?) => {{
        agent_telemetry::event!($level, $message);
        tracing::event!(mcp_log!(@level $level), $({ $($fields)+ },)? $message);
    }};
}

mod agent_servers;
mod config;
mod connection;
mod cwd;
mod decision;
mod descriptor;
mod elicitation;
mod env_access;
mod events;
mod http;
mod plugin;
mod registry;
pub use registry::receipts;
mod reload;
mod stdio_launcher;
mod store;
mod tools;
mod validation;

use mcp_contracts::McpStdioLauncher;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tool_execution_contracts::{ScopeKey, ToolAuthority};

/// Invocation-local MCP sources, assembled before the runtime starts.
#[derive(Clone, Default)]
pub struct McpStartup {
    dynamic: Option<std::collections::BTreeMap<String, serde_json::Value>>,
    strict: bool,
    managed_mcp_file: Option<PathBuf>,
}

impl McpStartup {
    /// Merge a native or OpenCode document; later documents win.
    /// `directory` is the origin for relative references in an OpenCode file.
    pub fn add_document(
        &mut self,
        document: &str,
        directory: Option<&Path>,
    ) -> std::io::Result<()> {
        let servers = config::parse_launch_document(document, directory).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid MCP launch configuration",
            )
        })?;
        self.dynamic
            .get_or_insert_with(Default::default)
            .extend(servers);
        Ok(())
    }

    /// Restrict discovery to dynamic sources (unless a managed file is present).
    pub fn set_strict(&mut self) {
        self.strict = true;
    }

    /// Use a host-owned managed MCP file. The file, when present, is exclusive.
    #[must_use]
    pub fn with_managed_mcp_file(mut self, path: impl Into<PathBuf>) -> Self {
        self.managed_mcp_file = Some(path.into());
        self
    }

    /// Whether this invocation requires an isolated service rather than a shared host.
    pub fn is_active(&self) -> bool {
        self.strict || self.dynamic.is_some()
    }
}

/// 插件的启动参数。
#[derive(Clone)]
pub struct McpConfig {
    /// 服务的工作目录：项目级的 `.mcp.json` 从这里读取，子进程也在这里启动。
    pub directory: Arc<Path>,
    /// 启动 stdio 服务器的端口。工具与扩展域的插件不直接创建进程；启动器由宿主
    /// 装配，实现基于 `subprocess-contracts` 的流式进程端口。
    pub launcher: Arc<dyn McpStdioLauncher>,
    /// 工具登记所在的权限作用域，由宿主签发。
    pub tool_scope: ScopeKey,
    /// 用户级和项目本地服务器所在的全局状态文件。为空时是用户主目录下的 `.cac.json`。
    /// 它只用于向接口报告配置文件的位置；读写由配置插件完成。
    global_store: Option<PathBuf>,
    startup: McpStartup,
    asset_data_dir: Option<PathBuf>,
    receipts: Option<Arc<dyn receipts::ReceiptJournal>>,
    /// Server names the host has locked for this process.
    pub locked_servers: std::collections::BTreeSet<String>,
}

impl McpConfig {
    /// 以服务工作目录和启动 stdio 服务器的端口创建启动参数；工具登记在根作用域。
    #[must_use]
    pub fn new(directory: impl AsRef<Path>, launcher: Arc<dyn McpStdioLauncher>) -> Self {
        Self {
            directory: Arc::from(directory.as_ref()),
            launcher,
            tool_scope: ToolAuthority::new().root_scope(),
            global_store: None,
            startup: McpStartup::default(),
            asset_data_dir: None,
            receipts: None,
            locked_servers: Default::default(),
        }
    }

    /// Bind explicit launch sources without mutating the process environment.
    #[must_use]
    pub fn with_startup(mut self, startup: McpStartup) -> Self {
        self.startup = startup;
        self
    }

    /// Bind the primary asset root for Additional directory deduplication.
    #[must_use]
    pub fn with_asset_data_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.asset_data_dir = Some(path.into());
        self
    }

    /// Bind the host journal for negotiated operation receipts.
    #[must_use]
    pub fn with_receipts(mut self, journal: Arc<dyn receipts::ReceiptJournal>) -> Self {
        self.receipts = Some(journal);
        self
    }

    /// 改用宿主签发的工具作用域。
    #[must_use]
    pub fn with_tool_scope(mut self, scope: ScopeKey) -> Self {
        self.tool_scope = scope;
        self
    }

    /// 指定全局状态文件的展示路径。正常运行的宿主不需要调用它；测试把配置插件的
    /// 主目录指向临时目录后，用它让接口报告的位置与之一致。
    #[must_use]
    pub fn with_global_store(mut self, path: impl AsRef<Path>) -> Self {
        self.global_store = Some(path.as_ref().to_path_buf());
        self
    }
}

pub use plugin::{Activation, Factory, McpPlugin};
pub use stdio_launcher::StreamingStdioLauncher;

pub use crate::descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use http::HTTP_ROUTES;

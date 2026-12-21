//! MCP 服务器的配置类型。
//!
//! 配置文件的条目由插件宽松地解析：认识的字段进入这里的类型，其余字段原样
//! 保留在插件内部，写回时不会丢失。

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// An imported entry's origin, independent of its persistence scope.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum McpConfigOrigin {
    /// Read-only OpenCode configuration.
    OpenCode,
    /// A server registered by Plugin Management.
    Plugin,
}

impl McpConfigOrigin {
    /// Stable name used in status detail.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenCode => "opencode",
            Self::Plugin => "plugin",
        }
    }
}

/// 配置所在的作用域。
///
/// 同名的服务器只保留一个，优先级从高到低是 [`Dynamic`](Self::Dynamic)、
/// [`Local`](Self::Local)、[`Project`](Self::Project)、
/// [`Additional`](Self::Additional)、[`User`](Self::User)。
/// [`Enterprise`](Self::Enterprise) 的配置存在时取代其他所有来源。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum McpScope {
    /// Select OpenCode compatibility origin for operations such as explicit remove.
    /// Effective OpenCode entries retain their actual project or user scope.
    OpenCode,
    /// 当前项目私有，不提交版本库。
    Local,
    /// 当前项目共享，来自项目根目录的 `.mcp.json`。
    Project,
    /// 用户的所有项目可用。
    User,
    /// 额外的资源目录。
    Additional,
    /// 企业统一下发，只读。
    Enterprise,
    /// 运行时登记，不写盘。
    Dynamic,
}

impl McpScope {
    /// HTTP 与配置文件里使用的拼写。
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenCode => "opencode",
            Self::Local => "local",
            Self::Project => "project",
            Self::User => "user",
            Self::Additional => "additional",
            Self::Enterprise => "enterprise",
            Self::Dynamic => "dynamic",
        }
    }
}

/// 服务器使用的传输方式。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum McpTransport {
    /// 启动本地子进程，经标准输入输出通信。
    Stdio,
    /// 远端的 Streamable HTTP 端点。
    Http,
    /// 远端的 HTTP 与服务器发送事件端点。
    Sse,
    /// 远端 WebSocket 端点。
    Ws,
}

impl McpTransport {
    /// HTTP 与配置文件里使用的拼写。
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stdio => "stdio",
            Self::Http => "http",
            Self::Sse => "sse",
            Self::Ws => "ws",
        }
    }
}

/// 服务器的传输参数。序列化时带上 `type` 字段，与配置文件里的写法一致。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum McpTransportConfig {
    /// 本地子进程。
    Stdio {
        /// 启动命令。
        command: String,
        /// 命令行参数，缺省为空。
        #[serde(default)]
        args: Vec<String>,
        /// 传给子进程的环境变量，缺省为空。
        #[serde(default)]
        env: BTreeMap<String, String>,
    },
    /// Streamable HTTP 端点。
    Http {
        /// 端点地址。
        url: String,
        /// 每个请求都带上的请求头，缺省为空。
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
    /// HTTP 与服务器发送事件端点。
    Sse {
        /// 端点地址。
        url: String,
        /// 每个请求都带上的请求头，缺省为空。
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
    /// WebSocket 端点。
    Ws {
        /// 端点地址。
        url: String,
        /// 握手时附带的请求头，缺省为空。
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
}

impl McpTransportConfig {
    /// 这份配置使用的传输方式。
    #[must_use]
    pub fn transport(&self) -> McpTransport {
        match self {
            Self::Stdio { .. } => McpTransport::Stdio,
            Self::Http { .. } => McpTransport::Http,
            Self::Sse { .. } => McpTransport::Sse,
            Self::Ws { .. } => McpTransport::Ws,
        }
    }

    /// 远端端点的地址；本地子进程没有。
    #[must_use]
    pub fn url(&self) -> Option<&str> {
        match self {
            Self::Stdio { .. } => None,
            Self::Http { url, .. } | Self::Sse { url, .. } | Self::Ws { url, .. } => Some(url),
        }
    }
}

/// 对服务器里单个工具的覆盖。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct McpToolOverride {
    /// 服务器提供的工具名。
    pub name: String,
    /// 为 `false` 时不把这个工具提供给模型。
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 替换服务器给出的说明；缺省时沿用服务器的说明。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

fn default_true() -> bool {
    true
}

/// 同名裁决之后生效的一台服务器。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct McpServerEntry {
    /// 服务器名，在全部来源中唯一。
    pub name: String,
    /// 生效配置所在的作用域。
    pub scope: McpScope,
    /// Compatibility origin, if the effective entry is imported.
    pub origin: Option<McpConfigOrigin>,
    /// 传输参数。
    pub transport: McpTransportConfig,
    /// 对单个工具的覆盖。
    pub tool_overrides: Vec<McpToolOverride>,
    /// 配置里显式声明的 `enabled`。为 `Some(false)` 时按白名单处理：只有出现在
    /// 启用列表里才会连接。
    pub declared_enabled: Option<bool>,
    /// 配置里声明的单次工具调用超时，单位毫秒；没有声明时使用插件的缺省值。
    pub call_timeout_ms: Option<u64>,
    /// 配置要求 OAuth 认证，却没有给出可以随请求发送的凭据。这样的服务器无法连接。
    pub needs_auth: bool,
    /// 配置文件的展示路径，分隔符统一成正斜杠；运行时登记的服务器没有。
    pub config_path: Option<String>,
}

impl McpServerEntry {
    /// 名为 `tool` 的覆盖项；服务器没有覆盖这个工具时返回 `None`。
    #[must_use]
    pub fn tool_override(&self, tool: &str) -> Option<&McpToolOverride> {
        self.tool_overrides.iter().find(|item| item.name == tool)
    }
}

/// 添加一台服务器的请求。对应的 HTTP 操作是 `mcp.add`。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct McpAddRequest {
    /// 服务器名。
    pub name: String,
    /// 配置从哪里来。
    pub source: McpAddSource,
    /// 写入的作用域。省略时，完整配置写入项目级，市场安装写入本地级。
    pub scope: Option<McpScope>,
    /// 已有同名服务器时是否覆盖。契约规定的缺省值是 `true`。
    pub overwrite: bool,
    /// `false` 时只登记在内存里，不写配置文件。
    pub persist: bool,
    /// 会话标识。`persist` 为 `false` 时用它隔离不同会话登记的临时配置。
    pub session_id: Option<String>,
}

/// 添加服务器时配置的来源。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum McpAddSource {
    /// 调用方给出完整的传输参数。
    Config {
        /// 传输参数。
        transport: McpTransportConfig,
        /// 对单个工具的覆盖。
        tool_overrides: Vec<McpToolOverride>,
    },
    /// 从市场安装。
    Market {
        /// 市场里的服务标识。
        mcp_id: String,
        /// 版本；省略时使用市场里的最新版本。
        version: Option<String>,
    },
}

/// 添加一台服务器的结果。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct McpAddOutcome {
    /// 添加之后这台服务器的状态。
    pub status: crate::status::McpServerStatus,
    /// 写入之前这个作用域里是否已有同名服务器。
    pub existed: bool,
}

/// 一台被移除的服务器。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct McpRemovedServer {
    /// 服务器名。
    pub name: String,
    /// 被移除的配置所在的作用域。
    pub scope: McpScope,
    /// 配置文件的展示路径；运行时登记的服务器没有。
    pub config_path: Option<String>,
}

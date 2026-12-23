//! mcp 插件对外报告的错误。
//!
//! 每个变体对应一种调用方需要区别处理的情况。消息里只有服务器名、工具名和
//!失败原因，不包含配置内容。

/// MCP 操作失败的原因。
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum McpError {
    /// 没有这个名字的服务器。
    #[error("MCP server {0} is not configured")]
    NotFound(String),
    /// 请求或配置不合法。消息说明应当怎样改正。
    #[error("{0}")]
    Invalid(String),
    /// 请求的能力没有提供，例如市场安装。
    #[error("{0}")]
    Unsupported(String),
    /// 与现有状态冲突，例如已有同名服务器而不允许覆盖。
    #[error("{0}")]
    Conflict(String),
    /// 已有同名的服务器，而这次请求不允许覆盖。与 [`Self::Conflict`] 一样对应 409，
    /// 另有单独的错误码 `mcp.already_exists`。
    #[error("{0}")]
    AlreadyExists(String),
    /// 策略不允许这项操作。
    #[error("{0}")]
    PermissionDenied(String),
    /// 依赖的服务或存储暂时不可用。
    #[error("{0}")]
    Unavailable(String),
    /// 读写配置文件失败。
    #[error("configuration file cannot be accessed: {0}")]
    Io(#[from] std::io::Error),
    /// 服务器当前没有连接，不能调用工具。
    #[error("MCP server {server} is not connected")]
    NotConnected {
        /// 服务器名。
        server: String,
    },
    /// 服务器没有提供这个工具。
    #[error("MCP server {server} has no tool {tool}")]
    ToolNotFound {
        /// 服务器名。
        server: String,
        /// 工具名。
        tool: String,
    },
    /// 服务器没有声明 `resources` 能力。
    #[error("MCP server {0} does not support resources")]
    ResourcesUnsupported(String),
    /// 服务器没有这个地址的资源。
    #[error("MCP server {server} has no resource {uri}")]
    ResourceNotFound {
        /// 服务器名。
        server: String,
        /// 资源地址。
        uri: String,
    },
    /// 读取资源清单或资源内容失败，或者请求没有到达服务器。
    #[error("resource {server}/{uri} could not be read: {message}")]
    ResourceCall {
        /// 服务器名。
        server: String,
        /// 资源地址。
        uri: String,
        /// 服务器或传输层给出的原因。
        message: String,
    },
    /// 工具报告了错误，或者调用没有到达服务器。
    #[error("tool {server}/{tool} failed: {message}")]
    ToolCall {
        /// 服务器名。
        server: String,
        /// 工具名。
        tool: String,
        /// 服务器或传输层给出的原因。
        message: String,
    },
    /// 操作超过了允许的时间。
    #[error("MCP operation timed out")]
    Timeout,
    /// 工具清单或资源清单读取失败，或者请求没有到达服务器。
    #[error("the list of MCP server {0} could not be read: {1}")]
    ListFailed(String, String),
    /// 操作被取消。
    #[error("MCP operation was cancelled")]
    Cancelled,
}

/// HTTP 边界据以选择状态码的分类。新增分类时，逐类映射的代码会在编译时被提醒。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum McpErrorKind {
    /// 请求有误，对应 400。
    Invalid,
    /// 没有这个资源，对应 404。
    NotFound,
    /// 与现有状态冲突，对应 409。
    Conflict,
    /// 没有提供的能力，对应 400。
    Unsupported,
    /// 策略拒绝，对应 403。
    PermissionDenied,
    /// 暂时不可用，对应 503。
    Unavailable,
    /// 操作方内部的问题，对应 500。
    Internal,
    /// 操作超时，对应 504。
    Timeout,
    /// 操作被取消，对应 499。
    Cancelled,
}

impl McpError {
    /// 这个错误在 HTTP 边界上的分类。
    #[must_use]
    pub fn kind(&self) -> McpErrorKind {
        match self {
            Self::Invalid(_) => McpErrorKind::Invalid,
            Self::NotFound(_)
            | Self::ToolNotFound { .. }
            | Self::ResourcesUnsupported(_)
            | Self::ResourceNotFound { .. } => McpErrorKind::NotFound,
            Self::Conflict(_) | Self::AlreadyExists(_) | Self::NotConnected { .. } => {
                McpErrorKind::Conflict
            }
            Self::Unsupported(_) => McpErrorKind::Unsupported,
            Self::PermissionDenied(_) => McpErrorKind::PermissionDenied,
            Self::Unavailable(_) => McpErrorKind::Unavailable,
            Self::Io(_)
            | Self::ToolCall { .. }
            | Self::ResourceCall { .. }
            | Self::ListFailed(..) => McpErrorKind::Internal,
            Self::Timeout => McpErrorKind::Timeout,
            Self::Cancelled => McpErrorKind::Cancelled,
        }
    }
}

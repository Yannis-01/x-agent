//! MCP 服务器的状态、工具和调用结果。

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{McpScope, McpTransport};

/// 服务器当前的连接状态。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpServerState {
    /// 已经完成协议握手，可以调用工具。
    Connected,
    /// 没有连接：被用户停用、等待项目审批，或者尚未连接。
    Disabled,
    /// 连接没有成功。原因见状态里的 `error`。
    Failed,
    /// 远端要求认证，当前没有可用的凭据。
    NeedsAuth,
    /// 来自项目配置，等待用户批准是否使用。
    Pending,
}

impl McpServerState {
    /// HTTP 与事件里使用的拼写。
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Connected => "connected",
            Self::Disabled => "disabled",
            Self::Failed => "failed",
            Self::NeedsAuth => "needs_auth",
            Self::Pending => "pending",
        }
    }
}

/// 服务器提供的一个资源。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct McpResourceInfo {
    /// 提供这个资源的服务器。
    pub server: String,
    /// 服务器给出的资源地址。
    pub uri: String,
    /// 服务器给出的名称。
    pub name: String,
    /// 服务器给出的媒体类型；没有给出时为空。
    pub mime_type: Option<String>,
    /// 服务器给出的说明；没有给出时为空。
    pub description: Option<String>,
}

/// `resources/read` 返回的一项内容。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct McpResourceContent {
    /// 内容所属的资源地址。
    pub uri: String,
    /// 服务器给出的媒体类型；没有给出时为空。
    pub mime_type: Option<String>,
    /// 文本形式的资源内容；二进制内容为空。
    pub text: Option<String>,
    /// base64 编码的二进制内容；文本内容为空。
    pub blob: Option<String>,
}

/// 一次 `resources/read` 的结果。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct McpReadResult {
    /// 服务器返回的内容。
    pub contents: Vec<McpResourceContent>,
}

/// 服务器的能力。未连接的服务器各项均为假。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct McpCapabilities {
    /// 服务器提供了 `resources/list` 和 `resources/read`。
    pub resources: bool,
    /// 服务器提供了 `tools/list` 和 `tools/call`。
    pub tools: bool,
    /// 服务器提供了 `prompts/get`。
    pub prompts: bool,
}

/// 一台服务器当前的情况。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct McpServerStatus {
    /// 服务器名。
    pub name: String,
    /// 连接状态。
    pub state: McpServerState,
    /// 没有连接上的原因；已连接时为空。
    pub error: Option<String>,
    /// 生效配置所在的作用域。
    pub scope: McpScope,
    /// Compatibility origin, independent of scope.
    pub origin: Option<crate::McpConfigOrigin>,
    /// 传输方式；配置无法解析时为空。
    pub transport: Option<McpTransport>,
    /// 配置文件的展示路径；运行时登记的服务器没有。
    pub config_path: Option<String>,
    /// 连接后取得的工具，按工具名排序；没有连接时为空。
    pub tools: Vec<McpToolInfo>,
    /// 远端是否带有凭据；本地子进程为空。
    pub authenticated: Option<bool>,
    /// 连接后协商出的能力；没有连接时各项均为假。
    pub capabilities: McpCapabilities,
}

/// 一台已连接的服务器在上下文清单里的摘要。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct McpServerSummary {
    /// 服务器名。
    pub name: String,
    /// 这台服务器当前提供给模型的工具数量。
    pub tool_count: usize,
}

/// 服务器提供的一个工具。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct McpToolInfo {
    /// 提供这个工具的服务器。
    pub server: String,
    /// 服务器给出的工具名。
    pub name: String,
    /// 服务器给出的说明；服务器没有给出时为空字符串。
    pub description: String,
    /// 参数的 JSON Schema，是服务器给出的原始定义。
    pub input_schema: Value,
    /// 服务器的 `readOnlyHint` 为真时为 `true`。
    pub read_only: bool,
}

/// 工具返回给调用方的内容。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum McpContent {
    /// 文本。
    Text {
        /// 正文。
        text: String,
    },
    /// base64 编码的图片。
    Image {
        /// base64 编码的数据。
        data: String,
        /// 媒体类型。
        mime_type: String,
    },
    /// base64 编码的音频。
    Audio {
        /// base64 编码的数据。
        data: String,
        /// 媒体类型。
        mime_type: String,
    },
    /// 服务器内嵌的资源。
    Resource {
        /// 资源地址。
        uri: String,
        /// 媒体类型。
        mime_type: Option<String>,
        /// 文本形式的资源内容。
        text: Option<String>,
        /// base64 编码的二进制内容。
        blob: Option<String>,
    },
    /// 以上之外的内容块，保留原始 JSON。
    Other(Value),
}

/// 一次工具调用的结果。
#[derive(Clone, Debug, PartialEq)]
pub struct McpToolResult {
    /// 返回的内容。
    pub content: Vec<McpContent>,
    /// 服务器按输出结构给出的结果。
    pub structured: Option<Value>,
    /// 服务器把这次调用报告为失败。此时 `content` 里通常有错误说明。
    pub is_error: bool,
}

impl McpToolResult {
    /// 把各个文本块用换行连接。没有文本块时为空字符串。
    #[must_use]
    pub fn text(&self) -> String {
        let mut text = String::new();
        for content in &self.content {
            if let McpContent::Text { text: part } = content {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(part);
            }
        }
        text
    }
}

/// 用户对服务器问询的答复。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ElicitationAction {
    /// 同意并提供内容。
    Accept,
    /// 不提供内容，操作可以继续。
    Decline,
    /// 取消整个操作。
    Cancel,
}

/// 一条等待答复的问询。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct McpElicitation {
    /// 发起问询的服务器。
    pub server: String,
    /// 问询标识，答复时用它匹配。网址模式下是服务器给出的标识；表单模式下由
    /// MCP 客户端生成。
    pub elicitation_id: String,
    /// 服务器给出的说明。
    pub message: String,
    /// 问询的模式和参数。
    pub mode: McpElicitationMode,
}

/// 问询的模式。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum McpElicitationMode {
    /// 请用户填写一张表单，参数是服务器声明的 JSON Schema。
    Form {
        /// 服务器声明的 JSON Schema。
        requested_schema: Value,
    },
    /// 请用户打开一个地址完成操作。
    Url {
        /// 需要打开的地址。
        url: String,
    },
}

#[cfg(test)]
#[path = "../tests/unit/status/tests.rs"]
mod tests;

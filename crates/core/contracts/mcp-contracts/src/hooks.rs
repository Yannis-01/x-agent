//! MCP 客户端为声明式 Hook 提供的接入点。
//!
//! 两类接入点：
//!
//! - **问询的两个 waterfall**。服务器向用户发起问询（elicitation）时，MCP 客户端先把
//!   请求交给 [`ElicitationWaterfall`]：有监听方给出决定时直接用这个决定答复服务器，
//!   不再打扰用户。没有决定时照常交给用户；用户的答复在送回服务器之前再经过
//!   [`ElicitationResultWaterfall`]，监听方可以改写它。没有监听方时，行为与不接
//!   Hook 时完全相同。
//! - **[`McpToolHookExecutor`]**。`mcp_tool` 型 Hook 通过它在已有的连接上调用工具，
//!   不新建连接。
//!
//! 解析 Hook 的配置、匹配条件和执行方式（matcher、once、async 等）属于 hook 模块，
//! 这里只定义挂点，以及挂点两侧传递的类型。

use cordis_rs::{Event, Service};
use core_contracts::{CancellationToken, SessionId};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{future::Future, pin::Pin, sync::Arc, time::Instant};
use tool_execution_contracts::TrustedCaller;

use crate::status::ElicitationAction;

/// [`McpToolHookExecutor::execute`] 返回的将来。
pub type McpToolHookFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 问询的模式。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ElicitationMode {
    /// 请用户填写一张表单。
    Form,
    /// 请用户打开一个网址。
    Url,
}

/// 发起问询之前交给 `mcp.elicitation` 的信息。
#[derive(Clone, Debug, PartialEq)]
pub struct ElicitationArgs {
    /// 发起这次问询的服务器当前为之服务的会话。连接是整个进程共用的，MCP 客户端取
    /// 这台服务器上正在执行的工具调用所属的会话；没有这样的调用时为空。
    pub session_id: SessionId,
    /// 发起问询的服务器名。
    pub mcp_server_name: String,
    /// 问询标识，答复时用它匹配。网址模式下是服务器给出的标识；表单模式下由
    /// MCP 客户端生成，所以总是有值。
    pub elicitation_id: Option<String>,
    /// 表单模式下服务器声明的填写格式（JSON Schema）。
    pub requested_schema: Option<Value>,
    /// 服务器给出的说明。
    pub message: String,
    /// 网址模式下请用户打开的地址。
    pub url: Option<String>,
    /// 问询的模式。服务器使用了以上两种之外的模式时为空，这种问询无法呈现给用户。
    pub mode: Option<ElicitationMode>,
}

/// 对一条问询的答复。
#[derive(Clone, Debug, PartialEq)]
pub struct ElicitationDecision {
    /// 答复的方式。
    pub action: ElicitationAction,
    /// 同意时填写的内容。
    pub content: Option<Value>,
}

/// 问询交给用户之前的挂点，事件名是 `mcp.elicitation`。
///
/// 没有监听方作出决定时（返回值为空），问询照常交给用户。
pub struct ElicitationWaterfall;

impl Event for ElicitationWaterfall {
    const NAME: &'static str = "mcp.elicitation";
    type Args = ElicitationArgs;
    type Output = Option<ElicitationDecision>;
}

/// 用户的答复送回服务器之前交给 `mcp.elicitation_result` 的信息。
#[derive(Clone, Debug, PartialEq)]
pub struct ElicitationResultArgs {
    /// 发起这次问询的服务器当前为之服务的会话，取法与 [`ElicitationArgs::session_id`]
    /// 相同。
    pub session_id: SessionId,
    /// 发起问询的服务器名。
    pub mcp_server_name: String,
    /// 问询标识，与请求时给出的相同。
    pub elicitation_id: Option<String>,
    /// 用户的答复方式。
    pub action: ElicitationAction,
    /// 用户填写的内容。
    pub content: Option<Value>,
    /// 问询的模式。
    pub mode: Option<ElicitationMode>,
}

/// 用户的答复送回服务器之前的挂点，事件名是 `mcp.elicitation_result`。
///
/// waterfall 的结果是最终送回服务器的答复。监听方返回的决定里没有填写内容时，沿用
/// 用户填写的内容。
pub struct ElicitationResultWaterfall;

impl Event for ElicitationResultWaterfall {
    const NAME: &'static str = "mcp.elicitation_result";
    type Args = ElicitationResultArgs;
    type Output = ElicitationDecision;
}

/// `mcp_tool` 型 Hook 发起的一次工具调用。
pub struct McpToolHookRequest {
    /// 发起调用的可信调用方。
    pub caller: TrustedCaller,
    /// 调用方所属的会话。
    pub session_id: SessionId,
    /// 服务器的名字。
    pub server: String,
    /// 服务器提供的工具名。
    pub tool: String,
    /// 传给工具的参数。
    pub arguments: Value,
    /// 触发这次 Hook 的事件带来的输入，只作为调用的上下文。
    pub event_input: Value,
    /// 这次调用最晚结束的时间。
    pub deadline: Instant,
    /// 取消信号。
    pub cancellation: CancellationToken,
}

/// `mcp_tool` 型 Hook 调用工具得到的结果。
#[derive(Clone, Debug, PartialEq)]
pub struct McpToolHookOutput {
    /// 服务器返回的内容块，是服务器给出的原始 JSON。
    pub content: Value,
    /// 服务器按输出结构给出的结果。
    pub structured: Option<Value>,
    /// 服务器把这次调用报告为失败。
    pub is_error: bool,
}

/// `mcp_tool` 型 Hook 调用工具失败的原因。
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum McpToolHookError {
    /// 服务器没有连接。调用方不应该等待它连接，也不会自动发起连接。
    #[error("MCP server {0} is not connected")]
    ServerNotConnected(String),
    /// 服务器不提供这个工具。
    #[error("MCP server {0} does not offer the tool {1}")]
    ToolNotFound(String, String),
    /// 配置里禁用了这个工具，或者调用方无权使用它。
    #[error("the tool {1} of MCP server {0} is not allowed for this caller")]
    Denied(String, String),
    /// 超过了请求里给出的截止时间，或者服务器配置的单次调用时限。
    #[error("the MCP tool call timed out")]
    Timeout,
    /// 调用在完成之前被取消。
    #[error("the MCP tool call was cancelled")]
    Cancelled,
    /// 服务器返回错误，或者调用无法发出。
    #[error("the MCP tool call failed: {0}")]
    Execution(String),
}

/// 供 `mcp_tool` 型 Hook 调用 MCP 工具的能力，由 MCP 插件提供。
///
/// 实现在服务器已有的连接上调用工具，不新建连接。服务器没有连接时立即返回
/// [`McpToolHookError::ServerNotConnected`]，不会挂起。
pub trait McpToolHookExecutor: Send + Sync {
    /// 调用 `request` 指定的工具。
    fn execute<'a>(
        &'a self,
        request: McpToolHookRequest,
    ) -> McpToolHookFuture<'a, Result<McpToolHookOutput, McpToolHookError>>;
}

/// [`McpToolHookExecutor`] 的 Service 槽，Service 名是 `codeagent.mcp.hooks`。
pub struct McpToolHookExecutorService(pub Arc<dyn McpToolHookExecutor>);

impl Service for McpToolHookExecutorService {
    const NAME: &'static str = "codeagent.mcp.hooks";
}

#[cfg(test)]
#[path = "../tests/unit/hooks/tests.rs"]
mod tests;

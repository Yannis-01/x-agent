//! `/context` 分析的明细收集 waterfall 契约。
//!
//! `analyze_context` 在组装完基础口径后把四类 token 明细派发出去，订阅方（技能清单、MCP 工具、
//! 子代理定义、记忆文件各自的业务域）就地补齐自己负责的条目；没有订阅方时原样返回。

use cordis_rs::Event;
use core_contracts::{ModelRef, SessionId};

use crate::context::TokenDetails;

/// `analyze_context` 的明细收集 waterfall `session-management/post/context/analyze`。
///
/// `Args` 与 `Output` 都是同一种载荷：订阅方拿到 `session_id` / `model` 作为取数上下文，
/// 在 `details` 上补齐自己负责的条目，改完交给下一层。
pub struct ContextAnalyzeEvent;

impl Event for ContextAnalyzeEvent {
    const NAME: &'static str = "session-management/post/context/analyze";
    type Args = ContextAnalyzePayload;
    type Output = ContextAnalyzePayload;
}

/// `session-management/post/context/analyze` 的载荷：分析目标与会话的四类 token 明细。
///
/// `details` 复用 [`TokenDetails`]：记忆文件逐文件、MCP 工具逐工具、自定义 agent 逐 agent、
/// skill 逐条，与 `/context` 响应里的四类明细一一对应。
#[derive(Clone, Debug)]
pub struct ContextAnalyzePayload {
    /// 被分析的会话。
    pub session_id: SessionId,
    /// 该会话当前使用的模型，明细计量与分类计量同一口径。
    pub model: ModelRef,
    /// 四类 token 明细；进上下文时的占用（`mcp_tools` 带 `is_loaded`）。
    pub details: TokenDetails,
}

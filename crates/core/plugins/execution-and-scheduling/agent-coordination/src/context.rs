//! 工具调用上下文里的可信调用方视图。
//!
//! 协同层的入参（`parent_session_id`、`agent_id`、`parent_agent_id`）一律从宿主铸造的
//! [`TrustedCaller`](tool_execution_contracts::TrustedCaller) 派生，不从模型 JSON 里取：
//! 模型可以伪造字段，伪造不了授权域内的调用方对象。

use agent_coordination_contracts::AgentCoordinationError;
use core_contracts::{AgentId, SessionId};
use tool_execution_contracts::ToolCallContext;

/// 一次工具调用的可信调用方身份。
pub struct CallerView {
    /// 调用方所在的会话（父会话）。
    pub session_id: SessionId,
    /// 调用方的代理标识（父代理）。
    pub agent_id: AgentId,
}

impl CallerView {
    /// 从工具调用上下文读取可信调用方。
    ///
    /// 身份只来自 `context.access().caller()`：`ToolCallContext` 在构造时已经校验过请求与会话
    /// 一致，所以这里不再接受任何旁路参数。调用方对象缺少会话或代理标识时返回
    /// [`AgentCoordinationError::MissingField`]——`TrustedCaller` 的铸造端口拒绝空标识，
    /// 这个分支是防御性兜底，正常路径不会走到。
    pub fn from_tool_context(
        context: &ToolCallContext,
    ) -> Result<CallerView, AgentCoordinationError> {
        let caller = context.access().caller();
        let session_id = caller.session_id();
        let agent_id = caller.agent_id();
        if session_id.is_empty() || agent_id.is_empty() {
            return Err(AgentCoordinationError::MissingField {
                field: "caller".into(),
            });
        }
        Ok(CallerView {
            session_id: session_id.clone(),
            agent_id: agent_id.clone(),
        })
    }
}

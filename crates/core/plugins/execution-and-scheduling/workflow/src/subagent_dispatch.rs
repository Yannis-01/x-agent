//! 子代理派发适配器：把工作流里的 `agent()` 转成一次同步子代理派发。
//!
//! 调用方身份来自构造时钉住的会话与代理标识（装配方负责给出），脚本选项映射到
//! `DispatchInput` 的对应字段。工作流只接受**同步**结果；后台/继承/静默形态一律
//! 按失败处理，因为 `agent()` 的返回值必须立即交给脚本。

use std::path::PathBuf;
use std::sync::Arc;

use core_contracts::{AgentId, SessionId};
use serde_json::Value;
use subagent_contracts::subagent::{
    CallerContext, DispatchInput, DispatchResult, IsolationMode, RunMode, Subagent,
};

use crate::workflow::execute::{AgentDispatcher, AgentRequest};

/// 把 `agent()` 派发到子代理端口的适配器。
pub struct SubagentDispatcher {
    /// 子代理端口。
    subagent: Arc<dyn Subagent>,
    /// 调用方会话；派发结果归属这个会话。
    session_id: SessionId,
    /// 调用方代理标识。
    agent_id: AgentId,
    /// 异步运行时句柄；适配器在工作线程上调用 `block_on`。
    handle: tokio::runtime::Handle,
}

impl SubagentDispatcher {
    /// 用子代理端口、调用方身份与运行时句柄构造适配器。
    pub fn new(
        subagent: Arc<dyn Subagent>,
        session_id: SessionId,
        agent_id: AgentId,
        handle: tokio::runtime::Handle,
    ) -> Self {
        Self {
            subagent,
            session_id,
            agent_id,
            handle,
        }
    }
}

impl AgentDispatcher for SubagentDispatcher {
    fn dispatch(&self, request: AgentRequest) -> Result<Value, String> {
        let options = request.options.as_object();
        let text = |key: &str| {
            options
                .and_then(|options| options.get(key))
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        let isolation = match text("isolation").as_deref() {
            Some("worktree") => Some(IsolationMode::Worktree),
            _ => None,
        };
        let run_mode = match text("isolation").as_deref() {
            Some("fork") => RunMode::Fork,
            _ => RunMode::Sync,
        };
        let agent_type = text("subagentType")
            .or_else(|| text("agentType"))
            .or_else(|| text("agent_type"));
        let max_turns = options
            .and_then(|options| options.get("maxTurns"))
            .and_then(Value::as_u64)
            .map(|turns| turns as u32);
        let input = DispatchInput {
            description: text("description").unwrap_or_else(|| request.prompt.clone()),
            task_prompt: request.prompt.clone(),
            agent_type,
            run_mode: Some(run_mode),
            register_name: None,
            isolation,
            model: text("model"),
            permission_mode: text("permissionMode"),
            cwd: text("cwd").map(PathBuf::from),
            max_turns,
            system_prompt: None,
            tool_policy: None,
            tool_call: None,
        };
        let caller = CallerContext {
            session_id: self.session_id.clone(),
            agent_id: self.agent_id.clone(),
            agent_type: None,
        };
        let result = self
            .handle
            .block_on(self.subagent.dispatch(input, caller))
            .map_err(|error| error.to_string())?;
        match result {
            DispatchResult::Sync(sync) => {
                Ok(sync.content.map(Value::String).unwrap_or(Value::Null))
            }
            _ => Err("the subagent did not return synchronously".to_owned()),
        }
    }
}

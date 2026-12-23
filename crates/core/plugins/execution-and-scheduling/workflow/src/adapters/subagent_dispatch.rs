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

use crate::workflow::execution::sandbox::{AgentDispatcher, AgentRequest};

/// 把 `agent()` 派发到子代理端口的适配器。
pub struct SubagentDispatcher {
    /// 子代理端口。
    subagent: Arc<dyn Subagent>,
    /// 异步运行时句柄；适配器在工作线程上调用 `block_on`。
    handle: tokio::runtime::Handle,
}

impl SubagentDispatcher {
    /// 用子代理端口与运行时句柄构造适配器。
    pub fn new(subagent: Arc<dyn Subagent>, handle: tokio::runtime::Handle) -> Self {
        Self { subagent, handle }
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
        // 请求了结构化返回时，把子代理交回的 JSON 文本解析成对象再交给脚本；
        // 文本不是合法 JSON 按派发失败处理，交给执行器的 schema 校验去判形状。
        let structured = options.is_some_and(|options| options.contains_key("schema"));
        let input = DispatchInput {
            description: text("description").unwrap_or_else(|| request.prompt.clone()),
            task_prompt: request.prompt.clone(),
            agent_type,
            run_mode: Some(run_mode),
            silent: None,
            isolation,
            model: text("model"),
            permission_mode: text("permissionMode"),
            cwd: text("cwd").map(PathBuf::from),
            max_turns,
            system_prompt: None,
            tool_policy: None,
            extra: None,
            tool_call: None,
        };
        let caller = request
            .caller
            .as_ref()
            .ok_or_else(|| "the workflow run has no caller identity".to_owned())?;
        let caller = CallerContext {
            session_id: SessionId::new(&caller.session_id),
            agent_id: AgentId::new(&caller.agent_id),
            agent_type: None,
        };
        let result = self
            .handle
            .block_on(self.subagent.dispatch(input, caller))
            .map_err(|error| error.to_string())?;
        match result {
            DispatchResult::Sync(sync) => {
                if structured {
                    let Some(content) = sync.content else {
                        return Err("the subagent returned no structured content".to_owned());
                    };
                    serde_json::from_str(&content)
                        .map_err(|_| "the subagent did not return structured JSON".to_owned())
                } else {
                    Ok(sync.content.map(Value::String).unwrap_or(Value::Null))
                }
            }
            _ => Err("the subagent did not return synchronously".to_owned()),
        }
    }
}

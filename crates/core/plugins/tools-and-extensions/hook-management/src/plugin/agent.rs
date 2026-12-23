//! agent 型 hook 的派发参数与结果映射：与具体服务解耦，便于单测。
use hook_management_contracts::{HookError, ReadonlyAgentRequest};
use serde_json::{Value, json};
use subagent_contracts::subagent::{CallerContext, DispatchInput, DispatchResult, RunMode};

/// 构造一次只读子代理派发：固定 Explore（内置只读定义）与同步形态。
pub(super) fn dispatch_for(request: &ReadonlyAgentRequest) -> (DispatchInput, CallerContext) {
    let dispatch = DispatchInput {
        description: "hook agent".into(),
        task_prompt: request.prompt.clone(),
        agent_type: Some("Explore".into()),
        run_mode: Some(RunMode::Sync),
        isolation: None,
        // Hook 触发的派发是只读门回答，必须留在任务/派发台账里可追溯：不静默、不带自定义扩展。
        silent: None,
        model: request.model.clone(),
        permission_mode: None,
        cwd: None,
        max_turns: None,
        system_prompt: None,
        tool_policy: None,
        extra: None,
        // hook 触发的派发不是工具调用：没有调用编号与轮次可带。
        tool_call: None,
    };
    let caller = CallerContext {
        session_id: core_contracts::SessionId::new(request.session_id.clone()),
        agent_id: core_contracts::AgentId::new("hook-agent"),
        agent_type: None,
    };
    (dispatch, caller)
}

/// 把派发结果映射成条件门回答：同步结果带内容；执行失败返回 Err（非阻断错误）。
pub(super) fn outcome(
    result: Result<DispatchResult, subagent_contracts::SubagentError>,
) -> Result<Value, HookError> {
    match result {
        Ok(DispatchResult::Sync(result)) => {
            let mut answer = super::gate::answer(result.content.as_deref().unwrap_or_default());
            if let Some(object) = answer.as_object_mut() {
                object.insert("tool_calls".into(), json!(result.tool_calls));
            }
            Ok(answer)
        }
        Ok(_) => Ok(json!({ "ok": true })),
        Err(error) => Err(HookError::Execution(error.to_string())),
    }
}

#[cfg(test)]
#[path = "../../tests/unit/plugin/agent.rs"]
mod tests;

//! agent 型 hook 的派发参数与结果映射。
use agent_coordination_contracts::subagent::{DispatchResult, SubagentForm};
use core_contracts::AgentId;
use hook_management_contracts::ReadonlyAgentRequest;

use super::super::super::plugin::agent::{dispatch_for, outcome};

fn request(prompt: &str) -> ReadonlyAgentRequest {
    ReadonlyAgentRequest {
        session_id: "s-1".into(),
        prompt: prompt.into(),
        model: None,
        hook_name: "PreToolUse".into(),
    }
}

#[test]
fn dispatch_uses_the_read_only_explore_agent_in_sync_form() {
    let (dispatch, caller) = dispatch_for(&request("查一下依赖版本"));
    assert_eq!(dispatch.task_prompt, "查一下依赖版本");
    assert_eq!(dispatch.agent_type.as_deref(), Some("Explore"));
    assert_eq!(
        dispatch.run_mode,
        Some(agent_coordination_contracts::subagent::RunMode::Sync)
    );
    assert_eq!(caller.session_id.to_string(), "s-1");
    assert_eq!(caller.agent_id, AgentId::new("hook-agent"));
}

#[test]
fn dispatch_passes_through_the_requested_model() {
    let mut req = request("prompt");
    req.model = Some("provider/model".into());
    let (dispatch, _) = dispatch_for(&req);
    assert_eq!(dispatch.model.as_deref(), Some("provider/model"));
}

#[test]
fn sync_result_carries_content_and_tool_calls() {
    let result = DispatchResult::Sync(agent_coordination_contracts::subagent::SyncResult {
        content: Some("结果".into()),
        tool_calls: 2,
        duration_ms: 10,
        usage: Default::default(),
        agent_id: AgentId::new("agent-1"),
        actual_form: SubagentForm::Sync,
    });
    let value = outcome(Ok(result)).expect("sync dispatch maps to an answer");
    assert_eq!(value["ok"], serde_json::json!(true));
    assert_eq!(value["content"], serde_json::json!("结果"));
    assert_eq!(value["tool_calls"], serde_json::json!(2));
}

#[test]
fn dispatch_failure_is_an_execution_error_not_a_block() {
    let error = agent_coordination_contracts::AgentCoordinationError::AgentTypeNotFound {
        agent_type: "Explore".into(),
    };
    let error = outcome(Err(error)).expect_err("dispatch failure surfaces as execution error");
    assert!(error.to_string().contains("Explore"));
}

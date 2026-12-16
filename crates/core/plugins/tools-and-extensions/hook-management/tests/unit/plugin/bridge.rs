//! Stop hook 出参到续推决定的方言转换。
use agent_runtime_contracts::execution_and_scheduling::LoopErrorReason;
use context_management_contracts::session_management::compact::CompactTrigger;
use hook_management_contracts::{
    ExecuteCodeAgentHookRequest, HookBatchResult, HookDecision, HookOutcome,
};
use mcp_contracts::hooks::ElicitationMode;

use super::{
    compact_trigger_name, elicitation_mode_name, sanitize_policy_config_change, stop_continuation,
    stop_failure_error,
};

fn request(source: &str) -> ExecuteCodeAgentHookRequest {
    ExecuteCodeAgentHookRequest {
        invocation_id: None,
        recheck: None,
        hook_name: "ConfigChange".into(),
        cwd: std::env::current_dir().unwrap_or_default(),
        session_id: String::new(),
        input: serde_json::json!({ "source": source }),
        managed: false,
        decision_only: false,
        budget: std::time::Duration::from_secs(1),
        non_interactive: true,
    }
}

fn batch(decision: Option<HookDecision>) -> HookBatchResult {
    HookBatchResult {
        outcome: HookOutcome::Success,
        decision,
        ..Default::default()
    }
}

#[test]
fn no_opinion_defers_to_the_continuation_chain() {
    assert!(stop_continuation(&batch(None)).is_none());
}

#[test]
fn continue_false_stops_the_loop() {
    let mut b = batch(None);
    b.stop_loop = true;
    let c = stop_continuation(&b).unwrap();
    assert!(!c.is_continue);
}

#[test]
fn deny_blocks_stopping_and_feeds_back() {
    let mut b = batch(Some(HookDecision::Deny));
    b.additional_contexts.push("keep going".into());
    let c = stop_continuation(&b).unwrap();
    assert!(c.is_continue);
    assert_eq!(c.input.as_deref(), Some("keep going"));
}

#[test]
fn blocking_error_forces_continuation() {
    let mut b = batch(None);
    b.blocking_errors.push("blocked".into());
    let c = stop_continuation(&b).unwrap();
    assert!(c.is_continue);
    assert_eq!(c.input.as_deref(), Some("blocked"));
}

#[test]
fn allow_permits_stopping() {
    let c = stop_continuation(&batch(Some(HookDecision::Allow))).unwrap();
    assert!(!c.is_continue);
}

#[test]
fn policy_config_change_is_always_audit_only() {
    let mut result = batch(Some(HookDecision::Deny));
    result.outcome = HookOutcome::Blocked;
    result.blocking_errors.push("policy veto".into());
    sanitize_policy_config_change(&mut result, &request("policy_settings"));

    assert_eq!(result.outcome, HookOutcome::Success);
    assert!(result.decision.is_none());
    assert!(result.blocking_errors.is_empty());
}

#[test]
fn non_policy_config_change_can_still_block() {
    let mut result = batch(Some(HookDecision::Deny));
    result.outcome = HookOutcome::Blocked;
    result.blocking_errors.push("project veto".into());
    sanitize_policy_config_change(&mut result, &request("project_settings"));

    assert_eq!(result.outcome, HookOutcome::Blocked);
    assert_eq!(result.decision, Some(HookDecision::Deny));
    assert!(!result.blocking_errors.is_empty());
}

#[test]
fn compact_matchers_use_claude_lowercase_vocabulary() {
    assert_eq!(compact_trigger_name(CompactTrigger::Manual), "manual");
    assert_eq!(compact_trigger_name(CompactTrigger::Auto), "auto");
    assert_eq!(compact_trigger_name(CompactTrigger::Reactive), "auto");
}

#[test]
fn stop_failure_errors_use_stable_claude_types() {
    assert_eq!(
        stop_failure_error(LoopErrorReason::InvalidRequest),
        "invalid_request"
    );
    assert_eq!(
        stop_failure_error(LoopErrorReason::Transient),
        "server_error"
    );
    assert_eq!(stop_failure_error(LoopErrorReason::AfterHook), "unknown");
}

#[test]
fn elicitation_mode_uses_the_claude_vocabulary() {
    assert_eq!(
        elicitation_mode_name(Some(&ElicitationMode::Form)),
        serde_json::json!("form")
    );
    assert_eq!(
        elicitation_mode_name(Some(&ElicitationMode::Url)),
        serde_json::json!("url")
    );
    assert_eq!(elicitation_mode_name(None), serde_json::Value::Null);
}

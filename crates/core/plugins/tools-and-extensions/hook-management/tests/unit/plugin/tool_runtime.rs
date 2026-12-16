//! PermissionRequest 的处置判定：只有钩子明确的意见才生效，其余交回权限判断。
use hook_management_contracts::{HookBatchResult, HookDecision, HookOutcome, HookResult};
use serde_json::json;
use tool_execution_contracts::{PreToolDecision, ToolResult};

use super::super::super::plugin::tool_runtime::{
    PermissionVerdict, apply_tool_output_patch, auto_mode_permission_denied, before_decision,
    permission_denial_allows_retry, permission_verdict,
};

fn batch(decision: Option<HookDecision>, reason: Option<&str>) -> HookBatchResult {
    let mut result = HookResult {
        decision,
        reason: reason.map(str::to_owned),
        ..Default::default()
    };
    result.succeeded = true;
    HookBatchResult {
        outcome: HookOutcome::Success,
        decision,
        results: vec![result],
        ..Default::default()
    }
}

#[test]
fn only_auto_mode_classifier_denials_are_permission_denied() {
    assert!(auto_mode_permission_denied(
        "auto mode classifier denied the operation",
        None
    ));
    assert!(auto_mode_permission_denied(
        "auto mode classifier unavailable: write operation denied",
        None
    ));
    assert!(!auto_mode_permission_denied(
        "auto mode keeps the rule result",
        None
    ));
}

#[test]
fn no_verdict_permission_denials_suppress_retry() {
    assert!(permission_denial_allows_retry(
        "auto mode classifier denied the operation",
        None
    ));
    assert!(!permission_denial_allows_retry(
        "auto mode classifier unavailable: write operation denied",
        None
    ));
}

#[test]
fn denial_code_decides_before_the_reason_text() {
    assert!(auto_mode_permission_denied(
        "unrelated text",
        Some("auto_classifier_denied")
    ));
    assert!(auto_mode_permission_denied(
        "unrelated text",
        Some("auto_classifier_no_verdict")
    ));
    assert!(!auto_mode_permission_denied(
        "auto mode classifier denied the operation",
        Some("rule_denied")
    ));
    assert!(!permission_denial_allows_retry(
        "auto mode classifier denied the operation",
        Some("auto_classifier_no_verdict")
    ));
    assert!(permission_denial_allows_retry(
        "auto mode classifier unavailable: write operation denied",
        Some("auto_classifier_denied")
    ));
}

#[test]
fn updated_tool_output_replaces_the_whole_result() {
    let mut result = ToolResult {
        content: "old".into(),
        structured: Some(json!({"old": true})),
        truncated: true,
        is_error: true,
    };
    apply_tool_output_patch(&mut result, &json!("redacted"));
    assert_eq!(result.content, "redacted");
    assert_eq!(result.structured, None);
    assert!(!result.truncated);
    assert!(!result.is_error);

    apply_tool_output_patch(
        &mut result,
        &json!({"content": "new", "structured": {"stdout": "new"}, "truncated": true, "isError": true}),
    );
    assert_eq!(result.content, "new");
    assert_eq!(result.structured, Some(json!({"stdout": "new"})));
    assert!(result.truncated);
    assert!(result.is_error);

    apply_tool_output_patch(&mut result, &json!({"stdout": "arbitrary"}));
    assert_eq!(result.content, "");
    assert_eq!(result.structured, Some(json!({"stdout": "arbitrary"})));
}

#[test]
fn without_a_hook_decision_the_permission_still_decides() {
    let verdict = permission_verdict(&batch(None, None));
    assert!(matches!(verdict, PermissionVerdict::Continue));
}

#[test]
fn an_explicit_allow_short_circuits_the_approval() {
    let verdict = permission_verdict(&batch(Some(HookDecision::Allow), None));
    assert!(matches!(verdict, PermissionVerdict::Approve));
}

#[test]
fn an_explicit_deny_rejects_with_the_hook_reason() {
    let verdict = permission_verdict(&batch(Some(HookDecision::Deny), Some("不允许")));
    match verdict {
        PermissionVerdict::Reject(reason) => assert_eq!(reason, "不允许"),
        _ => panic!("a deny must reject"),
    }
}

#[test]
fn an_empty_batch_never_approves() {
    let empty = HookBatchResult {
        outcome: HookOutcome::Success,
        ..Default::default()
    };
    assert!(matches!(
        permission_verdict(&empty),
        PermissionVerdict::Continue
    ));
}

#[test]
fn stop_loop_without_a_decision_denies_the_tool_with_the_stop_reason() {
    let mut batch = batch(None, None);
    batch.stop_loop = true;
    batch.results[0].stop_loop = true;
    batch.results[0].stop_reason = Some("stop requested by hook".into());

    match before_decision(&batch) {
        PreToolDecision::Deny { reason, .. } => {
            assert_eq!(reason, "stop requested by hook");
        }
        _ => panic!("continue:false must deny the current tool call"),
    }
}

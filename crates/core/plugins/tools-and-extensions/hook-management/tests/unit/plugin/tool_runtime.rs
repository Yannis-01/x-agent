//! PermissionRequest 的处置判定：只有钩子明确的意见才生效，其余交回权限判断。
use hook_management_contracts::{HookBatchResult, HookDecision, HookOutcome, HookResult};

use super::super::super::plugin::tool_runtime::{PermissionVerdict, permission_verdict};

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

//! PermissionRequest 的处置判定：只有钩子明确的意见才生效，其余交回权限判断。
use hook_management_contracts::{HookBatchResult, HookDecision, HookOutcome, HookResult};
use serde_json::json;
use tool_execution_contracts::{PreToolDecision, ToolResult};

use super::super::super::plugin::tool_runtime::{
    PermissionVerdict, apply_output_replacement, apply_tool_output_patch,
    auto_mode_permission_denied, before_decision, permission_denial_allows_retry,
    permission_verdict, restrict, tool_response,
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
    assert_eq!(
        apply_tool_output_patch(&mut result, &json!("redacted")),
        None
    );
    assert_eq!(result.content, "redacted");
    // 只改模型看到的内容；工具已经执行完的结构化产物与状态原样保留。
    assert_eq!(result.structured, Some(json!({"old": true})));
    assert!(result.truncated);
    assert!(result.is_error);

    assert_eq!(
        apply_tool_output_patch(
            &mut result,
            &json!({"content": "new", "structured": {"stdout": "new"}, "truncated": true, "isError": true}),
        ),
        None
    );
    assert_eq!(result.content, "new");
    assert_eq!(result.structured, Some(json!({"stdout": "new"})));
    assert!(result.truncated);
    assert!(result.is_error);

    // Claude Code 的 Bash 输出结构：stdout/stderr 拼成模型可见文本。
    assert_eq!(
        apply_tool_output_patch(&mut result, &json!({"stdout": "arbitrary"})),
        None
    );
    assert_eq!(result.content, "arbitrary");
    assert_eq!(result.structured, Some(json!({"stdout": "new"})));
}

#[test]
fn unknown_replacement_shape_never_blanks_the_model_visible_output() {
    let mut result = ToolResult {
        content: "old".into(),
        structured: Some(json!({"old": true})),
        truncated: false,
        is_error: false,
    };
    assert_eq!(
        apply_tool_output_patch(&mut result, &json!({"totally": "unknown"})),
        Some("hook.output_shape_unknown")
    );
    // 认不出的形状也要让模型看到替换值，不能把工具结果吞成空串。
    assert_eq!(result.content, r#"{"totally":"unknown"}"#);
    assert_eq!(result.structured, Some(json!({"old": true})));
}

#[test]
fn mcp_scoped_output_only_replaces_mcp_tools() {
    let mut batch = HookBatchResult {
        updated_mcp_tool_output: Some(json!({"content": "mcp redacted"})),
        ..Default::default()
    };

    // 非 MCP 工具：MCP 作用域的替换值不生效。
    let mut result = ToolResult::text("original");
    apply_output_replacement(&mut result, &batch, "Bash");
    assert_eq!(result.content, "original");

    // MCP 工具：生效。
    let mut result = ToolResult::text("original");
    apply_output_replacement(&mut result, &batch, "mcp__github__search");
    assert_eq!(result.content, "mcp redacted");

    // 通用替换值优先于 MCP 作用域的替换值。
    batch.updated_tool_output = Some(json!({"content": "general"}));
    let mut result = ToolResult::text("original");
    apply_output_replacement(&mut result, &batch, "mcp__github__search");
    assert_eq!(result.content, "general");
}

#[test]
fn content_block_array_replacement_becomes_visible_text() {
    // Claude Code 允许 MCP 工具用内容块数组替换输出，旧 CodeAgent 的 MCP 产物也是这个形状。
    let mut result = ToolResult::text("original");
    assert_eq!(
        apply_tool_output_patch(
            &mut result,
            &json!([{"type": "text", "text": "[redacted]"}])
        ),
        None
    );
    assert_eq!(result.content, "[redacted]");
}

#[test]
fn content_blocks_inside_the_output_object_are_read_as_text() {
    // 旧 CodeAgent 的 MCP 产物是 `{content: [内容块], isError}`，整体作为替换值给出时同样生效。
    let mut result = ToolResult {
        content: "original".into(),
        structured: Some(json!({"old": true})),
        truncated: false,
        is_error: false,
    };
    assert_eq!(
        apply_tool_output_patch(
            &mut result,
            &json!({
                "content": [{"type": "text", "text": "mcp redacted"}],
                "isError": true
            })
        ),
        None
    );
    assert_eq!(result.content, "mcp redacted");
    assert!(result.is_error);
    // 未显式给出的结构化产物保持原样。
    assert_eq!(result.structured, Some(json!({"old": true})));
}

#[test]
fn a_content_block_array_without_text_is_reported_as_an_unknown_shape() {
    let mut result = ToolResult::text("original");
    assert_eq!(
        apply_tool_output_patch(&mut result, &json!([{"type": "image", "data": "..."}])),
        Some("hook.output_shape_unknown")
    );
    // 认不出的形状也不能把模型可见输出吞掉。
    assert!(!result.content.is_empty());
}

#[test]
fn tool_response_carries_the_shell_compatible_fields() {
    // 旧 CodeAgent 与 Claude Code 的 Bash 产物都带 stdout/stderr/interrupted，
    // 脚本按这三个字段判断命令是否成功，Core 必须一并给出。
    let result = ToolResult {
        content: "found 3 results".into(),
        structured: Some(json!({
            "stdout": "found 3 results",
            "stderr": "",
            "exit_code": 0,
            "cancelled": false,
        })),
        truncated: false,
        is_error: false,
    };
    let response = tool_response(&result);
    assert_eq!(response["stdout"], json!("found 3 results"));
    assert_eq!(response["stderr"], json!(""));
    assert_eq!(response["interrupted"], json!(false));
    // Core 自己的字段保留。
    assert_eq!(response["content"], json!("found 3 results"));
    assert_eq!(response["truncated"], json!(false));
}

#[test]
fn tool_response_falls_back_to_the_visible_text_for_non_shell_tools() {
    let result = ToolResult {
        content: "tool finished".into(),
        structured: Some(json!({"created": true})),
        truncated: false,
        is_error: false,
    };
    let response = tool_response(&result);
    // 没有标准输出时用模型可见文本充当，脚本不会读到空值。
    assert_eq!(response["stdout"], json!("tool finished"));
    assert_eq!(response["stderr"], json!(""));
    assert_eq!(response["interrupted"], json!(false));
}

#[test]
fn tool_response_reports_an_interrupted_command() {
    let result = ToolResult {
        content: "partial output".into(),
        structured: Some(json!({"stdout": "partial output", "cancelled": true})),
        truncated: false,
        is_error: true,
    };
    let response = tool_response(&result);
    assert_eq!(response["interrupted"], json!(true));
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

#[test]
fn a_defer_decision_maps_to_the_deferred_tool_decision() {
    let verdict = before_decision(&batch(Some(HookDecision::Defer), Some("print mode only")));
    match verdict {
        PreToolDecision::Deferred { reason } => {
            assert_eq!(reason, "print mode only");
        }
        _ => panic!("defer must remain a deferred decision, not an approval request"),
    }
}

#[test]
fn defer_outranks_ask_but_not_deny() {
    let ask = PreToolDecision::Ask {
        reason: "approval requested".into(),
    };
    let deferred = PreToolDecision::Deferred {
        reason: "deferred".into(),
    };
    assert!(matches!(
        restrict(ask, deferred.clone()),
        PreToolDecision::Deferred { .. }
    ));

    let denied = PreToolDecision::Deny {
        reason: "not allowed".into(),
        code: None,
    };
    assert!(matches!(
        restrict(deferred, denied),
        PreToolDecision::Deny { .. }
    ));
}

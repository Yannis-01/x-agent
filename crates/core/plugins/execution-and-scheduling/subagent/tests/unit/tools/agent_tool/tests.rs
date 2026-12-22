//! `agent_tool` 的拒绝文案表与入参解析。
//!
//! 集成用例（`tests/tools.rs`）只看公开入口返回的载荷；这里看映射本身：错误码 → 固定文案必须稳定、
//! 互不相同，并且**永远不带上游原文**。入口见 `src/tools/agent_tool.rs` 里的 `#[cfg(test)]` +
//! `#[path]`。

use serde_json::json;
use subagent_contracts::SubagentError;

use super::*;
use crate::tools::{denial_reason, denial_reason_for};

/// 载荷解析：必填字段缺失、未知字段、以及两个布尔路由字段的类型。
#[test]
fn ut_parse_keeps_the_optional_routing_fields_typed() {
    let parsed = parse(&json!({
        "description": "review",
        "prompt": "say hi",
        "run_in_background": true,
        "inherit_context": true
    }))
    .expect("a minimal request parses");
    assert_eq!(parsed.description, "review");
    assert_eq!(parsed.prompt, "say hi");
    assert_eq!(parsed.run_in_background, Some(true));
    assert_eq!(parsed.inherit_context, Some(true));
    assert!(parsed.subagent_type.is_none());

    // 拆分（2026-12-16）：团队字段不再属于本工具——`deny_unknown_fields` 让旧式团队调用在
    // 解析期显式失败，而不是被静默忽略或改道派发；成员派生走 `agent_team` 的 `Teammate`。
    let error = parse(&json!({
        "description": "review",
        "prompt": "say hi",
        "team_name": "crew",
        "member_name": "alice"
    }))
    .expect_err("team fields are not part of the dispatch tool anymore");
    let ToolRuntimeError::InvalidInput { detail, .. } = error else {
        panic!("a team field is an input error");
    };
    assert!(
        detail.contains("team_name"),
        "the detail names the unknown field: {detail}"
    );

    // 缺省（`None`）与显式 `false` 不是同一种请求：前者交给派发层决定，后者是明确的同步请求。
    let parsed = parse(&json!({ "description": "review", "prompt": "say hi" }))
        .expect("the optional fields may be absent");
    assert_eq!(parsed.run_in_background, None);
    assert_eq!(parsed.inherit_context, None);
}

/// 解析失败不得回显入参里的值：提示词可能出现在 `prompt` 里。
#[test]
fn ut_a_parse_failure_names_the_fields_not_the_values() {
    let error = parse(&json!({ "description": "a secret prompt", "surprise": 1 }))
        .expect_err("unknown fields are rejected");
    let ToolRuntimeError::InvalidInput { detail, .. } = error else {
        panic!("a parse failure is an input error");
    };
    assert!(
        !detail.contains("a secret prompt"),
        "the detail never echoes the arguments: {detail}"
    );
    assert!(detail.contains("description") || detail.contains("prompt"));
}

/// 类型不符走的是另一条分支：serde 会原样引用出错的值，因此这里必须换成固定句子。
#[test]
fn ut_a_type_mismatch_is_rewritten_to_a_value_free_sentence() {
    let error = parse(&json!({ "description": "review", "prompt": 5 }))
        .expect_err("a numeric prompt is not a string");
    let ToolRuntimeError::InvalidInput { detail, .. } = error else {
        panic!("a type mismatch is an input error");
    };
    assert_eq!(
        detail,
        "the arguments do not match the schema: expected description, prompt and the optional \
         routing fields with their declared types",
        "the fixed sentence replaces serde's value-quoting message"
    );
    assert!(
        !detail.contains('5'),
        "the offending value is not quoted: {detail}"
    );
}

/// 输出描述器：正文先给出 `agent_id`，再按“有正文优先、否则任务编号、否则固定说明”选择内容。
#[test]
fn ut_describe_output_carries_the_agent_id_and_prefers_content() {
    let with_content = describe_output(&ToolRawOutput::new(json!({
        "agent_id": "agent-1",
        "form": "sync",
        "content": "done",
        "task_id": Value::Null
    })))
    .expect("a produced value always describes");
    assert_eq!(
        with_content.content,
        "the subagent's agent_id is agent-1\ndone"
    );
    assert_eq!(
        with_content
            .structured
            .as_ref()
            .map(|value| &value["agent_id"]),
        Some(&json!("agent-1")),
        "the structured value is preserved verbatim"
    );
    assert!(!with_content.is_error);

    let with_task = describe_output(&ToolRawOutput::new(json!({
        "agent_id": "agent-2",
        "form": "background",
        "content": Value::Null,
        "task_id": "task-1"
    })))
    .expect("a produced value always describes");
    assert_eq!(
        with_task.content,
        "the subagent's agent_id is agent-2\n\
         the subagent runs in the background as task task-1"
    );

    let without_output = describe_output(&ToolRawOutput::new(json!({
        "agent_id": "agent-3",
        "form": "sync",
        "content": Value::Null,
        "task_id": Value::Null
    })))
    .expect("a produced value always describes");
    assert_eq!(
        without_output.content,
        "the subagent's agent_id is agent-3\n\
         the subagent finished without producing any output"
    );
}

/// 每个已知错误码都有自己的固定文案；未在表里的码落到兜底句。
#[test]
fn ut_each_error_code_keeps_its_own_reason() {
    let table = [
        ("missing_field", "the request is missing a required field"),
        (
            "agent_type_not_found",
            "the requested subagent type was not found",
        ),
        (
            "nested_async_subagent_not_allowed",
            "a nested subagent cannot run in the background",
        ),
        (
            "concurrency_exceeded",
            "too many subagents are already running for this session",
        ),
        (
            "instance_limit",
            "the agent runtime is at its instance limit, so another agent cannot start now; \
             do not keep retrying, finish the task yourself or report the limit to the caller",
        ),
        (
            "unsupported_model_alias",
            "the model alias of the agent type is not supported yet",
        ),
        ("not_owner", "the caller does not own this agent or team"),
        ("runtime", "the agent run failed"),
    ];
    for (code, reason) in table {
        assert_eq!(denial_reason(code), reason);
        assert!(
            !denial_reason(code).contains(code),
            "the reason never repeats the code: {reason}"
        );
    }

    // 非空且互不相同：调用方可以只按文案区分不同结论。
    let mut reasons: Vec<&str> = [
        "missing_field",
        "agent_type_not_found",
        "agent_mode_not_subagent",
        "catalogue_unavailable",
        "nested_depth_exceeded",
        "concurrency_exceeded",
        "instance_limit",
        "nested_async_subagent_not_allowed",
        "silent_requires_async",
        "background_unavailable",
        "inherit_fork_not_interactive",
        "session_not_found",
        "agent_not_found",
        "session_record_missing",
        "not_owner",
        "unsupported_model_alias",
        "cancelled",
        "runtime",
        "task",
        "internal",
    ]
    .iter()
    .map(|code| denial_reason(code))
    .collect();
    reasons.sort_unstable();
    let distinct = reasons.len();
    reasons.dedup();
    assert_eq!(reasons.len(), distinct, "every code has its own sentence");

    // 上游新增变体落到兜底句：没有表就不猜结论。
    assert_eq!(
        denial_reason("some_future_code"),
        "the request could not be completed"
    );
    assert_eq!(
        denial_reason(""),
        "the request could not be completed",
        "an empty code is treated as unknown"
    );
}

/// 有可外传原因时，拒绝文案在固定句子之后追加原因码；没有原因时保持原句。
#[test]
fn a_cause_is_appended_to_the_fixed_sentence() {
    let with_cause = SubagentError::Runtime {
        detail: "C:\\secret\\path".to_owned(),
        cause: Some("agent.runtime.session_create_failed".to_owned()),
    };
    assert_eq!(
        denial_reason_for(&with_cause),
        "the agent run failed (agent.runtime.session_create_failed)"
    );
    assert!(
        !denial_reason_for(&with_cause).contains("secret"),
        "the detail never reaches the reason"
    );

    let without_cause = SubagentError::Runtime {
        detail: "upstream".to_owned(),
        cause: None,
    };
    assert_eq!(
        denial_reason_for(&without_cause),
        denial_reason(without_cause.code()),
        "no cause keeps the fixed sentence"
    );

    // 没有原因字段的变体保持原句：原因只加在 runtime/task 两类上。
    assert_eq!(
        denial_reason_for(&SubagentError::AgentNotFound {
            agent_id: "agent-1".to_owned(),
        }),
        "the subagent was not found"
    );
}

//! goal 两个模型工具的测试入口：`get_goal` 与 `update_goal` 的执行函数、工具定义与拒绝文案。
//!
//! 执行函数直接用业务接口测（`execute_*`）；工具定义按真实的调用形状构造 `ToolExecution`，写法照
//! `agent-coordination/tests/tools.rs`：调用方标识由 `ToolAuthority` 铸造，请求里的会话与调用方一致。

#[path = "support/mod.rs"]
mod support;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use codeagent_plugin_execution_plans::goal::state::GoalStatus;
use codeagent_plugin_execution_plans::goal::tools::{
    GET_GOAL_TOOL, UPDATE_GOAL_TOOL, execute_get_goal, execute_update_goal, get_goal_definition,
    update_goal_definition,
};
use core_contracts::{AgentId, CallContext, RequestId, SessionId, SubjectId, ToolCallId, TraceId};
use serde_json::{Value, json};
use support::{FakeSessionMeta, Harness, sample_goal};
use tool_execution_contracts::{
    ToolAccessPolicy, ToolAuthority, ToolBodyOutput, ToolCall, ToolCallContext, ToolEffect,
    ToolExecution, ToolExecutionFeedback, ToolExecutionMode, ToolInfo, ToolName, ToolPreparedData,
    ToolRegistrationOwner, ToolSchema, ToolSourceId,
};

// ---------------------------------------------------------------------------
// 执行函数（简报的测试）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn get_goal_returns_the_goal_and_the_usage() {
    let harness = Harness::new().with_goal(sample_goal()).await;
    let value = execute_get_goal(&harness.service(), &"s".into())
        .await
        .unwrap();
    assert_eq!(value["goal"]["objective"], "迁移到 Y");
    assert_eq!(value["usage"]["tokensUsed"], 0);
    assert_eq!(value["usage"]["tokenBudget"], 1000);
    assert_eq!(value["usage"]["remainingTokens"], 1000);
}

#[tokio::test]
async fn get_goal_without_a_goal_returns_null() {
    let harness = Harness::new().await;
    let value = execute_get_goal(&harness.service(), &"s".into())
        .await
        .unwrap();
    assert!(value["goal"].is_null());
}

#[tokio::test]
async fn update_goal_complete_marks_the_goal_complete() {
    let harness = Harness::new().with_goal(sample_goal()).await;
    execute_update_goal(&harness.service(), &"s".into(), "complete", None)
        .await
        .unwrap();
    assert_eq!(harness.goal().await.unwrap().status, GoalStatus::Complete);
}

#[tokio::test]
async fn update_goal_paused_requires_a_reason() {
    let harness = Harness::new().with_goal(sample_goal()).await;
    let failure = execute_update_goal(&harness.service(), &"s".into(), "paused", Some("  "))
        .await
        .unwrap_err();
    assert_eq!(failure.code, "pause_reason_required");
    assert_eq!(harness.goal().await.unwrap().status, GoalStatus::Active);
}

#[tokio::test]
async fn update_goal_paused_with_a_reason_pauses_the_goal() {
    let harness = Harness::new().with_goal(sample_goal()).await;
    execute_update_goal(&harness.service(), &"s".into(), "paused", Some("需要凭据"))
        .await
        .unwrap();
    assert_eq!(harness.goal().await.unwrap().status, GoalStatus::Paused);
}

#[tokio::test]
async fn update_goal_rejects_an_unknown_status() {
    let harness = Harness::new().with_goal(sample_goal()).await;
    let failure = execute_update_goal(&harness.service(), &"s".into(), "done", None)
        .await
        .unwrap_err();
    assert_eq!(failure.code, "invalid_status");
}

#[tokio::test]
async fn update_goal_without_a_goal_fails() {
    let harness = Harness::new().await;
    let failure = execute_update_goal(&harness.service(), &"s".into(), "complete", None)
        .await
        .unwrap_err();
    assert_eq!(failure.code, "no_goal");
}

/// 简报里这个测试用的 `meta.overwrite_value(..)` 在元数据替身里不存在。这里用已有的
/// `overwrite_on_next_write`：它模拟的正是“读到目标之后、写入的时候，目标被别人改过”。
#[tokio::test]
async fn a_goal_changed_by_someone_else_is_not_overwritten() {
    let meta = FakeSessionMeta::new();
    let harness = Harness::new()
        .with_goal(sample_goal())
        .with_meta(meta.clone())
        .await;
    let mut other = sample_goal();
    other.revision += 5;
    other.objective = "别人改过的目标".into();
    meta.overwrite_on_next_write(serde_json::to_value(&other).expect("a goal serializes"));
    let failure = execute_update_goal(&harness.service(), &"s".into(), "complete", None)
        .await
        .unwrap_err();
    assert_eq!(failure.code, "goal_changed");
    assert_eq!(harness.goal().await.unwrap().objective, "别人改过的目标");
}

// ---------------------------------------------------------------------------
// 以下是简报的测试没有覆盖、设计里有明确规定的行为。
// ---------------------------------------------------------------------------

#[tokio::test]
async fn update_goal_on_a_goal_that_is_not_active_is_rejected() {
    // 声明完成和请求暂停都只对进行中的目标成立（设计 5.3 节）。
    let mut paused = sample_goal();
    paused.status = GoalStatus::Paused;
    let harness = Harness::new().with_goal(paused).await;
    for (status, reason) in [("complete", None), ("paused", Some("需要凭据"))] {
        let failure = execute_update_goal(&harness.service(), &"s".into(), status, reason)
            .await
            .unwrap_err();
        assert_eq!(failure.code, "not_active", "{status}");
    }
}

#[tokio::test]
async fn a_failed_write_is_reported_as_a_store_failure() {
    let meta = FakeSessionMeta::new();
    let harness = Harness::new()
        .with_goal(sample_goal())
        .with_meta(meta.clone())
        .await;
    meta.refuse_writes();
    let failure = execute_update_goal(&harness.service(), &"s".into(), "complete", None)
        .await
        .unwrap_err();
    assert_eq!(failure.code, "store_failed");
}

#[tokio::test]
async fn a_goal_that_cannot_be_read_is_reported_as_a_store_failure() {
    let meta = FakeSessionMeta::new();
    // 一个解析不成目标的值。
    meta.insert("goal", "thread_goal", json!({"not": "a goal"}));
    let harness = Harness::new().with_meta(meta.clone()).await;
    let failure = execute_update_goal(&harness.service(), &"s".into(), "complete", None)
        .await
        .unwrap_err();
    assert_eq!(failure.code, "store_failed");
}

#[tokio::test]
async fn get_goal_on_an_unreadable_goal_is_a_store_failure() {
    let meta = FakeSessionMeta::new();
    meta.insert("goal", "thread_goal", json!({"not": "a goal"}));
    let harness = Harness::new().with_meta(meta.clone()).await;
    let failure = execute_get_goal(&harness.service(), &"s".into())
        .await
        .unwrap_err();
    assert_eq!(failure.code, "store_failed");
}

#[tokio::test]
async fn update_goal_complete_returns_the_goal_and_a_hint() {
    // 设计 8.4 节：工具的返回内容提示模型，目标已标记为完成、等待评估，结束本轮前向用户说明。
    let harness = Harness::new().with_goal(sample_goal()).await;
    let value = execute_update_goal(&harness.service(), &"s".into(), "complete", None)
        .await
        .unwrap();
    assert_eq!(value["goal"]["status"], "complete");
    assert_eq!(value["usage"]["remainingTokens"], 1000);
    let hint = value["hint"].as_str().expect("a hint for the model");
    assert!(!hint.trim().is_empty());
}

#[tokio::test]
async fn a_paused_goal_request_is_remembered_for_the_pause_validation() {
    // 请求暂停写入成功之后记下理由：Run 结算时续推监听器据此验证这次暂停。
    let harness = Harness::new().with_goal(sample_goal()).await;
    execute_update_goal(&harness.service(), &"s".into(), "paused", Some("需要凭据"))
        .await
        .unwrap();
    assert_eq!(
        harness
            .service()
            .pause_requested_in_run(&"s".into())
            .as_deref(),
        Some("需要凭据")
    );
}

#[tokio::test]
async fn update_goal_returns_the_same_shape_as_get_goal() {
    let harness = Harness::new().with_goal(sample_goal()).await;
    let updated = execute_update_goal(&harness.service(), &"s".into(), "complete", None)
        .await
        .unwrap();
    let read = execute_get_goal(&harness.service(), &"s".into())
        .await
        .unwrap();
    assert_eq!(updated["goal"], read["goal"]);
    assert_eq!(updated["usage"], read["usage"]);
}

#[tokio::test]
async fn the_usage_reports_no_remaining_tokens_once_the_budget_is_used_up() {
    let mut goal = sample_goal();
    goal.tokens_used = 1_200;
    let harness = Harness::new().with_goal(goal).await;
    let value = execute_get_goal(&harness.service(), &"s".into())
        .await
        .unwrap();
    assert_eq!(value["usage"]["tokensUsed"], 1200);
    assert_eq!(value["usage"]["remainingTokens"], 0);
}

#[tokio::test]
async fn the_usage_of_a_goal_without_a_budget_reports_null() {
    let mut goal = sample_goal();
    goal.token_budget = None;
    let harness = Harness::new().with_goal(goal).await;
    let value = execute_get_goal(&harness.service(), &"s".into())
        .await
        .unwrap();
    assert_eq!(value["goal"]["objective"], "迁移到 Y");
    assert!(value["usage"]["tokenBudget"].is_null());
    assert!(value["usage"]["remainingTokens"].is_null());
}

#[tokio::test]
async fn every_failure_carries_its_own_fixed_text() {
    // 六个错误码各有各的固定文案，互不相同（设计：工具不转发上游的错误原文）。
    let texts: Vec<&'static str> = [
        "no_goal",
        "not_active",
        "pause_reason_required",
        "goal_changed",
        "invalid_status",
        "store_failed",
    ]
    .iter()
    .map(|code| codeagent_plugin_execution_plans::goal::tools::failure_text(code))
    .collect();
    let distinct: BTreeSet<&str> = texts.iter().copied().collect();
    assert_eq!(distinct.len(), texts.len(), "each code has its own text");
    assert!(texts.iter().all(|text| !text.trim().is_empty()));
}

// ---------------------------------------------------------------------------
// 工具定义：schema、校验器、效应与执行体
// ---------------------------------------------------------------------------

/// 构造一次已准备的调用：调用方标识由真实授权域铸造，会话是 `s`。
fn execution(name: &str, arguments: Value) -> ToolExecution {
    let authority = ToolAuthority::new();
    let trusted = authority
        .caller(AgentId::from("s"), SessionId::from("s"), Vec::new())
        .expect("minted caller");
    let policy = ToolAccessPolicy::new(
        trusted,
        authority.root_scope(),
        None::<BTreeSet<ToolName>>,
        BTreeSet::new(),
    )
    .expect("access policy in the same authority domain");
    let mut request = CallContext::new(
        RequestId::new("request"),
        TraceId::new("trace"),
        Instant::now() + Duration::from_secs(60),
        SubjectId::from("test"),
    );
    request.session_id = Some(SessionId::from("s"));
    let context =
        ToolCallContext::new(request, policy).expect("request and caller agree on the session");
    let name = ToolName::new(name).expect("constant tool name");
    let call = ToolCall {
        call_id: ToolCallId::new("call-1"),
        name: name.clone(),
        arguments: arguments.clone(),
    };
    let registration = ToolInfo {
        scope: authority.root_scope(),
        schema: ToolSchema {
            name,
            description: "test registration".to_owned(),
            input_schema: json!({"type": "object"}),
        },
        aliases: Vec::new(),
        source: ToolSourceId::new("test").expect("a source identifier"),
        owner: ToolRegistrationOwner::new(),
        generation: 0,
        display_order: 0,
        required_capabilities: Vec::new(),
        effect: ToolEffect::Mutating,
        subject_path: None,
    };
    ToolExecution::new(
        ToolPreparedData::new(
            Arc::new(call),
            Arc::new(arguments),
            context,
            Arc::new(registration),
            ToolExecutionMode::Exclusive,
        ),
        ToolExecutionFeedback::new(|_| Ok(())),
    )
}

/// 工具的输出里交给模型的那一段文本。
fn content(
    definition: &tool_execution_contracts::ToolDefinition,
    output: &ToolBodyOutput,
) -> String {
    match output {
        ToolBodyOutput::Produced(raw) => {
            definition
                .describe_output(raw)
                .expect("the output is described")
                .content
        }
        ToolBodyOutput::Denied { reason, .. } => reason.clone(),
    }
}

fn service_of(
    harness: &Harness,
) -> Arc<codeagent_plugin_execution_plans::goal::service::GoalService> {
    harness.service()
}

#[tokio::test]
async fn get_goal_is_read_only_and_update_goal_is_mutating() {
    let harness = Harness::new().with_goal(sample_goal()).await;
    let get = get_goal_definition(service_of(&harness)).expect("a valid definition");
    let update = update_goal_definition(service_of(&harness)).expect("a valid definition");
    assert_eq!(get.name.as_str(), GET_GOAL_TOOL);
    assert_eq!(update.name.as_str(), UPDATE_GOAL_TOOL);
    assert_eq!(GET_GOAL_TOOL, "get_goal");
    assert_eq!(UPDATE_GOAL_TOOL, "update_goal");
    assert_eq!(get.effect(), ToolEffect::ReadOnly);
    assert_eq!(update.effect(), ToolEffect::Mutating);
}

#[tokio::test]
async fn update_goal_rejects_unknown_fields_and_a_missing_status() {
    let harness = Harness::new().with_goal(sample_goal()).await;
    let update = update_goal_definition(service_of(&harness)).expect("a valid definition");
    assert!(
        update.validate_input(&json!({"reason": "x"})).is_err(),
        "status is required"
    );
    assert!(
        update
            .validate_input(&json!({"status": "complete", "surprise": 1}))
            .is_err(),
        "unknown fields are rejected instead of silently ignored"
    );
    assert!(
        update.validate_input(&json!({"status": "done"})).is_err(),
        "a status outside the enum is rejected"
    );
    assert!(
        update
            .validate_input(&json!({"status": "complete"}))
            .is_ok()
    );
    assert!(
        update
            .validate_input(&json!({"status": "paused", "reason": "需要凭据"}))
            .is_ok()
    );
}

#[tokio::test]
async fn the_update_goal_schema_is_the_one_from_the_design() {
    let harness = Harness::new().with_goal(sample_goal()).await;
    let update = update_goal_definition(service_of(&harness)).expect("a valid definition");
    assert_eq!(
        update.input_schema,
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["status"],
            "properties": {
                "status": {"type": "string", "enum": ["complete", "paused"]},
                "reason": {"type": "string"}
            }
        })
    );
}

#[tokio::test]
async fn the_tool_descriptions_are_in_english() {
    let harness = Harness::new().with_goal(sample_goal()).await;
    let get = get_goal_definition(service_of(&harness)).expect("a valid definition");
    let update = update_goal_definition(service_of(&harness)).expect("a valid definition");
    for description in [&get.description, &update.description] {
        assert!(!description.trim().is_empty());
        assert!(
            description.is_ascii(),
            "tool descriptions are in English: {description}"
        );
    }
}

#[tokio::test]
async fn the_executors_take_the_session_from_the_caller() {
    let harness = Harness::new().with_goal(sample_goal()).await;
    let get = get_goal_definition(service_of(&harness)).expect("a valid definition");
    let output = get
        .execute(execution(GET_GOAL_TOOL, json!({})))
        .await
        .expect("the executor runs");
    let text = content(&get, &output);
    assert!(text.contains("迁移到 Y"), "{text}");
}

#[tokio::test]
async fn the_update_executor_declares_completion() {
    let harness = Harness::new().with_goal(sample_goal()).await;
    let update = update_goal_definition(service_of(&harness)).expect("a valid definition");
    let output = update
        .execute(execution(UPDATE_GOAL_TOOL, json!({"status": "complete"})))
        .await
        .expect("the executor runs");
    assert!(matches!(output, ToolBodyOutput::Produced(_)));
    assert_eq!(harness.goal().await.unwrap().status, GoalStatus::Complete);
}

#[tokio::test]
async fn a_denied_update_is_returned_to_the_model_with_its_code_and_text() {
    // 工具把业务上的拒绝交回模型，而不是让这次调用出错。
    let harness = Harness::new().await;
    let update = update_goal_definition(service_of(&harness)).expect("a valid definition");
    let output = update
        .execute(execution(UPDATE_GOAL_TOOL, json!({"status": "complete"})))
        .await
        .expect("the executor runs");
    let ToolBodyOutput::Denied { reason, code } = &output else {
        panic!("a missing goal is a denial, not an error: {output:?}");
    };
    assert_eq!(code.as_deref(), Some("no_goal"));
    assert_eq!(
        reason, "There is no goal in this session.",
        "the reason is the fixed text of the code"
    );
}

#[tokio::test]
async fn a_get_goal_output_is_described_as_the_goal_text() {
    let harness = Harness::new().with_goal(sample_goal()).await;
    let get = get_goal_definition(service_of(&harness)).expect("a valid definition");
    let output = get
        .execute(execution(GET_GOAL_TOOL, json!({})))
        .await
        .expect("the executor runs");
    let ToolBodyOutput::Produced(raw) = &output else {
        panic!("reading a goal produces a value");
    };
    let result = get.describe_output(raw).expect("the output is described");
    assert!(!result.is_error);
    // 结构化的值原样保留，交给模型的文本是给模型看的一句说明。
    assert_eq!(result.structured.as_ref(), Some(raw.value()));
    assert!(result.content.contains("迁移到 Y"), "{}", result.content);
}

#[tokio::test]
async fn an_update_on_a_goal_changed_by_someone_else_is_denied_with_its_code() {
    let meta = FakeSessionMeta::new();
    let harness = Harness::new()
        .with_goal(sample_goal())
        .with_meta(meta.clone())
        .await;
    let mut other = sample_goal();
    other.revision = 6;
    meta.overwrite_on_next_write(serde_json::to_value(&other).expect("a goal serializes"));
    let update = update_goal_definition(service_of(&harness)).expect("a valid definition");
    let output = update
        .execute(execution(UPDATE_GOAL_TOOL, json!({"status": "complete"})))
        .await
        .expect("the executor runs");
    let ToolBodyOutput::Denied { reason, code } = &output else {
        panic!("a changed goal is a denial: {output:?}");
    };
    assert_eq!(code.as_deref(), Some("goal_changed"));
    assert_eq!(
        reason,
        "The goal changed while it was being updated. Nothing was written; read it again."
    );
}

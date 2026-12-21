//! 工具批次数据与模型结局查询方法的单元测试。

use crate::v2::loop_runtime::{
    model::types::{LlmOutcome, LlmStatus},
    tools::batch::ToolBatch,
};
use agent_runtime_contracts::execution_and_scheduling::ToolResult;
use core_contracts::structured_model::ContentBlock;
use core_contracts::{ErrorCategory, ModelUsage};

/// 构造一个工具调用内容块。
fn tool_use(id: &str) -> ContentBlock {
    ContentBlock::ToolUse {
        id: id.to_owned(),
        name: "lookup".to_owned(),
        input: serde_json::json!({ "id": id }),
        caller: None,
        cache_control: None,
    }
}

/// 构造一个正文内容块。
fn text(value: &str) -> ContentBlock {
    ContentBlock::Text {
        text: value.to_owned(),
        citations: None,
        cache_control: None,
    }
}

/// 一次正常结束、带一个正文和两个工具调用的模型结果。
fn completed_outcome() -> LlmOutcome {
    LlmOutcome::completed(
        vec![text("checking"), tool_use("a"), tool_use("b")],
        ModelUsage::default(),
    )
}

#[test]
fn completed_outcome_exposes_tool_calls_in_model_order() {
    let outcome = completed_outcome();
    assert!(outcome.is_completed());
    assert!(outcome.has_tool_calls());
    assert_eq!(outcome.text(), "checking");
    let batch = outcome.tool_batch();
    let ids: Vec<&str> = batch.calls.iter().map(|call| call.id.as_str()).collect();
    assert_eq!(ids, ["a", "b"]);
}

#[test]
fn failed_outcome_keeps_content_but_yields_no_tool_calls() {
    let outcome = LlmOutcome::failed(vec![tool_use("a")], None, ErrorCategory::Internal);
    assert!(!outcome.is_completed());
    // 内容里确实有工具调用，但模型没有正常结束，不能执行。
    assert!(outcome.has_tool_calls());
    assert!(outcome.tool_batch().calls.is_empty());
}

#[test]
fn cancelled_outcome_yields_no_tool_calls() {
    let outcome = LlmOutcome::cancelled(vec![tool_use("a")], None);
    assert!(matches!(outcome.status, LlmStatus::Cancelled));
    assert!(outcome.tool_batch().calls.is_empty());
}

#[test]
fn batch_results_are_absent_until_every_call_settled() {
    let mut batch = ToolBatch::from_content(&[tool_use("a"), tool_use("b")]);
    assert!(!batch.is_settled());
    assert_eq!(batch.results(), None);

    batch.set_result(1, ToolResult::Skipped);
    // 结果按下标写入，与调用顺序无关；部分结果不会作为完整列表返回。
    assert!(!batch.is_settled());
    assert_eq!(batch.results(), None);

    batch.set_result(0, ToolResult::Cancelled);
    assert!(batch.is_settled());
    let results = batch.results().expect("every call has a result");
    assert_eq!(results, [&ToolResult::Cancelled, &ToolResult::Skipped]);
}

#[test]
fn out_of_range_result_writes_are_ignored() {
    let mut batch = ToolBatch::from_content(&[tool_use("a")]);
    batch.set_result(5, ToolResult::Skipped);
    assert_eq!(batch.results(), None);
}

#[test]
fn duplicate_call_ids_with_conflicting_arguments_are_rejected() {
    let first = ContentBlock::ToolUse {
        id: "a".to_owned(),
        name: "lookup".to_owned(),
        input: serde_json::json!({ "id": "a" }),
        caller: None,
        cache_control: None,
    };
    let second = ContentBlock::ToolUse {
        id: "a".to_owned(),
        name: "lookup".to_owned(),
        input: serde_json::json!({ "id": "different" }),
        caller: None,
        cache_control: None,
    };
    let batch = ToolBatch::from_content(&[first, second]);
    assert!(batch.calls.is_empty());
}

#[test]
fn duplicate_call_ids_with_identical_arguments_are_collapsed() {
    let block = tool_use("a");
    let batch = ToolBatch::from_content(&[block.clone(), block]);
    assert_eq!(batch.calls.len(), 1);
}

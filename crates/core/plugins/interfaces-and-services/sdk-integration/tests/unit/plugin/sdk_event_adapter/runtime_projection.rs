//! 领域事件到 wire 载荷的投影测试：时间是入参（读侧取信封时间戳）。

use super::*;
use agent_runtime_contracts::execution_and_scheduling::{
    RunId, ToolFailureKind, ToolResult, ToolResultData,
};
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use core_contracts::{SessionId, TurnId};
use core_wire::events::message::{Part, ToolState};
use serde_json::json;

fn block(content: ev::LlmBlockContent) -> ev::LlmBlockReceived {
    ev::LlmBlockReceived {
        session_id: SessionId::from("s"),
        run_id: RunId::new("run-1"),
        turn_id: TurnId::from("t"),
        block: ev::LlmBlock {
            message_id: "msg-1".into(),
            part_id: "prt_0".into(),
            started_at_ms: 10,
            ended_at_ms: Some(20),
            content,
        },
    }
}

#[test]
fn blocks_map_to_wire_parts() {
    let updated = part_updated(&block(ev::LlmBlockContent::Text {
        text: "hello".into(),
    }), 1.0)
    .unwrap();
    assert_eq!(updated.session_id, "s");
    let Part::TextPart(text) = updated.part else {
        panic!("expected a text part");
    };
    assert_eq!(text.text, "hello");
    let time = text.time.unwrap();
    assert_eq!(time.start, 10.0);
    assert_eq!(time.end, Some(20.0));

    let reasoning = part_updated(&block(ev::LlmBlockContent::Reasoning {
        text: "think".into(),
        signature: Some("sig".into()),
    }), 1.0)
    .unwrap();
    let Part::ReasoningPart(part) = reasoning.part else {
        panic!("expected a reasoning part");
    };
    assert_eq!(part.metadata.unwrap()["signature"], "sig");

    let tool = part_updated(&block(ev::LlmBlockContent::Tool {
        call_id: "call-1".into(),
        tool: "read".into(),
        input: json!({ "path": "a" }),
    }), 1.0)
    .unwrap();
    let Part::ToolPart(part) = tool.part else {
        panic!("expected a tool part");
    };
    assert_eq!(part.call_id, "call-1");
    assert!(matches!(part.state, ToolState::Running(_)));
}

fn tool_call(result: ToolResult) -> ev::ToolCallCompleted {
    ev::ToolCallCompleted {
        session_id: SessionId::from("s"),
        run_id: RunId::new("run-1"),
        turn_id: TurnId::from("t"),
        call_id: "call-1".into(),
        tool: "read".into(),
        input: json!({ "path": "a" }),
        block: ev::BlockLocation {
            message_id: "msg-1".into(),
            part_id: "prt_0".into(),
            started_at_ms: 10,
        },
        result,
        ended_at_ms: 20,
    }
}

#[test]
fn tool_call_results_update_the_tool_part_unless_skipped() {
    let done = tool_call_part_updated(&tool_call(ToolResult::Completed("ok".into())), 1.0).unwrap();
    let Part::ToolPart(part) = done.part else {
        panic!("expected a tool part");
    };
    assert_eq!(part.call_id, "call-1");
    let state = serde_json::to_value(&part.state).unwrap();
    assert_eq!(state["output"], "ok");

    let failed = tool_call_part_updated(&tool_call(ToolResult::Cancelled), 1.0).unwrap();
    let Part::ToolPart(part) = failed.part else {
        panic!("expected a tool part");
    };
    assert!(
        serde_json::to_string(&part.state)
            .unwrap()
            .contains("cancelled")
    );

    assert!(tool_call_part_updated(&tool_call(ToolResult::Skipped), 1.0).is_none());
    assert!(tool_call_part_updated(&tool_call(ToolResult::OutcomeUnknown), 1.0).is_none());
}

/// `Completed` 只是“调用执行完了”，不代表成功：`is_error` 是工具判定的业务错误，
/// 例如命令以非零退出码结束。这类结果必须以出错状态发布。
#[test]
fn a_completed_result_that_is_a_business_error_is_published_as_an_error() {
    let result = ToolResult::Completed(ToolResultData {
        content: "exit code 7".into(),
        structured: None,
        truncated: false,
        is_error: true,
    });
    let updated = tool_call_part_updated(&tool_call(result), 1.0).unwrap();
    let Part::ToolPart(part) = updated.part else {
        panic!("expected a tool part");
    };
    let state = serde_json::to_value(&part.state).unwrap();
    assert_eq!(state["status"], "error");
    assert_eq!(state["error"], "exit code 7");
    assert!(state.get("output").is_none());
}

/// `Failed` 与 `Rejected` 是结构体变体：错误文本分别取 `detail` 与 `reason`。
#[test]
fn failed_and_rejected_results_publish_their_own_error_text() {
    let failed = tool_call_part_updated(&tool_call(ToolResult::Failed {
        kind: ToolFailureKind::Execution,
        detail: "tool crashed".into(),
    }), 1.0)
    .unwrap();
    let Part::ToolPart(part) = failed.part else {
        panic!("expected a tool part");
    };
    let state = serde_json::to_value(&part.state).unwrap();
    assert_eq!(state["status"], "error");
    assert_eq!(state["error"], "tool crashed");

    let rejected = tool_call_part_updated(&tool_call(ToolResult::Rejected {
        reason: "policy denied".into(),
        code: Some("policy_denied".into()),
    }), 1.0)
    .unwrap();
    let Part::ToolPart(part) = rejected.part else {
        panic!("expected a tool part");
    };
    let state = serde_json::to_value(&part.state).unwrap();
    assert_eq!(state["status"], "error");
    assert_eq!(state["error"], "policy denied");
}

#[test]
fn chunks_carry_the_wire_field_name() {
    let chunk = ev::LlmChunkReceived {
        session_id: SessionId::from("s"),
        run_id: RunId::new("run-1"),
        turn_id: TurnId::from("t"),
        message_id: "msg-1".into(),
        part_id: "prt_0".into(),
        field: ev::LlmChunkField::Thinking,
        chunk: "th".into(),
        display_delta: None,
    };
    let delta = part_delta(&chunk);
    assert_eq!(delta.field, "thinking");
    assert_eq!(delta.delta, "th");
    assert_eq!(delta.part_id, "prt_0");
}

#[test]
fn tool_progress_projection_carries_the_wire_fields() {
    let projected = tool_progress_properties(&ev::ToolCallProgress {
        session_id: SessionId::from("s"),
        message_id: "msg-1".into(),
        call_id: "call-1".into(),
        output: "line\n".into(),
        full_output: "line\n".into(),
        elapsed_time: 3.0,
        line_count: 1,
        byte_count: 5,
    }, 123.0);
    let projected = serde_json::to_value(&projected).unwrap();
    assert_eq!(projected["sessionID"], "s");
    assert_eq!(projected["messageID"], "msg-1");
    assert_eq!(projected["callID"], "call-1");
    assert_eq!(projected["output"], "line\n");
    assert_eq!(projected["fullOutput"], "line\n");
    assert_eq!(projected["elapsedTime"], 3.0);
    assert_eq!(projected["lineCount"], 1.0);
    assert_eq!(projected["byteCount"], 5.0);
    assert_eq!(projected["timestamp"], 123.0);
}

#[test]
fn file_edit_projections_carry_both_perspectives() {
    let edit = |operation| ev::ToolCallFileEdit {
        session_id: SessionId::from("s"),
        call_id: "call-1".into(),
        tool_name: "Write".into(),
        path: "C:/work/a.txt".into(),
        operation,
    };

    let edited = serde_json::to_value(&file_edited_properties(&edit(ev::FileEditOperation::Add)))
        .unwrap();
    assert_eq!(edited["sessionID"], "s");
    assert_eq!(edited["tool"], "Write");
    assert_eq!(edited["file"], "C:/work/a.txt");
    assert_eq!(edited["path"], "C:/work/a.txt");

    let created = serde_json::to_value(&file_watcher_updated_properties(&edit(
        ev::FileEditOperation::Add,
    )))
    .unwrap();
    assert_eq!(created["sessionID"], "s");
    assert_eq!(created["file"], "C:/work/a.txt");
    assert_eq!(created["event"], "add");

    let changed = serde_json::to_value(&file_watcher_updated_properties(&edit(
        ev::FileEditOperation::Change,
    )))
    .unwrap();
    assert_eq!(changed["event"], "change");
}


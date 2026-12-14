//! 领域事件到 wire 结构的转换：对外事件名和载荷与改造前一致。

use super::*;
use agent_runtime_contracts::execution_and_scheduling::{
    AgentIdentity, AgentState, AgentStatus, ErrorPhase, InputOrigin, LoopError, LoopErrorReason,
    LoopOutcome, LoopStatus, RunId, ToolFailureKind, ToolResult, ToolResultData, UsageSummary,
    VisibilityStatus,
};
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use codeagent_plugin_agent_runtime::{QueueConsumed, QueueSnapshot, QueuedInput};
use core_contracts::{SessionId, TurnId};
use core_wire::events::message::{Part, ToolState};
use core_wire::events::session::{
    EventSessionErrorPropertiesResult, EventSessionStateChangedPropertiesState,
};
use serde_json::json;

/// 身份里的会话是 s：对外载荷的 sessionID 取自这里。
fn identity() -> AgentIdentity {
    AgentIdentity {
        session_id: SessionId::from("s"),
        ..Default::default()
    }
}

fn completed(outcome: LoopOutcome, abort_requested: bool) -> ev::AgentCompleted {
    ev::AgentCompleted {
        identity: identity(),
        run_id: RunId::new("run-1"),
        outcome,
        stop_reason: None,
        abort_requested,
        errors: Vec::new(),
        instance_error: None,
        agent_state: AgentState {
            status: VisibilityStatus::Idle,
            loop_status: LoopStatus::Idle,
            agent_status: AgentStatus::Idle,
        },
        // 用量和输入来源不在本用例的关注点内，给中性值。
        usage: UsageSummary::default(),
        input_origin: InputOrigin::User,
    }
}

fn status(status: VisibilityStatus) -> ev::AgentStatusChanged {
    ev::AgentStatusChanged {
        identity: identity(),
        status,
    }
}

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
fn busy_is_reported_as_running_and_idle_also_yields_session_idle() {
    let changed = session_state_changed(&status(VisibilityStatus::Busy));
    assert_eq!(changed.session_id, "s");
    assert!(matches!(
        changed.state,
        EventSessionStateChangedPropertiesState::Running
    ));
    assert!(session_idle(&status(VisibilityStatus::Busy)).is_none());

    let changed = session_state_changed(&status(VisibilityStatus::Idle));
    assert!(matches!(
        changed.state,
        EventSessionStateChangedPropertiesState::Idle
    ));
    let idle = session_idle(&status(VisibilityStatus::Idle)).unwrap();
    assert_eq!(idle.session_id, "s");
    assert!(idle.running_subagents.is_none());
}

#[test]
fn run_outcome_maps_to_the_completion_reason() {
    let reason = |payload: &ev::AgentCompleted| {
        serde_json::to_value(session_completed(payload).reason).unwrap()
    };
    assert_eq!(
        reason(&completed(LoopOutcome::Completed, false)),
        json!("completed")
    );
    assert_eq!(
        reason(&completed(LoopOutcome::Failed, false)),
        json!("failed")
    );
    assert_eq!(
        reason(&completed(LoopOutcome::Interrupted, false)),
        json!("aborted")
    );
    assert_eq!(
        reason(&completed(LoopOutcome::Completed, true)),
        json!("aborted")
    );
}

#[test]
fn errors_are_reported_as_session_error() {
    assert!(session_error(&completed(LoopOutcome::Failed, false)).is_none());

    let mut payload = completed(LoopOutcome::Failed, false);
    payload.errors.push(LoopError {
        turn_id: Some(TurnId::from("t")),
        phase: ErrorPhase::ModelRequest,
        reason: LoopErrorReason::HandlerFailed,
        message: "boom".into(),
        retryable: false,
    });
    let error = session_error(&payload).unwrap();
    assert_eq!(error.session_id.as_deref(), Some("s"));
    let text = serde_json::to_string(&error).unwrap();
    assert!(text.contains("boom"), "{text}");
    assert!(text.contains("t"), "{text}");
    // 与改造前运行时发布的载荷一致：终态错误，不重试。
    assert_eq!(error.result, Some(EventSessionErrorPropertiesResult::Error));
    assert_eq!(error.field_final, Some(true));
    assert_eq!(error.retry, None);
}

#[test]
fn only_abandoned_or_failed_replies_carry_a_failed_message_update() {
    let mut payload = ev::LlmReplyCompleted {
        session_id: SessionId::from("s"),
        run_id: RunId::new("run-1"),
        turn_id: TurnId::from("t"),
        message_id: "msg-1".into(),
        provider_id: "p".into(),
        model_id: "m".into(),
        mode: String::new(),
        created_at_ms: 10,
        outcome: ev::LlmReplyOutcome::Completed,
    };
    assert!(reply_failed_info(&payload, None).is_none());

    payload.outcome = ev::LlmReplyOutcome::Failed {
        error: "stream failed".into(),
    };
    let info = reply_failed_info(&payload, Some("parent")).unwrap();
    assert_eq!(info["id"], "msg-1");
    assert_eq!(info["finish"], "failed");
    assert_eq!(info["error"]["message"], "stream failed");
    assert_eq!(info["time"]["created"], 10);
    assert_eq!(info["mode"], "normal");
    assert_eq!(info["parentID"], "parent");

    payload.outcome = ev::LlmReplyOutcome::Abandoned {
        reason: "replaced".into(),
    };
    let info = reply_failed_info(&payload, None).unwrap();
    assert_eq!(info["error"]["message"], "replaced");
}

#[test]
fn blocks_map_to_wire_parts() {
    let updated = part_updated(&block(ev::LlmBlockContent::Text {
        text: "hello".into(),
    }))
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
    }))
    .unwrap();
    let Part::ReasoningPart(part) = reasoning.part else {
        panic!("expected a reasoning part");
    };
    assert_eq!(part.metadata.unwrap()["signature"], "sig");

    let tool = part_updated(&block(ev::LlmBlockContent::Tool {
        call_id: "call-1".into(),
        tool: "read".into(),
        input: json!({ "path": "a" }),
    }))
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
    let done = tool_call_part_updated(&tool_call(ToolResult::Completed("ok".into()))).unwrap();
    let Part::ToolPart(part) = done.part else {
        panic!("expected a tool part");
    };
    assert_eq!(part.call_id, "call-1");
    let state = serde_json::to_value(&part.state).unwrap();
    assert_eq!(state["output"], "ok");

    let failed = tool_call_part_updated(&tool_call(ToolResult::Cancelled)).unwrap();
    let Part::ToolPart(part) = failed.part else {
        panic!("expected a tool part");
    };
    assert!(
        serde_json::to_string(&part.state)
            .unwrap()
            .contains("cancelled")
    );

    assert!(tool_call_part_updated(&tool_call(ToolResult::Skipped)).is_none());
    assert!(tool_call_part_updated(&tool_call(ToolResult::OutcomeUnknown)).is_none());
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
    let updated = tool_call_part_updated(&tool_call(result)).unwrap();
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
    }))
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
    }))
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
    };
    let delta = part_delta(&chunk);
    assert_eq!(delta.field, "thinking");
    assert_eq!(delta.delta, "th");
    assert_eq!(delta.part_id, "prt_0");
}

#[test]
fn runtime_public_projection_preserves_wire_payloads_and_skips_unrenderable_events() {
    use core_runtime_services::runtime_public_events::RuntimePublicEvent;
    let event = RuntimePublicEvent::Block(block(ev::LlmBlockContent::Text {
        text: "hello".into(),
    }));
    let projected = project_public_event(&event).unwrap().unwrap();
    assert_eq!(projected.event_type, "message.part.updated");
    assert_eq!(projected.session_id.as_deref(), Some("s"));
    assert_eq!(projected.payload["part"]["messageID"], "msg-1");
    assert_eq!(projected.payload["part"]["text"], "hello");

    let event = RuntimePublicEvent::Chunk(ev::LlmChunkReceived {
        session_id: SessionId::from("s"),
        run_id: RunId::new("run-1"),
        turn_id: TurnId::from("t"),
        message_id: "msg-1".into(),
        part_id: "prt_0".into(),
        field: ev::LlmChunkField::Text,
        chunk: "hello".into(),
    });
    let projected = project_public_event(&event).unwrap().unwrap();
    assert_eq!(projected.event_type, "message.part.delta");
    assert_eq!(projected.payload["sessionID"], "s");
    assert_eq!(projected.payload["delta"], "hello");

    let event = RuntimePublicEvent::ToolCompleted(tool_call(ToolResult::Failed {
        kind: ToolFailureKind::Execution,
        detail: "failed".into(),
    }));
    let projected = project_public_event(&event).unwrap().unwrap();
    assert_eq!(projected.payload["part"]["state"]["error"], "failed");
    let skipped = RuntimePublicEvent::ToolCompleted(tool_call(ToolResult::Skipped));
    assert!(project_public_event(&skipped).unwrap().is_none());
}

#[test]
fn runtime_public_projection_emits_tool_progress() {
    use core_runtime_services::runtime_public_events::{RuntimePublicEvent, ToolCallProgress};
    let event = RuntimePublicEvent::ToolProgress(ToolCallProgress {
        session_id: SessionId::from("s"),
        message_id: "msg-1".into(),
        call_id: "call-1".into(),
        output: "line\n".into(),
        full_output: "line\n".into(),
        elapsed_time: 3.0,
        line_count: 1,
        byte_count: 5,
    });
    let projected = project_public_event(&event).unwrap().unwrap();
    assert_eq!(projected.event_type, "session.next.tool.progress");
    assert_eq!(projected.session_id.as_deref(), Some("s"));
    assert_eq!(projected.payload["sessionID"], "s");
    assert_eq!(projected.payload["messageID"], "msg-1");
    assert_eq!(projected.payload["callID"], "call-1");
    assert_eq!(projected.payload["output"], "line\n");
    assert_eq!(projected.payload["fullOutput"], "line\n");
    assert_eq!(projected.payload["elapsedTime"], 3.0);
    assert_eq!(projected.payload["lineCount"], 1.0);
    assert_eq!(projected.payload["byteCount"], 5.0);
    assert!(projected.payload["timestamp"].as_f64().unwrap() > 0.0);
}

#[test]
fn runtime_public_projection_emits_file_edited_and_watcher_updated() {
    use core_runtime_services::runtime_public_events::{
        FileEditOperation, RuntimePublicEvent, ToolCallFileEdit,
    };
    let edit = |operation| ToolCallFileEdit {
        session_id: SessionId::from("s"),
        call_id: "call-1".into(),
        tool_name: "Write".into(),
        path: "C:/work/a.txt".into(),
        operation,
    };

    let edited = project_public_event(&RuntimePublicEvent::FileEdited(edit(
        FileEditOperation::Add,
    )))
    .unwrap()
    .unwrap();
    assert_eq!(edited.event_type, "file.edited");
    assert_eq!(edited.session_id.as_deref(), Some("s"));
    assert_eq!(edited.payload["sessionID"], "s");
    assert_eq!(edited.payload["tool"], "Write");
    assert_eq!(edited.payload["file"], "C:/work/a.txt");
    assert_eq!(edited.payload["path"], "C:/work/a.txt");

    let created = project_public_event(&RuntimePublicEvent::FileWatcherUpdated(edit(
        FileEditOperation::Add,
    )))
    .unwrap()
    .unwrap();
    assert_eq!(created.event_type, "file.watcher.updated");
    assert_eq!(created.payload["sessionID"], "s");
    assert_eq!(created.payload["file"], "C:/work/a.txt");
    assert_eq!(created.payload["event"], "add");

    let changed = project_public_event(&RuntimePublicEvent::FileWatcherUpdated(edit(
        FileEditOperation::Change,
    )))
    .unwrap()
    .unwrap();
    assert_eq!(changed.payload["event"], "change");
}

fn queued_input(sequence: u64, text: &str) -> QueuedInput {
    QueuedInput {
        submission_id: format!("instance-s{sequence}"),
        text: text.to_owned(),
        queued_at_ms: 1_700_000_000_000 + sequence,
    }
}

#[test]
fn queued_snapshot_projects_items_to_wire_fields() {
    let properties = queued_command_snapshot(&QueueSnapshot {
        session_id: "s".into(),
        queue: vec![queued_input(1, "first"), queued_input(2, "second")],
    });

    assert_eq!(properties.session_id, "s");
    assert_eq!(properties.queue.len(), 2);
    assert_eq!(properties.queue[0].command_uuid, "instance-s1");
    assert_eq!(properties.queue[0].text, "first");
    assert_eq!(
        properties.queue[0].input_type, "prompt",
        "the runtime has no command input type"
    );
    assert_eq!(properties.queue[0].queued_at, 1_700_000_000_001.0);
    assert_eq!(properties.queue[1].command_uuid, "instance-s2");
}

#[test]
fn empty_queued_snapshot_projects_an_empty_wire_queue() {
    let properties = queued_command_snapshot(&QueueSnapshot {
        session_id: "s".into(),
        queue: Vec::new(),
    });

    assert_eq!(properties.session_id, "s");
    assert!(properties.queue.is_empty());
}

#[test]
fn queued_consumed_projects_aligned_arrays() {
    let properties = queued_command_consumed(&QueueConsumed {
        session_id: "s".into(),
        items: vec![queued_input(3, "third"), queued_input(7, "seventh")],
    });

    assert_eq!(properties.session_id, "s");
    assert_eq!(properties.command_uuids, ["instance-s3", "instance-s7"]);
    assert_eq!(properties.texts, ["third", "seventh"]);
    assert_eq!(
        properties.queued_ats,
        [1_700_000_000_003.0, 1_700_000_000_007.0]
    );
}

//! 领域信封记录的读侧转换验证：业务载荷翻成 SDK 帧、时间取信封时间戳、
//! 无 wire 形态的记录跳过、损坏载荷跳过。

use crate::plugin::sdk_event_adapter::adapt_public_event;
use crate::plugin::sdk_event_adapter::conversions::runtime;
use agent_runtime_contracts::execution_and_scheduling::{
    AgentIdentity, AgentState, AgentStatus, ErrorPhase, InputOrigin, LoopError, LoopErrorReason,
    LoopOutcome, LoopStatus, RunId, ToolFailureKind, ToolResult, ToolResultData, UsageSummary,
    VisibilityStatus,
};
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use cordis_plugin_sdk::Event as _;
use core_contracts::sse_event::{EnvelopeVisibility, PublicEventEnvelope};
use core_contracts::{SessionId, TurnId};
use sdk_integration_contracts::services::sse_output::SseOutputError;

use super::{
    file_edited_properties, file_watcher_updated_properties, part_delta, part_updated,
    tool_call_part_updated, tool_progress_properties,
};
use core_wire::events::message::{Part, ToolState};
use serde_json::json;
use std::collections::BTreeMap;

fn envelope(
    event_type: &str,
    timestamp: &str,
    payload: impl serde::Serialize,
) -> PublicEventEnvelope {
    let mut envelope = PublicEventEnvelope::new(
        "00000000-0000-7000-8000-000000000001",
        event_type,
        timestamp,
        serde_json::to_value(payload).unwrap(),
    )
    .with_visibility(EnvelopeVisibility::Public)
    .with_session_id("s")
    .with_source("agent-runtime");
    envelope.workspace = Some("w".into());
    envelope
}

fn chunk() -> ev::LlmChunkReceived {
    ev::LlmChunkReceived {
        session_id: SessionId::from("s"),
        run_id: RunId::from("r"),
        turn_id: TurnId::from("t"),
        message_id: "msg-1".into(),
        part_id: "prt_0".into(),
        field: ev::LlmChunkField::Text,
        chunk: "你".into(),
        display_delta: None,
    }
}

fn tool_completed(result: ToolResult) -> ev::ToolCallCompleted {
    ev::ToolCallCompleted {
        session_id: SessionId::from("s"),
        run_id: RunId::from("r"),
        turn_id: TurnId::from("t"),
        call_id: "call-1".into(),
        tool: "bash".into(),
        input: serde_json::json!({}),
        block: ev::BlockLocation {
            message_id: "msg-1".into(),
            part_id: "prt_1".into(),
            started_at_ms: 1,
        },
        result,
        ended_at_ms: 2,
    }
}

#[test]
fn chunk_envelope_translates_to_message_part_delta() {
    let event = envelope(
        ev::LlmChunkReceivedEvent::NAME,
        "2026-12-14T00:00:01.500Z",
        chunk(),
    );
    let adapted = runtime::llm_chunk_received(&event).unwrap().unwrap();
    let (sdk_type, properties) = adapted.into_parts();
    assert_eq!(sdk_type, "message.part.delta");
    assert_eq!(properties["delta"], "你");
    assert_eq!(properties["messageID"], "msg-1");
    assert_eq!(properties["field"], "text");
}

#[test]
fn block_envelope_translates_to_message_part_updated() {
    let payload = ev::LlmBlockReceived {
        session_id: SessionId::from("s"),
        run_id: RunId::from("r"),
        turn_id: TurnId::from("t"),
        block: ev::LlmBlock {
            message_id: "msg-1".into(),
            part_id: "prt_0".into(),
            started_at_ms: 1,
            ended_at_ms: Some(2),
            content: ev::LlmBlockContent::Text {
                text: "你好".into(),
            },
        },
    };
    let event = envelope(
        ev::LlmBlockReceivedEvent::NAME,
        "2026-12-14T00:00:01.500Z",
        payload,
    );
    let adapted = runtime::llm_block_received(&event).unwrap().unwrap();
    let (sdk_type, properties) = adapted.into_parts();
    assert_eq!(sdk_type, "message.part.updated");
    assert_eq!(properties["part"]["text"], "你好");
    // 时间取信封时间戳：同一记录每次回放输出一致。
    assert_eq!(properties["time"], 1797206401500.0);
}

#[test]
fn tool_completion_translates_and_skipped_results_are_hidden() {
    let completed = envelope(
        ev::ToolCallCompletedEvent::NAME,
        "2026-12-14T00:00:01.500Z",
        tool_completed(ToolResult::Completed(ToolResultData {
            content: "done".into(),
            structured: None,
            truncated: false,
            is_error: false,
        })),
    );
    let adapted = runtime::tool_call_completed(&completed).unwrap().unwrap();
    let (sdk_type, properties) = adapted.into_parts();
    assert_eq!(sdk_type, "message.part.updated");
    assert_eq!(properties["part"]["state"]["status"], "completed");

    // 被跳过和结果未知没有 wire 形态：读侧跳过这条记录。
    for result in [ToolResult::Skipped, ToolResult::OutcomeUnknown] {
        let event = envelope(
            ev::ToolCallCompletedEvent::NAME,
            "2026-12-14T00:00:01.500Z",
            tool_completed(result),
        );
        assert!(matches!(
            runtime::tool_call_completed(&event),
            Err(SseOutputError::InvalidEnvelope)
        ));
    }
}

#[test]
fn tool_progress_translates_with_envelope_time() {
    let payload = ev::ToolCallProgress {
        session_id: SessionId::from("s"),
        message_id: "msg-1".into(),
        call_id: "call-1".into(),
        output: "he".into(),
        full_output: "hello".into(),
        elapsed_time: 1.5,
        line_count: 2,
        byte_count: 5,
    };
    let event = envelope(
        ev::ToolCallProgressEvent::NAME,
        "2026-12-14T00:00:02.250Z",
        payload,
    );
    let adapted = runtime::tool_call_progress(&event).unwrap().unwrap();
    let (sdk_type, properties) = adapted.into_parts();
    assert_eq!(sdk_type, "session.next.tool.progress");
    assert_eq!(properties["output"], "he");
    assert_eq!(properties["lineCount"], 2.0);
    assert_eq!(properties["timestamp"], 1797206402250.0);
}

#[test]
fn file_edits_translate_to_both_wire_views() {
    let payload = ev::ToolCallFileEdit {
        session_id: SessionId::from("s"),
        call_id: "call-1".into(),
        tool_name: "edit".into(),
        path: "a.txt".into(),
        operation: ev::FileEditOperation::Change,
    };
    let edited = envelope(
        ev::ToolCallFileEditedEvent::NAME,
        "2026-12-14T00:00:03.000Z",
        payload.clone(),
    );
    let adapted = runtime::tool_file_edited(&edited).unwrap().unwrap();
    let (sdk_type, properties) = adapted.into_parts();
    assert_eq!(sdk_type, "file.edited");
    assert_eq!(properties["file"], "a.txt");

    let watched = envelope(
        ev::ToolCallFileWatcherUpdatedEvent::NAME,
        "2026-12-14T00:00:03.000Z",
        payload,
    );
    let adapted = runtime::tool_file_watcher_updated(&watched)
        .unwrap()
        .unwrap();
    let (sdk_type, properties) = adapted.into_parts();
    assert_eq!(sdk_type, "file.watcher.updated");
    assert_eq!(properties["event"], "change");
}

#[test]
fn corrupt_payloads_are_skipped() {
    let mut event = envelope(
        ev::LlmChunkReceivedEvent::NAME,
        "2026-12-14T00:00:01.500Z",
        chunk(),
    );
    event.properties = serde_json::json!("not-an-object");
    assert!(matches!(
        runtime::llm_chunk_received(&event),
        Err(SseOutputError::InvalidEnvelope)
    ));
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
fn blocks_map_to_wire_parts() {
    let updated = part_updated(
        &block(ev::LlmBlockContent::Text {
            text: "hello".into(),
        }),
        1.0,
    )
    .unwrap();
    assert_eq!(updated.session_id, "s");
    let Part::TextPart(text) = updated.part else {
        panic!("expected a text part");
    };
    assert_eq!(text.text, "hello");
    let time = text.time.unwrap();
    assert_eq!(time.start, 10.0);
    assert_eq!(time.end, Some(20.0));

    let reasoning = part_updated(
        &block(ev::LlmBlockContent::Reasoning {
            text: "think".into(),
            signature: Some("sig".into()),
        }),
        1.0,
    )
    .unwrap();
    let Part::ReasoningPart(part) = reasoning.part else {
        panic!("expected a reasoning part");
    };
    assert_eq!(part.metadata.unwrap()["signature"], "sig");

    let tool = part_updated(
        &block(ev::LlmBlockContent::Tool {
            call_id: "call-1".into(),
            tool: "read".into(),
            input: json!({ "path": "a" }),
        }),
        1.0,
    )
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
    let failed = tool_call_part_updated(
        &tool_call(ToolResult::Failed {
            kind: ToolFailureKind::Execution,
            detail: "tool crashed".into(),
        }),
        1.0,
    )
    .unwrap();
    let Part::ToolPart(part) = failed.part else {
        panic!("expected a tool part");
    };
    let state = serde_json::to_value(&part.state).unwrap();
    assert_eq!(state["status"], "error");
    assert_eq!(state["error"], "tool crashed");

    let rejected = tool_call_part_updated(
        &tool_call(ToolResult::Rejected {
            reason: "policy denied".into(),
            code: Some("policy_denied".into()),
        }),
        1.0,
    )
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
    let projected = tool_progress_properties(
        &ev::ToolCallProgress {
            session_id: SessionId::from("s"),
            message_id: "msg-1".into(),
            call_id: "call-1".into(),
            output: "line\n".into(),
            full_output: "line\n".into(),
            elapsed_time: 3.0,
            line_count: 1,
            byte_count: 5,
        },
        123.0,
    );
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
fn adapt_public_event_renames_domain_events_for_the_extension_path() {
    let event = envelope(
        ev::LlmChunkReceivedEvent::NAME,
        "2026-12-14T00:00:06.000Z",
        chunk(),
    );
    let (event_type, properties) = adapt_public_event(&event).expect("domain event adapts");
    assert_eq!(event_type, "message.part.delta");
    assert_eq!(properties["delta"], "你");
}

#[test]
fn adapt_public_event_leaves_wire_events_untouched() {
    let mut event = envelope(
        "message.created",
        "2026-12-14T00:00:07.000Z",
        serde_json::json!({"sessionID": "s", "info": {"id": "s"}}),
    );
    event.source = None;
    assert!(adapt_public_event(&event).is_none());
}

#[test]
fn adapt_public_event_ignores_internal_records() {
    let mut event = envelope(
        ev::LlmChunkReceivedEvent::NAME,
        "2026-12-14T00:00:08.000Z",
        chunk(),
    );
    event.visibility = EnvelopeVisibility::Internal;
    assert!(adapt_public_event(&event).is_none());
}

// ---------- 迁移自 agent-runtime 旧闭包投影的第二批领域事件 ----------
// 状态、结算、回复认定与排队区事件：领域名键承接信封路径的新记录，翻译逻辑与旧闭包
// 投影一致；wire 名键承接旧闭包时代的记录，载荷已是整形后的形状，交回直通。

fn identity() -> AgentIdentity {
    AgentIdentity {
        session_id: SessionId::from("s"),
        ..Default::default()
    }
}

fn status_payload(status: VisibilityStatus) -> ev::AgentStatusChanged {
    ev::AgentStatusChanged {
        identity: identity(),
        status,
    }
}

fn completed_payload(outcome: LoopOutcome, abort_requested: bool) -> ev::AgentCompleted {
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
        usage: UsageSummary::default(),
        input_origin: InputOrigin::User,
    }
}

fn reply_started_payload() -> ev::LlmReplyStarted {
    ev::LlmReplyStarted {
        session_id: SessionId::from("s"),
        run_id: RunId::new("run-1"),
        turn_id: TurnId::from("t"),
        message_id: "msg-1".into(),
        provider_id: "p".into(),
        model_id: "m".into(),
        mode: String::new(),
    }
}

fn reply_completed_payload(outcome: ev::LlmReplyOutcome) -> ev::LlmReplyCompleted {
    ev::LlmReplyCompleted {
        session_id: SessionId::from("s"),
        run_id: RunId::new("run-1"),
        turn_id: TurnId::from("t"),
        message_id: "msg-1".into(),
        provider_id: "p".into(),
        model_id: "m".into(),
        mode: String::new(),
        created_at_ms: 10,
        outcome,
    }
}

#[test]
fn status_changed_envelope_translates_to_session_state_changed() {
    let busy = envelope(
        ev::AgentStatusChangedEvent::NAME,
        "2026-12-17T00:00:01.000Z",
        status_payload(VisibilityStatus::Busy),
    );
    let adapted = runtime::status_changed(&busy).unwrap().unwrap();
    let (sdk_type, properties) = adapted.into_parts();
    assert_eq!(sdk_type, "session.state_changed");
    assert_eq!(properties, json!({"sessionID": "s", "state": "running"}));

    let idle = envelope(
        ev::AgentStatusChangedEvent::NAME,
        "2026-12-17T00:00:01.000Z",
        status_payload(VisibilityStatus::RequiresAction),
    );
    let adapted = runtime::status_changed(&idle).unwrap().unwrap();
    let (_, properties) = adapted.into_parts();
    assert_eq!(properties, json!({"sessionID": "s", "state": "requires_action"}));
}

#[test]
fn agent_idle_envelope_translates_to_session_idle() {
    let event = envelope(
        "agent-runtime/agent.idle",
        "2026-12-17T00:00:01.000Z",
        status_payload(VisibilityStatus::Idle),
    );
    let adapted = runtime::agent_idle(&event).unwrap().unwrap();
    let (sdk_type, properties) = adapted.into_parts();
    assert_eq!(sdk_type, "session.idle");
    assert_eq!(properties, json!({"sessionID": "s"}));
}

#[test]
fn agent_completed_envelope_translates_to_session_completed() {
    for (outcome, abort, reason) in [
        (LoopOutcome::Completed, false, "completed"),
        (LoopOutcome::Failed, false, "failed"),
        (LoopOutcome::Interrupted, false, "aborted"),
        (LoopOutcome::Completed, true, "aborted"),
    ] {
        let event = envelope(
            ev::AgentCompletedEvent::NAME,
            "2026-12-17T00:00:01.000Z",
            completed_payload(outcome, abort),
        );
        let adapted = runtime::session_completed(&event).unwrap().unwrap();
        let (sdk_type, properties) = adapted.into_parts();
        assert_eq!(sdk_type, "session.completed");
        assert_eq!(properties["sessionID"], "s");
        assert_eq!(properties["promptID"], "run-1");
        assert_eq!(properties["reason"], reason);
        assert!(properties.get("error").is_none());
    }
}

#[test]
fn model_timeout_and_eof_are_connection_errors_only_for_the_last_failed_request() {
    let mut failed = completed_payload(LoopOutcome::Failed, false);
    let timeout = LoopError {
        turn_id: Some(TurnId::from("t")),
        phase: ErrorPhase::ModelRequest,
        reason: LoopErrorReason::Transient,
        message: "timeout".into(),
        retryable: true,
    };
    failed.errors.push(timeout.clone());
    let project = |payload| {
        let event = envelope(
            "agent-runtime/agent.failed",
            "2026-12-17T00:00:01.000Z",
            payload,
        );
        let (kind, props) = adapt_public_event(&event).unwrap();
        assert_eq!(kind, "session.error");
        props
    };
    assert_eq!(
        project(failed.clone()),
        json!({
            "sessionID": "s",
            "error": {
                "name": "ConnectionError",
                "error_code": "ConnectionError_001",
                "data": {"code": "api_timeout", "message": "Request timed out"}
            },
            "result": "error", "final": true, "retry": false
        })
    );
    let eof = LoopError {
        reason: LoopErrorReason::HandlerFailed,
        message: "unexpected_eof".into(),
        retryable: false,
        ..timeout.clone()
    };
    let mut disconnected = failed.clone();
    disconnected.errors.push(eof.clone());
    let props = project(disconnected.clone());
    assert_eq!(props["error"]["name"], "ConnectionError");
    assert_eq!(props["error"]["data"]["code"], "unexpected_eof");
    assert_eq!(
        props["error"]["data"]["message"],
        "Connection closed before the model finished responding"
    );
    assert_eq!(props["final"], true);
    assert_eq!(props["retry"], false);
    disconnected.abort_requested = true;
    assert_eq!(project(disconnected)["error"]["name"], "MessageAbortedError");
    for other in [
        LoopError {
            phase: ErrorPhase::ToolExecution,
            ..eof.clone()
        },
        LoopError {
            message: "missing_sse_terminal".into(),
            ..eof
        },
        LoopError {
            message: "rate_limited".into(),
            ..timeout.clone()
        },
        LoopError {
            reason: LoopErrorReason::HandlerFailed,
            ..timeout.clone()
        },
        LoopError {
            phase: ErrorPhase::ToolExecution,
            ..timeout.clone()
        },
    ] {
        let mut later = failed.clone();
        later.errors.push(other);
        assert_eq!(project(later)["error"]["name"], "UnknownError");
    }
    failed.abort_requested = true;
    assert_eq!(project(failed)["error"]["name"], "MessageAbortedError");
    let mut recovered = completed_payload(LoopOutcome::Completed, false);
    recovered.errors.push(timeout);
    let event = envelope(
        "agent-runtime/agent.failed",
        "2026-12-17T00:00:01.000Z",
        recovered,
    );
    assert!(matches!(
        runtime::session_error(&event),
        Err(SseOutputError::InvalidEnvelope)
    ));
}

#[test]
fn agent_failed_envelope_translates_to_session_error() {
    // 请求过中止按用户取消报告。
    let aborted = envelope(
        "agent-runtime/agent.failed",
        "2026-12-17T00:00:01.000Z",
        completed_payload(LoopOutcome::Interrupted, true),
    );
    let adapted = runtime::session_error(&aborted).unwrap().unwrap();
    let (sdk_type, properties) = adapted.into_parts();
    assert_eq!(sdk_type, "session.error");
    assert_eq!(
        properties,
        json!({
            "sessionID": "s",
            "error": {
                "name": "MessageAbortedError",
                "error_code": "MessageAbortedError_001",
                "data": {"message": "Request was aborted."},
            },
            "result": "aborted",
        })
    );

    // 失败取最后一条运行错误。
    let mut failed = completed_payload(LoopOutcome::Failed, false);
    failed.errors.push(LoopError {
        turn_id: Some(TurnId::from("t")),
        phase: ErrorPhase::ModelRequest,
        reason: LoopErrorReason::HandlerFailed,
        message: "boom".into(),
        retryable: false,
    });
    let event = envelope(
        "agent-runtime/agent.failed",
        "2026-12-17T00:00:01.000Z",
        failed,
    );
    let adapted = runtime::session_error(&event).unwrap().unwrap();
    let (sdk_type, properties) = adapted.into_parts();
    // 模型重试与运行时终态共用 SDK 名称，注册表仍须把新旧终态都交给运行时。
    for name in ["agent-runtime/agent.failed", "session.error"] {
        let mut record = event.clone();
        record.r#type = name.into();
        let (kind, data) = adapt_public_event(&record).unwrap();
        assert_eq!(kind, sdk_type);
        assert_eq!(data, properties);
    }
    assert_eq!(sdk_type, "session.error");
    assert_eq!(
        properties,
        json!({
            "sessionID": "s",
            "error": {
                "name": "UnknownError",
                "error_code": "ModelRequest:HandlerFailed",
                "data": {"message": "boom", "ref": "t"},
            },
            "result": "error",
            "final": true,
        })
    );

    // 成功结束与没有错误记录的失败没有 wire 形态：读侧跳过这条记录。
    let completed = envelope(
        "agent-runtime/agent.failed",
        "2026-12-17T00:00:01.000Z",
        completed_payload(LoopOutcome::Completed, false),
    );
    assert!(matches!(
        runtime::session_error(&completed),
        Err(SseOutputError::InvalidEnvelope)
    ));
    let no_errors = envelope(
        "agent-runtime/agent.failed",
        "2026-12-17T00:00:01.000Z",
        completed_payload(LoopOutcome::Failed, false),
    );
    assert!(matches!(
        runtime::session_error(&no_errors),
        Err(SseOutputError::InvalidEnvelope)
    ));
}

#[test]
fn reply_started_envelope_translates_to_message_created() {
    let mut event = envelope(
        ev::LlmReplyStartedEvent::NAME,
        "2026-12-17T00:00:02.000Z",
        reply_started_payload(),
    );
    event.source = Some("agent-runtime".into());
    event.meta.tags = Some(BTreeMap::from([(
        "reply_parent".to_owned(),
        "parent-1".to_owned(),
    )]));
    let adapted = runtime::reply_started(&event).unwrap().unwrap();
    let (sdk_type, properties) = adapted.into_parts();
    assert_eq!(sdk_type, "message.created");
    assert_eq!(
        properties,
        json!({
            "sessionID": "s",
            "info": {
                "id": "msg-1",
                "sessionID": "s",
                "role": "assistant",
                "time": {"created": 1797465602000.0},
                "parentID": "parent-1",
                "providerID": "p",
                "modelID": "m",
                "mode": "normal",
            },
        })
    );

    // 没有父消息标签时 parentID 为 null；mode 非空时按载荷输出。
    let mut event = envelope(
        ev::LlmReplyStartedEvent::NAME,
        "2026-12-17T00:00:02.000Z",
        ev::LlmReplyStarted {
            mode: "plan".into(),
            ..reply_started_payload()
        },
    );
    event.source = Some("agent-runtime".into());
    let adapted = runtime::reply_started(&event).unwrap().unwrap();
    let (_, properties) = adapted.into_parts();
    assert_eq!(properties["info"]["parentID"], serde_json::Value::Null);
    assert_eq!(properties["info"]["mode"], "plan");
}

#[test]
fn reply_completed_envelope_translates_to_message_updated() {
    let mut failed = reply_completed_payload(ev::LlmReplyOutcome::Failed {
        error: "stream failed".into(),
    });
    let mut event = envelope(
        ev::LlmReplyCompletedEvent::NAME,
        "2026-12-17T00:00:03.000Z",
        failed.clone(),
    );
    event.source = Some("agent-runtime".into());
    event.meta.tags = Some(BTreeMap::from([(
        "reply_parent".to_owned(),
        "parent-1".to_owned(),
    )]));
    let adapted = runtime::reply_completed(&event).unwrap().unwrap();
    let (sdk_type, properties) = adapted.into_parts();
    assert_eq!(sdk_type, "message.updated");
    assert_eq!(
        properties,
        json!({
            "sessionID": "s",
            "info": {
                "id": "msg-1",
                "sessionID": "s",
                "role": "assistant",
                "time": {"created": 10, "completed": 1797465603000.0},
                "parentID": "parent-1",
                "providerID": "p",
                "modelID": "m",
                "mode": "normal",
                "finish": "failed",
                "error": {"message": "stream failed"},
            },
        })
    );

    // 运行中止后的回复收尾使用稳定的中止错误，不泄露内部流取消文案。
    let aborted = reply_completed_payload(ev::LlmReplyOutcome::Failed {
        error: "model stream cancelled before publication completed".into(),
    });
    let mut event = envelope(
        ev::LlmReplyCompletedEvent::NAME,
        "2026-12-17T00:00:03.000Z",
        aborted,
    );
    event.source = Some("agent-runtime".into());
    event.meta.tags = Some(BTreeMap::from([
        ("reply_parent".to_owned(), "parent-1".to_owned()),
        ("reply_aborted".to_owned(), "true".to_owned()),
    ]));
    let adapted = runtime::reply_completed(&event).unwrap().unwrap();
    let (sdk_type, properties) = adapted.into_parts();
    assert_eq!(sdk_type, "message.updated");
    assert_eq!(properties["info"]["finish"], "failed");
    assert_eq!(properties["info"]["parentID"], "parent-1");
    assert_eq!(
        properties["info"]["error"],
        json!({
            "message": "Request was aborted.",
            "code": "MessageAbortedError_001",
        })
    );

    // 被放弃的尝试以记录的原因收尾。
    failed.outcome = ev::LlmReplyOutcome::Abandoned {
        reason: "replaced".into(),
    };
    let mut event = envelope(
        ev::LlmReplyCompletedEvent::NAME,
        "2026-12-17T00:00:03.000Z",
        failed,
    );
    event.source = Some("agent-runtime".into());
    let adapted = runtime::reply_completed(&event).unwrap().unwrap();
    let (_, properties) = adapted.into_parts();
    assert_eq!(properties["info"]["error"]["message"], "replaced");
    assert_eq!(properties["info"]["parentID"], serde_json::Value::Null);

    // 成功结束的回复没有这条通知：读侧跳过记录。
    let completed = envelope(
        ev::LlmReplyCompletedEvent::NAME,
        "2026-12-17T00:00:03.000Z",
        reply_completed_payload(ev::LlmReplyOutcome::Completed),
    );
    assert!(matches!(
        runtime::reply_completed(&completed),
        Err(SseOutputError::InvalidEnvelope)
    ));
}

#[test]
fn queue_snapshot_envelope_translates_to_queued_command_snapshot() {
    let event = envelope(
        "agent-runtime/queue.snapshot",
        "2026-12-17T00:00:01.000Z",
        json!({
            "session_id": "s",
            "queue": [
                {"submission_id": "cmd-1", "text": "first", "queued_at_ms": 100},
                {"submission_id": "cmd-2", "text": "second", "queued_at_ms": 200},
            ],
        }),
    );
    let adapted = runtime::queue_snapshot(&event).unwrap().unwrap();
    let (sdk_type, properties) = adapted.into_parts();
    assert_eq!(sdk_type, "session.queued_command_snapshot");
    assert_eq!(
        properties,
        json!({
            "sessionID": "s",
            "queue": [
                {"commandUuid": "cmd-1", "text": "first", "inputType": "prompt", "queuedAt": 100.0},
                {"commandUuid": "cmd-2", "text": "second", "inputType": "prompt", "queuedAt": 200.0},
            ],
        })
    );
}

#[test]
fn queue_consumed_envelope_translates_to_queued_command_consumed() {
    let event = envelope(
        "agent-runtime/queue.consumed",
        "2026-12-17T00:00:01.000Z",
        json!({
            "session_id": "s",
            "items": [
                {"submission_id": "cmd-3", "text": "third", "queued_at_ms": 300},
                {"submission_id": "cmd-7", "text": "seventh", "queued_at_ms": 700},
            ],
        }),
    );
    let adapted = runtime::queue_consumed(&event).unwrap().unwrap();
    let (sdk_type, properties) = adapted.into_parts();
    assert_eq!(sdk_type, "session.queued_command_consumed");
    assert_eq!(
        properties,
        json!({
            "sessionID": "s",
            "commandUuids": ["cmd-3", "cmd-7"],
            "texts": ["third", "seventh"],
            "queuedAts": [300.0, 700.0],
        })
    );
}

/// 旧闭包时代的 wire 名记录载荷已是整形后的形状：翻译函数交回直通，输出不变。
#[test]
fn legacy_wire_records_are_left_untouched() {
    let legacy = [
        (
            "session.state_changed",
            json!({"sessionID": "s", "state": "idle"}),
            "status_changed",
        ),
        ("session.idle", json!({"sessionID": "s"}), "agent_idle"),
        (
            "session.completed",
            json!({"sessionID": "s", "promptID": "run-1", "reason": "completed"}),
            "session_completed",
        ),
        (
            "session.error",
            json!({"sessionID": "s", "result": "error"}),
            "session_error",
        ),
        (
            "message.created",
            json!({"sessionID": "s", "info": {"id": "msg-1", "role": "assistant"}}),
            "reply_started",
        ),
        (
            "message.updated",
            json!({"sessionID": "s", "info": {"id": "msg-1", "role": "assistant"}}),
            "reply_completed",
        ),
        (
            "session.queued_command_snapshot",
            json!({"sessionID": "s", "queue": []}),
            "queue_snapshot",
        ),
        (
            "session.queued_command_consumed",
            json!({"sessionID": "s", "commandUuids": [], "texts": [], "queuedAts": []}),
            "queue_consumed",
        ),
    ];
    for (kind, payload, converter) in legacy {
        let mut event = envelope(kind, "2026-12-17T00:00:01.000Z", payload);
        // 旧闭包时代的记录不带信封来源。
        event.source = None;
        let adapted = match converter {
            "status_changed" => runtime::status_changed(&event),
            "agent_idle" => runtime::agent_idle(&event),
            "session_completed" => runtime::session_completed(&event),
            "session_error" => runtime::session_error(&event),
            "reply_started" => runtime::reply_started(&event),
            "reply_completed" => runtime::reply_completed(&event),
            "queue_snapshot" => runtime::queue_snapshot(&event),
            _ => runtime::queue_consumed(&event),
        };
        assert!(adapted.unwrap().is_none(), "{kind} stays untouched");
    }
}

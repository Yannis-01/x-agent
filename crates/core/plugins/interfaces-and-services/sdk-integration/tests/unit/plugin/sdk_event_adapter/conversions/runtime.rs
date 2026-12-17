//! 领域信封记录的读侧转换验证：业务载荷翻成 SDK 帧、时间取信封时间戳、
//! 无 wire 形态的记录跳过、损坏载荷跳过。

use crate::plugin::sdk_event_adapter::conversions::runtime;
use crate::plugin::sdk_event_adapter::adapt_public_event;
use agent_runtime_contracts::execution_and_scheduling::{RunId, ToolResult, ToolResultData};
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use cordis_plugin_sdk::Event as _;
use core_contracts::sse_event::{EnvelopeVisibility, PublicEventEnvelope};
use core_contracts::{SessionId, TurnId};
use sdk_integration_contracts::services::sse_output::SseOutputError;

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
    .with_session_id("s");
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
    assert_eq!(adapted.sdk_type, "message.part.delta");
    assert_eq!(adapted.properties["delta"], "你");
    assert_eq!(adapted.properties["messageID"], "msg-1");
    assert_eq!(adapted.properties["field"], "text");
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
    assert_eq!(adapted.sdk_type, "message.part.updated");
    assert_eq!(adapted.properties["part"]["text"], "你好");
    // 时间取信封时间戳：同一记录每次回放输出一致。
    assert_eq!(adapted.properties["time"], 1797206401500.0);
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
    assert_eq!(adapted.sdk_type, "message.part.updated");
    assert_eq!(adapted.properties["part"]["state"]["status"], "completed");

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
    assert_eq!(adapted.sdk_type, "session.next.tool.progress");
    assert_eq!(adapted.properties["output"], "he");
    assert_eq!(adapted.properties["lineCount"], 2.0);
    assert_eq!(adapted.properties["timestamp"], 1797206402250.0);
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
    assert_eq!(adapted.sdk_type, "file.edited");
    assert_eq!(adapted.properties["file"], "a.txt");

    let watched = envelope(
        ev::ToolCallFileWatcherUpdatedEvent::NAME,
        "2026-12-14T00:00:03.000Z",
        payload,
    );
    let adapted = runtime::tool_file_watcher_updated(&watched).unwrap().unwrap();
    assert_eq!(adapted.sdk_type, "file.watcher.updated");
    assert_eq!(adapted.properties["event"], "change");
}

#[test]
fn live_stream_events_translate_with_envelope_occurred_at() {
    let token = envelope(
        ev::LiveTokenEvent::NAME,
        "2026-12-14T00:00:04.000Z",
        ev::LiveToken {
            turn_id: TurnId::from("t"),
            attempt_id: "att-1".into(),
            text: "hi".into(),
            stream_sequence: 3,
            turn_state_version: 7,
            token_index: 2,
        },
    );
    let adapted = runtime::live_token(&token).unwrap().unwrap();
    assert_eq!(adapted.sdk_type, "message.part.delta");
    assert_eq!(adapted.properties["text"], "hi");
    assert_eq!(adapted.properties["streamSequence"], 3);
    assert_eq!(adapted.properties["occurredAt"], "2026-12-14T00:00:04.000Z");

    let phase = envelope(
        ev::LiveToolPhaseEvent::NAME,
        "2026-12-14T00:00:05.000Z",
        ev::LiveToolPhase {
            turn_id: TurnId::from("t"),
            attempt_id: "att-1".into(),
            operation: "bash".into(),
            phase: "started".into(),
            stream_sequence: 4,
            turn_state_version: 7,
        },
    );
    let adapted = runtime::live_tool_phase(&phase).unwrap().unwrap();
    assert_eq!(adapted.sdk_type, "message.part.updated");
    assert_eq!(adapted.properties["operation"], "bash");
    assert_eq!(adapted.properties["phase"], "started");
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

#[test]
fn adapt_public_event_renames_domain_events_for_the_extension_path() {
    let event = envelope(
        ev::LiveTokenEvent::NAME,
        "2026-12-14T00:00:06.000Z",
        ev::LiveToken {
            turn_id: TurnId::from("t"),
            attempt_id: "att-1".into(),
            text: "hi".into(),
            stream_sequence: 5,
            turn_state_version: 7,
            token_index: 3,
        },
    );
    let (event_type, properties) = adapt_public_event(&event).expect("domain event adapts");
    assert_eq!(event_type, "message.part.delta");
    assert_eq!(properties["text"], "hi");
}

#[test]
fn adapt_public_event_leaves_wire_events_untouched() {
    let event = envelope(
        "message.created",
        "2026-12-14T00:00:07.000Z",
        serde_json::json!({"sessionID": "s", "info": {"id": "s"}}),
    );
    assert!(adapt_public_event(&event).is_none());
}

#[test]
fn adapt_public_event_ignores_internal_records() {
    let mut event = envelope(
        ev::LiveTokenEvent::NAME,
        "2026-12-14T00:00:08.000Z",
        ev::LiveToken {
            turn_id: TurnId::from("t"),
            attempt_id: "att-1".into(),
            text: "hi".into(),
            stream_sequence: 6,
            turn_state_version: 7,
            token_index: 4,
        },
    );
    event.visibility = EnvelopeVisibility::Internal;
    assert!(adapt_public_event(&event).is_none());
}

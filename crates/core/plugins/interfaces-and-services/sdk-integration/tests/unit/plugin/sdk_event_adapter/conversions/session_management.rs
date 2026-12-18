//! `session-management` 读侧翻译的单元测试；由 `src/plugin/sdk_event_adapter/conversions/session_management.rs` 挂入。

use super::*;
use core_contracts::sse_event::EnvelopeVisibility;
use serde_json::json;
use std::collections::BTreeMap;

/// 信封路径的会话级记录：发射出口固定写入来源，载荷是完整业务属性。
fn envelope_record(event_type: &str, properties: serde_json::Value) -> PublicEventEnvelope {
    let mut event = PublicEventEnvelope::new(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e41",
        event_type,
        "2026-12-17T00:00:00.000Z",
        properties,
    )
    .with_visibility(EnvelopeVisibility::Public)
    .with_source(SOURCE);
    event.session_id = Some("session-7".into());
    event.workspace = Some("/w".into());
    event
}

/// 旧闭包路径写入的记录：账本读侧合成信封，不带来源，载荷已是整形后的形状。
fn legacy_record(event_type: &str, properties: serde_json::Value) -> PublicEventEnvelope {
    let mut event = PublicEventEnvelope::new(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e42",
        event_type,
        "2026-12-17T00:00:00.000Z",
        properties,
    )
    .with_visibility(EnvelopeVisibility::Public);
    event.session_id = Some("session-7".into());
    event.workspace = Some("/w".into());
    event
}

/// 带会话事实标签的信封：目录、创建时刻与父子关系由发布方在构造信封前取好。
fn facts_tags() -> BTreeMap<String, String> {
    BTreeMap::from([
        (
            session_facts_tags::DIRECTORY.to_owned(),
            "D:/work/project".to_owned(),
        ),
        (
            session_facts_tags::CREATED_AT.to_owned(),
            "1765000000000".to_owned(),
        ),
        (
            session_facts_tags::PARENT_SESSION_ID.to_owned(),
            "parent-1".to_owned(),
        ),
        (
            session_facts_tags::PARENT_TYPE.to_owned(),
            "parent".to_owned(),
        ),
    ])
}

#[test]
fn envelope_path_reverted_translates_to_the_wire_properties() {
    let event = envelope_record(
        "session-management/session/reverted",
        json!({
            "message_id": "m2",
            "part_id": "cp1",
            "snapshot": { "mode": "conversation" },
        }),
    );
    let (sdk_type, properties) = session_reverted(&event)
        .unwrap()
        .expect("envelope-path properties are converted")
        .into_parts();
    assert_eq!(sdk_type, "session.reverted");
    assert_eq!(
        properties,
        json!({
            "sessionID": "session-7",
            "messageID": "m2",
            "partID": "cp1",
            "snapshot": { "mode": "conversation" },
        })
    );
    // 严格解码：与旧闭包投影的载荷是同一个 core-wire 契约类型。
    serde_json::from_value::<core_wire::events::session::EventSessionRevertedProperties>(properties)
        .expect("reverted properties decode as the SDK contract");
}

#[test]
fn legacy_reverted_records_pass_through_unchanged() {
    let event = legacy_record(
        "session.reverted",
        json!({"sessionID": "session-7", "messageID": "m2"}),
    );
    assert!(session_reverted(&event).unwrap().is_none());
}

#[test]
fn envelope_path_file_history_translates_to_the_wire_properties() {
    let event = envelope_record("session-management/file-history/updated", json!({}));
    let (sdk_type, properties) = file_history_updated(&event)
        .unwrap()
        .expect("envelope-path properties are converted")
        .into_parts();
    assert_eq!(sdk_type, "file_history.updated");
    // `file_history` 为 `None` 时按序列化省略，与旧闭包投影的载荷一致。
    assert_eq!(properties, json!({"sessionID": "session-7"}));
}

#[test]
fn envelope_path_meta_update_builds_the_full_session_info() {
    let mut event = envelope_record(
        "session-management/session/updated",
        json!({
            "transcript_revision": 8,
            "metadata_projection_revision": 2,
            "projection_version": 1,
            "changed_entries": [
                {
                    "plugin_name": "session-meta-title",
                    "name": "custom_title",
                    "value": "New title",
                    "source": "set",
                    "transcript_revision": 8,
                    "metadata_projection_revision": 2,
                },
                {
                    "plugin_name": "session-meta",
                    "name": "first_prompt",
                    "value": "帮我看下登录",
                    "source": "set",
                    "transcript_revision": 8,
                    "metadata_projection_revision": 2,
                },
                {
                    "plugin_name": "session-meta",
                    "name": "scratch",
                    "value": "x",
                    "source": "set",
                    "transcript_revision": 8,
                    "metadata_projection_revision": 2,
                },
                {
                    "plugin_name": "session-meta-tag",
                    "name": "tag",
                    "value": "archived",
                    "source": "set",
                    "transcript_revision": 8,
                    "metadata_projection_revision": 2,
                },
                {
                    "plugin_name": "session-meta",
                    "name": "permission_mode",
                    "value": "plan",
                    "source": "set",
                    "transcript_revision": 8,
                    "metadata_projection_revision": 2,
                },
                {
                    "plugin_name": "session-meta",
                    "name": "removed_key",
                    "value": null,
                    "source": "delete",
                    "transcript_revision": 8,
                    "metadata_projection_revision": 2,
                },
            ],
            "title": "New title",
        }),
    );
    event.meta.tags = Some(facts_tags());
    let (sdk_type, properties) = session_updated(&event)
        .unwrap()
        .expect("envelope-path properties are converted")
        .into_parts();
    assert_eq!(sdk_type, "session.updated");
    assert_eq!(
        properties,
        json!({
            "sessionID": "session-7",
            "info": {
                "id": "session-7",
                "slug": session_slug("session-7"),
                "projectID": "default",
                "directory": "D:/work/project",
                "title": "New title",
                "version": env!("CARGO_PKG_VERSION"),
                "time": { "created": 1765000000000.0, "updated": 1797465600000.0 },
                "parentID": "parent-1",
                "parentType": "parent",
                "customTitle": "New title",
                "firstPrompt": "帮我看下登录",
                "tag": "archived",
                "permission_mode": "plan",
                "metadata": {
                    "custom_title": "New title",
                    "first_prompt": "帮我看下登录",
                    "scratch": "x",
                    "tag": "archived",
                    "permission_mode": "plan",
                },
            },
        })
    );
}

#[test]
fn envelope_path_meta_update_skips_records_without_session_facts() {
    // 目录标签缺席＝发布时会话没有登记过事实：旧投影在此整条不发，读侧跳过记录。
    let event = envelope_record(
        "session-management/session/updated",
        json!({
            "transcript_revision": 8,
            "metadata_projection_revision": 2,
            "projection_version": 1,
            "changed_entries": [],
            "title": "New title",
        }),
    );
    assert!(matches!(
        session_updated(&event),
        Err(SseOutputError::InvalidEnvelope)
    ));
}

#[test]
fn envelope_path_usage_builds_the_token_snapshot() {
    let mut event = envelope_record(
        "session-management/context/usage",
        json!({
            "input_usage": 100,
            "output_usage": 20,
            "cache_usage": 5,
            "estimate_total_usage": 125,
            "context_window": 200000,
        }),
    );
    event.meta.tags = Some(facts_tags());
    let (sdk_type, properties) = context_usage(&event)
        .unwrap()
        .expect("envelope-path properties are converted")
        .into_parts();
    assert_eq!(sdk_type, "session.updated");
    assert_eq!(
        properties,
        json!({
            "sessionID": "session-7",
            "info": {
                "id": "session-7",
                "tokens": {
                    "input": 100.0,
                    "output": 20.0,
                    "cache": { "read": 5.0 },
                    "contextTokens": 125.0,
                    "contextWindow": 200000.0,
                },
                "directory": "D:/work/project",
                "parentID": "parent-1",
                "parentType": "parent",
            },
        })
    );
}

#[test]
fn envelope_path_usage_without_facts_omits_directory() {
    let event = envelope_record(
        "session-management/context/usage",
        json!({
            "input_usage": 100,
            "output_usage": 20,
            "cache_usage": 5,
            "estimate_total_usage": 125,
            "context_window": 0,
        }),
    );
    let (sdk_type, properties) = context_usage(&event)
        .unwrap()
        .expect("envelope-path properties are converted")
        .into_parts();
    assert_eq!(sdk_type, "session.updated");
    assert_eq!(
        properties["info"],
        json!({
            "id": "session-7",
            "tokens": {
                "input": 100.0,
                "output": 20.0,
                "cache": { "read": 5.0 },
                "contextTokens": 125.0,
                "contextWindow": 0.0,
            },
        })
    );
}

#[test]
fn envelope_path_compact_boundary_uses_the_fixed_shape() {
    let event = envelope_record(
        "session-management/compact/boundary",
        json!({
            "operation_id": "op-1",
            "trigger": "Auto",
            "pre_tokens": 190000,
            "messages_summarized": 12,
            "preserved_segment": true,
        }),
    );
    let (sdk_type, properties) = compact_boundary(&event)
        .unwrap()
        .expect("envelope-path properties are converted")
        .into_parts();
    assert_eq!(sdk_type, "compact_boundary");
    assert_eq!(
        properties,
        json!({
            "sessionID": "session-7",
            "trigger": "auto",
            "preTokens": 190000,
            "messageSummarized": 12,
            "preservedSegment": true,
        })
    );
}

#[test]
fn envelope_path_compaction_started_and_delta_carry_the_summary_identity() {
    let started = envelope_record(
        "session-management/compaction/started",
        json!({ "operation_id": "op-1", "trigger": "Manual" }),
    );
    let (sdk_type, properties) = compaction_started(&started)
        .unwrap()
        .expect("envelope-path properties are converted")
        .into_parts();
    assert_eq!(sdk_type, "session.next.compaction.started");
    assert_eq!(
        properties,
        json!({
            "timestamp": 1797465600000.0,
            "sessionID": "session-7",
            "messageID": "compact-summary-op-1",
            "reason": "manual",
        })
    );

    let delta = envelope_record(
        "session-management/compaction/delta",
        json!({ "operation_id": "op-1", "text": "Summary delta" }),
    );
    let (sdk_type, properties) = compaction_delta(&delta)
        .unwrap()
        .expect("envelope-path properties are converted")
        .into_parts();
    assert_eq!(sdk_type, "session.next.compaction.delta");
    assert_eq!(
        properties,
        json!({
            "timestamp": 1797465600000.0,
            "sessionID": "session-7",
            "messageID": "compact-summary-op-1",
            "text": "Summary delta",
        })
    );
}

#[test]
fn envelope_path_compaction_ended_keeps_optional_statistics() {
    let event = envelope_record(
        "session-management/compaction/ended",
        json!({
            "operation_id": "op-1",
            "message_id": "m9",
            "reason": "Auto",
            "trigger": "Reactive",
            "recent": "user: do it",
            "error": null,
            "pre_tokens": 190000,
            "post_tokens": 2000,
            "summary_text": "Compact summary",
        }),
    );
    let (sdk_type, properties) = compaction_ended(&event)
        .unwrap()
        .expect("envelope-path properties are converted")
        .into_parts();
    assert_eq!(sdk_type, "session.next.compaction.ended");
    assert_eq!(
        properties,
        json!({
            "timestamp": 1797465600000.0,
            "sessionID": "session-7",
            "messageID": "compact-summary-op-1",
            "reason": "auto",
            "text": "Compact summary",
            "recent": "user: do it",
            "preTokens": 190000.0,
            "postTokens": 2000.0,
            "summaryText": "Compact summary",
        })
    );
}

#[test]
fn envelope_path_compaction_ended_without_optionals_omits_them() {
    let event = envelope_record(
        "session-management/compaction/ended",
        json!({
            "operation_id": "op-2",
            "message_id": null,
            "reason": "Aborted",
            "trigger": "Auto",
            "recent": null,
            "error": null,
            "pre_tokens": null,
            "post_tokens": null,
            "summary_text": null,
        }),
    );
    let (sdk_type, properties) = compaction_ended(&event)
        .unwrap()
        .expect("envelope-path properties are converted")
        .into_parts();
    assert_eq!(sdk_type, "session.next.compaction.ended");
    assert_eq!(
        properties,
        json!({
            "timestamp": 1797465600000.0,
            "sessionID": "session-7",
            "messageID": "compact-summary-op-2",
            "reason": "auto",
            "text": "",
            "recent": "",
        })
    );
}

#[test]
fn envelope_path_loop_detected_uses_the_camel_case_shape() {
    let event = envelope_record(
        "session-management/loop/detected",
        json!({
            "message": "[Output detected loop, regenerating...]",
            "level": "warning",
            "retry_count": 1,
            "detail": "the same output",
            "count": 2,
        }),
    );
    let (sdk_type, properties) = loop_detected(&event)
        .unwrap()
        .expect("envelope-path properties are converted")
        .into_parts();
    assert_eq!(sdk_type, "loop.detected");
    assert_eq!(
        properties,
        json!({
            "sessionID": "session-7",
            "message": "[Output detected loop, regenerating...]",
            "level": "warning",
            "retryCount": 1,
            "detail": "the same output",
            "count": 2,
        })
    );
}

#[test]
fn legacy_records_pass_through_and_malformed_payloads_are_rejected() {
    // 旧闭包时代的记录不带来源，交回直通口径。
    let legacy = legacy_record("compact_boundary", json!({"sessionID": "session-7"}));
    assert!(compact_boundary(&legacy).unwrap().is_none());
    assert!(session_updated(&legacy).unwrap().is_none());
    assert!(context_usage(&legacy).unwrap().is_none());
    assert!(compaction_started(&legacy).unwrap().is_none());
    assert!(loop_detected(&legacy).unwrap().is_none());

    // 载荷不是声明的业务属性时按损坏记录拒绝（读侧跳过，不重试）。
    let malformed = envelope_record("session-management/compaction/delta", json!("text"));
    assert!(matches!(
        compaction_delta(&malformed),
        Err(SseOutputError::InvalidEnvelope)
    ));
}

#[test]
fn session_management_frames_convert_through_the_data_pipeline() {
    use crate::plugin::sdk_event_adapter::conversions::{EventAdapter, data};

    // 与 task-* 的口径一致：新路径的记录经 data::convert 产出完整 wire 帧。
    let event = envelope_record(
        "session-management/loop/detected",
        json!({
            "message": "[Output detected loop, regenerating...]",
            "level": "warning",
            "retry_count": 1,
            "detail": null,
            "count": 2,
        }),
    );
    let frame =
        data::convert(&event, "journal:1", None, false, Some(loop_detected as EventAdapter))
            .expect("wire frame converts");
    assert_eq!(frame.event, "loop.detected");
    assert_eq!(
        frame.data,
        json!({
            "id": "journal:1",
            "type": "loop.detected",
            "properties": {
                "sessionID": "session-7",
                "message": "[Output detected loop, regenerating...]",
                "level": "warning",
                "retryCount": 1,
                "detail": null,
                "count": 2,
            },
        })
    );
}

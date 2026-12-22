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
fn loop_detection_keeps_explicit_null_when_detail_is_absent() {
    let event = envelope_record(
        "session-management/loop/detected",
        json!({"message":"loop", "level":"error", "retry_count":2, "count":3}),
    );
    let (_, properties) = loop_detected(&event).unwrap().unwrap().into_parts();
    assert_eq!(properties.get("detail"), Some(&Value::Null));
    assert_eq!(properties["level"], "error");
    assert_eq!(properties["retryCount"].as_u64(), Some(2));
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

// ---------------------------------------------------------------------------
// 会话生命周期与消息事件（旧闭包投影迁来）的信封路径翻译。
// ---------------------------------------------------------------------------

/// 用户消息的完整 serde 形状（`type` 判别 + 消息头 + 内容块）。
fn user_message_json(id: &str, text: &str) -> serde_json::Value {
    json!({
        "type": "user",
        "head": {
            "id": id,
            "uuid": format!("uuid-{id}"),
            "timestamp": "2026-12-18T00:00:00.000Z",
            "is_persist": true,
            "is_mute": false,
            "meta": {},
        },
        "subtype": null,
        "content": [ { "part_type": "text", "text": text } ],
        "model_response_id": null,
        "usage": null,
        "synthesized": false,
        "is_api_error": false,
        "stop_reason": null,
    })
}

fn assistant_message_json(id: &str) -> serde_json::Value {
    json!({
        "type": "assistant",
        "head": {
            "id": id,
            "uuid": format!("uuid-{id}"),
            "timestamp": "2026-12-18T00:00:00.000Z",
            "is_persist": true,
            "is_mute": false,
            "meta": {},
        },
        "subtype": null,
        "content": [],
        "model_response_id": null,
        "usage": null,
        "synthesized": false,
        "is_api_error": false,
        "stop_reason": null,
    })
}

#[test]
fn envelope_path_session_created_translates_to_the_wire_properties() {
    let event = envelope_record(
        "session-management/session/created",
        json!({
            "cwd": "D:/work/project",
            "params": { "title": "我的会话" },
            "parent_session_id": null,
            "parent_type": "root",
        }),
    );
    let (sdk_type, properties) = session_created(&event)
        .unwrap()
        .expect("envelope-path properties are converted")
        .into_parts();
    assert_eq!(sdk_type, "session.created");
    let info = &properties["info"];
    assert_eq!(properties["sessionID"], "session-7");
    assert_eq!(info["id"], "session-7");
    assert_eq!(info["directory"], "D:/work/project");
    assert_eq!(info["title"], "我的会话");
    assert_eq!(info["projectID"], "default");
    assert_eq!(info["slug"], "session7");
    assert!(info["version"].is_string());
    // 无父会话：parentID/parentType 不输出（旧闭包同口径）。
    assert!(info.get("parentID").is_none());
    assert_eq!(info["time"]["created"], info["time"]["updated"]);
}

#[test]
fn envelope_path_session_closed_translates_to_session_deleted_with_facts() {
    let mut event = envelope_record(
        "session-management/session/next/closed",
        json!({
            "cwd": "D:/fallback",
            "reason": "user_request",
            "parent_session_id": null,
            "parent_type": null,
        }),
    );
    event.meta.tags = Some(facts_tags());
    // 登记表没有标题：读侧用默认标题补齐。
    event.meta.tags.as_mut().unwrap().remove(session_facts_tags::TITLE);
    let (sdk_type, properties) = session_closed(&event)
        .unwrap()
        .expect("envelope-path properties are converted")
        .into_parts();
    assert_eq!(sdk_type, "session.deleted");
    let info = &properties["info"];
    assert_eq!(properties["sessionID"], "session-7");
    // 目录与创建时刻取外层标签，标题缺省取默认值。
    assert_eq!(info["directory"], "D:/work/project");
    assert_eq!(info["time"]["created"], 1765000000000.0);
    assert_eq!(info["title"], "(session)");
    assert_eq!(info["parentID"], "parent-1");
    assert_eq!(info["parentType"], "parent");
}

#[test]
fn session_closed_prefers_the_payload_parent_over_tags() {
    let mut event = envelope_record(
        "session-management/session/next/closed",
        json!({
            "cwd": null,
            "reason": "delete",
            "parent_session_id": "payload-parent",
            "parent_type": "fork_root",
        }),
    );
    event.meta.tags = Some(facts_tags());
    let (_, properties) = session_closed(&event)
        .unwrap()
        .expect("converted")
        .into_parts();
    let info = &properties["info"];
    // 关闭载荷自带的父子关系优先于登记表标签。
    assert_eq!(info["parentID"], "payload-parent");
    assert_eq!(info["parentType"], "fork_root");
}

#[test]
fn envelope_path_session_deleted_translates_to_the_wire_properties() {
    let event = envelope_record(
        "session-management/session/next/deleted",
        json!({ "parent_session_id": null, "parent_type": null }),
    );
    let (sdk_type, properties) = session_deleted(&event)
        .unwrap()
        .expect("envelope-path properties are converted")
        .into_parts();
    assert_eq!(sdk_type, "session.next.deleted");
    assert_eq!(properties, json!({ "sessionID": "session-7" }));
}

#[test]
fn envelope_path_message_created_translates_to_the_wire_properties() {
    let event = envelope_record(
        "session-management/message/created",
        json!({
            "message_id": "u1",
            "uuid": "uuid-u1",
            "message": user_message_json("u1", "你好"),
        }),
    );
    let (sdk_type, properties) = message_created(&event)
        .unwrap()
        .expect("envelope-path properties are converted")
        .into_parts();
    assert_eq!(sdk_type, "message.created");
    let info = &properties["info"];
    assert_eq!(properties["sessionID"], "session-7");
    assert_eq!(info["id"], "u1");
    assert_eq!(info["sessionID"], "session-7");
    assert_eq!(info["role"], "user");
    assert_eq!(info.get("parentID"), Some(&Value::Null));
    assert_eq!(info["modelID"], "");
    assert_eq!(info["providerID"], "");
    assert_eq!(info["agent"], "");
    assert!(info["time"]["created"].is_number());
}

#[test]
fn message_created_carries_the_parent_message_tag() {
    let mut event = envelope_record(
        "session-management/message/created",
        json!({
            "message_id": "a1",
            "uuid": "uuid-a1",
            "message": assistant_message_json("a1"),
        }),
    );
    event.meta.tags = Some(BTreeMap::from([(
        message_facts_tags::PARENT_MESSAGE_ID.to_owned(),
        "u1".to_owned(),
    )]));
    let (_, properties) = message_created(&event)
        .unwrap()
        .expect("converted")
        .into_parts();
    assert_eq!(properties["info"]["parentID"], "u1");
    assert_eq!(properties["info"]["role"], "assistant");
}

#[test]
fn user_message_updates_keep_the_parent_tag() {
    let mut event = envelope_record(
        "session-management/message/body-updated",
        json!({
            "message_id": "u1",
            "uuid": "uuid-u1",
            "message": user_message_json("u1", "你好"),
        }),
    );
    event.meta.tags = Some(BTreeMap::from([(
        message_facts_tags::PARENT_MESSAGE_ID.to_owned(),
        "previous".to_owned(),
    )]));
    let (_, properties) = message_body_updated(&event).unwrap().unwrap().into_parts();
    assert_eq!(properties["info"]["parentID"], "previous");
    assert!(properties["info"].get("error").is_none());
}

#[test]
fn message_created_skips_mute_and_boundary_messages() {
    for message_type in ["system", "compact_boundary", "revert_boundary"] {
        let mut message = user_message_json("m1", "x");
        message["type"] = json!(message_type);
        let event = envelope_record(
            "session-management/message/created",
            json!({
                "message_id": "m1",
                "uuid": "uuid-m1",
                "message": message,
            }),
        );
        // 不可对外表达的消息按损坏记录跳过，不产出帧。
        assert!(matches!(
            message_created(&event),
            Err(SseOutputError::InvalidEnvelope)
        ));
    }
    // 静默消息（is_mute）同样跳过。
    let mut message = user_message_json("m2", "x");
    message["head"]["is_mute"] = json!(true);
    let event = envelope_record(
        "session-management/message/created",
        json!({
            "message_id": "m2",
            "uuid": "uuid-m2",
            "message": message,
        }),
    );
    assert!(matches!(
        message_created(&event),
        Err(SseOutputError::InvalidEnvelope)
    ));
}

#[test]
fn envelope_path_message_body_updated_translates_to_the_wire_properties() {
    let event = envelope_record(
        "session-management/message/body-updated",
        json!({
            "message_id": "u1",
            "uuid": "uuid-u1",
            "message": user_message_json("u1", "你好"),
        }),
    );
    let (sdk_type, properties) = message_body_updated(&event)
        .unwrap()
        .expect("envelope-path properties are converted")
        .into_parts();
    assert_eq!(sdk_type, "message.updated");
    assert_eq!(properties["sessionID"], "session-7");
    assert_eq!(properties["info"]["id"], "u1");
    assert_eq!(properties["info"]["role"], "user");
    assert_eq!(properties["info"].get("parentID"), Some(&Value::Null));
}

#[test]
fn envelope_path_message_text_part_translates_to_the_wire_properties() {
    let event = envelope_record(
        "session-management/message/text-part",
        json!({ "message_id": "u1", "index": 2, "text": "第二段" }),
    );
    let (sdk_type, properties) = message_text_part(&event)
        .unwrap()
        .expect("envelope-path properties are converted")
        .into_parts();
    assert_eq!(sdk_type, "message.part.updated");
    // 片段标识与历史查询一致：`{message_id}-{index}`。
    assert_eq!(
        properties["part"],
        json!({
            "id": "u1-2",
            "sessionID": "session-7",
            "messageID": "u1",
            "type": "text",
            "text": "第二段",
        })
    );
    assert!(properties["time"].is_number());
}

#[test]
fn envelope_path_message_removed_translates_to_the_wire_properties() {
    let event = envelope_record(
        "session-management/message/removed",
        json!({
            "message_id": "u1",
            "info": null,
        }),
    );
    let (sdk_type, properties) = message_removed(&event)
        .unwrap()
        .expect("envelope-path properties are converted")
        .into_parts();
    assert_eq!(sdk_type, "message.removed");
    assert_eq!(
        properties,
        json!({ "sessionID": "session-7", "messageID": "u1" })
    );
    // 严格解码：与旧闭包投影的载荷是同一个 core-wire 契约类型。
    serde_json::from_value::<core_wire::events::message::EventMessageRemovedProperties>(properties)
        .expect("removed properties decode as the SDK contract");
}

#[test]
fn message_removed_with_info_strips_incompatible_parent_id() {
    let event = envelope_record(
        "session-management/message/removed",
        json!({
            "message_id": "u1",
            "info": { "uuid": "uuid-u1", "message": user_message_json("u1", "你好") },
        }),
    );
    let (_, properties) = message_removed(&event)
        .unwrap()
        .expect("converted")
        .into_parts();
    let info = properties["info"].as_object().expect("info is an object");
    // 用户角色的线上结构没有 parentID：与 message.rs 的口径一致，省略该键。
    assert!(!info.contains_key("parentID"));
    assert_eq!(info["id"], "u1");
    assert_eq!(info["role"], "user");
}

#[test]
fn envelope_path_session_compacted_translates_to_the_wire_properties() {
    let event = envelope_record(
        "session-management/session/compacted",
        json!({
            "operation_id": "op-9",
            "revision": { "revision_id": "r-3" },
            "trigger": "Manual",
        }),
    );
    let (sdk_type, properties) = session_compacted(&event)
        .unwrap()
        .expect("envelope-path properties are converted")
        .into_parts();
    assert_eq!(sdk_type, "session.compacted");
    assert_eq!(
        properties,
        json!({ "sessionID": "session-7", "trigger": "manual" })
    );
}

#[test]
fn legacy_session_lifecycle_records_pass_through_unchanged() {
    // 旧闭包写入的记录：载荷已是整形后的形状，适配器交回直通。
    for (event_type, adapter) in [
        ("session.created", session_created as fn(&PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError>),
        ("session.deleted", session_closed),
        ("session.next.deleted", session_deleted),
        ("session.compacted", session_compacted),
    ] {
        let event = legacy_record(event_type, json!({ "sessionID": "session-7" }));
        assert!(adapter(&event).unwrap().is_none());
    }
}

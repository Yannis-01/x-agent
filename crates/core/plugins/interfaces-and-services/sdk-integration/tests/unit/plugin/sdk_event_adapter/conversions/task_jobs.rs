//! `task.*` 读侧翻译的单元测试；由 `src/plugin/sdk_event_adapter/conversions/task_jobs.rs` 挂入。

use super::*;
use core_contracts::sse_event::EnvelopeVisibility;
use serde_json::json;

/// 信封路径的会话级记录：契约构造器固定写入来源，载荷是完整业务属性。
fn envelope_record(event_type: &str, properties: serde_json::Value) -> PublicEventEnvelope {
    let mut event = PublicEventEnvelope::new(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e41",
        event_type,
        "2026-12-17T00:00:00.000Z",
        properties,
    )
    .with_visibility(EnvelopeVisibility::Public)
    .with_source(SOURCE);
    event.session_id = Some("child".into());
    event.workspace = Some("/w".into());
    event
}

/// 旧闭包路径写入的记录：账本读侧合成信封，不带来源，载荷已是剥好的形状。
fn legacy_record(event_type: &str, properties: serde_json::Value) -> PublicEventEnvelope {
    let mut event = PublicEventEnvelope::new(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e42",
        event_type,
        "2026-12-17T00:00:00.000Z",
        properties,
    )
    .with_visibility(EnvelopeVisibility::Public);
    event.session_id = Some("child".into());
    event.workspace = Some("/w".into());
    event
}

/// 带父会话与登记属性的完整 started 载荷（信封路径的落账形状）。
fn started_properties() -> serde_json::Value {
    json!({
        "sessionID": "child",
        "task_id": "explore_1",
        "description": "review",
        "agent_type": "general-purpose",
        "parent_agent_id": "lead",
        "_jobs_parent_session_id": "parent-1",
        "_jobs_acknowledged": false,
    })
}

/// 带父会话、结算时刻与登记属性的终态载荷（信封路径的落账形状）。
fn notification_properties() -> serde_json::Value {
    json!({
        "sessionID": "child",
        "task_id": "explore_1",
        "status": "completed",
        "output_file": "",
        "summary": "done",
        "foreground": false,
        "agent_type": "general-purpose",
        "parent_agent_id": "lead",
        "settled_at_ms": 1_700_000_000_000_i64,
        "_jobs_parent_session_id": "parent-1",
        "_jobs_acknowledged": true,
    })
}

#[test]
fn envelope_path_started_translates_to_the_legacy_payload_shape() {
    let event = envelope_record("task.started", started_properties());
    let (sdk_type, properties) = started(&event)
        .unwrap()
        .expect("envelope-path properties are converted")
        .into_parts();
    assert_eq!(sdk_type, "task.started");
    assert_eq!(
        properties,
        json!({
            "sessionID": "child",
            "task_id": "explore_1",
            "description": "review",
            "agent_type": "general-purpose",
            // started 在 SDK 契约里声明 parent_agent_id，原样保留。
            "parent_agent_id": "lead",
            // 父会话身份按迁移定案从业务载荷注入外层字段，保持旧直通口径。
            "parentSessionID": "parent-1",
        })
    );
}

#[test]
fn envelope_path_progress_strips_the_same_fields_as_started() {
    let event = envelope_record(
        "task.progress",
        json!({
            "sessionID": "child",
            "task_id": "explore_1",
            "description": "running",
            "last_tool_name": "Bash",
            "_jobs_parent_session_id": "parent-1",
            "_jobs_acknowledged": true,
        }),
    );
    let (sdk_type, properties) = progress(&event)
        .unwrap()
        .expect("envelope-path properties are converted")
        .into_parts();
    assert_eq!(sdk_type, "task.progress");
    assert_eq!(
        properties,
        json!({
            "sessionID": "child",
            "task_id": "explore_1",
            "description": "running",
            "last_tool_name": "Bash",
            "parentSessionID": "parent-1",
        })
    );
}

#[test]
fn envelope_path_notification_drops_started_only_and_internal_attributes() {
    let event = envelope_record("task.notification", notification_properties());
    let (sdk_type, properties) = notification(&event)
        .unwrap()
        .expect("envelope-path properties are converted")
        .into_parts();
    assert_eq!(sdk_type, "task.notification");
    assert_eq!(
        properties,
        json!({
            "sessionID": "child",
            "task_id": "explore_1",
            "status": "completed",
            "output_file": "",
            "summary": "done",
            "foreground": false,
            "agent_type": "general-purpose",
            "parentSessionID": "parent-1",
        })
    );
    let parsed: core_wire::events::task::EventTaskNotificationProperties =
        serde_json::from_value(properties).unwrap();
    assert_eq!(
        parsed.status,
        core_wire::events::task::EventTaskNotificationPropertiesStatus::Completed
    );
    assert_eq!(parsed.parent_session_id.as_deref(), Some("parent-1"));
    assert_eq!(parsed.agent_type.as_deref(), Some("general-purpose"));
    assert_eq!(parsed.foreground, Some(false));
}

#[test]
fn task_frames_keep_resume_and_tool_extensions() {
    let mut input = started_properties();
    input["is_resume"] = json!(false);
    input["custom"] = json!({"items":[1, null], "flag": true});
    input
        .as_object_mut()
        .unwrap()
        .remove("_jobs_parent_session_id");
    let event = envelope_record("task.started", input.clone());
    let (_, properties) = started(&event).unwrap().unwrap().into_parts();
    input.as_object_mut().unwrap().remove("_jobs_acknowledged");
    assert_eq!(properties, input);
}

/// 没有父会话的信封记录不注入 `parentSessionID`，其余键原样保留。
#[test]
fn envelope_path_records_without_a_parent_keep_the_payload_untouched() {
    let mut properties = started_properties();
    properties
        .as_object_mut()
        .unwrap()
        .remove("_jobs_parent_session_id");
    let event = envelope_record("task.started", properties);
    let (_, properties) = started(&event)
        .unwrap()
        .expect("envelope-path properties are converted")
        .into_parts();
    assert!(properties.get("parentSessionID").is_none(), "{properties}");
    assert_eq!(properties["sessionID"], "child");
}

/// 旧闭包路径写入的记录不带来源，载荷已是剥好的形状：交回直通口径。
#[test]
fn legacy_records_without_the_source_pass_through() {
    let started_event = legacy_record("task.started", started_properties());
    assert!(
        started(&started_event).unwrap().is_none(),
        "already-shaped payloads are handed back for passthrough"
    );
    let progress_event = legacy_record("task.progress", started_properties());
    assert!(progress(&progress_event).unwrap().is_none());
    let notification_event = legacy_record("task.notification", notification_properties());
    assert!(notification(&notification_event).unwrap().is_none());
}

/// 载荷不是对象，或父会话身份不是字符串的新记录判为非法。
#[test]
fn invalid_new_format_records_fail() {
    let bad_parent = json!({
        "sessionID": "child",
        "task_id": "explore_1",
        "description": "review",
        "_jobs_parent_session_id": 7,
    });
    let event = envelope_record("task.started", bad_parent);
    assert!(started(&event).is_err());

    let event = envelope_record("task.started", json!("not an object"));
    assert!(started(&event).is_err());
}

/// 完整 wire 帧：信封路径新记录与旧闭包记录的对外形状一致（父会话都注入
/// `parentSessionID`，来源分别是业务载荷与记录层），只有事实号允许不同。
#[test]
fn wire_frames_match_the_envelope_and_legacy_paths() {
    use crate::plugin::sdk_event_adapter::conversions::data;

    let new_event = envelope_record("task.started", started_properties());
    let frame = data::convert(&new_event, "journal:1", None, false, Some(started)).unwrap();
    assert_eq!(frame.event, "task.started");
    assert_eq!(
        frame.data,
        json!({
            "id": "journal:1",
            "type": "task.started",
            "properties": {
                "sessionID": "child",
                "task_id": "explore_1",
                "description": "review",
                "agent_type": "general-purpose",
                "parent_agent_id": "lead",
                "parentSessionID": "parent-1",
            },
        })
    );

    // 旧记录：载荷是旧闭包剥好的形状，记录层带父会话，直通口径注入。
    let legacy_payload = json!({
        "sessionID": "child",
        "task_id": "explore_1",
        "description": "review",
        "agent_type": "general-purpose",
        "parent_agent_id": "lead",
    });
    let legacy = legacy_record("task.started", legacy_payload);
    let frame =
        data::convert(&legacy, "journal:2", Some("parent-1"), false, Some(started)).unwrap();
    assert_eq!(
        frame.data["properties"],
        json!({
            "sessionID": "child",
            "task_id": "explore_1",
            "description": "review",
            "agent_type": "general-purpose",
            "parent_agent_id": "lead",
            "parentSessionID": "parent-1",
        }),
        "the legacy record replays with the same wire shape"
    );
}

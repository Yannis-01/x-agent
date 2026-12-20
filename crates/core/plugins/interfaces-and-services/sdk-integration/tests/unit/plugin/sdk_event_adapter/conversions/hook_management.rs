//! hook 两条事件读侧翻译的单元测试；由 `src/plugin/sdk_event_adapter/conversions/hook_management.rs` 挂入。
//!
//! 信封路径的记录按领域载荷（snake_case、`Option` 为 null）落账；翻译函数改出
//! wire 形状（camelCase、空值省略、`exitCode` 为浮点）。旧闭包路径写入的记录不带
//! 信封来源且载荷已是 wire 形状，返回 `None` 交回直通口径。

use super::*;
use core_contracts::sse_event::EnvelopeVisibility;
use serde_json::json;

/// 信封路径的会话级记录：契约构造器固定写入来源，载荷是完整业务属性。
fn envelope_record(event_type: &str, properties: serde_json::Value) -> PublicEventEnvelope {
    let mut event = PublicEventEnvelope::new(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e61",
        event_type,
        "2026-12-17T00:00:00.000Z",
        properties,
    )
    .with_visibility(EnvelopeVisibility::Public)
    .with_source(SOURCE);
    event.session_id = Some("session".into());
    event.workspace = Some("/w".into());
    event
}

/// 旧直写口写入的记录：账本读侧合成信封，不带来源，载荷已是 wire 形状。
fn legacy_record(event_type: &str, properties: serde_json::Value) -> PublicEventEnvelope {
    let mut event = PublicEventEnvelope::new(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e62",
        event_type,
        "2026-12-17T00:00:00.000Z",
        properties,
    )
    .with_visibility(EnvelopeVisibility::Public);
    event.session_id = Some("session".into());
    event.workspace = Some("/w".into());
    event
}

/// 信封路径的 `session.hook_execution` 落账形状（领域载荷，含 null 可选项）。
fn execution_properties() -> serde_json::Value {
    json!({
        "session_id": "session",
        "hook_id": "n1",
        "hook_name": "PreToolUse",
        "hook_event": "PreToolUse",
        "event_type": "callback",
        "output": null,
        "stdout": "{}",
        "stderr": "",
        "exit_code": 0,
        "outcome": "ok",
    })
}

/// 信封路径的 `session.hook_output` 落账形状。
fn output_properties() -> serde_json::Value {
    json!({
        "session_id": "session",
        "source": "PreToolUse",
        "output": null,
        "succeeded": true,
        "command": null,
        "blocked": false,
    })
}

#[test]
fn envelope_path_execution_translates_to_the_legacy_payload_shape() {
    let event = envelope_record("session.hook_execution", execution_properties());
    let (sdk_type, properties) = hook_execution(&event)
        .unwrap()
        .expect("envelope-path properties are converted")
        .into_parts();
    assert_eq!(sdk_type, "session.hook_execution");
    assert_eq!(
        properties,
        json!({
            "sessionID": "session",
            "hookId": "n1",
            "hookName": "PreToolUse",
            "hookEvent": "PreToolUse",
            "eventType": "callback",
            "stdout": "{}",
            "stderr": "",
            "exitCode": 0.0,
            "outcome": "ok",
        })
    );
    // 翻译产物能被 SDK 契约类型严格解析（deny_unknown_fields）。
    let parsed: core_wire::events::session::EventSessionHookExecutionProperties =
        serde_json::from_value(properties).unwrap();
    assert_eq!(parsed.hook_id, "n1");
    assert_eq!(parsed.exit_code, Some(0.0));
    assert_eq!(parsed.output, None);
}

#[test]
fn envelope_path_output_translates_to_the_legacy_payload_shape() {
    let event = envelope_record("session.hook_output", output_properties());
    let (sdk_type, properties) = hook_output(&event)
        .unwrap()
        .expect("envelope-path properties are converted")
        .into_parts();
    assert_eq!(sdk_type, "session.hook_output");
    assert_eq!(
        properties,
        json!({
            "sessionID": "session",
            "source": "PreToolUse",
            "succeeded": true,
            "blocked": false,
        })
    );
    let parsed: core_wire::events::session::EventSessionHookOutputProperties =
        serde_json::from_value(properties).unwrap();
    assert_eq!(parsed.source, "PreToolUse");
    assert_eq!(parsed.output, None);
    assert_eq!(parsed.command, None);
}

/// 旧直写口写入的记录不带来源，载荷已是 wire 形状：交回直通口径。
#[test]
fn legacy_records_without_the_source_pass_through() {
    let execution = legacy_record("session.hook_execution", json!({
        "sessionID": "session",
        "hookId": "n1",
        "hookName": "PreToolUse",
        "hookEvent": "PreToolUse",
        "eventType": "callback",
        "stdout": "{}",
        "stderr": "",
        "exitCode": 0.0,
        "outcome": "ok",
    }));
    assert!(
        hook_execution(&execution).unwrap().is_none(),
        "already-shaped payloads are handed back for passthrough"
    );
    let output = legacy_record("session.hook_output", json!({
        "sessionID": "session",
        "source": "PreToolUse",
        "succeeded": true,
        "blocked": false,
    }));
    assert!(hook_output(&output).unwrap().is_none());
}

/// 载荷不是对象、必填字段缺失、取值类型不对或携带未知键的新记录判为非法。
#[test]
fn invalid_new_format_records_fail() {
    let positional = envelope_record(
        "session.hook_output",
        json!([null, "PreToolUse", null, true, null, false]),
    );
    assert!(hook_output(&positional).is_err());

    let required_field_missing = json!({
        "session_id": "session",
        "hook_name": "PreToolUse",
        "hook_event": "PreToolUse",
        "event_type": "callback",
    });
    let event = envelope_record("session.hook_execution", required_field_missing);
    assert!(hook_execution(&event).is_err());

    let unknown_field = json!({
        "session_id": "session",
        "hook_id": "n1",
        "hook_name": "PreToolUse",
        "hook_event": "PreToolUse",
        "event_type": "callback",
        "future_field": 1,
    });
    let event = envelope_record("session.hook_execution", unknown_field);
    assert!(hook_execution(&event).is_err());

    let bad_exit_code = json!({
        "session_id": "session",
        "hook_id": "n1",
        "hook_name": "PreToolUse",
        "hook_event": "PreToolUse",
        "event_type": "callback",
        "exit_code": "zero",
    });
    let event = envelope_record("session.hook_execution", bad_exit_code);
    assert!(hook_execution(&event).is_err());

    let event = envelope_record("session.hook_execution", json!("not an object"));
    assert!(hook_execution(&event).is_err());
}

/// 完整 wire 帧：信封路径新记录与旧直写记录的对外形状一致，只有事实号允许不同。
#[test]
fn wire_frames_match_the_envelope_and_legacy_paths() {
    use crate::plugin::sdk_event_adapter::conversions::data;

    let new_event = envelope_record("session.hook_execution", execution_properties());
    let frame = data::convert(
        &new_event,
        "journal:1",
        None,
        false,
        Some(hook_execution),
    )
    .unwrap();
    assert_eq!(frame.event, "session.hook_execution");
    assert_eq!(
        frame.data,
        json!({
            "id": "journal:1",
            "type": "session.hook_execution",
            "properties": {
                "sessionID": "session",
                "hookId": "n1",
                "hookName": "PreToolUse",
                "hookEvent": "PreToolUse",
                "eventType": "callback",
                "stdout": "{}",
                "stderr": "",
                "exitCode": 0.0,
                "outcome": "ok",
            },
        })
    );

    // 旧记录：载荷是旧直写投影的 wire 形状，直通口径注入 sessionID（值相同）。
    let legacy_payload = json!({
        "hookId": "n1",
        "hookName": "PreToolUse",
        "hookEvent": "PreToolUse",
        "eventType": "callback",
        "stdout": "{}",
        "stderr": "",
        "exitCode": 0.0,
        "outcome": "ok",
    });
    let legacy = legacy_record("session.hook_execution", legacy_payload);
    let frame = data::convert(&legacy, "journal:2", None, false, Some(hook_execution)).unwrap();
    assert_eq!(
        frame.data["properties"],
        json!({
            "sessionID": "session",
            "hookId": "n1",
            "hookName": "PreToolUse",
            "hookEvent": "PreToolUse",
            "eventType": "callback",
            "stdout": "{}",
            "stderr": "",
            "exitCode": 0.0,
            "outcome": "ok",
        }),
        "the legacy record replays with the same wire shape"
    );

    // hook_output 同口径：新记录（blocked 为 false 布尔）与旧记录形状一致。
    let new_output = envelope_record("session.hook_output", output_properties());
    let frame = data::convert(&new_output, "journal:3", None, false, Some(hook_output)).unwrap();
    assert_eq!(
        frame.data["properties"],
        json!({
            "sessionID": "session",
            "source": "PreToolUse",
            "succeeded": true,
            "blocked": false,
        })
    );
}

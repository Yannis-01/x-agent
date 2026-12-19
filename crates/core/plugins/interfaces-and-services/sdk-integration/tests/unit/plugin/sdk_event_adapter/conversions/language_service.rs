//! `lsp.updated` 读侧翻译的单元测试；由 `src/plugin/sdk_event_adapter/conversions/language_service.rs` 挂入。

use super::*;
use core_contracts::sse_event::EnvelopeVisibility;
use serde_json::json;

fn envelope(properties: serde_json::Value) -> PublicEventEnvelope {
    PublicEventEnvelope::new(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e21",
        "lsp.updated",
        "2026-12-17T00:00:00.010Z",
        properties,
    )
    .with_visibility(EnvelopeVisibility::Public)
}

/// 信封路径的工作区记录：外层带目录不带会话。
fn workspace_record(properties: serde_json::Value) -> PublicEventEnvelope {
    let mut event = envelope(properties);
    event.workspace = Some("/w".into());
    event
}

/// 旧闭包路径写入的记录：载荷已是整形后的形状（没有 `workspace` 键），外层带会话。
fn legacy_record(properties: serde_json::Value) -> PublicEventEnvelope {
    let mut event = envelope(properties);
    event.session_id = Some("s1".into());
    event.workspace = Some("/w".into());
    event
}

#[test]
fn envelope_path_records_translate_to_the_legacy_payload_shape() {
    let event = workspace_record(json!({
        "workspace": "/w",
        "status": "initialized",
        "error": null,
    }));
    let (sdk_type, properties) = updated(&event)
        .unwrap()
        .expect("envelope-path properties are converted")
        .into_parts();
    assert_eq!(sdk_type, "lsp.updated");
    // 目录只用于路由，不进载荷；`error` 键保持在场（无内容时为 `null`），与旧投影一致。
    assert_eq!(properties, json!({"status": "initialized", "error": null}));
}

#[test]
fn the_whole_status_vocabulary_and_error_text_survive() {
    for status in ["reinitializing", "shutdown", "failed"] {
        let event = workspace_record(json!({
            "workspace": "/w",
            "status": status,
            "error": "server crashed",
        }));
        let (sdk_type, properties) = updated(&event)
            .unwrap()
            .expect("envelope-path properties are converted")
            .into_parts();
        assert_eq!(sdk_type, "lsp.updated", "{status}");
        assert_eq!(
            properties,
            json!({"status": status, "error": "server crashed"}),
            "{status}"
        );
    }
}

#[test]
fn legacy_records_without_the_workspace_key_pass_through() {
    let event = legacy_record(json!({"status": "initialized", "error": null}));
    assert!(
        updated(&event).unwrap().is_none(),
        "already-shaped payloads are handed back for passthrough"
    );
}

#[test]
fn invalid_new_format_records_fail() {
    for bad in [
        json!({"workspace": "/w", "status": "restarting", "error": null}),
        json!({"workspace": "/w", "status": 3, "error": null}),
        json!({"workspace": "/w", "status": {"failed": null}}),
        json!({"workspace": "/w", "error": null}),
        json!({"workspace": "/w", "status": "initialized", "error": 7}),
        json!("not an object"),
    ] {
        let event = workspace_record(bad.clone());
        assert!(updated(&event).is_err(), "{bad}");
    }
}

/// 完整 wire 帧：信封路径一条工作区记录，载荷不带 `sessionID`；
/// 旧路径的会话级记录直通，由直通口径注入 `sessionID`，形状与迁移前一致。
#[test]
fn wire_frames_match_the_envelope_and_legacy_paths() {
    use crate::plugin::sdk_event_adapter::conversions::data;
    let new_event = workspace_record(json!({
        "workspace": "/w",
        "status": "shutdown",
        "error": null,
    }));
    let frame = data::convert(&new_event, "journal:1", None, false, Some(updated)).unwrap();
    assert_eq!(frame.event, "lsp.updated");
    assert_eq!(
        frame.data,
        json!({
            "id": "journal:1",
            "type": "lsp.updated",
            "properties": {"status": "shutdown", "error": null},
        })
    );

    let legacy = legacy_record(json!({"status": "shutdown", "error": null}));
    let frame = data::convert(&legacy, "journal:2", None, false, Some(updated)).unwrap();
    assert_eq!(frame.event, "lsp.updated");
    assert_eq!(
        frame.data,
        json!({
            "id": "journal:2",
            "type": "lsp.updated",
            "properties": {"status": "shutdown", "error": null, "sessionID": "s1"},
        })
    );
}

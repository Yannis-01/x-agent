//! SDK 路由的参数与投影纯函数测试。

use super::*;
use context_management_contracts::session::{MessageBlock, ParentType, SessionInfo, SessionTime};
use core_contracts::SessionId;
use serde_json::Map;

#[test]
fn reload_targets_default_sort_and_reject_invalid_values() {
    assert_eq!(
        requested_reload_targets(&serde_json::json!({})).unwrap(),
        ReloadType::ALL.to_vec()
    );
    assert_eq!(
        requested_reload_targets(&serde_json::json!({
            "types": ["mcp", "skills", "mcp"]
        }))
        .unwrap(),
        vec![ReloadType::Skills, ReloadType::Mcp]
    );
    assert!(requested_reload_targets(&serde_json::json!({"types": []})).is_err());
    assert!(
        requested_reload_targets(&serde_json::json!({"types": ["skills", "unknown"]})).is_err()
    );
    assert!(requested_reload_targets(&serde_json::json!({"types": [1]})).is_err());
    assert_eq!(reload_scope("project").unwrap(), ReloadScope::Project);
    assert!(reload_scope("workspace").is_err());
}

#[test]
fn prompt_priority_maps_to_runtime_queue_kind() {
    assert!(prompt_is_steer(None, false));
    assert!(prompt_is_steer(Some("now"), false));
    assert!(!prompt_is_steer(Some("later"), false));
    assert!(prompt_is_steer(Some("next"), false));
    assert!(!prompt_is_steer(None, true));
}

#[test]
fn tool_result_error_uses_legacy_error_field() {
    let error = public_part(
        "s-1",
        "m-1",
        0,
        &MessageBlock::ToolResult {
            tool_use_id: "t-1".into(),
            content: serde_json::json!("boom"),
            is_error: true,
        },
        0.0,
    );
    assert_eq!(error["state"]["status"], serde_json::json!("error"));
    assert_eq!(error["state"]["error"], serde_json::json!("boom"));
    assert!(error["state"].get("output").is_none());

    let completed = public_part(
        "s-1",
        "m-1",
        0,
        &MessageBlock::ToolResult {
            tool_use_id: "t-2".into(),
            content: serde_json::json!("ok"),
            is_error: false,
        },
        0.0,
    );
    assert_eq!(completed["state"]["status"], serde_json::json!("completed"));
    assert_eq!(completed["state"]["output"], serde_json::json!("ok"));
}

#[test]
fn session_response_json_projects_legacy_shape() {
    let response = SessionResponse {
        info: SessionInfo {
            id: SessionId::from("session-1"),
            directory: PathBuf::from("D:/work"),
            project_id: "project-1".to_owned(),
            version: Some("v2".to_owned()),
            time: SessionTime {
                created: Some(1000),
                updated: Some(2000),
                archived: None,
            },
            parent_id: Some(SessionId::from("parent-1")),
            parent_type: Some(ParentType::Parent),
        },
        title: Some("Session title".to_owned()),
        tag: None,
        metadata: Map::new(),
        file_size: Some(12),
        message_count: Some(3),
    };

    let value = session_response_json(&response);

    assert_eq!(value["id"], serde_json::json!("session-1"));
    assert_eq!(value["directory"], serde_json::json!("D:/work"));
    assert_eq!(value["projectID"], serde_json::json!("project-1"));
    assert_eq!(value["title"], serde_json::json!("Session title"));
    assert_eq!(value["fileSize"], serde_json::json!(12));
    assert_eq!(value["messageCount"], serde_json::json!(3));
    assert_eq!(value["parentID"], serde_json::json!("parent-1"));
    assert_eq!(value["parentType"], serde_json::json!("parent"));
    assert_eq!(
        value["time"],
        serde_json::json!({"created": 1000.0, "updated": 2000.0})
    );
}

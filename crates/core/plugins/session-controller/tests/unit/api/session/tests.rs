//! 创建会话请求体的解析：权限模式按接口契约的字段名读取，并兼容早期接口使用的小驼峰写法。
use super::*;
use serde_json::json;

fn create_body(value: serde_json::Value) -> Result<CreateBody, serde_json::Error> {
    CreateBody::decode(value)
}

/// SDV for the permission mode of a session create request.
/// # Brief
/// The contract field name `permission_mode` is read; a request without it leaves the mode unset.
#[test]
fn create_body_reads_permission_mode_under_the_contract_field_name() {
    let body = create_body(json!({"permission_mode": "plan"})).unwrap();
    assert_eq!(body.permission_mode.as_deref(), Some("plan"));

    let body = create_body(json!({})).unwrap();
    assert_eq!(body.permission_mode, None);
}

/// SDV for the early camel-case spelling of the permission mode.
/// # Brief
/// `permissionMode` is still accepted, so callers of the early interface keep their mode.
#[test]
fn create_body_keeps_reading_the_early_camel_case_permission_mode() {
    let body = create_body(json!({"permissionMode": "acceptEdits"})).unwrap();
    assert_eq!(body.permission_mode.as_deref(), Some("acceptEdits"));
}

/// SDV for the in-memory session flag of a create request.
/// # Brief
/// `disablePersistence` asks for a session that only lives in memory; without it the session persists.
#[test]
fn create_body_reads_the_disable_persistence_flag() {
    let body = create_body(json!({"disablePersistence": true})).unwrap();
    assert!(body.disable_persistence);

    let body = create_body(json!({})).unwrap();
    assert!(!body.disable_persistence);
}

/// SDV for the contract spellings of the session create body fields.
/// # Brief
/// The contract names `parentID` and `workspaceID` (and the early `parentId`/`workspaceId`
/// aliases) are read, and `metadata` is parsed as an object.
#[test]
fn create_body_reads_contract_parent_workspace_and_metadata_fields() {
    let body = create_body(json!({
        "parentID": "parent-1",
        "workspaceID": "workspace-1",
        "metadata": {"desktop_session_id": "desktop-1", "count": 2}
    }))
    .unwrap();
    assert_eq!(body.parent_id.as_deref(), Some("parent-1"));
    assert_eq!(body.workspace_id.as_deref(), Some("workspace-1"));
    assert_eq!(
        body.metadata
            .as_ref()
            .and_then(|metadata| metadata.get("desktop_session_id"))
            .and_then(serde_json::Value::as_str),
        Some("desktop-1")
    );

    let aliases = create_body(json!({
        "parentId": "parent-2",
        "workspaceId": "workspace-2"
    }))
    .unwrap();
    assert_eq!(aliases.parent_id.as_deref(), Some("parent-2"));
    assert_eq!(aliases.workspace_id.as_deref(), Some("workspace-2"));
    assert!(aliases.metadata.is_none());
}

#[test]
fn create_body_keeps_legacy_validation_and_null_semantics() {
    assert!(create_body(json!({"permission_mode":{"plan":null}})).is_err());
    assert!(create_body(json!({"parentID":"a","parentId":"b"})).is_err());
    assert!(create_body(json!({"setCurrentAsParent":null})).is_err());
    let body = create_body(json!({"permission":null, "model":"legacy"})).unwrap();
    assert!(body.permission.is_none());
    assert!(matches!(body.model, Some(CreateModel::Legacy(name)) if name == "legacy"));
}

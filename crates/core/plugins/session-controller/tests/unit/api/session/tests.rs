//! 创建会话请求体的解析：权限模式按接口契约的字段名读取，并兼容早期接口使用的小驼峰写法。
use super::*;
use serde_json::json;

fn create_body(value: serde_json::Value) -> Result<CreateBody, serde_json::Error> {
    serde_json::from_value(value)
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

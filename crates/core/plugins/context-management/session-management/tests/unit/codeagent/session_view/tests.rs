//! 会话对象投影的测试：生效的权限模式取自会话元数据，按契约字段输出。
use super::*;
use context_management_contracts::session::SessionInfo;
use serde_json::Value;

fn session_json(item: &SessionResponse) -> Value {
    serde_json::json!(session_projection(item))
}

fn response(metadata: Value) -> SessionResponse {
    SessionResponse {
        info: SessionInfo {
            id: SessionId::from("0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0"),
            directory: Default::default(),
            project_id: "project".to_owned(),
            version: None,
            time: Default::default(),
            parent_id: None,
            parent_type: None,
        },
        title: None,
        tag: None,
        metadata: metadata.as_object().cloned().unwrap_or_default(),
        file_size: None,
        message_count: None,
    }
}

/// SDV for the permission mode of a session projection.
/// # Brief
/// The mode the permission plugin saved in the session metadata is reported as `permission_mode`
/// for every projection of the session; without a saved mode the key is absent, because the
/// contract parses an explicit null as a type error.
#[test]
fn session_json_reports_the_permission_mode_saved_in_the_session_metadata() {
    let saved = session_json(&response(serde_json::json!({ "permission_mode": "plan" })));
    assert_eq!(saved["permission_mode"], serde_json::json!("plan"));
    assert_eq!(saved["metadata"], serde_json::json!({}));

    let fresh = session_json(&response(serde_json::json!({ "other": 1 })));
    assert!(fresh.get("permission_mode").is_none());

    let none = session_json(&response(Value::Null));
    assert!(none.get("permission_mode").is_none());
}

/// SDV for a plugin mode outside the contract.
/// # Brief
/// A mode that is not one of the contract's values is omitted so that clients parsing the contract
/// enum still accept the response.
#[test]
fn session_json_leaves_a_mode_outside_the_contract_in_the_metadata() {
    let value = session_json(&response(
        serde_json::json!({ "permission_mode": "custom-mode" }),
    ));
    assert!(value.get("permission_mode").is_none());
    assert_eq!(value["metadata"], serde_json::json!({}));

    let not_text = session_json(&response(serde_json::json!({ "permission_mode": 3 })));
    assert!(not_text.get("permission_mode").is_none());
}

/// SDV for the user metadata field of a session projection.
/// # Brief
/// Only the `session:metadata` JSON object is flattened into the response `metadata`; other
/// internal metadata keys stay out of it.
#[test]
fn session_json_flattens_only_the_user_metadata() {
    let value = session_json(&response(serde_json::json!({
        "permission_mode": "plan",
        "git_branch": "main",
        "metadata": { "desktop_session_id": "desktop-1", "count": 2 }
    })));
    assert_eq!(
        value["metadata"],
        serde_json::json!({ "desktop_session_id": "desktop-1", "count": 2 })
    );
    assert_eq!(value["permission_mode"], serde_json::json!("plan"));
}

/// SDV for the optional session fields: absent values are omitted instead of serialized as explicit
/// null, so the projection can be parsed by the contract's `present` deserializer.
#[test]
fn session_json_omits_absent_optional_fields() {
    let value = session_json(&response(Value::Null));
    for key in ["tag", "fileSize", "messageCount"] {
        assert!(value.get(key).is_none(), "{key} must be omitted: {value}");
    }
    let parsed: core_wire::responses::session::Session =
        serde_json::from_value(value).expect("projection must satisfy the Session contract");
    assert_eq!(parsed.tag, None);
    assert_eq!(parsed.file_size, None);
    assert_eq!(parsed.message_count, None);
}

#[test]
fn session_list_preserves_integer_counts_and_optional_fields() {
    let mut item = response(serde_json::json!({}));
    item.file_size = Some(9_007_199_254_740_993);
    item.message_count = Some(0);
    item.tag = Some("tag".into());
    item.info.parent_type = Some(ParentType::ForkRoot);
    let value = serde_json::json!([session_projection(&item)]);
    assert_eq!(value[0]["fileSize"].as_u64(), item.file_size);
    assert_eq!(value[0]["messageCount"].as_u64(), Some(0));
    assert_eq!(value[0]["tag"], "tag");
    assert_eq!(value[0]["parentType"], "fork_root");
    assert!(value[0].get("parentID").is_none());
    assert!(value[0].get("permission_mode").is_none());
    serde_json::from_value::<core_wire::responses::session::SessionListResponse200>(value).unwrap();
}

#[test]
fn session_info_keeps_plugin_fields_and_integer_precision() {
    let mut item = response(serde_json::json!({}));
    item.file_size = Some(9_007_199_254_740_993);
    let base = session_json(&item);
    let mut enriched = base.clone();
    enriched["tokens"] = serde_json::json!({"input": 9_007_199_254_740_993_u64});
    enriched["model"] = serde_json::json!({"providerID":"provider","id":"model"});
    enriched["customTitle"] = Value::Null;
    let projected =
        SessionInfoResponse::from_waterfall(session_projection(&item), &base, enriched.clone());
    assert!(matches!(projected, SessionInfoResponse::Projected { .. }));
    let bytes = serde_json::to_vec(&projected).unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), enriched);
    serde_json::from_slice::<WireSession>(&bytes).unwrap();
}

#[test]
fn session_info_honors_plugin_replacements_and_deletions() {
    let item = response(Value::Null);
    let base = session_json(&item);
    let mut renamed = base.clone();
    renamed["title"] = serde_json::json!("edited");
    let mut removed = base.clone();
    removed.as_object_mut().unwrap().remove("metadata");
    for result in [renamed, removed, Value::Null] {
        let projected =
            SessionInfoResponse::from_waterfall(session_projection(&item), &base, result.clone());
        assert_eq!(serde_json::json!(projected), result);
    }
}

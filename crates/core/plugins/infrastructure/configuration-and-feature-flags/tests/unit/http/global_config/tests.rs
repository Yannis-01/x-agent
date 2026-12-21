use super::*;

fn permissions(mode: &str) -> Value {
    serde_json::json!({ "permissions": { "defaultMode": mode } })
}

fn normalized(mode: &str) -> Value {
    let Value::Object(mut fields) = permissions(mode) else {
        unreachable!("the fixture is an object");
    };
    normalize_permission_mode_alias(&mut fields);
    Value::Object(fields)
}

#[test]
fn legacy_bypass_alias_is_reported_with_the_contract_name() {
    assert_eq!(
        normalized("bypass")["permissions"]["defaultMode"],
        "bypassPermissions"
    );
}

#[test]
fn declared_modes_and_unrelated_fields_are_returned_unchanged() {
    let original = serde_json::json!({
        "permissions": { "defaultMode": "plan", "allow": ["read"] },
        "projects": {},
    });
    let Value::Object(mut fields) = original.clone() else {
        unreachable!("the fixture is an object");
    };

    normalize_permission_mode_alias(&mut fields);

    assert_eq!(Value::Object(fields), original);
}

#[test]
fn missing_or_malformed_permission_sections_are_left_alone() {
    for view in [
        serde_json::json!({}),
        serde_json::json!({ "permissions": null }),
        serde_json::json!({ "permissions": { "defaultMode": null } }),
    ] {
        let Value::Object(mut fields) = view.clone() else {
            unreachable!("the fixture is an object");
        };

        normalize_permission_mode_alias(&mut fields);

        assert_eq!(Value::Object(fields), view);
    }
}

#[test]
fn user_layer_nulls_mask_inherited_values() {
    let mut view = serde_json::json!({
        "theme": null,
        "projects": { "workspace": { "enabled": true, "items": [null, 1] } }
    });

    omit_masked_fields(&mut view);

    assert_eq!(
        view,
        serde_json::json!({ "projects": { "workspace": { "enabled": true, "items": [null, 1] } } })
    );
}

#[test]
fn server_entries_retain_plugin_fields_and_json_types() {
    let document = serde_json::json!({
        "mcpServers": {
            "local": {
                "type": "stdio", "command": "example",
                "env": {"PORT": 8080, "DEBUG": true, "MODE": "01"},
                "enabled": false, "timeout": 5000
            },
            "remote": {"type": "streamableHttp", "marketName": "memory", "oauth": {}}
        }
    });
    let config = project_config(document.clone()).unwrap();
    assert_eq!(serde_json::to_value(config).unwrap(), document);
}

#[test]
fn unreadable_local_policy_does_not_block_other_settings_or_return_a_partial_list() {
    let config = project_config(serde_json::json!({
        "allowedMcpServers": ["first", 42, "last"],
        "deniedMcpServers": ["blocked"],
        "autoMemoryEnabled": true
    }))
    .unwrap();
    assert_eq!(
        serde_json::to_value(config).unwrap(),
        serde_json::json!({"deniedMcpServers": ["blocked"], "autoMemoryEnabled": true})
    );
}

async fn decode(body: impl Into<Body>) -> Result<Document, Response> {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("application/merge-patch+json; charset=utf-8"),
    );
    read_config_patch(&headers, body.into()).await
}

#[tokio::test]
async fn patch_decoder_requires_json_and_a_single_unambiguous_object() {
    let missing_type = read_config_patch(&HeaderMap::new(), Body::from("{}"))
        .await
        .unwrap_err();
    assert_eq!(missing_type.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    for invalid in [
        r#"{"theme":"dark" "#,
        r#"{"theme":"dark","theme":"light"}"#,
        r#"{"projects":{"same":1,"same":2}}"#,
        r#"{"verbose":"true"}"#,
        r#"{"verbose":null}"#,
        r#"{"session_id":"id","theme":"dark"}"#,
        r#"{"sessionId":"id","theme":"dark"}"#,
        r#"{"directory":"project","verbose":true}"#,
        r#"{"workspace":"id","verbose":true}"#,
    ] {
        assert_eq!(
            decode(invalid).await.unwrap_err().status(),
            StatusCode::BAD_REQUEST,
            "{invalid}"
        );
    }
}

#[tokio::test]
async fn patch_decoder_preserves_extension_numbers_and_limits_the_body() {
    let settings = decode(r#"{"projects":{"x":123456789012345678901234567890}}"#)
        .await
        .unwrap();
    assert_eq!(
        settings["projects"]["x"].as_number().unwrap().as_str(),
        "123456789012345678901234567890"
    );
    let long = "a".repeat(MODEL_LIMIT);
    let patch = serde_json::json!({"language": long}).to_string();
    assert_eq!(
        decode(patch).await.unwrap()["language"].as_str(),
        Some(long.as_str())
    );
    let model = serde_json::json!({"model": long}).to_string();
    assert_eq!(
        decode(model).await.unwrap_err().status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert_eq!(
        decode(vec![b' '; PATCH_LIMIT + 1])
            .await
            .unwrap_err()
            .status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
}

#[tokio::test]
async fn an_uncertain_write_is_distinct_from_a_rejected_request() {
    let response = settings_error(SettingsError::PartialGlobal {
        user_status: "saved".into(),
        global_status: "failed".into(),
        message: "private storage error".into(),
    });
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let bytes = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["error"]["code"], "conflict");
    assert_eq!(body["error"]["error_code"], "config.commit_unconfirmed");
    assert!(!body.to_string().contains("private storage error"));
}

/// A settings projection the contract cannot decode is bad client-visible
/// data: 400 with the serde field path, not a bare 503 outage.
#[tokio::test]
async fn an_explicit_null_matcher_is_a_bad_request_with_a_field_path() {
    let view = serde_json::json!({
        "hooks": {
            "PreToolUse": [
                {"matcher": null, "hooks": [{"type": "command", "command": "echo"}]}
            ]
        }
    });
    let response = project_config(view).unwrap_err();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let bytes = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["error"]["code"], "invalid_request");
    assert_eq!(body["error"]["error_code"], "config.invalid_request");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("matcher"),
        "{body}"
    );
}

/// UT: internal handler fields stay out of the public projection.
///
/// # Brief
/// - HTTP `method` and command `args` are execution-only fields.
/// - The projection drops them so the generated contract still decodes.
#[test]
fn ut_projection_drops_internal_hook_fields() {
    let view = serde_json::json!({
        "hooks": {
            "PreToolUse": [
                {"hooks": [
                    {"id": "h", "type": "http", "url": "http://127.0.0.1:1/hook", "method": "GET"},
                    {"id": "c", "type": "command", "command": "echo hi", "args": ["-n"]}
                ]}
            ]
        }
    });
    let config = project_config(view).unwrap();
    let hooks = serde_json::to_value(&config).unwrap()["hooks"]["PreToolUse"][0]["hooks"].clone();
    assert_eq!(hooks[0]["url"], "http://127.0.0.1:1/hook");
    assert!(hooks[0].get("method").is_none());
    assert_eq!(hooks[1]["command"], "echo hi");
    assert!(hooks[1].get("args").is_none());
}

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
fn mcp_entries_keep_transport_fields_and_stringify_runtime_scalars() {
    let mut fields = serde_json::json!({
        "mcpServers": {
            "local": {
                "type": "stdio",
                "command": "example",
                "env": { "PORT": 8080, "DEBUG": true, "MODE": "01" },
                "enabled": false,
                "timeout": 5000
            }
        }
    })
    .as_object()
    .unwrap()
    .clone();

    normalize_mcp_servers(&mut fields);

    assert_eq!(
        fields["mcpServers"]["local"],
        serde_json::json!({
            "type": "stdio",
            "command": "example",
            "env": { "PORT": "8080", "DEBUG": "true", "MODE": "01" }
        })
    );
}

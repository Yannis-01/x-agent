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
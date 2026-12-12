//! 表单内容的校验：必填项、各类字段的要求，以及没有声明格式时不做校验。

use super::*;
use serde_json::json;

fn schema(properties: serde_json::Value) -> Value {
    json!({ "type": "object", "properties": properties })
}

#[test]
fn content_is_not_checked_when_no_fields_are_declared() {
    assert_eq!(
        check(&json!({ "type": "object" }), &json!({ "anything": 1_i32 })),
        Ok(())
    );
    assert_eq!(check(&json!({}), &Value::Null), Ok(()));
}

#[test]
fn a_missing_required_field_is_reported_by_name() {
    let schema = json!({
        "type": "object",
        "properties": { "city": { "type": "string" }, "days": { "type": "integer" } },
        "required": ["city"],
    });
    assert_eq!(
        check(&schema, &json!({ "days": 3_i32 })),
        Err("the field \"city\" is required".to_owned())
    );
    // 空值也算没有填写。
    assert_eq!(
        check(&schema, &json!({ "city": null })),
        Err("the field \"city\" is required".to_owned())
    );
    // 没有内容时按空表单处理。
    assert_eq!(
        check(&schema, &Value::Null),
        Err("the field \"city\" is required".to_owned())
    );
    // 可选的字段可以不填。
    assert_eq!(check(&schema, &json!({ "city": "Shanghai" })), Ok(()));
}

#[test]
fn a_text_field_checks_its_type_length_and_allowed_values() {
    let schema = schema(json!({
        "name": { "type": "string", "minLength": 2_i32, "maxLength": 4_i32 },
        "color": { "type": "string", "enum": ["red", "blue"] },
    }));
    assert_eq!(
        check(&schema, &json!({ "name": 7_i32 })),
        Err("the field \"name\": must be text".to_owned())
    );
    assert_eq!(
        check(&schema, &json!({ "name": "a" })),
        Err("the field \"name\": must be at least 2 characters long".to_owned())
    );
    assert_eq!(
        check(&schema, &json!({ "name": "hello" })),
        Err("the field \"name\": must be at most 4 characters long".to_owned())
    );
    assert_eq!(
        check(&schema, &json!({ "color": "green" })),
        Err("the field \"color\": must be one of \"red\", \"blue\"".to_owned())
    );
    // 没有声明的字段不检查。
    assert_eq!(
        check(&schema, &json!({ "name": "amy", "extra": false })),
        Ok(())
    );
}

#[test]
fn a_text_field_checks_its_format() {
    let schema = schema(json!({
        "email": { "type": "string", "format": "email" },
        "link": { "type": "string", "format": "uri" },
        "day": { "type": "string", "format": "date" },
        "when": { "type": "string", "format": "date-time" },
        "note": { "type": "string", "format": "unknown" },
    }));
    let good = json!({
        "email": "amy@example.com",
        "link": "https://example.test/a",
        "day": "2026-12-12",
        "when": "2026-12-12T17:30:00+08:00",
        "note": "anything at all",
    });
    assert_eq!(check(&schema, &good), Ok(()));

    for (field, value, problem) in [
        (
            "email",
            json!("amy.example.com"),
            "must be an email address",
        ),
        ("link", json!("example.test/a"), "must be a web address"),
        (
            "day",
            json!("12/12/2026"),
            "must be a date written as 2026-12-12",
        ),
        (
            "when",
            json!("tomorrow at five"),
            "must be a date and time written as 2026-12-12T17:30:00Z",
        ),
    ] {
        let mut content = good.clone();
        content[field] = value;
        assert_eq!(
            check(&schema, &content),
            Err(format!("the field \"{field}\": {problem}")),
            "{field}"
        );
    }
}

#[test]
fn a_number_field_checks_its_type_and_range() {
    let schema = schema(json!({
        "count": { "type": "integer", "minimum": 1_i32, "maximum": 5_i32 },
        "price": { "type": "number", "exclusiveMinimum": 0_i32 },
    }));
    assert_eq!(
        check(&schema, &json!({ "count": 1.5_f64 })),
        Err("the field \"count\": must be a whole number".to_owned())
    );
    assert_eq!(
        check(&schema, &json!({ "count": "3" })),
        Err("the field \"count\": must be a whole number".to_owned())
    );
    assert_eq!(
        check(&schema, &json!({ "count": 0_i32 })),
        Err("the field \"count\": must be at least 1".to_owned())
    );
    assert_eq!(
        check(&schema, &json!({ "count": 6_i32 })),
        Err("the field \"count\": must be at most 5".to_owned())
    );
    assert_eq!(
        check(&schema, &json!({ "price": 0_i32 })),
        Err("the field \"price\": must be greater than 0".to_owned())
    );
    assert_eq!(
        check(&schema, &json!({ "count": 3_i32, "price": 0.5_f64 })),
        Ok(())
    );
}

#[test]
fn a_boolean_field_and_a_list_field_check_their_contents() {
    let schema = schema(json!({
        "ok": { "type": "boolean" },
        "tags": {
            "type": "array",
            "items": { "type": "string", "enum": ["a", "b"] },
            "minItems": 1_i32,
            "maxItems": 2_i32,
        },
    }));
    assert_eq!(
        check(&schema, &json!({ "ok": "yes", "tags": ["a"] })),
        Err("the field \"ok\": must be true or false".to_owned())
    );
    assert_eq!(
        check(&schema, &json!({ "ok": true, "tags": "a" })),
        Err("the field \"tags\": must be a list".to_owned())
    );
    assert_eq!(
        check(&schema, &json!({ "ok": true, "tags": [] })),
        Err("the field \"tags\": must contain at least 1 item".to_owned())
    );
    assert_eq!(
        check(&schema, &json!({ "ok": true, "tags": ["a", "b", "a"] })),
        Err("the field \"tags\": must contain at most 2 items".to_owned())
    );
    assert_eq!(
        check(&schema, &json!({ "ok": true, "tags": ["a", "c"] })),
        Err("the field \"tags\": contains an item that must be one of \"a\", \"b\"".to_owned())
    );
    assert_eq!(
        check(&schema, &json!({ "ok": false, "tags": ["b"] })),
        Ok(())
    );
}

#[test]
fn a_nested_object_is_checked_against_its_own_fields() {
    let schema = schema(json!({
        "range": {
            "type": "object",
            "properties": { "from": { "type": "string" } },
            "required": ["from"],
        },
    }));
    assert_eq!(
        check(&schema, &json!({ "range": { "to": "x" } })),
        Err("the field \"range\": its field \"from\" is required".to_owned())
    );
    assert_eq!(check(&schema, &json!({ "range": { "from": "x" } })), Ok(()));
}

//! `oneOf` 联合分支的编译与输入校验。
//!
//! 团队 `TeamCreate.allowed_paths` 的条目是"字符串或显式能力对象二选一"，schema 用
//! `oneOf` 表达；子集编译器必须接纳它并按"值恰匹配一"校验，否则该工具注册失败。

use super::*;
use serde_json::json;

/// 与 `TeamCreate.allowed_paths` 同形的联合条目：字符串或显式能力对象。
fn union_item_schema() -> Value {
    json!({
        "type": "array",
        "items": {
            "oneOf": [
                {"type": "string", "minLength": 1},
                {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["path"],
                    "properties": {
                        "path": {"type": "string", "minLength": 1},
                        "capabilities": {
                            "type": "array",
                            "items": {"type": "string", "enum": ["read", "edit", "write"]}
                        }
                    }
                }
            ]
        }
    })
}

fn compiled() -> InputSchema {
    InputSchema::compile(&union_item_schema(), 16).expect("oneOf schema compiles")
}

/// `TeamCreate` 的完整入参形状（`allowed_paths` 为联合条目数组）。
fn team_create_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["name"],
        "properties": {
            "name": {"type": "string", "minLength": 1},
            "description": {"type": "string"},
            "teammate_mode": {
                "type": "string",
                "enum": ["auto", "in-process", "tmux", "iterm2"]
            },
            "allowed_paths": union_item_schema()
        }
    })
}

#[test]
fn team_create_schema_compiles_and_validates_paths() {
    let schema = InputSchema::compile(&team_create_schema(), 16)
        .expect("TeamCreate input schema with oneOf compiles");
    assert!(schema.validate(&json!({"name": "alpha"})));
    assert!(schema.validate(&json!({
        "name": "alpha",
        "teammate_mode": "in-process",
        "allowed_paths": ["src", {"path": "tests", "capabilities": ["read", "edit"]}]
    })));
    assert!(!schema.validate(&json!({"name": "alpha", "allowed_paths": [""]})));
    assert!(!schema.validate(&json!({"name": "alpha", "unknown": true})));
}

#[test]
fn one_of_branches_validate_each_shape() {
    let schema = compiled();
    assert!(schema.validate(&json!(["src"])));
    assert!(schema.validate(&json!([{"path": "src"}])));
    assert!(schema.validate(&json!([{"path": "src", "capabilities": ["read", "edit"]}])));
    assert!(!schema.validate(&json!([""])));
    assert!(!schema.validate(&json!([{}])));
    assert!(!schema.validate(&json!([{"path": "src", "capabilities": ["delete"]}])));
    assert!(!schema.validate(&json!([{"path": "src", "extra": true}])));
    assert!(!schema.validate(&json!([42])));
    assert!(!schema.validate(&json!([[]])));
}

#[test]
fn one_of_requires_exactly_one_matching_branch() {
    let overlapping = InputSchema::compile(
        &json!({"type": "array", "items": {"oneOf": [true, true]}}),
        16,
    )
    .expect("two boolean branches compile");
    assert!(!overlapping.validate(&json!(["anything"])));

    let disjoint = InputSchema::compile(
        &json!({"oneOf": [{"type": "string"}, {"type": "integer"}]}),
        16,
    )
    .expect("disjoint branches compile");
    assert!(disjoint.validate(&json!("text")));
    assert!(disjoint.validate(&json!(7)));
    assert!(!disjoint.validate(&json!(1.5)));
    assert!(!disjoint.validate(&json!(null)));
}

#[test]
fn one_of_needs_at_least_two_supported_branches() {
    for schema in [
        json!({"oneOf": [{"type": "string"}]}),
        json!({"oneOf": []}),
        json!({"oneOf": {"type": "string"}}),
        json!({"oneOf": ["string"]}),
        json!({"oneOf": [{"type": "string"}, {"allOf": []}]}),
    ] {
        assert!(
            InputSchema::compile(&schema, 16).is_err(),
            "{schema} must be rejected"
        );
    }
}

#[test]
fn unsupported_keywords_stay_rejected() {
    assert!(
        InputSchema::compile(
            &json!({"anyOf": [{"type": "string"}, {"type": "integer"}]}),
            16
        )
        .is_err()
    );
    assert!(InputSchema::compile(&json!({"allOf": [{"type": "string"}]}), 16).is_err());
    assert!(
        InputSchema::compile(
            &json!({"oneOf": [{"type": "string"}, {"type": "integer"}]}),
            1
        )
        .is_err()
    );
}

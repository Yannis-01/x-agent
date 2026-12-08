//! 工具名的生成、参数定义的投影。

use super::*;
use serde_json::json;

#[test]
fn short_names_keep_the_server_and_tool() {
    assert_eq!(model_tool_name("github", "search"), "mcp__github__search");
}

#[test]
fn characters_the_tool_runtime_does_not_accept_are_replaced() {
    let name = model_tool_name("my.server", "do work");
    assert_eq!(name, "mcp__my_server__do_work");
    assert!(ToolName::new(&name).is_ok());
}

#[test]
fn long_names_are_cut_to_the_limit_with_a_stable_suffix() {
    let server = "s".repeat(80);
    let name = model_tool_name(&server, "tool");
    assert_eq!(name.len(), TOOL_NAME_MAX_LENGTH);
    assert_eq!(name, model_tool_name(&server, "tool"));
    assert_ne!(name, model_tool_name(&"t".repeat(80), "tool"));
    assert!(ToolName::new(&name).is_ok());
}

#[test]
fn hashed_name_is_different_and_within_the_limit() {
    let hashed = hashed_tool_name("github", "search");
    assert_ne!(hashed, model_tool_name("github", "search"));
    assert!(hashed.len() <= TOOL_NAME_MAX_LENGTH);
    assert!(hashed.starts_with("mcp__github__search_"));
}

#[test]
fn projection_keeps_what_the_runtime_accepts_and_drops_the_rest() {
    let schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "title": "输入",
        "description": "参数",
        "additionalProperties": false,
        "properties": {
            "query": { "type": "string", "minLength": 1_i32, "maxLength": 40_i32, "pattern": "^a", "default": "a" },
            "limit": { "type": "integer", "minimum": 1_i32, "maximum": 10_i32 },
            "tags": { "type": "array", "items": { "type": "string" }, "minItems": 1_i32, "maxItems": 3_i32 },
            "mode": { "enum": ["fast", "slow", "fast"], "default": "fast" },
            "anything": { "type": ["string", "null"] },
            "when": { "type": "string", "minLength": 10_i32, "maxLength": 2_i32 },
            "flag": true
        },
        "required": ["query", "query", 3_i32, "limit"]
    });
    let projected = project_input_schema(&schema);
    assert_eq!(
        projected,
        json!({
            "type": "object",
            "title": "输入",
            "description": "参数",
            "additionalProperties": false,
            "properties": {
                "query": { "type": "string", "minLength": 1_i32, "maxLength": 40_i32 },
                "limit": { "type": "integer" },
                "tags": { "type": "array", "items": { "type": "string" }, "minItems": 1_i32, "maxItems": 3_i32 },
                "mode": { "enum": ["fast", "slow"] },
                "anything": true,
                "when": { "type": "string" },
                "flag": true
            },
            "required": ["query", "limit"]
        })
    );
}

#[test]
fn projection_always_yields_an_object_at_the_root() {
    assert_eq!(
        project_input_schema(&json!("text")),
        json!({ "type": "object" })
    );
    assert_eq!(
        project_input_schema(&Value::Null),
        json!({ "type": "object" })
    );
    let root = project_input_schema(&json!({ "properties": {} }));
    assert_eq!(root["type"], "object");
}

#[test]
fn deeply_nested_definitions_stop_constraining_instead_of_failing() {
    let mut schema = json!({ "type": "string" });
    for _ in 0..(SCHEMA_MAX_DEPTH + 4) {
        schema = json!({ "type": "object", "properties": { "next": schema } });
    }
    let projected = project_input_schema(&schema);
    let mut current = &projected;
    // 根节点是第 0 层；达到上限的那一层不再声明任何约束。
    for _ in 1..SCHEMA_MAX_DEPTH {
        current = &current["properties"]["next"];
        assert!(current.is_object(), "levels within the limit stay declared");
    }
    assert_eq!(current["type"], "object");
    assert_eq!(current["properties"]["next"], Value::Bool(true));
}

#[test]
fn long_names_made_of_replaced_characters_stay_within_the_limit() {
    let name = model_tool_name(&"服".repeat(60), "tool");
    assert_eq!(name.len(), TOOL_NAME_MAX_LENGTH);
    assert!(name.is_char_boundary(name.len()));
    assert!(ToolName::new(&name).is_ok());
}

#[test]
fn description_is_cut_on_a_character_boundary() {
    let text = "说明".repeat(2_000);
    let cut = truncate(&text, DESCRIPTION_MAX_CHARS);
    assert!(cut.ends_with('…'));
    assert_eq!(cut.chars().count(), DESCRIPTION_MAX_CHARS + 1);
    assert_eq!(truncate("short", 10), "short");
}

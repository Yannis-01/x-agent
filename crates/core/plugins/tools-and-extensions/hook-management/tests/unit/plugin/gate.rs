//! 条件门回答解析与 ok=false 的标准阻断映射。
use super::super::super::plugin::gate::{answer, output};
use serde_json::json;

#[test]
fn plain_text_is_a_met_condition() {
    let value = answer("PROMPT_HOOK_OK");
    assert_eq!(value["ok"], json!(true));
    assert_eq!(value["content"], json!("PROMPT_HOOK_OK"));
}

#[test]
fn json_answer_passes_through() {
    let value = answer("{\"ok\":true,\"reason\":\"fine\"}");
    assert_eq!(value["ok"], json!(true));
    assert_eq!(value["reason"], json!("fine"));
}

#[test]
fn unmet_condition_blocks_the_tool_and_asks_to_stop_continuation() {
    let value = output("PreToolUse", answer("{\"ok\":false,\"reason\":\"unsafe\"}"));
    assert_eq!(value["decision"], json!("block"));
    assert_eq!(value["reason"], json!("unsafe"));
    assert_eq!(value["continue"], json!(false));
    assert_eq!(value["stopReason"], json!("unsafe"));
}

#[test]
fn unmet_condition_on_stop_blocks_the_stop_without_stopping_the_loop() {
    for event in ["Stop", "SubagentStop"] {
        let value = output(event, answer("{\"ok\":false,\"reason\":\"keep going\"}"));
        assert_eq!(value["decision"], json!("block"));
        assert_eq!(value["reason"], json!("keep going"));
        assert!(value.get("continue").is_none());
    }
}

#[test]
fn met_condition_is_not_rewritten() {
    let value = output("PreToolUse", answer("{\"ok\":true}"));
    assert_eq!(value, json!({"ok":true}));
}

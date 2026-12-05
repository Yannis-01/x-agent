use super::*;

#[test]
fn decodes_tool_call_with_provider_index() {
    let response = json!({
        "choices": [{
            "message": {
                "role": "assistant",
                "content": "",
                "tool_calls": [{
                    "index": 0,
                    "id": "call_1",
                    "type": "function",
                    "function": {"name": "git-bash", "arguments": r#"{"command":"echo hi"}"#}
                }]
            },
            "finish_reason": "tool_calls"
        }],
        "usage": {"prompt_tokens": 12, "completion_tokens": 8, "total_tokens": 20}
    });
    let reply = decode_reply(&serde_json::to_vec(&response).unwrap()).unwrap();

    assert_eq!(reply.finish, StopReason::ToolUse);
    assert!(reply.content.iter().any(|block| matches!(
        block,
        ContentBlock::ToolUse { id, name, input, .. }
            if id == "call_1" && name == "git-bash" && *input == json!({"command": "echo hi"})
    )));
}

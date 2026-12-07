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
                    "function": {"name": "echo", "arguments": r#"{"command":"echo hi"}"#}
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
            if id == "call_1" && name == "echo" && *input == json!({"command": "echo hi"})
    )));
}

#[test]
fn encodes_separate_tool_results_with_empty_text_blocks() {
    use model_access_contracts::inference::{AdapterMessage, CallPurpose};

    let text = ContentBlock::Text {
        text: String::new(),
        citations: None,
        cache_control: None,
    };
    let tool_use = |id: &str| ContentBlock::ToolUse {
        id: id.into(),
        name: "echo".into(),
        input: json!({"value": id}),
        caller: None,
        cache_control: None,
    };
    let tool_result = |id: &str| AdapterMessage {
        role: Role::User,
        content: MessageContent::Blocks(vec![
            text.clone(),
            ContentBlock::ToolResult {
                tool_use_id: id.into(),
                content: Some(MessageContent::Text(id.into())),
                is_error: Some(false),
                cache_control: None,
            },
        ]),
    };
    let call = AdapterCall {
        messages: vec![
            AdapterMessage {
                role: Role::Assistant,
                content: MessageContent::Blocks(vec![tool_use("first"), tool_use("second")]),
            },
            tool_result("first"),
            tool_result("second"),
        ],
        system: Vec::new(),
        tools: Vec::new(),
        metadata: Default::default(),
        purpose: CallPurpose::Primary,
        budget: None,
        task_budget: None,
        signal: core_contracts::CancellationToken::new(),
    };
    let context = EncodeContext {
        model: "fixture".into(),
        capabilities: Default::default(),
        controls: Default::default(),
        max_output_tokens: None,
    };
    let encoded = encode(&call, &context).unwrap();
    let request: Value = serde_json::from_slice(&encoded.body).unwrap();
    let messages = request["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[1]["tool_call_id"], "first");
    assert_eq!(messages[2]["tool_call_id"], "second");
}

#[test]
fn preserves_first_seen_block_order_in_deltas_and_reply() {
    let mut fragments = ReplyFragments::default();
    let mut accept = |delta: Value| {
        let choice = serde_json::from_value(json!({"index": 0, "delta": delta})).unwrap();
        fragments
            .accept(vec![choice], None, UsageMode::Strict)
            .unwrap()
    };
    assert!(matches!(accept(json!({"content": ""})).as_slice(), []));
    assert!(matches!(
        accept(json!({"reasoning_content": "think"})).as_slice(),
        [Chunk::ReasoningDelta { block_index: 0, .. }]
    ));
    assert!(matches!(
        accept(json!({"content": "answer"})).as_slice(),
        [Chunk::TextDelta { block_index: 1, .. }]
    ));
    assert!(matches!(
        accept(json!({"reasoning_content": " more"})).as_slice(),
        [Chunk::ReasoningDelta { block_index: 0, .. }]
    ));
    let choice = serde_json::from_value(json!({
        "index": 0, "delta": {}, "finish_reason": "stop"
    }))
    .unwrap();
    let usage = serde_json::from_value(json!({
        "prompt_tokens": 7, "completion_tokens": 3, "total_tokens": 10
    }))
    .unwrap();
    fragments
        .accept(vec![choice], Some(usage), UsageMode::Strict)
        .unwrap();

    assert!(matches!(
        fragments.finish().unwrap().content.as_slice(),
        [ContentBlock::Thinking { thinking, .. }, ContentBlock::Text { text, .. }]
            if thinking == "think more" && text == "answer"
    ));
}
